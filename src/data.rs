use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Security::{
    GetTokenInformation, LookupAccountSidW, SID_NAME_USE, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation,
    TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    FILE_VER_GET_LOCALISED, GetFileVersionInfoExW, GetFileVersionInfoSizeExW, VerQueryValueW,
};
use windows::Win32::System::SystemInformation::{GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO};
use windows::Win32::System::Threading::{
    GetProcessAffinityMask, IsProcessCritical, IsWow64Process2, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongW, GetWindowTextLengthW, GetWindowThreadProcessId,
    IsWindowVisible, PostMessageW, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PCWSTR, PWSTR, w};

use crate::hardware::{Device, Hardware, Totals};
use crate::icons::{self, Icon};
use crate::impact::Trace;
use crate::net;
use crate::system::{self, Service, Startup, wide};

pub const WM_SNAPSHOT: u32 = 0x8000 + 1;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn NtQueryInformationProcess(process: *mut c_void, class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum: u16,
    buffer: *const u16,
}

#[repr(C)]
struct SystemProcess {
    next_entry_offset: u32,
    threads: u32,
    private_working_set: i64,
    hard_faults: u32,
    threads_high: u32,
    cycle_time: u64,
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    image_name: UnicodeString,
    base_priority: i32,
    pid: usize,
    parent: usize,
    handles: u32,
    session: u32,
    key: usize,
    peak_virtual: usize,
    virtual_size: usize,
    page_faults: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged: usize,
    paged_pool: usize,
    quota_peak_nonpaged: usize,
    nonpaged_pool: usize,
    pagefile: usize,
    peak_pagefile: usize,
    commit: usize,
    operations: [i64; 3],
    transfers: [i64; 3],
}

#[repr(C)]
struct SystemThread {
    times: [i64; 3],
    wait_time: u32,
    start: usize,
    client: [usize; 2],
    priority: i32,
    base_priority: i32,
    switches: u32,
    state: u32,
    reason: u32,
}

/// Facts that do not change during the life of a process.
pub struct Info {
    pub path: String,
    pub title: String,
    pub publisher: String,
    pub command_line: String,
    pub user: String,
    pub architecture: &'static str,
    pub elevated: Option<bool>,
    /// Ending it takes Windows down.
    pub critical: bool,
    pub icon: Option<Arc<Icon>>,
}

#[derive(Clone)]
pub struct Proc {
    pub pid: u32,
    pub parent: u32,
    pub session: u32,
    pub name: String,
    pub info: Arc<Info>,
    pub create_time: i64,
    pub cpu: f32,
    pub cpu_time: i64,
    pub memory: u64,
    pub working_set: u64,
    pub peak_working_set: u64,
    pub commit: u64,
    pub paged_pool: u64,
    pub nonpaged_pool: u64,
    pub page_faults: u32,
    pub priority: i32,
    pub handles: u32,
    pub threads: u32,
    pub operations: [i64; 3],
    pub transfers: [i64; 3],
    pub disk: f64,
    /// Bits per second, and bytes since this program started.
    pub network: f64,
    pub network_bytes: u64,
    pub gpu: f32,
    pub suspended: bool,
    /// Has a visible top level window.
    pub window: bool,
}

#[derive(Default)]
pub struct Snapshot {
    pub procs: Vec<Proc>,
    pub cpu: f32,
    pub memory: f32,
    pub disk: f32,
    pub gpu: f32,
    pub network_percent: f32,
    pub network_bits: f64,
    /// False without elevation.
    pub per_process_network: bool,
    /// Bits per second of the fastest connected adapter.
    pub link_speed: f64,
    pub total_memory: u64,
    pub devices: Vec<Device>,
    pub services: Arc<Vec<Service>>,
    pub startup: Arc<Vec<Startup>>,
    pub boot: Arc<Trace>,
    pub startup_icons: Arc<HashMap<String, (String, Option<Arc<Icon>>)>>,
}

pub enum Control {
    /// Refresh period in milliseconds, 0 pauses.
    Period(u64),
    Refresh,
}

