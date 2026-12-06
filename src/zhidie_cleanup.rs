use serde_derive::Serialize;
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf},
};
use windows::{
    core::GUID,
    Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
        },
        System::Com::CoTaskMemFree,
        UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_LocalAppData,
            FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Recent, FOLDERID_Videos,
            SHGetKnownFolderPath, KF_FLAG_DONT_VERIFY,
        },
    },
};

pub const PERSONAL_KEYS: [&str; 12] = [
    "desktop",
    "documents",
    "downloads",
    "pictures",
    "videos",
    "music",
    "recycle",
    "temp",
    "recent",
    "clipboard",
    "browser_edge",
    "browser_chrome",
];

#[derive(Debug, Serialize)]
pub struct Item {
    pub key: String,
    pub label: String,
    pub count: u64,
    pub bytes: u64,
    pub skipped: bool,
    pub note: String,
}

#[derive(Debug, Serialize)]
pub struct Done {
    pub key: String,
    pub removed: u64,
    pub failed: u64,
    pub note: String,
}

pub struct Ctx {
    pub profile: PathBuf,
    pub known: HashMap<&'static str, PathBuf>,
    pub local_appdata: PathBuf,
    pub temp: PathBuf,
    /// Additional installation/bridge directories to preserve, even if renamed.
    pub protected: Vec<PathBuf>,
}

pub fn ctx_for_current_user() -> Result<Ctx, String> {
    let mut session = 0;
    if unsafe {
        winapi::um::processthreadsapi::ProcessIdToSessionId(
            winapi::um::processthreadsapi::GetCurrentProcessId(),
            &mut session,
        )
    } == 0
        || session == 0
    {
        return Err("清理必须以当前桌面用户身份执行".to_owned());
    }
    let profile = known_folder(&FOLDERID_Profile)?;
    let mut known = HashMap::new();
    for (key, id) in [
        ("desktop", FOLDERID_Desktop),
        ("documents", FOLDERID_Documents),
        ("downloads", FOLDERID_Downloads),
        ("pictures", FOLDERID_Pictures),
        ("videos", FOLDERID_Videos),
        ("music", FOLDERID_Music),
        ("recent", FOLDERID_Recent),
    ] {
        known.insert(key, known_folder(&id)?);
    }
    let exe = std::env::current_exe().map_err(|_| "无法确认知迭安装目录".to_owned())?;
    let protected = vec![exe
        .parent()
        .ok_or_else(|| "无法确认知迭安装目录".to_owned())?
        .to_path_buf()];
    let ctx = Ctx {
        profile,
        known,
        local_appdata: known_folder(&FOLDERID_LocalAppData)?,
        temp: std::env::temp_dir(),
        protected,
    };
    validate_ctx(&ctx)?;
    Ok(ctx)
}

fn known_folder(id: &GUID) -> Result<PathBuf, String> {
    let value = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None) }
        .map_err(|_| "无法解析当前用户的已知文件夹".to_owned())?;
    let path = unsafe { value.to_string() };
    unsafe { CoTaskMemFree(Some(value.0.cast())) };
    path.map(PathBuf::from)
        .map_err(|_| "无法解析当前用户的已知文件夹".to_owned())
}

pub fn scan(ctx: &Ctx, keys: &[String]) -> Result<Vec<Item>, String> {
    scan_with(ctx, keys, &WindowsOps)
}

pub fn run(
    ctx: &Ctx,
    keys: &[String],
    check: impl Fn() -> Result<(), String>,
) -> Result<Vec<Done>, String> {
    run_with(ctx, keys, check, &WindowsOps)
}

trait SystemOps {
    fn browser_running(&self, key: &str) -> Result<bool, String>;
    fn recycle_query(&self) -> Result<(u64, u64), String>;
    fn recycle_empty(&self) -> Result<(), String>;
    fn clipboard_clear(&self) -> Result<(), String>;
}

struct WindowsOps;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    File,
    Directory,
}

struct Target {
    path: PathBuf,
    kind: Kind,
}

struct Plan {
    item: Item,
    targets: Vec<Target>,
}

fn scan_with(ctx: &Ctx, keys: &[String], ops: &impl SystemOps) -> Result<Vec<Item>, String> {
    Ok(targets(ctx, keys, ops)?
        .into_iter()
        .map(|plan| plan.item)
        .collect())
}

