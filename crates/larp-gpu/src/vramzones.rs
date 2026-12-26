//! The card's memory by zones: how near the process is to the budget Windows
//! gives it, with a step for each, so that memory is given back little by
//! little before the system starts moving it to the PC's. An option
//! (`vram_zones`, `LARP_VRAM_ZONES`), off unless the player picks it.
//!
//! | zone | from (of the budget) | what is done |
//! |------|----------------------|--------------|
//! | normal | | nothing; what was reduced comes back a step at a time |
//! | watch | 75% | nothing yet |
//! | reduce | 85% | the textures kept in case they are asked for again take half the room |
//! | recycle | 90% | those textures down to 256 MB; empty heaps, and memory with no user, given back sooner |
//! | critical | 95% | none are kept |
//!
//! Beside the engine's own memory manager ([`crate::cardmem`]) every step only
//! lowers a ceiling that manager keeps under already, or shortens a wait it
//! has: near its target (from about 87%, 85% on a small card) it trims the
//! same caches by itself, and past 80% it makes no more copies on the card.
//! So the zones begin earlier or later than it, and never ask for more
//! memory or undo what it did. None of it changes what is drawn: what goes is
//! a cache, or memory the card has finished with. Thinning streamed textures
//! is another mechanism (`crate::cardmem::Pressure`), which stays as it is.
//!
//! A zone is entered after the use stays over its line for a moment, and left
//! downwards one at a time after staying well under it: a use that sits on a
//! line does not swing between two. Use and budget are DXGI's for this
//! process and the card's own segment, as the engine last looked at them.
//! With no budget reported the zone is [`Zone::Blind`]: the cache takes half
//! the room.
//!
//! Ported from VIctory Suspect 2.0.0 (GPL-3.0-or-later).
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Zone {
    Normal = 0,
    Watch = 1,
    Reduce = 2,
    Recycle = 3,
    Critical = 4,
    /// The system reports no budget.
    Blind = 5,
}

impl Zone {
    fn of(n: u8) -> Zone {
        match n {
            1 => Zone::Watch,
            2 => Zone::Reduce,
            3 => Zone::Recycle,
            4 => Zone::Critical,
            5 => Zone::Blind,
            _ => Zone::Normal,
        }
    }

    fn below(self) -> Zone {
        Zone::of((self as u8).saturating_sub(1))
    }

    pub fn name(self) -> &'static str {
        match self {
            Zone::Normal => "normal",
            Zone::Watch => "watching",
            Zone::Reduce => "reducing the cache",
            Zone::Recycle => "giving memory back",
            Zone::Critical => "stability first",
            Zone::Blind => "no budget reported",
        }
    }
}
/// Where the zones begin, in percent of the budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lines {
    pub watch: u8,
    pub reduce: u8,
    pub recycle: u8,
    pub critical: u8,
}

pub const STANDARD: Lines = Lines { watch: 75, reduce: 85, recycle: 90, critical: 95 };
/// For a card other programs use too, or one that stutters near its budget.
pub const EARLY: Lines = Lines { watch: 70, reduce: 78, recycle: 84, critical: 90 };
/// For a card used by the game alone.
pub const LATE: Lines = Lines { watch: 80, reduce: 88, recycle: 93, critical: 97 };

/// Frames over a line before its zone is entered (half a second at 60).
const ENTER: u32 = 30;
/// Frames under it before the zone is left (five seconds at 60).
const LEAVE: u32 = 300;
/// How far under its line a zone is left, in points of the budget.
const ROOM: u8 = 3;

impl Lines {
    /// `1`/`on`/`standard`, `early`, `late`, or four rising numbers between 50
    /// and 99 (`75,85,90,95`). Anything else: none.
    pub fn parse(text: &str) -> Option<Lines> {
        let text = text.trim().to_ascii_lowercase();
        match text.as_str() {
            "1" | "on" | "standard" => return Some(STANDARD),
            "early" => return Some(EARLY),
            "late" => return Some(LATE),
            _ => {}
        }
        let mut n = text.split(',').map(|n| n.trim().parse::<u8>().ok());
        let lines = Lines { watch: n.next()??, reduce: n.next()??, recycle: n.next()??, critical: n.next()?? };
        let rising = 50 <= lines.watch
            && lines.watch + ROOM < lines.reduce
            && lines.reduce + ROOM < lines.recycle
            && lines.recycle + ROOM < lines.critical
            && lines.critical <= 99;
        (n.next().is_none() && rising).then_some(lines)
    }

    /// The line a zone begins at.
    fn line(self, zone: Zone) -> u8 {
        match zone {
            Zone::Watch => self.watch,
            Zone::Reduce => self.reduce,
            Zone::Recycle => self.recycle,
            Zone::Critical => self.critical,
            Zone::Normal | Zone::Blind => 0,
        }
    }

