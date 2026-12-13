use super::*;

const BRIDGE_PROJECT: &str = "zhidie-local";
const BRIDGE_MARKER: &str = "# 知迭本机桥（自动生成，关闭时删除）";

const CONNECT_SECRET_NAMES: [&str; 13] = ["cloud-cli-oauth-token", "cloud-cli-desired-link",
    "cloud-linked-user-id", "cloud-relay-url", "cloud-relay-issuer", "cloud-relay-environment-credential",
    "cloud-mint-ed25519-public-key", "cloud-endpoint-runtime-config", "cloud-endpoint-confirmed-origin",
    "cloud-publish-agent-activity", "cloud-hold-webhooks-while-offline", "cloud-link-revoked",
    "cloud-endpoint-http2-fallback"];

fn connect_cleanup_paths(home: &std::path::Path) -> Vec<std::path::PathBuf> {
    let state = home.join("userdata");
    let mut paths: Vec<_> = CONNECT_SECRET_NAMES.iter().map(|name| state.join("secrets").join(format!("{name}.bin"))).collect();
    paths.push(state.join("clerk"));
    paths
}

/// The Codex config without our `[mcp_servers.zhidie_local]` table, its sub-tables and our marker.
fn codex_without_bridge(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut skipping = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed == BRIDGE_MARKER { continue; }
        if trimmed.starts_with('[') {
            let ours = trimmed.find(']').map_or(false, |_| {
                let header = format!("{trimmed}\nx = 0");
                hbb_common::toml::from_str::<hbb_common::toml::Value>(&header).ok()
                    .and_then(|value| value.get("mcp_servers").and_then(|servers| servers.get("zhidie_local")).cloned())
                    .is_some()
            });
            skipping = ours;
        }
        if !skipping { out.push_str(line); }
    }
    out
}

/// Remove the old entry only when the rest of the parsed config is unchanged.
fn clean_codex_config(text: &str) -> Result<String> {
    let config = codex_without_bridge(text);
    let mut expected: hbb_common::toml::Value = hbb_common::toml::from_str(text)
        .map_err(|_| "Codex 配置文件格式有误，未修改".to_owned())?;
    if let Some(root) = expected.as_table_mut() {
        if let Some(servers) = root.get_mut("mcp_servers").and_then(|value| value.as_table_mut()) {
            if servers.remove("zhidie_local").is_some() && servers.is_empty() {
                root.remove("mcp_servers");
            }
        }
    }
    let parsed: hbb_common::toml::Value = hbb_common::toml::from_str(&config)
        .map_err(|_| "Codex 配置文件格式有误，未修改".to_owned())?;
    if parsed.get("mcp_servers").and_then(|servers| servers.get("zhidie_local")).is_some() {
        return Err("Codex 配置里已有别的 zhidie_local，未修改".to_owned());
    }
    if parsed != expected {
        return Err("无法单独更新 Codex 本机桥配置，已保留原文件".to_owned());
    }
    Ok(config)
}

// 0.1.13: ProviderCredentialStore, settingsSecrets, AntigravityAuthSupport,
// CodexManagedHome/CodexHomeLayout and makeCursorCredentialStore. Never keep provider sessions.
fn t3_provider_credential(relative: &Path) -> bool {
    let parts: Vec<_> = relative.iter().map(|part| part.to_string_lossy().to_ascii_lowercase()).collect();
    let parts: Vec<_> = parts.iter().map(String::as_str).collect();
    match parts.as_slice() {
        ["userdata", "secrets", name] => name.strip_suffix(".bin").map_or(false, |name|
            ["provider-auth-", "provider-config-", "provider-env-", "source-control-", "github-token-",
                "usage-limit-source-", "text-generator-", "voice-cloud-", "device-host-", "simlock-device-host-"]
                .iter().any(|prefix| name.strip_prefix(*prefix).map_or(false, |suffix| !suffix.is_empty()))),
        ["userdata", "providers", "antigravity", _, "antigravity-acp", "acp_token.json"] => true,
        ["userdata", "providers", "codex", _, "shadow", "auth.json"] => true,
        ["userdata", "provider-auth", _, "cursor.json"] => true,
        _ => false,
    }
}

