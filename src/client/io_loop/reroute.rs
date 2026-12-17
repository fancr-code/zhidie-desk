use super::{client, Client, Data, Interface, InvokeUiSession, Remote, Session};
use crate::{
    common::input::{MOUSE_TYPE_DOWN, MOUSE_TYPE_MASK, MOUSE_TYPE_UP},
    kcp_stream::KcpStream,
    trusted_devices::client::Session as TrustedDevice,
    zhidie::reroute::{still_available, Activity, Watch, PRECONNECT},
};
use base::message_proto::{
    back_notification, cliprdr, file_action, file_transfer_send_request::FileType, message, misc,
    option_message::BoolOption, Cliprdr, Hash, Message,
};
use hbb_common::{
    bytes::BytesMut,
    config::LocalConfig,
    log,
    protobuf::Message as _,
    rendezvous_proto::ConnType,
    sha2::{Digest, Sha256},
    tokio::{
        self,
        sync::{mpsc, oneshot},
        time,
    },
    Stream,
};
use std::{
    collections::VecDeque,
    sync::{Arc, RwLock},
    thread,
    time::{Duration, Instant},
};

// Bounds the video kept while the user is too busy to switch.
const MAX_HELD: usize = 32 << 20;
const LOGIN_REFUSED: &str = "login refused";

type Connection = (
    (
        Stream,
        bool,
        Option<Vec<u8>>,
        Option<KcpStream>,
        &'static str,
    ),
    (i32, String),
);

#[derive(Default)]
pub(super) struct Reroute {
    pub(super) preconnected: Option<Box<Connection>>,
    // What the peer sent before the takeover, its login response included.
    pub(super) buffered: VecDeque<BytesMut>,
    pub(super) trust: Option<TrustedDevice>,
    // The peer still has this session's state, so a login must not replay one-time actions.
    pub(super) resumed: bool,
    login: Option<u32>,
    relay: Option<Box<Relay>>,
}

#[derive(Default)]
struct Relay {
    host: String,
    watch: Watch,
    activity: Activity,
    logged_in: bool,
    // A new login would need a person again, or would undo what one just revoked.
    pinned: bool,
    elevating: bool,
    input_blocked: bool,
    privacy_pending: bool,
    voice: bool,
    print_request: Option<Instant>,
    retired: Arc<RwLock<bool>>,
    pending: Option<Pending>,
}

struct Pending {
    target: String,
    worker: thread::JoinHandle<()>,
    ready: oneshot::Receiver<Result<Ready, &'static str>>,
    deadline: Instant,
}

// Only control channels cross runtimes. The new stream never leaves its owner.
struct Ready {
    metered: bool,
    sender: mpsc::UnboundedSender<Data>,
    accept: oneshot::Sender<oneshot::Receiver<u32>>,
}

pub(super) struct Overlap {
    round: u32,
    start: oneshot::Sender<u32>,
    successor: mpsc::UnboundedSender<Data>,
}

// What the new connection received while the old one still serves the session.
#[derive(Default)]
struct Held {
    messages: VecDeque<BytesMut>,
    size: usize,
    logged_in: bool,
    first_frame: bool,
}

