use super::*;
use crate::zhidie_ssh::{ssh_config_with_targets, ssh_failure, ssh_fingerprint, ssh_note};
use std::collections::BTreeMap;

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

fn openssh(name: &str) -> Result<PathBuf> {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let exe = root.join("System32").join("OpenSSH").join(format!("{name}.exe"));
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
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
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

fn is_shortcut_path(path: &Path) -> bool {
    path.is_absolute() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
        && path.file_name().is_some_and(|name| !name.to_string_lossy().contains(':'))
}

fn remove_shortcut(path: &Path) -> Result<()> {
    use std::os::windows::fs::MetadataExt;

    if !is_shortcut_path(path) { return Ok(()); }
    let Some(parent) = path.parent() else { return Ok(()); };
    let _pins = pin_directories(parent)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(win32_detail("无法检查桌面快捷方式", error.raw_os_error())),
        Ok(_) => {}
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(win32_detail("无法删除桌面快捷方式", error.raw_os_error())),
    }
}

pub(super) fn clear_shortcuts(profile: &Path, check: impl Fn() -> Result<()>) -> Result<()> {
    check()?;
    let keys = profile.join(".ssh").join("zhidie");
    let _pins = pin_directories(&keys)?;
    let mut failure = None;
    for path in read_targets(&keys.join("targets.json"))?.values().filter_map(|entry| entry.shortcut.as_deref()) {
        check()?;
        if let Err(error) = remove_shortcut(path) { failure.get_or_insert(error); }
    }
    failure.map_or(Ok(()), Err)
}

#[cfg(windows)]
fn desktop_folder() -> Result<PathBuf> {
    use windows::Win32::{System::Com::CoTaskMemFree,
        UI::Shell::{SHGetKnownFolderPath, FOLDERID_Desktop, KF_FLAG_DEFAULT}};
    let path = unsafe { SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None) }
        .map_err(|_| "找不到当前用户的桌面目录".to_owned())?;
    let desktop = unsafe { path.to_string() };
    unsafe { CoTaskMemFree(Some(path.0.cast())) };
    desktop.map(PathBuf::from).map_err(|_| "无法读取当前用户的桌面路径".to_owned())
}

#[cfg(windows)]
fn write_shortcut(path: &Path, profile: &Path, ssh: &Path, alias: &str, name: &str,
    overwrite: bool, deadline: Instant) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{core::PCWSTR, Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVE_FILE_FLAGS}};

    let temp = path.with_file_name(format!(".zhidie-{}.lnk", uuid::Uuid::new_v4()));
    let powershell = ssh.parent().and_then(Path::parent)
        .ok_or_else(|| "找不到 Windows PowerShell 路径".to_owned())?
        .join(r"WindowsPowerShell\v1.0\powershell.exe");
    let mut cmd = Command::new(powershell);
    cmd.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", r#"
        $ErrorActionPreference = 'Stop'
        $shell = New-Object -ComObject WScript.Shell
        $link = $shell.CreateShortcut($env:ZHIDIE_SSH_LINK)
        $link.TargetPath = $env:ZHIDIE_SSH_EXE
        $link.Arguments = $env:ZHIDIE_SSH_ARGUMENTS
        $link.WorkingDirectory = $env:ZHIDIE_SSH_HOME
        $link.Description = $env:ZHIDIE_SSH_DESCRIPTION
        $link.Save()
    "#])
        .env("ZHIDIE_SSH_LINK", &temp)
        .env("ZHIDIE_SSH_EXE", ssh)
        .env("ZHIDIE_SSH_ARGUMENTS", format!("zd-{alias}"))
        .env("ZHIDIE_SSH_HOME", profile)
        .env("ZHIDIE_SSH_DESCRIPTION", format!("知迭服务器直连：双击连上 {name}"));
    let result = checked_step("生成桌面快捷方式", cmd, deadline.min(Instant::now() + Duration::from_secs(10)))
        .and_then(|_| {
            let from: Vec<_> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
            let to: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            // The file name may have been taken while PowerShell was running.
            let flags = if overwrite { MOVEFILE_REPLACE_EXISTING } else { MOVE_FILE_FLAGS(0) };
            unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), flags) }
                .map_err(|error| format!("无法放置桌面快捷方式（错误码 0x{:08X}）", error.code().0 as u32))
        });
    result.map_err(|error| match remove_shortcut(&temp) {
        Ok(()) => error,
        Err(cleanup) => format!("{error}，{cleanup}"),
    })
}

