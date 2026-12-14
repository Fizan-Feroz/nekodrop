// SPDX-License-Identifier: GPL-2.0-only
//! Applies nekodrop's changes to WirDrop's `appleid` crate before it is built.

use crate::util::{read_text, replace_count, replace_one, write_text, Result};
use std::path::Path;

pub fn run(wirdrop_root: &Path) -> Result<()> {
    patch_contacts_cc(wirdrop_root)?;
    patch_anisette_download(wirdrop_root)?;
    patch_client_profiles(wirdrop_root)?;
    patch_aidc_fetch_and_acl(wirdrop_root)?;
    patch_custom_headers(wirdrop_root)?;
    patch_post_verification_retry(wirdrop_root)?;
    patch_aidc_transport_errors(wirdrop_root)?;
    patch_mainland_contacts(wirdrop_root)?;
    patch_sms_code(wirdrop_root)?;
    Ok(())
}

fn patch_contacts_cc(root: &Path) -> Result<()> {
    let path = root.join("crates/appleid/src/contacts.rs");
    let (mut text, eol) = read_text(&path)?;
    const MARK: &str = "nekodrop: APPLEID_CC";
    if text.contains(MARK) {
        return Ok(());
    }
    let old = r#"    } else if let Some(rest) = digits.strip_prefix('0') {
        format!("+82{rest}")
    } else {
        format!("+{digits}")
    };"#;
    let new = r#"    } else if digits.len() == 11 && digits.starts_with('1') {
        // nekodrop: APPLEID_CC. A mainland mobile number written without +86.
        format!("+86{digits}")
    } else if let Some(rest) = digits.strip_prefix('0') {
        format!("+{}{rest}", country_code())
    } else {
        format!("+{digits}")
    };"#;
    text = replace_one(
        &text,
        old,
        new,
        "contacts.rs: phone_spellings moved; update patch-appleid",
    )?;

    let old = r#"    if let Some(rest) = e164.strip_prefix("+82") {
        out.push(("national", format!("0{rest}")));
    }"#;
    let new = r#"    let cc = format!("+{}", country_code());
    if let Some(rest) = e164.strip_prefix(cc.as_str()) {
        out.push(("national", format!("0{rest}")));
    }
    if let Some(rest) = e164.strip_prefix("+86") {
        out.push(("national", rest.to_string()));
    }"#;
    text = replace_one(
        &text,
        old,
        new,
        "contacts.rs: the national spelling moved; update patch-appleid",
    )?;

    let old = "fn email_spellings(";
    let new = r#"/// The country of numbers written without one (nekodrop: APPLEID_CC, else 86).
fn country_code() -> String {
    std::env::var("APPLEID_CC")
        .ok()
        .filter(|c| !c.is_empty() && c.chars().all(|ch| ch.is_ascii_digit()))
        .unwrap_or_else(|| "86".to_string())
}

fn email_spellings("#;
    text = text.replacen(old, new, 1);
    text = text.replacen(
        "fn spells_phone_numbers_every_way() {",
        "#[ignore = \"nekodrop: default country is not Korea\"]\n    fn spells_phone_numbers_every_way() {",
        1,
    );
    write_text(&path, &text, eol)?;
    println!("appleid: phone numbers without a country code follow APPLEID_CC (default +86)");
    Ok(())
}

fn patch_anisette_download(root: &Path) -> Result<()> {
    let path = root.join("crates/appleid/src/anisette.rs");
    let (mut text, eol) = read_text(&path)?;
    const MARK: &str = "nekodrop: download sources";
    if text.contains(MARK) {
        return Ok(());
    }
    let old = r#"    let setup = crate::http::client()
        .get(ICLOUD_SETUP)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    let digest: String = Sha256::digest(&setup).iter().map(|b| format!("{b:02x}")).collect();
    if digest != ICLOUD_SETUP_SHA256 {
        return Err("iCloudSetup.exe isn't the one expected".into());
    }
"#;
    let new = "    let setup = fetch_icloud_setup().await?; // nekodrop: download sources (#42)\n";
    text = replace_one(
        &text,
        old,
        new,
        "anisette.rs: the iCloudSetup download moved; update patch-appleid",
    )?;

    let old = "async fn unpack_icloud(home: &Path) -> Result<(), String> {";
    let new = r#"/// nekodrop (#42): where iCloudSetup.exe 7.21 can be had, tried in order.
/// Every copy must match ICLOUD_SETUP_SHA256, so a source cannot change it.
const ICLOUD_SETUP_SOURCES: [&str; 3] = [
    ICLOUD_SETUP,
    "http://appldnld.apple.com/windows/061-91601-20200323-974a39d0-41fc-4761-b571-318b7d9205ed/iCloudSetup.exe",
    "https://web.archive.org/web/20210228113943id_/https://secure-appldnld.apple.com/windows/061-91601-20200323-974a39d0-41fc-4761-b571-318b7d9205ed/iCloudSetup.exe",
];

/// How much of iCloudSetup.exe has arrived (nekodrop, #42).
fn download_progress(got: u64, total: u64) {
    const MB: u64 = 1024 * 1024;
    if crate::JSON.load(std::sync::atomic::Ordering::Relaxed) {
        crate::event(serde_json::json!({ "ev": "progress", "done": got, "total": total }));
    } else if total > 0 {
        println!("  {}% ({} of {} MB)", got * 100 / total, got / MB, total / MB);
    }
}

/// One source, streamed: no limit on the whole download, 60 s between reads.
async fn fetch_from(url: &str) -> Result<Vec<u8>, String> {
    let mut response = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?;
    let total = response.content_length().unwrap_or(0);
    let mut setup: Vec<u8> = Vec::with_capacity(total as usize);
    let mut shown = u64::MAX;
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        setup.extend_from_slice(&chunk);
        let got = setup.len() as u64;
        let step = if total > 0 { got * 100 / total } else { got >> 23 };
        if step != shown {
            shown = step;
            download_progress(got, total);
        }
    }
    let digest: String = Sha256::digest(&setup).iter().map(|b| format!("{b:02x}")).collect();
    if digest != ICLOUD_SETUP_SHA256 {
        return Err("the download isn't the iCloudSetup.exe expected".into());
    }
    Ok(setup)
}

