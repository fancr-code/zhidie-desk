//! One-time connection links. Tickets, passwords and relay grants stay in memory only.

use hbb_common::config::Config;
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const INVALID_LINK: &str = "链接无效或已过期";
const REDEEM_BUSY: &str = "上一条连接链接正在处理，请稍候再试";
const WAIT_TIMEOUT: &str = "等待被控端响应超时，请稍后重试";
type GrantTable = HashMap<String, (String, u64)>;
static GRANTS: OnceLock<Mutex<GrantTable>> = OnceLock::new();
static STATUS: Mutex<Status> = Mutex::new(Status {
    state: "idle",
    id: String::new(),
    name: String::new(),
    password: String::new(),
    error: String::new(),
    code: "",
});

#[derive(Default)]
struct Status {
    state: &'static str,
    id: String,
    name: String,
    password: String,
    error: String,
    code: &'static str,
}

impl Status {
    fn begin_redeem(&mut self) -> Result<(), &'static str> {
        if matches!(self.state, "redeeming" | "waiting") {
            return Err(REDEEM_BUSY);
        }
        *self = Self { state: "redeeming", ..Self::default() };
        Ok(())
    }

    fn take_json(&mut self) -> String {
        let password = std::mem::take(&mut self.password);
        serde_json::json!({
            "state": self.state, "id": self.id, "name": self.name,
            "password": password, "error": self.error, "code": self.code,
        }).to_string()
    }
}

#[derive(serde::Deserialize)]
struct Redemption {
    id: String,
    name: String,
    password: String,
    grant: String,
    grant_expires: u64,
}

fn valid_ticket(ticket: &str) -> bool {
    ticket.len() == 43
        && ticket.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn redeem_url(api: &str) -> Option<url::Url> {
    if !api.bytes().all(|byte| byte > 32 && byte < 127) || api.contains('\\') {
        return None;
    }
    let mut url = url::Url::parse(api).ok()?;
    let host = url.host_str()?;
    if url.scheme() != "https"
        || !(host == "fancr.top" || host.ends_with(".fancr.top"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.set_path("/zhidie/go/redeem");
    Some(url)
}

pub fn redeem(ticket: String) -> String {
    if !valid_ticket(&ticket) {
        return INVALID_LINK.to_owned();
    }
    if let Err(message) = STATUS.lock().unwrap().begin_redeem() {
        return message.to_owned();
    }
    if std::thread::Builder::new().name("zhidie-go".to_owned()).spawn(move || {
        if let Err(error) = redeem_ticket(&ticket) {
            let mut status = STATUS.lock().unwrap();
            status.state = "failed";
            status.error = error;
        }
    }).is_err() {
        let error = "无法启动连接，请稍后重试".to_owned();
        let mut status = STATUS.lock().unwrap();
        status.state = "failed";
        status.error = error.clone();
        return error;
    }
    String::new()
}

pub fn status() -> String {
    STATUS.lock().unwrap().take_json()
}

fn redeem_ticket(ticket: &str) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(90);
    let api = crate::get_api_server(
        Config::get_option("api-server"),
        Config::get_option("custom-rendezvous-server"),
    );
    let url = redeem_url(&api).ok_or_else(|| "连接链接仅支持知迭平台 HTTPS 服务".to_owned())?;
    let client = crate::hbbs_http::create_anonymous_http_client()
        .map_err(|_| "连接平台失败，请检查网络设置".to_owned())?;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(WAIT_TIMEOUT.to_owned());
        }
        STATUS.lock().unwrap().state = "redeeming";
        let response = crate::zhidie_api::send(client.post(url.clone())
            .timeout(remaining)
            .json(&serde_json::json!({ "t": ticket })))
            .map_err(|_| "连接平台失败，请稍后重试".to_owned())?;
        let code = response.status();
        if code == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err("操作太频繁，请稍后再试".to_owned());
        }
        let body = response.json::<serde_json::Value>().map_err(|_| INVALID_LINK.to_owned())?;
        if code == reqwest::StatusCode::FORBIDDEN && body["code"] == "password_change_required" {
            *STATUS.lock().unwrap() = Status {
                state: "failed",
                error: "请先修改初始密码".to_owned(),
                code: "password_change_required",
                ..Status::default()
            };
            return Ok(());
        }
        if code == reqwest::StatusCode::ACCEPTED {
            STATUS.lock().unwrap().state = "waiting";
            let wait = Duration::from_secs(body["wait"].as_u64().unwrap_or(5).clamp(1, 10));
            std::thread::sleep(wait.min(deadline.saturating_duration_since(Instant::now())));
            continue;
        }
        if code != reqwest::StatusCode::OK {
            return Err(body["error"].as_str().filter(|error| !error.is_empty())
                .unwrap_or(INVALID_LINK).to_owned());
        }
        let reply: Redemption = serde_json::from_value(body).map_err(|_| INVALID_LINK.to_owned())?;
        if reply.id.is_empty() || reply.password.is_empty() {
            return Err(INVALID_LINK.to_owned());
        }
        {
            let now = now_seconds();
            let mut grants = GRANTS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
            grants.retain(|_, (_, expires)| *expires > now);
            if !reply.grant.is_empty() && reply.grant_expires > now {
                grants.insert(reply.id.clone(), (reply.grant, reply.grant_expires));
            } else {
                grants.remove(&reply.id);
            }
        }
        *STATUS.lock().unwrap() = Status {
            state: "ready", id: reply.id, name: reply.name,
            password: reply.password, ..Status::default()
        };
        return Ok(());
    }
}