fn run_with(
    ctx: &Ctx,
    keys: &[String],
    check: impl Fn() -> Result<(), String>,
    ops: &impl SystemOps,
) -> Result<Vec<Done>, String> {
    let plans = targets(ctx, keys, ops)?;
    let check = || check().map_err(|_| "清理已停止：用户或租约已变更".to_owned());
    let mut results = Vec::new();
    for plan in plans {
        let mut done = Done {
            key: plan.item.key.clone(),
            removed: 0,
            failed: 0,
            note: plan.item.note,
        };
        if !plan.item.skipped {
            match done.key.as_str() {
                "recycle" if plan.item.count > 0 => {
                    check()?;
                    let emptied = ops.recycle_empty();
                    match ops.recycle_query() {
                        Ok((remaining, _)) => {
                            done.removed = plan.item.count.saturating_sub(remaining);
                            done.failed = remaining.min(plan.item.count);
                        }
                        Err(_) => {
                            done.failed = plan.item.count;
                            add_note(&mut done.note, "无法确认回收站清理结果");
                        }
                    }
                    if emptied.is_err() {
                        add_note(&mut done.note, "回收站清理未完全成功");
                    }
                }
                "clipboard" => {
                    check()?;
                    if ops.clipboard_clear().is_ok() {
                        done.removed = 1;
                    } else {
                        done.failed = 1;
                    }
                }
                _ => {
                    for batch in plan.targets.chunks(64) {
                        check()?;
                        if is_browser(&done.key) && ops.browser_running(&done.key)? {
                            add_note(&mut done.note, browser_note(&done.key));
                            break;
                        }
                        for target in batch {
                            match remove_target(ctx, target) {
                                Ok(true) if target.kind == Kind::File => done.removed += 1,
                                Ok(false) => {
                                    add_note(&mut done.note, "已跳过重解析点或已变化的项目")
                                }
                                Err(_) if target.kind == Kind::File => done.failed += 1,
                                Err(_) => add_note(&mut done.note, "部分空目录未移除"),
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        if done.failed > 0 {
            add_note(&mut done.note, "部分项目清理失败，可能正被占用");
        }
        results.push(done);
    }
    Ok(results)
}

fn label(key: &str) -> &'static str {
    match key {
        "desktop" => "桌面",
        "documents" => "文档",
        "downloads" => "下载",
        "pictures" => "图片",
        "videos" => "视频",
        "music" => "音乐",
        "recycle" => "回收站",
        "temp" => "用户临时文件",
        "recent" => "最近使用的文件和跳转列表",
        "clipboard" => "Windows 剪贴板历史",
        "browser_edge" => "Edge 历史记录、缓存和下载列表",
        "browser_chrome" => "Chrome 历史记录、缓存和下载列表",
        _ => "",
    }
}

fn is_browser(key: &str) -> bool {
    matches!(key, "browser_edge" | "browser_chrome")
}

fn browser_note(key: &str) -> &'static str {
    if key == "browser_edge" {
        "Edge 正在运行，请先关闭浏览器"
    } else {
        "Chrome 正在运行，请先关闭浏览器"
    }
}

fn add_note(note: &mut String, value: &str) {
    if !note.split('；').any(|part| part == value) {
        if !note.is_empty() {
            note.push('；');
        }
        note.push_str(value);
    }
}

fn validate_ctx(ctx: &Ctx) -> Result<(), String> {
    if !plain_absolute(&ctx.profile) || ctx.profile.parent().is_none() {
        return Err("用户目录无效，已拒绝清理".to_owned());
    }
    pin_directories(&ctx.profile)
        .map_err(|_| "用户目录含重解析点或无法核验，已拒绝清理".to_owned())?;
    Ok(())
}

fn plain_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path.components().all(|part| match part {
            Component::ParentDir | Component::CurDir => false,
            Component::Normal(name) => {
                let name = name.to_string_lossy();
                !name.contains(':') && !name.ends_with('.') && !name.ends_with(' ')
            }
            _ => true,
        })
}

fn within(path: &Path, root: &Path) -> bool {
    let mut parts = path.components();
    root.components().all(|part| {
        parts.next().map_or(false, |p| {
            p.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&part.as_os_str().to_string_lossy())
        })
    })
}

fn protected_name(name: &str) -> Option<&'static str> {
    [
        ".t3",
        ".ssh",
        ".codex",
        ".claude",
        ".claude.json",
        ".gemini",
        ".agents",
        "Antigravity",
        ".antigravity",
        "WeChat Files",
        "Tencent Files",
        "WXWork",
        "xwechat_files",
        "知迭",
        "zhidie",
        "zhidie-desk",
        "zhidiehost",
        "zhidie-bridge",
        "rustdesk",
        "本机（经知迭）",
        "本机(经知迭)",
        // No system names here: every target is already confined to the profile, and the Recent
        // folder itself lives under AppData\Roaming\Microsoft\Windows.
    ]
    .into_iter()
    .find(|fixed| name.eq_ignore_ascii_case(fixed))
}

fn path_note(ctx: &Ctx, path: &Path, appdata_allowed: bool) -> Option<String> {
    if path.components().any(|p| {
        p.as_os_str()
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("onedrive")
    }) {
        return Some("已重定向到 OneDrive，会跳过".to_owned());
    }
    if !plain_absolute(path) || !within(path, &ctx.profile) || within(&ctx.profile, path) {
        return Some("不在本用户目录下，会跳过".to_owned());
    }
    if ctx.protected.iter().any(|p| within(path, p)) {
        return Some("已保留知迭和本机桥数据".to_owned());
    }
    for part in path.components().skip(ctx.profile.components().count()) {
        if let Some(name) = protected_name(&part.as_os_str().to_string_lossy()) {
            return Some(format!("已保留应用数据（{name}）"));
        }
    }
    if !appdata_allowed
        && (within(path, &ctx.local_appdata)
            || within(&ctx.local_appdata, path)
            || path
                .components()
                .skip(ctx.profile.components().count())
                .any(|p| {
                    p.as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case("AppData")
                }))
    {
        return Some("已保留应用登录和状态数据".to_owned());
    }
    None
}

fn targets(ctx: &Ctx, keys: &[String], ops: &impl SystemOps) -> Result<Vec<Plan>, String> {
    if keys.is_empty() {
        return Err("请明确选择要清理的类别".to_owned());
    }
    if keys
        .iter()
        .any(|key| !PERSONAL_KEYS.contains(&key.as_str()))
    {
        return Err("清理类别无效，请使用明确的个人数据类别列表".to_owned());
    }
    validate_ctx(ctx)?;
    let mut plans = Vec::new();
    for key in keys {
        if plans.iter().any(|plan: &Plan| &plan.item.key == key) {
            continue;
        }
        let mut plan = Plan {
            item: Item {
                key: key.clone(),
                label: label(key).to_owned(),
                count: 0,
                bytes: 0,
                skipped: false,
                note: String::new(),
            },
            targets: Vec::new(),
        };
        match key.as_str() {
            "recycle" => {
                (plan.item.count, plan.item.bytes) = ops.recycle_query()?;
            }
            "clipboard" => {
                plan.item.count = 1;
            }
            "browser_edge" | "browser_chrome" => {
                if ops.browser_running(key)? {
                    plan.item.skipped = true;
                    plan.item.note = browser_note(key).to_owned();
                } else {
                    let root = ctx.local_appdata.join(if key == "browser_edge" {
                        r"Microsoft\Edge\User Data"
                    } else {
                        r"Google\Chrome\User Data"
                    });
                    browser_targets(ctx, &root, &mut plan)?;
                }
            }
            _ => {
                let root = if key == "temp" {
                    Some(&ctx.temp)
                } else {
                    ctx.known.get(key.as_str())
                };
                if let Some(root) = root {
                    let expected = match key.as_str() {
                        "temp" => Some(ctx.local_appdata.join("Temp")),
                        "recent" => Some(ctx.profile.join(r"AppData\Roaming\Microsoft\Windows\Recent")),
                        _ => None,
                    };
                    if expected.as_ref().map_or(false, |path| !within(root, path) || !within(path, root)) {
                        plan.item.skipped = true;
                        plan.item.note = "临时文件或最近使用目录已重定向，会跳过".to_owned();
                    } else {
                        collect(ctx, root, expected.is_some(), true, 0, &mut plan)?;
                    }
                } else {
                    plan.item.skipped = true;
                    plan.item.note = "无法解析此类别的已知文件夹，会跳过".to_owned();
                }
            }
        }
        plans.push(plan);
    }
    Ok(plans)
}

fn browser_targets(ctx: &Ctx, root: &Path, plan: &mut Plan) -> Result<(), String> {
    if let Some(note) = path_note(ctx, root, true) {
        plan.item.skipped = true;
        add_note(&mut plan.item.note, &note);
        return Ok(());
    }
    let _pins = match pin_directories(root) {
        Ok(pins) => pins,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => {
            plan.item.skipped = true;
            add_note(&mut plan.item.note, "已跳过重解析点或无法核验的目录");
            return Ok(());
        }
    };
    for entry in fs::read_dir(root).map_err(|_| "无法扫描浏览器数据".to_owned())? {
        let entry = entry.map_err(|_| "无法扫描浏览器数据".to_owned())?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name != "Default"
            && !name.strip_prefix("Profile ").map_or(false, |n| {
                !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
            })
        {
            continue;
        }
        for name in [
            "History",
            "History-journal",
            "Cache",
            "Code Cache",
            "GPUCache",
        ] {
            collect(ctx, &entry.path().join(name), true, false, 0, plan)?;
        }
    }
    Ok(())
}

// Pins deny delete sharing, so an ancestor cannot be renamed or replaced with a junction.
fn pin_directories(path: &Path) -> io::Result<Vec<File>> {
    if !plain_absolute(path) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut pins = Vec::new();
    for directory in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let file = OpenOptions::new()
            .access_mode(0x80)
            .share_mode(3)
            .custom_flags(0x02000000 | 0x00200000)
            .open(directory)?;
        let attrs = file.metadata()?.file_attributes();
        if attrs & 0x400 != 0 || attrs & 0x10 == 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        pins.push(file);
    }
    Ok(pins)
}

