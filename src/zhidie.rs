// 知迭云电脑: built-in brand and server preset, applied the same way as a signed custom.txt
// but compiled into the binary, so the fork needs no custom-client signature.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::Mutex,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base::config::keys;
use hbb_common::{config, log, rendezvous_proto::ConnType, socket_client::check_port, tokio};

const BRAND: &str = include_str!("../res/zhidie/brand.json");

pub fn load() {
    let Ok(mut data) = serde_json::from_str::<HashMap<String, serde_json::Value>>(BRAND) else {
        log::error!("Failed to parse built-in brand config");
        return;
    };
    if let Some(app_name) = data.remove("app-name").and_then(|v| v.as_str().map(str::to_owned)) {
        *config::APP_NAME.write().unwrap() = app_name;
    }
    let map = |list: &'static [&'static str]| -> HashMap<String, &'static &'static str> {
        list.iter().map(|s| (s.replace('_', "-"), s)).collect()
    };
    let display = map(keys::KEYS_DISPLAY_SETTINGS);
    let local = map(keys::KEYS_LOCAL_SETTINGS);
    let settings = map(keys::KEYS_SETTINGS);
    let builtin = map(keys::KEYS_BUILDIN_SETTINGS);
    for (field, is_override) in [("default-settings", false), ("override-settings", true)] {
        if let Some(v) = data.remove(field) {
            crate::common::read_custom_client_advanced_settings(
                v,
                &display,
                &local,
                &settings,
                &builtin,
                is_override,
            );
        }
    }
    for (k, v) in data {
        if let Some(v) = v.as_str() {
            config::HARD_SETTINGS
                .write()
                .unwrap()
                .insert(k, v.to_owned());
        }
    }
}

/// Customers signal over raw TCP/UDP so hbbs sees their real address and can punch, but the
/// relayed session crosses the border, where carriers throttle unknown ports: brands with
/// `relay-over-tls` dial our relay as wss on 443 through the HK entry, like any HTTPS site.
pub fn relay_endpoint(relay_server: String) -> String {
    let over_tls = config::HARD_SETTINGS
        .read()
        .unwrap()
        .get(RELAY_OVER_TLS)
        .is_some_and(|v| v == "Y");
    if !over_tls || config::use_ws() {
        return relay_server;
    }
    match relay_server.rsplit_once(':') {
        Some((host, _)) if host.ends_with(".fancr.top") => {
            let mut entries = relay_entries();
            if !entries.iter().any(|entry| entry == host) {
                log::info!("Relay entry selected: {host} (default)");
                return format!("wss://{host}/ws/relay");
            }
            let available = filter_failed_relay_entries(
                entries.clone(),
                &FAILED_RELAY_HOSTS.lock().unwrap(),
                Instant::now(),
            );
            if !available.is_empty() {
                entries = available;
            }
            let host = if entries.iter().any(|entry| entry == host) {
                host
            } else {
                entries.first().map_or(host, String::as_str)
            };
            let saved = load_saved_relay_scores();
            let metered = metered_relays();
            let direct = direct_relay_entries();
            let (host, fresh, source) = {
                let state = RELAY_PROBES.lock().unwrap();
                let (scores, age, source) = usable_relay_scores(&state, saved, &metered, &direct);
                let host = pick_relay_host(host, &entries, &scores, age).to_owned();
                let source = if age.is_some_and(|age| age < RELAY_PROBE_MAX_AGE)
                    && scores
                        .iter()
                        .any(|(entry, score)| entry == &host && score.is_some())
                {
                    source
                } else {
                    "default"
                };
                (
                    host,
                    state
                        .finished_at
                        .is_some_and(|time| time.elapsed() < RELAY_PROBE_MAX_AGE),
                    source,
                )
            };
            if !fresh {
                probe_relay_entries();
            }
            log::info!("Relay entry selected: {host} ({source})");
            format!("wss://{host}/ws/relay")
        }
        _ => relay_server,
    }
}

// A probe score at or above this includes a failed sample or a broken back leg.
const RELAY_FAILURE_PENALTY_MS: f64 = 1500.0;
const RELAY_FAILURE_MAX_AGE: Duration = Duration::from_secs(2 * 60);
static FAILED_RELAY_HOSTS: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

pub(crate) fn note_relay_failure(endpoint: &str) -> Option<&str> {
    let host = endpoint.strip_prefix("wss://")?.strip_suffix("/ws/relay")?;
    if !host.ends_with(".fancr.top")
        || !host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
    {
        return None;
    }
    let mut hosts = FAILED_RELAY_HOSTS.lock().unwrap();
    let now = Instant::now();
    hosts.retain(|(id, time)| id != host && now.duration_since(*time) < RELAY_FAILURE_MAX_AGE);
    hosts.push((host.to_owned(), now));
    Some(host)
}

fn filter_failed_relay_entries(
    mut entries: Vec<String>,
    failed: &[(String, Instant)],
    now: Instant,
) -> Vec<String> {
    entries.retain(|entry| {
        !failed.iter().any(|(host, time)| {
            host == entry && now.duration_since(*time) < RELAY_FAILURE_MAX_AGE
        })
    });
    entries
}

pub(crate) fn retry_relay_endpoint(endpoint: &str, conn_type: ConnType) -> Option<String> {
    let failed_host = note_relay_failure(endpoint)?;
    let mut entries = relay_entries();
    if !entries.iter().any(|entry| entry == failed_host) {
        return None;
    }
    let metered = metered_relays();
    let direct = direct_relay_entries();
    let saved = load_saved_relay_scores();
    let (scores, age, _) =
        usable_relay_scores(&RELAY_PROBES.lock().unwrap(), saved, &metered, &direct);
    let bulk = matches!(
        conn_type,
        ConnType::FILE_TRANSFER | ConnType::PORT_FORWARD | ConnType::RDP
    );
    entries.retain(|entry| entry != failed_host);
    let mut entries = filter_failed_relay_entries(
        entries,
        &FAILED_RELAY_HOSTS.lock().unwrap(),
        Instant::now(),
    );
    if bulk && !unmetered_relays_unavailable(&entries, &metered, &scores) {
        entries.retain(|entry| !metered.contains(entry));
    }
    let original = entries.first()?.as_str();
    let host = pick_relay_host(original, &entries, &scores, age);
    if bulk
        && metered.iter().any(|entry| entry == host)
        && !metered.iter().any(|entry| entry == failed_host)
    {
        log::info!("All unmetered relay entries are unavailable; using metered relay {host}");
    }
    Some(format!("wss://{host}/ws/relay"))
}

/// Hosts before v11 ignore a request for a direct relay, so the controller waits only this long for
/// the host's answer before asking again on the shared relay. A v11 host answers within one round
/// trip through hbbs.
pub const DIRECT_RELAY_RESPONSE_MS: u64 = 3_000;

// A v11 host answers before dialing hbbr; bound pairing and the handshake so an unreachable
// direct relay falls back sooner than the normal 18-second read timeout.
pub const DIRECT_RELAY_SECURE_MS: u64 = 8_000;
pub const FILE_TRANSFER_RELAY_SECURE_MS: u64 = 10_000;

const DIRECT_RELAY_FAILURE_MAX_AGE: Duration = Duration::from_secs(10 * 60);
static FAILED_DIRECT_RELAY_PEERS: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

pub fn note_direct_relay_failure(peer: &str) {
    let peer = session_key(peer);
    let mut peers = FAILED_DIRECT_RELAY_PEERS.lock().unwrap();
    let now = Instant::now();
    peers.retain(|(id, time)| id != peer && now.duration_since(*time) < DIRECT_RELAY_FAILURE_MAX_AGE);
    peers.push((peer.to_owned(), now));
}

