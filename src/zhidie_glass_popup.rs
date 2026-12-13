//! Frosted popups for the customer tray: the right-click menu and short
//! notices. Native menus and Windows toasts can't take the app's glass look,
//! so these windows draw themselves: shapes with tiny-skia, text with
//! DrawThemeTextEx, which keeps the alpha DWM needs. Windows 11 adds the
//! system acrylic behind the frost; older systems show the frost unblurred.
use hbb_common::log;
use std::{
    cell::RefCell,
    mem::{size_of, transmute, zeroed},
    ops::Range,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicIsize, Ordering},
        Once,
    },
};
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Paint, Path, PathBuilder, Pixmap, Point, Rect,
    Shader, SpreadMode, Stroke, Transform,
};
use winapi::{
    shared::{
        minwindef::{LOWORD, LPARAM, LRESULT, UINT, WPARAM},
        windef::{HDC, HFONT, HMONITOR, HWND, POINT, RECT, SIZE},
    },
    um::{
        dwmapi::{DwmExtendFrameIntoClientArea, DwmSetWindowAttribute},
        libloaderapi::{FreeLibrary, GetModuleHandleW, GetProcAddress, LoadLibraryW},
        shellscalingapi::{MDT_EFFECTIVE_DPI, MONITOR_DPI_TYPE},
        uxtheme::{
            BeginBufferedPaint, BufferedPaintInit, BufferedPaintUnInit, CloseThemeData,
            DrawThemeTextEx, EndBufferedPaint, GetBufferedPaintBits, OpenThemeData,
            BPBF_TOPDOWNDIB, BPPF_ERASE, BP_PAINTPARAMS, DTTOPTS, DTT_COMPOSITED, DTT_TEXTCOLOR,
            HTHEME, MARGINS,
        },
        wingdi::{
            CreateFontW, DeleteObject, GetDeviceCaps, GetTextExtentPoint32W, SelectObject,
            CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, FW_NORMAL, FW_SEMIBOLD,
            LOGPIXELSX, OUT_DEFAULT_PRECIS, RGBQUAD,
        },
        winnt::HRESULT,
        winuser::*,
    },
};

pub const DOT_ON: u32 = 0x3BAE7E;
pub const DOT_OFF: u32 = 0xB9C5C2;
pub const DOT_WAIT: u32 = 0xE8890C;
pub const DOT_ERROR: u32 = 0xC94D60;
// Segoe MDL2 Assets glyphs; the font ships with Windows 10 and 11.
pub const ICON_OPEN: char = '\u{E8A7}';
pub const ICON_REFRESH: char = '\u{E72C}';
pub const ICON_POWER: char = '\u{E7E8}';
const ICON_CHECK: char = '\u{E73E}';
const ICON_CLOSE: char = '\u{E711}';

const INK: u32 = 0x13243F;
const MUTED: u32 = 0x5D7470;
const TEAL: u32 = 0x1D6F7C;
const DANGER: u32 = 0xC94D60;
const MENU_WIDTH: f32 = 264.0;
const ROW_HEIGHT: f32 = 34.0;
const NOTICE_WIDTH: f32 = 320.0;
const PAD: f32 = 6.0;
// Matches the corners DWM gives the window on Windows 11.
const RADIUS: f32 = 8.0;
const NOTICE_MS: UINT = 3500;

// Windows 11 DWM attributes, newer than winapi.
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
const DWMWCP_ROUND: i32 = 2;
const DWMSBT_TRANSIENTWINDOW: i32 = 3;

#[derive(Default, Clone, Copy, PartialEq)]
enum Kind {
    #[default]
    Row,
    Header,
    Separator,
}

#[derive(Default)]
pub struct Entry {
    text: String,
    trailing: String,
    icon: Option<char>,
    dot: Option<u32>,
    muted: bool,
    danger: bool,
    enabled: bool,
    kind: Kind,
}

impl Entry {
    pub fn item(icon: char, text: &str) -> Self {
        Self {
            icon: Some(icon),
            text: text.to_owned(),
            enabled: true,
            ..Default::default()
        }
    }

    pub fn dot(color: u32, text: &str) -> Self {
        Self {
            dot: Some(color),
            text: text.to_owned(),
            ..Default::default()
        }
    }

