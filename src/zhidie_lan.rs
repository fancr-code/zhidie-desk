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
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

use hbb_common::{
    anyhow::{anyhow, Context},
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
const LAN_CLI: &str = "zhidie-lan.exe";
const LAN_SERVICE: &str = "zhidie-lan-service.exe";
const LEGACY_CLI: &str = "tailscale.exe";
const LEGACY_SERVICE: &str = "tailscaled.exe";

type Daemon = (Child, &'static str, Weak<Mutex<AdapterLog>>);
static DAEMON: Mutex<Option<Daemon>> = Mutex::new(None);

pub fn start() {
    crate::zhidie_managed::start_managed_thread("zhidie-lan", || {
        let mut pending = Vec::new();
        loop {
            retry_auth_cleanup(&mut pending);
            if let Err(e) = tick(&mut pending) {
                hbb_common::throttled_log!(Duration::from_secs(600), warn, "zhidie lan: {e}");
            }
            std::thread::sleep(TICK);
        }
    });
}

fn app_name() -> String {
    config::APP_NAME.read().unwrap().clone()
}

fn bin_dir() -> ResultType<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe
        .parent()
        .ok_or_else(|| anyhow!("no exe dir"))?
        .join("lan"))
}

fn state_dir() -> PathBuf {
    let root = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".to_owned());
    PathBuf::from(root).join(app_name()).join("lan")
}

// On first use, replacing the new empty <app> with a junction can make SYSTEM create an empty
// protected lan at its target; final-path validation then refuses startup before any file is written.
fn secure_state_dir() -> ResultType<PathBuf> {
    use std::{
        fs,
        os::windows::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        },
    };
    use windows::{
        core::{w, Owned, HRESULT, PCWSTR},
        Win32::{
            Foundation::{ERROR_ALREADY_EXISTS, HANDLE, HLOCAL},
            Security::{
                Authorization::{
                    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
                    SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
                },
                GetSecurityDescriptorDacl, IsWellKnownSid, WinBuiltinAdministratorsSid,
                WinLocalSystemSid, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
                PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
                SECURITY_ATTRIBUTES,
            },
            Storage::FileSystem::{
                CreateDirectoryW, GetFileInformationByHandle, GetFinalPathNameByHandleW,
                BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
                FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL, VOLUME_NAME_DOS, WRITE_DAC,
            },
        },
    };

    fn trusted_owner(file: &fs::File, path: &Path) -> ResultType<bool> {
        let mut owner = PSID::default();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        let error = unsafe {
            GetSecurityInfo(
                HANDLE(file.as_raw_handle()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                None,
                None,
                Some(&mut descriptor),
            )
        };
        if error.0 != 0 {
            bail!(
                "GetSecurityInfo failed for '{}': win32_error={}",
                path.display(),
                error.0
            );
        }
        let _descriptor = unsafe { Owned::new(HLOCAL(descriptor.0)) };
        Ok(!owner.0.is_null()
            && unsafe {
                IsWellKnownSid(owner, WinLocalSystemSid).as_bool()
                    || IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool()
            })
    }

    fn final_path(file: &fs::File) -> ResultType<String> {
        let mut buffer = vec![0; 260];
        loop {
            let length = unsafe {
                GetFinalPathNameByHandleW(
                    HANDLE(file.as_raw_handle()),
                    &mut buffer,
                    VOLUME_NAME_DOS,
                )
            } as usize;
            if length == 0 {
                return Err(std::io::Error::last_os_error())
                    .context("Failed to get LAN directory final path");
            }
            if length < buffer.len() {
                return String::from_utf16(&buffer[..length])
                    .context("LAN directory final path is not valid UTF-16");
            }
            buffer.resize(length + 1, 0);
        }
    }

    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .context("Failed to build LAN directory security descriptor")?;
    }
    let _descriptor = unsafe { Owned::new(HLOCAL(descriptor.0)) };
    let mut present = Default::default();
    let mut defaulted = Default::default();
    let mut dacl = std::ptr::null_mut();
    unsafe {
        GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
            .context("Failed to read LAN directory DACL")?;
    }
    if !present.as_bool() || dacl.is_null() {
        bail!("LAN directory security descriptor has no DACL");
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: false.into(),
    };
    const MAXIMUM_ALLOWED: u32 = 0x02000000;
    let inspect = |path: &Path, securing: bool| -> ResultType<(fs::File, fs::Metadata)> {
        let file = fs::OpenOptions::new()
            .access_mode(
                READ_CONTROL.0
                    | FILE_READ_ATTRIBUTES.0
                    | WRITE_DAC.0
                    | if securing { MAXIMUM_ALLOWED } else { 0 },
            )
            .share_mode(if securing {
                FILE_SHARE_READ.0
            } else {
                (FILE_SHARE_READ | FILE_SHARE_WRITE).0
            })
            .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
            .open(path)
            .with_context(|| {
                format!(
                    "Failed to open LAN path without following links: '{}'",
                    path.display()
                )
            })?;
        let metadata = file
            .metadata()
            .with_context(|| format!("Failed to inspect LAN path '{}'", path.display()))?;
        Ok((file, metadata))
    };
    let protect = |file: &fs::File, path: &Path| -> ResultType<()> {
        let error = unsafe {
            SetSecurityInfo(
                HANDLE(file.as_raw_handle()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(dacl),
                None,
            )
        };
        if error.0 != 0 {
            bail!(
                "SetSecurityInfo failed for '{}': win32_error={}",
                path.display(),
                error.0
            );
        }
        Ok(())
    };
    let state = state_dir();
    let parent = state
        .parent()
        .ok_or_else(|| anyhow!("LAN state directory has no parent"))?;
    let (program_data, _) = inspect(
        parent
            .parent()
            .ok_or_else(|| anyhow!("LAN state directory has no ProgramData parent"))?,
        false,
    )?;
    let mut expected = PathBuf::from(final_path(&program_data)?);
    let mut directories = vec![program_data];
    for path in [parent, state.as_path()] {
        let is_state = path == state.as_path();
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let created = unsafe {
            CreateDirectoryW(PCWSTR(wide.as_ptr()), is_state.then_some(&attributes as *const _))
        };
        if let Err(error) = created {
            if error.code() != HRESULT::from_win32(ERROR_ALREADY_EXISTS.0) {
                bail!(
                    "Failed to create protected LAN directory '{}': {error}",
                    path.display()
                );
            }
        }
        let (file, metadata) = inspect(path, is_state)?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            bail!("LAN directory is a reparse point: '{}'", path.display());
        }
        if !metadata.is_dir() {
            bail!("LAN path is not a directory: '{}'", path.display());
        }
        if !trusted_owner(&file, path)? {
            bail!(
                "LAN directory owner is neither SYSTEM nor Administrators: '{}'",
                path.display()
            );
        }
        expected.push(
            path.file_name()
                .ok_or_else(|| anyhow!("LAN directory has no name"))?,
        );
        if final_path(&file)?.to_lowercase() != expected.to_string_lossy().to_lowercase() {
            bail!(
                "LAN directory final path does not match expected path: '{}'",
                path.display()
            );
        }
        if is_state {
            protect(&file, path)?;
        }
        directories.push(file);
    }
    let mut pending = vec![state.clone()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)
            .with_context(|| format!("Failed to list LAN directory '{}'", directory.display()))?
        {
            let path = entry
                .with_context(|| format!("Failed to read entry in '{}'", directory.display()))?
                .path();
            let (file, metadata) = inspect(&path, true)?;
            let reparse = metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
            let mut untrusted = reparse || !trusted_owner(&file, &path)?;
            if !untrusted && metadata.is_file() {
                let mut information = BY_HANDLE_FILE_INFORMATION::default();
                unsafe {
                    GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut information)
                        .with_context(|| {
                            format!("Failed to inspect LAN file links '{}'", path.display())
                        })?;
                }
                untrusted = information.nNumberOfLinks > 1;
            }
            if untrusted {
                drop(file);
                let result = if metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
                    if reparse {
                        fs::remove_dir(&path)
                    } else {
                        fs::remove_dir_all(&path)
                    }
                } else {
                    fs::remove_file(&path)
                };
                result.with_context(|| {
                    format!("Failed to remove untrusted LAN entry '{}'", path.display())
                })?;
            } else {
                protect(&file, &path)?;
                if metadata.is_dir() {
                    directories.push(file);
                    pending.push(path);
                }
            }
        }
    }
    Ok(state)
}

