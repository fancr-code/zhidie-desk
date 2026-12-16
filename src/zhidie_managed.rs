// 知迭云电脑 managed hosts: binding a cloud PC to the rental platform.
//
// Only the host build (知迭云电脑被控端, conn-type incoming, res/zhidie/brand-host.json) can bind,
// and nothing runs until a staff member binds it with a one-time code from the platform.
// The customer client never contacts the platform. A bound host gets a random permanent
// password that nobody sees; only sha256(password + salt), the same value a controller stores
// after "remember password", is reported, so the platform can put it in a customer's address book.

use std::{
    sync::{Condvar, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use hbb_common::{
    anyhow::anyhow,
    bail,
    config::{self, Config},
    log,
    sodiumoxide::base64,
    ResultType,
};

pub(super) const OPT_TOKEN: &str = "zhidie-device-token";
const OPT_NAME: &str = "zhidie-device-name";
const OPT_DEADLINE: &str = "zhidie-lease-deadline";
const OPT_DEBUG_H1: &str = "zhidie-debug-h1";
const OPT_SUPPORT_ALLOW: &str = "zhidie-support-allow";
#[cfg(windows)]
const OPT_UPDATE_ATTEMPT: &str = "zhidie-update-attempt";
const OPT_LEASE_ACTIVE: &str = "zhidie-lease-active";
const OPT_ROTATED: &str = "zhidie-rotation-pending";
const OPT_BOUND: &str = "zhidie-device-bound";
const OPT_DEBUG_CONFIGURED: &str = "zhidie-debug-configured";
const ENROLL_PATH: &str = "/zhidie/enroll";
#[cfg(windows)]
const OPT_WEBSOCKET: &str = "allow-websocket";
#[cfg(target_os = "macos")]
const OPT_DIRECT_HOSTS: &str = "zhidie-direct-hosts";
const PASSWORD_LEN: usize = 24;
const HEARTBEAT: Duration = Duration::from_secs(300);
#[cfg(any(windows, test))]
const LAN_DEBUG_TTL: Duration = Duration::from_secs(300);
#[cfg(any(windows, test))]
mod host_manual_update;

#[cfg(windows)]
pub(crate) use host_manual_update::request as host_update_request;
#[cfg(windows)]
pub(crate) use host_manual_update::run_elevated_install as host_update_run_elevated_install;
// Nested acquisition order: ENROLL_LOCK -> LEASE_LOCK -> DEVICE_KEY_LOCK.
// Request signing releases DEVICE_KEY_LOCK before enrollment takes LEASE_LOCK.
static ENROLL_LOCK: Mutex<()> = Mutex::new(());
static LEASE_LOCK: Mutex<()> = Mutex::new(());
static OTP: Mutex<OneTimePasswords> = Mutex::new(OneTimePasswords {
    entries: Vec::new(),
    used: Vec::new(),
});

#[derive(Default)]
struct PrivacyConnections {
    lease: String,
    auth: std::collections::HashMap<i32, (String, String)>,
    active: std::collections::HashMap<i32, serde_json::Value>,
}
static PRIVACY_CONNECTIONS: std::sync::OnceLock<Mutex<PrivacyConnections>> = std::sync::OnceLock::new();
static PRIVACY_PENDING: Mutex<()> = Mutex::new(());

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct PrivacyStore {
    pub(super) lease: String,
    entries: Vec<serde_json::Value>,
    #[cfg(any(windows, test))]
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    agent_debug: serde_json::Value,
    #[cfg(any(windows, test))]
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    lan_debug_at: serde_json::Value,
}
static PRIVACY_STORE: std::sync::OnceLock<Mutex<PrivacyStore>> = std::sync::OnceLock::new();

#[cfg(windows)]
fn privacy_store_file() -> ResultType<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    if !crate::is_server() || !crate::platform::is_root() { bail!("privacy storage requires SYSTEM service"); }
    protect_device_key_directory()?;
    let path = device_key_path().with_file_name("privacy.json");
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true)
        .access_mode(0xc00e_0000).share_mode(0).custom_flags(0x0020_0000).open(path)?;
    check_device_key_file(&file)?;
    device_key_file_security(&file, true)?;
    Ok(file)
}

fn privacy_store() -> &'static Mutex<PrivacyStore> {
    PRIVACY_STORE.get_or_init(|| {
        let mut store = PrivacyStore::default();
        #[cfg(windows)]
        if crate::is_server() && crate::platform::is_root() {
            let loaded = (|| -> ResultType<PrivacyStore> {
                use std::io::Read;
                let file = privacy_store_file()?;
                if file.metadata()?.len() == 0 { return Ok(PrivacyStore::default()); }
                let mut bytes = Vec::new();
                file.take(262145).read_to_end(&mut bytes)?;
                Ok(serde_json::from_slice(&bytes)?)
            })();
            match loaded {
                Ok(value) => store = value,
                Err(error) => log::warn!("zhidie privacy storage unavailable: {error}"),
            }
        }
        Mutex::new(store)
    })
}

fn privacy_store_save(store: &PrivacyStore) {
    #[cfg(windows)]
    if crate::is_server() && crate::platform::is_root() {
        let saved = (|| -> ResultType<()> {
            use std::io::Write;
            let mut file = privacy_store_file()?;
            let bytes = serde_json::to_vec(store)?;
            file.write_all(&bytes)?;
            file.set_len(bytes.len() as u64)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(error) = saved {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie privacy storage: {error}");
        }
    }
    #[cfg(not(windows))]
    let _ = store;
}

fn privacy_pending_save(entries: Vec<serde_json::Value>) {
    let mut store = privacy_store().lock().unwrap();
    store.entries = entries;
    privacy_store_save(&store);
}

fn privacy_connections() -> &'static Mutex<PrivacyConnections> {
    PRIVACY_CONNECTIONS.get_or_init(|| Mutex::new(PrivacyConnections {
        lease: privacy_store().lock().unwrap().lease.clone(), ..Default::default()
    }))
}

fn privacy_pending() -> Vec<serde_json::Value> {
    privacy_store().lock().unwrap().entries.clone()
}

fn privacy_batch(entries: &[serde_json::Value]) -> Vec<serde_json::Value> {
    entries.iter().take(10).cloned().collect()
}

fn acknowledge_privacy(entries: &mut Vec<serde_json::Value>, batch: &[serde_json::Value]) -> bool {
    if batch.is_empty() { return false; }
    let before = entries.len();
    // An end recorded during the request must survive the acknowledgement of its start.
    entries.retain(|entry| !batch.contains(entry));
    entries.len() != before
}

#[cfg(windows)]
pub(crate) fn privacy_lease_matches(lease: &str) -> bool {
    crate::is_server() && !lease.is_empty() && privacy_store().lock().unwrap().lease == lease
}

#[cfg(windows)]
pub(super) fn with_agent_privacy_lease<T>(
    matches: impl FnOnce(&str) -> bool,
    publish: impl FnOnce(&PrivacyStore) -> T,
) -> Option<T> {
    let store = privacy_store().lock().unwrap();
    (crate::is_server() && matches(&store.lease)).then(|| publish(&store))
}

#[cfg(windows)]
pub(super) fn with_agent_lease_state<T>(action: impl FnOnce(&PrivacyStore) -> T) -> T {
    let _guard = LEASE_LOCK.lock().unwrap();
    action(&privacy_store().lock().unwrap())
}

fn privacy_enqueue(entry: serde_json::Value) {
    // Called from Connection::drop too, which may run outside a Tokio runtime.
    if std::thread::Builder::new().name("zhidie-privacy-report".into()).spawn(move || {
        let _guard = PRIVACY_PENDING.lock().unwrap();
        let mut entries = privacy_pending();
        if entry["end_ms"].is_null() && entries.iter().any(|old|
            old["session"] == entry["session"] && !old["end_ms"].is_null()) { return; }
        entries.retain(|old| old["session"] != entry["session"]);
        if entries.len() >= 256 {
            entries.remove(0);
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie privacy: connection report queue full");
        }
        entries.push(entry);
        privacy_pending_save(entries);
    }).is_err() {
        hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie privacy: cannot start report worker");
    }
}

pub fn privacy_connection_auth(id: i32, auth: &str, otp_h1: &[u8]) {
    #[cfg(windows)]
    if !crate::is_server() { return; }
    if !device_bound() { return; }
    let ticket = if auth == "link" {
        base64::encode(otp_h1, base64::Variant::Original).chars().take(12).collect()
    } else { String::new() };
    privacy_connections().lock().unwrap().auth.insert(id, (auth.to_owned(), ticket));
}

pub fn privacy_connection_start(id: i32, peer: &str) {
    #[cfg(windows)]
    if !crate::is_server() { return; }
    if !device_bound() { return; }
    let mut connections = privacy_connections().lock().unwrap();
    if connections.active.contains_key(&id) { return; }
    let (auth, ticket) = connections.auth.remove(&id).unwrap_or_else(|| ("unknown".into(), String::new()));
    if connections.lease.len() != 32 { return; }
    let peer = if peer.trim().is_empty() || peer.trim() != peer || peer.len() > 64 { "未知对端" } else { peer };
    let entry = serde_json::json!({"session":uuid::Uuid::new_v4().simple().to_string(), "lease":connections.lease,
        "peer_id":peer,"auth":auth,"ticket":ticket,"start_ms":(now_seconds()*1000.0) as u64,"end_ms":null});
    connections.active.insert(id, entry.clone());
    drop(connections);
    privacy_enqueue(entry);
}

pub fn privacy_connection_end(id: i32) {
    #[cfg(windows)]
    if !crate::is_server() { return; }
    let mut connections = privacy_connections().lock().unwrap();
    connections.auth.remove(&id);
    let Some(mut entry) = connections.active.remove(&id) else { return; };
    entry["end_ms"] = serde_json::json!(((now_seconds()*1000.0) as u64).max(entry["start_ms"].as_u64().unwrap_or(0)));
    drop(connections);
    privacy_enqueue(entry);
}
#[cfg(windows)]
static UPDATE_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(windows)]
static AUTO_UPDATE_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(windows)]
static AUTO_UPDATE_OFFER: Mutex<Option<(UpdateConfirmation, HostUpdate)>> = Mutex::new(None);
#[cfg(windows)]
static AUTO_UPDATE_RETRY: Mutex<Option<(u64, Instant)>> = Mutex::new(None);
#[cfg(windows)]
static DEVICE_KEY_LOCK: Mutex<DeviceKeyHeld> = Mutex::new(DeviceKeyHeld(()));
/// Proof that DEVICE_KEY_LOCK is held: only the lock hands out a `&mut DeviceKeyHeld`, so every
/// function that reads, creates or deletes the key file takes one.
#[cfg(windows)]
struct DeviceKeyHeld(());
#[cfg(windows)]
static DEVICE_CLOCK_OFFSET: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
#[cfg(windows)]
const OPT_SUPPORT_REQUEST: &str = "zhidie-support-request";
#[cfg(windows)]
const OPT_SUPPORT_REPLY: &str = "zhidie-support-reply";

#[cfg(any(windows, test))]
fn device_signing_message(path: &str, ts: &str, nonce: &str, body: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("zhidie-dev-v1\n{path}\n{ts}\n{nonce}\n{:x}", Sha256::digest(body))
}

#[cfg(any(windows, test))]
fn device_clock_offset(status: u16, value: &serde_json::Value, local_now: i64) -> Option<i64> {
    if status != 401 || value["error"].as_str() != Some("clock") {
        return None;
    }
    value["now"].as_i64().filter(|now| *now >= 0)?.checked_sub(local_now)
}

#[cfg(any(windows, test))]
fn device_timestamp(local_now: i64, offset: i64) -> Option<i64> {
    local_now.checked_add(offset).filter(|now| *now >= 0)
}

#[cfg(test)]
mod device_signature_tests {
    use super::{device_clock_offset, device_signing_message, device_timestamp, enroll_body, password_hash, platform_request_path};

    #[test]
    fn zhidie_enroll_body_and_signature_use_enroll_path() {
        let body = enroll_body("binding-code", "云电脑", "123456789", "password", "salt", "current-token", "uuid", "hostname");
        assert_eq!(body["code"], "binding-code");
        assert_eq!(body["name"], "云电脑");
        assert_eq!(body["id"], "123456789");
        assert_eq!(body["token"], "current-token");
        assert_eq!(body["hash"], password_hash("password", "salt"));
        assert_eq!(body["salt"], "salt");
        assert_eq!(body["uuid"], "uuid");
        assert_eq!(body["hostname"], "hostname");
        assert!(body.get("password").is_none());
        let path = platform_request_path("enroll");
        assert_eq!(path, "/zhidie/enroll");
        let bytes = serde_json::to_vec(&body).unwrap();
        let message = device_signing_message(&path, "1700000000", "nonce-one", &bytes);
        assert!(message.starts_with("zhidie-dev-v1\n/zhidie/enroll\n"));
        assert_ne!(message, device_signing_message(&path, "1700000000", "nonce-two", &bytes));
    }

    #[test]
    fn device_message_binds_path_time_nonce_and_raw_body() {
        let message = device_signing_message("/zhidie/heartbeat", "1700000000", "AA", b"{}");
        assert_eq!(message, "zhidie-dev-v1\n/zhidie/heartbeat\n1700000000\nAA\n44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a");
        assert_ne!(message, device_signing_message("/zhidie/kicked", "1700000000", "AA", b"{}"));
        assert_ne!(message, device_signing_message("/zhidie/heartbeat", "1700000001", "AA", b"{}"));
        assert_ne!(message, device_signing_message("/zhidie/heartbeat", "1700000000", "AB", b"{}"));
        assert_ne!(message, device_signing_message("/zhidie/heartbeat", "1700000000", "AA", b"{ }"));
    }

    #[test]
    fn device_clock_correction_uses_server_time_in_both_directions() {
        let value = serde_json::json!({"error": "clock", "now": 1700000000});
        for local in [1699990000, 1700010000] {
            let offset = device_clock_offset(401, &value, local).unwrap();
            assert_eq!(device_timestamp(local, offset), Some(1700000000));
            assert_eq!(device_timestamp(local + 5, offset), Some(1700000005));
        }
    }

    #[test]
    fn device_clock_ignores_other_errors_and_invalid_time() {
        for (status, value) in [
            (200, serde_json::json!({"error": "clock", "now": 500})),
            (401, serde_json::json!({"error": "signature", "now": 500})),
            (401, serde_json::json!({"error": "clock"})),
            (401, serde_json::json!({"error": "clock", "now": "500"})),
            (401, serde_json::json!({"error": "clock", "now": -1})),
        ] {
            assert_eq!(device_clock_offset(status, &value, 1000), None);
        }
        assert_eq!(device_clock_offset(401, &serde_json::json!({"error": "clock", "now": i64::MAX}), -1), None);
        assert_eq!(device_timestamp(i64::MAX, 1), None);
        assert_eq!(device_timestamp(1, -2), None);
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceKeyCheckFailure {
    Storage,
    UnsafeFile,
    Permissions,
    Dpapi,
    SeedLength,
}

#[cfg(any(windows, test))]
fn device_key_should_regenerate(
    missing: bool,
    binding_matches: Option<bool>,
    failure: Option<DeviceKeyCheckFailure>,
) -> bool {
    if matches!(failure, Some(DeviceKeyCheckFailure::Storage | DeviceKeyCheckFailure::UnsafeFile)) {
        return false;
    }
    missing || binding_matches == Some(false)
}

#[cfg(any(windows, test))]
const DEVICE_KEY_TRANSITION: &[u8] = b"zhidie-key-v2\0";

#[cfg(any(windows, test))]
fn device_key_binding_matches(stored: &[u8; 32], encrypted: &mut Vec<u8>, binding: &[u8]) -> bool {
    let mut matches = stored.as_slice() == binding;
    let end = DEVICE_KEY_TRANSITION.len() + 32;
    if encrypted.starts_with(DEVICE_KEY_TRANSITION) && encrypted.len() >= end {
        matches |= &encrypted[DEVICE_KEY_TRANSITION.len()..end] == binding;
        drop(encrypted.drain(..end));
    }
    matches
}

#[cfg(test)]
mod device_key_tests {
    use super::{device_key_binding_matches, device_key_should_regenerate, DeviceKeyCheckFailure,
        DEVICE_KEY_TRANSITION};

    #[test]
    fn device_key_transition_survives_interrupted_token_store() {
        use hbb_common::sodiumoxide::{self, crypto::sign};

        sodiumoxide::init().unwrap();
        let old = [1u8; 32];
        let new = [2u8; 32];
        let seed = [7u8; 32];
        let (registered, _) = sign::keypair_from_seed(&sign::Seed::from_slice(&seed).unwrap());
        let pending = [DEVICE_KEY_TRANSITION, new.as_slice(), seed.as_slice()].concat();
        // Before replacement, after replacement but before token persistence, and after persistence.
        for (stored, token) in [(seed.to_vec(), old), (pending.clone(), old), (pending, new)] {
            let mut encrypted = stored;
            let matches = device_key_binding_matches(&old, &mut encrypted, &token);
            assert!(matches);
            assert!(!device_key_should_regenerate(false, Some(matches), None));
            assert_eq!(encrypted.as_slice(), seed.as_slice());
            let (_, secret) = sign::keypair_from_seed(&sign::Seed::from_slice(&encrypted).unwrap());
            let signature = sign::sign_detached(b"retry or heartbeat", &secret);
            assert!(sign::verify_detached(&signature, b"retry or heartbeat", &registered));
        }
    }

    #[test]
    fn device_key_transition_still_regenerates_for_an_unrelated_token() {
        let mut encrypted = [DEVICE_KEY_TRANSITION, [2u8; 32].as_slice(), b"seed"].concat();
        let matches = device_key_binding_matches(&[1u8; 32], &mut encrypted, &[3u8; 32]);
        assert!(device_key_should_regenerate(false, Some(matches), None));
    }

    #[test]
    fn device_key_generation_requires_missing_file_or_changed_binding() {
        assert!(device_key_should_regenerate(true, None, None));
        assert!(device_key_should_regenerate(false, Some(false), None));
        assert!(!device_key_should_regenerate(false, Some(true), None));
        assert!(!device_key_should_regenerate(false, None, None));
    }

    #[test]
    fn device_key_check_failures_keep_existing_key() {
        for failure in [
            DeviceKeyCheckFailure::Storage, DeviceKeyCheckFailure::UnsafeFile,
            DeviceKeyCheckFailure::Permissions, DeviceKeyCheckFailure::Dpapi,
            DeviceKeyCheckFailure::SeedLength,
        ] {
            for binding_matches in [None, Some(true)] {
                assert!(!device_key_should_regenerate(false, binding_matches, Some(failure)));
            }
        }
        for failure in [DeviceKeyCheckFailure::Storage, DeviceKeyCheckFailure::UnsafeFile] {
            assert!(!device_key_should_regenerate(false, Some(false), Some(failure)));
        }
    }

    #[test]
    fn device_key_rebinding_ignores_stale_key_checks() {
        for failure in [
            DeviceKeyCheckFailure::Permissions, DeviceKeyCheckFailure::Dpapi,
            DeviceKeyCheckFailure::SeedLength,
        ] {
            assert!(device_key_should_regenerate(false, Some(false), Some(failure)));
        }
    }
}

#[cfg(windows)]
fn device_key_path() -> std::path::PathBuf {
    Config::path("zhidie-device-key").join("ed25519.dpapi")
}

#[cfg(windows)]
fn protect_device_key_directory() -> ResultType<()> {
    use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
    use windows::{
        core::{w, Owned, PCWSTR},
        Win32::{
            Foundation::{ERROR_ALREADY_EXISTS, HLOCAL},
            Security::{
                Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
                SetFileSecurityW, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
                PROTECTED_DACL_SECURITY_INFORMATION,
                PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
            },
            Storage::FileSystem::CreateDirectoryW,
        },
    };

    let path = device_key_path();
    let directory = path.parent().ok_or_else(|| anyhow!("invalid device key directory"))?;
    std::fs::create_dir_all(directory.parent().ok_or_else(|| anyhow!("invalid service config directory"))?)?;
    let wide: Vec<u16> = directory.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("O:SYD:P(A;OICI;FA;;;SY)"), SDDL_REVISION_1, &mut descriptor, None,
        )?;
        let _descriptor = Owned::new(HLOCAL(descriptor.0));
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        if let Err(error) = CreateDirectoryW(PCWSTR(wide.as_ptr()), Some(&attributes)) {
            if error.code() != windows::core::HRESULT::from_win32(ERROR_ALREADY_EXISTS.0) {
                return Err(error.into());
            }
        }
        if std::fs::symlink_metadata(directory)?.file_attributes() & 0x400 != 0 {
            bail!("device key directory is a reparse point");
        }
        if !SetFileSecurityW(PCWSTR(wide.as_ptr()),
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION
                | PROTECTED_DACL_SECURITY_INFORMATION, descriptor).as_bool()
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn check_device_key_file(file: &std::fs::File) -> ResultType<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        },
    };
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut information) }?;
    if information.dwFileAttributes
        & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY).0 != 0
        || information.nNumberOfLinks != 1
    {
        bail!("device key file is not a regular, unlinked file");
    }
    Ok(())
}

