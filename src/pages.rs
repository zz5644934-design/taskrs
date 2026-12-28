//! Turns a snapshot into the rows of each table page.

use crate::lang::{fill, separators, tr};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::data::{Proc, Snapshot};
use crate::icons::Icon;
use crate::system;

pub const PROCESSES: usize = 0;
pub const PERFORMANCE: usize = 1;
pub const HISTORY: usize = 2;
pub const STARTUP: usize = 3;
pub const USERS: usize = 4;
pub const DETAILS: usize = 5;
pub const SERVICES: usize = 6;
pub const SETTINGS: usize = 7;

pub struct Spec {
    pub key: &'static str,
    pub title: &'static str,
    pub width: f32,
    pub right: bool,
    pub shown: bool,
}

const fn spec(key: &'static str, title: &'static str, width: f32, right: bool, shown: bool) -> Spec {
    Spec { key, title, width, right, shown }
}

const PROCESS_COLUMNS: &[Spec] = &[
    spec("name", "Name", 148.0, false, true),
    spec("status", "Status", 100.0, false, false),
    spec("publisher", "Publisher", 140.0, false, false),
    spec("pid", "PID", 73.0, true, false),
    spec("image", "Process name", 140.0, false, false),
    spec("command", "Command line", 260.0, false, false),
    spec("cpu", "CPU", 73.0, true, true),
    spec("memory", "Memory", 73.0, true, true),
    spec("disk", "Disk", 73.0, true, true),
    spec("network", "Network", 73.0, true, true),
    spec("gpu", "GPU", 73.0, true, true),
];

const USER_COLUMNS: &[Spec] = &[
    spec("name", "User", 215.0, false, true),
    spec("status", "Status", 120.0, false, true),
    spec("cpu", "CPU", 73.0, true, true),
    spec("memory", "Memory", 73.0, true, true),
    spec("disk", "Disk", 73.0, true, true),
    spec("network", "Network", 73.0, true, true),
];

const DETAIL_COLUMNS: &[Spec] = &[
    spec("name", "Name", 145.0, false, true),
    spec("pid", "PID", 49.0, false, true),
    spec("status", "Status", 100.0, false, true),
    spec("user", "User name", 82.0, false, true),
    spec("cpu", "CPU", 39.0, true, true),
    spec("memory", "Memory (active private working set)", 80.0, true, true),
    spec("arch", "Architecture", 60.0, false, true),
    spec("description", "Description", 187.0, false, true),
    spec("session", "Session ID", 60.0, true, false),
    spec("cputime", "CPU time", 70.0, true, false),
    spec("working", "Working set (memory)", 90.0, true, false),
    spec("peak", "Peak working set (memory)", 90.0, true, false),
    spec("commit", "Commit size", 90.0, true, false),
    spec("paged", "Paged pool", 80.0, true, false),
    spec("nonpaged", "NP pool", 80.0, true, false),
    spec("faults", "Page faults", 80.0, true, false),
    spec("priority", "Base priority", 90.0, false, false),
    spec("handles", "Handles", 75.0, true, false),
    spec("threads", "Threads", 55.0, true, false),
    spec("reads", "I/O reads", 90.0, true, false),
    spec("writes", "I/O writes", 90.0, true, false),
    spec("other", "I/O other", 90.0, true, false),
    spec("readbytes", "I/O read bytes", 100.0, true, false),
    spec("writebytes", "I/O write bytes", 100.0, true, false),
    spec("elevated", "Elevated", 90.0, false, false),
    spec("path", "Image path name", 260.0, false, false),
    spec("command", "Command line", 260.0, false, false),
    spec("gpu", "GPU", 50.0, true, false),
];

const SERVICE_COLUMNS: &[Spec] = &[
    spec("name", "Name", 177.0, false, true),
    spec("pid", "PID", 50.0, false, true),
    spec("description", "Description", 311.0, false, true),
    spec("status", "Status", 100.0, false, true),
    spec("group", "Group", 100.0, false, true),
];

const STARTUP_COLUMNS: &[Spec] = &[
    spec("name", "Name", 215.0, false, true),
    spec("publisher", "Publisher", 150.0, false, true),
    spec("status", "Status", 100.0, false, true),
    spec("impact", "Startup impact", 100.0, false, true),
    spec("command", "Command line", 260.0, false, false),
];

