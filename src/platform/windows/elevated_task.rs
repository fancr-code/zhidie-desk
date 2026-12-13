use super::{
    installer_handoff::{check_exit_code, run_cmds, run_cmds_code, run_staged, InstallCommands},
    installer_shell::{
        get_known_folder, launch_elevated, validate_install_value,
        WIN7_SHELL_EXECUTE_MAX_PARAMETER_CHARS,
    },
    verified_update::{staged_exe_commands, VERIFIED_EXE_FILENAME},
};
use hbb_common::{
    anyhow::anyhow,
    bail,
    config::{self, Config},
    log, ResultType,
};
use identity::{caller, Caller};
use std::{
    collections::HashMap,
    env, fs,
    io::{self, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use windows::{
    core::HSTRING,
    Win32::{
        Storage::FileSystem::{GetLongPathNameW, FILE_ATTRIBUTE_REPARSE_POINT},
        System::Environment::GetCommandLineW,
        UI::Shell::FOLDERID_ProgramFiles,
    },
};

const FLAG: &str = "--zhidie-elevated";

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq)]
enum Failure {
    NotElevated = 0x5A44_0001,
    Arguments,
    Caller,
    Config,
    Update,
    Command,
    InstallPath,
}

// The caller controls these paths and could point them at a named pipe or a device: never
// let a pipe server impersonate the helper, and accept only files and directories on disk.
fn open_caller_path(path: &Path, flags: u32) -> io::Result<fs::File> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{GetFileType, FILE_TYPE_DISK, SECURITY_IDENTIFICATION},
    };
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .security_qos_flags(SECURITY_IDENTIFICATION.0)
        .open(path)?;
    if unsafe { GetFileType(HANDLE(file.as_raw_handle())) } != FILE_TYPE_DISK {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a file on disk"));
    }
    Ok(file)
}

pub(crate) fn open_caller_file(path: &Path) -> io::Result<fs::File> {
    let file = open_caller_path(path, 0)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok(file)
}

fn drive_absolute(value: &str) -> bool {
    let value = value.replace('/', "\\");
    matches!(value.as_bytes(), [drive, b':', b'\\', rest @ ..]
        if drive.is_ascii_alphabetic() && !rest.contains(&b':'))
}

fn names_a_device(value: &str) -> bool {
    value.split(['\\', '/']).any(|part| {
        let stem = part.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
        matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit())
    })
}

fn logged<E: std::fmt::Display>(failure: Failure) -> impl FnOnce(E) -> Failure {
    move |err| {
        log::error!("Elevated helper failed ({failure:?}): {err:#}");
        failure
    }
}

pub(super) fn failure_reason(exit_code: u32) -> Option<&'static str> {
    Some(match exit_code {
        x if x == Failure::NotElevated as u32 => "the elevated helper was not elevated",
        x if x == Failure::Arguments as u32 => "the elevated helper rejected its parameters",
        x if x == Failure::Caller as u32 => "the requesting process could not be verified",
        x if x == Failure::Config as u32 => "the requesting user's configuration is not readable",
        x if x == Failure::Update as u32 => "the update package failed verification",
        x if x == Failure::Command as u32 => "the elevated helper could not run the installer commands",
        x if x == Failure::InstallPath as u32 => "the installation directory is not the default or registered one",
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Policy {
    pub(super) service: bool,
    pub(super) firewall: bool,
}

#[derive(Debug, PartialEq)]
enum Action<'a> {
    Install {
        path: &'a str,
        options: &'a str,
        silent: bool,
        debug: bool,
        policy: Policy,
    },
    Uninstall,
    InstallService(bool),
    UninstallService,
    ShareRdp(bool),
    Update(&'a str),
    AfterInstall(Policy),
    BeforeUninstall,
}

fn yn(value: bool) -> &'static str {
    if value {
        "Y"
    } else {
        "N"
    }
}

fn parse<'a>(args: &'a [String]) -> Result<(u32, Action<'a>), Failure> {
    let [flag, action, pairs @ ..] = args else {
        return Err(Failure::Arguments);
    };
    if flag != FLAG
        || pairs.len() % 2 != 0
        || args
            .iter()
            .map(|s| s.encode_utf16().count() + 1)
            .sum::<usize>()
            > WIN7_SHELL_EXECUTE_MAX_PARAMETER_CHARS
    {
        return Err(Failure::Arguments);
    }
    let mut fields = HashMap::new();
    for pair in pairs.chunks_exact(2) {
        if fields.insert(pair[0].as_str(), pair[1].as_str()).is_some()
            || validate_install_value(&pair[1]).is_err()
        {
            return Err(Failure::Arguments);
        }
    }
    let mut take = |key: &str| fields.remove(key).ok_or(Failure::Arguments);
    let boolean = |value: &str| match value {
        "Y" => Ok(true),
        "N" => Ok(false),
        _ => Err(Failure::Arguments),
    };
    let pid = take("--caller-pid")?;
    let pid = pid
        .parse::<u32>()
        .ok()
        .filter(|n| *n != 0 && n.to_string() == pid)
        .ok_or(Failure::Arguments)?;
    let action = match action.as_str() {
        "install" | "after-install" => {
            let policy = Policy {
                service: boolean(take("--service")?)?,
                firewall: boolean(take("--firewall")?)?,
            };
            if action == "after-install" {
                Action::AfterInstall(policy)
            } else {
                let options = take("--options")?;
                if !options
                    .split_ascii_whitespace()
                    .all(|s| matches!(s, "desktopicon" | "startmenu" | "printer"))
                {
                    return Err(Failure::Arguments);
                }
                let path = take("--path")?;
                if path.is_empty() {
                    return Err(Failure::InstallPath);
                }
                Action::Install {
                    path,
                    options,
                    silent: boolean(take("--silent")?)?,
                    debug: boolean(take("--debug")?)?,
                    policy,
                }
            }
        }
        "uninstall" => Action::Uninstall,
        "install-service" => Action::InstallService(boolean(take("--service")?)?),
        "uninstall-service" => Action::UninstallService,
        "set-share-rdp" => Action::ShareRdp(boolean(take("--enable")?)?),
        "update-exe" => {
            let source = take("--source")?;
            if !drive_absolute(source) || names_a_device(source) {
                return Err(Failure::Arguments);
            }
            Action::Update(source)
        }
        "before-uninstall" => Action::BeforeUninstall,
        _ => return Err(Failure::Arguments),
    };
    if !fields.is_empty() {
        return Err(Failure::Arguments);
    }
    Ok((pid, action))
}