fn codex_home(profile: &Path) -> Result<PathBuf> {
    {
        let record = profile.join(BRIDGE_PROJECT).join(".codex-home");
        let _pins = pin_directories(record.parent().ok_or_else(|| "Codex 路径无效".to_owned())?)?;
        if let Some(home) = read_plain_config(&record)? {
            let home = PathBuf::from(home);
            if !home.is_absolute() { return Err("记录的 Codex 目录无效".to_owned()); }
            return profile_bound(profile, home);
        }
    }
    let configured = if crate::platform::is_root() {
        // SYSTEM's CODEX_HOME/HKCU belong to SYSTEM, never to the desktop user.
        let profiles = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList")
            .map_err(|_| "无法读取用户 Codex 目录".to_owned())?;
        let mut configured = None;
        for sid in profiles.enum_keys() {
            let sid = sid.map_err(|_| "无法读取用户配置项".to_owned())?;
            let entry = profiles.open_subkey(&sid).map_err(|_| "无法读取用户目录".to_owned())?;
            let value: String = entry.get_value("ProfileImagePath").map_err(|_| "无法读取用户目录".to_owned())?;
            if windows_path(&value) != windows_path(&profile.to_string_lossy()) { continue; }
            match winreg::RegKey::predef(winreg::enums::HKEY_USERS).open_subkey(format!(r"{sid}\Environment")) {
                Ok(environment) => match environment.get_value::<String, _>("CODEX_HOME") {
                    Ok(home) => configured = Some(std::ffi::OsString::from(home)),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err("无法读取用户 CODEX_HOME".to_owned()),
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err("无法读取用户环境变量".to_owned()),
            }
            break;
        }
        configured
    } else { std::env::var_os("CODEX_HOME") };
    let home = configured.filter(|home| !home.is_empty()).map(PathBuf::from).unwrap_or_else(|| profile.join(".codex"));
    if home.is_absolute() { return profile_bound(profile, home); }
    if crate::platform::is_root() { return Err("用户 CODEX_HOME 不是已解析的绝对路径，无法清理".to_owned()); }
    let home = std::env::current_dir().map(|current| current.join(home)).map_err(|_| "无法解析 Codex 目录".to_owned())?;
    profile_bound(profile, home)
}

/// Cleanup can only edit paths inside the desktop user profile.
fn profile_bound(profile: &Path, home: PathBuf) -> Result<PathBuf> {
    if inside_profile(profile, &home) { return Ok(home); }
    Err("CODEX_HOME 必须位于当前用户目录内，已拒绝操作，请人工检查".to_owned())
}




fn cleanup_label(key: &str) -> &'static str {
    match key {
        "t3_data" => "旧版智能体项目和使用数据", "bridge" => "本机桥配置和令牌",
        "ssh_keys" => "SSH 私钥", "git_credentials" => "Git / GitHub 凭据",
        "api_keys" => "API 密钥环境变量", "t3_connect" => "旧版智能体本机登录", _ => "",
    }
}

fn t3_kept(home: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(home) else { return true; };
    let settings = matches!(windows_path(&relative.to_string_lossy()).as_str(),
        r"userdata\client-settings.json" | r"userdata\client-settings.json.zhidie");
    let cloud = relative.parent() == Some(Path::new(r"userdata\secrets")) && relative.file_name().map_or(false, |n| {
        let n = n.to_string_lossy(); n.starts_with("cloud-") && n.ends_with(".bin")
    });
    let runtime = relative.components().next().map_or(false, |part| {
        part.as_os_str().to_string_lossy().eq_ignore_ascii_case("runtime")
    });
    runtime || relative == Path::new("service.env") || relative == Path::new(".zhidie-service-env.lock")
        || relative == Path::new(r"userdata\environment-id") || settings
        || cloud || connect_cleanup_paths(home).iter().any(|p| p == path) || t3_provider_credential(relative)
}

