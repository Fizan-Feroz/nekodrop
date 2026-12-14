// SPDX-License-Identifier: GPL-2.0-only
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Threading.Channels;

namespace NekoDrop;

/// <summary>
/// Lightweight JSON-CLI bridge from the WPF client / NekoDrop.Core to the native Rust
/// <c>nekodrop-cli.exe</c> (<c>nekodrop-core</c> crate: updater, store verification,
/// AppContainer sandbox derivation, and service status queries).
/// </summary>
public static class RustCoreBridge
{
    public sealed record SandboxInfo(string ModuleId, string ContainerName, string? ContainerSid);

    public static bool IsUnifiedEngine(string path) =>
        Path.GetFileNameWithoutExtension(path).Equals("nekodrop-engine", StringComparison.OrdinalIgnoreCase);

    public static bool HasApplet(string root, string applet)
    {
        if (applet is "airdrop" or "localsend" or "mta" or "quickshare" or "xiaomi" or "cli" or "service" or "flclash-link" or "plugin-host"
            && File.Exists(Path.Combine(root, "nekodrop-engine.exe")))
            return true;
        return File.Exists(Path.Combine(root, $"nekodrop-{applet}.exe"));
    }

    public static string? Binary()
    {
        var root = AppContext.BaseDirectory;
        string[] candidates =
        [
            Path.Combine(root, "nekodrop-engine.exe"),
            Path.Combine(root, "nekodrop-cli.exe"),
            Path.GetFullPath(Path.Combine(root, @"..\..\..\..\..\rust\target\release\nekodrop-engine.exe")),
            Path.GetFullPath(Path.Combine(root, @"..\..\..\..\..\rust\target\release\nekodrop-cli.exe")),
            Path.GetFullPath(Path.Combine(root, @"..\..\..\..\..\rust\target\debug\nekodrop-engine.exe")),
            Path.GetFullPath(Path.Combine(root, @"..\..\..\..\..\rust\target\debug\nekodrop-cli.exe")),
        ];
        foreach (var path in candidates)
        {
            if (File.Exists(path)) return path;
        }
        return null;
    }

    public static async Task<JsonNode?> RunJsonAsync(string[] args, TimeSpan timeout, CancellationToken ct = default)
    {
        var exe = Binary();
        if (exe is null) return null;

        var start = new ProcessStartInfo(exe)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            StandardOutputEncoding = Encoding.UTF8,
            StandardErrorEncoding = Encoding.UTF8,
        };
        if (IsUnifiedEngine(exe)) start.ArgumentList.Add("cli");
        foreach (var a in args) start.ArgumentList.Add(a);

        using var proc = Process.Start(start);
        if (proc is null) return null;

