//! Clicks, keys and context menus, with the item texts of the original.

use crate::lang::{fill, tr};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

use crate::App;
use crate::actions::PRIORITIES;
use crate::data::{self, Control};
use crate::flyout::Item;
use crate::pages::*;
use crate::system::SPEEDS;
use crate::ui::{Command, Hit, PAGES};

const CMD_END: u32 = 1;
const CMD_END_TREE: u32 = 2;
const CMD_EFFICIENCY: u32 = 3;
const CMD_EXPAND: u32 = 4;
const CMD_LOCATION: u32 = 5;
const CMD_SEARCH: u32 = 6;
const CMD_PROPERTIES: u32 = 7;
const CMD_DUMP: u32 = 8;
const CMD_DETAILS: u32 = 9;
const CMD_SERVICES: u32 = 10;
const CMD_START: u32 = 11;
const CMD_STOP: u32 = 12;
const CMD_RESTART: u32 = 13;
const CMD_OPEN_SERVICES: u32 = 14;
const CMD_ENABLE: u32 = 15;
const CMD_DISABLE: u32 = 16;
const CMD_RUN: u32 = 17;
const CMD_SWITCH: u32 = 18;
const CMD_RESTART_SHELL: u32 = 19;
const CMD_MEMORY_PERCENT: u32 = 30;
const CMD_MEMORY_VALUE: u32 = 31;
const CMD_NET_PERCENT: u32 = 32;
const CMD_NET_VALUE: u32 = 33;
const CMD_DISABLED: u32 = 99;
const CMD_COLUMN: u32 = 100;
const CMD_PRIORITY: u32 = 200;
const CMD_CPU: u32 = 300;
const CMD_START_PAGE: u32 = 400;
const CMD_SPEED: u32 = 420;

