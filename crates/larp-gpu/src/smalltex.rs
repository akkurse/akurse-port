//! 4 KiB-aligned slab heaps for small read-only title textures (`Pool::Textures`).
//!
//! Each committed D3D12 texture pays at least 64 KiB of VRAM even when a small
//! LUT or icon needs 4 to 16 KiB. Eligible textures (`d.flags == 0`,
//! single-sampled, `D3D12_TEXTURE_LAYOUT_UNKNOWN`, no castable format list, no
//! clear value, and `GetResourceAllocationInfo` reporting `Alignment == 4096`
//! strictly smaller than the 64 KiB-aligned query) are bump-placed into shared
//! resident `DEFAULT` heaps (`ALLOW_ONLY_NON_RT_DS_TEXTURES`).
//!
//! Ranges are never reused and `CREATE_NOT_ZEROED` is omitted, so every placed
//! texture begins zero-initialized just like a committed resource. Each placed
//! resource pins its heap via `crate::poolheap::hold`, and a COM private-data
//! tag ([`BookTag`]) keeps [`Counts::kept`] and [`Counts::heaps`] matching the
//! true `ID3D12Heap` lifetime even if a resource outlives its `HostTexture`.
//!
//! Default on; set `LARP_SMALL_TEX_4K=0` (or `off`) to commit individually.

use std::ffi::c_void;
use std::sync::atomic::{
    AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, Once, OnceLock};

use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, S_OK};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Heap,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// Standard slab heap size when the card budget is not tight.
const HEAP: u64 = 2 << 20;
/// Compact slab heap size under a tight card-memory budget (`< 10 GiB` DXGI).
const TIGHT_HEAP: u64 = 1 << 20;
/// Upper bound on the default-aligned allocation size before probing 4 KiB
/// alignment (matches `D3D12MA`'s small-texture probe cap).
pub(crate) const MAX_WHOLE: u64 = 128 << 10;
/// `D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT` (`d3d12.h`).
pub(crate) const ALIGN: u64 = 4 << 10;
/// Headroom kept past `2 * live` under [`Policy::STANDARD`].
const SLACK: u64 = 16 << 20;
/// Headroom kept past `1.25 * live` under [`Policy::TIGHT`].
const TIGHT_SLACK: u64 = 4 << 20;

/// Heap sizing and growth headroom for small-texture slab placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Policy {
    heap_bytes: u64,
    slack_bytes: u64,
    /// Extra headroom above `live` as `live >> extra_shift` (`0` = `2x`, `2` = `1.25x`).
    extra_shift: u32,
}

impl Policy {
    const STANDARD: Self = Self { heap_bytes: HEAP, slack_bytes: SLACK, extra_shift: 0 };
    const TIGHT: Self = Self { heap_bytes: TIGHT_HEAP, slack_bytes: TIGHT_SLACK, extra_shift: 2 };
}

fn select_policy(tight: bool) -> Policy {
    if tight { Policy::TIGHT } else { Policy::STANDARD }
}

/// Query the card-memory budget strictly outside the slab placement mutexes,
/// avoiding latching `tight_budget()` while the DXGI budget is still zero.
fn policy_for() -> Policy {
    let tight = crate::cardmem::figures().is_some_and(|f| f.budget != 0)
        && crate::cardmem::tight_budget();
    select_policy(tight)
}

/// Live placed texture bytes, live slab heap bytes, and live slab heap count.
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
    heaps: AtomicU64,
}

static COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    heaps: AtomicU64::new(0),
};

/// Lock-free small-texture slab counts `(live, kept, heaps)` for census logs.
pub(crate) fn counts() -> (u64, u64, u64) {
    (COUNTS.live.load(Relaxed), COUNTS.kept.load(Relaxed), COUNTS.heaps.load(Relaxed))
}

