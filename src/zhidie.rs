// 知迭云电脑: built-in brand and server preset, applied the same way as a signed custom.txt
// but compiled into the binary, so the fork needs no custom-client signature.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    io::{self, ErrorKind},
    net::{SocketAddr, ToSocketAddrs},
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base::config::keys;
use hbb_common::{
    anyhow, config, log,
    protobuf::Message as _,
    rendezvous_proto::{rendezvous_message, ConnType, RendezvousMessage},
    socket_client::{check_port, connect_tcp},
    thiserror, tokio, ResultType, Stream,
};

const BRAND: &str = include_str!("../res/zhidie/brand.json");

pub(crate) mod reroute;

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

/// 知迭云电脑 client (not the 被控端, which core_main handles itself) only runs installed:
/// double-clicking any copy other than the installed exe opens the installer, whatever the file
/// is called and whether or not an older version is installed (the installer then reinstalls
/// over it). The download is named `ZhidieDesk-<version>.exe`, and a browser renames a second
/// download to `… (1).exe`, so the upstream "name ends with install.exe" test never matches it.
///
/// Only a start with no arguments at all counts. `--noinstall` (kept for support and the
/// elevation flow; the installer no longer offers it), `--update`, `--tray`, `--elevate`,
/// `--connect` and every other argument keep their meaning. A build with installation disabled
/// is left exactly as it was.
#[cfg(windows)]
pub fn client_copy_opens_installer() -> bool {
    opens_installer(
        std::env::args_os().len(),
        config::is_incoming_only(),
        config::is_disable_installation(),
        is_installed_exe,
    )
}

#[cfg(windows)]
pub(crate) fn is_installed_exe() -> bool {
    crate::platform::is_cur_exe_the_installed() || cur_exe_is_installed_file()
}

// The installed exe started through a short (8.3) path or a junction compares unequal as text;
// opening the installer there would reinstall from the very directory it deletes first.
#[cfg(windows)]
fn cur_exe_is_installed_file() -> bool {
    let (_, _, _, exe) = crate::platform::windows::get_install_info();
    match (
        std::env::current_exe().and_then(std::fs::canonicalize),
        std::fs::canonicalize(exe),
    ) {
        (Ok(current), Ok(installed)) => current.as_os_str().eq_ignore_ascii_case(installed.as_os_str()),
        _ => false,
    }
}

#[cfg(any(windows, test))]
fn opens_installer(
    argc: usize,
    incoming_only: bool,
    installation_disabled: bool,
    is_installed_exe: impl FnOnce() -> bool,
) -> bool {
    argc <= 1 && !incoming_only && !installation_disabled && !is_installed_exe()
}

#[cfg(windows)]
pub(crate) fn portable_cleanup_commands(
    app_name: &str,
    current_exe: &std::path::Path,
    silent: bool,
    validate: fn(&str) -> hbb_common::ResultType<()>,
    local: Option<&std::path::Path>,
    verify_source: bool,
) -> String {
    if silent || config::is_incoming_only() {
        return String::new();
    }
    let Some(local) = local else {
        log::warn!("Cannot locate LocalAppData for portable cleanup");
        return String::new();
    };
    portable_cleanup_in(local, app_name, current_exe, validate, verify_source)
        .unwrap_or_else(|err| {
            log::warn!("Skipping portable cleanup: {err}");
            String::new()
        })
}

#[cfg(any(windows, test))]
fn portable_cleanup_in(
    local: &std::path::Path,
    app_name: &str,
    current_exe: &std::path::Path,
    validate: impl Fn(&str) -> hbb_common::ResultType<()>,
    verify_source: bool,
) -> std::io::Result<String> {
    let app = app_name.to_lowercase();
    let prefix = format!("{app}-");
    let is_portable_name = |name: &str| {
        name == app
            || name
                .strip_prefix(&prefix)
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    };
    let current = current_exe.canonicalize()?;
    // A delegated install takes LocalAppData from the caller's token: a similarly named
    // folder outside it is not an extraction root.
    let derived = current.parent().and_then(|dir| {
        let name = dir.file_name()?.to_str()?;
        dir.parent().filter(|_| is_portable_name(name))
    });
    if verify_source && derived != Some(local.canonicalize()?.as_path()) {
        return Ok(String::new());
    }
    let mut commands = String::new();
    for entry in std::fs::read_dir(local)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !is_portable_name(name) {
            continue;
        }
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        // Only an extraction the package shell wrote (its meta.toml and our exe), never a user's
        // own directory with a similar name.
        let ours = std::fs::read_to_string(path.join("meta.toml"))
            .is_ok_and(|meta| meta.lines().any(|line| line.starts_with("timestamp = ")))
            && path.join(format!("{app_name}.exe")).is_file();
        if !ours {
            continue;
        }
        let Some(dir) = path.to_str() else { continue };
        if let Err(err) = validate(dir) {
            log::warn!("Skipping invalid portable directory: {err}");
            continue;
        }
        let canonical = match path.canonicalize() {
            Ok(path) => path,
            Err(err) => {
                log::warn!("Cannot resolve portable directory {dir}: {err}");
                continue;
            }
        };
        if current
            .ancestors()
            .any(|p| p.as_os_str().eq_ignore_ascii_case(canonical.as_os_str()))
        {
            continue;
        }
        commands.push_str(&format!("\nif exist \"{dir}\" rmdir /s /q \"{dir}\""));
    }
    Ok(commands)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn migrate_peer_codec_preference_once() {
    if crate::platform::is_root()
        || config::is_incoming_only()
        || std::env::args().skip(1).any(|arg| {
            arg.starts_with("--") && !matches!(arg.as_str(), "--no-server" | "--noinstall")
        })
        || config::LocalConfig::get_option(keys::OPTION_ZHIDIE_PEER_CODEC_AV1_MIGRATED) == "Y"
    {
        return;
    }
    if let Err(err) = thread::Builder::new()
        .name("zhidie-peer-codec-migration".to_owned())
        .spawn(|| {
            for (id, _, path) in config::PeerConfig::get_vec_id_modified_time_path(&None) {
                // PeerConfig::load returns defaults on failure; never save those over a broken file.
                let readable = std::fs::read_to_string(&path)
                    .map_err(hbb_common::anyhow::Error::from)
                    .and_then(|data| {
                        hbb_common::toml::from_str::<config::PeerConfig>(&data).map_err(Into::into)
                    });
                if let Err(err) = readable {
                    hbb_common::throttled_log!(
                        Duration::from_secs(5),
                        warn,
                        "Zhidie peer codec migration: failed to read peer '{}': {}",
                        id,
                        err
                    );
                    continue;
                }
                let mut peer = config::PeerConfig::load(&id);
                if migrate_peer_codec_preference(&mut peer.options) {
                    peer.store(&id);
                }
            }
            config::LocalConfig::set_option(
                keys::OPTION_ZHIDIE_PEER_CODEC_AV1_MIGRATED.to_owned(),
                "Y".to_owned(),
            );
        })
    {
        log::warn!("Zhidie peer codec migration: failed to start: {err}");
    }
}

