// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later
//
// Coroq's `coroq-base/src/shortcuts.rs` (8b28a0c2), modified by Suspect on 2026-12-25: the end of the run and a crash
// ([`put_back_for_good`]) in place of the watcher that outlives Coroq's engine, the repair of what a killed run left,
// the later looks ([`look_again`]), and the comments.

//! Windows' keyboard shortcuts that open a window over the game.
//!
//! Shift pressed five times makes Windows ask, over the game, whether to turn on Sticky Keys, and the question takes the
//! keyboard; Shift is the key to sprint. The right Shift held for eight seconds does the same for Filter Keys, and Num
//! Lock held for five for Toggle Keys. While the game's window is in front the three shortcuts are set aside, as
//! Microsoft advises for games, and they are put back when it no longer is, when the run ends and when it crashes.
//!
//! Someone who uses one of the features keeps it, and its shortcut: a feature that is on is left alone. So are a
//! shortcut already turned off and a change made meanwhile. The registry is never written.
//!
//! A process killed from outside puts nothing back, and Windows keeps the shortcuts off until the user signs out. The
//! next run sees it: Windows' settings then differ from those the user has saved in the registry by the shortcuts
//! alone, and leaving that run's window puts the saved ones back.
//!
//! `LARP_STICKY_KEYS_GUARD=0` leaves the shortcuts to Windows.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::time::Duration;

const SWITCH: &str = "LARP_STICKY_KEYS_GUARD";
/// `SKF_STICKYKEYSON`, `TKF_TOGGLEKEYSON`, `FKF_FILTERKEYSON`.
const IN_USE: u32 = 1;
/// `SKF_HOTKEYACTIVE | SKF_CONFIRMHOTKEY`, and the same bits of the other two.
const SHORTCUT: u32 = 4 | 8;
/// The words of the largest of the three structures, `FILTERKEYS`.
const WORDS: usize = 6;

struct Feature {
    name: &'static str,
    /// `SPI_GET...` and `SPI_SET...`.
    read: u32,
    write: u32,
    /// The size of its structure, whose first word that is and whose second holds the flags.
    bytes: u32,
    /// Its key under `HKCU\Control Panel\Accessibility`, whose value `Flags` is the flags the user has saved.
    key: &'static str,
}

const FEATURES: [Feature; 3] = [
    Feature { name: "Sticky Keys", read: 0x3a, write: 0x3b, bytes: 8, key: "StickyKeys" },
    Feature { name: "Toggle Keys", read: 0x34, write: 0x35, bytes: 8, key: "ToggleKeys" },
    Feature { name: "Filter Keys", read: 0x32, write: 0x33, bytes: 24, key: "Keyboard Response" },
];

/// How long after the window came to the front, and after the look before, the shortcuts are looked at again: another
/// game that sets them aside too, still busy when it was left, puts them back late, over this one.
const LOOKS_AGAIN: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(4), Duration::from_secs(10)];

type Settings = [u32; WORDS];
/// Per feature the settings to put back; none where the first word is 0.
type Held = [[AtomicU32; WORDS]; FEATURES.len()];

static HELD: Held = [const { [const { AtomicU32::new(0) }; WORDS] }; FEATURES.len()];
/// One change at a time.
static TURN: Mutex<()> = Mutex::new(());
/// The run is ending: nothing is set aside any more.
static ENDED: AtomicBool = AtomicBool::new(false);
/// How often the window came to the front or left it; changed with [`TURN`] held.
static TURNS: AtomicU64 = AtomicU64::new(0);

trait Keyboard {
    fn read(&self, feature: &Feature) -> Option<Settings>;
    /// The flags the user has saved for the sessions to come.
    fn saved(&self, feature: &Feature) -> Option<u32>;
    fn write(&self, feature: &Feature, settings: Settings) -> bool;
}

