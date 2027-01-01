// Dagger Launcher - settings and launch front end for the Dagger runtime (dagger-rs).
// Build: launcher\build.cmd (uses the C# compiler that ships with Windows / .NET Framework 4).
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Markup;
using System.Windows.Media;
using System.Windows.Media.Effects;
using System.Windows.Threading;

namespace Dagger.Launcher
{
    static class Program
    {
        [STAThread]
        static void Main()
        {
            var app = new Application();
            app.Resources = (ResourceDictionary)XamlReader.Parse(Theme.Xaml);
            app.Run(new MainWindow());
        }
    }

    // ---------------------------------------------------------------- ini files
    class IniFile
    {
        public readonly string Path;
        readonly List<string> lines;
        public IniFile(string path)
        {
            Path = path;
            lines = File.Exists(path) ? File.ReadAllLines(path).ToList() : new List<string>();
        }
        int Find(string key)
        {
            for (int i = 0; i < lines.Count; i++)
            {
                string t = lines[i].TrimStart();
                if (t.StartsWith(";") || t.StartsWith("#") || t.StartsWith("[")) continue;
                int eq = t.IndexOf('=');
                if (eq <= 0) continue;
                if (string.Equals(t.Substring(0, eq).Trim(), key, StringComparison.OrdinalIgnoreCase)) return i;
            }
            return -1;
        }
        public string Get(string key, string fallback)
        {
            int i = Find(key);
            if (i < 0) return fallback;
            string t = lines[i];
            return t.Substring(t.IndexOf('=') + 1).Trim();
        }
        public void Set(string key, string value)
        {
            int i = Find(key);
            string line = key + " = " + value;
            if (i >= 0) lines[i] = line; else lines.Add(line);
        }
        public IEnumerable<KeyValuePair<string, string>> Pairs()
        {
            foreach (var l in lines)
            {
                string t = l.Trim();
                if (t.Length == 0 || t.StartsWith(";") || t.StartsWith("#") || t.StartsWith("[")) continue;
                int eq = t.IndexOf('=');
                if (eq <= 0) continue;
                yield return new KeyValuePair<string, string>(t.Substring(0, eq).Trim(), t.Substring(eq + 1).Trim());
            }
        }
        public void Save()
        {
            Directory.CreateDirectory(System.IO.Path.GetDirectoryName(Path));
            string tmp = Path + ".tmp";
            File.WriteAllLines(tmp, lines.ToArray(), new UTF8Encoding(false));
            if (File.Exists(Path)) File.Delete(Path);
            File.Move(tmp, Path);
        }
    }

    // ---------------------------------------------------------------- paths
    static class Paths
    {
        public static readonly string Root = FindRoot();
        static string FindRoot()
        {
            string exeLoc = null;
            try { exeLoc = System.IO.Path.GetDirectoryName(System.Reflection.Assembly.GetExecutingAssembly().Location); } catch { }
            string d = !string.IsNullOrEmpty(exeLoc) ? exeLoc : AppDomain.CurrentDomain.BaseDirectory;
            for (int i = 0; i < 4 && d != null; i++)
            {
                if (Directory.Exists(System.IO.Path.Combine(d, "dagger-rs"))) return d;
                d = System.IO.Path.GetDirectoryName(d.TrimEnd('\\'));
            }
            return !string.IsNullOrEmpty(exeLoc) ? exeLoc : AppDomain.CurrentDomain.BaseDirectory;
        }
        public static string P(params string[] parts) { return System.IO.Path.Combine(new[] { Root }.Concat(parts).ToArray()); }
        public static string Exe
        {
            get
            {
                string dev = P("dagger-rs", "target", "release", "dagger.exe");
                if (File.Exists(dev)) return dev;
                string portable = P("dagger.exe");
                return File.Exists(portable) ? portable : dev;
            }
        }
        public static string Bindings
        {
            get
            {
                string exeDir = System.IO.Path.GetDirectoryName(Exe);
                if (!string.IsNullOrEmpty(exeDir)) return System.IO.Path.Combine(exeDir, "bindings.ini");
                return P("bindings.ini");
            }
        }
        public static string Data { get { return P("rs-data"); } }
        public static string Cache { get { return P("rs-cache"); } }
        public static string Replace { get { return P("dagger-rs", "target", "shader-replace"); } }
        public static string Settings { get { return P("rs-data", "7952987A", "settings.ini"); } }
        public static string Launcher { get { return P("dagger-launcher.ini"); } }
        public static string Logs { get { return P("logs"); } }
    }

    // ---------------------------------------------------------------- per-app volume (Windows Core Audio)
    static class AppVolume
    {
        [ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")] class MMDeviceEnumerator { }
        [ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface IMMDeviceEnumerator
        {
            int NotImpl1();
            [PreserveSig] int GetDefaultAudioEndpoint(int dataFlow, int role, out IMMDevice device);
        }
        [ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface IMMDevice
        {
            [PreserveSig] int Activate(ref Guid iid, int clsCtx, IntPtr p, [MarshalAs(UnmanagedType.IUnknown)] out object o);
        }
        [ComImport, Guid("77AA99A0-1BD6-484F-8BC7-2C654C9A9B6F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface IAudioSessionManager2
        {
            int NotImpl1(); int NotImpl2();
            [PreserveSig] int GetSessionEnumerator(out IAudioSessionEnumerator e);
        }
        [ComImport, Guid("E2F5BB11-0570-40CA-ACDD-3AA01277DEE8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface IAudioSessionEnumerator
        {
            [PreserveSig] int GetCount(out int n);
            [PreserveSig] int GetSession(int i, out IAudioSessionControl2 s);
        }
        [ComImport, Guid("bfb7ff88-7239-4fc9-8fa2-07c950be9c6d"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface IAudioSessionControl2
        {
            int A1(); int A2(); int A3(); int A4(); int A5(); int A6(); int A7(); int A8(); int A9();
            int B1(); int B2();
            [PreserveSig] int GetProcessId(out uint pid);
        }
        [ComImport, Guid("87CE5498-68D6-44E5-9215-6DA47EF883D8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface ISimpleAudioVolume
        {
            [PreserveSig] int SetMasterVolume(float level, ref Guid ctx);
        }

        // Sets the volume of every audio session of process `pid`; returns how many it set.
        public static int Set(int pid, float level)
        {
            int set = 0;
            try
            {
                var en = (IMMDeviceEnumerator)new MMDeviceEnumerator();
                IMMDevice dev;
                if (en.GetDefaultAudioEndpoint(0, 1, out dev) != 0) return 0;
                Guid iid = typeof(IAudioSessionManager2).GUID;
                object o;
                if (dev.Activate(ref iid, 23, IntPtr.Zero, out o) != 0) return 0;
                var mgr = (IAudioSessionManager2)o;
                IAudioSessionEnumerator se;
                if (mgr.GetSessionEnumerator(out se) != 0) return 0;
                int n; se.GetCount(out n);
                for (int i = 0; i < n; i++)
                {
                    IAudioSessionControl2 c;
                    if (se.GetSession(i, out c) != 0 || c == null) continue;
                    uint p; c.GetProcessId(out p);
                    if (p != (uint)pid) continue;
                    var v = c as ISimpleAudioVolume;
                    if (v == null) continue;
                    Guid g = Guid.Empty;
                    if (v.SetMasterVolume(level, ref g) == 0) set++;
                }
            }
            catch { }
            return set;
        }
    }

    // ---------------------------------------------------------------- main window
    class MainWindow : Window
    {
        IniFile settings, bindings, launcher;
        readonly Dictionary<string, FrameworkElement> pages = new Dictionary<string, FrameworkElement>();
        readonly Dictionary<string, ToggleButton> navButtons = new Dictionary<string, ToggleButton>();
        Grid content;
        TextBlock status;
        Process game;
        SessionReport report;
        bool exporting;
        bool nvProfileChecked;
        StreamWriter gameLog;
        readonly object logLock = new object();
        DispatcherTimer volumeTimer;
        ComboBox presetBox;
        TextBlock hwSummaryText;
        TextBlock recSummaryText;
        TextBlock lsStatusTitle;
        TextBlock lsStatusDetail;
        TextBlock playLsChipText;
        Button lsInstallBtn;
        Button lsOpenBtn;
        Button lsUninstallBtn;
        bool lsInstalling;
        bool lsStartedByUs;
        bool applyingPreset;
        bool updatingUi;
        Process shaderPrepProc;
        bool shaderPrepCancelling;
        Stopwatch shaderPrepWatch;
        ProgressBar shaderPrepBar;
        TextBlock shaderPrepTitle;
        TextBlock shaderPrepDetail;
        TextBlock shaderCacheStats;
        Button shaderPrepStartBtn;
        Button shaderPrepCancelBtn;
        // Row & dependency management
        class RowHandle
        {
            public Grid Row;
            public Border Divider;
            public FrameworkElement Control;
            public Border LockBadge;
            public TextBlock LockText;
            public string SearchText;
        }
        readonly Dictionary<string, List<RowHandle>> boundRows = new Dictionary<string, List<RowHandle>>(StringComparer.OrdinalIgnoreCase);
        readonly List<RowHandle> engineFilterRows = new List<RowHandle>();
        readonly List<Border> engineSectionCards = new List<Border>();
        readonly List<TextBlock> engineSectionHeaders = new List<TextBlock>();
        bool syncingDeps;
        TextBlock pageHeaderTitle;
        TextBlock playProfileVal;
        TextBlock playUpscalerVal;
        TextBlock playFgVal;
        TextBlock playMemVal;
        readonly List<Action> refreshers = new List<Action>();
        readonly HardwareInfo hwInfo;

        public MainWindow()
        {
            Title = "GTA Vi";
            Width = 1120; Height = 735; MinWidth = 960; MinHeight = 620;
            WindowStartupLocation = WindowStartupLocation.CenterScreen;
            WindowStyle = WindowStyle.None; AllowsTransparency = true; ResizeMode = ResizeMode.CanResizeWithGrip;
            Background = Brushes.Transparent;
            hwInfo = HardwareProbe.Detect();
            LoadFiles();
            Content = BuildShell();
            // First-run auto-tuning: on a fresh install with no settings.ini yet,
            // apply exact hardware-matched, noise-free recommended settings once.
            if (!File.Exists(Paths.Settings))
            {
                ApplyRecommended(true);
            }
            SyncDependencies();
            ShowPage("Play");
        }

        void LoadFiles()
        {
            settings = new IniFile(Paths.Settings);
            bindings = new IniFile(Paths.Bindings);
            launcher = new IniFile(Paths.Launcher);
        }

        Brush B(string key) { return (Brush)Application.Current.Resources[key]; }

        UIElement BuildShell()
        {
            var outer = new Border { CornerRadius = new CornerRadius(14), Background = B("Bg"), BorderBrush = B("Line"), BorderThickness = new Thickness(1), ClipToBounds = true };
            var root = new Grid();
            root.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(240) });
            root.ColumnDefinitions.Add(new ColumnDefinition());
            outer.Child = root;

            // sidebar
            var side = new Border { Background = B("Side"), BorderBrush = B("Line"), BorderThickness = new Thickness(0, 0, 1, 0) };
            var sp = new DockPanel { LastChildFill = false };
            side.Child = sp;
            var brand = new StackPanel { Margin = new Thickness(24, 24, 20, 16) };
            DockPanel.SetDock(brand, Dock.Top);
            var brandRow = new StackPanel { Orientation = Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center };
            brandRow.Children.Add(new DaggerMark { Width = 28, Height = 44, Margin = new Thickness(0, 0, 12, 0), VerticalAlignment = VerticalAlignment.Center });
            var brandText = new StackPanel { VerticalAlignment = VerticalAlignment.Center };
            brandText.Children.Add(new TextBlock { Text = "GTA Vi", FontSize = 26, FontWeight = FontWeights.Black, Foreground = B("Text"), FontFamily = new FontFamily("Segoe UI Black"), Margin = new Thickness(0, -2, 0, 0) });
            brandText.Children.Add(new TextBlock { Text = "DAGGERPORT  ·  v2.4", FontSize = 10, FontWeight = FontWeights.Bold, Foreground = B("Accent"), Margin = new Thickness(1, 1, 0, 0) });
            brandRow.Children.Add(brandText);
            brand.Children.Add(brandRow);
            sp.Children.Add(brand);

            Action<string> addNavGroup = delegate(string groupTitle)
            {
                var lbl = new TextBlock
                {
                    Text = groupTitle,
                    FontSize = 10,
                    FontWeight = FontWeights.Bold,
                    Foreground = B("Muted"),
                    Margin = new Thickness(26, 12, 16, 4)
                };
                DockPanel.SetDock(lbl, Dock.Top);
                sp.Children.Add(lbl);
            };
            Action<string, string> addNavItem = delegate(string name, string glyph)
            {
                var b = new ToggleButton { Style = (Style)Application.Current.Resources["NavButton"], Tag = glyph, Content = name };
                b.Click += delegate { ShowPage(name); };
                DockPanel.SetDock(b, Dock.Top);
                sp.Children.Add(b);
                navButtons[name] = b;
            };

            addNavGroup("LAUNCH");
            addNavItem("Play", "\uE768");
            addNavGroup("VISUALS & PERFORMANCE");
            addNavItem("Graphics", "\uE7F4");
            addNavItem("Display", "\uE7F8");
            addNavItem("Lossless Scaling", "\uE945");
            addNavItem("Engine & RT", "\uE9E9");
            addNavGroup("SYSTEM");
            addNavItem("Controls", "\uE765");
            addNavItem("Gameplay", "\uE7FC");
            addNavItem("Audio", "\uE767");
            addNavItem("Advanced", "\uE713");

            var hwFooter = new Border
            {
                Background = B("Card"),
                BorderBrush = B("Line"),
                BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(9),
                Padding = new Thickness(12, 9, 12, 9),
                Margin = new Thickness(14, 0, 14, 16)
            };
            var hwFootStack = new StackPanel();
            string shortGpu = string.IsNullOrEmpty(hwInfo.GpuName) ? "GPU Auto" : hwInfo.GpuName.Replace("NVIDIA GeForce ", "").Replace("AMD Radeon ", "");
            hwFootStack.Children.Add(new TextBlock { Text = shortGpu, Foreground = B("Text"), FontSize = 11.5, FontWeight = FontWeights.SemiBold, TextTrimming = TextTrimming.CharacterEllipsis });
            hwFootStack.Children.Add(new TextBlock
            {
                Text = string.Format(CultureInfo.InvariantCulture, "{0:0.#} GB VRAM  ·  {1}x{2}", hwInfo.VramMb / 1024.0, hwInfo.ScreenW, hwInfo.ScreenH),
                Foreground = B("Dim"),
                FontSize = 10.5,
                Margin = new Thickness(0, 2, 0, 0)
            });
            hwFooter.Child = hwFootStack;
            DockPanel.SetDock(hwFooter, Dock.Bottom);
            sp.Children.Add(hwFooter);
            root.Children.Add(side);

            // right side: title bar, content, footer
            var right = new Grid();
            Grid.SetColumn(right, 1);
            right.RowDefinitions.Add(new RowDefinition { Height = new GridLength(46) });
            right.RowDefinitions.Add(new RowDefinition());
            right.RowDefinitions.Add(new RowDefinition { Height = new GridLength(76) });
            root.Children.Add(right);

            var bar = new Grid { Background = Brushes.Transparent };
            bar.MouseLeftButtonDown += delegate(object s, MouseButtonEventArgs e) { if (e.ClickCount == 1) DragMove(); };
            pageHeaderTitle = new TextBlock
            {
                Text = "DAGGERPORT  /  PLAY",
                Foreground = B("Muted"),
                FontSize = 11,
                FontWeight = FontWeights.SemiBold,
                VerticalAlignment = VerticalAlignment.Center,
                Margin = new Thickness(34, 0, 0, 0)
            };
            bar.Children.Add(pageHeaderTitle);
            var winBtns = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right };
            var min = new Button { Style = (Style)Application.Current.Resources["WinButton"], Content = "\uE921" };
            min.Click += delegate { WindowState = WindowState.Minimized; };
            var close = new Button { Style = (Style)Application.Current.Resources["WinButton"], Content = "\uE8BB" };
            close.Click += delegate { Close(); };
            winBtns.Children.Add(min); winBtns.Children.Add(close);
            bar.Children.Add(winBtns);
            right.Children.Add(bar);

            content = new Grid { Margin = new Thickness(34, 0, 34, 0) };
            Grid.SetRow(content, 1);
            right.Children.Add(content);

            var foot = new Border { BorderBrush = B("Line"), BorderThickness = new Thickness(0, 1, 0, 0), Padding = new Thickness(34, 0, 34, 0) };
            Grid.SetRow(foot, 2);
            var fg = new Grid();
            fg.ColumnDefinitions.Add(new ColumnDefinition());
            fg.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            fg.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            status = new TextBlock { Foreground = B("Dim"), VerticalAlignment = VerticalAlignment.Center, FontSize = 12, TextTrimming = TextTrimming.CharacterEllipsis };
            fg.Children.Add(status);
            var save = new Button { Style = (Style)Application.Current.Resources["GhostButton"], Content = "Save settings", Margin = new Thickness(0, 0, 12, 0), VerticalAlignment = VerticalAlignment.Center };
            save.Click += delegate { SaveAll(); Status("Settings saved."); };
            Grid.SetColumn(save, 1); fg.Children.Add(save);
            var play = new Button { Style = (Style)Application.Current.Resources["PlayButton"], Content = "PLAY", VerticalAlignment = VerticalAlignment.Center };
            play.Click += delegate { Launch(); };
            Grid.SetColumn(play, 2); fg.Children.Add(play);
            foot.Child = fg;
            right.Children.Add(foot);

            pages["Play"] = PlayPage();
            pages["Graphics"] = GraphicsPage();
            pages["Lossless Scaling"] = LosslessScalingPage();
            pages["Engine & RT"] = EngineRtPage();
            pages["Display"] = DisplayPage();
            pages["Controls"] = ControlsPage();
            pages["Gameplay"] = GameplayPage();
            pages["Audio"] = AudioPage();
            pages["Advanced"] = AdvancedPage();
            foreach (var p in pages.Values) { p.Visibility = Visibility.Collapsed; content.Children.Add(p); }
            Status(File.Exists(Paths.Exe) ? "Ready." : "dagger.exe not found - build dagger-rs first.");
            return outer;
        }

        void ShowPage(string name)
        {
            foreach (var kv in pages) kv.Value.Visibility = kv.Key == name ? Visibility.Visible : Visibility.Collapsed;
            foreach (var kv in navButtons) kv.Value.IsChecked = kv.Key == name;
            if (pageHeaderTitle != null) pageHeaderTitle.Text = "DAGGERPORT  /  " + name.ToUpperInvariant();
            if (name == "Play") UpdatePlaySummaryCards();
        }

        void Status(string s) { status.Text = s; }

        // ------------------------------------------------ page helpers
        ScrollViewer Page(string title, string subtitle, out StackPanel body)
        {
            var sv = new ScrollViewer { VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Padding = new Thickness(0, 0, 10, 20) };
            body = new StackPanel();
            body.Children.Add(new TextBlock { Text = title, FontSize = 26, FontWeight = FontWeights.SemiBold, Foreground = B("Text"), Margin = new Thickness(0, 0, 0, 4) });
            body.Children.Add(new TextBlock { Text = subtitle, FontSize = 13, Foreground = B("Dim"), Margin = new Thickness(0, 0, 0, 18), TextWrapping = TextWrapping.Wrap });
            sv.Content = body;
            return sv;
        }

        StackPanel Section(StackPanel body, string header)
        {
            body.Children.Add(new TextBlock { Text = header.ToUpperInvariant(), FontSize = 11, FontWeight = FontWeights.Bold, Foreground = B("Accent"), Margin = new Thickness(2, 10, 0, 8) });
            var card = new Border { Background = B("Card"), CornerRadius = new CornerRadius(10), BorderBrush = B("Line"), BorderThickness = new Thickness(1), Padding = new Thickness(18, 6, 18, 6), Margin = new Thickness(0, 0, 0, 10) };
            var sp = new StackPanel();
            card.Child = sp;
            body.Children.Add(card);
            return sp;
        }

        string BindKey(IniFile ini, string key)
        {
            string prefix = ini == settings ? "s:" : (ini == launcher ? "l:" : "b:");
            return prefix + key;
        }

        void RegisterRow(IniFile ini, string key, RowHandle handle)
        {
            if (ini == null || string.IsNullOrEmpty(key) || handle == null) return;
            string bk = BindKey(ini, key);
            List<RowHandle> list;
            if (!boundRows.TryGetValue(bk, out list))
            {
                list = new List<RowHandle>();
                boundRows[bk] = list;
            }
            list.Add(handle);
        }

        void SetRowState(string bindKey, bool enabled, string lockReason)
        {
            List<RowHandle> list;
            if (!boundRows.TryGetValue(bindKey, out list)) return;
            for (int i = 0; i < list.Count; i++)
            {
                var h = list[i];
                h.Control.IsEnabled = enabled;
                h.Row.Opacity = enabled ? 1.0 : 0.45;
                if (!enabled && !string.IsNullOrEmpty(lockReason))
                {
                    h.LockText.Text = lockReason;
                    h.LockBadge.Visibility = Visibility.Visible;
                }
                else
                {
                    h.LockBadge.Visibility = Visibility.Collapsed;
                }
            }
        }

        RowHandle Row(StackPanel card, string label, string help, FrameworkElement control)
        {
            var g = new Grid { Margin = new Thickness(0, 9, 0, 9) };
            g.ColumnDefinitions.Add(new ColumnDefinition());
            g.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(268) });
            var lab = new StackPanel { VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 18, 0) };
            lab.Children.Add(new TextBlock { Text = label, Foreground = B("Text"), FontSize = 13.5, FontWeight = FontWeights.Medium });
            if (!string.IsNullOrEmpty(help)) lab.Children.Add(new TextBlock { Text = help, Foreground = B("Dim"), FontSize = 11.5, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 2, 0, 0) });
            var lockText = new TextBlock { Foreground = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#FBBF24")), FontSize = 10.5, FontWeight = FontWeights.SemiBold, TextWrapping = TextWrapping.Wrap };
            var lockBadge = new Border
            {
                Background = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#1AF59E0B")),
                BorderBrush = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#4CF59E0B")),
                BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(5),
                Padding = new Thickness(7, 2, 7, 2),
                Margin = new Thickness(0, 5, 0, 0),
                HorizontalAlignment = HorizontalAlignment.Left,
                Visibility = Visibility.Collapsed,
                Child = lockText
            };
            lab.Children.Add(lockBadge);
            g.Children.Add(lab);
            Grid.SetColumn(control, 1);
            control.VerticalAlignment = VerticalAlignment.Center;
            g.Children.Add(control);
            Border div = null;
            if (card.Children.Count > 0)
            {
                div = new Border { Height = 1, Background = B("Line") };
                card.Children.Add(div);
            }
            card.Children.Add(g);
            return new RowHandle
            {
                Row = g,
                Divider = div,
                Control = control,
                LockBadge = lockBadge,
                LockText = lockText,
                SearchText = (label + " " + (help ?? "")).ToLowerInvariant()
            };
        }

        // A choice bound to `ini[key]`; options are "value|Label".
        ComboBox Choice(StackPanel card, IniFile ini, string key, string label, string help, params string[] options)
        {
            var cb = new ComboBox();
            foreach (var o in options)
            {
                var parts = o.Split('|');
                cb.Items.Add(new ComboBoxItem { Content = parts.Length > 1 ? parts[1] : parts[0], Tag = parts[0] });
            }
            Action load = delegate
            {
                updatingUi = true;
                try
                {
                    string cur = ini.Get(key, "default");
                    cb.SelectedIndex = 0;
                    for (int i = 0; i < cb.Items.Count; i++)
                        if (string.Equals((string)((ComboBoxItem)cb.Items[i]).Tag, cur, StringComparison.OrdinalIgnoreCase)) cb.SelectedIndex = i;
                }
                finally { updatingUi = false; }
            };
            load();
            refreshers.Add(load);
            cb.SelectionChanged += delegate
            {
                if (updatingUi) return;
                var it = cb.SelectedItem as ComboBoxItem;
                if (it == null) return;
                ini.Set(key, (string)it.Tag);
                if (!applyingPreset && presetBox != null && ini == settings)
                {
                    updatingUi = true;
                    try { presetBox.SelectedIndex = 0; } finally { updatingUi = false; }
                }
                SyncDependencies();
            };
            var h = Row(card, label, help, cb);
            RegisterRow(ini, key, h);
            return cb;
        }

        CheckBox Toggle(StackPanel card, IniFile ini, string key, string label, string help, string on, string off, bool dflt)
        {
            var t = new CheckBox { Style = (Style)Application.Current.Resources["Switch"], HorizontalAlignment = HorizontalAlignment.Right };
            Action load = delegate
            {
                updatingUi = true;
                try
                {
                    string v = ini.Get(key, "default");
                    t.IsChecked = v == "default" ? dflt : string.Equals(v, on, StringComparison.OrdinalIgnoreCase);
                }
                finally { updatingUi = false; }
            };
            load();
            refreshers.Add(load);
            t.Checked += delegate { if (!updatingUi) { ini.Set(key, on); SyncDependencies(); } };
            t.Unchecked += delegate { if (!updatingUi) { ini.Set(key, off); SyncDependencies(); } };
            var h = Row(card, label, help, t);
            RegisterRow(ini, key, h);
            return t;
        }

        Slider SliderRow(StackPanel card, IniFile ini, string key, string label, string help, double min, double max, double step, double dflt, string fmt)
        {
            var g = new Grid();
            g.ColumnDefinitions.Add(new ColumnDefinition());
            g.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(64) });
            var s = new Slider { Minimum = min, Maximum = max, TickFrequency = step, IsSnapToTickEnabled = true, VerticalAlignment = VerticalAlignment.Center };
            var val = new TextBlock { Foreground = B("Text"), HorizontalAlignment = HorizontalAlignment.Right, VerticalAlignment = VerticalAlignment.Center, FontSize = 13 };
            Grid.SetColumn(val, 1);
            g.Children.Add(s); g.Children.Add(val);
            Action load = delegate
            {
                updatingUi = true;
                try
                {
                    double d;
                    string cur = ini.Get(key, "");
                    double parsed = double.TryParse(cur, NumberStyles.Float, CultureInfo.InvariantCulture, out d) ? d : dflt;
                    if (parsed < min) parsed = min;
                    if (parsed > max) parsed = max;
                    s.Value = parsed;
                    val.Text = s.Value.ToString(fmt, CultureInfo.InvariantCulture);
                }
                finally { updatingUi = false; }
            };
            load();
            refreshers.Add(load);
            s.ValueChanged += delegate
            {
                val.Text = s.Value.ToString(fmt, CultureInfo.InvariantCulture);
                if (!updatingUi)
                {
                    ini.Set(key, s.Value.ToString(fmt, CultureInfo.InvariantCulture));
                    UpdatePlaySummaryCards();
                }
            };
            var h = Row(card, label, help, g);
            RegisterRow(ini, key, h);
            return s;
        }

        Button Action(string text, Action a, bool accent)
        {
            var b = new Button { Style = (Style)Application.Current.Resources[accent ? "AccentButton" : "GhostButton"], Content = text, Margin = new Thickness(0, 0, 10, 0) };
            b.Click += delegate { a(); };
            return b;
        }

        // ------------------------------------------------ pages
        FrameworkElement PlayPage()
        {
            var g = new Grid();
            g.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
            g.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });

            var hero = new Border { CornerRadius = new CornerRadius(14), Margin = new Thickness(0, 0, 0, 14), BorderBrush = B("Line"), BorderThickness = new Thickness(1), ClipToBounds = true };
            var hg = new Grid();
            hero.Child = hg;
            hero.Background = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#120A1C"));
            try
            {
                var art = new System.Windows.Media.Imaging.BitmapImage();
                art.BeginInit();
                art.StreamSource = System.Reflection.Assembly.GetExecutingAssembly().GetManifestResourceStream("hero.jpg");
                art.CacheOption = System.Windows.Media.Imaging.BitmapCacheOption.OnLoad;
                art.EndInit();
                hg.Children.Add(new Image { Source = art, Stretch = Stretch.UniformToFill, VerticalAlignment = VerticalAlignment.Top, HorizontalAlignment = HorizontalAlignment.Center });
            }
            catch { }
            // Shade from the bottom-left so the title reads over the art; a neon edge glow.
            var shade = new LinearGradientBrush { StartPoint = new Point(0, 1), EndPoint = new Point(0.75, 0) };
            shade.GradientStops.Add(new GradientStop((Color)ColorConverter.ConvertFromString("#F20B0712"), 0));
            shade.GradientStops.Add(new GradientStop((Color)ColorConverter.ConvertFromString("#9E0B0712"), 0.48));
            shade.GradientStops.Add(new GradientStop((Color)ColorConverter.ConvertFromString("#120B0712"), 1));
            hg.Children.Add(new Border { Background = shade });
            var edge = new LinearGradientBrush { StartPoint = new Point(0, 0), EndPoint = new Point(1, 0) };
            edge.GradientStops.Add(new GradientStop((Color)ColorConverter.ConvertFromString("#FF3FA4"), 0));
            edge.GradientStops.Add(new GradientStop((Color)ColorConverter.ConvertFromString("#8B2BE2"), 1));
            hg.Children.Add(new Border { Height = 3, VerticalAlignment = VerticalAlignment.Bottom, Background = edge });
            var hs = new StackPanel { VerticalAlignment = VerticalAlignment.Bottom, Margin = new Thickness(34, 0, 34, 26) };
            hs.Children.Add(new TextBlock { Text = "DAGGERPORT  ·  VERSION 2.4", Foreground = B("Accent"), FontSize = 11.5, FontWeight = FontWeights.Bold });
            var title = new TextBlock { Text = "GTA Vi", Foreground = Brushes.White, FontSize = 58, FontWeight = FontWeights.Black, Margin = new Thickness(0, 2, 0, 8) };
            title.Effect = new System.Windows.Media.Effects.DropShadowEffect { Color = (Color)ColorConverter.ConvertFromString("#FF3FA4"), BlurRadius = 28, ShadowDepth = 0, Opacity = 0.85 };
            hs.Children.Add(title);
            var chips = new WrapPanel();
            string gpuLabel = string.IsNullOrEmpty(hwInfo.GpuName) ? "GPU Auto" : hwInfo.GpuName;
            if (hwInfo.VramMb > 0) gpuLabel += string.Format(CultureInfo.InvariantCulture, " ({0:0.#} GB)", hwInfo.VramMb / 1024.0);
            chips.Children.Add(Chip(gpuLabel));
            chips.Children.Add(Chip(string.Format(CultureInfo.InvariantCulture, "{0}T CPU  ·  {1} GB RAM", hwInfo.Threads, hwInfo.RamGb)));
            chips.Children.Add(Chip(string.Format(CultureInfo.InvariantCulture, "{0}x{1} @ {2} Hz", hwInfo.ScreenW, hwInfo.ScreenH, hwInfo.RefreshHz)));
            playLsChipText = new TextBlock { Foreground = B("Text"), FontSize = 12 };
            chips.Children.Add(new Border { Background = B("Chip"), CornerRadius = new CornerRadius(20), Padding = new Thickness(12, 5, 12, 5), Margin = new Thickness(0, 0, 8, 8), Child = playLsChipText });
            UpdatePlayLsChip();
            hs.Children.Add(chips);
            var quickRow = new StackPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(0, 10, 0, 0) };
            quickRow.Children.Add(Action("Apply Recommended Setup", delegate { ApplyRecommended(false); SaveAll(); UpdatePlaySummaryCards(); }, true));
            var cfgBtn = Action("Configure Graphics", delegate { ShowPage("Graphics"); }, false);
            cfgBtn.Style = (Style)FindResource("HeroGhostButton");
            quickRow.Children.Add(cfgBtn);
            hs.Children.Add(quickRow);
            hg.Children.Add(hs);
            g.Children.Add(hero);

            // Live 4-card configuration overview strip
            var strip = new Grid { Margin = new Thickness(0, 0, 0, 14) };
            for (int i = 0; i < 4; i++) strip.ColumnDefinitions.Add(new ColumnDefinition());
            strip.Children.Add(PlayStatCard("CONSOLE PROFILE", out playProfileVal, 0, "Graphics"));
            strip.Children.Add(PlayStatCard("UPSCALING", out playUpscalerVal, 1, "Graphics"));
            strip.Children.Add(PlayStatCard("FRAME GENERATION", out playFgVal, 2, "Graphics"));
            strip.Children.Add(PlayStatCard("MEMORY & PICTURE", out playMemVal, 3, "Display"));
            Grid.SetRow(strip, 1);
            g.Children.Add(strip);
            UpdatePlaySummaryCards();
            return g;
        }

