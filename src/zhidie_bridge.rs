//! The user-session endpoint. The SYSTEM process only maintains its firewall rule.

use hbb_common::{
    anyhow::{anyhow, Context},
    bail,
    config::{Config, LocalConfig},
    log,
    sodiumoxide::{base64, crypto::hash::sha256, utils},
    tokio, ResultType,
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
    Method, Request, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    convert::Infallible,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex, RwLock, RwLockWriteGuard, Weak,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const FW_OPTION: &str = "zhidie-bridge-fw";
const LAN_OPTION: &str = "zhidie-lan-status";
const MAX_BODY: usize = 1024 * 1024;
const MAX_FILE: usize = 256 * 1024;
const MAX_OUTPUT: usize = 64 * 1024;
const MAX_BATCH: usize = 32;
// Headscale ACL（云电脑 → 客户本机只放行 TCP 3774）依赖这个端口；改动时同步 zhidie_platform.py 的策略渲染。
// 端口被占用时直接报错，不退回随机端口，否则云电脑连不上。
const BRIDGE_PORT: u16 = 3774;
const MAX_LIFETIME: Duration = Duration::from_secs(12 * 3600);
const READONLY: &str = "本机桥是只读授权，不能写文件或运行命令";
const REPARSE: u32 = 0x400;
const BACKUP_SEMANTICS: u32 = 0x02000000;
const OPEN_REPARSE_POINT: u32 = 0x00200000;
const SHARE_READ_WRITE: u32 = 3;

pub struct Grant {
    pub peer_id: String,
    pub remote_ip: String,
    pub folders: Vec<String>,
    pub write: bool,
    pub expires_at: Option<SystemTime>,
}

struct Secret(Vec<u8>);
impl Drop for Secret {
    fn drop(&mut self) {
        utils::memzero(&mut self.0);
    }
}

struct Pending {
    tool: String,
    detail: String,
    since: SystemTime,
    reply: mpsc::SyncSender<bool>,
}
#[derive(Default)]
struct Access {
    token: Option<String>,
    pending: BTreeMap<u64, Pending>,
    allowed: HashMap<String, Instant>,
}
struct Session {
    grant: Grant,
    local_ip: IpAddr,
    remote_ip: RwLock<IpAddr>,
    address_checked: Mutex<Option<Instant>>,
    port: u16,
    roots: Vec<PathBuf>,
    forbidden: Vec<PathBuf>,
    _root_handles: Vec<File>,
    deadline: Instant,
    cancelled: AtomicBool,
    stop: tokio::sync::watch::Sender<bool>,
    access: Mutex<Access>,
    approval_timeout: Duration,
    audit_path: PathBuf,
    tokens: Arc<TokenStore>,
    background_account: String,
    stop_all_ms: u64,
    inactive_at_start: Option<(String, String, u64, u64)>,
    /// Record version this session last saw issued; any revoke/expiry since then refuses new issues.
    issue_base: Mutex<Option<(String, String, u64, u64)>>,
    /// Bumped under the access lock whenever the token is replaced or cleared.
    token_epoch: AtomicU64,
}
#[derive(Default)]
struct Global {
    session: Option<Arc<Session>>,
    tray_session: Option<OwnedHandle>,
    hook: Option<fn(&str)>,
    off_reason: String,
}
lazy_static::lazy_static! {
    static ref GLOBAL: Mutex<Global> = Mutex::new(Global::default());
    static ref LIFECYCLE: Mutex<()> = Mutex::new(());
    static ref AUDIT_LOCK: Mutex<()> = Mutex::new(());
    static ref TOKENS: Arc<TokenStore> = Arc::new(TokenStore::new(Config::path("zhidie-bridge-tokens.json")));
    static ref ISSUES: Mutex<HashMap<String, TokenIssue>> = Mutex::new(HashMap::new());
}
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
thread_local! {
    /// Token epoch the tool call on this thread authenticated under; Session::active() refuses
    /// to continue once the token has been rotated or revoked since then.
    static REQUEST_EPOCH: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}
struct RequestEpoch;
impl Drop for RequestEpoch {
    fn drop(&mut self) { REQUEST_EPOCH.with(|epoch| epoch.set(None)); }
}
/// Side effects (write commit, command start, read reply) hold this shared; every token change
/// (store write, rotate, revoke, close) holds it exclusively, so a change is either before the
/// side effect's last check or after the side effect is done, never in between.
static COMMIT: RwLock<()> = RwLock::new(());
thread_local! {
    static FENCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
struct Fence(Option<RwLockWriteGuard<'static, ()>>);
impl Drop for Fence {
    fn drop(&mut self) { if self.0.is_some() { FENCED.with(|fenced| fenced.set(false)); } }
}
/// Exclusive COMMIT for this thread; nested calls on the same thread reuse the outer one.
fn fence() -> Fence {
    if FENCED.with(|fenced| fenced.get()) { return Fence(None); }
    let guard = COMMIT.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    FENCED.with(|fenced| fenced.set(true));
    Fence(Some(guard))
}

#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct TokenFile {
    #[serde(default)]
    stop_all_ms: u64,
    #[serde(default)]
    tokens: BTreeMap<String, TokenRecord>,
}
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct TokenRecord {
    peer_id: String,
    sha256: String,
    fingerprint: String,
    created_ms: u64,
    expires_ms: u64,
    last_used_ms: u64,
    last_action: String,
    state: String,
    cleanup_pending: bool,
    url: String,
    /// Bumped by every revoke, so an issue prepared before it can never reactivate the record.
    #[serde(default)]
    revision: u64,
}
struct TokenCache {
    stamp: Option<(u64, u64)>,
    loaded: bool,
    file: TokenFile,
    flushed: Instant,
}
struct TokenStore {
    path: PathBuf,
    cache: Mutex<TokenCache>,
    background: Arc<Mutex<Vec<BackgroundTask>>>,
}
struct TokenIssue {
    store: Arc<TokenStore>,
    previous: Option<(String, String, u64, u64)>,
    stop_all_ms: u64,
    ttl_ms: u64,
    url: String,
    rotate: bool,
}
struct TokenFileLock(File);
impl TokenFileLock {
    fn acquire(path: &Path) -> ResultType<Self> {
        use winapi::um::{fileapi::LockFileEx, minwinbase::OVERLAPPED};
        if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
        let file = private_token_file(&path.with_extension("json.lock"), true)?;
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        if unsafe { LockFileEx(file.as_raw_handle() as _, 2, 0, 1, 0, &mut overlapped) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self(file))
    }
}
impl Drop for TokenFileLock {
    fn drop(&mut self) {
        use winapi::um::{fileapi::UnlockFileEx, minwinbase::OVERLAPPED};
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        if unsafe { UnlockFileEx(self.0.as_raw_handle() as _, 0, 1, 0, &mut overlapped) } == 0 {
            hbb_common::throttled_log!(Duration::from_secs(60), warn,
                "zhidie bridge token unlock: {}", std::io::Error::last_os_error());
        }
    }
}
fn private_token_file(path: &Path, create: bool) -> ResultType<File> {
    use windows::{core::{Owned, PCWSTR}, Win32::{
        Foundation::{HANDLE, HLOCAL},
        Security::{Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT},
            GetSecurityDescriptorControl, GetSecurityDescriptorDacl, DACL_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED},
    }};
    let file = OpenOptions::new().read(true).write(true).create(create)
        .access_mode(0xC0000000 | 0x00060000).share_mode(7)
        .custom_flags(OPEN_REPARSE_POINT).open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & REPARSE != 0 {
        bail!("令牌文件不允许重解析点");
    }
    let sid = crate::platform::windows::current_process_user_sid_string()?;
    let sddl: Vec<u16> = format!("D:P(A;;FA;;;{sid})").encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut desired = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1, &mut desired, None)?;
        let _desired = Owned::new(HLOCAL(desired.0));
        let mut present = Default::default();
        let mut defaulted = Default::default();
        let mut expected = std::ptr::null_mut();
        GetSecurityDescriptorDacl(desired, &mut present, &mut expected, &mut defaulted)?;
        if !present.as_bool() || expected.is_null() { bail!("令牌文件 ACL 无效"); }
        let handle = HANDLE(file.as_raw_handle());
        SetSecurityInfo(handle, SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None, None, Some(expected), None).ok()?;
        let mut actual = std::ptr::null_mut();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        GetSecurityInfo(handle, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
            None, None, Some(&mut actual), None, Some(&mut descriptor)).ok()?;
        let _descriptor = Owned::new(HLOCAL(descriptor.0));
        let mut control = 0;
        let mut revision = 0;
        GetSecurityDescriptorControl(descriptor, &mut control, &mut revision)?;
        if actual.is_null() || control & SE_DACL_PROTECTED.0 == 0
            || std::slice::from_raw_parts(actual as *const u8, (*actual).AclSize as usize)
                != std::slice::from_raw_parts(expected as *const u8, (*expected).AclSize as usize) {
            bail!("令牌文件 ACL 核验失败");
        }
    }
    Ok(file)
}
fn token_stamp(path: &Path) -> ResultType<Option<(u64, u64)>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some((meta.last_write_time(), meta.file_size()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
fn read_token_file(path: &Path) -> ResultType<TokenFile> {
    let file = match private_token_file(path, false) {
        Ok(file) => file,
        Err(error) if error.downcast_ref::<std::io::Error>()
            .map_or(false, |error| error.kind() == std::io::ErrorKind::NotFound) => return Ok(TokenFile::default()),
        Err(error) => return Err(error),
    };
    let value: TokenFile = serde_json::from_reader(file).map_err(|_| anyhow!("令牌文件格式无效，已拒绝访问"))?;
    for (peer, record) in &value.tokens {
        if peer != &record.peer_id || record.sha256.len() != 64
            || !record.sha256.bytes().all(|byte|byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || record.fingerprint != record.sha256[..8]
            || !matches!(record.state.as_str(), "active" | "revoked" | "expired") {
            bail!("令牌记录格式无效，已拒绝访问");
        }
    }
    Ok(value)
}
fn write_token_file(path: &Path, value: &TokenFile) -> ResultType<()> {
    use winapi::um::winbase::MoveFileExW;
    // winapi 0.3.9 omits ReplaceFileW's BOOL return value.
    #[link(name = "kernel32")]
    extern "system" {
        fn ReplaceFileW(replaced: *const u16, replacement: *const u16, backup: *const u16, flags: u32,
            exclude: *mut std::ffi::c_void, reserved: *mut std::ffi::c_void) -> i32;
    }
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> ResultType<()> {
        let mut file = private_token_file(&temp, true)?;
        serde_json::to_writer(&mut file, value)?;
        file.sync_all()?;
        drop(file);
        let (destination, source) = (wide(path), wide(&temp));
        let replaced = unsafe {
            if path.exists() {
                ReplaceFileW(destination.as_ptr(), source.as_ptr(), std::ptr::null(), 0,
                    std::ptr::null_mut(), std::ptr::null_mut())
            } else { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0) }
        };
        if replaced == 0 { return Err(std::io::Error::last_os_error().into()); }
        Ok(())
    })();
    if let Err(error) = fs::remove_file(&temp) {
        if error.kind() != std::io::ErrorKind::NotFound {
            hbb_common::throttled_log!(Duration::from_secs(60), warn,
                "zhidie bridge token temporary file: {error}");
        }
    }
    result
}
fn merge_token_usage(disk: &mut TokenFile, memory: &TokenFile) {
    for (peer, old) in &memory.tokens {
        if let Some(record) = disk.tokens.get_mut(peer).filter(|record| record.sha256 == old.sha256) {
            if old.last_used_ms != 0 && old.last_used_ms >= record.last_used_ms {
                record.last_used_ms = old.last_used_ms;
                record.last_action = old.last_action.clone();
            }
        }
    }
}
impl TokenStore {
    fn new(path: PathBuf) -> Self {
        Self { path, background: Arc::default(), cache: Mutex::new(TokenCache {
            stamp: None, loaded: false, file: TokenFile::default(), flushed: Instant::now(),
        }) }
    }
    fn refresh(&self, cache: &mut TokenCache, force: bool) -> ResultType<()> {
        if !force && cache.loaded && token_stamp(&self.path)? == cache.stamp { return Ok(()); }
        let _lock = TokenFileLock::acquire(&self.path)?;
        let mut file = read_token_file(&self.path)?;
        merge_token_usage(&mut file, &cache.file);
        cache.file = file;
        cache.stamp = token_stamp(&self.path)?;
        cache.loaded = true;
        Ok(())
    }
    fn snapshot(&self) -> ResultType<TokenFile> {
        let mut cache = self.cache.lock().unwrap();
        self.refresh(&mut cache, false)?;
        Ok(cache.file.clone())
    }
    fn snapshot_fresh(&self) -> ResultType<TokenFile> {
        // Atomic replacements can share a timestamp and size; authorization must still reload.
        let mut cache = self.cache.lock().unwrap();
        self.refresh(&mut cache, true)?;
        Ok(cache.file.clone())
    }
    fn update<T>(&self, edit: impl FnOnce(&mut TokenFile) -> ResultType<T>) -> ResultType<T> {
        let _fence = fence();
        let mut cache = self.cache.lock().unwrap();
        let _lock = TokenFileLock::acquire(&self.path)?;
        let mut file = read_token_file(&self.path)?;
        let before = file.clone();
        merge_token_usage(&mut file, &cache.file);
        let result = edit(&mut file)?;
        if file != before { write_token_file(&self.path, &file)?; }
        cache.file = file;
        cache.stamp = token_stamp(&self.path)?;
        cache.loaded = true;
        cache.flushed = Instant::now();
        Ok(result)
    }
    fn used(&self, peer: &str, hash: &str, action: &str) -> ResultType<()> {
        let mut cache = self.cache.lock().unwrap();
        self.refresh(&mut cache, false)?;
        let record = cache.file.tokens.get_mut(peer).ok_or_else(|| anyhow!("令牌记录不存在"))?;
        valid_token_record(record, hash, unix_ms(SystemTime::now()))?;
        record.last_used_ms = unix_ms(SystemTime::now());
        record.last_action = action.to_owned();
        let flush = cache.flushed.elapsed() >= Duration::from_secs(60);
        drop(cache);
        if flush { self.update(|_| Ok(()))?; }
        Ok(())
    }
    fn audit(&self, event: &str, record: Option<&TokenRecord>, ok: bool) {
        audit(&self.path.with_file_name("zhidie-bridge-audit.jsonl"), "", event,
            json!({"action":event,"peer_id":record.map(|r|r.peer_id.as_str()),
                "fingerprint":record.map(|r|r.fingerprint.as_str()),"path":""}),
            "auto", ok, None, None);
    }
}
fn token_hash(token: &[u8]) -> String {
    sha256::hash(token).0.iter().map(|byte| format!("{byte:02x}")).collect()
}
pub fn token_ttl_ms(ttl: &str) -> ResultType<u64> {
    let hours = match ttl {
        "1h" => 1, "1d" => 24, "7d" => 7 * 24, "30d" => 30 * 24,
        _ => bail!("令牌有效期只允许 1h、1d、7d、30d"),
    };
    Ok(hours * 3600 * 1000)
}
fn record_version(record: &TokenRecord) -> (String, String, u64, u64) {
    (record.sha256.clone(), record.state.clone(), record.created_ms, record.revision)
}
fn valid_token_record(record: &TokenRecord, hash: &str, now: u64) -> ResultType<()> {
    if record.state != "active" { bail!("令牌已作废"); }
    if now >= record.expires_ms { bail!("令牌已到期"); }
    if !utils::memcmp(record.sha256.as_bytes(), hash.as_bytes()) { bail!("令牌不匹配"); }
    Ok(())
}
fn session_url(session: &Session) -> String {
    format!("{}:{}", session.local_ip, session.port)
}
pub fn prepare_token(peer_id: &str, ttl: &str, rotate: bool) -> ResultType<()> {
    let ttl_ms = token_ttl_ms(ttl)?;
    let session = GLOBAL.lock().unwrap().session.clone().ok_or_else(|| anyhow!("请先开启本机桥"))?;
    let issue = prepare_issue(&session, peer_id, ttl_ms, rotate)?;
    ISSUES.lock().unwrap().insert(peer_id.to_owned(), issue);
    Ok(())
}
fn prepare_issue(session: &Session, peer_id: &str, ttl_ms: u64, rotate: bool) -> ResultType<TokenIssue> {
    session.active()?;
    if session.grant.peer_id != peer_id { bail!("请先开启本机桥"); }
    let file = session.tokens.snapshot_fresh()?;
    if file.stop_all_ms != session.stop_all_ms { bail!("本机桥已全部关闭，请重新开启"); }
    let previous = file.tokens.get(peer_id).map(record_version);
    // A revoke between this session's start (or its last issue) and now bumps the revision.
    if previous != *session.issue_base.lock().unwrap() { bail!("令牌授权已变化，请重新开启本机桥"); }
    Ok(TokenIssue { store: session.tokens.clone(), previous, stop_all_ms: file.stop_all_ms,
        ttl_ms, url: session_url(session), rotate })
}
pub fn cancel_token_issue(peer_id: &str) {
    ISSUES.lock().unwrap().remove(peer_id);
}
fn grant_token(peer_id: &str, hash: String, issue: &TokenIssue) -> ResultType<TokenRecord> {
    let now = unix_ms(SystemTime::now());
    let record = issue.store.update(|file| {
        if file.stop_all_ms != issue.stop_all_ms
            || file.tokens.get(peer_id).map(record_version) != issue.previous {
            bail!("令牌授权已变化，请重新开启本机桥");
        }
        let record = TokenRecord { peer_id: peer_id.into(), fingerprint: hash[..8].into(), sha256: hash,
            created_ms: now, expires_ms: now.saturating_add(issue.ttl_ms), last_used_ms: 0,
            last_action: String::new(), state: "active".into(), cleanup_pending: false, url: issue.url.clone(),
            revision: file.tokens.get(peer_id).map_or(0, |old| old.revision) };
        file.tokens.insert(peer_id.into(), record.clone());
        Ok(record)
    })?;
    issue.store.audit(if issue.rotate { "rotate" } else { "grant" }, Some(&record), true);
    Ok(record)
}
fn expire_tokens(store: &TokenStore) -> ResultType<()> {
    let now = unix_ms(SystemTime::now());
    if !store.snapshot()?.tokens.values().any(|record|record.state == "active" && now >= record.expires_ms) {
        return Ok(());
    }
    let expired = store.update(|file| {
        let mut expired = Vec::new();
        for record in file.tokens.values_mut() {
            if record.state == "active" && now >= record.expires_ms {
                record.state = "expired".into();
                record.cleanup_pending = false;
                expired.push(record.clone());
            }
        }
        Ok(expired)
    })?;
    for record in expired { store.audit("expire", Some(&record), true); }
    Ok(())
}
fn stop_all_tokens(store: &TokenStore) -> ResultType<()> {
    let _fence = fence();
    let update = store.update(|file| {
        let generation = file.stop_all_ms;
        file.stop_all_ms = unix_ms(SystemTime::now()).max(file.stop_all_ms.saturating_add(1));
        for record in file.tokens.values_mut() {
            record.state = "revoked".into();
            record.cleanup_pending = false;
            record.revision = record.revision.saturating_add(1);
        }
        Ok((generation, file.tokens.values().cloned().collect::<Vec<_>>()))
    });
    stop_background_tasks(store, None);
    // The emergency stop still reaches tasks held by another process when the token file can't be written.
    if update.is_err() {
        if let Ok(file) = store.snapshot() { let _ = signal_background_stop(store, file.stop_all_ms); }
    }
    let (generation, records) = update?;
    let signalled = signal_background_stop(store, generation);
    store.audit("stop_all", None, true);
    for record in records { store.audit("revoke", Some(&record), true); }
    signalled
}
pub fn stop_all_from_any_process() -> ResultType<()> {
    stop_all_tokens(&TOKENS)
}
pub fn stop_all() -> ResultType<()> {
    ISSUES.lock().unwrap().clear();
    stop_all_from_any_process()?;
    disable("已关闭全部本机桥");
    token_maintenance()?;
    Ok(())
}
fn revoke_token(store: &TokenStore, peer_id: &str) -> ResultType<()> {
    let _fence = fence();
    let record = store.update(|file| {
        let record = file.tokens.get_mut(peer_id).ok_or_else(|| anyhow!("令牌记录不存在"))?;
        record.state = "revoked".into();
        record.cleanup_pending = false;
        record.revision = record.revision.saturating_add(1);
        Ok(record.clone())
    })?;
    stop_background_tasks(store, Some(peer_id));
    store.audit("revoke", Some(&record), true);
    Ok(())
}
pub fn token_revoke(peer_id: &str) -> ResultType<()> {
    ISSUES.lock().unwrap().remove(peer_id);
    revoke_token(&TOKENS, peer_id)?;
    let session = GLOBAL.lock().unwrap().session.clone();
    if let Some(session) = session.filter(|session| session.grant.peer_id == peer_id) {
        disable_session(&session, "令牌已作废");
    }
    token_maintenance()?;
    Ok(())
}

pub fn revoke_peer_lease(peer_id: &str, reason: &str) -> ResultType<()> {
    ISSUES.lock().unwrap().remove(peer_id);
    let session = GLOBAL.lock().unwrap().session.clone();
    if let Some(session) = session.filter(|session| session.grant.peer_id == peer_id) {
        disable_session(&session, reason);
    }
    let result = TOKENS.update(|file| {
        let record = file.tokens.get_mut(peer_id).ok_or_else(|| anyhow!("令牌记录不存在"))?;
        record.state = "revoked".into();
        record.cleanup_pending = false;
        record.revision = record.revision.saturating_add(1);
        Ok(())
    });
    stop_background_tasks(&TOKENS, Some(peer_id));
    audit(&Config::path("zhidie-bridge-audit.jsonl"), "", "lease_revoke",
        json!({"peer_id":peer_id}), "auto", result.is_ok(), None, Some(reason));
    result
}
pub fn cleanup_record(peer_id: &str) -> ResultType<Option<String>> {
    if !TOKENS.path.try_exists()? { return Ok(None); }
    Ok(TOKENS.snapshot()?.tokens.get(peer_id).filter(|r|r.cleanup_pending).map(|r|r.sha256.clone()))
}
pub fn cleanup_done(peer_id: &str, hash: &str, ok: bool) -> ResultType<()> {
    let record = TOKENS.update(|file| {
        let Some(record) = file.tokens.get_mut(peer_id).filter(|r|r.sha256 == hash) else { return Ok(None); };
        if ok { record.cleanup_pending = false; }
        Ok(Some(record.clone()))
    })?;
    TOKENS.audit("cleanup", record.as_ref(), ok);
    Ok(())
}
fn token_session_check(session: &Session) -> ResultType<()> {
    let file = session.tokens.snapshot()?;
    if file.stop_all_ms != session.stop_all_ms { bail!("已关闭全部本机桥"); }
    if let Some(record) = file.tokens.get(&session.grant.peer_id) {
        if record.state != "active" || unix_ms(SystemTime::now()) >= record.expires_ms {
            // A new listener can be waiting for a replacement of an already inactive token.
            if session.inactive_at_start.as_ref() != Some(&record_version(record)) {
                bail!("令牌已作废或到期");
            }
        }
    }
    Ok(())
}
fn token_maintenance() -> ResultType<()> {
    TOKENS.snapshot_fresh()?;
    expire_tokens(&TOKENS)?;
    let flush = TOKENS.cache.lock().unwrap().flushed.elapsed() >= Duration::from_secs(60);
    if flush { TOKENS.update(|_| Ok(()))?; }
    let session = GLOBAL.lock().unwrap().session.clone();
    if let Some(session) = session {
        if token_session_check(&session).is_err() { disable_session(&session, "令牌已作废或到期"); }
    }
    Ok(())
}
pub fn start_token_monitor() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) { return; }
    if let Err(error) = std::thread::Builder::new().name("zhidie-bridge-tokens".into()).spawn(|| loop {
        if let Err(error) = token_maintenance() {
            let session = GLOBAL.lock().unwrap().session.clone();
            if let Some(session) = session { disable_session(&session, "无法读取令牌记录"); }
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie bridge tokens: {error}");
        }
        std::thread::sleep(Duration::from_secs(5));
    }) {
        STARTED.store(false, Ordering::Release);
        hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie bridge token monitor: {error}");
    }
}
pub fn tokens_json() -> String {
    let result = (|| -> ResultType<Value> {
        expire_tokens(&TOKENS)?;
        let file = TOKENS.snapshot()?;
        let session = GLOBAL.lock().unwrap().session.clone();
        Ok(json!(file.tokens.values().map(|record| json!({
            "peer_id":record.peer_id,"state":record.state,"fingerprint":record.fingerprint,
            "created_ms":record.created_ms,"expires_ms":record.expires_ms,"last_used_ms":record.last_used_ms,
            "last_action":record.last_action,"cleanup_pending":record.cleanup_pending,
            "listening":session.as_ref().map_or(false, |s|s.grant.peer_id == record.peer_id && s.active().is_ok())
        })).collect::<Vec<_>>()))
    })();
    match result { Ok(value) => value.to_string(), Err(error) => json!({"error":error.to_string()}).to_string() }
}