fn collect(
    ctx: &Ctx,
    path: &Path,
    appdata_allowed: bool,
    keep_root: bool,
    depth: usize,
    plan: &mut Plan,
) -> Result<bool, String> {
    if let Some(note) = path_note(ctx, path, appdata_allowed) {
        add_note(&mut plan.item.note, &note);
        if depth == 0 && keep_root {
            plan.item.skipped = true;
        }
        return Ok(false);
    }
    if depth > 128 {
        return Err("目录层级过深，已停止清理".to_owned());
    }
    let parent = path.parent().ok_or_else(|| "清理目录无效".to_owned())?;
    let _parents = match pin_directories(parent) {
        Ok(pins) => pins,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(_) => {
            add_note(&mut plan.item.note, "已跳过重解析点或无法核验的目录");
            if depth == 0 && keep_root {
                plan.item.skipped = true;
            }
            return Ok(false);
        }
    };
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(_) => return Err("无法核验清理项目，已停止清理".to_owned()),
    };
    let attrs = metadata.file_attributes();
    if attrs & 0x400 != 0 {
        add_note(&mut plan.item.note, "已跳过重解析点");
        if depth == 0 && keep_root {
            plan.item.skipped = true;
        }
        return Ok(false);
    }
    if depth == 0 && is_browser(&plan.item.key) {
        let history = path.file_name().map_or(false, |name| {
            matches!(name.to_str(), Some("History" | "History-journal"))
        });
        if (attrs & 0x10 != 0) == history {
            add_note(&mut plan.item.note, "已跳过类型异常的浏览器项目");
            return Ok(false);
        }
    }
    if attrs & 0x10 != 0 {
        let _pins = match pin_directories(path) {
            Ok(pins) => pins,
            Err(_) => {
                add_note(&mut plan.item.note, "已跳过重解析点或无法核验的目录");
                return Ok(false);
            }
        };
        let mut complete = true;
        for entry in fs::read_dir(path).map_err(|_| "无法扫描清理目录".to_owned())? {
            let entry = entry.map_err(|_| "无法扫描清理目录".to_owned())?;
            complete &= collect(ctx, &entry.path(), appdata_allowed, false, depth + 1, plan)?;
        }
        if complete && !keep_root {
            plan.targets.push(Target {
                path: path.to_path_buf(),
                kind: Kind::Directory,
            });
        }
        Ok(complete)
    } else if metadata.is_file() && !keep_root {
        plan.item.count = plan.item.count.saturating_add(1);
        plan.item.bytes = plan.item.bytes.saturating_add(metadata.len());
        plan.targets.push(Target {
            path: path.to_path_buf(),
            kind: Kind::File,
        });
        Ok(true)
    } else {
        Ok(false)
    }
}

