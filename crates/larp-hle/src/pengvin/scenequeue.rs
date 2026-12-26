//! `LARP_SCENE_QUEUE` (off by default; `1`/`on` turns it on, all GPUs
//! only): the title's scene queue moved out of its `.data` into a buffer of
//! [`ENTRIES`] entries. Re-done from PengVIn's community patch `973e0a694e`
//! "fix scene-queue overflow: relocate the queue to a 128 MiB buffer" (by
//! alien, unmerged there; GPL-3.0-or-later, see NOTICE.md).
//!
//! The queue at `+0x940bff0` takes 0x20-byte entries appended by
//! `+0x25e6310` (`lock xadd` of 0x20 on its cursor at `+0x957f170`). The
//! cursor lies right after the queue's last entry: 47,500 entries end exactly
//! there, so entry 47,501 writes an object pointer over the cursor. The
//! compactor (`+0xd31110`) then takes that pointer as the queue's end and
//! rewrites entries from the base, smearing tens of MiB of `.data` until it
//! faults in `.pdata` (`0xC0000005` at `+0x26eacf`): crashes in long
//! cutscenes. The queue has no bound check; only where it lives keeps it in.
//!
//! Every reference to its base is aimed at the new buffer, the cursor stays
//! where it is (the append and the compactor then agree on the new base with
//! no indirection). The title also reaches the base from the 88 KiB pool just
//! before it (`+0x93f6820`, `+0x157d0`), and two readers address an entry's
//! `+0x18`: those displacements move too. The set of sites was checked
//! against the 1.0.2.1 image: every RIP-relative operand that reaches the
//! queue's first 0x20 bytes is one of [`BASE`] or [`ENTRY0`], and no relocated
//! pointer of the image points into the queue (V2.8 port notes).

use super::Site;
use crate::patched::Patched;

const SWITCH: &str = "LARP_SCENE_QUEUE";

static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn active() -> bool {
    ACTIVE.load(std::sync::atomic::Ordering::Acquire)
}

/// The queue's base, the pool before it, the distance the title encodes.
const QUEUE: usize = 0x0940_bff0;
const BEFORE: usize = 0x093f_6820;
const GAP: usize = 0x1_57d0;
const ENTRY: usize = 0x20;
const _: () = assert!(QUEUE - BEFORE == GAP);
/// The title's capacity: entry 47,501 lands on the cursor.
const _: () = assert!(0x957_f170 - QUEUE == 47_500 * ENTRY);

/// A million entries (32 MiB, of which only the pages written count), 22 times
/// the title's. PengVIn's patch has four times as many.
pub const ENTRIES: usize = 1 << 20;
const BYTES: usize = ENTRIES * ENTRY;
const _: () = assert!(BYTES == 32 << 20);

/// The entry field read at `+0xc` (entry 0's, as a global at `+0x940bffc`).
const FIELD: usize = 0xc;

