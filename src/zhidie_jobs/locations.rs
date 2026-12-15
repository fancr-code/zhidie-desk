use super::*;
use crate::zhidie_cleanup::{self as cleanup, Ctx, Done, Item, Plan};
use sha2::{Digest, Sha256};
use std::os::windows::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
    io::AsRawHandle,
};
use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{FileBasicInfo, FileDispositionInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx, SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_BASIC_INFO, FILE_DISPOSITION_INFO},
    System::SystemInformation::GetSystemDirectoryW,
};

const UNSAFE: &str = "位置不在当前用户目录内，或含有链接，已拒绝操作";
const CHANGED: &str = "文件有变化，请重新扫描并确认";
const UNAVAILABLE: &str = "打不开这个位置，请复制路径后在云电脑上查看";
const TOO_MANY: &str = "文件太多，无法在这里清除，请打开文件夹手动处理";
pub(super) const SLOW: &str = "扫描时间不够，没有检查这个位置，请打开文件夹查看";
// One row may not hold up the categories scanned before it, nor hold this many handles while clearing.
pub(super) const ROW_ENTRIES: u64 = 50_000;
pub(super) const SCAN_BUDGET: Duration = Duration::from_secs(20);

fn label(key: &str) -> &'static str {
    match key {
        "workbench" => "编程工作台的程序、设置和登录",
        "workbench_cmd" => "编程工作台的启动命令",
        "claude" => "Claude 命令行的登录和设置",
        "claude_json" => "Claude 命令行的个人配置文件",
        "codex" => "Codex 命令行的登录和设置",
        "edge_login" => "Edge 的网站登录和保存的密码",
        "chrome_login" => "Chrome 的网站登录和保存的密码",
        "firefox_login" => "Firefox 的网站登录和保存的密码",
        "cloud_logs" => "云电脑服务的日志和缓存",
        "gemini" => "Gemini 命令行的登录和设置",
        "agents" => "智能体的个人设置和技能文件",
        "antigravity" => "Antigravity 的个人设置",
        "antigravity_data" => "Antigravity 的登录和本地设置",
        "wechat" => "微信的本地聊天文件（旧版）",
        "wechat_new" => "微信的本地聊天文件",
        "qq" => "QQ 的本地聊天文件",
        "wxwork" => "企业微信的本地聊天文件",
        _ => "",
    }
}

pub(super) fn impact(key: &str) -> &'static str {
    match key {
        "workbench" => "会删除编程工作台的程序、设置和登录信息，保留项目。使用这台云电脑的人需要重新安装并登录工作台。",
        "workbench_cmd" => "只删启动命令。这台云电脑上的人将无法用原命令启动编程工作台，登录信息保留。",
        "claude" => "会删除 Claude 命令行的登录和设置文件，保留项目和会话记录。这台云电脑上的人需要重新登录和配置 Claude。",
        "claude_json" => "会删除这份 Claude 配置，包括账号、项目偏好和工具连接。这台云电脑上的人可能需要重新登录和配置 Claude。",
        "codex" => "会删除 Codex 命令行的登录和配置文件，保留项目和会话记录。这台云电脑上的人需要重新登录和配置 Codex。",
        "edge_login" => "会删除 Edge 各常用配置中的网站数据、会话、自动填充信息和本机保存的密码。这台云电脑上的人需要重新登录网站，收藏夹保留。",
        "chrome_login" => "会删除 Chrome 各常用配置中的网站数据、会话、自动填充信息和本机保存的密码。这台云电脑上的人需要重新登录网站，书签保留。",
        "firefox_login" => "会删除 Firefox 各配置中的网站登录、会话、本机保存的密码，以及存在 Firefox 里的个人证书私钥（没有备份就无法恢复）。这台云电脑上的人需要重新登录网站，书签保留。",
        "cloud_logs" => "只删这台云电脑上服务的日志和缓存，影响所有使用者排查问题，不删除服务程序和登录信息。",
        "gemini" => "会删除 Gemini 命令行的账号和设置文件。这台云电脑上的人需要重新登录和配置 Gemini。",
        "agents" => "会删除这个文件夹里的全部文件，包括个人设置、技能文件和放在里面的其他文件。使用这些智能体的人需要重新配置。",
        "antigravity" | "antigravity_data" => "会删除这个位置的 Antigravity 登录、设置和保存在本地的网站数据、会话。这台云电脑上的人需要重新登录和配置 Antigravity。",
        "wechat" | "wechat_new" => "会删除这个微信文件夹里的全部文件，包括所有账号的聊天记录、图片、收发文件和放在里面的其他文件。这台云电脑上的人可能需要重新登录，本地记录无法恢复。",
        "qq" => "会删除这个 QQ 文件夹里的全部文件，包括所有账号的聊天记录、图片、收发文件和放在里面的其他文件。这台云电脑上的人可能需要重新登录，本地记录无法恢复。",
        "wxwork" => "会删除这个企业微信文件夹里的全部文件，包括所有账号的聊天记录、图片、收发文件和放在里面的其他文件。这台云电脑上的人可能需要重新登录，本地记录无法恢复。",
        _ => "",
    }
}

