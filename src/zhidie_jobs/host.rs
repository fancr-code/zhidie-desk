use super::*;
use crate::{
    zhidie_cleanup::{serialized_bytes, FileStamp, CLEANUP_TOO_MANY, MAX_CLEANUP_SNAPSHOT},
    zhidie_ssh::{valid_ssh_alias, valid_ssh_target, SshTarget, SSH_PROJECTS},
};
use std::{
    fs::{self, OpenOptions}, io::{Read, Write}, os::windows::process::CommandExt,
    path::{Path, PathBuf}, process::{Command, Output, Stdio},
};

#[path = "../zhidie_ssh/host.rs"]
mod ssh;
#[path = "legacy_cleanup.rs"]
mod legacy_cleanup;
#[path = "locations.rs"]
mod locations;
#[cfg(test)]
#[path = "scope_tests.rs"]
mod scope_tests;
use legacy_cleanup::{cleanup_legacy_plan, privacy_bridge, run_legacy_plan};

const NO_WINDOW: u32 = 0x08000000;
const LOGIN_FIRST: &str = "请先登录云电脑桌面后再操作";
static WORK: Mutex<Work> = Mutex::new(Work { busy: false, guarded: false, last: String::new(), result: None });
static OFFER: Mutex<String> = Mutex::new(String::new());
static CURRENT_WRITER: Mutex<Option<fs::File>> = Mutex::new(None);
static PERMIT_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LOCAL_CLEANUP: OnceLock<Mutex<serde_json::Value>> = OnceLock::new();
static CLEANUP_SCAN: Mutex<Option<(String, Instant, serde_json::Value)>> = Mutex::new(None);
static SSH_SCAN: Mutex<Option<(String, Instant, serde_json::Value)>> = Mutex::new(None);
const CLEANUP_CONFIRM_TTL: Duration = Duration::from_secs(600);
const CLEANUP_FENCE: &str = "update-cleanup";

thread_local! {
    static COMMAND_TASK: std::cell::Cell<&'static str> = const { std::cell::Cell::new("host-maintenance") };
}

struct CommandTask(&'static str);

impl CommandTask {
    fn enter(task: &'static str) -> Self {
        Self(COMMAND_TASK.with(|current| current.replace(task)))
    }

    fn job(action: &str) -> Self {
        let task = crate::zhidie_ssh::ACTIONS.into_iter().chain(PRIVACY_ACTIONS).chain(CLEANUP_ACTIONS)
            .find(|&task| task == action).unwrap_or("unknown");
        Self::enter(task)
    }
}

impl Drop for CommandTask {
    fn drop(&mut self) { COMMAND_TASK.with(|current| current.set(self.0)); }
}

fn open_cleanup_fence(path: &Path, updating: bool) -> std::io::Result<fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    let file = OpenOptions::new().read(true).write(updating).create(updating)
        .share_mode(if updating { 0 } else { 1 })
        .custom_flags(0x00200000).open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid cleanup fence"));
    }
    crate::zhidie_managed::check_host_installer_exit()?;
    Ok(file)
}

pub(super) fn fence_cleanup_for_update() -> std::result::Result<fs::File, &'static str> {
    try_fence_cleanup_for_update()?.ok_or("正在清理本机数据，请完成清理后再更新")
}

pub(super) fn try_fence_cleanup_for_update() -> std::result::Result<Option<fs::File>, &'static str> {
    let _task = CommandTask::enter("host-update");
    const UNAVAILABLE: &str = "无法核验本机清理状态，请稍后重试";
    let directory = directory().map_err(|_| UNAVAILABLE)?;
    if !directory.exists() {
        secure_directory(Instant::now() + Duration::from_secs(30)).map_err(|_| UNAVAILABLE)?;
    }
    try_open_update_fence(&directory.join(CLEANUP_FENCE)).map_err(|_| UNAVAILABLE)
}

fn try_open_update_fence(path: &Path) -> std::io::Result<Option<fs::File>> {
    match open_cleanup_fence(path, true) {
        Ok(fence) => Ok(Some(fence)),
        Err(error) if error.raw_os_error() == Some(winapi::shared::winerror::ERROR_SHARING_VIOLATION as i32) => Ok(None),
        Err(error) => Err(error),
    }
}

fn still_offered(job: &str) -> bool {
    *OFFER.lock().unwrap() == job
}

fn can_continue_cleanup(job: &str) -> bool {
    still_offered(job) && PERMIT_READY.load(std::sync::atomic::Ordering::SeqCst)
}

struct Work {
    busy: bool,
    guarded: bool,
    last: String,
    result: Option<serde_json::Value>,
}

#[derive(serde::Deserialize)]
struct Job {
    job: String,
    action: String,
    #[serde(default)]
    pk: String,
    #[serde(default)]
    ip: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    user_deadline_ms: u64,
    /// ssh-* only (ssh-add-target carries all of them).
    #[serde(default)]
    ssh_alias: String,
    #[serde(default)]
    ssh_name: String,
    #[serde(default)]
    ssh_host: String,
    #[serde(default)]
    ssh_port: u16,
    #[serde(default)]
    ssh_user: String,
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default)]
    files: Option<Vec<usize>>,
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    privacy_sid: String,
    #[serde(default)]
    cleanup_sid: String,
    #[serde(default)]
    privacy_session: Option<u32>,
    #[serde(default)]
    privacy_lease: String,
    #[serde(default)]
    privacy_guard: String,
    #[serde(default)]
    scan_id: String,
    #[serde(default)]
    cleanup_manifest: serde_json::Value,
}

impl Job {
    fn ssh_target(&self) -> SshTarget {
        SshTarget { name: self.ssh_name.clone(), host: self.ssh_host.clone(), port: self.ssh_port, user: self.ssh_user.clone() }
    }
}

fn bound() -> bool {
    hbb_common::config::is_incoming_only() && crate::platform::is_installed()
        && crate::zhidie_managed::device_bound()
}

// Under the installed ZhidieHost directory (Program Files): unlike ProgramData, a non-admin
// cannot pre-create it there and keep ownership of it. SYSTEM and the desktop task process
// both resolve it from the installed executable.
fn directory() -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(|_| "找不到 ZhidieHost 安装目录".to_owned())?;
    // Keep the existing directory for the update fence and durable cleanup receipts.
    Ok(exe.parent().ok_or_else(|| "找不到 ZhidieHost 安装目录".to_owned())?.join("t3"))
}
fn local_lan_ip() -> Result<String> {
    let mut command = Command::new("powershell.exe");
    command.args(["-NoProfile", "-NonInteractive", "-Command", r#"
$ErrorActionPreference='Stop'
Get-NetIPAddress -InterfaceAlias 'ZhidieLAN' -AddressFamily IPv4 -ErrorAction Stop |
Where-Object { $_.IPAddress -like '100.88.*' } | Select-Object -First 1 -ExpandProperty IPAddress
"#]);
    let output = checked_step("读取虚拟局域网地址", command, Instant::now() + Duration::from_secs(15))?;
    let ip = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !zhidie_lan_ip(&ip) { return Err("本机没有知迭局域网 IPv4 地址".to_owned()); }
    Ok(ip)
}

fn zhidie_lan_ip(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>().map_or(false, |ip| ip.octets()[..2] == [100, 88])
}

fn inside_profile(profile: &Path, home: &Path) -> bool {
    !home.components().any(|part| matches!(part, std::path::Component::ParentDir | std::path::Component::CurDir))
        && windows_path(&home.to_string_lossy()).starts_with(&(windows_path(&profile.to_string_lossy()).trim_end_matches('\\').to_owned() + "\\"))
}

fn windows_path(value: &str) -> String {
    let value = value.replace('/', "\\");
    value.strip_prefix(r"\\?\").unwrap_or(&value).to_lowercase()
}

fn read_windows_path(mut read: impl FnMut(&mut [u16]) -> u32) -> Option<String> {
    let mut short = [0u16; 260];
    let mut length = read(&mut short) as usize;
    let mut long;
    let buffer = if length >= short.len() {
        // Both APIs include the terminator only when returning the required capacity.
        if length > 32768 { return None; }
        long = vec![0u16; length.max(short.len() + 1)];
        length = read(&mut long) as usize;
        &long[..]
    } else {
        &short[..]
    };
    (length > 0 && length < buffer.len()).then(|| windows_path(&String::from_utf16_lossy(&buffer[..length])))
}

// GetFinalPathNameByHandleW reports long names; a profile or TEMP path may hold 8.3 short names.
#[cfg(windows)]
fn long_windows_path(path: &std::path::Path) -> String {
    use std::os::windows::ffi::OsStrExt;
    use windows::{core::PCWSTR, Win32::Storage::FileSystem::GetLongPathNameW};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    read_windows_path(|buffer| unsafe { GetLongPathNameW(PCWSTR(wide.as_ptr()), Some(buffer)) })
        .unwrap_or_else(|| windows_path(&path.to_string_lossy()))
}

fn is_reparse(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    fs::symlink_metadata(path).map_or(false, |metadata| metadata.file_attributes() & 0x400 != 0)
}

/// Denying delete sharing pins every existing ancestor against junction/rename swaps.
fn pin_directories(path: &Path) -> Result<Vec<fs::File>> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    if !path.is_absolute() || path.components().any(|part| matches!(part,
        std::path::Component::ParentDir | std::path::Component::CurDir)) {
        return Err("配置路径无效".to_owned());
    }
    let mut pins = Vec::new();
    for directory in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let file = match OpenOptions::new().access_mode(0x80).share_mode(3)
            .custom_flags(0x02000000 | 0x00200000).open(directory) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err("无法核验配置父链".to_owned()),
        };
        let metadata = file.metadata().map_err(|_| "无法核验配置父链".to_owned())?;
        if !metadata.is_dir() || metadata.file_attributes() & 0x400 != 0 {
            return Err("配置父链含重解析点或非目录，已拒绝操作".to_owned());
        }
        pins.push(file);
    }
    Ok(pins)
}

fn open_plain_config(path: &Path, write: bool) -> Result<Option<fs::File>> {
    use std::os::windows::{fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle};
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{GetFinalPathNameByHandleW,
        GETFINALPATHNAMEBYHANDLE_FLAGS}};
    let file = match OpenOptions::new().read(true).write(write).share_mode(3)
        .custom_flags(0x00200000).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("无法打开配置文件".to_owned()),
    };
    let metadata = file.metadata().map_err(|_| "无法检查配置文件".to_owned())?;
    if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 {
        return Err("配置文件是重解析点或非普通文件，已拒绝操作".to_owned());
    }
    let actual = read_windows_path(|buffer| unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()),
        buffer, GETFINALPATHNAMEBYHANDLE_FLAGS(0)) });
    if actual.map_or(true, |actual| actual != long_windows_path(path)) {
        return Err("配置文件实际路径不符，已拒绝操作".to_owned());
    }
    Ok(Some(file))
}

fn read_plain_config(path: &Path) -> Result<Option<String>> {
    let Some(mut file) = open_plain_config(path, false)? else { return Ok(None); };
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(|_| "无法读取配置文件".to_owned())?;
    Ok(Some(text))
}

/// SYSTEM only: the work directory, refusing links and resetting owner and ACL every time.
fn secure_directory(deadline: Instant) -> Result<PathBuf> {
    let directory = directory()?;
    let parent = directory.parent().ok_or_else(|| "找不到 ZhidieHost 安装目录".to_owned())?;
    if is_reparse(parent) || is_reparse(&directory) { return Err("目录无效".to_owned()); }
    fs::create_dir_all(&directory).map_err(|_| "无法创建目录".to_owned())?;
    if is_reparse(&directory) { return Err("目录无效".to_owned()); }
    let mut owner = Command::new("icacls.exe");
    owner.arg(&directory).args(["/setowner", "*S-1-5-18", "/T", "/Q"]);
    checked_step("设置任务目录所有者", owner, deadline.min(Instant::now() + Duration::from_secs(30)))?;
    let mut acl = Command::new("icacls.exe");
    acl.arg(&directory).args(["/inheritance:r", "/grant:r", "*S-1-5-18:(OI)(CI)(F)",
        "*S-1-5-32-544:(OI)(CI)(F)", "*S-1-5-32-545:(OI)(CI)(RX)"]);
    checked_step("设置任务目录权限", acl, deadline.min(Instant::now() + Duration::from_secs(30)))?;
    Ok(directory)
}

fn valid(job: &Job) -> bool {
    if matches!(job.action.as_str(), "cleanup-open" | "cleanup-one" | "privacy-ssh-clear") {
        let [key] = job.keys.as_slice() else { return false; };
        if !valid_job_name(&job.job) || !valid_job_name(&job.privacy_lease) { return false; }
        if job.action == "cleanup-open" {
            return open_key(key, false) && job.files.is_none();
        }
        if !job.confirm || !valid_job_name(&job.scan_id) { return false; }
        if job.action == "cleanup-one" {
            return MANUAL_KEYS.contains(&key.as_str()) && job.files.is_none();
        }
        return key == "ssh_keys" && job.files.as_ref().is_some_and(|ids| selected_files(ids, 4096))
            && base64::decode(&job.pk, base64::Variant::Original).is_ok_and(|key| key.len() == 32);
    }
    if CLEANUP_ACTIONS.contains(&job.action.as_str()) {
        return job.files.is_none() && valid_job_name(&job.job) && valid_job_name(&job.privacy_lease) && cleanup_keys(&job.keys, false);
    }
    if PRIVACY_ACTIONS.contains(&job.action.as_str()) {
        return job.files.is_none() && valid_job_name(&job.job) && (valid_job_name(&job.privacy_lease) || job.privacy_guard == job.job)
            && (job.action != "privacy-clear" || privacy_keys(&job.keys))
            && base64::decode(&job.pk, base64::Variant::Original).map_or(false, |key| key.len() == 32);
    }
    valid_job_name(&job.job)
        && crate::zhidie_ssh::ACTIONS.contains(&job.action.as_str())
        && valid_ssh_alias(&job.ssh_alias)
        && (job.action != "ssh-add-target" || valid_ssh_target(&job.ssh_alias, &job.ssh_target()))
        && base64::decode(&job.pk, base64::Variant::Original).map_or(false, |key| key.len() == 32)
}

fn invalidate_offer() {
    PERMIT_READY.store(false, std::sync::atomic::Ordering::SeqCst);
    OFFER.lock().unwrap().clear();
}

