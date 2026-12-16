use crate::{
    platform,
    zhidie_jobs::{desktop_sid_for_session, private_acl_by_sddl},
    zhidie_managed::{
        agent_device_post, agent_lease_active, strict_http_client,
        valid_host_update_url, verified_update_data, wake_agent_heartbeat, with_agent_lease_state,
        with_agent_privacy_lease, PrivacyStore, OPT_TOKEN,
    },
    zhidie_update::{public_key, CLIENT_PUBKEY},
};
use hbb_common::{anyhow::anyhow, bail, config::Config, sodiumoxide::crypto::sign, ResultType};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{ffi::OsStrExt, fs::MetadataExt, fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Condvar, Mutex, Once},
    time::{Duration, Instant},
};
use windows::{
    core::{Owned, PCWSTR},
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GENERIC_WRITE, HLOCAL},
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{
            CreateDirectoryW, CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, FILE_SHARE_MODE, READ_CONTROL, WRITE_DAC,
        },
    },
};
use winreg::{
    enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY},
    RegKey,
};

const UNINSTALLER: &str = r"C:\Program Files\ZhidieAgentCloud\uninstall.exe";
const AGENT_REGISTRY: &str = r"SOFTWARE\Zhidie\AgentCloud";
const KEY_FILE: &str = "device-key.json";
const KEY_FILE_VALUE: &str = "KeyFile";
const KEY_DIR_ACL: &str = "O:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x20;;;AU)";
const STAGING_ACL: &str = "O:SYD:P(A;OICI;FA;;;SY)";
const SYSTEM_SID: &str = "S-1-5-18";
const ADMINS_SID: &str = "S-1-5-32-544";
const WORKER_TICK: Duration = Duration::from_secs(3);
const RETRY_DELAY: Duration = Duration::from_secs(30);
const CURRENT_PACKAGE_RETRY_DELAY: Duration = Duration::from_secs(60 * 60);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_JSON: u64 = 64 * 1024;
type Outcome<T> = Result<T, &'static str>;

struct DeferredOffer {
    device: String,
    package: String,
    retry_at: Instant,
    failures: u32,
    error: Option<&'static str>,
}

#[derive(Clone, Default)]
struct Offer {
    token: String,
    lease: String,
    package: String,
    uninstall: bool,
    refresh: bool,
    key_waiting_for_heartbeat: bool,
}

impl Offer {
    fn apply(&mut self, token: &str, value: &Value) {
        if self.token != token {
            *self = Self {
                token: token.to_owned(),
                ..Self::default()
            };
        }
        let lease = value["privacy_lease"].as_str().unwrap_or_default();
        if self.lease != lease {
            self.lease = lease.to_owned();
            self.uninstall = false;
        }
        if value["agent_uninstall"].as_bool() == Some(true)
            || value["revoked"].as_bool() == Some(true)
        {
            self.uninstall = true;
            self.package.clear();
            self.refresh = false;
        } else if let Some(package) = value["agent_package"]
            .as_str()
            .filter(|v| version(v).is_some())
        {
            self.uninstall = false;
            self.package = package.to_owned();
        } else {
            self.package.clear();
        }
        self.refresh |= !self.uninstall && value["agent_key"].as_str() == Some("refresh");
        self.key_waiting_for_heartbeat = false;
    }

    fn should_uninstall(&self, token: &str, lease: &str, lease_ended: bool) -> bool {
        lease_ended || (self.token == token && self.lease == lease && self.uninstall)
    }
}

#[derive(PartialEq)]
struct Report {
    version: String,
    state: &'static str,
    error: &'static str,
}

static OFFER: (Mutex<Offer>, Condvar) = (
    Mutex::new(Offer {
        token: String::new(),
        lease: String::new(),
        package: String::new(),
        uninstall: false,
        refresh: false,
        key_waiting_for_heartbeat: false,
    }),
    Condvar::new(),
);
static REPORT: Mutex<Report> = Mutex::new(Report {
    version: String::new(),
    state: "uninstalled",
    error: "",
});

pub(super) fn start() {
    static START: Once = Once::new();
    if crate::is_server() && platform::is_root() {
        START.call_once(|| {
            if std::thread::Builder::new()
                .name("zhidie-agent-cloud".to_owned())
                .spawn(worker)
                .is_err()
            {
                publish("", "failed", "无法启动安装服务");
            }
        });
    }
}

pub(super) fn report(body: &mut Value) {
    if !platform::is_root() {
        return;
    }
    body["agent_debug"] = json!(true);
    {
        let report = REPORT.lock().unwrap();
        body["agent_version"] = json!(report.version);
        body["agent_install"] = json!({"state": report.state, "error": report.error});
    }
    let status = existing_key_path()
        .and_then(|key| match key {
            Some((path, _directory)) => {
                read_key_status(&path).map_err(|_| "无法读取云电脑钥匙状态")
            }
            None => Ok(KeyStatus::default()),
        })
        .unwrap_or_else(|error| {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie: {error}");
            KeyStatus::default()
        });
    body["agent_key_version"] = json!(status.version);
    body["agent_key_lease"] = json!(status.lease);
}

