use super::*;
use crate::zhidie_ssh::{ssh_config_with_targets, ssh_failure, ssh_fingerprint, ssh_note};
use std::{collections::BTreeMap, ffi::{OsStr, OsString}, os::windows::{
    ffi::{OsStrExt, OsStringExt}, fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle,
}};
use windows::{core::{Interface, PCWSTR}, Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE, RPC_E_CHANGED_MODE},
    Storage::FileSystem::{SetFileInformationByHandle, FileDispositionInfo, DELETE,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ},
    System::Com,
    UI::Shell::{self, IShellLinkW},
}};

const SHORTCUT_REMOVE_WARNING: &str = "桌面上的快捷方式没能删除，请手动删除";
const MAX_SHORTCUT_BYTES: usize = 64 * 1024;

#[derive(serde::Deserialize, serde::Serialize)]
struct RegisteredTarget {
    #[serde(flatten)]
    target: SshTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shortcut: Option<PathBuf>,
}

fn read_targets(registry: &Path) -> Result<BTreeMap<String, RegisteredTarget>> {
    match read_plain_config(registry)? {
        Some(text) if !text.is_empty() => serde_json::from_str(&text)
            .map_err(|_| "云电脑上的服务器列表已损坏".to_owned()),
        _ => Ok(BTreeMap::new()),
    }
}

fn save_targets(registry: &Path, targets: &BTreeMap<String, RegisteredTarget>) -> Result<()> {
    replace_file(registry, &serde_json::to_string_pretty(targets)
        .map_err(|_| "无法保存服务器列表".to_owned())?)
}

fn read_text(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(_) => Err("无法读取 SSH 配置".to_owned()),
    }
}

fn openssh_path(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join("OpenSSH").join(format!("{name}.exe"))
}

fn openssh(name: &str) -> Result<PathBuf> {
    let exe = openssh_path(name);
    if exe.is_file() { Ok(exe) } else { Err("云电脑没有 OpenSSH 客户端（Windows 可选功能“OpenSSH 客户端”）".to_owned()) }
}

/// Writes `path` through a temporary file next to it, so a reader never sees half a file.
fn replace_file(path: &Path, text: &str) -> Result<()> {
    let _pins = pin_directories(path.parent().ok_or_else(|| "配置路径无效".to_owned())?)?;
    if is_reparse(path) { return Err("配置文件无效".to_owned()); }
    let mut temp = path.as_os_str().to_owned();
    temp.push(".zhidie");
    let temp = PathBuf::from(temp);
    let written = fs::write(&temp, text.as_bytes()).and_then(|()| fs::rename(&temp, path));
    if written.is_err() { let _ = fs::remove_file(&temp); }
    written.map_err(|_| "无法写入配置文件".to_owned())
}

fn restrict_private_key(path: &Path) -> Result<()> {
    let _pins = pin_directories(path.parent().ok_or_else(|| "SSH 密钥路径无效".to_owned())?)?;
    let file = OpenOptions::new().access_mode(0x00020000 | 0x00040000).share_mode(3)
        .custom_flags(0x00200000).open(path).map_err(|_| "无法保护 SSH 私钥".to_owned())?;
    let metadata = file.metadata().map_err(|_| "无法检查 SSH 私钥".to_owned())?;
    if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 {
        return Err("SSH 私钥不是普通文件".to_owned());
    }
    private_file_acl(&file)
}

fn remove_ssh_project_files(project: &Path, note: Option<&str>) -> Result<bool> {
    {
        let _pins = pin_directories(project)?;
        for name in ["CLAUDE.md", "AGENTS.md"] {
            let path = project.join(name);
            let text = read_plain_config(&path)?;
            if note.is_some() && text.as_deref() == note {
                fs::remove_file(&path).map_err(|_| "无法删除服务器项目说明".to_owned())?;
            }
        }
    }
    let _parents = pin_directories(project.parent().ok_or_else(|| "服务器项目路径无效".to_owned())?)?;
    match fs::read_dir(project) {
        Ok(mut entries) => match entries.next() {
            Some(Ok(_)) => return Ok(true),
            Some(Err(_)) => return Err("无法读取服务器项目目录".to_owned()),
            None => {}
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err("无法读取服务器项目目录".to_owned()),
    }
    fs::remove_dir(project).map_err(|_| "无法删除空的服务器项目目录".to_owned())?;
    Ok(false)
}

fn shortcut_name(desktop: &Path, name: &str, reserved: impl Fn(&Path) -> bool) -> Result<PathBuf> {
    let name = name.replace(':', "：");
    for number in 1..=1000 {
        let path = desktop.join(if number == 1 { format!("服务器 {name}.lnk") }
            else { format!("服务器 {name} ({number}).lnk") });
        if reserved(&path) { continue; }
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(win32_detail("无法检查桌面文件", error.raw_os_error())),
            Ok(_) => {}
        }
    }
    Err("找不到可用的桌面快捷方式文件名".to_owned())
}

