//! The title's ring of parallel render-phase jobs (V3.1, CPU).
//!
//! The title queues a frame's ~80 parallel render-phase jobs on a ring of
//! 128 entries and the recording threads (`subrender`) take them in that
//! order. Two changes at the title's push sites, both through one stub that
//! calls [`queue_room`] under the ring's lock:
//!
//! - `LARP_PHASE_QUEUE_WAIT` (on unless `0`): a push onto a full ring waits
//!   for room (lock let go, yield, then 1 ms sleeps) instead of the title's
//!   own path, which goes on without the entry: a dropped job is waited for
//!   for ever by the render thread and the title's watchdog ends the process
//!   30 s later. We run six recording threads where the title has five, so
//!   each barrier pushes more nulls.
//! - `LARP_LIGHTING_FIRST` (off unless `1`): lighting (phase 1, the longest,
//!   ~10 ms in the city) is pushed ~74th; at the next push, if no thread has
//!   taken it yet, it changes places with the job at the ring's head. Only
//!   lighting moves, once a frame, and only while 16 or more spare
//!   command-buffer chunk tokens are left (moving every long phase first ran
//!   the heaviest jobs together and deadlocked upstream). Command lists are
//!   still submitted in the title's order: the picture does not change, only
//!   which thread records lighting, and when. Implies the wait (the stub
//!   takes the place of the title's full check).
//!
//! Ported from Jarvis-69/vodka-rdna2-21x9 (Edynu): 5ef57496 (full queue
//! waits for room), cf1d4470 and c13de056 (`LARP_LIGHTING_FIRST`, +14 % fps
//! in the city on a 5900X + RX 6900 XT), GPL-3.0-or-later. See CREDITS.md.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};

/// The ring's capacity (the title's `cmp eax, 80h`).
pub const QUEUE_SLOTS: i32 = 128;
/// The render phase of the frame's lighting.
pub const LIGHTING: u32 = 1;
/// The fewest spare chunk tokens with which lighting is moved.
pub const LIGHTING_FIRST_SPARE: i32 = 16;

/// `LARP_PHASE_QUEUE_WAIT`: on unless `0` (or `off`, `false`, `no`).
#[must_use]
pub fn parse_wait(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), Some("0" | "off" | "false" | "no"))
}

/// `LARP_LIGHTING_FIRST`: off unless `1` (or `on`, `true`, `yes`).
#[must_use]
pub fn parse_lighting_first(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1" | "on" | "true" | "yes"))
}

/// What a lighting move did (index into [`LIGHTING_MOVES`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Moved = 0,
    FewTokens = 1,
    AlreadyTaken = 2,
    AtHead = 3,
}

/// The move itself on the ring `ring` (128 entries): `pending` was pushed
/// at `at`; `head` is the next entry a thread takes. Swaps it with the head
/// when it is still there, not already the head, the head holds a job, and
/// `spare` tokens are at least [`LIGHTING_FIRST_SPARE`].
pub fn move_lighting(ring: &mut [usize], head: usize, at: usize, pending: usize, spare: i32) -> Outcome {
    let (head, at) = (head % ring.len(), at % ring.len());
    if ring[at] != pending {
        Outcome::AlreadyTaken
    } else if at == head || ring[head] == 0 {
        Outcome::AtHead
    } else if spare < LIGHTING_FIRST_SPARE {
        Outcome::FewTokens
    } else {
        ring.swap(head, at);
        Outcome::Moved
    }
}

struct Ring {
    queued: usize,
    lock_fn: extern "system" fn(usize),
    unlock_fn: extern "system" fn(usize),
    ring: usize,
    taken: usize,
    pushed: usize,
    id: usize,
    spare: usize,
    lighting_first: bool,
}

