//! System tray icon, right-click menu and Windows notifications (shown via
//! the tray icon's balloon, which Windows 10/11 displays as a toast).
//!
//! Runs on its own thread with a hidden window and message loop, so it keeps
//! working while the main window is hidden.

#![allow(non_snake_case, clippy::upper_case_acronyms)]

use crate::disk::Health;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};

type HWND = *mut c_void;
type HICON = *mut c_void;
type WndProc = unsafe extern "system" fn(HWND, u32, usize, isize) -> isize;

#[repr(C)]
struct WNDCLASSEXW {
    cbSize: u32,
    style: u32,
    lpfnWndProc: WndProc,
    cbClsExtra: i32,
    cbWndExtra: i32,
    hInstance: *mut c_void,
    hIcon: *mut c_void,
    hCursor: *mut c_void,
    hbrBackground: *mut c_void,
    lpszMenuName: *const u16,
    lpszClassName: *const u16,
    hIconSm: *mut c_void,
}

#[repr(C)]
struct NOTIFYICONDATAW {
    cbSize: u32,
    hWnd: HWND,
    uID: u32,
    uFlags: u32,
    uCallbackMessage: u32,
    hIcon: HICON,
    szTip: [u16; 128],
    dwState: u32,
    dwStateMask: u32,
    szInfo: [u16; 256],
    uVersion: u32,
    szInfoTitle: [u16; 64],
    dwInfoFlags: u32,
    guidItem: [u8; 16],
    hBalloonIcon: HICON,
}

#[repr(C)]
#[derive(Default)]
struct POINT {
    x: i32,
    y: i32,
}

#[repr(C)]
struct MSG {
    hwnd: HWND,
    message: u32,
    wParam: usize,
    lParam: isize,
    time: u32,
    pt: POINT,
    lPrivate: u32,
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(wc: *const WNDCLASSEXW) -> u16;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: HWND,
        menu: *mut c_void,
        inst: *mut c_void,
        param: *mut c_void,
    ) -> HWND;
    fn DefWindowProcW(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize;
    fn GetMessageW(msg: *mut MSG, hwnd: HWND, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const MSG) -> i32;
    fn DispatchMessageW(msg: *const MSG) -> isize;
    fn PostMessageW(hwnd: HWND, msg: u32, w: usize, l: isize) -> i32;
    fn CreatePopupMenu() -> *mut c_void;
    fn AppendMenuW(menu: *mut c_void, flags: u32, id: usize, text: *const u16) -> i32;
    fn TrackPopupMenu(menu: *mut c_void, flags: u32, x: i32, y: i32, r: i32, hwnd: HWND, rect: *const c_void) -> i32;
    fn DestroyMenu(menu: *mut c_void) -> i32;
    fn GetCursorPos(p: *mut POINT) -> i32;
    fn SetForegroundWindow(hwnd: HWND) -> i32;
    fn CreateIcon(inst: *mut c_void, w: i32, h: i32, planes: u8, bpp: u8, and: *const u8, xor: *const u8) -> HICON;
    fn RegisterWindowMessageW(name: *const u16) -> u32;
    fn FindWindowW(class: *const u16, title: *const u16) -> HWND;
    fn DestroyIcon(icon: HICON) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn CreateMutexW(attrs: *mut c_void, initial: i32, name: *const u16) -> *mut c_void;
    fn GetLastError() -> u32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(msg: u32, data: *mut NOTIFYICONDATAW) -> i32;
}

const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIF_MESSAGE: u32 = 0x01;
const NIF_ICON: u32 = 0x02;
const NIF_TIP: u32 = 0x04;
const NIF_INFO: u32 = 0x10;
const NIIF_USER: u32 = 0x04;
const NIIF_NOSOUND: u32 = 0x10;
const NIIF_LARGE_ICON: u32 = 0x20;

const WM_APP: u32 = 0x8000;
const WM_TRAY: u32 = WM_APP + 1;
const WM_CMD: u32 = WM_APP + 2;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_CONTEXTMENU: u32 = 0x007B;