fn socket() -> String {
    format!(
        "\\\\.\\pipe\\ProtectedPrefix\\Administrators\\{}\\tailscaled",
        app_name()
    )
}

fn cli(args: &[&str]) -> ResultType<String> {
    use std::{io::Read, sync::mpsc};

    let joining = args.first() == Some(&"up");
    let cli = {
        let daemon = DAEMON.lock().unwrap();
        if joining && (daemon.is_none() || !lan_requested()) {
            bail!("局域网已关闭");
        }
        daemon.as_ref().map_or(LAN_CLI, |(_, cli, _)| *cli)
    };
    let limit = if joining { 90 } else { 15 };

    fn read_pipe(
        mut pipe: impl Read + Send + 'static,
    ) -> std::io::Result<mpsc::Receiver<std::io::Result<Vec<u8>>>> {
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            let mut bytes = Vec::new();
            let result = pipe.read_to_end(&mut bytes).map(|_| bytes);
            if sender.send(result).is_err() {
                log::trace!("zhidie lan: CLI output discarded after cancellation");
            }
        })?;
        Ok(receiver)
    }

    let mut child = Command::new(bin_dir()?.join(cli))
        .arg(format!("--socket={}", socket()))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let result = (|| -> ResultType<std::process::Output> {
        let deadline = Instant::now() + Duration::from_secs(limit);
        let stdout = read_pipe(
            child
                .stdout
                .take()
                .ok_or_else(|| anyhow!("知迭局域网标准输出管道缺失"))?,
        )?;
        let stderr = read_pipe(
            child
                .stderr
                .take()
                .ok_or_else(|| anyhow!("知迭局域网错误输出管道缺失"))?,
        )?;
        let status = loop {
            if joining && !lan_requested() {
                bail!("局域网已关闭");
            }
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                bail!("知迭局域网命令执行超过 {limit} 秒");
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let stdout = stdout
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .context("读取知迭局域网标准输出超时或中断")??;
        let stderr = stderr
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .context("读取知迭局域网错误输出超时或中断")??;
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    })();
    if let Err(error) = &result {
        child
            .kill()
            .with_context(|| format!("{error}，无法停止知迭局域网命令"))?;
        child
            .wait()
            .with_context(|| format!("{error}，无法确认知迭局域网命令已退出"))?;
    }
    cli_output(result?)
}

