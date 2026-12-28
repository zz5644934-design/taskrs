//! Performance counters and static hardware facts for the Performance page.

use crate::lang::{self, fill, number, tr};
use std::collections::HashMap;

use windows::Win32::Foundation::{CloseHandle, LUID};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Performance::*;
use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::Threading::{IsProcessorFeaturePresent, PROCESSOR_FEATURE_ID};
use windows::core::{PCWSTR, w};

use crate::system::{from_wide, read_dword, read_string, wide};

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
}

#[derive(Clone)]
pub struct Chart {
    pub label: String,
    /// Current value of the first and, for rate charts, the dashed second line.
    pub value: f64,
    pub second: Option<f64>,
    /// 100 for percentages; rate charts scale to their history.
    pub maximum: Option<f64>,
}

#[derive(Clone)]
pub struct Device {
    pub id: String,
    pub kind: Kind,
    pub title: String,
    pub model: String,
    pub sidebar: Vec<String>,
    pub charts: Vec<Chart>,
    pub big: Vec<(&'static str, String)>,
    pub table: Vec<(&'static str, String)>,
}

#[derive(Clone, Copy, Default)]
pub struct Totals {
    pub cpu: f32,
    pub disk: f32,
    pub gpu: f32,
    pub network_percent: f32,
    pub network_bits: f64,
    pub link_speed: f64,
}

struct Disk {
    model: String,
    capacity: u64,
    kind: String,
}

struct Gpu {
    name: String,
    luid: String,
    dedicated: u64,
    shared: u64,
    driver: String,
    date: String,
}

struct Processor {
    name: String,
    base_mhz: u32,
    sockets: u32,
    cores: u32,
    logical: u32,
    cache: [u64; 3],
    virtualization: bool,
}

struct Modules {
    speed: u16,
    slots: u32,
    used: u32,
    form: &'static str,
}

pub struct Hardware {
    query: PDH_HQUERY,
    counters: HashMap<&'static str, PDH_HCOUNTER>,
    processor: Processor,
    modules: Modules,
    disks: HashMap<String, Disk>,
    gpus: Vec<Gpu>,
    network: HashMap<u64, (u64, u64)>,
    cached_gpu: HashMap<u32, f32>,
}

const COUNTERS: [(&str, PCWSTR); 11] = [
    ("utility", w!("\\Processor Information(_Total)\\% Processor Utility")),
    ("performance", w!("\\Processor Information(_Total)\\% Processor Performance")),
    ("idle", w!("\\PhysicalDisk(*)\\% Idle Time")),
    ("read", w!("\\PhysicalDisk(*)\\Disk Read Bytes/sec")),
    ("write", w!("\\PhysicalDisk(*)\\Disk Write Bytes/sec")),
    ("response", w!("\\PhysicalDisk(*)\\Avg. Disk sec/Transfer")),
    ("gpu", w!("\\GPU Engine(*)\\Utilization Percentage")),
    ("dedicated", w!("\\GPU Adapter Memory(*)\\Dedicated Usage")),
    ("shared", w!("\\GPU Adapter Memory(*)\\Shared Usage")),
    ("standby", w!("\\Memory\\Standby Cache Normal Priority Bytes")),
    ("modified", w!("\\Memory\\Modified Page List Bytes")),
];

pub fn bytes(value: f64) -> String {
    let (value, unit) = if value >= 1e12 / 1.024 {
        (value / 1_099_511_627_776.0, tr("TB"))
    } else if value >= 1_073_741_824.0 {
        (value / 1_073_741_824.0, tr("GB"))
    } else {
        (value / 1_048_576.0, tr("MB"))
    };
    let digits = if value >= 100.0 { 0 } else { 1 };
    format!("{} {unit}", number(value, digits))
}

pub fn rate(value: f64) -> String {
    if value >= 1_048_576.0 {
        format!("{} {}", number(value / 1_048_576.0, 1), tr("MB/s"))
    } else {
        format!("{:.0} {}", value / 1024.0, tr("KB/s"))
    }
}

pub fn bit_rate(bits: f64) -> String {
    if bits >= 1e6 {
        format!("{} {}", number(bits / 1e6, 1), tr("Mbps"))
    } else {
        format!("{:.0} {}", bits / 1e3, tr("Kbps"))
    }
}

fn uptime() -> String {
    let seconds = unsafe { GetTickCount64() } / 1000;
    format!("{}:{:02}:{:02}:{:02}", seconds / 86400, seconds / 3600 % 24, seconds / 60 % 60, seconds % 60)
}

fn processor() -> Processor {
    const PATH: &str = "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0";
    let mut result = Processor {
        name: read_string(HKEY_LOCAL_MACHINE, PATH, "ProcessorNameString").unwrap_or_default().trim().to_string(),
        base_mhz: read_dword(HKEY_LOCAL_MACHINE, PATH, "~MHz").unwrap_or(0),
        sockets: 0,
        cores: 0,
        logical: 0,
        cache: [0; 3],
        virtualization: unsafe { IsProcessorFeaturePresent(PROCESSOR_FEATURE_ID(21)) }.as_bool(),
    };
    let mut system = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut system) };
    result.logical = system.dwNumberOfProcessors;
    unsafe {
        let mut size = 0u32;
        let _ = GetLogicalProcessorInformationEx(RelationAll, None, &mut size);
        let mut data = vec![0u64; size as usize / 8 + 1];
        if GetLogicalProcessorInformationEx(RelationAll, Some(data.as_mut_ptr() as _), &mut size).is_err() {
            return result;
        }
        let raw = std::slice::from_raw_parts(data.as_ptr() as *const u8, size as usize);
        let number = |at: usize| u32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
        let mut at = 0usize;
        while at + 8 <= raw.len() {
            let length = number(at + 4) as usize;
            match number(at) {
                0 => result.cores += 1,
                3 => result.sockets += 1,
                2 => {
                    let level = raw[at + 8] as usize;
                    if (1..=3).contains(&level) {
                        result.cache[level - 1] += number(at + 12) as u64;
                    }
                }
                _ => {}
            }
            if length == 0 {
                break;
            }
            at += length;
        }
    }
    result
}

