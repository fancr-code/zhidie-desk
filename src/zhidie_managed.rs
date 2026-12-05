// 知迭云电脑 managed hosts: binding a cloud PC to the rental platform.
//
// Only the host build (知迭云电脑被控端, conn-type incoming, res/zhidie/brand-host.json) can bind,
// and nothing runs until a staff member binds it with a one-time code from the platform.
// The customer client never contacts the platform. A bound host gets a random permanent
// password that nobody sees; only sha256(password + salt), the same value a controller stores
// after "remember password", is reported, so the platform can put it in a customer's address book.

use std::{
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use hbb_common::{
    anyhow::anyhow,
    bail,
    config::{self, Config},
    log,
    sodiumoxide::base64,
    tokio, ResultType,
};

const OPT_TOKEN: &str = "zhidie-device-token";
const OPT_NAME: &str = "zhidie-device-name";
const OPT_DEADLINE: &str = "zhidie-lease-deadline";
const OPT_DEBUG_H1: &str = "zhidie-debug-h1";
const OPT_SUPPORT_ALLOW: &str = "zhidie-support-allow";
#[cfg(windows)]
const OPT_UPDATE_ATTEMPT: &str = "zhidie-update-attempt";
const OPT_LEASE_ACTIVE: &str = "zhidie-lease-active";
const OPT_ROTATED: &str = "zhidie-rotation-pending";
#[cfg(windows)]
const OPT_WEBSOCKET: &str = "allow-websocket";
const PASSWORD_LEN: usize = 24;
const HEARTBEAT: Duration = Duration::from_secs(300);
static LEASE_LOCK: Mutex<()> = Mutex::new(());
static OTP: Mutex<OneTimePasswords> = Mutex::new(OneTimePasswords {
    entries: Vec::new(),
    used: Vec::new(),
});
#[cfg(windows)]
static UPDATE_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct OneTimePassword {
    h1: Vec<u8>,
    prefix: String,
    until: f64,
}

struct OneTimePasswords {
    entries: Vec<OneTimePassword>,
    used: Vec<String>,
}

impl OneTimePasswords {
    fn replace(&mut self, value: &serde_json::Value, reported: &[String], now: f64) {
        self.entries = value.as_array().into_iter().flatten().filter_map(|entry| {
            let encoded = entry["h1"].as_str()?;
            let h1 = base64::decode(encoded, base64::Variant::Original).ok()?;
            let until = entry["until"].as_f64()?;
            let prefix = encoded.get(..12)?;
            if h1.len() != 32 || !until.is_finite() || until <= now
                || self.used.iter().any(|used| used == prefix)
            {
                return None;
            }
            Some(OneTimePassword { h1, prefix: prefix.to_owned(), until })
        }).collect();
        // Only acknowledge the request's snapshot; a password may be used while it is in flight.
        self.used.retain(|prefix| !reported.contains(prefix));
    }

    fn consume(&mut self, now: f64, mut verify: impl FnMut(&[u8]) -> bool) -> bool {
        self.entries.retain(|entry| entry.until > now);
        let Some(index) = self.entries.iter().position(|entry| verify(&entry.h1)) else {
            return false;
        };
        let entry = self.entries.remove(index);
        self.entries.retain(|other| other.prefix != entry.prefix);
        self.used.push(entry.prefix);
        true
    }
}

fn clear_otp() {
    OTP.lock().unwrap().entries.clear();
}

fn build_number() -> u64 {
    option_env!("ZHIDIE_BUILD")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

#[cfg(any(windows, test))]
#[derive(serde::Deserialize)]
struct HostUpdate {
    kind: String,
    build: u64,
    sha256: String,
    size: u64,
    url: String,
}

#[cfg(any(windows, test))]
fn parse_signed_host_update(
    value: &serde_json::Value,
    key: &hbb_common::sodiumoxide::crypto::sign::PublicKey,
) -> ResultType<HostUpdate> {
    use hbb_common::sodiumoxide::{self, crypto::sign};

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        data: String,
        sig: String,
    }

    if serde_json::to_vec(value)?.len() > 64 * 1024 {
        bail!("host update envelope too large");
    }
    sodiumoxide::init().map_err(|_| anyhow!("host update signature initialization failed"))?;
    let envelope: Envelope = serde_json::from_value(value.clone())?;
    let signature = base64::decode(&envelope.sig, base64::Variant::Original)
        .map_err(|_| anyhow!("invalid host update signature encoding"))?;
    let signature = sign::Signature::from_bytes(&signature)
        .map_err(|_| anyhow!("invalid host update signature"))?;
    if !sign::verify_detached(&signature, envelope.data.as_bytes(), key) {
        bail!("host update signature verification failed");
    }
    let update: HostUpdate = serde_json::from_str(&envelope.data)?;
    if update.kind != "host"
        || update.build == 0 || update.build > i64::MAX as u64
        || update.size == 0 || update.size > 2 * 1024 * 1024 * 1024
        || update.sha256.len() != 64
        || !update.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || !valid_host_update_url(&update.url)
    {
        bail!("invalid signed host update fields");
    }
    Ok(update)
}

#[cfg(any(windows, test))]
fn verify_host_download(update: &HostUpdate, size: u64, sha256: &str) -> ResultType<()> {
    if size != update.size || !sha256.eq_ignore_ascii_case(&update.sha256) {
        bail!("host update size or SHA256 mismatch");
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn valid_host_update_url(value: &str) -> bool {
    if !value.bytes().all(|b| b > 32 && b < 127) || value.contains('\\') {
        return false;
    }
    let Ok(parsed) = url::Url::parse(value) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    // Url removes an explicit :443; check the original authority as well.
    let authority = value.strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next());
    parsed.scheme() == "https"
        && (host == "fancr.top" || host.ends_with(".fancr.top"))
        && authority.map_or(false, |authority| authority.eq_ignore_ascii_case(host))
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.port().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
}

#[cfg(any(windows, test))]
fn parse_host_update_attempt(value: &str, build: u64) -> Option<(f64, f64)> {
    let mut parts = value.split(':');
    if parts.next()?.parse::<u64>().ok()? != build {
        return None;
    }
    let due = parts.next()?.parse::<f64>().ok()?;
    // Old two-field values represent an attempt that already started.
    let attempted = match parts.next() {
        Some(at) => at.parse::<f64>().ok()?,
        None => due,
    };
    if parts.next().is_some() || !due.is_finite() || due < 0.0
        || !attempted.is_finite() || attempted < 0.0
    {
        return None;
    }
    Some((due, attempted))
}

#[cfg(windows)]
fn offer_host_update(value: &serde_json::Value) {
    use hbb_common::rand::Rng;
    use std::sync::atomic::Ordering;

    let token = Config::get_option(OPT_TOKEN);
    if !config::is_incoming_only() || token.is_empty() {
        return;
    }
    let verified = crate::zhidie_update::public_key(crate::zhidie_update::CLIENT_PUBKEY)
        .ok_or_else(|| anyhow!("invalid host update public key"))
        .and_then(|key| parse_signed_host_update(value, &key));
    let update = match verified {
        Ok(update) => update,
        Err(_) => {
            hbb_common::throttled_log!(Duration::from_secs(3600), warn,
                "zhidie: missing or invalid signed host update offer");
            return;
        }
    };
    if update.build <= build_number() {
        return;
    }
    let attempt = parse_host_update_attempt(&Config::get_option(OPT_UPDATE_ATTEMPT), update.build);
    let recent = attempt.map_or(false, |(_, at)| at > 0.0 && now_seconds() - at < 6.0 * 3600.0);
    if recent
        || UPDATE_RUNNING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
    {
        return;
    }
    let (due, attempted) = attempt.unwrap_or_else(|| (
        now_seconds() + hbb_common::rand::thread_rng().gen_range(0..=600_u64) as f64,
        0.0,
    ));
    // One option, including the pending deadline, survives restarts during jitter.
    Config::set_option(
        OPT_UPDATE_ATTEMPT.to_owned(),
        format!("{}:{due}:{attempted}", update.build),
    );
    std::thread::spawn(move || {
        let result = (|| -> ResultType<()> {
            loop {
                if !config::is_incoming_only() || Config::get_option(OPT_TOKEN) != token {
                    bail!("host binding changed while waiting to download update");
                }
                let left = due - now_seconds();
                if left <= 0.0 {
                    break;
                }
                std::thread::sleep(Duration::from_secs_f64(left.min(5.0)));
            }
            Config::set_option(
                OPT_UPDATE_ATTEMPT.to_owned(),
                format!("{}:{due}:{}", update.build, now_seconds()),
            );
            install_host_update(&update, &token)
        })();
        if let Err(e) = result {
            hbb_common::throttled_log!(Duration::from_secs(60), warn,
                "zhidie: host update {} failed: {e}", update.build);
        }
        UPDATE_RUNNING.store(false, Ordering::SeqCst);
    });
}

#[cfg(windows)]
fn install_host_update(update: &HostUpdate, token: &str) -> ResultType<()> {
    use sha2::{Digest, Sha256};
    use std::{
        fs::OpenOptions,
        io::{Read, Seek, SeekFrom, Write},
    };

    let path = std::env::temp_dir().join(format!(
        "zhidie-host-{}-{}.exe",
        update.build,
        Config::get_auto_password(16)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let downloaded = (|| -> ResultType<()> {
        if !valid_host_update_url(&update.url) {
            bail!("invalid host update URL");
        }
        let download = (|| -> ResultType<()> {
            let response = strict_http_client()?
                .get(&update.url)
                .timeout(Duration::from_secs(1800))
                .send()?;
            write_static_host_update(update, response, &mut file)
        })();
        match download {
            Ok(()) => return Ok(()),
            Err(e) => {
                hbb_common::throttled_log!(Duration::from_secs(60), warn,
                    "zhidie: static host update download failed ({e}), using platform fallback");
                file.set_len(0)?;
                file.seek(SeekFrom::Start(0))?;
            }
        }
        let url = platform_url("update/download");
        let body = serde_json::json!({"id": Config::get_id(), "token": token});
        let response = strict_http_client()?
            .post(&url)
            .timeout(Duration::from_secs(1800))
            .json(&body)
            .send()?;
        let mut response = response.error_for_status()?;
        if response.content_length().map_or(false, |size| size != update.size) {
            bail!("host update Content-Length mismatch");
        }
        let mut digest = Sha256::new();
        let mut size = 0_u64;
        let mut chunk = [0_u8; 64 * 1024];
        loop {
            let n = response.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            if size > update.size {
                bail!("host update exceeds expected size");
            }
            file.write_all(&chunk[..n])?;
            digest.update(&chunk[..n]);
        }
        verify_host_download(update, size, &format!("{:x}", digest.finalize()))?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    let result = downloaded.and_then(|()| {
        loop {
            if !config::is_incoming_only() || Config::get_option(OPT_TOKEN) != token {
                bail!("host binding changed while waiting to update");
            }
            if crate::server::AUTHED_CONNS.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_secs(5));
        }
        log::info!("zhidie: installing host build {}", update.build);
        crate::updater::update_new_version(false, &update.build.to_string(), &path, &update.sha256);
        Ok(())
    });
    crate::updater::remove_update_file(&path);
    result
}

#[cfg(windows)]
fn write_static_host_update(
    update: &HostUpdate,
    mut response: reqwest::blocking::Response,
    file: &mut std::fs::File,
) -> ResultType<()> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};

    if !response.status().is_success() {
        bail!("host update HTTP status {}", response.status());
    }
    if response.content_length().map_or(false, |size| size != update.size) {
        bail!("host update Content-Length mismatch");
    }
    let mut digest = Sha256::new();
    let mut size = 0_u64;
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        let n = response.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > update.size {
            bail!("host update exceeds expected size");
        }
        file.write_all(&chunk[..n])?;
        digest.update(&chunk[..n]);
    }
    verify_host_download(update, size, &format!("{:x}", digest.finalize()))?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod host_update_tests {
    use super::{parse_host_update_attempt, parse_signed_host_update, valid_host_update_url, verify_host_download};
    use hbb_common::sodiumoxide::{self, base64, crypto::sign};
    use sha2::{Digest, Sha256};

    fn signed(data: &serde_json::Value, secret: &sign::SecretKey) -> serde_json::Value {
        let data = data.to_string();
        serde_json::json!({"sig": base64::encode(sign::sign_detached(data.as_bytes(), secret).as_ref(),
            base64::Variant::Original), "data": data})
    }

    fn host_data() -> serde_json::Value {
        serde_json::json!({"kind": "host", "build": 12, "size": 7,
            "sha256": format!("{:x}", Sha256::digest(b"MZ-test")),
            "url": "https://dl.fancr.top/zhidie/ZhidieHost-12.exe"})
    }

    #[test]
    fn signed_host_update_accepts_only_host_manifests() {
        sodiumoxide::init().unwrap();
        let (key, secret) = sign::gen_keypair();
        let mut data = host_data();
        let update = parse_signed_host_update(&signed(&data, &secret), &key).unwrap();
        assert_eq!(update.build, 12);
        assert_eq!(update.size, 7);
        assert_eq!(update.url, data["url"].as_str().unwrap());
        for kind in [serde_json::json!("client"), serde_json::Value::Null] {
            data["kind"] = kind;
            assert!(parse_signed_host_update(&signed(&data, &secret), &key).is_err());
        }
        data.as_object_mut().unwrap().remove("kind");
        assert!(parse_signed_host_update(&signed(&data, &secret), &key).is_err());
    }

    #[test]
    fn signed_host_update_rejects_tampering_and_bad_signatures() {
        sodiumoxide::init().unwrap();
        let (key, secret) = sign::gen_keypair();
        let data = host_data();
        let mut envelope = signed(&data, &secret);
        envelope["data"] = serde_json::json!(envelope["data"].as_str().unwrap().replace("12", "13"));
        assert!(parse_signed_host_update(&envelope, &key).is_err());
        let (_, other_secret) = sign::gen_keypair();
        assert!(parse_signed_host_update(&signed(&data, &other_secret), &key).is_err());
        envelope = signed(&data, &secret);
        envelope["sig"] = serde_json::json!("invalid");
        assert!(parse_signed_host_update(&envelope, &key).is_err());
        assert!(parse_signed_host_update(&data, &key).is_err());
        assert!(parse_signed_host_update(&serde_json::Value::Null, &key).is_err());
    }

    #[test]
    fn host_download_must_match_signed_size_and_hash() {
        sodiumoxide::init().unwrap();
        let (key, secret) = sign::gen_keypair();
        let update = parse_signed_host_update(&signed(&host_data(), &secret), &key).unwrap();
        let digest = format!("{:x}", Sha256::digest(b"MZ-test"));
        assert!(verify_host_download(&update, 7, &digest).is_ok());
        assert!(verify_host_download(&update, 6, &digest).is_err());
        assert!(verify_host_download(&update, 8, &digest).is_err());
        assert!(verify_host_download(&update, 7, &format!("{:x}", Sha256::digest(b"MZ-fake"))).is_err());
    }

    #[test]
    fn host_update_url_restricts_origin_and_authority() {
        for value in ["https://fancr.top/a.exe", "https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-10.exe"] {
            assert!(valid_host_update_url(value), "{value}");
        }
        for value in ["", "http://fancr.top/a", "https://evilfancr.top/a", "https://fancr.top.evil/a",
            "https://user@fancr.top/a", "https://@fancr.top/a", "https://fancr.top:443/a",
            "https://fancr.top:8443/a", "https://fancr.top/a?token=x", "https://fancr.top/a#x",
            "https://fancr.top\\evil/a", "https://fancr.top/a\n", "https://%66ancr.top/a"] {
            assert!(!valid_host_update_url(value), "{value}");
        }
    }

    #[test]
    fn host_update_attempt_keeps_deadline_and_legacy_cooldown() {
        assert_eq!(parse_host_update_attempt("10:1600:0", 10), Some((1600.0, 0.0)));
        assert_eq!(parse_host_update_attempt("10:1600:1700", 10), Some((1600.0, 1700.0)));
        assert_eq!(parse_host_update_attempt("10:1000.5", 10), Some((1000.5, 1000.5)));
        for value in ["", "9:1600:0", "10:NaN:0", "10:1600:inf", "10:-1:0",
            "10:1600:-1", "10:1600:0:extra", "10:x"] {
            assert_eq!(parse_host_update_attempt(value, 10), None, "{value}");
        }
    }
}

fn platform_url(path: &str) -> String {
    // api-server is preset in brand.json, so Config sees it in the UI and server processes alike.
    let api = crate::get_api_server(
        Config::get_option("api-server"),
        Config::get_option("custom-rendezvous-server"),
    );
    format!("{}/zhidie/{}", api.trim_end_matches('/'), path)
}

fn password_hash(password: &str, salt: &str) -> String {
    let h1 = config::compute_permanent_password_h1(password, salt);
    base64::encode(h1, base64::Variant::Original)
}

fn strict_http_client() -> ResultType<reqwest::blocking::Client> {
    use hbb_common::proxy::{Proxy, ProxyScheme};

    let mut builder = reqwest::blocking::Client::builder()
        .use_rustls_tls()
        .https_only(true)
        .danger_accept_invalid_certs(false)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .user_agent("Mozilla/5.0");
    if let Some(conf) = Config::get_socks() {
        let proxy = Proxy::from_conf(&conf, None)?;
        let address = match &proxy.intercept {
            ProxyScheme::Http { host, .. } => format!("http://{host}"),
            ProxyScheme::Https { host, .. } => format!("https://{host}"),
            ProxyScheme::Socks5 { addr, .. } => format!("socks5://{addr}"),
        };
        let mut configured = reqwest::Proxy::all(address)?;
        if let Some(auth) = proxy.intercept.maybe_auth() {
            configured = configured.basic_auth(auth.username(), auth.password());
        }
        builder = builder.proxy(configured);
    }
    Ok(builder.build()?)
}

/// Reads one option from the service over IPC, with no fallback to this process's own cache.
#[tokio::main(flavor = "current_thread")]
async fn service_option(key: &str) -> ResultType<String> {
    let mut c = crate::ipc::connect(1000, "").await?;
    c.send(&crate::ipc::Data::Options(None)).await?;
    match c.next_timeout(1000).await? {
        Some(crate::ipc::Data::Options(Some(value))) => Ok(value.get(key).cloned().unwrap_or_default()),
        _ => bail!("service did not return its options"),
    }
}

fn post_json(path: &str, body: serde_json::Value) -> ResultType<serde_json::Value> {
    let response = strict_http_client()?
        .post(platform_url(path))
        .timeout(Duration::from_secs(12))
        .json(&body)
        .send()?;
    let status = response.status().as_u16();
    let text = response.text()?;
    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| anyhow!("平台返回异常（HTTP {status}）"))?;
    if status != 200 {
        bail!(
            "{}",
            v["error"].as_str().unwrap_or("平台拒绝了请求").to_owned()
        );
    }
    Ok(v)
}

/// Called from the UI of the cloud PC. Returns an empty string on success or a message to show.
pub fn enroll(code: String, name: String) -> String {
    match enroll_(code.trim(), name.trim()) {
        Ok(()) => String::new(),
        Err(e) => {
            log::warn!("zhidie enroll failed: {e}");
            e.to_string()
        }
    }
}

fn enroll_(code: &str, name: &str) -> ResultType<()> {
    if !config::is_incoming_only() {
        bail!("只有知迭云电脑被控端可以绑定平台");
    }
    #[cfg(windows)]
    if !crate::platform::windows::is_installed() {
        bail!("请先安装知迭云电脑被控端，再绑定平台");
    }
    #[cfg(target_os = "macos")]
    if !crate::platform::macos::is_installed() {
        bail!("请先把知迭被控端安装到“应用程序”，再绑定平台");
    }
    if code.is_empty() || name.is_empty() {
        bail!("请填写绑定码和设备名称");
    }
    let id = crate::ui_interface::get_id();
    if id.is_empty() {
        bail!("本机尚未获得 ID，请等状态变为“就绪”后再试");
    }
    let password = Config::get_auto_password(PASSWORD_LEN);
    let salt = crate::ipc::get_config("salt")?.unwrap_or_default();
    if salt.is_empty() {
        bail!("读取本机安全参数失败");
    }
    // The platform only lets an assigned device re-enroll with its current credential, so a
    // reinstall or a retry on an already bound machine sends it along.
    let current_token = crate::ui_interface::get_option(OPT_TOKEN.to_owned());
    let v = post_json(
        "enroll",
        serde_json::json!({
            "code": code,
            "name": name,
            "id": id,
            "uuid": crate::encode64(hbb_common::get_uuid()),
            "hostname": crate::common::hostname(),
            "hash": password_hash(&password, &salt),
            "salt": salt,
            "token": current_token,
        }),
    )?;
    let token = v["token"].as_str().unwrap_or_default();
    if token.is_empty() {
        bail!("平台没有返回设备凭证");
    }
    // Keep the new credential first: if setting the password fails, a retry can still re-enroll.
    crate::ui_interface::set_option(OPT_TOKEN.to_owned(), token.to_owned());
    // set_option swallows IPC errors; confirm the service itself stored the credential.
    if service_option(OPT_TOKEN).ok().as_deref() != Some(token) {
        bail!("平台已接受绑定，但保存设备凭证失败，请确认知迭服务正在运行后联系客服重新绑定");
    }
    if !crate::ui_interface::set_permanent_password_with_result(password) {
        bail!("平台已接受绑定，但设置本机固定密码失败，请确认已安装并以管理员身份运行后重新绑定");
    }
    crate::ui_interface::set_option(OPT_NAME.to_owned(), name.to_owned());
    for option in [OPT_DEBUG_H1, OPT_ROTATED] {
        crate::ui_interface::set_option(option.to_owned(), String::new());
    }
    Ok(())
}

/// Name this machine was bound with, empty when it is not a managed cloud PC.
pub fn bound_name() -> String {
    if crate::ui_interface::get_option(OPT_TOKEN.to_owned()).is_empty() {
        return String::new();
    }
    crate::ui_interface::get_option(OPT_NAME.to_owned())
}

pub fn support_get() -> String {
    let bound = config::is_incoming_only() && !crate::ui_interface::get_option(OPT_TOKEN).is_empty();
    let lease_active = bound
        && crate::ui_interface::get_option(OPT_LEASE_ACTIVE) == "Y"
        && crate::ui_interface::get_option(OPT_DEADLINE)
            .parse::<f64>()
            .ok()
            .filter(|until| until.is_finite() && *until > 0.0)
            .map_or(true, |until| until > now_seconds());
    let allow = crate::ui_interface::get_option(OPT_SUPPORT_ALLOW) != "N";
    let has_debug = bound
        && base64::decode(
            crate::ui_interface::get_option(OPT_DEBUG_H1),
            base64::Variant::Original,
        )
        .map_or(false, |h1| h1.len() == 32);
    serde_json::json!({ "bound": bound, "lease_active": lease_active,
        "allow": allow, "has_debug": has_debug }).to_string()
}

pub fn support_set(allow: bool, debug_password: String) -> String {
    match support_set_(allow, &debug_password) {
        Ok(()) => String::new(),
        Err(e) => format!("设置客服调试失败：{e}"),
    }
}

fn support_set_(allow: bool, debug_password: &str) -> ResultType<()> {
    if !config::is_incoming_only() {
        bail!("只有知迭云电脑被控端可以设置客服调试");
    }
    let token = crate::ui_interface::get_option(OPT_TOKEN);
    if token.is_empty() {
        bail!("请先绑定云电脑");
    }
    if !allow && !(6..=32).contains(&debug_password.chars().count()) {
        bail!("调试密码必须为 6–32 位");
    }
    let id = crate::ui_interface::get_id();
    if id.is_empty() {
        bail!("本机尚未获得 ID，请稍后重试");
    }
    let debug_h1 = if allow {
        String::new()
    } else {
        // Same source as enroll: this runs in the UI process, whose own Config may hold a
        // different salt than the service that checks passwords.
        let salt = crate::ipc::get_config("salt")?.unwrap_or_default();
        if salt.is_empty() {
            bail!("读取本机安全参数失败，请稍后重试");
        }
        password_hash(debug_password, &salt)
    };
    post_json(
        "support/host",
        serde_json::json!({ "id": id, "token": token, "allow": allow, "debug_h1": debug_h1 }),
    )?;
    crate::ui_interface::set_option(OPT_DEBUG_H1.to_owned(), debug_h1);
    crate::ui_interface::set_option(
        OPT_SUPPORT_ALLOW.to_owned(),
        if allow { "" } else { "N" }.to_owned(),
    );
    Ok(())
}

/// Runs in the server process. The LAN supervisor idles until the LAN is wanted; the heartbeat
/// exists only in the host build and does nothing on machines that were never bound.
pub fn start() {
    #[cfg(windows)]
    crate::zhidie_lan::start();
    if !config::is_incoming_only() {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(30));
        let mut interval = HEARTBEAT;
        loop {
            let token = Config::get_option(OPT_TOKEN);
            if !token.is_empty() {
                match heartbeat(&token) {
                    Ok(next) => interval = next,
                    Err(e) => log::trace!("zhidie heartbeat: {e}"),
                }
            }
            std::thread::sleep(interval);
        }
    });
    std::thread::spawn(|| loop {
        if let Err(e) = check_deadline() {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie deadline: {e}");
        }
        std::thread::sleep(Duration::from_secs(5));
    });
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn deadline() -> Option<f64> {
    Config::get_option(OPT_DEADLINE)
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
}

pub fn debug_password_h1() -> Option<Vec<u8>> {
    if !config::is_incoming_only()
        || Config::get_option(OPT_TOKEN).is_empty()
        || deadline().map_or(false, |until| until <= now_seconds())
    {
        return None;
    }
    base64::decode(Config::get_option(OPT_DEBUG_H1), base64::Variant::Original)
        .ok()
        .filter(|h1| h1.len() == 32)
}

pub fn verify_otp(verify: impl FnMut(&[u8]) -> bool) -> bool {
    let _guard = LEASE_LOCK.lock().unwrap();
    if !config::is_incoming_only()
        || Config::get_option(OPT_TOKEN).is_empty()
        || Config::get_option(OPT_SUPPORT_ALLOW) == "N"
        || deadline().map_or(false, |until| until <= now_seconds())
    {
        clear_otp();
        return false;
    }
    OTP.lock().unwrap().consume(now_seconds(), verify)
}

// Called with LEASE_LOCK held; network reporting happens after releasing it so an offline
// heartbeat cannot delay the independent deadline checker.
fn rotate_password() -> ResultType<()> {
    let password = Config::get_auto_password(PASSWORD_LEN);
    if !Config::set_permanent_password(&password) {
        bail!("rotate: password change refused");
    }
    Config::set_option(
        OPT_ROTATED.to_owned(),
        password_hash(&password, &Config::get_effective_permanent_password_salt()),
    );
    Ok(())
}

fn disconnect_sessions() {
    crate::server::CLIENT_SERVER.write().unwrap().close_connections();
    // Incoming sessions belong to the rendezvous server, not CLIENT_SERVER.
    for conn in crate::server::AUTHED_CONNS.lock().unwrap().iter() {
        if let Err(e) = conn.sender.send(crate::ipc::Data::Close) {
            log::trace!("zhidie disconnect: {e}");
        }
    }
    crate::server::clear_zhidie_sessions();
}

fn report_rotated(token: &str) -> ResultType<()> {
    let hash = Config::get_option(OPT_ROTATED);
    if hash.is_empty() {
        return Ok(());
    }
    post_json(
        "rotated",
        serde_json::json!({ "id": Config::get_id(), "token": token, "hash": hash }),
    )?;
    let _guard = LEASE_LOCK.lock().unwrap();
    if Config::get_option(OPT_ROTATED) == hash {
        Config::set_option(OPT_ROTATED.to_owned(), String::new());
    }
    Ok(())
}

fn check_deadline() -> ResultType<()> {
    let token = Config::get_option(OPT_TOKEN);
    if token.is_empty() {
        clear_otp();
        return Ok(());
    }
    {
        let _guard = LEASE_LOCK.lock().unwrap();
        if Config::get_option(OPT_SUPPORT_ALLOW) == "N" {
            clear_otp();
        }
        if !deadline().map_or(false, |until| until <= now_seconds()) {
            return Ok(());
        }
        clear_otp();
        Config::set_option(OPT_DEBUG_H1.to_owned(), String::new());
        Config::set_option(OPT_LEASE_ACTIVE.to_owned(), "N".to_owned());
        let rotation = rotate_password();
        disconnect_sessions();
        rotation?;
        Config::set_option(OPT_DEADLINE.to_owned(), String::new());
    }
    // The heartbeat reports the persisted hash, including after a restart or network outage.
    Ok(())
}

fn heartbeat(token: &str) -> ResultType<Duration> {
    let id = Config::get_id();
    // Retry an offline expiry's report before asking for new commands.
    if let Err(e) = report_rotated(token) {
        log::trace!("zhidie pending rotation: {e}");
    }
    let requested_at = now_seconds();
    let otp_used = OTP.lock().unwrap().used.clone();
    let body = serde_json::json!({ "id": id, "token": token,
        "metrics": { "active_sessions": crate::server::AUTHED_CONNS.lock().unwrap().len() },
        "build": build_number(),
        "otp_used": &otp_used,
        "salt": Config::get_effective_permanent_password_salt() });
    #[cfg(target_os = "macos")]
    let body = {
        let mut body = body;
        if let (Some(body), Some(fields)) = (body.as_object_mut(), crate::zhidie_hostmon::heartbeat_fields().as_object()) {
            body.extend(fields.clone());
        }
        body
    };
    let v = post_json("heartbeat", body)?;
    let next = Duration::from_secs(v["next"].as_i64().unwrap_or(300).clamp(10, 600) as u64);
    let revoked = v["revoked"].as_bool() == Some(true);
    #[cfg(target_os = "macos")]
    if !revoked {
        crate::zhidie_hostmon::apply(&v);
    }
    let rotate = v["rotate"].as_bool() == Some(true);
    let kick = v["kick"].as_bool() == Some(true);
    let rotated = {
        let _guard = LEASE_LOCK.lock().unwrap();
        if let Some(left) = v["lease_left"].as_f64() {
            Config::set_option(
                OPT_LEASE_ACTIVE.to_owned(),
                if !revoked && (left == -1.0 || left > 0.0) { "Y" } else { "N" }.to_owned(),
            );
            if left == -1.0 {
                Config::set_option(OPT_DEADLINE.to_owned(), String::new());
            } else if left >= 0.0 && (left > 0.0 || deadline().is_some()) {
                Config::set_option(OPT_DEADLINE.to_owned(), (requested_at + left).to_string());
            }
        }
        if v["support"].is_object() {
            let debug_h1 = if !revoked && v["support"]["allow"].as_bool() == Some(false) {
                v["support"]["debug_h1"].as_str().unwrap_or_default()
            } else {
                ""
            };
            Config::set_option(OPT_DEBUG_H1.to_owned(), debug_h1.to_owned());
            Config::set_option(
                OPT_SUPPORT_ALLOW.to_owned(),
                if !revoked && v["support"]["allow"].as_bool() == Some(false) { "N" } else { "" }.to_owned(),
            );
        }
        let due = deadline().map_or(false, |until| until <= now_seconds());
        {
            let mut otp = OTP.lock().unwrap();
            otp.replace(&v["otp"], &otp_used, now_seconds());
            if due || revoked || kick || Config::get_option(OPT_SUPPORT_ALLOW) == "N" {
                otp.entries.clear();
            }
        }
        if due || revoked {
            Config::set_option(OPT_LEASE_ACTIVE.to_owned(), "N".to_owned());
            Config::set_option(OPT_DEBUG_H1.to_owned(), String::new());
        }
        if rotate || kick || revoked || due {
            let rotation = rotate_password();
            if kick || revoked || due {
                disconnect_sessions();
            }
            rotation?;
        }
        if due {
            Config::set_option(OPT_DEADLINE.to_owned(), String::new());
        }
        rotate || kick || revoked || due
    };
    if rotated {
        report_rotated(token)?;
        log::info!("zhidie: password rotated");
    }
    if v["revoked"].as_bool() == Some(true) {
        #[cfg(target_os = "macos")]
        crate::zhidie_hostmon::apply_revoked();
        log::info!("zhidie: platform released this machine");
        Config::set_option(OPT_TOKEN.to_owned(), String::new());
        Config::set_option(OPT_DEADLINE.to_owned(), String::new());
        Config::set_option(OPT_DEBUG_H1.to_owned(), String::new());
        Config::set_option(OPT_SUPPORT_ALLOW.to_owned(), String::new());
        Config::set_option(OPT_LEASE_ACTIVE.to_owned(), String::new());
        apply_direct_network(&serde_json::Map::new());
        #[cfg(windows)]
        crate::zhidie_lan::apply_platform(&serde_json::json!({ "want": false }));
        return Ok(next);
    }
    if let Some(hosts) = v["hosts"].as_object() {
        apply_direct_network(hosts);
    }
    #[cfg(windows)]
    if v["lan"].is_object() {
        crate::zhidie_lan::apply_platform(&v["lan"]);
    }
    #[cfg(windows)]
    if v.get("update").is_some() || v.get("update_signed").is_some() {
        offer_host_update(&v["update_signed"]);
    }
    crate::zhidie_t3::heartbeat(&v["t3"]);
    Ok(next)
}

#[cfg(any(windows, test))]
const HOSTS_BEGIN: &str = "# zhidie-begin (managed by 知迭云电脑, do not edit)";
#[cfg(any(windows, test))]
const HOSTS_END: &str = "# zhidie-end";

/// A bound cloud PC sits next to the servers, so it skips the customers' HK TLS entry:
/// the platform hands out direct addresses, written to the hosts file, and raw TCP is used.
/// An empty map undoes both. Windows cloud PCs only: a Mac host keeps its network settings and
/// its /etc/hosts untouched.
#[cfg(not(windows))]
fn apply_direct_network(_hosts: &serde_json::Map<String, serde_json::Value>) {}

#[cfg(windows)]
fn apply_direct_network(hosts: &serde_json::Map<String, serde_json::Value>) {
    let ws = if hosts.is_empty() { "" } else { "N" };
    if Config::get_option(OPT_WEBSOCKET) != ws {
        Config::set_option(OPT_WEBSOCKET.to_owned(), ws.to_owned());
    }
    let block: Vec<String> = hosts
        .iter()
        .filter_map(|(name, ip)| {
            let ip = ip.as_str()?;
            let valid = ip.parse::<std::net::IpAddr>().is_ok()
                && name.ends_with(".fancr.top")
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
            valid.then(|| format!("{ip} {name}"))
        })
        .collect();
    if let Err(e) = write_hosts_block(&block) {
        log::warn!("zhidie: hosts update failed: {e}");
    }
}

#[cfg(windows)]
fn hosts_path() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
        std::path::Path::new(&root).join("System32\\drivers\\etc\\hosts")
    }
    #[cfg(not(windows))]
    {
        std::path::PathBuf::from("/etc/hosts")
    }
}

