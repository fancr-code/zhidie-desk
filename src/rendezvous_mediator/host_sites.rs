//! The two incoming-only registration loops share an identity and a service lifetime.
use super::*;
use hbb_common::thiserror;
use std::sync::OnceLock;

static SITES: OnceLock<Option<[Site; 2]>> = OnceLock::new();

fn parse(incoming: bool, value: Option<&str>) -> Option<[Site; 2]> {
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
    (incoming && a != b && valid(a) && valid(b)).then(|| [Site::new(a), Site::new(b)])
}

pub(super) fn configured() -> Option<&'static [Site; 2]> {
    SITES
        .get_or_init(|| {
            let incoming = config::is_incoming_only();
            let settings = config::HARD_SETTINGS.read().unwrap();
            parse(incoming, settings.get("signal-sites").map(String::as_str))
        })
        .as_ref()
}

pub(super) fn find(host: &str) -> Option<&'static Site> {
    SITES.get()?.as_ref()?.iter().find(|s| s.endpoint == host)
}

fn snapshot(sites: &[Site; 2]) -> serde_json::Value {
    serde_json::Value::Object(
        sites
            .iter()
            .map(|s| (s.name.clone(), s.online.load(Ordering::Acquire).into()))
            .collect(),
    )
}

pub(crate) fn heartbeat() -> Option<serde_json::Value> {
    configured().map(snapshot)
}

#[derive(Debug, thiserror::Error)]
enum Rejected {
    #[error("UUID_MISMATCH")]
    Conflict,
    #[error("NOT_DEPLOYED")]
    NotDeployed,
}

pub(super) struct Site {
    name: String,
    endpoint: String,
    online: AtomicBool,
    pub(super) last_msg: Mutex<(SocketAddr, Instant)>,
    pub(super) last_relay: Mutex<(SocketAddr, Instant)>,
}

impl Site {
    fn new(name: &str) -> Self {
        let empty = (SocketAddr::from(([0; 4], 0)), Instant::now());
        Self {
            name: name.to_owned(),
            endpoint: check_port(name, RENDEZVOUS_PORT),
            online: AtomicBool::new(false),
            last_msg: Mutex::new(empty),
            last_relay: Mutex::new(empty),
        }
    }

    // Only a successful registration can take a site online. A reachable TCP
    // port, including a forwarded one, says nothing about UDP registration.
    pub(super) fn registration(&self, response: &RegisterPkResponse) -> ResultType<()> {
        use register_pk_response::Result as Status;
        let result = match response.result.enum_value() {
            Ok(Status::OK) => Ok(()),
            Ok(Status::UUID_MISMATCH) => Err(Rejected::Conflict.into()),
            Ok(Status::NOT_DEPLOYED) => Err(Rejected::NotDeployed.into()),
            other => Err(anyhow::anyhow!(
                "unexpected registration response: {other:?}"
            )),
        };
        if result.is_err() {
            self.offline();
        }
        result
    }

    /// Returns whether the site was online.
    pub(super) fn offline(&self) -> bool {
        let was_online = self.online.swap(false, Ordering::AcqRel);
        if was_online {
            log::info!("Registration at {} lost", self.name);
        }
        was_online
    }

    // `Config::update_latency` saves the fastest server to disk. Both sites answer in about the
    // same time, so reporting every reply would rewrite the file every few seconds.
    pub(super) fn latency(&self, micros: i64) {
        if !self.online.swap(true, Ordering::AcqRel) {
            Config::update_latency(&self.endpoint, micros.max(1));
            log::info!("Registered at {}", self.name);
        }
    }

    fn retry(&self, err: &anyhow::Error, elapsed: Duration, failures: u32) -> Duration {
        if let Some(reason) = err.downcast_ref::<Rejected>() {
            return match reason {
                Rejected::Conflict => {
                    hbb_common::throttled_log!(
                        Duration::from_secs(60),
                        warn,
                        "UUID_MISMATCH at {}, retaining device ID",
                        self.name
                    );
                    Duration::from_secs(60)
                }
                Rejected::NotDeployed => {
                    hbb_common::throttled_log!(
                        Duration::from_secs(60),
                        warn,
                        "Device not deployed at {}",
                        self.name
                    );
                    Duration::from_millis(DEPLOY_RETRY_INTERVAL as u64)
                }
            };
        }
        let message = err.to_string();
        hbb_common::throttled_log!(
            Duration::from_secs(60),
            warn,
            "Registration at {} failed: {message}",
            self.name
        );
        let fast = message.contains("10054") || message.contains("11001");
        #[cfg(target_os = "macos")]
        let fast = fast || crate::platform::is_host_unreachable_error(err);
        // A standby that is switched off refuses at once, possibly for days.
        let interval = if fast && failures < 5 {
            FAST_RETRY_TIMEOUT
        } else {
            CONNECT_TIMEOUT
        };
        Duration::from_millis(interval).saturating_sub(elapsed)
    }

