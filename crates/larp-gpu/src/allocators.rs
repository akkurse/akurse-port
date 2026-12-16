//! The host's command allocators, shared by the lists a thread records one
//! after another in a frame.
//!
//! D3D12's rules: an allocator backs any number of lists, but only one of
//! them may be recording at a time; it may be reset only once the card
//! runs no list recorded from it; a list may be reset onto any allocator of
//! its type once it is closed, its earlier submission still running or
//! not. Its memory grows with what is recorded and is reused, not given
//! back, at its reset.
//!
//! Under Wine, vkd3d-proton retains command buffers across resets. RADV
//! can keep each buffer's peak allocation in VRAM. Over a long session,
//! heavy lists eventually grow every allocator in the pool. Release an
//! idle allocator after [`RETIRE_AFTER_WINE`] resets (or [`RETIRE_AFTER_TIGHT`]
//! on tight-budget native Windows cards) to return that memory, at most once
//! per frame. `LARP_ALLOCATOR_RESETS` overrides either default, with zero
//! disabling retirement.
//!
//! So an allocator is taken by a thread for the frame (`crate::queue`'s
//! presents) it is taken in, and every list that thread opens in that frame
//! records from it while no other list is recording from it (a second list
//! the thread has open at the same time takes a second allocator). Each
//! list opened on it holds a [`Lease`] until its recording is done with:
//! the list is opened again (its submission has finished by then), given
//! back once its flight has landed, or dropped. When the frame has moved on
//! and every lease is back, the allocator is reset and returned to the
//! thread that created it (or dropped if that thread has ended). Keeping
//! reset allocators affine to their thread prevents a thread that records
//! dozens of lists a frame from rotating its allocators into lighter
//! threads' pools and inflating every pool's command-buffer high-water
//! mark (LarpCity #5573 / VODKA #3474). Retirement ([`retires`]) and the
//! global [`trim_idle`] cap still apply. The lists the card may still run hold their
//! leases, and only those: that is what keeps an allocator from being reset
//! under them, whichever thread recorded, submitted or landed them.

use std::cell::RefCell;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

/// The kinds of allocator: direct lists, copy queue lists, and compute queue lists.
pub(crate) const DIRECT: usize = 0;
pub(crate) const COPY: usize = 1;
pub(crate) const COMPUTE: usize = 2;
const KINDS: [D3D12_COMMAND_LIST_TYPE; 3] = [
    D3D12_COMMAND_LIST_TYPE_DIRECT,
    D3D12_COMMAND_LIST_TYPE_COPY,
    D3D12_COMMAND_LIST_TYPE_COMPUTE,
];

struct HomeInner<T> {
    by_kind: [Vec<T>; 3],
    closed: bool,
}

/// One thread's reset-and-free allocators, by kind (LIFO for hot reuse).
struct Home<T> {
    inner: Mutex<HomeInner<T>>,
}

impl<T> Home<T> {
    fn new() -> Self {
        Self {
            inner: Mutex::new(HomeInner {
                by_kind: [Vec::new(), Vec::new(), Vec::new()],
                closed: false,
            }),
        }
    }

    /// Returns `Some(item)` when the owning thread has already closed this
    /// home so the caller drops it outside the lock without bumping `free_count`.
    fn push(&self, kind: usize, item: T, free_count: &AtomicUsize) -> Option<T> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.closed {
            return Some(item);
        }
        inner.by_kind[kind].push(item);
        free_count.fetch_add(1, Relaxed);
        None
    }

    fn pop(&self, kind: usize, free_count: &AtomicUsize) -> Option<T> {
        let item = self.inner.lock().unwrap_or_else(|e| e.into_inner()).by_kind[kind].pop();
        if item.is_some() {
            free_count.fetch_sub(1, Relaxed);
        }
        item
    }

    fn lens(&self) -> [usize; 3] {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        [inner.by_kind[0].len(), inner.by_kind[1].len(), inner.by_kind[2].len()]
    }

    fn drain_oldest(&self, kind: usize, max_drop: usize, free_count: &AtomicUsize, out: &mut Vec<T>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let list = &mut inner.by_kind[kind];
        let count = max_drop.min(list.len());
        if count > 0 {
            out.extend(list.drain(..count));
            free_count.fetch_sub(count, Relaxed);
        }
    }

    fn close(&self, free_count: &AtomicUsize) -> Vec<T> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.closed = true;
        let mut drained = Vec::with_capacity(inner.by_kind.iter().map(Vec::len).sum());
        for q in &mut inner.by_kind {
            if !q.is_empty() {
                free_count.fetch_sub(q.len(), Relaxed);
                drained.append(q);
            }
        }
        drained
    }
}