/// A heap's share of `Counts::kept`, released once its last [`Placed`] handle,
/// open placement slot, and `ID3D12Heap` ([`BookTag`]) are all gone.
struct Book {
    counts: &'static Counts,
    bytes: u64,
    /// Live [`Placed`] handles in this heap, tracked separately from `Arc`'s
    /// strong count so the `ID3D12Heap` private-data clone does not defeat [`Now::empty`].
    live_refs: AtomicU32,
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(self.bytes, Relaxed);
        self.counts.heaps.fetch_sub(1, Relaxed);
    }
}

/// Guard held by a `HostTexture` placed in a small-texture slab heap.
pub(crate) struct Placed {
    book: Arc<Book>,
    bytes: u64,
}

impl Placed {
    fn new(book: &Arc<Book>, bytes: u64) -> Self {
        book.live_refs.fetch_add(1, Relaxed);
        book.counts.live.fetch_add(bytes, Relaxed);
        Self { book: book.clone(), bytes }
    }
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.book.counts.live.fetch_sub(self.bytes, Relaxed);
        self.book.live_refs.fetch_sub(1, Release);
    }
}

/// Whether D3D12's 4 KiB-aligned allocation info strictly beats `whole_bytes`.
pub(crate) fn accepts_4k(whole_bytes: u64, on4k_size: u64, on4k_alignment: u64) -> bool {
    whole_bytes != 0
        && whole_bytes <= MAX_WHOLE
        && on4k_alignment == ALIGN
        && on4k_size != 0
        && on4k_size < whole_bytes
}

/// Returns `(offset, next_offset)` for `size` inside a `heap_bytes` slab, or
/// `None` if it does not fit.
fn fit_in(next: u64, size: u64, heap_bytes: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= heap_bytes).then_some((at, end))
}

/// Whether one more heap of `policy.heap_bytes` stays within `policy`'s budget.
fn may_grow_with(policy: Policy, live: u64, kept: u64, size: u64) -> bool {
    let projected = live.saturating_add(size);
    let limit = projected
        .saturating_add(projected >> policy.extra_shift)
        .saturating_add(policy.slack_bytes);
    kept.saturating_add(policy.heap_bytes) <= limit
}

struct Now<H> {
    heap: H,
    next: u64,
    book: Arc<Book>,
}

impl<H> Now<H> {
    fn remaining(&self) -> u64 {
        self.book.bytes.saturating_sub(self.next)
    }

    fn empty(&self) -> bool {
        self.book.live_refs.load(Acquire) == 0
    }
}

struct Slabs<H> {
    counts: &'static Counts,
    now: Option<Now<H>>,
    tail: Option<Now<H>>,
}

impl<H> Slabs<H> {
    const fn new(counts: &'static Counts) -> Self {
        Self { counts, now: None, tail: None }
    }
}

struct Placing<H> {
    placed: Option<(H, u64, Placed)>,
    gone: [Option<H>; 2],
}

fn push_gone<H>(gone: &mut [Option<H>; 2], heap: H) {
    if gone[0].is_none() {
        gone[0] = Some(heap);
    } else {
        debug_assert!(gone[1].is_none(), "at most two open heaps can retire in one placement");
        gone[1] = Some(heap);
    }
}

