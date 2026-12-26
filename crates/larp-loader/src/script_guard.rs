//! Recovery (on unless LARP_SCRIPT_GUARD=0) for two unchecked reads in the script interpreter of the
//! Series X 1.0.2.1 title (`LARP_SCRIPT_GUARD=1`).
//!
//! Both sit in code of the title's own that runs scripts, and both were
//! caught in user reports as an access violation of the same register
//! values every time:
//!
//! - `+0x3de5030`, the interpreter's "load a 32-bit value from the address on
//!   the script stack" (`mov edx, [rdx]`, then it stores `edx` back over the
//!   address). A script handed it a small address (`0x2c`: a field of a
//!   missing object) in two runs of one mini game. The guard reads such an
//!   address as 0, the value the script would have got from a null object.
//! - `+0x3eaf1f3`, a script command that looks a record up by number
//!   (`+0x1cd5210`) and indexes a table of 0x38-byte entries with the answer
//!   without testing for the lookup's "not found" (`0xffffffff`). The
//!   command has a "no record" result of its own (it clears its output first
//!   and writes nothing when the entry's pointer is null), so the guard
//!   ends the command there.
//!
//! What the script does with the empty answer afterwards is the title's own
//! code and has not been seen in a run. Each site is recovered a bounded
//! number of times, then the fault goes on to the ordinary crash report.
//! Anything that does not match the captured state to the byte is left alone.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, EXCEPTION_RECORD, ReadProcessMemory,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const TITLE_HASH: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// `mov edx, dword ptr [rdx]` and the jump that stores `edx` over the stack slot.
const LOAD_RVA: usize = 0x3de5030;
const LOAD_CODE: [u8; 7] = [0x8b, 0x12, 0xe9, 0xab, 0x2d, 0x00, 0x00];
const LOAD_RESUME: usize = LOAD_RVA + 2;
/// The addresses a null object's fields have (the page below this is never mapped).
const NULL_PAGE: u64 = 0x1_0000;

/// `mov rax, [rcx + rax + 0x30]; test rax, rax; je +7`.
const LOOKUP_RVA: usize = 0x3eaf1f3;
const LOOKUP_CODE: [u8; 10] = [0x48, 0x8b, 0x44, 0x01, 0x30, 0x48, 0x85, 0xc0, 0x74, 0x07];
/// The command's epilogue (`add rsp, 0x20`), where its "no record" path lands.
const LOOKUP_RESUME: usize = 0x3eaf204;
/// `0xffffffff * 0x38`: the offset of the entry "not found" turns into.
const LOOKUP_NOT_FOUND_OFFSET: u64 = 0xffff_ffff * 0x38;

/// How many times each site is recovered in a run.
const LIMIT: u32 = 64;
/// How many of those are written to the log.
const LOGGED: u32 = 4;

static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static LOAD_RECOVERED: AtomicU32 = AtomicU32::new(0);
static LOOKUP_RECOVERED: AtomicU32 = AtomicU32::new(0);

/// Enables the recovery for one mapped Series X 1.0.2.1 image. Call before
/// running title code, with the original title hash and the mapped base.
pub fn enable_script_guard(hash: &str, base: usize) -> bool {
    let enabled = hash == TITLE_HASH && matches_image(base);
    TITLE_BASE.store(if enabled { base } else { 0 }, Ordering::Relaxed);
    enabled
}


/// `LARP_SCRIPT_GUARD`, on unless it is `0`/`off`: enables recovery for the mapped image.
pub fn script_guard_unless_off(hash: &str, base: usize) {
    if !crate::crash::default_on(std::env::var("LARP_SCRIPT_GUARD").ok().as_deref()) {
        tracing::info!("script guard off (LARP_SCRIPT_GUARD)");
    } else if enable_script_guard(hash, base) {
        tracing::info!("script guard on (LARP_SCRIPT_GUARD=0 turns it off)");
    } else if hash == TITLE_HASH {
        tracing::warn!("script guard: not the code expected, left out");
    }
}

fn matches_image(base: usize) -> bool {
    base != 0
        && base.checked_add(LOAD_RVA).and_then(read) == Some(LOAD_CODE)
        && base.checked_add(LOOKUP_RVA).and_then(read) == Some(LOOKUP_CODE)
}

fn read<const N: usize>(address: usize) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    let mut copied = 0;
    // SAFETY: the OS checks the source range. The destination is a live N-byte array.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const _,
            bytes.as_mut_ptr().cast(),
            N,
            &mut copied,
        )
    };
    (ok != 0 && copied == N).then_some(bytes)
}

/// How many times each site was recovered so far: (loads, lookups).
#[allow(dead_code)]
pub fn recovered() -> (u32, u32) {
    (
        LOAD_RECOVERED.load(Ordering::Relaxed),
        LOOKUP_RECOVERED.load(Ordering::Relaxed),
    )
}