/// `lea reg, [rip + queue]`: displacement at +3.
static BASE: [Site; 29] = [
    Site {
        at: 0x80d5d1,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x0d, 0x18, 0xea, 0xbf, 0x08],
    },
    Site {
        at: 0xd31124,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x0d, 0xc5, 0xae, 0x6d, 0x08],
    },
    Site {
        at: 0xd311bf,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x15, 0x2a, 0xae, 0x6d, 0x08],
    },
    Site {
        at: 0xd311ce,
        what: "the queue base",
        bytes: &[0x4c, 0x8d, 0x0d, 0x1b, 0xae, 0x6d, 0x08],
    },
    Site {
        at: 0xd31220,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x05, 0xc9, 0xad, 0x6d, 0x08],
    },
    Site {
        at: 0xe49d18,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x05, 0xd1, 0x22, 0x5c, 0x08],
    },
    Site {
        at: 0x25f54ca,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x15, 0x1f, 0x6b, 0xe1, 0x06],
    },
    Site {
        at: 0x25f79e3,
        what: "the queue base",
        bytes: &[0x4c, 0x8d, 0x3d, 0x06, 0x46, 0xe1, 0x06],
    },
    Site {
        at: 0x25fae6f,
        what: "the queue base",
        bytes: &[0x4c, 0x8d, 0x35, 0x7a, 0x11, 0xe1, 0x06],
    },
    Site {
        at: 0x25fc412,
        what: "the queue base",
        bytes: &[0x4c, 0x8d, 0x3d, 0xd7, 0xfb, 0xe0, 0x06],
    },
    Site {
        at: 0x25fd432,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x1d, 0xb7, 0xeb, 0xe0, 0x06],
    },
    Site {
        at: 0x25fdc55,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x2d, 0x94, 0xe3, 0xe0, 0x06],
    },
    Site {
        at: 0x25fea4c,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x2d, 0x9d, 0xd5, 0xe0, 0x06],
    },
    Site {
        at: 0x2600186,
        what: "the queue base",
        bytes: &[0x4c, 0x8d, 0x35, 0x63, 0xbe, 0xe0, 0x06],
    },
    Site {
        at: 0x260098f,
        what: "the queue base",
        bytes: &[0x4c, 0x8d, 0x2d, 0x5a, 0xb6, 0xe0, 0x06],
    },
    Site {
        at: 0x26015f3,
        what: "the queue base",
        bytes: &[0x4c, 0x8d, 0x2d, 0xf6, 0xa9, 0xe0, 0x06],
    },
    Site {
        at: 0x2601863,
        what: "the queue base",
        bytes: &[0x4c, 0x8d, 0x2d, 0x86, 0xa7, 0xe0, 0x06],
    },
    Site {
        at: 0x2601b7e,
        what: "the queue base",
        bytes: &[0x4c, 0x8d, 0x2d, 0x6b, 0xa4, 0xe0, 0x06],
    },
    Site {
        at: 0x260263c,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x1d, 0xad, 0x99, 0xe0, 0x06],
    },
    Site {
        at: 0x2602b1d,
        what: "the queue base",
        bytes: &[0x4c, 0x8d, 0x35, 0xcc, 0x94, 0xe0, 0x06],
    },
    Site {
        at: 0x26786e7,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x05, 0x02, 0x39, 0xd9, 0x06],
    },
    Site {
        at: 0x32aee16,
        what: "the queue base",
        bytes: &[0x4c, 0x8d, 0x25, 0xd3, 0xd1, 0x15, 0x06],
    },
    Site {
        at: 0x32aee47,
        what: "the queue base",
        bytes: &[0x4c, 0x8d, 0x25, 0xa2, 0xd1, 0x15, 0x06],
    },
    Site {
        at: 0x3d75839,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x0d, 0xb0, 0x67, 0x69, 0x05],
    },
    Site {
        at: 0x3d77249,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x0d, 0xa0, 0x4d, 0x69, 0x05],
    },
    Site {
        at: 0x544cb67,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x0d, 0x82, 0xf4, 0xfb, 0x03],
    },
    Site {
        at: 0x546c69d,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x0d, 0x4c, 0xf9, 0xf9, 0x03],
    },
    Site {
        at: 0x547bea4,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x35, 0x45, 0x01, 0xf9, 0x03],
    },
    Site {
        at: 0x547beb7,
        what: "the queue base",
        bytes: &[0x48, 0x8d, 0x15, 0x32, 0x01, 0xf9, 0x03],
    },
];

/// `lea r, [a + b + 0x157e8]`: an entry's `+0x18` from the pool before; displacement at +4.
static PLUS_FIELD: [Site; 2] = [
    Site {
        at: 0x220117a,
        what: "an entry's address",
        bytes: &[0x48, 0x8d, 0xbc, 0x11, 0xe8, 0x57, 0x01, 0x00],
    },
    Site {
        at: 0x266b925,
        what: "an entry's address",
        bytes: &[0x4f, 0x8d, 0xac, 0x02, 0xe8, 0x57, 0x01, 0x00],
    },
];

/// `lea r, [a + b + 0x157d0]`: an entry from the pool before; displacement at +4.
static PLUS: [Site; 7] = [
    Site {
        at: 0x10e0d32,
        what: "an entry's address",
        bytes: &[0x4c, 0x8d, 0xac, 0x11, 0xd0, 0x57, 0x01, 0x00],
    },
    Site {
        at: 0x10e0d3a,
        what: "an entry's address",
        bytes: &[0x48, 0x8d, 0xac, 0x10, 0xd0, 0x57, 0x01, 0x00],
    },
    Site {
        at: 0x25f550e,
        what: "an entry's address",
        bytes: &[0x48, 0x8d, 0x94, 0x08, 0xd0, 0x57, 0x01, 0x00],
    },
    Site {
        at: 0x25f5516,
        what: "an entry's address",
        bytes: &[0x49, 0x8d, 0x8c, 0x08, 0xd0, 0x57, 0x01, 0x00],
    },
    Site {
        at: 0x3d758fd,
        what: "an entry's address",
        bytes: &[0x48, 0x8d, 0x84, 0x08, 0xd0, 0x57, 0x01, 0x00],
    },
    Site {
        at: 0x3d77272,
        what: "an entry's address",
        bytes: &[0x4c, 0x8d, 0x8c, 0x0a, 0xd0, 0x57, 0x01, 0x00],
    },
    Site {
        at: 0x547c0bb,
        what: "an entry's address",
        bytes: &[0x48, 0x8d, 0x84, 0x01, 0xd0, 0x57, 0x01, 0x00],
    },
];