pub(super) fn needs_elevation() -> ResultType<bool> {
    Ok(!super::is_root() && !super::is_elevated(None)?)
}

fn parameters(action: &str, values: &[(&str, &str)], pid: u32) -> ResultType<String> {
    let mut args = vec![
        FLAG.to_owned(),
        action.to_owned(),
        "--caller-pid".to_owned(),
        pid.to_string(),
    ];
    for (key, value) in values {
        args.push(key.to_string());
        args.push(value.to_string());
    }
    parse(&args).map_err(|_| anyhow!("Invalid elevated task parameters"))?;
    let line = args
        .iter()
        .map(|s| super::quote_windows_arg(s))
        .collect::<Vec<_>>()
        .join(" ");
    if line.encode_utf16().count() >= WIN7_SHELL_EXECUTE_MAX_PARAMETER_CHARS {
        bail!("Elevated command is too long");
    }
    Ok(line)
}

pub(super) fn delegate(action: &str, values: &[(&str, &str)], tip: &str) -> ResultType<()> {
    let args = parameters(action, values, std::process::id())?;
    let code = launch_elevated(&env::current_exe()?, &args, false)?.wait()?;
    check_exit_code(code, tip)
}

pub(super) fn self_filter() -> String {
    format!(" /FI \"PID ne {}\"", super::get_current_pid())
}

fn pid_filter(pid: u32) -> String {
    format!("{} /FI \"PID ne {pid}\"", self_filter())
}

pub(super) enum Install {
    Local,
    Delegated {
        pid: u32,
        policy: Policy,
        config: PathBuf,
        local: Option<PathBuf>,
    },
}

impl Install {
    pub(super) fn filter(&self) -> String {
        match self {
            Self::Local => self_filter(),
            Self::Delegated { pid, .. } => pid_filter(*pid),
        }
    }

    pub(super) fn config_file(&self) -> std::borrow::Cow<'_, Path> {
        match self {
            Self::Local => Config::file().into(),
            Self::Delegated { config, .. } => config.as_path().into(),
        }
    }

    pub(super) fn policy(&self, exe: &str) -> Policy {
        match self {
            Self::Local => {
                super::save_install_license();
                super::prepare_after_install(exe)
            }
            Self::Delegated { policy, .. } => *policy,
        }
    }

    pub(super) fn local_app_data(&self) -> Option<std::borrow::Cow<'_, Path>> {
        match self {
            Self::Local => hbb_common::directories_next::BaseDirs::new()
                .map(|dirs| dirs.data_local_dir().to_owned().into()),
            Self::Delegated { local, .. } => local.as_deref().map(Into::into),
        }
    }
}

fn long_directory(path: &Path) -> ResultType<Option<PathBuf>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || !metadata.is_dir() {
        bail!("Installation path contains a reparse point or a non-directory");
    }
    let mut buffer = vec![0u16; 32768];
    let len = unsafe { GetLongPathNameW(&HSTRING::from(path), Some(&mut buffer)) } as usize;
    if len == 0 || len >= buffer.len() {
        bail!("Cannot determine long installation directory name");
    }
    Ok(Some(PathBuf::from(String::from_utf16(&buffer[..len])?)))
}

