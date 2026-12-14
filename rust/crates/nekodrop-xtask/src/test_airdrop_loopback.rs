// SPDX-License-Identifier: GPL-2.0-only
//! End-to-end check of `nekodrop-airdrop.exe` without a radio or an iPhone.
//!
//! Starts two engines in `--loopback` mode on `::1`: one receives (`--take-all`),
//! the other finds it as a fixed peer, sends a small file, a 3 MiB file with a
//! non-ASCII name and a FileIcon preview, then a link. Every file must arrive
//! with the same SHA-256.

use crate::util::{find_repo_root, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

const PORT: u16 = 18771;
const TIMEOUT: Duration = Duration::from_secs(60);

fn find_exe(arg: Option<&str>) -> Result<PathBuf> {
    if let Some(p) = arg {
        return Ok(PathBuf::from(p));
    }
    let repo = find_repo_root()?;
    for c in [
        "rust/target/release/nekodrop-engine.exe",
        "rust/target/release/nekodrop-engine",
        "build/stage/nekodrop-engine.exe",
        "rust/target/release/nekodrop-airdrop.exe",
        "rust/target/release/nekodrop-airdrop",
        "build/stage/nekodrop-airdrop.exe",
        "rust/target/debug/nekodrop-engine.exe",
        "rust/target/debug/nekodrop-airdrop.exe",
        "rust/target/debug/nekodrop-airdrop",
    ] {
        let p = repo.join(c);
        if p.exists() {
            return Ok(p);
        }
    }
    Err("nekodrop-airdrop not found: build it with cargo build --release -p nekodrop-airdrop".into())
}

struct Engine {
    role: String,
    log: PathBuf,
    proc: Child,
    stdin: Option<ChildStdin>,
    events: Receiver<Value>,
}

impl Engine {
    fn spawn(exe: &Path, role: &str, args: &[String], work: &Path) -> Result<Self> {
        let log = work.join(format!("{role}.log"));
        let stderr_file =
            File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        let mut cmd = Command::new(exe);
        if exe
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("nekodrop-engine"))
        {
            cmd.arg("airdrop");
        }
        let mut proc = cmd
            .args(args)
            .current_dir(work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr_file))
            .spawn()
            .map_err(|e| format!("failed to start {role} ({}): {e}", exe.display()))?;
        let stdin = proc.stdin.take();
        let stdout = proc.stdout.take().ok_or("missing stdout")?;
        let (tx, rx) = mpsc::channel();
        let role_owned = role.to_string();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(|l| l.ok()) {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(v) => {
                        if tx.send(v).is_err() {
                            break;
                        }
                    }
                    Err(_) => println!("  [{role_owned}] not JSON: {trimmed}"),
                }
            }
        });
        Ok(Self {
            role: role.to_string(),
            log,
            proc,
            stdin,
            events: rx,
        })
    }

    fn send_cmd(&mut self, command: Value) -> Result<()> {
        let stdin = self.stdin.as_mut().ok_or("stdin closed")?;
        let mut line = serde_json::to_string(&command).map_err(|e| e.to_string())?;
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("{}: stdin write failed: {e}", self.role))
    }

    fn wait<F>(&mut self, mut want: F, what: &str) -> Result<Value>
    where
        F: FnMut(&Value) -> bool,
    {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            match self.events.recv_timeout(Duration::from_millis(500)) {
                Ok(e) => {
                    let ev = e.get("event").and_then(Value::as_str).unwrap_or("");
                    if ev == "fatal" || ev == "error" {
                        return Err(format!("{}: {e}", self.role));
                    }
                    if ev == "send" {
                        let st = e.get("state").and_then(Value::as_str).unwrap_or("");
                        if matches!(st, "failed" | "declined" | "cancelled") {
                            return Err(format!("{}: send ended: {e}", self.role));
                        }
                    }
                    if want(&e) {
                        return Ok(e);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if let Ok(Some(status)) = self.proc.try_wait() {
                        return Err(format!(
                            "{} exited ({status}) waiting for {what}; see {}",
                            self.role,
                            self.log.display()
                        ));
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let status = self.proc.wait().ok();
                    return Err(format!(
                        "{} stdout closed ({status:?}) waiting for {what}; see {}",
                        self.role,
                        self.log.display()
                    ));
                }
            }
        }
        Err(format!(
            "{}: no {what} within {} s; see {}",
            self.role,
            TIMEOUT.as_secs(),
            self.log.display()
        ))
    }

    fn stop(&mut self) {
        let _ = self.send_cmd(json!({"do": "quit"}));
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(10);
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

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn sha256_hex(path: &Path) -> Result<String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(hex::encode(Sha256::digest(&bytes)))
}

fn pseudo_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed;
    let mut out = vec![0u8; len];
    for chunk in out.chunks_mut(8) {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let b = x.to_le_bytes();
        chunk.copy_from_slice(&b[..chunk.len()]);
    }
    out
}