    async fn serve(&self, server: &ServerPtr) {
        Config::set_host_key_confirmed(&self.endpoint, false);
        let mut failures = 0;
        loop {
            let started = Instant::now();
            let result = RendezvousMediator::start(server.clone(), self.endpoint.clone()).await;
            failures = if self.offline() { 0 } else { failures + 1 };
            if SHOULD_EXIT.load(Ordering::SeqCst) {
                return;
            }
            Config::set_host_key_confirmed(&self.endpoint, false);
            Config::update_latency(&self.endpoint, -1);
            let delay = match result {
                Err(err) => self.retry(&err, started.elapsed(), failures),
                Ok(()) => Duration::from_millis(CONNECT_TIMEOUT).saturating_sub(started.elapsed()),
            };
            tokio::time::sleep(delay).await;
        }
    }
}

async fn stopping() {
    loop {
        let restart = MANUAL_RESTART_NOTIFY.notified();
        if SHOULD_EXIT.load(Ordering::SeqCst)
            || option2bool("stop-service", &Config::get_option("stop-service"))
            || crate::platform::installing_service()
        {
            return;
        }
        select! {
            _ = restart => return,
            _ = sleep(1.) => {}
        }
    }
}

pub(super) async fn run(sites: &[Site; 2], server: &ServerPtr) {
    // Cancelling both futures also interrupts DNS, connect and long retry sleeps.
    select! {
        _ = sites[0].serve(server) => {},
        _ = sites[1].serve(server) => {},
        _ = stopping() => {},
    }
    for site in sites {
        site.offline();
    }
    Config::reset_online();
    if MANUAL_RESTARTED.load(Ordering::SeqCst) {
        sleep(0.033).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use register_pk_response::Result as Status;
    const PAIR: &str = "rd-a.fancr.top,rd-b.fancr.top";

    #[test]
    fn zhidie_only_two_distinct_incoming_hosts_opt_in() {
        assert!(parse(true, Some(PAIR)).is_some());
        assert!(parse(false, Some(PAIR)).is_none());
        assert!(parse(true, None).is_none());
        for bad in [
            "",
            "a.fancr.top",
            "a.fancr.top,a.fancr.top",
            "A.fancr.top,b.fancr.top",
            "a.fancr.top,b.fancr.top:21116",
            "a.fancr.top,b.example.com",
            "-a.fancr.top,b.fancr.top",
            "a.fancr.top,b.fancr.top,c.fancr.top",
        ] {
            assert!(parse(true, Some(bad)).is_none(), "{bad}");
        }
    }

    fn response(status: Status) -> RegisterPkResponse {
        RegisterPkResponse {
            result: status.into(),
            ..Default::default()
        }
    }

    #[test]
    fn zhidie_failed_standby_does_not_change_the_primary_heartbeat() {
        let sites = parse(true, Some(PAIR)).unwrap();
        sites[0].registration(&response(Status::OK)).unwrap();
        sites[0].online.store(true, Ordering::Release);
        for _ in 0..3 {
            assert!(sites[1]
                .registration(&response(Status::NOT_DEPLOYED))
                .is_err());
            assert_eq!(
                snapshot(&sites),
                serde_json::json!({"rd-a.fancr.top":true,"rd-b.fancr.top":false})
            );
        }
        let refused = anyhow::anyhow!("connection reset (os error 10054)");
        assert!(sites[1].retry(&refused, Duration::ZERO, 1) < Duration::from_secs(5));
        assert!(sites[1].retry(&refused, Duration::ZERO, 5) >= Duration::from_secs(15));
        sites[1].registration(&response(Status::OK)).unwrap();
        sites[1].online.store(true, Ordering::Release);
        assert!(sites[0].offline());
        assert_eq!(
            snapshot(&sites),
            serde_json::json!({"rd-a.fancr.top":false,"rd-b.fancr.top":true})
        );
    }

    #[test]
    fn zhidie_conflict_keeps_device_id_and_other_registration() {
        let sites = parse(true, Some(PAIR)).unwrap();
        let id = Config::get_id_or(String::new());
        for s in &sites {
            s.registration(&response(Status::OK)).unwrap();
            s.online.store(true, Ordering::Release);
        }
        let err = sites[0]
            .registration(&response(Status::UUID_MISMATCH))
            .unwrap_err();
        assert!(sites[0].retry(&err, Duration::from_secs(90), 0) >= Duration::from_secs(60));
        assert_eq!(Config::get_id_or(String::new()), id);
        assert_eq!(
            snapshot(&sites),
            serde_json::json!({"rd-a.fancr.top":false,"rd-b.fancr.top":true})
        );
    }
}
