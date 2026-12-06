//! T3 jobs use the managed heartbeat; pairing links stay scoped to the logged-in account.
use hbb_common::{
    config::{Config, LocalConfig},
    sodiumoxide::{self, base64, crypto::{box_, sealedbox}, utils},
};
use std::{collections::HashMap, sync::{Mutex, OnceLock}, time::{Duration, Instant}};

const ACTIONS: [&str; 4] = ["install", "uninstall", "pair", "status"];
const NETWORK_ERROR: &str = "连接平台失败，请稍后重试";
type Result<T> = std::result::Result<T, String>;
static CONTROLLERS: OnceLock<Mutex<HashMap<String, Controller>>> = OnceLock::new();
static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Default)]
struct Controller {
    // sha256 of the access token that started the job: another account on this PC sees nothing.
    account: String,
    run: u64,
    state: String,
    step: String,
    version: String,
    ip: String,
    port: u16,
    healthy: bool,
    error: String,
    link: Option<PairLink>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PairLink {
    url: String,
    app: String,
    expires: String,
}

fn erase(value: &mut String) {
    let mut bytes = std::mem::take(value).into_bytes();
    utils::memzero(&mut bytes);
}

impl Drop for PairLink {
    fn drop(&mut self) {
        erase(&mut self.url);
        erase(&mut self.app);
        erase(&mut self.expires);
    }
}

fn controllers() -> &'static Mutex<HashMap<String, Controller>> {
    CONTROLLERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn account_of(token: &str) -> String {
    use sha2::{Digest, Sha256};
    if token.is_empty() { return String::new(); }
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

fn account_key() -> String {
    account_of(&LocalConfig::get_option("access_token"))
}

/// The entry for `id` if it belongs to the logged-in account; an entry of another (or no)
/// account is dropped, which zeroes any pairing link it held.
fn owned<'a>(table: &'a mut HashMap<String, Controller>, id: &str) -> Option<&'a mut Controller> {
    let account = account_key();
    if table.get(id).map_or(false, |state| account.is_empty() || state.account != account) {
        table.remove(id);
    }
    table.get_mut(id)
}

fn valid_url(value: &str) -> bool {
    if !value.bytes().all(|b| b > 32 && b < 127) || value.contains('\\') {
        return false;
    }
    let Ok(url) = url::Url::parse(value) else { return false; };
    let Some(host) = url.host_str() else { return false; };
    url.scheme() == "https" && (host == "fancr.top" || host.ends_with(".fancr.top"))
        && value.strip_prefix("https://").and_then(|s| s.split(['/', '?', '#']).next())
            .map_or(false, |s| s.eq_ignore_ascii_case(host))
        && url.username().is_empty() && url.password().is_none() && url.port().is_none()
        && url.query().is_none() && url.fragment().is_none()
}

fn endpoint(path: &str) -> Result<url::Url> {
    let api = crate::get_api_server(Config::get_option("api-server"), Config::get_option("custom-rendezvous-server"));
    if !valid_url(&api) { return Err("T3 Code 仅支持知迭平台 HTTPS 服务".to_owned()); }
    let mut url = url::Url::parse(&api).map_err(|_| NETWORK_ERROR.to_owned())?;
    url.set_path(&format!("/zhidie/{path}"));
    Ok(url)
}

fn post(client: &reqwest::blocking::Client, path: &str, body: &serde_json::Value,
        token: Option<&str>, timeout: Duration) -> Result<serde_json::Value> {
    let mut request = client.post(endpoint(path)?).timeout(timeout).json(body);
    if let Some(token) = token { request = request.bearer_auth(token); }
    let response = request.send().map_err(|_| NETWORK_ERROR.to_owned())?;
    let code = response.status();
    let body: serde_json::Value = response.json().map_err(|_| "平台响应无效".to_owned())?;
    if !code.is_success() {
        return Err(body["error"].as_str().unwrap_or("平台拒绝了请求").to_owned());
    }
    Ok(body)
}

fn valid_job_name(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn tailnet_ip(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>().map_or(false, |ip| ip.octets()[..2] == [100, 88])
}

pub fn start(id: String, action: String) -> String {
    // Read the login once: the job is sent with exactly the token its owner entry is keyed to.
    let token = LocalConfig::get_option("access_token");
    let account = account_of(&token);
    if account.is_empty() { return "请先登录".to_owned(); }
    if Config::get_option("zhidie-lan") != "Y" { return "请先在 工具 → 虚拟局域网 中开启".to_owned(); }
    if id.is_empty() || !ACTIONS.contains(&action.as_str()) { return "T3 Code 动作无效".to_owned(); }
    let run = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    {
        let mut table = controllers().lock().unwrap();
        if owned(&mut table, &id).is_none() { table.insert(id.clone(), Controller::default()); }
        let state = table.get_mut(&id).unwrap();
        if matches!(state.state.as_str(), "queued" | "running") { return "任务正在进行中".to_owned(); }
        state.account = account;
        state.run = run;
        if action != "status" { state.link = None; }
        state.state = "queued".to_owned();
        state.step = "排队".to_owned();
        state.error.clear();
    }
    let worker_id = id.clone();
    if std::thread::Builder::new().name("zhidie-t3-controller".to_owned()).spawn(move || {
        if let Err(error) = control(&worker_id, &action, run, &token) {
            if let Some(state) = controllers().lock().unwrap().get_mut(&worker_id).filter(|state| state.run == run) {
                state.state = "failed".to_owned();
                state.error = error;
                if action != "status" { state.link = None; }
            }
        }
    }).is_err() {
        if let Some(state) = controllers().lock().unwrap().get_mut(&id).filter(|state| state.run == run) {
            state.state = "failed".to_owned();
            state.error = "无法启动 T3 Code 任务".to_owned();
        }
        return "无法启动 T3 Code 任务".to_owned();
    }
    String::new()
}

fn control(id: &str, action: &str, run: u64, token: &str) -> Result<()> {
    sodiumoxide::init().map_err(|_| "加密初始化失败".to_owned())?;
    let (pk, sk) = box_::gen_keypair();
    let client = crate::hbbs_http::create_anonymous_http_client().map_err(|_| NETWORK_ERROR.to_owned())?;
    let deadline = Instant::now() + Duration::from_secs(900);
    let response = post(&client, "t3", &serde_json::json!({"id": id, "action": action,
        "pk": base64::encode(pk.as_ref(), base64::Variant::Original)}), Some(token), Duration::from_secs(30))?;
    let job = response["job"].as_str().filter(|job| valid_job_name(job))
        .ok_or_else(|| "平台任务无效".to_owned())?;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_secs(3).min(deadline.saturating_duration_since(Instant::now())));
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { break; }
        let body = post(&client, "t3/poll", &serde_json::json!({"id": id, "job": job}),
            Some(token), Duration::from_secs(30).min(remaining))?;
        let link = if let Some(sealed) = body["sealed"].as_str() {
            let encrypted = base64::decode(sealed, base64::Variant::Original).map_err(|_| "配对密文无效".to_owned())?;
            let mut plaintext = sealedbox::open(&encrypted, &pk, &sk).map_err(|_| "配对解密失败".to_owned())?;
            let result = serde_json::from_slice::<PairLink>(&plaintext).map_err(|_| "配对数据无效".to_owned());
            utils::memzero(&mut plaintext);
            let link = result?;
            validate_link(&link)?;
            Some(link)
        } else { None };
        let mut table = controllers().lock().unwrap();
        // Logged out, switched account or restarted for this PC: this run's results are dropped.
        let state = owned(&mut table, id).filter(|state| state.run == run)
            .ok_or_else(|| "任务已取消".to_owned())?;
        state.state = body["state"].as_str().unwrap_or("failed").to_owned();
        state.step = body["step"].as_str().unwrap_or_default().to_owned();
        state.version = body["version"].as_str().unwrap_or_default().to_owned();
        state.ip = body["ip"].as_str().unwrap_or_default().to_owned();
        state.port = body["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(3773);
        state.healthy = body["healthy"].as_bool() == Some(true);
        state.error = body["msg"].as_str().unwrap_or_default().to_owned();
        if link.is_some() { state.link = link; }
        if matches!(state.state.as_str(), "done" | "failed") { return Ok(()); }
    }
    Err("等待云电脑响应超时，请稍后重试".to_owned())
}

fn parse_pair_url(value: &str) -> Result<url::Url> {
    if !value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=%".contains(&byte)) {
        return Err("配对地址无效".to_owned());
    }
    url::Url::parse(value).map_err(|_| "配对地址无效".to_owned())
}

fn validate_link(link: &PairLink) -> Result<()> {
    let url = parse_pair_url(&link.url)?;
    let app = parse_pair_url(&link.app)?;
    if !matches!(url.scheme(), "http" | "https") || !tailnet_ip(url.host_str().unwrap_or_default())
        || url.port_or_known_default() != Some(3773) || !url.username().is_empty() || url.password().is_some()
        || app.scheme() != "t3code" || app.host_str().map_or(true, str::is_empty)
        || chrono::DateTime::parse_from_rfc3339(&link.expires).is_err()
    { return Err("配对地址无效".to_owned()); }
    Ok(())
}

pub fn status(id: String) -> String {
    let mut table = controllers().lock().unwrap();
    let empty = Controller::default();
    let state = owned(&mut table, &id).map(|state| &*state).unwrap_or(&empty);
    serde_json::json!({"state": if state.state.is_empty() { "idle" } else { &state.state },
        "step": state.step, "version": state.version, "ip": state.ip, "port": state.port,
        "healthy": state.healthy, "error": state.error, "has_link": state.link.as_ref().map_or(false, link_live)}).to_string()
}

fn link_live(link: &PairLink) -> bool {
    chrono::DateTime::parse_from_rfc3339(&link.expires).map_or(false, |at| at.timestamp() > chrono::Utc::now().timestamp())
}

pub fn open(id: String) -> String {
    open_target(id, "auto".to_owned())
}

fn link_json(link: Option<&PairLink>) -> String {
    match link.filter(|link| link_live(link)) {
        Some(link) => serde_json::json!(link).to_string(),
        None => "{}".to_owned(),
    }
}

pub fn link(id: String) -> String {
    let mut table = controllers().lock().unwrap();
    link_json(owned(&mut table, &id).and_then(|state| state.link.as_ref()))
}

fn desktop_registered() -> bool {
    #[cfg(windows)]
    {
        // Read HKCU and HKLM directly: an elevated process's HKEY_CLASSES_ROOT leaves out per-user
        // classes, and T3 Code registers its protocol per user.
        desktop_registration().is_ok()
    }
    #[cfg(not(windows))]
    { false }
}

/// Why `t3code://` is not registered, per hive (for the log; no paths or values).
#[cfg(windows)]
fn desktop_registration() -> std::result::Result<(), String> {
    use winreg::{enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE}, RegKey};
    let check = |root| RegKey::predef(root).open_subkey(r"Software\Classes")
        .map_err(|error| format!("Classes: {error}")).and_then(|classes| protocol_check(&classes));
    let user = check(HKEY_CURRENT_USER).err();
    let machine = check(HKEY_LOCAL_MACHINE).err();
    match (user, machine) {
        (Some(user), Some(machine)) => Err(format!("HKCU {user}; HKLM {machine}")),
        _ => Ok(()),
    }
}

/// `t3code` under a `Software\Classes` key: the "URL Protocol" marker and a non-empty open command.
#[cfg(windows)]
fn protocol_check(classes: &winreg::RegKey) -> std::result::Result<(), String> {
    let key = classes.open_subkey("t3code").map_err(|error| format!("t3code: {error}"))?;
    key.get_raw_value("URL Protocol").map_err(|error| format!("URL Protocol: {error}"))?;
    let command: String = key.open_subkey(r"shell\open\command").and_then(|command| command.get_value(""))
        .map_err(|error| format!("open command: {error}"))?;
    if command.trim().is_empty() { return Err("open command is empty".to_owned()); }
    Ok(())
}

#[cfg(windows)]
fn protocol_registered(classes: &winreg::RegKey) -> bool {
    protocol_check(classes).is_ok()
}

