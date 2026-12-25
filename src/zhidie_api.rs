//! Only the dial address changes. Requests, including probes, keep the original authority.
use hbb_common::{
    anyhow::{anyhow, bail},
    config::{self, Config},
    tokio, ResultType,
};
use reqwest::{
    blocking::{Client, Request, RequestBuilder, Response},
    header::{CONTENT_TYPE, HOST as HOST_HEADER},
    Method, StatusCode, Url,
};
use serde_json::{json, Value};
use std::{
    net::{SocketAddr, ToSocketAddrs},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

const HOST: &str = "rdapi.fancr.top";
const RECENT: Duration = Duration::from_secs(60);
// A request that must not be repeated hangs until its deadline if the route has just died, so
// check the route again unless it worked moments ago.
const RECENT_ONCE: Duration = Duration::from_secs(10);
const COOLDOWN: Duration = Duration::from_secs(60);
// Slow mobile networks need several round trips, some of them twice.
const CONNECT: Duration = Duration::from_secs(3);
const FIRST_TRY: Duration = Duration::from_secs(8);
const DNS_RETRY: Duration = Duration::from_secs(10);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(12);

struct Site {
    client: Client,
    // Wall clock: Instant stops while a Mac sleeps, and a dead route would still look recent.
    last: Mutex<Option<(SystemTime, bool)>>,
}

struct Routes([Site; 2]);

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Health {
    Recent,
    Unknown,
    Failed,
}

fn configured(url: &Url) -> Option<[String; 2]> {
    if url.scheme() != "https"
        || url.host_str() != Some(HOST)
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || Config::get_socks().is_some()
        || crate::get_builtin_option(base::config::keys::OPTION_USE_RAW_TCP_FOR_API) == "Y"
    {
        return None;
    }
    let settings = config::HARD_SETTINGS.read().unwrap();
    crate::zhidie::parse_signal_sites(settings.get("api-sites").map(String::as_str))
        .map(|names| names.map(str::to_owned))
}

pub(super) fn enabled(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|url| configured(&url))
        .is_some()
}

// rustdesk-api v2 acknowledges these writes with Success("") instead of an empty body.
pub(super) fn is_audit_receipt(url: &str, status: u16, body: &str) -> bool {
    status == 200
        && body.trim() == r#"{"code":0,"message":"success","data":""}"#
        && matches!(
            url.strip_prefix("https://")
                .and_then(|s| s.strip_prefix(HOST)),
            Some("/api/audit/conn" | "/api/audit/file")
        )
}

// Resolve both aliases together so the next heartbeat can switch even with DNS down.
fn routes(names: [String; 2], budget: Duration) -> ResultType<Option<Arc<Routes>>> {
    static CACHE: Mutex<Option<(Instant, [SocketAddr; 2], Arc<Routes>)>> = Mutex::new(None);
    if let Some((when, _, sites)) = CACHE.lock().unwrap().as_ref() {
        // Keep the known addresses during failover; a DNS refresh can wait.
        if when.elapsed() < Duration::from_secs(600)
            || sites
                .0
                .iter()
                .filter(|s| s.health() == Health::Failed)
                .count()
                == 1
        {
            return Ok(Some(Arc::clone(sites)));
        }
    }
    // One login can come through here twice before it reaches the original path.
    static DNS_FAILED: Mutex<Option<Instant>> = Mutex::new(None);
    let keep_known = || {
        *DNS_FAILED.lock().unwrap() = Some(Instant::now());
        CACHE.lock().unwrap().as_mut().map(|(when, _, sites)| {
            *when = Instant::now();
            Arc::clone(sites)
        })
    };
    let cached_addrs = || -> Option<[SocketAddr; 2]> {
        let a = crate::zhidie::cached_resolved_addrs(&names[0])?
            .into_iter()
            .find(SocketAddr::is_ipv4)?;
        let b = crate::zhidie::cached_resolved_addrs(&names[1])?
            .into_iter()
            .find(SocketAddr::is_ipv4)?;
        Some([a, b])
    };
    let [a, b] = if let Some(pair) = cached_addrs() {
        pair
    } else {
        if DNS_FAILED.lock().unwrap().is_some_and(|when| when.elapsed() < DNS_RETRY) {
            return Ok(None);
        }
        let deadline = Instant::now() + (budget / 3).min(Duration::from_secs(4));
        let (tx, rx) = mpsc::channel();
        for (i, name) in names.into_iter().enumerate() {
            let tx = tx.clone();
            std::thread::Builder::new()
                .name("zhidie-api-dns".into())
                .spawn(move || {
                    let addr = (name.as_str(), 443)
                        .to_socket_addrs()
                        .ok()
                        .and_then(|mut addrs| addrs.find(SocketAddr::is_ipv4));
                    // The caller may have exhausted its DNS budget.
                    let _ = tx.send((i, addr));
                })?;
        }
        let mut addrs = [None; 2];
        for _ in 0..2 {
            let Ok((i, Some(addr))) =
                rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            else {
                return Ok(keep_known());
            };
            addrs[i] = Some(addr);
        }
        let [Some(a), Some(b)] = addrs else {
            return Ok(None);
        };
        [a, b]
    };
    if a == b {
        return Ok(None);
    }
    let mut cache = CACHE.lock().unwrap();
    if let Some((when, addrs, sites)) = cache.as_mut() {
        if *addrs == [a, b] {
            *when = Instant::now();
            return Ok(Some(Arc::clone(sites)));
        }
    }
    let sites = Arc::new(Routes::new([a, b])?);
    *cache = Some((Instant::now(), [a, b], Arc::clone(&sites)));
    Ok(Some(sites))
}