#[cfg(any(not(any(target_os = "android", target_os = "ios")), test))]
fn migrate_peer_codec_preference(options: &mut HashMap<String, String>) -> bool {
    if options
        .get(keys::OPTION_CODEC_PREFERENCE)
        .is_some_and(|codec| codec != "auto")
    {
        return false;
    }
    options.insert(keys::OPTION_CODEC_PREFERENCE.to_owned(), "av1".to_owned());
    true
}

mod signal_sites;
pub(crate) use signal_sites::{configured as signal_sites, parse_signal_sites, SignalSites};

const SIGNAL_WSS_DURATION: Duration = Duration::from_secs(30 * 60);
static SIGNAL_WSS_SINCE: Mutex<Option<Instant>> = Mutex::new(None);

fn signal_wss_since(server: &str) -> &'static Mutex<Option<Instant>> {
    signal_sites()
        .and_then(|sites| sites.wss_since(server))
        .unwrap_or(&SIGNAL_WSS_SINCE)
}

fn signal_host(server: &str) -> Option<&str> {
    let (host, port) = server.rsplit_once(':')?;
    (matches!(port, "21116" | "21115")
        && host.ends_with(".fancr.top")
        && host.split('.').all(|label| {
            !label.is_empty() && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && !config::use_ws())
    .then_some(host)
}

pub(crate) fn signal_wss_endpoint(server: &str) -> Option<String> {
    signal_host(server).map(|host| format!("wss://{host}/ws/id"))
}

fn signal_endpoint_at(server: &str, age: Option<Duration>) -> Cow<'_, str> {
    if age.is_some_and(|age| age < SIGNAL_WSS_DURATION) {
        if let Some(endpoint) = signal_wss_endpoint(server) {
            return Cow::Owned(endpoint);
        }
    }
    Cow::Borrowed(server)
}

fn signal_endpoint(server: &str) -> Cow<'_, str> {
    let since = *signal_wss_since(server).lock().unwrap();
    signal_endpoint_at(server, since.map(|time| time.elapsed()))
}

pub(crate) struct SignalFallback {
    // The shared TCP key exchange only recognizes the global WebSocket option.
    pub(crate) over_wss: bool,
    pending_host: Option<String>,
    // An automatic wss socket that closes before hbbs answers gives the switch back to TCP.
    wss_unconfirmed: Option<&'static Mutex<Option<Instant>>>,
}

// The dual-site scheduler owns retries. Do not inherit or update the 30-minute
// preference used by online queries and single-server connections.
pub(crate) async fn connect_site_signal(server: &str) -> ResultType<(Stream, SignalFallback)> {
    let socket = connect_tcp(server, config::CONNECT_TIMEOUT).await?;
    let over_wss = server.starts_with("wss://");
    if over_wss && hbb_common::tls::get_cached_tls_accept_invalid_cert(server) != Some(false) {
        hbb_common::bail!("Signaling requires a verified WebSocket certificate");
    }
    let signal = SignalFallback {
        over_wss,
        pending_host: None,
        wss_unconfirmed: None,
    };
    Ok((socket, signal))
}

pub(crate) async fn connect_signal(server: &str) -> ResultType<(Stream, SignalFallback)> {
    let endpoint = signal_endpoint(server);
    let socket = match connect_tcp(endpoint.as_ref(), config::CONNECT_TIMEOUT).await {
        Ok(socket) => socket,
        Err(err) => {
            // A wss route that cannot be reached either must not hold the next 30 minutes off TCP.
            if endpoint != server {
                signal_wss_since(server).lock().unwrap().take();
            }
            return Err(err);
        }
    };
    // Another query can switch the process to WSS while this TCP socket is still in flight.
    let pending_host = if matches!(socket, Stream::Tcp(_)) {
        signal_host(server).map(str::to_owned)
    } else {
        None
    };
    let signal = SignalFallback {
        over_wss: endpoint != server,
        pending_host,
        wss_unconfirmed: (endpoint != server).then(|| signal_wss_since(server)),
    };
    Ok((socket, signal))
}

#[derive(Debug, thiserror::Error)]
#[error("Signaling connection reset")]
struct SignalReset;

pub(crate) fn should_retry_signal<T>(result: &ResultType<T>) -> bool {
    result.as_ref().is_err_and(|err| err.is::<SignalReset>())
}

fn is_signal_reset(err: &anyhow::Error) -> bool {
    err.downcast_ref::<io::Error>().is_some_and(|err| {
        matches!(
            err.kind(),
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof
        )
    })
}

impl SignalFallback {
    fn mark_reset(&self) -> ResultType<()> {
        if let Some(host) = self.pending_host.as_deref().filter(|_| !config::use_ws()) {
            let last = signal_wss_since(host).lock().unwrap().replace(Instant::now());
            if !last.is_some_and(|since| since.elapsed() < SIGNAL_WSS_DURATION) {
                hbb_common::throttled_log!(
                    SIGNAL_WSS_DURATION,
                    warn,
                    "Signaling to {host} was reset; using wss for 30 min"
                );
            }
            return Err(SignalReset.into());
        }
        Ok(())
    }

    fn drop_wss_preference(&mut self) {
        if let Some(since) = self.wss_unconfirmed.take() {
            since.lock().unwrap().take();
        }
    }

    pub(crate) fn check_error(&mut self, err: &anyhow::Error) -> ResultType<()> {
        if is_signal_reset(err) {
            self.drop_wss_preference();
            self.mark_reset()?;
        }
        Ok(())
    }

    pub(crate) async fn recv(
        &mut self,
        socket: &mut Stream,
        timeout_ms: u64,
        punch_deadline: Option<tokio::time::Instant>,
    ) -> ResultType<Option<RendezvousMessage>> {
        if self.pending_host.is_none() && self.wss_unconfirmed.is_none() {
            return Ok(crate::get_next_nonkeyexchange_msg(socket, Some(timeout_ms)).await);
        }
        // The common reader folds EOF, timeout and malformed responses into the same None.
        for _ in 0..2 {
            match hbb_common::timeout(timeout_ms, socket.next()).await {
                Ok(Some(Ok(bytes))) => {
                    let Ok(msg) = RendezvousMessage::parse_from_bytes(&bytes) else {
                        break;
                    };
                    if matches!(msg.union, Some(rendezvous_message::Union::KeyExchange(_))) {
                        continue;
                    }
                    self.pending_host = None;
                    self.wss_unconfirmed = None;
                    return Ok(Some(msg));
                }
                Ok(Some(Err(err))) => self.check_error(&err.into())?,
                Ok(None) => {
                    self.drop_wss_preference();
                    let margin = tokio::time::Instant::now() + Duration::from_millis(100);
                    if punch_deadline.map_or(true, |deadline| deadline > margin) {
                        self.mark_reset()?;
                    }
                    // A close at the deadline is judged once, not again by the next round's read.
                    self.pending_host = None;
                }
                Err(_) => {}
            }
            break;
        }
        Ok(None)
    }
}

