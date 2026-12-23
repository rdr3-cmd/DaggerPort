// Lossless Scaling 3.x companion integration for Dagger Launcher.
// Handles local ZIP installation, existing-install discovery, Settings.xml
// profile synchronization for dagger.exe, and coordinated tray launch/exit.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.IO.Compression;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Xml;

namespace Dagger.Launcher
{
    static class LosslessScaling
    {
        [StructLayout(LayoutKind.Sequential)]
        struct LUID { public uint LowPart; public int HighPart; }
        [StructLayout(LayoutKind.Sequential)]
        struct DISPLAYCONFIG_PATH_SOURCE_INFO { public LUID adapterId; public uint id; public uint modeInfoIdx; public uint statusFlags; }
        [StructLayout(LayoutKind.Sequential)]
        struct DISPLAYCONFIG_RATIONAL { public uint Numerator; public uint Denominator; }
        [StructLayout(LayoutKind.Sequential)]
        struct DISPLAYCONFIG_PATH_TARGET_INFO
        {
            public LUID adapterId; public uint id; public uint modeInfoIdx; public uint outputTechnology;
            public uint rotation; public uint scaling; public DISPLAYCONFIG_RATIONAL refreshRate;
            public uint scanLineOrdering; public bool targetAvailable; public uint statusFlags;
        }
        [StructLayout(LayoutKind.Sequential)]
        struct DISPLAYCONFIG_PATH_INFO { public DISPLAYCONFIG_PATH_SOURCE_INFO sourceInfo; public DISPLAYCONFIG_PATH_TARGET_INFO targetInfo; public uint flags; }
        [StructLayout(LayoutKind.Sequential)]
        struct DISPLAYCONFIG_MODE_INFO
        {
            public uint infoType; public uint id; public LUID adapterId;
            [MarshalAs(UnmanagedType.ByValArray, SizeConst = 48)] public byte[] raw;
        }
        [StructLayout(LayoutKind.Sequential)]
        struct DISPLAYCONFIG_DEVICE_INFO_HEADER { public int type; public uint size; public LUID adapterId; public uint id; }
        [StructLayout(LayoutKind.Sequential)]
        struct DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO
        {
            public DISPLAYCONFIG_DEVICE_INFO_HEADER header;
            public uint value;
            public int colorEncoding;
            public uint bitsPerColorChannel;
        }

        [DllImport("user32.dll")]
        static extern int GetDisplayConfigBufferSizes(uint flags, out uint numPath, out uint numMode);
        [DllImport("user32.dll")]
        static extern int QueryDisplayConfig(uint flags, ref uint numPath, [Out] DISPLAYCONFIG_PATH_INFO[] paths, ref uint numMode, [Out] DISPLAYCONFIG_MODE_INFO[] modes, IntPtr topo);
        [DllImport("user32.dll")]
        static extern int DisplayConfigGetDeviceInfo(ref DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO info);

        /// <summary>
        /// Queries Windows DisplayConfig live to check if Windows HDR / Advanced Color
        /// is currently enabled on any active display. Lossless Scaling MUST enable
        /// HdrSupport whenever Windows HDR is active, even for SDR games, otherwise
        /// colors and brightness blow out and shift unstably.
        /// </summary>
        public static bool IsWindowsHdrEnabled()
        {
            try
            {
                uint pc, mc;
                if (GetDisplayConfigBufferSizes(2 /* QDC_ONLY_ACTIVE_PATHS */, out pc, out mc) != 0 || pc == 0)
                    return false;
                var paths = new DISPLAYCONFIG_PATH_INFO[pc];
                var modes = new DISPLAYCONFIG_MODE_INFO[mc];
                if (QueryDisplayConfig(2, ref pc, paths, ref mc, modes, IntPtr.Zero) != 0)
                    return false;
                for (int i = 0; i < pc; i++)
                {
                    var info = new DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO();
                    info.header.type = 9; // DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO
                    info.header.size = (uint)Marshal.SizeOf(typeof(DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO));
                    info.header.adapterId = paths[i].targetInfo.adapterId;
                    info.header.id = paths[i].targetInfo.id;
                    if (DisplayConfigGetDeviceInfo(ref info) == 0)
                    {
                        bool enabled = (info.value & 2u) != 0;
                        if (enabled) return true;
                    }
                }
            }
            catch { }
            return false;
        }