fn cli_output(out: std::process::Output) -> ResultType<String> {
    if !out.status.success() {
        // The CLI and the login server can echo credentials in arbitrary error text.
        if let Some(code) = out.status.code() {
            bail!("虚拟局域网命令退出码 {code}");
        }
        bail!("虚拟局域网命令异常终止");
    }
    Ok(String::from_utf8(out.stdout)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
}

/// Starts or unexpected exits of the renamed pair in this process. After two, a complete old pair
/// left behind by the upgrade runs instead, so a broken new copy cannot cut an existing LAN.
static NEW_PAIR_FAILURES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn lan_components(dir: &Path) -> ResultType<(&'static str, &'static str)> {
    lan_components_after(dir, NEW_PAIR_FAILURES.load(std::sync::atomic::Ordering::Relaxed))
}

fn lan_components_after(dir: &Path, new_failures: u32) -> ResultType<(&'static str, &'static str)> {
    let new = dir.join(LAN_CLI).is_file() && dir.join(LAN_SERVICE).is_file();
    let legacy = dir.join(LEGACY_CLI).is_file() && dir.join(LEGACY_SERVICE).is_file();
    if new && !(legacy && new_failures >= 2) {
        Ok((LAN_SERVICE, LAN_CLI))
    } else if legacy {
        Ok((LEGACY_SERVICE, LEGACY_CLI))
    } else {
        bail!("虚拟局域网组件缺失，请重新安装");
    }
}

fn adapter_pipe(log: Arc<Mutex<AdapterLog>>) -> ResultType<std::fs::File> {
    use std::{fs::File, io::Read, os::windows::io::FromRawHandle};
    use windows::Win32::{Foundation::HANDLE, System::Pipes::CreatePipe};

    let (mut reader, writer) = unsafe {
        let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
        CreatePipe(&mut read, &mut write, None, 0)?;
        (File::from_raw_handle(read.0), File::from_raw_handle(write.0))
    };
    // Start draining both streams before launching the daemon so a thread failure cannot stall it.
    std::thread::Builder::new().spawn(move || {
        let mut chunk = [0; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => log.lock().unwrap().push(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    hbb_common::throttled_log!(Duration::from_secs(600), warn,
                        "zhidie lan: cannot read adapter output: {e}");
                    break;
                }
            }
        }
    })?;
    Ok(writer)
}

fn spawn_daemon() -> ResultType<Daemon> {
    let dir = bin_dir()?;
    let (service, cli) = lan_components(&dir)?;
    let state = secure_state_dir()?;
    let log = Arc::new(Mutex::new(AdapterLog::default()));
    let tail = Arc::downgrade(&log);
    let log_file = adapter_pipe(log)?;
    let mut cmd = Command::new(dir.join(service));
    cmd.arg(format!("--socket={}", socket()))
        .arg(format!("--statedir={}", state.display()))
        .arg("--tun=ZhidieLAN")
        .arg("--port=0")
        .arg("--no-logs-no-support")
        .env("TS_NO_LOGS_NO_SUPPORT", "true")
        .env("TS_LOGS_DIR", &state)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(log_file.try_clone()?)
        .stderr(log_file)
        .creation_flags(CREATE_NO_WINDOW);
    if config::is_incoming_only() {
        // A cloud PC reaches customers only through our relay (HK entry -> Singapore); a direct
        // path from mainland China to Singapore is slower and gets throttled.
        cmd.env("TS_DEBUG_ALWAYS_USE_DERP", "true");
    }
    let child = cmd.spawn().map_err(|error| {
        if service == LAN_SERVICE {
            NEW_PAIR_FAILURES.fetch_add(2, std::sync::atomic::Ordering::Relaxed);
        }
        error
    })?;
    kill_with_this_process(&child);
    log::info!("zhidie lan: service started (pid {})", child.id());
    Ok((child, cli, tail))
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
        log::warn!("zhidie lan: could not tie the LAN service to the server process");
    }
}

fn lan_requested() -> bool {
    Config::get_option(OPT_LAN) == "Y" && !crate::zhidie_managed::lan_lease_expired()
}