        Border PlayStatCard(string caption, out TextBlock valueText, int col, string targetPage)
        {
            valueText = new TextBlock { Foreground = B("Text"), FontSize = 13, FontWeight = FontWeights.SemiBold, TextTrimming = TextTrimming.CharacterEllipsis, Margin = new Thickness(0, 4, 0, 0) };
            var stack = new StackPanel();
            stack.Children.Add(new TextBlock { Text = caption, Foreground = B("Accent"), FontSize = 9.5, FontWeight = FontWeights.Bold });
            stack.Children.Add(valueText);
            var card = new Border
            {
                Background = B("Card"),
                BorderBrush = B("Line"),
                BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(10),
                Padding = new Thickness(14, 10, 14, 10),
                Margin = new Thickness(col == 0 ? 0 : 6, 0, col == 3 ? 0 : 6, 0),
                Cursor = Cursors.Hand,
                Child = stack
            };
            card.MouseEnter += delegate { card.Background = B("Hover"); card.BorderBrush = B("Accent"); };
            card.MouseLeave += delegate { card.Background = B("Card"); card.BorderBrush = B("Line"); };
            card.MouseLeftButtonUp += delegate { ShowPage(targetPage); };
            Grid.SetColumn(card, col);
            return card;
        }

        void UpdatePlaySummaryCards()
        {
            if (playProfileVal == null) return;
            string prof = launcher.Get("console_profile", "series-x");
            playProfileVal.Text = string.Equals(prof, "series-s", StringComparison.OrdinalIgnoreCase) ? "Xbox Series S" : "Xbox Series X";

            string up = settings.Get("upscaler", "default");
            string effUp = string.Equals(up, "default", StringComparison.OrdinalIgnoreCase) ? HardwareProbe.BestUpscaler(hwInfo) : up.ToLowerInvariant();
            if (effUp == "off" || effUp == "default")
            {
                string sc = settings.Get("scaling_mode", "default");
                playUpscalerVal.Text = "TAAU (" + (sc == "default" ? "2/3" : sc) + ")";
            }
            else
            {
                string mode = settings.Get("upscaler_mode", "balanced");
                string modeTitle = CultureInfo.InvariantCulture.TextInfo.ToTitleCase(mode);
                string presetPart = "";
                if (effUp == "dlss")
                {
                    string dp = launcher.Get("dlss_preset", "default");
                    if (dp != "E" && dp != "K") dp = hwInfo.IsRtx4050 ? "K" : "E";
                    presetPart = " · " + dp;
                }
                playUpscalerVal.Text = effUp.ToUpperInvariant() + " " + modeTitle + presetPart;
            }

            if (launcher.Get("ls_enabled", "0") == "1")
            {
                string lmode = launcher.Get("ls_fg_mode", "FIXED");
                playFgVal.Text = string.Equals(lmode, "ADAPTIVE", StringComparison.OrdinalIgnoreCase)
                    ? "LSFG 3.1 Adaptive " + launcher.Get("ls_fg_target", "60")
                    : "LSFG 3.1 " + launcher.Get("ls_fg_mult", "2") + "x";
            }
            else
            {
                string fgm = settings.Get("frame_generation", "off");
                if (fgm == "2x" || fgm == "3x" || fgm == "4x")
                {
                    bool mfgOn = IsMfgUnlockerEnabled();
                    string gen = settings.Get("frame_generator", "default");
                    string effGen = gen == "default"
                        ? ((hwInfo.IsRtx4050 && hwInfo.HasDlssFg) || mfgOn ? "DLSS" : "FSR")
                        : gen.ToUpperInvariant();
                    playFgVal.Text = (effGen == "DLSS" && mfgOn) ? ("DLSS " + fgm + " (MFG)") : (effGen + " " + fgm);
                }
                else
                {
                    playFgVal.Text = "Off (Native FPS)";
                }
            }

            bool vramAuto = !string.Equals(launcher.Get("vram_budget_mode", "auto"), "manual", StringComparison.OrdinalIgnoreCase);
            string budget = launcher.Get("card_budget_mb", BudgetDefault().ToString(CultureInfo.InvariantCulture));
            string budgetLabel = vramAuto ? "Auto VRAM" : (budget + " MB");
            string den = launcher.Get("svgf_engine", "default");
            string denLabel = den == "rr" ? "DLSS RR" : (den == "0" ? "Basic" : (den == "strong" ? "SVGF Ultra" : "SVGF v3.4"));
            string gam = settings.Get("gamma", "default");
            playMemVal.Text = budgetLabel + " · " + denLabel + " · G" + (gam == "default" ? "15" : gam);
        }

        Border Chip(string text)
        {
            return new Border { Background = B("Chip"), CornerRadius = new CornerRadius(20), Padding = new Thickness(12, 5, 12, 5), Margin = new Thickness(0, 0, 8, 8), Child = new TextBlock { Text = text, Foreground = B("Text"), FontSize = 12 } };
        }

        string SaveSummary()
        {
            try
            {
                var d = Path.Combine(Paths.Data, "7952987A", "saves");
                var story = Directory.GetDirectories(d, "SARC*", SearchOption.AllDirectories).FirstOrDefault();
                if (story == null) return "none";
                var v = Directory.GetDirectories(story).Select(Path.GetFileName).OrderBy(x => x.Length).ThenBy(x => x).Last();
                return Directory.GetLastWriteTime(story).ToString("yyyy-MM-dd") + " (" + v + ")";
            }
            catch { return "none"; }
        }

        FrameworkElement GraphicsPage()
        {
            StackPanel body;
            var page = Page("Graphics", "Image quality and the cost of each frame. Most options apply at once in game; screen-effect toggles apply at the next start.", out body);
            var pre = Section(body, "Preset");
            presetBox = new ComboBox();
            foreach (var n in new[] { "Custom", "Low", "Medium", "High", "Ultra" }) presetBox.Items.Add(new ComboBoxItem { Content = n });
            presetBox.SelectedIndex = 0;
            presetBox.SelectionChanged += delegate { if (!updatingUi && !applyingPreset) ApplyPreset(presetBox.SelectedIndex); };
            Row(pre, "Quality preset", "Sets graphics quality and upscaling together with zero-noise defaults. Frame rate depends on the scene, resolution and available video memory.", presetBox);
            Choice(pre, launcher, "console_profile", "Console profile", "Xbox Series X unlocks full lighting, reflections, shadows, and distant LODs with automatic 8 GB VRAM optimization. Use Series S on 6 GB cards or <16 GB RAM. Applies on restart.",
                "series-x|Xbox Series X (Optimized - Recommended)", "series-s|Xbox Series S (Lightweight / 6 GB GPUs)");
            var recBtn = Action("Recommended for this PC", delegate { ApplyRecommended(false); }, true);
            Row(pre, "Smart recommended profile", "Analyzes your exact GPU model, DXGI VRAM budget, CPU threads, RAM, physical resolution, refresh rate, and installed upscalers for the best crisp, noise-free picture and smooth FPS.", recBtn);
            var recBox = new Border { Background = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#10131C")), BorderBrush = B("Line"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(8), Padding = new Thickness(12, 10, 12, 10), Margin = new Thickness(0, 6, 0, 10) };
            var recStack = new StackPanel();
            hwSummaryText = new TextBlock { Foreground = B("Text"), FontSize = 12, FontWeight = FontWeights.SemiBold, TextWrapping = TextWrapping.Wrap };
            recSummaryText = new TextBlock { Foreground = B("Dim"), FontSize = 11.5, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 4, 0, 0) };
            recStack.Children.Add(hwSummaryText);
            recStack.Children.Add(recSummaryText);
            recBox.Child = recStack;
            pre.Children.Add(recBox);
            UpdateRecommendationSummary();

            var up = Section(body, "Resolution & upscaling");
            Choice(up, settings, "upscaler", "Upscaler", "DLSS/FSR/XeSS need their runtime files beside dagger.exe. Switching to Game Default (TAAU) disables upscaler modes and Frame Generation.",
                "default|Auto (DLSS / FSR)", "off|Game Default (TAAU)", "dlss|NVIDIA DLSS", "fsr|AMD FSR", "xess|Intel XeSS");
            Choice(up, settings, "upscaler_mode", "Upscaler mode", "Internal render resolution ratio for DLSS / FSR / XeSS.",
                "default|Default", "native|Native (DLAA / AA only)", "ultra quality|Ultra quality", "quality|Quality", "balanced|Balanced", "performance|Performance", "ultra performance|Ultra performance");
            Choice(up, launcher, "dlss_preset", "DLSS model", "Auto selects Preset K (Transformer) on RTX 40/50 and fast Preset E (CNN) on RTX 20/30.",
                "default|Auto (Hardware Matched)", "K|Preset K (Transformer)", "E|Preset E (Fast CNN, RTX 20/30)");
            Choice(up, settings, "upscaler_sharpening", "Sharpening", "Sharpening strength applied after upscaling.",
                "default|Default (0.2)", "off|Off", "0.1|0.1", "0.2|0.2", "0.3|0.3", "0.4|0.4", "0.5|0.5", "0.6|0.6", "0.7|0.7", "0.8|0.8", "0.9|0.9", "1|1.0");
            Choice(up, settings, "upscaler_sharpener", "DLSS sharpener", "Sharpening filter used with DLSS: AMD RCAS (anti-ringing + denoise, default) or AMD CAS (contrast-adaptive micro-contrast).",
                "default|Default (RCAS)", "rcas|AMD RCAS (Recommended)", "cas|AMD CAS");
            Choice(up, settings, "scaling_mode", "Native TAAU render scale", "Share of the output resolution the game renders at when Game Default (TAAU) is selected.",
                "default|Game default (2/3)", "1/1|1/1 Native", "29/30|29/30", "14/15|14/15", "11/12|11/12", "9/10|9/10", "7/8|7/8", "5/6|5/6", "4/5|4/5", "3/4|3/4", "2/3|2/3", "1/2|1/2");
            Choice(up, settings, "taa", "Anti-aliasing", "Engine temporal anti-aliasing level.", "default|Default", "0|Off", "1|TAA", "2|TAA high");

            var fg = Section(body, "Frame generation");
            Choice(fg, settings, "frame_generation", "In-game Frame Generation", "Adds generated frames between rendered frames (FSR is 2x; DLSS 4 / MFG Unlocker / Intel Arc XeSS support up to 4x). Mutually exclusive with Lossless Scaling.",
                "default|Off (default)", "off|Off", "2x|2x", "3x|3x (DLSS / Arc)", "4x|4x (DLSS / Arc)");
            var fgGenCombo = Choice(fg, settings, "frame_generator", "Generator", "AMD FSR works on every graphics card (2x). NVIDIA DLSS supports 2x-4x on RTX 40/50, or RTX 20/30 with MFG Unlocker enabled. Intel XeSS is 2x on NVIDIA/AMD.", "default|Automatic", "fsr|AMD FSR", "dlss|NVIDIA DLSS", "xess|Intel XeSS");
            bool mfgDefaultOn = hwInfo != null && hwInfo.IsNvidiaRtx && FindMfgUnlockerDll() != null;
            var mfgToggle = Toggle(fg, launcher, "mfg_unlocker", "DLSS Multi-Frame Gen Unlocker (RTX 20/30/40)",
                "Loads mfg\\MFGUnlocker.dll to unlock native NVIDIA DLSS 2x / 3x / 4x Frame Generation on RTX 20/30/40 GPUs. Automatically selects NVIDIA DLSS generator when enabled.",
                "1", "0", mfgDefaultOn);
            mfgToggle.Checked += delegate
            {
                if (updatingUi) return;
                string g = settings.Get("frame_generator", "default").ToLowerInvariant();
                if (g == "fsr" || g == "xess")
                {
                    settings.Set("frame_generator", "dlss");
                    RefreshControls();
                    SyncDependencies();
                }
            };
            fgGenCombo.SelectionChanged += delegate
            {
                if (updatingUi) return;
                string g = settings.Get("frame_generator", "default").ToLowerInvariant();
                if ((g == "fsr" || g == "xess") && IsMfgUnlockerEnabled())
                {
                    launcher.Set("mfg_unlocker", "0");
                    RefreshControls();
                    SyncDependencies();
                }
            };
            Toggle(fg, launcher, "fg_guard", "FSR interpolation guard",
                "Corrects displaced background pixels near vehicles in compatible FSR 2x frames. Applies to AMD FSR 2x only.",
                "1", "0", true);
            Row(fg, "Lossless Scaling (LSFG 3.1)", "External optical-flow 2x / 3x / Adaptive frame generation. Turn off in-game Frame Generation first if you want to enable Lossless Scaling.",
                Action("Open Lossless Scaling tab", delegate { ShowPage("Lossless Scaling"); }, false));

            var dn = Section(body, "Denoiser & anti-noise pipeline");
            Choice(dn, launcher, "svgf_engine", "Denoiser engine", "Dedicated G-Buffer SVGF v3.4 denoiser separates surface textures from noisy RT lighting and shadows (~1.0 ms). NVIDIA Ray Reconstruction requires DLSS and replaces the shadow/contact filters.",
                "default|Dagger SVGF Engine (Recommended)", "strong|Dagger SVGF Ultra Clean", "rr|NVIDIA DLSS Ray Reconstruction (AI)", "0|Off (Basic filter only)");
            Choice(dn, launcher, "wheel_stabilize", "Wheel motion stabilizer", "Stabilizes spinning vehicle tire/rim motion vectors to rigid body velocity before SVGF, DLSS, and FSR 3.1 FG to eliminate wheel blur and tearing.",
                "default|On (Recommended)", "0|Off");
            Choice(dn, launcher, "shadow_denoise", "Shadow noise filter", "Temporal reduces flicker in sun shadows. Try Spatial if moving shadows leave trails. Classic uses the previous filter.",
                "default|Temporal (default)", "spatial|Spatial", "classic|Classic", "0|Off");
            Choice(dn, launcher, "shadow_glints", "Isolated highlights", "Reduces isolated bright specks before upscaling in Temporal and Spatial modes. Keep original preserves tiny reflections.",
                "default|Reduce (default)", "0|Keep original");
            Choice(dn, launcher, "contact_light", "Contact lighting", "For DLSS Super Resolution in HDR. Reduces grain and color speckle in dark shadows and floor reflections. Motion also corrects moving edges after upscaling.",
                "default|Motion (default)", "spatial|Spatial only", "0|Off");
            Choice(dn, launcher, "shader_set", "Shader set", "Stable: the most exact shaders (best picture, default). Fast: hand-tuned ones (a few FPS more, less exact foliage, skin and lighting).",
                "default|Stable (default)", "fast|Fast");
            var det = Section(body, "Detail");
            Choice(det, settings, "texture_detail", "Texture detail", "Full requests the original detail. Streaming can still reduce distant textures when memory is tight.",
                "default|Default (Full)", "full|Full", "1 level down|1 level down", "2 levels down|2 levels down");
            Choice(det, settings, "ped_max_texture_quality", "Character textures", "Maximum detail for people. Game default lets the game choose its original limit.",
                "default|Game default", "low|Low", "medium|Medium", "high|High", "ultra|Ultra");
            Choice(det, settings, "ped_prop_max_texture_quality", "Character accessories", "Maximum detail for props worn or carried by people.",
                "default|Game default", "low|Low", "medium|Medium", "high|High", "ultra|Ultra");
            Choice(det, settings, "draw_scale", "Draw distance", "Object and grass detail distance scale.",
                "default|Default (100%)", "20%|20%", "30%|30%", "40%|40%", "50%|50%", "60%|60%", "70%|70%", "80%|80%", "90%|90%", "100%|100%", "125%|125%", "150%|150%");
            Choice(det, settings, "imposter_quality", "Distant objects & trees", "Detail of distant skyline buildings, trees and horizon stand-ins (Auto upgrades low to High at ~0 FPS cost).",
                "default|Auto (High)", "low|Low", "medium|Medium", "high|High", "ultra|Ultra");
            Choice(det, settings, "texture_streaming_quality", "Distant texture streaming", "How sharply and quickly far buildings, roads and terrain stream in (Auto adapts to VRAM).",
                "default|Auto", "low|Low", "medium|Medium", "high|High", "ultra|Ultra");
            Choice(det, settings, "vrs_enabled", "Variable-rate shading (VRS)", "Off gives the cleanest walls and wooden planks (default). On saves ~1 ms GPU time but uses coarser 2x2 shading on flat surfaces.",
                "default|Off (Best quality, default)", "on|On (+1 FPS)", "off|Off");

            var fx = Section(body, "Screen effects");
            Toggle(fx, settings, "motion_blur", "Motion blur", "Off is recommended while Frame Generation is enabled.", "on", "off", true);
            Choice(fx, settings, "motion_blur_limit", "Motion blur limit", "Longest blur length in pixels (game default is 16).",
                "default|Default (16)", "4|4", "8|8", "12|12", "16|16", "24|24", "32|32");
            Choice(fx, settings, "motion_blur_scale", "Motion blur scale", "Strength multiplier on motion blur length (game default is 1).",
                "default|Default (1.0)", "0.25|0.25", "0.5|0.5", "0.75|0.75", "1|1.0", "1.5|1.5", "2|2.0");
            Toggle(fx, settings, "depth_of_field", "Depth of field", "Applies at next start.", "on", "off", true);
            Toggle(fx, settings, "vignette", "Vignette", "Applies at next start.", "on", "off", true);
            Toggle(fx, settings, "aim_vignette", "Aim & speed vignette", "Applies at next start.", "on", "off", true);
            Toggle(fx, settings, "dark_edges", "Dark screen edges", "Applies at next start.", "on", "off", true);
            Toggle(fx, settings, "heat_haze", "Heat haze", "Applies at next start.", "on", "off", true);
            return page;
        }

