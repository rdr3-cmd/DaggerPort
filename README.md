# DaggerPort

**English** | **[فارسی (Persian Documentation)](README.fa.md)**

**DaggerPort v2.4** is a high-performance Windows DirectX 12 compatibility runtime and desktop launcher built in **Rust** and **C# WPF**. It translates console DirectX 12 graphics, DXIL shaders, DirectStorage I/O, audio, and controller/PC input directly to modern Windows PCs across **NVIDIA**, **AMD**, and **Intel** GPUs — with native ultrawide support, full-resolution RT reflections & DLSS Ray Reconstruction, hardware-exact ocean & underwater rendering, dedicated real-time RT/shadow denoising, AI upscaling, VBlank-paced Frame Generation (including RTX 20/30/40/50 Streamline MFG support), an in-game F10 frosted-glass settings overlay, and an automatic hardware-aware launcher.

---

## Key Features

### Graphics, Reflections, Ocean/Underwater, Denoising & Visual Stability Pipeline
- **Full-Resolution RT Reflections, DLSS Ray Reconstruction & Specular-Preserving SVGF v3.5 (`svgf.hlsl`, `svgf.rs`, `dlss.rs`):**
  - Full-resolution ray-traced reflection pipeline (`global_illumination_quality = ultra`, `reflection_quality = ultra`, `mirror_quality = ultra`) paired with automatic **NVIDIA DLSS Ray Reconstruction** handoff (`ray_reconstruction = on`) so mirrors, glass, car clearcoats, and glossy epoxy/ceramic floors render crisp, detailed reflections instead of blurred half-res estimates.
  - Upgraded **Dagger SVGF v3.5** dedicated G-Buffer denoiser (`main_pass0` 18×18 LDS, `main_pass1` 20×20 LDS) with roughness-aware reflection protection: pure mirrors (`roughness < 0.12`) bypass spatial blur completely, while smooth specular surfaces (`roughness < 0.34`, covering car paint, chrome, glass, and glossy floors) use tight 3×3 normal-locked filtering and short temporal clamping so clearcoat highlights stay razor-sharp without bleeding onto dark crevices. Automatically yields cleanly when DLSS Ray Reconstruction is active.
- **Ocean & Underwater Overhaul (`water_surface.rs`, `926c46bab3b86bd6`):** Hardware-exact water surface depth capture from the title's water ray prepass bypasses SVGF filtering on water pixels so ocean waves, troughs, sea foam, sun sparkles, reflections, and underwater caustics render crystal-clear; full `cellBegin..cellEnd` froxel boundary coverage eliminates underwater volumetric gaps on ultrawide (`3440×1440`) and standard displays.
- **Shader Stability & Shadow Precision (`by_hash/code.rs`, `34fb51b8a0312e82`, `f0c91b4d2578f5bf`):** Wave32 `s_barrier` correctness for batch culling (`CS_Slod_BatchCull` and siblings), `CS_Visibility` loop guards, 4-bit sun-tile packing fix in `CS_DepthProcessing`, per-cascade early sun-shadow culling, 256-frame IGN phase cycling, and disocclusion neighbor-borrowing with `BY_FOURS` depth pre-checks.
- **Smooth Lamp Shadows & Headlight Optics (`b1eb5db361c10621`, `d4f7cbbbf181e452`):** Up to 49/81-tap smooth local light shadows, road headlight moire-ring elimination, and recording-time 3-table hair colour & strand-width snapshotting (`hairtables.rs`).
- **Adaptive HDR Deep-Shadow Recovery & Night Visibility (`sharpen.rs`):** Zero-FPS-cost linear-HDR deep-shadow recovery (`DAGGER_NIGHT_LIFT`) paired with `dark_edges = off` and `vignette = off` so unlit roads, buildings, trees, and skies outside bright lights at night stay cleanly visible without washing out pure blacks or over-brightening daytime scenes.
- **Wheel Motion Stabilizer v5 (`wheel_stabilizer.hlsl`):** Stabilizes spinning vehicle tire and rim motion vectors to rigid-body velocity prior to SVGF, DLSS, and Frame Generation — eliminating wheel blur and ghosting with zero false positives on sprinting characters or flat vehicle walls.
- **Temporal Shadow Noise Filter & Glint Reduction (`shadowfix.hlsl`):** Multi-mode sun-shadow denoiser (`Temporal`, `Spatial`, `Classic`) paired with isolated highlight glint suppression.
- **Contact Lighting Filter:** Reduces grain and chromatic speckle in dark shadows and floor reflections under HDR upscaling, with optional motion-edge refinement.
- **RTX Dynamic Vibrance & 0-FPS In-Game Vibrance:** Automatic NVIDIA driver profile configuration (`nvprofile`) enabling NVIDIA RTX Dynamic Vibrance on RTX GPUs (with customizable intensity & saturation), plus a built-in zero-FPS-cost shader vibrance engine (`Balanced`, `Subtle`, `Dynamic RTX-Style`, `Dynamic Vivid`) for AMD, Intel, and Lossless Scaling setups.
- **HDR10 Output:** Native BT.2020 PQ HDR10 presentation queried directly via `IDXGIOutput6`, with automatic fallback to SDR when Windows HDR is off.
- **Native Ultrawide & Any-Resolution Support (`dagger-ultrawide`):** Built-in 21:9, 32:9, and 16:10 display patching with properly scaled HUD, minimap, aspect ratio, and loading artwork.
- **Post-Processing Shader Toggles:** Cleanly toggle Depth of Field, Motion Blur (with limit & scale), Vignette, Aim/Speed Vignette, Dark Screen Edges, and Heat Haze.

