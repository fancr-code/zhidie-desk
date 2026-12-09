use crate::{
    platform,
    zhidie_jobs::{desktop_sid_for_session, private_acl_by_sddl},
    zhidie_managed::{
        agent_device_post, agent_lease_active, agent_lease_ended, privacy_lease_matches,
        strict_http_client, valid_host_update_url, verified_update_data, wake_agent_heartbeat,
        with_agent_privacy_lease, OPT_TOKEN,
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
    os::windows::{
        ffi::OsStrExt, fs::MetadataExt, fs::OpenOptionsExt, io::AsRawHandle, process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    sync::{Condvar, Mutex, Once},
    time::{Duration, Instant},
};
use windows::{
    core::{Owned, PCWSTR},
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GENERIC_WRITE, HANDLE, HLOCAL},
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
                SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
            },
            EqualSid, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
            DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{
            CreateDirectoryW, CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, FILE_SHARE_MODE, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
        },
    },
};
use winreg::{
    enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY},
    RegKey,
};

const DATA: &str = r"C:\ProgramData\Zhidie";
const UNINSTALLER: &str = r"C:\Program Files\ZhidieAgentCloud\uninstall.exe";
const VERSION_REGISTRY: &str = r"SOFTWARE\Zhidie\AgentCloud";
const KEY_FILE: &str = "device-key.json";
const KEY_DIR_ACL: &str = "O:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x20;;;AU)";
const STAGING_ACL: &str = "O:SYD:P(A;OICI;FA;;;SY)";
const SYSTEM_SID: &str = "S-1-5-18";
const ADMINS_SID: &str = "S-1-5-32-544";
const WORKER_TICK: Duration = Duration::from_secs(3);
const RETRY_DELAY: Duration = Duration::from_secs(30);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_JSON: u64 = 64 * 1024;
type Outcome<T> = Result<T, &'static str>;

#[derive(Clone, Default)]
struct Offer {
    token: String,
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

    fn should_uninstall(&self, token: &str, lease_ended: bool) -> bool {
        lease_ended || (self.token == token && self.uninstall)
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
    let report = REPORT.lock().unwrap();
    body["agent_version"] = json!(report.version);
    body["agent_install"] = json!({"state": report.state, "error": report.error});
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
        .open_subkey_with_flags(VERSION_REGISTRY, KEY_READ | KEY_WOW64_64KEY);
    match registry.and_then(|key| key.get_value::<String, _>("Version")) {
        Ok(value) if version(&value).is_some() => Ok(value),
        Ok(_) => Err("已安装版本信息无效"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(_) => Err("无法读取已安装版本"),
    }
}

fn permitted(token: &str, package: Option<&str>) -> bool {
    agent_lease_active(token) && {
        let offer = OFFER.0.lock().unwrap();
        offer.token == token && !offer.uninstall && package.map_or(true, |v| offer.package == v)
    }
}

fn worker() {
    let mut retry_at = Instant::now();
    let mut removing = false;
    let mut skipped = None;
    loop {
        let offer = OFFER.0.lock().unwrap().clone();
        let token = Config::get_option(OPT_TOKEN);
        let remove = offer.should_uninstall(&token, agent_lease_ended(&token));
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
                (true, _) => remove_cloud(current.as_deref().unwrap_or_default()),
                (false, Ok(current)) => {
                    key.and_then(|exists| maintain(&offer, &token, current, exists, &mut skipped))
                }
                (false, Err(error)) => Err(*error),
            };
            match result {
                Ok(version) => {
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
    let directories = key_directories(false).map_err(|_| "无法访问云电脑钥匙")?;
    if directories.len() != 2 {
        return Ok(false);
    }
    let path = Path::new(DATA).join("agent").join(KEY_FILE);
    let sid = permitted(token, None).then(desktop_sid).flatten();
    match sync_key_acl(&path, sid.as_deref()) {
        Ok(exists) => Ok(exists),
        Err(_) => {
            // A key whose access cannot be verified must not remain available.
            remove_file(&path).map_err(|_| "无法收回原钥匙权限")?;
            Ok(false)
        }
    }
}

fn install_offered(
    offer: &Offer,
    token: &str,
    current: &str,
    skipped: &mut Option<(String, String)>,
    request: impl FnOnce(&str) -> Outcome<Option<String>>,
) -> Outcome<String> {
    if offer.token != token
        || version(&offer.package) <= version(current)
        || skipped
            .as_ref()
            .is_some_and(|(device, package)| device == token && package == &offer.package)
    {
        return Ok(current.to_owned());
    }
    if let Some(installed) = request(&offer.package)? {
        return Ok(installed);
    }
    *skipped = Some((token.to_owned(), offer.package.clone()));
    Ok(current.to_owned())
}

fn maintain(
    offer: &Offer,
    token: &str,
    current: &str,
    key_exists: bool,
    skipped: &mut Option<(String, String)>,
) -> Outcome<String> {
    if !permitted(token, None) {
        return Ok(current.to_owned());
    }
    let installed = install_offered(offer, token, current, skipped, |package| {
        install(token, current, package)
    })?;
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
    Ok(installed)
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
            Ok(Some(_)) => return Err("安装程序返回失败"),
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

fn key_directories(create: bool) -> ResultType<Vec<File>> {
    let data = Path::new(DATA);
    let agent = data.join("agent");
    let mut pins = Vec::new();
    for path in [data, agent.as_path()] {
        match secure_directory(path, KEY_DIR_ACL, create) {
            Ok(file) => pins.push(file),
            Err(error)
                if !create
                    && error
                        .downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(pins)
            }
            Err(error) => return Err(error),
        }
    }
    Ok(pins)
}

fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0 | WRITE_DAC.0 | WRITE_OWNER.0)
        .share_mode(1)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

fn check_directory(file: &File) -> ResultType<()> {
    let metadata = file.metadata()?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        bail!("invalid protected directory");
    }
    Ok(())
}

fn set_owner_and_dacl(file: &File, descriptor: PSECURITY_DESCRIPTOR) -> ResultType<()> {
    let mut present = Default::default();
    let mut defaulted = Default::default();
    let mut dacl = std::ptr::null_mut();
    let mut owner = PSID::default();
    unsafe {
        GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)?;
        GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted)?;
        if !present.as_bool() || dacl.is_null() || owner.0.is_null() {
            bail!("incomplete private security descriptor");
        }
        SetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION
                | DACL_SECURITY_INFORMATION
                | PROTECTED_DACL_SECURITY_INFORMATION,
            Some(owner),
            None,
            Some(dacl),
            None,
        )
        .ok()?;
    }
    Ok(())
}

