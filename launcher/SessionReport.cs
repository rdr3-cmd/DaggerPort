using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.IO.Compression;
using System.Linq;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;

namespace Dagger.Launcher
{
    // One instance per process. A late stderr callback must never end up in
    // the next game's report, even when both games exit in the same second.
    sealed class SessionReport
    {
        public static string Root { get { return Path.Combine(Paths.Logs, "diagnostics"); } }
        public readonly string Folder;
        public volatile bool Finished;
        public volatile string WriteError;
        public int ExitCode;
        readonly object gate = new object();
        readonly Queue<string> tail = new Queue<string>();
        readonly Dictionary<string, int> categories = new Dictionary<string, int>();
        readonly DateTime started = DateTime.UtcNow;
        readonly Rolling runtime, issues, metrics;
        readonly string summary;
        static readonly Encoding Utf8 = new UTF8Encoding(false);
        static readonly Regex Ansi = new Regex(@"\x1B\[[0-9;]*m", RegexOptions.Compiled);
        int errors, warnings, marks, hitches, afterMark;
        bool removed, panic, closed;
        long sequence;
        string firstFailure, lastMemory, lastShadow, lastContact, lastInterpolation;
        // The runtime reports window averages. Never treat these as individual frames.
        readonly Queue<double> recentFrameMs = new Queue<double>();
        static readonly Regex FrameMs = new Regex(@"dagger_gpu::host:\s+[0-9.]+ fps, ([0-9.]+) ms/frame");

        // Keep the newest two segments per stream. Rotation never touches
        // another run, and the final summary and screenshots are independent.
        sealed class Rolling : IDisposable
        {
            readonly string file;
            readonly long limit;
            StreamWriter writer;
            public Rolling(string folder, string name, int mb)
            {
                file = Path.Combine(folder, name);
                limit = mb * 1024L * 1024L;
            }
            public void Put(string line, bool flush)
            {
                if (writer != null && writer.BaseStream.Position >= limit)
                {
                    Dispose();
                    File.Copy(file, file + ".previous", true);
                }
                if (writer == null) writer = new StreamWriter(file, false, Utf8, 16384);
                writer.WriteLine(line);
                if (flush) writer.Flush();
            }
            public void Dispose()
            {
                var w = writer;
                writer = null;
                if (w != null) w.Dispose();
            }
        }

        public SessionReport(ProcessStartInfo psi, IniFile settings, string resolution, string budget, bool validation)
        {
            Folder = Path.Combine(Root, started.ToString("yyyyMMdd-HHmmss-fff", CultureInfo.InvariantCulture)
                + "-" + Guid.NewGuid().ToString("N").Substring(0, 6));
            string caps = Path.Combine(Folder, "captures");
            Directory.CreateDirectory(caps);
            var env = psi.EnvironmentVariables;
            env["DAGGER_CAPTURE"] = caps;
            env["DAGGER_LOG_FULL"] = "1";
            env["DAGGER_LOG"] = "info";
            env["DAGGER_MEM_LOG"] = "1";
            env["DAGGER_DLSS_LOG"] = "1";
            env["DAGGER_D3D12_DRED"] = "1";
            env["RUST_BACKTRACE"] = "1";
            if (validation) env["DAGGER_D3D12_DEBUG"] = "1";
            runtime = new Rolling(Folder, "runtime.log", 32);
            issues = new Rolling(Folder, "events.log", 8);
            metrics = new Rolling(Folder, "performance.log", 8);
            summary = Path.Combine(Folder, "summary.txt");
            var info = new StringBuilder();
            info.AppendLine("Dagger diagnostic report   " + started.ToString("O"));
            info.AppendLine("Mode = " + (validation ? "Full with D3D12 validation requested" : "Full"));
            info.AppendLine("Detailed GPU timings = " + (String.IsNullOrEmpty(env["DAGGER_CARD_TIMES"])
                || env["DAGGER_CARD_TIMES"] == "0" ? "Off" : "On"));
            info.AppendLine("Runtime build UTC = " + File.GetLastWriteTimeUtc(Paths.Exe).ToString("O"));
            info.AppendLine("Logical CPUs = " + Environment.ProcessorCount);
            string gpu;
            long memory;
            MainWindow.ReadGpu(out gpu, out memory);
            info.AppendLine("Launcher detected adapter = " + gpu + "   Dedicated MB = " + memory);
            info.AppendLine("Resolution = " + resolution + "   Card budget MB = " + budget);
            info.AppendLine("Runtime lines use UTC and a shared sequence number across stdout and stderr.");
            info.AppendLine("F7 requests three nearby frames. Image statistics are clues, not confirmed defects.");
            info.AppendLine("Full paths and game images may be present. Review before sharing.");
            info.AppendLine("If the report ends without an exit record, collection was interrupted.");
            File.WriteAllText(summary, info.ToString(), Utf8);
            var config = new StringBuilder();
            foreach (var kv in settings.Pairs()) config.AppendLine(kv.Key + " = " + kv.Value);
            foreach (var key in new[] { "DAGGER_COMPACT_VRAM", "DAGGER_HEAP_DIRECT", "DAGGER_DLSS_PRESET",
                "DAGGER_SVGF", "DAGGER_WHEEL_STABILIZE", "DAGGER_SHADOW_DENOISE", "DAGGER_SHADOW_GLINTS",
                "DAGGER_CONTACT_LIGHT", "DAGGER_FG_GUARD",
                "DAGGER_CARD_TIMES", "DAGGER_D3D12_DEBUG", "DAGGER_D3D12_DRED", "DAGGER_HITCH_MS",
                "DAGGER_VIBRANCE", "DAGGER_RTX_VIBRANCE", "DAGGER_DYNAMIC_VIBRANCE" })
                config.AppendLine(key + " = " + (env[key] ?? "default"));
            config.AppendLine("Shader set = " + Path.GetFileName(env["DAGGER_SHADER_REPLACE"]));
            File.WriteAllText(Path.Combine(Folder, "settings.txt"), config.ToString(), Utf8);
        }