        public const string ProfileTitle = "DaggerPort (GTA Vi)";

        public static string InstallDir
        {
            get { return Paths.P("tools", "LosslessScaling"); }
        }

        public static string InstalledExe
        {
            get { return Path.Combine(InstallDir, "LosslessScaling.exe"); }
        }

        public static string SettingsXmlPath
        {
            get
            {
                string localApp = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
                return Path.Combine(localApp, "Lossless Scaling", "Settings.xml");
            }
        }

        public static string ResolveGameExe()
        {
            if (File.Exists(Paths.Exe)) return Path.GetFullPath(Paths.Exe);
            string beside = Paths.P("dagger.exe");
            if (File.Exists(beside)) return Path.GetFullPath(beside);
            return Path.GetFullPath(Paths.Exe);
        }

        /// <summary>
        /// Locates LosslessScaling.exe in order: user custom path, local portable tools folder,
        /// and common Steam library folders.
        /// </summary>
        public static string FindExe(IniFile launcher)
        {
            if (launcher != null)
            {
                string custom = launcher.Get("ls_exe_path", "");
                if (!string.IsNullOrWhiteSpace(custom) && File.Exists(custom))
                    return Path.GetFullPath(custom);
            }

            if (File.Exists(InstalledExe))
                return Path.GetFullPath(InstalledExe);

            string[] steamCandidates =
            {
                @"C:\Program Files (x86)\Steam\steamapps\common\Lossless Scaling\LosslessScaling.exe",
                @"C:\Program Files\Steam\steamapps\common\Lossless Scaling\LosslessScaling.exe",
                @"D:\SteamLibrary\steamapps\common\Lossless Scaling\LosslessScaling.exe",
                @"E:\SteamLibrary\steamapps\common\Lossless Scaling\LosslessScaling.exe",
                @"F:\SteamLibrary\steamapps\common\Lossless Scaling\LosslessScaling.exe"
            };
            foreach (string c in steamCandidates)
            {
                if (File.Exists(c)) return c;
            }
            return null;
        }

        /// <summary>
        /// Searches the launcher root and tools directory for a user-supplied
        /// Lossless Scaling ZIP archive (e.g. Lossless-Scaling-3.3.zip).
        /// </summary>
        public static string FindInstallerZip()
        {
            var dirs = new[] { Paths.Root, Paths.P("tools") };
            var found = new List<string>();
            foreach (string dir in dirs)
            {
                if (!Directory.Exists(dir)) continue;
                try
                {
                    foreach (string f in Directory.GetFiles(dir, "*.zip", SearchOption.TopDirectoryOnly))
                    {
                        string name = Path.GetFileName(f);
                        if (name.IndexOf("lossless", StringComparison.OrdinalIgnoreCase) >= 0)
                            found.Add(f);
                    }
                }
                catch { }
            }
            if (found.Count == 0) return null;
            return found
                .OrderByDescending(p => Path.GetFileName(p), StringComparer.OrdinalIgnoreCase)
                .First();
        }

        public static string GetInstalledVersion(string exePath)
        {
            if (string.IsNullOrEmpty(exePath) || !File.Exists(exePath)) return "";
            try
            {
                var vi = FileVersionInfo.GetVersionInfo(exePath);
                if (!string.IsNullOrWhiteSpace(vi.ProductVersion)) return vi.ProductVersion.Trim();
                if (!string.IsNullOrWhiteSpace(vi.FileVersion)) return vi.FileVersion.Trim();
            }
            catch { }
            return "3.x";
        }

        public static bool IsRunning()
        {
            try { return Process.GetProcessesByName("LosslessScaling").Length > 0; }
            catch { return false; }
        }