fn normalize_install_path(
    value: &str,
    lookup: fn(&Path) -> ResultType<Option<PathBuf>>,
) -> ResultType<String> {
    validate_install_value(value)?;
    if !drive_absolute(value) {
        bail!("Expected an absolute installation directory");
    }
    let value = value.replace('/', "\\");
    let mut path =
        lookup(Path::new(&value[..3]))?.ok_or_else(|| anyhow!("Missing installation drive"))?;
    let mut exists = true;
    for part in value[3..].split('\\').filter(|part| !part.is_empty()) {
        let name = part.trim_end_matches(['.', ' ']);
        if name.is_empty() || name.contains([':', '*', '?']) {
            bail!("Invalid installation directory component");
        }
        path.push(name);
        // Inspect each parent before looking up a child. The first install can
        // have a missing suffix, for which no short names exist yet.
        if exists {
            match lookup(&path)? {
                Some(long) => path = long,
                None => exists = false,
            }
        }
    }
    if path.file_name().is_none() {
        bail!("Expected an installation directory below the drive root");
    }
    let path = path
        .into_os_string()
        .into_string()
        .map_err(|_| anyhow!("Invalid installation path"))?;
    validate_install_value(&path)?;
    Ok(path)
}

#[derive(Debug, PartialEq)]
enum InstallRoute {
    Helper(String),
    Cmd,
}

impl InstallRoute {
    fn helper_target(self) -> Result<String, Failure> {
        match self {
            Self::Helper(target) => Ok(target),
            Self::Cmd => Err(Failure::InstallPath),
        }
    }
}

fn install_route(
    requested: &str,
    default: &str,
    registered: &str,
    lookup: fn(&Path) -> ResultType<Option<PathBuf>>,
) -> InstallRoute {
    use winapi::{shared::minwindef::TRUE, um::stringapiset::CompareStringOrdinal};
    const CSTR_EQUAL: i32 = 2;
    // Silent installs omit the destination. The helper always gets an explicit path.
    let requested = match requested {
        "" if !registered.is_empty() => registered,
        "" => default,
        path => path,
    };
    let Ok(requested) = normalize_install_path(requested, lookup) else {
        return InstallRoute::Cmd;
    };
    let requested = super::wide_string(&requested);
    for allowed in [default, registered] {
        let Ok(target) = normalize_install_path(allowed, lookup) else {
            continue;
        };
        let wide = super::wide_string(&target);
        if unsafe { CompareStringOrdinal(requested.as_ptr(), -1, wide.as_ptr(), -1, TRUE) }
            == CSTR_EQUAL
        {
            // Only the independently resolved destination may reach SCM.
            return InstallRoute::Helper(target);
        }
    }
    InstallRoute::Cmd
}

fn resolve_install_route(path: &str) -> ResultType<InstallRoute> {
    let app = crate::get_app_name();
    let registered = super::get_reg_of(&super::get_valid_subkey(), "InstallLocation");
    let default = match get_known_folder(&FOLDERID_ProgramFiles) {
        Ok(root) => root.join(app),
        Err(err) if path.is_empty() && registered.is_empty() => return Err(err),
        Err(err) => {
            log::trace!("Cannot resolve Program Files: {err}");
            PathBuf::new()
        }
    };
    Ok(install_route(
        path,
        default
            .to_str()
            .ok_or_else(|| anyhow!("Invalid Program Files path"))?,
        &registered,
        long_directory,
    ))
}

pub(super) fn install(options: &str, path: &str, silent: bool, debug: bool) -> ResultType<()> {
    let InstallRoute::Helper(target) = resolve_install_route(path)? else {
        log::info!("Using the original cmd.exe handoff for a custom installation directory");
        let commands = super::install_commands(options, path, silent, debug, Install::Local)?;
        return run_cmds(commands, debug, "install");
    };
    super::check_exe_install()?;
    let exe = format!("{}\\{}.exe", target, crate::get_app_name());
    super::save_install_license();
    let policy = super::prepare_after_install(&exe);
    delegate(
        "install",
        &[
            ("--path", &target),
            ("--options", options),
            ("--silent", yn(silent)),
            ("--debug", yn(debug)),
            ("--service", yn(policy.service)),
            ("--firewall", yn(policy.firewall)),
        ],
        "install",
    )
}

pub(super) fn after_install(policy: Policy) -> ResultType<()> {
    delegate(
        "after-install",
        &[
            ("--service", yn(policy.service)),
            ("--firewall", yn(policy.firewall)),
        ],
        "after_install",
    )
}

pub(super) fn uninstall(kill_self: bool) -> ResultType<()> {
    if !kill_self {
        bail!("Unsupported delegated uninstall mode");
    }
    delegate("uninstall", &[], "uninstall")
}

pub(super) fn set_share_rdp(enable: bool) -> ResultType<()> {
    if needs_elevation()? {
        delegate("set-share-rdp", &[("--enable", yn(enable))], "share_rdp")
    } else {
        run_cmds(super::share_rdp_command(enable), false, "share_rdp")
    }
}

pub(super) fn update_exe(source: &str) -> ResultType<()> {
    delegate("update-exe", &[("--source", source)], "update-exe")
}

pub(super) fn prepare_service_change(install: bool) -> ResultType<impl FnOnce() -> ResultType<()>> {
    let (action, tip) = if install {
        ("install-service", "install")
    } else {
        ("uninstall-service", "uninstall")
    };
    // A forced stop-service survives clearing the caller's own option.
    let service = Config::get_option("stop-service") != "Y";
    let commands = if needs_elevation()? {
        None
    } else {
        let (_, path, _, exe) = super::get_install_info();
        Some(if install {
            super::get_install_service_commands(&path, &exe, &Config::file(), &self_filter(), service)?
        } else {
            super::uninstall_service_commands(&exe, &self_filter())?.into()
        })
    };
    Ok(move || match commands {
        Some(commands) => run_cmds(commands, false, tip),
        None if install => delegate(action, &[("--service", yn(service))], tip),
        None => delegate(action, &[], tip),
    })
}