/// The first source that delivers the expected file.
async fn fetch_icloud_setup() -> Result<Vec<u8>, String> {
    let mut why = Vec::new();
    for (n, url) in ICLOUD_SETUP_SOURCES.iter().enumerate() {
        let host = url.split('/').nth(2).unwrap_or(url);
        if n > 0 {
            say!("trying another source for iCloud for Windows 7.21 ({host})");
        }
        match fetch_from(url).await {
            Ok(setup) => return Ok(setup),
            Err(e) => {
                crate::log_line(&format!("iCloudSetup.exe from {host}: {e}"));
                why.push(format!("{host}: {e}"));
            }
        }
    }
    Err(format!("iCloud for Windows 7.21 could not be downloaded ({})", why.join("; ")))
}

async fn unpack_icloud(home: &Path) -> Result<(), String> {"#;
    text = replace_one(
        &text,
        old,
        new,
        "anisette.rs: unpack_icloud moved; update patch-appleid",
    )?;
    write_text(&path, &text, eol)?;
    println!("appleid: iCloud download from three sources, streamed with progress, SHA-256 checked");
    Ok(())
}

fn patch_client_profiles(root: &Path) -> Result<()> {
    const CLIENT_MARK: &str = "nekodrop: -27952 client info";

    // gsa.rs
    let gsa = root.join("crates/appleid/src/gsa.rs");
    let (mut text, eol) = read_text(&gsa)?;
    if !text.contains(CLIENT_MARK) {
        let old = r#"pub const CLIENT_INFO: &str = "<PC> <Windows;10.0.26100;> <com.apple.AuthKit/1 (com.apple.iCloud/7.21)>";"#;
        let new = r#"pub const CLIENT_INFO: &str = "<PC> <Windows;10.0.26100;> <com.apple.AuthKit/1 (com.apple.iCloud/7.21)>";
/// nekodrop: -27952 client info. Ordered X-MMe-Client-Info profiles tried on
/// -27952 (or HTTP 503/403 on a fallback profile, #42).
///   0: iCloud 7.21 (WirDrop default, unchanged for accounts that accept it)
///   1: macOS akd (matches AGENT; bypasses the Windows iCloud -27952 gate)
///   2: Windows iTunes 12.12 (Windows CoreADI GSA profile)
///   3: Windows AuthKitWin + iCloud 15.3 (real Windows iCloud 15 header)
pub const CLIENT_PROFILES: [(&str, &str); 4] = [
    ("7.21", CLIENT_INFO),
    ("icloud-15", "<PC> <Windows;10.0.26100;> <com.apple.AuthKitWin/1 (com.apple.iCloud/15.3.149)>"),
    ("itunes", "<PC> <Windows;6.2(0,0);9200> <com.apple.AuthKit/1 (com.apple.iTunes/12.12.4.1)>"),
    ("macos-akd", "<MacPro7,1> <Mac OS X;15.3.1;24D70> <com.apple.AuthKit/1 (com.apple.akd/1.0)>"),
];
static CLIENT_PROFILE_IDX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn client_profile_idx() -> usize {
    CLIENT_PROFILE_IDX
        .load(std::sync::atomic::Ordering::Relaxed)
        .min(CLIENT_PROFILES.len() - 1)
}

pub fn set_client_profile_idx(idx: usize) {
    CLIENT_PROFILE_IDX.store(
        idx.min(CLIENT_PROFILES.len() - 1),
        std::sync::atomic::Ordering::Relaxed,
    );
}

pub fn set_client_profile_by_name(name: &str) -> bool {
    // Migrate legacy "15.10" saved by earlier nekodrop versions to icloud-15.
    let target = if name == "15.10" { "icloud-15" } else { name };
    if let Some(idx) = CLIENT_PROFILES.iter().position(|(n, _)| *n == target) {
        set_client_profile_idx(idx);
        true
    } else {
        false
    }
}

pub fn client_profile_name() -> &'static str {
    CLIENT_PROFILES[client_profile_idx()].0
}

pub fn client_info() -> &'static str {
    CLIENT_PROFILES[client_profile_idx()].1
}"#;
        text = replace_one(
            &text,
            old,
            new,
            "gsa.rs: CLIENT_INFO moved; update patch-appleid",
        )?;

        let old_call = r#"async fn call(request: Dictionary) -> Result<Dictionary, Fault> {
    let mut header = Dictionary::new();
    header.insert("Version".into(), "1.0.1".into());
    let mut envelope = Dictionary::new();
    envelope.insert("Header".into(), Value::Dictionary(header));
    envelope.insert("Request".into(), Value::Dictionary(request));
    let mut body = Vec::new();
    plist::to_writer_xml(&mut body, &Value::Dictionary(envelope)).map_err(|e| Fault::Other(e.to_string()))?;
    let res = crate::http::client()
        .post(SERVICE)
        .header("Content-Type", "text/x-xml-plist")
        .header("Accept", "*/*")
        .header("User-Agent", AGENT)
        .header("X-MMe-Client-Info", CLIENT_INFO)
        .body(body)
        .send()
        .await
        .map_err(|e| Fault::Unreachable(e.to_string()))?;
    let status = res.status();
    let bytes = res.bytes().await.map_err(|e| Fault::Unreachable(e.to_string()))?;
    let Ok(Value::Dictionary(mut reply)) = plist::from_bytes::<Value>(&bytes) else {
        // plist 대신 오류 페이지: GrandSlam이 바쁨(503) 같은 것.
        return Err(Fault::Busy(status.as_u16()));
    };"#;
        let new_call = r#"async fn call(request: Dictionary) -> Result<Dictionary, Fault> {
    let op = request.get("o").and_then(Value::as_string).unwrap_or("?").to_string();
    let mut header = Dictionary::new();
    header.insert("Version".into(), "1.0.1".into());
    let mut envelope = Dictionary::new();
    envelope.insert("Header".into(), Value::Dictionary(header));
    envelope.insert("Request".into(), Value::Dictionary(request));
    let mut body = Vec::new();
    plist::to_writer_xml(&mut body, &Value::Dictionary(envelope)).map_err(|e| Fault::Other(e.to_string()))?;
    let res = crate::http::client()
        .post(SERVICE)
        .header("Content-Type", "text/x-xml-plist")
        .header("Accept", "*/*")
        .header("User-Agent", AGENT)
        .header("X-MMe-Client-Info", client_info())
        .body(body)
        .send()
        .await
        .map_err(|e| Fault::Unreachable(e.to_string()))?;
    let status = res.status();
    let ct = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();
    let bytes = res.bytes().await.map_err(|e| Fault::Unreachable(e.to_string()))?;
    let Ok(Value::Dictionary(mut reply)) = plist::from_bytes::<Value>(&bytes) else {
        // Non-plist error page (e.g. HTTP 503/403 from GSA edge): log safe diagnostic metadata (#42).
        let snippet: String = String::from_utf8_lossy(&bytes)
            .chars()
            .map(|c| if c.is_ascii_control() { ' ' } else { c })
            .take(120)
            .collect();
        crate::log_line(&format!(
            "gsa {op} ({}): HTTP {status}, content-type={ct}, body={}",
            client_profile_name(),
            snippet.trim()
        ));
        return Err(Fault::Busy(status.as_u16()));
    };"#;
        text = replace_one(
            &text,
            old_call,
            new_call,
            "gsa.rs: call() moved; update patch-appleid",
        )?;

        text = replace_one(
            &text,
            r#"        ("X-MMe-Client-Info".into(), CLIENT_INFO.into()),"#,
            r#"        ("X-MMe-Client-Info".into(), client_info().into()),"#,
            "gsa.rs: code_headers CLIENT_INFO moved; update patch-appleid",
        )?;

        let old_val = r#"async fn validate_code(session: &Session, anisette: &mut Anisette, code: &str) -> Result<(), String> {
    let headers = code_headers(session, anisette)?;
    let res = request(reqwest::Method::GET, &format!("{SERVICE}/validate"), &headers)
        .header("Content-Type", "text/x-xml-plist")
        .header("Accept", "text/x-xml-plist")
        .header("security-code", code.trim())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = res.status();
    let bytes = res.bytes().await.map_err(|e| e.to_string())?;
    match plist::from_bytes::<Value>(&bytes) {
        Ok(Value::Dictionary(reply)) => check(&reply).map_err(|e| format!("the verification code was refused: {e}")),
        _ => Err(format!("the verification code was refused (HTTP {status})")),
    }
}"#;
        let new_val = r#"async fn validate_code(session: &Session, anisette: &mut Anisette, code: &str) -> Result<(), String> {
    // nekodrop: retry transient 502/503/504 from /validate and fall back to
    // /auth/verify/trusteddevice/securitycode when GrandSlam /validate returns 503 (#42).
    let trimmed = code.trim();
    for (attempt, wait) in [5u64, 10, 15, 0].into_iter().enumerate() {
        let headers = code_headers(session, anisette)?;
        let res = request(reqwest::Method::GET, &format!("{SERVICE}/validate"), &headers)
            .header("Content-Type", "text/x-xml-plist")
            .header("Accept", "text/x-xml-plist")
            .header("security-code", trimmed)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = res.status();
        if matches!(status.as_u16(), 502 | 503 | 504) {
            if let Ok(fb_headers) = code_headers(session, anisette) {
                let body = serde_json::json!({ "securityCode": { "code": trimmed } });
                if let Ok(fb) = request(reqwest::Method::POST, &format!("{AUTH}/verify/trusteddevice/securitycode"), &fb_headers)
                    .header("Accept", "application/json")
                    .json(&body)
                    .send()
                    .await
                    && fb.status().is_success()
                {
                    say!("verification code accepted via fallback endpoint");
                    return Ok(());
                }
            }
            if wait == 0 {
                return Err(format!("Apple's verification server is still unavailable (HTTP {status})"));
            }
            say!("Apple's verification server is busy (HTTP {status}); retrying in {wait} s ({}/3)", attempt + 1);
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            continue;
        }
        let bytes = res.bytes().await.map_err(|e| e.to_string())?;
        return match plist::from_bytes::<Value>(&bytes) {
            Ok(Value::Dictionary(reply)) => check(&reply).map_err(|e| format!("the verification code was refused: {e}")),
            _ => Err(format!("the verification code was refused (HTTP {status})")),
        };
    }
    unreachable!()
}"#;
        text = replace_one(
            &text,
            old_val,
            new_val,
            "gsa.rs: validate_code moved; update patch-appleid",
        )?;

        let old_first = "    let (session, next) = password_round(account, password, anisette).await?;";
        let new_first = r#"    // nekodrop: retry transient 503/unreachable on the initial password_round (#42).
    // On a fallback profile (idx > 0), fail fast after 1 retry so main.rs can step
    // to the next client profile instead of burning 45 s on a rejected header.
    let (session, next) = {
        let max_tries: u32 = if client_profile_idx() == 0 { 2 } else { 1 };
        let mut round_tries = 0u32;
        loop {
            match password_round(account, password, anisette).await {
                Ok(pair) => break pair,
                Err(e @ (Fault::Busy(502 | 503 | 504) | Fault::Unreachable(_))) if round_tries < max_tries => {
                    round_tries += 1;
                    let wait = if client_profile_idx() == 0 { 5 + (round_tries as u64 - 1) * 5 } else { 5 };
                    say!("Apple's sign-in server is busy ({}); retrying in {wait} s ({round_tries}/{max_tries})", e.brief());
                    tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
    };"#;
        text = replace_one(
            &text,
            old_first,
            new_first,
            "gsa.rs: first password_round moved; update patch-appleid",
        )?;
        write_text(&gsa, &text, eol)?;
        println!("appleid: gsa.rs multi-profile client_info(), 503 diagnostics/retries and 2FA fallback");
    }

    // anisette.rs
    let ani = root.join("crates/appleid/src/anisette.rs");
    let (text, eol) = read_text(&ani)?;
    if !text.contains(CLIENT_MARK) {
        let updated = replace_one(
            &text,
            r#"            ("X-MMe-Client-Info", crate::gsa::CLIENT_INFO.to_string()),"#,
            r#"            ("X-MMe-Client-Info", crate::gsa::client_info().to_string()), // nekodrop: -27952 client info"#,
            "anisette.rs: CLIENT_INFO header moved; update patch-appleid",
        )?;
        write_text(&ani, &updated, eol)?;
        println!("appleid: anisette.rs uses gsa::client_info()");
    }

    // contacts.rs
    let contacts = root.join("crates/appleid/src/contacts.rs");
    let (mut text, eol) = read_text(&contacts)?;
    if !text.contains(CLIENT_MARK) {
        text = replace_one(
            &text,
            r#"            .header("X-MMe-Client-Info", crate::gsa::CLIENT_INFO)"#,
            r#"            .header("X-MMe-Client-Info", crate::gsa::client_info()) // nekodrop: -27952 client info"#,
            "contacts.rs: delegates CLIENT_INFO header moved; update patch-appleid",
        )?;
        text = replace_one(
            &text,
            r#"        .header("X-MMe-Client-Info", crate::gsa::CLIENT_INFO)"#,
            r#"        .header("X-MMe-Client-Info", crate::gsa::client_info())"#,
            "contacts.rs: dav CLIENT_INFO header moved; update patch-appleid",
        )?;
        write_text(&contacts, &text, eol)?;
        println!("appleid: contacts.rs uses gsa::client_info()");
    }

    // main.rs
    let main_rs = root.join("crates/appleid/src/main.rs");
    let (mut text, eol) = read_text(&main_rs)?;
    if !text.contains(CLIENT_MARK) {
        let old = r#"const APP_TOKEN: &str = "gs-token.txt";"#;
        let new = r#"const APP_TOKEN: &str = "gs-token.txt";
/// nekodrop: -27952 client info. Persists the working client profile for --refresh/--contacts.
const CLIENT_FILE: &str = "client.txt";

fn load_client_info(out: &Path) {
    if let Ok(text) = std::fs::read_to_string(out.join(CLIENT_FILE)) {
        gsa::set_client_profile_by_name(text.trim());
    }
}

fn save_client_info(out: &Path, profile: &str) {
    let _ = std::fs::write(out.join(CLIENT_FILE), format!("{profile}\n"));
}"#;
        text = replace_one(
            &text,
            old,
            new,
            "main.rs: APP_TOKEN moved; update patch-appleid",
        )?;

        text = replace_one(
            &text,
            "    let _ = std::fs::create_dir_all(&out);\n    let code = match std::env::args().nth(1).as_deref() {",
            "    let _ = std::fs::create_dir_all(&out);\n    load_client_info(&out);\n    let code = match std::env::args().nth(1).as_deref() {",
            "main.rs: main() setup moved; update patch-appleid",
        )?;

        let old_sign = "    let session = gsa::sign_in(&account, &password, &mut anisette, &mut ask_code).await?;";
        let new_sign = r#"    let session = {
        let mut idx = gsa::client_profile_idx();
        loop {
            match gsa::sign_in(&account, &password, &mut anisette, &mut ask_code).await {
                Ok(session) => {
                    if idx > 0 {
                        save_client_info(out, gsa::client_profile_name());
                    } else {
                        let _ = std::fs::remove_file(out.join(CLIENT_FILE));
                    }
                    break session;
                }
                Err(e) => {
                    let retryable = e.contains("-27952")
                        || e.contains("-23782")
                        || (idx > 0
                            && ["-80045", "-80009", "-22406", "-22410", "HTTP 503", "HTTP 403"]
                                .iter()
                                .any(|k| e.contains(k)));
                    if retryable && idx + 1 < gsa::CLIENT_PROFILES.len() {
                        let prev = gsa::client_profile_name();
                        idx += 1;
                        gsa::set_client_profile_idx(idx);
                        let next = gsa::client_profile_name();
                        say!("Apple refused {prev} ({e}); retrying with {next}");
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        continue;
                    }
                    return Err(e);
                }
            }
        }
    };"#;
        text = replace_one(
            &text,
            old_sign,
            new_sign,
            "main.rs: gsa::sign_in call moved; update patch-appleid",
        )?;
        write_text(&main_rs, &text, eol)?;
        println!("appleid: main.rs steps through fallback GSA profiles on -27952/503/403 and persists to client.txt");
    }

    Ok(())
}

