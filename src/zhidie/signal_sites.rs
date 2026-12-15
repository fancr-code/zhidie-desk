use hbb_common::{
    anyhow::bail,
    config::{self, RENDEZVOUS_PORT},
    log,
    rendezvous_proto::{
        rendezvous_message::Union, OnlineRequest, OnlineResponse, RendezvousMessage,
    },
    socket_client::{check_port, increase_port},
    timeout, ResultType,
};
use std::{
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const AVOID_FAILED: Duration = Duration::from_secs(120);
const ONLINE_MS: u64 = 2_500;

pub(crate) fn parse_signal_sites(value: Option<&str>) -> Option<[&str; 2]> {
    fn valid(name: &str) -> bool {
        name.len() <= 253
            && name.ends_with(".fancr.top")
            && name.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
    }
    let (a, b) = value?.split_once(',')?;
    (a != b && valid(a) && valid(b)).then_some([a, b])
}

pub(crate) fn configured() -> Option<&'static SignalSites> {
    static SITES: OnceLock<Option<SignalSites>> = OnceLock::new();
    SITES
        .get_or_init(|| {
            let incoming = config::is_incoming_only();
            let settings = config::HARD_SETTINGS.read().unwrap();
            SignalSites::parse(incoming, settings.get("signal-sites").map(String::as_str))
        })
        .as_ref()
}

pub(crate) struct SignalSites {
    servers: [String; 2],
    backup_since: Mutex<Option<Instant>>,
    wss: [Mutex<Option<Instant>>; 2],
}

impl SignalSites {
    pub(crate) fn parse(incoming: bool, value: Option<&str>) -> Option<Self> {
        if incoming {
            return None;
        }
        Some(Self::new(
            parse_signal_sites(value)?.map(|host| check_port(host, RENDEZVOUS_PORT)),
        ))
    }

    pub(crate) fn new(servers: [String; 2]) -> Self {
        Self {
            servers,
            backup_since: Mutex::new(None),
            wss: Default::default(),
        }
    }

    pub(super) fn wss_since(&self, server: &str) -> Option<&Mutex<Option<Instant>>> {
        // Online queries and punch requests use different ports on the same hbbs.
        let host = server.split(':').next()?;
        let index = self
            .servers
            .iter()
            .position(|s| s.split(':').next() == Some(host))?;
        Some(&self.wss[index])
    }

    // A deadline can cancel connect_signal before its WSS error handler runs.
    pub(crate) fn signal_timeout(&self, server: &str) {
        if let Some(since) = self.wss_since(server) {
            since.lock().unwrap().take();
        }
    }

    pub(crate) fn ordered(&self) -> [&str; 2] {
        let [a, b] = &self.servers;
        let since = *self.backup_since.lock().unwrap();
        if since.is_some_and(|t| t.elapsed() < AVOID_FAILED) {
            [b, a]
        } else {
            [a, b]
        }
    }

    pub(crate) fn failed(&self, server: &str) {
        let mut since = self.backup_since.lock().unwrap();
        if server == self.servers[1] {
            *since = None;
        } else if !since.is_some_and(|t| t.elapsed() < AVOID_FAILED) {
            *since = Some(Instant::now());
        }
    }

    pub(crate) fn succeeded(&self, server: &str) {
        let mut since = self.backup_since.lock().unwrap();
        if server == self.servers[0] {
            *since = None;
        } else {
            // A backup connection finishing after expiry must not defer the primary probe.
            since.get_or_insert_with(Instant::now);
        }
    }

    pub(crate) async fn query_online(
        &self,
        id: String,
        ids: Vec<String>,
        f: impl FnOnce(Vec<String>, Vec<String>),
    ) {
        let mut request = RendezvousMessage::new();
        request.set_online_request(OnlineRequest {
            id,
            peers: ids.clone(),
            ..Default::default()
        });
        let mut online = vec![false; ids.len()];
        let mut replies = 0;
        for server in self.ordered() {
            let reply = match timeout(ONLINE_MS, async {
                let result = query(server, &request).await;
                if super::should_retry_signal(&result) {
                    return query(server, &request).await;
                }
                result
            })
            .await
            {
                Ok(Ok(reply)) => reply,
                Ok(Err(err)) => {
                    log::trace!("Online query failed at {server}: {err}");
                    continue;
                }
                Err(_) => {
                    self.signal_timeout(server);
                    continue;
                }
            };
            if reply.states.len() < ids.len().div_ceil(8) {
                log::trace!("Short online response from {server}");
                continue;
            }
            replies += 1;
            for (i, bit) in online.iter_mut().enumerate() {
                *bit |= reply.states[i / 8] & (0x80 >> (i % 8)) != 0;
            }
            if online.iter().all(|bit| *bit) {
                break;
            }
        }
        if replies == 0 {
            return;
        }
        // The UI retains its last known state for IDs omitted from both lists.
        let (mut on, mut off) = (Vec::new(), Vec::new());
        for (id, up) in ids.into_iter().zip(online) {
            if up {
                on.push(id);
            } else if replies == 2 {
                off.push(id);
            }
        }
        f(on, off);
    }
}

async fn query(server: &str, request: &RendezvousMessage) -> ResultType<OnlineResponse> {
    let (mut socket, mut signal) = super::connect_signal(&increase_port(server, -1)).await?;
    if let Err(err) = socket.send(request).await {
        signal.check_error(&err)?;
        return Err(err);
    }
    let reply = signal.recv(&mut socket, ONLINE_MS, None).await?;
    match reply.and_then(|msg| msg.union) {
        Some(Union::OnlineResponse(response)) => Ok(response),
        _ => bail!("No online response"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::{tcp::FramedStream, tokio};

    #[tokio::test]
    async fn zhidie_online_merges_both_sites_and_omits_unknown_peers() {
        async fn site(states: Option<u8>) -> String {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let server = increase_port(listener.local_addr().unwrap(), 1);
            tokio::spawn(async move {
                let (socket, addr) = listener.accept().await.unwrap();
                let mut socket = FramedStream::from(socket, addr);
                socket.next().await.unwrap().unwrap();
                let Some(states) = states else { return };
                let mut response = RendezvousMessage::new();
                response.set_online_response(OnlineResponse {
                    states: vec![states].into(),
                    ..Default::default()
                });
                socket.send(&response).await.unwrap();
            });
            server
        }
        for (first, online, offline) in [
            (Some(0x80), vec!["a", "b"], vec!["c"]),
            (None, vec!["b"], vec![]),
        ] {
            let sites = SignalSites::new([site(first).await, site(Some(0x40)).await]);
            let ids = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
            let mut result = None;
            sites
                .query_online("client".into(), ids, |on, off| result = Some((on, off)))
                .await;
            let (on, off) = result.unwrap();
            assert_eq!(on, online);
            assert_eq!(off, offline);
        }
    }
}