pub(super) fn apply(token: &str, value: &Value) {
    if !platform::is_root() {
        return;
    }
    OFFER.0.lock().unwrap().apply(token, value);
    OFFER.1.notify_one();
}

fn publish(version: &str, state: &'static str, error: &'static str) {
    let next = Report {
        version: version.to_owned(),
        state,
        error,
    };
    let mut report = REPORT.lock().unwrap();
    if *report != next {
        *report = next;
        drop(report);
        wake_agent_heartbeat();
    }
}

fn version(value: &str) -> Option<(u32, u32, u32)> {
    if value.len() > 32 {
        return None;
    }
    let mut parts = value.split('.');
    let mut next = || {
        parts
            .next()
            .filter(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))?
            .parse()
            .ok()
    };
    let result = (next()?, next()?, next()?);
    parts.next().is_none().then_some(result)
}

fn installed_version() -> Outcome<String> {
    let registry = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(AGENT_REGISTRY, KEY_READ | KEY_WOW64_64KEY);
    match registry.and_then(|key| key.get_value::<String, _>("Version")) {
        Ok(value) if version(&value).is_some() => Ok(value),
        Ok(_) => Err("已安装版本信息无效"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(_) => Err("无法读取已安装版本"),
    }
}

fn register_key_path(path: &Path) -> io::Result<()> {
    let (registry, _) = RegKey::predef(HKEY_LOCAL_MACHINE)
        .create_subkey_with_flags(AGENT_REGISTRY, KEY_SET_VALUE | KEY_WOW64_64KEY)?;
    registry.set_value(KEY_FILE_VALUE, &path.as_os_str())
}

fn ensure_key_path_registered(path: &Path) -> io::Result<()> {
    let registry = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(AGENT_REGISTRY, KEY_READ | KEY_WOW64_64KEY);
    match registry.and_then(|key| key.get_value::<std::ffi::OsString, _>(KEY_FILE_VALUE)) {
        Ok(registered) if registered.as_os_str() == path.as_os_str() => Ok(()),
        Ok(_) => register_key_path(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => register_key_path(path),
        Err(error) => Err(error),
    }
}

fn unregister_key_path() -> Outcome<()> {
    let registry = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(AGENT_REGISTRY, KEY_SET_VALUE | KEY_WOW64_64KEY);
    match registry.and_then(|key| key.delete_value(KEY_FILE_VALUE)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("无法删除云电脑钥匙路径登记"),
    }
}

fn permitted(token: &str, package: Option<&str>) -> bool {
    agent_lease_active(token) && offered(token, package)
}

fn offered(token: &str, package: Option<&str>) -> bool {
    let offer = OFFER.0.lock().unwrap();
    offer.token == token && !offer.uninstall && package.map_or(true, |v| offer.package == v)
}

fn key_permitted(store: &PrivacyStore, token: &str) -> bool {
    store.agent_lease_active(token) && offered(token, None)
}

fn worker() {
    let mut retry_at = Instant::now();
    let mut removing = false;
    let mut skipped = Vec::new();
    loop {
        let (lease, offer, token, remove) = with_agent_lease_state(|store| {
            let offer = OFFER.0.lock().unwrap().clone();
            let token = Config::get_option(OPT_TOKEN);
            let remove = offer.should_uninstall(&token, &store.lease, store.agent_lease_ended(&token));
            (store.lease.clone(), offer, token, remove)
        });
        let key = if remove {
            Ok(false)
        } else {
            sync_existing_key(&token)
        };
        if remove != removing {
            removing = remove;
            retry_at = Instant::now();
        }
        if Instant::now() >= retry_at {
            let current = installed_version();
            let result = match (removing, &current) {
                (true, _) => remove_cloud(current.as_deref().unwrap_or_default(), &token, &lease)
                    .map(|version| (version, None)),
                (false, Ok(current)) => {
                    key.and_then(|exists| maintain(&offer, &token, current, exists, &mut skipped))
                }
                (false, Err(error)) => Err(*error),
            };
            match result {
                Ok((version, Some(error))) => publish(&version, "failed", error),
                Ok((version, None)) => {
                    publish(
                        &version,
                        if version.is_empty() {
                            "uninstalled"
                        } else {
                            "installed"
                        },
                        "",
                    );
                }
                Err(error) => {
                    let reported = installed_version().or(current).unwrap_or_default();
                    publish(&reported, "failed", error);
                    retry_at = Instant::now() + RETRY_DELAY;
                }
            }
        }
        let guard = OFFER.0.lock().unwrap();
        drop(OFFER.1.wait_timeout(guard, WORKER_TICK).unwrap());
    }
}

fn sync_existing_key(token: &str) -> Outcome<bool> {
    let Some((path, _directory)) = existing_key_path()? else {
        return Ok(false);
    };
    let status = read_key_status(&path);
    let sid = permitted(token, None).then(desktop_sid).flatten();
    let sync = with_agent_lease_state(|store| {
        match existing_key_matches_lease(status, &store.lease) {
            Ok(true) => Some(
                sync_key_acl(&path, sid.as_deref().filter(|_| key_permitted(store, token))).and_then(
                    |exists| {
                        if exists {
                            ensure_key_path_registered(&path)?;
                        }
                        Ok(exists)
                    },
                ),
            ),
            Ok(false) => None,
            Err(error) => {
                if let Err(error) = sync_key_acl(&path, None) {
                    hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie: could not revoke agent key access: {error}");
                }
                Some(Err(error))
            }
        }
    });
    if let Some(result) = sync {
        return result.map_err(|_| "无法访问云电脑钥匙");
    }
    let removed = remove_file(&path).map_err(|_| "无法收回原钥匙权限");
    if removed.is_err() {
        if let Err(error) = sync_key_acl(&path, None) {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie: could not revoke agent key access: {error}");
        }
    }
    removed?;
    unregister_key_path()?;
    Ok(false)
}

fn package_retry_delay(failures: u32) -> Duration {
    match failures {
        1..=4 => RETRY_DELAY * (1_u32 << (failures - 1)),
        _ => CURRENT_PACKAGE_RETRY_DELAY,
    }
}

fn install_offered(
    offer: &Offer,
    token: &str,
    current: &str,
    skipped: &mut Vec<DeferredOffer>,
    now: impl Fn() -> Instant,
    request: impl FnOnce(&str) -> Outcome<Option<String>>,
) -> (String, Option<&'static str>) {
    let checked_at = now();
    if offer.token != token || version(&offer.package) <= version(current) {
        skipped.retain(|item| item.retry_at > checked_at);
        return (current.to_owned(), None);
    }
    let mut failures = 0;
    if let Some(previous) = skipped
        .iter()
        .find(|item| item.device == token && item.package == offer.package)
    {
        if previous.retry_at > checked_at {
            return (current.to_owned(), previous.error);
        }
        failures = previous.failures;
    }
    skipped.retain(|item| item.retry_at > checked_at);
    let (failures, error) = match request(&offer.package) {
        Ok(Some(installed)) => return (installed, None),
        Ok(None) => (0, None),
        Err(error) => (failures.saturating_add(1), Some(error)),
    };
    skipped.push(DeferredOffer {
        device: token.to_owned(),
        package: offer.package.clone(),
        retry_at: now() + package_retry_delay(failures),
        failures,
        error,
    });
    (current.to_owned(), error)
}

fn maintain(
    offer: &Offer,
    token: &str,
    current: &str,
    key_exists: bool,
    skipped: &mut Vec<DeferredOffer>,
) -> Outcome<(String, Option<&'static str>)> {
    if !permitted(token, None) {
        return Ok((current.to_owned(), None));
    }
    // Package failures have their own retry deadline. Keep servicing the current version
    // without reporting a successful install or delaying key refreshes in the worker.
    let (installed, install_error) = install_offered(offer, token, current, skipped, Instant::now, |package| {
        install(token, current, package)
    });
    if !installed.is_empty() && permitted(token, None) {
        let fetch_key = {
            let mut pending = OFFER.0.lock().unwrap();
            pending.token == token
                && !pending.key_waiting_for_heartbeat
                && (std::mem::take(&mut pending.refresh) || !key_exists || installed != current)
        };
        if fetch_key {
            let result = provision_key(token);
            if result != Ok(true) {
                let mut pending = OFFER.0.lock().unwrap();
                if pending.token == token && !pending.uninstall {
                    pending.refresh = true;
                    pending.key_waiting_for_heartbeat = result == Ok(false);
                }
            }
            result?;
        }
    }
    Ok((installed, install_error))
}

#[derive(Deserialize)]
struct Package {
    kind: String,
    arch: String,
    version: String,
    build: u64,
    url: String,
    size: u64,
    sha256: String,
}

fn verify_package(
    value: &Value,
    key: &sign::PublicKey,
    arch: &str,
    current: &str,
) -> Outcome<Package> {
    let data = verified_update_data(value, key).map_err(|_| "无法确认安装包来源")?;
    let package: Package = serde_json::from_str(&data).map_err(|_| "安装包信息无效")?;
    if package.kind != "agent-cloud" || package.arch != arch {
        return Err("安装包不适用于这台云电脑");
    }
    if !valid_host_update_url(&package.url) {
        return Err("安装包下载地址无效");
    }
    if version(&package.version) <= version(current)
        || package.build == 0
        || package.size == 0
        || package.size > 2 * 1024 * 1024 * 1024
        || package.sha256.len() != 64
        || !package.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("安装包信息无效");
    }
    Ok(package)
}

fn read_json<T: serde::de::DeserializeOwned>(
    response: reqwest::blocking::Response,
) -> ResultType<T> {
    let mut bytes = Vec::new();
    response.take(MAX_JSON + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_JSON {
        bail!("response too large");
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn is_current_package(reply: &Value, current: &str) -> bool {
    !current.is_empty()
        && reply.as_object().is_some_and(|fields| fields.len() == 1)
        && reply["version"].as_str() == Some(current)
}

fn install(token: &str, current: &str, offered: &str) -> Outcome<Option<String>> {
    let arch = match crate::zhidie_arch::machine() {
        "" => crate::zhidie_arch::build_arch(),
        arch => arch,
    };
    let response = agent_device_post(
        "agent/host-package",
        &json!({"arch": arch, "current": current}),
        token,
    )
    .map_err(|_| "无法获取安装包，请重试")?;
    match response.status().as_u16() {
        200 => {}
        403 => return Err("当前云电脑未获安装授权"),
        409 => return Err("安装包尚未发布，请稍后重试"),
        _ => return Err("无法获取安装包，请重试"),
    }
    let reply: Value = read_json(response).map_err(|_| "安装包信息无效")?;
    if is_current_package(&reply, current) {
        return Ok(None);
    }
    let key = public_key(CLIENT_PUBKEY).ok_or("无法确认安装包来源")?;
    let package = verify_package(&reply, &key, arch, current)?;
    let allowed = || permitted(token, Some(offered));
    if !allowed() {
        return Err("安装授权已结束");
    }
    publish(current, "installing", "");

    let (_, install_dir, _, installed_exe) = platform::windows::get_install_info();
    if !Path::new(&installed_exe).is_file() {
        return Err("找不到 ZhidieHost 安装目录");
    }
    let staging = Path::new(&install_dir).join("agent-install");
    let _staging =
        secure_directory(&staging, STAGING_ACL, true).map_err(|_| "无法安全保存安装包")?;
    let directory = staging.join(uuid::Uuid::new_v4().to_string());
    let attempt =
        secure_directory(&directory, STAGING_ACL, true).map_err(|_| "无法安全保存安装包")?;
    let path = directory.join(format!("ZhidieAgentCloud-{}-{arch}.exe", package.version));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(&path)
            .map_err(|_| "无法保存安装包")?;
        let response = strict_http_client()
            .and_then(|client| {
                Ok(client
                    .get(&package.url)
                    .header(reqwest::header::ACCEPT_ENCODING, "identity")
                    .timeout(Duration::from_secs(180))
                    .send()?)
            })
            .map_err(|_| "安装包下载失败，请重试")?;
        if response.status() != reqwest::StatusCode::OK {
            return Err("安装包下载失败，请重试");
        }
        copy_verified(response, &mut file, &package, allowed)?;
        file.sync_all().map_err(|_| "无法保存安装包")?;
        drop(file);
        run_silent(&path, allowed)?;
        let installed = installed_version()?;
        if installed != package.version {
            return Err("安装完成后未找到对应版本");
        }
        Ok(Some(installed))
    })();
    let removed = remove_file(&path);
    drop(attempt);
    if removed.and_then(|()| fs::remove_dir(&directory)).is_err() {
        hbb_common::throttled_log!(
            Duration::from_secs(60),
            warn,
            "zhidie: could not remove agent installer"
        );
    }
    result
}

fn copy_verified(
    mut source: impl Read,
    mut target: impl Write,
    package: &Package,
    allowed: impl Fn() -> bool,
) -> Outcome<()> {
    let mut digest = Sha256::new();
    let mut size = 0;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        if !allowed() {
            return Err("安装授权已结束");
        }
        let count = source
            .read(&mut buffer)
            .map_err(|_| "安装包下载失败，请重试")?;
        if count == 0 {
            break;
        }
        size += count as u64;
        if size > package.size {
            return Err("下载的安装包大小不符，请重试");
        }
        target
            .write_all(&buffer[..count])
            .map_err(|_| "无法保存安装包")?;
        digest.update(&buffer[..count]);
    }
    if size != package.size {
        return Err("下载的安装包大小不符，请重试");
    }
    if !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(&package.sha256) {
        return Err("下载的安装包已损坏，请重试");
    }
    Ok(())
}

/// The installer runs silently, so its exit code is the only clue to the step that failed
/// (the installer's README lists them). The page and the platform show it with the message.
fn installer_failure(code: Option<i32>) -> &'static str {
    match code {
        Some(1) => "安装程序返回失败（代码 1）",
        Some(2) => "安装程序返回失败（代码 2）",
        Some(3) => "安装程序返回失败（代码 3）",
        Some(4) => "安装程序返回失败（代码 4）",
        Some(5) => "安装程序返回失败（代码 5）",
        Some(6) => "安装程序返回失败（代码 6）",
        Some(7) => "安装程序返回失败（代码 7）",
        Some(8) => "安装程序返回失败（代码 8）",
        Some(9) => "安装程序返回失败（代码 9）",
        _ => "安装程序返回失败",
    }
}