fn verify_install_location(key: &str, path: &str) -> ResultType<()> {
    validate_install_value(path)?;
    // The legacy fallback uses %ProgramFiles%. Only accept it when the system agrees.
    let registered = super::get_reg_of(key, "InstallLocation");
    if registered.is_empty() {
        if !get_known_folder(&FOLDERID_ProgramFiles)?
            .join(crate::get_app_name())
            .as_os_str()
            .eq_ignore_ascii_case(std::ffi::OsStr::new(path))
        {
            bail!("Cannot verify default installation directory");
        }
    } else if registered.trim_end_matches('\\') != path {
        bail!("Registered installation directory changed");
    }
    if !Path::new(path).is_absolute() || Path::new(path).file_name().is_none() {
        bail!("Invalid installation directory");
    }
    Ok(())
}

fn stage_update(source: &Path, output: &Path, hash: &str, size: u64) -> ResultType<()> {
    let source = open_caller_file(source)?;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .create_new(true)
        .open(output)?;
    let copied = io::copy(&mut source.take(size + 1), &mut file)?;
    file.sync_all()?;
    if copied != size || file.metadata()?.len() != size {
        bail!("Update size mismatch");
    }
    crate::update_hash::verify_sha256_reader(&mut file, hash)
        .map_err(|err| anyhow!("Update verification failed: {err:?}"))
}

fn run_update(caller: &Caller, source: &str) -> Result<u32, Failure> {
    if config::is_incoming_only() || config::is_disable_installation() {
        return Err(Failure::Update);
    }
    let location = caller.config_dir()?;
    let (hash, size) =
        crate::zhidie_update::verify_update_offer(&location).map_err(logged(Failure::Update))?;
    let mut failure = Failure::Update;
    let mut stage = |directory: &Path| {
        let output = directory.join(VERIFIED_EXE_FILENAME);
        stage_update(Path::new(source), &output, &hash, size)?;
        failure = Failure::Caller;
        caller
            .ensure_alive()
            .map_err(|_| anyhow!("Caller exited before update"))?;
        failure = Failure::Command;
        Ok(())
    };
    let result = run_staged(staged_exe_commands().into(), false, Some(&mut stage));
    result.map_err(logged(failure))
}

fn execute(pid: u32, action: Action<'_>) -> Result<u32, Failure> {
    let caller = caller(pid)?;
    let current = env::current_exe().map_err(|_| Failure::Caller)?;
    let image = current.to_str().ok_or(Failure::Arguments)?;
    validate_install_value(image).map_err(|_| Failure::Arguments)?;
    super::validate_install_app_name(&crate::get_app_name()).map_err(|_| Failure::Arguments)?;
    let (key, path, _, exe) = super::get_install_info();
    verify_install_location(&key, &path).map_err(|_| Failure::Arguments)?;
    let filter = pid_filter(caller.pid());
    let (commands, show): (InstallCommands, bool) = match action {
        Action::Install {
            path: requested,
            options,
            silent,
            debug,
            policy,
        } => {
            if config::is_disable_installation() {
                return Err(Failure::Arguments);
            }
            let target = resolve_install_route(requested)
                .map_err(logged(Failure::InstallPath))?
                .helper_target()?;
            let install = Install::Delegated {
                pid: caller.pid(),
                policy,
                config: caller.config_file()?,
                local: caller.local_app_data().ok(),
            };
            (
                super::install_commands(options, &target, silent, debug, install)
                    .map_err(logged(Failure::Command))?,
                debug,
            )
        }
        Action::Uninstall => (
            super::get_uninstall("", true)
                .map_err(logged(Failure::Command))?
                .into(),
            true,
        ),
        Action::InstallService(service) => (
            super::get_install_service_commands(&path, &exe, &caller.config_file()?, &filter, service)
                .map_err(logged(Failure::Command))?,
            false,
        ),
        Action::UninstallService => (
            super::uninstall_service_commands(&exe, &filter)
                .map_err(logged(Failure::Command))?
                .into(),
            false,
        ),
        Action::ShareRdp(enable) => (super::share_rdp_command(enable).into(), false),
        Action::AfterInstall(policy) => (
            super::after_install_commands(&exe, policy)
                .map_err(logged(Failure::Command))?
                .into(),
            true,
        ),
        Action::BeforeUninstall => (
            super::get_before_uninstall("")
                .map_err(logged(Failure::Command))?
                .into(),
            true,
        ),
        Action::Update(source) => return run_update(&caller, source),
    };
    caller.ensure_alive()?;
    run_cmds_code(commands, show).map_err(logged(Failure::Command))
}

