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
    fn validate(&self) -> ResultType<()> {
        // Require an unambiguous HTTPS origin for both the Rust and Go URL parsers.
        let server = url::Url::parse(&self.login_server)?;
        if server.scheme() != "https"
            || !server
                .domain()
                .is_some_and(|host| host.ends_with(".fancr.top") && host.split('.').all(|s| !s.is_empty()))
            || self.login_server.trim_end_matches('/') != server.origin().ascii_serialization()
            || self.authkey.trim().is_empty()
            || self.authkey.trim() != self.authkey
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

    fn claim(&self, dir: &Path) -> io::Result<()> {
        // Persist before up. A failed command may already have consumed the key.
        let hash = format!("{:x}", Sha256::digest(self.authkey.as_bytes()));
        let mut opts = OpenOptions::new();
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.write(true)
            .create_new(true)
            .open(dir.join(format!("auth-{hash}")))?
            .sync_all()?;
        #[cfg(target_os = "macos")]
        fs::File::open(dir)?.sync_all()?;
        Ok(())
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
pub(crate) use native::{client_option, handle_option, installed, run_service};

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
        },
        path::PathBuf,
        process::{Child, Command, Stdio},
        sync::{mpsc, Mutex},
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
        fn contents(&self) -> PathBuf {
            Path::new("/Applications").join(format!("{}.app/Contents", self.app))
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
        fn sockets(&self) -> PathBuf {
            Path::new("/var/run").join(format!("{}-lan", self.app))
        }
        fn control(&self) -> PathBuf {
            Path::new("/var/run").join(format!("{}.sock", self.label))
        }
        fn plist(&self) -> PathBuf {
            Path::new("/Library/LaunchDaemons").join(format!("{}.plist", self.label))
        }
    }

    const OPT_LAN: &str = "zhidie-lan";
    const OPT_STATUS: &str = "zhidie-lan-status";
    const OPT_AUTH: &str = "zhidie-lan-auth";
    const OPT_USER: &str = "zhidie-lan-user";
    const TICK: Duration = Duration::from_secs(3);
    const MAX_REQUEST: u64 = 16384;

    #[derive(Serialize, Deserialize)]
    enum Request {
        Join(Auth),
        Stop,
        Ping,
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

    pub(crate) fn installed() -> ResultType<bool> {
        Ok(LAN.plist().try_exists()?)
    }

    fn send(request: &Request) -> ResultType<()> {
        let mut stream = UnixStream::connect(LAN.control())?;
        if peer_uid(&stream)? != 0 {
            bail!("invalid LAN service owner");
        }
        stream.set_write_timeout(Some(TICK))?;
        stream.set_read_timeout(Some(Duration::from_secs(135)))?;
        stream.write_all(&serde_json::to_vec(request)?)?;
        stream.shutdown(Shutdown::Write)?;
        let mut ack = [0];
        stream.read_exact(&mut ack)?;
        if ack != [1] {
            bail!("LAN request failed");
        }
        Ok(())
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
            .arg(format!(
                "action={action}\napp={}\nlabel={}\ncli={}\ndaemon={}\n{}",
                LAN.app,
                LAN.label,
                LAN.cli,
                LAN.daemon,
                include_str!("../res/zhidie/mac/lan_component.sh")
            ))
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
                if installed()? && send(&Request::Ping).is_ok() {
                    return Ok(());
                }
                administer(action)?;
                for _ in 0..40 {
                    if send(&Request::Ping).is_ok() {
                        return Ok(());
                    }
                    thread::sleep(Duration::from_millis(250));
                }
                bail!("LAN component not ready");
            }
            "uninstall" => {
                administer(action)?;
                Config::set_option(OPT_USER.into(), String::new());
            }
            "stop" => {
                if installed()? {
                    send(&Request::Stop)?;
                }
            }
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

    pub(crate) fn handle_option(key: &str, value: &str) -> bool {
        if !matches!(key, OPT_AUTH | OPT_LAN | "zhidie-lan-component")
            || !crate::platform::macos::zhidie_update::is_client()
        {
            return false;
        }
        if key == OPT_LAN {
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
        *RESULT.lock().unwrap() = match result {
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
            "zhidie-lan-component" => Some(if LAN.plist().exists() { "Y" } else { "" }.to_owned()),
            OPT_STATUS => {
                let status = match read_status() {
                    Ok(s) => s,
                    Err(_) if Config::get_option(OPT_LAN) == "Y" => json!({"state":"Error"}).to_string(),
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
        let path = LAN.support().join("lan.json");
        trusted_dir(&LAN.support())?;
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            bail!("unsafe LAN status");
        }
        Ok(fs::read_to_string(path)?)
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

    struct Job {
        uid: u32,
        request: Request,
        stream: UnixStream,
    }

    fn accept(mut stream: UnixStream, tx: &mpsc::SyncSender<Job>) -> ResultType<()> {
        let uid = peer_uid(&stream)?;
        if uid == 0 || uid != console_uid()? {
            bail!("not the console user");
        }
        stream.set_read_timeout(Some(TICK))?;
        stream.set_write_timeout(Some(TICK))?;
        let mut data = Vec::new();
        (&mut stream).take(MAX_REQUEST + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX_REQUEST || uid != console_uid()? {
            bail!("invalid LAN request");
        }
        let request = serde_json::from_slice(&data)?;
        match &request {
            Request::Ping => return Ok(stream.write_all(&[1])?),
            Request::Join(auth) => auth.validate()?,
            Request::Stop => {}
        }
        tx.try_send(Job { uid, request, stream })
            .map_err(|_| anyhow!("LAN busy"))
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
                    LAN.sockets().join("tailscaled.sock").display()
                ))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            Ok(cmd)
        }

        fn cli(&mut self, args: &[String]) -> ResultType<String> {
            let mut child = OwnedChild(self.command(LAN.cli)?.args(args).stdout(Stdio::piped()).spawn()?);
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
            let limit = if args[0] == "up" { 90 } else { 15 };
            let deadline = Instant::now() + Duration::from_secs(limit);
            loop {
                if args[0] != "logout" && self.pending.is_none() {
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
                self.daemon = None;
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
            Ok(serde_json::from_str(&raw)?)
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
            self.start()?;
            self.state("Starting")?;
            let deadline = Instant::now() + Duration::from_secs(15);
            let status = loop {
                match self.status() {
                    Ok(s) => break s,
                    Err(_) if self.pending.is_none() && Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(250))
                    }
                    Err(e) => return Err(e),
                }
            };
            let key = dir.join("join.key");
            let args = auth.login_args(
                &key,
                status["BackendState"].as_str().unwrap_or_default(),
                self.owner.as_ref().map_or("", |o| o.user.as_str()),
            );
            if uid != console_uid()? {
                bail!("console changed");
            }
            auth.claim(&dir)?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&key)?;
            let result = file
                .write_all(auth.authkey.as_bytes())
                .map_err(Into::into)
                .and_then(|()| self.cli(&args));
            remove_file(&key)?;
            result?;
            if uid != console_uid()? {
                bail!("console changed");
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
            loop {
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
                let mut stream = job.stream;
                let result = match job.request {
                    Request::Stop => self.stop(),
                    Request::Join(auth) => self.login(job.uid, auth),
                    Request::Ping => continue,
                };
                if result.is_err() {
                    self.stop()?;
                    self.state("Error")?;
                }
                if stream.write_all(&[u8::from(result.is_ok())]).is_err() {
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

    pub(crate) fn run_service() -> ResultType<()> {
        if unsafe { libc::geteuid() } != 0
            || fs::canonicalize(std::env::current_exe()?)? != LAN.contents().join("MacOS").join(LAN.app)
        {
            bail!("invalid LAN service invocation");
        }
        unsafe { libc::umask(0o077) };
        for dir in [
            "/Library",
            "/Library/Application Support",
            "/private",
            "/private/var",
            "/private/var/run",
        ] {
            trusted_dir(Path::new(dir))?;
        }
        ensure_dir(&LAN.support(), 0o755)?;
        ensure_dir(&LAN.state(), 0o700)?;
        ensure_dir(&LAN.sockets(), 0o700)?;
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
        let control = LAN.control();
        remove_file(&control)?;
        let listener = UnixListener::bind(&control)?;
        fs::set_permissions(control, fs::Permissions::from_mode(0o666))?;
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
        supervisor.run()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth() -> Auth {
        Auth {
            login_server: "https://lan.fancr.top".into(),
            authkey: "one-shot".into(),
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
            "http://lan.fancr.top",
            "https://notfancr.top",
            "https://fancr.top.invalid",
            "https://lan.fancr.top@evil.test",
            "https://evil.test@lan.fancr.top",
            "https://evil.test\\@lan.fancr.top",
            "https://lan.fancr.top/?redirect=foo",
        ] {
            a.login_server = server.to_owned();
            assert!(a.validate().is_err(), "{server}");
        }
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
        a.claim(&dir).unwrap();
        a.force = true;
        a.user = "other".into();
        assert_eq!(a.claim(&dir).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        fs::remove_dir_all(dir).unwrap();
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
