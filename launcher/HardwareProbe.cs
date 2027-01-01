// Hardware detection (DXGI + Display + CPU/RAM + installed upscaler DLLs)
// and precision zero-noise recommended settings engine for Dagger Launcher.
// Compatible with .NET Framework 4 / C# 5.0 (Windows built-in csc.exe).
using System;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;

namespace Dagger.Launcher
{
    public sealed class HardwareInfo
    {
        public string GpuName = "";
        public uint VendorId;
        public long VramMb;
        public long DxgiBudgetMb;
        public string CpuName = "";
        public int Threads = 8;
        public long RamGb = 16;
        public int ScreenW = 1920;
        public int ScreenH = 1080;
        public int RefreshHz = 60;
        public bool HasDlssSr;
        public bool HasDlssRr;
        public bool HasDlssFg;
        public bool HasMfgUnlocker;
        public bool HasFsr;
        public bool HasFsrFg;
        public bool HasXeSS;
        public bool HasXeSSFg;

        public bool IsNvidia
        {
            get
            {
                if (VendorId == 0x10DE) return true;
                string u = (GpuName ?? "").ToUpperInvariant();
                return u.Contains("NVIDIA") || u.Contains("GEFORCE") || u.Contains("RTX") || u.Contains("GTX");
            }
        }

        public bool IsAmd
        {
            get
            {
                if (VendorId == 0x1002) return true;
                string u = (GpuName ?? "").ToUpperInvariant();
                return u.Contains("AMD") || u.Contains("RADEON");
            }
        }

        public bool IsIntel
        {
            get
            {
                if (VendorId == 0x8086) return true;
                string u = (GpuName ?? "").ToUpperInvariant();
                return u.Contains("INTEL") || u.Contains("ARC ");
            }
        }

        public bool IsNvidiaRtx
        {
            get
            {
                if (!IsNvidia) return false;
                string u = (GpuName ?? "").ToUpperInvariant();
                return u.Contains("RTX") || u.Contains("ADA") || u.Contains("BLACKWELL");
            }
        }

        public bool IsRtx4050
        {
            get
            {
                if (!IsNvidiaRtx) return false;
                string u = (GpuName ?? "").ToUpperInvariant();
                return u.Contains("RTX 40") || u.Contains("RTX 50") || u.Contains("RTX 60");
            }
        }

        public bool IsLaptop
        {
            get
            {
                string u = (GpuName ?? "").ToUpperInvariant();
                return u.Contains("LAPTOP") || u.Contains("MOBILE") || u.Contains("MAX-Q")
                    || u.Contains(" M ") || u.EndsWith("M");
            }
        }

        public bool IsUltrawide
        {
            get { return ScreenW * 9 > ScreenH * 16 + 16; }
        }
    }

    public sealed class RecommendedProfile
    {
        public int Tier; // 0 Low, 1 Medium, 2 High, 3 Ultra
        public string TierName = "Medium";
        public string ConsoleProfile = "series-x";
        public int GpuScore;
        public double EffectiveScore;
        public string Resolution = "native";
        public long CardBudgetMb = 7000;
        public string CompactVram = "default";
        public string Upscaler = "dlss";
        public string UpscalerMode = "balanced";
        public string DlssPreset = "K";
        public string Sharpening = "0.2";
        public string FrameGeneration = "off";
        public string FrameGenerator = "default";
        public string MfgUnlocker = "0";
        public string FrameRate = "30";
        public string TextureDetail = "full";
        public string PedTextureQuality = "high";
        public string DrawScale = "100%";
        public string CrowdDensity = "100%";
        public string TrafficDensity = "100%";
        public string LightingQuality = "default";
        public string GiQuality = "default";
        public string DirectionalShadowQuality = "default";
        public string SoftShadowQuality = "default";
        public string SssQuality = "default";
        public string AlphaTransmission = "default";
        public string TreeQuality = "default";
        public string DecalQuality = "default";
        public string ImposterQuality = "default";
        public string TextureStreamingQuality = "default";
        public string MaxTexUpgrades = "default";
        public string WorldHeightShadowQuality = "default";
        public string RtxDynamicVibrance = "1";
        public string InGameVibrance = "default";
        public string AudioBufferMs = "default";
    }

