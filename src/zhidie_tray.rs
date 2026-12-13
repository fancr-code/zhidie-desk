//! The customer client's tray: closing the main window leaves the app here,
//! and the menu shows the virtual LAN addresses, update check and quit.
//! Actions that need the UI go to the main window through private WM_COPYDATA;
//! the tray only reads local options and never touches the network.
use hbb_common::{config, log, ResultType};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

const LAN_POLL: Duration = Duration::from_secs(5);
const QUIT_WAIT: Duration = Duration::from_secs(120);
const TRAY_COPYDATA: usize = 0x5A445452;
const TRAY_FLAG: &str = "--zhidie-tray";
// Dart retitles the main window with the product name (zhidie_name.dart).
const MAIN_TITLES: [&str; 1] = ["知迭云电脑"];

pub fn enabled() -> bool {
    !config::is_incoming_only() && crate::zhidie::is_installed_exe()
}

/// The service starts the tray only while it runs; the customer client relies
/// on it whenever the main window is closed, so the UI starts it too.
pub fn ensure_started() -> bool {
    if enabled() && !tray_mutex_exists("tray") {
        if let Err(err) = crate::run_me(vec!["--tray"]) {
            log::error!("zhidie tray: failed to start: {err}");
            return false;
        }
    }
    true
}

/// A plain launch while the app sits in the tray brings that window back.
/// The runner's own check looks for the window by `APP_NAME`, which Dart
/// replaces with the product name, so it would start a second copy.
pub fn on_launch() -> bool {
    if !enabled() || std::env::args().len() > 1 {
        return false;
    }
    ensure_started();
    send_action("open")
}

pub fn handle_launch_args(args: &mut Vec<String>, flutter_args: &mut Vec<String>) -> bool {
    if args.first().map(String::as_str) != Some(TRAY_FLAG) {
        return false;
    }
    if args.len() != 2 || !is_action(&args[1]) {
        return true;
    }
    if send_action(&args[1]) {
        return true;
    }
    flutter_args.append(args);
    false
}

fn is_action(action: &str) -> bool {
    matches!(action, "open" | "quit" | "check-update")
}

/// Whether closing the last window should leave the app in the tray.
pub fn keep_in_tray(hint: bool) -> bool {
    if !enabled() {
        return false;
    }
    let started = ensure_started();
    if !tray_mutex_exists("tray_ready") {
        return wait_for_tray(hint, started);
    }
    show_tray_hint(hint);
    true
}

fn show_tray_hint(hint: bool) {
    if hint {
        crate::zhidie_glass_popup::show_notice(
            crate::zhidie_glass_popup::Badge::Brand,
            "知迭仍在托盘运行",
            "右键托盘图标可以退出",
        );
    }
}

// Flutter quits on false, and hides the window after a true reply. Allow a
// newly started tray to settle off the UI thread, then restore via Flutter
// so the main window is registered as active again.
fn wait_for_tray(hint: bool, started: bool) -> bool {
    use winapi::um::winuser::{ShowWindowAsync, SW_RESTORE};
    if own_main_window().is_none() {
        return false;
    }
    let result = std::thread::Builder::new().spawn(move || {
        for _ in 0..80 {
            std::thread::sleep(Duration::from_millis(25));
            if tray_mutex_exists("tray_ready") {
                show_tray_hint(hint);
                return;
            }
            // Once startup has failed, wait for Flutter's hide before reopening.
            if !started && !main_window_visible() {
                break;
            }
        }
        let Some(hwnd) = own_main_window() else {
            return;
        };
        if tray_mutex_exists("tray_ready") {
            show_tray_hint(hint);
            return;
        }
        if !send_action_to(hwnd, "open") && unsafe { ShowWindowAsync(hwnd, SW_RESTORE) } == 0 {
            log::warn!("zhidie tray: failed to restore main window: {}", std::io::Error::last_os_error());
        }
        crate::zhidie_glass_popup::show_notice(
            crate::zhidie_glass_popup::Badge::Error,
            "托盘暂不可用",
            "请稍后重试",
        );
    });
    if let Err(err) = result {
        log::error!("zhidie tray: failed to wait for icon: {err}");
        return false;
    }
    true
}

