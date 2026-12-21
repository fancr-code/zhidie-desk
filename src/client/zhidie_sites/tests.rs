use super::*;
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
use crate::flutter::FlutterHandler as Handler;
#[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
use crate::ui::remote::SciterHandler as Handler;
use hbb_common::{rendezvous_proto::punch_hole_response::Failure, tokio::net::TcpListener};

async fn listen() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").await.unwrap()
}

fn address(listener: &TcpListener) -> String {
    listener.local_addr().unwrap().to_string()
}

fn failure(reason: Failure) -> RendezvousMessage {
    let mut msg = RendezvousMessage::new();
    msg.set_punch_hole_response(PunchHoleResponse {
        failure: reason.into(),
        ..Default::default()
    });
    msg
}

async fn answer(listener: &TcpListener, reply: Option<RendezvousMessage>) {
    let (socket, addr) = listener.accept().await.unwrap();
    let mut socket = Stream::from(socket, addr);
    let request = crate::get_next_nonkeyexchange_msg(&mut socket, Some(1000))
        .await
        .unwrap();
    assert!(matches!(request.union, Some(Union::PunchHoleRequest(_))));
    if let Some(reply) = reply {
        socket.send(&reply).await.unwrap();
    } else {
        assert!(
            !matches!(socket.next().await, Some(Ok(_))),
            "abandoned punch must close"
        );
    }
}

async fn start(sites: Option<&SignalSites>, default: &TcpListener) -> ResultType<String> {
    let ui = Session::<Handler>::default();
    {
        let mut lc = ui.lc.write().unwrap();
        lc.force_relay = true;
        lc.policy_relay = true;
        // Keep even the unconfigured, single-server path on loopback.
        lc.other_server = Some(("123456".into(), address(default), String::new()));
    }
    let ((conn, ..), (_, server), _) = connect(sites, move || {
        Client::_start("123456", "", "", ConnType::DEFAULT_CONN, ui.clone())
    })
    .await?;
    let _ = zhidie::take_relay_endpoint(conn.local_addr());
    Ok(server)
}

async fn succeeds_on_backup(first: Option<RendezvousMessage>) {
    let (a, b, relay) = (listen().await, listen().await, listen().await);
    let sites = SignalSites::new([address(&a), address(&b)]);
    let mut reply = RendezvousMessage::new();
    reply.set_relay_response(RelayResponse {
        relay_server: address(&relay),
        uuid: "loopback".into(),
        ..Default::default()
    });
    let (result, _, _) = timeout(5_000, async {
        tokio::join!(
            start(Some(&sites), &a),
            answer(&a, first),
            answer(&b, Some(reply))
        )
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap(), address(&b));
    let (socket, addr) = timeout(1000, relay.accept()).await.unwrap().unwrap();
    let mut socket = Stream::from(socket, addr);
    let pairing = crate::get_next_nonkeyexchange_msg(&mut socket, Some(1000))
        .await
        .unwrap();
    assert!(matches!(pairing.union, Some(Union::RequestRelay(_))));
    assert!(timeout(30, relay.accept()).await.is_err());

    // The next connection should reach B without waiting for A again.
    let (result, _) = timeout(2_000, async {
        tokio::join!(
            start(Some(&sites), &a),
            answer(&b, Some(failure(Failure::LICENSE_MISMATCH)))
        )
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap_err().to_string(), "Key mismatch");
    assert!(timeout(30, a.accept()).await.is_err());
}

#[tokio::test]
async fn zhidie_silent_hbbs_switches_to_backup() {
    succeeds_on_backup(None).await;
}

#[tokio::test]
async fn zhidie_offline_at_one_hbbs_still_reaches_a_single_site_host() {
    succeeds_on_backup(Some(failure(Failure::OFFLINE))).await;
}

#[tokio::test]
async fn zhidie_rejection_and_unconfigured_client_do_not_switch() {
    let (a, b) = (listen().await, listen().await);
    for (sites, reason, expected) in [
        (
            Some(SignalSites::new([address(&a), address(&b)])),
            Failure::LICENSE_MISMATCH,
            "Key mismatch",
        ),
        (
            SignalSites::parse(false, None),
            Failure::OFFLINE,
            "Remote desktop is offline",
        ),
    ] {
        let (result, _) = timeout(2_000, async {
            tokio::join!(start(sites.as_ref(), &a), answer(&a, Some(failure(reason))))
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap_err().to_string(), expected);
        assert!(timeout(30, b.accept()).await.is_err());
    }
}

#[tokio::test]
async fn zhidie_offline_requires_agreement_from_both_sites() {
    for (reason, expected) in [
        (Failure::OFFLINE, "Remote desktop is offline"),
        // An older host is registered at one site only.
        (Failure::ID_NOT_EXIST, "Remote desktop is offline"),
    ] {
        let (a, b) = (listen().await, listen().await);
        let sites = SignalSites::new([address(&a), address(&b)]);
        let (result, _, _) = timeout(5_000, async {
            tokio::join!(
                start(Some(&sites), &a),
                answer(&a, Some(failure(Failure::OFFLINE))),
                answer(&b, Some(failure(reason)))
            )
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap_err().to_string(), expected);
    }
}

#[tokio::test]
async fn zhidie_lost_answer_from_the_only_registered_site_is_retried() {
    let (a, b, relay) = (listen().await, listen().await, listen().await);
    let sites = SignalSites::new([address(&a), address(&b)]);
    let mut reply = RendezvousMessage::new();
    reply.set_relay_response(RelayResponse {
        relay_server: address(&relay),
        uuid: "loopback".into(),
        ..Default::default()
    });
    let (result, _, _) = timeout(8_000, async {
        tokio::join!(
            start(Some(&sites), &a),
            async {
                answer(&a, None).await;
                answer(&a, Some(reply)).await;
            },
            answer(&b, Some(failure(Failure::OFFLINE)))
        )
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap(), address(&a));
    assert!(timeout(30, b.accept()).await.is_err());
}

#[tokio::test]
async fn zhidie_both_tcp_sites_silent_then_wss_and_tcp_recovery() {
    let sites = SignalSites::parse(false, Some("a.fancr.top,b.fancr.top")).unwrap();
    let fallback = connect(Some(&sites), || async {
        let endpoint = current().unwrap();
        if endpoint == "wss://b.fancr.top/ws/id" {
            return Ok(endpoint);
        }
        if endpoint.starts_with("wss://") {
            bail!("WebSocket unavailable");
        }
        std::future::pending().await
    });
    let selected = timeout(8_000, fallback).await.unwrap().unwrap();
    assert_eq!(selected, "wss://b.fancr.top/ws/id");
    let restored = connect(Some(&sites), || async { Ok(current().unwrap()) })
        .await
        .unwrap();
    assert!(restored.ends_with(".fancr.top:21116"), "{restored}");
}

#[tokio::test]
async fn zhidie_backup_tcp_precedes_wss_and_refusal_stops_fallback() {
    let sites = SignalSites::parse(false, Some("a.fancr.top,b.fancr.top")).unwrap();
    let selected = connect(Some(&sites), || async {
        let endpoint = current().unwrap();
        if endpoint == "a.fancr.top:21116" {
            bail!("Connection refused");
        }
        Ok(endpoint)
    })
    .await
    .unwrap();
    assert_eq!(selected, "b.fancr.top:21116");
    let denied = connect(Some(&sites), || async {
        if current().unwrap() == "b.fancr.top:21116" {
            punch_reply(&failure(Failure::LICENSE_MISMATCH))?;
        }
        Ok(())
    })
    .await
    .unwrap_err();
    assert_eq!(denied.to_string(), "Key mismatch");
}
