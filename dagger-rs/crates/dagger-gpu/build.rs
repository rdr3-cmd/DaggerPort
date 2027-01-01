//! Compiles D3D12 Memory Allocator and the layer's two C functions over it (`d3d12ma/`), for
//! `src/texheap.rs`. Only a Windows target has D3D12.

fn main() {
    println!("cargo:rerun-if-changed=d3d12ma");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Embed pre-compiled release post-FX shaders via Windows SDK `fxc.exe` so
    // the game never spends 40-65 seconds compiling HLSL with D3DCompile on startup.
    // Honors explicit `DAGGER_FXC` path (`DAGGER_FXC=0` disables baking), otherwise
    // auto-discovers the newest installed Windows 10/11 SDK `x64\fxc.exe`.
    println!("cargo:rerun-if-env-changed=DAGGER_FXC");
    let fxc_path: Option<std::path::PathBuf> = match std::env::var_os("DAGGER_FXC") {
        Some(v) if v == "0" || v == "off" || v == "OFF" => None,
        Some(v) if !v.is_empty() => Some(std::path::PathBuf::from(v)),
        _ => find_windows_sdk_fxc(),
    };
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    for (name, source, entry) in [
        ("shadow_resolve", "shadow_resolve", "main"),
        ("hdr_repair", "hdr_repair", "main"),
        ("hdr_contact", "hdr_repair", "main"),
        ("interpolation_guard", "interpolation_guard", "main"),
        ("svgf_p0", "svgf", "main_pass0"),
        ("svgf_p1", "svgf", "main_pass1"),
        ("wheel_stabilizer", "wheel_stabilizer", "main"),
    ] {
        println!("cargo:rerun-if-changed=src/{source}.hlsl");
        let shader = out.join(format!("{name}.cso"));
        if let Some(fxc) = &fxc_path {
            let mut compiler = std::process::Command::new(fxc);
            if name == "hdr_contact" {
                compiler.args(["/D", "CONTACT_LIGHT=1"]);
            }
            let status = compiler
                .args(["/nologo", "/O3", "/T", "cs_5_1", "/E", entry, "/Fo"])
                .arg(&shader)
                .arg(format!("src/{source}.hlsl"))
                .status()
                .expect("launch fxc.exe");
            assert!(status.success(), "{name} shader compilation failed");
        } else {
            std::fs::write(&shader, []).expect("create shader fallback marker");
        }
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

    if build.get_compiler().is_like_msvc() {
        build.flag("/EHsc");
    }
    build.compile("dagger_d3d12ma");
}

fn find_windows_sdk_fxc() -> Option<std::path::PathBuf> {
    let kits_bin = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = std::fs::read_dir(kits_bin).ok()?;
    let mut candidates: Vec<std::path::PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path().join("x64").join("fxc.exe")))
        .filter(|p| p.is_file())
        .collect();
    candidates.sort();
    candidates.pop()
}