fn offered_job<'a>(lease: &str, response: &'a serde_json::Value) -> &'a str {
    let value = &response["t3"];
    value["job"].as_str()
        .filter(|job| valid_job_name(lease) && value["privacy_lease"] == lease && valid_job_name(job)
            && response["revoked"] != true
            && response["lease_left"].as_f64().map_or(true, |left| left == -1.0 || left > 0.0)
            && value["action"].as_str().map_or(false, supported_action))
        .unwrap_or_default()
}

fn same_permit(permit: &serde_json::Value, offer: &serde_json::Value) -> bool {
    permit["job"] == offer["job"] && permit["lease"] == offer["privacy_lease"]
        && permit["action"] == offer["action"] && permit["keys"] == offer["keys"]
        && (!matches!(offer["action"].as_str(), Some("cleanup-one" | "privacy-ssh-clear"))
            || permit["files"] == offer["files"] && permit["confirm"] == offer["confirm"]
                && permit["scan_id"] == offer["scan_id"])
}

pub(super) fn privacy_update(lease: &str, response: &serde_json::Value) -> Result<()> {
    let _task = CommandTask::enter("privacy-permit");
    if !bound() || !crate::platform::is_root() { invalidate_offer(); return Ok(()); }
    refresh_permit(lease, response, || {
        if crate::zhidie_managed::privacy_lease_matches(lease) { current_permit().ok() } else { None }
    }, |offered| write_privacy_permit(lease, response, offered))
}

fn refresh_permit(lease: &str, response: &serde_json::Value,
    current: impl FnOnce() -> Option<serde_json::Value>, write: impl FnOnce(&str) -> Result<()>) -> Result<()> {
    let offered = offered_job(lease, response);
    // A busy cleanup skips offer() on this heartbeat, so its live permit must survive renewal.
    if offered.is_empty() || !still_offered(offered)
        || !current().is_some_and(|permit| same_permit(&permit, &response["t3"])) {
        invalidate_offer();
    }
    if let Err(error) = write(offered) {
        invalidate_offer();
        return Err(error);
    }
    PERMIT_READY.store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

fn write_privacy_permit(lease: &str, response: &serde_json::Value, offered: &str) -> Result<()> {
    let value = &response["t3"];
    let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
    let left = response["lease_left"].as_f64().unwrap_or(0.0);
    // The local cleanup page can be used on a recycled machine without an active lease.
    let until = now.saturating_add(if left > 0.0 { ((left * 1000.0) as u64).min(90_000) } else { 90_000 });
    let state = serde_json::json!({"job":offered,"lease":lease,"sid":desktop_sid()?,
        "session":privacy_desktop_session()?,"keys":value["keys"],"action":value["action"],
        "files":value["files"],"confirm":value["confirm"],"scan_id":value["scan_id"],
        "cleanup_epoch":response["cleanup_epoch"],
        "until":until,"boot_ms":now,"written_ms":privacy_now_ms()});
    let directory = secure_directory(Instant::now() + Duration::from_secs(60))?;
    let path = directory.join("privacy-current");
    let fence = directory.join(CLEANUP_FENCE);
    if !fence.exists() {
        match OpenOptions::new().write(true).create_new(true).open(fence) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => hbb_common::throttled_log!(Duration::from_secs(60), warn,
                "zhidie: unable to create cleanup fence: {error}"),
        }
    }
    let mut writer = CURRENT_WRITER.lock().unwrap();
    if writer.is_none() {
        use std::os::windows::fs::OpenOptionsExt;
        *writer = Some(OpenOptions::new().read(true).write(true).create(true).share_mode(1)
            .custom_flags(0x00200000).open(&path).map_err(|_| "无法打开清理许可".to_owned())?);
    }
    if let Some(file) = writer.as_mut() {
        use std::io::{Seek, SeekFrom};
        let bytes = state.to_string();
        file.seek(SeekFrom::Start(0)).and_then(|_| file.write_all(bytes.as_bytes()))
            .and_then(|_| file.set_len(bytes.len() as u64)).and_then(|_| file.sync_all())
            .map_err(|_| "无法保存清理许可".to_owned())?;
    }
    Ok(())
}

fn read_permit(mut read: impl FnMut() -> Result<String>) -> Result<serde_json::Value> {
    // A shorter renewal can be observed between write_all and set_len. Never retry a parsed denial.
    if let Ok(value) = serde_json::from_str(&read()?) { return Ok(value); }
    std::thread::sleep(Duration::from_millis(5));
    serde_json::from_str(&read()?).map_err(|_| "清理许可无效".to_owned())
}

fn current_permit() -> Result<serde_json::Value> {
    let path = directory()?.join("privacy-current");
    let value = read_permit(|| read_plain_config(&path)?
        .ok_or_else(|| "未取得清理许可，请稍后重试".to_owned()))?;
    let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
    if now < value["boot_ms"].as_u64().unwrap_or(u64::MAX) || now >= value["until"].as_u64().unwrap_or(0)
        || privacy_now_ms() < value["written_ms"].as_u64().unwrap_or(u64::MAX)
        || value["sid"] != desktop_sid()? || !valid_job_name(value["lease"].as_str().unwrap_or_default()) {
        return Err("清理许可已失效，请重新扫描".to_owned());
    }
    Ok(value)
}

pub(super) fn privacy_idle_job() -> String {
    for slot in [&CLEANUP_SCAN, &SSH_SCAN] {
        let mut scan = slot.lock().unwrap();
        if scan.as_ref().is_some_and(|(_, at, _)| at.elapsed() >= CLEANUP_CONFIRM_TTL) {
            *scan = None;
        }
    }
    let work = WORK.lock().unwrap();
    if work.busy { String::new() } else { work.last.clone() }
}

pub(super) fn cleanup_in_progress() -> bool {
    let work = WORK.lock().unwrap();
    work.busy && work.guarded
}

fn privacy_check(job: &Job) -> Result<()> {
    user_timeout(job.user_deadline_ms, unsafe { windows::Win32::System::SystemInformation::GetTickCount64() })?;
    if clearing(&job.action) {
        require_cleanup_sid(&job.cleanup_sid, &staff_cleanup_sid()?)?;
    }
    let state = current_permit()?;
    if job.privacy_guard != job.job || state["job"] != job.job || state["lease"] != job.privacy_lease
        || state["sid"] != job.privacy_sid || state["session"].as_u64() != job.privacy_session.map(u64::from)
        || state["action"] != job.action
        || (CLEANUP_ACTIONS.contains(&job.action.as_str()) || clearing(&job.action))
            && state["keys"] != serde_json::json!(job.keys) {
        return Err("清理任务与当前桌面或租约不符".to_owned());
    }
    if matches!(job.action.as_str(), "cleanup-one" | "privacy-ssh-clear")
        && (state["files"] != serde_json::json!(job.files) || state["confirm"] != true || state["scan_id"] != job.scan_id) {
        return Err("确认的清理项目已变化，请重新扫描".to_owned());
    }
    Ok(())
}
pub(super) fn offer(value: &serde_json::Value) {
    if !crate::platform::is_root() { return; }
    if !PERMIT_READY.load(std::sync::atomic::Ordering::SeqCst) { return; }
    *OFFER.lock().unwrap() = value["job"].as_str().unwrap_or_default().to_owned();
    if !bound() { return; }
    if Config::get_option("zhidie-lease-active") != "Y" { return; }
    let Ok(job) = serde_json::from_value::<Job>(value.clone()) else { return; };
    if PRIVACY_ACTIONS.contains(&job.action.as_str()) && !valid_job_name(&job.privacy_lease) { return; }
    if !valid(&job) { return; }
    let name = job.job.clone();
    let mut work = WORK.lock().unwrap();
    if work.busy { return; }
    let cached = if work.last == name { work.result.clone() } else { None };
    if work.last == name && cached.is_none() { return; }
    let guarded = clearing(&job.action);
    let cleanup_fence = if guarded {
        let Ok(directory) = directory() else { return; };
        let Ok(fence) = open_cleanup_fence(&directory.join(CLEANUP_FENCE), false) else { return; };
        Some(fence)
    } else {
        None
    };
    work.last = name.clone();
    work.result = None;
    work.busy = true;
    work.guarded = guarded;
    let token = Config::get_option("zhidie-device-token");
    // Reserve 30 s to report and 30 s of margin, including time already spent queued.
    let deadline = host_deadline(Instant::now(), value.get("expires_in").map(|left| left.as_u64().unwrap_or(0)));
    if std::thread::Builder::new().name("zhidie-host-job".to_owned()).spawn(move || {
        let _task = CommandTask::job(&job.action);
        let _cleanup_fence = cleanup_fence;
        let mut result = cached.unwrap_or_else(|| {
            let operation = || execute(&job, &token, deadline);
            let result = if guarded_action(&job.action) {
                execution_directory().and_then(|dir| execution_once(&dir.join(&name), operation))
            } else { operation() };
            result.unwrap_or_else(|error| serde_json::json!({"state":"failed","step":"","msg":error}))
        });
        result["job"] = serde_json::json!(name);
        if (result.get("sealed").is_some() || result.get("locations").is_some()) && !still_offered(&name) {
            // Never hand a sealed result to a job the platform no longer offers.
            result = serde_json::json!({"job": name, "state": "failed", "step": "", "msg": "任务已失效"});
        }
        result["privacy_lease"] = serde_json::json!(job.privacy_lease);
        let reported = report(&token, result.clone());
        let mut work = WORK.lock().unwrap();
        work.busy = false;
        // Credential details remain sealed if the report needs retrying.
        work.result = if reported.is_err() { Some(result) } else { None };
    }).is_err() {
        work.busy = false;
        work.last.clear();
        hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie jobs: worker unavailable");
    }
}

fn private_file_acl(file: &fs::File) -> Result<()> {
    crate::platform::windows::current_process_user_sid_string()
        .and_then(|sid| private_file_acl_for_sid(file, &sid))
        .map_err(|_| "无法设置或核验私有文件 ACL，已终止作业".to_owned())
}

fn private_file_acl_for_sid(file: &fs::File, sid: &str) -> hbb_common::ResultType<()> {
    // Windows merges duplicate SYSTEM ACEs, so a SYSTEM caller needs only one.
    let sddl = if sid == "S-1-5-18" {
        "D:P(A;;FA;;;SY)".to_owned()
    } else {
        format!("D:P(A;;FA;;;{sid})(A;;FA;;;SY)")
    };
    private_acl_by_sddl(file, &sddl, true, false)
}

pub(crate) fn private_acl_by_sddl(
    file: &fs::File, sddl: &str, set: bool, system_owner: bool,
) -> hbb_common::ResultType<()> {
    use hbb_common::anyhow::anyhow;
    use std::os::windows::io::AsRawHandle;
    use windows::{core::{Owned, PCWSTR}, Win32::{
        Foundation::{HANDLE, HLOCAL},
        Security::{Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT},
            EqualSid, GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
            IsWellKnownSid, WinLocalSystemSid,
            DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
            PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED},
    }};
    let declared_owner = sddl.starts_with("O:");
    let sddl: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
    let mut desired = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1, &mut desired, None)?;
        let _desired = Owned::new(HLOCAL(desired.0));
        let mut present = Default::default();
        let mut defaulted = Default::default();
        let mut expected = std::ptr::null_mut();
        GetSecurityDescriptorDacl(desired, &mut present, &mut expected, &mut defaulted)?;
        if !present.as_bool() || expected.is_null() { return Err(anyhow!("missing private DACL")); }
        let handle = HANDLE(file.as_raw_handle());
        if set {
            SetSecurityInfo(handle, SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                None, None, Some(expected), None).ok()?;
        }
        let mut actual = std::ptr::null_mut();
        let mut owner = PSID::default();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        let check_owner = system_owner || declared_owner;
        let info = if check_owner { DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION }
            else { DACL_SECURITY_INFORMATION };
        GetSecurityInfo(handle, SE_FILE_OBJECT, info,
            if check_owner { Some(&mut owner) } else { None },
            None, Some(&mut actual), None, Some(&mut descriptor)).ok()?;
        let _descriptor = Owned::new(HLOCAL(descriptor.0));
        let mut control = 0;
        let mut revision = 0;
        GetSecurityDescriptorControl(descriptor, &mut control, &mut revision)?;
        if (check_owner && owner.is_invalid())
            || (system_owner && !IsWellKnownSid(owner, WinLocalSystemSid).as_bool()) {
            return Err(anyhow!("private owner SID verification failed"));
        }
        if declared_owner {
            let mut expected_owner = PSID::default();
            GetSecurityDescriptorOwner(desired, &mut expected_owner, &mut defaulted)?;
            if expected_owner.is_invalid() || EqualSid(owner, expected_owner).is_err() {
                return Err(anyhow!("private owner SID verification failed"));
            }
        }
        if actual.is_null() || control & SE_DACL_PROTECTED.0 == 0
            || std::slice::from_raw_parts(actual as *const u8, (*actual).AclSize as usize)
                != std::slice::from_raw_parts(expected as *const u8, (*expected).AclSize as usize) {
            return Err(anyhow!("private DACL verification failed"));
        }
    }
    Ok(())
}

fn execution_directory() -> Result<PathBuf> {
    use std::os::windows::fs::OpenOptionsExt;
    let path = secure_directory(Instant::now() + Duration::from_secs(60))?.join("execution");
    let _pins = pin_directories(&path)?;
    fs::create_dir_all(&path).map_err(|_| "无法创建清理记录目录".to_owned())?;
    let handle = OpenOptions::new().access_mode(0x00060000).share_mode(3)
        .custom_flags(0x02000000 | 0x00200000).open(&path).map_err(|_| "无法打开清理记录目录".to_owned())?;
    private_file_acl(&handle)?;
    Ok(path)
}

fn execution_once(path: &Path, operation: impl FnOnce() -> Result<serde_json::Value>) -> Result<serde_json::Value> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::io::{Seek, SeekFrom};
    let _pins = pin_directories(path.parent().ok_or_else(|| "清理记录路径无效".to_owned())?)?;
    let mut file = match OpenOptions::new().read(true).write(true).create_new(true).share_mode(0)
        .access_mode(0xc0060000).custom_flags(0x00200000).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Ok(read_plain_config(path)?.and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .filter(|v| matches!(v["state"].as_str(), Some("done" | "failed")))
                .unwrap_or_else(|| serde_json::json!({"state":"failed","msg":"上次清理未确认完成，请重新扫描并确认"})));
        }
        Err(_) => return Err("无法创建清理执行记录".to_owned()),
    };
    private_file_acl(&file)?;
    file.write_all(b"{\"state\":\"started\"}").and_then(|_| file.sync_all())
        .map_err(|_| "无法保存清理执行记录".to_owned())?;
    let result = operation().unwrap_or_else(|error| serde_json::json!({"state":"failed","msg":error}));
    let bytes = result.to_string();
    file.seek(SeekFrom::Start(0)).and_then(|_| file.write_all(bytes.as_bytes()))
        .and_then(|_| file.set_len(bytes.len() as u64)).and_then(|_| file.sync_all())
        .map_err(|_| "无法保存清理结果".to_owned())?;
    Ok(result)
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
    if left.is_zero() { return Err("任务超时".to_owned()); }
    Ok(left)
}