fn same_shortcut_path(left: &Path, right: &Path) -> bool {
    left.to_str().zip(right.to_str()).is_some_and(|(left, right)| {
        windows_path(left).trim_end_matches('\\') == windows_path(right).trim_end_matches('\\')
    })
}

fn shortcut_path_matches(desktop: &Path, path: &Path, name: &str) -> bool {
    if !path.is_absolute() || !path.parent().is_some_and(|parent| same_shortcut_path(parent, desktop))
        || !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk")) {
        return false;
    }
    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else { return false };
    let prefix = format!("服务器 {}", name.replace(':', "："));
    let Some(suffix) = stem.strip_prefix(&prefix) else { return false };
    suffix.is_empty() || suffix.strip_prefix(" (").and_then(|s| s.strip_suffix(')'))
        .is_some_and(|number| number.parse::<u16>().is_ok_and(|n| {
            (2..=1000).contains(&n) && number == n.to_string()
        }))
}

fn is_our_shortcut(desktop: &Path, path: &Path, target: &Path, arguments: &str,
    ssh: &Path, alias: &str, name: &str) -> bool {
    shortcut_path_matches(desktop, path, name) && same_shortcut_path(target, ssh)
        && valid_ssh_alias(alias) && arguments == format!("zd-{alias}")
}

fn with_shell_link<T>(f: impl FnOnce(&IShellLinkW) -> windows::core::Result<T>) -> windows::core::Result<T> {
    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) { unsafe { Com::CoUninitialize() }; }
    }
    let initialized = unsafe { Com::CoInitializeEx(None, Com::COINIT_APARTMENTTHREADED | Com::COINIT_DISABLE_OLE1DDE) };
    let _com = if initialized == RPC_E_CHANGED_MODE { None } else { initialized.ok()?; Some(ComGuard) };
    let link = unsafe { Com::CoCreateInstance(&Shell::ShellLink, None, Com::CLSCTX_INPROC_SERVER) }?;
    f(&link)
}

fn shortcut_description(name: &str) -> String {
    format!("知迭服务器直连：双击连上 {name}")
}

fn pin_shortcut_directory(path: &Path) -> Result<Vec<fs::File>> {
    let pins = pin_directories(path)?;
    if pins.len() != path.ancestors().count() { return Err("桌面快捷方式目录不存在".to_owned()); }
    Ok(pins)
}

