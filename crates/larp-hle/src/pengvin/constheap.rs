//! `LARP_CONST_HEAP_OVERFLOW=off|report|on` (off by default; all GPUs
//! only): the title's heap of per-instance shader constants no longer fails
//! silently when it is full (larp issue #2737). Ported from PengVIn
//! (`constant_heap.rs`, GPL-3.0-or-later, see NOTICE.md).
//!
//! The heap is a lock-free bitmap allocator (`+0xf9f00`) over 18 MiB of
//! 16-byte units that every drawable's shaders take their constant buffers
//! from. When no run of free units is left the title's code does not fail:
//! it marks the whole heap used and returns the 16 bytes before the heap as
//! the block, and no caller checks. A far camera with a narrow field of view
//! empties it, and the run ends in freezes of seconds, the title's trap at
//! `+0x3e42d40` or a device loss.
//!
//! `on`: the two places where the allocator finds no room (`+0xfa018`,
//! `+0xf9fe9`) call [`give`] instead, which hands the block out of an
//! overflow of ours; the title's free (`+0x4fb0330`, detoured) sends every
//! block outside its heap to [`take_back`]. The title hands the card a block
//! as a 32-bit offset into one buffer it makes at boot over its graphics
//! regions, and a load past that buffer's end reads zeros (objects drawn
//! black), so the title's one reservation for those regions (`+0x1e8645f`) is
//! made [`TAIL`] (256 MiB) larger, which the buffer follows by itself, and
//! the overflow takes that tail 4 MiB at a time with the calls the title maps
//! its own arenas with (our `XMemVirtualAlloc`, `XMemAllocatePhysicalPages`,
//! `XMemMapPhysicalPages`). The tail costs address space only until a chunk
//! of it is asked for. The heap and all it does while it has room are
//! untouched.
//!
//! `report`: nothing in the title changes; the heap's lowest free count is
//! logged once a minute (nothing else shows how near a run comes).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::Site;
use crate::patched::Patched;
use crate::modules::xmem::{XMemAllocatePhysicalPages, XMemMapPhysicalPages, XMemVirtualAlloc};

const SWITCH: &str = "LARP_CONST_HEAP_OVERFLOW";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Report,
    On,
}

/// Off (`None`) unless `report` or `1`/`on`/`true`/`yes`.
pub(crate) fn parse(raw: Option<&str>) -> Option<Mode> {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("report") => Some(Mode::Report),
        Some(v) if super::on_if_asked(Some(v)) => Some(Mode::On),
        _ => None,
    }
}

/// The allocator after its second pass found no run: `mov r8d, -1; mov r14d, r15d`,
/// falling into the claim of a run. rcx is where the block goes, rdx the units asked.
const NO_RUN: Site = Site {
    at: 0xf_a018,
    what: "the constant heap's allocator finding no run",
    bytes: &[0x41, 0xb8, 0xff, 0xff, 0xff, 0xff, 0x45, 0x89, 0xfe],
};

/// The allocator finding every word of the bitmap zero: `mov r14d, -1; jmp +0x14`.
const ALL_USED: Site = Site {
    at: 0xf_9fe9,
    what: "the constant heap's allocator finding no free unit",
    bytes: &[0x41, 0xbe, 0xff, 0xff, 0xff, 0xff, 0xeb, 0x14],
};
/// `jmp` from [`ALL_USED`] to [`NO_RUN`], then the rest of its bytes as they were.
const TO_NO_RUN: [u8; 8] = [0xeb, 0x2d, 0xff, 0xff, 0xff, 0xff, 0xeb, 0x14];

/// The allocator's end: `mov [rcx], rax; mov qword [rcx+8], 0`, its pops, `ret`.
const GIVEN: Site = Site {
    at: 0xf_a09a,
    what: "the constant heap's allocator handing a block out",
    bytes: &[
        0x48, 0x89, 0x01, 0x48, 0xc7, 0x41, 0x08, 0x00, 0x00, 0x00, 0x00,
    ],
};