const HISTORY_COLUMNS: &[Spec] = &[
    spec("name", "Name", 198.0, false, true),
    spec("cputime", "CPU time", 107.0, true, true),
    spec("network", "Network", 107.0, true, true),
    spec("notifications", "Notifications", 107.0, true, true),
];

pub fn specs(page: usize) -> &'static [Spec] {
    match page {
        PROCESSES => PROCESS_COLUMNS,
        USERS => USER_COLUMNS,
        DETAILS => DETAIL_COLUMNS,
        SERVICES => SERVICE_COLUMNS,
        STARTUP => STARTUP_COLUMNS,
        HISTORY => HISTORY_COLUMNS,
        _ => &[],
    }
}

#[derive(Default)]
pub struct Cell {
    pub text: String,
    /// Numeric sort key; text columns sort by their text.
    pub number: Option<f64>,
    /// Heat map level, 0 for none.
    pub heat: u8,
}

#[derive(Default)]
pub struct Row {
    pub id: String,
    pub cells: Vec<Cell>,
    pub icon: Option<Arc<Icon>>,
    /// Key of the icon bitmap cache.
    pub icon_key: String,
    pub child: bool,
    pub expandable: bool,
    pub pids: Vec<u32>,
    pub path: String,
    pub name: String,
    /// Service name or startup entry name.
    pub key: String,
    pub enabled: bool,
}

fn text(value: impl Into<String>) -> Cell {
    Cell { text: value.into(), ..Default::default() }
}

fn number(value: f64, shown: String) -> Cell {
    Cell { text: shown, number: Some(value), heat: 0 }
}

/// Digits grouped by thousands as the region writes them.
pub fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(separators().1);
        }
        out.push(c);
    }
    out
}

fn decimal(value: f64) -> String {
    let tenths = (value * 10.0).round() as u64;
    format!("{}{}{}", grouped(tenths / 10), separators().0, tenths % 10)
}

/// Levels and thresholds of the dark theme heat map in Taskmgr.exe.
fn heat(intensity: f64) -> u8 {
    match intensity {
        v if v <= 1.0 => 1,
        v if v <= 40.0 => 2,
        v if v <= 60.0 => 3,
        v if v <= 80.0 => 4,
        _ => 5,
    }
}

fn load(value: f32) -> Cell {
    let shown = if value < 0.05 { "0%".into() } else { format!("{}%", decimal(value as f64)) };
    Cell { text: shown, number: Some(value as f64), heat: heat(value as f64) }
}

fn memory(value: u64, total: u64) -> Cell {
    Cell {
        text: format!("{} {}", decimal(value as f64 / 1_048_576.0), tr("MB")),
        number: Some(value as f64),
        heat: heat(value as f64 / total.max(1) as f64 * 100.0),
    }
}

fn throughput(value: f64) -> Cell {
    let megabytes = value / 1_048_576.0;
    let amount = if megabytes < 0.05 { "0".into() } else { decimal(megabytes) };
    let shown = format!("{amount} {}", tr("MB/s"));
    Cell { text: shown, number: Some(value), heat: heat(megabytes) }
}

fn megabits(bits: f64) -> Cell {
    let value = bits / 1e6;
    let amount = if value < 0.05 { "0".into() } else { decimal(value) };
    let shown = format!("{amount} {}", tr("Mbps"));
    Cell { text: shown, number: Some(bits), heat: heat(value) }
}

/// Share of a whole instead of the amount.
fn share(cell: Cell, whole: f64) -> Cell {
    let percent = cell.number.unwrap_or(0.0) / whole.max(1.0) * 100.0;
    let shown = if percent < 0.05 { "0%".into() } else { format!("{}%", decimal(percent)) };
    Cell { text: shown, ..cell }
}

fn kilobytes(value: u64) -> Cell {
    number(value as f64, format!("{} K", grouped(value / 1024)))
}

fn count(value: u64) -> Cell {
    number(value as f64, grouped(value))
}

fn clock(ticks: i64) -> String {
    let seconds = ticks.max(0) / 10_000_000;
    format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
}