        FrameworkElement LosslessScalingPage()
        {
            StackPanel body;
            var page = Page("Lossless Scaling", "Optical-flow Frame Generation (LSFG 3.1 Fixed 2x/3x/4x & Adaptive) and spatial scaling (LS1 / FSR / NIS / Integer). Installs directly from your Lossless Scaling ZIP or links your existing install, auto-syncs the dagger.exe profile, and disables conflicting in-game FG automatically.", out body);

            var inst = Section(body, "Installation & profile");
            var statusBox = new Border { Background = new SolidColorBrush((Color)ColorConverter.ConvertFromString("#10131C")), BorderBrush = B("Line"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(8), Padding = new Thickness(12, 10, 12, 10), Margin = new Thickness(0, 6, 0, 10) };
            var statusStack = new StackPanel();
            lsStatusTitle = new TextBlock { Foreground = B("Text"), FontSize = 13, FontWeight = FontWeights.SemiBold, TextWrapping = TextWrapping.Wrap };
            lsStatusDetail = new TextBlock { Foreground = B("Dim"), FontSize = 11.5, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 4, 0, 0) };
            statusStack.Children.Add(lsStatusTitle);
            statusStack.Children.Add(lsStatusDetail);
            statusBox.Child = statusStack;
            inst.Children.Add(statusBox);

            var btnBar = new WrapPanel { Margin = new Thickness(0, 2, 0, 10) };
            lsInstallBtn = Action("Install from ZIP", InstallLosslessAutoOrBrowse, true);
            var browseBtn = Action("Browse ZIP / EXE...", BrowseLosslessZipOrExe, false);
            lsOpenBtn = Action("Open Lossless Scaling", OpenLosslessUi, false);
            var presetBtn = Action("Apply Optimal GTA Vi Preset", ApplyLosslessOptimalPreset, true);
            lsUninstallBtn = Action("Uninstall local", UninstallLosslessLocal, false);
            lsInstallBtn.Margin = new Thickness(0, 0, 8, 8);
            browseBtn.Margin = new Thickness(0, 0, 8, 8);
            lsOpenBtn.Margin = new Thickness(0, 0, 8, 8);
            presetBtn.Margin = new Thickness(0, 0, 8, 8);
            lsUninstallBtn.Margin = new Thickness(0, 0, 0, 8);
            btnBar.Children.Add(lsInstallBtn);
            btnBar.Children.Add(browseBtn);
            btnBar.Children.Add(lsOpenBtn);
            btnBar.Children.Add(presetBtn);
            btnBar.Children.Add(lsUninstallBtn);
            inst.Children.Add(btnBar);

            var act = Section(body, "Activation & game coordination");
            var lsEnableToggle = Toggle(act, launcher, "ls_enabled", "Enable Lossless Scaling on Play",
                "Automatically turns off in-game FSR/XeSS Frame Generation, enforces Borderless Fullscreen and Motion Blur Off, syncs the dagger.exe profile, and launches Lossless Scaling minimized to tray.",
                "1", "0", false);
            lsEnableToggle.Checked += delegate
            {
                if (updatingUi) return;
                Status("Lossless Scaling active: in-game Frame Gen locked off, Borderless Fullscreen & Motion Blur Off enforced.");
            };
            lsEnableToggle.Unchecked += delegate
            {
                if (updatingUi) return;
                Status("Lossless Scaling disabled on launch. In-game Frame Generation unlocked.");
            };
            Toggle(act, launcher, "ls_auto_scale", "Auto-scale GTA Vi window",
                "Hooks dagger.exe automatically after launch (no need to press Ctrl+Alt+S manually).",
                "1", "0", true);
            Choice(act, launcher, "ls_auto_delay", "Auto-scale delay",
                "Seconds to wait after dagger.exe takes focus before Lossless Scaling attaches.",
                "default|4 seconds (Recommended)", "2|2 seconds", "3|3 seconds", "4|4 seconds", "5|5 seconds", "6|6 seconds", "8|8 seconds");
            Toggle(act, launcher, "ls_close_on_exit", "Close Lossless Scaling when game exits",
                "Automatically stops the Lossless Scaling tray process launched by Dagger Launcher after you close GTA Vi.",
                "1", "0", true);
            Choice(act, settings, "frame_rate", "Game base FPS cap (LSFG pacing)",
                "30 FPS cap pairs cleanly with Fixed 2x for 60 FPS with steady pacing.",
                "default|Game default (30)", "20|20 FPS", "30|30 FPS (Recommended)", "40|40 FPS", "60|60 FPS");

            var lfg = Section(body, "LSFG 3.1 Frame Generation");
            Choice(lfg, launcher, "ls_fg_engine", "LSFG model",
                "LSFG 3.1 offers the cleanest optical flow around cars, wheels, and foliage.",
                "LSFG3|LSFG 3.1 (Recommended)", "LSFG2|LSFG 2.3 (Legacy)", "LSFG1|LSFG 1.1", "Off|Off (Scaling only)");
            Choice(lfg, launcher, "ls_fg_mode", "Generation mode",
                "Fixed 2x is strongly recommended: 1 generated frame per real frame keeps picture sharp without Jell-O warping. Adaptive 60 at ~18-20 raw FPS generates 3x+ fake frames and looks soft.",
                "FIXED|Fixed Multiplier (2x Recommended)", "ADAPTIVE|Adaptive (Target FPS)");
            Choice(lfg, launcher, "ls_fg_mult", "Fixed multiplier",
                "Used in Fixed mode. 2x gives the cleanest image and lowest input lag.",
                "2|2x (Recommended)", "3|3x", "4|4x");
            Choice(lfg, launcher, "ls_fg_target", "Adaptive target FPS",
                "Used in Adaptive mode (recommended only when base FPS stays above 28-30).",
                "60|60 FPS", "75|75 FPS", "90|90 FPS", "120|120 FPS", "144|144 FPS");
            SliderRow(lfg, launcher, "ls_flow_scale", "Flow scale (%)",
                "Optical-flow detail resolution. 65% gives crisp edges without doughy warping at 3440x1440 / 1440p; 75-100% for 1080p.",
                25, 100, 5, 65, "0");
            Toggle(lfg, launcher, "ls_perf_mode", "Performance mode (lower quality, lighter GPU)",
                "Off (Balanced) is recommended to prevent soft/wobbly warping around cars and characters. Turn On only if GPU headroom is very tight.",
                "1", "0", false);

            var cap = Section(body, "Scaling, capture & sync");
            Choice(cap, launcher, "ls_scaling_type", "Spatial scaling",
                "Keep Off while in-game DLSS / FSR / XeSS is active (avoids double upscaling). Use LS1 / FSR / NIS only if running the game in a smaller window.",
                "Off|Off (Recommended with DLSS/FSR)", "LS1|LS1", "FSR|AMD FSR 1", "NIS|NVIDIA Image Scaling", "BicubicCAS|Bicubic CAS", "Integer|Integer Scaling");
            Choice(cap, launcher, "ls_capture_api", "Capture API",
                "DXGI (Recommended) preserves exact game colors and brightness with lowest latency. Avoid WGC with RTX Dynamic Vibrance as WGC can blow out highlights and colors.",
                "DXGI|DXGI (Recommended — accurate colors)", "WGC|WGC (Windows 11 DWM)", "GDI|GDI");
            Choice(cap, launcher, "ls_queue_target", "Queue target",
                "0 minimizes input lag and sluggishness (Recommended). 1 increases smoothness slightly with extra latency.",
                "0|0 (Lowest latency, Recommended)", "1|1 (Balanced)", "2|2 (Maximum smoothness)");
            Choice(cap, launcher, "ls_max_latency", "Max frame latency",
                "1 eliminates 2 extra frames of input lag (Recommended). Increase to 2-3 only if micro-stutter occurs.",
                "1|1 (Lowest lag, Recommended)", "2|2", "3|3 (Default)");
            Choice(cap, launcher, "ls_sync_mode", "Sync mode",
                "Default works cleanly with G-Sync/FreeSync and avoids jitter. Off (Allow Tearing) lowers latency slightly.",
                "DEFAULT|Default (Recommended)", "OFF|Off — Allow Tearing", "VSYNC|VSync", "VSYNC2|1/2 VSync", "VSYNC3|1/3 VSync");
            Choice(cap, launcher, "ls_hdr_support", "HDR support (Windows HDR color match)",
                "Auto detects Windows HDR live and enables Lossless Scaling HDR Support whenever Windows HDR is ON — essential to prevent blown-out / unstable colors even in SDR games.",
                "auto|Auto (Detect Windows HDR — Recommended)", "1|Always On", "0|Always Off");
            Toggle(cap, launcher, "ls_gsync", "G-Sync / FreeSync (VRR) support",
                "Keeps variable refresh rate synchronized while Lossless Scaling presents generated frames.",
                "1", "0", true);
            Toggle(cap, launcher, "ls_draw_fps", "Draw Lossless Scaling FPS counter",
                "Shows base / generated FPS overlay (e.g. 24 / 60) in the top-left corner.",
                "1", "0", true);

            UpdateLosslessUi();
            return page;
        }

        void RefreshControls()
        {
            foreach (var r in refreshers) r();
            SyncDependencies();
        }

        // Centralized conflict & dependency manager: disables and clearly labels any
        // conflicting or irrelevant option across all tabs, and keeps contradictory
        // features mutually exclusive automatically.
        void SyncDependencies()
        {
            if (syncingDeps) return;
            syncingDeps = true;
            bool changedIni = false;
            try
            {
                // 1. Resolve upscaler state
                string upRaw = settings.Get("upscaler", "default").ToLowerInvariant();
                bool taauOnly = upRaw == "off";
                string effUp = upRaw == "default" ? HardwareProbe.BestUpscaler(hwInfo) : upRaw;
                bool isDlss = !taauOnly && effUp == "dlss";

                // 2. Resolve Lossless Scaling vs In-Game Frame Generation mutual exclusion
                bool lsInstalled = !string.IsNullOrEmpty(LosslessScaling.FindExe(launcher));
                bool lsOn = launcher.Get("ls_enabled", "0") == "1";
                if (lsOn && !lsInstalled)
                {
                    launcher.Set("ls_enabled", "0");
                    lsOn = false;
                    changedIni = true;
                }

                string fgRaw = settings.Get("frame_generation", "default").ToLowerInvariant();
                bool inGameFgOn = fgRaw == "2x" || fgRaw == "3x" || fgRaw == "4x";

                // TAAU cannot run in-game FG
                if (taauOnly && inGameFgOn)
                {
                    settings.Set("frame_generation", "off");
                    inGameFgOn = false;
                    changedIni = true;
                }
                // Mutually exclusive: Lossless Scaling ON forces in-game FG off + borderless + motion blur off
                if (lsOn)
                {
                    if (inGameFgOn) { settings.Set("frame_generation", "off"); inGameFgOn = false; changedIni = true; }
                    if (!string.Equals(settings.Get("display_mode", "default"), "borderless", StringComparison.OrdinalIgnoreCase))
                    {
                        settings.Set("display_mode", "borderless");
                        changedIni = true;
                    }
                    if (!string.Equals(settings.Get("motion_blur", "default"), "off", StringComparison.OrdinalIgnoreCase))
                    {
                        settings.Set("motion_blur", "off");
                        changedIni = true;
                    }
                }

                // 3. Denoiser (Ray Reconstruction requires DLSS)
                string svgf = launcher.Get("svgf_engine", "default").ToLowerInvariant();
                if (svgf == "rr" && (!isDlss || !hwInfo.IsNvidiaRtx))
                {
                    launcher.Set("svgf_engine", "default");
                    svgf = "default";
                    changedIni = true;
                }

                // 4. Debug mode -> GPU timings dependency
                string debugMode = launcher.Get("debug_mode", "default").ToLowerInvariant();
                bool debugOn = debugMode == "1" || debugMode == "full" || debugMode == "validation";
                if (!debugOn && launcher.Get("gpu_timings", "0") == "1")
                {
                    launcher.Set("gpu_timings", "0");
                    changedIni = true;
                }

                if (changedIni)
                {
                    foreach (var r in refreshers) r();
                }

                // --- Apply visual enabled/disabled states & clear inline badges ---

                // Resolution & Upscaling
                SetRowState("s:scaling_mode", taauOnly, "Disabled: Overridden by active Upscaler mode (switch Upscaler to TAAU to use)");
                SetRowState("s:upscaler_mode", !taauOnly, "Disabled: Requires DLSS, FSR or XeSS upscaler");
                SetRowState("s:upscaler_sharpening", !taauOnly, "Disabled: Requires DLSS, FSR or XeSS upscaler");

                bool sharpOff = string.Equals(settings.Get("upscaler_sharpening", "default"), "off", StringComparison.OrdinalIgnoreCase);
                if (!hwInfo.IsNvidiaRtx)
                    SetRowState("l:dlss_preset", false, "Disabled: Requires an NVIDIA RTX GPU");
                else if (!isDlss)
                    SetRowState("l:dlss_preset", false, "Disabled: Only applies when NVIDIA DLSS is selected");
                else
                    SetRowState("l:dlss_preset", true, null);

                if (taauOnly)
                    SetRowState("s:upscaler_sharpener", false, "Disabled: Requires NVIDIA DLSS upscaler");
                else if (!isDlss)
                    SetRowState("s:upscaler_sharpener", false, "Disabled: Only applies to NVIDIA DLSS (FSR uses its own RCAS)");
                else if (sharpOff)
                    SetRowState("s:upscaler_sharpener", false, "Disabled: Sharpening is set to Off");
                else
                    SetRowState("s:upscaler_sharpener", true, null);

                // In-Game Frame Generation vs Lossless Scaling
                bool mfgDllPresent = FindMfgUnlockerDll() != null;
                bool mfgToggleOn = IsMfgUnlockerEnabled();
                if (lsOn)
                {
                    SetRowState("s:frame_generation", false, "Locked: Turn off Lossless Scaling first (prevents double Frame Gen)");
                    SetRowState("s:frame_generator", false, "Locked: In-game Frame Generation is off while Lossless Scaling is active");
                    SetRowState("l:mfg_unlocker", false, "Locked: Turn off Lossless Scaling first (prevents double Frame Gen)");
                    SetRowState("l:fg_guard", false, "Locked: Only used with in-game AMD FSR 2x");
                }
                else if (taauOnly)
                {
                    SetRowState("s:frame_generation", false, "Disabled: Requires DLSS, FSR or XeSS upscaler");
                    SetRowState("s:frame_generator", false, "Disabled: In-game Frame Generation is Off");
                    SetRowState("l:mfg_unlocker", false, "Disabled: Requires DLSS, FSR or XeSS upscaler");
                    SetRowState("l:fg_guard", false, "Disabled: In-game Frame Generation is Off");
                }
                else
                {
                    SetRowState("s:frame_generation", true, null);
                    SetRowState("s:frame_generator", inGameFgOn, "Disabled: Enable in-game Frame Generation first");
                    string genRaw = settings.Get("frame_generator", "default").ToLowerInvariant();
                    string effGen = genRaw == "default"
                        ? ((hwInfo.IsRtx4050 && hwInfo.HasDlssFg) || mfgToggleOn ? "dlss" : "fsr")
                        : genRaw;
                    if (!hwInfo.IsNvidiaRtx)
                        SetRowState("l:mfg_unlocker", false, "Disabled: Requires an NVIDIA RTX GPU");
                    else if (!mfgDllPresent)
                        SetRowState("l:mfg_unlocker", false, "Disabled: MFGUnlocker.dll not found in mfg\\ beside dagger.exe");
                    else if (!inGameFgOn)
                        SetRowState("l:mfg_unlocker", false, "Disabled: Enable in-game Frame Generation first");
                    else
                        SetRowState("l:mfg_unlocker", true, null);
                    if (!inGameFgOn)
                        SetRowState("l:fg_guard", false, "Disabled: Enable in-game Frame Generation first");
                    else if (effGen != "fsr")
                        SetRowState("l:fg_guard", false, "Disabled: Only applies to AMD FSR 2x generator");
                    else
                        SetRowState("l:fg_guard", true, null);
                }

                // Lossless Scaling tab controls
                if (!lsInstalled)
                    SetRowState("l:ls_enabled", false, "Disabled: Install or link Lossless Scaling above first");
                else if (inGameFgOn)
                    SetRowState("l:ls_enabled", false, "Locked: Turn off in-game Frame Generation on Graphics tab first");
                else
                    SetRowState("l:ls_enabled", true, null);

                string lsAutoOffReason = "Disabled: Enable Lossless Scaling on Play first";
                SetRowState("l:ls_auto_scale", lsOn, lsAutoOffReason);
                bool lsAutoScale = launcher.Get("ls_auto_scale", "1") != "0";
                SetRowState("l:ls_auto_delay", lsOn && lsAutoScale, lsOn ? "Disabled: Auto-scale GTA Vi window is Off" : lsAutoOffReason);
                SetRowState("l:ls_close_on_exit", lsOn, lsAutoOffReason);

                SetRowState("l:ls_fg_engine", lsOn, lsAutoOffReason);
                bool lsFgEngineOn = !string.Equals(launcher.Get("ls_fg_engine", "LSFG3"), "Off", StringComparison.OrdinalIgnoreCase);
                string lsFgOffReason = lsOn ? "Disabled: LSFG model is set to Off (Scaling only)" : lsAutoOffReason;
                SetRowState("l:ls_fg_mode", lsOn && lsFgEngineOn, lsFgOffReason);
                bool lsAdaptive = string.Equals(launcher.Get("ls_fg_mode", "FIXED"), "ADAPTIVE", StringComparison.OrdinalIgnoreCase);
                SetRowState("l:ls_fg_mult", lsOn && lsFgEngineOn && !lsAdaptive, !lsOn ? lsAutoOffReason : (!lsFgEngineOn ? lsFgOffReason : "Disabled: Only used in Fixed Multiplier mode"));
                SetRowState("l:ls_fg_target", lsOn && lsFgEngineOn && lsAdaptive, !lsOn ? lsAutoOffReason : (!lsFgEngineOn ? lsFgOffReason : "Disabled: Only used in Adaptive Target FPS mode"));
                SetRowState("l:ls_flow_scale", lsOn && lsFgEngineOn, lsFgOffReason);
                SetRowState("l:ls_perf_mode", lsOn && lsFgEngineOn, lsFgOffReason);

                SetRowState("l:ls_scaling_type", lsOn, lsAutoOffReason);
                SetRowState("l:ls_capture_api", lsOn, lsAutoOffReason);
                SetRowState("l:ls_queue_target", lsOn, lsAutoOffReason);
                SetRowState("l:ls_max_latency", lsOn, lsAutoOffReason);
                SetRowState("l:ls_sync_mode", lsOn, lsAutoOffReason);
                SetRowState("l:ls_hdr_support", lsOn, lsAutoOffReason);
                SetRowState("l:ls_gsync", lsOn, lsAutoOffReason);
                SetRowState("l:ls_draw_fps", lsOn, lsAutoOffReason);

                // Denoiser & Anti-Noise pipeline dependencies
                bool rrActive = svgf == "rr";
                SetRowState("l:shadow_denoise", !rrActive, "Disabled: Handled automatically by NVIDIA Ray Reconstruction");
                string shMode = launcher.Get("shadow_denoise", "default").ToLowerInvariant();
                bool glintsSupported = !rrActive && (shMode == "default" || shMode == "spatial");
                SetRowState("l:shadow_glints", glintsSupported, rrActive
                    ? "Disabled: Handled automatically by NVIDIA Ray Reconstruction"
                    : "Disabled: Only applies to Temporal or Spatial shadow filter");

                if (rrActive)
                    SetRowState("l:contact_light", false, "Disabled: Handled automatically by NVIDIA Ray Reconstruction");
                else if (!isDlss)
                    SetRowState("l:contact_light", false, "Disabled: Only applies to NVIDIA DLSS Super Resolution");
                else
                    SetRowState("l:contact_light", true, null);

                // Motion blur sub-options
                bool mbOn = !string.Equals(settings.Get("motion_blur", "default"), "off", StringComparison.OrdinalIgnoreCase);
                SetRowState("s:motion_blur", !lsOn, "Locked: Must stay Off while Lossless Scaling optical flow is active");
                SetRowState("s:motion_blur_limit", mbOn && !lsOn, "Disabled: Motion blur is Off");
                SetRowState("s:motion_blur_scale", mbOn && !lsOn, "Disabled: Motion blur is Off");

                // Display: Window mode, Reflex, RTX Dynamic Vibrance
                SetRowState("s:display_mode", !lsOn, "Locked: Borderless Fullscreen is required for Lossless Scaling capture");
                SetRowState("s:reflex", hwInfo.IsNvidiaRtx, "Disabled: Requires an NVIDIA RTX GPU");

                // Advanced: Smart Auto VRAM Tuner locks out the manual fixed budget slider
                bool vramAutoMode = !string.Equals(launcher.Get("vram_budget_mode", "auto"), "manual", StringComparison.OrdinalIgnoreCase);
                SetRowState("l:card_budget_mb", !vramAutoMode, "Auto-managed by Smart VRAM Tuner (switch to Manual above to set a fixed MB cap)");

                if (!isDlss)
                    SetRowState("l:night_lift", false, "Disabled: Runs inside the DLSS linear-HDR pass (use Brightness gamma above for FSR/XeSS)");
                else
                    SetRowState("l:night_lift", true, null);

                if (!hwInfo.IsNvidiaRtx)
                {
                    SetRowState("l:rtx_dynamic_vibrance", false, "Disabled: Requires an NVIDIA RTX GPU (use In-Game Vibrance below)");
                    SetRowState("l:rtx_vibrance_intensity", false, "Disabled: Requires an NVIDIA RTX GPU");
                    SetRowState("l:rtx_vibrance_saturation", false, "Disabled: Requires an NVIDIA RTX GPU");
                }
                else if (lsOn)
                {
                    SetRowState("l:rtx_dynamic_vibrance", false, "Auto-bypassed: Disabled while Lossless Scaling overlay is active (prevents color pulsing)");
                    SetRowState("l:rtx_vibrance_intensity", false, "Auto-bypassed while Lossless Scaling is active");
                    SetRowState("l:rtx_vibrance_saturation", false, "Auto-bypassed while Lossless Scaling is active");
                }
                else
                {
                    SetRowState("l:rtx_dynamic_vibrance", true, null);
                    bool rtxVibOn = launcher.Get("rtx_dynamic_vibrance", "default") != "0";
                    SetRowState("l:rtx_vibrance_intensity", rtxVibOn, "Disabled: RTX Dynamic Vibrance is Off");
                    SetRowState("l:rtx_vibrance_saturation", rtxVibOn, "Disabled: RTX Dynamic Vibrance is Off");
                }

                // Advanced: Debug logging & GPU timings
                SetRowState("l:gpu_timings", debugOn, "Disabled: Enable Standard or Full Debug mode first");
                SetRowState("l:game_log", !debugOn, "Auto-enabled: Already active under Debug mode");

                UpdatePlayLsChip();
                UpdatePlaySummaryCards();
            }
            finally
            {
                syncingDeps = false;
            }
        }