fn inspect_shortcut(desktop: &Path, path: &Path, profile: &Path, ssh: &Path, alias: &str,
    name: &str, delete: bool) -> Result<bool> {
    let unverified = || "无法确认桌面快捷方式属于此服务器".to_owned();
    let parent = path.parent().ok_or_else(unverified)?;
    if !shortcut_path_matches(desktop, path, name) { return Err(unverified()); }
    let _desktop_pins = pin_shortcut_directory(desktop)?;
    let _parent_pins = pin_shortcut_directory(parent)?;
    let actual_desktop = fs::canonicalize(desktop).map_err(|_| unverified())?;
    if fs::canonicalize(parent).map_err(|_| unverified())? != actual_desktop { return Err(unverified()); }

    // Read and delete through the same handle, with writes and renames excluded during verification.
    let access = GENERIC_READ.0 | if delete { DELETE.0 } else { 0 };
    let file = match OpenOptions::new().access_mode(access).share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(win32_detail("无法打开桌面快捷方式", error.raw_os_error())),
    };
    let metadata = file.metadata().map_err(|_| unverified())?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(unverified());
    }
    let mut bytes = Vec::new();
    (&file).take((MAX_SHORTCUT_BYTES + 1) as u64).read_to_end(&mut bytes).map_err(|_| unverified())?;
    if bytes.len() > MAX_SHORTCUT_BYTES { return Err(unverified()); }
    let [target, arguments, working_dir, description] = with_shell_link(|link| {
        let stream = unsafe { Shell::SHCreateMemStream(Some(&bytes)) }.ok_or(windows::core::Error::empty())?;
        let persist: Com::IPersistStream = link.cast()?;
        let mut buffers = std::array::from_fn(|_| vec![0u16; MAX_SHORTCUT_BYTES]);
        let [target, arguments, working_dir, description] = &mut buffers;
        unsafe {
            persist.Load(&stream)?;
            link.GetPath(target, std::ptr::null_mut(), 0)?;
            link.GetArguments(arguments)?;
            link.GetWorkingDirectory(working_dir)?;
            link.GetDescription(description)?;
        }
        Ok(buffers.map(|buffer| OsString::from_wide(buffer.split(|&ch| ch == 0).next().unwrap_or_default())))
    }).map_err(|_| unverified())?;
    if !arguments.to_str().is_some_and(|arguments| {
        is_our_shortcut(desktop, path, Path::new(&target), arguments, ssh, alias, name)
    }) || !same_shortcut_path(Path::new(&working_dir), profile) || description != shortcut_description(name).as_str() {
        return Err(unverified());
    }
    if delete { delete_shortcut_file(&file)?; }
    Ok(true)
}

fn delete_shortcut_file(file: &fs::File) -> Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true.into() };
    unsafe { SetFileInformationByHandle(HANDLE(file.as_raw_handle()), FileDispositionInfo,
        &disposition as *const _ as *const _, std::mem::size_of_val(&disposition) as u32) }
        .map_err(|error| format!("无法删除桌面快捷方式（错误码 0x{:08X}）", error.code().0 as u32))
}

fn remove_shortcut(profile: &Path, path: &Path, alias: &str, name: &str) -> Result<()> {
    let desktop = desktop_folder()?;
    inspect_shortcut(&desktop, path, profile, &openssh_path("ssh"), alias, name, true).map(|_| ())
}

pub(super) fn clear_shortcuts(profile: &Path, check: impl Fn() -> Result<()>) -> Result<()> {
    check()?;
    let keys = profile.join(".ssh").join("zhidie");
    let _pins = pin_directories(&keys)?;
    let mut failed = false;
    for (alias, entry) in read_targets(&keys.join("targets.json"))? {
        if let Some(path) = entry.shortcut.as_deref() {
            check()?;
            failed |= remove_shortcut(profile, path, &alias, &entry.target.name).is_err();
        }
    }
    if failed { Err(SHORTCUT_REMOVE_WARNING.to_owned()) } else { Ok(()) }
}

#[cfg(windows)]
fn desktop_folder() -> Result<PathBuf> {
    let path = unsafe { Shell::SHGetKnownFolderPath(&Shell::FOLDERID_Desktop, Shell::KF_FLAG_DEFAULT, None) }
        .map_err(|_| "找不到当前用户的桌面目录".to_owned())?;
    let desktop = unsafe { path.to_string() };
    unsafe { Com::CoTaskMemFree(Some(path.0.cast())) };
    desktop.map(PathBuf::from).map_err(|_| "无法读取当前用户的桌面路径".to_owned())
}