/// Live per-thread free pools for bounded [`trim_idle`] sweeps.
static HOMES: Mutex<Vec<Weak<Home<Arc<Pooled>>>>> = Mutex::new(Vec::new());
/// Reset allocators currently held across all threads' [`Home`] pools.
static FREE_COUNT: AtomicUsize = AtomicUsize::new(0);

fn register_home() -> Arc<Home<Arc<Pooled>>> {
    let home = Arc::new(Home::new());
    let mut homes = HOMES.lock().unwrap_or_else(|e| e.into_inner());
    homes.retain(|w| w.strong_count() > 0);
    homes.push(Arc::downgrade(&home));
    home
}

/// One allocator and what it is used for.
struct Pooled {
    allocator: ID3D12CommandAllocator,
    kind: usize,
    /// An exclusive native recording. Check busy allocators without
    /// acquiring their lease-state locks.
    recording: AtomicBool,
    /// Its resets since it was made ([`retire_after`]).
    resets: AtomicU32,
    /// The thread pool it is returned to once reset (none: dropped).
    home: Weak<Home<Arc<Pooled>>>,
    state: Mutex<State>,
}

// SAFETY: D3D12 allocators may be used from any thread; every use of this
// one (a list opened on it, its reset) is claimed under `state` first, so
// two threads never use it at once.
unsafe impl Send for Pooled {}
// SAFETY: as above.
unsafe impl Sync for Pooled {}

#[derive(Default)]
struct State {
    /// Leases out: lists recorded from it since its reset whose recording
    /// is not done with.
    leases: u32,
    /// Monotonic token of the thread currently holding this allocator in
    /// [`Taken`], or `0` when unowned (no new lists may be opened on it).
    owner: u64,
    /// The last frame a list was opened on it, for counts and stale reclaim.
    frame: u64,
}

impl Drop for Pooled {
    fn drop(&mut self) {
        COUNTS[ALIVE].fetch_sub(1, Relaxed);
        ALIVE_KIND[self.kind].fetch_sub(1, Relaxed);
    }
}

/// What a list holds of the allocator it was opened on, until its recording
/// is done with: dropped, it gives the allocator back.
pub(crate) struct Lease {
    pooled: Arc<Pooled>,
    /// The list is recording (opened and not closed yet).
    recording: AtomicBool,
}

impl Lease {
    /// The list was closed: the allocator may take another list.
    pub(crate) fn closed(&self) {
        if self.recording.swap(false, Relaxed) {
            self.pooled.recording.store(false, Release);
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = lock(&self.pooled);
        if *self.recording.get_mut() {
            self.pooled.recording.store(false, Release);
        }
        state.leases -= 1;
        if state.leases == 0 && state.owner == 0 {
            drop(state);
            free(self.pooled.clone());
        }
    }
}

fn lock(pooled: &Pooled) -> std::sync::MutexGuard<'_, State> {
    pooled.state.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keeps the free pools bounded so a one-off recording spike does not pin
/// its high-water mark of command allocators (and the driver memory their
/// heaps hold) for the rest of the run: past the caps the coldest idle
/// surplus is let go, tighter while the card nears its target.
/// (Adapted from skuza-oss/vodka #975.)
pub(crate) fn trim_idle() {
    reclaim_stale(crate::queue::presented());
    let pressure = crate::cardmem::figures()
        .is_some_and(|f| f.budget != 0 && f.used >= f.target().saturating_sub(128 << 20));
    let caps = idle_caps(pressure);
    let live: Vec<Arc<Home<Arc<Pooled>>>> = {
        let mut homes = HOMES.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(homes.len());
        homes.retain(|w| match w.upgrade() {
            Some(h) => {
                out.push(h);
                true
            }
            None => false,
        });
        out
    };
    let dropped = trim_homes(&live, caps, &FREE_COUNT);
    // Drop COM allocators outside any pool lock.
    drop(dropped);
}

fn idle_caps(pressure: bool) -> [usize; 3] {
    if pressure { [16, 8, 6] } else { [32, 12, 8] }
}

/// Drains the oldest (front) entries across live thread homes when the total
/// for a kind exceeds its cap, trimming from the fullest homes first so hot
/// LIFO entries stay warm on active threads.
fn trim_homes<T>(homes: &[Arc<Home<T>>], caps: [usize; 3], free_count: &AtomicUsize) -> Vec<T> {
    if homes.is_empty() {
        return Vec::new();
    }
    let mut per: Vec<[usize; 3]> = homes.iter().map(|h| h.lens()).collect();
    let mut excess = Vec::new();
    let mut plan = vec![0usize; homes.len()];
    for (kind, cap) in caps.into_iter().enumerate() {
        let mut total: usize = per.iter().map(|l| l[kind]).sum();
        if total <= cap {
            continue;
        }
        plan.fill(0);
        while total > cap {
            let Some((idx, _)) = per.iter().enumerate().max_by_key(|(_, l)| l[kind]) else {
                break;
            };
            if per[idx][kind] == 0 {
                break;
            }
            per[idx][kind] -= 1;
            plan[idx] += 1;
            total -= 1;
        }
        for (home, &count) in homes.iter().zip(&plan) {
            if count > 0 {
                home.drain_oldest(kind, count, free_count, &mut excess);
            }
        }
    }
    excess
}

/// Monotonic ownership tokens for [`State::owner`] (`0` means unowned).
static TAKEN_SEQ: AtomicU64 = AtomicU64::new(1);

/// Currently thread-owned allocators paired with their ownership token.
/// Holding `Arc` here (and `Weak` in TLS [`Taken`]) ensures a retired or
/// reclaimed allocator drops immediately on sweep instead of waiting for an
/// idle thread to wake.
///
/// Lock order across this module (strict, zero COM calls under any lock):
/// `ACTIVE -> Pooled::state`; `HOMES`, `Home::inner` are acquired independently
/// outside `ACTIVE` and `Pooled::state`.
static ACTIVE: Mutex<Vec<(Arc<Pooled>, u64)>> = Mutex::new(Vec::new());

fn next_owner() -> u64 {
    loop {
        let token = TAKEN_SEQ.fetch_add(1, Relaxed);
        if token != 0 {
            return token;
        }
    }
}

fn parse_bool_flag(asked: Option<&str>) -> bool {
    asked.is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"))
}

fn per_list() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_bool_flag(std::env::var("LARP_ALLOCATOR_PER_LIST").ok().as_deref());
        if on {
            tracing::info!(
                "command allocators: one allocator per command list, reset as soon as its lease drops \
                 (LARP_ALLOCATOR_PER_LIST)"
            );
        }
        on
    })
}