        void UpdatePlayLsChip()
        {
            if (playLsChipText == null) return;
            bool enabled = launcher.Get("ls_enabled", "0") == "1";
            string exe = LosslessScaling.FindExe(launcher);
            if (enabled && !string.IsNullOrEmpty(exe))
            {
                string mode = launcher.Get("ls_fg_mode", "FIXED");
                string detail = string.Equals(mode, "ADAPTIVE", StringComparison.OrdinalIgnoreCase)
                    ? "Adaptive " + launcher.Get("ls_fg_target", "60") + " FPS"
                    : launcher.Get("ls_fg_mult", "2") + "x";
                playLsChipText.Text = "LSFG 3.1  ·  " + detail;
            }
            else if (!string.IsNullOrEmpty(exe))
            {
                playLsChipText.Text = "Lossless Scaling  ·  Installed";
            }
            else if (LosslessScaling.FindInstallerZip() != null)
            {
                playLsChipText.Text = "Lossless Scaling  ·  ZIP Ready";
            }
            else
            {
                playLsChipText.Text = "Lossless Scaling  ·  Not Installed";
            }
        }

        void UpdateLosslessUi()
        {
            UpdatePlayLsChip();
            if (lsStatusTitle == null) return;
            string exe = LosslessScaling.FindExe(launcher);
            string zip = LosslessScaling.FindInstallerZip();
            bool localInstall = !string.IsNullOrEmpty(exe) && exe.StartsWith(LosslessScaling.InstallDir, StringComparison.OrdinalIgnoreCase);

            if (!string.IsNullOrEmpty(exe))
            {
                string ver = LosslessScaling.GetInstalledVersion(exe);
                string winHdrState = LosslessScaling.IsWindowsHdrEnabled() ? "Windows HDR: ON (auto-matched)" : "Windows HDR: OFF (SDR)";
                lsStatusTitle.Text = "Installed — Lossless Scaling " + ver + (localInstall ? " (Local DaggerPort install)" : " (External install)") + "  ·  " + winHdrState;
                lsStatusDetail.Text = "Executable: " + exe + "\nProfile sync target: " + LosslessScaling.SettingsXmlPath + "  ->  " + LosslessScaling.ResolveGameExe();
                if (lsInstallBtn != null) lsInstallBtn.Content = zip != null ? "Reinstall from " + Path.GetFileName(zip) : "Reinstall from ZIP...";
                if (lsOpenBtn != null) lsOpenBtn.IsEnabled = true;
                if (lsUninstallBtn != null) lsUninstallBtn.Visibility = localInstall ? Visibility.Visible : Visibility.Collapsed;
            }
            else if (zip != null)
            {
                lsStatusTitle.Text = "Ready to install — detected " + Path.GetFileName(zip);
                lsStatusDetail.Text = "Archive: " + zip + "\nClick \"Install from ZIP\" to extract cleanly into tools\\LosslessScaling and configure the DaggerPort profile automatically.";
                if (lsInstallBtn != null) lsInstallBtn.Content = "Install " + Path.GetFileName(zip);
                if (lsOpenBtn != null) lsOpenBtn.IsEnabled = false;
                if (lsUninstallBtn != null) lsUninstallBtn.Visibility = Visibility.Collapsed;
            }
            else
            {
                lsStatusTitle.Text = "Not installed";
                lsStatusDetail.Text = "Place Lossless-Scaling-3.3.zip beside DaggerLauncher.exe or click \"Browse ZIP / EXE...\" to install from a ZIP archive or link your Steam LosslessScaling.exe.";
                if (lsInstallBtn != null) lsInstallBtn.Content = "Install from ZIP...";
                if (lsOpenBtn != null) lsOpenBtn.IsEnabled = false;
                if (lsUninstallBtn != null) lsUninstallBtn.Visibility = Visibility.Collapsed;
            }
            if (!syncingDeps) SyncDependencies();
        }

        void EnforceLosslessGameCompatibility()
        {
            settings.Set("frame_generation", "off");
            settings.Set("display_mode", "borderless");
            settings.Set("motion_blur", "off");
            RefreshControls();
        }

        void ApplyLosslessOptimalPreset()
        {
            string exe = LosslessScaling.FindExe(launcher);
            if (string.IsNullOrEmpty(exe))
            {
                string zip = LosslessScaling.FindInstallerZip();
                if (zip != null)
                {
                    InstallLosslessZipAsync(zip, true);
                    return;
                }
                Status("Install Lossless Scaling first (click Install from ZIP or Browse ZIP / EXE).");
                return;
            }
            ApplyLosslessOptimalSettingsCore();
        }

        void ApplyLosslessOptimalSettingsCore()
        {
            bool highRes = hwInfo.ScreenW >= 2560 || hwInfo.ScreenH >= 1440;
            launcher.Set("ls_enabled", "1");
            launcher.Set("ls_fg_engine", "LSFG3");
            launcher.Set("ls_fg_mode", "FIXED");
            launcher.Set("ls_fg_mult", "2");
            launcher.Set("ls_fg_target", "60");
            launcher.Set("ls_flow_scale", highRes ? "65" : "75");
            launcher.Set("ls_perf_mode", "0");
            launcher.Set("ls_scaling_type", "Off");
            launcher.Set("ls_capture_api", LosslessScaling.IsWindowsHdrEnabled() ? "WGC" : "DXGI");
            launcher.Set("ls_hdr_support", "auto");
            launcher.Set("ls_queue_target", "0");
            launcher.Set("ls_max_latency", "1");
            launcher.Set("ls_sync_mode", "DEFAULT");
            launcher.Set("ls_auto_scale", "1");
            launcher.Set("ls_auto_delay", "4");
            launcher.Set("ls_gsync", "1");
            launcher.Set("ls_draw_fps", "1");
            launcher.Set("ls_close_on_exit", "1");

            // Coordinate real settings.ini keys for crisp optical flow & zero double-FG.
            settings.Set("frame_generation", "off");
            settings.Set("display_mode", "borderless");
            settings.Set("motion_blur", "off");
            settings.Set("sync_interval", "default");
            settings.Set("frame_rate", "30");

            RefreshControls();
            SaveAll();
            string err;
            bool winHdr = LosslessScaling.IsWindowsHdrEnabled();
            string api = winHdr ? "WGC" : "DXGI";
            if (LosslessScaling.SyncProfile(launcher, settings, out err))
                Status("Optimal Lossless Scaling LSFG 3.1 preset applied (Fixed 2x, " + api + (winHdr ? " + HDR Support" : "") + ", Flow " + (highRes ? "65%" : "75%") + ", Latency 1, in-game FG off).");
            else
                Status("Preset saved, but Settings.xml sync failed: " + err);
            UpdateLosslessUi();
        }

        void InstallLosslessAutoOrBrowse()
        {
            if (lsInstalling) { Status("Lossless Scaling installation is already in progress."); return; }
            string zip = LosslessScaling.FindInstallerZip();
            if (zip != null)
            {
                InstallLosslessZipAsync(zip, false);
                return;
            }
            BrowseLosslessZipOrExe();
        }

        void BrowseLosslessZipOrExe()
        {
            if (lsInstalling) { Status("Lossless Scaling installation is already in progress."); return; }
            var dlg = new Microsoft.Win32.OpenFileDialog
            {
                Title = "Select Lossless Scaling ZIP archive or LosslessScaling.exe",
                Filter = "Lossless Scaling (*.zip;LosslessScaling.exe)|*.zip;LosslessScaling.exe|ZIP Archives (*.zip)|*.zip|Executable (*.exe)|*.exe"
            };
            if (dlg.ShowDialog() != true) return;
            string picked = dlg.FileName;
            if (picked.EndsWith(".exe", StringComparison.OrdinalIgnoreCase))
            {
                launcher.Set("ls_exe_path", picked);
                SaveAll();
                string err;
                LosslessScaling.SyncProfile(launcher, settings, out err);
                UpdateLosslessUi();
                Status("Linked existing Lossless Scaling: " + picked);
            }
            else
            {
                InstallLosslessZipAsync(picked, false);
            }
        }

        void InstallLosslessZipAsync(string zipPath, bool applyPresetAfter)
        {
            lsInstalling = true;
            if (lsInstallBtn != null) lsInstallBtn.IsEnabled = false;
            Status("Installing Lossless Scaling from " + Path.GetFileName(zipPath) + "...");
            System.Threading.Tasks.Task.Factory.StartNew(delegate
            {
                string exe, err;
                bool ok = LosslessScaling.InstallFromZip(zipPath, launcher, out exe, out err);
                Dispatcher.BeginInvoke(new Action(delegate
                {
                    lsInstalling = false;
                    if (lsInstallBtn != null) lsInstallBtn.IsEnabled = true;
                    if (!ok)
                    {
                        Status("Lossless Scaling install failed: " + err);
                        UpdateLosslessUi();
                        return;
                    }
                    if (applyPresetAfter)
                    {
                        ApplyLosslessOptimalSettingsCore();
                    }
                    else
                    {
                        SaveAll();
                        string syncErr;
                        LosslessScaling.SyncProfile(launcher, settings, out syncErr);
                        UpdateLosslessUi();
                        Status("Lossless Scaling installed and DaggerPort profile synced.");
                    }
                }));
            });
        }

        void OpenLosslessUi()
        {
            SaveAll();
            string err;
            if (LosslessScaling.OpenUi(launcher, settings, out err))
                Status("Opened Lossless Scaling.");
            else
                Status("Could not open Lossless Scaling: " + err);
        }

        void UninstallLosslessLocal()
        {
            if (lsInstalling) return;
            string err;
            if (LosslessScaling.UninstallLocal(launcher, out err))
            {
                RefreshControls();
                SaveAll();
                UpdateLosslessUi();
                Status("Local Lossless Scaling removed.");
            }
            else
            {
                Status("Uninstall failed: " + err);
            }
        }

        static readonly string[] QOpts = { "default|Default", "low|Low", "medium|Medium", "high|High", "ultra|Ultra" };
        static readonly string[] SwOpts = { "default|Default", "off|Off", "on|On" };

        void ApplyEngineFilter(string query)
        {
            string q = (query ?? "").Trim().ToLowerInvariant();
            for (int i = 0; i < engineFilterRows.Count; i++)
            {
                var h = engineFilterRows[i];
                bool match = q.Length == 0 || (h.SearchText != null && h.SearchText.IndexOf(q, StringComparison.Ordinal) >= 0);
                h.Row.Visibility = match ? Visibility.Visible : Visibility.Collapsed;
                if (h.Divider != null) h.Divider.Visibility = match ? Visibility.Visible : Visibility.Collapsed;
            }
            for (int i = 0; i < engineSectionCards.Count; i++)
            {
                var card = engineSectionCards[i];
                var sp = card.Child as StackPanel;
                bool anyVisible = false;
                if (sp != null)
                {
                    bool seenFirst = false;
                    foreach (UIElement child in sp.Children)
                    {
                        var g = child as Grid;
                        if (g != null && g.Visibility == Visibility.Visible)
                        {
                            anyVisible = true;
                            if (!seenFirst) seenFirst = true;
                        }
                    }
                    // Hide leading divider before the first visible row in a filtered section
                    bool beforeFirstRow = true;
                    foreach (UIElement child in sp.Children)
                    {
                        var b = child as Border;
                        var g = child as Grid;
                        if (g != null && g.Visibility == Visibility.Visible) beforeFirstRow = false;
                        else if (b != null && beforeFirstRow) b.Visibility = Visibility.Collapsed;
                    }
                }
                card.Visibility = anyVisible ? Visibility.Visible : Visibility.Collapsed;
                if (i < engineSectionHeaders.Count) engineSectionHeaders[i].Visibility = anyVisible ? Visibility.Visible : Visibility.Collapsed;
            }
        }

        StackPanel EngineSection(StackPanel body, string header)
        {
            var hdr = new TextBlock { Text = header.ToUpperInvariant(), FontSize = 11, FontWeight = FontWeights.Bold, Foreground = B("Accent"), Margin = new Thickness(2, 10, 0, 8) };
            body.Children.Add(hdr);
            var card = new Border { Background = B("Card"), CornerRadius = new CornerRadius(10), BorderBrush = B("Line"), BorderThickness = new Thickness(1), Padding = new Thickness(18, 6, 18, 6), Margin = new Thickness(0, 0, 0, 10) };
            var sp = new StackPanel();
            card.Child = sp;
            body.Children.Add(card);
            engineSectionHeaders.Add(hdr);
            engineSectionCards.Add(card);
            return sp;
        }

        ComboBox EngineChoice(StackPanel card, string key, string label, string help, params string[] options)
        {
            var cb = Choice(card, settings, key, label, help, options);
            List<RowHandle> list;
            if (boundRows.TryGetValue(BindKey(settings, key), out list) && list.Count > 0)
            {
                engineFilterRows.Add(list[list.Count - 1]);
            }
            return cb;
        }

        FrameworkElement EngineRtPage()
        {
            StackPanel body;
            var page = Page("Engine & RT", "Full fine-grained engine graphics settings (lighting, ray tracing, shadows, water, materials, vehicles, hair, and LOD distances). Leave at Default for optimal auto-tuned values.", out body);

            var tools = Section(body, "Search & quick actions");
            var searchBox = new TextBox { Text = "", ToolTip = "Type to filter settings (e.g. shadow, water, rt, lod, hair, tree)" };
            searchBox.TextChanged += delegate { ApplyEngineFilter(searchBox.Text); };
            Row(tools, "Filter settings", "Instantly narrow down Engine & RT dials by keyword (e.g. shadow, water, rt, lod, hair, grass).", searchBox);
            Row(tools, "Reset Engine & RT dials", "Resets every setting on this page back to Default without changing your preset, upscaler, or VRAM budget.",
                Action("Reset all to Default", ResetEngineRtDefaults, false));

            var lt = EngineSection(body, "Lighting & atmosphere");
            EngineChoice(lt, "lighting_quality", "Lighting quality", "Direct and indirect scene lighting precision.", QOpts);
            EngineChoice(lt, "global_illumination_quality", "Global illumination quality", "Ray-traced / bounced diffuse global illumination quality.", QOpts);
            EngineChoice(lt, "subsurface_scatter_quality", "Subsurface scattering", "Light scattering through skin, foliage and translucent surfaces.", QOpts);
            EngineChoice(lt, "alpha_transmission", "Light through thin surfaces", "Light transmission through leaves, fabric and thin alpha surfaces.", QOpts);
            EngineChoice(lt, "timecycle_quality", "Time-of-day quality", "Atmosphere, sky and time-of-day transition quality.", QOpts);
            EngineChoice(lt, "volumetrics_quality", "Volumetrics quality", "Fog, clouds and light-shaft volumetric density.", QOpts);
            EngineChoice(lt, "volumetrics_lighting_quality", "Volumetric lighting quality", "Shading precision of volumetric fog and god-rays.", QOpts);
            EngineChoice(lt, "volumetrics_raymarch_resolution_unclamped", "Volumetric full resolution", "Unclamped ray-marching resolution for volumetric effects (heavy GPU cost).", SwOpts);
            EngineChoice(lt, "lens_flares_screen_res_div_exponent", "Lens flare resolution shift", "Power-of-two resolution divider for lens flares (0 = sharpest).",
                "default|Default", "0|0 (Full)", "1|1 (1/2)", "2|2 (1/4)", "3|3 (1/8)", "4|4 (1/16)");

            var sh = EngineSection(body, "Shadows & ray tracing");
            EngineChoice(sh, "directional_shadow_quality", "Sun shadow quality", "Resolution and cascade quality of directional sun shadows.", QOpts);
            EngineChoice(sh, "local_shadow_quality", "Local shadow quality", "Shadow resolution for streetlamps, headlights and indoor lights.", QOpts);
            EngineChoice(sh, "shadow_soft_shadows", "Soft shadows", "Soft penumbra filtering quality.", QOpts);
            EngineChoice(sh, "directional_screen_space_shadow_quality", "Sun screen-space shadows", "Fine contact shadows traced in screen space for sunlight.",
                "default|Default", "0|0 (Off)", "1|1 (Low)", "2|2 (Medium)", "3|3 (High)");
            EngineChoice(sh, "world_height_shadow_quality", "Height-map shadow quality", "Distant terrain and skyline height-map shadows (Auto upgrades to 2).",
                "default|Default (Auto)", "0|0 (Off)", "1|1 (Low)", "2|2 (High)", "3|3 (Ultra)");
            EngineChoice(sh, "rt_directional_shadows", "Ray-traced sun shadows", "Ray-traced directional sunlight shadows.", QOpts);
            EngineChoice(sh, "rt_local_shadows", "Ray-traced local shadows", "Ray-traced shadows for local point and spot lights (higher VRAM/GPU cost).", QOpts);
            EngineChoice(sh, "rt_lod_light_shadows", "Ray-traced distant lights", "Enable ray-traced shadows for distant LOD lights.", SwOpts);
            EngineChoice(sh, "rt_dynamic_shadows", "Ray-traced moving shadows", "Enable ray-traced shadows from dynamic moving objects.", SwOpts);
            EngineChoice(sh, "bvh_quality", "Ray-tracing BVH quality", "Detail level of ray-tracing acceleration structures.", QOpts);
            EngineChoice(sh, "shadow_alpha_shadow_quality", "See-through shadow quality", "Shadow precision for alpha-tested foliage and fences.", QOpts);
            EngineChoice(sh, "shadow_alpha_tinted_shadows", "Tinted see-through shadows", "Color-tinted shadows through translucent materials.", SwOpts);
            EngineChoice(sh, "shadow_grass_shadows", "Grass shadows", "Shadow casting and receiving on grass.", QOpts);
            EngineChoice(sh, "shadow_long_shadows", "Long shadows", "Extended shadow casting at sunrise and sunset.", SwOpts);
            EngineChoice(sh, "shadow_particle_shadows", "Particle shadows", "Shadows cast by smoke and particle clouds.", SwOpts);

            var rw = EngineSection(body, "Reflections & water");
            EngineChoice(rw, "reflection_quality", "Reflection quality", "Overall quality of world and surface reflections.", QOpts);
            EngineChoice(rw, "mirror_quality", "Mirror quality", "Resolution and detail inside planar mirrors.", QOpts);
            EngineChoice(rw, "ssro_sample_count", "Screen-space samples", "Sample count for screen-space reflection and occlusion.",
                "default|Default", "1|1", "2|2", "4|4", "8|8");
            EngineChoice(rw, "water_quality", "Water quality", "Overall ocean, canal and pool rendering quality.", QOpts);
            EngineChoice(rw, "water_lighting_quality", "Water lighting quality", "Shading and caustics precision on water surfaces.", QOpts);
            EngineChoice(rw, "water_simulation_quality", "Water simulation quality", "Fluid physics and wake simulation resolution.", QOpts);
            EngineChoice(rw, "water_surface_wave_sim_quality", "Water wave simulation", "Surface wave crest and foam simulation detail.", QOpts);
            EngineChoice(rw, "water_tessellation_quality", "Water tessellation", "Geometric mesh subdivision of ocean waves.", QOpts);
            EngineChoice(rw, "water_reflection_ssr", "Water screen-space reflection", "Enable screen-space reflections across water.", SwOpts);
            EngineChoice(rw, "water_reflection_res_x", "Water reflection width", "Horizontal resolution of planar water reflection maps.",
                "default|Default", "256|256", "512|512", "1024|1024", "2048|2048");
            EngineChoice(rw, "water_reflection_res_y", "Water reflection height", "Vertical resolution of planar water reflection maps.",
                "default|Default", "128|128", "256|256", "512|512", "1024|1024");

            var wm = EngineSection(body, "World, characters, vehicles & materials");
            EngineChoice(wm, "texture_quality", "Texture quality", "Base engine texture quality tier.", QOpts);
            EngineChoice(wm, "manual_mip_bias", "Texture level bias", "Manual mipmap bias (negative = sharper, positive = softer).",
                "default|Default", "-2|-2.0", "-1|-1.0", "-0.5|-0.5", "0|0.0", "0.5|0.5", "1|1.0");
            EngineChoice(wm, "max_tex_upgrades_per_frame", "Texture upgrades per frame", "Maximum streamed texture mip upgrades allowed per frame (Auto: 24 on 8 GB, 40 on 12+ GB).",
                "default|Default (Auto)", "1|1", "2|2", "5|5", "10|10", "20|20", "40|40");
            EngineChoice(wm, "decoration_resolution_shift", "Decoration texture shift", "Power-of-two downshift for minor decoration textures (0 = full).",
                "default|Default", "0|0 (Full)", "1|1 (1/2)", "2|2 (1/4)", "3|3 (1/8)");
            EngineChoice(wm, "vehicle_max_texture_quality", "Vehicle texture limit", "Maximum texture quality for vehicles.", QOpts);
            EngineChoice(wm, "vehicle_lod_bias", "Vehicle detail bias", "Geometry LOD bias for vehicles.",
                "default|Default", "-1|-1.0", "-0.5|-0.5", "0|0.0", "0.5|0.5", "1|1.0");
            EngineChoice(wm, "vehicle_hd_count", "High-detail vehicles", "Maximum vehicles simultaneously rendered with full HD geometry.",
                "default|Default", "0|0", "1|1", "2|2", "3|3", "4|4", "6|6", "8|8");
            EngineChoice(wm, "weapon_max_texture_quality", "Weapon texture limit", "Maximum texture quality for weapons.", QOpts);
            EngineChoice(wm, "damage_models_enabled", "Damage models", "Deformation and damage meshes on vehicles and props.", SwOpts);
            EngineChoice(wm, "hair_simulation_quality", "Hair simulation quality", "Strand physics and shading detail for character hair.", QOpts);
            EngineChoice(wm, "hair_gpu_memory_budget", "Hair memory budget", "GPU memory pool budget reserved for hair strands.", QOpts);
            EngineChoice(wm, "fur_display_quality", "Fur display quality", "Rendering detail for fur and fuzzy fabrics.", QOpts);
            EngineChoice(wm, "tree_quality", "Tree quality", "Foliage branch and canopy detail (Auto adapts to VRAM).", QOpts);
            EngineChoice(wm, "tree_tessellation_enabled", "Tree tessellation", "Geometric tessellation on tree trunks and bark.", SwOpts);
            EngineChoice(wm, "tessellation", "Tessellation", "Terrain and surface displacement tessellation level.", QOpts);
            EngineChoice(wm, "pom_quality", "Parallax occlusion quality", "Depth-parallax surface relief quality.", QOpts);
            EngineChoice(wm, "deepsurface_quality", "Deep surface quality", "Deformable sand, mud and deep surface detail.", QOpts);
            EngineChoice(wm, "particle_quality", "Particle quality", "Resolution and count of smoke, sparks, splashes and debris.", QOpts);
            EngineChoice(wm, "decal_quality", "Decal quality", "Road markings, scuffs, tire tracks and surface decals.", QOpts);

            var ld = EngineSection(body, "LOD & texture distance scales");
            string[] scaleStd = { "default|Default", "0.25|0.25", "0.5|0.5", "0.75|0.75", "1|1.0", "1.5|1.5", "2|2.0", "4|4.0" };
            EngineChoice(ld, "lod_scale", "Object detail distance", "Overrides Draw distance object LOD scale directly.", scaleStd);
            EngineChoice(ld, "grass_lod", "Grass detail distance", "Overrides Draw distance grass LOD scale directly.", scaleStd);
            EngineChoice(ld, "small_cull_threshold", "Small object cull size", "Screen-size threshold under which tiny objects are culled.",
                "default|Default", "0|0", "0.5|0.5", "1|1.0", "2|2.0", "4|4.0");
            EngineChoice(ld, "tex_lod_scale_global", "Texture distance (global)", "Global texture detail distance multiplier.", scaleStd);
            EngineChoice(ld, "tex_lod_scale_mat_high", "Texture distance (high mat.)", "Distance scale for high-detail materials.",
                "default|Default", "0.0625|0.0625", "0.125|0.125", "0.1875|0.1875", "0.25|0.25", "0.375|0.375", "0.5|0.5", "1|1.0");
            EngineChoice(ld, "tex_lod_scale_mat_med", "Texture distance (medium mat.)", "Distance scale for medium-detail materials.",
                "default|Default", "0.125|0.125", "0.25|0.25", "0.375|0.375", "0.5|0.5", "0.75|0.75", "1|1.0", "2|2.0");
            EngineChoice(ld, "tex_lod_scale_mat_low", "Texture distance (low mat.)", "Distance scale for low-detail materials.", scaleStd);
            EngineChoice(ld, "tex_lod_scale_buildings", "Texture distance (buildings)", "Distance scale for building facades.", scaleStd);
            EngineChoice(ld, "tex_lod_scale_objects", "Texture distance (objects)", "Distance scale for world props and objects.", scaleStd);
            EngineChoice(ld, "tex_lod_scale_hd", "Texture distance (HD models)", "Distance scale for high-detail models.", scaleStd);
            EngineChoice(ld, "tex_lod_scale_orphan_hd", "Texture distance (lone HD)", "Distance scale for standalone HD models.", scaleStd);
            EngineChoice(ld, "tex_lod_scale_lod", "Texture distance (distant LOD)", "Distance scale for distant LOD models.",
                "default|Default", "0.5|0.5", "1|1.0", "1.5|1.5", "2|2.0", "3|3.0", "4|4.0", "8|8.0");
            EngineChoice(ld, "tex_lod_scale_slod1", "Texture distance (far SLOD 1)", "Distance scale for far models, level 1.",
                "default|Default", "1|1.0", "2|2.0", "3|3.0", "4|4.0", "6|6.0", "8|8.0", "16|16.0");
            EngineChoice(ld, "tex_lod_scale_slod2", "Texture distance (far SLOD 2)", "Distance scale for far models, level 2.",
                "default|Default", "2|2.0", "4|4.0", "6|6.0", "8|8.0", "12|12.0", "16|16.0", "32|32.0");
            EngineChoice(ld, "tex_lod_scale_slod3", "Texture distance (far SLOD 3)", "Distance scale for far models, level 3.",
                "default|Default", "4|4.0", "8|8.0", "12|12.0", "16|16.0", "24|24.0", "32|32.0", "64|64.0");
            EngineChoice(ld, "tex_lod_scale_slod4", "Texture distance (far SLOD 4)", "Distance scale for far models, level 4.",
                "default|Default", "8|8.0", "16|16.0", "24|24.0", "32|32.0", "48|48.0", "64|64.0", "128|128.0");

            var eng = EngineSection(body, "Engine internals");
            EngineChoice(eng, "graphics_quality_preset", "Title preset number", "Internal engine quality preset value.",
                "default|Default", "0|0", "1|1", "2|2", "3|3");
            EngineChoice(eng, "sharpen_intensity", "Engine sharpening (adv.)", "Secondary internal sharpening parameter.",
                "default|Default", "0|0", "0.25|0.25", "0.5|0.5", "0.75|0.75", "1|1.0", "1.25|1.25", "1.5|1.5", "2|2.0");
            EngineChoice(eng, "async_compute_enabled", "Asynchronous compute", "Allows the engine to schedule work on its async compute queue.", SwOpts);
            EngineChoice(eng, "transfer_queues_enabled", "Transfer queues", "Allows the engine to use dedicated DMA transfer queues.", SwOpts);
            EngineChoice(eng, "map_msaa", "Map multisampling", "Multisampling anti-aliasing on the pause map.", SwOpts);
            return page;
        }

