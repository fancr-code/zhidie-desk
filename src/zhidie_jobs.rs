//! Platform jobs for SSH and confirmed cleanup. The existing wire endpoints stay compatible.
use hbb_common::{
    config::{Config, LocalConfig},
    sodiumoxide::{self, base64, crypto::{box_, sealedbox}, utils},
};
use std::{collections::HashMap, sync::{Mutex, OnceLock}, time::{Duration, Instant}};

const CLEANUP_ACTIONS: [&str; 4] = ["cleanup-scan", "cleanup-run", "cleanup-open", "cleanup-one"];
const MANUAL_KEYS: [&str; 17] = ["workbench", "workbench_cmd", "claude", "claude_json", "codex",
    "edge_login", "chrome_login", "cloud_logs", "gemini", "agents", "antigravity", "antigravity_data",
    "firefox_login", "wechat", "wechat_new", "qq", "wxwork"];
const CLEANUP_KEYS: [&str; 15] = ["desktop", "documents", "downloads", "pictures", "videos", "music", "recycle", "temp", "recent", "clipboard", "browser_edge", "browser_chrome", "t3_data", "bridge", "ssh_keys"];
const PERSONAL_KEYS: [&str; 12] = ["desktop", "documents", "downloads", "pictures", "videos", "music", "recycle", "temp", "recent", "clipboard", "browser_edge", "browser_chrome"];
const PRIVACY_ACTIONS: [&str; 3] = ["privacy-scan", "privacy-clear", "privacy-ssh-clear"];
const PRIVACY_KEYS: [&str; 4] = ["ssh_keys", "git_credentials", "bridge", "api_keys"];
#[cfg(windows)]
const PRIVACY_ENV: [&str; 4] = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY"];
const NETWORK_ERROR: &str = "连接平台失败，请稍后重试";
pub(crate) type Result<T> = std::result::Result<T, String>;

#[cfg(windows)]
fn win32_detail(reason: &str, code: Option<i32>) -> String {
    match code {
        Some(code) => format!("{reason}，Win32 错误码 {code}"),
        None => reason.to_owned(),
    }
}

#[cfg(windows)]
fn log_command_failure(endpoint: &str, task: &str, step: &str, detail: &str) {
    if matches!(task, "privacy-permit" | "host-update") {
        hbb_common::throttled_log!(Duration::from_secs(60), warn,
            "zhidie jobs: endpoint={endpoint} task={task} step={step} failure={detail}");
    } else {
        hbb_common::log::warn!("zhidie jobs: endpoint={endpoint} task={task} step={step} failure={detail}");
    }
}
static CONTROLLERS: OnceLock<Mutex<HashMap<String, Controller>>> = OnceLock::new();
static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Default)]
struct Controller {
    account: String,
    run: u64,
    action: String,
    state: String,
    error: String,
    privacy: serde_json::Value,
    privacy_finished_ms: u64,
}

fn erase(value: &mut String) {
    let mut bytes = std::mem::take(value).into_bytes();
    utils::memzero(&mut bytes);
}

fn controllers() -> &'static Mutex<HashMap<String, Controller>> {
    CONTROLLERS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn account_of(token: &str) -> String {
    use sha2::{Digest, Sha256};
    if token.is_empty() { return String::new(); }
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

pub(crate) fn account_key() -> String {
    account_of(&LocalConfig::get_option("access_token"))
}

/// The entry for `id` if it belongs to the logged-in account; an entry of another (or no)
/// account is dropped.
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

pub(crate) fn endpoint(path: &str) -> Result<url::Url> {
    let api = crate::get_api_server(Config::get_option("api-server"), Config::get_option("custom-rendezvous-server"));
    if !valid_url(&api) { return Err("此功能仅支持知迭平台 HTTPS 服务".to_owned()); }
    let mut url = url::Url::parse(&api).map_err(|_| NETWORK_ERROR.to_owned())?;
    url.set_path(&format!("/zhidie/{path}"));
    Ok(url)
}

fn post(client: &reqwest::blocking::Client, path: &str, body: &serde_json::Value,
        token: Option<&str>, timeout: Duration) -> Result<serde_json::Value> {
    let mut request = client.post(endpoint(path)?).timeout(timeout).json(body);
    if let Some(token) = token { request = request.bearer_auth(token); }
    let (code, bytes) = crate::zhidie_api::send_with(request, |_| Ok(()),
        |r| Ok((r.status(), r.bytes()?))).map_err(|_| NETWORK_ERROR.to_owned())?;
    let body: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| "平台响应无效".to_owned())?;
    if !code.is_success() {
        return Err(body["error"].as_str().unwrap_or("平台拒绝了请求").to_owned());
    }
    Ok(body)
}