### Upscaling & Frame Generation
- **NVIDIA DLSS Super Resolution & Ray Reconstruction:** Default **Preset K Transformer** sharpness across NVIDIA RTX GPUs (with optional fast **Preset E CNN** override), AMD **RCAS** / **CAS** post-sharpening, and integrated **NVIDIA DLSS Ray Reconstruction** (`nvngx_dlssd.dll`) for crystal-clear RT reflections and global illumination.
- **AMD FidelityFX Super Resolution (FSR 3.1) & Intel XeSS:** Full drop-in support for non-NVIDIA and cross-vendor GPUs.
- **VBlank-Paced Frame Generation (2x / 3x / 4x) & RTX 20/30/40/50 MFG Support (`streamline.rs`, `dlssfg.rs`):**
  - Supports **NVIDIA DLSS Frame Generation** via Streamline (native on RTX 40/50, plus automatic `mfg\MFGUnlocker.dll` discovery and graceful tag-drop recovery on RTX 20/30 GPUs from 6 GB up), **AMD FSR 3.1 Frame Generation** (2x on every modern GPU), and **Intel XeSS Frame Generation** (2x on NVIDIA/AMD, up to 4x on Intel Arc).
  - Lock-free VBlank display pacer (`SCREEN` synchronized) eliminates render-thread `Present()` stalls and busy-spin CPU overhead.
  - **FSR Interpolation Guard v6 (`interpolation_guard.hlsl`):** Eliminates ultrawide leaving-edge horizontal seams, teleported shadows, sunlit concrete cutout holes inside vehicle shadows, and dark overpass ghost bumpers via zero-bias illumination transfer, velocity-proportional feathering, and FOV-zoom stationary shadow tracking.
  - **Camera-Cut History Preservation (`dlssfg.rs`) & 16/32-Phase DLSS Jitter Floor (`dlss.rs`):** Keeps upscaler/FG temporal stability sharp across motion and camera transitions.
- **Lossless Scaling (LSFG 3.1) Integration (`LosslessScaling.cs`):** Optional one-click local ZIP installation or Steam executable linking, automatic `dagger.exe` profile sync, Windows HDR color-match detection, proactive 8 GB VRAM headroom reservation, and automatic mutual exclusion with in-game Frame Generation.