#[derive(Default)]
struct Previous {
    create_time: i64,
    cpu_time: i64,
    io_bytes: i64,
}

type Strings = (String, String, Option<Arc<Icon>>);

struct Sampler {
    buffer: Vec<u64>,
    previous: HashMap<u32, Previous>,
    infos: HashMap<(u32, i64), Arc<Info>>,
    files: HashMap<String, Strings>,
    users: HashMap<Vec<u8>, String>,
    groups: HashMap<String, String>,
    services: Arc<Vec<Service>>,
    startup: Arc<Vec<Startup>>,
    boot: Option<Arc<Trace>>,
    startup_icons: Arc<HashMap<String, (String, Option<Arc<Icon>>)>>,
    slow: Option<Instant>,
    hardware: Option<Hardware>,
    hardware_at: Instant,
    period: u64,
    totals: Totals,
    gpu: HashMap<u32, f32>,
    devices: Vec<Device>,
    last: Instant,
    cpus: f64,
    icon_size: i32,
    net: Option<net::Monitor>,
    network_bytes: HashMap<(u32, i64), u64>,
}

/// Localised FileDescription and CompanyName of an executable.
fn version_strings(path: &str) -> (String, String) {
    let file = wide(path);
    let file = PCWSTR(file.as_ptr());
    unsafe {
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeExW(FILE_VER_GET_LOCALISED, file, &mut handle);
        if size == 0 {
            return Default::default();
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoExW(FILE_VER_GET_LOCALISED, file, None, size, data.as_mut_ptr() as _).is_err() {
            return Default::default();
        }
        let block = data.as_ptr() as *const c_void;
        let mut pointer = std::ptr::null_mut::<c_void>();
        let mut length = 0u32;
        if !VerQueryValueW(block, w!("\\VarFileInfo\\Translation"), &mut pointer, &mut length).as_bool() || length < 4 {
            return Default::default();
        }
        let pair = std::slice::from_raw_parts(pointer as *const u16, 2);
        let (language, codepage) = (pair[0], pair[1]);
        let read = |key: &str| {
            let query = wide(&format!("\\StringFileInfo\\{language:04x}{codepage:04x}\\{key}"));
            let mut pointer = std::ptr::null_mut::<c_void>();
            let mut length = 0u32;
            if VerQueryValueW(block, PCWSTR(query.as_ptr()), &mut pointer, &mut length).as_bool() && length > 0 {
                let text = std::slice::from_raw_parts(pointer as *const u16, length as usize);
                String::from_utf16_lossy(text).trim_end_matches('\0').trim().to_string()
            } else {
                String::new()
            }
        };
        (read("FileDescription"), read("CompanyName"))
    }
}

/// Reads version strings and icons of many files at once.
fn load_files(paths: Vec<String>, icon_size: i32) -> Vec<(String, Strings)> {
    let load = |path: &String| {
        let (title, publisher) = version_strings(path);
        (path.clone(), (title, publisher, icons::extract(path, icon_size)))
    };
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    if paths.len() < 8 {
        return paths.iter().map(load).collect();
    }
    std::thread::scope(|scope| {
        let chunks: Vec<_> = paths
            .chunks(paths.len().div_ceil(workers))
            .map(|chunk| scope.spawn(move || chunk.iter().map(load).collect::<Vec<_>>()))
            .collect();
        chunks.into_iter().flat_map(|c| c.join().unwrap_or_default()).collect()
    })
}

unsafe fn token_data(token: HANDLE, class: windows::Win32::Security::TOKEN_INFORMATION_CLASS) -> Option<Vec<u64>> {
    unsafe {
        let mut size = 0u32;
        let _ = GetTokenInformation(token, class, None, 0, &mut size);
        let mut data = vec![0u64; size as usize / 8 + 1];
        GetTokenInformation(token, class, Some(data.as_mut_ptr() as _), size, &mut size).ok()?;
        Some(data)
    }
}

impl Sampler {
    fn new(icon_size: i32) -> Self {
        let mut system = SYSTEM_INFO::default();
        unsafe { GetSystemInfo(&mut system) };
        Self {
            buffer: vec![0; 128 * 1024],
            previous: HashMap::new(),
            infos: HashMap::new(),
            files: HashMap::new(),
            users: HashMap::new(),
            groups: HashMap::new(),
            services: Arc::default(),
            startup: Arc::default(),
            boot: None,
            startup_icons: Arc::default(),
            slow: None,
            hardware: None,
            hardware_at: Instant::now(),
            period: 1000,
            totals: Totals::default(),
            gpu: HashMap::new(),
            devices: Vec::new(),
            last: Instant::now(),
            cpus: system.dwNumberOfProcessors.max(1) as f64,
            icon_size,
            net: None,
            network_bytes: HashMap::new(),
        }
    }

    fn account(&mut self, token: HANDLE) -> String {
        unsafe {
            let Some(data) = token_data(token, TokenUser) else { return String::new() };
            let sid = (*(data.as_ptr() as *const TOKEN_USER)).User.Sid;
            let length = windows::Win32::Security::GetLengthSid(sid) as usize;
            let key = std::slice::from_raw_parts(sid.0 as *const u8, length).to_vec();
            self.users
                .entry(key)
                .or_insert_with(|| {
                    let (mut name, mut domain) = ([0u16; 256], [0u16; 256]);
                    let (mut name_length, mut domain_length) = (256u32, 256u32);
                    let mut kind = SID_NAME_USE::default();
                    let found = LookupAccountSidW(
                        None,
                        sid,
                        Some(PWSTR(name.as_mut_ptr())),
                        &mut name_length,
                        Some(PWSTR(domain.as_mut_ptr())),
                        &mut domain_length,
                        &mut kind,
                    );
                    if found.is_ok() { system::from_wide(&name) } else { String::new() }
                })
                .clone()
        }
    }

    /// Path, command line, owner and architecture. Protected processes stay empty.
    fn inspect(&mut self, pid: u32) -> Info {
        let mut info = Info {
            path: String::new(),
            title: String::new(),
            publisher: String::new(),
            command_line: String::new(),
            user: String::new(),
            architecture: "",
            elevated: None,
            critical: false,
            icon: None,
        };
        unsafe {
            let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return info };
            let mut path = [0u16; 1024];
            let mut length = path.len() as u32;
            if QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut length).is_ok() {
                info.path = String::from_utf16_lossy(&path[..length as usize]);
            }
            const COMMAND_LINE_INFORMATION: u32 = 60;
            let mut size = 0u32;
            NtQueryInformationProcess(process.0 as _, COMMAND_LINE_INFORMATION, std::ptr::null_mut(), 0, &mut size);
            if size as usize >= size_of::<UnicodeString>() {
                let mut data = vec![0u64; size as usize / 8 + 1];
                if NtQueryInformationProcess(process.0 as _, COMMAND_LINE_INFORMATION, data.as_mut_ptr() as _, size, &mut size) >= 0 {
                    let text = &*(data.as_ptr() as *const UnicodeString);
                    if !text.buffer.is_null() {
                        let units = std::slice::from_raw_parts(text.buffer, text.length as usize / 2);
                        info.command_line = String::from_utf16_lossy(units);
                    }
                }
            }
            let mut critical = BOOL(0);
            info.critical = IsProcessCritical(process, &mut critical).is_ok() && critical.as_bool();
            let mut machine = Default::default();
            let mut native = Default::default();
            if IsWow64Process2(process, &mut machine, Some(&mut native)).is_ok() {
                info.architecture = match (machine.0, native.0) {
                    (0, 0x8664) => "x64",
                    (0, 0xAA64) => "ARM64",
                    (0x14C, _) => "x86",
                    _ => "",
                };
            }
            let mut token = HANDLE::default();
            if OpenProcessToken(process, TOKEN_QUERY, &mut token).is_ok() {
                info.user = self.account(token);
                info.elevated = token_data(token, TokenElevation)
                    .map(|d| (*(d.as_ptr() as *const TOKEN_ELEVATION)).TokenIsElevated != 0);
                let _ = CloseHandle(token);
            }
            let _ = CloseHandle(process);
        }
        info
    }

    fn query_processes(&mut self) -> bool {
        const SYSTEM_PROCESS_INFORMATION: u32 = 5;
        const LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
        loop {
            let mut needed = 0u32;
            let length = (self.buffer.len() * 8) as u32;
            let status = unsafe {
                NtQuerySystemInformation(SYSTEM_PROCESS_INFORMATION, self.buffer.as_mut_ptr() as _, length, &mut needed)
            };
            if status == LENGTH_MISMATCH {
                self.buffer.resize(needed as usize / 8 + 16 * 1024, 0);
                continue;
            }
            return status >= 0;
        }
    }

    /// Services and startup entries change rarely.
    fn refresh_slow(&mut self) {
        if self.slow.is_some_and(|at| at.elapsed() < Duration::from_secs(3)) {
            return;
        }
        self.slow = Some(Instant::now());
        self.services = Arc::new(system::services(&mut self.groups));
        let startup = system::startup();
        let missing: Vec<String> = startup
            .iter()
            .map(|s| system::command_path(&s.command))
            .filter(|p| !self.startup_icons.contains_key(p))
            .collect();
        if !missing.is_empty() {
            let mut icons = (*self.startup_icons).clone();
            for (path, (_, publisher, icon)) in load_files(missing, self.icon_size) {
                icons.insert(path, (publisher, icon));
            }
            self.startup_icons = Arc::new(icons);
        }
        self.startup = Arc::new(startup);
        // Written once per boot.
        self.boot.get_or_insert_with(|| Arc::new(Trace::load()));
    }

    fn sample(&mut self) -> Snapshot {
        let mut snapshot = Snapshot::default();
        let elapsed = self.last.elapsed().as_secs_f64().max(0.001);
        self.last = Instant::now();
        let ticks = elapsed * 10_000_000.0 * self.cpus;

        let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if unsafe { GlobalMemoryStatusEx(&mut memory) }.is_ok() {
            snapshot.memory = memory.dwMemoryLoad as f32;
            snapshot.total_memory = memory.ullTotalPhys;
        }
        if !self.query_processes() {
            return snapshot;
        }
        let windows = window_owners();
        let traffic = self.net.as_ref().map(net::Monitor::take).unwrap_or_default();
        snapshot.per_process_network = self.net.is_some();

        let mut seen: HashMap<u32, Previous> = HashMap::with_capacity(self.previous.len());
        let mut alive: HashMap<(u32, i64), Arc<Info>> = HashMap::with_capacity(self.infos.len());
        let mut fresh: Vec<(usize, (u32, i64), Info)> = Vec::new();
        let mut offset = 0usize;
        let mut idle_load = 0.0;
        loop {
            let base = unsafe { (self.buffer.as_ptr() as *const u8).add(offset) };
            let entry = unsafe { &*(base as *const SystemProcess) };
            let pid = entry.pid as u32;
            let cpu_time = entry.user_time + entry.kernel_time;
            let io_bytes = entry.transfers[0] + entry.transfers[1];
            let (mut cpu, mut disk) = (0.0, 0.0);
            if let Some(before) = self.previous.get(&pid).filter(|p| p.create_time == entry.create_time) {
                cpu = ((cpu_time - before.cpu_time) as f64 / ticks * 100.0).clamp(0.0, 100.0) as f32;
                disk = (io_bytes - before.io_bytes).max(0) as f64 / elapsed;
            }
            seen.insert(pid, Previous { create_time: entry.create_time, cpu_time, io_bytes });

            if pid == 0 {
                idle_load = if self.previous.is_empty() { 0.0 } else { (100.0 - cpu).clamp(0.0, 100.0) };
            } else {
                // Thread records follow the process record.
                let threads = unsafe {
                    std::slice::from_raw_parts(
                        base.add(size_of::<SystemProcess>()) as *const SystemThread,
                        entry.threads as usize,
                    )
                };
                let suspended = !threads.is_empty() && threads.iter().all(|t| t.state == 5 && t.reason == 5);
                let name = if entry.image_name.buffer.is_null() {
                    String::from("System")
                } else {
                    let units = unsafe {
                        std::slice::from_raw_parts(entry.image_name.buffer, entry.image_name.length as usize / 2)
                    };
                    String::from_utf16_lossy(units)
                };
                let key = (pid, entry.create_time);
                let bytes = traffic.get(&pid).copied().unwrap_or(0);
                let network_bytes = self.network_bytes.entry(key).or_default();
                *network_bytes += bytes;
                let network_bytes = *network_bytes;
                let info = match self.infos.get(&key) {
                    Some(info) => {
                        alive.insert(key, info.clone());
                        info.clone()
                    }
                    None => {
                        fresh.push((snapshot.procs.len(), key, self.inspect(pid)));
                        Arc::new(Info {
                            path: String::new(),
                            title: String::new(),
                            publisher: String::new(),
                            command_line: String::new(),
                            user: String::new(),
                            architecture: "",
                            elevated: None,
                            critical: false,
                            icon: None,
                        })
                    }
                };
                snapshot.procs.push(Proc {
                    pid,
                    parent: entry.parent as u32,
                    session: entry.session,
                    name,
                    info,
                    create_time: entry.create_time,
                    cpu,
                    cpu_time,
                    memory: entry.private_working_set.max(0) as u64,
                    working_set: entry.working_set as u64,
                    peak_working_set: entry.peak_working_set as u64,
                    commit: entry.commit as u64,
                    paged_pool: entry.paged_pool as u64,
                    nonpaged_pool: entry.nonpaged_pool as u64,
                    page_faults: entry.page_faults,
                    priority: entry.base_priority,
                    handles: entry.handles,
                    threads: entry.threads,
                    operations: entry.operations,
                    transfers: entry.transfers,
                    disk,
                    network: bytes as f64 * 8.0 / elapsed,
                    network_bytes,
                    gpu: 0.0,
                    suspended,
                    window: windows.contains(&pid),
                });
            }

            if entry.next_entry_offset == 0 {
                break;
            }
            offset += entry.next_entry_offset as usize;
        }

        // Version strings and icons of new images are read in parallel.
        let mut missing: Vec<String> = fresh
            .iter()
            .map(|f| f.2.path.clone())
            .filter(|p| !self.files.contains_key(p))
            .collect();
        missing.sort();
        missing.dedup();
        for (path, strings) in load_files(missing, self.icon_size) {
            self.files.insert(path, strings);
        }
        for (index, key, mut info) in fresh {
            if let Some((title, publisher, icon)) = self.files.get(&info.path) {
                info.title = title.clone();
                info.publisher = publisher.clone();
                info.icon = icon.clone();
            }
            if info.title.is_empty() {
                info.title = snapshot.procs[index].name.trim_end_matches(".exe").to_string();
            }
            let info = Arc::new(info);
            alive.insert(key, info.clone());
            snapshot.procs[index].info = info;
        }
        self.previous = seen;
        self.network_bytes.retain(|key, _| alive.contains_key(key));
        self.infos = alive;

        // Performance counters are slow and noisy, so never more often than twice a second.
        let due = Duration::from_millis(self.period.max(500) * 9 / 10);
        if self.hardware.is_some() && (self.hardware_at.elapsed() >= due || self.devices.is_empty()) {
            let since = self.hardware_at.elapsed().as_secs_f64().max(0.001);
            self.hardware_at = Instant::now();
            let threads = snapshot.procs.iter().map(|p| p.threads).sum();
            let handles = snapshot.procs.iter().map(|p| p.handles).sum();
            let compressed =
                snapshot.procs.iter().find(|p| p.name == "Memory Compression").map_or(0, |p| p.working_set);
            if let Some(hardware) = &mut self.hardware {
                let (totals, gpu, devices) =
                    hardware.read(since, (snapshot.procs.len(), threads, handles), compressed);
                self.totals = totals;
                self.gpu = gpu.clone();
                self.devices = devices;
            }
        }
        for p in &mut snapshot.procs {
            p.gpu = self.gpu.get(&p.pid).copied().unwrap_or(0.0).min(100.0);
        }
        snapshot.cpu = if self.devices.is_empty() { idle_load } else { self.totals.cpu };
        snapshot.disk = self.totals.disk;
        snapshot.gpu = self.totals.gpu;
        snapshot.network_percent = self.totals.network_percent;
        snapshot.network_bits = self.totals.network_bits;
        snapshot.link_speed = self.totals.link_speed;
        snapshot.devices = self.devices.clone();
        snapshot.services = self.services.clone();
        snapshot.startup = self.startup.clone();
        snapshot.boot = self.boot.clone().unwrap_or_default();
        snapshot.startup_icons = self.startup_icons.clone();
        snapshot
    }
}