fn shortcut_bytes(profile: &Path, ssh: &Path, alias: &str, name: &str) -> Result<Vec<u8>> {
    let wide = |text: &OsStr| text.encode_wide().chain(Some(0)).collect::<Vec<_>>();
    let target = wide(ssh.as_os_str());
    let args = wide(OsStr::new(&format!("zd-{alias}")));
    let home = wide(profile.as_os_str());
    let description = wide(OsStr::new(&shortcut_description(name)));
    with_shell_link(|link| unsafe {
        link.SetPath(PCWSTR(target.as_ptr()))?;
        link.SetArguments(PCWSTR(args.as_ptr()))?;
        link.SetWorkingDirectory(PCWSTR(home.as_ptr()))?;
        link.SetDescription(PCWSTR(description.as_ptr()))?;
        let stream = Shell::SHCreateMemStream(None).ok_or(windows::core::Error::empty())?;
        let persist: Com::IPersistStream = link.cast()?;
        persist.Save(&stream, true)?;
        stream.Seek(0, Com::STREAM_SEEK_SET, None)?;
        let mut bytes = vec![0; MAX_SHORTCUT_BYTES + 1];
        let mut size = 0;
        stream.Read(bytes.as_mut_ptr().cast(), bytes.len() as u32, Some(&mut size)).ok()?;
        bytes.truncate(size as usize);
        Ok(bytes)
    }).map_err(|_| "无法生成桌面快捷方式".to_owned()).and_then(|bytes| {
        if bytes.is_empty() || bytes.len() > MAX_SHORTCUT_BYTES { Err("桌面快捷方式大小无效".to_owned()) } else { Ok(bytes) }
    })
}

fn create_shortcut(registry: &Path, targets: &mut BTreeMap<String, RegisteredTarget>, desktop: &Path,
    profile: &Path, ssh: &Path, alias: &str, deadline: Instant) -> Result<(String, bool)> {
    let entry = targets.get(alias).ok_or_else(|| "找不到这台服务器".to_owned())?;
    let name = &entry.target.name;
    if !valid_ssh_target(alias, &entry.target) { return Err("服务器参数无效".to_owned()); }
    let _pins = pin_shortcut_directory(desktop)?;
    let reserved = |path: &Path| targets.iter().any(|(other, entry)| other != alias
        && entry.shortcut.as_deref().is_some_and(|recorded| same_shortcut_path(path, recorded)));
    let mut review_old_path = false;
    if let Some(path) = entry.shortcut.as_deref() {
        if reserved(path) {
            review_old_path = true;
        } else {
            match inspect_shortcut(desktop, path, profile, ssh, alias, name, false) {
                Ok(true) => return Ok((path.file_name().ok_or_else(|| "快捷方式文件名无效".to_owned())?
                    .to_string_lossy().into_owned(), false)),
                Ok(false) => {}
                Err(_) => review_old_path = true,
            }
        }
    }
    let path = shortcut_name(desktop, name, reserved)?;
    let filename = path.file_name().ok_or_else(|| "快捷方式文件名无效".to_owned())?.to_string_lossy().into_owned();
    let bytes = shortcut_bytes(profile, ssh, alias, name)?;
    if Instant::now() >= deadline { return Err("生成桌面快捷方式超时".to_owned()); }
    let mut file = OpenOptions::new().write(true).access_mode(GENERIC_WRITE.0 | DELETE.0).share_mode(0)
        .create_new(true).open(&path).map_err(|error| win32_detail("无法新建桌面快捷方式", error.raw_os_error()))?;
    let previous = targets.get_mut(alias).and_then(|entry| entry.shortcut.replace(path));
    let result = file.write_all(&bytes).map_err(|error| win32_detail("无法写入桌面快捷方式", error.raw_os_error()))
        .and_then(|()| save_targets(registry, targets));
    if let Err(error) = result {
        if let Some(entry) = targets.get_mut(alias) { entry.shortcut = previous; }
        return Err(match delete_shortcut_file(&file) {
            Ok(()) => error,
            Err(cleanup) => format!("{error}，{cleanup}"),
        });
    }
    Ok((filename, review_old_path))
}

/// ssh-add-target / ssh-test / ssh-remove as the desktop user. Per server: an ed25519 key
/// `~/.ssh/zhidie/<alias>`, its own known_hosts next to it, a `Host zd-<alias>` entry in our
/// ssh_config block. The reply (public key, status, fingerprint) returns sealed.
pub(super) fn run_ssh(job: &Job, deadline: Instant) -> Result<serde_json::Value> {
    if crate::platform::is_root() { return Err("SSH 不允许以 SYSTEM 配置".to_owned()); }
    if !valid_ssh_alias(&job.ssh_alias) { return Err("服务器参数无效".to_owned()); }
    let profile = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| "找不到用户目录".to_owned())?);
    run_ssh_for_profile(job, deadline, &profile)
}