fn legacy_login(home: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(home) else { return false; };
    relative.starts_with(Path::new(r"userdata\clerk"))
        || connect_cleanup_paths(home).iter().any(|entry| entry == path)
        || t3_provider_credential(relative)
}

fn cleanup_files(profile: &Path, root: &Path, key: &str, record: &mut impl FnMut(FileStamp)) -> Result<()> {
    fn walk(profile: &Path, home: &Path, path: &Path, key: &str, record: &mut impl FnMut(FileStamp)) -> Result<()> {
        if !inside_profile(profile, path) || path.components().count() > 64 { return Err("清理路径超出用户目录".to_owned()); }
        let _pins = pin_directories(path.parent().ok_or_else(|| "清理路径无效".to_owned())?)?;
        if key == "t3_data" && t3_kept(home, path) { return Ok(()); }
        if key == "t3_connect" && path != home && !path.starts_with(home.join("userdata")) {
            return Ok(());
        }
        let metadata = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err("无法读取清理项目".to_owned()),
        };
        if is_reparse(path) { return Ok(()); }
        if metadata.is_file() && (key != "t3_connect" || legacy_login(home, path)) {
            record(FileStamp::scan(path).map_err(|_| "无法核验清理文件内容".to_owned())?);
        }
        else if metadata.is_dir() {
            let _pins = pin_directories(path)?;
            for entry in fs::read_dir(path).map_err(|_| "无法读取清理目录".to_owned())? {
                walk(profile, home, &entry.map_err(|_| "无法读取清理条目".to_owned())?.path(), key, record)?;
            }
        }
        Ok(())
    }
    walk(profile, root, root, key, record)
}

pub(super) fn cleanup_legacy_plan(profile: &Path, key: &str) -> Result<crate::zhidie_cleanup::Plan> {
    use crate::zhidie_cleanup::{Item, Plan};
    let note = match key {
        "bridge" => "仅清理项目文件；连接配置可在密钥清理中移除",
        "t3_connect" => "仅删除本机保存的登录凭据",
        _ => "",
    };
    let item = Item { key: key.to_owned(), label: cleanup_label(key).to_owned(), count: 0, bytes: 0,
        skipped: false, note: note.to_owned() };
    let mut plan = Plan { item, files: Vec::new() };
    let mut remaining = MAX_CLEANUP_SNAPSHOT;
    let mut recorded = Ok(());
    let mut record = |file| {
        if recorded.is_ok() { recorded = plan.record(file, &mut remaining); }
    };
    let result = match key {
        "t3_data" | "t3_connect" => cleanup_files(profile, &profile.join(".t3"), key, &mut record),
        "bridge" => cleanup_files(profile, &profile.join(BRIDGE_PROJECT), key, &mut record),
        _ => Err("此类别无法按清单逐项核对，请使用对应的专用功能".to_owned()),
    };
    if let Err(reason) = result {
        plan.files = Vec::new();
        plan.item.count = 0;
        plan.item.bytes = 0;
        plan.item.skipped = true;
        plan.item.note = reason;
    } else {
        recorded?;
    }
    Ok(plan)
}

pub(super) fn protect_legacy_files(profile: &Path, plan: &mut crate::zhidie_cleanup::Plan) {
    let root = match plan.item.key.as_str() {
        "t3_data" | "t3_connect" => profile.join(".t3"),
        "bridge" => profile.join(BRIDGE_PROJECT),
        _ => return,
    };
    plan.exclude(|path| crate::zhidie_cleanup::protected_project_path(&root, path));
}

