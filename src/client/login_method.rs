use super::LoginConfigHandler;
use hbb_common::config::LocalConfig;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const DENIED: &str = "没有文件传输连接许可，请重新打开客服机位链接";
const NETWORK: &str = "无法连接授权平台，请检查网络后重试";

#[derive(Default, PartialEq, Eq)]
pub(super) enum LoginMethod {
    #[default]
    Automatic,
    RequestApproval,
    ZhidieLink(ZhidieLink),
    ZhidieFile,
}

#[derive(Clone, PartialEq, Eq, serde::Deserialize)]
pub(super) struct ZhidieLink {
    id: String,
    #[serde(rename = "ref")]
    slot: String,
    api: String,
    token_hash: [u8; 32],
    retry_vm_grant: bool,
    consent: bool,
    debug_password: Option<String>,
}

impl ZhidieLink {
    fn parse(method: &str, id: &str) -> Option<Self> {
        let link: Self = if let Some(json) = method.strip_prefix("zhidie-link:") {
            serde_json::from_str(json).ok()?
        } else {
            let slot = method.strip_prefix("zhidie-vm-grant:vm:")?;
            Self {
                id: id.to_owned(),
                slot: format!("vm:{slot}"),
                api: crate::ui_interface::get_api_server(),
                token_hash: Sha256::digest(LocalConfig::get_option("access_token")).into(),
                retry_vm_grant: true,
                consent: false,
                debug_password: None,
            }
        };
        let number = link
            .slot
            .strip_prefix("vm:")
            .or_else(|| link.slot.strip_prefix("host:"))?;
        if number.is_empty()
            || number.starts_with('0')
            || number.len() > 19
            || !number.bytes().all(|b| b.is_ascii_digit())
            || link.id != id
            || (link.retry_vm_grant && !link.slot.starts_with("vm:"))
        {
            return None;
        }
        Some(link)
    }

    fn file_request(
        &self,
        token: &str,
        api: &str,
    ) -> Result<reqwest::RequestBuilder, &'static str> {
        if token.is_empty() || self.api != api || self.token_hash != Sha256::digest(token)[..] {
            return Err("登录账号或平台已变更，请重新打开客服机位链接");
        }
        let mut body = json!({"id": self.id, "ref": self.slot});
        if self.consent {
            body["consent"] = json!(true);
            if let Some(password) = &self.debug_password {
                body["debug_password"] = json!(password);
            }
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .map_err(|_| NETWORK)?;
        let url = format!("{}/zhidie/connect/grant", api.trim_end_matches('/'));
        Ok(client.post(url).bearer_auth(token).json(&body))
    }