/// Glass notice for a new version while the main window is out of sight; a
/// click brings the main window up with its update dialog.
pub fn notify_update(version: &str) {
    crate::zhidie_glass_popup::show_notice_on_click(
        crate::zhidie_glass_popup::Badge::Brand,
        &format!("知迭有新版本 {version}"),
        "点此更新",
        || {
            if !send_action("check-update") {
                launch("check-update");
            }
        },
    );
}

fn tray_mutex_exists(suffix: &str) -> bool {
    use winapi::um::{handleapi::CloseHandle, synchapi::OpenMutexW, winnt::SYNCHRONIZE};
    let name = crate::platform::wide_string(&format!("Local\\{}_{suffix}", crate::get_app_name()));
    let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
    if handle.is_null() {
        return false;
    }
    unsafe { CloseHandle(handle) };
    true
}

// The single-instance mutex is acquired before icon creation. Keep this
// separate signal for the tray process's lifetime, just like that lock.
fn mark_tray_ready() -> std::io::Result<()> {
    use winapi::um::synchapi::CreateMutexW;
    let name = crate::platform::wide_string(&format!("Local\\{}_tray_ready", crate::get_app_name()));
    if unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) }.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Clone)]
enum Action {
    None,
    Open,
    Copy(String),
    CheckUpdate,
    ToggleAutostart,
    Quit,
}

#[derive(PartialEq, Default)]
struct Lan {
    // Disabled status line, and its dot colour, when LAN is off or not up yet.
    note: String,
    note_dot: u32,
    // (label, ip, online) for this PC and each cloud PC.
    rows: Vec<(String, String, bool)>,
}