impl Held {
    async fn receive<T: InvokeUiSession>(
        &mut self,
        handler: &Session<T>,
        trust: &mut TrustedDevice,
        peer: &mut Stream,
        data: Option<Result<BytesMut, std::io::Error>>,
    ) -> Result<(), &'static str> {
        let Some(Ok(bytes)) = data else {
            return Err("new route closed");
        };
        let msg = Message::parse_from_bytes(&bytes).map_err(|_| "unreadable message")?;
        match msg.union {
            Some(message::Union::Hash(hash)) => {
                // The platform's password opens connections for 90 seconds only.
                let account = handler.lc.read().unwrap().cloud_pc_account.clone();
                let renewed = match account.filter(|_| hash.zhidie_managed) {
                    Some(account) => Some(
                        account
                            .file_transfer_password()
                            .await
                            .ok_or("no new password from the platform")?,
                    ),
                    None => None,
                };
                let login =
                    login_request(&handler.lc.read().unwrap(), &hash, renewed.as_deref())
                        .ok_or("login needs the user")?;
                let login = trust.login(login).await.map_err(|_| "login failed")?;
                return peer.send(&login).await.map_err(|_| "new route closed");
            }
            Some(message::Union::LoginResponse(lr)) => {
                if lr.has_error() {
                    return Err(LOGIN_REFUSED);
                }
                self.logged_in = true;
            }
            Some(message::Union::Misc(m)) if m.has_close_reason() => {
                return Err("closed by the peer");
            }
            // Answered late, it would count as a slow link and lower the quality.
            Some(message::Union::TestDelay(t)) => {
                client::handle_test_delay(t, peer).await;
                return Ok(());
            }
            // Played late, it would stay late.
            Some(message::Union::AudioFrame(_)) => return Ok(()),
            // The old connection gets it too, and by then something newer may have been copied.
            Some(message::Union::Clipboard(_) | message::Union::MultiClipboards(_)) => {
                return Ok(())
            }
            Some(message::Union::VideoFrame(_)) => self.first_frame |= self.logged_in,
            _ => {}
        }
        self.size += bytes.len();
        if self.size > MAX_HELD {
            return Err("waited too long");
        }
        self.messages.push_back(bytes);
        Ok(())
    }
}

// The same login the session made, so it only succeeds without asking anyone.
fn login_request(
    lc: &client::LoginConfigHandler,
    hash: &Hash,
    renewed: Option<&str>,
) -> Option<Message> {
    if must_stay(lc) || lc.hash.salt != hash.salt {
        return None;
    }
    let mut hasher = Sha256::new();
    match renewed {
        Some(password) => hasher.update(Sha256::digest(format!("{password}{}", hash.salt))),
        None => hasher.update(&lc.password),
    }
    hasher.update(&hash.challenge);
    let password = hasher.finalize()[..].to_vec();
    Some(lc.create_login_msg(String::new(), String::new(), password))
}

// The peer keeps the printed data with the connection it announced the job on.
fn is_print_request(msg: &Message) -> bool {
    matches!(&msg.union, Some(message::Union::FileAction(a)) if matches!(&a.union,
        Some(file_action::Union::Send(s)) if s.file_type.enum_value() == Ok(FileType::Printer)))
}
pub(super) async fn next(
    buffered: &mut VecDeque<BytesMut>,
    peer: &mut Stream,
) -> Option<Result<BytesMut, std::io::Error>> {
    if let Some(bytes) = buffered.pop_front() {
        return Some(Ok(bytes));
    }
    peer.next().await
}

impl Overlap {
    // The new connection already shows the session. Only what the old one had on the way is left.
    pub(super) async fn drain<T: InvokeUiSession>(self, ui: &Session<T>, peer: &mut Stream) {
        if self.start.send(self.round).is_err() {
            log::info!("Reroute worker stopped at the takeover");
            return;
        }
        let deadline = time::Instant::now() + Duration::from_secs(3);
        while let Ok(Some(Ok(bytes))) = time::timeout_at(deadline, peer.next()).await {
            let Ok(msg) = Message::parse_from_bytes(&bytes) else {
                continue;
            };
            if is_print_request(&msg) {
                ui.msgbox(
                    "custom-nook-nocancel-hasclose",
                    "打印未完成",
                    "刚才正在切换线路，请重新打印一次",
                    "",
                );
                continue;
            }
            let Some(message::Union::Misc(misc)) = msg.union else {
                continue;
            };
            let reason = match misc.union {
                Some(misc::Union::ChatMessage(c)) => {
                    ui.new_message(c.text);
                    continue;
                }
                Some(misc::Union::CloseReason(reason)) => reason,
                // The peer took a permission back on this connection only.
                Some(misc::Union::PermissionInfo(p)) if !p.enabled => {
                    "Closed manually by the peer".to_owned()
                }
                _ => continue,
            };
            log::info!("Session ended by the peer while switching relays");
            self.successor.send(Data::Close).ok();
            ui.msgbox("error", "Connection Error", &reason, "");
            return;
        }
    }
}
#[cfg(feature = "flutter")]
fn ui<T: InvokeUiSession>(handler: &Session<T>) -> Option<crate::flutter::FlutterSession> {
    crate::flutter::sessions::get_session_by_peer_id(handler.get_id(), ConnType::DEFAULT_CONN)
        .filter(|s| Arc::ptr_eq(&s.lc, &handler.lc))
}