fn helper_code(
    elevated: bool,
    args: impl FnOnce() -> Result<Vec<String>, Failure>,
    run: impl FnOnce(u32, Action<'_>) -> Result<u32, Failure>,
) -> u32 {
    if !elevated {
        return Failure::NotElevated as u32;
    }
    args()
        .and_then(|args| parse(&args).and_then(|(pid, action)| run(pid, action)))
        .unwrap_or_else(|failure| failure as u32)
}

fn helper_args(bootstrapped: bool) -> Result<Vec<String>, Failure> {
    if !bootstrapped {
        return Err(Failure::Command);
    }
    // Count the original parameters including quotes, but not the runner's path.
    let line = unsafe { GetCommandLineW() };
    let raw = unsafe { line.as_wide() };
    let mut quoted = false;
    let separator = raw
        .iter()
        .position(|&unit| {
            if unit == b'"' as u16 {
                quoted = !quoted;
            }
            !quoted && (unit == b' ' as u16 || unit == b'\t' as u16)
        })
        .ok_or(Failure::Arguments)?;
    if raw.len() - separator - 1 >= WIN7_SHELL_EXECUTE_MAX_PARAMETER_CHARS {
        return Err(Failure::Arguments);
    }
    env::args_os()
        .skip(1)
        .map(|s| s.into_string().map_err(|_| Failure::Arguments))
        .collect()
}

pub(crate) fn dispatch(bootstrapped: bool) -> bool {
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(FLAG)) {
        // Returning None would make the Flutter runner report success. Drop all
        // caller handles and protected files before bypassing the runner.
        let _log = hbb_common::init_log(false, "elevated");
        let code = helper_code(
            matches!(needs_elevation(), Ok(false)),
            || helper_args(bootstrapped),
            execute,
        );
        log::logger().flush();
        std::process::exit(code as i32);
    }
    bootstrapped
}

mod identity {
    use super::{super::EnabledPrivilege, Failure};
    use std::{
        fs, io,
        path::{Path, PathBuf},
    };
    use windows::{
        core::{Owned, GUID, PWSTR},
        Win32::{
            Foundation::{E_ACCESSDENIED, HANDLE, WAIT_TIMEOUT},
            Security::{TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY},
            System::{Com::CoTaskMemFree, Threading},
            UI::Shell::{self, FOLDERID_LocalAppData, FOLDERID_RoamingAppData},
        },
    };

    pub(super) struct Caller {
        pid: u32,
        process: Owned<HANDLE>,
        token: Owned<HANDLE>,
    }

    fn open_handle(
        open: impl Fn() -> windows::core::Result<HANDLE>,
    ) -> Result<Owned<HANDLE>, Failure> {
        let handle = match open() {
            Err(err) if err.code() == E_ACCESSDENIED => {
                let _debug =
                    EnabledPrivilege::enable("SeDebugPrivilege").map_err(|_| Failure::Caller)?;
                open()
            }
            result => result,
        }
        .map_err(|_| Failure::Caller)?;
        Ok(unsafe { Owned::new(handle) })
    }

    fn image(process: HANDLE) -> Result<Vec<u16>, Failure> {
        let mut name = vec![0u16; 32 * 1024];
        let mut len = name.len() as u32;
        unsafe {
            Threading::QueryFullProcessImageNameW(
                process,
                Threading::PROCESS_NAME_NATIVE,
                PWSTR(name.as_mut_ptr()),
                &mut len,
            )
        }
        .map_err(|_| Failure::Caller)?;
        name.truncate(len as usize);
        Ok(name)
    }

    fn checked_pid(pid: u32, caller: &[u16], own: &[u16]) -> Result<u32, Failure> {
        if caller.is_empty() || caller != own {
            return Err(Failure::Caller);
        }
        Ok(pid)
    }

    pub(super) fn caller(pid: u32) -> Result<Caller, Failure> {
        if pid == std::process::id() {
            return Err(Failure::Caller);
        }
        // Keep the same process handle for the image, token and liveness checks.
        let process = open_handle(|| unsafe {
            Threading::OpenProcess(
                Threading::PROCESS_QUERY_LIMITED_INFORMATION | Threading::PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
        })?;
        let pid = checked_pid(
            pid,
            &image(*process)?,
            &image(unsafe { Threading::GetCurrentProcess() })?,
        )?;
        let token = open_handle(|| {
            let mut token = HANDLE::default();
            unsafe {
                Threading::OpenProcessToken(
                    *process,
                    TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_DUPLICATE,
                    &mut token,
                )?;
            }
            Ok(token)
        })?;
        let caller = Caller {
            pid,
            process,
            token,
        };
        caller.ensure_alive()?;
        Ok(caller)
    }

    impl Caller {
        pub(super) fn pid(&self) -> u32 {
            self.pid
        }

        pub(super) fn ensure_alive(&self) -> Result<(), Failure> {
            if unsafe { Threading::WaitForSingleObject(*self.process, 0) } != WAIT_TIMEOUT {
                return Err(Failure::Caller);
            }
            Ok(())
        }

        pub(super) fn local_app_data(&self) -> Result<PathBuf, Failure> {
            known_folder(*self.token, &FOLDERID_LocalAppData)
        }

        pub(super) fn config_dir(&self) -> Result<PathBuf, Failure> {
            config_dir_for(*self.token, &crate::get_app_name(), |token| {
                known_folder(token, &FOLDERID_RoamingAppData)
            })
        }

        pub(super) fn config_file(&self) -> Result<PathBuf, Failure> {
            config_file_in(&self.config_dir()?, &crate::get_app_name())
        }
    }

    fn known_folder(token: HANDLE, id: &GUID) -> Result<PathBuf, Failure> {
        let value = unsafe { Shell::SHGetKnownFolderPath(id, Shell::KF_FLAG_DEFAULT, Some(token)) }
            .map_err(|_| Failure::Config)?;
        let path = unsafe { value.to_string() };
        unsafe { CoTaskMemFree(Some(value.0.cast())) };
        let path = PathBuf::from(path.map_err(|_| Failure::Config)?);
        if !path.is_absolute() {
            return Err(Failure::Config);
        }
        Ok(path)
    }

    fn config_dir_for<T>(
        token: T,
        app: &str,
        roaming: impl FnOnce(T) -> Result<PathBuf, Failure>,
    ) -> Result<PathBuf, Failure> {
        crate::platform::validate_install_app_name(app).map_err(|_| Failure::Config)?;
        Ok(roaming(token)?.join(app).join("config"))
    }

    fn check_present(
        path: &Path,
        check: impl FnOnce(&Path) -> io::Result<()>,
    ) -> Result<(), Failure> {
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        let flags = FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0;
        match super::open_caller_path(path, flags) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(Failure::Config),
            Ok(_) => check(path).map_err(|_| Failure::Config),
        }
    }