/// Clears `expected_owner` if it still owns `state`; returns `true` when the
/// caller must reset/retire the allocator (`leases == 0`).
fn release_owner(state: &mut State, expected_owner: u64) -> bool {
    if state.owner != expected_owner {
        return false;
    }
    state.owner = 0;
    state.leases == 0
}

/// Inspects an `ACTIVE` entry's [`State`]:
/// - `None`: still owned by `token` for `current_frame` or newer (keep).
/// - `Some(true)`: reclaimed stale entry with `leases == 0` (caller calls `free`).
/// - `Some(false)`: reclaimed stale entry with active leases (`Lease::drop` will
///   free) or already released/reassigned to another token (drop outside `ACTIVE`).
fn inspect_active(state: &mut State, token: u64, current_frame: u64) -> Option<bool> {
    if state.owner != token {
        return Some(false);
    }
    if state.frame >= current_frame {
        return None;
    }
    state.owner = 0;
    Some(state.leases == 0)
}

fn drain_stale_active<T, F>(active: &mut Vec<(T, u64)>, current_frame: u64, mut inspect: F) -> (Vec<T>, Vec<T>)
where
    F: FnMut(&T, u64, u64) -> Option<bool>,
{
    let mut to_free = Vec::new();
    let mut to_drop = Vec::new();
    let mut i = 0;
    while i < active.len() {
        match inspect(&active[i].0, active[i].1, current_frame) {
            None => i += 1,
            Some(true) => to_free.push(active.swap_remove(i).0),
            Some(false) => to_drop.push(active.swap_remove(i).0),
        }
    }
    (to_free, to_drop)
}

/// Releases TLS ownership of any allocator taken in a frame older than
/// `current_frame` so idle threads cannot pin allocators un-reset. Allocators
/// with no remaining leases are reset (or retired) strictly outside `ACTIVE`.
pub(crate) fn reclaim_stale(current_frame: u64) {
    let (to_free, to_drop) = {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        drain_stale_active(&mut active, current_frame, |pooled, token, frame| {
            let mut state = lock(pooled);
            inspect_active(&mut state, token, frame)
        })
    };
    for pooled in to_free {
        free(pooled);
    }
    drop(to_drop);
}

/// About fifteen seconds for an allocator reset every frame at 40 FPS.
const RETIRE_AFTER_WINE: u32 = 600;
/// Default reset-retirement cadence on tight-budget native Windows cards.
const RETIRE_AFTER_TIGHT: u32 = 600;

fn parse_retirement_limit(asked: Option<&str>) -> Option<u32> {
    asked.and_then(|s| s.trim().parse().ok())
}

fn resolve_retirement(asked: Option<u32>, wine: bool, budget_known: bool, tight: bool) -> Option<u32> {
    match asked {
        Some(limit) => Some(limit),
        None if wine => Some(RETIRE_AFTER_WINE),
        None if !budget_known => None,
        None if tight => Some(RETIRE_AFTER_TIGHT),
        None => Some(0),
    }
}

