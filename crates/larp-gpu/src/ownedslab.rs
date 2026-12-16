//! Host copies of memory the GPU owns outside the title's alias pool
//! (`crate::shadow`'s owned copies), placed in heaps shared by many.
//!
//! Each such copy was a committed buffer of its own. Making one is a call
//! into the kernel, 1 to 3 ms on an RTX 5060, on the title's render thread
//! that binds the view asking for it. A frame reset made about 210 of them
//! in one frame (190 to 370 ms of the reset's stall), and the world's entry
//! 2,320 (640 ms). Placing a buffer in a heap made already takes
//! microseconds.
//!
//! A copy is placed at the next free offset of the heap made last, and a
//! range is never placed twice: a heap is zeroed when it is made, so a copy
//! starts with zeroed bytes, as a committed buffer did. When a copy does not
//! fit, a new heap is made and the last one is let go here: each placed copy
//! holds its heap (`crate::poolheap::hold`), so a heap goes with the last
//! copy in it, after the card is done with that copy. A copy larger than
//! [`LARGEST`] is committed as before, and so is one whose heap or placement
//! the host refuses.
//!
//! **What heaps keep.** A copy that lives on keeps its whole heap, with the
//! ranges of copies gone before it. So the bytes of the copies alive
//! (`Counts::live`) and of the heaps they keep (`Counts::kept`) are
//! counted, and a heap is made only while the heaps kept, with it, stay
//! within twice the copies alive and [`SLACK`] ([`may_grow`]). Past that a
//! copy is committed on its own until copies are let go. So the heaps
//! kept never pass twice the most bytes of copies alive at once, the slack
//! and the heap being filled; a committed buffer each kept the bytes alive.

use std::ffi::c_void;
use std::sync::atomic::{
    AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Heap,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// The bytes of a standard heap.
const HEAP: u64 = 16 << 20;
/// The bytes of a VRAM heap under a tight card-memory budget
/// (`crate::cardmem::tight_budget`, `< 10 GiB` DXGI budget): 4x smaller slabs
/// release far more readily when sparse long-lived copies pin dead neighbors.
const TIGHT_HEAP: u64 = 4 << 20;
/// Tight VRAM heap size for directly used `bufobj` uploaded copies (`UPLOADED`).
const TIGHT_UPLOADED_HEAP: u64 = 2 << 20;
/// Tight VRAM heap size for `Who::HeapViews` `bufobj` uploaded copies (`UPLOADED_HV`),
/// isolating them from direct-hot uploads so L0 demotion releases whole slabs cleanly.
const TIGHT_UPLOADED_HV_HEAP: u64 = 1 << 20;
/// The largest copy placed: one standard heap holds 16 of them, one tight heap 4.
const LARGEST: u64 = 1 << 20;
/// A buffer's placement alignment.
const ALIGN: u64 = 1 << 16;
/// What the heaps kept may hold past twice the copies alive.
const SLACK: u64 = 64 << 20;
/// What VRAM heaps kept may hold past `1.25 * live` under a tight card budget.
const TIGHT_SLACK: u64 = 16 << 20;

/// Heap sizing and growth headroom for one placement pool.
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
    const TIGHT_UPLOADED: Self = Self { heap_bytes: TIGHT_UPLOADED_HEAP, slack_bytes: TIGHT_SLACK, extra_shift: 2 };
    const TIGHT_UPLOADED_HV: Self = Self { heap_bytes: TIGHT_UPLOADED_HV_HEAP, slack_bytes: TIGHT_SLACK, extra_shift: 2 };
}

fn select_policy(shared: bool, tight: bool) -> Policy {
    if !shared && tight { Policy::TIGHT } else { Policy::STANDARD }
}

fn select_uploaded_policy(heap_view: bool, tight: bool) -> Policy {
    if !tight {
        Policy::STANDARD
    } else if heap_view {
        Policy::TIGHT_UPLOADED_HV
    } else {
        Policy::TIGHT_UPLOADED
    }
}

/// Query the card-memory budget strictly outside the slab placement mutexes.
fn policy_for(shared: bool) -> Policy {
    select_policy(shared, !shared && crate::cardmem::tight_budget())
}

fn uploaded_policy(heap_view: bool) -> Policy {
    select_uploaded_policy(heap_view, crate::cardmem::tight_budget())
}

/// The bytes of copies placed and alive, the bytes of the heaps that hold them
/// (with the one placed in now), and the number of live heaps.
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
    heaps: AtomicU64,
}

impl Counts {
    const fn zero() -> Self {
        Self { live: AtomicU64::new(0), kept: AtomicU64::new(0), heaps: AtomicU64::new(0) }
    }

    fn snapshot(&self) -> (u64, u64, u64) {
        (self.live.load(Relaxed), self.kept.load(Relaxed), self.heaps.load(Relaxed))
    }
}

static COUNTS: Counts = Counts::zero();
static UPLOADED_COUNTS: Counts = Counts::zero();
static UPLOADED_HV_COUNTS: Counts = Counts::zero();

/// Lock-free VRAM copy-slab counts (`live`, `kept`, `heaps`) for `cardmem::summary`.
pub(crate) fn counts() -> (u64, u64, u64) {
    COUNTS.snapshot()
}

/// Lock-free VRAM uploaded copy-slab breakdowns (`(direct, heap_view)`), each
/// `(live, kept, heaps)`. Both pools also roll up into [`counts`].
pub(crate) fn uploaded_counts() -> ((u64, u64, u64), (u64, u64, u64)) {
    (UPLOADED_COUNTS.snapshot(), UPLOADED_HV_COUNTS.snapshot())
}

/// A heap's share of `Counts::kept`, given back when the last copy in it,
/// its turn as an open placement heap, and the `ID3D12Heap` itself are gone.
struct Book {
    counts: &'static Counts,
    pool: Option<&'static Counts>,
    bytes: u64,
    /// Live `Placed` handles referencing this heap, kept apart from `Arc`'s
    /// strong count so an `ID3D12Heap` private-data clone does not defeat [`Now::empty`].
    live_refs: AtomicU32,
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(self.bytes, Relaxed);
        self.counts.heaps.fetch_sub(1, Relaxed);
        if let Some(pool) = self.pool {
            pool.kept.fetch_sub(self.bytes, Relaxed);
            pool.heaps.fetch_sub(1, Relaxed);
        }
    }
}

/// A copy's place: kept with the copy, it counts the copy's bytes as alive
/// and its heap as kept until the copy is let go.
pub(crate) struct Placed {
    book: Arc<Book>,
    bytes: u64,
}