    pub fn header(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            kind: Kind::Header,
            ..Default::default()
        }
    }

    pub fn separator() -> Self {
        Self {
            kind: Kind::Separator,
            ..Default::default()
        }
    }

    pub fn trailing(mut self, text: &str) -> Self {
        self.trailing = text.to_owned();
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn muted(mut self) -> Self {
        self.muted = true;
        self
    }

    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    fn height(&self) -> f32 {
        match self.kind {
            Kind::Row => ROW_HEIGHT,
            Kind::Header => 26.0,
            Kind::Separator => 11.0,
        }
    }

    fn is_address(&self) -> bool {
        self.enabled && self.dot.is_some()
    }
}

struct Menu {
    hwnd: HWND,
    entries: Vec<Entry>,
    addresses: Range<usize>,
    hover: Option<usize>,
    tracking: bool,
    pick: Option<Box<dyn FnOnce(usize)>>,
    scale: f32,
    acrylic: bool,
}

impl Menu {
    // Keep the original indices: the tray's action list includes off-screen IPs.
    fn visible_entries(&self) -> impl Iterator<Item = (usize, &Entry)> {
        self.entries.iter().enumerate().filter(move |(i, entry)| {
            !entry.is_address() || self.addresses.contains(i)
        })
    }

    fn scroll(&mut self, delta: i16) {
        let range = &mut self.addresses;
        if delta < 0 && self.entries.get(range.end).is_some_and(Entry::is_address) {
            range.start += 1;
            range.end += 1;
        } else if delta > 0 && range.start > 0 && self.entries[range.start - 1].is_address() {
            range.start -= 1;
            range.end -= 1;
        } else {
            return;
        }
        self.hover = None;
    }
}

fn menu_layout(entries: &mut [Entry], scale: f32, max_height: i32) -> (f32, i32, Range<usize>) {
    let mut fixed = PAD * 2.0;
    let mut addresses = 0..0;
    for (i, entry) in entries.iter().enumerate() {
        if entry.is_address() {
            if addresses.is_empty() {
                addresses.start = i;
            }
            addresses.end = i + 1;
        } else {
            fixed += entry.height();
        }
    }
    let min_height = fixed + ROW_HEIGHT * addresses.len().min(1) as f32;
    let scale = scale.min(max_height as f32 / min_height);
    let capacity = (((max_height as f32 / scale - fixed) / ROW_HEIGHT) as usize).max(1);
    if addresses.len() > capacity {
        addresses.end = addresses.start + capacity;
        if let Some(header) = entries.iter_mut().find(|e| e.kind == Kind::Header) {
            header.text = "虚拟局域网 · 滚轮浏览，点击复制 IP".to_owned();
        }
    }
    let height = (fixed + ROW_HEIGHT * addresses.len() as f32) * scale;
    (scale, height as i32, addresses)
}

thread_local! {
    static MENU: RefCell<Option<Menu>> = RefCell::new(None);
    static NOTICE_STATE: RefCell<Option<Notice>> = RefCell::new(None);
}

/// Shows the menu at the cursor. `pick` gets the index of the chosen entry;
/// it is not called when the menu is dismissed. Runs on the caller's thread,
/// which must pump messages.
pub fn show_menu(mut entries: Vec<Entry>, pick: impl FnOnce(usize) + 'static) {
    close_menu();
    unsafe {
        static REGISTER: Once = Once::new();
        REGISTER.call_once(|| register("ZhidieGlassMenu", menu_proc));
        let class = crate::platform::wide_string("ZhidieGlassMenu");
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null_mut(),
        );
        if hwnd.is_null() {
            log::error!("zhidie tray: failed to create the menu window");
            return;
        }
        BufferedPaintInit();
        let acrylic = apply_glass(hwnd);
        let mut cursor = POINT { x: 0, y: 0 };
        GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = zeroed();
        info.cbSize = size_of::<MONITORINFO>() as _;
        if GetMonitorInfoW(monitor, &mut info) == 0
            && SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut info.rcWork as *mut RECT as _, 0) == 0
        {
            info.rcWork.right = GetSystemMetrics(SM_CXSCREEN);
            info.rcWork.bottom = GetSystemMetrics(SM_CYSCREEN);
        }
        let work = info.rcWork;
        let (scale, height, addresses) = menu_layout(
            &mut entries, screen_scale(monitor), (work.bottom - work.top).max(1),
        );
        let width = (MENU_WIDTH * scale) as i32;
        let (x, y) = place_at_cursor(cursor, work, width, height);
        MENU.with(|menu| {
            *menu.borrow_mut() = Some(Menu {
                hwnd,
                entries,
                addresses,
                hover: None,
                tracking: false,
                pick: Some(Box::new(pick)),
                scale,
                acrylic,
            })
        });
        SetWindowPos(hwnd, HWND_TOPMOST, x, y, width, height, SWP_SHOWWINDOW);
        SetForegroundWindow(hwnd);
    }
}

