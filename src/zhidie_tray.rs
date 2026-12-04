//! The customer client's tray: closing the main window leaves the app here,
//! and the menu shows the virtual LAN addresses, update check and quit.
//! Actions that need the UI go to the main window as `zhidie-tray/<action>`
//! links; the tray only reads local options and never touches the network.
use hbb_common::{config, log, ResultType};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

const LAN_POLL: Duration = Duration::from_secs(5);
const QUIT_WAIT: Duration = Duration::from_secs(120);
// Dart retitles the main window with the product name (zhidie_name.dart).
const MAIN_TITLES: [&str; 1] = ["知迭云电脑"];

pub fn enabled() -> bool {
    !config::is_incoming_only() && crate::platform::is_cur_exe_the_installed()
}

/// The service starts the tray only while it runs; the customer client relies
/// on it whenever the main window is closed, so the UI starts it too.
pub fn ensure_started() {
    if enabled() && !tray_running() {
        if let Err(err) = crate::run_me(vec!["--tray"]) {
            log::error!("zhidie tray: failed to start: {err}");
        }
    }
}

/// A plain launch while the app sits in the tray brings that window back.
/// The runner's own check looks for the window by `APP_NAME`, which Dart
/// replaces with the product name, so it would start a second copy.
pub fn on_launch() -> bool {
    if !enabled() || std::env::args().len() > 1 {
        return false;
    }
    ensure_started();
    send_link("open")
}

/// Whether closing the last window should leave the app in the tray.
pub fn keep_in_tray(hint: bool) -> bool {
    if !enabled() {
        return false;
    }
    ensure_started();
    if hint {
        // Called on the UI thread; showing a toast can take a moment.
        std::thread::spawn(|| notify("知迭仍在托盘运行，右键托盘图标可以退出"));
    }
    true
}

fn tray_running() -> bool {
    use winapi::um::{handleapi::CloseHandle, synchapi::OpenMutexW, winnt::SYNCHRONIZE};
    // The name `try_lock_tray_single_instance` holds for the tray's lifetime.
    let name = crate::platform::wide_string(&format!("Local\\{}_tray", crate::get_app_name()));
    let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
    if handle.is_null() {
        return false;
    }
    unsafe { CloseHandle(handle) };
    true
}

#[derive(Clone, Copy)]
enum Action {
    Open,
    CheckUpdate,
    Quit,
}

#[derive(PartialEq, Default)]
struct Lan {
    // Disabled status line when LAN is off or not up yet.
    note: String,
    // (label, ip) for this PC and each cloud PC.
    rows: Vec<(String, String)>,
}

