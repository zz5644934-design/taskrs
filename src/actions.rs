use crate::lang::{fill, tr};
use std::path::PathBuf;

use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM};
use windows::Win32::Storage::FileSystem::{CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE};
use windows::Win32::System::Diagnostics::Debug::{
    MiniDumpWithFullMemory, MiniDumpWithHandleData, MiniDumpWithThreadInfo, MiniDumpWriteDump,
};
use windows::Win32::System::Registry::*;
use windows::Win32::System::RestartManager::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::{SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, ShellExecuteExW, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, PWSTR, w};

use crate::admin;
use crate::system::{self, Settings, wide};

const IFEO: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Image File Execution Options\\taskmgr.exe";

fn shell(verb: PCWSTR, file: &str, parameters: &str) {
    let file = wide(file);
    let parameters = wide(parameters);
    unsafe {
        ShellExecuteW(None, verb, PCWSTR(file.as_ptr()), PCWSTR(parameters.as_ptr()), None, SW_SHOWNORMAL);
    }
}

pub fn elevate(parameters: &str) {
    if let Ok(exe) = std::env::current_exe() {
        shell(w!("runas"), &exe.to_string_lossy(), parameters);
    }
}

fn terminate(pid: u32) -> bool {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_TERMINATE, false, pid) else { return false };
        let done = TerminateProcess(process, 1).is_ok();
        let _ = CloseHandle(process);
        done
    }
}

/// Processes that refuse are retried once through a single UAC prompt.
pub fn end_task(pids: &[u32]) {
    let refused: Vec<String> = pids.iter().filter(|&&p| !terminate(p)).map(u32::to_string).collect();
    if !refused.is_empty() && !admin::elevated() {
        elevate(&format!("--kill {}", refused.join(",")));
    }
}

pub fn kill_list(list: &str) {
    for pid in list.split(',').filter_map(|p| p.parse().ok()) {
        terminate(pid);
    }
}

fn with_process(pid: u32, access: PROCESS_ACCESS_RIGHTS, f: impl FnOnce(windows::Win32::Foundation::HANDLE)) -> bool {
    unsafe {
        let Ok(process) = OpenProcess(access, false, pid) else { return false };
        f(process);
        let _ = CloseHandle(process);
        true
    }
}

/// Efficiency mode: idle priority plus execution speed throttling.
pub fn efficiency(pids: &[u32]) {
    for &pid in pids {
        with_process(pid, PROCESS_SET_INFORMATION, |process| unsafe {
            let _ = SetPriorityClass(process, IDLE_PRIORITY_CLASS);
            let state = PROCESS_POWER_THROTTLING_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                StateMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            };
            let _ = SetProcessInformation(
                process,
                ProcessPowerThrottling,
                &state as *const _ as _,
                size_of_val(&state) as u32,
            );
        });
    }
}

pub const PRIORITIES: [(&str, PROCESS_CREATION_FLAGS); 6] = [
    ("Realtime", REALTIME_PRIORITY_CLASS),
    ("High", HIGH_PRIORITY_CLASS),
    ("Above normal", ABOVE_NORMAL_PRIORITY_CLASS),
    ("Normal", NORMAL_PRIORITY_CLASS),
    ("Below normal", BELOW_NORMAL_PRIORITY_CLASS),
    ("Low", IDLE_PRIORITY_CLASS),
];

pub fn priority(pid: u32) -> Option<usize> {
    let mut class = 0u32;
    with_process(pid, PROCESS_QUERY_LIMITED_INFORMATION, |p| class = unsafe { GetPriorityClass(p) });
    PRIORITIES.iter().position(|c| c.1.0 == class)
}

pub fn set_priority(pid: u32, index: usize) {
    with_process(pid, PROCESS_SET_INFORMATION, |p| unsafe {
        let _ = SetPriorityClass(p, PRIORITIES[index].1);
    });
}

pub fn set_affinity(pid: u32, mask: usize) {
    if mask != 0 {
        with_process(pid, PROCESS_SET_INFORMATION, |p| unsafe {
            let _ = SetProcessAffinityMask(p, mask);
        });
    }
}

fn message(window: HWND, text: &str) {
    let text = wide(text);
    unsafe {
        let caption = wide(tr("Task Manager"));
        MessageBoxW(Some(window), PCWSTR(text.as_ptr()), PCWSTR(caption.as_ptr()), MB_OK | MB_ICONINFORMATION);
    }
}

/// Full memory dump into %TEMP%, as the original does.
pub fn dump(window: HWND, pid: u32, name: &str) {
    let path = std::env::temp_dir().join(format!("{}.DMP", name.trim_end_matches(".exe")));
    let file = wide(&path.to_string_lossy());
    let mut done = false;
    with_process(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, |process| unsafe {
        let Ok(handle) = CreateFileW(
            PCWSTR(file.as_ptr()),
            0x4000_0000,
            FILE_SHARE_NONE,
            None,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) else {
            return;
        };
        let kind = MiniDumpWithFullMemory | MiniDumpWithHandleData | MiniDumpWithThreadInfo;
        done = MiniDumpWriteDump(process, pid, handle, kind, None, None, None).is_ok();
        let _ = CloseHandle(handle);
    });
    let text = if done {
        fill("The dump file was created:\n{0}", &[&path.display().to_string()])
    } else {
        tr("The dump file could not be created. Administrator rights may be required.").into()
    };
    message(window, &text);
}

pub fn run_dialog() {
    shell(w!("open"), "explorer.exe", "shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}");
}

pub fn open_services() {
    shell(w!("open"), "services.msc", "");
}

pub fn open_location(path: &str) {
    shell(w!("open"), "explorer.exe", &format!("/select,\"{path}\""));
}

