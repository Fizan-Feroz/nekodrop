// SPDX-License-Identifier: GPL-2.0-only
//! Read-only Windows evidence. Resolve interface GUIDs locally; emit no aliases,
// instance IDs, network addresses, account identifiers or arbitrary log lines.
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Devices::DeviceAndDriverInstallation::*,
        Foundation::{GetLastError, INVALID_HANDLE_VALUE},
        NetworkManagement::IpHelper::*,
        System::{Registry::*, Services::*},
    },
    core::GUID,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn short(buf: &[u16]) -> String {
    let len = buf.iter().position(|v| *v == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect()
}
fn reg(path: &str, name: &str) -> Value {
    let mut buf = [0u16; 512];
    let mut size = size_of_val(&buf) as u32;
    let mut kind = 0;
    let error = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(path).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_DWORD,
            &mut kind,
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    match (error, kind) {
        (0, REG_DWORD) => json!(buf[0] as u32 | ((buf[1] as u32) << 16)),
        (0, REG_SZ) => json!(short(&buf)),
        _ => Value::Null,
    }
}
fn service() -> Value {
    unsafe {
        let scm = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return json!({"OpenSCManagerW_error":GetLastError()});
        }
        let svc = OpenServiceW(scm, wide("NekoDropService").as_ptr(), SERVICE_QUERY_STATUS);
        let mut s: SERVICE_STATUS = std::mem::zeroed();
        let result = if svc.is_null() {
            json!({"OpenServiceW_error":GetLastError()})
        } else if QueryServiceStatus(svc, &mut s) == 0 {
            json!({"QueryServiceStatus_error":GetLastError()})
        } else {
            json!({"dwCurrentState":s.dwCurrentState, "dwWin32ExitCode":s.dwWin32ExitCode,
                   "dwServiceSpecificExitCode":s.dwServiceSpecificExitCode, "dwCheckPoint":s.dwCheckPoint,
                   "dwWaitHint":s.dwWaitHint})
        };
        if !svc.is_null() {
            CloseServiceHandle(svc);
        }
        CloseServiceHandle(scm);
        result
    }
}

fn guid(g: GUID) -> String {
    let b = g.data4;
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1, g.data2, g.data3, b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]
    )
}

fn interfaces() -> (Value, HashMap<String, u32>) {
    let mut map = HashMap::new();
    let mut table = null_mut();
    let err = unsafe { GetIfTable2(&mut table) };
    if err != 0 || table.is_null() {
        return (json!({"GetIfTable2_error":err}), map);
    }
    let mut rows = Vec::new();
    unsafe {
        // Table is a variable-length array owned by IP Helper until FreeMibTable.
        let count = (*table).NumEntries;
        let start = std::ptr::addr_of!((*table).Table).cast::<MIB_IF_ROW2>();
        for i in 0..count {
            let r = &*start.add(i as usize);
            map.insert(guid(r.InterfaceGuid), r.InterfaceIndex);
            rows.push(json!({"ifIndex":r.InterfaceIndex,"Type":r.Type,"Mtu":r.Mtu,
                "OperStatus":r.OperStatus,"AdminStatus":r.AdminStatus,"MediaConnectState":r.MediaConnectState,
                "PhysicalMediumType":r.PhysicalMediumType,"ReceiveLinkSpeed":r.ReceiveLinkSpeed,
                "TransmitLinkSpeed":r.TransmitLinkSpeed,"InOctets":r.InOctets,"OutOctets":r.OutOctets,
                "InErrors":r.InErrors,"OutErrors":r.OutErrors,"InDiscards":r.InDiscards,"OutDiscards":r.OutDiscards}));
        }
        FreeMibTable(table.cast());
        (json!({"count":count,"rows":rows}), map)
    }
}

fn property(set: HDEVINFO, dev: &mut SP_DEVINFO_DATA, key: u32) -> Option<String> {
    let mut buf = [0u16; 1024];
    let ok = unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            set,
            dev,
            key,
            null_mut(),
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            null_mut(),
        )
    };
    (ok != 0).then(|| short(&buf))
}

// Hardware model and revision only. Never use a device instance path.
pub(super) fn model_id(id: &str) -> Option<String> {
    let (bus, part) = id.split_once('\\')?;
    if !matches!(bus, "PCI" | "USB") {
        return None;
    }
    let mut out = Vec::new();
    for item in part.split('&') {
        let Some((key, hex)) = item.split_once('_') else {
            break;
        };
        if !matches!(
            (key, hex.len()),
            ("VEN" | "DEV" | "VID" | "PID" | "REV", 4) | ("SUBSYS", 8) | ("REV" | "MI", 2)
        ) || !hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            break;
        }
        out.push(item);
    }
    (out.len() >= 2).then(|| format!("{}\\{}", bus, out.join("&")))
}