pub fn run(icon: tray_icon::Icon) -> ResultType<()> {
    use crate::zhidie_glass_popup as glass;
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    if !autostart_on() && started_at_login() {
        log::info!("zhidie tray: start at login is off");
        return Ok(());
    }
    let event_loop = EventLoopBuilder::new().build();
    let (lan_tx, lan_rx) = mpsc::channel::<Lan>();
    std::thread::spawn(move || loop {
        if lan_tx.send(read_lan()).is_err() {
            break;
        }
        std::thread::sleep(LAN_POLL);
    });
    let (pick_tx, pick_rx) = mpsc::channel::<Action>();

    let menu_entries = |lan: &Lan| {
        use glass::Entry;
        let mut entries = vec![(Entry::item(glass::ICON_OPEN, "打开知迭"), Action::Open)];
        entries.push((Entry::separator(), Action::None));
        if lan.rows.is_empty() {
            entries.push((Entry::dot(lan.note_dot, &lan.note).muted(), Action::None));
        } else {
            entries.push((Entry::header("虚拟局域网 · 点击复制 IP"), Action::None));
            for (label, ip, online) in &lan.rows {
                let entry = if *online {
                    Entry::dot(glass::DOT_ON, label)
                } else {
                    Entry::dot(glass::DOT_OFF, &format!("{label} · 离线")).muted()
                };
                entries.push((entry.trailing(ip).enabled(true), Action::Copy(ip.clone())));
            }
        }
        entries.push((Entry::separator(), Action::None));
        let autostart = if autostart_on() { ICON_CHECKED } else { ICON_UNCHECKED };
        entries.push((Entry::item(autostart, "开机自启"), Action::ToggleAutostart));
        entries.push((
            Entry::item(glass::ICON_REFRESH, "检查更新").trailing(&format!("版本 {}", version())),
            Action::CheckUpdate,
        ));
        entries.push((Entry::separator(), Action::None));
        entries.push((Entry::item(glass::ICON_POWER, "退出知迭").danger(), Action::Quit));
        entries.into_iter().unzip::<_, _, Vec<_>, Vec<_>>()
    };

    let mut lan = Lan {
        note: "虚拟局域网未开启".to_owned(),
        note_dot: glass::DOT_OFF,
        rows: Vec::new(),
    };
    let mut tray: Option<TrayIcon> = None;
    let mut last_click: Option<Instant> = None;
    let mut quit_since: Option<Instant> = None;
    let tray_channel = TrayIconEvent::receiver();

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(100));

        if let tao::event::Event::NewEvents(tao::event::StartCause::Init) = event {
            match TrayIconBuilder::new()
                .with_id(crate::get_app_name().to_lowercase())
                .with_icon(icon.clone())
                .build()
                .and_then(|icon| {
                    // build() swallows NIM_ADD failure, but set_tooltip reports NIM_MODIFY failure.
                    icon.set_tooltip(Some("知迭云电脑"))?;
                    Ok(icon)
                })
            {
                Ok(icon) => {
                    if let Err(err) = mark_tray_ready() {
                        log::error!("zhidie tray: failed to signal icon readiness: {err}");
                        *control_flow = ControlFlow::Exit;
                        return;
                    }
                    tray = Some(icon);
                }
                Err(err) => {
                    log::error!("zhidie tray: failed to create icon: {err}");
                    *control_flow = ControlFlow::Exit;
                    return;
                }
            }
        }

        while let Ok(next) = lan_rx.try_recv() {
            lan = next;
        }

        while let Ok(action) = pick_rx.try_recv() {
            match action {
                Action::None => {}
                Action::Open => open(),
                Action::Copy(ip) => copy(&ip),
                Action::CheckUpdate => {
                    if !send_action("check-update") {
                        launch("check-update");
                    }
                }
                Action::ToggleAutostart => set_autostart(!autostart_on()),
                Action::Quit => {
                    // With no main window the check below exits at once.
                    send_action("quit");
                    quit_since = Some(Instant::now());
                }
            }
        }

        while let Ok(event) = tray_channel.try_recv() {
            let TrayIconEvent::Click {
                button,
                button_state: MouseButtonState::Up,
                ..
            } = event
            else {
                continue;
            };
            match button {
                MouseButton::Left => {
                    if last_click.map_or(true, |at| at.elapsed() >= Duration::from_secs(1)) {
                        open();
                        last_click = Some(Instant::now());
                    }
                }
                MouseButton::Right => {
                    let (entries, actions): (Vec<glass::Entry>, Vec<Action>) = menu_entries(&lan);
                    let pick_tx = pick_tx.clone();
                    glass::show_menu(entries, move |index| {
                        if let Some(action) = actions.get(index) {
                            pick_tx.send(action.clone()).ok();
                        }
                    });
                }
                _ => {}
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
    if !send_action("open") {
        launch("open");
    }
}

fn launch(action: &str) {
    if let Err(err) = crate::run_me(vec![TRAY_FLAG, action]) {
        log::error!("zhidie tray: failed to launch {action}: {err}");
    }
}

/// Whether the main window is on screen (shown and not minimized), not left in the tray.
pub fn main_window_visible() -> bool {
    use winapi::um::winuser::{IsIconic, IsWindowVisible};
    main_window().map_or(false, |hwnd| unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 })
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

fn own_main_window() -> Option<winapi::shared::windef::HWND> {
    let hwnd = main_window()?;
    let mut pid = 0;
    unsafe { winapi::um::winuser::GetWindowThreadProcessId(hwnd, &mut pid) };
    (pid == std::process::id()).then_some(hwnd)
}

fn send_action(action: &str) -> bool {
    main_window().is_some_and(|hwnd| send_action_to(hwnd, action))
}

fn send_action_to(hwnd: winapi::shared::windef::HWND, action: &str) -> bool {
    use winapi::um::winuser::{
        AllowSetForegroundWindow, GetWindowThreadProcessId, SendMessageTimeoutW, SMTO_ABORTIFHUNG,
        WM_COPYDATA,
    };
    if !is_action(action) {
        return false;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid != 0 {
        // The tray holds the foreground right after a click; pass it on so the
        // main window can come to the front.
        unsafe { AllowSetForegroundWindow(pid) };
    }
    let data = action.as_bytes();
    let copy = winapi::um::winuser::COPYDATASTRUCT {
        dwData: TRAY_COPYDATA,
        cbData: data.len() as _,
        lpData: data.as_ptr() as _,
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
    let delivered = sent != 0 && result != 0;
    if !delivered && pid != 0 {
        warn_elevated_main(pid);
    }
    delivered
}

/// UIPI drops WM_COPYDATA from this tray to a main window started as
/// administrator; say so once instead of ignoring the click.
const ICON_CHECKED: char = '\u{E73A}';
const ICON_UNCHECKED: char = '\u{E739}';
// A marker file, not a local option: the UI process keeps its own copy of the
// local options and would write this one back when it saves another.
const AUTOSTART_OFF_FILE: &str = "zhidie_autostart_off";

fn autostart_on() -> bool {
    !config::Config::path(AUTOSTART_OFF_FILE).exists()
}

fn set_autostart(on: bool) {
    use crate::zhidie_glass_popup::{show_notice, Badge};
    let path = config::Config::path(AUTOSTART_OFF_FILE);
    let result = if on {
        std::fs::remove_file(&path).or_else(|err| match err.kind() {
            std::io::ErrorKind::NotFound => Ok(()),
            _ => Err(err),
        })
    } else {
        std::fs::write(&path, b"")
    };
    if let Err(err) = result {
        log::warn!("zhidie tray: saving start at login failed: {err}");
        show_notice(Badge::Error, "没能保存开机自启设置", "请重试");
    }
}

/// The installer's all-users Startup shortcut starts the tray through Explorer.
/// Removing it needs admin rights the tray lacks, so a login start quits instead.
fn started_at_login() -> bool {
    use hbb_common::sysinfo::{Pid, System};
    use winapi::um::winuser::{GetShellWindow, GetWindowThreadProcessId};
    let shell = unsafe { GetShellWindow() };
    if shell.is_null() {
        return false;
    }
    let mut shell_pid = 0;
    unsafe { GetWindowThreadProcessId(shell, &mut shell_pid) };
    let mut sys = System::new();
    sys.refresh_processes();
    sys.process(Pid::from_u32(std::process::id()))
        .and_then(|me| me.parent())
        .map_or(false, |parent| shell_pid != 0 && parent == Pid::from_u32(shell_pid))
}

/// The panic button: asks on its own thread so the tray keeps running.
fn warn_elevated_main(pid: u32) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    if std::env::args().nth(1).as_deref() != Some("--tray")
        || !matches!(crate::platform::is_elevated(Some(pid)), Ok(true))
        || matches!(crate::platform::is_elevated(None), Ok(true))
        || WARNED.swap(true, Ordering::Relaxed)
    {
        return;
    }
    crate::zhidie_glass_popup::show_notice(
        crate::zhidie_glass_popup::Badge::Brand,
        "知迭窗口以管理员身份运行",
        "托盘菜单控制不了它，请直接在窗口里操作",
    );
}

fn read_lan() -> Lan {
    use crate::zhidie_lan::{OPT_LAN, OPT_STATUS};
    let options = crate::ipc::get_options();
    let get = |key: &str| options.get(key).cloned().unwrap_or_default();
    use crate::zhidie_glass_popup::{DOT_ERROR, DOT_OFF, DOT_WAIT};
    let note = |text: &str, dot: u32| Lan {
        note: text.to_owned(),
        note_dot: dot,
        rows: Vec::new(),
    };
    if get(OPT_LAN) != "Y" {
        return note("虚拟局域网未开启", DOT_OFF);
    }
    let status: serde_json::Value =
        serde_json::from_str(&get(OPT_STATUS)).unwrap_or_default();
    match status["state"].as_str().unwrap_or_default() {
        "Running" => {}
        "Error" => return note("虚拟局域网连接出错", DOT_ERROR),
        "NeedsLogin" | "NeedsMachineAuth" => return note("虚拟局域网正在加入…", DOT_WAIT),
        _ => return note("虚拟局域网正在启动…", DOT_WAIT),
    }
    let mut rows = Vec::new();
    if let Some(ip) = status["ip"].as_str().filter(|ip| !ip.is_empty()) {
        rows.push(("本机".to_owned(), ip.to_owned(), true));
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
        let online = peer["online"].as_bool() == Some(true);
        rows.push((cloud_pc_name(id), ip.to_owned(), online));
    }
    if rows.is_empty() {
        return note("虚拟局域网正在启动…", DOT_WAIT);
    }
    Lan {
        rows,
        ..Default::default()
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

fn version() -> String {
    let version = crate::VERSION;
    match option_env!("ZHIDIE_BUILD").and_then(|build| build.parse::<u64>().ok()) {
        Some(build) if build > 0 => format!("v{version}（第 {build} 版）"),
        _ => format!("v{version}"),
    }
}

fn copy(ip: &str) {
    use crate::zhidie_glass_popup::{show_notice, Badge};
    let copied = arboard::Clipboard::new().and_then(|mut board| board.set_text(ip));
    match copied {
        Ok(()) => show_notice(Badge::Success, &format!("已复制 {ip}"), ""),
        Err(err) => {
            log::warn!("zhidie tray: copy failed: {err}");
            show_notice(Badge::Error, "复制失败，请重试", "");
        }
    }
}
