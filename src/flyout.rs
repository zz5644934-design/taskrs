//! Context menu drawn like the original flyout; it may extend past the main
//! window and opens submenus.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::gfx::{Canvas, Font, Fonts, color, rect};
use crate::theme;

pub const WM_CHOSEN: u32 = 0x8000 + 2;
const CLASS: PCWSTR = w!("taskrs.flyout");
const ITEM: f32 = 24.0;
const SEPARATOR: f32 = 9.0;

#[derive(Clone)]
pub struct Item {
    id: u32,
    text: String,
    checked: bool,
    enabled: bool,
    children: Vec<Item>,
}

impl Item {
    pub fn new(id: u32, text: &str) -> Self {
        Self { id, text: text.into(), checked: false, enabled: true, children: Vec::new() }
    }

    pub fn separator() -> Self {
        Self::new(0, "")
    }

    pub fn submenu(text: &str, children: Vec<Item>) -> Self {
        let enabled = !children.is_empty();
        Self { children, enabled, ..Self::new(u32::MAX - 1, text) }
    }

    pub fn checked(mut self, value: bool) -> Self {
        self.checked = value;
        self
    }

    pub fn enabled(mut self, value: bool) -> Self {
        self.enabled = value;
        self
    }

    fn height(&self) -> f32 {
        if self.id == 0 { SEPARATOR } else { ITEM }
    }
}

struct Level {
    window: HWND,
    items: Vec<Item>,
    canvas: Option<Canvas>,
    hover: Option<usize>,
    width: f32,
    /// Window position in screen pixels.
    origin: POINT,
    size: SIZE,
}

struct State {
    owner: HWND,
    fonts: Rc<Fonts>,
    levels: Vec<Level>,
    scale: f32,
    /// For each level but the last, the item whose submenu is open.
    open: Vec<usize>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

/// Creates one menu window; long menus are kept on the monitor.
fn create(owner: HWND, items: Vec<Item>, at: POINT, flip: i32, scale: f32) -> Option<Level> {
    let longest = items.iter().map(|i| i.text.chars().count()).max().unwrap_or(0) as f32;
    let width = (longest * 6.8 + 80.0).clamp(220.0, 320.0);
    let height: f32 = 8.0 + items.iter().map(Item::height).sum::<f32>();
    let size = SIZE { cx: (width * scale) as i32, cy: (height * scale) as i32 };
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).ok()?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut monitor);
        let work = monitor.rcWork;
        let x = if at.x + size.cx > work.right { at.x - size.cx - flip } else { at.x }.max(work.left);
        let y = at.y.min(work.bottom - size.cy).max(work.top);
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            CLASS,
            PCWSTR::null(),
            WS_POPUP,
            x,
            y,
            size.cx,
            size.cy,
            Some(owner),
            None,
            Some(instance),
            None,
        )
        .ok()?;
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as _, 4);
        Some(Level { window, items, canvas: None, hover: None, width, origin: POINT { x, y }, size })
    }
}

pub struct Flyout;

impl Flyout {
    pub fn open(owner: HWND, fonts: Rc<Fonts>, items: Vec<Item>, at: POINT, scale: f32) -> Option<Flyout> {
        Flyout::close();
        let level = create(owner, items, at, 0, scale)?;
        let window = level.window;
        STATE.with(|s| {
            *s.borrow_mut() = Some(State { owner, fonts, levels: vec![level], scale, open: Vec::new() });
        });
        unsafe {
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            SetCapture(window);
        }
        Some(Flyout)
    }

    pub fn close() {
        let state = STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.take()));
        if let Some(state) = state {
            unsafe {
                let _ = ReleaseCapture();
                for level in state.levels {
                    let _ = DestroyWindow(level.window);
                }
            }
        }
    }

    pub fn is_open() -> bool {
        with(|_| ()).is_some()
    }
}

impl State {
    /// Level and item under a screen position.
    fn locate(&self, point: POINT) -> Option<(usize, Option<usize>)> {
        for (index, level) in self.levels.iter().enumerate().rev() {
            let (x, y) = (point.x - level.origin.x, point.y - level.origin.y);
            if x < 0 || y < 0 || x >= level.size.cx || y >= level.size.cy {
                continue;
            }
            let y = y as f32 / self.scale;
            let mut top = 4.0;
            for (i, item) in level.items.iter().enumerate() {
                if y >= top && y < top + item.height() {
                    return Some((index, (item.id != 0 && item.enabled).then_some(i)));
                }
                top += item.height();
            }
            return Some((index, None));
        }
        None
    }

