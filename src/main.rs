#![windows_subsystem = "windows"]

mod actions;
mod admin;
mod data;
mod flyout;
mod gfx;
mod hardware;
mod icons;
mod impact;
mod lang;
mod menus;
mod net;
mod pages;
mod smooth;
mod system;
mod theme;
mod ui;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect, ScreenToClient, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

use data::Control;
use lang::tr;
use flyout::{Flyout, Item};
use gfx::{Canvas, Fonts};
use menus::Act;
use system::Settings;
use ui::{Hit, View};

const CLASS: PCWSTR = w!("taskrs.main");
/// Sent by a second instance to show a hidden window.
const WM_WAKE: u32 = 0x8000 + 3;
const WM_TRAY: u32 = 0x8000 + 4;

pub struct App {
    fonts: Rc<Fonts>,
    canvas: Option<Canvas>,
    pub view: View,
    snapshot: Arc<Mutex<Option<data::Snapshot>>>,
    pub control: Sender<Control>,
    pub scale: f32,
    tracking: bool,
    /// File to write the start up time to, for measurements.
    timing: Option<String>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| cell.try_borrow_mut().ok().and_then(|mut app| app.as_mut().map(f)))
}

thread_local! {
    /// Set by the animation timer: the next paint may keep what did not move.
    static PATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn redraw(window: HWND) {
    PATCH.set(false);
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

fn point(lparam: LPARAM) -> (i32, i32) {
    ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32)
}

/// Milliseconds since the process was created.
fn since_start() -> f64 {
    let ticks = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
    let (mut created, mut exited, mut kernel, mut user) = Default::default();
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user);
        ticks(GetSystemTimeAsFileTime()).saturating_sub(ticks(created)) as f64 / 10_000.0
    }
}

impl App {
    fn paint(&mut self, window: HWND) {
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut client);
        }
        let (width, height) = (client.right as u32, client.bottom as u32);
        if self.canvas.is_none() {
            self.canvas = Canvas::new(&self.fonts, window, width, height, 96.0 * self.scale).ok();
            self.view.icons.clear();
            self.view.app_icon = None;
        }
        let Some(canvas) = &self.canvas else { return };
        if self.view.app_icon.is_none() {
            let size = (16.0 * self.scale).round() as i32;
            self.view.app_icon = icons::extract(&icons::taskmgr_path(), size).and_then(|i| i.bitmap(&canvas.target));
        }
        for row in &self.view.rows {
            if let Some(icon) = &row.icon {
                if !self.view.icons.contains_key(&row.icon_key) {
                    self.view.icons.insert(row.icon_key.clone(), icon.bitmap(&canvas.target));
                }
            }
        }
        // A paint the system asks for has no flag set and draws everything.
        let patch = PATCH.take() && self.view.can_patch();
        unsafe {
            canvas.target.BeginDraw();
            if patch {
                self.view.draw_changes(canvas, &self.fonts);
            } else {
                canvas.clear();
                self.view.draw(canvas, &self.fonts);
            }
            if canvas.target.EndDraw(None, None).is_err() {
                self.canvas = None;
            }
        }
        if !self.view.rows.is_empty() {
            if let Some(path) = self.timing.take() {
                let _ = std::fs::write(path, format!("{:.0}", since_start()));
            }
        }
    }

    pub fn screen(&self, window: HWND, x: f32, y: f32) -> POINT {
        let mut p = POINT { x: (x * self.scale) as i32, y: (y * self.scale) as i32 };
        unsafe {
            let _ = ClientToScreen(window, &mut p);
        }
        p
    }

    fn resume(&self, running: bool) {
        let period = if running { self.view.settings.period() } else { 0 };
        let _ = self.control.send(Control::Period(period));
    }
}

fn tray(window: HWND, add: bool) {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icons::system_window_icon(),
        ..Default::default()
    };
    for (slot, unit) in data.szTip.iter_mut().zip(tr("Task Manager").encode_utf16()) {
        *slot = unit;
    }
    unsafe {
        let _ = Shell_NotifyIconW(if add { NIM_ADD } else { NIM_DELETE }, &data);
    }
}