fn priority(value: i32) -> &'static str {
    match value {
        ..=4 => tr("Low"),
        5..=6 => tr("Below normal"),
        7..=8 => tr("Normal"),
        9..=10 => tr("Above normal"),
        11..=13 => tr("High"),
        _ => tr("Realtime"),
    }
}

pub struct Query<'a> {
    pub page: usize,
    pub columns: &'a [usize],
    pub sort: usize,
    pub descending: bool,
    pub expanded: &'a HashSet<String>,
    pub search: &'a str,
    /// Show these columns as percentages.
    pub memory_percent: bool,
    pub network_percent: bool,
}

impl Query<'_> {
    fn matches(&self, p: &Proc) -> bool {
        let needle = self.search;
        needle.is_empty()
            || p.info.title.to_lowercase().contains(needle)
            || p.name.to_lowercase().contains(needle)
            || p.info.publisher.to_lowercase().contains(needle)
            || p.pid.to_string() == needle
    }

    fn cells(&self, make: impl Fn(&str) -> Cell) -> Vec<Cell> {
        let specs = specs(self.page);
        self.columns.iter().map(|&c| make(specs[c].key)).collect()
    }

    fn sort(&self, rows: &mut [Row]) {
        let Some(at) = self.columns.iter().position(|&c| c == self.sort) else { return };
        // Keys are computed once per row, lowercasing inside the comparison is slow.
        let mut keyed: Vec<(Option<f64>, String, usize)> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| (r.cells[at].number, r.cells[at].text.to_lowercase(), i))
            .collect();
        keyed.sort_by(|a, b| {
            let order = match (a.0, b.0) {
                (Some(x), Some(y)) => x.total_cmp(&y),
                _ => a.1.cmp(&b.1),
            };
            let order = if self.descending { order.reverse() } else { order };
            order.then_with(|| rows[a.2].id.cmp(&rows[b.2].id)).then(Ordering::Equal)
        });
        let mut order: Vec<usize> = keyed.into_iter().map(|k| k.2).collect();
        for i in 0..order.len() {
            let mut j = order[i];
            while j < i {
                j = order[j];
            }
            order[i] = j;
            rows.swap(i, j);
        }
    }
}

/// Parents that start unrelated programs, grouping stops below them.
const LAUNCHERS: [&str; 10] = [
    "explorer.exe",
    "services.exe",
    "svchost.exe",
    "wininit.exe",
    "winlogon.exe",
    "userinit.exe",
    "sihost.exe",
    "cmd.exe",
    "smss.exe",
    "runtimebroker.exe",
];

/// Group key of every process: the app window it descends from, else its image.
fn groups(procs: &[Proc]) -> HashMap<u32, (String, u32)> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let launcher = |p: &Proc| LAUNCHERS.iter().any(|l| p.name.eq_ignore_ascii_case(l));
    procs
        .iter()
        .map(|p| {
            let mut current = p;
            let mut app = p.window.then_some(p);
            for _ in 0..16 {
                let Some(&parent) = by_pid.get(&current.parent) else { break };
                if parent.create_time > current.create_time || launcher(parent) {
                    break;
                }
                current = parent;
                if current.window {
                    app = Some(current);
                }
            }
            let key = match app {
                Some(app) if !launcher(app) => {
                    if app.info.path.is_empty() { format!("#{}", app.pid) } else { app.info.path.to_lowercase() }
                }
                _ if p.info.path.is_empty() || p.name.eq_ignore_ascii_case("svchost.exe") => format!("#{}", p.pid),
                _ => p.info.path.to_lowercase(),
            };
            (p.pid, (key, app.map_or(0, |a| a.pid)))
        })
        .collect()
}

fn process_title(p: &Proc, services: &HashMap<u32, Vec<&str>>) -> String {
    if !p.name.eq_ignore_ascii_case("svchost.exe") {
        return p.info.title.clone();
    }
    match services.get(&p.pid) {
        Some(list) if list.len() == 1 => fill("Service Host: {0}", &[list[0]]),
        Some(list) => fill("Service Host ({0})", &[&list.len().to_string()]),
        None => tr("Service Host").into(),
    }
}

fn status_text(p: &Proc) -> &'static str {
    if p.suspended { tr("Suspended") } else { tr("Running") }
}