    fn config_file_in(dir: &Path, app: &str) -> Result<PathBuf, Failure> {
        // The legacy importer replaces every ".toml" in the full path to derive the second file.
        if dir.to_str().ok_or(Failure::Config)?.contains(".toml") {
            return Err(Failure::Config);
        }
        for path in [dir.parent().ok_or(Failure::Config)?, dir] {
            check_present(path, |path| fs::read_dir(path).map(drop))?;
        }
        let main = dir.join(format!("{app}.toml"));
        for path in [&main, &dir.join(format!("{app}2.toml"))] {
            check_present(path, |path| {
                let mut file = super::open_caller_file(path)?;
                io::copy(&mut file, &mut io::sink()).map(drop)
            })?;
        }
        Ok(main)
    }

    #[cfg(test)]
    mod zhidie_identity_tests {
        use super::*;

        #[test]
        fn only_matching_images_authorize_pid_and_caller_config() {
            let own = r"\Device\Volume\ZhidieDesk.exe"
                .encode_utf16()
                .collect::<Vec<_>>();
            let other = r"\Device\Other\ZhidieDesk.exe"
                .encode_utf16()
                .collect::<Vec<_>>();
            let filter = |image: &[u16]| checked_pid(4, image, &own).map(super::super::pid_filter);
            assert_eq!(
                filter(&own).unwrap(),
                format!(" /FI \"PID ne {}\" /FI \"PID ne 4\"", std::process::id())
            );
            assert_eq!(filter(&other), Err(Failure::Caller));
            assert_eq!(
                checked_pid(4, &other, &own).map(|_| panic!("must not import")),
                Err(Failure::Caller)
            );
            let roaming = |token| match token {
                1 => Ok(PathBuf::from(r"C:\Users\A\AppData\Roaming")),
                2 => Ok(PathBuf::from(r"\\server\redirected\B")),
                _ => Err(Failure::Config),
            };
            for token in [1, 2] {
                assert_eq!(
                    config_dir_for(token, "ZhidieDesk", roaming).unwrap(),
                    roaming(token).unwrap().join(r"ZhidieDesk\config")
                );
            }
            assert_eq!(
                config_dir_for(0, "ZhidieDesk", roaming),
                Err(Failure::Config)
            );
        }

        #[test]
        fn missing_config_is_allowed_but_both_files_and_directory_must_be_readable() {
            let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            let dir = root.join("config");
            let main = dir.join("ZhidieDesk.toml");
            let second = dir.join("ZhidieDesk2.toml");
            let check = || config_file_in(&dir, "ZhidieDesk");
            assert_eq!(check().unwrap(), main);
            fs::create_dir(&root).unwrap();
            fs::write(&dir, []).unwrap();
            assert_eq!(check(), Err(Failure::Config));
            fs::remove_file(&dir).unwrap();
            fs::create_dir(&dir).unwrap();
            fs::create_dir(&main).unwrap();
            assert_eq!(check(), Err(Failure::Config));
            fs::remove_dir(&main).unwrap();
            fs::write(&main, []).unwrap();
            fs::create_dir(&second).unwrap();
            assert_eq!(check(), Err(Failure::Config));
            fs::remove_dir(&second).unwrap();
            fs::write(&second, []).unwrap();
            assert_eq!(check().unwrap(), main);
            fs::remove_dir_all(&root).unwrap();
        }
    }
}

#[cfg(test)]
mod zhidie_elevated_tests {
    use super::*;
    use windows::{
        core::{Owned, HSTRING},
        Win32::{Foundation::HLOCAL, UI::Shell::CommandLineToArgvW},
    };