impl Site {
    fn new(addr: SocketAddr) -> ResultType<Self> {
        let client = Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .user_agent("Mozilla/5.0")
            .connect_timeout(CONNECT)
            .resolve(HOST, addr)
            .build()?;
        Ok(Self {
            client,
            last: Mutex::new(None),
        })
    }

    fn health(&self) -> Health {
        match *self.last.lock().unwrap() {
            Some((when, true)) if within(when, RECENT) => Health::Recent,
            Some((when, false)) if within(when, COOLDOWN) => Health::Failed,
            _ => Health::Unknown,
        }
    }

    fn record(&self, started: SystemTime, success: bool) {
        let mut last = self.last.lock().unwrap();
        // A long poll tells nothing about the route after a newer request has finished.
        let now = SystemTime::now();
        // A record from the future means the clock was set back since.
        if !last.is_some_and(|(when, _)| when > started && when <= now) {
            *last = Some((now, success));
        }
    }

    fn ready(&self, url: &Url, budget: Duration, recent: Duration) -> bool {
        if matches!(*self.last.lock().unwrap(), Some((when, true)) if within(when, recent)) {
            return true;
        }
        let started = SystemTime::now();
        let mut probe = url.clone();
        probe.set_path("/zhidie/health");
        probe.set_query(None);
        probe.set_fragment(None);
        let ok = self
            .client
            .get(probe)
            .timeout(budget.min(CONNECT))
            .send()
            // The platform also answers 503 with ok:false, for one while the LAN control server is
            // down. Logins still work then, so any reply of its own proves the route.
            .is_ok_and(|r| r.json::<Value>().is_ok_and(|v| v["ok"].is_boolean()));
        self.record(started, ok);
        ok
    }
}

fn within(when: SystemTime, limit: Duration) -> bool {
    when.elapsed().is_ok_and(|age| age < limit)
}

fn replayable(request: &Request) -> bool {
    request.method() == Method::GET
        || (request.method() == Method::POST
            && matches!(
                request.url().path(),
                "/api/heartbeat"
                    | "/zhidie/heartbeat"
                    | "/zhidie/connect/known"
                    | "/zhidie/connect/session"
                    | "/zhidie/lan/servers"
                    | "/zhidie/agent/install-status"
                    | "/zhidie/agent/host-package"
                    | "/zhidie/t3/privacy-owner"
                    | "/zhidie/t3/privacy-log"
                    | "/zhidie/t3/desktop"
                    | "/zhidie/t3/lan-ip"
                    | "/zhidie/update/check"
            ))
}

// Platform errors (including 502 and 503) are JSON. A gateway error still cannot
// tell us whether the upstream committed a write before losing its reply.
fn gateway(response: &Response) -> bool {
    matches!(response.status().as_u16(), 502..=504)
        && !response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.to_ascii_lowercase().contains("json"))
}