fn close_menu() {
    if let Some(hwnd) = MENU.with(|menu| menu.borrow().as_ref().map(|menu| menu.hwnd)) {
        unsafe { DestroyWindow(hwnd) };
    }
}

unsafe extern "system" fn menu_proc(hwnd: HWND, msg: UINT, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            paint_menu(hwnd);
            return 0;
        }
        WM_MOUSEMOVE => {
            let y = ((lp >> 16) & 0xFFFF) as i16 as f32;
            let changed = MENU.with(|menu| {
                let mut menu = menu.borrow_mut();
                let Some(menu) = menu.as_mut() else {
                    return false;
                };
                if !menu.tracking {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as _,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    menu.tracking = TrackMouseEvent(&mut track) != 0;
                }
                let hover = hit(menu, y);
                let changed = hover != menu.hover;
                menu.hover = hover;
                changed
            });
            if changed {
                InvalidateRect(hwnd, null(), 0);
            }
            return 0;
        }
        WM_MOUSELEAVE => {
            MENU.with(|menu| {
                if let Some(menu) = menu.borrow_mut().as_mut() {
                    menu.hover = None;
                    menu.tracking = false;
                }
            });
            InvalidateRect(hwnd, null(), 0);
            return 0;
        }
        WM_MOUSEWHEEL => {
            MENU.with(|menu| {
                if let Some(menu) = menu.borrow_mut().as_mut() {
                    menu.scroll((wp >> 16) as i16);
                }
            });
            InvalidateRect(hwnd, null(), 0);
            return 0;
        }
        WM_LBUTTONUP => {
            let y = ((lp >> 16) & 0xFFFF) as i16 as f32;
            let picked = MENU.with(|menu| {
                let mut menu = menu.borrow_mut();
                let menu = menu.as_mut()?;
                let index = hit(menu, y)?;
                Some((index, menu.pick.take()?))
            });
            if let Some((index, pick)) = picked {
                DestroyWindow(hwnd);
                pick(index);
            }
            return 0;
        }
        WM_KEYDOWN if wp as i32 == VK_ESCAPE => {
            DestroyWindow(hwnd);
            return 0;
        }
        // Close once focus moves elsewhere, like a native menu.
        WM_ACTIVATE if LOWORD(wp as u32) == WA_INACTIVE => {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
            return 0;
        }
        WM_DESTROY => {
            MENU.with(|menu| {
                let mut menu = menu.borrow_mut();
                if menu.as_ref().map_or(false, |menu| menu.hwnd == hwnd) {
                    *menu = None;
                }
            });
            BufferedPaintUnInit();
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

// The enabled row under `y`, if any.
fn hit(menu: &Menu, y: f32) -> Option<usize> {
    let mut top = PAD * menu.scale;
    for (index, entry) in menu.visible_entries() {
        let bottom = top + entry.height() * menu.scale;
        if y >= top && y < bottom {
            return (entry.kind == Kind::Row && entry.enabled).then_some(index);
        }
        top = bottom;
    }
    None
}

unsafe fn paint_menu(hwnd: HWND) {
    MENU.with(|menu| {
        let menu = menu.borrow();
        let Some(menu) = menu.as_ref() else {
            present(hwnd, None, |_, _| {});
            return;
        };
        let s = menu.scale;
        let (width, height) = client_size(hwnd);
        let Some(mut pix) = Pixmap::new(width as u32, height as u32) else {
            present(hwnd, None, |_, _| {});
            return;
        };
        frost(&mut pix, s, menu.acrylic);
        let w = width as f32;
        let mut top = PAD * s;
        for (index, entry) in menu.visible_entries() {
            let h = entry.height() * s;
            match entry.kind {
                Kind::Separator => {
                    if let Some(rect) = Rect::from_xywh((PAD + 8.0) * s, top + h / 2.0, w - (PAD + 8.0) * 2.0 * s, s.max(1.0)) {
                        fill(&mut pix, &PathBuilder::from_rect(rect), solid(rgba(INK, 0.08)));
                    }
                }
                Kind::Row => {
                    if menu.hover == Some(index) {
                        if let Some(path) = rounded(PAD * s, top, w - PAD * 2.0 * s, h, 6.0 * s) {
                            fill(&mut pix, &path, solid(rgba(0xFFFFFF, 0.72)));
                            stroke(&mut pix, &path, solid(rgba(0xFFFFFF, 0.95)), s);
                        }
                    }
                    if let Some(color) = entry.dot {
                        let (cx, cy) = ((PAD + 21.0) * s, top + h / 2.0);
                        if color == DOT_ON {
                            if let Some(halo) = PathBuilder::from_circle(cx, cy, 6.5 * s) {
                                fill(&mut pix, &halo, solid(rgba(color, 0.14)));
                            }
                        }
                        if let Some(dot) = PathBuilder::from_circle(cx, cy, 3.5 * s) {
                            fill(&mut pix, &dot, solid(rgba(color, 1.0)));
                        }
                    }
                }
                Kind::Header => {}
            }
            top += h;
        }
        present(hwnd, Some(&pix), |hdc, theme| {
            let fonts = Fonts::new(s);
            let mut top = PAD * s;
            for (_, entry) in menu.visible_entries() {
                let h = entry.height() * s;
                let row = |left: f32, right: f32| RECT {
                    left: left as i32,
                    top: top as i32,
                    right: right as i32,
                    bottom: (top + h) as i32,
                };
                let right = w - (PAD + 12.0) * s;
                match entry.kind {
                    Kind::Row => {
                        let color = if entry.danger {
                            DANGER
                        } else if entry.muted || !entry.enabled {
                            MUTED
                        } else {
                            INK
                        };
                        if let Some(icon) = entry.icon {
                            let glyph = row((PAD + 10.0) * s, (PAD + 32.0) * s);
                            draw_text(hdc, theme, fonts.icon, &icon.to_string(),
                                if entry.danger { DANGER } else { TEAL }, glyph, DT_CENTER);
                        }
                        let trailing = text_width(hdc, fonts.small, &entry.trailing);
                        if trailing > 0 {
                            draw_text(hdc, theme, fonts.small, &entry.trailing, MUTED,
                                row(right - trailing as f32, right), DT_RIGHT);
                        }
                        let gap = if trailing > 0 { trailing as f32 + 10.0 * s } else { 0.0 };
                        draw_text(hdc, theme, fonts.text, &entry.text, color,
                            row((PAD + 40.0) * s, right - gap), 0);
                    }
                    Kind::Header => {
                        draw_text(hdc, theme, fonts.small, &entry.text, MUTED,
                            row((PAD + 12.0) * s, right), 0);
                    }
                    Kind::Separator => {}
                }
                top += h;
            }
        });
    });
}

#[derive(Clone, Copy)]
pub enum Badge {
    Brand,
    Success,
    Error,
}

struct Notice {
    badge: Badge,
    title: String,
    text: String,
    scale: f32,
    acrylic: bool,
    on_click: Option<Box<dyn FnOnce() + Send>>,
}

static NOTICE: AtomicIsize = AtomicIsize::new(0);

/// A short glass notice above the taskbar's corner, replacing any earlier one.
pub fn show_notice(badge: Badge, title: &str, text: &str) {
    let (title, text) = (title.to_owned(), text.to_owned());
    std::thread::spawn(move || unsafe { run_notice(badge, title, text, None) });
}

/// Like [show_notice]; a click on the notice closes it and runs `on_click`.
pub fn show_notice_on_click(
    badge: Badge,
    title: &str,
    text: &str,
    on_click: impl FnOnce() + Send + 'static,
) {
    let (title, text) = (title.to_owned(), text.to_owned());
    let on_click: Box<dyn FnOnce() + Send> = Box::new(on_click);
    std::thread::spawn(move || unsafe { run_notice(badge, title, text, Some(on_click)) });
}

unsafe fn run_notice(
    badge: Badge,
    title: String,
    text: String,
    on_click: Option<Box<dyn FnOnce() + Send>>,
) {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| register("ZhidieGlassNotice", notice_proc));
    let previous = NOTICE.swap(0, Ordering::AcqRel);
    if previous != 0 {
        PostMessageW(previous as HWND, WM_CLOSE, 0, 0);
    }
    let class = crate::platform::wide_string("ZhidieGlassNotice");
    let hwnd = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        class.as_ptr(),
        null(),
        WS_POPUP,
        0,
        0,
        1,
        1,
        null_mut(),
        null_mut(),
        GetModuleHandleW(null()),
        null_mut(),
    );
    if hwnd.is_null() {
        log::error!("zhidie tray: failed to create the notice window");
        return;
    }
    BufferedPaintInit();
    let acrylic = apply_glass(hwnd);
    let mut work: RECT = zeroed();
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as _, 0);
    let scale = screen_scale(MonitorFromRect(&work, MONITOR_DEFAULTTOPRIMARY));
    let height = if text.is_empty() { 56.0 } else { 72.0 };
    let (width, height) = ((NOTICE_WIDTH * scale) as i32, (height * scale) as i32);
    let margin = (16.0 * scale) as i32;
    NOTICE_STATE.with(|notice| {
        *notice.borrow_mut() = Some(Notice {
            badge,
            title,
            text,
            scale,
            acrylic,
            on_click,
        })
    });
    NOTICE.store(hwnd as isize, Ordering::Release);
    SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        work.right - width - margin,
        work.bottom - height - margin,
        width,
        height,
        SWP_SHOWWINDOW | SWP_NOACTIVATE,
    );
    SetTimer(hwnd, 1, NOTICE_MS, None);
    let mut msg: MSG = zeroed();
    while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