const MF_STRING: u32 = 0x0000;
const MF_GRAYED: u32 = 0x0001;
const MF_SEPARATOR: u32 = 0x0800;
const TPM_RIGHTBUTTON: u32 = 0x0002;
const TPM_RETURNCMD: u32 = 0x0100;

/// What the user picked in the tray.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    Refresh,
    TogglePause,
    Exit,
}

/// Commands sent to the tray thread.
#[derive(Clone, Debug)]
pub enum TrayCmd {
    /// Show or remove the icon.
    SetVisible(bool),
    /// Worst health (for the dot colour), tooltip, and whether notifications are paused.
    SetStatus {
        health: Health,
        tip: String,
        paused: bool,
    },
    Notify {
        title: String,
        body: String,
        sound: bool,
    },
    /// A temperature to draw on the icon instead of the drive dot (value in
    /// the user's unit, level 0 normal / 1 warning / 2 critical), and a CPU /
    /// GPU line for the tooltip.
    SetSensor {
        value: Option<(i32, u8)>,
        tip: String,
    },
}

#[derive(Clone)]
pub struct TrayHandle {
    hwnd: isize,
    queue: Arc<Mutex<VecDeque<TrayCmd>>>,
}

impl TrayHandle {
    pub fn send(&self, cmd: TrayCmd) {
        if let Ok(mut q) = self.queue.lock() {
            q.push_back(cmd);
        }
        unsafe {
            PostMessageW(self.hwnd as HWND, WM_CMD, 0, 0);
        }
    }
}

struct State {
    hwnd: HWND,
    queue: Arc<Mutex<VecDeque<TrayCmd>>>,
    on_event: Arc<dyn Fn(TrayEvent) + Send + Sync>,
    taskbar_created: u32,
    show_request: u32,
    visible: bool,
    added: bool,
    health: Health,
    tip: String,
    paused: bool,
    icons: [HICON; 4],
    plain_icon: HICON,
    sensor_value: Option<(i32, u8)>,
    sensor_icon: HICON,
    sensor_tip: String,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn copy_into(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

const TRAY_RGBA: &[u8] = include_bytes!("../assets/tray_32.rgba");

/// Build a 32x32 icon from the logo, with an optional status dot.
fn make_icon(dot: Option<(u8, u8, u8)>) -> HICON {
    let size = 32usize;
    let mut px = TRAY_RGBA.to_vec();
    if let Some((r, g, b)) = dot {
        let (cx, cy, rad) = (24.5f32, 24.5f32, 6.5f32);
        for y in 0..size {
            for x in 0..size {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                let i = (y * size + x) * 4;
                if d <= rad + 1.6 {
                    // dark ring for contrast, then the coloured dot
                    let (cr, cg, cb) = if d <= rad { (r, g, b) } else { (0x11, 0x14, 0x1A) };
                    let edge = (rad + 1.6 - d).clamp(0.0, 1.0);
                    let a = (edge * 255.0) as u16;
                    let blend = |dst: u8, src: u8| ((src as u16 * a + dst as u16 * (255 - a)) / 255) as u8;
                    px[i] = blend(px[i], cr);
                    px[i + 1] = blend(px[i + 1], cg);
                    px[i + 2] = blend(px[i + 2], cb);
                    px[i + 3] = px[i + 3].max(a as u8);
                }
            }
        }
    }
    // RGBA -> BGRA for a 32-bit icon (straight alpha); AND mask unused.
    let mut bgra = Vec::with_capacity(px.len());
    for c in px.chunks(4) {
        bgra.extend_from_slice(&[c[2], c[1], c[0], c[3]]);
    }
    let and = vec![0u8; size * size / 8];
    unsafe { CreateIcon(null_mut(), size as i32, size as i32, 1, 32, and.as_ptr(), bgra.as_ptr()) }
}

/// 3x5 digits, one row per byte (bit 2 = left column).
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b011, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

/// A 32x32 icon showing a temperature as large digits on a dark tile:
/// white when normal, yellow at the warning limit, red at critical.
fn make_temp_icon(value: i32, level: u8) -> HICON {
    let size = 32usize;
    let mut px = vec![0u8; size * size * 4];
    // Rounded dark tile.
    let r = 6.0f32;
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let cx = fx.clamp(r, size as f32 - r);
            let cy = fy.clamp(r, size as f32 - r);
            let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let a = (r + 0.5 - d).clamp(0.0, 1.0);
            let i = (y * size + x) * 4;
            px[i] = 0x14;
            px[i + 1] = 0x1A;
            px[i + 2] = 0x26;
            px[i + 3] = (a * 255.0) as u8;
        }
    }
    let (cr, cg, cb) = match level {
        2 => (0xF8, 0x71, 0x71),
        1 => (0xFB, 0xBF, 0x24),
        _ => (0xFF, 0xFF, 0xFF),
    };
    let text = value.clamp(-99, 999).abs().to_string();
    let n = text.len();
    // Digit cell size: 4x4 pixels for two digits, 3x3 for three.
    let scale = if n <= 2 { 4 } else { 3 };
    let gap = if n <= 2 { 2 } else { 1 };
    let w = n * 3 * scale + (n - 1) * gap;
    let h = 5 * scale;
    let x0 = (size - w) / 2;
    let y0 = (size - h) / 2;
    for (k, ch) in text.bytes().enumerate() {
        let g = DIGITS[(ch - b'0') as usize];
        let gx = x0 + k * (3 * scale + gap);
        for (row, bits) in g.iter().enumerate() {
            for col in 0..3 {
                if bits & (0b100 >> col) == 0 {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        let x = gx + col * scale + dx;
                        let y = y0 + row * scale + dy;
                        if x < size && y < size {
                            let i = (y * size + x) * 4;
                            px[i] = cr;
                            px[i + 1] = cg;
                            px[i + 2] = cb;
                            px[i + 3] = 255;
                        }
                    }
                }
            }
        }
    }
    let mut bgra = Vec::with_capacity(px.len());
    for c in px.chunks(4) {
        bgra.extend_from_slice(&[c[2], c[1], c[0], c[3]]);
    }
    let and = vec![0u8; size * size / 8];
    unsafe { CreateIcon(null_mut(), size as i32, size as i32, 1, 32, and.as_ptr(), bgra.as_ptr()) }
}