impl Routes {
    fn new([a, b]: [SocketAddr; 2]) -> ResultType<Self> {
        Ok(Self([Site::new(a)?, Site::new(b)?]))
    }

    /// `None` when nothing was sent, so the caller can still use the original path. Its longer
    /// timeouts and system proxy serve networks where neither site answers a probe in time.
    fn execute<T>(
        &self,
        request: &Request,
        resign: impl Fn(&mut Request) -> ResultType<()>,
        read: impl Fn(Response) -> ResultType<T>,
    ) -> ResultType<Option<T>> {
        let budget = request.timeout().copied().unwrap_or(DEFAULT_TIMEOUT);
        let deadline = Instant::now() + budget;
        let retry = replayable(request);
        let recent = if retry { RECENT } else { RECENT_ONCE };
        let [a, b] = &self.0;
        if a.health() == Health::Failed && b.health() == Health::Failed {
            return Ok(None);
        }
        let order = if b.health() < a.health() {
            [b, a]
        } else {
            [a, b]
        };
        let mut previous = None;
        for (index, site) in order.into_iter().enumerate() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let probe_budget = if index == 0 {
                remaining / 4
            } else {
                remaining / 2
            };
            if probe_budget.is_zero() || !site.ready(request.url(), probe_budget, recent) {
                continue;
            }
            let mut next = request
                .try_clone()
                .ok_or_else(|| anyhow!("unsupported API body"))?;
            if previous.is_some() {
                resign(&mut next)?;
            }
            let started = SystemTime::now();
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            *next.timeout_mut() = Some(if index == 0 && retry {
                (remaining / 2).min(FIRST_TRY)
            } else if retry {
                remaining
            } else {
                // The platform may act on it just before a shortened deadline, and it is never resent.
                budget
            });
            next.headers_mut().remove(HOST_HEADER);
            let (result, failed) = match site.client.execute(next) {
                Err(error) if error.is_connect() => {
                    site.record(started, false);
                    continue;
                }
                Err(error) => (Err(error.without_url().into()), true),
                Ok(response) => {
                    let gateway = gateway(&response);
                    let success = response.status().is_success();
                    let result = read(response);
                    let failed = gateway || (success && result.is_err());
                    (result, failed)
                }
            };
            site.record(started, !failed);
            if !(retry && failed) || index == 1 {
                return result.map(Some);
            }
            previous = Some(result);
        }
        previous.transpose()
    }
}

fn dispatch<T>(
    routes: Option<&Routes>,
    client: Client,
    mut request: Request,
    resign: impl Fn(&mut Request) -> ResultType<()>,
    read: impl Fn(Response) -> ResultType<T>,
) -> ResultType<T> {
    if let Some(routes) = routes {
        let started = Instant::now();
        if let Some(value) = routes.execute(&request, resign, &read)? {
            return Ok(value);
        }
        if let Some(timeout) = request.timeout_mut() {
            *timeout = timeout.saturating_sub(started.elapsed());
        }
    }
    read(client.execute(request)?)
}

pub(super) fn send_with<T>(
    builder: RequestBuilder,
    resign: impl Fn(&mut Request) -> ResultType<()>,
    read: impl Fn(Response) -> ResultType<T>,
) -> ResultType<T> {
    let (client, request) = builder.build_split();
    let mut request = request?;
    let sites = if let Some(names) = configured(request.url()) {
        let started = Instant::now();
        let budget = request.timeout().copied().unwrap_or(DEFAULT_TIMEOUT);
        let sites = routes(names, budget)?;
        *request.timeout_mut() = Some(budget.saturating_sub(started.elapsed()));
        sites
    } else {
        None
    };
    dispatch(sites.as_deref(), client, request, resign, read)
}

pub(super) fn send(builder: RequestBuilder) -> ResultType<Response> {
    send_with(builder, |_| Ok(()), Ok)
}

