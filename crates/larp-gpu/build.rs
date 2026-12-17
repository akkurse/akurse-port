//! Compiles D3D12 Memory Allocator and the layer's two C functions over it (`d3d12ma/`), for
//! `src/texheap.rs`. Only a Windows target has D3D12.

fn main() {
    println!("cargo:rerun-if-changed=d3d12ma");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        // Avoid MSVC 17.10+ constexpr std::mutex ABI break (0xc0000005 in MSVCP140.dll!_Mtx_lock
        // on machines with Visual C++ Redistributable < 14.40).
        .define("_DISABLE_CONSTEXPR_MUTEX_CONSTRUCTOR", None)
        .include("d3d12ma")
        .file("d3d12ma/D3D12MemAlloc.cpp")
        .file("d3d12ma/shim.cpp")
        .warnings(false);
    // The shim catches what its counts throw (`d3d12ma/shim.cpp`); without
    // `/EHsc` MSVC catches it but runs no destructor on the way, so a lock
    // taken by a guard stays taken. GCC and Clang unwind by default.
    // (LarpCity PR #5691.)
    if build.get_compiler().is_like_msvc() {
        build.flag("/EHsc");
    }
    build.compile("larp_d3d12ma");
    // Keep MSVC's SEH in plain C, separate from the C++ shim's /EHsc.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64")
    {
        cc::Build::new().file("d3d12ma/seh_guard.c").compile("larp_seh_guard");
    }
    // MinGW needs libuuid.a for D3D12MA's IID_IUnknown (PR #356).
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        println!("cargo:rustc-link-lib=uuid");
    }
    for stem in [
        "primary_gather_neutral",
        "irradiance_shadow_neutral",
        "laser_light_neutral",
        "rt_distant_shadow_tiled_neutral",
        "rt_distant_shadow_upsample_neutral",
        "rt_distant_shadow_leak_tiled_neutral",
        "rt_distant_shadow_leak_upsample_neutral",
        "gather_alpha_vbuffer_neutral",
        "screen_probes_trace_neutral",
        "irradiance_gather_vbuffer_neutral",
        "raytrace_vbuffer_neutral",
        "raytrace_shadows_mixed_neutral",
    ] {
        compile_neutral_stub(stem);
    }
    compile_ambient_rdna1();
    compile_vrs();
}

fn find_dxc() -> std::path::PathBuf {
    if let Some(named) = std::env::var_os("DXC").filter(|d| !d.is_empty()) {
        return named.into();
    }
    let kits = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut found: Vec<std::path::PathBuf> = std::fs::read_dir(kits)
        .into_iter()
        .flatten()
        .flatten()
        .map(|version| version.path().join("x64").join("dxc.exe"))
        .filter(|exe| exe.is_file())
        .collect();
    found.sort();
    found.pop().unwrap_or_else(|| "dxc".into())
}

fn compile_neutral_stub(stem: &str) {
    let hlsl_name = format!("src/{stem}.hlsl");
    let hlsl = std::path::Path::new(&hlsl_name);
    println!("cargo:rerun-if-changed={}", hlsl.display());
    println!("cargo:rerun-if-env-changed=DXC");
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR set by cargo"));
    let out = out_dir.join(format!("{stem}.dxil"));
    let dxc = find_dxc();
    let run = std::process::Command::new(&dxc)
        .args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect"])
        .arg(hlsl)
        .arg("-Fo")
        .arg(&out)
        .output()
        .unwrap_or_else(|e| panic!("dxc ({}) failed to start: {e}", dxc.display()));
    if !run.status.success() {
        panic!(
            "dxc failed compiling {}:\n{}",
            hlsl.display(),
            String::from_utf8_lossy(&run.stderr)
        );
    }
}