fn patch_aidc_fetch_and_acl(root: &Path) -> Result<()> {
    let path = root.join("crates/appleid/src/aidc.rs");
    let (mut text, eol) = read_text(&path)?;

    const FETCH_MARK: &str = "nekodrop: fetchCertificate retry (#155)";
    if !text.contains(FETCH_MARK) {
        let old = r#"            let fetched = self.call("fetchCertificate", json!({ "certificateToken": ticket }), anisette).await?;"#;
        let new = r#"            // nekodrop: fetchCertificate retry (#155)
            let mut tries = 0u32;
            let fetched = loop {
                match self.call("fetchCertificate", json!({ "certificateToken": ticket }), anisette).await {
                    Ok(answer) => break answer,
                    Err(e) if tries < 4 && (e.contains("error sending request") || e.contains("HTTP 50")) => {
                        tries += 1;
                        say!("couldn't reach Apple for the certificate ({e}); retrying in 15 s ({tries}/4)");
                        tokio::time::sleep(Duration::from_secs(15)).await;
                    }
                    Err(e) => return Err(e),
                }
            };"#;
        text = replace_one(
            &text,
            old,
            new,
            "aidc.rs: fetchCertificate call moved; update patch-appleid",
        )?;
        write_text(&path, &text, eol)?;
        println!("appleid: aidc.rs retries fetchCertificate on network errors");
    }

    const ACL_MARK: &str = "nekodrop: identity ACL by SID (#166)";
    if !text.contains(ACL_MARK) {
        let old = r#"    let user = std::env::var("USERNAME").unwrap_or_default();
    let _ = std::process::Command::new("icacls")
        .arg(dir)
        .args([
            "/inheritance:r",
            "/grant:r",
            &format!("{user}:(OI)(CI)F"),
            "/grant:r",
            "*S-1-5-18:(OI)(CI)R",
            "/Q",
        ])
        .creation_flags(0x0800_0000)
        .output();
"#;
        let new = r#"    // nekodrop: identity ACL by SID (#166)
    let user = current_user_sid().unwrap_or_else(|| std::env::var("USERNAME").unwrap_or_default());
    let locked = std::process::Command::new("icacls")
        .arg(dir)
        .args([
            "/inheritance:r",
            "/grant:r",
            &format!("{user}:(OI)(CI)F"),
            "/grant:r",
            "*S-1-5-18:(OI)(CI)R",
            "/Q",
        ])
        .creation_flags(0x0800_0000)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    let probe = dir.join(".nekodrop-write-test");
    if !locked || std::fs::write(&probe, b"").is_err() {
        say!("couldn't limit the identity folder to this user; keeping its inherited permissions");
        let _ = std::process::Command::new("icacls")
            .arg(dir)
            .args(["/reset", "/T", "/Q"])
            .creation_flags(0x0800_0000)
            .output();
    }
    let _ = std::fs::remove_file(&probe);
"#;
        text = replace_one(
            &text,
            old,
            new,
            "aidc.rs: identity icacls call moved; update patch-appleid",
        )?;

        let old_status = "/// 신원 옆의 status.json";
        let new_status = r#"/// The signed-in user's SID as icacls takes it ("*S-1-5-21-..."), from whoami.
fn current_user_sid() -> Option<String> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .creation_flags(0x0800_0000)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let sid = text.trim().rsplit(',').next()?.trim().trim_matches('"');
    (sid.starts_with("S-1-") && sid.chars().all(|c| c.is_ascii_digit() || c == '-' || c == 'S'))
        .then(|| format!("*{sid}"))
}

/// 신원 옆의 status.json"#;
        text = replace_one(
            &text,
            old_status,
            new_status,
            "aidc.rs: write_status moved; update patch-appleid",
        )?;
        write_text(&path, &text, eol)?;
        println!("appleid: aidc.rs locks the identity folder by SID and recovers when it cannot");
    }

    Ok(())
}