impl Reroute {
    pub(super) fn video_guard(&self) -> Option<Arc<RwLock<bool>>> {
        self.relay.as_ref().map(|r| r.retired.clone())
    }

    pub(super) fn superseded<T: InvokeUiSession>(
        &self,
        handler: &Session<T>,
        round: u32,
        receiver: &mpsc::UnboundedReceiver<Data>,
    ) -> bool {
        if let Some(r) = &self.relay {
            // A Flutter session's initial thread isn't in Session::thread. A manual
            // reconnect can therefore advance the round without queuing Close.
            if (r.pending.is_some() || self.login.is_some() || r.watch.evaluating())
                && receiver.is_empty()
                && handler
                    .connection_round_state
                    .lock()
                    .unwrap()
                    .is_round_gt(round)
            {
                *r.retired.write().unwrap() = true;
                log::info!("Reroute cancelled: session reconnected");
                return true;
            }
        }
        false
    }

    pub(super) fn disconnected<T: InvokeUiSession>(&mut self, handler: &Session<T>, round: u32) {
        let pending = self.relay.as_mut().and_then(|r| r.pending.take()).is_some();
        if self.login.is_some() || pending {
            let mut state = handler.connection_round_state.lock().unwrap();
            if !state.is_round_gt(round) {
                state.reroute.failed(Instant::now());
            }
            log::info!("Reroute cancelled: session ended before login");
        } else if self.relay.as_ref().is_some_and(|r| r.watch.evaluating()) {
            log::info!("Reroute cancelled: session ended during evaluation");
        }
        if self.login.is_none() && !pending {
            // The reconnect picks its route afresh, and the cool-down after the last switch would
            // only keep it on a slow one.
            let mut state = handler.connection_round_state.lock().unwrap();
            if !state.is_round_gt(round) {
                state.reroute = Default::default();
            }
        }
    }

    pub(super) fn logged_in<T: InvokeUiSession>(&mut self, handler: &Session<T>) {
        let Some(round) = self.login.take() else {
            return;
        };
        let mut state = handler.connection_round_state.lock().unwrap();
        if !state.connected_round(round) {
            return;
        }
        state.reroute.switched(Instant::now());
        drop(state);
        handler.lc.write().unwrap().zhidie_rerouting = false;
        log::info!("Reroute succeeded");
        #[cfg(feature = "flutter")]
        if let Some(ui) = ui(handler) {
            ui.reroute_toast();
        }
    }

    pub(super) fn observe_ui(&mut self, data: &Data) {
        let Some(r) = self.relay.as_mut() else { return };
        match data {
            Data::ElevateDirect | Data::ElevateWithLogon(..) => r.elevating = true,
            Data::NewVoiceCall => r.voice = true,
            Data::CloseVoiceCall => r.voice = false,
            Data::Message(msg) => self.outgoing(msg),
            _ => {}
        }
    }