    fn zone(self, pct: u8) -> Zone {
        [Zone::Critical, Zone::Recycle, Zone::Reduce, Zone::Watch]
            .into_iter()
            .find(|&z| pct >= self.line(z))
            .unwrap_or(Zone::Normal)
    }
}

/// The state, stepped once a frame.
#[derive(Debug, Clone, Copy)]
struct Zones {
    zone: Zone,
    over: u32,
    under: u32,
}

impl Zones {
    const NEW: Zones = Zones { zone: Zone::Normal, over: 0, under: 0 };

    /// One frame's use and budget, bytes; the zone before, if it changed.
    fn step(&mut self, lines: Lines, used: u64, budget: u64) -> Option<Zone> {
        let before = self.zone;
        if budget == 0 {
            (self.zone, self.over, self.under) = (Zone::Blind, 0, 0);
            return (before != Zone::Blind).then_some(before);
        }
        if before == Zone::Blind {
            // The budget is back: by the figures at once.
            *self = Zones { zone: lines.zone(percent(used, budget)), ..Zones::NEW };
            return Some(before);
        }
        let pct = percent(used, budget);
        let there = lines.zone(pct);
        if there > self.zone {
            self.under = 0;
            self.over += 1;
            // Past the last line there is no time to wait.
            if self.over >= ENTER || there == Zone::Critical {
                (self.zone, self.over) = (there, 0);
            }
        } else if self.zone > Zone::Normal && pct + ROOM < lines.line(self.zone) {
            self.over = 0;
            self.under += 1;
            if self.under >= LEAVE {
                (self.zone, self.under) = (self.zone.below(), 0);
            }
        } else {
            (self.over, self.under) = (0, 0);
        }
        (self.zone != before).then_some(before)
    }
}

/// `used` of `budget` in percent, 255 at most.
pub fn percent(used: u64, budget: u64) -> u8 {
    (u128::from(used) * 100 / u128::from(budget.max(1))).min(255) as u8
}

static ZONE: AtomicU8 = AtomicU8::new(0);
static STATE: Mutex<Zones> = Mutex::new(Zones::NEW);
/// The most the kept textures take while memory is given back.
const RECYCLE_KEEPS: u64 = 256 << 20;
/// What the menu asks for: 0 as the launch said, 1 off, 2 to 4 the named lines.
static ASKED: AtomicU8 = AtomicU8::new(0);

/// The zone now.
pub fn now() -> Zone {
    Zone::of(ZONE.load(Ordering::Relaxed))
}

/// The F10 row: `off`, `standard`, `early` or `late`, from now on.
pub fn ask(choice: &str) {
    let n = match choice {
        "off" => 1,
        "standard" => 2,
        "early" => 3,
        "late" => 4,
        _ => 0,
    };
    ASKED.store(n, Ordering::Relaxed);
}

/// Whether the steps are taken, and the lines they go by.
pub fn active() -> Option<Lines> {
    static LAUNCH: OnceLock<Option<Lines>> = OnceLock::new();
    match ASKED.load(Ordering::Relaxed) {
        1 => None,
        2 => Some(STANDARD),
        3 => Some(EARLY),
        4 => Some(LATE),
        _ => *LAUNCH.get_or_init(|| Lines::parse(&std::env::var("LARP_VRAM_ZONES").ok()?)),
    }
}

/// Steps the zones once for the title's frame `frame` by the engine's last look at the card
/// (`crate::cardmem::pressure_tick`); nothing while they are off, nor while another thread holds that
/// look (`figures`' outer `None`): only a look that found no budget is [`Zone::Blind`].
pub(crate) fn tick(frame: u64, figures: impl FnOnce() -> Option<Option<(u64, u64)>>) {
    static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
    let Some(lines) = active() else {
        if ZONE.swap(0, Ordering::Relaxed) != 0 {
            *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Zones::NEW;
        }
        return;
    };
    if LAST.swap(frame, Ordering::Relaxed) == frame {
        return;
    }
    let Ok(mut s) = STATE.try_lock() else { return };
    let Some(look) = figures() else { return };
    let (used, budget) = look.unwrap_or((0, 0));
    let Some(before) = s.step(lines, used, budget) else { return };
    let zone = s.zone;
    drop(s);
    ZONE.store(zone as u8, Ordering::Relaxed);
    tracing::info!(
        used_mb = used >> 20,
        budget_mb = budget >> 20,
        pct = percent(used, budget),
        "card memory zone: {} -> {} (LARP_VRAM_ZONES)",
        before.name(),
        zone.name()
    );
}
/// The room the kept textures may take in the zone now, of the `limit` they
/// would: as it is while the steps are off.
pub(crate) fn kept_limit(limit: u64) -> u64 {
    if active().is_some() { kept_in(now(), limit) } else { limit }
}