### High-FPS Engine, Stability & Memory Optimizations
- **Long-Session Retail 1.0.2.1 Stability Guards (`event_pool.rs`, `interior_bounds.rs`, `entity_components.rs`, `title_code.rs`):** 64-bit CAS event/lock slot allocator preventing multi-hour `0xC0000005` crashes, safe interior bounds fallback, and null-safe entity component access stubs.
- **Auto-Baked Post-FX Shaders & Smooth Menu/Settings Startup (`build.rs`, `pipeline/make.rs`, `host.rs`):** All 7 post-FX HLSL shaders (`shadow_resolve`, `hdr_repair`, `hdr_contact`, `interpolation_guard`, `svgf_p0`, `svgf_p1`, `wheel_stabilizer`) are pre-compiled to `.cso` at build time via Windows SDK `fxc.exe` and embedded directly in `dagger.exe` — eliminating multi-second runtime `D3DCompile` stalls and world-entry freezes — while lowering background shader compilation priority to `BELOW_NORMAL` in menus and settings for silky-smooth UI responsiveness.
- **Smart Auto VRAM Tuner, DXGI Reservation & Lock-Safe OOM Reclaim (`cardmem.rs`, `cardmem/reserve.rs`, `cardmem/commit.rs`, `list/thin.rs`, `rt.rs`):** Live DXGI hardware reservation (`IDXGIAdapter3::SetVideoMemoryReservation`), capped 8 GB cushion budgeting with proactive compaction, lock-safe OOM reclaim-and-retry, tightened thin-list wait timeouts (`500µs / 250µs`), and thread-local FNV ray-tracing lookup caching.
- **High-Priority TitleHeap Residency & 16 GB RAM Working-Set Reclaimer (`residency.rs`, `emptypages.rs`, `indirect.rs`):** Pins the core TitleHeap at `D3D12_RESIDENCY_PRIORITY_HIGH`, automatically trims idle zero-filled heap pages on 16 GB RAM systems (`DAGGER_TRIM_EMPTY_PAGES`), and clamps runaway explosion/particle compute dispatches to prevent GPU hangs/TDRs.
- **L0 Direct In-Place VRAM Buffer Uploads (`objdirect.rs`, `shadow.rs`):** Routes spilled L0 uploaded buffers directly into CPU-mapped VRAM (`93%` written in-place), eliminating ~13 MB/frame of PCIe staging bounce and copy-queue stalls.
- **High-Throughput ReBAR `heapfeed` & `D3DCOMPILE_OPTIMIZATION_LEVEL3`:** Expanded 4 MiB gap bridging and 512 KiB span batching on Resizable BAR GPUs (`D3D12_HEAP_TYPE_GPU_UPLOAD`), tiled-only `small_send` gating, and `-O3` runtime HLSL optimization.
- **4 MiB Slot-Reusing Copy Slabs (`ownedslab.rs`):** Size-segregated 4 MiB copy slabs (`<= 256 KiB` and `> 256 KiB`) with COM private-data lifetime guards, GPU-fence retirement, and batched copy-queue zero-fills (`DAGGER_COPY_SLAB_REUSE`, default on). Packs live copies to ~95% density and saves ~300–450 MB of VRAM on 8 GB GPUs without kernel-committed fallback stalls.
- **Wait-Free Prebuilt RT BLAS Compaction (`rt.rs`):** Automatically compacts prebuilt and non-updatable leased ray-tracing acceleration structures on native NVIDIA RTX GPUs using wait-free post-build size readbacks (`DAGGER_RT_COMPACT_PREBUILT`, default on), saving ~150–200 MB of RT VRAM with zero CPU stalls.
- **Aggressive Tight-Budget VRAM Reclaim (`sparse.rs`, `heaps.rs`, `cardmem.rs`):** Lock-free `over_budget()` telemetry drops idle sparse tile unmap windows to `0.5 s` and drains empty VRAM spare heaps rapidly whenever usage exceeds the DXGI hardware budget, eliminating PCIe WDDM spillover on 8 GB cards.
- **Direct CPU-Mapped VRAM Fed Heap (Resizable BAR):** Enabled automatically when the GPU supports `D3D12_HEAP_TYPE_GPU_UPLOAD` (large BAR / Resizable BAR), writing the graphics fed heap directly in-place into VRAM using `SFENCE` write-combining drains — eliminating thousands of copy-queue transfers and graphics-queue waits per frame (falls back automatically to the copy queue on non-ReBAR systems; override with `DAGGER_HEAP_DIRECT=0`).
- **L1 `StagedMemo` & Per-Command-List Descriptor Reuse (`draw.rs`):** 9 KiB L1 direct-mapped staged descriptor cache with branchless 4-word equality synced to `(live, stage::moved())` plus per-list `Own::None` entry reuse (up to 4,096 entries), slashing CPU draw-binding overhead in dense city scenes.
- **Zero-`vzeroupper` SSE2/AVX2 `safecopy`, Empty Thin-List Short-Circuit & Lock-Free `mips::sent`:** Eliminates AVX transition penalties on small/medium copies (`16..511 B`), skips D3D12 `Reset`/`Close` and translator wakeups for empty state-only thin command lists with 4-slot COM retain deduplication, and prevents `Host::submit` stalls on mip-worker lock contention.
- **Deferred Thin Command Streams (`dagger-list-*`):** Multi-threaded command list translation with smart CPU-aware thread priority scheduling that preserves audio and input responsiveness on 6-core/12-thread CPUs.
- **Smart VRAM Budget, Compaction & Alias-Pool Sharing (`D3D12MA`):** Elastic VRAM budgeting calibrated against live Windows DXGI budgets (`8 GB` Compact mode vs. `12–32 GB` Standard mode), periodic background texture-heap compaction, and GPU compute detiling (`detile_gpu`).
- **Non-Blocking In-World PSO Compilation & Early Driver Cache Trim:** Bounded waits for non-critical graphics pipelines during gameplay prevent long frame freezes while keeping cull and startup shaders strictly synchronous; early DXCache trimming protects 16 GB RAM systems from paging stalls.
- **Persistent BCPack & Optional Plain-ZLIB DirectStorage Cache (`dstorage`):** Multi-lane decompression with an adaptive RAM inflate cache, reusable uninitialized bounce/inflate buffers, and a low-priority batched-index SSD store for BCPack (with optional `>= 16 KiB` plain-ZLIB caching via `DAGGER_DSTORAGE_ZLIB_CAP_MB` and a 4 GiB free-space safety floor).
- **AVX2+FMA Audio DSP & 64-Bit XMA SIMD Engine:** Runtime-dispatched AVX2+FMA partitioned reverb FFT/MAC (`dsp.rs`), 64-bit MSB bit-reservoir XMA decoding with bit-exact AVX2 PCM `i16` conversion (`xma.rs`), and AVX2 RTCD `dagger-opus`.
- **Adaptive Distant Detail Upgrade:** Automatically elevates cramped default horizon imposters, distant heightmap shadows, and texture streaming according to available VRAM (8 GB safe vs. 12+ GB extended).