/// T3 Code (Electron) registers `t3code://` only when it first starts, not in its installer.
/// When it is installed but not registered yet, write the same per-user keys it would write.
#[cfg(windows)]
fn register_installed_desktop() -> Result<()> {
    let exe = installed_desktop_exe().ok_or_else(|| "找不到已安装的 T3 Code 桌面版".to_owned())?;
    let (classes, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .create_subkey(r"Software\Classes").map_err(|_| "无法注册桌面版协议".to_owned())?;
    write_protocol(&classes, &exe)
}

#[cfg(windows)]
fn write_protocol(classes: &winreg::RegKey, exe: &std::path::Path) -> Result<()> {
    // Fill in only what is missing: an existing open command or description is kept as it is.
    let missing = |key: &winreg::RegKey| key.get_value::<String, _>("").map_or(true, |value| value.trim().is_empty());
    let (key, _) = classes.create_subkey("t3code").map_err(|_| "无法注册桌面版协议".to_owned())?;
    let (command, _) = key.create_subkey(r"shell\open\command").map_err(|_| "无法注册桌面版协议".to_owned())?;
    let set_command = || if missing(&command) { command.set_value("", &format!("\"{}\" \"%1\"", exe.display())) } else { Ok(()) };
    let set_name = || if missing(&key) { key.set_value("", &"URL:t3code") } else { Ok(()) };
    set_command().and_then(|()| set_name())
        .and_then(|()| key.set_value("URL Protocol", &""))
        .map_err(|_| "无法注册桌面版协议".to_owned())
}

/// The per-user install's main executable: `%LOCALAPPDATA%\Programs\t3code\<product>.exe`
/// (electron-builder's default), the only top-level exe that is not its uninstaller.
#[cfg(windows)]
fn installed_desktop_exe() -> Option<std::path::PathBuf> {
    let directory = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").filter(|path| !path.is_empty())?)
        .join("Programs").join("t3code");
    let mut found = std::fs::read_dir(&directory).ok()?.filter_map(|entry| {
        let entry = entry.ok()?;
        let name = entry.file_name().to_string_lossy().to_lowercase();
        (entry.file_type().ok()?.is_file() && name.ends_with(".exe") && !name.starts_with("uninstall"))
            .then(|| entry.path())
    });
    let exe = found.next()?;
    found.next().is_none().then_some(exe)
}

/// The installed desktop app's version, from its per-user uninstall entry (electron-builder NSIS).
#[cfg(windows)]
fn installed_desktop_version() -> Option<String> {
    let uninstall = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Uninstall").ok()?;
    uninstall.enum_keys().filter_map(|name| uninstall.open_subkey(name.ok()?).ok()).find_map(|key| {
        let name: String = key.get_value("DisplayName").ok()?;
        let version: String = key.get_value("DisplayVersion").ok()?;
        (name.starts_with("T3 Code") && !version.trim().is_empty()).then(|| version.trim().to_owned())
    })
}

/// T3 Code's client settings with the UI language defaulted to Chinese (its own default is
/// English, whatever the system language): the new file contents, or `None` to leave the file
/// alone (language already chosen, or not a JSON object we understand).
#[cfg(any(windows, test))]
fn with_default_language(existing: Option<&str>) -> Option<String> {
    let mut settings = match existing {
        None => serde_json::Map::new(),
        Some(text) => match serde_json::from_str::<serde_json::Value>(text) {
            Ok(serde_json::Value::Object(settings)) => settings,
            _ => return None,
        },
    };
    if settings.contains_key("language") { return None; }
    settings.insert("language".to_owned(), serde_json::json!("zh"));
    Some(serde_json::Value::Object(settings).to_string())
}

/// Before the desktop app is used: Chinese UI unless the user picked a language, and no automatic
/// updates, so it stays on the version the platform pins for the cloud PC (T3 Code refuses to work
/// across versions, and its update flow would also update the cloud PC's server).
#[cfg(windows)]
fn prepare_desktop() {
    if let Err(error) = default_desktop_language() { hbb_common::log::warn!("zhidie t3: desktop language: {error}"); }
    if let Err(error) = disable_desktop_auto_update() { hbb_common::log::warn!("zhidie t3: desktop updates: {error}"); }
}

/// Whether the installed desktop app is running (by its executable's file name).
#[cfg(windows)]
fn desktop_running() -> bool {
    use windows::Win32::{Foundation::CloseHandle, System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS}};
    let Some(name) = installed_desktop_exe().and_then(|exe| exe.file_name().map(|name| name.to_string_lossy().to_lowercase()))
        else { return false };
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut running = false;
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                if String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase() == name { running = true; break; }
                if Process32NextW(snapshot, &mut entry).is_err() { break; }
            }
        }
        let _ = CloseHandle(snapshot);
        running
    }
}

#[cfg(windows)]
fn default_desktop_language() -> Result<()> {
    // A running app keeps its settings in memory and saves them back; it would undo or race this.
    if desktop_running() { return Ok(()); }
    // T3 Code's own layout: `%T3CODE_HOME%` or `~/.t3`, then `userdata/client-settings.json`.
    let home = std::env::var_os("T3CODE_HOME").filter(|home| !home.is_empty()).map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|home| std::path::PathBuf::from(home).join(".t3")))
        .ok_or_else(|| "找不到用户目录".to_owned())?;
    let directory = home.join("userdata");
    let path = directory.join("client-settings.json");
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("read: {error}")),
    };
    let Some(contents) = with_default_language(existing.as_deref()) else { return Ok(()) };
    std::fs::create_dir_all(&directory).map_err(|error| format!("mkdir: {error}"))?;
    let temporary = directory.join("client-settings.json.zhidie");
    std::fs::write(&temporary, contents).map_err(|error| format!("write: {error}"))?;
    std::fs::rename(&temporary, &path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        format!("replace: {error}")
    })
}

/// `T3CODE_DISABLE_AUTO_UPDATE` in the user's environment, which the desktop app reads at start.
/// A value the user already set is kept.
#[cfg(windows)]
fn disable_desktop_auto_update() -> Result<()> {
    const NAME: &str = "T3CODE_DISABLE_AUTO_UPDATE";
    let (environment, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .create_subkey("Environment").map_err(|error| format!("open: {error}"))?;
    let value = match environment.get_value::<String, _>(NAME) {
        Ok(value) => value,
        Err(_) if environment.get_raw_value(NAME).is_ok() => return Ok(()), // not a string: the user's, keep it
        Err(_) => {
            environment.set_value(NAME, &"true").map_err(|error| format!("set: {error}"))?;
            // Explorer reloads the user environment on this broadcast. Each window may take up to the
            // timeout, so it runs off the caller's (UI) thread.
            std::thread::spawn(|| unsafe {
                use winapi::um::winuser::{SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE};
                let area = crate::platform::wide_string("Environment");
                let mut result = 0;
                SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, 0, area.as_ptr() as _, SMTO_ABORTIFHUNG, 3000, &mut result);
            });
            "true".to_owned()
        }
    };
    // ShellExecute hands this process's environment to the app it starts.
    if std::env::var_os(NAME).is_none() { std::env::set_var(NAME, value); }
    Ok(())
}

fn pair_target<'a>(link: &'a PairLink, target: &str, installed: bool) -> Result<&'a str> {
    match target {
        "app" if !installed => Err("请先安装 T3 Code 桌面版".to_owned()),
        "app" => Ok(&link.app),
        "browser" => Ok(&link.url),
        "auto" => Ok(if installed { &link.app } else { &link.url }),
        _ => Err("打开方式无效".to_owned()),
    }
}

pub fn open_target(id: String, target: String) -> String {
    if account_key().is_empty() { return "请先登录".to_owned(); }
    let mut table = controllers().lock().unwrap();
    let mut target = {
        let link = owned(&mut table, &id).and_then(|state| state.link.as_ref()).filter(|link| link_live(link));
        let Some(link) = link else { return "配对链接已过期，请重新配对".to_owned(); };
        if let Err(error) = validate_link(link) { return error; }
        let installed = desktop_registered();
        match pair_target(link, &target, installed) {
            Ok(resolved) => {
                let resolved = match parse_pair_url(resolved) { Ok(url) => url, Err(error) => return error };
                #[cfg(windows)]
                if target == "app" || (target == "auto" && installed) { prepare_desktop(); }
                resolved.as_str().to_owned()
            }
            Err(error) => return error,
        }
    };
    // Windows: the shell's "open" verb; `explorer.exe <url>` opens Documents when the URL has a '#'.
    #[cfg(windows)]
    let opened = crate::platform::windows::shell_open(&target).is_ok();
    #[cfg(not(windows))]
    let opened = {
        #[cfg(target_os = "macos")]
        let program = "open";
        #[cfg(not(target_os = "macos"))]
        let program = "xdg-open";
        std::process::Command::new(program).arg(&target).stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().is_ok()
    };
    erase(&mut target);
    if !opened { return "无法打开配对链接".to_owned(); }
    if let Some(state) = owned(&mut table, &id) { state.link = None; }
    String::new()
}

pub fn desktop_status() -> String {
    #[cfg(windows)]
    { desktop::status() }
    #[cfg(not(windows))]
    { serde_json::json!({"installed": false, "state": "idle", "progress": 0, "error": "仅支持 Windows"}).to_string() }
}

pub fn desktop_install() -> String {
    #[cfg(windows)]
    { desktop::install() }
    #[cfg(not(windows))]
    { "仅支持 Windows".to_owned() }
}

#[cfg(any(windows, test))]
#[derive(serde::Deserialize)]
struct DesktopManifest {
    version: String,
    sha256: String,
    size: u64,
    url: String,
}

#[cfg(any(windows, test))]
fn desktop_manifest(value: serde_json::Value) -> Result<DesktopManifest> {
    let manifest: DesktopManifest = serde_json::from_value(value).map_err(|_| "桌面版清单无效".to_owned())?;
    if manifest.version.split('.').count() != 3
        || !manifest.version.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        || manifest.sha256.len() != 64 || !manifest.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || manifest.size == 0 || manifest.size > 1024 * 1024 * 1024 || !valid_url(&manifest.url)
    { return Err("桌面版清单无效".to_owned()); }
    Ok(manifest)
}

#[cfg(windows)]
mod desktop {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{
        fs::{self, OpenOptions}, io::{Read, Write}, os::windows::process::CommandExt,
        path::Path, process::{Command, Stdio},
    };

    struct State {
        state: &'static str,
        progress: u8,
        error: String,
    }

    static STATE: Mutex<State> = Mutex::new(State { state: "idle", progress: 0, error: String::new() });

    pub(super) fn status() -> String {
        // Installed by an earlier build (or by hand) but never started: register it here rather
        // than asking the user to reinstall.
        let installed = match desktop_registration() {
            Ok(()) => true,
            Err(reason) => match register_installed_desktop().and_then(|()| desktop_registration()) {
                Ok(()) => {
                    hbb_common::log::info!("zhidie t3: registered the installed desktop app's protocol ({reason})");
                    true
                }
                Err(error) => {
                    hbb_common::throttled_log!(Duration::from_secs(600), info,
                        "zhidie t3: desktop app not detected: {reason}; self-registration: {error}");
                    false
                }
            },
        };
        // The panel compares this with the cloud PC's version: T3 Code refuses to work across versions.
        let version = if installed { installed_desktop_version().unwrap_or_default() } else { String::new() };
        let state = STATE.lock().unwrap();
        serde_json::json!({"installed": installed, "version": version, "state": state.state,
            "progress": state.progress, "error": state.error}).to_string()
    }

    pub(super) fn install() -> String {
        let token = LocalConfig::get_option("access_token");
        if token.is_empty() { return "请先登录".to_owned(); }
        {
            let mut state = STATE.lock().unwrap();
            if matches!(state.state, "downloading" | "installing") { return "桌面版正在安装".to_owned(); }
            state.state = "downloading";
            state.progress = 0;
            state.error.clear();
        }
        if std::thread::Builder::new().name("zhidie-t3-desktop".to_owned()).spawn(move || {
            let result = download_and_install(&token);
            let mut state = STATE.lock().unwrap();
            match result {
                Ok(()) => { state.state = "done"; state.progress = 100; }
                Err(error) => { state.state = "failed"; state.error = error; }
            }
        }).is_err() {
            let mut state = STATE.lock().unwrap();
            state.state = "failed";
            state.error = "无法启动桌面版安装".to_owned();
            return state.error.clone();
        }
        String::new()
    }

    fn remove(path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("无法清理桌面版安装包".to_owned()),
        }
    }

    fn download_and_install(token: &str) -> Result<()> {
        let client = crate::hbbs_http::create_anonymous_http_client().map_err(|_| NETWORK_ERROR.to_owned())?;
        let value = post(&client, "t3/desktop", &serde_json::json!({}), Some(token), Duration::from_secs(30))
            .map_err(|error| match error.as_str() {
                "请先登录" | "T3 Code 桌面版尚未发布" => error,
                _ => "获取桌面版清单失败".to_owned(),
            })?;
        let manifest = desktop_manifest(value)?;
        let directory = std::env::var_os("LOCALAPPDATA").filter(|path| !path.is_empty())
            .ok_or_else(|| "找不到本机应用目录".to_owned())?;
        let directory = std::path::PathBuf::from(directory).join("ZhidieDesk").join("t3-desktop");
        fs::create_dir_all(&directory).map_err(|_| "无法创建桌面版下载目录".to_owned())?;
        let installer = directory.join(format!("T3-Code-{}-x64.exe", manifest.version));
        let part = installer.with_extension("exe.part");
        remove(&part)?;
        remove(&installer)?;
        let result = (|| {
            download(&client, &manifest, &part)?;
            fs::rename(&part, &installer).map_err(|_| "无法保存桌面版安装包".to_owned())?;
            STATE.lock().unwrap().state = "installing";
            run_installer(&installer)?;
            if !desktop_registered() {
                register_installed_desktop()?;
                if !desktop_registered() { return Err("桌面版协议注册失败".to_owned()); }
            }
            match installed_desktop_version() {
                Some(version) if version != manifest.version => {
                    hbb_common::log::warn!("zhidie t3: desktop installer left {version}, expected {}", manifest.version);
                    return Err(format!("桌面版安装后版本为 {version}，应为 {}", manifest.version));
                }
                Some(_) => {}
                None => hbb_common::log::warn!("zhidie t3: desktop version not found after install"),
            }
            prepare_desktop();
            Ok(())
        })();
        for path in [&part, &installer] {
            if let Err(error) = remove(path) { hbb_common::log::warn!("zhidie t3: {error}"); }
        }
        result
    }

    fn download(client: &reqwest::blocking::Client, manifest: &DesktopManifest, path: &Path) -> Result<()> {
        let response = client.get(&manifest.url).header(reqwest::header::ACCEPT_ENCODING, "identity")
            .timeout(Duration::from_secs(1800)).send().map_err(|_| "桌面版下载失败".to_owned())?;
        if !response.status().is_success() || response.url().as_str() != manifest.url
            || response.content_length().map_or(false, |size| size != manifest.size)
        { return Err("桌面版下载响应无效".to_owned()); }
        let mut response = response.take(manifest.size + 1);
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)
            .map_err(|_| "无法写入桌面版安装包".to_owned())?;
        let mut digest = Sha256::new();
        let mut size = 0_u64;
        let mut buffer = [0_u8; 65536];
        loop {
            let count = response.read(&mut buffer).map_err(|_| "桌面版下载失败".to_owned())?;
            if count == 0 { break; }
            size += count as u64;
            if size > manifest.size { return Err("桌面版安装包大小不符".to_owned()); }
            file.write_all(&buffer[..count]).map_err(|_| "无法写入桌面版安装包".to_owned())?;
            digest.update(&buffer[..count]);
            STATE.lock().unwrap().progress = (size * 100 / manifest.size) as u8;
        }
        if size != manifest.size || !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(&manifest.sha256) {
            return Err("桌面版安装包大小或哈希不符".to_owned());
        }
        file.sync_all().map_err(|_| "无法保存桌面版安装包".to_owned())?;
        Ok(())
    }

    fn run_installer(path: &Path) -> Result<()> {
        // The controller runs in the current user's UI process; never elevate via the host service.
        let mut child = Command::new(path).arg("/S").creation_flags(0x08000000)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .spawn().map_err(|_| "无法启动桌面版安装程序".to_owned())?;
        let deadline = Instant::now() + Duration::from_secs(600);
        let exited = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Err(_) => break Err("无法读取桌面版安装结果".to_owned()),
                Ok(None) if Instant::now() >= deadline => break Err("桌面版安装超时".to_owned()),
                Ok(None) => std::thread::sleep(Duration::from_millis(250)),
            }
        };
        match exited {
            Ok(status) if status.success() => Ok(()),
            Ok(_) => Err("桌面版安装失败".to_owned()),
            Err(error) => {
                child.kill().map_err(|_| "无法停止桌面版安装程序".to_owned())?;
                child.wait().map_err(|_| "无法回收桌面版安装程序".to_owned())?;
                Err(error)
            }
        }
    }
}