        void ResetEngineRtDefaults()
        {
            string[] keys = {
                "lighting_quality", "global_illumination_quality", "subsurface_scatter_quality", "alpha_transmission",
                "timecycle_quality", "volumetrics_quality", "volumetrics_lighting_quality", "volumetrics_raymarch_resolution_unclamped",
                "lens_flares_screen_res_div_exponent", "directional_shadow_quality", "local_shadow_quality", "shadow_soft_shadows",
                "directional_screen_space_shadow_quality", "world_height_shadow_quality", "rt_directional_shadows", "rt_local_shadows",
                "rt_lod_light_shadows", "rt_dynamic_shadows", "bvh_quality", "shadow_alpha_shadow_quality", "shadow_alpha_tinted_shadows",
                "shadow_grass_shadows", "shadow_long_shadows", "shadow_particle_shadows", "reflection_quality", "mirror_quality",
                "ssro_sample_count", "water_quality", "water_lighting_quality", "water_simulation_quality", "water_surface_wave_sim_quality",
                "water_tessellation_quality", "water_reflection_ssr", "water_reflection_res_x", "water_reflection_res_y",
                "texture_quality", "manual_mip_bias", "max_tex_upgrades_per_frame", "decoration_resolution_shift",
                "vehicle_max_texture_quality", "vehicle_lod_bias", "vehicle_hd_count", "weapon_max_texture_quality",
                "damage_models_enabled", "hair_simulation_quality", "hair_gpu_memory_budget", "fur_display_quality",
                "tree_quality", "tree_tessellation_enabled", "tessellation", "pom_quality", "deepsurface_quality",
                "particle_quality", "decal_quality", "lod_scale", "grass_lod", "small_cull_threshold",
                "tex_lod_scale_global", "tex_lod_scale_mat_high", "tex_lod_scale_mat_med", "tex_lod_scale_mat_low",
                "tex_lod_scale_buildings", "tex_lod_scale_objects", "tex_lod_scale_hd", "tex_lod_scale_orphan_hd",
                "tex_lod_scale_lod", "tex_lod_scale_slod1", "tex_lod_scale_slod2", "tex_lod_scale_slod3", "tex_lod_scale_slod4",
                "graphics_quality_preset", "sharpen_intensity", "async_compute_enabled", "transfer_queues_enabled", "map_msaa"
            };
            applyingPreset = true;
            updatingUi = true;
            try
            {
                foreach (var k in keys) settings.Set(k, "default");
                foreach (var r in refreshers) r();
            }
            finally
            {
                updatingUi = false;
                applyingPreset = false;
            }
            SyncDependencies();
            Status("Engine & RT settings reset to Default - press Save or Play.");
        }

        // ------------------------------------------------ recommended settings for this PC
        static double BudgetMax()
        {
            var hw = HardwareProbe.DetectCached();
            long top = Math.Max(hw.VramMb, hw.DxgiBudgetMb);
            return Math.Max(7500, Math.Floor(top / 100.0) * 100);
        }

        static double BudgetDefault()
        {
            var hw = HardwareProbe.DetectCached();
            return HardwareProbe.Recommend(hw).CardBudgetMb;
        }

        internal static void ReadGpu(out string name, out long vramMb)
        {
            var hw = HardwareProbe.DetectCached();
            name = hw.GpuName;
            vramMb = hw.VramMb;
        }

        void UpdateRecommendationSummary()
        {
            if (hwSummaryText == null || recSummaryText == null) return;
            var rec = HardwareProbe.Recommend(hwInfo);
            string vramPart = hwInfo.VramMb > 0
                ? string.Format(CultureInfo.InvariantCulture, "{0:0.#} GB VRAM", hwInfo.VramMb / 1024.0)
                : "VRAM Auto";
            if (hwInfo.DxgiBudgetMb > 0)
                vramPart += string.Format(CultureInfo.InvariantCulture, " (OS budget {0} MB)", hwInfo.DxgiBudgetMb);
            string cpuPart = string.IsNullOrEmpty(hwInfo.CpuName)
                ? string.Format(CultureInfo.InvariantCulture, "{0}T CPU", hwInfo.Threads)
                : string.Format(CultureInfo.InvariantCulture, "{0} ({1}T)", hwInfo.CpuName, hwInfo.Threads);
            hwSummaryText.Text = string.Format(CultureInfo.InvariantCulture,
                "Detected: {0}  ·  {1}  ·  {2}  ·  {3} GB RAM  ·  {4}x{5} @ {6} Hz",
                string.IsNullOrEmpty(hwInfo.GpuName) ? "Unknown GPU" : hwInfo.GpuName,
                vramPart, cpuPart, hwInfo.RamGb, hwInfo.ScreenW, hwInfo.ScreenH, hwInfo.RefreshHz);
            string upText = rec.Upscaler == "default"
                ? "Game TAAU"
                : string.Format(CultureInfo.InvariantCulture, "{0} {1}{2}",
                    rec.Upscaler.ToUpperInvariant(),
                    CultureInfo.InvariantCulture.TextInfo.ToTitleCase(rec.UpscalerMode),
                    rec.Upscaler == "dlss" ? " (Preset " + rec.DlssPreset + ")" : "");
            string fgText = rec.FrameGeneration == "off"
                ? "Off"
                : (rec.FrameGenerator == "dlss"
                    ? string.Format(CultureInfo.InvariantCulture, "{0} DLSS{1}", rec.FrameGeneration, rec.MfgUnlocker == "1" ? " (MFG)" : "")
                    : string.Format(CultureInfo.InvariantCulture, "{0} {1} + Guard", rec.FrameGeneration, rec.FrameGenerator.ToUpperInvariant()));
            string resText = rec.Resolution == "native"
                ? string.Format(CultureInfo.InvariantCulture, "Native {0}x{1}", hwInfo.ScreenW, hwInfo.ScreenH)
                : rec.Resolution;
            string profText = rec.ConsoleProfile == "series-s" ? "Series S" : "Series X";
            recSummaryText.Text = string.Format(CultureInfo.InvariantCulture,
                "Recommended: {0} · {1} ({2})  ·  {3}  ·  FG: {4}  ·  Cap: {5} FPS  ·  Budget: {6} MB ({7})  ·  SVGF v3.4 + Anti-Noise",
                rec.TierName, profText, resText, upText, fgText, rec.FrameRate, rec.CardBudgetMb,
                rec.CompactVram == "1" ? "Compact" : rec.CompactVram == "0" ? "Standard" : "Auto");
        }

        void ApplyAntiNoiseDefaults(bool fgActive)
        {
            // Enforce the full clean rendering and anti-noise pipeline so no stale
            // setting can leave black blotches, wheel blur, wall shimmer, or FG ghosting.
            launcher.Set("shader_set", "default");
            launcher.Set("svgf_engine", "default");
            launcher.Set("wheel_stabilize", "default");
            launcher.Set("shadow_denoise", "default");
            launcher.Set("shadow_glints", "default");
            launcher.Set("contact_light", "default");
            launcher.Set("fg_guard", "1");
            launcher.Set("direct_heap", "default");
            settings.Set("vrs_enabled", "off");
            settings.Set("taa", "default");
            settings.Set("ray_reconstruction", "off");
            settings.Set("upscaler_sharpener", "rcas");
            settings.Set("motion_blur", fgActive ? "off" : "on");
        }

        void ApplyRecommended(bool autoSave)
        {
            var rec = HardwareProbe.Recommend(hwInfo);
            applyingPreset = true;
            updatingUi = true;
            try
            {
                // Apply base tier first, then layer exact per-hardware precision overrides.
                ApplyPresetCore(rec.Tier + 1, false);
                launcher.Set("console_profile", rec.ConsoleProfile);
                launcher.Set("resolution", rec.Resolution);
                launcher.Set("vram_budget_mode", "auto");
                launcher.Set("card_budget_mb", rec.CardBudgetMb.ToString(CultureInfo.InvariantCulture));
                launcher.Set("compact_vram", rec.CompactVram);
                launcher.Set("dlss_preset", rec.DlssPreset);
                launcher.Set("rtx_dynamic_vibrance", "0");
                launcher.Set("rtx_vibrance_intensity", "50");
                launcher.Set("rtx_vibrance_saturation", "50");
                launcher.Set("vibrance", rec.InGameVibrance);
                launcher.Set("audio_buffer_ms", rec.AudioBufferMs);
                launcher.Set("audio_priority", "1");

                settings.Set("upscaler", rec.Upscaler);
                settings.Set("upscaler_mode", rec.UpscalerMode);
                settings.Set("upscaler_sharpening", rec.Sharpening);
                settings.Set("scaling_mode", "default");
                settings.Set("frame_generation", rec.FrameGeneration);
                settings.Set("frame_generator", rec.FrameGenerator);
                launcher.Set("mfg_unlocker", rec.MfgUnlocker);
                settings.Set("frame_rate", rec.FrameRate);
                settings.Set("desired_fps", rec.FrameRate);
                settings.Set("sync_interval", "1");
                settings.Set("reflex", hwInfo.IsNvidiaRtx ? "boost" : "default");
                settings.Set("display_mode", "borderless");

                settings.Set("texture_detail", rec.TextureDetail);
                settings.Set("ped_max_texture_quality", rec.PedTextureQuality);
                settings.Set("ped_prop_max_texture_quality", rec.PedTextureQuality);
                settings.Set("draw_scale", rec.DrawScale);
                settings.Set("crowd_density", rec.CrowdDensity);
                settings.Set("traffic_density", rec.TrafficDensity);
                settings.Set("lighting_quality", rec.LightingQuality);
                settings.Set("global_illumination_quality", rec.GiQuality);
                settings.Set("directional_shadow_quality", rec.DirectionalShadowQuality);
                settings.Set("shadow_soft_shadows", rec.SoftShadowQuality);
                settings.Set("subsurface_scatter_quality", rec.SssQuality);
                settings.Set("alpha_transmission", rec.AlphaTransmission);
                settings.Set("tree_quality", rec.TreeQuality);
                settings.Set("decal_quality", rec.DecalQuality);
                settings.Set("imposter_quality", rec.ImposterQuality);
                settings.Set("texture_streaming_quality", rec.TextureStreamingQuality);
                settings.Set("max_tex_upgrades_per_frame", rec.MaxTexUpgrades);
                settings.Set("world_height_shadow_quality", rec.WorldHeightShadowQuality);

                // Series X 8 GB high-FPS + full-fidelity tuning: keeps native Series X
                // skin SSS, backlit alpha transmission, mirrors, POM, tinted/grass/particle
                // shadows, and ultra volumetrics while eliminating above-Series-X GPU stalls
                // (`volumetrics_lighting_quality=high`, `reflection_quality=medium`, `lens_flares=1`)
                // and enabling Reflex Boost + 60 Hz simulation clock for lowest turning latency.
                if (rec.ConsoleProfile == "series-x" && hwInfo.VramMb < 10000)
                {
                    settings.Set("frame_rate", "60");
                    settings.Set("desired_fps", "60");
                    settings.Set("crowd_density", "85%");
                    settings.Set("traffic_density", "85%");
                    settings.Set("small_cull_threshold", "0.5");
                    settings.Set("manual_mip_bias", "-0.5");
                    settings.Set("ssro_sample_count", "2");
                    settings.Set("reflection_quality", "medium");
                    settings.Set("mirror_quality", "high");
                    settings.Set("volumetrics_quality", "ultra");
                    settings.Set("volumetrics_lighting_quality", "medium");
                    settings.Set("volumetrics_raymarch_resolution_unclamped", "off");
                    settings.Set("lens_flares_screen_res_div_exponent", "1");
                    settings.Set("pom_quality", "medium");
                    settings.Set("subsurface_scatter_quality", "high");
                    settings.Set("alpha_transmission", "high");
                    settings.Set("shadow_grass_shadows", "medium");
                    settings.Set("shadow_alpha_tinted_shadows", "on");
                    settings.Set("shadow_particle_shadows", "off");
                    settings.Set("tree_tessellation_enabled", "off");
                }

                // Authentic balanced midnight darkness: keep title default gamma (15) & dark_edges
                // so 2 AM stays true night, disable corner vignette, and use gentle deep-crush recovery.
                settings.Set("gamma", "15");
                settings.Set("vignette", "off");
                settings.Set("dark_edges", "default");
                launcher.Set("night_lift", "default");

                if (rec.FrameGeneration != "off") launcher.Set("ls_enabled", "0");
                ApplyAntiNoiseDefaults(rec.FrameGeneration != "off");

                if (presetBox != null) presetBox.SelectedIndex = rec.Tier + 1;
                foreach (var r in refreshers) r();
                UpdateRecommendationSummary();
            }
            finally
            {
                updatingUi = false;
                applyingPreset = false;
            }
            SyncDependencies();
            if (autoSave) SaveAll();
            Status(string.Format(CultureInfo.InvariantCulture,
                "{0}: {1} ({2} {3}, FG {4}{5}, budget {6} MB, SVGF v3.4 + Anti-Noise ON){7}",
                autoSave ? "Auto-configured for this PC" : "Recommended applied",
                rec.TierName,
                rec.Upscaler == "default" ? "TAAU" : rec.Upscaler.ToUpperInvariant(),
                rec.UpscalerMode,
                rec.FrameGeneration,
                rec.FrameGenerator == "default" ? "" : " " + rec.FrameGenerator.ToUpperInvariant(),
                rec.CardBudgetMb,
                autoSave ? "." : " - press Save or Play."));
        }

        void ApplyPreset(int idx)
        {
            if (idx <= 0) return;
            ApplyPresetCore(idx, true);
        }

        void ApplyPresetCore(int idx, bool refreshUi)
        {
            if (idx <= 0 || idx > 4) return;
            bool prevApplying = applyingPreset;
            bool prevUpdating = updatingUi;
            applyingPreset = true;
            updatingUi = true;
            try
            {
                string bestUp = HardwareProbe.BestUpscaler(hwInfo);
                // Safe, crash-free, noise-free presets (never force unstable rt_local_shadows
                // or 40 tex-upgrades/frame, and always reset every key cleanly when stepping down).
                string[][] p = {
                    null,
                    // 1: Low (clean & smooth for 6-8 GB / entry GPUs)
                    new[] {
                        "upscaler=" + bestUp, "upscaler_mode=performance", "scaling_mode=default",
                        "texture_detail=" + (hwInfo.VramMb > 0 && hwInfo.VramMb < 7500 ? "1 level down" : "full"),
                        "reflex=off", "vrs_enabled=off", "taa=default", "ray_reconstruction=off",
                        "draw_scale=90%", "upscaler_sharpening=0.2", "upscaler_sharpener=rcas",
                        "ssro_sample_count=default", "reflection_quality=default", "mirror_quality=default",
                        "lighting_quality=default", "global_illumination_quality=default",
                        "directional_shadow_quality=default", "local_shadow_quality=default", "shadow_soft_shadows=default",
                        "rt_directional_shadows=default", "rt_local_shadows=default",
                        "subsurface_scatter_quality=default", "alpha_transmission=default",
                        "tree_quality=default", "imposter_quality=default", "texture_streaming_quality=default",
                        "max_tex_upgrades_per_frame=default", "world_height_shadow_quality=default",
                        "hair_simulation_quality=default", "fur_display_quality=default",
                        "ped_max_texture_quality=" + (hwInfo.VramMb > 0 && hwInfo.VramMb < 7500 ? "medium" : "high"),
                        "ped_prop_max_texture_quality=" + (hwInfo.VramMb > 0 && hwInfo.VramMb < 7500 ? "medium" : "high"),
                        "timecycle_quality=default", "decal_quality=default"
                    },
                    // 2: Medium (sharp 8 GB / Ultrawide sweet spot - high FPS & zero VRAM spillover)
                    new[] {
                        "upscaler=" + bestUp, "upscaler_mode=balanced", "scaling_mode=default",
                        "texture_detail=full", "reflex=off", "vrs_enabled=off", "taa=default", "ray_reconstruction=off",
                        "draw_scale=100%", "upscaler_sharpening=0.2", "upscaler_sharpener=rcas",
                        "ssro_sample_count=default", "reflection_quality=default", "mirror_quality=default",
                        "lighting_quality=" + (hwInfo.VramMb >= 10000 ? "high" : "default"), "global_illumination_quality=default",
                        "directional_shadow_quality=default", "local_shadow_quality=default", "shadow_soft_shadows=default",
                        "rt_directional_shadows=default", "rt_local_shadows=default",
                        "subsurface_scatter_quality=medium", "alpha_transmission=medium",
                        "tessellation=default", "volumetrics_quality=default", "deepsurface_quality=default",
                        "water_quality=default", "water_lighting_quality=default", "water_simulation_quality=default",
                        "water_surface_wave_sim_quality=default", "water_tessellation_quality=default",
                        "water_reflection_res_x=default", "water_reflection_res_y=default", "water_reflection_ssr=on",
                        "tree_quality=default", "imposter_quality=default", "texture_streaming_quality=default",
                        "max_tex_upgrades_per_frame=default", "world_height_shadow_quality=default",
                        "hair_simulation_quality=default", "fur_display_quality=default",
                        "ped_max_texture_quality=" + (hwInfo.VramMb >= 10000 ? "high" : "default"),
                        "ped_prop_max_texture_quality=" + (hwInfo.VramMb >= 10000 ? "high" : "default"),
                        "timecycle_quality=default", "decal_quality=default"
                    },
                    // 3: High (rich lighting, GI, shadows & foliage for 10-16 GB or 1080p midrange)
                    new[] {
                        "upscaler=" + bestUp, "upscaler_mode=balanced", "scaling_mode=default",
                        "texture_detail=full", "reflex=off", "vrs_enabled=off", "taa=default", "ray_reconstruction=off",
                        "draw_scale=100%", "upscaler_sharpening=0.2", "upscaler_sharpener=rcas",
                        "ssro_sample_count=default", "reflection_quality=default", "mirror_quality=default",
                        "lighting_quality=high", "global_illumination_quality=high",
                        "directional_shadow_quality=high", "local_shadow_quality=default", "shadow_soft_shadows=high",
                        "rt_directional_shadows=default", "rt_local_shadows=default",
                        "subsurface_scatter_quality=high", "alpha_transmission=high",
                        "tree_quality=high", "imposter_quality=high",
                        "texture_streaming_quality=" + (hwInfo.VramMb >= 10500 ? "high" : "default"),
                        "max_tex_upgrades_per_frame=" + (hwInfo.VramMb >= 10500 ? "20" : "default"),
                        "world_height_shadow_quality=2",
                        "hair_simulation_quality=default", "fur_display_quality=default",
                        "ped_max_texture_quality=high", "ped_prop_max_texture_quality=high",
                        "timecycle_quality=default", "decal_quality=high"
                    },
                    // 4: Ultra (stable, noise-free flagship quality for 16-32 GB GPUs)
                    new[] {
                        "upscaler=" + bestUp, "upscaler_mode=quality", "scaling_mode=default",
                        "texture_detail=full", "reflex=off", "vrs_enabled=off", "taa=default", "ray_reconstruction=off",
                        "draw_scale=125%", "upscaler_sharpening=0.2", "upscaler_sharpener=rcas",
                        "ssro_sample_count=default", "reflection_quality=default", "mirror_quality=default",
                        "lighting_quality=ultra", "global_illumination_quality=ultra",
                        "directional_shadow_quality=ultra", "local_shadow_quality=default", "shadow_soft_shadows=ultra",
                        "rt_directional_shadows=default", "rt_local_shadows=default",
                        "subsurface_scatter_quality=ultra", "alpha_transmission=ultra",
                        "tree_quality=ultra", "imposter_quality=ultra",
                        "texture_streaming_quality=" + (hwInfo.VramMb >= 14500 ? "high" : "default"),
                        "max_tex_upgrades_per_frame=20",
                        "world_height_shadow_quality=3",
                        "hair_simulation_quality=default", "fur_display_quality=default",
                        "ped_max_texture_quality=ultra", "ped_prop_max_texture_quality=ultra",
                        "timecycle_quality=high", "decal_quality=ultra"
                    },
                };
                foreach (var kv in p[idx]) { var a = kv.Split('='); settings.Set(a[0], a[1]); }
                if (refreshUi)
                {
                    ApplyAntiNoiseDefaults(settings.Get("frame_generation", "off") != "off" && settings.Get("frame_generation", "default") != "default");
                    if (bestUp == "dlss") launcher.Set("dlss_preset", hwInfo.IsRtx4050 ? "K" : "E");
                    foreach (var r in refreshers) r();
                }
            }
            finally
            {
                updatingUi = prevUpdating;
                applyingPreset = prevApplying;
            }
            if (refreshUi)
            {
                SyncDependencies();
                Status("Preset applied with anti-noise defaults - press Save or Play.");
            }
        }

