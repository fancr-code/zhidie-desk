//! T3 jobs use the managed heartbeat; pairing links stay scoped to the logged-in account.
use hbb_common::{
    config::{Config, LocalConfig},
    sodiumoxide::{self, base64, crypto::{box_, sealedbox}, utils},
};
use std::{collections::HashMap, sync::{Mutex, OnceLock}, time::{Duration, Instant}};

const ACTIONS: [&str; 4] = ["install", "uninstall", "pair", "status"];
const CONNECT_ACTIONS: [&str; 3] = ["connect-on", "connect-off", "connect-status"];
const CLEANUP_ACTIONS: [&str; 2] = ["cleanup-scan", "cleanup-run"];
const CLEANUP_KEYS: [&str; 14] = ["desktop", "documents", "downloads", "pictures", "videos", "music", "recycle", "temp", "recent", "clipboard", "browser_edge", "browser_chrome", "t3_data", "bridge"];
const PERSONAL_KEYS: [&str; 12] = ["desktop", "documents", "downloads", "pictures", "videos", "music", "recycle", "temp", "recent", "clipboard", "browser_edge", "browser_chrome"];
const PRIVACY_ACTIONS: [&str; 2] = ["privacy-scan", "privacy-clear"];
const PRIVACY_KEYS: [&str; 4] = ["ssh_keys", "git_credentials", "bridge", "api_keys"];
#[cfg(windows)]
const PRIVACY_ENV: [&str; 4] = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY"];
const NETWORK_ERROR: &str = "连接平台失败，请稍后重试";
const CONNECT_PAIR_PAUSED: &str = "手机连接开启中，请在电脑上用同一个 T3 账号经 T3 Connect 连接";
type Result<T> = std::result::Result<T, String>;
static CONTROLLERS: OnceLock<Mutex<HashMap<String, Controller>>> = OnceLock::new();
static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
#[cfg(windows)]
static BRIDGE_JOBS: OnceLock<Mutex<HashMap<String, std::sync::Arc<Mutex<()>>>>> = OnceLock::new();
#[cfg(windows)]
const BRIDGE_RETRY_AFTER: Duration = Duration::from_secs(300);

#[cfg(windows)]
struct LoginToken(String);
#[cfg(windows)]
impl Drop for LoginToken {
    fn drop(&mut self) { erase(&mut self.0); }
}

