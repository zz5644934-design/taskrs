//! Registry, services, startup entries and persisted settings.

use crate::lang::tr;
use std::collections::HashMap;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PCWSTR;

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn from_wide(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

pub fn read_bytes(hive: HKEY, path: &str, name: &str) -> Option<Vec<u8>> {
    let path = wide(path);
    let name = wide(name);
    let (path, name) = (PCWSTR(path.as_ptr()), PCWSTR(name.as_ptr()));
    unsafe {
        let mut size = 0u32;
        if RegGetValueW(hive, path, name, RRF_RT_ANY, None, None, Some(&mut size)).is_err() {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        if RegGetValueW(hive, path, name, RRF_RT_ANY, None, Some(data.as_mut_ptr() as _), Some(&mut size)).is_err() {
            return None;
        }
        data.truncate(size as usize);
        Some(data)
    }
}

pub fn read_string(hive: HKEY, path: &str, name: &str) -> Option<String> {
    let data = read_bytes(hive, path, name)?;
    let units: Vec<u16> = data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(from_wide(&units))
}

pub fn read_dword(hive: HKEY, path: &str, name: &str) -> Option<u32> {
    let data = read_bytes(hive, path, name)?;
    Some(u32::from_le_bytes(data.get(..4)?.try_into().ok()?))
}

pub fn write_value(hive: HKEY, path: &str, name: &str, kind: REG_VALUE_TYPE, data: &[u8]) -> bool {
    let path = wide(path);
    let name = wide(name);
    unsafe {
        let mut key = HKEY::default();
        let created = RegCreateKeyExW(
            hive,
            PCWSTR(path.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        );
        if created.is_err() {
            return false;
        }
        let done = RegSetValueExW(key, PCWSTR(name.as_ptr()), None, kind, Some(data)).is_ok();
        let _ = RegCloseKey(key);
        done
    }
}

/// Value names of a key.
fn value_names(hive: HKEY, path: &str) -> Vec<String> {
    let path = wide(path);
    let mut names = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(hive, PCWSTR(path.as_ptr()), None, KEY_READ, &mut key).is_err() {
            return names;
        }
        for index in 0.. {
            let mut name = [0u16; 512];
            let mut length = name.len() as u32;
            let status = RegEnumValueW(
                key,
                index,
                Some(windows::core::PWSTR(name.as_mut_ptr())),
                &mut length,
                None,
                None,
                None,
                None,
            );
            if status.is_err() {
                break;
            }
            names.push(String::from_utf16_lossy(&name[..length as usize]));
        }
        let _ = RegCloseKey(key);
    }
    names
}

#[derive(Clone)]
pub struct Service {
    pub name: String,
    pub display: String,
    pub pid: u32,
    pub state: u32,
    pub group: String,
}

impl Service {
    pub fn state_text(&self) -> &'static str {
        match self.state {
            1 => tr("Stopped"),
            2 => tr("Starting"),
            3 => tr("Stopping"),
            4 => tr("Running"),
            5 => tr("Continuing"),
            6 => tr("Pausing"),
            7 => tr("Paused"),
            _ => "",
        }
    }
}

const SERVICES: &str = "SYSTEM\\CurrentControlSet\\Services\\";

/// svchost group from the service command line, as in "-k netsvcs".
fn service_group(name: &str) -> String {
    let path = read_string(HKEY_LOCAL_MACHINE, &format!("{SERVICES}{name}"), "ImagePath").unwrap_or_default();
    let mut words = path.split_whitespace();
    while let Some(word) = words.next() {
        if word.eq_ignore_ascii_case("-k") {
            return words.next().unwrap_or_default().to_string();
        }
    }
    String::new()
}

pub fn service_account(name: &str) -> String {
    let account = read_string(HKEY_LOCAL_MACHINE, &format!("{SERVICES}{name}"), "ObjectName").unwrap_or_default();
    match account.to_lowercase().as_str() {
        "" | "localsystem" => tr("SYSTEM").into(),
        "nt authority\\localservice" => "LOCAL SERVICE".into(),
        "nt authority\\networkservice" => "NETWORK SERVICE".into(),
        _ => account.rsplit('\\').next().unwrap_or_default().to_string(),
    }
}

pub fn services(groups: &mut HashMap<String, String>) -> Vec<Service> {
    let mut list = Vec::new();
    unsafe {
        let Ok(manager) = OpenSCManagerW(None, None, SC_MANAGER_ENUMERATE_SERVICE) else { return list };
        let mut buffer = vec![0u64; 32 * 1024];
        let mut resume = 0u32;
        loop {
            let (mut needed, mut count) = (0u32, 0u32);
            let bytes = std::slice::from_raw_parts_mut(buffer.as_mut_ptr() as *mut u8, buffer.len() * 8);
            let result = EnumServicesStatusExW(
                manager,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                Some(bytes),
                &mut needed,
                &mut count,
                Some(&mut resume),
                None,
            );
            let entries = std::slice::from_raw_parts(buffer.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW, count as usize);
            for entry in entries {
                let name = entry.lpServiceName.to_string().unwrap_or_default();
                let group = groups.entry(name.clone()).or_insert_with(|| service_group(&name)).clone();
                list.push(Service {
                    display: entry.lpDisplayName.to_string().unwrap_or_default(),
                    pid: entry.ServiceStatusProcess.dwProcessId,
                    state: entry.ServiceStatusProcess.dwCurrentState.0,
                    group,
                    name,
                });
            }
            // An error with entries returned means there is more to read.
            if result.is_ok() || count == 0 {
                break;
            }
        }
        let _ = CloseServiceHandle(manager);
    }
    list
}

/// Start or stop one service. Returns false when access is refused.
pub fn control_service(name: &str, start: bool) -> bool {
    let name = wide(name);
    unsafe {
        let Ok(manager) = OpenSCManagerW(None, None, SC_MANAGER_CONNECT) else { return false };
        let access = if start { SERVICE_START } else { SERVICE_STOP | SERVICE_QUERY_STATUS };
        let done = match OpenServiceW(manager, PCWSTR(name.as_ptr()), access) {
            Ok(service) => {
                let done = if start {
                    StartServiceW(service, None).is_ok()
                } else {
                    let mut status = SERVICE_STATUS::default();
                    ControlService(service, SERVICE_CONTROL_STOP, &mut status).is_ok()
                };
                let _ = CloseServiceHandle(service);
                done
            }
            Err(_) => false,
        };
        let _ = CloseServiceHandle(manager);
        done
    }
}

pub fn restart_service(name: &str) -> bool {
    if !control_service(name, false) {
        return false;
    }
    // Stopping is asynchronous.
    for _ in 0..50 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if control_service(name, true) {
            return true;
        }
    }
    false
}