fn remove_target(ctx: &Ctx, target: &Target) -> io::Result<bool> {
    // The exact allowlist is already in the plan; recheck confinement after the lease callback.
    if path_note(ctx, &target.path, true).is_some() {
        return Ok(false);
    }
    let parent = target
        .path
        .parent()
        .ok_or(io::ErrorKind::PermissionDenied)?;
    let _pins = match pin_directories(parent) {
        Ok(pins) => pins,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Ok(false),
        Err(error) => return Err(error),
    };
    let file = OpenOptions::new()
        .access_mode(0x80 | 0x10000)
        .share_mode(3)
        .custom_flags(0x02000000 | 0x00200000)
        .open(&target.path)?;
    let attrs = file.metadata()?.file_attributes();
    if attrs & 0x400 != 0 || (attrs & 0x10 != 0) != (target.kind == Kind::Directory) {
        return Ok(false);
    }
    let disposition = FILE_DISPOSITION_INFO {
        DeleteFile: true.into(),
    };
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))?;
    Ok(true)
}

#[cfg(not(test))]
impl SystemOps for WindowsOps {
    fn browser_running(&self, key: &str) -> Result<bool, String> {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use winapi::um::processthreadsapi::{GetCurrentProcessId, ProcessIdToSessionId};
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let mut current = 0;
        if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut current) } == 0 || current == 0
        {
            return Err("无法确认当前用户会话，已停止清理".to_owned());
        }
        let name = if key == "browser_edge" {
            "msedge.exe"
        } else {
            "chrome.exe"
        };
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
            .map_err(|_| "无法检查浏览器进程，已停止清理".to_owned())?;
        let _owned = unsafe { OwnedHandle::from_raw_handle(snapshot.0) };
        let mut entry = PROCESSENTRY32W::default();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut next = unsafe { Process32FirstW(snapshot, &mut entry) };
        loop {
            if let Err(error) = next {
                if error.code().0 as u32 == 0x80070012 {
                    return Ok(false);
                }
                return Err("无法检查浏览器进程，已停止清理".to_owned());
            }
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..len]).eq_ignore_ascii_case(name) {
                let mut session = 0;
                if unsafe { ProcessIdToSessionId(entry.th32ProcessID, &mut session) } == 0 {
                    return Err("无法确认浏览器所属会话，已停止清理".to_owned());
                }
                if session == current {
                    return Ok(true);
                }
            }
            next = unsafe { Process32NextW(snapshot, &mut entry) };
        }
    }

    fn recycle_query(&self) -> Result<(u64, u64), String> {
        use winapi::um::shellapi::{SHQueryRecycleBinW, SHQUERYRBINFO};
        let mut info: SHQUERYRBINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHQUERYRBINFO>() as u32;
        if unsafe { SHQueryRecycleBinW(std::ptr::null(), &mut info) } < 0
            || info.i64NumItems < 0
            || info.i64Size < 0
        {
            return Err("无法查询当前用户回收站".to_owned());
        }
        Ok((info.i64NumItems as u64, info.i64Size as u64))
    }

    fn recycle_empty(&self) -> Result<(), String> {
        use winapi::um::shellapi::{
            SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND,
        };
        if unsafe {
            SHEmptyRecycleBinW(
                std::ptr::null_mut(),
                std::ptr::null(),
                SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
            )
        } < 0
        {
            Err("回收站清理失败".to_owned())
        } else {
            Ok(())
        }
    }

    fn clipboard_clear(&self) -> Result<(), String> {
        use std::{
            os::windows::process::CommandExt,
            process::{Command, Stdio},
        };
        use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
        let mut buffer = vec![0u16; 32768];
        let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
        if len == 0 || len >= buffer.len() {
            return Err("无法清理剪贴板历史".to_owned());
        }
        let exe = PathBuf::from(String::from_utf16_lossy(&buffer[..len]))
            .join(r"WindowsPowerShell\v1.0\powershell.exe");
        let status = Command::new(exe).args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command",
            "try { if ([Windows.ApplicationModel.DataTransfer.Clipboard,Windows.ApplicationModel.DataTransfer,ContentType=WindowsRuntime]::ClearHistory()) { exit 0 } else { exit 1 } } catch { exit 1 }"])
            .creation_flags(0x08000000).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .status().map_err(|_| "无法清理剪贴板历史".to_owned())?;
        if status.success() {
            Ok(())
        } else {
            Err("剪贴板历史清理失败或不受支持".to_owned())
        }
    }
}