static RING: OnceLock<Ring> = OnceLock::new();
static PEAK: AtomicI32 = AtomicI32::new(0);
static FULL: AtomicU64 = AtomicU64::new(0);
static FULL_US: AtomicU64 = AtomicU64::new(0);
static LIGHTING_SLOT: AtomicUsize = AtomicUsize::new(0);
static LIGHTING_AT: AtomicUsize = AtomicUsize::new(0);
static LIGHTING_MOVES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn lighting_first(r: &Ring, slot: usize) {
    let pending = LIGHTING_SLOT.swap(0, Ordering::Relaxed);
    if pending != 0 {
        let at = LIGHTING_AT.load(Ordering::Relaxed);
        // SAFETY: the title's ring (128 pointers), its take index and the
        // spare count, under the ring's lock, which the caller holds.
        let outcome = unsafe {
            let ring = std::slice::from_raw_parts_mut(r.ring as *mut usize, QUEUE_SLOTS as usize);
            let head = ((r.taken as *const i32).read_volatile() + 1) as usize & 127;
            let spare = if r.spare != 0 { (r.spare as *const i32).read_volatile() } else { i32::MAX };
            move_lighting(ring, head, at, pending, spare)
        };
        let n = LIGHTING_MOVES[outcome as usize].fetch_add(1, Ordering::Relaxed) + 1;
        if outcome == Outcome::Moved && (n == 1 || n.is_power_of_two() && n >= 1024) {
            tracing::info!(
                moved = n,
                few_tokens = LIGHTING_MOVES[1].load(Ordering::Relaxed),
                taken = LIGHTING_MOVES[2].load(Ordering::Relaxed),
                at_head = LIGHTING_MOVES[3].load(Ordering::Relaxed),
                "render phases: lighting taken first (LARP_LIGHTING_FIRST)"
            );
        }
    }
    // SAFETY: the slot the title set up for this push (its phase's number
    // at `id`), and the ring's push index, under its lock.
    if slot != 0 && unsafe { ((slot + r.id) as *const u32).read_unaligned() } == LIGHTING {
        let at = (unsafe { (r.pushed as *const i32).read_volatile() } + 1) as usize & 127;
        LIGHTING_AT.store(at, Ordering::Relaxed);
        LIGHTING_SLOT.store(slot, Ordering::Relaxed);
    }
}

/// Called from the stub under the ring's lock before a push; returns with
/// the lock held and room for the entry. `slot` is the job's slot where a
/// phase's job is pushed, else 0.
extern "system" fn queue_room(lock: usize, slot: usize) {
    let Some(r) = RING.get() else { return };
    if r.lighting_first {
        lighting_first(r, slot);
    }
    // SAFETY: the title's count of queued entries, under its lock.
    let queued = || unsafe { (r.queued as *const i32).read_volatile() };
    let now = queued();
    let was = PEAK.fetch_max(now, Ordering::Relaxed);
    if now > was && [96, 112, 120].iter().any(|&m| was < m && now >= m) {
        tracing::warn!(queued = now, "render phases: the title's job queue held {now} of its {QUEUE_SLOTS} entries at a push");
    }
    if now < QUEUE_SLOTS {
        return;
    }
    let began = std::time::Instant::now();
    let mut turns = 0u32;
    while queued() >= QUEUE_SLOTS {
        (r.unlock_fn)(lock);
        if turns < 64 {
            std::thread::yield_now();
        } else {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        (r.lock_fn)(lock);
        turns += 1;
        // A wait that never ends (no recording thread left to take entries) would look like a
        // hang with nothing in the log: said every 5 s (LARP_PHASE_QUEUE_WAIT=0 is the way out).
        if turns % 4096 == 0 && began.elapsed().as_secs() >= 5 {
            tracing::warn!(
                waited_ms = began.elapsed().as_millis() as u64,
                "render phases: still waiting for room in the title's full job queue (LARP_PHASE_QUEUE_WAIT=0 drops the entry as the title does)"
            );
        }
    }
    let us = u64::try_from(began.elapsed().as_micros()).unwrap_or(u64::MAX);
    let n = FULL.fetch_add(1, Ordering::Relaxed) + 1;
    let total = FULL_US.fetch_add(us, Ordering::Relaxed) + us;
    if n <= 4 || n.is_power_of_two() {
        tracing::warn!(
            times = n,
            waited_us = us,
            all_ms = total / 1000,
            "render phases: the title's job queue was full; the push waited for room instead of dropping the entry \
             (LARP_PHASE_QUEUE_WAIT)"
        );
    }
}

/// The stub a push site calls: lock into `rcx`, slot (or 0) into `rdx`,
/// [`queue_room`] called with the stack aligned and its home space. The
/// title's code then pushes as when the ring was not full (it loads the
/// count and index again from memory).
#[must_use]
pub fn stub(lock_in_rdi: bool, slot_in_r14: bool, target: u64) -> Vec<u8> {
    let mut s = Vec::with_capacity(32);
    s.extend_from_slice(&[0x48, 0x83, 0xEC, 0x28]); // sub rsp, 28h
    s.extend_from_slice(if lock_in_rdi { &[0x48, 0x89, 0xF9] } else { &[0x48, 0x89, 0xD9] }); // mov rcx, rdi|rbx
    s.extend_from_slice(if slot_in_r14 { &[0x4C, 0x89, 0xF2] } else { &[0x31, 0xD2] }); // mov rdx, r14 | xor edx, edx
    s.extend_from_slice(&[0x48, 0xB8]); // mov rax, imm64
    s.extend_from_slice(&target.to_le_bytes());
    s.extend_from_slice(&[0xFF, 0xD0]); // call rax
    s.extend_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0xC3]); // add rsp, 28h; ret
    s
}