    fn file_response(
        &self,
        status: reqwest::StatusCode,
        body: &Value,
    ) -> Result<String, &'static str> {
        if !status.is_success() {
            // Never pass a server-supplied string (it may echo credentials) to the UI or log.
            return Err(match body["code"].as_str().or_else(|| body["error"].as_str()) {
                Some("consent_required" | "请先取得客户同意") => "请先取得客户同意，再重新打开客服机位链接",
                Some("客户已关闭调试，请取得同意并输入调试密码") => "客户已关闭调试，请重新连接并输入调试密码",
                Some("device_ref_mismatch" | "设备与客服台机位不一致") => "设备与客服台机位不一致",
                Some("同一机位存在多个登记设备，暂停连接") => "同一机位存在多个登记设备，暂停连接",
                Some("设备未就绪、租期已结束或当前账号没有连接权限") => "设备未就绪、租期已结束或当前账号没有连接权限",
                Some("连接授权过多，请稍后重试") => "连接授权过多，请稍后重试",
                Some("password_change_required" | "请先修改初始密码") => "请先修改初始密码",
                _ if status == reqwest::StatusCode::UNAUTHORIZED => "登录已失效，请重新登录",
                _ => DENIED,
            });
        }
        if body["ref"].as_str() != Some(self.slot.as_str()) {
            return Err("平台未核验设备与机位的归属，已取消连接");
        }
        body["password"]
            .as_str()
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .ok_or(DENIED)
    }

    pub(super) async fn renew(&self, id: &str, original: &str, token: &str) -> Option<String> {
        if token.is_empty()
            || original.is_empty()
            || self.api != crate::ui_interface::get_api_server()
        {
            return None;
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .ok()?;
        let response = client
            .post(format!("{}/zhidie/connect/grant", self.api))
            .bearer_auth(token)
            .json(&serde_json::json!({"id": id, "ref": self.slot, "retry_password": original}))
            .send()
            .await
            .ok()?;
        if response.status() == reqwest::StatusCode::FORBIDDEN {
            #[cfg(feature = "flutter")]
            if let Ok(body) = response.json::<serde_json::Value>().await {
                if body["code"] == "password_change_required" {
                    crate::flutter::push_global_event(
                        crate::flutter::APP_TYPE_MAIN,
                        serde_json::json!({"name": "password_change_required"}).to_string(),
                    );
                }
            }
            return None;
        }
        let result: serde_json::Value = response.error_for_status().ok()?.json().await.ok()?;
        let password = result["password"].as_str()?;
        if result["ref"].as_str() != Some(self.slot.as_str())
            || password.is_empty()
            || password == original
        {
            return None;
        }
        Some(password.to_owned())
    }
}

// Resolve the live remote session again on each file handshake. Its debug password
// and consent never travel in a conn token or outlive the originating session.
fn remote_link(id: &str, sid: u64) -> Option<ZhidieLink> {
    #[cfg(feature = "flutter")]
    {
        use hbb_common::rendezvous_proto::ConnType;
        let session = crate::flutter::sessions::get_session_by_peer_id(
            id.to_owned(), ConnType::DEFAULT_CONN,
        )?;
        if !session.connection_round_state.lock().unwrap().is_connected() {
            return None;
        }
        let lc = session.lc.read().unwrap();
        if lc.session_id != sid || lc.id != id || !lc.hash.zhidie_managed || lc.password.is_empty() {
            return None;
        }
        lc.zhidie_link().cloned()
    }
    #[cfg(not(feature = "flutter"))]
    {
        let _ = (id, sid);
        None
    }
}

fn parse_file_grant_body<E>(body: Result<bytes::Bytes, E>) -> Result<Value, &'static str> {
    let bytes = body.map_err(|_| NETWORK)?;
    serde_json::from_slice(&bytes).map_err(|_| DENIED)
}

// The proxy in front of the platform answers these itself, with an HTML page: the platform never
// saw the request, so it is not a refusal.
fn gateway_failure(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 502 | 503 | 504)
}

pub(super) async fn file_password(id: &str, sid: u64, managed: bool) -> Result<String, &'static str> {
    if !managed {
        return Err(DENIED);
    }
    let link = remote_link(id, sid).ok_or(DENIED)?;
    let token = LocalConfig::get_option("access_token");
    let api = crate::ui_interface::get_api_server();
    let response = link
        .file_request(&token, &api)?
        .send()
        .await
        .map_err(|_| NETWORK)?;
    let status = response.status();
    if gateway_failure(status) {
        return Err(NETWORK);
    }
    let body = parse_file_grant_body(response.bytes().await)?;
    if token != LocalConfig::get_option("access_token")
        || api != crate::ui_interface::get_api_server()
        || remote_link(id, sid).as_ref() != Some(&link)
    {
        return Err(DENIED);
    }
    link.file_response(status, &body)
}

impl LoginConfigHandler {
    pub(super) fn zhidie_file_source(&self) -> Option<(String, u64)> {
        matches!(self.login_method, LoginMethod::ZhidieFile)
            .then(|| (self.id.clone(), self.session_id))
    }