fn icon_index(h: Health) -> usize {
    match h {
        Health::Good => 0,
        Health::Caution => 1,
        Health::Bad => 2,
        Health::Unknown => 3,
    }
}

fn base_nid(s: &State) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: s.hwnd,
        uID: 1,
        uFlags: 0,
        uCallbackMessage: WM_TRAY,
        hIcon: null_mut(),
        szTip: [0; 128],
        dwState: 0,
        dwStateMask: 0,
        szInfo: [0; 256],
        uVersion: 0,
        szInfoTitle: [0; 64],
        dwInfoFlags: 0,
        guidItem: [0; 16],
        hBalloonIcon: null_mut(),
    }
}

fn apply_icon(s: &mut State) {
    if !s.visible {
        if s.added {
            let mut nid = base_nid(s);
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &mut nid);
            }
            s.added = false;
        }
        return;
    }
    let mut nid = base_nid(s);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.hIcon = if s.sensor_icon.is_null() {
        s.icons[icon_index(s.health)]
    } else {
        s.sensor_icon
    };
    if s.sensor_tip.is_empty() {
        copy_into(&mut nid.szTip, &s.tip);
    } else {
        copy_into(&mut nid.szTip, &format!("{}\n{}", s.tip, s.sensor_tip));
    }
    let ok = unsafe { Shell_NotifyIconW(if s.added { NIM_MODIFY } else { NIM_ADD }, &mut nid) };
    if ok != 0 {
        s.added = true;
    } else if s.added {
        // Explorer may have restarted: add it again.
        s.added = unsafe { Shell_NotifyIconW(NIM_ADD, &mut nid) } != 0;
    }
}