    fn round_trip(action: &str, fields: &[(&str, &str)]) -> Vec<String> {
        let args = parameters(action, fields, 42).unwrap();
        let line = HSTRING::from(format!("test.exe {args}"));
        let mut count = 0;
        unsafe {
            let argv = CommandLineToArgvW(&line, &mut count);
            assert!(!argv.is_null());
            let _guard = Owned::new(HLOCAL(argv.cast()));
            std::slice::from_raw_parts(argv, count as usize)[1..]
                .iter()
                .map(|arg| arg.to_string().unwrap())
                .collect()
        }
    }

    #[test]
    fn install_only_delegates_default_and_registered_directories() {
        let default = r"C:\Program Files\ZhidieDesk";
        let registered = r"D:\Apps\ZhidieDesk";
        let route = |path: &str, installed: &str| {
            install_route(path, default, installed, |dir| {
                Ok(Some(match dir.to_str().unwrap() {
                    r"C:\PROGRA~1" => PathBuf::from(r"C:\Program Files"),
                    r"C:\PROGRA~2" => PathBuf::from(r"C:\Program Files (x86)"),
                    _ => dir.to_owned(),
                }))
            })
        };
        assert_eq!(route("", "").helper_target().unwrap(), default);
        assert_eq!(route("", registered).helper_target().unwrap(), registered);
        for path in [
            default,
            r"c:/program files/ZhidieDesk. \",
            r"C:\PROGRA~1\ZhidieDesk",
        ] {
            assert_eq!(route(path, registered).helper_target().unwrap(), default);
        }
        assert_eq!(
            route(registered, registered).helper_target().unwrap(),
            registered
        );
        assert_eq!(route(registered, ""), InstallRoute::Cmd);
        let custom = route(r"D:\Other\ZhidieDesk", registered);
        assert_eq!(custom, InstallRoute::Cmd);
        assert_eq!(custom.helper_target(), Err(Failure::InstallPath));
        for path in [
            r"Apps\ZhidieDesk",
            r"D:\Other\..\Apps\ZhidieDesk",
            r"D:\Apps\ZhidieDesk. \Other",
            r"C:\PROGRA~2\ZhidieDesk",
        ] {
            assert_eq!(
                route(path, registered).helper_target(),
                Err(Failure::InstallPath)
            );
        }
    }

    #[test]
    fn install_checks_real_short_names_and_rejects_a_redirected_parent() {
        use std::{os::windows::process::CommandExt, process::Command};
        use windows::Win32::{
            Storage::FileSystem::GetShortPathNameW, System::Threading::CREATE_NO_WINDOW,
        };

        let root = env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let other = root.join("Other installation folder");
        fs::create_dir_all(&other).unwrap();
        let link = root.join("registered");
        let output =
            Command::new(super::super::installer_shell::get_system_executable("cmd.exe").unwrap())
                .args(["/D", "/C", "mklink", "/J"])
                .arg(&link)
                .arg(&other)
                .creation_flags(CREATE_NO_WINDOW.0)
                .output()
                .unwrap();
        assert!(output.status.success(), "{output:?}");
        let mut buffer = vec![0u16; 32768];
        let len = unsafe { GetShortPathNameW(&HSTRING::from(other.as_path()), Some(&mut buffer)) }
            as usize;
        assert!(len > 0 && len < buffer.len());
        let short = String::from_utf16(&buffer[..len]).unwrap();
        let default = root.join("ZhidieDesk");
        let registered = link.join("ZhidieDesk");
        let check = |path: &str, installed: &Path| {
            install_route(
                path,
                default.to_str().unwrap(),
                installed.to_str().unwrap(),
                long_directory,
            )
            .helper_target()
        };
        let missing = check(default.to_str().unwrap(), &other);
        let alias = check(&short, &other);
        let custom = check(&short, &registered);
        let redirected = check(registered.to_str().unwrap(), &registered);
        fs::remove_dir(link).unwrap();
        fs::remove_dir(other).unwrap();
        fs::remove_dir(root).unwrap();
        assert!(missing.is_ok());
        assert!(alias.is_ok());
        assert_eq!(custom, Err(Failure::InstallPath));
        assert_eq!(redirected, Err(Failure::InstallPath));
    }

