//! Adaptive frame generation for the layer's own frame generators (FSR and MVFG, off by default):
//! adaptive frame generation. AMD's guidance for its frame generation swap
//! chain (FSR SDK 2.4.0, "Frame Generation (Swapchain)") is to turn
//! generation off (`frameGenerationEnabled = false`, which also stops the
//! pacing thread's busy wait) when the base frame rate falls below a
//! threshold, to measure the frame time for a couple of seconds before
//! turning it on again, and not to generate past the display's refresh.
//!
//! `LARP_FG_ADAPT=1` turns it on. Generation pauses when, for
//! `LARP_FG_ADAPT_HOLD_MS` in a row (default [`HOLD_MS`]):
//! - the title's base frame rate is under `LARP_FG_ADAPT_MIN_BASE`
//!   (default [`MIN_BASE`] fps): generated frames there show the most
//!   artifacts and the latency is the worst; or
//! - twice the base rate is over the top of the display's range: the
//!   refresh rate Windows reports for the window's monitor, or
//!   `LARP_FG_ADAPT_MAX_HZ` where the variable refresh range ends lower or
//!   the monitor reports nothing (the VRR range is not exposed by DXGI).
//!
//! It resumes after the same hold with the base rate at least
//! [`RESUME_MARGIN`] fps over the minimum and twice the base under
//! [`RESUME_SHARE`] of the top; where no base rate meets both (a 60 Hz
//! display with the defaults), at the pause's own limits instead. The pause is the road the camera speed pause
//! of pausing in place: the frame is presented as it is, the
//! context stays, and generation resumes starting anew (a reset), so a
//! transition makes no context and no texture (no hitch). Each transition is
//! logged (the first 32; then counted in the report line).
//!
//! The base rate is a time-weighted average of the steps between the title's
//! presents ([`TAU`]); a step longer than [`LONGEST_STEP`] (a loading hitch)
//! is no evidence either way.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The switch: `1`/`on` on; anything else off.
pub(crate) const SWITCH: &str = "LARP_FG_ADAPT";
/// The lowest base frame rate generation runs at (fps).
pub(crate) const MIN_BASE_SWITCH: &str = "LARP_FG_ADAPT_MIN_BASE";
/// How long a condition holds before a transition (ms).
pub(crate) const HOLD_SWITCH: &str = "LARP_FG_ADAPT_HOLD_MS";
/// The top of the display's range (Hz), where it is lower than the refresh.
pub(crate) const MAX_HZ_SWITCH: &str = "LARP_FG_ADAPT_MAX_HZ";

/// Default lowest base rate: AMD says never under 30; a little under it so
/// a base hovering at 30 keeps generating.
pub(crate) const MIN_BASE: f64 = 27.0;
/// Default hold (AMD: "a couple of seconds").
pub(crate) const HOLD_MS: u64 = 2500;
/// Frames per second over the minimum the base must reach to resume.
pub(crate) const RESUME_MARGIN: f64 = 3.0;
/// The share of the top twice the base must stay under to resume.
pub(crate) const RESUME_SHARE: f64 = 0.95;
/// The time constant of the base rate's average.
pub(crate) const TAU: Duration = Duration::from_millis(500);
/// A longer step is no evidence (loading, a hitch, a menu).
pub(crate) const LONGEST_STEP: Duration = Duration::from_millis(250);

/// The configuration of a run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Config {
    pub(crate) min_base: f64,
    pub(crate) hold: Duration,
    /// The top of the output range, Hz (0: not known, no upper check).
    pub(crate) top_hz: f64,
}

fn on_switch(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1" | "on" | "true" | "yes"))
}

fn number(value: Option<&str>, range: (f64, f64)) -> Option<f64> {
    let v: f64 = value?.trim().parse().ok()?;
    (v.is_finite() && v > 0.0).then(|| v.clamp(range.0, range.1))
}