impl<H: Clone> Slabs<H> {
    fn place_with_gone(
        &mut self,
        size: u64,
        policy: Policy,
        make: impl FnOnce(&Arc<Book>) -> Option<H>,
    ) -> Placing<H> {
        let mut out = Placing { placed: None, gone: [None, None] };
        if size == 0 || size > MAX_WHOLE.min(policy.heap_bytes) {
            return out;
        }
        let Some(bytes) = size.checked_next_multiple_of(ALIGN) else {
            return out;
        };
        if bytes > policy.heap_bytes {
            return out;
        }
        let counts = self.counts;

        // Drop a leftover tail fragment once all live textures in it are gone
        // so a new small texture does not re-pin an almost-full dead heap.
        if self.tail.as_ref().is_some_and(|t| t.remaining() < ALIGN || t.empty())
            && let Some(t) = self.tail.take()
        {
            push_gone(&mut out.gone, t.heap);
        }

        // Prefer the tighter-fitting open heap (draining `tail` on ties).
        let now_fit = self.now.as_ref().and_then(|n| fit_in(n.next, bytes, n.book.bytes).map(|r| (r, n.remaining())));
        let tail_fit = self.tail.as_ref().and_then(|t| fit_in(t.next, bytes, t.book.bytes).map(|r| (r, t.remaining())));
        let pick_tail = match (now_fit, tail_fit) {
            (Some((_, nr)), Some((_, tr))) => tr <= nr,
            (None, Some(_)) => true,
            _ => false,
        };
        let chosen = if pick_tail {
            tail_fit.map(|(r, _)| (true, r))
        } else {
            now_fit.map(|(r, _)| (false, r))
        };
        if let Some((from_tail, (at, end))) = chosen {
            let slot = if from_tail { &mut self.tail } else { &mut self.now };
            let n = slot.as_mut().expect("selected open heap exists");
            n.next = end;
            let placed = Placed::new(&n.book, bytes);
            out.placed = Some((n.heap.clone(), at, placed));
            if n.remaining() < ALIGN
                && let Some(done) = slot.take()
            {
                push_gone(&mut out.gone, done.heap);
                if !from_tail && self.tail.is_some() {
                    self.now = self.tail.take();
                }
            }
            return out;
        }

        // Retire an exhausted or empty `now` before checking the budget; for
        // COM-tagged heaps its bytes leave `kept` once `out.gone` drops outside
        // the lock (`place_with_retry` retries once if that blocked growth).
        if self.now.as_ref().is_some_and(|n| n.remaining() < ALIGN || n.empty())
            && let Some(n) = self.now.take()
        {
            push_gone(&mut out.gone, n.heap);
            if self.tail.is_some() {
                self.now = self.tail.take();
            }
        }
        if !may_grow_with(policy, counts.live.load(Relaxed), counts.kept.load(Relaxed), bytes) {
            return out;
        }
        let Some((at, end)) = fit_in(0, bytes, policy.heap_bytes) else {
            return out;
        };
        counts.kept.fetch_add(policy.heap_bytes, Relaxed);
        counts.heaps.fetch_add(1, Relaxed);
        let book = Arc::new(Book { counts, bytes: policy.heap_bytes, live_refs: AtomicU32::new(0) });
        let Some(heap) = make(&book) else {
            return out;
        };
        let placed = Placed::new(&book, bytes);
        let fresh = Now { heap: heap.clone(), next: end, book };
        if fresh.remaining() >= ALIGN
            && let Some(old) = self.now.replace(fresh)
        {
            if let Some(prev_tail) = self.tail.take() {
                let (keep, drop_heap) = if old.remaining() >= prev_tail.remaining() {
                    (old, prev_tail)
                } else {
                    (prev_tail, old)
                };
                self.tail = Some(keep);
                push_gone(&mut out.gone, drop_heap.heap);
            } else {
                self.tail = Some(old);
            }
        }
        out.placed = Some((heap, at, placed));
        out
    }
}

// Keep long-lived title texture objects apart from evictable `PLACED_TEXTURES`
// entries so permanent textures do not pin evicted neighbors' slabs.
static TITLE: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs::new(&COUNTS));
static PLACED: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs::new(&COUNTS));

/// Whether 4 KiB small-texture slab placement is enabled (`LARP_SMALL_TEX_4K`,
/// default on).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "LARP_SMALL_TEX_4K", "4 KiB small-texture slab heaps")
}

/// Reserves a fresh 4 KiB-aligned range of `size` bytes, or returns `None` to
/// commit the texture individually.
pub(crate) fn reserve(size: u64, is_placed: bool) -> Option<(ID3D12Heap, u64, Placed)> {
    if !enabled() || size == 0 || size > MAX_WHOLE {
        return None;
    }
    let policy = policy_for();
    let slabs = if is_placed { &PLACED } else { &TITLE };
    place_with_retry(slabs, size, policy, |book| make(is_placed, policy.heap_bytes, book))
}

