use hbb_common::config::LocalConfig;
use reqwest::StatusCode;
use serde_json::{json, Value};
use std::time::Duration;

const NETWORK_ERROR: &str = "网络错误，请稍后再试";

pub(crate) fn ticket(id: &str) -> String {
    match request_ticket(id) {
        Ok(ticket) => json!({ "ticket": ticket }),
        Err(error) => json!({ "error": error }),
    }
    .to_string()
}

pub(crate) fn install(id: &str, uninstall: bool) -> String {
    let action = if uninstall { "uninstall" } else { "install" };
    install_request("agent/install", json!({"id": id, "action": action}), false)
}

pub(crate) fn install_status(id: &str) -> String {
    install_request("agent/install-status", json!({"id": id}), true)
}

fn install_request(path: &str, body: Value, status_request: bool) -> String {
    let result = (|| -> Result<Value, &str> {
        let token = LocalConfig::get_option("access_token");
        if token.is_empty() {
            return Err("请先登录");
        }
        let url = crate::zhidie_jobs::endpoint(path).map_err(|_| NETWORK_ERROR)?;
        let client = crate::hbbs_http::create_anonymous_http_client().map_err(|_| NETWORK_ERROR)?;
        let request = client.post(url).bearer_auth(&token).json(&body).timeout(Duration::from_secs(10));
        let (status, reply) = crate::zhidie_api::send_with(request, |_| Ok(()), |response| {
            let status = response.status();
            let value = if status.is_success() && status_request { response.json()? } else { json!({"ok": true}) };
            Ok((status, value))
        }).map_err(|_| NETWORK_ERROR)?;
        match status {
            StatusCode::UNAUTHORIZED => return Err("请重新登录"),
            StatusCode::FORBIDDEN => return Err("这台云电脑未获授权"),
            status if !status.is_success() => return Err("暂时无法处理请求，请重试"),
            _ => {}
        };
        if LocalConfig::get_option("access_token") != token {
            return Err("登录账号已变化，请重新打开");
        }
        Ok(reply)
    })();
    result.unwrap_or_else(|error| json!({"error": error})).to_string()
}

fn request_ticket(id: &str) -> Result<String, String> {
    let token = LocalConfig::get_option("access_token");
    if token.is_empty() {
        return Err("请先登录".to_owned());
    }
    let url = crate::zhidie_jobs::endpoint("agent/ticket").map_err(|_| NETWORK_ERROR)?;
    let client = crate::hbbs_http::create_anonymous_http_client().map_err(|_| NETWORK_ERROR)?;
    let response = crate::zhidie_api::send(client
        .post(url)
        .bearer_auth(&token)
        .json(&json!({ "id": id }))
        .timeout(Duration::from_secs(10)))
        .map_err(|_| NETWORK_ERROR)?;
    let status = response.status();
    check_ticket_authorization(status, LocalConfig::get_option("access_token") == token)?;
    let reply: Value = response.json().map_err(|_| NETWORK_ERROR)?;
    if LocalConfig::get_option("access_token") != token {
        return Err("登录账号已变化，请重新打开".to_owned());
    }
    ticket_result(status, &reply, &token)
}

fn check_ticket_authorization(status: StatusCode, same_account: bool) -> Result<(), &'static str> {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN if !same_account => {
            Err("登录账号已变化，请重新打开")
        }
        StatusCode::UNAUTHORIZED => Err("请重新登录"),
        StatusCode::FORBIDDEN => Err("这台云电脑未获授权"),
        _ => Ok(()),
    }
}

fn ticket_result(status: StatusCode, reply: &Value, token: &str) -> Result<String, String> {
    let ticket = reply["ticket"].as_str().filter(|value| !value.trim().is_empty());
    if status == StatusCode::OK {
        if let Some(ticket) = ticket {
            return Ok(ticket.to_owned());
        }
    }
    let error = reply["error"]
        .as_str()
        .filter(|error| !error.trim().is_empty() && !error.contains(token))
        .filter(|error| !ticket.map_or(false, |ticket| error.contains(ticket)));
    Err(error.unwrap_or(NETWORK_ERROR).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_auth_errors_do_not_require_a_response_body() {
        assert_eq!(
            check_ticket_authorization(StatusCode::UNAUTHORIZED, true),
            Err("请重新登录")
        );
        assert_eq!(
            check_ticket_authorization(StatusCode::FORBIDDEN, true),
            Err("这台云电脑未获授权")
        );
        assert_eq!(check_ticket_authorization(StatusCode::OK, true), Ok(()));
    }

    #[test]
    fn ticket_account_change_takes_precedence_over_auth_errors() {
        for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            assert_eq!(
                check_ticket_authorization(status, false),
                Err("登录账号已变化，请重新打开")
            );
        }
    }

    #[test]
    fn zhidie_agent_ticket_requires_ok_and_keeps_credentials_out_of_errors() {
        let token = "example-access-token";
        let ticket = "example-ticket";
        assert_eq!(
            ticket_result(StatusCode::OK, &json!({"ticket": ticket}), token),
            Ok(ticket.to_owned()),
        );
        assert_eq!(
            ticket_result(StatusCode::ACCEPTED, &json!({"ticket": ticket}), token),
            Err(NETWORK_ERROR.to_owned()),
        );
        assert_eq!(
            ticket_result(StatusCode::BAD_REQUEST, &json!({"error": "尚未开通"}), token),
            Err("尚未开通".to_owned()),
        );
        assert_eq!(
            ticket_result(StatusCode::OK, &json!({"ticket": " "}), token),
            Err(NETWORK_ERROR.to_owned()),
        );
        for credential in [token, ticket] {
            let reply = json!({"ticket": ticket, "error": format!("unexpected {credential}")});
            assert_eq!(
                ticket_result(StatusCode::BAD_REQUEST, &reply, token),
                Err(NETWORK_ERROR.to_owned()),
            );
        }
    }
}
