use hbb_common::{
    anyhow::anyhow,
    bail,
    config::{is_incoming_only, Config, APP_NAME},
    libc, log, ResultType,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const OPTION: &str = "zhidie-hostmon";
const RETRY: Duration = Duration::from_secs(600);
const INSTALL: &str = include_str!("../res/zhidie/hostmon/install.sh");
const UNINSTALL: &str = include_str!("../res/zhidie/hostmon/uninstall.sh");

#[derive(serde_derive::Deserialize, serde_derive::Serialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    sha: String,
    v: u64,
    agent: String,
    config: String,
    headers: String,
}

fn valid_sha(sha: &str) -> bool {
    sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn payload_sha(agent: &str, config: &str, headers: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(agent.as_bytes());
    hash.update(b"\0");
    hash.update(config.as_bytes());
    hash.update(b"\0");
    hash.update(headers.as_bytes());
    format!("{:x}", hash.finalize())
}

impl Payload {
    fn validate(&self) -> Result<(), &'static str> {
        if !valid_sha(&self.sha) {
            return Err("invalid sha");
        }
        if self.agent.len() > 256 * 1024
            || self.config.len() > 8 * 1024
            || self.headers.len() > 8 * 1024
            || [&self.agent, &self.config, &self.headers]
                .iter()
                .any(|s| s.contains('\0'))
        {
            return Err("invalid size or NUL");
        }
        if self.agent != "#!/bin/sh" && !self.agent.starts_with("#!/bin/sh\n") {
            return Err("invalid agent shebang");
        }
        let lines: Vec<_> = self.config.strip_suffix('\n').unwrap_or(&self.config).split('\n').collect();
        if lines.len() != 3 || self.config.chars().any(|c| c.is_control() && c != '\n') {
            return Err("invalid config lines");
        }
        let url = lines[0].strip_prefix("URL=").ok_or("invalid URL")?;
        // The agent sources config as shell, so URL must be safe as an unquoted assignment.
        if !url.bytes().all(|b| b > 32 && b < 127 && !b"'\"`$;&|<>()\\".contains(&b)) {
            return Err("unsafe URL");
        }
        let parsed = url::Url::parse(url).map_err(|_| "invalid URL")?;
        if !(url.starts_with("http://") || url.starts_with("https://")) || parsed.host_str().is_none() {
            return Err("invalid URL scheme or host");
        }
        let id = lines[1].strip_prefix("HOST_ID=").ok_or("invalid host ID")?;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid host ID");
        }
        let name = lines[2].strip_prefix("HOST_NAME='")
            .and_then(|s| s.strip_suffix('\''))
            .ok_or("invalid host name")?;
        if name.contains('\'') {
            return Err("unsafe host name");
        }
        let mut seen = [false; 3];
        for line in self.headers.strip_suffix('\n').unwrap_or(&self.headers).split('\n') {
            let (key, value) = line.split_once(": ").ok_or("invalid header")?;
            let index = match key {
                "X-Monitor-Token" => 0,
                "CF-Access-Client-Id" => 1,
                "CF-Access-Client-Secret" => 2,
                _ => return Err("unexpected header"),
            };
            if seen[index] || value.is_empty() || value.chars().any(char::is_control) {
                return Err("invalid header value or duplicate");
            }
            seen[index] = true;
        }
        if !seen[0] || seen[1] != seen[2] {
            return Err("missing monitor token or incomplete CF credentials");
        }
        if self.sha != payload_sha(&self.agent, &self.config, &self.headers) {
            return Err("sha mismatch");
        }
        Ok(())
    }
}

fn response_option(resp: &Value) -> Result<Option<String>, &'static str> {
    // The platform always sends hostmon to host: devices, so its absence means this binding is
    // not (or no longer) a host: remove whatever an earlier host binding installed.
    let Some(value) = resp.get("hostmon") else {
        return Ok(Some("remove".to_owned()));
    };
    let object = value.as_object().ok_or("hostmon must be an object")?;
    if object.get("remove").and_then(Value::as_bool) == Some(true) {
        return Ok(Some("remove".to_owned()));
    }
    if object.len() == 1 && object.get("sha").and_then(Value::as_str).map_or(false, valid_sha) {
        return Ok(None);
    }
    let payload: Payload = serde_json::from_value(value.clone()).map_err(|_| "invalid payload fields")?;
    payload.validate()?;
    serde_json::to_string(&payload).map(Some).map_err(|_| "cannot serialize payload")
}

