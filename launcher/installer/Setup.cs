// GTA Vi (DaggerPort) setup: installs the launcher and the runtime beside the
// user's game, configures the launcher, makes shortcuts and an Apps & features
// entry. "Setup.exe /uninstall <dir>" removes it again.
using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.IO.Compression;
using System.Reflection;
using System.Text;
using System.Threading;
using System.Windows.Forms;
using Microsoft.Win32;

static class Setup
{
    const string AppName = "GTA Vi";
    const string Version = "2.4";
    const string TitleExe = "game_scarlett_master.exe";
    const string UninstallKey = @"Software\Microsoft\Windows\CurrentVersion\Uninstall\DaggerPort-GTAVi";
    static readonly Color Bg = Color.FromArgb(14, 10, 22), Card = Color.FromArgb(26, 20, 38), Fg = Color.FromArgb(236, 238, 243),
        Dim = Color.FromArgb(150, 145, 170), Accent = Color.FromArgb(255, 63, 164), Accent2 = Color.FromArgb(139, 43, 226);

    [STAThread]
    static int Main(string[] args)
    {
        Application.EnableVisualStyles();
        if (args.Length >= 2 && args[0].Equals("/uninstall", StringComparison.OrdinalIgnoreCase))
            return Uninstall(args[1]);
        Application.Run(new SetupForm());
        return 0;
    }

