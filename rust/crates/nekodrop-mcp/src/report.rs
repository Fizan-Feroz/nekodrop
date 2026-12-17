// SPDX-License-Identifier: GPL-2.0-only
//! The chat preview and saved plain text use the same bounded, structured data.
use serde_json::{Value, json};
use std::fmt::Write;

/// One observed signal and one check. The most recent event is not necessarily
/// the incident the user meant; the client matches time and direction in chat.
pub fn analysis(s: &Value) -> Value {
    let trace = current(s);
    let stage = trace[2].as_str().unwrap_or_default();
    let r = &s["radio"];
    let cause = s["recent_diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| {
            e["source"] == trace[1]
                && e["unix_ms"]
                    .as_u64()
                    .zip(trace[0].as_u64())
                    .is_some_and(|(a, b)| a.abs_diff(b) <= 10_000)
                && matches!(
                    e["category"].as_str(),
                    Some("certificate" | "timeout" | "storage" | "permission")
                )
        })
        .and_then(|e| e["category"].as_str());
    let (observed, assessment, check) = match stage {
        "declined" => (
            "发送请求被拒绝",
            "已到达接收确认阶段",
            "让对端确认接收，再试一个小文件。",
        ),
        "cancelled" => (
            "传输已取消",
            "本次记录不足以判断连接故障",
            "确认哪一端取消，再重试一次。",
        ),
        "failed" if cause == Some("certificate") => (
            "发送失败，同协议附近有证书错误",
            "可能卡在安全握手阶段",
            "核对两端版本和系统时间，用同一对端重试。",
        ),
        "failed" if cause == Some("timeout") => (
            "发送失败，同协议附近有超时记录",
            "对端响应可能超时",
            "让对端保持前台，再发一个小文件。",
        ),
        "failed" if cause == Some("storage") => (
            "发送失败，同协议附近有空间不足记录",
            "可能没有足够的存储空间",
            "核对接收目录所在磁盘的剩余空间。",
        ),
        "failed" if cause == Some("permission") => (
            "发送失败，同协议附近有权限错误",
            "文件访问可能被拒绝",
            "核对源文件读取权限和接收目录写入权限。",
        ),
        "failed" => (
            "发送失败",
            "需要区分连接失败和传输中断",
            "对照同一时段的日志分类，确认对端是否出现接收提示。",
        ),
        "rx-auth-timeout" => (
            "接收端登录超时",
            "会话未完成认证",
            "重新连接对端，观察是否完成登录。",
        ),
        "rx-port-timeout" | "rx-udp-timeout" | "rx-setup-error" => (
            "接收会话建立异常",
            "数据通道可能未建立",
            "让两端连接同一非隔离网络，再发一个小文件。",
        ),
        "asking" | "offered" => (
            "最近事件是接收请求",
            "尚未看到本次传输的完成记录",
            "确认接收端有没有弹出提示并接受。",
        ),
        "tx" | "rx" => (
            "最近事件是传输进度",
            "仅凭进度不能判断是否中断",
            "再次读取传输字节数，确认是否继续增加。",
        ),
        "sent" | "stored" => (
            "最近一次收发已完成",
            "这条记录未显示失败",
            "按故障时间和收发方向查找失败记录。",
        ),
        _ if s["online"] == false => (
            "没有运行中的传输协议",
            "设备发现可能尚未启动",
            "核对两端选择的协议，启动后刷新附近设备。",
        ),
        _ if s["service_connected"] == false => (
            "本机服务未连接",
            "依赖无线电的 AirDrop 发现可能受影响",
            "若使用 AirDrop，检查 NekoDropService 是否在运行。",
        ),
        _ if r["mode"] == "off" => (
            "无线电已关闭",
            "AirDrop 无法通过无线电发现对端",
            "核对网卡模式后重新搜索。",
        ),
        _ if r["deaf"] == true => (
            "无线电接收停滞",
            "设备发现可能受阻",
            "重试发现并检查接收状态是否恢复。",
        ),
        _ if r["concurrentFallback"] == true => (
            "并发模式已回退",
            "当前模式与所选模式不同",
            "核对网卡支持的模式和当前信道。",
        ),
        _ if s["error_present"] == true => (
            "客户端报告错误",
            "需定位错误发生的阶段",
            "按发生时间核对日志分类。",
        ),
        _ => (
            "当前状态未定位到故障",
            "需要对照这次操作",
            "确认是搜不到设备、没有接收提示，还是传到一半中断。",
        ),
    };
    json!({"observed":observed,"assessment":assessment,"check":check})
}

fn brief(snapshot: &Value) -> String {
    let a = analysis(snapshot);
    let version = snapshot["version"]
        .as_str()
        .filter(|v| {
            v.len() <= 32
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
        })
        .unwrap_or("未知");
    let protocol = match current(snapshot)[1].as_str() {
        Some(
            p @ ("airdrop" | "localsend" | "quickshare" | "huaweishare" | "xiaomi" | "xiaomi-lyra"
            | "mta"),
        ) => p,
        _ => "待核对",
    };
    format!(
        "nekodrop {version} · 近期传输协议：{protocol}\n观察：{}\n初步判断：{}\n下一步：{}",
        a["observed"].as_str().unwrap(),
        a["assessment"].as_str().unwrap(),
        a["check"].as_str().unwrap()
    )
}