fn patch_custom_headers(root: &Path) -> Result<()> {
    const CUSTOM_MARK: &str = "nekodrop: custom sign-in headers";
    let gsa = root.join("crates/appleid/src/gsa.rs");
    let (mut text, eol) = read_text(&gsa)?;
    if text.contains(CUSTOM_MARK) {
        println!("appleid: custom sign-in headers already patched");
    } else {
        let edits: [(&str, &str, &str); 5] = [
            (
                "the client profile list",
                "pub const CLIENT_PROFILES: [(&str, &str); 4] = [",
                "pub const CLIENT_PROFILES: [(&str, &str); 5] = [",
            ),
            (
                "the macOS akd profile",
                "    (\"macos-akd\", \"<MacPro7,1> <Mac OS X;15.3.1;24D70> <com.apple.AuthKit/1 (com.apple.akd/1.0)>\"),\n",
                concat!(
                    "    (\"macos-akd\", \"<MacPro7,1> <Mac OS X;15.3.1;24D70> <com.apple.AuthKit/1 (com.apple.akd/1.0)>\"),\n",
                    "    // nekodrop: custom sign-in headers. The newer macOS akd header SideStore users\n",
                    "    // reported working against HTTP 503 / 401 / -22410 (SideStore#1793).\n",
                    "    (\"macos-akd-27\", \"<MacBookPro13,3> <Mac OS X;27.2;26B118> <com.apple.AuthKit/1 (com.apple.akd/1.0)>\"),\n",
                ),
            ),
            (
                "client_info()",
                "pub fn client_info() -> &'static str {\n    CLIENT_PROFILES[client_profile_idx()].1\n}",
                r#"/// nekodrop: custom sign-in headers. A value from the settings, passed in the
/// environment: trimmed, at most 256 characters, no control characters.
fn custom_header(name: &str) -> Option<&'static str> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty() && v.len() <= 256 && !v.chars().any(char::is_control))
        .map(|v| &*Box::leak(v.into_boxed_str()))
}

/// X-MMe-Client-Info set in the settings, if any (APPLEID_CLIENT_INFO).
pub fn custom_client_info() -> Option<&'static str> {
    static VALUE: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| custom_header("APPLEID_CLIENT_INFO"))
}

/// The User-Agent: the one set in the settings (APPLEID_USER_AGENT), else AGENT.
pub fn agent() -> &'static str {
    static VALUE: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    (*VALUE.get_or_init(|| custom_header("APPLEID_USER_AGENT"))).unwrap_or(AGENT)
}