fn platform<T>(
    url: &str,
    timeout: Duration,
    build: impl FnOnce(&Client) -> ResultType<RequestBuilder>,
    read: impl Fn(Response) -> ResultType<T>,
) -> ResultType<Option<T>> {
    let Some(names) = configured(&Url::parse(url)?) else {
        return Ok(None);
    };
    let started = Instant::now();
    let Some(sites) = routes(names, timeout)? else {
        return Ok(None);
    };
    let request = build(&sites.0[0].client)?
        .timeout(timeout.saturating_sub(started.elapsed()))
        .build()?;
    sites.execute(&request, |_| Ok(()), read)
}

fn http(
    url: &str,
    method: &str,
    body: Option<String>,
    header: &str,
    timeout: Duration,
) -> ResultType<Option<String>> {
    platform(
        url,
        timeout,
        |client| {
            let method = Method::from_bytes(method.to_ascii_uppercase().as_bytes())?;
            if !matches!(
                method,
                Method::GET | Method::POST | Method::PUT | Method::DELETE
            ) {
                bail!("unsupported API method");
            }
            let mut builder = client.request(method, url);
            for (key, value) in
                serde_json::from_str::<std::collections::HashMap<String, String>>(header)?
            {
                builder = builder.header(key, value);
            }
            if let Some(body) = body {
                builder = builder.body(body);
            }
            Ok(builder)
        },
        |r| {
            let headers: serde_json::Map<_, _> = r
                .headers()
                .iter()
                .map(|(k, v)| (k.to_string(), json!(v.to_str().unwrap_or_default())))
                .collect();
            Ok(
                json!({"status_code": r.status().as_u16(), "headers": headers, "body": r.text()?})
                    .to_string(),
            )
        },
    )
}

// Empty means no request was attempted. Any error after selection is terminal for Dart.
#[cfg(any(feature = "flutter", target_os = "android", target_os = "ios"))]
pub(super) fn flutter_request(
    url: String,
    method: String,
    body: Option<String>,
    header: String,
    secs: i32,
) -> String {
    match http(
        &url,
        &method,
        body,
        &header,
        Duration::from_secs(secs.clamp(1, 30) as u64),
    ) {
        Ok(value) => value.unwrap_or_default(),
        Err(_) => "{}".to_owned(),
    }
}

pub(super) async fn http_async(
    url: &str,
    method: &str,
    body: Option<&str>,
    header: &str,
) -> ResultType<Option<String>> {
    if !enabled(url) {
        return Ok(None);
    }
    let (url, method, body, header) = (
        url.to_owned(),
        method.to_owned(),
        body.map(str::to_owned),
        header.to_owned(),
    );
    tokio::task::spawn_blocking(move || http(&url, &method, body, &header, DEFAULT_TIMEOUT)).await?
}

pub(super) async fn post(url: &str, body: &str, header: &str) -> ResultType<Option<(u16, String)>> {
    if !enabled(url) {
        return Ok(None);
    }
    let (url, body, header) = (url.to_owned(), body.to_owned(), header.to_owned());
    tokio::task::spawn_blocking(move || {
        platform(
            &url,
            DEFAULT_TIMEOUT,
            |client| {
                let mut builder = client
                    .post(&url)
                    .header(CONTENT_TYPE, "application/json")
                    .body(body);
                if let Some((name, value)) = header.split_once(": ") {
                    builder = builder.header(name, value);
                }
                Ok(builder)
            },
            |r| Ok((r.status().as_u16(), r.text()?)),
        )
    })
    .await?
}

pub(super) async fn grant(
    url: String,
    token: &str,
    body: Value,
) -> ResultType<(StatusCode, Value)> {
    let timeout = Duration::from_secs(15);
    if enabled(&url) {
        let (target, auth, payload) = (url.clone(), token.to_owned(), body.clone());
        let routed = tokio::task::spawn_blocking(move || {
            platform(
                &target,
                timeout,
                |client| Ok(client.post(&target).bearer_auth(auth).json(&payload)),
                |r| Ok((r.status(), r.json()?)),
            )
        })
        .await??;
        if let Some(reply) = routed {
            return Ok(reply);
        }
    }
    let request = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()?
        .post(url)
        .bearer_auth(token)
        .json(&body);
    let response = Box::pin(request.send()).await.map_err(|e| e.without_url())?;
    Ok((response.status(), response.json().await?))
}

#[cfg(test)]
mod tests;
