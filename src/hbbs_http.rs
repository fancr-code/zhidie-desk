use hbb_common::ResultType;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

#[cfg(feature = "flutter")]
pub mod account;
pub mod downloader;
mod http_client;
pub mod record_upload;
pub mod sync;
pub use http_client::{
    create_http_client_async, create_http_client_async_with_url_strict,
    create_http_client_with_url, create_http_client_with_url_strict, get_url_for_tls,
};

// Unlike the TLS-probing factories, this sends no HEAD and never follows redirects.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) fn create_anonymous_http_client() -> ResultType<reqwest::blocking::Client> {
    use hbb_common::{
        config::Config,
        proxy::{Proxy, ProxyScheme},
    };

    let mut builder = reqwest::blocking::Client::builder()
        .use_rustls_tls()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .user_agent("Mozilla/5.0");
    if let Some(conf) = Config::get_socks() {
        let proxy = Proxy::from_conf(&conf, None)?;
        let address = match &proxy.intercept {
            ProxyScheme::Http { host, .. } => format!("http://{host}"),
            ProxyScheme::Https { host, .. } => format!("https://{host}"),
            ProxyScheme::Socks5 { addr, .. } => format!("socks5://{addr}"),
        };
        let mut configured = reqwest::Proxy::all(address)?;
        if let Some(auth) = proxy.intercept.maybe_auth() {
            // These credentials authenticate the configured proxy, never the origin.
            configured = configured.basic_auth(auth.username(), auth.password());
        }
        builder = builder.proxy(configured);
    }
    Ok(builder.build()?)
}

#[derive(Debug)]
pub enum HbbHttpResponse<T> {
    ErrorFormat,
    Error(String),
    DataTypeFormat,
    Data(T),
}

impl<T: DeserializeOwned> HbbHttpResponse<T> {
    pub fn parse(body: &str) -> ResultType<Self> {
        let map = serde_json::from_str::<Map<String, Value>>(body)?;
        if let Some(error) = map.get("error") {
            if let Some(err) = error.as_str() {
                Ok(Self::Error(err.to_owned()))
            } else {
                Ok(Self::ErrorFormat)
            }
        } else {
            match serde_json::from_value(Value::Object(map)) {
                Ok(v) => Ok(Self::Data(v)),
                Err(_) => Ok(Self::DataTypeFormat),
            }
        }
    }
}
