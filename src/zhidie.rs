// 知迭云电脑: built-in brand and server preset, applied the same way as a signed custom.txt
// but compiled into the binary, so the fork needs no custom-client signature.

use std::collections::HashMap;

use base::config::keys;
use hbb_common::{config, log};

const BRAND: &str = include_str!("../res/zhidie/brand.json");

pub fn load() {
    let Ok(mut data) = serde_json::from_str::<HashMap<String, serde_json::Value>>(BRAND) else {
        log::error!("Failed to parse built-in brand config");
        return;
    };
    if let Some(app_name) = data.remove("app-name").and_then(|v| v.as_str().map(str::to_owned)) {
        *config::APP_NAME.write().unwrap() = app_name;
    }
    let map = |list: &'static [&'static str]| -> HashMap<String, &'static &'static str> {
        list.iter().map(|s| (s.replace('_', "-"), s)).collect()
    };
    let display = map(keys::KEYS_DISPLAY_SETTINGS);
    let local = map(keys::KEYS_LOCAL_SETTINGS);
    let settings = map(keys::KEYS_SETTINGS);
    let builtin = map(keys::KEYS_BUILDIN_SETTINGS);
    for (field, is_override) in [("default-settings", false), ("override-settings", true)] {
        if let Some(v) = data.remove(field) {
            crate::common::read_custom_client_advanced_settings(
                v,
                &display,
                &local,
                &settings,
                &builtin,
                is_override,
            );
        }
    }
    for (k, v) in data {
        if let Some(v) = v.as_str() {
            config::HARD_SETTINGS
                .write()
                .unwrap()
                .insert(k, v.to_owned());
        }
    }
}

/// Customers signal over raw TCP/UDP so hbbs sees their real address and can punch, but the
/// relayed session crosses the border, where carriers throttle unknown ports: brands with
/// `relay-over-tls` dial our relay as wss on 443 through the HK entry, like any HTTPS site.
pub fn relay_endpoint(relay_server: String) -> String {
    let over_tls = config::HARD_SETTINGS
        .read()
        .unwrap()
        .get(RELAY_OVER_TLS)
        .is_some_and(|v| v == "Y");
    if !over_tls || config::use_ws() {
        return relay_server;
    }
    match relay_server.rsplit_once(':') {
        Some((host, _)) if host.ends_with(".fancr.top") => format!("wss://{host}/ws/relay"),
        _ => relay_server,
    }
}

const RELAY_OVER_TLS: &str = "relay-over-tls";

#[cfg(test)]
mod tests {
    #[test]
    fn brand_config_is_valid_json() {
        let v: serde_json::Value = serde_json::from_str(super::BRAND).unwrap();
        assert!(v["app-name"].as_str().is_some_and(|s| s.is_ascii()));
    }

    #[test]
    fn relay_goes_over_tls_only_for_our_relay_hosts() {
        super::config::HARD_SETTINGS
            .write()
            .unwrap()
            .insert(super::RELAY_OVER_TLS.to_owned(), "Y".to_owned());
        let map = |s: &str| super::relay_endpoint(s.to_owned());
        assert_eq!(map("relay.fancr.top:21117"), "wss://relay.fancr.top/ws/relay");
        assert_eq!(map("43.160.221.131:21117"), "43.160.221.131:21117");
        assert_eq!(map("relay.example.com:21117"), "relay.example.com:21117");
    }
}