pub(crate) fn lan_server_post(path: &str, body: serde_json::Value) -> String {
    account_post(path, body)
}

fn account_reply(account: &str, current: &str, response: Result<serde_json::Value>) -> Result<serde_json::Value> {
    if account != current {
        return Err("账号已切换，请重新查询".to_owned());
    }
    response
}

fn account_post(path: &str, body: serde_json::Value) -> String {
    let result = (|| -> Result<serde_json::Value> {
        let token = LoginPrivacyToken(LocalConfig::get_option("access_token"));
        if token.0.is_empty() {
            return Err("请先登录".to_owned());
        }
        let response = crate::hbbs_http::create_anonymous_http_client()
            .map_err(|_| NETWORK_ERROR.to_owned())
            .and_then(|client| post(&client, path, &body, Some(&token.0), Duration::from_secs(30)));
        account_reply(&account_of(&token.0), &account_key(), response)
    })();
    match result {
        Ok(value) => value.to_string(),
        Err(error) => serde_json::json!({"error": error}).to_string(),
    }
}

fn valid_job_name(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn supported_action(action: &str) -> bool {
    crate::zhidie_ssh::ACTIONS.contains(&action)
        || PRIVACY_ACTIONS.contains(&action) || CLEANUP_ACTIONS.contains(&action)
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

fn finish_privacy_scan(result: &mut serde_json::Value, job: &str) -> Result<()> {
    let scan = result.as_object_mut().ok_or_else(|| "云电脑未返回密钥结果".to_owned())?;
    scan.insert("scan_id".to_owned(), serde_json::json!(job));
    Ok(())
}

fn apply_locations(action: &str, result: &mut serde_json::Value, rows: serde_json::Value) -> Result<()> {
    const INVALID: &str = "扫描位置无效，请重新扫描";
    if action == "privacy-scan" {
        #[derive(serde::Serialize, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct KeyFile { id: usize, name: String, path: String, bytes: u64 }
        let files: Vec<KeyFile> = serde_json::from_value(rows["files"].clone()).map_err(|_| INVALID)?;
        let path = rows["path"].as_str().ok_or(INVALID)?;
        if files.len() > 4096 || files.iter().enumerate().any(|(id, f)| f.id != id
            || f.name.contains(['/', '\\']) || f.name.is_empty()
            || !f.path.starts_with(&format!("{path}\\")) || !f.path.ends_with(&format!("\\{}", f.name))) {
            return Err(INVALID.to_owned());
        }
        let ssh = result["items"].as_array_mut().and_then(|items| items.iter_mut().find(|i| i["key"] == "ssh_keys"))
            .ok_or(INVALID)?;
        ssh["path"] = path.into();
        ssh["files"] = serde_json::json!(files);
        if let Some(items) = result["items"].as_array_mut() {
            for item in items {
                match item["key"].as_str() {
                    Some("bridge") => {
                        item["path"] = rows["claude_json"].clone();
                        item["codex_config"] = rows["codex_config"].clone();
                    }
                    Some("git_credentials") => item["path"] = "控制面板 → 凭据管理器 → Windows 凭据".into(),
                    Some("api_keys") => item["path"] = r"HKEY_CURRENT_USER\Environment".into(),
                    _ => {}
                }
            }
        }
    } else if action == "cleanup-scan" {
        let items = rows.as_array().ok_or(INVALID)?;
        if items.len() > PERSONAL_KEYS.len() + MANUAL_KEYS.len() || items.iter().any(|item| {
            let key = item["key"].as_str().unwrap_or_default();
            if MANUAL_KEYS.contains(&key) { item["manual"] != true } else { !PERSONAL_KEYS.contains(&key) }
        }) {
            return Err(INVALID.to_owned());
        }
        result["items"] = rows;
    }
    Ok(())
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

fn clearing(action: &str) -> bool {
    matches!(action, "privacy-clear" | "privacy-ssh-clear" | "cleanup-run" | "cleanup-one")
}

fn open_key(key: &str, host: bool) -> bool {
    if host { return MANUAL_KEYS.contains(&key) || CLEANUP_KEYS.contains(&key); }
    MANUAL_KEYS.contains(&key) || PERSONAL_KEYS.contains(&key)
        || matches!(key, "ssh_keys" | "git_credentials" | "api_keys")
}

fn selected_files(files: &[usize], count: usize) -> bool {
    !files.is_empty() && files.len() <= 4096 && files.iter().all(|i| *i < count)
        && files.windows(2).all(|pair| pair[0] < pair[1])
}

#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Row {
    Open { key: String },
    Clear { key: String, scan_id: String, confirm: bool, files: Option<Vec<usize>> },
}

fn row_request(json: &str, host: bool, privacy: bool) -> Result<Row> {
    let row: Row = serde_json::from_str(json).map_err(|_| "清理请求无效".to_owned())?;
    match &row {
        Row::Open { key } if !privacy && open_key(key, host) => Ok(row),
        Row::Clear { scan_id, .. } if !valid_job_name(scan_id) => Err("扫描已失效，请重新扫描".to_owned()),
        Row::Clear { key, confirm: true, files: None, .. } if !privacy && MANUAL_KEYS.contains(&key.as_str()) => Ok(row),
        Row::Clear { key, confirm: true, files: Some(files), .. }
            if (host || privacy) && key == "ssh_keys" && selected_files(files, 4096) => Ok(row),
        _ => Err("请按本次扫描结果逐项确认".to_owned()),
    }
}

pub fn cleanup_scan(id: String) -> String {
    start_job(id, "cleanup-scan".to_owned(), serde_json::json!({}))
}

pub fn cleanup_run(id: String, keys_json: String) -> String {
    if keys_json.trim_start().starts_with('{') {
        return match row_request(&keys_json, false, false) {
            Ok(Row::Open { key }) => start_job(id, "cleanup-open".to_owned(), serde_json::json!({"keys":[key]})),
            Ok(Row::Clear { key, scan_id, .. }) => start_job(id, "cleanup-one".to_owned(),
                serde_json::json!({"keys":[key], "scan_id":scan_id})),
            Err(error) => error,
        };
    }
    let Ok(keys) = serde_json::from_str::<Vec<String>>(&keys_json) else { return "清理类别无效".to_owned(); };
    if !cleanup_keys(&keys, false) { return "请选择有效的清理类别".to_owned(); }
    start_job(id, "cleanup-run".to_owned(), serde_json::json!({"keys":keys}))
}

/// A failure reason from the cloud PC or the platform, made fit to show and to log: one line,
/// at most 120 characters. The cloud PC's reason passes through a result file that programs of
/// the desktop user can write, so anything that looks like a path, an address or a secret is
/// dropped whole and the page falls back to its own fixed sentence. Our own reasons are short
/// Chinese sentences with at most an error number.
fn shown_reason(text: &str, token: &str) -> String {
    let long_word = text.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| word.len() > 12);
    if (!token.is_empty() && text.contains(token)) || long_word
        || text.contains(|c: char| matches!(c, '\\' | '/' | '@' | '%' | '~' | '$')) {
        return String::new();
    }
    text.chars().filter(|c| !c.is_control()).take(120).collect()
}

pub fn cleanup_result(id: String) -> String {
    let token = LocalConfig::get_option("access_token");
    let mut table = controllers().lock().unwrap();
    let state = owned(&mut table, &id).filter(|s| CLEANUP_ACTIONS.contains(&s.action.as_str()));
    serde_json::json!({"state":state.as_ref().map_or("idle", |s| if matches!(s.state.as_str(), "queued" | "running") { "running" } else { &s.state }),
        "action":state.as_ref().map_or("cleanup-scan", |s| &s.action),
        "scan_id":state.as_ref().and_then(|s| s.privacy["scan_id"].as_str()),
        "finished_ms":state.as_ref().map_or(0, |s| s.privacy_finished_ms),
        // The reason the cloud PC or the platform gave, so the page can say more than 「请重试」.
        "error":state.as_ref().filter(|s| s.state == "failed").map_or_else(String::new, |s| shown_reason(&s.error, &token)),
        "items":state.as_ref().filter(|s| s.action != "cleanup-open").map(|s| &s.privacy["items"]).filter(|v| v.is_array()).cloned().unwrap_or_else(|| serde_json::json!([])),
        "done":state.as_ref().map(|s| &s.privacy["done"]).filter(|v| v.is_array()).cloned().unwrap_or_else(|| serde_json::json!([]))}).to_string()
}

pub fn host_cleanup_scan() -> String { host_cleanup_start(None) }

#[cfg(windows)]
pub(crate) fn local_cleanup_reserve(request: &serde_json::Value) -> String {
    host::local_cleanup_reserve(request)
}
pub fn host_cleanup_run(keys_json: String) -> String {
    #[cfg(windows)]
    if keys_json.trim_start().starts_with('{') {
        return match row_request(&keys_json, true, false) {
            Ok(Row::Open { key }) => host::local_open(&key).err().unwrap_or_default(),
            Ok(Row::Clear { key, scan_id, files, .. }) => host::local_cleanup_start(Some(vec![key]), Some(&scan_id), files),
            Err(error) => error,
        };
    }
    let Ok(keys) = serde_json::from_str::<Vec<String>>(&keys_json) else { return "清理类别无效".to_owned(); };
    if !cleanup_keys(&keys, true) {
        return "请按清单逐项选择清理类别".to_owned();
    }
    host_cleanup_start(Some(keys))
}
fn host_cleanup_start(keys: Option<Vec<String>>) -> String {
    #[cfg(windows)]
    { host::local_cleanup_start(keys, None, None) }
    #[cfg(not(windows))]
    { let _ = keys; "此功能仅在 Windows 上可用".to_owned() }
}
pub fn host_cleanup_result() -> String {
    #[cfg(windows)]
    { host::local_cleanup_result() }
    #[cfg(not(windows))]
    { serde_json::json!({"state":"idle","action":"cleanup-scan","finished_ms":0,"items":[],"done":[]}).to_string() }
}

#[cfg(windows)]
fn guarded_action(action: &str) -> bool {
    // Every privacy and cleanup job runs in the desktop user's session, scans included: the
    // desktop child refuses a job without that session (same set as before the agent removal).
    PRIVACY_ACTIONS.contains(&action) || CLEANUP_ACTIONS.contains(&action) || action == "ssh-remove"
}

pub fn privacy_scan(id: String) -> String {
    start_job(id, "privacy-scan".to_owned(), serde_json::json!({}))
}

pub fn privacy_clear(id: String, keys_json: String) -> String {
    if keys_json.trim_start().starts_with('{') {
        return match row_request(&keys_json, false, true) {
            Ok(Row::Clear { key, scan_id, files, .. }) => start_job(id, "privacy-ssh-clear".to_owned(),
                serde_json::json!({"keys":[key], "scan_id":scan_id, "files":files})),
            _ => "请只选择本次扫描列出的 SSH 私钥并确认".to_owned(),
        };
    }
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
    account_post("t3/privacy-log", serde_json::json!({"id":id}))
}

struct LoginPrivacyToken(String);
impl Drop for LoginPrivacyToken { fn drop(&mut self) { erase(&mut self.0); } }

fn privacy_now_ms() -> u64 { chrono::Utc::now().timestamp_millis().max(0) as u64 }

fn start_job(id: String, action: String, extra: serde_json::Value) -> String {
    start_job_with_token(id, action, extra, LocalConfig::get_option("access_token"))
}

pub(crate) fn start_job_with_token(id: String, action: String, mut extra: serde_json::Value, token: String) -> String {
    // Read the login once: the job is sent with exactly the token its owner entry is keyed to.
    let account = account_of(&token);
    if account.is_empty() { return "请先登录".to_owned(); }
    let is_ssh = crate::zhidie_ssh::ACTIONS.contains(&action.as_str());
    if is_ssh && Config::get_option("zhidie-lan") != "Y" { return "请先在 工具 → 虚拟局域网 中开启".to_owned(); }
    if id.is_empty() || !supported_action(&action) {
        return "动作无效".to_owned();
    }
    let run = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    {
        let mut table = controllers().lock().unwrap();
        if is_ssh && account != account_key() { return "账号已切换，请重新操作".to_owned(); }
        if owned(&mut table, &id).is_none() { table.insert(id.clone(), Controller::default()); }
        let state = table.get_mut(&id).unwrap();
        if job_busy(state) { return "任务正在进行中".to_owned(); }
        if clearing(&action) {
            let expected = if PRIVACY_ACTIONS.contains(&action.as_str()) { "privacy-scan" } else { "cleanup-scan" };
            let Some(scan) = state.privacy["scan_id"].as_str().filter(|_| state.action == expected && state.state == "done"
                || state.action == "cleanup-open" && state.privacy["scan_action"] == expected) else {
                return "扫描已失效，请重新扫描并确认".to_owned();
            };
            // File indices only identify a file within the scan shown in the confirmation.
            if matches!(action.as_str(), "cleanup-one" | "privacy-ssh-clear") && extra["scan_id"] != scan {
                return "扫描已失效，请重新扫描并确认".to_owned();
            }
            let items = state.privacy["items"].as_array();
            let present: Vec<_> = items.into_iter().flatten().filter(|item| {
                if expected == "privacy-scan" { item["present"] == true }
                else { item["skipped"] == false && item["count"].as_u64().unwrap_or(0) > 0 }
            }).filter_map(|item| item["key"].as_str()).collect();
            let keys = extra["keys"].as_array().into_iter().flatten().filter_map(serde_json::Value::as_str);
            if !keys.clone().all(|key| present.contains(&key)) {
                return "请只选择本次扫描列出的可清理条目".to_owned();
            }
            if action == "privacy-ssh-clear" {
                let count = items.into_iter().flatten().find(|i| i["key"] == "ssh_keys")
                    .and_then(|i| i["files"].as_array()).map_or(0, Vec::len);
                if !serde_json::from_value::<Vec<usize>>(extra["files"].clone())
                    .is_ok_and(|ids| selected_files(&ids, count)) {
                    return "私钥选择已失效，请重新扫描".to_owned();
                }
            }
            extra["scan_id"] = serde_json::json!(scan);
        }
        if action == "cleanup-open" {
            if state.state == "done" && matches!(state.action.as_str(), "privacy-scan" | "cleanup-scan") {
                state.privacy["scan_action"] = serde_json::json!(state.action);
            }
        } else {
            state.privacy = serde_json::Value::Null;
        }
        state.account = account;
        state.run = run;
        state.action = action.clone();
        state.privacy_finished_ms = 0;
        state.state = "queued".to_owned();
        state.error.clear();
    }
    let worker_id = id.clone();
    if std::thread::Builder::new().name("zhidie-job-controller".to_owned()).spawn(move || {
        if let Err(error) = control(&worker_id, &action, run, &token, &extra) {
            if is_ssh {
                crate::zhidie_ssh::ssh_record(&account_of(&token), &worker_id, &action, run, &extra, None, "failed", &error);
                return;
            }
            if let Some(state) = controllers().lock().unwrap().get_mut(&worker_id).filter(|state| state.run == run) {
                state.state = "failed".to_owned();
                state.error = error;
                if PRIVACY_ACTIONS.contains(&action.as_str()) || CLEANUP_ACTIONS.contains(&action.as_str()) { state.privacy_finished_ms = privacy_now_ms(); }
            }
        }
    }).is_err() {
        if let Some(state) = controllers().lock().unwrap().get_mut(&id).filter(|state| state.run == run) {
            state.state = "failed".to_owned();
            state.error = "无法启动任务".to_owned();
        }
        return "无法启动任务".to_owned();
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
    if action == "ssh-remove" || clearing(action) {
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
        let mut ssh_reply = None;
        let privacy = if let Some(sealed) = body["sealed"].as_str() {
            let encrypted = base64::decode(sealed, base64::Variant::Original).map_err(|_| "任务密文无效".to_owned())?;
            let mut plaintext = sealedbox::open(&encrypted, &pk, &sk).map_err(|_| "任务解密失败".to_owned())?;
            let reply = serde_json::from_slice::<serde_json::Value>(&plaintext).map_err(|_| "任务结果无效".to_owned());
            utils::memzero(&mut plaintext);
            if PRIVACY_ACTIONS.contains(&action) {
                Some(privacy_checked_reply(reply?)?)
            } else if crate::zhidie_ssh::ACTIONS.contains(&action) {
                ssh_reply = Some(reply?);
                None
            } else { None }
        } else { None };
        let next = body["state"].as_str().unwrap_or("failed");
        let error = body["msg"].as_str().unwrap_or_default();
        let locations = if next == "done" && matches!(action, "cleanup-scan" | "privacy-scan") {
            body["locations"].as_str().map(|text| {
                let bytes = base64::decode(text, base64::Variant::Original).map_err(|_| "扫描位置无效")?;
                let mut plain = sealedbox::open(&bytes, &pk, &sk).map_err(|_| "扫描位置解密失败")?;
                let rows = serde_json::from_slice(&plain).map_err(|_| "扫描位置无效");
                utils::memzero(&mut plain);
                rows
            }).transpose()?
        } else { None };
        if matches!(next, "done" | "failed") && crate::zhidie_ssh::ACTIONS.contains(&action) {
            crate::zhidie_ssh::ssh_record(&account_of(token), id, action, run, extra, ssh_reply.as_ref(), next, error);
            if next == "failed" {
                hbb_common::throttled_log!(Duration::from_secs(60), warn,
                    "zhidie jobs: endpoint=controller task={action} result=failed reason={}", shown_reason(error, token));
            }
            return Ok(());
        }
        let mut table = controllers().lock().unwrap();
        // Logged out, switched account or restarted for this PC: this run's results are dropped.
        if !table.get(id).is_some_and(|state| state.run == run) { return Ok(()); }
        let state = owned(&mut table, id).ok_or_else(|| "任务已取消".to_owned())?;
        if let Some(reply) = privacy { state.privacy = reply; }
        if next == "done" && action == "privacy-scan" {
            finish_privacy_scan(&mut state.privacy, job)?;
        }
        state.state = next.to_owned();
        state.error = error.to_owned();
        if CLEANUP_ACTIONS.contains(&action) && action != "cleanup-open" {
            for key in ["items", "done"] {
                if body[key].is_array() { state.privacy[key] = body[key].clone(); }
            }
            if matches!(state.state.as_str(), "done" | "failed") { state.privacy_finished_ms = privacy_now_ms(); }
        }
        if let Some(rows) = locations { apply_locations(action, &mut state.privacy, rows)?; }
        if state.state == "done" && action == "cleanup-scan" {
            state.privacy["scan_id"] = serde_json::json!(job);
        }
        if PRIVACY_ACTIONS.contains(&action) && matches!(state.state.as_str(), "done" | "failed") {
            state.privacy_finished_ms = privacy_now_ms();
            if state.state == "done" && !state.privacy.is_object() { return Err("云电脑未返回密钥结果".to_owned()); }
        }
        if state.state == "failed" {
            // The host and the platform answer with fixed sentences; the filter is for the day one does not.
            hbb_common::log::warn!("zhidie jobs: endpoint=controller task={action} result=failed reason={}",
                shown_reason(&state.error, token));
            return Ok(());
        }
        if state.state == "done" { return Ok(()); }
    }
    Err("等待云电脑响应超时，请稍后重试".to_owned())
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
pub(crate) fn try_fence_cleanup_for_update() -> std::result::Result<Option<std::fs::File>, &'static str> {
    host::try_fence_cleanup_for_update()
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
mod host;
#[cfg(windows)]
pub(crate) use host::{desktop_sid_for_session, private_acl_by_sddl};

const UNSUPPORTED: &str = "此版本不支持，请使用知迭智能体";

fn unsupported_result(value: &serde_json::Value) -> Option<serde_json::Value> {
    let job = value["job"].as_str().filter(|job| valid_job_name(job))?;
    let action = value["action"].as_str()?;
    if supported_action(action) {
        return None;
    }
    Some(serde_json::json!({
        "job": job, "state": "failed", "step": "", "msg": UNSUPPORTED,
        "privacy_lease": value["privacy_lease"].as_str().unwrap_or_default(),
    }))
}

pub(crate) fn reject_unsupported(token: &str, value: &serde_json::Value) {
    static REPORTED: Mutex<Option<serde_json::Value>> = Mutex::new(None);
    let Some(mut result) = unsupported_result(value) else { return; };
    if Config::get_option("zhidie-device-token") != token {
        return;
    }
    result["id"] = serde_json::json!(Config::get_id());
    let mut reported = REPORTED.lock().unwrap();
    if reported.as_ref() == Some(&result) {
        return;
    }
    let acknowledgement = result.clone();
    result["token"] = serde_json::json!(token);
    match crate::zhidie_managed::report_unsupported_job(&result) {
        Ok(_) => *reported = Some(acknowledgement),
        Err(error) => hbb_common::throttled_log!(Duration::from_secs(60), warn,
            "zhidie: could not acknowledge unsupported job: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_result_requires_the_original_account_device_and_run() {
        let job = Controller { account: "a".to_owned(), run: 7, action: "ssh-test".to_owned(), ..Default::default() };
        let table = Mutex::new(HashMap::from([("pc".to_owned(), job)]));
        for (account, id, action, run) in [("b", "pc", "ssh-test", 7), ("a", "other", "ssh-test", 7),
            ("a", "pc", "ssh-test", 8), ("a", "pc", "ssh-remove", 7)] {
            finish_ssh_for(&table, account, id, action, run, "failed", "超时", || panic!("stale reply"));
        }
    }

    #[test]
    fn ssh_starting_b_as_a_finishes_settles_both_servers() {
        use crate::zhidie_ssh::ssh_apply_result;
        let job = Controller { account: "a".to_owned(), run: 7, action: "ssh-test".to_owned(),
            state: "running".to_owned(), ..Default::default() };
        let table = Mutex::new(HashMap::from([("pc".to_owned(), job)]));
        let start_b = || {
            let mut jobs = table.lock().unwrap();
            let job = jobs.get_mut("pc").unwrap();
            if job_busy(job) { return false; }
            job.run = 8;
            job.state = "queued".to_owned();
            true
        };
        let mut peers = serde_json::json!({"pc":{"a":{"status":"testing"},"b":{"status":"testing"}}});
        let reply = serde_json::json!({"alias":"a","status":"connected"});
        finish_ssh_for(&table, "a", "pc", "ssh-test", 7, "done", "", || {
            assert!(!start_b());
            ssh_apply_result(peers.as_object_mut().unwrap(), "pc", "a", "ssh-test", Some(&reply), "done", "");
        });
        assert!(start_b());
        finish_ssh_for(&table, "a", "pc", "ssh-test", 8, "failed", "超时", || {
            ssh_apply_result(peers.as_object_mut().unwrap(), "pc", "b", "ssh-test", None, "failed", "超时");
        });
        assert_eq!(peers["pc"]["a"]["status"], "connected");
        assert_eq!(peers["pc"]["b"]["status"], "failed");
        assert_eq!(peers["pc"]["b"]["message"], "超时");
        assert!(!job_busy(&table.lock().unwrap()["pc"]));
    }

    #[test]
    fn account_switch_discards_success_and_failure_replies() {
        for response in [Ok(serde_json::json!([])), Err(NETWORK_ERROR.to_owned())] {
            assert_eq!(account_reply("a", "b", response.clone()).unwrap_err(), "账号已切换，请重新查询");
            assert_eq!(account_reply("a", "a", response.clone()), response);
        }
    }

    #[test]
    fn privacy_scan_needs_a_result_before_attaching_scan_id() {
        let mut missing = serde_json::Value::Null;
        assert_eq!(finish_privacy_scan(&mut missing, "job").unwrap_err(), "云电脑未返回密钥结果");
        assert!(missing.is_null());
        let mut scan = serde_json::json!({"items":[],"removed":[],"failed":[]});
        finish_privacy_scan(&mut scan, "job").unwrap();
        assert_eq!(scan["scan_id"], "job");
    }

    #[test]
    fn zhidie_job_failure_reason_is_one_short_line_without_the_login_token() {
        assert_eq!(shown_reason("扫描清单过大，请手动分批清理", "token-1"), "扫描清单过大，请手动分批清理");
        assert_eq!(shown_reason("第一行\r\n第二行\u{1b}[31m", ""), "第一行第二行[31m");
        assert_eq!(shown_reason(&"长".repeat(500), "token-1").chars().count(), 120);
        assert_eq!(shown_reason("unexpected Bearer token-1 in reply", "token-1"), "");
        // Our own reasons, with their error numbers, pass.
        for ours in ["桌面用户进程异常退出（0xc0000005）", "启动失败，Win32 错误码 1314",
            "无法读取桌面用户会话（Windows 错误码 5）", "Windows 桌面用户已切换，请重新扫描并确认"] {
            assert_eq!(shown_reason(ours, "token-1"), ours);
        }
        // Text another program put in the result file does not reach the page or the log.
        for planted in [r"无法读取 C:\Users\zhangsan\Documents\工资.xlsx", "无法读取 /home/zhangsan/.ssh/id_ed25519",
            "请联系 zhangsan@example.com", "密钥 sk-ant-api03-AbCdEfGhIjKlMnOpQrSt", "见 %USERPROFILE%",
            "令牌 0123456789abcdef0123456789abcdef"] {
            assert_eq!(shown_reason(planted, "token-1"), "", "{planted}");
        }
    }

    // The desktop child refuses privacy and cleanup jobs that carry no desktop session, so each
    // of them, scans included, must be a guarded action or the whole feature fails.
    #[cfg(windows)]
    #[test]
    fn zhidie_privacy_and_cleanup_jobs_get_a_desktop_session() {
        for action in PRIVACY_ACTIONS.into_iter().chain(CLEANUP_ACTIONS).chain(["ssh-remove"]) {
            assert!(guarded_action(action), "{action} must be guarded");
        }
        assert!(!guarded_action("ssh-test"));
    }

    #[test]
    fn zhidie_legacy_agent_jobs_receive_terminal_failures() {
        let job = "a".repeat(32);
        let lease = "b".repeat(32);
        for action in ["install", "uninstall", "pair", "status", "bridge-on", "bridge-off",
            "connect-on", "connect-off", "connect-status"] {
            let result = unsupported_result(&serde_json::json!({"job": job, "action": action,
                "privacy_lease": lease})).unwrap();
            assert_eq!(result, serde_json::json!({"job": job, "state":"failed", "step":"",
                "msg":"此版本不支持，请使用知迭智能体", "privacy_lease":lease}));
        }
        for action in ["ssh-add-target", "ssh-test", "ssh-remove", "privacy-scan", "privacy-clear",
            "cleanup-scan", "cleanup-run"] {
            assert!(unsupported_result(&serde_json::json!({"job":job, "action":action})).is_none());
        }
    }

    #[test]
    fn zhidie_manual_cleanup_requires_one_confirmed_row_and_never_accepts_a_path() {
        let scan = "a".repeat(32);
        for key in MANUAL_KEYS {
            let keys = [key.to_owned()];
            assert!(!cleanup_keys(&keys, true) && !cleanup_keys(&keys, false) && !privacy_keys(&keys));
            let mut row = serde_json::json!({"op":"clear","key":key,"scan_id":scan,"confirm":false});
            for host in [true, false] {
                row["confirm"] = false.into();
                assert!(row_request(&row.to_string(), host, false).is_err());
                row["confirm"] = true.into();
                assert!(row_request(&row.to_string(), host, false).is_ok());
                assert!(row_request(&row.to_string(), host, true).is_err());
            }
        }
        assert!(row_request(r#"{"op":"open","key":"codex","path":"C:\\Windows"}"#, true, false).is_err());
        assert!(row_request(r#"{"op":"open","key":"..\\Windows"}"#, false, false).is_err());
        assert!(row_request(r#"{"op":"open","key":"t3_data"}"#, false, false).is_err());
    }

    #[test]
    fn ssh_keys_are_picked_only_for_host_cleanup() {
        let keys = ["ssh_keys".to_owned()];
        assert!(cleanup_keys(&keys, true));
        assert!(!cleanup_keys(&keys, false));
        for key in ["git_credentials", "api_keys"] {
            assert!(!cleanup_keys(&[key.to_owned()], true));
        }
    }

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
    fn host_deadline_reserves_platform_margin_and_caps_the_budget() {
        let now = Instant::now();
        for (expires_in, seconds) in [(None, 840), (Some(900), 840), (Some(1200), 840),
            (Some(180), 120), (Some(61), 1), (Some(60), 0), (Some(30), 0), (Some(0), 0)] {
            assert_eq!(host_deadline(now, expires_in).duration_since(now), Duration::from_secs(seconds));
        }
    }

}

fn job_busy(state: &Controller) -> bool {
    matches!(state.state.as_str(), "queued" | "running")
}

pub(crate) fn finish_ssh_job(account: &str, id: &str, action: &str, run: u64,
    next: &str, error: &str, record: impl FnOnce()) {
    if account.is_empty() || account != account_key() {
        let mut table = controllers().lock().unwrap();
        if table.get(id).is_some_and(|s| s.run == run) { table.remove(id); }
        return;
    }
    finish_ssh_for(controllers(), account, id, action, run, next, error, record);
}

fn finish_ssh_for(table: &Mutex<HashMap<String, Controller>>, account: &str, id: &str, action: &str, run: u64,
    next: &str, error: &str, record: impl FnOnce()) {
    if !table.lock().unwrap().get(id).is_some_and(|s| s.run == run && s.account == account && s.action == action) {
        return;
    }
    // Keep the run busy while the list is saved, without holding the controller lock during I/O.
    record();
    if let Some(state) = table.lock().unwrap().get_mut(id).filter(|s| s.run == run) {
        state.state = next.to_owned();
        state.error = error.to_owned();
    }
}
