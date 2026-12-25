//! A route lives only while polling one connection attempt. The other hbbs is
//! never polled until that future (including its punch sockets) has been dropped.
use super::*;
use crate::zhidie::{self, SignalSites};
use hbb_common::{anyhow::Error, rendezvous_proto::rendezvous_message::Union};
use std::{cell::Cell, future::Future};

mod relay;
pub(super) use relay::Relay;
#[cfg(test)]
mod tests;

const SIGNAL_MS: u64 = 3_000;
// One lost datagram between hbbs and the cloud PC looks like a dead site. An older host is
// registered at a single site, so ask again for longer before giving up.
const SIGNAL_AGAIN_MS: u64 = 9_000;
// A dead shared entry must leave time within RELAY_DIAL_MS for another one, or the session moves
// to the metered relay while a shared entry still works.
const ENTRY_DIAL_MS: u64 = 4_500;
// A real punch answer ends the short timer. Leave room for the existing 18 s
// P2P attempt, relay probing, pairing and one independent relay handshake.
const TOTAL_MS: u64 = 60_000;
const UNREACHABLE: &str = "Failed to connect via rendezvous server";
const OFFLINE: &str = "Remote desktop is offline";
const MISSING: &str = "ID does not exist";

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Punch,
    Offline,
    Missing,
    Interrupted,
    WaitingRelay,
    Answered,
    IndependentRetry,
    Rejected,
}

struct Attempt {
    server: String,
    punches: i32,
    phase: Cell<Phase>,
}

// The transport helpers already pass the selected server through to RequestRelay.
// Keep the deadline and failure classification local to this call, even when
// several sessions run on the same worker or an error gets wrapped for the UI.
tokio::task_local! {
    static SITE: Attempt;
}

pub(super) fn for_peer(peer: &str, interface: &impl Interface) -> Option<&'static SignalSites> {
    let sites = zhidie::signal_sites()?;
    if hbb_common::is_ip_str(peer)
        || hbb_common::is_domain_port_str(peer)
        || interface.get_lch().read().unwrap().other_server.is_some()
    {
        return None;
    }
    Some(sites)
}

pub(super) fn current() -> Option<String> {
    SITE.try_with(|s| s.server.clone()).ok()
}

pub(super) fn using_wss() -> bool {
    SITE.try_with(|s| s.server.starts_with("wss://"))
        .unwrap_or(false)
}

pub(super) async fn connect_signal(server: &str) -> ResultType<(Stream, zhidie::SignalFallback)> {
    if active() {
        return zhidie::connect_site_signal(server).await;
    }
    zhidie::connect_signal(server).await
}

// Health checks run outside SITE. Match the successful endpoint, even when
// an unrelated online query has cached a different transport for that host.
pub(super) async fn connect_health_signal(server: &str) -> ResultType<(Stream, zhidie::SignalFallback)> {
    if zhidie::signal_sites().is_some_and(|sites| {
        sites.ordered().into_iter().any(|site| {
            server == site || zhidie::signal_wss_endpoint(site).as_deref() == Some(server)
        })
    }) {
        return zhidie::connect_site_signal(server).await;
    }
    zhidie::connect_signal(server).await
}

pub(super) fn punch_attempts() -> i32 {
    SITE.try_with(|s| s.punches).unwrap_or(3)
}

pub(super) fn active() -> bool {
    SITE.try_with(|_| ()).is_ok()
}

pub(super) async fn dial_relay(target: String) -> ResultType<Stream> {
    if !active() || !zhidie::is_shared_relay_endpoint(&target) {
        if target.starts_with("wss://") {
            zhidie::warm_relay_dns(&target).await;
        }
        return connect_tcp(target, CONNECT_TIMEOUT).await;
    }
    zhidie::warm_relay_dns(&target).await;
    timeout(ENTRY_DIAL_MS, Box::pin(connect_tcp(target, ENTRY_DIAL_MS))).await?
}

// A failed WebRTC identity check requests a fresh relay. Do not consume a
// pairing speculatively while that transport can still win.
pub(super) async fn prefer_webrtc<'a, T: 'a>(
    webrtc: BoxFuture<'a, ResultType<T>>,
    others: Vec<BoxFuture<'a, ResultType<T>>>,
) -> ResultType<T> {
    if let Ok(Ok(conn)) = timeout(Client::relay_fallback_delay_ms(), webrtc).await {
        return Ok(conn);
    }
    select_ok(others).await.map(|r| r.0)
}

fn phase() -> Phase {
    SITE.with(|s| s.phase.get())
}

fn set_phase(phase: Phase) {
    SITE.with(|s| s.phase.set(phase));
}