/// Install the push-site stubs. Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let wait = parse_wait(std::env::var("LARP_PHASE_QUEUE_WAIT").ok().as_deref());
    let lighting_first = parse_lighting_first(std::env::var("LARP_LIGHTING_FIRST").ok().as_deref());
    if !wait && !lighting_first {
        tracing::info!("render phases: a full job queue drops the entry, as the title does (LARP_PHASE_QUEUE_WAIT=0)");
        return;
    }
    let Some(j) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.phase_jobs) else {
        return;
    };
    // SAFETY: the title's functions at those offsets of this exact image.
    let (lock_fn, unlock_fn) = unsafe {
        (
            std::mem::transmute::<usize, extern "system" fn(usize)>(base + j.lock_fn),
            std::mem::transmute::<usize, extern "system" fn(usize)>(base + j.unlock_fn),
        )
    };
    let _ = RING.set(Ring {
        queued: base + j.queued,
        lock_fn,
        unlock_fn,
        ring: base + j.ring,
        taken: base + j.taken,
        pushed: base + j.pushed,
        id: j.id,
        spare: base + j.spare_chunks,
        lighting_first,
    });
    let mut placed = 0;
    for site in j.full_checks {
        let code = stub(site.lock_in_rdi, site.slot_in_r14, queue_room as *const () as u64);
        // SAFETY: the table is for this exact image, mapped at `base`; the
        // bytes are whole instructions compared before anything is written;
        // no title code runs yet.
        match unsafe { larp_loader::call_stub(base + site.rva, site.old, &code) } {
            Ok(()) => placed += 1,
            Err(e) => tracing::warn!("hook: the render job queue's push at title+{:#x} not placed: {e}", site.rva),
        }
    }
    tracing::info!(
        placed,
        of = j.full_checks.len(),
        lighting_first,
        "render phases: a full job queue waits for room (LARP_PHASE_QUEUE_WAIT); lighting first (LARP_LIGHTING_FIRST=1)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_default_wait_on_lighting_off() {
        assert!(parse_wait(None));
        assert!(!parse_wait(Some("0")));
        assert!(!parse_lighting_first(None));
        assert!(parse_lighting_first(Some(" 1 ")));
    }

    #[test]
    fn lighting_moves_to_head_with_tokens() {
        let mut ring = [0usize; 128];
        (10..=20).for_each(|i| ring[i] = 1000 + i);
        let pending = ring[18];
        assert_eq!(move_lighting(&mut ring, 10, 18, pending, 20), Outcome::Moved);
        assert_eq!(ring[10], pending);
        assert_eq!(ring[18], 1010);
    }

    #[test]
    fn lighting_left_alone_when_taken_at_head_or_few_tokens() {
        let mut ring = [0usize; 128];
        (10..=20).for_each(|i| ring[i] = 1000 + i);
        let before = ring;
        assert_eq!(move_lighting(&mut ring, 10, 18, 42, 99), Outcome::AlreadyTaken);
        let pending = ring[18];
        assert_eq!(move_lighting(&mut ring, 18, 18, pending, 99), Outcome::AtHead);
        assert_eq!(move_lighting(&mut ring, 30, 18, pending, 99), Outcome::AtHead);
        assert_eq!(move_lighting(&mut ring, 10, 18, pending, 15), Outcome::FewTokens);
        assert_eq!(ring, before);
    }

    #[test]
    fn ring_wraps() {
        let mut ring = [0usize; 128];
        ring[127] = 7;
        ring[1] = 9;
        assert_eq!(move_lighting(&mut ring, 127, 129, 9, 16), Outcome::Moved);
        assert_eq!((ring[127], ring[1]), (9, 7));
    }

    #[test]
    fn stub_fits_a_slot_and_ends_in_ret() {
        let s = stub(true, true, 0x1122_3344_5566_7788);
        assert!(s.len() <= 32);
        assert_eq!(*s.last().unwrap(), 0xC3);
        assert_eq!(&s[4..7], &[0x48, 0x89, 0xF9]);
        assert_eq!(&s[7..10], &[0x4C, 0x89, 0xF2]);
        assert_eq!(stub(false, false, 0).len(), 26);
    }
}
