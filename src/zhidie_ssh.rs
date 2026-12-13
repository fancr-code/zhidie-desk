//! Server direct connection using the cloud PC's OpenSSH client.
use crate::zhidie_jobs::{account_key, account_of, finish_ssh_job, lan_server_post, start_job_with_token, Result};
use hbb_common::config::LocalConfig;
use std::sync::Mutex;

const SSH_STORE: &str = "zhidie-ssh-targets";
static SSH_STORE_LOCK: Mutex<()> = Mutex::new(());

pub fn lan_servers() -> String {
    lan_server_post("lan/servers", serde_json::json!({}))
}

pub fn lan_server_code() -> String {
    lan_server_post("lan/server-code", serde_json::json!({}))
}

pub fn lan_server_remove(id: String) -> String {
    lan_server_post("lan/server-remove", serde_json::json!({"id": id}))
}

fn ssh_store_update_locked<T>(account: &str, f: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> T) -> Option<T> {
    if account.is_empty() { return None; }
    let mut store: serde_json::Value = serde_json::from_str(&LocalConfig::get_option(SSH_STORE)).unwrap_or_default();
    if !store.is_object() { store = serde_json::json!({}); }
    if !store[account].is_object() { store[account] = serde_json::json!({}); }
    let accounts = store.as_object_mut()?;
    let peers = accounts.get_mut(account)?.as_object_mut()?;
    let result = f(peers);
    peers.retain(|_, servers| servers.as_object().map_or(false, |servers| !servers.is_empty()));
    LocalConfig::set_option(SSH_STORE.to_owned(), store.to_string());
    Some(result)
}

fn ssh_servers<'a>(peers: &'a mut serde_json::Map<String, serde_json::Value>, id: &str) -> &'a mut serde_json::Map<String, serde_json::Value> {
    let servers = peers.entry(id.to_owned()).or_insert_with(|| serde_json::json!({}));
    if !servers.is_object() { *servers = serde_json::json!({}); }
    servers.as_object_mut().unwrap()
}

/// A readable alias from the host (`zd-example-com`), unique on this cloud PC.
fn ssh_alias_for(host: &str, taken: impl Fn(&str) -> bool) -> String {
    let base: String = host.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let base: String = base.trim_matches('-').chars().take(26).collect();
    let base = base.trim_end_matches('-');
    let base = if base.is_empty() { "server" } else { base };
    let mut alias = base.to_owned();
    let mut n = 2;
    while taken(&alias) { alias = format!("{base}-{n}"); n += 1; }
    alias
}