impl Placed {
    fn new(book: &Arc<Book>, bytes: u64) -> Self {
        book.live_refs.fetch_add(1, Relaxed);
        book.counts.live.fetch_add(bytes, Relaxed);
        if let Some(pool) = book.pool {
            pool.live.fetch_add(bytes, Relaxed);
        }
        Self { book: book.clone(), bytes }
    }
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.book.counts.live.fetch_sub(self.bytes, Relaxed);
        if let Some(pool) = self.book.pool {
            pool.live.fetch_sub(self.bytes, Relaxed);
        }
        self.book.live_refs.fetch_sub(1, Release);
    }
}

/// Where in a heap of `heap_bytes` whose next free offset is `next` a buffer
/// of `size` bytes goes (the offset, and the next free one after it); `None`
/// if it does not fit.
fn fit_in(next: u64, size: u64, heap_bytes: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= heap_bytes).then_some((at, end))
}

#[cfg(test)]
fn fit(next: u64, size: u64) -> Option<(u64, u64)> {
    fit_in(next, size, HEAP)
}

/// Whether one more heap of `policy.heap_bytes` may be made for a copy of
/// `size` bytes, with `live` bytes of copies alive and `kept` bytes kept.
fn may_grow_with(policy: Policy, live: u64, kept: u64, size: u64) -> bool {
    let projected = live.saturating_add(size);
    let limit = projected
        .saturating_add(projected >> policy.extra_shift)
        .saturating_add(policy.slack_bytes);
    kept.saturating_add(policy.heap_bytes) <= limit
}

/// An open heap being bump-filled, and its next free offset.
struct Now<H> {
    heap: H,
    next: u64,
    book: Arc<Book>,
}

impl<H> Now<H> {
    fn remaining(&self) -> u64 {
        self.book.bytes.saturating_sub(self.next)
    }

    /// True once no live `Placed` copy still references this heap (`Acquire`-ordered).
    fn empty(&mut self) -> bool {
        self.book.live_refs.load(Acquire) == 0
    }
}

/// The open heaps copies are placed in, of `H` (a host heap; a stand-in in the
/// tests). `tail` holds at most one displaced heap with leftover space so a
/// larger (`<= LARGEST`) copy does not discard the tail of a 4 MiB slab.
struct Slabs<H> {
    counts: &'static Counts,
    pool: Option<&'static Counts>,
    now: Option<Now<H>>,
    tail: Option<Now<H>>,
}

impl<H> Slabs<H> {
    const fn new(counts: &'static Counts) -> Self {
        Self { counts, pool: None, now: None, tail: None }
    }

    const fn new_with_pool(counts: &'static Counts, pool: &'static Counts) -> Self {
        Self { counts, pool: Some(pool), now: None, tail: None }
    }

    /// Removes open `now`/`tail` heaps with `live_refs == 0` so the caller can
    /// drop them outside the pool mutex, promoting a surviving `tail` into `now`.
    fn take_empty(&mut self) -> [Option<H>; 2] {
        let mut gone = [None, None];
        if self.tail.as_mut().is_some_and(Now::empty)
            && let Some(t) = self.tail.take()
        {
            push_gone(&mut gone, t.heap);
        }
        if self.now.as_mut().is_some_and(Now::empty)
            && let Some(n) = self.now.take()
        {
            push_gone(&mut gone, n.heap);
        }
        if self.now.is_none() {
            self.now = self.tail.take();
        }
        gone
    }
}

/// Adapted from VODKA #1644 (larpcity/larp #6276, VictoryX-dev/Revive #110).
/// Retired heaps may call into the driver on final release, even if growth failed.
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
    #[cfg(test)]
    fn place(&mut self, size: u64, make: impl FnOnce() -> Option<H>) -> Option<(H, u64, Placed)> {
        self.place_with_gone(size, Policy::STANDARD, |_| make()).placed
    }

    #[cfg(test)]
    fn place_with(
        &mut self,
        size: u64,
        policy: Policy,
        make: impl FnOnce() -> Option<H>,
    ) -> Option<(H, u64, Placed)> {
        self.place_with_gone(size, policy, |_| make()).placed
    }

    /// A heap and an offset in it, never placed before, for a buffer of
    /// `size` bytes, made by `make` if no open heap holds it; `None`
    /// for a copy to commit on its own.
    fn place_with_gone(
        &mut self,
        size: u64,
        policy: Policy,
        make: impl FnOnce(&Arc<Book>) -> Option<H>,
    ) -> Placing<H> {
        let mut out = Placing { placed: None, gone: [None, None] };
        if size == 0 || size > LARGEST.min(policy.heap_bytes) {
            return out;
        }
        let bytes = size.next_multiple_of(ALIGN);
        if bytes > policy.heap_bytes {
            return out;
        }
        let counts = self.counts;

        // Reclaim a leftover tail fragment once all live copies in it are gone
        // instead of letting a new small copy re-pin an almost-full dead heap.
        if self.tail.as_mut().is_some_and(|t| t.remaining() < ALIGN || t.empty())
            && let Some(t) = self.tail.take()
        {
            push_gone(&mut out.gone, t.heap);
        }

        // Prefer the tighter-fitting open heap (draining `tail` first on ties)
        // so leftover fragments finish and retire promptly.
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
        // the lock (`place_owned_with` retries once if that blocked growth).
        if self.now.as_mut().is_some_and(|n| n.remaining() < ALIGN || n.empty())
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
        let Some((at, end)) = fit_in(0, bytes, policy.heap_bytes) else { return out };
        counts.kept.fetch_add(policy.heap_bytes, Relaxed);
        counts.heaps.fetch_add(1, Relaxed);
        if let Some(pool) = self.pool {
            pool.kept.fetch_add(policy.heap_bytes, Relaxed);
            pool.heaps.fetch_add(1, Relaxed);
        }
        let book = Arc::new(Book { counts, pool: self.pool, bytes: policy.heap_bytes, live_refs: AtomicU32::new(0) });
        let Some(heap) = make(&book) else { return out };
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

// Keep VRAM and system-memory budgets separate, keep GPU-owned copies (`SLABS`,
// often transient across frame resets) separate from uploaded buffer objects,
// and split direct-used uploads (`UPLOADED`, 2 MiB tight slabs) from
// `Who::HeapViews`-materialized uploads (`UPLOADED_HV`, 1 MiB tight slabs) so
// direct-hot objects do not pin `UPLOADED_HV` slabs after L0 demotion. A slab
// never reuses a range, so a partial copy starts zeroed.
static SHARED_COUNTS: Counts = Counts::zero();
static SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs::new(&COUNTS));
static UPLOADED: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs::new_with_pool(&COUNTS, &UPLOADED_COUNTS));
static UPLOADED_HV: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs::new_with_pool(&COUNTS, &UPLOADED_HV_COUNTS));
static SHARED: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs::new(&SHARED_COUNTS));