fn notify(s: &mut State, title: &str, body: &str, sound: bool) {
    if !s.added {
        // Notifications need the icon; show it while notifications are on.
        let was = s.visible;
        s.visible = true;
        apply_icon(s);
        s.visible = was || s.added;
    }
    let mut nid = base_nid(s);
    nid.uFlags = NIF_INFO;
    copy_into(&mut nid.szInfoTitle, title);
    copy_into(&mut nid.szInfo, body);
    nid.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON | if sound { 0 } else { NIIF_NOSOUND };
    nid.hBalloonIcon = s.plain_icon;
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &mut nid);
    }
}

/// Runs a modal menu loop, so it must be called with no STATE borrow held.
fn show_menu(hwnd: HWND, tip: &str, paused: bool) -> Option<TrayEvent> {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return None;
        }
        let title = wide("Flash Health");
        let status = wide(&tip.replace("Flash Health – ", ""));
        let open = wide("Open");
        let refresh = wide("Refresh now");
        let pause = wide(if paused {
            "Resume notifications"
        } else {
            "Pause notifications for 1 hour"
        });
        let exit = wide("Exit");
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 100, title.as_ptr());
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 101, status.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, 1, open.as_ptr());
        AppendMenuW(menu, MF_STRING, 2, refresh.as_ptr());
        AppendMenuW(menu, MF_STRING, 3, pause.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, 4, exit.as_ptr());
        let mut pt = POINT::default();
        GetCursorPos(&mut pt);
        // Required so the menu closes when clicking elsewhere.
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, null());
        DestroyMenu(menu);
        match cmd {
            1 => Some(TrayEvent::Open),
            2 => Some(TrayEvent::Refresh),
            3 => Some(TrayEvent::TogglePause),
            4 => Some(TrayEvent::Exit),
            _ => None,
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
    let mut event: Option<(TrayEvent, Arc<dyn Fn(TrayEvent) + Send + Sync>)> = None;
    let mut menu_request: Option<(HWND, String, bool, Arc<dyn Fn(TrayEvent) + Send + Sync>)> = None;
    let handled = STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(s) = guard.as_mut() else { return false };
        if msg == WM_CMD {
            let cmds: Vec<TrayCmd> = s.queue.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default();
            for c in cmds {
                match c {
                    TrayCmd::SetVisible(v) => {
                        s.visible = v;
                        apply_icon(s);
                    }
                    TrayCmd::SetStatus { health, tip, paused } => {
                        s.health = health;
                        s.tip = tip;
                        s.paused = paused;
                        if s.visible {
                            apply_icon(s);
                        }
                    }
                    TrayCmd::Notify { title, body, sound } => notify(s, &title, &body, sound),
                    TrayCmd::SetSensor { value, tip } => {
                        if value != s.sensor_value {
                            let old = s.sensor_icon;
                            s.sensor_icon = match value {
                                Some((v, lv)) => make_temp_icon(v, lv),
                                None => null_mut(),
                            };
                            s.sensor_value = value;
                            if s.visible {
                                apply_icon(s);
                            }
                            if !old.is_null() {
                                unsafe {
                                    DestroyIcon(old);
                                }
                            }
                        }
                        if tip != s.sensor_tip {
                            s.sensor_tip = tip;
                            if s.visible {
                                apply_icon(s);
                            }
                        }
                    }
                }
            }
            return true;
        }
        if msg == WM_TRAY {
            let kind = (l as u32) & 0xFFFF;
            if kind == WM_LBUTTONUP {
                event = Some((TrayEvent::Open, s.on_event.clone()));
            } else if kind == WM_RBUTTONUP || kind == WM_CONTEXTMENU {
                menu_request = Some((s.hwnd, s.tip.clone(), s.paused, s.on_event.clone()));
            }
            return true;
        }
        if msg == s.show_request && s.show_request != 0 {
            // A second copy of Flash Health asked us to show the window.
            event = Some((TrayEvent::Open, s.on_event.clone()));
            return true;
        }
        if msg == s.taskbar_created && s.taskbar_created != 0 {
            s.added = false;
            if s.visible {
                apply_icon(s);
            }
            return true;
        }
        false
    });
    // Menu and callbacks run outside the RefCell borrow.
    if let Some((h, tip, paused, f)) = menu_request {
        if let Some(e) = show_menu(h, &tip, paused) {
            event = Some((e, f));
        }
    }
    if let Some((e, f)) = event {
        if e == TrayEvent::Exit {
            STATE.with(|cell| {
                if let Some(s) = cell.borrow_mut().as_mut() {
                    s.visible = false;
                    apply_icon(s);
                }
            });
        }
        f(e);
    }
    if handled {
        0
    } else {
        DefWindowProcW(hwnd, msg, w, l)
    }
}