        public static void StopRunning()
        {
            try
            {
                foreach (var p in Process.GetProcessesByName("LosslessScaling"))
                {
                    try
                    {
                        if (!p.HasExited)
                        {
                            p.CloseMainWindow();
                            if (!p.WaitForExit(1200))
                                p.Kill();
                        }
                    }
                    catch { }
                    finally { p.Dispose(); }
                }
            }
            catch { }
        }

        /// <summary>
        /// Extracts a user-provided Lossless Scaling ZIP archive cleanly into tools\LosslessScaling.
        /// Supports both flat archives and archives wrapped in a top-level folder (e.g. "Lossless Scaling/").
        /// </summary>
        public static bool InstallFromZip(string zipPath, IniFile launcher, out string installedExe, out string error)
        {
            installedExe = null;
            error = null;
            if (string.IsNullOrWhiteSpace(zipPath) || !File.Exists(zipPath))
            {
                error = "ZIP archive not found.";
                return false;
            }

            string tmpDir = Paths.P("tools", "_ls_install_tmp_" + Guid.NewGuid().ToString("N").Substring(0, 8));
            try
            {
                // Validate archive contains LosslessScaling.exe before touching existing install.
                string exeEntry = null;
                using (var archive = ZipFile.OpenRead(zipPath))
                {
                    foreach (var entry in archive.Entries)
                    {
                        if (string.Equals(entry.Name, "LosslessScaling.exe", StringComparison.OrdinalIgnoreCase))
                        {
                            exeEntry = entry.FullName;
                            break;
                        }
                    }
                }
                if (exeEntry == null)
                {
                    error = "Selected ZIP does not contain LosslessScaling.exe.";
                    return false;
                }

                StopRunning();
                System.Threading.Thread.Sleep(250);

                Directory.CreateDirectory(tmpDir);
                ZipFile.ExtractToDirectory(zipPath, tmpDir);

                // Locate the folder containing LosslessScaling.exe inside the extracted tree.
                string extractedExe = Directory.GetFiles(tmpDir, "LosslessScaling.exe", SearchOption.AllDirectories)
                    .FirstOrDefault();
                if (extractedExe == null)
                {
                    error = "Extraction completed, but LosslessScaling.exe was not found.";
                    return false;
                }
                string sourceRoot = Path.GetDirectoryName(extractedExe);

                if (Directory.Exists(InstallDir))
                    Directory.Delete(InstallDir, true);
                Directory.CreateDirectory(Path.GetDirectoryName(InstallDir));

                // Move if same volume, otherwise recursive copy.
                try
                {
                    Directory.Move(sourceRoot, InstallDir);
                }
                catch
                {
                    CopyDirectory(sourceRoot, InstallDir);
                }

                if (!File.Exists(InstalledExe))
                {
                    error = "LosslessScaling.exe missing after installation.";
                    return false;
                }

                installedExe = Path.GetFullPath(InstalledExe);
                if (launcher != null)
                {
                    launcher.Set("ls_exe_path", installedExe);
                }
                return true;
            }
            catch (Exception ex)
            {
                error = ex.Message;
                return false;
            }
            finally
            {
                try { if (Directory.Exists(tmpDir)) Directory.Delete(tmpDir, true); } catch { }
            }
        }

        public static bool UninstallLocal(IniFile launcher, out string error)
        {
            error = null;
            try
            {
                StopRunning();
                System.Threading.Thread.Sleep(250);
                if (Directory.Exists(InstallDir))
                    Directory.Delete(InstallDir, true);
                if (launcher != null)
                {
                    string cur = launcher.Get("ls_exe_path", "");
                    if (cur.StartsWith(InstallDir, StringComparison.OrdinalIgnoreCase))
                        launcher.Set("ls_exe_path", "");
                    launcher.Set("ls_enabled", "0");
                }
                return true;
            }
            catch (Exception ex)
            {
                error = ex.Message;
                return false;
            }
        }

        static void CopyDirectory(string src, string dst)
        {
            Directory.CreateDirectory(dst);
            foreach (string file in Directory.GetFiles(src))
            {
                File.Copy(file, Path.Combine(dst, Path.GetFileName(file)), true);
            }
            foreach (string dir in Directory.GetDirectories(src))
            {
                CopyDirectory(dir, Path.Combine(dst, Path.GetFileName(dir)));
            }
        }