/// Owned-copy slab placement defaults on (VGLALALA, vodka#1634).
fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool(&ON, "LARP_COPY_SLAB", "owned-copy slab heaps")
}

fn trim_empty_in<H>(pool: &Mutex<Slabs<H>>) {
    let gone = pool.lock().unwrap_or_else(|e| e.into_inner()).take_empty();
    drop(gone);
}

/// Drops empty open (`now`/`tail`) slab heaps across all four pools strictly
/// outside their pool mutexes. Heaps still pinned by a live placed resource
/// stay alive via `poolheap::hold` and keep `Counts::kept` tracked via `BookTag`.
pub(crate) fn trim_empty() {
    for pool in [&SLABS, &UPLOADED, &UPLOADED_HV, &SHARED] {
        trim_empty_in(pool);
    }
}

/// A fresh range for an owned copy, or None to commit on its own.
pub(crate) fn place(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    if !enabled() {
        return None;
    }
    let policy = policy_for(false);
    place_owned_with(&SLABS, size, true, policy, |book| make(false, policy.heap_bytes, book))
}

#[cfg(test)]
fn place_owned<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    enabled: bool,
    policy: Policy,
    make: impl FnOnce() -> Option<H>,
) -> Option<(H, u64, Placed)> {
    place_owned_with(slabs, size, enabled, policy, |_| make())
}

fn place_owned_with<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    enabled: bool,
    policy: Policy,
    make: impl FnOnce(&Arc<Book>) -> Option<H>,
) -> Option<(H, u64, Placed)> {
    if !enabled {
        return None;
    }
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
    // growth was skipped before calling `make` (not after `make` failed).
    let Some(make) = make else {
        return None;
    };
    let out = slabs.lock().unwrap_or_else(|e| e.into_inner()).place_with_gone(size, policy, make);
    drop(out.gone);
    out.placed
}

fn shadow_slabs_enabled(size: u64) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    size != 0 && size <= LARGEST && crate::perf_flags::env_bool(&ON, "LARP_SHADOW_SLABS", "pool small shadow buffers")
}

fn shadow_buffer_in(
    slabs: &Mutex<Slabs<ID3D12Heap>>,
    policy: Policy,
    shared: bool,
    size: u64,
) -> Option<(windows::Win32::Graphics::Direct3D12::ID3D12Resource, Placed)> {
    let (heap, offset, placed) = place_owned_with(slabs, size, true, policy, |book| make(shared, policy.heap_bytes, book))?;
    let buffer = crate::host::host()?.uav_buffer_from(&heap, offset, size)?;
    if !crate::poolheap::hold(&buffer, &heap) {
        return None;
    }
    crate::host::note_buffer(if shared { "shared" } else { "unordered access" }, &buffer, size);
    Some((buffer, placed))
}

/// Adapted from larpcity/larp#5400. Retain the heap on the resource
/// itself before publishing it, including when it is a staging buffer
/// whose lifetime can extend past the shadow's.
pub(crate) fn shadow_buffer(size: u64, shared: bool) -> Option<(windows::Win32::Graphics::Direct3D12::ID3D12Resource, Placed)> {
    if !shadow_slabs_enabled(size) {
        return None;
    }
    if shared {
        shadow_buffer_in(&SHARED, policy_for(true), true, size)
    } else {
        if !enabled() {
            return None;
        }
        shadow_buffer_in(&UPLOADED, uploaded_policy(false), false, size)
    }
}

/// Places a VRAM uploaded `bufobj` copy in `UPLOADED_HV` when first requested
/// by `By::HeapPass` (1 MiB tight slabs) or `UPLOADED` otherwise (2 MiB tight slabs).
pub(crate) fn uploaded_buffer(
    size: u64,
    heap_view: bool,
) -> Option<(windows::Win32::Graphics::Direct3D12::ID3D12Resource, Placed)> {
    if !shadow_slabs_enabled(size) || !enabled() {
        return None;
    }
    let pool = if heap_view { &UPLOADED_HV } else { &UPLOADED };
    shadow_buffer_in(pool, uploaded_policy(heap_view), false, size)
}

fn properties(shared: bool) -> D3D12_HEAP_PROPERTIES {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0,
    };
    if shared {
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        }
    } else {
        D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
    }
}

/// Private-data key attaching a slab's [`Book`] to its `ID3D12Heap` so
/// `Counts::kept` and `Counts::heaps` match actual host heap lifetime even when
/// a placed resource outlives its `Shadow`.
const BOOK_TAG_KEY: GUID = GUID::from_u128(0x4a91_7e3c_82b4_4d19_a605_3f8c_19e4_b27d);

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
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: caller's pointers; `this` is a live `BookTag`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                BookTag::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: `this` is a live `BookTag`.
        unsafe { &*this.cast::<BookTag>() }.refs.fetch_add(1, Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: `this` is a live `BookTag`.
        let left = unsafe { &*this.cast::<BookTag>() }.refs.fetch_sub(1, AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference, created by `Box::into_raw` in `attach_book`.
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
    // SAFETY: first field of `BookTag` is `IUnknown`'s method table; `unknown` owns the initial ref.
    let unknown = unsafe { IUnknown::from_raw(tag.cast()) };
    // SAFETY: live heap; the host retains its own ref and releases it when destroying `heap`.
    match unsafe { heap.SetPrivateDataInterface(&BOOK_TAG_KEY, &unknown) } {
        Ok(()) => true,
        Err(error) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(%error, "host copies: slab heap took no private-data tag; committing on its own (said once)");
            });
            false
        }
    }
}

