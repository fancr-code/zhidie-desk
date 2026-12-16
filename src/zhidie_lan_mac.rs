//! The Mac client has a dedicated LAN-only LaunchDaemon, independent of RustDesk IPC.
use hbb_common::{bail, ResultType};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io,
    path::Path,
};

#[derive(Deserialize, Serialize)]
struct Auth {
    login_server: String,
    authkey: String,
    hostname: String,
    user: String,
    #[serde(default)]
    force: bool,
}

impl Auth {
    const MAX_CLAIMS: usize = 512;

    fn valid_key(&self) -> bool {
        // Headscale issues either a legacy 24-byte hex key or a prefixed URL-safe key.
        match self.authkey.strip_prefix("hskey-auth-") {
            Some(key) => {
                key.len() == 12 + 1 + 64
                    && key.as_bytes()[12] == b'-'
                    && key.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            }
            None => self.authkey.len() == 48 && self.authkey.bytes().all(|c| c.is_ascii_hexdigit()),
        }
    }

    fn validate(&self) -> ResultType<()> {
        // Match HS_URL verbatim, before a URL parser can normalize an explicit port or path.
        if self.login_server != "https://hs.fancr.top"
            || !self.valid_key()
            || self.user.is_empty()
            || self.hostname.contains(&self.authkey)
            || self.login_server.contains(&self.authkey)
            || [&self.hostname, &self.user, &self.authkey]
                .iter()
                .any(|v| v.chars().any(char::is_control))
        {
            bail!("invalid LAN login");
        }
        Ok(())
    }

    fn login_args(&self, file: &Path, backend: &str, last_user: &str) -> Vec<String> {
        let mut args = vec![
            "up".to_owned(),
            format!("--login-server={}", self.login_server),
            format!("--auth-key=file:{}", file.display()),
            "--accept-dns=false".to_owned(),
            "--reset".to_owned(),
            "--timeout=60s".to_owned(),
        ];
        if !self.hostname.is_empty() {
            args.push(format!("--hostname={}", self.hostname));
        }
        if self.force || self.user != last_user || matches!(backend, "Running" | "Stopped") {
            args.push("--force-reauth".to_owned());
        }
        args
    }

    fn start_up<T>(&self, dir: &Path, spawn: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        const TTL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
        const WINDOW: std::time::Duration = std::time::Duration::from_secs(15 * 60);
        let now = std::time::SystemTime::now();
        let hash = format!("{:x}", Sha256::digest(self.authkey.as_bytes()));
        let path = dir.join(format!("auth-{hash}"));
        let mut count = 0;
        let mut recent = 0;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if !entry.file_name().to_string_lossy().starts_with("auth-") || !entry.file_type()?.is_file() {
                continue;
            }
            let age = now.duration_since(entry.metadata()?.modified()?).unwrap_or_default();
            if age >= TTL {
                fs::remove_file(entry.path())?;
            } else {
                count += 1;
                recent += usize::from(age < WINDOW);
            }
        }
        if path.try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        // Even syntactically valid requests cannot consume all 512 slots in a day.
        if count >= Self::MAX_CLAIMS || recent >= 5 {
            return Err(io::Error::new(io::ErrorKind::Other, "LAN claim limit reached"));
        }
        // Only the supervisor starts up, serially. A started CLI can consume the key even on failure.
        let child = spawn()?;
        let mut opts = OpenOptions::new();
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.write(true)
            .create_new(true)
            .open(path)?
            .sync_all()?;
        #[cfg(target_os = "macos")]
        fs::File::open(dir)?.sync_all()?;
        Ok(child)
    }
}

fn parse_status(raw: &str) -> ResultType<Value> {
    let status: Value = serde_json::from_str(raw)?;
    match status["BackendState"].as_str() {
        Some("Starting" | "Running" | "Stopped" | "NeedsLogin" | "NeedsMachineAuth") => Ok(status),
        _ => bail!("invalid LAN helper status"),
    }
}

fn ipv4(node: &Value) -> &str {
    node["TailscaleIPs"]
        .as_array()
        .and_then(|ips| {
            ips.iter()
                .filter_map(Value::as_str)
                .find(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok())
        })
        .unwrap_or_default()
}

fn summarize(status: &Value) -> Value {
    let mut peers: Vec<_> = status["Peer"]
        .as_object()
        .into_iter()
        .flat_map(|map| map.values())
        .map(|p| {
            json!({
                "name": p["HostName"].as_str().unwrap_or_default(),
                "ip": ipv4(p),
                "online": p["Online"].as_bool().unwrap_or_default(),
            })
        })
        .collect();
    peers.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    json!({"state": status["BackendState"].as_str().unwrap_or("Error"),
           "ip": ipv4(&status["Self"]), "msg": "", "peers": peers})
}

