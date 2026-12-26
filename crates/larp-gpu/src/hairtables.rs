//! The colour tables of hair, read when the title records their copy.
//!
//! The title fills two small textures from a buffer every frame, with a few
//! rows of colours for each character's hair. The rows move as characters
//! come and go, and at a low frame rate the title can write the next frame's
//! into the same buffer before this frame's list is submitted. A copy from a
//! buffer reads it at the submission (`HostList::defer_fill`), so the hair
//! of one frame could take the rows of the next, and flash grey.
//!
//! The pass that puts hair into the G-buffer names both textures in its
//! table of views ([`note`]). From then on a copy into one of them reads the
//! buffer where the title records it (`crate::list`). Where that cannot be
//! done the copy reads it at the submission, as every other one does.
//! `LARP_HAIR_TABLES=0` leaves them all there.
//!
//! After VODKA v0.9.2 (GPL-3.0-or-later: its issue 4932 and its pull request
//! 1881, by sanleesam, pedrovl97-netizen, fromthemoonx and 1tsethan), adapted
//! by hand on 2026-12-24: what was changed is in `CREDITS.md`.

use std::sync::Mutex;
use std::sync::atomic::{
    AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

use crate::descriptor::View;

/// The programs of the pass (`CS_ResolveToGBufferTiled`, eight variants).
const RESOLVE: [&str; 8] = [
    "1c8165626a581de4",
    "0ccc14877cbec21e",
    "a83a0864ccef9b67",
    "738350c1a01b713a",
    "d240837d597ce9d1",
    "f7fecc64e2b98ed5",
    "0c0380d9ec648626",
    "54bcc8478432ba15",
];

/// Where the pass has their views: the first root table, 248 and 256 dwords
/// (992 and 1024 bytes) in. Both the programs and these places are as VODKA
/// found them. Were they others, no copy would go into what is named here,
/// and every one would be left to the submission.
pub(crate) const VIEWS_AT: (usize, [u64; 2]) = (0, [31 * 8, 32 * 8]);

/// The most bytes a table's copy is read of where it is recorded: the tables
/// are small, a larger copy is not what this is for.
const MOST: u64 = 16 << 20;

/// The two textures, as the pass last named them (0: not known).
///
/// [`Tables::holds`], asked at every texture copy of the title's, takes no
/// lock. A naming and a release exclude each other, and a naming that a
/// release came between is looked up again: a resource let go of while its
/// view was being read is never named after it is gone.
struct Tables {
    at: [AtomicUsize; 2],
    released: AtomicU64,
    lock: Mutex<()>,
}

static TABLES: Tables = Tables::new();

impl Tables {
    const fn new() -> Self {
        Self {
            at: [const { AtomicUsize::new(0) }; 2],
            released: AtomicU64::new(0),
            lock: Mutex::new(()),
        }
    }

    /// `views` is asked with no lock of ours held (it takes the views' own),
    /// and once more if a resource was let go of meanwhile. After a second
    /// one the pass's next dispatch names them. A view that is missing or
    /// no shader resource's leaves the one known. (A buffer's would be
    /// named: harmless, no copy into a buffer is a table's, and it is
    /// forgotten when it goes, as a texture is.)
    fn note(&self, mut views: impl FnMut() -> [Option<View>; 2]) {
        for _ in 0..2 {
            let released = self.released.load(Acquire);
            let found = views();
            let _naming = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            if self.released.load(Acquire) != released {
                continue;
            }
            for (at, view) in self.at.iter().zip(found) {
                if let Some(View::Shader(texture, _)) = view {
                    at.store(texture, Release);
                }
            }
            return;
        }
    }

    #[inline]
    fn holds(&self, texture: usize) -> bool {
        texture != 0 && self.at.iter().any(|at| at.load(Relaxed) == texture)
    }

    fn both(&self) -> bool {
        self.at.iter().all(|at| at.load(Relaxed) != 0)
    }

    fn forget(&self, texture: usize) {
        let _releasing = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.released.fetch_add(1, Release);
        for at in &self.at {
            if at.load(Relaxed) == texture {
                at.store(0, Release);
            }
        }
    }
}

/// Whether the program `hash` is one of the pass's: asked once, when a
/// pipeline is made. Never with `LARP_HAIR_TABLES=0`, and then no texture
/// is ever named.

fn enabled() -> bool {
    #[cfg(test)]
    if let Some(force) = tests::FORCE.get() {
        return force;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool(&ON, "LARP_HAIR_TABLES", "hair colour table recording snapshots")
}

pub(crate) fn resolves(hash: &str) -> bool {
    RESOLVE.contains(&hash) && enabled()
}

/// The pass is dispatched with the views that `views` finds at [`VIEWS_AT`].
pub(crate) fn note(views: impl FnMut() -> [Option<View>; 2]) {
    #[cfg(test)]
    tests::count(&tests::LOOKED);
    TABLES.note(views);
    // With the two lines of `read` and the one of `written_first`, a log
    // tells a pass that never came from tables whose copy never did.
    static SAID: std::sync::Once = std::sync::Once::new();
    if !SAID.is_completed() && TABLES.both() {
        SAID.call_once(|| tracing::info!("hair: the pass that draws it named its two colour tables"));
    }
}

/// The title let go of the resource object `texture`: another one at its
/// address is no table until the pass names it.
pub(crate) fn forget(texture: usize) {
    TABLES.forget(texture);
}

/// Whether a copy into title resource `to` fills a colour table. Two loads
/// for any other texture; a footprint is a place in a buffer, never a table.
#[inline]
pub(crate) fn fills(footprint: bool, to: usize) -> bool {
    !footprint && TABLES.holds(to)
}

/// Puts the `len` bytes at `from`, title memory a table's copy reads, into
/// `to`, memory of ours, as they are now. False where that cannot be (more
/// than [`MOST`], or a page that is not there): `to` may then hold a part of
/// them, and the copy is left to the submission.
pub(crate) fn read(to: *mut u8, from: *const u8, len: usize) -> bool {
    #[cfg(test)]
    tests::count(&tests::READ);
    let whole = len as u64 <= MOST && unsafe { crate::host::read_title(from, std::slice::from_raw_parts_mut(to, len)) };
    static SAID: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
    SAID[usize::from(whole)].call_once(|| {
        if whole {
            tracing::info!(len, "hair: its colour tables are read where the title records their copy (LARP_HAIR_TABLES)");
        } else {
            tracing::warn!(len, "hair: a colour table could not be read where its copy is recorded, left to the submission (said once)");
        }
    });
    whole
}

/// A table's copy is left to the submission because its own list writes the
/// rows before it: said once, so that a log shows why nothing was read.
#[allow(dead_code)]
pub(crate) fn written_first() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!("hair: a colour table's rows are written by the list that copies them, left to the submission (said once)");
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    type Count = std::thread::LocalKey<std::cell::Cell<u32>>;

    thread_local! {
        /// How often this thread looked the pass's views up, and read a
        /// copy's source where it was recorded.
        pub(super) static LOOKED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        pub(super) static READ: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        pub(super) static FORCE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }

    pub(super) fn count(what: &'static Count) {
        what.set(what.get() + 1);
    }

    
    fn with_forced<T>(val: bool, f: impl FnOnce() -> T) -> T {
        struct Restore(Option<bool>);
        impl Drop for Restore {
            fn drop(&mut self) { FORCE.set(self.0); }
        }
        let _r = Restore(FORCE.replace(Some(val)));
        f()
    }

    #[allow(dead_code)]
    pub(crate) fn looked() -> u32 {
        LOOKED.get()
    }

    #[allow(dead_code)]
    pub(crate) fn reads() -> u32 {
        READ.get()
    }

    fn texture(at: usize) -> Option<View> {
        Some(View::Shader(at, None))
    }

    /// The pass names `at`. (Again if textures that tests beside this one
    /// let go of came between.)
    pub(crate) fn name(at: [usize; 2]) {
        while !at.iter().all(|&at| fills(false, at)) {
            TABLES.note(|| at.map(texture));
        }
    }

    #[test]
    fn only_the_textures_the_pass_last_named_are_tables() {
        let tables = Tables::new();
        assert!(!tables.holds(0) && !tables.holds(0x10));
        tables.note(|| [texture(0x10), texture(0x20)]);
        assert!(tables.holds(0x10) && tables.holds(0x20) && !tables.holds(0x30));
        // Missing, or of another kind: the one known stays.
        tables.note(|| [None, Some(View::Constant(0x30, 256))]);
        assert!(tables.holds(0x10) && tables.holds(0x20) && !tables.holds(0x30));
        // Made again by the title: the new one, and no longer the old.
        tables.note(|| [texture(0x40), None]);
        assert!(tables.holds(0x40) && tables.holds(0x20) && !tables.holds(0x10));
    }

    #[test]
    fn a_table_let_go_of_is_forgotten_until_it_is_named_again() {
        let tables = Tables::new();
        tables.note(|| [texture(0x10), texture(0x20)]);
        tables.forget(0x10);
        assert!(!tables.holds(0x10) && tables.holds(0x20));
        tables.forget(0x30);
        assert!(tables.holds(0x20), "another texture's release leaves the tables");
        tables.note(|| [texture(0x10), None]);
        assert!(tables.holds(0x10) && tables.holds(0x20));
    }

    #[test]
    fn a_texture_let_go_of_while_its_view_is_read_is_not_named() {
        let tables = Tables::new();
        let mut asked = 0;
        tables.note(|| {
            asked += 1;
            if asked == 1 {
                // Released right after its view was found: gone from the
                // views the second time.
                tables.forget(0x90);
                [texture(0x90), texture(0xa0)]
            } else {
                [None, texture(0xa0)]
            }
        });
        assert_eq!(asked, 2);
        assert!(!tables.holds(0x90) && tables.holds(0xa0));
        // A release both times: nothing is named.
        tables.note(|| {
            tables.forget(0xb0);
            [texture(0xb0), None]
        });
        assert!(!tables.holds(0xb0) && tables.holds(0xa0));
    }

    #[test]
    fn a_copy_into_a_buffer_or_another_texture_is_none_of_theirs() {
        name([0x7a10, 0x7a20]);
        assert!(fills(false, 0x7a10) && fills(false, 0x7a20));
        assert!(!fills(true, 0x7a10), "a footprint is a place in a buffer");
        assert!(!fills(false, 0x7a30) && !fills(false, 0));
        forget(0x7a10);
        assert!(!fills(false, 0x7a10) && fills(false, 0x7a20));
        forget(0x7a20);
        assert!(!fills(false, 0x7a20));
    }

    #[test]
    fn the_pass_is_told_by_its_whole_hash_and_by_none_with_the_switch_off() {
        with_forced( true, || {
            assert!(RESOLVE.iter().all(|hash| resolves(hash)));
            assert!(!resolves("1c81") && !resolves("") && !resolves("9a33a94e28209a2f"));
        });
        with_forced( false, || {
            assert!(!RESOLVE.iter().any(|hash| resolves(hash)));
        });
    }

    #[test]
    fn a_table_is_read_whole_or_left_to_the_submission() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        for len in [1, 31, 256, 4096, 64 * 4 * 150] {
            let mut rows = vec![0x11u8; len];
            let mut to = vec![0xa5u8; len + 2];
            assert!(read(to[1..].as_mut_ptr(), rows.as_ptr(), len));
            // The next frame's rows, before the submission.
            rows.fill(0x22);
            assert!(to[1..=len].iter().all(|&b| b == 0x11), "{len}");
            assert_eq!((to[0], to[len + 1]), (0xa5, 0xa5), "{len}");
        }
        // SAFETY: two pages reserved, the first given memory, let go of below.
        let pages = unsafe {
            let at = VirtualAlloc(std::ptr::null(), 0x2000, MEM_RESERVE, PAGE_READWRITE).cast::<u8>();
            assert!(!at.is_null());
            assert!(!VirtualAlloc(at.cast(), 0x1000, MEM_COMMIT, PAGE_READWRITE).is_null());
            at
        };
        let mut to = vec![0u8; 0x2000];
        assert!(read(to.as_mut_ptr(), pages, 0x1000));
        assert!(!read(to.as_mut_ptr(), pages, 0x2000), "its second page is not there");
        // SAFETY: reserved above.
        unsafe { VirtualFree(pages.cast(), 0, MEM_RELEASE) };
        // Refused by its size alone: nothing is read or written.
        assert!(!read(std::ptr::null_mut(), std::ptr::null(), MOST as usize + 1));
    }
}