pub fn run(args: &[String]) -> Result<()> {
    let exe = find_exe(args.first().map(String::as_str))?;
    let work_dir = tempfile::Builder::new()
        .prefix("nekodrop-airdrop-loopback-")
        .tempdir()
        .map_err(|e| format!("tempdir: {e}"))?;
    let work = work_dir.path().to_path_buf();
    let inbox = work.join("inbox");
    let outbox = work.join("outbox");
    fs::create_dir_all(&inbox).map_err(|e| e.to_string())?;
    fs::create_dir_all(&outbox).map_err(|e| e.to_string())?;

    let small = outbox.join("hello.txt");
    fs::write(&small, "nekodrop loopback\n").map_err(|e| e.to_string())?;
    let big = outbox.join("猫 测试 file.bin");
    fs::write(&big, pseudo_bytes(3 * 1024 * 1024, 0x5EED_1234_ABCD)).map_err(|e| e.to_string())?;
    let mut icon_bytes = vec![0xff, 0xd8, 0xff, 0xe0];
    icon_bytes.extend_from_slice(&pseudo_bytes(2000, 0x1C0A_5678));
    let icon = base64::engine::general_purpose::STANDARD.encode(&icon_bytes);

    let res: Result<()> = (|| {
        let mut receiver = Engine::spawn(
            &exe,
            "receiver",
            &[
                "--loopback".into(),
                "--take-all".into(),
                "--name".into(),
                "Loopback Receiver".into(),
                "--port".into(),
                PORT.to_string(),
                "--outdir".into(),
                inbox.display().to_string(),
                "--keys".into(),
                work.join("keys-r").display().to_string(),
            ],
            &work,
        )?;
        receiver.wait(|e| e["event"] == "ready", "ready")?;
        receiver.wait(
            |e| e["event"] == "receiving" && e["on"] == true,
            "receiving on",
        )?;
        println!("receiver listening on [::1]:{PORT}");

        let mut sender = Engine::spawn(
            &exe,
            "sender",
            &[
                "--loopback".into(),
                "--name".into(),
                "Loopback Sender".into(),
                "--port".into(),
                (PORT + 1).to_string(),
                "--peer".into(),
                format!("[::1]:{PORT}"),
                "--outdir".into(),
                outbox.display().to_string(),
                "--keys".into(),
                work.join("keys-s").display().to_string(),
            ],
            &work,
        )?;
        sender.wait(|e| e["event"] == "ready", "ready")?;
        sender.send_cmd(json!({"do": "look", "on": true}))?;
        let peer = sender.wait(|e| e["event"] == "peer", "peer")?;
        let peer_name = peer.get("name").and_then(Value::as_str).unwrap_or("");
        let peer_id = peer
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("peer missing id: {peer}"))?
            .to_string();
        println!("sender found {peer_name:?} ({peer_id})");
        if peer_name != "Loopback Receiver" {
            return Err(format!("unexpected receiver name: {peer}"));
        }

        let batches: [(Vec<&Path>, Option<&str>); 2] =
            [(vec![small.as_path()], None), (vec![big.as_path()], Some(&icon))];
        for (idx, (files, opt_icon)) in batches.iter().enumerate() {
            let tid = format!("t{}", idx + 1);
            let file_strs: Vec<String> = files.iter().map(|p| p.display().to_string()).collect();
            let mut cmd = json!({
                "do": "send",
                "id": tid,
                "peer": peer_id,
                "files": file_strs,
            });
            if let Some(ic) = opt_icon {
                cmd["icon"] = Value::String((*ic).to_string());
            }
            sender.send_cmd(cmd)?;
            sender.wait(
                |e| e["event"] == "send" && e["id"] == tid && e["state"] == "sent",
                &format!("send {tid} sent"),
            )?;
            let stored = receiver.wait(|e| e["event"] == "stored", "stored")?;
            let folder = PathBuf::from(
                stored
                    .get("folder")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("stored missing folder: {stored}"))?,
            );
            let names: Vec<String> = stored
                .get("names")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("stored missing names: {stored}"))?
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            if names.len() != files.len() {
                return Err(format!("expected {} stored names, got {:?}", files.len(), names));
            }
            for (src, name) in files.iter().zip(names.iter()) {
                let got = folder.join(name);
                if !got.is_file() || sha256_hex(&got)? != sha256_hex(src)? {
                    return Err(format!("{}: stored {} does not match", src.display(), got.display()));
                }
            }
            println!("send {tid}: {} arrived intact", names.join(", "));
        }

        sender.send_cmd(json!({
            "do": "send",
            "id": "t3",
            "peer": peer_id,
            "urls": ["https://example.com/nekodrop"],
        }))?;
        sender.wait(
            |e| e["event"] == "send" && e["id"] == "t3" && e["state"] == "sent",
            "link sent",
        )?;
        println!("link sent");
        Ok(())
    })();

    if res.is_err() {
        let kept = work_dir.keep();
        eprintln!("logs kept in {}", kept.display());
    } else {
        println!("loopback AirDrop OK");
    }
    res
}
