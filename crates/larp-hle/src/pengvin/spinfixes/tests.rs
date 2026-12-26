use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
};

use super::frameheap::{align_down, align_up, bump, lcm, named};
use super::*;

/// Memory of ours that code may run in, zeroed.
struct Room(usize);

impl Room {
    fn new(len: usize) -> Self {
        let kind = MEM_COMMIT | MEM_RESERVE;
        // SAFETY: a fresh allocation.
        let at = unsafe { VirtualAlloc(std::ptr::null(), len, kind, PAGE_EXECUTE_READWRITE) };
        assert!(!at.is_null());
        Self(at as usize)
    }

    fn put(&self, at: usize, bytes: &[u8]) {
        // SAFETY: inside the allocation, by the tests; nothing runs it yet.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), (self.0 + at) as *mut u8, bytes.len())
        };
    }

    fn get(&self, at: usize, len: usize) -> Vec<u8> {
        // SAFETY: inside the allocation, by the tests.
        unsafe { std::slice::from_raw_parts((self.0 + at) as *const u8, len) }.to_vec()
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        // SAFETY: our allocation, whose code no thread runs any more.
        unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
    }
}

const FLAG: usize = 0x1000;

/// The lock's stub with its three ways out: 1 the wait, 2 taken.
fn lock(on: bool) -> Room {
    let room = Room::new(0x2000);
    let to = Named {
        slow: room.0 + 0x200,
        taken: room.0 + 0x210,
        pause: room.0 + 0x220,
        flag: room.0 + FLAG,
    };
    room.put(0, &lock_stub(room.0, to));
    room.put(0x200, &[0xb8, 1, 0, 0, 0, 0xc3]); // mov eax, 1; ret
    room.put(0x210, &[0xb8, 2, 0, 0, 0, 0xc3]);
    room.put(0x220, PAUSE.bytes);
    room.put(FLAG, &[u8::from(on)]);
    room
}

/// Runs the stub as the lock does: the way it left by, and the turns left.
fn spin(stub: &Room, lock: &AtomicU64, want: u64, turns: u32) -> (u64, u32) {
    let (way, left): (u64, u64);
    // SAFETY: the stub touches rax, r14, ebp, the flags and the lock, and leaves by a jump to
    // code that returns here; rbp is put back.
    unsafe {
        std::arch::asm!(
            "push rbp",
            "mov ebp, ecx",
            "call rdx",
            "mov rcx, rbp",
            "pop rbp",
            in("rdx") stub.0,
            inout("rcx") u64::from(turns) => left,
            in("rsi") lock.as_ptr(),
            in("r15") want,
            out("rax") way,
            out("r14") _,
        );
    }
    (way, left as u32)
}

const HELD: u64 = 9 << 32 | 1;
const WANT: u64 = 7 << 32 | 1;

#[test]
fn should_take_a_free_lock_at_once() {
    for on in [false, true] {
        let lock_word = AtomicU64::new(FREE);
        assert_eq!(
            spin(&lock(on), &lock_word, WANT, 1000),
            (2, 1000),
            "on {on}"
        );
        assert_eq!(lock_word.load(Ordering::Relaxed), WANT);
    }
}

#[test]
fn should_go_to_the_title_s_wait_when_the_turns_run_out() {
    for on in [false, true] {
        let stub = lock(on);
        let lock_word = AtomicU64::new(HELD);
        for turns in [0, 1, 1000, SPIN_CAP, 100_000] {
            assert_eq!(
                spin(&stub, &lock_word, WANT, turns),
                (1, 0),
                "on {on}, {turns} turns"
            );
            assert_eq!(lock_word.load(Ordering::Relaxed), HELD);
        }
    }
}