pub(super) async fn connect<T, F: Future<Output = ResultType<T>>>(
    sites: Option<&SignalSites>,
    mut start: impl FnMut() -> F,
) -> ResultType<T> {
    let Some(sites) = sites else {
        return Box::pin(start()).await;
    };
    let deadline = Instant::now() + Duration::from_millis(TOTAL_MS);
    let servers = sites.ordered();
    let mut said = [Phase::Punch; 2];
    // Keep the longer TCP retry for packet loss, but try both TLS endpoints
    // first so a network dropping TCP handshakes need not wait for it.
    for (wss, punches, signal_ms) in [
        (false, 1, SIGNAL_MS),
        (true, 2, SIGNAL_AGAIN_MS),
        (false, 2, SIGNAL_AGAIN_MS),
    ] {
        for (i, server) in servers.iter().copied().enumerate() {
            if matches!(said[i], Phase::Offline | Phase::Missing) {
                continue;
            }
            let endpoint = if wss {
                let Some(endpoint) = zhidie::signal_wss_endpoint(server) else {
                    continue;
                };
                endpoint
            } else {
                server.to_owned()
            };
            let site = Attempt {
                server: endpoint,
                punches,
                phase: Cell::new(Phase::Punch),
            };
            let attempt = SITE.scope(site, async {
                // Keep the full transport future off the session thread's stack.
                let mut open = Box::pin(start());
                let result = match timeout(signal_ms, &mut open).await {
                    Ok(result) => result,
                    Err(_) if phase() == Phase::Punch => Err(anyhow!(UNREACHABLE)),
                    Err(_) => open.await,
                };
                (phase(), result)
            });
            let (outcome, result) = tokio::time::timeout_at(deadline, attempt)
                .await
                .map_err(|_| anyhow!("Failed to connect via relay server: Timeout"))?;
            match result {
                Ok(conn) => {
                    sites.succeeded(server);
                    return Ok(conn);
                }
                Err(err)
                    if matches!(
                        outcome,
                        Phase::Answered | Phase::Rejected | Phase::IndependentRetry
                    ) =>
                {
                    return Err(err);
                }
                Err(_) => {
                    log::trace!("No usable signaling answer from {server}");
                    sites.failed(server);
                    said[i] = outcome;
                }
            }
            // Only two answers can establish that a peer is absent. A host that registers at
            // one site is offline there and unknown at the other.
            match said {
                [Phase::Missing, Phase::Missing] => bail!(MISSING),
                [Phase::Offline | Phase::Missing, Phase::Offline | Phase::Missing] => bail!(OFFLINE),
                _ => {}
            }
        }
    }
    bail!(UNREACHABLE)
}

pub(super) fn exchange_rejected(err: &Error) -> bool {
    if !active()
        || err.is::<std::io::Error>()
        || err.is::<tokio::time::error::Elapsed>()
        || err.to_string() == "the rendezvous server did not complete the key exchange"
    {
        return false;
    }
    set_phase(Phase::Rejected);
    true
}

fn refusal(reason: &str) -> Error {
    set_phase(match reason {
        OFFLINE => Phase::Offline,
        MISSING => Phase::Missing,
        _ => Phase::Rejected,
    });
    Error::msg(reason.to_owned())
}

fn punch_failure(ph: &PunchHoleResponse) -> Error {
    use punch_hole_response::Failure;
    if !ph.other_failure.is_empty() {
        return refusal(&ph.other_failure);
    }
    refusal(match ph.failure.enum_value() {
        Ok(Failure::OFFLINE) => OFFLINE,
        Ok(Failure::ID_NOT_EXIST) => MISSING,
        Ok(Failure::LICENSE_MISMATCH) => "Key mismatch",
        Ok(Failure::LICENSE_OVERUSE) => "Key overuse",
        _ => "other punch hole failure",
    })
}

pub(super) fn punch_reply(msg: &RendezvousMessage) -> ResultType<()> {
    if !active() {
        return Ok(());
    }
    match &msg.union {
        Some(Union::PunchHoleResponse(ph)) if ph.socket_addr.is_empty() => {
            return Err(punch_failure(ph))
        }
        Some(Union::PunchHoleResponse(ph)) => {
            if AddrMangle::decode(&ph.socket_addr).port() == 0 {
                bail!(UNREACHABLE);
            }
            set_phase(Phase::Answered);
        }
        Some(Union::RelayResponse(rr)) => {
            if !rr.refuse_reason.is_empty() {
                return Err(refusal(&rr.refuse_reason));
            }
            if rr.relay_server.is_empty() || crate::common::check_relay_uuid(&rr.uuid).is_err() {
                bail!(UNREACHABLE);
            }
            set_phase(Phase::Answered);
        }
        Some(Union::IceCandidate(_)) => {}
        _ => bail!(UNREACHABLE),
    }
    Ok(())
}