fn validate(ctx: &Ctx, key: &str, path: &Path) -> Result<()> {
    if !cleanup::plain_absolute(path) || !cleanup::within(path, &ctx.profile)
        || cleanup::within(&ctx.profile, path) || path.to_str().is_none()
        || path.iter().any(|s| s.to_string_lossy().to_ascii_lowercase().contains("onedrive"))
        || ctx.protected.iter().any(|p| cleanup::within(path, p)
            && !(key == "bridge" && *p == ctx.profile.join("zhidie-local")))
    {
        return Err(UNSAFE.to_owned());
    }
    Ok(())
}

// Not yet validated: bulk cleanup keeps the login files here even where the row itself is refused.
pub(super) fn codex_home(ctx: &Ctx) -> PathBuf {
    std::env::var_os("CODEX_HOME").filter(|s| !s.is_empty())
        .map(PathBuf::from).unwrap_or_else(|| ctx.profile.join(".codex"))
}

pub(super) fn path(ctx: &Ctx, key: &str) -> Result<PathBuf> {
    let profile = &ctx.profile;
    let docs = |name: &str| ctx.known.get("documents").map(|p| p.join(name)).ok_or(UNSAFE);
    let root = match key {
        "recycle" => return Ok("shell:RecycleBinFolder".into()),
        "clipboard" => return Ok("ms-settings:clipboard".into()),
        "desktop" | "documents" | "downloads" | "pictures" | "videos" | "music" | "recent" | "temp" => {
            let (root, redirected) = cleanup::category_root(ctx, key);
            root.filter(|_| !redirected).ok_or(UNSAFE)?.to_path_buf()
        }
        "browser_edge" | "edge_login" => cleanup::browser_root(ctx, "browser_edge"),
        "browser_chrome" | "chrome_login" => cleanup::browser_root(ctx, "browser_chrome"),
        "firefox_login" => profile.join(r"AppData\Roaming\Mozilla\Firefox\Profiles"),
        "t3_data" | "workbench" => profile.join(".t3"),
        "workbench_cmd" => profile.join(r".local\bin\t3.cmd"),
        "bridge" => profile.join("zhidie-local"),
        "ssh_keys" => profile.join(".ssh"),
        "claude" => profile.join(".claude"),
        "claude_json" => profile.join(".claude.json"),
        "codex" => codex_home(ctx),
        "cloud_logs" => ctx.local_appdata.join("ZhidieAgentCloud"),
        "gemini" => profile.join(".gemini"),
        "agents" => profile.join(".agents"),
        "antigravity" => profile.join(".antigravity"),
        "antigravity_data" => profile.join(r"AppData\Roaming\Antigravity"),
        "wechat" => docs("WeChat Files")?,
        "wechat_new" => docs("xwechat_files")?,
        "qq" => docs("Tencent Files")?,
        "wxwork" => docs("WXWork")?,
        _ => return Err("请选择清单中的位置".to_owned()),
    };
    validate(ctx, key, &root)?;
    Ok(root)
}

