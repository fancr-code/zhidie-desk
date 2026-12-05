//! Where a file dragged onto the remote screen should land. The controller
//! sends only the drop point; the peer picks the folder in the logged-in
//! user's own process, so no path leaves the controller and the lookup sees
//! that user's Explorer windows.
use base::message_proto::*;
use hbb_common::protobuf::Message as _;
use std::sync::{
    atomic::{AtomicI32, Ordering},
    Mutex,
};

const MAX_REPLIES: usize = 16;
static NEXT_ID: AtomicI32 = AtomicI32::new(1);
static REPLIES: Mutex<Vec<(i32, String)>> = Mutex::new(Vec::new());
#[cfg(windows)]
// When the running lookup started (ms since the Unix epoch), 0 when idle. A lookup stuck in
// Explorer's COM calls goes stale after BUSY_STALE_MS so drop-to-folder does not stay dead until
// the CM restarts; the peer stops waiting for an answer after 1.5 s anyway.
static BUSY_SINCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(windows)]
const BUSY_STALE_MS: u64 = 5_000;
// Lookups still running, stale ones included: Explorer hanging for good can never pile up threads.
#[cfg(windows)]
static INFLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(windows)]
const MAX_INFLIGHT: usize = 2;

#[cfg(windows)]
fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_millis() as u64).max(1)
}

pub fn request<I: crate::client::Interface>(session: &I, display: i32, x: i32, y: i32) -> i32 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut misc = Misc::new();
    misc.set_zhidie_drop_target(ZhidieDropTarget {
        id,
        display,
        x,
        y,
        ..Default::default()
    });
    let mut msg = Message::new();
    msg.set_misc(misc);
    session.send(crate::client::Data::Message(msg));
    id
}

pub fn on_reply(folder: ZhidieDropFolder) {
    let reply = serde_json::json!({
        "kind": folder.kind,
        "path": folder.path,
        "label": folder.label,
    })
    .to_string();
    let mut replies = REPLIES.lock().unwrap();
    if replies.len() >= MAX_REPLIES {
        replies.remove(0);
    }
    replies.push((folder.id, reply));
}

pub fn take_reply(id: i32) -> String {
    let mut replies = REPLIES.lock().unwrap();
    match replies.iter().position(|(i, _)| *i == id) {
        Some(index) => replies.remove(index).1,
        None => String::new(),
    }
}

pub fn reply(id: i32, kind: &str, path: String, label: String) -> Message {
    let mut misc = Misc::new();
    misc.set_zhidie_drop_folder(ZhidieDropFolder {
        id,
        kind: kind.to_owned(),
        path,
        label,
        ..Default::default()
    });
    let mut msg = Message::new();
    msg.set_misc(misc);
    msg
}

#[cfg(windows)]
/// Runs in the connection manager, which is the logged-in user's process.
/// The answer goes straight to the peer as a raw message.
pub fn resolve_in_cm(
    id: i32,
    x: i32,
    y: i32,
    tx: hbb_common::tokio::sync::mpsc::UnboundedSender<crate::ipc::Data>,
) {
    let send = move |msg: Message| match msg.write_to_bytes() {
        Ok(bytes) => {
            tx.send(crate::ipc::Data::RawMessage(bytes)).ok();
        }
        Err(err) => hbb_common::log::error!("zhidie drop: {err}"),
    };
    let started = now_ms();
    let previous = BUSY_SINCE.load(Ordering::Acquire);
    if INFLIGHT.load(Ordering::Acquire) >= MAX_INFLIGHT
        || (previous != 0 && started.saturating_sub(previous) < BUSY_STALE_MS)
        || BUSY_SINCE.compare_exchange(previous, started, Ordering::AcqRel, Ordering::Acquire).is_err()
    {
        send(reply(id, "fallback", String::new(), String::new()));
        return;
    }
    INFLIGHT.fetch_add(1, Ordering::AcqRel);
    std::thread::spawn(move || {
        let target = explorer::target_at(x, y);
        INFLIGHT.fetch_sub(1, Ordering::AcqRel);
        // Clear only our own mark: a stale lookup finishing late must not free a newer one.
        BUSY_SINCE.compare_exchange(started, 0, Ordering::AcqRel, Ordering::Acquire).ok();
        let msg = match target {
            Target::Folder(path, label) => reply(id, "folder", path, label),
            Target::Desktop => reply(id, "desktop", String::new(), String::new()),
            Target::Fallback(reason) => {
                hbb_common::log::trace!("zhidie drop: fallback {reason}");
                reply(id, "fallback", String::new(), String::new())
            }
        };
        send(msg);
    });
}

