// SPDX-License-Identifier: GPL-2.0-only
//! Drafts only. GitHub authentication and publishing stay with the client.
use serde_json::{json, Value};

const REPO: &str = "zheznanohana/nekodrop";
pub fn draft(kind: &str, snapshot: &Value) -> Result<Value, &'static str> {
    let sections = match kind {
        "issue" => vec![
            "What happened",
            "Steps to reproduce",
            "Expected result",
            "Actual result",
        ],
        "pull_request" => vec![
            "Reproduction",
            "Root cause",
            "Change",
            "Before and after",
            "Tests",
        ],
        "new_card" => vec![
            "Full hardware ID",
            "Card and laptop model",
            "Windows build",
            "Goal",
            "Field tests",
        ],
        _ => return Err("Choose issue, new_card or pull_request"),
    };
    let mut report = sections
        .iter()
        .map(|k| format!("### {k}\n\n"))
        .collect::<String>();
    let data = json!({"version":snapshot["version"],"protocols":snapshot["active_protocols"],
        "radio":snapshot["radio"],"findings":snapshot["findings"],"trace":snapshot["trace"]});
    report.push_str(&format!(
        "### Diagnostic report\n\n```json\n{}\n```\n",
        serde_json::to_string_pretty(&data).unwrap()
    ));
    Ok(json!({"repository":REPO,"kind":kind,"body":report,
        "search":format!("repo:{REPO} is:issue in:title,body"),
        "workflow":include_str!("report.md")}))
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
        assert!(credit(&a).unwrap()["reference"]
            .as_str()
            .unwrap()
            .contains("@contributor"));
        a["login"] = json!("robot[bot]");
        assert_eq!(credit(&a).unwrap()["reference"], "#15");
        a["merge_commit_sha"] = json!("b".repeat(40));
        assert!(credit(&a).is_err());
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