pub fn anything_to_stop() -> bool {
    let on = GLOBAL.lock().unwrap().session.is_some();
    anything_to_stop_for(on || tray_session_exists(), &TOKENS)
}

fn anything_to_stop_for(on: bool, store: &TokenStore) -> bool {
    on || store.snapshot_fresh().map_or(true, |file| {
        let now = unix_ms(SystemTime::now());
        file.tokens
            .values()
            .any(|record| record.state == "active" && record.expires_ms > now)
            || background_event_exists(store, file.stop_all_ms)
    })
}

fn tray_session_name() -> Vec<u16> {
    crate::platform::wide_string(&format!("Local\\{}_zhidie_bridge_session", crate::get_app_name()))
}

fn mark_tray_session() -> Option<OwnedHandle> {
    use winapi::um::synchapi::CreateEventW;
    let name = tray_session_name();
    let handle = unsafe { CreateEventW(std::ptr::null_mut(), 0, 0, name.as_ptr()) };
    if handle.is_null() {
        log::warn!("zhidie bridge tray status: {}", std::io::Error::last_os_error());
        return None;
    }
    Some(unsafe { OwnedHandle::from_raw_handle(handle as _) })
}

fn tray_session_exists() -> bool {
    use winapi::{
        shared::winerror::ERROR_FILE_NOT_FOUND,
        um::{synchapi::OpenEventW, winnt::SYNCHRONIZE},
    };
    let name = tray_session_name();
    let handle = unsafe { OpenEventW(SYNCHRONIZE, 0, name.as_ptr()) };
    if handle.is_null() {
        return std::io::Error::last_os_error().raw_os_error() != Some(ERROR_FILE_NOT_FOUND as i32);
    }
    drop(unsafe { OwnedHandle::from_raw_handle(handle as _) });
    true
}

fn unix_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}
fn tailnet_ip(value: &str) -> Option<IpAddr> {
    let ip: Ipv4Addr = value.parse().ok()?;
    (ip.octets()[..2] == [100, 88]).then_some(IpAddr::V4(ip))
}
fn on_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> ResultType<T> {
    std::thread::Builder::new()
        .name("zhidie-bridge-ipc".into())
        .spawn(work)?
        .join()
        .map_err(|_| anyhow!("本机桥 IPC 线程失败"))
}
fn lan_status() -> ResultType<Value> {
    let options = on_thread(crate::ipc::get_options)?;
    Ok(serde_json::from_str(
        options.get(LAN_OPTION).map(String::as_str).unwrap_or("{}"),
    )?)
}
fn firewall_option(value: String) -> ResultType<()> {
    on_thread(move || crate::ipc::set_option(FW_OPTION, &value))
}
fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}
fn normal_syntax(path: &str) -> ResultType<PathBuf> {
    let bytes = path.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !matches!(bytes[2], b'\\' | b'/')
        || path[2..].contains(':')
        || path.contains('\0')
        || path.starts_with("\\\\")
        || path.starts_with("//")
    {
        bail!("只允许普通盘符开头的绝对路径，不允许 UNC、设备路径或 ADS");
    }
    for part in path[3..].split(['\\', '/']) {
        if part == ".."
            || part == "."
            || part.ends_with([' ', '.'])
            || part.chars().any(|ch| ch < ' ' || "<>\"|?*".contains(ch))
        {
            bail!("路径含有不允许的组件（包括 ..）");
        }
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        {
            bail!("不允许 Windows 设备名称");
        }
    }
    Ok(PathBuf::from(path.replace('/', "\\")))
}
fn from_final(path: PathBuf) -> ResultType<PathBuf> {
    let text = path
        .to_str()
        .ok_or_else(|| anyhow!("路径不是有效 Unicode"))?;
    let text = text.strip_prefix(r"\\?\").unwrap_or(text);
    normal_syntax(text)
}
fn resolve(path: &Path) -> ResultType<PathBuf> {
    let mut ancestor = path.to_path_buf();
    let mut rest = Vec::new();
    loop {
        match fs::symlink_metadata(&ancestor) {
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                rest.push(
                    ancestor
                        .file_name()
                        .ok_or_else(|| anyhow!("找不到路径祖先"))?
                        .to_os_string(),
                );
                if !ancestor.pop() {
                    bail!("找不到路径祖先");
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    let mut resolved = from_final(fs::canonicalize(ancestor)?)?;
    for part in rest.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}
fn within(path: &Path, root: &Path) -> bool {
    let mut parts = path.components();
    root.components().all(|part| {
        parts
            .next()
            .map(|other| {
                let a: Vec<u16> = other.as_os_str().encode_wide().collect();
                let b: Vec<u16> = part.as_os_str().encode_wide().collect();
                unsafe {
                    winapi::um::stringapiset::CompareStringOrdinal(
                        a.as_ptr(),
                        a.len() as i32,
                        b.as_ptr(),
                        b.len() as i32,
                        1,
                    ) == 2
                }
            })
            .unwrap_or(false)
    })
}
fn forbidden_paths() -> ResultType<Vec<PathBuf>> {
    let home = std::env::var("USERPROFILE").context("无法确定用户目录")?;
    let mut paths = vec![PathBuf::from(&home)];
    let mut add = |name: &str, fallback: &str| {
        paths.push(PathBuf::from(
            std::env::var(name).unwrap_or_else(|_| fallback.into()),
        ));
    };
    add("WINDIR", r"C:\Windows");
    add("ProgramFiles", r"C:\Program Files");
    add("ProgramFiles(x86)", r"C:\Program Files (x86)");
    add("ProgramW6432", r"C:\Program Files");
    add("ProgramData", r"C:\ProgramData");
    for name in [
        ".ssh",
        ".codex",
        ".claude",
        r"AppData\Local\Google\Chrome\User Data",
        r"AppData\Local\Microsoft\Edge\User Data",
        r"AppData\Roaming\Mozilla\Firefox\Profiles",
    ] {
        paths.push(Path::new(&home).join(name));
    }
    paths.push(Config::path(""));
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        paths.push(Path::new(&local).join(r"Google\Chrome\User Data"));
        paths.push(Path::new(&local).join(r"Microsoft\Edge\User Data"));
    }
    if let Ok(roaming) = std::env::var("APPDATA") {
        paths.push(Path::new(&roaming).join(r"Mozilla\Firefox\Profiles"));
    }
    paths
        .into_iter()
        .map(|path| {
            let text = path
                .to_str()
                .ok_or_else(|| anyhow!("禁区路径不是 Unicode"))?;
            resolve(&normal_syntax(text)?)
        })
        .collect()
}
fn check_folder(path: &str, forbidden: &[PathBuf]) -> ResultType<PathBuf> {
    let path = resolve(&normal_syntax(path)?)?;
    if !path.is_dir() {
        bail!("授权路径必须是已存在的文件夹");
    }
    if path.parent().is_none() {
        bail!("不能授权整个盘根目录");
    }
    // The user root is forbidden itself and as an ancestor, but its normal children are selectable.
    if forbidden
        .iter()
        .enumerate()
        .any(|(index, blocked)| within(blocked, &path) || (index != 0 && within(&path, blocked)))
    {
        bail!("不能授权系统、敏感目录或包含它们的祖先目录");
    }
    Ok(path)
}
pub fn validate_folder(path: &str) -> Result<String, String> {
    let result = forbidden_paths().and_then(|blocked| check_folder(path, &blocked));
    if let Err(error) = &result {
        audit(
            &Config::path("zhidie-bridge-audit.jsonl"),
            "",
            "validate_folder",
            json!({"path":path}),
            "out_of_scope",
            false,
            None,
            Some(&error.to_string()),
        );
    }
    result
        .map(|path| path.to_string_lossy().into_owned())
        .map_err(|error| format!("无法授权此文件夹：{error}"))
}
fn final_path(file: &File) -> ResultType<PathBuf> {
    use winapi::um::fileapi::GetFinalPathNameByHandleW;
    let mut buffer = vec![0u16; 32768];
    let count = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle() as _,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    };
    if count == 0 || count as usize >= buffer.len() {
        return Err(std::io::Error::last_os_error().into());
    }
    from_final(PathBuf::from(String::from_utf16(
        &buffer[..count as usize],
    )?))
}
fn open_dir(path: &Path) -> ResultType<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_WRITE)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_dir() || metadata.file_attributes() & REPARSE != 0 {
        bail!("不允许目录联接或重解析点");
    }
    Ok(file)
}
impl Session {
    fn remote_ip(&self) -> IpAddr { *self.remote_ip.read().unwrap() }
    /// Runs a side effect only while the request's token is still current; token changes wait.
    /// Never call with the access lock held or from inside another commit.
    fn commit<T>(&self, effect: impl FnOnce() -> ResultType<T>) -> ResultType<T> {
        let _shared = COMMIT.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.active()?;
        effect()
    }
    fn active(&self) -> ResultType<()> {
        token_session_check(self)?;
        if REQUEST_EPOCH.with(|epoch| epoch.get()).map_or(false, |epoch| epoch != self.token_epoch.load(Ordering::Acquire)) {
            bail!("令牌已更换或作废，本次操作已取消");
        }
        if self.cancelled.load(Ordering::Acquire)
            || Instant::now() >= self.deadline
            || self
                .grant
                .expires_at
                .map(|time| SystemTime::now() >= time)
                .unwrap_or(false)
        {
            bail!("本机桥已关闭或授权已到期");
        }
        Ok(())
    }
    fn check(&self, path: &Path) -> ResultType<()> {
        if !self.roots.iter().any(|root| within(path, root))
            || self
                .forbidden
                .iter()
                .skip(1)
                .any(|blocked| within(path, blocked))
        {
            bail!("路径越出授权文件夹或位于禁区");
        }
        Ok(())
    }
    fn path(&self, text: &str) -> ResultType<PathBuf> {
        let path = resolve(&normal_syntax(text)?)?;
        self.check(&path)?;
        Ok(path)
    }
    fn checked_file(&self, path: &Path) -> ResultType<File> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_WRITE)
            .open(path)?;
        self.check(&final_path(&file)?)?;
        if !file.metadata()?.is_file() {
            bail!("路径不是普通文件");
        }
        single_link(&file)?;
        Ok(file)
    }
    fn pin_parent(&self, path: &Path) -> ResultType<Vec<File>> {
        let parent = path.parent().ok_or_else(|| anyhow!("路径没有父目录"))?;
        let root = self
            .roots
            .iter()
            .find(|root| within(parent, root))
            .ok_or_else(|| anyhow!("不允许修改授权根本身"))?;
        let mut current = root.clone();
        let mut handles = Vec::new();
        let relative = parent.strip_prefix(root)?;
        for part in std::iter::once(Component::CurDir).chain(relative.components()) {
            if part != Component::CurDir {
                current.push(part);
            }
            let handle = open_dir(&current)?;
            self.check(&final_path(&handle)?)?;
            handles.push(handle);
        }
        Ok(handles)
    }
    fn close(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.stop.send_replace(true);
        let fenced = fence();
        let mut access = self.access.lock().unwrap();
        access.token = None;
        access.allowed.clear();
        access.pending.clear();
        self.token_epoch.fetch_add(1, Ordering::AcqRel);
        drop(access);
        drop(fenced);
        if let Err(error) = self.tokens.update(|_| Ok(())) {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie bridge token flush: {error}");
        }
    }
}

