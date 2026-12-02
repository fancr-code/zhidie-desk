// 知迭云电脑 managed hosts: binding a cloud PC to the rental platform.
//
// Nothing here runs unless a staff member binds the machine with a one-time code from the
// platform. Ordinary installs never contact the platform. A bound host gets a random permanent
// password that nobody sees; only sha256(password + salt), the same value a controller stores
// after "remember password", is reported, so the platform can put it in a customer's address book.

use std::time::Duration;

use hbb_common::{
    anyhow::anyhow,
    bail,
    config::{self, Config},
    log,
    sodiumoxide::base64,
    ResultType,
};

const OPT_TOKEN: &str = "zhidie-device-token";
const OPT_NAME: &str = "zhidie-device-name";
const PASSWORD_LEN: usize = 24;
const HEARTBEAT: Duration = Duration::from_secs(300);

fn platform_url(path: &str) -> String {
    // api-server is preset in brand.json, so Config sees it in the UI and server processes alike.
    let api = crate::get_api_server(
        Config::get_option("api-server"),
        Config::get_option("custom-rendezvous-server"),
    );
    format!("{}/zhidie/{}", api.trim_end_matches('/'), path)
}

fn password_hash(password: &str, salt: &str) -> String {
    let h1 = config::compute_permanent_password_h1(password, salt);
    base64::encode(h1, base64::Variant::Original)
}

#[tokio::main(flavor = "current_thread")]
async fn post_json(path: &str, body: serde_json::Value) -> ResultType<serde_json::Value> {
    let (status, text) =
        crate::common::post_request_with_status(platform_url(path), body.to_string(), "").await?;
    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| anyhow!("平台返回异常（HTTP {status}）"))?;
    if status != 200 {
        bail!(
            "{}",
            v["error"].as_str().unwrap_or("平台拒绝了请求").to_owned()
        );
    }
    Ok(v)
}

/// Called from the UI of the cloud PC. Returns an empty string on success or a message to show.
pub fn enroll(code: String, name: String) -> String {
    match enroll_(code.trim(), name.trim()) {
        Ok(()) => String::new(),
        Err(e) => {
            log::warn!("zhidie enroll failed: {e}");
            e.to_string()
        }
    }
}

fn enroll_(code: &str, name: &str) -> ResultType<()> {
    if code.is_empty() || name.is_empty() {
        bail!("请填写绑定码和设备名称");
    }
    let id = crate::ui_interface::get_id();
    if id.is_empty() {
        bail!("本机尚未获得 ID，请等状态变为“就绪”后再试");
    }
    let password = Config::get_auto_password(PASSWORD_LEN);
    if !crate::ui_interface::set_permanent_password_with_result(password.clone()) {
        bail!("设置本机固定密码失败，请确认已安装并以管理员身份运行");
    }
    let salt = crate::ipc::get_config("salt")?.unwrap_or_default();
    if salt.is_empty() {
        bail!("读取本机安全参数失败");
    }
    let v = post_json(
        "enroll",
        serde_json::json!({
            "code": code,
            "name": name,
            "id": id,
            "uuid": crate::encode64(hbb_common::get_uuid()),
            "hostname": crate::common::hostname(),
            "hash": password_hash(&password, &salt),
        }),
    )?;
    let token = v["token"].as_str().unwrap_or_default();
    if token.is_empty() {
        bail!("平台没有返回设备凭证");
    }
    crate::ui_interface::set_option(OPT_TOKEN.to_owned(), token.to_owned());
    crate::ui_interface::set_option(OPT_NAME.to_owned(), name.to_owned());
    Ok(())
}

/// Name this machine was bound with, empty when it is not a managed cloud PC.
pub fn bound_name() -> String {
    if crate::ui_interface::get_option(OPT_TOKEN.to_owned()).is_empty() {
        return String::new();
    }
    crate::ui_interface::get_option(OPT_NAME.to_owned())
}

/// Runs in the server process. Does nothing on machines that were never bound.
pub fn start_heartbeat() {
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(30));
        let token = Config::get_option(OPT_TOKEN);
        if !token.is_empty() {
            if let Err(e) = heartbeat(&token) {
                log::debug!("zhidie heartbeat: {e}");
            }
        }
        std::thread::sleep(HEARTBEAT);
    });
}

fn heartbeat(token: &str) -> ResultType<()> {
    let id = Config::get_id();
    let v = post_json("heartbeat", serde_json::json!({ "id": id, "token": token }))?;
    if v["revoked"].as_bool() == Some(true) {
        log::info!("zhidie: platform released this machine");
        Config::set_option(OPT_TOKEN.to_owned(), String::new());
        return Ok(());
    }
    if v["rotate"].as_bool() != Some(true) {
        return Ok(());
    }
    // A new lease: change the password so a previous customer's saved hash stops working.
    let password = Config::get_auto_password(PASSWORD_LEN);
    if !Config::set_permanent_password(&password) {
        bail!("rotate: password change refused");
    }
    let hash = password_hash(&password, &Config::get_salt());
    post_json(
        "rotated",
        serde_json::json!({ "id": id, "token": token, "hash": hash }),
    )?;
    log::info!("zhidie: password rotated for a new lease");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn hash_matches_controller_storage() {
        let h1 = hbb_common::config::compute_permanent_password_h1("p@ss", "salt");
        let expect = hbb_common::sodiumoxide::base64::encode(
            h1,
            hbb_common::sodiumoxide::base64::Variant::Original,
        );
        assert_eq!(super::password_hash("p@ss", "salt"), expect);
    }
}