fn create_shortcut(registry: &Path, targets: &mut BTreeMap<String, RegisteredTarget>, profile: &Path,
    ssh: &Path, alias: &str, deadline: Instant) -> Result<String> {
    let entry = targets.get(alias).ok_or_else(|| "找不到这台服务器".to_owned())?;
    let name = &entry.target.name;
    if !valid_ssh_target(alias, &entry.target) { return Err("服务器参数无效".to_owned()); }
    let desktop = desktop_folder()?;
    let _pins = pin_directories(&desktop)?;
    let same_path = |left: &Path, right: &Path| windows_path(&left.to_string_lossy()) == windows_path(&right.to_string_lossy());
    let reserved = |path: &Path| targets.iter().any(|(other, entry)| other != alias
        && entry.shortcut.as_deref().is_some_and(|recorded| same_path(path, recorded)));
    let existing = entry.shortcut.as_deref().filter(|path| is_shortcut_path(path)
        && path.parent().is_some_and(|parent| same_path(parent, &desktop))
        && !is_reparse(path) && !reserved(path));
    let path = match existing {
        Some(path) => path.to_owned(),
        None => shortcut_name(&desktop, name, reserved)?,
    };
    if let Some(old) = entry.shortcut.as_deref().filter(|old| existing.is_none() && !reserved(old)) {
        remove_shortcut(old)?;
    }
    write_shortcut(&path, profile, ssh, alias, name, existing.is_some(), deadline)?;
    let filename = path.file_name().ok_or_else(|| "快捷方式文件名无效".to_owned())?.to_string_lossy().into_owned();
    if existing.is_none() {
        if let Some(entry) = targets.get_mut(alias) { entry.shortcut = Some(path.clone()); }
        if let Err(error) = save_targets(registry, targets) {
            return match remove_shortcut(&path) {
                Ok(()) => Err(error),
                Err(cleanup) => Err(format!("{error}，{cleanup}")),
            };
        }
    }
    Ok(filename)
}

/// ssh-add-target / ssh-test / ssh-remove as the desktop user. Per server: an ed25519 key
/// `~/.ssh/zhidie/<alias>`, its own known_hosts next to it, a `Host zd-<alias>` entry in our
/// ssh_config block. The reply (public key, status, fingerprint) returns sealed.
pub(super) fn run_ssh(job: &Job, deadline: Instant) -> Result<serde_json::Value> {
    if crate::platform::is_root() { return Err("SSH 不允许以 SYSTEM 配置".to_owned()); }
    let deadline = deadline.min(Instant::now() + Duration::from_secs(120));
    let alias = job.ssh_alias.as_str();
    if !valid_ssh_alias(alias) { return Err("服务器参数无效".to_owned()); }
    let profile = PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(|| "找不到用户目录".to_owned())?);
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
                match create_shortcut(&registry, &mut targets, &profile, &ssh, alias, deadline) {
                    Ok(filename) => shortcut = filename,
                    Err(error) => message = format!("已连通，但未能创建桌面快捷方式：{error}"),
                }
            }
            reply["message"] = serde_json::json!(message);
            reply["shortcut"] = serde_json::json!(shortcut);
            message
        }
        _ => {
            if let Some(path) = targets.get(alias).and_then(|entry| entry.shortcut.as_deref()) {
                remove_shortcut(path)?;
            }
            let managed_note = targets.remove(alias).map(|entry| ssh_note(alias, &entry.target));
            save(&targets)?;
            let _pins = pin_directories(&keys)?;
            for path in [key.clone(), keys.join(format!("{alias}.pub")), known_hosts.clone(), keys.join(format!("{alias}.known_hosts.old"))] {
                match fs::remove_file(&path) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err("无法删除服务器密钥".to_owned()),
                    _ => {}
                }
            }
                let kept = remove_ssh_project_files(&project, managed_note.as_deref())?;
            reply["status"] = serde_json::json!("removed");
            if kept { "已删除，保留项目中的用户文件" } else { "已删除" }.to_owned()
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