        /// <summary>
        /// Synchronizes the dedicated DaggerPort profile in %LocalAppData%\Lossless Scaling\Settings.xml
        /// while preserving all existing Lossless Scaling global settings and other game profiles.
        /// </summary>
        public static bool SyncProfile(IniFile launcher, IniFile settings, out string error)
        {
            error = null;
            try
            {
                string xmlPath = SettingsXmlPath;
                Directory.CreateDirectory(Path.GetDirectoryName(xmlPath));

                var doc = new XmlDocument();
                if (File.Exists(xmlPath))
                {
                    try { doc.Load(xmlPath); }
                    catch { doc.LoadXml(DefaultSettingsXml); }
                }
                else
                {
                    doc.LoadXml(DefaultSettingsXml);
                }

                XmlElement root = doc.DocumentElement;
                if (root == null || root.Name != "Settings")
                {
                    doc.LoadXml(DefaultSettingsXml);
                    root = doc.DocumentElement;
                }

                // Keep Lossless Scaling cleanly in the tray when auto-launched with -StartMinimized.
                SetOrAddElement(doc, root, "MinimizeToTray", "true");

                XmlElement profiles = root["GameProfiles"];
                if (profiles == null)
                {
                    profiles = doc.CreateElement("GameProfiles");
                    root.AppendChild(profiles);
                }

                string targetExe = ResolveGameExe();

                // Find existing DaggerPort profile by Title or matching dagger.exe Path.
                XmlElement profile = null;
                foreach (XmlNode node in profiles.ChildNodes)
                {
                    var el = node as XmlElement;
                    if (el == null || el.Name != "Profile") continue;
                    string t = el["Title"] != null ? el["Title"].InnerText : "";
                    string p = el["Path"] != null ? el["Path"].InnerText : "";
                    if (string.Equals(t, ProfileTitle, StringComparison.OrdinalIgnoreCase)
                        || string.Equals(p, targetExe, StringComparison.OrdinalIgnoreCase)
                        || p.EndsWith(@"\dagger.exe", StringComparison.OrdinalIgnoreCase))
                    {
                        profile = el;
                        break;
                    }
                }
                if (profile == null)
                {
                    profile = doc.CreateElement("Profile");
                    profiles.AppendChild(profile);
                }

                string fgEngine = Sanitize(launcher.Get("ls_fg_engine", "LSFG3"), new[] { "LSFG3", "LSFG2", "LSFG1", "Off" }, "LSFG3");
                string fgMode = Sanitize(launcher.Get("ls_fg_mode", "FIXED"), new[] { "FIXED", "ADAPTIVE" }, "FIXED");
                string fgMult = Sanitize(launcher.Get("ls_fg_mult", "2"), new[] { "2", "3", "4" }, "2");
                string fgTarget = SanitizeInt(launcher.Get("ls_fg_target", "60"), 30, 240, 60);
                string flowScale = SanitizeInt(launcher.Get("ls_flow_scale", "65"), 25, 100, 65);
                bool perfMode = launcher.Get("ls_perf_mode", "0") == "1";
                string scalingType = Sanitize(launcher.Get("ls_scaling_type", "Off"), new[] { "Off", "LS1", "FSR", "NIS", "BicubicCAS", "Integer" }, "Off");
                string captureApi = Sanitize(launcher.Get("ls_capture_api", "DXGI"), new[] { "DXGI", "WGC", "GDI" }, "DXGI");
                string queueTarget = Sanitize(launcher.Get("ls_queue_target", "0"), new[] { "0", "1", "2" }, "0");
                string maxLatency = SanitizeInt(launcher.Get("ls_max_latency", "1"), 1, 10, 1);
                string syncMode = Sanitize(launcher.Get("ls_sync_mode", "DEFAULT"), new[] { "DEFAULT", "OFF", "VSYNC", "VSYNC2", "VSYNC3" }, "DEFAULT");
                bool autoScale = launcher.Get("ls_auto_scale", "1") != "0";
                string autoDelay = SanitizeInt(launcher.Get("ls_auto_delay", "4"), 1, 15, 4);
                bool gsync = launcher.Get("ls_gsync", "1") != "0";
                bool drawFps = launcher.Get("ls_draw_fps", "1") != "0";
                string hdrPref = launcher.Get("ls_hdr_support", "auto");
                bool winHdr = IsWindowsHdrEnabled();
                bool gameHdr = settings != null && string.Equals(settings.Get("hdr", "off"), "on", StringComparison.OrdinalIgnoreCase);
                bool hdrOn = hdrPref == "1" ? true : (hdrPref == "0" ? false : (winHdr || gameHdr));

                var fields = new Dictionary<string, string>
                {
                    { "Title", ProfileTitle },
                    { "Path", targetExe },
                    { "AutoScale", autoScale ? "true" : "false" },
                    { "AutoScaleDelay", autoDelay },
                    { "ScalingMode", "Auto" },
                    { "ScalingFitMode", "AspectRatio" },
                    { "ScaleFactor", "1.5" },
                    { "ResizeBeforeScaling", "false" },
                    { "WindowedMode", "false" },
                    { "ScalingType", scalingType },
                    { "FSRType", "ORIGINAL" },
                    { "LS1Type", "BALANCED" },
                    { "LSFG2Mode", fgMult == "4" ? "X4" : fgMult == "3" ? "X3" : "X2" },
                    { "LSFG3Mode1", fgMode },
                    { "LSFG3Multiplier", fgMult },
                    { "LSFG3Target", fgTarget },
                    { "LSFGFlowScale", flowScale },
                    { "LSFGSize", perfMode ? "PERFORMANCE" : "BALANCED" },
                    { "Anime4kType", "S" },
                    { "Sharpness", "5" },
                    { "LS1Sharpness", "1" },
                    { "VRS", "false" },
                    { "FrameGeneration", fgEngine },
                    { "ClipCursor", "true" },
                    { "AdjustCursorSpeed", "false" },
                    { "HideCursor", "false" },
                    { "ScaleCursor", "false" },
                    { "SyncMode", syncMode },
                    { "MaxFrameLatency", maxLatency },
                    { "GsyncSupport", gsync ? "true" : "false" },
                    { "HdrSupport", hdrOn ? "true" : "false" },
                    { "DrawFps", drawFps ? "true" : "false" },
                    { "CaptureApi", captureApi },
                    { "QueueTarget", queueTarget },
                    { "PreferredGpuId", "0" },
                    { "OutputDisplayId", "0" },
                    { "CropInput", "false" },
                    { "CropInputLeft", "0" },
                    { "CropInputTop", "0" },
                    { "CropInputRight", "0" },
                    { "CropInputBottom", "0" },
                    { "MultiDisplayMode", "false" }
                };

                foreach (var kv in fields)
                    SetOrAddElement(doc, profile, kv.Key, kv.Value);

                // Atomic save to prevent corrupting Lossless Scaling's config.
                string tmp = xmlPath + ".tmp";
                using (var writer = new XmlTextWriter(tmp, new UTF8Encoding(false)) { Formatting = Formatting.Indented })
                {
                    doc.Save(writer);
                }
                if (File.Exists(xmlPath)) File.Delete(xmlPath);
                File.Move(tmp, xmlPath);
                return true;
            }
            catch (Exception ex)
            {
                error = ex.Message;
                return false;
            }
        }

