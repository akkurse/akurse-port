//! `LARP_JOB_CONTEXTS` (off by default, the title's count; `1`/`on` asks for
//! at least [`LEAST`], a number from 2 to [`MOST`] for at least that many;
//! all GPUs): the pool of batch contexts of the title's frame task graph
//! made larger. Ported from larp-more-better (`jobpool.rs`) and PengVIn
//! (`x3d_fixes.rs`), both GPL-3.0-or-later, see NOTICE.md.
//!
//! Each batch of a parallel-for takes one context (0x9660 bytes) from a
//! lock-free free list made once at boot, and the last of its jobs to finish
//! gives it back. With every context taken the next batch ends the title at
//! the `int3` at `+0x8f67e7`: larp's author saw it with the job workers short
//! of processor time while batches kept being started. The pool's maker
//! (`+0x5ada140`) asks the title's pool-size lookup (`+0x50cef40`) for the
//! count; that one call is aimed at [`count`], so no other pool changes.
//!
//! Sixteen contexts are 0.6 MB, made once.

use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU32, AtomicUsize};

use super::Site;
use crate::patched::Patched;

const SWITCH: &str = "LARP_JOB_CONTEXTS";

/// The maker's `call +0x50cef40`.
const CALL: [u8; 5] = [0xe8, 0xdb, 0x4d, 0x5f, 0xff];
const ASKED: Site = Site {
    at: 0x5ad_a160,
    what: "the job contexts' count asked for",
    bytes: &CALL,
};
/// The lookup: `(table, buckets, hash, default) -> count`, a leaf that walks one chain.
const LOOKUP: Site = Site {
    at: 0x50c_ef40,
    what: "the pool-size lookup",
    bytes: &[
        0x85, 0xd2, 0x74, 0x2a, 0x41, 0x89, 0xd2, 0x44, 0x89, 0xc0, 0x31, 0xd2, 0x41, 0xf7, 0xf2,
        0x48, 0x8b, 0x04, 0xd1,
    ],
};
/// The pool's name in the title's pool sizes.
const POOL: u32 = 0x2b86_8553;
/// Bytes of one context.
const CONTEXT: u32 = 0x9660;

/// What the pool has at least with the switch only on.
const LEAST: u32 = 16;
/// The most that can be asked for (9.4 MB).
const MOST: u32 = 256;
/// The title's own limits: 17 bits of index, and the pool's bytes in 32 bits.
const _: () = assert!(MOST < 0x1_fffe && (MOST as u64) * (CONTEXT as u64) < u32::MAX as u64);

static TITLES: AtomicUsize = AtomicUsize::new(0);
static AT_LEAST: AtomicU32 = AtomicU32::new(0);

type Lookup = extern "system" fn(usize, u32, u32, u32) -> u32;

/// The contexts asked for: `None` keeps the title's count.
fn parse(raw: Option<&str>) -> Option<u32> {
    if super::on_if_asked(raw) {
        return Some(LEAST);
    }
    let n = raw?.trim().parse::<u32>().ok()?;
    (n >= 2).then_some(n.min(MOST))
}

/// The count the pool `hash` is made with where the title has `titles`: never fewer.
fn raised(hash: u32, titles: u32, least: u32) -> u32 {
    if hash == POOL {
        titles.max(least)
    } else {
        titles
    }
}

/// In place of the maker's one call of the lookup.
extern "system" fn count(table: usize, buckets: u32, hash: u32, default: u32) -> u32 {
    // SAFETY: the title's lookup, compared at install, with its own arguments.
    let lookup = unsafe { std::mem::transmute::<usize, Lookup>(TITLES.load(Acquire)) };
    let titles = lookup(table, buckets, hash, default);
    let made = raised(hash, titles, AT_LEAST.load(Relaxed));
    tracing::info!(
        titles,
        made,
        "job contexts ({SWITCH}): the pool of the title's batch contexts made"
    );
    made
}

/// What [`install`] writes over.
pub(crate) fn patched() -> Vec<Patched> {
    vec![ASKED.whole()]
}

/// # Safety
/// The image of `size` bytes at `base` is the supported title build, stays
/// mapped for the rest of the process, and no title thread runs yet.
pub(crate) unsafe fn install(base: usize, size: usize) {
    let Some(least) = parse(super::guard(SWITCH).as_deref()) else {
        tracing::info!("job contexts ({SWITCH}): off, the title's count");
        return;
    };
    // SAFETY: the caller's.
    let bad = unsafe { super::differing(base, size, &[&ASKED, &LOOKUP]) };
    if !bad.is_empty() {
        tracing::warn!(
            "job contexts ({SWITCH}): left as they are, the title's bytes differ: {}",
            bad.join("; ")
        );
        return;
    }
    AT_LEAST.store(least, Relaxed);
    TITLES.store(base + LOOKUP.at, Release);
    // SAFETY: a direct call of the lookup, compared above; `count` has its arguments and
    // return; nothing runs the title yet.
    match unsafe { larp_loader::call_site(base + ASKED.at, &CALL, count as *const () as usize) } {
        Ok(()) => tracing::info!(least, "job contexts ({SWITCH}): placed"),
        Err(e) => tracing::warn!("job contexts ({SWITCH}): not placed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_read_the_switch_as_on_off_or_a_count() {
        for v in [None, Some(""), Some("0"), Some("off"), Some("what")] {
            assert_eq!(parse(v), None, "{v:?}");
        }
        for v in ["1", " 1 ", "on", "yes"] {
            assert_eq!(parse(Some(v)), Some(LEAST), "{v}");
        }
        assert_eq!(parse(Some("2")), Some(2));
        assert_eq!(parse(Some(" 32 ")), Some(32));
        assert_eq!(parse(Some("100000")), Some(MOST));
    }

    #[test]
    fn should_raise_only_that_pool_and_never_lower_it() {
        assert_eq!(raised(POOL, 3, 16), 16);
        assert_eq!(raised(POOL, 48, 16), 48);
        assert_eq!(raised(POOL + 1, 3, 16), 3);
    }

    #[test]
    fn should_aim_a_call_that_named_the_lookup() {
        let rel = i32::from_le_bytes(CALL[1..].try_into().unwrap());
        assert_eq!((ASKED.at + 5).wrapping_add_signed(rel as isize), LOOKUP.at);
    }

    #[test]
    fn should_ask_the_title_s_lookup_and_raise_its_answer() {
        extern "system" fn titles(_: usize, _: u32, _: u32, default: u32) -> u32 {
            default + 2
        }
        TITLES.store(titles as *const () as usize, Release);
        AT_LEAST.store(16, Relaxed);
        assert_eq!(count(0, 0, POOL, 1), 16);
        assert_eq!(count(0, 0, POOL, 40), 42);
        assert_eq!(count(0, 0, 7, 1), 3);
    }
}
