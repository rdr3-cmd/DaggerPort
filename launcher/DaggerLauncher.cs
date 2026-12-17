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
        public static string Exe { get { return P("dagger-rs", "target", "release", "dagger.exe"); } }
        public static string Bindings { get { return P("dagger-rs", "target", "release", "bindings.ini"); } }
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
        bool applyingPreset;
        bool updatingUi;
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
            root.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(230) });
            root.ColumnDefinitions.Add(new ColumnDefinition());
            outer.Child = root;

            // sidebar
            var side = new Border { Background = B("Side") };
            var sp = new DockPanel { LastChildFill = false };
            side.Child = sp;
            var brand = new StackPanel { Margin = new Thickness(26, 30, 20, 34) };
            DockPanel.SetDock(brand, Dock.Top);
            brand.Children.Add(new DaggerMark { Width = 34, Height = 52, HorizontalAlignment = HorizontalAlignment.Left, Margin = new Thickness(0, 0, 0, 12) });
            brand.Children.Add(new TextBlock { Text = "GTA Vi", FontSize = 30, FontWeight = FontWeights.Black, Foreground = B("Text"), FontFamily = new FontFamily("Segoe UI Black") });
            brand.Children.Add(new TextBlock { Text = "D A G G E R P O R T", FontSize = 10, Foreground = B("Accent"), Margin = new Thickness(2, 2, 0, 0) });
            sp.Children.Add(brand);
            string[,] nav = { { "Play", "\uE768" }, { "Graphics", "\uE7F4" }, { "Engine & RT", "\uE9E9" }, { "Display", "\uE7F8" }, { "Controls", "\uE765" }, { "Gameplay", "\uE7FC" }, { "Audio", "\uE767" }, { "Advanced", "\uE713" } };
            for (int i = 0; i < nav.GetLength(0); i++)
            {
                string name = nav[i, 0];
                var b = new ToggleButton { Style = (Style)Application.Current.Resources["NavButton"], Tag = nav[i, 1], Content = name };
                b.Click += delegate { ShowPage(name); };
                DockPanel.SetDock(b, Dock.Top);
                sp.Children.Add(b);
                navButtons[name] = b;
            }
            var ver = new TextBlock { Text = "DaggerPort", Foreground = B("Dim"), FontSize = 10, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(26, 0, 20, 22) };
            DockPanel.SetDock(ver, Dock.Bottom);
            sp.Children.Add(ver);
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

        Grid Row(StackPanel card, string label, string help, FrameworkElement control)
        {
            var g = new Grid { Margin = new Thickness(0, 8, 0, 8) };
            g.ColumnDefinitions.Add(new ColumnDefinition());
            g.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(260) });
            var lab = new StackPanel { VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 16, 0) };
            lab.Children.Add(new TextBlock { Text = label, Foreground = B("Text"), FontSize = 14 });
            if (!string.IsNullOrEmpty(help)) lab.Children.Add(new TextBlock { Text = help, Foreground = B("Dim"), FontSize = 11.5, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 2, 0, 0) });
            g.Children.Add(lab);
            Grid.SetColumn(control, 1);
            control.VerticalAlignment = VerticalAlignment.Center;
            g.Children.Add(control);
            if (card.Children.Count > 0) card.Children.Add(new Border { Height = 1, Background = B("Line") });
            card.Children.Add(g);
            return g;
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
            };
            Row(card, label, help, cb);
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
            t.Checked += delegate { if (!updatingUi) ini.Set(key, on); };
            t.Unchecked += delegate { if (!updatingUi) ini.Set(key, off); };
            Row(card, label, help, t);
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
                if (!updatingUi) ini.Set(key, s.Value.ToString(fmt, CultureInfo.InvariantCulture));
            };
            Row(card, label, help, g);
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
            var hero = new Border { CornerRadius = new CornerRadius(14), Margin = new Thickness(0, 0, 0, 18), ClipToBounds = true };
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
            shade.GradientStops.Add(new GradientStop((Color)ColorConverter.ConvertFromString("#F00B0712"), 0));
            shade.GradientStops.Add(new GradientStop((Color)ColorConverter.ConvertFromString("#990B0712"), 0.45));
            shade.GradientStops.Add(new GradientStop((Color)ColorConverter.ConvertFromString("#000B0712"), 1));
            hg.Children.Add(new Border { Background = shade });
            var edge = new LinearGradientBrush { StartPoint = new Point(0, 0), EndPoint = new Point(1, 0) };
            edge.GradientStops.Add(new GradientStop((Color)ColorConverter.ConvertFromString("#FF3FA4"), 0));
            edge.GradientStops.Add(new GradientStop((Color)ColorConverter.ConvertFromString("#8B2BE2"), 1));
            hg.Children.Add(new Border { Height = 3, VerticalAlignment = VerticalAlignment.Bottom, Background = edge });
            var hs = new StackPanel { VerticalAlignment = VerticalAlignment.Bottom, Margin = new Thickness(36, 0, 36, 30) };
            hs.Children.Add(new TextBlock { Text = "DAGGERPORT  ·  VERSION 2.1", Foreground = B("Accent"), FontSize = 12, FontWeight = FontWeights.Bold });
            var title = new TextBlock { Text = "GTA Vi", Foreground = Brushes.White, FontSize = 64, FontWeight = FontWeights.Black, Margin = new Thickness(0, 2, 0, 8) };
            title.Effect = new System.Windows.Media.Effects.DropShadowEffect { Color = (Color)ColorConverter.ConvertFromString("#FF3FA4"), BlurRadius = 28, ShadowDepth = 0, Opacity = 0.85 };
            hs.Children.Add(title);
            var chips = new WrapPanel();
            string gpuLabel = string.IsNullOrEmpty(hwInfo.GpuName) ? "GPU Auto" : hwInfo.GpuName;
            if (hwInfo.VramMb > 0) gpuLabel += string.Format(CultureInfo.InvariantCulture, " ({0:0.#} GB)", hwInfo.VramMb / 1024.0);
            chips.Children.Add(Chip(gpuLabel));
            chips.Children.Add(Chip(string.Format(CultureInfo.InvariantCulture, "{0}T CPU  ·  {1} GB RAM", hwInfo.Threads, hwInfo.RamGb)));
            chips.Children.Add(Chip(string.Format(CultureInfo.InvariantCulture, "{0}x{1} @ {2} Hz", hwInfo.ScreenW, hwInfo.ScreenH, hwInfo.RefreshHz)));
            hs.Children.Add(chips);
            hg.Children.Add(hs);
            g.Children.Add(hero);
            return g;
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
            Choice(up, settings, "scaling_mode", "Render scale", "Share of the output resolution the game renders at when native TAAU is used. 1/1 is full detail.",
                "default|Game default (2/3)", "1/1|1/1 Native", "29/30|29/30", "14/15|14/15", "11/12|11/12", "9/10|9/10", "7/8|7/8", "5/6|5/6", "4/5|4/5", "3/4|3/4", "2/3|2/3", "1/2|1/2");
            Choice(up, settings, "upscaler", "Upscaler", "DLSS/FSR/XeSS need their runtime files beside dagger.exe.",
                "default|Auto (DLSS / FSR)", "off|Game Default (TAAU)", "dlss|NVIDIA DLSS", "fsr|AMD FSR", "xess|Intel XeSS");
            Choice(up, settings, "upscaler_mode", "Upscaler mode", null,
                "default|Default", "native|Native (DLAA / AA only)", "ultra quality|Ultra quality", "quality|Quality", "balanced|Balanced", "performance|Performance", "ultra performance|Ultra performance");
            Choice(up, launcher, "dlss_preset", "DLSS model", "Auto uses Preset K (Transformer) for crisp thin lines, hair, and shadows; Preset E (CNN) is a lighter option on RTX 20/30.",
                "default|Auto (Preset K Transformer)", "K|Preset K (Transformer)", "E|Preset E (Fast CNN, RTX 20/30)");
            Choice(up, settings, "upscaler_sharpening", "Sharpening", null,
                "default|Default (0.2)", "off|Off", "0.1|0.1", "0.2|0.2", "0.3|0.3", "0.4|0.4", "0.5|0.5", "0.6|0.6", "0.7|0.7", "0.8|0.8", "0.9|0.9", "1|1.0");
            Choice(up, settings, "upscaler_sharpener", "DLSS sharpener", "Sharpening filter used with DLSS: AMD RCAS (anti-ringing + denoise, default) or AMD CAS (contrast-adaptive micro-contrast).",
                "default|Default (RCAS)", "rcas|AMD RCAS (Recommended)", "cas|AMD CAS");
            Choice(up, settings, "taa", "Anti-aliasing", null, "default|Default", "0|Off", "1|TAA", "2|TAA high");

            var fg = Section(body, "Frame generation");
            Choice(fg, settings, "frame_generation", "Frame generation", "Adds generated frames between rendered frames (FSR is 2x; DLSS 4 / Intel Arc XeSS support up to 4x).", "default|Off (default)", "off|Off", "2x|2x", "3x|3x (DLSS / Arc)", "4x|4x (DLSS / Arc)");
            Choice(fg, settings, "frame_generator", "Generator", "AMD FSR works on every graphics card. NVIDIA DLSS needs an RTX 40/50 card. Intel XeSS is 2x on NVIDIA/AMD.", "default|Automatic", "fsr|AMD FSR", "dlss|NVIDIA DLSS", "xess|Intel XeSS");
            Toggle(fg, launcher, "fg_guard", "FSR interpolation guard",
                "Corrects displaced background pixels near vehicles in compatible FSR 2x frames. Turn off to compare while keeping frame generation enabled.",
                "1", "0", true);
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

        static readonly string[] QOpts = { "default|Default", "low|Low", "medium|Medium", "high|High", "ultra|Ultra" };
        static readonly string[] SwOpts = { "default|Default", "off|Off", "on|On" };

        FrameworkElement EngineRtPage()
        {
            StackPanel body;
            var page = Page("Engine & RT", "Full fine-grained engine graphics settings (lighting, ray tracing, shadows, water, materials, vehicles, hair, and LOD distances). Leave at Default for optimal auto-tuned values.", out body);

            var tools = Section(body, "Quick actions");
            Row(tools, "Reset Engine & RT dials", "Resets every setting on this page back to Default without changing your preset, upscaler, or VRAM budget.",
                Action("Reset all to Default", ResetEngineRtDefaults, false));

            var lt = Section(body, "Lighting & atmosphere");
            Choice(lt, settings, "lighting_quality", "Lighting quality", "Direct and indirect scene lighting precision.", QOpts);
            Choice(lt, settings, "global_illumination_quality", "Global illumination quality", "Ray-traced / bounced diffuse global illumination quality.", QOpts);
            Choice(lt, settings, "subsurface_scatter_quality", "Subsurface scattering", "Light scattering through skin, foliage and translucent surfaces.", QOpts);
            Choice(lt, settings, "alpha_transmission", "Light through thin surfaces", "Light transmission through leaves, fabric and thin alpha surfaces.", QOpts);
            Choice(lt, settings, "timecycle_quality", "Time-of-day quality", "Atmosphere, sky and time-of-day transition quality.", QOpts);
            Choice(lt, settings, "volumetrics_quality", "Volumetrics quality", "Fog, clouds and light-shaft volumetric density.", QOpts);
            Choice(lt, settings, "volumetrics_lighting_quality", "Volumetric lighting quality", "Shading precision of volumetric fog and god-rays.", QOpts);
            Choice(lt, settings, "volumetrics_raymarch_resolution_unclamped", "Volumetric full resolution", "Unclamped ray-marching resolution for volumetric effects (heavy GPU cost).", SwOpts);
            Choice(lt, settings, "lens_flares_screen_res_div_exponent", "Lens flare resolution shift", "Power-of-two resolution divider for lens flares (0 = sharpest).",
                "default|Default", "0|0 (Full)", "1|1 (1/2)", "2|2 (1/4)", "3|3 (1/8)", "4|4 (1/16)");

            var sh = Section(body, "Shadows & ray tracing");
            Choice(sh, settings, "directional_shadow_quality", "Sun shadow quality", "Resolution and cascade quality of directional sun shadows.", QOpts);
            Choice(sh, settings, "local_shadow_quality", "Local shadow quality", "Shadow resolution for streetlamps, headlights and indoor lights.", QOpts);
            Choice(sh, settings, "shadow_soft_shadows", "Soft shadows", "Soft penumbra filtering quality.", QOpts);
            Choice(sh, settings, "directional_screen_space_shadow_quality", "Sun screen-space shadows", "Fine contact shadows traced in screen space for sunlight.",
                "default|Default", "0|0 (Off)", "1|1 (Low)", "2|2 (Medium)", "3|3 (High)");
            Choice(sh, settings, "world_height_shadow_quality", "Height-map shadow quality", "Distant terrain and skyline height-map shadows (Auto upgrades to 2).",
                "default|Default (Auto)", "0|0 (Off)", "1|1 (Low)", "2|2 (High)", "3|3 (Ultra)");
            Choice(sh, settings, "rt_directional_shadows", "Ray-traced sun shadows", "Ray-traced directional sunlight shadows.", QOpts);
            Choice(sh, settings, "rt_local_shadows", "Ray-traced local shadows", "Ray-traced shadows for local point and spot lights (higher VRAM/GPU cost).", QOpts);
            Choice(sh, settings, "rt_lod_light_shadows", "Ray-traced distant lights", "Enable ray-traced shadows for distant LOD lights.", SwOpts);
            Choice(sh, settings, "rt_dynamic_shadows", "Ray-traced moving shadows", "Enable ray-traced shadows from dynamic moving objects.", SwOpts);
            Choice(sh, settings, "bvh_quality", "Ray-tracing BVH quality", "Detail level of ray-tracing acceleration structures.", QOpts);
            Choice(sh, settings, "shadow_alpha_shadow_quality", "See-through shadow quality", "Shadow precision for alpha-tested foliage and fences.", QOpts);
            Choice(sh, settings, "shadow_alpha_tinted_shadows", "Tinted see-through shadows", "Color-tinted shadows through translucent materials.", SwOpts);
            Choice(sh, settings, "shadow_grass_shadows", "Grass shadows", "Shadow casting and receiving on grass.", QOpts);
            Choice(sh, settings, "shadow_long_shadows", "Long shadows", "Extended shadow casting at sunrise and sunset.", SwOpts);
            Choice(sh, settings, "shadow_particle_shadows", "Particle shadows", "Shadows cast by smoke and particle clouds.", SwOpts);

            var rw = Section(body, "Reflections & water");
            Choice(rw, settings, "reflection_quality", "Reflection quality", "Overall quality of world and surface reflections.", QOpts);
            Choice(rw, settings, "mirror_quality", "Mirror quality", "Resolution and detail inside planar mirrors.", QOpts);
            Choice(rw, settings, "ssro_sample_count", "Screen-space samples", "Sample count for screen-space reflection and occlusion.",
                "default|Default", "1|1", "2|2", "4|4", "8|8");
            Choice(rw, settings, "water_quality", "Water quality", "Overall ocean, canal and pool rendering quality.", QOpts);
            Choice(rw, settings, "water_lighting_quality", "Water lighting quality", "Shading and caustics precision on water surfaces.", QOpts);
            Choice(rw, settings, "water_simulation_quality", "Water simulation quality", "Fluid physics and wake simulation resolution.", QOpts);
            Choice(rw, settings, "water_surface_wave_sim_quality", "Water wave simulation", "Surface wave crest and foam simulation detail.", QOpts);
            Choice(rw, settings, "water_tessellation_quality", "Water tessellation", "Geometric mesh subdivision of ocean waves.", QOpts);
            Choice(rw, settings, "water_reflection_ssr", "Water screen-space reflection", "Enable screen-space reflections across water.", SwOpts);
            Choice(rw, settings, "water_reflection_res_x", "Water reflection width", "Horizontal resolution of planar water reflection maps.",
                "default|Default", "256|256", "512|512", "1024|1024", "2048|2048");
            Choice(rw, settings, "water_reflection_res_y", "Water reflection height", "Vertical resolution of planar water reflection maps.",
                "default|Default", "128|128", "256|256", "512|512", "1024|1024");

            var wm = Section(body, "World, characters, vehicles & materials");
            Choice(wm, settings, "texture_quality", "Texture quality", "Base engine texture quality tier.", QOpts);
            Choice(wm, settings, "manual_mip_bias", "Texture level bias", "Manual mipmap bias (negative = sharper, positive = softer).",
                "default|Default", "-2|-2.0", "-1|-1.0", "-0.5|-0.5", "0|0.0", "0.5|0.5", "1|1.0");
            Choice(wm, settings, "max_tex_upgrades_per_frame", "Texture upgrades per frame", "Maximum streamed texture mip upgrades allowed per frame (Auto: 10 on 8 GB, 20-40 on 12+ GB).",
                "default|Default (Auto)", "1|1", "2|2", "5|5", "10|10", "20|20", "40|40");
            Choice(wm, settings, "decoration_resolution_shift", "Decoration texture shift", "Power-of-two downshift for minor decoration textures (0 = full).",
                "default|Default", "0|0 (Full)", "1|1 (1/2)", "2|2 (1/4)", "3|3 (1/8)");
            Choice(wm, settings, "vehicle_max_texture_quality", "Vehicle texture limit", "Maximum texture quality for vehicles.", QOpts);
            Choice(wm, settings, "vehicle_lod_bias", "Vehicle detail bias", "Geometry LOD bias for vehicles.",
                "default|Default", "-1|-1.0", "-0.5|-0.5", "0|0.0", "0.5|0.5", "1|1.0");
            Choice(wm, settings, "vehicle_hd_count", "High-detail vehicles", "Maximum vehicles simultaneously rendered with full HD geometry.",
                "default|Default", "0|0", "1|1", "2|2", "3|3", "4|4", "6|6", "8|8");
            Choice(wm, settings, "weapon_max_texture_quality", "Weapon texture limit", "Maximum texture quality for weapons.", QOpts);
            Choice(wm, settings, "damage_models_enabled", "Damage models", "Deformation and damage meshes on vehicles and props.", SwOpts);
            Choice(wm, settings, "hair_simulation_quality", "Hair simulation quality", "Strand physics and shading detail for character hair.", QOpts);
            Choice(wm, settings, "hair_gpu_memory_budget", "Hair memory budget", "GPU memory pool budget reserved for hair strands.", QOpts);
            Choice(wm, settings, "fur_display_quality", "Fur display quality", "Rendering detail for fur and fuzzy fabrics.", QOpts);
            Choice(wm, settings, "tree_quality", "Tree quality", "Foliage branch and canopy detail (Auto adapts to VRAM).", QOpts);
            Choice(wm, settings, "tree_tessellation_enabled", "Tree tessellation", "Geometric tessellation on tree trunks and bark.", SwOpts);
            Choice(wm, settings, "tessellation", "Tessellation", "Terrain and surface displacement tessellation level.", QOpts);
            Choice(wm, settings, "pom_quality", "Parallax occlusion quality", "Depth-parallax surface relief quality.", QOpts);
            Choice(wm, settings, "deepsurface_quality", "Deep surface quality", "Deformable sand, mud and deep surface detail.", QOpts);
            Choice(wm, settings, "particle_quality", "Particle quality", "Resolution and count of smoke, sparks, splashes and debris.", QOpts);
            Choice(wm, settings, "decal_quality", "Decal quality", "Road markings, scuffs, tire tracks and surface decals.", QOpts);

            var ld = Section(body, "LOD & texture distance scales");
            string[] scaleStd = { "default|Default", "0.25|0.25", "0.5|0.5", "0.75|0.75", "1|1.0", "1.5|1.5", "2|2.0", "4|4.0" };
            Choice(ld, settings, "lod_scale", "Object detail distance", "Overrides Draw distance object LOD scale directly.", scaleStd);
            Choice(ld, settings, "grass_lod", "Grass detail distance", "Overrides Draw distance grass LOD scale directly.", scaleStd);
            Choice(ld, settings, "small_cull_threshold", "Small object cull size", "Screen-size threshold under which tiny objects are culled.",
                "default|Default", "0|0", "0.5|0.5", "1|1.0", "2|2.0", "4|4.0");
            Choice(ld, settings, "tex_lod_scale_global", "Texture distance (global)", "Global texture detail distance multiplier.", scaleStd);
            Choice(ld, settings, "tex_lod_scale_mat_high", "Texture distance (high mat.)", "Distance scale for high-detail materials.",
                "default|Default", "0.0625|0.0625", "0.125|0.125", "0.1875|0.1875", "0.25|0.25", "0.375|0.375", "0.5|0.5", "1|1.0");
            Choice(ld, settings, "tex_lod_scale_mat_med", "Texture distance (medium mat.)", "Distance scale for medium-detail materials.",
                "default|Default", "0.125|0.125", "0.25|0.25", "0.375|0.375", "0.5|0.5", "0.75|0.75", "1|1.0", "2|2.0");
            Choice(ld, settings, "tex_lod_scale_mat_low", "Texture distance (low mat.)", "Distance scale for low-detail materials.", scaleStd);
            Choice(ld, settings, "tex_lod_scale_buildings", "Texture distance (buildings)", "Distance scale for building facades.", scaleStd);
            Choice(ld, settings, "tex_lod_scale_objects", "Texture distance (objects)", "Distance scale for world props and objects.", scaleStd);
            Choice(ld, settings, "tex_lod_scale_hd", "Texture distance (HD models)", "Distance scale for high-detail models.", scaleStd);
            Choice(ld, settings, "tex_lod_scale_orphan_hd", "Texture distance (lone HD)", "Distance scale for standalone HD models.", scaleStd);
            Choice(ld, settings, "tex_lod_scale_lod", "Texture distance (distant LOD)", "Distance scale for distant LOD models.",
                "default|Default", "0.5|0.5", "1|1.0", "1.5|1.5", "2|2.0", "3|3.0", "4|4.0", "8|8.0");
            Choice(ld, settings, "tex_lod_scale_slod1", "Texture distance (far SLOD 1)", "Distance scale for far models, level 1.",
                "default|Default", "1|1.0", "2|2.0", "3|3.0", "4|4.0", "6|6.0", "8|8.0", "16|16.0");
            Choice(ld, settings, "tex_lod_scale_slod2", "Texture distance (far SLOD 2)", "Distance scale for far models, level 2.",
                "default|Default", "2|2.0", "4|4.0", "6|6.0", "8|8.0", "12|12.0", "16|16.0", "32|32.0");
            Choice(ld, settings, "tex_lod_scale_slod3", "Texture distance (far SLOD 3)", "Distance scale for far models, level 3.",
                "default|Default", "4|4.0", "8|8.0", "12|12.0", "16|16.0", "24|24.0", "32|32.0", "64|64.0");
            Choice(ld, settings, "tex_lod_scale_slod4", "Texture distance (far SLOD 4)", "Distance scale for far models, level 4.",
                "default|Default", "8|8.0", "16|16.0", "24|24.0", "32|32.0", "48|48.0", "64|64.0", "128|128.0");

            var eng = Section(body, "Engine internals");
            Choice(eng, settings, "graphics_quality_preset", "Title preset number", "Internal engine quality preset value.",
                "default|Default", "0|0", "1|1", "2|2", "3|3");
            Choice(eng, settings, "sharpen_intensity", "Engine sharpening (adv.)", "Secondary internal sharpening parameter.",
                "default|Default", "0|0", "0.25|0.25", "0.5|0.5", "0.75|0.75", "1|1.0", "1.25|1.25", "1.5|1.5", "2|2.0");
            Choice(eng, settings, "async_compute_enabled", "Asynchronous compute", "Allows the engine to schedule work on its async compute queue.", SwOpts);
            Choice(eng, settings, "transfer_queues_enabled", "Transfer queues", "Allows the engine to use dedicated DMA transfer queues.", SwOpts);
            Choice(eng, settings, "map_msaa", "Map multisampling", "Multisampling anti-aliasing on the pause map.", SwOpts);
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
                : string.Format(CultureInfo.InvariantCulture, "{0} {1} + Guard", rec.FrameGeneration, rec.FrameGenerator.ToUpperInvariant());
            string resText = rec.Resolution == "native"
                ? string.Format(CultureInfo.InvariantCulture, "Native {0}x{1}", hwInfo.ScreenW, hwInfo.ScreenH)
                : rec.Resolution;
            recSummaryText.Text = string.Format(CultureInfo.InvariantCulture,
                "Recommended: {0} ({1})  ·  {2}  ·  FG: {3}  ·  Cap: {4} FPS  ·  Budget: {5} MB ({6})  ·  Anti-Noise: SVGF v3.1 + Wheel + Temporal Shadow + Contact Motion",
                rec.TierName, resText, upText, fgText, rec.FrameRate, rec.CardBudgetMb,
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
                launcher.Set("resolution", rec.Resolution);
                launcher.Set("card_budget_mb", rec.CardBudgetMb.ToString(CultureInfo.InvariantCulture));
                launcher.Set("compact_vram", rec.CompactVram);
                launcher.Set("dlss_preset", rec.DlssPreset);
                launcher.Set("rtx_dynamic_vibrance", rec.RtxDynamicVibrance);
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
                settings.Set("frame_rate", rec.FrameRate);
                settings.Set("desired_fps", rec.FrameRate);
                settings.Set("sync_interval", "1");
                settings.Set("reflex", "off");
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
            if (autoSave) SaveAll();
            Status(string.Format(CultureInfo.InvariantCulture,
                "{0}: {1} ({2} {3}, FG {4}{5}, budget {6} MB, SVGF v3.1 + Anti-Noise ON){7}",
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
                    // 2: Medium (sharp 8 GB / Ultrawide sweet spot)
                    new[] {
                        "upscaler=" + bestUp, "upscaler_mode=balanced", "scaling_mode=default",
                        "texture_detail=full", "reflex=off", "vrs_enabled=off", "taa=default", "ray_reconstruction=off",
                        "draw_scale=100%", "upscaler_sharpening=0.2", "upscaler_sharpener=rcas",
                        "ssro_sample_count=default", "reflection_quality=default", "mirror_quality=default",
                        "lighting_quality=high", "global_illumination_quality=default",
                        "directional_shadow_quality=default", "local_shadow_quality=default", "shadow_soft_shadows=default",
                        "rt_directional_shadows=default", "rt_local_shadows=default",
                        "subsurface_scatter_quality=high", "alpha_transmission=high",
                        "tree_quality=default", "imposter_quality=default", "texture_streaming_quality=default",
                        "max_tex_upgrades_per_frame=default", "world_height_shadow_quality=default",
                        "hair_simulation_quality=default", "fur_display_quality=default",
                        "ped_max_texture_quality=high", "ped_prop_max_texture_quality=high",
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
                    if (bestUp == "dlss") launcher.Set("dlss_preset", "K");
                    foreach (var r in refreshers) r();
                    Status("Preset applied with anti-noise defaults - press Save or Play.");
                }
            }
            finally
            {
                updatingUi = prevUpdating;
                applyingPreset = prevApplying;
            }
        }

        FrameworkElement DisplayPage()
        {
            StackPanel body;
            var page = Page("Display", "Output size, window mode and frame pacing.", out body);
            var c = Section(body, "Output");
            var res = new ComboBox();
            res.Items.Add(new ComboBoxItem { Content = "Monitor native (fills the screen, ultrawide)", Tag = "native" });
            foreach (var r in new[] { "1280x720", "1600x900", "1920x1080", "1920x1200", "2560x1440", "2560x1600", "3840x2160" }) res.Items.Add(new ComboBoxItem { Content = r, Tag = r });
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
            };
            Row(c, "Resolution", "Monitor native fills any screen (21:9, 32:9) with the HUD fitted to it; a fixed size shows black bars on non-16:9 monitors.", res);
            Choice(c, settings, "display_mode", "Window mode", null, "default|Default", "borderless|Borderless fullscreen", "windowed|Windowed");
            Choice(c, settings, "hdr", "HDR", "Applies at next start.", "default|Default", "off|Off", "on|On");
            var p = Section(body, "Pacing");
            Choice(p, settings, "frame_rate", "Frame rate cap", "The game is built around 30 (30 raw + 2x FG = smooth 60 FPS).", "default|Game default (30)", "20|20", "30|30", "40|40", "60|60");
            Choice(p, settings, "desired_fps", "Desired frame rate", "Companion frame rate target stored alongside the cap.", "default|Default", "30|30", "40|40", "60|60");
            Choice(p, settings, "sync_interval", "Present interval", "Display refreshes per frame when cap is 0.", "default|Default", "1|1", "2|2", "3|3", "4|4");
            Choice(p, settings, "reflex", "Low latency", "Off is faster here: in the city its wait cost ~2 FPS.", "default|Default", "off|Off", "on|On", "boost|Boost");
            var b = Section(body, "Picture & Vibrance");
            Choice(b, settings, "gamma", "Brightness (gamma)", "Game gamma curve (default 15 = 2.4).",
                "default|Default (15)", "0|0", "2|2", "5|5", "8|8", "10|10", "12|12", "15|15", "18|18", "20|20", "22|22", "25|25", "28|28", "30|30");
            Choice(b, launcher, "rtx_dynamic_vibrance", "RTX Dynamic Vibrance (NVIDIA)", "Enables NVIDIA's AI RTX Dynamic Vibrance in the driver profile for dagger.exe (default On on RTX GPUs with NVIDIA App).",
                "default|On (NVIDIA Default)", "1|On", "0|Off");
            SliderRow(b, launcher, "rtx_vibrance_intensity", "RTX Vibrance intensity (%)", "Intensity level for NVIDIA RTX Dynamic Vibrance (0-100%, default 50%).", 0, 100, 5, 50, "0");
            SliderRow(b, launcher, "rtx_vibrance_saturation", "RTX Saturation boost (%)", "Saturation boost for NVIDIA RTX Dynamic Vibrance (0-100%, default 50%).", 0, 100, 5, 50, "0");
            Choice(b, launcher, "vibrance", "In-Game Vibrance (0 FPS)", "Built-in shader vibrance inside the upscaler pass (zero FPS cost). Choose Dynamic for RTX-style adaptive clarity & skin protection without NVIDIA App.",
                "default|Balanced (Default)", "0|Off", "0.15|Subtle", "dynamic:0.45|Dynamic (RTX-Style)", "dynamic:0.70|Dynamic Vivid (RTX-Style)", "0.5|Classic Vivid");
            Choice(b, launcher, "shader_set", "Shader set", "Stable: the most exact shaders (best picture, default). Fast: hand-tuned ones (a few FPS more, less exact foliage, skin and lighting). Changing it compiles pipelines once in the background.", "default|Stable (default)", "fast|Fast");
            Choice(b, launcher, "svgf_engine", "Denoiser engine", "Dedicated G-Buffer SVGF denoiser separates surface textures from noisy RT lighting and shadows (recommended, ~0.7 ms). Ultra Clean maximizes smoothing. NVIDIA Ray Reconstruction uses the AI neural denoiser (heavier GPU load).",
                "default|Dagger SVGF Engine (Recommended)", "strong|Dagger SVGF Ultra Clean", "rr|NVIDIA DLSS Ray Reconstruction (AI)", "0|Off (Basic filter only)");
            Choice(b, launcher, "wheel_stabilize", "Wheel motion stabilizer", "Stabilizes spinning vehicle tire/rim motion vectors to rigid body velocity before SVGF, DLSS, and FSR 3.1 FG to eliminate wheel blur, tearing, and noise in motion.",
                "default|On (Recommended)", "0|Off");
            Choice(b, launcher, "shadow_denoise", "Shadow noise filter", "Temporal reduces flicker in sun shadows. Try Spatial if moving shadows leave trails. Classic uses the previous filter.",
                "default|Temporal (default)", "spatial|Spatial", "classic|Classic", "0|Off");
            Choice(b, launcher, "shadow_glints", "Isolated highlights", "Reduces isolated bright specks before upscaling in Temporal and Spatial modes. Keep original preserves tiny reflections.",
                "default|Reduce (default)", "0|Keep original");
            Choice(b, launcher, "contact_light", "Contact lighting", "For DLSS Super Resolution in HDR. Reduces grain and color speckle in dark shadows and floor reflections. Motion also corrects moving edges after upscaling. Spatial only skips that step.",
                "default|Motion (default)", "spatial|Spatial only", "0|Off");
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
            SliderRow(m, launcher, "card_budget_mb", "VRAM budget (MB)", "The runtime targets the lower of this value and the Windows DXGI budget, with a safety margin. Actual usage can exceed the target.", 3500, BudgetMax(), 100, BudgetDefault(), "0");
            Choice(m, launcher, "compact_vram", "VRAM allocation", "Compact uses smaller geometry blocks and releases idle allocations sooner under pressure. Automatic enables it for budgets below 10 GiB. Applies on restart.",
                "default|Automatic", "1|Compact", "0|Standard");
            Choice(m, launcher, "direct_heap", "Direct VRAM heap (ReBAR)", "Writes the graphics heap directly into CPU-mapped VRAM on Resizable BAR GPUs for higher FPS and fewer copy-queue stalls. Automatically falls back to the copy queue when unsupported.",
                "default|Automatic (On with ReBAR)", "0|Off (Copy queue)");
            var s = Section(body, "Shader cache");
            var row = new WrapPanel { Margin = new Thickness(0, 10, 0, 10) };
            row.Children.Add(Action("Prepare shaders now", PrepareShaders, true));
            row.Children.Add(Action("Setup NVIDIA profile (Admin)", delegate { EnsureNvidiaProfile(true); }, false));
            row.Children.Add(Action("Open cache folder", delegate { OpenFolder(Paths.Cache); }, false));
            s.Children.Add(new TextBlock { Text = "Building every shader and pipeline ahead of time makes loading short. Run it once after an update; it takes about 20 minutes.", Foreground = B("Dim"), FontSize = 12, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 10, 0, 0) });
            s.Children.Add(row);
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
            try { settings.Save(); bindings.Save(); launcher.Save(); }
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
            string compact = launcher.Get("compact_vram", "default");
            if (compact == "0" || compact == "1") psi.EnvironmentVariables["DAGGER_COMPACT_VRAM"] = compact;
            if (launcher.Get("direct_heap", "default") == "0") psi.EnvironmentVariables["DAGGER_HEAP_DIRECT"] = "0";
            string stable = Paths.Replace + "-stable";
            psi.EnvironmentVariables["DAGGER_SHADER_REPLACE"] = (launcher.Get("shader_set", "default") != "fast" && Directory.Exists(stable)) ? stable : Paths.Replace;
            // Smart alias-pool sharing is governed by cardmem::share_pool() (< 10 GiB GPUs on,
            // with Focus RGBA8 & partial cross-format pairs isolated inside poolheap.rs).
            // No "Compiling pipelines" banner in the picture: the launcher shows that work instead.
            psi.EnvironmentVariables["DAGGER_HIDE_PIPELINE_BANNER"] = "1";
            return psi;
        }

        void PrepareShaders()
        {
            SaveAll();
            string title = Path.GetDirectoryName(launcher.Get("title_exe", @"C:\Program Files (x86)\DaggerGame\game_scarlett_master.exe"));
            try
            {
                var psi = BaseInfo("prepare-shaders \"" + title + "\" --pipelines");
                psi.UseShellExecute = false; psi.CreateNoWindow = false;
                Process.Start(psi);
                Status("Preparing shaders in a console window...");
            }
            catch (Exception e) { Status("Could not start: " + e.Message); }
        }

        static string FindFsrDir()
        {
            string exeDir = Path.GetDirectoryName(Paths.Exe);
            string fsrSub = Path.Combine(exeDir, "fsr");
            if (File.Exists(Path.Combine(fsrSub, "amd_fidelityfx_loader_dx12.dll"))) return fsrSub;
            return exeDir;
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
            SaveAll();
            EnsureNvidiaProfile(false);
            CloseGameLog();
            string title = launcher.Get("title_exe", @"C:\Program Files (x86)\DaggerGame\game_scarlett_master.exe");
            string budget = launcher.Get("card_budget_mb", BudgetDefault().ToString(CultureInfo.InvariantCulture));
            var psi = BaseInfo("run \"" + title + "\" --execute --console series-s --card-budget " + budget);
            string resolution = launcher.Get("resolution", "native");
            if (resolution == "native") { psi.EnvironmentVariables["DAGGER_ULTRAWIDE"] = "1"; psi.EnvironmentVariables.Remove("DAGGER_RESOLUTION"); }
            else psi.EnvironmentVariables["DAGGER_RESOLUTION"] = resolution;
            psi.EnvironmentVariables["DAGGER_FSR_PATH"] = FindFsrDir();
            string dlssPreset = launcher.Get("dlss_preset", "default");
            if (dlssPreset == "E" || dlssPreset == "K")
            {
                psi.EnvironmentVariables["DAGGER_DLSS_PRESET"] = dlssPreset;
            }
            else
            {
                // Auto matches the runtime default: Preset K (Transformer) on all RTX cards
                // for crisp thin wall lines, clean hair/foliage, and noise-free shadow penumbrae.
                psi.EnvironmentVariables["DAGGER_DLSS_PRESET"] = "K";
            }
            string rtxVib = launcher.Get("rtx_dynamic_vibrance", "default");
            psi.EnvironmentVariables["DAGGER_RTX_VIBRANCE"] = rtxVib == "0" ? "0" : "1";
            psi.EnvironmentVariables["DAGGER_RTX_VIBRANCE_INTENSITY"] = launcher.Get("rtx_vibrance_intensity", "50");
            psi.EnvironmentVariables["DAGGER_RTX_VIBRANCE_SATURATION"] = launcher.Get("rtx_vibrance_saturation", "50");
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
                    psi.EnvironmentVariables["DAGGER_HITCH_MS"] = "45";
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
  <SolidColorBrush x:Key='Chip' Color='#22FFFFFF'/>
  <SolidColorBrush x:Key='Line' Color='#232733'/>
  <SolidColorBrush x:Key='Text' Color='#ECEEF3'/>
  <SolidColorBrush x:Key='Dim' Color='#8A91A2'/>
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
          <Border x:Name='bd' Background='Transparent' Margin='14,2,14,2' CornerRadius='8' Padding='14,10'>
            <StackPanel Orientation='Horizontal'>
              <Border x:Name='bar' Width='3' Height='18' CornerRadius='2' Background='{StaticResource Accent}' Margin='-14,0,11,0' Opacity='0'/>
              <TextBlock Text='{TemplateBinding Tag}' FontFamily='Segoe MDL2 Assets' FontSize='15' VerticalAlignment='Center' Margin='0,0,14,0'/>
              <ContentPresenter VerticalAlignment='Center' TextBlock.FontSize='14'/>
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
                    <TextBlock Text='&#xE70D;' FontFamily='Segoe MDL2 Assets' FontSize='10' Foreground='{StaticResource Dim}' HorizontalAlignment='Right' VerticalAlignment='Center' Margin='0,0,12,0'/>
                  </Border>
                  <ControlTemplate.Triggers>
                    <Trigger Property='IsMouseOver' Value='True'><Setter TargetName='bd' Property='BorderBrush' Value='#3A4050'/></Trigger>
                  </ControlTemplate.Triggers>
                </ControlTemplate>
              </ToggleButton.Template>
            </ToggleButton>
            <ContentPresenter IsHitTestVisible='False' Content='{TemplateBinding SelectionBoxItem}' Margin='12,0,30,0' VerticalAlignment='Center' TextBlock.FontSize='13'/>
            <Popup IsOpen='{TemplateBinding IsDropDownOpen}' Placement='Bottom' AllowsTransparency='True' Focusable='False' PopupAnimation='Fade'>
              <Border Background='#1A1D27' BorderBrush='{StaticResource Line}' BorderThickness='1' CornerRadius='8' Padding='4' Margin='0,4,0,0' MinWidth='{Binding ActualWidth, RelativeSource={RelativeSource TemplatedParent}}' MaxHeight='320'>
                <ScrollViewer><ItemsPresenter/></ScrollViewer>
              </Border>
            </Popup>
          </Grid>
        </ControlTemplate>
      </Setter.Value>
    </Setter>
  </Style>

  <Style TargetType='Slider'>
    <Setter Property='Template'>
      <Setter.Value>
        <ControlTemplate TargetType='Slider'>
          <Grid Height='22'>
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
