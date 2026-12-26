//! Guard for a search for the type of an entry that finds nothing. On by
//! default, as the alternative is a certain crash; `LARP_KIND_LOOKUP_GUARD=0`
//! turns it off.
//!
//! The title (Series X 1.0.2.1) asks three tables in turn (title+0x56ed70).
//! It allows for no answer from the first two, but reads a byte of the third
//! one's without looking, and on some PCs that ended the game on its title
//! screen. No answer becomes an entry whose byte is 255 here, which is what
//! the title itself takes for "no type".

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::parachute_guard::{TITLE_HASH, read};

const CALL: usize = 0x56_eda6;
const THIRD: usize = 0x28c_d220;
/// The call to the third table's search, and the read of its answer behind
/// it: `mov al, [rax+0Eh]`.
const CODE: [u8; 8] = [0xe8, 0x75, 0xe4, 0x35, 0x02, 0x8a, 0x40, 0x0e];
const CALL_CODE: [u8; 5] = [CODE[0], CODE[1], CODE[2], CODE[3], CODE[4]];

static NONE: [u8; 16] = [0xff; 16];
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

extern "system" fn third(list: usize, which: u32) -> *const u8 {
    // SAFETY: `ORIGINAL` is the title's own function, stored before the call
    // was made to come here, and gets its own arguments.
    let original: extern "system" fn(usize, u32) -> *const u8 =
        unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let there = original(list, which);
    if there.is_null() { NONE.as_ptr() } else { there }
}

/// `LARP_KIND_LOOKUP_GUARD`, on unless it is `0`: places the guard in the
/// mapped image, said in the log.
///
/// # Safety
/// `base` is the mapped title image of hash `hash`, and no title code runs
/// yet.
pub unsafe fn kind_lookup_guard_unless_off(hash: &str, base: usize) {
    if !crate::crash::default_on(std::env::var("LARP_KIND_LOOKUP_GUARD").ok().as_deref()) {
        tracing::info!("type search guard off (LARP_KIND_LOOKUP_GUARD)");
        return;
    }
    if hash != TITLE_HASH {
        return;
    }
    // SAFETY: forwarded from this function's contract.
    match unsafe { place(base) } {
        Ok(()) => tracing::info!("type search guard on (LARP_KIND_LOOKUP_GUARD=0 turns it off)"),
        Err(why) => tracing::warn!("type search guard: left out: {why}"),
    }
}

/// # Safety
/// As [`kind_lookup_guard_unless_off`]; the bytes at the site are compared.
unsafe fn place(base: usize) -> Result<(), String> {
    if base.checked_add(CALL).and_then(read) != Some(CODE) {
        return Err("not the code expected".into());
    }
    ORIGINAL.store(base + THIRD, Ordering::Release);
    // SAFETY: a direct call in mapped code whose bytes were just compared;
    // `third` has the signature of the function called and is never freed.
    unsafe { crate::call_site(base + CALL, &CALL_CODE, third as *const () as usize) }.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "system" fn found(list: usize, which: u32) -> *const u8 {
        if which == 7 { list as *const u8 } else { std::ptr::null() }
    }

    #[test]
    fn no_answer_is_an_entry_of_no_type_and_an_answer_stays() {
        ORIGINAL.store(found as *const () as usize, Ordering::Release);
        let entry = [3u8; 16];
        let at = entry.as_ptr() as usize;
        assert_eq!(third(at, 7), entry.as_ptr());
        // SAFETY: both have sixteen bytes.
        assert_eq!(unsafe { [*third(at, 7).add(0xe), *third(at, 8).add(0xe)] }, [3, 0xff]);
    }

    #[test]
    fn the_call_expected_is_the_one_to_the_third_table() {
        let to = i32::from_le_bytes([CODE[1], CODE[2], CODE[3], CODE[4]]);
        assert_eq!(CALL + 5 + to as usize, THIRD);
    }

    #[test]
    fn other_code_is_left_alone() {
        let image = vec![0x90u8; CALL + 16];
        // SAFETY: the site is inside the buffer; other code is never written.
        assert!(unsafe { place(image.as_ptr() as usize) }.is_err());
        assert!(image[CALL..].iter().all(|b| *b == 0x90));
    }
}