pub(super) fn open(ctx: &Ctx, key: &str) -> Result<()> {
    use winapi::um::{shellapi::ShellExecuteW, winuser::SW_SHOWNORMAL};
    if matches!(key, "git_credentials" | "api_keys") {
        // These two stores have no user folder. Launch only the fixed Windows editors.
        let mut buffer = [0u16; 260];
        let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
        if len == 0 || len >= buffer.len() { return Err(UNAVAILABLE.to_owned()); }
        let system = PathBuf::from(String::from_utf16(&buffer[..len]).map_err(|_| UNAVAILABLE)?);
        let mut cmd = if key == "git_credentials" {
            let mut cmd = Command::new(system.join("control.exe"));
            cmd.args(["/name", "Microsoft.CredentialManager"]);
            cmd
        } else {
            let mut cmd = Command::new(system.join("rundll32.exe"));
            cmd.arg(system.join("sysdm.cpl,EditEnvironmentVariables"));
            cmd
        };
        return cmd.current_dir(system).spawn().map(|_| ()).map_err(|_| UNAVAILABLE.to_owned());
    }
    let mut root = path(ctx, key)?;
    let _pins;
    if !matches!(key, "recycle" | "clipboard") {
        if matches!(key, "workbench_cmd" | "claude_json") {
            root.pop();
        }
        _pins = cleanup::pin_directories(&root).map_err(|_| UNAVAILABLE.to_owned())?;
        if key == "codex" && root != ctx.profile.join(".codex")
            && !["auth.json", "config.toml"].iter().any(|name| {
                fs::symlink_metadata(root.join(name)).is_ok_and(|m| m.is_file() && m.file_attributes() & 0x400 == 0)
            })
        {
            return Err(UNAVAILABLE.to_owned());
        }
    }
    let target: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
    let result = unsafe {
        ShellExecuteW(std::ptr::null_mut(), std::ptr::null(), target.as_ptr(),
            std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL)
    };
    if result as isize <= 32 { return Err(UNAVAILABLE.to_owned()); }
    Ok(())
}

fn application(key: &str) -> (&'static str, &'static [&'static str]) {
    match key {
        "workbench" | "workbench_cmd" => ("编程工作台", &["t3.exe", "T3 Code.exe", "t3-code.exe", "t3-server.exe"]),
        "claude" | "claude_json" => ("Claude", &["claude.exe"]),
        "codex" => ("Codex", &["codex.exe", "codex-x86_64-pc-windows-msvc.exe", "codex-aarch64-pc-windows-msvc.exe"]),
        "edge_login" => ("Edge", &["msedge.exe"]),
        "chrome_login" => ("Chrome", &["chrome.exe"]),
        "firefox_login" => ("Firefox", &["firefox.exe"]),
        "cloud_logs" => ("云电脑服务", &["ZhidieAgentCloud.exe", "zhidie-agent-cloud.exe"]),
        "gemini" => ("Gemini", &["gemini.exe"]),
        "antigravity" | "antigravity_data" => ("Antigravity", &["Antigravity.exe"]),
        "wechat" | "wechat_new" => ("微信", &["WeChat.exe", "Weixin.exe"]),
        "qq" => ("QQ", &["QQ.exe"]),
        "wxwork" => ("企业微信", &["WXWork.exe"]),
        _ => ("智能体", &["claude.exe", "codex.exe", "gemini.exe", "Antigravity.exe"]),
    }
}

fn closed(key: &str) -> Result<()> {
    let (app, processes) = application(key);
    if cleanup::running_in_session(processes).map_err(|_| format!("无法确认{app}是否在运行，请稍后重试"))? {
        return Err(format!("{app} 正在运行，请先关闭后再清除"));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Pick { Skip, File, Folder, Tree }

fn database(name: &str, bases: &[&str]) -> bool {
    bases.iter().any(|base| name.strip_prefix(*base)
        .is_some_and(|suffix| matches!(suffix, "" | "-journal" | "-wal" | "-shm")))
}

fn member(key: &str, root: &Path, file: &Path) -> Pick {
    use Pick::*;
    let Ok(relative) = file.strip_prefix(root) else { return Skip; };
    let names: Vec<_> = relative.iter().map(|part| part.to_string_lossy().to_ascii_lowercase()).collect();
    let parts: Vec<_> = names.iter().map(String::as_str).collect();
    match (key, parts.as_slice()) {
        ("workbench", ["runtime"] | ["userdata", "clerk"]) if legacy_cleanup::t3_kept(root, file) => Tree,
        ("workbench", _) if legacy_cleanup::t3_kept(root, file) => File,
        ("workbench", ["userdata"] | ["userdata", "secrets" | "providers" | "provider-auth"]
            | ["userdata", "provider-auth", _] | ["userdata", "providers", "codex" | "antigravity"]
            | ["userdata", "providers", "codex" | "antigravity", _]
            | ["userdata", "providers", "codex", _, "shadow"]
            | ["userdata", "providers", "antigravity", _, "antigravity-acp"]) => Folder,
        ("claude", [".credentials.json" | "credentials.json" | "settings.json" | "settings.local.json"
            | ".mcp.json" | "config.json"]) => File,
        ("codex", ["auth.json" | "config.toml"]) => File,
        ("gemini", ["oauth_creds.json" | "google_accounts.json" | "settings.json" | ".env"
            | "mcp-oauth-tokens.json"]) => File,
        ("antigravity" | "antigravity_data", ["settings.json" | "auth.json" | "config.json" | "argv.json"]
            | ["user", "settings.json"]) => File,
        ("antigravity" | "antigravity_data", ["user"] | ["user", "globalstorage"]) => Folder,
        ("antigravity" | "antigravity_data", ["user", "globalstorage", name])
            if database(name, &["state.vscdb"]) || *name == "state.vscdb.backup" => File,
        ("cloud_logs", ["logs" | "log" | "cache" | "caches" | "code cache" | "gpucache"]) => Tree,
        ("cloud_logs", [name]) if name.ends_with(".log") || name.rsplit_once(".log.")
            .is_some_and(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())) => File,
        ("edge_login" | "chrome_login", [_]) if relative.to_str().is_some_and(cleanup::browser_profile) => Folder,
        ("edge_login" | "chrome_login", [_, tail @ ..])
        | ("antigravity" | "antigravity_data", tail) => match tail {
            ["network"] => Folder,
            ["network", name] if database(name, &["cookies"]) => File,
            [name] if database(name, &["cookies", "login data", "login data for account", "web data"]) => File,
            ["local storage" | "session storage" | "indexeddb" | "service worker" | "webstorage"
                | "sessions" | "sync data"] => Tree,
            _ => Skip,
        },
        ("firefox_login", [_]) => Folder,
        ("firefox_login", [_, "sessionstore-backups"]) => Tree,
        ("firefox_login", [_, name]) if database(name, &["cookies.sqlite", "key4.db", "key3.db", "signons.sqlite"])
            || matches!(*name, "logins.json" | "logins-backup.json" | "sessionstore.jsonlz4") => File,
        _ => Skip,
    }
}

// The private manifest holds one fingerprint per row. Even very large caches don't take
// space away from the existing cleanup list. Only the item goes to the UI.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Snapshot {
    #[serde(flatten)]
    pub plan: Plan,
    fingerprint: String,
}

struct Inventory<'a> {
    ctx: &'a Ctx,
    root: &'a Path,
    item: &'a mut Item,
    check: &'a dyn Fn() -> Result<()>,
    hash: Sha256,
    delete: bool,
    limit: u64,
    seen: u64,
    handles: Vec<fs::File>,
    directories: Vec<fs::File>,
}

