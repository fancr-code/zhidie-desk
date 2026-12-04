// 知迭虚拟局域网: a bundled tailscaled (Tailscale, BSD-3-Clause) joined to our own Headscale.
//
// Runs in the server process (SYSTEM) of an installed client; the binaries sit in `lan\` next to
// the executable. The UI and the cloud-PC heartbeat only set options:
//   zhidie-lan         "Y" while the LAN is wanted
//   zhidie-lan-auth    one-shot {login_server, authkey, hostname, user, force} to log in with
//   zhidie-lan-user    user of the last successful login
//   zhidie-lan-status  written here for the UI: {state, ip, msg, peers: [{name, ip, online}]}
// Nothing starts unless the customer turns the LAN on, or the platform assigns a bound cloud PC.

use std::{
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::Duration,
};

use hbb_common::{
    anyhow::anyhow,
    bail,
    config::{self, Config},
    log, ResultType,
};

pub const OPT_LAN: &str = "zhidie-lan";
pub const OPT_AUTH: &str = "zhidie-lan-auth";
pub const OPT_STATUS: &str = "zhidie-lan-status";
const OPT_USER: &str = "zhidie-lan-user";
const TICK: Duration = Duration::from_secs(3);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static DAEMON: Mutex<Option<Child>> = Mutex::new(None);

pub fn start() {
    std::thread::spawn(|| loop {
        if let Err(e) = tick() {
            hbb_common::throttled_log!(Duration::from_secs(600), warn, "zhidie lan: {e}");
        }
        std::thread::sleep(TICK);
    });
}

fn app_name() -> String {
    config::APP_NAME.read().unwrap().clone()
}

fn bin_dir() -> ResultType<PathBuf> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().ok_or_else(|| anyhow!("no exe dir"))?.join("lan");
    if !dir.join("tailscaled.exe").exists() {
        bail!("虚拟局域网组件缺失，请重新安装");
    }
    Ok(dir)
}

fn state_dir() -> PathBuf {
    let root = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".to_owned());
    PathBuf::from(root).join(app_name()).join("lan")
}

fn socket() -> String {
    format!(
        "\\\\.\\pipe\\ProtectedPrefix\\Administrators\\{}\\tailscaled",
        app_name()
    )
}

fn cli(args: &[&str]) -> ResultType<String> {
    let out = Command::new(bin_dir()?.join("tailscale.exe"))
        .arg(format!("--socket={}", socket()))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{}", err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn spawn_daemon() -> ResultType<Child> {
    let dir = bin_dir()?;
    let state = state_dir();
    std::fs::create_dir_all(&state)?;
    let log_file = std::fs::File::create(state.join("tailscaled.log"))?;
    let mut cmd = Command::new(dir.join("tailscaled.exe"));
    cmd.arg(format!("--socket={}", socket()))
        .arg(format!("--statedir={}", state.display()))
        .arg("--tun=ZhidieLAN")
        .arg("--port=0")
        .arg("--no-logs-no-support")
        .env("TS_NO_LOGS_NO_SUPPORT", "true")
        .env("TS_LOGS_DIR", &state)
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(log_file.try_clone()?)
        .stderr(log_file)
        .creation_flags(CREATE_NO_WINDOW);
    if config::is_incoming_only() {
        // A cloud PC reaches customers only through our relay (HK entry -> Singapore); a direct
        // path from mainland China to Singapore is slower and gets throttled.
        cmd.env("TS_DEBUG_ALWAYS_USE_DERP", "true");
    }
    let child = cmd.spawn()?;
    kill_with_this_process(&child);
    log::info!("zhidie lan: tailscaled started (pid {})", child.id());
    Ok(child)
}