pub fn run(icon: tray_icon::Icon) -> ResultType<()> {
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tray_icon::{
        menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
        MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    let event_loop = EventLoopBuilder::new().build();
    let (lan_tx, lan_rx) = mpsc::channel::<Lan>();
    std::thread::spawn(move || loop {
        if lan_tx.send(read_lan()).is_err() {
            break;
        }
        std::thread::sleep(LAN_POLL);
    });

    let build_menu = |lan: &Lan| {
        let menu = Menu::new();
        let mut actions: Vec<(MenuId, Action)> = Vec::new();
        let mut copies: Vec<(MenuId, String)> = Vec::new();
        let open = MenuItem::new("打开知迭", true, None);
        actions.push((open.id().clone(), Action::Open));
        menu.append(&open).ok();
        menu.append(&PredefinedMenuItem::separator()).ok();
        if lan.rows.is_empty() {
            menu.append(&MenuItem::new(menu_text(&lan.note), false, None)).ok();
        } else {
            menu.append(&MenuItem::new("虚拟局域网（点击复制 IP）", false, None))
                .ok();
            for (label, ip) in &lan.rows {
                let item = MenuItem::new(menu_text(&format!("{label}  {ip}")), true, None);
                copies.push((item.id().clone(), ip.clone()));
                menu.append(&item).ok();
            }
        }
        menu.append(&PredefinedMenuItem::separator()).ok();
        let check = MenuItem::new("检查更新", true, None);
        actions.push((check.id().clone(), Action::CheckUpdate));
        menu.append(&check).ok();
        menu.append(&MenuItem::new(format!("版本 {}", version()), false, None))
            .ok();
        menu.append(&PredefinedMenuItem::separator()).ok();
        let quit = MenuItem::new("退出", true, None);
        actions.push((quit.id().clone(), Action::Quit));
        menu.append(&quit).ok();
        (menu, actions, copies)
    };

    let mut lan = Lan {
        note: "虚拟局域网未开启".to_owned(),
        rows: Vec::new(),
    };
    let (menu, mut actions, mut copies) = build_menu(&lan);
    let mut menu = Some(menu);
    let mut tray: Option<TrayIcon> = None;
    let mut last_click: Option<Instant> = None;
    let mut quit_since: Option<Instant> = None;
    let menu_channel = MenuEvent::receiver();
    let tray_channel = TrayIconEvent::receiver();

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(100));

        if let tao::event::Event::NewEvents(tao::event::StartCause::Init) = event {
            if let Some(menu) = menu.take() {
                match TrayIconBuilder::new()
                    .with_id(crate::get_app_name().to_lowercase())
                    .with_menu(Box::new(menu))
                    .with_tooltip("知迭云电脑")
                    .with_icon(icon.clone())
                    .with_menu_on_left_click(false)
                    .build()
                {
                    Ok(icon) => tray = Some(icon),
                    Err(err) => log::error!("zhidie tray: failed to create icon: {err}"),
                }
            }
        }

        if let Ok(next) = lan_rx.try_recv() {
            if next != lan {
                lan = next;
                let (menu, next_actions, next_copies) = build_menu(&lan);
                actions = next_actions;
                copies = next_copies;
                if let Some(tray) = &tray {
                    tray.set_menu(Some(Box::new(menu)));
                }
            }
        }

        if let Ok(event) = menu_channel.try_recv() {
            if let Some((_, ip)) = copies.iter().find(|(id, _)| *id == event.id) {
                copy(ip);
            } else if let Some((_, action)) = actions.iter().find(|(id, _)| *id == event.id) {
                match action {
                    Action::Open => open(),
                    Action::CheckUpdate => {
                        if !send_link("check-update") {
                            crate::run_me(vec![link("check-update")]).ok();
                        }
                    }
                    Action::Quit => {
                        // With no main window the check below exits at once.
                        send_link("quit");
                        quit_since = Some(Instant::now());
                    }
                }
            }
        }

        if let Ok(TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        }) = tray_channel.try_recv()
        {
            if last_click.map_or(true, |at| at.elapsed() >= Duration::from_secs(1)) {
                open();
                last_click = Some(Instant::now());
            }
        }

        // The UI may still ask to confirm; leave only once its window is gone.
        if let Some(since) = quit_since {
            if main_window().is_none() {
                if let Some(tray) = &tray {
                    tray.set_visible(false).ok();
                }
                *control_flow = ControlFlow::Exit;
            } else if since.elapsed() > QUIT_WAIT {
                quit_since = None;
            }
        }
    });
}

fn open() {
    if !send_link("open") {
        crate::run_me::<&str>(vec![]).ok();
    }
}

fn link(action: &str) -> String {
    format!("{}zhidie-tray/{action}", crate::get_uri_prefix())
}

fn main_window() -> Option<winapi::shared::windef::HWND> {
    use winapi::um::winuser::FindWindowW;
    let class = crate::platform::wide_string(crate::platform::FLUTTER_RUNNER_WIN32_WINDOW_CLASS);
    let app_name = crate::get_app_name();
    MAIN_TITLES
        .iter()
        .copied()
        .chain(std::iter::once(app_name.as_str()))
        .find_map(|title| {
            let title = crate::platform::wide_string(title);
            let hwnd = unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) };
            (!hwnd.is_null()).then_some(hwnd)
        })
}

