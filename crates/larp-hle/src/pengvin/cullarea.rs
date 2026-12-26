//! `LARP_CULL_AREA_F64` (off by default; `1`/`on` turns it on, all GPUs
//! only): the area in which the title draws nearby things at full detail
//! keeps still while the camera does. Ported from PengVIn (`cull_area.rs`,
//! GPL-3.0-or-later, see NOTICE.md).
//!
//! Each frame the build of the title's cull view (`+0xa1c600`) asks
//! `+0x55ca220` for the points of the viewport's corners at depth 0 and at
//! depth 1. That function multiplies three matrices of the view slot (camera
//! at `+0x40`, projection at `+0x80`, viewport at `+0x200`; row vectors) and
//! inverts the product in f32 with reciprocal estimates. The far plane is some
//! 10,000 units out with the near one at 0.05, so rounding moves each far
//! corner by hundreds of units from frame to frame (PengVIn measured a median
//! of 200, up to 850) with the camera still, and plants at the area's edge drop
//! out for single frames.
//!
//! The build's eight calls go to [`corner`]: the title's function, then the
//! far point again from the same matrices in f64. The near point is the
//! title's, and so is every other caller's answer.

use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::{Acquire, Release};

use super::Site;
use crate::patched::Patched;

const SWITCH: &str = "LARP_CULL_AREA_F64";

/// The function up to its loads of the camera and the projection from the slot.
const CORNER: Site = Site {
    at: 0x55c_a220,
    what: "the cull view's corner function",
    bytes: &[
        0x48, 0x81, 0xec, 0x88, 0x00, 0x00, 0x00, 0xc5, 0x78, 0x29, 0x6c, 0x24, 0x70, 0xc5, 0x78,
        0x29, 0x64, 0x24, 0x60, 0xc5, 0x78, 0x29, 0x5c, 0x24, 0x50, 0xc5, 0x78, 0x29, 0x54, 0x24,
        0x40, 0xc5, 0x78, 0x29, 0x4c, 0x24, 0x30, 0xc5, 0x78, 0x29, 0x44, 0x24, 0x20, 0xc5, 0xf8,
        0x29, 0x7c, 0x24, 0x10, 0xc5, 0xf8, 0x29, 0x34, 0x24, 0xc5, 0xf8, 0x28, 0xa9, 0x90, 0x00,
        0x00, 0x00, 0xc4, 0xe2, 0x79, 0x18, 0x41, 0x44, 0xc5, 0x78, 0x28, 0x81, 0xb0, 0x00, 0x00,
        0x00, 0xc4, 0x62, 0x79, 0x18, 0x49, 0x4c, 0xc5, 0xf8, 0x28, 0xb1, 0x80, 0x00, 0x00, 0x00,
        0xc4, 0xe2, 0x79, 0x18, 0x59, 0x40, 0xc5, 0xf8, 0x28, 0xb9, 0xa0, 0x00, 0x00, 0x00,
    ],
};

/// The build's calls: four for the area of five points, four for the one of eight.
const CALLS: [(usize, [u8; 5]); 8] = [
    (0xa1_c6c9, [0xe8, 0x52, 0xdb, 0xba, 0x04]),
    (0xa1_c6e6, [0xe8, 0x35, 0xdb, 0xba, 0x04]),
    (0xa1_c703, [0xe8, 0x18, 0xdb, 0xba, 0x04]),
    (0xa1_c720, [0xe8, 0xfb, 0xda, 0xba, 0x04]),
    (0xa1_c8ab, [0xe8, 0x70, 0xd9, 0xba, 0x04]),
    (0xa1_c8cd, [0xe8, 0x4e, 0xd9, 0xba, 0x04]),
    (0xa1_c8ef, [0xe8, 0x2c, 0xd9, 0xba, 0x04]),
    (0xa1_c914, [0xe8, 0x07, 0xd9, 0xba, 0x04]),
];

/// Where the slot keeps its matrices.
const CAMERA: usize = 0x40;
const PROJECTION: usize = 0x80;
const VIEWPORT: usize = 0x200;

/// `(slot, x and y in the viewport, the point at depth 0, the point at depth 1)`.
type Corner = unsafe extern "system" fn(*const u8, f32, f32, *mut [f32; 4], *mut [f32; 4]);

static TITLES: AtomicUsize = AtomicUsize::new(0);

type Matrix = [[f64; 4]; 4];