/// Work that pumps messages, so it runs after the state borrow ends.
pub enum Act {
    None,
    Show(i32),
    Close,
    Run,
    OpenServices,
    End(Vec<u32>),
    Efficiency(Vec<u32>),
    Priority(u32, usize),
    /// Runs the act only after a yes.
    Confirm(String, Box<Act>),
    SwitchTo(Vec<u32>),
    Restart(u32, i64),
    Menu(Vec<Item>, POINT),
    Location(String),
    Search(String),
    Properties(String),
    Dump(u32, String),
    Service(&'static str, String),
    Startup(bool, &'static str, String, bool),
    Replace(bool),
    Topmost(bool),
}

fn missing(text: &'static str) -> Item {
    Item::new(CMD_DISABLED, tr(text)).enabled(false)
}

impl App {
    fn toggle(&mut self, key: String) {
        if !self.view.expanded.remove(&key) {
            self.view.expanded.insert(key);
        }
        self.view.rebuild();
    }

    /// The selected process followed by all its descendants.
    fn tree(&self, root: u32) -> Vec<u32> {
        let mut pids = vec![root];
        let mut next = 0;
        while next < pids.len() {
            let parent = pids[next];
            next += 1;
            for p in &self.view.data.procs {
                if p.parent == parent && !pids.contains(&p.pid) {
                    pids.push(p.pid);
                }
            }
        }
        pids
    }

    /// Ending processes, with the questions the original asks.
    fn end(&self, pids: Vec<u32>, name: &str, tree: bool) -> Act {
        let critical = self.view.data.procs.iter().find(|p| pids.contains(&p.pid) && (p.info.critical || p.pid == 4));
        let question = if let Some(p) = critical {
            fill(
                "Do you want to end the system process \"{0}\"?\n\nEnding this process will cause Windows to become unusable or shut down, and you might lose unsaved data. Are you sure you want to continue?",
                &[&p.name],
            )
        } else if tree {
            fill(
                "Do you want to end the process tree {0}?\n\nIf open programs or processes are associated with this process tree, they will close and you will lose any unsaved data. If you end a system process, it might result in system instability. Are you sure you want to continue?",
                &[name],
            )
        } else if self.view.page == DETAILS {
            fill(
                "Do you want to end {0}?\n\nIf an open program is associated with this process, it will close and you will lose any unsaved data. If you end a system process, it might result in system instability. Are you sure you want to continue?",
                &[name],
            )
        } else {
            return Act::End(pids);
        };
        Act::Confirm(question, Box::new(Act::End(pids)))
    }

    /// Jumps to a page with the first row holding one of the processes selected.
    fn show_process(&mut self, page: usize, pid: u32) {
        self.view.search.clear();
        self.view.select_page(page);
        if let Some(index) = self.view.rows.iter().position(|r| r.pids.contains(&pid)) {
            self.view.select_row(index);
            self.view.reveal(index);
        }
    }

    fn row_items(&self) -> Vec<Item> {
        let Some(row) = self.view.selection() else { return Vec::new() };
        let has_path = !row.path.is_empty();
        let pid = row.pids.first().copied();
        let expand = || {
            let open = self.view.expanded.contains(&row.key);
            Item::new(CMD_EXPAND, if open { tr("Collapse") } else { tr("Expand") })
        };
        let file = [
            Item::new(CMD_LOCATION, tr("Open file location")).enabled(has_path),
            Item::new(CMD_SEARCH, tr("Search online")),
            Item::new(CMD_PROPERTIES, tr("Properties")).enabled(has_path),
        ];
        let mut items = Vec::new();
        match self.view.page {
            PROCESSES => {
                if row.expandable {
                    items.push(expand());
                }
                let windowed = self.view.data.procs.iter().any(|p| p.window && row.pids.contains(&p.pid));
                if windowed {
                    items.push(Item::new(CMD_SWITCH, tr("Switch to")));
                }
                if row.name.eq_ignore_ascii_case("explorer.exe") {
                    items.push(Item::new(CMD_RESTART_SHELL, tr("Restart")));
                }
                let (memory, network) = (self.view.memory_percent, self.view.network_percent);
                let choice = |percent: u32, value: u32, on: bool| {
                    vec![Item::new(percent, tr("Percents")).checked(on), Item::new(value, tr("Values")).checked(!on)]
                };
                let values = vec![
                    Item::submenu(tr("Memory"), choice(CMD_MEMORY_PERCENT, CMD_MEMORY_VALUE, memory)),
                    missing("Disk"),
                    Item::submenu(tr("Network"), choice(CMD_NET_PERCENT, CMD_NET_VALUE, network)),
                ];
                items.extend([
                    Item::new(CMD_END, tr("End task")),
                    Item::submenu(tr("Resource values"), values),
                    missing("Provide feedback"),
                    Item::separator(),
                    Item::new(CMD_EFFICIENCY, tr("Efficiency mode")),
                    missing("Debug"),
                    Item::new(CMD_DUMP, tr("Create memory dump file")).enabled(row.pids.len() == 1),
                    Item::separator(),
                    Item::new(CMD_DETAILS, tr("Go to details")),
                ]);
                items.extend(file);
            }
            DETAILS => {
                let pid = pid.unwrap_or(0);
                let current = crate::actions::priority(pid);
                let priorities = PRIORITIES
                    .iter()
                    .enumerate()
                    .map(|(i, p)| Item::new(CMD_PRIORITY + i as u32, tr(p.0)).checked(current == Some(i)))
                    .collect();
                let cpus = data::affinity(pid)
                    .map(|(own, system)| {
                        (0..usize::BITS as usize)
                            .filter(|i| system >> i & 1 != 0)
                            .map(|i| Item::new(CMD_CPU + i as u32, &fill("CPU {0}", &[&i.to_string()])).checked(own >> i & 1 != 0))
                            .collect()
                    })
                    .unwrap_or_default();
                let hosts = self.view.data.services.iter().any(|s| s.pid == pid);
                items.extend([
                    Item::new(CMD_END, tr("details|End task")),
                    Item::new(CMD_END_TREE, tr("End process tree")),
                    missing("Provide feedback"),
                    Item::separator(),
                    Item::new(CMD_EFFICIENCY, tr("Efficiency mode")),
                    Item::submenu(tr("Set priority"), priorities),
                    Item::submenu(tr("Set affinity"), cpus),
                    Item::separator(),
                    missing("Analyze wait chain"),
                    missing("UAC virtualization"),
                    Item::new(CMD_DUMP, tr("Create memory dump file")),
                    Item::separator(),
                ]);
                if row.name.eq_ignore_ascii_case("explorer.exe") {
                    items.insert(2, Item::new(CMD_RESTART_SHELL, tr("Restart")));
                }
                items.extend(file);
                items.push(Item::new(CMD_SERVICES, tr("Go to service(s)")).enabled(hosts));
            }
            SERVICES => items.extend([
                Item::new(CMD_START, tr("Start")).enabled(!row.enabled),
                Item::new(CMD_STOP, tr("Stop")).enabled(row.enabled),
                Item::new(CMD_RESTART, tr("Restart")).enabled(row.enabled),
                Item::separator(),
                Item::new(CMD_OPEN_SERVICES, tr("Open Services")),
                Item::new(CMD_SEARCH, tr("Search online")),
                Item::new(CMD_DETAILS, tr("service|Go to details")).enabled(pid.is_some()),
            ]),
            STARTUP => {
                items.push(if row.enabled {
                    Item::new(CMD_DISABLE, tr("Disable"))
                } else {
                    Item::new(CMD_ENABLE, tr("Enable"))
                });
                items.push(Item::separator());
                items.extend(file);
            }
            USERS => {
                if row.expandable {
                    items.extend([expand(), missing("Disconnect"), missing("Manage user accounts")]);
                } else {
                    items.extend([
                        Item::new(CMD_END, tr("End task")),
                        Item::new(CMD_DETAILS, tr("Go to details")),
                        Item::separator(),
                    ]);
                    items.extend(file);
                }
            }
            _ => items.extend(file),
        }
        items
    }

    /// The column chooser of the header.
    fn column_items(&self) -> Vec<Item> {
        let shown = &self.view.state().columns;
        let mut items: Vec<Item> = specs(self.view.page)
            .iter()
            .enumerate()
            .skip(1)
            .map(|(i, s)| Item::new(CMD_COLUMN + i as u32, tr(s.title)).checked(shown.contains(&i)))
            .collect();
        if self.view.page == PROCESSES {
            items.extend(
                [missing("Network"), missing("GPU engine"), missing("Power usage"), missing("Power usage trend")],
            );
        }
        items
    }

    pub fn context_menu(&mut self, hit: Hit, at: POINT) -> Act {
        match hit {
            Hit::Row(index) | Hit::Chevron(index) => {
                self.view.select_row(index);
                Act::Menu(self.row_items(), at)
            }
            // Long choosers are split so that they fit the screen.
            Hit::Header(_) => {
                let mut items = self.column_items();
                if items.len() > 20 {
                    let rest = items.split_off(18);
                    items.push(Item::separator());
                    items.push(Item::submenu(tr("More columns"), rest));
                }
                Act::Menu(items, at)
            }
            _ => Act::None,
        }
    }

    pub fn command(&mut self, id: u32) -> Act {
        match id {
            CMD_RUN => return Act::Run,
            CMD_OPEN_SERVICES => return Act::OpenServices,
            CMD_MEMORY_PERCENT..=CMD_NET_VALUE => {
                match id {
                    CMD_MEMORY_PERCENT | CMD_MEMORY_VALUE => self.view.memory_percent = id == CMD_MEMORY_PERCENT,
                    _ => self.view.network_percent = id == CMD_NET_PERCENT,
                }
                self.view.rebuild();
                return Act::None;
            }
            CMD_COLUMN..CMD_PRIORITY => {
                let column = (id - CMD_COLUMN) as usize;
                let state = self.view.state_mut();
                match state.columns.iter().position(|&c| c == column) {
                    Some(at) => {
                        state.columns.remove(at);
                    }
                    None => {
                        state.columns.push(column);
                        state.columns.sort_unstable();
                    }
                }
                self.view.rebuild();
                return Act::None;
            }
            CMD_START_PAGE..CMD_SPEED => {
                self.view.settings.start_page = id - CMD_START_PAGE;
                self.view.settings.save();
                return Act::None;
            }
            CMD_SPEED.. => {
                self.view.settings.speed = id - CMD_SPEED;
                self.view.settings.save();
                let _ = self.control.send(Control::Period(self.view.settings.period()));
                return Act::None;
            }
            _ => {}
        }
        let Some(row) = self.view.selection() else { return Act::None };
        let pid = row.pids.first().copied().unwrap_or(0);
        let startup = |enable: bool| {
            let entry = row.key.parse::<usize>().ok().and_then(|i| self.view.data.startup.get(i));
            entry.map_or(Act::None, |e| Act::Startup(e.machine, e.approved, e.name.clone(), enable))
        };
        match id {
            CMD_END => self.end(row.pids.clone(), &row.name, false),
            CMD_END_TREE => self.end(self.tree(pid), &row.name, true),
            CMD_EFFICIENCY => Act::Confirm(
                fill(
                    "Turn on Efficiency mode for \"{0}\"?\n\nEfficiency mode lowers the process priority and improves power efficiency, but it may make some processes unstable. Continue?",
                    &[&row.name],
                ),
                Box::new(Act::Efficiency(row.pids.clone())),
            ),
            CMD_SWITCH => Act::SwitchTo(row.pids.clone()),
            CMD_RESTART_SHELL => {
                let process = self.view.data.procs.iter().find(|p| row.pids.contains(&p.pid) && p.name.eq_ignore_ascii_case("explorer.exe"));
                process.map_or(Act::None, |p| Act::Restart(p.pid, p.create_time))
            }
            CMD_LOCATION => Act::Location(row.path.clone()),
            CMD_SEARCH => Act::Search(row.name.clone()),
            CMD_PROPERTIES => Act::Properties(row.path.clone()),
            CMD_DUMP => Act::Dump(pid, row.name.clone()),
            CMD_START => Act::Service("start", row.key.clone()),
            CMD_STOP => Act::Service("stop", row.key.clone()),
            CMD_RESTART => Act::Service("restart", row.key.clone()),
            CMD_ENABLE => startup(true),
            CMD_DISABLE => startup(false),
            CMD_EXPAND => {
                let key = row.key.clone();
                self.toggle(key);
                Act::None
            }
            CMD_DETAILS => {
                self.show_process(DETAILS, pid);
                Act::None
            }
            CMD_SERVICES => {
                self.show_process(SERVICES, pid);
                Act::None
            }
            CMD_PRIORITY..CMD_CPU => Act::Confirm(
                fill(
                    "Do you want to change the priority of \"{0}\"?\n\nChanging the priority of certain processes could cause system instability.",
                    &[&row.name],
                ),
                Box::new(Act::Priority(pid, (id - CMD_PRIORITY) as usize)),
            ),
            CMD_CPU..CMD_START_PAGE => {
                if let Some((own, _)) = data::affinity(pid) {
                    crate::actions::set_affinity(pid, own ^ 1 << (id - CMD_CPU));
                }
                Act::None
            }
            _ => Act::None,
        }
    }

    pub fn double_click(&mut self) -> Act {
        match self.view.selection().map(|r| (r.expandable, r.key.clone())) {
            Some((true, key)) => {
                self.toggle(key);
                Act::None
            }
            _ => Act::None,
        }
    }

    pub fn click(&mut self, window: HWND, hit: Hit) -> Act {
        self.view.searching = hit == Hit::Search;
        match hit {
            Hit::Hamburger => self.view.nav_open = !self.view.nav_open,
            Hit::Nav(page) => {
                self.view.search.clear();
                self.view.select_page(page);
            }
            Hit::Command(command) => {
                return match command {
                    Command::Run => Act::Run,
                    Command::End => self.command(CMD_END),
                    Command::Efficiency => self.command(CMD_EFFICIENCY),
                    Command::Enable => self.command(CMD_ENABLE),
                    Command::Disable => self.command(CMD_DISABLE),
                    Command::Properties => self.command(CMD_PROPERTIES),
                    Command::Start => self.command(CMD_START),
                    Command::Stop => self.command(CMD_STOP),
                    Command::Restart => self.command(CMD_RESTART),
                    Command::Disconnect => Act::None,
                    Command::More => {
                        let selected = self.view.selection().is_some();
                        let mut items: Vec<Item> = self
                            .view
                            .commands()
                            .1
                            .into_iter()
                            .filter_map(|c| match c {
                                Command::Run => Some(Item::new(CMD_RUN, tr("Run new task"))),
                                Command::End => Some(Item::new(CMD_END, tr("End task")).enabled(selected)),
                                Command::Efficiency => {
                                    Some(Item::new(CMD_EFFICIENCY, tr("Efficiency mode")).enabled(selected))
                                }
                                Command::Enable => Some(Item::new(CMD_ENABLE, tr("Enable")).enabled(selected)),
                                Command::Disable => Some(Item::new(CMD_DISABLE, tr("Disable")).enabled(selected)),
                                Command::Properties => Some(Item::new(CMD_PROPERTIES, tr("Properties")).enabled(selected)),
                                Command::Start => Some(Item::new(CMD_START, tr("bar|Start")).enabled(selected)),
                                Command::Stop => Some(Item::new(CMD_STOP, tr("bar|Stop")).enabled(selected)),
                                Command::Restart => Some(Item::new(CMD_RESTART, tr("bar|Restart")).enabled(selected)),
                                _ => None,
                            })
                            .collect();
                        if self.view.page == SERVICES {
                            items.push(Item::new(CMD_OPEN_SERVICES, tr("Open Services")));
                        }
                        if items.is_empty() {
                            items = self.row_items();
                        }
                        let at = self.screen(window, self.view.width - 260.0, 96.0);
                        Act::Menu(items, at)
                    }
                };
            }
            Hit::Header(column) => {
                let page = self.view.page;
                let state = self.view.state_mut();
                if state.sort == column {
                    state.descending = !state.descending;
                } else {
                    state.sort = column;
                    state.descending = specs(page)[column].right;
                }
                self.view.rebuild();
            }
            Hit::Chevron(index) => {
                if let Some(key) = self.view.rows.get(index).map(|r| r.key.clone()) {
                    self.toggle(key);
                }
            }
            Hit::Row(index) => self.view.select_row(index),
            Hit::Device(index) => self.view.device = index,
            Hit::Combo(index) => {
                let area = self.view.combo_rect(index);
                let at = self.screen(window, area.x, area.y + area.h + 2.0);
                let settings = self.view.settings;
                let items = if index == 1 {
                    (0..7)
                        .map(|i| Item::new(CMD_START_PAGE + i, tr(PAGES[i as usize].0)).checked(settings.start_page == i))
                        .collect()
                } else {
                    SPEEDS
                        .iter()
                        .enumerate()
                        .map(|(i, s)| Item::new(CMD_SPEED + i as u32, tr(s.0)).checked(settings.speed == i as u32))
                        .collect()
                };
                return Act::Menu(items, at);
            }
            Hit::Check(index) => {
                let settings = &mut self.view.settings;
                match index {
                    3 => settings.topmost = !settings.topmost,
                    4 => settings.hide_minimized = !settings.hide_minimized,
                    5 => settings.resident = !settings.resident,
                    _ => return Act::Replace(!self.view.replaced),
                }
                settings.save();
                if index == 3 {
                    return Act::Topmost(settings.topmost);
                }
            }
            _ => {}
        }
        Act::None
    }

    pub fn key(&mut self, key: VIRTUAL_KEY) -> Act {
        match key {
            VK_DELETE if matches!(self.view.page, PROCESSES | USERS | DETAILS) => return self.command(CMD_END),
            VK_UP => self.view.move_selection(-1),
            VK_DOWN => self.view.move_selection(1),
            VK_PRIOR => self.view.move_selection(-15),
            VK_NEXT => self.view.move_selection(15),
            VK_LEFT | VK_RIGHT => {
                if let Some((group, expandable)) = self.view.selection().map(|r| (r.key.clone(), r.expandable)) {
                    if expandable && self.view.expanded.contains(&group) == (key == VK_LEFT) {
                        self.toggle(group);
                    }
                }
            }
            VK_ESCAPE => {
                self.view.search.clear();
                self.view.searching = false;
                self.view.rebuild();
            }
            VK_F5 => {
                let _ = self.control.send(Control::Refresh);
            }
            _ => {}
        }
        Act::None
    }
}