// Public entry points cannot reach Shell deletion or the real clipboard in unit tests.
#[cfg(test)]
impl SystemOps for WindowsOps {
    fn browser_running(&self, _: &str) -> Result<bool, String> {
        Err("测试禁止访问真实系统".to_owned())
    }
    fn recycle_query(&self) -> Result<(u64, u64), String> {
        Err("测试禁止访问真实系统".to_owned())
    }
    fn recycle_empty(&self) -> Result<(), String> {
        Err("测试禁止访问真实系统".to_owned())
    }
    fn clipboard_clear(&self) -> Result<(), String> {
        Err("测试禁止访问真实系统".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, process::Command};

    struct Fixture {
        root: PathBuf,
        ctx: Ctx,
    }

    impl Fixture {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("zhidie-cleanup-{}", uuid::Uuid::new_v4()));
            let profile = root.join("profile");
            fs::create_dir_all(&profile).unwrap();
            let mut known = HashMap::new();
            for key in PERSONAL_KEYS.into_iter().take(6) {
                known.insert(key, profile.join(key));
            }
            let local_appdata = profile.join(r"AppData\Local");
            known.insert(
                "recent",
                profile.join(r"AppData\Roaming\Microsoft\Windows\Recent"),
            );
            let temp = local_appdata.join("Temp");
            Self {
                root,
                ctx: Ctx {
                    profile,
                    known,
                    local_appdata,
                    temp,
                    protected: Vec::new(),
                },
            }
        }

