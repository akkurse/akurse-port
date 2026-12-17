//! A queue of its own for what goes to the screen (`LARP_PRESENT_QUEUE=1`,
//! off by default), so that FSR frame generation ([`crate::dlssfg`]) can show
//! a finished picture while the card still works on the title's next frame.
//!
//! Without it the swap chain is on the graphics queue. The title's own
//! picture, shown half a frame after the generated one, then waits behind
//! whatever of the next frame was sent in between: the presents are called
//! evenly, but with a busy card the pictures reach the screen in pairs
//! (issue #3502).
//!
//! With it every write of the swap chain's buffers, and every present, is on
//! this queue, also for frames shown without frame generation ([`Staging`]):
//! a buffer is never written by one queue and presented by another. It is not
//! made where Streamline or Intel's swap chain presents.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_PRIORITY_HIGH,
    D3D12_COMMAND_QUEUE_PRIORITY_NORMAL, D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_PRESENT, ID3D12CommandAllocator, ID3D12CommandQueue, ID3D12Device, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use crate::host::transition;

/// Default and clamped bounds for `LARP_PRESENT_SETS` (picture sets pooled for
/// the present queue: at 1080p RGBA8 with downscaled overlays, each set is
/// 24 MB, so 4 adds +72 MB over a single set, 3 adds +48 MB, 5 adds +96 MB).
const PICTURE_SETS_DEFAULT: usize = 4;
const PICTURE_SETS_MIN: usize = 3;
const PICTURE_SETS_MAX: usize = 5;

/// Staged non-FG frames in the air at most (2 keeps 16 MB peak at 1080p RGBA8
/// vs 32 MB for 4; cleared once FG takes over or before resize).
const STAGED: usize = 2;

/// The queue was made in this run.
static ON: AtomicBool = AtomicBool::new(false);

pub(crate) fn on() -> bool {
    ON.load(Relaxed)
}

fn opted(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true")
}

fn parse_picture_sets(raw: Option<&str>) -> usize {
    raw.and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(PICTURE_SETS_MIN, PICTURE_SETS_MAX))
        .unwrap_or(PICTURE_SETS_DEFAULT)
}

/// Maximum number of picture sets retained when the present queue is active
/// (`LARP_PRESENT_SETS=3..=5`, default `4`).
pub(crate) fn picture_sets() -> usize {
    static SETS: OnceLock<usize> = OnceLock::new();
    *SETS.get_or_init(|| parse_picture_sets(std::env::var("LARP_PRESENT_SETS").ok().as_deref()))
}

/// The queue, where it is asked for and the layer itself presents. Called
/// once, when a gameplay device is made (after Streamline's start).
pub(crate) fn make(device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    if !std::env::var("LARP_PRESENT_QUEUE").is_ok_and(|v| opted(&v)) {
        return None;
    }
    if crate::xefg::on() || crate::streamline::active() {
        tracing::info!("present queue: not made, XeSS frame generation or Streamline presents");
        return None;
    }
    let create = |priority: i32| {
        // SAFETY: plain object creation.
        unsafe {
            device.CreateCommandQueue::<ID3D12CommandQueue>(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                Priority: priority,
                ..Default::default()
            })
        }
    };
    let (made, priority) = match create(D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0) {
        Ok(queue) => (Ok(queue), "HIGH"),
        Err(error) => {
            tracing::warn!(
                %error,
                "present queue: HIGH priority refused, falling back to NORMAL (preemption may be less prompt on a busy GPU)"
            );
            (create(D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0), "NORMAL")
        }
    };
    match made {
        Ok(queue) => {
            ON.store(true, Relaxed);
            tracing::info!(
                priority,
                picture_sets = picture_sets(),
                staged = STAGED,
                "present queue: on (LARP_PRESENT_QUEUE), the swap chain has a queue of its own"
            );
            Some(queue)
        }
        Err(error) => {
            tracing::warn!(%error, "present queue: not made, the graphics queue presents");
            None
        }
    }
}

struct Recorded {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
}

/// Lists of ours on the present queue and the fence behind them.
pub(crate) struct Runner {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    sent: u64,
    lists: Vec<Recorded>,
    /// What the lists name, each until the fence passes its value.
    holds: Vec<(u64, Box<dyn std::any::Any + Send>)>,
}

impl Runner {
    pub(crate) fn new(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> windows::core::Result<Runner> {
        // SAFETY: plain object creation.
        let fence = unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }?;
        Ok(Runner { queue: queue.clone(), fence, sent: 0, lists: Vec::new(), holds: Vec::new() })
    }