pub fn prompt(id: String) -> String {
    if account_key().is_empty() { return "请先登录".to_owned(); }
    let mut table = controllers().lock().unwrap();
    let Some(state) = owned(&mut table, &id).map(|state| &*state).filter(|state| tailnet_ip(&state.ip) && !state.version.is_empty()) else {
        return "请先刷新 T3 Code 状态".to_owned();
    };
    format!(r#"请帮我在这台云电脑（Windows）上把 T3 Code 配好，让我能从自己的电脑通过知迭虚拟局域网使用它。
现状：知迭已安装 T3 Code {version}，命令是 `%USERPROFILE%\.local\bin\t3.cmd`，T3 目录 %USERPROFILE%\.t3，后台服务以当前 Windows 用户运行，
只监听虚拟局域网地址 {ip}:{port}，遥测已关闭。
请按顺序做：
1. 运行 `where claude` 和 `where codex`，看 Claude Code 和 Codex 命令行是否已安装。没装的用官方方式安装（需要 Node.js 就先装 Node.js LTS）。
2. 登录要用我自己的账号：需要我在浏览器里操作的步骤，停下来告诉我该点什么，不要替我输入密码。
3. 如果 T3 后台服务找不到这些命令，用 `t3 service status` 看日志，在 T3 的 Settings → Providers 里设置 Binary path，不要改 service.env 里的 PATH。
4. 不要修改 T3CODE_HOST、T3CODE_PORT、DO_NOT_TRACK、T3CODE_TELEMETRY_ENABLED，不要开启 T3 Connect，不要运行 `t3 up` 或 `t3 connect`。
5. 运行 `t3 service restart`，再运行 `t3 service status` 和 `t3 status --json`，确认服务健康、地址是 http://{ip}:{port}。
6. 不要运行 `t3 pair`，也不要把任何配对链接、令牌、密码写进文件或回复，配对由知迭客户端完成。
最后用一张表告诉我：每个提供方装没装、登没登录、T3 服务是否健康。
注意：Claude Code / Codex 用的是你自己的账号。停止使用这台云电脑前，请在这里退出登录（如 `claude /logout`、`codex logout`），换客户时我们会清除 T3 数据，但不会替你退出这些账号。"#, version=state.version, ip=state.ip, port=state.port)
}

fn login_error(action: &str) -> &'static str {
    if action == "install" { "请先登录云电脑桌面后再安装" } else { "请先登录云电脑桌面后再操作" }
}

// `t3 service install/restart/uninstall` and `t3 uninstall` may start or stop the long-lived
// server; their output is never used, so they run with NUL stdio (see host::run).
#[cfg_attr(not(windows), allow(dead_code))]
fn captures_output(args: &[&str]) -> bool {
    !matches!(args, ["service", "install" | "restart" | "uninstall", ..] | ["uninstall", ..])
}

fn healthy_text(text: &str) -> bool {
    text.lines().any(|line| line.trim().starts_with("Status: installed · t3@"))
        && !text.lines().any(|line| line.trim().starts_with('['))
}

fn firewall_args(install: bool, peers: &serde_json::Value) -> Vec<String> {
    let mut script = "$ErrorActionPreference='Stop'; if (Get-NetFirewallRule -ErrorAction Stop | Where-Object { $_.Name -eq 'ZhidieT3' }) { Remove-NetFirewallRule -Name 'ZhidieT3' -ErrorAction Stop }; ".to_owned();
    if install {
        let peers = peers.as_array().filter(|peers| !peers.is_empty()).and_then(|peers| {
            peers.iter().map(|peer| peer.as_str().filter(|ip| tailnet_ip(ip))).collect::<Option<Vec<_>>>()
        });
        let remote = peers.map(|peers| peers.iter().map(|ip| format!("'{ip}'")).collect::<Vec<_>>().join(","))
            .unwrap_or_else(|| "'100.88.0.0/16'".to_owned());
        script.push_str(&format!("New-NetFirewallRule -Name 'ZhidieT3' -DisplayName 'ZhidieT3' -Direction Inbound -Action Allow -Protocol TCP -LocalPort 3773 -InterfaceAlias 'ZhidieLAN' -RemoteAddress @({remote}) -Profile Any -ErrorAction Stop | Out-Null"));
    }
    vec!["-NoProfile".to_owned(), "-NonInteractive".to_owned(), "-Command".to_owned(), script]
}

fn merge_service_env(existing: &str, ip: &str, port: u16) -> String {
    let forced = [("T3CODE_HOST", ip.to_owned()), ("T3CODE_PORT", port.to_string()),
        ("DO_NOT_TRACK", "1".to_owned()), ("T3CODE_TELEMETRY_ENABLED", "false".to_owned()),
        ("T3CODE_OTEL_SDK_DISABLED", "true".to_owned())];
    let mut lines: Vec<String> = existing.lines().filter(|line| {
        let key = line.trim_start().strip_prefix("export ").unwrap_or(line.trim_start())
            .split('=').next().unwrap_or_default().trim();
        !key.eq_ignore_ascii_case("T3CODE_LAN") && !forced.iter().any(|(k, _)| key.eq_ignore_ascii_case(k))
    }).map(str::to_owned).collect();
    lines.extend(forced.iter().map(|(key, value)| format!("{key}={value}")));
    lines.join("\r\n") + "\r\n"
}

fn parse_pair_output(output: &str) -> Result<PairLink> {
    let field = |prefix: &str| output.lines().find_map(|line| line.trim().strip_prefix(prefix))
        .map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
        .ok_or_else(|| "无法解析 T3 Code 配对结果".to_owned());
    let link = PairLink { url: field("Pairing URL:")?, app: field("App link:")?, expires: field("Expires:")? };
    validate_link(&link)?;
    Ok(link)
}