    pub(crate) fn set_login_method(&mut self, method: &str) -> bool {
        self.login_method = match method {
            "request-approval" => LoginMethod::RequestApproval,
            _ => match ZhidieLink::parse(method, &self.id) {
                Some(link) => LoginMethod::ZhidieLink(link),
                None => return false,
            },
        };
        true
    }

    pub(crate) fn skips_saved_password(&self) -> bool {
        matches!(self.login_method, LoginMethod::RequestApproval)
    }

    pub(super) fn zhidie_link(&self) -> Option<&ZhidieLink> {
        match &self.login_method {
            LoginMethod::ZhidieLink(link) => Some(link),
            _ => None,
        }
    }

    pub(super) fn zhidie_vm_grant(&self) -> Option<&ZhidieLink> {
        self.zhidie_link().filter(|link| link.retry_vm_grant)
    }

    pub(crate) fn get_login_method(&self) -> &'static str {
        match self.login_method {
            LoginMethod::RequestApproval => "request-approval",
            _ => "",
        }
    }
}

#[cfg(test)]
mod zhidie_file_tests {
    use super::*;
    use reqwest::StatusCode;

    const API: &str = "https://platform.invalid";
    const TOKEN: &str = "test-account-token";

    fn method(slot: &str, consent: bool) -> String {
        let hash: [u8; 32] = Sha256::digest(TOKEN).into();
        let context = json!({
            "id": "peer17", "ref": slot, "api": API, "token_hash": hash,
            "retry_vm_grant": slot.starts_with("vm:"), "consent": consent,
            "debug_password": "test-debug-password",
        });
        format!("zhidie-link:{context}")
    }

    #[test]
    fn file_grant_uses_original_slot_and_only_confirmed_consent() {
        for (slot, consent) in [("vm:17", false), ("vm:17", true), ("host:9", false)] {
            let method = method(slot, consent);
            assert!(ZhidieLink::parse(&method, "other").is_none());
            let link = ZhidieLink::parse(&method, "peer17").unwrap();
            assert!(link.file_request("switched", API).is_err());
            assert!(link.file_request(TOKEN, "https://other.invalid").is_err());
            let request = link.file_request(TOKEN, API).unwrap().build().unwrap();
            assert_eq!(request.method(), reqwest::Method::POST);
            assert_eq!(request.url().as_str(), "https://platform.invalid/zhidie/connect/grant");
            assert!(request.headers()["authorization"] == "Bearer test-account-token");
            let body: Value =
                serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
            let mut expected = json!({"id": "peer17", "ref": slot});
            if consent {
                expected["consent"] = json!(true);
                expected["debug_password"] = json!("test-debug-password");
            }
            assert!(body == expected);
            assert!(!format!("{request:?}").contains("test-"));
            let reply = json!({"ref": slot, "password": "fresh-grant"});
            assert!(link.file_response(StatusCode::OK, &reply).unwrap() == "fresh-grant");
        }
    }

    #[test]
    fn file_grant_body_distinguishes_reset_from_invalid_json() {
        use std::io::ErrorKind;

        let parse = parse_file_grant_body::<ErrorKind>;
        assert_eq!(parse(Err(ErrorKind::ConnectionReset)), Err(NETWORK));
        assert_eq!(parse(Ok("{".into())), Err(DENIED));
        assert_eq!(parse(Ok("{}".into())), Ok(json!({})));
        for code in [502u16, 503, 504] {
            assert!(gateway_failure(StatusCode::from_u16(code).unwrap()));
        }
        for code in [200u16, 401, 403, 409, 429, 500] {
            assert!(!gateway_failure(StatusCode::from_u16(code).unwrap()));
        }
    }

