use super::*;
use crate::zhidie_ssh::{ssh_config_with_targets, ssh_failure, ssh_fingerprint, ssh_note};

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
    let mut targets: std::collections::BTreeMap<String, SshTarget> = match read_text(&registry)? {
        text if text.is_empty() => Default::default(),
        text => serde_json::from_str(&text).map_err(|_| "云电脑上的服务器列表已损坏".to_owned())?,
    };
    let key = keys.join(alias);
    let known_hosts = keys.join(format!("{alias}.known_hosts"));
    let project = profile.join(SSH_PROJECTS).join(alias);
    let _project_parents = pin_directories(&profile.join(SSH_PROJECTS))?;
    drop(pin_directories(&project)?);
    let public_key = || read_text(&keys.join(format!("{alias}.pub"))).map(|key| key.trim().to_owned());
    let save = |targets: &std::collections::BTreeMap<String, SshTarget>| -> Result<()> {
        fs::create_dir_all(&keys).map_err(|_| "无法创建 SSH 目录".to_owned())?;
        let _pins = pin_directories(&keys)?;
        replace_file(&registry, &serde_json::to_string_pretty(targets).map_err(|_| "无法保存服务器列表".to_owned())?)?;
        let config = ssh_dir.join("config");
        let old = read_text(&config)?;
        let new = ssh_config_with_targets(&old, targets)?;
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
            targets.insert(alias.to_owned(), target.clone());
            save(&targets)?;
            reply["pubkey"] = serde_json::json!(public_key()?);
            reply["status"] = serde_json::json!("untested");
            "已添加，请把公钥加到服务器上".to_owned()
        }
        "ssh-test" => {
            if !targets.contains_key(alias) { return Err("云电脑上没有这台服务器，请删除后重新添加".to_owned()); }
            let mut cmd = Command::new(openssh("ssh")?);
            cmd.args(["-o", "ConnectTimeout=10", &format!("zd-{alias}"), "echo", "ok"]);
            let output = run("测试 SSH 连接", cmd, deadline.min(Instant::now() + Duration::from_secs(40)), true)?;
            let (status, message) = if output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "ok" {
                ("connected", "已连通")
            } else { ssh_failure(&String::from_utf8_lossy(&output.stderr)) };
            reply["status"] = serde_json::json!(status);
            reply["message"] = serde_json::json!(message);
            reply["pubkey"] = serde_json::json!(public_key()?);
            if known_hosts.is_file() {
                let mut cmd = Command::new(openssh("ssh-keygen")?);
                cmd.args(["-l", "-f"]).arg(&known_hosts);
                if let Ok(output) = checked_step("读取 SSH 主机指纹", cmd, deadline) {
                    reply["fingerprint"] = serde_json::json!(ssh_fingerprint(&String::from_utf8_lossy(&output.stdout)));
                }
            }
            message.to_owned()
        }
        _ => {
            let managed_note = targets.remove(alias).map(|target| ssh_note(alias, &target));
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