fn stop_daemon(daemon: &mut Option<Daemon>, deadline: Instant) -> ResultType<()> {
    if let Some((child, _, _)) = daemon.as_mut() {
        if child.try_wait()?.is_none() {
            child.kill()?;
            while child.try_wait()?.is_none() {
                if Instant::now() >= deadline {
                    bail!("未能确认局域网服务已退出，将重试");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        *daemon = None;
        log::trace!("zhidie lan: stopped");
    }
    Ok(())
}

// Called after releasing the lease lock. A failed stop leaves the handle for the next tick.
pub(super) fn confirm_stopped(token: &str) -> ResultType<()> {
    use std::sync::TryLockError;

    let deadline = Instant::now() + TICK;
    let mut daemon = loop {
        match DAEMON.try_lock() {
            Ok(daemon) => break daemon,
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => bail!("无法取得局域网服务锁，关闭尚未确认，将重试"),
        }
    };
    if Config::get_option(crate::zhidie_managed::OPT_TOKEN) != token || lan_requested() {
        bail!("设备绑定或局域网设置已变化，已取消本次关闭");
    }
    stop_daemon(&mut daemon, deadline)
}

fn tick(pending: &mut Vec<std::fs::File>) -> ResultType<()> {
    let (want, alive) = {
        let mut daemon = DAEMON.lock().unwrap();
        let enabled = Config::get_option(OPT_LAN) == "Y";
        let want = enabled && !crate::zhidie_managed::lan_lease_expired();
        let alive = match daemon.as_mut() {
            Some((child, _, _)) if want => child.try_wait()?.is_none(),
            _ => false,
        };
        if !want {
            if !Config::get_option(OPT_AUTH).is_empty() && !lan_requested() {
                Config::set_option(OPT_AUTH.to_owned(), String::new());
            }
            if enabled && crate::zhidie_managed::lan_lease_expired() {
                Config::set_option(OPT_LAN.to_owned(), String::new());
            }
            stop_daemon(&mut daemon, Instant::now() + TICK)?;
        } else if !alive {
            // Only we stop the daemon while the LAN is wanted, so an exit here is a failure.
            if matches!(daemon.as_ref(), Some((_, cli, _)) if *cli == LAN_CLI) {
                NEW_PAIR_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            *daemon = Some(spawn_daemon().map_err(|e| {
                publish(&status_json("Error", "", &e.to_string(), vec![]));
                e
            })?);
            if !lan_requested() {
                stop_daemon(&mut daemon, Instant::now() + TICK)?;
                return Ok(());
            }
        }
        (want, alive)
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
    let running = is_running(&Config::get_option(OPT_STATUS));
    if !running {
        // If the reader exited, fall back to polling the CLI as on a failed log read.
        let adapter = DAEMON
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|(_, _, log)| log.upgrade())
            .map(|log| log.lock().unwrap().state());
        match adapter {
            Some(Adapter::Created) | None => {}
            Some(Adapter::Pending) => return Ok(()),
            Some(Adapter::Failed) => {
                publish(&status_json("Error", "", ADAPTER_FAILED, vec![]));
                return Ok(());
            }
        }
    }
    if status_poll_skipped(running) {
        return Ok(());
    }
    let Ok(raw) = cli(&["status", "--json"]) else {
        // The daemon is still opening its LocalAPI; any pending login waits for it.
        return Ok(());
    };
    if !lan_requested() {
        return Ok(());
    }
    let status: serde_json::Value = serde_json::from_str(&raw)?;
    let backend = status["BackendState"].as_str().unwrap_or_default().to_owned();
    let auth = Config::get_option(OPT_AUTH);
    if !auth.is_empty() {
        Config::set_option(OPT_AUTH.to_owned(), String::new());
        let msg = match login(&auth, &backend, pending) {
            Ok(()) => String::new(),
            Err(e) => {
                hbb_common::throttled_log!(Duration::from_secs(600), warn, "zhidie lan: login failed: {e:#}");
                if !lan_requested() {
                    return Ok(());
                }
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

fn is_running(status: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Status {
        state: String,
    }
    serde_json::from_str::<Status>(status).is_ok_and(|s| s.state == "Running")
}

/// A cloud PC has no LAN page: once running, start the LAN CLI for the status every 30 s, not
/// every tick. A pending login, or any state but Running, keeps the 3 s tick.
fn status_poll_skipped(running: bool) -> bool {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    if !running
        || !crate::zhidie_managed::managed_connection_required()
        || !Config::get_option(OPT_AUTH).is_empty()
    {
        return false;
    }
    let mut last = LAST.lock().unwrap();
    if last.is_some_and(|at| at.elapsed() < Duration::from_secs(30)) {
        return true;
    }
    *last = Some(std::time::Instant::now());
    false
}

const ADAPTER_FAILED: &str = "虚拟网卡创建失败，可能与本机其他 VPN 或虚拟局域网软件冲突";

#[derive(Debug, PartialEq)]
enum Adapter {
    Pending,
    Failed,
    Created,
}

#[derive(Default)]
struct AdapterLog {
    tail: std::collections::VecDeque<u8>,
    truncated: bool,
}

impl AdapterLog {
    const LIMIT: usize = 16 * 1024;

    fn push(&mut self, bytes: &[u8]) {
        let excess = (self.tail.len() + bytes.len()).saturating_sub(Self::LIMIT);
        self.truncated |= excess != 0;
        self.tail.drain(..excess.min(self.tail.len()));
        self.tail.extend(&bytes[bytes.len().saturating_sub(Self::LIMIT)..]);
    }

    fn state(&mut self) -> Adapter {
        last_adapter_attempt(
            &String::from_utf8_lossy(self.tail.make_contiguous()),
            !self.truncated,
        )
    }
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

// Keep the original file identity across retries without holding a writer while the CLI reads it.
fn reopen_auth_file(file: &std::fs::File, access: u32) -> std::io::Result<std::fs::File> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{
        ReOpenFile, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    }};
    unsafe {
        let handle = ReOpenFile(HANDLE(file.as_raw_handle()), access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, FILE_FLAG_OPEN_REPARSE_POINT)?;
        Ok(std::fs::File::from_raw_handle(handle.0))
    }
}

fn remove_auth_handle(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{
        FileDispositionInfo, SetFileInformationByHandle, DELETE, FILE_DISPOSITION_INFO,
    }};
    let key;
    let target = if file.metadata()?.is_dir() {
        file
    } else {
        key = reopen_auth_file(file, DELETE.0)?;
        &key
    };
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true.into() };
    unsafe {
        SetFileInformationByHandle(HANDLE(target.as_raw_handle()), FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of_val(&disposition) as u32)?;
    }
    Ok(())
}

fn retry_auth_cleanup(pending: &mut Vec<std::fs::File>) {
    pending.retain(|file| {
        if let Err(e) = remove_auth_handle(file) {
            hbb_common::throttled_log!(Duration::from_secs(600), warn,
                "zhidie lan: 局域网授权清理仍未完成：{e}");
            return true;
        }
        false
    });
}

fn cleanup_auth_entry(
    result: ResultType<()>, entry: &str, pending: &mut Vec<std::fs::File>,
    handle: Option<std::fs::File>, fallback: impl Fn() -> std::io::Result<()>,
) -> ResultType<()> {
    let attempt = || match handle.as_ref().map_or_else(&fallback, remove_auth_handle) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    };
    let Err(first) = attempt() else { return result };
    for delay in [50, 100, 200] {
        std::thread::sleep(Duration::from_millis(delay));
        if attempt().is_ok() {
            return result;
        }
    }
    if let Some(file) = handle {
        pending.push(file);
    }
    hbb_common::throttled_log!(Duration::from_secs(60), warn,
        "zhidie lan: 局域网授权{entry}有残留，清理失败：{first}");
    let detail = format!("局域网授权{entry}有残留，清理失败：{first}");
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            let message = format!("{error}；{detail}");
            Err(error.context(message))
        }
    }
}

fn with_auth_file(
    path: &Path, key: &str, sid: &str, pending: &mut Vec<std::fs::File>,
    run: impl FnOnce() -> ResultType<()>,
) -> ResultType<()> {
    use std::{
        fs, io::Write,
        os::windows::{fs::{MetadataExt, OpenOptionsExt}, io::FromRawHandle},
    };
    use windows::{
        core::{HSTRING, Owned},
        Win32::{
            Foundation::{GENERIC_WRITE, HLOCAL},
            Security::{
                Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
                PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
            },
            Storage::FileSystem::{
                CreateDirectoryW, CreateFileW, CREATE_NEW, DELETE, FILE_ATTRIBUTE_NORMAL,
                FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_MODE, READ_CONTROL,
            },
        },
    };

    let dir = path.parent().ok_or_else(|| anyhow!("局域网授权目录无效"))?;
    let sddl = if sid == "S-1-5-18" {
        "O:SYD:P(A;OICI;FA;;;SY)".to_owned()
    } else {
        format!("O:{sid}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{sid})")
    };
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(sddl.as_str()), SDDL_REVISION_1, &mut descriptor, None,
        )?;
        let _descriptor = Owned::new(HLOCAL(descriptor.0));
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        CreateDirectoryW(&HSTRING::from(dir), Some(&attributes))?;
    }
    let mut held_dir = None;
    let result = (|| -> ResultType<()> {
        let directory = fs::OpenOptions::new()
            .access_mode(READ_CONTROL.0 | FILE_READ_ATTRIBUTES.0 | DELETE.0)
            .share_mode(3)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(dir)?;
        let metadata = directory.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            bail!("局域网授权目录无效");
        }
        crate::zhidie_jobs::private_acl_by_sddl(&directory, &sddl, false, sid == "S-1-5-18")?;
        held_dir = Some(directory);
        // Even a SYSTEM token can default to Administrators as the owner of a new file.
        let file_sddl = sddl.replace(";OICI;", ";;");
        let mut file = unsafe {
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(file_sddl.as_str()), SDDL_REVISION_1, &mut descriptor, None,
            )?;
            let _descriptor = Owned::new(HLOCAL(descriptor.0));
            let attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0,
                bInheritHandle: false.into(),
            };
            let handle = CreateFileW(&HSTRING::from(path), GENERIC_WRITE.0 | READ_CONTROL.0,
                FILE_SHARE_MODE(0), Some(&attributes), CREATE_NEW, FILE_ATTRIBUTE_NORMAL, None)?;
            fs::File::from_raw_handle(handle.0)
        };
        let mut held_key = None;
        let written = (|| -> ResultType<()> {
            held_key = Some(reopen_auth_file(&file, FILE_READ_ATTRIBUTES.0)?);
            crate::zhidie_jobs::private_acl_by_sddl(
                &file, &file_sddl, false, sid == "S-1-5-18",
            )?;
            file.write_all(key.as_bytes()).context("写入局域网授权失败")
        })();
        drop(file);
        cleanup_auth_entry(written.and_then(|_| run()), "文件", pending, held_key, || fs::remove_file(path))
    })();
    cleanup_auth_entry(result, "目录", pending, held_dir, || fs::remove_dir(dir))
}