fn run_ssh_for_profile(job: &Job, deadline: Instant, profile: &Path) -> Result<serde_json::Value> {
    let deadline = deadline.min(Instant::now() + Duration::from_secs(120));
    let alias = job.ssh_alias.as_str();
    let ssh_dir = profile.join(".ssh");
    let keys = ssh_dir.join("zhidie");
    let _key_parents = pin_directories(&keys)?;
    let registry = keys.join("targets.json");
    let mut targets = read_targets(&registry)?;
    let key = keys.join(alias);
    let known_hosts = keys.join(format!("{alias}.known_hosts"));
    let project = profile.join(SSH_PROJECTS).join(alias);
    let _project_parents = pin_directories(&profile.join(SSH_PROJECTS))?;
    drop(pin_directories(&project)?);
    let public_key = || read_text(&keys.join(format!("{alias}.pub"))).map(|key| key.trim().to_owned());
    let save = |targets: &BTreeMap<String, RegisteredTarget>| -> Result<()> {
        fs::create_dir_all(&keys).map_err(|_| "无法创建 SSH 目录".to_owned())?;
        let _pins = pin_directories(&keys)?;
        save_targets(&registry, targets)?;
        let config = ssh_dir.join("config");
        let old = read_text(&config)?;
        let new = ssh_config_with_targets(&old, &targets.iter()
            .map(|(alias, entry)| (alias.clone(), entry.target.clone())).collect())?;
        if new != old { replace_file(&config, &new)?; }
        Ok(())
    };
    let mut reply = serde_json::json!({"alias": alias});
    let step = match job.action.as_str() {
        "ssh-add-target" => {
            let target = job.ssh_target();
            let keygen = openssh("ssh-keygen")?;
            openssh("ssh")?;
            fs::create_dir_all(&keys).map_err(|_| "无法创建 SSH 目录".to_owned())?;
            let _pins = pin_directories(&keys)?;
            if !key.is_file() {
                if keys.join(format!("{alias}.pub")).exists() {
                    return Err("服务器原有密钥需要人工确认".to_owned());
                }
                let mut cmd = Command::new(&keygen);
                cmd.args(["-q", "-t", "ed25519", "-N", "", "-C", &format!("zhidie-{alias}"), "-f"]).arg(&key);
                checked_step("生成 SSH 密钥", cmd, deadline)?;
            }
            restrict_private_key(&key)?;
            let shortcut = targets.remove(alias).and_then(|entry| entry.shortcut);
            targets.insert(alias.to_owned(), RegisteredTarget { target, shortcut });
            save(&targets)?;
            reply["pubkey"] = serde_json::json!(public_key()?);
            reply["status"] = serde_json::json!("untested");
            "已添加，请把公钥加到服务器上".to_owned()
        }
        "ssh-test" => {
            if !targets.contains_key(alias) { return Err("云电脑上没有这台服务器，请删除后重新添加".to_owned()); }
            let ssh = openssh("ssh")?;
            let mut cmd = Command::new(&ssh);
            cmd.args(["-o", "ConnectTimeout=10", &format!("zd-{alias}"), "echo", "ok"]);
            let output = run("测试 SSH 连接", cmd, deadline.min(Instant::now() + Duration::from_secs(40)), true)?;
            let (status, message) = if output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "ok" {
                ("connected", "已连通")
            } else { ssh_failure(&String::from_utf8_lossy(&output.stderr)) };
            reply["status"] = serde_json::json!(status);
            reply["pubkey"] = serde_json::json!(public_key()?);
            if known_hosts.is_file() {
                let mut cmd = Command::new(openssh("ssh-keygen")?);
                cmd.args(["-l", "-f"]).arg(&known_hosts);
                if let Ok(output) = checked_step("读取 SSH 主机指纹", cmd, deadline) {
                    reply["fingerprint"] = serde_json::json!(ssh_fingerprint(&String::from_utf8_lossy(&output.stdout)));
                }
            }
            let mut message = message.to_owned();
            let mut shortcut = String::new();
            if status == "connected" {
                match desktop_folder().and_then(|desktop| {
                    create_shortcut(&registry, &mut targets, &desktop, profile, &ssh, alias, deadline)
                }) {
                    Ok((filename, review_old_path)) => {
                        shortcut = filename;
                        if review_old_path { message.push_str("，已另建桌面快捷方式，原快捷方式请手动确认"); }
                    }
                    Err(error) => message = format!("已连通，但未能创建桌面快捷方式：{error}"),
                }
            }
            reply["message"] = serde_json::json!(message);
            reply["shortcut"] = serde_json::json!(shortcut);
            message
        }
        _ => {
            let removed = targets.remove(alias);
            let managed_note = removed.as_ref().map(|entry| ssh_note(alias, &entry.target));
            save(&targets)?;
            let _pins = pin_directories(&keys)?;
            for path in [key.clone(), keys.join(format!("{alias}.pub")), known_hosts.clone(), keys.join(format!("{alias}.known_hosts.old"))] {
                match fs::remove_file(&path) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err("无法删除服务器密钥".to_owned()),
                    _ => {}
                }
            }
            let kept = remove_ssh_project_files(&project, managed_note.as_deref())?;
            let mut message = if kept { "已删除，保留项目中的用户文件" } else { "已删除" }.to_owned();
            let shortcut_failed = removed.is_some_and(|entry| entry.shortcut.is_some_and(|path| {
                remove_shortcut(profile, &path, alias, &entry.target.name).is_err()
            }));
            if shortcut_failed {
                message.push_str("，但");
                message.push_str(SHORTCUT_REMOVE_WARNING);
            }
            reply["status"] = serde_json::json!("removed");
            reply["message"] = serde_json::json!(message);
            message
        }
    };
    let bytes = base64::decode(&job.pk, base64::Variant::Original).map_err(|_| "任务公钥无效".to_owned())?;
    let pk = box_::PublicKey::from_slice(&bytes).ok_or_else(|| "任务公钥无效".to_owned())?;
    sodiumoxide::init().map_err(|_| "加密初始化失败".to_owned())?;
    let sealed = sealedbox::seal(reply.to_string().as_bytes(), &pk);
    Ok(serde_json::json!({"state": "done", "step": step, "version": "", "ip": job.ip, "port": job.port,
        "healthy": false, "sealed": base64::encode(sealed, base64::Variant::Original)}))
}