### PC Input, Audio & Telemetry
- **Native 1:1 PC Mouse & Keyboard (`mouselook`, `mnk`, `native_actions`):** True 1:1 mouse aiming, live `bindings.ini` hot-reloading, mouse cursor support in menus and pause map, keyboard driving (`W`/`S` throttle/brake with customizable camera auto-center), scroll-wheel weapon switching, and native PC action bindings (headlights, quick-throw, shoulder switch, swim dive, vehicle drive-by aim).
- **PlayStation DualSense / DualShock & Xbox Controller Support:** Automatic button prompt switching (`Auto`, `Keyboard`, `Xbox`, `PlayStation`), native USB/Bluetooth HID support, adaptive triggers, light bar, and DualSense USB audio haptics.
- **Dedicated Audio Engine:** Low-latency XMA / Opus audio decoding (`dagger-opus`) with configurable buffer size (`60–150 ms`) and high-priority audio scheduling.
- **F10 In-Game Frosted-Glass Settings Panel (`overlay/glass.rs`) & F9 Performance HUD:** Modern translucent in-game settings overlay (`F10`) for live graphics/upscaling/FG adjustments without leaving the game, paired with the compact D3D12 performance HUD (`F9`) showing rendered FPS, Frame Generation total FPS, frametime graph, 1%/0.1% lows, GPU/CPU load, live VRAM breakdown, and pipeline counts.

