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
    sync::Mutex,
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

static DAEMON: Mutex<Option<(Child, &'static str)>> = Mutex::new(None);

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
    let cli = DAEMON
        .lock()
        .unwrap()
        .as_ref()
        .map_or(LAN_CLI, |(_, cli)| *cli);
    let limit = if args.first() == Some(&"up") { 90 } else { 15 };
    cli_at(&bin_dir()?.join(cli), args, limit)
}

fn cli_at(path: &Path, args: &[&str], limit: u64) -> ResultType<String> {
    use std::{io::Read, sync::mpsc};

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

    let mut child = Command::new(path)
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
    let out = result?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{}", err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn stop_legacy_processes(dir: &Path) -> ResultType<()> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows::{
        core::{Owned, PWSTR},
        Win32::{
            Foundation::{ERROR_NO_MORE_FILES, WAIT_OBJECT_0},
            System::{
                Diagnostics::ToolHelp::{
                    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
                    TH32CS_SNAPPROCESS,
                },
                Threading::{
                    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
                    PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
                    PROCESS_TERMINATE,
                },
            },
        },
    };

    const LEGACY: [&str; 2] = [LEGACY_CLI, LEGACY_SERVICE];
    let paths = LEGACY.map(|name| dir.join(name));
    if !paths.iter().any(|path| path.exists()) {
        return Ok(());
    }
    let install_dir = dir.canonicalize()?;
    unsafe {
        let snapshot = Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?);
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        Process32FirstW(*snapshot, &mut entry)?;
        loop {
            let len = entry.szExeFile.iter().position(|&ch| ch == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if LEGACY.iter().any(|old| name.eq_ignore_ascii_case(old)) {
                let result = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                    false,
                    entry.th32ProcessID,
                );
                match result {
                    Ok(handle) => {
                        let process = Owned::new(handle);
                        let mut image = vec![0u16; 32 * 1024];
                        let mut len = image.len() as u32;
                        if let Err(error) = QueryFullProcessImageNameW(
                            *process, PROCESS_NAME_FORMAT(0), PWSTR(image.as_mut_ptr()), &mut len,
                        ) {
                            log::trace!("zhidie lan: cannot query legacy process: {error}");
                        } else {
                            let image = OsString::from_wide(&image[..len as usize]);
                            let image = Path::new(&image);
                            let parent = image.parent().and_then(|p| p.canonicalize().ok());
                            if image.file_name().is_some_and(|actual| {
                                actual.as_encoded_bytes().eq_ignore_ascii_case(name.as_bytes())
                            }) && parent.as_deref() == Some(install_dir.as_path())
                                && WaitForSingleObject(*process, 0) != WAIT_OBJECT_0
                            {
                                TerminateProcess(*process, 1)?;
                                if WaitForSingleObject(*process, 5000) != WAIT_OBJECT_0 {
                                    bail!("停止旧版知迭局域网进程超时");
                                }
                            }
                        }
                    }
                    Err(error) => log::trace!("zhidie lan: cannot open legacy process: {error}"),
                }
            }
            if let Err(error) = Process32NextW(*snapshot, &mut entry) {
                if error.code() != windows::core::HRESULT::from_win32(ERROR_NO_MORE_FILES.0) {
                    return Err(error.into());
                }
                break;
            }
        }
    }
    Ok(())
}

fn start_lan<T>(
    dir: &Path,
    mut start: impl FnMut(&str) -> ResultType<T>,
    check_upgrade: impl FnOnce(&mut T) -> ResultType<bool>,
) -> ResultType<(T, &'static str)> {
    let old_cli = dir.join(LEGACY_CLI);
    let old_service = dir.join(LEGACY_SERVICE);
    let legacy_available = old_cli.is_file() && old_service.is_file();
    if dir.join(LAN_CLI).is_file() && dir.join(LAN_SERVICE).is_file() {
        match start(LAN_SERVICE) {
            Ok(mut child) => {
                if !old_cli.exists() && !old_service.exists() {
                    return Ok((child, LAN_CLI));
                }
                if check_upgrade(&mut child)? {
                    for path in [old_cli, old_service] {
                        if let Err(error) = std::fs::remove_file(path) {
                            if error.kind() != std::io::ErrorKind::NotFound {
                                hbb_common::throttled_log!(
                                    Duration::from_secs(60),
                                    warn,
                                    "zhidie lan: cannot remove legacy component: {error}"
                                );
                            }
                        }
                    }
                    return Ok((child, LAN_CLI));
                }
                if !legacy_available {
                    bail!("新版知迭局域网服务未就绪");
                }
            }
            Err(error) if legacy_available => {
                hbb_common::throttled_log!(
                    Duration::from_secs(60),
                    warn,
                    "zhidie lan: cannot start new component: {error}"
                );
            }
            Err(error) => return Err(error),
        }
    }
    if !legacy_available {
        bail!("虚拟局域网组件缺失，请重新安装");
    }
    Ok((start(LEGACY_SERVICE)?, LEGACY_CLI))
}