/// 「添加」: `target` is {"name", "host", "port", "user"}. Returns "" or an error for the user.
pub fn ssh_add(id: String, target: String) -> String {
    #[derive(serde::Deserialize)]
    struct Input { name: String, host: String, #[serde(default = "default_ssh_port")] port: u16, user: String }
    fn default_ssh_port() -> u16 { 22 }
    let Ok(input) = serde_json::from_str::<Input>(&target) else { return "服务器参数无效".to_owned() };
    let target = SshTarget { name: input.name.trim().to_owned(), host: input.host.trim().to_owned(), port: input.port,
        user: input.user.trim().to_owned() };
    if !valid_ssh_name(&target.name) { return "名称不能含空格、换行或符号，最多 40 个字".to_owned(); }
    if !valid_ssh_host(&target.host) { return "地址只能是域名或 IP".to_owned(); }
    if target.port == 0 { return "端口无效".to_owned(); }
    if !valid_ssh_user(&target.user) { return "用户名只能含字母、数字和 . _ -，不能以 - 开头".to_owned(); }
    let token = LocalConfig::get_option("access_token");
    let account = account_of(&token);
    // Keep list changes and job registration together with respect to late replies.
    let _guard = SSH_STORE_LOCK.lock().unwrap();
    let alias = ssh_store_update_locked(&account, |peers| {
        let servers = ssh_servers(peers, &id);
        if servers.len() >= 20 { return Err("每台云电脑最多添加 20 台服务器".to_owned()); }
        if servers.values().any(|s| s["host"] == target.host.as_str() && s["port"] == target.port && s["user"] == target.user.as_str()) {
            return Err("这台服务器已经添加过了".to_owned());
        }
        let alias = ssh_alias_for(&target.host, |alias| servers.contains_key(alias));
        servers.insert(alias.clone(), serde_json::json!({"name": target.name, "host": target.host, "port": target.port,
            "user": target.user, "status": "adding", "message": "正在添加…", "pubkey": "", "fingerprint": ""}));
        Ok(alias)
    });
    let alias = match alias { Some(Ok(alias)) => alias, Some(Err(error)) => return error, None => return "请先登录".to_owned() };
    let error = start_job_with_token(id.clone(), "ssh-add-target".to_owned(), serde_json::json!({"ssh_alias": alias,
        "ssh_name": target.name, "ssh_host": target.host, "ssh_port": target.port, "ssh_user": target.user}), token);
    if !error.is_empty() { ssh_store_update_locked(&account, |peers| { ssh_servers(peers, &id).remove(&alias); }); }
    error
}

/// 「测试连接」/「删除」 for a server this account added on cloud PC `id`.
pub fn ssh_test(id: String, alias: String) -> String { ssh_alias_job(id, alias, "ssh-test") }

pub fn ssh_remove(id: String, alias: String) -> String { ssh_alias_job(id, alias, "ssh-remove") }

fn ssh_alias_job(id: String, alias: String, action: &str) -> String {
    let token = LocalConfig::get_option("access_token");
    let account = account_of(&token);
    let _guard = SSH_STORE_LOCK.lock().unwrap();
    let known = ssh_store_update_locked(&account, |peers| {
        let servers = ssh_servers(peers, &id);
        let Some(server) = servers.get_mut(&alias) else { return false };
        server["status"] = serde_json::json!(if action == "ssh-test" { "testing" } else { "removing" });
        server["message"] = serde_json::json!(if action == "ssh-test" { "正在测试…" } else { "正在删除…" });
        true
    });
    if known != Some(true) || !valid_ssh_alias(&alias) { return "找不到这台服务器".to_owned(); }
    let error = start_job_with_token(id.clone(), action.to_owned(), serde_json::json!({"ssh_alias": alias}), token);
    if !error.is_empty() {
        ssh_store_update_locked(&account, |peers| {
            if let Some(server) = ssh_servers(peers, &id).get_mut(&alias) {
                server["status"] = serde_json::json!("failed");
                server["message"] = serde_json::json!(error);
            }
        });
    }
    error
}

/// The panel's list: [{alias, name, host, port, user, pubkey, status, message, fingerprint, shortcut}].
/// status: adding | untested | testing | connected | auth_refused | unreachable | timeout |
/// host_key_changed | failed | removing.
pub fn ssh_list(id: String) -> String {
    let account = account_key();
    let store: serde_json::Value = serde_json::from_str(&LocalConfig::get_option(SSH_STORE)).unwrap_or_default();
    let list: Vec<_> = if account.is_empty() { Vec::new() } else {
        store[&account][&id].as_object().into_iter().flatten().map(|(alias, server)| {
            let mut server = server.clone();
            server["alias"] = serde_json::json!(alias);
            server
        }).collect()
    };
    serde_json::json!(list).to_string()
}

fn ssh_reply_alias<'a>(extra: &'a serde_json::Value, reply: Option<&serde_json::Value>) -> Option<&'a str> {
    let alias = extra["ssh_alias"].as_str().filter(|alias| valid_ssh_alias(alias))?;
    if reply.is_some_and(|reply| reply["alias"].as_str() != Some(alias)) { return None; }
    Some(alias)
}

pub(crate) fn ssh_record(account: &str, id: &str, action: &str, run: u64,
    extra: &serde_json::Value, reply: Option<&serde_json::Value>, state: &str, error: &str) {
    let _guard = SSH_STORE_LOCK.lock().unwrap();
    finish_ssh_job(account, id, action, run, state, error, || {
        let Some(alias) = ssh_reply_alias(extra, reply) else { return };
        ssh_store_update_locked(account, |peers| ssh_apply_result(peers, id, alias, action, reply, state, error));
    });
}

