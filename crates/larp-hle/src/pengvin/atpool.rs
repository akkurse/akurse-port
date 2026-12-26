//! `LARP_AT_POOL_GROW` (on by default on AMD cards; `0`/`off` keeps the
//! title's size): the title's `atMemoryPool` made four times larger.
//! Ported from PengVIn (`at_pool.rs`, GPL-3.0-or-later, see NOTICE.md).
//!
//! The pool (its global at `+0x8f237c8`, stored at `+0xcc1385` as the pool
//! is made) hands out 48-byte entries from a lock-free free list, with a
//! byte per entry set while it is taken. When the list runs dry the title
//! writes through the null it gets (`+0x4f3fc13`, a store to 0x10). Its
//! 20,000 entries were seen to go from 27 % to 99 % in seven minutes of a
//! busy scene, then the crash. The title sizes the pool as 48 times a count
//! from its config (`mov eax,[rax+0x18]; shl eax,4; lea ebx,[rax+rax*2]` at
//! `+0xcc83ec`) and makes the storage itself, in memory the card can read;
//! here that size is a constant of [`GROWN`] entries (3.84 MB, 2.9 MB more
//! than the title's). How full it is gets logged once a minute.
//!
//! Our record-pool hook (`apps/bogdy` heap events, `RecordPool`) reads the
//! same pool by index with a 22-bit mask: 80,000 entries fit.

use std::time::Duration;

use super::Site;
use crate::patched::Patched;

const SWITCH: &str = "LARP_AT_POOL_GROW";

/// The pool's global, written as the pool is made: `mov [rip+..], rsi`.
const MADE: Site = Site {
    at: 0xcc_1385,
    what: "atMemoryPool's global, stored as the pool is made",
    bytes: &[0x48, 0x89, 0x35, 0x3c, 0x24, 0x26, 0x08],
};
const GLOBAL: usize = 0x8f2_37c8;

/// Where the title sizes the pool (see the module notes).
const SIZED: Site = Site {
    at: 0xcc_83ec,
    what: "atMemoryPool's size, 48 times a count from the config",
    bytes: &[0x8b, 0x40, 0x18, 0xc1, 0xe0, 0x04, 0x8d, 0x1c, 0x40],
};

/// The free list's index is 17 bits: no pool has more entries.
const MOST: u32 = 0x1_ffff;
/// Four times the title's 20,000; the pool's maker takes at most 0x5fffff bytes.
pub const GROWN: u32 = 80_000;
const ENTRY: usize = 0x30;
const _: () = assert!(GROWN < MOST && GROWN as usize * ENTRY <= 0x5f_ffff);

const EVERY: Duration = Duration::from_secs(60);

/// `mov ebx, bytes` and four no-ops, as long as [`SIZED`].
fn sized_code(bytes: u32) -> [u8; 9] {
    let b = bytes.to_le_bytes();
    [0xbb, b[0], b[1], b[2], b[3], 0x90, 0x90, 0x90, 0x90]
}

/// The head of the title's pool object.
#[repr(C)]
struct Pool {
    taken: *const u8,
    _owner: u64,
    _storage: u64,
    _head: u64,
    _entry: u32,
    count: u32,
}

/// Entries taken and the pool's size; `None` while the pool is not made.
///
/// # Safety
/// `pool` is null or the title's pool object, whose `taken` bytes stay mapped.
unsafe fn sample(pool: *const Pool) -> Option<(u32, u32)> {
    if pool.is_null() {
        return None;
    }
    // SAFETY: the caller's.
    let (taken, count) = unsafe {
        (
            std::ptr::read_volatile(&(*pool).taken),
            std::ptr::read_volatile(&(*pool).count),
        )
    };
    if taken.is_null() || count == 0 || count > MOST {
        return None;
    }
    // Read while the title takes and frees: off by those in flight, fine for a trend.
    // SAFETY: the caller's; the title made `count` bytes there.
    let used = (0..count as usize)
        .filter(|&i| unsafe { std::ptr::read_volatile(taken.add(i)) } & 1 != 0)
        .count() as u32;
    Some((used, count))
}

/// The warning step reached by `percent` (one per 5 % from 90 %), if above `told`.
fn warn_step(percent: u64, told: u64) -> Option<u64> {
    (percent >= 90 && percent / 5 > told).then_some(percent / 5)
}

/// What [`install`] writes over.
pub(crate) fn patched() -> Vec<Patched> {
    vec![SIZED.whole()]
}