    // ------------------------------------------------------------ install
    internal static void Install(string gameExe, string dir, bool copySaves, Action<int, string> progress)
    {
        Directory.CreateDirectory(dir);
        progress(2, "Unpacking files...");
        using (var payload = Assembly.GetExecutingAssembly().GetManifestResourceStream("payload.zip"))
        using (var zip = new ZipArchive(payload, ZipArchiveMode.Read))
        {
            int n = 0, total = zip.Entries.Count;
            foreach (var e in zip.Entries)
            {
                n++;
                string rel = e.FullName.Replace('/', '\\');
                // Strip optional top-level staging prefix ("GTA-Vi-v1\" or "GTA-Vi-v2\") if present.
                if (rel.StartsWith("GTA-Vi-v", StringComparison.OrdinalIgnoreCase))
                {
                    int cut = rel.IndexOf('\\');
                    if (cut < 0) continue;
                    rel = rel.Substring(cut + 1);
                }
                rel = rel.TrimStart('\\');
                if (rel.Length == 0) continue;
                string to = Path.GetFullPath(Path.Combine(dir, rel));
                if (!to.StartsWith(Path.GetFullPath(dir), StringComparison.OrdinalIgnoreCase)) continue;
                if (rel.EndsWith("\\")) { Directory.CreateDirectory(to); continue; }
                Directory.CreateDirectory(Path.GetDirectoryName(to));
                // Preserve existing user bindings/settings if upgrading an existing install.
                bool preserveExisting =
                    rel.EndsWith("bindings.ini", StringComparison.OrdinalIgnoreCase)
                    || rel.EndsWith("uw-options.ini", StringComparison.OrdinalIgnoreCase);
                if (!preserveExisting || !File.Exists(to))
                    e.ExtractToFile(to, true);
                progress(2 + 80 * n / Math.Max(1, total), "Unpacking " + rel);
            }
        }
        // Saves and settings of an earlier install.
        if (copySaves)
        {
            string old = FindOldData();
            if (old != null && !PathsEqual(old, Path.Combine(dir, "rs-data")))
            {
                progress(85, "Copying your saves and settings...");
                CopyDir(old, Path.Combine(dir, "rs-data"));
            }
        }
        progress(90, "Configuring the launcher...");
        string ini = Path.Combine(dir, "dagger-launcher.ini");
        var sb = new StringBuilder();
        if (File.Exists(ini))
            foreach (var line in File.ReadAllLines(ini))
                if (!line.TrimStart().StartsWith("title_exe", StringComparison.OrdinalIgnoreCase)) sb.AppendLine(line);
        if (sb.Length == 0) sb.AppendLine("[launcher]");
        sb.AppendLine("title_exe = " + gameExe);
        File.WriteAllText(ini, sb.ToString(), new UTF8Encoding(false));
        // Ensure nvngx_dlss*.dll are also available right beside dagger.exe (root) without duplicating them in payload.zip.
        string dlssDir = Path.Combine(dir, "dlss");
        if (Directory.Exists(dlssDir))
        {
            foreach (var dll in new[] { "nvngx_dlss.dll", "nvngx_dlssd.dll" })
            {
                string src = Path.Combine(dlssDir, dll);
                string dst = Path.Combine(dir, dll);
                if (File.Exists(src) && !File.Exists(dst))
                    try { File.Copy(src, dst, true); } catch { }
            }
        }
        // Apply NVIDIA driver profile defaults (shader heap, max performance, RTX Dynamic Vibrance) if NVIDIA GPU present.
        string daggerExe = Path.Combine(dir, "dagger-rs", "target", "release", "dagger.exe");
        if (!File.Exists(daggerExe)) daggerExe = Path.Combine(dir, "dagger.exe");
        if (File.Exists(daggerExe))
        {
            progress(92, "Configuring NVIDIA driver profile...");
            try
            {
                var p = Process.Start(new ProcessStartInfo(daggerExe, "nvprofile")
                {
                    UseShellExecute = false,
                    CreateNoWindow = true,
                    WorkingDirectory = Path.GetDirectoryName(daggerExe)
                });
                if (p != null) p.WaitForExit(8000);
            }
            catch { }
        }
        // This setup, kept for uninstalling.
        string setupCopy = Path.Combine(dir, "Uninstall.exe");
        try { File.Copy(Assembly.GetExecutingAssembly().Location, setupCopy, true); } catch { }
        progress(94, "Making shortcuts...");
        string launcher = Path.Combine(dir, AppName + ".exe");
        if (!File.Exists(launcher))
        {
            string alt = Path.Combine(dir, "DaggerLauncher.exe");
            if (File.Exists(alt)) launcher = alt;
        }
        Shortcut(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory), AppName + ".lnk"), launcher, dir);
        string menu = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Programs), AppName);
        Directory.CreateDirectory(menu);
        Shortcut(Path.Combine(menu, AppName + ".lnk"), launcher, dir);
        progress(97, "Registering with Windows...");
        using (var k = Registry.CurrentUser.CreateSubKey(UninstallKey))
        {
            k.SetValue("DisplayName", AppName + " (DaggerPort)");
            k.SetValue("DisplayVersion", Version);
            k.SetValue("Publisher", "DaggerPort");
            k.SetValue("DisplayIcon", launcher);
            k.SetValue("InstallLocation", dir);
            k.SetValue("UninstallString", "\"" + setupCopy + "\" /uninstall \"" + dir + "\"");
            k.SetValue("NoModify", 1, RegistryValueKind.DWord);
            k.SetValue("NoRepair", 1, RegistryValueKind.DWord);
            k.SetValue("EstimatedSize", (int)(DirSize(dir) / 1024), RegistryValueKind.DWord);
        }
        progress(100, "Done.");
    }

    static string FindOldData()
    {
        try
        {
            using (var k = Registry.CurrentUser.OpenSubKey(UninstallKey))
            {
                string prev = k != null ? k.GetValue("InstallLocation") as string : null;
                if (!string.IsNullOrEmpty(prev))
                {
                    string data = Path.Combine(prev, "rs-data");
                    if (Directory.Exists(data)) return data;
                }
            }
        }
        catch { }
        return null;
    }

    static bool PathsEqual(string a, string b)
    {
        return string.Equals(Path.GetFullPath(a).TrimEnd('\\'), Path.GetFullPath(b).TrimEnd('\\'), StringComparison.OrdinalIgnoreCase);
    }

    static void CopyDir(string from, string to)
    {
        Directory.CreateDirectory(to);
        foreach (var f in Directory.GetFiles(from)) File.Copy(f, Path.Combine(to, Path.GetFileName(f)), true);
        foreach (var d in Directory.GetDirectories(from)) CopyDir(d, Path.Combine(to, Path.GetFileName(d)));
    }

    static long DirSize(string d)
    {
        long n = 0;
        try { foreach (var f in Directory.GetFiles(d, "*", SearchOption.AllDirectories)) n += new FileInfo(f).Length; } catch { }
        return n;
    }

    static void Shortcut(string lnk, string target, string workDir)
    {
        Type t = Type.GetTypeFromProgID("WScript.Shell");
        object shell = Activator.CreateInstance(t);
        object sc = t.InvokeMember("CreateShortcut", BindingFlags.InvokeMethod, null, shell, new object[] { lnk });
        Type st = sc.GetType();
        st.InvokeMember("TargetPath", BindingFlags.SetProperty, null, sc, new object[] { target });
        st.InvokeMember("WorkingDirectory", BindingFlags.SetProperty, null, sc, new object[] { workDir });
        st.InvokeMember("IconLocation", BindingFlags.SetProperty, null, sc, new object[] { target + ",0" });
        st.InvokeMember("Description", BindingFlags.SetProperty, null, sc, new object[] { AppName });
        st.InvokeMember("Save", BindingFlags.InvokeMethod, null, sc, null);
    }

    // ------------------------------------------------------------ uninstall
    static int Uninstall(string dir)
    {
        if (MessageBox.Show("Remove " + AppName + " (DaggerPort) from\n" + dir + " ?\n\nYour game files are not touched. Saves in that folder are removed too.",
                AppName + " - Uninstall", MessageBoxButtons.YesNo, MessageBoxIcon.Question) != DialogResult.Yes)
            return 1;
        try { File.Delete(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory), AppName + ".lnk")); } catch { }
        try { Directory.Delete(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Programs), AppName), true); } catch { }
        try { Registry.CurrentUser.DeleteSubKeyTree(UninstallKey, false); } catch { }
        // Only what setup put there (never the game's own files).
        foreach (var name in new[] { "dagger-rs", "rs-data", "rs-cache", "logs", "D3D12", "dlss", "fsr", "streamline", "mfg", "ultrawide", "shader-replace" })
            try { Directory.Delete(Path.Combine(dir, name), true); } catch { }
        foreach (var name in new[] { AppName + ".exe", "DaggerLauncher.exe", "dagger.exe", "dagger-launcher.ini", "bindings.ini", "nvngx_dlss.dll", "nvngx_dlssd.dll" })
            try { File.Delete(Path.Combine(dir, name)); } catch { }
        // This program cannot delete itself while running: a short command does it after.
        string me = Path.Combine(dir, "Uninstall.exe");
        try
        {
            Process.Start(new ProcessStartInfo("cmd.exe", "/c ping 127.0.0.1 -n 3 > nul & del /q \"" + me + "\"")
            { CreateNoWindow = true, UseShellExecute = false });
        }
        catch { }
        MessageBox.Show(AppName + " was removed.", AppName, MessageBoxButtons.OK, MessageBoxIcon.Information);
        return 0;
    }

    // ------------------------------------------------------------ window
    sealed class SetupForm : Form
    {
        readonly TextBox gameBox = new TextBox(), dirBox = new TextBox();
        readonly CheckBox saves = new CheckBox();
        readonly ProgressBar bar = new ProgressBar();
        readonly Label status = new Label();
        readonly Button install = new Button(), browseGame = new Button(), browseDir = new Button();

        public SetupForm()
        {
            Text = AppName + " Setup";
            ClientSize = new Size(640, 420);
            FormBorderStyle = FormBorderStyle.FixedSingle;
            MaximizeBox = false;
            StartPosition = FormStartPosition.CenterScreen;
            BackColor = Bg; ForeColor = Fg;
            Font = new Font("Segoe UI", 9.5f);
            try { Icon = Icon.ExtractAssociatedIcon(Assembly.GetExecutingAssembly().Location); } catch { }

            var head = new Panel { Bounds = new Rectangle(0, 0, 640, 110) };
            head.Paint += (s, e) =>
            {
                using (var br = new System.Drawing.Drawing2D.LinearGradientBrush(head.ClientRectangle, Color.FromArgb(60, 16, 60), Bg, 90f))
                    e.Graphics.FillRectangle(br, head.ClientRectangle);
                using (var br = new System.Drawing.Drawing2D.LinearGradientBrush(new Rectangle(0, 106, 640, 4), Accent, Accent2, 0f))
                    e.Graphics.FillRectangle(br, 0, 106, 640, 4);
                e.Graphics.TextRenderingHint = System.Drawing.Text.TextRenderingHint.AntiAlias;
                using (var f = new Font("Segoe UI Black", 30f)) e.Graphics.DrawString(AppName, f, Brushes.White, 26, 14);
                using (var f = new Font("Segoe UI", 9f, FontStyle.Bold)) using (var b = new SolidBrush(Accent))
                    e.Graphics.DrawString("DAGGERPORT  ·  VERSION " + Version + "  ·  SETUP", f, b, 30, 74);
            };
            Controls.Add(head);

            AddLabel("Choose the folder where the game is installed", 150);
            Field(gameBox, browseGame, 176, PickGame);
            gameBox.ReadOnly = true;
            saves.Checked = false;
            bar.Bounds = new Rectangle(28, 300, 584, 10);
            Controls.Add(bar);
            status.Bounds = new Rectangle(28, 316, 584, 40);
            status.ForeColor = Dim;
            status.Text = "Choose the game folder to start. " + AppName + " is installed into it and a desktop shortcut is made.";
            Controls.Add(status);
            install.Text = "INSTALL";
            install.Bounds = new Rectangle(472, 362, 140, 40);
            install.FlatStyle = FlatStyle.Flat;
            install.FlatAppearance.BorderSize = 0;
            install.BackColor = Accent; install.ForeColor = Color.White;
            install.Font = new Font("Segoe UI", 11f, FontStyle.Bold);
            install.Click += (s, e) => DoInstall();
            Controls.Add(install);

            gameBox.Text = @"C:\Program Files (x86)";
        }

        void AddLabel(string text, int y)
        {
            Controls.Add(new Label { Text = text, Bounds = new Rectangle(28, y, 584, 20), ForeColor = Dim });
        }

        void Field(TextBox box, Button browse, int y, Action pick)
        {
            box.Bounds = new Rectangle(28, y, 480, 26);
            box.BackColor = Card; box.ForeColor = Fg; box.BorderStyle = BorderStyle.FixedSingle;
            Controls.Add(box);
            browse.Text = "Browse...";
            browse.Bounds = new Rectangle(516, y - 1, 96, 28);
            browse.FlatStyle = FlatStyle.Flat;
            browse.FlatAppearance.BorderColor = Accent2;
            browse.BackColor = Card; browse.ForeColor = Fg;
            browse.Click += (s, e) => pick();
            Controls.Add(browse);
        }

        void PickGame()
        {
            using (var d = new FolderBrowserDialog { Description = "Pick the folder that has " + TitleExe, SelectedPath = gameBox.Text })
                if (d.ShowDialog(this) == DialogResult.OK) SetGame(d.SelectedPath);
        }

        void SetGame(string folder)
        {
            string exe = Path.Combine(folder, TitleExe);
            if (!File.Exists(exe))
            {
                // One level down is fine too.
                try
                {
                    foreach (var sub in Directory.GetDirectories(folder))
                        if (File.Exists(Path.Combine(sub, TitleExe))) { exe = Path.Combine(sub, TitleExe); folder = sub; break; }
                }
                catch { }
            }
            if (!File.Exists(exe))
            {
                status.ForeColor = Accent;
                status.Text = TitleExe + " is not in that folder.";
                gameExe = null;
                gameBox.Text = "";
                MessageBox.Show(this, "The game was not found in:\n" + folder + "\n\nChoose the folder that has " + TitleExe + ".",
                    AppName + " Setup", MessageBoxButtons.OK, MessageBoxIcon.Error);
                return;
            }
            gameExe = exe;
            gameBox.Text = folder;
            dirBox.Text = folder;
            status.ForeColor = Dim;
            status.Text = "Game found. Press Install.";
        }

        void PickDir()
        {
            using (var d = new FolderBrowserDialog { Description = "Pick where to install " + AppName })
                if (d.ShowDialog(this) == DialogResult.OK) dirBox.Text = Path.Combine(d.SelectedPath, "DaggerPort");
        }

        string installed;
        string gameExe;

        void DoInstall()
        {
            if (installed != null)
            {
                try { Process.Start(new ProcessStartInfo(Path.Combine(installed, AppName + ".exe")) { WorkingDirectory = installed }); } catch { }
                Close();
                return;
            }
            string game = gameExe ?? "", dir = dirBox.Text.Trim();
            if (!File.Exists(game) || dir.Length == 0) { status.ForeColor = Accent; status.Text = "Choose the game folder first."; return; }
            install.Enabled = browseGame.Enabled = false;
            bool copy = saves.Checked;
            var worker = new Thread(() =>
            {
                try
                {
                    Install(game, dir, copy, (p, t) => BeginInvoke((Action)(() => { bar.Value = Math.Min(100, p); status.Text = t; })));
                    BeginInvoke((Action)(() =>
                    {
                        status.ForeColor = Fg;
                        status.Text = "Installed to " + dir + ". Start it from the GTA Vi shortcut on your desktop.";
                        installed = dir;
                        install.Text = "PLAY";
                        install.Enabled = true;
                    }));
                }
                catch (Exception ex)
                {
                    BeginInvoke((Action)(() =>
                    {
                        status.ForeColor = Accent;
                        status.Text = "Setup failed: " + ex.Message;
                        install.Enabled = browseGame.Enabled = true;
                    }));
                }
            }) { IsBackground = true };
            worker.Start();
        }
    }
}