fn windows_path(value: &str) -> String {
    let value = value.replace('/', "\\");
    value.strip_prefix(r"\\?\").unwrap_or(&value).to_lowercase()
}

fn shim_target(existing: &str, versions: &str) -> Option<String> {
    let mut lines = existing.trim_end().lines();
    if lines.next()? != "@echo off" { return None; }
    let target = lines.next()?.strip_prefix('"')?.strip_suffix("\" %*")?;
    if lines.next().is_some() || target.chars().any(|c| matches!(c, '"' | '%' | '\r' | '\n')) { return None; }
    let target_normal = windows_path(target);
    let prefix = windows_path(versions).trim_end_matches('\\').to_owned() + "\\";
    if !target_normal.starts_with(&prefix) || target_normal.split('\\').any(|p| p == "." || p == "..") { return None; }
    let parts: Vec<_> = target_normal[prefix.len()..].split('\\').collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[1] != "t3.exe" { return None; }
    Some(target.to_owned())
}

pub fn heartbeat(value: &serde_json::Value) {
    #[cfg(windows)]
    host::offer(value);
    #[cfg(not(windows))]
    let _ = value;
}

pub fn run_user(name: &str) {
    #[cfg(windows)]
    host::run_user(name);
    #[cfg(not(windows))]
    let _ = name;
}

#[cfg(any(windows, test))]
fn host_deadline(now: Instant, expires_in: Option<u64>) -> Instant {
    now + Duration::from_secs(expires_in.map_or(840, |left| left.saturating_sub(60).min(840)))
}

#[cfg(windows)]
mod host {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{
        fs::{self, OpenOptions}, io::{Read, Write}, os::windows::process::CommandExt,
        path::{Path, PathBuf}, process::{Command, Output, Stdio},
    };

    const NO_WINDOW: u32 = 0x08000000;
    const LOGIN_FIRST: &str = "请先登录云电脑桌面后再安装";
    static WORK: Mutex<Work> = Mutex::new(Work { busy: false, last: String::new(), result: None });
    // The job the latest heartbeat offered ("" for none). The platform stops offering a job once
    // it is stale (customer change, lease end, timeout) or a wipe is due; a running job checks
    // this before acting as the desktop user and before handing back a pairing link.
    static OFFER: Mutex<String> = Mutex::new(String::new());

    fn still_offered(job: &str) -> bool {
        *OFFER.lock().unwrap() == job
    }

    fn valid_wipe(job: &str) -> bool {
        job.strip_prefix("wipe-").map_or(false, |gen| (1..=12).contains(&gen.len()) && gen.bytes().all(|b| b.is_ascii_digit()))
    }

    struct Work {
        busy: bool,
        last: String,
        result: Option<serde_json::Value>,
    }

    #[derive(serde::Deserialize)]
    struct Job {
        job: String,
        action: String,
        pk: String,
        version: String,
        sha256: String,
        size: u64,
        #[serde(default)]
        url: String,
        #[serde(default)]
        zip: String,
        #[serde(default)]
        ip: String,
        #[serde(default)]
        port: u16,
        #[serde(default)]
        peers: serde_json::Value,
        #[serde(default)]
        user_deadline_ms: u64,
    }

    fn bound() -> bool {
        hbb_common::config::is_incoming_only() && crate::platform::is_installed()
            && crate::zhidie_managed::device_bound()
    }

    // Under the installed ZhidieHost directory (Program Files): unlike ProgramData, a non-admin
    // cannot pre-create it there and keep ownership of it. SYSTEM and the --zhidie-t3 user process
    // both resolve it from the installed executable.
    fn directory() -> Result<PathBuf> {
        let exe = std::env::current_exe().map_err(|_| "找不到 ZhidieHost 安装目录".to_owned())?;
        Ok(exe.parent().ok_or_else(|| "找不到 ZhidieHost 安装目录".to_owned())?.join("t3"))
    }

    fn is_reparse(path: &Path) -> bool {
        use std::os::windows::fs::MetadataExt;
        fs::symlink_metadata(path).map_or(false, |metadata| metadata.file_attributes() & 0x400 != 0)
    }

    /// SYSTEM only: the work directory, refusing links and resetting owner and ACL every time.
    fn secure_directory(deadline: Instant) -> Result<PathBuf> {
        let directory = directory()?;
        let parent = directory.parent().ok_or_else(|| "找不到 ZhidieHost 安装目录".to_owned())?;
        if is_reparse(parent) || is_reparse(&directory) { return Err("T3 Code 目录无效".to_owned()); }
        fs::create_dir_all(&directory).map_err(|_| "无法创建 T3 Code 目录".to_owned())?;
        if is_reparse(&directory) { return Err("T3 Code 目录无效".to_owned()); }
        let mut owner = Command::new("icacls.exe");
        owner.arg(&directory).args(["/setowner", "*S-1-5-18", "/T"]);
        checked(owner, deadline.min(Instant::now() + Duration::from_secs(30)))?;
        let mut acl = Command::new("icacls.exe");
        acl.arg(&directory).args(["/inheritance:r", "/grant:r", "*S-1-5-18:(OI)(CI)(F)",
            "*S-1-5-32-544:(OI)(CI)(F)", "*S-1-5-32-545:(OI)(CI)(RX)"]);
        checked(acl, deadline.min(Instant::now() + Duration::from_secs(30)))?;
        Ok(directory)
    }

    fn valid(job: &Job) -> bool {
        valid_job_name(&job.job) && ACTIONS.contains(&job.action.as_str())
            && job.version.split('.').count() == 3
            && job.version.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            && job.sha256.len() == 64 && job.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            && job.size > 0 && job.size <= 2 * 1024 * 1024 * 1024
            && base64::decode(&job.pk, base64::Variant::Original).map_or(false, |key| key.len() == 32)
    }

    pub(super) fn offer(value: &serde_json::Value) {
        if !crate::platform::is_root() { return; }
        *OFFER.lock().unwrap() = value["job"].as_str().unwrap_or_default().to_owned();
        if !value.is_object() || !bound() { return; }
        let wiping = value["action"].as_str() == Some("wipe");
        if wiping && !value["job"].as_str().map_or(false, valid_wipe) { return; }
        let job = if wiping { None } else {
            if Config::get_option("zhidie-lease-active") != "Y" { return; }
            let Ok(job) = serde_json::from_value::<Job>(value.clone()) else { return; };
            if !valid(&job) { return; }
            Some(job)
        };
        let name = job.as_ref().map_or_else(|| value["job"].as_str().unwrap_or_default(), |job| job.job.as_str()).to_owned();
        let mut work = WORK.lock().unwrap();
        if work.busy { return; }
        let cached = if !wiping && work.last == name { work.result.clone() } else { None };
        if !wiping && work.last == name && cached.is_none() { return; }
        work.last = name.clone();
        work.result = None;
        work.busy = true;
        let token = Config::get_option("zhidie-device-token");
        // Reserve 30 s to report and 30 s of margin, including time already spent queued.
        let deadline = host_deadline(Instant::now(), value.get("expires_in").map(|left| left.as_u64().unwrap_or(0)));
        if std::thread::Builder::new().name("zhidie-t3-host".to_owned()).spawn(move || {
            let mut result = cached.unwrap_or_else(|| match job.as_ref().map_or_else(wipe, |job| execute(job, &token, deadline)) {
                Ok(result) => result,
                Err(error) => serde_json::json!({"state": "failed", "step": "", "msg": error}),
            });
            result["job"] = serde_json::json!(name);
            if result.get("sealed").is_some() && !still_offered(&name) {
                // Never hand a pairing link to a job the platform no longer offers.
                result = serde_json::json!({"job": name, "state": "failed", "step": "", "msg": "任务已失效"});
            }
            let reported = report(&token, result.clone());
            let mut work = WORK.lock().unwrap();
            work.busy = false;
            // Keep only ciphertext if the report needs retrying on the next heartbeat.
            work.result = if reported.is_err() { Some(result) } else { None };
        }).is_err() {
            work.busy = false;
            work.last.clear();
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie t3: worker unavailable");
        }
    }

    fn report(token: &str, mut result: serde_json::Value) -> Result<()> {
        if !bound() || Config::get_option("zhidie-device-token") != token { return Err("设备绑定已改变".to_owned()); }
        result["id"] = serde_json::json!(Config::get_id());
        result["token"] = serde_json::json!(token);
        let response = crate::zhidie_managed::device_post(endpoint("t3/result")?, &result, Duration::from_secs(30))
            .map_err(|_| NETWORK_ERROR.to_owned())?;
        let code = response.status();
        let body: serde_json::Value = response.json().map_err(|_| "平台响应无效".to_owned())?;
        if !code.is_success() {
            return Err(body["error"].as_str().unwrap_or("平台拒绝了请求").to_owned());
        }
        Ok(())
    }

    fn remaining(deadline: Instant) -> Result<Duration> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { return Err("T3 Code 任务超时".to_owned()); }
        Ok(left)
    }

    fn step(job: &Job, token: &str, label: &str, deadline: Instant) -> Result<()> {
        remaining(deadline - Duration::from_secs(30))?;
        report(token, serde_json::json!({"job": job.job, "state": "running", "step": label,
            "version": job.version, "ip": job.ip, "port": 3773}))
    }

    fn verify(path: &Path, job: &Job) -> Result<()> {
        let mut file = fs::File::open(path).map_err(|_| "无法读取 T3 Code 安装包".to_owned())?.take(job.size + 1);
        let mut digest = Sha256::new();
        let mut size = 0_u64;
        let mut buffer = [0_u8; 65536];
        loop {
            let count = file.read(&mut buffer).map_err(|_| "无法读取 T3 Code 安装包".to_owned())?;
            if count == 0 { break; }
            size += count as u64;
            digest.update(&buffer[..count]);
        }
        if size != job.size || !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(&job.sha256) {
            return Err("T3 Code 安装包大小或 SHA256 校验失败".to_owned());
        }
        Ok(())
    }

    fn remove(path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("无法清理 T3 Code 任务文件".to_owned()),
        }
    }

    fn download(job: &Job, path: &Path, deadline: Instant) -> Result<()> {
        remaining(deadline)?;
        if verify(path, job).is_ok() { return Ok(()); }
        remove(path)?;
        if !valid_url(&job.url) { return Err("T3 Code 下载地址无效".to_owned()); }
        let result = (|| {
            let mut response = crate::hbbs_http::create_http_client_with_url_strict(&job.url)
                .map_err(|_| "T3 Code 下载连接失败".to_owned())?
                .get(&job.url).timeout(remaining(deadline)?.min(Duration::from_secs(240))).send()
                .map_err(|_| "T3 Code 下载失败".to_owned())?
                .error_for_status().map_err(|_| "T3 Code 下载失败".to_owned())?;
            if response.url().as_str() != job.url || response.content_length().map_or(false, |n| n != job.size) {
                return Err("T3 Code 下载响应无效".to_owned());
            }
            let mut file = OpenOptions::new().write(true).create_new(true).open(path)
                .map_err(|_| "无法写入 T3 Code 安装包".to_owned())?;
            let size = std::io::copy(&mut response.take(job.size + 1), &mut file)
                .map_err(|_| "T3 Code 下载失败".to_owned())?;
            file.sync_all().map_err(|_| "无法保存 T3 Code 安装包".to_owned())?;
            drop(file);
            if size != job.size { return Err("T3 Code 安装包大小不符".to_owned()); }
            verify(path, job)
        })();
        if result.is_err() { remove(path)?; }
        result
    }

    // stdout may contain a pairing token: never inherit a console, log it or include it in errors.
    // `capture == false` gives the command NUL stdio. `t3 service install/restart` may start the
    // long-lived server, which would inherit our pipe handles and keep them open; the readers are
    // also bounded so a grandchild holding a pipe can never hang the job.
    fn run(mut command: Command, deadline: Instant, capture: bool) -> Result<Output> {
        if Instant::now() >= deadline { return Err("T3 Code 命令超时".to_owned()); }
        let io = || if capture { Stdio::piped() } else { Stdio::null() };
        command.creation_flags(NO_WINDOW).stdin(Stdio::null()).stdout(io()).stderr(io());
        let mut child = command.spawn().map_err(|_| "无法运行 T3 Code 命令".to_owned())?;
        let stdout = child.stdout.take().map(|s| Reader::start(Box::new(s)));
        let stderr = child.stderr.take().map(|s| Reader::start(Box::new(s)));
        if capture && (stdout.is_none() || stderr.is_none()) {
            let _ = child.kill();
            let _ = child.wait();
            for reader in [stdout, stderr].into_iter().flatten() { reader.abandon(); }
            return Err("无法读取命令结果".to_owned());
        }
        let end = deadline.min(Instant::now() + Duration::from_secs(120));
        let status = loop {
            match child.try_wait() {
                Err(_) => break Err("无法等待 T3 Code 命令".to_owned()),
                Ok(Some(status)) => break Ok(status),
                Ok(None) if Instant::now() >= end => {
                    let killed = child.kill().is_ok() && child.wait().is_ok();
                    break Err(if killed { "T3 Code 命令超时" } else { "无法终止超时命令" }.to_owned());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            }
        };
        // The command has exited, so everything it wrote is already in the pipe. Wait a short, fixed
        // time for EOF; if something it started (the T3 server) still holds the pipe open, keep what
        // was read by then instead of waiting for it.
        let until = Instant::now() + Duration::from_secs(5);
        let collect = |reader: Option<Reader>| reader.map_or(Ok(Vec::new()), |reader| reader.finish(until));
        let stdout = collect(stdout);
        let stderr = collect(stderr);
        match (status, stdout, stderr) {
            (Ok(status), Ok(stdout), Ok(stderr)) => Ok(Output { status, stdout, stderr }),
            (status, stdout, stderr) => {
                let mut error = None;
                for part in [stdout, stderr] {
                    match part {
                        Ok(mut bytes) => utils::memzero(&mut bytes),
                        Err(e) => { error.get_or_insert(e); }
                    }
                }
                Err(status.err().or(error).unwrap_or_else(|| "无法读取命令结果".to_owned()))
            }
        }
    }

    // Reads one pipe on its own thread into a buffer the caller takes or wipes. Once finished or
    // abandoned (a grandchild may still hold the pipe), whatever it reads later is zeroed chunk by
    // chunk and dropped, so no output outlives the command.
    struct Reader(std::sync::Arc<(Mutex<ReadState>, std::sync::Condvar)>);

    #[derive(Default)]
    struct ReadState { bytes: Vec<u8>, done: bool, failed: bool, abandoned: bool }

    impl Reader {
        fn start(mut stream: Box<dyn Read + Send>) -> Reader {
            let shared = std::sync::Arc::new((Mutex::new(ReadState::default()), std::sync::Condvar::new()));
            let state = shared.clone();
            std::thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                loop {
                    let read = stream.read(&mut chunk);
                    let (lock, ready) = &*state;
                    let Ok(mut st) = lock.lock() else { utils::memzero(&mut chunk); return; };
                    match read {
                        Ok(0) => st.done = true,
                        Ok(n) if !st.abandoned && !st.failed && st.bytes.len() + n <= 65536 =>
                            st.bytes.extend_from_slice(&chunk[..n]),
                        Ok(_) => if !st.abandoned { st.failed = true },
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => { st.failed = true; st.done = true; }
                    }
                    if st.failed { let ReadState { bytes, .. } = &mut *st; utils::memzero(bytes); bytes.clear(); }
                    let finished = st.done;
                    drop(st);
                    utils::memzero(&mut chunk);
                    if finished { ready.notify_all(); return; }
                }
            });
            Reader(shared)
        }

        fn finish(self, until: Instant) -> Result<Vec<u8>> {
            // Called only after the command has exited (or was killed): the bytes read so far are its
            // whole output even if EOF never comes.
            let (lock, ready) = &*self.0;
            let mut st = lock.lock().map_err(|_| "无法读取命令结果".to_owned())?;
            while !st.done {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() { break; }
                st = ready.wait_timeout(st, left).map_err(|_| "无法读取命令结果".to_owned())?.0;
            }
            // Without EOF, accept only output that ends on a complete line, so a cut-off last line is
            // never parsed as a value.
            let complete = st.done || st.bytes.last().map_or(true, |&b| b == b'\n');
            st.abandoned = true;
            if !st.failed && complete { return Ok(std::mem::take(&mut st.bytes)); }
            utils::memzero(&mut st.bytes);
            st.bytes = Vec::new();
            Err(if st.failed { "T3 Code 命令输出无效" } else { "T3 Code 命令输出未结束" }.to_owned())
        }

        fn abandon(self) {
            if let Ok(mut st) = self.0 .0.lock() {
                st.abandoned = true;
                utils::memzero(&mut st.bytes);
                st.bytes = Vec::new();
            }
        }
    }

    fn checked(command_line: Command, deadline: Instant) -> Result<Output> {
        checked_run(command_line, deadline, true)
    }

    fn checked_run(command_line: Command, deadline: Instant, capture: bool) -> Result<Output> {
        let mut output = run(command_line, deadline, capture)?;
        if !output.status.success() {
            utils::memzero(&mut output.stdout);
            utils::memzero(&mut output.stderr);
            return Err("T3 Code 命令失败".to_owned());
        }
        Ok(output)
    }

    fn firewall(install: bool, peers: &serde_json::Value) -> Result<()> {
        let mut cmd = Command::new("powershell.exe");
        cmd.args(firewall_args(install, peers));
        checked(cmd, Instant::now() + Duration::from_secs(60))?;
        Ok(())
    }

    fn firewall_until(install: bool, peers: &serde_json::Value, deadline: Instant) -> Result<()> {
        let mut cmd = Command::new("powershell.exe");
        cmd.args(firewall_args(install, peers));
        checked(cmd, deadline.min(Instant::now() + Duration::from_secs(60)))?;
        Ok(())
    }

    fn remove_cached_zips() -> Result<()> {
        let entries = match fs::read_dir(directory()?) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err("无法读取 T3 Code 缓存目录".to_owned()),
        };
        for entry in entries {
            let path = entry.map_err(|_| "无法读取 T3 Code 缓存目录".to_owned())?.path();
            if path.extension().and_then(|ext| ext.to_str()).map_or(false, |ext| ext.eq_ignore_ascii_case("zip")) {
                remove(&path)?;
            }
        }
        Ok(())
    }

    fn remove_launcher(home: &Path, shim: &Path) -> Result<()> {
        let versions = home.join("runtime").join("versions");
        let existing = read_text(shim)?;
        if shim.exists() && shim_target(&existing, &versions.to_string_lossy()).is_none() {
            return Ok(());
        }
        remove(shim)?;
        let launchers = home.join("runtime").join("launchers");
        if launchers.exists() {
            let lines = read_text(&launchers)?;
            let remaining: Vec<_> = lines.lines().filter(|line| windows_path(line) != windows_path(&shim.to_string_lossy())).collect();
            if remaining.len() != lines.lines().count() {
                fs::write(&launchers, if remaining.is_empty() { String::new() } else { remaining.join("\r\n") + "\r\n" })
                    .map_err(|_| "无法清理 T3 Code launchers".to_owned())?;
            }
        }
        Ok(())
    }

    fn profiles() -> Result<Vec<PathBuf>> {
        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", r#"
$ErrorActionPreference='Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false
$profiles = @(Get-ChildItem -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList' | Where-Object { $_.PSChildName -match '^S-1-(5-21|12-1)-' } | ForEach-Object {
    $value = $_.GetValue('ProfileImagePath')
    if (-not $value) { throw 'Missing profile path' }
    [Environment]::ExpandEnvironmentVariables($value)
})
ConvertTo-Json -InputObject $profiles -Compress
"#]);
        let output = checked(cmd, Instant::now() + Duration::from_secs(60))?;
        let paths: Vec<String> = serde_json::from_slice(&output.stdout).map_err(|_| "无法读取 Windows 用户目录".to_owned())?;
        let windows = PathBuf::from(std::env::var_os("SystemRoot").ok_or_else(|| "找不到 Windows 目录".to_owned())?);
        let services = windows_path(&windows.join("ServiceProfiles").to_string_lossy());
        let system_profile = windows_path(&windows.join("System32").join("config").join("systemprofile").to_string_lossy());
        let mut profiles = Vec::new();
        for value in paths {
            let path = PathBuf::from(value);
            if !path.is_absolute() { return Err("Windows 用户目录不是绝对路径".to_owned()); }
            let path = match fs::canonicalize(path) {
                Ok(path) => path,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return Err("无法确认 Windows 用户目录".to_owned()),
            };
            if path.file_name().is_none() || !path.is_dir() { return Err("Windows 用户目录无效".to_owned()); }
            let normalized = windows_path(&path.to_string_lossy());
            if normalized == system_profile || normalized == services || normalized.starts_with(&format!("{services}\\")) { continue; }
            if !profiles.contains(&path) { profiles.push(path); }
        }
        Ok(profiles)
    }

    /// SYSTEM removes <profile>\.local\bin\t3.cmd by handle, never by a path the desktop user
    /// could re-point: the opened object itself must be a plain file that really lives at that
    /// path and holds our own shim for this profile, and that exact object is what gets deleted.
    fn delete_shim_as_system(shim: &Path, versions: &Path) -> Result<()> {
        use std::os::windows::{fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle};
        use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{FileDispositionInfo,
            GetFinalPathNameByHandleW, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
            GETFINALPATHNAMEBYHANDLE_FLAGS}};
        const GENERIC_READ: u32 = 0x8000_0000;
        const DELETE: u32 = 0x0001_0000;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let mut file = match OpenOptions::new().access_mode(GENERIC_READ | DELETE).share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(shim) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err("无法检查 t3.cmd".to_owned()),
        };
        let metadata = file.metadata().map_err(|_| "无法检查 t3.cmd".to_owned())?;
        if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 { return Ok(()); }
        let mut buffer = vec![0_u16; 2048];
        let length = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buffer,
            GETFINALPATHNAMEBYHANDLE_FLAGS(0)) } as usize;
        if length == 0 || length >= buffer.len() { return Ok(()); }
        if windows_path(&String::from_utf16_lossy(&buffer[..length])) != windows_path(&shim.to_string_lossy()) {
            return Ok(());
        }
        let mut bytes = Vec::new();
        if (&mut file).take(4097).read_to_end(&mut bytes).is_err() || bytes.len() > 4096 { return Ok(()); }
        let Ok(text) = String::from_utf8(bytes) else { return Ok(()); };
        if shim_target(&text, &versions.to_string_lossy()).is_none() { return Ok(()); }
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true.into() };
        unsafe {
            SetFileInformationByHandle(HANDLE(file.as_raw_handle()), FileDispositionInfo,
                &disposition as *const _ as *const _, std::mem::size_of_val(&disposition) as u32)
        }.map_err(|_| "无法删除 t3.cmd".to_owned())?;
        Ok(())
    }

    fn wipe() -> Result<serde_json::Value> {
        if !bound() || !crate::platform::is_root() { return Err("T3 清理需要 SYSTEM 身份".to_owned()); }
        let profiles = profiles()?;
        let system = hbb_common::sysinfo::System::new_all();
        for process in system.processes().values().filter(|process| process.name().eq_ignore_ascii_case("t3.exe")) {
            let image = fs::canonicalize(process.exe()).map_err(|_| "无法确认 T3 进程路径".to_owned())?;
            if profiles.iter().any(|profile| windows_path(&image.to_string_lossy())
                .starts_with(&(windows_path(&profile.join(".t3").join("runtime").to_string_lossy()) + "\\")))
                && !process.kill() { return Err("无法停止上一位客户的 T3 进程".to_owned()); }
        }
        let mut tasks = Command::new("powershell.exe");
        tasks.args(["-NoProfile", "-NonInteractive", "-Command", r#"
$ErrorActionPreference='Stop'
$rows = & schtasks.exe /query /fo csv /nh
if ($LASTEXITCODE -ne 0) { throw 'Cannot query scheduled tasks' }
foreach ($task in @($rows | ConvertFrom-Csv -Header TaskName,NextRunTime,Status)) {
    if (($task.TaskName -split '\\')[-1] -like 't3code-*') {
        & schtasks.exe /delete /tn $task.TaskName /f | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Cannot delete T3 scheduled task' }
    }
}
"#]);
        checked(tasks, Instant::now() + Duration::from_secs(120))?;
        firewall(false, &serde_json::Value::Null)?;
        for profile in profiles {
            let home = profile.join(".t3");
            let shim = profile.join(".local").join("bin").join("t3.cmd");
            // Both targets are direct descendants of the resolved ProfileList directory.
            if !home.starts_with(&profile) || !shim.starts_with(&profile) { return Err("T3 清理路径无效".to_owned()); }
            delete_shim_as_system(&shim, &home.join("runtime").join("versions"))?;
            match fs::symlink_metadata(&home) {
                Ok(metadata) => {
                    use std::os::windows::fs::MetadataExt;
                    if metadata.file_attributes() & 0x400 != 0 {
                        fs::remove_dir(&home).map_err(|_| "无法移除 T3 目录链接".to_owned())?;
                    } else if metadata.is_dir() {
                        fs::remove_dir_all(&home).map_err(|_| "无法清除上一位客户的 T3 数据".to_owned())?;
                    } else { remove(&home)?; }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err("无法读取上一位客户的 T3 目录".to_owned()),
            }
        }
        remove_cached_zips()?;
        remove_update_policy();
        Ok(serde_json::json!({"state": "done", "step": "清理完成"}))
    }

    /// T3 Code's managed policy, at the fixed path it reads on Windows: its self-updates off, so the
    /// server stays on the version the platform pins (its desktop app's update flow also updates the
    /// servers it is connected to). The schema rejects extra keys; an invalid file stops T3 Code.
    const UPDATE_POLICY_PATH: &str = r"C:\Program Files\T3Code\policy.json";
    const UPDATE_POLICY: &str = r#"{"schemaVersion":1,"organization":"知迭云电脑","limits":{"updates":{"mode":"off"}}}"#;

    fn ours(text: &str) -> bool {
        serde_json::from_str::<serde_json::Value>(text).map_or(false, |value| value["organization"] == "知迭云电脑")
    }

    /// SYSTEM. Returns true when this call created the policy; a policy someone else wrote is kept.
    fn write_update_policy() -> Result<bool> {
        let path = Path::new(UPDATE_POLICY_PATH);
        let directory = path.parent().ok_or_else(|| "策略路径无效".to_owned())?;
        if is_reparse(directory) || is_reparse(path) { return Err("T3 Code 策略路径无效".to_owned()); }
        // Never leaves a partial file: an invalid policy stops T3 Code, and would no longer look like ours.
        let replace = || -> Result<()> {
            let temporary = directory.join("policy.json.zhidie");
            fs::write(&temporary, UPDATE_POLICY).map_err(|_| {
                let _ = fs::remove_file(&temporary);
                "无法写入 T3 Code 策略".to_owned()
            })?;
            fs::rename(&temporary, path).map_err(|_| {
                let _ = fs::remove_file(&temporary);
                "无法写入 T3 Code 策略".to_owned()
            })
        };
        match fs::read_to_string(path) {
            Ok(text) => {
                if ours(&text) && text != UPDATE_POLICY { replace()?; }
                return Ok(false);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("无法读取 T3 Code 策略".to_owned()),
        }
        fs::create_dir_all(directory).map_err(|_| "无法创建 T3 Code 策略目录".to_owned())?;
        replace()?;
        Ok(true)
    }

    /// SYSTEM: removes the policy only if it is ours.
    fn remove_update_policy() {
        let path = Path::new(UPDATE_POLICY_PATH);
        if fs::read_to_string(path).map_or(false, |text| ours(&text)) {
            if let Err(error) = remove(path) { hbb_common::log::warn!("zhidie t3: {error}"); }
            if let Some(directory) = path.parent() { let _ = fs::remove_dir(directory); }
        }
    }

    fn desktop_sid() -> Result<String> {
        use base::platform::windows::RAIIHandle;
        use winapi::um::{securitybaseapi::GetTokenInformation, winnt::{TokenUser, TOKEN_USER}};

        let session = crate::platform::get_current_process_session_id().ok_or_else(|| LOGIN_FIRST.to_owned())?;
        let token = crate::platform::get_user_token(session, true);
        if token.is_null() { return Err(LOGIN_FIRST.to_owned()); }
        let token = RAIIHandle(token);
        let mut size = 0;
        unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut size); }
        if size < std::mem::size_of::<TOKEN_USER>() as u32 || size > 65536 { return Err(LOGIN_FIRST.to_owned()); }
        let mut buffer = vec![0_u64; (size as usize + 7) / 8];
        if unsafe { GetTokenInformation(token.0, TokenUser, buffer.as_mut_ptr() as _, size, &mut size) } == 0
            || size as usize > buffer.len() * 8 {
            return Err(LOGIN_FIRST.to_owned());
        }
        let user = unsafe { std::ptr::read_unaligned(buffer.as_ptr() as *const TOKEN_USER) };
        let offset = (user.User.Sid as usize).checked_sub(buffer.as_ptr() as usize).ok_or_else(|| LOGIN_FIRST.to_owned())?;
        let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr() as *const u8, size as usize) };
        let sid = bytes.get(offset..).filter(|sid| sid.len() >= 8).ok_or_else(|| LOGIN_FIRST.to_owned())?;
        let count = sid[1] as usize;
        if sid[0] != 1 || count > 15 || sid.len() < 8 + count * 4 { return Err(LOGIN_FIRST.to_owned()); }
        // Use the launch token's SID rather than resolving an ambiguous local/domain username.
        let authority = sid[2..8].iter().fold(0_u64, |value, byte| (value << 8) | u64::from(*byte));
        let mut value = format!("S-1-{authority}");
        for part in sid[8..8 + count * 4].chunks_exact(4) {
            value.push_str(&format!("-{}", u32::from_le_bytes([part[0], part[1], part[2], part[3]])));
        }
        Ok(value)
    }

    fn execute(job: &Job, token: &str, deadline: Instant) -> Result<serde_json::Value> {
        remaining(deadline)?;
        let directory = secure_directory(deadline)?;
        let out = directory.join(format!("{}.out", job.job));
        if let Ok(result) = read_result(&out) {
            remove(&out)?;
            if job.action == "uninstall" && result["state"] == "done" {
                firewall_until(false, &serde_json::Value::Null, deadline)?;
                remove_cached_zips()?;
                remove_update_policy();
            }
            return Ok(result);
        }
        if crate::platform::get_active_username().is_empty() { return Err(login_error(&job.action).to_owned()); }
        let sid = desktop_sid().map_err(|_| login_error(&job.action).to_owned())?;
        let zip = directory.join(format!("{}.zip", job.sha256.to_lowercase()));
        if job.action == "install" {
            step(job, token, "下载并校验", deadline)?;
            download(job, &zip, deadline)?;
        }
        let lan: serde_json::Value = serde_json::from_str(&Config::get_option("zhidie-lan-status"))
            .map_err(|_| "云电脑尚未加入虚拟局域网".to_owned())?;
        let ip = lan["ip"].as_str().filter(|ip| tailnet_ip(ip))
            .ok_or_else(|| "云电脑尚未加入虚拟局域网".to_owned())?;
        if !bound() || Config::get_option("zhidie-device-token") != token
            || Config::get_option("zhidie-lease-active") != "Y" { return Err("设备授权已失效".to_owned()); }
        if job.action == "install" { firewall_until(true, &job.peers, deadline)?; }
        let path = directory.join(&job.job);
        remove(&path)?;
        let mut file = OpenOptions::new().write(true).create_new(true).open(&path)
            .map_err(|_| "无法创建 T3 Code 任务".to_owned())?;
        let data = serde_json::json!({"job": job.job, "action": job.action, "pk": job.pk, "zip": zip,
            "sha256": job.sha256, "size": job.size, "version": job.version, "ip": ip, "port": 3773,
            // Boot-relative milliseconds survive the process handoff without a fresh budget or wall-clock skew.
            "user_deadline_ms": unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
                + remaining(deadline - Duration::from_secs(30))?.as_millis() as u64});
        file.write_all(data.to_string().as_bytes()).map_err(|_| "无法写入 T3 Code 任务".to_owned())?;
        drop(file);
        // Only the result file is writable by the desktop user; the executable/archive and job stay read-only.
        fs::write(&out, b"").map_err(|_| "无法创建 T3 Code 结果文件".to_owned())?;
        let mut acl = Command::new("icacls.exe");
        acl.arg(&out).args(["/inheritance:r", "/grant:r", "*S-1-5-18:(F)", "*S-1-5-32-544:(F)"])
            .arg(format!("*{sid}:{RESULT_GRANT}"));
        checked(acl, deadline.min(Instant::now() + Duration::from_secs(30)))?;
        // Written right before the handoff (nothing after it returns early before the rollback below):
        // a policy this job created is taken back if the job does not succeed, so it cannot be what broke it.
        let created_policy = job.action == "install" && write_update_policy()
            .map_err(|error| hbb_common::log::warn!("zhidie t3: update policy: {error}")).unwrap_or(false);
        let result = (|| {
            step(job, token, if job.action == "install" { "以桌面用户执行（含预装）" } else { "以桌面用户执行" }, deadline)?;
            if !still_offered(&job.job) { return Err("任务已失效".to_owned()); }
            remaining(deadline - Duration::from_secs(30))?;
            let child = crate::platform::run_as_user_process(&["--zhidie-t3", &job.job]).map_err(|error| {
                hbb_common::log::warn!("zhidie t3: desktop user launch failed: {error}");
                login_error(&job.action).to_owned()
            })?;
            loop {
                if let Ok(result) = read_result(&out) { return Ok(result); }
                // The child writes its result before it exits; an exit without one would otherwise
                // leave this step waiting out the whole job deadline.
                if let Some(code) = child.exit_code() {
                    if let Ok(result) = read_result(&out) { return Ok(result); }
                    hbb_common::log::warn!("zhidie t3: desktop user process exited with {code:#x} without a result");
                    return Err(format!("桌面用户进程异常退出（{code:#x}）"));
                }
                if Instant::now() >= deadline { return Err("等待桌面用户执行超时".to_owned()); }
                std::thread::sleep(Duration::from_millis(500).min(remaining(deadline)?));
            }
        })();
        let done = result.as_ref().map_or(false, |value| value["state"] == "done");
        if created_policy && !done { remove_update_policy(); }
        remove(&out)?;
        remove(&path)?;
        if job.action == "uninstall" && done {
            firewall_until(false, &serde_json::Value::Null, deadline)?;
            remove_cached_zips()?;
            remove_update_policy();
        }
        result
    }

    /// Exactly FILE_GENERIC_WRITE for the desktop user on `<job>.out`: icacls "(W)" lacks READ_CONTROL,
    /// so Rust's `write(true)` (GENERIC_WRITE) open was denied and no result was ever written.
    const RESULT_GRANT: &str = "(RC,S,WD,AD,WEA,WA)";

    fn read_result(path: &Path) -> Result<serde_json::Value> {
        let file = fs::File::open(path).map_err(|_| "等待 T3 Code 执行结果".to_owned())?;
        let mut bytes = Vec::new();
        file.take(8193).read_to_end(&mut bytes).map_err(|_| "无法读取 T3 Code 结果".to_owned())?;
        if bytes.len() > 8192 { return Err("T3 Code 结果过大".to_owned()); }
        let result: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| "等待 T3 Code 执行结果".to_owned())?;
        if !matches!(result["state"].as_str(), Some("done" | "failed")) { return Err("T3 Code 结果无效".to_owned()); }
        Ok(result)
    }

    fn read_text(path: &Path) -> Result<String> {
        match fs::read_to_string(path) {
            Ok(text) => Ok(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(_) => Err("无法读取 T3 Code 配置".to_owned()),
        }
    }

    fn t3(exe: &Path, home: &Path, args: &[&str], deadline: Instant) -> Result<Output> {
        if crate::platform::is_root() { return Err("T3 Code 不允许以 SYSTEM 运行".to_owned()); }
        let mut cmd = Command::new(exe);
        cmd.args(args).env("T3CODE_HOME", home).env("DO_NOT_TRACK", "1")
            .env("T3CODE_TELEMETRY_ENABLED", "false").env("T3CODE_OTEL_SDK_DISABLED", "true").env("NO_COLOR", "1");
        checked_run(cmd, deadline, captures_output(args))
    }

    fn update_env(home: &Path, ip: &str, port: u16) -> Result<bool> {
        let path = home.join("service.env");
        let old = read_text(&path)?;
        let new = merge_service_env(&old, ip, port);
        if old == new { return Ok(false); }
        fs::write(path, new).map_err(|_| "无法保存 service.env".to_owned())?;
        Ok(true)
    }

    fn install(job: &Job, home: &Path, shim: &Path, deadline: Instant) -> Result<PathBuf> {
        let versions = home.join("runtime").join("versions");
        let existing = read_text(shim)?;
        if shim.exists() && shim_target(&existing, &versions.to_string_lossy()).is_none() {
            return Err("已有其他 t3.cmd，请先移除后重试".to_owned());
        }
        let zip = Path::new(&job.zip);
        if zip != directory()?.join(format!("{}.zip", job.sha256.to_lowercase())) { return Err("安装包路径无效".to_owned()); }
        verify(zip, job)?;
        let target = versions.join(&job.version);
        let exe = target.join("t3.exe");
        if read_text(&target.join(".install-complete"))?.trim() != job.version || !exe.is_file() {
            fs::create_dir_all(&target).map_err(|_| "无法创建 T3 Code 安装目录".to_owned())?;
            let mut tar = Command::new("tar.exe");
            tar.arg("-xf").arg(zip).arg("-C").arg(&target).arg("--strip-components=1");
            if checked(tar, deadline).is_err() {
                let quote = |path: &Path| path.to_string_lossy().replace('\'', "''");
                let mut expand = Command::new("powershell.exe");
                expand.args(["-NoProfile", "-NonInteractive", "-Command"])
                    .arg(format!("$ErrorActionPreference='Stop'; Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                        quote(zip), quote(&target)));
                checked(expand, deadline)?;
                let nested = target.join(format!("t3-{}-win32-x64", job.version));
                for entry in fs::read_dir(&nested).map_err(|_| "T3 Code 安装包目录无效".to_owned())? {
                    let entry = entry.map_err(|_| "无法读取 T3 Code 安装目录".to_owned())?;
                    fs::rename(entry.path(), target.join(entry.file_name())).map_err(|_| "无法展开 T3 Code 安装包".to_owned())?;
                }
                fs::remove_dir(nested).map_err(|_| "无法清理 T3 Code 安装目录".to_owned())?;
            }
            t3(&exe, home, &["--version"], deadline)?;
            fs::write(target.join(".install-complete"), &job.version).map_err(|_| "无法写入安装标记".to_owned())?;
        }
        let parent = shim.parent().ok_or_else(|| "t3.cmd 路径无效".to_owned())?;
        fs::create_dir_all(parent).map_err(|_| "无法创建 t3.cmd 目录".to_owned())?;
        fs::write(shim, format!("@echo off\r\n\"{}\" %*", exe.display()))
            .map_err(|_| "无法写入 t3.cmd".to_owned())?;
        let launchers = home.join("runtime").join("launchers");
        let mut lines = read_text(&launchers)?;
        let shim_path = shim.to_string_lossy();
        if !lines.lines().any(|line| line.eq_ignore_ascii_case(&shim_path)) {
            if !lines.is_empty() && !lines.ends_with('\n') { lines.push_str("\r\n"); }
            lines.push_str(&shim_path);
            lines.push_str("\r\n");
            fs::write(launchers, lines).map_err(|_| "无法保存 T3 Code launchers".to_owned())?;
        }
        Ok(exe)
    }

    fn healthy(exe: &Path, home: &Path, deadline: Instant) -> Result<bool> {
        let mut output = t3(exe, home, &["service", "status"], deadline)?;
        let text = String::from_utf8_lossy(&output.stdout);
        let healthy = healthy_text(&text);
        utils::memzero(&mut output.stdout);
        utils::memzero(&mut output.stderr);
        Ok(healthy)
    }

    fn provider_path(profile: &Path, local: &Path, path: &std::ffi::OsStr, codex_bin: Option<&std::ffi::OsStr>) -> Result<std::ffi::OsString> {
        let bins = [profile.join(".local").join("bin"), local.join("Programs").join("OpenAI").join("Codex").join("bin")];
        std::env::join_paths(std::env::split_paths(path).filter(|p| !p.as_os_str().is_empty())
            .chain(bins).chain(codex_bin.filter(|p| !p.is_empty()).map(PathBuf::from)))
            .map_err(|_| "无法设置预装工具 PATH".to_owned())
    }

    fn provider_candidates(name: &str, path: &std::ffi::OsStr) -> Vec<PathBuf> {
        std::env::split_paths(path).filter(|p| !p.as_os_str().is_empty()).flat_map(|dir|
            ["exe", "cmd", "bat", "com"].map(|ext| dir.join(format!("{name}.{ext}"))))
            .collect()
    }

    fn provider_install_args(name: &str) -> Option<[&'static str; 6]> {
        let script = match name {
            "claude" => "irm https://claude.ai/install.ps1 | iex",
            "codex" => "irm https://chatgpt.com/codex/install.ps1 | iex",
            _ => return None,
        };
        Some(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
    }

    fn run_preinstall(args: &[&str; 6], path: &std::ffi::OsStr, deadline: Instant) -> Result<()> {
        use base::platform::windows::RAIIHandle;
        use std::os::windows::io::AsRawHandle;
        use winapi::um::{
            jobapi2::{AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject},
            winnt::{JobObjectExtendedLimitInformation, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE},
        };

        let end = deadline.min(Instant::now() + Duration::from_secs(240));
        remaining(end)?;
        let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
        if handle.is_null() { return Err("无法创建预装进程组".to_owned()); }
        let job = RAIIHandle(handle);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe { SetInformationJobObject(job.0, JobObjectExtendedLimitInformation,
            &mut limits as *mut _ as *mut _, std::mem::size_of_val(&limits) as u32) } == 0 {
            return Err("无法设置预装进程组".to_owned());
        }
        // No installer can spawn children until its PowerShell process belongs to the job.
        let script = format!("if ([Console]::ReadLine() -ne 'go') {{ exit 1 }}; {}", args[5]);
        let mut child = Command::new("powershell.exe").args(&args[..5]).arg(script)
            .env("PATH", path).env("CODEX_NON_INTERACTIVE", "1").creation_flags(NO_WINDOW)
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
            .spawn().map_err(|_| "无法运行预装命令".to_owned())?;
        if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as _) } == 0 {
            child.kill().map_err(|_| "无法终止预装命令".to_owned())?;
            child.wait().map_err(|_| "无法回收预装命令".to_owned())?;
            return Err("无法绑定预装进程组".to_owned());
        }
        let result = (|| {
            remaining(end)?;
            child.stdin.take().ok_or_else(|| "无法启动预装脚本".to_owned())?
                .write_all(b"go\n").map_err(|_| "无法启动预装脚本".to_owned())?;
            loop {
                match child.try_wait() {
                    Ok(Some(status)) if status.success() => return Ok(()),
                    Ok(Some(_)) => return Err("预装命令失败".to_owned()),
                    Err(_) => return Err("无法等待预装命令".to_owned()),
                    Ok(None) => std::thread::sleep(Duration::from_millis(100).min(remaining(end)?)),
                }
            }
        })();
        drop(job);
        if result.is_err() { child.wait().map_err(|_| "无法回收预装命令".to_owned())?; }
        result
    }

    fn preinstall_provider(name: &str, path: &std::ffi::OsStr, deadline: Instant) -> &'static str {
        let candidates = provider_candidates(name, path);
        if candidates.iter().any(|p| p.is_file()) { return "present"; }
        let Some(args) = provider_install_args(name) else { return "failed"; };
        if run_preinstall(&args, path, deadline).is_ok()
            && candidates.iter().any(|p| p.is_file()) { "installed" } else { "failed" }
    }

    fn preinstall_providers(profile: &Path, deadline: Instant) -> serde_json::Value {
        let statuses = (|| -> Result<(&'static str, &'static str)> {
            if crate::platform::is_root() { return Err("预装工具不允许以 SYSTEM 运行".to_owned()); }
            let deadline = deadline.min(Instant::now() + Duration::from_secs(240));
            let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
                .unwrap_or_else(|| profile.join("AppData").join("Local"));
            let path = provider_path(profile, &local, &std::env::var_os("PATH").unwrap_or_default(),
                std::env::var_os("CODEX_INSTALL_DIR").as_deref())?;
            let claude_path = path.clone();
            let claude = std::thread::Builder::new().name("t3-install-claude".to_owned())
                .spawn(move || preinstall_provider("claude", &claude_path, deadline));
            let codex_path = path.clone();
            let codex = std::thread::Builder::new().name("t3-install-codex".to_owned())
                .spawn(move || preinstall_provider("codex", &codex_path, deadline));
            let claude = claude.ok().and_then(|thread| thread.join().ok()).unwrap_or("failed");
            let codex = codex.ok().and_then(|thread| thread.join().ok()).unwrap_or("failed");
            // Installer children cannot update their parent's PATH before it starts T3.
            std::env::set_var("PATH", path);
            Ok((claude, codex))
        })().unwrap_or(("failed", "failed"));
        if statuses.0 == "failed" || statuses.1 == "failed" {
            hbb_common::log::warn!("zhidie t3: provider preinstall incomplete; continuing T3 installation");
        }
        serde_json::json!({"claude": statuses.0, "codex": statuses.1})
    }

    fn user_timeout(deadline_ms: u64, now_ms: u64) -> Result<Duration> {
        let left = Duration::from_millis(deadline_ms.saturating_sub(now_ms));
        if left.is_zero() { return Err("T3 Code 任务超时".to_owned()); }
        Ok(left.min(Duration::from_secs(810)))
    }

    fn user_job(job: &Job) -> Result<serde_json::Value> {
        if !valid(job) || !tailnet_ip(&job.ip) || job.port != 3773 { return Err("T3 Code 任务无效".to_owned()); }
        let deadline = Instant::now() + user_timeout(job.user_deadline_ms,
            unsafe { windows::Win32::System::SystemInformation::GetTickCount64() })?;
        let home = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| "找不到用户目录".to_owned())?).join(".t3");
        let shim = home.parent().ok_or_else(|| "用户目录无效".to_owned())?.join(".local").join("bin").join("t3.cmd");
        let existing = read_text(&shim)?;
        let exe = (if job.action == "install" { Some(install(job, &home, &shim, deadline)?) }
            else { shim_target(&existing, &home.join("runtime").join("versions").to_string_lossy()).map(PathBuf::from) })
            .or_else(|| {
                let exe = home.join("runtime").join("versions").join(&job.version).join("t3.exe");
                (job.action == "uninstall" && !shim.exists() && exe.is_file()).then_some(exe)
            });
        let Some(exe) = exe else {
            if job.action == "status" || job.action == "uninstall" {
                if shim.exists() { return Err("已有其他 t3.cmd，无法操作".to_owned()); }
                if job.action == "uninstall" { remove_launcher(&home, &shim)?; }
                return Ok(serde_json::json!({"state": "done", "version": "", "healthy": false, "ip": job.ip, "port": 3773}));
            }
            return Err("请先安装 T3 Code".to_owned());
        };
        if job.action == "uninstall" {
            t3(&exe, &home, &["service", "uninstall"], deadline)?;
            t3(&exe, &home, &["uninstall", "--yes"], deadline)?;
            remove_launcher(&home, &shim)?;
            return Ok(serde_json::json!({"state": "done", "version": "", "healthy": false, "ip": job.ip, "port": 3773}));
        }
        let providers = if job.action == "install" {
            Some(preinstall_providers(home.parent().ok_or_else(|| "用户目录无效".to_owned())?, deadline))
        } else { None };
        if job.action == "install" {
            update_env(&home, &job.ip, job.port)?;
            t3(&exe, &home, &["service", "install"], deadline)?;
            // Reinstalling an existing version must apply the forced environment too.
            t3(&exe, &home, &["service", "restart"], deadline)?;
        } else if job.action == "status" && update_env(&home, &job.ip, job.port)? {
            t3(&exe, &home, &["service", "restart"], deadline)?;
        }
        let mut is_healthy = if job.action == "pair" { true } else { healthy(&exe, &home, deadline)? };
        if job.action == "install" {
            let health_deadline = deadline.min(Instant::now() + Duration::from_secs(60));
            while !is_healthy && Instant::now() < health_deadline {
                std::thread::sleep(Duration::from_secs(2));
                is_healthy = healthy(&exe, &home, deadline)?;
            }
            if !is_healthy { return Err("T3 Code 服务未就绪".to_owned()); }
        }
        let version = exe.parent().and_then(Path::file_name).and_then(|s| s.to_str()).unwrap_or_default();
        let mut result = serde_json::json!({"state": "done", "step": "完成", "version": version,
            "ip": job.ip, "port": job.port, "healthy": is_healthy});
        if let Some(providers) = providers { result["providers"] = providers; }
        if job.action == "status" {
            let mut output = t3(&exe, &home, &["status", "--json"], deadline)?;
            utils::memzero(&mut output.stdout);
            utils::memzero(&mut output.stderr);
        }
        if job.action == "install" || job.action == "pair" {
            sodiumoxide::init().map_err(|_| "加密初始化失败".to_owned())?;
            let bytes = base64::decode(&job.pk, base64::Variant::Original).map_err(|_| "配对公钥无效".to_owned())?;
            let key = box_::PublicKey::from_slice(&bytes).ok_or_else(|| "配对公钥无效".to_owned())?;
            let mut output = t3(&exe, &home, &["pair", "--ttl", "10m", "--label", "知迭"], deadline)?;
            let parsed = parse_pair_output(&String::from_utf8_lossy(&output.stdout));
            utils::memzero(&mut output.stdout);
            utils::memzero(&mut output.stderr);
            let link = parsed?;
            let mut plaintext = serde_json::to_vec(&link).map_err(|_| "无法加密配对结果".to_owned())?;
            let sealed = sealedbox::seal(&plaintext, &key);
            utils::memzero(&mut plaintext);
            result["sealed"] = serde_json::json!(base64::encode(sealed, base64::Variant::Original));
        }
        Ok(result)
    }

    pub(super) fn run_user(name: &str) {
        if !valid_job_name(name) {
            hbb_common::log::error!("zhidie t3: user handoff refused: invalid job name");
            return;
        }
        // Every refusal still writes a failed result, so SYSTEM reports it instead of waiting out the job.
        let refusal = if !hbb_common::config::is_incoming_only() { Some("不是知迭云电脑被控端") }
            else if !crate::platform::is_installed() { Some("知迭云电脑被控端未安装") }
            else if crate::platform::is_root() { Some("T3 Code 不允许以 SYSTEM 运行") }
            else { None };
        if let Some(reason) = refusal { hbb_common::log::error!("zhidie t3: user handoff refused: {reason}"); }
        let result = (|| -> Result<()> {
            let directory = directory()?;
            let result = match refusal {
                Some(reason) => serde_json::json!({"state": "failed", "msg": reason}),
                None => {
                    let job: Result<Job> = read_text(&directory.join(name)).and_then(|text|
                        serde_json::from_str(&text).map_err(|_| "T3 Code 任务无效".to_owned()));
                    match job.and_then(|job| if job.job == name { user_job(&job) } else { Err("T3 Code 任务无效".to_owned()) }) {
                        Ok(result) => result,
                        Err(error) => serde_json::json!({"state": "failed", "msg": error}),
                    }
                }
            };
            // This file was created and granted to this desktop user by SYSTEM.
            let mut file = OpenOptions::new().write(true).truncate(true).open(directory.join(format!("{name}.out")))
                .map_err(|_| "无法打开 T3 Code 结果文件".to_owned())?;
            file.write_all(result.to_string().as_bytes()).map_err(|_| "无法写入 T3 Code 结果".to_owned())?;
            file.sync_all().map_err(|_| "无法保存 T3 Code 结果".to_owned())?;
            Ok(())
        })();
        if let Err(error) = result { hbb_common::log::error!("zhidie t3: user handoff failed: {error}"); }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The desktop user does not own `<job>.out` (SYSTEM does), so it has only what the ACL grants.
        /// An OWNER RIGHTS entry takes the owner's implicit READ_CONTROL away to match.
        #[test]
        fn result_grant_lets_a_non_owner_open_the_result_like_run_user() {
            let path = std::env::temp_dir().join(format!("zhidie-t3-acl-{}.out", std::process::id()));
            fs::write(&path, b"").unwrap();
            let who = Command::new("whoami.exe").args(["/user", "/fo", "csv", "/nh"]).output().unwrap();
            let sid = String::from_utf8_lossy(&who.stdout).trim().rsplit(',').next().unwrap().trim_matches('"').to_owned();
            assert!(sid.starts_with("S-1-"), "whoami gave {sid}");
            let granted = Command::new("icacls.exe").arg(&path)
                .args(["/inheritance:r", "/grant:r", "*S-1-3-4:(RD)"]).arg(format!("*{sid}:{RESULT_GRANT}"))
                .output().unwrap().status.success();
            let written = granted && OpenOptions::new().write(true).truncate(true).open(&path)
                .and_then(|mut file| { file.write_all(b"{}")?; file.sync_all() }).is_ok();
            let _ = fs::remove_file(&path);
            assert!(granted, "icacls refused the grant");
            assert!(written, "{RESULT_GRANT} does not let the desktop user write its result");
        }

        /// T3 Code's ManagedPolicyDocument is strict (extra keys stop T3 Code): exactly these keys.
        #[test]
        fn update_policy_is_t3s_strict_schema_with_updates_off() {
            let policy: serde_json::Value = serde_json::from_str(UPDATE_POLICY).unwrap();
            assert_eq!(policy, serde_json::json!({"schemaVersion": 1, "organization": "知迭云电脑",
                "limits": {"updates": {"mode": "off"}}}));
            assert!(ours(UPDATE_POLICY));
            assert!(!ours(r#"{"schemaVersion":1,"organization":"Acme"}"#));
            assert!(!ours("not json"));
            assert_eq!(UPDATE_POLICY_PATH, r"C:\Program Files\T3Code\policy.json");
        }

        #[test]
        fn user_handoff_keeps_only_the_original_jobs_remaining_time() {
            assert_eq!(user_timeout(810_000, 300_000).unwrap(), Duration::from_secs(510));
            assert_eq!(user_timeout(810_000, 800_000).unwrap(), Duration::from_secs(10));
            assert!(user_timeout(810_000, 810_000).is_err());
            assert!(user_timeout(810_000, 820_000).is_err());
        }

        #[test]
        fn preinstall_timeout_terminates_installer_children() {
            let marker = std::env::temp_dir().join(format!("zhidie-t3-child-{}-{}.txt",
                std::process::id(), unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }));
            let script = format!("$child = Start-Process powershell.exe -ArgumentList '-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden; Set-Content -LiteralPath '{}' -Value $child.Id; Start-Sleep -Seconds 60",
                marker.to_string_lossy().replace('\'', "''"));
            let args = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script];
            let result = run_preinstall(&args, &std::env::var_os("PATH").unwrap_or_default(),
                Instant::now() + Duration::from_secs(10));
            let pid: u32 = fs::read_to_string(&marker).unwrap().trim().parse().unwrap();
            remove(&marker).unwrap();
            assert!(result.is_err());
            let status = Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(format!("if (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ exit 1 }}; exit 0"))
                .creation_flags(NO_WINDOW).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
                .status().unwrap();
            assert!(status.success(), "installer child survived the preinstall timeout");
        }

        #[test]
        fn provider_path_includes_official_bins_and_preserves_existing_path() {
            let path = provider_path(Path::new(r"C:\Users\张三"), Path::new(r"D:\User Data"),
                std::ffi::OsStr::new(r"C:\Windows\System32;C:\npm"), Some(std::ffi::OsStr::new(r"E:\Codex"))).unwrap();
            let paths: Vec<_> = std::env::split_paths(&path).collect();
            assert_eq!(paths, [PathBuf::from(r"C:\Windows\System32"), PathBuf::from(r"C:\npm"),
                PathBuf::from(r"C:\Users\张三\.local\bin"), PathBuf::from(r"D:\User Data\Programs\OpenAI\Codex\bin"),
                PathBuf::from(r"E:\Codex")]);
            assert_eq!(std::env::split_paths(&provider_path(Path::new(r"C:\Users\test"), Path::new(r"C:\Local"),
                std::ffi::OsStr::new(""), None).unwrap()).count(), 2);
        }

        #[test]
        fn provider_candidates_find_native_and_npm_commands_without_using_cwd() {
            let path = std::ffi::OsStr::new(r#";"C:\Tools With Spaces";;C:\npm;"#);
            for name in ["claude", "codex"] {
                let candidates = provider_candidates(name, path);
                assert_eq!(candidates.len(), 8);
                assert!(candidates.contains(&PathBuf::from(format!(r"C:\Tools With Spaces\{name}.exe"))));
                assert!(candidates.contains(&PathBuf::from(format!(r"C:\npm\{name}.cmd"))));
                assert!(candidates.iter().all(|p| p.is_absolute()));
            }
        }

        #[test]
        fn provider_install_commands_use_official_noninteractive_powershell() {
            for (name, script) in [("claude", "irm https://claude.ai/install.ps1 | iex"),
                ("codex", "irm https://chatgpt.com/codex/install.ps1 | iex")] {
                assert_eq!(provider_install_args(name).unwrap(),
                    ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script]);
            }
            assert!(provider_install_args("other").is_none());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `explorer.exe <url>` opens Documents for URLs with a '#' (T3 pairing links): links go through
    /// `platform::windows::shell_open`; spawning Explorer is only for `/select,` of a local file.
    #[test]
    fn zhidie_code_spawns_explorer_only_to_select_files() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        // Split so these lines do not match themselves; the bare literal also catches a `let program = ...` launcher.
        let needles = [concat!("Command::new(\"", "explorer"), concat!("\"explorer", ".exe\"")];
        let mut offenders = Vec::new();
        for entry in std::fs::read_dir(&src).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.starts_with("zhidie") || !name.ends_with(".rs") { continue; }
            for (line, text) in std::fs::read_to_string(&path).unwrap().lines().enumerate() {
                let spawns = needles.iter().any(|needle| text.contains(needle));
                if spawns && !text.contains("/select,") { offenders.push(format!("{name}:{}", line + 1)); }
            }
        }
        assert!(offenders.is_empty(),
            "open links with crate::platform::windows::shell_open, not explorer.exe: {offenders:?}");
    }

    /// Same shape as a real T3 Code registration (an empty REG_SZ "URL Protocol"), under a scratch key.
    #[cfg(windows)]
    #[test]
    fn protocol_registration_round_trips_through_the_registry() {
        let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        let scratch = format!(r"Software\ZhidieTest\t3-{}", std::process::id());
        let (classes, _) = hkcu.create_subkey(&scratch).unwrap();
        let check = || -> std::result::Result<(), String> {
            if protocol_registered(&classes) { return Err("registered before writing".into()); }
            write_protocol(&classes, std::path::Path::new(r"C:\Users\u\AppData\Local\Programs\t3code\T3 Code (Beta).exe"))?;
            if !protocol_registered(&classes) { return Err("not registered after writing".into()); }
            let command = classes.open_subkey_with_flags(r"t3code\shell\open\command", winreg::enums::KEY_ALL_ACCESS)
                .map_err(|error| error.to_string())?;
            let value: String = command.get_value("").map_err(|error| error.to_string())?;
            if value != r#""C:\Users\u\AppData\Local\Programs\t3code\T3 Code (Beta).exe" "%1""# {
                return Err(format!("command {value}"));
            }
            command.set_value("", &"").map_err(|error| error.to_string())?;
            if protocol_registered(&classes) { return Err("registered with an empty command".into()); }
            // A marker-less key with its own command keeps that command and only gains the marker.
            command.set_value("", &r#""D:\Other\T3.exe" "%1""#).map_err(|error| error.to_string())?;
            classes.open_subkey_with_flags("t3code", winreg::enums::KEY_ALL_ACCESS)
                .and_then(|key| key.delete_value("URL Protocol")).map_err(|error| error.to_string())?;
            if protocol_registered(&classes) { return Err("registered without the marker".into()); }
            write_protocol(&classes, std::path::Path::new(r"C:\New\T3.exe"))?;
            let kept: String = command.get_value("").map_err(|error| error.to_string())?;
            if kept != r#""D:\Other\T3.exe" "%1""# { return Err(format!("overwrote command with {kept}")); }
            if !protocol_registered(&classes) { return Err("marker not restored".into()); }
            Ok(())
        };
        let outcome = check();
        hkcu.delete_subkey_all(&scratch).unwrap();
        outcome.unwrap();
    }

    #[test]
    fn desktop_language_defaults_to_chinese_but_keeps_the_users_choice() {
        assert_eq!(with_default_language(None).as_deref(), Some(r#"{"language":"zh"}"#));
        let added: serde_json::Value = serde_json::from_str(
            &with_default_language(Some(r#"{"theme":"dark"}"#)).unwrap()).unwrap();
        assert_eq!(added, serde_json::json!({"theme": "dark", "language": "zh"}));
        assert_eq!(with_default_language(Some(r#"{"language":"en"}"#)), None);
        assert_eq!(with_default_language(Some("[1]")), None);
        assert_eq!(with_default_language(Some("{broken")), None);
    }

    #[test]
    fn host_deadline_reserves_platform_margin_and_caps_the_budget() {
        let now = Instant::now();
        for (expires_in, seconds) in [(None, 840), (Some(900), 840), (Some(1200), 840),
            (Some(180), 120), (Some(61), 1), (Some(60), 0), (Some(30), 0), (Some(0), 0)] {
            assert_eq!(host_deadline(now, expires_in).duration_since(now), Duration::from_secs(seconds));
        }
    }

    #[test]
    fn pairing_link_json_is_repeatable_and_hides_expired_links() {
        let mut link = PairLink { url: "http://100.88.1.2:3773/pair#test".to_owned(),
            app: "t3code://pair?test".to_owned(), expires: "2099-12-31T23:59:59Z".to_owned() };
        let expected = serde_json::json!({"url": link.url, "app": link.app, "expires": link.expires});
        for _ in 0..2 {
            assert_eq!(serde_json::from_str::<serde_json::Value>(&link_json(Some(&link))).unwrap(), expected);
        }
        link.expires = "2000-01-01T00:00:00Z".to_owned();
        assert_eq!(link_json(Some(&link)), "{}");
        link.expires = "invalid".to_owned();
        assert_eq!(link_json(Some(&link)), "{}");
        assert_eq!(link_json(None), "{}");
    }

    #[test]
    fn pairing_links_reject_shell_injection_and_empty_app_hosts() {
        let mut link = PairLink { url: "http://100.88.1.2:3773/pair#test".to_owned(),
            app: "t3code://pair?url=http%3A%2F%2F100.88.1.2%3A3773%2Fpair%23test".to_owned(),
            expires: "2099-12-31T23:59:59Z".to_owned() };
        assert!(validate_link(&link).is_ok());
        assert_eq!(parse_pair_url(&link.url).unwrap().as_str(), link.url);
        assert_eq!(parse_pair_url(&link.app).unwrap().as_str(), link.app);
        let app = link.app.clone();
        for bad in ["t3code://pair?token=\"test", "t3code://pair?token=a b", "t3code://pair?token=a\nb",
            "t3code://pair\" --inspect", "t3code:///pair?test", "t3code:////pair?test"] {
            link.app = bad.to_owned();
            assert!(validate_link(&link).is_err(), "accepted {bad:?}");
        }
        link.app = app;
        for bad in ["http://100.88.1.2:3773/pair#\"test", "http://100.88.1.2:3773/pair#a b",
            "http://100.88.1.2:3773/pair#a\nb", "http://100.88.1.2:3773/pair#\" --inspect",
            "http://100.88.1.2:3773/pair#a\tb", "http://100.88.1.2:3773/pair#a\0b"] {
            link.url = bad.to_owned();
            assert!(validate_link(&link).is_err(), "accepted {bad:?}");
        }
        assert_eq!(parse_pair_url("HTTP://100.88.1.2:3773/a/../pair#test").unwrap().as_str(),
            "http://100.88.1.2:3773/pair#test");
    }

    #[test]
    fn pairing_target_respects_the_requested_app_or_browser() {
        let link = PairLink { url: "http://100.88.1.2:3773/pair#test".to_owned(),
            app: "t3code://pair?test".to_owned(), expires: "2099-12-31T23:59:59Z".to_owned() };
        assert_eq!(pair_target(&link, "app", false).unwrap_err(), "请先安装 T3 Code 桌面版");
        assert_eq!(pair_target(&link, "app", true).unwrap(), link.app);
        for installed in [false, true] {
            assert_eq!(pair_target(&link, "browser", installed).unwrap(), link.url);
        }
        assert_eq!(pair_target(&link, "auto", false).unwrap(), link.url);
        assert_eq!(pair_target(&link, "auto", true).unwrap(), link.app);
        assert_eq!(pair_target(&link, "invalid", true).unwrap_err(), "打开方式无效");
    }

    #[test]
    fn desktop_manifest_limits_size_and_trusts_only_platform_download_urls() {
        let valid = serde_json::json!({"version": "0.1.13", "sha256": "A".repeat(64),
            "size": 1024_u64 * 1024 * 1024, "url": "https://dl.fancr.top/zhidie/T3-Code-0.1.13-x64.exe"});
        assert!(desktop_manifest(valid.clone()).is_ok());
        for (key, value) in [("version", serde_json::json!("../x")), ("version", serde_json::json!("1.2")),
            ("sha256", serde_json::json!("g".repeat(64))), ("sha256", serde_json::json!("a".repeat(63))),
            ("size", serde_json::json!(0)), ("size", serde_json::json!(true)), ("size", serde_json::json!(1.5)),
            ("size", serde_json::json!(1024_u64 * 1024 * 1024 + 1)),
            ("url", serde_json::json!("http://fancr.top/t3.exe")),
            ("url", serde_json::json!("https://fancr.top.evil/t3.exe")),
            ("url", serde_json::json!("https://user@fancr.top/t3.exe")),
            ("url", serde_json::json!("https://fancr.top/t3.exe?private"))] {
            let mut value_to_check = valid.clone();
            value_to_check[key] = value;
            assert!(desktop_manifest(value_to_check).is_err(), "{key}");
        }
    }

    #[test]
    fn only_server_commands_drop_output() {
        for args in [&["service", "install"][..], &["service", "restart"], &["service", "uninstall"], &["uninstall", "--yes"]] {
            assert!(!captures_output(args), "{args:?}");
        }
        for args in [&["service", "status"][..], &["status", "--json"], &["pair", "--ttl", "10m", "--label", "知迭"]] {
            assert!(captures_output(args), "{args:?}");
        }
    }

    #[test]
    fn service_env_preserves_other_lines_and_replaces_all_managed_keys() {
        let original = "# keep\nOTHER=hello\nT3CODE_LAN=1\nT3CODE_HOST=old\nt3code_host=duplicate\nT3CODE_PORT=1\n";
        let merged = merge_service_env(original, "100.88.1.2", 3773);
        assert!(merged.contains("# keep\r\nOTHER=hello\r\n"));
        assert!(!merged.contains("T3CODE_LAN"));
        assert!(!merged.contains("old"));
        for line in ["T3CODE_HOST=100.88.1.2", "T3CODE_PORT=3773", "DO_NOT_TRACK=1",
            "T3CODE_TELEMETRY_ENABLED=false", "T3CODE_OTEL_SDK_DISABLED=true"] {
            assert_eq!(merged.lines().filter(|value| *value == line).count(), 1);
        }
        assert_eq!(merge_service_env(&merged, "100.88.1.2", 3773), merged);
    }

    #[test]
    fn pair_output_parses_and_seals_without_the_printed_token() {
        sodiumoxide::init().unwrap();
        let link = parse_pair_output("QR code\nPairing URL: http://100.88.1.2:3773/pair#secret\nApp link: t3code://pair?url=test\nToken: never-store-this\nExpires: 2099-12-31T23:59:59.000Z\n").unwrap();
        let (pk, sk) = box_::gen_keypair();
        let plaintext = serde_json::to_vec(&link).unwrap();
        assert!(!String::from_utf8_lossy(&plaintext).contains("never-store-this"));
        let sealed = sealedbox::seal(&plaintext, &pk);
        assert_eq!(sealedbox::open(&sealed, &pk, &sk).unwrap(), plaintext);
        let (_, wrong) = box_::gen_keypair();
        assert!(sealedbox::open(&sealed, &pk, &wrong).is_err());
        assert!(parse_pair_output("Pairing URL: missing fields").is_err());
    }

    #[test]
    fn job_names_and_shim_ownership_reject_foreign_paths() {
        assert!(valid_job_name("0123456789abcdef0123456789abcdef"));
        for name in ["", "../x", "ABCDEF0123456789ABCDEF0123456789AB", "0123456789abcdef0123456789abcdef.out"] {
            assert!(!valid_job_name(name));
        }
        let versions = r"C:\Users\张三\.t3\runtime\versions";
        let owned = format!("@echo off\r\n\"{versions}\\0.1.13\\t3.exe\" %*");
        assert!(shim_target(&owned, versions).is_some());
        assert!(shim_target(&owned, &format!(r"\\?\{versions}")).is_some());
        for foreign in [format!("{owned}\r\necho extra"), owned.replace("0.1.13", "..\\other"),
            owned.replace("versions", "versions-other"), owned.replace("t3.exe", "other.exe"),
            "@echo off\nC:\\other\\t3.exe %*".to_owned()] {
            assert!(shim_target(&foreign, versions).is_none());
        }
    }

    #[test]
    fn healthy_text_matches_the_0113_service_cli() {
        assert!(healthy_text("T3 Code service\n  Status: installed · t3@0.1.13\n  Unit: task\n  Logs: log"));
        for text in ["T3 Code service\n  Status: not installed",
            "T3 Code service\n  Status: installed for another T3 home",
            "T3 Code service\n  Status: needs an update or repair",
            "T3 Code service\n  Status: installed · t3@0.1.13\n  [problem] repair required"] {
            assert!(!healthy_text(text));
        }
        assert_eq!(login_error("install"), "请先登录云电脑桌面后再安装");
        for action in ["pair", "status", "uninstall"] {
            assert_eq!(login_error(action), "请先登录云电脑桌面后再操作");
        }
    }

    #[test]
    fn firewall_arguments_scope_ipv4_to_the_lan_interface() {
        let args = firewall_args(true, &serde_json::Value::Null);
        assert_eq!(&args[..3], ["-NoProfile", "-NonInteractive", "-Command"]);
        let script = &args[3];
        for parameter in ["-Name 'ZhidieT3'", "-DisplayName 'ZhidieT3'", "-Direction Inbound", "-Action Allow",
            "-Protocol TCP", "-LocalPort 3773", "-InterfaceAlias 'ZhidieLAN'", "-Profile Any", "-RemoteAddress @('100.88.0.0/16')"] {
            assert!(script.contains(parameter));
        }
        assert!(script.find("Remove-NetFirewallRule").unwrap() < script.find("New-NetFirewallRule").unwrap());
        assert_eq!(script.matches("New-NetFirewallRule").count(), 1);
        assert!(!script.contains("-Program"));
        let narrow = firewall_args(true, &serde_json::json!(["100.88.1.2", "100.88.3.4"]));
        assert!(narrow[3].contains("-RemoteAddress @('100.88.1.2','100.88.3.4')"));
        for peers in [serde_json::json!([]), serde_json::json!(["100.88.1.2", "100.89.1.2"]),
            serde_json::json!(["::1"]), serde_json::json!(["100.88.1.2'; Remove-Item C:\\"])] {
            assert_eq!(firewall_args(true, &peers), args);
        }
        assert!(!firewall_args(false, &serde_json::Value::Null)[3].contains("New-NetFirewallRule"));
    }
}