    pub(super) fn outgoing(&mut self, msg: &Message) {
        let Some(r) = self.relay.as_mut() else { return };
        match &msg.union {
            Some(message::Union::MouseEvent(m)) => {
                r.activity.input = Some(Instant::now());
                match m.mask & MOUSE_TYPE_MASK {
                    MOUSE_TYPE_DOWN => r.activity.buttons |= m.mask >> 3,
                    MOUSE_TYPE_UP => r.activity.buttons &= !(m.mask >> 3),
                    _ => {}
                }
            }
            Some(message::Union::KeyEvent(_) | message::Union::PointerDeviceEvent(_)) => {
                r.activity.input = Some(Instant::now());
            }
            Some(message::Union::Cliprdr(clip)) => r.clipboard(clip),
            Some(message::Union::Misc(m)) => match &m.union {
                Some(misc::Union::TogglePrivacyMode(toggle)) => r.privacy_pending = toggle.on,
                Some(misc::Union::Option(o)) => {
                    match o.block_input.enum_value() {
                        Ok(BoolOption::Yes) => r.input_blocked = true,
                        Ok(BoolOption::No) => r.input_blocked = false,
                        _ => {}
                    }
                    // The new connection has logged in with the options from before.
                    if r.pending.take().is_some() {
                        log::info!("Reroute cancelled: session options changed");
                    }
                }
                // Text sent around the takeover would be lost, so let a conversation finish.
                Some(misc::Union::ChatMessage(_)) => r.activity.clipboard = Some(Instant::now()),
                _ => {}
            },
            _ => {}
        }
    }

    pub(super) fn observe_peer(&mut self, msg: &Message) {
        let Some(r) = self.relay.as_mut() else { return };
        if is_print_request(msg) {
            r.print_request = Some(Instant::now());
        }
        match &msg.union {
            Some(message::Union::TestDelay(t)) if !t.from_client => {
                r.watch.delay(Instant::now(), t.last_delay);
            }
            Some(message::Union::Cliprdr(clip)) => r.clipboard(clip),
            Some(message::Union::LoginResponse(lr)) => {
                r.pinned |= lr.has_error();
                r.logged_in = !lr.has_error();
            }
            Some(message::Union::VoiceCallRequest(v)) if !v.is_connect => r.voice = false,
            Some(message::Union::VoiceCallResponse(v)) => r.voice = v.accepted,
            Some(message::Union::Misc(m)) => match &m.union {
                Some(misc::Union::ElevationResponse(err)) => r.elevating = err.is_empty(),
                Some(misc::Union::Uac(visible)) => r.elevating = *visible,
                Some(
                    misc::Union::PortableServiceRunning(true)
                    | misc::Union::ForegroundWindowElevated(false),
                ) => r.elevating = false,
                Some(misc::Union::BackNotification(n)) if n.has_privacy_mode_state() => {
                    r.privacy_pending = false;
                }
                Some(misc::Union::BackNotification(n)) => match n.block_input_state() {
                    back_notification::BlockInputState::BlkOnSucceeded => r.input_blocked = true,
                    back_notification::BlockInputState::BlkOnFailed
                    | back_notification::BlockInputState::BlkOffSucceeded => {
                        r.input_blocked = false
                    }
                    _ => {}
                },
                // Those sent before the login are the defaults a new connection gets as well.
                Some(misc::Union::PermissionInfo(p)) => r.pinned |= r.logged_in && !p.enabled,
                Some(misc::Union::ChatMessage(_)) => r.activity.clipboard = Some(Instant::now()),
                _ => {}
            },
            _ => {}
        }
    }
}

impl Relay {
    fn clipboard(&mut self, clip: &Cliprdr) {
        if matches!(
            clip.union,
            Some(
                cliprdr::Union::FormatList(_)
                    | cliprdr::Union::FileContentsRequest(_)
                    | cliprdr::Union::FileContentsResponse(_)
                    | cliprdr::Union::FormatDataRequest(_)
                    | cliprdr::Union::FormatDataResponse(_)
            )
        ) {
            self.activity.clipboard = Some(Instant::now());
        }
    }
}