#[cfg(test)]
fn retirement_limit(asked: Option<&str>, wine: bool, tight: bool) -> u32 {
    resolve_retirement(parse_retirement_limit(asked), wine, true, tight).unwrap_or(0)
}

/// A zero limit disables retirement.
fn retire_after() -> u32 {
    static AFTER: OnceLock<u32> = OnceLock::new();
    if let Some(&after) = AFTER.get() {
        return after;
    }
    static ASKED: OnceLock<Option<u32>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| parse_retirement_limit(std::env::var("LARP_ALLOCATOR_RESETS").ok().as_deref()));
    let wine = asked.is_none() && crate::host::on_wine();
    // Do not freeze a `false` tight-budget decision before `cardmem` has a
    // non-zero DXGI/configured budget; avoid calling `tight_budget()` when
    // `budget == 0` so its own cache is not poisoned early either.
    let (budget_known, tight) = if asked.is_none() && !wine {
        if crate::cardmem::figures().is_some_and(|f| f.budget != 0) {
            (true, crate::cardmem::tight_budget())
        } else {
            (false, false)
        }
    } else {
        (true, false)
    };
    let Some(after) = resolve_retirement(asked, wine, budget_known, tight) else {
        return 0;
    };
    *AFTER.get_or_init(|| {
        if after != 0 {
            tracing::info!(
                "command allocators: each is released after {after} resets, one a frame at most, so the host driver \
                 gives back the command buffers it keeps for it (LARP_ALLOCATOR_RESETS; 0 keeps them for good)"
            );
        }
        after
    })
}

/// The frame an allocator was last retired in: one a frame at most, so the
/// release of its command buffers is no hitch.
static RETIRED_AT: AtomicU64 = AtomicU64::new(u64::MAX);

fn claim_retirement(last: &AtomicU64, frame: u64) -> bool {
    // A delayed thread with an older frame must not reopen the current one.
    last.fetch_update(Relaxed, Relaxed, |prev| (prev == u64::MAX || prev < frame).then_some(frame)).is_ok()
}

/// Whether `pooled`, with no lease and no thread, is to be released now
/// rather than reset and kept.
fn retires(pooled: &Pooled) -> bool {
    let after = retire_after();
    if after == 0 {
        return false;
    }
    // Only free() can reach this allocator here. A due allocator that
    // misses this frame's slot stays due without growing the counter.
    let resets = pooled.resets.load(Relaxed);
    if resets < after {
        pooled.resets.store(resets + 1, Relaxed);
        return false;
    }
    claim_retirement(&RETIRED_AT, crate::queue::presented())
}

/// Resets an allocator no lease and no thread holds and keeps it for reuse,
/// or lets it go where it is due ([`retires`]).
/// (Nothing else can reach it: no thread takes it, no list is on it.)
fn free(pooled: Arc<Pooled>) {
    // Its thread has ended: let it go without resetting (no lease is out, so
    // every list recorded from it has landed).
    let Some(home) = pooled.home.upgrade() else {
        return;
    };
    if retires(&pooled) {
        // Every list recorded from it has landed (no lease is out), which is
        // all D3D12 asks before an allocator's release. The last reference
        // goes with `pooled` here or with the lease that called.
        COUNTS[RETIRED].fetch_add(1, Relaxed);
        return;
    }
    // SAFETY: every list recorded from it since its reset gave its lease
    // back: none is recording, and none the card may still run.
    if let Err(e) = unsafe { pooled.allocator.Reset() } {
        crate::host::fail(format_args!("a command allocator did not reset ({e})"));
    }
    COUNTS[RESET].fetch_add(1, Relaxed);
    let kind = pooled.kind;
    drop(home.push(kind, pooled, &FREE_COUNT));
}

/// A thread's allocators for the frame, by kind (weak refs paired with their
/// [`State::owner`] token; [`ACTIVE`] holds the strong reference while owned).
struct Taken {
    frame: u64,
    by_kind: [Vec<(Weak<Pooled>, u64)>; 3],
    /// Its affine free pool (LarpCity #5573 / VODKA #3474).
    home: Option<Arc<Home<Arc<Pooled>>>>,
}