impl Inventory<'_> {
    fn walk(&mut self, path: &Path, pick: Pick) -> Result<()> {
        if matches!(pick, Pick::Skip) { return Ok(()); }
        self.seen += 1;
        if self.seen > self.limit { return Err(TOO_MANY.to_owned()); }
        if self.seen % 64 == 1 { (self.check)()?; }
        let key = self.item.key.as_str();
        validate(self.ctx, key, path)?;
        if path.components().count() > 64 { return Err(UNSAFE.to_owned()); }
        let metadata = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if path == self.root && e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err("无法核对文件，请检查权限后重新扫描".to_owned()),
        };
        if metadata.file_attributes() & 0x400 != 0 { return Err(UNSAFE.to_owned()); }
        if metadata.is_dir() {
            if matches!(pick, Pick::File) { return Err(UNSAFE.to_owned()); }
            let mut pins = cleanup::pin_directories(path).map_err(|_| UNSAFE.to_owned())?;
            const UNLISTED: &str = "无法完整检查文件夹，请检查权限后重新扫描";
            let mut children = Vec::new();
            for entry in fs::read_dir(path).map_err(|_| UNLISTED)? {
                children.push(entry.map_err(|_| UNLISTED)?.path());
                if children.len() as u64 > self.limit { return Err(TOO_MANY.to_owned()); }
            }
            children.sort_unstable();
            for child in children {
                let next = if matches!(pick, Pick::Tree) { Pick::Tree }
                    else { member(&self.item.key, self.root, &child) };
                self.walk(&child, next)?;
            }
            if self.delete {
                self.directories.push(pins.pop().ok_or(UNSAFE)?);
            }
            return Ok(());
        }
        if matches!(pick, Pick::Folder) || !metadata.is_file()
            || (path == self.root && !matches!(pick, Pick::File)) {
            return Err(UNSAFE.to_owned());
        }
        if self.item.count % 64 == 0 { (self.check)()?; }
        let busy = || format!("{} 的文件被占用或无法访问，请先关闭后再清除", application(key).0);
        if self.delete && metadata.permissions().readonly() { return Err(busy()); }
        // FILE_READ_ATTRIBUTES, plus DELETE only for preflight. Never request FILE_READ_DATA.
        let file = OpenOptions::new().access_mode(if self.delete { 0x10080 } else { 0x80 })
            .share_mode(if self.delete { 0 } else { 7 }).custom_flags(0x00200000)
            .open(path).map_err(|_| busy())?;
        let handle = HANDLE(file.as_raw_handle());
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let mut basic = FILE_BASIC_INFO::default();
        unsafe {
            GetFileInformationByHandle(handle, &mut info).map_err(|_| busy())?;
            GetFileInformationByHandleEx(handle, FileBasicInfo, (&mut basic as *mut FILE_BASIC_INFO).cast(),
                std::mem::size_of_val(&basic) as u32).map_err(|_| busy())?;
        }
        if info.dwFileAttributes & (0x10 | 0x400) != 0 || info.nNumberOfLinks != 1 {
            return Err(UNSAFE.to_owned());
        }
        let bytes = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
        serde_json::to_writer(&mut self.hash, &(path, bytes, basic.LastWriteTime, basic.CreationTime,
            basic.ChangeTime, info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
            .map_err(|_| CHANGED.to_owned())?;
        self.item.count += 1;
        self.item.bytes = self.item.bytes.saturating_add(bytes);
        if self.delete { self.handles.push(file); }
        Ok(())
    }
}

