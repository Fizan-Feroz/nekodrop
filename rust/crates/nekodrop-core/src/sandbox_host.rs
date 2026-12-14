// SPDX-License-Identifier: GPL-2.0-only
//! Native Rust Windows AppContainer sandbox and third-party plugin host relay
//! (`nekodrop-engine plugin-host <id> <address> <prefix>`), replacing
//! `app/NekoDrop.PluginHost` (`PluginSandboxRelay.cs`, `ModuleSandbox.cs`,
//! `ModuleSettings.cs`).
//!
//! Security boundary:
//! - Resolves installed modules strictly under `<app_dir>/plugins/<id>/plugin.json`.
//! - Runs every third-party plugin inside a Windows AppContainer with only the
//!   capability SIDs granted by its manifest permissions (never unsandboxed).
//! - Grants NTFS Modify ACLs only to the plugin's own `--data` folder, the save
//!   folder (when `receive-files` is declared), and declared `folder` settings.
//! - Grants ref-counted read-only NTFS ACLs to individual files during active
//!   `send` operations (`SentFileAccess`) and revokes them when the transfer ends
//!   or the host exits.
//! - Binds the child to a `KILL_ON_JOB_CLOSE` Win32 Job Object so no grandchild
//!   process can outlive nekodrop.

use crate::persistence::AppPaths;
use crate::sandbox;
use crate::settings::Settings;
use base64::Engine as _;
use nekodrop_contracts::plugin_manifest::{capabilities, permissions, PluginManifest, PluginSetting};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MODULE_SETTINGS_ENTROPY: &[u8] = b"nekodrop module setting";
const SECRET_PREFIX: &str = "dpapi:";
const DENIED_KEY: &str = "$denied";

/// Checks whether `id` is a valid module identifier matching `ModuleSettings.IsId`.
pub fn is_valid_module_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && !id.trim_matches('.').is_empty()
}

/// Default per-user module settings directory: `%LocalAppData%\nekodrop\module-settings`.
pub fn module_settings_dir() -> Option<PathBuf> {
    AppPaths::data_dir().ok().map(|d| d.join("module-settings"))
}

/// Default per-user module data directory: `%LocalAppData%\nekodrop\module-data\<id>`.
pub fn module_data_dir(id: &str) -> Option<PathBuf> {
    AppPaths::data_dir()
        .ok()
        .map(|d| d.join("module-data").join(id))
}

/// Loads `%LocalAppData%\nekodrop\module-settings\<id>.json`, decrypting any
/// `dpapi:<base64>` secret values with the exact entropy used by C# `ModuleSettings`.
pub fn load_module_settings_from(dir: &Path, id: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if !is_valid_module_id(id) {
        return out;
    }
    let path = dir.join(format!("{id}.json"));
    let Ok(raw) = fs::read_to_string(&path) else {
        return out;
    };
    let Ok(stored) = serde_json::from_str::<HashMap<String, String>>(&raw) else {
        return out;
    };
    for (k, v) in stored {
        if let Some(b64) = v.strip_prefix(SECRET_PREFIX) {
            if let Some(plain) = dpapi_unprotect_b64(b64) {
                out.insert(k, plain);
            }
        } else {
            out.insert(k, v);
        }
    }
    out
}

/// Computes the set of optional permissions denied by the user (`$denied` key).
pub fn denied_permissions_from(values: &HashMap<String, String>) -> Vec<String> {
    let Some(list) = values.get(DENIED_KEY) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in list.split(',') {
        let p = item.trim();
        if permissions::OPTIONAL.contains(&p) && seen.insert(p.to_string()) {
            out.push(p.to_string());
        }
    }
    out.sort();
    out
}

/// Evaluates one declared `PluginSetting` against stored string values, matching
/// `PluginSetting.Value(string?)` in `Plugins.cs`.
pub fn resolve_setting_value(setting: &PluginSetting, stored: Option<&str>) -> Value {
    if let Some(raw) = stored {
        match setting.kind.as_str() {
            "switch" => {
                if let Ok(b) = raw.parse::<bool>() {
                    return Value::Bool(b);
                }
            }
            "number" => {
                if let Ok(d) = raw.parse::<f64>() {
                    let in_min = setting.min.is_none_or(|m| d >= m);
                    let in_max = setting.max.is_none_or(|m| d <= m);
                    if d.is_finite() && in_min && in_max {
                        if let Some(n) = serde_json::Number::from_f64(d) {
                            return Value::Number(n);
                        }
                    }
                }
            }
            "choice" => {
                if setting.options.iter().any(|o| o.value == raw) {
                    return Value::String(raw.to_string());
                }
            }
            "text" | "folder" | "secret" => {
                if setting.max_length == 0 || raw.chars().count() <= setting.max_length {
                    return Value::String(raw.to_string());
                }
            }
            _ => {}
        }
    }
    setting.default.clone().unwrap_or(Value::Null)
}