#[cfg(windows)]
fn device_key_file_security(file: &std::fs::File, protect: bool) -> ResultType<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::{
        core::{w, Owned},
        Win32::{
            Foundation::{HANDLE, HLOCAL},
            Security::{
                Authorization::{
                    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
                    SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
                },
                GetAce, GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
                IsWellKnownSid,
                ACCESS_ALLOWED_ACE, ACE_HEADER, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
                PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
                SE_DACL_PROTECTED, WinLocalSystemSid,
            },
            Storage::FileSystem::FILE_ALL_ACCESS,
        },
    };
    let handle = HANDLE(file.as_raw_handle());
    if protect {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                w!("O:SYD:P(A;;FA;;;SY)"), SDDL_REVISION_1, &mut descriptor, None,
            )?;
            let _descriptor = Owned::new(HLOCAL(descriptor.0));
            let mut present = Default::default();
            let mut defaulted = Default::default();
            let mut dacl = std::ptr::null_mut();
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)?;
            if !present.as_bool() || dacl.is_null() {
                bail!("device key security descriptor has no DACL");
            }
            let mut owner = PSID::default();
            GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted)?;
            SetSecurityInfo(handle, SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                Some(owner), None, Some(dacl), None).ok()?;
        }
    }
    let mut owner = PSID::default();
    let mut dacl = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        GetSecurityInfo(handle, SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner), None, Some(&mut dacl), None, Some(&mut descriptor)).ok()?;
        let _descriptor = Owned::new(HLOCAL(descriptor.0));
        let mut control = 0;
        let mut revision = 0;
        GetSecurityDescriptorControl(descriptor, &mut control, &mut revision)?;
        if owner.0.is_null() || !IsWellKnownSid(owner, WinLocalSystemSid).as_bool()
            || dacl.is_null() || (*dacl).AceCount != 1 || control & SE_DACL_PROTECTED.0 == 0
        {
            bail!("device key file is not SYSTEM-owned with a protected exclusive DACL");
        }
        let mut entry = std::ptr::null_mut();
        GetAce(dacl, 0, &mut entry)?;
        let header = &*(entry as *const ACE_HEADER);
        if header.AceType != 0 || header.AceFlags != 0
            || usize::from(header.AceSize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>()
        {
            bail!("unexpected device key access rule");
        }
        let ace = &*(entry as *const ACCESS_ALLOWED_ACE);
        let sid = PSID(std::ptr::addr_of!(ace.SidStart) as *mut std::ffi::c_void);
        if ace.Mask != FILE_ALL_ACCESS.0 || !IsWellKnownSid(sid, WinLocalSystemSid).as_bool() {
            bail!("device key access is not exclusive to SYSTEM");
        }
    }
    Ok(())
}

#[cfg(windows)]
fn device_dpapi(data: &mut [u8], encrypt: bool) -> ResultType<Vec<u8>> {
    use hbb_common::sodiumoxide::utils;
    use winapi::um::{
        dpapi::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN},
        wincrypt::DATA_BLOB,
    };
    let mut input = DATA_BLOB { cbData: u32::try_from(data.len())?, pbData: data.as_mut_ptr() };
    let mut output = DATA_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    unsafe {
        let ok = if encrypt {
            CryptProtectData(&mut input, std::ptr::null(), std::ptr::null_mut(),
                std::ptr::null_mut(), std::ptr::null_mut(),
                CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        } else {
            CryptUnprotectData(&mut input, std::ptr::null_mut(), std::ptr::null_mut(),
                std::ptr::null_mut(), std::ptr::null_mut(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let _allocation = windows::core::Owned::new(windows::Win32::Foundation::HLOCAL(output.pbData as _));
        let bytes = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = bytes.to_vec();
        utils::memzero(bytes);
        Ok(result)
    }
}

#[cfg(windows)]
fn device_sign(path: &str, body: &[u8], token: &str) -> ResultType<reqwest::header::HeaderMap> {
    if !crate::is_server() || !crate::platform::is_root() {
        bail!("device signing requires the SYSTEM server process");
    }
    let mut held = DEVICE_KEY_LOCK.lock().unwrap();
    device_sign_locked(&mut held, path, body, token)
}

#[cfg(windows)]
fn device_sign_locked(_held: &mut DeviceKeyHeld, path: &str, body: &[u8], token: &str)
    -> ResultType<reqwest::header::HeaderMap>
{
    use hbb_common::sodiumoxide::{self, crypto::{hash::sha256, sign}, randombytes, utils};
    use reqwest::header::{HeaderMap, HeaderValue};
    use std::{
        io::{Read, Write},
        os::windows::fs::{MetadataExt, OpenOptionsExt},
        sync::atomic::Ordering,
    };
    use windows::Win32::{
        Foundation::GENERIC_WRITE,
        Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, READ_CONTROL, WRITE_DAC, WRITE_OWNER},
    };

    if !crate::is_server() || !crate::platform::is_root() {
        bail!("device signing requires the SYSTEM server process");
    }
    sodiumoxide::init().map_err(|_| anyhow!("device signature initialization failed"))?;
    if Config::get_option(OPT_TOKEN) != token {
        bail!("device binding changed before signing");
    }
    protect_device_key_directory()?;
    let key_path = device_key_path();
    let binding = sha256::hash(token.as_bytes());
    let mut missing = false;
    let mut binding_matches = None;
    let loaded = (|| -> Result<Vec<u8>, (DeviceKeyCheckFailure, hbb_common::anyhow::Error)> {
        let metadata = match std::fs::symlink_metadata(&key_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing = true;
                return Ok(Vec::new());
            }
            Err(error) => return Err((DeviceKeyCheckFailure::Storage, error.into())),
        };
        if metadata.file_attributes() & 0x400 != 0 {
            return Err((DeviceKeyCheckFailure::UnsafeFile, anyhow!("device key file is a reparse point")));
        }
        let mut file = std::fs::OpenOptions::new().read(true).share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&key_path)
            .map_err(|error| (DeviceKeyCheckFailure::Storage, error.into()))?;
        check_device_key_file(&file).map_err(|error| (DeviceKeyCheckFailure::UnsafeFile, error))?;
        let mut stored_binding = [0u8; 32];
        file.read_exact(&mut stored_binding)
            .map_err(|error| (DeviceKeyCheckFailure::Storage, error.into()))?;
        let mut encrypted = Vec::new();
        file.read_to_end(&mut encrypted)
            .map_err(|error| (DeviceKeyCheckFailure::Storage, error.into()))?;
        binding_matches = Some(device_key_binding_matches(&stored_binding, &mut encrypted, binding.as_ref()));
        // Rebinding must work even when the old key's ACL or DPAPI payload is damaged.
        if binding_matches == Some(false) {
            drop(file);
            std::fs::remove_file(&key_path)
                .map_err(|error| (DeviceKeyCheckFailure::Storage, error.into()))?;
            return Ok(Vec::new());
        }
        device_key_file_security(&file, false).map_err(|error| (DeviceKeyCheckFailure::Permissions,
            anyhow!("密钥存储权限被改动，需员工撤销后重新绑定: {error}")))?;
        let mut saved = device_dpapi(&mut encrypted, false)
            .map_err(|error| (DeviceKeyCheckFailure::Dpapi, error))?;
        if saved.len() != 32 {
            utils::memzero(&mut saved);
            return Err((DeviceKeyCheckFailure::SeedLength, anyhow!("invalid device signing seed length")));
        }
        Ok(saved)
    })();
    let regenerate = device_key_should_regenerate(missing, binding_matches,
        loaded.as_ref().err().map(|(failure, _)| *failure));
    let mut saved = loaded.map_err(|(failure, error)| {
        hbb_common::throttled_log!(Duration::from_secs(60), warn,
            "zhidie: device key storage check failed ({failure:?}); keeping existing key: {error}");
        error
    })?;
    if regenerate {
        utils::memzero(&mut saved);
        saved = randombytes::randombytes(32);
        let encrypted = device_dpapi(&mut saved, true);
        if let Err(error) = (|| -> ResultType<()> {
            let encrypted = encrypted?;
            let temporary = key_path.with_extension("new");
            match std::fs::symlink_metadata(&temporary) {
                Ok(metadata) => {
                    if metadata.file_attributes() & 0x400 != 0 {
                        bail!("temporary device key file is a reparse point");
                    }
                    let file = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES.0)
                        .share_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&temporary)?;
                    check_device_key_file(&file)?;
                    drop(file);
                    std::fs::remove_file(&temporary)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true)
                .access_mode(GENERIC_WRITE.0 | READ_CONTROL.0 | WRITE_DAC.0 | WRITE_OWNER.0)
                .share_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&temporary)?;
            device_key_file_security(&file, true)?;
            check_device_key_file(&file)?;
            file.write_all(binding.as_ref())?;
            file.write_all(&encrypted)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(temporary, &key_path)?;
            Ok(())
        })() {
            utils::memzero(&mut saved);
            return Err(error);
        }
    }
    let seed = sign::Seed::from_slice(&saved);
    utils::memzero(&mut saved);
    let seed = seed.ok_or_else(|| anyhow!("invalid device signing seed"))?;
    let (public, secret) = sign::keypair_from_seed(&seed);
    let ts = device_timestamp(now_seconds() as i64, DEVICE_CLOCK_OFFSET.load(Ordering::Relaxed))
        .ok_or_else(|| anyhow!("invalid device clock"))?.to_string();
    let nonce = base64::encode(randombytes::randombytes(16), base64::Variant::UrlSafeNoPadding);
    let message = device_signing_message(path, &ts, &nonce, body);
    let signature = sign::sign_detached(message.as_bytes(), &secret);
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("x-zhidie-ts", ts), ("x-zhidie-nonce", nonce),
        ("x-zhidie-pub", base64::encode(public.as_ref(), base64::Variant::Original)),
        ("x-zhidie-sig", base64::encode(signature.as_ref(), base64::Variant::Original)),
    ] {
        headers.insert(name, HeaderValue::from_str(&value)?);
    }
    Ok(headers)
}

#[cfg(windows)]
fn reset_device_key(token: &str) -> ResultType<()> {
    if !crate::is_server() || !crate::platform::is_root() {
        return Ok(());
    }
    // A reset reply can arrive late, after a re-enroll has registered this very key. Skip it
    // while an enroll runs (that enroll rebinds or replaces the key itself); if the reset still
    // applies afterwards, the next heartbeat repeats it. Order: ENROLL_LOCK -> DEVICE_KEY_LOCK.
    let _enroll = match ENROLL_LOCK.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            log::info!("zhidie: device key reset deferred while enrolling");
            return Ok(());
        }
    };
    let mut held = DEVICE_KEY_LOCK.lock().unwrap();
    remove_device_key_locked(&mut held, token)
}

#[cfg(windows)]
fn remove_device_key_locked(_held: &mut DeviceKeyHeld, token: &str) -> ResultType<()> {
    if Config::get_option(OPT_TOKEN) != token {
        return Ok(());
    }
    match std::fs::remove_file(device_key_path()) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            hbb_common::throttled_log!(Duration::from_secs(60), warn,
                "zhidie: failed to delete device key after platform reset: {error}");
            Err(error.into())
        }
        _ => Ok(()),
    }
}

#[cfg(windows)]
fn stage_device_key_binding(_held: &mut DeviceKeyHeld, current_token: &str, token: &str) -> ResultType<()> {
    use hbb_common::sodiumoxide::crypto::hash::sha256;
    use std::{io::{Read, Write}, os::windows::fs::{MetadataExt, OpenOptionsExt}};
    use windows::Win32::{
        Foundation::GENERIC_WRITE,
        Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, READ_CONTROL, WRITE_DAC, WRITE_OWNER},
    };

    let key_path = device_key_path();
    let mut file = std::fs::OpenOptions::new().read(true).share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&key_path)?;
    check_device_key_file(&file)?;
    device_key_file_security(&file, false)?;
    let mut binding = [0u8; 32];
    file.read_exact(&mut binding)?;
    let mut encrypted = Vec::new();
    file.read_to_end(&mut encrypted)?;
    let current_binding = sha256::hash(current_token.as_bytes());
    if !device_key_binding_matches(&binding, &mut encrypted, current_binding.as_ref()) {
        bail!("设备密钥绑定已变化，请联系客服");
    }
    drop(file);
    let temporary = key_path.with_extension("new");
    match std::fs::symlink_metadata(&temporary) {
        Ok(metadata) => {
            if metadata.file_attributes() & 0x400 != 0 {
                bail!("temporary device key file is a reparse point");
            }
            let file = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES.0)
                .share_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&temporary)?;
            check_device_key_file(&file)?;
            drop(file);
            std::fs::remove_file(&temporary)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true)
        .access_mode(GENERIC_WRITE.0 | READ_CONTROL.0 | WRITE_DAC.0 | WRITE_OWNER.0)
        .share_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&temporary)?;
    device_key_file_security(&file, true)?;
    check_device_key_file(&file)?;
    // Keep both bindings even after signing: Config::set_option cannot report persistence errors.
    file.write_all(current_binding.as_ref())?;
    file.write_all(DEVICE_KEY_TRANSITION)?;
    file.write_all(sha256::hash(token.as_bytes()).as_ref())?;
    file.write_all(&encrypted)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(temporary, &key_path)?;
    Ok(())
}

#[cfg(windows)]
fn ensure_device_token_persisted(token: &str) -> ResultType<()> {
    let stored: config::Config2 = match std::fs::read_to_string(config::Config2::file()) {
        Ok(contents) => hbb_common::toml::from_str(&contents)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(error) => return Err(error.into()),
    };
    if stored.options.get(OPT_TOKEN).map(String::as_str).unwrap_or_default() != token {
        bail!("设备凭据尚未保存，请重启服务后使用同一绑定码重试");
    }
    Ok(())
}

fn store_enrollment_token(current_token: &str, token: &str, reset: bool) -> ResultType<()> {
    #[cfg(windows)]
    let mut held = DEVICE_KEY_LOCK.lock().unwrap();
    if Config::get_option(OPT_TOKEN) != current_token {
        bail!("云电脑绑定已变化，请刷新后重试");
    }
    #[cfg(windows)]
    if reset {
        remove_device_key_locked(&mut held, current_token)?;
    } else {
        stage_device_key_binding(&mut held, current_token, token)?;
    }
    #[cfg(not(windows))]
    let _ = reset;
    #[cfg(windows)]
    if current_token != token {
        let mut store = privacy_store().lock().unwrap();
        if !store.agent_debug.is_null() {
            store.agent_debug = serde_json::Value::Null;
            store.lan_debug_at = serde_json::Value::Null;
            privacy_store_save(&store);
        }
    }
    #[cfg(target_os = "macos")]
    crate::zhidie_lan_host_mac::apply_binding(None);
    Config::set_option(OPT_TOKEN.to_owned(), token.to_owned());
    #[cfg(windows)]
    ensure_device_token_persisted(token)?;
    Ok(())
}

struct OneTimePassword {
    h1: Vec<u8>,
    prefix: String,
    until: f64,
}

struct OneTimePasswords {
    entries: Vec<OneTimePassword>,
    used: Vec<String>,
}

impl OneTimePasswords {
    fn replace(&mut self, value: &serde_json::Value, reported: &[String], now: f64) {
        self.entries = value.as_array().into_iter().flatten().filter_map(|entry| {
            let encoded = entry["h1"].as_str()?;
            let h1 = base64::decode(encoded, base64::Variant::Original).ok()?;
            let until = entry["until"].as_f64()?;
            let prefix = encoded.get(..12)?;
            if h1.len() != 32 || !until.is_finite() || until <= now
                || self.used.iter().any(|used| used == prefix)
            {
                return None;
            }
            Some(OneTimePassword { h1, prefix: prefix.to_owned(), until })
        }).collect();
        // Only acknowledge the request's snapshot; a password may be used while it is in flight.
        self.used.retain(|prefix| !reported.contains(prefix));
    }

    fn consume(&mut self, now: f64, mut verify: impl FnMut(&[u8]) -> bool) -> bool {
        self.entries.retain(|entry| entry.until > now);
        let Some(index) = self.entries.iter().position(|entry| verify(&entry.h1)) else {
            return false;
        };
        let entry = self.entries.remove(index);
        self.entries.retain(|other| other.prefix != entry.prefix);
        self.used.push(entry.prefix);
        true
    }
}