/// The configuration the switches give, with `refresh_hz` the monitor's
/// refresh (0: unknown); none: off.
pub(crate) fn parse(
    on: Option<&str>,
    min_base: Option<&str>,
    hold_ms: Option<&str>,
    max_hz: Option<&str>,
    refresh_hz: f64,
) -> Option<Config> {
    if !on_switch(on) {
        return None;
    }
    let min_base = number(min_base, (10.0, 120.0)).unwrap_or(MIN_BASE);
    let hold = Duration::from_millis(number(hold_ms, (500.0, 10_000.0)).map_or(HOLD_MS, |v| v as u64));
    let asked = number(max_hz, (30.0, 1000.0));
    let top_hz = match (asked, refresh_hz > 0.0) {
        (Some(a), true) => a.min(refresh_hz),
        (Some(a), false) => a,
        (None, true) => refresh_hz,
        (None, false) => 0.0,
    };
    Some(Config { min_base, hold, top_hz })
}

/// Whether the switch is on for this run (read once).
pub(crate) fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = on_switch(std::env::var(SWITCH).ok().as_deref());
        if on {
            tracing::info!(
                "frame generation is adaptive ({SWITCH}=1, FSR and MVFG): it pauses under the base rate of \
                 {MIN_BASE_SWITCH} or where twice the base passes the display's top ({MAX_HZ_SWITCH} or the refresh), \
                 held {HOLD_SWITCH} ms"
            );
        }
        on
    })
}

/// The configuration for this frame, with the window's monitor refresh
/// looked up again every 10 s (`hwnd`: the swap chain's window, 0 none).
pub(crate) fn config(hwnd: isize) -> Option<Config> {
    if !asked() {
        return None;
    }
    // Looked up again every 10 s only: the switches and the monitor.
    static CACHED: Mutex<Option<(Instant, isize, Option<Config>)>> = Mutex::new(None);
    let mut cached = CACHED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, h, cfg)) = *cached
        && h == hwnd
        && at.elapsed() < Duration::from_secs(10)
    {
        return cfg;
    }
    let refresh = monitor_refresh(hwnd);
    let cfg = parse(
        Some("1"),
        std::env::var(MIN_BASE_SWITCH).ok().as_deref(),
        std::env::var(HOLD_SWITCH).ok().as_deref(),
        std::env::var(MAX_HZ_SWITCH).ok().as_deref(),
        refresh,
    );
    static SAID: Mutex<Option<(u64, u64)>> = Mutex::new(None);
    if let Some(c) = cfg {
        let key = (c.min_base.to_bits(), c.top_hz.to_bits());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said != Some(key) {
            *said = Some(key);
            tracing::info!(
                min_base = c.min_base,
                hold_ms = c.hold.as_millis() as u64,
                top_hz = c.top_hz,
                monitor_refresh_hz = refresh,
                "frame generation, adaptive: limits (top 0 = not known, no upper check)"
            );
        }
    }
    *cached = Some((Instant::now(), hwnd, cfg));
    cfg
}

#[cfg(windows)]
pub(crate) fn monitor_refresh(hwnd: isize) -> f64 {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST,
        MONITORINFOEXW, MonitorFromWindow,
    };
    if hwnd == 0 {
        return 0.0;
    }
    // SAFETY: plain queries on a window handle and structures of ours.
    unsafe {
        let monitor = MonitorFromWindow(HWND(hwnd as *mut _), MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(monitor, (&raw mut info).cast()).as_bool() {
            return 0.0;
        }
        let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        let name = windows::core::PCWSTR(info.szDevice.as_ptr());
        if !EnumDisplaySettingsW(name, ENUM_CURRENT_SETTINGS, &mut mode).as_bool() {
            return 0.0;
        }
        // 0 and 1 mean "the hardware's default".
        if mode.dmDisplayFrequency > 1 { f64::from(mode.dmDisplayFrequency) } else { 0.0 }
    }
}