/// The game's window came to the front, or no longer is there.
pub fn window_in_front(front: bool) {
    if !guarded() {
        return;
    }
    let (names, turn) = {
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        (turned(&system::Windows, &HELD, front, &ENDED), TURNS.fetch_add(1, Ordering::Relaxed) + 1)
    };
    if front {
        look_again(turn);
    }
    static SAID: AtomicBool = AtomicBool::new(false);
    if !names.is_empty() && !SAID.swap(true, Ordering::Relaxed) {
        tracing::info!(
            "keyboard: the shortcuts of {} are set aside while the game's window is in front, such as Shift pressed five \
             times ({SWITCH}=0: left to Windows)",
            names.join(", ")
        );
    }
}

/// Sets the shortcuts aside again at each of [`LOOKS_AGAIN`] if another program has put them back, until the window
/// leaves the front (`turn` is no longer the last).
fn look_again(turn: u64) {
    let _ = std::thread::Builder::new().name("larp-shortcuts".into()).spawn(move || {
        for wait in LOOKS_AGAIN {
            std::thread::sleep(wait);
            let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
            if TURNS.load(Ordering::Relaxed) != turn {
                return;
            }
            turned(&system::Windows, &HELD, true, &ENDED);
        }
    });
}

/// The process may be about to end with nothing else run (a panic; one that is caught goes on): the shortcuts are put
/// back until the window next comes to the front, or the next look. It waits for nothing.
pub fn put_back_now() {
    if let Some(_turn) = free(&TURN) {
        put_back(&system::Windows, &HELD);
    }
}

/// The run ends, or has crashed: the shortcuts are put back and stay. It waits for nothing, for a crash can come with the
/// lock held; whoever holds it then puts them back ([`turned`]).
pub fn put_back_for_good() {
    ENDED.store(true, Ordering::SeqCst);
    if let Some(_turn) = free(&TURN) {
        put_back(&system::Windows, &HELD);
    }
}

fn free(turn: &Mutex<()>) -> Option<MutexGuard<'_, ()>> {
    match turn.try_lock() {
        Ok(turn) => Some(turn),
        Err(TryLockError::Poisoned(turn)) => Some(turn.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

fn guarded() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(SWITCH).is_none() || crate::switch::on(SWITCH))
}

/// Sets the shortcuts aside or puts them back; the names of those set aside. `ended` is looked at again after setting
/// them aside, since [`put_back_for_good`] does not wait.
fn turned(keyboard: &impl Keyboard, held: &Held, front: bool, ended: &AtomicBool) -> Vec<&'static str> {
    let names = if front && !ended.load(Ordering::SeqCst) { set_aside(keyboard, held) } else { Vec::new() };
    if !front || ended.load(Ordering::SeqCst) {
        put_back(keyboard, held);
    }
    names
}

fn quiet(mut settings: Settings) -> Settings {
    settings[1] &= !SHORTCUT;
    settings
}

/// The settings to put back later, if the shortcut is to be set aside: as they are, or with the flags the user has saved
/// where the shortcut alone is missing from them, as a run killed with it set aside leaves them.
fn to_put_back(keyboard: &impl Keyboard, feature: &Feature) -> Option<Settings> {
    let mut found = keyboard.read(feature)?;
    if found[1] & SHORTCUT == 0 {
        found[1] = keyboard.saved(feature).filter(|saved| saved & !SHORTCUT == found[1])?;
    }
    (found[1] & IN_USE == 0 && found[1] & SHORTCUT != 0).then_some(found)
}

fn set_aside(keyboard: &impl Keyboard, held: &Held) -> Vec<&'static str> {
    let mut names = Vec::new();
    for (feature, place) in FEATURES.iter().zip(held) {
        if place[0].load(Ordering::Acquire) != 0 {
            // Held already: set aside again if another program has put back just what is held.
            let kept: Settings = std::array::from_fn(|w| place[w].load(Ordering::Acquire));
            if keyboard.read(feature) == Some(kept) {
                keyboard.write(feature, quiet(kept));
            }
            continue;
        }
        let Some(found) = to_put_back(keyboard, feature) else { continue };
        // The first word last: it says that the others hold.
        for (word, value) in place.iter().zip(found).rev() {
            word.store(value, Ordering::Release);
        }
        if keyboard.write(feature, quiet(found)) {
            names.push(feature.name);
        } else {
            place[0].store(0, Ordering::Release);
        }
    }
    names
}