    /// Lets go of what finished lists named; true if every list has run.
    pub(crate) fn reap(&mut self) -> bool {
        // SAFETY: our fence (returns `u64::MAX` on device removal, terminating waits).
        let finished = unsafe { self.fence.GetCompletedValue() };
        self.holds.retain(|(value, _)| *value > finished);
        finished >= self.sent
    }

    /// Keeps `thing` until the list run last has finished.
    pub(crate) fn hold(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.holds.push((self.sent, thing));
    }

    /// Puts what runs here next behind `value` of another queue's `fence`.
    /// On an error nothing here may read what that queue writes.
    pub(crate) fn behind(&self, fence: &ID3D12Fence, value: u64) -> bool {
        // SAFETY: our queue and a live fence.
        match unsafe { self.queue.Wait(fence, value) } {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "present queue: could not wait for the graphics queue");
                false
            }
        }
    }

    /// Records with `record` into a list whose last run has finished, and
    /// runs it. False if it did not run.
    pub(crate) fn run(&mut self, device: &ID3D12Device, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        self.reap();
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(index) => index,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<Recorded> {
                        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(Recorded { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => self.lists.push(list),
                    Err(error) => {
                        tracing::warn!(%error, "present queue: no list");
                        return false;
                    }
                }
                self.lists.len() - 1
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: the list's last run has finished; it is closed before it
        // runs, on our queue, with our fence behind it.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()?;
                crate::residency::execute(&self.queue, &[Some(own.list.cast()?)]);
                Ok(())
            })()
        };
        if let Err(error) = ran {
            tracing::warn!(%error, "present queue: a list did not record");
            return false;
        }
        // SAFETY: our queue and fence. What the list names cannot be let go
        // of without the signal.
        if let Err(error) = unsafe { self.queue.Signal(&self.fence, self.sent + 1) } {
            crate::host::fail(format_args!("present queue: a submitted list could not be tracked ({error})"));
        }
        self.sent += 1;
        own.sent = self.sent;
        true
    }

    fn wait_until(&mut self, until: Instant) -> bool {
        while !self.reap() && Instant::now() < until {
            std::thread::sleep(Duration::from_micros(200));
        }
        self.reap()
    }

    /// Waits until every list has run (bounded: a removed device never
    /// signals).
    pub(crate) fn wait(&mut self) {
        self.wait_until(Instant::now() + Duration::from_secs(2));
    }
}

struct StagedSlot {
    texture: ID3D12Resource,
    /// `Staging::ready` value behind the graphics queue's last write.
    ready: u64,
    /// `Runner::fence` value behind the present queue's last copy.
    shown: u64,
}

/// Where a frame shown without frame generation is put together on the
/// graphics queue, to be copied into the swap chain's buffer on the present
/// queue.
pub(crate) struct Staging {
    runner: Runner,
    /// Signalled on the graphics queue behind a staged frame.
    ready: ID3D12Fence,
    readied: u64,
    textures: Vec<StagedSlot>,
    made_for: (u32, u32, i32),
    /// Set if `graphics.Signal` failed so an untracked in-flight staging
    /// texture is never reused or freed prematurely.
    poisoned: bool,
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.textures.is_empty() {
            crate::host::invalidate_target_views();
        }
    }
}

impl Staging {
    pub(crate) fn new(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> windows::core::Result<Staging> {
        // SAFETY: plain object creation.
        let ready = unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }?;
        Ok(Staging {
            runner: Runner::new(device, queue)?,
            ready,
            readied: 0,
            textures: Vec::new(),
            made_for: (0, 0, 0),
            poisoned: false,
        })
    }