#[cfg(not(windows))]
pub(crate) fn monitor_refresh(_hwnd: isize) -> f64 {
    0.0
}

/// Why generation paused or resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    /// The base rate is under the minimum.
    LowBase,
    /// Twice the base is over the top of the display's range.
    OverTop,
    /// Both are fine again.
    Recovered,
}

/// What one frame did to the adaptive pause.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Step {
    pub(crate) paused: bool,
    /// The pause started or ended here, and why.
    pub(crate) changed: Option<(bool, Reason)>,
    /// The averaged base rate (fps), once known.
    pub(crate) fps: Option<f64>,
}

/// The state, kept by the presenting side.
#[derive(Debug, Default)]
pub(crate) struct Gate {
    /// The averaged step, seconds (0: none yet).
    avg: f64,
    paused: bool,
    /// How long the condition toward a transition has held.
    held: Duration,
    /// The reason the pending pause would have.
    pending: Option<Reason>,
}

impl Gate {
    pub(crate) const fn new() -> Self {
        Gate { avg: 0.0, paused: false, held: Duration::ZERO, pending: None }
    }

    /// Whether frames are presented as they are now.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn paused(&self) -> bool {
        self.paused
    }

    /// One title present `step` after the last, with `cfg` and `multiplier`
    /// (total output frames per title frame, e.g. 2.0 for 2x, 6.0 for 6x).
    pub(crate) fn observe(&mut self, step: Duration, cfg: &Config, multiplier: f64) -> Step {
        if step.is_zero() || step > LONGEST_STEP {
            return Step { paused: self.paused, changed: None, fps: self.fps() };
        }
        let s = step.as_secs_f64();
        self.avg = if self.avg == 0.0 {
            s
        } else {
            // Time-weighted: a long step moves the average more than a short one.
            let a = 1.0 - (-s / TAU.as_secs_f64()).exp();
            self.avg + (s - self.avg) * a
        };
        let fps = 1.0 / self.avg;
        let mult = multiplier.max(1.0);
        let over_top = |share: f64| cfg.top_hz > 0.0 && mult * fps > cfg.top_hz * share;
        let toward = if self.paused {
            let (lowest, share) = resume_limits(cfg, mult);
            (fps >= lowest && !over_top(share)).then_some(Reason::Recovered)
        } else if fps < cfg.min_base {
            Some(Reason::LowBase)
        } else if over_top(1.0) {
            Some(Reason::OverTop)
        } else {
            None
        };
        let mut changed = None;
        match toward {
            Some(reason) => {
                self.held += step;
                self.pending = Some(reason);
                if self.held >= cfg.hold {
                    self.paused = !self.paused;
                    self.held = Duration::ZERO;
                    self.pending = None;
                    changed = Some((self.paused, reason));
                }
            }
            None => {
                self.held = Duration::ZERO;
                self.pending = None;
            }
        }
        Step { paused: self.paused, changed, fps: Some(fps) }
    }

    fn fps(&self) -> Option<f64> {
        (self.avg > 0.0).then(|| 1.0 / self.avg)
    }
}

/// The lowest base rate and the share of the top a paused gate resumes at:
/// [`RESUME_MARGIN`] over the minimum and [`RESUME_SHARE`] of the top, unless
/// that leaves no base rate at all (the minimum plus the margin over
/// [`RESUME_SHARE`] of half the top: 27 + 3 = 30 fps against 28.5 on a 60 Hz
/// display with the defaults). Then the pause's own limits are used (the
/// minimum and the whole top), so a pause never lasts the rest of the run;
/// the hold still keeps it from flapping.
fn resume_limits(cfg: &Config, multiplier: f64) -> (f64, f64) {
    let lowest = cfg.min_base + RESUME_MARGIN;
    if cfg.top_hz > 0.0 && multiplier * lowest > cfg.top_hz * RESUME_SHARE {
        (cfg.min_base, 1.0)
    } else {
        (lowest, RESUME_SHARE)
    }
}