fn login(auth: &str, backend: &str, pending: &mut Vec<std::fs::File>) -> ResultType<()> {
    let a: serde_json::Value = serde_json::from_str(auth).context("局域网登录参数格式错误")?;
    // Keep the key outside the state tree, whose ACL is reset on each daemon start.
    let path = state_dir()
        .with_file_name(format!("lan-auth-{}", uuid::Uuid::new_v4()))
        .join("key");
    let (args, key) = login_args(&a, backend, &Config::get_option(OPT_USER), &path)?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let sid = crate::platform::windows::current_process_user_sid_string()?;
    if sid != "S-1-5-18" {
        let session = crate::platform::get_current_session_id(crate::platform::is_share_rdp());
        if session == u32::MAX
            || crate::zhidie_jobs::desktop_sid_for_session(session).as_ref() != Ok(&sid)
        {
            bail!("无法核实局域网授权的桌面用户");
        }
    }
    with_auth_file(&path, key, &sid, pending, || cli(&args).map(|_| ()))?;
    let user = a["user"].as_str().unwrap_or_default();
    // Don't associate the previous account's snapshot with a newly joined account.
    if backend == "Running" && !config::is_incoming_only() && Config::get_option(OPT_USER) != user {
        publish(&status_json("Starting", "", "", vec![]));
    }
    Config::set_option(OPT_USER.to_owned(), user.to_owned());
    hbb_common::throttled_log!(Duration::from_secs(600), info, "zhidie lan: joined");
    Ok(())
}