    #[test]
    fn only_complete_business_actions_round_trip() {
        let path = r"C:\Program Files\研发 & Test\ZhidieDesk";
        for options in ["", " desktopicon printer startmenu"] {
            let args = round_trip(
                "install",
                &[
                    ("--path", path),
                    ("--options", options),
                    ("--silent", "N"),
                    ("--debug", "Y"),
                    ("--service", "N"),
                    ("--firewall", "Y"),
                ],
            );
            assert_eq!(
                parse(&args),
                Ok((
                    42,
                    Action::Install {
                        path,
                        options,
                        silent: false,
                        debug: true,
                        policy: Policy {
                            service: false,
                            firewall: true
                        },
                    }
                ))
            );
        }
        for action in ["uninstall", "uninstall-service", "before-uninstall"] {
            assert!(parse(&round_trip(action, &[])).is_ok());
        }
        for service in [true, false] {
            assert_eq!(
                parse(&round_trip("install-service", &[("--service", yn(service))])),
                Ok((42, Action::InstallService(service)))
            );
        }
        let source = r"C:\Temp\更新 & copy.exe";
        assert_eq!(
            parse(&round_trip("update-exe", &[("--source", source)])),
            Ok((42, Action::Update(source)))
        );
        assert_eq!(
            parse(&round_trip("set-share-rdp", &[("--enable", "Y")])),
            Ok((42, Action::ShareRdp(true)))
        );
        for args in [
            "unknown --caller-pid 1",
            "uninstall --caller-pid 0",
            "uninstall --caller-pid 1 --caller-pid 2",
            "uninstall --caller-pid 1 --user name",
            "uninstall --caller-pid 1 extra",
            "install-service --caller-pid 1",
            "uninstall-service --caller-pid 1 --service N",
            "set-share-rdp --caller-pid 1 --enable true",
            "update-exe --caller-pid 1",
            "update-exe --caller-pid 1 --source %TEMP%",
            r"update-exe --caller-pid 1 --source \\.\pipe\x",
            r"update-exe --caller-pid 1 --source \\?\C:\x",
            r"update-exe --caller-pid 1 --source \\server\share\x",
            r"update-exe --caller-pid 1 --source update.exe",
            r"update-exe --caller-pid 1 --source C:\Temp\nul.exe",
            r"update-exe --caller-pid 1 --source C:\Temp\x.exe:stream",
            "update-exe --caller-pid 1 --source path --cmd command",
        ] {
            let args = format!("{FLAG} {args}")
                .split(' ')
                .map(str::to_owned)
                .collect::<Vec<_>>();
            assert_eq!(parse(&args), Err(Failure::Arguments));
        }
        assert!(parameters("update-exe", &[("--source", &"a".repeat(2048))], 1).is_err());
    }

    #[test]
    fn helper_failures_are_not_reported_as_success() {
        let args = || Ok(round_trip("uninstall-service", &[]));
        let denied = helper_code(
            false,
            || panic!("must not parse"),
            |_, _| panic!("must not execute"),
        );
        assert_eq!(denied, Failure::NotElevated as u32);
        let invalid = helper_code(true, || Ok(vec![]), |_, _| panic!("must not execute"));
        assert_eq!(invalid, Failure::Arguments as u32);
        let rejected = helper_code(true, args, |_, _| Err(Failure::Caller));
        assert_eq!(rejected, Failure::Caller as u32);
        let script = helper_code(true, args, |_, _| Ok(0x8253_0008));
        assert_eq!(script, 0x8253_0008);
        for code in [
            denied,
            invalid,
            Failure::InstallPath as u32,
            rejected,
            script,
            Failure::Update as u32,
            Failure::Config as u32,
        ] {
            let error = check_exit_code(code, "install").unwrap_err().to_string();
            assert!(error.starts_with(&format!("install failed with elevated exit code {code}")));
        }
        assert!(check_exit_code(helper_code(true, args, |_, _| Ok(0)), "install").is_ok());
    }

    #[test]
    fn service_commands_follow_caller_choice() {
        for enabled in [true, false] {
            let args = round_trip(
                "after-install",
                &[("--service", yn(enabled)), ("--firewall", "N")],
            );
            let (_, Action::AfterInstall(policy)) = parse(&args).unwrap() else {
                panic!()
            };
            let commands =
                super::super::after_install_commands(r"C:\Example\ZhidieDesk.exe", policy).unwrap();
            assert_eq!(commands.contains("sc create "), enabled);
            assert_eq!(commands.contains("sc start "), enabled);
            assert!(commands.contains("FIREWALLRULES /t REG_SZ /d \"0\""));
        }
    }

    #[test]
    fn caller_paths_refuse_named_pipes_without_blocking() {
        use std::os::windows::io::FromRawHandle;
        use windows::Win32::{
            Foundation::INVALID_HANDLE_VALUE,
            Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES,
            System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT},
        };
        let name = format!(r"\\.\pipe\zhidie-elevated-test-{}", uuid::Uuid::new_v4());
        let server = unsafe {
            // PIPE_ACCESS_DUPLEX
            CreateNamedPipeW(
                &HSTRING::from(&name),
                FILE_FLAGS_AND_ATTRIBUTES(3),
                PIPE_TYPE_BYTE | PIPE_WAIT,
                1,
                512,
                512,
                0,
                None,
            )
        };
        assert_ne!(server, INVALID_HANDLE_VALUE);
        let _server = unsafe { fs::File::from_raw_handle(server.0) };
        let started = std::time::Instant::now();
        assert!(open_caller_file(Path::new(&name)).is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn only_matching_update_bytes_are_accepted_without_a_certificate() {
        let dir = env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let path = dir.join("unsigned.bin");
        fs::write(&path, b"rustdesk").unwrap();
        let hash = "304ca1638c5effa6832e0e15b958a8f74847efe4df9c3f3187216e921c168fed";
        let output = dir.join("copy");
        stage_update(&path, &output, hash, 8).unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"rustdesk");
        assert!(stage_update(&path, &dir.join("bad-size"), hash, 7).is_err());
        fs::write(&path, b"modified").unwrap();
        assert!(stage_update(&path, &dir.join("bad-hash"), hash, 8).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