fn widened(m: &[f32; 16]) -> Matrix {
    std::array::from_fn(|r| std::array::from_fn(|c| f64::from(m[r * 4 + c])))
}

fn product(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| a[r][k] * b[k][c]).sum()))
}

/// Gauss-Jordan with partial pivoting; `None` for a matrix with no inverse.
fn inverse(m: &Matrix) -> Option<Matrix> {
    let mut a = *m;
    let mut inv: Matrix = std::array::from_fn(|r| std::array::from_fn(|c| f64::from(r == c)));
    for col in 0..4 {
        let pivot = (col..4).max_by(|&x, &y| a[x][col].abs().total_cmp(&a[y][col].abs()))?;
        a.swap(pivot, col);
        inv.swap(pivot, col);
        let d = a[col][col];
        if d == 0.0 || !d.is_finite() {
            return None;
        }
        for c in 0..4 {
            a[col][c] /= d;
            inv[col][c] /= d;
        }
        for r in (0..4).filter(|&r| r != col) {
            let k = a[r][col];
            for c in 0..4 {
                a[r][c] -= k * a[col][c];
                inv[r][c] -= k * inv[col][c];
            }
        }
    }
    Some(inv)
}

/// The world point seen at `(x, y)` of the viewport at depth 1, `w` 1 as the
/// title's function gives it.
fn far_point(
    camera: &[f32; 16],
    projection: &[f32; 16],
    viewport: &[f32; 16],
    x: f32,
    y: f32,
) -> Option<[f32; 4]> {
    let seen = product(&widened(camera), &widened(projection));
    let back = inverse(&product(&seen, &widened(viewport)))?;
    let at = [f64::from(x), f64::from(y), 1.0, 1.0];
    let h: [f64; 4] = std::array::from_fn(|c| (0..4).map(|k| at[k] * back[k][c]).sum());
    if h[3] == 0.0 || !h.iter().all(|v| v.is_finite()) {
        return None;
    }
    let point = [
        (h[0] / h[3]) as f32,
        (h[1] / h[3]) as f32,
        (h[2] / h[3]) as f32,
        1.0,
    ];
    point.iter().all(|v| v.is_finite()).then_some(point)
}

/// In place of the function at the build's calls.
///
/// # Safety
/// The function's own arguments: a view slot and two points to write.
unsafe extern "system" fn corner(
    slot: *const u8,
    x: f32,
    y: f32,
    near: *mut [f32; 4],
    far: *mut [f32; 4],
) {
    // SAFETY: the title's function, set before any call was aimed here, with its arguments.
    unsafe { std::mem::transmute::<usize, Corner>(TITLES.load(Acquire))(slot, x, y, near, far) };
    // SAFETY: the slot the function has just read these matrices from.
    let matrix = |at: usize| unsafe { slot.add(at).cast::<[f32; 16]>().read_unaligned() };
    let (camera, projection) = (matrix(CAMERA), matrix(PROJECTION));
    if let Some(point) = far_point(&camera, &projection, &matrix(VIEWPORT), x, y) {
        // SAFETY: the point the function has just written.
        unsafe { far.write_unaligned(point) };
    }
}

/// Aims `calls` at `hook`: all, or none (those written are put back).
///
/// # Safety
/// Each is a direct call in code mapped at `base` that `hook` may stand in for,
/// and no thread runs that code.
unsafe fn aim(base: usize, calls: &[(usize, [u8; 5])], hook: usize) -> Result<(), String> {
    for (n, (at, call)) in calls.iter().enumerate() {
        // SAFETY: the caller's; `call_site` compares the bytes.
        if let Err(e) = unsafe { larp_loader::call_site(base + at, call, hook) } {
            for (at, call) in &calls[..n] {
                // SAFETY: the five bytes written a moment ago.
                let now = unsafe { ((base + at) as *const [u8; 5]).read_unaligned() };
                // SAFETY: as above; the title's own call.
                let _ = unsafe { larp_loader::patch(base + at, &now, call) };
            }
            return Err(format!("+{at:#x}: {e}"));
        }
    }
    Ok(())
}

/// What [`install`] writes over.
pub(crate) fn patched() -> Vec<Patched> {
    CALLS.iter().map(|(at, call)| Patched::new(*at, call.len(), "a call of the cull view's corner function")).collect()
}