unsafe extern "system" fn notice_proc(hwnd: HWND, msg: UINT, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            paint_notice(hwnd);
            return 0;
        }
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as _,
        WM_TIMER => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_LBUTTONUP => {
            let on_click = NOTICE_STATE.with(|notice| {
                notice
                    .borrow_mut()
                    .as_mut()
                    .and_then(|notice| notice.on_click.take())
            });
            DestroyWindow(hwnd);
            if let Some(on_click) = on_click {
                on_click();
            }
            return 0;
        }
        WM_DESTROY => {
            KillTimer(hwnd, 1);
            NOTICE
                .compare_exchange(hwnd as isize, 0, Ordering::AcqRel, Ordering::Acquire)
                .ok();
            NOTICE_STATE.with(|notice| *notice.borrow_mut() = None);
            BufferedPaintUnInit();
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe fn paint_notice(hwnd: HWND) {
    NOTICE_STATE.with(|notice| {
        let notice = notice.borrow();
        let (width, height) = client_size(hwnd);
        let (Some(notice), Some(mut pix)) = (notice.as_ref(), Pixmap::new(width as u32, height as u32)) else {
            present(hwnd, None, |_, _| {});
            return;
        };
        let s = notice.scale;
        frost(&mut pix, s, notice.acrylic);
        let size = 30.0 * s;
        let (x, y) = (14.0 * s, (height as f32 - size) / 2.0);
        let badge = match notice.badge {
            Badge::Brand => rounded(x, y, size, size, 9.0 * s).map(|path| {
                let shader = linear((x, y), (x + size, y + size),
                    &[(0.0, rgba(0x1B2F8F, 1.0)), (1.0, rgba(0x1D6F7C, 1.0))]);
                (path, shader)
            }),
            Badge::Success => PathBuilder::from_circle(x + size / 2.0, y + size / 2.0, size / 2.0)
                .map(|path| (path, solid(rgba(0xE2F4EC, 1.0)))),
            Badge::Error => PathBuilder::from_circle(x + size / 2.0, y + size / 2.0, size / 2.0)
                .map(|path| (path, solid(rgba(0xF2CBD3, 1.0)))),
        };
        if let Some((path, shader)) = badge {
            fill(&mut pix, &path, shader);
        }
        let w = width as f32;
        present(hwnd, Some(&pix), |hdc, theme| {
            let fonts = Fonts::new(s);
            let badge_rect = RECT {
                left: x as i32,
                top: y as i32,
                right: (x + size) as i32,
                bottom: (y + size) as i32,
            };
            match notice.badge {
                Badge::Brand => draw_text(hdc, theme, fonts.bold, "知", 0xFFFFFF, badge_rect, DT_CENTER),
                Badge::Success => draw_text(hdc, theme, fonts.icon, &ICON_CHECK.to_string(), 0x1F7A55, badge_rect, DT_CENTER),
                Badge::Error => draw_text(hdc, theme, fonts.icon, &ICON_CLOSE.to_string(), DANGER, badge_rect, DT_CENTER),
            }
            let left = (x + size + 12.0 * s) as i32;
            let right = (w - 16.0 * s) as i32;
            if notice.text.is_empty() {
                let rect = RECT { left, top: 0, right, bottom: height };
                draw_text(hdc, theme, fonts.bold, &notice.title, INK, rect, 0);
            } else {
                let mid = height / 2;
                let title = RECT { left, top: mid - (22.0 * s) as i32, right, bottom: mid };
                draw_text(hdc, theme, fonts.bold, &notice.title, INK, title, 0);
                let text = RECT { left, top: mid, right, bottom: mid + (20.0 * s) as i32 };
                draw_text(hdc, theme, fonts.small, &notice.text, MUTED, text, 0);
            }
        });
    });
}

unsafe fn register(name: &str, proc_: unsafe extern "system" fn(HWND, UINT, WPARAM, LPARAM) -> LRESULT) {
    let class = crate::platform::wide_string(name);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as _,
        style: 0,
        lpfnWndProc: Some(proc_),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: GetModuleHandleW(null()),
        hIcon: null_mut(),
        hCursor: LoadCursorW(null_mut(), IDC_ARROW),
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class.as_ptr(),
        hIconSm: null_mut(),
    };
    if RegisterClassExW(&wc) == 0 {
        log::error!("zhidie tray: failed to register {name}");
    }
}