fn now_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn lookup_grant(grants: &mut GrantTable, peer: &str, now: u64) -> Option<String> {
    grants.retain(|_, (_, expires)| *expires > now);
    grants.get(peer).map(|(grant, _)| grant.clone())
}

/// Short-lived relay grant for this peer, independent of login or host build type.
pub fn relay_grant(peer: &str) -> Option<String> {
    let mut grants = GRANTS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
    lookup_grant(&mut grants, peer, now_seconds())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_tickets_and_fixed_platform_endpoint() {
        assert!(valid_ticket(&"A".repeat(43)));
        assert!(valid_ticket(&format!("{}_-9", "a".repeat(40))));
        for ticket in ["a".repeat(42), "a".repeat(44), format!("{}=", "a".repeat(42)),
            format!("{}+", "a".repeat(42)), format!("{}\n", "a".repeat(42)), "中".repeat(43)]
        {
            assert!(!valid_ticket(&ticket));
        }
        for api in ["https://fancr.top", "https://rdapi.fancr.top/"] {
            assert_eq!(redeem_url(api).unwrap().path(), "/zhidie/go/redeem");
        }
        for api in ["http://rdapi.fancr.top", "https://fancr.top.evil.test", "https://evilfancr.top",
            "https://user:password@rdapi.fancr.top", "https://rdapi.fancr.top:8443",
            "https://rdapi.fancr.top/?t=secret", "https://rdapi.fancr.top/#secret"]
        {
            assert!(redeem_url(api).is_none());
        }
    }

    #[test]
    fn grants_are_peer_scoped_reusable_and_pruned_at_expiry() {
        let mut grants = HashMap::from([
            ("123".to_owned(), ("zg1.test".to_owned(), 200)),
            ("456".to_owned(), ("zg1.old".to_owned(), 100)),
        ]);
        assert_eq!(lookup_grant(&mut grants, "123", 100).as_deref(), Some("zg1.test"));
        assert_eq!(lookup_grant(&mut grants, "123", 199).as_deref(), Some("zg1.test"));
        assert_eq!(lookup_grant(&mut grants, "other", 199), None);
        assert_eq!(lookup_grant(&mut grants, "123", 200), None);
        assert!(grants.is_empty());
    }

    #[test]
    fn another_link_reports_busy_until_redemption_finishes() {
        for state in ["redeeming", "waiting"] {
            let mut status = Status { state, ..Status::default() };
            assert_eq!(status.begin_redeem(), Err("上一条连接链接正在处理，请稍候再试"));
            let reply: serde_json::Value = serde_json::from_str(&status.take_json()).unwrap();
            assert_eq!(reply["state"], state);
        }
        for state in ["ready", "failed"] {
            let mut status = Status { state, error: INVALID_LINK.to_owned(), ..Status::default() };
            assert_eq!(status.begin_redeem(), Ok(()));
            let reply: serde_json::Value = serde_json::from_str(&status.take_json()).unwrap();
            assert_eq!(reply["state"], "redeeming");
            assert_eq!(reply["error"], "");
        }
    }

    #[test]
    fn status_delivers_password_only_once() {
        let mut status = Status {
            state: "ready", id: "123".to_owned(), password: "one-time".to_owned(),
            ..Status::default()
        };
        let first: serde_json::Value = serde_json::from_str(&status.take_json()).unwrap();
        let second: serde_json::Value = serde_json::from_str(&status.take_json()).unwrap();
        assert_eq!(first["password"], "one-time");
        assert_eq!(second["password"], "");
        assert_eq!(second["state"], "ready");
        assert_eq!(second["id"], "123");
    }
}