pub fn apply(resp: &Value) {
    if !is_incoming_only() {
        return;
    }
    match response_option(resp) {
        Ok(Some(value)) if Config::get_option(OPTION) != value => {
            Config::set_option(OPTION.to_owned(), value);
        }
        Err(reason) => {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie hostmon rejected: {reason}");
        }
        _ => {}
    }
}

pub fn apply_revoked() {
    if !is_incoming_only() {
        return;
    }
    if Config::get_option(OPTION) != "remove" {
        Config::set_option(OPTION.to_owned(), "remove".to_owned());
    }
}

#[derive(Default, serde_derive::Deserialize, serde_derive::Serialize)]
struct State {
    sha: String,
    user: String,
    state: String,
    at: u64,
    installed: bool,
}

fn support_dir() -> PathBuf {
    Path::new("/Library/Application Support").join(&*APP_NAME.read().unwrap())
}

fn read_state() -> Option<State> {
    fs::read(support_dir().join("hostmon.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

fn state_fields(state: Option<&State>) -> Value {
    let mut sha = "";
    let mut status = "none".to_owned();
    if let Some(state) = state {
        if state.installed && valid_sha(&state.sha) {
            sha = &state.sha;
        }
        if state.state == "ok" || state.state == "none" {
            status = state.state.clone();
        } else if let Some(reason) = state.state.strip_prefix("error:") {
            status = format!("error:{}", reason.chars().take(100).collect::<String>());
        }
    }
    json!({ "os": "macos", "hostmon": { "sha": sha, "state": status } })
}

pub fn heartbeat_fields() -> Value {
    if !is_incoming_only() {
        return json!({});
    }
    state_fields(read_state().as_ref())
}

fn valid_user(user: &str) -> bool {
    !matches!(user, "" | "root" | "loginwindow" | "_mbsetupuser")
        && user.len() <= 64
        && user.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn trusted_root_dir(dir: &Path) -> bool {
    fs::symlink_metadata(dir).map_or(false, |meta| {
        meta.is_dir() && !meta.file_type().is_symlink() && meta.uid() == 0 && meta.mode() & 0o022 == 0
    })
}

fn ensure_support_dir() -> ResultType<PathBuf> {
    let dir = support_dir();
    match DirBuilder::new().mode(0o755).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.file_type().is_symlink() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        bail!("unsafe hostmon support directory");
    }
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
    Ok(dir)
}

fn write_state(state: &State) -> ResultType<()> {
    let dir = ensure_support_dir()?;
    let temp = dir.join(format!(".hostmon-{}.json", uuid::Uuid::new_v4()));
    let result = (|| -> ResultType<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
        file.write_all(&serde_json::to_vec(state)?)?;
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
        fs::rename(&temp, dir.join("hostmon.json"))?;
        Ok(())
    })();
    if result.is_err() {
        if let Err(e) = fs::remove_file(&temp) {
            if e.kind() != std::io::ErrorKind::NotFound {
                hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie hostmon state cleanup: {e}");
            }
        }
    }
    result
}

/// `touched` is set once install.sh may have changed the monitor (it exits 2 when it refused first).
fn run_script(payload: Option<&Payload>, user: &str, touched: &mut bool) -> ResultType<String> {
    let stage = ensure_support_dir()?.join(format!("hostmon-stage-{}", uuid::Uuid::new_v4()));
    DirBuilder::new().mode(0o700).create(&stage)?;
    let result = (|| -> ResultType<String> {
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o700))?;
        let script = if let Some(payload) = payload {
            for (name, value) in [("agent.sh", &payload.agent), ("config", &payload.config), ("headers", &payload.headers)] {
                fs::write(stage.join(name), value)?;
            }
            "install.sh"
        } else {
            "uninstall.sh"
        };
        fs::write(stage.join(script), if payload.is_some() { INSTALL } else { UNINSTALL })?;
        let output = OpenOptions::new().write(true).create_new(true).mode(0o600).open(stage.join("output"))?;
        let mut child = Command::new("/bin/sh")
            .arg(stage.join(script))
            // Test overrides must never be inherited by the root service.
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("ZH_STAGE", &stage)
            .env("ZH_USER", user)
            .stdin(Stdio::null())
            .stderr(Stdio::from(output.try_clone()?))
            .stdout(Stdio::from(output))
            .process_group(0)
            .spawn()?;
        *touched = true;
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if start.elapsed() < Duration::from_secs(180) => {
                    thread::sleep(Duration::from_millis(100));
                }
                Ok(None) => break Err(anyhow!("hostmon script timed out after 180s")),
                Err(e) => break Err(e.into()),
            }
        };
        if status.is_err() {
            // sudo and the first agent run share this group; stopping only sh leaves them alive.
            if unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) } != 0 {
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() != Some(libc::ESRCH) {
                    hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie hostmon stop: {e}");
                    child.kill()?;
                }
            }
            child.wait()?;
        }
        let status = status?;
        if status.code() == Some(2) {
            *touched = false;
        }
        if !status.success() {
            bail!("hostmon script exited with {status}");
        }
        let mut output = File::open(stage.join("output"))?;
        let len = output.metadata()?.len();
        output.seek(SeekFrom::Start(len.saturating_sub(4096)))?;
        let mut tail = Vec::new();
        output.read_to_end(&mut tail)?;
        Ok(String::from_utf8_lossy(&tail).lines().last().unwrap_or_default().to_owned())
    })();
    if let Err(e) = fs::remove_dir_all(&stage) {
        hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie hostmon staging cleanup: {e}");
        return Err(e.into());
    }
    result
}