pub(crate) fn ssh_apply_result(peers: &mut serde_json::Map<String, serde_json::Value>, id: &str, alias: &str,
    action: &str, reply: Option<&serde_json::Value>, state: &str, error: &str) {
    let Some(servers) = peers.get_mut(id).and_then(serde_json::Value::as_object_mut) else { return };
    if state == "failed" {
        let Some(server) = servers.get_mut(alias) else { return };
        if matches!(server["status"].as_str(), Some("adding" | "testing" | "removing")) {
            let message = if error.is_empty() { "云电脑未完成操作" } else { error };
            let message = if action == "ssh-add-target" { format!("添加失败：{message}") } else { message.to_owned() };
            server["status"] = serde_json::json!("failed");
            server["message"] = serde_json::json!(message);
        }
        return;
    }
    if state != "done" { return; }
    if action == "ssh-remove" { servers.remove(alias); return; }
    let Some(reply) = reply else { return };
    let Some(server) = servers.get_mut(alias) else { return };
    for key in ["status", "message", "pubkey", "fingerprint", "shortcut"] {
        if let Some(value) = reply[key].as_str() { server[key] = serde_json::json!(value); }
    }
    if action == "ssh-add-target" { server["message"] = serde_json::json!("请把公钥加到服务器，然后测试连接"); }
}

pub(crate) const ACTIONS: [&str; 3] = ["ssh-add-target", "ssh-test", "ssh-remove"];
// ASCII on purpose: Windows OpenSSH reads this file.
const SSH_BEGIN: &str = "# >>> zhidie servers (managed by Zhidie, do not edit)";
const SSH_END: &str = "# <<< zhidie servers";
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SSH_PROJECTS: &str = "zhidie-servers";

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SshTarget {
    pub(crate) name: String,
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) user: String,
}