#[cfg(any(windows, test))]
fn replace_hosts_block(old: &[u8], lines: &[String]) -> ResultType<Vec<u8>> {
    let mut new = Vec::with_capacity(old.len());
    let mut inside = false;
    for raw_line in old.split_inclusive(|b| *b == b'\n') {
        let line = String::from_utf8_lossy(raw_line);
        if line.starts_with(HOSTS_BEGIN) {
            inside = true;
        } else if inside && line.starts_with(HOSTS_END) {
            inside = false;
        } else if !inside {
            new.extend_from_slice(raw_line);
        }
    }
    if inside {
        bail!("hosts 中的知迭标记缺少结束行，请手动修复 hosts 文件");
    }
    if !lines.is_empty() {
        if !new.is_empty() && !new.ends_with(b"\n") {
            new.extend_from_slice(b"\r\n");
        }
        new.extend_from_slice(HOSTS_BEGIN.as_bytes());
        for l in lines {
            new.extend_from_slice(b"\r\n");
            new.extend_from_slice(l.as_bytes());
        }
        new.extend_from_slice(b"\r\n");
        new.extend_from_slice(HOSTS_END.as_bytes());
        new.extend_from_slice(b"\r\n");
    }
    Ok(new)
}

#[cfg(windows)]
fn write_hosts_block(lines: &[String]) -> ResultType<()> {
    let path = hosts_path();
    let old = std::fs::read(&path)?;
    let new = replace_hosts_block(&old, lines)?;
    if new == old {
        return Ok(());
    }
    std::fs::write(&path, new)?;
    log::info!("zhidie: hosts updated ({} entries)", lines.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{base64, OneTimePasswords};
    use sha2::{Digest, Sha256};

    #[test]
    fn hosts_replacement_preserves_bytes_outside_managed_block() {
        let prefix = b"\xef\xbb\xbf# local \xff\r\n127.0.0.1 localhost\n\n";
        let suffix = b"# custom \xfe\n192.0.2.1 local.test  \t";
        let mut old = prefix.to_vec();
        old.extend_from_slice(format!("{}\n192.0.2.2 old.fancr.top\n{}\n",
            super::HOSTS_BEGIN, super::HOSTS_END).as_bytes());
        old.extend_from_slice(suffix);
        let lines = vec!["192.0.2.3 new.fancr.top".to_owned()];
        let mut expected = prefix.to_vec();
        expected.extend_from_slice(suffix);
        expected.extend_from_slice(format!("\r\n{}\r\n{}\r\n{}\r\n",
            super::HOSTS_BEGIN, lines[0], super::HOSTS_END).as_bytes());
        let new = super::replace_hosts_block(&old, &lines).unwrap();
        assert_eq!(new, expected);
        assert_eq!(super::replace_hosts_block(&new, &lines).unwrap(), new);
    }

    #[test]
    fn hosts_removal_preserves_unmanaged_content_exactly() {
        let old = format!("# local\r\n{}\r\n192.0.2.2 old.fancr.top\r\n{}\r\n",
            super::HOSTS_BEGIN, super::HOSTS_END);
        let mut old = old.into_bytes();
        old.extend_from_slice(b"# custom \xff\n\n  \t");
        assert_eq!(super::replace_hosts_block(&old, &[]).unwrap(),
            b"# local\r\n# custom \xff\n\n  \t".to_vec());
        let unmanaged = b"# custom \xff\r\n127.0.0.1 localhost  \t";
        assert_eq!(super::replace_hosts_block(unmanaged, &[]).unwrap(), unmanaged.to_vec());
    }

    #[test]
    fn hosts_unterminated_block_is_rejected_without_rewriting() {
        let old = format!("127.0.0.1 localhost\n{}\n192.0.2.1 local.test\n", super::HOSTS_BEGIN);
        assert!(super::replace_hosts_block(old.as_bytes(), &[]).is_err());
    }

    #[test]
    fn hash_matches_controller_storage() {
        let h1 = hbb_common::config::compute_permanent_password_h1("p@ss", "salt");
        let expect = hbb_common::sodiumoxide::base64::encode(
            h1,
            hbb_common::sodiumoxide::base64::Variant::Original,
        );
        assert_eq!(super::password_hash("p@ss", "salt"), expect);
    }

    #[test]
    fn otp_replacement_excludes_used_and_only_acknowledges_reported_prefixes() {
        let first = super::password_hash("first", "salt");
        let second = super::password_hash("second", "salt");
        let first_h1 = base64::decode(&first, base64::Variant::Original).unwrap();
        let second_h1 = base64::decode(&second, base64::Variant::Original).unwrap();
        let response = serde_json::json!([
            { "h1": first, "until": 200 }, { "h1": second, "until": 200 },
        ]);
        let mut otp = OneTimePasswords { entries: Vec::new(), used: Vec::new() };
        otp.replace(&response, &[], 100.0);
        assert!(otp.consume(100.0, |h1| h1 == first_h1.as_slice()));
        let reported = otp.used.clone();
        assert_eq!(reported, vec![first[..12].to_owned()]);
        // A second use happens after the heartbeat request captured its acknowledgement list.
        assert!(otp.consume(100.0, |h1| h1 == second_h1.as_slice()));
        otp.replace(&response, &reported, 100.0);
        assert!(!otp.consume(100.0, |_| true));
        assert_eq!(otp.used, vec![second[..12].to_owned()]);
        let reported = otp.used.clone();
        otp.replace(&serde_json::json!([]), &reported, 100.0);
        assert!(otp.used.is_empty());

        otp.replace(&response, &[], 100.0);
        otp.replace(&serde_json::json!([]), &[], 100.0);
        assert!(!otp.consume(100.0, |_| true));
    }

    #[test]
    fn otp_verifies_decoded_h1_once_and_rejects_expiry() {
        let encoded = super::password_hash("one-time", "salt");
        let h1 = base64::decode(&encoded, base64::Variant::Original).unwrap();
        let mut hash = Sha256::new();
        hash.update(&h1);
        hash.update(b"challenge");
        let password = hash.finalize();
        let response = serde_json::json!([{ "h1": encoded, "until": 200 }]);
        let mut otp = OneTimePasswords { entries: Vec::new(), used: Vec::new() };
        otp.replace(&response, &[], 100.0);
        assert!(!otp.consume(100.0, |_| false));
        assert!(otp.consume(100.0, |candidate| {
            let mut hash = Sha256::new();
            hash.update(candidate);
            hash.update(b"challenge");
            hash.finalize()[..] == password[..]
        }));
        assert!(!otp.consume(100.0, |_| true));
        otp.used.clear();
        otp.replace(&response, &[], 199.0);
        assert!(!otp.consume(200.0, |_| panic!("expired OTP reached verifier")));
    }
}

// ---- 云电脑画面上限：1920×1080、30 帧（第十一版，用户决定「1080p 30帧」）----
// Cloud PCs encode on the CPU. Applies only to a bound incoming-only Windows host, whatever
// client version connects; ordinary ZhidieDesk being controlled is unchanged.
pub const CLOUD_PC_MAX_FPS: u32 = 30;
pub const CLOUD_PC_MAX_WIDTH: usize = 1920;
pub const CLOUD_PC_MAX_HEIGHT: usize = 1080;

pub fn cloud_pc_capped() -> bool {
    cfg!(windows) && config::is_incoming_only() && !Config::get_option(OPT_TOKEN).is_empty()
}

/// Whether the controller may switch a cloud PC display to `width`×`height`.
pub fn cloud_pc_resolution_allowed(width: usize, height: usize) -> bool {
    !cloud_pc_capped() || (width <= CLOUD_PC_MAX_WIDTH && height <= CLOUD_PC_MAX_HEIGHT)
}

/// At session start: every captured display larger than 1080p switches to the largest mode
/// within 1920×1080 that keeps its aspect ratio. Not restored on disconnect (nobody sits at a
/// cloud PC); a display without such a mode is left alone and logged once.
#[cfg(windows)]
pub fn cap_cloud_pc_displays() {
    if !cloud_pc_capped() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("zhidie-cloud-pc-cap".to_owned())
        .spawn(|| {
            // Again later: a virtual display the capture plugs in (no physical one, a slow
            // driver install) may not exist yet on the first pass. The rustdesk IDD headless
            // display is 1920x1080 already, and Parallels cloud PCs keep their own adapter, so
            // this is a backstop. Displays within 1080p are skipped, so repeats are harmless.
            for wait in [0, 5, 30] {
                std::thread::sleep(std::time::Duration::from_secs(wait));
                cap_cloud_pc_displays_once();
            }
        });
}

#[cfg(windows)]
fn cap_cloud_pc_displays_once() {
    static NO_MODE: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let Ok(displays) = crate::server::display_service::try_get_displays() else {
        return;
    };
    for display in displays {
        let name = display.name();
        let Ok(current) = crate::platform::current_resolution(&name) else {
            continue;
        };
        let (width, height) = (current.width as usize, current.height as usize);
        if width == 0 || height == 0
            || (width <= CLOUD_PC_MAX_WIDTH && height <= CLOUD_PC_MAX_HEIGHT)
        {
            continue;
        }
        let target = crate::platform::resolutions(&name)
            .into_iter()
            .map(|r| (r.width as usize, r.height as usize))
            .filter(|&(w, h)| {
                w > 0 && h > 0 && w <= CLOUD_PC_MAX_WIDTH && h <= CLOUD_PC_MAX_HEIGHT
                    && w * height == h * width
            })
            .max_by_key(|&(w, h)| w * h);
        let Some((w, h)) = target else {
            let mut logged = NO_MODE.lock().unwrap();
            if !logged.contains(&name) {
                logged.push(name.clone());
                log::warn!(
                    "zhidie cloud pc: '{}' is {}x{} and offers no mode within 1920x1080 at that aspect ratio; left unchanged",
                    name, width, height
                );
            }
            continue;
        };
        let result = match crate::virtual_display_manager::rustdesk_idd::change_resolution_if_is_virtual_display(
            &name, w as _, h as _,
        ) {
            Some(true) => Ok(()),
            Some(false) => Err(anyhow!("virtual display refused the mode")),
            None => crate::platform::change_resolution(&name, w, h),
        };
        match result {
            Ok(()) => log::info!("zhidie cloud pc: '{}' {}x{} -> {}x{}", name, width, height, w, h),
            Err(e) => log::warn!("zhidie cloud pc: '{}' could not switch to {}x{}: {}", name, w, h, e),
        }
    }
}