/// Builds the JSON object sent in `{"do":"config","values":...}` at plugin startup.
pub fn resolve_config_values(
    manifest: &PluginManifest,
    stored: &HashMap<String, String>,
) -> Map<String, Value> {
    let mut values = Map::new();
    for s in &manifest.settings {
        let v = resolve_setting_value(s, stored.get(&s.key).map(String::as_str));
        values.insert(s.key.clone(), v);
    }
    values
}

#[cfg(windows)]
pub fn dpapi_protect_b64(plain: &str) -> Result<String, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut data = plain.as_bytes().to_vec();
    let mut entropy = MODULE_SETTINGS_ENTROPY.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_mut_ptr(),
    };
    let mut entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let desc: Vec<u16> = "nekodrop\0".encode_utf16().collect();
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            desc.as_ptr(),
            &mut entropy_blob,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return Err("CryptProtectData failed".into());
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let encoded = base64::engine::general_purpose::STANDARD.encode(slice);
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    Ok(encoded)
}

#[cfg(not(windows))]
pub fn dpapi_protect_b64(plain: &str) -> Result<String, String> {
    Ok(base64::engine::general_purpose::STANDARD.encode(plain.as_bytes()))
}

#[cfg(windows)]
pub fn dpapi_unprotect_b64(b64: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut cipher = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let mut entropy = MODULE_SETTINGS_ENTROPY.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: cipher.len() as u32,
        pbData: cipher.as_mut_ptr(),
    };
    let mut entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            &mut entropy_blob,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return None;
    }
    let bytes =
        unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec() };
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    String::from_utf8(bytes).ok()
}

#[cfg(not(windows))]
pub fn dpapi_unprotect_b64(b64: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    String::from_utf8(bytes).ok()
}

/// Checks whether Windows Firewall has the active outbound LAN-only block rule
/// for `module_id`'s AppContainer SID (matching `ModuleFirewall.KeepsToLan`).
#[cfg(windows)]
pub fn firewall_keeps_to_lan(module_id: &str) -> bool {
    let Ok(sid) = sandbox::derive_container_sid(module_id) else {
        return false;
    };
    let rule_name = format!("nekodrop plugin {module_id} local network only");
    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let netsh = Path::new(&sys_root).join("System32").join("netsh.exe");
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new(netsh)
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            &format!("name={rule_name}"),
            "verbose",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let Ok(out) = out else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    text.contains(&sid.to_ascii_lowercase()) && text.contains("block")
}

#[cfg(not(windows))]
pub fn firewall_keeps_to_lan(_module_id: &str) -> bool {
    false
}

/// Ref-counted per-send read-only NTFS ACL manager matching `SentFileAccess`.
pub struct SentFileAccess {
    module_id: String,
    inner: Mutex<SentState>,
}

#[derive(Default)]
struct SentState {
    sends: HashMap<String, Vec<PathBuf>>,
    uses: HashMap<String, usize>,
}

impl SentFileAccess {
    pub fn new(module_id: impl Into<String>) -> Self {
        Self {
            module_id: module_id.into(),
            inner: Mutex::new(SentState::default()),
        }
    }