#[cfg(test)]
mod tests {
    use super::*;

    fn test_target(shortcut: PathBuf) -> RegisteredTarget {
        RegisteredTarget {
            target: SshTarget { name: "测试".into(), host: "example.com".into(), port: 22, user: "root".into() },
            shortcut: Some(shortcut),
        }
    }

    #[test]
    fn zhidie_shortcut_ownership_checks_location_name_and_command() {
        let desktop = Path::new(r"C:\Users\test\Desktop");
        let ssh = Path::new(r"C:\Windows\System32\OpenSSH\ssh.exe");
        let owned = |path: &Path, target: &Path, args| is_our_shortcut(desktop, path, target, args, ssh, "example", "测试");
        let original = desktop.join("服务器 测试.lnk");
        assert!(owned(&original, ssh, "zd-example"));
        assert!(owned(Path::new(r"\\?\c:\users\test\desktop\服务器 测试 (2).lnk"), ssh, "zd-example"));
        assert!(!owned(Path::new(r"C:\Users\test\Documents\服务器 测试.lnk"), ssh, "zd-example"));
        assert!(!owned(&desktop.join("我的服务器.lnk"), ssh, "zd-example"));
        assert!(!owned(&original, ssh, "zd-other"));
        assert!(!owned(&original, ssh, "zd-example -V"));
        assert!(!owned(&original, Path::new(r"C:\Other\ssh.exe"), "zd-example"));
    }