/// # Safety
/// The image of `size` bytes at `base` is the supported title build, stays
/// mapped for the rest of the process, and no title thread runs yet.
pub(crate) unsafe fn install(base: usize, size: usize) {
    if !super::on_unless_off(crate::pengvin::env_var(SWITCH).as_deref()) {
        tracing::info!("atMemoryPool ({SWITCH}): off, the title's 20,000 entries");
        return;
    }
    // SAFETY: the caller's.
    let bad = unsafe { super::differing(base, size, &[&MADE, &SIZED]) };
    if !bad.is_empty() {
        tracing::warn!(
            "atMemoryPool ({SWITCH}): left as it is, the title's bytes differ: {}",
            bad.join("; ")
        );
        return;
    }
    // SAFETY: the caller's; `patch` compares the bytes again before it writes.
    match unsafe {
        larp_loader::patch(
            base + SIZED.at,
            SIZED.bytes,
            &sized_code(GROWN * ENTRY as u32),
        )
    } {
        Ok(()) => tracing::info!(
            entries = GROWN,
            "atMemoryPool ({SWITCH}): grown from the title's 20,000 entries"
        ),
        Err(e) => {
            tracing::warn!("atMemoryPool ({SWITCH}): kept at the title's size: {e}");
            return;
        }
    }
    let global = base + GLOBAL;
    let spawned = std::thread::Builder::new()
        .name("bogdy-atpool".into())
        .spawn(move || {
            let mut told = 0;
            loop {
                std::thread::sleep(EVERY);
                // SAFETY: the global is in the mapped image; the pool it names is the title's.
                let pool = unsafe { std::ptr::read_volatile(global as *const *const Pool) };
                // SAFETY: as above.
                let Some((used, count)) = (unsafe { sample(pool) }) else {
                    continue;
                };
                let percent = u64::from(used) * 100 / u64::from(count);
                tracing::debug!(used, count, percent, "atMemoryPool: entries taken");
                if let Some(step) = warn_step(percent, told) {
                    told = step;
                    tracing::warn!(
                        used,
                        count,
                        percent,
                        "atMemoryPool: nearly full; the title crashes when it runs out"
                    );
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(%e, "atMemoryPool: not watched, no thread");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_size_the_pool_with_one_mov_of_the_same_length() {
        assert_eq!(
            sized_code(3_840_000),
            [0xbb, 0x00, 0x98, 0x3a, 0x00, 0x90, 0x90, 0x90, 0x90]
        );
        assert_eq!(sized_code(GROWN * ENTRY as u32).len(), SIZED.bytes.len());
        assert_eq!(GROWN * ENTRY as u32, 3_840_000);
    }

    #[test]
    fn should_count_the_entries_marked_taken() {
        let taken = [1u8, 0, 1, 1, 0, 0];
        let pool = Pool {
            taken: taken.as_ptr(),
            _owner: 0,
            _storage: 0,
            _head: 0,
            _entry: 0x30,
            count: 6,
        };
        // SAFETY: a pool of our own over `taken`.
        assert_eq!(unsafe { sample(&pool) }, Some((3, 6)));
        // SAFETY: null is allowed.
        assert_eq!(unsafe { sample(std::ptr::null()) }, None);
        let unmade = Pool {
            taken: std::ptr::null(),
            ..pool
        };
        // SAFETY: a pool of our own.
        assert_eq!(unsafe { sample(&unmade) }, None);
        let too_big = Pool {
            count: MOST + 1,
            ..pool
        };
        // SAFETY: a pool of our own; refused before any read.
        assert_eq!(unsafe { sample(&too_big) }, None);
    }

    #[test]
    fn should_warn_once_per_step_from_ninety_percent() {
        assert_eq!(warn_step(89, 0), None);
        assert_eq!(warn_step(90, 0), Some(18));
        assert_eq!(warn_step(93, 18), None);
        assert_eq!(warn_step(95, 18), Some(19));
        assert_eq!(warn_step(100, 19), Some(20));
    }

    #[test]
    fn should_leave_another_build_untouched() {
        let image = vec![0u8; SIZED.at + 16];
        // SAFETY: a buffer of ours standing for an image of another build.
        let bad = unsafe {
            super::super::differing(image.as_ptr() as usize, image.len(), &[&MADE, &SIZED])
        };
        assert_eq!(bad.len(), 2);
    }
}