/// The free's first instruction, `lea rax, [rdx+r8-1]`: rcx is the block, rdx its bytes, r8 16.
const FREE: Site = Site {
    at: 0x4fb_0330,
    what: "the constant heap's free",
    bytes: &[0x4a, 0x8d, 0x44, 0x02, 0xff],
};

/// In `+0x1e86440`, from the sum of the five region sizes to the call that
/// reserves one placeholder for them.
const RESERVE: Site = Site {
    at: 0x1e8_645f,
    what: "the size of the title's reservation for its graphics regions",
    bytes: &[
        0x4b, 0x8d, 0x34, 0x08, 0x4d, 0x89, 0xcd, 0x4d, 0x89, 0xc4, 0x49, 0x89, 0xce, 0x48, 0x89,
        0x55, 0x10, 0x48, 0x01, 0xfe, 0x48, 0x03, 0xb5, 0x80, 0x00, 0x00, 0x00, 0x48, 0x83, 0xec,
        0x30, 0x41, 0xb9, 0x07, 0x00, 0x00, 0x00, 0x31, 0xc9, 0x48, 0x89, 0xf2, 0x41, 0xb8, 0x00,
        0x20, 0x04, 0x00, 0xc7, 0x44, 0x24, 0x20, 0x01, 0x00, 0x00, 0x00, 0x45, 0x31, 0xff,
    ],
};

/// The same in as many bytes with `tail` added to the sum: `lea rsi, [r8+r9+tail]`,
/// paid for by a pushed fifth argument and `lea r9d, [rcx+7]`.
fn reserve_code(tail: u32) -> Vec<u8> {
    let mut code = vec![0x4b, 0x8d, 0xb4, 0x08];
    code.extend(tail.to_le_bytes());
    code.extend(&RESERVE.bytes[4..27]);
    code.extend([
        0x48, 0x83, 0xec, 0x08, 0x6a, 0x01, 0x48, 0x83, 0xec, 0x20, 0x31, 0xc9, 0x44, 0x8d, 0x49,
        0x07,
    ]);
    code.extend(&RESERVE.bytes[39..48]);
    code.extend(&RESERVE.bytes[56..]);
    code
}

/// Addresses the reservation gains after its last arena, for the overflow.
const TAIL: usize = 256 << 20;

/// The allocator's own words: the heap's first byte (its size in the next
/// eight), the bitmap (a set bit is a free unit), its 32-bit words, the units,
/// and the byte the title sets once all of it is made.
const HEAP: usize = 0x760_e158;
const BITMAP: usize = 0x760_e170;
const WORDS: usize = 0x760_e178;
const UNITS: usize = 0x760_e17c;
const MADE: usize = 0x760_e1e0;

/// The base the title takes a block's 32-bit offset from (region 3's first
/// byte), the last arena's first byte, and the sizes of region 3 and the arenas.
const CARD_BASE: usize = 0x75d_f140;
const LAST_ARENA: usize = 0x75d_f150;
const SIZES: [usize; 3] = [0x75d_f168, 0x75d_f170, 0x75d_f178];

/// More words than a heap under 2 GiB has: a count above it is not the allocator's.
const MOST_WORDS: u32 = 1 << 22;
const UNIT: usize = 16;
/// What the overflow asks for at a time.
const CHUNK: usize = 4 << 20;
/// The title's memory pages.
const PAGE: usize = 64 << 10;
/// What the title asks of `XMemVirtualAlloc` for an arena (64 KiB pages in
/// place of the placeholder, the graphics heap, read/written by title and card).
const ARENA_KIND: u32 = 0x2040_6000;
const GRAPHICS_HEAP: u64 = 0x27;
const ARENA_PROTECTION: u32 = 0x2404;
/// The flags the title asks its regions' physical pages with.
const PAGE_FLAGS: u64 = 0x280;