    fn hover(&mut self, point: POINT) {
        let found = self.locate(point);
        for (index, level) in self.levels.iter_mut().enumerate() {
            let hover = match found {
                Some((at, item)) if at == index => item,
                // The parent of an open submenu stays highlighted.
                _ => self.open.get(index).copied(),
            };
            if level.hover != hover {
                level.hover = hover;
                unsafe {
                    let _ = InvalidateRect(Some(level.window), None, false);
                }
            }
        }
        let Some((at, Some(item))) = found else { return };
        if self.open.get(at) == Some(&item) {
            return;
        }
        for level in self.levels.drain(at + 1..) {
            unsafe {
                let _ = DestroyWindow(level.window);
            }
        }
        self.open.truncate(at);
        let parent = &self.levels[at];
        let children = parent.items[item].children.clone();
        if children.is_empty() {
            return;
        }
        let top: f32 = parent.items[..item].iter().map(Item::height).sum();
        let edge = POINT { x: parent.origin.x + parent.size.cx - 4, y: parent.origin.y + (top * self.scale) as i32 };
        if let Some(level) = create(self.owner, children, edge, parent.size.cx - 8, self.scale) {
            unsafe {
                let _ = ShowWindow(level.window, SW_SHOWNOACTIVATE);
            }
            self.levels.push(level);
            self.open.push(item);
        }
    }

    fn paint(&mut self, window: HWND) {
        let Some(level) = self.levels.iter_mut().find(|l| l.window == window) else { return };
        if level.canvas.is_none() {
            let dpi = 96.0 * self.scale;
            level.canvas = Canvas::new(&self.fonts, window, level.size.cx as u32, level.size.cy as u32, dpi).ok();
        }
        let Some(c) = &level.canvas else { return };
        let f = &self.fonts;
        let width = level.width;
        unsafe {
            c.target.BeginDraw();
            c.target.Clear(Some(&color(theme::adapt(0xFF2C2C2C))));
        }
        let mut top = 4.0;
        for (i, item) in level.items.iter().enumerate() {
            if item.id == 0 {
                c.fill(rect(4.0, top + 4.0, width - 8.0, 1.0), 0xFF404040);
            } else {
                if level.hover == Some(i) {
                    c.round(rect(4.0, top + 1.0, width - 8.0, ITEM - 2.0), 4.0, 0x14FFFFFF);
                }
                let ink = if item.enabled { 0xFFFFFFFF } else { 0xFF7A7A7A };
                if item.checked {
                    c.text(f, "\u{E73E}", Font::IconSmall, rect(12.0, top, 14.0, ITEM), ink);
                }
                c.text(f, &item.text, Font::Caption, rect(37.0, top, width - 45.0, ITEM), ink);
                if !item.children.is_empty() {
                    c.text(f, "\u{E76C}", Font::IconSmall, rect(width - 24.0, top, 14.0, ITEM), ink);
                }
            }
            top += item.height();
        }
        unsafe {
            if c.target.EndDraw(None, None).is_err() {
                level.canvas = None;
            }
        }
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let screen = || {
        let mut point = POINT {
            x: (lparam.0 & 0xFFFF) as i16 as i32,
            y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
        };
        unsafe {
            let _ = ClientToScreen(window, &mut point);
        }
        point
    };
    match message {
        WM_PAINT => {
            with(|s| s.paint(window));
            unsafe {
                let _ = ValidateRect(Some(window), None);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let point = screen();
            with(|s| s.hover(point));
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_LBUTTONUP => {
            // A press outside closes the menu, a release on an item picks it.
            let point = screen();
            let outcome = with(|s| {
                let found = s.locate(point);
                if message == WM_LBUTTONUP {
                    let (level, item) = found?;
                    let item = &s.levels[level].items[item?];
                    item.children.is_empty().then_some((s.owner, item.id))
                } else {
                    found.is_none().then_some((s.owner, u32::MAX))
                }
            })
            .flatten();
            if let Some((owner, id)) = outcome {
                Flyout::close();
                if id != u32::MAX {
                    unsafe {
                        let _ = PostMessageW(Some(owner), WM_CHOSEN, WPARAM(id as usize), LPARAM(0));
                    }
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}