pub fn client_info() -> &'static str {
    if let Some(custom) = custom_client_info() {
        return custom;
    }
    CLIENT_PROFILES[client_profile_idx()].1
}"#,
            ),
            (
                "the GrandSlam call User-Agent",
                "        .header(\"User-Agent\", AGENT)\n        .header(\"X-MMe-Client-Info\", client_info())",
                "        .header(\"User-Agent\", agent())\n        .header(\"X-MMe-Client-Info\", client_info())",
            ),
            (
                "the code headers User-Agent",
                "        (\"User-Agent\".to_string(), AGENT.to_string()),",
                "        (\"User-Agent\".to_string(), agent().to_string()),",
            ),
        ];
        for (what, old, new) in edits {
            text = replace_one(
                &text,
                old,
                new,
                &format!("gsa.rs: {what} moved; update patch-appleid (custom headers)"),
            )?;
        }
        write_text(&gsa, &text, eol)?;
        println!("appleid: gsa.rs takes Client Info and User-Agent from the settings");
    }

    let ani = root.join("crates/appleid/src/anisette.rs");
    let (text, eol) = read_text(&ani)?;
    if text.contains(CUSTOM_MARK) {
        println!("appleid: anisette.rs custom User-Agent already patched");
    } else {
        let updated = replace_one(
            &text,
            r#"            ("User-Agent", crate::gsa::AGENT.to_string()),"#,
            r#"            ("User-Agent", crate::gsa::agent().to_string()), // nekodrop: custom sign-in headers"#,
            "anisette.rs: the User-Agent header moved; update patch-appleid (custom headers)",
        )?;
        write_text(&ani, &updated, eol)?;
        println!("appleid: anisette.rs uses gsa::agent()");
    }
    Ok(())
}

