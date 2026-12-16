use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
};

const PRIVATE_MODE: u32 = 0o700;
const STATUS_MODE: u32 = 0o644;
const SUPPORT_MODE: u32 = 0o755;
const SECRET_MODE: u32 = 0o600;
const DAEMON: &str = "zhidie-lan-service";
const CLI: &str = "zhidie-lan";
const PID_FILE: &str = "tailscaled.pid";

fn support_dir(app: &str) -> PathBuf {
    Path::new("/Library/Application Support").join(app)
}

fn state_dir(app: &str) -> PathBuf {
    support_dir(app).join("lan")
}

fn socket_dir(app: &str) -> PathBuf {
    Path::new("/var/run").join(format!("{app}-lan"))
}

fn socket(app: &str) -> PathBuf {
    socket_dir(app).join("tailscaled.sock")
}

fn login_args(a: &Value, backend: &str, last_user: &str) -> Option<Vec<String>> {
    let server = a["login_server"].as_str().unwrap_or_default();
    let key = a["authkey"].as_str().unwrap_or_default();
    let host = a["hostname"].as_str().unwrap_or_default();
    let user = a["user"].as_str().unwrap_or_default();
    let force = matches!(backend, "Running" | "Stopped")
        || a["force"].as_bool() == Some(true)
        || user != last_user;
    if server.is_empty() || key.is_empty() {
        return None;
    }
    let mut args = vec![
        "up".to_owned(),
        format!("--login-server={server}"),
        format!("--auth-key={key}"),
        "--accept-dns=false".to_owned(),
        "--reset".to_owned(),
        "--timeout=60s".to_owned(),
    ];
    if !host.is_empty() {
        args.push(format!("--hostname={host}"));
    }
    if force {
        args.push("--force-reauth".to_owned());
    }
    Some(args)
}

fn auth_marker(dir: &Path, auth: &Value) -> PathBuf {
    let identity = json!([
        auth["login_server"].as_str().unwrap_or_default(),
        auth["authkey"].as_str().unwrap_or_default(),
        auth["hostname"].as_str().unwrap_or_default(),
        auth["user"].as_str().unwrap_or_default(),
        auth["force"].as_bool() == Some(true),
    ]);
    let hash = format!("{:x}", Sha256::digest(identity.to_string().as_bytes()));
    dir.join(format!("auth-{hash}"))
}