fn check_new_daemon(child: &mut Child, cli: &Path) -> ResultType<bool> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait()?.is_none() {
        if cli_at(cli, &["status", "--json"], 3)
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .is_some_and(|status| status["BackendState"].is_string())
            && child.try_wait()?.is_none()
        {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            if let Err(error) = child.kill() {
                if child.try_wait()?.is_none() {
                    return Err(error).context("无法停止未就绪的知迭局域网服务");
                }
            }
            child.wait()?;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    hbb_common::throttled_log!(
        Duration::from_secs(60),
        warn,
        "zhidie lan: new daemon did not pass the status check"
    );
    Ok(false)
}

fn spawn_daemon() -> ResultType<(Child, &'static str)> {
    let dir = bin_dir()?;
    start_lan(
        &dir,
        |service| {
            let state = secure_state_dir()?;
            stop_legacy_processes(&dir)?;
            spawn_component(&dir, &state, service)
        },
        |child| check_new_daemon(child, &dir.join(LAN_CLI)),
    )
}

fn spawn_component(dir: &Path, state: &Path, service: &str) -> ResultType<Child> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

    let log_path = state.join("tailscaled.log");
    if let Err(error) = std::fs::remove_file(&log_path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(error.into());
        }
    }
    let log_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(log_path)?;
    let mut cmd = Command::new(dir.join(service));
    cmd.arg(format!("--socket={}", socket()))
        .arg(format!("--statedir={}", state.display()))
        .arg("--tun=ZhidieLAN")
        .arg("--port=0")
        .arg("--no-logs-no-support")
        .env("TS_NO_LOGS_NO_SUPPORT", "true")
        .env("TS_LOGS_DIR", state)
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
        let alive = matches!(
            daemon.as_mut().map(|(child, _)| child.try_wait()),
            Some(Ok(None))
        );
        if !want {
            if let Some((mut child, _)) = daemon.take() {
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
    if status_poll_skipped() {
        return Ok(());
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

/// A cloud PC has no LAN page: once running, start the LAN CLI for the status every 30 s, not
/// every tick. A pending login, or any state but Running, keeps the 3 s tick.
fn status_poll_skipped() -> bool {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    if !crate::zhidie_managed::managed_connection_required()
        || !Config::get_option(OPT_AUTH).is_empty()
        || !Config::get_option(OPT_STATUS).contains(r#""state":"Running""#)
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
    let Some(args) = login_args(&a, backend, &Config::get_option(OPT_USER)) else {
        return Ok(());
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    cli(&args)?;
    let user = a["user"].as_str().unwrap_or_default();
    let host = a["hostname"].as_str().unwrap_or_default();
    Config::set_option(OPT_USER.to_owned(), user.to_owned());
    log::info!("zhidie lan: joined as {host}");
    Ok(())
}

fn login_args(a: &serde_json::Value, backend: &str, last_user: &str) -> Option<Vec<String>> {
    let server = a["login_server"].as_str().unwrap_or_default();
    let key = a["authkey"].as_str().unwrap_or_default();
    let host = a["hostname"].as_str().unwrap_or_default();
    let user = a["user"].as_str().unwrap_or_default();
    // The old login can survive deletion of its Headscale node, even after toggling LAN off and on.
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
    Some(args)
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
    fn zhidie_lan_upgrade_keeps_the_legacy_pair_until_the_new_status_check_passes() {
        use super::{start_lan, LAN_CLI, LAN_SERVICE, LEGACY_CLI, LEGACY_SERVICE};
        use std::fs;

        let dir = std::env::temp_dir().join(format!("zhidie-lan-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        for name in [LEGACY_CLI, LEGACY_SERVICE, LAN_SERVICE] {
            fs::write(dir.join(name), b"component").unwrap();
        }
        let start = |name: &str| Ok(name.to_owned());
        let old = (LEGACY_SERVICE.to_owned(), LEGACY_CLI);
        assert_eq!(
            start_lan(&dir, start, |_| panic!("new CLI missing")).unwrap(),
            old
        );
        fs::write(dir.join(LAN_CLI), b"component").unwrap();
        let fail_to_start = |service: &str| {
            if service == LAN_SERVICE {
                hbb_common::bail!("new service failed to start");
            }
            start(service)
        };
        assert_eq!(
            start_lan(&dir, fail_to_start, |_| panic!("new service failed to start")).unwrap(),
            old
        );
        assert_eq!(start_lan(&dir, start, |_| Ok(false)).unwrap(), old);
        assert_eq!(
            start_lan(&dir, start, |service| {
                assert_eq!(service, LAN_SERVICE);
                assert!(dir.join(LEGACY_CLI).is_file() && dir.join(LEGACY_SERVICE).is_file());
                Ok(true)
            })
            .unwrap(),
            (LAN_SERVICE.to_owned(), LAN_CLI)
        );
        assert!(!dir.join(LEGACY_CLI).exists() && !dir.join(LEGACY_SERVICE).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn running_client_reauthenticates_with_the_renewed_customers_key() {
        let auth = serde_json::json!({
            "login_server": "https://headscale.example.test",
            "authkey": "renewed-key",
            "hostname": "laptop",
            "user": "customer",
        });
        let args = super::login_args(&auth, "Running", "customer")
            .expect("a fresh key must be used even if the old login is still running");
        assert_eq!(args[0], "up");
        assert!(args.iter().any(|arg| arg == "--auth-key=renewed-key"));
        assert!(args.iter().any(|arg| arg == "--force-reauth"));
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