fn process_row(
    query: &Query,
    snapshot: &Snapshot,
    group: &str,
    title: String,
    members: &[&Proc],
    head: &Proc,
    child: bool,
) -> Row {
    let single = members.len() == 1;
    let total = snapshot.total_memory;
    let name = if single { title } else { format!("{title} ({})", members.len()) };
    let cells = query.cells(|key| match key {
        "name" => text(name.clone()),
        "status" => text(if members.iter().all(|p| p.suspended) { tr("Suspended") } else { "" }),
        "publisher" => text(head.info.publisher.clone()),
        "pid" if single => number(head.pid as f64, head.pid.to_string()),
        "image" => text(head.name.clone()),
        "command" if single => text(head.info.command_line.clone()),
        "cpu" => load(members.iter().map(|p| p.cpu).sum::<f32>().min(100.0)),
        "memory" => {
            let cell = memory(members.iter().map(|p| p.memory).sum(), total);
            if query.memory_percent { share(cell, total as f64) } else { cell }
        }
        "disk" => throughput(members.iter().map(|p| p.disk).sum()),
        "network" if snapshot.per_process_network => {
            let cell = megabits(members.iter().map(|p| p.network).sum());
            if query.network_percent { share(cell, snapshot.link_speed) } else { cell }
        }
        "network" => text("—"),
        "gpu" => load(members.iter().map(|p| p.gpu).sum::<f32>().min(100.0)),
        _ => Cell::default(),
    });
    Row {
        id: if child || single { format!("{group}|{}", head.pid) } else { group.to_string() },
        cells,
        icon: head.info.icon.clone(),
        icon_key: head.info.path.clone(),
        child,
        expandable: !single && !child,
        pids: members.iter().map(|p| p.pid).collect(),
        path: head.info.path.clone(),
        name: head.name.clone(),
        key: group.to_string(),
        enabled: true,
    }
}

/// Rows with their children placed after them when expanded.
fn tree(query: &Query, mut tops: Vec<Row>, mut children: impl FnMut(&Row) -> Vec<Row>) -> Vec<Row> {
    query.sort(&mut tops);
    let mut rows = Vec::with_capacity(tops.len());
    for top in tops {
        let mut below = if top.expandable && query.expanded.contains(&top.key) { children(&top) } else { Vec::new() };
        query.sort(&mut below);
        rows.push(top);
        rows.append(&mut below);
    }
    rows
}

fn processes(query: &Query, snapshot: &Snapshot) -> Vec<Row> {
    let mut services: HashMap<u32, Vec<&str>> = HashMap::new();
    for s in snapshot.services.iter().filter(|s| s.pid != 0) {
        services.entry(s.pid).or_default().push(&s.display);
    }
    let keys = groups(&snapshot.procs);
    let mut members: HashMap<&str, Vec<&Proc>> = HashMap::new();
    for p in snapshot.procs.iter().filter(|p| query.matches(p)) {
        members.entry(&keys[&p.pid].0).or_default().push(p);
    }
    // The process owning the window names the group.
    fn head<'a>(list: &[&'a Proc], keys: &HashMap<u32, (String, u32)>) -> &'a Proc {
        *list
            .iter()
            .min_by_key(|p| (!p.window, keys[&p.pid].1 != p.pid, p.create_time))
            .unwrap_or(&list[0])
    }
    let tops = members
        .iter()
        .map(|(key, list)| {
            let first = head(list, &keys);
            process_row(query, snapshot, key, process_title(first, &services), list, first, false)
        })
        .collect();
    tree(query, tops, |top| {
        members[top.key.as_str()]
            .iter()
            .map(|p| {
                process_row(query, snapshot, &top.key, process_title(p, &services), std::slice::from_ref(p), p, true)
            })
            .collect()
    })
}