### Dagger Launcher v2.4 (Unified Configuration, Conflict Engine & Smart Hardware Tuner)
All graphics, engine, display, Lossless Scaling, control, gameplay, audio, and advanced settings live cleanly inside **Dagger Launcher**:
- **Categorized Sidebar & Live Play Dashboard:** Grouped navigation (`LAUNCH`, `VISUALS & PERFORMANCE`, `SYSTEM`), live hardware badge, and a 4-card live configuration strip (`Console Profile`, `Upscaling`, `Frame Generation`, `Memory & Picture`) with one-click tab navigation.
- **Automatic Conflict & Dependency Engine:** Mutually exclusive and irrelevant options (such as Lossless Scaling vs. in-game Frame Generation, TAAU render scale vs. DLSS/FSR/XeSS, Ray Reconstruction vs. shadow/contact filters, RTX-only controls, and Debug/GPU timings) automatically disable, gray out, and display an inline explanation badge so contradictory settings can never be enabled together.
- **DXGI Hardware Probe (`HardwareProbe.cs`):** Detects your real discrete GPU (`IDXGIFactory1`), 64-bit VRAM and live OS DXGI memory budget (`IDXGIAdapter3`), CPU model and thread count, system RAM, true physical monitor resolution and refresh rate (`EnumDisplaySettingsW`), and installed upscaler/FG DLLs.
- **One-Click Precision "Recommended for this PC":** Tunes Xbox Series X / Series S console profile, quality preset, VRAM budget, Compact/Standard allocation, upscaler + DLSS Transformer Preset K / Ray Reconstruction, Frame Generation (including RTX 20/30/40/50 MFG detection) + Interpolation Guard, Adaptive HDR Night Recovery (`dark_edges = off`, `gamma = 17`), and the full SVGF v3.5 stack automatically.
- **Searchable Engine & RT Tab + Offline Shader Cache Prep:** Live keyword filter across all 70+ Engine & RT dials, plus built-in offline shader & D3D12 pipeline pre-compilation (`Balanced`, `Full`, `Fast`) with live progress tracking.
- **Built-In Diagnostics & Session Reporter (`SessionReport.cs`):** Captures structured logs, memory/frametime metrics, F7 frame captures, and exports clean local ZIP diagnostic bundles.

---

## Repository Structure

```text
.
├── dagger-rs/                  # Rust runtime workspace (DirectX 12 translation & HLE)
│   ├── apps/dagger/            # Main executable (CLI, hooks, loader, shader prep, nvprofile)
│   ├── crates/
│   │   ├── dagger-core/        # Core types & shared primitives
│   │   ├── dagger-deflate/     # Fast native decompression (libdeflate)
│   │   ├── dagger-formats/     # Texture detiling, XMA audio, container formats
│   │   ├── dagger-game/        # Title hook tables, settings schema, UI prompt hooks
│   │   ├── dagger-gpu/         # D3D12 host, SVGF v3.5, Wheel Stabilizer, ShadowFix, DLSS/RR/FSR/XeSS, Streamline FG/MFG, ReBAR heapfeed & Auto VRAM tuner
│   │   ├── dagger-hle/         # OS/HLE modules (DirectStorage, GameInput, Audio, Mouselook, Settings)
│   │   ├── dagger-loader/      # PE/image mapper, detours, console instruction emulation
│   │   ├── dagger-opus/        # Opus audio decoder bindings
│   │   ├── dagger-pe/          # PE parser
│   │   ├── dagger-pipeline/    # Pipeline cache & container tooling
│   │   ├── dagger-shader/      # Console DXIL translator, optimizer, post-FX stripping
│   │   ├── dagger-tracy/       # Optional Tracy profiler markers
│   │   └── dagger-ultrawide/   # Built-in ultrawide & any-resolution patcher
│   ├── shaders/                # Hand-tuned HLSL shader replacements (replace / replace-stable)
│   ├── scripts/                # Verification (check.ps1) and runtime downloader (get-runtimes.ps1)
│   └── third-party/            # Bundled C/C++ libraries (libdeflate, opus)
├── launcher/                   # C# WPF Launcher & standalone Windows Setup installer
│   ├── DaggerLauncher.cs       # Main WPF UI, conflict engine & launch orchestrator
│   ├── HardwareProbe.cs        # DXGI hardware probe & precision recommendation engine
│   ├── LosslessScaling.cs      # Lossless Scaling (LSFG 3.1) installer & profile coordinator
│   ├── SessionReport.cs        # Structured diagnostic logger & ZIP exporter
│   ├── installer/Setup.cs      # Self-contained Setup / Uninstall wizard
│   ├── icon/                   # Application icon and hero artwork
│   └── build.cmd               # Zero-dependency .NET Framework 4 build script
└── .github/                    # GitHub Actions CI & issue templates
```

---

## Requirements