        /// <summary>
        /// Syncs the DaggerPort profile and starts (or restarts so the updated profile loads)
        /// LosslessScaling.exe minimized to tray.
        /// </summary>
        public static bool EnsureLaunchedForGame(IniFile launcher, IniFile settings, out bool startedByUs, out string error)
        {
            startedByUs = false;
            error = null;
            string exe = FindExe(launcher);
            if (string.IsNullOrEmpty(exe) || !File.Exists(exe))
            {
                error = "Lossless Scaling is enabled but not installed. Install it from the Lossless Scaling tab first.";
                return false;
            }

            // Stop an already-running instance before saving Settings.xml so it does not overwrite
            // our synced profile on shutdown and reloads the exact DaggerPort profile cleanly.
            if (IsRunning())
            {
                StopRunning();
                System.Threading.Thread.Sleep(300);
            }

            if (!SyncProfile(launcher, settings, out error))
                return false;

            try
            {
                var psi = new ProcessStartInfo(exe, "-StartMinimized")
                {
                    UseShellExecute = true,
                    WorkingDirectory = Path.GetDirectoryName(exe)
                };
                Process.Start(psi);
                startedByUs = true;
                // Give Lossless Scaling's tray & AutoScale window hook time to initialize.
                System.Threading.Thread.Sleep(650);
                return true;
            }
            catch (Exception ex)
            {
                error = "Could not start Lossless Scaling: " + ex.Message;
                return false;
            }
        }