pub(crate) fn direct_relay_failed(peer: &str) -> bool {
    direct_relay_failed_at(&FAILED_DIRECT_RELAY_PEERS.lock().unwrap(), peer, Instant::now())
}

fn direct_relay_failed_at(peers: &[(String, Instant)], peer: &str, now: Instant) -> bool {
    let peer = session_key(peer);
    peers.iter().any(|(id, time)| {
        id == peer && now.duration_since(*time) < DIRECT_RELAY_FAILURE_MAX_AGE
    })
}

pub fn direct_relay(peer: &str, relay_server: &str, conn_type: ConnType) -> Option<String> {
    if direct_relay_failed(peer) {
        return None;
    }
    let over_tls = config::HARD_SETTINGS
        .read()
        .unwrap()
        .get(RELAY_OVER_TLS)
        .is_some_and(|v| v == "Y");
    if !over_tls || config::use_ws() {
        return None;
    }
    let relay_server = check_port(relay_server, config::RELAY_PORT);
    let (host, _) = relay_server.rsplit_once(':')?;
    let entries = relay_entries();
    let direct = direct_relay_entries();
    let metered = metered_relays();
    let saved = load_saved_relay_scores();
    let (scores, age, _) =
        usable_relay_scores(&RELAY_PROBES.lock().unwrap(), saved, &metered, &direct);
    let bulk = matches!(
        conn_type,
        ConnType::FILE_TRANSFER | ConnType::PORT_FORWARD | ConnType::RDP
    );
    if bulk {
        if session_relay_endpoint(peer, &relay_server).is_some() {
            return None;
        }
        let reachable = filter_failed_relay_entries(
            entries.clone(),
            &FAILED_RELAY_HOSTS.lock().unwrap(),
            Instant::now(),
        );
        if !unmetered_relays_unavailable(&reachable, &metered, &scores) {
            return None;
        }
    }
    let picked = pick_direct_relay_host(host, &entries, &direct, &scores, age);
    if bulk && picked.is_some() {
        log::info!("All unmetered relay entries are unavailable; bulk connection uses a direct relay");
    }
    picked.map(|host| format!("{host}:{}", config::RELAY_PORT))
}