fn users(query: &Query, snapshot: &Snapshot) -> Vec<Row> {
    // Only accounts with interactive sessions, as the original does.
    let mut members: HashMap<&str, Vec<&Proc>> = HashMap::new();
    for p in &snapshot.procs {
        if p.session != 0 && !p.info.user.is_empty() && !p.info.user.starts_with("DWM-") && !p.info.user.starts_with("UMFD-") {
            members.entry(&p.info.user).or_default().push(p);
        }
    }
    let total = snapshot.total_memory;
    let row = |name: String, list: &[&Proc], child: bool, network: Option<f64>| {
        let cells = query.cells(|key| match key {
            "name" => text(name.clone()),
            "cpu" => load(list.iter().map(|p| p.cpu).sum::<f32>().min(100.0)),
            "memory" => memory(list.iter().map(|p| p.memory).sum(), total),
            "disk" => throughput(list.iter().map(|p| p.disk).sum()),
            "network" if snapshot.per_process_network => megabits(list.iter().map(|p| p.network).sum()),
            "network" => match network {
                Some(bits) => megabits(bits),
                None => text("—"),
            },
            _ => Cell::default(),
        });
        Row {
            cells,
            child,
            expandable: !child,
            pids: list.iter().map(|p| p.pid).collect(),
            path: if child { list[0].info.path.clone() } else { String::new() },
            name: list[0].name.clone(),
            ..Default::default()
        }
    };
    // Adapter counters cannot be split by user, so they show only for a lone one.
    let network = (members.len() == 1).then_some(snapshot.network_bits);
    let tops = members
        .iter()
        .map(|(user, list)| {
            let mut top = row(format!("{user} ({})", list.len()), list, false, network);
            top.id = format!("user:{user}");
            top.key = top.id.clone();
            top
        })
        .collect();
    tree(query, tops, |top| {
        members[&top.key[5..]]
            .iter()
            .filter(|p| query.matches(p))
            .map(|p| {
                let mut child = row(p.info.title.clone(), std::slice::from_ref(p), true, None);
                child.id = format!("{}|{}", top.key, p.pid);
                child.icon = p.info.icon.clone();
                child.icon_key = p.info.path.clone();
                child
            })
            .collect()
    })
}

fn details(query: &Query, snapshot: &Snapshot) -> Vec<Row> {
    // Service processes hide their token from unelevated callers, the service
    // configuration still names the account.
    let mut accounts: HashMap<u32, &str> = HashMap::new();
    for s in snapshot.services.iter().filter(|s| s.pid != 0) {
        accounts.entry(s.pid).or_insert(&s.name);
    }
    let mut rows: Vec<Row> = snapshot
        .procs
        .iter()
        .filter(|p| query.matches(p))
        .map(|p| {
            let user = || {
                if !p.info.user.is_empty() {
                    p.info.user.clone()
                } else if p.pid == 4 {
                    tr("SYSTEM").into()
                } else {
                    accounts.get(&p.pid).map(|s| system::service_account(s)).unwrap_or_default()
                }
            };
            let cells = query.cells(|key| match key {
                "name" => text(p.name.clone()),
                "pid" => number(p.pid as f64, p.pid.to_string()),
                "status" => text(status_text(p)),
                "user" => text(user()),
                "cpu" => number(p.cpu as f64, format!("{:02}", p.cpu.round() as u32)),
                "memory" => kilobytes(p.memory),
                "arch" => text(p.info.architecture),
                "description" => text(p.info.title.clone()),
                "session" => number(p.session as f64, p.session.to_string()),
                "cputime" => number(p.cpu_time as f64, clock(p.cpu_time)),
                "working" => kilobytes(p.working_set),
                "peak" => kilobytes(p.peak_working_set),
                "commit" => kilobytes(p.commit),
                "paged" => kilobytes(p.paged_pool),
                "nonpaged" => kilobytes(p.nonpaged_pool),
                "faults" => count(p.page_faults as u64),
                "priority" => number(p.priority as f64, priority(p.priority).into()),
                "handles" => count(p.handles as u64),
                "threads" => count(p.threads as u64),
                "reads" => count(p.operations[0] as u64),
                "writes" => count(p.operations[1] as u64),
                "other" => count(p.operations[2] as u64),
                "readbytes" => count(p.transfers[0] as u64),
                "writebytes" => count(p.transfers[1] as u64),
                "elevated" => text(p.info.elevated.map_or("", |e| if e { tr("Yes") } else { tr("No") })),
                "path" => text(p.info.path.clone()),
                "command" => text(p.info.command_line.clone()),
                "gpu" => number(p.gpu as f64, format!("{:02}", p.gpu.round() as u32)),
                _ => Cell::default(),
            });
            Row {
                id: p.pid.to_string(),
                cells,
                icon: p.info.icon.clone(),
                icon_key: p.info.path.clone(),
                pids: vec![p.pid],
                path: p.info.path.clone(),
                name: p.name.clone(),
                ..Default::default()
            }
        })
        .collect();
    query.sort(&mut rows);
    rows
}

