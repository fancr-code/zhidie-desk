use hbb_common::config::Config;

#[cfg(target_os = "macos")]
use crate::platform::macos::zhidie_update as macos;
#[cfg(all(test, not(target_os = "macos")))]
#[path = "platform/macos/zhidie_update.rs"]
mod macos;

#[cfg(target_os = "macos")]
const CLIENT_MANIFEST_URL: &str = "https://rdapi.fancr.top/zhidie/client/macos/arm64/latest.json";
#[cfg(target_os = "macos")]
const CLIENT_TEST_MANIFEST_URL: &str = "https://rdapi.fancr.top/zhidie/client/test/macos/arm64/latest.json";

#[cfg(all(windows, not(target_arch = "aarch64")))]
const CLIENT_MANIFEST_URL: &str = "https://rdapi.fancr.top/zhidie/client/latest.json";
#[cfg(all(windows, not(target_arch = "aarch64")))]
const CLIENT_TEST_MANIFEST_URL: &str = "https://rdapi.fancr.top/zhidie/client/test/latest.json";
// The x64 clients' manifest has no room for a second arch: it rejects unknown fields.
#[cfg(all(windows, target_arch = "aarch64"))]
const CLIENT_MANIFEST_URL: &str = "https://rdapi.fancr.top/zhidie/client/arm64/latest.json";
#[cfg(all(windows, target_arch = "aarch64"))]
const CLIENT_TEST_MANIFEST_URL: &str = "https://rdapi.fancr.top/zhidie/client/test/arm64/latest.json";
#[cfg(any(windows, target_os = "macos", test))]
pub(super) const CLIENT_PUBKEY: &str = "ur/ms/MvzXncMdlkeG9zi6t876WIhSW+GKFNsimluHE=";
#[cfg(any(windows, target_os = "macos"))]
const OPT_SKIP: &str = "zhidie-update-skip";
#[cfg(any(windows, target_os = "macos"))]
const OPT_CHANNEL: &str = "zhidie-update-channel";
#[cfg(windows)]
pub(crate) use self::client::{persist_update_offer, verify_update_offer};

#[cfg(target_os = "macos")]
fn current_build() -> u64 {
    // The packaging check must see the same bytes the updater reads, even with release LTO.
    std::hint::black_box(env!("ZHIDIE_BUILD_MARKER"))
        .strip_prefix("ZHIDIE_BUILD=")
        .and_then(|value| value.strip_suffix(';'))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

#[cfg(not(target_os = "macos"))]
fn current_build() -> u64 {
    option_env!("ZHIDIE_BUILD")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

#[cfg(any(windows, target_os = "macos", test))]
use hbb_common::{
    anyhow::anyhow,
    bail,
    sodiumoxide::{self, base64, crypto::sign},
    ResultType,
};

#[cfg(any(windows, target_os = "macos", test))]
#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    build: u64,
    version: String,
    sha256: String,
    size: u64,
    url: String,
    notes: String,
    #[serde(rename = "published")]
    _published: u64,
    #[serde(skip)]
    signed_envelope: Vec<u8>,
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn public_key(encoded: &str) -> Option<sign::PublicKey> {
    let decoded = base64::decode(encoded, base64::Variant::Original).ok()?;
    sign::PublicKey::from_slice(&decoded)
}

#[cfg(any(windows, target_os = "macos", test))]
fn valid_url(value: &str) -> bool {
    if !value.bytes().all(|byte| byte > 32 && byte < 127) || value.contains('\\') {
        return false;
    }
    let Ok(parsed) = url::Url::parse(value) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    // Url normalizes an explicit :443 away; inspect the original authority too.
    let authority = value.strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next());
    parsed.scheme() == "https"
        && (host == "fancr.top" || host.ends_with(".fancr.top"))
        && authority.map_or(false, |value| value.eq_ignore_ascii_case(host))
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.port().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
}

#[cfg(any(windows, target_os = "macos", test))]
fn verified_manifest_data(bytes: &[u8], key: &sign::PublicKey) -> ResultType<String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        data: String,
        sig: String,
    }

    if bytes.len() > 64 * 1024 {
        bail!("更新清单过大");
    }
    sodiumoxide::init().map_err(|_| anyhow!("签名验证初始化失败"))?;
    let envelope: Envelope = serde_json::from_slice(bytes)?;
    let signature = base64::decode(&envelope.sig, base64::Variant::Original)
        .map_err(|_| anyhow!("更新签名编码无效"))?;
    let signature = sign::Signature::from_bytes(&signature)
        .map_err(|_| anyhow!("更新签名无效"))?;
    if !sign::verify_detached(&signature, envelope.data.as_bytes(), key) {
        bail!("更新清单签名验证失败");
    }
    Ok(envelope.data)
}

#[cfg(any(windows, test))]
fn parse_manifest(bytes: &[u8], key: &sign::PublicKey) -> ResultType<Manifest> {
    let data = verified_manifest_data(bytes, key)?;
    let manifest: Manifest = serde_json::from_str(&data)?;
    validate_manifest(manifest)
}

#[cfg(any(target_os = "macos", test))]
fn parse_mac_manifest(bytes: &[u8], key: &sign::PublicKey) -> ResultType<Manifest> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct MacManifest {
        kind: String,
        arch: String,
        build: u64,
        version: String,
        sha256: String,
        size: u64,
        url: String,
        notes: String,
        published: u64,
    }

    let data = verified_manifest_data(bytes, key)?;
    let m: MacManifest = serde_json::from_str(&data)?;
    if m.kind != "client-macos" || m.arch != "arm64" || !m.url.ends_with(".dmg") {
        bail!("Mac 更新清单字段无效");
    }
    validate_manifest(Manifest {
        build: m.build, version: m.version, sha256: m.sha256, size: m.size,
        url: m.url, notes: m.notes, _published: m.published, signed_envelope: Vec::new(),
    })
}