fn step(job: &Job, token: &str, label: &str, deadline: Instant) -> Result<()> {
    remaining(deadline - Duration::from_secs(30))?;
    report(token, serde_json::json!({"job": job.job, "state": "running", "step": label,
        "privacy_lease":job.privacy_lease,
        "version": "", "ip": job.ip, "port": 3773}))
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("无法清理任务文件".to_owned()),
    }
}

fn run(step: &'static str, mut command: Command, deadline: Instant, capture: bool) -> Result<Output> {
    if Instant::now() >= deadline { return Err(command_failure(step, "超时")); }
    let io = || if capture { Stdio::piped() } else { Stdio::null() };
    command.creation_flags(NO_WINDOW).stdin(Stdio::null()).stdout(io()).stderr(io());
    let mut child = command.spawn().map_err(|error|
        command_failure(step, &win32_detail("启动失败", error.raw_os_error())))?;
    let stdout = child.stdout.take().and_then(|s| Reader::start(Box::new(s)));
    let stderr = child.stderr.take().and_then(|s| Reader::start(Box::new(s)));
    if capture && (stdout.is_none() || stderr.is_none()) {
        let stopped = child.kill().and_then(|_| child.wait());
        for reader in [stdout, stderr].into_iter().flatten() { reader.abandon(); }
        let detail = match stopped {
            Ok(_) => "无法启动命令输出读取线程".to_owned(),
            Err(error) => win32_detail("读取线程不可用且无法回收进程", error.raw_os_error()),
        };
        return Err(command_failure(step, &detail));
    }
    let end = deadline.min(Instant::now() + Duration::from_secs(120));
    let status = loop {
        match child.try_wait() {
            Err(error) => break Err(win32_detail("等待失败", error.raw_os_error())),
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() >= end => {
                let detail = match child.kill().and_then(|_| child.wait()) {
                    Ok(_) => "超时".to_owned(),
                    Err(error) => win32_detail("超时且无法回收进程", error.raw_os_error()),
                };
                break Err(detail);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    // The command has exited, so everything it wrote is already in the pipe. Wait a short, fixed
    // time for EOF; if something it started still holds the pipe open, keep what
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
            let detail = match status {
                Err(detail) => detail,
                Ok(status) if !status.success() => format!("退出码 {}", status.code().unwrap_or_default()),
                Ok(_) => error.unwrap_or_else(|| "无法读取命令结果".to_owned()),
            };
            Err(command_failure(step, &detail))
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
    fn start(mut stream: Box<dyn Read + Send>) -> Option<Reader> {
        let shared = std::sync::Arc::new((Mutex::new(ReadState::default()), std::sync::Condvar::new()));
        let state = shared.clone();
        std::thread::Builder::new().spawn(move || {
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
        }).ok()?;
        Some(Reader(shared))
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
        Err(if st.failed { "命令输出无效" } else { "命令输出未结束" }.to_owned())
    }

    fn abandon(self) {
        if let Ok(mut st) = self.0 .0.lock() {
            st.abandoned = true;
            utils::memzero(&mut st.bytes);
            st.bytes = Vec::new();
        }
    }
}

fn command_failure(step: &str, detail: &str) -> String {
    let endpoint = if crate::platform::is_root() { "cloud-system" } else { "cloud-desktop" };
    COMMAND_TASK.with(|task| log_command_failure(endpoint, task.get(), step, detail));
    format!("命令失败：{step}（{detail}）")
}

fn checked_step(step: &'static str, command_line: Command, deadline: Instant) -> Result<Output> {
    let mut output = run(step, command_line, deadline, true)?;
    if !output.status.success() {
        utils::memzero(&mut output.stdout);
        utils::memzero(&mut output.stderr);
        return Err(command_failure(step, &format!("退出码 {}", output.status.code().unwrap_or_default())));
    }
    Ok(output)
}
fn desktop_sid() -> Result<String> {
    let session = crate::platform::get_current_process_session_id().ok_or_else(|| LOGIN_FIRST.to_owned())?;
    desktop_sid_for_session(session)
}

pub(crate) fn desktop_sid_for_session(session: u32) -> Result<String> {
    use base::platform::windows::RAIIHandle;
    use winapi::um::{securitybaseapi::GetTokenInformation, winnt::{TokenUser, TOKEN_USER}};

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

const CLEANUP_USER_CHANGED: &str = "Windows 桌面用户已切换，请重新扫描并确认";

fn staff_cleanup_sid() -> Result<String> {
    let session = crate::platform::get_current_process_session_id().ok_or(CLEANUP_USER_CHANGED)?;
    if !crate::platform::get_available_sessions(false).iter().any(|active| active.sid == session) {
        return Err(CLEANUP_USER_CHANGED.to_owned());
    }
    desktop_sid().map_err(|_| CLEANUP_USER_CHANGED.to_owned())
}

fn require_cleanup_sid(scanned: &str, current: &str) -> Result<()> {
    if scanned.is_empty() || scanned != current {
        return Err(CLEANUP_USER_CHANGED.to_owned());
    }
    Ok(())
}

fn create_cleanup_task(path: &Path, sid: &str) -> hbb_common::ResultType<fs::File> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows::{core::{Owned, PCWSTR}, Win32::{
        Foundation::{GENERIC_WRITE, HLOCAL},
        Security::{Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1}, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES},
        Storage::FileSystem::{CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_MODE},
    }};
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let sddl: Vec<u16> = format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{sid})")
        .encode_utf16().chain(Some(0)).collect();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1, &mut descriptor, None)?;
        let _descriptor = Owned::new(HLOCAL(descriptor.0));
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let handle = CreateFileW(PCWSTR(path.as_ptr()), GENERIC_WRITE.0, FILE_SHARE_MODE(0),
            Some(&attributes), CREATE_NEW, FILE_ATTRIBUTE_NORMAL, None)?;
        Ok(fs::File::from_raw_handle(handle.0))
    }
}

fn execute(job: &Job, token: &str, deadline: Instant) -> Result<serde_json::Value> {
    if guarded_action(&job.action) { privacy_check_offer(job)?; }
    let cleanup_sid = if CLEANUP_ACTIONS.contains(&job.action.as_str()) || PRIVACY_ACTIONS.contains(&job.action.as_str()) {
        let current = staff_cleanup_sid()?;
        if clearing(&job.action) {
            require_cleanup_sid(&job.cleanup_sid, &current)?;
        }
        Some(current)
    } else { None };
    remaining(deadline)?;
    let directory = secure_directory(deadline)?;
    let out = directory.join(format!("{}.out", job.job));
    if cleanup_sid.is_none() {
        if let Ok(result) = read_result(&out) {
            remove(&out)?;
            return Ok(result);
        }
    }
    if crate::platform::get_active_username().is_empty() { return Err(LOGIN_FIRST.to_owned()); }
    let sid = match cleanup_sid.as_ref() {
        Some(sid) => sid.clone(),
        None => desktop_sid().map_err(|_| LOGIN_FIRST.to_owned())?,
    };
    let privacy_session = if guarded_action(&job.action) { Some(privacy_desktop_session()?) } else { None };
    let current_ip = if PRIVACY_ACTIONS.contains(&job.action.as_str()) || CLEANUP_ACTIONS.contains(&job.action.as_str()) { String::new() } else { local_lan_ip()? };
    let ip = current_ip.as_str();
    if !bound() || Config::get_option("zhidie-device-token") != token
        || Config::get_option("zhidie-lease-active") != "Y" {
        return Err("设备授权已失效".to_owned());
    }
    let cleanup_run = matches!(job.action.as_str(), "cleanup-run" | "cleanup-one");
    let manifest = if cleanup_run || job.action == "privacy-ssh-clear"
        || job.action == "privacy-clear" && job.keys.iter().any(|key| key == "ssh_keys") {
        let slot = if cleanup_run { &CLEANUP_SCAN } else { &SSH_SCAN };
        let mut scan = slot.lock().unwrap();
        if scan.as_ref().map_or(true, |(id, at, _)| id != &job.scan_id || at.elapsed() >= CLEANUP_CONFIRM_TTL) {
            return Err("本机扫描清单已失效，请重新扫描并确认".to_owned());
        }
        scan.take().map(|(_, _, manifest)| manifest)
    } else { None };
    let path = directory.join(&job.job);
    remove(&path)?;
    let mut file = if manifest.is_some() {
        create_cleanup_task(&path, &sid).map_err(|_| "无法创建私有清理任务".to_owned())?
    } else {
        OpenOptions::new().write(true).create_new(true).open(&path)
            .map_err(|_| "无法创建任务".to_owned())?
    };
    let data = serde_json::json!({"job": job.job, "action": job.action, "pk": job.pk, "ip": ip, "port": 3773,
        "ssh_alias": job.ssh_alias,
        "ssh_name": job.ssh_name, "ssh_host": job.ssh_host, "ssh_port": job.ssh_port, "ssh_user": job.ssh_user,
        "keys": job.keys, "cleanup_sid": job.cleanup_sid,
        "files": job.files, "confirm": job.confirm, "scan_id": job.scan_id,
        "cleanup_manifest": manifest,
        "privacy_guard": job.job, "privacy_lease": job.privacy_lease,
        "privacy_sid": sid, "privacy_session": privacy_session,
        // Boot-relative milliseconds survive the process handoff without a fresh budget or wall-clock skew.
        "user_deadline_ms": unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
            + remaining(deadline - Duration::from_secs(30))?.as_millis() as u64});
    file.write_all(data.to_string().as_bytes()).map_err(|_| "无法写入任务".to_owned())?;
    drop(file);
    // The task file remains read-only to the desktop user.
    fs::write(&out, b"").map_err(|_| "无法创建结果文件".to_owned())?;
    let mut acl = Command::new("icacls.exe");
    acl.arg(&out).args(["/inheritance:r", "/grant:r", "*S-1-5-18:(F)", "*S-1-5-32-544:(F)"])
        .arg(format!("*{sid}:{RESULT_GRANT}"));
    checked_step("设置任务结果文件权限", acl, deadline.min(Instant::now() + Duration::from_secs(30)))?;
    let scanning = matches!(job.action.as_str(), "cleanup-scan" | "privacy-scan");
    let result_limit = if scanning { 3 * MAX_CLEANUP_SNAPSHOT as u64 + 32768 } else { 32768 };
    let mut result = (|| {
        step(job, token, "以桌面用户执行", deadline)?;
        if !still_offered(&job.job) { return Err("任务已失效".to_owned()); }
        remaining(deadline - Duration::from_secs(30))?;
        let child = crate::platform::run_as_user_process(&["--zhidie-device-job", &job.job]).map_err(|error| {
            let code = error.downcast_ref::<std::io::Error>().and_then(std::io::Error::raw_os_error);
            log_command_failure("cloud-system", &job.action, "启动桌面用户任务", &win32_detail("启动失败", code));
            LOGIN_FIRST.to_owned()
        })?;
        loop {
            let privacy_running = guarded_action(&job.action) && child.exit_code().is_none();
            if !privacy_running {
                if let Ok(result) = read_result_limited(&out, result_limit) { return Ok(result); }
            }
            // The child writes its result before it exits; an exit without one would otherwise
            // leave this step waiting out the whole job deadline.
            if let Some(code) = child.exit_code() {
                if let Ok(result) = read_result_limited(&out, result_limit) { return Ok(result); }
                hbb_common::log::warn!("zhidie jobs: desktop user process exited with {code:#x} without a result");
                return Err(format!("桌面用户进程异常退出（{code:#x}）"));
            }
            // A privacy worker must have exited before WORK becomes idle and a new tenant is admitted.
            if privacy_running && Instant::now() < deadline && can_continue_cleanup(&job.job) {
                std::thread::sleep(Duration::from_millis(200)); continue;
            }
            if privacy_running || Instant::now() >= deadline {
                child.terminate().map_err(|_| "无法终止桌面任务".to_owned())?;
                return Err("桌面任务已过期或许可失效".to_owned());
            }
            std::thread::sleep(Duration::from_millis(500).min(remaining(deadline)?));
        }
    })();
    remove(&out)?;
    remove(&path)?;
    if let (Some(sid), Ok(value)) = (cleanup_sid, &mut result) {
        if value["state"] == "done" {
            value["cleanup_sid"] = serde_json::json!(sid);
        }
    }
    if let Ok(value) = &mut result {
        // Only the sealed listing may contain paths. Stamps never leave this machine.
        if let Some(manifest) = value.as_object_mut().and_then(|value| value.remove("cleanup_manifest")) {
            if scanning && value["state"] == "done" {
                let slot = if job.action == "cleanup-scan" { &CLEANUP_SCAN } else { &SSH_SCAN };
                *slot.lock().unwrap() = Some((job.job.clone(), Instant::now(), manifest));
                if job.action == "cleanup-scan" { value["cleanup_snapshot"] = serde_json::json!(true); }
            }
        }
    }
    result
}

fn privacy_check_offer(job: &Job) -> Result<()> {
    let path = directory()?.join("privacy-current");
    let state = read_permit(|| read_plain_config(&path)?
        .ok_or_else(|| "密钥任务租约已失效".to_owned()))?;
    if !crate::zhidie_managed::privacy_lease_matches(&job.privacy_lease) || state["job"] != job.job {
        return Err("密钥任务租约已失效".to_owned());
    }
    Ok(())
}

/// Exactly FILE_GENERIC_WRITE for the desktop user on `<job>.out`: icacls "(W)" lacks READ_CONTROL,
/// so Rust's `write(true)` (GENERIC_WRITE) open was denied and no result was ever written.
const RESULT_GRANT: &str = "(RC,S,WD,AD,WEA,WA)";

fn read_result(path: &Path) -> Result<serde_json::Value> {
    read_result_limited(path, 32768)
}

