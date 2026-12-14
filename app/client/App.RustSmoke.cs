// SPDX-License-Identifier: GPL-2.0-only
#if DEBUG
using System.IO;
using System.Windows;

namespace NekoDrop;

public sealed partial class App
{
    // Invoked only from the isolated directory assembled by `nekodrop-xtask test-rust-transports`.
    static int RunDesktopSmoke(string mode)
    {
        var root = AppContext.BaseDirectory;
        if (!File.Exists(Path.Combine(root, "fixture.rs")) ||
            !Path.TrimEndingDirectorySeparator(root).Equals(Environment.GetEnvironmentVariable("LOCALAPPDATA"), StringComparison.OrdinalIgnoreCase))
            return 2;
        var engine = Path.Combine(root, "nekodrop-engine.exe");
        var cli = File.Exists(engine) ? engine : Path.Combine(root, "nekodrop-cli.exe");
        using var desktop = File.Exists(cli) ? RustDesktop.Open(Console.Error.WriteLine, cli) : null;
        if (mode != "missing-cli" && desktop is null) return 3;
        if (mode == "missing-cli" && desktop is not null) return 3;
        return new App(desktop) { _startArgs = ["--rust-desktop-smoke", mode], ShutdownMode = ShutdownMode.OnExplicitShutdown }.Run();
    }

    async Task DesktopSmokeAsync(string mode)
    {
        try
        {
            if (mode == "missing-cli")
            {
                if (_desktop is not null || Engine.Remote is not null) throw new IOException("unexpected Rust session without CLI");
                if (Settings.Language != "fr") throw new IOException("offline settings load failed");
                var ready = Protocols.Detect();
                if (ready.Values.Any(result => result.Ready) || Engine.Running)
                    throw new IOException("native-only protocols should report unavailable without CLI");
                try { await Engine.StartAsync(Settings); throw new InvalidOperationException("AirDrop bypassed daemon"); }
                catch (IOException) { }
                Protocols.Dispose();
                _quitting = true;
                Shutdown(0);
                return;
            }
            var desktop = _desktop!;
            _ = desktop.ListenAsync();
            if (mode == "fresh")
            {
                if (Engine.Remote is null) throw new IOException("fresh desktop initialization");
                Settings.DeviceName = "全新安装PC";
                if (!await Settings.SaveAsync()) throw new IOException("fresh settings save");
                AddHistory(new TransferRecord { Name = "首次记录.txt" });
                Protocols.Dispose();
                await desktop.FlushAsync();
                _quitting = true;
                Shutdown(0);
                return;
            }
            if (Engine.Remote is null || Settings.Language != "fr" || Settings.AutoAcceptMode != "everyone")
                throw new IOException("desktop upgrade initialization");
            Settings.Language = "zh";
            Settings.Accent = "smoke";
            Settings.CustomSaveFolder = null;
            if (!await Settings.SaveAsync()) throw new IOException("upgrade settings save");
            AddHistory(new TransferRecord { Name = "桌面测试.txt" });
            var seen = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            var sent = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            Engine.Remote.Event += o =>
            {
                if ((string?)o["event"] == "peer") seen.TrySetResult();
                if ((string?)o["state"] == "sending") sent.TrySetResult();
            };
            await Engine.StartAsync(Settings);
            Engine.Look(true);
            await seen.Task.WaitAsync(TimeSpan.FromSeconds(6));
            if (!Engine.SendFiles("tx", "test", [Path.Combine(desktop.Root, "fixture.rs")])) throw new IOException("send");
            await sent.Task.WaitAsync(TimeSpan.FromSeconds(6));
            seen = new(TaskCreationOptions.RunContinuationsAsynchronously);
            await desktop.Request("quit", new());
            await seen.Task.WaitAsync(TimeSpan.FromSeconds(10));
            await Engine.StopAsync();
            Settings.MtaOn = true;
            Settings.Save();
            var found = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            var progress = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            Protocols.Event += (name, o) =>
            {
                if (name == "mta2" && (string?)o["id"] == "mta2:test") found.TrySetResult();
                if (name == "mta2" && (string?)o["state"] == "sending") progress.TrySetResult();
            };
            Protocols.Apply(Settings);
            if (Protocols.Get("mta2") is not RustProtocol mta || mta.Translate("mta:rx", false, false) != "mr:rx")
                throw new IOException("MTA protocol not routed");
            Protocols.Look(true);
            await found.Task.WaitAsync(TimeSpan.FromSeconds(6));
            if (!Protocols.Send("tx","mta2:test", [Path.Combine(desktop.Root, "fixture.rs")],false))
                throw new IOException("MTA send routed to AirDrop");
            await progress.Task.WaitAsync(TimeSpan.FromSeconds(6));
            Settings.MtaOn = false;
            Settings.Save();
            Protocols.Apply(Settings);
            if (Protocols.Get("mta2") is not null) throw new IOException("MTA not released");
            Protocols.Dispose();
            await desktop.FlushAsync();
            _quitting = true;
            Shutdown(0);
        }
        catch (Exception e)
        {
            File.WriteAllText(Path.Combine(AppContext.BaseDirectory, "smoke-error.txt"), e.ToString());
            Shutdown(4);
        }
    }
}
#endif