fn claim_auth(dir: &Path, auth: &Value) -> io::Result<bool> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(SECRET_MODE);
    }
    // The user->root watcher can replay any earlier Config. Keep every consumed hash, even
    // after a failed login or LAN off/on, and persist it BEFORE invoking the one-shot key.
    match options.open(auth_marker(dir, auth)) {
        Ok(file) => {
            file.sync_all()?;
            #[cfg(target_os = "macos")]
            fs::File::open(dir)?.sync_all()?;
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

fn verified_pid(record: &str, actual: &Path, expected: &Path) -> Option<i32> {
    let pid = record.trim().parse::<i32>().ok()?;
    (pid > 1 && actual == expected && expected.file_name()? == DAEMON).then_some(pid)
}

/// Only the platform's explicit word makes this a host: Mac. `hostmon` does not: whole-rental
/// (vm:) Macs are monitored too. A platform that does not send the field allows no staff LAN.
fn host_binding(reply: &Value) -> bool {
    reply["host_binding"].as_bool() == Some(true) && reply["revoked"].as_bool() != Some(true)
}

const OPT_LAN: &str = "zhidie-lan";
const OPT_AUTH: &str = "zhidie-lan-auth";
const OPT_OPS: &str = "zhidie-lan-ops";
const OPT_OPS_AUTH: &str = "zhidie-lan-ops-auth";
const OPT_HOST: &str = "zhidie-lan-host";

/// What the window shows for a staff join that only a new code can repair.
const REJOIN: &str = "rejoin";

/// The credentials are the whole request: submitting them joins, submitting them empty leaves. The switch is
/// derived here and stored in the same write, so no heartbeat can see one without the other.
pub(crate) fn commit_staff_request(
    mut options: std::collections::HashMap<String, String>, mut preserved: Vec<&'static str>,
) -> (std::collections::HashMap<String, String>, Vec<&'static str>) {
    if preserved.contains(&OPT_OPS_AUTH) {
        return (options, preserved); // not submitted, or this Mac may not join
    }
    let join = options.get(OPT_OPS_AUTH).is_some_and(|auth| !auth.is_empty());
    preserved.retain(|key| *key != OPT_OPS);
    options.insert(OPT_OPS.to_owned(), if join { "Y" } else { "" }.to_owned());
    (options, preserved)
}

/// The one-time code is spent, so a staff node that is logged out, or has no state to start from, cannot
/// recover by itself. A lease gets a new key from the platform instead.
fn needs_new_code(kind: Identity, backend: &str, pending_auth: bool) -> bool {
    kind == Identity::Staff && !pending_auth && matches!(backend, "" | "NeedsLogin")
}

// A new enrollment has no heartbeat yet, even if the platform returned the same token.
fn binding_changes(reply: Option<&Value>) -> &'static [(&'static str, &'static str)] {
    match reply {
        Some(v) if host_binding(v) => &[(OPT_HOST, "Y")],
        Some(v) if v["revoked"].as_bool() == Some(true) => &[
            (OPT_HOST, ""), (OPT_OPS, ""), (OPT_OPS_AUTH, ""), (OPT_LAN, ""), (OPT_AUTH, ""),
        ],
        _ => &[(OPT_HOST, ""), (OPT_OPS, ""), (OPT_OPS_AUTH, "")],
    }
}

// A host with no lease receives want:false on every heartbeat. Keep its staff join only.
fn platform_options(
    lan: &Value, lease_active: &str, host: &str, ops: &str, lease_auth: &str, staff_auth: &str,
) -> (String, String, String, String) {
    if lan["revoked"].as_bool() == Some(true) {
        return Default::default();
    }
    if lan["want"].as_bool() == Some(true) && lease_active != "N" {
        let auth = match lan["authkey"].as_str() {
            Some(key) if !key.is_empty() => {
                let mut auth = lan.clone();
                auth["force"] = Value::Bool(true);
                auth.to_string()
            }
            _ => lease_auth.to_owned(),
        };
        ("Y".to_owned(), String::new(), auth, String::new())
    } else if ops == "Y" && host == "Y" {
        (String::new(), ops.to_owned(), String::new(), staff_auth.to_owned())
    } else {
        Default::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Identity {
    Staff,
    Lease,
}

impl Identity {
    fn auth_option(self) -> &'static str {
        match self {
            Self::Staff => OPT_OPS_AUTH,
            Self::Lease => OPT_AUTH,
        }
    }

    fn record(self) -> &'static str {
        match self {
            Self::Staff => "staff",
            Self::Lease => "lease",
        }
    }

    fn matches_state(self, record: &str) -> bool {
        // Before staff LAN shipped, only leases could have created node state.
        self.record() == record || (record.is_empty() && self == Self::Lease)
    }

    fn can_start(self, record: &str, has_state: bool, fresh_key: bool) -> bool {
        fresh_key || (has_state && self.matches_state(record))
    }
}

fn wanted_identity(lease: bool, lease_valid: bool, host: bool, ops: bool) -> Option<Identity> {
    if lease {
        lease_valid.then_some(Identity::Lease)
    } else {
        (host && ops).then_some(Identity::Staff)
    }
}

fn lease_not_expired(deadline: &str, now: f64) -> bool {
    deadline.parse::<f64>().ok()
        .filter(|until| until.is_finite() && *until > 0.0)
        .map_or(true, |until| until > now)
}

#[cfg(target_os = "macos")]
pub use runtime::{apply_binding, apply_platform, staff_options, start_root};

#[cfg(target_os = "macos")]
mod runtime {
    use super::*;
    use hbb_common::{
        anyhow::anyhow,
        bail,
        config::{is_incoming_only, Config, APP_NAME},
        libc, log, ResultType,
    };
    use std::{
        fs::DirBuilder,
        io::{Read, Write},
        os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        process::{Child, Command, Stdio},
        sync::{mpsc, Mutex, MutexGuard},
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    const TICK: Duration = Duration::from_secs(3);

    /// Held while the staff options are read and written back, by the heartbeat and by the window's request.
    pub fn staff_options() -> MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn apply_platform(lan: &Value) {
        if !is_incoming_only() {
            return;
        }
        if lan["revoked"].as_bool() == Some(true) {
            return apply_binding(Some(lan));
        }
        let _staff = staff_options();
        let lease_auth = if Config::get_option(OPT_LAN) == "Y" {
            Config::get_option(OPT_AUTH)
        } else {
            String::new()
        };
        let (value, ops, auth, staff_auth) = platform_options(
            lan, &Config::get_option("zhidie-lease-active"), &Config::get_option(OPT_HOST),
            &Config::get_option(OPT_OPS), &lease_auth, &Config::get_option(OPT_OPS_AUTH),
        );
        for (key, value) in [(OPT_OPS, ops), (OPT_OPS_AUTH, staff_auth), (OPT_AUTH, auth), (OPT_LAN, value)] {
            if Config::get_option(key) != value {
                Config::set_option(key.to_owned(), value);
            }
        }
    }

    pub fn apply_binding(reply: Option<&Value>) {
        if !is_incoming_only() {
            return;
        }
        let _staff = staff_options();
        for &(key, value) in binding_changes(reply) {
            if Config::get_option(key) != value {
                Config::set_option(key.to_owned(), value.to_owned());
            }
        }
    }

    fn wanted() -> Option<Identity> {
        if !crate::zhidie_managed::device_bound() {
            return None;
        }
        wanted_identity(
            Config::get_option(OPT_LAN) == "Y",
            Config::get_option("zhidie-lease-active") != "N"
                && lease_not_expired(&Config::get_option("zhidie-lease-deadline"),
                    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()),
            Config::get_option(OPT_HOST) == "Y",
            Config::get_option(OPT_OPS) == "Y",
        )
    }

    fn trusted_dir(path: &Path) -> ResultType<()> {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            bail!("unsafe LAN directory: {}", path.display());
        }
        Ok(())
    }

    fn ensure_dir(path: &Path, mode: u32) -> ResultType<()> {
        match DirBuilder::new().mode(mode).create(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        trusted_dir(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        Ok(())
    }

    fn atomic_write(path: &Path, data: &[u8], mode: u32) -> ResultType<()> {
        let parent = path.parent().ok_or_else(|| anyhow!("missing LAN file parent"))?;
        let temp = parent.join(format!(".lan-{}", uuid::Uuid::new_v4()));
        let result = (|| -> ResultType<()> {
            let mut file = OpenOptions::new().write(true).create_new(true).mode(SECRET_MODE).open(&temp)?;
            file.write_all(data)?;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
            file.sync_all()?;
            fs::rename(&temp, path)?;
            fs::File::open(parent)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            remove_file(&temp)?;
        }
        result
    }

    fn remove_file(path: &Path) -> ResultType<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn read_optional(path: &Path) -> ResultType<String> {
        match fs::read_to_string(path) {
            Ok(value) => Ok(value),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e.into()),
        }
    }

    fn process_path(pid: i32) -> ResultType<Option<PathBuf>> {
        let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let count = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
        if count <= 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                return Ok(None);
            }
            return Err(error.into());
        }
        use std::os::unix::ffi::OsStrExt;
        let end = buffer.iter().position(|b| *b == 0).ok_or_else(|| anyhow!("invalid LAN process path"))?;
        Ok(Some(Path::new(std::ffi::OsStr::from_bytes(&buffer[..end])).to_owned()))
    }

    fn signal(pid: i32, sig: i32) -> ResultType<()> {
        if unsafe { libc::kill(pid, sig) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error.into());
            }
        }
        Ok(())
    }

    fn stop_previous(pid_file: &Path, expected: &Path) -> ResultType<()> {
        let record = read_optional(pid_file)?;
        let Some(pid) = record.trim().parse::<i32>().ok().filter(|pid| *pid > 1) else {
            return remove_file(pid_file);
        };
        if let Some(actual) = process_path(pid)? {
            if verified_pid(&record, &actual, expected).is_none() {
                log::trace!("zhidie lan: discarding stale pid file for a different executable");
                return remove_file(pid_file);
            }
            signal(pid, libc::SIGTERM)?;
            // A previous child can be a zombie until launchd reaps it. SIGKILL is harmless
            // there; recheck the executable before escalation so a reused PID is not killed.
            thread::sleep(Duration::from_millis(500));
            if let Some(actual) = process_path(pid)? {
                if verified_pid(&record, &actual, expected).is_some() {
                    signal(pid, libc::SIGKILL)?;
                }
            }
        }
        remove_file(pid_file)
    }

    struct OwnedChild(Child);

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            if let Err(e) = (|| -> io::Result<()> {
                if self.0.try_wait()?.is_none() {
                    self.0.kill()?;
                }
                self.0.wait()?;
                Ok(())
            })() {
                hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie lan child cleanup: {e}");
            }
        }
    }

    struct Supervisor {
        app: String,
        helpers: PathBuf,
        daemon: Option<OwnedChild>,
        last_status: Option<(Instant, bool)>,
    }

    impl Supervisor {
        fn new() -> ResultType<Self> {
            let app = APP_NAME.read().unwrap().clone();
            for parent in ["/Library", "/Library/Application Support", "/private", "/private/var", "/private/var/run"] {
                trusted_dir(Path::new(parent))?;
            }
            ensure_dir(&support_dir(&app), SUPPORT_MODE)?;
            ensure_dir(&state_dir(&app), PRIVATE_MODE)?;
            ensure_dir(&socket_dir(&app), PRIVATE_MODE)?;
            let exe = fs::canonicalize(std::env::current_exe()?)?;
            let contents = exe.parent().and_then(Path::parent).ok_or_else(|| anyhow!("missing app Contents directory"))?;
            let helpers = contents.join("Helpers");
            let supervisor = Self { app, helpers, daemon: None, last_status: None };
            stop_previous(&supervisor.pid_file(), &supervisor.helpers.join(DAEMON))?;
            Ok(supervisor)
        }

        fn pid_file(&self) -> PathBuf {
            state_dir(&self.app).join(PID_FILE)
        }

        fn publish(&self, state: &str, ip: &str, msg: &str) -> ResultType<()> {
            let path = support_dir(&self.app).join("lan.json");
            let value = json!({"state": state, "ip": ip, "msg": msg}).to_string();
            if read_optional(&path)? == value {
                return Ok(());
            }
            atomic_write(&path, value.as_bytes(), STATUS_MODE)
        }

        fn command(&self, binary: &str) -> ResultType<Command> {
            for dir in self.helpers.ancestors().take(3) {
                trusted_dir(dir)?;
            }
            let path = self.helpers.join(binary);
            let meta = fs::symlink_metadata(&path)?;
            if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                bail!("unsafe LAN helper: {}", path.display());
            }
            let mut cmd = Command::new(path);
            cmd.env_clear()
                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                .env("TS_NO_LOGS_NO_SUPPORT", "true")
                .env("TS_LOGS_DIR", state_dir(&self.app))
                .env("TS_DEBUG_ALWAYS_USE_DERP", "true")
                .current_dir(state_dir(&self.app))
                .arg(format!("--socket={}", socket(&self.app).display()))
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            // Inherit the LaunchDaemon's process group: launchd kills remaining children on
            // service exit (daemon.plist does not set AbandonProcessGroup).
            Ok(cmd)
        }

        fn cli(&self, kind: Identity, args: &[String]) -> ResultType<String> {
            if wanted() != Some(kind) {
                bail!("LAN request cancelled");
            }
            let mut child = OwnedChild(self.command(CLI)?.args(args).stdout(Stdio::piped()).spawn()?);
            let mut stdout = child.0.stdout.take().ok_or_else(|| anyhow!("missing LAN CLI stdout"))?;
            let (tx, rx) = mpsc::channel();
            thread::Builder::new().spawn(move || {
                let mut output = String::new();
                let result = stdout.read_to_string(&mut output).map(|_| output);
                if tx.send(result).is_err() {
                    log::trace!("zhidie lan CLI output discarded after cancellation");
                }
            })?;
            let limit = if args.first().map(String::as_str) == Some("up") { 90 } else { 15 };
            let deadline = Instant::now() + Duration::from_secs(limit);
            loop {
                if wanted() != Some(kind) {
                    bail!("LAN request cancelled");
                }
                if let Some(status) = child.0.try_wait()? {
                    if !status.success() {
                        bail!("LAN CLI exited with {status}");
                    }
                    return Ok(rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??);
                }
                if Instant::now() >= deadline {
                    bail!("LAN CLI timed out");
                }
                thread::sleep(Duration::from_millis(100));
            }
        }

        fn stop(&mut self) -> ResultType<()> {
            self.last_status = None;
            if let Some(_child) = self.daemon.take() {
                stop_previous(&self.pid_file(), &self.helpers.join(DAEMON))?;
            }
            Ok(())
        }

        fn tick(&mut self) -> ResultType<()> {
            let Some(kind) = wanted() else {
                self.stop()?;
                return self.publish("Stopped", "", "");
            };
            let dir = state_dir(&self.app);
            let marker = dir.join("identity-kind");
            let state = dir.join("tailscaled.state");
            let record = match read_optional(&marker) {
                Ok(record) => record,
                Err(error) => {
                    self.stop()?;
                    return Err(error);
                }
            };
            if !kind.matches_state(&record) {
                self.stop()?;
                // Keep auth-* claims so a replay cannot reuse a consumed key.
                remove_file(&state)?;
                remove_file(&dir.join("last-user"))?;
            }
            if record != kind.record() {
                atomic_write(&marker, kind.record().as_bytes(), SECRET_MODE)?;
            }
            let auth = Config::get_option(kind.auth_option());
            let auth: Option<Value> = if auth.is_empty() { None } else { Some(serde_json::from_str(&auth)?) };
            let pending_auth = match auth.as_ref() {
                Some(auth) => !auth_marker(&dir, auth).try_exists()? && login_args(auth, "", "").is_some(),
                None => false,
            };
            let alive = match self.daemon.as_mut() {
                Some(child) => child.0.try_wait()?.is_none(),
                None => false,
            };
            if !alive {
                self.daemon = None;
                self.last_status = None;
                if wanted() != Some(kind) {
                    return self.publish("Stopped", "", "");
                }
                if !kind.can_start(&record, state.try_exists()?, pending_auth) {
                    let (state, msg) = if needs_new_code(kind, "", pending_auth) { ("Error", REJOIN) } else { ("Stopped", "") };
                    return self.publish(state, "", msg);
                }
                let log_path = dir.join("tailscaled.log");
                remove_file(&log_path)?;
                let log_file = OpenOptions::new().write(true).create_new(true).mode(SECRET_MODE).open(log_path)?;
                let child = OwnedChild(self.command(DAEMON)?
                    .arg(format!("--statedir={}", dir.display()))
                    .arg(format!("--state={}", state.display()))
                    .args(["--tun=utun", "--port=0", "--no-logs-no-support"])
                    .stdout(log_file.try_clone()?).stderr(log_file).spawn()?);
                atomic_write(&self.pid_file(), child.0.id().to_string().as_bytes(), SECRET_MODE)?;
                self.daemon = Some(child);
                return self.publish("Starting", "", "");
            }
            if !pending_auth && self.last_status.is_some_and(|(at, running)| running && at.elapsed() < Duration::from_secs(30)) {
                return Ok(());
            }
            let raw = self.cli(kind, &["status".to_owned(), "--json".to_owned()])?;
            let status: Value = serde_json::from_str(&raw)?;
            let backend = status["BackendState"].as_str().unwrap_or_default();
            self.last_status = Some((Instant::now(), backend == "Running"));
            if let Some(auth) = auth {
                let last_user = read_optional(&dir.join("last-user"))?;
                if let Some(args) = login_args(&auth, backend, &last_user) {
                    if claim_auth(&dir, &auth)? {
                        self.last_status = None;
                        self.cli(kind, &args)?;
                        atomic_write(&dir.join("last-user"), auth["user"].as_str().unwrap_or_default().as_bytes(), SECRET_MODE)?;
                        return self.publish("Starting", "", "");
                    }
                }
            }
            if backend == "NeedsLogin" && needs_new_code(kind, backend, false) {
                return self.publish("Error", "", REJOIN);
            }
            let ip = status["Self"]["TailscaleIPs"].as_array()
                .and_then(|ips| ips.iter().filter_map(Value::as_str).find(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok()))
                .unwrap_or_default();
            self.publish(backend, ip, "")
        }
    }

    pub fn start_root() {
        if !is_incoming_only() || !crate::platform::macos::is_root() {
            return;
        }
        if let Err(e) = thread::Builder::new().name("zhidie-lan".to_owned()).spawn(|| loop {
            match Supervisor::new() {
                Ok(mut supervisor) => loop {
                    if let Err(e) = supervisor.tick() {
                        hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie lan: {e}");
                        if let Err(e) = supervisor.publish("Error", "", &e.to_string()) {
                            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie lan status: {e}");
                        }
                    }
                    thread::sleep(TICK);
                },
                Err(e) => hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie lan startup: {e}"),
            }
            thread::sleep(TICK);
        }) {
            log::warn!("zhidie lan thread: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zhidie_lan_mac_login_parameters() {
        let mut auth = json!({"login_server": "https://headscale.example.test", "authkey": "key", "hostname": "mac", "user": "customer"});
        let mut expected = vec!["up", "--login-server=https://headscale.example.test", "--auth-key=key", "--accept-dns=false", "--reset", "--timeout=60s", "--hostname=mac"];
        assert_eq!(login_args(&auth, "NeedsLogin", "customer").unwrap(), expected);
        expected.push("--force-reauth");
        for backend in ["Running", "Stopped"] {
            assert_eq!(login_args(&auth, backend, "customer").unwrap(), expected);
        }
        assert_eq!(login_args(&auth, "NeedsLogin", "other").unwrap(), expected);
        auth["force"] = json!(true);
        assert_eq!(login_args(&auth, "NeedsLogin", "customer").unwrap(), expected);
        auth["authkey"] = json!("");
        assert!(login_args(&auth, "Running", "customer").is_none());
        auth["authkey"] = json!("key");
        auth["login_server"] = json!("");
        assert!(login_args(&auth, "Running", "customer").is_none());
    }

    #[test]
    fn zhidie_lan_mac_monitoring_does_not_make_a_rental_a_host() {
        assert!(host_binding(&json!({"host_binding": true, "hostmon": {"sha": "x"}})));
        for reply in [json!({}), json!({"hostmon": {"sha": "x"}}), json!({"hostmon": {"remove": true}}),
            json!({"host_binding": false, "hostmon": {"sha": "x"}}), json!({"host_binding": "true"}),
            json!({"host_binding": true, "revoked": true}), json!({"want": false, "revoked": true})] {
            assert!(!host_binding(&reply), "{reply}");
        }
    }

    #[test]
    fn zhidie_lan_mac_staff_join_survives_heartbeats_until_a_lease_or_unbind() {
        let staff = r#"{"login_server":"https://hs.example.test","authkey":"code-key","force":true}"#;
        let idle = json!({"want": false});
        assert_eq!(platform_options(&idle, "N", "Y", "Y", "old-lease", staff),
            (String::new(), "Y".to_owned(), String::new(), staff.to_owned()));
        let (lan, ops, auth, ops_auth) = platform_options(
            &json!({"want": true, "authkey": "lease-key"}), "Y", "Y", "Y", "", staff);
        assert_eq!((lan.as_str(), ops.as_str(), ops_auth.as_str()), ("Y", "", ""));
        assert!(auth.contains("lease-key") && auth.contains(r#""force":true"#));
        let empty = (String::new(), String::new(), String::new(), String::new());
        // Revoking ends a staff join, and a vm: (whole-rental) binding never keeps one.
        assert_eq!(platform_options(&json!({"want": false, "revoked": true}), "", "Y", "Y", "", staff), empty);
        assert_eq!(platform_options(&idle, "N", "", "Y", "", staff), empty);
        assert_eq!(platform_options(&idle, "N", "Y", "", "", "stale"), empty);
    }

    #[test]
    fn zhidie_lan_late_staff_join_never_supplies_lease_credentials() {
        let lease = wanted_identity(true, true, true, true).unwrap();
        assert_eq!(lease.auth_option(), "zhidie-lan-auth");
        assert_eq!(wanted_identity(false, false, true, true).unwrap().auth_option(), "zhidie-lan-ops-auth");
        assert_eq!(wanted_identity(false, true, false, true), None);
        assert_eq!(wanted_identity(true, false, true, true), None);
        for previous in ["", "customer-key"] {
            assert_eq!(platform_options(&json!({"want": true}), "Y", "Y", "Y", previous, "late-staff-key"),
                ("Y".to_owned(), String::new(), previous.to_owned(), String::new()));
        }
    }

    #[test]
    fn zhidie_lan_staff_join_is_one_write_that_an_idle_heartbeat_cannot_split() {
        let idle = json!({"want": false});
        let empty = (String::new(), String::new(), String::new(), String::new());
        // The heartbeat lands before the window's only write: there is nothing to clear yet.
        assert_eq!(platform_options(&idle, "N", "Y", "", "", ""), empty);
        let submit = |auth: &str| commit_staff_request(
            std::collections::HashMap::from([(OPT_OPS_AUTH.to_owned(), auth.to_owned())]), vec![OPT_HOST, OPT_OPS]);
        let (options, preserved) = submit("staff-key");
        assert_eq!(options[OPT_OPS], "Y");
        assert!(!preserved.contains(&OPT_OPS));
        // After it, the switch and the credentials are both there and both stay.
        assert_eq!(platform_options(&idle, "N", "Y", &options[OPT_OPS], "", &options[OPT_OPS_AUTH]),
            (String::new(), "Y".to_owned(), String::new(), "staff-key".to_owned()));
        // Leaving is one write too.
        assert_eq!(submit("").0[OPT_OPS], "");
        // Saving another setting, or a Mac that may not join, leaves the stored switch alone.
        let (other, preserved) = commit_staff_request(
            std::collections::HashMap::from([("other".to_owned(), "x".to_owned())]), vec![OPT_OPS, OPT_OPS_AUTH]);
        assert!(!other.contains_key(OPT_OPS) && preserved.contains(&OPT_OPS));
    }

    #[test]
    fn zhidie_lan_failed_staff_join_asks_for_a_new_code() {
        use Identity::{Lease, Staff};
        assert!(needs_new_code(Staff, "NeedsLogin", false));
        assert!(needs_new_code(Staff, "", false));
        assert!(!needs_new_code(Staff, "NeedsLogin", true));
        for backend in ["NoState", "Starting", "Running", "Stopped"] {
            assert!(!needs_new_code(Staff, backend, false), "{backend}");
        }
        assert!(!needs_new_code(Lease, "NeedsLogin", false));
    }

    #[test]
    fn zhidie_lan_revoke_and_enrollment_clear_staff_without_a_lan_reply() {
        let revoked = json!({"revoked": true, "host_binding": true, "rotate": true});
        for reply in [Some(&revoked), None] {
            let changes = binding_changes(reply);
            for key in [OPT_HOST, OPT_OPS, OPT_OPS_AUTH] {
                assert!(changes.contains(&(key, "")));
            }
        }
        assert_eq!(binding_changes(Some(&json!({"host_binding": true}))), &[(OPT_HOST, "Y")]);
        assert!(binding_changes(Some(&json!({"hostmon": {}}))).contains(&(OPT_HOST, "")));
    }

    #[test]
    fn zhidie_lan_node_identity_change_requires_fresh_key() {
        use Identity::{Lease, Staff};
        assert!(Lease.can_start("", true, false));
        assert!(!Staff.can_start("", true, false));
        for (new, old) in [(Lease, Staff), (Staff, Lease)] {
            assert!(!new.matches_state(old.record()));
            assert!(!new.can_start(old.record(), true, false));
            assert!(!new.can_start(new.record(), false, false));
            assert!(new.can_start(new.record(), true, false));
            assert!(new.can_start(old.record(), false, true));
        }
    }

    #[test]
    fn zhidie_lan_mac_auth_is_consumed_before_login_and_survives_replay() {
        let dir = std::env::temp_dir().join(format!("zhidie-lan-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let auth = json!({"login_server": "https://headscale.example.test", "authkey": "secret"});
        assert!(claim_auth(&dir, &auth).unwrap());
        // A failed CLI call, process restart and an off/on must not reuse the same key.
        assert!(!claim_auth(&dir, &auth).unwrap());
        let replay: Value = serde_json::from_str(r#"{"authkey":"secret", "login_server":"https://headscale.example.test"}"#).unwrap();
        assert!(!claim_auth(&dir, &replay).unwrap());
        assert!(claim_auth(&dir, &json!({"authkey": "new-key"})).unwrap());
        assert!(!claim_auth(&dir, &auth).unwrap());
        for file in fs::read_dir(&dir).unwrap() {
            let file = file.unwrap();
            assert!(!file.file_name().to_string_lossy().contains("secret"));
            assert!(fs::read(file.path()).unwrap().is_empty());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn zhidie_lan_mac_pid_paths_and_permissions() {
        let helper = Path::new("/Applications/ZhidieHost.app/Contents/Helpers/zhidie-lan-service");
        assert_eq!(verified_pid("123\n", helper, helper), Some(123));
        for record in ["", "0", "1", "-123", "2147483648", "123 extra"] {
            assert_eq!(verified_pid(record, helper, helper), None);
        }
        assert_eq!(verified_pid("123", Path::new("/usr/local/bin/tailscaled"), helper), None);
        assert_eq!(verified_pid("123", Path::new("/tmp/zhidie-lan-service"), helper), None);
        assert_eq!(socket("ZhidieHost"), Path::new("/var/run/ZhidieHost-lan/tailscaled.sock"));
        assert_eq!(state_dir("ZhidieHost"), Path::new("/Library/Application Support/ZhidieHost/lan"));
        assert_eq!(support_dir("ZhidieHost").join("lan.json"), Path::new("/Library/Application Support/ZhidieHost/lan.json"));
        assert_eq!((PRIVATE_MODE, SECRET_MODE, STATUS_MODE, SUPPORT_MODE), (0o700, 0o600, 0o644, 0o755));
        assert_eq!((CLI, DAEMON, PID_FILE), ("zhidie-lan", "zhidie-lan-service", "tailscaled.pid"));
        assert!(lease_not_expired("", 100.0));
        assert!(lease_not_expired("101", 100.0));
        assert!(!lease_not_expired("100", 100.0));
        assert!(!lease_not_expired("99", 100.0));
    }
}
