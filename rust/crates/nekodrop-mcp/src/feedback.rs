// SPDX-License-Identifier: GPL-2.0-only
//! Drafts only. GitHub authentication and publishing stay with the client.
use serde_json::{Value, json};

const REPO: &str = "zheznanohana/nekodrop";
pub fn draft(kind: &str, snapshot: &Value) -> Result<Value, &'static str> {
    let report = nekodrop_mcp::report::render(snapshot);
    match kind {
        "report" => {
            return Ok(json!({"kind":kind,"report":report,
            "next":"先在对话中给出一段可复制的排障报告。结合本次现象、方向、已尝试的操作和结果，核对最近事件是否对应本次问题。已解决就结束；仍需反馈时再问是否会用 GitHub。"}));
        }
        "group" => {
            return Ok(json!({"kind":kind,"report":report,
            "next":"沿用刚才的报告，补上复现步骤和实测结果，去掉个人信息。需要文件且允许写入时调用 save_report，返回真实位置；否则指出报告就在上方聊天中。告诉用户：把上面这段报告复制到 nekodrop 用户 QQ 群 1137780084 就可以了。"}));
        }
        _ => {}
    }
    let (title, template, fields) = match kind {
        "issue" => (
            "问题反馈",
            "issues/new?template=bug_report.yml",
            "版本、网卡、发生了什么（方向、复现步骤、预期与实际结果）、诊断报告",
        ),
        "new_card" => (
            "[card] 网卡适配",
            "issues/new?template=new_card.yml",
            "完整硬件 ID、网卡和电脑型号、Windows 版本、适配目标、能否协助实测、诊断报告",
        ),
        "pull_request" => (
            "修复",
            "compare",
            "关联 Issue、复现步骤、根因、改动、修复前后结果、回归测试",
        ),
        _ => return Err("Choose report, group, issue, new_card or pull_request"),
    };
    let data = json!({"version":snapshot["version"],"protocols":snapshot["active_protocols"],
        "radio":snapshot["radio"],"findings":snapshot["findings"],"trace":snapshot["trace"]});
    let body = format!(
        "{}\n\n### Diagnostic report\n\n~~~json\n{}\n~~~\n",
        report,
        serde_json::to_string_pretty(&data).unwrap()
    );
    let subject = if kind == "issue" {
        nekodrop_mcp::report::analysis(snapshot)["observed"]
            .as_str()
            .unwrap()
            .to_owned()
    } else {
        title.to_owned()
    };
    Ok(
        json!({"repository":REPO,"kind":kind,"title":subject,"fields":fields,"body":body,
        "url":format!("https://github.com/{REPO}/{template}"),
        "search":format!("repo:{REPO} is:issue in:title,body"),
        "workflow":include_str!("report.md")}),
    )
}
/// Inputs are fields from GitHub's pull response. The caller establishes
/// causality by reproducing the regression across the supplied merge SHA.
pub fn credit(a: &Value) -> Result<Value, &'static str> {
    let sha = a["introducing_commit"].as_str().unwrap_or("");
    let Some(pr) = a["number"].as_u64().filter(|n| *n > 0) else {
        return Err("Expected PR number");
    };
    let url = format!("https://github.com/{REPO}/pull/{pr}");
    if sha.len() != 40
        || !sha.bytes().all(|b| b.is_ascii_hexdigit())
        || a["merge_commit_sha"] != sha
        || a["html_url"] != url
        || a["merged"] != true
    {
        return Err("Check repository, merged state and introducing SHA");
    }
    let login = a["login"].as_str().unwrap_or("");
    if login.is_empty()
        || login.len() > 39
        || login.starts_with('-')
        || login.ends_with('-')
        || login.contains("--")
        || !login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || a["user_type"] != "User"
    {
        return Ok(json!({"url":url,"reference":format!("#{pr}")}));
    }
    Ok(
        json!({"url":url,"reference":format!("关联 #{pr} · @{login} 请帮忙复核以下回归："),"commit":sha}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn original_author() {
        let hash = "a".repeat(40);
        let mut a = json!({"html_url":"https://github.com/zheznanohana/nekodrop/pull/15","number":15,"merged":true,"login":"contributor","user_type":"User","introducing_commit":hash,"merge_commit_sha":hash});
        assert!(
            credit(&a).unwrap()["reference"]
                .as_str()
                .unwrap()
                .contains("@contributor")
        );
        a["login"] = json!("robot[bot]");
        assert_eq!(credit(&a).unwrap()["reference"], "#15");
        a["merge_commit_sha"] = json!("b".repeat(40));
        assert!(credit(&a).is_err());
    }
    #[test]
    fn report_before_handoff() {
        let s = json!({"version":"3.4.1","service_connected":false});
        for kind in ["report", "group"] {
            let d = draft(kind, &s).unwrap();
            assert!(d["report"].as_str().unwrap().contains("服务未连接"));
            assert!(d.get("url").is_none() && d.get("workflow").is_none());
        }
        assert!(
            draft("group", &s).unwrap()["next"]
                .as_str()
                .unwrap()
                .contains("1137780084")
        );
        for (kind, suffix) in [
            ("issue", "bug_report.yml"),
            ("new_card", "new_card.yml"),
            ("pull_request", "compare"),
        ] {
            let d = draft(kind, &s).unwrap();
            assert!(d["url"].as_str().unwrap().ends_with(suffix));
            assert!(d["body"].as_str().unwrap().contains("排障报告"));
        }
    }
    #[test]
    fn draft_has_no_raw_input() {
        let d = draft(
            "issue",
            &json!({"version":"3","raw":"secret","error":"secret","paths":["secret"]}),
        )
        .unwrap();
        assert!(!d["body"].as_str().unwrap().contains("secret"));
    }
}