/// One piece of the overflow: a bit per 16-byte unit, set while free, as in the
/// title's own bitmap (the title may free a block in parts, or several as one).
#[derive(Debug)]
struct Chunk {
    at: usize,
    units: usize,
    free: Vec<u64>,
    /// Where the last search ended: the next one starts there, as the title's does.
    next: usize,
}

impl Chunk {
    fn new(at: usize, bytes: usize) -> Self {
        let units = bytes / UNIT;
        let mut free = vec![u64::MAX; units.div_ceil(64)];
        if let (Some(last), rest @ 1..) = (free.last_mut(), units % 64) {
            *last = (1 << rest) - 1;
        }
        Self {
            at,
            units,
            free,
            next: 0,
        }
    }

    fn is_free(&self, unit: usize) -> bool {
        self.free[unit / 64] >> (unit % 64) & 1 != 0
    }

    /// The first run of `need` free units at or after `from` and before `to`.
    fn run(&self, need: usize, from: usize, to: usize) -> Option<usize> {
        let (mut start, mut unit) = (from, from);
        while unit < to {
            if unit % 64 == 0 && unit == start && self.free[unit / 64] == 0 {
                unit += 64;
                start = unit;
            } else if self.is_free(unit) {
                unit += 1;
                if unit - start == need {
                    return Some(start);
                }
            } else {
                unit += 1;
                start = unit;
            }
        }
        None
    }

    fn give(&mut self, need: usize) -> Option<usize> {
        let first = self
            .run(need, self.next, self.units)
            .or_else(|| self.run(need, 0, self.units.min(self.next + need)))?;
        for unit in first..first + need {
            self.free[unit / 64] &= !(1 << (unit % 64));
        }
        self.next = first + need;
        Some(self.at + first * UNIT)
    }

    fn holds(&self, at: usize) -> bool {
        (self.at..self.at + self.units * UNIT).contains(&at)
    }

    /// Frees `units` from `at`; how many of them were in use.
    fn take_back(&mut self, at: usize, units: usize) -> usize {
        let first = (at - self.at) / UNIT;
        let mut were_used = 0;
        for unit in first..(first + units).min(self.units) {
            were_used += usize::from(!self.is_free(unit));
            self.free[unit / 64] |= 1 << (unit % 64);
        }
        were_used
    }
}

/// Blocks given where the title's heap had no room.
#[derive(Debug, Default)]
struct Overflow {
    chunks: Vec<Chunk>,
    used: usize,
}

impl Overflow {
    /// A block of `units`, from `more` (a chunk's address and bytes) when what is held has no run for it.
    fn give(
        &mut self,
        units: usize,
        more: impl FnOnce() -> Option<(usize, usize)>,
    ) -> Option<usize> {
        if units == 0 {
            return None;
        }
        let at = match self
            .chunks
            .iter_mut()
            .rev()
            .find_map(|chunk| chunk.give(units))
        {
            Some(at) => at,
            None => {
                let (at, bytes) = more()?;
                let mut chunk = Chunk::new(at, bytes);
                let at = chunk.give(units)?;
                self.chunks.push(chunk);
                at
            }
        };
        self.used += units * UNIT;
        Some(at)
    }

    /// Takes `units` from `at` back; false for an address no chunk holds.
    fn take_back(&mut self, at: usize, units: usize) -> bool {
        let Some(chunk) = self.chunks.iter_mut().find(|chunk| chunk.holds(at)) else {
            return false;
        };
        self.used -= chunk.take_back(at, units) * UNIT;
        true
    }

    fn held(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.units * UNIT).sum()
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static OVERFLOW: Mutex<Overflow> = Mutex::new(Overflow {
    chunks: Vec::new(),
    used: 0,
});
static OVERFLOW_HELD: AtomicU64 = AtomicU64::new(0);
static OVERFLOW_USED: AtomicU64 = AtomicU64::new(0);
static OVERFLOW_MOST: AtomicU64 = AtomicU64::new(0);
static STRANGERS: AtomicU64 = AtomicU64::new(0);
static EMPTY: AtomicU64 = AtomicU64::new(0);
static LOWEST: AtomicU32 = AtomicU32::new(u32::MAX);
/// The title's free as it was (`larp_loader::detour`).
static FREE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

fn overflow() -> std::sync::MutexGuard<'static, Overflow> {
    OVERFLOW.lock().unwrap_or_else(|e| e.into_inner())
}