    #[test]
    fn zhidie_shortcut_retest_preserves_replacement_and_saves_numbered_link() {
        let profile = std::env::temp_dir().join(format!("zhidie-shortcut-retest-{}", uuid::Uuid::new_v4()));
        let desktop = profile.join("Desktop");
        fs::create_dir_all(&desktop).unwrap();
        let registry = profile.join("targets.json");
        let original = desktop.join("服务器 测试.lnk");
        let ssh = std::env::current_exe().unwrap();
        let replacement = shortcut_bytes(&profile, &ssh, "other", "测试").unwrap();
        fs::write(&original, &replacement).unwrap();
        let mut targets = BTreeMap::from([("example".to_owned(), test_target(original.clone()))]);
        let deadline = Instant::now() + Duration::from_secs(30);

        let (filename, review_old_path) = create_shortcut(&registry, &mut targets, &desktop, &profile, &ssh, "example", deadline).unwrap();
        assert!(review_old_path);
        assert_eq!(filename, "服务器 测试 (2).lnk");
        let new_path = desktop.join(&filename);
        assert_eq!(read_targets(&registry).unwrap()["example"].shortcut.as_deref(), Some(new_path.as_path()));
        assert_eq!(fs::read(&original).unwrap(), replacement);
        assert_eq!(create_shortcut(&registry, &mut targets, &desktop, &profile, &ssh, "example", deadline).unwrap(), (filename, false));
        assert!(inspect_shortcut(&desktop, &new_path, &profile, &ssh, "example", "测试", true).unwrap());
        assert!(!new_path.exists());
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn zhidie_ssh_remove_succeeds_when_shortcut_cannot_be_removed() {
        let profile = std::env::temp_dir().join(format!("zhidie-shortcut-remove-{}", uuid::Uuid::new_v4()));
        let ssh_dir = profile.join(".ssh");
        let keys = ssh_dir.join("zhidie");
        let project = profile.join(SSH_PROJECTS).join("example");
        fs::create_dir_all(&keys).unwrap();
        fs::create_dir_all(&project).unwrap();
        let original = profile.join("服务器 测试.lnk");
        fs::write(&original, "user link").unwrap();
        let locked = OpenOptions::new().read(true).share_mode(0).open(&original).unwrap();
        let entry = test_target(original.clone());
        let registry = keys.join("targets.json");
        let user_config = "Host *\n    User admin\n";
        let config = ssh_dir.join("config");
        fs::write(&config, ssh_config_with_targets(user_config, &BTreeMap::from([
            ("example".into(), entry.target.clone()),
        ])).unwrap()).unwrap();
        fs::write(project.join("CLAUDE.md"), ssh_note("example", &entry.target)).unwrap();
        save_targets(&registry, &BTreeMap::from([("example".to_owned(), entry)])).unwrap();
        let files = ["example", "example.pub", "example.known_hosts", "example.known_hosts.old"];
        for file in files { fs::write(keys.join(file), "ssh data").unwrap(); }
        assert_eq!(clear_shortcuts(&profile, || Ok(())).unwrap_err(), SHORTCUT_REMOVE_WARNING);
        sodiumoxide::init().unwrap();
        let (pk, sk) = box_::gen_keypair();
        let job = serde_json::from_value(serde_json::json!({"job": "test", "action": "ssh-remove",
            "ssh_alias": "example", "pk": base64::encode(pk.as_ref(), base64::Variant::Original)})).unwrap();

        let result = run_ssh_for_profile(&job, Instant::now() + Duration::from_secs(30), &profile).unwrap();
        let message = "已删除，但桌面上的快捷方式没能删除，请手动删除";
        assert_eq!(result["state"], "done");
        assert_eq!(result["step"], message);
        let sealed = base64::decode(result["sealed"].as_str().unwrap(), base64::Variant::Original).unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&sealedbox::open(&sealed, &pk, &sk).unwrap()).unwrap();
        assert_eq!(reply["status"], "removed");
        assert_eq!(reply["message"], message);
        assert!(read_targets(&registry).unwrap().is_empty());
        assert_eq!(fs::read_to_string(config).unwrap(), user_config);
        assert!(files.iter().all(|file| !keys.join(file).exists()));
        assert!(!project.exists());
        drop(locked);
        assert_eq!(fs::read_to_string(original).unwrap(), "user link");
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn zhidie_shortcut_name_skips_occupied_and_reserved_names() {
        let desktop = std::env::temp_dir().join(format!("zhidie-shortcut-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&desktop).unwrap();
        let original = desktop.join("服务器 测试.lnk");
        assert_eq!(shortcut_name(&desktop, "测试", |_| false).unwrap(), original);
        fs::write(&original, "user link").unwrap();
        let second = desktop.join("服务器 测试 (2).lnk");
        assert_eq!(shortcut_name(&desktop, "测试", |_| false).unwrap(), second);
        assert_eq!(shortcut_name(&desktop, "测试", |path| path == second).unwrap(),
            desktop.join("服务器 测试 (3).lnk"));
        assert_eq!(fs::read_to_string(&original).unwrap(), "user link");
        fs::remove_file(original).unwrap();
        fs::remove_dir(desktop).unwrap();
    }

    #[test]
    fn zhidie_shortcut_registry_keeps_the_full_path_and_reads_old_entries() {
        let keys = std::env::temp_dir().join(format!("zhidie-shortcut-registry-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&keys).unwrap();
        let registry = keys.join("targets.json");
        fs::write(&registry, r#"{"example":{"name":"测试","host":"example.com","port":22,"user":"root"}}"#).unwrap();
        let mut targets = read_targets(&registry).unwrap();
        assert!(targets["example"].shortcut.is_none());
        let path = keys.join("重定向桌面").join("服务器 测试 (2).lnk");
        targets.get_mut("example").unwrap().shortcut = Some(path.clone());
        save_targets(&registry, &targets).unwrap();
        let saved = read_targets(&registry).unwrap();
        assert_eq!(saved["example"].target, targets["example"].target);
        assert_eq!(saved["example"].shortcut.as_deref(), Some(path.as_path()));
        assert_eq!(serde_json::from_str::<serde_json::Value>(&fs::read_to_string(&registry).unwrap()).unwrap()["example"]["shortcut"],
            serde_json::json!(path));
        fs::remove_file(registry).unwrap();
        fs::remove_dir(keys).unwrap();
    }

        #[test]
        fn ssh_remove_keeps_user_files_and_rejects_reparse_parents() {
            let root = std::env::temp_dir().join(format!("zhidie-ssh-remove-{}", uuid::Uuid::new_v4()));
            let project = root.join("servers").join("example");
            fs::create_dir_all(&project).unwrap();
            fs::write(project.join("CLAUDE.md"), "managed note").unwrap();
            fs::write(project.join("AGENTS.md"), "user edited note").unwrap();
            fs::write(project.join("data.txt"), "user data").unwrap();
            assert!(remove_ssh_project_files(&project, Some("managed note")).unwrap());
            assert!(!project.join("CLAUDE.md").exists());
            assert_eq!(fs::read_to_string(project.join("AGENTS.md")).unwrap(), "user edited note");
            assert_eq!(fs::read_to_string(project.join("data.txt")).unwrap(), "user data");
            let link = root.join("link");
            let status = Command::new("cmd.exe").args(["/c", "mklink", "/J"]).arg(&link).arg(root.join("servers"))
                .creation_flags(NO_WINDOW).stdout(Stdio::null()).status().unwrap();
            assert!(status.success());
            assert!(remove_ssh_project_files(&link.join("example"), Some("managed note")).is_err());
            assert_eq!(fs::read_to_string(project.join("AGENTS.md")).unwrap(), "user edited note");
            fs::remove_dir(&link).unwrap();
            fs::remove_file(project.join("AGENTS.md")).unwrap();
            fs::remove_file(project.join("data.txt")).unwrap();
            assert!(!remove_ssh_project_files(&project, Some("managed note")).unwrap());
            assert!(!project.exists());
            fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn ssh_private_key_removes_explicit_foreign_grants() {
            let root = std::env::temp_dir().join(format!("zhidie-ssh-acl-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&root).unwrap();
            let key = root.join("key");
            fs::write(&key, "private").unwrap();
            let acl = Command::new("icacls.exe").arg(&key).args(["/grant", "*S-1-1-0:R"])
                .creation_flags(NO_WINDOW).stdout(Stdio::null()).status().unwrap();
            assert!(acl.success());
            restrict_private_key(&key).unwrap();
            let output = Command::new("icacls.exe").arg(&key).args(["/findsid", "*S-1-1-0"])
                .creation_flags(NO_WINDOW).output().unwrap();
            assert!(output.status.success());
            assert!(!String::from_utf8_lossy(&output.stdout).contains(key.file_name().unwrap().to_str().unwrap()));
            assert_eq!(fs::read_to_string(&key).unwrap(), "private");
            fs::remove_dir_all(root).unwrap();
        }


}
