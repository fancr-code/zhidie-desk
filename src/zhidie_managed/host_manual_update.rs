use super::HostUpdate;
#[cfg(windows)]
use hbb_common::tokio;
use serde_json::Value;

const CHECK_FAILED: &str = "检查更新失败，请稍后重试";
const SIGNATURE_FAILED: &str = "更新签名校验不通过，已拒绝更新";
const VERSION_MISSING: &str = "正式版更新清单缺少版本号，请联系管理员";
const PAUSED: &str = "正式版更新已暂停，请稍后重试";
const CHECK_AGAIN: &str = "可安装版本已变更，请重新检查更新";
const SETTINGS_DISABLED: &str = "管理员已禁用设置，无法手动更新";
const ADMIN_REQUIRED: &str = "安装更新需要 Windows 管理员授权";

fn require_confirmed_offer(
    expected: &HostUpdate,
    current: Result<Option<HostUpdate>, &'static str>,
) -> Result<(), &'static str> {
    if current?.as_ref() != Some(expected) {
        return Err(CHECK_AGAIN);
    }
    Ok(())
}

fn request_policy(action: Option<&str>, disabled: bool, admin: bool) -> Result<(), &'static str> {
    if disabled {
        return Err(SETTINGS_DISABLED);
    }
    if action == Some("install") && !admin {
        return Err(ADMIN_REQUIRED);
    }
    Ok(())
}

fn check_result(
    response: hbb_common::ResultType<Value>,
    current_build: u64,
    verify: impl FnOnce(&Value) -> hbb_common::ResultType<HostUpdate>,
) -> Result<Option<HostUpdate>, &'static str> {
    let response = response.map_err(|_| CHECK_FAILED)?;
    match response["status"].as_str() {
        Some("latest") => Ok(None),
        Some("paused") => Err(PAUSED),
        Some("available") => {
            let update = verify(&response["update_signed"]).map_err(|_| SIGNATURE_FAILED)?;
            if !update.wanted(current_build) {
                return Err(CHECK_FAILED);
            }
            if update.version.is_none() {
                return Err(VERSION_MISSING);
            }
            Ok(Some(update))
        }
        _ => Err(CHECK_FAILED),
    }
}

#[cfg(windows)]
mod windows {
    use super::super::{
        build_number, config, install_host_update, post_json, verify_host_update_offer, Config,
        HostUpdateGuard, OPT_TOKEN, UPDATE_RUNNING,
    };
    use super::{check_result, request_policy, require_confirmed_offer, HostUpdate, CHECK_AGAIN, CHECK_FAILED};
    use serde_json::json;
    use std::sync::{atomic::Ordering::SeqCst, Mutex};

    const UPDATING: &str = "正在更新，请稍候";
    const CHECKING: &str = "正在检查更新，请稍候";
    const BIND_FIRST: &str = "请先将被控端绑定到云电脑平台";

    enum Status {
        Idle,
        Checking,
        Latest,
        Available(HostUpdate, String, uuid::Uuid),
        Updating,
        Failed(&'static str),
    }

    static STATUS: Mutex<Status> = Mutex::new(Status::Idle);

    fn fetch(token: &str) -> Result<Option<HostUpdate>, &'static str> {
        check_result(
            post_json(
                "update/check",
                json!({
                    "id": Config::get_id(), "token": token, "build": build_number(),
                }),
            ),
            build_number(),
            verify_host_update_offer,
        )
    }