#[derive(Default)]
struct Controller {
    // sha256 of the access token that started the job: another account on this PC sees nothing.
    account: String,
    run: u64,
    action: String,
    state: String,
    step: String,
    version: String,
    ip: String,
    port: u16,
    healthy: bool,
    error: String,
    link: Option<PairLink>,
    connect: ConnectInfo,
    privacy: serde_json::Value,
    privacy_finished_ms: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ConnectInfo {
    state: String,
    #[serde(default)]
    connect_active: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    login_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    code: String,
    #[serde(default)]
    account: String,
    detail: String,
    checked_ms: u64,
}

impl Default for ConnectInfo {
    fn default() -> Self {
        let mut info = connect_info_value("unknown", "尚未查询手机连接状态");
        info.checked_ms = 0;
        info
    }
}

impl Drop for ConnectInfo {
    fn drop(&mut self) { erase(&mut self.login_url); erase(&mut self.code); }
}

fn connect_info_value(state: &str, detail: &str) -> ConnectInfo {
    ConnectInfo { state: state.to_owned(), connect_active: false, login_url: String::new(), code: String::new(),
        account: String::new(), detail: detail.to_owned(), checked_ms: chrono::Utc::now().timestamp_millis().max(0) as u64 }
}

fn connect_disconnected(output: &str) -> Result<bool> {
    let value: serde_json::Value = serde_json::from_str(output).map_err(|_| "无法确认 T3 Connect 已断开".to_owned())?;
    let (Some(desired), Some(authenticated), Some(linked)) =
        (value["desired"].as_bool(), value["authenticated"].as_bool(), value["linked"].as_bool()) else {
        return Err("T3 Connect 断开状态字段不完整".to_owned());
    };
    Ok(!desired && !authenticated && !linked)
}

fn wipe_result(connect: Result<()>, cleanup: Result<()>, mut failures: Vec<String>) -> serde_json::Value {
    failures.extend([connect, cleanup].into_iter().filter_map(std::result::Result::err));
    if failures.is_empty() { serde_json::json!({"state": "done", "step": "清理完成"}) }
    else { serde_json::json!({"state": "failed", "step": "清理存在失败项", "msg": failures.join("；"), "failures": failures}) }
}

fn desktop_env_default(existing: Option<&str>, fallback: &str) -> String {
    existing.unwrap_or(fallback).to_owned()
}

pub fn connect_start(id: String, action: &str) -> String {
    if !CONNECT_ACTIONS.contains(&action) { return "手机连接动作无效".to_owned(); }
    start_job(id, action.to_owned(), serde_json::json!({}))
}

pub fn connect_info(id: String) -> String {
    let mut table = controllers().lock().unwrap();
    let Some(state) = owned(&mut table, &id) else { return serde_json::json!(ConnectInfo::default()).to_string(); };
    if state.connect.state == "pending" && chrono::Utc::now().timestamp_millis().max(0) as u64
        >= state.connect.checked_ms.saturating_add(900_000) {
        let active = state.connect.connect_active;
        state.connect = connect_info_value("unknown", "登录等待已结束，请刷新手机连接状态");
        state.connect.connect_active = active;
    }
    serde_json::json!(state.connect).to_string()
}

fn parse_connect_prompt(output: &str) -> Result<ConnectInfo> {
    let mut lines = output.lines().map(str::trim);
    if !lines.any(|line| line == "Sign in to T3 Connect. Open on any device:") {
        return Err("尚未取得手机登录链接和验证码".to_owned());
    }
    let login_url = lines.next().unwrap_or_default();
    let url = url::Url::parse(login_url).map_err(|_| "手机登录链接无效".to_owned())?;
    let code = lines.next().and_then(|line| line.strip_prefix("Code: ")).unwrap_or_default();
    if url.scheme() != "https" || url.host_str().is_none() || !url.username().is_empty()
        || url.password().is_some() || url.port().is_some()
        || !(4..=64).contains(&code.len()) || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || !lines.next().map_or(false, |line| line.starts_with("Waiting for approval. Expires in ")) {
        return Err("手机登录链接或验证码无效".to_owned());
    }
    let mut info = connect_info_value("pending", "请用客户自己的 T3 Connect 账号完成登录，最多等待 15 分钟");
    info.login_url = login_url.to_owned();
    info.code = code.to_owned();
    Ok(info)
}

fn parse_connect_status(output: &str) -> ConnectInfo {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(output) else {
        return connect_info_value("unknown", "无法解析 T3 Connect 状态");
    };
    let (Some(desired), Some(authenticated), Some(linked), Some(revoked)) =
        (value["desired"].as_bool(), value["authenticated"].as_bool(), value["linked"].as_bool(), value["revoked"].as_bool()) else {
        return connect_info_value("unknown", "T3 Connect 状态字段不完整");
    };
    if !desired {
        return if authenticated || linked {
            connect_info_value("disabled", "手机连接已停用，但 T3 Connect 仍登录或关联，关闭手机连接即可解绑并退出")
        } else { connect_info_value("off", "手机连接已关闭，T3 Connect 已解绑并退出") };
    }
    if revoked { return connect_info_value("error", "T3 Connect 已撤销此设备，请重新开启"); }
    if value["linkMode"] != "managed" { return connect_info_value("error", "当前连接未启用手机远程访问"); }
    if !authenticated || !linked { return connect_info_value("pending", "等待 T3 Connect 登录或设备关联"); }
    match value["reachability"]["status"].as_str() {
        Some("reachable") => connect_info_value("on", "手机连接可用"),
        Some("unreachable") => connect_info_value("error", "手机隧道暂不可达，请检查服务及出站网络"),
        _ => connect_info_value("unknown", "已关联账号，但未取得隧道可达状态"),
    }
}

// These names are Connect's own ServerSecretStore keys in 0.1.13, never provider credentials.
const CONNECT_SECRET_NAMES: [&str; 13] = ["cloud-cli-oauth-token", "cloud-cli-desired-link",
    "cloud-linked-user-id", "cloud-relay-url", "cloud-relay-issuer", "cloud-relay-environment-credential",
    "cloud-mint-ed25519-public-key", "cloud-endpoint-runtime-config", "cloud-endpoint-confirmed-origin",
    "cloud-publish-agent-activity", "cloud-hold-webhooks-while-offline", "cloud-link-revoked",
    "cloud-endpoint-http2-fallback"];

fn connect_cleanup_paths(home: &std::path::Path) -> Vec<std::path::PathBuf> {
    let state = home.join("userdata");
    let mut paths: Vec<_> = CONNECT_SECRET_NAMES.iter().map(|name| state.join("secrets").join(format!("{name}.bin"))).collect();
    paths.push(state.join("clerk"));
    paths
}

#[derive(serde::Deserialize)]
struct BridgeSecret {
    token: String,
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

pub(crate) fn current_addresses(id: &str) -> Result<serde_json::Value> {
    let token = LocalConfig::get_option("access_token");
    if token.is_empty() { return Err("请先登录".to_owned()); }
    let client = crate::hbbs_http::create_anonymous_http_client().map_err(|_| NETWORK_ERROR.to_owned())?;
    let value = post(&client, "t3/lan-ip", &serde_json::json!({"id": id}), Some(&token), Duration::from_secs(10))?;
    if LocalConfig::get_option("access_token") != token { return Err("登录账号已变化".to_owned()); }
    Ok(value)
}

fn valid_job_name(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn tailnet_ip(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>().map_or(false, |ip| ip.octets()[..2] == [100, 88])
}

pub fn start(id: String, action: String) -> String {
    if !ACTIONS.contains(&action.as_str()) { return "T3 Code 动作无效".to_owned(); }
    start_job(id, action, serde_json::json!({}))
}

/// Pairing links belong to T3 jobs: bridge/SSH jobs and status checks leave them alone.
fn clears_link(action: &str) -> bool {
    ACTIONS.contains(&action) && action != "status"
}

fn valid_action(action: &str) -> bool {
    ACTIONS.contains(&action) || BRIDGE_ACTIONS.contains(&action) || SSH_ACTIONS.contains(&action)
        || CONNECT_ACTIONS.contains(&action) || PRIVACY_ACTIONS.contains(&action) || CLEANUP_ACTIONS.contains(&action)
}

fn privacy_keys(keys: &[String]) -> bool {
    !keys.is_empty() && keys.len() <= PRIVACY_KEYS.len()
        && keys.iter().enumerate().all(|(i, key)| PRIVACY_KEYS.contains(&key.as_str()) && !keys[..i].contains(key))
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivacyReply { items: Vec<PrivacyItem>, removed: Vec<String>, failed: Vec<PrivacyFailure> }
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivacyItem { key: String, label: String, present: bool, detail: String }
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivacyFailure { key: String, message: String }

fn privacy_checked_reply(value: serde_json::Value) -> Result<serde_json::Value> {
    let reply: PrivacyReply = serde_json::from_value(value).map_err(|_| "密钥结果格式无效".to_owned())?;
    if reply.items.len() > 4 || reply.failed.len() > 4 || reply.removed.len() > 4
        || reply.items.iter().any(|item| !PRIVACY_KEYS.contains(&item.key.as_str())
            || item.label.chars().count() > 40 || item.detail.chars().count() > 256)
        || reply.failed.iter().any(|item| !PRIVACY_KEYS.contains(&item.key.as_str()) || item.message.chars().count() > 512)
        || reply.removed.iter().any(|key| !PRIVACY_KEYS.contains(&key.as_str())) {
        return Err("密钥结果字段无效".to_owned());
    }
    serde_json::to_value(reply).map_err(|_| "密钥结果格式无效".to_owned())
}

#[cfg(any(windows, test))]
fn privacy_git_target(target: &str) -> bool {
    target.starts_with("git:") || target.starts_with("gh:")
}

#[cfg(any(windows, test))]
fn privacy_private_header(bytes: &[u8]) -> bool {
    [b"-----BEGIN OPENSSH PRIVATE KEY-----".as_slice(), b"-----BEGIN RSA PRIVATE KEY-----",
        b"-----BEGIN DSA PRIVATE KEY-----", b"-----BEGIN EC PRIVATE KEY-----",
        b"-----BEGIN PRIVATE KEY-----", b"-----BEGIN ENCRYPTED PRIVATE KEY-----",
        b"---- BEGIN SSH2 ENCRYPTED PRIVATE KEY ----"].iter().any(|header| bytes.starts_with(header))
}

fn cleanup_keys(keys: &[String], host: bool) -> bool {
    let allowed: &[&str] = if host { &CLEANUP_KEYS } else { &PERSONAL_KEYS };
    !keys.is_empty() && keys.len() <= allowed.len()
        && keys.iter().enumerate().all(|(i, key)| allowed.contains(&key.as_str()) && !keys[..i].contains(key))
}

pub fn cleanup_scan(id: String) -> String {
    start_job(id, "cleanup-scan".to_owned(), serde_json::json!({}))
}

pub fn cleanup_run(id: String, keys_json: String) -> String {
    let Ok(keys) = serde_json::from_str::<Vec<String>>(&keys_json) else { return "清理类别无效".to_owned(); };
    if !cleanup_keys(&keys, false) { return "请选择有效的清理类别".to_owned(); }
    start_job(id, "cleanup-run".to_owned(), serde_json::json!({"keys":keys}))
}

pub fn cleanup_result(id: String) -> String {
    let mut table = controllers().lock().unwrap();
    let state = owned(&mut table, &id).filter(|s| CLEANUP_ACTIONS.contains(&s.action.as_str()));
    serde_json::json!({"state":state.as_ref().map_or("idle", |s| if matches!(s.state.as_str(), "queued" | "running") { "running" } else { &s.state }),
        "action":state.as_ref().map_or("cleanup-scan", |s| &s.action),
        "finished_ms":state.as_ref().map_or(0, |s| s.privacy_finished_ms),
        "items":state.as_ref().map(|s| &s.privacy["items"]).filter(|v| v.is_array()).cloned().unwrap_or_else(|| serde_json::json!([])),
        "done":state.as_ref().map(|s| &s.privacy["done"]).filter(|v| v.is_array()).cloned().unwrap_or_else(|| serde_json::json!([]))}).to_string()
}

pub fn host_cleanup_scan() -> String { host_cleanup_start(None) }

#[cfg(windows)]
pub(crate) fn local_cleanup_reserve(request: &serde_json::Value) -> String {
    host::local_cleanup_reserve(request)
}
pub fn host_cleanup_run(keys_json: String) -> String {
    let Ok(keys) = serde_json::from_str::<Vec<String>>(&keys_json) else { return "清理类别无效".to_owned(); };
    if !cleanup_keys(&keys, true) {
        return "请按清单逐项选择清理类别".to_owned();
    }
    host_cleanup_start(Some(keys))
}
fn host_cleanup_start(keys: Option<Vec<String>>) -> String {
    #[cfg(windows)]
    { host::local_cleanup_start(keys) }
    #[cfg(not(windows))]
    { let _ = keys; "此功能仅在 Windows 上可用".to_owned() }
}
pub fn host_cleanup_result() -> String {
    #[cfg(windows)]
    { host::local_cleanup_result() }
    #[cfg(not(windows))]
    { serde_json::json!({"state":"idle","action":"cleanup-scan","finished_ms":0,"items":[],"done":[]}).to_string() }
}

fn guarded_action(action: &str) -> bool {
    PRIVACY_ACTIONS.contains(&action) || CLEANUP_ACTIONS.contains(&action)
        || ["bridge-off", "ssh-remove", "uninstall", "connect-on", "connect-off"].contains(&action)
}

pub fn privacy_scan(id: String) -> String {
    start_job(id, "privacy-scan".to_owned(), serde_json::json!({}))
}

pub fn privacy_clear(id: String, keys_json: String) -> String {
    let Ok(keys) = serde_json::from_str::<Vec<String>>(&keys_json) else { return "密钥条目无效".to_owned(); };
    if !privacy_keys(&keys) { return "密钥条目无效".to_owned(); }
    start_job(id, "privacy-clear".to_owned(), serde_json::json!({"keys": keys}))
}

pub fn privacy_result(id: String) -> String {
    let mut table = controllers().lock().unwrap();
    let state = owned(&mut table, &id).filter(|s| PRIVACY_ACTIONS.contains(&s.action.as_str())).map(|s| &*s);
    let mut result = state.map(|s| s.privacy.clone()).filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({"items":[],"removed":[],"failed":[]}));
    result["state"] = serde_json::json!(state.map_or("idle", |s| match s.state.as_str() {
        "queued" | "running" => "running", "done" => "done", _ => "failed" }));
    result["action"] = serde_json::json!(state.map_or("privacy-scan", |s| s.action.as_str()));
    result["finished_ms"] = serde_json::json!(state.map_or(0, |s| s.privacy_finished_ms));
    if let Some(s) = state.filter(|s| s.state == "failed" && !s.error.is_empty()) {
        result["failed"] = serde_json::json!(PRIVACY_KEYS.iter().map(|key|
            serde_json::json!({"key":key,"message":s.error})).collect::<Vec<_>>());
    }
    result.to_string()
}

pub fn privacy_log(id: String) -> String {
    let result = (|| -> Result<serde_json::Value> {
        let token = LoginPrivacyToken(LocalConfig::get_option("access_token"));
        if token.0.is_empty() { return Err("请先登录".to_owned()); }
        let client = crate::hbbs_http::create_anonymous_http_client().map_err(|_| NETWORK_ERROR.to_owned())?;
        let value = post(&client, "t3/privacy-log", &serde_json::json!({"id":id}), Some(&token.0), Duration::from_secs(30))?;
        if account_of(&token.0) != account_key() { return Err("账号已切换，请重新查询".to_owned()); }
        Ok(value)
    })();
    match result { Ok(value) => value.to_string(), Err(error) => serde_json::json!({"error":error}).to_string() }
}

struct LoginPrivacyToken(String);
impl Drop for LoginPrivacyToken { fn drop(&mut self) { erase(&mut self.0); } }

fn privacy_now_ms() -> u64 { chrono::Utc::now().timestamp_millis().max(0) as u64 }

#[cfg(any(windows, test))]
fn bridge_lease_expired(account: &str, current: &str, until: u64, now: u64, owner: Option<bool>) -> bool {
    current.is_empty() || account != current || until == 0 || now >= until || owner == Some(false)
}

#[cfg(any(windows, test))]
fn bridge_lease_response(status: Option<u16>, body: Option<&serde_json::Value>) -> std::result::Result<(bool, u64), bool> {
    // true means a temporary failure; all other failures revoke the cached authorization.
    let Some(status) = status else { return Err(true); };
    if status >= 500 { return Err(true); }
    if !(200..300).contains(&status) { return Err(false); }
    let Some(body) = body else { return Err(false); };
    let Some(owner) = body["owner"].as_bool() else { return Err(false); };
    let Some(until) = body["lease_end_ms"].as_u64() else { return Err(false); };
    Ok((owner, until))
}

#[cfg(any(windows, test))]
fn bridge_offline_until(until: u64, confirmed: u64) -> u64 {
    if confirmed == 0 { 0 } else { until.min(confirmed.saturating_add(86_400_000)) }
}

#[cfg(windows)]
#[derive(serde::Serialize, serde::Deserialize)]
struct BridgeLease {
    account: String, lease_end_ms: u64, next_check_ms: u64,
    #[serde(default)]
    confirmed_ms: u64,
}
#[cfg(windows)]
static BRIDGE_LEASE_LOCK: Mutex<()> = Mutex::new(());
#[cfg(windows)]
static BRIDGE_LEASE_QUERY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(windows)]
const BRIDGE_LEASE_STORE: &str = "zhidie-bridge-leases";

#[cfg(windows)]
fn bridge_leases() -> HashMap<String, BridgeLease> {
    serde_json::from_str(&LocalConfig::get_option(BRIDGE_LEASE_STORE)).unwrap_or_default()
}
#[cfg(windows)]
fn bridge_leases_save(leases: &HashMap<String, BridgeLease>) -> Result<()> {
    let value = serde_json::to_string(leases).map_err(|_| "无法保存本机桥租约".to_owned())?;
    LocalConfig::set_option(BRIDGE_LEASE_STORE.to_owned(), value);
    Ok(())
}
#[cfg(windows)]
fn bridge_lease_lookup(id: &str, token: &str) -> std::result::Result<(bool, u64), bool> {
    let client = crate::hbbs_http::create_anonymous_http_client().map_err(|_| true)?;
    let response = client.post(endpoint("t3/privacy-owner").map_err(|_| false)?)
        .bearer_auth(token).timeout(Duration::from_secs(30)).json(&serde_json::json!({"id":id}))
        .send();
    let Ok(response) = response else { return bridge_lease_response(None, None); };
    let status = response.status().as_u16();
    if !(200..300).contains(&status) { return bridge_lease_response(Some(status), None); }
    let body = response.json::<serde_json::Value>().ok();
    bridge_lease_response(Some(status), body.as_ref())
}
#[cfg(windows)]
fn bridge_lease_start(id: &str) -> Result<()> {
    bridge_lease_monitor()?;
    bridge_lease_tick();
    let token = LoginToken(LocalConfig::get_option("access_token"));
    if token.0.is_empty() { return Err("请先登录".to_owned()); }
    let (owner, until) = match bridge_lease_lookup(id, &token.0) {
        Ok(value) => value,
        Err(true) => return Err(NETWORK_ERROR.to_owned()),
        Err(false) => (false, 0),
    };
    let account = account_of(&token.0);
    let _guard = BRIDGE_LEASE_LOCK.lock().unwrap();
    if bridge_lease_expired(&account, &account_key(), until, privacy_now_ms(), Some(owner)) {
        if let Err(error) = crate::zhidie_bridge::revoke_peer_lease(id, "租约已结束，本机桥已关闭") {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie bridge lease revoke: {error}");
        }
        return Err("租约已结束，本机桥已关闭".to_owned());
    }
    let mut leases = bridge_leases();
    leases.insert(id.to_owned(), BridgeLease { account, lease_end_ms: until,
        next_check_ms: privacy_now_ms() + 600_000, confirmed_ms: privacy_now_ms() });
    bridge_leases_save(&leases)
}
#[cfg(windows)]
fn bridge_lease_install(id: &str, login: &str, mut token: String) -> Result<()> {
    let _guard = BRIDGE_LEASE_LOCK.lock().unwrap();
    let leases = bridge_leases();
    let Some(lease) = leases.get(id) else { erase(&mut token); return Err("租约已结束，本机桥已关闭".to_owned()); };
    if account_of(login) != lease.account
        || bridge_lease_expired(&lease.account, &account_key(), bridge_offline_until(lease.lease_end_ms, lease.confirmed_ms), privacy_now_ms(), None) {
        erase(&mut token);
        return Err("租约已结束，本机桥已关闭".to_owned());
    }
    crate::zhidie_bridge::set_token(id, token).map_err(|error| error.to_string())
}
#[cfg(windows)]
fn bridge_lease_tick() {
    let _guard = BRIDGE_LEASE_LOCK.lock().unwrap();
    let mut leases = bridge_leases();
    let current = account_key();
    let now = privacy_now_ms();
    let mut changed = false;
    let tokens: serde_json::Value = serde_json::from_str(&crate::zhidie_bridge::tokens_json()).unwrap_or_default();
    for record in tokens.as_array().into_iter().flatten().filter(|r| r["state"] == "active") {
        let Some(peer) = record["peer_id"].as_str() else { continue; };
        let lease = leases.get(peer);
        if lease.map_or(true, |lease| bridge_lease_expired(&lease.account, &current,
            bridge_offline_until(lease.lease_end_ms, lease.confirmed_ms), now, None)) {
            let reason = if lease.map_or(false, |l| l.account != current) || current.is_empty() {
                "账号已切换或退出，本机桥已关闭"
            } else { "租约已结束，本机桥已关闭" };
            match crate::zhidie_bridge::revoke_peer_lease(peer, reason) {
                Ok(()) => { leases.remove(peer); changed = true; }
                Err(error) => hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie bridge lease revoke: {error}"),
            }
        }
    }
    if changed {
        if let Err(error) = bridge_leases_save(&leases) {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie bridge lease: {error}");
        }
    }
    let status: serde_json::Value = serde_json::from_str(&crate::zhidie_bridge::status_json()).unwrap_or_default();
    let Some(peer) = status["peer_id"].as_str().filter(|_| status["on"] == true && status["ready"] == true) else { return; };
    let Some(lease) = leases.get_mut(peer).filter(|l| now >= l.next_check_ms) else { return; };
    if BRIDGE_LEASE_QUERY.swap(true, std::sync::atomic::Ordering::AcqRel) { return; }
    lease.next_check_ms = now + BRIDGE_RETRY_AFTER.as_millis() as u64;
    if let Err(error) = bridge_leases_save(&leases) {
        BRIDGE_LEASE_QUERY.store(false, std::sync::atomic::Ordering::Release);
        hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie bridge lease: {error}");
        return;
    }
    let peer = peer.to_owned();
    let token = LoginToken(LocalConfig::get_option("access_token"));
    if let Err(error) = std::thread::Builder::new().name("zhidie-bridge-lease-query".into()).spawn(move || {
        let result = bridge_lease_lookup(&peer, &token.0);
        let _guard = BRIDGE_LEASE_LOCK.lock().unwrap();
        let mut leases = bridge_leases();
        if let Some(lease) = leases.get_mut(&peer).filter(|l| l.account == account_of(&token.0)) {
            if !matches!(result, Err(true)) {
                let (owner, until) = result.unwrap_or((false, 0));
                if bridge_lease_expired(&lease.account, &account_key(), until, privacy_now_ms(), Some(owner)) {
                    lease.lease_end_ms = 0;
                    match crate::zhidie_bridge::revoke_peer_lease(&peer, "租约已结束，本机桥已关闭") {
                        Ok(()) => { leases.remove(&peer); }
                        Err(error) => hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie bridge lease revoke: {error}"),
                    }
                } else { lease.lease_end_ms = until; lease.confirmed_ms = privacy_now_ms(); lease.next_check_ms = privacy_now_ms() + 600_000; }
            }
        }
        if let Err(error) = bridge_leases_save(&leases) {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie bridge lease: {error}");
        }
        BRIDGE_LEASE_QUERY.store(false, std::sync::atomic::Ordering::Release);
    }) {
        BRIDGE_LEASE_QUERY.store(false, std::sync::atomic::Ordering::Release);
        hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie bridge lease monitor: {error}");
    }
}

#[cfg(windows)]
/// The bridge may only open while lease checks run; a failed start is retried on the next open.
fn bridge_lease_monitor() -> Result<()> {
    static STARTED: Mutex<bool> = Mutex::new(false);
    let mut started = STARTED.lock().unwrap();
    if *started { return Ok(()); }
    std::thread::Builder::new().name("zhidie-bridge-leases".into()).spawn(|| loop {
        bridge_lease_tick();
        std::thread::sleep(Duration::from_secs(1));
    }).map_err(|error| {
        hbb_common::log::warn!("zhidie bridge lease monitor: {error}");
        "无法启动本机桥租约检查，请稍后重试".to_owned()
    })?;
    *started = true;
    Ok(())
}

fn start_job(id: String, action: String, mut extra: serde_json::Value) -> String {
    #[cfg(windows)]
    bridge_token_init();
    // Read the login once: the job is sent with exactly the token its owner entry is keyed to.
    let token = LocalConfig::get_option("access_token");
    let account = account_of(&token);
    if account.is_empty() { return "请先登录".to_owned(); }
    if !PRIVACY_ACTIONS.contains(&action.as_str()) && !CLEANUP_ACTIONS.contains(&action.as_str()) && Config::get_option("zhidie-lan") != "Y" { return "请先在 工具 → 虚拟局域网 中开启".to_owned(); }
    if id.is_empty() || !valid_action(&action) {
        return "T3 Code 动作无效".to_owned();
    }
    let run = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    {
        let mut table = controllers().lock().unwrap();
        if owned(&mut table, &id).is_none() { table.insert(id.clone(), Controller::default()); }
        let state = table.get_mut(&id).unwrap();
        if matches!(state.state.as_str(), "queued" | "running") { return "任务正在进行中".to_owned(); }
        if matches!(action.as_str(), "privacy-clear" | "cleanup-run") {
            let expected = if action == "privacy-clear" { "privacy-scan" } else { "cleanup-scan" };
            let Some(scan) = state.privacy["scan_id"].as_str().filter(|_| state.action == expected && state.state == "done") else {
                return "扫描已失效，请重新扫描并确认".to_owned();
            };
            let items = state.privacy["items"].as_array();
            let present: Vec<_> = items.into_iter().flatten().filter(|item| {
                if action == "privacy-clear" { item["present"] == true }
                else { item["skipped"] == false && item["count"].as_u64().unwrap_or(0) > 0 }
            }).filter_map(|item| item["key"].as_str()).collect();
            let keys = extra["keys"].as_array().into_iter().flatten().filter_map(serde_json::Value::as_str);
            if !keys.clone().all(|key| present.contains(&key)) {
                return "请只选择本次扫描列出的可清理条目".to_owned();
            }
            extra["scan_id"] = serde_json::json!(scan);
        }
        state.account = account;
        state.run = run;
        state.action = action.clone();
        if PRIVACY_ACTIONS.contains(&action.as_str()) || CLEANUP_ACTIONS.contains(&action.as_str()) { state.privacy = serde_json::Value::Null; state.privacy_finished_ms = 0; }
        if matches!(action.as_str(), "connect-on" | "connect-off") {
            let active = state.connect.connect_active;
            state.connect = ConnectInfo::default();
            state.connect.connect_active = active;
        }
        if clears_link(&action) { state.link = None; }
        state.state = "queued".to_owned();
        state.step = "排队".to_owned();
        state.error.clear();
    }
    let worker_id = id.clone();
    if std::thread::Builder::new().name("zhidie-t3-controller".to_owned()).spawn(move || {
        #[cfg(windows)]
        let job_lock = bridge_job_lock(&worker_id);
        #[cfg(windows)]
        let _job_guard = job_lock.lock().unwrap();
        let result = control(&worker_id, &action, run, &token, &extra);
        if let Err(error) = result {
            if let Some(state) = controllers().lock().unwrap().get_mut(&worker_id).filter(|state| state.run == run) {
                state.state = "failed".to_owned();
                state.error = error;
                if PRIVACY_ACTIONS.contains(&action.as_str()) || CLEANUP_ACTIONS.contains(&action.as_str()) { state.privacy_finished_ms = privacy_now_ms(); }
                if clears_link(&action) { state.link = None; }
                if CONNECT_ACTIONS.contains(&action.as_str()) {
                    let active = state.connect.connect_active;
                    state.connect = connect_info_value(if action == "connect-status" { "unknown" } else { "error" }, &state.error);
                    state.connect.connect_active = active;
                }
            }
        }
        #[cfg(windows)]
        if action == "bridge-on" { bridge_settle(&worker_id, run); }
        if SSH_ACTIONS.contains(&action.as_str()) { ssh_settle(&worker_id, &action, run, &extra); }
    }).is_err() {
        if let Some(state) = controllers().lock().unwrap().get_mut(&id).filter(|state| state.run == run) {
            state.state = "failed".to_owned();
            state.error = "无法启动 T3 Code 任务".to_owned();
        }
        return "无法启动 T3 Code 任务".to_owned();
    }
    String::new()
}

fn control(id: &str, action: &str, run: u64, token: &str, extra: &serde_json::Value) -> Result<()> {
    sodiumoxide::init().map_err(|_| "加密初始化失败".to_owned())?;
    let (pk, sk) = box_::gen_keypair();
    let client = crate::hbbs_http::create_anonymous_http_client().map_err(|_| NETWORK_ERROR.to_owned())?;
    let deadline = Instant::now() + Duration::from_secs(900);
    let mut body = serde_json::json!({"id": id, "action": action,
        "pk": base64::encode(pk.as_ref(), base64::Variant::Original)});
    for (key, value) in extra.as_object().into_iter().flatten() { body[key] = value.clone(); }
    if ["bridge-off", "ssh-remove", "uninstall", "connect-off", "privacy-clear", "cleanup-run"].contains(&action) {
        let lease = post(&client, "t3/privacy-owner", &serde_json::json!({"id":id}), Some(token), Duration::from_secs(30))?;
        let lease = lease["privacy_lease"].as_str().filter(|s| valid_job_name(s)).ok_or_else(|| "租约已失效，请重新确认".to_owned())?;
        body["privacy_lease"] = serde_json::json!(lease);
        body["confirm"] = serde_json::json!(true);
    }
    let response = post(&client, "t3", &body, Some(token), Duration::from_secs(30))?;
    let job = response["job"].as_str().filter(|job| valid_job_name(job))
        .ok_or_else(|| "平台任务无效".to_owned())?;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_secs(3).min(deadline.saturating_duration_since(Instant::now())));
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { break; }
        let body = post(&client, "t3/poll", &serde_json::json!({"id": id, "job": job}),
            Some(token), Duration::from_secs(30).min(remaining))?;
        let mut connect = None;
        let mut privacy = None;
        let link = if let Some(sealed) = body["sealed"].as_str() {
            let encrypted = base64::decode(sealed, base64::Variant::Original).map_err(|_| "配对密文无效".to_owned())?;
            let mut plaintext = sealedbox::open(&encrypted, &pk, &sk).map_err(|_| "配对解密失败".to_owned())?;
            if PRIVACY_ACTIONS.contains(&action) {
                let reply = serde_json::from_slice::<serde_json::Value>(&plaintext).map_err(|_| "密钥结果无效".to_owned());
                utils::memzero(&mut plaintext);
                privacy = Some(privacy_checked_reply(reply?)?);
                None
            } else if CONNECT_ACTIONS.contains(&action) {
                let info = serde_json::from_slice::<ConnectInfo>(&plaintext).map_err(|_| "手机连接结果无效".to_owned());
                utils::memzero(&mut plaintext);
                let mut info = info?;
                if !["off", "disabled", "pending", "on", "error", "unknown"].contains(&info.state.as_str()) {
                    return Err("手机连接状态无效".to_owned());
                }
                if info.state != "pending" { erase(&mut info.login_url); erase(&mut info.code); }
                info.checked_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
                connect = Some(info);
                None
            } else if SSH_ACTIONS.contains(&action) {
                let reply = serde_json::from_slice::<serde_json::Value>(&plaintext).map_err(|_| "服务器结果无效".to_owned());
                utils::memzero(&mut plaintext);
                ssh_record(id, action, &reply?);
                None
            } else if action == "bridge-on" {
                let secret = serde_json::from_slice::<BridgeSecret>(&plaintext).map_err(|_| "本机桥凭据无效".to_owned());
                utils::memzero(&mut plaintext);
                #[cfg(windows)]
                bridge_lease_install(id, token, secret?.token)?;
                #[cfg(not(windows))]
                drop(secret?);
                None
            } else {
                let result = serde_json::from_slice::<PairLink>(&plaintext).map_err(|_| "配对数据无效".to_owned());
                utils::memzero(&mut plaintext);
                let addresses = post(&client, "t3/lan-ip", &serde_json::json!({"id":id}), Some(token), Duration::from_secs(10))?;
                Some(link_at_address(&result?, addresses["t3_ip"].as_str().unwrap_or_default())?)
            }
        } else { None };
        let mut table = controllers().lock().unwrap();
        // Logged out, switched account or restarted for this PC: this run's results are dropped.
        let state = owned(&mut table, id).filter(|state| state.run == run)
            .ok_or_else(|| "任务已取消".to_owned())?;
        state.state = body["state"].as_str().unwrap_or("failed").to_owned();
        state.step = body["step"].as_str().unwrap_or_default().to_owned();
        // A bridge job says nothing about T3 itself: keep the version and health the panel shows.
        if ACTIONS.contains(&action) {
            state.version = body["version"].as_str().unwrap_or_default().to_owned();
            state.ip = body["ip"].as_str().unwrap_or_default().to_owned();
            state.port = body["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(3773);
            state.healthy = body["healthy"].as_bool() == Some(true);
        }
        state.error = body["msg"].as_str().unwrap_or_default().to_owned();
        if let Some(reply) = privacy { state.privacy = reply; }
        if CLEANUP_ACTIONS.contains(&action) {
            for key in ["items", "done"] {
                if body[key].is_array() { state.privacy[key] = body[key].clone(); }
            }
            if matches!(state.state.as_str(), "done" | "failed") { state.privacy_finished_ms = privacy_now_ms(); }
        }
        if state.state == "done" && matches!(action, "cleanup-scan" | "privacy-scan") {
            state.privacy["scan_id"] = serde_json::json!(job);
        }
        if PRIVACY_ACTIONS.contains(&action) && matches!(state.state.as_str(), "done" | "failed") {
            state.privacy_finished_ms = privacy_now_ms();
            if state.state == "done" && !state.privacy.is_object() { return Err("云电脑未返回密钥结果".to_owned()); }
        }
        if let Some(active) = body["connect_active"].as_bool() { state.connect.connect_active = active; }
        if link.is_some() { state.link = link; }
        if let Some(mut info) = connect {
            if action == "connect-status" && info.state == "pending" && state.connect.state == "pending"
                && info.checked_ms < state.connect.checked_ms.saturating_add(900_000) {
                info.login_url = std::mem::take(&mut state.connect.login_url);
                info.code = std::mem::take(&mut state.connect.code);
                info.checked_ms = state.connect.checked_ms;
            }
            state.connect = info;
        }
        if CONNECT_ACTIONS.contains(&action) && state.state == "failed" {
            let active = state.connect.connect_active;
            state.connect = connect_info_value(if action == "connect-status" { "unknown" } else { "error" }, &state.error);
            state.connect.connect_active = active;
        }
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

fn link_at_address(link: &PairLink, ip: &str) -> Result<PairLink> {
    validate_link(link)?;
    if !tailnet_ip(ip) { return Err("尚未取得 T3 当前局域网地址，请稍后重试".to_owned()); }
    let mut url = parse_pair_url(&link.url)?;
    url.set_host(Some(ip)).map_err(|_| "配对地址无效".to_owned())?;
    let mut app = parse_pair_url(&link.app)?;
    let pairs: Vec<_> = app.query_pairs().map(|(key, value)| {
        let mut value = value.into_owned();
        if let Ok(mut nested) = url::Url::parse(&value) {
            if matches!(nested.scheme(), "http" | "https") && tailnet_ip(nested.host_str().unwrap_or_default()) {
                nested.set_host(Some(ip)).map_err(|_| "桌面版配对地址无效".to_owned())?;
                value = nested.to_string();
            }
        }
        Ok((key.into_owned(), value))
    }).collect::<Result<Vec<_>>>()?;
    if app.query().is_some() { app.query_pairs_mut().clear().extend_pairs(pairs); }
    Ok(PairLink { url: url.to_string(), app: app.to_string(), expires: link.expires.clone() })
}

fn refresh_pair_address(id: &str) -> Result<()> {
    let run = {
        let mut table = controllers().lock().unwrap();
        let Some(state) = owned(&mut table, id).filter(|state| state.link.as_ref().map_or(false, link_live)) else { return Ok(()); };
        state.run
    };
    let addresses = current_addresses(id)?;
    let ip = addresses["t3_ip"].as_str().unwrap_or_default();
    let mut table = controllers().lock().unwrap();
    if let Some(state) = owned(&mut table, id).filter(|state| state.run == run) {
        if let Some(link) = &state.link { state.link = Some(link_at_address(link, ip)?); }
        state.ip = ip.to_owned();
    }
    Ok(())
}

pub fn status(id: String) -> String {
    #[cfg(windows)]
    bridge_token_init();
    let mut table = controllers().lock().unwrap();
    let empty = Controller::default();
    let state = owned(&mut table, &id).map(|state| &*state).unwrap_or(&empty);
    serde_json::json!({"state": if state.state.is_empty() { "idle" } else { &state.state },
        "step": state.step, "version": state.version, "ip": state.ip, "port": state.port,
        "healthy": state.healthy, "error": state.error, "has_link": state.link.as_ref().map_or(false, link_live),
        "action": state.action}).to_string()
}

/// "操作本机": opens this PC's local bridge to the agents on cloud PC `id`, then asks the cloud PC
/// (bridge-on) to point its Claude Code and Codex at it, unless a valid token has the same URL.
/// `grant` is {"folders": [...], "write": bool, "minutes": 0|60|240, "token_ttl": "1d"}.
/// The optional token TTL accepts 1h/1d/7d/30d; minutes=0 listens until disconnected (at most 12h).
/// Returns "" or an error for the user.
pub fn bridge_start(id: String, grant: String) -> String {
    #[cfg(windows)]
    {
        if let Err(error) = bridge_lease_start(&id) { return error; }
        let job_lock = bridge_job_lock(&id);
        let Ok(_guard) = job_lock.try_lock() else { return "云电脑正在执行其他任务，请稍后再试".to_owned(); };
        {
            let mut table = controllers().lock().unwrap();
            if owned(&mut table, &id).map_or(false, |state| matches!(state.state.as_str(), "queued" | "running")) {
                return "云电脑正在执行其他任务，请稍后再试".to_owned();
            }
        }
        let extra = match bridge_enable(&id, &grant) { Ok(extra) => extra, Err(error) => return error };
        let status: serde_json::Value = serde_json::from_str(&crate::zhidie_bridge::status_json()).unwrap_or_default();
        if status["ready"] == true {
            return String::new();
        }
        let token_ttl = extra["token_ttl"].as_str().unwrap_or("1d");
        if let Err(error) = crate::zhidie_bridge::prepare_token(&id, token_ttl, false) {
            crate::zhidie_bridge::disable(&error.to_string());
            return error.to_string();
        }
        let peer_id = id.clone();
        let error = start_job(id, "bridge-on".to_owned(), extra);
        if !error.is_empty() {
            crate::zhidie_bridge::cancel_token_issue(&peer_id);
            crate::zhidie_bridge::disable(&error);
        }
        error
    }
    #[cfg(not(windows))]
    { let _ = (id, grant); "本机桥仅支持 Windows".to_owned() }
}

/// "立即断开": stops listening while retaining the token and cloud configuration.
pub fn bridge_stop(id: String) -> String {
    #[cfg(windows)]
    {
        let status: serde_json::Value = serde_json::from_str(&crate::zhidie_bridge::status_json()).unwrap_or_default();
        if status["on"] == true && status["peer_id"] == id.as_str() { crate::zhidie_bridge::disable("已断开"); }
    }
    #[cfg(not(windows))]
    let _ = id;
    String::new()
}

/// The bridge panel's reads and the approval answer, as JSON strings for Flutter.
pub fn bridge_status() -> String {
    #[cfg(windows)]
    { bridge_token_init(); crate::zhidie_bridge::status_json() }
    #[cfg(not(windows))]
    { r#"{"on":false,"ready":false}"#.to_owned() }
}

pub fn bridge_pending() -> String {
    #[cfg(windows)]
    { crate::zhidie_bridge::pending_json() }
    #[cfg(not(windows))]
    { "[]".to_owned() }
}

pub fn bridge_decide(id: u64, decision: String) -> bool {
    #[cfg(windows)]
    { crate::zhidie_bridge::decide(id, &decision) }
    #[cfg(not(windows))]
    { let _ = (id, decision); false }
}

pub fn bridge_audit(limit: usize) -> String {
    #[cfg(windows)]
    { crate::zhidie_bridge::audit_json(limit.min(1000)) }
    #[cfg(not(windows))]
    { let _ = limit; "[]".to_owned() }
}

/// {"path": normalized} or {"error": reason}, for the folder picker.
pub fn bridge_check_folder(path: String) -> String {
    #[cfg(windows)]
    let result = crate::zhidie_bridge::validate_folder(&path);
    #[cfg(not(windows))]
    let result: Result<String> = { let _ = path; Err("本机桥仅支持 Windows".to_owned()) };
    match result {
        Ok(path) => serde_json::json!({"path": path}).to_string(),
        Err(error) => serde_json::json!({"error": error}).to_string(),
    }
}

/// The servers this account added on each cloud PC, kept on this PC for the panel:
/// {account: {peer id: {alias: {name, host, port, user, pubkey, status, message, fingerprint}}}}.
const SSH_STORE: &str = "zhidie-ssh-targets";
static SSH_STORE_LOCK: Mutex<()> = Mutex::new(());

fn ssh_store_update<T>(f: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> T) -> Option<T> {
    let account = account_of(&LocalConfig::get_option("access_token"));
    if account.is_empty() { return None; }
    let _guard = SSH_STORE_LOCK.lock().unwrap();
    let mut store: serde_json::Value = serde_json::from_str(&LocalConfig::get_option(SSH_STORE)).unwrap_or_default();
    if !store.is_object() { store = serde_json::json!({}); }
    if !store[&account].is_object() { store[&account] = serde_json::json!({}); }
    let accounts = store.as_object_mut()?;
    let peers = accounts.get_mut(&account)?.as_object_mut()?;
    let result = f(peers);
    peers.retain(|_, servers| servers.as_object().map_or(false, |servers| !servers.is_empty()));
    LocalConfig::set_option(SSH_STORE.to_owned(), store.to_string());
    Some(result)
}

fn ssh_servers<'a>(peers: &'a mut serde_json::Map<String, serde_json::Value>, id: &str) -> &'a mut serde_json::Map<String, serde_json::Value> {
    let servers = peers.entry(id.to_owned()).or_insert_with(|| serde_json::json!({}));
    if !servers.is_object() { *servers = serde_json::json!({}); }
    servers.as_object_mut().unwrap()
}

/// A readable alias from the host (`zd-example-com`), unique on this cloud PC.
fn ssh_alias_for(host: &str, taken: impl Fn(&str) -> bool) -> String {
    let base: String = host.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let base: String = base.trim_matches('-').chars().take(26).collect();
    let base = base.trim_end_matches('-');
    let base = if base.is_empty() { "server" } else { base };
    let mut alias = base.to_owned();
    let mut n = 2;
    while taken(&alias) { alias = format!("{base}-{n}"); n += 1; }
    alias
}

/// 「添加」: `target` is {"name", "host", "port", "user"}. Returns "" or an error for the user.
pub fn ssh_add(id: String, target: String) -> String {
    #[derive(serde::Deserialize)]
    struct Input { name: String, host: String, #[serde(default = "default_ssh_port")] port: u16, user: String }
    fn default_ssh_port() -> u16 { 22 }
    let Ok(input) = serde_json::from_str::<Input>(&target) else { return "服务器参数无效".to_owned() };
    let target = SshTarget { name: input.name.trim().to_owned(), host: input.host.trim().to_owned(), port: input.port,
        user: input.user.trim().to_owned() };
    if !valid_ssh_name(&target.name) { return "名称不能含空格、换行或符号，最多 40 个字".to_owned(); }
    if !valid_ssh_host(&target.host) { return "地址只能是域名或 IP".to_owned(); }
    if target.port == 0 { return "端口无效".to_owned(); }
    if !valid_ssh_user(&target.user) { return "用户名只能含字母、数字和 . _ -，不能以 - 开头".to_owned(); }
    let alias = ssh_store_update(|peers| {
        let servers = ssh_servers(peers, &id);
        if servers.len() >= 20 { return Err("每台云电脑最多添加 20 台服务器".to_owned()); }
        if servers.values().any(|s| s["host"] == target.host.as_str() && s["port"] == target.port && s["user"] == target.user.as_str()) {
            return Err("这台服务器已经添加过了".to_owned());
        }
        let alias = ssh_alias_for(&target.host, |alias| servers.contains_key(alias));
        servers.insert(alias.clone(), serde_json::json!({"name": target.name, "host": target.host, "port": target.port,
            "user": target.user, "status": "adding", "message": "正在添加…", "pubkey": "", "fingerprint": ""}));
        Ok(alias)
    });
    let alias = match alias { Some(Ok(alias)) => alias, Some(Err(error)) => return error, None => return "请先登录".to_owned() };
    let error = start_job(id.clone(), "ssh-add-target".to_owned(), serde_json::json!({"ssh_alias": alias,
        "ssh_name": target.name, "ssh_host": target.host, "ssh_port": target.port, "ssh_user": target.user}));
    if !error.is_empty() { ssh_store_update(|peers| { ssh_servers(peers, &id).remove(&alias); }); }
    error
}

/// 「测试连接」/「删除」 for a server this account added on cloud PC `id`.
pub fn ssh_test(id: String, alias: String) -> String { ssh_alias_job(id, alias, "ssh-test") }

pub fn ssh_remove(id: String, alias: String) -> String { ssh_alias_job(id, alias, "ssh-remove") }

fn ssh_alias_job(id: String, alias: String, action: &str) -> String {
    let known = ssh_store_update(|peers| {
        let servers = ssh_servers(peers, &id);
        let Some(server) = servers.get_mut(&alias) else { return false };
        server["status"] = serde_json::json!(if action == "ssh-test" { "testing" } else { "removing" });
        server["message"] = serde_json::json!(if action == "ssh-test" { "正在测试…" } else { "正在删除…" });
        true
    });
    if known != Some(true) || !valid_ssh_alias(&alias) { return "找不到这台服务器".to_owned(); }
    let error = start_job(id.clone(), action.to_owned(), serde_json::json!({"ssh_alias": alias}));
    if !error.is_empty() { ssh_mark(&id, &alias, "failed", &error); }
    error
}

/// The panel's list: [{alias, name, host, port, user, pubkey, status, message, fingerprint}].
/// status: adding | untested | testing | connected | auth_refused | unreachable | timeout |
/// host_key_changed | failed | removing.
pub fn ssh_list(id: String) -> String {
    let account = account_of(&LocalConfig::get_option("access_token"));
    let store: serde_json::Value = serde_json::from_str(&LocalConfig::get_option(SSH_STORE)).unwrap_or_default();
    let list: Vec<_> = if account.is_empty() { Vec::new() } else {
        store[&account][&id].as_object().into_iter().flatten().map(|(alias, server)| {
            let mut server = server.clone();
            server["alias"] = serde_json::json!(alias);
            server
        }).collect()
    };
    serde_json::json!(list).to_string()
}

fn ssh_mark(id: &str, alias: &str, status: &str, message: &str) {
    ssh_store_update(|peers| {
        if let Some(server) = ssh_servers(peers, id).get_mut(alias) {
            server["status"] = serde_json::json!(status);
            server["message"] = serde_json::json!(message);
        }
    });
}

/// The sealed reply of a finished ssh-* job.
fn ssh_record(id: &str, action: &str, reply: &serde_json::Value) {
    let Some(alias) = reply["alias"].as_str().filter(|alias| valid_ssh_alias(alias)) else { return };
    ssh_store_update(|peers| {
        let servers = ssh_servers(peers, id);
        if action == "ssh-remove" { servers.remove(alias); return; }
        let Some(server) = servers.get_mut(alias) else { return };
        for key in ["status", "message", "pubkey", "fingerprint"] {
            if let Some(value) = reply[key].as_str() { server[key] = serde_json::json!(value); }
        }
        if action == "ssh-add-target" { server["message"] = serde_json::json!("请把公钥加到服务器，然后测试连接"); }
    });
}

/// After an ssh-* job ends without its reply (failed, timed out, cancelled), say so in the list.
fn ssh_settle(id: &str, action: &str, run: u64, extra: &serde_json::Value) {
    let Some(alias) = extra["ssh_alias"].as_str() else { return };
    let (state, error) = controllers().lock().unwrap().get(id).filter(|state| state.run == run)
        .map(|state| (state.state.clone(), state.error.clone())).unwrap_or_else(|| ("failed".to_owned(), "任务已取消".to_owned()));
    if state == "done" {
        if action == "ssh-remove" { ssh_store_update(|peers| { ssh_servers(peers, id).remove(alias); }); }
        return;
    }
    let busy = ssh_store_update(|peers| ssh_servers(peers, id).get(alias)
        .map_or(false, |server| matches!(server["status"].as_str(), Some("adding" | "testing" | "removing"))));
    if busy == Some(true) {
        let message = if error.is_empty() { "云电脑未完成操作".to_owned() } else { error };
        ssh_mark(id, alias, "failed", &if action == "ssh-add-target" { format!("添加失败：{message}") } else { message });
    }
}

#[cfg(windows)]
#[derive(serde::Deserialize)]
struct BridgeGrant {
    folders: Vec<String>,
    write: bool,
    #[serde(default)]
    minutes: u64,
    #[serde(default = "default_token_ttl")]
    token_ttl: String,
}

#[cfg(windows)]
fn default_token_ttl() -> String { "1d".to_owned() }

#[cfg(windows)]
fn bridge_enable(id: &str, grant: &str) -> Result<serde_json::Value> {
    if LocalConfig::get_option("access_token").is_empty() { return Err("请先登录".to_owned()); }
    if Config::get_option("zhidie-lan") != "Y" { return Err("请先在 工具 → 虚拟局域网 中开启".to_owned()); }
    let grant: BridgeGrant = serde_json::from_str(grant).map_err(|_| "授权参数无效".to_owned())?;
    crate::zhidie_bridge::token_ttl_ms(&grant.token_ttl).map_err(|error|error.to_string())?;
    if grant.folders.is_empty() { return Err("请至少选择一个本机文件夹".to_owned()); }
    if !matches!(grant.minutes, 0 | 60 | 240) { return Err("授权时长无效".to_owned()); }
    let addresses = current_addresses(id)?;
    let remote_ip = addresses["lan_ip"].as_str().filter(|ip| tailnet_ip(ip))
        .ok_or_else(|| "云电脑不在虚拟局域网中，请先开机并等它连上".to_owned())?.to_owned();
    bridge_token_init();
    let port = crate::zhidie_bridge::enable(crate::zhidie_bridge::Grant {
        peer_id: id.to_owned(), remote_ip, folders: grant.folders, write: grant.write,
        expires_at: (grant.minutes > 0).then(|| std::time::SystemTime::now() + Duration::from_secs(grant.minutes * 60)),
    }).map_err(|error| error.to_string())?;
    let status: serde_json::Value = serde_json::from_str(&crate::zhidie_bridge::status_json()).unwrap_or_default();
    let local_ip = status["local_ip"].as_str().filter(|ip| tailnet_ip(ip)).map(str::to_owned);
    let Some(local_ip) = local_ip else {
        crate::zhidie_bridge::disable("本机不在虚拟局域网中");
        return Err("本机不在虚拟局域网中".to_owned());
    };
    Ok(serde_json::json!({"bridge_ip": local_ip, "bridge_port": port,"token_ttl":grant.token_ttl}))
}

/// After a bridge-on job ends: without a token the bridge is useless, so close it with the reason.
#[cfg(windows)]
fn bridge_settle(id: &str, run: u64) {
    let status: serde_json::Value = serde_json::from_str(&crate::zhidie_bridge::status_json()).unwrap_or_default();
    crate::zhidie_bridge::cancel_token_issue(id);
    if status["on"] != true { return; }
    if status["ready"] == true || status["peer_id"] != id { return; }
    let error = controllers().lock().unwrap().get(id).filter(|state| state.run == run)
        .map(|state| state.error.clone()).unwrap_or_default();
    crate::zhidie_bridge::disable(&if error.is_empty() { "云电脑未能接入本机桥".to_owned() }
        else { format!("云电脑未能接入本机桥：{error}") });
}

#[cfg(windows)]
fn bridge_job_lock(id: &str) -> std::sync::Arc<Mutex<()>> {
    BRIDGE_JOBS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap()
        .entry(id.to_owned()).or_insert_with(|| std::sync::Arc::new(Mutex::new(()))).clone()
}
#[cfg(windows)]
fn bridge_token_init() {
    crate::zhidie_bridge::start_token_monitor();
    let _ = bridge_lease_monitor();
}
pub fn bridge_tokens() -> String {
    #[cfg(windows)]
    { bridge_token_init(); crate::zhidie_bridge::tokens_json() }
    #[cfg(not(windows))]
    { "[]".to_owned() }
}
pub fn bridge_token_revoke(peer_id: String) -> String {
    #[cfg(windows)]
    { bridge_token_init(); crate::zhidie_bridge::token_revoke(&peer_id).err().map(|e|e.to_string()).unwrap_or_default() }
    #[cfg(not(windows))]
    { let _ = peer_id; "本机桥仅支持 Windows".to_owned() }
}
pub fn bridge_stop_all() -> String {
    #[cfg(windows)]
    { bridge_token_init(); crate::zhidie_bridge::stop_all().err().map(|e|e.to_string()).unwrap_or_default() }
    #[cfg(not(windows))]
    { "本机桥仅支持 Windows".to_owned() }
}
pub fn bridge_token_rotate(peer_id: String, ttl: String) -> String {
    #[cfg(windows)]
    {
        if let Err(error) = bridge_lease_start(&peer_id) { return error; }
        bridge_token_init();
        let job_lock = bridge_job_lock(&peer_id);
        let Ok(_guard) = job_lock.try_lock() else { return "云电脑正在执行其他任务，请稍后再试".to_owned(); };
        let mut table = controllers().lock().unwrap();
        if owned(&mut table, &peer_id).map_or(false, |s|matches!(s.state.as_str(), "queued" | "running")) {
            return "云电脑正在执行其他任务，请稍后再试".to_owned();
        }
        drop(table);
        if let Err(error) = crate::zhidie_bridge::prepare_token(&peer_id, &ttl, true) { return error.to_string(); }
        let status: serde_json::Value = serde_json::from_str(&crate::zhidie_bridge::status_json()).unwrap_or_default();
        let error = start_job(peer_id.clone(), "bridge-on".to_owned(), serde_json::json!({
            "bridge_ip":status["local_ip"],"bridge_port":status["port"]}));
        if !error.is_empty() { crate::zhidie_bridge::cancel_token_issue(&peer_id); }
        error
    }
    #[cfg(not(windows))]
    { let _ = (peer_id, ttl); "本机桥仅支持 Windows".to_owned() }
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
    if refresh_pair_address(&id).is_err() { return "{}".to_owned(); }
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
    let (environment, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .create_subkey("Environment").map_err(|error| format!("open: {error}"))?;
    let mut changed = false;
    let result = (|| -> Result<()> {
        for (name, fallback) in [("T3CODE_DISABLE_AUTO_UPDATE", "true"),
            ("T3CODE_TELEMETRY_ENABLED", "false"), ("T3CODE_OTEL_SDK_DISABLED", "true")] {
            let existing = match environment.get_raw_value(name) {
                Ok(raw) => match <String as winreg::types::FromRegValue>::from_reg_value(&raw) {
                    Ok(value) => Some(value),
                    Err(_) => continue, // Preserve a user's non-string value too.
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(format!("read: {error}")),
            };
            let value = desktop_env_default(existing.as_deref(), fallback);
            if existing.is_none() {
                environment.set_value(name, &value).map_err(|error| format!("set: {error}"))?;
                changed = true;
            }
            // ShellExecute inherits this environment; preserve process-specific user values too.
            if std::env::var_os(name).is_none() { std::env::set_var(name, value); }
        }
        Ok(())
    })();
    if changed {
        std::thread::spawn(|| unsafe {
            use winapi::um::winuser::{SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE};
            let area = crate::platform::wide_string("Environment");
            let mut result = 0;
            SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, 0, area.as_ptr() as _, SMTO_ABORTIFHUNG, 3000, &mut result);
        });
    }
    result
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
    if let Err(error) = refresh_pair_address(&id) { return error; }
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
4. 不要修改 T3CODE_HOST、T3CODE_PORT、DO_NOT_TRACK、T3CODE_TELEMETRY_ENABLED，不要自己开启 T3 Connect，不要运行 `t3 up` 或 `t3 connect`；需要手机连接时请客户在知迭客户端里点开启。
5. 运行 `t3 service restart`，再运行 `t3 service status` 和 `t3 status --json`，确认服务健康、地址是 http://{ip}:{port}。
6. 不要运行 `t3 pair`，也不要把任何配对链接、令牌、密码写进文件或回复，配对由知迭客户端完成。
最后用一张表告诉我：每个提供方装没装、登没登录、T3 服务是否健康。
注意：Claude Code / Codex 用的是你自己的账号。停止使用这台云电脑前，请在这里退出登录（如 `claude /logout`、`codex logout`），如需客服协助清理，请先查看清单并确认；我们不会自动删除云电脑数据，也不会替你退出这些账号。"#, version=state.version, ip=state.ip, port=state.port)
}

fn login_error(action: &str) -> &'static str {
    if action == "install" { "请先登录云电脑桌面后再安装" } else { "请先登录云电脑桌面后再操作" }
}

/// Host-only actions for the local bridge: the cloud PC's agents get (or lose) the `zhidie-local`
/// MCP server that points at the controller PC. The UI starts them through bridge_start/bridge_stop.
const BRIDGE_ACTIONS: [&str; 2] = ["bridge-on", "bridge-off"];
const BRIDGE_MARKER: &str = "# 知迭本机桥（自动生成，关闭时删除）";
#[cfg_attr(not(windows), allow(dead_code))]
const BRIDGE_PROJECT: &str = "zhidie-local";
#[cfg_attr(not(windows), allow(dead_code))]
const BRIDGE_PROJECT_TITLE: &str = "本机（经知迭）";

/// Host-only actions for servers the cloud PC's agents operate over its own OpenSSH client
/// ("其他服务器"). Key login only: no password is ever asked for or stored.
const SSH_ACTIONS: [&str; 3] = ["ssh-add-target", "ssh-test", "ssh-remove"];
// ASCII on purpose: Windows OpenSSH reads this file.
const SSH_BEGIN: &str = "# >>> zhidie servers (managed by Zhidie, do not edit)";
const SSH_END: &str = "# <<< zhidie servers";
#[cfg_attr(not(windows), allow(dead_code))]
const SSH_PROJECTS: &str = "zhidie-servers";

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct SshTarget {
    name: String,
    host: String,
    port: u16,
    user: String,
}

/// `zd-<alias>` in ssh_config, the key file name and the project folder: nothing an ssh option,
/// a path or a shell could read as anything else.
fn valid_ssh_alias(alias: &str) -> bool {
    (1..=32).contains(&alias.len()) && !alias.starts_with('-')
        && alias.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_ssh_host(host: &str) -> bool {
    if host.parse::<std::net::IpAddr>().is_ok() { return true; }
    (1..=253).contains(&host.len()) && host.split('.').all(|label| (1..=63).contains(&label.len())
        && !label.starts_with('-') && !label.ends_with('-')
        && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

fn valid_ssh_user(user: &str) -> bool {
    (1..=32).contains(&user.len()) && !user.starts_with('-')
        && user.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Display name, also the T3 project title: any script, but no whitespace, control or shell characters.
fn valid_ssh_name(name: &str) -> bool {
    (1..=40).contains(&name.chars().count()) && !name.starts_with('-')
        && name.chars().all(|c| !c.is_control() && !c.is_whitespace() && !"\"'`$;&|<>*?(){}[]!#%^\\/~=,".contains(c))
}

fn valid_ssh_target(alias: &str, target: &SshTarget) -> bool {
    valid_ssh_alias(alias) && valid_ssh_name(&target.name) && valid_ssh_host(&target.host)
        && target.port != 0 && valid_ssh_user(&target.user)
}

/// ssh_config with our block at the very top: OpenSSH takes the first value it finds, so a user's
/// `Host *` further down cannot change our entries. The block ends with `Host *` so the user's own
/// global lines that follow stay global. No targets removes the block.
#[cfg_attr(not(windows), allow(dead_code))]
fn ssh_config_with_targets(existing: &str, targets: &std::collections::BTreeMap<String, SshTarget>) -> Result<String> {
    let lines: Vec<&str> = existing.split_inclusive('\n').collect();
    let begin = lines.iter().position(|line| line.trim() == SSH_BEGIN);
    let end = lines.iter().position(|line| line.trim() == SSH_END);
    let rest: String = match (begin, end) {
        (Some(begin), Some(end)) if begin < end => lines[..begin].iter().chain(&lines[end + 1..]).copied().collect(),
        (None, None) => existing.to_owned(),
        _ => return Err("SSH 配置里的知迭区块不完整，未修改".to_owned()),
    };
    let rest = rest.trim_start_matches(['\r', '\n']);
    if targets.is_empty() { return Ok(rest.to_owned()); }
    let mut block = format!("{SSH_BEGIN}\n");
    for (alias, target) in targets {
        if !valid_ssh_target(alias, target) { return Err("服务器参数无效".to_owned()); }
        block.push_str(&format!("Host zd-{alias}\n    HostName {}\n    Port {}\n    User {}\n\
            \x20   IdentityFile ~/.ssh/zhidie/{alias}\n    IdentitiesOnly yes\n\
            \x20   UserKnownHostsFile ~/.ssh/zhidie/{alias}.known_hosts\n    BatchMode yes\n\
            \x20   StrictHostKeyChecking accept-new\n    ServerAliveInterval 30\n", target.host, target.port, target.user));
    }
    block.push_str(&format!("Host *\n{SSH_END}\n"));
    if !rest.is_empty() { block.push('\n'); }
    Ok(block + rest)
}

/// CLAUDE.md / AGENTS.md of the "服务器：<名称>" project.
#[cfg_attr(not(windows), allow(dead_code))]
fn ssh_note(alias: &str, target: &SshTarget) -> String {
    format!("# 服务器：{}\n\n\
        本项目里的一切操作都针对服务器 {}@{}:{}，不是这台云电脑。\n\n\
        - 执行命令：`ssh zd-{alias} '<命令>'`；传文件：`scp <文件> zd-{alias}:<路径>`、`scp zd-{alias}:<路径> .`。\n\
        - 只用密钥登录，已配置好；不要输入密码，不要改服务器的 SSH 配置和 ~/.ssh/authorized_keys。\n\
        - 连不上时把 ssh 的报错原样告诉用户；提示「主机指纹已变化」时停下来，让用户确认，不要删除 known_hosts。\n",
        target.name, target.user, target.host, target.port)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn claude_with_bridge(text: &str, target: Option<(&str, &str)>) -> Result<String> {
    let mut value: serde_json::Value = serde_json::from_str(text).map_err(|_| "Claude Code 配置格式有误".to_owned())?;
    let root = value.as_object_mut().ok_or_else(|| "Claude Code 配置格式有误".to_owned())?;
    if target.is_none() && !root.contains_key("mcpServers") { return Ok(text.to_owned()); }
    let servers = root.entry("mcpServers").or_insert_with(|| serde_json::json!({})).as_object_mut()
        .ok_or_else(|| "Claude Code mcpServers 格式有误".to_owned())?;
    if let Some((url, token)) = target {
        let entry = serde_json::json!({"type": "http", "url": url,
            "headers": {"Authorization": format!("Bearer {token}")}});
        if servers.get("zhidie-local") == Some(&entry) { return Ok(text.to_owned()); }
        servers.insert("zhidie-local".to_owned(), entry);
    } else if servers.remove("zhidie-local").is_none() { return Ok(text.to_owned()); }
    serde_json::to_string_pretty(&value).map_err(|_| "无法写入 Claude Code 配置".to_owned())
}

/// The Codex config without our `[mcp_servers.zhidie_local]` table, its sub-tables and our marker.
#[cfg_attr(not(windows), allow(dead_code))]
fn codex_without_bridge(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut skipping = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed == BRIDGE_MARKER { continue; }
        if trimmed.starts_with('[') {
            let ours = trimmed.find(']').map_or(false, |_| {
                let header = format!("{trimmed}\nx = 0");
                hbb_common::toml::from_str::<hbb_common::toml::Value>(&header).ok()
                    .and_then(|value| value.get("mcp_servers").and_then(|servers| servers.get("zhidie_local")).cloned())
                    .is_some()
            });
            skipping = ours;
        }
        if !skipping { out.push_str(line); }
    }
    out
}

/// The Codex config with our table pointing at the bridge. Refuses a config that does not parse or
/// still defines `zhidie_local` some other way (e.g. inline), rather than guessing.
#[cfg_attr(not(windows), allow(dead_code))]
fn codex_with_bridge(text: &str, bridge: Option<(&str, &str)>) -> Result<String> {
    let mut config = codex_without_bridge(text);
    let mut expected: hbb_common::toml::Value = hbb_common::toml::from_str(text)
        .map_err(|_| "Codex 配置文件格式有误，未修改".to_owned())?;
    if let Some(root) = expected.as_table_mut() {
        if let Some(servers) = root.get_mut("mcp_servers").and_then(|value| value.as_table_mut()) {
            if servers.remove("zhidie_local").is_some() && servers.is_empty() {
                root.remove("mcp_servers");
            }
        }
    }
    let parsed: hbb_common::toml::Value = hbb_common::toml::from_str(&config)
        .map_err(|_| "Codex 配置文件格式有误，未修改".to_owned())?;
    if parsed.get("mcp_servers").and_then(|servers| servers.get("zhidie_local")).is_some() {
        return Err("Codex 配置里已有别的 zhidie_local，未修改".to_owned());
    }
    if parsed != expected {
        return Err("无法单独更新 Codex 本机桥配置，已保留原文件".to_owned());
    }
    if let Some((url, token)) = bridge {
        // One blank line before our table, however often the bridge is reopened.
        config.truncate(config.trim_end_matches(['\r', '\n']).len());
        if !config.is_empty() { config.push('\n'); }
        // Approval on the user's PC can take two minutes and a command up to ten: Codex's default
        // 60 s tool timeout would cut both off.
        config.push_str(&format!("\n{BRIDGE_MARKER}\n[mcp_servers.zhidie_local]\nurl = \"{url}\"\n\
            http_headers = {{ Authorization = \"Bearer {token}\" }}\ntool_timeout_sec = 800\n"));
        let parsed: hbb_common::toml::Value = hbb_common::toml::from_str(&config)
            .map_err(|_| "无法生成 Codex 配置".to_owned())?;
        if parsed["mcp_servers"]["zhidie_local"]["url"].as_str() != Some(url) {
            return Err("无法生成 Codex 配置".to_owned());
        }
    }
    Ok(config)
}

/// Why `ssh zd-<alias> echo ok` failed, as (status, message for the panel).
#[cfg_attr(not(windows), allow(dead_code))]
fn ssh_failure(stderr: &str) -> (&'static str, &'static str) {
    let text = stderr.to_ascii_lowercase();
    if text.contains("remote host identification has changed") || text.contains("host key verification failed") {
        ("host_key_changed", "主机指纹已变化，请确认服务器是否被重装或被冒充")
    } else if text.contains("permission denied") {
        ("auth_refused", "认证被拒，请先把公钥加到服务器")
    } else if text.contains("timed out") {
        ("timeout", "连接超时，请检查地址、端口和服务器防火墙")
    } else if ["could not resolve", "connection refused", "no route to host", "network is unreachable", "unknown host"]
        .iter().any(|needle| text.contains(needle)) {
        ("unreachable", "连不上服务器，请检查地址和端口")
    } else {
        ("failed", "连接失败")
    }
}

/// `SHA256:… (ED25519)` from the first line of `ssh-keygen -l -f <known_hosts>`.
#[cfg_attr(not(windows), allow(dead_code))]
fn ssh_fingerprint(listing: &str) -> String {
    let line = listing.lines().next().unwrap_or_default();
    let hash = line.split_whitespace().find(|part| part.starts_with("SHA256:")).unwrap_or_default();
    let kind = line.rsplit_once('(').map(|(_, kind)| kind.trim_end_matches(')')).unwrap_or_default();
    if hash.is_empty() { String::new() } else if kind.is_empty() { hash.to_owned() } else { format!("{hash} ({kind})") }
}

/// `t3 project add` on a folder that is already an active project fails with this; that is success.
#[cfg_attr(not(windows), allow(dead_code))]
fn project_add_exists(stdout: &str, stderr: &str) -> bool {
    [stdout, stderr].iter().any(|text| text.contains("An active project already exists"))
}

/// CLAUDE.md / AGENTS.md of the "本机（经知迭）" project: choosing that project in T3 is how the
/// user picks "operate my PC".
#[cfg_attr(not(windows), allow(dead_code))]
fn bridge_note(on: bool) -> String {
    let state = if on {
        "本机桥已开启。先调用 local_info 查看已授权的文件夹、权限和剩余时间，只能访问这些文件夹。"
    } else {
        "本机桥已关闭。请提醒用户在知迭里重新授权「操作本机」，然后新开一个会话。"
    };
    format!("# 本机（经知迭）\n\n\
        本项目里的一切文件和命令操作都针对用户自己的电脑（本机），不是这台云电脑。\n\n\
        - {state}\n\
        - 只用 zhidie-local 工具（Codex 里叫 zhidie_local）：local_info、list_dir、read_file、search_files、\
        write_file、edit_file、make_dir、move_path、delete_path、run_command。\n\
        - 不要用内置的读写文件、Shell、PowerShell 等工具，它们操作的是云电脑，不是用户的电脑。\n\
        - 写文件和运行命令要用户在本机逐次确认。被拒绝或超时时如实告诉用户，不要换别的办法绕过。\n\
        - 看不到 zhidie-local 工具时，说明本机桥没开或这个会话开得比授权早，请用户新开会话。\n")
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
    let install = install && (peers.is_null() || address_firewall_args(peers).is_some());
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

fn address_firewall_args(peers: &serde_json::Value) -> Option<Vec<String>> {
    let peers = peers.as_array().filter(|peers| !peers.is_empty())?.iter()
        .map(|peer| peer.as_str().filter(|ip| tailnet_ip(ip))).collect::<Option<Vec<_>>>()?;
    let remote = peers.iter().map(|ip| format!("'{ip}'")).collect::<Vec<_>>().join(",");
    Some(vec!["-NoProfile".to_owned(), "-NonInteractive".to_owned(), "-Command".to_owned(), format!(
        "$ErrorActionPreference='Stop'; Get-NetFirewallRule -ErrorAction Stop | Where-Object {{ $_.Name -eq 'ZhidieT3' }} | Set-NetFirewallRule -RemoteAddress @({remote}) -ErrorAction Stop | Out-Null")])
}

fn address_firewall_query() -> &'static str {
    r#"$ErrorActionPreference='Stop'
$rule=@(Get-NetFirewallRule -ErrorAction Stop | Where-Object { $_.Name -eq 'ZhidieT3' })
$aliases=@(if ($rule.Count) { $rule | Get-NetFirewallInterfaceFilter -ErrorAction Stop | ForEach-Object { $_.InterfaceAlias } })
$remote=@(if ($rule.Count) { $rule | Get-NetFirewallAddressFilter -ErrorAction Stop | ForEach-Object { $_.RemoteAddress } })
$ports=@(if ($rule.Count) { $rule | Get-NetFirewallPortFilter -ErrorAction Stop })
$adapter=@(Get-NetAdapter -IncludeHidden -ErrorAction Stop | Where-Object { $_.Name -eq 'ZhidieLAN' })
$allow=($rule.Count -eq 1 -and $rule[0].Enabled -eq 'True' -and $rule[0].Direction -eq 'Inbound' -and $rule[0].Action -eq 'Allow' -and $ports.Count -eq 1 -and $ports[0].Protocol -eq 'TCP' -and $ports[0].LocalPort -eq '3773')
@{exists=($rule.Count -gt 0); aliases=$aliases; remote=$remote; adapter=($adapter.Count -eq 1); allow=$allow} | ConvertTo-Json -Compress
"#
}

fn address_firewall_repair_args(peers: &serde_json::Value, current: &serde_json::Value, connect: bool) -> Result<Option<Vec<String>>> {
    let exists = current["exists"].as_bool().ok_or_else(|| "T3 防火墙查询结果无效".to_owned())?;
    if connect { return Ok(exists.then(|| firewall_args(false, &serde_json::Value::Null))); }
    if !peers.is_null() && address_firewall_args(peers).is_none() {
        return Ok(exists.then(|| firewall_args(false, &serde_json::Value::Null)));
    }
    let interface_ok = current["adapter"] == true && current["aliases"].as_array().map_or(false, |aliases| {
        aliases.len() == 1 && aliases[0].as_str().map_or(false, |alias| alias.eq_ignore_ascii_case("ZhidieLAN"))
    });
    let desired = if address_firewall_args(peers).is_some() { peers } else {
        if interface_ok || !exists { return Ok(None); }
        if address_firewall_args(&current["remote"]).is_none() {
            return Err("无法确认 ZhidieT3 来源地址，未重建接口规则".to_owned());
        }
        &current["remote"]
    };
    if !interface_ok || !exists {
        let mut args = firewall_args(true, desired);
        args[3] = format!("$ErrorActionPreference='Stop'; Get-NetAdapter -Name 'ZhidieLAN' -IncludeHidden -ErrorAction Stop | Out-Null; {}", args[3]);
        return Ok(Some(args));
    }
    let same_remote = current["remote"].as_array().zip(desired.as_array()).map_or(false, |(old, new)| {
        old.len() == new.len() && new.iter().all(|ip| old.contains(ip))
    });
    Ok(if same_remote { None } else { address_firewall_args(desired) })
}

fn merge_service_env(existing: &str, ip: &str, port: u16) -> String {
    let connect = existing.lines().any(|line| line == "ZHIDIE_T3_CONNECT=1");
    let forced = [("T3CODE_HOST", if connect { "127.0.0.1" } else { ip }.to_owned()), ("T3CODE_PORT", port.to_string()),
        ("DO_NOT_TRACK", "1".to_owned()), ("T3CODE_TELEMETRY_ENABLED", "false".to_owned()),
        ("T3CODE_OTEL_SDK_DISABLED", "true".to_owned())];
    let mut lines: Vec<String> = existing.lines().filter(|line| {
        let key = line.trim_start().strip_prefix("export ").unwrap_or(line.trim_start())
            .split('=').next().unwrap_or_default().trim();
        !key.eq_ignore_ascii_case("T3CODE_LAN") && !key.eq_ignore_ascii_case("ZHIDIE_T3_LAN_HOST")
            && !forced.iter().any(|(k, _)| key.eq_ignore_ascii_case(k))
    }).map(str::to_owned).collect();
    lines.extend(forced.iter().map(|(key, value)| format!("{key}={value}")));
    if connect { lines.push(format!("ZHIDIE_T3_LAN_HOST={ip}")); }
    lines.join("\r\n") + "\r\n"
}

fn merge_connect_env(existing: &str, ip: &str, port: u16, on: bool) -> String {
    let old = existing.lines().filter(|line| !line.starts_with("ZHIDIE_T3_CONNECT=") && !line.starts_with("ZHIDIE_T3_LAN_HOST="))
        .collect::<Vec<_>>().join("\n");
    let old = if on { old + "\nZHIDIE_T3_CONNECT=1" } else { old };
    merge_service_env(&old, ip, port)
}

fn address_refresh_env(existing: &str, ip: &str, connect: bool, running: bool) -> (String, bool) {
    let updated = merge_connect_env(existing, ip, 3773, connect);
    let host = if connect { "127.0.0.1" } else { ip };
    let changed = !existing.lines().any(|line| line.strip_prefix("T3CODE_HOST=") == Some(host));
    (updated, running && changed)
}

fn address_report(ip: &str) -> serde_json::Value {
    serde_json::json!({"job": "address", "ip": ip})
}

// Remove only the precise forwarding rules left by older versions; never create a proxy.
fn legacy_connect_cleanup_script() -> &'static str {
    r#"$ErrorActionPreference='Stop'
$key='HKLM:\SYSTEM\CurrentControlSet\Services\PortProxy\v4tov4\tcp'
$owned=@(if (Test-Path -LiteralPath $key) {
    (Get-ItemProperty -LiteralPath $key).PSObject.Properties | Where-Object {
        $_.Name -match '^100\.88\.\d{1,3}\.\d{1,3}/3773$' -and $_.Value -eq '127.0.0.1/3773'
    }
})
foreach ($rule in $owned) {
    $address=($rule.Name -split '/')[0]
    & netsh.exe interface portproxy delete v4tov4 "listenaddress=$address" listenport=3773 protocol=tcp | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Cannot remove LAN forwarding' }
    if ((Get-ItemProperty -LiteralPath $key).($rule.Name)) { throw 'Forwarding remains' }
}
"#
}

fn connect_listener_script(ip: &str) -> Result<String> {
    if ip != "127.0.0.1" && !tailnet_ip(ip) { return Err("监听地址无效".to_owned()); }
    Ok(format!(r#"$ErrorActionPreference='Stop'
for ($i=0; $i -lt 50; $i++) {{
    $listeners=@(Get-NetTCPConnection -LocalPort 3773 -State Listen -ErrorAction SilentlyContinue)
    if ($listeners.Count -and -not @($listeners | Where-Object {{ $_.LocalAddress -ne '{ip}' }}).Count) {{ exit 0 }}
    Start-Sleep -Milliseconds 200
}}
throw 'Expected exclusive listener was not found'
"#))
}

fn parse_pair_output(output: &str) -> Result<PairLink> {
    let field = |prefix: &str| output.lines().find_map(|line| line.trim().strip_prefix(prefix))
        .map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
        .ok_or_else(|| "无法解析 T3 Code 配对结果".to_owned());
    let link = PairLink { url: field("Pairing URL:")?, app: field("App link:")?, expires: field("Expires:")? };
    validate_link(&link)?;
    Ok(link)
}

fn connect_pair_allowed(action: &str, active: bool) -> Result<()> {
    if action == "pair" && active { return Err(CONNECT_PAIR_PAUSED.to_owned()); }
    Ok(())
}

fn connect_lan_host<'a>(existing: &'a str, current: &'a str, saved: &'a str) -> Result<&'a str> {
    std::iter::once(current).chain(existing.lines().filter_map(|line| line.strip_prefix("ZHIDIE_T3_LAN_HOST=")))
        .chain(std::iter::once(saved)).chain(existing.lines().filter_map(|line| line.strip_prefix("T3CODE_HOST=")))
        .find(|ip| tailnet_ip(ip)).ok_or_else(|| "无法确认应恢复的局域网监听地址".to_owned())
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

pub(crate) fn privacy_host_update(lease: &str, value: &serde_json::Value) -> hbb_common::ResultType<()> {
    #[cfg(windows)]
    host::privacy_update(lease, value).map_err(hbb_common::anyhow::Error::msg)?;
    #[cfg(not(windows))]
    let _ = (lease, value);
    Ok(())
}

pub(crate) fn privacy_idle_job() -> String {
    #[cfg(windows)]
    { host::privacy_idle_job() }
    #[cfg(not(windows))]
    { String::new() }
}

#[cfg(windows)]
pub(crate) fn cleanup_in_progress() -> bool {
    host::cleanup_in_progress()
}

#[cfg(windows)]
pub(crate) fn fence_cleanup_for_update() -> std::result::Result<std::fs::File, &'static str> {
    host::fence_cleanup_for_update()
}

#[cfg(windows)]
pub(crate) fn cut_expired_connect(lease: &str, active: bool, retire: bool) -> hbb_common::ResultType<()> {
    host::cut_connect(lease, active, retire).map_err(hbb_common::anyhow::Error::msg)
}

pub fn run_user(name: &str) {
    #[cfg(windows)]
    host::run_user(name);
    #[cfg(not(windows))]
    let _ = name;
}

#[cfg(windows)]
pub(crate) fn t3_connect_disconnect() -> Result<()> {
    host::disconnect_current_user()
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
    static WORK: Mutex<Work> = Mutex::new(Work { busy: false, guarded: false, last: String::new(), result: None });
    // The job the latest heartbeat offered ("" for none). The platform stops offering a job once
    // it is stale (customer change, lease end, timeout) or a wipe is due; a running job checks
    // this before acting as the desktop user and before handing back a pairing link.
    static OFFER: Mutex<String> = Mutex::new(String::new());
    static CONNECT_PENDING: Mutex<Option<String>> = Mutex::new(None);
    static CONNECT_CUTOFF: Mutex<()> = Mutex::new(());
    static CURRENT_WRITER: Mutex<Option<fs::File>> = Mutex::new(None);
    static PERMIT_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static LOCAL_CLEANUP: OnceLock<Mutex<serde_json::Value>> = OnceLock::new();
    static CLEANUP_SCAN: Mutex<Option<(String, Instant, serde_json::Value)>> = Mutex::new(None);
    const CLEANUP_CONFIRM_TTL: Duration = Duration::from_secs(600);
    const MAX_CLEANUP_SNAPSHOT: usize = 4 * 1024 * 1024;
    const CLEANUP_FENCE: &str = "update-cleanup";

    fn open_cleanup_fence(path: &Path, updating: bool) -> std::io::Result<fs::File> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        let file = OpenOptions::new().read(true).write(updating).create(updating)
            .share_mode(if updating { 0 } else { 1 })
            .custom_flags(0x00200000).open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid cleanup fence"));
        }
        Ok(file)
    }

    pub(super) fn fence_cleanup_for_update() -> std::result::Result<fs::File, &'static str> {
        const UNAVAILABLE: &str = "无法核验本机清理状态，请稍后重试";
        let directory = directory().map_err(|_| UNAVAILABLE)?;
        if !directory.exists() {
            secure_directory(Instant::now() + Duration::from_secs(30)).map_err(|_| UNAVAILABLE)?;
        }
        open_cleanup_fence(&directory.join(CLEANUP_FENCE), true).map_err(|error| {
            if error.raw_os_error() == Some(winapi::shared::winerror::ERROR_SHARING_VIOLATION as i32) {
                "正在清理本机数据，请完成清理后再更新"
            } else {
                UNAVAILABLE
            }
        })
    }

    fn still_offered(job: &str) -> bool {
        *OFFER.lock().unwrap() == job
    }

    fn valid_wipe(job: &str) -> bool {
        job.strip_prefix("wipe-").map_or(false, |gen| (1..=12).contains(&gen.len()) && gen.bytes().all(|b| b.is_ascii_digit()))
    }

    #[derive(Default, serde::Deserialize)]
    struct WipeItems {
        #[serde(default)]
        connect: bool,
    }

    #[derive(serde::Deserialize)]
    struct WipeJob {
        job: String,
        privacy_lease: String,
        keys: Vec<String>,
        #[serde(default)]
        cleanup_sid: String,
        #[serde(default)]
        scan_id: String,
    }

    impl WipeJob {
        fn check(&self) -> Result<()> {
            if !crate::zhidie_managed::privacy_lease_matches(&self.privacy_lease) || !still_offered(&self.job) {
                return Err("清理任务租约已失效，已停止操作".to_owned());
            }
            wipe_check_current(&self.job)
        }

        fn user_argument(&self, action: &str) -> String {
            format!("{action}-{}", self.job)
        }
    }

    fn wipe_check_current(job: &str) -> Result<()> {
        if !valid_wipe(job) { return Err("清理任务无效".to_owned()); }
        let text = read_plain_config(&directory()?.join("privacy-current"))?
            .ok_or_else(|| "清理任务租约已失效".to_owned())?;
        let state: serde_json::Value = serde_json::from_str(&text).map_err(|_| "清理任务租约无效".to_owned())?;
        if state["job"] != job { return Err("清理任务租约已失效，已停止操作".to_owned()); }
        Ok(())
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
        version: String,
        #[serde(default)]
        sha256: String,
        #[serde(default)]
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
        /// bridge-on only: the controller PC's LAN address the platform checked belongs to the
        /// same account.
        #[serde(default)]
        bridge_ip: String,
        #[serde(default)]
        bridge_port: u16,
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
    // cannot pre-create it there and keep ownership of it. SYSTEM and the --zhidie-t3 user process
    // both resolve it from the installed executable.
    fn directory() -> Result<PathBuf> {
        let exe = std::env::current_exe().map_err(|_| "找不到 ZhidieHost 安装目录".to_owned())?;
        Ok(exe.parent().ok_or_else(|| "找不到 ZhidieHost 安装目录".to_owned())?.join("t3"))
    }

    fn connect_active() -> Result<bool> {
        Ok(read_plain_config(&directory()?.join("connect-active"))?.is_some())
    }

    fn local_lan_ip() -> Result<String> {
        let mut command = Command::new("powershell.exe");
        command.args(["-NoProfile", "-NonInteractive", "-Command", r#"
$ErrorActionPreference='Stop'
Get-NetIPAddress -InterfaceAlias 'ZhidieLAN' -AddressFamily IPv4 -ErrorAction Stop |
    Where-Object { $_.IPAddress -like '100.88.*' } | Select-Object -First 1 -ExpandProperty IPAddress
"#]);
        let output = checked(command, Instant::now() + Duration::from_secs(15))?;
        let ip = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !tailnet_ip(&ip) { return Err("本机没有知迭局域网 IPv4 地址".to_owned()); }
        Ok(ip)
    }

    fn refresh_address_firewall(peers: &serde_json::Value) -> Result<()> {
        static NEXT_CHECK: Mutex<Option<Instant>> = Mutex::new(None);
        let mut next = NEXT_CHECK.lock().unwrap();
        if next.map_or(false, |until| Instant::now() < until) { return Ok(()); }
        let result = (|| {
            let active = connect_active()?;
            if !active && !profiles()?.iter().any(|profile| t3_exe(profile).is_some()) { return Ok(()); }
            let mut command = Command::new("powershell.exe");
            command.args(["-NoProfile", "-NonInteractive", "-Command", address_firewall_query()]);
            let output = checked(command, Instant::now() + Duration::from_secs(20))
                .map_err(|error| format!("ZhidieT3 接口查询失败：{error}"))?;
            let current: serde_json::Value = serde_json::from_slice(&output.stdout)
                .map_err(|_| "T3 防火墙查询结果无效".to_owned())?;
            if let Some(args) = address_firewall_repair_args(peers, &current, active)? {
                let mut command = Command::new("powershell.exe");
                command.args(args);
                checked(command, Instant::now() + Duration::from_secs(30))
                    .map_err(|error| format!("ZhidieT3 规则更新失败：{error}"))?;
            }
            Ok(())
        })();
        *next = Some(Instant::now() + Duration::from_secs(if result.is_ok() { 30 } else { 60 }));
        result
    }

    fn refresh_address(peers: &serde_json::Value) -> Result<()> {
        let address = refresh_service_address();
        let firewall = refresh_address_firewall(peers);
        match (address, firewall) {
            (Err(address), Err(firewall)) => Err(format!("{address}；{firewall}")),
            (address, firewall) => address.and(firewall),
        }
    }

    fn refresh_service_address() -> Result<()> {
        // Full refresh (env rewrite, report, desktop-user listener check) only when the address
        // changed or every 10 minutes; heartbeats come every minute.
        static LAST_FULL: Mutex<Option<Instant>> = Mutex::new(None);
        let lan = serde_json::from_str::<serde_json::Value>(&Config::get_option("zhidie-lan-status")).unwrap_or_default();
        let ip = match lan["ip"].as_str().filter(|ip| tailnet_ip(ip)) {
            Some(ip) => ip.to_owned(),
            None => local_lan_ip()?,
        };
        let changed = Config::get_option("zhidie-t3-lan-ip") != ip;
        {
            let mut last = LAST_FULL.lock().unwrap();
            if !changed && last.map_or(false, |at| at.elapsed() < Duration::from_secs(600)) { return Ok(()); }
            *last = Some(Instant::now());
        }
        let result = refresh_service_address_full(&ip);
        if result.is_ok() && changed { Config::set_option("zhidie-t3-lan-ip".to_owned(), ip.clone()); }
        if result.is_err() { *LAST_FULL.lock().unwrap() = None; }
        result
    }

    fn refresh_service_address_full(ip: &str) -> Result<()> {
        if crate::platform::get_active_username().is_empty() {
            return Err("地址刷新需要已登录的桌面用户".to_owned());
        }
        let child = crate::platform::run_as_user_process(&["--zhidie-t3", "address-refresh", ip])
            .map_err(|_| "无法以桌面用户刷新 T3 监听地址".to_owned())?;
        let end = Instant::now() + Duration::from_secs(75);
        loop {
            match child.exit_code() {
                Some(0) => break,
                Some(2) => return Ok(()),
                Some(_) => return Err("T3 监听地址刷新失败".to_owned()),
                None if Instant::now() >= end => {
                    child.terminate().map_err(|_| "无法终止超时的地址刷新进程".to_owned())?;
                    return Err("T3 监听地址刷新超时".to_owned());
                }
                None => std::thread::sleep(Duration::from_millis(200)),
            }
        }
        if connect_active()? { return Ok(()); }
        report(&Config::get_option("zhidie-device-token"), address_report(ip))
    }

    fn refresh_address_user() -> Result<bool> {
        if crate::platform::is_root() || !hbb_common::config::is_incoming_only() || !crate::platform::is_installed() {
            return Err("地址刷新需要已安装宿主的桌面用户身份".to_owned());
        }
        let ip = local_lan_ip()?;
        if std::env::args().nth(3).as_deref() != Some(ip.as_str()) { return Err("局域网地址已改变".to_owned()); }
        let profile = privacy_user_profile(None)?;
        let Some(exe) = t3_exe(&profile) else { return Ok(false); };
        let home = profile.join(".t3");
        let _lock = service_env_lock(&home)?;
        require_connect_owner(&home, "address-refresh", connect_retired()?)?;
        let active = connect_active()?;
        let expected = if active { "127.0.0.1" } else { ip.as_str() };
        let path = home.join("service.env");
        let Some(old) = read_plain_config(&path)? else { return Ok(false); };
        let (updated, _) = address_refresh_env(&old, &ip, active, false);
        if updated == old && verify_listener(expected, Instant::now() + Duration::from_secs(3)).is_ok() {
            return Ok(true);
        }
        replace_service_env(&path, &updated)?;
        let result = t3(&exe, &home, &["service", "restart"], Instant::now() + Duration::from_secs(25))
            .and_then(|_| verify_listener(expected, Instant::now() + Duration::from_secs(10)));
        if result.is_err() {
            replace_service_env(&path, &old)?;
            t3(&exe, &home, &["service", "restart"], Instant::now() + Duration::from_secs(20))?;
            if let Some(previous) = old.lines().find_map(|line| line.strip_prefix("T3CODE_HOST=")) {
                verify_listener(previous, Instant::now() + Duration::from_secs(8))?;
            }
        }
        result.map(|()| true)
    }

    fn verify_listener(ip: &str, deadline: Instant) -> Result<()> {
        let mut verify = Command::new("powershell.exe");
        verify.args(["-NoProfile", "-NonInteractive", "-Command"]).arg(connect_listener_script(ip)?);
        checked(verify, deadline).map(|_| ())
    }

    fn enable_connect(ip: &str, lease: &str) -> Result<()> {
        if !crate::platform::is_root() || !tailnet_ip(ip) { return Err("手机连接标记需要 SYSTEM 身份和局域网地址".to_owned()); }
        let directory = directory()?;
        let _pins = pin_directories(&directory)?;
        let path = directory.join("connect-active");
        if is_reparse(&path) { return Err("手机连接标记路径无效".to_owned()); }
        let mut file = OpenOptions::new().write(true).create(true).truncate(true).open(path)
            .map_err(|_| "无法保存手机连接开启标记".to_owned())?;
        file.write_all(format!("{ip}\n{lease}").as_bytes()).and_then(|_| file.sync_all())
            .map_err(|_| "无法持久化手机连接开启标记".to_owned())?;
        Ok(())
    }

    pub(super) fn cut_connect(lease: &str, active: bool, retire: bool) -> Result<()> {
        if !crate::platform::is_root() { return Ok(()); }
        let _cutoff = CONNECT_CUTOFF.lock().unwrap();
        let directory = directory()?;
        let marker = directory.join("connect-active");
        let saved = read_plain_config(&marker)?;
        if !retire && saved.as_ref().map_or(true, |value| active && value.lines().nth(1) == Some(lease)) {
            return Ok(());
        }
        let cancelled = cancel_connect();
        let profiles = profiles()?;
        let roots = profiles.iter().map(|profile| format!("'{}'",
            windows_path(&profile.join(".t3").to_string_lossy()).replace('\'', "''") + "\\"))
            .collect::<Vec<_>>().join(",");
        let mut stop = Command::new("powershell.exe");
        stop.args(["-NoProfile", "-NonInteractive", "-Command"]).arg(format!(r#"
$ErrorActionPreference='Stop'
$roots=@({roots})
function ManagedTasks {{
    Get-ScheduledTask -ErrorAction Stop | Where-Object {{
        if ($_.TaskPath -ne '\' -or $_.TaskName -notlike 't3code-*') {{ return $false }}
        foreach ($action in $_.Actions) {{
            $argsText=$action.Arguments
            if ($argsText -like '*__service-launcher*' -and @($roots | Where-Object {{
                $argsText.IndexOf('"' + $_ + 'runtime\versions\', [StringComparison]::OrdinalIgnoreCase) -ge 0
            }}).Count) {{ return $true }}
        }}
        return $false
    }}
}}
foreach ($task in @(ManagedTasks)) {{
    if ($task.State -eq 'Running') {{ Stop-ScheduledTask -InputObject $task -ErrorAction Stop }}
    if ($task.State -ne 'Disabled') {{ Disable-ScheduledTask -InputObject $task -ErrorAction Stop | Out-Null }}
}}
if (@(ManagedTasks | Where-Object {{ $_.State -ne 'Disabled' }}).Count) {{ throw 'Managed T3 task still enabled' }}
function ManagedProcesses {{
    Get-CimInstance Win32_Process -Filter "Name = 't3.exe' OR Name = 'cloudflared.exe'" |
        Where-Object {{
            $path=$_.ExecutablePath
            $path -and @($roots | Where-Object {{ $path.StartsWith($_, [StringComparison]::OrdinalIgnoreCase) }}).Count
        }}
}}
foreach ($p in @(ManagedProcesses)) {{
    Stop-Process -Id $p.ProcessId -Force -ErrorAction Stop
    Wait-Process -Id $p.ProcessId -Timeout 5 -ErrorAction SilentlyContinue
}}
if (@(ManagedProcesses).Count) {{ throw 'Managed Connect process still running' }}
$unsafe=@(Get-NetTCPConnection -LocalPort 3773 -State Listen -ErrorAction SilentlyContinue |
    Where-Object {{ $_.LocalAddress -in @('127.0.0.1','::1','0.0.0.0','::') }})
if ($unsafe.Count) {{ throw 'Connect listener still present' }}
"#));
        checked_run(stop, Instant::now() + Duration::from_secs(20), false)
            .map_err(|_| "无法确认旧租约的 T3 Connect 已停止".to_owned())?;
        cancelled?;
        connect_firewall(false, &serde_json::Value::Null, Instant::now() + Duration::from_secs(35))?;
        cleanup_legacy_connect_forwarding()?;
        let retired = directory.join("connect-retired");
        if saved.is_some() {
            fs::rename(&marker, &retired).map_err(|_| "无法保存手机连接已停用状态".to_owned())?;
        } else if !retired.exists() {
            fs::write(&retired, lease).map_err(|_| "无法保存手机连接已停用状态".to_owned())?;
        }
        if retire {
            report(&Config::get_option("zhidie-device-token"),
                serde_json::json!({"job":"connect-retired","privacy_lease":lease}))?;
        }
        Ok(())
    }

    fn restore_connect_listeners(profiles: &[PathBuf], wipe: bool) -> Result<()> {
        if !crate::platform::is_root() { return Err("恢复监听需要 SYSTEM 身份".to_owned()); }
        let path = directory()?.join("connect-active");
        let marker = read_plain_config(&path)?.unwrap_or_default();
        let saved = marker.lines().next().unwrap_or_default();
        let lan = serde_json::from_str::<serde_json::Value>(&Config::get_option("zhidie-lan-status")).unwrap_or_default();
        let current_ip = local_lan_ip().unwrap_or_else(|_| Config::get_option("zhidie-t3-lan-ip"));
        let current = if tailnet_ip(&current_ip) { current_ip.as_str() } else { lan["ip"].as_str().unwrap_or_default() };
        let mut errors: Vec<String> = remove(&path).err().into_iter().collect();
        for profile in profiles {
            if let Err(error) = clean_plain_config(&profile.join(".t3").join("service.env"), |old| {
                Ok(merge_connect_env(if wipe { "" } else { old }, connect_lan_host(old, current, saved)?, 3773, false))
            }) { errors.push(error); }
        }
        if errors.is_empty() { Ok(()) } else { Err(errors.join("；")) }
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
        let mut buffer = vec![0u16; 32768];
        let length = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buffer,
            GETFINALPATHNAMEBYHANDLE_FLAGS(0)) } as usize;
        if length == 0 || length >= buffer.len()
            || windows_path(&String::from_utf16_lossy(&buffer[..length])) != windows_path(&path.to_string_lossy()) {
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

    fn clean_plain_config(path: &Path, clean: impl FnOnce(&str) -> Result<String>) -> Result<()> {
        use std::io::{Seek, SeekFrom};
        let _pins = pin_directories(path.parent().ok_or_else(|| "配置路径无效".to_owned())?)?;
        let Some(mut file) = open_plain_config(path, true)? else { return Ok(()); };
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(|_| "无法读取配置文件".to_owned())?;
        let cleaned = clean(&text)?;
        if cleaned != text {
            file.seek(SeekFrom::Start(0)).and_then(|_| file.write_all(cleaned.as_bytes()))
                .and_then(|_| file.set_len(cleaned.len() as u64)).and_then(|_| file.sync_all())
                .map_err(|_| "无法清理配置文件".to_owned())?;
        }
        Ok(())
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

    fn cleanup_name(name: &str) -> bool {
        valid_job_name(name) || valid_wipe(name)
            || name.strip_prefix("cleanup-scan-").map_or(false, valid_job_name)
    }

    fn valid(job: &Job) -> bool {
        if CLEANUP_ACTIONS.contains(&job.action.as_str()) {
            return cleanup_name(&job.job) && valid_job_name(&job.privacy_lease) && cleanup_keys(&job.keys, true);
        }
        if PRIVACY_ACTIONS.contains(&job.action.as_str()) {
            return valid_job_name(&job.job) && (valid_job_name(&job.privacy_lease) || job.privacy_guard == job.job)
                && (job.action != "privacy-clear" || privacy_keys(&job.keys))
                && base64::decode(&job.pk, base64::Variant::Original).map_or(false, |key| key.len() == 32);
        }
        valid_job_name(&job.job)
            && (ACTIONS.contains(&job.action.as_str()) || BRIDGE_ACTIONS.contains(&job.action.as_str())
                || SSH_ACTIONS.contains(&job.action.as_str()) || CONNECT_ACTIONS.contains(&job.action.as_str()))
            && (job.action != "bridge-on" || (tailnet_ip(&job.bridge_ip) && job.bridge_port >= 1024))
            && (!SSH_ACTIONS.contains(&job.action.as_str()) || valid_ssh_alias(&job.ssh_alias))
            && (job.action != "ssh-add-target" || valid_ssh_target(&job.ssh_alias, &job.ssh_target()))
            && job.version.split('.').count() == 3
            && job.version.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            && job.sha256.len() == 64 && job.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            && job.size > 0 && job.size <= 2 * 1024 * 1024 * 1024
            && base64::decode(&job.pk, base64::Variant::Original).map_or(false, |key| key.len() == 32)
    }

    pub(super) fn privacy_update(lease: &str, response: &serde_json::Value) -> Result<()> {
        PERMIT_READY.store(false, std::sync::atomic::Ordering::SeqCst);
        *OFFER.lock().unwrap() = String::new();
        if !bound() || !crate::platform::is_root() { return Ok(()); }
        if let Some(job) = response["local_cleanup_job"].as_str() {
            let error = local_cleanup_reserve(&serde_json::json!({"job": job, "finish": true}));
            if !error.is_empty() {
                hbb_common::throttled_log!(Duration::from_secs(60), warn,
                    "zhidie: cleanup reservation recovery failed: {error}");
            }
        }
        let value = &response["t3"];
        let offered = if value["privacy_lease"] == lease { value["job"].as_str().unwrap_or_default() } else { "" };
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        let left = response["lease_left"].as_f64().unwrap_or(0.0);
        // Recycled machines have no active lease; their explicit staff job still has a bounded permit.
        let until = now.saturating_add(if left > 0.0 { ((left * 1000.0) as u64).min(90_000) } else { 90_000 });
        let state = serde_json::json!({"job":offered,"lease":lease,"sid":desktop_sid()?,
            "session":privacy_desktop_session()?,"keys":value["keys"],"action":value["action"],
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
        PERMIT_READY.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    fn current_permit() -> Result<serde_json::Value> {
        let text = read_plain_config(&directory()?.join("privacy-current"))?
            .ok_or_else(|| "未取得清理许可，请稍后重试".to_owned())?;
        let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| "清理许可无效".to_owned())?;
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        if now < value["boot_ms"].as_u64().unwrap_or(u64::MAX) || now >= value["until"].as_u64().unwrap_or(0)
            || privacy_now_ms() < value["written_ms"].as_u64().unwrap_or(u64::MAX)
            || value["sid"] != desktop_sid()? || !valid_job_name(value["lease"].as_str().unwrap_or_default()) {
            return Err("清理许可已失效，请重新扫描".to_owned());
        }
        Ok(value)
    }

    pub(super) fn privacy_idle_job() -> String {
        let work = WORK.lock().unwrap();
        if work.busy { String::new() } else { work.last.clone() }
    }

    pub(super) fn cleanup_in_progress() -> bool {
        let work = WORK.lock().unwrap();
        work.busy && work.guarded
    }

    fn privacy_check(job: &Job) -> Result<()> {
        user_timeout(job.user_deadline_ms, unsafe { windows::Win32::System::SystemInformation::GetTickCount64() })?;
        if matches!(job.action.as_str(), "cleanup-run" | "privacy-clear") {
            require_cleanup_sid(&job.cleanup_sid, &staff_cleanup_sid()?)?;
        }
        let state = current_permit()?;
        if job.privacy_guard != job.job || state["job"] != job.job || state["lease"] != job.privacy_lease
            || state["sid"] != job.privacy_sid || state["session"].as_u64() != job.privacy_session.map(u64::from)
            || state["action"] != job.action && !(state["action"] == "wipe" && job.action == "cleanup-run")
            || (CLEANUP_ACTIONS.contains(&job.action.as_str()) || job.action == "privacy-clear")
                && state["keys"] != serde_json::json!(job.keys) {
            return Err("清理任务与当前桌面或租约不符".to_owned());
        }
        Ok(())
    }

    pub(super) fn offer(value: &serde_json::Value) {
        if !crate::platform::is_root() { return; }
        if !PERMIT_READY.load(std::sync::atomic::Ordering::SeqCst) { return; }
        *OFFER.lock().unwrap() = value["job"].as_str().unwrap_or_default().to_owned();
        if !bound() { return; }
        if value["job"].as_str().is_none() {
            if Config::get_option("zhidie-lease-active") != "Y" { return; }
            let mut work = WORK.lock().unwrap();
            if work.busy { return; }
            work.busy = true;
            work.guarded = false;
            let peers = value["peers"].clone();
            if std::thread::Builder::new().name("zhidie-t3-address".to_owned()).spawn(move || {
                if let Err(error) = refresh_address(&peers) {
                    hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie t3 address: {error}");
                }
                WORK.lock().unwrap().busy = false;
            }).is_err() {
                work.busy = false;
                hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie t3: address worker unavailable");
            }
            return;
        }
        let wiping = value["action"].as_str() == Some("wipe");
        let wipe_job = if wiping {
            let Ok(job) = serde_json::from_value::<WipeJob>(value.clone()) else { return; };
            if !valid_wipe(&job.job) || !valid_job_name(&job.privacy_lease) || !cleanup_keys(&job.keys, true) { return; }
            Some(job)
        } else { None };
        let job = if wiping { None } else {
            if Config::get_option("zhidie-lease-active") != "Y" && value["action"] != "cleanup-scan" { return; }
            let Ok(job) = serde_json::from_value::<Job>(value.clone()) else { return; };
            if PRIVACY_ACTIONS.contains(&job.action.as_str()) && !valid_job_name(&job.privacy_lease) { return; }
            if !valid(&job) { return; }
            Some(job)
        };
        let name = job.as_ref().map_or_else(|| value["job"].as_str().unwrap_or_default(), |job| job.job.as_str()).to_owned();
        let mut work = WORK.lock().unwrap();
        if work.busy { return; }
        let cached = if work.last == name { work.result.clone() } else { None };
        if work.last == name && cached.is_none() { return; }
        let guarded = wiping || job.as_ref().map_or(false, |job| {
            matches!(job.action.as_str(), "privacy-clear" | "cleanup-run")
        });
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
        if std::thread::Builder::new().name("zhidie-t3-host".to_owned()).spawn(move || {
            let _cleanup_fence = cleanup_fence;
            if let Some(job) = job.as_ref().filter(|job| cached.is_none() && matches!(job.action.as_str(), "pair" | "status")) {
                if let Err(error) = refresh_address(&job.peers) {
                    hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie t3 address: {error}");
                }
            }
            let mut result = cached.unwrap_or_else(|| {
                let operation = || -> Result<serde_json::Value> {
                    if let Some(wipe_job) = wipe_job.as_ref() {
                        report(&token, serde_json::json!({"job":wipe_job.job,"privacy_lease":wipe_job.privacy_lease,"state":"running"}))?;
                        wipe(wipe_job, deadline)
                    } else if let Some(job) = job.as_ref() { execute(job, &token, deadline) }
                    else { Err("清理任务无效".to_owned()) }
                };
                let result = if wiping || job.as_ref().map_or(false, |j| guarded_action(&j.action)) {
                    execution_directory().and_then(|dir| execution_once(&dir.join(&name), operation))
                } else { operation() };
                result.unwrap_or_else(|error| serde_json::json!({"state":"failed","step":"","msg":error}))
            });
            if wipe_job.as_ref().map_or(false, |j| j.keys.iter().any(|k| k == "t3_connect"))
                || job.as_ref().map_or(false, |job| ACTIONS.contains(&job.action.as_str()) || CONNECT_ACTIONS.contains(&job.action.as_str())) {
                match connect_active() {
                    Ok(active) => result["connect_active"] = serde_json::json!(active),
                    Err(error) => result = serde_json::json!({"state": "failed", "msg": error}),
                }
            }
            result["job"] = serde_json::json!(name);
            if result.get("sealed").is_some() && !still_offered(&name) {
                // Never hand a pairing link to a job the platform no longer offers.
                result = serde_json::json!({"job": name, "state": "failed", "step": "", "msg": "任务已失效"});
            }
            if let Some(job) = job.as_ref() {
                result["privacy_lease"] = serde_json::json!(job.privacy_lease);
            }
            if let Some(job) = wipe_job.as_ref() {
                result["privacy_lease"] = serde_json::json!(job.privacy_lease);
            }
            if cleanup_name_for_staff(&name) && result["msg"] == CLEANUP_USER_CHANGED {
                result["cleanup_user_changed"] = serde_json::json!(true);
            }
            let reported = report(&token, result.clone());
            if let Some(job) = &job {
                if let Err(error) = refresh_address_firewall(&job.peers) {
                    hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie t3 firewall: {error}");
                }
            }
            let mut work = WORK.lock().unwrap();
            work.busy = false;
            // Credential details remain sealed if the report needs retrying.
            work.result = if reported.is_err() { Some(result) } else { None };
        }).is_err() {
            work.busy = false;
            work.last.clear();
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie t3: worker unavailable");
        }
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
        if left.is_zero() { return Err("T3 Code 任务超时".to_owned()); }
        Ok(left)
    }

    fn step(job: &Job, token: &str, label: &str, deadline: Instant) -> Result<()> {
        remaining(deadline - Duration::from_secs(30))?;
        report(token, serde_json::json!({"job": job.job, "state": "running", "step": label,
            "privacy_lease":job.privacy_lease,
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

    fn connect_firewall(allow_lan: bool, peers: &serde_json::Value, deadline: Instant) -> Result<()> {
        firewall_until(allow_lan, peers, deadline)?;
        let expected = allow_lan && (peers.is_null() || address_firewall_args(peers).is_some());
        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", address_firewall_query()]);
        let output = checked(cmd, deadline.min(Instant::now() + Duration::from_secs(15)))?;
        let current: serde_json::Value = serde_json::from_slice(&output.stdout)
            .map_err(|_| "无法核验 T3 防火墙状态".to_owned())?;
        if current["exists"] != expected || (expected && (current["allow"] != true || current["adapter"] != true ||
            current["aliases"] != serde_json::json!(["ZhidieLAN"]) || if peers.is_null() {
                current["remote"] != serde_json::json!(["100.88.0.0/16"])
                    && current["remote"] != serde_json::json!(["100.88.0.0/255.255.0.0"])
            } else { address_firewall_repair_args(peers, &current, false)?.is_some() })) {
            return Err("T3 防火墙未应用目标状态".to_owned());
        }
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

    /// SYSTEM, after confirmed cleanup: writes in place so the user's owner and ACL stay,
    /// and only touches plain files that are not links, never following what a user made.
    /// Claude and ssh configs that do not parse are logged and left alone (the old bridge token
    /// dies with the old customer's bridge). Codex cleanup failures retain the path record for retry.
    fn wipe_bridge(profile: &Path, check: impl Fn() -> Result<()>) -> Result<()> {
        // Run every step: a bad Codex path must not leave the previous customer's SSH keys behind.
        let configs = wipe_agent_configs(profile, &check);
        // Keep the bridge project (and its .codex-home record) until Codex cleanup succeeds, so a retry still finds it.
        let files = wipe_bridge_files(profile, configs.is_err(), &check);
        let failures: Vec<String> = [configs, files].into_iter().filter_map(std::result::Result::err).collect();
        if failures.is_empty() { Ok(()) } else { Err(failures.join("；")) }
    }

    fn wipe_agent_configs(profile: &Path, check: impl Fn() -> Result<()>) -> Result<()> {
        let mut codex = Ok(());
        let mut targets = vec![(profile.join(".claude.json"), "Claude Code")];
        match codex_home(profile, true) {
            Ok(home) => targets.insert(0, (home.join("config.toml"), "Codex")),
            Err(error) => codex = Err(format!("无法清理 Codex 本机桥配置：{error}")),
        }
        for (path, kind) in targets {
            check()?;
            let result = clean_plain_config(&path, |text| match kind {
                "Codex" => Ok(codex_without_bridge(text)),
                "Claude Code" => claude_with_bridge(text, None),
                _ => ssh_config_with_targets(text, &Default::default()),
            });
            if let Err(error) = result {
                if kind == "Codex" { codex = Err(format!("无法清理 Codex 本机桥配置：{error}")); }
                hbb_common::log::warn!("zhidie t3: {kind} config cleanup skipped: {error}");
            }
        }
        codex
    }

    fn wipe_bridge_files(profile: &Path, keep_project: bool, check: impl Fn() -> Result<()>) -> Result<()> {
        let ssh_dir = profile.join(".ssh");
        let mut result = Ok(());
        for (path, what) in [(profile.join(BRIDGE_PROJECT), "本机项目"), (ssh_dir.join("zhidie"), "服务器密钥"),
            (profile.join(SSH_PROJECTS), "服务器项目")] {
            if keep_project && what == "本机项目" { continue; }
            if path.starts_with(&ssh_dir) && is_reparse(&ssh_dir) { continue; }
            check()?;
            // remove_dir_all does not follow links inside the directory.
            let removed = match fs::symlink_metadata(&path) {
                Ok(_) if is_reparse(&path) => fs::remove_dir(&path),
                Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(&path),
                Ok(_) => fs::remove_file(&path),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            };
            if removed.is_err() { result = Err(format!("无法清除上一位客户的{what}")); }
        }
        result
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

    fn wipe(job: &WipeJob, deadline: Instant) -> Result<serde_json::Value> {
        job.check()?;
        let envelope = serde_json::json!({"job":job.job,"action":"cleanup-run","privacy_lease":job.privacy_lease,
            "keys":job.keys,"cleanup_sid":job.cleanup_sid,"scan_id":job.scan_id});
        let job: Job = serde_json::from_value(envelope).map_err(|_| "清理任务无效".to_owned())?;
        execute(&job, &Config::get_option("zhidie-device-token"), deadline)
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
        let cleanup_sid = if cleanup_name_for_staff(&job.job) || matches!(job.action.as_str(),
            "cleanup-scan" | "privacy-scan" | "cleanup-run" | "privacy-clear") {
            let current = staff_cleanup_sid()?;
            if matches!(job.action.as_str(), "cleanup-run" | "privacy-clear") {
                require_cleanup_sid(&job.cleanup_sid, &current)?;
            }
            Some(current)
        } else { None };
        remaining(deadline)?;
        if matches!(job.action.as_str(), "connect-on" | "connect-off" | "uninstall") { cancel_connect()?; }
        if job.action == "pair" { connect_pair_allowed(&job.action, connect_active()?)?; }
        if job.action == "connect-status" && CONNECT_PENDING.lock().unwrap().is_some() {
            return connect_sealed(job, connect_info_value("pending", "正在等待客户完成 T3 Connect 登录"));
        }
        let directory = secure_directory(deadline)?;
        let out = directory.join(format!("{}.out", job.job));
        if cleanup_sid.is_none() {
            if let Ok(result) = read_result(&out) {
                remove(&out)?;
                if job.action == "uninstall" && result["state"] == "done" {
                    firewall_until(false, &serde_json::Value::Null, deadline)?;
                    remove_cached_zips()?;
                    remove_update_policy();
                }
                return Ok(result);
            }
        }
        if crate::platform::get_active_username().is_empty() { return Err(login_error(&job.action).to_owned()); }
        let sid = match cleanup_sid.as_ref() {
            Some(sid) => sid.clone(),
            None => desktop_sid().map_err(|_| login_error(&job.action).to_owned())?,
        };
        let privacy_session = if guarded_action(&job.action) { Some(privacy_desktop_session()?) } else { None };
        let zip = directory.join(format!("{}.zip", job.sha256.to_lowercase()));
        if job.action == "install" {
            step(job, token, "下载并校验", deadline)?;
            download(job, &zip, deadline)?;
        }
        let current_ip = if PRIVACY_ACTIONS.contains(&job.action.as_str()) || CLEANUP_ACTIONS.contains(&job.action.as_str()) { String::new() } else { local_lan_ip()? };
        let ip = current_ip.as_str();
        if !bound() || Config::get_option("zhidie-device-token") != token
            || Config::get_option("zhidie-lease-active") != "Y" && !cleanup_name_for_staff(&job.job) {
            return Err("设备授权已失效".to_owned());
        }
        let manifest = if job.action == "cleanup-run" {
            let mut scan = CLEANUP_SCAN.lock().unwrap();
            if scan.as_ref().map_or(true, |(id, at, _)| id != &job.scan_id || at.elapsed() >= CLEANUP_CONFIRM_TTL) {
                return Err("本机扫描清单已失效，请重新扫描并确认".to_owned());
            }
            scan.take().map(|(_, _, manifest)| manifest)
        } else { None };
        if job.action == "install" { firewall_until(!connect_active()?, &job.peers, deadline)?; }
        let path = directory.join(&job.job);
        remove(&path)?;
        let mut file = if manifest.is_some() {
            create_cleanup_task(&path, &sid).map_err(|_| "无法创建私有清理任务".to_owned())?
        } else {
            OpenOptions::new().write(true).create_new(true).open(&path)
                .map_err(|_| "无法创建 T3 Code 任务".to_owned())?
        };
        let data = serde_json::json!({"job": job.job, "action": job.action, "pk": job.pk, "zip": zip,
            "sha256": job.sha256, "size": job.size, "version": job.version, "ip": ip, "port": 3773,
            "bridge_ip": job.bridge_ip, "bridge_port": job.bridge_port, "ssh_alias": job.ssh_alias,
            "ssh_name": job.ssh_name, "ssh_host": job.ssh_host, "ssh_port": job.ssh_port, "ssh_user": job.ssh_user,
            "keys": job.keys, "cleanup_sid": job.cleanup_sid,
            "cleanup_manifest": manifest,
            "privacy_guard": job.job, "privacy_lease": job.privacy_lease,
            "privacy_sid": sid, "privacy_session": privacy_session,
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
        let mut connect_detached = false;
        let mut switching_connect = None;
        let result_limit = if job.action == "cleanup-scan" { MAX_CLEANUP_SNAPSHOT as u64 + 32768 } else { 32768 };
        let mut result = (|| {
            step(job, token, if job.action == "install" { "以桌面用户执行（含预装）" } else { "以桌面用户执行" }, deadline)?;
            if !still_offered(&job.job) { return Err("任务已失效".to_owned()); }
            remaining(deadline - Duration::from_secs(30))?;
            if job.action == "connect-on" {
                let _cutoff = CONNECT_CUTOFF.lock().unwrap();
                privacy_check_offer(job)?;
                switching_connect = Some(false);
                cleanup_legacy_connect_forwarding()?;
                connect_firewall(false, &serde_json::Value::Null, deadline)?;
                enable_connect(ip, &job.privacy_lease)?;
            } else if job.action == "connect-off" {
                switching_connect = Some(connect_active()?);
                connect_firewall(true, &job.peers, deadline)?;
            }
            let child = crate::platform::run_as_user_process(&["--zhidie-t3", &job.job]).map_err(|error| {
                hbb_common::log::warn!("zhidie t3: desktop user launch failed: {error}");
                login_error(&job.action).to_owned()
            })?;
            loop {
                if job.action == "connect-on" && !still_offered(&job.job) {
                    child.terminate().map_err(|_| "无法终止过期的手机连接任务".to_owned())?;
                    return Err("手机连接任务所属租约已失效".to_owned());
                }
                let privacy_running = guarded_action(&job.action) && job.action != "connect-on" && child.exit_code().is_none();
                if let Ok(mut result) = if privacy_running { Err("等待密钥任务退出".to_owned()) }
                    else { read_result_limited(&out, result_limit) } {
                    if job.action == "connect-on" && result["connect_pending"] == true {
                        watch_connect(job, token, &path, &out)?;
                        connect_detached = true;
                    }
                    if let Some(fields) = result.as_object_mut() {
                        for key in ["connect_pending", "connect_finished"] { fields.remove(key); }
                    }
                    return Ok(result);
                }
                // The child writes its result before it exits; an exit without one would otherwise
                // leave this step waiting out the whole job deadline.
                if let Some(code) = child.exit_code() {
                    if let Ok(result) = read_result_limited(&out, result_limit) { return Ok(result); }
                    hbb_common::log::warn!("zhidie t3: desktop user process exited with {code:#x} without a result");
                    return Err(format!("桌面用户进程异常退出（{code:#x}）"));
                }
                // A privacy worker must have exited before WORK becomes idle and a new tenant is admitted.
                if privacy_running && Instant::now() < deadline && still_offered(&job.job)
                    && PERMIT_READY.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(200)); continue;
                }
                if privacy_running || Instant::now() >= deadline {
                    child.terminate().map_err(|_| "无法终止桌面任务".to_owned())?;
                    return Err("桌面任务已过期或许可失效".to_owned());
                }
                std::thread::sleep(Duration::from_millis(500).min(remaining(deadline)?));
            }
        })();
        let done = result.as_ref().map_or(false, |value| value["state"] == "done");
        if job.action == "connect-off" && done {
            remove(&directory.join("connect-active"))?;
            remove(&directory.join("connect-retired"))?;
        }
        if let Some(was_active) = switching_connect.filter(|_| !done) {
            if job.action == "connect-on" { remove(&directory.join("connect-active"))?; }
            connect_firewall(!was_active, &job.peers, Instant::now() + Duration::from_secs(40))?;
        }
        if created_policy && !done { remove_update_policy(); }
        if !connect_detached { remove(&out)?; remove(&path)?; }
        if job.action == "uninstall" && done {
            firewall_until(false, &serde_json::Value::Null, deadline)?;
            remove_cached_zips()?;
            remove_update_policy();
        }
        if let (Some(sid), Ok(value)) = (cleanup_sid, &mut result) {
            if value["state"] == "done" {
                value["cleanup_sid"] = serde_json::json!(sid);
            }
        }
        if job.action == "cleanup-scan" {
            if let Ok(value) = &mut result {
                if let Some(manifest) = value.as_object_mut().and_then(|value| value.remove("cleanup_manifest")) {
                    *CLEANUP_SCAN.lock().unwrap() = Some((job.job.clone(), Instant::now(), manifest));
                    value["cleanup_snapshot"] = serde_json::json!(true);
                }
            }
        }
        result
    }

    fn privacy_check_offer(job: &Job) -> Result<()> {
        let text = read_plain_config(&directory()?.join("privacy-current"))?
            .ok_or_else(|| "密钥任务租约已失效".to_owned())?;
        let state: serde_json::Value = serde_json::from_str(&text).map_err(|_| "密钥任务租约无效".to_owned())?;
        if !crate::zhidie_managed::privacy_lease_matches(&job.privacy_lease) || state["job"] != job.job {
            return Err("密钥任务租约已失效".to_owned());
        }
        Ok(())
    }

    fn cleanup_name_for_staff(job: &str) -> bool {
        valid_wipe(job) || job.strip_prefix("cleanup-scan-").map_or(false, valid_job_name)
    }

    /// Exactly FILE_GENERIC_WRITE for the desktop user on `<job>.out`: icacls "(W)" lacks READ_CONTROL,
    /// so Rust's `write(true)` (GENERIC_WRITE) open was denied and no result was ever written.
    const RESULT_GRANT: &str = "(RC,S,WD,AD,WEA,WA)";

    fn read_result(path: &Path) -> Result<serde_json::Value> {
        read_result_limited(path, 32768)
    }

    fn read_result_limited(path: &Path, limit: u64) -> Result<serde_json::Value> {
        let file = fs::File::open(path).map_err(|_| "等待 T3 Code 执行结果".to_owned())?;
        let mut bytes = Vec::new();
        file.take(limit + 1).read_to_end(&mut bytes).map_err(|_| "无法读取 T3 Code 结果".to_owned())?;
        if bytes.len() as u64 > limit { return Err("T3 Code 结果过大".to_owned()); }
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
        let old = read_plain_config(&path)?.unwrap_or_default();
        let new = merge_connect_env(&old, ip, port, connect_active()?);
        if old == new { return Ok(false); }
        replace_service_env(&path, &new)?;
        Ok(true)
    }

    fn service_env_lock(home: &Path) -> Result<fs::File> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        let _pins = pin_directories(home)?;
        let file = OpenOptions::new().write(true).create(true).share_mode(0)
            .custom_flags(0x00200000).open(home.join(".zhidie-service-env.lock"))
            .map_err(|_| "T3 监听配置正在更新，请稍后重试".to_owned())?;
        if file.metadata().map_err(|_| "无法核验配置锁".to_owned())?.file_attributes() & 0x400 != 0 {
            return Err("T3 监听配置锁路径无效".to_owned());
        }
        Ok(file)
    }

    fn replace_service_env(path: &Path, value: &str) -> Result<()> {
        use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};
        use windows::{core::PCWSTR, Win32::Storage::FileSystem::{ReplaceFileW, REPLACE_FILE_FLAGS}};
        let home = path.parent().ok_or_else(|| "T3 配置目录无效".to_owned())?;
        let _pins = pin_directories(home)?;
        if is_reparse(path) { return Err("T3 配置是重解析点".to_owned()); }
        let temp = home.join(format!(".service-env-{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| {
            let mut file = OpenOptions::new().write(true).access_mode(0x40000000 | 0x00060000)
                .create_new(true).share_mode(0).open(&temp)
                .map_err(|_| "无法创建 T3 临时配置".to_owned())?;
            private_file_acl(&file)?;
            file.write_all(value.as_bytes()).and_then(|_| file.sync_all())
                .map_err(|_| "无法保存 T3 临时配置".to_owned())?;
            drop(file);
            if path.exists() {
                // The original DACL can grant access to a desktop user when SYSTEM retires Connect.
                let old: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                let new: Vec<_> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
                return unsafe {
                    ReplaceFileW(PCWSTR(old.as_ptr()), PCWSTR(new.as_ptr()), PCWSTR::null(),
                        REPLACE_FILE_FLAGS(0), None, None)
                }.map_err(|_| "无法保留权限并替换 service.env".to_owned());
            }
            fs::rename(&temp, path).map_err(|_| "无法替换 service.env".to_owned())
        })();
        if result.is_err() {
            if let Err(error) = remove(&temp) { hbb_common::log::warn!("zhidie T3 config: {error}"); }
        }
        result
    }

    fn cleanup_legacy_connect_forwarding() -> Result<()> {
        let mut command = Command::new("powershell.exe");
        command.args(["-NoProfile", "-NonInteractive", "-Command"]).arg(legacy_connect_cleanup_script());
        checked_run(command, Instant::now() + Duration::from_secs(30), false)
            .map(|_| ()).map_err(|_| "无法清理旧版手机连接转发".to_owned())
    }

    fn update_connect_env(home: &Path, ip: &str, on: bool) -> Result<()> {
        let path = home.join("service.env");
        let old = read_plain_config(&path)?.unwrap_or_default();
        replace_service_env(&path, &merge_connect_env(&old, ip, 3773, on))
    }

    fn wipe_connect_files(home: &Path, check: impl Fn() -> Result<()>) -> Result<()> {
        let secrets = home.join("userdata").join("secrets");
        let _secret_pins = pin_directories(&secrets)?;
        let mut paths = connect_cleanup_paths(home);
        match fs::read_dir(&secrets) {
            Ok(entries) => for entry in entries {
                let entry = entry.map_err(|_| "无法读取 T3 Connect 状态目录".to_owned())?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("cloud-") && name.ends_with(".bin") && !paths.contains(&entry.path()) {
                    paths.push(entry.path());
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("无法读取 T3 Connect 状态目录".to_owned()),
        }
        for path in paths {
            check()?;
            let _pins = pin_directories(path.parent().ok_or_else(|| "Connect 清理路径无效".to_owned())?)?;
            let result = match fs::symlink_metadata(&path) {
                Ok(_) if is_reparse(&path) => return Err("Connect 清理路径含重解析点".to_owned()),
                Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(&path),
                Ok(_) => fs::remove_file(&path),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            };
            result.map_err(|_| "无法删除 T3 Connect 登录状态文件".to_owned())?;
        }
        Ok(())
    }

    fn connect_has_state(home: &Path) -> bool {
        if connect_cleanup_paths(home).iter().any(|path| match fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            _ => true,
        }) { return true; }
        let secrets = home.join("userdata").join("secrets");
        if is_reparse(&home.join("userdata")) || is_reparse(&secrets) { return true; }
        match fs::read_dir(secrets) {
            Ok(entries) => entries.into_iter().any(|entry| entry.map_or(true, |entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with("cloud-") && name.ends_with(".bin")
            })),
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        }
    }

    fn connect_wipe_marker(directory: &Path, profile: &Path) -> PathBuf {
        directory.join(format!("connect-wipe-{:x}.pending", Sha256::digest(windows_path(&profile.to_string_lossy()).as_bytes())))
    }

    fn connect_wipe_pending(marker: &Path) -> Result<bool> {
        match fs::symlink_metadata(marker) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err("无法核验 T3 Connect 解绑待确认标记".to_owned()),
        }
    }

    fn mark_connect_wipe(marker: &Path) -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let _pins = pin_directories(marker.parent().ok_or_else(|| "Connect 标记路径无效".to_owned())?)?;
        if connect_wipe_pending(marker)? { return Ok(()); }
        let mut file = OpenOptions::new().write(true).create_new(true).share_mode(0)
            .access_mode(0x40000000 | 0x00060000).open(marker)
            .map_err(|_| "无法保存 T3 Connect 解绑待确认标记，已保留本地状态".to_owned())?;
        // wipe is SYSTEM-only; this replaces inheritance with the current SID and SYSTEM only.
        private_file_acl(&file)?;
        file.write_all(b"T3 Connect unlink unconfirmed\n").and_then(|_| file.sync_all())
            .map_err(|_| "无法持久化 T3 Connect 解绑待确认标记".to_owned())
    }

    fn check_connect_wipe_markers(directory: &Path) -> Result<()> {
        let _pins = pin_directories(directory)?;
        for entry in fs::read_dir(directory).map_err(|_| "无法读取 Connect 解绑待确认标记".to_owned())? {
            let name = entry.map_err(|_| "无法读取 Connect 解绑待确认标记".to_owned())?.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("connect-wipe-") && name.ends_with(".pending") {
                return Err("仍有用户的 T3 Connect 解绑未确认，已保留登录状态和运行程序，请重试清理".to_owned());
            }
        }
        Ok(())
    }

    fn wipe_profile_connect(profile: &Path, marker: &Path, disconnect: impl FnOnce() -> Result<()>, check: impl Fn() -> Result<()>) -> Result<()> {
        let home = profile.join(".t3");
        if !connect_wipe_pending(marker)? && !connect_has_state(&home) { return Ok(()); }
        check()?;
        mark_connect_wipe(marker)?;
        disconnect()?;
        wipe_connect_files(&home, &check)?;
        check()?;
        remove(marker)
    }

    // 0.1.13: ProviderCredentialStore, settingsSecrets, AntigravityAuthSupport,
    // CodexManagedHome/CodexHomeLayout and makeCursorCredentialStore. Never keep provider sessions.
    fn t3_provider_credential(relative: &Path) -> bool {
        let parts: Vec<_> = relative.iter().map(|part| part.to_string_lossy().to_ascii_lowercase()).collect();
        let parts: Vec<_> = parts.iter().map(String::as_str).collect();
        match parts.as_slice() {
            ["userdata", "secrets", name] => name.strip_suffix(".bin").map_or(false, |name|
                ["provider-auth-", "provider-config-", "provider-env-", "source-control-", "github-token-",
                    "usage-limit-source-", "text-generator-", "voice-cloud-", "device-host-", "simlock-device-host-"]
                    .iter().any(|prefix| name.strip_prefix(*prefix).map_or(false, |suffix| !suffix.is_empty()))),
            ["userdata", "providers", "antigravity", _, "antigravity-acp", "acp_token.json"] => true,
            ["userdata", "providers", "codex", _, "shadow", "auth.json"] => true,
            ["userdata", "provider-auth", _, "cursor.json"] => true,
            _ => false,
        }
    }

    fn wipe_t3_data(profile: &Path, keep_connect: bool, check: impl Fn() -> Result<()>) -> Result<()> {
        let home = profile.join(".t3");
        fn clean(home: &Path, path: &Path, keep_connect: bool, check: &impl Fn() -> Result<()>) -> Result<bool> {
            use std::os::windows::fs::MetadataExt;
            check()?;
            let _parents = pin_directories(path.parent().ok_or_else(|| "T3 清理路径无效".to_owned())?)?;
            let metadata = match fs::symlink_metadata(path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(_) => return Err("无法读取上一位客户的 T3 数据".to_owned()),
            };
            let relative = path.strip_prefix(home).map_err(|_| "T3 清理路径超出用户目录".to_owned())?;
            let cloud_secret = relative.parent() == Some(Path::new(r"userdata\secrets"))
                && relative.file_name().map_or(false, |name| {
                    let name = name.to_string_lossy();
                    name.starts_with("cloud-") && name.ends_with(".bin")
                });
            if keep_connect && (relative == Path::new("runtime") || relative == Path::new("service.env")
                || relative == Path::new(".zhidie-service-env.lock") || relative == Path::new(r"userdata\environment-id")
                || cloud_secret || connect_cleanup_paths(home).iter().any(|p| p == path)) {
                return Ok(true);
            }
            if metadata.file_attributes() & 0x400 != 0 { return Ok(true); }
            if metadata.is_file() && t3_provider_credential(relative) { return Ok(true); }
            if metadata.is_dir() {
                let pins = pin_directories(path)?;
                let mut kept = false;
                for entry in fs::read_dir(path).map_err(|_| "无法读取 T3 数据目录".to_owned())? {
                    let entry = entry.map_err(|_| "无法读取 T3 数据目录".to_owned())?;
                    kept |= clean(home, &entry.path(), keep_connect, check)?;
                }
                drop(pins);
                if kept { return Ok(true); }
                check()?;
                fs::remove_dir(path).map_err(|_| "无法清除上一位客户的 T3 数据目录".to_owned())?;
            } else {
                check()?;
                fs::remove_file(path).map_err(|_| "无法清除上一位客户的 T3 数据文件".to_owned())?;
            }
            Ok(false)
        }
        if !inside_profile(profile, &home) { return Err("T3 清理路径超出用户目录".to_owned()); }
        clean(&home, &home, keep_connect, &check).map(|_| ())
    }

    fn wipe_connect(profiles: &[PathBuf], markers: &Path, job: &WipeJob) -> Result<()> {
        job.check()?;
        let mut errors: Vec<String> = [cancel_connect(), restore_connect_listeners(profiles, true), cleanup_legacy_connect_forwarding()]
            .into_iter().filter_map(std::result::Result::err).collect();
        for profile in profiles {
        let disconnect = wipe_profile_connect(profile, &connect_wipe_marker(markers, profile), || -> Result<()> {
        if crate::platform::get_active_username().is_empty() { return Err("桌面用户未登录，无法解绑并确认 T3 Connect 已断开；其余清理继续".to_owned()); }
        let sid = desktop_sid()?;
        let entry = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
            .open_subkey(format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid}"))
            .map_err(|_| "无法确认 Connect 桌面用户目录".to_owned())?;
        let active: String = entry.get_value("ProfileImagePath").map_err(|_| "无法读取 Connect 桌面用户目录".to_owned())?;
        if windows_path(&profile.to_string_lossy()) != windows_path(&active) {
            return Err("其他 Windows 用户仍有 Connect 状态，无法以当前桌面用户确认其解绑".to_owned());
        }
        job.check()?;
        let child = crate::platform::run_as_user_process(&["--zhidie-t3", &job.user_argument("connect-wipe")])
            .map_err(|_| "无法以桌面用户断开 Connect，已保留状态和运行程序供重试".to_owned())?;
        let end = Instant::now() + Duration::from_secs(140);
        let code = loop {
            if let Some(code) = child.exit_code() { break code; }
            if Instant::now() >= end { return Err("Connect 确认清理断开超时，已保留状态和运行程序供重试".to_owned()); }
            std::thread::sleep(Duration::from_millis(200));
        };
        if code == 0 { Ok(()) }
        else { Err("T3 Connect 解绑、退出或状态确认失败，请在账号页面移除此设备；其余清理继续".to_owned()) }
        }, || job.check());
        if let Err(error) = disconnect { errors.push(error); }
        }
        if let Err(error) = check_connect_wipe_markers(markers) { errors.push(error); }
        if errors.is_empty() { Ok(()) } else { Err(errors.join("；")) }
    }

    fn wipe_connect_user(job: &str) -> Result<()> {
        if crate::platform::is_root() || !hbb_common::config::is_incoming_only() || !crate::platform::is_installed() {
            return Err("Connect 确认清理需要已安装宿主的桌面用户身份".to_owned());
        }
        let profile = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| "找不到用户目录".to_owned())?);
        let exe = t3_exe(&profile).ok_or_else(|| "未找到受管 T3 Code，无法确认 Connect 已断开".to_owned())?;
        wipe_check_current(job)?;
        disconnect_connect_for_wipe(&exe, &profile.join(".t3"), || wipe_check_current(job))
    }

    fn disconnect_connect_for_wipe(exe: &Path, home: &Path, check: impl Fn() -> Result<()>) -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let secrets = home.join("userdata").join("secrets");
        let _pins = pin_directories(&secrets)?;
        let mut saved: Vec<(PathBuf, Vec<u8>)> = Vec::new();
        let result = (|| -> Result<()> {
            for path in connect_cleanup_paths(home).into_iter().filter(|path| path.parent() == Some(secrets.as_path())) {
                if let Some(mut file) = open_plain_config(&path, false)? {
                    let mut bytes = Vec::new();
                    let read = file.read_to_end(&mut bytes);
                    saved.push((path, bytes));
                    read.map_err(|_| "无法暂存 Connect 状态，已取消解绑".to_owned())?;
                }
            }
            let disconnected = disconnect_connect_wipe_checked(exe, home, &check);
            if disconnected.is_err() {
                // T3 0.1.13 clears local link files even when the relay DELETE fails.
                // Keep refreshed credentials that still exist; restore only files the CLI removed.
                for (path, bytes) in &saved {
                    check()?;
                    if open_plain_config(path, false)?.is_some() { continue; }
                    let mut file = OpenOptions::new().write(true).create_new(true).share_mode(0)
                        .access_mode(0x40000000 | 0x00060000).open(path)
                        .map_err(|_| "Connect 解绑未确认，恢复重试所需状态失败".to_owned())?;
                    private_file_acl(&file)?;
                    file.write_all(bytes).and_then(|_| file.sync_all())
                        .map_err(|_| "Connect 解绑未确认，保存重试所需状态失败".to_owned())?;
                }
            }
            disconnected
        })();
        for (_, bytes) in &mut saved { utils::memzero(bytes); }
        result
    }

    fn disconnect_connect_wipe_checked(exe: &Path, home: &Path, check: impl Fn() -> Result<()>) -> Result<()> {
        for command in ["unlink", "logout"] {
            check()?;
            let mut output = t3(exe, home, &["connect", command], Instant::now() + Duration::from_secs(35))?;
            let failed = [&output.stdout, &output.stderr].iter().any(|bytes| {
                let text = String::from_utf8_lossy(bytes);
                text.contains("Could not revoke") || text.contains("record was not revoked")
                    || text.contains("could not stop its tunnel") || text.contains("may still be running")
            });
            utils::memzero(&mut output.stdout);
            utils::memzero(&mut output.stderr);
            if failed { return Err("T3 Connect 解绑或退出未确认".to_owned()); }
        }
        check()?;
        if query_connect_disconnected(exe, home, Instant::now() + Duration::from_secs(35))? { Ok(()) }
        else { Err("未能确认 T3 Connect 已解绑并退出登录".to_owned()) }
    }

    pub(super) fn disconnect_current_user() -> Result<()> {
        if crate::platform::is_root() { return Err("T3 Connect 断开需要桌面用户身份".to_owned()); }
        let profile = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| "找不到用户目录".to_owned())?);
        let home = profile.join(".t3");
        if !connect_has_state(&home) { return Ok(()); }
        let exe = t3_exe(&profile).ok_or_else(|| "未找到受管 T3 Code，无法断开 Connect".to_owned())?;
        disconnect_connect_home(&exe, &home, false)
    }

    fn connect_sealed(job: &Job, mut info: ConnectInfo) -> Result<serde_json::Value> {
        sodiumoxide::init().map_err(|_| "加密初始化失败".to_owned())?;
        let bytes = base64::decode(&job.pk, base64::Variant::Original).map_err(|_| "手机连接公钥无效".to_owned())?;
        let pk = box_::PublicKey::from_slice(&bytes).ok_or_else(|| "手机连接公钥无效".to_owned())?;
        let active = connect_active()?;
        info.connect_active = active;
        if info.state != "pending" {
            erase(&mut info.login_url);
            erase(&mut info.code);
        }
        let mut plaintext = serde_json::to_vec(&info).map_err(|_| "无法加密手机连接结果".to_owned())?;
        let sealed = sealedbox::seal(&plaintext, &pk);
        utils::memzero(&mut plaintext);
        Ok(serde_json::json!({"state": "done", "step": "手机连接", "connect_active": active,
            "sealed": base64::encode(sealed, base64::Variant::Original)}))
    }

    fn write_connect_result(job: &Job, result: &serde_json::Value) -> Result<()> {
        let mut file = OpenOptions::new().write(true).truncate(true).open(directory()?.join(format!("{}.out", job.job)))
            .map_err(|_| "无法打开手机连接结果文件".to_owned())?;
        file.write_all(result.to_string().as_bytes()).and_then(|_| file.sync_all())
            .map_err(|_| "无法保存手机连接密文".to_owned())
    }

    fn cancel_connect() -> Result<()> {
        let pending = CONNECT_PENDING.lock().unwrap().clone();
        if let Some(name) = pending {
            remove(&directory()?.join(name))?;
            let end = Instant::now() + Duration::from_secs(150);
            while CONNECT_PENDING.lock().unwrap().is_some() {
                if Instant::now() >= end { return Err("手机登录仍在退出，请稍后重试".to_owned()); }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        Ok(())
    }

    // The desktop handoff stays alive after publishing the sealed prompt. It writes a terminal
    // marker to the same ACL-protected result file when login finishes; no cleartext is persisted.
    fn watch_connect(job: &Job, token: &str, path: &Path, out: &Path) -> Result<()> {
        let (name, token, path, out) = (job.job.clone(), token.to_owned(), path.to_owned(), out.to_owned());
        let lease = job.privacy_lease.clone();
        let peers = job.peers.clone();
        *CONNECT_PENDING.lock().unwrap() = Some(name.clone());
        let spawned = std::thread::Builder::new().name("zhidie-t3-connect".to_owned()).spawn(move || {
            let end = Instant::now() + Duration::from_secs(1200);
            loop {
                if let Ok(result) = read_result(&out) {
                    if result["connect_finished"] == true {
                        let confirmed_lease = current_permit().map_or(false, |permit| permit["lease"] == lease);
                        if confirmed_lease && path.exists() {
                            let mut result = result;
                            if result["state"] == "failed" {
                                if let Err(error) = (|| {
                                    remove(&directory()?.join("connect-active"))?;
                                    connect_firewall(true, &peers, Instant::now() + Duration::from_secs(40))
                                })() {
                                    hbb_common::log::warn!("zhidie Connect rollback: {error}");
                                }
                            }
                            result["job"] = serde_json::json!(name);
                            result["privacy_lease"] = serde_json::json!(lease);
                            result["connect_active"] = serde_json::json!(connect_active().unwrap_or(true));
                            if let Err(error) = report(&token, result) {
                                hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie Connect completion: {error}");
                            }
                        }
                        break;
                    }
                }
                if !bound() || Config::get_option("zhidie-device-token") != token
                    || Config::get_option("zhidie-lease-active") != "Y" || Instant::now() >= end {
                    if let Err(error) = remove(&path) {
                        hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie t3 connect: {error}");
                    }
                    if Instant::now() >= end { break; }
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            for file in [&out, &path] {
                if let Err(error) = remove(file) { hbb_common::log::warn!("zhidie t3 connect: {error}"); }
            }
            *CONNECT_PENDING.lock().unwrap() = None;
        });
        if spawned.is_err() {
            *CONNECT_PENDING.lock().unwrap() = None;
            remove(&directory()?.join(&job.job))?;
            return Err("无法启动手机登录监控".to_owned());
        }
        Ok(())
    }

    fn connect_status_user(exe: &Path, home: &Path, deadline: Instant) -> ConnectInfo {
        match t3(exe, home, &["connect", "status", "--json"], deadline) {
            Ok(mut output) => {
                let info = parse_connect_status(&String::from_utf8_lossy(&output.stdout));
                utils::memzero(&mut output.stdout);
                utils::memzero(&mut output.stderr);
                info
            }
            Err(_) => connect_info_value("unknown", "未取得 T3 Connect 状态，请稍后重试"),
        }
    }

    fn connect_enable_user(job: &Job, exe: &Path, home: &Path, deadline: Instant) -> Result<serde_json::Value> {
        let path = home.join("service.env");
        let old = read_plain_config(&path)?.ok_or_else(|| "请先确认 T3 Code 服务已安装".to_owned())?;
        let result = connect_enable_user_inner(job, exe, home, deadline);
        if result.is_err() {
            replace_service_env(&path, &old)?;
            if directory()?.join(&job.job).is_file() {
                t3(exe, home, &["service", "restart"], Instant::now() + Duration::from_secs(25))?;
                let previous_ip = old.lines().find_map(|line| line.strip_prefix("T3CODE_HOST=")).unwrap_or_default();
                if previous_ip == "127.0.0.1" || tailnet_ip(previous_ip) {
                    verify_listener(previous_ip, Instant::now() + Duration::from_secs(10))?;
                }
            }
        }
        result
    }

    fn connect_retired() -> Result<bool> {
        Ok(read_plain_config(&directory()?.join("connect-retired"))?.is_some())
    }

    fn require_connect_owner(home: &Path, action: &str, retired: bool) -> Result<()> {
        if retired && action != "connect-off" && connect_has_state(home) {
            return Err("上一租约的手机连接已停用，请由客服确认解绑原账号后再启动 T3 Code".to_owned());
        }
        Ok(())
    }

    fn connect_enable_user_inner(job: &Job, exe: &Path, home: &Path, deadline: Instant) -> Result<serde_json::Value> {
        update_env(home, &job.ip, job.port)?;
        t3(exe, home, &["service", "restart"], deadline)?;
        verify_listener("127.0.0.1", deadline).map_err(|_| "未能核验仅监听回环，已取消手机登录".to_owned())?;
        let path = directory()?.join(&job.job);
        privacy_check(job)?;
        let mut command = Command::new(exe);
        command.args(["connect", "--headless"]).env("T3CODE_HOME", home).env("T3CODE_HOST", "127.0.0.1")
            .env("DO_NOT_TRACK", "1").env("T3CODE_TELEMETRY_ENABLED", "false").env("T3CODE_OTEL_SDK_DISABLED", "true")
            .env("NO_COLOR", "1").creation_flags(NO_WINDOW).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|_| "无法启动 T3 Connect 登录".to_owned())?;
        let stdout = child.stdout.take().map(|pipe| Reader::start(Box::new(pipe)));
        let stderr = child.stderr.take().map(|pipe| Reader::start(Box::new(pipe)));
        let result = (|| -> Result<()> {
            let stdout = stdout.as_ref().ok_or_else(|| "无法读取手机登录提示".to_owned())?;
            if stderr.is_none() { return Err("无法读取手机登录结果".to_owned()); }
            let end = Instant::now() + Duration::from_secs(900);
            let mut published = false;
            loop {
                if !path.exists() { return Err("手机登录已取消".to_owned()); }
                if Instant::now() >= end { return Err("手机登录等待已过期，请重新开启".to_owned()); }
                if !published {
                    let info = {
                        let state = stdout.0 .0.lock().unwrap();
                        if state.failed { return Err("手机登录提示无效".to_owned()); }
                        parse_connect_prompt(&String::from_utf8_lossy(&state.bytes)).ok()
                    };
                    if let Some(info) = info {
                        let mut result = connect_sealed(job, info)?;
                        result["connect_pending"] = serde_json::json!(true);
                        write_connect_result(job, &result)?;
                        published = true;
                    }
                }
                match child.try_wait().map_err(|_| "无法等待手机登录结果".to_owned())? {
                    Some(status) if status.success() => return Ok(()),
                    Some(_) => return Err("T3 Connect 登录或设备关联失败，请重新开启".to_owned()),
                    None => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        })();
        if result.is_err() {
            if child.kill().is_ok() {
                if child.wait().is_err() { hbb_common::log::warn!("zhidie t3 connect: 无法回收手机登录进程"); }
            } else if child.try_wait().ok().flatten().is_none() {
                hbb_common::log::warn!("zhidie t3 connect: 无法终止手机登录进程");
            }
        }
        for reader in [stdout, stderr].into_iter().flatten() { reader.abandon(); }
        result?;
        // The upstream CLI may rewrite service.env while applying its route choice.
        if update_env(home, &job.ip, job.port)? { t3(exe, home, &["service", "restart"], Instant::now() + Duration::from_secs(30))?; }
        verify_listener("127.0.0.1", Instant::now() + Duration::from_secs(10))?;
        connect_sealed(job, connect_status_user(exe, home, Instant::now() + Duration::from_secs(15)))
    }

    fn disconnect_connect_home(exe: &Path, home: &Path, confirm_unlink: bool) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(115);
        if !confirm_unlink && query_connect_disconnected(exe, home, Instant::now() + Duration::from_secs(10)) == Ok(true) { return Ok(()); }
        let mut errors = Vec::new();
        for (command, message) in [("unlink", "设备解绑失败，请在 T3 Connect 账号页面移除此设备"),
            ("logout", "T3 Connect 退出登录失败")] {
            if confirm_unlink && !errors.is_empty() { break; }
            match t3(exe, home, &["connect", command], deadline.min(Instant::now() + Duration::from_secs(35))) {
                Ok(mut output) => {
                    let failed = [&output.stdout, &output.stderr].iter().any(|bytes| {
                        let text = String::from_utf8_lossy(bytes);
                        text.contains("Could not revoke") || text.contains("record was not revoked")
                            || text.contains("could not stop its tunnel") || text.contains("may still be running")
                    });
                    utils::memzero(&mut output.stdout);
                    utils::memzero(&mut output.stderr);
                    if failed { errors.push(message); }
                }
                Err(_) => errors.push(message),
            }
        }
        match query_connect_disconnected(exe, home, deadline) {
            Ok(true) => {}
            _ => errors.push("未能确认 T3 Connect 已解绑并退出登录"),
        }
        if errors.is_empty() { Ok(()) } else { Err(errors.join("；")) }
    }

    fn query_connect_disconnected(exe: &Path, home: &Path, deadline: Instant) -> Result<bool> {
        let mut output = t3(exe, home, &["connect", "status", "--json"], deadline)
            .map_err(|_| "无法查询 T3 Connect 断开状态".to_owned())?;
        let result = connect_disconnected(&String::from_utf8_lossy(&output.stdout));
        utils::memzero(&mut output.stdout);
        utils::memzero(&mut output.stderr);
        result
    }

    fn connect_disconnect_user(exe: &Path, home: &Path, ip: &str) -> Result<()> {
        super::t3_connect_disconnect()?;
        let path = home.join("service.env");
        let old = read_plain_config(&path)?.unwrap_or_default();
        let deadline = Instant::now() + Duration::from_secs(30);
        update_connect_env(home, ip, false)?;
        let result = t3(exe, home, &["service", "restart"], deadline)
            .and_then(|_| verify_listener(ip, deadline));
        if result.is_err() {
            replace_service_env(&path, &old)?;
            t3(exe, home, &["service", "restart"], Instant::now() + Duration::from_secs(25))?;
        }
        result
    }

    fn connect_off_retired_user(job: &Job, exe: &Path, home: &Path, deadline: Instant) -> Result<()> {
        if connect_has_state(home) {
            disconnect_connect_for_wipe(exe, home, || privacy_check(job))?;
        }
        privacy_check(job)?;
        update_connect_env(home, &job.ip, false)?;
        // Retirement disabled the scheduled task. Reinstall it with the LAN-only environment.
        t3(exe, home, &["service", "install"], deadline)?;
        privacy_check(job)?;
        t3(exe, home, &["service", "restart"], deadline)?;
        verify_listener(&job.ip, deadline)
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

    /// bridge-on / bridge-off as the desktop user. The token is made here, written only into this
    /// user's Claude Code and Codex configs, and returns sealed to the job key, so the platform never
    /// sees it. Either agent may be missing; the job fails only when neither could be set up.
    fn bridge(job: &Job, deadline: Instant) -> Result<serde_json::Value> {
        if crate::platform::is_root() { return Err("本机桥不允许以 SYSTEM 配置".to_owned()); }
        let deadline = deadline.min(Instant::now() + Duration::from_secs(180));
        let profile = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| "找不到用户目录".to_owned())?);
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
            .unwrap_or_else(|| profile.join("AppData").join("Local"));
        let path = provider_path(&profile, &local, &std::env::var_os("PATH").unwrap_or_default(),
            std::env::var_os("CODEX_INSTALL_DIR").as_deref())?;
        let on = job.action == "bridge-on";
        let mut token = String::new();
        if on {
            if !tailnet_ip(&job.bridge_ip) || job.bridge_port < 1024 { return Err("本机桥地址无效".to_owned()); }
            sodiumoxide::init().map_err(|_| "加密初始化失败".to_owned())?;
            let mut raw = sodiumoxide::randombytes::randombytes(32);
            token = base64::encode(&raw, base64::Variant::UrlSafeNoPadding);
            utils::memzero(&mut raw);
        }
        let url = format!("http://{}:{}/mcp", job.bridge_ip, job.bridge_port);
        let target = on.then_some((url.as_str(), token.as_str()));
        let claude = bridge_claude(&profile, &path, target);
        let codex = bridge_codex(&profile, &path, target);
        let project = bridge_project(&profile, on, deadline);
        let label = |result: &Result<()>| match result { Ok(()) => "已配置".to_owned(), Err(error) => error.clone() };
        let step = format!("Claude Code：{}；Codex：{}", label(&claude), label(&codex));
        if on && claude.is_err() && codex.is_err() {
            hbb_common::log::warn!("zhidie bridge: neither agent configured ({step})");
            unsafe { utils::memzero(token.as_bytes_mut()); }
            return Err(format!("云电脑上无法配置智能体：{step}"));
        }
        project?;
        if !on && (claude.is_err() || codex.is_err()) { return Err(format!("云电脑侧配置未清理：{step}")); }
        let mut result = serde_json::json!({"state": "done", "step": step, "version": "",
            "ip": job.ip, "port": job.port, "healthy": false});
        if on {
            let bytes = base64::decode(&job.pk, base64::Variant::Original).map_err(|_| "任务公钥无效".to_owned())?;
            let key = box_::PublicKey::from_slice(&bytes).ok_or_else(|| "任务公钥无效".to_owned())?;
            let mut plaintext = serde_json::to_vec(&serde_json::json!({"token": token}))
                .map_err(|_| "无法加密本机桥凭据".to_owned())?;
            let sealed = sealedbox::seal(&plaintext, &key);
            utils::memzero(&mut plaintext);
            unsafe { utils::memzero(token.as_bytes_mut()); }
            result["sealed"] = serde_json::json!(base64::encode(sealed, base64::Variant::Original));
        }
        Ok(result)
    }

    fn bridge_claude(profile: &Path, path: &std::ffi::OsStr, target: Option<(&str, &str)>) -> Result<()> {
        use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};
        use winapi::um::winbase::MoveFileExW;
        // winapi 0.3.9 declares ReplaceFileW without its BOOL result.
        #[link(name = "kernel32")]
        extern "system" {
            fn ReplaceFileW(replaced: *const u16, replacement: *const u16, backup: *const u16, flags: u32,
                exclude: *mut std::ffi::c_void, reserved: *mut std::ffi::c_void) -> i32;
        }
        if target.is_some() && !provider_candidates("claude", path).iter().any(|p| p.is_file()) {
            return Err("未安装".to_owned());
        }
        let config = profile.join(".claude.json");
        let _pins = pin_directories(profile)?;
        for _ in 0..4 {
            let old = read_plain_config(&config)?;
            if old.is_none() && target.is_none() { return Ok(()); }
            let mut new = claude_with_bridge(old.as_deref().unwrap_or("{}"), target)?;
            if old.as_deref() == Some(new.as_str()) { return Ok(()); }
            let temp = profile.join(format!(".claude-zhidie-{}.tmp", uuid::Uuid::new_v4()));
            let written = (|| -> Result<bool> {
                let mut file = OpenOptions::new().write(true).access_mode(0x40000000 | 0x00060000)
                    .create_new(true).share_mode(0).open(&temp)
                    .map_err(|_| "无法创建 Claude Code 临时配置".to_owned())?;
                private_file_acl(&file)?;
                file.write_all(new.as_bytes()).and_then(|_| file.sync_all())
                    .map_err(|_| "无法保存 Claude Code 临时配置".to_owned())?;
                drop(file);
                let _verified = pin_directories(profile)?;
                if read_plain_config(&config)? != old { return Ok(false); }
                let wide = |p: &Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<u16>>();
                let (destination, source) = (wide(&config), wide(&temp));
                let replaced = unsafe {
                    if old.is_some() {
                        ReplaceFileW(destination.as_ptr(), source.as_ptr(), std::ptr::null(), 0,
                            std::ptr::null_mut(), std::ptr::null_mut()) != 0
                    } else { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0) != 0 }
                };
                if !replaced {
                    if read_plain_config(&config)? != old { return Ok(false); }
                    return Err("无法原子替换 Claude Code 配置".to_owned());
                }
                Ok(read_plain_config(&config)?.as_deref() == Some(new.as_str()))
            })();
            if let Err(error) = fs::remove_file(&temp) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    hbb_common::throttled_log!(Duration::from_secs(60), warn,
                        "zhidie t3: Claude temporary config cleanup failed: {error}");
                }
            }
            erase(&mut new);
            if written? { return Ok(()); }
        }
        Err("Claude Code 配置被并发修改，请重试".to_owned())
    }

    fn codex_home(profile: &Path, cleanup: bool) -> Result<PathBuf> {
        if cleanup {
            let record = profile.join(BRIDGE_PROJECT).join(".codex-home");
            let _pins = pin_directories(record.parent().ok_or_else(|| "Codex 路径无效".to_owned())?)?;
            if let Some(home) = read_plain_config(&record)? {
                let home = PathBuf::from(home);
                if !home.is_absolute() { return Err("记录的 Codex 目录无效".to_owned()); }
                return profile_bound(profile, home);
            }
        }
        let configured = if crate::platform::is_root() {
            // SYSTEM's CODEX_HOME/HKCU belong to SYSTEM, never to the desktop user.
            let profiles = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
                .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList")
                .map_err(|_| "无法读取用户 Codex 目录".to_owned())?;
            let mut configured = None;
            for sid in profiles.enum_keys() {
                let sid = sid.map_err(|_| "无法读取用户配置项".to_owned())?;
                let entry = profiles.open_subkey(&sid).map_err(|_| "无法读取用户目录".to_owned())?;
                let value: String = entry.get_value("ProfileImagePath").map_err(|_| "无法读取用户目录".to_owned())?;
                if windows_path(&value) != windows_path(&profile.to_string_lossy()) { continue; }
                match winreg::RegKey::predef(winreg::enums::HKEY_USERS).open_subkey(format!(r"{sid}\Environment")) {
                    Ok(environment) => match environment.get_value::<String, _>("CODEX_HOME") {
                        Ok(home) => configured = Some(std::ffi::OsString::from(home)),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(_) => return Err("无法读取用户 CODEX_HOME".to_owned()),
                    },
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err("无法读取用户环境变量".to_owned()),
                }
                break;
            }
            configured
        } else { std::env::var_os("CODEX_HOME") };
        let home = configured.filter(|home| !home.is_empty()).map(PathBuf::from).unwrap_or_else(|| profile.join(".codex"));
        if home.is_absolute() { return profile_bound(profile, home); }
        if crate::platform::is_root() { return Err("用户 CODEX_HOME 不是已解析的绝对路径，无法清理".to_owned()); }
        let home = std::env::current_dir().map(|current| current.join(home)).map_err(|_| "无法解析 Codex 目录".to_owned())?;
        profile_bound(profile, home)
    }

    /// Bridge writes and SYSTEM cleanup must accept exactly the same profile-local paths.
    fn profile_bound(profile: &Path, home: PathBuf) -> Result<PathBuf> {
        if inside_profile(profile, &home) { return Ok(home); }
        Err("CODEX_HOME 必须位于当前用户目录内，已拒绝操作，请人工检查".to_owned())
    }

    pub(super) fn inside_profile(profile: &Path, home: &Path) -> bool {
        !home.components().any(|part| matches!(part, std::path::Component::ParentDir | std::path::Component::CurDir))
            && windows_path(&home.to_string_lossy()).starts_with(&(windows_path(&profile.to_string_lossy()).trim_end_matches('\\').to_owned() + "\\"))
    }

    /// `[mcp_servers.zhidie_local]` in `$CODEX_HOME/config.toml` (default `~/.codex`), replaced
    /// through a temporary file so Codex never reads half a config.
    fn bridge_codex(profile: &Path, path: &std::ffi::OsStr, target: Option<(&str, &str)>) -> Result<()> {
        let home = codex_home(profile, target.is_none())?;
        if target.is_some() && !provider_candidates("codex", path).iter().any(|p| p.is_file()) {
            return Err("未安装".to_owned());
        }
        bridge_codex_home(profile, &home, target)
    }

    fn bridge_codex_home(profile: &Path, home: &Path, target: Option<(&str, &str)>) -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        profile_bound(profile, home.to_path_buf())?;
        let _home_pins = pin_directories(home)?;
        let config = home.join("config.toml");
        if target.is_some() {
            let project = profile.join(BRIDGE_PROJECT);
            let _pins = pin_directories(&project)?;
            fs::create_dir_all(&project).map_err(|_| "无法保存 Codex 配置目录".to_owned())?;
            let _created_pins = pin_directories(&project)?;
            let record = project.join(".codex-home");
            let previous = read_plain_config(&record)?;
            if let Some(previous) = previous.as_deref() {
                let previous = profile_bound(profile, PathBuf::from(previous))?;
                if windows_path(&previous.to_string_lossy()) != windows_path(&home.to_string_lossy()) {
                    return Err("Codex 目录已变化，请先确认清理旧的本机桥配置".to_owned());
                }
            }
            // Record only after old credentials are gone, before any new token can be written.
            let value = home.to_string_lossy();
            if previous.is_some() { clean_plain_config(&record, |_| Ok(value.to_string()))?; }
            else {
                let mut file = OpenOptions::new().write(true).create_new(true).open(&record)
                    .map_err(|_| "无法创建 Codex 配置目录记录".to_owned())?;
                file.write_all(value.as_bytes()).and_then(|_| file.sync_all())
                    .map_err(|_| "无法保存 Codex 配置目录记录".to_owned())?;
            }
        }
        let old = read_plain_config(&config)?;
        if target.is_none() && old.is_none() { return Ok(()); }
        let old = old.unwrap_or_default();
        let mut new = codex_with_bridge(&old, target)?;
        if new != old {
            fs::create_dir_all(&home).map_err(|_| "无法创建配置目录".to_owned())?;
            let _created_pins = pin_directories(home)?;
            let temp = home.join(format!("config.toml.zhidie-{}", uuid::Uuid::new_v4()));
            let mut file = OpenOptions::new().write(true).create_new(true).share_mode(0)
                .access_mode(0x40000000 | 0x00060000).open(&temp).map_err(|_| "无法创建 Codex 临时配置".to_owned())?;
            let written = (|| -> Result<()> {
                private_file_acl(&file)?;
                file.write_all(new.as_bytes()).and_then(|_| file.sync_all()).map_err(|_| "无法写入配置".to_owned())
            })();
            drop(file);
            let written = written.and_then(|()| fs::rename(&temp, &config).map_err(|_| "无法替换配置".to_owned()));
            if written.is_err() { let _ = fs::remove_file(&temp); }
            written?;
        }
        unsafe { utils::memzero(new.as_bytes_mut()); }
        Ok(())
    }

    /// `~/zhidie-local`, registered in T3 as 本机（经知迭）, with the instructions that make it the "operate my PC" project. Kept when the
    /// bridge closes, with a note saying so.
    fn write_project_note(path: &Path, note: &str) -> Result<()> {
        let _pins = pin_directories(path.parent().ok_or_else(|| "项目路径无效".to_owned())?)?;
        match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(mut file) => file.write_all(note.as_bytes()).map_err(|_| "无法写入项目说明".to_owned()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(_) => Err("无法创建项目说明".to_owned()),
        }
    }

    fn bridge_project(profile: &Path, on: bool, deadline: Instant) -> Result<()> {
        let project = profile.join(BRIDGE_PROJECT);
        if !on && !project.exists() { return Ok(()); }
        if is_reparse(&project) { return Err("本机项目目录无效".to_owned()); }
        fs::create_dir_all(&project).map_err(|_| "无法创建本机项目目录".to_owned())?;
        let note = bridge_note(on);
        for name in ["CLAUDE.md", "AGENTS.md"] {
            write_project_note(&project.join(name), &note)?;
        }
        if on { add_t3_project(profile, &project, BRIDGE_PROJECT_TITLE, deadline); }
        Ok(())
    }

    fn t3_exe(profile: &Path) -> Option<PathBuf> {
        let home = profile.join(".t3");
        let shim = profile.join(".local").join("bin").join("t3.cmd");
        read_text(&shim).ok().and_then(|existing|
            shim_target(&existing, &home.join("runtime").join("versions").to_string_lossy())).map(PathBuf::from)
    }

    fn t3_project(profile: &Path, args: &[&str], project: &Path, deadline: Instant) -> Option<Output> {
        let Some(exe) = t3_exe(profile) else {
            hbb_common::log::info!("zhidie t3: T3 not installed, project {args:?} skipped");
            return None;
        };
        let mut cmd = Command::new(exe);
        cmd.arg("project").args(args).arg(project)
            .env("T3CODE_HOME", profile.join(".t3")).env("DO_NOT_TRACK", "1").env("T3CODE_TELEMETRY_ENABLED", "false")
            .env("T3CODE_OTEL_SDK_DISABLED", "true").env("NO_COLOR", "1");
        match run(cmd, deadline, true) {
            Ok(output) => Some(output),
            Err(error) => { hbb_common::log::warn!("zhidie t3: project {args:?}: {error}"); None }
        }
    }

    /// `t3 project remove` without --force: T3 keeps the project's threads.
    fn remove_t3_project(profile: &Path, project: &Path, deadline: Instant) {
        if let Some(output) = t3_project(profile, &["remove"], project, deadline) {
            if !output.status.success() { hbb_common::log::warn!("zhidie t3: t3 project remove failed"); }
        }
    }

    /// `t3 project add` goes through the running server (the UI updates at once) or writes
    /// directly when it is stopped. Without T3 installed, the folder is still there to add by hand.
    fn add_t3_project(profile: &Path, project: &Path, title: &str, deadline: Instant) {
        if let Some(output) = t3_project(profile, &["add", "--title", title], project, deadline) {
            if !output.status.success()
                && !project_add_exists(&String::from_utf8_lossy(&output.stdout), &String::from_utf8_lossy(&output.stderr)) {
                hbb_common::log::warn!("zhidie t3: t3 project add failed");
            }
        }
    }

    fn openssh(name: &str) -> Result<PathBuf> {
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let exe = root.join("System32").join("OpenSSH").join(format!("{name}.exe"));
        if exe.is_file() { Ok(exe) } else { Err("云电脑没有 OpenSSH 客户端（Windows 可选功能“OpenSSH 客户端”）".to_owned()) }
    }

    /// Writes `path` through a temporary file next to it, so a reader never sees half a file.
    fn replace_file(path: &Path, text: &str) -> Result<()> {
        let _pins = pin_directories(path.parent().ok_or_else(|| "配置路径无效".to_owned())?)?;
        if is_reparse(path) { return Err("配置文件无效".to_owned()); }
        let mut temp = path.as_os_str().to_owned();
        temp.push(".zhidie");
        let temp = PathBuf::from(temp);
        let written = fs::write(&temp, text.as_bytes()).and_then(|()| fs::rename(&temp, path));
        if written.is_err() { let _ = fs::remove_file(&temp); }
        written.map_err(|_| "无法写入配置文件".to_owned())
    }

    fn private_file_acl(file: &fs::File) -> Result<()> {
        use hbb_common::{anyhow::anyhow, ResultType};
        use std::os::windows::io::AsRawHandle;
        use windows::{core::{Owned, PCWSTR}, Win32::{
            Foundation::{HANDLE, HLOCAL},
            Security::{Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetSecurityInfo, SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT},
                GetSecurityDescriptorControl, GetSecurityDescriptorDacl, DACL_SECURITY_INFORMATION,
                PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED},
        }};
        let result = (|| -> ResultType<()> {
            let sid = crate::platform::windows::current_process_user_sid_string()?;
            let sddl: Vec<u16> = format!("D:P(A;;FA;;;{sid})(A;;FA;;;SY)").encode_utf16().chain(Some(0)).collect();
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
                    return Err(anyhow!("private DACL verification failed"));
                }
            }
            Ok(())
        })();
        result.map_err(|_| "无法设置或核验私有文件 ACL，已终止作业".to_owned())
    }

    fn restrict_private_key(path: &Path) -> Result<()> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        let _pins = pin_directories(path.parent().ok_or_else(|| "SSH 密钥路径无效".to_owned())?)?;
        let file = OpenOptions::new().access_mode(0x00020000 | 0x00040000).share_mode(3)
            .custom_flags(0x00200000).open(path).map_err(|_| "无法保护 SSH 私钥".to_owned())?;
        let metadata = file.metadata().map_err(|_| "无法检查 SSH 私钥".to_owned())?;
        if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 {
            return Err("SSH 私钥不是普通文件".to_owned());
        }
        private_file_acl(&file)
    }

    fn remove_ssh_project_files(project: &Path, note: Option<&str>) -> Result<bool> {
        {
            let _pins = pin_directories(project)?;
            for name in ["CLAUDE.md", "AGENTS.md"] {
                let path = project.join(name);
                let text = read_plain_config(&path)?;
                if note.is_some() && text.as_deref() == note {
                    fs::remove_file(&path).map_err(|_| "无法删除服务器项目说明".to_owned())?;
                }
            }
        }
        let _parents = pin_directories(project.parent().ok_or_else(|| "服务器项目路径无效".to_owned())?)?;
        match fs::read_dir(project) {
            Ok(mut entries) => match entries.next() {
                Some(Ok(_)) => return Ok(true),
                Some(Err(_)) => return Err("无法读取服务器项目目录".to_owned()),
                None => {}
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err("无法读取服务器项目目录".to_owned()),
        }
        fs::remove_dir(project).map_err(|_| "无法删除空的服务器项目目录".to_owned())?;
        Ok(false)
    }

    /// ssh-add-target / ssh-test / ssh-remove as the desktop user. Per server: an ed25519 key
    /// `~/.ssh/zhidie/<alias>`, its own known_hosts next to it, a `Host zd-<alias>` entry in our
    /// ssh_config block and a T3 project. The reply (public key, status, fingerprint) returns sealed.
    fn ssh(job: &Job, deadline: Instant) -> Result<serde_json::Value> {
        if crate::platform::is_root() { return Err("SSH 不允许以 SYSTEM 配置".to_owned()); }
        let deadline = deadline.min(Instant::now() + Duration::from_secs(120));
        let alias = job.ssh_alias.as_str();
        if !valid_ssh_alias(alias) { return Err("服务器参数无效".to_owned()); }
        let profile = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| "找不到用户目录".to_owned())?);
        let ssh_dir = profile.join(".ssh");
        let keys = ssh_dir.join("zhidie");
        let _key_parents = pin_directories(&keys)?;
        let registry = keys.join("targets.json");
        let mut targets: std::collections::BTreeMap<String, SshTarget> = match read_text(&registry)? {
            text if text.is_empty() => Default::default(),
            text => serde_json::from_str(&text).map_err(|_| "云电脑上的服务器列表已损坏".to_owned())?,
        };
        let key = keys.join(alias);
        let known_hosts = keys.join(format!("{alias}.known_hosts"));
        let project = profile.join(SSH_PROJECTS).join(alias);
        let _project_parents = pin_directories(&profile.join(SSH_PROJECTS))?;
        drop(pin_directories(&project)?);
        let public_key = || read_text(&keys.join(format!("{alias}.pub"))).map(|key| key.trim().to_owned());
        let save = |targets: &std::collections::BTreeMap<String, SshTarget>| -> Result<()> {
            fs::create_dir_all(&keys).map_err(|_| "无法创建 SSH 目录".to_owned())?;
            let _pins = pin_directories(&keys)?;
            replace_file(&registry, &serde_json::to_string_pretty(targets).map_err(|_| "无法保存服务器列表".to_owned())?)?;
            let config = ssh_dir.join("config");
            let old = read_text(&config)?;
            let new = ssh_config_with_targets(&old, targets)?;
            if new != old { replace_file(&config, &new)?; }
            Ok(())
        };
        let mut reply = serde_json::json!({"alias": alias});
        let step = match job.action.as_str() {
            "ssh-add-target" => {
                let target = job.ssh_target();
                let keygen = openssh("ssh-keygen")?;
                openssh("ssh")?;
                fs::create_dir_all(&keys).map_err(|_| "无法创建 SSH 目录".to_owned())?;
                let _pins = pin_directories(&keys)?;
                if !key.is_file() {
                    if keys.join(format!("{alias}.pub")).exists() {
                        return Err("服务器原有密钥需要人工确认".to_owned());
                    }
                    let mut cmd = Command::new(&keygen);
                    cmd.args(["-q", "-t", "ed25519", "-N", "", "-C", &format!("zhidie-{alias}"), "-f"]).arg(&key);
                    checked_run(cmd, deadline, true).map_err(|_| "无法生成 SSH 密钥".to_owned())?;
                }
                restrict_private_key(&key)?;
                targets.insert(alias.to_owned(), target.clone());
                save(&targets)?;
                fs::create_dir_all(&project).map_err(|_| "无法创建服务器项目目录".to_owned())?;
                let _project_pins = pin_directories(&project)?;
                let note = ssh_note(alias, &target);
                for name in ["CLAUDE.md", "AGENTS.md"] {
                    write_project_note(&project.join(name), &note)?;
                }
                add_t3_project(&profile, &project, &format!("服务器：{}", target.name), deadline);
                reply["pubkey"] = serde_json::json!(public_key()?);
                reply["status"] = serde_json::json!("untested");
                "已添加，请把公钥加到服务器上".to_owned()
            }
            "ssh-test" => {
                if !targets.contains_key(alias) { return Err("云电脑上没有这台服务器，请删除后重新添加".to_owned()); }
                let mut cmd = Command::new(openssh("ssh")?);
                cmd.args(["-o", "ConnectTimeout=10", &format!("zd-{alias}"), "echo", "ok"]);
                let output = run(cmd, deadline.min(Instant::now() + Duration::from_secs(40)), true)?;
                let (status, message) = if output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "ok" {
                    ("connected", "已连通")
                } else { ssh_failure(&String::from_utf8_lossy(&output.stderr)) };
                reply["status"] = serde_json::json!(status);
                reply["message"] = serde_json::json!(message);
                reply["pubkey"] = serde_json::json!(public_key()?);
                if known_hosts.is_file() {
                    let mut cmd = Command::new(openssh("ssh-keygen")?);
                    cmd.args(["-l", "-f"]).arg(&known_hosts);
                    if let Ok(output) = checked(cmd, deadline) {
                        reply["fingerprint"] = serde_json::json!(ssh_fingerprint(&String::from_utf8_lossy(&output.stdout)));
                    }
                }
                message.to_owned()
            }
            _ => {
                let managed_note = targets.remove(alias).map(|target| ssh_note(alias, &target));
                save(&targets)?;
                let _pins = pin_directories(&keys)?;
                for path in [key.clone(), keys.join(format!("{alias}.pub")), known_hosts.clone(), keys.join(format!("{alias}.known_hosts.old"))] {
                    match fs::remove_file(&path) {
                        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err("无法删除服务器密钥".to_owned()),
                        _ => {}
                    }
                }
                remove_t3_project(&profile, &project, deadline);
                let kept = remove_ssh_project_files(&project, managed_note.as_deref())?;
                reply["status"] = serde_json::json!("removed");
                if kept { "已删除，保留项目中的用户文件" } else { "已删除" }.to_owned()
            }
        };
        let bytes = base64::decode(&job.pk, base64::Variant::Original).map_err(|_| "任务公钥无效".to_owned())?;
        let pk = box_::PublicKey::from_slice(&bytes).ok_or_else(|| "任务公钥无效".to_owned())?;
        sodiumoxide::init().map_err(|_| "加密初始化失败".to_owned())?;
        let sealed = sealedbox::seal(reply.to_string().as_bytes(), &pk);
        Ok(serde_json::json!({"state": "done", "step": step, "version": "", "ip": job.ip, "port": job.port,
            "healthy": false, "sealed": base64::encode(sealed, base64::Variant::Original)}))
    }

    fn user_timeout(deadline_ms: u64, now_ms: u64) -> Result<Duration> {
        let left = Duration::from_millis(deadline_ms.saturating_sub(now_ms));
        if left.is_zero() { return Err("T3 Code 任务超时".to_owned()); }
        Ok(left.min(Duration::from_secs(810)))
    }

    fn privacy_wipe_user(job: &WipeJob) -> Vec<String> {
        let result = (|| -> Result<u32> {
            job.check()?;
            let child = crate::platform::run_as_user_process(&["--zhidie-t3", &job.user_argument("privacy-wipe")])
                .map_err(|_| "无法启动桌面用户清理".to_owned())?;
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                if let Some(code) = child.exit_code() {
                    return if Instant::now() >= deadline { Err("桌面用户清理超时".to_owned()) } else { Ok(code) };
                }
                // Do not release the wipe barrier while this user process could still delete keys.
                std::thread::sleep(Duration::from_millis(200));
            }
        })();
        match result {
            Ok(0) => Vec::new(),
            Ok(code) if code <= 3 => {
                let mut failures = Vec::new();
                if code & 1 != 0 { failures.push("Git 凭据清理失败".to_owned()); }
                if code & 2 != 0 { failures.push("API 密钥清理失败".to_owned()); }
                failures
            }
            _ => vec!["Git 凭据和 API 密钥的桌面用户清理未完成".to_owned()],
        }
    }

    fn local_state() -> &'static Mutex<serde_json::Value> {
        LOCAL_CLEANUP.get_or_init(|| Mutex::new(serde_json::json!({"state":"idle","action":"cleanup-scan","finished_ms":0,"items":[],"done":[]})))
    }