fn adapters(map: &HashMap<String, u32>) -> Value {
    let net = GUID {
        data1: 0x4d36e972,
        data2: 0xe325,
        data3: 0x11ce,
        data4: [0xbf, 0xc1, 0x08, 0, 0x2b, 0xe1, 3, 0x18],
    };
    let set = unsafe { SetupDiGetClassDevsW(&net, null(), null_mut(), DIGCF_PRESENT) };
    if set == INVALID_HANDLE_VALUE as isize || set == 0 {
        return json!({"SetupDiGetClassDevsW_error":unsafe{GetLastError()}});
    }
    let mut rows = Vec::new();
    let mut result = json!({});
    let mut dev: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
    dev.cbSize = size_of_val(&dev) as u32;
    for i in 0..128 {
        if unsafe { SetupDiEnumDeviceInfo(set, i, &mut dev) } == 0 {
            let code = unsafe { GetLastError() };
            if code != 259 {
                result["SetupDiEnumDeviceInfo_error"] = json!(code);
            }
            break;
        }
        let Some(id) = property(set, &mut dev, SPDRP_HARDWAREID)
            .and_then(|v| model_id(&v.to_ascii_uppercase()))
        else {
            continue;
        };
        let mut status = 0;
        let mut problem = 0;
        let cr = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, dev.DevInst, 0) };
        let mut row = json!({"hardwareId":id,"DeviceDesc":property(set,&mut dev,SPDRP_DEVICEDESC),
            "Service":property(set,&mut dev,SPDRP_SERVICE),"CONFIGRET":cr});
        if cr == 0 {
            row["status"] = json!(status);
            row["problem"] = json!(problem);
            row["DN_STARTED"] = json!(status & DN_STARTED != 0);
        }
        if let Some(sub) = property(set, &mut dev, SPDRP_DRIVER) {
            let key = format!(r"SYSTEM\CurrentControlSet\Control\Class\{sub}");
            for field in [
                "DriverDesc",
                "DriverVersion",
                "DriverDate",
                "ProviderName",
                "InfPath",
                "InfSection",
            ] {
                row[field] = reg(&key, field);
            }
            row["ifIndex"] = json!(
                reg(&key, "NetCfgInstanceId")
                    .as_str()
                    .and_then(|s| map.get(&s.to_ascii_uppercase()))
            );
        }
        rows.push(row);
        if rows.len() >= 16 {
            result["limit"] = json!(16);
            break;
        }
    }
    unsafe {
        SetupDiDestroyDeviceInfoList(set);
    }
    result["rows"] = json!(rows);
    result
}

// Filter interfaces can precede physical cards. Join by GUID first and put
// matched devices ahead of virtual adapters before applying the output bound.
fn prioritize(rows: &mut [Value], devices: &Value) {
    let physical = devices["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["ifIndex"].as_u64())
        .collect::<Vec<_>>();
    rows.sort_by_key(|r| {
        let index = r["ifIndex"].as_u64().unwrap_or(0);
        (
            !physical.contains(&index),
            r["Type"] != 71,
            r["OperStatus"] != 1,
            index,
        )
    });
}

#[test]
fn retain_physical_interfaces_before_limits() {
    let mut rows = (1..=320)
        .map(|i| json!({"ifIndex":i,"OperStatus":1}))
        .collect::<Vec<_>>();
    prioritize(&mut rows, &json!({"rows":[{"ifIndex":318}]}));
    assert_eq!(rows[0]["ifIndex"], 318);
}

pub(super) fn capture() -> Value {
    let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let mut os = json!({"arch":std::env::consts::ARCH});
    for field in [
        "EditionID",
        "DisplayVersion",
        "CurrentMajorVersionNumber",
        "CurrentMinorVersionNumber",
        "CurrentBuildNumber",
        "UBR",
        "InstallationType",
    ] {
        os[field] = reg(key, field);
    }
    let (mut rows, ids) = interfaces();
    let devices = adapters(&ids);
    if let Some(all) = rows["rows"].as_array_mut() {
        prioritize(all, &devices);
        let omitted = all.len().saturating_sub(256);
        all.truncate(256);
        rows["omitted"] = json!(omitted);
    }
    let mut svc = service();
    svc["Start"] = reg(
        r"SYSTEM\CurrentControlSet\Services\NekoDropService",
        "Start",
    );
    json!({"windows":os,"NekoDropService":svc,"net_devices":devices,"interfaces":rows})
}

#[test]
fn excludes_instance_ids() {
    assert_eq!(
        model_id(r"PCI\VEN_8086&DEV_2725&SUBSYS_01234567&REV_01").as_deref(),
        Some(r"PCI\VEN_8086&DEV_2725&SUBSYS_01234567&REV_01")
    );
    assert_eq!(
        model_id(r"USB\VID_1234&PID_5678&SERIAL_NUMBER").as_deref(),
        Some(r"USB\VID_1234&PID_5678")
    );
    assert_eq!(model_id(r"USB\VID_1234&PID_5678\SERIAL"), None);
    assert_eq!(model_id(r"ROOT\PRIVATE"), None);
}