    pub(in crate::zhidie_managed) fn recheck_offer(offer: &HostUpdate, token: &str) -> Result<(), &'static str> {
        require_confirmed_offer(offer, fetch(token))?;
        request_policy(Some("install"), config::is_disable_settings() || config::is_disable_installation(), true)
    }

    fn status() -> String {
        let status = STATUS.lock().unwrap();
        let (state, offer, error) = if UPDATE_RUNNING.load(SeqCst) {
            ("updating", None, "")
        } else {
            match &*status {
                Status::Idle => ("idle", None, ""),
                Status::Checking => ("checking", None, ""),
                Status::Latest => ("latest", None, ""),
                Status::Available(offer, _, id) => ("available", Some((offer, id)), ""),
                Status::Updating => ("updating", None, ""),
                Status::Failed(error) => ("failed", None, *error),
            }
        };
        json!({
            "state": state,
            "current_version": crate::VERSION,
            "current_build": build_number(),
            "version": offer.and_then(|(offer, _)| offer.version.as_deref()),
            "build": offer.map(|(offer, _)| offer.build),
            "confirmation": offer.map(|(_, id)| id.simple().to_string()),
            "error": error,
        })
        .to_string()
    }

    fn start_check(token: String) -> Result<(), &'static str> {
        let mut status = STATUS.lock().unwrap();
        if UPDATE_RUNNING.load(SeqCst) {
            return Err(UPDATING);
        }
        if matches!(*status, Status::Checking) {
            return Err(CHECKING);
        }
        *status = Status::Checking;
        if std::thread::Builder::new()
            .name("zhidie-host-update-check".to_owned())
            .spawn(move || {
                let result = fetch(&token);
                *STATUS.lock().unwrap() = if Config::get_option(OPT_TOKEN) != token {
                    Status::Failed(CHECK_AGAIN)
                } else {
                    match result {
                        Ok(Some(update)) => Status::Available(update, token, uuid::Uuid::new_v4()),
                        Ok(None) => Status::Latest,
                        Err(error) => Status::Failed(error),
                    }
                };
            })
            .is_err()
        {
            *status = Status::Failed(CHECK_FAILED);
            return Err(CHECK_FAILED);
        }
        Ok(())
    }

    fn start_install(token: String, confirmation: Option<&str>) -> Result<(), &'static str> {
        let mut status = STATUS.lock().unwrap();
        let guard = HostUpdateGuard::acquire(&UPDATE_RUNNING).ok_or(UPDATING)?;
        if matches!(*status, Status::Checking) {
            return Err(CHECKING);
        }
        if crate::zhidie_jobs::cleanup_in_progress() {
            return Err("正在清理本机数据，请完成清理后再更新");
        }
        if !matches!(&*status, Status::Available(_, checked_token, id) if checked_token == &token
            && confirmation.and_then(|value| uuid::Uuid::parse_str(value).ok()) == Some(*id)) {
            return Err(CHECK_AGAIN);
        }
        let Status::Available(offer, _, _) = std::mem::replace(&mut *status, Status::Updating) else {
            return Err(CHECK_AGAIN);
        };
        const START_FAILED: &str = "无法启动更新，请稍后重试";
        if std::thread::Builder::new()
            .name("zhidie-host-update-manual".to_owned())
            .spawn(move || {
                let result = recheck_offer(&offer, &token).and_then(|()| {
                    if Config::get_option(OPT_TOKEN) != token {
                        return Err(CHECK_AGAIN);
                    }
                    install_host_update(&offer, &token, true)
                });
                let mut status = STATUS.lock().unwrap();
                *status = match result {
                    Ok(()) => Status::Idle,
                    Err(error) => {
                        hbb_common::throttled_log!(
                            std::time::Duration::from_secs(60),
                            warn,
                            "zhidie: manual host update {} failed: {error}",
                            offer.build
                        );
                        Status::Failed(error)
                    }
                };
                drop(guard);
            })
            .is_err()
        {
            *status = Status::Failed(START_FAILED);
            return Err(START_FAILED);
        }
        Ok(())
    }

    pub(super) fn service_request(action: Option<&str>, confirmation: Option<&str>, admin: bool) -> String {
        if !config::is_incoming_only()
            || !crate::platform::is_root()
            || !crate::platform::is_installed()
            || config::is_disable_installation()
        {
            return "手动更新需要已安装的 Windows 被控端服务".to_owned();
        }
        if let Err(error) = request_policy(action, config::is_disable_settings(), admin) {
            return error.to_owned();
        }
        if action == Some("status") {
            return status();
        }
        let token = Config::get_option(OPT_TOKEN);
        if token.is_empty() {
            return BIND_FIRST.to_owned();
        }
        if build_number() == 0 {
            return "当前被控端没有构建号，无法检查更新".to_owned();
        }
        let result = match action {
            Some("check") => start_check(token),
            Some("install") => start_install(token, confirmation),
            _ => Err(CHECK_FAILED),
        };
        result.err().unwrap_or_default().to_owned()
    }
}

#[cfg(windows)]
pub(super) use windows::recheck_offer;

#[cfg(windows)]
pub(super) fn service_request(action: Option<&str>, confirmation: Option<&str>, admin: bool) -> String {
    windows::service_request(action, confirmation, admin)
}

#[cfg(windows)]
pub(crate) fn request(action: &str) -> String {
    if action == "install" {
        return CHECK_AGAIN.to_owned();
    }
    crate::ui_interface::zhidie_managed_request(serde_json::json!({
        "op": "host_update", "action": action,
    }))
    .unwrap_or_else(|error| error.to_string())
}

#[cfg(windows)]
#[no_mangle]
pub unsafe extern "C" fn zhidie_host_update_confirm(confirmation: *const std::ffi::c_char) -> u8 {
    use crate::platform::windows as platform;
    if confirmation.is_null() || hbb_common::config::is_disable_settings() {
        return 0;
    }
    let Ok(confirmation) = std::ffi::CStr::from_ptr(confirmation).to_str() else { return 0; };
    let Ok(id) = uuid::Uuid::parse_str(confirmation) else { return 0; };
    let (_, _, _, exe) = platform::get_install_info();
    if !std::path::Path::new(&exe).is_file() {
        return 0;
    }
    matches!(platform::run_uac(&exe, &format!("--zhidie-host-update {}", id.simple())), Ok(true)) as u8
}

