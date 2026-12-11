use hbb_common::config::Config;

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
const OPT_AUTO: &str = "zhidie-update-auto-check";
#[cfg(windows)]
const OPT_SKIP: &str = "zhidie-update-skip";
#[cfg(windows)]
const OPT_CHANNEL: &str = "zhidie-update-channel";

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

#[cfg(any(windows, test))]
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
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn public_key(encoded: &str) -> Option<sign::PublicKey> {
    let decoded = base64::decode(encoded, base64::Variant::Original).ok()?;
    sign::PublicKey::from_slice(&decoded)
}

#[cfg(any(windows, test))]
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

#[cfg(any(windows, test))]
fn parse_manifest(bytes: &[u8], key: &sign::PublicKey) -> ResultType<Manifest> {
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
    let manifest: Manifest = serde_json::from_str(&envelope.data)?;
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

#[cfg(any(windows, test))]
fn should_offer(build: u64, current: u64, skipped: &str) -> bool {
    current != 0 && build > current && skipped.parse::<u64>().ok() != Some(build)
}

#[cfg(any(windows, test))]
fn is_test_channel(value: &str) -> bool {
    value == "test"
}

#[cfg(any(windows, test))]
fn select_manifest(stable: Option<Manifest>, test: Option<Manifest>) -> Option<Manifest> {
    match (stable, test) {
        (Some(stable), Some(test)) => Some(if test.build >= stable.build { test } else { stable }),
        (stable, test) => test.or(stable),
    }
}

pub fn status() -> String {
    #[cfg(windows)]
    if hbb_common::config::is_incoming_only() {
        return crate::zhidie_managed::host_update_request("status");
    }
    #[cfg(windows)]
    if windows::enabled() {
        windows::start();
        return windows::status();
    }
    serde_json::json!({
        "state": "disabled", "current_build": current_build(), "build": 0,
        "version": "", "notes": "", "size_bytes": 0, "received": 0, "total": 0,
        "error": "", "skipped": false,
        "auto_check": Config::get_option(OPT_AUTO) != "N",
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
    #[cfg(windows)]
    if windows::enabled() {
        let _ = status();
        let error = windows::request(false);
        if !error.is_empty() {
            windows::fail(error);
        }
    }
    String::new()
}

pub fn install() -> String {
    #[cfg(windows)]
    if hbb_common::config::is_incoming_only() {
        return crate::zhidie_managed::host_update_request("install");
    }
    #[cfg(windows)]
    if windows::enabled() {
        return windows::request(true);
    }
    "此客户端未启用更新".to_owned()
}

pub fn skip() -> String {
    #[cfg(windows)]
    if windows::enabled() {
        windows::skip();
    }
    String::new()
}

pub fn set_auto(on: bool) -> String {
    #[cfg(windows)]
    if windows::enabled() {
        Config::set_option(OPT_AUTO.to_owned(), if on { "Y" } else { "N" }.to_owned());
    }
    #[cfg(not(windows))]
    let _ = on;
    String::new()
}

pub fn open_folder() -> String {
    #[cfg(windows)]
    if windows::enabled() && portable() {
        windows::open_folder();
    }
    String::new()
}

#[cfg(windows)]
mod windows {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{
        fs::{self, OpenOptions},
        io::Read,
        path::{Path, PathBuf},
        process::Command,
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
        error: String::new(), path: String::new(), note: "",
    });

    struct Status {
        state: &'static str,
        offer: Option<Manifest>,
        received: u64,
        skipped: bool,
        error: String,
        path: String,
        /// Shown under the progress while a slow or dropped download is being retried.
        note: &'static str,
    }

    pub(super) fn enabled() -> bool {
        !hbb_common::config::is_incoming_only()
            && public_key(CLIENT_PUBKEY).is_some()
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
            "skipped": state.skipped,
            "error": state.error, "auto_check": Config::get_option(OPT_AUTO) != "N",
            "portable": portable(), "path": state.path, "note": state.note
        }).to_string()
    }

    pub(super) fn request(install: bool) -> String {
        let Some(worker) = WORKER.get() else {
            return "请先检查更新".to_owned();
        };
        let mut state = STATE.lock().unwrap();
        if matches!(state.state, "checking" | "downloading" | "verifying" | "installing")
            || (install && state.state == "ready")
        {
            return if install { "更新正在进行中".to_owned() } else { String::new() };
        }
        if install && (state.offer.is_none() || state.skipped) {
            return "没有可安装的更新".to_owned();
        }
        if let Err(error) = worker.try_send(install) {
            return format!("无法启动更新：{error}");
        }
        state.state = if install { "downloading" } else { "checking" };
        state.error.clear();
        state.path.clear();
        state.received = 0;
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
        state.error.clear();
        state.path.clear();
        state.received = 0;
    }

    pub(super) fn open_folder() {
        let path = STATE.lock().unwrap().path.clone();
        if !path.is_empty() {
            if let Err(error) = Command::new("explorer.exe").arg("/select,").arg(path).spawn() {
                fail(error);
            }
        }
    }

    pub(super) fn fail(error: impl std::fmt::Display) {
        hbb_common::throttled_log!(Duration::from_secs(3600), warn, "zhidie client update: {error}");
        let mut state = STATE.lock().unwrap();
        state.state = "failed";
        state.error = format!("更新失败：{error}");
    }

    fn run(rx: Receiver<bool>) {
        let mut next_check = Instant::now();
        let mut last_check: Option<Instant> = None;
        let mut was_visible = true;
        loop {
            // (install, automatic): only the background checks are automatic.
            let wait = next_check.saturating_duration_since(Instant::now()).min(WINDOW_POLL);
            let action = match rx.recv_timeout(wait) {
                Ok(install) => Some((install, false)),
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let now = Instant::now();
                    let visible = crate::zhidie_tray::main_window_visible();
                    let shown = shown_check_due(was_visible, visible, last_check, now);
                    was_visible = visible;
                    if now < next_check && !shown {
                        continue;
                    }
                    next_check = schedule_check(now);
                    let mut state = STATE.lock().unwrap();
                    if enabled() && Config::get_option(OPT_AUTO) != "N"
                        && !matches!(state.state, "checking" | "downloading" | "verifying" | "installing")
                    {
                        state.state = "checking";
                        state.error.clear();
                        state.received = 0;
                        state.path.clear();
                        Some((false, true))
                    } else {
                        None
                    }
                }
            };
            if let Some((install, automatic)) = action {
                if !enabled() {
                    continue;
                }
                let result = if install { download_and_install() } else { check_manifest() };
                if !install {
                    last_check = Some(Instant::now());
                    next_check = schedule_check(Instant::now());
                }
                match result {
                    // Nobody asked for this check: log it, keep any earlier offer, show nothing.
                    Err(error) if automatic => {
                        hbb_common::throttled_log!(Duration::from_secs(3600), warn,
                            "zhidie client update check: {error}");
                        let mut state = STATE.lock().unwrap();
                        state.state = if state.offer.is_some() && !state.skipped { "available" } else { "idle" };
                        state.error.clear();
                    }
                    Err(error) => fail(error),
                    Ok(()) => {}
                }
            }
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

    fn check_manifest() -> ResultType<()> {
        let key = public_key(CLIENT_PUBKEY)
            .ok_or_else(|| anyhow!("更新未启用"))?;
        if is_test_channel(&Config::get_option(OPT_CHANNEL)) {
            return check_test_manifests(&key);
        }
        let response = crate::hbbs_http::create_anonymous_http_client()?
            .get(CLIENT_MANIFEST_URL)
            .timeout(Duration::from_secs(30))
            .send()?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            // Nothing published yet: that is "no update", not an error.
            let mut state = STATE.lock().unwrap();
            state.state = "idle";
            state.offer = None;
            state.skipped = false;
            state.error.clear();
            return Ok(());
        }
        if !response.status().is_success() {
            bail!("更新服务器返回 HTTP {}", response.status());
        }
        let mut bytes = Vec::new();
        response.take(64 * 1024 + 1).read_to_end(&mut bytes)?;
        let manifest = parse_manifest(&bytes, &key)?;
        let skipped_build = Config::get_option(OPT_SKIP);
        let offer = should_offer(manifest.build, current_build(), &skipped_build);
        let skipped = should_offer(manifest.build, current_build(), "")
            && skipped_build.parse::<u64>().ok() == Some(manifest.build);
        let mut state = STATE.lock().unwrap();
        state.state = if offer { "available" } else { "idle" };
        state.offer = if offer || skipped { Some(manifest) } else { None };
        state.skipped = skipped;
        state.received = 0;
        state.error.clear();
        state.path.clear();
        Ok(())
    }

    fn fetch_manifest(url: &str, key: &sign::PublicKey) -> ResultType<Option<Manifest>> {
        let response = crate::hbbs_http::create_anonymous_http_client()?
            .get(url)
            .timeout(Duration::from_secs(30))
            .send()?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            bail!("更新服务器返回 HTTP {}", response.status());
        }
        let mut bytes = Vec::new();
        response.take(64 * 1024 + 1).read_to_end(&mut bytes)?;
        Ok(Some(parse_manifest(&bytes, key)?))
    }

    fn check_test_manifests(key: &sign::PublicKey) -> ResultType<()> {
        let stable = fetch_manifest(CLIENT_MANIFEST_URL, key);
        let test = fetch_manifest(CLIENT_TEST_MANIFEST_URL, key);
        let manifest = select_manifest(stable?, test?);
        let skipped_build = Config::get_option(OPT_SKIP);
        let offer = manifest.as_ref().map_or(false,
            |manifest| should_offer(manifest.build, current_build(), &skipped_build));
        let skipped = manifest.as_ref().map_or(false, |manifest|
            should_offer(manifest.build, current_build(), "")
                && skipped_build.parse::<u64>().ok() == Some(manifest.build));
        let mut state = STATE.lock().unwrap();
        state.state = if offer { "available" } else { "idle" };
        state.offer = if offer || skipped { manifest } else { None };
        state.skipped = skipped;
        state.received = 0;
        state.error.clear();
        state.path.clear();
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

    fn download_and_install() -> ResultType<()> {
        let manifest = STATE.lock().unwrap().offer.clone()
            .ok_or_else(|| anyhow!("没有可安装的更新"))?;
        let path = std::env::temp_dir().join(format!("zhidie-client-{}-{}.exe",
            manifest.build, Config::get_auto_password(16)));
        let mut file = OpenOptions::new().write(true).create_new(true).open(&path)?;
        let downloaded = (|| -> ResultType<()> {
            if !valid_url(&manifest.url) {
                bail!("更新地址无效");
            }
            let client = crate::hbbs_http::create_anonymous_http_client()?;
            // Slow links (tens of KB/s) need well over half an hour for the installer.
            let deadline = Instant::now() + DOWNLOAD_BUDGET;
            crate::zhidie_download::download(&client, &manifest.url, manifest.size, &mut file, deadline,
                &mut |received, retrying| {
                    let mut state = STATE.lock().unwrap();
                    state.received = received;
                    state.note = if retrying { "网络较慢，正在重试…" } else { "" };
                })?;
            file.sync_all()?;
            Ok(())
        })();
        STATE.lock().unwrap().note = "";
        drop(file);
        let result = downloaded.and_then(|()| {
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
                // This runs in the UI process, not the SYSTEM service: use the same verified
                // path as upstream's UI updater (update_new_version needs SYSTEM to launch).
                let path_str = path.to_str().ok_or_else(|| anyhow!("安装包路径无效"))?;
                crate::platform::update_to_verified(path_str, &manifest.sha256, manifest.size)?;
            }
            Ok(())
        });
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

    #[test]
    fn test_channel_selects_highest_available_build() {
        let manifest = |build| Manifest {
            build, version: String::new(), sha256: String::new(), size: 1,
            url: String::new(), notes: String::new(), _published: 0,
        };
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