// Turns the whole client area into DWM glass. True when Windows 11 put its
// acrylic behind it.
unsafe fn apply_glass(hwnd: HWND) -> bool {
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    DwmExtendFrameIntoClientArea(hwnd, &margins);
    let set = |attribute: u32, value: i32| {
        DwmSetWindowAttribute(hwnd, attribute, &value as *const i32 as _, size_of::<i32>() as _) >= 0
    };
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, 0);
    set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND);
    set(DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW)
}

fn screen_scale(monitor: HMONITOR) -> f32 {
    unsafe {
        let module = LoadLibraryW(crate::platform::wide_string("shcore.dll").as_ptr());
        if !module.is_null() {
            let proc = GetProcAddress(module, b"GetDpiForMonitor\0".as_ptr() as _);
            let (mut dpi_x, mut dpi_y) = (0, 0);
            let result = if !proc.is_null() {
                let get_dpi: unsafe extern "system" fn(
                    HMONITOR, MONITOR_DPI_TYPE, *mut UINT, *mut UINT,
                ) -> HRESULT = transmute(proc);
                get_dpi(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)
            } else {
                -1
            };
            FreeLibrary(module);
            if result >= 0 && dpi_x > 0 {
                return dpi_x as f32 / 96.0;
            }
        }
        let hdc = GetDC(null_mut());
        if hdc.is_null() {
            return 1.0;
        }
        let dpi = GetDeviceCaps(hdc, LOGPIXELSX);
        ReleaseDC(null_mut(), hdc);
        if dpi > 0 {
            dpi as f32 / 96.0
        } else {
            1.0
        }
    }
}