fn inventory<'a>(ctx: &'a Ctx, root: &'a Path, item: &'a mut Item, delete: bool, limit: u64,
    check: &'a dyn Fn() -> Result<()>) -> Result<Inventory<'a>> {
    let pick = match item.key.as_str() {
        "workbench_cmd" | "claude_json" => Pick::File,
        "agents" | "wechat" | "wechat_new" | "qq" | "wxwork" => Pick::Tree,
        _ => Pick::Folder,
    };
    let mut data = Inventory { ctx, root, item, check, hash: Sha256::new(), delete, limit, seen: 0,
        handles: Vec::new(), directories: Vec::new() };
    let parent = root.parent().ok_or(UNSAFE)?;
    data.directories = match cleanup::pin_directories(parent) {
        Ok(pins) => pins,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(data),
        Err(_) => return Err(UNSAFE.to_owned()),
    };
    data.walk(root, pick)?;
    Ok(data)
}

fn item(key: &str) -> Item {
    Item { key: key.to_owned(), label: label(key).to_owned(), count: 0, bytes: 0,
        skipped: false, note: String::new() }
}

pub(super) fn scan(ctx: &Ctx, key: &str, check: &dyn Fn() -> Result<()>) -> Snapshot {
    scan_within(ctx, key, ROW_ENTRIES, check)
}

pub(super) fn scan_within(ctx: &Ctx, key: &str, limit: u64, check: &dyn Fn() -> Result<()>) -> Snapshot {
    let mut item = item(key);
    let result = path(ctx, key).and_then(|root| {
        let data = inventory(ctx, &root, &mut item, false, limit, check)?;
        Ok(format!("{:x}", data.hash.finalize()))
    });
    let fingerprint = result.unwrap_or_else(|reason| {
        item.skipped = true;
        item.note = reason;
        String::new()
    });
    Snapshot { plan: Plan { item, files: Vec::new() }, fingerprint }
}

pub(super) fn run(ctx: &Ctx, snapshot: &Snapshot, check: impl Fn() -> Result<()>) -> Result<Done> {
    let expected = &snapshot.plan.item;
    let key = expected.key.as_str();
    if !MANUAL_KEYS.contains(&key) || expected.skipped || expected.count == 0 { return Err(CHANGED.to_owned()); }
    check()?;
    closed(key)?;
    let root = path(ctx, key)?;
    let mut actual = item(key);
    let data = inventory(ctx, &root, &mut actual, true, ROW_ENTRIES, &check)?;
    if data.item.count != expected.count || format!("{:x}", data.hash.finalize()) != snapshot.fingerprint {
        return Err(CHANGED.to_owned());
    }
    // All files are exclusively held and all ancestors pinned before the first disposition.
    closed(key)?;
    let mut removed = 0;
    for file in data.handles {
        if let Err(reason) = check() {
            return Ok(Done::finished(key, removed, expected.count - removed, reason));
        }
        let info = FILE_DISPOSITION_INFO { DeleteFile: true.into() };
        if unsafe { SetFileInformationByHandle(HANDLE(file.as_raw_handle()), FileDispositionInfo,
            &info as *const _ as *const _, std::mem::size_of_val(&info) as u32) }.is_err() {
            return Ok(Done::finished(key, removed, expected.count - removed,
                format!("{} 的文件无法删除，请先关闭后再清除", application(key).0)));
        }
        removed += 1;
    }
    Ok(Done::finished(key, removed, 0, String::new()))
}