#[test]
fn should_let_one_thread_at_a_time_in() {
    for on in [false, true] {
        let stub = Arc::new(lock(on));
        let lock_word = Arc::new(AtomicU64::new(FREE));
        let count = Arc::new(AtomicU64::new(0));
        let threads: Vec<_> = (1..=4u64)
            .map(|id| {
                let (stub, lock_word, count) = (stub.clone(), lock_word.clone(), count.clone());
                std::thread::spawn(move || {
                    for _ in 0..5000 {
                        while spin(&stub, &lock_word, id << 32 | 1, 1000).0 != 2 {
                            std::thread::yield_now();
                        }
                        // Not one step on purpose: two threads inside would lose some.
                        let seen = count.load(Ordering::Relaxed);
                        count.store(seen + 1, Ordering::Relaxed);
                        lock_word.store(FREE, Ordering::Release);
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(count.load(Ordering::Relaxed), 20_000, "on {on}");
    }
}

#[test]
fn should_replace_the_spin_phase_the_title_has() {
    let spin = SPIN.bytes;
    assert_eq!(SPIN.at + spin.len(), SLOW.at);
    // je slow, je taken, call pause, jne spin.
    assert_eq!(SPIN.at + 4 + spin[3] as usize, SLOW.at);
    assert_eq!(SPIN.at + 24 + spin[23] as usize, TAKEN.at);
    let call = i32::from_le_bytes(spin[25..29].try_into().unwrap());
    assert_eq!((SPIN.at + 29).wrapping_add_signed(call as isize), PAUSE.at);
    assert_eq!(33 + spin[32] as i8 as isize, 14);
}

/// A 2048-slot queue as the title lays it out: the pop's position at +4, the
/// slots' sequences from +8 and their items from +0x2008.
struct Queue(Box<[u64]>);

impl Queue {
    fn new() -> Self {
        let queue = Self(vec![0u64; 0x2008 / 8 + 2048].into_boxed_slice());
        for i in 0..2048 {
            queue.word(8 + i * 4).store(i as u32, Ordering::Relaxed);
        }
        queue
    }

    fn word(&self, at: usize) -> &AtomicU32 {
        // SAFETY: inside the queue, on four bytes.
        unsafe { AtomicU32::from_ptr((self.0.as_ptr() as *mut u8).add(at).cast()) }
    }

    fn push(&self, position: u32, item: u64) {
        let i = (position & 0x7ff) as usize;
        let items = self.0[0x2008 / 8..].as_ptr();
        // SAFETY: an item of the queue, which no pop reads before its sequence says so.
        unsafe { AtomicU64::from_ptr(items.add(i).cast_mut()) }.store(item, Ordering::Relaxed);
        self.word(8 + i * 4).store(position + 1, Ordering::Release);
    }

    fn pop(&self, code: &Room) -> u64 {
        // SAFETY: the pop, over a queue laid out as the title's.
        let pop = unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> u64>(code.0) };
        pop(self.0.as_ptr() as usize)
    }
}

fn pop(on: bool) -> Room {
    let room = Room::new(0x2000);
    room.put(0, &pop_stub(room.0, room.0 + FLAG));
    room.put(FLAG, &[u8::from(on)]);
    room
}

#[test]
fn should_pop_what_the_title_s_pop_does() {
    let title = Room::new(0x1000);
    title.put(0, POP.bytes);
    for on in [false, true] {
        let ours = pop(on);
        let (a, b) = (Queue::new(), Queue::new());
        assert_eq!((a.pop(&title), b.pop(&ours)), (0, 0), "empty");
        let mut position = 0;
        for round in 0..3000u64 {
            for _ in 0..round % 5 {
                a.push(position, round * 31 + 1);
                b.push(position, round * 31 + 1);
                position += 1;
            }
            for _ in 0..round % 3 + 1 {
                assert_eq!(a.pop(&title), b.pop(&ours), "on {on}, round {round}");
            }
        }
        assert_eq!(
            a.word(4).load(Ordering::Relaxed),
            b.word(4).load(Ordering::Relaxed)
        );
    }
}

#[test]
fn should_pop_every_item_once_from_many_threads() {
    for on in [false, true] {
        let (code, queue) = (Arc::new(pop(on)), Arc::new(Queue::new()));
        for position in 0..2000 {
            queue.push(position, u64::from(position) + 1);
        }
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (code, queue) = (code.clone(), queue.clone());
                std::thread::spawn(move || {
                    std::iter::from_fn(|| Some(queue.pop(&code)).filter(|&i| i != 0))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all: Vec<u64> = threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect();
        all.sort_unstable();
        assert_eq!(all, (1..=2000).collect::<Vec<_>>(), "on {on}");
    }
}

#[test]
fn should_change_only_where_the_pop_s_retries_go() {
    let title = POP.bytes;
    assert_eq!(POP_PAUSED[..0x27], title[..0x27]);
    assert_eq!(POP_PAUSED[0x28..0x3c], title[0x28..0x3c]);
    let to = |code: &[u8], at: usize| (at as isize + 2 + code[at + 1] as i8 as isize) as usize;
    assert_eq!((to(title, 0x26), to(&POP_PAUSED, 0x26)), (0x03, 0x42));
    assert_eq!((to(&POP_PAUSED, 0x1a), to(&POP_PAUSED, 0x3c)), (0x3c, 0x46));
    assert_eq!((to(&POP_PAUSED, 0x40), to(&POP_PAUSED, 0x44)), (0x00, 0x03));
    // The jump to ours ends with an instruction: mov eax, [rcx+4]; mov r8d, eax; mov edx, eax.
    assert_eq!(
        title[..POP_HEAD],
        [0x8b, 0x41, 0x04, 0x41, 0x89, 0xc0, 0x89, 0xc2]
    );
}

#[test]
fn should_find_the_title_s_alignment_without_a_division() {
    fn gcd(a: u64, b: u64) -> u64 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let aligns = [
        1u64,
        2,
        4,
        8,
        16,
        0x20,
        0x30,
        0x40,
        0x60,
        0x80,
        0xc0,
        0x100,
        0x1000,
        3,
        5,
        7,
        12,
        1 << 40,
        1 << 57,
    ];
    for class in aligns {
        for caller in aligns {
            // One that wraps to zero goes to the title's function, which divides by it.
            let want = Some(class.wrapping_mul(caller) / gcd(class, caller)).filter(|&l| l != 0);
            assert_eq!(lcm(class, caller), want, "{class:#x} {caller:#x}");
        }
        assert_eq!((lcm(class, 0), lcm(0, class)), (None, None));
    }
}

/// The title's two alignment leaves, as they are at `+0x55b0890` and `+0x55b0c00`.
#[test]
fn should_align_as_the_title_s_leaves() {
    let leaves = Room::new(0x1000);
    leaves.put(
        0,
        &[
            0x49, 0x89, 0xd1, 0x31, 0xd2, 0x49, 0x01, 0xc9, 0x4c, 0x89, 0xc8, 0x49, 0xf7, 0xf0,
            0x48, 0x85, 0xd2, 0x75, 0x04, 0x48, 0x89, 0xc8, 0xc3, 0x4b, 0x8d, 0x44, 0x08, 0xff,
            0x31, 0xd2, 0x49, 0x8d, 0x4c, 0x08, 0xff, 0x49, 0xf7, 0xf0, 0x48, 0x29, 0xd1, 0x48,
            0x89, 0xc8, 0xc3,
        ],
    );
    leaves.put(
        0x40,
        &[
            0x48, 0x8d, 0x04, 0x0a, 0x31, 0xd2, 0x49, 0xf7, 0xf0, 0x48, 0x29, 0xd1, 0x48, 0x89,
            0xc8, 0xc3,
        ],
    );
    type Leaf = extern "system" fn(u64, u64, u64) -> u64;
    // SAFETY: the two leaves above: (offset, delta, alignment) -> offset.
    let [up, down] =
        [0, 0x40].map(|at| unsafe { std::mem::transmute::<usize, Leaf>(leaves.0 + at) });
    for align in [1u64, 0x10, 0x30, 0x60, 0x100, 7] {
        for off in (0..5000u64).step_by(37) {
            for delta in [0u64, 0x10, 0x18, 0x7fff_0040, u64::MAX - 0x20] {
                assert_eq!(align_up(off, delta, align), up(off, delta, align));
                assert_eq!(align_down(off, delta, align), down(off, delta, align));
            }
        }
    }
}

#[test]
fn should_take_from_both_ends_until_they_meet() {
    let state = AtomicU64::new(0x1000 << 32);
    assert_eq!(bump(&state, 0x10, false, 0, 0x10), Some(0));
    assert_eq!(bump(&state, 0x10, false, 0, 0x100), Some(0x100));
    assert_eq!(bump(&state, 0x40, true, 0, 0x10), Some(0xf80));
    let word = 0xf80 << 32 | 0x110;
    assert_eq!(state.load(Ordering::Relaxed), word);
    for (size, align) in [(0x2000, 0x10), (i32::MAX as u32, 1), (u32::MAX, 1), (1, 0)] {
        for down in [false, true] {
            assert_eq!(
                bump(&state, size, down, 0, align),
                None,
                "{size:#x} {align} {down}"
            );
        }
    }
    // Aligned below zero.
    assert_eq!(bump(&AtomicU64::new(0x80 << 32), 0, true, 1, 0x100), None);
    assert_eq!(
        state.load(Ordering::Relaxed),
        word,
        "a refusal writes nothing"
    );
    let far = AtomicU64::new(0x7fff_ff00 << 32 | 0x7fff_fe00);
    assert_eq!(bump(&far, 0x200, false, 0, 0x10), None);
    assert_eq!(bump(&far, 0x200, true, 0, 0x10), None);
    assert_eq!(bump(&far, 0x100, false, 0, 0x10), Some(0x7fff_fe00));
}

#[test]
fn should_never_hand_a_byte_out_twice() {
    let state = Arc::new(AtomicU64::new(0x10_0000 << 32));
    let threads: Vec<_> = (0..4)
        .map(|n| {
            let state = state.clone();
            std::thread::spawn(move || {
                (0..2000)
                    .filter_map(|_| bump(&state, 0x30, n % 2 == 1, 0, 0x10))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut all: Vec<_> = threads
        .into_iter()
        .flat_map(|t| t.join().unwrap())
        .collect();
    all.sort_unstable();
    assert_eq!(all.len(), 8000);
    assert!(all.windows(2).all(|pair| pair[0] + 0x30 <= pair[1]));
}

#[test]
fn should_read_the_tables_the_allocator_names() {
    let tables = [0x620_85c0, 0x77a_e2a0, 0x77a_e310, 0x77a_e1d0, 0x77a_e340];
    assert_eq!(TABLES.each_ref().map(named), tables);
}

#[test]
fn should_place_nothing_unless_asked() {
    assert_eq!(parse(None), None);
    assert_eq!(parse(Some("0")), None);
    assert_eq!(parse(Some("what")), None);
    assert_eq!(parse(Some("1")), Some(Start::On));
    assert_eq!(parse(Some(" live ")), Some(Start::Asleep));
}

#[test]
fn should_leave_a_site_that_differs_and_write_only_its_own_bytes() {
    let image = Room::new(POP.at + 0x100);
    image.put(POP.at, POP.bytes);
    image.put(SPIN.at, SPIN.bytes);
    let (base, size) = (image.0, POP.at + 0x100);
    let ours = block(base).unwrap();
    // SAFETY: a room of ours laid out as the image, which nothing runs.
    let lock = unsafe {
        redirect(
            base,
            size,
            &[&SPIN, &SLOW],
            SPIN.bytes.len(),
            ours + LOCK_AT,
        )
    };
    assert!(lock.unwrap_err().contains("the lock's wait"));
    assert_eq!(image.get(SPIN.at, SPIN.bytes.len()), SPIN.bytes);
    // SAFETY: as above.
    unsafe { redirect(base, size, &[&POP], POP_HEAD, ours + POP_AT) }.unwrap();
    assert_eq!(
        image.get(POP.at + POP_HEAD, 80 - POP_HEAD),
        POP.bytes[POP_HEAD..]
    );
    // The patched entry pops through our block, asleep and on.
    let entry = std::mem::ManuallyDrop::new(Room(base + POP.at));
    let queue = Queue::new();
    queue.push(0, 41);
    queue.push(1, 42);
    assert_eq!(queue.pop(&entry), 41);
    // SAFETY: the flag of the block just made.
    unsafe { AtomicU32::from_ptr((ours + PAGE) as *mut u32) }.store(1, Ordering::Relaxed);
    assert_eq!((queue.pop(&entry), queue.pop(&entry)), (42, 0));
    // SAFETY: as above.
    assert!(
        unsafe { redirect(base, size, &[&POP], POP_HEAD, ours) }.is_err(),
        "never twice"
    );
}