#[cfg(any(windows, target_os = "macos", test))]
fn validate_manifest(manifest: Manifest) -> ResultType<Manifest> {
    let version = manifest.version.as_bytes();
    if manifest.build == 0
        || manifest.size == 0
        || manifest.size > 2 * 1024 * 1024 * 1024
        || manifest.sha256.len() != 64
        || !manifest.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        || version.is_empty()
        || version.len() > 64
        || !version[0].is_ascii_alphanumeric()
        || !version.iter().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(byte))
        || manifest.notes.chars().count() > 8192
        || !valid_url(&manifest.url)
    {
        bail!("更新清单字段无效");
    }
    Ok(manifest)
}

#[cfg(any(windows, target_os = "macos", test))]
fn should_offer(build: u64, current: u64, skipped: &str) -> bool {
    current != 0 && build > current && skipped.parse::<u64>().ok() != Some(build)
}

#[cfg(any(windows, test))]
fn verify_offer_for_build(
    bytes: &[u8],
    key: &sign::PublicKey,
    current: u64,
) -> ResultType<(String, u64)> {
    let manifest = parse_manifest(bytes, key)?;
    if !should_offer(manifest.build, current, "") {
        bail!("更新清单版本无效");
    }
    Ok((manifest.sha256, manifest.size))
}

#[cfg(any(windows, target_os = "macos", test))]
fn is_test_channel(value: &str) -> bool {
    value == "test"
}

