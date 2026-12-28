use crate::lang::{fill, number, tr};
use crate::theme;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;

use crate::data::Snapshot;
use crate::gfx::{Canvas, Font, Fonts, Rect, rect};
use crate::hardware::{Device, Kind, bit_rate, rate};
use crate::pages::{self, *};
use crate::smooth;
use crate::system::{SPEEDS, Settings};

pub const NAV_WIDE: f32 = 240.0;
pub const NAV_NARROW: f32 = 48.0;
const HISTORY_LENGTH: usize = 60;

const TEXT: u32 = 0xFFFFFFFF;
const TEXT_DIM: u32 = 0xFFC8C8C8;
const TEXT_OFF: u32 = 0xFF8A8A8A;
const DIVIDER: u32 = 0xFF2D2D2D;
const SUBTLE: u32 = 0x0FFFFFFF;
const PRESSED: u32 = 0x18FFFFFF;
const CARD: u32 = 0x0AFFFFFF;

pub const PAGES: [(&str, &str); 8] = [
    ("Processes", "\u{ECAA}"),
    ("Performance", "\u{E9D9}"),
    ("App history", "\u{E81C}"),
    ("Startup apps", "\u{EC4A}"),
    ("Users", "\u{E716}"),
    ("Details", "\u{E8FD}"),
    ("Services", "\u{EA86}"),
    ("Settings", "\u{E713}"),
];

#[derive(Clone, Copy, PartialEq)]
pub enum Command {
    Run,
    End,
    Efficiency,
    Enable,
    Disable,
    Properties,
    Disconnect,
    Start,
    Stop,
    Restart,
    More,
}

impl Command {
    /// Button width: the translated label with its icon and padding.
    fn width(self) -> f32 {
        match self.look() {
            (_, "", width) => width,
            (_, label, _) => crate::gfx::caption_width(tr(label)) + 47.0,
        }
    }