/// Frames presented as they are by the adaptive pause, since the last report.
pub(crate) static PAUSED_FRAMES: AtomicU64 = AtomicU64::new(0);
/// Transitions since the start.
pub(crate) static TRANSITIONS: AtomicU64 = AtomicU64::new(0);

/// A transition: said for the first 32, then counted.
pub(crate) fn say(paused: bool, reason: Reason, fps: f64, cfg: &Config) {
    TRANSITIONS.fetch_add(1, Relaxed);
    static SAID: AtomicU32 = AtomicU32::new(0);
    let n = SAID.fetch_add(1, Relaxed);
    if n >= 32 {
        return;
    }
    let why = match reason {
        Reason::LowBase => "the base rate is under the minimum",
        Reason::OverTop => "the output rate passes the display's top",
        Reason::Recovered => "the base rate is back in range",
    };
    if paused {
        tracing::info!(
            base_fps = format_args!("{fps:.1}"),
            min_base = cfg.min_base,
            top_hz = cfg.top_hz,
            "frame generation paused ({SWITCH}): {why} (change {} of the first 32 said)",
            n + 1
        );
    } else {
        tracing::info!(
            base_fps = format_args!("{fps:.1}"),
            min_base = cfg.min_base,
            top_hz = cfg.top_hz,
            "frame generation resumes ({SWITCH}): {why} (change {} of the first 32 said)",
            n + 1
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, Gate, HOLD_MS, LONGEST_STEP, MIN_BASE, Reason, parse};
    use std::time::Duration;

    const CFG: Config = Config { min_base: 27.0, hold: Duration::from_millis(2500), top_hz: 144.0 };

    fn run(gate: &mut Gate, fps: f64, seconds: f64) -> Vec<(bool, Reason)> {
        let step = Duration::from_secs_f64(1.0 / fps);
        let frames = (seconds * fps) as usize;
        (0..frames).filter_map(|_| gate.observe(step, &CFG, 2.0).changed).collect()
    }

    #[test]
    fn should_be_off_unless_asked_and_take_defaults() {
        assert_eq!(parse(None, None, None, None, 60.0), None);
        assert_eq!(parse(Some("0"), None, None, None, 60.0), None);
        let c = parse(Some("1"), None, None, None, 60.0).unwrap();
        assert_eq!(c.min_base, MIN_BASE);
        assert_eq!(c.hold, Duration::from_millis(HOLD_MS));
        assert_eq!(c.top_hz, 60.0);
        // The lower of the asked top and the refresh; clamps.
        let c = parse(Some("on"), Some("5"), Some("99999"), Some("100"), 165.0).unwrap();
        assert_eq!((c.min_base, c.hold, c.top_hz), (10.0, Duration::from_millis(10_000), 100.0));
        assert_eq!(parse(Some("1"), Some("x"), None, None, 0.0).unwrap().top_hz, 0.0);
    }

    #[test]
    fn should_pause_only_after_the_hold_under_the_minimum() {
        let mut gate = Gate::new();
        assert!(run(&mut gate, 40.0, 5.0).is_empty());
        // A short dip: no pause.
        assert!(run(&mut gate, 20.0, 1.5).is_empty());
        assert!(run(&mut gate, 40.0, 2.0).is_empty());
        let changes = run(&mut gate, 20.0, 4.0);
        assert_eq!(changes, [(true, Reason::LowBase)]);
        assert!(gate.paused());
    }

    #[test]
    fn should_resume_only_over_the_margin_after_the_hold() {
        let mut gate = Gate::new();
        run(&mut gate, 20.0, 5.0);
        assert!(gate.paused());
        // Just over the minimum, under the margin: stays paused.
        assert!(run(&mut gate, 28.5, 10.0).is_empty());
        let changes = run(&mut gate, 35.0, 4.0);
        assert_eq!(changes, [(false, Reason::Recovered)]);
    }

    #[test]
    fn should_pause_when_twice_the_base_passes_the_top() {
        let mut gate = Gate::new();
        assert_eq!(run(&mut gate, 80.0, 4.0), [(true, Reason::OverTop)]);
        // 2 x 70 = 140 is under 144 but over 95 % of it: still paused.
        assert!(run(&mut gate, 70.0, 6.0).is_empty());
        assert_eq!(run(&mut gate, 60.0, 4.0), [(false, Reason::Recovered)]);
    }

    #[test]
    fn should_resume_on_a_60_hz_display_with_the_defaults() {
        // 27 + 3 = 30 fps against 95 % of 60 / 2 = 28.5: no rate met both;
        // the pause's own limits apply (27 to 30 fps).
        let cfg = Config { top_hz: 60.0, ..CFG };
        let mut gate = Gate::new();
        let mut changes = Vec::new();
        let mut feed = |gate: &mut Gate, fps: f64, seconds: f64| {
            let step = Duration::from_secs_f64(1.0 / fps);
            for _ in 0..(seconds * fps) as usize {
                if let Some(c) = gate.observe(step, &cfg, 2.0).changed {
                    changes.push(c);
                }
            }
        };
        feed(&mut gate, 40.0, 4.0);
        assert!(gate.paused());
        feed(&mut gate, 29.0, 4.0);
        assert!(!gate.paused());
        assert_eq!(changes, [(true, Reason::OverTop), (false, Reason::Recovered)]);
        // 120 Hz with a minimum of 60: also never stuck once in range.
        let cfg = Config { min_base: 60.0, top_hz: 120.0, ..CFG };
        assert_eq!(super::resume_limits(&cfg, 2.0), (60.0, 1.0));
        // 144 Hz with the defaults: the margins hold.
        assert_eq!(super::resume_limits(&CFG, 2.0), (30.0, super::RESUME_SHARE));
    }

    #[test]
    fn should_scale_over_top_by_multiplier() {
        let mut gate = Gate::new();
        let step = Duration::from_secs_f64(1.0 / 40.0);
        // 40 fps * 4x = 160 > 144 Hz: pauses.
        let changes: Vec<_> = (0..160).filter_map(|_| gate.observe(step, &CFG, 4.0).changed).collect();
        assert_eq!(changes, [(true, Reason::OverTop)]);
        assert!(gate.paused());
        // At 6x, 30 fps * 6 = 180 > 144 Hz: stays paused.
        let stayed: Vec<_> = (0..120).filter_map(|_| gate.observe(Duration::from_secs_f64(1.0 / 30.0), &CFG, 6.0).changed).collect();
        assert!(stayed.is_empty());
        // 144 Hz at 4x with min_base=27: resume limit falls back to (27.0, 1.0) because 4*30=120 < 136.8 actually keeps margin.
        assert_eq!(super::resume_limits(&CFG, 4.0), (30.0, super::RESUME_SHARE));
        assert_eq!(super::resume_limits(&CFG, 6.0), (27.0, 1.0));
    }

    #[test]
    fn should_take_a_hitch_as_no_evidence() {
        let mut gate = Gate::new();
        run(&mut gate, 40.0, 3.0);
        for _ in 0..30 {
            let step = gate.observe(LONGEST_STEP * 2, &CFG, 2.0);
            assert!(!step.paused && step.changed.is_none());
        }
    }

    #[test]
    fn should_not_flap_around_the_threshold() {
        let mut gate = Gate::new();
        let mut changes = 0;
        for i in 0..600 {
            let fps = if i % 20 < 10 { 25.0 } else { 31.0 };
            if gate.observe(Duration::from_secs_f64(1.0 / fps), &CFG, 2.0).changed.is_some() {
                changes += 1;
            }
        }
        assert!(changes <= 1, "{changes}");
    }
}
