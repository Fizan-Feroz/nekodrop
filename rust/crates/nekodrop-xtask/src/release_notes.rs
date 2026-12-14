// SPDX-License-Identifier: GPL-2.0-only
//! Extracts GitHub Release metadata and notes from `CHANGELOG.md`.

use crate::util::{read_lf, Result};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseNotes {
    pub name: String,
    pub prerelease: bool,
    pub body: String,
}

pub fn extract(changelog: &str, tag: &str) -> Result<ReleaseNotes> {
    let normalized = changelog.replace("\r\n", "\n");
    let prefix = format!("## {tag} (");
    let mut lines = normalized.lines();
    let mut kind: Option<String> = None;
    let mut body_lines: Vec<&str> = Vec::new();
    while let Some(line) = lines.next() {
        if let Some(rest) = line.strip_prefix(&prefix) {
            if let Some((k, "")) = rest.split_once(')') {
                kind = Some(k.to_string());
                for next in lines.by_ref() {
                    if next == "---" || next.starts_with("## v") {
                        break;
                    }
                    body_lines.push(next);
                }
                break;
            }
        }
    }
    let kind = kind.ok_or_else(|| format!("CHANGELOG.md has no \"## {tag} (...)\" section"))?;
    let body = format!("{}\n", body_lines.join("\n").trim());
    let lower = kind.to_ascii_lowercase();
    let stable = lower.starts_with("stable");
    let test = if lower.starts_with("alpha") {
        Some("Alpha")
    } else if lower.starts_with("beta") {
        Some("Beta")
    } else {
        None
    };
    let version = tag.strip_prefix('v').unwrap_or(tag);
    let name = if stable {
        format!("nekodrop {version} (Stable)")
    } else if let Some(t) = test {
        format!("{tag} ({t}, testing only)")
    } else {
        format!("{tag} (Preview)")
    };
    Ok(ReleaseNotes {
        name,
        prerelease: !stable,
        body,
    })
}

pub fn run(args: &[String]) -> Result<()> {
    let tag = args
        .first()
        .ok_or("usage: nekodrop-xtask release-notes <tag> [--changelog PATH] [--notes-out PATH] [--github-output PATH]")?;
    let mut changelog_path = PathBuf::from("CHANGELOG.md");
    let mut notes_out = PathBuf::from("notes.md");
    let mut github_output: Option<PathBuf> = std::env::var_os("GITHUB_OUTPUT").map(PathBuf::from);
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--changelog" if i + 1 < args.len() => {
                changelog_path = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--notes-out" if i + 1 < args.len() => {
                notes_out = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--github-output" if i + 1 < args.len() => {
                github_output = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            other => return Err(format!("unknown release-notes option: {other}")),
        }
    }
    let text = read_lf(&changelog_path)?;
    let mut notes = extract(&text, tag)?;
    if let Ok(repo) = std::env::var("GITHUB_REPOSITORY") {
        if !repo.is_empty() {
            notes.body.push_str(&format!(
                "\n[代码签名政策 / Code signing policy](https://github.com/{repo}/blob/main/docs/CODE-SIGNING.md)\n"
            ));
        }
    }
    fs::write(&notes_out, &notes.body)
        .map_err(|e| format!("{}: {e}", notes_out.display()))?;
    if let Some(out_path) = github_output {
        write_github_output(&out_path, &notes)?;
    } else {
        println!("name={}", notes.name);
        println!("prerelease={}", if notes.prerelease { "true" } else { "false" });
    }
    Ok(())
}

fn write_github_output(path: &Path, notes: &ReleaseNotes) -> Result<()> {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writeln!(f, "name={}", notes.name).map_err(|e| e.to_string())?;
    writeln!(
        f,
        "prerelease={}",
        if notes.prerelease { "true" } else { "false" }
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# Changelog

## v3.2.0 (Stable, 2026-12-14)

- Feature A
- Feature B

---

## v3.2.0-alpha (Alpha, 2026-12-13)

- Alpha note

## v3.1.9 (Preview, 2026-12-12)

- Preview note
";

    #[test]
    fn classifies_stable_alpha_and_preview() {
        let s = extract(SAMPLE, "v3.2.0").unwrap();
        assert_eq!(s.name, "nekodrop 3.2.0 (Stable)");
        assert!(!s.prerelease);
        assert_eq!(s.body, "- Feature A\n- Feature B\n");

        let a = extract(SAMPLE, "v3.2.0-alpha").unwrap();
        assert_eq!(a.name, "v3.2.0-alpha (Alpha, testing only)");
        assert!(a.prerelease);
        assert_eq!(a.body, "- Alpha note\n");

        let p = extract(SAMPLE, "v3.1.9").unwrap();
        assert_eq!(p.name, "v3.1.9 (Preview)");
        assert!(p.prerelease);
        assert_eq!(p.body, "- Preview note\n");
    }

    #[test]
    fn errors_when_tag_missing() {
        let err = extract(SAMPLE, "v9.9.9").unwrap_err();
        assert!(err.contains("v9.9.9"));
    }
}