    pub(super) fn local_cleanup_result() -> String {
        let state = local_state().lock().unwrap();
        serde_json::json!({"state":state["state"],"action":state["action"],"finished_ms":state["finished_ms"],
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
            let body = serde_json::json!({"id":Config::get_id(),"token":Config::get_option("zhidie-device-token"),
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
        assert_eq!(open_cleanup_fence(&path, true).unwrap_err().raw_os_error(),
            Some(winapi::shared::winerror::ERROR_SHARING_VIOLATION as i32));
        drop(cleanup);

        let update = open_cleanup_fence(&path, true).unwrap();
        assert_eq!(open_cleanup_fence(&path, false).unwrap_err().raw_os_error(),
            Some(winapi::shared::winerror::ERROR_SHARING_VIOLATION as i32));
        let installer = update.try_clone().unwrap();
        drop(update);
        assert!(open_cleanup_fence(&path, false).is_err());
        drop(installer);
        assert!(open_cleanup_fence(&path, false).is_ok());
        fs::remove_file(path).unwrap();
    }

    pub(super) fn local_cleanup_start(keys: Option<Vec<String>>) -> String {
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
                let result = local_cleanup_request(&permit, &job, false)
                    .and_then(|()| cleanup_user(&profile, &selected, Some(&manifest), check));
                drop(cleanup_fence);
                if let Err(error) = local_cleanup_request(&permit, &job, true) {
                    hbb_common::log::warn!("zhidie: cleanup reservation release failed: {error}");
                }
                result
            } else {
                let result = cleanup_user(&profile, &selected, None, check);
                drop(cleanup_fence);
                result
            };
            let mut state = local_state().lock().unwrap();
            match result {
                Ok(value) => {
                    state["state"] = value["state"].clone();
                    state["items"] = value["items"].clone(); state["done"] = value["done"].clone();
                    state["cleanup_manifest"] = value["cleanup_manifest"].clone();
                }
                Err(error) => {
                    state["state"] = serde_json::json!("failed");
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

    fn cleanup_label(key: &str) -> &'static str {
        match key {
            "t3_data" => "T3 Code 项目和使用数据", "bridge" => "本机桥配置和令牌",
            "ssh_keys" => "SSH 私钥", "git_credentials" => "Git / GitHub 凭据",
            "api_keys" => "API 密钥环境变量", "t3_connect" => "T3 Code 官方登录（T3 Connect）", _ => "",
        }
    }

    fn t3_kept(home: &Path, path: &Path) -> bool {
        let Ok(relative) = path.strip_prefix(home) else { return true; };
        let settings = matches!(windows_path(&relative.to_string_lossy()).as_str(),
            r"userdata\client-settings.json" | r"userdata\client-settings.json.zhidie");
        let cloud = relative.parent() == Some(Path::new(r"userdata\secrets")) && relative.file_name().map_or(false, |n| {
            let n = n.to_string_lossy(); n.starts_with("cloud-") && n.ends_with(".bin")
        });
        let runtime = relative.components().next().map_or(false, |part| {
            part.as_os_str().to_string_lossy().eq_ignore_ascii_case("runtime")
        });
        runtime || relative == Path::new("service.env") || relative == Path::new(".zhidie-service-env.lock")
            || relative == Path::new(r"userdata\environment-id") || settings
            || cloud || connect_cleanup_paths(home).iter().any(|p| p == path) || t3_provider_credential(relative)
    }

    fn cleanup_files(profile: &Path, root: &Path, t3_data: bool) -> Result<Vec<crate::zhidie_cleanup::FileStamp>> {
        fn walk(profile: &Path, home: &Path, path: &Path, t3_data: bool, out: &mut Vec<crate::zhidie_cleanup::FileStamp>) -> Result<()> {
            if !inside_profile(profile, path) || path.components().count() > 64 { return Err("清理路径超出用户目录".to_owned()); }
            let _pins = pin_directories(path.parent().ok_or_else(|| "清理路径无效".to_owned())?)?;
            if t3_data && t3_kept(home, path) { return Ok(()); }
            let metadata = match fs::symlink_metadata(path) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(_) => return Err("无法读取清理项目".to_owned()),
            };
            if is_reparse(path) { return Ok(()); }
            if metadata.is_file() {
                out.push(crate::zhidie_cleanup::FileStamp::scan(path)
                    .map_err(|_| "无法核验清理文件内容".to_owned())?);
            }
            else if metadata.is_dir() {
                let _pins = pin_directories(path)?;
                for entry in fs::read_dir(path).map_err(|_| "无法读取清理目录".to_owned())? {
                    walk(profile, home, &entry.map_err(|_| "无法读取清理条目".to_owned())?.path(), t3_data, out)?;
                }
            }
            Ok(())
        }
        let mut out = Vec::new();
        walk(profile, root, root, t3_data, &mut out)?;
        Ok(out)
    }

    fn cleanup_t3_plan(profile: &Path, key: &str) -> crate::zhidie_cleanup::Plan {
        use crate::zhidie_cleanup::{Item, Plan};
        let result = match key {
            "t3_data" => cleanup_files(profile, &profile.join(".t3"), true),
            "bridge" => cleanup_files(profile, &profile.join(BRIDGE_PROJECT), false),
            _ => Err("此类别无法按清单逐项核对，请使用对应的专用功能".to_owned()),
        };
        let (files, skipped, note) = match result {
            Ok(files) => (files, false, if key == "bridge" { "仅清理项目文件；连接设置请在本机桥中管理".to_owned() } else { String::new() }),
            Err(reason) => (Vec::new(), true, reason),
        };
        let item = Item { key: key.to_owned(), label: cleanup_label(key).to_owned(), count: files.len() as u64,
            bytes: files.iter().map(|file| file.bytes).fold(0u64, u64::saturating_add), skipped, note };
        Plan { item, files }
    }

    fn run_t3_plan(profile: &Path, plan: &crate::zhidie_cleanup::Plan, check: impl Fn() -> Result<()>) -> Result<crate::zhidie_cleanup::Done> {
        let root = match plan.item.key.as_str() {
            "t3_data" => profile.join(".t3"),
            "bridge" => profile.join(BRIDGE_PROJECT),
            _ => return Err("清理类别无法逐项核对".to_owned()),
        };
        crate::zhidie_cleanup::remove_files(plan, &check, |_| Ok(None), |file| {
            if !file.path.starts_with(&root) || file.path == root || plan.item.key == "t3_data" && t3_kept(&root, &file.path) {
                return Ok(false);
            }
            crate::zhidie_cleanup::remove_file(profile, file, &check, |_| Ok(true))
        })
    }

    fn cleanup_user(profile: &Path, keys: &[String], manifest: Option<&serde_json::Value>,
        check: impl Fn() -> Result<()>) -> Result<serde_json::Value> {
        use crate::zhidie_cleanup::{self, Plan};
        if !cleanup_keys(keys, true) { return Err("清理类别无效，请分项选择".to_owned()); }
        check()?;
        let _pins = pin_directories(profile)?;
        let mut ctx = zhidie_cleanup::ctx_for_current_user()?;
        if windows_path(&ctx.profile.to_string_lossy()) != windows_path(&profile.to_string_lossy()) {
            return Err("当前用户与扫描用户不符".to_owned());
        }
        ctx.protected.extend([profile.join(BRIDGE_PROJECT), profile.join(SSH_PROJECTS)]);
        if let Some(manifest) = manifest {
            let plans: Vec<Plan> = serde_json::from_value(manifest.clone())
                .map_err(|_| "缺少本次扫描的文件清单，请重新扫描".to_owned())?;
            let selected = keys.iter().map(|key| plans.iter().find(|plan| &plan.item.key == key && !plan.item.skipped)
                .ok_or_else(|| "清理类别不在本次扫描清单中".to_owned())).collect::<Result<Vec<_>>>()?;
            let mut done = Vec::new();
            for plan in selected {
                check()?;
                done.push(if PERSONAL_KEYS.contains(&plan.item.key.as_str()) {
                    zhidie_cleanup::run(&ctx, plan, &check)?
                } else {
                    run_t3_plan(profile, plan, &check)?
                });
            }
            for item in &mut done { item.note = item.note.chars().take(80).collect(); }
            let failed = done.iter().any(|v| v.failed > 0 || v.note.contains("请先关闭浏览器"));
            return Ok(serde_json::json!({"state":if failed {"failed"} else {"done"},"items":[],"done":done}));
        }
        let mut plans = Vec::new();
        for key in keys {
            check()?;
            if PERSONAL_KEYS.contains(&key.as_str()) {
                plans.extend(zhidie_cleanup::scan(&ctx, std::slice::from_ref(key))?);
            } else {
                plans.push(cleanup_t3_plan(profile, key));
            }
        }
        for plan in &mut plans { plan.item.note = plan.item.note.chars().take(80).collect(); }
        let manifest = serde_json::to_value(&plans).map_err(|_| "无法保存本次扫描清单".to_owned())?;
        if manifest.to_string().len() > MAX_CLEANUP_SNAPSHOT { return Err("扫描清单过大，请手动分批清理".to_owned()); }
        Ok(serde_json::json!({"state":"done","items":plans.iter().map(|p| &p.item).collect::<Vec<_>>(),
            "done":[],"cleanup_manifest":manifest}))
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
        files: Vec<crate::zhidie_cleanup::FileStamp> }

    fn privacy_ssh(profile: &Path, clear: bool, check: impl Fn() -> Result<()>) -> Result<PrivacySsh> {
        privacy_ssh_inner(profile, clear, false, check)
    }

    fn privacy_ssh_inner(profile: &Path, clear: bool, snapshot: bool, check: impl Fn() -> Result<()>) -> Result<PrivacySsh> {
        use std::os::windows::{fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle};
        use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{FileDispositionInfo,
            GetFinalPathNameByHandleW, SetFileInformationByHandle, FILE_DISPOSITION_INFO, GETFINALPATHNAMEBYHANDLE_FLAGS}};
        fn walk(profile: &Path, directory: &Path, clear: bool, snapshot: bool,
            candidates: &mut Vec<(fs::File, bool, Option<crate::zhidie_cleanup::FileStamp>)>, visited: &mut usize) -> Result<()> {
            if !inside_profile(profile, directory) || directory.components().count() > 64 { return Err("SSH 路径超出用户目录或过深".to_owned()); }
            let _pins = pin_directories(directory)?;
            let entries = match fs::read_dir(directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(privacy_io("无法扫描 SSH 目录", error)),
            };
            for entry in entries {
                *visited += 1;
                if *visited > 4096 { return Err("SSH 目录条目过多，请人工检查".to_owned()); }
                let path = entry.map_err(|error| privacy_io("无法检查 SSH 文件", error))?.path();
                let metadata = fs::symlink_metadata(&path).map_err(|error| privacy_io("无法检查 SSH 文件", error))?;
                if metadata.file_attributes() & 0x400 != 0 { return Err("SSH 目录含重解析点，已拒绝操作".to_owned()); }
                if metadata.is_dir() { walk(profile, &path, clear, snapshot, candidates, visited)?; continue; }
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
                    || windows_path(&String::from_utf16_lossy(&actual[..size])) != windows_path(&path.to_string_lossy()) {
                    return Err("SSH 文件实际路径不符，已拒绝操作".to_owned());
                }
                let mut header = [0u8; 80];
                let size = file.read(&mut header).map_err(|error| privacy_io("无法检查 SSH 文件头", error))?;
                let private = privacy_private_header(&header[..size]);
                let other = !header[..size].starts_with(b"-----BEGIN OPENSSH PRIVATE KEY-----")
                    && !header[..size].starts_with(b"---- BEGIN SSH2 ENCRYPTED PRIVATE KEY ----");
                utils::memzero(&mut header);
                if !private { continue; }
                let stamp = if snapshot {
                    Some(crate::zhidie_cleanup::FileStamp::from_file(path, &mut file)
                        .map_err(|error| privacy_io("无法核验 SSH 文件内容", error))?)
                } else { None };
                candidates.push((file, other, stamp));
            }
            Ok(())
        }
        let mut candidates = Vec::new();
        walk(profile, &profile.join(".ssh"), clear, snapshot, &mut candidates, &mut 0)?;
        let mut result = PrivacySsh { count: candidates.len(), other: candidates.iter().filter(|(_, other, _)| *other).count(),
            ..Default::default() };
        if clear {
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
        else { result.files = candidates.into_iter().filter_map(|(_, _, stamp)| stamp).collect(); }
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

    fn privacy_wipe_environment(profile: &Path, check: impl Fn() -> Result<()>) -> Result<()> {
        use winreg::{enums::{HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_QUERY_VALUE, KEY_SET_VALUE}, RegKey};
        let profiles = privacy_registry_key(&RegKey::predef(HKEY_LOCAL_MACHINE), r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList",
            KEY_QUERY_VALUE | winreg::enums::KEY_ENUMERATE_SUB_KEYS)
            .map_err(|error| privacy_io("无法检查用户环境变量所属用户", error))?;
        for sid in profiles.enum_keys() {
            let sid = sid.map_err(|error| privacy_io("无法枚举用户目录", error))?;
            let entry = privacy_registry_key(&profiles, &sid, KEY_QUERY_VALUE).map_err(|error| privacy_io("无法打开用户目录项", error))?;
            let path: String = entry.get_value("ProfileImagePath").map_err(|error| privacy_io("无法读取用户目录", error))?;
            if windows_path(&path) != windows_path(&profile.to_string_lossy()) { continue; }
            let hive = privacy_registry_key(&RegKey::predef(HKEY_USERS), &sid, KEY_QUERY_VALUE)
                .map_err(|error| privacy_io("用户注册表未加载，无法清除 API 密钥", error))?;
            let environment = match privacy_registry_key(&hive, "Environment", KEY_QUERY_VALUE | KEY_SET_VALUE) {
                Ok(environment) => environment,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(privacy_io("无法打开用户环境变量", error)),
            };
            privacy_env_registry(&environment, true, false, check)?;
            return Ok(());
        }
        Err("无法确认用户环境变量所属用户".to_owned())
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

    fn privacy_bridge(profile: &Path, clear: bool, check: impl Fn() -> Result<()>) -> Result<bool> {
        if clear {
            check()?;
            let path = std::ffi::OsStr::new("");
            let claude = bridge_claude(profile, path, None).map_err(|reason|
                privacy_io(&reason, std::io::Error::last_os_error()));
            check()?;
            let codex = bridge_codex(profile, path, None).map_err(|reason|
                privacy_io(&reason, std::io::Error::last_os_error()));
            let errors: Vec<_> = [claude, codex].into_iter().filter_map(std::result::Result::err).collect();
            if !errors.is_empty() { return Err(errors.join("；")); }
            return Ok(false);
        }
        let home = codex_home(profile, true)?;
        let _pins = pin_directories(&home)?;
        let _profile_pins = pin_directories(profile)?;
        let mut claude = read_plain_config(&profile.join(".claude.json"))?.unwrap_or_default();
        let mut codex = read_plain_config(&home.join("config.toml"))?.unwrap_or_default();
        let mut cleaned_codex = codex_without_bridge(&codex);
        let present = (!claude.is_empty() && serde_json::from_str::<serde_json::Value>(&claude)
            .map_err(|_| "Claude 配置无法解析".to_owned())?["mcpServers"].get("zhidie-local").is_some()) || cleaned_codex != codex;
        erase(&mut claude); erase(&mut codex); erase(&mut cleaned_codex);
        Ok(present)
    }

    fn privacy_run(profile: &Path, keys: &[String], check: impl Fn() -> Result<()>) -> serde_json::Value {
        let clear = !keys.is_empty();
        let mut items = Vec::new();
        let mut removed = Vec::new();
        let mut failed = Vec::new();
        for (key, label) in [("ssh_keys", "SSH 私钥"), ("git_credentials", "Git / GitHub 凭据"),
            ("bridge", "本机桥令牌"), ("api_keys", "API 密钥（环境变量）")] {
            if clear && !keys.iter().any(|k| k == key) { continue; }
            if clear && key == "ssh_keys" {
                match check().and_then(|()| privacy_ssh(profile, true, &check)) {
                    Ok(result) => {
                        items.push(serde_json::json!({"key":key,"label":label,"present":!result.failures.is_empty(),
                            "detail":format!("实际删除 {} 个私钥", result.removed)}));
                        if result.removed > 0 { removed.push(key); }
                        if !result.failures.is_empty() {
                            failed.push(serde_json::json!({"key":key,"message":format!("已删除 {} 个私钥；{}", result.removed, result.failures.join("；"))}));
                        }
                    }
                    Err(message) => {
                        items.push(serde_json::json!({"key":key,"label":label,"present":false,"detail":"检查或清除失败"}));
                        failed.push(serde_json::json!({"key":key,"message":message}));
                    }
                }
                continue;
            }
            let result: Result<(bool, String)> = check().and_then(|()| match key {
                "ssh_keys" => privacy_ssh(profile, false, &check).map(|result| (result.count > 0, if result.other > 0 {
                    format!("{} 个私钥（其中 {} 个其他私钥）", result.count, result.other)
                } else { format!("{} 个私钥", result.count) })),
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
        if guarded_action(&job.action) {
            privacy_check(job)?;
            let session = job.privacy_session.ok_or_else(|| "任务缺少桌面会话".to_owned())?;
            privacy_user_profile(Some((&job.privacy_sid, session)))?;
        }
        if CLEANUP_ACTIONS.contains(&job.action.as_str()) {
            if !valid(job) { return Err("清理任务无效".to_owned()); }
            let profile = privacy_user_profile(Some((&job.privacy_sid, job.privacy_session.ok_or_else(|| "任务缺少桌面会话".to_owned())?)))?;
            return cleanup_user(&profile, &job.keys,
                (job.action == "cleanup-run").then_some(&job.cleanup_manifest), || privacy_check(job));
        }
        if PRIVACY_ACTIONS.contains(&job.action.as_str()) {
            if !valid(job) { return Err("密钥任务无效".to_owned()); }
            privacy_check(job)?;
            let session = job.privacy_session.ok_or_else(|| "密钥任务缺少桌面会话".to_owned())?;
            let profile = privacy_user_profile(Some((&job.privacy_sid, session)))?;
            let reply = privacy_checked_reply(privacy_run(&profile, if job.action == "privacy-clear" { &job.keys } else { &[] }, || privacy_check(job)))?;
            sodiumoxide::init().map_err(|_| "加密初始化失败".to_owned())?;
            let bytes = base64::decode(&job.pk, base64::Variant::Original).map_err(|_| "任务公钥无效".to_owned())?;
            let key = box_::PublicKey::from_slice(&bytes).ok_or_else(|| "任务公钥无效".to_owned())?;
            let mut plaintext = serde_json::to_vec(&reply).map_err(|_| "无法加密密钥结果".to_owned())?;
            let sealed = sealedbox::seal(&plaintext, &key);
            utils::memzero(&mut plaintext);
            let mut result = serde_json::json!({"state":"done","step":"密钥操作完成",
                "sealed":base64::encode(sealed, base64::Variant::Original)});
            if job.action == "privacy-scan" {
                result["scanned_keys"] = serde_json::json!(reply["items"].as_array().into_iter().flatten()
                    .filter(|item| item["present"] == true)
                    .filter_map(|item| item["key"].as_str()).collect::<Vec<_>>());
            }
            return Ok(result);
        }
        if !valid(job) || !tailnet_ip(&job.ip) || job.port != 3773 { return Err("T3 Code 任务无效".to_owned()); }
        let deadline = Instant::now() + user_timeout(job.user_deadline_ms,
            unsafe { windows::Win32::System::SystemInformation::GetTickCount64() })?;
        if BRIDGE_ACTIONS.contains(&job.action.as_str()) { return bridge(job, deadline); }
        if SSH_ACTIONS.contains(&job.action.as_str()) { return ssh(job, deadline); }
        let home = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| "找不到用户目录".to_owned())?).join(".t3");
        let retired = connect_retired()?;
        if job.action != "connect-status" { require_connect_owner(&home, &job.action, retired)?; }
        if job.action == "pair" { connect_pair_allowed(&job.action, connect_active()?)?; }
        let shim = home.parent().ok_or_else(|| "用户目录无效".to_owned())?.join(".local").join("bin").join("t3.cmd");
        let existing = read_text(&shim)?;
        let exe = (if job.action == "install" { Some(install(job, &home, &shim, deadline)?) }
            else { shim_target(&existing, &home.join("runtime").join("versions").to_string_lossy()).map(PathBuf::from) })
            .or_else(|| {
                let exe = home.join("runtime").join("versions").join(&job.version).join("t3.exe");
                (job.action == "uninstall" && !shim.exists() && exe.is_file()).then_some(exe)
            });
        let Some(exe) = exe else {
            if job.action == "connect-off" && !connect_has_state(&home) {
                return connect_sealed(job, connect_info_value("off", "未开启过 T3 Connect，无需断开"));
            }
            if job.action == "connect-status" {
                return connect_sealed(job, connect_info_value("unknown", "未找到受管的 T3 Code，无法查询手机连接状态"));
            }
            if job.action == "status" || job.action == "uninstall" {
                if shim.exists() { return Err("已有其他 t3.cmd，无法操作".to_owned()); }
                if job.action == "uninstall" { remove_launcher(&home, &shim)?; }
                return Ok(serde_json::json!({"state": "done", "version": "", "healthy": false, "ip": job.ip, "port": 3773}));
            }
            return Err("请先安装 T3 Code".to_owned());
        };
        let _listener_lock = service_env_lock(&home)?;
        if CONNECT_ACTIONS.contains(&job.action.as_str()) {
            return match job.action.as_str() {
                "connect-on" => connect_enable_user(job, &exe, &home, deadline),
                "connect-off" => {
                    if retired && !connect_active()? { connect_off_retired_user(job, &exe, &home, deadline)?; }
                    else { connect_disconnect_user(&exe, &home, &job.ip)?; }
                    connect_sealed(job, connect_info_value("off", "已解绑设备并退出 T3 Connect，恢复仅局域网监听"))
                }
                "connect-status" if retired && !connect_active()? && connect_has_state(&home) =>
                    connect_sealed(job, connect_info_value("disabled", "上一租约的手机连接已停用，请退出并解绑")),
                _ => connect_sealed(job, connect_status_user(&exe, &home, deadline)),
            };
        }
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
            if connect_active()? {
                result["step"] = serde_json::json!(CONNECT_PAIR_PAUSED);
                return Ok(result);
            }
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
        if name == "address-refresh" {
            match refresh_address_user() {
                Ok(true) => std::process::exit(0),
                Ok(false) => std::process::exit(2),
                Err(error) => {
                    hbb_common::log::trace!("zhidie t3 address: {error}");
                    std::process::exit(1);
                }
            }
        }
        if !cleanup_name(name) {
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
                    let job: Result<Job> = read_plain_config(&directory.join(name)).and_then(|text| text.ok_or_else(|| "任务不存在".to_owned())).and_then(|text|
                        serde_json::from_str(&text).map_err(|_| "T3 Code 任务无效".to_owned()));
                    match job.and_then(|job| if job.job != name { Err("T3 Code 任务无效".to_owned()) }
                        else if job.action == "connect-on" {
                            let mut result = user_job(&job).unwrap_or_else(|error| serde_json::json!({"state": "failed", "msg": error}));
                            result["connect_finished"] = serde_json::json!(true);
                            Ok(result)
                        } else { user_job(&job) }) {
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

        #[test]
        fn zhidie_privacy_changed_generation_does_not_delete() {
            let profile = std::env::temp_dir().join(format!("zhidie-privacy-lease-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(profile.join(".ssh")).unwrap();
            let key = profile.join(".ssh/key");
            fs::write(&key, "-----BEGIN PRIVATE KEY-----\nKEEP").unwrap();
            let keys = PRIVACY_KEYS.map(str::to_owned);
            let reply = privacy_run(&profile, &keys, || Err("租约代次已改变".to_owned()));
            assert!(key.is_file());
            assert!(reply["removed"].as_array().unwrap().is_empty());
            assert_eq!(reply["failed"].as_array().unwrap().len(), 4);
            assert_eq!(reply["items"].as_array().unwrap().len(), 4);
            let result = privacy_ssh(&profile, true, || Err("租约代次已改变".to_owned())).unwrap();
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
            let reply = privacy_run(&profile, &[], || Ok(()));
            assert_eq!(reply["items"][0]["present"], true);
            assert_eq!(reply["items"][0]["detail"], "2 个私钥（其中 1 个其他私钥）");
            let json = reply.to_string();
            assert!(!json.contains(secret));
            assert!(!json.contains(login));
            assert_eq!(reply["items"].as_array().unwrap().iter().map(|item| item["key"].as_str().unwrap()).collect::<Vec<_>>(), PRIVACY_KEYS);
            assert_eq!(privacy_ssh(&profile, true, || Ok(())).unwrap().removed, 2);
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
            assert!(privacy_ssh(&profile, true, || Ok(())).is_err());
            assert_eq!(fs::read_to_string(outside.join("key")).unwrap(), "-----BEGIN PRIVATE KEY-----\nKEEP");
            fs::remove_dir(profile.join(".ssh")).unwrap();
            fs::create_dir(profile.join(".ssh")).unwrap();
            let checked_first = profile.join(".ssh").join("a-key");
            fs::write(&checked_first, "-----BEGIN OPENSSH PRIVATE KEY-----\nKEEP").unwrap();
            assert!(Command::new("cmd.exe").args(["/c", "mklink", "/J"]).arg(profile.join(".ssh").join("z-link"))
                .arg(&outside).creation_flags(NO_WINDOW).output().unwrap().status.success());
            assert!(privacy_ssh(&profile, true, || Ok(())).is_err());
            assert!(checked_first.is_file());
            fs::remove_dir(profile.join(".ssh").join("z-link")).unwrap();
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn zhidie_t3_codex_home_wipe_and_bridge_off() {
            struct RestoreEnv(Option<std::ffi::OsString>);
            impl Drop for RestoreEnv {
                fn drop(&mut self) {
                    match self.0.take() {
                        Some(value) => std::env::set_var("CODEX_HOME", value),
                        None => std::env::remove_var("CODEX_HOME"),
                    }
                }
            }
            let _restore = RestoreEnv(std::env::var_os("CODEX_HOME"));
            let root = std::env::temp_dir().join(format!("zhidie-codex-home-{}", uuid::Uuid::new_v4()));
            let profile = root.join("user");
            let home = profile.join("custom-codex");
            fs::create_dir_all(profile.join(".codex")).unwrap();
            fs::create_dir_all(&home).unwrap();
            std::env::set_var("CODEX_HOME", &home);
            let config = "model = \"keep\"\n[mcp_servers.zhidie_local]\nurl = \"http://100.88.1.2:3774/mcp\"\n";
            fs::write(home.join("config.toml"), config).unwrap();
            fs::write(profile.join(".codex").join("config.toml"), "default unchanged").unwrap();
            bridge_codex(&profile, std::ffi::OsStr::new(""), None).unwrap();
            assert_eq!(fs::read_to_string(home.join("config.toml")).unwrap(), "model = \"keep\"\n");
            fs::write(home.join("config.toml"), config).unwrap();
            fs::create_dir_all(profile.join(BRIDGE_PROJECT)).unwrap();
            fs::write(profile.join(BRIDGE_PROJECT).join(".codex-home"), home.to_string_lossy().as_bytes()).unwrap();
            std::env::set_var("CODEX_HOME", root.join("system-codex"));
            wipe_agent_configs(&profile, || Ok(())).unwrap();
            assert_eq!(fs::read_to_string(home.join("config.toml")).unwrap(), "model = \"keep\"\n");
            assert_eq!(fs::read_to_string(profile.join(".codex").join("config.toml")).unwrap(), "default unchanged");
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn zhidie_t3_selected_cleanup_keeps_client_settings() {
            let profile = std::env::temp_dir().join(format!("zhidie-cleanup-{}", uuid::Uuid::new_v4()));
            let userdata = profile.join(".t3").join("userdata");
            fs::create_dir_all(&userdata).unwrap();
            let settings = userdata.join("Client-Settings.json");
            let pending_settings = userdata.join("client-settings.json.zhidie");
            let sessions = userdata.join("statev2.sqlite");
            fs::write(&settings, br#"{"language":"zh"}"#).unwrap();
            fs::write(&pending_settings, b"pending settings").unwrap();
            fs::write(&sessions, b"session").unwrap();
            let plan = cleanup_t3_plan(&profile, "t3_data");
            assert_eq!((plan.item.count, plan.item.bytes), (1, 7));
            run_t3_plan(&profile, &plan, || Ok(())).unwrap();
            assert_eq!(fs::read(&settings).unwrap(), br#"{"language":"zh"}"#);
            assert!(pending_settings.is_file());
            assert!(!sessions.exists());
            fs::remove_dir_all(profile).unwrap();
        }

        #[test]
        fn zhidie_t3_forged_cleanup_snapshot_keeps_runtime() {
            let profile = std::env::temp_dir().join(format!("zhidie-cleanup-{}", uuid::Uuid::new_v4()));
            let runtime = profile.join(".t3").join("Runtime").join("versions");
            fs::create_dir_all(&runtime).unwrap();
            let executable = runtime.join("t3.exe");
            fs::write(&executable, b"fixture").unwrap();
            let mut plan = cleanup_t3_plan(&profile, "t3_data");
            assert_eq!(plan.item.count, 0);
            plan.files.push(crate::zhidie_cleanup::FileStamp::scan(&executable).unwrap());
            run_t3_plan(&profile, &plan, || Ok(())).unwrap();
            assert!(executable.is_file());
            fs::remove_dir_all(profile).unwrap();
        }

        #[test]
        fn zhidie_t3_retired_connect_allows_unlink_with_existing_login() {
            let home = std::env::temp_dir().join(format!("zhidie-retired-connect-{}", uuid::Uuid::new_v4()));
            let secrets = home.join("userdata").join("secrets");
            fs::create_dir_all(&secrets).unwrap();
            fs::write(secrets.join("cloud-cli-oauth-token.bin"), b"test fixture").unwrap();
            assert!(require_connect_owner(&home, "connect-off", true).is_ok());
            for action in ["connect-on", "pair", "install", "address-refresh"] {
                assert!(require_connect_owner(&home, action, true).is_err());
            }
            fs::remove_dir_all(home).unwrap();
        }

        #[test]
        fn zhidie_t3_full_wipe_keeps_provider_credentials() {
            let root = std::env::temp_dir().join(format!("zhidie-t3-connect-{}", uuid::Uuid::new_v4()));
            let profile = root.join("user");
            let home = profile.join(".t3");
            let connect = home.join("userdata").join("secrets").join("cloud-cli-oauth-token.bin");
            let clerk = home.join("userdata").join("clerk").join("clerk-tokens.json");
            let credentials = ["userdata/secrets/provider-auth-test.bin", "userdata/secrets/provider-config-test.bin",
                "userdata/secrets/provider-env-test.bin", "userdata/secrets/source-control-test.bin",
                "userdata/providers/antigravity/test/antigravity-acp/acp_token.json",
                "userdata/providers/codex/test/shadow/auth.json", "userdata/provider-auth/test/cursor.json"];
            let deleted = ["userdata/secrets/server-signing-key.bin", "userdata/secrets/mcp-oauth-signing-key.bin",
                "userdata/secrets/guest-share-signing-key.bin", "userdata/secrets/peer-link-test.bin",
                "userdata/statev2.sqlite", "userdata/environment-id", "runtime/versions/0.1.13/t3.exe", "userdata/logs/server.trace.ndjson",
                "userdata/providers/antigravity/test/antigravity-acp/conversations/test.db",
                "userdata/secrets/unknown.bin", "unknown/data"];
            for path in credentials.iter().chain(deleted.iter()).map(|p| home.join(p)).chain([connect.clone(), clerk.clone()]) {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, b"test fixture").unwrap();
            }
            let external = root.join("outside");
            fs::create_dir(&external).unwrap();
            fs::write(external.join("keep"), b"outside profile").unwrap();
            let link = home.join("outside-link");
            assert!(Command::new("cmd.exe").args(["/c", "mklink", "/J"]).arg(&link).arg(&external)
                .creation_flags(NO_WINDOW).stdout(Stdio::null()).status().unwrap().success());
            wipe_t3_data(&profile, false, || Ok(())).unwrap();
            assert!(!connect.exists() && !clerk.exists());
            assert!(credentials.iter().all(|path| home.join(path).is_file()));
            assert!(deleted.iter().all(|path| !home.join(path).exists()));
            assert!(link.exists() && external.join("keep").is_file());
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn zhidie_staff_cleanup_refuses_a_switched_user_before_deleting() {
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
        fn zhidie_t3_confirmed_wipe_preserves_connect_by_default() {
            let job: WipeJob = serde_json::from_value(serde_json::json!({"job":"wipe-1","privacy_lease":"a".repeat(32),"keys":["t3_data"]})).unwrap();
            assert!(!job.keys.iter().any(|key| key == "t3_connect"));
            let root = std::env::temp_dir().join(format!("zhidie-wipe-confirm-{}", uuid::Uuid::new_v4()));
            let profile = root.join("user");
            let home = profile.join(".t3");
            let kept = ["userdata/secrets/cloud-cli-oauth-token.bin", "userdata/secrets/cloud-extra.bin",
                "userdata/clerk/clerk-tokens.json", "userdata/environment-id", "runtime/versions/0.1.13/t3.exe"];
            for path in kept.iter().map(|p| home.join(p)).chain([home.join("userdata/statev2.sqlite")]) {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, b"test fixture").unwrap();
            }
            let env = merge_connect_env("", "100.88.1.2", 3773, true);
            fs::write(home.join("service.env"), &env).unwrap();
            wipe_t3_data(&profile, !job.keys.iter().any(|key| key == "t3_connect"), || Ok(())).unwrap();
            assert!(kept.iter().all(|p| fs::read(home.join(p)).unwrap() == b"test fixture"));
            assert_eq!(fs::read_to_string(home.join("service.env")).unwrap(), env);
            assert!(!home.join("userdata/statev2.sqlite").exists());
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn zhidie_t3_wipe_changed_generation_does_not_delete() {
            let root = std::env::temp_dir().join(format!("zhidie-wipe-lease-{}", uuid::Uuid::new_v4()));
            let profile = root.join("user");
            let home = profile.join(".t3");
            fs::create_dir_all(&home).unwrap();
            let file = home.join("state");
            fs::write(&file, b"new tenant").unwrap();
            assert!(wipe_t3_data(&profile, false, || Err("租约代次已改变".to_owned())).is_err());
            assert_eq!(fs::read(&file).unwrap(), b"new tenant");
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn zhidie_t3_wipe_retries_unconfirmed_connect() {
            let root = std::env::temp_dir().join(format!("zhidie-t3-retry-{}", uuid::Uuid::new_v4()));
            let profile = root.join("user");
            let home = profile.join(".t3");
            let markers = root.join("system");
            fs::create_dir_all(&markers).unwrap();
            let marker = connect_wipe_marker(&markers, &profile);
            let state = home.join("userdata/secrets/cloud-cli-oauth-token.bin");
            let other_state = home.join("userdata/secrets/cloud-extra-state.bin");
            let identity = home.join("userdata/environment-id");
            let runtime = home.join("runtime/versions/0.1.13/t3.exe");
            for path in [&state, &other_state, &identity, &runtime] {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, b"test fixture").unwrap();
            }
            let env = home.join("service.env");
            let lan_env = merge_connect_env("", "100.88.1.2", 3773, false);
            fs::write(&env, &lan_env).unwrap();
            for _ in 0..2 {
                let connect = wipe_profile_connect(&profile, &marker, || Err("T3 Connect 解绑未确认".to_owned()), || Ok(()));
                let cleanup = wipe_t3_data(&profile, connect_wipe_pending(&marker).unwrap(), || Ok(()));
                assert_eq!(wipe_result(connect, cleanup, Vec::new())["state"], "failed");
                assert!(state.is_file() && other_state.is_file() && identity.is_file() && runtime.is_file() && marker.is_file());
                assert_eq!(fs::read_to_string(&env).unwrap(), lan_env);
                assert!(check_connect_wipe_markers(&markers).is_err());
            }
            // A marker alone still requires the disconnect callback and cannot become done.
            fs::remove_file(&state).unwrap();
            fs::remove_file(&other_state).unwrap();
            assert!(wipe_profile_connect(&profile, &marker, || Err("仍未确认解绑".to_owned()), || Ok(())).is_err());
            assert!(marker.is_file());
            fs::write(&state, b"test fixture").unwrap();
            fs::write(&other_state, b"test fixture").unwrap();
            let connect = wipe_profile_connect(&profile, &marker, || Ok(()), || Ok(()));
            let cleanup = wipe_t3_data(&profile, connect_wipe_pending(&marker).unwrap(), || Ok(()));
            assert_eq!(wipe_result(connect.and_then(|()| check_connect_wipe_markers(&markers)), cleanup, Vec::new())["state"], "done");
            assert!(!state.exists() && !other_state.exists() && !identity.exists() && !runtime.exists() && !marker.exists() && !env.exists());
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn zhidie_t3_codex_write_rejects_unsafe_home_and_switches_after_cleanup() {
            use std::os::windows::fs::OpenOptionsExt;
            let root = std::env::temp_dir().join(format!("zhidie-codex-switch-{}", uuid::Uuid::new_v4()));
            let profile = root.join("user");
            let outside = root.join("outside");
            fs::create_dir_all(profile.join(BRIDGE_PROJECT)).unwrap();
            fs::create_dir_all(&outside).unwrap();
            let target = Some(("http://100.88.1.2:3774/mcp", "test-token"));
            assert!(bridge_codex_home(&profile, &outside, target).is_err());
            let link = profile.join("junction");
            assert!(Command::new("cmd.exe").args(["/c", "mklink", "/J"]).arg(&link).arg(&outside)
                .creation_flags(NO_WINDOW).stdout(Stdio::null()).status().unwrap().success());
            assert!(bridge_codex_home(&profile, &link.join("codex"), target).is_err());
            assert!(!outside.join("config.toml").exists() && !outside.join("codex").exists());
            fs::remove_dir(&link).unwrap();
            let old_home = profile.join("old-codex");
            let new_home = profile.join("new-codex");
            fs::create_dir(&old_home).unwrap();
            let config = old_home.join("config.toml");
            let original = "model = \"keep\"\n[mcp_servers.zhidie_local]\nurl = \"http://100.88.1.2:3774/mcp\"\n";
            fs::write(&config, original).unwrap();
            let record = profile.join(BRIDGE_PROJECT).join(".codex-home");
            let old_record = old_home.to_string_lossy().to_string();
            fs::write(&record, &old_record).unwrap();
            let locked = OpenOptions::new().read(true).share_mode(1).open(&config).unwrap();
            assert!(bridge_codex_home(&profile, &new_home, target).is_err());
            assert_eq!(fs::read_to_string(&record).unwrap(), old_record);
            assert_eq!(fs::read_to_string(&config).unwrap(), original);
            assert!(!new_home.exists());
            drop(locked);
            let locked = OpenOptions::new().read(true).share_mode(1).open(&record).unwrap();
            assert!(bridge_codex_home(&profile, &new_home, target).is_err());
            assert_eq!(fs::read_to_string(&config).unwrap(), original);
            assert_eq!(fs::read_to_string(&record).unwrap(), old_record);
            assert!(!new_home.exists());
            drop(locked);
            assert!(bridge_codex_home(&profile, &new_home, target).is_err());
            assert_eq!(fs::read_to_string(&config).unwrap(), original);
            bridge_codex_home(&profile, &old_home, None).unwrap();
            fs::remove_file(&record).unwrap();
            bridge_codex_home(&profile, &new_home, target).unwrap();
            assert_eq!(fs::read_to_string(&record).unwrap(), new_home.to_string_lossy());
            assert!(fs::read_to_string(new_home.join("config.toml")).unwrap().contains("test-token"));
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn ssh_remove_keeps_user_files_and_rejects_reparse_parents() {
            let root = std::env::temp_dir().join(format!("zhidie-ssh-remove-{}", uuid::Uuid::new_v4()));
            let project = root.join("servers").join("example");
            fs::create_dir_all(&project).unwrap();
            fs::write(project.join("CLAUDE.md"), "managed note").unwrap();
            fs::write(project.join("AGENTS.md"), "user edited note").unwrap();
            fs::write(project.join("data.txt"), "user data").unwrap();
            assert!(remove_ssh_project_files(&project, Some("managed note")).unwrap());
            assert!(!project.join("CLAUDE.md").exists());
            assert_eq!(fs::read_to_string(project.join("AGENTS.md")).unwrap(), "user edited note");
            assert_eq!(fs::read_to_string(project.join("data.txt")).unwrap(), "user data");
            let link = root.join("link");
            let status = Command::new("cmd.exe").args(["/c", "mklink", "/J"]).arg(&link).arg(root.join("servers"))
                .creation_flags(NO_WINDOW).stdout(Stdio::null()).status().unwrap();
            assert!(status.success());
            assert!(remove_ssh_project_files(&link.join("example"), Some("managed note")).is_err());
            assert!(clean_plain_config(&link.join("example").join("AGENTS.md"), |_| Ok("bad".to_owned())).is_err());
            assert_eq!(fs::read_to_string(project.join("AGENTS.md")).unwrap(), "user edited note");
            fs::remove_dir(&link).unwrap();
            fs::remove_file(project.join("AGENTS.md")).unwrap();
            fs::remove_file(project.join("data.txt")).unwrap();
            assert!(!remove_ssh_project_files(&project, Some("managed note")).unwrap());
            assert!(!project.exists());
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn ssh_private_key_removes_explicit_foreign_grants() {
            let root = std::env::temp_dir().join(format!("zhidie-ssh-acl-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&root).unwrap();
            let key = root.join("key");
            fs::write(&key, "private").unwrap();
            let acl = Command::new("icacls.exe").arg(&key).args(["/grant", "*S-1-1-0:R"])
                .creation_flags(NO_WINDOW).stdout(Stdio::null()).status().unwrap();
            assert!(acl.success());
            restrict_private_key(&key).unwrap();
            let output = Command::new("icacls.exe").arg(&key).args(["/findsid", "*S-1-1-0"])
                .creation_flags(NO_WINDOW).output().unwrap();
            assert!(output.status.success());
            assert!(!String::from_utf8_lossy(&output.stdout).contains(key.file_name().unwrap().to_str().unwrap()));
            assert_eq!(fs::read_to_string(&key).unwrap(), "private");
            fs::remove_dir_all(root).unwrap();
        }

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

    #[test]
    fn zhidie_privacy_keys_and_shared_git_filter() {
        for key in PRIVACY_KEYS { assert!(privacy_keys(&[key.to_owned()])); }
        for keys in [vec![], vec!["all".into()], vec!["all".into(), "bridge".into()], vec!["bridge".into(), "bridge".into()],
            vec!["claude_login".into()], vec!["codex_login".into()], vec!["browser".into()]] {
            assert!(!privacy_keys(&keys));
        }
        let targets = ["git:https://example.test", "gh:github.com", "MicrosoftAccount:user", "google:login", "xgit:secret"];
        assert_eq!(targets.into_iter().filter(|target| privacy_git_target(target)).collect::<Vec<_>>(),
            ["git:https://example.test", "gh:github.com"]);
        assert!(privacy_private_header(b"-----BEGIN RSA PRIVATE KEY-----\nFAKE"));
        assert!(!privacy_private_header(b"ssh-rsa PUBLIC"));
    }

    #[test]
    fn zhidie_bridge_lease_owner_and_offline_deadline() {
        assert!(bridge_lease_expired("a", "a", 200, 100, Some(false)));
        assert!(!bridge_lease_expired("a", "a", 200, 100, None));
        assert!(bridge_lease_expired("a", "a", 200, 200, None));
        assert!(bridge_lease_expired("a", "a", 0, 100, Some(true)));
    }

    #[test]
    fn zhidie_bridge_lease_account_change_revokes_all() {
        for account in ["b", ""] {
            let peers = [("peer1", "a", 200), ("peer2", "a", 300)];
            assert!(peers.iter().all(|(_, old, end)| bridge_lease_expired(old, account, *end, 100, None)));
        }
    }

    #[test]
    fn zhidie_t3_connect_wipe_reports_disconnect_failure() {
        let result = wipe_result(Err("T3 Connect 断开确认失败".to_owned()), Ok(()), Vec::new());
        assert_eq!(result["state"], "failed");
        assert_eq!(result["failures"][0], "T3 Connect 断开确认失败");
        assert!(result["msg"].as_str().unwrap().contains("T3 Connect"));
        assert!(connect_disconnected(r#"{"desired":false,"authenticated":false,"linked":false}"#).unwrap());
        assert!(!connect_disconnected(r#"{"desired":false,"authenticated":true,"linked":false}"#).unwrap());
    }

    #[test]
    fn zhidie_privacy_wipe_any_key_failure_is_failed() {
        for key in ["SSH 私钥", "API 密钥", "Git 凭据"] {
            let reason = format!("{key}清理失败");
            let result = wipe_result(Ok(()), Ok(()), vec![reason.clone()]);
            assert_eq!(result["state"], "failed");
            assert_eq!(result["failures"][0], reason);
        }
    }

    #[test]
    fn zhidie_privacy_result_rejects_extra_fields() {
        let reply = serde_json::json!({"items":[],"removed":[],"failed":[]});
        assert_eq!(privacy_checked_reply(reply.clone()).unwrap(), reply);
        let mut extra = reply.clone();
        extra["contents"] = serde_json::json!("MUST_NOT_RETURN");
        assert!(privacy_checked_reply(extra).is_err());
        let mut extra = reply;
        extra["items"] = serde_json::json!([{"key":"ssh_keys","label":"SSH 私钥","present":true,"detail":"1 个私钥","contents":"MUST_NOT_RETURN"}]);
        assert!(privacy_checked_reply(extra).is_err());
    }

    #[test]
    fn zhidie_bridge_lease_recheck_denials_and_24h_cache() {
        let valid = serde_json::json!({"owner":true,"lease_end_ms":200_000_000u64});
        for status in [401, 403] {
            assert_eq!(bridge_lease_response(Some(status), Some(&valid)), Err(false));
        }
        assert_eq!(bridge_lease_response(Some(200), Some(&serde_json::json!({"owner":false,"lease_end_ms":0}))), Ok((false, 0)));
        for value in [serde_json::json!({"owner":"true","lease_end_ms":1}), serde_json::json!({"owner":true}), serde_json::json!([])] {
            assert_eq!(bridge_lease_response(Some(200), Some(&value)), Err(false));
        }
        assert_eq!(bridge_lease_response(Some(200), None), Err(false));
        for status in [None, Some(500), Some(503)] {
            assert_eq!(bridge_lease_response(status, None), Err(true));
        }
        let until = bridge_offline_until(200_000_000, 1_000);
        assert_eq!(until, 86_401_000);
        assert!(!bridge_lease_expired("a", "a", until, until - 1, None));
        assert!(bridge_lease_expired("a", "a", until, until, None));
        assert_eq!(bridge_offline_until(10_000, 1_000), 10_000);
        assert_eq!(bridge_offline_until(200_000_000, 0), 0);
    }

    #[test]
    fn zhidie_privacy_codex_keeps_quoted_dotted_servers() {
        let other = "[mcp_servers.\"zhidie_local.x\"]\nurl = \"keep\"\n[mcp_servers.'zhidie_local.x'.env]\nA = \"keep\"\n";
        let ours = "[mcp_servers.\"zhidie_local\"]\nurl = \"remove\"\n[mcp_servers.zhidie_local.env]\nA = \"remove\"\n";
        assert_eq!(codex_without_bridge(&format!("{other}{ours}")), other);
        assert_eq!(codex_without_bridge(&format!("{ours}{other}")), other);
        let parsed: hbb_common::toml::Value = hbb_common::toml::from_str(&codex_without_bridge(&format!("{other}{ours}"))).unwrap();
        assert!(parsed["mcp_servers"].get("zhidie_local").is_none());
        assert_eq!(parsed["mcp_servers"]["zhidie_local.x"]["url"].as_str(), Some("keep"));
    }

    #[cfg(windows)]
    #[test]
    fn zhidie_t3_codex_home_cleanup_stays_in_profile() {
        use std::path::Path;
        let profile = Path::new(r"C:\Users\kh2");
        for inside in [r"C:\Users\kh2\.codex", r"c:\users\KH2\work\codex", r"\\?\C:\Users\kh2\.codex"] {
            assert!(host::inside_profile(profile, Path::new(inside)), "{inside}");
        }
        for outside in [r"C:\Users\kh1\.codex", r"C:\Users\kh2", r"C:\Users\kh2x\.codex", r"C:\Windows\System32",
            r"C:\Users\kh2\..\kh1\.codex", r"D:\Users\kh2\.codex"] {
            assert!(!host::inside_profile(profile, Path::new(outside)), "{outside}");
        }
    }
    #[test]
    fn zhidie_t3_desktop_env_preserves_user_values() {
        assert_eq!(desktop_env_default(None, "false"), "false");
        assert_eq!(desktop_env_default(Some("true"), "false"), "true");
        assert_eq!(desktop_env_default(Some(""), "true"), "");
    }

    #[test]
    fn zhidie_t3_connect_actions() {
        for action in CONNECT_ACTIONS { assert!(valid_action(action)); assert!(!clears_link(action)); }
        for action in ["connect", "connect-login", "connect-publish", "connect-on --publish"] { assert!(!valid_action(action)); }
    }

    #[test]
    fn zhidie_t3_connect_service_env_and_loopback() {
        let off = merge_service_env("OTHER=keep\nT3CODE_HOST=0.0.0.0\nDO_NOT_TRACK=0\n", "100.88.1.2", 3773);
        let on = merge_connect_env(&off, "100.88.1.2", 3773, true);
        assert!(on.lines().any(|line| line == "T3CODE_HOST=127.0.0.1"));
        assert!(on.lines().any(|line| line == "ZHIDIE_T3_CONNECT=1"));
        let refreshed = merge_service_env(&on, "100.88.2.3", 3773);
        assert!(refreshed.lines().any(|line| line == "T3CODE_HOST=127.0.0.1"));
        assert!(refreshed.lines().any(|line| line == "ZHIDIE_T3_LAN_HOST=100.88.2.3"));
        assert_eq!(merge_connect_env(&on, "100.88.1.2", 3773, false), off);
        let lan = connect_lan_host(&refreshed, "100.88.3.4", "100.88.1.2").unwrap();
        let wiped = merge_connect_env(&refreshed, lan, 3773, false);
        assert!(wiped.lines().any(|line| line == "T3CODE_HOST=100.88.3.4"));
        assert!(!wiped.contains("ZHIDIE_T3_CONNECT="));
        assert_eq!(connect_lan_host(&refreshed, "", "100.88.1.2").unwrap(), "100.88.2.3");
        for env in [&on, &off] {
            for line in ["DO_NOT_TRACK=1", "T3CODE_TELEMETRY_ENABLED=false", "T3CODE_OTEL_SDK_DISABLED=true"] {
                assert!(env.lines().any(|value| value == line));
            }
        }
        assert!(legacy_connect_cleanup_script().contains("portproxy delete"));
        assert!(!legacy_connect_cleanup_script().contains("portproxy add"));
        assert!(connect_listener_script("127.0.0.1").is_ok());
    }

    #[test]
    fn zhidie_addr_service_host_restarts_and_reports() {
        let old = merge_service_env("OTHER=keep\n", "100.88.0.7", 3773);
        let (updated, restart) = address_refresh_env(&old, "100.88.0.1", false, true);
        assert!(updated.lines().any(|line| line == "T3CODE_HOST=100.88.0.1"));
        assert!(updated.contains("OTHER=keep") && !updated.contains("100.88.0.7"));
        assert!(restart);
        assert!(!address_refresh_env(&old, "100.88.0.1", false, false).1);
        assert!(!address_refresh_env(&updated, "100.88.0.1", false, true).1);
        assert_eq!(address_report("100.88.0.1"), serde_json::json!({"job":"address","ip":"100.88.0.1"}));
    }

    #[test]
    fn zhidie_addr_connect_preserves_loopback_and_restores_latest_lan() {
        let old = merge_connect_env("", "100.88.0.7", 3773, true);
        let (updated, restart) = address_refresh_env(&old, "100.88.0.1", true, true);
        assert!(!restart);
        assert!(updated.lines().any(|line| line == "T3CODE_HOST=127.0.0.1"));
        let lan = connect_lan_host(&updated, "", "100.88.0.7").unwrap();
        assert_eq!(lan, "100.88.0.1");
        let off = merge_connect_env(&updated, lan, 3773, false);
        assert!(off.lines().any(|line| line == "T3CODE_HOST=100.88.0.1"));
        assert!(address_refresh_env(&merge_service_env("", "100.88.0.7", 3773), "100.88.0.1", true, true)
            .0.lines().any(|line| line == "T3CODE_HOST=127.0.0.1"));
    }

    #[test]
    fn zhidie_addr_t3_firewall_tracks_customer() {
        let old = address_firewall_args(&serde_json::json!(["100.88.0.7"])).unwrap();
        let new = address_firewall_args(&serde_json::json!(["100.88.0.1"])).unwrap();
        assert!(old[3].contains("-RemoteAddress @('100.88.0.7')"));
        assert!(new[3].contains("Set-NetFirewallRule -RemoteAddress @('100.88.0.1')"));
        assert!(!new[3].contains("100.88.0.7") && !new[3].contains("100.88.0.0/16"));
        assert!(!new[3].contains("Remove-NetFirewallRule") && !new[3].contains("New-NetFirewallRule"));
        for missing in [serde_json::Value::Null, serde_json::json!([]), serde_json::json!(["100.88.0.0/16"])] {
            assert!(address_firewall_args(&missing).is_none());
        }
    }

    #[test]
    fn zhidie_addr_t3_firewall_rebinds_stale_interface() {
        let peers = serde_json::json!(["100.88.0.1"]);
        let mut current = serde_json::json!({"exists":true,"adapter":true,"aliases":["ZhidieLAN"],"remote":peers});
        assert!(address_firewall_repair_args(&peers, &current, false).unwrap().is_none());
        for aliases in [serde_json::json!(["14918723521478656"]), serde_json::json!([14918723521478656u64]),
            serde_json::json!(["OldLAN"]), serde_json::json!([])] {
            current["aliases"] = aliases;
            let args = address_firewall_repair_args(&peers, &current, false).unwrap().unwrap();
            assert!(args[3].contains("Remove-NetFirewallRule -Name 'ZhidieT3'"));
            assert!(args[3].contains("New-NetFirewallRule -Name 'ZhidieT3'"));
            assert!(args[3].contains("-InterfaceAlias 'ZhidieLAN' -RemoteAddress @('100.88.0.1')"));
            assert!(!args[3].contains("100.88.0.0/16") && !args[3].contains("-InterfaceAlias Any"));
        }
        assert!(address_firewall_repair_args(&serde_json::Value::Null, &current, false).unwrap().is_some());
        current["aliases"] = serde_json::json!(["ZhidieLAN"]);
        current["adapter"] = serde_json::json!(false);
        assert!(address_firewall_repair_args(&peers, &current, false).unwrap().is_some());
        current["remote"] = serde_json::json!(["100.88.0.0/16"]);
        assert!(address_firewall_repair_args(&serde_json::Value::Null, &current, false).is_err());
    }

    #[test]
    fn zhidie_addr_connect_does_not_reopen_t3_firewall() {
        let mut current = serde_json::json!({"exists":true,"adapter":true,"aliases":["14918723521478656"]});
        let peers = serde_json::json!(["100.88.0.1"]);
        let args = address_firewall_repair_args(&peers, &current, true).unwrap().unwrap();
        assert!(args[3].contains("Remove-NetFirewallRule"));
        assert!(!args[3].contains("New-NetFirewallRule"));
        current["exists"] = serde_json::json!(false);
        assert!(address_firewall_repair_args(&peers, &current, true).unwrap().is_none());
    }

    #[test]
    fn zhidie_addr_pair_links_use_current_t3_ip() {
        let link = PairLink { url: "http://100.88.0.7:3773/pair#token=keep".to_owned(),
            app: "t3code://pair?url=http%3A%2F%2F100.88.0.7%3A3773%2Fpair%23token%3Dkeep&token=unchanged".to_owned(),
            expires: "2099-12-31T23:59:59Z".to_owned() };
        let new = link_at_address(&link, "100.88.0.1").unwrap();
        assert_eq!(new.url, "http://100.88.0.1:3773/pair#token=keep");
        let app = parse_pair_url(&new.app).unwrap();
        assert_eq!(app.query_pairs().find(|(key, _)| key == "url").unwrap().1, new.url);
        assert_eq!(app.query_pairs().find(|(key, _)| key == "token").unwrap().1, "unchanged");
        assert_eq!(new.expires, link.expires);
        assert!(link_at_address(&link, "").is_err());
    }

    #[test]
    fn zhidie_t3_connect_prompt() {
        // formatDeviceAuthorizationPrompt in the bundled 0.1.13 CLI.
        let output = "T3 Connect\nSign in to T3 Connect. Open on any device:\n  https://clerk.t3.codes/oauth/device/verify?user_code=TEST-CODE\nCode: TEST-CODE\nWaiting for approval. Expires in 15 min. Ctrl+C cancels.\n";
        let info = parse_connect_prompt(output).unwrap();
        assert_eq!(info.state, "pending");
        assert_eq!(info.code, "TEST-CODE");
        assert_eq!(info.login_url, "https://clerk.t3.codes/oauth/device/verify?user_code=TEST-CODE");
        assert_eq!(parse_connect_prompt(&output.replace("TEST-CODE", "test-code")).unwrap().code, "test-code");
        for text in [output.replace("https:", "http:"), output.replace("TEST-CODE\nWaiting", "TEST-CODE bad\nWaiting"),
            output.split("Waiting for approval").next().unwrap().to_owned()] {
            assert!(parse_connect_prompt(&text).is_err());
        }
    }

    #[test]
    fn zhidie_t3_connect_status() {
        let mut status = serde_json::json!({"desired": false, "authenticated": false, "linked": false,
            "revoked": false, "linkMode": "managed", "reachability": null, "cloudUserId": "never-display-internal-id"});
        assert_eq!(parse_connect_status(&status.to_string()).state, "off");
        for (authenticated, linked) in [(true, false), (false, true), (true, true)] {
            status["authenticated"] = serde_json::json!(authenticated);
            status["linked"] = serde_json::json!(linked);
            let info = parse_connect_status(&status.to_string());
            assert_eq!(info.state, "disabled");
            assert!(info.login_url.is_empty() && info.code.is_empty());
        }
        status["authenticated"] = serde_json::json!(false);
        status["linked"] = serde_json::json!(false);
        status["desired"] = serde_json::json!(true);
        assert_eq!(parse_connect_status(&status.to_string()).state, "pending");
        status["authenticated"] = serde_json::json!(true);
        status["linked"] = serde_json::json!(true);
        assert_eq!(parse_connect_status(&status.to_string()).state, "unknown");
        status["reachability"] = serde_json::json!({"status": "reachable"});
        let info = parse_connect_status(&status.to_string());
        assert_eq!(info.state, "on");
        assert!(info.account.is_empty());
        assert!(info.login_url.is_empty() && info.code.is_empty());
        status["revoked"] = serde_json::json!(true);
        assert_eq!(parse_connect_status(&status.to_string()).state, "error");
        for text in ["{}", "unavailable", r#"{"connect":{"enabled":true}}"#] {
            assert_eq!(parse_connect_status(text).state, "unknown");
        }
    }

    #[test]
    fn zhidie_t3_connect_wipe_paths() {
        let home = std::path::Path::new("profile").join(".t3");
        let paths = connect_cleanup_paths(&home);
        assert_eq!(paths.len(), 14);
        assert!(paths.contains(&home.join("userdata").join("clerk")));
        assert!(paths.contains(&home.join("userdata").join("secrets").join("cloud-cli-oauth-token.bin")));
        assert!(paths.iter().all(|path| path.starts_with(home.join("userdata"))));
        assert!(!paths.contains(&home.join("userdata").join("secrets")));
        for name in ["codex", "claude", "providers", "statev2.sqlite", "settings.json"] {
            assert!(paths.iter().all(|path| !path.components().any(|part| part.as_os_str() == std::ffi::OsStr::new(name))));
        }
    }

    #[test]
    fn zhidie_t3_connect_rejects_lan_pairing() {
        let output = "Pairing URL: http://127.0.0.1:3773/pair#token=test-only\nApp link: t3code://pair?url=test\nToken: ignored\nExpires: 2099-12-31T23:59:59.000Z\n";
        assert!(parse_pair_output(output).is_err());
        assert_eq!(connect_pair_allowed("pair", true).unwrap_err(), CONNECT_PAIR_PAUSED);
        assert!(connect_pair_allowed("pair", false).is_ok());
        assert!(connect_pair_allowed("status", true).is_ok());
    }

    #[test]
    fn zhidie_t3_connect_info_serialization() {
        for state in ["unknown", "off", "disabled", "on", "error"] {
            let mut info = connect_info_value(state, "test");
            info.connect_active = true;
            let value = serde_json::to_value(&info).unwrap();
            assert_eq!(value["connect_active"], true);
            assert!(value.get("login_url").is_none() && value.get("code").is_none());
        }
        let info = parse_connect_prompt("Sign in to T3 Connect. Open on any device:\nhttps://example.test/login\nCode: TEST-CODE\nWaiting for approval. Expires in 15 min.\n").unwrap();
        let value = serde_json::to_value(&info).unwrap();
        assert_eq!(value["login_url"], "https://example.test/login");
        assert_eq!(value["code"], "TEST-CODE");
        assert_eq!(value["connect_active"], false);
    }

    #[test]
    fn ssh_jobs_are_valid_and_keep_pairing_links() {
        for action in ACTIONS.into_iter().chain(BRIDGE_ACTIONS).chain(SSH_ACTIONS) {
            assert!(valid_action(action));
            assert_eq!(clears_link(action), matches!(action, "install" | "uninstall" | "pair"));
        }
        assert!(!valid_action("ssh-unknown"));
    }

    #[test]
    fn claude_bridge_insert_replace_remove_preserves_other_keys() {
        let original = serde_json::json!({"projects": {"C:/work": {"trusted": true}}, "theme": "dark",
            "mcpServers": {"other": {"command": "keep", "args": ["x"]}}});
        let inserted = claude_with_bridge(&original.to_string(), Some(("http://100.88.0.5:3774/mcp", "one"))).unwrap();
        let value: serde_json::Value = serde_json::from_str(&inserted).unwrap();
        assert_eq!(value["mcpServers"]["zhidie-local"], serde_json::json!({"type": "http",
            "url": "http://100.88.0.5:3774/mcp", "headers": {"Authorization": "Bearer one"}}));
        let replaced = claude_with_bridge(&inserted, Some(("http://100.88.0.6:3774/mcp", "two"))).unwrap();
        let value: serde_json::Value = serde_json::from_str(&replaced).unwrap();
        assert_eq!(value["mcpServers"]["zhidie-local"]["headers"]["Authorization"], "Bearer two");
        assert_eq!(value["mcpServers"]["zhidie-local"]["url"], "http://100.88.0.6:3774/mcp");
        let removed: serde_json::Value = serde_json::from_str(&claude_with_bridge(&replaced, None).unwrap()).unwrap();
        assert_eq!(removed, original);
        let empty: serde_json::Value = serde_json::from_str(&claude_with_bridge("{}", Some(("url", "token"))).unwrap()).unwrap();
        assert_eq!(empty["mcpServers"]["zhidie-local"]["type"], "http");
        assert_eq!(claude_with_bridge("{\n\"theme\":\"dark\"\n}", None).unwrap(), "{\n\"theme\":\"dark\"\n}");
        for bad in ["{broken", "", "[]", r#"{"mcpServers":false}"#] {
            assert!(claude_with_bridge(bad, Some(("url", "token"))).is_err());
            assert!(claude_with_bridge(bad, None).is_err());
        }
    }

    /// Everything that ends up in ssh_config, a path, a command line or a T3 title is validated;
    /// our block sits on top, ends with `Host *`, and removing it gives the user's file back.
    #[test]
    fn zhidie_ssh_targets_reject_injection_and_keep_the_users_config() {
        use std::collections::BTreeMap;
        let ok = SshTarget { name: "测试服务器".into(), host: "example.com".into(), port: 22, user: "root".into() };
        assert!(valid_ssh_target("example-com", &ok));
        let long_alias = "a".repeat(33);
        for bad in ["", "-x", "a b", "a\nb", "A", "a_b", long_alias.as_str()] { assert!(!valid_ssh_alias(bad), "{bad:?}"); }
        for bad in ["-oProxyCommand=x", "a b", "a\nb", "a;b", "a$(x)", "", "a..b", "-a.com", "a-.com", "a/b"] {
            assert!(!valid_ssh_host(bad), "{bad:?}");
        }
        assert!(valid_ssh_host("10.0.0.5") && valid_ssh_host("::1") && valid_ssh_host("srv-1.example.com"));
        for bad in ["-root", "ro ot", "root\n", "a;b", "", "a@b"] { assert!(!valid_ssh_user(bad), "{bad:?}"); }
        let long_name = "名".repeat(41);
        for bad in ["a b", "x\ny", "-n", "a;b", "$(x)", "`x`", "a|b", "", long_name.as_str()] {
            assert!(!valid_ssh_name(bad), "{bad:?}");
        }
        assert!(!valid_ssh_target("example-com", &SshTarget { port: 0, ..ok.clone() }));

        let mut targets = BTreeMap::new();
        targets.insert("example-com".to_owned(), ok.clone());
        let user = "ServerAliveInterval 60\nHost *\n    User admin\n";
        let config = ssh_config_with_targets(user, &targets).unwrap();
        assert!(config.starts_with(SSH_BEGIN));
        assert!(config.contains("Host zd-example-com\n    HostName example.com\n    Port 22\n    User root\n\
            \x20   IdentityFile ~/.ssh/zhidie/example-com\n    IdentitiesOnly yes\n\
            \x20   UserKnownHostsFile ~/.ssh/zhidie/example-com.known_hosts\n    BatchMode yes\n"));
        assert!(config.contains(&format!("Host *\n{SSH_END}\n\nServerAliveInterval 60")));
        assert!(config.ends_with(user));
        assert_eq!(ssh_config_with_targets(&config, &targets).unwrap(), config);
        assert_eq!(ssh_config_with_targets(&config, &BTreeMap::new()).unwrap(), user);
        assert_eq!(ssh_config_with_targets("", &BTreeMap::new()).unwrap(), "");
        assert!(ssh_config_with_targets(&format!("{SSH_BEGIN}\nHost x\n"), &targets).is_err());
        targets.insert("bad".into(), SshTarget { host: "a b".into(), ..ok.clone() });
        assert!(ssh_config_with_targets(user, &targets).is_err());

        assert_eq!(ssh_failure("root@x: Permission denied (publickey).").0, "auth_refused");
        assert_eq!(ssh_failure("ssh: connect to host x port 22: Connection timed out").0, "timeout");
        assert_eq!(ssh_failure("ssh: Could not resolve hostname x: No such host is known.").0, "unreachable");
        assert_eq!(ssh_failure("ssh: connect to host x port 22: Connection refused").0, "unreachable");
        assert_eq!(ssh_failure("@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@").0, "host_key_changed");
        assert_eq!(ssh_failure("kex_exchange_identification: read: Connection reset").0, "failed");
        assert_eq!(ssh_fingerprint("256 SHA256:abc example.com (ED25519)\n"), "SHA256:abc (ED25519)");
        assert_eq!(ssh_fingerprint(""), "");
        assert_eq!(ssh_alias_for("Example.COM", |alias| alias == "example-com"), "example-com-2");
        assert_eq!(ssh_alias_for("::1", |_| false), "1");
        assert_eq!(ssh_alias_for("---", |_| false), "server");
        assert!(valid_ssh_alias(&ssh_alias_for(&"a".repeat(60), |_| false)));
        assert!(ssh_note("example-com", &ok).contains("ssh zd-example-com"));
    }

    /// The Codex table is replaced, never duplicated, and removing it gives the user's config back.
    #[test]
    fn zhidie_bridge_codex_config_round_trips_and_keeps_the_users_settings() {
        let user = "model = \"gpt-5\"\n\n[mcp_servers.other]\ncommand = \"x\"\n";
        let on = codex_with_bridge(user, Some(("http://100.88.0.5:3774/mcp", "tok_en-1"))).unwrap();
        assert!(on.starts_with(user));
        let parsed: hbb_common::toml::Value = hbb_common::toml::from_str(&on).unwrap();
        assert_eq!(parsed["mcp_servers"]["zhidie_local"]["url"].as_str(), Some("http://100.88.0.5:3774/mcp"));
        assert_eq!(parsed["mcp_servers"]["zhidie_local"]["http_headers"]["Authorization"].as_str(), Some("Bearer tok_en-1"));
        assert_eq!(parsed["mcp_servers"]["other"]["command"].as_str(), Some("x"));
        let mut again = on.clone();
        for round in 0..3 {
            again = codex_with_bridge(&again, Some(("http://100.88.0.6:3774/mcp", "t2"))).unwrap();
            assert_eq!(again.matches("[mcp_servers.zhidie_local]").count(), 1, "round {round}");
            assert_eq!(again.matches(BRIDGE_MARKER).count(), 1);
        }
        assert_eq!(again.len(), codex_with_bridge(&on, Some(("http://100.88.0.6:3774/mcp", "t2"))).unwrap().len());
        assert_eq!(codex_with_bridge(&again, None).unwrap().trim_end(), user.trim_end());
        assert_eq!(codex_with_bridge("", None).unwrap(), "");
        // Quoted and sub-table forms are ours too; anything else defining it is left alone and refused.
        assert_eq!(codex_without_bridge("[mcp_servers.\"zhidie_local\"]\nurl = \"a\"\n[mcp_servers.zhidie_local.env]\nA = \"b\"\n[x]\ny = 1\n"),
            "[x]\ny = 1\n");
        assert!(codex_with_bridge("mcp_servers = { zhidie_local = { url = \"a\" } }\n", None).is_err());
        assert!(codex_with_bridge("[broken\n", Some(("http://100.88.0.5:3774/mcp", "t"))).is_err());
        assert!(bridge_note(true).contains("zhidie-local") && bridge_note(false).contains("已关闭"));
        assert!(project_add_exists("", "Error: An active project already exists for 'C:\\Users\\a\\zhidie-local'."));
        assert!(!project_add_exists("Added project p1 (本机（经知迭）) at C:\\x.", ""));
    }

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
            assert_eq!(firewall_args(true, &peers), firewall_args(false, &serde_json::Value::Null));
        }
        assert!(!firewall_args(false, &serde_json::Value::Null)[3].contains("New-NetFirewallRule"));
    }
}