/// Start the tray thread. `on_event` runs on the tray thread.
pub fn start(on_event: Arc<dyn Fn(TrayEvent) + Send + Sync>) -> Option<TrayHandle> {
    let queue: Arc<Mutex<VecDeque<TrayCmd>>> = Arc::new(Mutex::new(VecDeque::new()));
    let q2 = queue.clone();
    let (tx, rx) = std::sync::mpsc::channel::<isize>();
    std::thread::spawn(move || unsafe {
        let inst = GetModuleHandleW(null());
        let class = wide("FlashHealthTrayWindow");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: wnd_proc,
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: inst,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);
        let title = wide("FlashHealthTray");
        // A hidden top-level window (not message-only, so it hears TaskbarCreated).
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            inst,
            null_mut(),
        );
        if hwnd.is_null() {
            let _ = tx.send(0);
            return;
        }
        let taskbar_created = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        let show_request = RegisterWindowMessageW(wide(SHOW_MESSAGE).as_ptr());
        let colours = [
            Some((0x22, 0xC5, 0x5E)),
            Some((0xF5, 0x9E, 0x0B)),
            Some((0xEF, 0x44, 0x44)),
            None,
        ];
        let icons = [
            make_icon(colours[0]),
            make_icon(colours[1]),
            make_icon(colours[2]),
            make_icon(colours[3]),
        ];
        STATE.with(|cell| {
            *cell.borrow_mut() = Some(State {
                hwnd,
                queue: q2,
                on_event,
                taskbar_created,
                show_request,
                visible: false,
                added: false,
                health: Health::Unknown,
                tip: "Flash Health".into(),
                paused: false,
                icons,
                plain_icon: icons[3],
                sensor_value: None,
                sensor_icon: null_mut(),
                sensor_tip: String::new(),
            });
        });
        let _ = tx.send(hwnd as isize);
        let mut msg = MSG {
            hwnd: null_mut(),
            message: 0,
            wParam: 0,
            lParam: 0,
            time: 0,
            pt: POINT::default(),
            lPrivate: 0,
        };
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
    let hwnd = rx.recv().ok()?;
    if hwnd == 0 {
        return None;
    }
    Some(TrayHandle { hwnd, queue })
}

const SHOW_MESSAGE: &str = "FlashHealthShowWindow";

/// True if another copy of Flash Health is already running. Keeps a named
/// mutex open for the life of this process.
pub fn already_running() -> bool {
    const ERROR_ALREADY_EXISTS: u32 = 183;
    unsafe {
        let name = wide("Local\\FlashHealthSingleInstance");
        let h = CreateMutexW(null_mut(), 0, name.as_ptr());
        !h.is_null() && GetLastError() == ERROR_ALREADY_EXISTS
    }
}

/// Ask the running copy to show its window. Returns false if it has no tray
/// window to talk to.
pub fn signal_existing_instance() -> bool {
    unsafe {
        let class = wide("FlashHealthTrayWindow");
        let hwnd = FindWindowW(class.as_ptr(), null());
        if hwnd.is_null() {
            return false;
        }
        let msg = RegisterWindowMessageW(wide(SHOW_MESSAGE).as_ptr());
        PostMessageW(hwnd, msg, 0, 0) != 0
    }
}
