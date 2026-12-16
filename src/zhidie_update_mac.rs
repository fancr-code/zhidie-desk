use serde_json::{json, Value};

const OFFER: &str = "zhidie-host-update-offer";
// The leading '=' makes codesign read -R as an expression; without it, it is a file name and every check fails.
const REQUIREMENT: &str = r#"=identifier "top.fancr.zhidiehost" and certificate leaf = H"5af7e265fbb924c2388014beb9e297e17d7499e1""#;
const SERVICE_REQUIREMENT: &str = r#"=certificate leaf = H"5af7e265fbb924c2388014beb9e297e17d7499e1""#;
const COOLDOWN: f64 = 6.0 * 60.0 * 60.0;

fn newer(build: u64, running: u64, installed: u64) -> bool {
    build > running && build > installed
}

fn attempt_due(record: &str, build: u64, now: f64) -> bool {
    crate::zhidie_managed::parse_host_update_attempt(record, build)
        .is_some_and(|(due, attempted)| now >= due && (attempted == 0.0 || now >= attempted + COOLDOWN))
}

fn run_if_idle<T>(idle: Option<bool>, install: impl FnOnce() -> T) -> Option<T> {
    if idle == Some(true) { Some(install()) } else { None }
}

/// Thin MH_MAGIC_64 with CPU_TYPE_ARM64.
pub(crate) fn is_thin_arm64(header: &[u8]) -> bool {
    header == [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0x00, 0x00, 0x01]
}

fn current_session_uids(console: u32, logged_in: impl IntoIterator<Item = u32>) -> Vec<u32> {
    let mut uids: std::collections::BTreeSet<_> = logged_in.into_iter().collect();
    uids.insert(console);
    uids.into_iter().collect()
}

fn paused_login_error(marker: &str, now: u64) -> Option<&'static str> {
    let started = marker.trim().parse::<u64>().ok()?;
    (started > 0 && now.checked_sub(started)? <= 10 * 60)
        .then_some("被控端正在更新，请一两分钟后再连")
}

fn failure_result(authorised_build: Option<u64>, reason: &str, at: u64) -> Option<Value> {
    let build = authorised_build.filter(|build| *build > 0)?;
    Some(json!({"build": build, "state": "failed",
        "reason": reason.chars().take(200).collect::<String>(), "at": at}))
}

fn bundle_matches(build: &str, version: &str, identifier: &str, expected: u64, release: &str) -> bool {
    build.parse::<u64>().ok() == Some(expected)
        && build == expected.to_string()
        && version == release && identifier == "top.fancr.zhidiehost"
}

fn result_fields(value: Value) -> Option<Value> {
    if value["build"].as_u64().filter(|build| *build > 0).is_none()
        || !matches!(value["state"].as_str(), Some("committed" | "rolled_back" | "failed"))
        || value["at"].as_u64().is_none()
        || value["reason"].as_str()?.chars().count() > 200
    {
        return None;
    }
    Some(json!({"build": value["build"], "state": value["state"],
        "reason": value["reason"], "at": value["at"]}))
}

fn add_heartbeat_fields(body: &mut Value, result: Option<Value>) {
    body["arch"] = json!("arm64");
    if let Some(result) = result.and_then(result_fields) {
        body["update_result"] = result;
    }
}

#[cfg(target_os = "macos")]
pub(crate) use runtime::{deferred, heartbeat_fields, login_error, offer, service_entry, start_root, Install};

#[cfg(target_os = "macos")]
mod runtime {
    use super::*;
    use crate::{platform::macos, zhidie_managed::{self, HostUpdate}};
    use hbb_common::{anyhow::anyhow, bail, config::{self, Config}, libc, log, rand::Rng, ResultType};
    use sha2::{Digest, Sha256};
    use std::{
        fs::{self, DirBuilder, File, OpenOptions},
        io::{Read, Seek, SeekFrom, Write},
        os::{fd::AsRawFd, unix::{fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt}, process::CommandExt}},
        path::{Path, PathBuf},
        process::{Child, Command, Stdio},
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    const RECOVERY_ENV: &str = "ZHIDIE_HOST_UPDATE_RECOVERY";
    const IDLE_ENV: &str = "ZHIDIE_HOST_UPDATE_IDLE_CHECK";
    const SESSIONS_ENV: &str = "ZHIDIE_HOST_UPDATE_SESSIONS";
    const DEFERRED: &str = "Mac update deferred";

    pub(crate) fn deferred() -> hbb_common::anyhow::Error { anyhow!(DEFERRED) }