impl<T: InvokeUiSession> Remote<T> {
    pub(super) fn watch_relay(&mut self, ty: ConnType) {
        if ty == ConnType::DEFAULT_CONN {
            let lc = self.handler.lc.read().unwrap();
            // A support link authorises each connection separately (with or without a VM grant), which
            // can fail or outlast the overlap.
            if lc.zhidie_link().is_some() {
                return;
            }
            if let Some(host) = lc.zhidie_relay_host.clone() {
                self.reroute.relay = Some(Box::new(Relay {
                    host,
                    ..Default::default()
                }));
            }
        }
    }

    pub(super) fn try_reroute(&mut self, round: u32, clipboard_idle: bool) -> Option<Overlap> {
        let r = self.reroute.relay.as_deref_mut()?;
        if !self.is_connected {
            return None;
        }
        let now = Instant::now();
        let handler = &self.handler;
        if r.pinned || must_stay(&handler.lc.read().unwrap()) {
            r.pending = None;
            return None;
        }
        let peer = handler.get_id();
        r.activity.files = !self.read_jobs.is_empty() || !self.write_jobs.is_empty();
        r.activity.busy = !clipboard_idle
            || r.voice
            || self.stop_voice_call_sender.is_some()
            || r.elevating
            || r.input_blocked
            || r.privacy_pending
            || r.print_request
                .is_some_and(|t| now.duration_since(t).as_secs() < 60)
            || busy(&handler.lc.read().unwrap());
        #[cfg(feature = "flutter")]
        let window = if r.watch.evaluating() || r.pending.is_some() {
            ui(handler)
        } else {
            None
        };
        #[cfg(feature = "flutter")]
        if r.watch.evaluating() && window.as_ref().and_then(|w| w.reroute_guard()).is_none() {
            r.activity.busy = true;
        }
        let mut state = handler.connection_round_state.lock().unwrap();
        if !state.connected_round(round) {
            return None;
        }
        let Some(pending) = &mut r.pending else {
            let target = r
                .watch
                .tick(&mut state.reroute, now, &peer, &r.host, &r.activity)?;
            log::info!("Reroute preparing {} -> {target}", r.host);
            let (tx, ready) = oneshot::channel();
            let deadline = now + Duration::from_secs(30);
            let session = handler.clone();
            let host = target.clone();
            match thread::Builder::new().spawn(move || prepare(session, host, deadline, tx)) {
                Ok(worker) => {
                    r.pending = Some(Pending {
                        target,
                        worker,
                        ready,
                        deadline,
                    })
                }
                Err(err) => {
                    state.reroute.failed(now);
                    log::info!("Reroute worker unavailable: {err}");
                }
            }
            return None;
        };
        if now >= pending.deadline {
            r.pending = None;
            state.reroute.failed(now);
            log::info!("Reroute abandoned: preconnection timed out");
            return None;
        }
        drop(state);
        if r.activity.blocked(now) {
            return None;
        }
        // Close and input queue through sender.read(). Keep the empty-queue
        // check and sender replacement atomic with respect to those sends.
        // Never wait here: another thread may take these locks in another order,
        // and the next tick tries again.
        let mut retired = r.retired.try_write().ok()?;
        #[cfg(feature = "flutter")]
        let _window = window.as_ref()?.reroute_guard()?;
        let mut state = handler.connection_round_state.try_lock().ok()?;
        let mut lc = handler.lc.try_write().ok()?;
        let mut sender = handler.sender.try_write().ok()?;
        if !state.connected_round(round)
            || !sender
                .as_ref()
                .is_some_and(|s| s.same_channel(&self.sender))
            || !self.receiver.is_empty()
            || busy(&lc)
            || must_stay(&lc)
        {
            return None;
        }
        let result = match pending.ready.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => return None,
            Err(oneshot::error::TryRecvError::Closed) => Err("worker stopped"),
        };
        let pending = r.pending.take()?;
        let (start, wait) = oneshot::channel();
        let now = Instant::now();
        let ready = match result.and_then(|ready| {
            if now >= pending.deadline {
                return Err("preconnection timed out");
            }
            if r.watch.slow(now).is_none() {
                return Err("old route no longer slow");
            }
            if pending.target == r.host || !still_available(&peer, &pending.target, now) {
                return Err("route no longer available");
            }
            Ok(ready)
        }) {
            Ok(ready) => ready,
            Err(reason) => {
                // Asking again would count towards the peer's limit of failed logins.
                r.pinned |= reason == LOGIN_REFUSED;
                state.reroute.failed(now);
                log::info!("Reroute abandoned: {reason}");
                return None;
            }
        };
        // Reserve the worker before mutating the live session. It waits for
        // start until the old loop has released its file clipboard channel.
        if ready.accept.send(wait).is_err() {
            state.reroute.failed(now);
            log::info!("Reroute abandoned: candidate expired");
            return None;
        }
        *retired = true;
        let round = state.new_round();
        let successor = ready.sender.clone();
        *sender = Some(ready.sender);
        *handler.thread.lock().unwrap() = Some(pending.worker);
        lc.peer_info = None;
        lc.received = false;
        lc.direct = None;
        lc.zhidie_metered_relay = ready.metered;
        lc.zhidie_relay_host = Some(pending.target);
        lc.record_permission = true;
        lc.zhidie_rerouting = true;
        drop(sender);
        drop(lc);
        drop(state);
        self.is_connected = false;
        self.video_threads.clear();
        Some(Overlap {
            round,
            start,
            successor,
        })
    }
}