fn audit(
    path: &Path,
    ip: &str,
    tool: &str,
    fields: Value,
    decision: &str,
    ok: bool,
    exit_code: Option<i64>,
    error: Option<&str>,
) {
    let _lock = AUDIT_LOCK.lock().unwrap();
    let result = (|| -> ResultType<()> {
        let _file_lock = TokenFileLock::acquire(path)?;
        let mut record = json!({"ts":unix_ms(SystemTime::now()),"ip":ip,"tool":tool,
            "decision":decision,"ok":ok,"exit_code":exit_code,"error":error});
        if let Some(fields) = fields.as_object() {
            for (key, value) in fields {
                record[key] = value.clone();
            }
        }
        let mut line = serde_json::to_vec(&record)?;
        line.push(b'\n');
        if fs::metadata(path)
            .map(|meta| meta.len() + line.len() as u64 > 5 * 1024 * 1024)
            .unwrap_or(false)
        {
            let backup = path.with_file_name("zhidie-bridge-audit.jsonl.1");
            match fs::remove_file(&backup) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            fs::rename(path, backup)?;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(&line)?;
        Ok(())
    })();
    if let Err(error) = result {
        hbb_common::throttled_log!(
            Duration::from_secs(60),
            warn,
            "zhidie bridge audit: {error}"
        );
    }
}
fn audit_auth(session: &Session, ip: IpAddr, reason: &str) {
    audit_request(session, ip, "http", "", None, Some(reason));
}

pub fn set_off_hook(hook: fn(&str)) {
    GLOBAL.lock().unwrap().hook = Some(hook);
}
fn take_off(reason: &str) -> Option<(String, Option<fn(&str)>)> {
    let mut global = GLOBAL.lock().unwrap();
    let session = global.session.take()?;
    global.tray_session = None;
    session.close();
    global.off_reason = reason.to_owned();
    audit(
        &session.audit_path,
        &session.remote_ip().to_string(),
        "disable",
        json!({}),
        "auto",
        true,
        None,
        Some(reason),
    );
    Some((session.grant.peer_id.clone(), None))
}
fn off_callback(off: Option<(String, Option<fn(&str)>)>) {
    if let Some((peer, Some(hook))) = off {
        hook(&peer);
    }
}
pub fn disable(reason: &str) {
    let off;
    {
        let _guard = LIFECYCLE.lock().unwrap();
        off = take_off(reason);
        if let Err(error) = firewall_option(String::new()) {
            log::warn!("zhidie bridge clear firewall option: {error}");
        }
    }
    off_callback(off);
}
fn disable_session(session: &Arc<Session>, reason: &str) {
    let off;
    {
        let _guard = LIFECYCLE.lock().unwrap();
        if !GLOBAL
            .lock()
            .unwrap()
            .session
            .as_ref()
            .map(|current| Arc::ptr_eq(current, session))
            .unwrap_or(false)
        {
            return;
        }
        off = take_off(reason);
        if let Err(error) = firewall_option(String::new()) {
            log::warn!("zhidie bridge clear firewall option: {error}");
        }
    }
    off_callback(off);
}
pub fn enable(grant: Grant) -> ResultType<u16> {
    expire_tokens(&TOKENS)?;
    let guard = LIFECYCLE.lock().unwrap();
    let off = take_off("重新授权");
    let result = (|| {
        firewall_option(String::new())?;
        if crate::platform::is_root() {
            bail!("本机桥不能以 SYSTEM 身份运行");
        }
        // Commands the cloud PC asks for would run with this process's token.
        if crate::platform::windows::is_elevated(None).unwrap_or(true) {
            bail!("知迭正以管理员身份运行，开启本机桥会让云电脑上的命令也以管理员权限执行。请以普通方式重新打开知迭后再开启");
        }
        if grant.peer_id.is_empty() || grant.folders.is_empty() {
            bail!("必须指定云电脑和至少一个授权文件夹");
        }
        let remote =
            tailnet_ip(&grant.remote_ip).ok_or_else(|| anyhow!("云电脑 IP 必须是 100.88.x.y"))?;
        let status = lan_status()?;
        let local = status["ip"]
            .as_str()
            .and_then(tailnet_ip)
            .ok_or_else(|| anyhow!("本机没有知迭局域网 IP"))?;
        if status["state"] != "Running" || !peer_online(&status, &grant.remote_ip) {
            bail!("知迭局域网或云电脑未连接");
        }
        let forbidden = forbidden_paths()?;
        let roots = grant
            .folders
            .iter()
            .map(|folder| check_folder(folder, &forbidden))
            .collect::<ResultType<Vec<_>>>()?;
        let session = new_session(
            grant,
            local,
            remote,
            roots,
            forbidden,
            BRIDGE_PORT,
            Duration::from_secs(120),
            Config::path("zhidie-bridge-audit.jsonl"),
        )?;
        let port = session.port;
        GLOBAL.lock().unwrap().session = Some(session.clone());
        GLOBAL.lock().unwrap().off_reason.clear();
        if let Err(error) = heartbeat(&session) {
            session.close();
            GLOBAL.lock().unwrap().session = None;
            return Err(error);
        }
        let monitored = session.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("zhidie-bridge-monitor".into())
            .spawn(move || monitor(monitored))
        {
            session.close();
            GLOBAL.lock().unwrap().session = None;
            firewall_option(String::new())?;
            return Err(error.into());
        }
        // The tray runs in a separate process, including before a token is issued.
        GLOBAL.lock().unwrap().tray_session = mark_tray_session();
        Ok(port)
    })();
    if let Err(error) = &result {
        audit(
            &Config::path("zhidie-bridge-audit.jsonl"),
            "",
            "enable",
            json!({}),
            "out_of_scope",
            false,
            None,
            Some(&error.to_string()),
        );
    }
    drop(guard);
    off_callback(off);
    result
}
pub fn set_token(peer_id: &str, token: String) -> ResultType<()> {
    let secret = Secret(token.into_bytes());
    if secret.0.len() > 4096 {
        bail!("token 太长");
    }
    let text = std::str::from_utf8(&secret.0)?;
    let decoded = base64::decode(text, base64::Variant::UrlSafeNoPadding)
        .or_else(|_| base64::decode(text, base64::Variant::UrlSafe))
        .map(Secret)
        .map_err(|_| anyhow!("token 必须是 base64url"))?;
    if decoded.0.len() < 32 {
        bail!("token 解码后必须至少 32 字节");
    }
    let hash = token_hash(&secret.0);
    drop(decoded);
    drop(secret);
    let issue = ISSUES.lock().unwrap().remove(peer_id).ok_or_else(|| anyhow!("令牌签发已取消"))?;
    // The rotated record and the session's new token become current together. Lock order is
    // GLOBAL before COMMIT (take_off closes the session under GLOBAL).
    let global = GLOBAL.lock().unwrap();
    let _fence = fence();
    let record = match grant_token(peer_id, hash.clone(), &issue) {
        Ok(record) => record,
        Err(error) => {
            issue.store.update(|file| {
                let now = unix_ms(SystemTime::now());
                let record = file.tokens.entry(peer_id.into()).or_insert_with(|| TokenRecord {
                    peer_id: peer_id.into(), sha256: hash.clone(), fingerprint: hash[..8].into(),
                    created_ms: now, expires_ms: now.saturating_add(issue.ttl_ms), last_used_ms: 0,
                    last_action: String::new(), state: "revoked".into(), cleanup_pending: false, url: issue.url.clone(),
                    revision: 0,
                });
                Ok(())
            })?;
            return Err(error);
        }
    };
    if let Some(session) = global.session.as_ref()
        .filter(|session| session.grant.peer_id == peer_id && session_url(session) == record.url) {
        *session.issue_base.lock().unwrap() = Some(record_version(&record));
        install_token(session, record.sha256);
    }
    Ok(())
}
fn install_token(session: &Session, hash: String) {
    let _fence = fence();
    let mut access = session.access.lock().unwrap();
    if access.token.as_deref() != Some(hash.as_str()) {
        // Requests made with the replaced token must not run after a late approval.
        access.pending.clear();
        access.allowed.clear();
        session.token_epoch.fetch_add(1, Ordering::AcqRel);
    }
    access.token = Some(hash);
}
pub fn status_json() -> String {
    // After a switch of 知迭 account in this app, the panel shows only the signed-in account's tasks;
    // the tray's emergency stop still covers all of them.
    let account = LocalConfig::get_option("access_token");
    let tasks = if account.is_empty() { Vec::new() } else {
        background_list_for_account(&TOKENS, &token_hash(account.as_bytes()))
    };
    // Any account's running task keeps the "close all bridges" switch on screen.
    let running = TOKENS.background.lock().unwrap().iter().any(BackgroundTask::running);
    let global = GLOBAL.lock().unwrap();
    if let Some(session) = &global.session {
        json!({"on":true,"ready":session.active().is_ok() && session_token_ready(session),
            "peer_id":session.grant.peer_id,"remote_ip":session.remote_ip().to_string(),"local_ip":session.local_ip.to_string(),
            "port":session.port,"folders":session.roots,"write":session.grant.write,
            "remaining_secs":session.grant.expires_at.map(|_|session.deadline.saturating_duration_since(Instant::now()).as_secs()),
            "off_reason":global.off_reason,"background_tasks":tasks,"background_running":running}).to_string()
    } else {
        json!({"on":false,"ready":false,"peer_id":"","remote_ip":"","local_ip":"","port":0,
            "folders":[],"write":false,"remaining_secs":null,"off_reason":global.off_reason,
            "background_tasks":tasks,"background_running":running})
        .to_string()
    }
}
pub fn pending_json() -> String {
    let global = GLOBAL.lock().unwrap();
    let Some(session) = &global.session else {
        return "[]".into();
    };
    let access = session.access.lock().unwrap();
    json!(access
        .pending
        .iter()
        .map(|(id, p)| {
            let (installs, elevates) = command_risks(&p.tool, &p.detail);
            json!({"id":id,"tool":p.tool,"detail":p.detail,"since_ms":unix_ms(p.since),
                "installs":installs,"elevates":elevates})
        })
        .collect::<Vec<_>>())
    .to_string()
}
/// What the approval prompt flags for a command: (installs software, asks for administrator rights).
/// A hint for the user only; the command itself is what they read and approve.
fn command_risks(tool: &str, detail: &str) -> (bool, bool) {
    if !matches!(tool, "run_command" | "start_background") {
        return (false, false);
    }
    let command = detail.rsplit_once("\n工作目录：").map_or(detail, |(command, _)| command).to_lowercase();
    let squeezed = command.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut words = squeezed.split(|c: char| c.is_whitespace() || ";|&(){}'\"`".contains(c));
    let elevates = squeezed.contains("runas") || words.any(|word| matches!(word, "sudo" | "gsudo" | "sudo.exe"));
    const INSTALLERS: &[&str] = &[
        "winget install", "winget upgrade", "choco install", "choco upgrade", "scoop install",
        "msiexec", "install-module", "install-package", "install-script", "add-appxpackage",
        "pip install", "pip3 install", "conda install", "npm install -g", "npm i -g", "pnpm add -g",
        "rustup", "setup.exe", "installer", ".msi",
    ];
    (INSTALLERS.iter().any(|pattern| squeezed.contains(pattern)), elevates)
}

/// Background starts and commands that ask for admin rights are confirmed one by one: the
/// "allow for 10 minutes" window never covers them.
fn asks_each_time(tool: &str, detail: &str) -> bool {
    tool == "start_background" || command_risks(tool, detail).1
}

fn decide_for(session: &Session, id: u64, decision: &str) -> bool {
    if !matches!(decision, "allow" | "deny" | "allow_10m") || session.active().is_err() {
        return false;
    }
    let mut access = session.access.lock().unwrap();
    if decision == "allow_10m"
        && access.pending.get(&id).map_or(false, |pending| asks_each_time(&pending.tool, &pending.detail))
    {
        return false;
    }
    let Some(pending) = access.pending.remove(&id) else {
        return false;
    };
    if SystemTime::now()
        .duration_since(pending.since)
        .unwrap_or_default()
        >= session.approval_timeout
    {
        return false;
    }
    let allowed = decision != "deny";
    if pending.reply.send(allowed).is_err() {
        return false;
    }
    if decision == "allow_10m" {
        // Only later requests ride on the window; items already queued keep their own prompt.
        access
            .allowed
            .insert(pending.tool, Instant::now() + Duration::from_secs(600));
    }
    true
}
pub fn decide(id: u64, decision: &str) -> bool {
    GLOBAL
        .lock()
        .unwrap()
        .session
        .as_ref()
        .map(|session| decide_for(session, id, decision))
        .unwrap_or(false)
}
pub fn audit_json(limit: usize) -> String {
    let _guard = AUDIT_LOCK.lock().unwrap();
    let path = Config::path("zhidie-bridge-audit.jsonl");
    let mut entries = Vec::new();
    for path in [
        path.clone(),
        path.with_file_name("zhidie-bridge-audit.jsonl.1"),
    ] {
        match fs::read_to_string(path) {
            Ok(text) => entries.extend(
                text.lines()
                    .rev()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .take(limit.saturating_sub(entries.len())),
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => log::warn!("zhidie bridge read audit: {error}"),
        }
    }
    json!(entries).to_string()
}

fn peer_online(status: &Value, remote: &str) -> bool {
    status["peers"]
        .as_array()
        .map(|peers| {
            peers
                .iter()
                .any(|peer| peer["ip"] == remote && peer["online"] == true)
        })
        .unwrap_or(false)
}
fn heartbeat(session: &Session) -> ResultType<()> {
    firewall_option(bridge_firewall_value(session.port, session.remote_ip()))
}
fn bridge_firewall_value(port: u16, remote: IpAddr) -> String {
    json!({"port":port,"remote":remote.to_string(),"beat":unix_ms(SystemTime::now())/1000}).to_string()
}
fn update_remote_address(session: &Session, value: &Value, publish: impl FnOnce(String) -> ResultType<()>) -> ResultType<()> {
    let ip = value["lan_ip"].as_str().and_then(tailnet_ip)
        .ok_or_else(|| anyhow!("无法确认云电脑的虚拟局域网地址"))?;
    let mut remote = session.remote_ip.write().unwrap();
    if *remote == ip { return Ok(()); }
    publish(bridge_firewall_value(session.port, ip))?;
    let old = *remote;
    *remote = ip;
    audit(&session.audit_path, &ip.to_string(), "address_change", json!({"old_ip":old.to_string(),"remote_ip":ip.to_string()}),
        "auto", true, None, None);
    Ok(())
}
fn address_refresh_due(session: &Session, immediate: bool) -> bool {
    let Ok(mut checked) = session.address_checked.try_lock() else { return false; };
    let interval = Duration::from_secs(if immediate { 5 } else { 30 });
    if checked.map_or(false, |last| last.elapsed() < interval) { return false; }
    *checked = Some(Instant::now());
    true
}
fn refresh_remote_address(session: &Arc<Session>) {
    let Ok(_refresh) = session.address_checked.try_lock() else { return; };
    let result = (|| -> ResultType<()> {
        let value = crate::zhidie_t3::current_addresses(&session.grant.peer_id).map_err(|error| anyhow!(error))?;
        let _guard = LIFECYCLE.lock().unwrap();
        if session.cancelled.load(Ordering::Acquire) { return Ok(()); }
        update_remote_address(session, &value, firewall_option)
    })();
    if let Err(error) = result {
        hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie bridge address: {error}");
        disable_session(session, "云电脑局域网身份无法核验，请重新开启本机桥");
    }
}
fn monitor(session: Arc<Session>) {
    let mut last_beat = Instant::now();
    while !session.cancelled.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_secs(5));
        if address_refresh_due(&session, false) { refresh_remote_address(&session); }
        let reason = if token_session_check(&session).is_err() {
            Some("令牌已作废或到期".to_owned())
        } else if session.active().is_err() {
            Some("授权已到期".to_owned())
        } else {
            match lan_status() {
                Ok(status)
                    if status["state"] != "Running"
                        || status["ip"].as_str().and_then(tailnet_ip) != Some(session.local_ip) =>
                {
                    Some("知迭局域网断开或本机 IP 变化".into())
                }
                Err(_) => Some("无法读取知迭局域网状态".into()),
                _ => None,
            }
        };
        if let Some(reason) = reason {
            disable_session(&session, &reason);
            break;
        }
        if last_beat.elapsed() >= Duration::from_secs(30) {
            let _guard = LIFECYCLE.lock().unwrap();
            if session.cancelled.load(Ordering::Acquire) {
                break;
            }
            if let Err(error) = heartbeat(&session) {
                hbb_common::throttled_log!(
                    Duration::from_secs(60),
                    warn,
                    "zhidie bridge heartbeat: {error}"
                );
            }
            last_beat = Instant::now();
        }
    }
}