    /// A texture no queue still uses, in the state of a swap chain's buffer
    /// between presents, and its place for [`Staging::show`].
    pub(crate) fn texture(&mut self, width: u32, height: u32, format: DXGI_FORMAT) -> Option<(usize, ID3D12Resource)> {
        if self.poisoned {
            return None;
        }
        if self.made_for != (width, height, format.0) {
            if !self.wait() {
                return None;
            }
            if !self.textures.is_empty() {
                crate::host::invalidate_target_views();
                self.textures.clear();
            }
            self.made_for = (width, height, format.0);
        }
        let idle = |s: &Staging| {
            // SAFETY: our fences.
            let ready_done = unsafe { s.ready.GetCompletedValue() };
            let shown_done = unsafe { s.runner.fence.GetCompletedValue() };
            s.textures.iter().position(|slot| slot.ready <= ready_done && slot.shown <= shown_done)
        };
        let mut found = idle(self);
        if found.is_none() && self.textures.len() == STAGED {
            self.wait();
            found = idle(self);
            found?;
        }
        let index = match found {
            Some(index) => index,
            None => {
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(width),
                    Height: height,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                    ..Default::default()
                };
                self.textures.push(StagedSlot {
                    texture: crate::dlssfg::texture(&desc, D3D12_RESOURCE_STATE_PRESENT)?,
                    ready: 0,
                    shown: 0,
                });
                self.textures.len() - 1
            }
        };
        Some((index, self.textures[index].texture.clone()))
    }

    /// Copies the staged frame at `index`, whose list was just sent to the
    /// `graphics` queue, into the swap chain's buffer `back`. The caller
    /// presents next.
    pub(crate) fn show(
        &mut self,
        device: &ID3D12Device,
        graphics: &ID3D12CommandQueue,
        index: usize,
        back: &ID3D12Resource,
    ) -> bool {
        // SAFETY: the host's queue and our fence.
        if let Err(error) = unsafe { graphics.Signal(&self.ready, self.readied + 1) } {
            self.poisoned = true;
            tracing::warn!(%error, "present queue: the graphics queue could not signal a staged frame");
            return false;
        }
        self.readied += 1;
        self.textures[index].ready = self.readied;
        if !self.runner.behind(&self.ready, self.readied) {
            return false;
        }
        let staged = self.textures[index].texture.clone();
        let ran = self.runner.run(device, |list| {
            // SAFETY: an open list of ours; the staged frame and the buffer
            // are both between uses, in the state of a present, and left so.
            unsafe {
                list.ResourceBarrier(&[
                    transition(&staged, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                list.CopyResource(back, &staged);
                list.ResourceBarrier(&[
                    transition(&staged, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT),
                    transition(back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT),
                ]);
            }
        });
        if ran {
            self.textures[index].shown = self.runner.sent;
        }
        ran
    }

    /// Waits (bounded to 2 s) until both tracked graphics writes and present
    /// queue copies have completed; returns true if every submission finished.
    pub(crate) fn wait(&mut self) -> bool {
        let until = Instant::now() + Duration::from_secs(2);
        // SAFETY: our fence (returns `u64::MAX` on device removal).
        while unsafe { self.ready.GetCompletedValue() } < self.readied && Instant::now() < until {
            std::thread::sleep(Duration::from_micros(200));
        }
        let runner_done = self.runner.wait_until(until);
        // SAFETY: our fence.
        (unsafe { self.ready.GetCompletedValue() >= self.readied }) && runner_done
    }

    /// Waits for any in-flight staged work and releases staging textures once
    /// frame generation takes over or before a swap-chain resize.
    pub(crate) fn clear(&mut self) {
        if self.textures.is_empty() {
            return;
        }
        if self.wait() && !self.poisoned {
            // Invalidate per-thread raw-pointer RTV caches before freeing `textures`.
            crate::host::invalidate_target_views();
            self.textures.clear();
            self.made_for = (0, 0, 0);
        }
    }
}

/// When a picture that is ready goes to the screen, `last` being when the one
/// before it did. The title's own picture is a whole `step` after its
/// generated one. A generated one may come a fifth of a step early, so that
/// the line drains after a late frame instead of staying late.
pub(crate) fn due(last: Option<Instant>, step: Duration, generated: bool) -> Option<Instant> {
    last.map(|last| last + if generated { step * 4 / 5 } else { step })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_titles_picture_is_a_step_behind_the_one_shown_before_it() {
        let shown = Instant::now();
        let step = Duration::from_millis(10);
        assert_eq!(due(Some(shown), step, false), Some(shown + step));
        assert_eq!(due(Some(shown), step, true), Some(shown + Duration::from_millis(8)));
        assert_eq!(due(None, step, true), None);
    }

    #[test]
    fn the_queue_is_made_only_when_asked_for() {
        assert!(opted("1") && opted(" On ") && opted("true"));
        assert!(!opted("") && !opted("0") && !opted("off"));
    }

    #[test]
    fn picture_sets_defaults_to_four_and_clamps_to_three_through_five() {
        for raw in [None, Some(""), Some(" "), Some("-1"), Some("bad")] {
            assert_eq!(parse_picture_sets(raw), PICTURE_SETS_DEFAULT);
        }
        assert_eq!(parse_picture_sets(Some("0")), 3);
        assert_eq!(parse_picture_sets(Some("2")), 3);
        assert_eq!(parse_picture_sets(Some("3")), 3);
        assert_eq!(parse_picture_sets(Some(" 4 ")), 4);
        assert_eq!(parse_picture_sets(Some("5")), 5);
        assert_eq!(parse_picture_sets(Some("99")), 5);
    }
}