/// Takes one recovery out of a site's budget.
fn take(counter: &AtomicU32) -> Option<u32> {
    let n = counter.fetch_add(1, Ordering::Relaxed);
    if n < LIMIT {
        Some(n + 1)
    } else {
        counter.store(LIMIT, Ordering::Relaxed);
        None
    }
}

pub(crate) fn recover(fault: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    let base = TITLE_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return false;
    }
    recover_for(base, fault, ctx)
}

fn recover_for(base: usize, fault: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    // A read (`0`) of an unmapped address, by the exact instruction.
    if fault.ExceptionCode != EXCEPTION_ACCESS_VIOLATION
        || fault.ExceptionFlags != 0
        || fault.NumberParameters != 2
        || fault.ExceptionInformation[0] != 0
        || fault.ExceptionAddress as usize != ctx.Rip as usize
    {
        return false;
    }
    let at = fault.ExceptionInformation[1] as u64;
    if base.checked_add(LOAD_RVA) == Some(ctx.Rip as usize) {
        if ctx.Rdx != at || at >= NULL_PAGE || !matches_image(base) {
            return false;
        }
        let Some(n) = take(&LOAD_RECOVERED) else {
            return false;
        };
        note(
            n,
            &format!(
                "script guard: the interpreter's load at +{LOAD_RVA:#x} read address {at:#x} (a missing object): read as 0 ({n} of {LIMIT})"
            ),
        );
        ctx.Rdx = 0;
        ctx.Rip = (base + LOAD_RESUME) as u64;
        return true;
    }
    if base.checked_add(LOOKUP_RVA) == Some(ctx.Rip as usize) {
        // The entry of a lookup that found nothing, and the output the command cleared first.
        if ctx.Rax != LOOKUP_NOT_FOUND_OFFSET
            || ctx.Rcx.wrapping_add(ctx.Rax).wrapping_add(0x30) != at
            || read::<8>(ctx.Rsi as usize) != Some([0; 8])
            || !matches_image(base)
        {
            return false;
        }
        let Some(n) = take(&LOOKUP_RECOVERED) else {
            return false;
        };
        note(
            n,
            &format!(
                "script guard: the script command at +{LOOKUP_RVA:#x} found no record (number {:#x}) and indexed past its table: ended with no record ({n} of {LIMIT})",
                ctx.Rdx as u32
            ),
        );
        ctx.Rax = 0;
        ctx.Rip = (base + LOOKUP_RESUME) as u64;
        return true;
    }
    false
}