pub fn is_direct_relay(relay_server: &str) -> bool {
    let relay_server = check_port(relay_server, config::RELAY_PORT);
    let Some((host, port)) = relay_server.rsplit_once(':') else {
        return false;
    };
    let Some(suffix) = host
        .strip_suffix(".fancr.top")
        .and_then(|host| host.strip_prefix("relay"))
    else {
        return false;
    };
    port == config::RELAY_PORT.to_string()
        && suffix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Bulk connections use metered entries (brand `relay-metered`, e.g.
/// DMIT) only when every unmetered entry has a failed or missing probe score.
pub fn file_relay_endpoint(relay_server: String) -> String {
    let endpoint = relay_endpoint(relay_server.clone());
    let metered = metered_relays();
    let chosen = endpoint
        .strip_prefix("wss://")
        .and_then(|rest| rest.strip_suffix("/ws/relay"));
    let (Some(chosen), Some((original, _))) = (chosen, relay_server.rsplit_once(':')) else {
        return endpoint;
    };
    let mut entries = relay_entries();
    if !metered.iter().any(|host| host == chosen) || !entries.iter().any(|host| host == chosen) {
        return endpoint;
    }
    let saved = load_saved_relay_scores();
    let direct = direct_relay_entries();
    let state = RELAY_PROBES.lock().unwrap();
    let (scores, age, _) = usable_relay_scores(&state, saved, &metered, &direct);
    let reachable = filter_failed_relay_entries(
        entries.clone(),
        &FAILED_RELAY_HOSTS.lock().unwrap(),
        Instant::now(),
    );
    if unmetered_relays_unavailable(&reachable, &metered, &scores) {
        log::info!("All unmetered relay entries are unavailable; using metered relay {chosen}");
        return endpoint;
    }
    entries.retain(|entry| !metered.contains(entry));
    let available = filter_failed_relay_entries(
        entries.clone(),
        &FAILED_RELAY_HOSTS.lock().unwrap(),
        Instant::now(),
    );
    if !available.is_empty() {
        entries = available;
    }
    let host = pick_unmetered_relay_host(original, &entries, &metered, &scores, age);
    format!("wss://{host}/ws/relay")
}

static SESSION_ENTRIES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static RELAY_CONNECTIONS: Mutex<Vec<(SocketAddr, String)>> = Mutex::new(Vec::new());

pub(crate) fn note_relay_connection(local_addr: SocketAddr, endpoint: String) {
    let mut connections = RELAY_CONNECTIONS.lock().unwrap();
    connections.retain(|(addr, _)| *addr != local_addr);
    if connections.len() >= 16 {
        connections.remove(0);
    }
    connections.push((local_addr, endpoint));
}

pub(crate) fn take_relay_endpoint(local_addr: SocketAddr) -> Option<String> {
    let mut connections = RELAY_CONNECTIONS.lock().unwrap();
    let index = connections.iter().position(|(addr, _)| *addr == local_addr)?;
    Some(connections.remove(index).1)
}

/// The shared entry a relay connection went through, if any. A file transfer whose pairing stalls
/// there is retried once on another entry.
pub(crate) fn shared_relay_connection_endpoint(local_addr: SocketAddr) -> Option<String> {
    let endpoint = RELAY_CONNECTIONS
        .lock()
        .unwrap()
        .iter()
        .find(|(addr, _)| *addr == local_addr)
        .map(|(_, endpoint)| endpoint.clone())?;
    let host = endpoint.strip_prefix("wss://")?.strip_suffix("/ws/relay")?;
    relay_entries().iter().any(|entry| entry == host).then(|| endpoint.clone())
}

pub(crate) fn is_direct_relay_connection(local_addr: SocketAddr) -> bool {
    let connections = RELAY_CONNECTIONS.lock().unwrap();
    connections
        .iter()
        .find(|(addr, _)| *addr == local_addr)
        .is_some_and(|(_, endpoint)| {
            let host = match endpoint.strip_prefix("wss://") {
                Some(rest) => rest.split('/').next().unwrap_or(rest),
                None => endpoint.rsplit_once(':').map_or(endpoint.as_str(), |(host, _)| host),
            };
            direct_relay_entries().iter().any(|entry| entry == host)
        })
}

pub fn is_metered_relay_endpoint(endpoint: Option<&str>) -> bool {
    endpoint.is_some_and(|endpoint| {
        let host = match endpoint.strip_prefix("wss://") {
            Some(rest) => rest.split('/').next().unwrap_or(rest),
            None => endpoint.rsplit_once(':').map_or(endpoint, |(host, _)| host),
        };
        metered_relays().iter().any(|metered| metered == host)
    })
}

pub fn note_session_relay(peer: &str, conn_type: ConnType, relay_endpoint: Option<&str>) {
    if conn_type != ConnType::DEFAULT_CONN {
        return;
    }
    let entry = relay_endpoint
        .and_then(|endpoint| endpoint.strip_prefix("wss://")?.strip_suffix("/ws/relay"))
        .filter(|host| {
            !metered_relays().iter().any(|metered| metered == host)
                && !direct_relay_entries().iter().any(|direct| direct == host)
        })
        .map(str::to_owned);
    let peer = session_key(peer);
    {
        let mut entries = SESSION_ENTRIES.lock().unwrap();
        entries.retain(|(id, _)| id != peer);
        if let Some(entry) = entry {
            if entries.len() >= 16 {
                entries.remove(0);
            }
            entries.push((peer.to_owned(), entry));
        }
    }
}

/// A bulk connection to a peer whose remote-desktop session runs over an unmetered
/// shared entry takes that same entry, so every connection to the peer uses one line. It picks its
/// own route when the session is on a metered or direct route, or that entry failed recently.
pub fn session_relay_endpoint(peer: &str, relay_server: &str) -> Option<String> {
    let host = relay_server.rsplit_once(':').map_or(relay_server, |(host, _)| host);
    if !host.ends_with(".fancr.top") || direct_relay_entries().iter().any(|entry| entry == host) {
        return None;
    }
    let peer = session_key(peer);
    let entry = SESSION_ENTRIES
        .lock()
        .unwrap()
        .iter()
        .find(|(id, _)| id == peer)
        .map(|(_, entry)| entry.clone())?;
    let entry = filter_failed_relay_entries(
        vec![entry],
        &FAILED_RELAY_HOSTS.lock().unwrap(),
        Instant::now(),
    )
    .pop()?;
    log::trace!("Bulk connection uses the session's relay entry {entry}");
    Some(format!("wss://{entry}/ws/relay"))
}

// The session config id may carry "@server" or a "/r" relay marker; Client::start sees the bare id.
fn session_key(id: &str) -> &str {
    id.split(|c: char| c == '@' || c == '/').next().unwrap_or(id)
}

fn unmetered_relays_unavailable(
    entries: &[String],
    metered: &[String],
    scores: &[(String, Option<f64>)],
) -> bool {
    !scores.iter().any(|(host, score)| {
        entries.contains(host)
            && !metered.contains(host)
            && score.is_some_and(|ms| ms < RELAY_FAILURE_PENALTY_MS)
    })
}

fn pick_unmetered_relay_host(
    original: &str,
    entries: &[String],
    metered: &[String],
    scores: &[(String, Option<f64>)],
    age: Option<Duration>,
) -> String {
    let unmetered: Vec<String> = entries
        .iter()
        .filter(|entry| !metered.contains(*entry))
        .cloned()
        .collect();
    let original = if unmetered.iter().any(|entry| entry == original) {
        original
    } else {
        unmetered.first().map_or(original, String::as_str)
    };
    pick_relay_host(original, &unmetered, scores, age).to_owned()
}

fn metered_relays() -> Vec<String> {
    let mut hosts: Vec<String> = config::HARD_SETTINGS
        .read()
        .unwrap()
        .get("relay-metered")
        .map(|hosts| {
            hosts
                .split(',')
                .map(str::trim)
                .filter(|host| !host.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let served = config::LocalConfig::get_option(RELAY_METERED_OPTION);
    for host in parse_relay_entries(&served).unwrap_or_default() {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    hosts
}

/// Servers can add metered entries (/zhidie/metered) on top of the built-in ones, never remove them.
fn fetch_metered_relay_entries(client: &reqwest::blocking::Client, host: &str) {
    let url = format!("https://{host}/zhidie/metered");
    match client
        .get(&url)
        .send()
        .and_then(|response| response.error_for_status())
        .and_then(|response| response.text())
    {
        Ok(body) => {
            let saved = if body.trim().is_empty() {
                String::new()
            } else if let Some(entries) = parse_relay_entries(&body) {
                entries.join(",")
            } else {
                log::trace!("Rejected metered relay list from {host}");
                return;
            };
            if config::LocalConfig::get_option(RELAY_METERED_OPTION) != saved {
                config::LocalConfig::set_option(RELAY_METERED_OPTION.to_owned(), saved);
            }
        }
        Err(err) => log::trace!("Failed to fetch metered relay list from {host}: {err}"),
    }
}

const RELAY_OVER_TLS: &str = "relay-over-tls";
const RELAY_ENTRIES_OPTION: &str = "zhidie-relay-entries";
const RELAY_DIRECT_OPTION: &str = "zhidie-relay-direct";
const RELAY_METERED_OPTION: &str = "zhidie-relay-metered";
const RELAY_PROBE_MAX_AGE: Duration = Duration::from_secs(10 * 60);
const RELAY_PROBE_WAIT: Duration = Duration::from_millis(2_500);
const BULK_RELAY_PROBE_WAIT: Duration = Duration::from_secs(8);
// A file of its own, not a LocalConfig option: every probe rewrites it, and LocalConfig is cached
// per process and stored whole, so other windows would not see it and could overwrite each other.
const RELAY_SCORES_FILE: &str = "zhidie_relay_scores";
const RELAY_SAVED_SCORES_MAX_AGE: Duration = Duration::from_secs(6 * 60 * 60);

/// Each remote window is a new process, and the probe it starts at connect often finishes after
/// the relay is chosen, so without a saved probe every new window fell back to the default entry.
/// The last probe of any process (saved below) stands in until this process has a fresh one.
fn usable_relay_scores(
    state: &RelayProbeState,
    saved: Option<Vec<(String, Option<f64>)>>,
    metered: &[String],
    direct: &[String],
) -> (Vec<(String, Option<f64>)>, Option<Duration>, &'static str) {
    let age = state.finished_at.map(|time| time.elapsed());
    if age.is_some_and(|age| age < RELAY_PROBE_MAX_AGE) {
        return (state.scores.clone(), age, "fresh");
    }
    if state.running && !state.partial.is_empty() {
        let failed = FAILED_RELAY_HOSTS.lock().unwrap().clone();
        let healthy = |host: &String| {
            !filter_failed_relay_entries(vec![host.clone()], &failed, Instant::now()).is_empty()
        };
        let unmetered_smooth = state.partial.iter().any(|(host, _, smooth)| {
            *smooth && !metered.contains(host) && !direct.contains(host) && healthy(host)
        });
        let mut scores: Vec<_> = state
            .partial
            .iter()
            .map(|(host, score, _)| (host.clone(), *score))
            .collect();
        let mut unmetered_usable = unmetered_smooth;
        for (host, score) in saved.into_iter().flatten() {
            if scores.iter().any(|(probed, _)| *probed == host) {
                continue;
            }
            unmetered_usable |= !metered.contains(&host)
                && !direct.contains(&host)
                && score.is_some_and(|ms| ms < RELAY_FAILURE_PENALTY_MS)
                && healthy(&host);
            scores.push((host, score));
        }
        if unmetered_usable {
            scores.retain(|(host, _)| !metered.contains(host));
        }
        return (scores, Some(Duration::ZERO), "partial");
    }
    match saved {
        Some(scores) => (scores, Some(Duration::ZERO), "saved"),
        None => (state.scores.clone(), age, "default"),
    }
}

fn relay_probe_ready(
    state: &RelayProbeState,
    conn_type: ConnType,
    entries: &[String],
    metered: &[String],
    direct: &[String],
    failed: &[(String, Instant)],
    now: Instant,
) -> bool {
    let bulk = matches!(
        conn_type,
        ConnType::FILE_TRANSFER | ConnType::PORT_FORWARD | ConnType::RDP
    );
    let wait = if bulk {
        BULK_RELAY_PROBE_WAIT
    } else {
        RELAY_PROBE_WAIT
    };
    !state.running
        || (!bulk
            && state
                .finished_at
                .is_some_and(|time| now.duration_since(time) < RELAY_PROBE_MAX_AGE))
        || state
            .started_at
            .is_some_and(|time| now.duration_since(time) >= wait)
        || state.partial.iter().any(|(host, score, smooth)| {
            (if bulk {
                score.is_some_and(|ms| ms < RELAY_FAILURE_PENALTY_MS)
            } else {
                *smooth
            }) && entries.contains(host)
                && !metered.contains(host)
                && !direct.contains(host)
                && !failed.iter().any(|(entry, time)| {
                    entry == host && now.duration_since(*time) < RELAY_FAILURE_MAX_AGE
                })
        })
        || (bulk
            && entries
                .iter()
                .filter(|host| !metered.contains(host) && !direct.contains(host))
                .all(|host| state.partial.iter().any(|(entry, _, _)| entry == host)))
}

pub async fn wait_for_relay_probe(peer: &str, relay_server: &str, conn_type: ConnType) {
    if matches!(
        conn_type,
        ConnType::FILE_TRANSFER | ConnType::PORT_FORWARD | ConnType::RDP
    ) && session_relay_endpoint(peer, relay_server).is_some()
    {
        return;
    }
    loop {
        let entries = relay_entries();
        let metered = metered_relays();
        let direct = direct_relay_entries();
        {
            let state = RELAY_PROBES.lock().unwrap();
            if relay_probe_ready(
                &state,
                conn_type,
                &entries,
                &metered,
                &direct,
                &FAILED_RELAY_HOSTS.lock().unwrap(),
                Instant::now(),
            ) {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn load_saved_relay_scores() -> Option<Vec<(String, Option<f64>)>> {
    let finished_at = RELAY_PROBES.lock().unwrap().finished_at;
    if finished_at.is_some_and(|time| time.elapsed() < RELAY_PROBE_MAX_AGE) {
        return None;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|now| {
            let saved = std::fs::read_to_string(config::Config::path(RELAY_SCORES_FILE)).ok()?;
            parse_saved_relay_scores(&saved, now)
        })
}

fn save_relay_scores(scores: &[(String, Option<f64>)]) {
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return;
    };
    let list = scores
        .iter()
        .filter_map(|(host, score)| score.map(|ms| format!("{host}={ms:.0}")))
        .collect::<Vec<_>>()
        .join(",");
    let path = config::Config::path(RELAY_SCORES_FILE);
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    if let Err(err) = std::fs::write(&tmp, format!("{};{list}", now.as_secs()))
        .and_then(|()| std::fs::rename(&tmp, &path))
    {
        log::trace!("Failed to save relay probe scores: {err}");
    }
}

/// "<unix secs>;host=ms,host=ms", at most RELAY_SAVED_SCORES_MAX_AGE old.
fn parse_saved_relay_scores(value: &str, now: Duration) -> Option<Vec<(String, Option<f64>)>> {
    let (time, list) = value.trim().split_once(';')?;
    let age = now.checked_sub(Duration::from_secs(time.parse().ok()?))?;
    if age > RELAY_SAVED_SCORES_MAX_AGE {
        return None;
    }
    let mut scores = Vec::new();
    for item in list.split(',').filter(|item| !item.is_empty()) {
        let (host, ms) = item.split_once('=')?;
        let ms = ms.parse::<f64>().ok().filter(|ms| ms.is_finite() && *ms >= 0.0)?;
        let mut hosts = parse_relay_entries(host)?;
        if hosts.len() != 1 {
            return None;
        }
        scores.push((hosts.pop()?, Some(ms)));
    }
    Some(scores)
}

struct RelayProbeState {
    running: bool,
    started_at: Option<Instant>,
    partial: Vec<(String, Option<f64>, bool)>,
    finished_at: Option<Instant>,
    scores: Vec<(String, Option<f64>)>,
}

struct RelayProbeGuard;

impl Drop for RelayProbeGuard {
    fn drop(&mut self) {
        RELAY_PROBES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .running = false;
    }
}

static RELAY_PROBES: Mutex<RelayProbeState> = Mutex::new(RelayProbeState {
    running: false,
    started_at: None,
    partial: Vec::new(),
    finished_at: None,
    scores: Vec::new(),
});

fn relay_entries() -> Vec<String> {
    parse_relay_entries(&config::LocalConfig::get_option(RELAY_ENTRIES_OPTION))
        .unwrap_or_else(builtin_relay_entries)
}

fn builtin_relay_entries() -> Vec<String> {
    config::HARD_SETTINGS
        .read()
        .unwrap()
        .get("relay-entries")
        .map(|entries| {
            entries
                .split(',')
                .map(str::trim)
                .filter(|host| !host.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn direct_relay_entries() -> Vec<String> {
    let saved = config::LocalConfig::get_option(RELAY_DIRECT_OPTION);
    // LocalConfig removes empty values, so "none" preserves an explicitly empty remote list.
    if saved == "none" {
        return Vec::new();
    }
    let mut entries = parse_relay_entries(&saved).unwrap_or_else(|| {
        config::HARD_SETTINGS
            .read()
            .unwrap()
            .get("relay-direct")
            .and_then(|entries| parse_relay_entries(entries))
            .unwrap_or_default()
    });
    entries.retain(|host| is_direct_relay(host));
    entries
}

fn parse_relay_entries(value: &str) -> Option<Vec<String>> {
    let mut entries = Vec::new();
    for host in value
        .trim()
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|host| !host.is_empty())
    {
        if host.len() > 253
            || !host.ends_with(".fancr.top")
            || !host
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
        {
            return None;
        }
        if !entries.iter().any(|entry| entry == host) {
            entries.push(host.to_owned());
            if entries.len() > 16 {
                return None;
            }
        }
    }
    if entries.is_empty() {
        None
    } else {
        Some(entries)
    }
}

/// Ranks by samples 2-4 only: the first also pays the TCP and TLS handshakes, so it would rank
/// entries by handshake time. A failure in any sample still costs 1500 ms.
fn relay_probe_score(samples: &[Option<f64>; 4]) -> Option<f64> {
    let mut successes: Vec<_> = samples[1..].iter().filter_map(|sample| *sample).collect();
    successes.sort_by(f64::total_cmp);
    let max = *successes.last()?;
    let count = successes.len();
    let median = if count % 2 == 0 {
        (successes[count / 2 - 1] + successes[count / 2]) / 2.0
    } else {
        successes[count / 2]
    };
    let failures = samples.iter().filter(|sample| sample.is_none()).count();
    Some(median + (max - median) / 2.0 + 1500.0 * failures as f64)
}

fn pick_relay_host<'a>(
    original: &'a str,
    entries: &'a [String],
    scores: &[(String, Option<f64>)],
    age: Option<Duration>,
) -> &'a str {
    if !entries.iter().any(|entry| entry == original)
        || !age.is_some_and(|age| age < RELAY_PROBE_MAX_AGE)
    {
        return original;
    }
    let mut best = original;
    let mut best_score = f64::INFINITY;
    for entry in entries {
        if let Some(score) = scores
            .iter()
            .find(|(host, _)| host == entry)
            .and_then(|(_, score)| *score)
        {
            if score < best_score {
                best = entry;
                best_score = score;
            }
        }
    }
    best
}

fn pick_direct_relay_host<'a>(
    original: &str,
    entries: &[String],
    direct: &'a [String],
    scores: &[(String, Option<f64>)],
    age: Option<Duration>,
) -> Option<&'a str> {
    if !entries.iter().any(|entry| entry == original)
        || !age.is_some_and(|age| age < RELAY_PROBE_MAX_AGE)
    {
        return None;
    }
    let score = |entry: &String| {
        scores
            .iter()
            .find(|(host, _)| host == entry)
            .and_then(|(_, score)| *score)
    };
    let mut best_score = entries.iter().filter_map(score).min_by(f64::total_cmp)?;
    let mut best = None;
    for entry in direct {
        if let Some(score) = score(entry) {
            if score < best_score {
                best = Some(entry.as_str());
                best_score = score;
            }
        }
    }
    best
}

/// Smooth means 1080p at 30 fps without stalls, judged on samples 2-4 (the first also pays the
/// handshakes, so it only has to succeed). Scrolling and video push 1080p30 past 5 Mbit/s, so the
/// 64 KB body must arrive within 105 ms of the headers. The headers take about one round trip,
/// held to the 150 ms the video QoS treats as a good delay.
const RELAY_SMOOTH_HEADERS_MS: f64 = 150.0;
const RELAY_SMOOTH_BODY_MS: f64 = 105.0;

/// Each sample is (ms until the response headers, ms until the whole body).
fn relay_probe_smooth(samples: &[Option<(f64, f64)>; 4]) -> bool {
    samples.iter().all(Option::is_some)
        && samples[1..].iter().flatten().all(|(headers, total)| {
            *headers <= RELAY_SMOOTH_HEADERS_MS && total - headers <= RELAY_SMOOTH_BODY_MS
        })
}

#[derive(Default)]
struct RelayProbe {
    score: Option<f64>,
    smooth: bool,
    samples: String,
}

fn probe_relay_entry(host: &str) -> RelayProbe {
    let client = match reqwest::blocking::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            log::trace!("Failed to build relay probe client for {host}: {err}");
            return RelayProbe::default();
        }
    };
    let url = format!("https://{host}/zhidie/probe");
    let mut samples = [None; 4];
    let mut failures = 0;
    for sample in &mut samples {
        let start = Instant::now();
        let mut headers = 0.0;
        match client.get(&url).send().and_then(|response| {
            headers = start.elapsed().as_secs_f64() * 1000.0;
            response.bytes()
        }) {
            Ok(_) => {
                *sample = Some((headers, start.elapsed().as_secs_f64() * 1000.0));
                failures = 0;
            }
            Err(err) => {
                failures += 1;
                log::trace!("Relay probe failed for {host}: {err}");
            }
        }
        if failures == 2 {
            break;
        }
    }
    let back_leg = if failures < 2 && samples.iter().any(Option::is_some) {
        fetch_relay_back_leg(&client, host)
    } else {
        0.0
    };
    let end_to_end = samples
        .map(|sample| sample.map(|(headers, total)| (headers + back_leg, total + back_leg)));
    RelayProbe {
        score: relay_probe_score(&end_to_end.map(|sample| sample.map(|(_, total)| total))),
        smooth: relay_probe_smooth(&end_to_end),
        samples: format!(
            "{} back {back_leg:.0}",
            samples
                .iter()
                .map(|sample| match sample {
                    Some((headers, total)) => format!("{headers:.0}+{:.0}", total - headers),
                    None => "x".to_owned(),
                })
                .collect::<Vec<_>>()
                .join(" ")
        ),
    }
}

/// The probe only times the customer's half of a route. Each server publishes the other half at
/// /zhidie/backleg: ms from its relay to the cloud PCs (through sg1 for shared entries), so a
/// direct route wins only when the whole path is shorter. Servers without it (404) count as 0; one
/// that cannot answer costs as much as a failed probe sample.
fn fetch_relay_back_leg(client: &reqwest::blocking::Client, host: &str) -> f64 {
    let url = format!("https://{host}/zhidie/backleg");
    match client
        .get(&url)
        .send()
        .and_then(|response| response.error_for_status())
        .and_then(|response| response.text())
    {
        Ok(body) => parse_relay_back_leg(&body).unwrap_or_else(|| {
            log::trace!("Rejected relay back leg from {host}");
            1500.0
        }),
        Err(err) if err.status() == Some(reqwest::StatusCode::NOT_FOUND) => 0.0,
        Err(err) => {
            log::trace!("Failed to fetch relay back leg from {host}: {err}");
            1500.0
        }
    }
}

fn parse_relay_back_leg(body: &str) -> Option<f64> {
    body.trim()
        .parse::<f64>()
        .ok()
        .filter(|ms| (0.0..=5000.0).contains(ms))
}

fn fetch_relay_entries(candidates: &[String]) -> Option<Vec<String>> {
    let client = match reqwest::blocking::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            log::trace!("Failed to build relay entry list client: {err}");
            return None;
        }
    };
    for host in candidates {
        let url = format!("https://{host}/zhidie/entries");
        match client.get(&url).send().and_then(|response| response.text()) {
            Ok(body) => {
                if let Some(entries) = parse_relay_entries(&body) {
                    let saved = entries.join(",");
                    if config::LocalConfig::get_option(RELAY_ENTRIES_OPTION) != saved {
                        config::LocalConfig::set_option(RELAY_ENTRIES_OPTION.to_owned(), saved);
                    }
                    fetch_direct_relay_entries(&client, host);
                    fetch_metered_relay_entries(&client, host);
                    return Some(entries);
                }
                log::trace!("Rejected relay entry list from {host}");
            }
            Err(err) => log::trace!("Failed to fetch relay entry list from {host}: {err}"),
        }
    }
    None
}

fn fetch_direct_relay_entries(client: &reqwest::blocking::Client, host: &str) {
    let url = format!("https://{host}/zhidie/direct");
    match client
        .get(&url)
        .send()
        .and_then(|response| response.error_for_status())
        .and_then(|response| response.text())
    {
        Ok(body) => {
            let saved = if body.trim().is_empty() {
                "none".to_owned()
            } else if let Some(entries) = parse_relay_entries(&body) {
                entries.join(",")
            } else {
                log::trace!("Rejected direct relay list from {host}");
                return;
            };
            if config::LocalConfig::get_option(RELAY_DIRECT_OPTION) != saved {
                config::LocalConfig::set_option(RELAY_DIRECT_OPTION.to_owned(), saved);
            }
        }
        Err(err) => log::trace!("Failed to fetch direct relay list from {host}: {err}"),
    }
}

pub fn probe_relay_entries() {
    let over_tls = config::HARD_SETTINGS
        .read()
        .unwrap()
        .get(RELAY_OVER_TLS)
        .is_some_and(|v| v == "Y");
    if !over_tls || config::use_ws() {
        return;
    }
    let mut candidates = Vec::new();
    for host in builtin_relay_entries().into_iter().chain(relay_entries()) {
        if !candidates.contains(&host) {
            candidates.push(host);
        }
    }
    if candidates.len() < 2 && direct_relay_entries().is_empty() {
        return;
    }
    {
        let mut state = RELAY_PROBES.lock().unwrap();
        if state.running
            || state
                .finished_at
                .is_some_and(|time| time.elapsed() < Duration::from_secs(30))
        {
            return;
        }
        state.running = true;
        state.started_at = Some(Instant::now());
        state.partial.clear();
    }
    if let Err(err) = thread::Builder::new().spawn(move || {
        let _guard = RelayProbeGuard;
        let mut entries = fetch_relay_entries(&candidates).unwrap_or(candidates);
        for host in direct_relay_entries() {
            if !entries.contains(&host) {
                entries.push(host);
            }
        }
        let metered = metered_relays();
        let direct = direct_relay_entries();
        let workers: Vec<_> = entries
            .into_iter()
            .map(|host| {
                let probe_host = host.clone();
                let worker = thread::Builder::new().spawn(move || {
                    let probe = probe_relay_entry(&probe_host);
                    RELAY_PROBES.lock().unwrap().partial.push((
                        probe_host,
                        probe.score,
                        probe.smooth,
                    ));
                    probe
                });
                (host, worker)
            })
            .collect();
        let mut scores: Vec<_> = workers
            .into_iter()
            .map(|(host, worker)| {
                let probe = match worker {
                    Ok(worker) => match worker.join() {
                        Ok(probe) => probe,
                        Err(_) => {
                            log::trace!("Relay probe worker panicked for {host}");
                            RelayProbe::default()
                        }
                    },
                    Err(err) => {
                        log::trace!("Failed to start relay probe worker for {host}: {err}");
                        RelayProbe::default()
                    }
                };
                (host, probe)
            })
            .collect();
        let summary = scores
            .iter()
            .map(|(host, probe)| match probe.score {
                Some(score) if probe.smooth => {
                    format!("{host} -> {score:.1} ms smooth [{}]", probe.samples)
                }
                Some(score) => format!("{host} -> {score:.1} ms [{}]", probe.samples),
                None => format!("{host} -> unusable [{}]", probe.samples),
            })
            .collect::<Vec<_>>()
            .join(", ");
        if scores
            .iter()
            .any(|(host, probe)| probe.smooth && !metered.contains(host) && !direct.contains(host))
        {
            scores.retain(|(host, _)| !metered.contains(host));
        }
        let scores: Vec<_> = scores
            .into_iter()
            .map(|(host, probe)| (host, probe.score))
            .collect();
        save_relay_scores(&scores);
        {
            let mut state = RELAY_PROBES.lock().unwrap();
            state.scores = scores;
            state.finished_at = Some(Instant::now());
        }
        log::info!("Relay entry probes: {summary}");
    }) {
        RELAY_PROBES.lock().unwrap().running = false;
        log::trace!("Failed to start relay entry probes: {err}");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn partial_relay_scores_are_used_before_saved_scores() {
        let entries = vec![
            "relay.fancr.top".to_owned(),
            "relay-dmit.fancr.top".to_owned(),
        ];
        let direct = vec!["relay-dmitd.fancr.top".to_owned()];
        let metered = vec![entries[1].clone(), direct[0].clone()];
        let saved = vec![(entries[0].clone(), Some(80.0))];
        let mut state = super::RelayProbeState {
            running: true,
            started_at: Some(super::Instant::now()),
            partial: vec![
                (entries[1].clone(), Some(56.0), true),
                (direct[0].clone(), Some(40.0), true),
            ],
            finished_at: Some(super::Instant::now() - super::RELAY_PROBE_MAX_AGE),
            scores: saved.clone(),
        };
        let (scores, age, source) = super::usable_relay_scores(&state, None, &metered, &direct);
        assert_eq!(
            scores,
            vec![
                (entries[1].clone(), Some(56.0)),
                (direct[0].clone(), Some(40.0))
            ]
        );
        assert_eq!(age, Some(super::Duration::ZERO));
        assert_eq!(source, "partial");
        assert_eq!(
            super::pick_relay_host(&entries[0], &entries, &scores, age),
            entries[1]
        );
        assert_eq!(
            super::pick_direct_relay_host(&entries[0], &entries, &direct, &scores, age),
            Some(direct[0].as_str())
        );
        let (scores, age, _) =
            super::usable_relay_scores(&state, Some(saved.clone()), &metered, &direct);
        assert_eq!(scores, saved);
        assert_eq!(
            super::pick_relay_host(&entries[0], &entries, &scores, age),
            entries[0]
        );
        state.partial.clear();
        let (scores, _, source) =
            super::usable_relay_scores(&state, Some(saved.clone()), &metered, &direct);
        assert_eq!(scores, saved);
        assert_eq!(source, "saved");
    }

    #[test]
    fn smooth_shared_partial_scores_exclude_metered_relays() {
        let entries = vec![
            "relay.fancr.top".to_owned(),
            "relay-dmit.fancr.top".to_owned(),
        ];
        let direct = vec!["relay-dmitd.fancr.top".to_owned()];
        let metered = vec![entries[1].clone(), direct[0].clone()];
        let mut state = super::RelayProbeState {
            running: true,
            started_at: Some(super::Instant::now()),
            partial: vec![
                (entries[0].clone(), Some(100.0), true),
                (entries[1].clone(), Some(56.0), true),
                (direct[0].clone(), Some(40.0), true),
            ],
            finished_at: None,
            scores: vec![(entries[0].clone(), Some(200.0))],
        };
        let (scores, age, _) = super::usable_relay_scores(&state, None, &metered, &direct);
        assert_eq!(
            super::pick_relay_host(&entries[0], &entries, &scores, age),
            entries[0]
        );
        assert_eq!(
            super::pick_direct_relay_host(&entries[0], &entries, &direct, &scores, age),
            None
        );
        state.finished_at = Some(super::Instant::now());
        let (scores, _, source) = super::usable_relay_scores(&state, None, &metered, &direct);
        assert_eq!(scores, state.scores);
        assert_eq!(source, "fresh");
    }

    #[test]
    fn bulk_probe_waits_for_unmetered_results_or_eight_seconds() {
        use super::{ConnType, Duration, Instant};
        let now = Instant::now();
        let entries = vec![
            "relay.fancr.top".to_owned(),
            "relay-sg.fancr.top".to_owned(),
            "relay-dmit.fancr.top".to_owned(),
        ];
        let metered = vec![entries[2].clone()];
        let mut state = super::RelayProbeState {
            running: true,
            started_at: Some(now),
            partial: vec![(entries[2].clone(), Some(20.0), true)],
            finished_at: Some(now),
            scores: Vec::new(),
        };
        let ready =
            |state: &super::RelayProbeState, conn_type, failed: &[(String, Instant)], elapsed| {
                super::relay_probe_ready(
                    state,
                    conn_type,
                    &entries,
                    &metered,
                    &[],
                    failed,
                    now + Duration::from_millis(elapsed),
                )
            };
        for conn_type in [
            ConnType::FILE_TRANSFER,
            ConnType::PORT_FORWARD,
            ConnType::RDP,
        ] {
            assert!(!ready(&state, conn_type, &[], 2_500));
            assert!(ready(&state, conn_type, &[], 8_000));
        }
        state.finished_at = None;
        assert!(ready(&state, ConnType::DEFAULT_CONN, &[], 2_500));
        state.partial.push((entries[0].clone(), Some(100.0), true));
        assert!(ready(&state, ConnType::RDP, &[], 0));
        let failed = vec![(entries[0].clone(), now)];
        for conn_type in [ConnType::DEFAULT_CONN, ConnType::RDP] {
            assert!(!ready(&state, conn_type, &failed, 0));
        }
        state.partial.push((entries[1].clone(), None, false));
        assert!(ready(&state, ConnType::RDP, &failed, 0));
        state.partial.truncate(1);
        state.running = false;
        assert!(ready(&state, ConnType::RDP, &failed, 0));
    }

    #[test]
    fn bulk_connections_reuse_the_sessions_unmetered_entry() {
        use super::ConnType;
        super::config::HARD_SETTINGS.write().unwrap().insert(
            "relay-metered".to_owned(),
            "relay-dmit.fancr.top,relay-dmitd.fancr.top".to_owned(),
        );
        let sg = "wss://relay-sg.fancr.top/ws/relay";
        super::note_session_relay("entry-test", ConnType::DEFAULT_CONN, Some(sg));
        assert_eq!(
            super::session_relay_endpoint("entry-test/r", "relay.fancr.top:21117").as_deref(),
            Some(sg)
        );
        super::note_session_relay(
            "entry-test",
            ConnType::DEFAULT_CONN,
            Some("wss://relay-dmit.fancr.top/ws/relay"),
        );
        assert_eq!(
            super::session_relay_endpoint("entry-test", "relay.fancr.top:21117"),
            None
        );
    }

    #[test]
    fn metered_relay_endpoints_include_direct_relays() {
        super::config::HARD_SETTINGS.write().unwrap().insert(
            "relay-metered".to_owned(),
            "relay-dmit.fancr.top,relay-dmitd.fancr.top".to_owned(),
        );
        for endpoint in [
            "wss://relay-dmit.fancr.top/ws/relay",
            "relay-dmitd.fancr.top:21117",
        ] {
            assert!(
                super::is_metered_relay_endpoint(Some(endpoint)),
                "{endpoint}"
            );
        }
        for endpoint in [
            None,
            Some("wss://relay-sg.fancr.top/ws/relay"),
            Some("relay-dmitd.fancr.top.evil.com:21117"),
        ] {
            assert!(!super::is_metered_relay_endpoint(endpoint), "{endpoint:?}");
        }
    }

    #[test]
    fn direct_relay_selection_requires_a_better_fresh_score_for_a_shared_host() {
        let entries = vec!["relay.fancr.top".to_owned(), "relay-sg.fancr.top".to_owned()];
        let direct = vec!["relay-dmitd.fancr.top".to_owned(), "relay2.fancr.top".to_owned()];
        let fresh = Some(super::RELAY_PROBE_MAX_AGE - super::Duration::from_nanos(1));
        for (first, second, expected) in [
            (Some(40.0), Some(50.0), Some(direct[0].as_str())),
            (Some(50.0), Some(40.0), Some(direct[1].as_str())),
            (Some(60.0), Some(90.0), None),
            (Some(70.0), Some(90.0), None),
            (None, None, None),
        ] {
            let scores = vec![
                (entries[0].clone(), Some(80.0)),
                (entries[1].clone(), Some(60.0)),
                (direct[0].clone(), first),
                (direct[1].clone(), second),
            ];
            assert_eq!(
                super::pick_direct_relay_host(&entries[0], &entries, &direct, &scores, fresh),
                expected
            );
        }
        let scores = vec![
            (entries[0].clone(), Some(80.0)),
            (entries[1].clone(), Some(60.0)),
            (direct[0].clone(), Some(40.0)),
        ];
        for age in [
            None,
            Some(super::RELAY_PROBE_MAX_AGE),
            Some(super::RELAY_PROBE_MAX_AGE + super::Duration::from_secs(1)),
        ] {
            assert_eq!(
                super::pick_direct_relay_host(&entries[0], &entries, &direct, &scores, age),
                None
            );
        }
        assert_eq!(
            super::pick_direct_relay_host("other.fancr.top", &entries, &direct, &scores, fresh),
            None
        );
        assert_eq!(
            super::pick_direct_relay_host(&entries[0], &entries, &[], &scores, fresh),
            None
        );
        assert_eq!(
            super::pick_direct_relay_host(&entries[0], &entries, &direct, &[], fresh),
            None
        );
    }

    #[test]
    fn direct_relay_failure_is_remembered_for_only_that_peer_and_its_aliases() {
        assert!(!super::direct_relay_failed("direct-relay-failure-test"));
        super::note_direct_relay_failure("direct-relay-failure-test/r@rd.example.com");
        for peer in [
            "direct-relay-failure-test",
            "direct-relay-failure-test/r",
            "direct-relay-failure-test@rd.example.com",
        ] {
            assert!(super::direct_relay_failed(peer), "{peer}");
        }
        assert!(!super::direct_relay_failed("direct-relay-unaffected-test"));
    }

    #[test]
    fn direct_relay_failure_expires_after_ten_minutes() {
        let failed_at = super::Instant::now();
        let peers = vec![("expiry-test".to_owned(), failed_at)];
        let expires_at = failed_at + super::DIRECT_RELAY_FAILURE_MAX_AGE;
        assert!(super::direct_relay_failed_at(
            &peers,
            "expiry-test/r@rd.example.com",
            expires_at - super::Duration::from_nanos(1),
        ));
        assert!(!super::direct_relay_failed_at(&peers, "expiry-test", expires_at));
        assert!(!super::direct_relay_failed_at(
            &peers,
            "expiry-test",
            expires_at + super::Duration::from_secs(1),
        ));
    }

    #[test]
    fn saved_relay_scores_stand_in_only_while_recent_and_well_formed() {
        let now = super::Duration::from_secs(1_000_000);
        let saved = super::parse_saved_relay_scores(
            "990000;relay.fancr.top=575,relay-dmit.fancr.top=22",
            now,
        );
        let saved = saved.unwrap();
        let entries = vec!["relay.fancr.top".to_owned(), "relay-dmit.fancr.top".to_owned()];
        let picked = super::pick_relay_host(
            "relay.fancr.top",
            &entries,
            &saved,
            Some(super::Duration::ZERO),
        );
        assert_eq!(picked, "relay-dmit.fancr.top");
        for value in [
            "970000;relay.fancr.top=20",
            "990000;relay.example.com=20",
            "990000;relay.fancr.top=NaN",
            "relay.fancr.top=20",
        ] {
            assert_eq!(super::parse_saved_relay_scores(value, now), None, "{value}");
        }
    }

    #[test]
    fn relay_probe_is_smooth_only_without_failures_or_slow_samples() {
        let fast = Some((60.0, 120.0));
        assert!(super::relay_probe_smooth(&[Some((1800.0, 1900.0)), fast, fast, fast]));
        assert!(!super::relay_probe_smooth(&[None, fast, fast, fast]));
        // Quick headers, but the 64 KB body took 150 ms (about 3.5 Mbit/s).
        assert!(!super::relay_probe_smooth(&[fast, fast, Some((60.0, 210.0)), fast]));
        assert!(!super::relay_probe_smooth(&[fast, Some((200.0, 230.0)), fast, fast]));
    }

    #[test]
    fn relay_probe_score_leaves_out_the_handshake_sample() {
        let score = super::relay_probe_score(&[Some(1900.0), Some(200.0), Some(210.0), Some(220.0)]);
        assert_eq!(score, Some(215.0));
    }

    #[test]
    fn direct_relay_validates_addresses_and_excludes_file_transfer() {
        for address in [
            "relay-dmitd.fancr.top:21117",
            "relay-dmitd.fancr.top",
            "relay.fancr.top",
        ] {
            assert!(super::is_direct_relay(address), "{address}");
        }
        for address in [
            "relay-dmitd.fancr.top:443",
            "relay-dmitd.fancr.top:21118",
            "relay-dmitd.example.com:21117",
            "relay-dmitd.fancr.top.evil.com:21117",
            "other.fancr.top:21117",
            "relay.foo.fancr.top:21117",
            "relay_DMIT.fancr.top:21117",
            "wss://relay-dmitd.fancr.top:21117",
        ] {
            assert!(!super::is_direct_relay(address), "{address}");
        }
        assert_eq!(
            super::direct_relay(
                "direct-relay-file-test",
                "relay.fancr.top:21117",
                super::ConnType::FILE_TRANSFER,
            ),
            None
        );
    }

    #[test]
    fn file_transfer_relay_skips_metered_entries() {
        let entries = vec![
            "relay.fancr.top".to_owned(),
            "relay-sg.fancr.top".to_owned(),
            "relay-dmit.fancr.top".to_owned(),
        ];
        let metered = vec!["relay-dmit.fancr.top".to_owned()];
        let scores = vec![
            (entries[0].clone(), Some(80.0)),
            (entries[1].clone(), Some(60.0)),
            (entries[2].clone(), Some(20.0)),
        ];
        let age = Some(super::Duration::from_secs(1));
        assert_eq!(
            super::pick_relay_host(&entries[0], &entries, &scores, age),
            entries[2]
        );
        assert_eq!(
            super::pick_unmetered_relay_host(&entries[0], &entries, &metered, &scores, age),
            entries[1]
        );
    }

    #[test]
    fn metered_relay_requires_all_unmetered_scores_to_be_unusable() {
        let entries = vec![
            "relay.fancr.top".to_owned(),
            "relay-sg.fancr.top".to_owned(),
            "relay-dmit.fancr.top".to_owned(),
        ];
        let metered = vec![entries[2].clone()];
        let mut scores = vec![(entries[2].clone(), Some(20.0))];
        assert!(super::unmetered_relays_unavailable(&entries, &metered, &[]));
        assert!(super::unmetered_relays_unavailable(&entries, &metered, &scores));
        scores.extend([(entries[0].clone(), None), (entries[1].clone(), None)]);
        assert!(super::unmetered_relays_unavailable(&entries, &metered, &scores));
        scores[1].1 = Some(5000.0);
        assert!(super::unmetered_relays_unavailable(&entries, &metered, &scores));
        scores[2].1 = Some(300.0);
        assert!(!super::unmetered_relays_unavailable(&entries, &metered, &scores));
        assert_eq!(
            super::pick_unmetered_relay_host(
                &entries[2],
                &entries,
                &metered,
                &scores,
                Some(super::Duration::ZERO),
            ),
            entries[1]
        );
    }

    #[test]
    fn failed_relay_host_is_skipped_for_two_minutes() {
        let entries = vec!["relay.fancr.top".to_owned(), "relay-sg.fancr.top".to_owned()];
        let failed_at = super::Instant::now();
        let failed = vec![(entries[0].clone(), failed_at)];
        let expires_at = failed_at + super::RELAY_FAILURE_MAX_AGE;
        assert_eq!(
            super::filter_failed_relay_entries(
                entries.clone(),
                &failed,
                expires_at - super::Duration::from_nanos(1),
            ),
            vec![entries[1].clone()]
        );
        assert_eq!(
            super::filter_failed_relay_entries(entries.clone(), &failed, expires_at),
            entries
        );
    }

    #[test]
    fn brand_config_is_valid_json() {
        let v: serde_json::Value = serde_json::from_str(super::BRAND).unwrap();
        assert!(v["app-name"].as_str().is_some_and(|s| s.is_ascii()));
    }

    #[test]
    fn relay_back_leg_accepts_only_a_plain_millisecond_value() {
        assert_eq!(super::parse_relay_back_leg("36\n"), Some(36.0));
        assert_eq!(super::parse_relay_back_leg("42.5"), Some(42.5));
        for body in ["", "-1", "NaN", "9000", "<html>404</html>"] {
            assert_eq!(super::parse_relay_back_leg(body), None, "{body}");
        }
    }

    #[test]
    fn builtin_direct_relays_are_valid_and_metered() {
        let v: serde_json::Value = serde_json::from_str(super::BRAND).unwrap();
        // The host build swaps in brand-host.json, which carries no relay lists: hosts never dial out.
        let Some(direct) = v["relay-direct"].as_str() else {
            return;
        };
        let direct = super::parse_relay_entries(direct).unwrap();
        let metered = v["relay-metered"].as_str().unwrap();
        for host in direct {
            assert!(super::is_direct_relay(&host), "{host}");
            assert!(metered.split(',').any(|m| m.trim() == host), "{host}");
        }
    }

    #[test]
    fn relay_goes_over_tls_only_for_our_relay_hosts() {
        super::config::HARD_SETTINGS
            .write()
            .unwrap()
            .insert(super::RELAY_OVER_TLS.to_owned(), "Y".to_owned());
        let map = |s: &str| super::relay_endpoint(s.to_owned());
        let ours = map("relay.fancr.top:21117");
        assert!(ours.starts_with("wss://relay") && ours.ends_with(".fancr.top/ws/relay"), "{ours}");
        assert_eq!(map("43.160.221.131:21117"), "43.160.221.131:21117");
        assert_eq!(map("relay.example.com:21117"), "relay.example.com:21117");
    }

    #[test]
    fn relay_selection_uses_lowest_score_and_entry_order_for_ties() {
        let entries = vec!["relay.fancr.top".to_owned(), "relay2.fancr.top".to_owned()];
        let slow = super::relay_probe_score(&[Some(10.0), None, Some(20.0), None]);
        let fast = super::relay_probe_score(&[Some(40.0), Some(10.0), Some(20.0), Some(30.0)]);
        assert_eq!(slow, Some(3020.0));
        assert_eq!(fast, Some(25.0));
        assert_eq!(super::relay_probe_score(&[None; 4]), None);
        let scores = vec![(entries[0].clone(), slow), (entries[1].clone(), fast)];
        let age = Some(super::Duration::from_secs(1));
        assert_eq!(
            super::pick_relay_host(&entries[0], &entries, &scores, age),
            entries[1]
        );
        let tied = vec![(entries[1].clone(), fast), (entries[0].clone(), fast)];
        assert_eq!(
            super::pick_relay_host(&entries[1], &entries, &tied, age),
            entries[0]
        );
    }

    #[test]
    fn relay_selection_keeps_original_without_fresh_usable_scores() {
        let entries = vec!["relay.fancr.top".to_owned(), "relay2.fancr.top".to_owned()];
        let scores = vec![(entries[1].clone(), Some(10.0))];
        for age in [None, Some(super::Duration::from_secs(600))] {
            assert_eq!(
                super::pick_relay_host(&entries[0], &entries, &scores, age),
                entries[0]
            );
        }
        let unusable = vec![(entries[0].clone(), None), (entries[1].clone(), None)];
        assert_eq!(
            super::pick_relay_host(
                &entries[1],
                &entries,
                &unusable,
                Some(super::Duration::from_secs(1))
            ),
            entries[1]
        );
    }

    #[test]
    fn relay_selection_leaves_unlisted_hosts_unchanged() {
        let entries = vec!["relay.fancr.top".to_owned(), "relay2.fancr.top".to_owned()];
        let scores = vec![(entries[1].clone(), Some(10.0))];
        for host in ["other.fancr.top", "relay.example.com", "43.160.221.131"] {
            assert_eq!(
                super::pick_relay_host(host, &entries, &scores, Some(super::Duration::from_secs(1))),
                host
            );
        }
    }

    #[test]
    fn relay_entry_list_parses_separators_and_deduplicates() {
        let entries = vec![
            "relay.fancr.top".to_owned(),
            "relay2.fancr.top".to_owned(),
            "relay-sg.fancr.top".to_owned(),
        ];
        assert_eq!(
            super::parse_relay_entries(
                " \trelay.fancr.top,\nrelay2.fancr.top \r\nrelay-sg.fancr.top\t relay.fancr.top,, "
            ),
            Some(entries)
        );
        assert_eq!(
            super::parse_relay_entries("relay.fancr.top"),
            Some(vec!["relay.fancr.top".to_owned()])
        );
        let sixteen = (0..16)
            .map(|i| format!("relay{i}.fancr.top"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(super::parse_relay_entries(&sixteen).is_some());
    }

    #[test]
    fn relay_entry_list_rejects_invalid_hosts_and_sizes() {
        for value in [
            "",
            " ,\n\t",
            "relay.fancr.top,relay.example.com",
            "Relay.fancr.top",
            "reláy.fancr.top",
            "relay.fancr.top:443",
            "https://relay.fancr.top",
        ] {
            assert!(super::parse_relay_entries(value).is_none(), "{value:?}");
        }
        let seventeen = (0..17)
            .map(|i| format!("relay{i}.fancr.top"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(super::parse_relay_entries(&seventeen).is_none());
        let too_long = format!("{}.fancr.top", "a".repeat(244));
        assert!(super::parse_relay_entries(&too_long).is_none());
    }
}