#[derive(Clone)]
pub struct Startup {
    pub name: String,
    pub command: String,
    pub enabled: bool,
    /// Where the StartupApproved flag of this entry lives.
    pub machine: bool,
    pub approved: &'static str,
}

const APPROVED: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\";

fn enabled(hive: HKEY, kind: &str, name: &str) -> bool {
    read_bytes(hive, &format!("{APPROVED}{kind}"), name).is_none_or(|d| d.first().is_none_or(|b| b & 1 == 0))
}

pub fn startup() -> Vec<Startup> {
    let mut list = Vec::new();
    let keys = [
        (false, "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run", "Run"),
        (true, "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run", "Run"),
        (true, "SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Run", "Run32"),
    ];
    for (machine, path, approved) in keys {
        let hive = if machine { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
        for name in value_names(hive, path) {
            if name.is_empty() {
                continue;
            }
            let command = read_string(hive, path, &name).unwrap_or_default();
            list.push(Startup { enabled: enabled(hive, approved, &name), name, command, machine, approved });
        }
    }
    for (machine, variable) in [(false, "APPDATA"), (true, "ProgramData")] {
        let Some(root) = std::env::var_os(variable) else { continue };
        let folder = std::path::Path::new(&root).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup");
        let hive = if machine { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.eq_ignore_ascii_case("desktop.ini") || entry.path().is_dir() {
                continue;
            }
            list.push(Startup {
                enabled: enabled(hive, "StartupFolder", &name),
                command: entry.path().to_string_lossy().into_owned(),
                name,
                machine,
                approved: "StartupFolder",
            });
        }
    }
    list
}

pub fn set_startup(machine: bool, approved: &str, name: &str, enable: bool) -> bool {
    let hive = if machine { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
    let mut data = [0u8; 12];
    data[0] = if enable { 2 } else { 3 };
    write_value(hive, &format!("{APPROVED}{approved}"), name, REG_BINARY, &data)
}

/// SID of the current user as text.
pub fn user_sid() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut data = [0u64; 64];
        let mut size = 0u32;
        let found = GetTokenInformation(token, TokenUser, Some(data.as_mut_ptr() as _), size_of_val(&data) as u32, &mut size);
        let _ = CloseHandle(token);
        found.ok()?;
        let mut text = windows::core::PWSTR::null();
        ConvertSidToStringSidW((*(data.as_ptr() as *const TOKEN_USER)).User.Sid, &mut text).ok()?;
        let result = text.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(text.0 as _)));
        result
    }
}