    fn now() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
    }

    fn installed_app() -> PathBuf {
        Path::new("/Applications").join(format!("{}.app", crate::get_app_name()))
    }

    fn private_dir() -> PathBuf {
        Path::new("/var/root").join(format!(".zhidie-update-{}", crate::get_app_name()))
    }

    fn support_dir() -> PathBuf {
        Path::new("/Library/Application Support").join(crate::get_app_name())
    }

    fn recovery_plist() -> PathBuf {
        Path::new("/Library/LaunchDaemons").join(format!("top.fancr.{}.update-recovery.plist", crate::get_app_name()))
    }

    fn trusted_directory(path: &Path, mode: u32) -> ResultType<()> {
        match DirBuilder::new().mode(mode).create(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            bail!("unsafe update directory: {}", path.display());
        }
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        Ok(())
    }

    fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> ResultType<()> {
        let parent = path.parent().ok_or_else(|| anyhow!("missing update parent"))?;
        let temp = parent.join(format!(".update-{}", uuid::Uuid::new_v4()));
        let mut file = OpenOptions::new().write(true).create_new(true).mode(mode).open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    }

    fn report_failure(authorised_build: Option<u64>, reason: &str) -> ResultType<()> {
        let Some(value) = failure_result(authorised_build, reason, now()) else { return Ok(()); };
        trusted_directory(&support_dir(), 0o755)?;
        atomic_write(&support_dir().join("update.json"), &serde_json::to_vec(&value)?, 0o644)
    }

    pub fn login_error() -> Option<&'static str> {
        if !config::is_incoming_only() { return None; }
        match fs::read_to_string(support_dir().join("update-paused")) {
            Ok(marker) => paused_login_error(&marker, now()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                hbb_common::throttled_log!(Duration::from_secs(60), warn,
                    "cannot read Mac update pause: {e}");
                None
            }
        }
    }

    pub fn heartbeat_fields(body: &mut Value) {
        let result = match fs::read(support_dir().join("update.json")) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(value) => Some(value),
                Err(e) => {
                    hbb_common::throttled_log!(Duration::from_secs(3600), warn, "invalid Mac update result: {e}");
                    None
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                hbb_common::throttled_log!(Duration::from_secs(3600), warn, "cannot read Mac update result: {e}");
                None
            }
        };
        add_heartbeat_fields(body, result);
    }

    pub fn offer(value: &Value) {
        if !config::is_incoming_only() || Config::get_option("zhidie-device-token").is_empty() {
            return;
        }
        match zhidie_managed::verify_mac_host_update_offer(value) {
            Ok(update) if newer(update.build, zhidie_managed::build_number(), 0) => {
                let envelope = value.to_string();
                if Config::get_option(OFFER) != envelope {
                    Config::set_option(OFFER.to_owned(), envelope);
                }
            }
            Ok(_) => {}
            Err(e) => hbb_common::throttled_log!(Duration::from_secs(3600), warn,
                "zhidie Mac update offer rejected: {e}"),
        }
    }

    fn command(command: &mut Command) -> ResultType<()> {
        let output = command.output()?;
        if !output.status.success() {
            bail!("update command failed: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(())
    }

    fn installed_build() -> ResultType<u64> {
        match macos::read_bundle_plist_value(&installed_app(), "ZhidieBuild") {
            Ok(build) => Ok(build.parse()?),
            Err(e) if zhidie_managed::build_number() == 0 => {
                // The first manually installed Mac host has no build key.
                let output = Command::new("/usr/libexec/PlistBuddy").args(["-c", "Print"])
                    .arg(installed_app().join("Contents/Info.plist")).output()?;
                if !output.status.success() || String::from_utf8_lossy(&output.stdout).contains("ZhidieBuild") {
                    return Err(e);
                }
                Ok(0)
            }
            Err(e) => Err(e),
        }
    }

    fn verify_app(app: &Path, update: &HostUpdate) -> ResultType<()> {
        macos::validate_update_tree(app, None)?;
        command(Command::new("/usr/bin/codesign").args(["--verify", "--strict", "--deep", "-R", REQUIREMENT]).arg(app))?;
        let app_name = crate::get_app_name();
        for name in [app_name.as_str(), "service"] {
            let binary = app.join("Contents/MacOS").join(name);
            // The standalone service has its own identifier; pin its signing certificate as well.
            command(Command::new("/usr/bin/codesign").args(["--verify", "--strict", "-R", SERVICE_REQUIREMENT]).arg(&binary))?;
            if !macos::is_arm64_executable(&binary)? {
                bail!("candidate executable is not arm64: {name}");
            }
        }
        if !bundle_matches(&macos::read_bundle_plist_value(app, "ZhidieBuild")?,
            &macos::read_bundle_plist_value(app, "CFBundleShortVersionString")?,
            &macos::read_bundle_plist_value(app, "CFBundleIdentifier")?,
            update.build, update.version.as_deref().unwrap_or_default())
        {
            bail!("candidate Info.plist does not match signed manifest");
        }
        Ok(())
    }

    fn authorise(update: &HostUpdate, token: &str) -> ResultType<()> {
        if token.is_empty() || Config::get_option("zhidie-device-token") != token
            || !zhidie_managed::device_bound() || !config::is_incoming_only()
            || config::is_disable_installation()
        {
            bail!("device is no longer authorised for update");
        }
        let response = zhidie_managed::post_json("update/check", json!({
            "id": Config::get_id(), "token": token,
            "build": zhidie_managed::build_number(), "arch": "arm64",
        })).map_err(|_| anyhow!("platform update check failed"))?;
        if response["status"].as_str() != Some("available") {
            bail!("platform withdrew update authorisation");
        }
        let confirmed = zhidie_managed::verify_mac_host_update_offer(&response["update_signed"])?;
        if confirmed.build != update.build || !confirmed.sha256.eq_ignore_ascii_case(&update.sha256)
            || Config::get_option("zhidie-device-token") != token
        {
            bail!("platform update authorisation changed");
        }
        Ok(())
    }

    // Enumeration errors must not collapse to an apparently idle LoginWindow.
    fn session_uids() -> ResultType<Vec<u32>> {
        let output = Command::new("/usr/bin/who").output()?;
        if !output.status.success() { bail!("cannot enumerate login sessions"); }
        let mut uids = std::collections::BTreeSet::new();
        for line in String::from_utf8(output.stdout)?.lines() {
            let user = line.split_whitespace().next().ok_or_else(|| anyhow!("invalid login session"))?;
            let output = Command::new("/usr/bin/id").args(["-u", user]).output()?;
            if !output.status.success() { bail!("cannot resolve login session"); }
            let uid = String::from_utf8(output.stdout)?.trim().parse::<u32>()?;
            // `who` also lists SSH logins. Like get_logged_in_uids, count desktop sessions only:
            // an SSH-only account has no agent to stop or to wait for.
            if Command::new("/bin/launchctl").args(["print", &format!("gui/{uid}")]).output()?.status.success() {
                uids.insert(uid);
            }
        }
        let output = Command::new("/usr/bin/stat").args(["-f", "%u", "/dev/console"]).output()?;
        if !output.status.success() { bail!("cannot determine console session"); }
        let console = String::from_utf8(output.stdout)?.trim().parse::<u32>()?;
        Ok(current_session_uids(console, uids))
    }

    fn sessions_idle() -> bool {
        match session_uids() {
            Ok(before) if before == macos::get_logged_in_uids() => {
                crate::updater::has_no_active_conns_ipc()
                    && session_uids().is_ok_and(|after| after == before)
            }
            _ => false,
        }
    }

    struct Lock(File);

    fn lock() -> ResultType<Option<Lock>> {
        let file = OpenOptions::new().read(true).write(true).create(true).mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open("/var/run/rustdesk-update.lock")?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.uid() != 0 { bail!("unsafe Mac update lock"); }
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::WouldBlock { return Ok(None); }
            return Err(e.into());
        }
        Ok(Some(Lock(file)))
    }

    fn spawn_locked(script: &Path, mode: &str, lock: &Lock) -> ResultType<Child> {
        let fd = lock.0.as_raw_fd();
        let mut command = Command::new("/bin/bash");
        command.arg(script).arg(mode).env_clear().env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
        // The inherited descriptor keeps flock held after launchd bootout kills our parent.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(fd, 9) < 0 || libc::fcntl(9, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(command.spawn()?)
    }

    fn recover_pending() -> ResultType<()> {
        let directory = private_dir().join("transaction");
        if !directory.join("pending").exists() { return Ok(()); }
        let Some(lock) = lock()? else { return Ok(()); };
        trusted_directory(&private_dir(), 0o700)?;
        trusted_directory(&directory, 0o700)?;
        let status = spawn_locked(&directory.join("rustdesk_update.sh"), "recover", &lock)?.wait()?;
        if !status.success() || directory.join("pending").exists() {
            bail!("unfinished Mac update could not be recovered");
        }
        Ok(())
    }

    pub fn service_entry() -> bool {
        if !macos::is_root() || !config::is_incoming_only() { return false; }
        if std::env::var_os(SESSIONS_ENV).is_some() {
            match session_uids() {
                Ok(uids) => {
                    println!("{}", uids.iter().map(u32::to_string).collect::<Vec<_>>().join(" "));
                    std::process::exit(0);
                }
                Err(e) => {
                    log::error!("cannot enumerate Mac update recovery sessions: {e}");
                    std::process::exit(75);
                }
            }
        }
        if let Ok(expected) = std::env::var(IDLE_ENV) {
            let same_users = session_uids().is_ok_and(|uids| {
                uids.iter().map(u32::to_string).collect::<Vec<_>>().join(",") == expected
            });
            std::process::exit(if same_users && sessions_idle() { 0 } else { 75 });
        }
        let recovery_only = std::env::var_os(RECOVERY_ENV).is_some();
        if let Err(e) = recover_pending() {
            log::error!("zhidie Mac update recovery: {e}");
            return true;
        }
        if recovery_only { thread::sleep(Duration::from_secs(10)); }
        recovery_only
    }

    pub struct Install {
        pub(crate) directory: PathBuf,
        pub(crate) version: String,
        update: HostUpdate,
        token: String,
        lock: Lock,
    }

    fn quote(value: &str) -> String { format!("'{}'", value.replace('\'', "'\\''")) }

    fn replace(script: &mut String, from: &str, to: &str) -> ResultType<()> {
        if script.matches(from).count() != 1 { bail!("Mac install script anchor changed: {from}"); }
        *script = script.replacen(from, to, 1);
        Ok(())
    }

    impl Install {
        pub(crate) fn transaction_script(&self, original: &str) -> ResultType<String> {
            let app = installed_app().to_string_lossy().into_owned();
            let dir = self.directory.to_string_lossy().into_owned();
            let old_build = installed_build()?;
            if !newer(self.update.build, zhidie_managed::build_number(), old_build) {
                bail!("installed build has caught up with update");
            }
            if fs::metadata(&self.directory)?.dev() != fs::metadata(installed_app())?.dev() {
                bail!("Mac update requires atomic renames on the same filesystem");
            }
            let mut script = original.replace(&format!("{app}.bak"), &format!("{dir}/old.app"))
                .replace(&format!("{app}.failed-update"), &format!("{dir}/failed.app"));
            replace(&mut script, "#!/bin/sh\n", "#!/bin/bash\numask 077\nexport PATH=/usr/bin:/bin:/usr/sbin:/sbin\n")?;
            let result = quote(&support_dir().join("update.json").to_string_lossy());
            let pending = quote(&self.directory.join("pending").to_string_lossy());
            let phase = quote(&self.directory.join("phase").to_string_lossy());
            let plist = quote(&recovery_plist().to_string_lossy());
            let paused = quote(&support_dir().join("update-paused").to_string_lossy());
            let service = quote(&self.directory.join("recovery.app/Contents/MacOS/service").to_string_lossy());
            let uid_list = original.lines().find_map(|line| {
                line.trim().strip_prefix("for agent_uid in ")?.strip_suffix("; do")
            }).ok_or_else(|| anyhow!("missing Mac install session snapshot"))?;
            let users = uid_list.split_whitespace().map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()?;
            if users.is_empty() { bail!("empty Mac install session snapshot"); }
            script = script.replace(&format!("for agent_uid in {uid_list}; do"),
                "for agent_uid in $session_uids; do");
            let prelude = format!(r#"
session_uids='{uid_list}'
refresh_session_uids() {{
    session_uids=$(/usr/bin/env {SESSIONS_ENV}=1 {service} --service) || return 1
    [ -n "$session_uids" ]
}}
write_phase() {{
    printf '%s\n' "$1" > {phase}.tmp && /bin/mv -f {phase}.tmp {phase} && /bin/sync
}}
write_result() {{
    result_at=$(/bin/date +%s) || return 1
    printf '{{"build":{build},"state":"%s","reason":"%s","at":%s}}\n' "$1" "$2" "$result_at" > {result}.tmp &&
        /bin/chmod 0644 {result}.tmp && /bin/mv -f {result}.tmp {result} && /bin/sync
}}
finish_transaction() {{
    /bin/rm -f {paused} {paused}.tmp {pending} {plist} && /bin/sync
}}
"#, build = self.update.build);
            replace(&mut script, "rollback_done=0\nbundle_swapped=0\n",
                &format!("rollback_done=0\nbundle_swapped=0\n{prelude}"))?;
            replace(&mut script, "    [ \"$bundle_swapped\" -eq 1 ] || return 0",
                &format!("    if [ ! -d \"{dir}/old.app\" ]; then\n        [ -d \"{app}\" ] && [ ! -L \"{app}\" ]; return $?\n    fi"))?;
            replace(&mut script, "    rollback_done=1\n    restore_failed=0", &format!(r#"    rollback_done=1
    current_phase=$(/bin/cat {phase}) || return 1
    if [ "$current_phase" = prepared ]; then
        write_result failed 'interrupted before shutdown' && finish_transaction
        return $?
    fi
    refresh_session_uids || return 1
    # Without old.app the bundle is back, but a power cut may have come before the plists were.
    if [ ! -d "{dir}/old.app" ] && /usr/bin/cmp -s "{dir}/daemon_plist.bak" '{daemon_plist}' &&
       /usr/bin/cmp -s "{dir}/agent_plist.bak" '{agent_plist}' && daemon_ready && agent_ready &&
       daemon_snapshot_stable && agent_snapshot_stable; then
        write_phase rolled_back && write_result rolled_back 'recovered available service' && finish_transaction
        return $?
    fi
    restore_failed=0"#,
                daemon_plist = format!("/Library/LaunchDaemons/com.carriez.{}_service.plist", crate::get_app_name()),
                agent_plist = format!("/Library/LaunchAgents/com.carriez.{}_server.plist", crate::get_app_name())))?;
            replace(&mut script,
                "        echo \"[root-update] CRITICAL: rollback restoration failed\" >>",
                "        write_result failed 'rollback restoration failed' || return 1\n        echo \"[root-update] CRITICAL: rollback restoration failed\" >>")?;
            replace(&mut script,
                "        echo \"[root-update] Rollback daemon and agents verified healthy\" >>",
                "        write_phase rolled_back && write_result rolled_back 'installation failed; previous build restored' && finish_transaction || return 1\n        echo \"[root-update] Rollback daemon and agents verified healthy\" >>")?;
            let recovery = format!(r#"update_exit() {{
    rollback_transaction
    /bin/rm -f {paused} {paused}.tmp
}}
trap update_exit EXIT
if [ "${{1:-}}" = recover ]; then
    refresh_session_uids || exit 1
    current_phase=$(/bin/cat {phase}) || exit 1
    case "$current_phase" in
        committed|rolled_back)
            rollback_done=1
            if ! daemon_ready || ! agent_ready; then
                stop_daemon || exit 1
                capture_stopping_agent_pids
                stop_agents || exit 1
                launchctl load -w '{daemon_plist}' 2>/dev/null ||
                    launchctl bootstrap system '{daemon_plist}' 2>/dev/null || exit 1
                daemon_ready && bootstrap_agents && agent_ready || exit 1
            fi
            daemon_snapshot_stable && agent_snapshot_stable &&
                write_result "$current_phase" 'recovered terminal transaction' && finish_transaction
            exit $?
            ;;
        *) rollback_transaction; [ ! -e {pending} ]; exit $? ;;
    esac
fi"#, daemon_plist = format!("/Library/LaunchDaemons/com.carriez.{}_service.plist", crate::get_app_name()));
            replace(&mut script, "trap rollback_transaction EXIT", &recovery)?;
            let old_version = quote(&macos::read_bundle_plist_value(&installed_app(), "CFBundleShortVersionString")?);
            let snapshot = users.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
            let final_check = format!(r#"/bin/date +%s > {paused}.tmp && /bin/chmod 0644 {paused}.tmp &&
    /bin/mv -f {paused}.tmp {paused} || exit 1
# Allow several 0.3s configuration sync cycles before checking all users again.
/bin/sleep 1 || exit 1
if ! /usr/bin/env {IDLE_ENV}={snapshot} {service} --service; then
    rollback_done=1
    finish_transaction
    exit 75
fi
installed_build=$(/usr/libexec/PlistBuddy -c 'Print :ZhidieBuild' '{app}/Contents/Info.plist' 2>/dev/null || printf '0')
installed_version=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' '{app}/Contents/Info.plist') || exit 1
if [ "$installed_build" != '{old_build}' ] || [ "$installed_version" != {old_version} ]; then exit 1; fi
write_phase stopping || exit 1
capture_stopping_agent_pids
if ! stop_daemon; then"#);
            replace(&mut script, "capture_stopping_agent_pids\nif ! stop_daemon; then", &final_check)?;
            let swap = format!("if ! mv {app} {dir}/old.app; then");
            let check_before_swap = format!(r#"installed_build=$(/usr/libexec/PlistBuddy -c 'Print :ZhidieBuild' '{app}/Contents/Info.plist' 2>/dev/null || printf '0')
installed_version=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' '{app}/Contents/Info.plist') || exit 1
if [ "$installed_build" != '{old_build}' ] || [ "$installed_version" != {old_version} ]; then exit 1; fi
{swap}"#);
            replace(&mut script, &swap, &check_before_swap)?;
            replace(&mut script, "bundle_swapped=1\nif ! mv", "bundle_swapped=1\n/bin/sync\nwrite_phase swapped || exit 1\nif ! mv")?;
            // phase=stopping is already durable before the first rename. Recovery also detects old.app
            // directly, so a crash between rename and the next phase write cannot lose the backup.
            replace(&mut script, "rollback_done=1\nbundle_swapped=0", &format!(
                "write_phase committed || exit 1\nrollback_done=1\nwrite_result committed '' && finish_transaction || exit 1\nbundle_swapped=0"))?;
            replace(&mut script, &format!("rm -rf {dir}\n"), "/bin/sync\n")?;
            Ok(script)
        }

        fn arm_recovery(&self) -> ResultType<()> {
            let recovery = self.directory.join("recovery.app");
            command(Command::new("/usr/bin/ditto").arg(installed_app()).arg(&recovery))?;
            macos::validate_update_tree(&recovery, None)?;
            command(Command::new("/usr/sbin/chown").args(["-R", "root:wheel"]).arg(&recovery))?;
            command(Command::new("/bin/chmod").args(["-R", "go-w"]).arg(&recovery))?;
            trusted_directory(&support_dir(), 0o755)?;
            File::open(self.directory.join("rustdesk_update.sh"))?.sync_all()?;
            atomic_write(&self.directory.join("journal.json"), &serde_json::to_vec(&json!({
                "build": self.update.build, "version": self.version, "sha256": self.update.sha256,
                "app": installed_app(), "backup": self.directory.join("old.app"),
            }))?, 0o600)?;
            atomic_write(&self.directory.join("phase"), b"prepared\n", 0o600)?;
            atomic_write(&self.directory.join("pending"), b"1\n", 0o600)?;
            let label = format!("top.fancr.{}.update-recovery", crate::get_app_name());
            let plist = format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array><string>{service}</string><string>--service</string></array>
<key>EnvironmentVariables</key><dict><key>{RECOVERY_ENV}</key><string>1</string></dict>
<key>UserName</key><string>root</string><key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>PathState</key><dict><key>{pending}</key><true/></dict></dict>
<key>ThrottleInterval</key><integer>30</integer>
</dict></plist>
"#, service = recovery.join("Contents/MacOS/service").display(), pending = self.directory.join("pending").display());
            // An earlier completed job can remain registered even though its plist was removed.
            let output = Command::new("/bin/launchctl").args(["print", &format!("system/{label}")]).output()?;
            if output.status.success() {
                command(Command::new("/bin/launchctl").args(["bootout", &format!("system/{label}")]))?;
            }
            atomic_write(&recovery_plist(), plist.as_bytes(), 0o644)?;
            command(Command::new("/bin/launchctl").args(["bootstrap", "system"]).arg(recovery_plist()))
        }

        pub(crate) fn launch(&self, script: &str, users: &[u32]) -> ResultType<()> {
            verify_app(&self.directory.join(format!("{}.app", crate::get_app_name())), &self.update)?;
            authorise(&self.update, &self.token)?;
            if !sessions_idle() || macos::get_logged_in_uids().as_slice() != users { return Err(deferred()); }
            if !newer(self.update.build, zhidie_managed::build_number(), installed_build()?) {
                bail!("installed build has caught up with update");
            }
            self.arm_recovery()?;
            authorise(&self.update, &self.token)?;
            let status = spawn_locked(Path::new(script), "install", &self.lock)?.wait()?;
            if status.code() == Some(75) { return Err(deferred()); }
            if !status.success() && fs::read_to_string(self.directory.join("phase"))?.trim() != "rolled_back" {
                bail!("Mac installation transaction failed: {status}");
            }
            Ok(())
        }
    }

    fn download_and_stage(directory: &Path, update: &HostUpdate) -> ResultType<()> {
        let dmg = directory.join("update.dmg");
        let mut file = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&dmg)?;
        crate::zhidie_download::download(&zhidie_managed::strict_http_client()?, &update.url, update.size,
            &mut file, Instant::now() + Duration::from_secs(90 * 60), &mut |_, _| {})?;
        file.sync_all()?;
        file.seek(SeekFrom::Start(0))?;
        let mut digest = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut size = 0u64;
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 { break; }
            digest.update(&buffer[..count]);
            size += count as u64;
        }
        zhidie_managed::verify_host_download(update, size, &format!("{:x}", digest.finalize()))?;
        drop(file);
        let staged = directory.join(format!("{}.app", crate::get_app_name()));
        macos::stage_host_update_dmg(&dmg, &staged)?;
        verify_app(&staged, update)
    }

    fn tick() -> ResultType<()> {
        if private_dir().join("transaction/pending").exists() {
            return recover_pending();
        }
        if !config::is_incoming_only() || !zhidie_managed::device_bound()
            || config::is_disable_installation() || !cfg!(target_arch = "aarch64")
        { return Ok(()); }
        let raw = Config::get_option(OFFER);
        if raw.is_empty() { return Ok(()); }
        let Some(lock) = lock()? else { return Ok(()); };
        trusted_directory(&private_dir(), 0o700)?;
        let value: Value = serde_json::from_str(&raw)?;
        let update = zhidie_managed::verify_mac_host_update_offer(&value)?;
        if !newer(update.build, zhidie_managed::build_number(), installed_build()?) { return Ok(()); }
        let attempt = private_dir().join(format!("attempt-{}", update.build));
        let record = match fs::read_to_string(&attempt) {
            Ok(record) => record,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let due = now() + hbb_common::rand::thread_rng().gen_range(0..=600u64);
                let record = format!("{}:{due}:0", update.build);
                atomic_write(&attempt, record.as_bytes(), 0o600)?;
                record
            }
            Err(e) => return Err(e.into()),
        };
        if !attempt_due(&record, update.build, now() as f64) { return Ok(()); }
        atomic_write(&attempt, format!("{}:{}:{}", update.build, now(), now()).as_bytes(), 0o600)?;
        let directory = private_dir().join("transaction");
        if directory.exists() {
            // Only our locked, root-owned previous terminal transaction can be removed.
            trusted_directory(&directory, 0o700)?;
            fs::remove_dir_all(&directory)?;
        }
        trusted_directory(&directory, 0o700)?;
        let build = update.build;
        let mut authorised_build = None;
        let result = (|| {
            download_and_stage(&directory, &update)?;
            let token = Config::get_option("zhidie-device-token");
            authorise(&update, &token)?;
            authorised_build = Some(build);
            let install = Install { directory: directory.clone(), version: update.version.clone()
                .ok_or_else(|| anyhow!("missing Mac update version"))?, update, token, lock };
            loop {
                // No time limit and no disconnect action: all users must explicitly report idle.
                if let Some(result) = run_if_idle(Some(sessions_idle()), || {
                    macos::update_host_from_verified_app(&install)
                }) {
                    match result {
                        Err(e) if !directory.join("pending").exists() && e.to_string() == DEFERRED => {
                            match fs::remove_file(directory.join("rustdesk_update.sh")) {
                                Ok(()) => {}
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                                Err(e) => return Err(e.into()),
                            }
                            log::trace!("zhidie Mac update waiting: {e}");
                        }
                        result => return result,
                    }
                }
                thread::sleep(Duration::from_secs(60));
            }
        })();
        if let Err(e) = &result {
            report_failure(authorised_build, &e.to_string())?;
        }
        result
    }

    #[test]
    #[ignore = "set ZHIDIE_HOST_DMG to a signed ZhidieHost dmg and ZHIDIE_HOST_DMG_BUILD to its build"]
    fn zhidie_local_host_dmg() -> ResultType<()> {
        *config::APP_NAME.write().unwrap() = "ZhidieHost".to_owned();
        let build: u64 = std::env::var("ZHIDIE_HOST_DMG_BUILD")?.parse()?;
        let dir = std::env::temp_dir().join(format!("zhidie-host-test-{}", uuid::Uuid::new_v4()));
        DirBuilder::new().mode(0o700).create(&dir)?;
        let app = dir.join("ZhidieHost.app");
        let result = (|| -> ResultType<()> {
            macos::stage_host_update_dmg(Path::new(&std::env::var("ZHIDIE_HOST_DMG")?), &app)?;
            let version = macos::read_bundle_plist_value(&app, "CFBundleShortVersionString")?;
            let update = |build: u64| -> ResultType<HostUpdate> {
                Ok(serde_json::from_value(json!({"kind": "host-macos", "build": build, "version": &version,
                    "sha256": "", "size": 0, "url": "", "arch": "arm64"}))?)
            };
            verify_app(&app, &update(build)?)?;
            assert!(verify_app(&app, &update(build + 1)?).is_err());
            // Same files, another signer: must be refused.
            command(Command::new("/usr/bin/codesign").args(["--force", "--deep", "-s", "-"]).arg(&app))?;
            assert!(verify_app(&app, &update(build)?).is_err());
            Ok(())
        })();
        fs::remove_dir_all(&dir)?;
        result
    }

    pub fn start_root() {
        if !macos::is_root() || !config::is_incoming_only() { return; }
        if let Err(e) = thread::Builder::new().name("zhidie-mac-update".into()).spawn(|| loop {
            if let Err(e) = tick() {
                hbb_common::throttled_log!(Duration::from_secs(3600), warn, "zhidie Mac update: {e}");
            }
            thread::sleep(Duration::from_secs(60));
        }) {
            log::error!("zhidie Mac update thread: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::sodiumoxide::{self, base64, crypto::sign};

    #[test]
    fn zhidie_mac_recovery_uses_current_console_and_all_current_users() {
        assert!(is_thin_arm64(&[0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1]));
        for updater in [include_str!("zhidie_update_mac.rs"), include_str!("platform/macos/zhidie_update.rs")] {
            assert!(!updater.contains(concat!("/usr/bin/", "lipo")), "use macos::is_arm64_executable: lipo needs Xcode tools");
        }
        // x86_64, a universal binary, and a short read.
        for other in [&[0xcf, 0xfa, 0xed, 0xfe, 0x07, 0, 0, 1][..], &[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2], &[0xcf, 0xfa]] {
            assert!(!is_thin_arm64(other));
        }
        assert_eq!(current_session_uids(501, [501, 502, 501]), vec![501, 502]);
        assert_eq!(current_session_uids(0, []), vec![0]);
        assert_eq!(current_session_uids(0, [502, 501, 502]), vec![0, 501, 502]);
        assert_eq!(current_session_uids(503, [502]), vec![502, 503]);
    }

    #[test]
    fn zhidie_mac_pause_refuses_new_login_for_at_most_ten_minutes() {
        for now in [1000, 1001, 1600] {
            assert_eq!(paused_login_error("1000\n", now),
                Some("被控端正在更新，请一两分钟后再连"));
        }
        assert_eq!(paused_login_error("1000", 1601), None);
        for marker in ["", "bad", "0", "2000", "18446744073709551616"] {
            assert_eq!(paused_login_error(marker, 1000), None);
        }
    }

    #[test]
    fn zhidie_mac_failure_receipt_requires_an_authorised_build() {
        for reason in ["invalid update envelope JSON", "invalid update envelope signature",
            "platform withdrew update authorisation"] {
            assert_eq!(failure_result(None, reason, 123), None);
        }
        assert_eq!(failure_result(Some(0), "invalid build", 123), None);
        let receipt = failure_result(Some(13), "installation failed", 123).unwrap();
        assert_eq!(result_fields(receipt), Some(json!({"build":13, "state":"failed",
            "reason":"installation failed", "at":123})));
    }

    #[test]
    fn zhidie_mac_envelope_rejects_other_kind_arch_and_windows_rejects_mac() {
        sodiumoxide::init().unwrap();
        let (key, secret) = sign::gen_keypair();
        let mut data = json!({"kind":"host-macos", "build":12, "version":"1.5.3-abc",
            "url":"https://dl.fancr.top/zhidie/ZhidieHostMac-12.dmg", "size":7,
            "sha256":"a".repeat(64), "arch":"arm64"});
        let signed = |data: &Value| {
            let data = data.to_string();
            json!({"sig":base64::encode(sign::sign_detached(data.as_bytes(), &secret).to_bytes(), base64::Variant::Original), "data":data})
        };
        let parse = |data: &Value, mac| crate::zhidie_managed::parse_signed_host_update_kind(&signed(data), &key, mac);
        for url in ["https://dl.fancr.top/zhidie/ZhidieHostMac-12.dmg",
            "https://relay-sg.fancr.top/zhidie/dl/ZhidieHostMac-12.dmg"] {
            data["url"] = json!(url); assert!(parse(&data, true).is_ok());
        }
        assert!(parse(&data, false).is_err());
        for kind in ["host", "client", ""] { data["kind"] = json!(kind); assert!(parse(&data, true).is_err()); }
        data["kind"] = json!("host-macos");
        for arch in [json!("x64"), json!("aarch64"), Value::Null] {
            data["arch"] = arch; assert!(parse(&data, true).is_err());
        }
        data["arch"] = json!("arm64");
        for url in ["https://fancr.top/zhidie/ZhidieHostMac-12.dmg",
            "https://dl.fancr.top/zhidie/ZhidieHostMac-11.dmg",
            "https://dl.fancr.top/zhidie/ZhidieHost-12.exe"] {
            data["url"] = json!(url); assert!(parse(&data, true).is_err());
        }
    }

    #[test]
    fn zhidie_mac_build_cooldown_and_signed_bundle_metadata() {
        assert!(newer(1, 0, 0));
        assert!(newer(13, 11, 12));
        assert!(!newer(12, 12, 11));
        assert!(!newer(12, 11, 12));
        assert!(!newer(11, 12, 10));
        assert!(attempt_due("12:600:0", 12, 600.0));
        assert!(!attempt_due("12:600:600", 12, 600.0 + COOLDOWN - 1.0));
        assert!(attempt_due("12:600:600", 12, 600.0 + COOLDOWN));
        for record in ["12:NaN:0", "12:0:inf", "12:-1:0", "13:0:0", "12:0:0:0", "bad"] {
            assert!(!attempt_due(record, 12, 99999.0));
        }
        assert!(bundle_matches("12", "1.5.3-abc", "top.fancr.zhidiehost", 12, "1.5.3-abc"));
        for (build, version, id) in [("11", "1.5.3-abc", "top.fancr.zhidiehost"),
            ("12", "1.5.3", "top.fancr.zhidiehost"), ("12", "1.5.3-abc", "com.carriez.rustdesk")] {
            assert!(!bundle_matches(build, version, id, 12, "1.5.3-abc"));
        }
        assert_eq!(REQUIREMENT, "=identifier \"top.fancr.zhidiehost\" and certificate leaf = H\"5af7e265fbb924c2388014beb9e297e17d7499e1\"");
        assert_eq!(SERVICE_REQUIREMENT, "=certificate leaf = H\"5af7e265fbb924c2388014beb9e297e17d7499e1\"");
    }

    #[test]
    fn zhidie_mac_heartbeat_only_reports_terminal_result_fields() {
        let mut body = json!({"build": 12});
        add_heartbeat_fields(&mut body, None);
        assert_eq!(body, json!({"build":12,"arch":"arm64"}));
        let invalid = json!({"build":0,"state":"failed","reason":"bad envelope","at":123});
        assert!(result_fields(invalid.clone()).is_none());
        add_heartbeat_fields(&mut body, Some(invalid));
        assert!(body.get("update_result").is_none());
        for state in ["committed", "rolled_back", "failed"] {
            add_heartbeat_fields(&mut body, Some(json!({"build":13,"state":state,"reason":"ok","at":123,"token":"secret"})));
            assert_eq!(body["update_result"], json!({"build":13,"state":state,"reason":"ok","at":123}));
        }
        assert!(result_fields(json!({"build":13,"state":"installing","reason":"","at":123})).is_none());
        assert!(result_fields(json!({"build":13,"state":"failed","reason":"长".repeat(201),"at":123})).is_none());
    }

    #[test]
    fn zhidie_mac_authenticated_connection_waits_forever_without_install_or_disconnect() {
        let mut installs = 0;
        let mut disconnects = 0;
        // Every iteration represents another minute, even after days of authenticated use.
        for _ in 0..(30 * 24 * 60) {
            assert!(run_if_idle(Some(false), || { installs += 1; disconnects += 1; }).is_none());
        }
        assert!(run_if_idle(None, || { installs += 1; disconnects += 1; }).is_none());
        assert_eq!(installs, 0);
        assert_eq!(disconnects, 0);
        assert!(run_if_idle(Some(true), || { installs += 1; }).is_some());
        assert_eq!(installs, 1);
    }
}