fn kept_in(zone: Zone, limit: u64) -> u64 {
    match zone {
        Zone::Normal | Zone::Watch => limit,
        Zone::Reduce | Zone::Blind => limit / 2,
        Zone::Recycle => limit.min(RECYCLE_KEEPS),
        Zone::Critical => 0,
    }
}

/// Whether memory with no user goes back sooner than usual.
#[allow(dead_code)]
pub(crate) fn recycling() -> bool {
    matches!(now(), Zone::Recycle | Zone::Critical) && active().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn at(z: &mut Zones, pct: u64, frames: u32) -> Vec<Zone> {
        (0..frames).filter_map(|_| z.step(STANDARD, pct * GB / 10, 10 * GB).map(|_| z.zone)).collect()
    }

    #[test]
    fn should_read_names_and_rising_numbers_only() {
        assert_eq!(Lines::parse("on"), Some(STANDARD));
        assert_eq!(Lines::parse(" Early "), Some(EARLY));
        assert_eq!(Lines::parse("75, 85,90,95"), Some(STANDARD));
        for bad in ["", "0", "off", "75,85,90", "75,85,90,95,97", "95,90,85,75", "40,50,60,70", "75,85,90,120", "75,76,77,78", "a,b,c,d"] {
            assert_eq!(Lines::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn should_put_each_share_of_the_budget_in_its_zone() {
        use Zone::*;
        for (pct, zone) in [(0, Normal), (74, Normal), (75, Watch), (84, Watch), (85, Reduce), (90, Recycle), (94, Recycle), (95, Critical), (130, Critical)] {
            assert_eq!(STANDARD.zone(pct), zone, "{pct}%");
        }
    }

    #[test]
    fn should_need_the_use_to_last_before_a_zone_is_entered() {
        let mut z = Zones::NEW;
        assert!(at(&mut z, 87, ENTER - 1).is_empty(), "a spike is not a zone");
        at(&mut z, 60, 1);
        assert!(at(&mut z, 87, ENTER - 1).is_empty(), "the count starts anew");
        assert_eq!(at(&mut z, 87, 1), [Zone::Reduce]);
        // Past 95% at once.
        assert_eq!(at(&mut z, 97, 1), [Zone::Critical]);
    }

    #[test]
    fn should_recover_one_zone_at_a_time() {
        let mut z = Zones::NEW;
        at(&mut z, 97, 1);
        assert_eq!(at(&mut z, 50, 4 * LEAVE), [Zone::Recycle, Zone::Reduce, Zone::Watch, Zone::Normal]);
    }

    #[test]
    fn should_not_swing_on_a_line() {
        let mut z = Zones::NEW;
        at(&mut z, 91, ENTER);
        assert_eq!(z.zone, Zone::Recycle);
        let mut changes = 0;
        for i in 0..5000 {
            changes += at(&mut z, if i % 2 == 0 { 89 } else { 91 }, 1).len();
        }
        assert_eq!((changes, z.zone), (0, Zone::Recycle));
    }

    /// Simulated: the budget shrinks under a steady use (another program
    /// takes the card), vanishes, and comes back.
    #[test]
    fn should_follow_a_budget_that_moves_or_is_missing() {
        let mut z = Zones::NEW;
        for _ in 0..ENTER {
            z.step(STANDARD, 5 * GB, 7 * GB);
        }
        assert_eq!(z.zone, Zone::Normal, "71%");
        assert_eq!(z.step(STANDARD, 5 * GB, 5 * GB), Some(Zone::Normal));
        assert_eq!(z.zone, Zone::Critical);
        assert_eq!(z.step(STANDARD, 5 * GB, 0), Some(Zone::Critical));
        assert_eq!(z.zone, Zone::Blind);
        assert_eq!(z.step(STANDARD, 5 * GB, 0), None);
        assert_eq!(z.step(STANDARD, 5 * GB, 8 * GB), Some(Zone::Blind));
        assert_eq!(z.zone, Zone::Normal);
    }

    #[test]
    fn should_only_ever_shrink_the_cache() {
        let limit = 512 << 20;
        assert_eq!(kept_in(Zone::Normal, limit), limit);
        assert_eq!(kept_in(Zone::Watch, limit), limit);
        assert_eq!(kept_in(Zone::Reduce, limit), limit / 2);
        assert_eq!(kept_in(Zone::Blind, limit), limit / 2);
        assert_eq!(kept_in(Zone::Recycle, limit), 256 << 20);
        assert_eq!(kept_in(Zone::Recycle, 128 << 20), 128 << 20);
        assert_eq!(kept_in(Zone::Critical, limit), 0);
    }

    #[test]
    fn should_name_every_zone() {
        for n in 0..=5 {
            let z = Zone::of(n);
            assert_eq!(z as u8, n);
            assert!(!z.name().is_empty());
        }
    }
}