/// `zd-<alias>` in ssh_config, the key file name and the project folder: nothing an ssh option,
/// a path or a shell could read as anything else.
pub(crate) fn valid_ssh_alias(alias: &str) -> bool {
    (1..=32).contains(&alias.len()) && !alias.starts_with('-')
        && alias.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_ssh_host(host: &str) -> bool {
    if host.parse::<std::net::IpAddr>().is_ok() { return true; }
    (1..=253).contains(&host.len()) && host.split('.').all(|label| (1..=63).contains(&label.len())
        && !label.starts_with('-') && !label.ends_with('-')
        && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

fn valid_ssh_user(user: &str) -> bool {
    (1..=32).contains(&user.len()) && !user.starts_with('-')
        && user.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Display name, any script, but no whitespace, control or shell characters.
fn valid_ssh_name(name: &str) -> bool {
    (1..=40).contains(&name.chars().count()) && !name.starts_with('-')
        && name.chars().all(|c| !c.is_control() && !c.is_whitespace() && !"\"'`$;&|<>*?(){}[]!#%^\\/~=,".contains(c))
}

pub(crate) fn valid_ssh_target(alias: &str, target: &SshTarget) -> bool {
    valid_ssh_alias(alias) && valid_ssh_name(&target.name) && valid_ssh_host(&target.host)
        && target.port != 0 && valid_ssh_user(&target.user)
}

/// ssh_config with our block at the very top: OpenSSH takes the first value it finds, so a user's
/// `Host *` further down cannot change our entries. The block ends with `Host *` so the user's own
/// global lines that follow stay global. No targets removes the block.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn ssh_config_with_targets(existing: &str, targets: &std::collections::BTreeMap<String, SshTarget>) -> Result<String> {
    let lines: Vec<&str> = existing.split_inclusive('\n').collect();
    let begin = lines.iter().position(|line| line.trim() == SSH_BEGIN);
    let end = lines.iter().position(|line| line.trim() == SSH_END);
    let rest: String = match (begin, end) {
        (Some(begin), Some(end)) if begin < end => lines[..begin].iter().chain(&lines[end + 1..]).copied().collect(),
        (None, None) => existing.to_owned(),
        _ => return Err("SSH 配置里的知迭区块不完整，未修改".to_owned()),
    };
    let rest = rest.trim_start_matches(['\r', '\n']);
    if targets.is_empty() { return Ok(rest.to_owned()); }
    let mut block = format!("{SSH_BEGIN}\n");
    for (alias, target) in targets {
        if !valid_ssh_target(alias, target) { return Err("服务器参数无效".to_owned()); }
        block.push_str(&format!("Host zd-{alias}\n    HostName {}\n    Port {}\n    User {}\n\
            \x20   IdentityFile ~/.ssh/zhidie/{alias}\n    IdentitiesOnly yes\n\
            \x20   UserKnownHostsFile ~/.ssh/zhidie/{alias}.known_hosts\n    BatchMode yes\n\
            \x20   StrictHostKeyChecking accept-new\n    ServerAliveInterval 30\n", target.host, target.port, target.user));
    }
    block.push_str(&format!("Host *\n{SSH_END}\n"));
    if !rest.is_empty() { block.push('\n'); }
    Ok(block + rest)
}

/// Exact text used to identify old generated project notes during SSH removal.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn ssh_note(alias: &str, target: &SshTarget) -> String {
    format!("# 服务器：{}\n\n\
        本项目里的一切操作都针对服务器 {}@{}:{}，不是这台云电脑。\n\n\
        - 执行命令：`ssh zd-{alias} '<命令>'`；传文件：`scp <文件> zd-{alias}:<路径>`、`scp zd-{alias}:<路径> .`。\n\
        - 只用密钥登录，已配置好；不要输入密码，不要改服务器的 SSH 配置和 ~/.ssh/authorized_keys。\n\
        - 连不上时把 ssh 的报错原样告诉用户；提示「主机指纹已变化」时停下来，让用户确认，不要删除 known_hosts。\n",
        target.name, target.user, target.host, target.port)
}
/// Why `ssh zd-<alias> echo ok` failed, as (status, message for the panel).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn ssh_failure(stderr: &str) -> (&'static str, &'static str) {
    let text = stderr.to_ascii_lowercase();
    if text.contains("remote host identification has changed") || text.contains("host key verification failed") {
        ("host_key_changed", "主机指纹已变化，请确认服务器是否被重装或被冒充")
    } else if text.contains("permission denied") {
        ("auth_refused", "认证被拒，请先把公钥加到服务器")
    } else if text.contains("timed out") {
        ("timeout", "连接超时，请检查地址、端口和服务器防火墙")
    } else if ["could not resolve", "connection refused", "no route to host", "network is unreachable", "unknown host"]
        .iter().any(|needle| text.contains(needle)) {
        ("unreachable", "连不上服务器，请检查地址和端口")
    } else {
        ("failed", "连接失败")
    }
}

/// `SHA256:… (ED25519)` from the first line of `ssh-keygen -l -f <known_hosts>`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn ssh_fingerprint(listing: &str) -> String {
    let line = listing.lines().next().unwrap_or_default();
    let hash = line.split_whitespace().find(|part| part.starts_with("SHA256:")).unwrap_or_default();
    let kind = line.rsplit_once('(').map(|(_, kind)| kind.trim_end_matches(')')).unwrap_or_default();
    if hash.is_empty() { String::new() } else if kind.is_empty() { hash.to_owned() } else { format!("{hash} ({kind})") }
}

    /// our block sits on top, ends with `Host *`, and removing it gives the user's file back.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_reply_cannot_target_a_different_alias() {
        let extra = serde_json::json!({"ssh_alias":"one"});
        assert_eq!(ssh_reply_alias(&extra, Some(&serde_json::json!({"alias":"one"}))), Some("one"));
        assert_eq!(ssh_reply_alias(&extra, Some(&serde_json::json!({"alias":"two"}))), None);
        assert_eq!(ssh_reply_alias(&extra, Some(&serde_json::json!({}))), None);
    }

    #[test]
    fn zhidie_ssh_targets_reject_injection_and_keep_the_users_config() {
        use std::collections::BTreeMap;
        let ok = SshTarget { name: "测试服务器".into(), host: "example.com".into(), port: 22, user: "root".into() };
        assert!(valid_ssh_target("example-com", &ok));
        let long_alias = "a".repeat(33);
        for bad in ["", "-x", "a b", "a\nb", "A", "a_b", long_alias.as_str()] { assert!(!valid_ssh_alias(bad), "{bad:?}"); }
        for bad in ["-oProxyCommand=x", "a b", "a\nb", "a;b", "a$(x)", "", "a..b", "-a.com", "a-.com", "a/b"] {
            assert!(!valid_ssh_host(bad), "{bad:?}");
        }
        assert!(valid_ssh_host("10.0.0.5") && valid_ssh_host("::1") && valid_ssh_host("srv-1.example.com"));
        for bad in ["-root", "ro ot", "root\n", "a;b", "", "a@b"] { assert!(!valid_ssh_user(bad), "{bad:?}"); }
        let long_name = "名".repeat(41);
        for bad in ["a b", "x\ny", "-n", "a;b", "$(x)", "`x`", "a|b", "", long_name.as_str()] {
            assert!(!valid_ssh_name(bad), "{bad:?}");
        }
        assert!(!valid_ssh_target("example-com", &SshTarget { port: 0, ..ok.clone() }));

        let mut targets = BTreeMap::new();
        targets.insert("example-com".to_owned(), ok.clone());
        let user = "ServerAliveInterval 60\nHost *\n    User admin\n";
        let config = ssh_config_with_targets(user, &targets).unwrap();
        assert!(config.starts_with(SSH_BEGIN));
        assert!(config.contains("Host zd-example-com\n    HostName example.com\n    Port 22\n    User root\n\
            \x20   IdentityFile ~/.ssh/zhidie/example-com\n    IdentitiesOnly yes\n\
            \x20   UserKnownHostsFile ~/.ssh/zhidie/example-com.known_hosts\n    BatchMode yes\n"));
        assert!(config.contains(&format!("Host *\n{SSH_END}\n\nServerAliveInterval 60")));
        assert!(config.ends_with(user));
        assert_eq!(ssh_config_with_targets(&config, &targets).unwrap(), config);
        assert_eq!(ssh_config_with_targets(&config, &BTreeMap::new()).unwrap(), user);
        assert_eq!(ssh_config_with_targets("", &BTreeMap::new()).unwrap(), "");
        assert!(ssh_config_with_targets(&format!("{SSH_BEGIN}\nHost x\n"), &targets).is_err());
        targets.insert("bad".into(), SshTarget { host: "a b".into(), ..ok.clone() });
        assert!(ssh_config_with_targets(user, &targets).is_err());

        assert_eq!(ssh_failure("root@x: Permission denied (publickey).").0, "auth_refused");
        assert_eq!(ssh_failure("ssh: connect to host x port 22: Connection timed out").0, "timeout");
        assert_eq!(ssh_failure("ssh: Could not resolve hostname x: No such host is known.").0, "unreachable");
        assert_eq!(ssh_failure("ssh: connect to host x port 22: Connection refused").0, "unreachable");
        assert_eq!(ssh_failure("@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@").0, "host_key_changed");
        assert_eq!(ssh_failure("kex_exchange_identification: read: Connection reset").0, "failed");
        assert_eq!(ssh_fingerprint("256 SHA256:abc example.com (ED25519)\n"), "SHA256:abc (ED25519)");
        assert_eq!(ssh_fingerprint(""), "");
        assert_eq!(ssh_alias_for("Example.COM", |alias| alias == "example-com"), "example-com-2");
        assert_eq!(ssh_alias_for("::1", |_| false), "1");
        assert_eq!(ssh_alias_for("---", |_| false), "server");
        assert!(valid_ssh_alias(&ssh_alias_for(&"a".repeat(60), |_| false)));
        assert!(ssh_note("example-com", &ok).contains("ssh zd-example-com"));
    }
}