fn drain_preserving_capacity<T>(items: &mut Vec<T>, mut consume: impl FnMut(T)) {
    for item in items.drain(..) {
        consume(item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retirement_defaults_to_wine_or_tight_and_respects_explicit_limits() {
        assert_eq!(retirement_limit(None, false, false), 0);
        assert_eq!(retirement_limit(None, false, true), RETIRE_AFTER_TIGHT);
        assert_eq!(retirement_limit(None, true, false), RETIRE_AFTER_WINE);
        assert_eq!(retirement_limit(Some(" 0 "), true, true), 0);
        assert_eq!(retirement_limit(Some(" 0 "), false, true), 0);
        assert_eq!(retirement_limit(Some("12"), false, false), 12);
        assert_eq!(retirement_limit(Some("invalid"), true, false), RETIRE_AFTER_WINE);
        assert_eq!(retirement_limit(Some("invalid"), false, true), RETIRE_AFTER_TIGHT);
    }

    #[test]
    fn retirement_waits_for_known_budget_before_settling_on_native_windows() {
        assert_eq!(resolve_retirement(None, false, false, false), None);
        assert_eq!(resolve_retirement(None, false, false, true), None);
        assert_eq!(resolve_retirement(Some(0), false, false, true), Some(0));
        assert_eq!(resolve_retirement(Some(42), false, false, false), Some(42));
        assert_eq!(resolve_retirement(None, true, false, false), Some(RETIRE_AFTER_WINE));
        assert_eq!(resolve_retirement(None, false, true, true), Some(RETIRE_AFTER_TIGHT));
        assert_eq!(resolve_retirement(None, false, true, false), Some(0));
    }

    #[test]
    fn idle_caps_tighten_under_vram_pressure_and_trim_drops_oldest() {
        let normal = idle_caps(false);
        let tight = idle_caps(true);
        assert_eq!(normal, [32, 12, 8]);
        assert_eq!(tight, [16, 8, 6]);
        for i in 0..3 {
            assert!(tight[i] > 0 && tight[i] < normal[i]);
        }

        let free_count = AtomicUsize::new(0);
        let h1 = Arc::new(Home::new());
        let h2 = Arc::new(Home::new());
        for v in [1, 2, 3, 4] { assert!(h1.push(DIRECT, v, &free_count).is_none()); }
        assert!(h2.push(DIRECT, 5, &free_count).is_none());
        for v in [10, 20] { assert!(h1.push(COPY, v, &free_count).is_none()); }
        for v in [100, 101, 102] { assert!(h1.push(COMPUTE, v, &free_count).is_none()); }
        assert_eq!(free_count.load(Relaxed), 10);
        let dropped = trim_homes(&[h1.clone(), h2.clone()], [2, 2, 1], &free_count);
        assert_eq!(dropped, [1, 2, 3, 100, 101]);
        assert_eq!(free_count.load(Relaxed), 5);
        assert_eq!(h1.pop(DIRECT, &free_count), Some(4));
        assert_eq!(h1.pop(DIRECT, &free_count), None);
        assert_eq!(h2.pop(DIRECT, &free_count), Some(5));
        // Closing rejects late concurrent pushes without leaking `free_count`.
        let drained = h1.close(&free_count);
        assert_eq!(drained, [10, 20, 102]);
        assert_eq!(free_count.load(Relaxed), 0);
        assert_eq!(h1.push(DIRECT, 99, &free_count), Some(99));
        assert_eq!(free_count.load(Relaxed), 0);
    }

    #[test]
    fn retirement_allows_one_release_per_frame_even_with_late_callers() {
        let last = AtomicU64::new(u64::MAX);
        assert!(claim_retirement(&last, 0));
        assert!(!claim_retirement(&last, 0));
        assert!(claim_retirement(&last, 2));
        assert!(!claim_retirement(&last, 1));
        assert!(!claim_retirement(&last, 2));
        assert!(claim_retirement(&last, 3));
    }

    #[test]
    fn draining_allocators_keeps_the_per_kind_vector_allocation() {
        let mut allocators = Vec::with_capacity(8);
        allocators.extend([1, 2, 3]);
        let allocation = allocators.as_ptr();
        let capacity = allocators.capacity();
        let mut released = Vec::new();

        drain_preserving_capacity(&mut allocators, |allocator| released.push(allocator));

        assert_eq!(released, [1, 2, 3]);
        assert!(allocators.is_empty());
        assert_eq!(allocators.as_ptr(), allocation);
        assert_eq!(allocators.capacity(), capacity);
    }

    #[test]
    fn aba_owner_token_claim_and_release_guard_reclaimed_allocators() {
        let mut state = State { leases: 1, owner: 10, frame: 3 };
        let recording = AtomicBool::new(true);

        // Matching owner while still recording is busy without altering leases.
        assert_eq!(try_claim(&mut state, &recording, 3, 10), (Claim::Busy, false));
        assert_eq!(state.leases, 1);

        // Closing allows the same owner to claim again in the same frame.
        recording.store(false, Release);
        assert_eq!(try_claim(&mut state, &recording, 3, 10), (Claim::Ok, false));
        assert_eq!(state.leases, 2);
        assert!(recording.load(Acquire));

        // Wrong owner cannot release or touch ownership.
        assert!(!release_owner(&mut state, 11));
        assert_eq!(state.owner, 10);

        // Releasing with active leases clears owner without asking caller to free.
        assert!(!release_owner(&mut state, 10));
        assert_eq!(state.owner, 0);

        // Reassigned to owner 20 with no recording: stale token 10 is rejected
        // without flipping `recording` or changing `leases`/`owner`/`frame`.
        recording.store(false, Release);
        state.owner = 20;
        assert_eq!(try_claim(&mut state, &recording, 4, 10), (Claim::Stale, false));
        assert!(!recording.load(Acquire));
        assert_eq!((state.leases, state.owner, state.frame), (2, 20, 3));

        // New owner claims in frame 4 (marks first_in_frame).
        assert_eq!(try_claim(&mut state, &recording, 4, 20), (Claim::Ok, true));
        assert_eq!((state.leases, state.owner, state.frame), (3, 20, 4));

        // Releasing once all leases drop returns true so the caller frees it.
        state.leases = 0;
        assert!(release_owner(&mut state, 20));
        assert_eq!(state.owner, 0);
    }

    #[test]
    fn reclaim_stale_frees_idle_unpins_leased_and_drops_mismatched_tokens() {
        let current = Arc::new(Mutex::new(State { leases: 0, owner: 1, frame: 5 }));
        let stale_idle = Arc::new(Mutex::new(State { leases: 0, owner: 2, frame: 4 }));
        let stale_leased = Arc::new(Mutex::new(State { leases: 2, owner: 3, frame: 4 }));
        let reassigned = Arc::new(Mutex::new(State { leases: 1, owner: 99, frame: 2 }));

        let mut active = vec![
            (current.clone(), 1),
            (stale_idle.clone(), 2),
            (stale_leased.clone(), 3),
            (reassigned.clone(), 4),
        ];
        let (to_free, to_drop) = drain_stale_active(&mut active, 5, |slot, token, frame| {
            inspect_active(&mut slot.lock().unwrap(), token, frame)
        });

        assert_eq!(active.len(), 1);
        assert!(Arc::ptr_eq(&active[0].0, &current));
        assert_eq!(current.lock().unwrap().owner, 1);

        assert_eq!(to_free.len(), 1);
        assert!(Arc::ptr_eq(&to_free[0], &stale_idle));
        assert_eq!(stale_idle.lock().unwrap().owner, 0);

        assert_eq!(to_drop.len(), 2);
        assert!(to_drop.iter().any(|s| Arc::ptr_eq(s, &stale_leased)));
        assert!(to_drop.iter().any(|s| Arc::ptr_eq(s, &reassigned)));
        assert_eq!(stale_leased.lock().unwrap().owner, 0);
        // Mismatched entry is dropped from `active` without mutating the new owner.
        assert_eq!(reassigned.lock().unwrap().owner, 99);
        assert_eq!(reassigned.lock().unwrap().leases, 1);
    }

    #[test]
    fn per_list_flag_parses_truthy_values_only() {
        for truthy in ["1", "true", "TRUE", "on", "On", "yes", " Yes "] {
            assert!(parse_bool_flag(Some(truthy)), "{truthy:?}");
        }
        for falsy in [None, Some(""), Some("0"), Some("false"), Some("off"), Some("no"), Some("2"), Some("maybe")] {
            assert!(!parse_bool_flag(falsy), "{falsy:?}");
        }
    }
}

impl Taken {
    /// The frame moved on (or the thread ends): its allocators take no
    /// more lists, and those still owned by this thread with no lease out
    /// are reset.
    fn let_go(&mut self) {
        for kind in &mut self.by_kind {
            drain_preserving_capacity(kind, |(weak, token)| {
                let Some(pooled) = weak.upgrade() else {
                    return;
                };
                let mut state = lock(&pooled);
                let should_free = release_owner(&mut state, token);
                drop(state);
                if should_free {
                    free(pooled);
                }
            });
        }
    }
    fn ensure_home(&mut self) -> Arc<Home<Arc<Pooled>>> {
        self.home.get_or_insert_with(register_home).clone()
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        // Close the home first so allocators freed by `let_go()` on thread exit
        // drop directly without running a wasted `Reset()` or bumping `RESET`.
        if let Some(home) = self.home.take() {
            drop(home.close(&FREE_COUNT));
        }
        self.let_go();
    }
}

thread_local! {
    static TAKEN: RefCell<Taken> = const {
        RefCell::new(Taken { frame: 0, by_kind: [Vec::new(), Vec::new(), Vec::new()], home: None })
    };
}

/// Opens a list on an allocator of `kind` of this thread's (`with` resets a
/// list onto it, or makes one on it): the lease it holds, and what `with`
/// gave.
fn open_with<T>(
    kind: usize,
    with: impl FnOnce(&ID3D12CommandAllocator) -> windows::core::Result<T>,
) -> windows::core::Result<(Lease, T)> {
    let frame = crate::queue::presented();
    let pooled = if per_list() {
        let home = TAKEN.try_with(|t| t.borrow_mut().ensure_home()).ok();
        take_and_claim(kind, 0, frame, home.as_ref())?
    } else {
        TAKEN
            .try_with(|taken| -> windows::core::Result<Arc<Pooled>> {
                let mut taken = taken.borrow_mut();
                if taken.frame != frame {
                    taken.let_go();
                    taken.frame = frame;
                }
                let slot = &mut taken.by_kind[kind];
                let mut found = None;
                let mut i = slot.len();
                while i > 0 {
                    i -= 1;
                    let token = slot[i].1;
                    let Some(pooled) = slot[i].0.upgrade() else {
                        slot.swap_remove(i);
                        continue;
                    };
                    match claim(&pooled, frame, token) {
                        Claim::Ok => {
                            found = Some(pooled);
                            break;
                        }
                        Claim::Busy => {}
                        Claim::Stale => {
                            slot.swap_remove(i);
                        }
                    }
                }
                match found {
                    Some(p) => Ok(p),
                    None => {
                        let owner = next_owner();
                        let home = taken.ensure_home();
                        let p = take_and_claim(kind, owner, frame, Some(&home))?;
                        taken.by_kind[kind].push((Arc::downgrade(&p), owner));
                        Ok(p)
                    }
                }
            })
            .unwrap_or_else(|_| {
                // The thread is ending: one allocator for this list alone.
                take_and_claim(kind, 0, frame, None)
            })?
    };
    let lease = Lease { pooled, recording: AtomicBool::new(true) };
    COUNTS[LISTS].fetch_add(1, Relaxed);
    let made = with(&lease.pooled.allocator)?;
    Ok((lease, made))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Claim {
    /// Claimed for recording by `expected_owner`.
    Ok,
    /// Currently recording (avoid contending with or mutating another owner).
    Busy,
    /// Reclaimed or reassigned to a different owner; prune from TLS.
    Stale,
}

fn try_claim(state: &mut State, recording: &AtomicBool, frame: u64, expected_owner: u64) -> (Claim, bool) {
    if state.owner != expected_owner {
        return (Claim::Stale, false);
    }
    // Pairs with `Lease::closed`'s `Release` store after `list.Close()`.
    if recording.load(Acquire) {
        return (Claim::Busy, false);
    }
    recording.store(true, Release);
    state.leases += 1;
    let first_in_frame = state.frame != frame;
    if first_in_frame {
        state.frame = frame;
    }
    (Claim::Ok, first_in_frame)
}

/// Claims `pooled` for a list to record on if still owned by `expected_owner`
/// and no list is currently recording on it. Never mutates `recording` before
/// verifying ownership under `state` (ABA-safe across reclaim and reuse).
fn claim(pooled: &Pooled, frame: u64, expected_owner: u64) -> Claim {
    if pooled.recording.load(Relaxed) {
        return Claim::Busy;
    }
    let mut state = lock(pooled);
    let (result, first_in_frame) = try_claim(&mut state, &pooled.recording, frame, expected_owner);
    if first_in_frame {
        COUNTS[USED].fetch_add(1, Relaxed);
    }
    result
}

/// Pops (or creates) a reset allocator of `kind` and initializes its initial
/// lease, recording flag, frame, and ownership token before publishing to
/// [`ACTIVE`] (when `owner != 0`).
fn take_and_claim(
    kind: usize,
    owner: u64,
    frame: u64,
    home: Option<&Arc<Home<Arc<Pooled>>>>,
) -> windows::core::Result<Arc<Pooled>> {
    let kept = home.and_then(|h| h.pop(kind, &FREE_COUNT));
    let pooled = match kept {
        Some(p) => p,
        None => {
            let Some(host) = crate::host::host() else {
                return Err(windows::core::Error::empty());
            };
            crate::made::at(if kind == COPY { "copy command allocator" } else { "command allocator" }, 0);
            // SAFETY: plain object creation.
            let allocator: ID3D12CommandAllocator = unsafe { host.device.CreateCommandAllocator(KINDS[kind]) }?;
            COUNTS[ALIVE].fetch_add(1, Relaxed);
            ALIVE_KIND[kind].fetch_add(1, Relaxed);
            Arc::new(Pooled {
                allocator,
                kind,
                recording: AtomicBool::new(false),
                resets: AtomicU32::new(0),
                home: home.map(Arc::downgrade).unwrap_or_default(),
                state: Mutex::default(),
            })
        }
    };
    let first_in_frame = {
        let mut state = lock(&pooled);
        pooled.recording.store(true, Release);
        state.leases = 1;
        state.owner = owner;
        let first = state.frame != frame;
        state.frame = frame;
        first
    };
    if first_in_frame {
        COUNTS[USED].fetch_add(1, Relaxed);
    }
    if owner != 0 {
        ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).push((pooled.clone(), owner));
    }
    Ok(pooled)
}

/// Opens the closed list `list`, of `kind`, for recording on one of this
/// thread's allocators: the lease it holds until its recording is done
/// with. The list's earlier submission need not have finished.
pub(crate) fn open(kind: usize, list: &ID3D12GraphicsCommandList) -> windows::core::Result<Lease> {
    // SAFETY: a closed list of ours, onto an allocator of its type no other
    // list is recording on.
    open_with(kind, |allocator| unsafe { list.Reset(allocator, None) }).map(|(lease, ())| lease)
}

/// A new list of `kind`, open for recording on one of this thread's
/// allocators, and its lease.
pub(crate) fn create(kind: usize, device: &ID3D12Device) -> windows::core::Result<(Lease, ID3D12GraphicsCommandList)> {
    // SAFETY: plain object creation, on an allocator of its type no other
    // list is recording on.
    open_with(kind, |allocator| unsafe { device.CreateCommandList(0, KINDS[kind], allocator, None) })
}

/// A new list of `kind`, closed, on no allocator ([`open`] opens it).
pub(crate) fn closed_list(kind: usize, device: &ID3D12Device) -> windows::core::Result<ID3D12GraphicsCommandList> {
    use windows::core::Interface;
    // SAFETY: plain object creation.
    unsafe { device.cast::<ID3D12Device4>()?.CreateCommandList1(0, KINDS[kind], D3D12_COMMAND_LIST_FLAG_NONE) }
}

const USED: usize = 0;
const RESET: usize = 1;
const LISTS: usize = 2;
const SKIPPED: usize = 3;
const ALIVE: usize = 4;
const RETIRED: usize = 5;
/// Since the last report: allocators a list was opened on in a frame
/// (counted once a frame each), allocator resets, lists opened on them,
/// host lists a submission did not send as they held nothing
/// ([`skipped`]); allocators alive; and, since the start, allocators
/// released for their age ([`retires`]).
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// Alive pooled allocators by kind (`[DIRECT, COPY, COMPUTE]`).
static ALIVE_KIND: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A submission did not send a host list: it was given back with nothing
/// recorded since (a title list submitted again with no reset).
pub(crate) fn skipped() {
    COUNTS[SKIPPED].fetch_add(1, Relaxed);
}

/// Since the last report (diagnostics): host lists sent that hold no work
/// by `crate::host::HostList::untouched` (no draw, dispatch, copy, clear,
/// texture state or bottom-of-pipe write; barriers on no texture and state
/// alone do not count).
#[cfg(feature = "diagnostics")]
static UNTOUCHED: AtomicU64 = AtomicU64::new(0);

/// A host list with no work by that measure was sent (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn sent_untouched() {
    UNTOUCHED.fetch_add(1, Relaxed);
}

/// Snapshot of `(alive, free, retired, taken, [direct_alive, copy_alive, compute_alive])`.
pub(crate) fn stats_detail() -> (u64, u64, u64, u64, [u64; 3]) {
    let alive = COUNTS[ALIVE].load(Relaxed);
    let free = FREE_COUNT.load(Relaxed) as u64;
    let retired = COUNTS[RETIRED].load(Relaxed);
    let taken = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).len() as u64;
    let kinds = [
        ALIVE_KIND[DIRECT].load(Relaxed),
        ALIVE_KIND[COPY].load(Relaxed),
        ALIVE_KIND[COMPUTE].load(Relaxed),
    ];
    (alive, free, retired, taken, kinds)
}

/// The report's line, per frame (every build, beside the host objects
/// made).
pub(crate) fn log(frames: f64) {
    let [used, reset, lists, skipped] = [USED, RESET, LISTS, SKIPPED].map(|i| COUNTS[i].swap(0, Relaxed));
    let free = FREE_COUNT.load(Relaxed);
    #[cfg(feature = "diagnostics")]
    let untouched = format!(
        "; host lists sent that hold no work (no draw, dispatch, copy, clear, texture state or bottom-of-pipe write) {:.1}",
        UNTOUCHED.swap(0, Relaxed) as f64 / frames
    );
    #[cfg(not(feature = "diagnostics"))]
    let untouched = "";
    tracing::debug!(
        "command allocators a frame: {:.1} recorded into, {:.1} lists opened on them ({:.1} an allocator), {:.1} reset; \
         {} alive, {free} of them reset and free, {} released for their age since the start; host lists not sent as \
         they held nothing {:.1}{untouched}",
        used as f64 / frames,
        lists as f64 / frames,
        lists as f64 / used.max(1) as f64,
        reset as f64 / frames,
        COUNTS[ALIVE].load(Relaxed),
        COUNTS[RETIRED].load(Relaxed),
        skipped as f64 / frames,
    );
}