fn login_args<'a>(
    a: &'a serde_json::Value, backend: &str, last_user: &str, key_file: &Path,
) -> ResultType<(Vec<String>, &'a str)> {
    let server = a["login_server"].as_str().unwrap_or_default();
    let key = a["authkey"].as_str().unwrap_or_default();
    let host = a["hostname"].as_str().unwrap_or_default();
    let user = a["user"].as_str().unwrap_or_default();
    // The old login can survive deletion of its Headscale node, even after toggling LAN off and on.
    let force = matches!(backend, "Running" | "Stopped")
        || a["force"].as_bool() == Some(true)
        || user != last_user;
    if server.trim().is_empty() || key.trim().is_empty() {
        bail!("缺少局域网登录参数");
    }
    if server.contains(key) || host.contains(key) {
        bail!("局域网登录参数无效");
    }
    let mut args = vec![
        "up".to_owned(),
        format!("--login-server={server}"),
        format!("--auth-key=file:{}", key_file.display()),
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
    Ok((args, key))
}

fn first_ipv4(v: &serde_json::Value) -> String {
    v["TailscaleIPs"]
        .as_array()
        .and_then(|ips| {
            ips.iter()
                .filter_map(|i| i.as_str())
                .find(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok())
        })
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

fn is_proxy_tun(friendly_name: &str, description: &str) -> bool {
    let names = [
        friendly_name.to_ascii_lowercase(),
        description.to_ascii_lowercase(),
    ];
    !names.iter().any(|name| name.contains("zhidielan"))
        && names.iter().any(|name| {
            ["singbox", "sing-box", "clash", "mihomo", "meta", "v2ray", "xray"]
                .iter()
                .any(|keyword| name.contains(*keyword))
        })
}

fn detect_proxy_tun() -> ResultType<Option<String>> {
    use std::{ffi::c_void, mem::size_of, ptr};
    use windows::{
        core::PWSTR,
        Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, NO_ERROR},
    };

    // IpHelper is not enabled in windows; keep its ABI prefix through OperStatus local.
    #[repr(C)]
    struct AdapterAddresses {
        _alignment: u64,
        next: *mut AdapterAddresses,
        _adapter_name: *mut u8,
        _first_unicast: *mut c_void,
        _first_anycast: *mut c_void,
        _first_multicast: *mut c_void,
        _first_dns_server: *mut c_void,
        _dns_suffix: PWSTR,
        description: PWSTR,
        friendly_name: PWSTR,
        _physical_address: [u8; 8],
        _physical_address_length: u32,
        _flags: u32,
        _mtu: u32,
        _if_type: u32,
        oper_status: u32,
    }

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetAdaptersAddresses(
            family: u32,
            flags: u32,
            reserved: *mut c_void,
            addresses: *mut AdapterAddresses,
            size: *mut u32,
        ) -> u32;
    }

    const AF_UNSPEC: u32 = 0;
    const GAA_FLAG_INCLUDE_ALL_INTERFACES: u32 = 0x0100;
    const IF_OPER_STATUS_UP: u32 = 1;
    let mut size = 15_000u32;
    for _ in 0..3 {
        let mut buffer = vec![0u64; size as usize / size_of::<u64>() + 1];
        let mut current = buffer.as_mut_ptr().cast::<AdapterAddresses>();
        let error = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC,
                GAA_FLAG_INCLUDE_ALL_INTERFACES,
                ptr::null_mut(),
                current,
                &mut size,
            )
        };
        if error == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if error == ERROR_NO_DATA.0 {
            return Ok(None);
        }
        if error != NO_ERROR.0 {
            bail!("GetAdaptersAddresses failed: win32_error={error}");
        }
        while let Some(adapter) = unsafe { current.as_ref() } {
            if adapter.oper_status == IF_OPER_STATUS_UP {
                let friendly_name = if adapter.friendly_name.is_null() {
                    String::new()
                } else {
                    unsafe { adapter.friendly_name.to_string() }?
                };
                let description = if adapter.description.is_null() {
                    String::new()
                } else {
                    unsafe { adapter.description.to_string() }?
                };
                if is_proxy_tun(&friendly_name, &description) {
                    return Ok(Some(if friendly_name.is_empty() {
                        description
                    } else {
                        friendly_name
                    }));
                }
            }
            current = adapter.next;
        }
        return Ok(None);
    }
    bail!("GetAdaptersAddresses buffer kept changing");
}

fn proxy_tun_message(state: &str, msg: &str) -> Option<String> {

    if matches!(state, "Running" | "Stopped") {
        return None;
    }
    static CACHE: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap();
    if cache
        .as_ref()
        .map_or(true, |(checked, _)| checked.elapsed() >= Duration::from_secs(60))
    {
        let name = match detect_proxy_tun() {
            Ok(name) => name,
            Err(error) => {
                log::trace!("zhidie lan: cannot detect proxy TUN: {error}");
                None
            }
        };
        *cache = Some((Instant::now(), name));
    }
    let name = cache.as_ref()?.1.as_deref()?;
    let hint = format!("检测到代理软件的 TUN 模式（{name}），可能导致虚拟局域网无法连接：请在代理软件里关闭严格路由，或把 100.88.0.0/17 和 fd60:c5c:8b6::/48 设为直连，开启局域网后重启一次代理软件。");
    Some(if msg.is_empty() {
        hint
    } else {
        format!("{msg}\n{hint}")
    })
}

fn status_json(state: &str, ip: &str, msg: &str, peers: Vec<serde_json::Value>) -> String {
    let tun_msg = proxy_tun_message(state, msg);
    let mut msg = tun_msg.unwrap_or_else(|| msg.to_owned());
    let lower = msg.to_ascii_lowercase();
    let matches: Vec<_> = lower.match_indices("tailscale").collect();
    for (start, word) in matches.into_iter().rev() {
        let end = start + word.len();
        let end = end + usize::from(lower.as_bytes().get(end) == Some(&b'd'));
        msg.replace_range(start..end, "知迭局域网");
    }
    serde_json::json!({ "state": state, "ip": ip, "msg": msg, "peers": peers }).to_string()
}

fn publish(status: &str) {
    if Config::get_option(OPT_STATUS) != status {
        Config::set_option(OPT_STATUS.to_owned(), status.to_owned());
    }
}

fn platform_options(lan: &serde_json::Value, expired: bool) -> (&'static str, Option<String>) {
    if expired || lan["want"].as_bool() != Some(true) {
        return ("", Some(String::new()));
    }
    let auth = lan["authkey"].as_str().filter(|k| !k.is_empty()).map(|_| {
        let mut auth = lan.clone();
        auth["force"] = serde_json::Value::Bool(true);
        auth.to_string()
    });
    ("Y", auth)
}