        static bool Has(string line, string term)
        {
            return line.IndexOf(term, StringComparison.OrdinalIgnoreCase) >= 0;
        }

        static string Category(string line)
        {
            if (Has(line, "D3D12") || Has(line, "DXGI") || Has(line, "device removed")) return "GPU device";
            if (Has(line, "texture") || Has(line, "heap") || Has(line, "memory") || Has(line, "paging")) return "Memory / streaming";
            if (Has(line, "dagger_gpu") || Has(line, "shader") || Has(line, "DLSS") || Has(line, "frame generation")) return "Rendering";
            if (Has(line, "gameinput") || Has(line, "controller")) return "Input";
            if (Has(line, "audio") || Has(line, "xma") || Has(line, "sound")) return "Audio";
            if (Has(line, "file") || Has(line, "storage") || Has(line, "disk")) return "Files / storage";
            return "Runtime / other";
        }

        static bool Linked(string path)
        {
            return (File.GetAttributes(path) & FileAttributes.ReparsePoint) != 0;
        }

        // Export only files created by the reporter. Never include a user's
        // unrelated files, junction targets, dumps or save folders.
        public static void Export(string from, string zip)
        {
            if (Linked(from)) throw new IOException("Report folder is a link.");
            using (var archive = ZipFile.Open(zip, ZipArchiveMode.Create))
            {
                foreach (string name in new[] { "summary.txt", "settings.txt", "last-lines.txt", "runtime.log",
                    "runtime.log.previous", "events.log", "events.log.previous", "performance.log", "performance.log.previous" })
                {
                    string path = Path.Combine(from, name);
                    if (File.Exists(path) && !Linked(path))
                        archive.CreateEntryFromFile(path, name, CompressionLevel.Fastest);
                }
                string caps = Path.Combine(from, "captures");
                if (!Directory.Exists(caps) || Linked(caps)) return;
                foreach (string png in Directory.EnumerateFiles(caps, "frame-*.png"))
                {
                    string name = Path.GetFileName(png);
                    if (!Linked(png) && Regex.IsMatch(name, @"^frame-\d+\.png$"))
                        archive.CreateEntryFromFile(png, "captures/" + name, CompressionLevel.NoCompression);
                }
            }
        }

