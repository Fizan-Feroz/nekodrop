// SPDX-License-Identifier: GPL-2.0-only
//! Windows smoke test after building debug `nekodrop-cli` and `nekodrop-engine`.
//! Rust port of `scripts/test-rust-transports.py`.

use crate::util::{find_repo_root, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const FIXTURE: &str = r##"
use std::io::{self,BufRead};
fn main() {
    let mta = std::env::current_exe().unwrap().ends_with("nekodrop-mta.exe");
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let event = if line.contains("\"quit\"") {break}
        else if line.contains("\"crash\"") {std::process::exit(1)}
        else if line.contains("\"config\"") {r#"{"call":"notify","seq":7,"text":"fixture"}"#}
        else if mta && line.contains("\"look\"") {r#"{"event":"peer","id":"mta:test"}"#}
        else if mta && line.contains("\"send\"") && !line.contains("\"mta:test\"") {break}
        else if line.contains("\"look\"") {r#"{"event":"peer","id":"test","address":"private"}"#}
        else if line.contains("\"send_urls\"") {r#"{"event":"send","state":"sent","id":"tx"}"#}
        else if line.contains("\"send\"") {r#"{"event":"send","state":"sending","id":"tx"}"#}
        else if line.contains("\"answer\"") {r#"{"event":"incoming","id":"rx"}"#}
        else if line.contains("\"cancel\"") {r#"{"event":"send","state":"cancelled","id":"tx"}"#}
        else {continue};
        println!("{}",event);
    }
}
"##;

#[derive(Debug)]
struct NoVerify;
impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    #[allow(deprecated)]
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[allow(deprecated)]
fn https_post_loopback(port: u16, endpoint: &str, body: &[u8]) -> Result<Value> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = Arc::new(
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify))
            .with_no_client_auth(),
    );
    let mut tcp = None;
    for _ in 0..10 {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(_) => thread::sleep(Duration::from_millis(150)),
        }
    }
    let tcp = tcp.ok_or("failed to connect to LocalSend loopback port")?;
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(8)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(8)));
    let server_name = ServerName::try_from("127.0.0.1".to_string()).map_err(|e| e.to_string())?;
    let conn = ClientConnection::new(cfg, server_name).map_err(|e| e.to_string())?;
    let mut tls = StreamOwned::new(conn, tcp);
    let req_head = format!(
        "POST /api/localsend/v2/{endpoint} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    tls.write_all(req_head.as_bytes()).map_err(|e| e.to_string())?;
    tls.write_all(body).map_err(|e| e.to_string())?;
    tls.flush().map_err(|e| e.to_string())?;
    let mut resp = Vec::new();
    let _ = tls.read_to_end(&mut resp);
    let header_end = resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed HTTP response from LocalSend")?;
    let head = String::from_utf8_lossy(&resp[..header_end]);
    let status_line = head.lines().next().unwrap_or("");
    if !status_line.contains(" 200 ") {
        return Err(format!("LocalSend POST {endpoint} failed: {status_line}"));
    }
    let payload = &resp[header_end + 4..];
    if payload.is_empty() {
        Ok(json!({}))
    } else {
        serde_json::from_slice(payload).map_err(|e| format!("invalid LocalSend JSON: {e}"))
    }
}

fn copy_dir_files(src: &Path, dst: &Path, recursive: bool) -> Result<()> {
    fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    for entry in fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if p.is_file() {
            fs::copy(&p, &target)
                .map_err(|e| format!("copy {} -> {}: {e}", p.display(), target.display()))?;
        } else if recursive && p.is_dir() {
            copy_dir_files(&p, &target, true)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn delete_app_container_profile(name: &str) {
    #[link(name = "userenv")]
    extern "system" {
        fn DeleteAppContainerProfile(psz_app_container_name: *const u16) -> i32;
    }
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = DeleteAppContainerProfile(wide.as_ptr());
    }
}

#[cfg(not(windows))]
fn delete_app_container_profile(_name: &str) {}

struct DaemonClient {
    proc: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    rx: Receiver<Value>,
    inbox: Vec<Value>,
    seq: u64,
}

impl DaemonClient {
    fn wait<F>(&mut self, mut pred: F) -> Result<Value>
    where
        F: FnMut(&Value) -> bool,
    {
        if let Some(pos) = self.inbox.iter().position(&mut pred) {
            return Ok(self.inbox.remove(pos));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(rem) {
                Ok(frame) => {
                    if frame["event"] == "protocol.failed" {
                        return Err(format!("protocol.failed: {frame}"));
                    }
                    if pred(&frame) {
                        return Ok(frame);
                    }
                    self.inbox.push(frame);
                }
                Err(_) => break,
            }
        }
        let seen: Vec<_> = self.inbox.iter().map(|f| f["event"].clone()).collect();
        Err(format!("timed out waiting for daemon frame; seen={seen:?}"))
    }

    fn rpc(&mut self, method: &str, expected_ok: bool, params: Value) -> Result<Value> {
        self.seq += 1;
        let id = self.seq;
        let line = format!(
            "{}\n",
            json!({"method": method, "id": id, "params": params})
        );
        let stdin = self.stdin.as_mut().ok_or("daemon stdin closed")?;
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|e| e.to_string())?;
        let frame = self.wait(|v| v["id"].as_u64() == Some(id))?;
        if frame["ok"].as_bool() != Some(expected_ok) {
            return Err(format!("rpc {method} expected ok={expected_ok}, got {frame}"));
        }
        Ok(frame.get("result").cloned().unwrap_or(Value::Null))
    }

    fn event(&mut self, protocol: &str, name: &str) -> Result<Value> {
        let frame = self.wait(|f| f["event"] == name && f["protocol"] == protocol)?;
        Ok(frame.get("data").cloned().unwrap_or(Value::Null))
    }
}

impl Drop for DaemonClient {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            if matches!(self.proc.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = self.proc.kill();
        let _ = self.proc.wait();
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let with_localsend = args.iter().any(|a| a == "--localsend");
    let with_desktop = args.iter().any(|a| a == "--desktop");
    let module = format!("org.test.{}", uuid::Uuid::new_v4().simple());

    let result = {
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        run_inner(tmp.path(), &module, with_localsend, with_desktop)
    };

    delete_app_container_profile(&format!("nekodrop.module.{module}"));
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let data = PathBuf::from(local_app_data)
            .join("nekodrop")
            .join("plugins")
            .join(&module);
        if data.is_dir() {
            let _ = fs::remove_dir(&data);
        }
    }
    result
}

fn run_inner(app: &Path, module: &str, with_localsend: bool, with_desktop: bool) -> Result<()> {
    let root = find_repo_root()?;
    let debug = root.join("rust/target/debug");

    let cli = app.join("nekodrop-cli.exe");
    fs::copy(debug.join("nekodrop-cli.exe"), &cli)
        .map_err(|e| format!("copy nekodrop-cli.exe: {e}"))?;
    let engine_src = debug.join("nekodrop-engine.exe");
    fs::copy(&engine_src, app.join("nekodrop-plugin-host.exe"))
        .map_err(|e| format!("copy nekodrop-engine.exe as nekodrop-plugin-host.exe: {e}"))?;

    let folder = app.join("plugins").join(module);
    fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    fs::write(app.join("fixture.rs"), FIXTURE).map_err(|e| e.to_string())?;
    let exe = folder.join("fixture.exe");
    let status = Command::new("rustc")
        .args(["fixture.rs", "-o"])
        .arg(&exe)
        .current_dir(app)
        .status()
        .map_err(|e| format!("rustc: {e}"))?;
    if !status.success() {
        return Err("rustc fixture.rs failed".into());
    }
    fs::copy(&exe, app.join("nekodrop-airdrop.exe")).map_err(|e| e.to_string())?;

    let info_out = Command::new(&cli)
        .args(["sandbox-info", module])
        .output()
        .map_err(|e| format!("sandbox-info: {e}"))?;
    if !info_out.status.success() {
        return Err("nekodrop-cli sandbox-info failed".into());
    }
    let info: Value = serde_json::from_slice(&info_out.stdout).map_err(|e| e.to_string())?;
    let sid = info["containerSid"]
        .as_str()
        .ok_or("sandbox-info missing containerSid")?;
    let icacls_status = Command::new("icacls")
        .arg(&folder)
        .args(["/grant", &format!("*{sid}:(OI)(CI)RX")])
        .stdout(Stdio::null())
        .status()
        .map_err(|e| format!("icacls: {e}"))?;
    if !icacls_status.success() {
        return Err("icacls grant failed".into());
    }

    let manifest = json!({
        "api": 3,
        "id": module,
        "name": "Fixture",
        "version": "1.0.0",
        "kind": "integration",
        "category": "integration",
        "entry": {"type": "exe", "program": "fixture.exe"},
        "permissions": ["send-urls", "notify"],
        "capabilities": ["send-urls"]
    });
    fs::write(folder.join("plugin.json"), manifest.to_string()).map_err(|e| e.to_string())?;

    let local_port = {
        let probe = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
        probe.local_addr().map_err(|e| e.to_string())?.port()
    };

    let mut proc = Command::new(&cli)
        .args(["daemon", "--events"])
        .current_dir(app)
        .env("NEKODROP_TEST_LOOPBACK_PORT", local_port.to_string())
        .env("LOCALAPPDATA", app)
        .env("USERPROFILE", app)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn daemon: {e}"))?;
    let stdin = proc.stdin.take();
    let stdout = proc.stdout.take().ok_or("daemon missing stdout")?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(|l| l.ok()) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let mut daemon = DaemonClient {
        proc,
        stdin,
        rx,
        inbox: Vec::new(),
        seq: 0,
    };

    daemon.rpc("protocol.start", false, json!({"protocol": "localsend"}))?;
    daemon.rpc("protocol.start", false, json!({"protocol": "../fixture"}))?;

    let protocol = "airdrop";
    daemon.rpc("protocol.start", true, json!({"protocol": protocol}))?;
    daemon.event(protocol, "protocol.started")?;
    daemon.rpc("protocol.look", true, json!({"protocol": protocol, "on": true}))?;
    assert_eq!(daemon.event(protocol, "protocol.event")?["id"], "test");
    daemon.rpc(
        "transfer.send",
        true,
        json!({"protocol": protocol, "id": "tx", "peer": "test", "files": [exe.display().to_string()]}),
    )?;
    assert_eq!(daemon.event(protocol, "protocol.event")?["state"], "sending");
    daemon.rpc(
        "transfer.answer",
        true,
        json!({"protocol": protocol, "id": "rx", "accept": true}),
    )?;
    assert_eq!(daemon.event(protocol, "protocol.event")?["event"], "incoming");
    daemon.rpc(
        "transfer.cancel",
        true,
        json!({"protocol": protocol, "id": "tx"}),
    )?;
    assert_eq!(
        daemon.event(protocol, "protocol.event")?["state"],
        "cancelled"
    );
    daemon.rpc(
        "transfer.send",
        true,
        json!({"protocol": protocol, "id": "crash", "peer": "test", "files": [exe.display().to_string()]}),
    )?;
    assert_eq!(daemon.event(protocol, "protocol.event")?["state"], "failed");
    daemon.event(protocol, "protocol.stopped")?;
    daemon.event(protocol, "protocol.started")?;
    assert_eq!(daemon.event(protocol, "protocol.event")?["id"], "test");
    daemon.rpc("protocol.stop", true, json!({"protocol": protocol}))?;
    daemon.event(protocol, "protocol.stopped")?;
    println!("AirDrop command fixture, restart and discovery recovery passed");

    if with_localsend {
        let protocol = "localsend";
        fs::copy(
            debug.join("nekodrop-localsend.exe"),
            app.join("nekodrop-localsend.exe"),
        )
        .map_err(|e| e.to_string())?;
        daemon.rpc(
            "settings.set",
            true,
            json!({
                "LocalSendOn": true,
                "DeviceName": "Loopback test",
                "SaveFolder": app.join("drop").display().to_string()
            }),
        )?;
        daemon.rpc("protocol.start", true, json!({"protocol": protocol}))?;
        daemon.event(protocol, "protocol.started")?;

        let content = b"NekoDrop local runtime test".to_vec();
        let req_body = json!({"files": {"x": {"fileName": "test.bin", "size": content.len()}}})
            .to_string()
            .into_bytes();
        let prepare_handle = thread::spawn(move || {
            https_post_loopback(local_port, "prepare-upload", &req_body)
        });
        let asked = daemon.wait(|f| {
            f["protocol"] == protocol && f["data"]["event"] == "asked"
        })?;
        daemon.rpc(
            "transfer.answer",
            true,
            json!({"protocol": protocol, "id": asked["data"]["id"], "accept": true}),
        )?;
        let reply = prepare_handle.join().map_err(|_| "prepare thread panic")??;
        let session_id = reply["sessionId"].as_str().ok_or("missing sessionId")?;
        let token = reply["files"]["x"].as_str().ok_or("missing file token")?;
        https_post_loopback(
            local_port,
            &format!("upload?sessionId={session_id}&fileId=x&token={token}"),
            &content,
        )?;
        daemon.wait(|f| f["protocol"] == protocol && f["data"]["event"] == "stored")?;
        let saved = fs::read(app.join("drop/test.bin")).map_err(|e| e.to_string())?;
        if saved != content {
            return Err("LocalSend stored file content mismatch".into());
        }
        daemon.rpc("protocol.stop", true, json!({"protocol": protocol}))?;
        daemon.event(protocol, "protocol.stopped")?;
        println!("LocalSend runtime TLS loopback passed");
    }

    let plugin_proto = format!("plugin:{module}");
    daemon.rpc("protocol.start", true, json!({"protocol": plugin_proto}))?;
    daemon.event(&plugin_proto, "protocol.started")?;
    daemon.rpc(
        "protocol.look",
        true,
        json!({"protocol": plugin_proto, "on": true}),
    )?;
    let call = daemon.event(&plugin_proto, "plugin.call")?;
    assert_eq!(call["name"], "notify");
    daemon.rpc(
        "plugin.reply",
        true,
        json!({"protocol": plugin_proto, "id": call["id"], "ok": true}),
    )?;
    daemon.rpc(
        "plugin.reply",
        false,
        json!({"protocol": plugin_proto, "id": call["id"], "ok": true}),
    )?;
    let peer = daemon.event(&plugin_proto, "protocol.event")?;
    assert_eq!(peer["id"], format!("{plugin_proto}:test"));
    assert!(peer.get("address").is_none());
    daemon.rpc(
        "transfer.send",
        false,
        json!({"protocol": plugin_proto, "peer": peer["id"], "id": "tx", "files": [exe.display().to_string()]}),
    )?;
    daemon.rpc(
        "transfer.send",
        false,
        json!({"protocol": plugin_proto, "peer": "wrong", "id": "tx", "urls": ["https://example.org"]}),
    )?;
    daemon.rpc(
        "transfer.send",
        true,
        json!({"protocol": plugin_proto, "peer": peer["id"], "id": "tx", "urls": ["https://example.org"]}),
    )?;
    assert_eq!(
        daemon.event(&plugin_proto, "protocol.event")?["state"],
        "sent"
    );
    daemon.rpc("quit", true, json!({}))?;
    let exit_status = daemon.proc.wait().map_err(|e| e.to_string())?;
    if !exit_status.success() {
        return Err(format!("daemon exited with {exit_status}"));
    }
    println!("AppContainer plugin and shutdown passed");

    if with_desktop {
        let client = root.join("app/client/bin/Debug/net8.0-windows10.0.19041.0/win-x64");
        copy_dir_files(&client, app, true)?;
        fs::copy(&exe, app.join("nekodrop-mta.exe")).map_err(|e| e.to_string())?;
        let data = app.join("nekodrop");
        let settings = data.join("settings.json");
        let err_file = app.join("smoke-error.txt");

        let run_desktop = |mode: &str| -> Result<()> {
            let _ = fs::remove_file(&err_file);
            let status = Command::new(app.join("nekodrop.exe"))
                .args(["--rust-desktop-smoke", mode])
                .current_dir(app)
                .env("LOCALAPPDATA", app)
                .env("USERPROFILE", app)
                .status()
                .map_err(|e| format!("nekodrop.exe --rust-desktop-smoke {mode}: {e}"))?;
            if !status.success() {
                let detail = fs::read_to_string(&err_file)
                    .unwrap_or_else(|_| format!("exit {status}"));
                return Err(format!("desktop smoke {mode} failed: {detail}"));
            }
            Ok(())
        };

        // 1) Fresh install
        if data.exists() {
            fs::remove_dir_all(&data).map_err(|e| e.to_string())?;
        }
        run_desktop("fresh")?;
        let s: Value =
            serde_json::from_slice(&fs::read(&settings).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        assert_eq!(s["DeviceName"], "全新安装PC");
        let h: Value = serde_json::from_slice(
            &fs::read(data.join("history.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        assert_eq!(h[0]["Name"], "首次记录.txt");

        // 2) Legacy upgrade
        let _ = fs::remove_file(data.join("history.json"));
        fs::write(
            &settings,
            json!({
                "Language": "fr",
                "Ask": false,
                "FutureField": "keep",
                "SaveFolder": app.join("旧默认目录").display().to_string(),
                "CustomSaveFolder": app.join("中文旧目录").display().to_string(),
            })
            .to_string(),
        )
        .map_err(|e| e.to_string())?;
        run_desktop("upgrade")?;
        let doc: Value =
            serde_json::from_slice(&fs::read(&settings).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        assert_eq!(doc["Accent"], "smoke");
        assert_eq!(doc["Language"], "zh");
        assert_eq!(doc["FutureField"], "keep");
        assert_eq!(doc["AutoAcceptMode"], "everyone");
        assert!(doc.get("SaveFolder").is_none() && doc.get("CustomSaveFolder").is_none());
        let history: Value = serde_json::from_slice(
            &fs::read(data.join("history.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        assert_eq!(history[0]["Name"], "桌面测试.txt");
        assert_eq!(history.as_array().map(Vec::len), Some(1));

        for name in [
            "nekodrop-cli.exe",
            "nekodrop-airdrop.exe",
            "nekodrop-mta.exe",
        ] {
            let target = app.join(name);
            if target.exists() {
                fs::remove_file(&target)
                    .map_err(|e| format!("locked binary {name}: {e}"))?;
            }
        }

        // 3) Missing CLI component
        fs::write(&settings, json!({"Language": "fr"}).to_string())
            .map_err(|e| e.to_string())?;
        run_desktop("missing-cli")?;
        let doc: Value =
            serde_json::from_slice(&fs::read(&settings).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        assert_eq!(doc["Language"], "fr");
        println!("WPF fresh install, upgrade, reconnect, missing-CLI refusal and clean worker exit passed");
    }

    Ok(())
}