/// Returns whether the caller must confirm shutdown after releasing the lease lock.
pub fn apply_platform(lan: &serde_json::Value) -> bool {
    let (value, auth) = platform_options(lan, crate::zhidie_managed::lan_lease_expired());
    if Config::get_option(OPT_LAN) != value {
        Config::set_option(OPT_LAN.to_owned(), value.to_owned());
    }
    if let Some(auth) = auth {
        Config::set_option(OPT_AUTH.to_owned(), auth);
    }
    value.is_empty()
}

#[cfg(test)]
mod tests {
    use super::{last_adapter_attempt, Adapter};

    #[test]
    fn zhidie_lan_selects_a_complete_pair_and_prefers_the_new_names() {
        use super::{lan_components, LAN_CLI, LAN_SERVICE, LEGACY_CLI, LEGACY_SERVICE};
        use std::fs;

        let dir = std::env::temp_dir().join(format!("zhidie-lan-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(LAN_SERVICE), b"component").unwrap();
        assert!(lan_components(&dir).is_err());

        for name in [LEGACY_CLI, LEGACY_SERVICE] {
            fs::write(dir.join(name), b"component").unwrap();
        }
        assert_eq!(lan_components(&dir).unwrap(), (LEGACY_SERVICE, LEGACY_CLI));

        fs::write(dir.join(LAN_CLI), b"component").unwrap();
        assert_eq!(lan_components(&dir).unwrap(), (LAN_SERVICE, LAN_CLI));
        assert!(dir.join(LEGACY_CLI).is_file() && dir.join(LEGACY_SERVICE).is_file());
        // A new pair that failed twice gives way to the complete old pair the upgrade left.
        assert_eq!(super::lan_components_after(&dir, 1).unwrap(), (LAN_SERVICE, LAN_CLI));
        assert_eq!(super::lan_components_after(&dir, 2).unwrap(), (LEGACY_SERVICE, LEGACY_CLI));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn closed_or_expired_lan_clears_pending_auth() {
        let on = serde_json::json!({"want": true, "authkey": "pending"});
        let off = serde_json::json!({"want": false, "authkey": "pending"});
        assert_eq!(super::platform_options(&off, false), ("", Some(String::new())));
        assert_eq!(super::platform_options(&on, true), ("", Some(String::new())));
        assert_eq!(super::platform_options(&serde_json::json!({"want": true}), false), ("Y", None));
    }

    #[test]
    fn lan_status_uses_top_level_state_and_valid_ipv4() {
        assert!(super::is_running(r#"{ "state" : "Running" }"#));
        assert!(!super::is_running(r#"{"state":"Error","peer":{"state":"Running"}}"#));
        assert!(!super::is_running(r#"{"state":"Running""#));
        let node = serde_json::json!({"TailscaleIPs": ["a.b", "999.1.2.3", "::ffff:10.0.0.1", "10.0.0.2"]});
        assert_eq!(super::first_ipv4(&node), "10.0.0.2");
    }

    #[test]
    fn cli_output_decodes_utf8_and_hides_command_errors() {
        use std::{os::windows::process::ExitStatusExt, process::{ExitStatus, Output}};
        let output = |status, stdout| Output {
            status: ExitStatus::from_raw(status),
            stdout,
            stderr: b"authkey=sample-secret".to_vec(),
        };
        assert_eq!(super::cli_output(output(0, "连接".as_bytes().to_vec())).unwrap(), "连接");
        assert_eq!(super::cli_output(output(0, vec![b'x', 0xff])).unwrap(), "x\u{fffd}");
        let error = super::cli_output(output(1, b"sample-secret".to_vec())).unwrap_err();
        assert!(!error.to_string().contains("sample-secret"));
    }

    #[test]
    fn missing_lan_login_parameters_are_errors() {
        for auth in [
            serde_json::json!({"login_server": "https://headscale.example.test"}),
            serde_json::json!({"authkey": "sample-secret"}),
        ] {
            assert!(super::login_args(&auth, "NeedsLogin", "", std::path::Path::new("key")).is_err());
        }
    }

    #[test]
    fn running_client_reauthenticates_with_the_renewed_customers_key() {
        let auth = serde_json::json!({
            "login_server": "https://headscale.example.test",
            "authkey": "renewed-key",
            "hostname": "laptop",
            "user": "customer",
        });
        let path = std::path::Path::new(r"C:\private dir\key");
        let (args, key) = super::login_args(&auth, "Running", "customer", path)
            .expect("a fresh key must be used even if the old login is still running");
        assert_eq!(args[0], "up");
        assert_eq!(key, "renewed-key");
        assert!(args.iter().all(|arg| !arg.contains(key)));
        assert!(args.iter().any(|arg| arg == r"--auth-key=file:C:\private dir\key"));
        assert!(args.iter().any(|arg| arg == "--force-reauth"));
    }

    #[test]
    fn zhidie_lan_key_and_directory_require_the_exact_owner_even_with_matching_dacl() {
        use std::{fs, os::windows::fs::OpenOptionsExt};
        use windows::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, READ_CONTROL};
        let dir = std::env::temp_dir().join(format!("zhidie-auth-{}", uuid::Uuid::new_v4()));
        let path = dir.join("key");
        let sid = crate::platform::windows::current_process_user_sid_string().unwrap();
        let system = sid == "S-1-5-18";
        super::with_auth_file(&path, "sample-secret", &sid, &mut Vec::new(), || {
            for (entry, flags) in [(&dir, "OICI"), (&path, "")] {
                let file = fs::OpenOptions::new().access_mode(READ_CONTROL.0)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0).open(entry)?;
                let mut acl = format!("D:P(A;{flags};FA;;;SY)");
                if !system { acl.push_str(&format!("(A;{flags};FA;;;{sid})")); }
                let verify = |owner: &str, require_system| crate::zhidie_jobs::private_acl_by_sddl(
                    &file, &format!("O:{owner}{acl}"), false, require_system);
                verify(&sid, system)?;
                assert!(verify("BA", false).is_err());
                assert_eq!(verify("SY", true).is_ok(), system);
            }
            Ok(())
        }).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn zhidie_lan_explicit_owner_overrides_the_elevated_token_default() {
        use std::{fs, os::windows::fs::OpenOptionsExt};
        use windows::Win32::{Foundation::GENERIC_WRITE, Storage::FileSystem::{READ_CONTROL, WRITE_DAC}};
        let dir = std::env::temp_dir().join(format!("zhidie-auth-{}", uuid::Uuid::new_v4()));
        let sid = crate::platform::windows::current_process_user_sid_string().unwrap();
        let probe = fs::OpenOptions::new().create_new(true).write(true)
            .access_mode(READ_CONTROL.0 | WRITE_DAC.0 | GENERIC_WRITE.0).open(&dir).unwrap();
        let acl = format!("O:{sid}D:P(A;;FA;;;{sid})");
        let default_owner = crate::zhidie_jobs::private_acl_by_sddl(&probe, &acl, true, false);
        drop(probe);
        fs::remove_file(&dir).unwrap();
        if default_owner.is_ok() {
            eprintln!("跳过默认所有者差异场景：当前令牌默认所有者就是用户 SID");
            return;
        }
        assert!(default_owner.unwrap_err().to_string().contains("owner SID"));
        let path = dir.join("key");
        super::with_auth_file(&path, "sample-secret", &sid, &mut Vec::new(), || {
            assert_eq!(fs::read_to_string(&path)?, "sample-secret");
            Ok(())
        }).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn temporary_lan_key_is_removed_after_failed_login() {
        let dir = std::env::temp_dir().join(format!("zhidie-auth-{}", uuid::Uuid::new_v4()));
        let path = dir.join("key");
        let sid = crate::platform::windows::current_process_user_sid_string().unwrap();
        let result = super::with_auth_file(&path, "sample-secret", &sid, &mut Vec::new(), || {
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "sample-secret");
            Err(hbb_common::anyhow::anyhow!("simulated failed login"))
        });
        assert_eq!(result.unwrap_err().to_string(), "simulated failed login");
        assert!(!dir.exists());
    }

    #[test]
    fn successful_lan_login_retries_locked_key_cleanup() {
        use std::{fs, os::windows::fs::OpenOptionsExt};
        let dir = std::env::temp_dir().join(format!("zhidie-auth-{}", uuid::Uuid::new_v4()));
        let path = dir.join("key");
        let sid = crate::platform::windows::current_process_user_sid_string().unwrap();
        let mut pending = Vec::new();
        let mut locked = None;
        super::with_auth_file(&path, "sample-secret", &sid, &mut pending, || {
            locked = Some(fs::OpenOptions::new().read(true).share_mode(1).open(&path)?);
            Ok(())
        }).unwrap();
        assert!(path.exists());
        drop(locked);
        super::retry_auth_cleanup(&mut pending);
        assert!(!dir.exists());
    }

    #[test]
    fn locked_lan_key_keeps_private_acl_and_reports_both_errors() {
        use std::{fs, os::windows::fs::OpenOptionsExt};
        let dir = std::env::temp_dir().join(format!("zhidie-auth-{}", uuid::Uuid::new_v4()));
        let path = dir.join("key");
        let sid = crate::platform::windows::current_process_user_sid_string().unwrap();
        let mut locked = None;
        let result = super::with_auth_file(&path, "sample-secret", &sid, &mut Vec::new(), || {
            locked = Some(fs::OpenOptions::new().read(true).share_mode(1).open(&path)?);
            Err(hbb_common::anyhow::anyhow!("simulated failed login"))
        });
        let error = result.unwrap_err().to_string();
        assert!(error.contains("simulated failed login") && error.contains("授权文件有残留"));
        assert!(!error.contains("sample-secret"));
        let acl = if sid == "S-1-5-18" {
            "D:P(A;;FA;;;SY)".to_owned()
        } else {
            format!("D:P(A;;FA;;;SY)(A;;FA;;;{sid})")
        };
        crate::zhidie_jobs::private_acl_by_sddl(locked.as_ref().unwrap(), &acl, false, false).unwrap();
        drop(locked);
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn proxy_tun_matches_names_and_excludes_zhidie_lan() {
        for name in [
            "SingBox_tun", "SING-BOX", "Clash", "MIHOMO", "Meta", "v2rayN", "XRAY",
        ] {
            assert!(super::is_proxy_tun(name, "Wintun Userspace Tunnel"));
            assert!(super::is_proxy_tun("Ethernet", name));
        }
        assert!(!super::is_proxy_tun("ZhidieLAN", "Clash Meta"));
        assert!(!super::is_proxy_tun("singbox_tun", "zhidieLAN Tunnel"));
        assert!(!super::is_proxy_tun("Ethernet", "Intel Ethernet Adapter"));
        assert!(!super::is_proxy_tun("Wintun", "Wintun Userspace Tunnel"));
        assert!(!super::is_proxy_tun("", ""));
    }

    #[test]
    fn adapter_log_rolls_over_and_keeps_the_last_attempt() {
        let mut log = super::AdapterLog::default();
        let failed = b"Creating adapter\nFailed to start\n";
        log.push(failed);
        log.push(&vec![b'x'; super::AdapterLog::LIMIT - failed.len()]);
        assert_eq!(log.state(), Adapter::Failed);
        log.push(b"x");
        assert_eq!(log.state(), Adapter::Created);
        log.push(b"Creating adap");
        log.push(b"ter\nFailed to start\n");
        assert_eq!(log.state(), Adapter::Failed);
    }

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