/// The daemon must not outlive the server process, or a restart or an uninstall would leave
/// an orphan holding the adapter and the install directory.
fn kill_with_this_process(child: &Child) {
    use std::{os::windows::io::AsRawHandle, sync::OnceLock};
    use winapi::um::{
        jobapi2::{AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject},
        winnt::{
            JobObjectExtendedLimitInformation, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
    };
    static JOB: OnceLock<usize> = OnceLock::new();
    let job = *JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
        if job.is_null() {
            return 0;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &mut info as *mut _ as *mut _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        job as usize
    });
    if job == 0 || unsafe { AssignProcessToJobObject(job as _, child.as_raw_handle() as _) } == 0
    {
        log::warn!("zhidie lan: could not tie tailscaled to the server process");
    }
}

fn tick() -> ResultType<()> {
    let want = Config::get_option(OPT_LAN) == "Y";
    let alive = {
        let mut daemon = DAEMON.lock().unwrap();
        let alive = matches!(daemon.as_mut().map(|c| c.try_wait()), Some(Ok(None)));
        if !want {
            if let Some(mut child) = daemon.take() {
                let _ = child.kill();
                let _ = child.wait();
                log::info!("zhidie lan: stopped");
            }
        } else if !alive {
            *daemon = Some(spawn_daemon().map_err(|e| {
                publish(&status_json("Error", "", &e.to_string(), vec![]));
                e
            })?);
        }
        alive
    };
    if !want {
        // Installs that never used the LAN keep no status at all.
        if !Config::get_option(OPT_STATUS).is_empty() {
            publish(&status_json("Stopped", "", "", vec![]));
        }
        return Ok(());
    }
    if !alive {
        publish(&status_json("Starting", "", "", vec![]));
        return Ok(());
    }
    // The LocalAPI blocks until the adapter exists, and tailscaled retries a failing one for five
    // minutes before it exits and is started again, so read its log before asking it.
    if !Config::get_option(OPT_STATUS).contains(r#""state":"Running""#) {
        match adapter_state() {
            Ok(Adapter::Created) => {}
            Ok(Adapter::Pending) => return Ok(()),
            Ok(Adapter::Failed) => {
                publish(&status_json("Error", "", ADAPTER_FAILED, vec![]));
                return Ok(());
            }
            Err(e) => log::trace!("zhidie lan: cannot read tailscaled.log: {e}"),
        }
    }
    let Ok(raw) = cli(&["status", "--json"]) else {
        // The daemon is still opening its LocalAPI; any pending login waits for it.
        return Ok(());
    };
    let status: serde_json::Value = serde_json::from_str(&raw)?;
    let backend = status["BackendState"].as_str().unwrap_or_default().to_owned();
    let auth = Config::get_option(OPT_AUTH);
    if !auth.is_empty() {
        Config::set_option(OPT_AUTH.to_owned(), String::new());
        let msg = match login(&auth, &backend) {
            Ok(()) => String::new(),
            Err(e) => {
                log::warn!("zhidie lan: login failed: {e}");
                format!("加入失败：{e}")
            }
        };
        if !msg.is_empty() {
            publish(&status_json("Error", "", &msg, vec![]));
        }
        return Ok(());
    }
    publish(&summarize(&status, &backend));
    Ok(())
}

const ADAPTER_FAILED: &str = "虚拟网卡创建失败，可能与本机其他 VPN 或 Tailscale 冲突";

#[derive(Debug, PartialEq)]
enum Adapter {
    Pending,
    Failed,
    Created,
}

fn adapter_state() -> ResultType<Adapter> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 16 * 1024;
    let mut file = std::fs::File::open(state_dir().join("tailscaled.log"))?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    Ok(last_adapter_attempt(&String::from_utf8_lossy(&tail), len <= TAIL))
}

/// Wintun logs "Creating adapter" on each attempt and a "Failed to ..." line right after a failure.
fn last_adapter_attempt(log: &str, whole_log: bool) -> Adapter {
    match log.rsplit_once("Creating adapter") {
        None if whole_log => Adapter::Pending,
        None => Adapter::Created,
        Some((_, last)) => match last.lines().nth(1) {
            None => Adapter::Pending,
            Some(line) if line.starts_with("Failed to") => Adapter::Failed,
            Some(_) => Adapter::Created,
        },
    }
}