/// `lea r, [a + b - 0x157d0]`: a queue pointer back to an index; displacement at +4.
static MINUS: [Site; 2] = [
    Site {
        at: 0x266b8b0,
        what: "an entry's index",
        bytes: &[0x48, 0x8d, 0x84, 0x08, 0x30, 0xa8, 0xfe, 0xff],
    },
    Site {
        at: 0x3d771d7,
        what: "an entry's index",
        bytes: &[0x48, 0x8d, 0x84, 0x08, 0x30, 0xa8, 0xfe, 0xff],
    },
];

/// `mov r10d, [a + b + 0x157dc]`: the first bucket's `+0xc` from the pool before.
static FIELD_READ: Site = Site {
    at: 0x547bff3,
    what: "the first bucket's field",
    bytes: &[0x45, 0x8b, 0x94, 0x02, 0xdc, 0x57, 0x01, 0x00],
};

/// `mov r11d, [rip + queue + 0xc]`: the same field as a global.
static ENTRY0: Site = Site {
    at: 0x547bf6c,
    what: "the first entry's field",
    bytes: &[0x44, 0x8b, 0x1d, 0x89, 0x00, 0xf9, 0x03],
};

/// `add r, -0x157d0`: `queue pointer - pool before` into an index or a byte count; immediate at +3.
static ADD: [Site; 5] = [
    Site {
        at: 0x2200f2f,
        what: "an entry's index",
        bytes: &[0x48, 0x81, 0xc7, 0x30, 0xa8, 0xfe, 0xff],
    },
    Site {
        at: 0x3d758bd,
        what: "an entry's index",
        bytes: &[0x49, 0x81, 0xc0, 0x30, 0xa8, 0xfe, 0xff],
    },
    Site {
        at: 0x3d758ea,
        what: "an entry's page count",
        bytes: &[0x41, 0x81, 0xc0, 0x30, 0xa8, 0xfe, 0xff],
    },
    Site {
        at: 0x546c604,
        what: "the queue's used pages",
        bytes: &[0x48, 0x81, 0xc1, 0x30, 0xa8, 0xfe, 0xff],
    },
    Site {
        at: 0x547bf84,
        what: "the queue's length",
        bytes: &[0x48, 0x81, 0xc1, 0x30, 0xa8, 0xfe, 0xff],
    },
];

fn sites() -> Vec<&'static Site> {
    BASE.iter()
        .chain(PLUS.iter())
        .chain(PLUS_FIELD.iter())
        .chain(MINUS.iter())
        .chain([&FIELD_READ, &ENTRY0])
        .chain(ADD.iter())
        .collect()
}

/// The end of the instruction (each carries its four-byte field last).
fn rip(base: usize, site: &Site) -> i64 {
    (base + site.at + site.bytes.len()) as i64
}

fn rewritten(site: &Site, field: usize, value: i64) -> Option<Vec<u8>> {
    let value = i32::try_from(value).ok()?;
    let mut code = site.bytes.to_vec();
    code[field..field + 4].copy_from_slice(&value.to_le_bytes());
    Some(code)
}

/// The patches for a queue at `new_base` in the image mapped at `base`; `None`
/// when any displacement would not fit in 32 bits.
fn patches(base: usize, new_base: usize) -> Option<Vec<(&'static Site, Vec<u8>)>> {
    let before = (base + BEFORE) as i64;
    let new_base = new_base as i64;
    let mut out = Vec::with_capacity(47);
    for site in &BASE {
        out.push((site, rewritten(site, 3, new_base - rip(base, site))?));
    }
    for site in &PLUS {
        out.push((site, rewritten(site, 4, new_base - before)?));
    }
    for site in &PLUS_FIELD {
        out.push((site, rewritten(site, 4, new_base + 0x18 - before)?));
    }
    for site in &MINUS {
        out.push((site, rewritten(site, 4, before - new_base)?));
    }
    out.push((
        &FIELD_READ,
        rewritten(&FIELD_READ, 4, new_base + FIELD as i64 - before)?,
    ));
    out.push((
        &ENTRY0,
        rewritten(&ENTRY0, 3, new_base + FIELD as i64 - rip(base, &ENTRY0))?,
    ));
    for site in &ADD {
        out.push((site, rewritten(site, 3, before - new_base)?));
    }
    Some(out)
}