#[cfg(windows)]
#[tokio::main(flavor = "current_thread")]
pub(crate) async fn run_elevated_install(confirmation: &str) {
    if !matches!(crate::platform::windows::is_elevated(None), Ok(true)) {
        return;
    }
    let error = crate::ipc::zhidie_managed_request(serde_json::json!({
        "op": "host_update", "action": "install", "confirmation": confirmation,
    }))
    .await
    .unwrap_or_else(|error| error.to_string());
    if !error.is_empty() {
        crate::platform::windows::message_box(&format!("{error}!"));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::{parse_signed_host_update, HostUpdateGuard},
        *,
    };
    use hbb_common::sodiumoxide::{self, base64, crypto::sign};
    use serde_json::json;
    use std::sync::{atomic::AtomicBool, Barrier};

    fn available(secret: &sign::SecretKey, hash: &str) -> Value {
        let data = json!({
            "kind": "host", "build": 12, "version": "1.5.4", "size": 7,
            "sha256": hash.repeat(64), "url": "https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-12.exe",
        }).to_string();
        let signature = sign::sign_detached(data.as_bytes(), secret);
        json!({"status": "available", "update_signed": {
            "data": data, "sig": base64::encode(signature.to_bytes(), base64::Variant::Original),
        }})
    }

    #[test]
    fn manual_check_reports_available_latest_and_failure() {
        sodiumoxide::init().unwrap();
        let (key, secret) = sign::gen_keypair();
        let verify = |value: &Value| parse_signed_host_update(value, &key);
        let update = check_result(Ok(available(&secret, "a")), 11, verify)
            .unwrap()
            .unwrap();
        assert_eq!(
            (update.build, update.version.as_deref()),
            (12, Some("1.5.4"))
        );
        assert!(check_result(Ok(json!({"status": "latest"})), 12, verify)
            .unwrap()
            .is_none());
        assert_eq!(
            check_result(Err(hbb_common::anyhow::anyhow!("timeout")), 11, verify).err(),
            Some(CHECK_FAILED)
        );
        assert_eq!(
            check_result(Ok(json!({})), 11, verify).err(),
            Some(CHECK_FAILED)
        );
        assert_eq!(
            check_result(Ok(available(&secret, "a")), 12, verify).err(),
            Some(CHECK_FAILED)
        );
    }

    #[test]
    fn manual_check_rejects_wrong_signature() {
        sodiumoxide::init().unwrap();
        let (key, _) = sign::gen_keypair();
        let (_, other_secret) = sign::gen_keypair();
        let verify = |value: &Value| parse_signed_host_update(value, &key);
        assert_eq!(
            check_result(Ok(available(&other_secret, "a")), 11, verify).err(),
            Some(SIGNATURE_FAILED)
        );
        assert_eq!(
            check_result(Ok(json!({"status": "available"})), 11, verify).err(),
            Some(SIGNATURE_FAILED)
        );
    }

    #[test]
    fn manual_install_requires_admin_and_respects_disabled_settings() {
        assert_eq!(request_policy(Some("check"), false, false), Ok(()));
        assert_eq!(request_policy(Some("install"), false, false), Err(ADMIN_REQUIRED));
        assert_eq!(request_policy(Some("install"), true, true), Err(SETTINGS_DISABLED));
        assert_eq!(request_policy(Some("install"), false, true), Ok(()));
    }

    #[test]
    fn manual_install_rejects_a_stable_offer_paused_or_replaced_during_download() {
        sodiumoxide::init().unwrap();
        let (key, secret) = sign::gen_keypair();
        let verify = |value: &Value| parse_signed_host_update(value, &key);
        let stable = available(&secret, "a");
        let offer = check_result(Ok(stable.clone()), 11, verify).unwrap().unwrap();
        let paused = check_result(Ok(json!({"status": "paused"})), 11, verify);
        assert_eq!(require_confirmed_offer(&offer, paused), Err(PAUSED));
        let replacement = check_result(Ok(available(&secret, "b")), 11, verify);
        assert_eq!(require_confirmed_offer(&offer, replacement), Err(CHECK_AGAIN));
        assert_eq!(require_confirmed_offer(&offer, Ok(None)), Err(CHECK_AGAIN));
        assert_eq!(require_confirmed_offer(&offer, check_result(Ok(stable), 11, verify)), Ok(()));
    }

    #[test]
    fn waiting_for_automatic_update_does_not_block_manual_install() {
        let automatic_pending = AtomicBool::new(false);
        let installing = AtomicBool::new(false);
        let _automatic = HostUpdateGuard::acquire(&automatic_pending).unwrap();
        assert!(super::super::claim_automatic_install(&installing, false).is_none());
        let manual = HostUpdateGuard::acquire(&installing).unwrap();
        assert!(super::super::claim_automatic_install(&installing, true).is_none());
        drop(manual);
        let _automatic_install = super::super::claim_automatic_install(&installing, true).unwrap();
        assert!(HostUpdateGuard::acquire(&installing).is_none());
    }

    #[test]
    fn repeated_manual_install_cannot_start_a_second_update() {
        let running = AtomicBool::new(false);
        let started = Barrier::new(2);
        let tested = Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let _first = HostUpdateGuard::acquire(&running).unwrap();
                started.wait();
                tested.wait();
            });
            started.wait();
            let second = HostUpdateGuard::acquire(&running);
            tested.wait();
            assert!(second.is_none());
        });
        assert!(HostUpdateGuard::acquire(&running).is_some());
    }
}