        FrameworkElement DisplayPage()
        {
            StackPanel body;
            var page = Page("Display", "Output resolution, window mode, frame pacing, brightness, and vibrance.", out body);
            var c = Section(body, "Output");
            var res = new ComboBox();
            res.Items.Add(new ComboBoxItem { Content = "Monitor native (fills the screen, ultrawide)", Tag = "native" });
            foreach (var r in new[] { "1280x720|1280x720", "1664x936|1664x936", "1920x1080|1920x1080", "1920x1200|1920x1200 (16:10)", "2560x1080|2560x1080 (Ultrawide 21:9)", "2560x1440|2560x1440", "2560x1600|2560x1600 (16:10)", "3440x1440|3440x1440 (Ultrawide 21:9)", "3840x2160|3840x2160" })
            {
                var rp = r.Split('|');
                res.Items.Add(new ComboBoxItem { Content = rp[1], Tag = rp[0] });
            }
            Action loadRes = delegate
            {
                updatingUi = true;
                try
                {
                    string cur = launcher.Get("resolution", "native");
                    res.SelectedIndex = 0;
                    for (int i = 0; i < res.Items.Count; i++)
                        if (string.Equals((string)((ComboBoxItem)res.Items[i]).Tag, cur, StringComparison.OrdinalIgnoreCase)) res.SelectedIndex = i;
                }
                finally { updatingUi = false; }
            };
            loadRes();
            refreshers.Add(loadRes);
            res.SelectionChanged += delegate
            {
                if (updatingUi) return;
                var it = res.SelectedItem as ComboBoxItem;
                if (it != null) launcher.Set("resolution", (string)it.Tag);
                UpdatePlaySummaryCards();
            };
            Row(c, "Resolution", "Monitor native fills any screen (21:9, 32:9) with the HUD fitted to it; a fixed size shows black bars on non-16:9 monitors.", res);
            Choice(c, settings, "display_mode", "Window mode", "Borderless fullscreen is required when Lossless Scaling is enabled.", "default|Default", "borderless|Borderless fullscreen", "windowed|Windowed");
            Choice(c, settings, "hdr", "HDR", "Applies at next start.", "default|Default", "off|Off", "on|On");

            var p = Section(body, "Frame pacing & latency");
            Choice(p, settings, "frame_rate", "Frame rate cap", "The game is built around 30 (30 raw + 2x FG = smooth 60 FPS).", "default|Game default (30)", "20|20", "30|30", "40|40", "60|60");
            Choice(p, settings, "desired_fps", "Desired frame rate", "Companion frame rate target stored alongside the cap.", "default|Default", "30|30", "40|40", "60|60");
            Choice(p, settings, "sync_interval", "Present interval", "Display refreshes per frame when cap is 0.", "default|Default", "1|1", "2|2", "3|3", "4|4");
            Choice(p, settings, "reflex", "NVIDIA Reflex low latency", "Off is faster here: in the city its wait costs ~2 FPS.", "default|Default", "off|Off", "on|On", "boost|Boost");

            var b = Section(body, "Color, brightness & vibrance");
            Choice(b, settings, "gamma", "Brightness (gamma)", "Higher = brighter shadows, lower = darker. 15 (Default) preserves authentic midnight darkness.",
                "default|Default (15 - Balanced)", "5|5 (Very dark)", "8|8", "10|10", "12|12", "15|15 (Recommended)", "16|16", "17|17", "18|18", "19|19", "20|20 (Bright)", "22|22", "25|25", "28|28", "30|30 (Max)");
            Choice(b, launcher, "night_lift", "Night & shadow visibility (HDR)", "Subtle deep-crush recovery in linear HDR before tonemapping (0 FPS cost). Preserves true 2 AM night atmosphere while gently rescuing pitch-black voids under bright lights.",
                "default|Balanced (Recommended)", "0.75|Medium", "1.25|Bright", "0|Off");
            Choice(b, launcher, "rtx_dynamic_vibrance", "RTX Dynamic Vibrance (NVIDIA)", "Enables NVIDIA's AI RTX Dynamic Vibrance in the driver profile for dagger.exe. Automatically bypassed when Lossless Scaling is enabled.",
                "default|On (NVIDIA Default)", "1|On", "0|Off");
            SliderRow(b, launcher, "rtx_vibrance_intensity", "RTX Vibrance intensity (%)", "Intensity level for NVIDIA RTX Dynamic Vibrance (0-100%, default 50%).", 0, 100, 5, 50, "0");
            SliderRow(b, launcher, "rtx_vibrance_saturation", "RTX Saturation boost (%)", "Saturation boost for NVIDIA RTX Dynamic Vibrance (0-100%, default 50%).", 0, 100, 5, 50, "0");
            Choice(b, launcher, "vibrance", "In-Game Vibrance (0 FPS)", "Built-in shader vibrance inside the upscaler pass (zero FPS cost). Works cleanly on all GPUs and with Lossless Scaling.",
                "default|Balanced (Default)", "0|Off", "0.15|Subtle", "dynamic:0.45|Dynamic (RTX-Style)", "dynamic:0.70|Dynamic Vivid (RTX-Style)", "0.5|Classic Vivid");
            return page;
        }

        FrameworkElement ControlsPage()
        {
            StackPanel body;
            var page = Page("Controls", "Mouse, keyboard and controller. Saved to bindings.ini, which the game also reloads live.", out body);
            var m = Section(body, "Mouse");
            SliderRow(m, bindings, "Sensitivity", "Camera sensitivity", "On-foot mouse look.", 0.02, 0.5, 0.005, 0.135, "0.000");
            SliderRow(m, bindings, "AimSensitivity", "Aim sensitivity", "1:1 aiming through the game's look.", 0.0005, 0.005, 0.0001, 0.0015, "0.0000");
            Toggle(m, bindings, "InvertY", "Invert vertical look", null, "1", "0", false);
            Toggle(m, bindings, "NativeAim", "1:1 mouse aiming", null, "1", "0", true);
            Toggle(m, bindings, "MenuMouse", "Mouse in menus and map", null, "1", "0", true);
            var g = Section(body, "General");
            Choice(g, bindings, "Prompts", "Button prompts", null, "auto|Follow last device", "keys|Keyboard", "xbox|Xbox", "playstation|PlayStation");
            Toggle(g, bindings, "KeyboardDriving", "Keyboard driving", "W/S gas and brake.", "1", "0", true);
            Choice(g, bindings, "SprintMode", "Sprint mode", null, "tap|Tap", "holda|Hold", "click|Click", "hold|Hold stick");

            var k = Section(body, "Key bindings");
            k.Children.Add(new TextBlock { Text = "Comma-separated keys per action, e.g. \"Shift, Enter\". Names: A-Z, 0-9, F1-F12, Shift, Ctrl, Alt, Space, Tab, Esc, Enter, Backspace, CapsLock, Up/Down/Left/Right, Mouse1-Mouse5, none.", Foreground = B("Dim"), FontSize = 11.5, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 8, 0, 6) });
            var skip = new HashSet<string>(StringComparer.OrdinalIgnoreCase) { "Sensitivity", "AimSensitivity", "InvertY", "NativeAim", "MenuMouse", "Prompts", "KeyboardDriving", "SprintMode", "VehicleAutoCenter", "NativeActions", "WheelWeaponSwitch" };
            foreach (var kv in bindings.Pairs().ToList())
            {
                if (skip.Contains(kv.Key)) continue;
                string key = kv.Key;
                var tb = new TextBox { Text = kv.Value };
                tb.TextChanged += delegate { bindings.Set(key, tb.Text.Trim()); };
                Row(k, Friendly(key), null, tb);
            }
            return page;
        }

        static string Friendly(string key)
        {
            var map = new Dictionary<string, string> {
                { "A", "Jump / confirm (A)" }, { "B", "Back / cancel (B)" }, { "X", "X button" }, { "Y", "Enter vehicle (Y)" },
                { "LB", "Left bumper" }, { "RB", "Right bumper" }, { "LT", "Aim (LT)" }, { "RT", "Shoot (RT)" }, { "LS", "Crouch (LS)" }, { "RS", "Look back (RS)" },
                { "Focus", "Focus (LS + RS)" }, { "Menu", "Pause menu" }, { "View", "Map / view" }, { "RightStickMouse", "Mouse as right stick" },
                { "MoveUp", "Move forward" }, { "MoveDown", "Move back" }, { "MoveLeft", "Move left" }, { "MoveRight", "Move right" } };
            string v;
            if (map.TryGetValue(key, out v)) return v;
            var sb = new StringBuilder();
            foreach (char ch in key) { if (char.IsUpper(ch) && sb.Length > 0) sb.Append(' '); sb.Append(ch); }
            return sb.ToString();
        }

        FrameworkElement GameplayPage()
        {
            StackPanel body;
            var page = Page("Gameplay", "World population, camera and vehicle helpers.", out body);
            var w = Section(body, "World");
            string[] densOpts = { "default|Default (100%)", "0%|0%", "10%|10%", "25%|25%", "40%|40%", "50%|50%", "65%|65%", "75%|75%", "85%|85%", "100%|100%", "125%|125%", "150%|150%" };
            Choice(w, settings, "crowd_density", "Pedestrian density", "Lower values free CPU time in the city.", densOpts);
            Choice(w, settings, "traffic_density", "Traffic density", "Scales road and parked vehicle spawn density.", densOpts);
            var c = Section(body, "Camera & vehicles");
            Toggle(c, settings, "first_person", "First-person camera", null, "on", "off", false);
            Choice(c, bindings, "VehicleAutoCenter", "Vehicle camera auto-center", null, "auto|Auto", "on|On", "off|Off");
            Toggle(c, bindings, "WheelWeaponSwitch", "Mouse wheel switches weapons", null, "1", "0", true);
            Toggle(c, bindings, "NativeActions", "PC-only actions", "Extra keyboard actions mapped into the game.", "1", "0", true);
            return page;
        }

        FrameworkElement AudioPage()
        {
            StackPanel body;
            var page = Page("Audio", "Volume of the game in Windows' mixer and the audio engine's timing. Music, speech and effects levels are in the game's own Audio menu.", out body);
            var a = Section(body, "Output");
            var vol = SliderRow(a, launcher, "master_volume", "Master volume", "Applied while the game runs; changes apply at once.", 0, 100, 1, 100, "0");
            vol.ValueChanged += delegate { ApplyVolume(); };
            Choice(a, launcher, "audio_buffer_ms", "Audio buffer", "Larger values prevent crackle on busy CPUs.", "default|Default (60 ms)", "80|80 ms", "100|100 ms", "150|150 ms");
            Toggle(a, launcher, "audio_priority", "High-priority audio threads", null, "1", "0", true);
            return page;
        }