/// Memory module facts from the SMBIOS type 17 records.
fn modules() -> Modules {
    let mut result = Modules { speed: 0, slots: 0, used: 0, form: "" };
    let provider = FIRMWARE_TABLE_PROVIDER(u32::from_be_bytes(*b"RSMB"));
    let size = unsafe { GetSystemFirmwareTable(provider, 0, None) } as usize;
    let mut data = vec![0u8; size];
    if size < 8 || unsafe { GetSystemFirmwareTable(provider, 0, Some(&mut data)) } == 0 {
        return result;
    }
    let mut at = 8;
    while at + 4 <= data.len() {
        let (kind, length) = (data[at], data[at + 1] as usize);
        if length < 4 || at + length > data.len() {
            break;
        }
        let word = |offset: usize| {
            if offset + 2 <= length { u16::from_le_bytes([data[at + offset], data[at + offset + 1]]) } else { 0 }
        };
        // The system ROM is listed as a flash memory device, not a module.
        if kind == 17 && !(length > 0x12 && data[at + 0x12] == 0x09) {
            result.slots += 1;
            if word(0x0C) != 0 {
                result.used += 1;
                let configured = word(0x20);
                result.speed = if configured != 0 { configured } else { word(0x15) };
                result.form = match data[at + 0x0E] {
                    0x09 => "DIMM",
                    0x0D => "SODIMM",
                    _ => tr("Other"),
                };
            }
        }
        at += length;
        while at + 1 < data.len() && (data[at] != 0 || data[at + 1] != 0) {
            at += 1;
        }
        at += 2;
    }
    result
}