fn count(overflow: &Overflow) {
    let used = overflow.used as u64;
    OVERFLOW_HELD.store(overflow.held() as u64, Ordering::Relaxed);
    OVERFLOW_USED.store(used, Ordering::Relaxed);
    OVERFLOW_MOST.fetch_max(used, Ordering::Relaxed);
}

/// Whether the title can hand the card `len` bytes at `at` as a 32-bit offset from `card_base`.
fn in_reach(card_base: usize, at: usize, len: usize) -> bool {
    at >= card_base && at - card_base + len <= 1 << 32
}

/// Where the tail starts, from the title's record of its regions: the last
/// arena's end, also the end of the three sizes from the buffer's start.
/// `None` while they do not agree.
fn tail_start(card_base: usize, last_arena: usize, sizes: [usize; 3]) -> Option<usize> {
    let end = last_arena.checked_add(sizes[2])?;
    (card_base != 0
        && card_base.checked_add(sizes.iter().sum())? == end
        && end.is_multiple_of(PAGE))
    .then_some(end)
}

fn word(base: usize, at: usize) -> usize {
    // SAFETY: a global of the title's image, written at its boot.
    unsafe { ((base + at) as *const usize).read_volatile() }
}

/// The next chunk of the tail, asked for and mapped the way the title does its own arenas.
fn chunk(base: usize, taken: usize) -> Option<(usize, usize)> {
    let card_base = word(base, CARD_BASE);
    let Some(start) = tail_start(
        card_base,
        word(base, LAST_ARENA),
        SIZES.map(|at| word(base, at)),
    ) else {
        tracing::error!(
            "constant heap: the title's regions are not where the overflow's tail was reserved after"
        );
        return None;
    };
    // The regions are made once, at boot: chunks after other regions would no longer be the tail's.
    static TAIL_AT: AtomicUsize = AtomicUsize::new(0);
    if let Err(first) = TAIL_AT.compare_exchange(0, start, Ordering::AcqRel, Ordering::Acquire)
        && first != start
    {
        tracing::error!(
            "constant heap: the title made its graphics regions again, elsewhere than the overflow's tail"
        );
        return None;
    }
    let at = start + taken;
    if taken + CHUNK > TAIL || !in_reach(card_base, at, CHUNK) {
        tracing::error!(
            taken_mb = taken >> 20,
            "constant heap: the overflow's tail is spent"
        );
        return None;
    }
    if XMemVirtualAlloc(
        at as *mut _,
        CHUNK,
        ARENA_KIND,
        GRAPHICS_HEAP,
        ARENA_PROTECTION,
    ) as usize
        != at
    {
        tracing::error!(
            at = format_args!("{at:#x}"),
            "constant heap: the overflow's part of the reservation was refused"
        );
        return None;
    }
    let mut pages = vec![0usize; CHUNK / PAGE];
    let mut given = pages.len();
    if XMemAllocatePhysicalPages(PAGE_FLAGS, &mut given, pages.as_mut_ptr()) == 0
        || given != pages.len()
    {
        tracing::error!("constant heap: no memory for the overflow");
        return None;
    }
    if XMemMapPhysicalPages(at as *mut _, pages.len(), pages.as_ptr()).is_null() {
        tracing::error!(
            at = format_args!("{at:#x}"),
            "constant heap: the overflow's memory could not be mapped"
        );
        return None;
    }
    Some((at, CHUNK))
}