    #[test]
    fn rejected_file_grant_reports_only_safe_reasons() {
        let link = ZhidieLink::parse(&method("vm:17", true), "peer17").unwrap();
        let denied = |reason| {
            let body = json!({"error": reason, "ref": "vm:17", "password": "private-grant"});
            link.file_response(StatusCode::FORBIDDEN, &body).unwrap_err()
        };
        assert_eq!(denied("设备与客服台机位不一致"), "设备与客服台机位不一致");
        assert_eq!(denied("test-account-token test-debug-password private-grant"), DENIED);
        let wrong = json!({"ref": "vm:18", "password": "private-grant"});
        assert_eq!(link.file_response(StatusCode::OK, &wrong).unwrap_err(),
            "平台未核验设备与机位的归属，已取消连接");
    }

    #[cfg(feature = "flutter")]
    #[test]
    fn link_token_only_resolves_the_original_live_remote() {
        use crate::{
            client::ConnToken,
            flutter::{sessions, FlutterHandler},
            ui_session_interface::Session,
        };
        use hbb_common::rendezvous_proto::ConnType;
        use std::sync::Arc;

        let remote = Arc::new(Session::<FlutterHandler>::default());
        let window = uuid::Uuid::new_v4();
        let raw = {
            let mut lc = remote.lc.write().unwrap();
            lc.initialize("peer17".into(), ConnType::DEFAULT_CONN, None, false, None, None,
                None, &method("vm:17", true));
            lc.hash.zhidie_managed = true;
            lc.password = vec![7; 32];
            lc.get_conn_token().unwrap()
        };
        let token: ConnToken = serde_json::from_str(&raw).unwrap();
        assert!(token.zhidie_link && token.password.is_empty() && !raw.contains("test-"));
        let mut file = LoginConfigHandler::default();
        file.initialize("peer17".into(), ConnType::FILE_TRANSFER, None, false, None, None,
            Some(raw), "");
        let (id, sid) = file.zhidie_file_source().unwrap();
        remote.connection_round_state.lock().unwrap().set_connected();
        sessions::insert_session(window, ConnType::DEFAULT_CONN, remote.clone());
        let link = remote_link(&id, sid).unwrap();
        assert!(link.file_request(TOKEN, API).is_ok());
        assert!(remote_link("other", sid).is_none());
        assert!(remote_link(&id, 0).is_none());
        remote.connection_round_state.lock().unwrap().set_disconnected(0);
        assert!(remote_link(&id, sid).is_none());
        sessions::remove_session_by_session_id(&window);
        assert!(remote_link(&id, sid).is_none());
    }
}

#[cfg(all(test, feature = "flutter"))]
mod tests {
    use crate::{client, flutter::FlutterHandler, ui_session_interface::Session};
    use base::message_proto::{Hash, Message, PeerInfo};
    use hbb_common::{
        config::PeerConfig, protobuf::Message as _, rendezvous_proto::ConnType, tcp::FramedStream,
        tokio, Stream,
    };
    use sha2::{Digest, Sha256};