pub fn search_online(name: &str) {
    let query: String = name.bytes().map(|b| format!("%{b:02X}")).collect();
    shell(w!("open"), "explorer.exe", &format!("\"https://www.bing.com/search?q={query}\""));
}

pub fn properties(window: HWND, path: &str) {
    let file = wide(path);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd: window,
        lpVerb: w!("properties"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        let _ = ShellExecuteExW(&mut info);
    }
}

/// `action` is start, stop or restart. Refusal leads to one UAC prompt.
pub fn service(action: &str, name: &str, elevated: bool) {
    let done = match action {
        "start" => system::control_service(name, true),
        "stop" => system::control_service(name, false),
        _ => system::restart_service(name),
    };
    if !done && !elevated {
        elevate(&format!("--service {action} \"{name}\" --elevated"));
    }
}

pub fn startup(machine: bool, approved: &str, name: &str, enable: bool, elevated: bool) {
    if !system::set_startup(machine, approved, name, enable) && !elevated {
        let flags = format!("{} {}", machine as u8, enable as u8);
        elevate(&format!("--startup {flags} {approved} \"{name}\" --elevated"));
    }
}

fn install_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into())).join("taskrs")
}

/// True when Ctrl+Shift+Esc opens this program.
pub fn installed() -> bool {
    system::read_string(HKEY_LOCAL_MACHINE, IFEO, "Debugger").is_some_and(|v| v.to_lowercase().contains("taskrs"))
}

/// True for the copy that the logon task starts.
pub fn running_installed() -> bool {
    installed() && std::env::current_exe().is_ok_and(|exe| exe == install_dir().join("taskrs.exe"))
}

/// Puts the executable into Program Files, which only administrators can write,
/// registers the elevated logon task and points the taskmgr.exe debugger value
/// straight at the copy. One UAC prompt covers all of it.
pub fn install(elevated: bool) {
    if !admin::elevated() {
        if !elevated {
            elevate("--install --elevated");
        }
        return;
    }
    let directory = install_dir();
    let target = directory.join("taskrs.exe");
    let old = directory.join("taskrs.old");
    let Ok(current) = std::env::current_exe() else { return };
    if std::fs::create_dir_all(&directory).is_err() {
        return;
    }
    if current != target {
        // A running executable can be renamed, not overwritten.
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(&target, &old);
        if std::fs::copy(&current, &target).is_err() {
            let _ = std::fs::rename(&old, &target);
            return;
        }
    }
    let was_open = crate::close_instance();
    if !admin::create_task(&target) {
        return;
    }
    let value = wide(&format!("\"{}\"", target.display()));
    let bytes: Vec<u8> = value.iter().flat_map(|u| u.to_le_bytes()).collect();
    system::write_value(HKEY_LOCAL_MACHINE, IFEO, "Debugger", REG_SZ, &bytes);
    let mut settings = Settings::load();
    settings.resident = true;
    settings.save();
    if admin::run_task() && was_open {
        crate::wake_instance();
    }
    let _ = std::fs::remove_file(&old);
}

pub fn uninstall(elevated: bool) {
    if !admin::elevated() {
        if !elevated {
            elevate("--uninstall --elevated");
        }
        return;
    }
    let path = wide(IFEO);
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr()), None, KEY_SET_VALUE, &mut key).is_ok() {
            let _ = RegDeleteValueW(key, w!("Debugger"));
            let _ = RegCloseKey(key);
        }
    }
    admin::delete_task();
    let mut settings = Settings::load();
    settings.resident = false;
    settings.save();
}

/// A question that defaults to "no".
pub fn confirm(window: HWND, text: &str) -> bool {
    let text = wide(text);
    let style = MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2;
    let caption = wide(tr("Task Manager"));
    unsafe { MessageBoxW(Some(window), PCWSTR(text.as_ptr()), PCWSTR(caption.as_ptr()), style) == IDYES }
}

struct Search {
    pids: Vec<u32>,
    found: Option<HWND>,
}

unsafe extern "system" fn find_window(window: HWND, parameter: LPARAM) -> BOOL {
    unsafe {
        let search = &mut *(parameter.0 as *mut Search);
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        let main = IsWindowVisible(window).as_bool()
            && GetWindow(window, GW_OWNER).map_or(true, |o| o.is_invalid())
            && GetWindowTextLengthW(window) > 0;
        if main && search.pids.contains(&pid) {
            search.found = Some(window);
            return BOOL(0);
        }
    }
    BOOL(1)
}

/// Brings the first window of these processes to the front.
pub fn switch_to(pids: Vec<u32>) {
    let mut search = Search { pids, found: None };
    unsafe {
        let _ = EnumWindows(Some(find_window), LPARAM(&mut search as *mut _ as isize));
        if let Some(window) = search.found {
            if IsIconic(window).as_bool() {
                let _ = ShowWindow(window, SW_RESTORE);
            }
            let _ = SetForegroundWindow(window);
        }
    }
}

/// Ends a program and starts it again with its own rights, through the Restart
/// Manager. Used for Explorer.
pub fn restart(pid: u32, create_time: i64) {
    std::thread::spawn(move || unsafe {
        let mut session = 0u32;
        let mut key = [0u16; 33];
        if RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())).is_err() {
            return;
        }
        let process = RM_UNIQUE_PROCESS {
            dwProcessId: pid,
            ProcessStartTime: FILETIME {
                dwLowDateTime: create_time as u32,
                dwHighDateTime: (create_time >> 32) as u32,
            },
        };
        if RmRegisterResources(session, None, Some(&[process]), None).is_ok()
            && RmShutdown(session, RmForceShutdown.0 as u32, None).is_ok()
        {
            let _ = RmRestart(session, None, None);
        }
        let _ = RmEndSession(session);
    });
}