/// Called by the title's allocator where it found no room: the block's address.
extern "win64" fn give(units: u64) -> u64 {
    let base = BASE.load(Ordering::Acquire);
    let mut overflow = overflow();
    let chunks = overflow.chunks.len();
    let taken = overflow.held();
    match overflow.give(units as usize, || chunk(base, taken)) {
        Some(at) => {
            count(&overflow);
            if overflow.chunks.len() != chunks {
                tracing::info!(
                    units,
                    held_mb = overflow.held() >> 20,
                    "constant heap: the title's heap had no room, the overflow grows"
                );
            }
            at as u64
        }
        None => {
            // What the title's own code would hand out: the 16 bytes before its heap.
            if EMPTY.fetch_add(1, Ordering::Relaxed) < 4 {
                tracing::error!(
                    units,
                    held_mb = overflow.held() >> 20,
                    "constant heap: the title's heap is full and the overflow has no memory; the title's own answer"
                );
            }
            (word(base, HEAP) as u64).wrapping_sub(UNIT as u64)
        }
    }
}

/// Called for a block outside the title's heap.
fn take_back(at: u64, bytes: u64) {
    let mut overflow = overflow();
    if overflow.take_back(at as usize, (bytes as usize).div_ceil(UNIT)) {
        count(&overflow);
    } else if STRANGERS.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::error!(
            at = format_args!("{at:#x}"),
            bytes,
            "constant heap: the title frees a block that is neither its heap's nor the overflow's; left alone"
        );
    }
}

/// Whether `block` lies in the heap `[heap, heap + size)`.
fn in_heap(block: u64, heap: u64, size: u64) -> bool {
    block.wrapping_sub(heap) < size
}

/// In place of the title's free `(block, bytes, unit)`: a block of its heap
/// (or any, before the heap is made) goes on in the free as it was.
extern "system" fn free_hook(block: u64, bytes: u64, unit: u64, fourth: u64) -> u64 {
    let base = BASE.load(Ordering::Acquire);
    let (heap, size) = (word(base, HEAP) as u64, word(base, HEAP + 8) as u64);
    if size == 0 || in_heap(block, heap, size) {
        // SAFETY: the free as it was, with its own arguments.
        let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
            unsafe { std::mem::transmute(FREE_ORIGINAL.load(Ordering::Acquire)) };
        return original(block, bytes, unit, fourth);
    }
    take_back(block, bytes);
    0
}

/// From [`NO_RUN`] (reached by a call): the call's return dropped, the units to
/// `give`, the block (rax) to the allocator's end with rcx as it was. The
/// allocator's seven pushes left the stack aligned; the saved rcx and 0x28 keep it so.
fn give_stub(give: usize, given: usize) -> Vec<u8> {
    let mut code = vec![
        0x48, 0x83, 0xc4, 0x08, 0x51, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xd1, 0x48, 0xb8,
    ];
    code.extend((give as u64).to_le_bytes());
    code.extend([
        0xff, 0xd0, 0x48, 0x83, 0xc4, 0x28, 0x59, 0xff, 0x25, 0, 0, 0, 0,
    ]);
    code.extend((given as u64).to_le_bytes());
    code
}

/// # Safety
/// As [`install`]'s.
unsafe fn hook(base: usize, size: usize) -> Result<(), String> {
    // SAFETY: the caller's.
    let bad =
        unsafe { super::differing(base, size, &[&RESERVE, &NO_RUN, &ALL_USED, &GIVEN, &FREE]) };
    if !bad.is_empty() {
        return Err(format!("the title's bytes differ: {}", bad.join("; ")));
    }
    BASE.store(base, Ordering::Release);
    // The free first: no block of the overflow exists before the allocator can give one.
    // SAFETY: the caller's; the free's first bytes compared above (and by the detour).
    unsafe {
        larp_loader::detour(
            base + FREE.at,
            FREE.bytes,
            &[],
            free_hook as *const () as usize,
            &FREE_ORIGINAL,
        )
    }
    .map_err(|e| format!("the free: {e}"))?;
    let stub = give_stub(give as *const () as usize, base + GIVEN.at);
    // SAFETY: as above; the stub never returns to the call, it goes on at the allocator's end.
    unsafe { larp_loader::call_stub(base + NO_RUN.at, NO_RUN.bytes, &stub) }
        .map_err(|e| format!("no run: {e}"))?;
    // SAFETY: as above.
    unsafe { larp_loader::patch(base + ALL_USED.at, ALL_USED.bytes, &TO_NO_RUN) }
        .map_err(|e| format!("no free unit: {e}"))?;
    // SAFETY: as above; same length, the same stack and arguments for the call after it.
    unsafe { larp_loader::patch(base + RESERVE.at, RESERVE.bytes, &reserve_code(TAIL as u32)) }
        .map_err(|e| format!("the reservation: {e}"))?;
    Ok(())
}