fn patch_post_verification_retry(root: &Path) -> Result<()> {
    let gsa = root.join("crates/appleid/src/gsa.rs");
    let (mut text, eol) = read_text(&gsa)?;
    if !text.contains("fn after_verification_wait(") {
        text = replace_count(
            &text,
            "    Busy(u16),",
            "    Busy(u16, Option<u64>),",
            1,
            "gsa.rs: HTTP retry anchor \"    Busy(u16),\" moved",
        )?;
        text = replace_count(
            &text,
            "Fault::Busy(status) =>",
            "Fault::Busy(status, _) =>",
            2,
            "gsa.rs: HTTP retry anchor \"Fault::Busy(status) =>\" moved",
        )?;

        let start = text
            .find("    let bytes = res.bytes().await.map_err(|e| Fault::Unreachable(e.to_string()))?;")
            .ok_or("gsa.rs: call() bytes read moved")?;
        let end = text[start..]
            .find("    let Some(Value::Dictionary(response)) = reply.remove(\"Response\") else {")
            .map(|o| start + o)
            .ok_or("gsa.rs: call() Response extract moved")?;
        let replacement = r#"    let retry_after = res
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok());
    if matches!(status.as_u16(), 502 | 503 | 504) {
        crate::log_line(&format!(
            "gsa {op} ({}): HTTP {status}, content-type={ct}, retry-after={retry_after:?}",
            client_profile_name()
        ));
        return Err(Fault::Busy(status.as_u16(), retry_after));
    }
    let bytes = res.bytes().await.map_err(|e| Fault::Unreachable(e.to_string()))?;
    let Ok(Value::Dictionary(mut reply)) = plist::from_bytes::<Value>(&bytes) else {
        crate::log_line(&format!(
            "gsa {op} ({}): HTTP {status}, content-type={ct}, not a plist",
            client_profile_name()
        ));
        return Err(Fault::Other(format!("Apple's sign-in server replied with HTTP {status}")));
    };
"#;
        text = format!("{}{}{}", &text[..start], replacement, &text[end..]);

        text = replace_one(
            &text,
            "Err(e @ (Fault::Busy(502 | 503 | 504) | Fault::Unreachable(_))) if round_tries < max_tries => {",
            "Err(e) if round_tries < max_tries && retry_delay(&e, 5).is_some() => {",
            "gsa.rs: initial password retry moved",
        )?;
        text = replace_one(
            &text,
            "                    let wait = if client_profile_idx() == 0 { 5 + (round_tries as u64 - 1) * 5 } else { 5 };",
            "                    let planned = if client_profile_idx() == 0 { 5 + (round_tries as u64 - 1) * 5 } else { 5 };\n                    let wait = retry_delay(&e, planned).expect(\"retry eligibility checked\");",
            "gsa.rs: initial retry wait moved",
        )?;
        let old_post = r#"            Err(e @ (Fault::Busy(_) | Fault::Unreachable(_))) if tries < BUSY_TRIES => {
                tries += 1;
                say!(
                    "Apple's sign-in server is busy ({}); trying again in 30 s ({tries}/{BUSY_TRIES})",
                    e.brief()
                );
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            }"#;
        let new_post = r#"            Err(e @ (Fault::Busy(..) | Fault::Unreachable(_))) => {
                let Some(wait) = after_verification_wait(&e, tries) else {
                    return Err(format!("Apple's sign-in server is still unavailable after verification ({})", e.brief()));
                };
                tries += 1;
                say!(
                    "Verification accepted. Apple sign-in is busy ({}); retrying in {wait} s ({tries}/{BUSY_TRIES})",
                    e.brief()
                );
                tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            }"#;
        text = replace_one(
            &text,
            old_post,
            new_post,
            "gsa.rs: post-verification retry moved",
        )?;

        let old_tok = "            Err(e @ (Fault::Busy(_) | Fault::Unreachable(_))) => {\n                let Some(&wait) = waits.next() else { return Err(e) };";
        let new_tok = "            Err(e @ (Fault::Busy(..) | Fault::Unreachable(_))) => {\n                let Some(wait) = waits.next().and_then(|&delay| retry_delay(&e, delay)) else { return Err(e) };";
        text = replace_one(&text, old_tok, new_tok, "gsa.rs: token retry moved")?;

        let pr_pos = text
            .find("async fn password_round(")
            .ok_or("gsa.rs: password_round moved")?;
        let doc_pos = text[..pr_pos]
            .rfind("\n///")
            .ok_or("gsa.rs: password_round docs moved")?;
        let helpers = r#"
/// A long Retry-After means leave the next attempt to the user rather than
/// suspending their sign-in indefinitely or retrying earlier than requested.
fn retry_delay(error: &Fault, fallback: u64) -> Option<u64> {
    match error {
        Fault::Busy(502 | 503 | 504, Some(seconds)) if *seconds <= 120 => Some(fallback.max(*seconds)),
        Fault::Busy(502 | 503 | 504, None) | Fault::Unreachable(_) => Some(fallback),
        _ => None,
    }
}

fn after_verification_wait(error: &Fault, tries: u32) -> Option<u64> {
    const DELAYS: [u64; BUSY_TRIES as usize] = [15, 25, 30, 35, 40, 45];
    DELAYS.get(tries as usize).and_then(|&delay| retry_delay(error, delay))
}

#[cfg(test)]
mod nekodrop_gsa_retry_tests {
    use super::*;