/// Executable named by a startup command line.
pub fn command_path(command: &str) -> String {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        return rest.split('"').next().unwrap_or_default().to_string();
    }
    match command.to_lowercase().find(".exe") {
        Some(end) => command[..end + 4].to_string(),
        None => command.to_string(),
    }
}

/// Time the firmware took during the last boot, in seconds.
pub fn bios_time() -> Option<f64> {
    let path = "SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Power";
    read_dword(HKEY_LOCAL_MACHINE, path, "FwPOSTTime").filter(|&v| v > 0).map(|v| v as f64 / 1000.0)
}

const OWN: &str = "Software\\taskrs";

#[derive(Clone, Copy)]
pub struct Settings {
    pub speed: u32,
    pub start_page: u32,
    pub topmost: bool,
    pub hide_minimized: bool,
    pub resident: bool,
}

/// Refresh periods in milliseconds, 0 pauses.
pub const SPEEDS: [(&str, u32); 5] =
    [
    ("speed|Very high", 250),
    ("speed|High", 500),
    ("speed|Normal", 1000),
    ("speed|Low", 4000),
    ("speed|Paused", 0),
];

impl Settings {
    pub fn load() -> Self {
        let get = |name: &str, fallback: u32| read_dword(HKEY_CURRENT_USER, OWN, name).unwrap_or(fallback);
        Self {
            speed: get("speed", 1).min(SPEEDS.len() as u32 - 1),
            start_page: get("start_page", 0).min(6),
            topmost: get("topmost", 0) != 0,
            hide_minimized: get("hide_minimized", 0) != 0,
            resident: get("resident", 0) != 0,
        }
    }

    pub fn save(&self) {
        for (name, value) in [
            ("speed", self.speed),
            ("start_page", self.start_page),
            ("topmost", self.topmost as u32),
            ("hide_minimized", self.hide_minimized as u32),
            ("resident", self.resident as u32),
        ] {
            write_value(HKEY_CURRENT_USER, OWN, name, REG_DWORD, &value.to_le_bytes());
        }
    }

    pub fn period(&self) -> u64 {
        SPEEDS[self.speed as usize].1 as u64
    }
}

/// 0xAARRGGBB entry of the user's accent palette: 1 is Light2, 4 Dark1, 5 Dark2.
pub fn accent(index: usize) -> u32 {
    let path = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent";
    read_bytes(HKEY_CURRENT_USER, path, "AccentPalette")
        .and_then(|d| d.get(index * 4..index * 4 + 3).map(|c| [c[0], c[1], c[2]]))
        .map_or(0xFF4CC2FF, |[r, g, b]| 0xFF00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32)
}
