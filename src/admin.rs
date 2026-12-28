//! Elevation: one UAC prompt at install time, a logon task afterwards.

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
use windows::Win32::Security::*;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const TASK: &str = "taskrs";
const NO_WINDOW: u32 = 0x0800_0000;

pub fn elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0u32;
        let found = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as _),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        );
        let _ = CloseHandle(token);
        found.is_ok() && elevation.TokenIsElevated != 0
    }
}

/// Lets an elevated instance read system processes, as the original does.
pub fn enable_debug_privilege() {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return;
        }
        let mut luid = LUID::default();
        if LookupPrivilegeValueW(None, SE_DEBUG_NAME, &mut luid).is_ok() {
            let privileges = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
            };
            let _ = AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None);
        }
        let _ = CloseHandle(token);
    }
}

fn schtasks(arguments: &[&str]) -> bool {
    let root = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    Command::new(format!("{root}\\System32\\schtasks.exe"))
        .args(arguments)
        .creation_flags(NO_WINDOW)
        .status()
        .is_ok_and(|s| s.success())
}

/// Starts the elevated instance without a prompt. It stays hidden until woken.
pub fn run_task() -> bool {
    schtasks(&["/run", "/tn", TASK])
}

pub fn delete_task() {
    schtasks(&["/delete", "/tn", TASK, "/f"]);
}

/// Registers the logon task. The definition is written next to the executable,
/// where only administrators can change it.
pub fn create_task(executable: &Path) -> bool {
    let user = format!(
        "{}\\{}",
        std::env::var("USERDOMAIN").unwrap_or_default(),
        std::env::var("USERNAME").unwrap_or_default()
    );
    let escape = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let user = escape(&user);
    let command = escape(&executable.to_string_lossy());
    // Priority 4 is normal; the default of tasks is below normal.
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{command}</Command><Arguments>--background</Arguments></Exec></Actions>
</Task>
"#
    );
    let definition = executable.with_file_name("task.xml");
    let bytes: Vec<u8> = std::iter::once(0xFEFF).chain(xml.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    if std::fs::write(&definition, bytes).is_err() {
        return false;
    }
    schtasks(&["/create", "/tn", TASK, "/xml", &definition.to_string_lossy(), "/f"])
}
