//! After a device removal/loss, run the next start once with conservative
//! runtime-only settings (`LARP_SAFE_AFTER_LOSS`, default on unless `0`/`off`).
//!
//! Never alters `LARP_SOFT_RT*`, `LARP_RDNA1_AMBIENT*`, or shader-translation
//! switches so DXR 1.0 / GTX 16-series software RT and warm caches stay intact.
//! Ported from VIctory Bogdy (`safestart.rs`, GPL-3.0).

use std::path::Path;

/// Marker file stored inside the pipeline cache directory.
const NOTE: &str = "safe-next-start";
const SWITCH: &str = "LARP_SAFE_AFTER_LOSS";
/// `DXGI_ERROR_INVALID_CALL`.
const INVALID_CALL: u32 = 0x887A_0001;

/// Safe runtime-only switches applied for one start after a GPU loss.
/// All keys are in `pipeline/manifest.rs` `RUNTIME_ONLY`.
const SAFE: [(&str, &str); 6] = [
    ("LARP_SUBMIT_AHEAD", "0"),
    ("LARP_PRESENT_QUEUE", "0"),
    ("LARP_VRS", "off"),
    ("LARP_COPY_SLAB_REUSE", "0"),
    ("LARP_PLACE_MOVE", "0"),
    ("LARP_D3D12_DRED", "1"),
];

fn on() -> bool {
    !std::env::var(SWITCH).ok().as_deref().map(str::trim).is_some_and(|v| {
        v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no")
    })
}

/// Leaves a one-shot note for the next start. Best effort.
pub(crate) fn note_loss(dir: &Path, code: u32) {
    if on() {
        let _ = std::fs::write(dir.join(NOTE), format!("{code:#010x}\n"));
    }
}

fn take(dir: &Path) -> Option<u32> {
    let path = dir.join(NOTE);
    let text = std::fs::read_to_string(&path).ok()?;
    // If deleting fails, refuse to loop in safe mode forever.
    std::fs::remove_file(&path).ok()?;
    Some(u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).unwrap_or(0))
}

fn without_generation(code: u32) -> bool {
    code == INVALID_CALL
}

/// Before GPU threads spawn or runtime switches are cached: if the previous run
/// recorded a device loss in `dir`, apply [`SAFE`] for this start only.
pub fn begin(dir: &Path) -> Option<String> {
    if !on() {
        return None;
    }
    let code = take(dir)?;
    let mut set: Vec<String> = Vec::with_capacity(SAFE.len() + 1);
    for (name, value) in SAFE {
        // SAFETY: called single-threaded at process startup before spawning workers.
        unsafe { std::env::set_var(name, value) };
        set.push(format!("{name}={value}"));
    }
    if without_generation(code) {
        // SAFETY: called single-threaded at process startup before spawning workers.
        unsafe { std::env::set_var("LARP_FRAME_GENERATION", "off") };
        set.push("LARP_FRAME_GENERATION=off".to_owned());
    }
    let why = if code == 0 {
        "stopped with no frame for a long time".to_owned()
    } else {
        format!("lost the graphics card ({code:#010X})")
    };
    let said = format!(
        "safe start: the last run {why}; applying safe runtime overrides for this launch only: {} ({SWITCH}=0 disables)",
        set.join(", ")
    );
    tracing::warn!("{said}");
    Some(said)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("larp-safestart-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn should_take_a_note_once_and_handle_torn_notes() {
        let dir = folder("once");
        assert_eq!(take(&dir), None);
        note_loss(&dir, 0x887A_0006);
        assert_eq!(take(&dir), Some(0x887A_0006));
        assert_eq!(take(&dir), None);
        std::fs::write(dir.join(NOTE), b"\0\0torn").unwrap();
        assert_eq!(take(&dir), Some(0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn safe_overrides_preserve_non_rt_and_ambient_settings() {
        assert!(!SAFE.iter().any(|(k, _)| k.starts_with("LARP_SOFT_RT") || k.starts_with("LARP_RDNA1_AMBIENT")));
        assert!(SAFE.contains(&("LARP_D3D12_DRED", "1")));
        assert!(SAFE.contains(&("LARP_SUBMIT_AHEAD", "0")));
        assert!(without_generation(INVALID_CALL));
        assert!(!without_generation(0x887A_0006));
    }
}