// Opens up and to the left of the cursor, like the native tray menu, and
// stays on the cursor's monitor.
fn place_at_cursor(cursor: POINT, work: RECT, width: i32, height: i32) -> (i32, i32) {
    let mut x = cursor.x - width;
    if x < work.left {
        x = cursor.x;
    }
    let mut y = cursor.y - height;
    if y < work.top {
        y = cursor.y;
    }
    (
        x.min(work.right - width).max(work.left),
        y.min(work.bottom - height).max(work.top),
    )
}

unsafe fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rect: RECT = zeroed();
    GetClientRect(hwnd, &mut rect);
    ((rect.right - rect.left).max(1), (rect.bottom - rect.top).max(1))
}

// Copies the drawing into a buffered-paint DIB (which keeps per-pixel alpha
// on glass), lets `text` draw on it, then puts it on screen.
unsafe fn present(hwnd: HWND, pix: Option<&Pixmap>, text: impl FnOnce(HDC, HTHEME)) {
    let mut ps: PAINTSTRUCT = zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rect: RECT = zeroed();
    GetClientRect(hwnd, &mut rect);
    let mut params = BP_PAINTPARAMS {
        cbSize: size_of::<BP_PAINTPARAMS>() as _,
        dwFlags: BPPF_ERASE,
        prcExclude: null(),
        pBlendFunction: null(),
    };
    let mut target: HDC = null_mut();
    let buffer = BeginBufferedPaint(hdc, &rect, BPBF_TOPDOWNDIB, &mut params, &mut target);
    if !buffer.is_null() {
        if let Some(pix) = pix {
            let mut bits: *mut RGBQUAD = null_mut();
            let mut row = 0;
            if GetBufferedPaintBits(buffer, &mut bits, &mut row) >= 0 && !bits.is_null() {
                let width = (rect.right - rect.left).min(pix.width() as i32).max(0) as usize;
                let height = (rect.bottom - rect.top).min(pix.height() as i32).max(0) as usize;
                let data = pix.data();
                for y in 0..height {
                    for x in 0..width {
                        let i = (y * pix.width() as usize + x) * 4;
                        *bits.add(y * row as usize + x) = RGBQUAD {
                            rgbBlue: data[i + 2],
                            rgbGreen: data[i + 1],
                            rgbRed: data[i],
                            rgbReserved: data[i + 3],
                        };
                    }
                }
            }
            let class = crate::platform::wide_string("WINDOW");
            let theme = OpenThemeData(hwnd, class.as_ptr());
            text(target, theme);
            if !theme.is_null() {
                CloseThemeData(theme);
            }
        }
        EndBufferedPaint(buffer, 1);
    }
    EndPaint(hwnd, &ps);
}