pub(super) fn run_legacy_plan(profile: &Path, plan: &crate::zhidie_cleanup::Plan, check: impl Fn() -> Result<()>) -> Result<crate::zhidie_cleanup::Done> {
    let root = match plan.item.key.as_str() {
        "t3_data" | "t3_connect" => profile.join(".t3"),
        "bridge" => profile.join(BRIDGE_PROJECT),
        _ => return Err("清理类别无法逐项核对".to_owned()),
    };
    crate::zhidie_cleanup::remove_files(plan, &check, |_| Ok(None), |file| {
        if crate::zhidie_cleanup::protected_project_path(&root, &file.path) || file.path == root
            || (plan.item.key == "t3_data" && t3_kept(&root, &file.path))
            || (plan.item.key == "t3_connect" && !legacy_login(&root, &file.path)) {
            return Ok(false);
        }
        crate::zhidie_cleanup::remove_file(profile, file, &check, |_| Ok(true))
    })
}

pub(super) fn privacy_bridge(profile: &Path, clear: bool, check: impl Fn() -> Result<()>) -> Result<bool> {
    if clear {
        check()?;
        let claude = remove_claude_entry(profile);
        check()?;
        let codex = remove_codex_entry(profile);
        let errors: Vec<_> = [claude, codex].into_iter().filter_map(std::result::Result::err).collect();
        if !errors.is_empty() { return Err(errors.join("；")); }
        return Ok(false);
    }
    let home = codex_home(profile)?;
    let _pins = pin_directories(&home)?;
    let _profile_pins = pin_directories(profile)?;
    let mut claude = read_plain_config(&profile.join(".claude.json"))?.unwrap_or_default();
    let mut codex = read_plain_config(&home.join("config.toml"))?.unwrap_or_default();
    let mut cleaned_codex = codex_without_bridge(&codex);
    let present = (!claude.is_empty() && serde_json::from_str::<serde_json::Value>(&claude)
        .map_err(|_| "Claude 配置无法解析".to_owned())?["mcpServers"].get("zhidie-local").is_some()) || cleaned_codex != codex;
    erase(&mut claude); erase(&mut codex); erase(&mut cleaned_codex);
    Ok(present)
}


fn clean_claude_config(text: &str) -> Result<String> {
    let mut value: serde_json::Value = serde_json::from_str(text)
        .map_err(|_| "Claude Code 配置格式有误".to_owned())?;
    let root = value.as_object_mut().ok_or_else(|| "Claude Code 配置格式有误".to_owned())?;
    let Some(servers) = root.get_mut("mcpServers") else { return Ok(text.to_owned()); };
    let servers = servers.as_object_mut().ok_or_else(|| "Claude Code mcpServers 格式有误".to_owned())?;
    if servers.remove("zhidie-local").is_none() {
        return Ok(text.to_owned());
    }
    serde_json::to_string_pretty(&value).map_err(|_| "无法写入 Claude Code 配置".to_owned())
}

