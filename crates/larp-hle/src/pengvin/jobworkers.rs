//! `LARP_JOB_IDLE_FIRST` (off by default; `1`/`on` turns it on, all GPUs
//! only): a job worker of the title says it is idle before it looks at its
//! queues for the last time, not between them. Ported from PengVIn
//! (`job_workers.rs`, GPL-3.0-or-later, see NOTICE.md).
//!
//! Before it sleeps a worker (`+0x221c381`) looks at the pool's linked queue,
//! then marks itself idle, then looks at its own queue. Whoever queues a job
//! wakes only workers marked idle: a job put in the linked queue between the
//! first look and the mark wakes nobody and waits for the next wake-up. With
//! the mark first, either the worker sees the job or the queuer sees the idle
//! worker. A job found in either queue goes on where one of the worker's own
//! queue did, which marks it busy again.

use super::Site;
use crate::patched::Patched;

const SWITCH: &str = "LARP_JOB_IDLE_FIRST";

/// ```text
/// 00  mov rcx, [rdi+30h]; test rcx, rcx; je 17
/// 09  call pop; test rax, rax; jne <run it>
/// 17  xor eax, eax; xchg [rsi+10h], eax        ; idle
/// 1c  mov rcx, rdi; call pop; test rax, rax; je <sleep>
/// 29  mov rbx, rax; mov dword [rsi+10h], 1     ; busy
/// ```
const LAST_LOOK: Site = Site {
    at: 0x221_c381,
    what: "a job worker's last look at its queues",
    bytes: &[
        0x48, 0x8b, 0x4f, 0x30, 0x48, 0x85, 0xc9, 0x74, 0x0e, 0xe8, 0x61, 0x16, 0xb8, 0x02, 0x48,
        0x85, 0xc0, 0x0f, 0x85, 0xd2, 0xfe, 0xff, 0xff, 0x31, 0xc0, 0x87, 0x46, 0x10, 0x48, 0x89,
        0xf9, 0xe8, 0x4b, 0x16, 0xb8, 0x02, 0x48, 0x85, 0xc0, 0x74, 0x0f, 0x48, 0x89, 0xc3, 0xc7,
        0x46, 0x10, 0x01, 0x00, 0x00, 0x00,
    ],
};

/// The first 28 bytes with the mark first and the linked queue's job sent to 29.
const IDLE_FIRST: [u8; 28] = [
    0x31, 0xc0, 0x87, 0x46, 0x10, 0x48, 0x8b, 0x4f, 0x30, 0x48, 0x85, 0xc9, 0x74, 0x0e, 0xe8, 0x5c,
    0x16, 0xb8, 0x02, 0x48, 0x85, 0xc0, 0x0f, 0x85, 0x0d, 0x00, 0x00, 0x00,
];

/// What [`install`] writes over.
pub(crate) fn patched() -> Vec<Patched> {
    vec![LAST_LOOK.first(IDLE_FIRST.len())]
}

/// # Safety
/// The image of `size` bytes at `base` is the supported title build, stays
/// mapped, and no title thread runs yet.
pub(crate) unsafe fn install(base: usize, size: usize) {
    if !super::on_if_asked(crate::pengvin::env_var(SWITCH).as_deref()) {
        tracing::info!("job workers ({SWITCH}): off, the title's order");
        return;
    }
    // SAFETY: the caller's.
    let bad = unsafe { super::differing(base, size, &[&LAST_LOOK]) };
    if !bad.is_empty() {
        tracing::warn!(
            "job workers ({SWITCH}): left as they are, the title's bytes differ: {}",
            bad.join("; ")
        );
        return;
    }
    let old = &LAST_LOOK.bytes[..IDLE_FIRST.len()];
    // SAFETY: whole instructions, as many bytes, compared above; nothing runs the title yet.
    match unsafe { larp_loader::patch(base + LAST_LOOK.at, old, &IDLE_FIRST) } {
        Ok(()) => tracing::info!("job workers ({SWITCH}): idle before their last look"),
        Err(e) => tracing::warn!("job workers ({SWITCH}): left as they are: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(code: &[u8], field: usize) -> usize {
        let rel = i32::from_le_bytes(code[field..field + 4].try_into().unwrap());
        (LAST_LOOK.at + field + 4).wrapping_add_signed(rel as isize)
    }

    #[test]
    fn should_only_change_the_order() {
        let was = LAST_LOOK.bytes;
        // The mark, then the look at the linked queue.
        assert_eq!(IDLE_FIRST[..5], was[0x17..0x1c]);
        assert_eq!(IDLE_FIRST[5..0xf], was[..0xa]);
        assert_eq!(IDLE_FIRST[0x13..0x18], was[0xe..0x13]);
    }

    #[test]
    fn should_call_the_same_pop_from_five_bytes_on() {
        assert_eq!(target(&IDLE_FIRST, 0xf), target(LAST_LOOK.bytes, 0xa));
        assert_eq!(target(&IDLE_FIRST, 0xf), target(LAST_LOOK.bytes, 0x20));
        assert_eq!(target(&IDLE_FIRST, 0xf), 0x4d9_d9f0);
    }

    #[test]
    fn should_send_a_found_job_where_the_worker_is_marked_busy() {
        assert_eq!(target(&IDLE_FIRST, 0x18), LAST_LOOK.at + 0x29);
        assert_eq!(LAST_LOOK.bytes[0x29..0x2c], [0x48, 0x89, 0xc3]);
        // No linked queue: on to the worker's own.
        assert_eq!(0xe + IDLE_FIRST[0xd] as usize, IDLE_FIRST.len());
    }
}