#[cfg(target_os = "macos")]
pub(crate) use native::{client_option, handle_option, refresh_on_launch, service_command};

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use hbb_common::{
        anyhow::anyhow,
        config::{Config, LocalConfig},
        libc, log,
    };
    use std::{
        fs::DirBuilder,
        io::{Read, Write},
        net::Shutdown,
        os::unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            io::AsRawFd,
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
        path::PathBuf,
        process::{Child, Command, Stdio},
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Mutex,
        },
        thread,
        time::{Duration, Instant},
    };

    struct Layout {
        app: &'static str,
        label: &'static str,
        cli: &'static str,
        daemon: &'static str,
    }

    const LAN: Layout = Layout {
        app: "ZhidieDesk",
        label: "top.fancr.zhidiedesk.lan",
        cli: "zhidie-lan",
        daemon: "zhidie-lan-service",
    };

    impl Layout {
        fn service(&self) -> PathBuf {
            self.support().join("LanService")
        }
        fn contents(&self) -> PathBuf {
            self.service().join(format!("{}.app/Contents", self.app))
        }
        fn helper(&self, name: &str) -> PathBuf {
            self.contents().join("Helpers").join(name)
        }
        fn support(&self) -> PathBuf {
            Path::new("/Library/Application Support").join(self.app)
        }
        fn state(&self) -> PathBuf {
            self.support().join("lan")
        }
        fn control(&self) -> PathBuf {
            self.support().join("lan.sock")
        }
        fn plist(&self) -> PathBuf {
            Path::new("/Library/LaunchDaemons").join(format!("{}.plist", self.label))
        }
    }

    const OPT_LAN: &str = "zhidie-lan";
    const OPT_STATUS: &str = "zhidie-lan-status";
    const OPT_AUTH: &str = "zhidie-lan-auth";
    const OPT_SIGNED_OUT: &str = "zhidie-lan-signed-out";
    const OPT_USER: &str = "zhidie-lan-user";
    const TICK: Duration = Duration::from_secs(3);
    const MAX_REQUEST: usize = 16384;
    const REFRESH_INTERVAL: Duration = Duration::from_secs(600);
    static REFRESH: AtomicBool = AtomicBool::new(false);
    static TERMINATING: AtomicBool = AtomicBool::new(false);

    extern "C" fn terminate(_: libc::c_int) {
        TERMINATING.store(true, Ordering::Release);
    }

    #[derive(Serialize, Deserialize)]
    enum Request {
        Join(Auth),
        Stop,
        Ping,
        #[serde(rename = "refresh")]
        Refresh,
    }

    fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
        let (mut uid, mut gid) = (0, 0);
        if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uid)
    }

    fn console_uid() -> io::Result<u32> {
        Ok(fs::metadata("/dev/console")?.uid())
    }

    fn installed() -> bool {
        LAN.plist().is_file() && send(&Request::Ping).is_ok()
    }

    fn component_present() -> bool {
        [
            LAN.plist(),
            LAN.control(),
            LAN.support().join("lan.json"),
            LAN.state(),
            LAN.service(),
            LAN.support().join(".lan-lock"),
        ]
        .iter()
        .any(|path| !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound))
    }

    pub(crate) fn refresh_on_launch() {
        if crate::platform::macos::zhidie_update::is_client() && LAN.plist().is_file() {
            if let Err(e) = thread::Builder::new().spawn(|| {
                if let Err(e) = send(&Request::Refresh) {
                    log::trace!("LAN refresh deferred: {e}");
                }
            }) {
                log::trace!("LAN refresh unavailable: {e}");
            }
        }
    }

    fn remaining(deadline: Instant) -> io::Result<Duration> {
        deadline.checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }

    fn write_until(mut stream: &UnixStream, mut data: &[u8], deadline: Instant) -> io::Result<()> {
        while !data.is_empty() {
            stream.set_write_timeout(Some(remaining(deadline)?))?;
            let n = stream.write(data)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            data = &data[n..];
        }
        Ok(())
    }

    fn read_request(mut stream: &UnixStream, deadline: Instant) -> ResultType<Request> {
        let mut data = [0u8; MAX_REQUEST + 1];
        let mut size = 0;
        loop {
            stream.set_read_timeout(Some(remaining(deadline)?))?;
            let n = stream.read(&mut data[size..])?;
            if n == 0 {
                return Ok(serde_json::from_slice(&data[..size])?);
            }
            size += n;
            if size > MAX_REQUEST {
                bail!("LAN request too large");
            }
        }
    }

    fn send(request: &Request) -> ResultType<()> {
        let data = serde_json::to_vec(request)?;
        if data.len() > MAX_REQUEST {
            bail!("LAN request too large");
        }
        let start = Instant::now();
        let deadline = start + match request {
            Request::Join(_) => Duration::from_secs(135),
            Request::Stop => Duration::from_secs(25),
            Request::Ping => Duration::from_millis(300),
            Request::Refresh => TICK,
        };
        let mut stream = UnixStream::connect(LAN.control())?;
        if peer_uid(&stream)? != 0 {
            bail!("invalid LAN service owner");
        }
        write_until(&stream, &data, deadline.min(start + TICK))?;
        stream.shutdown(Shutdown::Write)?;
        stream.set_read_timeout(Some(remaining(deadline)?))?;
        let mut ack = [0];
        stream.read_exact(&mut ack)?;
        if ack != [1] {
            bail!("LAN request failed");
        }
        Ok(())
    }

    fn component_script(action: &str) -> String {
        format!(
            "action={action}\napp={}\nlabel={}\ncli={}\ndaemon={}\n{}",
            LAN.app,
            LAN.label,
            LAN.cli,
            LAN.daemon,
            include_str!("../res/zhidie/mac/lan_component.sh")
        )
    }

    fn administer(action: &str) -> ResultType<()> {
        let prompt = if action == "install" {
            "知迭云电脑需要管理员权限来安装虚拟局域网组件。"
        } else {
            "知迭云电脑需要管理员权限来卸载虚拟局域网组件。"
        };
        let output = Command::new("/usr/bin/osascript")
            .args([
                "-e",
                r#"on run {scriptBody, reason}
                do shell script scriptBody with prompt reason with administrator privileges
            end run"#,
            ])
            .arg(component_script(action))
            .arg(prompt)
            .output()?;
        if !output.status.success() {
            if String::from_utf8_lossy(&output.stderr).contains("(-128)") {
                bail!("cancelled");
            }
            bail!("LAN component operation failed");
        }
        Ok(())
    }

    fn component(action: &str) -> ResultType<()> {
        match action {
            "install" => {
                if !installed() {
                    administer(action)?;
                }
            }
            "uninstall" => {
                administer(action)?;
                if component_present() {
                    bail!("LAN component cleanup incomplete");
                }
                Config::set_option(OPT_USER.into(), String::new());
            }
            "stop" => send(&Request::Stop)?,
            _ => bail!("invalid LAN component operation"),
        }
        Ok(())
    }

    fn join(value: &str) -> ResultType<()> {
        let mut auth: Auth = serde_json::from_str(value)?;
        auth.validate()?;
        let last = Config::get_option(OPT_USER);
        if !last.is_empty() && last != auth.user {
            send(&Request::Stop)?;
            auth.force = true;
        }
        if Config::get_option(OPT_LAN) != "Y" {
            bail!("LAN off");
        }
        let account = crate::zhidie_jobs::account_key();
        let req = Request::Join(auth);
        send(&req)?;
        if let Request::Join(auth) = req {
            Config::set_option(OPT_USER.into(), auth.user);
            LocalConfig::set_option("zhidie-lan-account".into(), account);
        }
        Ok(())
    }

    // mainSetOption is asynchronous but has no return payload. Keep failures local to the
    // requesting process. Neither the privileged commands nor join secrets enter shared IPC.
    static RESULT: Mutex<&str> = Mutex::new("");
    static JOIN_RESULT: Mutex<&str> = Mutex::new("");

    pub(crate) fn handle_option(key: &str, value: &str) -> bool {
        if !matches!(key, OPT_AUTH | OPT_LAN | OPT_SIGNED_OUT | "zhidie-lan-component")
            || !crate::platform::macos::zhidie_update::is_client()
        {
            return false;
        }
        if matches!(key, OPT_LAN | OPT_SIGNED_OUT) {
            // SSH jobs read this process's Config, even if a different process owns main IPC.
            Config::set_option(key.to_owned(), value.to_owned());
            return false;
        }
        let result = if key == OPT_AUTH {
            Config::set_option(OPT_AUTH.into(), String::new());
            if value.is_empty() {
                return true;
            }
            join(value)
        } else {
            component(value)
        };
        // A cancelled join can finish while the UI is waiting for the stop acknowledgement.
        let slot = if key == OPT_AUTH { &JOIN_RESULT } else { &RESULT };
        *slot.lock().unwrap() = match result {
            Ok(()) => "",
            Err(e) if e.to_string() == "cancelled" => "cancelled",
            Err(_) => "failed",
        };
        true
    }

    pub(crate) fn client_option(key: &str) -> Option<String> {
        if !key.starts_with("zhidie-lan-") || !crate::platform::macos::zhidie_update::is_client() {
            return None;
        }
        match key {
            "zhidie-lan-account-changed" => Some(
                if LocalConfig::get_option("zhidie-lan-account") != crate::zhidie_jobs::account_key() {
                    "Y"
                } else {
                    ""
                }
                .to_owned(),
            ),
            "zhidie-lan-result" => Some(RESULT.lock().unwrap().to_string()),
            "zhidie-lan-join-result" => Some(JOIN_RESULT.lock().unwrap().to_string()),
            "zhidie-lan-component" => Some(if installed() { "Y" } else { "" }.to_owned()),
            "zhidie-lan-present" => Some(if component_present() { "Y" } else { "" }.to_owned()),
            OPT_STATUS => {
                let status = match read_status() {
                    Ok(s) => s,
                    Err(_) if Config::get_option(OPT_LAN) == "Y" => json!({"state":"Unavailable"}).to_string(),
                    Err(_) => String::new(),
                };
                if Config::get_option(OPT_STATUS) != status {
                    Config::set_option(OPT_STATUS.into(), status.clone());
                }
                Some(status)
            }
            _ => None,
        }
    }

    fn read_status() -> ResultType<String> {
        if console_uid()? != unsafe { libc::getuid() } {
            return Ok(json!({"state":"NotConsoleUser"}).to_string());
        }
        trusted_dir(&LAN.support())?;
        send(&Request::Ping)?;
        let path = LAN.support().join("lan.json");
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            bail!("unsafe LAN status");
        }
        Ok(fs::read_to_string(path)?)
    }

    fn trusted_dir(path: &Path) -> ResultType<()> {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir()
            || meta.uid() != 0
            || meta.mode() & 0o022 != 0
            || (path.starts_with(LAN.support()) && meta.gid() != 0)
        {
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
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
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
        let end = buffer
            .iter()
            .position(|b| *b == 0)
            .ok_or_else(|| anyhow!("invalid LAN process path"))?;
        Ok(Some(
            Path::new(std::ffi::OsStr::from_bytes(&buffer[..end])).to_owned(),
        ))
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
            if actual != expected {
                log::trace!("zhidie lan: discarding stale pid file for a different executable");
                return remove_file(pid_file);
            }
            signal(pid, libc::SIGTERM)?;
            // A previous child can be a zombie until launchd reaps it. SIGKILL is harmless
            // there; recheck the executable before escalation so a reused PID is not killed.
            thread::sleep(Duration::from_millis(500));
            if let Some(actual) = process_path(pid)? {
                if actual == expected {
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

    struct Refresh {
        child: OwnedChild,
    }

    impl Drop for Refresh {
        fn drop(&mut self) {
            let child = &mut self.child.0;
            if let Err(e) = (|| -> ResultType<()> {
                if child.try_wait()?.is_some() {
                    return Ok(());
                }
                let pid = child.id() as i32;
                signal(pid, libc::SIGTERM)?;
                let deadline = Instant::now() + TICK;
                while child.try_wait()?.is_none() {
                    if Instant::now() >= deadline {
                        // Include any foreground tool delaying the shell's EXIT trap.
                        signal(-pid, libc::SIGKILL)?;
                        break;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                Ok(())
            })() {
                log::trace!("LAN refresh cleanup: {e}");
            }
        }
    }

    struct Job {
        uid: u32,
        request: Request,
        stream: UnixStream,
    }

    fn accept(stream: UnixStream, tx: &mpsc::SyncSender<Job>) -> ResultType<()> {
        let deadline = Instant::now() + Duration::from_millis(100);
        let uid = peer_uid(&stream)?;
        if uid != 0 && uid != console_uid()? {
            bail!("not the console user");
        }
        let request = read_request(&stream, deadline)?;
        // A root self-ping proves the listener is serving requests before committing an install.
        if matches!(request, Request::Ping) && (uid == 0 || uid == console_uid()?) {
            return Ok(write_until(&stream, &[1], deadline)?);
        }
        if uid == 0 || uid != console_uid()? {
            bail!("not the console user");
        }
        match &request {
            Request::Refresh => {
                REFRESH.store(true, Ordering::Release);
                return Ok(write_until(&stream, &[1], deadline)?);
            }
            Request::Join(auth) => auth.validate()?,
            Request::Stop => {}
            Request::Ping => bail!("console changed"),
        }
        tx.try_send(Job { uid, request, stream })
            .map_err(|_| anyhow!("LAN busy"))
    }

    fn listen(listener: UnixListener, tx: mpsc::SyncSender<Job>) -> io::Result<()> {
        // Bound concurrent readers. Ping is answered here without queueing behind a join.
        for _ in 0..4 {
            let listener = listener.try_clone()?;
            let tx = tx.clone();
            thread::Builder::new().name("lan-control".into()).spawn(move || {
                for stream in listener.incoming() {
                    match stream {
                        Ok(stream) => {
                            if accept(stream, &tx).is_err() {
                                log::trace!("rejected LAN request");
                            }
                        }
                        Err(e) => {
                            log::trace!("LAN listener stopped: {e}");
                            break;
                        }
                    }
                }
            })?;
        }
        Ok(())
    }

    #[derive(Deserialize, Serialize)]
    struct Owner {
        uid: u32,
        user: String,
    }

    struct Supervisor {
        daemon: Option<OwnedChild>,
        owner: Option<Owner>,
        jobs: mpsc::Receiver<Job>,
        pending: Option<Job>,
        last_running: Option<Instant>,
    }

    impl Supervisor {
        fn command(&self, name: &str) -> ResultType<Command> {
            let path = LAN.helper(name);
            for dir in path.ancestors().skip(1).take(3) {
                trusted_dir(dir)?;
            }
            let meta = fs::symlink_metadata(&path)?;
            if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                bail!("unsafe LAN helper");
            }
            let mut cmd = Command::new(path);
            cmd.env_clear()
                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                .env("TS_NO_LOGS_NO_SUPPORT", "true")
                .env("TS_LOGS_DIR", LAN.state().join("data"))
                .env("TS_DEBUG_ALWAYS_USE_DERP", "true")
                .current_dir(LAN.state())
                .arg(format!(
                    "--socket={}",
                    LAN.state().join("tailscaled.sock").display()
                ))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            Ok(cmd)
        }

        fn cli(&mut self, args: &[String]) -> ResultType<String> {
            let child = OwnedChild(self.command(LAN.cli)?.args(args).stdout(Stdio::piped()).spawn()?);
            self.wait_cli(child, &args[0])
        }

        fn wait_cli(&mut self, mut child: OwnedChild, action: &str) -> ResultType<String> {
            let mut stdout = child
                .0
                .stdout
                .take()
                .ok_or_else(|| anyhow!("missing CLI stdout"))?;
            let (tx, rx) = mpsc::channel();
            thread::Builder::new().spawn(move || {
                let mut output = String::new();
                let result = stdout.read_to_string(&mut output).map(|_| output);
                if tx.send(result).is_err() {
                    log::trace!("LAN CLI cancelled");
                }
            })?;
            let limit = if action == "up" { 90 } else { 15 };
            let deadline = Instant::now() + Duration::from_secs(limit);
            loop {
                if TERMINATING.load(Ordering::Acquire) {
                    bail!("LAN service stopping");
                }
                if action != "logout" && self.pending.is_none() {
                    self.pending = self.jobs.try_recv().ok();
                    if self.pending.is_some() {
                        bail!("LAN request superseded");
                    }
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

        fn publish(&self, mut status: Value) -> ResultType<()> {
            // Check for both the standalone CLI daemon and the GUI / App Store builds.
            if let Ok(ps) = Command::new("/bin/ps").args(["-axo", "comm="]).output() {
                status["conflict"] = Value::Bool(String::from_utf8_lossy(&ps.stdout).lines().any(|line| {
                    let name = line.trim().rsplit('/').next().unwrap_or_default();
                    matches!(name, "Tailscale" | "tailscaled" | "IPNExtension")
                        || name.starts_with("io.tailscale.")
                }));
            }
            let path = LAN.support().join("lan.json");
            let value = status.to_string();
            if read_optional(&path)? != value {
                atomic_write(&path, value.as_bytes(), 0o644)?;
            }
            Ok(())
        }

        fn state(&self, state: &str) -> ResultType<()> {
            self.publish(json!({"state":state, "ip":"", "peers":[], "msg":""}))
        }

        fn start(&mut self) -> ResultType<()> {
            let log_path = LAN.state().join("tailscaled.log");
            if let Some(child) = self.daemon.as_mut() {
                if child.0.try_wait()?.is_none() {
                    if fs::metadata(&log_path)?.len() > 5 * 1024 * 1024 {
                        OpenOptions::new().write(true).open(log_path)?.set_len(0)?;
                    }
                    return Ok(());
                }
            }
            self.last_running = None;
            self.state("Starting")?;
            let data = LAN.state().join("data");
            ensure_dir(&data, 0o700)?;
            remove_file(&log_path)?;
            let log = OpenOptions::new()
                .append(true)
                .create_new(true)
                .mode(0o600)
                .open(log_path)?;
            let child = OwnedChild(
                self.command(LAN.daemon)?
                    .arg(format!("--statedir={}", data.display()))
                    .args(["--tun=utun", "--port=0", "--no-logs-no-support"])
                    .stdout(log.try_clone()?)
                    .stderr(log)
                    .spawn()?,
            );
            atomic_write(
                &LAN.state().join("tailscaled.pid"),
                child.0.id().to_string().as_bytes(),
                0o600,
            )?;
            self.daemon = Some(child);
            Ok(())
        }

        fn stop(&mut self) -> ResultType<()> {
            self.owner = None;
            self.last_running = None;
            remove_file(&LAN.state().join("owner"))?;
            if self.daemon.is_some() {
                if let Err(e) = self.cli(&["logout".into()]) {
                    log::trace!("LAN logout failed, discarding local node: {e}");
                }
                if let Some(mut child) = self.daemon.take() {
                    if child.0.try_wait()?.is_none() {
                        child.0.kill()?;
                    }
                    child.0.wait()?;
                }
            }
            remove_file(&LAN.state().join("tailscaled.pid"))?;
            // Never reuse a logged-in node after a failed logout. Claims live outside data.
            let data = LAN.state().join("data");
            if data.try_exists()? {
                fs::remove_dir_all(data)?;
            }
            self.state("Stopped")
        }

        fn status(&mut self) -> ResultType<Value> {
            let raw = self.cli(&["status".into(), "--json".into()])?;
            parse_status(&raw)
        }

        fn wait_status(&mut self) -> ResultType<Value> {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                match self.status() {
                    Err(_) if self.pending.is_none()
                        && !TERMINATING.load(Ordering::Acquire)
                        && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(250))
                    }
                    result => return result,
                }
            }
        }

        fn check_trial(&mut self) -> ResultType<()> {
            let uid = console_uid()?;
            let restore = self.owner.as_ref().is_some_and(|o| o.uid == uid && user_enabled(uid));
            if restore {
                self.start()?;
            } else {
                // Probe locally without reviving a disabled or inactive user's saved node.
                self.daemon = Some(OwnedChild(
                    self.command(LAN.daemon)?
                        .args(["--state=mem:", "--tun=utun", "--port=0", "--no-logs-no-support"])
                        .spawn()?,
                ));
            }
            self.wait_status()?;
            if let Some(child) = self.daemon.as_mut() {
                if child.0.try_wait()?.is_some() {
                    bail!("LAN helper exited during trial");
                }
            }
            if !restore {
                self.daemon = None;
            }
            Ok(())
        }

        fn login(&mut self, uid: u32, auth: Auth) -> ResultType<()> {
            let dir = LAN.state();
            if self
                .owner
                .as_ref()
                .is_some_and(|o| o.uid != uid || o.user != auth.user)
            {
                self.stop()?;
            }
            if !user_enabled(uid) {
                bail!("LAN off");
            }
            self.start()?;
            self.state("Starting")?;
            let status = self.wait_status()?;
            let key = dir.join("join.key");
            let args = auth.login_args(
                &key,
                status["BackendState"].as_str().unwrap_or_default(),
                self.owner.as_ref().map_or("", |o| o.user.as_str()),
            );
            if uid != console_uid()? || !user_enabled(uid) {
                bail!("console or LAN switch changed");
            }
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&key)?;
            let result = (|| -> ResultType<_> {
                file.write_all(auth.authkey.as_bytes())?;
                drop(file);
                let mut cmd = self.command(LAN.cli)?;
                cmd.args(&args).stdout(Stdio::piped());
                let child = auth.start_up(&dir, || cmd.spawn().map(OwnedChild))?;
                self.wait_cli(child, "up")
            })();
            remove_file(&key)?;
            result?;
            if uid != console_uid()? || !user_enabled(uid) {
                bail!("console or LAN switch changed");
            }
            let owner = Owner { uid, user: auth.user };
            atomic_write(&dir.join("owner"), &serde_json::to_vec(&owner)?, 0o600)?;
            self.owner = Some(owner);
            self.last_running = None;
            Ok(())
        }

        fn tick(&mut self) -> ResultType<()> {
            let Some(owner) = &self.owner else { return Ok(()) };
            let uid = console_uid()?;
            if uid != owner.uid {
                if uid == 0 && self.daemon.is_none() {
                    return Ok(());
                }
                return self.stop();
            }
            if !user_enabled(uid) {
                return self.stop();
            }
            self.start()?;
            if self
                .last_running
                .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
            {
                return Ok(());
            }
            let status = self.status()?;
            self.last_running = (status["BackendState"] == "Running").then(Instant::now);
            self.publish(summarize(&status))
        }

        fn run(&mut self) -> ResultType<()> {
            let mut next_refresh = Instant::now();
            let mut refresh: Option<Refresh> = None;
            loop {
                if TERMINATING.load(Ordering::Acquire) {
                    return Ok(());
                }
                if let Some(task) = &mut refresh {
                    if let Some(status) = task.child.0.try_wait()? {
                        if status.code() == Some(10) {
                            // Drop the old daemon before launchd reopens the exchanged bundle.
                            return Ok(());
                        }
                        if !status.success() {
                            log::trace!("LAN refresh deferred: {status}");
                        }
                        refresh = None;
                    }
                }
                if refresh.is_none()
                    && (REFRESH.swap(false, Ordering::AcqRel) || Instant::now() >= next_refresh)
                {
                    next_refresh = Instant::now() + REFRESH_INTERVAL;
                    match Command::new("/bin/sh")
                        .env_clear()
                        .process_group(0)
                        .args(["-c", &component_script("refresh")])
                        .spawn()
                    {
                        Ok(child) => refresh = Some(Refresh { child: OwnedChild(child) }),
                        Err(e) => log::trace!("LAN refresh failed: {e}"),
                    }
                }
                let job = match self.pending.take() {
                    Some(job) => job,
                    None => match self.jobs.recv_timeout(TICK) {
                        Ok(job) => job,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Err(e) = self.tick() {
                                log::trace!("LAN poll: {e}");
                                self.state("Error")?;
                            }
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    },
                };
                if job.uid != console_uid()? {
                    continue;
                }
                let stream = job.stream;
                let joining = matches!(job.request, Request::Join(_));
                let result = match job.request {
                    Request::Stop => self.stop(),
                    Request::Join(auth) => self.login(job.uid, auth),
                    Request::Ping | Request::Refresh => continue,
                };
                if result.is_err() {
                    // The negative ACK reports the failure. Stopped lets the client retry after backoff.
                    self.stop()?;
                    if !joining {
                        self.state("Error")?;
                    }
                }
                if write_until(&stream, &[u8::from(result.is_ok())], Instant::now() + TICK).is_err() {
                    log::trace!("LAN client disconnected");
                }
                if self.pending.is_none() && self.owner.is_some() {
                    self.last_running = None;
                    if let Err(e) = self.tick() {
                        log::trace!("LAN initial status: {e}");
                    }
                }
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn zhidie_mac_lan_peer_identity_and_file_mode() -> ResultType<()> {
        let path = Path::new("/tmp").join(format!("zhidie-{}", uuid::Uuid::new_v4()));
        let listener = UnixListener::bind(&path)?;
        let user = UnixStream::connect(&path)?;
        let (service, _) = listener.accept()?;
        fs::remove_file(&path)?;
        let uid = unsafe { libc::geteuid() };
        assert_eq!(peer_uid(&user)?, uid);
        assert_eq!(peer_uid(&service)?, uid);
        atomic_write(&path, b"test", 0o600)?;
        let mode = fs::symlink_metadata(&path)?.mode() & 0o777;
        fs::remove_file(&path)?;
        assert_eq!(mode, 0o600);
        Ok(())
    }

    #[cfg(test)]
    #[test]
    fn zhidie_mac_lan_swap_preserves_the_previous_bundle() -> ResultType<()> {
        let dir = std::env::temp_dir().join(format!("zhidie-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir)?;
        let live = dir.join("live.app");
        let previous = dir.join("previous.app");
        for (app, build) in [(&live, "1"), (&previous, "2")] {
            fs::create_dir(app)?;
            fs::write(app.join("build"), build)?;
        }
        exchange(&live, &previous)?;
        assert_eq!(fs::read(live.join("build"))?, b"2");
        assert_eq!(fs::read(previous.join("build"))?, b"1");
        exchange(&live, &previous)?;
        assert_eq!(fs::read(live.join("build"))?, b"1");
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[cfg(test)]
    #[test]
    fn zhidie_mac_lan_rejects_oversized_and_incomplete_requests() -> ResultType<()> {
        let (mut user, service) = UnixStream::pair()?;
        let writer = thread::spawn(move || user.write_all(&[b' '; MAX_REQUEST + 1]));
        assert!(read_request(&service, Instant::now() + TICK).is_err());
        writer.join().unwrap()?;
        let (mut user, service) = UnixStream::pair()?;
        user.write_all(b"\"Ping\"")?;
        assert!(read_request(&service, Instant::now() + Duration::from_millis(50)).is_err());
        Ok(())
    }

    /// The switch is on and the account that owns the node has not signed out since.
    fn may_run(config: &hbb_common::toml::Value) -> bool {
        let on = |key| {
            config.get("options").and_then(|v| v.get(key)).and_then(|v| v.as_str()) == Some("Y")
        };
        on(OPT_LAN) && !on(OPT_SIGNED_OUT)
    }

    #[test]
    fn zhidie_mac_lan_signed_out_account_is_never_resumed() {
        for (options, expected) in [
            ("zhidie-lan = 'Y'", true),
            ("zhidie-lan = 'Y'\nzhidie-lan-signed-out = ''", true),
            ("zhidie-lan = 'Y'\nzhidie-lan-signed-out = 'Y'", false),
            ("zhidie-lan = ''", false),
            ("", false),
        ] {
            let config = hbb_common::toml::from_str(&format!("[options]\n{options}")).unwrap();
            assert_eq!(may_run(&config), expected, "{options}");
        }
    }

    // launchd's Config is root's. Read only the console user's switch, never import their config.
    fn user_enabled(uid: u32) -> bool {
        use std::{ffi::CStr, os::unix::ffi::OsStrExt};
        let read = || -> ResultType<bool> {
            let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
            let mut buf = [0u8; 16384];
            let mut found = std::ptr::null_mut();
            let rc = unsafe {
                libc::getpwuid_r(uid, pwd.as_mut_ptr(), buf.as_mut_ptr().cast(), buf.len(), &mut found)
            };
            if rc != 0 || found.is_null() || unsafe { (*found).pw_dir.is_null() } {
                bail!("missing LAN owner");
            }
            let home = unsafe { CStr::from_ptr((*found).pw_dir) };
            let path = Path::new(std::ffi::OsStr::from_bytes(home.to_bytes()))
                .join("Library/Preferences/com.carriez.ZhidieDesk/ZhidieDesk2.toml");
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)?;
            let meta = file.metadata()?;
            if !meta.is_file() || meta.uid() != uid || meta.len() > 1024 * 1024 {
                bail!("invalid LAN owner settings");
            }
            let mut data = String::new();
            file.take(1024 * 1024).read_to_string(&mut data)?;
            let config: hbb_common::toml::Value = hbb_common::toml::from_str(&data)?;
            Ok(may_run(&config))
        };
        read().unwrap_or_else(|_| {
            log::trace!("LAN user settings unavailable");
            false
        })
    }

    fn exchange(live: &Path, staged: &Path) -> io::Result<()> {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        extern "C" {
            fn renamex_np(from: *const libc::c_char, to: *const libc::c_char, flags: u32) -> libc::c_int;
        }
        const RENAME_SWAP: u32 = 2;
        let from = CString::new(live.as_os_str().as_bytes())?;
        let to = CString::new(staged.as_os_str().as_bytes())?;
        if unsafe { renamex_np(from.as_ptr(), to.as_ptr(), RENAME_SWAP) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn check_service() -> ResultType<()> {
        let exe = fs::canonicalize(std::env::current_exe()?)?;
        let contents = exe.ancestors().nth(2).ok_or_else(|| anyhow!("missing LAN bundle"))?;
        for helper in [LAN.cli, LAN.daemon] {
            let meta = fs::symlink_metadata(contents.join("Helpers").join(helper))?;
            if !meta.is_file() || meta.mode() & 0o100 == 0 {
                bail!("missing LAN helper");
            }
        }
        Ok(())
    }

    pub(crate) fn service_command() -> Option<ResultType<()>> {
        let mut args = std::env::args_os().skip(1);
        match args.next()?.to_str()? {
            "--lan-service-check" => Some(check_service()),
            "--lan-service-swap" => Some(swap_bundle(args.next().map(PathBuf::from))),
            "--lan-service" => Some(run_service()),
            _ => None,
        }
    }

    fn swap_bundle(staged: Option<PathBuf>) -> ResultType<()> {
        let staged = staged.ok_or_else(|| anyhow!("missing LAN bundle"))?;
        let live = LAN.service().join(format!("{}.app", LAN.app));
        if unsafe { libc::geteuid() } != 0
            || !staged.starts_with(LAN.service())
            || staged != fs::canonicalize(&staged)?
            || staged == live
        {
            bail!("invalid LAN exchange");
        }
        for dir in staged.ancestors().take_while(|p| p.starts_with(LAN.support())) {
            trusted_dir(dir)?;
        }
        trusted_dir(&live)?;
        exchange(&live, &staged)?;
        Ok(())
    }

    fn run_service() -> ResultType<()> {
        if unsafe { libc::geteuid() } != 0
            || fs::canonicalize(std::env::current_exe()?)? != LAN.contents().join("MacOS").join(LAN.app)
        {
            bail!("invalid LAN service invocation");
        }
        unsafe { libc::umask(0o077) };
        for dir in LAN.contents().ancestors() {
            trusted_dir(dir)?;
        }
        ensure_dir(&LAN.state(), 0o700)?;
        stop_previous(&LAN.state().join("tailscaled.pid"), &LAN.helper(LAN.daemon))?;
        remove_file(&LAN.state().join("join.key"))?;
        let saved = read_optional(&LAN.state().join("owner"))?;
        let owner = if saved.is_empty() {
            None
        } else {
            Some(serde_json::from_str(&saved)?)
        };
        let (tx, jobs) = mpsc::sync_channel(1);
        let mut supervisor = Supervisor {
            owner,
            jobs,
            pending: None,
            daemon: None,
            last_running: None,
        };
        if supervisor.owner.is_none() {
            supervisor.stop()?;
        } else {
            supervisor.state("Starting")?;
        }
        let trial = LAN.service().join("trial");
        if trial.try_exists()? {
            supervisor.check_trial()?;
        }
        let control = LAN.control();
        remove_file(&control)?;
        let listener = UnixListener::bind(&control)?;
        fs::set_permissions(control, fs::Permissions::from_mode(0o666))?;
        listen(listener, tx)?;
        send(&Request::Ping)?;
        if unsafe { libc::signal(libc::SIGTERM, terminate as *const () as libc::sighandler_t) }
            == libc::SIG_ERR
        {
            return Err(io::Error::last_os_error().into());
        }
        atomic_write(&LAN.service().join("ready"), std::process::id().to_string().as_bytes(), 0o600)?;
        remove_file(&trial)?;
        supervisor.run()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth() -> Auth {
        Auth {
            login_server: "https://hs.fancr.top".into(),
            authkey: "ab".repeat(24),
            hostname: "mac".into(),
            user: "customer".into(),
            force: false,
        }
    }

    #[test]
    fn zhidie_mac_lan_login_is_limited_to_platform_https() {
        let mut a = auth();
        assert!(a.validate().is_ok());
        for server in [
            "http://hs.fancr.top",
            "https://other.fancr.top",
            "https://hs.fancr.top:443",
            "https://hs.fancr.top:8443",
            "https://hs.fancr.top/",
            "https://hs.fancr.top/path",
            "https://hs.fancr.top#fragment",
            "https://notfancr.top",
            "https://fancr.top.invalid",
            "https://hs.fancr.top@evil.test",
            "https://evil.test@hs.fancr.top",
            "https://evil.test\\@hs.fancr.top",
            "https://hs.fancr.top?redirect=foo",
        ] {
            a.login_server = server.to_owned();
            assert!(a.validate().is_err(), "{server}");
        }
    }

    #[test]
    fn zhidie_mac_lan_trial_requires_local_status_but_not_connectivity() {
        for raw in ["", "{}", r#"{"BackendState":true}"#, r#"{"BackendState":"Error"}"#] {
            assert!(parse_status(raw).is_err());
        }
        for state in ["Starting", "NeedsLogin", "Stopped", "NeedsMachineAuth", "Running"] {
            assert!(parse_status(&json!({"BackendState":state}).to_string()).is_ok());
        }
    }

    #[test]
    fn zhidie_mac_lan_rejects_malformed_keys_and_limits_started_joins() -> io::Result<()> {
        let mut a = auth();
        for key in ["one-shot", "hskey-auth-invalid", &"z".repeat(48)] {
            a.authkey = key.into();
            assert!(a.validate().is_err());
        }
        a.authkey = format!("hskey-auth-{}-{}", "a_-b".repeat(3), "c".repeat(64));
        assert!(a.validate().is_ok());
        let dir = std::env::temp_dir().join(format!("zhidie-lan-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir)?;
        for n in 0..5 {
            a.authkey = format!("{n:048x}");
            a.start_up(&dir, || Ok(()))?;
        }
        assert!(auth().start_up::<()>(&dir, || panic!("rate limited")).is_err());
        fs::remove_dir_all(dir)
    }

    #[test]
    fn zhidie_mac_lan_keys_are_not_exposed_or_reused_on_account_switch() {
        let mut a = auth();
        let dir = std::env::temp_dir().join(format!("zhidie-lan-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let args = a.login_args(Path::new("join.key"), "NeedsLogin", "previous");
        assert!(args.iter().any(|v| v == "--force-reauth"));
        assert!(args.iter().any(|v| v == "--auth-key=file:join.key"));
        assert!(!args.iter().any(|v| v.contains(&a.authkey) || v == "--unattended"));
        assert!(a.start_up::<()>(&dir, || Err(io::ErrorKind::NotFound.into())).is_err());
        a.start_up(&dir, || Ok(())).unwrap();
        a.force = true;
        a.user = "other".into();
        assert_eq!(a.start_up(&dir, || Ok(())).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn zhidie_mac_lan_full_claim_directory_accepts_a_key_after_expiry() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("zhidie-lan-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir)?;
        let earlier = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for n in 0..Auth::MAX_CLAIMS {
            fs::File::create(dir.join(format!("auth-{n}")))?.set_modified(earlier)?;
        }
        assert!(auth().start_up(&dir, || Ok(())).is_err());
        fs::File::open(dir.join("auth-0"))?.set_modified(std::time::SystemTime::UNIX_EPOCH)?;
        auth().start_up(&dir, || Ok(()))?;
        fs::remove_dir_all(dir)
    }

    #[test]
    fn zhidie_mac_lan_only_publishes_device_fields() {
        let status = json!({
            "BackendState":"Running", "AuthURL":"sensitive", "Health":["sensitive"],
            "Self":{"TailscaleIPs":["::1","100.80.0.1"]},
            "Peer":{
                "1":{"HostName":"zd-42","Online":true,"TailscaleIPs":["100.80.0.2"],"PublicKey":"private"},
                "2":{"HostName":"server","Online":false,"TailscaleIPs":["100.80.0.3"]}
            }
        });
        assert_eq!(
            summarize(&status),
            json!({"state":"Running","ip":"100.80.0.1","msg":"","peers":[
                {"name":"server","ip":"100.80.0.3","online":false},
                {"name":"zd-42","ip":"100.80.0.2","online":true}
            ]})
        );
    }
}