fn disk(number: u32) -> Option<Disk> {
    let path = wide(&format!("\\\\.\\PhysicalDrive{number}"));
    unsafe {
        // Zero access rights are enough for these queries and need no elevation.
        let device = CreateFileW(
            PCWSTR(path.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()?;
        let control = |code: u32, input: Option<&[u32; 3]>, output: &mut [u8]| {
            let mut returned = 0u32;
            DeviceIoControl(
                device,
                code,
                input.map(|i| i.as_ptr() as _),
                if input.is_some() { 12 } else { 0 },
                Some(output.as_mut_ptr() as _),
                output.len() as u32,
                Some(&mut returned),
                None,
            )
            .is_ok()
        };
        let mut result = Disk { model: String::new(), capacity: 0, kind: String::new() };
        let mut geometry = [0u8; 256];
        if control(0x000700A0, None, &mut geometry) {
            result.capacity = u64::from_le_bytes(geometry[24..32].try_into().unwrap_or_default());
        }
        let mut descriptor = [0u8; 1024];
        let mut bus = "";
        if control(0x002D1400, Some(&[0, 0, 0]), &mut descriptor) {
            let text = |at: usize| {
                let offset = u32::from_le_bytes(descriptor[at..at + 4].try_into().unwrap_or_default()) as usize;
                if offset == 0 || offset >= descriptor.len() {
                    return String::new();
                }
                let end = descriptor[offset..].iter().position(|&b| b == 0).unwrap_or(0);
                String::from_utf8_lossy(&descriptor[offset..offset + end]).trim().to_string()
            };
            result.model = format!("{} {}", text(12), text(16)).trim().to_string();
            bus = match descriptor[28] {
                7 => "USB",
                8 => "RAID",
                11 => "SATA",
                17 => "NVMe",
                _ => "",
            };
        }
        let mut penalty = [0u8; 16];
        let media = match control(0x002D1400, Some(&[7, 0, 0]), &mut penalty) {
            true if penalty[8] != 0 => "HDD",
            true => "SSD",
            false => tr("Disk"),
        };
        result.kind = if bus.is_empty() { media.to_string() } else { format!("{media} ({bus})") };
        let _ = CloseHandle(device);
        Some(result)
    }
}

fn gpus() -> Vec<Gpu> {
    let mut list = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return list };
    for index in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else { break };
        let Ok(description) = (unsafe { adapter.GetDesc1() }) else { continue };
        // Skip the software adapter.
        if description.Flags & 2 != 0 {
            continue;
        }
        let name = from_wide(&description.Description);
        let LUID { LowPart, HighPart } = description.AdapterLuid;
        let (mut driver, mut date) = (String::new(), String::new());
        for slot in 0..10 {
            let path = format!(
                "SYSTEM\\CurrentControlSet\\Control\\Class\\{{4d36e968-e325-11ce-bfc1-08002be10318}}\\{slot:04}"
            );
            if read_string(HKEY_LOCAL_MACHINE, &path, "DriverDesc").as_deref() == Some(name.as_str()) {
                driver = read_string(HKEY_LOCAL_MACHINE, &path, "DriverVersion").unwrap_or_default();
                date = read_string(HKEY_LOCAL_MACHINE, &path, "DriverDate").unwrap_or_default();
                break;
            }
        }
        list.push(Gpu {
            luid: format!("luid_0x{HighPart:08X}_0x{LowPart:08X}").to_lowercase(),
            dedicated: description.DedicatedVideoMemory as u64,
            shared: description.SharedSystemMemory as u64,
            name,
            driver,
            date,
        });
    }
    list
}