fn compile_ambient_rdna1() {
    let hlsl = std::path::Path::new("src/ambient_rdna1.hlsl");
    println!("cargo:rerun-if-changed={}", hlsl.display());
    println!("cargo:rerun-if-env-changed=DXC");
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR set by cargo"));
    let dxc = find_dxc();
    // (preset, CX, CY, PX, PY, KEEP_TAPS, AO_N)
    let presets = [
        ("fast", 32, 18, 80, 45, 3, 4),
        ("balanced", 48, 28, 112, 64, 3, 4),
        ("high", 64, 36, 160, 90, 5, 8),
    ];
    let stages: &[(&str, &[&str], &str, bool)] = &[
        ("keep", &["KEEP"], "keep", true),
        ("mean", &["KEEP"], "mean", false),
        ("place", &["PLACE"], "place", false),
        ("gather", &["GATHER"], "gather", true),
        ("tally_ext", &["TALLY_EXT"], "tally_ext", true),
        ("raise", &["RAISE"], "raise", true),
        ("raise_st", &["RAISE", "USE_STENCIL"], "raise", true),
        ("air", &["AIR"], "clear_air", true),
        ("reflect", &["REFLECT"], "cap_reflect", true),
        ("sample_sky", &["SAMPLE_SKY"], "sample_sky", false),
    ];
    for (preset, cx, cy, px, py, keep_taps, ao_n) in presets {
        for v2 in [false, true] {
            let tag = if v2 { "ambient_v2" } else { "ambient" };
            for &(stem, defines, entry, v2_fp16) in stages {
                let out = out_dir.join(format!("{tag}_{preset}_{stem}.dxil"));
                let mut cmd = std::process::Command::new(&dxc);
                cmd.args(["-nologo", "-T", "cs_6_6", "-E", entry, "-HV", "2021", "-O3", "-Qstrip_debug", "-Qstrip_reflect"]);
                if v2 {
                    cmd.arg("-DV2");
                    if v2_fp16 {
                        cmd.args(["-enable-16bit-types", "-DV2_FP16"]);
                    }
                }
                for def in defines {
                    cmd.arg(format!("-D{def}"));
                }
                let run = cmd
                    .args([
                        format!("-DCX={cx}"),
                        format!("-DCY={cy}"),
                        format!("-DPX={px}"),
                        format!("-DPY={py}"),
                        format!("-DKEEP_TAPS={keep_taps}"),
                        format!("-DAO_N={ao_n}"),
                    ])
                    .arg(hlsl)
                    .arg("-Fo")
                    .arg(&out)
                    .output()
                    .unwrap_or_else(|e| panic!("dxc ({}) failed to start: {e}", dxc.display()));
                if !run.status.success() {
                    panic!(
                        "dxc failed compiling {} ({tag}/{preset}/{stem}):\n{}",
                        hlsl.display(),
                        String::from_utf8_lossy(&run.stderr)
                    );
                }
            }
        }
    }
}

fn compile_vrs() {
    println!("cargo:rerun-if-changed=src/vrs_adaptive.hlsl");
    println!("cargo:rerun-if-changed=src/vrs_foveated.hlsl");
    println!("cargo:rerun-if-env-changed=DXC");
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR set by cargo"));
    let specs: &[(&str, &str, &[&str])] = &[
        ("src/vrs_adaptive.hlsl", "vrs_adaptive.dxil", &[]),
        ("src/vrs_adaptive.hlsl", "vrs_adaptive_depth.dxil", &["-DUSE_DEPTH=1"]),
        ("src/vrs_foveated.hlsl", "vrs_foveated.dxil", &[]),
    ];
    let mut dxc: Option<std::path::PathBuf> = None;
    for &(src, out_name, extra) in specs {
        let hlsl = std::path::Path::new(src);
        let out = out_dir.join(out_name);
        if !hlsl.is_file() {
            // Allow building the VRS engine patch standalone before `vrs_*.hlsl`
            // is copied into `src/` (runtime can also load via `LARP_VRS_SHADER_DIR`).
            std::fs::write(&out, [])
                .unwrap_or_else(|e| panic!("failed to write empty VRS placeholder {}: {e}", out.display()));
            continue;
        }
        let exe = dxc.get_or_insert_with(find_dxc);
        let mut cmd = std::process::Command::new(&*exe);
        cmd.args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021", "-O3", "-Qstrip_debug", "-Qstrip_reflect"]);
        for arg in extra {
            cmd.arg(arg);
        }
        let run = cmd
            .arg(hlsl)
            .arg("-Fo")
            .arg(&out)
            .output()
            .unwrap_or_else(|e| panic!("dxc ({}) failed to start: {e}", exe.display()));
        if !run.status.success() {
            panic!(
                "dxc failed compiling {} -> {}:\n{}",
                hlsl.display(),
                out_name,
                String::from_utf8_lossy(&run.stderr)
            );
        }
    }
}
