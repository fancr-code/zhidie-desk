use super::*;

// Covers both shared entry dials, including all TLS variants within each dial. Giving up early on
// a slow network would move the session to the metered relay.
const RELAY_DIAL_MS: u64 = 12_000;

pub(in crate::client) struct Relay<'a> {
    peer: &'a str,
    server: &'a str,
    secure: bool,
    key: &'a str,
    token: &'a str,
    kind: ConnType,
    switch_code: &'a str,
}

impl<'a> Relay<'a> {
    pub(in crate::client) fn new(
        peer: &'a str,
        server: &'a str,
        secure: bool,
        key: &'a str,
        token: &'a str,
        kind: ConnType,
        switch_code: &'a str,
    ) -> Self {
        Self {
            peer,
            server,
            secure,
            key,
            token,
            kind,
            switch_code,
        }
    }

    async fn negotiate(
        &self,
        target: &str,
        failed: Option<&mut Stream>,
    ) -> ResultType<(String, bool)> {
        set_phase(Phase::Interrupted);
        let (mut socket, mut signal) = zhidie::connect_signal(self.server)
            .await
            .context("Failed to connect to rendezvous server")?;
        // Reuse the caller's stream slot for signaling on a retry. Replacing
        // the failed stream closes it before sending a new pairing request.
        let socket = if let Some(slot) = failed {
            *slot = socket;
            slot
        } else {
            &mut socket
        };
        if !signal.over_wss
            && !self.key.is_empty()
            && (!self.token.is_empty() || !self.switch_code.is_empty())
        {
            if let Err(err) = secure_tcp(socket, self.key).await {
                exchange_rejected(&err);
                signal.check_error(&err)?;
                return Err(err);
            }
        }
        let uuid = Uuid::new_v4().to_string();
        let mut message = RendezvousMessage::new();
        message.set_request_relay(RequestRelay {
            id: self.peer.to_owned(),
            token: self.token.to_owned(),
            uuid: uuid.clone(),
            relay_server: target.to_owned(),
            secure: self.secure,
            switch_code: self.switch_code.to_owned(),
            ..Default::default()
        });
        if let Err(err) = socket.send(&message).await {
            signal.check_error(&err)?;
            return Err(err);
        }
        set_phase(Phase::WaitingRelay);
        let reply = signal.recv(socket, reply_ms(target), None).await?;
        match reply.and_then(|msg| msg.union) {
            Some(Union::RelayResponse(rr)) if rr.refuse_reason.is_empty() => {
                set_phase(Phase::Answered);
                Ok((uuid, socket.local_addr().is_ipv4()))
            }
            Some(Union::RelayResponse(rr)) => Err(refusal(&rr.refuse_reason)),
            Some(Union::PunchHoleResponse(ph)) if ph.socket_addr.is_empty() => {
                Err(punch_failure(&ph))
            }
            _ => bail!("Timeout"),
        }
    }

    async fn open(&self, target: &str, mut failed: Option<&mut Stream>) -> ResultType<Stream> {
        let (uuid, ipv4) = timeout(reply_ms(target), async {
            let result = self.negotiate(target, failed.as_deref_mut()).await;
            if zhidie::should_retry_signal(&result) {
                return self.negotiate(target, failed).await;
            }
            result
        })
        .await
        .map_err(|_| {
            if let Some(sites) = zhidie::signal_sites() {
                sites.signal_timeout(self.server);
            }
            anyhow!("Timeout")
        })??;
        self.dial(uuid, target, ipv4).await
    }

    async fn dial(&self, uuid: String, target: &str, ipv4: bool) -> ResultType<Stream> {
        timeout(
            RELAY_DIAL_MS,
            Client::create_relay(
                self.peer,
                uuid,
                target.to_owned(),
                self.key,
                self.kind,
                ipv4,
            ),
        )
        .await
        .map_err(|_| anyhow!("Failed to connect to relay server"))?
    }

    pub(in crate::client) async fn join(
        self,
        uuid: String,
        shared: String,
        ipv4: bool,
    ) -> ResultType<Stream> {
        let result = self.dial(uuid, &shared, ipv4).await;
        self.after_shared_dial(result, &shared).await
    }

    async fn after_shared_dial(
        &self,
        result: ResultType<Stream>,
        shared: &str,
    ) -> ResultType<Stream> {
        // A dead backend can also fail the WSS handshake before pairing starts.
        if result.is_err() && phase() == Phase::Answered {
            if let Some(target) = zhidie::independent_relay(self.peer, shared) {
                let retry = Box::pin(self.open(&target, None)).await;
                if retry.is_ok() {
                    set_phase(Phase::IndependentRetry);
                } else if matches!(phase(), Phase::Answered | Phase::WaitingRelay) {
                    zhidie::note_direct_relay_failure(self.peer);
                }
                return retry;
            }
        }
        result
    }