    async fn connection() -> (Stream, Stream) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (socket, addr) = listener.accept().await.unwrap();
        (
            Stream::Tcp(FramedStream::from(client, listener.local_addr().unwrap())),
            Stream::Tcp(FramedStream::from(socket, addr)),
        )
    }

    async fn received_password(peer: &mut Stream) -> Vec<u8> {
        let bytes = peer.next_timeout(3000).await.unwrap().unwrap();
        Message::parse_from_bytes(&bytes)
            .unwrap()
            .login_request()
            .password
            .to_vec()
    }

    #[tokio::test]
    async fn vm_grant_handshake_uses_the_new_password_on_retry() {
        let (mut stream, mut peer) = connection().await;
        let session = Session::<FlutterHandler>::default();
        assert!(session
            .lc
            .write()
            .unwrap()
            .set_login_method("zhidie-vm-grant:vm:42"));
        let hash = Hash {
            salt: "salt".into(),
            challenge: "challenge".into(),
            zhidie_managed: true,
            ..Default::default()
        };
        for password in ["initial-grant", "renewed-grant"] {
            assert!(client::handle_hash(
                session.lc.clone(),
                password,
                hash.clone(),
                &session,
                &mut Default::default(),
                &mut stream,
            )
            .await);
            let h1 = Sha256::digest(format!("{password}salt"));
            let expected = Sha256::digest([h1.as_slice(), b"challenge"].concat());
            assert_eq!(received_password(&mut peer).await, expected.to_vec());
        }
    }

    #[tokio::test]
    async fn zhidie_unverified_managed_claim_preserves_saved_login() {
        let (mut stream, mut peer) = connection().await;
        let session = Session::<FlutterHandler>::default();
        {
            let mut login = session.lc.write().unwrap();
            login.id = format!("managed-hash-test-{}", uuid::Uuid::new_v4());
            login.config.password = vec![3; 32];
        }
        let mut trust = Default::default();
        assert!(!client::handle_hash(
            session.lc.clone(),
            "",
            Hash {
                zhidie_managed: true,
                ..Default::default()
            },
            &session,
            &mut trust,
            &mut stream,
        ).await);
        assert!(session.lc.read().unwrap().get_option("zhidie-managed-peer").is_empty());
        assert!(client::handle_hash(
            session.lc.clone(), "", Hash::default(), &session, &mut trust, &mut stream,
        ).await);
        assert_eq!(received_password(&mut peer).await.len(), 32);
    }

    #[test]
    fn session_creation_initializes_login_method() {
        let remote_id = hbb_common::config::LocalConfig::get_remote_id();
        for method in ["", "request-approval"] {
            let session_id = uuid::Uuid::new_v4();
            let result = crate::flutter_ffi::session_add_sync(
                session_id,
                format!("login-method-init-{}", session_id),
                false,
                false,
                false,
                false,
                false,
                String::new(),
                false,
                String::new(),
                false,
                None,
                method.to_owned(),
            );
            let monitor_session_id = uuid::Uuid::new_v4();
            let monitor_result = crate::flutter_ffi::session_add_existed_sync(
                format!("login-method-init-{}", session_id),
                monitor_session_id,
                vec![0],
                false,
            );
            let methods = [session_id, monitor_session_id].map(|id| {
                crate::flutter_ffi::session_get_common_sync(
                    id,
                    "login_method".to_owned(),
                    String::new(),
                )
                .0
            });
            crate::flutter::sessions::remove_session_by_session_id(&monitor_session_id);
            let session = crate::flutter::sessions::remove_session_by_session_id(&session_id);
            hbb_common::config::LocalConfig::set_remote_id(&remote_id);
            assert!(result.0.is_empty(), "{}", result.0);
            assert!(monitor_result.0.is_empty(), "{}", monitor_result.0);
            assert_eq!(methods, [Some(method.to_owned()), Some(method.to_owned())]);
            let session = session.unwrap();
            let request = session
                .lc
                .read()
                .unwrap()
                .create_login_msg(String::new(), String::new(), vec![1; 32]);
            assert_eq!(
                request.login_request().password.is_empty(),
                method == "request-approval"
            );
        }
    }

    #[tokio::test]
    async fn configured_passwords_are_skipped_only_for_the_selected_connection() {
        for conn_type in [
            ConnType::DEFAULT_CONN,
            ConnType::FILE_TRANSFER,
            ConnType::VIEW_CAMERA,
            ConnType::PORT_FORWARD,
            ConnType::RDP,
            ConnType::TERMINAL,
        ] {
            for skip in [false, true] {
                let session = Session::<FlutterHandler>::default();
                {
                    let mut lc = session.lc.write().unwrap();
                    lc.id = format!("skip-saved-password-test-{}", uuid::Uuid::new_v4());
                    lc.conn_type = conn_type;
                    lc.config.password = vec![1; 32];
                    lc.password = vec![2; 32];
                    lc.shared_password = Some("shared password".into());
                    let token = lc.get_conn_token();
                    if skip {
                        assert!(lc.set_login_method("request-approval"));
                    }
                    assert_eq!(lc.get_conn_token(), token);
                    let request = lc.create_login_msg(String::new(), String::new(), vec![4; 32]);
                    assert_eq!(request.login_request().password.is_empty(), skip);
                }
                let (mut stream, mut peer) = connection().await;
                assert!(
                    client::handle_hash(
                        session.lc.clone(),
                        "preset password",
                        Hash {
                            salt: "salt".into(),
                            challenge: "challenge".into(),
                            ..Default::default()
                        },
                        &session,
                        &mut Default::default(),
                        &mut stream,
                    )
                    .await
                );
                let password = received_password(&mut peer).await;
                assert_eq!(password.is_empty(), skip);
            }
        }
    }

    #[tokio::test]
    async fn admin_terminal_waits_for_os_credentials_before_requesting_approval() {
        let session = Session::<FlutterHandler>::default();
        {
            let mut lc = session.lc.write().unwrap();
            lc.conn_type = ConnType::TERMINAL;
            lc.is_terminal_admin = true;
            assert!(lc.set_login_method("request-approval"));
        }
        let (mut stream, mut peer) = connection().await;
        let mut trust = Default::default();
        assert!(
            client::handle_hash(
                session.lc.clone(),
                "preset password",
                Hash::default(),
                &session,
                &mut trust,
                &mut stream,
            )
            .await
        );
        assert!(peer.next_timeout(50).await.is_none());
        client::handle_login_from_ui(
            session.lc.clone(),
            "administrator".into(),
            "os password".into(),
            String::new(),
            false,
            &mut trust,
            &mut stream,
        )
        .await
        .unwrap();
        let bytes = peer.next_timeout(3000).await.unwrap().unwrap();
        let message = Message::parse_from_bytes(&bytes).unwrap();
        let login = message.login_request();
        assert!(login.password.is_empty());
        assert_eq!(login.os_login.username, "administrator");
        assert_eq!(login.os_login.password, "os password");
    }

    #[test]
    fn request_approval_does_not_save_personal_ab_password() {
        for request_approval in [false, true] {
            let mut lc = client::LoginConfigHandler::default();
            lc.id = format!("request-approval-ab-password-test-{}", uuid::Uuid::new_v4());
            lc.password = vec![3; 32];
            lc.password_source = client::PasswordSource::PersonalAb(lc.password.clone());
            if request_approval {
                assert!(lc.set_login_method("request-approval"));
            }
            lc.handle_peer_info(&PeerInfo::default());
            let saved = PeerConfig::load(&lc.id).password;
            PeerConfig::remove(&lc.id);
            assert_eq!(
                saved,
                if request_approval {
                    Vec::new()
                } else {
                    lc.password
                }
            );
        }
    }

    #[tokio::test]
    async fn request_approval_preserves_saved_password() {
        let (mut stream, mut peer) = connection().await;
        let id = format!("skip-saved-password-test-{}", uuid::Uuid::new_v4());
        let mut config = PeerConfig::default();
        config.password = vec![3; 32];
        config.store(&id);
        let session = Session::<FlutterHandler>::default();
        {
            let mut lc = session.lc.write().unwrap();
            lc.initialize(
                id.clone(),
                ConnType::DEFAULT_CONN,
                None,
                false,
                None,
                None,
                None,
                "",
            );
            assert!(!lc.set_login_method("password"));
            assert!(lc.set_login_method("request-approval"));
        }
        assert!(
            client::handle_hash(
                session.lc.clone(),
                "",
                Hash::default(),
                &session,
                &mut Default::default(),
                &mut stream,
            )
            .await
        );
        let first = received_password(&mut peer).await;
        assert!(first.is_empty());
        session
            .lc
            .write()
            .unwrap()
            .handle_peer_info(&PeerInfo::default());
        let saved = PeerConfig::load(&id).password;
        PeerConfig::remove(&id);
        assert_eq!(saved, config.password);
    }
}