fn run_silent(path: &Path, allowed: impl Fn() -> bool) -> Outcome<()> {
    if !allowed() {
        return Err("安装授权已结束");
    }
    let mut child = Command::new(path)
        .arg("/S")
        .creation_flags(winapi::um::winbase::CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "无法启动安装程序")?;
    let deadline = Instant::now() + INSTALL_TIMEOUT;
    let error = loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                hbb_common::log::warn!("zhidie agent: installer exited with {:?}", status.code());
                return Err(installer_failure(status.code()));
            }
            Ok(None) if !allowed() => break "安装授权已结束",
            Ok(None) if Instant::now() >= deadline => break "安装程序运行超时",
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(_) => break "无法读取安装程序结果",
        }
    };
    if child.kill().is_err() && child.try_wait().ok().flatten().is_none() {
        return Err("安装程序超时且无法停止");
    }
    child.wait().map_err(|_| "无法确认安装程序已退出")?;
    Err(error)
}

fn key_directory() -> Outcome<PathBuf> {
    let exe = std::env::current_exe().map_err(|_| "找不到 ZhidieHost 安装目录")?;
    Ok(exe
        .parent()
        .ok_or("找不到 ZhidieHost 安装目录")?
        .join("agent"))
}

fn existing_key_path() -> Outcome<Option<(PathBuf, File)>> {
    let directory = key_directory()?;
    match secure_directory(&directory, KEY_DIR_ACL, false) {
        Ok(file) => Ok(Some((directory.join(KEY_FILE), file))),
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(_) => Err("无法访问云电脑钥匙"),
    }
}

fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0)
        .share_mode(3)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

fn secure_directory(path: &Path, sddl: &str, create: bool) -> ResultType<File> {
    if create {
        let sddl_wide: Vec<_> = sddl.encode_utf16().chain(Some(0)).collect();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        let _descriptor = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl_wide.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )?;
            Owned::new(HLOCAL(descriptor.0))
        };
        let path_wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        match unsafe { CreateDirectoryW(PCWSTR(path_wide.as_ptr()), Some(&attributes)) } {
            Ok(()) => {}
            Err(error)
                if error.code() == windows::core::HRESULT::from_win32(ERROR_ALREADY_EXISTS.0) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let file = open_directory(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        bail!("invalid protected directory");
    }
    private_acl_by_sddl(&file, sddl, false, true)?;
    Ok(file)
}

fn desktop_sid() -> Option<String> {
    let session = platform::get_current_session_id(platform::is_share_rdp());
    (session != u32::MAX)
        .then(|| desktop_sid_for_session(session).ok())
        .flatten()
}

fn key_acl(sid: Option<&str>) -> String {
    let mut sddl = "D:P(A;;FA;;;SY)(A;;FA;;;BA)".to_owned();
    if let Some(sid) = sid.filter(|sid| *sid != SYSTEM_SID && *sid != ADMINS_SID) {
        sddl.push_str(&format!("(A;;FR;;;{sid})"));
    }
    sddl
}