fn place_with_retry<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    policy: Policy,
    make: impl FnOnce(&Arc<Book>) -> Option<H>,
) -> Option<(H, u64, Placed)> {
    let mut make = Some(make);
    let out = slabs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .place_with_gone(size, policy, |book| make.take().and_then(|f| f(book)));
    let retired = out.gone.iter().any(Option::is_some);
    drop(out.gone);
    if out.placed.is_some() || !retired {
        return out.placed;
    }
    // Dropping retired empty heaps outside the lock releases any unpinned
    // `BookTag` references and lowers `counts.kept`; retry once only when
    // growth was skipped before calling `make` (never after `make` failed).
    let Some(make) = make else {
        return None;
    };
    let out = slabs.lock().unwrap_or_else(|e| e.into_inner()).place_with_gone(size, policy, make);
    drop(out.gone);
    out.placed
}

// {D37F2C81-5E94-4B16-9A42-7C6E81F03D25}
const BOOK_TAG_KEY: GUID = GUID::from_u128(0xd37f_2c81_5e94_4b16_9a42_7c6e_81f0_3d25);

#[repr(C)]
struct BookTag {
    methods: &'static BookTagMethods,
    refs: AtomicU32,
    _book: Arc<Book>,
}

#[repr(C)]
struct BookTagMethods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static BOOK_TAG_METHODS: BookTagMethods =
    BookTagMethods { query: BookTag::query, add_ref: BookTag::add_ref, release: BookTag::release };

impl BookTag {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        // SAFETY: caller's pointers; `this` is a live `BookTag`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                BookTag::add_ref(this);
                *out = this;
                return S_OK;
            }
            *out = std::ptr::null_mut();
        }
        E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: `this` is a live `BookTag`.
        unsafe { &*this.cast::<BookTag>() }.refs.fetch_add(1, Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: `this` is a live `BookTag`.
        let left = unsafe { &*this.cast::<BookTag>() }.refs.fetch_sub(1, AcqRel) - 1;
        if left == 0 {
            // SAFETY: last reference, created by `Box::into_raw` in `attach_book`.
            drop(unsafe { Box::from_raw(this.cast::<BookTag>()) });
        }
        left
    }
}

fn attach_book(heap: &ID3D12Heap, book: &Arc<Book>) -> bool {
    let tag = Box::into_raw(Box::new(BookTag {
        methods: &BOOK_TAG_METHODS,
        refs: AtomicU32::new(1),
        _book: book.clone(),
    }));
    // SAFETY: first field of `BookTag` is `IUnknown`'s vtable; `unknown` owns the initial ref.
    let unknown = unsafe { IUnknown::from_raw(tag.cast()) };
    // SAFETY: live heap; D3D12 retains its own ref and releases it when destroying `heap`.
    match unsafe { heap.SetPrivateDataInterface(&BOOK_TAG_KEY, &unknown) } {
        Ok(()) => true,
        Err(error) => {
            static SAID: Once = Once::new();
            SAID.call_once(|| {
                tracing::warn!(%error, "small textures: slab heap refused private-data tag; committing on its own (said once)");
            });
            false
        }
    }
}

