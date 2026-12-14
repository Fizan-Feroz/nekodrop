// SPDX-License-Identifier: GPL-2.0-only
//! Shared text-patching and unified-diff helpers for `nekodrop-xtask`.

use std::fs;
use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eol {
    Lf,
    Crlf,
}

/// Reads a UTF-8 file, normalizing CRLF to LF for deterministic matching.
pub fn read_text(path: &Path) -> Result<(String, Eol)> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("{}: failed to read: {e}", path.display()))?;
    let eol = if raw.contains("\r\n") {
        Eol::Crlf
    } else {
        Eol::Lf
    };
    Ok((raw.replace("\r\n", "\n"), eol))
}

/// Writes a UTF-8 file using the requested line ending.
pub fn write_text(path: &Path, lf_text: &str, eol: Eol) -> Result<()> {
    let out = match eol {
        Eol::Lf => lf_text.to_string(),
        Eol::Crlf => lf_text.replace('\n', "\r\n"),
    };
    fs::write(path, out).map_err(|e| format!("{}: failed to write: {e}", path.display()))
}

/// Reads a UTF-8 file normalized to LF (equivalent to Python's `Path.read_text(encoding='utf-8')`).
pub fn read_lf(path: &Path) -> Result<String> {
    Ok(read_text(path)?.0)
}