fn login(auth: &str, backend: &str) -> ResultType<()> {
    let a: serde_json::Value = serde_json::from_str(auth)?;
    let server = a["login_server"].as_str().unwrap_or_default();
    let key = a["authkey"].as_str().unwrap_or_default();
    let host = a["hostname"].as_str().unwrap_or_default();
    let user = a["user"].as_str().unwrap_or_default();
    let force = a["force"].as_bool() == Some(true) || user != Config::get_option(OPT_USER);
    if server.is_empty() || key.is_empty() || (backend == "Running" && !force) {
        return Ok(());
    }
    let mut args = vec![
        "up".to_owned(),
        format!("--login-server={server}"),
        format!("--auth-key={key}"),
        "--accept-dns=false".to_owned(),
        "--unattended".to_owned(),
        "--reset".to_owned(),
        "--timeout=60s".to_owned(),
    ];
    if !host.is_empty() {
        args.push(format!("--hostname={host}"));
    }
    if force {
        args.push("--force-reauth".to_owned());
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    cli(&args)?;
    Config::set_option(OPT_USER.to_owned(), user.to_owned());
    log::info!("zhidie lan: joined as {host}");
    Ok(())
}

fn first_ipv4(v: &serde_json::Value) -> String {
    v["TailscaleIPs"]
        .as_array()
        .and_then(|ips| ips.iter().filter_map(|i| i.as_str()).find(|i| i.contains('.')))
        .unwrap_or_default()
        .to_owned()
}

fn summarize(status: &serde_json::Value, backend: &str) -> String {
    let mut peers: Vec<serde_json::Value> = status["Peer"]
        .as_object()
        .map(|m| {
            m.values()
                .map(|p| {
                    serde_json::json!({
                        "name": p["HostName"].as_str().unwrap_or_default(),
                        "ip": first_ipv4(p),
                        "online": p["Online"].as_bool().unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    peers.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let msg = status["Health"]
        .as_array()
        .and_then(|h| h.first())
        .and_then(|m| m.as_str())
        .unwrap_or_default();
    status_json(backend, &first_ipv4(&status["Self"]), msg, peers)
}

fn status_json(state: &str, ip: &str, msg: &str, peers: Vec<serde_json::Value>) -> String {
    serde_json::json!({ "state": state, "ip": ip, "msg": msg, "peers": peers }).to_string()
}

fn publish(status: &str) {
    if Config::get_option(OPT_STATUS) != status {
        Config::set_option(OPT_STATUS.to_owned(), status.to_owned());
    }
}

/// Called by the cloud-PC heartbeat with the platform's `lan` answer.
pub fn apply_platform(lan: &serde_json::Value) {
    let want = lan["want"].as_bool() == Some(true);
    let value = if want { "Y" } else { "" };
    if Config::get_option(OPT_LAN) != value {
        Config::set_option(OPT_LAN.to_owned(), value.to_owned());
    }
    if want && lan["authkey"].as_str().is_some_and(|k| !k.is_empty()) {
        let mut auth = lan.clone();
        auth["force"] = serde_json::Value::Bool(true);
        Config::set_option(OPT_AUTH.to_owned(), auth.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::{last_adapter_attempt, Adapter};

    #[test]
    fn adapter_state_is_read_from_the_last_attempt() {
        let failed = "Creating adapter\nFailed to initiate stub device creation: (Code 0x800700B7)\n";
        assert_eq!(last_adapter_attempt(failed, true), Adapter::Failed);
        let retrying = format!("{failed}Using existing driver 0.14\nCreating adapter\n");
        assert_eq!(last_adapter_attempt(&retrying, true), Adapter::Pending);
        let created = format!("{failed}Creating adapter\nrouter: monitorDefaultRoutes\n");
        assert_eq!(last_adapter_attempt(&created, true), Adapter::Created);
        assert_eq!(last_adapter_attempt("Program starting\n", true), Adapter::Pending);
        assert_eq!(last_adapter_attempt("magicsock: ...\n", false), Adapter::Created);
    }
}
