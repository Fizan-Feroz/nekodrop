// SPDX-License-Identifier: GPL-2.0-only
using System.IO;
using System.Diagnostics;
using System.Globalization;
using System.Net;
using System.Net.Sockets;
using System.Numerics;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace NekoDrop;

internal static class XiaomiShareSelfTest
{
    internal static async Task<int> RunAsync()
    {
        var dir = Directory.CreateTempSubdirectory("nekodrop-xiaomi-test-");
        try
        {
            RunProtocolChecks(dir.FullName);
            await RunEndToEndAsync(dir.FullName);
            Console.WriteLine("Xiaomi Share self-test passed (DH, QR, encrypted request, download, MD5).");
            return 0;
        }
        catch (Exception e)
        {
            Console.Error.WriteLine(e);
            return 1;
        }
        finally { dir.Delete(recursive: true); }
    }

    static void RunProtocolChecks(string folder)
    {
        var (publicKey, sharedSecret) = TestKeyExchange();
        if (publicKey.Length == 0 || sharedSecret.Length != 32)
            throw new InvalidOperationException("Xiaomi DH key material has the wrong size");

        var packet = """{"ping":{"type":"ping","id":"7"}}""";
        var encrypted = EncryptPacket(sharedSecret, packet);
        if (DecryptPacket(sharedSecret, encrypted) != packet)
            throw new InvalidOperationException("Xiaomi encrypted packet did not round-trip");

        var networkKey = Guid.NewGuid().ToString("N");
        var qr = XiaomiShareEngine.BuildPairingPayload(
            "测试电脑", "192.0.2.20", 38181, "02:11:22:33:44:55", "Home-WiFi", networkKey);
        using var outerDoc = JsonDocument.Parse(Convert.FromBase64String(qr));
        var outer = outerDoc.RootElement;
        if (outer.GetProperty("nm").GetString() != "测试电脑" ||
            outer.TryGetProperty("pt", out _))
            throw new InvalidOperationException("Xiaomi QR outer payload is wrong");
        using var apDoc = JsonDocument.Parse(Convert.FromBase64String(outer.GetProperty("ap").GetString()!));
        if (apDoc.RootElement.GetProperty("ip").GetString() != "192.0.2.20" ||
            apDoc.RootElement.GetProperty("pt").GetInt32() != 38181 ||
            apDoc.RootElement.GetProperty("ss").GetString() != "Home-WiFi" ||
            apDoc.RootElement.GetProperty("pd").GetString() != networkKey)
            throw new InvalidOperationException("Xiaomi QR Wi-Fi payload is wrong");
        using var btDoc = JsonDocument.Parse(Convert.FromBase64String(outer.GetProperty("bt").GetString()!));
        if (btDoc.RootElement.GetProperty("ad").GetString() != "02:11:22:33:44:55")
            throw new InvalidOperationException("Xiaomi QR Bluetooth payload is wrong");

        if (ResolveFileUri("192.0.2.21", ":8192/files/a%20b.jpg").AbsoluteUri !=
            "http://192.0.2.21:8192/files/a%20b.jpg")
            throw new InvalidOperationException("Xiaomi relative file URI was not resolved");
        if (ResolveFileUri(
                "192.0.2.21", "http://192.0.2.21:8192/file").AbsoluteUri !=
            "http://192.0.2.21:8192/file")
            throw new InvalidOperationException("Xiaomi absolute same-peer URI was rejected");
        foreach (var bad in new[]
                 {
                     "http://evil.example/file",
                     "https://192.0.2.21/file",
                     ":0/file",
                     "relative/file",
                 })
        {
            try
            {
                _ = ResolveFileUri("192.0.2.21", bad);
                throw new InvalidOperationException($"Unsafe Xiaomi file URI was accepted: {bad}");
            }
            catch (InvalidDataException) { }
        }
    }