fn sync_key_acl(path: &Path, sid: Option<&str>) -> ResultType<bool> {
    let file = match OpenOptions::new()
        .access_mode(READ_CONTROL.0 | WRITE_DAC.0 | FILE_READ_ATTRIBUTES.0)
        .share_mode(3)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        bail!("invalid key file");
    }
    let sddl = key_acl(sid);
    if private_acl_by_sddl(&file, &sddl, false, true).is_err() {
        private_acl_by_sddl(&file, &sddl, true, true)?;
    }
    Ok(true)
}

#[derive(Default, Deserialize)]
struct KeyStatus {
    version: u64,
    lease: String,
}

fn read_key_status(path: &Path) -> ResultType<KeyStatus> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(KeyStatus::default()),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        bail!("invalid key file");
    }
    let mut bytes = Vec::new();
    file.take(MAX_JSON + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_JSON {
        bail!("key file too large");
    }
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Deserialize)]
struct DeviceKey {
    key: String,
    version: u64,
    lease: String,
}

fn key_matches_lease(digest: Option<&str>, lease: &str) -> bool {
    !lease.is_empty() && digest == Some(&format!("{:x}", Sha256::digest(lease.as_bytes()))[..16])
}

fn existing_key_matches_lease(status: ResultType<KeyStatus>, lease: &str) -> ResultType<bool> {
    status.map(|key| key_matches_lease(Some(&key.lease), lease))
}

impl DeviceKey {
    fn validate(&self) -> Outcome<()> {
        if !self.key.starts_with("zhidie_dev_")
            || self.key.len() <= "zhidie_dev_".len()
            || self.version == 0
            || self.lease.len() != 16
            || !self.lease.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err("云电脑钥匙信息无效");
        }
        Ok(())
    }

    fn matches_lease(&self, lease: &str) -> bool {
        key_matches_lease(Some(&self.lease), lease)
    }
}