fn remove_claude_entry(profile: &Path) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::{
        core::HSTRING,
        Win32::Storage::FileSystem::{MoveFileW, ReplaceFileW, REPLACE_FILE_FLAGS},
    };
    let config = profile.join(".claude.json");
    let _pins = pin_directories(profile)?;
    for _ in 0..4 {
        let old = read_plain_config(&config)?;
        if old.is_none() { return Ok(()); }
        let mut new = clean_claude_config(old.as_deref().unwrap_or("{}"))?;
        if old.as_deref() == Some(new.as_str()) { return Ok(()); }
        let temp = profile.join(format!(".claude-zhidie-{}.tmp", uuid::Uuid::new_v4()));
        let backup = temp.with_extension("bak");
        if backup.try_exists().map_err(|_| "无法检查 Claude Code 备份".to_owned())? {
            return Err("Claude Code 临时备份已存在，请重试".to_owned());
        }
        let mut file = OpenOptions::new().write(true).access_mode(0x40000000 | 0x00060000)
            .create_new(true).share_mode(0).open(&temp)
            .map_err(|_| "无法创建 Claude Code 临时配置".to_owned())?;
        let written = (|| -> Result<bool> {
            private_file_acl(&file)?;
            file.write_all(new.as_bytes()).and_then(|_| file.sync_all())
                .map_err(|_| "无法保存 Claude Code 临时配置".to_owned())?;
            drop(file);
            let _verified = pin_directories(profile)?;
            let destination = HSTRING::from(config.as_path());
            let source = HSTRING::from(temp.as_path());
            let saved = HSTRING::from(backup.as_path());
            if read_plain_config(&config)? != old { return Ok(false); }
            if unsafe { ReplaceFileW(&destination, &source, &saved, REPLACE_FILE_FLAGS(0), None, None) }.is_err() {
                // Windows can leave the original at the backup name after a failed replacement.
                if backup.try_exists().map_err(|_| "无法检查 Claude Code 备份".to_owned())? {
                    unsafe { MoveFileW(&saved, &destination) }
                        .map_err(|_| "Claude Code 配置未能恢复，请检查同目录备份".to_owned())?;
                }
                if read_plain_config(&config)? != old { return Ok(false); }
                return Err("无法原子替换 Claude Code 配置".to_owned());
            }
            if read_plain_config(&backup)? != old {
                return Err("Claude Code 配置被并发修改，请检查同目录备份".to_owned());
            }
            remove(&backup).map_err(|_| "Claude Code 配置已更新，临时备份清理失败".to_owned())?;
            Ok(read_plain_config(&config)?.as_deref() == Some(new.as_str()))
        })();
        if let Err(error) = fs::remove_file(&temp) {
            if error.kind() != std::io::ErrorKind::NotFound {
                hbb_common::throttled_log!(Duration::from_secs(60), warn,
                    "zhidie cleanup: Claude temporary config cleanup failed: {error}");
            }
        }
        erase(&mut new);
        if written? { return Ok(()); }
    }
    Err("Claude Code 配置被并发修改，请重试".to_owned())
}


fn replace_codex_config(config: &Path, temp: &Path, old: &str) -> Result<()> {
    let mut current = read_plain_config(config)?;
    let changed = current.as_deref() != Some(old);
    if let Some(text) = current.as_mut() { erase(text); }
    if changed { return Err("Codex 配置被并发修改，已保留新设置，请重试".to_owned()); }
    fs::rename(temp, config).map_err(|_| "无法替换配置".to_owned())
}