fn put_back(keyboard: &impl Keyboard, held: &Held) -> Vec<&'static str> {
    let mut names = Vec::new();
    for (feature, place) in FEATURES.iter().zip(held) {
        let found: Settings = std::array::from_fn(|w| place[w].load(Ordering::Acquire));
        if found[0] == feature.bytes
            && keyboard.read(feature) == Some(quiet(found))
            && keyboard.write(feature, found)
        {
            names.push(feature.name);
        }
        place[0].store(0, Ordering::Release);
    }
    names
}

#[cfg(windows)]
mod system {
    use super::{Feature, Keyboard, Settings};
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::sync::OnceLock;

    type Call = unsafe extern "system" fn(u32, u32, *mut c_void, u32) -> i32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            key: isize,
            path: *const u16,
            name: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            bytes: *mut u32,
        ) -> i32;
    }

    pub(super) struct Windows;

    /// `SystemParametersInfoW`, found when it is first asked for: the tools that use this crate need no `user32`.
    fn system_parameters() -> Option<Call> {
        const SYSTEM32: u32 = 0x800;
        static CALL: OnceLock<Option<Call>> = OnceLock::new();
        *CALL.get_or_init(|| {
            let name: Vec<u16> = "user32.dll\0".encode_utf16().collect();
            // SAFETY: two names that end in 0, live across the calls; the library is never let go.
            let found = unsafe {
                let module = LoadLibraryExW(name.as_ptr(), null_mut(), SYSTEM32);
                if module.is_null() { null_mut() } else { GetProcAddress(module, c"SystemParametersInfoW".as_ptr().cast()) }
            };
            // SAFETY: the function's type, as Windows documents it.
            (!found.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, Call>(found) })
        })
    }

    impl Keyboard for Windows {
        fn read(&self, feature: &Feature) -> Option<Settings> {
            let mut settings = [feature.bytes, 0, 0, 0, 0, 0];
            // SAFETY: a structure of the size said, live across the call.
            let done = unsafe { system_parameters()?(feature.read, feature.bytes, settings.as_mut_ptr().cast(), 0) };
            (done != 0).then_some(settings)
        }

        fn saved(&self, feature: &Feature) -> Option<u32> {
            /// `HKEY_CURRENT_USER`, a negative number that keeps its sign, and `RRF_RT_REG_SZ`.
            const USER: isize = 0x8000_0001_u32 as i32 as isize;
            const TEXT: u32 = 2;
            let path: Vec<u16> =
                format!("Control Panel\\Accessibility\\{}\0", feature.key).encode_utf16().collect();
            let name: Vec<u16> = "Flags\0".encode_utf16().collect();
            let mut text = [0u16; 16];
            let mut bytes = size_of_val(&text) as u32;
            // SAFETY: two names that end in 0 and room for as many bytes as said, live across the call; it only reads.
            let failed = unsafe {
                RegGetValueW(USER, path.as_ptr(), name.as_ptr(), TEXT, null_mut(), text.as_mut_ptr().cast(), &mut bytes)
            };
            let end = text.iter().position(|&c| c == 0)?;
            if failed != 0 { None } else { String::from_utf16_lossy(&text[..end]).trim().parse().ok() }
        }

        /// The last argument is 0: for this session, with nothing written to the registry.
        fn write(&self, feature: &Feature, mut settings: Settings) -> bool {
            // SAFETY: as in `read`.
            system_parameters()
                .is_some_and(|call| unsafe { call(feature.write, feature.bytes, settings.as_mut_ptr().cast(), 0) } != 0)
        }
    }
}

#[cfg(not(windows))]
mod system {
    use super::{Feature, Keyboard, Settings};