fn note(n: u32, text: &str) {
    if n <= LOGGED {
        crate::crash::log_crash(&format!("larp: {text}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake image holding the two instructions at their offsets.
    struct Image(Vec<u8>);
    impl Image {
        fn new() -> Image {
            let mut v = vec![0u8; LOOKUP_RESUME.max(LOOKUP_RVA + 16) + 8];
            // Only the bytes that matter sit at the offsets; the vector is the image from RVA 0.
            v[LOAD_RVA..LOAD_RVA + LOAD_CODE.len()].copy_from_slice(&LOAD_CODE);
            v[LOOKUP_RVA..LOOKUP_RVA + LOOKUP_CODE.len()].copy_from_slice(&LOOKUP_CODE);
            Image(v)
        }
        fn base(&self) -> usize {
            self.0.as_ptr() as usize
        }
    }

    fn fault(rip: usize, at: usize) -> EXCEPTION_RECORD {
        // SAFETY: integral fields and pointers.
        let mut f: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        f.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
        f.ExceptionAddress = rip as *mut _;
        f.NumberParameters = 2;
        f.ExceptionInformation[1] = at;
        f
    }

    fn context() -> CONTEXT {
        // SAFETY: integral fields.
        unsafe { std::mem::zeroed() }
    }

    #[test]
    fn should_recover_the_captured_null_load_when_every_check_matches() {
        let image = Image::new();
        let base = image.base();
        LOAD_RECOVERED.store(0, Ordering::Relaxed);
        let mut ctx = context();
        ctx.Rip = (base + LOAD_RVA) as u64;
        ctx.Rdx = 0x2c;
        let f = fault(base + LOAD_RVA, 0x2c);
        assert!(!recover_for(0, &f, &mut ctx), "no image");
        assert!(recover_for(base, &f, &mut ctx));
        assert_eq!(ctx.Rdx, 0);
        assert_eq!(ctx.Rip, (base + LOAD_RVA + 2) as u64);
        assert_eq!(LOAD_RECOVERED.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn should_refuse_a_load_that_is_not_the_captured_one() {
        let image = Image::new();
        let base = image.base();
        let mut ctx = context();
        ctx.Rip = (base + LOAD_RVA) as u64;
        ctx.Rdx = 0x2c;
        let good = fault(base + LOAD_RVA, 0x2c);
        // A write, a wide address, an address that is not the register's, other exception
        // flags, another instruction pointer: all go on to the crash report.
        let mut write = fault(base + LOAD_RVA, 0x2c);
        write.ExceptionInformation[0] = 1;
        assert!(!recover_for(base, &write, &mut ctx));
        let wide = fault(base + LOAD_RVA, 0x10_0000);
        ctx.Rdx = 0x10_0000;
        assert!(!recover_for(base, &wide, &mut ctx));
        ctx.Rdx = 0x30;
        assert!(!recover_for(base, &good, &mut ctx));
        ctx.Rdx = 0x2c;
        let mut flagged = fault(base + LOAD_RVA, 0x2c);
        flagged.ExceptionFlags = 1;
        assert!(!recover_for(base, &flagged, &mut ctx));
        let mut elsewhere = fault(base + LOAD_RVA + 1, 0x2c);
        ctx.Rip = (base + LOAD_RVA + 1) as u64;
        assert!(!recover_for(base, &elsewhere, &mut ctx));
        elsewhere.ExceptionAddress = (base + LOAD_RVA) as *mut _;
        assert!(!recover_for(base, &elsewhere, &mut ctx));
        // A changed instruction in the image.
        let mut changed = Image::new();
        changed.0[LOAD_RVA] ^= 1;
        ctx.Rip = (changed.base() + LOAD_RVA) as u64;
        assert!(!recover_for(
            changed.base(),
            &fault(changed.base() + LOAD_RVA, 0x2c),
            &mut ctx
        ));
        assert_eq!(ctx.Rdx, 0x2c);
    }

    #[test]
    fn should_end_the_lookup_command_with_no_record_when_the_index_is_not_found() {
        let image = Image::new();
        let base = image.base();
        LOOKUP_RECOVERED.store(0, Ordering::Relaxed);
        let output = [0u64; 1];
        let table = 0x45_a949_2b38usize;
        let mut ctx = context();
        ctx.Rip = (base + LOOKUP_RVA) as u64;
        ctx.Rax = LOOKUP_NOT_FOUND_OFFSET;
        ctx.Rcx = table as u64;
        ctx.Rsi = output.as_ptr() as u64;
        ctx.Rdx = 0xa8;
        let at = table
            .wrapping_add(LOOKUP_NOT_FOUND_OFFSET as usize)
            .wrapping_add(0x30);
        let f = fault(base + LOOKUP_RVA, at);
        assert!(recover_for(base, &f, &mut ctx));
        assert_eq!(ctx.Rax, 0);
        assert_eq!(ctx.Rip, (base + LOOKUP_RESUME) as u64);
        assert_eq!(recovered().1, 1);
    }

    #[test]
    fn should_refuse_a_lookup_that_is_not_the_captured_one() {
        let image = Image::new();
        let base = image.base();
        let mut output = [0u64; 1];
        let table = 0x45_a949_2b38usize;
        let at = table
            .wrapping_add(LOOKUP_NOT_FOUND_OFFSET as usize)
            .wrapping_add(0x30);
        let make = |output: &[u64; 1]| {
            let mut ctx = context();
            ctx.Rip = (base + LOOKUP_RVA) as u64;
            ctx.Rax = LOOKUP_NOT_FOUND_OFFSET;
            ctx.Rcx = table as u64;
            ctx.Rsi = output.as_ptr() as u64;
            ctx
        };
        let f = fault(base + LOOKUP_RVA, at);
        // Another index than "not found": the table's own bounds, not ours to cover.
        let mut ctx = make(&output);
        ctx.Rax = 0x38 * 5;
        assert!(!recover_for(base, &f, &mut ctx));
        // A fault address that is not the entry's.
        let mut ctx = make(&output);
        assert!(!recover_for(
            base,
            &fault(base + LOOKUP_RVA, at + 8),
            &mut ctx
        ));
        // An output the command had not cleared.
        output[0] = 1;
        let mut ctx = make(&output);
        assert!(!recover_for(base, &f, &mut ctx));
        // An output that cannot be read.
        output[0] = 0;
        let mut ctx = make(&output);
        ctx.Rsi = 8;
        assert!(!recover_for(base, &f, &mut ctx));
    }

    #[test]
    fn should_stop_recovering_after_the_limit_so_a_loop_still_ends() {
        let counter = AtomicU32::new(0);
        for n in 1..=LIMIT {
            assert_eq!(take(&counter), Some(n));
        }
        assert_eq!(take(&counter), None);
        assert_eq!(take(&counter), None);
        assert_eq!(counter.load(Ordering::Relaxed), LIMIT);
    }

    #[test]
    fn should_only_enable_for_the_known_title_image() {
        let image = Image::new();
        let base = image.base();
        assert!(!enable_script_guard("other image", base));
        assert!(!enable_script_guard(TITLE_HASH, 0));
        assert!(!enable_script_guard(TITLE_HASH, usize::MAX));
        assert!(enable_script_guard(TITLE_HASH, base));
        assert!(!enable_script_guard(TITLE_HASH, 0));
        assert_eq!(TITLE_BASE.load(Ordering::Relaxed), 0);
    }
}