fn new_session(
    mut grant: Grant,
    local_ip: IpAddr,
    remote_ip: IpAddr,
    roots: Vec<PathBuf>,
    forbidden: Vec<PathBuf>,
    port: u16,
    approval_timeout: Duration,
    audit_path: PathBuf,
) -> ResultType<Arc<Session>> {
    let now = SystemTime::now();
    let lifetime = grant
        .expires_at
        .map(|time| time.duration_since(now))
        .transpose()?
        .unwrap_or(MAX_LIFETIME)
        .min(MAX_LIFETIME);
    if lifetime.is_zero() {
        bail!("授权已到期");
    }
    if grant.expires_at.is_some() {
        grant.expires_at = Some(now + lifetime);
    }
    let mut root_handles = Vec::new();
    for root in &roots {
        let handle = open_dir(root)?;
        if !within(&final_path(&handle)?, root) || !within(root, &final_path(&handle)?) {
            bail!("授权目录在检查后发生变化");
        }
        root_handles.push(handle);
    }
    let address = SocketAddr::new(local_ip, port);
    // The previous listener closes asynchronously (up to ~3 s drain), so wait for it before giving up.
    let bind_deadline = Instant::now() + Duration::from_secs(5);
    let listener = loop {
        match TcpListener::bind(address) {
            Ok(listener) => break listener,
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < bind_deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                bail!("端口 {port} 被占用，本机桥无法开启。请关闭占用该端口的程序后重试")
            }
            Err(error) => return Err(error.into()),
        }
    };
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let (stop, _) = tokio::sync::watch::channel(false);
    let tokens = if audit_path == Config::path("zhidie-bridge-audit.jsonl") {
        TOKENS.clone()
    } else { Arc::new(TokenStore::new(audit_path.with_file_name("zhidie-bridge-tokens.json"))) };
    let token_file = tokens.snapshot()?;
    let token = token_file.tokens.get(&grant.peer_id).filter(|record| {
        record.url == format!("{local_ip}:{port}") && record.state == "active"
            && unix_ms(SystemTime::now()) < record.expires_ms
    }).map(|record| record.sha256.clone());
    let issue_base = Mutex::new(token_file.tokens.get(&grant.peer_id).map(record_version));
    let inactive_at_start = token_file.tokens.get(&grant.peer_id).filter(|record| {
        record.state != "active" || unix_ms(SystemTime::now()) >= record.expires_ms
    }).map(record_version);
    let session = Arc::new(Session {
        grant,
        local_ip,
        remote_ip: RwLock::new(remote_ip),
        address_checked: Mutex::new(None),
        port,
        roots,
        forbidden,
        _root_handles: root_handles,
        deadline: Instant::now() + lifetime,
        cancelled: AtomicBool::new(false),
        stop,
        access: Mutex::new(Access { token, ..Access::default() }),
        approval_timeout,
        audit_path,
        tokens,
        background_account: token_hash(LocalConfig::get_option("access_token").as_bytes()),
        stop_all_ms: token_file.stop_all_ms,
        inactive_at_start,
        issue_base,
        token_epoch: AtomicU64::new(0),
    });
    let server = session.clone();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("zhidie-bridge-http".into())
        .spawn(move || {
            // This dedicated OS thread owns the runtime; no caller's runtime is entered or blocked on.
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = ready_tx.send(Err(error.to_string()));
                    return;
                }
            };
            let result = runtime.block_on(async {
                let listener = match tokio::net::TcpListener::from_std(listener) {
                    Ok(listener) => listener,
                    Err(error) => {
                        let _ = ready_tx.send(Err(error.to_string()));
                        return Ok(());
                    }
                };
                if ready_tx.send(Ok(())).is_err() {
                    server.close();
                    return Ok(());
                }
                serve(listener, server.clone()).await
            });
            runtime.shutdown_timeout(Duration::from_secs(1));
            if let Err(error) = result {
                log::warn!("zhidie bridge server: {error}");
                disable_session(&server, "本机桥服务异常停止");
            } else if server.cancelled.load(Ordering::Acquire) {
                disable_session(&server, "本机桥已关闭");
            }
        })?;
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(session),
        Ok(Err(error)) => {
            session.close();
            bail!("本机桥启动失败：{error}")
        }
        Err(error) => {
            session.close();
            Err(error.into())
        }
    }
}
async fn serve(listener: tokio::net::TcpListener, session: Arc<Session>) -> ResultType<()> {
    let mut stop = session.stop.subscribe();
    let slots = Arc::new(tokio::sync::Semaphore::new(32));
    let mut connections = tokio::task::JoinSet::new();
    loop {
        if *stop.borrow() {
            break;
        }
        let (mut stream, remote) = tokio::select! {
            _ = stop.changed() => break,
            result = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(error)) = result { log::trace!("zhidie bridge HTTP task: {error}"); }
                continue;
            },
            result = listener.accept() => result?,
        };
        if remote.ip() != session.remote_ip() {
            audit_auth(&session, remote.ip(), "来源 IP 未授权");
            if tailnet_ip(&remote.ip().to_string()).is_some() && address_refresh_due(&session, true) {
                let refresh = session.clone();
                tokio::task::spawn_blocking(move || refresh_remote_address(&refresh));
            }
            // Reject before parsing any peer-controlled HTTP input.
            use tokio::io::AsyncWriteExt;
            let _ = tokio::time::timeout(Duration::from_secs(1), stream.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
            )).await;
            continue;
        }
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let current = session.clone();
        let mut connection_stop = session.stop.subscribe();
        connections.spawn(async move {
            let _permit = permit;
            if *connection_stop.borrow() {
                return;
            }
            let connection = http1::Builder::new()
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .max_buf_size(32 * 1024)
                .keep_alive(false)
                .serve_connection(
                    TokioIo::new(stream),
                    service_fn(move |request| handle_http(request, current.clone(), remote.ip())),
                );
            tokio::pin!(connection);
            tokio::select! {
                result = &mut connection => { if let Err(error) = result { log::trace!("zhidie bridge HTTP: {error}"); } },
                _ = connection_stop.changed() => {
                    connection.as_mut().graceful_shutdown();
                    match tokio::time::timeout(Duration::from_secs(2), connection).await {
                        Ok(Ok(())) => {},
                        Ok(Err(error)) => log::trace!("zhidie bridge HTTP shutdown: {error}"),
                        Err(error) => log::trace!("zhidie bridge HTTP shutdown timeout: {error}"),
                    }
                },
                _ = tokio::time::sleep(Duration::from_secs(750)) => {},
            }
        });
    }
    drop(listener);
    if let Err(error) = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(result) = connections.join_next().await {
            if let Err(error) = result { log::trace!("zhidie bridge HTTP task: {error}"); }
        }
    }).await { log::trace!("zhidie bridge HTTP drain: {error}"); }
    Ok(())
}
fn response(status: StatusCode, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body.into()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response.headers_mut().insert(
        header::CONNECTION,
        header::HeaderValue::from_static("close"),
    );
    response
}
fn session_token_ready(session: &Session) -> bool {
    let hash = session.access.lock().unwrap().token.clone();
    let Ok(file) = session.tokens.snapshot() else { return false; };
    hash.as_ref().zip(file.tokens.get(&session.grant.peer_id)).map_or(false, |(hash, record)| {
        record.url == session_url(session) && valid_token_record(record, hash, unix_ms(SystemTime::now())).is_ok()
    })
}
fn authorize_token(session: &Arc<Session>, hash: &str) -> ResultType<()> {
    let file = session.tokens.snapshot_fresh()?;
    let record = file.tokens.get(&session.grant.peer_id);
    if token_session_check(session).is_err() {
        session.close();
        expire_tokens(&session.tokens)?;
        bail!("令牌已作废或到期");
    }
    session.active()?;
    let record = record.ok_or_else(|| anyhow!("令牌记录不存在"))?;
    if record.url != session_url(session) { bail!("令牌地址不匹配"); }
    valid_token_record(record, hash, unix_ms(SystemTime::now()))?;
    if session.access.lock().unwrap().token.as_deref() != Some(record.sha256.as_str()) {
        bail!("令牌尚未就绪");
    }
    Ok(())
}
fn audit_request(session: &Session, ip: IpAddr, action: &str, path: &str, hash: Option<&str>, reason: Option<&str>) {
    audit(&session.audit_path, &ip.to_string(), action,
        json!({"action":action,"path":path,"fingerprint":hash.map(|hash|&hash[..8])}),
        if reason.is_some() { "unauthorized" } else { "auto" }, reason.is_none(), None, reason);
}
async fn handle_http(
    request: Request<Incoming>,
    session: Arc<Session>,
    ip: IpAddr,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let (hash, single) = {
        let mut headers = request.headers().get_all(header::AUTHORIZATION).iter();
        let hash = headers.next().and_then(|value|value.to_str().ok())
            .and_then(|value|value.strip_prefix("Bearer ")).map(|token|token_hash(token.as_bytes()));
        (hash, headers.next().is_none())
    };
    let request_path = request.uri().path().to_owned();
    let reject = |status, reason: &str| {
        audit_request(&session, ip, "http", &request_path, hash.as_deref(), Some(reason));
        response(status, "{}")
    };
    if ip != session.remote_ip() {
        if tailnet_ip(&ip.to_string()).is_some() && address_refresh_due(&session, true) {
            let refresh = session.clone();
            tokio::task::spawn_blocking(move || refresh_remote_address(&refresh));
        }
        return Ok(reject(StatusCode::UNAUTHORIZED, "来源 IP 未授权"));
    }
    if request.headers().contains_key(header::ORIGIN) {
        return Ok(reject(StatusCode::FORBIDDEN, "不接受 Origin"));
    }
    if !single { return Ok(reject(StatusCode::UNAUTHORIZED, "必须提供唯一的 Bearer 令牌")); }
    let Some(hash) = hash.as_ref() else { return Ok(reject(StatusCode::UNAUTHORIZED, "缺少唯一的 Bearer 令牌")); };
    let checked = session.clone();
    let checked_hash = hash.clone();
    let http_action = request.method().as_str().to_owned();
    let authorized = tokio::task::spawn_blocking(move || {
        authorize_token(&checked, &checked_hash)?;
        checked.tokens.used(&checked.grant.peer_id, &checked_hash, &http_action)
    }).await;
    match authorized {
        Ok(Ok(())) => {},
        Ok(Err(error)) => return Ok(reject(StatusCode::UNAUTHORIZED, &error.to_string())),
        Err(_) => return Ok(reject(StatusCode::UNAUTHORIZED, "无法读取令牌记录")),
    }
    audit_request(&session, ip, "http", request.uri().path(), Some(hash), None);
    if request.uri().path() != "/mcp" {
        return Ok(response(StatusCode::NOT_FOUND, "{}"));
    }
    if request.method() == Method::GET {
        return Ok(response(StatusCode::METHOD_NOT_ALLOWED, "{}"));
    }
    if request.method() != Method::POST {
        return Ok(response(StatusCode::NOT_FOUND, "{}"));
    }
    let body = match tokio::time::timeout(
        Duration::from_secs(15),
        Limited::new(request.into_body(), MAX_BODY).collect(),
    )
    .await
    {
        Ok(Ok(body)) => body.to_bytes(),
        Ok(Err(_)) => return Ok(response(StatusCode::PAYLOAD_TOO_LARGE, "{}")),
        Err(_) => return Ok(response(StatusCode::REQUEST_TIMEOUT, "{}")),
    };
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return Ok(response(
                StatusCode::OK,
                rpc_error(Value::Null, -32700, "Parse error").to_string(),
            ))
        }
    };
    let mut replies = Vec::new();
    let batch = value.is_array();
    let requests = match value {
        Value::Array(values) if values.is_empty() => {
            return Ok(response(
                StatusCode::OK,
                rpc_error(Value::Null, -32600, "Invalid Request").to_string(),
            ))
        }
        Value::Array(values) => values,
        value => vec![value],
    };
    if requests.len() > MAX_BATCH {
        return Ok(response(StatusCode::OK,
            rpc_error(Value::Null, -32600, "批量请求条数超限").to_string()));
    }
    let mut response_bytes = if batch { 2usize } else { 0 };
    for request in requests {
        let action = if request["method"] == "tools/call" {
            request["params"]["name"].as_str().unwrap_or("tools/call")
        } else { request["method"].as_str().unwrap_or("invalid") };
        let args = &request["params"]["arguments"];
        let path = args["path"].as_str().or_else(||args["cwd"].as_str())
            .or_else(||args["from"].as_str()).unwrap_or("");
        let checked = session.clone();
        let checked_hash = hash.clone();
        let used_action = action.to_owned();
        let used = tokio::task::spawn_blocking(move || {
            authorize_token(&checked, &checked_hash)?;
            checked.tokens.used(&checked.grant.peer_id, &checked_hash, &used_action)
        }).await;
        if !matches!(used, Ok(Ok(()))) {
            audit_request(&session, ip, action, path, Some(hash), Some("令牌已失效或无法读取"));
            return Ok(response(StatusCode::UNAUTHORIZED, "{}"));
        }
        audit_request(&session, ip, action, path, Some(hash), None);
        if let Some(reply) = rpc(request, session.clone(), hash.clone()).await {
            let reply = reply.to_string();
            response_bytes = response_bytes.saturating_add(reply.len())
                .saturating_add(usize::from(batch && !replies.is_empty()));
            if response_bytes > MAX_BODY {
                return Ok(response(StatusCode::OK,
                    rpc_error(Value::Null, -32603, "累计响应字节超限").to_string()));
            }
            replies.push(reply);
        }
    }
    if replies.is_empty() {
        return Ok(response(StatusCode::ACCEPTED, Bytes::new()));
    }
    let reply = if batch {
        format!("[{}]", replies.join(","))
    } else {
        replies.remove(0)
    };
    Ok(response(StatusCode::OK, reply))
}
fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
async fn rpc(request: Value, session: Arc<Session>, hash: String) -> Option<Value> {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = request["method"].as_str().unwrap_or_default();
    if request["jsonrpc"] != "2.0"
        || method.is_empty()
        || !(id.is_null() || id.is_string() || id.is_number())
    {
        return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
    }
    if method.starts_with("notifications/") {
        return None;
    }
    let result = match method {
        "initialize" => {
            let requested = request["params"]["protocolVersion"]
                .as_str()
                .unwrap_or_default();
            let version = match requested {
                "2025-06-18" | "2025-03-26" | "2024-11-05" => requested,
                _ => "2025-06-18",
            };
            json!({"protocolVersion":version,"capabilities":{"tools":{}},
                "serverInfo":{"name":"zhidie-local","version":"1.0"},
                "instructions":"这些工具操作的是用户本机，不是云电脑。仅可访问用户授权的文件夹；写文件和运行命令需要用户确认。"})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":tool_definitions()}),
        "tools/call" => {
            let name = request["params"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let args = request["params"]
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match tokio::task::spawn_blocking(move || call_tool_as(&session, &name, &args, Some(&hash))).await {
                Ok(result) => result,
                Err(_) => tool_result(Err(anyhow!("本机工具执行线程失败"))),
            }
        }
        _ => return Some(rpc_error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
fn tool_definitions() -> Vec<Value> {
    let string = json!({"type":"string"});
    let boolean = json!({"type":"boolean"});
    let integer = json!({"type":"integer","minimum":1});
    vec![
        ("local_info", "本机信息、授权范围和剩余时间", json!({}), vec![]),
        ("list_dir", "列出本机授权目录，最多 1000 项", json!({"path":string}), vec!["path"]),
        ("read_file", "读取本机 UTF-8 文本，最多 256 KiB，行号从 1 起", json!({"path":string,"start_line":integer,"end_line":integer}), vec!["path"]),
        ("search_files", "搜索本机文件，最多扫描 20000 个文件，不跟随重解析点", json!({"path":string,"name_glob":string,"content":string,"max_results":{"type":"integer","minimum":1,"maximum":200}}), vec!["path"]),
        ("write_file", "确认后写入本机文件，默认不覆盖", json!({"path":string,"content":string,"overwrite":boolean}), vec!["path","content"]),
        ("edit_file", "确认后精确替换本机文本", json!({"path":string,"old_text":string,"new_text":string,"replace_all":boolean}), vec!["path","old_text","new_text"]),
        ("make_dir", "确认后创建本机目录（父目录必须存在）", json!({"path":string}), vec!["path"]),
        ("move_path", "确认后移动本机路径，不覆盖", json!({"from":string,"to":string}), vec!["from","to"]),
        ("delete_path", "确认后将本机路径移入回收站", json!({"path":string}), vec!["path"]),
        ("run_command", "确认后以当前本机用户运行 PowerShell；cwd 限授权目录，命令本身具有该用户权限。超过 10 分钟或需要保持运行（例如串口监视、长渲染、打开的程序）请用 start_background。安装软件：优先 winget install --id <ID> -e --silent --accept-package-agreements --accept-source-agreements；需要管理员的安装程序用 (Start-Process <安装程序> -ArgumentList <静默参数> -Verb RunAs -Wait -PassThru).ExitCode，本机会弹出 Windows 管理员确认，要用户在本机点「是」，被拒绝会报错；msiexec 加 /l*v <授权目录里的日志文件> 以便读取安装日志。装完新开的命令才能看到新的 PATH。", json!({"command":string,"cwd":string,"timeout_secs":{"type":"integer","minimum":1,"maximum":600,"default":120}}), vec!["command","cwd"]),
        ("start_background", "启动后台 PowerShell 并返回任务 ID。适用于长渲染、长仿真、串口监视、耗时长的软件安装或需要保持打开的程序。需要可改文件和运行命令权限，每次单独确认，cwd 限授权目录。最多同时 3 个任务，每个最多 24 小时。", json!({"command":string,"cwd":string,"name":string}), vec!["command","cwd"]),
        ("background_status", "查看本云电脑的后台任务。指定 id 时返回状态、退出码、运行时长和日志末尾（最多 200 行或 64 KiB）。无需确认。", json!({"id":string}), vec![]),
        ("stop_background", "停止本云电脑的后台任务及其全部子进程。无需确认。", json!({"id":string}), vec!["id"]),
    ].into_iter().map(|(name,description,properties,required)| json!({"name":name,"description":description,
        "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}})).collect()
}
fn str_arg<'a>(args: &'a Value, key: &str) -> ResultType<&'a str> {
    args[key]
        .as_str()
        .ok_or_else(|| anyhow!("{key} 必须是字符串"))
}
fn bool_arg(args: &Value, key: &str, default: bool) -> ResultType<bool> {
    match args.get(key) {
        None => Ok(default),
        Some(value) => value.as_bool().ok_or_else(|| anyhow!("{key} 必须是布尔值")),
    }
}
fn int_arg(args: &Value, key: &str, default: u64, max: u64) -> ResultType<u64> {
    match args.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|value| *value > 0 && *value <= max)
            .ok_or_else(|| anyhow!("{key} 必须为 1 到 {max} 的整数")),
    }
}
fn optional_str<'a>(args: &'a Value, key: &str) -> ResultType<Option<&'a str>> {
    args.get(key).map(|_| str_arg(args, key)).transpose()
}
fn tool_result(result: ResultType<Value>) -> Value {
    match result {
        Ok(value) => json!({"content":[{"type":"text","text":value.to_string()}],"isError":false}),
        Err(error) => json!({"content":[{"type":"text","text":error.to_string()}],"isError":true}),
    }
}
fn approval(
    session: &Session,
    tool: &str,
    detail: String,
) -> Result<&'static str, (&'static str, &'static str)> {
    let (tx, rx) = mpsc::sync_channel(1);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    {
        let mut access = session.access.lock().unwrap();
        if session.active().is_err() {
            return Err(("deny", "本机桥已关闭或授权已到期"));
        }
        if !asks_each_time(tool, &detail) && access
            .allowed
            .get(tool)
            .map(|until| Instant::now() < *until)
            .unwrap_or(false)
        {
            return Ok("allow");
        }
        if access.pending.len() >= 32 {
            return Err(("deny", "待审批操作过多，请稍后重试"));
        }
        access.pending.insert(
            id,
            Pending {
                tool: tool.into(),
                detail,
                since: SystemTime::now(),
                reply: tx,
            },
        );
    }
    let reply = rx.recv_timeout(session.approval_timeout);
    session.access.lock().unwrap().pending.remove(&id);
    match reply {
        Ok(true) => Ok("allow"),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(("timeout", "用户未在 2 分钟内确认，已拒绝")),
        _ => Err(("deny", "用户拒绝了这次操作")),
    }
}
fn call_tool(session: &Session, tool: &str, args: &Value) -> Value {
    call_tool_as(session, tool, args, None)
}
/// `hash` is the token hash the request authenticated with; the tool runs only while it is still current.
fn call_tool_as(session: &Session, tool: &str, args: &Value, hash: Option<&str>) -> Value {
    let _epoch = hash.map(|hash| {
        let access = session.access.lock().unwrap();
        // A token that no longer matches gets an epoch that can never be current.
        let epoch = if access.token.as_deref() == Some(hash) { session.token_epoch.load(Ordering::Acquire) } else { u64::MAX };
        REQUEST_EPOCH.with(|current| current.set(Some(epoch)));
        RequestEpoch
    });
    let fingerprint = session.access.lock().unwrap().token.as_ref().map(|hash|hash[..8].to_owned());
    let mut fields = json!({"action":tool,"path":"","fingerprint":fingerprint});
    // Only these fields may reach the audit; never serialize arbitrary client arguments.
    let audit_keys: &[&str] = match tool {
        "move_path" => &["from", "to"],
        "run_command" => &["command", "cwd"],
        "background_status" | "stop_background" => &["id"],
        "list_dir" | "read_file" | "search_files" | "write_file" | "edit_file" | "make_dir"
        | "delete_path" => &["path"],
        _ => &[],
    };
    for key in audit_keys {
        if let Some(value) = args.get(key).and_then(Value::as_str) {
            fields[key] = json!(value);
        }
    }
    if tool == "write_file" {
        fields["bytes"] = json!(args["content"].as_str().map(str::len).unwrap_or(0));
    }
    let mut decision = "auto";
    let result = (|| -> ResultType<Value> {
        session.active()?;
        if !args.is_object() {
            bail!("工具参数必须是对象");
        }
        let write = matches!(
            tool,
            "write_file" | "edit_file" | "make_dir" | "move_path" | "delete_path" | "run_command"
                | "start_background"
        );
        if (write || tool == "stop_background") && !session.grant.write {
            decision = "readonly";
            bail!(READONLY);
        }
        let keys: &[&str] = match tool {
            "local_info" | "background_status" | "stop_background" => &[],
            "move_path" => &["from", "to"],
            "run_command" | "start_background" => &["cwd"],
            "list_dir" | "read_file" | "search_files" | "write_file" | "edit_file" | "make_dir"
            | "delete_path" => &["path"],
            _ => bail!("未知本机工具"),
        };
        let mut paths = Vec::new();
        for key in keys {
            let text = str_arg(args, key)?;
            match session.path(text) {
                Ok(path) => paths.push(path),
                Err(error) => {
                    decision = "out_of_scope";
                    return Err(error);
                }
            }
        }
        if write {
            let detail = if matches!(tool, "run_command" | "start_background") {
                if tool == "start_background" {
                    check_background_capacity(&session.tokens.background.lock().unwrap())?;
                    optional_str(args, "name")?;
                }
                format!(
                    "{}\n工作目录：{}",
                    str_arg(args, "command")?,
                    paths[0].display()
                )
            } else {
                paths
                    .iter()
                    .map(|path| path.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(" → ")
            };
            match approval(session, tool, detail) {
                Ok(value) => decision = value,
                Err((value, message)) => {
                    decision = value;
                    bail!(message);
                }
            }
            session.active()?;
        }
        if let Some(hash) = hash {
            if session.access.lock().unwrap().token.as_deref() != Some(hash) {
                bail!("令牌已更换或作废，本次操作已取消");
            }
        }
        let value = execute_tool(session, tool, args, &paths)?;
        // A read finished under a token revoked meanwhile is not returned; writes already
        // committed under the lock and report what happened.
        if !write && tool != "stop_background" && hash.is_some() { session.commit(|| Ok(()))?; }
        Ok(value)
    })();
    if tool == "start_background" && result.is_ok() {
        return tool_result(result);
    }
    let error = result.as_ref().err().map(ToString::to_string);
    if error
        .as_ref()
        .map(|text| {
            text.contains("越出授权")
                || text.contains("重解析点")
                || text.contains("授权目录在检查后")
        })
        .unwrap_or(false)
    {
        decision = "out_of_scope";
    }
    let exit = result
        .as_ref()
        .ok()
        .and_then(|value| value["exit_code"].as_i64());
    audit(
        &session.audit_path,
        &session.remote_ip().to_string(),
        tool,
        fields,
        decision,
        result.is_ok(),
        exit,
        error.as_deref(),
    );
    tool_result(result)
}
fn pin_dir(session: &Session, path: &Path) -> ResultType<Vec<File>> {
    let mut handles = if session.roots.iter().any(|root| root == path) {
        Vec::new()
    } else {
        session.pin_parent(path)?
    };
    let handle = open_dir(path)?;
    session.check(&final_path(&handle)?)?;
    handles.push(handle);
    Ok(handles)
}
/// A hard link inside an authorized folder can name a file that lives outside it.
fn single_link(file: &File) -> ResultType<()> {
    use winapi::um::fileapi::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if info.nNumberOfLinks > 1 {
        bail!("不支持有多个硬链接的文件（可能指向授权文件夹以外）");
    }
    Ok(())
}
fn read_text(session: &Session, path: &Path, limit: usize) -> ResultType<String> {
    let file = session.checked_file(path)?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        bail!("文件超过 {} KiB 上限", limit / 1024);
    }
    if bytes.contains(&0) {
        bail!("不允许读取含 NUL 的二进制文件");
    }
    Ok(String::from_utf8(bytes).context("文件不是 UTF-8 文本")?)
}
fn execute_tool(
    session: &Session,
    tool: &str,
    args: &Value,
    paths: &[PathBuf],
) -> ResultType<Value> {
    match tool {
        "local_info" => {
            let system = hbb_common::sysinfo::System::new();
            Ok(
                json!({"hostname":crate::common::hostname(),"windows_version":system.long_os_version(),
                "folders":session.roots,"permission":if session.grant.write {"每次确认"} else {"只读"},
                "remaining_minutes":session.deadline.saturating_duration_since(Instant::now()).as_secs()/60}),
            )
        }
        "list_dir" => {
            let _pins = pin_dir(session, &paths[0])?;
            let mut entries = Vec::new();
            let mut truncated = false;
            for entry in fs::read_dir(&paths[0])? {
                session.active()?;
                let entry = entry?;
                if entries.len() == 1000 {
                    truncated = true;
                    break;
                }
                let meta = fs::symlink_metadata(entry.path())?;
                entries.push(json!({"name":entry.file_name().to_string_lossy(),
                    "type":if meta.file_attributes() & REPARSE != 0 {"reparse"} else if meta.is_dir() {"directory"} else {"file"},
                    "size":meta.len(),"modified_ms":meta.modified().ok().map(unix_ms)}));
            }
            Ok(json!({"entries":entries,"truncated":truncated}))
        }
        "read_file" => {
            let _pins = session.pin_parent(&paths[0])?;
            let text = read_text(session, &paths[0], MAX_FILE)?;
            let start = int_arg(args, "start_line", 1, u64::MAX)?;
            let end = int_arg(args, "end_line", u64::MAX, u64::MAX)?;
            if end < start {
                bail!("end_line 不能小于 start_line");
            }
            let text = if args.get("start_line").is_none() && args.get("end_line").is_none() {
                text
            } else {
                text.split_inclusive('\n')
                    .enumerate()
                    .filter(|(index, _)| (*index as u64) + 1 >= start && (*index as u64) + 1 <= end)
                    .map(|(_, line)| line)
                    .collect()
            };
            Ok(json!({"path":paths[0],"text":text}))
        }
        "search_files" => search_files(session, &paths[0], args),
        "write_file" | "edit_file" => {
            let _pins = session.pin_parent(&paths[0])?;
            let content = if tool == "edit_file" {
                let text = read_text(session, &paths[0], MAX_FILE)?;
                let old = str_arg(args, "old_text")?;
                if old.is_empty() {
                    bail!("old_text 不能为空");
                }
                let count = text.matches(old).count();
                let all = bool_arg(args, "replace_all", false)?;
                if count == 0 || (!all && count != 1) {
                    bail!("old_text 出现 {count} 次，要求恰好出现一次（或设置 replace_all）");
                }
                let new = str_arg(args, "new_text")?;
                let size = text.len().checked_sub(old.len() * count)
                    .and_then(|size| new.len().checked_mul(count).and_then(|added| size.checked_add(added)))
                    .filter(|&size| size <= MAX_FILE);
                if size.is_none() {
                    bail!("替换后的文件超过 {MAX_FILE} 字节上限");
                }
                text.replace(old, new)
            } else {
                str_arg(args, "content")?.to_owned()
            };
            let overwrite = tool == "edit_file" || bool_arg(args, "overwrite", false)?;
            if paths[0].exists() {
                let _file = session.checked_file(&paths[0])?;
                if !overwrite {
                    bail!("目标已存在，未允许覆盖");
                }
            }
            atomic_write(session, &paths[0], content.as_bytes(), overwrite)?;
            Ok(json!({"path":paths[0],"bytes":content.len()}))
        }
        "make_dir" => {
            let _pins = session.pin_parent(&paths[0])?;
            session.commit(|| Ok(fs::create_dir(&paths[0])?))?;
            let _directory = pin_dir(session, &paths[0])?;
            Ok(json!({"path":paths[0]}))
        }
        "move_path" => {
            let _from = session.pin_parent(&paths[0])?;
            let _to = session.pin_parent(&paths[1])?;
            let file = open_move_source(session, &paths[0])?;
            session.commit(|| rename_handle(&file, &paths[1], false))?;
            Ok(json!({"from":paths[0],"to":paths[1]}))
        }
        "delete_path" => {
            let _pins = session.pin_parent(&paths[0])?;
            let file = open_move_source(session, &paths[0])?;
            if session
                .roots
                .iter()
                .any(|root| within(root, &paths[0]) && within(&paths[0], root))
            {
                bail!("不允许删除授权根目录");
            }
            drop(file);
            session.commit(|| recycle(&paths[0]))?;
            Ok(json!({"path":paths[0],"recycled":true}))
        }
        "run_command" => {
            let _pins = pin_dir(session, &paths[0])?;
            run_command(
                session,
                str_arg(args, "command")?,
                &paths[0],
                Duration::from_secs(int_arg(args, "timeout_secs", 120, 600)?),
            )
        }
        "start_background" => {
            let _pins = pin_dir(session, &paths[0])?;
            start_background(session, str_arg(args, "command")?, &paths[0],
                optional_str(args, "name")?, BACKGROUND_LIFETIME)
        }
        "background_status" => background_status(session, optional_str(args, "id")?),
        "stop_background" => session.commit(|| {
            stop_background_task(&session.tokens, str_arg(args, "id")?, Some(background_owner(session)?))
        }),
        _ => bail!("未知本机工具"),
    }
}
fn glob_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let (mut p, mut n, mut star, mut retry) = (0, 0, None, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            p += 1;
            retry = n;
        } else if let Some(index) = star {
            retry += 1;
            n = retry;
            p = index + 1;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}
fn search_files(session: &Session, path: &Path, args: &Value) -> ResultType<Value> {
    let pattern = optional_str(args, "name_glob")?.unwrap_or("*");
    let content = optional_str(args, "content")?;
    let max = int_arg(args, "max_results", 200, 200)? as usize;
    let mut pending = vec![path.to_path_buf()];
    let mut results = Vec::new();
    let (mut scanned, mut visited) = (0, 0);
    let mut truncated = false;
    'search: while let Some(directory) = pending.pop() {
        session.active()?;
        let _pins = pin_dir(session, &directory)?;
        for entry in fs::read_dir(&directory)? {
            session.active()?;
            let entry = entry?;
            visited += 1;
            if visited > 40000 {
                truncated = true;
                break 'search;
            }
            let metadata = fs::symlink_metadata(entry.path())?;
            if metadata.file_attributes() & REPARSE != 0 {
                continue;
            }
            let path = entry.path();
            session.check(&path)?;
            if metadata.is_dir() {
                pending.push(path);
                continue;
            }
            if !metadata.is_file() {
                continue;
            }
            if scanned == 20000 {
                truncated = true;
                break 'search;
            }
            scanned += 1;
            if !glob_matches(pattern, &entry.file_name().to_string_lossy()) {
                continue;
            }
            if let Some(content) = content {
                if metadata.len() > 2 * 1024 * 1024 {
                    continue;
                }
                match read_text(session, &path, 2 * 1024 * 1024) {
                    Ok(text) if text.contains(content) => {}
                    Ok(_) => continue,
                    Err(error) => {
                        log::trace!("zhidie bridge search skipped file: {error}");
                        continue;
                    }
                }
            }
            results.push(json!({"path":path,"size":metadata.len()}));
            if results.len() == max {
                truncated = true;
                break 'search;
            }
        }
    }
    Ok(json!({"results":results,"scanned":scanned,"truncated":truncated}))
}
fn open_move_source(session: &Session, path: &Path) -> ResultType<File> {
    let file = OpenOptions::new()
        .read(true)
        .access_mode(0x80000000 | 0x10000)
        .share_mode(7)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(path)?;
    session.check(&final_path(&file)?)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & REPARSE != 0 {
        bail!("不允许移动或删除重解析点");
    }
    if metadata.is_file() { single_link(&file)?; }
    Ok(file)
}
fn rename_handle(file: &File, destination: &Path, replace: bool) -> ResultType<()> {
    use winapi::um::{
        fileapi::{SetFileInformationByHandle, FILE_RENAME_INFO},
        minwinbase::FileRenameInfo,
    };
    let name: Vec<u16> = destination.as_os_str().encode_wide().collect();
    let bytes = std::mem::size_of::<FILE_RENAME_INFO>() + name.len() * 2;
    let mut buffer =
        vec![0usize; (bytes + std::mem::size_of::<usize>() - 1) / std::mem::size_of::<usize>()];
    let info = buffer.as_mut_ptr() as *mut FILE_RENAME_INFO;
    unsafe {
        (*info).ReplaceIfExists = i32::from(replace);
        (*info).RootDirectory = std::ptr::null_mut();
        (*info).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(name.as_ptr(), (*info).FileName.as_mut_ptr(), name.len());
        if SetFileInformationByHandle(
            file.as_raw_handle() as _,
            FileRenameInfo,
            info as _,
            bytes as u32,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}
fn copy_file_security(source: &File, destination: &File) -> ResultType<()> {
    use windows::{core::Owned, Win32::{
        Foundation::{HANDLE, HLOCAL},
        Security::{Authorization::{GetSecurityInfo, SetSecurityInfo, SE_FILE_OBJECT},
            GetSecurityDescriptorControl, DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION,
            OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
            PSID, SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION},
    }};
    let mut owner = PSID::default();
    let mut group = PSID::default();
    let mut dacl = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let information = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    unsafe {
        GetSecurityInfo(HANDLE(source.as_raw_handle()), SE_FILE_OBJECT, information,
            Some(&mut owner), Some(&mut group), Some(&mut dacl), None, Some(&mut descriptor)).ok()?;
        let _descriptor = Owned::new(HLOCAL(descriptor.0));
        let mut control = 0;
        let mut revision = 0;
        GetSecurityDescriptorControl(descriptor, &mut control, &mut revision)?;
        let protection = if control & SE_DACL_PROTECTED.0 != 0 {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        SetSecurityInfo(HANDLE(destination.as_raw_handle()), SE_FILE_OBJECT, information | protection,
            Some(owner), Some(group), Some(dacl), None).ok()?;
    }
    Ok(())
}
fn atomic_write(session: &Session, path: &Path, content: &[u8], overwrite: bool) -> ResultType<()> {
    let parent = path.parent().ok_or_else(|| anyhow!("路径没有父目录"))?;
    let temp = parent.join(format!(".zhidie-bridge-{}.tmp", uuid::Uuid::new_v4()));
    let replace = overwrite && path.try_exists()?;
    let mut file = OpenOptions::new()
        .write(true)
        .access_mode(0x40000000 | 0x10000 | if replace { 0x000e0000 } else { 0 })
        .create_new(true)
        .share_mode(0)
        .open(&temp)?;
    let result = (|| -> ResultType<()> {
        session.check(&final_path(&file)?)?;
        if replace {
            let original = session.checked_file(path)?;
            copy_file_security(&original, &file)?;
        }
        file.write_all(content)?;
        file.sync_all()?;
        session.commit(|| rename_handle(&file, path, replace))
    })();
    if result.is_err() && replace {
        use winapi::um::{fileapi::{SetFileInformationByHandle, FILE_DISPOSITION_INFO}, minwinbase::FileDispositionInfo};
        let mut disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        if unsafe { SetFileInformationByHandle(file.as_raw_handle() as _, FileDispositionInfo,
            &mut disposition as *mut _ as _, std::mem::size_of_val(&disposition) as u32) } == 0 {
            hbb_common::throttled_log!(Duration::from_secs(60), warn,
                "zhidie bridge temporary file handle cleanup: {}", std::io::Error::last_os_error());
        }
    }
    drop(file);
    if result.is_err() {
        if let Err(error) = fs::remove_file(&temp) {
            if error.kind() != std::io::ErrorKind::NotFound {
                hbb_common::throttled_log!(
                    Duration::from_secs(60),
                    warn,
                    "zhidie bridge temporary file cleanup: {error}"
                );
            }
        }
    }
    result
}
fn recycle(path: &Path) -> ResultType<()> {
    use winapi::um::shellapi::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_NORECURSEREPARSE,
        FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW,
    };
    let mut source = wide(path);
    source.push(0);
    let mut operation: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    operation.wFunc = u32::from(FO_DELETE);
    operation.pFrom = source.as_ptr();
    operation.fFlags =
        FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_NORECURSEREPARSE;
    let code = unsafe { SHFileOperationW(&mut operation) };
    if code != 0 || operation.fAnyOperationsAborted != 0 {
        bail!("移入回收站失败（{code}）");
    }
    Ok(())
}

struct Handle(winapi::um::winnt::HANDLE);
impl Handle {
    fn new(raw: winapi::um::winnt::HANDLE) -> ResultType<Self> {
        if raw.is_null() || raw == winapi::um::handleapi::INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self(raw))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            winapi::um::handleapi::CloseHandle(self.0);
        }
    }
}
fn capture(mut file: File) -> ResultType<(Vec<u8>, bool)> {
    let mut saved = Vec::new();
    let mut buffer = [0; 8192];
    let mut truncated = false;
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let keep = count.min(MAX_OUTPUT.saturating_sub(saved.len()));
        saved.extend_from_slice(&buffer[..keep]);
        truncated |= keep < count;
    }
    Ok((saved, truncated))
}
fn captured_text(captured: (Vec<u8>, bool)) -> (String, bool) {
    let mut text = String::from_utf8_lossy(&captured.0).into_owned();
    let truncated = captured.1 || text.len() > MAX_OUTPUT;
    if text.len() > MAX_OUTPUT {
        let mut end = MAX_OUTPUT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    (text, truncated)
}
fn command_encoded(command: &str) -> String {
    let script = format!("$OutputEncoding = [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false);\r\n{command}");
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::encode(bytes, base64::Variant::Original)
}
fn powershell_path() -> ResultType<PathBuf> {
    // Resolve the system directory through Win32, never through PATH or an agent-controlled cwd.
    let mut buffer = vec![0u16; 32768];
    let size = unsafe {
        winapi::um::sysinfoapi::GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32)
    };
    if size == 0 || size as usize >= buffer.len() {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(PathBuf::from(String::from_utf16(&buffer[..size as usize])?)
        .join(r"WindowsPowerShell\v1.0\powershell.exe"))
}
fn run_command(
    session: &Session,
    command: &str,
    cwd: &Path,
    timeout: Duration,
) -> ResultType<Value> {
    use winapi::{
        shared::minwindef::{FALSE, TRUE},
        um::{
            fileapi::{CreateFileW, OPEN_EXISTING},
            handleapi::SetHandleInformation,
            jobapi2::{
                AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject,
                TerminateJobObject,
            },
            minwinbase::SECURITY_ATTRIBUTES,
            namedpipeapi::CreatePipe,
            processthreadsapi::{
                CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
                InitializeProcThreadAttributeList, ResumeThread, TerminateProcess,
                UpdateProcThreadAttribute, PROCESS_INFORMATION,
            },
            synchapi::WaitForSingleObject,
            winbase::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, EXTENDED_STARTUPINFO_PRESENT,
                HANDLE_FLAG_INHERIT, STARTF_USESTDHANDLES, STARTUPINFOEXW, WAIT_FAILED,
                WAIT_OBJECT_0,
            },
            winnt::{
                JobObjectExtendedLimitInformation, GENERIC_READ,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            },
        },
    };
    fn pipe() -> ResultType<(File, Handle)> {
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: TRUE,
        };
        let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
        if unsafe { CreatePipe(&mut read, &mut write, &mut attributes, 0) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let read = unsafe { File::from_raw_handle(read as _) };
        let write = Handle::new(write)?;
        if unsafe { SetHandleInformation(read.as_raw_handle() as _, HANDLE_FLAG_INHERIT, 0) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok((read, write))
    }
    let application = powershell_path()?;
    let commandline = format!(
        "\"{}\" -NoLogo -NoProfile -NonInteractive -EncodedCommand {}",
        application.display(),
        command_encoded(command)
    );
    let mut commandline: Vec<u16> = commandline.encode_utf16().chain(Some(0)).collect();
    if commandline.len() > 32767 {
        bail!("命令超过 Windows 命令行长度限制");
    }
    let job = Handle::new(unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) })?;
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            &mut limits as *mut _ as _,
            std::mem::size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let (stdout, stdout_write) = pipe()?;
    let (stderr, stderr_write) = pipe()?;
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: TRUE,
    };
    let stdin = Handle::new(unsafe {
        CreateFileW(
            wide(Path::new("NUL")).as_ptr(),
            GENERIC_READ,
            3,
            &mut attributes,
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    })?;
    let mut attribute_size = 0;
    unsafe {
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attribute_size);
    }
    if attribute_size == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut storage = vec![
        0usize;
        (attribute_size + std::mem::size_of::<usize>() - 1)
            / std::mem::size_of::<usize>()
    ];
    let attribute_list = storage.as_mut_ptr() as _;
    if unsafe { InitializeProcThreadAttributeList(attribute_list, 1, 0, &mut attribute_size) } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    struct AttributeList(winapi::um::processthreadsapi::LPPROC_THREAD_ATTRIBUTE_LIST);
    impl Drop for AttributeList {
        fn drop(&mut self) {
            unsafe {
                DeleteProcThreadAttributeList(self.0);
            }
        }
    }
    let attribute_list = AttributeList(attribute_list);
    let mut inherited = [stdin.0, stdout_write.0, stderr_write.0];
    // PROC_THREAD_ATTRIBUTE_HANDLE_LIST: no unrelated inheritable handles escape to PowerShell.
    if unsafe {
        UpdateProcThreadAttribute(
            attribute_list.0,
            0,
            0x00020002,
            inherited.as_mut_ptr() as _,
            std::mem::size_of_val(&inherited),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = stdin.0;
    startup.StartupInfo.hStdOutput = stdout_write.0;
    startup.StartupInfo.hStdError = stderr_write.0;
    startup.lpAttributeList = attribute_list.0;
    let mut process_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    session.active()?;
    if unsafe {
        CreateProcessW(
            wide(&application).as_ptr(),
            commandline.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            TRUE,
            CREATE_NO_WINDOW | CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT,
            std::ptr::null_mut(),
            wide(cwd).as_ptr(),
            &mut startup.StartupInfo,
            &mut process_info,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let process = Handle::new(process_info.hProcess)?;
    let thread = Handle::new(process_info.hThread)?;
    if unsafe { AssignProcessToJobObject(job.0, process.0) } == 0 {
        let error = std::io::Error::last_os_error();
        unsafe {
            TerminateProcess(process.0, 1);
        }
        return Err(error.into());
    }
    drop(stdout_write);
    drop(stderr_write);
    drop(stdin);
    let out_reader = std::thread::Builder::new()
        .name("zhidie-bridge-stdout".into())
        .spawn(move || capture(stdout))?;
    let err_reader = std::thread::Builder::new()
        .name("zhidie-bridge-stderr".into())
        .spawn(move || capture(stderr))?;
    // Revoke clears the token, rotate replaces it: either ends a command started under the old one.
    let start_token = session.access.lock().unwrap().token.clone();
    let token_changed = || session.access.lock().unwrap().token != start_token;
    session.commit(|| {
        if token_changed() { bail!("令牌已更换或作废，本次操作已取消"); }
        if unsafe { ResumeThread(thread.0) } == u32::MAX {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    })?;
    drop(thread);
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let wait_result = loop {
        match unsafe { WaitForSingleObject(process.0, 25) } {
            WAIT_OBJECT_0 => break Ok(()),
            WAIT_FAILED => break Err(std::io::Error::last_os_error()),
            _ => {}
        }
        timed_out = Instant::now() >= deadline;
        if timed_out || session.active().is_err() || token_changed() {
            break Ok(());
        }
    };
    // Even a normally exited parent must not leave descendants holding its output pipes open.
    let terminated = unsafe { TerminateJobObject(job.0, 1) };
    if terminated == FALSE {
        log::trace!(
            "zhidie bridge terminate job: {}",
            std::io::Error::last_os_error()
        );
    }
    drop(job);
    unsafe {
        WaitForSingleObject(process.0, 5000);
    }
    let mut exit_code = 0;
    let exit_ok = unsafe { GetExitCodeProcess(process.0, &mut exit_code) };
    let stdout = captured_text(
        out_reader
            .join()
            .map_err(|_| anyhow!("读取 stdout 的线程失败"))??,
    );
    let stderr = captured_text(
        err_reader
            .join()
            .map_err(|_| anyhow!("读取 stderr 的线程失败"))??,
    );
    wait_result?;
    if exit_ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if token_changed() {
        bail!("令牌已更换或作废，命令已终止");
    }
    Ok(
        json!({"exit_code":exit_code,"timed_out":timed_out,"cancelled":session.active().is_err(),
        "stdout":stdout.0,"stderr":stderr.0,
        "stdout_truncated":stdout.1,"stderr_truncated":stderr.1}),
    )
}

const BACKGROUND_LIFETIME: Duration = Duration::from_secs(24 * 3600);
const BACKGROUND_LIMIT: usize = 3;
const BACKGROUND_HISTORY: usize = 32;
const BACKGROUND_POLL: Duration = Duration::from_millis(200);
const BACKGROUND_LINES: usize = 200;
const BACKGROUND_LOG_LIMIT: u64 = 256 << 20;

struct BackgroundProcess {
    job: OwnedHandle,
    process: OwnedHandle,
}

enum BackgroundState {
    Running(BackgroundProcess),
    Done {
        status: &'static str,
        elapsed: Duration,
        exit_code: Option<u32>,
    },
}

struct BackgroundTask {
    id: String,
    peer: String,
    revision: u64,
    account: String,
    name: String,
    command: String,
    started: Instant,
    state: BackgroundState,
    output: File,
    output_path: PathBuf,
    audit_path: PathBuf,
    ip: String,
}

impl BackgroundTask {
    fn visible_to(&self, owner: Option<(&str, u64, &str)>) -> bool {
        owner.map_or(true, |(peer, revision, account)| {
            self.peer == peer && self.revision == revision && self.account == account
        })
    }

    fn running(&self) -> bool {
        matches!(self.state, BackgroundState::Running(_))
    }

    fn summary(&self) -> Value {
        let (status, elapsed, exit_code) = match self.state {
            BackgroundState::Running(_) => ("running", self.started.elapsed(), None),
            BackgroundState::Done {
                status,
                elapsed,
                exit_code,
            } => (status, elapsed, exit_code),
        };
        json!({"id":self.id,"name":self.name,"command":self.command,
            "status":status,"elapsed_secs":elapsed.as_secs(),"exit_code":exit_code})
    }

    fn audit(&self, event: &str, decision: &str, exit_code: Option<u32>, error: Option<&str>) {
        audit(
            &self.audit_path,
            &self.ip,
            event,
            json!({"action":event,"id":self.id,"peer_id":self.peer,"name":self.name,"command":self.command}),
            decision,
            error.is_none(),
            exit_code.map(i64::from),
            error,
        );
    }

    fn finish(&mut self, status: &'static str, mut error: Option<String>) {
        use winapi::um::{
            jobapi2::TerminateJobObject, processthreadsapi::GetExitCodeProcess,
            synchapi::WaitForSingleObject, winbase::WAIT_OBJECT_0,
        };
        let elapsed = self.started.elapsed();
        let state = std::mem::replace(
            &mut self.state,
            BackgroundState::Done {
                status,
                elapsed,
                exit_code: None,
            },
        );
        let BackgroundState::Running(BackgroundProcess { job, process }) = state else {
            self.state = state;
            return;
        };
        if status != "finished" && unsafe { TerminateJobObject(job.as_raw_handle() as _, 1) } == 0 {
            error.get_or_insert_with(|| std::io::Error::last_os_error().to_string());
        }
        // Closing the last Job handle also terminates the entire tree if the explicit stop failed.
        drop(job);
        let mut code = 0;
        let exit_code = (unsafe { WaitForSingleObject(process.as_raw_handle() as _, 1000) }
            == WAIT_OBJECT_0
            && unsafe { GetExitCodeProcess(process.as_raw_handle() as _, &mut code) } != 0)
            .then_some(code);
        self.state = BackgroundState::Done {
            status,
            elapsed,
            exit_code,
        };
        let event = match status {
            "finished" => "background_finished",
            "timed_out" => "background_timed_out",
            _ => "background_stopped",
        };
        self.audit(event, "auto", exit_code, error.as_deref());
    }
}

fn background_event_name(store: &TokenStore, generation: u64) -> Vec<u16> {
    let scope = token_hash(store.path.to_string_lossy().as_bytes());
    crate::platform::wide_string(&format!(
        "Local\\zhidie_bridge_background_{scope}_{generation}"
    ))
}

fn open_background_event(
    store: &TokenStore,
    generation: u64,
    access: u32,
) -> ResultType<Option<OwnedHandle>> {
    use winapi::{shared::winerror::ERROR_FILE_NOT_FOUND, um::synchapi::OpenEventW};
    let name = background_event_name(store, generation);
    let event = unsafe { OpenEventW(access, 0, name.as_ptr()) };
    if event.is_null() {
        let error = std::io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
            Ok(None)
        } else {
            Err(error.into())
        };
    }
    Ok(Some(unsafe { OwnedHandle::from_raw_handle(event as _) }))
}

fn background_event_exists(store: &TokenStore, generation: u64) -> bool {
    use winapi::um::winnt::SYNCHRONIZE;
    open_background_event(store, generation, SYNCHRONIZE).map_or(true, |event| event.is_some())
}

fn signal_background_stop(store: &TokenStore, generation: u64) -> ResultType<()> {
    use winapi::um::{synchapi::SetEvent, winnt::EVENT_MODIFY_STATE};
    if let Some(event) = open_background_event(store, generation, EVENT_MODIFY_STATE)? {
        if unsafe { SetEvent(event.as_raw_handle() as _) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

fn check_background_capacity(tasks: &[BackgroundTask]) -> ResultType<()> {
    if tasks.iter().filter(|task| task.running()).count() >= BACKGROUND_LIMIT {
        bail!("已有 3 个后台任务在运行，请等待任务结束或先停止一个");
    }
    Ok(())
}

fn background_owner(session: &Session) -> ResultType<(&str, u64, &str)> {
    let peer = session.grant.peer_id.as_str();
    let file = session.tokens.snapshot()?;
    let record = file
        .tokens
        .get(peer)
        .ok_or_else(|| anyhow!("令牌记录不存在"))?;
    let access = session.access.lock().unwrap();
    let hash = access
        .token
        .as_deref()
        .ok_or_else(|| anyhow!("令牌未就绪"))?;
    valid_token_record(record, hash, unix_ms(SystemTime::now()))?;
    Ok((peer, record.revision, &session.background_account))
}

fn start_background(
    session: &Session,
    command: &str,
    cwd: &Path,
    name: Option<&str>,
    lifetime: Duration,
) -> ResultType<Value> {
    use winapi::um::{processthreadsapi::ResumeThread, synchapi::CreateEventW};
    let store = &session.tokens;
    let id = uuid::Uuid::new_v4().to_string();
    let output = store
        .path
        .with_file_name(format!("zhidie-bridge-background-{id}.log"));
    sweep_old_background_logs(&output);
    session.commit(|| {
        // The tray writes this same token file from another process. Hold its lock until launch.
        let hash = session
            .access
            .lock()
            .unwrap()
            .token
            .clone()
            .ok_or_else(|| anyhow!("令牌未就绪"))?;
        let _disk = TokenFileLock::acquire(&store.path)?;
        let tokens = read_token_file(&store.path)?;
        let peer = &session.grant.peer_id;
        if tokens.stop_all_ms != session.stop_all_ms {
            bail!("已关闭全部本机桥");
        }
        let record = tokens
            .tokens
            .get(peer)
            .ok_or_else(|| anyhow!("令牌记录不存在"))?;
        valid_token_record(record, &hash, unix_ms(SystemTime::now()))?;
        let mut tasks = store.background.lock().unwrap();
        check_background_capacity(&tasks)?;
        let event_name = background_event_name(store, tokens.stop_all_ms);
        let event = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, event_name.as_ptr()) };
        if event.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let event = unsafe { OwnedHandle::from_raw_handle(event as _) };
        let log = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(SHARE_READ_WRITE)
            .open(&output)?;
        let started = Instant::now();
        let launch = (|| {
            // Read through the original log file, even if the path is replaced after exit.
            let reader = File::open(&output)?;
            let (process, thread) = prepare_background_process(command, cwd, log)?;
            let monitor_id = id.clone();
            let registry = Arc::downgrade(&store.background);
            std::thread::Builder::new()
                .name("zhidie-bridge-background".into())
                .spawn(move || {
                    monitor_background(registry, &monitor_id, event, started + lifetime);
                })?;
            if unsafe { ResumeThread(thread.as_raw_handle() as _) } == u32::MAX {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok((process, reader))
        })();
        let (process, reader) = match launch {
            Ok(launched) => launched,
            Err(error) => {
                remove_background_log(&output);
                return Err(error);
            }
        };
        let task = BackgroundTask {
            id,
            peer: peer.clone(),
            revision: record.revision,
            account: session.background_account.clone(),
            name: name
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or("PowerShell")
                .chars()
                .take(80)
                .collect(),
            command: command
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(180)
                .collect(),
            started,
            state: BackgroundState::Running(process),
            output: reader,
            output_path: output,
            audit_path: session.audit_path.clone(),
            ip: session.remote_ip().to_string(),
        };
        let summary = task.summary();
        task.audit("start_background", "allow", None, None);
        tasks.push(task);
        Ok(summary)
    })
}

fn prepare_background_process(
    command: &str,
    cwd: &Path,
    log: File,
) -> ResultType<(BackgroundProcess, OwnedHandle)> {
    use winapi::um::{
        fileapi::{CreateFileW, OPEN_EXISTING},
        handleapi::SetHandleInformation,
        jobapi2::{AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject},
        minwinbase::SECURITY_ATTRIBUTES,
        processthreadsapi::{
            CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
            TerminateProcess, UpdateProcThreadAttribute, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROCESS_INFORMATION,
        },
        winbase::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, EXTENDED_STARTUPINFO_PRESENT, HANDLE_FLAG_INHERIT,
            STARTF_USESTDHANDLES, STARTUPINFOEXW,
        },
        winnt::{
            JobObjectExtendedLimitInformation, GENERIC_READ, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
    };
    let application = powershell_path()?;
    let commandline = format!(
        "\"{}\" -NoLogo -NoProfile -NonInteractive -EncodedCommand {}",
        application.display(),
        command_encoded(command)
    );
    let mut commandline: Vec<u16> = commandline.encode_utf16().chain(Some(0)).collect();
    if commandline.len() > 32767 {
        bail!("命令超过 Windows 命令行长度限制");
    }
    let job = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
    if job.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(job as _) };
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle() as _,
            JobObjectExtendedLimitInformation,
            &mut limits as *mut _ as _,
            std::mem::size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: 1,
    };
    let stdin = Handle::new(unsafe {
        CreateFileW(
            wide(Path::new("NUL")).as_ptr(),
            GENERIC_READ,
            3,
            &mut attributes,
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    })?;
    let log_handle = log.as_raw_handle() as _;
    if unsafe { SetHandleInformation(log_handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut attribute_size = 0;
    unsafe {
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attribute_size);
    }
    if attribute_size == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut storage = vec![0usize; attribute_size.div_ceil(std::mem::size_of::<usize>())];
    let list = storage.as_mut_ptr() as _;
    if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut attribute_size) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    struct AttributeList(LPPROC_THREAD_ATTRIBUTE_LIST);
    impl Drop for AttributeList {
        fn drop(&mut self) {
            unsafe {
                DeleteProcThreadAttributeList(self.0);
            }
        }
    }
    let list = AttributeList(list);
    let mut inherited = [stdin.0, log_handle];
    // PROC_THREAD_ATTRIBUTE_HANDLE_LIST
    if unsafe {
        UpdateProcThreadAttribute(
            list.0,
            0,
            0x00020002,
            inherited.as_mut_ptr() as _,
            std::mem::size_of_val(&inherited),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = stdin.0;
    startup.StartupInfo.hStdOutput = log_handle;
    startup.StartupInfo.hStdError = log_handle;
    startup.lpAttributeList = list.0;
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe {
        CreateProcessW(
            wide(&application).as_ptr(),
            commandline.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            1,
            CREATE_NO_WINDOW | CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT,
            std::ptr::null_mut(),
            wide(cwd).as_ptr(),
            &mut startup.StartupInfo,
            &mut info,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess as _) };
    let thread = unsafe { OwnedHandle::from_raw_handle(info.hThread as _) };
    if unsafe { AssignProcessToJobObject(job.as_raw_handle() as _, info.hProcess) } == 0 {
        let error = std::io::Error::last_os_error();
        if unsafe { TerminateProcess(info.hProcess, 1) } == 0 {
            log::warn!(
                "zhidie bridge terminate suspended process: {}",
                std::io::Error::last_os_error()
            );
        }
        return Err(error.into());
    }
    Ok((BackgroundProcess { job, process }, thread))
}

fn background_job_active(job: &OwnedHandle) -> ResultType<bool> {
    use winapi::um::{
        jobapi2::QueryInformationJobObject,
        winnt::{JobObjectBasicAccountingInformation, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION},
    };
    let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe {
        QueryInformationJobObject(
            job.as_raw_handle() as _,
            JobObjectBasicAccountingInformation,
            &mut info as *mut _ as _,
            std::mem::size_of_val(&info) as u32,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(info.ActiveProcesses != 0)
}

fn monitor_background(
    registry: Weak<Mutex<Vec<BackgroundTask>>>,
    id: &str,
    stop: OwnedHandle,
    deadline: Instant,
) {
    use winapi::um::{
        synchapi::WaitForSingleObject,
        winbase::{WAIT_FAILED, WAIT_OBJECT_0},
    };
    loop {
        let wait = BACKGROUND_POLL.min(deadline.saturating_duration_since(Instant::now()));
        let signal = unsafe {
            WaitForSingleObject(stop.as_raw_handle() as _, wait.as_millis().max(1) as u32)
        };
        let wait_error = (signal == WAIT_FAILED).then(std::io::Error::last_os_error);
        let Some(registry) = registry.upgrade() else {
            return;
        };
        let mut tasks = registry.lock().unwrap();
        let Some(task) = tasks.iter_mut().find(|task| task.id == id) else {
            return;
        };
        let BackgroundState::Running(process) = &task.state else {
            return;
        };
        let (status, error) = if signal == WAIT_OBJECT_0 {
            ("stopped", None)
        } else if let Some(error) = wait_error {
            ("stopped", Some(error.to_string()))
        } else {
            match background_job_active(&process.job) {
                Ok(false) => ("finished", None),
                Ok(true) if Instant::now() >= deadline => ("timed_out", None),
                Ok(true) if task.output.metadata().map_or(false, |meta| meta.len() > BACKGROUND_LOG_LIMIT) =>
                    ("stopped", Some("输出超过 256 MB，已停止，以免写满磁盘".to_owned())),
                Ok(true) => continue,
                Err(error) => ("stopped", Some(error.to_string())),
            }
        };
        task.finish(status, error);
        prune_background_history(&mut tasks);
        return;
    }
}

fn prune_background_history(tasks: &mut Vec<BackgroundTask>) {
    let completed = tasks.iter().filter(|task| !task.running()).count();
    for _ in BACKGROUND_HISTORY..completed {
        if let Some((_, index)) = tasks.iter().enumerate().filter_map(|(index, task)| {
            match task.state {
                BackgroundState::Done { elapsed, .. } => Some((task.started + elapsed, index)),
                BackgroundState::Running(_) => None,
            }
        }).min() {
            let task = tasks.remove(index);
            remove_background_log(&task.output_path);
        }
    }
}

/// Logs of tasks from earlier runs of the app are never listed again: drop those a week old,
/// once per process. A log still held open by a running task can't be deleted and stays.
fn sweep_old_background_logs(sample: &Path) {
    static SWEPT: std::sync::Once = std::sync::Once::new();
    SWEPT.call_once(|| {
        let Some(dir) = sample.parent() else { return };
        let Ok(entries) = fs::read_dir(dir) else { return };
        let week = Duration::from_secs(7 * 24 * 3600);
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let old = entry.metadata().ok().and_then(|meta| meta.modified().ok())
                .and_then(|modified| modified.elapsed().ok())
                .map_or(false, |age| age > week);
            if old && name.starts_with("zhidie-bridge-background-") && name.ends_with(".log") {
                remove_background_log(&entry.path());
            }
        }
    });
}

fn remove_background_log(path: &Path) {
    if let Err(error) = fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log::warn!("zhidie bridge remove background log: {error}");
        }
    }
}

fn background_list(store: &TokenStore, owner: Option<(&str, u64, &str)>) -> Vec<Value> {
    store
        .background
        .lock()
        .unwrap()
        .iter()
        .rev()
        .filter(|task| task.visible_to(owner))
        .map(BackgroundTask::summary)
        .collect()
}

fn background_list_for_account(store: &TokenStore, account: &str) -> Vec<Value> {
    store
        .background
        .lock()
        .unwrap()
        .iter()
        .rev()
        .filter(|task| task.account == account)
        .map(BackgroundTask::summary)
        .collect()
}

fn background_status(session: &Session, id: Option<&str>) -> ResultType<Value> {
    let owner = Some(background_owner(session)?);
    let Some(id) = id else {
        return Ok(json!({"tasks":background_list(&session.tokens, owner)}));
    };
    let tasks = session.tokens.background.lock().unwrap();
    let task = tasks
        .iter()
        .find(|task| task.id == id && task.visible_to(owner))
        .ok_or_else(|| anyhow!("找不到后台任务"))?;
    let (output, truncated) = background_tail(&task.output)?;
    let mut summary = task.summary();
    summary["output"] = json!(output);
    summary["output_truncated"] = json!(truncated);
    Ok(summary)
}

fn background_tail(mut file: &File) -> ResultType<(String, bool)> {
    let len = file.metadata()?.len();
    let offset = len.saturating_sub(MAX_OUTPUT as u64);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(len - offset).read_to_end(&mut bytes)?;
    let mut output = String::from_utf8_lossy(&bytes).into_owned();
    let mut cut = output.len().saturating_sub(MAX_OUTPUT);
    while !output.is_char_boundary(cut) {
        cut += 1;
    }
    let lines = output.strip_suffix('\n').unwrap_or(&output);
    if let Some((newline, _)) = lines.rmatch_indices('\n').nth(BACKGROUND_LINES - 1) {
        cut = cut.max(newline + 1);
    }
    output.drain(..cut);
    Ok((output, offset != 0 || cut != 0))
}

fn stop_background_task(
    store: &TokenStore,
    id: &str,
    owner: Option<(&str, u64, &str)>,
) -> ResultType<Value> {
    let mut tasks = store.background.lock().unwrap();
    let task = tasks
        .iter_mut()
        .find(|task| task.id == id && task.visible_to(owner))
        .ok_or_else(|| anyhow!("找不到后台任务"))?;
    task.finish("stopped", None);
    let summary = task.summary();
    prune_background_history(&mut tasks);
    Ok(summary)
}

fn stop_background_tasks(store: &TokenStore, peer: Option<&str>) {
    let mut tasks = store.background.lock().unwrap();
    for task in tasks
        .iter_mut()
        .filter(|task| task.running() && peer.map_or(true, |peer| task.peer == peer))
    {
        task.finish("stopped", None);
    }
    prune_background_history(&mut tasks);
}

pub fn stop_background_local(id: &str) -> ResultType<()> {
    stop_background_task(&TOKENS, id, None).map(|_| ())
}

fn firewall_target(value: &str, now: u64) -> Option<(u16, IpAddr)> {
    let value: Value = serde_json::from_str(value).ok()?;
    let port = value["port"]
        .as_u64()
        .filter(|port| (1024..=65535).contains(port))? as u16;
    let remote = value["remote"].as_str().and_then(tailnet_ip)?;
    let beat = value["beat"].as_u64()?;
    if beat > now || now - beat > 90 {
        return None;
    }
    Some((port, remote))
}
fn firewall_script(target: Option<(u16, IpAddr)>) -> String {
    let mut script = "$ErrorActionPreference='Stop'; $rule=Get-NetFirewallRule -ErrorAction Stop | Where-Object { $_.Name -eq 'ZhidieBridge' }; ".to_owned();
    if let Some((port, remote)) = target {
        script.push_str(&format!("if ($rule) {{ $rule | Set-NetFirewallRule -LocalPort {port} -RemoteAddress '{remote}' -ErrorAction Stop | Out-Null }} else {{ "));
        script.push_str(&format!("New-NetFirewallRule -Name 'ZhidieBridge' -DisplayName 'ZhidieBridge' -Direction Inbound -Action Allow -Protocol TCP -LocalPort {port} -RemoteAddress '{remote}' -InterfaceAlias 'ZhidieLAN' -Profile Any -ErrorAction Stop | Out-Null"));
        script.push_str(" }");
    } else {
        script.push_str("$rule | Remove-NetFirewallRule -ErrorAction Stop");
    }
    script
}
fn firewall_query() -> &'static str {
    r#"$ErrorActionPreference='Stop'
$rule=@(Get-NetFirewallRule -ErrorAction Stop | Where-Object { $_.Name -eq 'ZhidieBridge' })
$aliases=@(if ($rule.Count) { $rule | Get-NetFirewallInterfaceFilter -ErrorAction Stop | ForEach-Object { $_.InterfaceAlias } })
$remote=@(if ($rule.Count) { $rule | Get-NetFirewallAddressFilter -ErrorAction Stop | ForEach-Object { $_.RemoteAddress } })
$ports=@(if ($rule.Count) { $rule | Get-NetFirewallPortFilter -ErrorAction Stop | ForEach-Object { [string]$_.LocalPort } })
$adapter=@(Get-NetAdapter -IncludeHidden -ErrorAction Stop | Where-Object { $_.Name -eq 'ZhidieLAN' })
@{exists=($rule.Count -gt 0); aliases=$aliases; remote=$remote; ports=$ports; adapter=($adapter.Count -eq 1)} | ConvertTo-Json -Compress
"#
}
fn firewall_repair_script(target: Option<(u16, IpAddr)>, current: &Value) -> ResultType<Option<String>> {
    let exists = current["exists"].as_bool().ok_or_else(|| anyhow!("本机桥防火墙查询结果无效"))?;
    let Some((port, remote)) = target else { return Ok(exists.then(|| firewall_script(None))); };
    let interface_ok = current["adapter"] == true && current["aliases"].as_array().map_or(false, |aliases| {
        aliases.len() == 1 && aliases[0].as_str().map_or(false, |alias| alias.eq_ignore_ascii_case("ZhidieLAN"))
    });
    if exists && !interface_ok {
        return Ok(Some(format!("$ErrorActionPreference='Stop'; Get-NetAdapter -Name 'ZhidieLAN' -IncludeHidden -ErrorAction Stop | Out-Null; Remove-NetFirewallRule -Name 'ZhidieBridge' -ErrorAction Stop; {}", firewall_script(target))));
    }
    if exists && current["remote"] == json!([remote.to_string()]) && current["ports"] == json!([port.to_string()]) {
        return Ok(None);
    }
    Ok(Some(firewall_script(target)))
}
fn run_firewall_script(script: &str) -> ResultType<String> {
    use std::os::windows::process::CommandExt;
    let mut child = Command::new(powershell_path()?)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &command_encoded(script),
        ])
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                bail!("本机桥防火墙命令失败：{status}");
            }
            let output = child.wait_with_output()?;
            return Ok(String::from_utf8(output.stdout)?);
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            bail!("本机桥防火墙命令超时");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
fn apply_firewall(target: Option<(u16, IpAddr)>) -> ResultType<()> {
    let current: Value = serde_json::from_str(&run_firewall_script(firewall_query()).context("ZhidieBridge 接口查询失败")?)?;
    if let Some(script) = firewall_repair_script(target, &current)? {
        run_firewall_script(&script).context("ZhidieBridge 规则更新失败")?;
    }
    Ok(())
}
pub fn start_service() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !crate::platform::is_root() || STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Err(error) = std::thread::Builder::new()
        .name("zhidie-bridge-firewall".into())
        .spawn(|| {
            crate::zhidie_t3::heartbeat(&Value::Null);
            let mut applied = None;
            let mut initialized = false;
            let mut next_check = Instant::now();
            let mut retrying = false;
            loop {
                let target = if initialized {
                    firewall_target(
                        &Config::get_option(FW_OPTION),
                        unix_ms(SystemTime::now()) / 1000,
                    )
                } else {
                    None
                };
                if ((!initialized || target.is_some()) && Instant::now() >= next_check)
                    || (!retrying && (!initialized || target != applied)) {
                    match apply_firewall(target) {
                        Ok(()) => {
                            applied = target;
                            initialized = true;
                            retrying = false;
                            next_check = Instant::now() + Duration::from_secs(30);
                        }
                        Err(error) => {
                            // A failed replacement may have left the previous allow rule installed.
                            if let Err(cleanup) = apply_firewall(None) {
                                log::trace!("zhidie bridge firewall cleanup: {cleanup}");
                            }
                            hbb_common::throttled_log!(
                                Duration::from_secs(60),
                                warn,
                                "zhidie bridge firewall: {error:#}"
                            );
                            initialized = false;
                            retrying = true;
                            next_check = Instant::now() + Duration::from_secs(60);
                        }
                    }
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        })
    {
        STARTED.store(false, Ordering::Release);
        log::warn!("zhidie bridge firewall thread: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpStream, os::windows::process::CommandExt};

    const TOKEN: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    #[test]
    fn zhidie_addr_bridge_firewall_rebinds_stale_interface() {
        let target = Some((3774, "100.88.0.1".parse().unwrap()));
        let mut current = json!({"exists":true,"adapter":true,"aliases":["ZhidieLAN"],"remote":["100.88.0.1"],"ports":["3774"]});
        assert!(firewall_repair_script(target, &current).unwrap().is_none());
        for aliases in [json!(["14918723521478656"]), json!([14918723521478656u64]), json!(["OldLAN"]), json!([])] {
            current["aliases"] = aliases;
            let script = firewall_repair_script(target, &current).unwrap().unwrap();
            assert!(script.contains("Remove-NetFirewallRule -Name 'ZhidieBridge'"));
            assert!(script.contains("New-NetFirewallRule -Name 'ZhidieBridge'"));
            assert!(script.contains("-LocalPort 3774 -RemoteAddress '100.88.0.1' -InterfaceAlias 'ZhidieLAN'"));
            assert!(!script.contains("100.88.0.0/16") && !script.contains("-InterfaceAlias Any"));
        }
        current["aliases"] = json!(["ZhidieLAN"]);
        current["adapter"] = json!(false);
        assert!(firewall_repair_script(target, &current).unwrap().unwrap().contains("Remove-NetFirewallRule"));
    }

    #[test]
    fn zhidie_addr_bridge_updates_remote_and_firewall_keeps_token() {
        let fixture = Fixture::new(false, "100.88.0.7", Duration::from_millis(50));
        let session = &fixture.session;
        let hash = token_hash(TOKEN.as_bytes());
        authorize_token(session, &hash).unwrap();
        let mut published = String::new();
        update_remote_address(session, &json!({"lan_ip":"100.88.0.1"}), |value| { published = value; Ok(()) }).unwrap();
        assert_eq!(session.remote_ip().to_string(), "100.88.0.1");
        let target = firewall_target(&published, unix_ms(SystemTime::now()) / 1000).unwrap();
        assert_eq!(target.1.to_string(), "100.88.0.1");
        let script = firewall_script(Some(target));
        assert!(script.contains("Set-NetFirewallRule -LocalPort") && script.contains("-RemoteAddress '100.88.0.1'"));
        assert!(!script.contains("100.88.0.7") && !script.contains("100.88.0.0/16") && !script.contains("Remove-NetFirewallRule"));
        for missing in [json!({}), json!({"lan_ip":""}), json!({"lan_ip":"100.88.0.0/16"})] {
            assert!(update_remote_address(session, &missing, |_| panic!("missing address must not be published")).is_err());
            assert_eq!(session.remote_ip().to_string(), "100.88.0.1");
        }
        authorize_token(session, &hash).unwrap();
        assert!(fs::read_to_string(&session.audit_path).unwrap().contains("address_change"));
    }
    struct Fixture {
        session: Arc<Session>,
        directory: PathBuf,
    }
    impl Fixture {
        fn new(write: bool, remote: &str, approval_timeout: Duration) -> Self {
            let directory =
                std::env::temp_dir().join(format!("zhidie_bridge_{}", uuid::Uuid::new_v4()));
            let root = directory.join("grant");
            fs::create_dir_all(&root).unwrap();
            fs::create_dir(directory.join("outside")).unwrap();
            let root = from_final(fs::canonicalize(root).unwrap()).unwrap();
            let grant = Grant {
                peer_id: "test-peer".into(),
                remote_ip: remote.into(),
                folders: vec![root.to_string_lossy().into_owned()],
                write,
                expires_at: None,
            };
            let session = new_session(
                grant,
                "127.0.0.1".parse().unwrap(),
                remote.parse().unwrap(),
                vec![root],
                forbidden_paths().unwrap(),
                0,
                approval_timeout,
                directory.join("audit.jsonl"),
            )
            .unwrap();
            let record = grant_token("test-peer", token_hash(TOKEN.as_bytes()), &TokenIssue {
                store: session.tokens.clone(), previous: None, stop_all_ms: 0,
                ttl_ms: token_ttl_ms("1d").unwrap(), url: session_url(&session), rotate: false,
            }).unwrap();
            *session.issue_base.lock().unwrap() = Some(record_version(&record));
            session.access.lock().unwrap().token = Some(record.sha256);
            Self { session, directory }
        }
        fn root(&self) -> &Path {
            &self.session.roots[0]
        }
        fn http(&self, method: &str, token: &str, origin: bool, value: Value) -> (u16, String) {
            let body = value.to_string();
            let request = format!("{method} /mcp HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                if origin {"Origin: https://example.com\r\n"} else {""},body.len());
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.session.port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 8192];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => bytes.extend_from_slice(&buffer[..count]),
                    Err(error)
                        if error.kind() == std::io::ErrorKind::ConnectionReset
                            && !bytes.is_empty() =>
                    {
                        break
                    }
                    Err(error) => panic!("HTTP read: {error}"),
                }
            }
            let response = String::from_utf8(bytes).unwrap();
            let (head, body) = response.split_once("\r\n\r\n").unwrap();
            (
                head.split_whitespace().nth(1).unwrap().parse().unwrap(),
                body.to_owned(),
            )
        }
        fn approved(&self, tool: &str, args: Value, decision: &str) -> Value {
            let session = self.session.clone();
            let name = tool.to_owned();
            let work = std::thread::spawn(move || call_tool(&session, &name, &args));
            let deadline = Instant::now() + Duration::from_secs(5);
            let id = loop {
                if let Some(id) = self
                    .session
                    .access
                    .lock()
                    .unwrap()
                    .pending
                    .keys()
                    .next()
                    .copied()
                {
                    break id;
                }
                assert!(!work.is_finished(), "tool failed before approval");
                assert!(Instant::now() < deadline, "no pending approval");
                std::thread::sleep(Duration::from_millis(5));
            };
            if tool == "start_background" {
                assert!(!decide_for(&self.session, id, "allow_10m"));
            }
            assert!(decide_for(&self.session, id, decision));
            work.join().unwrap()
        }

        fn background(&self, command: &str) -> String {
            let result = self.approved("start_background", json!({
                "command":command,"cwd":self.root(),"name":"测试任务",
            }), "allow");
            tool_value(&result)["id"].as_str().unwrap().to_owned()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            stop_background_tasks(&self.session.tokens, None);
            self.session.close();
            let deadline = Instant::now() + Duration::from_secs(3);
            while Arc::strong_count(&self.session) > 1 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            Arc::get_mut(&mut self.session)
                .unwrap()
                ._root_handles
                .clear();
            fs::remove_dir_all(&self.directory).unwrap();
        }
    }
    fn text(value: &Value) -> &str {
        value["content"][0]["text"].as_str().unwrap()
    }

    fn tool_value(result: &Value) -> Value {
        assert_eq!(result["isError"], false, "{}", text(result));
        serde_json::from_str(text(result)).unwrap()
    }

    fn wait_for_background(mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !ready() {
            assert!(Instant::now() < deadline, "后台任务未在测试期限内更新");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn token_ping(fixture: &Fixture, token: &str) -> u16 {
        fixture.http("POST", token, false, json!({"jsonrpc":"2.0","id":1,"method":"ping"})).0
    }
    #[test]
    fn zhidie_bridge_anything_to_stop() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        let store = &fixture.session.tokens;
        assert!(anything_to_stop_for(false, store));

        revoke_token(store, "test-peer").unwrap();
        assert!(!anything_to_stop_for(false, store));
        assert!(anything_to_stop_for(true, store));

        fs::write(&store.path, "invalid json").unwrap();
        assert!(anything_to_stop_for(false, store));
    }
    #[test]
    fn zhidie_bridge_token_hash_only() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        let file = fs::read_to_string(&fixture.session.tokens.path).unwrap();
        assert!(!file.contains(TOKEN));
        assert!(file.contains(&token_hash(TOKEN.as_bytes())));
    }
    #[test]
    fn zhidie_bridge_token_expiry_does_not_queue_cloud_cleanup() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        assert_eq!(token_ping(&fixture, TOKEN), 200);
        fixture.session.tokens.update(|file| {
            file.tokens.get_mut("test-peer").unwrap().expires_ms = unix_ms(SystemTime::now());
            Ok(())
        }).unwrap();
        assert_eq!(token_ping(&fixture, TOKEN), 401);
        assert_eq!(fixture.session.tokens.snapshot().unwrap().tokens["test-peer"].state, "expired");
        assert!(!fixture.session.tokens.snapshot().unwrap().tokens["test-peer"].cleanup_pending);
    }
    #[test]
    fn zhidie_bridge_token_revoke_next_request() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        assert_eq!(token_ping(&fixture, TOKEN), 200);
        revoke_token(&fixture.session.tokens, "test-peer").unwrap();
        assert_eq!(token_ping(&fixture, TOKEN), 401);
        assert!(!fixture.session.tokens.snapshot().unwrap().tokens["test-peer"].cleanup_pending);
    }
    #[test]
    fn zhidie_bridge_token_rotate_replaces_old() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        let fresh = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
        let file = fixture.session.tokens.snapshot().unwrap();
        let issue = TokenIssue { store: fixture.session.tokens.clone(),
            previous: file.tokens.get("test-peer").map(record_version), stop_all_ms: file.stop_all_ms,
            ttl_ms: token_ttl_ms("7d").unwrap(), url: session_url(&fixture.session), rotate: true };
        let record = grant_token("test-peer", token_hash(fresh.as_bytes()), &issue).unwrap();
        fixture.session.access.lock().unwrap().token = Some(record.sha256);
        assert_eq!(token_ping(&fixture, TOKEN), 401);
        assert_eq!(token_ping(&fixture, fresh), 200);
    }
    #[test]
    fn zhidie_bridge_token_stop_all_other_writer() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        assert_eq!(token_ping(&fixture, TOKEN), 200);
        let other_process = TokenStore::new(fixture.session.tokens.path.clone());
        stop_all_tokens(&other_process).unwrap();
        assert_eq!(token_ping(&fixture, TOKEN), 401);
        let deadline = Instant::now() + Duration::from_secs(3);
        while TcpStream::connect((Ipv4Addr::LOCALHOST, fixture.session.port)).is_ok() {
            assert!(Instant::now() < deadline, "listener stayed open after stop_all");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!other_process.snapshot().unwrap().tokens["test-peer"].cleanup_pending);
    }
    #[test]
    fn zhidie_bridge_token_concurrent_writers() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let writers: Vec<_> = ["peer-a", "peer-b"].into_iter().map(|peer| {
            let store = Arc::new(TokenStore::new(fixture.session.tokens.path.clone()));
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                grant_token(peer, token_hash(peer.as_bytes()), &TokenIssue {
                    store, previous: None, stop_all_ms: 0, ttl_ms: token_ttl_ms("1d").unwrap(),
                    url: "127.0.0.1:3774".into(), rotate: false,
                }).unwrap();
            })
        }).collect();
        for writer in writers { writer.join().unwrap(); }
        let file = fixture.session.tokens.snapshot().unwrap();
        for peer in ["test-peer", "peer-a", "peer-b"] { assert!(file.tokens.contains_key(peer)); }
    }
    #[test]
    fn zhidie_bridge_token_audit_fingerprint_without_plaintext() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        assert_eq!(token_ping(&fixture, TOKEN), 200);
        let text = fs::read_to_string(&fixture.session.audit_path).unwrap();
        assert!(!text.contains(TOKEN));
        let entries: Vec<Value> = text.lines().map(|line|serde_json::from_str(line).unwrap()).collect();
        assert!(entries.iter().any(|r|r["action"] == "ping" && r["fingerprint"] == token_hash(TOKEN.as_bytes())[..8]));
        let events = fs::read_to_string(fixture.directory.join("zhidie-bridge-audit.jsonl")).unwrap();
        assert!(!events.contains(TOKEN));
        assert!(events.lines().any(|line|serde_json::from_str::<Value>(line).unwrap()["action"] == "grant"));
    }
    #[test]
    fn zhidie_bridge_token_rotate_cancels_pending_approval() {
        let fixture = Fixture::new(true, "127.0.0.1", Duration::from_secs(5));
        let file = fixture.root().join("late.txt");
        let old = token_hash(TOKEN.as_bytes());
        let session = fixture.session.clone();
        let args = json!({"path":file,"content":"x"});
        let work = std::thread::spawn(move || call_tool_as(&session, "write_file", &args, Some(&old)));
        let deadline = Instant::now() + Duration::from_secs(5);
        let id = loop {
            if let Some(id) = fixture.session.access.lock().unwrap().pending.keys().next().copied() { break id; }
            assert!(Instant::now() < deadline, "no pending approval");
            std::thread::sleep(Duration::from_millis(5));
        };
        install_token(&fixture.session, token_hash(b"BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"));
        assert!(!decide_for(&fixture.session, id, "allow"));
        assert_eq!(work.join().unwrap()["isError"], true);
        assert!(!file.exists());
        // Approved after the rotation by a still-pending path: the hash check refuses it too.
        let result = call_tool_as(&fixture.session, "local_info", &json!({}), Some(&token_hash(TOKEN.as_bytes())));
        assert_eq!(result["isError"], true);
    }
    #[test]
    fn zhidie_bridge_token_revoke_beats_inflight_issue() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        revoke_token(&fixture.session.tokens, "test-peer").unwrap();
        let file = fixture.session.tokens.snapshot().unwrap();
        let issue = TokenIssue { store: fixture.session.tokens.clone(),
            previous: file.tokens.get("test-peer").map(record_version), stop_all_ms: file.stop_all_ms,
            ttl_ms: token_ttl_ms("1d").unwrap(), url: session_url(&fixture.session), rotate: false };
        revoke_token(&fixture.session.tokens, "test-peer").unwrap();
        assert!(grant_token("test-peer", token_hash(b"fresh-token-fresh-token-fresh-token"), &issue).is_err());
        assert_eq!(fixture.session.tokens.snapshot().unwrap().tokens["test-peer"].state, "revoked");
    }
    #[test]
    fn zhidie_bridge_token_revoke_before_issue_snapshot() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        assert!(prepare_issue(&fixture.session, "test-peer", token_ttl_ms("1d").unwrap(), true).is_ok());
        // Revoked after the session started but before the issue took its snapshot.
        revoke_token(&fixture.session.tokens, "test-peer").unwrap();
        fixture.session.tokens.update(|file| {
            file.tokens.get_mut("test-peer").unwrap().state = "active".into(); // bypass the session's own close
            Ok(())
        }).unwrap();
        assert!(prepare_issue(&fixture.session, "test-peer", token_ttl_ms("1d").unwrap(), true).is_err());
    }
    #[test]
    fn zhidie_bridge_token_rotate_kills_running_command() {
        let fixture = Fixture::new(true, "127.0.0.1", Duration::from_secs(2));
        let session = fixture.session.clone();
        let root = fixture.root().to_path_buf();
        let started = Instant::now();
        let work = std::thread::spawn(move || run_command(&session, "Start-Sleep -Seconds 30", &root, Duration::from_secs(60)));
        std::thread::sleep(Duration::from_millis(1500));
        install_token(&fixture.session, token_hash(b"CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC"));
        let error = work.join().unwrap().unwrap_err().to_string();
        assert!(error.contains("命令已终止"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(15));
    }
    #[test]
    fn zhidie_bridge_token_epoch_stops_request_under_old_token() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        let old = token_hash(TOKEN.as_bytes());
        assert_eq!(call_tool_as(&fixture.session, "local_info", &json!({}), Some(&old))["isError"], false);
        install_token(&fixture.session, token_hash(b"DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD"));
        assert_eq!(call_tool_as(&fixture.session, "local_info", &json!({}), Some(&old))["isError"], true);
        // The epoch never leaks into later calls on the same thread.
        assert!(REQUEST_EPOCH.with(|epoch| epoch.get()).is_none());
        assert!(fixture.session.active().is_ok());
    }
    #[test]
    fn zhidie_bridge_hardlink_out_of_grant_is_refused() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        let outside = fixture.directory.join("outside-secret.txt");
        fs::write(&outside, "secret outside the grant").unwrap();
        let link = fixture.root().join("link.txt");
        fs::hard_link(&outside, &link).unwrap();
        let result = call_tool(&fixture.session, "read_file", &json!({"path":link}));
        assert_eq!(result["isError"], true);
        assert!(text(&result).contains("硬链接"), "{}", text(&result));
        assert!(!text(&result).contains("secret outside"));
    }
    #[test]
    fn zhidie_bridge_hardlink_move_and_delete_are_refused() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        let outside = fixture.directory.join("outside-move.txt");
        fs::write(&outside, "outside").unwrap();
        let link = fixture.root().join("move-link.txt");
        fs::hard_link(&outside, &link).unwrap();
        let error = open_move_source(&fixture.session, &link).err().expect("hard link accepted");
        assert!(error.to_string().contains("硬链接"), "{error}");
        let single = fixture.root().join("single.txt");
        fs::write(&single, "x").unwrap();
        assert!(open_move_source(&fixture.session, &single).is_ok());
    }
    #[test]
    fn zhidie_bridge_token_change_waits_for_inflight_commit() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(5));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let session = fixture.session.clone();
        let committer = std::thread::spawn(move || session.commit(|| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(())
        }));
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let rotated = Arc::new(AtomicBool::new(false));
        let (session, done) = (fixture.session.clone(), rotated.clone());
        let rotator = std::thread::spawn(move || {
            install_token(&session, token_hash(b"EEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEE"));
            done.store(true, Ordering::Release);
        });
        std::thread::sleep(Duration::from_millis(150));
        assert!(!rotated.load(Ordering::Acquire), "token changed during a side effect");
        release_tx.send(()).unwrap();
        committer.join().unwrap().unwrap();
        rotator.join().unwrap();
        assert!(rotated.load(Ordering::Acquire));
    }
    #[test]
    fn zhidie_bridge_commit_refused_after_token_change() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        let epoch = fixture.session.token_epoch.load(Ordering::Acquire);
        REQUEST_EPOCH.with(|current| current.set(Some(epoch)));
        let _request = RequestEpoch;
        assert!(fixture.session.commit(|| Ok(())).is_ok());
        install_token(&fixture.session, token_hash(b"FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF"));
        let ran = std::cell::Cell::new(false);
        assert!(fixture.session.commit(|| { ran.set(true); Ok(()) }).is_err());
        assert!(!ran.get(), "side effect ran under a replaced token");
    }
    #[test]
    fn zhidie_bridge_install_and_admin_commands_are_flagged() {
        let detail = |command: &str| format!("{command}\n工作目录：C:\\work\\installer-runas");
        assert_eq!(command_risks("run_command", &detail("winget install --id Python.Python.3.12 -e")), (true, false));
        assert_eq!(command_risks("run_command",
            &detail("(Start-Process .\\setup.exe -ArgumentList '/S' -Verb  RunAs -Wait -PassThru).ExitCode")), (true, true));
        assert_eq!(command_risks("run_command", &detail("sudo choco install arduino")), (true, true));
        // The working directory is not the command: a folder named "installer-runas" flags nothing.
        assert_eq!(command_risks("run_command", &detail("Get-ChildItem")), (false, false));
        assert_eq!(command_risks("write_file", "C:\\work\\setup.exe"), (false, false));
        assert!(asks_each_time("run_command", &detail("Start-Process x.exe -Verb RunAs")));
        assert!(!asks_each_time("run_command", &detail("winget install Git.Git")));
        assert!(asks_each_time("start_background", &detail("blender -b")));
    }
    #[test]
    fn zhidie_bridge_allow_10m_does_not_release_queued_items() {
        let fixture = Fixture::new(true, "127.0.0.1", Duration::from_secs(5));
        let spawn = |name: &str| {
            let session = fixture.session.clone();
            let args = json!({"path":fixture.root().join(name),"content":"x"});
            std::thread::spawn(move || call_tool(&session, "write_file", &args))
        };
        let first = spawn("first.txt");
        let deadline = Instant::now() + Duration::from_secs(5);
        let id = loop {
            if let Some(id) = fixture.session.access.lock().unwrap().pending.keys().next().copied() { break id; }
            assert!(Instant::now() < deadline, "no pending approval");
            std::thread::sleep(Duration::from_millis(5));
        };
        let second = spawn("second.txt");
        while fixture.session.access.lock().unwrap().pending.len() < 2 {
            assert!(Instant::now() < deadline, "second approval not queued");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(decide_for(&fixture.session, id, "allow_10m"));
        assert_eq!(first.join().unwrap()["isError"], false);
        let queued = fixture.session.access.lock().unwrap().pending.keys().next().copied().expect("queued item kept");
        assert!(decide_for(&fixture.session, queued, "deny"));
        assert_eq!(second.join().unwrap()["isError"], true);
        assert!(!fixture.root().join("second.txt").exists());
    }
    #[test]
    fn zhidie_bridge_token_ttl_values() {
        for (ttl, hours) in [("1h", 1), ("1d", 24), ("7d", 168), ("30d", 720)] {
            assert_eq!(token_ttl_ms(ttl).unwrap(), hours * 3600 * 1000);
        }
        for bad in ["", "0", "forever", "12h", "1D", " 1d", "365d"] {
            assert!(token_ttl_ms(bad).is_err());
        }
    }

    #[test]
    fn zhidie_bridge_path_boundaries_and_forbidden_ancestors() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        for path in [
            format!("{}\\..\\outside\\secret.txt", fixture.root().display()),
            fixture
                .directory
                .join("outside\\secret.txt")
                .to_string_lossy()
                .into_owned(),
            r"C:\Windows".into(),
            r"\\?\C:\Windows".into(),
            r"\\server\share".into(),
            format!("{}\\file:stream", fixture.root().display()),
        ] {
            assert!(fixture.session.path(&path).is_err(), "accepted {path}");
            assert!(
                call_tool(&fixture.session, "read_file", &json!({"path":path}))["isError"]
                    .as_bool()
                    .unwrap()
            );
        }
        let blocked = forbidden_paths().unwrap();
        for path in &blocked {
            assert!(
                check_folder(&path.to_string_lossy(), &blocked).is_err(),
                "accepted {}",
                path.display()
            );
            let mut ancestor = path.parent();
            while let Some(path) = ancestor {
                assert!(
                    check_folder(&path.to_string_lossy(), &blocked).is_err(),
                    "accepted ancestor {}",
                    path.display()
                );
                ancestor = path.parent();
            }
        }
        assert!(check_folder(&fixture.root().to_string_lossy(), &blocked).is_ok());
        let records = fs::read_to_string(&fixture.session.audit_path).unwrap();
        assert!(records.contains("out_of_scope"));
    }
    #[test]
    fn zhidie_bridge_junction_escape_and_handle_recheck() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        let outside = fixture.directory.join("outside");
        fs::write(outside.join("secret.txt"), "private").unwrap();
        let link = fixture.root().join("link");
        let status = Command::new("cmd.exe")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .creation_flags(0x08000000)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        assert!(fixture
            .session
            .path(&link.join("secret.txt").to_string_lossy())
            .is_err());
        assert!(fixture
            .session
            .checked_file(&link.join("secret.txt"))
            .is_err());
        let result = call_tool(
            &fixture.session,
            "search_files",
            &json!({"path":fixture.root()}),
        );
        assert_eq!(result["isError"], false);
        assert!(!text(&result).contains("secret.txt"));
    }
    #[test]
    fn zhidie_bridge_http_auth_and_methods() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        let ping = json!({"jsonrpc":"2.0","id":1,"method":"ping"});
        assert_eq!(fixture.http("POST", "bad", false, ping.clone()).0, 401);
        assert_eq!(fixture.http("POST", TOKEN, true, ping.clone()).0, 403);
        assert_eq!(fixture.http("GET", TOKEN, false, ping.clone()).0, 405);
        assert_eq!(fixture.http("PUT", TOKEN, false, ping.clone()).0, 404);
        fixture.session.access.lock().unwrap().token = None;
        assert_eq!(fixture.http("POST", TOKEN, false, ping.clone()).0, 401);
        let other = Fixture::new(false, "127.0.0.2", Duration::from_secs(2));
        assert_eq!(other.http("POST", TOKEN, false, ping).0, 401);
    }
    #[test]
    fn zhidie_bridge_http_initialize_list_read_and_batch() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        let file = fixture.root().join("hello.txt");
        fs::write(&file, "用户本机\nsecond\n").unwrap();
        let (_,reply) = fixture.http("POST",TOKEN,false,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}));
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
        assert!(reply["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("用户本机"));
        let (_, reply) = fixture.http(
            "POST",
            TOKEN,
            false,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        );
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["result"]["tools"].as_array().unwrap().len(), 13);
        let (_,reply) = fixture.http("POST",TOKEN,false,json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read_file","arguments":{"path":file,"start_line":1,"end_line":1}}}));
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["result"]["isError"], false);
        let result: Value = serde_json::from_str(text(&reply["result"])).unwrap();
        assert_eq!(result["text"], "用户本机\n");
        let (_, reply) = fixture.http(
            "POST",
            TOKEN,
            false,
            json!([
                {"jsonrpc":"2.0","method":"notifications/initialized"},
                {"jsonrpc":"2.0","id":4,"method":"ping"},
                {"jsonrpc":"2.0","id":5,"method":"unknown"}
            ]),
        );
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply.as_array().unwrap().len(), 2);
        assert_eq!(reply[1]["error"]["code"], -32601);
        assert_eq!(
            fixture.http(
                "POST",
                TOKEN,
                false,
                json!({"jsonrpc":"2.0","method":"notifications/initialized"})
            ),
            (202, String::new())
        );
    }
    #[test]
    fn zhidie_bridge_batch_limits_count_and_response_bytes() {
        let fixture = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        let ping = json!({"jsonrpc":"2.0","id":1,"method":"ping"});
        let (_, reply) = fixture.http("POST", TOKEN, false, json!(vec![ping; MAX_BATCH + 1]));
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["error"]["code"], -32600);
        let file = fixture.root().join("large.txt");
        fs::write(&file, "a".repeat(MAX_FILE)).unwrap();
        let read = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"read_file","arguments":{"path":file}}});
        let (_, reply) = fixture.http("POST", TOKEN, false, json!(vec![read; 5]));
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["error"]["code"], -32603);
    }
    #[test]
    fn zhidie_bridge_edit_rejects_expansion_before_allocating() {
        let fixture = Fixture::new(true, "127.0.0.1", Duration::from_secs(2));
        let file = fixture.root().join("expand.txt");
        let original = "a".repeat(MAX_FILE);
        fs::write(&file, &original).unwrap();
        let result = fixture.approved("edit_file",
            json!({"path":file,"old_text":"a","new_text":"b".repeat(1_000_000),"replace_all":true}), "allow_10m");
        assert_eq!(result["isError"], true);
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
        let result = call_tool(&fixture.session, "edit_file",
            &json!({"path":file,"old_text":"a","new_text":"b","replace_all":true}));
        assert_eq!(result["isError"], false, "{}", text(&result));
        assert_eq!(fs::read_to_string(&file).unwrap(), "b".repeat(MAX_FILE));
    }
    #[test]
    fn zhidie_bridge_overwrite_preserves_restricted_acl() {
        let fixture = Fixture::new(true, "127.0.0.1", Duration::from_secs(2));
        let file = fixture.root().join("private.txt");
        fs::write(&file, "private").unwrap();
        let sid = crate::platform::windows::current_process_user_sid_string().unwrap();
        assert!(Command::new("icacls.exe").arg(&file).args(["/inheritance:r", "/grant:r"])
            .arg(format!("*{sid}:F")).creation_flags(0x08000000)
            .stdout(Stdio::null()).status().unwrap().success());
        let acl = fixture.directory.join("saved-acl.txt");
        let read_acl = || {
            assert!(Command::new("icacls.exe").arg(&file).arg("/save").arg(&acl).arg("/q")
                .creation_flags(0x08000000).stdout(Stdio::null()).status().unwrap().success());
            fs::read(&acl).unwrap()
        };
        let original = read_acl();
        let result = fixture.approved("write_file", json!({"path":file,"content":"updated","overwrite":true}), "allow");
        assert_eq!(result["isError"], false, "{}", text(&result));
        assert_eq!(fs::read_to_string(&file).unwrap(), "updated");
        assert_eq!(read_acl(), original);
    }
    #[test]
    fn zhidie_bridge_readonly_edit_approval_timeout_and_close() {
        let readonly = Fixture::new(false, "127.0.0.1", Duration::from_secs(2));
        for tool in [
            "write_file",
            "edit_file",
            "make_dir",
            "move_path",
            "delete_path",
            "run_command",
            "start_background",
        ] {
            let result = call_tool(&readonly.session, tool, &json!({}));
            assert_eq!(text(&result), READONLY);
            assert_eq!(result["isError"], true);
        }
        let timed = Fixture::new(true, "127.0.0.1", Duration::from_millis(50));
        let timed_path = timed.root().join("timeout.txt");
        let denied = call_tool(
            &timed.session,
            "write_file",
            &json!({"path":timed_path,"content":"never"}),
        );
        assert_eq!(text(&denied), "用户未在 2 分钟内确认，已拒绝");
        assert!(!timed_path.exists());
        assert!(fs::read_to_string(&timed.session.audit_path)
            .unwrap()
            .contains("timeout"));
        let fixture = Fixture::new(true, "127.0.0.1", Duration::from_secs(2));
        let file = fixture.root().join("edit.txt");
        fs::write(&file, "same same").unwrap();
        let args = json!({"path":file,"old_text":"same","new_text":"changed"});
        let result = fixture.approved("edit_file", args.clone(), "allow");
        assert!(text(&result).contains("出现 2 次"));
        assert_eq!(result["isError"], true);
        let result = fixture.approved(
            "edit_file",
            json!({"path":file,"old_text":"same","new_text":"changed","replace_all":true}),
            "allow_10m",
        );
        assert_eq!(result["isError"], false, "{}", text(&result));
        assert_eq!(fs::read_to_string(&file).unwrap(), "changed changed");
        let result = call_tool(
            &fixture.session,
            "edit_file",
            &json!({"path":file,"old_text":"changed","new_text":"again","replace_all":true}),
        );
        assert_eq!(result["isError"], false);
        let record = fs::read_to_string(&fixture.session.audit_path).unwrap();
        assert!(!record.contains("same same"));
        assert!(!record.contains(TOKEN));
        fixture.session.close();
        assert_eq!(
            call_tool(&fixture.session, "local_info", &json!({}))["isError"],
            true
        );
    }
    #[test]
    fn zhidie_bridge_atomic_writes_and_move_no_overwrite() {
        let fixture = Fixture::new(true, "127.0.0.1", Duration::from_secs(2));
        let file = fixture.root().join("write.txt");
        let result = fixture.approved(
            "write_file",
            json!({"path":file,"content":"first"}),
            "allow_10m",
        );
        assert_eq!(result["isError"], false, "{}", text(&result));
        assert_eq!(
            call_tool(
                &fixture.session,
                "write_file",
                &json!({"path":file,"content":"second"})
            )["isError"],
            true
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "first");
        assert_eq!(
            call_tool(
                &fixture.session,
                "write_file",
                &json!({"path":file,"content":"second","overwrite":true})
            )["isError"],
            false
        );
        let target = fixture.root().join("target.txt");
        fs::write(&target, "existing").unwrap();
        assert_eq!(
            fixture.approved("move_path", json!({"from":file,"to":target}), "allow_10m")["isError"],
            true
        );
        fs::remove_file(&target).unwrap();
        assert_eq!(
            call_tool(
                &fixture.session,
                "move_path",
                &json!({"from":file,"to":target})
            )["isError"],
            false
        );
        assert_eq!(fs::read_to_string(target).unwrap(), "second");
        let record = fs::read_to_string(&fixture.session.audit_path).unwrap();
        assert!(!record.contains("first"));
        assert!(!record.contains("second"));
    }
    #[test]
    fn zhidie_bridge_background_keeps_tree_after_foreground_and_stops_it_by_id() {
        use winapi::{
            shared::winerror::WAIT_TIMEOUT,
            um::{
                processthreadsapi::OpenProcess, synchapi::WaitForSingleObject,
                winbase::WAIT_OBJECT_0, winnt::SYNCHRONIZE,
            },
        };
        let fixture = Fixture::new(true, "127.0.0.1", Duration::from_secs(5));
        let command = format!(
            "$p = Start-Process -FilePath '{}' -ArgumentList '-NoProfile','-NonInteractive','-EncodedCommand','{}' -PassThru; [Console]::Out.WriteLine(\"child-pid=$($p.Id)\"); exit 7",
            powershell_path().unwrap().display(), command_encoded("Start-Sleep -Seconds 120"),
        );
        let id = fixture.background(&command);
        // Another 知迭 account signed in to this app later sees none of these tasks.
        assert_eq!(background_list_for_account(&fixture.session.tokens, &fixture.session.background_account).len(), 1);
        assert!(background_list_for_account(&fixture.session.tokens, &token_hash(b"another-account")).is_empty());
        let args = json!({"id":id});
        let mut pid = None;
        wait_for_background(|| {
            let status = tool_value(&call_tool(&fixture.session, "background_status", &args));
            pid = status["output"]
                .as_str()
                .unwrap()
                .lines()
                .find_map(|line| line.strip_prefix("child-pid=")?.parse().ok());
            pid.is_some()
        });
        let child = Handle::new(unsafe { OpenProcess(SYNCHRONIZE, 0, pid.unwrap()) }).unwrap();
        let foreground = fixture.approved(
            "run_command",
            json!({
                "command":"[Console]::Out.WriteLine('foreground')","cwd":fixture.root(),
            }),
            "allow",
        );
        assert_eq!(tool_value(&foreground)["stdout"], "foreground\r\n");
        assert_eq!(unsafe { WaitForSingleObject(child.0, 0) }, WAIT_TIMEOUT);
        let status = tool_value(&call_tool(&fixture.session, "background_status", &args));
        assert_eq!(status["status"], "running");
        assert_eq!(status["name"], "测试任务");
        let stopped = tool_value(&call_tool(&fixture.session, "stop_background", &args));
        assert_eq!(stopped["status"], "stopped");
        assert_eq!(unsafe { WaitForSingleObject(child.0, 5000) }, WAIT_OBJECT_0);
        assert!(fixture
            .directory
            .join(format!("zhidie-bridge-background-{id}.log"))
            .is_file());
    }

    #[test]
    fn zhidie_bridge_background_limit_disconnect_and_tray_stop_all() {
        let fixture = Fixture::new(true, "127.0.0.1", Duration::from_secs(5));
        let session = &fixture.session;
        let outside = call_tool(
            session,
            "start_background",
            &json!({
                "command":"exit","cwd":fixture.directory.join("outside"),
            }),
        );
        assert_eq!(outside["isError"], true);
        assert!(text(&outside).contains("越出授权"));
        for _ in 0..BACKGROUND_LIMIT {
            fixture.background("Start-Sleep -Seconds 120");
        }
        let fourth = call_tool(
            session,
            "start_background",
            &json!({
                "command":"exit","cwd":fixture.root(),
            }),
        );
        assert_eq!(fourth["isError"], true);
        assert!(text(&fourth).contains("已有 3 个后台任务"));
        let listed = tool_value(&call_tool(session, "background_status", &json!({})));
        assert_eq!(listed["tasks"].as_array().unwrap().len(), BACKGROUND_LIMIT);
        session.close();
        assert_eq!(
            call_tool(session, "background_status", &json!({}))["isError"],
            true
        );
        session
            .tokens
            .update(|file| {
                file.tokens.get_mut("test-peer").unwrap().expires_ms = 0;
                Ok(())
            })
            .unwrap();
        expire_tokens(&session.tokens).unwrap();
        assert!(background_list(&session.tokens, None)
            .iter()
            .all(|task| task["status"] == "running"));
        let tray = TokenStore::new(session.tokens.path.clone());
        assert!(anything_to_stop_for(false, &tray));
        stop_all_tokens(&tray).unwrap();
        wait_for_background(|| {
            background_list(&session.tokens, None)
                .iter()
                .all(|task| task["status"] == "stopped")
        });
        assert!(!anything_to_stop_for(false, &tray));
    }

    #[test]
    fn zhidie_bridge_background_output_timeout_and_explicit_revoke() {
        let fixture = Fixture::new(true, "127.0.0.1", Duration::from_secs(5));
        let session = &fixture.session;
        let finished = fixture.background(
            "[Console]::Out.Write(('x' * 70000)); 1..220 | ForEach-Object { [Console]::Error.WriteLine($_) }; exit 7");
        let args = json!({"id":finished});
        wait_for_background(|| {
            background_status(session, Some(&finished)).unwrap()["status"] == "finished"
        });
        let status = tool_value(&call_tool(session, "background_status", &args));
        assert_eq!(status["exit_code"], 7);
        assert_eq!(status["output_truncated"], true);
        let output = status["output"].as_str().unwrap();
        assert_eq!(output.lines().count(), BACKGROUND_LINES);
        assert!(output.starts_with("21\r\n") && output.ends_with("220\r\n"));
        let large = fixture.directory.join("large-output");
        fs::write(&large, "字".repeat(MAX_OUTPUT)).unwrap();
        let (tail, truncated) = background_tail(&File::open(&large).unwrap()).unwrap();
        assert!(truncated && tail.ends_with('字') && tail.len() <= MAX_OUTPUT);

        let timeout = start_background(
            session,
            "Start-Sleep -Seconds 120",
            fixture.root(),
            None,
            Duration::from_millis(500),
        )
        .unwrap();
        let timeout = timeout["id"].as_str().unwrap();
        wait_for_background(|| {
            background_status(session, Some(timeout)).unwrap()["status"] == "timed_out"
        });
        assert_eq!(
            background_status(session, Some(timeout)).unwrap()["exit_code"],
            1
        );

        let ids = [
            fixture.background("Start-Sleep -Seconds 120"),
            fixture.background("Start-Sleep -Seconds 120"),
        ];
        revoke_token(&session.tokens, "test-peer").unwrap();
        let tasks = background_list(&session.tokens, None);
        assert!(ids.iter().all(|id| tasks
            .iter()
            .any(|task| task["id"] == *id && task["status"] == "stopped")));
        let audit = fs::read_to_string(&session.audit_path).unwrap();
        for event in [
            "start_background",
            "background_finished",
            "background_timed_out",
            "background_stopped",
        ] {
            assert!(audit.contains(event), "missing audit event {event}");
        }
    }

    #[test]
    fn zhidie_bridge_command_output_and_timeout_kill_tree() {
        let fixture = Fixture::new(true, "127.0.0.1", Duration::from_secs(2));
        let result = run_command(
            &fixture.session,
            "[Console]::Out.Write(('x' * 70000)); [Console]::Error.Write(('e' * 70000)); exit 7",
            fixture.root(),
            Duration::from_secs(15),
        )
        .unwrap();
        assert_eq!(result["stdout"].as_str().unwrap().len(), MAX_OUTPUT);
        assert_eq!(result["stderr"].as_str().unwrap().len(), MAX_OUTPUT);
        assert_eq!(result["stdout_truncated"], true);
        assert_eq!(result["stderr_truncated"], true);
        assert_eq!(result["exit_code"], 7);
        let marker = fixture.root().join("should-not-exist.txt");
        let child = format!(
            "Start-Sleep -Seconds 12; [IO.File]::WriteAllText('{}','escaped')",
            marker.display()
        );
        let command = format!("$p = Start-Process -FilePath '{}' -ArgumentList '-NoProfile','-NonInteractive','-EncodedCommand','{}' -PassThru; [Console]::Out.WriteLine($p.Id); [Console]::Out.Flush(); Start-Sleep -Seconds 30",powershell_path().unwrap().display(),command_encoded(&child));
        let result = run_command(
            &fixture.session,
            &command,
            fixture.root(),
            Duration::from_secs(8),
        )
        .unwrap();
        assert_eq!(result["timed_out"], true);
        let pid: u32 = result["stdout"].as_str().unwrap().trim().parse()
            .expect("PowerShell must start the child and print its PID before the timeout");
        let process = unsafe {
            winapi::um::processthreadsapi::OpenProcess(winapi::um::winnt::SYNCHRONIZE, 0, pid)
        };
        if !process.is_null() {
            let process = Handle::new(process).unwrap();
            assert_eq!(
                unsafe { winapi::um::synchapi::WaitForSingleObject(process.0, 1000) },
                0
            );
        }
        assert!(!marker.exists());
    }
    #[test]
    fn zhidie_bridge_firewall_heartbeat_validation() {
        let good = json!({"port":3774,"remote":"100.88.1.2","beat":1000}).to_string();
        assert_eq!(
            firewall_target(&good, 1090),
            Some((3774, "100.88.1.2".parse().unwrap()))
        );
        assert!(firewall_target(&good, 1091).is_none());
        assert!(firewall_target(&good, 999).is_none());
        for bad in [
            json!({"port":80,"remote":"100.88.1.2","beat":1000}),
            json!({"port":3774,"remote":"100.89.1.2","beat":1000}),
            json!({"port":3774,"remote":"100.88.1.2'; bad","beat":1000}),
        ] {
            assert!(firewall_target(&bad.to_string(), 1000).is_none());
        }
        let script = firewall_script(firewall_target(&good, 1000));
        for required in [
            "ZhidieBridge",
            "-LocalPort 3774",
            "-RemoteAddress '100.88.1.2'",
            "-InterfaceAlias 'ZhidieLAN'",
            "-Profile Any",
        ] {
            assert!(script.contains(required));
        }
    }
}