#[cfg(any(windows, target_os = "macos", test))]
fn select_manifest(stable: Option<Manifest>, test: Option<Manifest>) -> Option<Manifest> {
    match (stable, test) {
        (Some(stable), Some(test)) => Some(if test.build >= stable.build { test } else { stable }),
        (stable, test) => test.or(stable),
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn resolve_manifests(
    stable: ResultType<Option<Manifest>>,
    test: ResultType<Option<Manifest>>,
) -> ResultType<Option<Manifest>> {
    match (stable, test) {
        (Ok(stable), Ok(test)) => Ok(select_manifest(stable, test)),
        (Ok(Some(manifest)), Err(_)) | (Err(_), Ok(Some(manifest))) => Ok(Some(manifest)),
        (Ok(None), Err(error)) | (Err(error), Ok(None)) => Err(error),
        (Err(_), Err(_)) => bail!("正式版和测试版更新清单均无法获取或验证，请稍后重试"),
    }
}

#[cfg(any(windows, test))]
fn is_installer_image(image: &std::path::Path, local: &std::path::Path, app: &str) -> bool {
    // The portable wrapper uses its base directory for --update, never a numbered sibling.
    let expected = local.join(app.to_lowercase()).join(format!("{app}.exe"));
    image.as_os_str().eq_ignore_ascii_case(expected.as_os_str())
}

#[cfg(any(windows, target_os = "macos", test))]
fn failure_category(error: &hbb_common::anyhow::Error) -> &'static str {
    if let Some(request) = error.downcast_ref::<reqwest::Error>() {
        return if request.is_timeout() { "请求超时" } else { "网络请求" };
    }
    if error.is::<serde_json::Error>() {
        return "清单格式";
    }
    if error.is::<std::io::Error>() {
        return "I/O";
    }
    // Only log fixed labels. Error text may contain URLs or untrusted response fields.
    let message = error.to_string();
    ["HTTP", "签名", "清单", "校验", "超时", "下载", "安装程序", "安装包", "无法启动更新"]
        .into_iter().find(|label| message.contains(*label)).unwrap_or("其他")
}

pub fn status() -> String {
    #[cfg(windows)]
    if hbb_common::config::is_incoming_only() {
        return crate::zhidie_managed::host_update_request("status");
    }
    #[cfg(any(windows, target_os = "macos"))]
    if client::enabled() {
        client::start();
        return client::status();
    }
    serde_json::json!({
        "state": "disabled", "current_build": current_build(), "build": 0,
        "version": "", "notes": "", "size_bytes": 0, "received": 0, "total": 0,
        "error": "", "failed_op": "", "skipped": false,
        "auto_check": true,
        "portable": portable(), "path": ""
    }).to_string()
}

fn portable() -> bool {
    #[cfg(windows)]
    return !crate::platform::is_installed();
    #[cfg(not(windows))]
    false
}

pub fn check() -> String {
    #[cfg(windows)]
    if hbb_common::config::is_incoming_only() {
        return crate::zhidie_managed::host_update_request("check");
    }
    #[cfg(any(windows, target_os = "macos"))]
    if client::enabled() {
        let _ = status();
        let error = client::request(false);
        if !error.is_empty() {
            client::fail("check", anyhow!(error));
        }
    }
    String::new()
}

pub fn install() -> String {
    #[cfg(windows)]
    if hbb_common::config::is_incoming_only() {
        return crate::zhidie_managed::host_update_request("install");
    }
    #[cfg(any(windows, target_os = "macos"))]
    if client::enabled() {
        return client::request(true);
    }
    "此客户端未启用更新".to_owned()
}

pub fn skip() -> String {
    #[cfg(any(windows, target_os = "macos"))]
    if client::enabled() {
        client::skip();
    }
    String::new()
}

/// The switch is gone: a customer must always see that a new version exists. Kept for the bridge.
pub fn set_auto(_on: bool) -> String {
    String::new()
}

pub fn open_folder() -> String {
    #[cfg(windows)]
    if client::enabled() && portable() {
        client::open_folder();
    }
    String::new()
}

#[cfg(any(windows, target_os = "macos"))]
mod client {
    use super::*;
    use sha2::{Digest, Sha256};
    #[cfg(windows)]
    use std::{fs::OpenOptions, io::Write, os::windows::{fs::OpenOptionsExt, io::AsRawHandle}, process::Command};
    use std::{
        fs,
        io::Read,
        path::{Path, PathBuf},
        sync::{mpsc::{self, Receiver, SyncSender}, Mutex, OnceLock},
        time::{Duration, Instant},
    };

    /// Background checks run about every two hours (the manifest is a small static file), and
    /// again when the main window comes back from the tray, at most every ten minutes.
    const CHECK_EVERY: Duration = Duration::from_secs(2 * 3600);
    const CHECK_JITTER_SECS: u64 = 15 * 60;
    const SHOWN_CHECK_GAP: Duration = Duration::from_secs(10 * 60);
    const WINDOW_POLL: Duration = Duration::from_secs(5);
    const DOWNLOAD_BUDGET: Duration = Duration::from_secs(90 * 60);
    const INSTALL_HANDOFF_TIMEOUT: Duration = Duration::from_secs(120);
    #[cfg(windows)]
    const OFFER_FILE: &str = "zhidie-update-offer.json";

    fn next_check_after(now: Instant, jitter_secs: u64) -> Instant {
        now + CHECK_EVERY - Duration::from_secs(CHECK_JITTER_SECS)
            + Duration::from_secs(jitter_secs % (2 * CHECK_JITTER_SECS + 1))
    }

    fn schedule_check(now: Instant) -> Instant {
        next_check_after(now, hbb_common::rand::random())
    }

    /// The window just came back on screen and the last check is old enough.
    fn shown_check_due(was_visible: bool, visible: bool, last_check: Option<Instant>, now: Instant) -> bool {
        visible && !was_visible && last_check.map_or(true, |last| now.saturating_duration_since(last) >= SHOWN_CHECK_GAP)
    }
    static WORKER: OnceLock<SyncSender<bool>> = OnceLock::new();
    static STATE: Mutex<Status> = Mutex::new(Status {
        state: "idle", offer: None, received: 0, skipped: false,
        automatic_check: false, handoff_timed_out: false,
        error: String::new(), failed_op: "", path: String::new(), note: "",
    });

    struct Status {
        state: &'static str,
        offer: Option<Manifest>,
        received: u64,
        skipped: bool,
        automatic_check: bool,
        handoff_timed_out: bool,
        error: String,
        failed_op: &'static str,
        path: String,
        /// Shown under the progress while a slow or dropped download is being retried.
        note: &'static str,
    }

    impl Status {
        fn install_error(&self, installer_running: impl FnOnce() -> ResultType<bool>) -> Option<&'static str> {
            if self.state == "failed" && self.failed_op == "check" {
                Some("上次检查更新失败，请先重新检查更新")
            } else if self.offer.is_none() || self.skipped {
                Some("没有可安装的更新")
            } else if self.handoff_timed_out {
                match installer_running() {
                    Ok(true) => Some("安装程序仍在运行，请等它结束或关闭后再试"),
                    Ok(false) => None,
                    Err(_) => Some("无法确认安装程序是否已退出，请稍后再试"),
                }
            } else {
                None
            }
        }

        fn begin_automatic_check(&mut self) {
            self.begin(false);
            self.automatic_check = true;
        }

        fn join_check(&mut self) -> bool {
            if self.state != "checking" {
                return false;
            }
            self.automatic_check = false;
            true
        }

        fn begin(&mut self, install: bool) {
            self.state = if install { "downloading" } else { "checking" };
            self.automatic_check = false;
            if install {
                self.handoff_timed_out = false;
            }
            self.failed_op = "";
            self.error.clear();
            self.path.clear();
            self.received = 0;
        }

        fn apply_manifest(&mut self, manifest: Option<Manifest>, current: u64, skipped: &str) {
            let offer = manifest.as_ref().is_some_and(|m| should_offer(m.build, current, skipped));
            self.offer = manifest.filter(|m| should_offer(m.build, current, ""));
            self.skipped = self.offer.is_some() && !offer;
            self.state = if offer { "available" } else { "idle" };
            self.received = 0;
            self.error.clear();
            self.path.clear();
        }

        fn fail(&mut self, op: &'static str, error: impl std::fmt::Display) {
            if op == "check" && self.state == "checking" && self.automatic_check {
                self.state = if self.offer.is_some() && !self.skipped { "available" } else { "idle" };
                return;
            }
            self.state = "failed";
            self.failed_op = op;
            #[cfg(target_os = "macos")]
            if error.to_string() == macos::CANCELLED {
                self.error = macos::CANCELLED.to_owned();
                return;
            }
            self.error = format!("更新失败：{error}");
        }

        fn expire_handoff(&mut self, started: Instant, now: Instant) -> bool {
            if self.state != "installing" || now.saturating_duration_since(started) < INSTALL_HANDOFF_TIMEOUT {
                return false;
            }
            self.handoff_timed_out = true;
            self.fail("install", "等待安装程序关闭客户端超时，请确认安装程序已退出后重试");
            true
        }
    }

    pub(super) fn enabled() -> bool {
        #[cfg(target_os = "macos")]
        if !cfg!(target_arch = "aarch64") || crate::get_app_name() != "ZhidieDesk" {
            return false;
        }
        !hbb_common::config::is_incoming_only()
            && public_key(CLIENT_PUBKEY).is_some()
    }

    #[cfg(target_os = "macos")]
    fn installer_running() -> ResultType<bool> {
        Ok(false)
    }

    #[cfg(windows)]
    fn installer_running() -> ResultType<bool> {
        use crate::platform::windows::{
            get_current_process_session_id, get_process_executable_path, get_session_id_of_process,
        };
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use ::windows::Win32::{
            Foundation::ERROR_NO_MORE_FILES,
            System::Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
            },
        };

        let dirs = hbb_common::directories_next::BaseDirs::new().ok_or_else(|| anyhow!("缺少本地应用目录"))?;
        let app = crate::get_app_name();
        let exe = format!("{app}.exe");
        let session = get_current_process_session_id().ok_or_else(|| anyhow!("无法确认当前会话"))?;
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)? };
        let _owned = unsafe { OwnedHandle::from_raw_handle(snapshot.0) };
        let mut entry = PROCESSENTRY32W::default();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        unsafe { Process32FirstW(snapshot, &mut entry)? };
        loop {
            let pid = entry.th32ProcessID;
            let name = entry.szExeFile.split(|&c| c == 0).next().unwrap_or_default();
            if pid != std::process::id() && String::from_utf16_lossy(name).eq_ignore_ascii_case(&exe)
                && get_session_id_of_process(pid).ok_or_else(|| anyhow!("无法确认进程会话"))? == session
            {
                let image = get_process_executable_path(pid)?;
                if is_installer_image(&image, dirs.data_local_dir(), &app) {
                    return Ok(true);
                }
            }
            match unsafe { Process32NextW(snapshot, &mut entry) } {
                Ok(()) => {}
                Err(error) if error.code() == ERROR_NO_MORE_FILES.to_hresult() => return Ok(false),
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub(super) fn start() {
        WORKER.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel(1);
            std::thread::spawn(move || run(rx));
            tx
        });
    }

    pub(super) fn status() -> String {
        let state = STATE.lock().unwrap();
        let offer = state.offer.as_ref();
        serde_json::json!({
            "state": state.state, "current_build": current_build(),
            "build": offer.map_or(0, |offer| offer.build),
            "version": offer.map_or("", |offer| offer.version.as_str()),
            "notes": offer.map_or("", |offer| offer.notes.as_str()),
            "size_bytes": offer.map_or(0, |offer| offer.size),
            "received": state.received, "total": offer.map_or(0, |offer| offer.size),
            "skipped": state.skipped, "failed_op": state.failed_op,
            "error": state.error, "auto_check": true,
            "portable": portable(), "path": state.path, "note": state.note
        }).to_string()
    }

    pub(super) fn request(install: bool) -> String {
        let Some(worker) = WORKER.get() else {
            return "请先检查更新".to_owned();
        };
        let mut state = STATE.lock().unwrap();
        if !install && state.join_check() {
            return String::new();
        }
        if matches!(state.state, "checking" | "downloading" | "verifying" | "installing")
            || (install && state.state == "ready")
        {
            return if install { "更新正在进行中".to_owned() } else { String::new() };
        }
        if install {
            if let Some(error) = state.install_error(installer_running) {
                return error.to_owned();
            }
        }
        if let Err(error) = worker.try_send(install) {
            let error = format!("无法启动更新：{error}");
            if install {
                state.fail("install", &error);
            }
            return error;
        }
        state.begin(install);
        String::new()
    }

    pub(super) fn skip() {
        let mut state = STATE.lock().unwrap();
        if matches!(state.state, "checking" | "downloading" | "verifying" | "installing") {
            return;
        }
        if let Some(offer) = state.offer.as_ref() {
            Config::set_option(OPT_SKIP.to_owned(), offer.build.to_string());
            state.skipped = true;
        }
        state.state = "idle";
        state.failed_op = "";
        state.error.clear();
        state.path.clear();
        state.received = 0;
    }

    #[cfg(windows)]
    pub(super) fn open_folder() {
        let path = STATE.lock().unwrap().path.clone();
        if !path.is_empty() {
            if let Err(error) = Command::new("explorer.exe").arg("/select,").arg(path).spawn() {
                fail("", error.into());
            }
        }
    }

    pub(super) fn fail(op: &'static str, error: hbb_common::anyhow::Error) {
        hbb_common::throttled_log!(Duration::from_secs(3600), warn,
            "zhidie client update failed ({op}): {}", failure_category(&error));
        STATE.lock().unwrap().fail(op, error);
    }

    fn run(rx: Receiver<bool>) {
        let mut next_check = Instant::now();
        let mut last_check: Option<Instant> = None;
        let mut handoff = None;
        let mut was_visible = true;
        #[cfg(target_os = "macos")]
        let mut cached_dmg = None;
        loop {
            let wait = next_check.saturating_duration_since(Instant::now()).min(WINDOW_POLL);
            let action = match rx.recv_timeout(wait) {
                Ok(install) => Some(install),
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let now = Instant::now();
                    #[cfg(windows)]
                    let visible = crate::zhidie_tray::main_window_visible();
                    #[cfg(target_os = "macos")]
                    let visible = macos::main_window_visible();
                    let shown = shown_check_due(was_visible, visible, last_check, now);
                    was_visible = visible;
                    if handoff.is_some_and(|at| STATE.lock().unwrap().expire_handoff(at, now)) {
                        handoff = None;
                        next_check = schedule_check(now);
                        continue;
                    }
                    if now < next_check && !shown {
                        continue;
                    }
                    next_check = schedule_check(now);
                    let mut state = STATE.lock().unwrap();
                    if enabled()
                        && !matches!(state.state, "checking" | "downloading" | "verifying" | "installing")
                    {
                        state.begin_automatic_check();
                        Some(false)
                    } else {
                        None
                    }
                }
            };
            if let Some(install) = action {
                if !enabled() {
                    continue;
                }
                let result = if install {
                    #[cfg(windows)]
                    { download_and_install() }
                    #[cfg(target_os = "macos")]
                    { download_and_install(&mut cached_dmg) }
                } else {
                    check_manifest()
                };
                if !install {
                    last_check = Some(Instant::now());
                    next_check = schedule_check(Instant::now());
                }
                if let Err(error) = result {
                    fail(if install { "install" } else { "check" }, error);
                } else if cfg!(windows) && install && STATE.lock().unwrap().state == "installing" {
                    // The wrapper only waits for the inner installer to start. It should close this client.
                    handoff = Some(Instant::now());
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use super::super::tests::manifest;

        fn with_offer(state: &'static str) -> Status {
            Status {
                state, offer: Some(manifest(12)),
                automatic_check: false, handoff_timed_out: false,
                received: 0, skipped: false, error: String::new(), failed_op: "",
                path: String::new(), note: "",
            }
        }

        #[test]
        fn manifest_status_distinguishes_skipped_missing_and_older_builds() {
            let mut state = with_offer("checking");
            state.apply_manifest(Some(manifest(12)), 11, "12");
            assert_eq!((state.state, state.skipped), ("idle", true));
            assert_eq!(state.offer.as_ref().unwrap().build, 12);
            state.apply_manifest(None, 11, "12");
            assert_eq!((state.state, state.skipped), ("idle", false));
            assert!(state.offer.is_none());
            state.apply_manifest(Some(manifest(12)), 13, "");
            assert!(state.offer.is_none());
            state.apply_manifest(Some(manifest(14)), 13, "12");
            assert_eq!((state.state, state.skipped), ("available", false));
        }

        #[cfg(windows)]
        #[test]
        fn timed_out_handoff_requires_installer_exit_even_after_recheck() {
            let mut state = with_offer("installing");
            let start = Instant::now();
            assert!(!state.expire_handoff(start, start + WINDOW_POLL));
            assert!(state.expire_handoff(start, start + INSTALL_HANDOFF_TIMEOUT));
            assert_eq!((state.state, state.failed_op), ("failed", "install"));
            assert!(state.error.contains("超时"));
            let busy = Some("安装程序仍在运行，请等它结束或关闭后再试");
            assert_eq!(state.install_error(|| Ok(true)), busy);
            state.begin(false);
            state.apply_manifest(Some(manifest(12)), 11, "");
            assert_eq!(state.install_error(|| Ok(true)), busy);
            assert!(state.install_error(|| Err(anyhow!("无法查询"))).is_some());
            assert_eq!(state.install_error(|| Ok(false)), None);
        }

        #[test]
        fn automatic_check_fails_quietly_unless_a_user_joins() {
            let mut state = with_offer("available");
            for skipped in [false, true] {
                state.skipped = skipped;
                state.begin_automatic_check();
                state.fail("check", "连接失败");
                assert_eq!(state.state, if skipped { "idle" } else { "available" });
                assert_eq!((state.failed_op, state.error.as_str()), ("", ""));
                assert_eq!(state.offer.as_ref().unwrap().build, 12);
                assert_eq!(state.install_error(|| Ok(false)).is_none(), !skipped);
            }
            state.offer = None;
            state.skipped = false;
            state.begin_automatic_check();
            state.fail("check", "连接失败");
            assert_eq!((state.state, state.failed_op, state.error.as_str()), ("idle", "", ""));
            state.begin_automatic_check();
            assert!(state.join_check());
            state.fail("check", "连接失败");
            assert_eq!((state.state, state.failed_op), ("failed", "check"));
            assert!(state.error.contains("连接失败"));
        }

        #[test]
        fn failed_check_blocks_cached_install_but_failed_handoff_is_retryable() {
            let mut state = with_offer("available");
            state.begin(false);
            state.fail("check", "连接失败");
            assert_eq!((state.state, state.failed_op), ("failed", "check"));
            assert_eq!(state.install_error(|| Ok(false)), Some("上次检查更新失败，请先重新检查更新"));
            state.begin(false);
            assert_eq!((state.state, state.failed_op), ("checking", ""));
            assert!(state.error.is_empty());

            state.state = "installing";
            state.fail("install", "安装程序启动失败");
            assert_eq!((state.state, state.failed_op), ("failed", "install"));
            assert_eq!(state.install_error(|| Ok(true)), None);
            state.begin(true);
            assert_eq!((state.state, state.failed_op), ("downloading", ""));
        }

        #[cfg(windows)]
        #[test]
        fn update_handoff_replaces_the_fixed_file_with_exact_offer_bytes() {
            let directory = std::env::temp_dir().join(format!("zhidie-offer-{}", uuid::Uuid::new_v4()));
            let raw = b"  { \"sig\": \"test\", \"data\": \"chosen\" }\r\n";
            write_offer(&directory, b"previous").unwrap();
            write_offer(&directory, raw).unwrap();
            assert!(write_offer(&directory, &vec![0; 64 * 1024 + 1]).is_err());
            let path = directory.join(OFFER_FILE);
            assert_eq!(fs::read(&path).unwrap(), raw);
            fs::remove_file(path).unwrap();
            fs::remove_dir(directory).unwrap();
        }

        #[cfg(windows)]
        #[test]
        fn interrupted_download_is_removed_but_completed_file_can_be_reopened() {
            use std::io::Write;

            let path = std::env::temp_dir().join(format!("zhidie-download-{}.exe", uuid::Uuid::new_v4()));
            let mut partial = create_download(&path).unwrap();
            partial.write_all(b"part").unwrap();
            drop(partial);
            assert_eq!(fs::metadata(&path).unwrap_err().kind(), std::io::ErrorKind::NotFound);

            let mut complete = create_download(&path).unwrap();
            complete.write_all(b"complete").unwrap();
            complete.sync_all().unwrap();
            delete_on_close(&complete, false).unwrap();
            drop(complete);
            assert!(create_download(&path).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"complete");
            fs::remove_file(path).unwrap();
        }
    }

    #[cfg(test)]
    mod schedule_tests {
        use super::*;

        #[test]
        fn background_checks_run_every_two_hours_within_a_quarter_hour() {
            let now = Instant::now();
            for jitter in [0, 1, 900, 1800, 1801, u64::MAX] {
                let gap = next_check_after(now, jitter) - now;
                assert!(gap >= Duration::from_secs(105 * 60) && gap <= Duration::from_secs(135 * 60), "{gap:?}");
            }
            assert_eq!(next_check_after(now, 900) - now, CHECK_EVERY);
        }

        #[test]
        fn showing_the_window_checks_at_most_every_ten_minutes() {
            // Ahead of the clock, so subtracting cannot go before boot.
            let now = Instant::now() + Duration::from_secs(3600);
            let old = now - Duration::from_secs(11 * 60);
            let recent = now - Duration::from_secs(9 * 60);
            assert!(shown_check_due(false, true, None, now));
            assert!(shown_check_due(false, true, Some(old), now));
            assert!(!shown_check_due(false, true, Some(recent), now));
            assert!(!shown_check_due(true, true, Some(old), now));
            assert!(!shown_check_due(false, false, Some(old), now));
        }
    }

    fn fetch_manifest(url: &str, key: &sign::PublicKey) -> ResultType<Option<Manifest>> {
        let request = crate::hbbs_http::create_anonymous_http_client()?.get(url).timeout(Duration::from_secs(30));
        let (status, bytes) = crate::zhidie_api::send_with(request, |_| Ok(()), |response| {
            let status = response.status();
            let mut bytes = Vec::new();
            if status.is_success() {
                response.take(64 * 1024 + 1).read_to_end(&mut bytes)?;
            }
            Ok((status, bytes))
        })?;
        if status == reqwest::StatusCode::NOT_FOUND {
            // Nothing published yet: that is "no update", not an error.
            return Ok(None);
        }
        if !status.is_success() {
            bail!("更新服务器返回 HTTP {}", status);
        }
        #[cfg(windows)]
        let manifest = {
            let mut manifest = parse_manifest(&bytes, key)?;
            manifest.signed_envelope = bytes;
            manifest
        };
        #[cfg(target_os = "macos")]
        let manifest = parse_mac_manifest(&bytes, key)?;
        Ok(Some(manifest))
    }

    fn check_manifest() -> ResultType<()> {
        let key = public_key(CLIENT_PUBKEY).ok_or_else(|| anyhow!("更新未启用"))?;
        let test_channel = is_test_channel(&Config::get_option(OPT_CHANNEL));
        let stable = fetch_manifest(CLIENT_MANIFEST_URL, &key);
        let manifest = if test_channel {
            let test = fetch_manifest(CLIENT_TEST_MANIFEST_URL, &key);
            if let (Err(error), Ok(Some(_))) | (Ok(Some(_)), Err(error)) = (&stable, &test) {
                let channel = if stable.is_err() { "stable" } else { "test" };
                hbb_common::throttled_log!(Duration::from_secs(3600), warn,
                    "zhidie client update: {channel} manifest unavailable ({})", failure_category(error));
            }
            resolve_manifests(stable, test)?
        } else {
            stable?
        };
        let skipped_build = Config::get_option(OPT_SKIP);
        STATE.lock().unwrap().apply_manifest(manifest, current_build(), &skipped_build);
        Ok(())
    }

    fn remove(path: &Path) {
        if let Err(error) = fs::remove_file(path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                hbb_common::throttled_log!(Duration::from_secs(3600), warn,
                    "zhidie client update cleanup: {error}");
            }
        }
    }

    #[cfg(windows)]
    fn delete_on_close(file: &fs::File, delete: bool) -> ResultType<()> {
        use ::windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO},
        };
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: delete.into() };
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileDispositionInfo,
                (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                std::mem::size_of_val(&disposition) as u32,
            )?;
        }
        Ok(())
    }

    #[cfg(windows)]
    fn create_download(path: &Path) -> ResultType<fs::File> {
        use ::windows::Win32::{Foundation::GENERIC_WRITE, Storage::FileSystem::DELETE};
        let file = OpenOptions::new().write(true).create_new(true)
            .access_mode(GENERIC_WRITE.0 | DELETE.0).share_mode(0).open(path)?;
        // Only this handle owns the partial download, even if Windows terminates the process.
        if let Err(error) = delete_on_close(&file, true) {
            drop(file);
            remove(path);
            return Err(error);
        }
        Ok(file)
    }

    #[cfg(windows)]
    pub(crate) fn persist_update_offer(bytes: &[u8]) -> ResultType<()> {
        let directory = Config::path("");
        if !directory.is_absolute() {
            bail!("无法确定更新清单目录");
        }
        write_offer(&directory, bytes)
    }

    #[cfg(windows)]
    fn write_offer(directory: &Path, bytes: &[u8]) -> ResultType<()> {
        if bytes.is_empty() || bytes.len() > 64 * 1024 {
            bail!("更新清单大小无效");
        }
        fs::create_dir_all(directory)?;
        let temporary = directory.join(format!("{OFFER_FILE}.{}.tmp", uuid::Uuid::new_v4()));
        let mut file = create_download(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        delete_on_close(&file, false)?;
        drop(file);
        if let Err(error) = fs::rename(&temporary, directory.join(OFFER_FILE)) {
            remove(&temporary);
            return Err(error.into());
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn verify_update_offer(directory: &Path) -> ResultType<(String, u64)> {
        let key = public_key(CLIENT_PUBKEY).ok_or_else(|| anyhow!("更新未启用"))?;
        let mut bytes = Vec::new();
        crate::platform::windows::elevated_task::open_caller_file(&directory.join(OFFER_FILE))?
            .take(64 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        verify_offer_for_build(&bytes, &key, current_build())
    }

    fn download(manifest: &Manifest, file: &mut fs::File) -> ResultType<()> {
        let downloaded = (|| -> ResultType<()> {
            if !valid_url(&manifest.url) {
                bail!("更新地址无效");
            }
            let client = crate::hbbs_http::create_anonymous_http_client()?;
            // Slow links (tens of KB/s) need well over half an hour for the installer.
            let deadline = Instant::now() + DOWNLOAD_BUDGET;
            crate::zhidie_download::download(&client, &manifest.url, manifest.size, file, deadline,
                &mut |received, retrying| {
                    let mut state = STATE.lock().unwrap();
                    state.received = received;
                    state.note = if retrying { "网络较慢，正在重试…" } else { "" };
                })?;
            file.sync_all()?;
            #[cfg(windows)]
            delete_on_close(file, false)?;
            Ok(())
        })();
        STATE.lock().unwrap().note = "";
        downloaded
    }

    #[cfg(target_os = "macos")]
    fn download_and_install(cached: &mut Option<PathBuf>) -> ResultType<()> {
        let manifest = STATE.lock().unwrap().offer.clone()
            .ok_or_else(|| anyhow!("没有可安装的更新"))?;
        let path = if let Some(path) = cached.take() {
            STATE.lock().unwrap().state = "verifying";
            if verify_download(&path, &manifest).is_ok() {
                path
            } else {
                remove(&path);
                download_dmg(&manifest)?
            }
        } else {
            download_dmg(&manifest)?
        };
        STATE.lock().unwrap().received = manifest.size;
        let result = macos::install(&path, manifest.build, &manifest.sha256, manifest.size, || {
            STATE.lock().unwrap().state = "installing";
        });
        if result.is_err() {
            *cached = Some(path);
        } else {
            remove(&path);
        }
        result
    }

    #[cfg(target_os = "macos")]
    fn download_dmg(manifest: &Manifest) -> ResultType<PathBuf> {
        STATE.lock().unwrap().state = "downloading";
        let (mut file, path) = macos::create_download()?;
        let result = download(manifest, &mut file);
        drop(file);
        STATE.lock().unwrap().state = "verifying";
        if let Err(error) = result.and_then(|()| verify_download(&path, manifest)) {
            remove(&path);
            return Err(error);
        }
        Ok(path)
    }

    #[cfg(windows)]
    fn download_and_install() -> ResultType<()> {
        let manifest = STATE.lock().unwrap().offer.clone()
            .ok_or_else(|| anyhow!("没有可安装的更新"))?;
        let path = std::env::temp_dir().join(format!("zhidie-client-{}-{}.exe",
            manifest.build, Config::get_auto_password(16)));
        let mut file = create_download(&path)?;
        let downloaded = download(&manifest, &mut file);
        drop(file);
        downloaded?;
        let result = (|| -> ResultType<()> {
            STATE.lock().unwrap().state = "verifying";
            verify_download(&path, &manifest)?;
            if portable() {
                let destination = save_portable(&path, &manifest.version)?;
                {
                    let mut state = STATE.lock().unwrap();
                    state.path = destination.to_string_lossy().into_owned();
                    state.state = "ready";
                }
                Command::new("explorer.exe").arg("/select,").arg(&destination).spawn()?;
            } else {
                STATE.lock().unwrap().state = "installing";
                let path_str = path.to_str().ok_or_else(|| anyhow!("安装包路径无效"))?;
                crate::platform::update_to_zhidie_verified(
                    path_str, &manifest.sha256, manifest.size, &manifest.signed_envelope,
                )
                .map_err(|error| error.context("安装程序启动或解压失败，请检查管理员授权和磁盘空间后重试"))?;
            }
            Ok(())
        })();
        remove(&path);
        result
    }

    fn verify_download(path: &Path, manifest: &Manifest) -> ResultType<()> {
        let mut file = fs::File::open(path)?.take(manifest.size + 1);
        let mut digest = Sha256::new();
        let mut size = 0_u64;
        let mut chunk = [0_u8; 64 * 1024];
        loop {
            let count = file.read(&mut chunk)?;
            if count == 0 { break; }
            size += count as u64;
            digest.update(&chunk[..count]);
        }
        if size != manifest.size
            || !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(&manifest.sha256)
        {
            bail!("安装包大小或 SHA256 校验失败");
        }
        Ok(())
    }

    #[cfg(windows)]
    fn save_portable(source: &Path, version: &str) -> ResultType<PathBuf> {
        let directory = hbb_common::directories_next::UserDirs::new()
            .and_then(|dirs| dirs.download_dir().map(Path::to_path_buf))
            .filter(|path| path.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let mut destination = directory.join(format!("ZhidieDesk-{version}.exe"));
        // Never overwrite a user's existing download.
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&destination) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // Downloaded this version before: keep that file, save under a new name.
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or_default();
                destination = directory.join(format!("ZhidieDesk-{version}-{stamp}.exe"));
                OpenOptions::new().write(true).create_new(true).open(&destination)?
            }
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists
                && directory != std::env::temp_dir() => {
                destination = std::env::temp_dir().join(format!("ZhidieDesk-{version}.exe"));
                OpenOptions::new().write(true).create_new(true).open(&destination)?
            }
            Err(error) => return Err(error.into()),
        };
        let copied = (|| -> ResultType<()> {
            std::io::copy(&mut fs::File::open(source)?, &mut file)?;
            file.sync_all()?;
            Ok(())
        })();
        drop(file);
        if let Err(error) = copied {
            remove(&destination);
            return Err(error);
        }
        Ok(destination)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(data: &str, secret: &sign::SecretKey) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"data": data, "sig": base64::encode(
            sign::sign_detached(data.as_bytes(), secret).as_ref(), base64::Variant::Original)
        })).unwrap()
    }

    #[test]
    fn update_handoff_requires_a_signed_strictly_newer_build() {
        sodiumoxide::init().unwrap();
        let (key, secret) = sign::gen_keypair();
        let mut data = serde_json::json!({
            "build": 39, "version": "1.5.39", "sha256": "b".repeat(64), "size": 123,
            "url": "https://dl.fancr.top/zhidie/client.exe", "notes": "", "published": 1764800000,
        });
        let bytes = signed(&data.to_string(), &secret);
        assert_eq!(verify_offer_for_build(&bytes, &key, 38).unwrap(), ("b".repeat(64), 123));
        for current in [0, 39, 40] {
            assert!(verify_offer_for_build(&bytes, &key, current).is_err());
        }
        let (other, _) = sign::gen_keypair();
        assert!(verify_offer_for_build(&bytes, &other, 38).is_err());
        data["signed_envelope"] = serde_json::json!([]);
        assert!(verify_offer_for_build(&signed(&data.to_string(), &secret), &key, 38).is_err());
    }

    #[test]
    fn mac_manifest_is_strict_and_separate_from_windows() {
        sodiumoxide::init().unwrap();
        let (key, secret) = sign::gen_keypair();
        let mut data = serde_json::json!({
            "kind": "client-macos", "arch": "arm64", "build": 42, "version": "1.5.42",
            "sha256": "c".repeat(64), "size": 456, "url": "https://dl.fancr.top/client.dmg",
            "notes": "", "published": 1764800000,
        });
        let parse = |v: &serde_json::Value| parse_mac_manifest(&signed(&v.to_string(), &secret), &key);
        assert_eq!(parse(&data).unwrap().build, 42);
        for field in data.as_object().unwrap().keys() {
            let mut missing = data.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(parse(&missing).is_err(), "{field}");
        }
        for (field, value) in [("kind", "host-macos"), ("arch", "x64"), ("extra", "unexpected"),
            ("url", "https://dl.fancr.top/client.exe"), ("url", "https://evil.test/client.dmg")] {
            let mut invalid = data.clone();
            invalid[field] = value.into();
            assert!(parse(&invalid).is_err(), "{field}");
        }
        data.as_object_mut().unwrap().remove("arch");
        assert!(parse_manifest(&signed(&data.to_string(), &secret), &key).is_err());
        data.as_object_mut().unwrap().remove("kind");
        assert!(parse_manifest(&signed(&data.to_string(), &secret), &key).is_ok());
        assert!(parse(&data).is_err());
    }

    #[test]
    fn signed_manifest_parsing_and_tampering() {
        sodiumoxide::init().unwrap();
        assert!(public_key(CLIENT_PUBKEY).is_some());
        let (key, secret) = sign::gen_keypair();
        let data = serde_json::json!({"build": 39, "version": "1.5.39", "sha256": "a".repeat(64),
            "size": 123, "url": "https://dl.fancr.top/zhidie/ZhidieDesk-1.5.39-b39.exe",
            "notes": "用户选择更新", "published": 1764800000}).to_string();
        let envelope = signed(&data, &secret);
        let manifest = parse_manifest(&envelope, &key).unwrap();
        assert_eq!((manifest.build, manifest.version.as_str()), (39, "1.5.39"));
        let mut tampered: serde_json::Value = serde_json::from_slice(&envelope).unwrap();
        tampered["data"] = serde_json::Value::String(data.replace("\"1.5.39\"", "\"1.5.40\""));
        assert!(parse_manifest(&serde_json::to_vec(&tampered).unwrap(), &key).is_err());
        let (other_key, _) = sign::gen_keypair();
        assert!(parse_manifest(&envelope, &other_key).is_err());
        let mut invalid: serde_json::Value = serde_json::from_str(&data).unwrap();
        for (field, value) in [("size", serde_json::json!(-1)), ("version", serde_json::json!("../escape")),
            ("sha256", serde_json::json!("invalid")), ("url", serde_json::json!("https://evil.test/x"))] {
            let old = invalid[field].clone();
            invalid[field] = value;
            assert!(parse_manifest(&signed(&invalid.to_string(), &secret), &key).is_err());
            invalid[field] = old;
        }
        assert!(parse_manifest(br#"{"data":{},"sig":""}"#, &key).is_err());
        assert!(public_key("").is_none());
        assert!(public_key("invalid").is_none());
        assert!(public_key(&base64::encode([0; 31], base64::Variant::Original)).is_none());
    }

    #[test]
    fn url_gate_rejects_other_hosts_credentials_ports_and_queries() {
        for value in ["https://fancr.top/x", "https://rdapi.fancr.top/zhidie/client/latest.json"] {
            assert!(valid_url(value), "{value}");
        }
        for value in ["http://fancr.top/x", "https://evilfancr.top/x", "https://fancr.top.evil/x",
            "https://user@fancr.top/x", "https://@fancr.top/x", "https://fancr.top:443/x",
            "https://fancr.top:444/x", "https://fancr.top/x?token=a", "https://fancr.top/x#y",
            "https://api.rustdesk.com/x", "https://fancr.top\\@evil.test/x"] {
            assert!(!valid_url(value), "{value}");
        }
    }

    #[test]
    fn only_new_unskipped_builds_are_offered() {
        assert!(should_offer(12, 11, ""));
        assert!(!should_offer(12, 0, ""));
        assert!(!should_offer(12, 12, ""));
        assert!(!should_offer(11, 12, ""));
        assert!(!should_offer(12, 11, "12"));
    }

    #[test]
    fn only_exact_test_option_selects_test_channel() {
        assert!(is_test_channel("test"));
        for value in ["", "stable", "TEST", " test", "test ", "unknown"] {
            assert!(!is_test_channel(value), "{value}");
        }
    }

    pub(super) fn manifest(build: u64) -> Manifest {
        Manifest {
            build, version: String::new(), sha256: String::new(), size: 1,
            url: String::new(), notes: String::new(), _published: 0, signed_envelope: Vec::new(),
        }
    }

    #[test]
    fn installer_image_must_be_in_the_update_extraction_directory() {
        use std::path::Path;
        let local = Path::new("Local");
        let matches = |base: &Path, dir: &str| is_installer_image(&base.join(dir).join("ZHIDIEDESK.exe"), local, "ZhidieDesk");
        assert!(matches(local, "zhidiedesk"));
        assert!(!matches(Path::new("Program Files"), "ZhidieDesk"));
        assert!(!matches(local, "zhidiedesk-49"));
    }

    #[test]
    fn update_log_categories_exclude_untrusted_details() {
        assert_eq!(failure_category(&anyhow!("更新清单签名验证失败: private-data")), "签名");
        assert_eq!(failure_category(&anyhow!("https://example.invalid/?token=private-data")), "其他");
    }

    #[test]
    fn test_channel_keeps_the_other_verified_manifest_on_failure() {
        let failed = || Err(anyhow!("HTTP 503"));
        let verified = || Ok(Some(manifest(12)));
        for result in [resolve_manifests(verified(), failed()), resolve_manifests(failed(), verified())] {
            assert_eq!(result.unwrap().unwrap().build, 12);
        }
        assert!(resolve_manifests(failed(), failed()).is_err());
        assert!(resolve_manifests(Ok(None), failed()).is_err());
        assert!(resolve_manifests(failed(), Ok(None)).is_err());
        assert!(resolve_manifests(Ok(None), Ok(None)).unwrap().is_none());
    }

    #[test]
    fn test_channel_selects_highest_available_build() {
        assert!(select_manifest(None, None).is_none());
        for (stable, test, expected) in [
            (Some(12), None, 12), (None, Some(13), 13),
            (Some(12), Some(13), 13), (Some(14), Some(13), 14),
            (Some(14), Some(14), 14),
        ] {
            assert_eq!(select_manifest(stable.map(&manifest), test.map(&manifest)).unwrap().build, expected);
        }
    }
}