// Without a password the peer's user let this connection in and would be asked again. And a peer
// that locks when a session ends can be wrong about which of two connections ends it.
fn must_stay(lc: &client::LoginConfigHandler) -> bool {
    lc.password.is_empty()
        || lc.skips_saved_password()
        || lc.lock_after_session_end.v
        // Its password has expired and there is no account to ask for another.
        || (lc.hash.zhidie_managed && lc.cloud_pc_account.is_none())
}

fn busy(lc: &client::LoginConfigHandler) -> bool {
    lc.record_state
        || lc.privacy_mode.v
        || lc.is_restarting_remote_device()
        || lc.peer_info.as_ref().is_some_and(|pi| {
            !pi.windows_sessions.sessions.is_empty() && lc.selected_windows_session_id.is_none()
        })
}

#[tokio::main(flavor = "current_thread")]
async fn prepare<T: InvokeUiSession>(
    handler: Session<T>,
    target: String,
    deadline: Instant,
    mut ready: oneshot::Sender<Result<Ready, &'static str>>,
) {
    let isolated = Session::<T>::default();
    {
        let lc = handler.lc.read().unwrap();
        let mut copy = isolated.lc.write().unwrap();
        copy.id = lc.id.clone();
        copy.conn_type = ConnType::DEFAULT_CONN;
        copy.other_server = lc.other_server.clone();
        copy.switch_uuid = lc.switch_uuid.clone();
        // Only a relay can win. This also prevents set_direct_failure writing the peer file.
        copy.force_relay = true;
        copy.policy_relay = true;
    }
    let deadline = time::Instant::from_std(deadline);
    let token = LocalConfig::get_option("access_token");
    let open = async {
        let key = crate::get_key(false).await;
        let mut connection = Box::pin(Client::start(
            &isolated.get_id(),
            &key,
            &token,
            ConnType::DEFAULT_CONN,
            isolated.clone(),
        ))
        .await
        .map_err(|_| "connection or handshake failed")?;
        if !connection.0 .0.is_secured() {
            return Err("unsecured connection");
        }
        let metered = {
            let lc = isolated.lc.read().unwrap();
            if lc.zhidie_relay_host.as_deref() != Some(target.as_str()) {
                return Err("same or unexpected route");
            }
            lc.zhidie_metered_relay
        };
        let (peer, _, pk, _, _) = &mut connection.0;
        let mut trust = TrustedDevice::new(&handler.lc.read().unwrap(), true, pk.as_deref())
            .map_err(|_| "login needs the user")?;
        // Nothing of the session changes hands until the new route shows its picture.
        let mut held = Held::default();
        while !held.first_frame {
            let data = peer.next().await;
            held.receive(&handler, &mut trust, peer, data).await?;
        }
        Ok((key, connection, metered, held, trust))
    };
    let result = tokio::select! {
        _ = ready.closed() => return,
        result = time::timeout_at(deadline, PRECONNECT.scope((), open)) => {
            result.unwrap_or(Err("preconnection timed out"))
        }
    };
    let (key, mut connection, metered, mut held, mut trust) = match result {
        Ok(result) => result,
        Err(reason) => {
            if ready.send(Err(reason)).is_err() {
                log::trace!("Reroute cancelled during dial");
            }
            return;
        }
    };
    let (sender, receiver) = mpsc::unbounded_channel();
    let (accept, mut accepted) = oneshot::channel();
    if ready
        .send(Ok(Ready {
            metered,
            sender: sender.clone(),
            accept,
        }))
        .is_err()
    {
        return;
    }
    let peer = &mut connection.0 .0;
    // The longer it waits, the older the picture it starts with.
    let deadline = deadline.min(time::Instant::now() + Duration::from_secs(8));
    let start = loop {
        let given_up = tokio::select! {
            biased;
            start = &mut accepted => match start {
                Ok(start) => break start,
                Err(_) => "cancelled",
            },
            _ = time::sleep_until(deadline) => "the session stayed busy",
            data = peer.next() => match held.receive(&handler, &mut trust, peer, data).await {
                Ok(()) => continue,
                Err(reason) => reason,
            },
        };
        // The session may have accepted at this very moment, and then counts on this thread.
        accepted.close();
        match accepted.try_recv() {
            Ok(start) => break start,
            Err(_) => {
                log::info!("Reroute dropped the new route: {given_up}");
                return;
            }
        }
    };
    let Ok(round) = start.await else { return };
    *handler.server_keyboard_enabled.write().unwrap() = true;
    *handler.server_file_transfer_enabled.write().unwrap() = true;
    *handler.server_clipboard_enabled.write().unwrap() = true;
    #[cfg(feature = "flutter")]
    if let Some(ui) = ui(&handler) {
        ui.begin_reroute();
    }
    #[cfg(not(any(feature = "flutter", target_os = "ios")))]
    Client::try_stop_clipboard();
    log::info!("Reroute taking over on {target}");
    let mut remote = Remote::new(handler, receiver, sender);
    remote.reroute.preconnected = Some(Box::new(connection));
    remote.reroute.login = Some(round);
    remote.reroute.buffered = held.messages;
    remote.reroute.trust = Some(trust);
    remote.reroute.resumed = true;
    Box::pin(remote.io_loop(&key, &token, round)).await;
    remote.sync_jobs_status_to_local().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    // The password a cloud PC session started with has usually expired by the time a route slows.
    #[test]
    fn zhidie_managed_login_uses_the_renewed_password() {
        let hash = Hash {
            salt: "salt".into(),
            challenge: "challenge".into(),
            zhidie_managed: true,
            ..Default::default()
        };
        let mut lc = client::LoginConfigHandler::default();
        lc.password = vec![1; 32];
        lc.hash = hash.clone();
        assert!(login_request(&lc, &hash, None).is_none());
        lc.cloud_pc_account = crate::zhidie_managed::CloudPcAccount::for_token("1", "token");
        let login = login_request(&lc, &hash, Some("renewed")).unwrap();
        let h1 = Sha256::digest("renewedsalt");
        let expected = Sha256::digest([h1.as_slice(), b"challenge"].concat());
        assert_eq!(
            login.login_request().password.to_vec(),
            expected.to_vec()
        );
    }
}