fn provision_key(token: &str) -> Outcome<bool> {
    if !permitted(token, None) {
        return Err("云电脑授权已结束");
    }
    let response = agent_device_post("agent/device-key", &json!({}), token)
        .map_err(|_| "无法领取云电脑钥匙，请重试")?;
    if response.status() != reqwest::StatusCode::OK {
        return Err("平台未发放云电脑钥匙，请重试");
    }
    let key: DeviceKey = read_json(response).map_err(|_| "云电脑钥匙信息无效")?;
    key.validate()?;
    let matches_lease = |lease: &str| key.matches_lease(lease);
    if with_agent_privacy_lease(matches_lease, |_| ()).is_none() {
        return Ok(false);
    }
    let directory = key_directory()?;
    let _directory =
        secure_directory(&directory, KEY_DIR_ACL, true).map_err(|_| "无法安全保存云电脑钥匙")?;
    let data = json!({"device": Config::get_id(), "key": key.key, "version": key.version, "lease": key.lease});
    let temporary = directory.join(format!("{}.tmp", uuid::Uuid::new_v4()));
    let sid = desktop_sid();
    let Some(result) = with_agent_privacy_lease(matches_lease, |store| -> ResultType<()> {
        if !key_permitted(store, token) {
            return Err(anyhow!("device lease ended"));
        }
        let mut file = create_key_file(&temporary)?;
        serde_json::to_writer(&mut file, &data)?;
        file.sync_all()?;
        private_acl_by_sddl(&file, &key_acl(sid.as_deref()), true, true)?;
        drop(file);
        if !key_permitted(store, token) {
            return Err(anyhow!("device lease ended"));
        }
        let path = directory.join(KEY_FILE);
        fs::rename(&temporary, &path)?;
        register_key_path(&path)?;
        Ok(())
    }) else {
        return Ok(false);
    };
    if result.is_err() && remove_file(&temporary).is_err() {
        hbb_common::throttled_log!(
            Duration::from_secs(60),
            warn,
            "zhidie: could not remove temporary agent key"
        );
    }
    result.map(|()| true).map_err(|_| "无法安全保存云电脑钥匙")
}

fn create_key_file(path: &Path) -> ResultType<File> {
    use std::os::windows::io::FromRawHandle;

    let path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            windows::core::w!("O:SYD:P(A;;FA;;;SY)(A;;FA;;;BA)"),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let _descriptor = Owned::new(HLOCAL(descriptor.0));
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let handle = CreateFileW(
            PCWSTR(path.as_ptr()),
            GENERIC_WRITE.0 | READ_CONTROL.0 | WRITE_DAC.0,
            FILE_SHARE_MODE(0),
            Some(&attributes),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )?;
        let file = File::from_raw_handle(handle.0);
        private_acl_by_sddl(&file, &key_acl(None), true, true)?;
        Ok(file)
    }
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn remove_cloud(current: &str, token: &str, lease: &str) -> Outcome<String> {
    let uninstaller = Path::new(UNINSTALLER);
    let key = existing_key_path();
    let key_path = match &key {
        Ok(path) => Ok(path.as_ref().map(|(path, _)| path.as_path())),
        Err(error) => Err(*error),
    };
    let can_remove = |store: &PrivacyStore| {
        store.lease == lease
            && Config::get_option(OPT_TOKEN) == token
            && OFFER.0.lock().unwrap().should_uninstall(token, lease, store.agent_lease_ended(token))
    };
    let allowed = || with_agent_lease_state(can_remove);
    let result = remove_installation(
        uninstaller,
        current,
        || {
            with_agent_lease_state(|current| {
                if can_remove(current) {
                    remove_key(key_path, unregister_key_path)
                } else {
                    Ok(())
                }
            })
        },
        |path| run_silent(path, allowed),
    );
    if !allowed() {
        return Ok(current.to_owned());
    }
    result?;
    let installed = installed_version()?;
    if !installed.is_empty() {
        return Err("卸载后仍找到已安装版本");
    }
    Ok(installed)
}

fn remove_installation(
    uninstaller: &Path,
    current: &str,
    remove_key: impl FnOnce() -> Outcome<()>,
    run: impl FnOnce(&Path) -> Outcome<()>,
) -> Outcome<()> {
    let key_result = remove_key();
    let result = uninstall(uninstaller, current, run);
    key_result.and(result)
}

fn remove_key(key: Outcome<Option<&Path>>, unregister: impl FnOnce() -> Outcome<()>) -> Outcome<()> {
    key.and_then(|path| {
        path.map_or(Ok(()), |path| {
            remove_file(path).map_err(|_| "无法删除云电脑钥匙")
        })
    })
    .and_then(|()| unregister())
}