impl Hardware {
    pub fn open() -> Self {
        let mut query = PDH_HQUERY::default();
        let mut counters = HashMap::new();
        unsafe {
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) == 0 {
                for (name, path) in COUNTERS {
                    let mut counter = PDH_HCOUNTER::default();
                    if PdhAddEnglishCounterW(query, path, 0, &mut counter) == 0 {
                        counters.insert(name, counter);
                    }
                }
                PdhCollectQueryData(query);
            }
        }
        Self {
            query,
            counters,
            processor: processor(),
            modules: modules(),
            disks: HashMap::new(),
            gpus: gpus(),
            network: HashMap::new(),
            cached_gpu: HashMap::new(),
        }
    }

    fn value(&self, name: &str) -> f64 {
        let Some(&counter) = self.counters.get(name) else { return 0.0 };
        unsafe {
            let mut value = PDH_FMT_COUNTERVALUE::default();
            // The utility counter may exceed 100 and must not be capped by PDH.
            let format = PDH_FMT(PDH_FMT_DOUBLE.0 | 0x8000);
            if PdhGetFormattedCounterValue(counter, format, None, &mut value) == 0 {
                value.Anonymous.doubleValue
            } else {
                0.0
            }
        }
    }

    fn instances(&self, name: &str) -> Vec<(String, f64)> {
        let mut list = Vec::new();
        let Some(&counter) = self.counters.get(name) else { return list };
        unsafe {
            let (mut size, mut count) = (0u32, 0u32);
            PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            if size == 0 {
                return list;
            }
            let mut buffer = vec![0u64; size as usize / 8 + 1];
            let items = buffer.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) == 0 {
                for item in std::slice::from_raw_parts(items, count as usize) {
                    list.push((item.szName.to_string().unwrap_or_default(), item.FmtValue.Anonymous.doubleValue));
                }
            }
        }
        list
    }

    /// Returns totals, per process GPU load and one entry per device.
    pub fn read(
        &mut self,
        elapsed: f64,
        counts: (usize, u32, u32),
        compressed: u64,
    ) -> (Totals, &HashMap<u32, f32>, Vec<Device>) {
        unsafe { PdhCollectQueryData(self.query) };
        let mut totals = Totals { cpu: self.value("utility").clamp(0.0, 100.0) as f32, ..Default::default() };
        let mut devices = Vec::new();
        devices.push(self.cpu(totals.cpu, counts));
        devices.push(self.memory(compressed));
        self.disks_into(&mut devices, &mut totals);
        self.network_into(elapsed, &mut devices, &mut totals);
        self.gpus_into(&mut devices, &mut totals);
        (totals, &self.cached_gpu, devices)
    }

    fn cpu(&self, load: f32, (processes, threads, handles): (usize, u32, u32)) -> Device {
        let p = &self.processor;
        let speed = p.base_mhz as f64 * self.value("performance") / 100.0 / 1000.0;
        let speed = format!("{} {}", number(speed, 2), tr("GHz"));
        Device {
            id: "cpu".into(),
            kind: Kind::Cpu,
            title: tr("CPU").into(),
            model: p.name.clone(),
            sidebar: vec![format!("{load:.0}% {speed}")],
            charts: vec![Chart {
                label: tr("% Utilization").into(),
                value: load as f64,
                second: None,
                maximum: Some(100.0),
            }],
            big: vec![
                (tr("Utilization"), format!("{load:.0}%")),
                (tr("Speed"), speed),
                (tr("Processes"), processes.to_string()),
                (tr("Threads"), threads.to_string()),
                (tr("Handles"), handles.to_string()),
                (tr("Up time"), uptime()),
            ],
            table: vec![
                (tr("Base speed:"), format!("{} {}", number(p.base_mhz as f64 / 1000.0, 2), tr("GHz"))),
                (tr("Sockets:"), p.sockets.to_string()),
                (tr("Cores:"), p.cores.to_string()),
                (tr("Logical processors:"), p.logical.to_string()),
                (tr("Virtualization:"), if p.virtualization { tr("Enabled") } else { tr("Disabled") }.into()),
                (tr("L1 cache:"), bytes(p.cache[0] as f64)),
                (tr("L2 cache:"), bytes(p.cache[1] as f64)),
                (tr("L3 cache:"), bytes(p.cache[2] as f64)),
            ],
        }
    }

    fn memory(&self, compressed: u64) -> Device {
        let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        let mut info = PERFORMANCE_INFORMATION::default();
        let mut installed = 0u64;
        unsafe {
            let _ = GlobalMemoryStatusEx(&mut status);
            let _ = GetPerformanceInfo(&mut info, size_of::<PERFORMANCE_INFORMATION>() as u32);
            let _ = GetPhysicallyInstalledSystemMemory(&mut installed);
        }
        let page = info.PageSize as f64;
        let total = status.ullTotalPhys as f64;
        let used = total - status.ullAvailPhys as f64;
        let cached = self.value("standby") + self.value("modified");
        let gb = |v: f64| number(v / 1_073_741_824.0, 1);
        let mut table = vec![(tr("Hardware reserved:"), bytes((installed as f64 * 1024.0 - total).max(0.0)))];
        if self.modules.slots > 0 {
            table.insert(0, (tr("Form factor:"), self.modules.form.into()));
            table.insert(0, (tr("Slots used:"), fill("{0} of {1}", &[&self.modules.used.to_string(), &self.modules.slots.to_string()])));
            table.insert(0, (tr("Speed:"), format!("{} {}", self.modules.speed, tr("MT/s"))));
        }
        Device {
            id: "memory".into(),
            kind: Kind::Memory,
            title: tr("Memory").into(),
            model: bytes(installed as f64 * 1024.0),
            sidebar: vec![format!("{}/{} {} ({}%)", gb(used), gb(total), tr("GB"), status.dwMemoryLoad)],
            charts: vec![Chart {
                label: tr("Memory usage").into(),
                value: used / total.max(1.0) * 100.0,
                second: None,
                maximum: Some(100.0),
            }],
            big: vec![
                (tr("In use (Compressed)"), format!("{} ({})", bytes(used), bytes(compressed as f64))),
                (tr("Available"), bytes(status.ullAvailPhys as f64)),
                (
                    tr("Committed"),
                    format!("{}/{} {}", gb(info.CommitTotal as f64 * page), gb(info.CommitLimit as f64 * page), tr("GB")),
                ),
                (tr("Cached"), bytes(cached)),
                (tr("Paged pool"), bytes(info.KernelPaged as f64 * page)),
                (tr("Non-paged pool"), bytes(info.KernelNonpaged as f64 * page)),
            ],
            table,
        }
    }

    fn disks_into(&mut self, devices: &mut Vec<Device>, totals: &mut Totals) {
        let pick = |list: &[(String, f64)], name: &str| list.iter().find(|i| i.0 == name).map_or(0.0, |i| i.1);
        let (read, write, response) =
            (self.instances("read"), self.instances("write"), self.instances("response"));
        let mut idle = self.instances("idle");
        idle.retain(|i| i.0 != "_Total");
        idle.sort_by(|a, b| a.0.cmp(&b.0));
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        for (name, idle) in idle {
            let mut words = name.split_whitespace();
            let Some(number) = words.next().and_then(|n| n.parse::<u32>().ok()) else { continue };
            let letters: Vec<&str> = words.collect();
            if !self.disks.contains_key(&name) {
                let Some(found) = disk(number) else { continue };
                self.disks.insert(name.clone(), found);
            }
            let info = &self.disks[&name];
            let active = (100.0 - idle).clamp(0.0, 100.0);
            totals.disk = totals.disk.max(active as f32);
            let (read, write) = (pick(&read, &name), pick(&write, &name));
            let title = fill("Disk {0} ({1})", &[&number.to_string(), &letters.join(" ")]);
            devices.push(Device {
                id: format!("disk{number}"),
                kind: Kind::Disk,
                title,
                model: info.model.clone(),
                sidebar: vec![info.kind.clone(), format!("{active:.0}%")],
                charts: vec![
                    Chart { label: tr("Active time").into(), value: active, second: None, maximum: Some(100.0) },
                    Chart {
                        label: tr("Disk transfer rate").into(),
                        value: read,
                        second: Some(write),
                        maximum: None,
                    },
                ],
                big: vec![
                    (tr("Active time"), format!("{active:.0}%")),
                    (
                        tr("Average response time"),
                        format!("{} {}", lang::number(pick(&response, &name) * 1000.0, 1), tr("ms")),
                    ),
                    (tr("Read speed"), rate(read)),
                    (tr("Write speed"), rate(write)),
                ],
                table: vec![
                    (tr("Capacity:"), bytes(info.capacity as f64)),
                    (tr("System disk:"), if letters.contains(&system.as_str()) { tr("Yes") } else { tr("No") }.into()),
                    (tr("Type:"), info.kind.clone()),
                ],
            });
        }
    }

    fn network_into(&mut self, elapsed: f64, devices: &mut Vec<Device>, totals: &mut Totals) {
        unsafe {
            let mut table = std::ptr::null_mut::<MIB_IF_TABLE2>();
            if GetIfTable2(&mut table).is_err() {
                return;
            }
            let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
            for row in rows {
                // Bit 0 marks a hardware interface.
                let hardware = row.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
                if !hardware || row.OperStatus.0 != 1 {
                    continue;
                }
                let key = row.InterfaceLuid.Value;
                let (sent, received) = (row.OutOctets, row.InOctets);
                let before = self.network.insert(key, (sent, received)).unwrap_or((sent, received));
                let send = sent.saturating_sub(before.0) as f64 * 8.0 / elapsed;
                let receive = received.saturating_sub(before.1) as f64 * 8.0 / elapsed;
                totals.network_bits += send + receive;
                totals.link_speed = totals.link_speed.max(row.ReceiveLinkSpeed as f64);
                let speed = row.ReceiveLinkSpeed.max(1) as f64;
                totals.network_percent =
                    totals.network_percent.max(((send + receive) / speed * 100.0).min(100.0) as f32);
                let kind = if row.Type == 71 { "Wi-Fi" } else { "Ethernet" };
                devices.push(Device {
                    id: format!("net{key}"),
                    kind: Kind::Network,
                    title: from_wide(&row.Alias),
                    model: from_wide(&row.Description),
                    sidebar: vec![kind.into(), fill("S: {0} R: {1}", &[&bit_rate(send), &bit_rate(receive)])],
                    charts: vec![Chart {
                        label: tr("Throughput").into(),
                        value: receive,
                        second: Some(send),
                        maximum: None,
                    }],
                    big: vec![(tr("Send"), bit_rate(send)), (tr("Receive"), bit_rate(receive))],
                    table: vec![
                        (tr("Adapter name:"), from_wide(&row.Alias)),
                        (tr("Connection type:"), kind.into()),
                        (tr("Link speed:"), bit_rate(row.ReceiveLinkSpeed as f64)),
                    ],
                });
            }
            FreeMibTable(table as _);
        }
    }

    fn gpus_into(&mut self, devices: &mut Vec<Device>, totals: &mut Totals) {
        const ENGINES: [(&str, &str); 4] =
            [("3D", "3D"), ("Copy", "Copy"), ("VideoDecode", "Video Decode"), ("VideoEncode", "Video Encode")];
        let engines = self.instances("gpu");
        let dedicated = self.instances("dedicated");
        let shared = self.instances("shared");
        let mut per_pid: HashMap<u32, f32> = HashMap::new();
        for (number, gpu) in self.gpus.iter().enumerate() {
            let mut load: HashMap<String, (f64, String)> = HashMap::new();
            for (name, value) in &engines {
                let lower = name.to_lowercase();
                if !lower.contains(&gpu.luid) {
                    continue;
                }
                let Some(rest) = name.strip_prefix("pid_") else { continue };
                let Some((pid, engine)) = rest.split_once('_') else { continue };
                let kind = engine.split("engtype_").nth(1).unwrap_or_default().replace(' ', "");
                load.entry(engine.to_string()).or_insert((0.0, kind)).0 += value;
                if let Ok(pid) = pid.parse::<u32>() {
                    let slot = per_pid.entry(pid).or_default();
                    *slot = slot.max(*value as f32);
                }
            }
            let of_kind = |kind: &str| {
                load.values().filter(|v| v.1 == kind).map(|v| v.0).fold(0.0, f64::max).min(100.0)
            };
            let total = load.values().map(|v| v.0).fold(0.0, f64::max).min(100.0);
            totals.gpu = totals.gpu.max(total as f32);
            let memory = |list: &[(String, f64)]| {
                list.iter().filter(|i| i.0.to_lowercase().contains(&gpu.luid)).map(|i| i.1).sum::<f64>()
            };
            let (own, borrowed) = (memory(&dedicated), memory(&shared));
            devices.push(Device {
                id: format!("gpu{number}"),
                kind: Kind::Gpu,
                title: fill("GPU {0}", &[&number.to_string()]),
                model: gpu.name.clone(),
                sidebar: vec![gpu.name.clone(), format!("{total:.0}%")],
                charts: ENGINES
                    .iter()
                    .map(|&(key, label)| Chart {
                        label: label.into(),
                        value: of_kind(key),
                        second: None,
                        maximum: Some(100.0),
                    })
                    .collect(),
                big: vec![
                    (tr("Utilization"), format!("{total:.0}%")),
                    (tr("GPU memory"), format!("{}/{}", bytes(own + borrowed), bytes((gpu.dedicated + gpu.shared) as f64))),
                    (tr("Dedicated GPU memory"), format!("{}/{}", bytes(own), bytes(gpu.dedicated as f64))),
                    (tr("Shared GPU memory"), format!("{}/{}", bytes(borrowed), bytes(gpu.shared as f64))),
                ],
                table: vec![(tr("Driver version:"), gpu.driver.clone()), (tr("Driver date:"), gpu.date.clone())],
            });
        }
        self.cached_gpu = per_pid;
    }
}