/// Closes the running instance. True if its window was on screen.
pub fn close_instance() -> bool {
    unsafe {
        let Ok(window) = FindWindowW(CLASS, PCWSTR::null()) else { return false };
        let visible = IsWindowVisible(window).as_bool();
        // Closing a resident window only hides it, so end its message loop.
        let thread = GetWindowThreadProcessId(window, None);
        let _ = PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0));
        for _ in 0..100 {
            if FindWindowW(CLASS, PCWSTR::null()).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        visible
    }
}

/// Shows the running instance, waiting up to three seconds for it to appear.
pub fn wake_instance() -> bool {
    for _ in 0..300 {
        unsafe {
            if let Ok(existing) = FindWindowW(CLASS, PCWSTR::null()) {
                let mut pid = 0u32;
                GetWindowThreadProcessId(existing, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid);
                return PostMessageW(Some(existing), WM_WAKE, WPARAM(0), LPARAM(0)).is_ok();
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn show(window: HWND) {
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        } else {
            let _ = ShowWindow(window, SW_SHOW);
        }
        let _ = SetForegroundWindow(window);
    }
    tray(window, false);
    with(|app| app.resume(true));
}

/// Runs what needs the message loop, after the state borrow has ended.
fn run(window: HWND, act: Act) {
    match act {
        Act::None => {}
        Act::Show(command) => unsafe {
            let _ = ShowWindow(window, SHOW_WINDOW_CMD(command));
        },
        Act::Close => unsafe {
            // Staying in memory makes the next start instant.
            if with(|app| app.view.settings.resident) == Some(true) {
                let _ = ShowWindow(window, SW_HIDE);
                with(|app| app.resume(false));
            } else {
                let _ = DestroyWindow(window);
            }
        },
        Act::Run => actions::run_dialog(),
        Act::OpenServices => actions::open_services(),
        Act::End(pids) => actions::end_task(&pids),
        Act::Priority(pid, class) => actions::set_priority(pid, class),
        Act::Confirm(question, then) => {
            if actions::confirm(window, &question) {
                return run(window, *then);
            }
        }
        Act::SwitchTo(pids) => actions::switch_to(pids),
        Act::Restart(pid, create_time) => actions::restart(pid, create_time),
        Act::Efficiency(pids) => actions::efficiency(&pids),
        Act::Location(path) => actions::open_location(&path),
        Act::Search(name) => actions::search_online(&name),
        Act::Properties(path) => actions::properties(window, &path),
        Act::Dump(pid, name) => actions::dump(window, pid, &name),
        Act::Service(action, name) => actions::service(action, &name, false),
        Act::Startup(machine, approved, name, enable) => {
            actions::startup(machine, approved, &name, enable, false);
        }
        // A separate elevated process, because installing closes this window.
        Act::Replace(on) => {
            if on {
                actions::elevate("--install --elevated");
            } else {
                actions::uninstall(false);
                with(|app| app.view.settings = Settings::load());
            }
        }
        Act::Topmost(on) => unsafe {
            let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
            let _ = SetWindowPos(window, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        },
        Act::Menu(items, at) => open_menu(window, items, at),
    }
    if let Some(replaced) = Some(actions::installed()) {
        with(|app| app.view.replaced = replaced);
    }
    with(|app| {
        let _ = app.control.send(Control::Refresh);
    });
}

fn open_menu(window: HWND, items: Vec<Item>, at: POINT) {
    if items.is_empty() {
        return;
    }
    if let Some((fonts, scale)) = with(|app| (app.fonts.clone(), app.scale)) {
        Flyout::open(window, fonts, items, at, scale);
    }
}

/// Only acts that change something need a refresh afterwards.
fn dispatch(window: HWND, act: Option<Act>) {
    redraw(window);
    match act {
        None | Some(Act::None) => {}
        Some(Act::Menu(items, at)) => open_menu(window, items, at),
        Some(act) => {
            run(window, act);
            redraw(window);
        }
    }
    if with(|app| app.view.animating()) == Some(true) {
        unsafe { SetTimer(Some(window), 1, 10, None) };
    }
}

fn hit_at(window: HWND, lparam: LPARAM, screen: bool) -> Hit {
    let (x, y) = point(lparam);
    let mut p = POINT { x, y };
    if screen {
        unsafe {
            let _ = ScreenToClient(window, &mut p);
        }
    }
    with(|app| app.view.hit(p.x as f32 / app.scale, p.y as f32 / app.scale)).unwrap_or_default()
}

fn set_hover(window: HWND, hit: Hit) {
    if with(|app| std::mem::replace(&mut app.view.hover, hit) != hit) == Some(true) {
        redraw(window);
    }
}

fn track_leave(window: HWND, non_client: bool) {
    let mut event = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: if non_client { TME_LEAVE | TME_NONCLIENT } else { TME_LEAVE },
        hwndTrack: window,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut event);
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let default = || unsafe { DefWindowProcW(window, message, wparam, lparam) };
    match message {
        WM_NCCALCSIZE if wparam.0 != 0 => unsafe {
            // Keep the side and bottom resize borders, drop only the caption.
            let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
            let top = params.rgrc[0].top;
            let result = default();
            params.rgrc[0].top = top;
            if IsZoomed(window).as_bool() {
                let dpi = GetDpiForWindow(window);
                params.rgrc[0].top +=
                    GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
            }
            result
        },
        WM_NCHITTEST => {
            let result = default();
            if result.0 != HTCLIENT as isize {
                return result;
            }
            let (x, y) = point(lparam);
            let mut p = POINT { x, y };
            unsafe {
                let _ = ScreenToClient(window, &mut p);
                if p.y < 6 && !IsZoomed(window).as_bool() {
                    return LRESULT(HTTOP as isize);
                }
            }
            let code = match hit_at(window, lparam, true) {
                Hit::Minimize => HTMINBUTTON,
                Hit::Maximize => HTMAXBUTTON,
                Hit::Close => HTCLOSE,
                Hit::Nothing if with(|app| (p.y as f32) < 52.0 * app.scale) == Some(true) => HTCAPTION,
                _ => HTCLIENT,
            };
            LRESULT(code as isize)
        }
        WM_NCMOUSEMOVE => {
            set_hover(window, hit_at(window, lparam, true));
            track_leave(window, true);
            default()
        }
        WM_NCLBUTTONDOWN if matches!(wparam.0 as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => LRESULT(0),
        WM_NCLBUTTONUP if matches!(wparam.0 as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => {
            let act = match wparam.0 as u32 {
                HTMINBUTTON => Act::Show(SW_MINIMIZE.0),
                HTMAXBUTTON => {
                    let zoomed = unsafe { IsZoomed(window).as_bool() };
                    Act::Show(if zoomed { SW_RESTORE.0 } else { SW_MAXIMIZE.0 })
                }
                _ => Act::Close,
            };
            set_hover(window, Hit::Nothing);
            run(window, act);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            set_hover(window, hit_at(window, lparam, false));
            if with(|app| !std::mem::replace(&mut app.tracking, true)) == Some(true) {
                track_leave(window, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE | WM_NCMOUSELEAVE => {
            with(|app| app.tracking = false);
            set_hover(window, Hit::Nothing);
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let hit = hit_at(window, lparam, false);
            let act = with(|app| {
                app.view.pressed = hit;
                // Rows and tabs react on press, buttons on release.
                match hit {
                    Hit::Row(_) if message == WM_LBUTTONDBLCLK => {
                        app.click(window, hit);
                        app.double_click()
                    }
                    Hit::Row(_) | Hit::Chevron(_) | Hit::Nav(_) | Hit::Search | Hit::Nothing | Hit::Device(_) => {
                        app.click(window, hit)
                    }
                    _ => Act::None,
                }
            });
            dispatch(window, act);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let hit = hit_at(window, lparam, false);
            let act = with(|app| {
                let pressed = std::mem::take(&mut app.view.pressed);
                match hit {
                    Hit::Hamburger | Hit::Command(_) | Hit::Header(_) | Hit::Combo(_) | Hit::Check(_)
                        if pressed == hit =>
                    {
                        app.click(window, hit)
                    }
                    _ => Act::None,
                }
            });
            dispatch(window, act);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let hit = hit_at(window, lparam, false);
            let (x, y) = point(lparam);
            let act = with(|app| {
                let at = app.screen(window, x as f32 / app.scale, y as f32 / app.scale);
                app.context_menu(hit, at)
            });
            dispatch(window, act);
            LRESULT(0)
        }
        flyout::WM_CHOSEN => {
            let act = with(|app| {
                let act = app.command(wparam.0 as u32);
                app.view.clamp_scroll();
                act
            });
            dispatch(window, act);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            Flyout::close();
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
            with(|app| {
                app.view.state_mut().scroll -= delta * 84.0;
                app.view.clamp_scroll();
            });
            redraw(window);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let key = VIRTUAL_KEY(wparam.0 as u16);
            if Flyout::is_open() {
                Flyout::close();
                if key == VK_ESCAPE {
                    return LRESULT(0);
                }
            }
            let act = with(|app| app.key(key));
            dispatch(window, act);
            LRESULT(0)
        }
        WM_CHAR => {
            let typed = char::from_u32(wparam.0 as u32);
            with(|app| {
                if !app.view.has_search() {
                    return;
                }
                match typed {
                    Some('\u{8}') => {
                        app.view.search.pop();
                    }
                    Some(c) if !c.is_control() => {
                        app.view.search.push(c);
                        app.view.searching = true;
                    }
                    _ => return,
                }
                app.view.state_mut().scroll = 0.0;
                app.view.rebuild();
            });
            redraw(window);
            LRESULT(0)
        }
        WM_SYSKEYDOWN if wparam.0 as u16 == VK_F4.0 => {
            run(window, Act::Close);
            LRESULT(0)
        }
        data::WM_SNAPSHOT => {
            with(|app| {
                let snapshot = app.snapshot.lock().unwrap().take();
                if let Some(snapshot) = snapshot {
                    app.view.receive(snapshot);
                }
            });
            if unsafe { IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() } {
                redraw(window);
                if with(|app| app.view.animating()) == Some(true) {
                    unsafe { SetTimer(Some(window), 1, 40, None) };
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if with(|app| app.view.animating()) != Some(true) {
                unsafe {
                    let _ = KillTimer(Some(window), 1);
                }
            }
            redraw(window);
            PATCH.set(true);
            LRESULT(0)
        }
        WM_PAINT => {
            with(|app| app.paint(window));
            unsafe {
                let _ = ValidateRect(Some(window), None);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            let (width, height) = point(lparam);
            let hide = with(|app| {
                let minimized = wparam.0 as u32 == SIZE_MINIMIZED;
                // Nothing is sampled while the window is minimized.
                app.resume(!minimized);
                if minimized {
                    return app.view.settings.hide_minimized;
                }
                app.view.maximized = wparam.0 as u32 == SIZE_MAXIMIZED;
                app.view.width = width as f32 / app.scale;
                app.view.height = height as f32 / app.scale;
                app.view.clamp_scroll();
                if let Some(canvas) = &app.canvas {
                    let size = D2D_SIZE_U { width: width as u32, height: height as u32 };
                    if unsafe { canvas.target.Resize(&size) }.is_err() {
                        app.canvas = None;
                    }
                }
                false
            });
            if hide == Some(true) {
                tray(window, true);
                unsafe {
                    let _ = ShowWindow(window, SW_HIDE);
                }
            }
            redraw(window);
            LRESULT(0)
        }
        WM_WAKE => {
            show(window);
            redraw(window);
            LRESULT(0)
        }
        WM_TRAY => {
            if matches!(lparam.0 as u32, WM_LBUTTONUP | WM_LBUTTONDBLCLK) {
                show(window);
                redraw(window);
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            let scale = unsafe { GetDpiForWindow(window) } as f32 / 96.0;
            info.ptMinTrackSize = POINT { x: (500.0 * scale) as i32, y: (480.0 * scale) as i32 };
            LRESULT(0)
        }
        WM_DPICHANGED => {
            with(|app| {
                app.scale = (wparam.0 & 0xFFFF) as f32 / 96.0;
                app.canvas = None;
            });
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            unsafe {
                let _ = SetWindowPos(
                    window,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) != 0;
            with(|app| app.view.active = active);
            if !active {
                Flyout::close();
            }
            redraw(window);
            default()
        }
        // Theme or accent colour may have changed.
        WM_SETTINGCHANGE => {
            theme::refresh();
            dark_frame(window);
            with(|app| app.view.recolor());
            redraw(window);
            default()
        }
        WM_DESTROY => {
            tray(window, false);
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => default(),
    }
}

/// Title bar and Mica tint follow the theme.
fn dark_frame(window: HWND) {
    let dark: i32 = !theme::light() as i32;
    unsafe {
        let _ = DwmSetWindowAttribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
    }
}

/// `hidden` starts in memory only, as the logon task does.
fn open_window(hidden: bool) -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if FindWindowW(CLASS, PCWSTR::null()).is_ok() {
            if !hidden {
                wake_instance();
            }
            return Ok(());
        }
        let elevated = admin::elevated();
        // The installed copy hands over to its elevated task, which needs no prompt.
        if !hidden && !elevated && actions::running_installed() && admin::run_task() && wake_instance() {
            return Ok(());
        }
        if elevated {
            admin::enable_debug_privilege();
        }

        theme::refresh();
        // Sampling starts first, so the window opens with its rows already there.
        let settings = Settings::load();
        let handle = Arc::new(AtomicIsize::new(0));
        let (control, receiver) = channel();
        let (ready, first) = channel();
        let snapshot = Arc::new(Mutex::new(None));
        let icon_size = (16.0 * GetDpiForSystem() as f32 / 96.0).round() as i32;
        data::spawn(handle.clone(), snapshot.clone(), receiver, ready, settings.period(), icon_size);

        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: icons::system_window_icon(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);

        // No WS_SYSMENU: the caption buttons are drawn by the view.
        let window = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            PCWSTR(system::wide(tr("Task Manager")).as_ptr()),
            WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            788,
            568,
            None,
            None,
            Some(instance),
            None,
        )?;
        let scale = GetDpiForWindow(window) as f32 / 96.0;

        dark_frame(window);
        let mica = DWMSBT_MAINWINDOW;
        if DwmSetWindowAttribute(window, DWMWA_SYSTEMBACKDROP_TYPE, &mica as *const _ as _, 4).is_err() {
            theme::no_mica();
        }
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(window, &margins);

        let mut view = View::new(settings);
        view.replaced = actions::installed();
        let app = App {
            fonts: Rc::new(Fonts::new()?),
            canvas: None,
            view,
            snapshot: snapshot.clone(),
            control,
            scale,
            tracking: false,
            timing: std::env::var("TASKRS_TIMING").ok(),
        };
        APP.with(|cell| *cell.borrow_mut() = Some(app));
        // Lets an unelevated second start show the elevated window.
        let _ = ChangeWindowMessageFilterEx(window, WM_WAKE, MSGFLT_ALLOW, None);
        handle.store(window.0 as isize, Ordering::Release);

        let after = if settings.topmost { Some(HWND_TOPMOST) } else { None };
        let _ = SetWindowPos(
            window,
            after,
            0,
            0,
            (788.0 * scale) as i32,
            (568.0 * scale) as i32,
            SWP_NOMOVE | SWP_FRAMECHANGED,
        );
        if hidden {
            // Sizing the window resumed sampling.
            with(|app| app.resume(false));
        } else if first.recv_timeout(Duration::from_millis(250)).is_ok() {
            with(|app| {
                let snapshot = app.snapshot.lock().unwrap().take();
                if let Some(snapshot) = snapshot {
                    app.view.receive(snapshot);
                }
            });
        }
        if !hidden {
            let _ = ShowWindow(window, SW_SHOWNORMAL);
        }

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        if elevated {
            net::stop();
        }
        // Graphics objects must not be released from thread local destructors,
        // by then their worker pool is gone and the process faults.
        drop(APP.with(|cell| cell.borrow_mut().take()));
        Ok(())
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let elevated = args.iter().any(|a| a == "--elevated");
    let arg = |i: usize| args.get(i).map_or("", String::as_str);
    match arg(0) {
        "--kill" => actions::kill_list(arg(1)),
        "--service" => actions::service(arg(1), arg(2), elevated),
        "--startup" => actions::startup(arg(1) == "1", arg(3), arg(4), arg(2) == "1", elevated),
        "--install" => actions::install(elevated),
        "--uninstall" => actions::uninstall(elevated),
        "--background" => return open_window(true),
        // As a debugger of taskmgr.exe the original command line follows; ignore it.
        _ => return open_window(false),
    }
    Ok(())
}