fn uninstall(path: &Path, current: &str, run: impl FnOnce(&Path) -> Outcome<()>) -> Outcome<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.is_file()
                && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 =>
        {
            run(path).map_err(|_| "卸载程序执行失败，请重试")
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound && current.is_empty() => Ok(()),
        _ => Err("找不到可用的卸载程序"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::sodiumoxide::{self, base64};

    #[test]
    fn zhidie_agent_rejects_an_untrusted_directory_without_changing_its_acl() {
        let path = std::env::temp_dir().join(format!("zhidie-agent-dir-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        let sid = platform::windows::current_process_user_sid_string().unwrap();
        let file = OpenOptions::new()
            .access_mode(READ_CONTROL.0 | WRITE_DAC.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(&path)
            .unwrap();
        let loose = format!("D:P(A;OICI;FA;;;{sid})(A;;FR;;;AU)");
        private_acl_by_sddl(&file, &loose, true, false).unwrap();
        assert!(secure_directory(&path, KEY_DIR_ACL, true).is_err());
        private_acl_by_sddl(&file, &loose, false, false).unwrap();
        drop(file);
        fs::remove_dir(path).unwrap();
    }

    #[test]
    fn zhidie_agent_retries_an_offer_after_one_hour() {
        let token = "device";
        let current = "1.0.0";
        let mut offer = Offer::default();
        let mut skipped = Vec::new();
        let mut requests = Vec::new();
        let start = Instant::now();
        for (seconds, package, installed) in [
            (0, "1.1.0", current),
            (1, "1.2.0", current),
            (3599, "1.1.0", current),
            (3600, "1.1.0", "1.1.0"),
        ] {
            offer.apply(token, &json!({"agent_package": package}));
            let (version, error) = install_offered(
                &offer,
                token,
                current,
                &mut skipped,
                || start + Duration::from_secs(seconds),
                |offered| {
                    requests.push(offered.to_owned());
                    let reply = json!({"version": installed});
                    Ok((!is_current_package(&reply, current)).then(|| installed.to_owned()))
                },
            );
            assert_eq!(error, None);
            assert_eq!(version, installed);
        }
        assert_eq!(requests, ["1.1.0", "1.2.0", "1.1.0"]);
    }

    #[test]
    fn zhidie_agent_backs_off_failed_packages_by_version() {
        let mut offer = Offer::default();
        offer.apply("device", &json!({"agent_package": "1.1.0"}));
        let mut skipped = Vec::new();
        let mut attempts = Vec::new();
        let start = Instant::now();
        for seconds in [0, 29, 30, 89, 90, 209, 210, 449, 450, 4049, 4050] {
            let result = install_offered(
                &offer,
                "device",
                "1.0.0",
                &mut skipped,
                || start + Duration::from_secs(seconds),
                |_| {
                    attempts.push(seconds);
                    Err("安装失败")
                },
            );
            assert_eq!(result, ("1.0.0".to_owned(), Some("安装失败")));
        }
        assert_eq!(attempts, [0, 30, 90, 210, 450, 4050]);
        offer.apply("device", &json!({"agent_package": "1.2.0"}));
        assert_eq!(
            install_offered(
                &offer,
                "device",
                "1.0.0",
                &mut skipped,
                || start + Duration::from_secs(4051),
                |version| Ok(Some(version.to_owned())),
            ),
            ("1.2.0".to_owned(), None)
        );
    }

    #[test]
    fn zhidie_agent_checks_the_platform_lease_digest_for_first_issue_and_refresh() {
        let lease = "0123456789abcdef0123456789abcdef";
        for (key, version) in [("zhidie_dev_first", 1), ("zhidie_dev_refresh", 2)] {
            let issued: DeviceKey = serde_json::from_value(json!({
                "key": key, "version": version, "lease": "3eb1bd439947eb76",
            }))
            .unwrap();
            assert_eq!(issued.validate(), Ok(()));
            assert!(issued.matches_lease(lease));
            assert!(!issued.matches_lease("fedcba9876543210fedcba9876543210"));
            assert!(!issued.matches_lease(""));
        }
    }

    #[test]
    fn zhidie_agent_reports_key_status_from_disk() {
        let path =
            std::env::temp_dir().join(format!("zhidie-agent-status-{}", uuid::Uuid::new_v4()));
        let missing = read_key_status(&path).unwrap();
        assert_eq!((missing.version, missing.lease.as_str()), (0, ""));
        fs::write(
            &path,
            br#"{"device":"fixture","key":"zhidie_dev_fixture","version":7,"lease":"3eb1bd439947eb76"}"#,
        )
        .unwrap();
        let present = read_key_status(&path);
        fs::remove_file(&path).unwrap();
        let present = present.unwrap();
        assert_eq!(
            (present.version, present.lease.as_str()),
            (7, "3eb1bd439947eb76")
        );
        let removed = read_key_status(&path).unwrap();
        assert_eq!((removed.version, removed.lease.as_str()), (0, ""));
    }

    #[test]
    fn zhidie_agent_rejects_existing_keys_from_other_leases() {
        let lease = "0123456789abcdef0123456789abcdef";
        assert!(key_matches_lease(Some("3eb1bd439947eb76"), lease));
        assert!(!key_matches_lease(Some("3eb1bd439947eb76"), "other-lease"));
        assert!(!key_matches_lease(None, lease));
        assert!(!key_matches_lease(Some(""), ""));
    }

    #[test]
    fn zhidie_agent_distinguishes_key_read_errors_from_lease_mismatches() {
        let lease = "0123456789abcdef0123456789abcdef";
        let key = || KeyStatus {
            version: 7,
            lease: "3eb1bd439947eb76".into(),
        };
        assert!(existing_key_matches_lease(Ok(key()), lease).unwrap());
        assert!(!existing_key_matches_lease(Ok(key()), "other-lease").unwrap());
        assert!(!existing_key_matches_lease(Ok(KeyStatus::default()), lease).unwrap());
        let unavailable = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(existing_key_matches_lease(Err(unavailable.into()), lease).is_err());
    }

    #[test]
    fn zhidie_agent_requires_signature_kind_arch_url_and_verified_download() {
        sodiumoxide::init().unwrap();
        let (public, secret) = sign::gen_keypair();
        let contents = b"installer";
        let package = json!({
            "kind":"agent-cloud", "arch":"x64", "version":"1.10.0", "build":10,
            "url":"https://dl.fancr.top/zhidie/agent/installer.exe",
            "size": contents.len(), "sha256": format!("{:x}", Sha256::digest(contents)),
        });
        let signed = |value: &Value| {
            let data = value.to_string();
            let signature = sign::sign_detached(data.as_bytes(), &secret);
            json!({"data": data, "sig": base64::encode(signature.as_ref(), base64::Variant::Original)})
        };
        let attempt = |envelope: &Value| {
            let offer = verify_package(envelope, &public, "x64", "1.9.0")?;
            copy_verified(&contents[..], io::sink(), &offer, || true)
        };
        assert!(attempt(&signed(&package)).is_ok());
        let mut tampered = signed(&package);
        let mut changed = package.clone();
        changed["build"] = json!(11);
        tampered["data"] = json!(changed.to_string());
        assert!(attempt(&tampered).is_err());
        for (field, bad) in [
            ("kind", json!("host")),
            ("arch", json!("arm64")),
            ("url", json!("https://dl.fancr.top:443/installer.exe")),
            ("sha256", json!("0".repeat(64))),
            ("size", json!(1)),
            ("version", json!("1.9.0")),
        ] {
            let mut value = package.clone();
            value[field] = bad;
            assert!(attempt(&signed(&value)).is_err(), "{field}");
        }
    }

    #[test]
    fn zhidie_agent_key_acl_round_trip_replaces_the_previous_desktop_grant() {
        let path = std::env::temp_dir().join(format!("zhidie-agent-key-{}", uuid::Uuid::new_v4()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_WRITE.0 | READ_CONTROL.0 | WRITE_DAC.0)
            .open(&path)
            .unwrap();
        let first = key_acl(Some("S-1-5-11"));
        let second = key_acl(Some("S-1-5-32-545"));
        let system = key_acl(Some(SYSTEM_SID));
        let result = (|| -> ResultType<()> {
            private_acl_by_sddl(&file, &first, true, false)?;
            private_acl_by_sddl(&file, &second, true, false)?;
            assert!(private_acl_by_sddl(&file, &first, false, false).is_err());
            private_acl_by_sddl(&file, &system, true, false)?;
            assert_eq!(system.matches(";;;SY)").count(), 1);
            Ok(())
        })();
        let current = platform::windows::current_process_user_sid_string().unwrap();
        private_acl_by_sddl(&file, &format!("D:P(A;;FA;;;{current})"), true, false).unwrap();
        drop(file);
        fs::remove_file(path).unwrap();
        result.unwrap();
    }

    #[test]
    fn zhidie_agent_debug_end_uninstalls_and_unregisters_key() {
        use crate::zhidie_managed::AgentLease;

        let mut store = PrivacyStore::default();
        store.lease = "lease".into();
        let mut offer = Offer::default();
        let mut installed = true;
        let mut registered = true;
        for (response, keep) in [
            (json!({"privacy_lease":"lease", "lease_left":0, "agent_debug":true}), true),
            (json!({"privacy_lease":"lease", "lease_left":0}), false),
        ] {
            store.update_agent_debug("device", &response);
            offer.apply("device", &response);
            let ended = store.agent_lease("device", "N", None, 0.0) == AgentLease::Ended;
            if offer.should_uninstall("device", &store.lease, ended) {
                remove_installation(
                    &std::env::current_exe().unwrap(),
                    "1.0.0",
                    || remove_key(Ok(None), || { registered = false; Ok(()) }),
                    |_| { installed = false; Ok(()) },
                ).unwrap();
            }
            assert_eq!((installed, registered), (keep, keep));
        }
    }

    #[test]
    fn zhidie_agent_uninstall_only_runs_the_uninstaller_and_removes_the_key() {
        let root =
            std::env::temp_dir().join(format!("zhidie-agent-uninstall-{}", uuid::Uuid::new_v4()));
        let program = root.join("ZhidieAgentCloud");
        fs::create_dir_all(&program).unwrap();
        let uninstaller = program.join("uninstall.exe");
        let key = root.join(KEY_FILE);
        let user_data = root.join("customer-data");
        for path in [&uninstaller, &key, &user_data] {
            fs::write(path, b"fixture").unwrap();
        }
        let mut offer = Offer::default();
        offer.apply("fixture-token", &json!({"privacy_lease": "old", "agent_uninstall": true}));
        assert!(offer.should_uninstall("fixture-token", "old", false));
        assert!(!offer.should_uninstall("fixture-token", "new", false));
        offer.apply("fixture-token", &json!({"privacy_lease": "new"}));
        assert!(!offer.should_uninstall("fixture-token", "new", false));
        let mut unregistered = false;
        remove_installation(
            &uninstaller,
            "1.0.0",
            || remove_key(Ok(Some(&key)), || {
                assert!(!key.exists());
                unregistered = true;
                Ok(())
            }),
            |path| {
                assert_eq!(path, uninstaller);
                fs::remove_dir_all(&program).unwrap();
                Ok(())
            },
        )
        .unwrap();
        assert!(unregistered);
        assert!(!program.exists());
        assert!(!key.exists());
        assert_eq!(fs::read(&user_data).unwrap(), b"fixture");
        fs::remove_dir_all(root).unwrap();
    }
}