pub(crate) fn relay_over_tls() -> bool {
    !config::use_ws()
        && config::HARD_SETTINGS
            .read()
            .unwrap()
            .get(RELAY_OVER_TLS)
            .is_some_and(|v| v == "Y")
}

/// Customers signal over raw TCP/UDP so hbbs sees their real address and can punch, but the
/// relayed session crosses the border, where carriers throttle unknown ports: brands with
/// `relay-over-tls` dial our relay as wss on 443 through the HK entry, like any HTTPS site.
pub fn relay_endpoint(relay_server: String) -> String {
    if !relay_over_tls() {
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
            let (host, fresh, source) = {
                let state = RELAY_PROBES.lock().unwrap();
                let (scores, age, source) = usable_relay_scores(&state, saved);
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

pub(crate) fn relay_log_host(endpoint: &str) -> String {
    let url = if endpoint.contains("://") {
        url::Url::parse(endpoint)
    } else {
        url::Url::parse(&format!("wss://{endpoint}"))
    };
    url.ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default()
}

// The relay uuid is the pairing secret until both sides have joined, so it stays out of these lines.
pub(crate) fn log_relay_stage(stage: &str, endpoint: &str, elapsed: Duration) {
    log::info!(
        "Relay stage={stage} entry={} elapsed_ms={}",
        relay_log_host(endpoint),
        elapsed.as_millis(),
    );
}

const RELAY_FAILURE_PENALTY_MS: f64 = 1500.0;
const RELAY_FAILURE_MAX_AGE: Duration = Duration::from_secs(2 * 60);
static FAILED_RELAY_HOSTS: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

fn is_valid_fancr_host(host: &str) -> bool {
    host.ends_with(".fancr.top")
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
}

pub(crate) fn note_relay_failure(endpoint: &str) -> Option<&str> {
    let host = endpoint.strip_prefix("wss://")?.strip_suffix("/ws/relay")?;
    note_relay_host_failure(host)
}

pub(crate) fn note_relay_host_failure(host: &str) -> Option<&str> {
    if !is_valid_fancr_host(host) {
        return None;
    }
    let mut hosts = FAILED_RELAY_HOSTS.lock().unwrap();
    let now = Instant::now();
    hosts.retain(|(id, time)| id != host && now.duration_since(*time) < RELAY_FAILURE_MAX_AGE);
    hosts.push((host.to_owned(), now));
    Some(host)
}

fn note_session_relay_drop_at(
    failed: &mut Vec<(String, Instant)>,
    host: &str,
    shared_entries: &[String],
    now: Instant,
) -> bool {
    if !shared_entries.iter().any(|entry| entry == host) || !is_valid_fancr_host(host) {
        return false;
    }
    failed.retain(|(id, time)| id != host && now.duration_since(*time) < RELAY_FAILURE_MAX_AGE);
    failed.push((host.to_owned(), now));
    true
}

/// Record a mid-session drop on a shared relay entry so an immediate reconnect avoids it.
/// Direct relays (such as DMIT) are left to `direct_relay_failed` on handshake/dial failures
/// because a single transient drop on a customer's network should not lock them out for 10 min.
pub(crate) fn note_session_relay_drop(host: &str) {
    let entries = relay_entries();
    let mut hosts = FAILED_RELAY_HOSTS.lock().unwrap();
    note_session_relay_drop_at(&mut hosts, host, &entries, Instant::now());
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

pub(crate) fn retry_relay_endpoint(endpoint: &str, _conn_type: ConnType) -> Option<String> {
    let failed_host = note_relay_failure(endpoint)?;
    let mut entries = relay_entries();
    if !entries.iter().any(|entry| entry == failed_host) {
        return None;
    }
    let saved = load_saved_relay_scores();
    let (scores, age, _) = usable_relay_scores(&RELAY_PROBES.lock().unwrap(), saved);
    entries.retain(|entry| entry != failed_host);
    let entries = filter_failed_relay_entries(
        entries,
        &FAILED_RELAY_HOSTS.lock().unwrap(),
        Instant::now(),
    );
    let original = entries.first()?.as_str();
    let host = pick_relay_host(original, &entries, &scores, age);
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

pub fn direct_relay(peer: &str, relay_server: &str, _conn_type: ConnType) -> Option<String> {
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
    let saved = load_saved_relay_scores();
    let (scores, age, _) = usable_relay_scores(&RELAY_PROBES.lock().unwrap(), saved);
    pick_direct_relay_host(host, &entries, &direct, &scores, age)
        .map(|host| format!("{host}:{}", config::RELAY_PORT))
}

// Only after a real shared relay failure. A cached speed comparison cannot
// tell whether the common backend behind all of the entry points is alive.
pub(crate) fn independent_relay(peer: &str, shared: &str) -> Option<String> {
    if direct_relay_failed(peer)
        || config::use_ws()
        || !config::HARD_SETTINGS
            .read()
            .unwrap()
            .get(RELAY_OVER_TLS)
            .is_some_and(|v| v == "Y")
    {
        return None;
    }
    let entries = relay_entries();
    let server = check_port(shared, config::RELAY_PORT);
    let (host, _) = server.rsplit_once(':')?;
    if !entries.iter().any(|entry| entry == host) {
        return None;
    }
    direct_relay_entries()
        .into_iter()
        .find(|entry| !entries.contains(entry))
        .map(|host| format!("{host}:{}", config::RELAY_PORT))
}

pub(crate) fn is_shared_relay_endpoint(endpoint: &str) -> bool {
    endpoint
        .strip_prefix("wss://")
        .and_then(|rest| rest.strip_suffix("/ws/relay"))
        .is_some_and(|host| relay_entries().iter().any(|entry| entry == host))
}

/// Unlike `is_direct_relay`, which only checks the name, this is false for the shared entries.
pub(crate) fn is_independent_relay(relay_server: &str) -> bool {
    let server = check_port(relay_server, config::RELAY_PORT);
    server.rsplit_once(':').is_some_and(|(host, _)| {
        direct_relay_entries().iter().any(|entry| entry == host)
            && !relay_entries().iter().any(|entry| entry == host)
    })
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

pub fn file_relay_endpoint(relay_server: String) -> String {
    relay_endpoint(relay_server)
}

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

// Compatibility with the calls in client.rs. Each connection selects its own entry.
pub fn note_session_relay(_peer: &str, _conn_type: ConnType, _relay_endpoint: Option<&str>) {}

pub fn session_relay_endpoint(_peer: &str, _relay_server: &str) -> Option<String> {
    None
}

// The session config id may carry "@server" or a "/r" relay marker; Client::start sees the bare id.
fn session_key(id: &str) -> &str {
    id.split(|c: char| c == '@' || c == '/').next().unwrap_or(id)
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

/// Use completed samples from the current probe first. Recent scores can cover unfinished
/// entries while the current samples still allow those scores.
fn usable_relay_scores(
    state: &RelayProbeState,
    saved: Option<Vec<(String, Option<f64>)>>,
) -> (Vec<(String, Option<f64>)>, Option<Duration>, &'static str) {
    let age = state.finished_at.map(|time| time.elapsed());
    let fresh = age.is_some_and(|age| age < RELAY_PROBE_MAX_AGE);
    if state.running && (!state.partial.is_empty() || !state.lower_bounds.is_empty()) {
        let previous = if fresh {
            state.scores.as_slice()
        } else {
            saved.as_deref().unwrap_or_default()
        };
        let mut scores = state.partial.clone();
        for (host, score) in previous {
            if !scores.iter().any(|(probed, _)| probed == host)
                && !score.is_some_and(|ms| {
                    state
                        .lower_bounds
                        .get(host)
                        .is_some_and(|bound| ms < *bound)
                })
            {
                scores.push((host.clone(), *score));
            }
        }
        return (scores, Some(Duration::ZERO), "partial");
    }
    if fresh {
        return (state.scores.clone(), age, "fresh");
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
    direct: &[String],
    failed: &[(String, Instant)],
    now: Instant,
) -> bool {
    let wait = if matches!(
        conn_type,
        ConnType::FILE_TRANSFER | ConnType::PORT_FORWARD | ConnType::RDP
    ) {
        BULK_RELAY_PROBE_WAIT
    } else {
        RELAY_PROBE_WAIT
    };
    if !state.running
        || state
            .started_at
            .is_some_and(|time| now.duration_since(time) >= wait)
    {
        return true;
    }

    let available = filter_failed_relay_entries(entries.to_vec(), failed, now);
    let shared = if available.is_empty() {
        entries
    } else {
        &available
    };
    let best_score = |hosts: &[String]| {
        state
            .partial
            .iter()
            .filter(|(host, _)| hosts.contains(host))
            .filter_map(|(_, score)| *score)
            .min_by(f64::total_cmp)
    };
    let ready = |host: &String, best: Option<f64>| {
        state.partial.iter().any(|(entry, _)| entry == host)
            || best.is_some_and(|ms| {
                state
                    .lower_bounds
                    .get(host)
                    .is_some_and(|bound| *bound >= ms)
            })
    };
    let best_shared = best_score(shared);
    // Shared-only callers still need the fastest shared entry when a direct route wins overall.
    let best_for_direct = best_shared.map(|ms| ms.min(best_score(direct).unwrap_or(ms)));
    shared.iter().all(|host| ready(host, best_shared))
        && direct.iter().all(|host| ready(host, best_for_direct))
}

fn relay_scores_ready(
    scores: &[(String, Option<f64>)],
    age: Option<Duration>,
    entries: &[String],
    direct: &[String],
    lower_bounds: &BTreeMap<String, f64>,
) -> bool {
    age.is_some_and(|age| age < RELAY_PROBE_MAX_AGE)
        && entries.iter().chain(direct).all(|host| {
            scores.iter().any(|(entry, score)| {
                entry == host
                    && score.is_some_and(|ms| lower_bounds.get(host).map_or(true, |bound| ms >= *bound))
            })
        })
}

pub async fn wait_for_relay_probe(_peer: &str, _relay_server: &str, conn_type: ConnType) {
    let entries = relay_entries();
    let direct = direct_relay_entries();
    // Selection prefers this round's results once any exist, and reads the saved scores only while
    // this process has none fresh, so earlier scores stand in only where selection would use them.
    let (ready, lower_bounds) = {
        let state = RELAY_PROBES.lock().unwrap();
        if !state.running {
            return;
        }
        let age = state.finished_at.map(|time| time.elapsed());
        let ready = if !state.partial.is_empty() {
            Some(false)
        } else if age.is_some_and(|age| age < RELAY_PROBE_MAX_AGE) {
            Some(relay_scores_ready(&state.scores, age, &entries, &direct, &state.lower_bounds))
        } else {
            None
        };
        (ready, state.lower_bounds.clone())
    };
    // Another window may have finished probing a newer entry list.
    if ready == Some(true)
        || ready.is_none()
            && read_saved_relay_scores().is_some_and(|scores| {
                relay_scores_ready(&scores, Some(Duration::ZERO), &entries, &direct, &lower_bounds)
            })
    {
        return;
    }
    loop {
        let entries = relay_entries();
        let direct = direct_relay_entries();
        {
            let state = RELAY_PROBES.lock().unwrap();
            if relay_probe_ready(
                &state,
                conn_type,
                &entries,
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
    read_saved_relay_scores()
}

fn read_saved_relay_scores() -> Option<Vec<(String, Option<f64>)>> {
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
    partial: Vec<(String, Option<f64>)>,
    lower_bounds: BTreeMap<String, f64>,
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
    lower_bounds: BTreeMap::new(),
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
    Some(median + (max - median) / 2.0 + RELAY_FAILURE_PENALTY_MS * failures as f64)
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
    let mut best_score = match entries.iter().filter_map(score).min_by(f64::total_cmp) {
        Some(score) => score,
        // Every shared entry was probed and failed, not merely still unfinished.
        None if signal_sites().is_some()
            && entries.iter().all(|entry| scores.iter().any(|(host, _)| host == entry)) =>
        {
            f64::INFINITY
        }
        None => return None,
    };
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
    let mut builder = reqwest::blocking::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none());
    if let Some(addrs) = cached_resolved_addrs(host).or_else(|| resolve_and_cache_host(host)) {
        builder = builder.resolve_to_addrs(host, &addrs);
    }
    let client = match builder.build() {
        Ok(client) => client,
        Err(err) => {
            log::trace!("Failed to build relay probe client for {host}: {err}");
            return RelayProbe::default();
        }
    };
    let url = format!("https://{host}/zhidie/probe");
    let mut samples = [None; 4];
    let mut lower_bound_samples = [Some(0.0); 4];
    let mut failures = 0;
    for (i, sample) in samples.iter_mut().enumerate() {
        let start = Instant::now();
        let mut headers = 0.0;
        match client.get(&url).send().and_then(|response| {
            headers = start.elapsed().as_secs_f64() * 1000.0;
            // A broken entry answers fast with an error page; timing it would rank it first.
            let status = response.status();
            response.bytes().map(|_| status)
        }) {
            Ok(status) if status.is_success() => {
                *sample = Some((headers, start.elapsed().as_secs_f64() * 1000.0));
                failures = 0;
            }
            Ok(status) => {
                failures += 1;
                log::trace!("Relay probe for {host} got {status}");
            }
            Err(err) => {
                failures += 1;
                log::trace!("Relay probe failed for {host}: {err}");
            }
        }
        if failures == 2 {
            break;
        }
        // Future samples and the back leg can add zero. The scoring function omits the warmup time.
        lower_bound_samples[i] = sample.map(|(_, total)| total);
        if let Some(bound) = relay_probe_score(&lower_bound_samples) {
            RELAY_PROBES
                .lock()
                .unwrap()
                .lower_bounds
                .insert(host.to_owned(), bound);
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
    let mut builder = reqwest::blocking::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none());
    for host in candidates {
        if let Some(addrs) = cached_resolved_addrs(host) {
            builder = builder.resolve_to_addrs(host, &addrs);
        }
    }
    let client = match builder.build() {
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
    start_relay_probes(false)
}

// During a session the probe shares the user's line with the picture, and 64 KB from every entry
// at once stalls it on a slow line. One entry at a time keeps the scores comparable with others.
pub(crate) fn probe_relay_entries_one_at_a_time() {
    start_relay_probes(true)
}

fn start_relay_probes(one_at_a_time: bool) {
    if reroute::preconnecting() {
        return;
    }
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
        state.lower_bounds.clear();
    }
    if let Err(err) = thread::Builder::new().spawn(move || {
        let _guard = RelayProbeGuard;
        let mut entries = fetch_relay_entries(&candidates).unwrap_or(candidates);
        for host in direct_relay_entries() {
            if !entries.contains(&host) {
                entries.push(host);
            }
        }
        let workers: Vec<_> = entries
            .into_iter()
            .map(|host| {
                let probe_host = host.clone();
                let worker = thread::Builder::new().spawn(move || {
                    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
                    let _turn = one_at_a_time
                        .then(|| TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
                    let probe = probe_relay_entry(&probe_host);
                    RELAY_PROBES
                        .lock()
                        .unwrap()
                        .partial
                        .push((probe_host, probe.score));
                    probe
                });
                (host, worker)
            })
            .collect();
        let scores: Vec<_> = workers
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
        let scores: Vec<_> = scores
            .into_iter()
            .map(|(host, probe)| (host, probe.score))
            .collect();
        save_relay_scores(&scores);
        {
            let mut state = RELAY_PROBES.lock().unwrap();
            state.scores = scores;
            state.finished_at = Some(Instant::now());
            state.partial.clear();
        }
        log::info!("Relay entry probes: {summary}");
    }) {
        RELAY_PROBES.lock().unwrap().running = false;
        log::trace!("Failed to start relay entry probes: {err}");
    }
}

// Windows can stall the first lookup after a quiet spell for 3-5+ s (or ~11 s), e.g. when a VPN
// adapter whose DNS servers do not answer sits ahead of Wi-Fi. Keep names warm in the OS cache and
// retain recent SocketAddrs for relay probes, so slow DNS does not trigger false 4.5 s dial timeouts
// that blacklist the fastest relay entry for 2 minutes.
const SERVER_NAME_REFRESH: Duration = Duration::from_secs(25);
const RESOLVED_ADDR_TTL: Duration = Duration::from_secs(10 * 60);
const RELAY_DNS_WARMUP_MS: u64 = 6_000;

fn resolved_addr_cache() -> &'static Mutex<HashMap<String, (Vec<SocketAddr>, Instant)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Vec<SocketAddr>, Instant)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_resolved_addrs_at(
    cache: &mut HashMap<String, (Vec<SocketAddr>, Instant)>,
    host: &str,
    addrs: Vec<SocketAddr>,
    now: Instant,
) {
    if host.is_empty() || addrs.is_empty() {
        return;
    }
    cache.insert(host.to_owned(), (addrs, now));
}

fn cached_resolved_addrs_at(
    cache: &HashMap<String, (Vec<SocketAddr>, Instant)>,
    host: &str,
    now: Instant,
) -> Option<Vec<SocketAddr>> {
    let (addrs, at) = cache.get(host)?;
    (now.duration_since(*at) < RESOLVED_ADDR_TTL && !addrs.is_empty()).then(|| addrs.clone())
}

pub(crate) fn cached_resolved_addrs(host: &str) -> Option<Vec<SocketAddr>> {
    let cache = resolved_addr_cache().lock().unwrap();
    cached_resolved_addrs_at(&cache, host, Instant::now())
}

fn resolve_and_cache_host(host: &str) -> Option<Vec<SocketAddr>> {
    match (host, 443).to_socket_addrs() {
        Ok(iter) => {
            let addrs: Vec<SocketAddr> = iter.collect();
            if addrs.is_empty() {
                return None;
            }
            cache_resolved_addrs_at(
                &mut resolved_addr_cache().lock().unwrap(),
                host,
                addrs.clone(),
                Instant::now(),
            );
            Some(addrs)
        }
        Err(err) => {
            log::trace!("Failed to resolve {host}: {err}");
            None
        }
    }
}

// Warm OS DNS before ENTRY_DIAL_MS starts so a 3-5 s VPN/TUN DNS stall does not exhaust the
// per-entry dial timeout and falsely blacklist a healthy fast relay.
pub(crate) async fn warm_relay_dns(endpoint: &str) {
    let host = relay_log_host(endpoint);
    if host.is_empty() || host.parse::<std::net::IpAddr>().is_ok() {
        return;
    }
    let start = Instant::now();
    let lookup = tokio::task::spawn_blocking(move || resolve_and_cache_host(&host));
    let _ = tokio::time::timeout(Duration::from_millis(RELAY_DNS_WARMUP_MS), lookup).await;
    let elapsed = start.elapsed();
    if elapsed >= Duration::from_millis(500) {
        log_relay_stage("dns_warm", endpoint, elapsed);
    }
}

pub fn keep_server_names_resolved() {
    if let Err(err) = thread::Builder::new()
        .name("zhidie-dns".to_owned())
        .spawn(|| loop {
            let api_sites: Vec<String> = config::HARD_SETTINGS
                .read()
                .unwrap()
                .get("api-sites")
                .into_iter()
                .flat_map(|s| s.split(',').map(|h| h.trim().to_owned()))
                .collect();
            let servers = std::iter::once(config::Config::get_rendezvous_server())
                .chain(config::Config::get_rendezvous_servers())
                .chain(signal_sites().into_iter().flat_map(|sites| sites.ordered().map(str::to_owned)))
                .chain(api_sites)
                .chain(relay_entries())
                .chain(direct_relay_entries());
            let hosts = server_hostnames(servers);
            thread::scope(|s| {
                for host in &hosts {
                    let _ = thread::Builder::new()
                        .name("zhidie-dns-one".to_owned())
                        .spawn_scoped(s, move || {
                            let _ = resolve_and_cache_host(host);
                        });
                }
            });
            thread::sleep(SERVER_NAME_REFRESH);
        })
    {
        log::warn!("Failed to start server name refresh: {err}");
    }
}

fn server_hostnames(servers: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for server in servers {
        let host = match server.rsplit_once(':') {
            Some((host, port)) if port.parse::<u16>().is_ok() => host,
            _ => server.as_str(),
        }
        .trim();
        if host.is_empty()
            || host.contains(':')
            || host.parse::<std::net::IpAddr>().is_ok()
            || hosts.iter().any(|known| known == host)
        {
            continue;
        }
        hosts.push(host.to_owned());
    }
    hosts
}

/// One HTTPS connection carried across API heartbeats. They go out every 3 s during a session,
/// and a fresh TLS handshake costs ~4 KB against a ~1 KB heartbeat.
#[cfg(not(target_os = "ios"))]
pub struct HeartbeatClient {
    key: String,
    client: reqwest::Client,
}

#[cfg(not(target_os = "ios"))]
pub async fn post_heartbeat(
    cached: &mut Option<HeartbeatClient>,
    url: String,
    body: String,
) -> hbb_common::ResultType<String> {
    if let Some(client) = heartbeat_client(cached, &url) {
        match client
            .post(&url)
            .header("Content-Type", "application/json")
            .body(body.clone())
            .timeout(Duration::from_secs(12))
            .send()
            .await
        {
            Ok(response) if response.status().as_u16() < 500 => match response.text().await {
                Ok(text) => return Ok(text),
                Err(err) => log::trace!("Heartbeat response failed on the kept connection: {err}"),
            },
            Ok(response) => log::trace!("Heartbeat got {} on the kept connection", response.status()),
            Err(err) => log::trace!("Heartbeat failed on the kept connection: {err}"),
        }
        *cached = None;
    }
    crate::post_request(url, body, "").await
}

/// Only reuses what the shared request path has already settled for this URL, and leaves proxied
/// or raw-TCP setups to that path.
#[cfg(not(target_os = "ios"))]
fn heartbeat_client(cached: &mut Option<HeartbeatClient>, url: &str) -> Option<reqwest::Client> {
    use hbb_common::tls::{get_cached_tls_accept_invalid_cert, get_cached_tls_type};
    if crate::zhidie_api::enabled(url)
        || config::Config::get_socks().is_some()
        || crate::ui_interface::get_builtin_option(keys::OPTION_USE_RAW_TCP_FOR_API) == "Y"
    {
        *cached = None;
        return None;
    }
    let (Some(tls_type), Some(insecure)) = (
        get_cached_tls_type(url),
        get_cached_tls_accept_invalid_cert(url),
    ) else {
        *cached = None;
        return None;
    };
    let key = format!("{tls_type:?} {insecure} {url}");
    if cached.as_ref().map_or(true, |cached| cached.key != key) {
        *cached = Some(HeartbeatClient {
            key,
            client: crate::hbbs_http::create_http_client_async(tls_type, insecure),
        });
    }
    cached.as_ref().map(|cached| cached.client.clone())
}

#[cfg(test)]
mod tests {
    #[test]
    fn install_removes_only_valid_old_portable_directories() {
        use std::fs;
        let local = std::env::temp_dir().join(format!("知迭 安装 {}", uuid::Uuid::new_v4()));
        fs::create_dir(&local).unwrap();
        for name in [
            "zhidiedesk",
            "zhidiedesk-47",
            "zhidiedesk-48",
            "zhidiedesk-49",
            "zhidiedesk-old",
            "zhidiedesk-12a",
            "zhidiedeskx-1",
        ] {
            let dir = local.join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("meta.toml"), "timestamp = 1\n").unwrap();
            fs::write(dir.join("ZhidieDesk.exe"), []).unwrap();
        }
        // Named like an extraction but not written by the package shell.
        fs::create_dir(local.join("zhidiedesk-50")).unwrap();
        let exe = local.join("zhidiedesk-47/../zhidiedesk-48/ZhidieDesk.exe");
        fs::write(&exe, []).unwrap();
        let commands = super::portable_cleanup_in(&local, "ZhidieDesk", &exe, |dir| {
            if dir.ends_with("-49") {
                hbb_common::bail!("invalid path");
            }
            Ok(())
        }, true)
        .unwrap();
        let cleanup = |exe: &std::path::Path| {
            super::portable_cleanup_in(&local, "ZhidieDesk", exe, |_| Ok(()), true).unwrap()
        };
        assert!(!cleanup(&local.join("zhidiedesk/ZhidieDesk.exe")).is_empty());
        for name in ["zhidiedesk-old", "zhidiedesk-12a", "zhidiedeskx-1"] {
            assert!(cleanup(&local.join(name).join("ZhidieDesk.exe")).is_empty());
        }
        let elsewhere = local.join("other/zhidiedesk-1");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("ZhidieDesk.exe"), []).unwrap();
        assert!(cleanup(&elsewhere.join("ZhidieDesk.exe")).is_empty());
        fs::remove_dir_all(&local).unwrap();
        assert_eq!(commands.trim().lines().count(), 2);
        for name in ["zhidiedesk", "zhidiedesk-47"] {
            let dir = local.join(name);
            let dir = dir.display();
            assert!(commands.contains(&format!("if exist \"{dir}\" rmdir /s /q \"{dir}\"")));
        }
    }

    #[test]
    fn only_the_installed_client_runs_without_the_installer() {
        use super::opens_installer;
        // Double-click on a downloaded client, whether or not an older version is installed.
        assert!(opens_installer(1, false, false, || false));
        // The installed exe itself (shortcut, autostart, relaunch after an update) opens normally.
        assert!(!opens_installer(1, false, false, || true));
        // Any argument (--noinstall, --update, --tray, --elevate, --connect …) is left alone,
        // without even looking at the registry.
        assert!(!opens_installer(2, false, false, || panic!("arguments must decide first")));
        assert!(!opens_installer(3, false, false, || panic!("arguments must decide first")));
        // The 被控端 has its own rule in core_main.
        assert!(!opens_installer(1, true, false, || panic!("the host is not this hook's business")));
        // A build that may not be installed keeps running as it did.
        assert!(!opens_installer(1, false, true, || panic!("installation is disabled")));
    }

    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn zhidie_heartbeats_share_one_connection() {
        use hbb_common::tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = accepted.clone();
        hbb_common::tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                hbb_common::tokio::spawn(async move {
                    let mut pending = Vec::new();
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = stream.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        pending.extend_from_slice(&buf[..n]);
                        // Each heartbeat carries the 2-byte body "{}".
                        while let Some(end) = pending.windows(4).position(|w| w == b"\r\n\r\n") {
                            if pending.len() < end + 4 + 2 {
                                break;
                            }
                            pending.drain(..end + 4 + 2);
                            let reply = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
                            if stream.write_all(reply.as_bytes()).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });
        let url = format!("http://{addr}/api/heartbeat");
        let mut cached = None;
        for _ in 0..3 {
            let reply = super::post_heartbeat(&mut cached, url.clone(), "{}".to_owned()).await;
            assert_eq!(reply.unwrap(), "{}");
        }
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn zhidie_server_names_drop_ports_addresses_and_repeats() {
        let servers = [
            "rd.fancr.top:21116",
            "rd.fancr.top",
            "relay-dmitd.fancr.top",
            "210.16.123.182:21116",
            "[::1]:21116",
            "",
        ];
        assert_eq!(
            super::server_hostnames(servers.map(str::to_owned)),
            ["rd.fancr.top", "relay-dmitd.fancr.top"]
        );
    }

    #[test]
    fn zhidie_codec_migrates_auto_and_missing_to_av1() {
        for codec in [None, Some("auto")] {
            let mut options = super::HashMap::new();
            if let Some(codec) = codec {
                options.insert(
                    super::keys::OPTION_CODEC_PREFERENCE.to_owned(),
                    codec.to_owned(),
                );
            }
            assert!(super::migrate_peer_codec_preference(&mut options));
            assert_eq!(options[super::keys::OPTION_CODEC_PREFERENCE], "av1");
        }
    }

    #[test]
    fn zhidie_codec_preserves_explicit_codec_preferences() {
        for codec in ["vp8", "vp9", "h264", "h265", "av1"] {
            let mut options = super::HashMap::from([(
                super::keys::OPTION_CODEC_PREFERENCE.to_owned(),
                codec.to_owned(),
            )]);
            assert!(!super::migrate_peer_codec_preference(&mut options));
            assert_eq!(options[super::keys::OPTION_CODEC_PREFERENCE], codec);
        }
    }

    #[test]
    fn partial_relay_scores_are_used_before_saved_scores() {
        let entries = vec![
            "relay.fancr.top".to_owned(),
            "relay-dmit.fancr.top".to_owned(),
        ];
        let direct = vec!["relay-dmitd.fancr.top".to_owned()];
        let saved = vec![
            (entries[0].clone(), Some(80.0)),
            (entries[1].clone(), Some(200.0)),
        ];
        let mut state = super::RelayProbeState {
            running: true,
            started_at: Some(super::Instant::now()),
            partial: vec![
                (entries[1].clone(), Some(56.0)),
                (direct[0].clone(), Some(40.0)),
            ],
            lower_bounds: Default::default(),
            finished_at: Some(super::Instant::now() - super::RELAY_PROBE_MAX_AGE),
            scores: saved.clone(),
        };
        let (scores, age, source) = super::usable_relay_scores(&state, Some(saved.clone()));
        assert_eq!(
            scores,
            vec![
                (entries[1].clone(), Some(56.0)),
                (direct[0].clone(), Some(40.0)),
                (entries[0].clone(), Some(80.0)),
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
        state.partial.clear();
        let (scores, _, source) = super::usable_relay_scores(&state, Some(saved.clone()));
        assert_eq!(scores, saved);
        assert_eq!(source, "saved");

        // A failed sample can rule out the old winner before any entry finishes.
        state.lower_bounds.insert(entries[0].clone(), super::RELAY_FAILURE_PENALTY_MS);
        for finished_at in [None, Some(super::Instant::now())] {
            state.finished_at = finished_at;
            let (scores, age, _) = super::usable_relay_scores(&state, Some(saved.clone()));
            assert_eq!(super::pick_relay_host(&entries[0], &entries, &scores, age), entries[1]);
        }
    }

    #[test]
    fn latest_probe_selects_faster_metered_relay() {
        let entries = vec![
            "relay.fancr.top".to_owned(),
            "relay-dmit.fancr.top".to_owned(),
        ];
        let direct = vec!["relay-dmitd.fancr.top".to_owned()];
        let mut state = super::RelayProbeState {
            running: false,
            started_at: None,
            partial: Vec::new(),
            lower_bounds: Default::default(),
            finished_at: Some(super::Instant::now()),
            scores: vec![
                (entries[0].clone(), Some(20.0)),
                (entries[1].clone(), Some(120.0)),
                (direct[0].clone(), Some(40.0)),
            ],
        };
        let (scores, age, source) = super::usable_relay_scores(&state, None);
        assert_eq!(source, "fresh");
        assert_eq!(
            super::pick_relay_host(&entries[0], &entries, &scores, age),
            entries[0]
        );
        state.running = true;
        state.started_at = Some(super::Instant::now());
        state.partial = vec![
            (entries[0].clone(), Some(100.0)),
            (entries[1].clone(), Some(56.0)),
        ];
        let (scores, age, source) = super::usable_relay_scores(&state, None);
        assert_eq!(source, "partial");
        assert_eq!(
            super::pick_relay_host(&entries[0], &entries, &scores, age),
            entries[1]
        );
        assert_eq!(
            super::pick_direct_relay_host(&entries[0], &entries, &direct, &scores, age),
            Some(direct[0].as_str())
        );
    }

    #[test]
    fn relay_probe_ready_with_fresh_or_saved_scores() {
        use super::Duration;
        let entries = ["relay.fancr.top".to_owned()];
        let direct = ["relay-dmitd.fancr.top".to_owned()];
        let scores = [(entries[0].clone(), Some(85.0)), (direct[0].clone(), Some(94.0))];
        let no_bounds = Default::default();
        let ready = |scores: &[_], age| {
            super::relay_scores_ready(scores, Some(age), &entries, &direct, &no_bounds)
        };
        assert!(ready(&scores, Duration::from_secs(30)));
        assert!(!ready(&scores, super::RELAY_PROBE_MAX_AGE));
        assert!(!ready(&scores[..1], Duration::ZERO));
        // This round already measured the direct entry slower than its cached score.
        let bounds = [(direct[0].clone(), 1500.0)].into();
        assert!(!super::relay_scores_ready(&scores, Some(Duration::ZERO), &entries, &direct, &bounds));
        let saved_ready = |age| {
            super::parse_saved_relay_scores(
                "1;relay.fancr.top=85,relay-dmitd.fancr.top=94",
                Duration::from_secs(1) + age,
            )
            .is_some_and(|scores| ready(&scores, Duration::ZERO))
        };
        assert!(saved_ready(Duration::from_secs(3600)));
        assert!(!saved_ready(super::RELAY_SAVED_SCORES_MAX_AGE + Duration::from_secs(1)));
    }

    #[test]
    fn relay_probe_waits_for_the_faster_result() {
        use super::{ConnType, Duration, Instant};
        let now = Instant::now();
        let entries = vec![
            "relay.fancr.top".to_owned(),
            "relay-dmit.fancr.top".to_owned(),
        ];
        let mut state = super::RelayProbeState {
            running: true,
            started_at: Some(now),
            partial: vec![(entries[1].clone(), Some(90.0))],
            lower_bounds: Default::default(),
            finished_at: None,
            scores: Vec::new(),
        };
        let ready = |state: &super::RelayProbeState, conn_type, elapsed| {
            super::relay_probe_ready(state, conn_type, &entries, &[], &[], now + elapsed)
        };
        let types = [
            ConnType::DEFAULT_CONN,
            ConnType::FILE_TRANSFER,
            ConnType::PORT_FORWARD,
            ConnType::RDP,
        ];
        for conn_type in types {
            assert!(!ready(&state, conn_type, Duration::from_millis(300)));
            let deadline = if conn_type == ConnType::DEFAULT_CONN {
                Duration::from_millis(2_500)
            } else {
                Duration::from_secs(8)
            };
            assert!(!ready(
                &state,
                conn_type,
                deadline - Duration::from_millis(1)
            ));
            assert!(ready(&state, conn_type, deadline));
        }
        state.partial.push((entries[0].clone(), Some(40.0)));
        for conn_type in types {
            assert!(ready(&state, conn_type, Duration::from_millis(450)));
        }
        let (scores, age, _) = super::usable_relay_scores(&state, None);
        assert_eq!(
            super::pick_relay_host(&entries[1], &entries, &scores, age),
            entries[0]
        );
    }

    #[test]
    fn relay_probe_can_finish_when_every_pending_route_is_at_least_as_slow() {
        use super::{ConnType, Instant};
        let now = Instant::now();
        let entries = vec![
            "relay.fancr.top".to_owned(),
            "relay-dmit.fancr.top".to_owned(),
        ];
        let direct = vec!["relay-dmitd.fancr.top".to_owned()];
        let mut state = super::RelayProbeState {
            running: true,
            started_at: Some(now),
            partial: vec![(entries[0].clone(), Some(40.0))],
            lower_bounds: [(entries[1].clone(), 40.0), (direct[0].clone(), 39.0)].into(),
            finished_at: None,
            scores: Vec::new(),
        };
        let ready = |state: &super::RelayProbeState, failed: &[_]| {
            super::relay_probe_ready(state, ConnType::RDP, &entries, &direct, failed, now)
        };
        assert!(!ready(&state, &[]));
        state.lower_bounds.insert(direct[0].clone(), 40.0);
        assert!(ready(&state, &[]));
        assert!(!ready(&state, &[(entries[0].clone(), now)]));

        let saved = vec![
            (entries[1].clone(), Some(10.0)),
            (direct[0].clone(), Some(20.0)),
        ];
        let (scores, age, _) = super::usable_relay_scores(&state, Some(saved));
        assert_eq!(
            super::pick_relay_host(&entries[1], &entries, &scores, age),
            entries[0]
        );
        assert_eq!(
            super::pick_direct_relay_host(&entries[1], &entries, &direct, &scores, age),
            None
        );
    }

    #[test]
    fn new_connections_do_not_reuse_the_previous_sessions_entry() {
        use super::ConnType;
        super::note_session_relay(
            "entry-test",
            ConnType::DEFAULT_CONN,
            Some("wss://relay-sg.fancr.top/ws/relay"),
        );
        assert_eq!(
            super::session_relay_endpoint("entry-test/r", "relay.fancr.top:21117"),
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
    fn direct_relay_validates_addresses() {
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
    fn signal_wss_maps_only_fancr_hbbs_until_expiry() {
        use super::{signal_endpoint_at, Duration};
        let active = Some(Duration::from_secs(1799));
        let expired = Some(Duration::from_secs(1800));
        for server in ["rd.fancr.top:21116", "rd.fancr.top:21115"] {
            assert_eq!(signal_endpoint_at(server, None), server);
            assert_eq!(signal_endpoint_at(server, active), "wss://rd.fancr.top/ws/id");
            assert_eq!(signal_endpoint_at(server, expired), server);
        }
        for server in [
            "rd.example.com:21116",
            "rd.fancr.top.example.com:21115",
            "user@rd.fancr.top:21116",
            "wss://rd.fancr.top/ws/id",
            "relay.fancr.top:21117",
        ] {
            assert_eq!(signal_endpoint_at(server, active), server);
        }
    }

    #[test]
    fn signal_reset_requires_transport_error() {
        use super::{anyhow, io, is_signal_reset, ErrorKind};
        for kind in [
            ErrorKind::ConnectionReset,
            ErrorKind::ConnectionAborted,
            ErrorKind::BrokenPipe,
            ErrorKind::UnexpectedEof,
        ] {
            let err = anyhow::Error::from(io::Error::from(kind)).context("Connection closed");
            assert!(is_signal_reset(&err));
        }
        for kind in [ErrorKind::TimedOut, ErrorKind::ConnectionRefused] {
            assert!(!is_signal_reset(&io::Error::from(kind).into()));
        }
        for reason in [
            "ID does not exist",
            "Remote desktop is offline",
            "Login expired",
            "Timeout",
            "Connection closed: os error 10054",
        ] {
            assert!(!is_signal_reset(&anyhow::Error::msg(reason)));
        }
    }

    #[test]
    fn signal_wss_preserves_relay_endpoint() {
        super::config::HARD_SETTINGS
            .write()
            .unwrap()
            .insert(super::RELAY_OVER_TLS.to_owned(), "Y".to_owned());
        let relay = || super::relay_endpoint("signal-test.fancr.top:21117".to_owned());
        let previous = super::SIGNAL_WSS_SINCE.lock().unwrap().take();
        let before = relay();
        let mut signal = super::SignalFallback {
            over_wss: false,
            pending_host: Some("rd.fancr.top".to_owned()),
            wss_unconfirmed: None,
        };
        let reset = super::io::Error::from(super::ErrorKind::ConnectionReset);
        let retry = signal.check_error(&reset.into());
        let endpoint = super::signal_endpoint("rd.fancr.top:21116");
        let after = relay();
        *super::SIGNAL_WSS_SINCE.lock().unwrap() = previous;
        assert!(super::should_retry_signal(&retry));
        assert_eq!(endpoint, "wss://rd.fancr.top/ws/id");
        assert_eq!(before, "wss://signal-test.fancr.top/ws/relay");
        assert_eq!(after, before);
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

    #[test]
    fn resolved_addr_cache_respects_ttl_and_ignores_empty() {
        use std::{
            collections::HashMap,
            net::SocketAddr,
            time::{Duration, Instant},
        };
        let mut cache = HashMap::new();
        let now = Instant::now();
        let addr: SocketAddr = "103.117.101.97:443".parse().unwrap();
        super::cache_resolved_addrs_at(&mut cache, "", vec![addr], now);
        super::cache_resolved_addrs_at(&mut cache, "relay-dmit.fancr.top", vec![], now);
        assert!(cache.is_empty());

        super::cache_resolved_addrs_at(&mut cache, "relay-dmit.fancr.top", vec![addr], now);
        assert_eq!(
            super::cached_resolved_addrs_at(
                &cache,
                "relay-dmit.fancr.top",
                now + super::RESOLVED_ADDR_TTL - Duration::from_secs(1)
            ),
            Some(vec![addr])
        );
        assert_eq!(
            super::cached_resolved_addrs_at(
                &cache,
                "relay-dmit.fancr.top",
                now + super::RESOLVED_ADDR_TTL
            ),
            None
        );
    }

    #[test]
    fn session_relay_drop_penalizes_only_shared_entries() {
        let entries = vec![
            "relay.fancr.top".to_owned(),
            "relay-sg.fancr.top".to_owned(),
            "relay-dmit.fancr.top".to_owned(),
        ];
        let mut failed = Vec::new();
        let now = super::Instant::now();
        assert!(super::note_session_relay_drop_at(
            &mut failed,
            "relay.fancr.top",
            &entries,
            now
        ));
        assert!(!super::note_session_relay_drop_at(
            &mut failed,
            "relay-dmitd.fancr.top",
            &entries,
            now
        ));
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, "relay.fancr.top");
    }
}