fn make(is_placed: bool, heap_bytes: u64, book: &Arc<Book>) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    if heap_bytes != HEAP {
        static LOGGED_TIGHT: Once = Once::new();
        LOGGED_TIGHT.call_once(|| {
            tracing::info!(
                heap_mb = heap_bytes >> 20,
                slack_mb = TIGHT_SLACK >> 20,
                "small textures: tight VRAM budget, using 1 MiB 4 KiB-aligned slab heaps (1.25x live + slack)"
            );
        });
    }
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: heap_bytes,
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain resident DEFAULT heap creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::warn!(error = ?made.err(), heap_mb = heap_bytes >> 20, "small textures: CreateHeap failed; committing on its own (said once)");
        });
        return None;
    };
    if !attach_book(&heap, book) {
        return None;
    }
    crate::hostmem::heap(crate::hostmem::Pool::Textures, &heap);
    crate::host::name(&heap, || {
        if is_placed { "small placed textures".to_owned() } else { "small textures".to_owned() }
    });
    tracing::debug!(
        is_placed,
        heap_mb = heap_bytes >> 20,
        live_kib = COUNTS.live.load(Relaxed) >> 10,
        kept_mb = COUNTS.kept.load(Relaxed) >> 20,
        "small textures: slab heap made"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Weak;

    fn test_counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    #[test]
    fn fit_in_aligns_to_4k_and_checks_bounds() {
        assert_eq!(fit_in(0, 1, 16 << 10), Some((0, ALIGN)));
        assert_eq!(fit_in(1, 4 << 10, 16 << 10), Some((ALIGN, 2 * ALIGN)));
        assert_eq!(fit_in(12 << 10, 4 << 10, 16 << 10), Some((12 << 10, 16 << 10)));
        assert_eq!(fit_in(12 << 10, 4097, 16 << 10), None);
        assert_eq!(fit_in(u64::MAX, ALIGN, u64::MAX), None);
    }

    #[test]
    fn accepts_4k_requires_strict_savings_and_4k_alignment() {
        assert!(!accepts_4k(0, ALIGN, ALIGN));
        assert!(!accepts_4k(256 << 10, ALIGN, ALIGN));
        assert!(!accepts_4k(64 << 10, ALIGN, 64 << 10));
        assert!(!accepts_4k(64 << 10, 0, ALIGN));
        assert!(!accepts_4k(64 << 10, 64 << 10, ALIGN));
        assert!(accepts_4k(64 << 10, ALIGN, ALIGN));
        assert!(accepts_4k(64 << 10, 60 << 10, ALIGN));
        assert!(accepts_4k(128 << 10, 64 << 10, ALIGN));
    }

    #[test]
    fn policy_and_growth_respect_tight_and_standard_limits() {
        assert_eq!(select_policy(true), Policy::TIGHT);
        assert_eq!(select_policy(false), Policy::STANDARD);
        // Tight: 1.25 * 4 MiB + 4 MiB = 9 MiB.
        assert!(may_grow_with(Policy::TIGHT, 4 << 20, 8 << 20, 0));
        assert!(!may_grow_with(Policy::TIGHT, 4 << 20, (8 << 20) + 1, 0));
        // Standard: 2 * 4 MiB + 16 MiB = 24 MiB.
        assert!(may_grow_with(Policy::STANDARD, 4 << 20, 22 << 20, 0));
        assert!(!may_grow_with(Policy::STANDARD, 4 << 20, (22 << 20) + 1, 0));
    }

    #[test]
    fn tail_slot_reuses_displaced_fragment_and_retires_when_empty() {
        let counts = test_counts();
        let slabs = Mutex::new(Slabs::new(counts));
        let policy = Policy { heap_bytes: 16 << 10, slack_bytes: 64 << 10, extra_shift: 0 };
        let next_id = AtomicU32::new(1);
        let mk = |_: &Arc<Book>| Some(next_id.fetch_add(1, Relaxed));

        let (h1, o1, p1) = place_with_retry(&slabs, 12 << 10, policy, mk).unwrap();
        assert_eq!((h1, o1), (1, 0));
        let (h2, o2, p2) = place_with_retry(&slabs, 8 << 10, policy, mk).unwrap();
        assert_eq!((h2, o2), (2, 0));
        // Tighter fit prefers heap 1's 4 KiB tail over heap 2's 8 KiB remaining.
        let (h3, o3, p3) = place_with_retry(&slabs, 4 << 10, policy, mk).unwrap();
        assert_eq!((h3, o3), (1, 12 << 10));
        let (h4, o4, p4) = place_with_retry(&slabs, 12 << 10, policy, mk).unwrap();
        assert_eq!((h4, o4), (3, 0));
        // Heap 2 is now in `tail`; dropping its sole live ref retires it instead of re-pinning.
        drop(p2);
        let (h5, o5, p5) = place_with_retry(&slabs, 4 << 10, policy, mk).unwrap();
        assert_eq!((h5, o5), (3, 12 << 10));
        drop((p1, p3, p4, p5));
        assert_eq!((counts.live.load(Relaxed), counts.kept.load(Relaxed), counts.heaps.load(Relaxed)), (0, 0, 0));
    }

    #[test]
    fn replaced_heap_drops_outside_lock_and_retries_once_on_ceiling() {
        struct Probe {
            slabs: Weak<Mutex<Slabs<Arc<Probe>>>>,
            dropped: Arc<AtomicU32>,
            _book: Arc<Book>,
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                if let Some(slabs) = self.slabs.upgrade() {
                    assert!(slabs.try_lock().is_ok(), "heap released under placement lock");
                }
                self.dropped.fetch_add(1, Relaxed);
            }
        }

        let counts = test_counts();
        let slabs = Arc::new(Mutex::new(Slabs::new(counts)));
        let weak = Arc::downgrade(&slabs);
        let dropped = Arc::new(AtomicU32::new(0));
        let made = AtomicU32::new(0);
        let policy = Policy { heap_bytes: 16 << 10, slack_bytes: 0, extra_shift: 0 };

        let (_, o1, p1) = place_with_retry(&slabs, 12 << 10, policy, |book| {
            made.fetch_add(1, Relaxed);
            Some(Arc::new(Probe { slabs: weak.clone(), dropped: dropped.clone(), _book: book.clone() }))
        })
        .unwrap();
        assert_eq!(o1, 0);
        // `Probe` still holds `_book` like `BookTag`, so `kept` stays 16 KiB until retired & dropped.
        drop(p1);
        assert_eq!(counts.kept.load(Relaxed), 16 << 10);

        let (_, o2, p2) = place_with_retry(&slabs, 8 << 10, policy, |book| {
            made.fetch_add(1, Relaxed);
            Some(Arc::new(Probe { slabs: weak.clone(), dropped: dropped.clone(), _book: book.clone() }))
        })
        .unwrap();
        assert_eq!(o2, 0);
        assert_eq!(dropped.load(Relaxed), 1);
        assert_eq!(made.load(Relaxed), 2);

        // When `make` fails after retiring on ceiling, it is not invoked a second time.
        drop(p2);
        let fail_calls = AtomicU32::new(0);
        let failed = place_with_retry(&slabs, 12 << 10, policy, |_| {
            fail_calls.fetch_add(1, Relaxed);
            None
        });
        assert!(failed.is_none());
        assert_eq!(fail_calls.load(Relaxed), 1);
        assert_eq!(dropped.load(Relaxed), 2);
        assert_eq!((counts.kept.load(Relaxed), counts.heaps.load(Relaxed)), (0, 0));
    }

    #[test]
    fn separate_pools_isolate_title_from_placed_while_sharing_counts() {
        let counts = test_counts();
        let title = Mutex::new(Slabs::new(counts));
        let placed = Mutex::new(Slabs::new(counts));
        let policy = Policy { heap_bytes: 16 << 10, slack_bytes: 64 << 10, extra_shift: 0 };
        let next_id = AtomicU32::new(1);
        let mk = |_: &Arc<Book>| Some(next_id.fetch_add(1, Relaxed));

        let (ht, ot, pt) = place_with_retry(&title, 4 << 10, policy, mk).unwrap();
        let (hp, op, pp) = place_with_retry(&placed, 8 << 10, policy, mk).unwrap();
        assert_eq!((ht, ot), (1, 0));
        assert_eq!((hp, op), (2, 0));
        assert_eq!(
            (counts.live.load(Relaxed), counts.kept.load(Relaxed), counts.heaps.load(Relaxed)),
            (12 << 10, 32 << 10, 2),
        );
        drop((pt, pp));
    }
}