fn normalize_lf(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\r') {
        std::borrow::Cow::Owned(s.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Replaces `old` with `new` exactly `expected` times; errors otherwise.
pub fn replace_count(text: &str, old: &str, new: &str, expected: usize, err: &str) -> Result<String> {
    let old = normalize_lf(old);
    let new = normalize_lf(new);
    let count = text.matches(old.as_ref()).count();
    if count != expected {
        return Err(err.to_string());
    }
    Ok(text.replace(old.as_ref(), new.as_ref()))
}

/// Replaces `old` with `new` exactly once; errors if count != 1.
pub fn replace_one(text: &str, old: &str, new: &str, err: &str) -> Result<String> {
    let old = normalize_lf(old);
    let new = normalize_lf(new);
    let count = text.matches(old.as_ref()).count();
    if count != 1 {
        return Err(err.to_string());
    }
    Ok(text.replacen(old.as_ref(), new.as_ref(), 1))
}

/// Idempotently applies a single anchor replacement to `path`.
pub fn patch_once(
    path: &Path,
    marker: &str,
    old: &str,
    new: &str,
    label: &str,
    script_hint: &str,
) -> Result<()> {
    let (text, eol) = read_text(path)?;
    let marker = normalize_lf(marker);
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    if text.contains(marker.as_ref()) {
        println!("{name}: {label} already patched");
        return Ok(());
    }
    let updated = replace_one(
        &text,
        old,
        new,
        &format!("{name}: anchor for {label} moved; update {script_hint}"),
    )?;
    write_text(path, &updated, eol)?;
    println!("{name}: {label}");
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    pub first_old_line: usize,
    pub old_lines: Vec<String>,
    pub new_lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub hunks: Vec<DiffHunk>,
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize)> {
    // @@ -<old_start>[,<old_count>] +<new_start>[,<new_count>] @@
    let rest = line.strip_prefix("@@ -")?;
    let (old_part, rest) = rest.split_once(" +")?;
    let (new_part, _) = rest.split_once(" @@")?;
    let (old_start_s, old_count_s) = match old_part.split_once(',') {
        Some((a, b)) => (a, Some(b)),
        None => (old_part, None),
    };
    let (_, new_count_s) = match new_part.split_once(',') {
        Some((a, b)) => (a, Some(b)),
        None => (new_part, None),
    };
    let first_old = old_start_s.parse::<usize>().ok()?;
    let old_count = match old_count_s {
        Some(s) => s.parse::<usize>().ok()?,
        None => 1,
    };
    let new_count = match new_count_s {
        Some(s) => s.parse::<usize>().ok()?,
        None => 1,
    };
    Some((first_old, old_count, new_count))
}

/// Parses a unified diff into per-file hunk lists (tolerant of CRLF checkouts).
pub fn parse_unified_diff(diff: &str, hint: &str) -> Result<Vec<FileDiff>> {
    let lines: Vec<&str> = diff
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut out: Vec<FileDiff> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.starts_with("--- ") {
            if i + 1 >= lines.len() || !lines[i + 1].starts_with("+++ ") {
                return Err(format!("{hint}: diff header without a +++ line"));
            }
            let raw_name = lines[i + 1][4..].trim();
            let name = raw_name.strip_prefix("b/").unwrap_or(raw_name).to_string();
            out.push(FileDiff {
                path: name,
                hunks: Vec::new(),
            });
            i += 2;
            continue;
        }
        if line.starts_with("@@ ") {
            let (first_old, mut left_old, mut left_new) = parse_hunk_header(line)
                .ok_or_else(|| format!("{hint}: unreadable hunk header: {line}"))?;
            let current = out
                .last_mut()
                .ok_or_else(|| format!("{hint}: hunk before file header: {line}"))?;
            let mut hunk = DiffHunk {
                first_old_line: first_old,
                old_lines: Vec::new(),
                new_lines: Vec::new(),
            };
            i += 1;
            while i < lines.len() && (left_old > 0 || left_new > 0) {
                let b = lines[i];
                if let Some(rest) = b.strip_prefix(' ') {
                    hunk.old_lines.push(rest.to_string());
                    hunk.new_lines.push(rest.to_string());
                    left_old = left_old.saturating_sub(1);
                    left_new = left_new.saturating_sub(1);
                } else if let Some(rest) = b.strip_prefix('-') {
                    hunk.old_lines.push(rest.to_string());
                    left_old = left_old.saturating_sub(1);
                } else if let Some(rest) = b.strip_prefix('+') {
                    hunk.new_lines.push(rest.to_string());
                    left_new = left_new.saturating_sub(1);
                } else if b.starts_with('\\') {
                    // "\ No newline at end of file"
                } else {
                    break;
                }
                i += 1;
            }
            current.hunks.push(hunk);
            continue;
        }
        i += 1;
    }
    Ok(out)
}

/// Applies parsed unified diffs to files under `root`, preserving each file's EOL.
pub fn apply_unified_diff(root: &Path, diff: &str, hint: &str) -> Result<()> {
    for file_diff in parse_unified_diff(diff, hint)? {
        let path = root.join(&file_diff.path);
        if !path.exists() {
            return Err(format!(
                "{}: {} is missing; run scripts/fetch-deps.ps1 first",
                hint, file_diff.path
            ));
        }
        let (text, eol) = read_text(&path)?;
        let lines: Vec<String> = text.split('\n').map(String::from).collect();
        let mut out: Vec<String> = Vec::with_capacity(lines.len() + 32);
        let mut pos = 0usize;
        for hunk in &file_diff.hunks {
            let at = hunk.first_old_line.saturating_sub(1);
            let end = at.saturating_add(hunk.old_lines.len());
            let found: &[String] = if at <= lines.len() && end <= lines.len() {
                &lines[at..end]
            } else if at < lines.len() {
                &lines[at..]
            } else {
                &[]
            };
            if found != hunk.old_lines.as_slice() {
                let first_diff = found
                    .iter()
                    .zip(hunk.old_lines.iter())
                    .position(|(a, b)| a != b);
                let detail = match first_diff {
                    Some(k) => format!(
                        ": expected {:?}, found {:?}",
                        hunk.old_lines[k], found[k]
                    ),
                    None => String::new(),
                };
                return Err(format!(
                    "{}: {} no longer matches at line {}{}; the pinned commit moved, update {}",
                    hint,
                    file_diff.path,
                    hunk.first_old_line + first_diff.unwrap_or(0),
                    detail,
                    hint
                ));
            }
            out.extend_from_slice(&lines[pos..at]);
            out.extend(hunk.new_lines.iter().cloned());
            pos = end;
        }
        out.extend_from_slice(&lines[pos..]);
        write_text(&path, &out.join("\n"), eol)?;
    }
    Ok(())
}

/// Locates the repository root starting from the manifest directory or cwd.
pub fn find_repo_root() -> Result<PathBuf> {
    if let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") {
        let p = PathBuf::from(manifest_dir);
        if let Some(root) = p.parent().and_then(Path::parent).and_then(Path::parent) {
            if root.join("rust").join("Cargo.toml").is_file() {
                return Ok(root.to_path_buf());
            }
        }
    }
    let compile_time = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent);
    if let Some(root) = compile_time {
        if root.join("rust").join("Cargo.toml").is_file() {
            return Ok(root.to_path_buf());
        }
    }
    let mut cur = std::env::current_dir().map_err(|e| format!("current_dir: {e}"))?;
    loop {
        if cur.join("rust").join("Cargo.toml").is_file() {
            return Ok(cur);
        }
        if !cur.pop() {
            return Err("could not locate nekodrop repository root".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_diff_applies_and_preserves_crlf() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("demo.txt");
        fs::write(&file, "line1\r\nline2\r\nline3\r\n").unwrap();
        let diff = "--- a/demo.txt\r\n+++ b/demo.txt\r\n@@ -1,3 +1,4 @@\r\n line1\r\n-line2\r\n+line2a\r\n+line2b\r\n line3";
        apply_unified_diff(dir.path(), diff, "test").unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "line1\r\nline2a\r\nline2b\r\nline3\r\n"
        );
    }

    #[test]
    fn unified_diff_reports_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("demo.txt");
        fs::write(&file, "line1\nWRONG\nline3\n").unwrap();
        let diff = "--- a/demo.txt\n+++ b/demo.txt\n@@ -1,3 +1,3 @@\n line1\n-line2\n+line2a\n line3";
        let err = apply_unified_diff(dir.path(), diff, "test").unwrap_err();
        assert!(err.contains("line 2"), "{err}");
    }
}