fn human_users(list: &str) -> Vec<&str> {
    list.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (name, uid) = (fields.next()?, fields.next()?.parse::<i64>().ok()?);
            (uid >= 501 && !name.starts_with('_')).then_some(name)
        })
        .collect()
}

/// The account the agent runs as. The desk's installer uses the account that pasted it; a host
/// Mac usually sits unattended at the login window, so fall back to its only regular account.
fn monitor_user() -> String {
    let console = crate::platform::macos::get_active_username();
    if valid_user(&console) {
        return console;
    }
    let listed = Command::new("/usr/bin/dscl")
        .args([".", "-list", "/Users", "UniqueID"])
        .env_clear()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match listed {
        Ok(out) if out.status.success() => match human_users(&String::from_utf8_lossy(&out.stdout)).as_slice() {
            [user] if valid_user(user) => user.to_string(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

fn install_precheck(user: &str) -> ResultType<()> {
    if !valid_user(user) {
        bail!("无法确定监控用哪个账号运行：请在这台 Mac 上登录平时使用的账号");
    }
    // Root chowns/chmods inside these; a user-writable parent would allow swapping paths.
    // The reference installer's mkdir -p also creates /usr/local on a Mac that lacks it.
    if let Err(e) = DirBuilder::new().mode(0o755).create("/usr/local") {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie hostmon /usr/local: {e}");
        }
    }
    for dir in ["/usr/local", "/Library/LaunchDaemons"] {
        if !trusted_root_dir(Path::new(dir)) {
            bail!("untrusted parent directory {dir}");
        }
    }
    Ok(())
}

fn root_tick(failed: &mut Option<(String, Instant)>) -> ResultType<()> {
    let value = Config::get_option(OPTION);
    let mut state = read_state().unwrap_or_default();
    let removing = value == "remove" || Config::get_option("zhidie-device-token").is_empty();
    let payload = if removing {
        if !state.installed {
            return Ok(());
        }
        None
    } else {
        if value.is_empty() {
            return Ok(());
        }
        let payload: Payload = serde_json::from_str(&value).map_err(|_| anyhow!("invalid stored hostmon payload"))?;
        payload.validate().map_err(|reason| anyhow!("invalid stored hostmon payload: {reason}"))?;
        if state.installed && state.sha == payload.sha && state.state == "ok" {
            return Ok(());
        }
        Some(payload)
    };
    let key = payload.as_ref().map_or("remove", |p| p.sha.as_str());
    if failed.as_ref().map_or(false, |(sha, at)| sha == key && at.elapsed() < RETRY) {
        return Ok(());
    }
    let user = if removing { String::new() } else { monitor_user() };
    let mut touched = false;
    let result = if removing {
        run_script(None, &user, &mut touched)
    } else {
        install_precheck(&user).and_then(|_| run_script(payload.as_ref(), &user, &mut touched))
    };
    state.at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    match &result {
        Ok(_last_line) => {
            state.sha = payload.as_ref().map_or_else(String::new, |p| p.sha.clone());
            state.user = user;
            state.state = if removing { "none" } else { "ok" }.to_owned();
            state.installed = !removing;
            *failed = None;
        }
        Err(e) => {
            // Error messages contain only local failures, never agent output or credentials.
            state.state = format!("error:{}", e.to_string().chars().take(100).collect::<String>());
            if !removing && touched {
                // install.sh got past its prechecks and may have written the plist before failing
                // (e.g. timeout): own it so a later revoke still removes it; report no installed sha.
                state.installed = true;
                state.sha = String::new();
            }
            *failed = Some((key.to_owned(), Instant::now()));
        }
    }
    if let Err(e) = write_state(&state) {
        *failed = Some((key.to_owned(), Instant::now()));
        return Err(e);
    }
    result.map(|_| ())
}

pub fn start_root() {
    if !is_incoming_only() || !crate::platform::macos::is_root() {
        return;
    }
    if let Err(e) = thread::Builder::new().name("zhidie-hostmon".to_owned()).spawn(|| {
        let mut failed = None;
        loop {
            if let Err(e) = root_tick(&mut failed) {
                hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie hostmon: {e}");
            }
            thread::sleep(Duration::from_secs(10));
        }
    }) {
        log::warn!("zhidie hostmon thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> Payload {
        Payload {
            sha: "665b867398f21e010152e070b7dac960b9a5c671d02b2cee3a25bfab27e434f8".to_owned(),
            v: 10,
            agent: "#!/bin/sh\nexit 0\n".to_owned(),
            config: "URL=https://example.test\nHOST_ID=12\nHOST_NAME='Mac'\n".to_owned(),
            headers: "X-Monitor-Token: test\n".to_owned(),
        }
    }

    #[test]
    fn zhidie_hostmon_sha_and_payload_parsing() {
        let p = payload();
        assert_eq!(payload_sha(&p.agent, &p.config, &p.headers), p.sha);
        assert!(p.validate().is_ok());
        let encoded = serde_json::to_string(&p).unwrap();
        let decoded: Payload = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.validate().is_ok());
        assert_ne!(payload_sha("a", "bc", ""), payload_sha("ab", "c", ""));
        let mut changed = payload();
        changed.agent.push('\n');
        assert_eq!(changed.validate(), Err("sha mismatch"));
        for sha in [p.sha.to_uppercase(), "f".repeat(63), "g".repeat(64)] {
            assert!(!valid_sha(&sha));
        }
        assert!(serde_json::from_str::<Payload>("\"remove\"").is_err());
        let mut value = serde_json::to_value(&p).unwrap();
        value["v"] = json!("10\u{0}");
        assert!(serde_json::from_value::<Payload>(value).is_err());
    }

    #[test]
    fn zhidie_hostmon_validation() {
        let p = payload();
        let mut configs = vec![
            "URL=https://example.test;id\nHOST_ID=12\nHOST_NAME='Mac'\n".to_owned(),
            "URL=https://example.test/$(id)\nHOST_ID=12\nHOST_NAME='Mac'\n".to_owned(),
            "URL=file:///tmp/foo\nHOST_ID=12\nHOST_NAME='Mac'\n".to_owned(),
            "URL=https://\nHOST_ID=12\nHOST_NAME='Mac'\n".to_owned(),
            "URL=https://example.test\nHOST_ID=12x\nHOST_NAME='Mac'\n".to_owned(),
            "URL=https://example.test\nHOST_ID=12\nHOST_NAME='Mac';id;''\n".to_owned(),
            "URL=https://example.test\nHOST_ID=12\nHOST_NAME='Mac'\nOTHER=1\n".to_owned(),
            p.config.replace('\n', "\r\n"),
            format!("{}\n", p.config),
            format!("{}\0", p.config),
        ];
        configs.push(format!("URL=https://example.test\nHOST_ID=12\nHOST_NAME='{}'\n", "x".repeat(8192)));
        for config in configs {
            let mut p = payload();
            p.config = config;
            p.sha = payload_sha(&p.agent, &p.config, &p.headers);
            assert!(p.validate().is_err(), "accepted unsafe config");
        }
        for headers in [
            "", "Authorization: secret\n", "X-Monitor-Token: \n",
            "X-Monitor-Token: test\r\n", "X-Monitor-Token: test\0\n",
            "X-Monitor-Token: test\nX-Monitor-Token: other\n",
            "X-Monitor-Token: test\nCF-Access-Client-Id: id\n",
        ] {
            let mut p = payload();
            p.headers = headers.to_owned();
            p.sha = payload_sha(&p.agent, &p.config, &p.headers);
            assert!(p.validate().is_err(), "accepted unsafe headers");
        }
        for (field, limit) in [("agent", 256 * 1024), ("config", 8192), ("headers", 8192)] {
            let mut value = serde_json::to_value(payload()).unwrap();
            value[field] = json!("x".repeat(limit + 1));
            assert_eq!(serde_json::from_value::<Payload>(value).unwrap().validate(), Err("invalid size or NUL"));
        }
        for agent in ["#!/bin/bash\n", "#!/bin/shx\n", "#!/bin/sh\n\0"] {
            let mut p = payload();
            p.agent = agent.to_owned();
            p.sha = payload_sha(&p.agent, &p.config, &p.headers);
            assert!(p.validate().is_err());
        }
        let mut p = payload();
        p.agent = format!("#!/bin/sh\n{}", "#".repeat(256 * 1024 - 10));
        p.config = "URL=http://127.0.0.1:8080\nHOST_ID=12\nHOST_NAME='宿主机（）·-$(literal)'\n".to_owned();
        p.headers.push_str("CF-Access-Client-Id: id\nCF-Access-Client-Secret: secret\n");
        p.sha = payload_sha(&p.agent, &p.config, &p.headers);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn zhidie_hostmon_response_contract() {
        assert_eq!(response_option(&json!({})), Ok(Some("remove".to_owned())));
        assert_eq!(response_option(&json!({"hostmon": {"sha": payload().sha}})), Ok(None));
        assert_eq!(response_option(&json!({"hostmon": {"remove": true}})), Ok(Some("remove".to_owned())));
        let response = json!({"hostmon": payload()});
        let encoded = response_option(&response).unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap(), response["hostmon"]);
        assert_eq!(response_option(&response).unwrap(), Some(encoded));
        for value in [Value::Null, json!("remove"), json!({}), json!({"remove": false}), json!({"sha": "bad"})] {
            assert!(response_option(&json!({"hostmon": value})).is_err());
        }
        let mut bad = response;
        bad["hostmon"]["config"] = json!("invalid");
        assert!(response_option(&bad).is_err());
    }

    #[test]
    fn zhidie_hostmon_regular_accounts() {
        let list = "_amavisd 83
daemon 1
nobody -2
root 0
Guest 201
admin 501
_hidden 600
";
        assert_eq!(human_users(list), ["admin"]);
        assert_eq!(human_users(&format!("{list}other 502
")), ["admin", "other"]);
        assert!(human_users("garbage

x y
").is_empty());
    }

    #[test]
    fn zhidie_hostmon_heartbeat_and_console_user() {
        assert_eq!(state_fields(None), json!({"os": "macos", "hostmon": {"sha": "", "state": "none"}}));
        let mut state = State { sha: payload().sha, user: "demo".to_owned(), state: "ok".to_owned(), at: 1, installed: true };
        assert_eq!(state_fields(Some(&state))["hostmon"], json!({"sha": state.sha, "state": "ok"}));
        state.state = format!("error:{}", "错".repeat(101));
        let fields = state_fields(Some(&state));
        assert_eq!(fields["hostmon"]["state"].as_str().unwrap().chars().count(), 106);
        state.installed = false;
        assert_eq!(state_fields(Some(&state))["hostmon"]["sha"], "");
        assert!(serde_json::from_str::<State>("not json").is_err());
        for user in ["", "root", "loginwindow", "_mbsetupuser", "has space", "a;id", "用户", &"x".repeat(65)] {
            assert!(!valid_user(user));
        }
        for user in ["demo.user-1", "_user", &"x".repeat(64)] {
            assert!(valid_user(user));
        }
    }
}