        fn put(&self, path: impl AsRef<Path>) {
            let path = path.as_ref();
            assert!(within(path, &self.root));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"data").unwrap();
        }

        fn browser(&self, key: &str) -> PathBuf {
            self.ctx.local_appdata.join(if key == "browser_edge" {
                r"Microsoft\Edge\User Data"
            } else {
                r"Google\Chrome\User Data"
            })
        }

        fn junction(&self, link: &Path, target: &Path) {
            assert!(within(link, &self.root) && within(target, &self.root));
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            fs::create_dir_all(target).unwrap();
            let result = Command::new("cmd.exe")
                .args(["/D", "/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .unwrap();
            assert!(result.status.success(), "临时联接点夹具创建失败");
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            assert!(self.root.parent() == Some(std::env::temp_dir().as_path()));
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[derive(Default)]
    struct FakeOps {
        running: Cell<bool>,
        emptied: Cell<bool>,
        clip_calls: Cell<u32>,
        remaining: u64,
        clip_fails: bool,
    }

    impl SystemOps for FakeOps {
        fn browser_running(&self, _: &str) -> Result<bool, String> {
            Ok(self.running.get())
        }
        fn recycle_query(&self) -> Result<(u64, u64), String> {
            let count = if self.emptied.get() {
                self.remaining
            } else {
                3
            };
            Ok((count, count * 4))
        }
        fn recycle_empty(&self) -> Result<(), String> {
            self.emptied.set(true);
            if self.remaining > 0 {
                Err("模拟占用".to_owned())
            } else {
                Ok(())
            }
        }
        fn clipboard_clear(&self) -> Result<(), String> {
            self.clip_calls.set(self.clip_calls.get() + 1);
            if self.clip_fails {
                Err("模拟不支持".to_owned())
            } else {
                Ok(())
            }
        }
    }

    fn keys(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn zhidie_cleanup_validates_explicit_keys_and_serializes_contract() {
        let f = Fixture::new();
        for names in [
            &[][..],
            &["all"][..],
            &["t3_connect"][..],
            &["desktop", "private-name.txt"][..],
        ] {
            let names = keys(names);
            let scan_error = scan(&f.ctx, &names).unwrap_err();
            let run_error = run(&f.ctx, &names, || panic!("无效参数不能执行清理")).unwrap_err();
            assert_eq!(scan_error, run_error);
            assert!(!scan_error.contains("private-name"));
        }
        f.put(f.ctx.known["desktop"].join("private-name.txt"));
        let items = scan(&f.ctx, &keys(&["desktop", "desktop"])).unwrap();
        assert_eq!(items.len(), 1);
        let json = serde_json::to_value(&items[0]).unwrap();
        assert_eq!(json.as_object().unwrap().len(), 6);
        assert_eq!(json["key"], "desktop");
        assert_eq!(json["label"], "桌面");
        assert_eq!(json["count"], 1);
        assert_eq!(json["bytes"], 4);
        assert_eq!(json["skipped"], false);
        assert!(!json.to_string().contains("private-name"));
        let done = run(&f.ctx, &keys(&["desktop"]), || Ok(())).unwrap();
        let json = serde_json::to_value(&done[0]).unwrap();
        assert_eq!(json.as_object().unwrap().len(), 4);
        assert_eq!(json["removed"], 1);
        assert_eq!(json["failed"], 0);
    }

    #[test]
    fn zhidie_cleanup_shared_manifest_covers_folders_temp_and_recent() {
        let mut f = Fixture::new();
        f.ctx
            .known
            .insert("documents", f.ctx.profile.join("实际文档"));
        let names = [
            "desktop",
            "documents",
            "downloads",
            "pictures",
            "videos",
            "music",
            "temp",
            "recent",
        ];
        for name in names {
            let root = if name == "temp" {
                &f.ctx.temp
            } else {
                &f.ctx.known[name]
            };
            f.put(root.join(r"nested\private-name.txt"));
        }
        for name in ["AutomaticDestinations", "CustomDestinations"] {
            f.put(f.ctx.known["recent"].join(name).join("private-name.txt"));
        }
        let login = f.ctx.local_appdata.join(r"SomeApp\login-state");
        f.put(&login);
        let scan = scan(&f.ctx, &keys(&names)).unwrap();
        let done = run(&f.ctx, &keys(&names), || Ok(())).unwrap();
        for (item, done) in scan.iter().zip(&done) {
            assert_eq!(item.count, done.removed);
            assert_eq!(item.bytes, item.count * 4);
            assert_eq!(done.failed, 0);
            let root = if item.key == "temp" {
                &f.ctx.temp
            } else {
                &f.ctx.known[item.key.as_str()]
            };
            assert!(root.is_dir());
            assert_eq!(fs::read_dir(root).unwrap().count(), 0);
        }
        assert_eq!(scan.iter().map(|item| item.count).sum::<u64>(), 10);
        assert!(login.exists());
    }

    #[test]
    fn zhidie_cleanup_preserves_application_and_never_touch_data() {
        let mut f = Fixture::new();
        let docs = f.ctx.known["documents"].clone();
        let names = [
            "WeChat Files",
            "Tencent Files",
            "WXWork",
            ".agents",
            "Antigravity",
            ".t3",
            ".ssh",
            ".codex",
            ".claude",
            ".gemini",
            "本机（经知迭）",
            "知迭",
            "zhidie-bridge",
            "AppData",
        ];
        for name in names {
            f.put(docs.join(name).join("private-name.txt"));
        }
        let installed = docs.join("renamed-install");
        f.put(installed.join("private-name.exe"));
        f.ctx.protected.push(installed.clone());
        f.put(docs.join(r"ordinary\private-name.txt"));
        let items = scan(&f.ctx, &keys(&["documents"])).unwrap();
        assert_eq!(items[0].count, 1);
        assert!(items[0].note.contains("已保留应用数据（WeChat Files）"));
        assert!(!items[0].skipped);
        let done = run(&f.ctx, &keys(&["documents"]), || Ok(())).unwrap();
        assert_eq!(done[0].removed, 1);
        for name in names {
            assert!(docs.join(name).join("private-name.txt").exists());
        }
        assert!(installed.join("private-name.exe").exists());
        let report = serde_json::to_string(&(&items, &done)).unwrap();
        assert!(!report.contains("private-name") && !report.contains("renamed-install"));
        assert!(!report.contains(&f.ctx.profile.to_string_lossy().to_string()));
    }

    #[test]
    fn zhidie_cleanup_skips_redirected_and_unsafe_roots() {
        let mut f = Fixture::new();
        let roots = [
            (
                f.ctx.profile.join(r"OneDrive - Example\Documents"),
                "已重定向到 OneDrive，会跳过",
            ),
            (
                f.root.join(r"profile-other\Documents"),
                "不在本用户目录下，会跳过",
            ),
            (f.ctx.profile.clone(), "不在本用户目录下，会跳过"),
            (
                f.ctx.local_appdata.join(r"Google\Chrome\User Data"),
                "已保留应用登录和状态数据",
            ),
            (
                f.ctx.profile.join(r"documents\..\other"),
                "不在本用户目录下，会跳过",
            ),
        ];
        for (root, note) in roots {
            f.ctx.known.insert("documents", root.clone());
            if !root.components().any(|c| c == Component::ParentDir) {
                f.put(root.join("private-name.txt"));
            }
            let items = scan(&f.ctx, &keys(&["documents"])).unwrap();
            assert!(items[0].skipped);
            assert_eq!(items[0].note, note);
            let done = run(&f.ctx, &keys(&["documents"]), || Ok(())).unwrap();
            assert_eq!((done[0].removed, done[0].failed), (0, 0));
            if !root.components().any(|c| c == Component::ParentDir) {
                assert!(root.join("private-name.txt").exists());
            }
        }
    }

    #[test]
    fn zhidie_cleanup_does_not_treat_redirected_app_data_as_temp_or_recent() {
        let mut f = Fixture::new();
        let browser = f.browser("browser_chrome").join("Default");
        let login = browser.join("Login Data");
        f.put(&login);
        f.ctx.temp = browser.clone();
        f.ctx.known.insert("recent", browser);
        let selected = keys(&["temp", "recent"]);
        assert!(scan(&f.ctx, &selected).unwrap().iter().all(|item| item.skipped));
        assert!(run(&f.ctx, &selected, || Ok(())).unwrap().iter().all(|item| item.removed == 0));
        assert!(login.exists());
    }

    #[test]
    fn zhidie_cleanup_never_follows_junctions_in_any_path_segment() {
        let mut f = Fixture::new();
        let outside = f.root.join("outside");
        f.put(outside.join("private-name.txt"));
        let docs = f.ctx.known["documents"].clone();
        let link = docs.join("linked");
        f.junction(&link, &outside);
        f.put(docs.join("ordinary.txt"));
        let items = scan(&f.ctx, &keys(&["documents"])).unwrap();
        assert_eq!(items[0].count, 1);
        assert!(items[0].note.contains("重解析点"));
        let done = run(&f.ctx, &keys(&["documents"]), || Ok(())).unwrap();
        assert_eq!((done[0].removed, done[0].failed), (1, 0));
        assert!(link.exists() && outside.join("private-name.txt").exists());
        f.ctx.known.insert("downloads", link.join("nested"));
        f.put(outside.join(r"nested\private-name.txt"));
        let items = scan(&f.ctx, &keys(&["downloads"])).unwrap();
        assert!(items[0].skipped);
        run(&f.ctx, &keys(&["downloads"]), || Ok(())).unwrap();
        assert!(outside.join(r"nested\private-name.txt").exists());
        f.ctx.known.insert("pictures", link.clone());
        assert!(scan(&f.ctx, &keys(&["pictures"])).unwrap()[0].skipped);
        fs::remove_dir(&link).unwrap();
        let real = docs.join("real");
        f.put(real.join("private-name.txt"));
        let swapped = Cell::new(false);
        let done = run(&f.ctx, &keys(&["documents"]), || {
            if !swapped.replace(true) {
                fs::rename(&real, docs.join("moved")).unwrap();
                f.junction(&real, &outside);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(done[0].removed, 0);
        assert!(outside.join("private-name.txt").exists());
        assert!(docs.join(r"moved\private-name.txt").exists());
        fs::remove_dir(real).unwrap();
    }

    #[test]
    fn zhidie_cleanup_browsers_delete_only_history_and_cache_allowlist() {
        let f = Fixture::new();
        let ops = FakeOps::default();
        let names = ["browser_edge", "browser_chrome"];
        let keep = [
            "Cookies",
            "Login Data",
            "Web Data",
            "Local State",
            "Preferences",
            "Secure Preferences",
            "Favicons",
            "Favicons-journal",
            r"Network\Cookies",
            r"Extensions\state",
            r"Sync Data\state",
        ];
        for key in names {
            let root = f.browser(key);
            f.put(root.join("Local State"));
            f.put(root.join(r"Profile 2\History\Cookies"));
            f.put(root.join(r"Profile 2\Cache"));
            for profile in ["Default", "Profile 1"] {
                let root = root.join(profile);
                for name in keep {
                    f.put(root.join(name));
                }
                for name in [
                    "History",
                    "History-journal",
                    r"Cache\data",
                    r"Code Cache\data",
                    r"GPUCache\data",
                ] {
                    f.put(root.join(name));
                }
            }
        }
        let items = scan_with(&f.ctx, &keys(&names), &ops).unwrap();
        assert!(items
            .iter()
            .all(|item| item.count == 10 && item.bytes == 40));
        let done = run_with(&f.ctx, &keys(&names), || Ok(()), &ops).unwrap();
        assert!(done
            .iter()
            .all(|done| done.removed == 10 && done.failed == 0));
        for key in names {
            let root = f.browser(key);
            assert!(root.join("Local State").exists());
            assert!(root.join(r"Profile 2\History\Cookies").exists());
            assert!(root.join(r"Profile 2\Cache").exists());
            for profile in ["Default", "Profile 1"] {
                let root = root.join(profile);
                for name in keep {
                    assert!(root.join(name).exists());
                }
                assert!(!root.join("History").exists() && !root.join("Cache").exists());
            }
        }
    }

    #[test]
    fn zhidie_cleanup_running_browser_is_skipped_before_scan_and_delete() {
        let f = Fixture::new();
        let ops = FakeOps::default();
        for key in ["browser_edge", "browser_chrome"] {
            f.put(f.browser(key).join(r"Default\History"));
            ops.running.set(true);
            let items = scan_with(&f.ctx, &keys(&[key]), &ops).unwrap();
            assert!(items[0].skipped);
            assert_eq!(items[0].note, browser_note(key));
            let done = run_with(&f.ctx, &keys(&[key]), || Ok(()), &ops).unwrap();
            assert_eq!(done[0].removed, 0);
            ops.running.set(false);
            let done = run_with(
                &f.ctx,
                &keys(&[key]),
                || {
                    ops.running.set(true);
                    Ok(())
                },
                &ops,
            )
            .unwrap();
            assert_eq!(done[0].removed, 0);
            assert_eq!(done[0].note, browser_note(key));
            assert!(f.browser(key).join(r"Default\History").exists());
        }
    }

    #[test]
    fn zhidie_cleanup_locked_files_fail_and_other_files_continue() {
        let f = Fixture::new();
        let locked = f.ctx.temp.join("private-locked.txt");
        let ordinary = f.ctx.temp.join("private-free.txt");
        f.put(&locked);
        f.put(&ordinary);
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&locked)
            .unwrap();
        let items = scan(&f.ctx, &keys(&["temp"])).unwrap();
        assert_eq!(items[0].count, 2);
        let done = run(&f.ctx, &keys(&["temp"]), || Ok(())).unwrap();
        assert_eq!((done[0].removed, done[0].failed), (1, 1));
        assert!(locked.exists() && !ordinary.exists() && f.ctx.temp.is_dir());
        assert!(!done[0].note.contains("private-"));
        drop(held);
    }

    #[test]
    fn zhidie_cleanup_lease_failure_stops_before_the_next_batch_without_path_leak() {
        let f = Fixture::new();
        let root = &f.ctx.known["downloads"];
        for i in 0..130 {
            f.put(root.join(format!("private-{i}.txt")));
        }
        let calls = Cell::new(0);
        let error = run(&f.ctx, &keys(&["downloads"]), || {
            let previous = calls.replace(calls.get() + 1);
            if previous == 0 {
                Ok(())
            } else {
                Err("private-name C:\\private".to_owned())
            }
        })
        .unwrap_err();
        assert_eq!(calls.get(), 2);
        assert_eq!(fs::read_dir(root).unwrap().count(), 66);
        assert!(error.contains("租约") && !error.contains("private"));
    }

    #[test]
    fn zhidie_cleanup_recycle_and_clipboard_are_injected_and_never_real_in_tests() {
        let f = Fixture::new();
        let ops = FakeOps::default();
        let names = keys(&["recycle", "clipboard"]);
        let items = scan_with(&f.ctx, &names, &ops).unwrap();
        assert_eq!((items[0].count, items[0].bytes), (3, 12));
        assert_eq!((items[1].count, items[1].bytes), (1, 0));
        assert!(!ops.emptied.get() && ops.clip_calls.get() == 0);
        let done = run_with(&f.ctx, &names, || Ok(()), &ops).unwrap();
        assert_eq!((done[0].removed, done[0].failed), (3, 0));
        assert_eq!((done[1].removed, done[1].failed), (1, 0));
        let ops = FakeOps {
            remaining: 1,
            clip_fails: true,
            ..FakeOps::default()
        };
        let done = run_with(&f.ctx, &names, || Ok(()), &ops).unwrap();
        assert_eq!((done[0].removed, done[0].failed), (2, 1));
        assert_eq!((done[1].removed, done[1].failed), (0, 1));
        let ops = FakeOps::default();
        assert!(run_with(&f.ctx, &names, || Err("已换代".to_owned()), &ops).is_err());
        assert!(!ops.emptied.get() && ops.clip_calls.get() == 0);
        assert!(WindowsOps.recycle_empty().is_err() && WindowsOps.clipboard_clear().is_err());
    }
}