/// What [`install`] writes over.
pub(crate) fn patched() -> Vec<Patched> {
    sites().into_iter().map(Site::whole).collect()
}

/// # Safety
/// The image of `size` bytes at `base` is the supported title build, stays
/// mapped, and no title thread runs yet.
pub(crate) unsafe fn install(base: usize, size: usize) {
    if !super::on_if_asked(crate::pengvin::env_var(SWITCH).as_deref()) {
        tracing::info!("scene queue ({SWITCH}): off, the title's 47,500 entries");
        return;
    }
    // Every site checked before anything is reserved: moving only some references would be worse than none.
    // SAFETY: the caller's.
    let bad = unsafe { super::differing(base, size, &sites()) };
    if !bad.is_empty() {
        tracing::warn!(
            "scene queue ({SWITCH}): not moved, the title's bytes differ: {}",
            bad.join("; ")
        );
        return;
    }
    // Zeroed, writable, never freed, within reach of the image's 32-bit displacements.
    let new_base = match larp_loader::near_data(base, BYTES) {
        Ok(at) => at,
        Err(e) => {
            tracing::warn!("scene queue ({SWITCH}): not moved, no room near the image: {e}");
            return;
        }
    };
    let Some(patches) = patches(base, new_base) else {
        tracing::warn!(
            "scene queue ({SWITCH}): not moved, the buffer at {new_base:#x} is out of reach"
        );
        return;
    };
    for (n, (site, code)) in patches.iter().enumerate() {
        // SAFETY: the caller's; every site's bytes were just checked, and `patch` checks them again.
        if let Err(e) = unsafe { larp_loader::patch(base + site.at, site.bytes, code) } {
            tracing::warn!(
                "scene queue ({SWITCH}): +{:#x} ({}) not aimed: {e}; all put back",
                site.at,
                site.what
            );
            for (back, code) in &patches[..n] {
                // SAFETY: as above; the bytes written a moment ago.
                let _ = unsafe { larp_loader::patch(base + back.at, code, back.bytes) };
            }
            return;
        }
    }
    ACTIVE.store(true, std::sync::atomic::Ordering::Release);
    tracing::info!(
        to = format_args!("{new_base:#x}"),
        entries = ENTRIES,
        references = patches.len(),
        "scene queue ({SWITCH}): moved out of the title's .data (room for {ENTRIES} entries in place of 47,500)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_end_the_titles_queue_at_its_cursor() {
        assert_eq!(0x957_f170 - QUEUE, 47_500 * ENTRY);
    }

    #[test]
    fn should_aim_every_reference_at_the_queue_today() {
        // With the queue where the title has it, each patch is the title's own bytes.
        let base = 0x1_4000_0000;
        let same = patches(base, base + QUEUE).expect("in reach");
        assert_eq!(same.len(), 47);
        for (site, code) in same {
            assert_eq!(code, site.bytes, "+{:#x} ({})", site.at, site.what);
        }
    }

    #[test]
    fn should_move_every_reference_with_the_queue() {
        let base = 0x1_4000_0000;
        let new_base = base - 0x1000_0000;
        let moved = patches(base, new_base).expect("in reach");
        assert_eq!(
            moved.len(),
            BASE.len() + PLUS.len() + PLUS_FIELD.len() + MINUS.len() + 2 + ADD.len()
        );
        for (site, code) in &moved {
            assert_eq!(code.len(), site.bytes.len());
            assert_ne!(
                code.as_slice(),
                site.bytes,
                "nothing changed at +{:#x}",
                site.at
            );
        }
        // A rip-relative base now reaches the new queue.
        let (site, code) = &moved[0];
        let disp = i32::from_le_bytes(code[3..7].try_into().unwrap()) as i64;
        assert_eq!(rip(base, site) + disp, new_base as i64);
    }

    #[test]
    fn should_refuse_a_queue_out_of_reach() {
        let base = 0x1_4000_0000;
        assert!(patches(base, base + 0x9000_0000).is_none());
    }

    #[test]
    fn should_check_every_site() {
        assert_eq!(sites().len(), 47);
    }
}