fn services(query: &Query, snapshot: &Snapshot) -> Vec<Row> {
    let needle = query.search;
    let mut rows: Vec<Row> = snapshot
        .services
        .iter()
        .filter(|s| {
            needle.is_empty()
                || s.name.to_lowercase().contains(needle)
                || s.display.to_lowercase().contains(needle)
                || s.pid.to_string() == needle
        })
        .map(|s| {
            let cells = query.cells(|key| match key {
                "name" => text(s.name.clone()),
                "pid" if s.pid != 0 => number(s.pid as f64, s.pid.to_string()),
                "description" => text(s.display.clone()),
                "status" => text(s.state_text()),
                "group" => text(s.group.clone()),
                _ => Cell::default(),
            });
            Row {
                id: s.name.clone(),
                cells,
                pids: if s.pid != 0 { vec![s.pid] } else { Vec::new() },
                name: s.name.clone(),
                key: s.name.clone(),
                enabled: s.state == 4,
                ..Default::default()
            }
        })
        .collect();
    query.sort(&mut rows);
    rows
}

fn startup(query: &Query, snapshot: &Snapshot) -> Vec<Row> {
    let mut rows: Vec<Row> = snapshot
        .startup
        .iter()
        .enumerate()
        .filter(|(_, s)| query.search.is_empty() || s.name.to_lowercase().contains(query.search))
        .map(|(index, s)| {
            let path = system::command_path(&s.command);
            let (publisher, icon) = snapshot.startup_icons.get(&path).cloned().unwrap_or_default();
            let cells = query.cells(|key| match key {
                "name" => text(s.name.trim_end_matches(".lnk")),
                "publisher" => text(publisher.clone()),
                "status" => text(if s.enabled { tr("Enabled") } else { tr("Disabled") }),
                "impact" => {
                    let (label, rank) = snapshot.boot.rate(&path, s.enabled);
                    Cell { text: label.into(), number: Some(rank as f64), heat: 0 }
                }
                "command" => text(s.command.clone()),
                _ => Cell::default(),
            });
            Row {
                id: format!("{index}:{}", s.name),
                cells,
                icon,
                icon_key: path.clone(),
                path,
                name: s.name.clone(),
                key: index.to_string(),
                enabled: s.enabled,
                ..Default::default()
            }
        })
        .collect();
    query.sort(&mut rows);
    rows
}

/// CPU time of the running apps. Windows keeps the real history in a database
/// that only administrators can read.
fn history(query: &Query, snapshot: &Snapshot) -> Vec<Row> {
    let mut members: HashMap<&str, Vec<&Proc>> = HashMap::new();
    for p in snapshot.procs.iter().filter(|p| !p.info.path.is_empty() && query.matches(p)) {
        members.entry(&p.info.title).or_default().push(p);
    }
    let mut rows: Vec<Row> = members
        .iter()
        .map(|(title, list)| {
            let time: i64 = list.iter().map(|p| p.cpu_time).sum();
            let cells = query.cells(|key| match key {
                "name" => text(*title),
                "cputime" => number(time as f64, clock(time)),
                "network" if snapshot.per_process_network => {
                    let bytes: u64 = list.iter().map(|p| p.network_bytes).sum();
                    number(bytes as f64, format!("{} {}", decimal(bytes as f64 / 1_048_576.0), tr("MB")))
                }
                _ => text("—"),
            });
            Row {
                id: title.to_string(),
                cells,
                icon: list[0].info.icon.clone(),
                icon_key: list[0].info.path.clone(),
                path: list[0].info.path.clone(),
                name: list[0].name.clone(),
                ..Default::default()
            }
        })
        .collect();
    query.sort(&mut rows);
    rows
}

pub fn build(query: &Query, snapshot: &Snapshot) -> Vec<Row> {
    match query.page {
        PROCESSES => processes(query, snapshot),
        USERS => users(query, snapshot),
        DETAILS => details(query, snapshot),
        SERVICES => services(query, snapshot),
        STARTUP => startup(query, snapshot),
        HISTORY => history(query, snapshot),
        _ => Vec::new(),
    }
}