fn current(s: &Value) -> &Value {
    let latest = &s["trace"][0];
    match (s["unix_ms"].as_u64(), latest[0].as_u64()) {
        (Some(now), Some(t)) if t <= now && now - t <= 600_000 => latest,
        _ => &Value::Null,
    }
}

fn flag(v: &Value) -> &'static str {
    match v.as_bool() {
        Some(true) => "是",
        Some(false) => "否",
        None => "未知",
    }
}
fn number(v: &Value) -> String {
    v.as_u64()
        .map(|v| v.to_string())
        .unwrap_or_else(|| "未知".to_owned())
}
fn token(v: &Value) -> &str {
    v.as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 48
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_:.".contains(&c))
        })
        .unwrap_or("未知")
}
fn age(s: &Value, t: &Value) -> String {
    match (s["unix_ms"].as_u64(), t.as_u64()) {
        (Some(now), Some(t)) if t <= now => format!("{} 秒前", (now - t) / 1000),
        _ => "时间未知".to_owned(),
    }
}

pub fn render(s: &Value) -> String {
    let mut out = format!("【nekodrop 排障报告】\n{}\n", brief(s));
    let r = &s["radio"];
    let protocols = s["active_protocols"]
        .as_array()
        .into_iter()
        .flatten()
        .take(7)
        .map(token)
        .collect::<Vec<_>>()
        .join("、");
    let _ = writeln!(
        out,
        "\n【运行状态】\n已连接服务：{}；协议在线：{}；可见设备数：{}；客户端报错：{}",
        flag(&s["service_connected"]),
        flag(&s["online"]),
        number(&s["device_count"]),
        flag(&s["error_present"])
    );
    let _ = writeln!(
        out,
        "活动协议：{}；无线电模式：{}；信道：{}；接收停滞：{}；并发回退：{}",
        if protocols.is_empty() {
            "无"
        } else {
            &protocols
        },
        token(&r["mode"]),
        number(&r["channel"]),
        flag(&r["deaf"]),
        flag(&r["concurrentFallback"])
    );
    for (key, label, limit) in [
        ("trace", "传输阶段 · 已传/总字节", 10),
        ("recent_diagnostics", "日志分类", 8),
        ("recent_failures", "历史失败 · 按本机记录时间", 5),
        ("actions", "本次会话的操作和结果", 8),
    ] {
        let _ = writeln!(out, "\n【{label} · 新到旧】");
        let rows = s[key].as_array().map(Vec::as_slice).unwrap_or_default();
        if rows.is_empty() {
            out.push_str("暂无记录\n");
        }
        for item in rows.iter().take(limit) {
            let _ = match key {
                "trace" => writeln!(
                    out,
                    "{} · {} · {} · {}/{}",
                    age(s, &item[0]),
                    token(&item[1]),
                    token(&item[2]),
                    number(&item[3]),
                    number(&item[4])
                ),
                "recent_diagnostics" => writeln!(
                    out,
                    "{} · {} · {}",
                    age(s, &item["unix_ms"]),
                    token(&item["source"]),
                    token(&item["category"])
                ),
                "recent_failures" => writeln!(
                    out,
                    "{} · {} · {} · {} 字节 · {}",
                    token(&item["time"]),
                    token(&item["direction"]),
                    token(&item["kind"]),
                    number(&item["bytes"]),
                    token(&item["category"])
                ),
                _ => writeln!(
                    out,
                    "{} · {} · {}",
                    age(s, &item["unix_ms"]),
                    token(&item["operation"]),
                    token(&item["outcome"])
                ),
            };
        }
    }
    out.push_str("\n时间相对报告生成时刻。历史失败可能属于其他操作。requested 表示已请求，verified 表示已回读确认。");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correlate_by_protocol_and_time() {
        let mut s = json!({"unix_ms":800000,"trace":[[799000,"airdrop","failed",0,5]],
            "recent_diagnostics":[{"unix_ms":798900,"source":"airdrop","category":"certificate"}]});
        assert!(render(&s).contains("握手"));
        s["recent_diagnostics"][0]["source"] = json!("localsend");
        assert!(!render(&s).contains("握手"));
        s["recent_diagnostics"][0]["source"] = json!("airdrop");
        s["recent_diagnostics"][0]["unix_ms"] = json!(1000);
        assert!(!render(&s).contains("握手"));
        s["unix_ms"] = json!(1600000);
        assert!(render(&s).contains("未定位"));
    }

    #[test]
    fn no_raw_fields_in_shared_report() {
        let s = json!({"radio":{"ssid":"secret","card":"secret"},"raw":"secret","trace":[],
            "actions":[{"operation":"undo","outcome":"verified","detail":"secret"}],
            "recent_failures":[{"time":"2026-01-02T12:00:01","direction":"sent","category":"storage","path":"secret"}]});
        let text = render(&s);
        assert!(!text.contains("secret"));
        assert!(text.contains("undo · verified") && text.contains("storage"));
    }
}