        void Record(string source, string data)
        {
            if (data == null) return;
            lock (gate)
            {
                if (closed) return;
                try
                {
                    string s = Ansi.Replace(data, "");
                    bool mark = Has(s, "USER MARK (F7)");
                    bool photo = Has(s, "F7 capture") || Has(s, "F7 picture") || Has(s, "capture: picture not saved");
                    bool hitch = Has(s, "hitch: frame interval");
                    bool lost = Has(s, "0x887A0005") || Has(s, "GPU device removed") || Has(s, "DXGI_ERROR_DEVICE_");
                    bool fatal = Has(s, "panicked at") || Has(s, "fatal runtime error") || Has(s, "unhandled exception");
                    // A warning can include "os error 126" in the message body.
                    bool error = lost || fatal || s.IndexOf(" ERROR ", StringComparison.Ordinal) >= 0
                        || s.StartsWith("ERROR ", StringComparison.Ordinal) || Has(s, "host GPU failure")
                        || Has(s, "page fault at") || Has(s, "access violation")
                        || (Has(s, "D3D12 debug layer") && (Has(s, "severity=0") || Has(s, "severity=1")));
                    bool warn = Has(s, " WARN ") || Has(s, "left null") || Has(s, "D3D12 debug layer")
                        || Has(s, "not supported") || Has(s, "fallback") || Has(s, "failed to")
                        || Has(s, "frame generation by DLSS not there") || Has(s, "not loaded from");
                    bool memory = Has(s, "card memory summary");
                    bool shadow = Has(s, "shadow mask smoothing: recorded");
                    bool contact = Has(s, "contact lighting");
                    bool interpolation = Has(s, "FSR interpolation guard:");
                    bool frameSample = Has(s, "ms/frame");
                    if (frameSample)
                    {
                        Match m = FrameMs.Match(s);
                        double ms;
                        if (m.Success && Double.TryParse(m.Groups[1].Value, NumberStyles.AllowDecimalPoint,
                            CultureInfo.InvariantCulture, out ms) && ms > 0)
                        {
                            if (recentFrameMs.Count == 12) recentFrameMs.Dequeue();
                            recentFrameMs.Enqueue(ms);
                        }
                    }
                    bool perf = memory || hitch || shadow || contact || interpolation || Has(s, "streaming pressure") || frameSample
                        || Has(s, "the card's time by what ran") || Has(s, "host memory") || source == "process";
                    string line = DateTime.UtcNow.ToString("O") + " #" + (++sequence) + " " + source + " " + s;
                    if (mark) marks++;
                    if (hitch) hitches++;
                    if (error) errors++;
                    else if (warn && !mark && !hitch) warnings++;
                    if ((warn || error) && !mark && !hitch)
                    {
                        string category = Category(s);
                        int count;
                        categories.TryGetValue(category, out count);
                        categories[category] = count + 1;
                    }
                    if (memory) lastMemory = line;
                    if (shadow) lastShadow = line;
                    if (contact) lastContact = line;
                    if (interpolation) lastInterpolation = line;
                    removed |= lost;
                    panic |= fatal;
                    bool first = error && firstFailure == null;
                    if (first) firstFailure = line;
                    // Keep the end of the run and the lines that immediately
                    // preceded a mark or the first failure, including untagged output.
                    bool context = mark || first;
                    string excerpt = line.Length > 4096 ? line.Substring(0, 4096) + " [...]" : line;
                    if (WriteError == null)
                    {
                        runtime.Put(line, error || mark || photo || source == "process");
                        if (context)
                        {
                            issues.Put("--- preceding context ---", false);
                            foreach (string previous in tail) issues.Put(previous, false);
                            afterMark = 16;
                        }
                        if (error || warn || photo || mark || hitch || afterMark > 0)
                            issues.Put(line, true);
                        if (perf || mark || photo) metrics.Put(line, true);
                    }
                    if (afterMark > 0) afterMark--;
                    if (tail.Count >= 64) tail.Dequeue();
                    tail.Enqueue(excerpt);
                }
                catch (Exception ex) { WriteError = ex.Message; } // Always drain both pipes.
            }
        }