    public static class HardwareProbe
    {
        static HardwareInfo cached;

        // ------------------------------------------------ Win32 & DXGI P/Invoke
        [StructLayout(LayoutKind.Sequential)]
        struct MemStatus
        {
            public uint Length, Load;
            public ulong Total, Avail, TotalPage, AvailPage, TotalVirtual, AvailVirtual, AvailExtended;
        }

        [DllImport("kernel32.dll")]
        static extern bool GlobalMemoryStatusEx(ref MemStatus m);

        [DllImport("user32.dll")]
        static extern int GetSystemMetrics(int index);

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        struct DEVMODEW
        {
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)]
            public string dmDeviceName;
            public ushort dmSpecVersion;
            public ushort dmDriverVersion;
            public ushort dmSize;
            public ushort dmDriverExtra;
            public uint dmFields;
            public int dmPositionX;
            public int dmPositionY;
            public uint dmDisplayOrientation;
            public uint dmDisplayFixedOutput;
            public short dmColor;
            public short dmDuplex;
            public short dmYResolution;
            public short dmTTOption;
            public short dmCollate;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)]
            public string dmFormName;
            public ushort dmLogPixels;
            public uint dmBitsPerPel;
            public uint dmPelsWidth;
            public uint dmPelsHeight;
            public uint dmDisplayFlags;
            public uint dmDisplayFrequency;
            public uint dmICMMethod;
            public uint dmICMIntent;
            public uint dmMediaType;
            public uint dmDitherType;
            public uint dmReserved1;
            public uint dmReserved2;
            public uint dmPanningWidth;
            public uint dmPanningHeight;
        }

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        static extern bool EnumDisplaySettingsW(string deviceName, int modeNum, ref DEVMODEW devMode);

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        struct DXGI_ADAPTER_DESC1
        {
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)]
            public string Description;
            public uint VendorId;
            public uint DeviceId;
            public uint SubSysId;
            public uint Revision;
            public UIntPtr DedicatedVideoMemory;
            public UIntPtr DedicatedSystemMemory;
            public UIntPtr SharedSystemMemory;
            public uint AdapterLuidLow;
            public int AdapterLuidHigh;
            public uint Flags;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct DXGI_QUERY_VIDEO_MEMORY_INFO
        {
            public ulong Budget;
            public ulong CurrentUsage;
            public ulong AvailableForReservation;
            public ulong CurrentReservation;
        }

        [ComImport, Guid("770aae78-f26f-4dba-a829-253c83d1b387"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface IDXGIFactory1
        {
            // IDXGIObject (4)
            int SetPrivateData(); int SetPrivateDataInterface(); int GetPrivateData(); int GetParent();
            // IDXGIFactory (5)
            int EnumAdapters(); int MakeWindowAssociation(); int GetWindowAssociation(); int CreateSwapChain(); int CreateSoftwareAdapter();
            // IDXGIFactory1
            [PreserveSig] int EnumAdapters1(uint adapter, out IDXGIAdapter1 ppAdapter);
            [PreserveSig] int IsCurrent();
        }

        [ComImport, Guid("29038f61-3839-4626-91fd-086879011a05"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface IDXGIAdapter1
        {
            // IDXGIObject (4)
            int SetPrivateData(); int SetPrivateDataInterface(); int GetPrivateData(); int GetParent();
            // IDXGIAdapter (3)
            int EnumOutputs(); int GetDesc(); int CheckInterfaceSupport();
            // IDXGIAdapter1
            [PreserveSig] int GetDesc1(out DXGI_ADAPTER_DESC1 pDesc);
        }

        [ComImport, Guid("645967A4-1392-4310-A798-8053CE3E93FD"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface IDXGIAdapter3
        {
            // IDXGIObject (4)
            int SetPrivateData(); int SetPrivateDataInterface(); int GetPrivateData(); int GetParent();
            // IDXGIAdapter (3)
            int EnumOutputs(); int GetDesc(); int CheckInterfaceSupport();
            // IDXGIAdapter1 (1) + IDXGIAdapter2 (1)
            int GetDesc1(); int GetDesc2();
            // IDXGIAdapter3
            int RegisterHardwareContentProtectionTeardownStatusEvent();
            int UnregisterHardwareContentProtectionTeardownStatus();
            [PreserveSig] int QueryVideoMemoryInfo(uint nodeIndex, int memorySegmentGroup, out DXGI_QUERY_VIDEO_MEMORY_INFO pVideoMemoryInfo);
        }

        [DllImport("dxgi.dll")]
        static extern int CreateDXGIFactory1(ref Guid riid, [MarshalAs(UnmanagedType.Interface)] out IDXGIFactory1 ppFactory);

        // ------------------------------------------------ Detection
        public static HardwareInfo DetectCached()
        {
            if (cached == null) cached = Detect();
            return cached;
        }

        public static HardwareInfo Detect()
        {
            var hw = new HardwareInfo();
            ReadGpuDxgi(hw);
            if (hw.VramMb <= 0 || string.IsNullOrEmpty(hw.GpuName))
            {
                string regName;
                long regVram;
                ReadGpuRegistry(out regName, out regVram);
                if (regVram > hw.VramMb)
                {
                    hw.VramMb = regVram;
                    if (!string.IsNullOrEmpty(regName)) hw.GpuName = regName;
                }
                else if (string.IsNullOrEmpty(hw.GpuName) && !string.IsNullOrEmpty(regName))
                {
                    hw.GpuName = regName;
                }
            }

            hw.Threads = Math.Max(1, Environment.ProcessorCount);
            hw.CpuName = ReadCpuName();

            var mem = new MemStatus { Length = (uint)Marshal.SizeOf(typeof(MemStatus)) };
            if (GlobalMemoryStatusEx(ref mem) && mem.Total > 0)
                hw.RamGb = Math.Max(4, (long)Math.Round(mem.Total / (1024.0 * 1024.0 * 1024.0)));
            else
                hw.RamGb = 16;

            ReadDisplay(hw);
            DetectRuntimeDlls(hw);
            cached = hw;
            return hw;
        }

        static void ReadGpuDxgi(HardwareInfo hw)
        {
            IDXGIFactory1 factory = null;
            try
            {
                Guid iid = typeof(IDXGIFactory1).GUID;
                if (CreateDXGIFactory1(ref iid, out factory) != 0 || factory == null) return;
                long bestRank = -1;
                for (uint i = 0; i < 16; i++)
                {
                    IDXGIAdapter1 adapter;
                    if (factory.EnumAdapters1(i, out adapter) != 0 || adapter == null) break;
                    try
                    {
                        DXGI_ADAPTER_DESC1 desc;
                        if (adapter.GetDesc1(out desc) != 0) continue;
                        // Skip software adapters (DXGI_ADAPTER_FLAG_SOFTWARE = 2) and Microsoft Basic Render Driver (0x1414).
                        if ((desc.Flags & 2u) != 0 || desc.VendorId == 0x1414) continue;
                        long vramMb = (long)(desc.DedicatedVideoMemory.ToUInt64() >> 20);
                        long budgetMb = 0;
                        try
                        {
                            var a3 = adapter as IDXGIAdapter3;
                            if (a3 != null)
                            {
                                DXGI_QUERY_VIDEO_MEMORY_INFO info;
                                // MemorySegmentGroup 0 = DXGI_MEMORY_SEGMENT_GROUP_LOCAL (dedicated VRAM)
                                if (a3.QueryVideoMemoryInfo(0, 0, out info) == 0 && info.Budget > 0)
                                    budgetMb = (long)(info.Budget >> 20);
                            }
                        }
                        catch { }

                        // Rank discrete GPUs ahead of low-VRAM iGPUs so hybrid laptops/desktops pick the real GPU.
                        string name = (desc.Description ?? "").Trim();
                        long rank = vramMb;
                        if (vramMb >= 2048) rank += 100000;
                        if (desc.VendorId == 0x10DE || (desc.VendorId == 0x1002 && vramMb >= 2048)) rank += 10000;
                        if (rank > bestRank)
                        {
                            bestRank = rank;
                            hw.GpuName = name;
                            hw.VendorId = desc.VendorId;
                            hw.VramMb = vramMb;
                            hw.DxgiBudgetMb = budgetMb;
                        }
                    }
                    finally
                    {
                        Marshal.ReleaseComObject(adapter);
                    }
                }
            }
            catch { }
            finally
            {
                if (factory != null)
                {
                    try { Marshal.ReleaseComObject(factory); } catch { }
                }
            }
        }

        static void ReadGpuRegistry(out string name, out long vramMb)
        {
            name = ""; vramMb = 0;
            try
            {
                using (var cls = Microsoft.Win32.Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}"))
                {
                    if (cls == null) return;
                    foreach (var sub in cls.GetSubKeyNames())
                    {
                        if (sub.Length != 4) continue;
                        using (var k = cls.OpenSubKey(sub))
                        {
                            if (k == null) continue;
                            object mem = k.GetValue("HardwareInformation.qwMemorySize");
                            long bytes = 0;
                            if (mem is long) bytes = (long)mem;
                            else if (mem is byte[] && ((byte[])mem).Length >= 8) bytes = BitConverter.ToInt64((byte[])mem, 0);
                            else if (mem is int) bytes = (uint)(int)mem;
                            long mb = bytes / (1024 * 1024);
                            if (mb > vramMb)
                            {
                                vramMb = mb;
                                name = ((k.GetValue("DriverDesc") as string) ?? "").Trim();
                            }
                        }
                    }
                }
            }
            catch { }
        }

        static string ReadCpuName()
        {
            try
            {
                using (var k = Microsoft.Win32.Registry.LocalMachine.OpenSubKey(@"HARDWARE\DESCRIPTION\System\CentralProcessor\0"))
                {
                    if (k == null) return "";
                    string raw = (k.GetValue("ProcessorNameString") as string) ?? "";
                    raw = raw.Replace("(R)", "").Replace("(TM)", "").Replace("CPU", "").Trim();
                    while (raw.Contains("  ")) raw = raw.Replace("  ", " ");
                    int at = raw.IndexOf(" @ ");
                    if (at > 0) raw = raw.Substring(0, at).Trim();
                    return raw;
                }
            }
            catch { return ""; }
        }

        static void ReadDisplay(HardwareInfo hw)
        {
            try
            {
                var dm = new DEVMODEW();
                dm.dmSize = (ushort)Marshal.SizeOf(typeof(DEVMODEW));
                // ENUM_CURRENT_SETTINGS = -1 gives true physical pixels (unaffected by DPI scaling) + refresh Hz.
                if (EnumDisplaySettingsW(null, -1, ref dm) && dm.dmPelsWidth >= 640 && dm.dmPelsHeight >= 360)
                {
                    hw.ScreenW = (int)dm.dmPelsWidth;
                    hw.ScreenH = (int)dm.dmPelsHeight;
                    hw.RefreshHz = dm.dmDisplayFrequency >= 24 ? (int)dm.dmDisplayFrequency : 60;
                    return;
                }
            }
            catch { }
            int w = GetSystemMetrics(0), h = GetSystemMetrics(1);
            hw.ScreenW = w >= 640 ? w : 1920;
            hw.ScreenH = h >= 360 ? h : 1080;
            hw.RefreshHz = 60;
        }

        static void DetectRuntimeDlls(HardwareInfo hw)
        {
            try
            {
                string exeDir = Path.GetDirectoryName(Paths.Exe);
                string rootDir = Paths.Root;
                Func<string, string, bool> has = delegate(string sub, string file)
                {
                    if (!string.IsNullOrEmpty(exeDir))
                    {
                        if (File.Exists(Path.Combine(exeDir, file))) return true;
                        if (!string.IsNullOrEmpty(sub) && File.Exists(Path.Combine(exeDir, sub, file))) return true;
                    }
                    if (!string.IsNullOrEmpty(rootDir))
                    {
                        if (File.Exists(Path.Combine(rootDir, file))) return true;
                        if (!string.IsNullOrEmpty(sub) && File.Exists(Path.Combine(rootDir, sub, file))) return true;
                    }
                    return false;
                };
                hw.HasDlssSr = has("dlss", "nvngx_dlss.dll");
                hw.HasDlssRr = has("dlss", "nvngx_dlssd.dll");
                hw.HasDlssFg = has("streamline", "sl.dlss_g.dll");
                hw.HasMfgUnlocker = has("mfg", "MFGUnlocker.dll");
                hw.HasFsr = has("fsr", "amd_fidelityfx_upscaler_dx12.dll");
                hw.HasFsrFg = has("fsr", "amd_fidelityfx_framegeneration_dx12.dll");
                hw.HasXeSS = has("xess", "libxess.dll");
                hw.HasXeSSFg = has("xess", "libxess_fg.dll");
            }
            catch { }
        }

        // ------------------------------------------------ Precision GPU Scoring (0-100)
        public static int ScoreGpu(string gpuName, long vramMb, bool isLaptop)
        {
            string u = (gpuName ?? "").ToUpperInvariant().Replace("(TM)", "").Replace("(R)", "");
            while (u.Contains("  ")) u = u.Replace("  ", " ");
            int score = -1;

            // Ordered most-specific first so "TI SUPER", "TI", "SUPER", "XTX", "XT", "GRE" match accurately.
            object[,] table = {
                // NVIDIA RTX 50 series
                { "RTX 5090", 100 }, { "RTX 5080", 94 }, { "RTX 5070 TI", 86 }, { "RTX 5070", 78 },
                { "RTX 5060 TI", 66 }, { "RTX 5060", 56 }, { "RTX 5050", 42 },
                // NVIDIA RTX 40 series
                { "RTX 4090", 96 }, { "RTX 4080 SUPER", 88 }, { "RTX 4080", 86 },
                { "RTX 4070 TI SUPER", 82 }, { "RTX 4070 TI", 78 }, { "RTX 4070 SUPER", 74 }, { "RTX 4070", 68 },
                { "RTX 4060 TI", 58 }, { "RTX 4060", 50 }, { "RTX 4050", 38 },
                // NVIDIA RTX 30 series
                { "RTX 3090 TI", 80 }, { "RTX 3090", 77 }, { "RTX 3080 TI", 75 }, { "RTX 3080", 72 },
                { "RTX 3070 TI", 61 }, { "RTX 3070", 59 }, { "RTX 3060 TI", 55 }, { "RTX 3060", 44 }, { "RTX 3050", 30 },
                // NVIDIA RTX 20 & GTX 16/10 series
                { "RTX 2080 TI", 56 }, { "RTX 2080 SUPER", 49 }, { "RTX 2080", 47 },
                { "RTX 2070 SUPER", 44 }, { "RTX 2070", 40 }, { "RTX 2060 SUPER", 38 }, { "RTX 2060", 34 },
                { "GTX 1080 TI", 40 }, { "GTX 1660 TI", 28 }, { "GTX 1660 SUPER", 28 }, { "GTX 1660", 25 }, { "GTX 1650", 18 },
                // AMD Radeon RX 9000 / 7000 / 6000 / 5000 series
                { "RX 9070 XT", 82 }, { "RX 9070", 73 }, { "RX 9060 XT", 58 }, { "RX 9060", 48 },
                { "RX 7900 XTX", 84 }, { "RX 7900 XT", 78 }, { "RX 7900 GRE", 72 },
                { "RX 7800 XT", 68 }, { "RX 7700 XT", 59 }, { "RX 7600 XT", 47 }, { "RX 7600", 43 },
                { "RX 6950 XT", 72 }, { "RX 6900 XT", 70 }, { "RX 6800 XT", 67 }, { "RX 6800", 64 },
                { "RX 6750 XT", 55 }, { "RX 6700 XT", 53 }, { "RX 6700", 45 },
                { "RX 6650 XT", 42 }, { "RX 6600 XT", 40 }, { "RX 6600", 36 }, { "RX 6500", 20 },
                { "RX 5700 XT", 38 }, { "RX 5700", 35 },
                // Intel Arc B & A series
                { "ARC B580", 51 }, { "ARC B570", 43 },
                { "ARC A770", 43 }, { "ARC A750", 38 }, { "ARC A580", 32 }, { "ARC A380", 18 },
            };

            for (int i = 0; i < table.GetLength(0); i++)
            {
                if (u.Contains((string)table[i, 0]))
                {
                    score = (int)table[i, 1];
                    break;
                }
            }

            if (score < 0)
            {
                if (vramMb >= 20000) score = 85;
                else if (vramMb >= 15000) score = 66;
                else if (vramMb >= 11000) score = 54;
                else if (vramMb >= 7500) score = 44;
                else if (vramMb >= 5500) score = 32;
                else score = 22;
            }

            if (isLaptop) score = Math.Max(20, score - 10);
            return score;
        }

        public static string BestUpscaler(HardwareInfo hw)
        {
            if (hw.IsNvidiaRtx && hw.HasDlssSr) return "dlss";
            if (hw.IsIntel && hw.HasXeSS) return "xess";
            if (hw.HasFsr) return "fsr";
            if (hw.HasXeSS) return "xess";
            return "default";
        }

        static long Round100(long mb)
        {
            return (long)(Math.Floor(mb / 100.0) * 100.0);
        }

        // ------------------------------------------------ Precision Recommendation Engine
        public static RecommendedProfile Recommend(HardwareInfo hw)
        {
            var r = new RecommendedProfile();
            long vram = hw.VramMb > 0 ? hw.VramMb : 8192;
            int gpuScore = ScoreGpu(hw.GpuName, vram, hw.IsLaptop);
            r.GpuScore = gpuScore;

            double screenMp = ((double)hw.ScreenW * hw.ScreenH) / 1000000.0;
            // Keep monitor native on all capable cards (>= 46 score & 8GB+ VRAM, or 1080p, or 1440p on >= 36).
            // Only drop to 1920x1080 on entry-level GPUs driving high-res / ultrawide monitors.
            bool keepNative =
                (hw.ScreenH <= 1080 && !hw.IsUltrawide)
                || (gpuScore >= 46 && vram >= 7500)
                || (gpuScore >= 36 && vram >= 7500 && screenMp <= 3.8);
            r.Resolution = keepNative ? "native" : "1920x1080";
            double targetMp = keepNative ? screenMp : (1920.0 * 1080.0 / 1000000.0);

            // Pixel-load-adjusted effective score (accounts for upscaler internal render scaling):
            // 1080p baseline = 2.07 MP; 1440p = -5.8 pts, 3440x1440 UW = -10.4 pts, 4K = -22.4 pts.
            double eff = gpuScore - Math.Max(0.0, targetMp - 2.0736) * 3.6;
            r.EffectiveScore = eff;

            // Exact DXGI-backed VRAM budget (never artificially capped on 12/16/24/32 GB cards,
            // never overshooting OS DXGI budget on 8 GB cards).
            long sliderTop = Math.Max(7500, Round100(Math.Max(vram, hw.DxgiBudgetMb)));
            long budget;
            if (hw.DxgiBudgetMb > 0)
            {
                if (vram >= 15500) budget = hw.DxgiBudgetMb - 500;
                else if (vram >= 11000) budget = hw.DxgiBudgetMb - 400;
                else if (vram >= 9500) budget = hw.DxgiBudgetMb - 500;
                else budget = hw.DxgiBudgetMb - 900; // keep ~900 MB headroom under DXGI budget on <= 8 GB cards without triggering false level-2 mip thinning
            }
            else
            {
                if (vram >= 15500) budget = vram - 1400;
                else if (vram >= 11000) budget = vram - 1200;
                else budget = vram - 1800;
            }
            r.CardBudgetMb = Math.Max(3500, Math.Min(sliderTop, Round100(budget)));
            r.CompactVram = vram >= 11000 ? "0" : (vram >= 9500 ? "default" : "1");
            // Xbox Series X (with automatic 8 GB VRAM optimization in the runtime) delivers
            // dramatically cleaner RTGI, reflections, shadows, and distant LODs on >= 7.5 GB GPUs
            // with >= 14 GB system RAM; use Series S on 6 GB cards or low-RAM hosts.
            r.ConsoleProfile = (vram >= 7500 && hw.RamGb >= 14 && gpuScore >= 36) ? "series-x" : "series-s";

            // Upscaler + Model: Preset K (Transformer) on RTX 40/50 (FP8 Tensor Cores);
            // CNN Preset E on RTX 20/30 (Ampere/Turing) saves ~1.36 ms/frame with razor-sharp
            // detail alongside SVGF + RCAS 0.25 (Preset K remains selectable in UI).
            r.Upscaler = BestUpscaler(hw);
            r.DlssPreset = r.Upscaler == "dlss" ? (hw.IsRtx4050 ? "K" : "E") : "default";
            if (eff >= 54.0) r.UpscalerMode = "quality";
            else if (eff >= 42.0 && !(targetMp >= 4.2 && vram < 10000)) r.UpscalerMode = "balanced";
            else r.UpscalerMode = "performance";
            r.Sharpening = r.UpscalerMode == "performance" ? "0.3" : "0.2";

            // Base quality tier from effective GPU headroom + VRAM capacity.
            int tier;
            if (eff >= 65.0 && vram >= 15000) tier = 3; // Ultra
            else if ((eff >= 48.0 && vram >= 10000) || (eff >= 52.0 && vram >= 7500 && targetMp <= 3.0)) tier = 2; // High
            else if (eff >= 34.0 && vram >= 7500) tier = 1; // Medium (High-Clarity tuned)
            else tier = 0; // Low

            if ((hw.Threads < 8 || hw.RamGb < 12) && tier > 1) tier = 1;
            else if ((hw.Threads < 6 || hw.RamGb < 10) && tier > 0) tier = 0;

            string[] tierNames = { "Low", "Medium", "High", "Ultra" };
            r.Tier = tier;
            r.TierName = tierNames[tier];

            // Textures & characters: NEVER drop full textures on >= 7.5 GB GPUs.
            // Keep ped textures at engine-managed default on 8 GB cards to save ~400 MB VRAM
            // and prevent WDDM spillover in dense city traffic / with Lossless Scaling.
            r.TextureDetail = vram >= 7500 ? "full" : "1 level down";
            if (vram >= 15000 && tier >= 2) r.PedTextureQuality = "ultra";
            else if (vram >= 10000) r.PedTextureQuality = "high";
            else if (vram >= 7500) r.PedTextureQuality = "default";
            else r.PedTextureQuality = "medium";

            // Draw distance & world population scaled to CPU threads and RAM.
            if (tier >= 3 && hw.Threads >= 12 && hw.RamGb >= 16) r.DrawScale = "125%";
            else if (tier >= 1) r.DrawScale = "100%";
            else r.DrawScale = "90%";

            if (hw.Threads >= 10 && hw.RamGb >= 15) { r.CrowdDensity = "100%"; r.TrafficDensity = "100%"; }
            else if (hw.Threads >= 8 && hw.RamGb >= 12) { r.CrowdDensity = "85%"; r.TrafficDensity = "85%"; }
            else { r.CrowdDensity = "75%"; r.TrafficDensity = "75%"; }

            // Lighting, GI, shadows, skin SSS, foliage & distant streaming:
            // Carefully balanced so 8 GB cards avoid VRAM spillover while 12-32 GB cards shine.
            if (tier >= 3)
            {
                r.LightingQuality = "ultra";
                r.GiQuality = "ultra";
                r.DirectionalShadowQuality = "ultra";
                r.SoftShadowQuality = "ultra";
                r.SssQuality = "ultra";
                r.AlphaTransmission = "ultra";
                r.TreeQuality = "ultra";
                r.DecalQuality = "ultra";
                r.ImposterQuality = "ultra";
                r.TextureStreamingQuality = vram >= 14500 ? "high" : "default";
                r.MaxTexUpgrades = "20";
                r.WorldHeightShadowQuality = "3";
            }
            else if (tier == 2)
            {
                r.LightingQuality = "high";
                r.GiQuality = "high";
                r.DirectionalShadowQuality = "high";
                r.SoftShadowQuality = "high";
                r.SssQuality = "high";
                r.AlphaTransmission = "high";
                r.TreeQuality = "high";
                r.DecalQuality = "high";
                r.ImposterQuality = vram >= 10500 ? "high" : "default";
                r.TextureStreamingQuality = vram >= 10500 ? "high" : "default";
                r.MaxTexUpgrades = vram >= 10500 ? "20" : "default";
                r.WorldHeightShadowQuality = "2";
            }
            else if (tier == 1)
            {
                // Sweet spot (e.g. RTX 3060 Ti 8GB @ 3440x1440 UW): crisp full textures,
                // DLSS Preset K, balanced lighting/SSS/foliage + Auto-High skyline imposters,
                // zero 8 GB VRAM spillover and high raw FPS in dense city driving.
                r.LightingQuality = (eff >= 48.0 && vram >= 10000) ? "high" : "default";
                r.GiQuality = "default";
                r.DirectionalShadowQuality = "default";
                r.SoftShadowQuality = "default";
                r.SssQuality = eff >= 38.0 ? "medium" : "default";
                r.AlphaTransmission = eff >= 38.0 ? "medium" : "default";
                r.TreeQuality = "default";
                r.DecalQuality = "default";
                r.ImposterQuality = "default";           // runtime Auto-High
                r.TextureStreamingQuality = "default";   // runtime Auto-Medium on 8 GB (zero mip popping)
                r.MaxTexUpgrades = "default";            // runtime Auto-10
                r.WorldHeightShadowQuality = "default";  // runtime Auto-2
            }
            else
            {
                r.LightingQuality = "default";
                r.GiQuality = "default";
                r.DirectionalShadowQuality = "default";
                r.SoftShadowQuality = "default";
                r.SssQuality = "default";
                r.AlphaTransmission = "default";
                r.TreeQuality = "default";
                r.DecalQuality = "default";
                r.ImposterQuality = "default";
                r.TextureStreamingQuality = "default";
                r.MaxTexUpgrades = "default";
                r.WorldHeightShadowQuality = "default";
            }

            // Frame Generation: check ACTUAL installed DLLs (never pick DLSS FG without Streamline DLLs!).
            // Default NVIDIA RTX 20/30/40/50 cards to Streamline DLSS FG + MFG Unlocker when present.
            if (hw.IsNvidiaRtx && hw.HasDlssFg && hw.HasMfgUnlocker && vram >= 5500)
            {
                r.FrameGeneration = (vram >= 7500 && gpuScore >= 55 && hw.RefreshHz >= 120) ? "3x" : "2x";
                r.FrameGenerator = "dlss";
                r.MfgUnlocker = "1";
            }
            else if (hw.IsRtx4050 && hw.HasDlssFg && vram >= 7500)
            {
                r.FrameGeneration = "2x";
                r.FrameGenerator = "dlss";
                r.MfgUnlocker = "0";
            }
            else if (gpuScore >= 36 && vram >= 7500 && hw.HasFsrFg)
            {
                r.FrameGeneration = "2x";
                r.FrameGenerator = "fsr";
                r.MfgUnlocker = "0";
            }
            else if (hw.IsIntel && gpuScore >= 40 && vram >= 7500 && hw.HasXeSSFg)
            {
                r.FrameGeneration = "2x";
                r.FrameGenerator = "xess";
                r.MfgUnlocker = "0";
            }
            else
            {
                r.FrameGeneration = "off";
                r.FrameGenerator = "default";
                r.MfgUnlocker = "0";
            }

            // Frame rate cap: 30 raw + 2x FG = locked 60 FPS with VBlank pacing on most PCs;
            // only unlock 60 raw on true flagship rigs with high-refresh monitors (>= 100 Hz).
            if (r.FrameGeneration != "off")
                r.FrameRate = (eff >= 72.0 && hw.RefreshHz >= 100) ? "60" : "30";
            else
                r.FrameRate = eff >= 58.0 ? "60" : "30";

            // Vibrance: NVIDIA RTX uses RTX Dynamic Vibrance; AMD/Intel/GTX use built-in Dynamic 0-FPS shader vibrance.
            if (hw.IsNvidiaRtx)
            {
                r.RtxDynamicVibrance = "1";
                r.InGameVibrance = "default";
            }
            else
            {
                r.RtxDynamicVibrance = "0";
                r.InGameVibrance = "dynamic:0.45";
            }

            // Audio stability: 80 ms buffer on <= 12-thread CPUs eliminates radio crackle under dense city load.
            r.AudioBufferMs = hw.Threads <= 12 ? "80" : "default";
            return r;
        }
    }
}