        using var cts = CancellationTokenSource.CreateLinkedTokenSource(ct);
        cts.CancelAfter(timeout);
        try
        {
            var drain = proc.StandardError.BaseStream.CopyToAsync(Stream.Null, cts.Token);
            var output = await proc.StandardOutput.ReadToEndAsync(cts.Token).ConfigureAwait(false);
            await proc.WaitForExitAsync(cts.Token).ConfigureAwait(false);
            await drain.ConfigureAwait(false);
            if (proc.ExitCode != 0 || string.IsNullOrWhiteSpace(output)) return null;
            return JsonNode.Parse(output);
        }
        catch (Exception e) when (e is OperationCanceledException or JsonException or IOException)
        {
            try { if (!proc.HasExited) proc.Kill(entireProcessTree: true); } catch (Exception) { }
            return null;
        }
    }

    public static async Task<SandboxInfo?> DeriveSandboxInfoAsync(string moduleId, CancellationToken ct = default)
    {
        var node = await RunJsonAsync(["sandbox-info", moduleId], TimeSpan.FromSeconds(5), ct).ConfigureAwait(false);
        if (node is not JsonObject obj) return null;
        var cname = (string?)obj["containerName"];
        if (string.IsNullOrEmpty(cname)) return null;
        return new SandboxInfo(moduleId, cname, (string?)obj["containerSid"]);
    }

    public static async Task<JsonNode?> QueryServiceStatusAsync(CancellationToken ct = default) =>
        await RunJsonAsync(["status"], TimeSpan.FromSeconds(5), ct).ConfigureAwait(false);

    /// <summary>
    /// Persistent JSON-Lines RPC session to <c>nekodrop-cli.exe daemon</c> so the UI shell
    /// can call <c>nekodrop-core</c> repeatedly without spawning a new process per request.
    /// </summary>
    public sealed class DaemonSession : IDisposable
    {
        readonly object _sync = new();
        readonly Func<Process?> _launch;
        readonly TimeSpan _timeout;
        // Notifications invalidate cached state. A slow UI must never block reply routing.
        readonly Channel<JsonObject> _events = Channel.CreateBounded<JsonObject>(
            new BoundedChannelOptions(128) { FullMode = BoundedChannelFullMode.DropOldest });
        Connection? _active;
        bool _disposed;
        long _nextId;

        public ChannelReader<JsonObject> Events => _events.Reader;

        internal DaemonSession(Func<Process?> launch, TimeSpan timeout)
        {
            _launch = launch;
            _timeout = timeout;
        }

        public static DaemonSession? Start() => Start(Binary());

        internal static DaemonSession? Start(string? exe)
        {
            if (exe is null) return null;
            var session = new DaemonSession(() => Launch(exe), TimeSpan.FromSeconds(30));
            return session.Connect() is null ? null : session;
        }

        static Process? Launch(string exe)
        {
            var start = new ProcessStartInfo(exe)
            {
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardInput = true,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                StandardInputEncoding = new UTF8Encoding(false),
                StandardOutputEncoding = Encoding.UTF8,
                StandardErrorEncoding = Encoding.UTF8,
            };
            if (IsUnifiedEngine(exe)) start.ArgumentList.Add("cli");
            start.ArgumentList.Add("daemon");
            start.ArgumentList.Add("--events");
            return Process.Start(start);
        }

        Connection? Connect()
        {
            lock (_sync)
            {
                ObjectDisposedException.ThrowIf(_disposed, this);
                if (_active is not null && !_active.Process.HasExited) return _active;
                try
                {
                    var process = _launch();
                    if (process is null) return null;
                    var connection = new Connection(process);
                    _active = connection;
                    _ = Task.Run(() => ReadAsync(connection));
                    return connection;
                }
                catch (System.ComponentModel.Win32Exception) { return null; }
            }
        }

        sealed class Connection(Process process)
        {
            public readonly Process Process = process;
            public readonly StreamWriter Input = process.StandardInput;
            public readonly SemaphoreSlim Writer = new(1, 1);
            public readonly Dictionary<long, TaskCompletionSource<JsonNode?>> Pending = new();
        }

        async Task ReadAsync(Connection connection)
        {
            var process = connection.Process;
            var drain = process.StandardError.BaseStream.CopyToAsync(Stream.Null);
            try
            {
                while (await process.StandardOutput.ReadLineAsync().ConfigureAwait(false) is { } line)
                {
                    if (JsonNode.Parse(line) is not JsonObject frame) break;
                    lock (_sync)
                    {
                        if (_active != connection) continue;
                        if (frame["event"] is JsonValue name && name.TryGetValue<string>(out _))
                            _events.Writer.TryWrite(frame);
                        else if (frame["id"] is JsonValue key && key.TryGetValue<long>(out var id)
                            && frame["ok"] is JsonValue ok && ok.TryGetValue<bool>(out _))
                        {
                            // A late response for a cancelled call has no waiter.
                            if (connection.Pending.Remove(id, out var waiter)) waiter.TrySetResult(frame);
                        }
                        else break;
                    }
                }
            }
            catch (Exception e) when (e is IOException or JsonException or InvalidOperationException) { }
            finally
            {
                Disconnect(connection);
                try { await drain.ConfigureAwait(false); } catch (IOException) { }
                process.Dispose();
            }
        }

        void Disconnect(Connection connection)
        {
            lock (_sync)
            {
                if (_active == connection)
                {
                    _active = null;
                    _events.Writer.TryWrite(new JsonObject { ["event"] = "daemon.disconnected" });
                }
                foreach (var waiter in connection.Pending.Values) waiter.TrySetResult(null);
                connection.Pending.Clear();
            }
            try { connection.Process.Kill(entireProcessTree: true); }
            catch (Exception e) when (e is InvalidOperationException or System.ComponentModel.Win32Exception) { }
        }

        // Own the writer until a whole frame is flushed, even if the caller stops waiting.
        // A failed or timed-out write makes the stream unusable for subsequent frames.
        async Task WriteAsync(Connection connection, string line)
        {
            try
            {
                using var timeout = new CancellationTokenSource(_timeout);
                await connection.Input.WriteLineAsync(line).WaitAsync(timeout.Token).ConfigureAwait(false);
                await connection.Input.FlushAsync().WaitAsync(timeout.Token).ConfigureAwait(false);
            }
            catch (Exception e) when (e is IOException or InvalidOperationException or OperationCanceledException)
            {
                Disconnect(connection);
            }
            finally { connection.Writer.Release(); }
        }

        /// <summary>Returns the complete response envelope or null on transport failure.
        /// Cancellation stops waiting. An already submitted operation may still complete.</summary>
        public async Task<JsonNode?> CallAsync(string method, JsonObject? parameters = null, CancellationToken ct = default)
        {
            ct.ThrowIfCancellationRequested();
            var id = Interlocked.Increment(ref _nextId);
            var line = JsonSerializer.Serialize(new { id, method, @params = parameters ?? new JsonObject() });
            var connection = Connect();
            if (connection is null) return null;
            var reply = new TaskCompletionSource<JsonNode?>(TaskCreationOptions.RunContinuationsAsynchronously);
            using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
            deadline.CancelAfter(_timeout);
            var token = deadline.Token;
            try
            {
                await connection.Writer.WaitAsync(token).ConfigureAwait(false);
                lock (_sync)
                {
                    if (_active != connection || token.IsCancellationRequested)
                    {
                        connection.Writer.Release();
                        ct.ThrowIfCancellationRequested();
                        return null;
                    }
                    connection.Pending.Add(id, reply);
                }
                _ = WriteAsync(connection, line);
                return await reply.Task.WaitAsync(token).ConfigureAwait(false);
            }
            catch (OperationCanceledException) when (!ct.IsCancellationRequested)
            {
                Disconnect(connection);
                return null;
            }
            finally { lock (_sync) connection.Pending.Remove(id); }
        }

        public void Dispose()
        {
            Connection? connection;
            lock (_sync)
            {
                if (_disposed) return;
                _disposed = true;
                connection = _active;
                _active = null;
                _events.Writer.TryComplete();
            }
            if (connection is null) return;
            // EOF lets the daemon finish accepted work without blocking on a quit write.
            try
            {
                if (connection.Writer.Wait(0))
                {
                    try { connection.Input.Close(); }
                    finally { connection.Writer.Release(); }
                    connection.Process.WaitForExit(1500);
                }
            }
            catch (Exception e) when (e is IOException or InvalidOperationException) { }
            Disconnect(connection);
        }
    }
}