fn read_result_limited(path: &Path, limit: u64) -> Result<serde_json::Value> {
    let file = fs::File::open(path).map_err(|_| "等待任务执行结果".to_owned())?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).map_err(|_| "无法读取结果".to_owned())?;
    if bytes.len() as u64 > limit { return Err("结果过大".to_owned()); }
    let result: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| "等待任务执行结果".to_owned())?;
    if !matches!(result["state"].as_str(), Some("done" | "failed")) { return Err("结果无效".to_owned()); }
    Ok(result)
}

fn user_timeout(deadline_ms: u64, now_ms: u64) -> Result<Duration> {
    let left = Duration::from_millis(deadline_ms.saturating_sub(now_ms));
    if left.is_zero() { return Err("任务超时".to_owned()); }
    Ok(left.min(Duration::from_secs(810)))
}

fn local_state() -> &'static Mutex<serde_json::Value> {
    LOCAL_CLEANUP.get_or_init(|| Mutex::new(serde_json::json!({"state":"idle","action":"cleanup-scan","finished_ms":0,"items":[],"done":[]})))
}

pub(super) fn local_cleanup_result() -> String {
    let state = local_state().lock().unwrap();
    serde_json::json!({"state":state["state"],"action":state["action"],"finished_ms":state["finished_ms"],
        "scan_id":state["scan_id"],
        "error":state["error"].as_str().unwrap_or(""),
        "items":state["items"],"done":state["done"]}).to_string()
}

pub(super) fn local_cleanup_reserve(request: &serde_json::Value) -> String {
    let result = (|| -> Result<()> {
        if !bound() || !crate::platform::is_root() { return Err("被控端未绑定或服务不可用".to_owned()); }
        // Hold the exclusive handle through the acknowledgement, including after a desktop crash.
        let _finished = if request["finish"] == true {
            match open_cleanup_fence(&directory()?.join(CLEANUP_FENCE), true) {
                Ok(fence) => Some(fence),
                Err(error) if error.raw_os_error() == Some(winapi::shared::winerror::ERROR_SHARING_VIOLATION as i32) => return Ok(()),
                Err(_) => return Err("无法核验本机清理已结束".to_owned()),
            }
        } else { None };
        let token = Config::get_option("zhidie-device-token");
        if request["expected_token"].as_str().is_some_and(|expected| expected != token) {
            return Err("设备绑定已变化".to_owned());
        }
        let body = serde_json::json!({"id":Config::get_id(),"token":token,
            "epoch":request["epoch"],"privacy_lease":request["privacy_lease"],
            "job":request["job"],"finish":request["finish"]});
        let response = crate::zhidie_managed::device_post(endpoint("cleanup-local")?, &body, Duration::from_secs(10))
            .map_err(|_| NETWORK_ERROR.to_owned())?;
        let status = response.status();
        let result: serde_json::Value = response.json().map_err(|_| NETWORK_ERROR.to_owned())?;
        if status.is_success() && result["ok"] == true { Ok(()) }
        else { Err(result["error"].as_str().unwrap_or(NETWORK_ERROR).to_owned()) }
    })();
    result.err().unwrap_or_default()
}

fn local_cleanup_request(permit: &serde_json::Value, job: &str, finish: bool) -> Result<()> {
    let result = crate::ui_interface::zhidie_managed_request(serde_json::json!({"op":"cleanup_local",
        "epoch":permit["cleanup_epoch"],"privacy_lease":permit["lease"],"job":job,"finish":finish}))
        .map_err(|e| e.to_string())?;
    if result.is_empty() { Ok(()) } else { Err(result) }
}

#[cfg(test)]
#[test]
fn zhidie_host_update_and_desktop_cleanup_exclude_each_other() {
    let path = std::env::temp_dir().join(format!("zhidie-cleanup-fence-{}", uuid::Uuid::new_v4()));
    fs::File::create(&path).unwrap();

    let cleanup = open_cleanup_fence(&path, false).unwrap();
    assert!(try_open_update_fence(&path).unwrap().is_none());
    drop(cleanup);

    let update = try_open_update_fence(&path).unwrap().unwrap();
    assert_eq!(open_cleanup_fence(&path, false).unwrap_err().raw_os_error(),
        Some(winapi::shared::winerror::ERROR_SHARING_VIOLATION as i32));
    let installer = update.try_clone().unwrap();
    drop(update);
    assert!(open_cleanup_fence(&path, false).is_err());
    drop(installer);
    assert!(open_cleanup_fence(&path, false).is_ok());
    fs::remove_file(path).unwrap();
}

pub(super) fn local_open(key: &str) -> Result<()> {
    if !hbb_common::config::is_incoming_only() || !open_key(key, true) {
        return Err("不能打开此位置".to_owned());
    }
    let profile = privacy_user_profile(None)?;
    let permit = current_permit()?;
    {
        let state = local_state().lock().unwrap();
        if state["lease"] != permit["lease"] || state["sid"] != permit["sid"]
            || state["cleanup_epoch"] != permit["cleanup_epoch"] || state["state"] == "running" {
            return Err("桌面或租约已变化，请重新扫描".to_owned());
        }
    }
    locations::open(&cleanup_context(&profile)?, key)
}

pub(super) fn local_cleanup_start(keys: Option<Vec<String>>, scan_id: Option<&str>, files: Option<Vec<usize>>) -> String {
    let prepared = (|| -> Result<(PathBuf, serde_json::Value, Vec<String>, serde_json::Value, fs::File)> {
        if !hbb_common::config::is_incoming_only() { return Err("此操作仅支持云电脑被控端".to_owned()); }
        let cleanup_fence = open_cleanup_fence(&directory()?.join(CLEANUP_FENCE), false)
            .map_err(|_| "无法开始清理，被控服务可能正在更新，请稍后重试".to_owned())?;
        // The installer stops the service before it closes the desktop process.
        if !crate::platform::windows::is_self_service_running() {
            return Err("被控服务正在停止或尚未启动，请稍后重试".to_owned());
        }
        let profile = privacy_user_profile(None)?;
        let permit = current_permit()?;
        if permit["job"] != "" { return Err("平台正在处理设备任务，请稍后重试".to_owned()); }
        if permit["cleanup_epoch"].as_str().is_none() { return Err("请更新平台后重新扫描".to_owned()); }
        let selected = keys.clone().unwrap_or_else(|| CLEANUP_KEYS.iter().copied().map(str::to_owned).collect());
        let mut state = local_state().lock().unwrap();
        if state["state"] == "running" { return Err("正在清理，请稍后重试".to_owned()); }
        if keys.is_some() && (state["state"] != "done" || state["action"] != "cleanup-scan"
            || scan_id.is_some_and(|id| state["scan_id"] != id)
            || state["lease"] != permit["lease"] || state["sid"] != permit["sid"]
            || state["cleanup_epoch"] != permit["cleanup_epoch"]
            || privacy_now_ms().checked_sub(state["finished_ms"].as_u64().unwrap_or(0))
                .map_or(true, |age| age >= CLEANUP_CONFIRM_TTL.as_millis() as u64)
            || selected.iter().any(|key| !state["items"].as_array().into_iter().flatten().any(|i|
                i["key"] == key.as_str() && i["skipped"] == false && i["count"].as_u64().unwrap_or(0) > 0))) {
            return Err("扫描已失效，请重新扫描".to_owned());
        }
        let manifest = state["cleanup_manifest"].take();
        *state = serde_json::json!({"state":"running","action":if keys.is_some() {"cleanup-run"} else {"cleanup-scan"},
            "finished_ms":0,"items":[],"done":[],"lease":permit["lease"],"sid":permit["sid"],
            "cleanup_epoch":permit["cleanup_epoch"]});
        Ok((profile, permit, selected, manifest, cleanup_fence))
    })();
    let (profile, permit, selected, manifest, cleanup_fence) = match prepared { Ok(value) => value, Err(error) => return error };
    let clear = keys.is_some();
    if std::thread::Builder::new().name("zhidie-host-cleanup".to_owned()).spawn(move || {
        let started = Instant::now();
        let job = uuid::Uuid::new_v4().simple().to_string();
        let check = || -> Result<()> {
            let current = current_permit()?;
            if current["lease"] != permit["lease"] || current["sid"] != permit["sid"] || current["job"] != ""
                || current["cleanup_epoch"] != permit["cleanup_epoch"]
                || clear && started.elapsed() >= Duration::from_secs(90) {
                return Err("当前桌面或租约已切换，或清理超时".to_owned());
            }
            Ok(())
        };
        let result = if clear {
            let result = local_cleanup_request(&permit, &job, false).and_then(|()| {
                if let [key] = selected.as_slice() {
                    if files.is_some() || MANUAL_KEYS.contains(&key.as_str()) {
                        return cleanup_one(&profile, key, files.as_deref(), &manifest, check);
                    }
                }
                cleanup_user(&profile, &selected, Some(&manifest), check)
            });
            drop(cleanup_fence);
            if local_cleanup_request(&permit, &job, true).is_err() {
                hbb_common::log::warn!("zhidie: cleanup reservation release failed");
            }
            result
        } else {
            let result = cleanup_user(&profile, &selected, None, check);
            drop(cleanup_fence);
            result
        };
        let mut state = local_state().lock().unwrap();
        match result {
            Ok(mut value) => {
                state["state"] = value["state"].take();
                state["items"] = value["items"].take(); state["done"] = value["done"].take();
                state["cleanup_manifest"] = value["cleanup_manifest"].take();
                if !clear { state["scan_id"] = serde_json::json!(job); }
            }
            Err(error) => {
                state["state"] = serde_json::json!("failed");
                state["error"] = serde_json::json!(error);
                state["done"] = serde_json::json!(selected.iter().map(|key|
                    serde_json::json!({"key":key,"removed":0,"failed":1,"note":error})).collect::<Vec<_>>());
            }
        }
        state["finished_ms"] = serde_json::json!(privacy_now_ms());
    }).is_err() {
        local_state().lock().unwrap()["state"] = serde_json::json!("failed");
        return "无法启动清理任务".to_owned();
    }
    String::new()
}

fn cleanup_context(profile: &Path) -> Result<crate::zhidie_cleanup::Ctx> {
    let mut ctx = crate::zhidie_cleanup::ctx_for_current_user()?;
    if windows_path(&ctx.profile.to_string_lossy()) != windows_path(&profile.to_string_lossy()) {
        return Err("当前用户与扫描用户不符".to_owned());
    }
    ctx.protected.extend([profile.join("zhidie-local"), profile.join(SSH_PROJECTS)]);
    Ok(ctx)
}

fn cleanup_one(profile: &Path, key: &str, files: Option<&[usize]>, manifest: &serde_json::Value,
    check: impl Fn() -> Result<()>) -> Result<serde_json::Value> {
    use crate::zhidie_cleanup::Plan;
    check()?;
    let _pins = pin_directories(profile)?;
    let entry = manifest.as_array().into_iter().flatten().find(|p| p["item"]["key"] == key)
        .filter(|p| p["item"]["skipped"] == false && p["item"]["count"].as_u64().unwrap_or(0) > 0)
        .ok_or_else(|| "未找到本次确认的项目，请重新扫描".to_owned())?;
    let done = match files {
        Some(ids) if key == "ssh_keys" => {
            let plan: Plan = serde::Deserialize::deserialize(entry).map_err(|_| "私钥清单无效，请重新扫描")?;
            selected_ssh_done(profile, &plan.files, ids, check)?
        }
        None if MANUAL_KEYS.contains(&key) => {
            let snapshot = serde::Deserialize::deserialize(entry).map_err(|_| "位置清单无效，请重新扫描")?;
            locations::run(&cleanup_context(profile)?, &snapshot, check)?
        }
        _ => return Err("此项无法单独清理".to_owned()),
    };
    Ok(serde_json::json!({"state":if done.unsuccessful() {"failed"} else {"done"},"items":[],"done":[done]}))
}

fn cleanup_user(profile: &Path, keys: &[String], manifest: Option<&serde_json::Value>,
    check: impl Fn() -> Result<()>) -> Result<serde_json::Value> {
    use crate::zhidie_cleanup::{self, Plan};
    if !cleanup_keys(keys, true) { return Err("清理类别无效，请分项选择".to_owned()); }
    check()?;
    let _pins = pin_directories(profile)?;
    let ctx = cleanup_context(profile)?;
    if let Some(manifest) = manifest {
        let plans: Vec<Plan> = serde::Deserialize::deserialize(manifest)
            .map_err(|_| "缺少本次扫描的文件清单，请重新扫描".to_owned())?;
        let selected = keys.iter().map(|key| plans.iter().find(|plan| &plan.item.key == key && !plan.item.skipped)
            .ok_or_else(|| "清理类别不在本次扫描清单中".to_owned())).collect::<Result<Vec<_>>>()?;
        let mut done = Vec::new();
        let mut stopped = false;
        let mut removed_any = false;
        for plan in selected {
            let mut item = if stopped || check().is_err() {
                zhidie_cleanup::Done::stopped(plan, 0)
            } else {
                let result = if PERSONAL_KEYS.contains(&plan.item.key.as_str()) {
                    zhidie_cleanup::run(&ctx, plan, &check)
                } else if plan.item.key == "ssh_keys" {
                    Ok(run_cleanup_ssh_plan(profile, plan, &check))
                } else {
                    run_legacy_plan(profile, plan, &check)
                };
                result.unwrap_or_else(|_| zhidie_cleanup::Done::stopped(plan, 0))
            };
            if !stopped && item.interrupted && item.removed == 0 && removed_any {
                item.note.insert_str(0, "部分完成，");
            }
            removed_any |= item.removed > 0;
            stopped = item.interrupted;
            done.push(item);
        }
        for item in &mut done { item.note = item.note.chars().take(80).collect(); }
        let failed = done.iter().any(zhidie_cleanup::Done::unsuccessful);
        return Ok(serde_json::json!({"state":if failed {"failed"} else {"done"},"items":[],"done":done}));
    }
    let mut plans = Vec::new();
    let mut sizes = Vec::new();
    let mut ssh_plan = None;
    for key in keys {
        check()?;
        if key == "ssh_keys" {
            ssh_plan = Some(cleanup_ssh_plan(profile, &check));
            continue;
        }
        if PERSONAL_KEYS.contains(&key.as_str()) {
            plans.extend(zhidie_cleanup::scan_candidates(&ctx, std::slice::from_ref(key))?);
        } else {
            plans.push(cleanup_legacy_plan(profile, key)?);
        }
        if let Some(plan) = plans.last() {
            sizes.push(serialized_bytes(&plan.files)?);
            if sizes.iter().sum::<usize>() > MAX_CLEANUP_SNAPSHOT {
                if let Some((index, size)) = sizes.iter_mut().enumerate().max_by_key(|(_, size)| **size) {
                    *size = 0;
                    skip_large_category(&mut plans[index]);
                }
            }
        }
    }
    let home = locations::codex_home(&ctx);
    if crate::zhidie_cleanup::plain_absolute(&home) {
        // The snapshot budget below subtracts these sizes, so they must follow the shortened lists.
        for (plan, size) in plans.iter_mut().zip(&mut sizes) {
            if keep_codex_login(plan, &home) { *size = serialized_bytes(&plan.files)?; }
        }
    }
    for plan in &mut plans { plan.item.note = plan.item.note.chars().take(80).collect(); }
    let mut manifest = cleanup_manifest(&ctx.profile, &mut plans, &sizes, MAX_CLEANUP_SNAPSHOT)?;
    // privacy_ssh has its own size limit. Its files must not displace other cleanup categories.
    if let Some(plan) = ssh_plan {
        let list = manifest.as_array_mut().ok_or_else(|| "无法保存本次扫描清单".to_owned())?;
        list.push(serde_json::to_value(&plan).map_err(|_| "无法保存 SSH 私钥清单，请重新扫描".to_owned())?);
        plans.push(plan);
    }
    // These independent, metadata-only entries never take space from an old category, and share one
    // time budget so a huge chat folder cannot fail the categories already scanned above.
    let started = Instant::now();
    for key in MANUAL_KEYS {
        check()?;
        let within_budget = || if started.elapsed() >= locations::SCAN_BUDGET {
            Err(locations::SLOW.to_owned())
        } else { check() };
        let snapshot = locations::scan(&ctx, key, &within_budget);
        let list = manifest.as_array_mut().ok_or_else(|| "无法保存本次扫描清单".to_owned())?;
        list.push(serde_json::to_value(&snapshot).map_err(|_| "无法保存应用清单".to_owned())?);
        plans.push(snapshot.plan);
    }
    // A row hides a failed check as "skipped". A lost lease or desktop must still fail the scan.
    check()?;
    let mut result = serde_json::json!({"state":"done","items":plans.iter().map(|plan|
        located_item(&ctx, plan)).collect::<Vec<_>>(),"done":[]});
    result["cleanup_manifest"] = manifest;
    Ok(result)
}

