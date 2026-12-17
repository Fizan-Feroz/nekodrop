// SPDX-License-Identifier: GPL-2.0-only
//! Query fixed, redacted fields only. Neither a path nor a raw log is an MCP input.
use super::*;
use nekodrop_core::history::TransferRecord;

fn category(text: &str) -> Option<&'static str> {
    let s = text
        .chars()
        .take(2048)
        .collect::<String>()
        .to_ascii_lowercase();
    [
        (
            "certificate",
            &["certificate", "badsignature", "tls", "证书"][..],
        ),
        ("timeout", &["timeout", "timed out", "10060", "超时"]),
        ("peer_changed", &["receiver_changed", "peer changed"]),
        (
            "permission",
            &["access denied", "permission denied", "拒绝访问"],
        ),
        ("storage", &["disk full", "no space", "空间不足"]),
        (
            "connection",
            &["connection", "unreachable", "reset by peer", "连接失败"],
        ),
        ("radio", &["deaf", "stall", "firmware", "固件"]),
        (
            "authentication",
            &["unauthorized", "authentication", "signing in", "登录失败"],
        ),
        ("failure", &["error", "failed", "fatal", "失败", "错误"]),
        ("warning", &["warn", "警告"]),
    ]
    .into_iter()
    .find_map(|(tag, words)| words.iter().any(|w| s.contains(w)).then_some(tag))
}
// Copy exact recognized tokens, never surrounding free text.
fn signal(text: &str) -> Option<&'static str> {
    let text = text.get(..2048).unwrap_or(text);
    [
        "BadSignature",
        "InvalidCertificate",
        "UnknownIssuer",
        "ConnectionReset",
        "ConnectionRefused",
        "TimedOut",
        "BrokenPipe",
        "AccessDenied",
        "receiver_changed",
        "10060",
        "10061",
        "10054",
        "0x80070005",
        "0x80070070",
    ]
    .into_iter()
    .find(|term| {
        text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|s| s == *term)
    })
}
fn window(args: &Value) -> Result<(usize, usize), &'static str> {
    let n = |k: &str, default: u64| args.get(k).map_or(Some(default), Value::as_u64);
    match (n("offset", 0), n("limit", 20)) {
        (Some(o @ 0..=512), Some(l @ 1..=50)) => Ok((o as usize, l as usize)),
        _ => Err("invalid_window"),
    }
}
fn page(rows: impl Iterator<Item = Value>, args: &Value) -> Result<Value, &'static str> {
    let (offset, limit) = window(args)?;
    let mut items = rows.skip(offset).take(limit + 1).collect::<Vec<_>>();
    let more = items.len() > limit;
    items.truncate(limit);
    Ok(json!({"entries":items,"next_offset":more.then_some(offset+limit)}))
}
fn filter<'a>(args: &'a Value, key: &str) -> Result<&'a str, &'static str> {
    match args.get(key) {
        None => Ok("all"),
        Some(v) => v.as_str().ok_or("invalid_filter"),
    }
}
fn stamp(text: &str) -> Option<&str> {
    let time = text.get(..19)?;
    time.bytes()
        .enumerate()
        .all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b'T',
            13 | 16 => b == b':',
            _ => b.is_ascii_digit(),
        })
        .then_some(time)
}
pub(super) fn history(rows: &[TransferRecord], args: &Value) -> Result<Value, &'static str> {
    let status = filter(args, "status")?;
    let direction = filter(args, "direction")?;
    let date = filter(args, "date")?;
    if !matches!(status, "all" | "done" | "cancelled" | "failed" | "declined")
        || !matches!(direction, "all" | "received" | "sent")
        || date != "all" && (date.len() != 10 || stamp(&format!("{date}T00:00:00")).is_none())
    {
        return Err("invalid_filter");
    }
    page(rows.iter().filter_map(|r|{
        if !matches!(r.status.as_str(),"done"|"failed"|"cancelled"|"declined")|| !(r.is_received()||r.is_sent())
            ||status!="all"&&status!=r.status||direction!="all"&&direction!=r.direction
            ||date!="all"&&!r.when.starts_with(date){return None}
        Some(json!({"time":stamp(&r.when),"direction":r.direction,"status":r.status,"bytes":r.bytes,
            "kind":if r.is_link(){"link"}else{"file"},"category":category(&r.error),"signal":signal(&r.error)}))
    }),args)
}
impl Access {
    pub(in crate::live) fn observe(&mut self, v: &Value) {
        let event = v["event"].as_str().unwrap_or_default();
        let source = match event {
            "service.log" => "service",
            "protocol.log" | "protocol.failed" | "protocol.stopped" | "protocol.event" => {
                let Some(p) = v["protocol"]
                    .as_str()
                    .filter(|p| nekodrop_transfer::tuning::PROTOCOLS.contains(p))
                else {
                    return;
                };
                p
            }
            _ => return,
        };
        let data = &v["data"];
        let code = match event {
            "protocol.stopped" => Some("stopped"),
            "protocol.failed" => Some("start_failed"),
            "protocol.event"
                if data["state"] == "failed"
                    || data["event"] == "lost"
                    || data["event"] == "error" =>
            {
                category(data["reason"].as_str().unwrap_or_default()).or(Some("failure"))
            }
            "protocol.event" => None,
            _ => category(data["line"].as_str().unwrap_or_default()),
        };
        if let Some(code) = code {
            if self.logs.len() >= 256 {
                self.logs.pop_front();
            }
            let line = data["line"]
                .as_str()
                .or_else(|| data["reason"].as_str())
                .unwrap_or("");
            let numeric = data["code"]
                .as_i64()
                .filter(|n| (i32::MIN as i64..=u32::MAX as i64).contains(n));
            self.logs
                .push_back(json!({"unix_ms": now(), "source": source,
                "event":event, "category":code, "code":numeric, "signal":signal(line)}))
        }
    }
    pub(super) fn query_logs(&self, args: &Value) -> Result<Value, &'static str> {
        let source = filter(args, "source")?;
        let code = filter(args, "category")?;
        let after = match args.get("since_ms") {
            None => 0,
            Some(v) => v.as_u64().ok_or("invalid_filter")?,
        };
        page(
            self.logs
                .iter()
                .rev()
                .filter(|e| {
                    e["unix_ms"].as_u64().unwrap_or_default() >= after
                        && (source == "all" || e["source"] == source)
                        && (code == "all" || e["category"] == code)
                })
                .cloned(),
            args,
        )
    }
}
#[test]
fn filters_and_privacy() {
    let mut a = Access::default();
    for _ in 0..300 {
        a.observe(&json!({"event":"protocol.log","protocol":"airdrop","data":{"line":"BadSignature secret"}}))
    }
    a.observe(&json!({"event":"service.log","data":{"line":"radio stall secret"}}));
    assert_eq!(a.logs.len(), 256);
    let raw = a
        .query_logs(&json!({"source":"airdrop","limit":1}))
        .unwrap();
    assert_eq!(raw["entries"][0]["signal"], "BadSignature");
    assert!(!raw.to_string().contains("secret"));
    let log = a.query_logs(&json!({"source":"service"})).unwrap();
    assert_eq!(log["entries"][0]["category"], "radio");
    assert!(!log.to_string().contains("secret"));
    assert!(a.query_logs(&json!({"limit":51})).is_err());
    let rows = vec![
        TransferRecord {
            status: "failed".into(),
            when: "2026-11-01T12:00:00Zsecret".into(),
            peer: "secret".into(),
            name: "secret".into(),
            error: "timeout secret".into(),
            ..Default::default()
        };
        3
    ];
    let v = history(
        &rows,
        &json!({"status":"failed","date":"2026-11-01","offset":1,"limit":1}),
    )
    .unwrap();
    assert_eq!(v["entries"][0]["category"], "timeout");
    assert_eq!(v["next_offset"], 2);
    assert!(!v.to_string().contains("secret"));
    assert!(
        history(&rows, &json!({"direction":"sent"})).unwrap()["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}