/// What [`install`] writes over.
pub(crate) fn patched() -> Vec<Patched> {
    [&FREE, &NO_RUN, &ALL_USED, &RESERVE].map(Site::whole).to_vec()
}

/// # Safety
/// The image of `size` bytes at `base` is the supported title build, stays
/// mapped for the rest of the process, and no title thread runs yet.
pub(crate) unsafe fn install(base: usize, size: usize) {
    let raw = crate::pengvin::env_var(SWITCH);
    let Some(mode) = parse(raw.as_deref()) else {
        return;
    };
    BASE.store(base, Ordering::Release);
    if mode == Mode::On {
        // SAFETY: the caller's.
        match unsafe { hook(base, size) } {
            Ok(()) => tracing::info!(
                "constant heap ({SWITCH}=on): a request the title's heap has no room for is given from an overflow"
            ),
            Err(why) => tracing::warn!(
                "constant heap ({SWITCH}): the title's own end when it is full stays: {why}"
            ),
        }
    }
    watch();
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Free {
    free: u32,
    units: u32,
}

fn free_in(bitmap: &[AtomicU32]) -> u32 {
    bitmap
        .iter()
        .map(|word| word.load(Ordering::Relaxed).count_ones())
        .sum()
}

/// The heap's free units now, once the title has made it.
fn free() -> Option<Free> {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    // SAFETY: the title's globals in its image, written once before it sets `MADE`.
    let (made, bitmap, words, units) = unsafe {
        (
            ((base + MADE) as *const u8).read_volatile(),
            ((base + BITMAP) as *const usize).read_volatile(),
            ((base + WORDS) as *const u32).read_volatile(),
            ((base + UNITS) as *const u32).read_volatile(),
        )
    };
    if made == 0 || bitmap == 0 || words == 0 || words > MOST_WORDS {
        return None;
    }
    // SAFETY: the bitmap is `words` 32-bit words of the title's heap, made once and never given back;
    // the title changes its bits with locked instructions.
    let bitmap = unsafe { std::slice::from_raw_parts(bitmap as *const AtomicU32, words as usize) };
    Some(Free {
        free: free_in(bitmap),
        units,
    })
}

const EVERY: Duration = Duration::from_millis(250);
const TOLD_EVERY: Duration = Duration::from_secs(60);

/// Samples the heap four times a second and logs its lowest once a minute.
fn watch() {
    let spawned = std::thread::Builder::new()
        .name("bogdy-constheap".into())
        .spawn(|| {
            let mut lowest: Option<Free> = None;
            let mut since = Instant::now();
            loop {
                std::thread::sleep(EVERY);
                let Some(now) = free() else {
                    continue;
                };
                LOWEST.fetch_min(now.free, Ordering::Relaxed);
                if lowest.is_none_or(|lowest| now.free < lowest.free) {
                    lowest = Some(now);
                }
                if since.elapsed() >= TOLD_EVERY {
                    since = Instant::now();
                    if let Some(lowest) = lowest.take() {
                        tracing::info!(
                            free = lowest.free,
                            units = lowest.units,
                            overflow_used_kb = OVERFLOW_USED.load(Ordering::Relaxed) >> 10,
                            overflow_most_kb = OVERFLOW_MOST.load(Ordering::Relaxed) >> 10,
                            overflow_held_mb = OVERFLOW_HELD.load(Ordering::Relaxed) >> 20,
                            "constant heap: its lowest in the last minute"
                        );
                    }
                }
            }
        });
    if let Err(why) = spawned {
        tracing::warn!(%why, "constant heap: the thread that samples it could not start");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHUNK_AT: usize = 0x1000_0000;

    #[test]
    fn should_parse_off_report_and_on() {
        assert_eq!(parse(None), None);
        assert_eq!(parse(Some("0")), None);
        assert_eq!(parse(Some("off")), None);
        assert_eq!(parse(Some(" Report ")), Some(Mode::Report));
        for v in ["1", "on", "true", "yes"] {
            assert_eq!(parse(Some(v)), Some(Mode::On), "{v}");
        }
    }

    #[test]
    fn should_give_blocks_apart_and_take_them_back_unit_by_unit() {
        let mut overflow = Overflow::default();
        let mut asked = 0;
        let mut more = || {
            asked += 1;
            Some((CHUNK_AT * asked, 4 * UNIT))
        };
        let a = overflow.give(2, &mut more).unwrap();
        let b = overflow.give(2, &mut more).unwrap();
        assert_eq!((a, b), (CHUNK_AT, CHUNK_AT + 2 * UNIT));
        assert_eq!(overflow.give(3, &mut more), Some(2 * CHUNK_AT));
        assert_eq!((overflow.held(), overflow.used), (8 * UNIT, 7 * UNIT));
        assert!(overflow.take_back(a + UNIT, 1));
        assert_eq!(overflow.used, 6 * UNIT);
        assert_eq!(overflow.give(1, &mut more), Some(2 * CHUNK_AT + 3 * UNIT));
        assert_eq!(overflow.give(1, &mut more), Some(a + UNIT));
        assert!(overflow.take_back(a, 4));
        assert_eq!(overflow.give(4, &mut more), Some(a));
        assert!(overflow.take_back(2 * CHUNK_AT, 3));
        assert!(overflow.take_back(2 * CHUNK_AT, 3));
        assert_eq!(overflow.used, 5 * UNIT);
        drop(more);
        assert_eq!(asked, 2);
    }

    #[test]
    fn should_find_a_run_across_words_and_after_the_search_wraps() {
        let mut chunk = Chunk::new(CHUNK_AT, 200 * UNIT);
        assert_eq!(chunk.give(60), Some(CHUNK_AT));
        assert_eq!(chunk.give(10), Some(CHUNK_AT + 60 * UNIT));
        assert_eq!(chunk.give(130), Some(CHUNK_AT + 70 * UNIT));
        assert_eq!(chunk.give(1), None);
        chunk.take_back(CHUNK_AT + 5 * UNIT, 20);
        assert_eq!(chunk.give(21), None);
        assert_eq!(chunk.give(20), Some(CHUNK_AT + 5 * UNIT));
    }

    #[test]
    fn should_refuse_what_it_cannot_give_or_does_not_hold() {
        let mut overflow = Overflow::default();
        assert_eq!(overflow.give(4, || None), None);
        assert_eq!(overflow.give(0, || Some((CHUNK_AT, 4 * UNIT))), None);
        assert_eq!(overflow.give(8, || Some((CHUNK_AT, 4 * UNIT))), None);
        let at = overflow.give(4, || Some((CHUNK_AT, 4 * UNIT))).unwrap();
        for stranger in [CHUNK_AT - UNIT, CHUNK_AT + 4 * UNIT, 0] {
            assert!(!overflow.take_back(stranger, 1));
        }
        assert!(overflow.take_back(at + 2 * UNIT, 100));
        assert_eq!(overflow.used, 2 * UNIT);
    }

    #[test]
    fn should_keep_blocks_in_reach_of_a_32_bit_offset() {
        const CARD: usize = 0x5b0_0000;
        assert!(in_reach(CARD, CARD, 16));
        assert!(!in_reach(CARD, CARD - 16, 16));
        assert!(in_reach(CARD, CARD + (1usize << 32) - CHUNK, CHUNK));
        assert!(!in_reach(CARD, CARD + (1usize << 32) - CHUNK + 1, CHUNK));
    }

    #[test]
    fn should_reserve_the_same_with_the_tail_added() {
        let code = reserve_code(0x1000_0000);
        assert_eq!(code.len(), RESERVE.bytes.len());
        assert_eq!(
            code[..8],
            [0x4b, 0x8d, 0xb4, 0x08, 0x00, 0x00, 0x00, 0x10],
            "lea rsi, [r8+r9+256 MiB]"
        );
        assert_eq!(code[8..31], RESERVE.bytes[4..27]);
        assert_eq!(
            code[31..41],
            [0x48, 0x83, 0xec, 0x08, 0x6a, 0x01, 0x48, 0x83, 0xec, 0x20],
            "0x30 of stack, 1 at +0x20"
        );
        assert_eq!(
            code[41..47],
            [0x31, 0xc9, 0x44, 0x8d, 0x49, 0x07],
            "rcx 0, r9d 7"
        );
        assert_eq!(
            code[47..],
            [
                0x48, 0x89, 0xf2, 0x41, 0xb8, 0x00, 0x20, 0x04, 0x00, 0x45, 0x31, 0xff
            ]
        );
    }

    #[test]
    fn should_start_the_tail_only_where_the_sizes_agree() {
        const CARD: usize = 0x5b0_0000;
        let sizes = [0x1b0_0000, 0x2f0_0000, 0x640_0000];
        assert_eq!(tail_start(CARD, 0xa50_0000, sizes), Some(0x1090_0000));
        assert_eq!(tail_start(CARD, 0xa51_0000, sizes), None);
        assert_eq!(
            tail_start(CARD, 0xa50_0000, [0x1b0_0000, 0x2f1_0000, 0x640_0000]),
            None
        );
        assert_eq!(tail_start(0, 0, [0; 3]), None);
        assert_eq!(tail_start(CARD + 0x1000, 0xa50_1000, sizes), None);
    }

    #[test]
    fn should_land_the_jumps_where_they_are_meant_to() {
        assert_eq!(
            ALL_USED.at + 2 + TO_NO_RUN[1] as usize,
            NO_RUN.at,
            "the full heap's jump"
        );
        assert_eq!(TO_NO_RUN[2..], ALL_USED.bytes[2..]);
        let stub = give_stub(0x4444, 0x5555);
        assert!(stub.len() <= 48, "fits the loader's stub slot");
        assert_eq!(
            stub[..4],
            [0x48, 0x83, 0xc4, 0x08],
            "the call's return dropped first"
        );
        assert_eq!(stub[14..22], 0x4444u64.to_le_bytes());
        assert_eq!(
            stub[stub.len() - 14..stub.len() - 8],
            [0xff, 0x25, 0, 0, 0, 0],
            "jmp [rip]"
        );
        assert_eq!(
            stub[stub.len() - 8..],
            0x5555u64.to_le_bytes(),
            "to the allocator's end"
        );
    }

    #[test]
    fn should_tell_heap_blocks_from_others() {
        assert!(in_heap(0x1010, 0x1000, 0x100));
        assert!(!in_heap(0x1100, 0x1000, 0x100));
        assert!(
            !in_heap(0x0ff0, 0x1000, 0x100),
            "the 16 bytes before the heap"
        );
    }

    #[test]
    fn should_count_the_set_bits_as_free_units() {
        let bitmap = [
            AtomicU32::new(0xffff_ffff),
            AtomicU32::new(0),
            AtomicU32::new(0x8000_0001),
        ];
        assert_eq!(free_in(&bitmap), 34);
    }
}