- **OS:** Windows 10 (21H2+) or Windows 11 (24H2 recommended for Direct VRAM `GPU_UPLOAD` / Resizable BAR support)
- **GPU:** DirectX 12 Feature Level 12_0+ GPU (NVIDIA RTX/GTX, AMD Radeon RX, or Intel Arc) with at least **6 GB VRAM** (8 GB+ recommended; 12–16 GB+ for High/Ultra)
- **CPU / RAM:** 8+ logical threads and 16 GB RAM recommended
- **Build Tools (for building from source):**
  - [Rust toolchain](https://rustup.rs/) (see `dagger-rs/rust-toolchain.toml`, Edition 2024)
  - Visual Studio 2022 Build Tools (Desktop development with C++ + Windows SDK / `dxc.exe`)
  - Built-in Windows `.NET Framework 4` (`csc.exe`, included with Windows — no extra SDK required for the launcher)

---

## Building from Source

### 1. Build the Rust Runtime (`dagger.exe`)

```powershell
cd dagger-rs
cargo build --release --bin dagger
```

Output binary: `dagger-rs\target\release\dagger.exe`

### 2. Build the Launcher (`DaggerLauncher.exe`)

```cmd
launcher\build.cmd
```

Output binary: `DaggerLauncher.exe` (in the repository root)

### 3. Download Official Third-Party Runtimes (D3D12 Agility SDK, DLSS, FSR, XeSS, SDL3)

```powershell
.\dagger-rs\scripts\get-runtimes.ps1 -Destination .\dagger-rs\target\release
```

### 4. Run Automated Tests & Checks

```powershell
.\dagger-rs\scripts\check.ps1 -Scope Full
```

---

## In-Game Hotkeys

| Key | Action |
|---|---|
| `F10` | Toggle in-game Frosted-Glass Settings Overlay |
| `F9` | Toggle Performance HUD (cycle compact / detailed / off) |
| `F7` | Toggle First-Person Camera (and mark diagnostic frames in Debug mode) |
| `F6` | Toggle manual mouse cursor lock / unlock |
| `F5` | Toggle Force On-Foot control mode |
| `F8` | Cycle vehicle camera auto-center mode (`Auto` / `On` / `Off`) |
| `[` / `]` | Adjust 1:1 mouse aim sensitivity live |
| `Alt + Enter` | Toggle Borderless Fullscreen / Windowed mode |

> All graphics, ray tracing, upscaling, Frame Generation, display, audio, and control settings are configured cleanly in **Dagger Launcher** before launch.

---

## Useful Environment Variables

| Variable | Description |
|---|---|
| `DAGGER_HEAP_DIRECT=0` | Disable Direct ReBAR VRAM fed heap and force copy-queue uploads |
| `DAGGER_LIST_REUSE=0` | Disable per-list descriptor table entry reuse cache |
| `DAGGER_SVGF=1 \| strong \| 0` | Select Dagger SVGF v3.5 mode (`1` recommended, `strong` ultra-clean, `0` off; auto-yields to DLSS Ray Reconstruction) |
| `DAGGER_WHEEL_STABILIZE=0` | Disable spinning wheel motion-vector stabilizer |
| `DAGGER_FG_GUARD=0` | Disable FSR 3.1 interpolation artifact guard |
| `DAGGER_DLSS_PRESET=K \| E` | Force DLSS Preset K (Transformer, default) or Preset E (CNN) |
| `DAGGER_NIGHT_LIFT=1.25 \| 0` | Adaptive linear-HDR deep-shadow recovery strength (`1.25` Natural default, `0` off, up to `2.5`) |
| `DAGGER_RTX_VIBRANCE=1 \| 0` | Enable/disable NVIDIA RTX Dynamic Vibrance in driver profile |
| `DAGGER_COMPACT_VRAM=1 \| 0` | Override Compact (< 10 GB) vs. Standard VRAM allocation mode |
| `DAGGER_DSTORAGE_WORKERS=N` | Override DirectStorage decompression worker thread count |

---

## Legal & Disclaimer

DaggerPort does **not** include, distribute, or provide any copyrighted game files, game binaries, or proprietary assets. Users must supply their own legally owned copy. All third-party runtime libraries (DirectX 12 Agility SDK, NVIDIA DLSS, AMD FidelityFX, Intel XeSS, SDL3) are downloaded directly from their respective publishers.

## License

Licensed under the **GNU General Public License v3.0 or later** ([LICENSE](LICENSE)).