// A custom CODEX_HOME may sit inside a personal folder. Bulk cleanup must leave its login to the
// single confirmed row, as it does for the default .codex folder.
fn keep_codex_login(plan: &mut crate::zhidie_cleanup::Plan, home: &Path) -> bool {
    let depth = home.components().count() + 1;
    let kept = plan.exclude(|path| crate::zhidie_cleanup::within(path, home) && path.components().count() == depth
        && path.file_name().and_then(|name| name.to_str())
            .is_some_and(|name| ["auth.json", "config.toml"].iter().any(|kept| name.eq_ignore_ascii_case(kept))));
    if kept && plan.item.note.is_empty() {
        plan.item.note = "已保留应用数据".to_owned();
    }
    kept
}

fn ssh_listing(files: &[FileStamp]) -> serde_json::Value {
    serde_json::Value::Array(files.iter().enumerate().map(|(id, file)| serde_json::json!({
        "id":id, "path":file.path, "name":file.path.file_name().and_then(|s| s.to_str()).unwrap_or_default(),
        "bytes":file.bytes
    })).collect())
}

fn located_item(ctx: &crate::zhidie_cleanup::Ctx, plan: &crate::zhidie_cleanup::Plan) -> serde_json::Value {
    let key = plan.item.key.as_str();
    let mut item = serde_json::json!(plan.item);
    if let Ok(path) = locations::path(ctx, key) {
        item["path"] = serde_json::json!(path);
    } else if key == "codex" {
        item["path"] = "%CODEX_HOME%".into();
    }
    if plan.item.count > 0 || !plan.item.skipped {
        item["present"] = serde_json::json!(plan.item.count > 0);
    }
    if MANUAL_KEYS.contains(&key) {
        item["manual"] = true.into();
        item["impact"] = locations::impact(key).into();
    }
    if key == "ssh_keys" { item["files"] = ssh_listing(&plan.files); }
    item
}

// Only the requesting client gets paths. The original plaintext items remain compatible
// with clients which would otherwise select every new category on "select all".
fn seal_locations(pk: &str, rows: &serde_json::Value) -> Result<String> {
    sodiumoxide::init().map_err(|_| "加密初始化失败".to_owned())?;
    let bytes = base64::decode(pk, base64::Variant::Original).map_err(|_| "任务公钥无效".to_owned())?;
    let key = box_::PublicKey::from_slice(&bytes).ok_or_else(|| "任务公钥无效".to_owned())?;
    let mut plaintext = serde_json::to_vec(rows).map_err(|_| "无法加密扫描结果".to_owned())?;
    let sealed = sealedbox::seal(&plaintext, &key);
    utils::memzero(&mut plaintext);
    Ok(base64::encode(sealed, base64::Variant::Original))
}

fn remote_scan(result: &mut serde_json::Value, pk: &str) -> Result<()> {
    let rows = result["items"].take();
    result["items"] = serde_json::Value::Array(result["cleanup_manifest"].as_array().into_iter().flatten()
        .map(|p| &p["item"]).filter(|i| i["key"].as_str().is_some_and(|k| PERSONAL_KEYS.contains(&k)))
        .cloned().collect());
    if !pk.is_empty() { result["locations"] = seal_locations(pk, &rows)?.into(); }
    Ok(())
}

fn cleanup_ssh_plan(profile: &Path, check: impl Fn() -> Result<()>) -> crate::zhidie_cleanup::Plan {
    use crate::zhidie_cleanup::{Item, Plan};
    let (files, skipped, note) = match privacy_ssh(profile, None, check) {
        Ok(ssh) if ssh.other > 0 => (ssh.files, false,
            format!("{}，确认清理此项时将一并删除", ssh_scan_detail(ssh.count, ssh.other))),
        Ok(ssh) => (ssh.files, false, String::new()),
        Err(reason) => (Vec::new(), true, reason),
    };
    let item = Item { key: "ssh_keys".to_owned(), label: "SSH 私钥".to_owned(), count: files.len() as u64,
        bytes: files.iter().map(|file| file.bytes).fold(0u64, u64::saturating_add), skipped, note };
    Plan { item, files }
}

fn run_cleanup_ssh_plan(profile: &Path, plan: &crate::zhidie_cleanup::Plan,
    check: impl Fn() -> Result<()>) -> crate::zhidie_cleanup::Done {
    use crate::zhidie_cleanup::Done;
    let interrupted = std::cell::Cell::new(false);
    let result = privacy_ssh(profile, Some(&plan.files), || check().map_err(|error| {
        interrupted.set(true);
        error
    }));
    let count = plan.files.len() as u64;
    match result {
        Ok(ssh) if interrupted.get() => Done::stopped(plan, ssh.removed as u64),
        Ok(ssh) => Done::finished(&plan.item.key, ssh.removed as u64, count - ssh.removed as u64, ssh.failures.join("；")),
        Err(note) => Done::finished(&plan.item.key, 0, count.max(1), note),
    }
}

fn skip_large_category(plan: &mut crate::zhidie_cleanup::Plan) {
    plan.files = Vec::new();
    plan.item.skipped = true;
    plan.item.note = CLEANUP_TOO_MANY.to_owned();
}

/// The file list the later run is checked against. When it is over `limit`, whole categories are
/// left out, the one that takes the most room in the list first: a browser cache of tens of
/// thousands of files used to fail the scan of every category.
fn cleanup_manifest(profile: &Path, plans: &mut [crate::zhidie_cleanup::Plan], sizes: &[usize], limit: usize) -> Result<serde_json::Value> {
    let mut bytes = serialized_bytes(plans)?;
    while bytes > limit {
        // By bytes, not by file count: a few very long paths can outweigh many short ones, and
        // dropping the wrong category first would cost one that fits.
        let Some((largest, &size)) = plans.iter_mut().zip(sizes).filter(|(plan, _)| !plan.files.is_empty())
            .max_by_key(|(_, size)| **size) else {
            return Err("扫描清单过大，请手动分批清理".to_owned());
        };
        // Only the item and files change. The empty files array still occupies two bytes.
        bytes = bytes.checked_sub(size + serialized_bytes(&largest.item)?)
            .ok_or_else(|| "无法保存本次扫描清单".to_owned())?;
        skip_large_category(largest);
        bytes += 2 + serialized_bytes(&largest.item)?;
    }
    // Filtering sooner would give protected files' space to categories that used to be skipped.
    for plan in plans.iter_mut() {
        if PERSONAL_KEYS.contains(&plan.item.key.as_str()) {
            plan.protect_logins(profile);
        } else {
            legacy_cleanup::protect_legacy_files(profile, plan);
        }
    }
    serde_json::to_value(&*plans).map_err(|_| "无法保存本次扫描清单".to_owned())
}

fn privacy_io(reason: &str, error: std::io::Error) -> String {
    format!("{reason}（Windows 错误码 {}）", error.raw_os_error().unwrap_or(0))
}

fn privacy_desktop_session() -> Result<u32> {
    use base::platform::windows::RAIIHandle;
    use winapi::um::{securitybaseapi::GetTokenInformation, winnt::TokenSessionId};
    let session = crate::platform::get_current_process_session_id().ok_or_else(|| "找不到桌面会话".to_owned())?;
    let token = crate::platform::get_user_token(session, true);
    if token.is_null() { return Err("无法确认桌面用户会话".to_owned()); }
    let token = RAIIHandle(token);
    let (mut id, mut size) = (0u32, 0u32);
    if unsafe { GetTokenInformation(token.0, TokenSessionId, &mut id as *mut _ as _, 4, &mut size) } == 0 || size != 4 {
        return Err(privacy_io("无法读取桌面用户会话", std::io::Error::last_os_error()));
    }
    Ok(id)
}

fn privacy_user_profile(expected: Option<(&str, u32)>) -> Result<PathBuf> {
    use base::platform::windows::RAIIHandle;
    use winapi::um::{processthreadsapi::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken, ProcessIdToSessionId},
        securitybaseapi::{EqualSid, GetTokenInformation},
        winnt::{TokenUser, TOKEN_QUERY, TOKEN_USER}};
    if crate::platform::is_root() { return Err("密钥操作必须以桌面用户执行".to_owned()); }
    let session = crate::platform::get_current_process_session_id().ok_or_else(|| "找不到桌面会话".to_owned())?;
    let mut current_session = 0;
    if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut current_session) } == 0 || current_session != session {
        return Err("密钥操作不在目标桌面会话中".to_owned());
    }
    if let Some((sid, session)) = expected {
        if current_session != session || desktop_sid()? != sid { return Err("桌面用户或会话已切换，已拒绝密钥操作".to_owned()); }
    }
    let desktop = crate::platform::get_user_token(session, true);
    if desktop.is_null() { return Err("无法确认桌面用户身份".to_owned()); }
    let desktop = RAIIHandle(desktop);
    let mut current = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut current) } == 0 {
        return Err(privacy_io("无法确认当前用户", std::io::Error::last_os_error()));
    }
    let current = RAIIHandle(current);
    let user = |token| -> Result<Vec<u64>> {
        let mut size = 0;
        unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut size); }
        if size < std::mem::size_of::<TOKEN_USER>() as u32 || size > 65536 { return Err("用户令牌无效".to_owned()); }
        let mut buffer = vec![0u64; (size as usize + 7) / 8];
        if unsafe { GetTokenInformation(token, TokenUser, buffer.as_mut_ptr() as _, size, &mut size) } == 0 {
            return Err(privacy_io("无法检查用户令牌", std::io::Error::last_os_error()));
        }
        Ok(buffer)
    };
    let (desktop_buffer, current_buffer) = (user(desktop.0)?, user(current.0)?);
    let desktop_user = unsafe { &*(desktop_buffer.as_ptr() as *const TOKEN_USER) };
    let current_user = unsafe { &*(current_buffer.as_ptr() as *const TOKEN_USER) };
    if unsafe { EqualSid(desktop_user.User.Sid, current_user.User.Sid) } == 0 {
        return Err("当前用户不是目标桌面用户".to_owned());
    }
    #[link(name = "userenv")]
    extern "system" {
        fn GetUserProfileDirectoryW(token: winapi::um::winnt::HANDLE, path: *mut u16, size: *mut u32) -> i32;
    }
    let mut path = vec![0u16; 32768];
    let mut size = path.len() as u32;
    if unsafe { GetUserProfileDirectoryW(current.0, path.as_mut_ptr(), &mut size) } == 0
        || size == 0 || size as usize > path.len() {
        return Err(privacy_io("无法取得桌面用户的真实目录", std::io::Error::last_os_error()));
    }
    let profile = PathBuf::from(String::from_utf16_lossy(&path[..size as usize - 1]));
    let _pins = pin_directories(&profile)?;
    Ok(profile)
}

#[derive(Default)]
struct PrivacySsh { count: usize, other: usize, removed: usize, failures: Vec<String>,
    files: Vec<FileStamp> }

fn ssh_scan_detail(count: usize, other: usize) -> String {
    if other > 0 {
        format!("{} 个私钥（其中 {} 个其他私钥）", count, other)
    } else { format!("{} 个私钥", count) }
}

fn privacy_ssh(profile: &Path, expected: Option<&[FileStamp]>, check: impl Fn() -> Result<()>) -> Result<PrivacySsh> {
    privacy_ssh_selection(profile, expected, None, check)
}

fn selected_ssh_done(profile: &Path, files: &[FileStamp], ids: &[usize],
    check: impl Fn() -> Result<()>) -> Result<crate::zhidie_cleanup::Done> {
    if !selected_files(ids, files.len()) { return Err("私钥选择已失效，请重新扫描".to_owned()); }
    let result = privacy_ssh_selection(profile, Some(files), Some(ids), check)?;
    Ok(crate::zhidie_cleanup::Done::finished("ssh_keys", result.removed as u64,
        (ids.len() - result.removed) as u64, result.failures.join("；")))
}