    pub fn grant(&self, send_id: &str, files: &[String]) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut granted = Vec::new();
        let mut seen = HashSet::new();
        for f in files {
            let key = f.to_ascii_lowercase();
            if !seen.insert(key.clone()) {
                continue;
            }
            let p = PathBuf::from(f);
            if !p.is_file() {
                continue;
            }
            if let Some(count) = guard.uses.get_mut(&key) {
                *count += 1;
                granted.push(p);
            } else if set_file_read_acl(&p, &self.module_id, true).is_ok() {
                guard.uses.insert(key, 1);
                granted.push(p);
            }
        }
        guard
            .sends
            .entry(send_id.to_string())
            .or_default()
            .extend(granted);
    }

    pub fn release(&self, send_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(files) = guard.sends.remove(send_id) else {
            return;
        };
        for p in files {
            let key = p.to_string_lossy().to_ascii_lowercase();
            let drop_acl = match guard.uses.get_mut(&key) {
                Some(n) if *n > 1 => {
                    *n -= 1;
                    false
                }
                Some(_) => {
                    guard.uses.remove(&key);
                    true
                }
                None => false,
            };
            if drop_acl {
                let _ = set_file_read_acl(&p, &self.module_id, false);
            }
        }
    }

    pub fn release_all(&self) {
        let ids: Vec<String> = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.sends.keys().cloned().collect()
        };
        for id in ids {
            self.release(&id);
        }
    }
}

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Grants or revokes an NTFS ACL entry on a directory or file for the module's
/// AppContainer SID using Win32 `GetNamedSecurityInfoW` + `SetEntriesInAclW` +
/// `SetNamedSecurityInfoW`.
#[cfg(windows)]
fn modify_acl_for_sid(
    path: &Path,
    sid_ptr: *mut std::ffi::c_void,
    access_mask: u32,
    inherit_flags: u32,
    grant: bool,
) -> Result<(), String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW, EXPLICIT_ACCESS_W,
        GRANT_ACCESS, REVOKE_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN,
        TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

    let wide_path = to_wide(&path.to_string_lossy());
    let mut old_dacl: *mut ACL = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide_path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut old_dacl,
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    if status != 0 {
        return Err(format!("GetNamedSecurityInfoW failed: {status}"));
    }

    let ea = EXPLICIT_ACCESS_W {
        grfAccessPermissions: access_mask,
        grfAccessMode: if grant { GRANT_ACCESS } else { REVOKE_ACCESS },
        grfInheritance: inherit_flags,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: sid_ptr as *mut u16,
        },
    };
    let mut new_dacl: *mut ACL = std::ptr::null_mut();
    let status = unsafe { SetEntriesInAclW(1, &ea, old_dacl, &mut new_dacl) };
    if status != 0 {
        unsafe {
            if !sd.is_null() {
                LocalFree(sd as _);
            }
        }
        return Err(format!("SetEntriesInAclW failed: {status}"));
    }

    let set_status = unsafe {
        SetNamedSecurityInfoW(
            wide_path.as_ptr() as *mut u16,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            new_dacl,
            std::ptr::null_mut(),
        )
    };
    unsafe {
        if !new_dacl.is_null() {
            LocalFree(new_dacl as _);
        }
        if !sd.is_null() {
            LocalFree(sd as _);
        }
    }
    if set_status != 0 {
        return Err(format!("SetNamedSecurityInfoW failed: {set_status}"));
    }
    Ok(())
}

#[cfg(windows)]
fn set_file_read_acl(path: &Path, module_id: &str, grant: bool) -> Result<(), String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows_sys::Win32::Security::NO_INHERITANCE;
    use windows_sys::Win32::Storage::FileSystem::FILE_GENERIC_READ;

    let sid_str = sandbox::derive_container_sid(module_id)?;
    let wide_sid = to_wide(&sid_str);
    let mut sid: *mut std::ffi::c_void = std::ptr::null_mut();
    let ok = unsafe { ConvertStringSidToSidW(wide_sid.as_ptr(), &mut sid) };
    if ok == 0 || sid.is_null() {
        return Err("ConvertStringSidToSidW failed".into());
    }
    let res = modify_acl_for_sid(path, sid, FILE_GENERIC_READ, NO_INHERITANCE, grant);
    unsafe {
        LocalFree(sid as _);
    }
    res
}

#[cfg(not(windows))]
fn set_file_read_acl(_path: &Path, _module_id: &str, _grant: bool) -> Result<(), String> {
    Ok(())
}

/// Running Windows AppContainer process bound to a `KILL_ON_JOB_CLOSE` Job Object.
#[cfg(windows)]
pub struct AppContainerChild {
    process: windows_sys::Win32::Foundation::HANDLE,
    job: windows_sys::Win32::Foundation::HANDLE,
    pub stdin: Option<fs::File>,
    pub stdout: Option<fs::File>,
    pub stderr: Option<fs::File>,
}

#[cfg(windows)]
unsafe impl Send for AppContainerChild {}