fn make(shared: bool, heap_bytes: u64, book: &Arc<Book>) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    let counts = if shared { &SHARED_COUNTS } else { &COUNTS };
    if !shared && heap_bytes != HEAP {
        static LOGGED_TIGHT: std::sync::Once = std::sync::Once::new();
        LOGGED_TIGHT.call_once(|| {
            tracing::info!(
                heap_mb = TIGHT_HEAP >> 20,
                uploaded_mb = TIGHT_UPLOADED_HEAP >> 20,
                uploaded_hv_mb = TIGHT_UPLOADED_HV_HEAP >> 20,
                slack_mb = TIGHT_SLACK >> 20,
                "host copies: tight VRAM budget, using compact copy slab heaps (1.25x live + slack)"
            );
        });
    }
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: heap_bytes,
        Properties: properties(shared),
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
        SAID[usize::from(shared)].call_once(|| {
            tracing::warn!(error = ?made.err(), shared, heap_mb = heap_bytes >> 20, "host copies: no heap to place them in: each is made on its own (said once)")
        });
        return None;
    };
    if !attach_book(&heap, book) {
        return None;
    }
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::host::name(&heap, || if shared { "shared buffer copies".to_owned() } else { "GPU buffer copies".to_owned() });
    tracing::debug!(
        shared,
        heap_mb = heap_bytes >> 20,
        live_mb = counts.live.load(Relaxed) >> 20,
        kept_mb = counts.kept.load(Relaxed) >> 20,
        "host copies: a heap made for buffer copies"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    #[test]
    fn replaced_heap_releases_after_unlock_even_when_growth_fails() {
        use std::sync::Weak;

        struct Probe(Weak<Mutex<Slabs<Arc<Probe>>>>, Arc<AtomicU64>);
        impl Drop for Probe {
            fn drop(&mut self) {
                if let Some(slabs) = self.0.upgrade() {
                    assert!(slabs.try_lock().is_ok(), "heap released under the placement lock");
                    self.1.fetch_add(1, Relaxed);
                }
            }
        }

        for grow in [true, false] {
            let c = counts();
            let slabs = Arc::new(Mutex::new(Slabs::new(c)));
            let released = Arc::new(AtomicU64::new(0));
            let make = || Arc::new(Probe(Arc::downgrade(&slabs), released.clone()));
            drop(place_owned(&slabs, ALIGN, true, Policy::STANDARD, || Some(make())).unwrap());
            slabs.lock().unwrap().now.as_mut().unwrap().next = HEAP;
            let next = place_owned(&slabs, ALIGN, true, Policy::STANDARD, || grow.then(make));
            assert_eq!(released.load(Relaxed), 1);
            assert_eq!(next.is_some(), grow);
            assert_eq!(slabs.lock().unwrap().now.is_some(), grow);
            assert_eq!(c.kept.load(Relaxed), if grow { HEAP } else { 0 });
            assert_eq!(c.live.load(Relaxed), if grow { ALIGN } else { 0 });
        }
    }

    #[test]
    fn failed_growth_preserves_outstanding_placements_and_allows_retry() {
        let c = counts();
        let slabs = Mutex::new(Slabs::new(c));
        let old = place_owned(&slabs, ALIGN, true, Policy::STANDARD, || Some(1)).unwrap();
        slabs.lock().unwrap().now.as_mut().unwrap().next = HEAP;
        assert!(place_owned(&slabs, ALIGN, true, Policy::STANDARD, || None).is_none());
        assert_eq!((c.kept.load(Relaxed), c.live.load(Relaxed)), (HEAP, ALIGN));
        let new = place_owned(&slabs, ALIGN, true, Policy::STANDARD, || Some(2)).unwrap();
        assert_eq!((new.0, new.1), (2, 0));
        assert_eq!(c.kept.load(Relaxed), 2 * HEAP);
        drop(old);
        assert_eq!((c.kept.load(Relaxed), c.live.load(Relaxed)), (HEAP, ALIGN));
    }

    #[test]
    fn disabled_copy_slabs_fall_back_without_allocating_or_consuming_a_range() {
        let c = counts();
        let slabs = Mutex::new(Slabs::new(c));
        assert!(place_owned(&slabs, ALIGN, false, Policy::STANDARD, || unreachable!()).is_none());
        assert!(place_owned(&slabs, ALIGN, true, Policy::STANDARD, || None).is_none());
        let a = place_owned(&slabs, ALIGN, true, Policy::STANDARD, || Some(1u32)).unwrap();
        assert!(place_owned(&slabs, ALIGN, false, Policy::STANDARD, || unreachable!()).is_none());
        let b = place_owned(&slabs, ALIGN, true, Policy::STANDARD, || unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed)), (2 * ALIGN, HEAP));
    }

    #[test]
    fn shared_placements_match_the_committed_buffer_mapping_and_have_their_own_budget() {
        use windows::Win32::Graphics::Direct3D12::*;
        let shared = properties(true);
        assert_eq!(shared.Type, D3D12_HEAP_TYPE_CUSTOM);
        assert_eq!(shared.CPUPageProperty, D3D12_CPU_PAGE_PROPERTY_WRITE_BACK);
        assert_eq!(shared.MemoryPoolPreference, D3D12_MEMORY_POOL_L0);
        assert_eq!(properties(false).Type, D3D12_HEAP_TYPE_DEFAULT);
        assert!(!std::ptr::eq(&COUNTS, &SHARED_COUNTS));
        assert!(shadow_buffer(0, true).is_none());
        assert!(shadow_buffer(LARGEST + 1, false).is_none());
    }

    #[test]
    fn copies_are_placed_one_after_another_on_64_kib() {
        assert_eq!(fit(0, 1), Some((0, ALIGN)));
        assert_eq!(fit(ALIGN, 3 * ALIGN), Some((ALIGN, 4 * ALIGN)));
        assert_eq!(fit(ALIGN + 1, ALIGN), Some((2 * ALIGN, 3 * ALIGN)));
    }

    #[test]
    fn a_copy_that_does_not_fit_asks_for_a_new_heap() {
        assert_eq!(fit(HEAP - ALIGN, ALIGN), Some((HEAP - ALIGN, HEAP)));
        assert_eq!(fit(HEAP - ALIGN, ALIGN + 1), None);
        assert_eq!(fit(HEAP, 1), None);
        assert_eq!(fit(u64::MAX - 1, ALIGN), None);
    }

    #[test]
    fn the_largest_copy_fits_a_fresh_heap_many_times() {
        const { assert!(LARGEST <= HEAP / 16) };
        const { assert!(LARGEST <= TIGHT_HEAP / 4) };
        const { assert!(TIGHT_HEAP % ALIGN == 0) };
        assert_eq!(fit(0, LARGEST), Some((0, LARGEST)));
        assert_eq!(fit_in(0, LARGEST, TIGHT_HEAP), Some((0, LARGEST)));
    }

    #[test]
    fn copies_and_heaps_are_counted_until_let_go() {
        let c = counts();
        let mut slabs = Slabs::<u32>::new(c);
        let a = slabs.place(1, || Some(1)).unwrap();
        let b = slabs.place(ALIGN + 1, || unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!(
            (c.live.load(Relaxed), c.kept.load(Relaxed)),
            (3 * ALIGN, HEAP)
        );
        assert!(slabs.place(LARGEST + 1, || unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.live.load(Relaxed), 0);
        // The heap placed in now is still kept.
        assert_eq!(c.kept.load(Relaxed), HEAP);
        slabs.now = None;
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// Places 200,000 copies of 64 KiB under `policy`, the `n`th let go `life(n)`
    /// copies later (never for `None`), and checks after each that `kept` stays
    /// within the policy bound plus one heap. Returns the copies placed, those
    /// left to commit, and the bytes of copies alive and of heaps kept at the end.
    fn churn_with(policy: Policy, life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        let c = counts();
        let mut slabs = Slabs::<u32>::new(c);
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match slabs.place_with(ALIGN, policy, || Some(n)) {
                Some((_, _, p)) => {
                    placed += 1;
                    match life(n) {
                        Some(l) => alive.entry(n + l.max(1)).or_default().push(p),
                        None => forever.push(p),
                    }
                }
                None => committed += 1,
            }
            let (live, kept) = (c.live.load(Relaxed), c.kept.load(Relaxed));
            most = most.max(live);
            let limit = most + (most >> policy.extra_shift) + policy.slack_bytes + policy.heap_bytes;
            assert!(
                kept <= limit,
                "kept {kept} exceeded limit {limit} (most alive {most}) at {n}"
            );
        }
        (
            placed,
            committed,
            c.live.load(Relaxed),
            c.kept.load(Relaxed),
        )
    }

    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        churn_with(Policy::STANDARD, life)
    }

    /// Copies let go after a few hundred others, as a frame's are: all are
    /// placed.
    #[test]
    fn short_lived_copies_are_all_placed() {
        let (placed, committed, _, kept) = churn(|n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        // The copies of about two heaps alive at the end.
        assert!(kept <= 3 * HEAP, "kept {kept}");
    }

    /// Lifetimes from one copy to about 100,000, spread: the heaps kept stay
    /// within the bound, and every copy is placed or committed.
    #[test]
    fn staggered_lifetimes_stay_within_the_bound() {
        let (placed, committed, _, _) = churn(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(placed + committed, 200_000);
    }

    /// One copy in seven kept for good pins every heap: past the bound the
    /// rest are committed on their own, and the heaps kept stay within it.
    #[test]
    fn copies_kept_for_good_fall_back_to_their_own_buffers() {
        let (placed, committed, _, _) = churn(|n| (n % 7 != 0).then_some(300));
        assert!(
            placed > 0 && committed > 0,
            "placed {placed} committed {committed}"
        );
    }

    #[test]
    fn tight_policy_applies_only_to_vram_under_tight_budget() {
        assert_eq!(select_policy(false, true), Policy::TIGHT);
        assert_eq!(select_policy(false, false), Policy::STANDARD);
        assert_eq!(select_policy(true, true), Policy::STANDARD);
        assert_eq!(select_policy(true, false), Policy::STANDARD);
        assert_eq!(Policy::TIGHT.heap_bytes, 4 << 20);
        assert_eq!(Policy::TIGHT.slack_bytes, 16 << 20);

        let live = 400 << 20;
        // Tight cap at 400 MiB live: 400 + 100 + 16 = 516 MiB (vs 864 MiB standard).
        assert!(may_grow_with(Policy::TIGHT, live, 512 << 20, 0));
        assert!(!may_grow_with(Policy::TIGHT, live, 516 << 20, 0));
        assert!(may_grow_with(Policy::STANDARD, live, 848 << 20, 0));
        assert!(!may_grow_with(Policy::STANDARD, live, 864 << 20, 0));
        // Overflow-safe at extreme inputs.
        assert!(!may_grow_with(Policy::TIGHT, 0, u64::MAX, ALIGN));
        assert!(may_grow_with(Policy::TIGHT, u64::MAX, u64::MAX - TIGHT_HEAP, ALIGN));
    }

    #[test]
    fn tight_policy_places_short_lived_and_curbs_pinned_vram() {
        let (placed, committed, _, kept) = churn_with(Policy::TIGHT, |n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        assert!(kept <= 10 * TIGHT_HEAP, "kept {kept}");

        let (sp, sc, _, _) = churn_with(Policy::TIGHT, |n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(sp + sc, 200_000);

        // 1% permanent anchors: tight policy cuts retained dead VRAM vs standard.
        let (_, _, _, std_kept) = churn_with(Policy::STANDARD, |n| (n % 100 != 0).then_some(300));
        let (tight_placed, _, _, tight_kept) = churn_with(Policy::TIGHT, |n| (n % 100 != 0).then_some(300));
        assert!(tight_placed > 0);
        assert!(tight_kept < std_kept, "tight {tight_kept} should be < standard {std_kept}");
    }

    #[test]
    fn oversized_copies_fall_back_without_allocating_or_evicting_open_heap() {
        let c = counts();
        let tiny = Policy { heap_bytes: 256 << 10, slack_bytes: 1 << 20, extra_shift: 2 };
        let mut slabs = Slabs::<u32>::new(c);
        let a = slabs.place_with(ALIGN, tiny, || Some(1)).unwrap();
        assert!(slabs.place_with(0, tiny, || unreachable!()).is_none());
        assert!(slabs.place_with(tiny.heap_bytes + 1, tiny, || unreachable!()).is_none());
        assert!(slabs.place_with(LARGEST, tiny, || unreachable!()).is_none());
        assert!(slabs.place_with(LARGEST + 1, Policy::TIGHT, || unreachable!()).is_none());
        // Unaligned heap_bytes still rejects requests whose rounded size exceeds capacity.
        let odd = Policy { heap_bytes: ALIGN + (ALIGN / 2), slack_bytes: 1 << 20, extra_shift: 2 };
        assert!(slabs.place_with(ALIGN + 1, odd, || unreachable!()).is_none());
        // Existing open heap stayed intact for a subsequent small copy.
        let b = slabs.place_with(ALIGN, tiny, || unreachable!()).unwrap();
        assert_eq!((b.0, b.1), (1, ALIGN));
        drop((a, b));
    }

    #[test]
    fn tail_heap_reclaims_leftover_space_and_drops_when_empty() {
        let c = counts();
        let mut slabs = Slabs::<u32>::new(c);
        let mut first_heap = Vec::new();
        for _ in 0..56 {
            first_heap.push(slabs.place_with(ALIGN, Policy::TIGHT, || Some(1)).unwrap());
        }
        // 3.5 MiB used (512 KiB left). A 1 MiB copy opens heap 2 and keeps heap 1 in `tail`.
        let big = slabs.place_with(LARGEST, Policy::TIGHT, || Some(2)).unwrap();
        assert_eq!((big.0, big.1), (2, 0));
        assert!(slabs.tail.is_some());
        // A 512 KiB copy drains the exact leftover tail of heap 1 and retires it.
        let fill = slabs.place_with(8 * ALIGN, Policy::TIGHT, || unreachable!()).unwrap();
        assert_eq!((fill.0, fill.1), (1, 56 * ALIGN));
        assert!(slabs.tail.is_none());
        drop((first_heap, fill));
        assert_eq!(c.kept.load(Relaxed), TIGHT_HEAP);

        // Now repeat with a tail whose copies all die: the next placement drops it instead of re-pinning.
        let mut heap2_rest = Vec::new();
        for _ in 0..40 {
            heap2_rest.push(slabs.place_with(ALIGN, Policy::TIGHT, || unreachable!()).unwrap());
        }
        let big3 = slabs.place_with(LARGEST, Policy::TIGHT, || Some(3)).unwrap();
        assert_eq!(big3.0, 3);
        assert_eq!(c.kept.load(Relaxed), 2 * TIGHT_HEAP);
        drop((big, heap2_rest));
        // Next small copy must retire empty tail (heap 2) and place into heap 3.
        let after = slabs.place_with(ALIGN, Policy::TIGHT, || unreachable!()).unwrap();
        assert_eq!((after.0, after.1), (3, LARGEST));
        assert!(slabs.tail.is_none());
        assert_eq!(c.kept.load(Relaxed), TIGHT_HEAP);
        drop((big3, after));
    }

    #[test]
    fn full_heap_and_tail_eviction_release_after_unlock() {
        use std::sync::Weak;

        struct Probe(u32, Weak<Mutex<Slabs<Arc<Probe>>>>, Arc<AtomicU64>);
        impl Drop for Probe {
            fn drop(&mut self) {
                if let Some(slabs) = self.1.upgrade() {
                    assert!(slabs.try_lock().is_ok(), "heap {} released under lock", self.0);
                    self.2.fetch_add(1, Relaxed);
                }
            }
        }

        let c = counts();
        let slabs = Arc::new(Mutex::new(Slabs::new(c)));
        let released = Arc::new(AtomicU64::new(0));
        let make = |id| Arc::new(Probe(id, Arc::downgrade(&slabs), released.clone()));

        // Fill heap 1 completely (64 * 64 KiB = 4 MiB); it retires immediately on the 64th copy.
        let mut all = Vec::new();
        for _ in 0..64 {
            all.push(place_owned(&slabs, ALIGN, true, Policy::TIGHT, || Some(make(1))).unwrap());
        }
        assert!(slabs.lock().unwrap().now.is_none());
        assert_eq!(c.kept.load(Relaxed), TIGHT_HEAP);
        drop(all);
        assert_eq!(c.kept.load(Relaxed), 0);
        assert_eq!(released.load(Relaxed), 1);

        // Leave 512 KiB on heap 2, 256 KiB on heap 3, then open heap 4 so heap 3 (smaller tail) evicts.
        let h2 = place_owned(&slabs, TIGHT_HEAP - 8 * ALIGN, true, Policy::TIGHT, || Some(make(2)));
        assert!(h2.is_none()); // > LARGEST, safely skipped.
        let mut keep2 = Vec::new();
        for _ in 0..3 {
            keep2.push(place_owned(&slabs, LARGEST, true, Policy::TIGHT, || Some(make(2))).unwrap());
        }
        keep2.push(place_owned(&slabs, 8 * ALIGN, true, Policy::TIGHT, || unreachable!()).unwrap());
        let mut keep3 = Vec::new();
        for _ in 0..3 {
            keep3.push(place_owned(&slabs, LARGEST, true, Policy::TIGHT, || Some(make(3))).unwrap());
        }
        keep3.push(place_owned(&slabs, 12 * ALIGN, true, Policy::TIGHT, || unreachable!()).unwrap());
        let keep4 = place_owned(&slabs, LARGEST, true, Policy::TIGHT, || Some(make(4))).unwrap();
        assert_eq!(keep4.0.0, 4);
        // Heap 2 (512 KiB left) beats heap 3 (256 KiB left) as the retained tail.
        let next_small = place_owned(&slabs, 4 * ALIGN, true, Policy::TIGHT, || unreachable!()).unwrap();
        assert_eq!(next_small.0.0, 2);
        drop((keep2, keep3, keep4, next_small));
    }

    #[test]
    fn mixed_heap_sizes_track_kept_bytes_and_never_place_past_capacity() {
        let c = counts();
        let mut slabs = Slabs::<u32>::new(c);
        // Start with a 4 MiB tight heap, then switch policy to 16 MiB standard.
        let mut small = Vec::new();
        for _ in 0..4 {
            small.push(slabs.place_with(LARGEST, Policy::TIGHT, || Some(1)).unwrap());
        }
        assert_eq!(c.kept.load(Relaxed), TIGHT_HEAP);
        // 5th copy must open a new heap (never place at offset 4 MiB inside a 4 MiB heap).
        let big = slabs.place_with(LARGEST, Policy::STANDARD, || Some(2)).unwrap();
        assert_eq!((big.0, big.1), (2, 0));
        assert_eq!(c.kept.load(Relaxed), TIGHT_HEAP + HEAP);
        drop(small);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        // Switching back to tight must still respect the 16 MiB open heap's accounting.
        let more = slabs.place_with(LARGEST, Policy::TIGHT, || unreachable!()).unwrap();
        assert_eq!((more.0, more.1), (2, LARGEST));
        slabs.now = None;
        drop((big, more));
        assert_eq!(c.kept.load(Relaxed), 0);
        assert_eq!(c.live.load(Relaxed), 0);
    }

    #[test]
    fn separate_pools_sharing_counts_do_not_pin_each_other() {
        let c = counts();
        let mut owned = Slabs::<u32>::new(c);
        let mut uploaded = Slabs::<u32>::new(c);
        let mut anchors = Vec::new();
        let mut transient = Vec::new();
        let mut next_id = 1u32;
        for i in 0..256u32 {
            let p = owned.place_with(ALIGN, Policy::TIGHT, || { next_id += 1; Some(next_id) }).unwrap();
            transient.push(p);
            if i % 32 == 0 {
                let a = uploaded.place_with(ALIGN, Policy::TIGHT, || { next_id += 1; Some(next_id) }).unwrap();
                anchors.push(a);
            }
        }
        assert_eq!(c.kept.load(Relaxed), 5 * TIGHT_HEAP);
        drop(transient);
        // All four transient `owned` heaps released immediately; only one `uploaded` heap stays.
        assert_eq!(c.kept.load(Relaxed), TIGHT_HEAP);
        assert_eq!(c.live.load(Relaxed), 8 * ALIGN);
        drop(anchors);
    }

    #[test]
    fn empty_and_kept_follow_external_book_tag_and_rollback_on_failure() {
        let c = counts();
        let mut slabs = Slabs::<u32>::new(c);

        // Failed creation rolls back kept and heaps immediately.
        assert!(slabs.place_with_gone(ALIGN, Policy::TIGHT, |_| None).placed.is_none());
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed), c.heaps.load(Relaxed)), (0, 0, 0));

        // External `Arc<Book>` clone simulates `BookTag` attached to `ID3D12Heap`.
        let mut tag1 = None;
        let first = slabs
            .place_with_gone(ALIGN, Policy::TIGHT, |book| {
                tag1 = Some(book.clone());
                Some(1)
            })
            .placed
            .unwrap();
        let tag1 = tag1.expect("captured first book tag");
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed), c.heaps.load(Relaxed)), (ALIGN, TIGHT_HEAP, 1));
        assert!(!slabs.now.as_mut().unwrap().empty());

        // Dropping the only `Placed` marks `now` empty while `tag1` keeps `kept`/`heaps` accounted.
        drop(first);
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed), c.heaps.load(Relaxed)), (0, TIGHT_HEAP, 1));
        assert!(slabs.now.as_mut().unwrap().empty());

        // Next non-fitting copy retires the empty `now` instead of saving it in `tail`.
        slabs.now.as_mut().unwrap().next = TIGHT_HEAP - ALIGN;
        let mut tag2 = None;
        let second = slabs
            .place_with_gone(2 * ALIGN, Policy::TIGHT, |book| {
                tag2 = Some(book.clone());
                Some(2)
            })
            .placed
            .unwrap();
        let tag2 = tag2.expect("captured second book tag");
        assert_eq!(second.0, 2);
        assert!(slabs.tail.is_none());
        assert_eq!((c.kept.load(Relaxed), c.heaps.load(Relaxed)), (2 * TIGHT_HEAP, 2));

        // Heap 1 leaves `kept`/`heaps` only once its external COM tag drops.
        drop(tag1);
        assert_eq!((c.kept.load(Relaxed), c.heaps.load(Relaxed)), (TIGHT_HEAP, 1));
        drop(second);
        slabs.now = None;
        assert_eq!((c.kept.load(Relaxed), c.heaps.load(Relaxed)), (TIGHT_HEAP, 1));
        drop(tag2);
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed), c.heaps.load(Relaxed)), (0, 0, 0));
    }

    #[test]
    fn retries_once_after_dropping_unpinned_tagged_heap_at_ceiling() {
        #[derive(Clone)]
        struct Tagged(u32, Arc<Book>);

        let c = counts();
        let slabs = Mutex::new(Slabs::<Tagged>::new(c));
        let policy = Policy { heap_bytes: TIGHT_HEAP, slack_bytes: TIGHT_HEAP, extra_shift: 2 };

        let first = place_owned_with(&slabs, ALIGN, true, policy, |b| Some(Tagged(1, b.clone()))).unwrap();
        drop(first);
        slabs.lock().unwrap().now.as_mut().unwrap().next = TIGHT_HEAP - ALIGN;

        // First attempt hits the ceiling while `out.gone` still holds `Tagged(1, _)`;
        // after dropping it unlocked, the single retry succeeds.
        let mut calls = 0u32;
        let second = place_owned_with(&slabs, 2 * ALIGN, true, policy, |b| {
            calls += 1;
            Some(Tagged(2, b.clone()))
        })
        .unwrap();
        assert_eq!((calls, second.0.0), (1, 2));
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed), c.heaps.load(Relaxed)), (2 * ALIGN, TIGHT_HEAP, 1));

        // While an external reference still pins the retired heap, the retry stays at the ceiling.
        let pin = second.0.1.clone();
        drop(second);
        slabs.lock().unwrap().now.as_mut().unwrap().next = TIGHT_HEAP - ALIGN;
        let mut pinned_calls = 0u32;
        assert!(
            place_owned_with(&slabs, 2 * ALIGN, true, policy, |b| {
                pinned_calls += 1;
                Some(Tagged(3, b.clone()))
            })
            .is_none()
        );
        assert_eq!(pinned_calls, 0);
        drop(pin);
        assert_eq!((c.kept.load(Relaxed), c.heaps.load(Relaxed)), (0, 0));

        // When `make` itself ran and failed on a retiring call, do not retry it a second time.
        let third = place_owned_with(&slabs, ALIGN, true, Policy::TIGHT, |b| Some(Tagged(4, b.clone()))).unwrap();
        drop(third);
        slabs.lock().unwrap().now.as_mut().unwrap().next = TIGHT_HEAP - ALIGN;
        let mut fail_calls = 0u32;
        assert!(
            place_owned_with(&slabs, 2 * ALIGN, true, Policy::TIGHT, |_| {
                fail_calls += 1;
                None
            })
            .is_none()
        );
        assert_eq!(fail_calls, 1);
    }

    #[test]
    fn trim_empty_drops_empty_now_and_tail_outside_mutex_and_promotes_live_tail() {
        #[derive(Clone)]
        struct Tagged {
            id: u32,
            _book: Arc<Book>,
        }

        let c = counts();
        let slabs = Mutex::new(Slabs::<Tagged>::new(c));
        let policy = Policy { heap_bytes: TIGHT_HEAP, slack_bytes: 4 * TIGHT_HEAP, extra_shift: 2 };

        // Live `now` stays untouched.
        let p1 = place_owned_with(&slabs, ALIGN, true, policy, |b| Some(Tagged { id: 1, _book: b.clone() })).unwrap();
        trim_empty_in(&slabs);
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed), c.heaps.load(Relaxed)), (ALIGN, TIGHT_HEAP, 1));
        assert_eq!(slabs.lock().unwrap().now.as_ref().map(|n| n.heap.id), Some(1));

        // Displace `now` (id 1) into `tail`, then empty `now` (id 2): `now` drops and `tail` promotes.
        slabs.lock().unwrap().now.as_mut().unwrap().next = TIGHT_HEAP - ALIGN;
        let p2 = place_owned_with(&slabs, 2 * ALIGN, true, policy, |b| Some(Tagged { id: 2, _book: b.clone() })).unwrap();
        assert_eq!(slabs.lock().unwrap().now.as_ref().map(|n| n.heap.id), Some(2));
        assert_eq!(slabs.lock().unwrap().tail.as_ref().map(|n| n.heap.id), Some(1));
        drop(p2);
        trim_empty_in(&slabs);
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed), c.heaps.load(Relaxed)), (ALIGN, TIGHT_HEAP, 1));
        assert_eq!(slabs.lock().unwrap().now.as_ref().map(|n| n.heap.id), Some(1));
        assert!(slabs.lock().unwrap().tail.is_none());

        // Displace id 1 into `tail` again, empty `tail` while `now` (id 3) stays live: only `tail` drops.
        slabs.lock().unwrap().now.as_mut().unwrap().next = TIGHT_HEAP - ALIGN;
        let p3 = place_owned_with(&slabs, 2 * ALIGN, true, policy, |b| Some(Tagged { id: 3, _book: b.clone() })).unwrap();
        drop(p1);
        trim_empty_in(&slabs);
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed), c.heaps.load(Relaxed)), (2 * ALIGN, TIGHT_HEAP, 1));
        assert_eq!(slabs.lock().unwrap().now.as_ref().map(|n| n.heap.id), Some(3));
        assert!(slabs.lock().unwrap().tail.is_none());

        // An externally pinned heap leaves the open slot, while `kept`/`heaps` wait for the pin to drop.
        let pin = p3.0._book.clone();
        drop(p3);
        trim_empty_in(&slabs);
        assert!(slabs.lock().unwrap().now.is_none());
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed), c.heaps.load(Relaxed)), (0, TIGHT_HEAP, 1));
        drop(pin);
        assert_eq!((c.kept.load(Relaxed), c.heaps.load(Relaxed)), (0, 0));

        // Verify both `now` and `tail` drop strictly after the pool mutex is released.
        #[derive(Clone)]
        struct CheckUnlocked {
            _inner: Arc<CheckUnlockedInner>,
        }
        struct CheckUnlockedInner {
            pool: std::sync::Weak<Mutex<Slabs<CheckUnlocked>>>,
            drops: Arc<AtomicU32>,
        }
        impl Drop for CheckUnlockedInner {
            fn drop(&mut self) {
                if let Some(pool) = self.pool.upgrade() {
                    assert!(pool.try_lock().is_ok(), "empty slab heap dropped while pool mutex was held");
                    self.drops.fetch_add(1, Relaxed);
                }
            }
        }
        let drops = Arc::new(AtomicU32::new(0));
        let pool = Arc::new(Mutex::new(Slabs::<CheckUnlocked>::new(counts())));
        let weak = std::sync::Arc::downgrade(&pool);
        let make = || Some(CheckUnlocked { _inner: Arc::new(CheckUnlockedInner { pool: weak.clone(), drops: drops.clone() }) });
        let a = place_owned_with(pool.as_ref(), ALIGN, true, policy, |_| make()).unwrap();
        pool.lock().unwrap().now.as_mut().unwrap().next = TIGHT_HEAP - ALIGN;
        let b = place_owned_with(pool.as_ref(), 2 * ALIGN, true, policy, |_| make()).unwrap();
        drop((a, b));
        trim_empty_in(pool.as_ref());
        assert!(pool.lock().unwrap().now.is_none());
        assert!(pool.lock().unwrap().tail.is_none());
        assert_eq!(drops.load(Relaxed), 2);
    }

    #[test]
    fn uploaded_policies_and_pool_split_track_totals_and_breakdowns() {
        const { assert!(TIGHT_UPLOADED_HEAP % ALIGN == 0) };
        const { assert!(TIGHT_UPLOADED_HV_HEAP % ALIGN == 0) };
        const { assert!(LARGEST <= TIGHT_UPLOADED_HV_HEAP) };
        assert_eq!(select_uploaded_policy(false, false), Policy::STANDARD);
        assert_eq!(select_uploaded_policy(true, false), Policy::STANDARD);
        assert_eq!(select_uploaded_policy(false, true), Policy::TIGHT_UPLOADED);
        assert_eq!(select_uploaded_policy(true, true), Policy::TIGHT_UPLOADED_HV);
        assert_eq!(Policy::TIGHT_UPLOADED.heap_bytes, 2 << 20);
        assert_eq!(Policy::TIGHT_UPLOADED_HV.heap_bytes, 1 << 20);
        assert!(!std::ptr::eq(&COUNTS, &UPLOADED_COUNTS));
        assert!(!std::ptr::eq(&COUNTS, &UPLOADED_HV_COUNTS));
        assert!(!std::ptr::eq(&UPLOADED_COUNTS, &UPLOADED_HV_COUNTS));
        assert!(uploaded_buffer(0, true).is_none());
        assert!(uploaded_buffer(LARGEST + 1, true).is_none());

        let total = counts();
        let up_counts = counts();
        let hv_counts = counts();
        let mut up = Slabs::<u32>::new_with_pool(total, up_counts);
        let mut hv = Slabs::<u32>::new_with_pool(total, hv_counts);

        // Failed make rolls back both total and pool breakdown.
        assert!(hv.place_with_gone(ALIGN, Policy::TIGHT_UPLOADED_HV, |_| None).placed.is_none());
        assert_eq!(total.snapshot(), (0, 0, 0));
        assert_eq!(hv_counts.snapshot(), (0, 0, 0));

        let mut next_id = 1u32;
        let mut hv_items = Vec::new();
        for _ in 0..32 {
            hv_items.push(hv.place_with(ALIGN, Policy::TIGHT_UPLOADED_HV, || { next_id += 1; Some(next_id) }).unwrap());
        }
        let direct = up.place_with(ALIGN, Policy::TIGHT_UPLOADED, || { next_id += 1; Some(next_id) }).unwrap();
        assert_eq!(hv_counts.snapshot(), (2 << 20, 2 << 20, 2));
        assert_eq!(up_counts.snapshot(), (ALIGN, 2 << 20, 1));
        assert_eq!(total.snapshot(), ((2 << 20) + ALIGN, 4 << 20, 3));

        // Dropping all HV copies releases both 1 MiB HV heaps while the direct copy stays pinned.
        drop(hv_items);
        assert_eq!(hv_counts.snapshot(), (0, 0, 0));
        assert_eq!(up_counts.snapshot(), (ALIGN, 2 << 20, 1));
        assert_eq!(total.snapshot(), (ALIGN, 2 << 20, 1));

        // A 1 MiB LARGEST copy fits a fresh 1 MiB HV slab and retires it immediately.
        let keep = hv.place_with(ALIGN, Policy::TIGHT_UPLOADED_HV, || { next_id += 1; Some(next_id) }).unwrap();
        let full = hv.place_with(LARGEST, Policy::TIGHT_UPLOADED_HV, || { next_id += 1; Some(next_id) }).unwrap();
        assert_eq!(hv_counts.snapshot(), (ALIGN + LARGEST, 2 << 20, 2));
        drop(full);
        assert_eq!(hv_counts.snapshot(), (ALIGN, 1 << 20, 1));
        assert_eq!(hv.now.as_ref().map(|n| n.heap), Some(keep.0));
        drop((keep, direct));
        hv.now = None;
        up.now = None;
        assert_eq!(total.snapshot(), (0, 0, 0));
        assert_eq!(up_counts.snapshot(), (0, 0, 0));
        assert_eq!(hv_counts.snapshot(), (0, 0, 0));
    }
}