    pub(in crate::client) async fn request(
        &self,
        target: &str,
        shared: &str,
    ) -> ResultType<Stream> {
        let result = Box::pin(self.open(target, None)).await;
        if target == shared {
            return self.after_shared_dial(result, shared).await;
        }
        if result.is_ok() || !matches!(phase(), Phase::Answered | Phase::WaitingRelay) {
            return result;
        }
        // Pre-v11 hosts ignore an independent relay request. Give the shared
        // relay on this same site its usual chance before switching hbbs.
        zhidie::note_direct_relay_failure(self.peer);
        Box::pin(self.open(shared, None)).await
    }

    pub(in crate::client) async fn secure(
        &self,
        conn: &mut Stream,
        shared: &str,
        signed_id_pk: Vec<u8>,
    ) -> ResultType<Option<Vec<u8>>> {
        let addr = conn.local_addr();
        let entry = zhidie::shared_relay_connection_endpoint(addr);
        let direct = zhidie::is_direct_relay_connection(addr);
        if entry.is_none() && !direct {
            return Client::secure_connection(self.peer, signed_id_pk, self.key, conn).await;
        }
        let bulk = matches!(
            self.kind,
            ConnType::FILE_TRANSFER | ConnType::PORT_FORWARD | ConnType::RDP
        );
        let independent = if direct {
            None
        } else {
            zhidie::independent_relay(self.peer, shared)
        };
        let wait = if direct {
            zhidie::DIRECT_RELAY_SECURE_MS
        } else if bulk || independent.is_some() {
            zhidie::FILE_TRANSFER_RELAY_SECURE_MS
        } else {
            READ_TIMEOUT
        };
        let err = match timeout(
            wait,
            Client::secure_connection(self.peer, signed_id_pk.clone(), self.key, conn),
        )
        .await
        {
            Ok(Ok(pk)) => return Ok(pk),
            Ok(Err(err)) if pairing_failed(&err) => err,
            Ok(Err(err)) => return Err(err),
            Err(_) => anyhow!("Timeout"),
        };
        let _ = zhidie::take_relay_endpoint(addr);
        if let Some(entry) = entry {
            let _ = zhidie::note_relay_failure(&entry);
        }
        if direct {
            zhidie::note_direct_relay_failure(self.peer);
            if phase() == Phase::IndependentRetry {
                return Err(err);
            }
        }
        if !direct && !bulk && independent.is_none() {
            return Err(err);
        }
        // The failed stream may have consumed its pairing. Always get a fresh
        // UUID, never recursively re-enter the score-based selection.
        let target = independent.as_deref().unwrap_or(shared);
        let retry = async {
            *conn = match Box::pin(self.open(target, Some(conn))).await {
                Err(_) if bulk && independent.is_some() && phase() == Phase::WaitingRelay => {
                    zhidie::note_direct_relay_failure(self.peer);
                    Box::pin(self.open(shared, Some(conn))).await?
                }
                result => result?,
            };
            timeout(
                if zhidie::is_direct_relay_connection(conn.local_addr()) {
                    zhidie::DIRECT_RELAY_SECURE_MS
                } else {
                    READ_TIMEOUT
                },
                Client::secure_connection(self.peer, signed_id_pk, self.key, conn),
            )
            .await
            .map_err(|_| anyhow!("Timeout"))?
        }
        .await;
        if independent.is_some()
            && retry.is_err()
            && matches!(phase(), Phase::Answered | Phase::WaitingRelay)
        {
            zhidie::note_direct_relay_failure(self.peer);
        }
        retry
    }
}

// Hosts before v11 never answer a request for an independent relay. A shared one has no such
// fallback, so leave a slow network more time.
fn reply_ms(target: &str) -> u64 {
    if zhidie::is_independent_relay(target) {
        SIGNAL_MS
    } else {
        SIGNAL_AGAIN_MS
    }
}

fn pairing_failed(err: &Error) -> bool {
    use std::io::{self, ErrorKind};
    err.is::<tokio::time::error::Elapsed>()
        || err.to_string() == "Reset by the peer"
        || err.downcast_ref::<io::Error>().is_some_and(|err| {
            matches!(
                err.kind(),
                ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::TimedOut
            ) || err
                .to_string()
                .to_ascii_lowercase()
                .contains("connection reset without closing handshake")
        })
}