fn send_link(action: &str) -> bool {
    use winapi::um::winuser::{
        AllowSetForegroundWindow, GetWindowThreadProcessId, SendMessageTimeoutW, SMTO_ABORTIFHUNG,
        WM_COPYDATA, WM_USER,
    };
    let Some(hwnd) = main_window() else {
        return false;
    };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid != 0 {
        // The tray holds the foreground right after a click; pass it on so the
        // main window can come to the front.
        unsafe { AllowSetForegroundWindow(pid) };
    }
    let mut data = link(action).into_bytes();
    data.push(0);
    let copy = winapi::um::winuser::COPYDATASTRUCT {
        dwData: (WM_USER + 2) as _, // the uni_links desktop channel
        cbData: data.len() as _,
        lpData: data.as_mut_ptr() as _,
    };
    let mut result = 0;
    // A hung UI must not freeze the tray.
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            0,
            &copy as *const _ as _,
            SMTO_ABORTIFHUNG,
            2000,
            &mut result,
        )
    };
    sent != 0
}

fn read_lan() -> Lan {
    use crate::zhidie_lan::{OPT_LAN, OPT_STATUS};
    let options = crate::ipc::get_options();
    let get = |key: &str| options.get(key).cloned().unwrap_or_default();
    let note = |text: &str| Lan {
        note: text.to_owned(),
        rows: Vec::new(),
    };
    if get(OPT_LAN) != "Y" {
        return note("虚拟局域网未开启");
    }
    let status: serde_json::Value =
        serde_json::from_str(&get(OPT_STATUS)).unwrap_or_default();
    match status["state"].as_str().unwrap_or_default() {
        "Running" => {}
        "Error" => return note("虚拟局域网连接出错"),
        "NeedsLogin" | "NeedsMachineAuth" => return note("虚拟局域网正在加入…"),
        _ => return note("虚拟局域网正在启动…"),
    }
    let mut rows = Vec::new();
    if let Some(ip) = status["ip"].as_str().filter(|ip| !ip.is_empty()) {
        rows.push(("本机".to_owned(), ip.to_owned()));
    }
    for peer in status["peers"].as_array().into_iter().flatten() {
        let name = peer["name"].as_str().unwrap_or_default();
        let ip = peer["ip"].as_str().unwrap_or_default();
        // Cloud PCs join as "zd-<peer id>".
        let Some(id) = name.strip_prefix("zd-") else {
            continue;
        };
        if ip.is_empty() {
            continue;
        }
        let mut label = cloud_pc_name(id);
        if peer["online"].as_bool() != Some(true) {
            label.push_str("（离线）");
        }
        rows.push((label, ip.to_owned()));
    }
    if rows.is_empty() {
        return note("虚拟局域网正在启动…");
    }
    Lan {
        note: String::new(),
        rows,
    }
}

// The cloud PC page saves the platform's name as the peer alias.
fn cloud_pc_name(id: &str) -> String {
    let peer = config::PeerConfig::load(id);
    let alias = peer.options.get("alias").map(|s| s.trim()).unwrap_or_default();
    if !alias.is_empty() {
        return alias.to_owned();
    }
    let hostname = peer.info.hostname.trim();
    if !hostname.is_empty() {
        return hostname.to_owned();
    }
    format!("云电脑 {id}")
}

// Windows menus treat '&' as a mnemonic and a tab as the accelerator column.
fn menu_text(text: &str) -> String {
    text.replace('&', "&&").replace('\t', " ")
}

fn version() -> &'static str {
    option_env!("ZHIDIE_BUILD").unwrap_or(crate::VERSION)
}

fn copy(ip: &str) {
    let copied = arboard::Clipboard::new().and_then(|mut board| board.set_text(ip));
    match copied {
        Ok(()) => notify(&format!("已复制 {ip}")),
        Err(err) => {
            log::warn!("zhidie tray: copy failed: {err}");
            notify("复制失败，请重试");
        }
    }
}

fn notify(text: &str) {
    use tauri_winrt_notification::{Duration, Toast};
    Toast::new(Toast::POWERSHELL_APP_ID)
        .title("知迭云电脑")
        .text1(text)
        .sound(None)
        .duration(Duration::Short)
        .show()
        .ok();
}