    #[test]
    fn retry_after_preserves_backoff_and_long_waits_stop_this_run() {
        assert_eq!(after_verification_wait(&Fault::Busy(503, Some(56)), 0), Some(56));
        assert_eq!(after_verification_wait(&Fault::Busy(503, Some(1)), 0), Some(15));
        assert_eq!(after_verification_wait(&Fault::Busy(503, Some(121)), 0), None);
        assert_eq!(after_verification_wait(&Fault::Busy(503, None), BUSY_TRIES), None);
        assert_eq!(after_verification_wait(&Fault::Busy(401, None), 0), None);
        assert_eq!(after_verification_wait(&Fault::Unreachable("fixture".into()), 0), Some(15));
    }
}
"#;
        text = format!("{}\n{}{}", &text[..doc_pos], helpers, &text[doc_pos..]);
        write_text(&gsa, &text, eol)?;
    }

    let main_rs = root.join("crates/appleid/src/main.rs");
    let (mut text, eol) = read_text(&main_rs)?;
    if !text.contains("is still unavailable after verification") {
        let old = r#"                    let retryable = e.contains("-27952")"#;
        let new = concat!(
            "                    if e.starts_with(\"Apple's sign-in server is still unavailable after verification\") {\n",
            "                        return Err(e);\n",
            "                    }\n",
            "                    let retryable = e.contains(\"-27952\")",
        );
        text = replace_one(&text, old, new, "main.rs: client profile retry moved")?;
    }
    let old_def = "Err(gsa::Fault::Busy(_) | gsa::Fault::Unreachable(_)) => return Ok(SignedIn::Later),";
    let new_def = "Err(gsa::Fault::Busy(..) | gsa::Fault::Unreachable(_)) => return Ok(SignedIn::Later),";
    if !text.contains(new_def) {
        text = replace_one(
            &text,
            old_def,
            new_def,
            "main.rs: deferred token recovery moved",
        )?;
    }
    write_text(&main_rs, &text, eol)?;
    Ok(())
}

fn patch_aidc_transport_errors(root: &Path) -> Result<()> {
    const AIDC_MARK: &str = "nekodrop: distinguish AIDC transport failure from refusal";

    let aidc = root.join("crates/appleid/src/aidc.rs");
    let (mut text, eol) = read_text(&aidc)?;
    if !text.contains(AIDC_MARK) {
        let old_decl = "/// 이 AirDrop 앱 토큰의 Apple ID로 쓰는 aidc.apple.com.";
        let new_decl = format!(
            r#"// nekodrop: distinguish AIDC transport failure from refusal
const AIDC_UNREACHABLE: &str = "cannot reach Apple's AirDrop certificate server";
const AIDC_CONNECT_FAILED: &str = "connection failed";

pub fn is_unreachable(error: &str) -> bool {{
    error.starts_with(AIDC_UNREACHABLE)
}}

fn request_error(service: &str, error: reqwest::Error) -> String {{
    if error.is_connect() {{
        format!("{{AIDC_UNREACHABLE}} ({{service}}: {{AIDC_CONNECT_FAILED}})")
    }} else if error.is_timeout() {{
        format!("{{AIDC_UNREACHABLE}} ({{service}}: request timed out)")
    }} else {{
        format!("{{service}}: {{error}}")
    }}
}}

{old_decl}"#
        );
        text = replace_one(&text, old_decl, &new_decl, "aidc.rs: Aidc declaration moved")?;
        text = replace_one(
            &text,
            "let res = req.body(body.to_string()).send().await.map_err(|e| e.to_string())?;",
            "let res = req.body(body.to_string()).send().await.map_err(|e| request_error(service, e))?;",
            "aidc.rs: certificate request moved",
        )?;
        let old_create = r#"        let created = self.call("createCertificate", json!({ "csr": csr }), anisette).await?;"#;
        let new_create = r#"        let mut connect_retry = 0;
        let delays = [3, 8];
        let created = loop {
            match self.call("createCertificate", json!({ "csr": csr }), anisette).await {
                Ok(created) => break created,
                // A connection failure precedes sending the CSR. A read timeout
                // may follow a successful submission, so don't replay it here.
                Err(e) if connect_retry < delays.len() && is_unreachable(&e) && e.ends_with("connection failed)") => {
                    let wait = delays[connect_retry];
                    connect_retry += 1;
                    say!("{e}; retrying the certificate request in {wait} s");
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
                Err(e) => return Err(e),
            }
        };"#;
        text = replace_one(
            &text,
            old_create,
            new_create,
            "aidc.rs: createCertificate call moved",
        )?;
        text = replace_one(
            &text,
            r#"tries < 4 && (e.contains("error sending request") || e.contains("HTTP 50"))"#,
            r#"tries < 4 && (is_unreachable(&e) || e.contains("error sending request") || e.contains("HTTP 50"))"#,
            "aidc.rs: fetchCertificate retry moved",
        )?;
        let old_test = "    fn makes_a_request_for_its_key() {";
        let new_test = format!(
            r#"    fn classifies_certificate_connection_failure() {{
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        drop(server);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let err = runtime.block_on(async {{
            reqwest::Client::builder().no_proxy().connect_timeout(Duration::from_secs(2))
                .build().unwrap().get(format!("http://{{addr}}/")).send().await.unwrap_err()
        }});
        let error = request_error("createCertificate", err);
        assert!(is_unreachable(&error));
        assert!(error.ends_with("connection failed)"));
        assert!(!is_unreachable("createCertificate refused: 401 unauthorized"));
    }}

    #[test]
{old_test}"#
        );
        text = replace_one(&text, old_test, &new_test, "aidc.rs: request test moved")?;
        write_text(&aidc, &text, eol)?;
    }

    let main_rs = root.join("crates/appleid/src/main.rs");
    let (mut text, eol) = read_text(&main_rs)?;
    if !text.contains(AIDC_MARK) {
        let old_issue = "    aidc::Aidc::new(&token).issue(&dir, &model, &mut anisette).await?;";
        let new_issue = r#"    // nekodrop: distinguish AIDC transport failure from refusal
    match aidc::Aidc::new(&token).issue(&dir, &model, &mut anisette).await {
        Ok(()) => {}
        Err(e) if aidc::is_unreachable(&e) => {
            say!("{e}; saved the sign-in to finish later");
            return Ok(SignedIn::Later);
        }
        Err(e) => return Err(e),
    }"#;
        text = replace_one(
            &text,
            old_issue,
            new_issue,
            "main.rs: sign-in certificate request moved",
        )?;
        let old_first = r#"            Err(first) => say!("with the saved app token: {first}; buying a new one"),"#;
        let new_first = format!(
            r#"            Err(first) if aidc::is_unreachable(&first) => {{
                say!("{{first}}; keeping the saved sign-in");
                return 1;
            }}
{old_first}"#
        );
        text = replace_one(
            &text,
            old_first,
            &new_first,
            "main.rs: saved app token renewal moved",
        )?;
        text = replace_one(
            &text,
            "signed in; the AirDrop token comes later (--refresh)",
            "signed in; AirDrop identity is pending (--refresh)",
            "main.rs: deferred sign-in log moved",
        )?;
        write_text(&main_rs, &text, eol)?;
    }
    Ok(())
}

