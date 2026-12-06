use super::HostUpdate;
use serde_json::Value;

const CHECK_FAILED: &str = "检查更新失败，请稍后重试";
const SIGNATURE_FAILED: &str = "更新签名校验不通过，已拒绝更新";
const VERSION_MISSING: &str = "正式版更新清单缺少版本号，请联系管理员";
const PAUSED: &str = "正式版更新已暂停，请稍后重试";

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
            if update.build <= current_build {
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
    use super::{check_result, HostUpdate, CHECK_FAILED};
    use serde_json::json;
    use std::sync::{atomic::Ordering::SeqCst, Mutex};

    const UPDATING: &str = "正在更新，请稍候";
    const CHECKING: &str = "正在检查更新，请稍候";
    const BIND_FIRST: &str = "请先将被控端绑定到云电脑平台";
    const CHECK_AGAIN: &str = "可安装版本已变更，请重新检查更新";

    enum Status {
        Idle,
        Checking,
        Latest,
        Available(HostUpdate, String),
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

    fn status() -> String {
        let status = STATUS.lock().unwrap();
        let (state, offer, error) = if UPDATE_RUNNING.load(SeqCst) {
            ("updating", None, "")
        } else {
            match &*status {
                Status::Idle => ("idle", None, ""),
                Status::Checking => ("checking", None, ""),
                Status::Latest => ("latest", None, ""),
                Status::Available(offer, _) => ("available", Some(offer), ""),
                Status::Updating => ("updating", None, ""),
                Status::Failed(error) => ("failed", None, *error),
            }
        };
        json!({
            "state": state,
            "current_version": crate::VERSION,
            "current_build": build_number(),
            "version": offer.and_then(|offer| offer.version.as_deref()),
            "build": offer.map(|offer| offer.build),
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
                        Ok(Some(update)) => Status::Available(update, token),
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

    fn start_install(token: String) -> Result<(), &'static str> {
        let mut status = STATUS.lock().unwrap();
        let guard = HostUpdateGuard::acquire(&UPDATE_RUNNING).ok_or(UPDATING)?;
        if matches!(*status, Status::Checking) {
            return Err(CHECKING);
        }
        if crate::zhidie_t3::cleanup_in_progress() {
            return Err("正在清理本机数据，请完成清理后再更新");
        }
        if !matches!(&*status, Status::Available(_, checked_token) if checked_token == &token) {
            return Err(CHECK_AGAIN);
        }
        let Status::Available(offer, _) = std::mem::replace(&mut *status, Status::Updating) else {
            return Err(CHECK_AGAIN);
        };
        const START_FAILED: &str = "无法启动更新，请稍后重试";
        if std::thread::Builder::new()
            .name("zhidie-host-update-manual".to_owned())
            .spawn(move || {
                let result = fetch(&token).and_then(|update| {
                    if update.as_ref() != Some(&offer) || Config::get_option(OPT_TOKEN) != token {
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

    pub(super) fn service_request(action: Option<&str>) -> String {
        if !config::is_incoming_only()
            || !crate::platform::is_root()
            || !crate::platform::is_installed()
            || config::is_disable_installation()
        {
            return "手动更新需要已安装的 Windows 被控端服务".to_owned();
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
            Some("install") => start_install(token),
            _ => Err(CHECK_FAILED),
        };
        result.err().unwrap_or_default().to_owned()
    }
}

#[cfg(windows)]
pub(super) fn service_request(action: Option<&str>) -> String {
    windows::service_request(action)
}

#[cfg(windows)]
pub(crate) fn request(action: &str) -> String {
    if crate::is_server() {
        return service_request(Some(action));
    }
    crate::ui_interface::zhidie_managed_request(serde_json::json!({
        "op": "host_update", "action": action,
    }))
    .unwrap_or_else(|error| error.to_string())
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

    fn available(secret: &sign::SecretKey) -> Value {
        let data = json!({
            "kind": "host", "build": 12, "version": "1.5.4", "size": 7,
            "sha256": "a".repeat(64), "url": "https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-12.exe",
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
        let update = check_result(Ok(available(&secret)), 11, verify)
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
            check_result(Ok(available(&secret)), 12, verify).err(),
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
            check_result(Ok(available(&other_secret)), 11, verify).err(),
            Some(SIGNATURE_FAILED)
        );
        assert_eq!(
            check_result(Ok(json!({"status": "available"})), 11, verify).err(),
            Some(SIGNATURE_FAILED)
        );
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