struct Fonts {
    text: HFONT,
    small: HFONT,
    bold: HFONT,
    icon: HFONT,
}

impl Fonts {
    fn new(scale: f32) -> Self {
        Self {
            text: font(13.0 * scale, FW_NORMAL, "Microsoft YaHei UI"),
            small: font(12.0 * scale, FW_NORMAL, "Microsoft YaHei UI"),
            bold: font(14.0 * scale, FW_SEMIBOLD, "Microsoft YaHei UI"),
            icon: font(15.0 * scale, FW_NORMAL, "Segoe MDL2 Assets"),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for font in [self.text, self.small, self.bold, self.icon] {
            if !font.is_null() {
                unsafe { DeleteObject(font as _) };
            }
        }
    }
}

fn font(px: f32, weight: i32, face: &str) -> HFONT {
    let face = crate::platform::wide_string(face);
    unsafe {
        CreateFontW(
            -(px.round() as i32),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            face.as_ptr(),
        )
    }
}

fn text_width(hdc: HDC, font: HFONT, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE { cx: 0, cy: 0 };
    unsafe {
        let old = SelectObject(hdc, font as _);
        GetTextExtentPoint32W(hdc, wide.as_ptr(), wide.len() as _, &mut size);
        SelectObject(hdc, old);
    }
    size.cx
}

fn draw_text(hdc: HDC, theme: HTHEME, font: HFONT, text: &str, rgb: u32, rect: RECT, align: UINT) {
    if text.is_empty() || theme.is_null() {
        return;
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut rect = rect;
    unsafe {
        let mut options: DTTOPTS = zeroed();
        options.dwSize = size_of::<DTTOPTS>() as _;
        options.dwFlags = DTT_COMPOSITED | DTT_TEXTCOLOR;
        // COLORREF is 0x00BBGGRR.
        options.crText = ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF);
        let old = SelectObject(hdc, font as _);
        DrawThemeTextEx(
            theme,
            hdc,
            0,
            0,
            wide.as_ptr(),
            wide.len() as _,
            align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            &mut rect,
            &options,
        );
        SelectObject(hdc, old);
    }
}

// The app's reflective frost (ZhidieFrost in zhidie_glass.dart): white fill,
// gloss over the top half, two diagonal streaks, bright top and left edges.
fn frost(pix: &mut Pixmap, s: f32, acrylic: bool) {
    let (w, h) = (pix.width() as f32, pix.height() as f32);
    let Some(shape) = rounded(0.0, 0.0, w, h, RADIUS * s) else {
        return;
    };
    // Without acrylic behind, the frost has to hide the desktop on its own.
    let base = if acrylic { [0.62, 0.38, 0.52] } else { [0.95, 0.90, 0.93] };
    let white = |a: f32| rgba(0xFFFFFF, a);
    fill(pix, &shape, linear((0.0, 0.0), (w, h),
        &[(0.0, white(base[0])), (0.55, white(base[1])), (1.0, white(base[2]))]));
    fill(pix, &shape, linear((0.0, 0.0), (0.0, h), &[
        (0.0, white(0.55)), (0.38, white(0.08)), (0.5, white(0.0)), (0.75, white(0.0)),
        (1.0, rgba(INK, 0.05)),
    ]));
    let angle = 112f32.to_radians();
    let (dx, dy) = (angle.sin() * w / 2.0, -angle.cos() * h / 2.0);
    fill(pix, &shape, linear((w / 2.0 - dx, h / 2.0 - dy), (w / 2.0 + dx, h / 2.0 + dy), &[
        (0.28, white(0.0)), (0.34, white(0.55)), (0.38, white(0.10)), (0.41, white(0.0)),
        (0.66, white(0.0)), (0.70, white(0.28)), (0.74, white(0.0)),
    ]));
    let inset = 0.6 * s;
    if let Some(rim) = rounded(inset, inset, w - inset * 2.0, h - inset * 2.0, RADIUS * s - inset) {
        stroke(pix, &rim, linear((0.0, 0.0), (w, h), &[(0.0, white(0.95)), (1.0, white(0.35))]), 1.2 * s);
        stroke(pix, &rim, linear((0.0, 0.0), (0.0, h),
            &[(0.0, white(1.0)), ((14.0 * s / h).min(1.0), white(0.0))]), 1.5 * s);
        stroke(pix, &rim, linear((0.0, 0.0), (w, 0.0),
            &[(0.0, white(0.6)), ((10.0 * s / w).min(1.0), white(0.0))]), 1.5 * s);
    }
}

fn rgba(rgb: u32, alpha: f32) -> Color {
    Color::from_rgba8(
        (rgb >> 16) as u8,
        (rgb >> 8) as u8,
        rgb as u8,
        (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

fn solid(color: Color) -> Shader<'static> {
    Shader::SolidColor(color)
}

fn linear(start: (f32, f32), end: (f32, f32), stops: &[(f32, Color)]) -> Shader<'static> {
    LinearGradient::new(
        Point::from_xy(start.0, start.1),
        Point::from_xy(end.0, end.1),
        stops.iter().map(|(at, color)| GradientStop::new(*at, *color)).collect(),
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap_or(Shader::SolidColor(Color::TRANSPARENT))
}

fn fill(pix: &mut Pixmap, path: &Path, shader: Shader) {
    let paint = Paint {
        shader,
        anti_alias: true,
        ..Default::default()
    };
    pix.fill_path(path, &paint, FillRule::Winding, Transform::identity(), None);
}

fn stroke(pix: &mut Pixmap, path: &Path, shader: Shader, width: f32) {
    let paint = Paint {
        shader,
        anti_alias: true,
        ..Default::default()
    };
    let stroke = Stroke {
        width,
        ..Default::default()
    };
    pix.stroke_path(path, &paint, &stroke, Transform::identity(), None);
}

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    // Cubic approximation of a quarter circle.
    let k = 0.5523 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolling_addresses_keeps_update_and_quit_clickable() {
        let mut entries = vec![
            Entry::item(ICON_OPEN, "打开知迭"),
            Entry::separator(),
            Entry::header("虚拟局域网"),
        ];
        entries.extend((0..18).map(|_| Entry::dot(DOT_ON, "云电脑").enabled(true)));
        entries.extend([
            Entry::separator(),
            Entry::item(ICON_CHECK, "开机自启"),
            Entry::item(ICON_REFRESH, "检查更新"),
            Entry::separator(),
            Entry::item(ICON_POWER, "退出知迭"),
        ]);
        let (scale, height, addresses) = menu_layout(&mut entries, 1.5, 1020);
        assert!(height <= 1020);
        let mut menu = Menu {
            hwnd: null_mut(),
            entries,
            addresses,
            hover: None,
            tracking: false,
            pick: None,
            scale,
            acrylic: false,
        };
        let first_ip = (PAD + 34.0 + 11.0 + 26.0 + 17.0) * scale;
        let quit = height as f32 - (PAD + 17.0) * scale;
        let update = quit - (34.0 + 11.0) * scale;
        assert_eq!(hit(&menu, first_ip), Some(3));
        menu.scroll(-120);
        assert_eq!(hit(&menu, first_ip), Some(4));
        assert_eq!(hit(&menu, update), Some(23));
        assert_eq!(hit(&menu, quit), Some(25));
    }
}