    pub(super) struct Windows;

    impl Keyboard for Windows {
        fn read(&self, _: &Feature) -> Option<Settings> {
            None
        }

        fn saved(&self, _: &Feature) -> Option<u32> {
            None
        }

        fn write(&self, _: &Feature, _: Settings) -> bool {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// A PC of the tests': none of them changes this one's settings.
    struct Pc {
        settings: RefCell<[Settings; 3]>,
        saved: [u32; 3],
        writes: Cell<usize>,
        refuses: bool,
        /// Raised at the first write, as by a crash on another thread.
        crashes: Option<&'static AtomicBool>,
    }

    impl Keyboard for Pc {
        fn read(&self, feature: &Feature) -> Option<Settings> {
            let at = FEATURES.iter().position(|f| f.read == feature.read)?;
            Some(self.settings.borrow()[at])
        }

        fn saved(&self, feature: &Feature) -> Option<u32> {
            FEATURES.iter().position(|f| f.key == feature.key).map(|at| self.saved[at])
        }

        fn write(&self, feature: &Feature, settings: Settings) -> bool {
            if self.refuses {
                return false;
            }
            if let Some(ended) = self.crashes {
                ended.store(true, Ordering::SeqCst);
            }
            let at = FEATURES.iter().position(|f| f.write == feature.write).unwrap();
            self.settings.borrow_mut()[at] = settings;
            self.writes.set(self.writes.get() + 1);
            true
        }
    }

    fn pc(flags: [u32; 3]) -> Pc {
        let [sticky, toggle, filter] = flags;
        let settings = [[8, sticky, 0, 0, 0, 0], [8, toggle, 0, 0, 0, 0], [24, filter, 1000, 1000, 500, 0]];
        Pc { settings: RefCell::new(settings), saved: flags, writes: Cell::new(0), refuses: false, crashes: None }
    }

    fn none() -> Held {
        std::array::from_fn(|_| std::array::from_fn(|_| AtomicU32::new(0)))
    }

    fn flags(pc: &Pc) -> [u32; 3] {
        pc.settings.borrow().map(|s| s[1])
    }

    const NEW_PC: [u32; 3] = [510, 62, 126];
    const SET_ASIDE: [u32; 3] = [498, 50, 114];

    #[test]
    fn a_new_pc_loses_its_shortcuts_in_the_game_and_has_them_back_after() {
        let (pc, held) = (pc(NEW_PC), none());
        let before = *pc.settings.borrow();
        assert_eq!(set_aside(&pc, &held), ["Sticky Keys", "Toggle Keys", "Filter Keys"]);
        assert_eq!(flags(&pc), SET_ASIDE);
        assert_eq!(pc.settings.borrow()[2][2..], before[2][2..]);
        assert!(set_aside(&pc, &held).is_empty(), "told twice that the window is in front");
        assert_eq!(put_back(&pc, &held), ["Sticky Keys", "Toggle Keys", "Filter Keys"]);
        assert_eq!(*pc.settings.borrow(), before);
        assert!(put_back(&pc, &held).is_empty());
        assert_eq!(pc.writes.get(), 6);
    }

    #[test]
    fn what_a_player_uses_or_turned_off_is_left_alone() {
        let (pc, held) = (pc([510 | IN_USE, 50, 126 | IN_USE]), none());
        assert!(set_aside(&pc, &held).is_empty() && put_back(&pc, &held).is_empty());
        assert_eq!((flags(&pc), pc.writes.get()), ([511, 50, 127], 0));
    }

    #[test]
    fn what_a_killed_run_left_is_put_back_by_the_next() {
        let (mut pc, held) = (pc(SET_ASIDE), none());
        pc.saved = NEW_PC;
        assert_eq!(set_aside(&pc, &held).len(), 3);
        assert_eq!(flags(&pc), SET_ASIDE);
        assert_eq!(put_back(&pc, &held).len(), 3);
        assert_eq!(flags(&pc), NEW_PC);
        // Saved settings that differ in more than the shortcut, or a feature saved as in use, say nothing of a killed run.
        pc.saved = [NEW_PC[0] ^ 0x100, SET_ASIDE[1], NEW_PC[2] | IN_USE];
        *pc.settings.borrow_mut() = super::tests::pc(SET_ASIDE).settings.into_inner();
        assert!(set_aside(&pc, &held).is_empty() && put_back(&pc, &held).is_empty());
        assert_eq!(flags(&pc), SET_ASIDE);
    }

    #[test]
    fn a_game_left_late_does_not_take_the_guard_of_the_one_in_front() {
        let (pc, left, front, ended) = (pc(NEW_PC), none(), none(), AtomicBool::new(false));
        turned(&pc, &left, true, &ended);
        turned(&pc, &front, true, &ended);
        turned(&pc, &left, false, &ended);
        assert_eq!(flags(&pc), NEW_PC, "the one that was left put them back over the one in front");
        turned(&pc, &front, true, &ended);
        assert_eq!(flags(&pc), SET_ASIDE, "looked at again");
        turned(&pc, &front, false, &ended);
        assert_eq!(flags(&pc), NEW_PC);
    }

    #[test]
    fn a_change_made_meanwhile_is_kept() {
        let (pc, held) = (pc(NEW_PC), none());
        set_aside(&pc, &held);
        pc.settings.borrow_mut()[0][1] = 511;
        assert_eq!(put_back(&pc, &held), ["Toggle Keys", "Filter Keys"]);
        assert_eq!(flags(&pc), [511, 62, 126]);
    }

    #[test]
    fn a_refusal_of_windows_holds_nothing() {
        let (mut pc, held) = (pc(NEW_PC), none());
        pc.refuses = true;
        assert!(set_aside(&pc, &held).is_empty());
        assert!(held.iter().all(|place| place[0].load(Ordering::Relaxed) == 0));
    }

    #[test]
    fn leaving_the_window_puts_them_back_and_coming_back_sets_them_aside_again() {
        let (pc, held, ended) = (pc(NEW_PC), none(), AtomicBool::new(false));
        for _ in 0..3 {
            assert_eq!(turned(&pc, &held, true, &ended).len(), 3);
            assert_eq!(flags(&pc), SET_ASIDE);
            assert!(turned(&pc, &held, false, &ended).is_empty());
            assert_eq!(flags(&pc), NEW_PC);
        }
    }

    #[test]
    fn nothing_is_set_aside_once_the_run_ends() {
        static ENDED: AtomicBool = AtomicBool::new(false);
        let (mut pc, held) = (pc(NEW_PC), none());
        pc.crashes = Some(&ENDED);
        turned(&pc, &held, true, &ENDED);
        assert_eq!(flags(&pc), NEW_PC, "a crash while they were being set aside");
        let writes = pc.writes.get();
        assert!(turned(&pc, &held, true, &ENDED).is_empty());
        assert_eq!((flags(&pc), pc.writes.get()), (NEW_PC, writes));
    }

    #[test]
    fn a_crash_does_not_wait_for_the_lock() {
        let turn = Mutex::new(());
        let held = turn.lock().unwrap();
        assert!(free(&turn).is_none());
        drop(held);
        assert!(free(&turn).is_some());
        let _ = std::thread::scope(|s| {
            s.spawn(|| {
                let _held = turn.lock();
                panic!("a thread that ends with it");
            })
            .join()
        });
        assert!(free(&turn).is_some());
    }

    /// Reads only.
    #[test]
    #[cfg(windows)]
    fn windows_answers_for_the_three_with_the_sizes_asked() {
        for feature in &FEATURES {
            let settings = system::Windows.read(feature).expect(feature.name);
            assert_eq!(settings[0], feature.bytes, "{}", feature.name);
            assert_ne!(settings[1], 0, "{}", feature.name);
            assert!(system::Windows.saved(feature).is_some_and(|saved| saved != 0), "{}", feature.name);
        }
    }
}