fn privacy_ssh_selection(profile: &Path, expected: Option<&[FileStamp]>, ids: Option<&[usize]>,
    check: impl Fn() -> Result<()>) -> Result<PrivacySsh> {
    use std::os::windows::{fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle};
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{FileDispositionInfo,
        GetFinalPathNameByHandleW, SetFileInformationByHandle, FILE_DISPOSITION_INFO, GETFINALPATHNAMEBYHANDLE_FLAGS}};
    fn walk(profile: &Path, directory: &Path, clear: bool,
        candidates: &mut Vec<(fs::File, bool, FileStamp)>, visited: &mut usize, remaining: &mut usize) -> Result<()> {
        if !inside_profile(profile, directory) || directory.components().count() > 64 { return Err("SSH 路径超出用户目录或过深".to_owned()); }
        let _pins = pin_directories(directory)?;
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && *visited == 0 => return Ok(()),
            Err(error) => return Err(privacy_io("无法扫描 SSH 目录", error)),
        };
        for entry in entries {
            *visited += 1;
            if *visited > 4096 { return Err("SSH 目录条目过多，请人工检查".to_owned()); }
            let path = entry.map_err(|error| privacy_io("无法检查 SSH 文件", error))?.path();
            let metadata = fs::symlink_metadata(&path).map_err(|error| privacy_io("无法检查 SSH 文件", error))?;
            if metadata.file_attributes() & 0x400 != 0 { return Err("SSH 目录含重解析点，已拒绝操作".to_owned()); }
            if metadata.is_dir() { walk(profile, &path, clear, candidates, visited, remaining)?; continue; }
            if !metadata.is_file() { continue; }
            let mut file = OpenOptions::new().access_mode(0x80000000 | if clear { 0x10000 } else { 0 })
                .share_mode(1).custom_flags(0x00200000).open(&path)
                .map_err(|error| privacy_io("无法打开 SSH 文件", error))?;
            let metadata = file.metadata().map_err(|error| privacy_io("无法检查 SSH 文件", error))?;
            if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 {
                return Err("SSH 文件含重解析点，已拒绝操作".to_owned());
            }
            let mut actual = vec![0u16; 32768];
            let size = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut actual,
                GETFINALPATHNAMEBYHANDLE_FLAGS(0)) } as usize;
            if size == 0 || size >= actual.len()
                || windows_path(&String::from_utf16_lossy(&actual[..size])) != long_windows_path(&path) {
                return Err("SSH 文件实际路径不符，已拒绝操作".to_owned());
            }
            let mut header = [0u8; 80];
            let size = file.read(&mut header).map_err(|error| privacy_io("无法检查 SSH 文件头", error))?;
            let private = privacy_private_header(&header[..size]);
            let other = !header[..size].starts_with(b"-----BEGIN OPENSSH PRIVATE KEY-----")
                && !header[..size].starts_with(b"---- BEGIN SSH2 ENCRYPTED PRIVATE KEY ----");
            utils::memzero(&mut header);
            if !private { continue; }
            let stamp = FileStamp::from_file(path, &mut file)
                .map_err(|error| privacy_io("无法核验 SSH 文件内容", error))?;
            stamp.charge(remaining)?;
            candidates.push((file, other, stamp));
        }
        Ok(())
    }
    let mut candidates = Vec::new();
    let mut remaining = MAX_CLEANUP_SNAPSHOT;
    walk(profile, &profile.join(".ssh"), expected.is_some(), &mut candidates, &mut 0, &mut remaining)?;
    candidates.retain(|(_, _, stamp)| !crate::zhidie_cleanup::protected_login_path(profile, &stamp.path));
    let mut result = PrivacySsh { count: candidates.len(), other: candidates.iter().filter(|(_, other, _)| *other).count(),
        ..Default::default() };
    if let Some(expected) = expected {
        // Compare every stamp before marking any of these same write-denying handles for deletion.
        let mut actual: Vec<_> = candidates.iter().map(|(_, _, stamp)| stamp).collect();
        actual.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        if expected.is_empty() || !actual.into_iter().eq(expected.iter()) {
            return Err("SSH 私钥清单或内容已变化，请重新扫描并确认".to_owned());
        }
        if let Some(ids) = ids {
            let selected: std::collections::HashSet<_> = ids.iter().map(|&id| &expected[id].path).collect();
            candidates.retain(|(_, _, stamp)| selected.contains(&stamp.path));
        }
        for (file, _, _) in candidates {
            if let Err(error) = check() { result.failures.push(error); break; }
            let disposition = FILE_DISPOSITION_INFO { DeleteFile: true.into() };
            match unsafe { SetFileInformationByHandle(HANDLE(file.as_raw_handle()), FileDispositionInfo,
                &disposition as *const _ as *const _, std::mem::size_of_val(&disposition) as u32) } {
                Ok(()) => result.removed += 1,
                Err(_) => {
                    if result.failures.len() < 4 {
                        result.failures.push(privacy_io("无法删除 SSH 私钥", std::io::Error::last_os_error()));
                    }
                }
            }
        }
    }
    else {
        result.files = candidates.into_iter().map(|(_, _, stamp)| stamp).collect();
        result.files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    }
    Ok(result)
}

// CredentialBlob is deliberately opaque: neither scan nor clear dereferences it.
#[repr(C)]
struct PrivacyCredential {
    flags: u32, kind: u32, target: *mut u16, comment: *mut u16,
    written: winapi::shared::minwindef::FILETIME, blob_size: u32, blob: *mut u8,
    persist: u32, attributes_count: u32, attributes: *mut std::ffi::c_void,
    alias: *mut u16, username: *mut u16,
}
#[link(name = "advapi32")]
extern "system" {
    fn CredEnumerateW(filter: *const u16, flags: u32, count: *mut u32, credentials: *mut *mut *mut PrivacyCredential) -> i32;
    fn CredFree(buffer: *mut std::ffi::c_void);
    fn CredDeleteW(target: *const u16, kind: u32, flags: u32) -> i32;
}

fn privacy_git_targets() -> Result<Vec<(Vec<u16>, u32)>> {
    let (mut count, mut credentials) = (0u32, std::ptr::null_mut());
    if unsafe { CredEnumerateW(std::ptr::null(), 0, &mut count, &mut credentials) } == 0 {
        let error = std::io::Error::last_os_error();
        return if error.raw_os_error() == Some(1168) { Ok(Vec::new()) }
            else { Err(privacy_io("无法枚举 Git 凭据", error)) };
    }
    struct Buffer(*mut std::ffi::c_void);
    impl Drop for Buffer { fn drop(&mut self) { unsafe { CredFree(self.0); } } }
    let _buffer = Buffer(credentials as _);
    if count > 4096 || credentials.is_null() { return Err("凭据列表无效或条目过多，请人工检查".to_owned()); }
    let mut targets = Vec::new();
    for pointer in unsafe { std::slice::from_raw_parts(credentials, count as usize) } {
        if pointer.is_null() { continue; }
        let credential = unsafe { &**pointer };
        if credential.target.is_null() { continue; }
        let mut target = Vec::new();
        for i in 0..32768 {
            let unit = unsafe { *credential.target.add(i) };
            if unit == 0 { break; }
            target.push(unit);
        }
        if target.len() == 32768 { return Err("凭据目标名无效".to_owned()); }
        if privacy_git_target(&String::from_utf16_lossy(&target)) {
            target.push(0);
            targets.push((target, credential.kind));
        }
    }
    Ok(targets)
}

fn privacy_git_clear(targets: &[(Vec<u16>, u32)], check: impl Fn() -> Result<()>) -> Result<()> {
    let mut failure = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    for (target, kind) in targets {
        check()?;
        if Instant::now() >= deadline { return Err("Git 凭据清除超时，请重试".to_owned()); }
        if unsafe { CredDeleteW(target.as_ptr(), *kind, 0) } == 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(1168) { failure = Some(privacy_io("无法删除 Git 凭据", error)); }
        }
    }
    failure.map_or(Ok(()), Err)
}

fn privacy_env(clear: bool, check: impl Fn() -> Result<()>) -> Result<Vec<String>> {
    use winreg::{enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE}, RegKey};
    let environment = match privacy_registry_key(&RegKey::predef(HKEY_CURRENT_USER), "Environment",
        KEY_QUERY_VALUE | if clear { KEY_SET_VALUE } else { 0 }) {
        Ok(environment) => environment,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(privacy_io("无法打开用户环境变量", error)),
    };
    privacy_env_registry(&environment, clear, true, check)
}

fn privacy_registry_key(root: &winreg::RegKey, path: &str, access: u32) -> std::io::Result<winreg::RegKey> {
    use winreg::{enums::KEY_QUERY_VALUE, RegKey};
    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(key: winapi::shared::minwindef::HKEY, name: *const u16, options: u32,
            access: u32, result: *mut winapi::shared::minwindef::HKEY) -> i32;
        fn RegQueryValueExW(key: winapi::shared::minwindef::HKEY, name: *const u16, reserved: *mut u32,
            kind: *mut u32, data: *mut u8, length: *mut u32) -> i32;
    }
    let mut parent: Option<RegKey> = None;
    let parts: Vec<_> = path.split('\\').collect();
    for (i, part) in parts.iter().enumerate() {
        let name: Vec<u16> = part.encode_utf16().chain(Some(0)).collect();
        let mut handle = std::ptr::null_mut();
        let code = unsafe { RegOpenKeyExW(parent.as_ref().unwrap_or(root).raw_handle(), name.as_ptr(),
            8 /* REG_OPTION_OPEN_LINK */, if i + 1 == parts.len() { access | KEY_QUERY_VALUE } else { KEY_QUERY_VALUE }, &mut handle) };
        if code != 0 { return Err(std::io::Error::from_raw_os_error(code)); }
        let key = RegKey::predef(handle);
        let link: Vec<u16> = "SymbolicLinkValue\0".encode_utf16().collect();
        let mut kind = 0;
        let code = unsafe { RegQueryValueExW(key.raw_handle(), link.as_ptr(), std::ptr::null_mut(), &mut kind,
            std::ptr::null_mut(), std::ptr::null_mut()) };
        if code == 0 && kind == 6 { return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "拒绝注册表符号链接")); }
        if code != 0 && code != 2 { return Err(std::io::Error::from_raw_os_error(code)); }
        parent = Some(key);
    }
    parent.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "注册表路径无效"))
}