        public static bool OpenUi(IniFile launcher, IniFile settings, out string error)
        {
            error = null;
            string exe = FindExe(launcher);
            if (string.IsNullOrEmpty(exe) || !File.Exists(exe))
            {
                error = "Lossless Scaling is not installed yet.";
                return false;
            }
            if (!IsRunning())
            {
                string syncErr;
                SyncProfile(launcher, settings, out syncErr);
            }
            try
            {
                Process.Start(new ProcessStartInfo(exe)
                {
                    UseShellExecute = true,
                    WorkingDirectory = Path.GetDirectoryName(exe)
                });
                return true;
            }
            catch (Exception ex)
            {
                error = ex.Message;
                return false;
            }
        }

        static void SetOrAddElement(XmlDocument doc, XmlElement parent, string name, string value)
        {
            XmlElement el = parent[name];
            if (el == null)
            {
                el = doc.CreateElement(name);
                parent.AppendChild(el);
            }
            el.InnerText = value;
        }

        static string Sanitize(string val, string[] allowed, string fallback)
        {
            if (string.IsNullOrWhiteSpace(val)) return fallback;
            foreach (string a in allowed)
                if (string.Equals(a, val.Trim(), StringComparison.OrdinalIgnoreCase)) return a;
            return fallback;
        }

        static string SanitizeInt(string val, int min, int max, int fallback)
        {
            int n;
            if (!int.TryParse(val, NumberStyles.Integer, CultureInfo.InvariantCulture, out n)) n = fallback;
            if (n < min) n = min;
            if (n > max) n = max;
            return n.ToString(CultureInfo.InvariantCulture);
        }

        const string DefaultSettingsXml =
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n" +
            "<Settings xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\">\r\n" +
            "  <WindowMaximized>false</WindowMaximized>\r\n" +
            "  <WindowHeight>650</WindowHeight>\r\n" +
            "  <WindowWidth>1150</WindowWidth>\r\n" +
            "  <ProfileListWidth>250</ProfileListWidth>\r\n" +
            "  <Hotkey>S</Hotkey>\r\n" +
            "  <HotkeyModifierKeys>Alt Control</HotkeyModifierKeys>\r\n" +
            "  <MinimizeToTray>true</MinimizeToTray>\r\n" +
            "  <CloseToTray>false</CloseToTray>\r\n" +
            "  <Language>System</Language>\r\n" +
            "  <Theme>System</Theme>\r\n" +
            "  <GameProfiles>\r\n" +
            "    <Profile>\r\n" +
            "      <Title>Default</Title>\r\n" +
            "      <AutoScale>false</AutoScale>\r\n" +
            "      <AutoScaleDelay>0</AutoScaleDelay>\r\n" +
            "      <ScalingMode>Auto</ScalingMode>\r\n" +
            "      <ScalingFitMode>AspectRatio</ScalingFitMode>\r\n" +
            "      <ScaleFactor>1.5</ScaleFactor>\r\n" +
            "      <ScalingType>Off</ScalingType>\r\n" +
            "      <FrameGeneration>Off</FrameGeneration>\r\n" +
            "      <CaptureApi>WGC</CaptureApi>\r\n" +
            "      <SyncMode>DEFAULT</SyncMode>\r\n" +
            "      <DrawFps>true</DrawFps>\r\n" +
            "    </Profile>\r\n" +
            "  </GameProfiles>\r\n" +
            "</Settings>";
    }
}