fn verify_directory_acl(file: &File, sddl: &str, desired: PSECURITY_DESCRIPTOR) -> ResultType<()> {
    let mut owner = PSID::default();
    let mut expected = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        GetSecurityDescriptorOwner(desired, &mut expected, &mut Default::default())?;
        GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut descriptor),
        )
        .ok()?;
        let _descriptor = Owned::new(HLOCAL(descriptor.0));
        if owner.0.is_null() || expected.0.is_null() || EqualSid(owner, expected).is_err() {
            bail!("private directory owner verification failed");
        }
    }
    private_acl_by_sddl(file, sddl, false, false)
}

fn secure_directory(path: &Path, sddl: &str, create: bool) -> ResultType<File> {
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
    let mut created = false;
    if create {
        let path_wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        match unsafe { CreateDirectoryW(PCWSTR(path_wide.as_ptr()), Some(&attributes)) } {
            Ok(()) => created = true,
            Err(error)
                if error.code() == windows::core::HRESULT::from_win32(ERROR_ALREADY_EXISTS.0) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let file = match open_directory(path) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            use platform::windows::EnabledPrivilege;
            // A pre-created directory can deny even SYSTEM the handle rights needed for repair.
            let _backup = EnabledPrivilege::enable("SeBackupPrivilege")?;
            let _restore = EnabledPrivilege::enable("SeRestorePrivilege")?;
            let file = open_directory(path)?;
            check_directory(&file)?;
            set_owner_and_dacl(&file, descriptor)?;
            file
        }
        result => {
            let file = result?;
            check_directory(&file)?;
            if !created && verify_directory_acl(&file, sddl, descriptor).is_ok() {
                return Ok(file);
            }
            set_owner_and_dacl(&file, descriptor)?;
            file
        }
    };
    verify_directory_acl(&file, sddl, descriptor)?;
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

#[derive(Deserialize)]
struct DeviceKey {
    key: String,
    version: u64,
    lease: String,
}

impl DeviceKey {
    fn matches_lease(&self, matches: impl FnOnce(&str) -> bool) -> Outcome<bool> {
        if !self.key.starts_with("zhidie_dev_")
            || self.key.len() <= "zhidie_dev_".len()
            || self.version == 0
            || self.lease.len() != 16
            || !self.lease.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err("云电脑钥匙信息无效");
        }
        Ok(matches(&self.lease))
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
    if !key.matches_lease(privacy_lease_matches)? {
        return Ok(false);
    }
    let _directories = key_directories(true).map_err(|_| "无法安全保存云电脑钥匙")?;
    let data = json!({"device": Config::get_id(), "key": key.key, "version": key.version, "lease": key.lease});
    let directory = Path::new(DATA).join("agent");
    let temporary = directory.join(format!("{}.tmp", uuid::Uuid::new_v4()));
    let sid = desktop_sid();
    let Some(result) = with_agent_privacy_lease(&key.lease, || -> ResultType<()> {
        if !permitted(token, None) {
            return Err(anyhow!("device lease ended"));
        }
        let mut file = create_key_file(&temporary)?;
        serde_json::to_writer(&mut file, &data)?;
        file.sync_all()?;
        private_acl_by_sddl(&file, &key_acl(sid.as_deref()), true, true)?;
        drop(file);
        if !permitted(token, None) {
            return Err(anyhow!("device lease ended"));
        }
        fs::rename(&temporary, directory.join(KEY_FILE))?;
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
            GENERIC_WRITE.0 | READ_CONTROL.0 | WRITE_DAC.0 | WRITE_OWNER.0,
            FILE_SHARE_MODE(0),
            Some(&attributes),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )?;
        let file = File::from_raw_handle(handle.0);
        set_owner_and_dacl(&file, descriptor)?;
        private_acl_by_sddl(&file, &key_acl(None), false, true)?;
        Ok(file)
    }
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn remove_cloud(current: &str) -> Outcome<String> {
    let uninstaller = Path::new(UNINSTALLER);
    let key = Path::new(DATA).join("agent").join(KEY_FILE);
    let directories = key_directories(false);
    let key_path = match directories {
        Ok(ref pins) if pins.len() == 2 => Ok(Some(key.as_path())),
        Ok(_) => Ok(None),
        Err(_) => Err("无法访问云电脑钥匙"),
    };
    remove_installation(uninstaller, key_path, current, |path| {
        run_silent(path, || true)
    })?;
    let installed = installed_version()?;
    if !installed.is_empty() {
        return Err("卸载后仍找到已安装版本");
    }
    Ok(installed)
}

fn remove_installation(
    uninstaller: &Path,
    key: Outcome<Option<&Path>>,
    current: &str,
    run: impl FnOnce(&Path) -> Outcome<()>,
) -> Outcome<()> {
    let key_result = key.and_then(|path| {
        path.map_or(Ok(()), |path| {
            remove_file(path).map_err(|_| "无法删除云电脑钥匙")
        })
    });
    let result = uninstall(uninstaller, current, run);
    key_result.and(result)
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
    fn zhidie_agent_repairs_a_precreated_directory_acl_and_protects_new_directories() {
        let root = std::env::temp_dir().join(format!("zhidie-agent-dir-{}", uuid::Uuid::new_v4()));
        let sid = platform::windows::current_process_user_sid_string().unwrap();
        let sddl = format!("O:{sid}D:P(A;OICI;FA;;;{sid})");
        fs::create_dir(&root).unwrap();
        let existing = root.join("existing");
        let fresh = root.join("fresh");
        fs::create_dir(&existing).unwrap();
        let file = open_directory(&existing).unwrap();
        let loose = format!("D:P(A;OICI;FA;;;{sid})(A;;FR;;;AU)");
        private_acl_by_sddl(&file, &loose, true, false).unwrap();
        drop(file);
        for path in [&existing, &fresh] {
            let file = secure_directory(path, &sddl, true).unwrap();
            private_acl_by_sddl(&file, &sddl, false, sid == SYSTEM_SID).unwrap();
            assert!(private_acl_by_sddl(&file, &loose, false, false).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn zhidie_agent_requests_a_current_package_only_once_per_offer() {
        let token = "device";
        let current = "1.0.0";
        let mut offer = Offer::default();
        let mut skipped = None;
        let mut requests = Vec::new();
        for package in ["1.1.0", "1.1.0", "1.2.0"] {
            offer.apply(token, &json!({"agent_package": package}));
            let version = install_offered(&offer, token, current, &mut skipped, |offered| {
                requests.push(offered.to_owned());
                assert!(is_current_package(&json!({"version": current}), current));
                Ok(None)
            })
            .unwrap();
            assert_eq!(version, current);
        }
        assert_eq!(requests, ["1.1.0", "1.2.0"]);
    }

    #[test]
    fn zhidie_agent_rejects_a_key_from_a_different_or_unknown_privacy_lease() {
        let key = DeviceKey {
            key: "zhidie_dev_fixture".to_owned(),
            version: 1,
            lease: "0123456789abcdef".to_owned(),
        };
        for (known, expected) in [
            ("", false),
            ("fe1234567890abcd", false),
            (key.lease.as_str(), true),
        ] {
            assert_eq!(key.matches_lease(|lease| lease == known), Ok(expected));
        }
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
        offer.apply("fixture-token", &json!({"agent_uninstall": true}));
        assert!(offer.should_uninstall("fixture-token", false));
        remove_installation(&uninstaller, Ok(Some(&key)), "1.0.0", |path| {
            assert_eq!(path, uninstaller);
            fs::remove_dir_all(&program).unwrap();
            Ok(())
        })
        .unwrap();
        assert!(!program.exists());
        assert!(!key.exists());
        assert_eq!(fs::read(&user_data).unwrap(), b"fixture");
        fs::remove_dir_all(root).unwrap();
    }
}