    static async Task RunEndToEndAsync(string folder)
    {
        byte[] payload = Encoding.UTF8.GetBytes("nekodrop xiaomi test payload");
        var http = new TcpListener(IPAddress.Loopback, 0);
        http.Start(1);
        int httpPort = ((IPEndPoint)http.LocalEndpoint).Port;
        var serving = Task.Run(async () =>
        {
            using var peer = await http.AcceptTcpClientAsync();
            using var stream = peer.GetStream();
            var request = new byte[4096];
            _ = await stream.ReadAsync(request);
            var head = Encoding.ASCII.GetBytes(
                $"HTTP/1.0 200 OK\r\nContent-Length: {payload.Length}\r\nContent-Length: {payload.Length}\r\nConnection: close\r\n\r\n");
            await stream.WriteAsync(head);
            await stream.WriteAsync(payload);
            await stream.FlushAsync();
        });


        var engine = Path.Combine(AppContext.BaseDirectory, "nekodrop-engine.exe");
        var useEngine = File.Exists(engine);
        var binary = useEngine ? engine : Path.Combine(AppContext.BaseDirectory, "nekodrop-xiaomi.exe");
        var start = new ProcessStartInfo(binary)
        {
            UseShellExecute = false, CreateNoWindow = true,
            RedirectStandardInput = true, RedirectStandardOutput = true,
            StandardOutputEncoding = Encoding.UTF8, StandardInputEncoding = new UTF8Encoding(false)
        };
        if (useEngine) start.ArgumentList.Add("xiaomi");
        foreach (var arg in new[] { "--address", "127.0.0.1", "--folder", folder })
            start.ArgumentList.Add(arg);
        using var worker = Process.Start(start) ?? throw new IOException("no Xiaomi worker");
        async Task<JsonObject> Read(string kind)
        {
            using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(10));
            while (await worker.StandardOutput.ReadLineAsync(deadline.Token) is { } line)
            {
                if (JsonNode.Parse(line) is not JsonObject frame) continue;
                if ((string?)frame["event"] == "lost") throw new IOException(frame.ToJsonString());
                if ((string?)frame["event"] == kind) return frame;
            }
            throw new EndOfStreamException();
        }
        try
        {
            int port = (int)(await Read("pairing_ready"))["port"]!;
            if (port < XiaomiShareEngine.FirstPort || port > XiaomiShareEngine.LastPort)
                throw new InvalidOperationException("Xiaomi test receiver did not bind");

            using var client = new TcpClient(AddressFamily.InterNetwork);
            await client.ConnectAsync(IPAddress.Loopback, port);
            using var stream = client.GetStream();
            using var reader = new StreamReader(stream, new UTF8Encoding(false), false, 4096, leaveOpen: true);
            using var writer = new StreamWriter(stream, new UTF8Encoding(false), 4096, leaveOpen: true) { AutoFlush = true };

            var sender = NewSenderKey();
            var param = Uri.EscapeDataString(JsonSerializer.Serialize(new { pk = sender.PublicKey }));
            var control = JsonSerializer.Serialize(new
            {
                iq = new
                {
                    type = "set",
                    xmlns = "http://www.xiaomi.com/midrop",
                    action = "send_pk",
                    param,
                    from = "HyperOS test phone",
                    profile = 0,
                    versionCode = 34805,
                }
            });
            await writer.WriteLineAsync(control);
            string ack = await reader.ReadLineAsync() ?? throw new InvalidOperationException("Xiaomi test got no key ack");
            using var ackDoc = JsonDocument.Parse(ack);
            var ackParam = Uri.UnescapeDataString(
                ackDoc.RootElement.GetProperty("iq").GetProperty("param").GetString()!);
            using var ackParamDoc = JsonDocument.Parse(ackParam);
            var receiver = ParsePublicKey(
                ackParamDoc.RootElement.GetProperty("pk").GetString()!);
            var shared = BigInteger.ModPow(receiver.Y, sender.PrivateKey, receiver.P).ToByteArray(true, true);
            if (shared.Length < 32)
            {
                var padded = new byte[32];
                shared.CopyTo(padded, 32 - shared.Length);
                shared = padded;
            }

            var fileParam = Uri.EscapeDataString(JsonSerializer.Serialize(new
            {
                list = new[]
                {
                    new
                    {
                        name = "shot.jpg",
                        sze = payload.Length,
                        md5 = Convert.ToHexString(MD5.HashData(payload)).ToLowerInvariant(),
                        uri = $":{httpPort}/file",
                        type = "image/jpeg",
                        is_dir = false,
                    }
                }
            }));
            var request = JsonSerializer.Serialize(new
            {
                iq = new { action = "send_files2", param = fileParam }
            });
            await writer.WriteLineAsync(EncryptPacket(shared, request));

            var askedEvent = await Read("asked");
            await worker.StandardInput.WriteLineAsync(JsonSerializer.Serialize(new { @do="answer", id=(string)askedEvent["id"]!, accept=true }));
            var storedEvent = await Read("stored");
            await serving.WaitAsync(TimeSpan.FromSeconds(5));
            var names = storedEvent["names"] as JsonArray;
            var saved = Path.Combine(folder, "shot.jpg");
            if (names is null || names.Count != 1 || !File.Exists(saved) ||
                !File.ReadAllBytes(saved).SequenceEqual(payload) ||
                Directory.GetFiles(folder, "*.part").Length != 0)
                throw new InvalidOperationException("Xiaomi end-to-end receive did not publish the verified file");
        }
        finally
        {
            http.Stop();
            worker.StandardInput.Close();
            if (!worker.WaitForExit(5000)) worker.Kill();
        }
    }

    // Independent legacy sender and reference vectors for Rust interop only.
    static readonly BigInteger DefaultP = ParseHex(
        "ad2da572b49028ecd6e5ac40eeaf0d0a834805ba11e0aaee1357f8177a2190a3");
    static readonly BigInteger DefaultG = ParseHex(
        "5c6a17022bddf71c64b656da3896a97753af89782888653e6491031f19e46b70");
    internal static Uri ResolveFileUri(string peerAddress, string raw)
    {
        if (Uri.TryCreate(raw, UriKind.Absolute, out var absolute))
        {
            if (absolute.Scheme != Uri.UriSchemeHttp ||
                !string.IsNullOrEmpty(absolute.UserInfo) ||
                !IPAddress.TryParse(absolute.Host, out var host) ||
                !IPAddress.TryParse(peerAddress, out var peer) ||
                !host.Equals(peer))
                throw new InvalidDataException(L.T("mx.err.uri"));
            return absolute;
        }
        if (!raw.StartsWith(':') || raw.Length < 2) throw new InvalidDataException(L.T("mx.err.uri"));
        int slash = raw.IndexOf('/');
        var portText = slash < 0 ? raw[1..] : raw[1..slash];
        if (!int.TryParse(portText, out var port) || port is <= 0 or > 65535)
            throw new InvalidDataException(L.T("mx.err.uri"));
        var path = slash < 0 ? "/" : raw[slash..];
        if (!path.StartsWith('/') || path.Any(char.IsControl))
            throw new InvalidDataException(L.T("mx.err.uri"));
        return new Uri($"http://{peerAddress}:{port}{path}");
    }

    internal static (BigInteger Y, BigInteger P, BigInteger G) ParsePublicKey(string base64)
    {
        var data = Convert.FromBase64String(base64);
        var outer = ReadTlv(data, 0);
        RequireTag(outer, 0x30);
        var alg = ReadTlv(data, outer.Offset);
        RequireTag(alg, 0x30);
        var bits = ReadTlv(data, alg.End);
        RequireTag(bits, 0x03);
        if (bits.Length < 2 || data[bits.Offset] != 0) throw new InvalidDataException(L.T("mx.err.key"));
        var y = ReadTlv(data, bits.Offset + 1);
        RequireTag(y, 0x02);
        var oid = ReadTlv(data, alg.Offset);
        RequireTag(oid, 0x06);
        var parameters = ReadTlv(data, oid.End);
        RequireTag(parameters, 0x30);
        var p = ReadTlv(data, parameters.Offset);
        RequireTag(p, 0x02);
        var g = ReadTlv(data, p.End);
        RequireTag(g, 0x02);
        var pValue = new BigInteger(data.AsSpan(p.Offset, p.Length), isUnsigned: true, isBigEndian: true);
        var gValue = new BigInteger(data.AsSpan(g.Offset, g.Length), isUnsigned: true, isBigEndian: true);
        var yValue = new BigInteger(data.AsSpan(y.Offset, y.Length), isUnsigned: true, isBigEndian: true);
        if (pValue <= 3 || gValue <= 1 || gValue >= pValue || yValue <= 1 || yValue >= pValue)
            throw new InvalidDataException(L.T("mx.err.key"));
        return (yValue, pValue, gValue);
    }

    internal static string BuildPublicKey(BigInteger y, BigInteger p, BigInteger g)
    {
        var paramsValue = Tlv(0x30, DerInteger(p).Concat(DerInteger(g)).ToArray());
        var oid = new byte[] { 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x03, 0x01 };
        var alg = Tlv(0x30, oid.Concat(paramsValue).ToArray());
        var bits = Tlv(0x03, new byte[] { 0 }.Concat(DerInteger(y)).ToArray());
        return Convert.ToBase64String(Tlv(0x30, alg.Concat(bits).ToArray()));
    }

    internal static string EncryptPacket(byte[] secret, string text)
    {
#pragma warning disable SYSLIB0021, SYSLIB0022
        using var des = DES.Create();
#pragma warning restore SYSLIB0021, SYSLIB0022
        des.Mode = CipherMode.ECB;
        des.Padding = PaddingMode.PKCS7;
        des.Key = secret.AsSpan(0, 8).ToArray();
        var input = Encoding.UTF8.GetBytes(text);
        using var encryptor = des.CreateEncryptor();
        return Convert.ToBase64String(encryptor.TransformFinalBlock(input, 0, input.Length));
    }

    internal static string DecryptPacket(byte[] secret, string base64)
    {
#pragma warning disable SYSLIB0021, SYSLIB0022
        using var des = DES.Create();
#pragma warning restore SYSLIB0021, SYSLIB0022
        des.Mode = CipherMode.ECB;
        des.Padding = PaddingMode.PKCS7;
        des.Key = secret.AsSpan(0, 8).ToArray();
        var input = Convert.FromBase64String(base64);
        using var decryptor = des.CreateDecryptor();
        return Encoding.UTF8.GetString(decryptor.TransformFinalBlock(input, 0, input.Length));
    }

    internal static (byte[] Public, byte[] Shared) TestKeyExchange()
    {
        var x1 = RandomBelow(DefaultP - 3) + 2;
        var x2 = RandomBelow(DefaultP - 3) + 2;
        var y1 = BigInteger.ModPow(DefaultG, x1, DefaultP);
        var y2 = BigInteger.ModPow(DefaultG, x2, DefaultP);
        var shared1 = LeftPad(BigInteger.ModPow(y2, x1, DefaultP).ToByteArray(true, true), ByteLength(DefaultP));
        var shared2 = LeftPad(BigInteger.ModPow(y1, x2, DefaultP).ToByteArray(true, true), ByteLength(DefaultP));
        if (!shared1.SequenceEqual(shared2)) throw new InvalidOperationException("Xiaomi DH key exchange mismatch");
        var parsed = ParsePublicKey(BuildPublicKey(y1, DefaultP, DefaultG));
        if (parsed.Y != y1 || parsed.P != DefaultP || parsed.G != DefaultG)
            throw new InvalidOperationException("Xiaomi public key round-trip failed");
        return (BuildPublicKey(y1, DefaultP, DefaultG) is var key ? Convert.FromBase64String(key) : [],
                shared1);
    }

    internal static (string PublicKey, BigInteger PrivateKey, BigInteger P, BigInteger G) NewSenderKey()
    {
        var privateKey = RandomBelow(DefaultP - 3) + 2;
        var publicKey = BigInteger.ModPow(DefaultG, privateKey, DefaultP);
        return (BuildPublicKey(publicKey, DefaultP, DefaultG), privateKey, DefaultP, DefaultG);
    }

    static BigInteger RandomBelow(BigInteger exclusive)
    {
        int length = ByteLength(exclusive);
        while (true)
        {
            var bytes = RandomNumberGenerator.GetBytes(length);
            bytes[0] &= 0x7f;
            var value = new BigInteger(bytes, isUnsigned: true, isBigEndian: true);
            value %= exclusive;
            if (value >= 0) return value;
        }
    }

    static BigInteger ParseHex(string hex) =>
        new(Convert.FromHexString(hex), isUnsigned: true, isBigEndian: true);

    static int ByteLength(BigInteger value) =>
        Math.Max(1, value.ToByteArray(isUnsigned: true, isBigEndian: true).Length);

    static byte[] LeftPad(byte[] value, int length)
    {
        if (value.Length >= length) return value[^length..];
        var padded = new byte[length];
        value.CopyTo(padded, length - value.Length);
        return padded;
    }

    static byte[] DerInteger(BigInteger value)
    {
        var bytes = value.ToByteArray(isUnsigned: true, isBigEndian: true);
        while (bytes.Length > 1 && bytes[0] == 0) bytes = bytes[1..];
        if ((bytes[0] & 0x80) != 0) bytes = new byte[] { 0 }.Concat(bytes).ToArray();
        return Tlv(0x02, bytes);
    }

    static byte[] Tlv(byte tag, byte[] value) =>
        new[] { tag }.Concat(DerLength(value.Length)).Concat(value).ToArray();

    static byte[] DerLength(int length)
    {
        if (length < 0x80) return new[] { (byte)length };
        var bytes = new List<byte>();
        int value = length;
        while (value > 0)
        {
            bytes.Insert(0, (byte)(value & 0xff));
            value >>= 8;
        }
        return new byte[] { (byte)(0x80 | bytes.Count) }.Concat(bytes).ToArray();
    }

    readonly record struct TlvView(byte Tag, int Offset, int Length, int End);

    static TlvView ReadTlv(byte[] data, int offset)
    {
        if (offset < 0 || offset + 2 > data.Length) throw new InvalidDataException(L.T("mx.err.key"));
        byte tag = data[offset++];
        int length = data[offset++];
        if ((length & 0x80) != 0)
        {
            int count = length & 0x7f;
            if (count is <= 0 or > 4 || offset + count > data.Length)
                throw new InvalidDataException(L.T("mx.err.key"));
            length = 0;
            for (int i = 0; i < count; i++) length = length * 256 + data[offset++];
        }
        if (length < 0 || offset + length > data.Length) throw new InvalidDataException(L.T("mx.err.key"));
        return new TlvView(tag, offset, length, offset + length);
    }

    static void RequireTag(TlvView value, byte tag)
    {
        if (value.Tag != tag) throw new InvalidDataException(L.T("mx.err.key"));
    }
}