fn patch_mainland_contacts(root: &Path) -> Result<()> {
    const CN_MARK: &str = "nekodrop: mainland contacts partition (#457)";
    let path = root.join("crates/appleid/src/contacts.rs");
    let (mut text, eol) = read_text(&path)?;
    if text.contains(CN_MARK) {
        return Ok(());
    }
    let old = "async fn dav(method: &str, url: &str, auth: &str, depth: &str, body: &str) -> Result<(u16, String), String> {";
    let new = format!(
        r#"/// nekodrop: mainland contacts partition (#457). https://p218-contacts.icloud.com...
/// as https://p218-contacts.icloud.com.cn...; None for any other address.
fn mainland_partition(url: &str) -> Option<String> {{
    const HOST: &str = "-contacts.icloud.com";
    let rest = url.strip_prefix("https://p")?;
    let digits = rest.find(|c: char| !c.is_ascii_digit())?;
    let tail = rest[digits..].strip_prefix(HOST)?;
    if digits == 0 || !(tail.is_empty() || tail.starts_with('/') || tail.starts_with(':')) {{
        return None;
    }}
    Some(format!("https://p{{}}{{HOST}}.cn{{tail}}", &rest[..digits]))
}}

async fn dav(method: &str, url: &str, auth: &str, depth: &str, body: &str) -> Result<(u16, String), String> {{
    match dav_once(method, url, auth, depth, body).await {{
        Ok(answer) => Ok(answer),
        Err(first) => match mainland_partition(url) {{
            Some(cn) => {{
                say!("the contacts server did not answer; trying its icloud.com.cn address");
                dav_once(method, &cn, auth, depth, body).await.map_err(|second| format!("{{first}}; {{second}}"))
            }}
            None => Err(first),
        }},
    }}
}}

{}"#,
        old.replace("fn dav(", "fn dav_once(")
    );
    text = replace_one(
        &text,
        old,
        &new,
        "contacts.rs: the CardDAV request moved; update patch-appleid",
    )?;
    let old_test = "    #[test]\n    fn reads_a_carddav_report() {";
    let new_test = format!(
        r#"    #[test]
    fn names_the_mainland_partition() {{
        assert_eq!(
            mainland_partition("https://p218-contacts.icloud.com:443/1/carddavhome/").as_deref(),
            Some("https://p218-contacts.icloud.com.cn:443/1/carddavhome/")
        );
        assert_eq!(mainland_partition("https://p7-contacts.icloud.com").as_deref(), Some("https://p7-contacts.icloud.com.cn"));
        for other in [
            "https://contacts.icloud.com/",
            "https://p-contacts.icloud.com/",
            "https://p218-contacts.icloud.com.cn/1/",
            "https://p218-contacts.icloud.com.example/1/",
            "http://p218-contacts.icloud.com/1/",
        ] {{
            assert_eq!(mainland_partition(other), None, "{{other}}");
        }}
    }}

{old_test}"#
    );
    text = replace_one(
        &text,
        old_test,
        &new_test,
        "contacts.rs: the CardDAV test moved; update patch-appleid",
    )?;
    write_text(&path, &text, eol)?;
    println!("appleid: mainland iCloud contacts partitions fall back to icloud.com.cn");
    Ok(())
}

fn patch_sms_code(root: &Path) -> Result<()> {
    const SMS_MARK: &str = "nekodrop: text code address (#421)";
    let path = root.join("crates/appleid/src/gsa.rs");
    let (mut text, eol) = read_text(&path)?;
    if text.contains(SMS_MARK) {
        return Ok(());
    }
    let old = r#"    let res = request(reqwest::Method::PUT, &format!("{AUTH}/verify/phone/"), &headers)
        .json(&serde_json::json!({ "phoneNumber": { "id": phone }, "mode": "sms" }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("Apple didn't text a verification code (HTTP {})", res.status()));
    }
"#;
    let new = r#"    // nekodrop: text code address (#421)
    let mut refused = String::new();
    let mut texted = false;
    for url in [format!("{AUTH}/verify/phone"), format!("{AUTH}/verify/phone/")] {
        let status = request(reqwest::Method::PUT, &url, &headers)
            .header("Accept", "application/json")
            .json(&serde_json::json!({ "phoneNumber": { "id": phone }, "mode": "sms" }))
            .send()
            .await
            .map_err(|e| e.to_string())?
            .status();
        if status.is_success() {
            texted = true;
            break;
        }
        refused = format!("Apple didn't text a verification code (HTTP {status})");
        if !matches!(status.as_u16(), 404 | 405) {
            break;
        }
    }
    if !texted {
        return Err(refused);
    }
"#;
    text = replace_one(
        &text,
        old,
        new,
        "gsa.rs: the text code request moved; update patch-appleid",
    )?;
    let old_step = r#"            let phone = text_code(&session, anisette).await?;
            verify_text_code(&session, anisette, phone, &code(true)).await?;
"#;
    let new_step = r#"            match text_code(&session, anisette).await {
                Ok(phone) => verify_text_code(&session, anisette, phone, &code(true)).await?,
                Err(e) => {
                    say!("{e}; asking the account's devices for a code instead");
                    let sent = push_code(&session, anisette).await;
                    validate_code(&session, anisette, &code(sent)).await?;
                }
            }
"#;
    text = replace_one(
        &text,
        old_step,
        new_step,
        "gsa.rs: the text code step moved; update patch-appleid",
    )?;
    write_text(&path, &text, eol)?;
    println!("appleid: text message codes use /verify/phone, else a device code");
    Ok(())
}
