use serde::{Deserialize, Serialize};

const NO_LOGIN: &str =
    "已注销，但没能自动登录：请先删掉上一位客户设的 Windows 密码，或远程进去手动登录一次";
const OLD_SESSION: &str = "有桌面会话没能注销，请远程进去手动注销";
const WAIT_LOGIN: f64 = 300.0;

fn filetime_to_unix(ticks: i64) -> Option<f64> {
    const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
    (ticks > 0).then(|| (ticks - UNIX_EPOCH_TICKS) as f64 / 10_000_000.0)
}

fn handover_ready(logons: impl IntoIterator<Item = Option<f64>>, since: f64) -> bool {
    logons
        .into_iter()
        .all(|time| time.is_some_and(|time| time > since))
}

#[cfg(any(windows, test))]
fn assignment_is_fresh(ready_at: Option<f64>, now: f64) -> bool {
    ready_at.is_some_and(|ready_at| (0.0..=30.0).contains(&(now - ready_at)))
}

fn worker_retry_seconds(previous: u64) -> u64 {
    previous.saturating_mul(2).clamp(1, 30)
}

#[derive(Debug, PartialEq, Eq)]
enum LoginMethod {
    AutoLogon,
    Restart,
    Manual,
}

fn login_method(auto: bool, force: bool, blank_password: bool) -> LoginMethod {
    match (auto, force, blank_password) {
        (true, true, _) => LoginMethod::AutoLogon,
        (true, false, _) | (false, _, true) => LoginMethod::Restart,
        _ => LoginMethod::Manual,
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum Phase {
    LoggingOff { until: f64 },
    Waiting { until: f64 },
    Restarting { until: f64 },
    Done,
    Failed(String),
}

fn wait_after_restart(now: f64) -> Phase {
    Phase::Waiting {
        until: now + WAIT_LOGIN,
    }
}

fn relogon_result(
    phase: &Phase,
    started_at: f64,
    now: f64,
    logons: Option<&[Option<f64>]>,
) -> Option<Phase> {
    let (Phase::Waiting { until } | Phase::Restarting { until }) = phase else {
        return None;
    };
    let expired = now >= *until;
    if matches!(phase, Phase::Restarting { .. }) && !expired {
        return None;
    }
    match logons {
        Some([]) if expired => Some(Phase::Failed(NO_LOGIN.into())),
        Some(times) if !times.is_empty() && handover_ready(times.iter().copied(), started_at) => {
            Some(Phase::Done)
        }
        _ if expired => Some(Phase::Failed(OLD_SESSION.into())),
        _ => None,
    }
}

#[cfg(windows)]
pub(super) use windows_host::{apply, heartbeat_request, report_handover, start_service_worker};

#[cfg(windows)]
mod windows_host {
    use super::*;
    use crate::{
        platform,
        zhidie_managed::{post_json, wake_agent_heartbeat},
    };
    use hbb_common::{bail, config::Config, log, tokio, ResultType};
    use serde_json::{json, Value};
    use std::{
        ffi::c_void,
        io,
        mem::size_of,
        ptr, slice, thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };
    use windows::{
        core::{w, Owned, PCWSTR, PWSTR},
        Win32::{
            Foundation::{ERROR_ACCOUNT_RESTRICTION, ERROR_LOGON_FAILURE, HANDLE},
            Security::{LogonUserW, LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT},
            System::{
                Registry::{RegFlushKey, HKEY},
                RemoteDesktop::{
                    WTSDomainName, WTSEnumerateSessionsW, WTSFreeMemory,
                    WTSGetActiveConsoleSessionId, WTSListen, WTSLogoffSession,
                    WTSQuerySessionInformationW, WTSSessionInfo, WTSUserName, WTSINFOW,
                    WTS_INFO_CLASS,
                },
                Shutdown::{
                    InitiateSystemShutdownExW, SHTDN_REASON_FLAG_PLANNED,
                    SHTDN_REASON_MAJOR_OPERATINGSYSTEM, SHTDN_REASON_MINOR_MAINTENANCE,
                },
            },
        },
    };
    use winreg::{
        enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, KEY_WRITE},
        RegKey,
    };

    const JOB_CONFIG: &str = r"SOFTWARE\ZhidieHostRelogon";
    const WINLOGON: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon";
    const ASSIGNMENT: &str = "Assignment";
    const EXECUTION: &str = "Execution";
    const WAIT_LOGOFF: Duration = Duration::from_secs(60);
    const RENTED: &str = "这台云电脑正在出租，不能注销";

    #[derive(PartialEq, Serialize, Deserialize)]
    enum Admission {
        Pending,
        Ready,
        Rented,
    }

    #[derive(PartialEq, Serialize, Deserialize)]
    struct Assignment {
        job: String,
        started_at: f64,
        admission: Admission,
        #[serde(default)]
        ready_at: Option<f64>,
    }

    #[derive(Serialize, Deserialize)]
    struct Execution {
        job: String,
        phase: Phase,
    }

    fn now() -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
    }

    fn system_server() -> bool {
        crate::is_server() && platform::is_root()
    }

    fn job_config() -> io::Result<RegKey> {
        RegKey::predef(HKEY_LOCAL_MACHINE)
            .create_subkey_with_flags(JOB_CONFIG, KEY_READ | KEY_WRITE | KEY_WOW64_64KEY)
            .map(|(key, _)| key)
    }

    fn read<T: serde::de::DeserializeOwned>(key: &RegKey, name: &str) -> ResultType<Option<T>> {
        match key.get_value::<String, _>(name) {
            Ok(value) => Ok(Some(serde_json::from_str(&value)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn clear(key: &RegKey, name: &str) -> io::Result<()> {
        match key.delete_value(name) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    fn write(key: &RegKey, name: &str, value: &impl Serialize) -> ResultType<()> {
        key.set_value(name, &serde_json::to_string(value)?)?;
        Ok(())
    }

    fn report(body: &mut Value) -> ResultType<Option<String>> {
        let key = job_config()?;
        let Some(assignment) = read::<Assignment>(&key, ASSIGNMENT)? else {
            return Ok(None);
        };
        let execution = read::<Execution>(&key, EXECUTION)?.filter(|run| run.job == assignment.job);
        let (state, error) = match (
            assignment.admission,
            execution.as_ref().map(|run| &run.phase),
        ) {
            (Admission::Rented, _) => ("failed", RENTED),
            (_, Some(Phase::Failed(error))) => ("failed", error.as_str()),
            (_, Some(Phase::Done)) => ("done", ""),
            _ => ("running", ""),
        };
        body["relogon"] = json!({"job": assignment.job, "state": state, "error": error});
        Ok((state == "running").then_some(assignment.job))
    }

    pub(crate) fn heartbeat_request(mut body: Value) -> (Value, Option<String>) {
        let reported = if system_server() {
            body["relogon_capable"] = json!(true);
            match report(&mut body) {
                Ok(job) => job,
                Err(error) => {
                    log_fault(&error);
                    None
                }
            }
        } else {
            None
        };
        (body, reported)
    }

    pub(crate) fn apply(response: &Value, reported: Option<&str>, rented: bool, revoked: bool) {
        if !system_server() {
            return;
        }
        if let Err(error) = record_assignment(response, reported, rented, revoked) {
            log_fault(&error);
        }
    }

    fn record_assignment(
        response: &Value,
        reported: Option<&str>,
        rented: bool,
        revoked: bool,
    ) -> ResultType<()> {
        let key = job_config()?;
        let Some(job) = response["relogon"]["job"].as_str().filter(|job| {
            !revoked && job.len() == 32 && job.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) else {
            clear(&key, ASSIGNMENT)?;
            return Ok(());
        };
        let previous = read::<Assignment>(&key, ASSIGNMENT)?;
        let same = previous.as_ref().filter(|old| old.job == job);
        let mut next = Assignment {
            job: job.to_owned(),
            started_at: same.map_or_else(now, |old| old.started_at),
            admission: Admission::Pending,
            ready_at: None,
        };
        next.admission = if rented || same.is_some_and(|old| old.admission == Admission::Rented) {
            Admission::Rented
        } else if same.is_some_and(|old| old.admission == Admission::Ready) || reported == Some(job)
        {
            Admission::Ready
        } else {
            Admission::Pending
        };
        if next.admission == Admission::Ready {
            next.ready_at = match same.filter(|old| old.admission == Admission::Ready) {
                Some(old) => old.ready_at,
                None => Some(now()),
            };
        }
        if previous.as_ref() != Some(&next) {
            write(&key, ASSIGNMENT, &next)?;
            wake_agent_heartbeat();
        }
        Ok(())
    }

    pub(crate) fn report_handover(token: &str, response: &Value) {
        if !system_server() || response["agent_handover"].as_str() != Some("ack") {
            return;
        }
        let Some(since) = response["handover_since"].as_f64() else {
            return;
        };
        let sessions = match user_sessions() {
            Ok(sessions) => sessions,
            Err(error) => {
                log_fault(&error);
                return;
            }
        };
        if handover_ready(sessions.iter().map(|session| session.logon), since) {
            if post_json(
                "agent/handover-ack",
                json!({
                    "id": Config::get_id(), "token": token, "privacy_lease": response["privacy_lease"],
                    "handover_since": response["handover_since"],
                }),
            ).is_err() {
                log::trace!("zhidie handover acknowledgement failed");
            }
        }
    }

    // The heartbeat runs in the session server, which Windows may stop during logoff.
    // Only the SCM service performs the job, using the assignment saved by that heartbeat.
    pub(crate) fn start_service_worker() {
        if !platform::is_root() || !hbb_common::config::is_incoming_only() {
            return;
        }
        if let Err(error) = spawn_service_worker() {
            log_fault(&error);
            tokio::spawn(async {
                let mut seconds = 0;
                loop {
                    seconds = worker_retry_seconds(seconds);
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                    match spawn_service_worker() {
                        Ok(_) => break,
                        Err(error) => log_fault(&error),
                    }
                }
            });
        }
    }

    fn spawn_service_worker() -> io::Result<thread::JoinHandle<()>> {
        thread::Builder::new()
            .name("zhidie-relogon".into())
            .spawn(|| {
                let mut starting = true;
                loop {
                    match job_config()
                        .map_err(Into::into)
                        .and_then(|key| service_tick(&key, starting))
                    {
                        Ok(()) => starting = false,
                        Err(error) => log_fault(&error),
                    }
                    thread::sleep(Duration::from_secs(1));
                }
            })
    }

    fn log_fault(error: &dyn std::fmt::Display) {
        hbb_common::throttled_log!(
            Duration::from_secs(60),
            warn,
            "zhidie Windows relogon: {error}"
        );
    }

    fn service_tick(key: &RegKey, starting: bool) -> ResultType<()> {
        let Some(assignment) = read::<Assignment>(key, ASSIGNMENT)? else {
            clear(key, EXECUTION)?;
            return Ok(());
        };
        let execution = read::<Execution>(key, EXECUTION)?;
        if execution
            .as_ref()
            .is_some_and(|run| run.job != assignment.job)
        {
            clear(key, EXECUTION)?;
        }
        if assignment.admission != Admission::Ready {
            return Ok(());
        }
        let Some(mut run) = execution.filter(|run| run.job == assignment.job) else {
            let started = now();
            if !assignment_is_fresh(assignment.ready_at, started) {
                return write(key, EXECUTION, &Execution {
                    job: assignment.job,
                    phase: Phase::Failed("注销任务已过期，请在客服台重新点一次".into()),
                });
            }
            let mut run = Execution {
                job: assignment.job.clone(),
                phase: Phase::LoggingOff {
                    until: started + WAIT_LOGOFF.as_secs_f64() + WAIT_LOGIN,
                },
            };
            return execute(key, &assignment, &mut run);
        };
        match run.phase {
            Phase::LoggingOff { until } => {
                // A stopped service may have already started logging off sessions.
                run.phase = Phase::Waiting { until };
                write(key, EXECUTION, &run)?;
            }
            Phase::Restarting { .. } if starting => {
                run.phase = wait_after_restart(now());
                write(key, EXECUTION, &run)?;
            }
            Phase::Done | Phase::Failed(_) => return Ok(()),
            _ => {}
        }
        let logons = match user_sessions() {
            Ok(sessions) => Some(
                sessions
                    .iter()
                    .map(|session| session.logon)
                    .collect::<Vec<_>>(),
            ),
            Err(error) => {
                log_fault(&error);
                None
            }
        };
        if let Some(phase) =
            relogon_result(&run.phase, assignment.started_at, now(), logons.as_deref())
        {
            run.phase = phase;
            write(key, EXECUTION, &run)?;
        }
        Ok(())
    }

    fn assignment_current(key: &RegKey, assignment: &Assignment) -> ResultType<bool> {
        Ok(read::<Assignment>(key, ASSIGNMENT)?.as_ref() == Some(assignment))
    }

    fn execute(key: &RegKey, assignment: &Assignment, run: &mut Execution) -> ResultType<()> {
        let sessions = user_sessions()?;
        write(key, EXECUTION, run)?;
        unsafe { RegFlushKey(HKEY(key.raw_handle() as _)).ok()? };
        let method = match configured_login_method() {
            Ok(method) => method,
            Err(error) => {
                log_fault(&error);
                LoginMethod::Manual
            }
        };
        let deadline = Instant::now() + WAIT_LOGOFF;
        for session in sessions.iter().filter(|session| session.confirmed_user) {
            if !assignment_current(key, assignment)? {
                return Ok(());
            }
            if let Err(error) = unsafe { WTSLogoffSession(None, session.id, false) } {
                log_fault(&error);
            }
        }
        // Waiting ourselves bounds the time even when Windows leaves a session in logoff.
        while Instant::now() < deadline {
            if !assignment_current(key, assignment)? {
                return Ok(());
            }
            match user_sessions() {
                Ok(current)
                    if !current.iter().any(|session| {
                        sessions.iter().any(|old| {
                            old.id == session.id
                                && !old
                                    .logon
                                    .zip(session.logon)
                                    .is_some_and(|(old, new)| new > old)
                        })
                    }) =>
                {
                    break
                }
                Ok(_) => {}
                Err(error) => log_fault(&error),
            }
            thread::sleep(Duration::from_millis(250));
        }
        let until = now() + WAIT_LOGIN;
        if method == LoginMethod::Restart && assignment_current(key, assignment)? {
            run.phase = Phase::Restarting { until };
            write(key, EXECUTION, run)?;
            unsafe { RegFlushKey(HKEY(key.raw_handle() as _)).ok()? };
            if !assignment_current(key, assignment)? {
                return Ok(());
            }
            match restart() {
                Ok(()) => return Ok(()),
                Err(error) => log_fault(&error),
            }
        }
        run.phase = Phase::Waiting { until };
        write(key, EXECUTION, run)
    }

    struct WtsBuffer(*mut c_void);

    impl Drop for WtsBuffer {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { WTSFreeMemory(self.0) };
            }
        }
    }

    fn query(session: u32, class: WTS_INFO_CLASS) -> ResultType<(WtsBuffer, usize)> {
        let mut buffer = PWSTR::null();
        let mut size = 0;
        unsafe { WTSQuerySessionInformationW(None, session, class, &mut buffer, &mut size)? };
        Ok((WtsBuffer(buffer.0.cast()), size as usize))
    }

    fn session_text(session: u32, class: WTS_INFO_CLASS) -> ResultType<Vec<u16>> {
        let (buffer, size) = query(session, class)?;
        if size == 0 {
            return Ok(vec![0]);
        }
        if buffer.0.is_null() || size % size_of::<u16>() != 0 {
            bail!("invalid WTS string");
        }
        let text =
            unsafe { slice::from_raw_parts(buffer.0.cast::<u16>(), size / size_of::<u16>()) };
        let Some(end) = text.iter().position(|&ch| ch == 0) else {
            bail!("unterminated WTS string")
        };
        Ok(text[..=end].to_vec())
    }

    fn logon_time(session: u32) -> ResultType<Option<f64>> {
        let (buffer, size) = query(session, WTSSessionInfo)?;
        if buffer.0.is_null() || size < size_of::<WTSINFOW>() {
            bail!("invalid WTS session info");
        }
        let info = unsafe { buffer.0.cast::<WTSINFOW>().read_unaligned() };
        Ok(filetime_to_unix(info.LogonTime))
    }

    struct Session {
        id: u32,
        confirmed_user: bool,
        logon: Option<f64>,
    }

    fn user_sessions() -> ResultType<Vec<Session>> {
        let mut entries = ptr::null_mut();
        let mut count = 0;
        unsafe { WTSEnumerateSessionsW(None, 0, 1, &mut entries, &mut count)? };
        let _buffer = WtsBuffer(entries.cast());
        if count == 0 {
            return Ok(Vec::new());
        }
        if entries.is_null() {
            bail!("missing WTS session list");
        }
        let mut sessions = Vec::new();
        for entry in unsafe { slice::from_raw_parts(entries, count as usize) } {
            if entry.State == WTSListen {
                continue;
            }
            let (confirmed_user, logon) = match session_text(entry.SessionId, WTSUserName) {
                Ok(name) if name == [0] => continue,
                Ok(_) => (
                    true,
                    match logon_time(entry.SessionId) {
                        Ok(time) => time,
                        Err(error) => {
                            log::trace!("zhidie WTS logon time: {error}");
                            None
                        }
                    },
                ),
                Err(error) => {
                    log::trace!("zhidie WTS username: {error}");
                    (false, None)
                }
            };
            sessions.push(Session {
                id: entry.SessionId,
                confirmed_user,
                logon,
            });
        }
        Ok(sessions)
    }

    fn configured_login_method() -> ResultType<LoginMethod> {
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        let user = (console != u32::MAX)
            .then(|| session_text(console, WTSUserName))
            .transpose();
        let key = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey_with_flags(WINLOGON, KEY_READ | KEY_WOW64_64KEY)?;
        let enabled = |name| match key.get_value::<String, _>(name) {
            Ok(value) => Ok(value == "1"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        };
        let auto = enabled("AutoAdminLogon")?;
        let force = auto && enabled("ForceAutoLogon")?;
        let blank = if auto {
            false
        } else if let Some(user) = user?.filter(|user| user != &[0]) {
            let domain = session_text(console, WTSDomainName)?;
            let domain = if domain == [0] {
                w!(".")
            } else {
                PCWSTR(domain.as_ptr())
            };
            let mut token = HANDLE::default();
            match unsafe {
                LogonUserW(
                    PCWSTR(user.as_ptr()),
                    domain,
                    w!(""),
                    LOGON32_LOGON_INTERACTIVE,
                    LOGON32_PROVIDER_DEFAULT,
                    &mut token,
                )
            } {
                Ok(()) => {
                    let _token = unsafe { Owned::new(token) };
                    true
                }
                Err(error)
                    if error.code()
                        == windows::core::HRESULT::from_win32(ERROR_ACCOUNT_RESTRICTION.0) =>
                {
                    true
                }
                Err(error)
                    if error.code()
                        == windows::core::HRESULT::from_win32(ERROR_LOGON_FAILURE.0) =>
                {
                    false
                }
                Err(error) => return Err(error.into()),
            }
        } else {
            false
        };
        Ok(login_method(auto, force, blank))
    }

    fn restart() -> ResultType<()> {
        let _privilege = platform::windows::EnabledPrivilege::enable("SeShutdownPrivilege")?;
        unsafe {
            InitiateSystemShutdownExW(
                PCWSTR::null(),
                PCWSTR::null(),
                0,
                false,
                true,
                SHTDN_REASON_FLAG_PLANNED
                    | SHTDN_REASON_MAJOR_OPERATINGSYSTEM
                    | SHTDN_REASON_MINOR_MAINTENANCE,
            )?
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zhidie_relogon_worker_retries_with_bounded_delay() {
        assert_eq!(worker_retry_seconds(0), 1);
        assert_eq!(worker_retry_seconds(1), 2);
        assert_eq!(worker_retry_seconds(16), 30);
        assert_eq!(worker_retry_seconds(30), 30);
    }

    #[test]
    fn zhidie_relogon_only_starts_a_fresh_assignment() {
        assert!(assignment_is_fresh(Some(100.0), 100.0));
        assert!(assignment_is_fresh(Some(100.0), 130.0));
        assert!(!assignment_is_fresh(Some(100.0), 130.01));
        assert!(!assignment_is_fresh(Some(100.0), 99.99));
        assert!(!assignment_is_fresh(None, 100.0));
    }

    #[test]
    fn zhidie_handover_timestamp_roundtrips_through_json() {
        let mut seed = 0x5eed_u64;
        for i in 0..4096 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let seconds = 1_000_000_000 + (seed >> 32) % 1_147_483_648;
            let scale = if i % 2 == 0 { 1_000_000 } else { 10_000_000 };
            let fraction = 1 + seed % (scale - 1);
            let time = seconds as f64 + fraction as f64 / scale as f64;
            let json = serde_json::to_string(&time).unwrap();
            let parsed: f64 = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed.to_bits(), time.to_bits(), "{json}");
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(value.as_f64().unwrap().to_bits(), time.to_bits(), "{json}");
            assert_eq!(serde_json::to_string(&value).unwrap(), json);
        }
    }

    #[test]
    fn zhidie_handover_requires_all_logons_strictly_after_the_cutoff() {
        assert!(handover_ready([], 10.0));
        assert!(handover_ready([Some(10.01), Some(11.0)], 10.0));
        assert!(!handover_ready([Some(10.0), Some(11.0)], 10.0));
        assert!(!handover_ready([Some(9.0), Some(11.0)], 10.0));
        assert!(!handover_ready([Some(11.0), None], 10.0));
    }

    #[test]
    fn zhidie_relogon_selects_the_windows_login_method() {
        assert_eq!(login_method(true, true, false), LoginMethod::AutoLogon);
        assert_eq!(login_method(true, false, false), LoginMethod::Restart);
        assert_eq!(login_method(false, false, true), LoginMethod::Restart);
        assert_eq!(login_method(false, false, false), LoginMethod::Manual);
        assert_eq!(login_method(false, true, false), LoginMethod::Manual);
    }

    #[test]
    fn zhidie_relogon_grants_one_login_window_after_restart() {
        let waiting = wait_after_restart(600.0);
        assert_eq!(relogon_result(&waiting, 0.0, 601.0, Some(&[])), None);
        assert_eq!(
            relogon_result(&waiting, 0.0, 899.0, Some(&[Some(898.0)])),
            Some(Phase::Done)
        );
        assert_eq!(
            relogon_result(&waiting, 0.0, 900.0, Some(&[])),
            Some(Phase::Failed(NO_LOGIN.into()))
        );
    }

    #[test]
    fn zhidie_relogon_reports_results_after_the_action_and_waits_for_login() {
        let waiting = Phase::Waiting { until: 320.0 };
        assert_eq!(
            relogon_result(
                &Phase::LoggingOff { until: 320.0 },
                10.0,
                20.0,
                Some(&[Some(12.0)])
            ),
            None
        );
        assert_eq!(
            relogon_result(
                &Phase::Restarting { until: 320.0 },
                10.0,
                20.0,
                Some(&[Some(12.0)])
            ),
            None
        );
        assert_eq!(
            relogon_result(&waiting, 10.0, 20.0, Some(&[Some(12.0)])),
            Some(Phase::Done)
        );
        assert_eq!(relogon_result(&waiting, 10.0, 20.0, Some(&[])), None);
        assert_eq!(
            relogon_result(&waiting, 10.0, 320.0, Some(&[])),
            Some(Phase::Failed(
                "已注销，但没能自动登录：请先删掉上一位客户设的 Windows 密码，或远程进去手动登录一次".into()
            ))
        );
        assert_eq!(
            relogon_result(&waiting, 10.0, 320.0, Some(&[Some(12.0), Some(10.0)])),
            Some(Phase::Failed(
                "有桌面会话没能注销，请远程进去手动注销".into()
            ))
        );
        assert_eq!(
            relogon_result(&waiting, 10.0, 320.0, Some(&[None])),
            Some(Phase::Failed(OLD_SESSION.into()))
        );
        assert_eq!(
            relogon_result(&waiting, 10.0, 320.0, None),
            Some(Phase::Failed(OLD_SESSION.into()))
        );
    }

    #[test]
    fn zhidie_filetime_converts_to_unix_seconds_with_subseconds() {
        assert_eq!(filetime_to_unix(116_444_736_000_000_000), Some(0.0));
        assert_eq!(filetime_to_unix(116_444_736_015_000_000), Some(1.5));
        assert_eq!(filetime_to_unix(116_444_735_990_000_000), Some(-1.0));
        assert_eq!(filetime_to_unix(0), None);
    }
}