        public void Sample(Process process)
        {
            try
            {
                process.Refresh();
                Record("process", "pid=" + process.Id + " working_set_mb=" + (process.WorkingSet64 >> 20)
                    + " private_mb=" + (process.PrivateMemorySize64 >> 20) + " cpu_ms="
                    + (long)process.TotalProcessorTime.TotalMilliseconds + " handles=" + process.HandleCount);
            }
            catch (Exception) { } // The process may exit during a sample.
        }

        public Process Start(ProcessStartInfo psi)
        {
            var child = new Process { StartInfo = psi };
            child.OutputDataReceived += delegate(object s, DataReceivedEventArgs e) { Record("out", e.Data); };
            child.ErrorDataReceived += delegate(object s, DataReceivedEventArgs e) { Record("err", e.Data); };
            try
            {
                if (!child.Start()) throw new InvalidOperationException("The runtime did not start.");
                child.BeginOutputReadLine();
                child.BeginErrorReadLine();
            }
            catch (Exception ex)
            {
                Finish(-1, "Launch or log attachment failed. " + ex.Message);
                throw;
            }
            // WaitForExit without a timeout drains both asynchronous readers.
            // A foreground worker keeps the log alive if the window closes first.
            var monitor = new Thread(new ThreadStart(delegate {
                try
                {
                    child.WaitForExit();
                    Finish(child.ExitCode, null);
                }
                catch (Exception ex) { Finish(-1, "Exit monitor failed. " + ex.Message); }
            }));
            monitor.Name = "Dagger report";
            monitor.Start();
            return child;
        }

        void Finish(int code, string failure)
        {
            lock (gate)
            {
                if (closed) return;
                closed = true;
                ExitCode = code;
                foreach (var stream in new[] { runtime, issues, metrics })
                    try { stream.Dispose(); } catch (Exception ex) { WriteError = ex.Message; }
                try
                {
                    var end = new StringBuilder();
                    end.AppendLine("Exit UTC = " + DateTime.UtcNow.ToString("O"));
                    end.AppendLine("Exit code = " + code + " (0x" + code.ToString("X8") + ")");
                    if (code != 0 && failure == null && !removed && !panic)
                        end.AppendLine("Nonzero exit without a confirmed GPU loss or panic. Check the last lines for cancellation or a native exception.");
                    end.AppendLine("GPU device loss reported = " + removed + "   Panic or fatal exception reported = " + panic);
                    end.AppendLine("Error lines = " + errors + "   Warning or fallback lines = " + warnings
                        + "   Hitches = " + hitches + "   F7 marks = " + marks);
                    foreach (var group in categories.OrderByDescending(kv => kv.Value))
                        end.AppendLine("  " + group.Key + "   " + group.Value + " matching lines");
                    end.AppendLine("PNG files at exit = " + Directory.GetFiles(Path.Combine(Folder, "captures"), "frame-*.png").Length);
                    if (failure != null) end.AppendLine(failure);
                    if (WriteError != null) end.AppendLine("Logging incomplete. " + WriteError);
                    if (recentFrameMs.Count != 0)
                    {
                        var samples = recentFrameMs.OrderBy(v => v).ToArray();
                        int n = samples.Length;
                        double median = (samples[(n - 1) / 2] + samples[n / 2]) * 0.5;
                        end.AppendLine(String.Format(CultureInfo.InvariantCulture,
                            "Last {0} render windows (averages)   Median {1:F2} ms/frame   At or below 50 ms (20 FPS) {2}/{0}   At or below 40 ms (25 FPS) {3}/{0}",
                            n, median, samples.Count(v => v <= 50.0), samples.Count(v => v <= 40.0)));
                    }
                    if (lastMemory != null) end.AppendLine("Last VRAM sample   " + lastMemory);
                    if (lastShadow != null) end.AppendLine("Last shadow sample " + lastShadow);
                    if (lastContact != null) end.AppendLine("Contact lighting   " + lastContact);
                    if (lastInterpolation != null) end.AppendLine("FSR interpolation  " + lastInterpolation);
                    if (firstFailure != null) end.AppendLine("First error line   " + firstFailure);
                    File.AppendAllText(summary, end.ToString(), Utf8);
                    File.WriteAllLines(Path.Combine(Folder, "last-lines.txt"), tail.ToArray(), Utf8);
                }
                catch (Exception ex) { WriteError = ex.Message; }
                finally { Finished = true; }
            }
        }
    }
}