fn remove_codex_entry(profile: &Path) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let home = codex_home(profile)?;
    let _home_pins = pin_directories(&home)?;
    let config = home.join("config.toml");
    let Some(mut old) = read_plain_config(&config)? else { return Ok(()); };
    let mut new = clean_codex_config(&old)?;
    let changed = new != old;
    if changed {
        let temp = home.join(format!("config.toml.zhidie-{}", uuid::Uuid::new_v4()));
        let mut file = OpenOptions::new().write(true).create_new(true).share_mode(0)
            .access_mode(0x40000000 | 0x00060000).open(&temp).map_err(|_| "无法创建 Codex 临时配置".to_owned())?;
        let written = (|| -> Result<()> {
            private_file_acl(&file)?;
            file.write_all(new.as_bytes()).and_then(|_| file.sync_all()).map_err(|_| "无法写入配置".to_owned())
        })();
        drop(file);
        let written = written.and_then(|()| replace_codex_config(&config, &temp, &old));
        erase(&mut old);
        erase(&mut new);
        if written.is_err() && remove(&temp).is_err() {
            return Err("Codex 配置未替换，临时配置清理失败，请手动检查".to_owned());
        }
        written?;
    } else {
        erase(&mut old);
        erase(&mut new);
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_locked_claude_config_skips_entire_bridge_category() {
        use std::os::windows::fs::OpenOptionsExt;
        let profile = std::env::temp_dir().join(format!("zhidie-legacy-{}", uuid::Uuid::new_v4()));
        let root = profile.join(BRIDGE_PROJECT);
        fs::create_dir_all(root.join(".claude")).unwrap();
        let config = root.join(".claude/config");
        let ordinary = root.join("ordinary");
        fs::write(&ordinary, "keep").unwrap();
        fs::write(&config, "locked").unwrap();
        let lock = OpenOptions::new().read(true).share_mode(0).open(&config).unwrap();
        assert!(FileStamp::scan(&config).is_err());
        let plan = cleanup_legacy_plan(&profile, "bridge").unwrap();
        assert!(plan.item.skipped && plan.files.is_empty());
        assert_eq!(run_legacy_plan(&profile, &plan, || Ok(())).unwrap().removed, 0);
        assert!(ordinary.is_file());
        drop(lock);
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn legacy_scan_and_run_keep_protected_files() {
        let profile = std::env::temp_dir().join(format!("zhidie-legacy-{}", uuid::Uuid::new_v4()));
        for (key, root) in [("t3_data", ".t3/projects"), ("bridge", BRIDGE_PROJECT),
            ("t3_connect", ".t3/userdata/clerk")] {
            let root = profile.join(root);
            let keep = [".Claude/config", ".codex/auth.json", ".claude.json", ".gemini/data",
                "Antigravity/session", "Default/Network/Cookies", "Login Data", "IndexedDB/data",
                "Cookies-wal", "logins-backup.json", "sessionstore-backups/recovery.jsonlz4"]
                .map(|name| root.join(name));
            for path in &keep {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "keep").unwrap();
            }
            let allowed = root.join("ordinary");
            fs::write(&allowed, "confirmed").unwrap();
            let mut plan = cleanup_legacy_plan(&profile, key).unwrap();
            protect_legacy_files(&profile, &mut plan);
            assert_eq!(plan.item.count, 1);
            for path in &keep { plan.files.push(FileStamp::scan(path).unwrap()); }
            let done = run_legacy_plan(&profile, &plan, || Ok(())).unwrap();
            assert_eq!(done.removed, 1);
            assert!(!allowed.exists() && keep.iter().all(|path| path.is_file()));
        }
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn claude_bridge_cleanup_keeps_other_settings() {
        let home = std::env::temp_dir().join(format!("zhidie-claude-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&home).unwrap();
        let config = home.join(".claude.json");
        fs::write(&config, r#"{"theme":"dark","mcpServers":{"zhidie-local":{},"other":{}}}"#).unwrap();
        remove_claude_entry(&home).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        assert_eq!(saved, serde_json::json!({"theme":"dark","mcpServers":{"other":{}}}));
        assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn codex_concurrent_save_is_preserved() {
        let home = std::env::temp_dir().join(format!("zhidie-codex-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&home).unwrap();
        let config = home.join("config.toml");
        let temp = home.join("new.tmp");
        fs::write(&temp, "cleaned").unwrap();
        fs::write(&config, "new settings").unwrap();
        assert!(replace_codex_config(&config, &temp, "old settings").is_err());
        assert_eq!(fs::read_to_string(config).unwrap(), "new settings");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn zhidie_confirmed_legacy_login_cleanup_is_scoped_to_old_credentials() {
        let profile = std::env::temp_dir().join(format!("zhidie-legacy-cleanup-{}", uuid::Uuid::new_v4()));
        let home = profile.join(".t3");
        let login = home.join(r"userdata\clerk\login.json");
        let token = home.join(r"userdata\secrets\cloud-cli-oauth-token.bin");
        let settings = home.join(r"userdata\client-settings.json");
        let other = profile.join(r".codex/auth.json");
        for path in [&login, &token, &settings, &other] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"fixture").unwrap();
        }
        let data = cleanup_legacy_plan(&profile, "t3_data").unwrap();
        assert_eq!(data.item.count, 0);
        let confirmed = cleanup_legacy_plan(&profile, "t3_connect").unwrap();
        assert_eq!(confirmed.item.count, 2);
        let done = run_legacy_plan(&profile, &confirmed, || Ok(())).unwrap();
        assert_eq!(done.removed, 2);
        assert!(!login.exists() && !token.exists());
        assert!(settings.exists() && other.exists());
        fs::remove_dir_all(profile).unwrap();
    }
}