fn clear_otp() {
    OTP.lock().unwrap().entries.clear();
}

pub(super) fn build_number() -> u64 {
    option_env!("ZHIDIE_BUILD")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

#[cfg(any(windows, target_os = "macos", test))]
#[derive(Clone, PartialEq, serde::Deserialize)]
pub(super) struct HostUpdate {
    kind: String,
    pub(super) build: u64,
    pub(super) version: Option<String>,
    pub(super) sha256: String,
    pub(super) size: u64,
    pub(super) url: String,
    arch: Option<String>,
}

#[cfg(any(windows, test))]
impl HostUpdate {
    fn wanted(&self, current_build: u64) -> bool {
        #[cfg(windows)]
        let (arch, machine) = (crate::zhidie_arch::build_arch(), crate::zhidie_arch::machine());
        #[cfg(not(windows))]
        let (arch, machine) = ("x64", "x64");
        crate::zhidie_arch::host_update_wanted(self.build, self.arch.as_deref(), current_build, arch, machine)
    }
}

#[cfg(windows)]
fn verify_host_update_offer(value: &serde_json::Value) -> ResultType<HostUpdate> {
    let key = crate::zhidie_update::public_key(crate::zhidie_update::CLIENT_PUBKEY)
        .ok_or_else(|| anyhow!("invalid host update public key"))?;
    parse_signed_host_update(value, &key)
}

#[cfg(any(windows, test))]
fn parse_signed_host_update(
    value: &serde_json::Value,
    key: &hbb_common::sodiumoxide::crypto::sign::PublicKey,
) -> ResultType<HostUpdate> {
    parse_signed_host_update_kind(value, key, false)
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn verify_mac_host_update_offer(value: &serde_json::Value) -> ResultType<HostUpdate> {
    let key = crate::zhidie_update::public_key(crate::zhidie_update::CLIENT_PUBKEY)
        .ok_or_else(|| anyhow!("invalid host update public key"))?;
    parse_signed_host_update_kind(value, &key, true)
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn parse_signed_host_update_kind(
    value: &serde_json::Value,
    key: &hbb_common::sodiumoxide::crypto::sign::PublicKey,
    mac: bool,
) -> ResultType<HostUpdate> {
    let update: HostUpdate = serde_json::from_str(&verified_update_data(value, key)?)?;
    if update.kind != (if mac { "host-macos" } else { "host" })
        || (mac && (update.arch.as_deref() != Some("arm64") || update.version.is_none()
            || !url::Url::parse(&update.url).ok().is_some_and(|url| {
                url.host_str().is_some_and(|host| host.ends_with(".fancr.top"))
                    && url.path().rsplit('/').next().is_some_and(|filename| {
                        filename == format!("ZhidieHostMac-{}.dmg", update.build)
                    })
            })))
        || update.build == 0 || update.build > i64::MAX as u64
        || update.version.as_ref().is_some_and(|version| {
            version.len() > 64
                || !version.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                || !version.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        || update.size == 0 || update.size > 2 * 1024 * 1024 * 1024
        || update.sha256.len() != 64
        || !update.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || !valid_host_update_url(&update.url)
    {
        bail!("invalid signed host update fields");
    }
    Ok(update)
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn verified_update_data(
    value: &serde_json::Value,
    key: &hbb_common::sodiumoxide::crypto::sign::PublicKey,
) -> ResultType<String> {
    use hbb_common::sodiumoxide::{self, crypto::sign};

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        data: String,
        sig: String,
    }

    if serde_json::to_vec(value)?.len() > 64 * 1024 {
        bail!("host update envelope too large");
    }
    sodiumoxide::init().map_err(|_| anyhow!("host update signature initialization failed"))?;
    let envelope: Envelope = serde_json::from_value(value.clone())?;
    let signature = base64::decode(&envelope.sig, base64::Variant::Original)
        .map_err(|_| anyhow!("invalid host update signature encoding"))?;
    let signature = sign::Signature::from_bytes(&signature)
        .map_err(|_| anyhow!("invalid host update signature"))?;
    if !sign::verify_detached(&signature, envelope.data.as_bytes(), key) {
        bail!("host update signature verification failed");
    }
    Ok(envelope.data)
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn verify_host_download(update: &HostUpdate, size: u64, sha256: &str) -> ResultType<()> {
    if size != update.size || !sha256.eq_ignore_ascii_case(&update.sha256) {
        bail!("host update size or SHA256 mismatch");
    }
    Ok(())
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn valid_host_update_url(value: &str) -> bool {
    if !value.bytes().all(|b| b > 32 && b < 127) || value.contains('\\') {
        return false;
    }
    let Ok(parsed) = url::Url::parse(value) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    // Url removes an explicit :443; check the original authority as well.
    let authority = value.strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next());
    parsed.scheme() == "https"
        && (host == "fancr.top" || host.ends_with(".fancr.top"))
        && authority.map_or(false, |authority| authority.eq_ignore_ascii_case(host))
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.port().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn parse_host_update_attempt(value: &str, build: u64) -> Option<(f64, f64)> {
    let mut parts = value.split(':');
    if parts.next()?.parse::<u64>().ok()? != build {
        return None;
    }
    let due = parts.next()?.parse::<f64>().ok()?;
    // Old two-field values represent an attempt that already started.
    let attempted = match parts.next() {
        Some(at) => at.parse::<f64>().ok()?,
        None => due,
    };
    if parts.next().is_some() || !due.is_finite() || due < 0.0
        || !attempted.is_finite() || attempted < 0.0
    {
        return None;
    }
    Some((due, attempted))
}

#[cfg(any(windows, test))]
struct HostUpdateGuard<'a>(&'a std::sync::atomic::AtomicBool);

#[cfg(any(windows, test))]
impl<'a> HostUpdateGuard<'a> {
    fn acquire(running: &'a std::sync::atomic::AtomicBool) -> Option<Self> {
        use std::sync::atomic::Ordering::SeqCst;
        running.compare_exchange(false, true, SeqCst, SeqCst).ok()?;
        Some(Self(running))
    }
}

#[cfg(any(windows, test))]
impl Drop for HostUpdateGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(any(windows, test))]
fn claim_automatic_install(
    installing: &std::sync::atomic::AtomicBool,
    sessions_idle: bool,
) -> Option<HostUpdateGuard<'_>> {
    if !sessions_idle {
        return None;
    }
    HostUpdateGuard::acquire(installing)
}

#[cfg(any(windows, test))]
const UPDATE_COOLDOWN: Duration = Duration::from_secs(6 * 3600);

#[cfg(any(windows, test))]
fn update_delays((due, attempted): (f64, f64), now: f64) -> (Duration, Duration) {
    if attempted > 0.0 {
        let elapsed = (now - attempted).clamp(0.0, UPDATE_COOLDOWN.as_secs_f64());
        (Duration::ZERO, UPDATE_COOLDOWN.saturating_sub(Duration::from_secs_f64(elapsed)))
    } else {
        (Duration::from_secs_f64((due - now).clamp(0.0, 600.0)), Duration::ZERO)
    }
}

#[cfg(windows)]
fn automatic_offer(response: &serde_json::Value) -> Option<HostUpdate> {
    if response["revoked"] == true || (response.get("update").is_none() && response.get("update_signed").is_none()) {
        return None;
    }
    match verify_host_update_offer(&response["update_signed"]) {
        Ok(update) => update.wanted(build_number()).then_some(update),
        Err(_) => {
            hbb_common::throttled_log!(Duration::from_secs(3600), warn,
                "zhidie: missing or invalid signed host update offer");
            None
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateConfirmation {
    Idle,
    Waiting(Instant),
    Received(Instant),
}

#[cfg(any(windows, test))]
impl UpdateConfirmation {
    fn record(self, sent: Instant, received: Instant) -> Self {
        // A second heartbeat can arrive between polls. Keep the first fresh reply.
        match self {
            Self::Waiting(since) if sent >= since => Self::Received(received),
            _ => self,
        }
    }

    fn ready(self, since: Instant, now: Instant) -> Result<bool, &'static str> {
        let deadline = since + Duration::from_secs(60);
        if matches!(self, Self::Received(at) if at >= since && at < deadline) {
            Ok(true)
        } else if now >= deadline {
            Err("无法及时确认自动更新批次，请稍后重试")
        } else {
            Ok(false)
        }
    }
}

#[cfg(any(windows, test))]
fn automatic_offer_time(expected: &HostUpdate, current: Option<&(UpdateConfirmation, HostUpdate)>) -> Result<UpdateConfirmation, &'static str> {
    current.filter(|(_, offer)| offer == expected).map(|(confirmation, _)| *confirmation)
        .ok_or("自动更新已暂停或版本已变更")
}

#[cfg(windows)]
fn offer_host_update(update: HostUpdate, token: &str) {
    use hbb_common::rand::Rng;

    if !config::is_incoming_only() || Config::get_option(OPT_TOKEN) != token {
        return;
    }
    let Some(guard) = HostUpdateGuard::acquire(&AUTO_UPDATE_PENDING) else {
        return;
    };
    let wall = now_seconds();
    let now = Instant::now();
    let attempt = parse_host_update_attempt(&Config::get_option(OPT_UPDATE_ATTEMPT), update.build)
        .unwrap_or_else(|| (wall + hbb_common::rand::thread_rng().gen_range(0..=600_u64) as f64, 0.0));
    let (delay, cooldown) = update_delays(attempt, wall);
    if attempt.1 > wall {
        Config::set_option(OPT_UPDATE_ATTEMPT.to_owned(), format!("{}:{wall}:{wall}", update.build));
    }
    {
        // Restore wall-clock state only once per build. Later clock corrections cannot extend it.
        let mut retry = AUTO_UPDATE_RETRY.lock().unwrap();
        if !matches!(*retry, Some((build, _)) if build == update.build) {
            *retry = Some((update.build, now + cooldown));
        }
        if matches!(*retry, Some((_, until)) if now < until) {
            return;
        }
    }
    let due = wall + delay.as_secs_f64();
    let start_at = now + delay;
    // One option, including the pending deadline, survives restarts during jitter.
    Config::set_option(
        OPT_UPDATE_ATTEMPT.to_owned(),
        format!("{}:{due}:0", update.build),
    );
    let token = token.to_owned();
    if std::thread::Builder::new().name("zhidie-host-update-auto".into()).spawn(move || {
        let _guard = guard;
        let result = (|| -> Result<(), &'static str> {
            loop {
                if !config::is_incoming_only() || Config::get_option(OPT_TOKEN) != token {
                    return Err("host binding changed while waiting to download update");
                }
                automatic_offer_time(&update, AUTO_UPDATE_OFFER.lock().unwrap().as_ref())?;
                let left = start_at.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                std::thread::sleep(left.min(Duration::from_secs(5)));
            }
            if UPDATE_RUNNING.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(());
            }
            *AUTO_UPDATE_RETRY.lock().unwrap() = Some((update.build, Instant::now() + UPDATE_COOLDOWN));
            Config::set_option(
                OPT_UPDATE_ATTEMPT.to_owned(),
                format!("{}:{due}:{}", update.build, now_seconds()),
            );
            install_host_update(&update, &token, false)
        })();
        if let Err(e) = result {
            hbb_common::throttled_log!(Duration::from_secs(60), warn,
                "zhidie: host update {} failed: {e}", update.build);
        }
    }).is_err() {
        hbb_common::throttled_log!(Duration::from_secs(60), warn,
            "zhidie: cannot start automatic update, will retry on heartbeat");
    }
}

#[cfg(windows)]
fn install_host_update(update: &HostUpdate, token: &str, manual: bool) -> Result<(), &'static str> {
    use sha2::{Digest, Sha256};
    use std::{
        fs::OpenOptions,
        io::{Read, Seek, SeekFrom, Write},
    };

    let path = std::env::temp_dir().join(format!(
        "zhidie-host-{}-{}.exe",
        update.build,
        Config::get_auto_password(16)
    ));
    const DOWNLOAD_FAILED: &str = "下载更新失败或安装包校验不通过，请稍后重试";
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|_| DOWNLOAD_FAILED)?;
    let downloaded = (|| -> ResultType<()> {
        if !valid_host_update_url(&update.url) {
            bail!("invalid host update URL");
        }
        let download = (|| -> ResultType<()> {
            // Resumes with Range across dropped or slow connections; then size and hash over the file.
            let deadline = std::time::Instant::now() + Duration::from_secs(90 * 60);
            crate::zhidie_download::download(&strict_http_client()?, &update.url, update.size, &mut file,
                deadline, &mut |_, _| {})?;
            file.seek(SeekFrom::Start(0))?;
            let mut digest = Sha256::new();
            let size = std::io::copy(&mut (&mut file).take(update.size + 1), &mut DigestWriter(&mut digest))?;
            verify_host_download(update, size, &format!("{:x}", digest.finalize()))?;
            file.sync_all()?;
            Ok(())
        })();
        match download {
            Ok(()) => return Ok(()),
            Err(_) => {
                hbb_common::throttled_log!(Duration::from_secs(60), warn,
                    "zhidie: static host update download failed, using platform fallback");
                file.set_len(0)?;
                file.seek(SeekFrom::Start(0))?;
            }
        }
        let mut body = serde_json::json!({"id": Config::get_id(), "token": token});
        if manual {
            body["channel"] = serde_json::json!("stable");
            body["build"] = serde_json::json!(update.build);
        }
        let response = device_post(url::Url::parse(&platform_url("update/download"))?, &body, Duration::from_secs(1800))?;
        let mut response = response.error_for_status()?;
        if response.content_length().map_or(false, |size| size != update.size) {
            bail!("host update Content-Length mismatch");
        }
        let mut digest = Sha256::new();
        let mut size = 0_u64;
        let mut chunk = [0_u8; 64 * 1024];
        loop {
            let n = response.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            if size > update.size {
                bail!("host update exceeds expected size");
            }
            file.write_all(&chunk[..n])?;
            digest.update(&chunk[..n]);
        }
        verify_host_download(update, size, &format!("{:x}", digest.finalize()))?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    let mut auto_install = None;
    let mut cleanup_fence = None;
    let result = downloaded.map_err(|_| DOWNLOAD_FAILED).and_then(|()| {
        if manual {
            host_manual_update::recheck_offer(update, token)?;
            cleanup_fence = Some(crate::zhidie_jobs::fence_cleanup_for_update()?);
        }
        let mut confirm_after: Option<Instant> = None;
        loop {
            if !config::is_incoming_only() || Config::get_option(OPT_TOKEN) != token {
                return Err("设备绑定已变更，请重新检查更新");
            }
            if manual && crate::zhidie_jobs::cleanup_in_progress() {
                return Err("正在清理本机数据，请完成清理后再更新");
            }
            if manual {
                break;
            }
            let polled_at = Instant::now();
            let checked = automatic_offer_time(update, AUTO_UPDATE_OFFER.lock().unwrap().as_ref())?;
            let sessions_idle = crate::server::AUTHED_CONNS.lock().unwrap().is_empty();
            // A busy installer or cleanup fence invalidates the previous confirmation window.
            let previous = confirm_after.take();
            if let Some(guard) = claim_automatic_install(&UPDATE_RUNNING, sessions_idle) {
                if let Some(fence) = crate::zhidie_jobs::try_fence_cleanup_for_update()? {
                    // The manual check endpoint only describes stable releases. Ask the normal
                    // heartbeat for this device's rollout after download and session drain.
                    let since = previous.unwrap_or_else(|| {
                        let now = Instant::now();
                        if let Some((state, _)) = AUTO_UPDATE_OFFER.lock().unwrap().as_mut() {
                            *state = UpdateConfirmation::Waiting(now);
                        }
                        wake_agent_heartbeat();
                        now
                    });
                    confirm_after = Some(since);
                    if previous.is_some() && checked.ready(since, polled_at)?
                        && crate::server::AUTHED_CONNS.lock().unwrap().is_empty() {
                        automatic_offer_time(update, AUTO_UPDATE_OFFER.lock().unwrap().as_ref())?;
                        auto_install = Some(guard);
                        cleanup_fence = Some(fence);
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(5));
        }
        log::info!("zhidie: installing host build {}", update.build);
        crate::updater::update_new_version(false, &update.build.to_string(), &path, &update.sha256, cleanup_fence.as_ref())
            .ok_or("无法启动安装程序，请稍后重试")
    });
    crate::updater::remove_update_file(&path);
    let process = result?;
    // The shell also owns the file fence. Allow five extra minutes for its unpack stage.
    // If the service survives, even a zero exit did not complete the expected replacement.
    if unsafe { winapi::um::synchapi::WaitForSingleObject(process.0, 35 * 60 * 1000) }
        != winapi::um::winbase::WAIT_OBJECT_0 || check_host_installer_exit().is_err()
    {
        return Err("更新安装失败，尚未确认安装程序退出，请稍后重试");
    }
    Err("更新安装未完成，请稍后重试")
}

// Check after acquiring the file fence, including in a restarted service. A timed-out
// shell releases its file handle, but the installer keeps its own lifetime marker.
#[cfg(windows)]
pub(crate) fn check_host_installer_exit() -> std::io::Result<()> {
    use winapi::{shared::winerror::{ERROR_FILE_NOT_FOUND, ERROR_SHARING_VIOLATION},
        um::memoryapi::OpenFileMappingW};
    use windows::{core::w, Win32::System::Memory::FILE_MAP_READ};
    let handle = unsafe {
        OpenFileMappingW(FILE_MAP_READ.0, 0, w!("Global\\ZhidieHost-UpdateInstaller").as_ptr())
    };
    if handle.is_null() {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
            return Ok(());
        }
        return Err(error);
    }
    drop(base::platform::windows::RAIIHandle(handle));
    Err(std::io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION as i32))
}

#[cfg(windows)]
struct DigestWriter<'a>(&'a mut sha2::Sha256);

#[cfg(windows)]
impl std::io::Write for DigestWriter<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        sha2::Digest::update(self.0, data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod host_update_tests {
    use super::{automatic_offer_time, parse_host_update_attempt, parse_signed_host_update, update_delays,
        valid_host_update_url, verify_host_download, HostUpdate, UpdateConfirmation, UPDATE_COOLDOWN};
    use hbb_common::sodiumoxide::{self, base64, crypto::sign};
    use sha2::{Digest, Sha256};
    use std::time::{Duration, Instant};

    fn signed(data: &serde_json::Value, secret: &sign::SecretKey) -> serde_json::Value {
        let data = data.to_string();
        serde_json::json!({"sig": base64::encode(sign::sign_detached(data.as_bytes(), secret).as_ref(),
            base64::Variant::Original), "data": data})
    }

    fn host_data() -> serde_json::Value {
        serde_json::json!({"kind": "host", "build": 12, "size": 7,
            "sha256": format!("{:x}", Sha256::digest(b"MZ-test")),
            "url": "https://dl.fancr.top/zhidie/ZhidieHost-12.exe"})
    }

    #[test]
    fn signed_host_update_accepts_only_host_manifests() {
        sodiumoxide::init().unwrap();
        let (key, secret) = sign::gen_keypair();
        let mut data = host_data();
        let update = parse_signed_host_update(&signed(&data, &secret), &key).unwrap();
        assert_eq!(update.build, 12);
        assert_eq!(update.size, 7);
        assert_eq!(update.url, data["url"].as_str().unwrap());
        for kind in [serde_json::json!("client"), serde_json::Value::Null] {
            data["kind"] = kind;
            assert!(parse_signed_host_update(&signed(&data, &secret), &key).is_err());
        }
        data.as_object_mut().unwrap().remove("kind");
        assert!(parse_signed_host_update(&signed(&data, &secret), &key).is_err());
    }

    #[test]
    fn signed_host_update_rejects_tampering_and_bad_signatures() {
        sodiumoxide::init().unwrap();
        let (key, secret) = sign::gen_keypair();
        let data = host_data();
        let mut envelope = signed(&data, &secret);
        envelope["data"] = serde_json::json!(envelope["data"].as_str().unwrap().replace("12", "13"));
        assert!(parse_signed_host_update(&envelope, &key).is_err());
        let (_, other_secret) = sign::gen_keypair();
        assert!(parse_signed_host_update(&signed(&data, &other_secret), &key).is_err());
        envelope = signed(&data, &secret);
        envelope["sig"] = serde_json::json!("invalid");
        assert!(parse_signed_host_update(&envelope, &key).is_err());
        assert!(parse_signed_host_update(&data, &key).is_err());
        assert!(parse_signed_host_update(&serde_json::Value::Null, &key).is_err());
    }

    #[test]
    fn host_download_must_match_signed_size_and_hash() {
        sodiumoxide::init().unwrap();
        let (key, secret) = sign::gen_keypair();
        let update = parse_signed_host_update(&signed(&host_data(), &secret), &key).unwrap();
        let digest = format!("{:x}", Sha256::digest(b"MZ-test"));
        assert!(verify_host_download(&update, 7, &digest).is_ok());
        assert!(verify_host_download(&update, 6, &digest).is_err());
        assert!(verify_host_download(&update, 8, &digest).is_err());
        assert!(verify_host_download(&update, 7, &format!("{:x}", Sha256::digest(b"MZ-fake"))).is_err());
    }

    #[test]
    fn host_update_url_restricts_origin_and_authority() {
        for value in ["https://fancr.top/a.exe", "https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-10.exe"] {
            assert!(valid_host_update_url(value), "{value}");
        }
        for value in ["", "http://fancr.top/a", "https://evilfancr.top/a", "https://fancr.top.evil/a",
            "https://user@fancr.top/a", "https://@fancr.top/a", "https://fancr.top:443/a",
            "https://fancr.top:8443/a", "https://fancr.top/a?token=x", "https://fancr.top/a#x",
            "https://fancr.top\\evil/a", "https://fancr.top/a\n", "https://%66ancr.top/a"] {
            assert!(!valid_host_update_url(value), "{value}");
        }
    }

    #[test]
    fn automatic_offer_rejects_pause_and_same_build_replacement() {
        let update: HostUpdate = serde_json::from_value(host_data()).unwrap();
        let mut current = (UpdateConfirmation::Idle, update.clone());
        assert_eq!(automatic_offer_time(&update, Some(&current)), Ok(UpdateConfirmation::Idle));
        assert!(automatic_offer_time(&update, None).is_err());
        current.1.sha256 = "f".repeat(64);
        assert!(automatic_offer_time(&update, Some(&current)).is_err());
    }

    #[test]
    fn automatic_update_timeout_uses_confirmation_arrival() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let waiting = UpdateConfirmation::Waiting(at(1));
        let timely = waiting.record(at(2), at(57)).record(at(59), at(62));
        assert_eq!(timely.ready(at(1), at(63)), Ok(true));
        assert!(waiting.record(at(2), at(62)).ready(at(1), at(63)).is_err());
        assert!(waiting.record(start, at(57)).ready(at(1), at(63)).is_err());
    }

    #[test]
    fn host_update_clock_rollback_caps_jitter_and_cooldown() {
        assert_eq!(update_delays((1e20, 0.0), 10.0), (Duration::from_secs(600), Duration::ZERO));
        assert_eq!(update_delays((1e20, 1e20), 10.0), (Duration::ZERO, UPDATE_COOLDOWN));
        assert_eq!(update_delays((5.0, 10.0), 70.0), (Duration::ZERO, UPDATE_COOLDOWN - Duration::from_secs(60)));
        assert_eq!(update_delays((5.0, 10.0), 30_000.0), (Duration::ZERO, Duration::ZERO));
    }

    #[test]
    fn host_update_attempt_keeps_deadline_and_legacy_cooldown() {
        assert_eq!(parse_host_update_attempt("10:1600:0", 10), Some((1600.0, 0.0)));
        assert_eq!(parse_host_update_attempt("10:1600:1700", 10), Some((1600.0, 1700.0)));
        assert_eq!(parse_host_update_attempt("10:1000.5", 10), Some((1000.5, 1000.5)));
        for value in ["", "9:1600:0", "10:NaN:0", "10:1600:inf", "10:-1:0",
            "10:1600:-1", "10:1600:0:extra", "10:x"] {
            assert_eq!(parse_host_update_attempt(value, 10), None, "{value}");
        }
    }
}

fn platform_url(path: &str) -> String {
    // api-server is preset in brand.json, so Config sees it in the UI and server processes alike.
    let api = crate::get_api_server(
        Config::get_option("api-server"),
        Config::get_option("custom-rendezvous-server"),
    );
    format!("{}{}", api.trim_end_matches('/'), platform_request_path(path))
}

fn platform_request_path(path: &str) -> String {
    if path == "enroll" { ENROLL_PATH.to_owned() } else { format!("/zhidie/{path}") }
}

fn password_hash(password: &str, salt: &str) -> String {
    let h1 = config::compute_permanent_password_h1(password, salt);
    base64::encode(h1, base64::Variant::Original)
}

pub(super) fn strict_http_client() -> ResultType<reqwest::blocking::Client> {
    // Clones share one connection pool. Without it every platform call (a device/wait long
    // poll every ~25 s, a heartbeat every minute) pays a ~4.5 KB TLS handshake.
    static SHARED: Mutex<Option<reqwest::blocking::Client>> = Mutex::new(None);
    if Config::get_socks().is_some() {
        return new_strict_http_client();
    }
    let mut shared = SHARED.lock().unwrap();
    if let Some(client) = shared.as_ref() {
        return Ok(client.clone());
    }
    // Built without a proxy even if one was switched on since the check above.
    let client = strict_http_builder().build()?;
    *shared = Some(client.clone());
    Ok(client)
}

fn strict_http_builder() -> reqwest::blocking::ClientBuilder {
    reqwest::blocking::Client::builder()
        .use_rustls_tls()
        .https_only(true)
        .danger_accept_invalid_certs(false)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .user_agent("Mozilla/5.0")
}

fn new_strict_http_client() -> ResultType<reqwest::blocking::Client> {
    use hbb_common::proxy::{Proxy, ProxyScheme};

    let mut builder = strict_http_builder();
    if let Some(conf) = Config::get_socks() {
        let proxy = Proxy::from_conf(&conf, None)?;
        let address = match &proxy.intercept {
            ProxyScheme::Http { host, .. } => format!("http://{host}"),
            ProxyScheme::Https { host, .. } => format!("https://{host}"),
            ProxyScheme::Socks5 { addr, .. } => format!("socks5://{addr}"),
        };
        let mut configured = reqwest::Proxy::all(address)?;
        if let Some(auth) = proxy.intercept.maybe_auth() {
            configured = configured.basic_auth(auth.username(), auth.password());
        }
        builder = builder.proxy(configured);
    }
    Ok(builder.build()?)
}

#[cfg(windows)]
pub(crate) fn device_post(url: url::Url, body: &serde_json::Value, timeout: Duration)
    -> ResultType<reqwest::blocking::Response>
{
    device_post_inner(url, body, timeout, None, Ok)
}

#[cfg(windows)]
pub(super) fn agent_device_post(
    path: &str, body: &serde_json::Value, token: &str,
) -> ResultType<reqwest::blocking::Response> {
    let url = crate::zhidie_jobs::endpoint(path).map_err(|error| anyhow!("{error}"))?;
    device_post_inner(url, body, Duration::from_secs(12), Some(token), Ok)
}

#[cfg(windows)]
fn device_post_inner<T>(
    url: url::Url, body: &serde_json::Value, timeout: Duration, signed_token: Option<&str>,
    read: impl Fn(reqwest::blocking::Response) -> ResultType<T>,
) -> ResultType<T>
{
    use std::sync::atomic::Ordering;

    let client = strict_http_client()?;
    if !crate::is_server() || !crate::platform::is_root() {
        if signed_token.is_some() {
            bail!("device signing requires the SYSTEM server process");
        }
        if url.path() == ENROLL_PATH {
            bail!("请确认知迭服务正以 SYSTEM 身份运行后再绑定");
        }
        hbb_common::throttled_log!(Duration::from_secs(3600), warn,
            "zhidie: device signing unavailable outside the SYSTEM server; using token-only requests");
        return crate::zhidie_api::send_with(client.post(url.as_str()).timeout(timeout).json(body),
            |_| Ok(()), read);
    }
    let signing_path = url.path();
    let bytes = serde_json::to_vec(body)?;
    let token = signed_token.or_else(|| body["token"].as_str())
        .ok_or_else(|| anyhow!("missing device credential"))?;
    for attempt in 0..2 {
        let headers = match device_sign(signing_path, &bytes, token) {
            Ok(headers) => headers,
            Err(error) if signed_token.is_some() => return Err(error),
            Err(error) if signing_path == ENROLL_PATH => {
                bail!("设备签名失败，请联系客服：{error}");
            }
            Err(error) => {
                hbb_common::throttled_log!(Duration::from_secs(60), warn,
                    "zhidie: device signing failed; using token-only request: {error}");
                reqwest::header::HeaderMap::new()
            }
        };
        let request = client.post(url.as_str())
            .timeout(timeout)
            .headers(headers)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(bytes.clone());
        let result = crate::zhidie_api::send_with(request, |next| {
            // Even a lost heartbeat reply may already have consumed the nonce.
            if next.headers().contains_key("x-zhidie-nonce") {
                next.headers_mut().extend(device_sign(signing_path, &bytes, token)?);
            }
            Ok(())
        }, |response| {
            if response.status().as_u16() == 401 { Ok(Err(response)) } else { read(response).map(Ok) }
        })?;
        let response = match result {
            Ok(value) => return Ok(value),
            Err(response) => response,
        };
        let status = response.status().as_u16();
        let value: serde_json::Value = response.json()?;
        if attempt == 0 {
            if let Some(offset) = device_clock_offset(status, &value, now_seconds() as i64) {
                DEVICE_CLOCK_OFFSET.store(offset, Ordering::Relaxed);
                continue;
            }
        }
        if value["device_key_reset"].as_bool() == Some(true) {
            reset_device_key(token)?;
        }
        bail!("{}", value["error"].as_str().unwrap_or("平台拒绝了设备签名"));
    }
    bail!("平台拒绝了设备时钟")
}

pub(super) fn post_json(path: &str, body: serde_json::Value) -> ResultType<serde_json::Value> {
    post_json_with_timeout(path, body, Duration::from_secs(12))
}

fn post_json_with_timeout(
    path: &str,
    body: serde_json::Value,
    timeout: Duration,
) -> ResultType<serde_json::Value> {
    let read = |r: reqwest::blocking::Response| Ok((r.status().as_u16(), r.text()?));
    #[cfg(windows)]
    let (status, text) = device_post_inner(url::Url::parse(&platform_url(path))?, &body, timeout, None, read)?;
    #[cfg(not(windows))]
    let (status, text) = crate::zhidie_api::send_with(
        strict_http_client()?.post(platform_url(path)).timeout(timeout).json(&body), |_| Ok(()), read)?;
    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| anyhow!("平台返回异常（HTTP {status}）"))?;
    if status != 200 {
        bail!(
            "{}",
            v["error"].as_str().unwrap_or("平台拒绝了请求").to_owned()
        );
    }
    #[cfg(windows)]
    if path != "enroll" && v["device_key_reset"].as_bool() == Some(true) {
        reset_device_key(body["token"].as_str().unwrap_or_default())?;
    }
    Ok(v)
}

pub(crate) fn report_unsupported_job(body: &serde_json::Value) -> ResultType<()> {
    let url = platform_url("t3/result");
    let timeout = Duration::from_secs(12);
    #[cfg(windows)]
    let response = device_post(url::Url::parse(&url)?, body, timeout)?;
    #[cfg(not(windows))]
    let response = crate::zhidie_api::send(strict_http_client()?.post(url).timeout(timeout).json(body))?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    // A permanent refusal (for example, a job that has already expired) should
    // not be resubmitted every time the same offer appears.
    if status.is_client_error() && !matches!(status.as_u16(), 408 | 429) {
        hbb_common::throttled_log!(Duration::from_secs(60), warn,
            "zhidie: platform refused unsupported job acknowledgement ({status})");
        return Ok(());
    }
    bail!("platform job acknowledgement failed ({status})");
}

/// Called from the UI of the cloud PC. Returns an empty string on success or a message to show.
pub fn enroll(code: String, name: String) -> String {
    if !crate::is_server() {
        return crate::ui_interface::zhidie_managed_request(serde_json::json!({"op": "enroll", "code": code, "name": name}))
            .unwrap_or_else(|error| error.to_string());
    }
    match enroll_(code.trim(), name.trim()) {
        Ok(()) => String::new(),
        Err(e) if e.is::<reqwest::Error>() => "连接知迭平台失败，请稍后重试".to_owned(),
        Err(e) => e.to_string(),
    }
}

pub(crate) fn service_request(
    request: serde_json::Value,
    #[cfg(windows)] update_admin: bool,
) -> String {
    if !crate::is_server() {
        return "知迭服务尚未就绪，请稍后重试".to_owned();
    }
    match request["op"].as_str() {
        Some("enroll") => match (request["code"].as_str(), request["name"].as_str()) {
            (Some(code), Some(name)) => enroll(code.to_owned(), name.to_owned()),
            _ => "绑定请求参数无效".to_owned(),
        },
        Some("support_set") => match (request["allow"].as_bool(), request["debug_password"].as_str()) {
            (Some(allow), Some(password)) => support_set(allow, password.to_owned()),
            _ => "客服调试请求参数无效".to_owned(),
        },
        #[cfg(windows)]
        Some("host_update") => host_manual_update::service_request(
            request["action"].as_str(), request["confirmation"].as_str(), update_admin),
        #[cfg(windows)]
        Some("cleanup_local") => crate::zhidie_jobs::local_cleanup_reserve(&request),
        _ => "不支持的知迭服务请求".to_owned(),
    }
}

fn enroll_body(code: &str, name: &str, id: &str, password: &str, salt: &str, token: &str,
    uuid: &str, hostname: &str) -> serde_json::Value
{
    serde_json::json!({
        "code": code, "name": name, "id": id,
        "uuid": uuid, "hostname": hostname,
        "hash": password_hash(password, salt), "salt": salt, "token": token,
    })
}

fn enroll_(code: &str, name: &str) -> ResultType<()> {
    if !crate::is_server() {
        bail!("绑定只能由知迭服务执行");
    }
    let _enroll = ENROLL_LOCK.lock().unwrap();
    if !config::is_incoming_only() {
        bail!("只有知迭云电脑被控端可以绑定平台");
    }
    #[cfg(windows)]
    if !crate::platform::windows::is_installed() {
        bail!("请先安装知迭云电脑被控端，再绑定平台");
    }
    #[cfg(target_os = "macos")]
    if !crate::platform::macos::is_installed() {
        bail!("请先把知迭被控端安装到“应用程序”，再绑定平台");
    }
    if code.is_empty() || name.is_empty() {
        bail!("请填写绑定码和设备名称");
    }
    let id = Config::get_id();
    if id.is_empty() {
        bail!("本机尚未获得 ID，请等状态变为“就绪”后再试");
    }
    let password = Config::get_auto_password(PASSWORD_LEN);
    let salt = Config::get_salt();
    if salt.is_empty() {
        bail!("读取本机安全参数失败");
    }
    // The platform only lets an assigned device re-enroll with its current credential, so a
    // reinstall or a retry on an already bound machine sends it along.
    let current_token = Config::get_option(OPT_TOKEN);
    // Do not discard a previous transition's durable binding after an unreported save failure.
    #[cfg(windows)]
    ensure_device_token_persisted(&current_token)?;
    let uuid = crate::encode64(hbb_common::get_uuid());
    let hostname = crate::common::hostname();
    let v = post_json(
        "enroll",
        enroll_body(code, name, &id, &password, &salt, &current_token, &uuid, &hostname),
    )?;
    let token = v["token"].as_str().unwrap_or_default();
    if token.is_empty() {
        bail!("平台没有返回设备凭证");
    }
    // Keep the new credential first: if setting the password fails, a retry can still re-enroll.
    let _guard = LEASE_LOCK.lock().unwrap();
    store_enrollment_token(&current_token, token, v["device_key_reset"].as_bool() != Some(false))
        .map_err(|error| anyhow!("保存设备凭证失败：{error}"))?;
    if !crate::trusted_devices::config::set_password(&password)
        .map_err(|error| anyhow!("设置本机固定密码失败：{error}"))?
    {
        bail!("平台已接受绑定，但设置本机固定密码失败，请确认已安装并以管理员身份运行后重新绑定");
    }
    Config::set_option(OPT_NAME.to_owned(), name.to_owned());
    for option in [OPT_DEBUG_H1, OPT_ROTATED] {
        Config::set_option(option.to_owned(), String::new());
    }
    #[cfg(windows)]
    wake_agent_heartbeat();
    Ok(())
}

pub(crate) fn device_bound() -> bool {
    if crate::is_server() || crate::platform::is_root() {
        !Config::get_option(OPT_TOKEN).is_empty()
    } else {
        crate::ui_interface::get_option(OPT_BOUND) == "Y"
    }
}

/// Name this machine was bound with, empty when it is not a managed cloud PC.
pub fn bound_name() -> String {
    if !device_bound() {
        return String::new();
    }
    crate::ui_interface::get_option(OPT_NAME.to_owned())
}

pub fn support_get() -> String {
    let bound = config::is_incoming_only() && device_bound();
    let lease_active = bound
        && crate::ui_interface::get_option(OPT_LEASE_ACTIVE) == "Y"
        && crate::ui_interface::get_option(OPT_DEADLINE)
            .parse::<f64>()
            .ok()
            .filter(|until| until.is_finite() && *until > 0.0)
            .map_or(true, |until| until > now_seconds());
    let allow = crate::ui_interface::get_option(OPT_SUPPORT_ALLOW) != "N";
    let has_debug = bound && crate::ui_interface::get_option(OPT_DEBUG_CONFIGURED) == "Y";
    serde_json::json!({ "bound": bound, "lease_active": lease_active,
        "allow": allow, "has_debug": has_debug }).to_string()
}

pub fn support_set(allow: bool, debug_password: String) -> String {
    if !crate::is_server() {
        return crate::ui_interface::zhidie_managed_request(serde_json::json!({
            "op": "support_set", "allow": allow, "debug_password": debug_password,
        })).unwrap_or_else(|error| error.to_string());
    }
    match support_set_(allow, &debug_password) {
        Ok(()) => String::new(),
        Err(e) => format!("设置客服调试失败：{e}"),
    }
}

fn support_set_(allow: bool, debug_password: &str) -> ResultType<()> {
    if !crate::is_server() {
        bail!("客服调试只能由知迭服务设置");
    }
    if !config::is_incoming_only() {
        bail!("只有知迭云电脑被控端可以设置客服调试");
    }
    let token = Config::get_option(OPT_TOKEN);
    if token.is_empty() {
        bail!("请先绑定云电脑");
    }
    if !allow && !(6..=32).contains(&debug_password.chars().count()) {
        bail!("调试密码必须为 6–32 位");
    }
    let id = Config::get_id();
    if id.is_empty() {
        bail!("本机尚未获得 ID，请稍后重试");
    }
    let debug_h1 = if allow {
        String::new()
    } else {
        let salt = Config::get_salt();
        if salt.is_empty() {
            bail!("读取本机安全参数失败，请稍后重试");
        }
        password_hash(debug_password, &salt)
    };
    post_json(
        "support/host",
        serde_json::json!({ "id": id, "token": token, "allow": allow, "debug_h1": debug_h1 }),
    )?;
    let _guard = LEASE_LOCK.lock().unwrap();
    if Config::get_option(OPT_TOKEN) != token {
        bail!("云电脑绑定已变化，请刷新后重试");
    }
    Config::set_option(OPT_DEBUG_H1.to_owned(), debug_h1);
    Config::set_option(
        OPT_SUPPORT_ALLOW.to_owned(),
        if allow { "" } else { "N" }.to_owned(),
    );
    Ok(())
}

#[cfg(any(windows, test))]
fn support_binding(token: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

#[cfg(any(windows, test))]
fn validate_support_request(request: &serde_json::Value, token: &str, now: u64) -> ResultType<()> {
    if request["expires"].as_u64().map_or(true, |expires| expires <= now) {
        bail!("客服调试请求已过期，请重试");
    }
    if token.is_empty() || request["binding"].as_str() != Some(support_binding(token).as_str()) {
        bail!("云电脑绑定已变化，请刷新后重试");
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn claim_support_request(recent: &mut Vec<String>, request_id: &str) -> bool {
    if request_id.is_empty() || recent.iter().any(|id| id == request_id) {
        return false;
    }
    if recent.len() == 64 {
        recent.remove(0);
    }
    recent.push(request_id.to_owned());
    true
}

#[cfg(windows)]
fn process_support_request(recent: &mut Vec<String>) -> ResultType<()> {
    let encoded = Config::get_option(OPT_SUPPORT_REQUEST);
    if encoded.is_empty() {
        return Ok(());
    }
    // Claim before I/O; a timed-out UI request must not be executed again on every poll.
    Config::set_option(OPT_SUPPORT_REQUEST.to_owned(), String::new());
    let request: serde_json::Value = serde_json::from_str(&encoded)?;
    let request_id = request["request"].as_str().filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow!("invalid support request ID"))?;
    if !claim_support_request(recent, request_id) {
        return Ok(());
    }
    let result = (|| -> ResultType<()> {
        let allow = request["allow"].as_bool().ok_or_else(|| anyhow!("invalid support request"))?;
        let debug_h1 = request["debug_h1"].as_str().ok_or_else(|| anyhow!("invalid support request"))?;
        let token = Config::get_option(OPT_TOKEN);
        validate_support_request(&request, &token, now_seconds() as u64)?;
        post_json("support/host", serde_json::json!({"id": Config::get_id(), "token": token,
            "allow": allow, "debug_h1": debug_h1}))?;
        Config::set_option(OPT_DEBUG_H1.to_owned(), debug_h1.to_owned());
        Config::set_option(OPT_SUPPORT_ALLOW.to_owned(), if allow { "" } else { "N" }.to_owned());
        Ok(())
    })();
    let reply = match result {
        Ok(()) => serde_json::json!({"request": request_id, "ok": true}),
        Err(error) => serde_json::json!({"request": request_id, "error": error.to_string()}),
    };
    Config::set_option(OPT_SUPPORT_REPLY.to_owned(), reply.to_string());
    Ok(())
}

#[cfg(test)]
mod support_request_tests {
    use super::{claim_support_request, support_binding, validate_support_request};

    #[test]
    fn support_request_expires_at_deadline() {
        let mut request = serde_json::json!({"expires": 130, "binding": support_binding("token")});
        assert!(validate_support_request(&request, "token", 100).is_ok());
        assert!(validate_support_request(&request, "token", 130).is_err());
        assert!(validate_support_request(&request, "token", 131).is_err());
        request.as_object_mut().unwrap().remove("expires");
        assert!(validate_support_request(&request, "token", 100).is_err());
    }

    #[test]
    fn support_request_requires_current_binding() {
        let request = serde_json::json!({"expires": 130, "binding": support_binding("token")});
        assert!(validate_support_request(&request, "token", 100).is_ok());
        assert!(validate_support_request(&request, "new-token", 100).is_err());
        assert!(validate_support_request(&request, "", 100).is_err());
        assert!(validate_support_request(&serde_json::json!({"expires": 130}), "token", 100).is_err());
        assert_eq!(support_binding("token"),
            "3c469e9d6c5875d37a43f353d4f88e61fcf812c66eee3457465a40b0da4153e0");
    }

    #[test]
    fn support_request_ids_execute_once() {
        let mut recent = Vec::new();
        assert!(claim_support_request(&mut recent, "first"));
        assert!(!claim_support_request(&mut recent, "first"));
        assert!(claim_support_request(&mut recent, "second"));
        assert!(!claim_support_request(&mut recent, "first"));
        assert!(!claim_support_request(&mut recent, "second"));
        assert!(!claim_support_request(&mut recent, ""));
    }
}

const MIN_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const DEVICE_WAIT_RETRY_MIN: Duration = Duration::from_secs(5);
const DEVICE_WAIT_RETRY_MAX: Duration = Duration::from_secs(60);
const DEVICE_WAIT_UNSUPPORTED_RETRY: Duration = Duration::from_secs(3600);

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceWaitResult {
    Idle,
    Wake,
    Revoked,
    Unsupported,
    Retry,
}

#[derive(PartialEq, Eq)]
enum HeartbeatWake {
    Idle,
    Pending,
    Running,
}

static HEARTBEAT_WAKE: (Mutex<HeartbeatWake>, Condvar) =
    (Mutex::new(HeartbeatWake::Idle), Condvar::new());

fn device_wait_retry(result: DeviceWaitResult, backoff: Duration) -> (Duration, Duration) {
    match result {
        DeviceWaitResult::Unsupported => (DEVICE_WAIT_UNSUPPORTED_RETRY, DEVICE_WAIT_RETRY_MIN),
        DeviceWaitResult::Retry => (backoff, (backoff * 2).min(DEVICE_WAIT_RETRY_MAX)),
        _ => (Duration::ZERO, DEVICE_WAIT_RETRY_MIN),
    }
}

fn heartbeat_delay(periodic_remaining: Duration, since_last: Duration, wake: bool) -> Duration {
    let remaining = if wake { Duration::ZERO } else { periodic_remaining };
    remaining.max(MIN_HEARTBEAT_INTERVAL.saturating_sub(since_last))
}

#[cfg(any(windows, test))]
fn heartbeat_retry(interval: Duration, backoff: Duration) -> (Duration, Duration) {
    let (delay, next) = device_wait_retry(DeviceWaitResult::Retry, backoff);
    (interval.min(delay), next)
}

fn device_wait(token: &str) -> ResultType<DeviceWaitResult> {
    let body = serde_json::json!({ "id": Config::get_id(), "token": token });
    let timeout = Duration::from_secs(35);
    #[cfg(windows)]
    let response = device_post(url::Url::parse(&platform_url("device/wait"))?, &body, timeout)?;
    #[cfg(not(windows))]
    let response = crate::zhidie_api::send(strict_http_client()?
        .post(platform_url("device/wait"))
        .timeout(timeout)
        .json(&body))?;
    Ok(match response.status().as_u16() {
        200 => match response.json::<serde_json::Value>()?["wake"].as_bool() {
            Some(true) => DeviceWaitResult::Wake,
            Some(false) => DeviceWaitResult::Idle,
            None => DeviceWaitResult::Retry,
        },
        404 => DeviceWaitResult::Unsupported,
        403 if response.json::<serde_json::Value>()?["code"] == "device_revoked" => {
            DeviceWaitResult::Revoked
        }
        _ => DeviceWaitResult::Retry,
    })
}

fn device_wait_loop() {
    let (wake, changed) = &HEARTBEAT_WAKE;
    let mut backoff = DEVICE_WAIT_RETRY_MIN;
    let mut revoked_token = String::new();
    loop {
        let token = Config::get_option(OPT_TOKEN);
        if token.is_empty() || token == revoked_token {
            std::thread::sleep(DEVICE_WAIT_RETRY_MIN);
            continue;
        }
        let started = Instant::now();
        let result = device_wait(&token).unwrap_or_else(|_| {
            log::trace!("zhidie device wait failed");
            DeviceWaitResult::Retry
        });
        if matches!(result, DeviceWaitResult::Wake | DeviceWaitResult::Revoked)
            && Config::get_option(OPT_TOKEN) == token
        {
            if result == DeviceWaitResult::Revoked {
                revoked_token = token;
            }
            let mut state = wake.lock().unwrap();
            *state = HeartbeatWake::Pending;
            changed.notify_all();
            drop(changed.wait_while(state, |state| *state != HeartbeatWake::Idle).unwrap());
        }
        let (mut delay, next_backoff) = device_wait_retry(result, backoff);
        backoff = next_backoff;
        if result == DeviceWaitResult::Idle {
            // A full server or a superseded wait can respond immediately.
            delay = DEVICE_WAIT_RETRY_MIN.saturating_sub(started.elapsed());
        }
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
    }
}

fn heartbeat_loop() {
    let (wake, changed) = &HEARTBEAT_WAKE;
    let mut delay = Duration::from_secs(30);
    let mut interval = HEARTBEAT;
    #[cfg(windows)]
    let mut backoff = DEVICE_WAIT_RETRY_MIN;
    let mut last_started: Option<Instant> = None;
    loop {
        let due = Instant::now() + delay;
        let mut state = wake.lock().unwrap();
        loop {
            let remaining = heartbeat_delay(
                due.saturating_duration_since(Instant::now()),
                last_started.map_or(MIN_HEARTBEAT_INTERVAL, |last| last.elapsed()),
                *state == HeartbeatWake::Pending,
            );
            if remaining.is_zero() {
                break;
            }
            state = changed.wait_timeout(state, remaining).unwrap().0;
        }
        if *state == HeartbeatWake::Pending {
            *state = HeartbeatWake::Running;
        }
        drop(state);

        delay = interval;
        let token = Config::get_option(OPT_TOKEN);
        // This also expires the last scan snapshots after the device is unbound.
        let privacy_idle_job = crate::zhidie_jobs::privacy_idle_job();
        if !token.is_empty() {
            last_started = Some(Instant::now());
            match heartbeat(&token, privacy_idle_job) {
                Ok(next) => {
                    interval = next;
                    delay = next;
                    #[cfg(windows)]
                    { backoff = DEVICE_WAIT_RETRY_MIN; }
                }
                Err(_) => {
                    log::trace!("zhidie heartbeat failed");
                    #[cfg(windows)]
                    { (delay, backoff) = heartbeat_retry(interval, backoff); }
                }
            }
        }
        let mut state = wake.lock().unwrap();
        if *state == HeartbeatWake::Running {
            *state = HeartbeatWake::Idle;
            changed.notify_all();
        }
    }
}

#[cfg(test)]
mod device_wait_tests {
    use super::*;

    #[test]
    fn device_wait_backoff_and_legacy_retry() {
        let mut backoff = DEVICE_WAIT_RETRY_MIN;
        for seconds in [5, 10, 20, 40, 60, 60] {
            let (delay, next) = device_wait_retry(DeviceWaitResult::Retry, backoff);
            assert_eq!(delay, Duration::from_secs(seconds));
            backoff = next;
        }
        assert_eq!(device_wait_retry(DeviceWaitResult::Unsupported, backoff),
                   (Duration::from_secs(3600), Duration::from_secs(5)));
        assert_eq!(device_wait_retry(DeviceWaitResult::Wake, backoff),
                   (Duration::ZERO, Duration::from_secs(5)));
    }

    #[test]
    fn heartbeat_retry_never_delays_a_short_period() {
        let (delay, next) = heartbeat_retry(HEARTBEAT, DEVICE_WAIT_RETRY_MIN);
        assert_eq!(delay, Duration::from_secs(5));
        assert_eq!(heartbeat_retry(HEARTBEAT, next).0, Duration::from_secs(10));
        let short = Duration::from_secs(10);
        assert_eq!(heartbeat_retry(short, DEVICE_WAIT_RETRY_MAX).0, short);
    }

    #[test]
    fn heartbeat_wake_respects_minimum_interval() {
        let periodic = Duration::from_secs(60);
        let elapsed = Duration::from_millis(500);
        assert_eq!(heartbeat_delay(periodic, elapsed, true), Duration::from_millis(1500));
        assert_eq!(heartbeat_delay(periodic, Duration::from_secs(2), true), Duration::ZERO);
        assert_eq!(heartbeat_delay(periodic, elapsed, false), periodic);
    }
}

pub(super) fn start_managed_thread(name: &'static str, worker: fn()) {
    let launch = move || std::thread::Builder::new().name(name.to_owned()).spawn(worker);
    if launch().is_ok() {
        return;
    }
    let Ok(runtime) = hbb_common::tokio::runtime::Handle::try_current() else {
        log::error!("zhidie: cannot start {name}, no runtime for retry");
        return;
    };
    runtime.spawn(async move {
        let mut delay = DEVICE_WAIT_RETRY_MIN;
        loop {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie: cannot start {name}, retrying");
            hbb_common::tokio::time::sleep(delay).await;
            if launch().is_ok() {
                break;
            }
            delay = (delay * 2).min(DEVICE_WAIT_RETRY_MAX);
        }
    });
}

/// Runs in the server process. The LAN supervisor idles until the LAN is wanted; the heartbeat
/// exists only in the host build and does nothing on machines that were never bound.
pub fn start() {
    #[cfg(windows)]
    crate::zhidie_lan::start();
    if !config::is_incoming_only() {
        return;
    }
    #[cfg(windows)] crate::zhidie_agent_cloud::start();
    // The UI always hands support changes to this process; a non-SYSTEM server still consumes
    // them and sends them token-only (device_post), so they never just time out.
    #[cfg(windows)]
    {
        Config::set_option(OPT_SUPPORT_REQUEST.to_owned(), String::new());
        start_managed_thread("zhidie-support", || {
            let mut recent = Vec::new();
            loop {
                if process_support_request(&mut recent).is_err() {
                    hbb_common::throttled_log!(Duration::from_secs(60), warn,
                        "zhidie: service support request failed");
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
    }
    start_managed_thread("zhidie-heartbeat", heartbeat_loop);
    start_managed_thread("zhidie-device-wait", device_wait_loop);
    start_managed_thread("zhidie-deadline", || loop {
        if let Err(e) = check_deadline() {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie deadline: {e}");
        }
        std::thread::sleep(Duration::from_secs(5));
    });
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn deadline() -> Option<f64> {
    Config::get_option(OPT_DEADLINE)
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq)]
pub(super) enum AgentLease {
    Active,
    Ended,
    Unknown,
}

#[cfg(any(windows, test))]
impl PrivacyStore {
    fn agent_debug_binding(&self, token: &str) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::new().chain_update(Sha256::digest(token.as_bytes()))
            .chain_update(self.lease.as_bytes()).finalize();
        format!("{digest:x}")
    }

    pub(super) fn update_agent_debug(&mut self, token: &str, response: &serde_json::Value) {
        self.agent_debug = if response["agent_debug"].as_bool() == Some(true)
            && response["revoked"].as_bool() != Some(true)
            && !token.is_empty() && !self.lease.is_empty()
        {
            serde_json::Value::String(self.agent_debug_binding(token))
        } else {
            serde_json::Value::Null
        };
    }

    fn record_debug_heartbeat(&mut self, token: &str, response: &serde_json::Value, requested_at: f64) {
        let previous = self.agent_debug.take();
        self.update_agent_debug(token, response);
        // On a binding change the agent can switch immediately, but the old LAN must stop first.
        self.lan_debug_at = if self.agent_debug.is_string()
            && (previous.is_null() || previous == self.agent_debug)
        {
            requested_at.into()
        } else {
            serde_json::Value::Null
        };
    }

    fn lan_debug_active(&self, token: &str, now: f64) -> bool {
        let Some(at) = self.lan_debug_at.as_f64() else { return false };
        at > 0.0 && (0.0..LAN_DEBUG_TTL.as_secs_f64()).contains(&(now - at))
            && !token.is_empty() && !self.lease.is_empty()
            && self.agent_debug.as_str().is_some_and(|binding| binding == self.agent_debug_binding(token))
    }

    pub(super) fn agent_lease(&self, token: &str, active: &str, until: Option<f64>, now: f64) -> AgentLease {
        if token.is_empty() {
            return AgentLease::Ended;
        }
        if !self.lease.is_empty()
            && self.agent_debug.as_str().is_some_and(|binding| binding == self.agent_debug_binding(token))
        {
            return AgentLease::Active;
        }
        if lease_expired(active, until, now) {
            AgentLease::Ended
        } else if active == "Y" {
            AgentLease::Active
        } else {
            AgentLease::Unknown
        }
    }

    #[cfg(windows)]
    fn current_agent_lease(&self, token: &str) -> AgentLease {
        if !heartbeat_matches(token, &Config::get_option(OPT_TOKEN)) {
            return AgentLease::Ended;
        }
        self.agent_lease(token, &Config::get_option(OPT_LEASE_ACTIVE), deadline(), now_seconds())
    }

    #[cfg(windows)]
    pub(super) fn agent_lease_active(&self, token: &str) -> bool {
        self.current_agent_lease(token) == AgentLease::Active
    }

    #[cfg(windows)]
    pub(super) fn agent_lease_ended(&self, token: &str) -> bool {
        self.current_agent_lease(token) == AgentLease::Ended
    }
}

#[cfg(windows)]
pub(super) fn agent_lease_active(token: &str) -> bool {
    privacy_store().lock().unwrap().agent_lease_active(token)
}

#[cfg(any(windows, test))]
fn lease_expired(active: &str, until: Option<f64>, now: f64) -> bool {
    active == "N" || until.is_some_and(|until| now >= until)
}

#[cfg(any(windows, test))]
fn lan_expired_at(
    active: &str, until: Option<f64>, now: f64, debug_active: impl FnOnce() -> bool,
) -> bool {
    lease_expired(active, until, now) && !debug_active()
}

#[cfg(windows)]
pub(super) fn lan_lease_expired() -> bool {
    config::is_incoming_only() && lan_expired_at(
        &Config::get_option(OPT_LEASE_ACTIVE), deadline(), now_seconds(), || {
            // Heartbeat callers may already hold LEASE_LOCK. Only take the store lock here.
            let store = privacy_store().lock().unwrap();
            store.lan_debug_active(&Config::get_option(OPT_TOKEN), now_seconds())
        },
    )
}

#[cfg(windows)]
pub(super) fn wake_agent_heartbeat() {
    let (wake, changed) = &HEARTBEAT_WAKE;
    *wake.lock().unwrap() = HeartbeatWake::Pending;
    changed.notify_all();
}

pub(crate) const MANAGED_LOGIN_REQUIRED: &str = "这是知迭云电脑，请登录知迭后从「云电脑」连接，或使用客服发出的有效链接";

pub(crate) fn managed_connection_required() -> bool {
    config::is_incoming_only() && (crate::get_app_name() == "ZhidieHost" || device_bound())
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CloudPcAccount {
    pub(crate) peer: String,
    api: String,
    token_hash: [u8; 32],
}

impl CloudPcAccount {
    pub(crate) fn current(peer: &str) -> Option<Self> {
        Self::for_token(peer, &config::LocalConfig::get_option("access_token"))
    }

    pub(crate) fn for_token(peer: &str, token: &str) -> Option<Self> {
        use sha2::{Digest, Sha256};
        if token.is_empty() {
            return None;
        }
        Some(Self {
            peer: peer.to_owned(),
            api: crate::ui_interface::get_api_server(),
            token_hash: Sha256::digest(token.as_bytes()).into(),
        })
    }

    pub(crate) async fn file_transfer_password(&self) -> Option<String> {
        let token = config::LocalConfig::get_option("access_token");
        if Self::for_token(&self.peer, &token).as_ref() != Some(self) {
            log::warn!("Cloud PC file transfer grant: account or API changed");
            return None;
        }
        let body = match Box::pin(crate::zhidie_api::grant(
            format!("{}/zhidie/connect/grant", self.api.trim_end_matches('/')),
            &token, serde_json::json!({ "id": self.peer }),
        )).await {
            Ok((status, body)) if status.is_success() => body,
            Ok((status, _)) => {
                log::warn!("Cloud PC file transfer grant rejected: {status}");
                return None;
            }
            Err(error) => {
                log::warn!("Cloud PC file transfer grant request failed: {error}");
                return None;
            }
        };
        if Self::current(&self.peer).as_ref() != Some(self) {
            return None;
        }
        body["password"].as_str().filter(|p| !p.is_empty()).map(str::to_owned)
    }
}

pub(crate) struct ManagedLogin {
    pub role: &'static str,
    lease: String,
    until: f64,
    staff_check: Option<hbb_common::tokio::sync::watch::Receiver<()>>,
}

impl ManagedLogin {
    pub(crate) fn valid(&self) -> bool {
        device_bound() && (self.until == 0.0 || now_seconds() < deadline().unwrap_or(self.until))
            && privacy_store().lock().unwrap().lease == self.lease
            && self.staff_check.as_ref().map_or(true, |check| check.has_changed().is_ok())
    }
}

fn monitor_staff_session(session: String) -> hbb_common::tokio::sync::watch::Receiver<()> {
    use hbb_common::tokio::{self, sync::watch, time};

    // Dropping either end stops authorization or monitoring without blocking the connection loop.
    let (monitor, check) = watch::channel(());
    tokio::spawn(async move {
        let mut tick = time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = monitor.closed() => return,
                _ = tick.tick() => {}
            }
            let session = session.clone();
            let result = tokio::task::spawn_blocking(move || {
                let body = serde_json::json!({
                    "id": Config::get_id(), "token": Config::get_option(OPT_TOKEN), "session": session,
                });
                post_json_with_timeout("connect/session", body, Duration::from_secs(4))
                    .map(|response| response["ok"].as_bool() == Some(true))
            }).await;
            if !matches!(result, Ok(Ok(true))) {
                return;
            }
        }
    });
    check
}

pub(crate) async fn verify_managed_login(challenge: String, proof: Vec<u8>) -> Option<ManagedLogin> {
    if proof.len() != 32 {
        return None;
    }
    let token = Config::get_option(OPT_TOKEN);
    if token.is_empty() {
        return None;
    }
    let response = hbb_common::tokio::task::spawn_blocking(move || {
        post_json("connect/verify", serde_json::json!({
            "id": Config::get_id(), "token": token, "challenge": challenge,
            "proof": base64::encode(proof, base64::Variant::Original),
        }))
    }).await.ok()?.ok()?;
    let role = match response["role"].as_str()? {
        "customer" => "customer",
        "staff" => "staff",
        "link" => "link",
        _ => return None,
    };
    let login = ManagedLogin {
        role,
        lease: response["lease"].as_str()?.to_owned(),
        until: response["until"].as_f64()?,
        staff_check: if role == "staff" {
            let session = response["session"].as_str().filter(|session| !session.is_empty())?;
            Some(monitor_staff_session(session.to_owned()))
        } else {
            None
        },
    };
    (!login.lease.is_empty() && login.valid()).then_some(login)
}

pub fn debug_password_h1() -> Option<Vec<u8>> {
    if !config::is_incoming_only()
        || Config::get_option(OPT_TOKEN).is_empty()
        || deadline().map_or(false, |until| until <= now_seconds())
    {
        return None;
    }
    base64::decode(Config::get_option(OPT_DEBUG_H1), base64::Variant::Original)
        .ok()
        .filter(|h1| h1.len() == 32)
}

pub fn verify_otp(verify: impl FnMut(&[u8]) -> bool) -> bool {
    let _guard = LEASE_LOCK.lock().unwrap();
    if !config::is_incoming_only()
        || Config::get_option(OPT_TOKEN).is_empty()
        || Config::get_option(OPT_SUPPORT_ALLOW) == "N"
        || deadline().map_or(false, |until| until <= now_seconds())
    {
        clear_otp();
        return false;
    }
    OTP.lock().unwrap().consume(now_seconds(), verify)
}

// Called with LEASE_LOCK held; network reporting happens after releasing it so an offline
// heartbeat cannot delay the independent deadline checker.
fn rotate_password() -> ResultType<()> {
    let password = Config::get_auto_password(PASSWORD_LEN);
    if !Config::set_permanent_password(&password) {
        bail!("rotate: password change refused");
    }
    Config::set_option(
        OPT_ROTATED.to_owned(),
        password_hash(&password, &Config::get_effective_permanent_password_salt()),
    );
    Ok(())
}

fn disconnect_sessions() {
    crate::server::CLIENT_SERVER.write().unwrap().close_connections();
    // Incoming sessions belong to the rendezvous server, not CLIENT_SERVER.
    for conn in crate::server::AUTHED_CONNS.lock().unwrap().iter() {
        if let Err(e) = conn.sender.send(crate::ipc::Data::Close) {
            log::trace!("zhidie disconnect: {e}");
        }
    }
    crate::server::clear_zhidie_sessions();
}

fn heartbeat_matches(sent: &str, current: &str) -> bool {
    !sent.is_empty() && sent == current
}

fn report_rotated(token: &str, lease: &str) -> ResultType<()> {
    let hash = {
        let _guard = LEASE_LOCK.lock().unwrap();
        if !heartbeat_matches(token, &Config::get_option(OPT_TOKEN)) {
            return Ok(());
        }
        Config::get_option(OPT_ROTATED)
    };
    if hash.is_empty() {
        return Ok(());
    }
    post_json(
        "rotated",
        serde_json::json!({ "id": Config::get_id(), "token": token, "hash": hash, "privacy_lease": lease }),
    )?;
    let _guard = LEASE_LOCK.lock().unwrap();
    if heartbeat_matches(token, &Config::get_option(OPT_TOKEN)) && Config::get_option(OPT_ROTATED) == hash {
        Config::set_option(OPT_ROTATED.to_owned(), String::new());
    }
    Ok(())
}

fn check_deadline() -> ResultType<()> {
    let token = Config::get_option(OPT_TOKEN);
    if token.is_empty() {
        clear_otp();
        return Ok(());
    }
    let rotation = {
        let _guard = LEASE_LOCK.lock().unwrap();
        if Config::get_option(OPT_SUPPORT_ALLOW) == "N" {
            clear_otp();
        }
        if deadline().map_or(false, |until| until <= now_seconds()) {
            clear_otp();
            Config::set_option(OPT_DEBUG_H1.to_owned(), String::new());
            Config::set_option(OPT_LEASE_ACTIVE.to_owned(), "N".to_owned());
            #[cfg(windows)]
            crate::zhidie_lan::apply_platform(&serde_json::json!({ "want": false }));
            #[cfg(target_os = "macos")]
            crate::zhidie_lan_host_mac::apply_platform(&serde_json::json!({ "want": false }));
            let rotation = rotate_password();
            disconnect_sessions();
            if rotation.is_ok() {
                Config::set_option(OPT_DEADLINE.to_owned(), String::new());
            }
            rotation
        } else {
            Ok(())
        }
    };
    #[cfg(windows)]
    if lan_lease_expired() {
        crate::zhidie_lan::confirm_stopped(&token)?;
    }
    // The heartbeat reports the persisted hash, including after a restart or network outage.
    rotation
}

fn heartbeat(token: &str, privacy_idle_job: String) -> ResultType<Duration> {
    let id = Config::get_id();
    let requested_at = now_seconds();
    let otp_used = OTP.lock().unwrap().used.clone();
    let privacy_sessions = {
        let _guard = PRIVACY_PENDING.lock().unwrap();
        privacy_batch(&privacy_store().lock().unwrap().entries)
    };
    let mut body = serde_json::json!({ "id": id, "token": token,
        "metrics": { "active_sessions": crate::server::AUTHED_CONNS.lock().unwrap().len() },
        "build": build_number(),
        "otp_used": &otp_used,
        "privacy_sessions": &privacy_sessions,
        "privacy_idle_job": privacy_idle_job,
        "t3_cleanup_keys": cfg!(windows),
        "t3_cleanup_sid": cfg!(windows),
        "t3_cleanup_snapshot": cfg!(windows),
        // Per-row open / clear (cleanup-open, cleanup-one, privacy-ssh-clear) and sealed locations.
        "t3_cleanup_rows": cfg!(windows),
        "managed_auth": managed_connection_required(),
        "salt": Config::get_effective_permanent_password_salt() });
    if let Some(sites) = crate::rendezvous_mediator::host_sites::heartbeat() {
        body["signal_sites"] = sites;
    }
    #[cfg(target_os = "macos")]
    let body = {
        let mut body = body;
        if let (Some(body), Some(fields)) = (body.as_object_mut(), crate::zhidie_hostmon::heartbeat_fields().as_object()) {
            body.extend(fields.clone());
        }
        crate::zhidie_update_mac::heartbeat_fields(&mut body);
        body
    };
    #[cfg(windows)]
    let body = {
        let mut body = body;
        body["arch"] = serde_json::json!(crate::zhidie_arch::build_arch());
        body["machine"] = serde_json::json!(crate::zhidie_arch::machine());
        crate::zhidie_agent_cloud::report(&mut body);
        body
    };
    #[cfg(windows)]
    let (body, relogon_reported) = crate::zhidie_relogon::heartbeat_request(body);
    #[cfg(windows)]
    let sent_at = Instant::now();
    let v = post_json("heartbeat", body)?;
    #[cfg(windows)]
    let received_at = Instant::now();
    // Permit preparation runs local commands. Exclude re-enrollment without blocking the
    // deadline checker on those commands, and keep all reports outside both locks.
    #[cfg(windows)]
    let enrollment = ENROLL_LOCK.lock().unwrap();
    if !heartbeat_matches(token, &Config::get_option(OPT_TOKEN)) {
        return Ok(HEARTBEAT);
    }
    #[cfg(windows)]
    let update = {
        let offer = automatic_offer(&v);
        let mut current = AUTO_UPDATE_OFFER.lock().unwrap();
        *current = offer.clone().map(|update| {
            let state = automatic_offer_time(&update, current.as_ref()).unwrap_or(UpdateConfirmation::Idle);
            (state.record(sent_at, received_at), update)
        });
        offer
    };
    let privacy_lease = v["privacy_lease"].as_str().unwrap_or_default();
    if let Err(error) = crate::zhidie_jobs::privacy_host_update(privacy_lease, &v) {
        hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie cleanup permit: {error}");
    }
    // The agent worker must see the generation and lease status from the same heartbeat.
    let lease_guard = LEASE_LOCK.lock().unwrap();
    #[cfg(windows)]
    drop(enrollment);
    if !heartbeat_matches(token, &Config::get_option(OPT_TOKEN)) {
        return Ok(HEARTBEAT);
    }
    #[cfg(target_os = "macos")]
    {
        crate::zhidie_lan_host_mac::apply_binding(Some(&v));
        apply_direct_network(&v);
    }
    if !privacy_sessions.is_empty() {
        let _guard = PRIVACY_PENDING.lock().unwrap();
        let mut store = privacy_store().lock().unwrap();
        if acknowledge_privacy(&mut store.entries, &privacy_sessions) {
            privacy_store_save(&store);
        }
    }
    #[cfg(windows)]
    let debug_lan;
    {
        let mut store = privacy_store().lock().unwrap();
        store.lease = privacy_lease.to_owned();
        #[cfg(windows)]
        {
            store.record_debug_heartbeat(token, &v, requested_at);
            debug_lan = store.agent_debug.is_string() && v["lease_left"].as_f64() == Some(0.0)
                && v["lan"]["want"].as_bool() == Some(true);
        }
        privacy_store_save(&store);
    }
    for key in ["zhidie-privacy-lease", "zhidie-privacy-sessions"] {
        if !Config::get_option(key).is_empty() { Config::set_option(key.into(), String::new()); }
    }
    privacy_connections().lock().unwrap().lease = privacy_lease.to_owned();
    let next = Duration::from_secs(v["next"].as_i64().unwrap_or(300).clamp(10, 600) as u64);
    // The default interval would expire the LAN before the next heartbeat could renew it.
    #[cfg(windows)]
    let next = if debug_lan { next.min(LAN_DEBUG_TTL / 5) } else { next };
    let revoked = v["revoked"].as_bool() == Some(true);
    #[cfg(target_os = "macos")]
    if !revoked {
        crate::zhidie_hostmon::apply(&v);
    }
    let rotate = v["rotate"].as_bool() == Some(true);
    let kick = v["kick"].as_bool() == Some(true);
    let rotation;
    #[cfg(windows)]
    let mut stop_requested = false;
    let rotated = {
        let _guard = lease_guard;
        if let Some(left) = v["lease_left"].as_f64() {
            Config::set_option(
                OPT_LEASE_ACTIVE.to_owned(),
                if !revoked && (left == -1.0 || left > 0.0) { "Y" } else { "N" }.to_owned(),
            );
            if left == -1.0 {
                Config::set_option(OPT_DEADLINE.to_owned(), String::new());
            } else if left >= 0.0 && (left > 0.0 || deadline().is_some()) {
                Config::set_option(OPT_DEADLINE.to_owned(), (requested_at + left).to_string());
            }
        }
        if v["support"].is_object() {
            let debug_h1 = if !revoked && v["support"]["allow"].as_bool() == Some(false) {
                v["support"]["debug_h1"].as_str().unwrap_or_default()
            } else {
                ""
            };
            Config::set_option(OPT_DEBUG_H1.to_owned(), debug_h1.to_owned());
            Config::set_option(
                OPT_SUPPORT_ALLOW.to_owned(),
                if !revoked && v["support"]["allow"].as_bool() == Some(false) { "N" } else { "" }.to_owned(),
            );
        }
        let due = deadline().map_or(false, |until| until <= now_seconds());
        {
            let mut otp = OTP.lock().unwrap();
            otp.replace(&v["otp"], &otp_used, now_seconds());
            if due || revoked || kick || Config::get_option(OPT_SUPPORT_ALLOW) == "N" {
                otp.entries.clear();
            }
        }
        if due || revoked {
            Config::set_option(OPT_LEASE_ACTIVE.to_owned(), "N".to_owned());
            Config::set_option(OPT_DEBUG_H1.to_owned(), String::new());
        }
        // A zero lease can arrive without a previously stored deadline. Close even then,
        // before a password change or any acknowledgement can fail.
        #[cfg(windows)]
        if lan_lease_expired() {
            stop_requested = crate::zhidie_lan::apply_platform(&serde_json::json!({ "want": false }));
        }
        #[cfg(windows)]
        crate::zhidie_relogon::apply(&v, relogon_reported.as_deref(),
            Config::get_option(OPT_LEASE_ACTIVE) == "Y", revoked);
        #[cfg(windows)] crate::zhidie_agent_cloud::apply(token, &v);
        rotation = if rotate || kick || revoked || due {
            let rotation = rotate_password();
            if kick || revoked || due {
                disconnect_sessions();
            }
            rotation
        } else {
            Ok(())
        };
        if due && rotation.is_ok() {
            Config::set_option(OPT_DEADLINE.to_owned(), String::new());
        }
        if !revoked && rotation.is_ok() {
            #[cfg(not(target_os = "macos"))]
            if let Some(hosts) = v["hosts"].as_object() {
                apply_direct_network(hosts);
            }
            #[cfg(target_os = "macos")]
            if v["lan"].is_object() {
                crate::zhidie_lan_host_mac::apply_platform(&v["lan"]);
            }
            #[cfg(windows)]
            if v["lan"].is_object() && !lan_lease_expired() {
                stop_requested = crate::zhidie_lan::apply_platform(&v["lan"]);
            }
        }
        rotate || kick || revoked || due
    };
    #[cfg(windows)]
    let stopped = if stop_requested || lan_lease_expired() {
        crate::zhidie_lan::confirm_stopped(token)
    } else {
        Ok(())
    };
    #[cfg(windows)]
    if let Some(job) = v["local_cleanup_job"].as_str() {
        let error = crate::zhidie_jobs::local_cleanup_reserve(&serde_json::json!({
            "job": job, "finish": true, "expected_token": token
        }));
        if !error.is_empty() {
            hbb_common::throttled_log!(Duration::from_secs(60), warn,
                "zhidie: cleanup reservation recovery failed");
        }
    }
    rotation?;
    #[cfg(windows)]
    stopped?;
    crate::zhidie_jobs::reject_unsupported(token, &v["t3"]);
    if revoked {
        report_rotated(token, privacy_lease)?;
        let _guard = LEASE_LOCK.lock().unwrap();
        if !heartbeat_matches(token, &Config::get_option(OPT_TOKEN)) {
            return Ok(HEARTBEAT);
        }
        #[cfg(target_os = "macos")]
        crate::zhidie_hostmon::apply_revoked();
        log::info!("zhidie: platform released this machine");
        Config::set_option(OPT_TOKEN.to_owned(), String::new());
        Config::set_option(OPT_DEADLINE.to_owned(), String::new());
        Config::set_option(OPT_DEBUG_H1.to_owned(), String::new());
        Config::set_option(OPT_SUPPORT_ALLOW.to_owned(), String::new());
        // Discard any manual request queued while the revocation report was in flight.
        #[cfg(windows)]
        crate::zhidie_lan::apply_platform(&serde_json::json!({ "want": false }));
        Config::set_option(OPT_LEASE_ACTIVE.to_owned(), String::new());
        #[cfg(not(target_os = "macos"))]
        apply_direct_network(&serde_json::Map::new());
        return Ok(next);
    }
    #[cfg(windows)]
    crate::zhidie_relogon::report_handover(token, &v);
    #[cfg(windows)]
    if crate::zhidie_jobs::cleanup_in_progress() {
        return Ok(next.min(Duration::from_secs(10)));
    }
    report_rotated(token, privacy_lease)?;
    let _guard = LEASE_LOCK.lock().unwrap();
    if !heartbeat_matches(token, &Config::get_option(OPT_TOKEN)) {
        return Ok(HEARTBEAT);
    }
    if rotated {
        log::info!("zhidie: password rotated");
    }
    #[cfg(windows)]
    if let Some(update) = update {
        offer_host_update(update, token);
    }
    #[cfg(target_os = "macos")]
    if let Some(offer) = v.get("update_signed") {
        crate::zhidie_update_mac::offer(offer);
    }
    crate::zhidie_jobs::heartbeat(&v["t3"]);
    Ok(next)
}

#[cfg(any(windows, test))]
const HOSTS_BEGIN: &str = "# zhidie-begin (managed by 知迭云电脑, do not edit)";
#[cfg(any(windows, test))]
const HOSTS_END: &str = "# zhidie-end";

/// Windows cloud PCs write direct addresses to hosts and use raw TCP; an empty map undoes both.
/// Macs (rental slots and host: machines alike) persist validated direct addresses for relay TCP connections only.
/// Missing/empty hosts or revocation clears the table; macOS system and WebSocket settings stay untouched.
/// Other platforms do nothing.
#[cfg(not(any(windows, target_os = "macos")))]
fn apply_direct_network(_hosts: &serde_json::Map<String, serde_json::Value>) {}

#[cfg(target_os = "macos")]
fn apply_direct_network(response: &serde_json::Value) {
    let hosts = direct_hosts_option(response);
    if Config::get_option(OPT_DIRECT_HOSTS) != hosts {
        Config::set_option(OPT_DIRECT_HOSTS.to_owned(), hosts);
    }
}

#[cfg(any(target_os = "macos", test))]
fn direct_hosts_option(response: &serde_json::Value) -> String {
    if response["revoked"].as_bool() == Some(true) {
        return String::new();
    }
    let Some(hosts) = response["hosts"].as_object() else {
        return String::new();
    };
    let hosts: serde_json::Map<String, serde_json::Value> = hosts
        .iter()
        .filter_map(|(name, ip)| {
            let ip = ip.as_str()?;
            let valid = name.ends_with(".fancr.top")
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
                && ip.parse::<std::net::IpAddr>().is_ok();
            valid.then(|| (name.to_owned(), serde_json::Value::String(ip.to_owned())))
        })
        .collect();
    if hosts.is_empty() {
        String::new()
    } else {
        serde_json::Value::Object(hosts).to_string()
    }
}

#[cfg(any(target_os = "macos", test))]
fn rewrite_direct_endpoint(
    endpoint: &str,
    hosts: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    if endpoint.contains("://") {
        return None;
    }
    let (host, port) = endpoint.rsplit_once(':')?;
    if !host.ends_with(".fancr.top") {
        return None;
    }
    let ip = hosts.get(host)?.as_str()?.parse::<std::net::IpAddr>().ok()?;
    Some(std::net::SocketAddr::new(ip, port.parse().ok()?).to_string())
}

#[cfg(target_os = "macos")]
pub(crate) fn direct_relay_endpoint(endpoint: &str) -> Option<String> {
    let hosts = serde_json::from_str(&Config::get_option(OPT_DIRECT_HOSTS)).ok()?;
    rewrite_direct_endpoint(endpoint, &hosts)
}

#[cfg(any(windows, test))]
fn direct_network_block(hosts: &serde_json::Map<String, serde_json::Value>) -> ResultType<Vec<String>> {
    let block: Vec<String> = hosts
        .iter()
        .filter_map(|(name, ip)| {
            let ip = ip.as_str()?;
            let valid = ip.parse::<std::net::IpAddr>().is_ok()
                && name.ends_with(".fancr.top")
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
            valid.then(|| format!("{ip} {name}"))
        })
        .collect();
    if block.len() != hosts.len() {
        bail!("直连地址无效，已保留原配置");
    }
    Ok(block)
}

#[cfg(windows)]
fn apply_direct_network(hosts: &serde_json::Map<String, serde_json::Value>) {
    if let Err(e) = direct_network_block(hosts).and_then(|block| write_hosts_block(&hosts_path(), &block)) {
        hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie: hosts update failed: {e}");
        return;
    }
    let ws = if hosts.is_empty() { "" } else { "N" };
    if Config::get_option(OPT_WEBSOCKET) != ws {
        Config::set_option(OPT_WEBSOCKET.to_owned(), ws.to_owned());
    }
}

#[cfg(windows)]
fn hosts_path() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
        std::path::Path::new(&root).join("System32\\drivers\\etc\\hosts")
    }
    #[cfg(not(windows))]
    {
        std::path::PathBuf::from("/etc/hosts")
    }
}

#[cfg(any(windows, test))]
fn replace_hosts_block(old: &[u8], lines: &[String]) -> ResultType<Vec<u8>> {
    let mut new = Vec::with_capacity(old.len());
    let mut inside = false;
    let mut seen = false;
    for raw_line in old.split_inclusive(|b| *b == b'\n') {
        let line = String::from_utf8_lossy(raw_line);
        let marker = line.strip_suffix("\r\n").or_else(|| line.strip_suffix('\n')).unwrap_or(&line);
        // Older hosts matched prefixes. Never let a noncanonical end be swallowed as data.
        let prefix = marker.trim_start_matches('\u{feff}').trim_start();
        match marker {
            HOSTS_BEGIN if !seen => {
                seen = true;
                inside = true;
            }
            HOSTS_END if inside => inside = false,
            _ if prefix.starts_with("# zhidie-begin") || prefix.starts_with(HOSTS_END) => {
                bail!("hosts 中的知迭标记有歧义、重复或未配对，请手动修复 hosts 文件");
            }
            _ if !inside => new.extend_from_slice(raw_line),
            _ => {}
        }
    }
    if inside {
        bail!("hosts 中的知迭标记缺少结束行，请手动修复 hosts 文件");
    }
    if !lines.is_empty() {
        if !new.is_empty() && !new.ends_with(b"\n") {
            new.extend_from_slice(b"\r\n");
        }
        new.extend_from_slice(HOSTS_BEGIN.as_bytes());
        for l in lines {
            new.extend_from_slice(b"\r\n");
            new.extend_from_slice(l.as_bytes());
        }
        new.extend_from_slice(b"\r\n");
        new.extend_from_slice(HOSTS_END.as_bytes());
        new.extend_from_slice(b"\r\n");
    }
    Ok(new)
}

#[cfg(windows)]
fn restore_hosts_backup(path: &std::path::Path, backup: &std::path::Path) -> ResultType<()> {
    use windows::{core::HSTRING, Win32::Storage::FileSystem::MoveFileW};

    let saved = HSTRING::from(backup);
    let destination = HSTRING::from(path);
    // MoveFileW never overwrites a later save, including one during a retry.
    for delay in [0, 50, 100, 200] {
        if delay != 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        if unsafe { MoveFileW(&saved, &destination) }.is_ok() {
            return Ok(());
        }
    }
    bail!("hosts 恢复失败，原路径可能缺失，未删除同目录的 .zhidie-hosts-*.bak 备份，请手动检查")
}

#[cfg(windows)]
fn write_hosts_block(path: &std::path::Path, lines: &[String]) -> ResultType<()> {
    use std::{fs, io::{Read, Write}, os::windows::{fs::OpenOptionsExt, io::AsRawHandle}};
    use windows::{
        core::HSTRING,
        Win32::{
            Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE},
            Storage::FileSystem::{
                FileDispositionInfo, GetFileInformationByHandle, ReplaceFileW, SetFileInformationByHandle,
                BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, REPLACE_FILE_FLAGS,
            },
        },
    };

    fn identity(file: &fs::File) -> ResultType<(u32, u32, u32)> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || info.nNumberOfLinks != 1 {
            bail!("hosts 文件为链接，无法安全替换");
        }
        Ok((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
    }

    fn discard(file: &fs::File) -> ResultType<()> {
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true.into() };
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()), FileDispositionInfo,
                (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        }?;
        Ok(())
    }

    let open_locked = |path: &std::path::Path| fs::OpenOptions::new()
        .access_mode(GENERIC_READ.0 | DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).share_mode(FILE_SHARE_READ.0).open(path);
    let mut options = fs::OpenOptions::new();
    options.read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    let mut original = options.share_mode(FILE_SHARE_READ.0).open(path)?;
    let old_id = identity(&original)?;
    let mut old = Vec::new();
    original.read_to_end(&mut old)?;
    let new = replace_hosts_block(&old, lines)?;
    if new == old {
        return Ok(());
    }
    if original.metadata()?.permissions().readonly() {
        bail!("hosts 文件为只读，已保留原配置");
    }
    drop(original);
    // Require the same write access as the original in-place update, without truncating.
    let original = options.write(true).share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0).open(path)?;
    if identity(&original)? != old_id || fs::read(path)? != old {
        bail!("hosts 已被其他程序修改，请重试");
    }
    let temp = path.with_file_name(format!(".zhidie-hosts-{}.tmp", uuid::Uuid::new_v4()));
    let backup = temp.with_extension("bak");
    if backup.try_exists()? {
        bail!("hosts 临时备份已存在，请重试");
    }
    let mut file = fs::OpenOptions::new().write(true).create_new(true).share_mode(0)
        .access_mode(GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0).open(&temp)?;
    let new_id = identity(&file).map_err(|error| {
        if discard(&file).is_err() {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie: cannot remove empty hosts temporary file");
        }
        error
    })?;
    let mut replaced = false;
    let result = (|| -> ResultType<()> {
        file.write_all(&new)?;
        file.sync_all()?;
        drop(file);
        let destination = HSTRING::from(path);
        let source = HSTRING::from(temp.as_path());
        let saved = HSTRING::from(backup.as_path());
        if fs::read(path)? != old {
            bail!("hosts 已被其他程序修改，请重试");
        }
        // Keep the DACL merge mandatory. On error 1177 Windows may have moved the original
        // to the backup name; MoveFileW restores it without overwriting a concurrent save.
        let replacement = unsafe {
            ReplaceFileW(&destination, &source, &saved, REPLACE_FILE_FLAGS(0), None, None)
        };
        drop(original);
        if let Err(error) = replacement {
            if error.code() == windows::core::HRESULT::from_win32(1177)
                || !matches!(path.try_exists(), Ok(true)) || matches!(backup.try_exists(), Ok(true)) {
                restore_hosts_backup(path, &backup)?;
            }
            return Err(error.into());
        }
        replaced = true;
        let mut previous = open_locked(&backup)
            .map_err(|_| anyhow!("无法核验 hosts 原文件，请检查同目录备份"))?;
        let previous_id = identity(&previous)?;
        let mut contents = Vec::new();
        previous.read_to_end(&mut contents)?;
        let mut current = open_locked(path)
            .map_err(|_| anyhow!("无法核验 hosts 替换结果，请检查同目录备份"))?;
        let mut written = Vec::new();
        current.read_to_end(&mut written)?;
        if identity(&current)? != new_id || written != new {
            bail!("hosts 替换后又被修改，已保留同目录备份");
        }
        if previous_id != old_id || contents != old {
            // Discard only our own, still unchanged replacement, by its locked handle.
            discard(&current).map_err(|_| anyhow!("hosts 并发保存后无法回退，已保留同目录备份"))?;
            drop(current);
            drop(previous);
            restore_hosts_backup(path, &backup)?;
            bail!("hosts 已被其他程序修改，已恢复其保存的版本，请重试");
        }
        if discard(&previous).is_err() {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie: cannot remove verified hosts backup");
        }
        Ok(())
    })();
    if !replaced {
        let cleaned = match open_locked(&temp) {
            Ok(file) => matches!(identity(&file), Ok(id) if id == new_id) && discard(&file).is_ok(),
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        };
        if !cleaned {
            hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie: cannot remove hosts temporary file");
        }
    }
    result?;
    hbb_common::throttled_log!(Duration::from_secs(60), info, "zhidie: hosts updated ({} entries)", lines.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{base64, OneTimePasswords};
    use sha2::{Digest, Sha256};

    #[test]
    fn stale_heartbeat_cannot_release_new_binding() {
        assert!(super::heartbeat_matches("old", "old"));
        assert!(!super::heartbeat_matches("old", "new"));
        assert!(!super::heartbeat_matches("old", ""));
        assert!(!super::heartbeat_matches("", ""));
    }

    #[test]
    fn agent_debug_allows_unrented_cloud_until_revoked() {
        use super::{AgentLease::*, PrivacyStore};
        use serde_json::json;

        let mut store = PrivacyStore { lease: "lease".into(), ..Default::default() };
        let debug = json!({"agent_debug": true, "lease_left": 0});
        for end in [
            json!({"agent_debug": true, "revoked": true}),
            json!({"agent_debug": false}),
            json!({"agent_debug": "true"}),
        ] {
            store.update_agent_debug("device", &debug);
            assert_eq!(store.agent_lease("device", "N", None, 10.0), Active);
            assert_eq!(store.agent_lease("device", "Y", Some(10.0), 10.0), Active);
            store.update_agent_debug("device", &end);
            assert_eq!(store.agent_lease("device", "N", None, 10.0), Ended);
            assert_eq!(store.agent_lease("device", "Y", Some(10.0), 10.0), Ended);
            assert_eq!(store.agent_lease("device", "Y", Some(11.0), 10.0), Active);
            assert_eq!(store.agent_lease("device", "", None, 10.0), Unknown);
        }
    }

    #[test]
    fn agent_debug_restart_requires_same_token_and_privacy_lease() {
        use super::{AgentLease::*, PrivacyStore};
        use serde_json::json;

        let mut store: PrivacyStore =
            serde_json::from_value(json!({"lease":"original", "entries":[]})).unwrap();
        let status = |s: &PrivacyStore, token: &str| s.agent_lease(token, "N", None, 0.0);
        assert_eq!(status(&store, "device"), Ended);
        store.update_agent_debug("device", &json!({"agent_debug": true}));
        let restart = |s: &PrivacyStore| serde_json::from_slice::<PrivacyStore>(&serde_json::to_vec(s).unwrap()).unwrap();
        let mut restored = restart(&store);
        assert_eq!(status(&restored, "device"), Active);
        assert_eq!(status(&restored, "other"), Ended);
        assert_eq!(status(&restored, ""), Ended);
        store.update_agent_debug("device", &json!({"lease_left": 0}));
        assert_eq!(status(&restart(&store), "device"), Ended);
        restored.lease = "next".into();
        assert_eq!(status(&restored, "device"), Ended);
        restored.lease.clear();
        restored.update_agent_debug("device", &json!({"agent_debug": true}));
        assert_eq!(status(&restored, "device"), Ended);
        restored.lease = "original".into();
        restored.agent_debug = json!(true);
        assert_eq!(status(&restored, "device"), Ended);
    }

    fn unrented_lan_expired(store: &super::PrivacyStore, token: &str, now: f64) -> bool {
        super::lan_expired_at("N", None, now, || store.lan_debug_active(token, now))
    }

    #[test]
    fn lan_debug_ends_on_omission_or_revocation() {
        use serde_json::json;

        let mut store = super::PrivacyStore { lease: "lease".into(), ..Default::default() };
        let debug = json!({"agent_debug": true, "lease_left": 0, "lan": {"want": true}});
        let expired_with_deadline = |s: &super::PrivacyStore, now| {
            super::lan_expired_at("Y", Some(12.0), now, || s.lan_debug_active("device", now))
        };
        for end in [json!({"lease_left": 0}), json!({"agent_debug": true, "revoked": true})] {
            store.record_debug_heartbeat("device", &debug, 10.0);
            assert!(!unrented_lan_expired(&store, "device", 10.0));
            assert!(!expired_with_deadline(&store, 12.0));
            store.record_debug_heartbeat("device", &end, 13.0);
            assert!(unrented_lan_expired(&store, "device", 13.0));
        }
        assert!(!expired_with_deadline(&store, 11.0));
        assert!(expired_with_deadline(&store, 12.0));
    }

    #[test]
    fn lan_debug_stops_on_token_or_privacy_lease_change() {
        let mut store = super::PrivacyStore { lease: "old".into(), ..Default::default() };
        let debug = serde_json::json!({"agent_debug": true, "lease_left": 0});
        store.record_debug_heartbeat("device", &debug, 10.0);
        assert!(!unrented_lan_expired(&store, "device", 10.0));
        assert!(unrented_lan_expired(&store, "other", 11.0));
        assert!(unrented_lan_expired(&store, "", 11.0));
        store.lease = "new".into();
        assert!(unrented_lan_expired(&store, "device", 11.0));
        store.record_debug_heartbeat("device", &debug, 11.0);
        assert!(unrented_lan_expired(&store, "device", 11.0));
        assert_eq!(store.agent_lease("device", "N", None, 11.0), super::AgentLease::Active);
        store.record_debug_heartbeat("device", &debug, 12.0);
        assert!(!unrented_lan_expired(&store, "device", 12.0));
    }

    #[test]
    fn lan_debug_renewal_and_timeout_survive_restart() {
        use super::{AgentLease, PrivacyStore};

        let mut store = PrivacyStore { lease: "lease".into(), ..Default::default() };
        let debug = serde_json::json!({"agent_debug": true, "lease_left": 0});
        store.update_agent_debug("device", &debug);
        assert!(unrented_lan_expired(&store, "device", 10.0));
        store.record_debug_heartbeat("device", &debug, 10.0);
        store.record_debug_heartbeat("device", &debug, 200.0);
        let restored: PrivacyStore = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
        assert!(unrented_lan_expired(&restored, "device", 199.0));
        assert!(!unrented_lan_expired(&restored, "device", 499.0));
        assert!(unrented_lan_expired(&store, "device", 500.0));
        assert!(unrented_lan_expired(&restored, "device", 500.0));
        assert_eq!(restored.agent_lease("device", "N", None, 500.0), AgentLease::Active);
    }

    #[test]
    fn lan_stays_off_after_deadline_is_cleared() {
        assert!(super::lease_expired("Y", Some(10.0), 10.0));
        assert!(super::lease_expired("N", None, 11.0));
        assert!(!super::lease_expired("Y", Some(20.0), 11.0));
        assert!(!super::lease_expired("Y", None, 11.0));
    }

    #[test]
    fn privacy_ack_preserves_new_and_unreported_events() {
        use serde_json::json;
        let mut entries: Vec<_> = (0..11).map(|id| json!({"session": id})).collect();
        let batch = super::privacy_batch(&entries);
        assert_eq!(batch.len(), 10);
        entries[0]["end_ms"] = json!(123);
        entries.push(json!({"session": 11}));
        assert!(super::acknowledge_privacy(&mut entries, &batch));
        assert_eq!(entries, vec![json!({"session": 0, "end_ms": 123}),
            json!({"session": 10}), json!({"session": 11})]);
        assert!(!super::acknowledge_privacy(&mut entries, &[]));
    }

    #[cfg(windows)]
    #[test]
    fn hosts_backup_restoration_never_overwrites_later_save() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("zhidie-hosts-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("hosts");
        let backup = dir.join("original.bak");
        fs::write(&backup, b"original").unwrap();
        fs::write(&path, b"later save").unwrap();
        assert!(super::restore_hosts_backup(&path, &backup).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"later save".as_slice());
        assert_eq!(fs::read(&backup).unwrap(), b"original".as_slice());
        fs::remove_file(&path).unwrap();
        super::restore_hosts_backup(&path, &backup).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"original".as_slice());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn matching_hosts_requires_only_read_access() {
        use std::{fs, os::windows::fs::OpenOptionsExt};
        let path = std::env::temp_dir().join(format!("zhidie-hosts-{}", uuid::Uuid::new_v4()));
        let lines = vec!["192.0.2.2 relay.fancr.top".to_owned()];
        let old = super::replace_hosts_block(b"", &lines).unwrap();
        fs::write(&path, &old).unwrap();
        let lock = fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        super::write_hosts_block(&path, &lines).unwrap();
        assert_eq!(fs::read(&path).unwrap(), old);
        drop(lock);
        fs::remove_file(path).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn hosts_replace_failure_keeps_the_original() {
        use std::{fs, os::windows::fs::OpenOptionsExt};

        let dir = std::env::temp_dir().join(format!("zhidie-hosts-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("hosts");
        let old = b"# custom \xff\r\n127.0.0.1 localhost\r\n";
        fs::write(&path, old).unwrap();
        let lines = vec!["192.0.2.2 relay.fancr.top".to_owned()];
        let lock = fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        assert!(super::write_hosts_block(&path, &lines).is_err());
        assert_eq!(fs::read(&path).unwrap(), old.as_slice());
        drop(lock);
        super::write_hosts_block(&path, &lines).unwrap();
        assert_eq!(fs::read(&path).unwrap(), super::replace_hosts_block(old, &lines).unwrap());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn direct_network_rejects_partial_maps() {
        let mut hosts = serde_json::Map::new();
        assert!(super::direct_network_block(&hosts).unwrap().is_empty());
        hosts.insert("relay.fancr.top".into(), serde_json::json!("192.0.2.1"));
        assert_eq!(super::direct_network_block(&hosts).unwrap(), vec!["192.0.2.1 relay.fancr.top"]);
        hosts.insert("other.fancr.top".into(), serde_json::json!("invalid"));
        assert!(super::direct_network_block(&hosts).is_err());
    }

    #[test]
    fn hosts_rejects_ambiguous_or_unpaired_markers() {
        use super::{HOSTS_BEGIN as begin, HOSTS_END as end};
        for text in [
            format!("{begin} (example)\n127.0.0.1 local\n{end}\n"),
            format!("{begin}\n{begin}\n{end}\n"),
            format!("{begin}\n{end}\n{begin}\n{end}\n"),
            format!("{end}\n"),
            format!("{begin}\n{end}\t\n"),
        ] {
            assert!(super::replace_hosts_block(text.as_bytes(), &[]).is_err());
        }
    }

    #[test]
    fn hosts_rejects_trailing_space_where_head_preserved_user_mapping() {
        use super::{HOSTS_BEGIN, HOSTS_END};
        let old = format!("{HOSTS_BEGIN}\r\n{HOSTS_END} \r\n192.0.2.1 user.local\r\n{HOSTS_END}\r\n");
        // HEAD left the block at the first line starting with HOSTS_END.
        let mut lines = old.lines().skip_while(|line| !line.starts_with(HOSTS_END));
        assert_eq!(lines.nth(1), Some("192.0.2.1 user.local"));
        assert!(super::replace_hosts_block(old.as_bytes(), &[]).is_err());
        #[cfg(windows)]
        {
            let path = std::env::temp_dir().join(format!("zhidie-hosts-{}", uuid::Uuid::new_v4()));
            std::fs::write(&path, old.as_bytes()).unwrap();
            assert!(super::write_hosts_block(&path, &[]).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), old.as_bytes());
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn direct_hosts_cover_rental_and_host_machines() {
        let mut response = serde_json::json!({ "hosts": { "relay.fancr.top": "43.160.221.131" } });
        let rental = super::direct_hosts_option(&response);
        assert!(!rental.is_empty());
        // A host: machine sits in the same data centre: hostmon must not send it back through HK.
        for hostmon in [serde_json::Value::Null, serde_json::json!(false), serde_json::json!({})] {
            response["hostmon"] = hostmon;
            assert_eq!(super::direct_hosts_option(&response), rental);
        }
        response["revoked"] = serde_json::json!(true);
        assert!(super::direct_hosts_option(&response).is_empty());
        for response in [serde_json::Value::Null, serde_json::json!({}), serde_json::json!({ "hosts": {} })] {
            assert!(super::direct_hosts_option(&response).is_empty());
        }
    }

    #[test]
    fn direct_hosts_filter_and_json_round_trip() {
        let response = serde_json::json!({ "hosts": {
            "relay.fancr.top": "43.160.221.131",
            "v6.fancr.top": "2001:db8::1",
            "other.example": "192.0.2.1",
            "relay.fancr.top.example": "192.0.2.1",
            "bad name.fancr.top": "192.0.2.1",
            "invalid.fancr.top": "not-an-ip",
            "number.fancr.top": 123
        } });
        let encoded = super::direct_hosts_option(&response);
        let restored: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(serde_json::Value::Object(restored.clone()), serde_json::json!({
            "relay.fancr.top": "43.160.221.131", "v6.fancr.top": "2001:db8::1"
        }));
        assert_eq!(super::rewrite_direct_endpoint("relay.fancr.top:21117", &restored),
            Some("43.160.221.131:21117".to_owned()));
        assert!(super::direct_hosts_option(&serde_json::json!({
            "hosts": { "relay.fancr.top": "not-an-ip" }
        })).is_empty());
    }

    #[test]
    fn direct_endpoint_rewrites_only_mapped_tcp_hosts() {
        let hosts = serde_json::json!({
            "relay.fancr.top": "43.160.221.131", "v6.fancr.top": "2001:db8::1",
            "invalid.fancr.top": "not-an-ip", "210.16.123.182": "43.160.221.131"
        });
        let hosts = hosts.as_object().unwrap();
        assert_eq!(super::rewrite_direct_endpoint("relay.fancr.top:21117", hosts),
            Some("43.160.221.131:21117".to_owned()));
        assert_eq!(super::rewrite_direct_endpoint("v6.fancr.top:21117", hosts),
            Some("[2001:db8::1]:21117".to_owned()));
        for endpoint in [
            "ws://relay.fancr.top:21117", "wss://relay.fancr.top/ws/relay",
            "210.16.123.182:21117", "[2001:db8::1]:21117", "missing.fancr.top:21117",
            "invalid.fancr.top:21117", "relay.fancr.top", "relay.fancr.top:bad",
            "relay.fancr.top:65536",
        ] {
            assert_eq!(super::rewrite_direct_endpoint(endpoint, hosts), None, "{endpoint}");
        }
    }

    #[test]
    fn hosts_replacement_preserves_bytes_outside_managed_block() {
        let prefix = b"\xef\xbb\xbf# local \xff\r\n127.0.0.1 localhost\n\n";
        let suffix = b"# custom \xfe\n192.0.2.1 local.test  \t";
        let mut old = prefix.to_vec();
        old.extend_from_slice(format!("{}\n192.0.2.2 old.fancr.top\n{}\n",
            super::HOSTS_BEGIN, super::HOSTS_END).as_bytes());
        old.extend_from_slice(suffix);
        let lines = vec!["192.0.2.3 new.fancr.top".to_owned()];
        let mut expected = prefix.to_vec();
        expected.extend_from_slice(suffix);
        expected.extend_from_slice(format!("\r\n{}\r\n{}\r\n{}\r\n",
            super::HOSTS_BEGIN, lines[0], super::HOSTS_END).as_bytes());
        let new = super::replace_hosts_block(&old, &lines).unwrap();
        assert_eq!(new, expected);
        assert_eq!(super::replace_hosts_block(&new, &lines).unwrap(), new);
    }

    #[test]
    fn hosts_removal_preserves_unmanaged_content_exactly() {
        let old = format!("# local\r\n{}\r\n192.0.2.2 old.fancr.top\r\n{}\r\n",
            super::HOSTS_BEGIN, super::HOSTS_END);
        let mut old = old.into_bytes();
        old.extend_from_slice(b"# custom \xff\n\n  \t");
        assert_eq!(super::replace_hosts_block(&old, &[]).unwrap(),
            b"# local\r\n# custom \xff\n\n  \t".to_vec());
        let unmanaged = b"# custom \xff\r\n127.0.0.1 localhost  \t";
        assert_eq!(super::replace_hosts_block(unmanaged, &[]).unwrap(), unmanaged.to_vec());
    }

    #[test]
    fn hosts_unterminated_block_is_rejected_without_rewriting() {
        let old = format!("127.0.0.1 localhost\n{}\n192.0.2.1 local.test\n", super::HOSTS_BEGIN);
        assert!(super::replace_hosts_block(old.as_bytes(), &[]).is_err());
    }

    #[test]
    fn hash_matches_controller_storage() {
        let h1 = hbb_common::config::compute_permanent_password_h1("p@ss", "salt");
        let expect = hbb_common::sodiumoxide::base64::encode(
            h1,
            hbb_common::sodiumoxide::base64::Variant::Original,
        );
        assert_eq!(super::password_hash("p@ss", "salt"), expect);
    }

    #[test]
    fn otp_replacement_excludes_used_and_only_acknowledges_reported_prefixes() {
        let first = super::password_hash("first", "salt");
        let second = super::password_hash("second", "salt");
        let first_h1 = base64::decode(&first, base64::Variant::Original).unwrap();
        let second_h1 = base64::decode(&second, base64::Variant::Original).unwrap();
        let response = serde_json::json!([
            { "h1": first, "until": 200 }, { "h1": second, "until": 200 },
        ]);
        let mut otp = OneTimePasswords { entries: Vec::new(), used: Vec::new() };
        otp.replace(&response, &[], 100.0);
        assert!(otp.consume(100.0, |h1| h1 == first_h1.as_slice()));
        let reported = otp.used.clone();
        assert_eq!(reported, vec![first[..12].to_owned()]);
        // A second use happens after the heartbeat request captured its acknowledgement list.
        assert!(otp.consume(100.0, |h1| h1 == second_h1.as_slice()));
        otp.replace(&response, &reported, 100.0);
        assert!(!otp.consume(100.0, |_| true));
        assert_eq!(otp.used, vec![second[..12].to_owned()]);
        let reported = otp.used.clone();
        otp.replace(&serde_json::json!([]), &reported, 100.0);
        assert!(otp.used.is_empty());

        otp.replace(&response, &[], 100.0);
        otp.replace(&serde_json::json!([]), &[], 100.0);
        assert!(!otp.consume(100.0, |_| true));
    }

    #[test]
    fn otp_verifies_decoded_h1_once_and_rejects_expiry() {
        let encoded = super::password_hash("one-time", "salt");
        let h1 = base64::decode(&encoded, base64::Variant::Original).unwrap();
        let mut hash = Sha256::new();
        hash.update(&h1);
        hash.update(b"challenge");
        let password = hash.finalize();
        let response = serde_json::json!([{ "h1": encoded, "until": 200 }]);
        let mut otp = OneTimePasswords { entries: Vec::new(), used: Vec::new() };
        otp.replace(&response, &[], 100.0);
        assert!(!otp.consume(100.0, |_| false));
        assert!(otp.consume(100.0, |candidate| {
            let mut hash = Sha256::new();
            hash.update(candidate);
            hash.update(b"challenge");
            hash.finalize()[..] == password[..]
        }));
        assert!(!otp.consume(100.0, |_| true));
        otp.used.clear();
        otp.replace(&response, &[], 199.0);
        assert!(!otp.consume(200.0, |_| panic!("expired OTP reached verifier")));
    }
}

// ---- 云电脑画面上限：1920×1080、30 帧（第十一版，用户决定「1080p 30帧」）----
// Cloud PCs encode on the CPU. Applies only to a bound incoming-only Windows host, whatever
// client version connects; ordinary ZhidieDesk being controlled is unchanged.
pub const CLOUD_PC_MAX_FPS: u32 = 30;
pub const CLOUD_PC_MAX_WIDTH: usize = 1920;
pub const CLOUD_PC_MAX_HEIGHT: usize = 1080;

pub fn cloud_pc_capped() -> bool {
    cfg!(windows) && config::is_incoming_only() && device_bound()
}

/// Whether the controller may switch a cloud PC display to `width`×`height`.
pub fn cloud_pc_resolution_allowed(width: usize, height: usize) -> bool {
    !cloud_pc_capped() || (width <= CLOUD_PC_MAX_WIDTH && height <= CLOUD_PC_MAX_HEIGHT)
}

/// At session start: every captured display larger than 1080p switches to the largest mode
/// within 1920×1080 that keeps its aspect ratio. Not restored on disconnect (nobody sits at a
/// cloud PC); a display without such a mode is left alone and logged once.
#[cfg(windows)]
pub fn cap_cloud_pc_displays() {
    if !cloud_pc_capped() {
        return;
    }
    if std::thread::Builder::new()
        .name("zhidie-cloud-pc-cap".to_owned())
        .spawn(|| {
            // Again later: a virtual display the capture plugs in (no physical one, a slow
            // driver install) may not exist yet on the first pass. The rustdesk IDD headless
            // display is 1920x1080 already, and Parallels cloud PCs keep their own adapter, so
            // this is a backstop. Displays within 1080p are skipped, so repeats are harmless.
            for wait in [0, 5, 30] {
                std::thread::sleep(std::time::Duration::from_secs(wait));
                cap_cloud_pc_displays_once();
            }
        }).is_err()
    {
        hbb_common::throttled_log!(Duration::from_secs(60), warn, "zhidie: cannot start display limit worker");
    }
}

#[cfg(windows)]
fn cap_cloud_pc_displays_once() {
    static NO_MODE: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let Ok(displays) = crate::server::display_service::try_get_displays() else {
        return;
    };
    for display in displays {
        let name = display.name();
        let Ok(current) = crate::platform::current_resolution(&name) else {
            continue;
        };
        let (width, height) = (current.width as usize, current.height as usize);
        if width == 0 || height == 0
            || (width <= CLOUD_PC_MAX_WIDTH && height <= CLOUD_PC_MAX_HEIGHT)
        {
            continue;
        }
        let target = crate::platform::resolutions(&name)
            .into_iter()
            .map(|r| (r.width as usize, r.height as usize))
            .filter(|&(w, h)| {
                w > 0 && h > 0 && w <= CLOUD_PC_MAX_WIDTH && h <= CLOUD_PC_MAX_HEIGHT
                    && w * height == h * width
            })
            .max_by_key(|&(w, h)| w * h);
        let Some((w, h)) = target else {
            let mut logged = NO_MODE.lock().unwrap();
            if !logged.contains(&name) {
                logged.push(name.clone());
                log::warn!(
                    "zhidie cloud pc: '{}' is {}x{} and offers no mode within 1920x1080 at that aspect ratio; left unchanged",
                    name, width, height
                );
            }
            continue;
        };
        let result = match crate::virtual_display_manager::rustdesk_idd::change_resolution_if_is_virtual_display(
            &name, w as _, h as _,
        ) {
            Some(true) => Ok(()),
            Some(false) => Err(anyhow!("virtual display refused the mode")),
            None => crate::platform::change_resolution(&name, w, h),
        };
        match result {
            Ok(()) => log::info!("zhidie cloud pc: '{}' {}x{} -> {}x{}", name, width, height, w, h),
            Err(e) => log::warn!("zhidie cloud pc: '{}' could not switch to {}x{}: {}", name, w, h, e),
        }
    }
}