        FrameworkElement AdvancedPage()
        {
            StackPanel body;
            var page = Page("Advanced", "Memory budget, shader cache and folders.", out body);
            var m = Section(body, "Video memory");
            Choice(m, launcher, "vram_budget_mode", "VRAM budget mode", "Auto Smart Tuner dynamically expands VRAM up to ~96% of Windows DXGI budget for higher FPS and fewer stutters, and tightens automatically ahead of dense city spikes or background app VRAM drops.",
                "auto|Auto Smart Tuner (Recommended)", "manual|Manual Fixed Limit (MB)");
            SliderRow(m, launcher, "card_budget_mb", "Manual VRAM budget (MB)", "Used only in Manual mode. The runtime targets the lower of this value and the Windows DXGI budget, with a safety margin.", 3500, BudgetMax(), 100, BudgetDefault(), "0");
            Choice(m, launcher, "compact_vram", "VRAM allocation", "Compact uses smaller geometry blocks and releases idle allocations sooner under pressure. Automatic enables it for budgets below 10 GiB. Applies on restart.",
                "default|Automatic", "1|Compact", "0|Standard");
            Choice(m, launcher, "direct_heap", "Direct VRAM heap (ReBAR)", "Writes the graphics heap directly into CPU-mapped VRAM on Resizable BAR GPUs for higher FPS and fewer copy-queue stalls. Automatically falls back to the copy queue when unsupported.",
                "default|Automatic (On with ReBAR)", "0|Off (Copy queue)");
            Choice(m, launcher, "copy_slab_reuse", "4 MiB copy-slab reuse", "Reuses GPU-retired 4 MiB copy slabs with copy-queue zero-fill (~95% packing). Saves ~300-450 MB VRAM on 8 GB GPUs with zero quality loss.",
                "default|On (Recommended)", "0|Off (Legacy)");
            Choice(m, launcher, "rt_compact_prebuilt", "Wait-free RT BLAS compaction", "Automatically compacts prebuilt & static ray-tracing acceleration structures on NVIDIA RTX GPUs without CPU waits. Saves ~150-200 MB RT VRAM.",
                "default|Automatic (On on NVIDIA)", "0|Off");
            Choice(m, launcher, "dstorage_zlib_cap_mb", "Streaming ZLIB disk cache (Optional)", "Optionally caches decompressed plain-ZLIB chunks on SSD (keeps 4 GiB free-space floor). Off by default so fast SIMD inflate never adds SSD write load during loading or garage entry.",
                "default|Off (Recommended)", "4096|4 GiB", "8192|8 GiB", "16384|16 GiB");
            var s = Section(body, "Shader cache & offline preparation");
            Choice(s, launcher, "shader_prep_mode", "Preparation mode",
                "Balanced translates shaders and pre-compiles D3D12 pipelines using half your CPU threads so the PC stays responsive. Full uses maximum worker speed. Fast translates shaders only.",
                "default|Balanced (Recommended - Shaders + Pipelines)",
                "full|Full (All Shaders + Pipelines, Max Speed)",
                "fast|Fast (Translate Shaders Only)");
            shaderCacheStats = new TextBlock
            {
                Text = "Scanning local shader cache...",
                Foreground = B("Dim"),
                FontSize = 12,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 8, 0, 8)
            };
            s.Children.Add(shaderCacheStats);
            var progBox = new Border
            {
                Background = B("Bg"),
                BorderBrush = B("Line"),
                BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(10),
                Padding = new Thickness(14, 12, 14, 12),
                Margin = new Thickness(0, 2, 0, 10)
            };
            var progStack = new StackPanel();
            shaderPrepTitle = new TextBlock
            {
                Text = "Ready to pre-compile shaders & pipelines offline.",
                Foreground = B("Ink"),
                FontSize = 13,
                FontWeight = FontWeights.SemiBold,
                TextWrapping = TextWrapping.Wrap
            };
            shaderPrepBar = new ProgressBar
            {
                Minimum = 0,
                Maximum = 100,
                Value = 0,
                Height = 10,
                Margin = new Thickness(0, 8, 0, 6),
                Foreground = B("Accent"),
                Background = B("Field"),
                BorderThickness = new Thickness(0)
            };
            shaderPrepDetail = new TextBlock
            {
                Text = "Unchanged shaders already in cache are skipped automatically. Run once after an update for zero compile stutters.",
                Foreground = B("Dim"),
                FontSize = 11.5,
                TextWrapping = TextWrapping.Wrap
            };
            progStack.Children.Add(shaderPrepTitle);
            progStack.Children.Add(shaderPrepBar);
            progStack.Children.Add(shaderPrepDetail);
            progBox.Child = progStack;
            s.Children.Add(progBox);
            var row = new WrapPanel { Margin = new Thickness(0, 4, 0, 10) };
            shaderPrepStartBtn = Action("Prepare shaders now", PrepareShaders, true);
            shaderPrepCancelBtn = Action("Cancel", CancelPrepareShaders, false);
            shaderPrepCancelBtn.IsEnabled = false;
            row.Children.Add(shaderPrepStartBtn);
            row.Children.Add(shaderPrepCancelBtn);
            row.Children.Add(Action("Setup NVIDIA profile (Admin)", delegate { EnsureNvidiaProfile(true); }, false));
            row.Children.Add(Action("Open cache folder", delegate { OpenFolder(Paths.Cache); }, false));
            s.Children.Add(row);
            RefreshShaderCacheStats();
            var lg = Section(body, "Log");
            Choice(lg, launcher, "debug_mode", "Debug mode", "Standard logs performance. Full keeps a report per run with errors, memory and GPU diagnostics. Press F7 for three nearby frames. Validation also requests the D3D12 debug layer and can slow the game considerably.",
                "default|Off (default)", "1|Standard", "full|Full report", "validation|Full + D3D12 validation");
            Toggle(lg, launcher, "gpu_timings", "Detailed GPU timings",
                "With debug mode active, record per-pipeline timings. This can lower FPS. Leave off for normal frame times, memory reports and F7 captures.",
                "1", "0", false);
            var reports = new WrapPanel { Margin = new Thickness(0, 10, 0, 8) };
            reports.Children.Add(Action("Open latest report", delegate { OpenFolder(LatestReport() ?? SessionReport.Root); }, false));
            reports.Children.Add(Action("Export report ZIP", ExportReport, false));
            lg.Children.Add(reports);
            lg.Children.Add(new TextBlock { Text = "Full reports stay in logs\\diagnostics. ZIP files can contain file paths and game images. Review before sharing. Nothing is uploaded.", Foreground = B("Dim"), FontSize = 12, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 10) });
            Choice(lg, launcher, "game_log", "Game log", "Writes logs\\last-game.txt outside Full report mode. Standard enables this automatically.", "default|Off (default)", "1|On");
            var f = Section(body, "Folders");
            var fr = new WrapPanel { Margin = new Thickness(0, 10, 0, 10) };
            fr.Children.Add(Action("Saves", delegate { OpenFolder(Path.Combine(Paths.Data, "7952987A", "saves")); }, false));
            fr.Children.Add(Action("Logs", delegate { OpenFolder(Paths.Logs); }, false));
            fr.Children.Add(Action("Settings file", delegate { OpenFolder(Path.GetDirectoryName(Paths.Settings)); }, false));
            f.Children.Add(fr);
            var t = Section(body, "Game files");
            var tb = new TextBox { Text = launcher.Get("title_exe", @"C:\Program Files (x86)\DaggerGame\game_scarlett_master.exe") };
            tb.TextChanged += delegate { launcher.Set("title_exe", tb.Text.Trim()); };
            Row(t, "Title executable", "game_scarlett_master.exe of your own copy.", tb);
            return page;
        }

        // ------------------------------------------------ actions
        void SaveAll()
        {
            try
            {
                settings.Save();
                bindings.Save();
                launcher.Save();
                if (launcher.Get("ls_enabled", "0") == "1" && !LosslessScaling.IsRunning() && LosslessScaling.FindExe(launcher) != null)
                {
                    string lsErr;
                    LosslessScaling.SyncProfile(launcher, settings, out lsErr);
                }
            }
            catch (Exception e) { Status("Could not save: " + e.Message); }
        }

        void OpenFolder(string p)
        {
            try { Directory.CreateDirectory(p); Process.Start("explorer.exe", "\"" + p + "\""); } catch { }
        }

        ProcessStartInfo BaseInfo(string args)
        {
            var psi = new ProcessStartInfo(Paths.Exe, args) { UseShellExecute = false, WorkingDirectory = Path.GetDirectoryName(Paths.Exe) };
            psi.EnvironmentVariables["DAGGER_DATA_DIR"] = Paths.Data;
            psi.EnvironmentVariables["DAGGER_CACHE_DIR"] = Paths.Cache;
            string rootMods = Paths.P("mods");
            if (Directory.Exists(rootMods) && string.IsNullOrEmpty(Environment.GetEnvironmentVariable("DAGGER_MODS_DIR")))
                psi.EnvironmentVariables["DAGGER_MODS_DIR"] = rootMods;
            string compact = launcher.Get("compact_vram", "default");
            if (compact == "0" || compact == "1") psi.EnvironmentVariables["DAGGER_COMPACT_VRAM"] = compact;
            if (launcher.Get("direct_heap", "default") == "0") psi.EnvironmentVariables["DAGGER_HEAP_DIRECT"] = "0";
            if (launcher.Get("copy_slab_reuse", "default") == "0") psi.EnvironmentVariables["DAGGER_COPY_SLAB_REUSE"] = "0";
            if (launcher.Get("rt_compact_prebuilt", "default") == "0") psi.EnvironmentVariables["DAGGER_RT_COMPACT_PREBUILT"] = "0";
            string zlibCap = launcher.Get("dstorage_zlib_cap_mb", "default");
            if (zlibCap != "default") psi.EnvironmentVariables["DAGGER_DSTORAGE_ZLIB_CAP_MB"] = zlibCap;
            string stable = Paths.Replace + "-stable";
            psi.EnvironmentVariables["DAGGER_SHADER_REPLACE"] = (launcher.Get("shader_set", "default") != "fast" && Directory.Exists(stable)) ? stable : Paths.Replace;
            // Smart alias-pool sharing is governed by cardmem::share_pool() (< 10 GiB GPUs on,
            // with Focus RGBA8 & partial cross-format pairs isolated inside poolheap.rs).
            // On <= 18 GB RAM PCs, keep a 64 MB committed arena pool in pager.rs
            // (saves 192 MB vs 256 MB default while cutting ~90% of VirtualFree/VirtualAlloc PFN churn).
            if (hwInfo != null && hwInfo.RamGb > 0 && hwInfo.RamGb <= 18
                && string.IsNullOrEmpty(Environment.GetEnvironmentVariable("DAGGER_ARENA_KEEP")))
                psi.EnvironmentVariables["DAGGER_ARENA_KEEP"] = "64";
            // No "Compiling pipelines" banner in the picture: the launcher shows that work instead.
            psi.EnvironmentVariables["DAGGER_HIDE_PIPELINE_BANNER"] = "1";
            return psi;
        }

        void RefreshShaderCacheStats()
        {
            if (shaderCacheStats == null) return;
            System.Threading.Tasks.Task.Factory.StartNew(delegate
            {
                int shaderFiles = 0, pipeFiles = 0;
                long shaderBytes = 0, pipeBytes = 0;
                try
                {
                    string sDir = Path.Combine(Paths.Cache, "shaders");
                    if (Directory.Exists(sDir))
                    {
                        foreach (string f in Directory.EnumerateFiles(sDir, "*", SearchOption.AllDirectories))
                        {
                            shaderFiles++;
                            try { shaderBytes += new FileInfo(f).Length; } catch { }
                        }
                    }
                    string pDir = Path.Combine(Paths.Cache, "pipelines");
                    if (Directory.Exists(pDir))
                    {
                        foreach (string f in Directory.EnumerateFiles(pDir, "*", SearchOption.AllDirectories))
                        {
                            pipeFiles++;
                            try { pipeBytes += new FileInfo(f).Length; } catch { }
                        }
                    }
                }
                catch { }
                string summary = string.Format(
                    CultureInfo.InvariantCulture,
                    "Current cache: {0:N0} shaders ({1:0.00} GB)  |  {2:N0} pipelines ({3:0.00} GB)",
                    shaderFiles, shaderBytes / (1024.0 * 1024.0 * 1024.0),
                    pipeFiles, pipeBytes / (1024.0 * 1024.0 * 1024.0));
                Dispatcher.BeginInvoke(new Action(delegate
                {
                    if (shaderCacheStats != null) shaderCacheStats.Text = summary;
                }));
            });
        }

        void CancelPrepareShaders()
        {
            if (shaderPrepProc == null) return;
            shaderPrepCancelling = true;
            try
            {
                if (!shaderPrepProc.HasExited) shaderPrepProc.Kill();
            }
            catch { }
            if (shaderPrepTitle != null) shaderPrepTitle.Text = "Cancelling shader preparation...";
            Status("Cancelling shader preparation...");
        }

        void PrepareShaders()
        {
            if (shaderPrepProc != null && !shaderPrepProc.HasExited)
            {
                Status("Shader preparation is already running.");
                return;
            }
            if (game != null && !game.HasExited)
            {
                Status("Close the game before running offline shader preparation.");
                return;
            }
            if (!File.Exists(Paths.Exe))
            {
                Status("dagger.exe not found.");
                return;
            }
            SaveAll();
            string titleExe = launcher.Get("title_exe", @"C:\Program Files (x86)\DaggerGame\game_scarlett_master.exe");
            string titleDir = Path.GetDirectoryName(titleExe);
            if (string.IsNullOrEmpty(titleDir) || !Directory.Exists(titleDir))
            {
                Status("Game directory not found: " + (titleDir ?? "(empty)"));
                return;
            }

            string mode = launcher.Get("shader_prep_mode", "default");
            string args;
            string modeLabel;
            if (mode == "fast")
            {
                args = "prepare-shaders \"" + titleDir + "\"";
                modeLabel = "Fast (Shaders Only)";
            }
            else if (mode == "full")
            {
                args = "prepare-shaders \"" + titleDir + "\" --pipelines";
                modeLabel = "Full (Shaders + Pipelines)";
            }
            else
            {
                int safeJobs = Math.Max(2, Math.Min(8, hwInfo.Threads / 2));
                args = "prepare-shaders \"" + titleDir + "\" --pipelines --jobs " + safeJobs.ToString(CultureInfo.InvariantCulture);
                modeLabel = "Balanced (" + safeJobs + " workers, Shaders + Pipelines)";
            }

            try
            {
                var psi = BaseInfo(args);
                psi.UseShellExecute = false;
                psi.CreateNoWindow = true;
                psi.RedirectStandardOutput = true;
                psi.RedirectStandardError = true;

                shaderPrepCancelling = false;
                shaderPrepWatch = Stopwatch.StartNew();
                if (shaderPrepStartBtn != null) shaderPrepStartBtn.IsEnabled = false;
                if (shaderPrepCancelBtn != null) shaderPrepCancelBtn.IsEnabled = true;
                if (shaderPrepBar != null) { shaderPrepBar.IsIndeterminate = true; shaderPrepBar.Value = 0; }
                if (shaderPrepTitle != null) shaderPrepTitle.Text = "Scanning game shader containers (" + modeLabel + ")...";
                if (shaderPrepDetail != null) shaderPrepDetail.Text = "Preparing offline cache in " + Paths.Cache + " ...";
                Status("Offline shader preparation started (" + modeLabel + ")...");

                string finalSummary = null;
                string lastError = null;
                var proc = new Process { StartInfo = psi, EnableRaisingEvents = true };
                proc.OutputDataReceived += delegate(object sender, DataReceivedEventArgs ev)
                {
                    if (string.IsNullOrEmpty(ev.Data)) return;
                    string line = ev.Data.Trim();
                    if (line.StartsWith("PROGRESS ", StringComparison.Ordinal))
                    {
                        string[] parts = line.Substring(9).Split('/');
                        int doneVal, totalVal;
                        if (parts.Length == 2
                            && int.TryParse(parts[0], NumberStyles.Integer, CultureInfo.InvariantCulture, out doneVal)
                            && int.TryParse(parts[1], NumberStyles.Integer, CultureInfo.InvariantCulture, out totalVal)
                            && totalVal > 0)
                        {
                            double pct = Math.Min(100.0, (doneVal * 100.0) / totalVal);
                            TimeSpan el = shaderPrepWatch != null ? shaderPrepWatch.Elapsed : TimeSpan.Zero;
                            string elapsedStr = string.Format(CultureInfo.InvariantCulture, "{0:00}:{1:00}", (int)el.TotalMinutes, el.Seconds);
                            Dispatcher.BeginInvoke(new Action(delegate
                            {
                                if (shaderPrepBar != null)
                                {
                                    shaderPrepBar.IsIndeterminate = false;
                                    shaderPrepBar.Value = pct;
                                }
                                if (shaderPrepTitle != null)
                                {
                                    shaderPrepTitle.Text = string.Format(
                                        CultureInfo.InvariantCulture,
                                        "Preparing shaders — {0:0.0}% ({1:N0} / {2:N0})  •  {3}",
                                        pct, doneVal, totalVal, elapsedStr);
                                }
                                if (shaderPrepDetail != null)
                                    shaderPrepDetail.Text = "Mode: " + modeLabel + " — already-cached entries are verified and skipped automatically.";
                            }));
                        }
                    }
                    else if (line.StartsWith("prepared ", StringComparison.OrdinalIgnoreCase))
                    {
                        finalSummary = line;
                    }
                };
                proc.ErrorDataReceived += delegate(object sender, DataReceivedEventArgs ev)
                {
                    if (string.IsNullOrEmpty(ev.Data)) return;
                    string line = ev.Data.Trim();
                    if (line.IndexOf("error", StringComparison.OrdinalIgnoreCase) >= 0)
                        lastError = line;
                };
                proc.Exited += delegate
                {
                    int code = -1;
                    try { code = proc.ExitCode; } catch { }
                    TimeSpan el = shaderPrepWatch != null ? shaderPrepWatch.Elapsed : TimeSpan.Zero;
                    string elapsedStr = string.Format(CultureInfo.InvariantCulture, "{0:00}:{1:00}", (int)el.TotalMinutes, el.Seconds);
                    bool cancelled = shaderPrepCancelling;
                    try { proc.Dispose(); } catch { }
                    Dispatcher.BeginInvoke(new Action(delegate
                    {
                        shaderPrepProc = null;
                        if (shaderPrepStartBtn != null) shaderPrepStartBtn.IsEnabled = true;
                        if (shaderPrepCancelBtn != null) shaderPrepCancelBtn.IsEnabled = false;
                        if (shaderPrepBar != null) shaderPrepBar.IsIndeterminate = false;
                        if (cancelled)
                        {
                            if (shaderPrepTitle != null) shaderPrepTitle.Text = "Shader preparation cancelled (" + elapsedStr + ").";
                            if (shaderPrepDetail != null) shaderPrepDetail.Text = "Already-compiled shaders remain saved in cache and will be skipped next time.";
                            Status("Shader preparation cancelled.");
                        }
                        else if (code == 0)
                        {
                            if (shaderPrepBar != null) shaderPrepBar.Value = 100;
                            if (shaderPrepTitle != null) shaderPrepTitle.Text = "Shader preparation complete in " + elapsedStr + "!";
                            if (shaderPrepDetail != null) shaderPrepDetail.Text = !string.IsNullOrEmpty(finalSummary) ? finalSummary : "All shaders and pipelines are cached offline.";
                            Status("Offline shader preparation complete (" + elapsedStr + ").");
                        }
                        else
                        {
                            if (shaderPrepTitle != null) shaderPrepTitle.Text = "Shader preparation exited with code " + code + ".";
                            if (shaderPrepDetail != null) shaderPrepDetail.Text = !string.IsNullOrEmpty(lastError) ? lastError : "Check game folder path and available disk/RAM space.";
                            Status("Shader preparation failed (exit code " + code + ").");
                        }
                        RefreshShaderCacheStats();
                    }));
                };

                shaderPrepProc = proc;
                proc.Start();
                proc.BeginOutputReadLine();
                proc.BeginErrorReadLine();
            }
            catch (Exception e)
            {
                if (shaderPrepStartBtn != null) shaderPrepStartBtn.IsEnabled = true;
                if (shaderPrepCancelBtn != null) shaderPrepCancelBtn.IsEnabled = false;
                if (shaderPrepBar != null) shaderPrepBar.IsIndeterminate = false;
                Status("Could not start shader preparation: " + e.Message);
            }
        }

        static string FindFsrDir()
        {
            string exeDir = Path.GetDirectoryName(Paths.Exe);
            string fsrSub = Path.Combine(exeDir, "fsr");
            if (File.Exists(Path.Combine(fsrSub, "amd_fidelityfx_loader_dx12.dll"))) return fsrSub;
            string rootFsr = Path.Combine(Paths.Root, "fsr");
            if (File.Exists(Path.Combine(rootFsr, "amd_fidelityfx_loader_dx12.dll"))) return rootFsr;
            return exeDir;
        }

        static string FindDlssDir()
        {
            string exeDir = Path.GetDirectoryName(Paths.Exe);
            string[] candidates = new[]
            {
                Path.Combine(exeDir, "dlss"),
                Path.Combine(Paths.Root, "dlss"),
                exeDir,
                Paths.Root
            };
            for (int i = 0; i < candidates.Length; i++)
                if (File.Exists(Path.Combine(candidates[i], "nvngx_dlss.dll"))) return candidates[i];
            return null;
        }

        static string FindXeSSDir()
        {
            string exeDir = Path.GetDirectoryName(Paths.Exe);
            string[] candidates = new[]
            {
                Path.Combine(exeDir, "xess"),
                Path.Combine(Paths.Root, "xess"),
                exeDir,
                Paths.Root
            };
            for (int i = 0; i < candidates.Length; i++)
                if (File.Exists(Path.Combine(candidates[i], "libxess.dll"))) return candidates[i];
            return null;
        }

        static string FindStreamlineDir()
        {
            string exeDir = Path.GetDirectoryName(Paths.Exe);
            string slSub = Path.Combine(exeDir, "streamline");
            if (File.Exists(Path.Combine(slSub, "sl.interposer.dll"))) return slSub;
            string rootSl = Path.Combine(Paths.Root, "streamline");
            if (File.Exists(Path.Combine(rootSl, "sl.interposer.dll"))) return rootSl;
            return null;
        }

        bool IsMfgUnlockerEnabled()
        {
            if (hwInfo == null || !hwInfo.IsNvidiaRtx) return false;
            if (FindMfgUnlockerDll() == null) return false;
            string v = launcher.Get("mfg_unlocker", "default");
            if (v == "default") return true;
            return v == "1";
        }

        static string FindMfgUnlockerDll()
        {
            string exeDir = Path.GetDirectoryName(Paths.Exe);
            string[] candidates = new[]
            {
                Path.Combine(exeDir, "mfg", "MFGUnlocker.dll"),
                Path.Combine(Paths.Root, "mfg", "MFGUnlocker.dll"),
                Path.Combine(exeDir, "MFGUnlocker.dll"),
                Path.Combine(Paths.Root, "MFGUnlocker.dll")
            };
            for (int i = 0; i < candidates.Length; i++)
                if (File.Exists(candidates[i])) return candidates[i];
            return null;
        }

        string LatestReport()
        {
            if (report != null && Directory.Exists(report.Folder)) return report.Folder;
            try
            {
                return Directory.GetDirectories(SessionReport.Root)
                    .Where(p => File.Exists(Path.Combine(p, "summary.txt")))
                    .OrderByDescending(p => p, StringComparer.Ordinal).FirstOrDefault();
            }
            catch { return null; }
        }

        void ExportReport()
        {
            if (exporting) { Status("A report is already being compressed."); return; }
            if (report != null && !report.Finished) { Status("Wait for the game to exit so the ZIP includes the final log lines."); return; }
            string from = LatestReport();
            if (from == null) { Status("No reports yet. Select Full report and launch the game."); return; }
            string zip = from + "-" + Guid.NewGuid().ToString("N").Substring(0, 6) + ".zip";
            exporting = true;
            Status("Saving a local report ZIP...");
            System.Threading.Tasks.Task.Factory.StartNew(delegate
            {
                string error = null;
                try { SessionReport.Export(from, zip); }
                catch (Exception ex) { error = ex.Message; }
                Dispatcher.BeginInvoke(new Action(delegate {
                    exporting = false;
                    if (error != null) { Status("Report export failed. " + error); return; }
                    Status("Saved " + Path.GetFileName(zip));
                    OpenFolder(SessionReport.Root);
                }));
            });
        }

        void CloseGameLog()
        {
            lock (logLock)
            {
                if (gameLog != null)
                {
                    try { gameLog.Dispose(); } catch { }
                    gameLog = null;
                }
            }
        }

        protected override void OnClosed(EventArgs e)
        {
            if (shaderPrepProc != null)
            {
                try { if (!shaderPrepProc.HasExited) shaderPrepProc.Kill(); } catch { }
                try { shaderPrepProc.Dispose(); } catch { }
                shaderPrepProc = null;
            }
            CloseGameLog();
            base.OnClosed(e);
        }

        void EnsureNvidiaProfile(bool manual)
        {
            if (!File.Exists(Paths.Exe)) return;
            if (!manual && nvProfileChecked) return;
            nvProfileChecked = true;
            try
            {
                var check = new ProcessStartInfo(Paths.Exe, "nvprofile")
                {
                    UseShellExecute = false,
                    CreateNoWindow = true,
                    WorkingDirectory = Path.GetDirectoryName(Paths.Exe)
                };
                int code = -1;
                using (var p = Process.Start(check))
                {
                    if (p != null && p.WaitForExit(6000)) code = p.ExitCode;
                }
                if (code == 0)
                {
                    if (manual) Status("NVIDIA shader heap driver profile is already set.");
                    return;
                }
                if (code == 3)
                {
                    if (manual) Status("No NVIDIA driver profile needed on this GPU.");
                    return;
                }
                if (code == 2)
                {
                    Status("Requesting one-time Administrator permission to expand NVIDIA shader heap...");
                    var elev = new ProcessStartInfo(Paths.Exe, "nvprofile")
                    {
                        UseShellExecute = true,
                        Verb = "runas",
                        WindowStyle = ProcessWindowStyle.Hidden,
                        WorkingDirectory = Path.GetDirectoryName(Paths.Exe)
                    };
                    using (var p = Process.Start(elev))
                    {
                        if (p != null && p.WaitForExit(15000) && p.ExitCode == 0)
                            Status("NVIDIA shader heap driver profile configured successfully.");
                        else if (manual)
                            Status("NVIDIA driver profile setup did not complete.");
                    }
                }
                else if (manual)
                {
                    Status("NVIDIA driver profile check returned code " + code + ".");
                }
            }
            catch (System.ComponentModel.Win32Exception)
            {
                Status("NVIDIA driver profile setup skipped (Administrator prompt cancelled).");
            }
            catch (Exception ex)
            {
                if (manual) Status("NVIDIA driver profile error: " + ex.Message);
            }
        }

        void Launch()
        {
            if (game != null && !game.HasExited) { Status("The game is already running."); return; }
            if (report != null && !report.Finished) { Status("Finishing the previous diagnostic report."); return; }
            if (volumeTimer != null) volumeTimer.Stop();
            if (!File.Exists(Paths.Exe)) { Status("dagger.exe not found."); return; }
            lsStartedByUs = false;
            bool lsOn = launcher.Get("ls_enabled", "0") == "1";
            if (lsOn)
            {
                // Always prevent double frame generation & ensure clean borderless capture.
                settings.Set("frame_generation", "off");
                settings.Set("display_mode", "borderless");
                settings.Set("motion_blur", "off");
                RefreshControls();
            }
            SaveAll();
            if (lsOn)
            {
                string lsErr;
                bool started;
                if (!LosslessScaling.EnsureLaunchedForGame(launcher, settings, out started, out lsErr))
                {
                    Status(lsErr);
                    return;
                }
                lsStartedByUs = started;
            }
            EnsureNvidiaProfile(false);
            CloseGameLog();
            string title = launcher.Get("title_exe", @"C:\Program Files (x86)\DaggerGame\game_scarlett_master.exe");
            bool vramAuto = !string.Equals(launcher.Get("vram_budget_mode", "auto"), "manual", StringComparison.OrdinalIgnoreCase);
            string budget = launcher.Get("card_budget_mb", BudgetDefault().ToString(CultureInfo.InvariantCulture));
            string fgModePre = settings.Get("frame_generation", "off").ToLowerInvariant();
            string fgGenPre = settings.Get("frame_generator", "default").ToLowerInvariant();
            bool fgActivePre = !lsOn && (fgModePre == "2x" || fgModePre == "3x" || fgModePre == "4x");
            bool mfgWantedPre = fgActivePre && (fgGenPre == "default" || fgGenPre == "dlss") && IsMfgUnlockerEnabled() && FindMfgUnlockerDll() != null;
            string upModePre = settings.Get("upscaler_mode", "default").ToLowerInvariant();
            bool highResPre = upModePre == "quality" || upModePre == "ultra quality" || upModePre == "native";
            bool ultraResPre = upModePre == "ultra quality" || upModePre == "native";
            long autoReserveMb = 0;
            if (vramAuto)
            {
                // In Auto Smart Tuner mode, let cardmem's live closed-loop controller manage VRAM
                // dynamically against live Windows DXGI instead of clamping to a harsh fixed MB cap.
                if (hwInfo != null && hwInfo.VramMb > 0 && hwInfo.VramMb <= 9500)
                {
                    if (mfgWantedPre) autoReserveMb = ultraResPre ? 448 : 320;
                    else if (lsOn) autoReserveMb = highResPre ? 320 : 256;
                    else if (ultraResPre) autoReserveMb = 192;
                }
            }
            else if ((lsOn || mfgWantedPre || ultraResPre) && hwInfo != null && hwInfo.VramMb > 0 && hwInfo.VramMb <= 9500)
            {
                long bVal;
                if (long.TryParse(budget, NumberStyles.Integer, CultureInfo.InvariantCulture, out bVal))
                {
                    long reserve = mfgWantedPre
                        ? (ultraResPre ? 2000 : (highResPre ? 1600 : 1400))
                        : (lsOn ? (highResPre ? 900 : 650) : 1050);
                    long maxCap = mfgWantedPre
                        ? (ultraResPre ? 5000 : (highResPre ? 5400 : 5500))
                        : (lsOn ? (highResPre ? 5900 : 6150) : 5850);
                    long fgCap = Math.Max(4800, Math.Min(bVal - reserve, maxCap));
                    if (fgCap < bVal) budget = fgCap.ToString(CultureInfo.InvariantCulture);
                }
            }
            string consoleProfile = launcher.Get("console_profile", "series-x");
            if (consoleProfile != "series-x" && consoleProfile != "series-s") consoleProfile = "series-x";
            string budgetArg = vramAuto ? "" : (" --card-budget " + budget);
            var psi = BaseInfo("run \"" + title + "\" --execute --console " + consoleProfile + budgetArg);
            psi.EnvironmentVariables["DAGGER_VRAM_AUTO"] = vramAuto ? "1" : "0";
            if (vramAuto && autoReserveMb > 0)
                psi.EnvironmentVariables["DAGGER_VRAM_RESERVE_MB"] = autoReserveMb.ToString(CultureInfo.InvariantCulture);
            else
                psi.EnvironmentVariables.Remove("DAGGER_VRAM_RESERVE_MB");
            string resolution = launcher.Get("resolution", "native");
            if (resolution == "native") { psi.EnvironmentVariables["DAGGER_ULTRAWIDE"] = "1"; psi.EnvironmentVariables.Remove("DAGGER_RESOLUTION"); }
            else { psi.EnvironmentVariables.Remove("DAGGER_ULTRAWIDE"); psi.EnvironmentVariables["DAGGER_RESOLUTION"] = resolution; }
            psi.EnvironmentVariables["DAGGER_FSR_PATH"] = FindFsrDir();
            string dlssDir = FindDlssDir();
            if (!string.IsNullOrEmpty(dlssDir))
                psi.EnvironmentVariables["DAGGER_DLSS_PATH"] = dlssDir;
            string xessDir = FindXeSSDir();
            if (!string.IsNullOrEmpty(xessDir))
                psi.EnvironmentVariables["DAGGER_XESS_PATH"] = xessDir;
            string slDir = FindStreamlineDir();
            if (!string.IsNullOrEmpty(slDir))
                psi.EnvironmentVariables["DAGGER_STREAMLINE_DIR"] = slDir;
            string fgModeLaunch = settings.Get("frame_generation", "off").ToLowerInvariant();
            string fgGenLaunch = settings.Get("frame_generator", "default").ToLowerInvariant();
            bool fgActiveLaunch = !lsOn && (fgModeLaunch == "2x" || fgModeLaunch == "3x" || fgModeLaunch == "4x");
            bool mfgWanted = fgActiveLaunch && (fgGenLaunch == "default" || fgGenLaunch == "dlss") && IsMfgUnlockerEnabled();
            string mfgDll = mfgWanted ? FindMfgUnlockerDll() : null;
            if (!string.IsNullOrEmpty(mfgDll))
            {
                psi.EnvironmentVariables["DAGGER_MFG_UNLOCKER"] = mfgDll;
                // Prevent NGX conflict: MFGUnlocker and INT8 FG cannot share a process.
                psi.EnvironmentVariables["DAGGER_DLSS_INT8_FG"] = "0";
            }
            else
            {
                psi.EnvironmentVariables.Remove("DAGGER_MFG_UNLOCKER");
            }
            string dlssPreset = launcher.Get("dlss_preset", "default");
            if (dlssPreset == "E" || dlssPreset == "K")
            {
                psi.EnvironmentVariables["DAGGER_DLSS_PRESET"] = dlssPreset;
            }
            else
            {
                // Leave unset so dagger-gpu selects Transformer Preset K by default for sharp
                // reflections & crisp fine detail (user can still pick CNN Preset E explicitly).
                psi.EnvironmentVariables.Remove("DAGGER_DLSS_PRESET");
            }
            string rtxVib = launcher.Get("rtx_dynamic_vibrance", "default");
            // When Lossless Scaling external overlay is active, bypass driver-level per-frame
            // RTX Dynamic Vibrance (its adaptive tone-shift fights external HDR/LSFG overlays
            // and causes color pulsing on camera rotation; in-game shader vibrance stays active).
            psi.EnvironmentVariables["DAGGER_RTX_VIBRANCE"] = (rtxVib == "0" || lsOn) ? "0" : "1";
            psi.EnvironmentVariables["DAGGER_RTX_VIBRANCE_INTENSITY"] = launcher.Get("rtx_vibrance_intensity", "50");
            psi.EnvironmentVariables["DAGGER_RTX_VIBRANCE_SATURATION"] = launcher.Get("rtx_vibrance_saturation", "50");
            string nightLift = launcher.Get("night_lift", "default");
            psi.EnvironmentVariables["DAGGER_NIGHT_LIFT"] = nightLift == "default" ? "0.35" : nightLift;
            string vib = launcher.Get("vibrance", "default");
            if (vib.StartsWith("dynamic:", StringComparison.OrdinalIgnoreCase))
            {
                psi.EnvironmentVariables["DAGGER_VIBRANCE"] = vib.Substring("dynamic:".Length);
                psi.EnvironmentVariables["DAGGER_DYNAMIC_VIBRANCE"] = "1";
            }
            else
            {
                psi.EnvironmentVariables["DAGGER_VIBRANCE"] = vib == "default" ? "0.3" : vib;
                psi.EnvironmentVariables["DAGGER_DYNAMIC_VIBRANCE"] = "0";
            }
            string svgfEngine = launcher.Get("svgf_engine", "default");
            if (svgfEngine == "strong")
            {
                psi.EnvironmentVariables["DAGGER_SVGF"] = "strong";
            }
            else if (svgfEngine == "rr")
            {
                psi.EnvironmentVariables["DAGGER_SVGF"] = "0";
                psi.EnvironmentVariables["DAGGER_RR"] = "1";
            }
            else if (svgfEngine == "0")
            {
                psi.EnvironmentVariables["DAGGER_SVGF"] = "0";
            }
            else
            {
                psi.EnvironmentVariables["DAGGER_SVGF"] = "1";
            }
            if (launcher.Get("wheel_stabilize", "default") == "0")
                psi.EnvironmentVariables["DAGGER_WHEEL_STABILIZE"] = "0";
            string shadowMode = launcher.Get("shadow_denoise", "default");
            if (shadowMode == "spatial" || shadowMode == "classic" || shadowMode == "0")
                psi.EnvironmentVariables["DAGGER_SHADOW_DENOISE"] = shadowMode;
            if (launcher.Get("shadow_glints", "default") == "0")
                psi.EnvironmentVariables["DAGGER_SHADOW_GLINTS"] = "0";
            string contactLight = launcher.Get("contact_light", "default");
            if (contactLight == "0" || contactLight == "spatial")
                psi.EnvironmentVariables["DAGGER_CONTACT_LIGHT"] = contactLight;
            string fgGuard = launcher.Get("fg_guard", "default");
            if (fgGuard == "0" || fgGuard == "1") psi.EnvironmentVariables["DAGGER_FG_GUARD"] = fgGuard;
            string buf = launcher.Get("audio_buffer_ms", "default");
            if (buf != "default") psi.EnvironmentVariables["DAGGER_AUDIO_BUFFER_MS"] = buf;
            if (launcher.Get("audio_priority", "1") == "0") psi.EnvironmentVariables["DAGGER_AUDIO_PRIORITY"] = "0";
            string debugMode = launcher.Get("debug_mode", "default");
            bool full = debugMode == "full" || debugMode == "validation";
            bool debug = full || debugMode == "1";
            bool logOn = debug || launcher.Get("game_log", "default") == "1";
            try
            {
                if (logOn) Directory.CreateDirectory(Paths.Logs);
                if (debug)
                {
                    if (!full)
                    {
                        string caps = Paths.P("captures", DateTime.Now.ToString("yyyy-MM-dd_HH-mm-ss", CultureInfo.InvariantCulture));
                        Directory.CreateDirectory(caps);
                        psi.EnvironmentVariables["DAGGER_CAPTURE"] = caps;
                    }
                    psi.EnvironmentVariables["DAGGER_DEBUG_MARK"] = "1";
                    // Frame times, hitches and captures work without per-list query readbacks.
                    string timing = launcher.Get("gpu_timings", "default");
                    if (timing == "1" || timing == "0") psi.EnvironmentVariables["DAGGER_CARD_TIMES"] = timing;
                    psi.EnvironmentVariables["DAGGER_HITCH_MS"] = "100";
                    psi.EnvironmentVariables["DAGGER_CAPTURE_FULLRES"] = "1";
                }
                psi.RedirectStandardOutput = logOn; psi.RedirectStandardError = logOn; psi.CreateNoWindow = true;
                report = full ? new SessionReport(psi, settings, resolution, budget, debugMode == "validation") : null;
                game = full ? report.Start(psi) : Process.Start(psi);
                if (logOn && !full)
                {
                    lock (logLock)
                    {
                        gameLog = new StreamWriter(Path.Combine(Paths.Logs, "last-game.txt"), false, new UTF8Encoding(false)) { AutoFlush = true };
                    }
                    game.OutputDataReceived += delegate(object s, DataReceivedEventArgs e) { if (e.Data != null) lock (logLock) if (gameLog != null) gameLog.WriteLine(e.Data); };
                    game.ErrorDataReceived += delegate(object s, DataReceivedEventArgs e) { if (e.Data != null) lock (logLock) if (gameLog != null) gameLog.WriteLine(e.Data); };
                    game.BeginOutputReadLine(); game.BeginErrorReadLine();
                }
                Status(full ? "Full report active. Press F7 to mark a problem and request three frames."
                    : debug ? "Standard debug active. Press F7 to mark a problem. See logs\\last-game.txt."
                    : logOn ? "GTA Vi is running. See logs\\last-game.txt." : "GTA Vi is running.");
                WindowState = WindowState.Minimized;
                volumeTimer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(3) };
                volumeTimer.Tick += delegate
                {
                    if (game == null || game.HasExited)
                    {
                        if (report != null && !report.Finished) return;
                        volumeTimer.Stop();
                        CloseGameLog();
                        if (lsStartedByUs && launcher.Get("ls_close_on_exit", "1") != "0")
                        {
                            LosslessScaling.StopRunning();
                            lsStartedByUs = false;
                        }
                        WindowState = WindowState.Normal;
                        Status(report == null ? "The game closed." : report.WriteError != null
                            ? "Report incomplete. " + report.WriteError
                            : "Game exit 0x" + report.ExitCode.ToString("X8") + ". Open the report in Advanced.");
                        return;
                    }
                    if (report != null) report.Sample(game);
                    ApplyVolume();
                };
                volumeTimer.Start();
            }
            catch (Exception e) { CloseGameLog(); Status("Could not start: " + e.Message); }
        }

        void ApplyVolume()
        {
            if (game == null || game.HasExited) return;
            double v;
            if (!double.TryParse(launcher.Get("master_volume", "100"), NumberStyles.Float, CultureInfo.InvariantCulture, out v)) v = 100;
            AppVolume.Set(game.Id, (float)Math.Max(0, Math.Min(1, v / 100.0)));
        }
    }

    // ---------------------------------------------------------------- the Dagger mark (drawn, no image files)
    class DaggerMark : FrameworkElement
    {
        protected override void OnRender(DrawingContext dc)
        {
            double w = ActualWidth, h = ActualHeight;
            if (w <= 0 || h <= 0) return;
            var red = new LinearGradientBrush((Color)ColorConverter.ConvertFromString("#FF5A4A"), (Color)ColorConverter.ConvertFromString("#B3122A"), 90);
            var steel = new LinearGradientBrush((Color)ColorConverter.ConvertFromString("#F2F4F8"), (Color)ColorConverter.ConvertFromString("#8C96A8"), 0);
            // blade
            var blade = new StreamGeometry();
            using (var c = blade.Open())
            {
                c.BeginFigure(new Point(w * 0.5, 0), true, true);
                c.LineTo(new Point(w * 0.68, h * 0.62), true, false);
                c.LineTo(new Point(w * 0.32, h * 0.62), true, false);
            }
            dc.DrawGeometry(steel, null, blade);
            dc.DrawLine(new Pen(new SolidColorBrush(Color.FromArgb(120, 40, 44, 56)), Math.Max(1, w * 0.03)), new Point(w * 0.5, h * 0.06), new Point(w * 0.5, h * 0.6));
            // guard
            dc.DrawRoundedRectangle(red, null, new Rect(0, h * 0.62, w, h * 0.07), h * 0.03, h * 0.03);
            // grip
            dc.DrawRoundedRectangle(new SolidColorBrush((Color)ColorConverter.ConvertFromString("#2B2F3A")), null, new Rect(w * 0.38, h * 0.69, w * 0.24, h * 0.22), w * 0.06, w * 0.06);
            // pommel
            dc.DrawEllipse(red, null, new Point(w * 0.5, h * 0.95), w * 0.16, h * 0.05);
        }
    }

    // ---------------------------------------------------------------- theme
    static class Theme
    {
        public const string Xaml = @"
<ResourceDictionary xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' xmlns:x='http://schemas.microsoft.com/winfx/2006/xaml'>
  <SolidColorBrush x:Key='Bg' Color='#101218'/>
  <SolidColorBrush x:Key='Side' Color='#0B0D12'/>
  <SolidColorBrush x:Key='Card' Color='#161922'/>
  <SolidColorBrush x:Key='Field' Color='#0F1117'/>
  <SolidColorBrush x:Key='Chip' Color='#22FFFFFF'/>
  <SolidColorBrush x:Key='Line' Color='#232733'/>
  <SolidColorBrush x:Key='Text' Color='#ECEEF3'/>
  <SolidColorBrush x:Key='Ink' Color='#ECEEF3'/>
  <SolidColorBrush x:Key='Dim' Color='#8A91A2'/>
  <SolidColorBrush x:Key='Muted' Color='#62697B'/>
  <SolidColorBrush x:Key='Accent' Color='#FF3FA4'/>
  <SolidColorBrush x:Key='AccentDark' Color='#8B2BE2'/>
  <SolidColorBrush x:Key='Hover' Color='#1E222D'/>

  <Style TargetType='TextBlock'><Setter Property='FontFamily' Value='Segoe UI'/></Style>

  <Style x:Key='NavButton' TargetType='ToggleButton'>
    <Setter Property='Foreground' Value='{StaticResource Dim}'/>
    <Setter Property='Cursor' Value='Hand'/>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='ToggleButton'>
          <Border x:Name='bd' Background='Transparent' Margin='12,1,12,1' CornerRadius='8' Padding='12,8'>
            <StackPanel Orientation='Horizontal'>
              <Border x:Name='bar' Width='3' Height='16' CornerRadius='2' Background='{StaticResource Accent}' Margin='-12,0,9,0' Opacity='0'/>
              <TextBlock Text='{TemplateBinding Tag}' FontFamily='Segoe MDL2 Assets' FontSize='14' VerticalAlignment='Center' Margin='0,0,12,0'/>
              <ContentPresenter VerticalAlignment='Center' TextBlock.FontSize='13.5'/>
            </StackPanel>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property='IsMouseOver' Value='True'><Setter TargetName='bd' Property='Background' Value='{StaticResource Hover}'/><Setter Property='Foreground' Value='{StaticResource Text}'/></Trigger>
            <Trigger Property='IsChecked' Value='True'><Setter TargetName='bd' Property='Background' Value='{StaticResource Hover}'/><Setter Property='Foreground' Value='{StaticResource Text}'/><Setter TargetName='bar' Property='Opacity' Value='1'/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>

  <Style x:Key='WinButton' TargetType='Button'>
    <Setter Property='Foreground' Value='{StaticResource Dim}'/>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='Button'>
          <Border x:Name='bd' Background='Transparent' Width='46' Height='46'>
            <TextBlock Text='{TemplateBinding Content}' FontFamily='Segoe MDL2 Assets' FontSize='11' HorizontalAlignment='Center' VerticalAlignment='Center' Foreground='{TemplateBinding Foreground}'/>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property='IsMouseOver' Value='True'><Setter TargetName='bd' Property='Background' Value='{StaticResource Hover}'/><Setter Property='Foreground' Value='{StaticResource Text}'/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>

  <Style x:Key='PlayButton' TargetType='Button'>
    <Setter Property='Cursor' Value='Hand'/>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='Button'>
          <Border x:Name='bd' CornerRadius='10' Padding='46,12'>
            <Border.Background>
              <LinearGradientBrush StartPoint='0,0' EndPoint='1,1'><GradientStop Color='#FF3FA4' Offset='0'/><GradientStop Color='#8B2BE2' Offset='1'/></LinearGradientBrush>
            </Border.Background>
            <Border.Effect><DropShadowEffect Color='#FF3FA4' BlurRadius='22' ShadowDepth='0' Opacity='0.45'/></Border.Effect>
            <TextBlock Text='{TemplateBinding Content}' Foreground='White' FontSize='16' FontWeight='Black' HorizontalAlignment='Center'/>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property='IsMouseOver' Value='True'><Setter TargetName='bd' Property='Opacity' Value='0.88'/></Trigger>
            <Trigger Property='IsPressed' Value='True'><Setter TargetName='bd' Property='Opacity' Value='0.75'/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>

  <Style x:Key='AccentButton' TargetType='Button'>
    <Setter Property='Cursor' Value='Hand'/>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='Button'>
          <Border x:Name='bd' CornerRadius='8' Padding='16,8' Background='{StaticResource AccentDark}'>
            <TextBlock Text='{TemplateBinding Content}' Foreground='White' FontSize='13' FontWeight='SemiBold'/>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property='IsMouseOver' Value='True'><Setter TargetName='bd' Property='Background' Value='{StaticResource Accent}'/></Trigger>
            <Trigger Property='IsEnabled' Value='False'><Setter TargetName='bd' Property='Opacity' Value='0.42'/><Setter Property='Cursor' Value='Arrow'/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>

  <Style x:Key='HeroGhostButton' TargetType='Button'>
    <Setter Property='Cursor' Value='Hand'/>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='Button'>
          <Border x:Name='bd' CornerRadius='8' Padding='16,8' Background='#B8121622' BorderBrush='#48FFFFFF' BorderThickness='1'>
            <TextBlock Text='{TemplateBinding Content}' Foreground='White' FontSize='13' FontWeight='SemiBold'/>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property='IsMouseOver' Value='True'><Setter TargetName='bd' Property='Background' Value='#DC1E2333'/><Setter TargetName='bd' Property='BorderBrush' Value='{StaticResource Accent}'/></Trigger>
            <Trigger Property='IsEnabled' Value='False'><Setter TargetName='bd' Property='Opacity' Value='0.42'/><Setter Property='Cursor' Value='Arrow'/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>

  <Style x:Key='GhostButton' TargetType='Button'>
    <Setter Property='Cursor' Value='Hand'/>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='Button'>
          <Border x:Name='bd' CornerRadius='8' Padding='16,8' Background='Transparent' BorderBrush='{StaticResource Line}' BorderThickness='1'>
            <TextBlock Text='{TemplateBinding Content}' Foreground='{StaticResource Text}' FontSize='13'/>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property='IsMouseOver' Value='True'><Setter TargetName='bd' Property='Background' Value='{StaticResource Hover}'/></Trigger>
            <Trigger Property='IsEnabled' Value='False'><Setter TargetName='bd' Property='Opacity' Value='0.42'/><Setter Property='Cursor' Value='Arrow'/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>

  <Style x:Key='Switch' TargetType='CheckBox'>
    <Setter Property='Cursor' Value='Hand'/>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='CheckBox'>
          <Border x:Name='track' Width='44' Height='24' CornerRadius='12' Background='#2A2F3C'>
            <Ellipse x:Name='knob' Width='18' Height='18' Fill='#C9CDD8' HorizontalAlignment='Left' Margin='3,0,0,0'/>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property='IsChecked' Value='True'>
              <Setter TargetName='track' Property='Background' Value='{StaticResource AccentDark}'/>
              <Setter TargetName='knob' Property='HorizontalAlignment' Value='Right'/>
              <Setter TargetName='knob' Property='Margin' Value='0,0,3,0'/>
              <Setter TargetName='knob' Property='Fill' Value='White'/>
            </Trigger>
            <Trigger Property='IsEnabled' Value='False'>
              <Setter TargetName='track' Property='Background' Value='#1A1E28'/>
              <Setter TargetName='knob' Property='Fill' Value='#585E6F'/>
              <Setter Property='Cursor' Value='Arrow'/>
            </Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>

  <Style TargetType='TextBox'>
    <Setter Property='Background' Value='#0F1117'/>
    <Setter Property='Foreground' Value='{StaticResource Text}'/>
    <Setter Property='CaretBrush' Value='{StaticResource Text}'/>
    <Setter Property='BorderBrush' Value='{StaticResource Line}'/>
    <Setter Property='Padding' Value='8,6'/>
    <Setter Property='FontSize' Value='13'/>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='TextBox'>
          <Border x:Name='bd' Background='{TemplateBinding Background}' BorderBrush='{TemplateBinding BorderBrush}' BorderThickness='1' CornerRadius='7'>
            <ScrollViewer x:Name='PART_ContentHost' Margin='{TemplateBinding Padding}'/>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property='IsKeyboardFocused' Value='True'><Setter TargetName='bd' Property='BorderBrush' Value='{StaticResource Accent}'/></Trigger>
            <Trigger Property='IsEnabled' Value='False'><Setter TargetName='bd' Property='Background' Value='#0B0D12'/><Setter TargetName='bd' Property='BorderBrush' Value='#1A1E28'/><Setter Property='Foreground' Value='#62697B'/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>

  <Style TargetType='ComboBoxItem'>
    <Setter Property='Foreground' Value='{StaticResource Text}'/>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='ComboBoxItem'>
          <Border x:Name='bd' Padding='10,7' CornerRadius='6' Background='Transparent'>
            <ContentPresenter TextBlock.FontSize='13'/>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property='IsHighlighted' Value='True'><Setter TargetName='bd' Property='Background' Value='{StaticResource Hover}'/></Trigger>
            <Trigger Property='IsSelected' Value='True'><Setter Property='Foreground' Value='{StaticResource Accent}'/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>

  <Style TargetType='ComboBox'>
    <Setter Property='Foreground' Value='{StaticResource Text}'/>
    <Setter Property='Cursor' Value='Hand'/>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='ComboBox'>
          <Grid>
            <ToggleButton x:Name='tb' Focusable='False' IsChecked='{Binding IsDropDownOpen, Mode=TwoWay, RelativeSource={RelativeSource TemplatedParent}}' ClickMode='Press'>
              <ToggleButton.Template>
                <ControlTemplate TargetType='ToggleButton'>
                  <Border x:Name='bd' Background='#0F1117' BorderBrush='{StaticResource Line}' BorderThickness='1' CornerRadius='7' Height='34'>
                    <TextBlock x:Name='chev' Text='&#xE70D;' FontFamily='Segoe MDL2 Assets' FontSize='10' Foreground='{StaticResource Dim}' HorizontalAlignment='Right' VerticalAlignment='Center' Margin='0,0,12,0'/>
                  </Border>
                  <ControlTemplate.Triggers>
                    <Trigger Property='IsMouseOver' Value='True'><Setter TargetName='bd' Property='BorderBrush' Value='#3A4050'/></Trigger>
                    <Trigger Property='IsEnabled' Value='False'>
                      <Setter TargetName='bd' Property='Background' Value='#0B0D12'/>
                      <Setter TargetName='bd' Property='BorderBrush' Value='#1A1E28'/>
                      <Setter TargetName='chev' Property='Foreground' Value='#454B5B'/>
                    </Trigger>
                  </ControlTemplate.Triggers>
                </ControlTemplate>
              </ToggleButton.Template>
            </ToggleButton>
            <ContentPresenter x:Name='cp' IsHitTestVisible='False' Content='{TemplateBinding SelectionBoxItem}' Margin='12,0,30,0' VerticalAlignment='Center' TextBlock.FontSize='13'/>
            <Popup IsOpen='{TemplateBinding IsDropDownOpen}' Placement='Bottom' AllowsTransparency='True' Focusable='False' PopupAnimation='Fade'>
              <Border Background='#1A1D27' BorderBrush='{StaticResource Line}' BorderThickness='1' CornerRadius='8' Padding='4' Margin='0,4,0,0' MinWidth='{Binding ActualWidth, RelativeSource={RelativeSource TemplatedParent}}' MaxHeight='320'>
                <ScrollViewer><ItemsPresenter/></ScrollViewer>
              </Border>
            </Popup>
          </Grid>
          <ControlTemplate.Triggers>
            <Trigger Property='IsEnabled' Value='False'>
              <Setter Property='Foreground' Value='#6C7385'/>
              <Setter Property='Cursor' Value='Arrow'/>
            </Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>

  <Style TargetType='Slider'>
    <Setter Property='Cursor' Value='Hand'/>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='Slider'>
          <Grid x:Name='root' Height='22'>
            <Border Height='4' CornerRadius='2' Background='#2A2F3C' VerticalAlignment='Center'/>
            <Track x:Name='PART_Track'>
              <Track.DecreaseRepeatButton>
                <RepeatButton Command='Slider.DecreaseLarge'>
                  <RepeatButton.Template><ControlTemplate TargetType='RepeatButton'><Border Height='4' CornerRadius='2' Background='{StaticResource Accent}'/></ControlTemplate></RepeatButton.Template>
                </RepeatButton>
              </Track.DecreaseRepeatButton>
              <Track.IncreaseRepeatButton>
                <RepeatButton Command='Slider.IncreaseLarge'>
                  <RepeatButton.Template><ControlTemplate TargetType='RepeatButton'><Border Background='Transparent'/></ControlTemplate></RepeatButton.Template>
                </RepeatButton>
              </Track.IncreaseRepeatButton>
              <Track.Thumb>
                <Thumb>
                  <Thumb.Template><ControlTemplate TargetType='Thumb'><Ellipse Width='16' Height='16' Fill='White'/></ControlTemplate></Thumb.Template>
                </Thumb>
              </Track.Thumb>
            </Track>
          </Grid>
          <ControlTemplate.Triggers>
            <Trigger Property='IsEnabled' Value='False'>
              <Setter TargetName='root' Property='Opacity' Value='0.45'/>
              <Setter Property='Cursor' Value='Arrow'/>
            </Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>

  <Style TargetType='ScrollBar'>
    <Setter Property='Width' Value='6'/>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='ScrollBar'>
          <Track x:Name='PART_Track' IsDirectionReversed='True'>
            <Track.Thumb><Thumb><Thumb.Template><ControlTemplate TargetType='Thumb'><Border CornerRadius='3' Background='#2E3442'/></ControlTemplate></Thumb.Template></Thumb></Track.Thumb>
          </Track>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>
</ResourceDictionary>";
    }
}