fn privacy_env_registry(environment: &winreg::RegKey, clear: bool, broadcast: bool, check: impl Fn() -> Result<()>) -> Result<Vec<String>> {
    let mut names = Vec::new();
    // RegEnumValue with no data buffer: API key values never enter this process.
    #[link(name = "advapi32")]
    extern "system" {
        fn RegEnumValueW(key: winapi::shared::minwindef::HKEY, index: u32, name: *mut u16,
            length: *mut u32, reserved: *mut u32, kind: *mut u32, data: *mut u8, data_length: *mut u32) -> i32;
    }
    let mut index = 0;
    loop {
        let mut name = vec![0u16; 16384];
        let mut length = name.len() as u32;
        let code = unsafe { RegEnumValueW(environment.raw_handle(), index, name.as_mut_ptr(), &mut length,
            std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
        if code == 259 { break; }
        if code != 0 { return Err(privacy_io("无法枚举用户环境变量", std::io::Error::from_raw_os_error(code))); }
        let name = String::from_utf16_lossy(&name[..length as usize]);
        if PRIVACY_ENV.iter().any(|key| key.eq_ignore_ascii_case(&name)) { names.push(name); }
        index += 1;
    }
    if clear {
        let mut failure = None;
        for name in &names {
            check()?;
            if let Err(error) = environment.delete_value(name) {
                if error.kind() != std::io::ErrorKind::NotFound { failure = Some(privacy_io("无法删除用户环境变量", error)); }
            }
        }
        use winapi::um::winuser::{SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE};
        let area: Vec<u16> = "Environment\0".encode_utf16().collect();
        let mut reply = 0;
        if broadcast && unsafe { SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, 0, area.as_ptr() as _,
            SMTO_ABORTIFHUNG, 3000, &mut reply) } == 0 {
            failure = Some(privacy_io("环境变量已删除，但通知桌面程序失败", std::io::Error::last_os_error()));
        }
        if let Some(error) = failure { return Err(error); }
    }
    Ok(names)
}

fn privacy_run(profile: &Path, keys: &[String], ssh_files: &mut Vec<FileStamp>, check: impl Fn() -> Result<()>) -> serde_json::Value {
    let clear = !keys.is_empty();
    let mut items = Vec::new();
    let mut removed = Vec::new();
    let mut failed = Vec::new();
    let mut stopped = false;
    for (key, label) in [("ssh_keys", "SSH 私钥"), ("git_credentials", "Git / GitHub 凭据"),
        ("bridge", "本机桥令牌"), ("api_keys", "API 密钥（环境变量）")] {
        if clear && !keys.iter().any(|k| k == key) { continue; }
        if clear && key == "ssh_keys" {
            match check().and_then(|()| privacy_ssh(profile, Some(ssh_files), &check)) {
                Ok(result) => {
                    items.push(serde_json::json!({"key":key,"label":label,"present":!result.failures.is_empty(),
                        "detail":format!("实际删除 {} 个私钥", result.removed)}));
                    if result.removed > 0 { removed.push(key); }
                    if !result.failures.is_empty() {
                        failed.push(serde_json::json!({"key":key,"message":format!("已删除 {} 个私钥；{}", result.removed, result.failures.join("；"))}));
                    }
                }
                Err(message) => {
                    stopped = true;
                    items.push(serde_json::json!({"key":key,"label":label,"present":false,"detail":"检查或清除失败"}));
                    failed.push(serde_json::json!({"key":key,"message":message}));
                }
            }
            continue;
        }
        let allowed = if stopped { Err("清理已停止，请重新扫描并确认".to_owned()) } else { check() };
        let result: Result<(bool, String)> = allowed.and_then(|()| match key {
            "ssh_keys" => privacy_ssh(profile, None, &check).map(|result| {
                *ssh_files = result.files;
                (result.count > 0, ssh_scan_detail(result.count, result.other))
            }),
            "git_credentials" => privacy_git_targets().and_then(|targets| {
                if clear { check()?; privacy_git_clear(&targets, &check)?; }
                Ok((!targets.is_empty(), format!("{} 项 Git / GitHub 凭据", targets.len())))
            }),
            "bridge" => privacy_bridge(profile, clear, &check).map(|present| (present, "仅知迭本机桥配置条目".to_owned())),
            _ => privacy_env(clear, &check).map(|names| (!names.is_empty(), names.join("、"))),
        });
        match result {
            Ok((present, detail)) => {
                items.push(serde_json::json!({"key":key,"label":label,"present":present && !clear,"detail":detail}));
                if clear { removed.push(key); }
            }
            Err(message) => {
                items.push(serde_json::json!({"key":key,"label":label,"present":false,"detail":"检查或清除失败"}));
                failed.push(serde_json::json!({"key":key,"message":message}));
            }
        }
    }
    serde_json::json!({"items":items,"removed":removed,"failed":failed})
}

fn user_job(job: &Job) -> Result<serde_json::Value> {
    let _task = CommandTask::job(&job.action);
    if guarded_action(&job.action) {
        privacy_check(job)?;
        let session = job.privacy_session.ok_or_else(|| "任务缺少桌面会话".to_owned())?;
        privacy_user_profile(Some((&job.privacy_sid, session)))?;
    }
    if CLEANUP_ACTIONS.contains(&job.action.as_str()) {
        if !valid(job) { return Err("清理任务无效".to_owned()); }
        let profile = privacy_user_profile(Some((&job.privacy_sid, job.privacy_session.ok_or_else(|| "任务缺少桌面会话".to_owned())?)))?;
        let check = || privacy_check(job);
        match job.action.as_str() {
            "cleanup-open" => {
                let ctx = cleanup_context(&profile)?;
                check()?;
                locations::open(&ctx, &job.keys[0])?;
                return Ok(serde_json::json!({"state":"done"}));
            }
            "cleanup-one" => return cleanup_one(&profile, &job.keys[0], None, &job.cleanup_manifest, check),
            "cleanup-run" => return cleanup_user(&profile, &job.keys, Some(&job.cleanup_manifest), check),
            _ => {
                let mut result = cleanup_user(&profile, &job.keys, None, check)?;
                remote_scan(&mut result, &job.pk)?;
                return Ok(result);
            }
        }
    }
    if PRIVACY_ACTIONS.contains(&job.action.as_str()) {
        if !valid(job) { return Err("密钥任务无效".to_owned()); }
        privacy_check(job)?;
        let session = job.privacy_session.ok_or_else(|| "密钥任务缺少桌面会话".to_owned())?;
        let profile = privacy_user_profile(Some((&job.privacy_sid, session)))?;
        let clear = clearing(&job.action);
        let mut ssh_files = if clear && job.keys.iter().any(|key| key == "ssh_keys") {
            serde_json::from_value(job.cleanup_manifest.clone())
                .map_err(|_| "缺少 SSH 私钥清单，请重新扫描并确认".to_owned())?
        } else { Vec::new() };
        let reply = if let Some(ids) = job.files.as_deref() {
            let done = selected_ssh_done(&profile, &ssh_files, ids, || privacy_check(job))?;
            let detail = format!("已删除 {} 个私钥，另有 {} 个未选中", done.removed, ssh_files.len() - ids.len());
            let mut reply = serde_json::json!({"items":[{"key":"ssh_keys","label":"SSH 私钥",
                "detail":detail,"present":false}],"removed":[],"failed":[]});
            if done.unsuccessful() {
                reply["failed"] = serde_json::json!([{"key":"ssh_keys",
                    "message":format!("已删除 {} 个，{} 个未删除。{}", done.removed, done.failed, done.note)}]);
            } else {
                reply["removed"] = serde_json::json!(["ssh_keys"]);
            }
            privacy_checked_reply(reply)?
        } else {
            privacy_checked_reply(privacy_run(&profile, if clear { &job.keys } else { &[] },
                &mut ssh_files, || privacy_check(job)))?
        };
        sodiumoxide::init().map_err(|_| "加密初始化失败".to_owned())?;
        let bytes = base64::decode(&job.pk, base64::Variant::Original).map_err(|_| "任务公钥无效".to_owned())?;
        let key = box_::PublicKey::from_slice(&bytes).ok_or_else(|| "任务公钥无效".to_owned())?;
        let mut plaintext = serde_json::to_vec(&reply).map_err(|_| "无法加密密钥结果".to_owned())?;
        let sealed = sealedbox::seal(&plaintext, &key);
        utils::memzero(&mut plaintext);
        let mut result = serde_json::json!({"state":"done","step":"密钥操作完成",
            "sealed":base64::encode(sealed, base64::Variant::Original)});
        if job.action == "privacy-scan" {
            // The same resolution the bridge cleanup itself uses, so the shown file is the edited one.
            let config = legacy_cleanup::codex_home(&profile).ok().map(|home| home.join("config.toml"))
                .filter(|path| path.as_os_str().len() <= 520);
            result["locations"] = seal_locations(&job.pk, &serde_json::json!({
                "path":profile.join(".ssh"),"files":ssh_listing(&ssh_files),
                "claude_json": profile.join(".claude.json"), "codex_config":config
            }))?.into();
            result["cleanup_manifest"] = serde_json::to_value(ssh_files)
                .map_err(|_| "无法保存 SSH 私钥清单，请重新扫描".to_owned())?;
            result["scanned_keys"] = serde_json::json!(reply["items"].as_array().into_iter().flatten()
                .filter(|item| item["present"] == true)
                .filter_map(|item| item["key"].as_str()).collect::<Vec<_>>());
        }
        return Ok(result);
    }
    if !valid(job) || !zhidie_lan_ip(&job.ip) || job.port != 3773 { return Err("SSH 任务无效".to_owned()); }
    let deadline = Instant::now() + user_timeout(job.user_deadline_ms,
        unsafe { windows::Win32::System::SystemInformation::GetTickCount64() })?;
    ssh::run_ssh(job, deadline)
}

pub(super) fn run_user(name: &str) {
    if !valid_job_name(name) {
        hbb_common::log::error!("zhidie jobs: user handoff refused: invalid job name");
        return;
    }
    // Every refusal still writes a failed result, so SYSTEM reports it instead of waiting out the job.
    let refusal = if !hbb_common::config::is_incoming_only() { Some("不是知迭云电脑被控端") }
        else if !crate::platform::is_installed() { Some("知迭云电脑被控端未安装") }
        else if crate::platform::is_root() { Some("不允许以 SYSTEM 运行") }
        else { None };
    if let Some(reason) = refusal { hbb_common::log::error!("zhidie jobs: user handoff refused: {reason}"); }
    let result = (|| -> Result<()> {
        let directory = directory()?;
        let result = match refusal {
            Some(reason) => serde_json::json!({"state": "failed", "msg": reason}),
            None => {
                let job: Result<Job> = read_plain_config(&directory.join(name)).and_then(|text| text.ok_or_else(|| "任务不存在".to_owned())).and_then(|text|
                    serde_json::from_str(&text).map_err(|_| "任务无效".to_owned()));
                match job.and_then(|job| if job.job != name { Err("任务无效".to_owned()) }
                    else { user_job(&job) }) {
                    Ok(result) => result,
                    Err(error) => serde_json::json!({"state": "failed", "msg": error}),
                }
            }
        };
        // This file was created and granted to this desktop user by SYSTEM.
        let mut file = OpenOptions::new().write(true).truncate(true).open(directory.join(format!("{name}.out")))
            .map_err(|_| "无法打开结果文件".to_owned())?;
        file.write_all(result.to_string().as_bytes()).map_err(|_| "无法写入结果".to_owned())?;
        file.sync_all().map_err(|_| "无法保存结果".to_owned())?;
        Ok(())
    })();
    if let Err(error) = result { hbb_common::log::error!("zhidie jobs: user handoff failed: {error}"); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_path_handles_short_and_extended_lengths() {
        for path in [r"C:\Short".to_owned(), format!(r"\\?\C:\{}", "长".repeat(512))] {
            let wide: Vec<_> = path.encode_utf16().collect();
            let actual = read_windows_path(|buffer| {
                if wide.len() >= buffer.len() { return (wide.len() + 1) as u32; }
                buffer[..wide.len()].copy_from_slice(&wide);
                wide.len() as u32
            });
            assert_eq!(actual, Some(windows_path(&path)));
        }
        assert!(read_windows_path(|_| 0).is_none());
        assert!(read_windows_path(|_| 32769).is_none());
    }

    #[test]
    fn permit_retries_only_malformed_json() {
        let mut reads = [r#"{"job":""}x"#, r#"{"job":""}"#, r#"{"job":"old"}"#].into_iter();
        assert_eq!(read_permit(|| Ok(reads.next().unwrap().to_owned())).unwrap()["job"], "");
        assert!(read_permit(|| Ok("{".to_owned())).is_err());
        let mut valid = [r#"{"job":""}"#, r#"{"job":"old"}"#].into_iter();
        assert_eq!(read_permit(|| Ok(valid.next().unwrap().to_owned())).unwrap()["job"], "");
    }

    #[test]
    fn cleanup_permit_renewal_requires_the_same_active_lease() {
        let lease = "a".repeat(32);
        let job = "b".repeat(32);
        let mut response = serde_json::json!({"t3":{"job":job, "action":"cleanup-run", "privacy_lease":lease, "keys":["downloads"]},
            "lease_left":60});
        let permit = serde_json::json!({"job":job, "lease":lease, "action":"cleanup-run", "keys":["downloads"]});
        assert!(same_permit(&permit, &response["t3"]));
        let mut changed = response["t3"].clone();
        changed["keys"] = serde_json::json!(["documents"]);
        assert!(!same_permit(&permit, &changed));
        assert_eq!(offered_job(&lease, &response), job);
        assert!(offered_job(&"c".repeat(32), &response).is_empty());
        response["revoked"] = true.into();
        assert!(offered_job(&lease, &response).is_empty());
        response["revoked"] = false.into();
        response["lease_left"] = 0.into();
        assert!(offered_job(&lease, &response).is_empty());
    }

    #[test]
    fn cleanup_survives_heartbeat_without_readmission() {
        let lease = "a".repeat(32);
        let job = "b".repeat(32);
        let mut response = serde_json::json!({"t3":{"job":job, "action":"cleanup-run", "privacy_lease":lease, "keys":["downloads"]},
            "lease_left":90});
        let permit = serde_json::json!({"job":job, "lease":lease, "action":"cleanup-run", "keys":["downloads"]});
        refresh_permit(&lease, &response, || None, |_| Ok(())).unwrap();
        *OFFER.lock().unwrap() = job.clone();
        for left in [60, 30] {
            response["lease_left"] = left.into();
            refresh_permit(&lease, &response, || Some(permit.clone()), |offered| {
                assert_eq!(offered, job);
                assert!(can_continue_cleanup(&job));
                Ok(())
            }).unwrap();
            assert!(can_continue_cleanup(&job));
        }
        assert!(refresh_permit(&lease, &response, || Some(permit), |_| Err("写入失败".to_owned())).is_err());
        assert!(!can_continue_cleanup(&job));
    }

    fn plan(key: &str, files: usize) -> crate::zhidie_cleanup::Plan {
        serde_json::from_value(serde_json::json!({
            "item": {"key": key, "label": key, "count": files, "bytes": files, "skipped": false, "note": ""},
            "files": (0..files).map(|i| serde_json::json!({"path": format!(r"C:\Users\u\{key}\{i}.tmp"),
                "bytes": 1, "modified": 1, "created": 1, "digest": "0".repeat(64)})).collect::<Vec<_>>(),
        })).unwrap()
    }

    fn limited_manifest(plans: &mut [crate::zhidie_cleanup::Plan], limit: usize) -> Result<serde_json::Value> {
        let sizes = plans.iter().map(|p| serialized_bytes(&p.files)).collect::<Result<Vec<_>>>()?;
        cleanup_manifest(Path::new(r"C:\Users\u"), plans, &sizes, limit)
    }

    #[test]
    fn cleanup_manifest_counts_utf8_and_escapes_and_breaks_ties_last() {
        let mut plans = vec![plan("甲", 1), plan("乙", 1)];
        plans[0].item.note = "换行\n与引号\"".to_owned();
        let full = serde_json::to_vec(&plans).unwrap();
        assert_eq!(serialized_bytes(&plans).unwrap(), full.len());
        let exact = limited_manifest(&mut plans, full.len()).unwrap();
        assert_eq!(exact, serde_json::from_slice::<serde_json::Value>(&full).unwrap());
        let smaller = limited_manifest(&mut plans, full.len() - 1).unwrap();
        assert!(smaller.to_string().len() < full.len());
        assert!(!plans[0].item.skipped && plans[1].item.skipped);
    }

    #[test]
    fn zhidie_cleanup_oversized_scan_leaves_out_the_largest_category_only() {
        let mut plans = vec![plan("documents", 3), plan("temp", 400), plan("downloads", 5)];
        let limit = serde_json::to_string(&plans[..1]).unwrap().len()
            + serde_json::to_string(&plans[2..]).unwrap().len() + 600;
        let manifest = limited_manifest(&mut plans, limit).unwrap();
        assert!(manifest.to_string().len() <= limit);
        assert!(plans[1].item.skipped && plans[1].files.is_empty());
        assert_eq!(plans[1].item.note, CLEANUP_TOO_MANY);
        assert!(CLEANUP_TOO_MANY.chars().count() <= 80);
        assert!(!plans[0].item.skipped && plans[0].files.len() == 3);
        assert!(!plans[2].item.skipped && plans[2].files.len() == 5);
        assert_eq!(manifest[1]["files"].as_array().unwrap().len(), 0);
        // The category that takes the most room goes first, even with fewer files: here three
        // files with very long paths outweigh forty short ones, which then still fit.
        let mut wide = vec![plan("documents", 40), plan(&"深".repeat(3000), 3)];
        let limit = serde_json::to_string(&wide[..1]).unwrap().len() + 20000;
        limited_manifest(&mut wide, limit).unwrap();
        assert!(wide[1].item.skipped && !wide[0].item.skipped && wide[0].files.len() == 40);
        // A limit nothing fits under still fails instead of looping.
        assert!(limited_manifest(&mut plans, 10).is_err());
    }

    #[test]
    fn host_ssh_cleanup_refuses_added_replaced_or_missing_keys() {
        let profile = std::env::temp_dir().join(format!("zhidie-host-ssh-{}", uuid::Uuid::new_v4()));
        let keys = profile.join(".ssh");
        fs::create_dir_all(&keys).unwrap();
        let first = keys.join("first");
        let second = keys.join("second");
        let fixture = "-----BEGIN OPENSSH PRIVATE KEY-----\nFIXTURE";
        fs::write(&first, fixture).unwrap();
        let refused = |plan: &crate::zhidie_cleanup::Plan| {
            let done = run_cleanup_ssh_plan(&profile, plan, || Ok(()));
            assert_eq!((done.removed, done.failed), (0, plan.item.count));
            assert!(done.note.contains("重新扫描"));
            assert!(first.is_file());
        };
        let plan = cleanup_ssh_plan(&profile, || Ok(()));
        fs::write(&second, fixture).unwrap();
        refused(&plan);
        assert!(second.is_file());

        let plan = cleanup_ssh_plan(&profile, || Ok(()));
        let modified = fs::metadata(&second).unwrap().modified().unwrap();
        fs::write(&second, fixture.replace("FIXTURE", "CHANGED")).unwrap();
        OpenOptions::new().write(true).open(&second).unwrap().set_modified(modified).unwrap();
        refused(&plan);
        assert!(second.is_file());

        let plan = cleanup_ssh_plan(&profile, || Ok(()));
        fs::remove_file(&second).unwrap();
        refused(&plan);
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn host_ssh_cleanup_notes_other_private_keys() {
        let profile = std::env::temp_dir().join(format!("zhidie-host-ssh-{}", uuid::Uuid::new_v4()));
        let keys = profile.join(".ssh");
        fs::create_dir_all(&keys).unwrap();
        fs::write(keys.join("id_test"), "-----BEGIN OPENSSH PRIVATE KEY-----\nFIXTURE").unwrap();
        fs::write(keys.join("other.pem"), "-----BEGIN PRIVATE KEY-----\nFIXTURE").unwrap();
        let plan = cleanup_ssh_plan(&profile, || Ok(()));
        assert_eq!(plan.item.note, "2 个私钥（其中 1 个其他私钥），确认清理此项时将一并删除");
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn host_ssh_cleanup_removes_only_scanned_private_keys() {
        let profile = std::env::temp_dir().join(format!("zhidie-host-ssh-{}", uuid::Uuid::new_v4()));
        let keys = profile.join(".ssh");
        fs::create_dir_all(keys.join(".codex")).unwrap();
        fs::create_dir(profile.join("Desktop")).unwrap();
        let fixture = "-----BEGIN OPENSSH PRIVATE KEY-----\nFIXTURE";
        fs::write(keys.join("id_test"), fixture).unwrap();
        fs::write(keys.join(".codex/kept"), fixture).unwrap();
        let kept = [keys.join("config"), keys.join("known_hosts"), keys.join("id_test.pub"), profile.join("Desktop/test.lnk")];
        for path in &kept { fs::write(path, "keep").unwrap(); }
        let plan = cleanup_ssh_plan(&profile, || Ok(()));
        assert_eq!(serde_json::json!(plan.item), serde_json::json!({"key":"ssh_keys","label":"SSH 私钥",
            "count":1,"bytes":fixture.len(),"skipped":false,"note":""}));
        let plan = serde_json::from_value(serde_json::to_value(plan).unwrap()).unwrap();
        let done = run_cleanup_ssh_plan(&profile, &plan, || Ok(()));
        assert_eq!(serde_json::json!(done), serde_json::json!({"key":"ssh_keys","removed":1,"failed":0,"note":""}));
        assert!(!keys.join("id_test").exists());
        assert_eq!(fs::read_to_string(keys.join(".codex/kept")).unwrap(), fixture);
        for path in kept { assert_eq!(fs::read_to_string(path).unwrap(), "keep"); }
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn head_ssh_limit_includes_protected_sessions_entries() {
        let profile = std::env::temp_dir().join(format!("zhidie-key-scan-{}", uuid::Uuid::new_v4()));
        let keys = profile.join(".ssh");
        fs::create_dir_all(&keys).unwrap();
        let key = keys.join("first");
        fs::write(&key, "-----BEGIN OPENSSH PRIVATE KEY-----\nFIXTURE").unwrap();
        let snapshot = privacy_ssh(&profile, None, || Ok(())).unwrap().files;
        assert_eq!(snapshot.len(), 1);
        let sessions = keys.join("Sessions");
        fs::create_dir(&sessions).unwrap();
        for i in 0..4096 { fs::write(sessions.join(i.to_string()), b"data").unwrap(); }
        assert!(matches!(privacy_ssh(&profile, Some(&snapshot), || Ok(())),
            Err(reason) if reason.contains("条目过多")));
        assert!(key.is_file());
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn ssh_snapshot_rejects_new_or_changed_keys_before_any_deletion() {
        let profile = std::env::temp_dir().join(format!("zhidie-key-scan-{}", uuid::Uuid::new_v4()));
        let keys = profile.join(".ssh");
        fs::create_dir_all(keys.join(".codex")).unwrap();
        let key = keys.join("first");
        let other = keys.join("second");
        let protected = keys.join(".codex/secret");
        let fixture = "-----BEGIN OPENSSH PRIVATE KEY-----\nFIXTURE";
        for path in [&key, &protected] { fs::write(path, fixture).unwrap(); }
        let snapshot = privacy_ssh(&profile, None, || Ok(())).unwrap().files;
        assert_eq!(snapshot.len(), 1);
        fs::write(&other, fixture).unwrap();
        assert!(privacy_ssh(&profile, Some(&snapshot), || Ok(())).is_err());
        assert!(key.exists() && other.exists());
        let both = privacy_ssh(&profile, None, || Ok(())).unwrap().files;
        fs::write(&other, fixture.replace("FIXTURE", "CHANGED")).unwrap();
        assert!(privacy_ssh(&profile, Some(&both), || Ok(())).is_err());
        assert!(key.exists() && other.exists() && protected.exists());
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn zhidie_privacy_ssh_keeps_unverified_shortcuts() {
        let profile = std::env::temp_dir().join(format!("zhidie-privacy-shortcuts-{}", uuid::Uuid::new_v4()));
        let keys = profile.join(".ssh/zhidie");
        let desktop = profile.join("Redirected Desktop");
        fs::create_dir_all(&keys).unwrap();
        fs::create_dir(&desktop).unwrap();
        let recorded = desktop.join("服务器 开发.LNK");
        let unrelated = desktop.join("服务器 个人.lnk");
        let text = desktop.join("服务器 笔记.txt");
        for path in [&recorded, &unrelated, &text] { fs::write(path, "user file").unwrap(); }
        fs::write(keys.join("key"), "-----BEGIN OPENSSH PRIVATE KEY-----\nTEST").unwrap();
        let entry = |path: &Path| serde_json::json!({"name":"开发", "host":"example.com",
            "port":22, "user":"root", "shortcut":path});
        fs::write(keys.join("targets.json"), serde_json::json!({
            "dev":entry(&recorded), "notes":entry(&text), "missing":entry(&desktop.join("missing.lnk"))
        }).to_string()).unwrap();

        let snapshot = privacy_ssh(&profile, None, || Ok(())).unwrap().files;
        let result = privacy_ssh(&profile, Some(&snapshot), || Ok(())).unwrap();
        assert_eq!(result.removed, 1);
        assert!(result.failures.is_empty());
        assert_eq!(fs::read_to_string(recorded).unwrap(), "user file");
        assert!(unrelated.is_file());
        assert!(text.is_file());
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn zhidie_privacy_changed_generation_does_not_delete() {
        let profile = std::env::temp_dir().join(format!("zhidie-privacy-lease-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(profile.join(".ssh")).unwrap();
        let key = profile.join(".ssh/key");
        fs::write(&key, "-----BEGIN PRIVATE KEY-----\nKEEP").unwrap();
        let keys = PRIVACY_KEYS.map(str::to_owned);
        let mut snapshot = privacy_ssh(&profile, None, || Ok(())).unwrap().files;
        let reply = privacy_run(&profile, &keys, &mut snapshot, || Err("租约代次已改变".to_owned()));
        assert!(key.is_file());
        assert!(reply["removed"].as_array().unwrap().is_empty());
        assert_eq!(reply["failed"].as_array().unwrap().len(), 4);
        assert_eq!(reply["items"].as_array().unwrap().len(), 4);
        let result = privacy_ssh(&profile, Some(&snapshot), || Err("租约代次已改变".to_owned())).unwrap();
        assert_eq!(result.removed, 0);
        assert!(!result.failures.is_empty());
        assert!(key.is_file());
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn zhidie_privacy_scan_has_no_contents_or_logins() {
        let profile = std::env::temp_dir().join(format!("zhidie-privacy-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(profile.join(".ssh")).unwrap();
        fs::create_dir_all(profile.join(".claude")).unwrap();
        fs::create_dir_all(profile.join(".codex")).unwrap();
        let secret = "FAKE_PRIVATE_CONTENT_MUST_NEVER_RETURN";
        let login = "FAKE_LOGIN_MUST_NEVER_RETURN";
        fs::write(profile.join(".ssh/id_test"), format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{secret}\n")).unwrap();
        fs::write(profile.join(".ssh/id_test.pub"), "ssh-ed25519 PUBLIC").unwrap();
        fs::write(profile.join(".ssh/other.pem"), "-----BEGIN PRIVATE KEY-----\nOTHER_SECRET").unwrap();
        fs::write(profile.join(".claude/.credentials.json"), login).unwrap();
        fs::write(profile.join(".codex/auth.json"), login).unwrap();
        let mut snapshot = Vec::new();
        let reply = privacy_run(&profile, &[], &mut snapshot, || Ok(()));
        assert_eq!(reply["items"][0]["present"], true);
        assert_eq!(reply["items"][0]["detail"], "2 个私钥（其中 1 个其他私钥）");
        let json = reply.to_string();
        assert!(!json.contains(secret));
        assert!(!json.contains(login));
        assert_eq!(reply["items"].as_array().unwrap().iter().map(|item| item["key"].as_str().unwrap()).collect::<Vec<_>>(), PRIVACY_KEYS);
        assert_eq!(privacy_ssh(&profile, Some(&snapshot), || Ok(())).unwrap().removed, 2);
        assert!(profile.join(".ssh/id_test.pub").is_file());
        assert_eq!(fs::read_to_string(profile.join(".claude/.credentials.json")).unwrap(), login);
        assert_eq!(fs::read_to_string(profile.join(".codex/auth.json")).unwrap(), login);
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn zhidie_privacy_clear_rejects_junctions() {
        let root = std::env::temp_dir().join(format!("zhidie-privacy-junction-{}", uuid::Uuid::new_v4()));
        let profile = root.join("user");
        let outside = root.join("outside");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("key"), "-----BEGIN PRIVATE KEY-----\nKEEP").unwrap();
        assert!(Command::new("cmd.exe").args(["/c", "mklink", "/J"]).arg(profile.join(".ssh"))
            .arg(&outside).creation_flags(NO_WINDOW).output().unwrap().status.success());
        assert!(privacy_ssh(&profile, None, || Ok(())).is_err());
        assert_eq!(fs::read_to_string(outside.join("key")).unwrap(), "-----BEGIN PRIVATE KEY-----\nKEEP");
        fs::remove_dir(profile.join(".ssh")).unwrap();
        fs::create_dir(profile.join(".ssh")).unwrap();
        let checked_first = profile.join(".ssh").join("a-key");
        fs::write(&checked_first, "-----BEGIN OPENSSH PRIVATE KEY-----\nKEEP").unwrap();
        let snapshot = privacy_ssh(&profile, None, || Ok(())).unwrap().files;
        assert!(Command::new("cmd.exe").args(["/c", "mklink", "/J"]).arg(profile.join(".ssh").join("z-link"))
            .arg(&outside).creation_flags(NO_WINDOW).output().unwrap().status.success());
        assert!(privacy_ssh(&profile, Some(&snapshot), || Ok(())).is_err());
        assert!(checked_first.is_file());
        fs::remove_dir(profile.join(".ssh").join("z-link")).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn zhidie_cleanup_refuses_a_switched_user_before_deleting() {
        let root = std::env::temp_dir().join(format!("zhidie-cleanup-sid-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let file = root.join("keep.txt");
        fs::write(&file, b"new user's data").unwrap();
        let scanned = "S-1-5-21-100-200-300-1001";
        let current = "S-1-5-21-100-200-300-1002";
        let result = cleanup_user(&root, &["desktop".to_owned()], Some(&serde_json::Value::Null), || {
            require_cleanup_sid(scanned, current)
        });
        assert_eq!(result.unwrap_err(), CLEANUP_USER_CHANGED);
        assert_eq!(fs::read(&file).unwrap(), b"new user's data");
        assert!(require_cleanup_sid("", current).is_err());
        assert!(require_cleanup_sid(scanned, scanned).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn result_grant_lets_a_non_owner_open_the_result_like_run_user() {
        let path = std::env::temp_dir().join(format!("zhidie-task-acl-{}.out", std::process::id()));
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

    #[test]
    fn zhidie_cleanup_task_does_not_inherit_other_users_read_access() {
        let root = std::env::temp_dir().join(format!("zhidie-cleanup-task-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let users = "*S-1-5-32-545";
        assert!(Command::new("icacls.exe").arg(&root).args(["/grant", &format!("{users}:(OI)(CI)(RX)")])
            .output().unwrap().status.success());
        let path = root.join("cleanup-task");
        let sid = crate::platform::windows::current_process_user_sid_string().unwrap();
        create_cleanup_task(&path, &sid).unwrap().write_all(b"snapshot").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"snapshot");
        let output = Command::new("icacls.exe").arg(&path).args(["/findsid", users]).output().unwrap();
        assert!(Command::new("icacls.exe").arg(&path).args(["/grant:r", &format!("*{sid}:(F)")])
            .output().unwrap().status.success());
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&root).unwrap();
        assert!(output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("cleanup-task"));
    }

    #[test]
    fn zhidie_system_execution_acls_round_trip() {
        use std::os::windows::fs::OpenOptionsExt;

        let root = std::env::temp_dir().join(format!("zhidie-execution-acl-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let directory = OpenOptions::new().access_mode(0x00060000).share_mode(3)
            .custom_flags(0x02000000 | 0x00200000).open(&root).unwrap();
        let path = root.join("receipt");
        let receipt = OpenOptions::new().read(true).write(true).create_new(true).share_mode(0)
            .access_mode(0xc0060000).custom_flags(0x00200000).open(&path).unwrap();

        let directory_acl = private_file_acl_for_sid(&directory, "S-1-5-18");
        let receipt_acl = private_file_acl_for_sid(&receipt, "S-1-5-18");

        // Restore access through the open handles so an ordinary test user can remove the fixtures.
        private_file_acl(&directory).unwrap();
        private_file_acl(&receipt).unwrap();
        drop(receipt);
        drop(directory);
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&root).unwrap();

        directory_acl.expect("SYSTEM execution directory ACL should verify");
        receipt_acl.expect("SYSTEM execution receipt ACL should verify");
    }

    #[test]
    fn user_handoff_keeps_only_the_original_jobs_remaining_time() {
        assert_eq!(user_timeout(810_000, 300_000).unwrap(), Duration::from_secs(510));
        assert_eq!(user_timeout(810_000, 800_000).unwrap(), Duration::from_secs(10));
        assert!(user_timeout(810_000, 810_000).is_err());
        assert!(user_timeout(810_000, 820_000).is_err());
    }

}