#[cfg(windows)]
enum Target {
    Folder(String, String),
    Desktop,
    Fallback(&'static str),
}

#[cfg(windows)]
mod explorer {
    use super::Target;
    use windows::{
        core::{Interface, PWSTR},
        Win32::{
            Foundation::{HWND, POINT},
            System::{
                Com::{
                    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
                    IServiceProvider, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
                },
                Variant::VARIANT,
            },
            UI::{
                Shell::{
                    IFolderView, IShellBrowser, IShellItem, IShellWindows, IWebBrowserApp,
                    ShellWindows, SID_STopLevelBrowser, SIGDN, SIGDN_FILESYSPATH,
                    SIGDN_NORMALDISPLAY,
                },
                WindowsAndMessaging::{
                    GetAncestor, GetClassNameW, IsChild, IsWindowVisible, WindowFromPoint,
                    GA_ROOT,
                },
            },
        },
    };

    pub(super) fn target_at(x: i32, y: i32) -> Target {
        // The hidden CM stays on the user's Default desktop, so behind a lock
        // screen or UAC prompt it would still find the Explorer windows.
        if crate::platform::is_locked() || crate::platform::desktop_changed() {
            return Target::Fallback("locked or secure desktop");
        }
        let hit = unsafe { WindowFromPoint(POINT { x, y }) };
        if hit.is_invalid() {
            return Target::Fallback("no window");
        }
        let root = unsafe { GetAncestor(hit, GA_ROOT) };
        match class_name(root).as_str() {
            "Progman" | "WorkerW" => Target::Desktop,
            "CabinetWClass" => {
                let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
                if init.is_err() {
                    return Target::Fallback("com");
                }
                let target = folder_in(root, hit).unwrap_or(Target::Fallback("explorer"));
                unsafe { CoUninitialize() };
                target
            }
            _ => Target::Fallback("other window"),
        }
    }

    fn class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..len.max(0) as usize])
    }

    // Each Explorer tab is its own shell window sharing the frame's HWND; the
    // drop belongs to the tab whose view holds the point, else the shown one.
    fn folder_in(root: HWND, hit: HWND) -> Option<Target> {
        let windows: IShellWindows =
            unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL) }.ok()?;
        let mut shown = None;
        for i in 0..unsafe { windows.Count() }.ok()? {
            let Some((view, item)) = tab(&windows, i, root) else {
                continue;
            };
            if view == hit || unsafe { IsChild(view, hit) }.as_bool() {
                return Some(folder_target(&item));
            }
            if shown.is_none() && unsafe { IsWindowVisible(view) }.as_bool() {
                shown = Some(item);
            }
        }
        shown.map(|item| folder_target(&item))
    }

    fn tab(windows: &IShellWindows, index: i32, root: HWND) -> Option<(HWND, IShellItem)> {
        let app: IWebBrowserApp = unsafe { windows.Item(&VARIANT::from(index)) }.ok()?.cast().ok()?;
        if unsafe { app.HWND() }.ok()?.0 != root.0 as isize {
            return None;
        }
        let provider: IServiceProvider = app.cast().ok()?;
        let browser: IShellBrowser = unsafe { provider.QueryService(&SID_STopLevelBrowser) }.ok()?;
        let view = unsafe { browser.QueryActiveShellView() }.ok()?;
        let hwnd = unsafe { view.GetWindow() }.ok()?;
        let folder: IFolderView = view.cast().ok()?;
        Some((hwnd, unsafe { folder.GetFolder::<IShellItem>() }.ok()?))
    }

    fn folder_target(item: &IShellItem) -> Target {
        let Some(path) = display_name(item, SIGDN_FILESYSPATH) else {
            return Target::Fallback("virtual folder");
        };
        if !std::path::Path::new(&path).is_dir() {
            return Target::Fallback("not a folder");
        }
        let label = display_name(item, SIGDN_NORMALDISPLAY).unwrap_or_default();
        Target::Folder(path, label)
    }

    fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
        let name: PWSTR = unsafe { item.GetDisplayName(kind) }.ok()?;
        let text = unsafe { name.to_string() }.ok();
        unsafe { CoTaskMemFree(Some(name.0 as _)) };
        text.filter(|s| !s.is_empty())
    }
}