#[cfg(windows)]
impl AppContainerChild {
    pub fn spawn(
        module_id: &str,
        capabilities: &[&str],
        program: &Path,
        args: &[String],
        working_dir: &Path,
        writable_dirs: &[PathBuf],
    ) -> Result<Self, String> {
        use std::ffi::c_void;
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, LocalFree, SetHandleInformation, HANDLE,
            HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::Security::Authorization::{
            ConvertSidToStringSidW, ConvertStringSidToSidW,
        };
        use windows_sys::Win32::Security::{
            FreeSid, CONTAINER_INHERIT_ACE, OBJECT_INHERIT_ACE, PSID, SECURITY_ATTRIBUTES,
            SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            DELETE, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        };
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        use windows_sys::Win32::System::Pipes::CreatePipe;
        use windows_sys::Win32::System::Threading::{
            CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
            ResumeThread, TerminateProcess, UpdateProcThreadAttribute, CREATE_NO_WINDOW,
            CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
            LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
            STARTUPINFOEXW, STARTUPINFOW,
        };

        #[link(name = "userenv")]
        extern "system" {
            fn CreateAppContainerProfile(
                psz_app_container_name: *const u16,
                psz_display_name: *const u16,
                psz_description: *const u16,
                p_capabilities: *const SID_AND_ATTRIBUTES,
                dw_capability_count: u32,
                ppsid_app_container_sid: *mut PSID,
            ) -> i32;
            fn DeriveAppContainerSidFromAppContainerName(
                psz_app_container_name: *const u16,
                ppsid_app_container_sid: *mut PSID,
            ) -> i32;
            fn GetAppContainerFolderPath(
                psz_app_container_sid: *const u16,
                ppsz_path: *mut *mut u16,
            ) -> i32;
        }
        #[link(name = "ole32")]
        extern "system" {
            fn CoTaskMemFree(pv: *mut c_void);
        }

        const ERROR_ALREADY_EXISTS_HR: i32 = -2147024713; // 0x800700B7
        const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
        const PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES: usize = 0x0002_0009;
        const SE_GROUP_ENABLED: u32 = 4;
        const MODIFY_MASK: u32 =
            FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE;

        let container = sandbox::container_name(module_id);
        let w_name = to_wide(&container);
        let w_display = to_wide(&format!("nekodrop module {module_id}"));
        let w_desc = to_wide(&format!("A nekodrop module ({module_id})"));
        let mut sid: PSID = std::ptr::null_mut();
        let hr = unsafe {
            CreateAppContainerProfile(
                w_name.as_ptr(),
                w_display.as_ptr(),
                w_desc.as_ptr(),
                std::ptr::null(),
                0,
                &mut sid,
            )
        };
        if hr == ERROR_ALREADY_EXISTS_HR {
            let hr2 =
                unsafe { DeriveAppContainerSidFromAppContainerName(w_name.as_ptr(), &mut sid) };
            if hr2 != 0 || sid.is_null() {
                return Err(format!(
                    "DeriveAppContainerSidFromAppContainerName failed: 0x{:08x}",
                    hr2 as u32
                ));
            }
        } else if hr != 0 || sid.is_null() {
            return Err(format!(
                "CreateAppContainerProfile failed: 0x{:08x}",
                hr as u32
            ));
        }

        struct SidGuard(PSID);
        impl Drop for SidGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        FreeSid(self.0);
                    }
                }
            }
        }
        let _sid_guard = SidGuard(sid);

        // Grant Modify on writable directories.
        for dir in writable_dirs {
            fs::create_dir_all(dir)
                .map_err(|e| format!("create writable dir {}: {e}", dir.display()))?;
            modify_acl_for_sid(
                dir,
                sid,
                MODIFY_MASK,
                CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE,
                true,
            )
            .map_err(|e| format!("grant ACL on {}: {e}", dir.display()))?;
        }

        // Resolve AppContainer temp directory for TEMP / TMP.
        let mut temp_dir = String::new();
        let mut sid_str_ptr: *mut u16 = std::ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(sid, &mut sid_str_ptr) } != 0 && !sid_str_ptr.is_null() {
            let mut folder_ptr: *mut u16 = std::ptr::null_mut();
            if unsafe { GetAppContainerFolderPath(sid_str_ptr, &mut folder_ptr) } == 0
                && !folder_ptr.is_null()
            {
                let mut len = 0usize;
                unsafe {
                    while *folder_ptr.add(len) != 0 {
                        len += 1;
                    }
                    let base = String::from_utf16_lossy(std::slice::from_raw_parts(folder_ptr, len));
                    CoTaskMemFree(folder_ptr as *mut c_void);
                    let t = PathBuf::from(base).join("Temp");
                    let _ = fs::create_dir_all(&t);
                    temp_dir = t.to_string_lossy().into_owned();
                }
            }
            unsafe {
                LocalFree(sid_str_ptr as _);
            }
        }

        // Convert capability SID strings.
        let mut cap_sids: Vec<PSID> = Vec::with_capacity(capabilities.len());
        let mut cap_entries: Vec<SID_AND_ATTRIBUTES> = Vec::with_capacity(capabilities.len());
        struct CapGuard(Vec<PSID>);
        impl Drop for CapGuard {
            fn drop(&mut self) {
                for s in &self.0 {
                    if !s.is_null() {
                        unsafe {
                            LocalFree(*s as _);
                        }
                    }
                }
            }
        }
        for cap in capabilities {
            let w_cap = to_wide(cap);
            let mut cap_sid: PSID = std::ptr::null_mut();
            if unsafe { ConvertStringSidToSidW(w_cap.as_ptr(), &mut cap_sid) } == 0
                || cap_sid.is_null()
            {
                let _guard = CapGuard(cap_sids);
                return Err(format!("ConvertStringSidToSidW failed for {cap}"));
            }
            cap_sids.push(cap_sid);
            cap_entries.push(SID_AND_ATTRIBUTES {
                Sid: cap_sid,
                Attributes: SE_GROUP_ENABLED,
            });
        }
        let _cap_guard = CapGuard(cap_sids);

        let mut sec_caps = SECURITY_CAPABILITIES {
            AppContainerSid: sid,
            Capabilities: if cap_entries.is_empty() {
                std::ptr::null_mut()
            } else {
                cap_entries.as_mut_ptr()
            },
            CapabilityCount: cap_entries.len() as u32,
            Reserved: 0,
        };

        // Create stdio pipes (only child ends are inherited via HANDLE_LIST).
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        let (mut in_read, mut in_write): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
        let (mut out_read, mut out_write): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
        let (mut err_read, mut err_write): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
        unsafe {
            if CreatePipe(&mut in_read, &mut in_write, &sa, 0) == 0
                || CreatePipe(&mut out_read, &mut out_write, &sa, 0) == 0
                || CreatePipe(&mut err_read, &mut err_write, &sa, 0) == 0
            {
                for h in [in_read, in_write, out_read, out_write, err_read, err_write] {
                    if !h.is_null() {
                        CloseHandle(h);
                    }
                }
                return Err(format!("CreatePipe failed: {}", GetLastError()));
            }
            SetHandleInformation(in_write, HANDLE_FLAG_INHERIT, 0);
            SetHandleInformation(out_read, HANDLE_FLAG_INHERIT, 0);
            SetHandleInformation(err_read, HANDLE_FLAG_INHERIT, 0);
        }

        let mut handle_list: [HANDLE; 3] = [in_read, out_write, err_write];

        // Prepare PROC_THREAD_ATTRIBUTE_LIST with 2 attributes.
        let mut attr_size: usize = 0;
        unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 2, 0, &mut attr_size);
        }
        let mut attr_buf = vec![0u8; attr_size.max(64)];
        let attr_list = attr_buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        let init_ok = unsafe { InitializeProcThreadAttributeList(attr_list, 2, 0, &mut attr_size) };
        if init_ok == 0 {
            unsafe {
                for h in [in_read, in_write, out_read, out_write, err_read, err_write] {
                    CloseHandle(h);
                }
            }
            return Err(format!("InitializeProcThreadAttributeList failed: {}", unsafe {
                GetLastError()
            }));
        }
        struct AttrGuard(LPPROC_THREAD_ATTRIBUTE_LIST);
        impl Drop for AttrGuard {
            fn drop(&mut self) {
                unsafe {
                    DeleteProcThreadAttributeList(self.0);
                }
            }
        }
        let _attr_guard = AttrGuard(attr_list);

        let upd1 = unsafe {
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                (&mut sec_caps as *mut SECURITY_CAPABILITIES) as *mut c_void,
                std::mem::size_of::<SECURITY_CAPABILITIES>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        let upd2 = unsafe {
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                handle_list.as_mut_ptr() as *mut c_void,
                std::mem::size_of_val(&handle_list),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if upd1 == 0 || upd2 == 0 {
            unsafe {
                for h in [in_read, in_write, out_read, out_write, err_read, err_write] {
                    CloseHandle(h);
                }
            }
            return Err(format!("UpdateProcThreadAttribute failed: {}", unsafe {
                GetLastError()
            }));
        }

        // Build Unicode environment block with container TEMP/TMP.
        let mut env_map: Vec<(String, String)> = std::env::vars().collect();
        if !temp_dir.is_empty() {
            env_map.retain(|(k, _)| !k.eq_ignore_ascii_case("TEMP") && !k.eq_ignore_ascii_case("TMP"));
            env_map.push(("TEMP".into(), temp_dir.clone()));
            env_map.push(("TMP".into(), temp_dir));
        }
        env_map.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
        let mut env_wide: Vec<u16> = Vec::new();
        for (k, v) in env_map {
            env_wide.extend(format!("{k}={v}").encode_utf16());
            env_wide.push(0);
        }
        env_wide.push(0);

        let mut cmdline = sandbox::quote_windows_arg(&program.to_string_lossy());
        for a in args {
            cmdline.push(' ');
            cmdline.push_str(&sandbox::quote_windows_arg(a));
        }
        let mut w_cmd = to_wide(&cmdline);
        let w_app = to_wide(&program.to_string_lossy());
        let w_cwd = to_wide(&working_dir.to_string_lossy());

        let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = in_read;
        si.StartupInfo.hStdOutput = out_write;
        si.StartupInfo.hStdError = err_write;
        si.lpAttributeList = attr_list;

        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let flags = EXTENDED_STARTUPINFO_PRESENT
            | CREATE_NO_WINDOW
            | CREATE_SUSPENDED
            | CREATE_UNICODE_ENVIRONMENT;
        let created = unsafe {
            CreateProcessW(
                w_app.as_ptr(),
                w_cmd.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                flags,
                env_wide.as_ptr() as *const c_void,
                w_cwd.as_ptr(),
                &mut si.StartupInfo as *mut STARTUPINFOW,
                &mut pi,
            )
        };
        // Close child pipe ends in parent regardless of CreateProcessW outcome.
        unsafe {
            CloseHandle(in_read);
            CloseHandle(out_write);
            CloseHandle(err_write);
        }
        if created == 0 {
            let err = unsafe { GetLastError() };
            unsafe {
                CloseHandle(in_write);
                CloseHandle(out_read);
                CloseHandle(err_read);
            }
            return Err(format!("CreateProcessW in AppContainer failed: win32 {err}"));
        }

        // Attach to KILL_ON_JOB_CLOSE Job Object before resuming.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() || job == INVALID_HANDLE_VALUE {
            unsafe {
                TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
                CloseHandle(in_write);
                CloseHandle(out_read);
                CloseHandle(err_read);
            }
            return Err("CreateJobObjectW failed".into());
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let job_ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION) as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) != 0
                && AssignProcessToJobObject(job, pi.hProcess) != 0
        };
        if !job_ok {
            let err = unsafe { GetLastError() };
            unsafe {
                TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
                CloseHandle(job);
                CloseHandle(in_write);
                CloseHandle(out_read);
                CloseHandle(err_read);
            }
            return Err(format!("AssignProcessToJobObject failed: win32 {err}"));
        }

        unsafe {
            ResumeThread(pi.hThread);
            CloseHandle(pi.hThread);
        }

        let stdin = unsafe { fs::File::from_raw_handle(in_write as _) };
        let stdout = unsafe { fs::File::from_raw_handle(out_read as _) };
        let stderr = unsafe { fs::File::from_raw_handle(err_read as _) };
        Ok(Self {
            process: pi.hProcess,
            job,
            stdin: Some(stdin),
            stdout: Some(stdout),
            stderr: Some(stderr),
        })
    }

    pub fn wait_timeout(&self, dur: Duration) -> bool {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let ms = dur.as_millis().min(u32::MAX as u128) as u32;
        unsafe { WaitForSingleObject(self.process, ms) == WAIT_OBJECT_0 }
    }

    pub fn kill(&self) {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        use windows_sys::Win32::System::Threading::TerminateProcess;
        unsafe {
            TerminateJobObject(self.job, 1);
            TerminateProcess(self.process, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for AppContainerChild {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let _ = self.stdin.take();
        unsafe {
            if !self.job.is_null() {
                CloseHandle(self.job);
            }
            if !self.process.is_null() {
                WaitForSingleObject(self.process, 2000);
                CloseHandle(self.process);
            }
        }
    }
}

fn app_base_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

fn manifest_runs_without_lan(manifest: &PluginManifest, denied: &[String]) -> bool {
    let allows = |perm: &str| manifest.has_permission(perm) && !denied.iter().any(|d| d == perm);
    allows(permissions::BLUETOOTH)
        || (manifest.api >= 3 && manifest.kind == "integration")
        || (manifest.api >= 3 && allows(permissions::SERVICE_STATE))
}

fn resolve_plugin_entry(plugin_dir: &Path, manifest: &PluginManifest) -> Option<PathBuf> {
    if manifest.entry_type != "exe" || manifest.entry.is_empty() {
        return None;
    }
    let root = fs::canonicalize(plugin_dir).ok()?;
    let candidate = fs::canonicalize(plugin_dir.join(&manifest.entry)).ok()?;
    if !candidate.starts_with(&root) || !candidate.is_file() {
        return None;
    }
    Some(candidate)
}

/// Entrypoint for `nekodrop-engine plugin-host <id> <address> <prefix>` (and
/// `--selftest`), matching `app/NekoDrop.PluginHost/Program.cs` + `PluginSandboxRelay.cs`.
pub fn run_from_args(args: Vec<String>) -> ExitCode {
    if args.first().map(String::as_str) == Some("--selftest") {
        return match run_selftest() {
            Ok(msg) => {
                println!("{msg}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("nekodrop-plugin-host selftest failed: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if args.len() != 3 {
        eprintln!("Usage: nekodrop-plugin-host <module-id> <address> <prefix>");
        return ExitCode::from(2);
    }
    run_sandbox_relay(&args[0], &args[1], &args[2])
}

#[cfg(not(windows))]
fn run_sandbox_relay(_id: &str, _address: &str, _prefix: &str) -> ExitCode {
    eprintln!("AppContainer plugin sandbox is only supported on Windows");
    ExitCode::FAILURE
}

#[cfg(windows)]
fn run_sandbox_relay(id: &str, address: &str, prefix: &str) -> ExitCode {
    if !is_valid_module_id(id) {
        return ExitCode::from(2);
    }
    let Some(app_dir) = app_base_dir() else {
        return ExitCode::FAILURE;
    };
    let plugin_dir = app_dir.join("plugins").join(id);
    let manifest_raw = match fs::read_to_string(plugin_dir.join("plugin.json")) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("plugin {id}: cannot read plugin.json: {e}");
            return ExitCode::from(2);
        }
    };
    let manifest = match PluginManifest::parse(&manifest_raw, false) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("plugin {id}: invalid plugin.json: {e}");
            return ExitCode::from(2);
        }
    };
    let settings = match AppPaths::discover().and_then(|p| {
        if p.settings.is_file() {
            let text = fs::read_to_string(&p.settings)?;
            serde_json::from_str::<Settings>(&text)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        } else {
            Ok(Settings::default())
        }
    }) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("plugin {id}: cannot load settings: {e}");
            return ExitCode::from(2);
        }
    };
    if manifest.id != id || settings.plugins_off.iter().any(|p| p == id) {
        return ExitCode::from(2);
    }

    let stored = module_settings_dir()
        .map(|d| load_module_settings_from(&d, id))
        .unwrap_or_default();
    let denied = denied_permissions_from(&stored);
    let allows = |perm: &str| manifest.has_permission(perm) && !denied.iter().any(|d| d == perm);

    if address.is_empty() && !manifest_runs_without_lan(&manifest, &denied) {
        return ExitCode::from(2);
    }
    let Some(program) = resolve_plugin_entry(&plugin_dir, &manifest) else {
        eprintln!("plugin {id}: missing or unsafe entry executable");
        return ExitCode::from(2);
    };
    let Some(data_dir) = module_data_dir(id) else {
        return ExitCode::FAILURE;
    };

    let mut writable = vec![data_dir.clone()];
    if manifest.has_permission(permissions::RECEIVE_FILES) && !settings.save_folder.is_empty() {
        writable.push(PathBuf::from(&settings.save_folder));
    }
    for s in &manifest.settings {
        if s.kind == "folder" {
            if let Some(folder) = stored.get(&s.key) {
                let p = PathBuf::from(folder);
                if p.is_absolute() && p.is_dir() {
                    writable.push(p);
                }
            }
        }
    }

    let mut child_args = manifest.args.clone();
    child_args.extend([
        "--address".into(),
        address.to_string(),
        "--name".into(),
        settings.device_name.clone(),
        "--folder".into(),
        settings.save_folder.clone(),
        "--prefix".into(),
        prefix.to_string(),
        "--data".into(),
        data_dir.to_string_lossy().into_owned(),
    ]);

    let kept_to_lan = firewall_keeps_to_lan(id);
    let caps = sandbox::capabilities_for(allows, kept_to_lan);

    let mut child = match AppContainerChild::spawn(
        id,
        &caps,
        &program,
        &child_args,
        &plugin_dir,
        &writable,
    ) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("plugin {id}: not started, its sandbox could not be made: {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut child_stdin = child.stdin.take().expect("child stdin");
    let child_stdout = child.stdout.take().expect("child stdout");
    let child_stderr = child.stderr.take().expect("child stderr");

    // Send startup config before announcing readiness to nekodrop-core.
    let config_values = resolve_config_values(&manifest, &stored);
    let config_cmd = json!({"do": "config", "values": config_values});
    if writeln!(child_stdin, "{config_cmd}")
        .and_then(|()| child_stdin.flush())
        .is_err()
    {
        child.kill();
        return ExitCode::FAILURE;
    }

    // Signal readiness to nekodrop-core's transport supervisor.
    {
        let mut out = io::stdout().lock();
        if writeln!(out, "{}", json!({"ready": true, "denied": denied}))
            .and_then(|()| out.flush())
            .is_err()
        {
            child.kill();
            return ExitCode::FAILURE;
        }
    }

    let sent = Arc::new(SentFileAccess::new(id));
    let id_owned = id.to_string();

    // Pump child stderr -> host stderr with plugin prefix.
    let stderr_thread = std::thread::spawn(move || {
        let reader = BufReader::new(child_stderr);
        for line in reader.lines().map_while(Result::ok) {
            eprintln!("plugin {id_owned}: {line}");
        }
    });

    // Pump child stdout -> host stdout, releasing SentFileAccess on terminal send states.
    let sent_out = sent.clone();
    let stdout_thread = std::thread::spawn(move || {
        let reader = BufReader::new(child_stdout);
        for line in reader.lines().map_while(Result::ok) {
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if !msg.is_object() {
                continue;
            }
            if msg["event"].as_str() == Some("send") {
                if let (Some(send_id), Some(state)) =
                    (msg["id"].as_str(), msg["state"].as_str())
                {
                    if matches!(state, "sent" | "done" | "declined" | "cancelled" | "failed") {
                        sent_out.release(send_id);
                    }
                }
            }
            let mut out = io::stdout().lock();
            if writeln!(out, "{msg}").and_then(|()| out.flush()).is_err() {
                break;
            }
        }
    });

    // Relay host stdin -> child stdin until quit/EOF or child exit.
    let mut exit_code = ExitCode::SUCCESS;
    let stdin = io::stdin();
    for line in stdin.lock().lines().map_while(Result::ok) {
        if child.wait_timeout(Duration::from_millis(0)) {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let Ok(cmd) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if !cmd.is_object() {
            continue;
        }
        match cmd["do"].as_str() {
            Some("quit") => break,
            Some("radio_yield") => {
                if !manifest.has_capability(capabilities::RADIO_YIELD) {
                    continue;
                }
            }
            Some("send") => {
                if !allows(permissions::SEND_FILES) {
                    exit_code = ExitCode::from(2);
                    break;
                }
                if let (Some(send_id), Some(files)) = (
                    cmd["id"].as_str(),
                    cmd["files"].as_array().map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    }),
                ) {
                    sent.grant(send_id, &files);
                }
            }
            _ => {}
        }
        if writeln!(child_stdin, "{line}")
            .and_then(|()| child_stdin.flush())
            .is_err()
        {
            break;
        }
    }

    // Graceful 700 ms shutdown, then kill the Job Object and release all file ACLs.
    if !child.wait_timeout(Duration::from_millis(0)) {
        let _ = writeln!(child_stdin, r#"{{"do":"quit"}}"#);
        let _ = child_stdin.flush();
        let deadline = Instant::now() + Duration::from_millis(700);
        while Instant::now() < deadline && !child.wait_timeout(Duration::from_millis(25)) {}
        if !child.wait_timeout(Duration::from_millis(0)) {
            child.kill();
        }
    }
    drop(child_stdin);
    drop(child);
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();
    sent.release_all();
    exit_code
}

fn run_selftest() -> Result<String, String> {
    if !is_valid_module_id("org.nekodrop.sample.folder-drop")
        || is_valid_module_id("../evil")
        || is_valid_module_id("UPPER")
    {
        return Err("module ID validation failed".into());
    }
    let secret = "nekodrop-plugin-host-secret";
    let enc = dpapi_protect_b64(secret)?;
    if dpapi_unprotect_b64(&enc).as_deref() != Some(secret) {
        return Err("DPAPI protect/unprotect round-trip mismatch".into());
    }
    #[cfg(windows)]
    {
        let sid = sandbox::derive_container_sid("org.nekodrop.sample.folder-drop")?;
        if !sid.starts_with("S-1-15-2-") {
            return Err(format!("unexpected container SID: {sid}"));
        }
    }
    Ok("nekodrop-plugin-host (rust AppContainer) selftest: ok".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_and_module_settings_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let enc = dpapi_protect_b64("s3cr3t-token").unwrap();
        fs::write(
            dir.path().join("org.example.demo.json"),
            serde_json::to_string(&json!({
                "port": "7000",
                "token": format!("dpapi:{enc}"),
                "$denied": "notify,bogus,dialog"
            }))
            .unwrap(),
        )
        .unwrap();

        let loaded = load_module_settings_from(dir.path(), "org.example.demo");
        assert_eq!(loaded.get("port").map(String::as_str), Some("7000"));
        assert_eq!(loaded.get("token").map(String::as_str), Some("s3cr3t-token"));
        assert_eq!(
            denied_permissions_from(&loaded),
            vec!["dialog".to_string(), "notify".to_string()]
        );
    }

    #[cfg(windows)]
    #[test]
    fn launches_real_windows_appcontainer_child_and_reads_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let cmd = Path::new(&sys_root).join("System32").join("cmd.exe");
        let mut child = AppContainerChild::spawn(
            "org.nekodrop.selftest.appcontainer",
            &[],
            &cmd,
            &["/C".into(), "echo appcontainer-ok".into()],
            dir.path(),
            &[dir.path().to_path_buf()],
        )
        .expect("spawn in AppContainer");
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "appcontainer-ok");
        assert!(child.wait_timeout(Duration::from_secs(5)));
    }
}