    fn look(self) -> (&'static str, &'static str, f32) {
        match self {
            Command::Run => ("", "Run new task", 0.0),
            Command::End => ("\u{E733}", "End task", 0.0),
            Command::Efficiency => ("\u{EC0A}", "Efficiency mode", 0.0),
            Command::Enable => ("\u{E73E}", "Enable", 0.0),
            Command::Disable => ("\u{E733}", "Disable", 0.0),
            Command::Properties => ("\u{E9F9}", "Properties", 0.0),
            Command::Disconnect => ("\u{E8BB}", "Disconnect", 0.0),
            Command::Start => ("\u{E768}", "bar|Start", 0.0),
            Command::Stop => ("\u{E71A}", "bar|Stop", 0.0),
            Command::Restart => ("\u{E72C}", "bar|Restart", 0.0),
            Command::More => ("\u{E712}", "", 48.0),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Hit {
    #[default]
    Nothing,
    Minimize,
    Maximize,
    Close,
    Search,
    Hamburger,
    Nav(usize),
    Command(Command),
    Header(usize),
    Chevron(usize),
    Row(usize),
    Device(usize),
    Combo(usize),
    Check(usize),
    ResetHistory,
}

pub struct PageState {
    pub columns: Vec<usize>,
    pub sort: usize,
    pub descending: bool,
    pub scroll: f32,
    pub selected: Option<String>,
}

pub struct View {
    pub width: f32,
    pub height: f32,
    pub data: Snapshot,
    pub rows: Vec<Row>,
    pub states: Vec<PageState>,
    pub expanded: HashSet<String>,
    pub search: String,
    pub searching: bool,
    pub page: usize,
    pub nav_open: bool,
    pub hover: Hit,
    pub pressed: Hit,
    pub active: bool,
    pub maximized: bool,
    pub accent: u32,
    pub heat: [u32; 6],
    /// Selection pill position: where it came from and when it left.
    pub pill_from: f32,
    pub pill_at: Instant,
    pub icons: HashMap<String, Option<ID2D1Bitmap>>,
    pub app_icon: Option<ID2D1Bitmap>,
    pub settings: Settings,
    pub replaced: bool,
    pub memory_percent: bool,
    pub network_percent: bool,
    pub device: usize,
    history: HashMap<(String, usize), VecDeque<(f64, f64)>>,
    /// What the previous snapshot showed, to move away from.
    before: HashMap<String, Vec<(String, u8)>>,
    before_totals: [f32; 5],
    before_devices: Vec<Device>,
    changed_at: Instant,
}

/// The accent shade Windows uses on the current theme.
fn accent() -> u32 {
    crate::system::accent(if theme::light() { 4 } else { 1 })
}

/// Heat colours: the accent's dark shades with the alpha steps of the original.
fn heat_colors() -> [u32; 6] {
    if theme::light() {
        // Pale shades keep the dark text readable.
        let light2 = crate::system::accent(1) & 0x00FF_FFFF;
        return [0, light2 | 28 << 24, light2 | 64 << 24, light2 | 104 << 24, light2 | 148 << 24, light2 | 196 << 24];
    }
    let dark2 = crate::system::accent(5) & 0x00FF_FFFF;
    let dark1 = crate::system::accent(4) & 0x00FF_FFFF;
    [0, dark2 | 43 << 24, dark2 | 115 << 24, dark2 | 186 << 24, dark2 | 255 << 24, dark1 | 255 << 24]
}

/// Header figures in the order of the column keys in 	otal.
fn totals(data: &Snapshot) -> [f32; 5] {
    [data.cpu, data.memory, data.disk, data.gpu, data.network_percent]
}

/// Geometry of a table page.
struct Style {
    top: f32,
    header: f32,
    row: f32,
    /// Win32 list look of Details and Services.
    list: bool,
}

impl Style {
    fn body(&self) -> f32 {
        self.top + self.header + 1.0
    }
}

fn style(page: usize) -> Style {
    let (top, header, row, list) = match page {
        DETAILS | SERVICES => (104.0, 24.0, 25.0, true),
        HISTORY => (160.0, 34.0, 28.0, false),
        STARTUP => (151.0, 34.0, 28.0, false),
        _ => (104.0, 48.0, 28.0, false),
    };
    Style { top, header, row, list }
}

impl View {
    pub fn new(settings: Settings) -> Self {
        let states = (0..PAGES.len())
            .map(|page| {
                let specs = pages::specs(page);
                let columns: Vec<usize> = (0..specs.len()).filter(|&i| specs[i].shown).collect();
                let find = |key: &str| specs.iter().position(|s| s.key == key).unwrap_or(0);
                let (sort, descending) = match page {
                    PROCESSES => (find("memory"), true),
                    HISTORY => (find("name"), false),
                    _ => (0, false),
                };
                PageState { columns, sort, descending, scroll: 0.0, selected: None }
            })
            .collect();
        let page = settings.start_page as usize;
        let mut view = Self {
            width: 772.0,
            height: 560.0,
            data: Default::default(),
            rows: Vec::new(),
            states,
            expanded: HashSet::new(),
            search: String::new(),
            searching: false,
            page,
            nav_open: true,
            hover: Hit::Nothing,
            pressed: Hit::Nothing,
            active: true,
            maximized: false,
            accent: accent(),
            heat: heat_colors(),
            pill_from: 0.0,
            pill_at: Instant::now(),
            icons: HashMap::new(),
            app_icon: None,
            settings,
            replaced: false,
            memory_percent: false,
            network_percent: false,
            device: 0,
            history: HashMap::new(),
            before: HashMap::new(),
            before_totals: [0.0; 5],
            before_devices: Vec::new(),
            changed_at: Instant::now(),
        };
        view.pill_from = view.nav_item(page).y + 10.0;
        view
    }

    /// Follows a change of the Windows theme or accent colour.
    pub fn recolor(&mut self) {
        self.accent = accent();
        self.heat = heat_colors();
    }

    pub fn nav_width(&self) -> f32 {
        if self.nav_open && self.width >= 640.0 { NAV_WIDE } else { NAV_NARROW }
    }

    pub fn state(&self) -> &PageState {
        &self.states[self.page]
    }

    pub fn state_mut(&mut self) -> &mut PageState {
        &mut self.states[self.page]
    }

    /// Takes a new snapshot and extends the performance histories.
    pub fn receive(&mut self, data: Snapshot) {
        for device in &data.devices {
            for (i, chart) in device.charts.iter().enumerate() {
                let values = self.history.entry((device.id.clone(), i)).or_default();
                values.push_back((chart.value, chart.second.unwrap_or(0.0)));
                // One extra point slides out on the left.
                if values.len() > HISTORY_LENGTH + 1 {
                    values.pop_front();
                }
            }
        }
        let before = self
            .rows
            .iter()
            .map(|r| (r.id.clone(), r.cells.iter().map(|c| (c.text.clone(), c.heat)).collect()))
            .collect();
        self.before_totals = totals(&self.data);
        self.before_devices = std::mem::replace(&mut self.data, data).devices;
        self.rebuild();
        self.before = before;
        // The paint that follows right away already shows some movement.
        self.changed_at = Instant::now() - Duration::from_millis(30);
    }

    fn transition(&self) -> f32 {
        // Short enough to rest between two updates.
        (self.settings.period().max(250) as f32 / 2.0).min(160.0) / 1000.0
    }

    /// Eased position between the previous values and the current ones.
    fn progress(&self) -> f32 {
        let t = (self.changed_at.elapsed().as_secs_f32() / self.transition()).min(1.0);
        1.0 - (1.0 - t).powi(3)
    }

    pub fn rebuild(&mut self) {
        let needle = self.search.to_lowercase();
        let state = &self.states[self.page];
        let query = pages::Query {
            page: self.page,
            columns: &state.columns,
            sort: state.sort,
            descending: state.descending,
            expanded: &self.expanded,
            search: &needle,
            memory_percent: self.memory_percent,
            network_percent: self.network_percent,
        };
        self.rows = pages::build(&query, &self.data);
        self.before.clear();
        self.clamp_scroll();
    }

    pub fn clamp_scroll(&mut self) {
        let max = if self.page == SETTINGS {
            (735.0 - self.height).max(0.0)
        } else if self.page == PERFORMANCE {
            0.0
        } else {
            let style = style(self.page);
            (self.rows.len() as f32 * style.row - (self.height - style.body())).max(0.0)
        };
        let state = self.state_mut();
        state.scroll = state.scroll.clamp(0.0, max);
    }

    pub fn selection(&self) -> Option<&Row> {
        let selected = self.state().selected.as_ref()?;
        self.rows.iter().find(|r| &r.id == selected)
    }

    pub fn select_row(&mut self, index: usize) {
        let id = self.rows.get(index).map(|r| r.id.clone());
        self.state_mut().selected = id;
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let current = self.state().selected.as_ref().and_then(|s| self.rows.iter().position(|r| &r.id == s));
        let next = match current {
            Some(i) => (i as isize + delta).clamp(0, self.rows.len() as isize - 1) as usize,
            None => 0,
        };
        self.select_row(next);
        self.reveal(next);
    }

    pub fn reveal(&mut self, index: usize) {
        let style = style(self.page);
        let top = index as f32 * style.row;
        let visible = self.height - style.body();
        let state = self.state_mut();
        state.scroll = state.scroll.min(top).max(top + style.row - visible);
        self.clamp_scroll();
    }

    pub fn has_search(&self) -> bool {
        !matches!(self.page, PERFORMANCE | SETTINGS)
    }

    pub fn search_box(&self) -> Rect {
        let w = self.width / 3.0 + 6.0;
        rect((self.width - w) / 2.0 - 6.0, 10.0, w, 32.0)
    }

    fn caption_button(&self, from_right: f32) -> Rect {
        rect(self.width - 46.0 * from_right, 0.0, 46.0, 32.0)
    }

    fn nav_item(&self, index: usize) -> Rect {
        let y = if index == PAGES.len() - 1 { self.height - 42.0 } else { 98.0 + 40.0 * index as f32 };
        rect(4.0, y, self.nav_width() - 8.0, 36.0)
    }

    fn enabled(&self, command: Command) -> bool {
        let row = self.selection();
        match command {
            Command::Run | Command::More => true,
            Command::Disconnect => false,
            Command::Enable => row.is_some_and(|r| !r.enabled),
            Command::Disable => row.is_some_and(|r| r.enabled),
            Command::Start => row.is_some_and(|r| !r.enabled),
            Command::Stop | Command::Restart => row.is_some_and(|r| r.enabled),
            Command::End | Command::Efficiency | Command::Properties => row.is_some(),
        }
    }

    fn page_commands(&self) -> &'static [Command] {
        use Command::*;
        match self.page {
            PROCESSES => &[Run, End, Efficiency],
            STARTUP => &[Run, Enable, Disable, Properties],
            USERS => &[Run, Disconnect],
            DETAILS => &[Run, End],
            SERVICES => &[Run, Start, Stop, Restart],
            SETTINGS => &[],
            _ => &[Run],
        }
    }

    /// Command bar buttons from right to left, and those that did not fit.
    pub fn commands(&self) -> (Vec<(Command, Rect)>, Vec<Command>) {
        let mut shown = Vec::new();
        let mut hidden = Vec::new();
        if self.page == SETTINGS {
            return (shown, hidden);
        }
        let title = tr(PAGES[self.page].0).chars().count() as f32 * 7.6 + 40.0;
        let mut room = self.width - self.nav_width() - title - 48.0;
        let fitting: Vec<Command> = self
            .page_commands()
            .iter()
            .filter(|&&c| {
                let width = c.width() + if c == Command::Run { 5.0 } else { 0.0 };
                let fits = width <= room;
                if fits {
                    room -= width;
                } else {
                    hidden.push(c);
                }
                fits
            })
            .copied()
            .collect();
        let more = rect(self.width - 48.0, 53.0, 48.0, 48.0);
        shown.push((Command::More, more));
        let mut x = more.x;
        for &command in fitting.iter().rev() {
            let width = command.width();
            x -= width + if command == Command::Run && fitting.len() > 1 { 5.0 } else { 0.0 };
            shown.push((command, rect(x, 53.0, width, 48.0)));
        }
        (shown, hidden)
    }

    fn column_rects(&self) -> Vec<(usize, Rect)> {
        let style = style(self.page);
        let specs = pages::specs(self.page);
        let mut x = self.nav_width() + 2.0;
        self.state()
            .columns
            .iter()
            .map(|&c| {
                let area = rect(x, style.top, specs[c].width, style.header);
                x += specs[c].width;
                (c, area)
            })
            .collect()
    }

    fn device_rects(&self) -> Vec<Rect> {
        let left = self.nav_width() + 5.0;
        let mut y = 111.0;
        self.data
            .devices
            .iter()
            .map(|d| {
                let height = if d.sidebar.len() > 1 { 62.0 } else { 58.0 };
                let area = rect(left, y, 204.0, height);
                y += height + 2.0;
                area
            })
            .collect()
    }

    fn settings_layout(&self) -> [Rect; 8] {
        let x = self.nav_width() + 25.0;
        let w = self.width - x - 24.0;
        let y = 140.0 - self.state().scroll;
        [
            // Theme, start page and speed cards.
            rect(x, y, w, 68.0),
            rect(x, y + 120.0, w, 68.0),
            rect(x, y + 197.0, w, 68.0),
            // Window management rows.
            rect(x, y + 345.0, w, 48.0),
            rect(x, y + 394.0, w, 48.0),
            // Own options.
            rect(x, y + 485.0, w, 48.0),
            rect(x, y + 534.0, w, 48.0),
            rect(x, y + 274.0, w, 70.0),
        ]
    }

    fn combo(&self, card: Rect, wide: bool) -> Rect {
        let width = if wide { 160.0 } else { 140.0 };
        rect(card.x + card.w - width - 30.0, card.y + 14.0, width, 40.0)
    }

    pub fn combo_rect(&self, index: usize) -> Rect {
        let cards = self.settings_layout();
        self.combo(cards[index], false)
    }

    pub fn hit(&self, x: f32, y: f32) -> Hit {
        for (hit, from_right) in [(Hit::Close, 1.0), (Hit::Maximize, 2.0), (Hit::Minimize, 3.0)] {
            if self.caption_button(from_right).contains(x, y) {
                return hit;
            }
        }
        if self.has_search() && self.search_box().contains(x, y) {
            return Hit::Search;
        }
        if rect(4.0, 58.0, 40.0, 36.0).contains(x, y) {
            return Hit::Hamburger;
        }
        if let Some(i) = (0..PAGES.len()).find(|&i| self.nav_item(i).contains(x, y)) {
            return Hit::Nav(i);
        }
        if x < self.nav_width() || y < 52.0 {
            return Hit::Nothing;
        }
        if self.page == SETTINGS {
            let cards = self.settings_layout();
            if let Some(i) = (1..3).find(|&i| self.combo(cards[i], false).contains(x, y)) {
                return Hit::Combo(i);
            }
            return (3..7).find(|&i| cards[i].contains(x, y)).map_or(Hit::Nothing, Hit::Check);
        }
        if let Some((command, _)) = self.commands().0.into_iter().find(|(_, r)| r.contains(x, y)) {
            return Hit::Command(command);
        }
        if self.page == PERFORMANCE {
            return self.device_rects().iter().position(|r| r.contains(x, y)).map_or(Hit::Nothing, Hit::Device);
        }
        let style = style(self.page);
        if let Some((column, _)) = self.column_rects().into_iter().find(|(_, r)| r.contains(x, y)) {
            return Hit::Header(column);
        }
        if y >= style.body() {
            let index = ((y - style.body() + self.state().scroll) / style.row) as usize;
            if let Some(row) = self.rows.get(index) {
                let left = self.nav_width();
                if row.expandable && x >= left + 14.0 && x < left + 36.0 {
                    return Hit::Chevron(index);
                }
                return Hit::Row(index);
            }
        }
        Hit::Nothing
    }

    /// Returns true while something is still moving.
    pub fn animating(&self) -> bool {
        let updating = self.page != SETTINGS && self.changed_at.elapsed().as_secs_f32() < self.transition() + 0.02;
        updating || self.pill_at.elapsed().as_secs_f32() < 0.2
    }

    fn pill_y(&self) -> f32 {
        let target = self.nav_item(self.page).y + 10.0;
        // ControlFastAnimationDuration is 167 ms with the (0,0,0,1) spline.
        let t = (self.pill_at.elapsed().as_secs_f32() / 0.167).min(1.0);
        let eased = 1.0 - (1.0 - t).powi(4);
        self.pill_from + (target - self.pill_from) * eased
    }

    pub fn select_page(&mut self, page: usize) {
        self.pill_from = self.pill_y();
        self.pill_at = Instant::now();
        self.page = page;
        self.rebuild();
    }

    fn highlight(&self, c: &Canvas, hit: Hit, area: Rect) {
        if self.pressed == hit {
            c.round(area, 4.0, PRESSED);
        } else if self.hover == hit {
            c.round(area, 4.0, SUBTLE);
        }
    }

    pub fn draw(&self, c: &Canvas, f: &Fonts) {
        self.draw_title(c, f);
        self.draw_nav(c, f);

        let left = self.nav_width();
        // A translucent layer, so Mica stays visible. Over #202020 it gives #191919.
        let card = rect(left, 52.0, self.width - left + 8.0, self.height - 44.0);
        c.round(card, 8.0, 0x38000000);
        c.outline(rect(card.x + 0.5, card.y + 0.5, card.w, card.h), 8.0, 0x26000000);

        if self.page == SETTINGS {
            self.draw_settings(c, f);
            return;
        }
        self.draw_commands(c, f);
        c.fill(rect(left, 103.0, self.width - left, 1.0), 0xFF202020);
        if self.page == PERFORMANCE {
            self.draw_performance(c, f);
        } else {
            self.draw_table(c, f);
        }
    }

    /// Whether what moves right now is only table cells.
    pub fn can_patch(&self) -> bool {
        !matches!(self.page, PERFORMANCE | SETTINGS) && self.pill_at.elapsed().as_secs_f32() > 0.25
    }

    /// Repaints only the figures that are still moving, over the last frame.
    pub fn draw_changes(&self, c: &Canvas, f: &Fonts) {
        let left = self.nav_width();
        let style = style(self.page);
        let specs = pages::specs(self.page);
        let columns = self.column_rects();
        let state = self.state();
        let progress = self.progress();
        let body = rect(left, style.body(), self.width - left, self.height - style.body());
        let begin = |area: Rect| {
            c.clip(area);
            c.clear();
            c.fill(area, 0x38000000);
        };

        for &(column, area) in &columns {
            let key = specs[column].key;
            let Some(total) = self.total(key) else { continue };
            begin(rect(area.x, area.y + 6.0, area.w - 1.0, 22.0));
            if self.hover == Hit::Header(column) {
                c.fill(area, SUBTLE);
            }
            let shown = format!("{}%", total.round());
            c.text(f, &shown, Font::LargeRight, rect(area.x, area.y + 6.0, area.w - 8.0, 22.0), TEXT);
            // The sort arrow reaches into the cleared area.
            if column == state.sort && !style.list {
                let glyph = if state.descending { "\u{E70D}" } else { "\u{E70E}" };
                c.text(f, glyph, Font::IconSmall, rect(area.x + 8.0, area.y + 2.0, 14.0, 14.0), TEXT_DIM);
            }
            c.unclip();
        }

        let table_width = columns.last().map(|(_, r)| r.x + r.w - left - 2.0).unwrap_or(0.0);
        let first = (state.scroll / style.row) as usize;
        let count = (body.h / style.row) as usize + 2;
        for (index, row) in self.rows.iter().enumerate().skip(first).take(count) {
            let Some(before) = self.before.get(&row.id) else { continue };
            let y = body.y + index as f32 * style.row - state.scroll;
            let line = rect(left + 2.0, y, table_width, style.row);
            for (at, (cell, &(column, area))) in row.cells.iter().zip(&columns).enumerate().skip(1) {
                let Some((old, heat)) = before.get(at) else { continue };
                if *old == cell.text && *heat == cell.heat {
                    continue;
                }
                let top = y.max(body.y);
                let right = (area.x + area.w).min(self.width - 10.0);
                let bottom = (y + style.row).min(self.height);
                if bottom <= top || right <= area.x {
                    continue;
                }
                begin(rect(area.x, top, right - area.x, bottom - top));
                if !style.list {
                    if specs[column].right {
                        c.fill(rect(area.x, body.y, area.w, body.h), 0x0AFFFFFF & self.heat[1]);
                    }
                    if cell.heat > 0 || *heat > 0 {
                        let color = smooth::color(self.heat[*heat as usize], self.heat[cell.heat as usize], progress);
                        c.fill(rect(area.x, y, area.w, style.row), color);
                    }
                }
                if state.selected.as_ref() == Some(&row.id) {
                    c.fill(line, 0x1CFFFFFF);
                    if style.list {
                        c.outline(rect(line.x + 0.5, line.y + 0.5, line.w - 1.0, line.h - 1.0), 0.0, self.accent);
                    }
                } else if matches!(self.hover, Hit::Row(i) | Hit::Chevron(i) if i == index) {
                    c.fill(line, SUBTLE);
                }
                if specs[column].right {
                    let shown = if matches!(specs[column].key, "pid" | "session") {
                        cell.text.as_str().into()
                    } else {
                        smooth::text(old, &cell.text, progress)
                    };
                    c.text(f, &shown, Font::CaptionRight, rect(area.x, y, area.w - 8.0, style.row), TEXT);
                } else {
                    let text = rect(area.x + if style.list { 7.0 } else { 8.0 }, y, area.w - 12.0, style.row);
                    c.text(f, &cell.text, Font::Caption, text, TEXT);
                }
                c.fill(rect(area.x + area.w - 1.0, top, 1.0, bottom - top), DIVIDER);
                c.unclip();
            }
        }
    }

    fn draw_title(&self, c: &Canvas, f: &Fonts) {
        if let Some(icon) = &self.app_icon {
            c.image(icon, rect(18.0, 16.0, 16.0, 16.0));
        }
        let title = if self.active { TEXT } else { TEXT_OFF };
        c.text(f, tr("Task Manager"), Font::Caption, rect(56.0, 18.0, 150.0, 16.0), title);

        if self.has_search() {
            let search = self.search_box();
            c.round(search, 4.0, 0x10FFFFFF);
            let under = if self.searching { self.accent } else { 0x30FFFFFF };
            c.fill(rect(search.x + 3.0, search.y + 31.0, search.w - 6.0, 1.0), under);
            c.text(f, "\u{E721}", Font::IconSmall, rect(search.x + 14.0, search.y, 14.0, 32.0), TEXT_DIM);
            let inner = rect(search.x + 47.0, search.y, search.w - 55.0, 31.0);
            if self.search.is_empty() {
                let hint = tr("Type a name, publisher, or PID to search");
                c.text(f, hint, Font::Body, inner, if self.searching { TEXT_OFF } else { TEXT_DIM });
            } else {
                let shown = if self.searching { format!("{}|", self.search) } else { self.search.clone() };
                c.text(f, &shown, Font::Body, inner, TEXT);
            }
        }

        let middle = if self.maximized { "\u{E923}" } else { "\u{E922}" };
        for (hit, from_right, glyph) in [
            (Hit::Minimize, 3.0, "\u{E921}"),
            (Hit::Maximize, 2.0, middle),
            (Hit::Close, 1.0, "\u{E8BB}"),
        ] {
            let area = self.caption_button(from_right);
            if self.hover == hit {
                c.fill(area, if hit == Hit::Close { 0xFFC42B1C } else { SUBTLE });
            }
            let ink = match () {
                _ if hit == Hit::Close && self.hover == hit => 0xFFFFFFFE,
                _ if self.active || self.hover == hit => TEXT,
                _ => TEXT_OFF,
            };
            c.text(f, glyph, Font::IconSmall, area, ink);
        }
    }

    fn draw_nav(&self, c: &Canvas, f: &Fonts) {
        let hamburger = rect(4.0, 58.0, 40.0, 36.0);
        self.highlight(c, Hit::Hamburger, hamburger);
        c.text(f, "\u{E700}", Font::Icon, hamburger, TEXT);

        for (i, (label, glyph)) in PAGES.iter().enumerate() {
            let area = self.nav_item(i);
            if i == self.page {
                c.round(area, 4.0, SUBTLE);
            } else {
                self.highlight(c, Hit::Nav(i), area);
            }
            c.text(f, glyph, Font::Icon, rect(area.x, area.y, 40.0, area.h), TEXT);
            if self.nav_width() == NAV_WIDE {
                c.text(f, tr(label), Font::BodyWrap, rect(48.0, area.y - 2.0, 166.0, 40.0), TEXT);
            }
        }
        let pill = if self.active { self.accent } else { 0xFF848381 };
        c.round(rect(4.0, self.pill_y(), 3.0, 16.0), 1.5, pill);
    }

    fn draw_commands(&self, c: &Canvas, f: &Fonts) {
        let left = self.nav_width();
        c.text(f, tr(PAGES[self.page].0), Font::Strong, rect(left + 17.0, 67.0, 220.0, 20.0), TEXT);
        for (command, area) in self.commands().0 {
            let enabled = self.enabled(command);
            if enabled {
                self.highlight(c, Hit::Command(command), rect(area.x + 2.0, area.y + 6.0, area.w - 4.0, area.h - 12.0));
            }
            let ink = if enabled { TEXT } else { TEXT_OFF };
            let (glyph, label, _) = command.look();
            if command == Command::More {
                c.text(f, glyph, Font::Icon, area, ink);
                continue;
            }
            c.text(f, glyph, Font::Icon, rect(area.x + 12.0, area.y, 16.0, area.h), ink);
            c.text(f, tr(label), Font::Caption, rect(area.x + 35.0, area.y, area.w - 35.0, area.h), ink);
            if command == Command::Run {
                // Grid with a plus badge; the icon font has no matching glyph.
                let (x, y) = (area.x + 13.0, area.y + 16.0);
                c.outline(rect(x + 0.5, y + 0.5, 12.0, 12.0), 1.5, ink);
                c.line(x + 6.5, y, x + 6.5, y + 13.0, ink);
                c.line(x, y + 6.5, x + 13.0, y + 6.5, ink);
                c.round(rect(x + 6.0, y + 6.0, 10.0, 10.0), 5.0, ink);
                c.line(x + 8.0, y + 11.0, x + 14.0, y + 11.0, 0xFF191919);
                c.line(x + 11.0, y + 8.0, x + 11.0, y + 14.0, 0xFF191919);
                if self.page != HISTORY && self.page != PERFORMANCE {
                    c.line(area.x + area.w + 2.5, 63.0, area.x + area.w + 2.5, 91.0, DIVIDER);
                }
            }
        }
    }

    fn total(&self, key: &str) -> Option<f32> {
        if !matches!(self.page, PROCESSES | USERS) {
            return None;
        }
        let at = ["cpu", "memory", "disk", "gpu", "network"].iter().position(|k| *k == key)?;
        Some(smooth::mix(self.before_totals[at], totals(&self.data)[at], self.progress()))
    }

    fn draw_table(&self, c: &Canvas, f: &Fonts) {
        let left = self.nav_width();
        let style = style(self.page);
        let specs = pages::specs(self.page);
        let columns = self.column_rects();
        let state = self.state();
        let bottom = style.top + style.header;

        if self.page == HISTORY {
            let note = tr("CPU time of running apps and network traffic since Task Manager started.");
            c.text(f, note, Font::Caption, rect(left + 15.0, 115.0, self.width - left - 20.0, 16.0), TEXT);
        }
        if self.page == STARTUP {
            if let Some(seconds) = crate::system::bios_time() {
                let line = fill("Last BIOS time:  {0} s", &[&number(seconds, 1)]);
                c.text(f, &line, Font::CaptionRight, rect(left, 120.0, self.width - left - 18.0, 16.0), TEXT);
            }
        }

        for &(column, area) in &columns {
            let spec = &specs[column];
            if self.hover == Hit::Header(column) {
                c.fill(area, SUBTLE);
            }
            if style.list {
                let inner = rect(area.x + 10.0, area.y + 4.0, area.w - 14.0, 16.0);
                let font = if spec.right { Font::CaptionRight } else { Font::Caption };
                c.text(f, tr(spec.title), font, inner, TEXT);
            } else {
                let y = bottom - 20.0;
                if spec.right {
                    c.text(f, tr(spec.title), Font::CaptionRight, rect(area.x, y, area.w - 8.0, 16.0), TEXT_DIM);
                    if let Some(total) = self.total(spec.key) {
                        let shown = format!("{}%", total.round());
                        c.text(f, &shown, Font::LargeRight, rect(area.x, area.y + 6.0, area.w - 8.0, 22.0), TEXT);
                    }
                } else {
                    let indent = if column == 0 { 15.0 } else { 8.0 };
                    c.text(f, tr(spec.title), Font::Caption, rect(area.x + indent, y, area.w - indent - 4.0, 16.0), TEXT_DIM);
                }
            }
            if column == state.sort {
                let glyph = if state.descending { "\u{E70D}" } else { "\u{E70E}" };
                let at = if style.list {
                    rect(area.x + area.w / 2.0 - 7.0, area.y - 4.0, 14.0, 10.0)
                } else {
                    rect(area.x + 8.0, area.y + 2.0, 14.0, 14.0)
                };
                c.text(f, glyph, Font::IconSmall, at, TEXT_DIM);
            }
        }
        if !style.list {
            c.fill(rect(left, bottom, self.width - left, 1.0), DIVIDER);
        }

        let body = rect(left, style.body(), self.width - left, self.height - style.body());
        c.clip(body);
        let table_width = columns.last().map(|(_, r)| r.x + r.w - left - 2.0).unwrap_or(0.0);
        if !style.list {
            for &(column, area) in &columns {
                if column != 0 && specs[column].right {
                    c.fill(rect(area.x, body.y, area.w, body.h), 0x0AFFFFFF & self.heat[1]);
                }
            }
        }
        if self.rows.is_empty() && self.page == STARTUP {
            let empty = rect(left, body.y + 4.0, body.w, 18.0);
            c.text(f, tr("There are no startup items to display"), Font::Caption, empty, TEXT_OFF);
        }

        let progress = self.progress();
        let first = (state.scroll / style.row) as usize;
        let count = (body.h / style.row) as usize + 2;
        for (index, row) in self.rows.iter().enumerate().skip(first).take(count) {
            let y = body.y + index as f32 * style.row - state.scroll;
            let line = rect(left + 2.0, y, table_width, style.row);
            let before = self.before.get(&row.id);
            for (at, (cell, &(_, area))) in row.cells.iter().zip(&columns).enumerate() {
                let old = before.and_then(|b| b.get(at)).map_or(cell.heat, |b| b.1);
                if !style.list && (cell.heat > 0 || old > 0) {
                    let color = smooth::color(self.heat[old as usize], self.heat[cell.heat as usize], progress);
                    c.fill(rect(area.x, y, area.w, style.row), color);
                }
            }
            if state.selected.as_ref() == Some(&row.id) {
                c.fill(line, 0x1CFFFFFF);
                if style.list {
                    c.outline(rect(line.x + 0.5, line.y + 0.5, line.w - 1.0, line.h - 1.0), 0.0, self.accent);
                } else {
                    c.fill(rect(line.x, y + 6.0, 3.0, 16.0), self.accent);
                }
            } else if matches!(self.hover, Hit::Row(i) | Hit::Chevron(i) if i == index) {
                c.fill(line, SUBTLE);
            }

            let indent = if row.child { 24.0 } else { 0.0 };
            for (at, (cell, &(column, area))) in row.cells.iter().zip(&columns).enumerate() {
                if column == 0 {
                    let (icon_x, text_x) =
                        if style.list { (area.x + 8.0, area.x + 30.0) } else { (area.x + 36.0, area.x + 58.0) };
                    if row.expandable {
                        let glyph = if self.expanded.contains(&row.key) { "\u{E70D}" } else { "\u{E76C}" };
                        c.text(f, glyph, Font::IconSmall, rect(area.x + 16.0, y, 12.0, style.row), TEXT);
                    }
                    if let Some(Some(icon)) = self.icons.get(&row.icon_key) {
                        c.image(icon, rect(icon_x + indent, y + (style.row - 16.0) / 2.0, 16.0, 16.0));
                    } else if self.page == USERS && !row.child {
                        c.text(f, "\u{E77B}", Font::Icon, rect(icon_x, y, 16.0, style.row), TEXT);
                    } else if self.page == SERVICES {
                        c.text(f, "\u{E713}", Font::Icon, rect(icon_x, y, 16.0, style.row), TEXT_DIM);
                    }
                    let text = rect(text_x + indent, y, area.x + area.w - text_x - indent - 4.0, style.row);
                    c.text(f, &cell.text, Font::Caption, text, TEXT);
                } else if specs[column].right {
                    // Identifiers are not amounts and must not count up.
                    let old = before.and_then(|b| b.get(at)).filter(|_| !matches!(specs[column].key, "pid" | "session"));
                    let shown = old.map_or(cell.text.as_str().into(), |o| smooth::text(&o.0, &cell.text, progress));
                    c.text(f, &shown, Font::CaptionRight, rect(area.x, y, area.w - 8.0, style.row), TEXT);
                } else {
                    let text = rect(area.x + if style.list { 7.0 } else { 8.0 }, y, area.w - 12.0, style.row);
                    c.text(f, &cell.text, Font::Caption, text, TEXT);
                }
            }
        }
        c.unclip();

        for &(_, area) in &columns {
            let x = area.x + area.w - 0.5;
            c.line(x, style.top, x, self.height, DIVIDER);
        }

        let total = self.rows.len() as f32 * style.row;
        if total > body.h {
            let length = (body.h * body.h / total).max(24.0);
            let top = body.y + (body.h - length) * state.scroll / (total - body.h);
            c.round(rect(self.width - 9.0, top + 4.0, 2.0, length - 8.0), 1.0, 0xFF959595);
        }
    }

    /// Top of a chart: fixed for percentages, the highest recent rate otherwise.
    fn scale(&self, device: &Device, chart: usize) -> f64 {
        device.charts[chart].maximum.unwrap_or_else(|| {
            let values = self.history.get(&(device.id.clone(), chart));
            values.into_iter().flatten().map(|v| v.0.max(v.1)).fold(0.0, f64::max).max(100_000.0) * 1.15
        })
    }

    fn graph(&self, c: &Canvas, f: &Fonts, device: &Device, chart: usize, area: Rect, grid: bool) {
        let color = match device.kind {
            Kind::Cpu => 0xFF2D9FD1,
            Kind::Memory => 0xFF5B7BD5,
            Kind::Disk => 0xFF77B22A,
            Kind::Network => 0xFFD85C8C,
            Kind::Gpu => 0xFFA86BD1,
        };
        if grid {
            for i in 1..20 {
                let x = area.x + area.w * i as f32 / 20.0;
                c.line(x, area.y, x, area.y + area.h, 0x14FFFFFF);
            }
            for i in 1..10 {
                let y = area.y + area.h * i as f32 / 10.0;
                c.line(area.x, y, area.x + area.w, y, 0x14FFFFFF);
            }
        }
        let empty = VecDeque::new();
        let values = self.history.get(&(device.id.clone(), chart)).unwrap_or(&empty);
        let maximum = self.scale(device, chart);
        let step = area.w / (HISTORY_LENGTH - 1) as f32;
        let shift = step * (1.0 - self.progress());
        let start = area.x + area.w - step * values.len().saturating_sub(1) as f32 + shift;
        c.clip(area);
        let point = |i: usize, v: f64| {
            (start + step * i as f32, area.y + area.h - (v / maximum).clamp(0.0, 1.0) as f32 * area.h)
        };
        let first: Vec<(f32, f32)> = values.iter().enumerate().map(|(i, v)| point(i, v.0)).collect();
        c.area(f, &first, area.y + area.h, color, color & 0x00FF_FFFF | 0x40 << 24);
        if device.charts[chart].second.is_some() {
            let second: Vec<(f32, f32)> = values.iter().enumerate().map(|(i, v)| point(i, v.1)).collect();
            for pair in second.windows(2) {
                c.line(pair[0].0, pair[0].1, pair[1].0, pair[1].1, color & 0x00FF_FFFF | 0x90 << 24);
            }
        }
        c.unclip();
        c.outline(area, 0.0, color);
    }

    fn draw_performance(&self, c: &Canvas, f: &Fonts) {
        let progress = self.progress();
        let before = |id: &str| self.before_devices.iter().find(|d| d.id == id);
        for (i, (device, area)) in self.data.devices.iter().zip(self.device_rects()).enumerate() {
            if i == self.device {
                c.round(area, 4.0, SUBTLE);
            } else if self.hover == Hit::Device(i) {
                c.round(area, 4.0, 0x08FFFFFF);
            }
            self.graph(c, f, device, 0, rect(area.x + 10.0, area.y + 9.0, 60.0, area.h - 18.0), false);
            let x = area.x + 80.0;
            let w = area.w - 82.0;
            c.text(f, &device.title, Font::Large, rect(x, area.y + 4.0, w, 21.0), TEXT);
            for (line, value) in device.sidebar.iter().enumerate() {
                let old = before(&device.id).and_then(|d| d.sidebar.get(line));
                let value = old.map_or(value.as_str().into(), |o| smooth::text(o, value, progress));
                c.text(f, &value, Font::Caption, rect(x, area.y + 25.0 + 15.0 * line as f32, w, 15.0), TEXT_DIM);
            }
        }
        let Some(device) = self.data.devices.get(self.device).or_else(|| self.data.devices.first()) else {
            c.text(f, tr("Collecting data…"), Font::Body, rect(self.nav_width() + 17.0, 111.0, 200.0, 20.0), TEXT_DIM);
            return;
        };
        let x = self.nav_width() + 239.0;
        let w = self.width - x - 24.0;
        if w < 120.0 {
            return;
        }
        c.text(f, &device.title, Font::Title, rect(x - 2.0, 110.0, w * 0.55, 38.0), TEXT);
        c.text(f, &device.model, Font::LargeRight, rect(x + w * 0.4, 118.0, w * 0.6, 24.0), TEXT);

        let seconds = HISTORY_LENGTH as u64 * self.settings.period().max(500) / 1000;
        let span = fill("{0} seconds", &[&seconds.to_string()]);
        let stats = self.height - 150.0;
        let labelled = |c: &Canvas, area: Rect, label: &str, right: &str| {
            c.text(f, label, Font::Caption, rect(area.x, area.y - 16.0, area.w, 14.0), TEXT_DIM);
            c.text(f, right, Font::CaptionRight, rect(area.x, area.y - 16.0, area.w, 14.0), TEXT_DIM);
            c.text(f, &span, Font::Caption, rect(area.x, area.y + area.h + 2.0, area.w, 14.0), TEXT_DIM);
            c.text(f, "0", Font::CaptionRight, rect(area.x, area.y + area.h + 2.0, area.w, 14.0), TEXT_DIM);
        };

        if device.kind == Kind::Gpu {
            let (width, height) = ((w - 8.0) / 2.0, ((stats - 182.0 - 40.0) / 2.0).max(40.0));
            for (i, chart) in device.charts.iter().enumerate() {
                let area = rect(x + (i % 2) as f32 * (width + 8.0), 173.0 + (i / 2) as f32 * (height + 34.0), width, height);
                labelled(c, area, &chart.label, &format!("{:.0}%", chart.value));
                self.graph(c, f, device, i, area, true);
            }
        } else {
            let second = device.kind == Kind::Disk;
            let height = (stats - 173.0 - if second { 130.0 } else { 26.0 }).max(60.0);
            let main = rect(x, 173.0, w, height);
            let top = match device.kind {
                Kind::Network => bit_rate(self.scale(device, 0)),
                Kind::Memory => device.model.clone(),
                _ => "100%".into(),
            };
            labelled(c, main, &device.charts[0].label, &top);
            self.graph(c, f, device, 0, main, true);
            if second {
                let rates = rect(x, main.y + main.h + 38.0, w, 67.0);
                labelled(c, rates, &device.charts[1].label, &rate(self.scale(device, 1)));
                self.graph(c, f, device, 1, rates, true);
            }
        }

        // Big figures on the left, the facts table on the right.
        let column = 120.0;
        for (i, (label, value)) in device.big.iter().enumerate() {
            let bx = x + (i % 2) as f32 * column;
            let by = stats + 6.0 + (i / 2) as f32 * 44.0;
            c.text(f, label, Font::Caption, rect(bx, by, column - 6.0, 15.0), TEXT_DIM);
            let old = before(&device.id).and_then(|d| d.big.get(i));
            let value = old.map_or(value.as_str().into(), |o| smooth::text(&o.1, value, progress));
            c.text(f, &value, Font::Large, rect(bx, by + 16.0, column - 4.0, 24.0), TEXT);
        }
        let tx = x + 248.0;
        for (i, (label, value)) in device.table.iter().enumerate() {
            let ty = stats + 6.0 + i as f32 * 17.0;
            c.text(f, label, Font::Caption, rect(tx, ty, 160.0, 16.0), TEXT_DIM);
            c.text(f, value, Font::Caption, rect(tx + 162.0, ty, (self.width - tx - 164.0).max(0.0), 16.0), TEXT);
        }
    }

    fn draw_settings(&self, c: &Canvas, f: &Fonts) {
        let cards = self.settings_layout();
        let x = cards[0].x;
        let scroll = self.state().scroll;
        c.clip(rect(self.nav_width(), 53.0, self.width - self.nav_width(), self.height - 53.0));
        c.text(f, tr("Settings"), Font::Title, rect(x, 62.0 - scroll, 300.0, 40.0), TEXT);
        for (label, y) in [(tr("Appearance"), 110.0), (tr("General"), 230.0), (tr("Advanced"), 595.0)] {
            c.text(f, label, Font::Strong, rect(x, y - scroll, 200.0, 20.0), TEXT);
        }
        let card = |c: &Canvas, area: Rect| {
            c.round(area, 4.0, CARD);
            c.outline(area, 4.0, 0x20000000);
        };
        let heading = |c: &Canvas, area: Rect, glyph: &str, title: &str, sub: &str| {
            card(c, area);
            c.text(f, glyph, Font::Icon, rect(area.x + 22.0, area.y, 24.0, area.h), TEXT);
            c.text(f, title, Font::Body, rect(area.x + 66.0, area.y + 14.0, area.w - 240.0, 19.0), TEXT);
            c.text(f, sub, Font::Caption, rect(area.x + 66.0, area.y + 35.0, area.w - 240.0, 16.0), TEXT_DIM);
        };
        heading(c, cards[0], "\u{E790}", tr("App theme"), tr("Follows the Windows setting"));
        heading(c, cards[1], "\u{E7C3}", tr("Default start page"), tr("Select the page to show when Task Manager opens"));
        heading(c, cards[2], "\u{EC4A}", tr("Real time update speed"), tr("Select how often resource usage is refreshed"));
        let combos = [
            (0, if theme::light() { tr("Light") } else { tr("Dark") }),
            (1, tr(PAGES[self.settings.start_page as usize].0)),
            (2, tr(SPEEDS[self.settings.speed as usize].0)),
        ];
        for (i, value) in combos {
            let area = self.combo(cards[i], false);
            c.round(area, 4.0, if self.hover == Hit::Combo(i) { PRESSED } else { SUBTLE });
            let ink = if i == 0 { TEXT_OFF } else { TEXT };
            c.text(f, value, Font::Body, rect(area.x + 12.0, area.y, area.w - 34.0, area.h), ink);
            c.text(f, "\u{E70D}", Font::IconSmall, rect(area.x + area.w - 24.0, area.y, 12.0, area.h), TEXT_DIM);
        }
        heading(c, cards[7], "\u{E737}", tr("Window management"), tr("Specify how the Task Manager window behaves"));
        let checks = [
            (3, tr("Always on top"), self.settings.topmost),
            (4, tr("Hide when minimized"), self.settings.hide_minimized),
            (5, tr("Keep in memory after closing (opens instantly)"), self.settings.resident),
            (6, tr("Replace the built-in Task Manager (Ctrl+Shift+Esc, asks for UAC)"), self.replaced),
        ];
        for (i, label, on) in checks {
            let area = cards[i];
            card(c, area);
            if self.hover == Hit::Check(i) {
                c.round(area, 4.0, 0x08FFFFFF);
            }
            let tick = rect(area.x + 66.0, area.y + 14.0, 20.0, 20.0);
            if on {
                c.round(tick, 4.0, self.accent);
                c.text(f, "\u{E73E}", Font::IconSmall, tick, 0xFF000000);
            } else {
                c.outline(rect(tick.x + 0.5, tick.y + 0.5, 19.0, 19.0), 4.0, 0x90FFFFFF);
            }
            c.text(f, label, Font::Body, rect(area.x + 94.0, area.y, area.w - 100.0, area.h), TEXT);
        }
        c.unclip();
    }
}