unsafe extern "system" fn collect_window(window: HWND, parameter: LPARAM) -> BOOL {
    unsafe {
        let visible = IsWindowVisible(window).as_bool()
            && GetWindow(window, GW_OWNER).map_or(true, |o| o.is_invalid())
            && GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 == 0
            && GetWindowTextLengthW(window) > 0;
        if visible {
            let mut pid = 0u32;
            GetWindowThreadProcessId(window, Some(&mut pid));
            (*(parameter.0 as *mut HashSet<u32>)).insert(pid);
        }
    }
    BOOL(1)
}

fn window_owners() -> HashSet<u32> {
    let mut owners = HashSet::new();
    unsafe {
        let _ = EnumWindows(Some(collect_window), LPARAM(&mut owners as *mut _ as isize));
    }
    owners
}

/// Affinity mask of a process and of the system.
pub fn affinity(pid: u32) -> Option<(usize, usize)> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut own, mut system) = (0usize, 0usize);
        let found = GetProcessAffinityMask(process, &mut own, &mut system).is_ok();
        let _ = CloseHandle(process);
        found.then_some((own, system))
    }
}

/// Samples on a background thread, starting before the window exists.
/// `first` fires once the first snapshot is in the slot.
pub fn spawn(
    window: Arc<AtomicIsize>,
    slot: Arc<Mutex<Option<Snapshot>>>,
    control: Receiver<Control>,
    first: Sender<()>,
    period: u64,
    icon_size: i32,
) {
    std::thread::spawn(move || {
        let mut sampler = Sampler::new(icon_size);
        let publish = |snapshot: Snapshot| {
            *slot.lock().unwrap() = Some(snapshot);
            let window = window.load(Ordering::Acquire);
            if window != 0 {
                unsafe {
                    let _ = PostMessageW(Some(HWND(window as _)), WM_SNAPSHOT, WPARAM(0), LPARAM(0));
                }
            }
        };
        publish(sampler.sample());
        let _ = first.send(());
        // Opening PDH and enumerating services takes a while, so the list goes out first.
        sampler.hardware = Some(Hardware::open());
        sampler.net = net::Monitor::start();
        sampler.refresh_slow();
        let mut period = period;
        sampler.period = period;
        let mut wait = 200u64;
        loop {
            match control.recv_timeout(Duration::from_millis(wait)) {
                Ok(Control::Period(value)) => {
                    period = value;
                    sampler.period = value;
                    if let Some(net) = &sampler.net {
                        net.enable(value != 0);
                    }
                    wait = if period == 0 { 3_600_000 } else { 1 };
                    continue;
                }
                Ok(Control::Refresh) => sampler.slow = None,
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    if period == 0 {
                        continue;
                    }
                }
            }
            sampler.refresh_slow();
            publish(sampler.sample());
            wait = if period == 0 { 3_600_000 } else { period };
        }
    });
}