/// # Safety
/// The image of `size` bytes at `base` is the supported title build, stays
/// mapped for the rest of the process, and no title thread runs yet.
pub(crate) unsafe fn install(base: usize, size: usize) {
    if !super::on_unless_off(crate::pengvin::env_var(SWITCH).as_deref()) {
        return;
    }
    // SAFETY: the caller's.
    let bad = unsafe { super::differing(base, size, &[&CORNER]) };
    if !bad.is_empty() || CALLS.iter().any(|(at, _)| at + 5 > size) {
        tracing::warn!(
            "cull area ({SWITCH}): left to the title, its bytes differ: {}",
            bad.join("; ")
        );
        return;
    }
    TITLES.store(base + CORNER.at, Release);
    // SAFETY: calls of the function compared above, whose arguments `corner` has.
    match unsafe { aim(base, &CALLS, corner as *const () as usize) } {
        Ok(()) => tracing::info!("cull area ({SWITCH}): far corners in double precision"),
        Err(e) => tracing::warn!("cull area ({SWITCH}): left to the title: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A camera at `c` a quarter turn about z, the title's projection (no
    /// jitter) and its 416x240 cull viewport.
    fn view(c: [f32; 3]) -> ([f32; 16], [f32; 16], [f32; 16]) {
        let camera = [
            0.0, 1.0, 0.0, 0.0, //
            -1.0, 0.0, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            c[1], -c[0], -c[2], 1.0,
        ];
        let projection = [
            1.218_750_1,
            0.0,
            0.0,
            0.0,
            0.0,
            2.166_667,
            0.0,
            0.0,
            0.0,
            0.0,
            -1.000_005,
            -1.0,
            0.0,
            0.0,
            -0.050_000_25,
            0.0,
        ];
        let viewport = [
            208.0, 0.0, 0.0, 0.0, //
            0.0, -120.0, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            208.0, 120.0, 0.0, 1.0,
        ];
        (camera, projection, viewport)
    }

    #[test]
    fn should_put_the_far_corners_on_the_far_plane() {
        let c = [-3805.496_f32, -6096.4756, 2592.5566];
        let (camera, projection, viewport) = view(c);
        let p = |i: usize| f64::from(projection[i]);
        // Depth 1: (z p10 + p14) / (z p11) = 1.
        let z = p(14) / (p(11) - p(10));
        for (x, y, right, up) in [
            (0.0, 0.0, -1.0, 1.0),
            (416.0, 0.0, 1.0, 1.0),
            (416.0, 240.0, 1.0, -1.0),
            (0.0, 240.0, -1.0, -1.0),
        ] {
            let seen = [right * -z / p(0), up * -z / p(5), z];
            let want = [
                f64::from(c[0]) + seen[1],
                f64::from(c[1]) - seen[0],
                f64::from(c[2]) + seen[2],
            ];
            let got = far_point(&camera, &projection, &viewport, x, y).expect("invertible");
            for k in 0..3 {
                let off = (f64::from(got[k]) - want[k]).abs();
                assert!(off < 0.01, "({x}, {y}): {got:?} against {want:?}");
            }
            assert_eq!(got[3], 1.0);
        }
    }

    #[test]
    fn should_leave_the_title_s_point_for_a_view_with_no_inverse() {
        let (camera, mut projection, viewport) = view([0.0; 3]);
        projection[0] = 0.0;
        assert_eq!(far_point(&camera, &projection, &viewport, 0.0, 0.0), None);
    }

    #[test]
    fn should_aim_eight_calls_of_the_corner_function() {
        for (at, call) in CALLS {
            let rel = i32::from_le_bytes(call[1..].try_into().unwrap());
            assert_eq!(
                (at + 5).wrapping_add_signed(rel as isize),
                CORNER.at,
                "+{at:#x}"
            );
        }
    }

    #[test]
    fn should_put_the_calls_back_when_one_differs() {
        // Data of ours near this module, never run.
        let base = larp_loader::near_data(corner as *const () as usize, 64).unwrap();
        let call = [0xe8u8, 1, 2, 3, 4];
        // SAFETY: 64 bytes of ours.
        unsafe { (base as *mut [u8; 5]).write(call) };
        // SAFETY: bytes of ours that nothing runs; the second is no call.
        let done = unsafe { aim(base, &[(0, call), (16, call)], corner as *const () as usize) };
        assert!(done.is_err());
        // SAFETY: as above.
        assert_eq!(unsafe { (base as *const [u8; 5]).read() }, call);
    }
}
