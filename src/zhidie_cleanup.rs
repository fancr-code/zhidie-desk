use serde_derive::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom},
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

#[derive(Debug, Deserialize, Serialize)]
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
    #[serde(skip)]
    pub interrupted: bool,
    #[serde(skip)]
    blocked: bool,
}

impl Done {
    pub(crate) fn unsuccessful(&self) -> bool {
        self.failed > 0 || self.blocked
    }

    pub(crate) fn finished(key: &str, removed: u64, failed: u64, note: String) -> Self {
        Self { key: key.to_owned(), removed, failed, note, interrupted: false, blocked: false }
    }

    pub(crate) fn stopped(plan: &Plan, removed: u64) -> Self {
        let note = if removed > 0 {
            "部分完成，清理已停止，请核对用户和租约后重新扫描并确认"
        } else {
            "清理已停止，请重新扫描并确认"
        };
        Self {
            key: plan.item.key.clone(),
            removed,
            failed: (plan.files.len() as u64).saturating_sub(removed).max(1),
            note: note.to_owned(),
            interrupted: true,
            blocked: false,
        }
    }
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

pub fn scan(ctx: &Ctx, keys: &[String]) -> Result<Vec<Plan>, String> {
    let mut plans = scan_candidates(ctx, keys)?;
    for plan in &mut plans {
        plan.protect_logins(&ctx.profile);
    }
    Ok(plans)
}

pub(crate) fn scan_candidates(ctx: &Ctx, keys: &[String]) -> Result<Vec<Plan>, String> {
    targets(ctx, keys, &WindowsOps)
}

pub fn run(ctx: &Ctx, plan: &Plan, check: impl Fn() -> Result<(), String>) -> Result<Done, String> {
    run_with(ctx, plan, check, &WindowsOps)
}

trait SystemOps {
    fn browser_running(&self, key: &str) -> Result<bool, String>;
}

struct WindowsOps;

pub(crate) const MAX_CLEANUP_SNAPSHOT: usize = 4 * 1024 * 1024;
pub(crate) const CLEANUP_TOO_MANY: &str = "文件太多，无法一次核对，会跳过，请手动清理";

#[derive(Debug, Deserialize, Serialize, PartialEq)]
pub struct FileStamp {
    pub path: PathBuf,
    pub bytes: u64,
    modified: u64,
    created: u64,
    digest: String,
}

pub(crate) fn serialized_bytes<T: serde::Serialize + ?Sized>(value: &T) -> Result<usize, String> {
    struct Counter(usize);
    impl io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).map_err(|_| "无法保存本次扫描清单".to_owned())?;
    Ok(counter.0)
}

impl FileStamp {
    pub(crate) fn charge(&self, remaining: &mut usize) -> Result<(), String> {
        let bytes = serialized_bytes(self)?;
        *remaining = remaining.checked_sub(bytes + 1).ok_or_else(|| CLEANUP_TOO_MANY.to_owned())?;
        Ok(())
    }

    pub fn scan(path: &Path) -> io::Result<Self> {
        Self::from_file(path.to_path_buf(), &mut open_stamped_file(path, false)?)
    }

    pub fn from_file(path: PathBuf, file: &mut File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self {
            path,
            bytes: metadata.len(),
            modified: metadata.last_write_time(),
            created: metadata.creation_time(),
            digest: file_digest(file)?,
        })
    }

    fn matches(&self, metadata: &fs::Metadata) -> bool {
        metadata.is_file() && metadata.file_attributes() & 0x400 == 0
            && self.bytes == metadata.len() && self.modified == metadata.last_write_time()
            && self.created == metadata.creation_time()
    }
}

fn file_digest(file: &mut File) -> io::Result<String> {
    file.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    io::copy(file, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Plan {
    pub item: Item,
    pub files: Vec<FileStamp>,
}

impl Plan {
    // Keep counting and checking after overflow. The skipped item's totals still
    // occupy space in the shared budget, and later traversal errors still matter.
    pub(crate) fn record(&mut self, file: FileStamp, remaining: &mut usize) -> Result<(), String> {
        let bytes = serialized_bytes(&file)?;
        self.item.count = self.item.count.saturating_add(1);
        self.item.bytes = self.item.bytes.saturating_add(file.bytes);
        if let Some(left) = remaining.checked_sub(bytes + 1) {
            *remaining = left;
            self.files.push(file);
        } else if !self.item.skipped {
            *remaining = 0;
            self.files = Vec::new();
            self.item.skipped = true;
            self.item.note = CLEANUP_TOO_MANY.to_owned();
        }
        Ok(())
    }

    pub(crate) fn exclude(&mut self, protected: impl Fn(&Path) -> bool) -> bool {
        let before = self.files.len();
        self.files.retain(|file| !protected(&file.path));
        if self.files.len() == before { return false; }
        self.item.count = self.files.len() as u64;
        self.item.bytes = self.files.iter().map(|file| file.bytes).fold(0u64, u64::saturating_add);
        true
    }

    pub(crate) fn protect_logins(&mut self, profile: &Path) {
        let mut note = String::new();
        for part in self.item.note.split('；') {
            add_note(&mut note, if part.starts_with("已保留") { "已保留应用数据" } else { part });
        }
        if self.exclude(|path| protected_login_path(profile, path)) {
            add_note(&mut note, "已保留应用数据");
        }
        self.item.note = note.chars().take(80).collect();
    }
}

fn run_with(
    ctx: &Ctx,
    plan: &Plan,
    check: impl Fn() -> Result<(), String>,
    ops: &impl SystemOps,
) -> Result<Done, String> {
    validate_ctx(ctx)?;
    let check = || check().map_err(|_| "清理已停止：用户或租约已变更".to_owned());
    remove_files(plan, check, |key| {
        if is_browser(key) && ops.browser_running(key)? { Ok(Some(browser_note(key))) } else { Ok(None) }
    }, |file| {
        let key = &plan.item.key;
        if protected_login_path(&ctx.profile, &file.path)
            || path_note(ctx, &file.path, matches!(key.as_str(), "temp" | "recent") || is_browser(key)).is_some()
            || !category_contains(ctx, key, &file.path)
        {
            return Ok(false);
        }
        remove_file(&ctx.profile, file, check, |_| Ok(true))
    })
}

pub fn remove_files(
    plan: &Plan,
    check: impl Fn() -> Result<(), String>,
    blocked: impl Fn(&str) -> Result<Option<&'static str>, String>,
    remove: impl Fn(&FileStamp) -> io::Result<bool>,
) -> Result<Done, String> {
    let mut done = Done { key: plan.item.key.clone(), removed: 0, failed: 0, note: plan.item.note.clone(),
        interrupted: false, blocked: false };
    if !plan.item.skipped {
        // Filtering protected entries can move a browser file across a 64-item check boundary.
        let batch_size = if is_browser(&done.key) { 1 } else { 64 };
        for batch in plan.files.chunks(batch_size) {
            match check().and_then(|()| blocked(&done.key)) {
                Ok(Some(note)) => {
                    done.blocked = true;
                    add_note(&mut done.note, note);
                    break;
                }
                Ok(None) => {}
                Err(_) => return Ok(Done::stopped(plan, done.removed)),
            }
            for file in batch {
                if check().is_err() { return Ok(Done::stopped(plan, done.removed)); }
                match remove(file) {
                    Ok(true) => done.removed += 1,
                    Ok(false) => {
                        done.failed += 1;
                        add_note(&mut done.note, "已变化，未删除");
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(Done::stopped(plan, done.removed)),
                    Err(_) => {
                        done.failed += 1;
                        add_note(&mut done.note, "部分项目清理失败，可能正被占用");
                    }
                }
            }
        }
    }
    Ok(done)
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

const UNREADABLE_FILE: &str = "已跳过无法读取或正被占用的文件";
const UNREADABLE_DIRECTORY: &str = "已跳过无法读取的文件夹";
const BROWSER_HISTORY: [&str; 2] = ["History", "History-journal"];
const BROWSER_CACHE: [&str; 3] = ["Cache", "Code Cache", "GPUCache"];

pub(crate) fn browser_root(ctx: &Ctx, key: &str) -> PathBuf {
    ctx.local_appdata.join(if key == "browser_edge" {
        r"Microsoft\Edge\User Data"
    } else {
        r"Google\Chrome\User Data"
    })
}

pub(crate) fn browser_profile(name: &str) -> bool {
    name == "Default"
        || name.strip_prefix("Profile ").map_or(false, |n| {
            !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
        })
}

pub(crate) fn category_root<'a>(ctx: &'a Ctx, key: &str) -> (Option<&'a Path>, bool) {
    let (root, expected) = match key {
        "temp" => (Some(&ctx.temp), Some(ctx.local_appdata.join("Temp"))),
        "recent" => (ctx.known.get(key), Some(ctx.profile.join(r"AppData\Roaming\Microsoft\Windows\Recent"))),
        _ => (ctx.known.get(key), None),
    };
    let redirected = root.zip(expected.as_deref())
        .map_or(false, |(root, expected)| !within(root, expected) || !within(expected, root));
    (root.map(PathBuf::as_path), redirected)
}

fn category_contains(ctx: &Ctx, key: &str, path: &Path) -> bool {
    if is_browser(key) {
        let root = browser_root(ctx, key);
        if !within(path, &root) {
            return false;
        }
        let mut parts = path.components().skip(root.components().count());
        if !parts.next().and_then(|p| p.as_os_str().to_str()).map_or(false, browser_profile) {
            return false;
        }
        let Some(name) = parts.next().and_then(|p| p.as_os_str().to_str()) else {
            return false;
        };
        return if parts.next().is_none() { BROWSER_HISTORY.contains(&name) } else { BROWSER_CACHE.contains(&name) };
    }
    if !matches!(key, "desktop" | "documents" | "downloads" | "pictures" | "videos" | "music" | "temp" | "recent") {
        return false;
    }
    let (root, redirected) = category_root(ctx, key);
    !redirected && root.map_or(false, |root| within(path, root) && !within(root, path))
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

pub(crate) fn plain_absolute(path: &Path) -> bool {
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

pub(crate) fn within(path: &Path, root: &Path) -> bool {
    let mut parts = path.components();
    root.components().all(|part| {
        parts.next().map_or(false, |p| {
            p.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&part.as_os_str().to_string_lossy())
        })
    })
}

fn protected_login(name: &str) -> Option<&'static str> {
    let base = name.split_once('-').map_or(name, |(base, _)| base);
    [
        "Cookies", "Login Data", "Login Data For Account", "Web Data", "cookies.sqlite",
        "logins.json", "key4.db", "key3.db", "signons.sqlite",
    ].into_iter().find(|fixed| base.eq_ignore_ascii_case(fixed)).or_else(|| [
        ".codex", ".claude", ".claude.json", ".gemini", "Antigravity", ".antigravity",
        "Local State", "Local Storage", "Session Storage", "IndexedDB", "Service Worker",
        "WebStorage", "Sessions", "Sync Data", "Extensions", "Preferences", "Secure Preferences",
        "Local Extension Settings", "Sync Extension Settings", "logins-backup.json",
        "sessionstore.jsonlz4", "sessionstore-backups",
    ].into_iter().find(|fixed| name.eq_ignore_ascii_case(fixed)))
}

pub(crate) fn protected_login_path(root: &Path, path: &Path) -> bool {
    !within(path, root) || path.iter().skip(root.components().count())
        .any(|part| protected_login(&part.to_string_lossy()).is_some())
}

// Keep the original exclusions and notes until the shared manifest budget is settled.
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

pub(crate) fn protected_project_path(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else { return true; };
    !plain_absolute(path) || relative.iter().any(|part| {
        let name = part.to_string_lossy();
        protected_name(&name).is_some() || protected_login(&name).is_some() || name.eq_ignore_ascii_case("AppData")
            || name.to_ascii_lowercase().contains("onedrive")
    })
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
            files: Vec::new(),
        };
        let mut remaining = MAX_CLEANUP_SNAPSHOT;
        match key.as_str() {
            "recycle" | "clipboard" => {
                plan.item.skipped = true;
                plan.item.note = "Windows 只提供整批清空，无法仅清理本次扫描的项目".to_owned();
            }
            "browser_edge" | "browser_chrome" => {
                // Whatever cannot be checked is left out of the scan, and so never deleted; it must
                // not fail the other categories.
                match ops.browser_running(key) {
                    Ok(false) => browser_targets(ctx, &browser_root(ctx, key), &mut plan, &mut remaining)?,
                    Ok(true) => {
                        plan.item.skipped = true;
                        plan.item.note = browser_note(key).to_owned();
                    }
                    Err(_) => {
                        plan.item.skipped = true;
                        plan.item.note = "无法确认浏览器是否在运行，会跳过".to_owned();
                    }
                }
            }
            _ => {
                let (root, redirected) = category_root(ctx, key);
                if let Some(root) = root {
                    if redirected {
                        plan.item.skipped = true;
                        plan.item.note = "临时文件或最近使用目录已重定向，会跳过".to_owned();
                    } else {
                        collect(ctx, root, matches!(key.as_str(), "temp" | "recent"), true, 0, &mut plan, &mut remaining)?;
                    }
                } else {
                    plan.item.skipped = true;
                    plan.item.note = "无法解析此类别的已知文件夹，会跳过".to_owned();
                }
            }
        }
        if plan.item.skipped && plan.item.count > 0 {
            plan.item.note = CLEANUP_TOO_MANY.to_owned();
        }
        plans.push(plan);
    }
    Ok(plans)
}

fn browser_targets(ctx: &Ctx, root: &Path, plan: &mut Plan, remaining: &mut usize) -> Result<(), String> {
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
    let Ok(entries) = fs::read_dir(root) else {
        plan.item.skipped = true;
        add_note(&mut plan.item.note, UNREADABLE_DIRECTORY);
        return Ok(());
    };
    for entry in entries {
        let Ok(entry) = entry else {
            add_note(&mut plan.item.note, UNREADABLE_DIRECTORY);
            break;
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !browser_profile(&name) {
            continue;
        }
        for name in BROWSER_HISTORY.into_iter().chain(BROWSER_CACHE) {
            collect(ctx, &entry.path().join(name), true, false, 0, plan, remaining)?;
        }
    }
    Ok(())
}

// Pins deny delete sharing, so an ancestor cannot be renamed or replaced with a junction.
pub(crate) fn pin_directories(path: &Path) -> io::Result<Vec<File>> {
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
    remaining: &mut usize,
) -> Result<(), String> {
    if let Some(note) = path_note(ctx, path, appdata_allowed) {
        add_note(&mut plan.item.note, &note);
        if depth == 0 && keep_root {
            plan.item.skipped = true;
        }
        return Ok(());
    }
    if depth > 128 {
        return Err("目录层级过深，已停止清理".to_owned());
    }
    let parent = path.parent().ok_or_else(|| "清理目录无效".to_owned())?;
    let _parents = match pin_directories(parent) {
        Ok(pins) => pins,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => {
            add_note(&mut plan.item.note, "已跳过重解析点或无法核验的目录");
            if depth == 0 && keep_root {
                plan.item.skipped = true;
            }
            return Ok(());
        }
    };
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        // Temp folders always hold entries another program is deleting or has locked. One of
        // them used to fail the whole scan; it is skipped like any other file in use.
        Err(_) => {
            add_note(&mut plan.item.note, UNREADABLE_FILE);
            if depth == 0 && keep_root {
                plan.item.skipped = true;
            }
            return Ok(());
        }
    };
    let attrs = metadata.file_attributes();
    if attrs & 0x400 != 0 {
        add_note(&mut plan.item.note, "已跳过重解析点");
        if depth == 0 && keep_root {
            plan.item.skipped = true;
        }
        return Ok(());
    }
    if depth == 0 && is_browser(&plan.item.key) {
        let history = path.file_name().map_or(false, |name| {
            name.to_str().map_or(false, |name| BROWSER_HISTORY.contains(&name))
        });
        if (attrs & 0x10 != 0) == history {
            add_note(&mut plan.item.note, "已跳过类型异常的浏览器项目");
            return Ok(());
        }
    }
    if attrs & 0x10 != 0 {
        let _pins = match pin_directories(path) {
            Ok(pins) => pins,
            Err(_) => {
                add_note(&mut plan.item.note, "已跳过重解析点或无法核验的目录");
                return Ok(());
            }
        };
        let Ok(entries) = fs::read_dir(path) else {
            add_note(&mut plan.item.note, UNREADABLE_DIRECTORY);
            if depth == 0 && keep_root {
                plan.item.skipped = true;
            }
            return Ok(());
        };
        for entry in entries {
            // A listing that breaks off part-way keeps what it found so far.
            let Ok(entry) = entry else {
                add_note(&mut plan.item.note, UNREADABLE_DIRECTORY);
                break;
            };
            collect(ctx, &entry.path(), appdata_allowed, false, depth + 1, plan, remaining)?;
        }
    } else if metadata.is_file() && !keep_root {
        match FileStamp::scan(path) {
            Ok(file) => plan.record(file, remaining)?,
            Err(_) => add_note(&mut plan.item.note, UNREADABLE_FILE),
        }
    }
    Ok(())
}

pub fn remove_file(
    profile: &Path,
    target: &FileStamp,
    check: impl Fn() -> Result<(), String>,
    eligible: impl FnOnce(&mut File) -> io::Result<bool>,
) -> io::Result<bool> {
    if !plain_absolute(&target.path) || target.path == profile || !within(&target.path, profile) {
        return Ok(false);
    }
    let parent = target
        .path
        .parent()
        .ok_or(io::ErrorKind::PermissionDenied)?;
    let _pins = match pin_directories(parent) {
        Ok(pins) => pins,
        Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut file = match open_stamped_file(&target.path, true) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if !target.matches(&file.metadata()?) || !eligible(&mut file)? || target.digest != file_digest(&mut file)? {
        return Ok(false);
    }
    check().map_err(|error| io::Error::new(io::ErrorKind::Interrupted, error))?;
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

fn open_stamped_file(path: &Path, delete: bool) -> io::Result<File> {
    // Deny concurrent writers and renames while hashing and deleting on the same handle.
    OpenOptions::new()
        .access_mode(0x80000000 | if delete { 0x10000 } else { 0 })
        .share_mode(1)
        .custom_flags(0x02000000 | 0x00200000)
        .open(path)
}

#[cfg(not(test))]
impl SystemOps for WindowsOps {
    fn browser_running(&self, key: &str) -> Result<bool, String> {
        running_in_session(&[if key == "browser_edge" { "msedge.exe" } else { "chrome.exe" }])
    }
}

pub(crate) fn running_in_session(names: &[&str]) -> Result<bool, String> {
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
            let process = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if names.iter().any(|name| process.eq_ignore_ascii_case(name)) {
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

// Public entry points cannot reach Shell deletion or the real clipboard in unit tests.
#[cfg(test)]
impl SystemOps for WindowsOps {
    fn browser_running(&self, _: &str) -> Result<bool, String> {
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
        unknown: Cell<bool>,
    }

    impl SystemOps for FakeOps {
        fn browser_running(&self, _: &str) -> Result<bool, String> {
            if self.unknown.get() {
                return Err("无法读取进程列表".to_owned());
            }
            Ok(self.running.get())
        }
    }

    fn scan_items(ctx: &Ctx, keys: &[String]) -> Result<Vec<Item>, String> {
        Ok(scan(ctx, keys)?.into_iter().map(|plan| plan.item).collect())
    }

    fn run_selected(
        ctx: &Ctx, keys: &[String], check: impl Fn() -> Result<(), String>,
    ) -> Result<Vec<Done>, String> {
        scan(ctx, keys)?.iter().map(|plan| run(ctx, plan, &check)).collect()
    }

    fn keys(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    // Marks an open file or empty folder for deletion the classic way: its name stays listed
    // until the returned handle closes, and nobody else can open it meanwhile. Programs that
    // tidy their own temp files leave entries in this state all the time.
    fn delete_pending(path: &Path) -> File {
        let file = OpenOptions::new()
            .access_mode(0x10000 | 0x80)
            .share_mode(7)
            .custom_flags(0x02000000)
            .open(path)
            .unwrap();
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true.into() };
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileDispositionInfo,
                (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        }
        .unwrap();
        file
    }

    #[test]
    fn zhidie_cleanup_scan_skips_entries_other_programs_are_deleting() {
        let f = Fixture::new();
        f.put(f.ctx.temp.join("ordinary.tmp"));
        f.put(f.ctx.temp.join("vanishing.tmp"));
        fs::create_dir_all(f.ctx.temp.join("vanishing-dir")).unwrap();
        let held = [
            delete_pending(&f.ctx.temp.join("vanishing.tmp")),
            delete_pending(&f.ctx.temp.join("vanishing-dir")),
        ];
        // One unreadable entry must not fail the whole scan: it is left out, so never deleted.
        let items = scan_items(&f.ctx, &keys(&["temp"])).unwrap();
        assert_eq!(items[0].count, 1);
        assert!(!items[0].skipped);
        assert!(items[0].note.contains("已跳过无法读取或正被占用的文件"));
        drop(held);
    }

    #[test]
    fn zhidie_cleanup_scan_skips_a_browser_it_cannot_check() {
        let f = Fixture::new();
        let ops = FakeOps::default();
        ops.unknown.set(true);
        f.put(f.browser("browser_chrome").join(r"Default\History"));
        f.put(f.ctx.known["documents"].join("ordinary.txt"));
        let plans = targets(&f.ctx, &keys(&["browser_chrome", "documents"]), &ops).unwrap();
        assert!(plans[0].item.skipped && plans[0].files.is_empty());
        assert_eq!(plans[0].item.note, "无法确认浏览器是否在运行，会跳过");
        assert_eq!(plans[1].item.count, 1);
        assert!(f.browser("browser_chrome").join(r"Default\History").exists());
    }

    #[test]
    fn zhidie_cleanup_validates_explicit_keys_and_serializes_contract() {
        let f = Fixture::new();
        for names in [
            &[][..],
            &["all"][..],
            &["t3_data"][..],
            &["desktop", "private-name.txt"][..],
        ] {
            let names = keys(names);
            let scan_error = scan_items(&f.ctx, &names).unwrap_err();
            let run_error = run_selected(&f.ctx, &names, || panic!("无效参数不能执行清理")).unwrap_err();
            assert_eq!(scan_error, run_error);
            assert!(!scan_error.contains("private-name"));
        }
        f.put(f.ctx.known["desktop"].join("private-name.txt"));
        let items = scan_items(&f.ctx, &keys(&["desktop", "desktop"])).unwrap();
        assert_eq!(items.len(), 1);
        let json = serde_json::to_value(&items[0]).unwrap();
        assert_eq!(json.as_object().unwrap().len(), 6);
        assert_eq!(json["key"], "desktop");
        assert_eq!(json["label"], "桌面");
        assert_eq!(json["count"], 1);
        assert_eq!(json["bytes"], 4);
        assert_eq!(json["skipped"], false);
        assert!(!json.to_string().contains("private-name"));
        let done = run_selected(&f.ctx, &keys(&["desktop"]), || Ok(())).unwrap();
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
        let scan = scan_items(&f.ctx, &keys(&names)).unwrap();
        let done = run_selected(&f.ctx, &keys(&names), || Ok(())).unwrap();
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
            assert_eq!(fs::read_dir(root.join("nested")).unwrap().count(), 0);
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
            "rustdesk",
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
        let items = scan_items(&f.ctx, &keys(&["documents"])).unwrap();
        assert_eq!(items[0].count, 1);
        assert_eq!(items[0].note, "已保留应用数据");
        assert!(!items[0].skipped);
        let done = run_selected(&f.ctx, &keys(&["documents"]), || Ok(())).unwrap();
        assert_eq!(done[0].removed, 1);
        assert_eq!(done[0].note, "已保留应用数据");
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
                "已保留应用数据",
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
            let items = scan_items(&f.ctx, &keys(&["documents"])).unwrap();
            assert!(items[0].skipped);
            assert_eq!(items[0].note, note);
            let done = run_selected(&f.ctx, &keys(&["documents"]), || Ok(())).unwrap();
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
        assert!(scan_items(&f.ctx, &selected).unwrap().iter().all(|item| item.skipped));
        assert!(run_selected(&f.ctx, &selected, || Ok(())).unwrap().iter().all(|item| item.removed == 0));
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
        let items = scan_items(&f.ctx, &keys(&["documents"])).unwrap();
        assert_eq!(items[0].count, 1);
        assert!(items[0].note.contains("重解析点"));
        let done = run_selected(&f.ctx, &keys(&["documents"]), || Ok(())).unwrap();
        assert_eq!((done[0].removed, done[0].failed), (1, 0));
        assert!(link.exists() && outside.join("private-name.txt").exists());
        f.ctx.known.insert("downloads", link.join("nested"));
        f.put(outside.join(r"nested\private-name.txt"));
        let items = scan_items(&f.ctx, &keys(&["downloads"])).unwrap();
        assert!(items[0].skipped);
        run_selected(&f.ctx, &keys(&["downloads"]), || Ok(())).unwrap();
        assert!(outside.join(r"nested\private-name.txt").exists());
        f.ctx.known.insert("pictures", link.clone());
        assert!(scan_items(&f.ctx, &keys(&["pictures"])).unwrap()[0].skipped);
        fs::remove_dir(&link).unwrap();
        let real = docs.join("real");
        f.put(real.join("private-name.txt"));
        let swapped = Cell::new(false);
        let done = run_selected(&f.ctx, &keys(&["documents"]), || {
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
            // Site sign-ins (Google, claude.ai and the rest) live in these; a cleanup must leave
            // every one of them alone, including the folders whose names look like caches.
            "Login Data For Account",
            r"Network\Cookies-journal",
            r"Local Storage\leveldb\data",
            r"Session Storage\data",
            r"IndexedDB\https_claude.ai_0.indexeddb.leveldb\data",
            r"Service Worker\CacheStorage\data",
            r"Service Worker\Database\data",
            r"WebStorage\data",
            r"Sessions\data",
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
        let plans = targets(&f.ctx, &keys(&names), &ops).unwrap();
        assert!(plans.iter().all(|plan| plan.item.count == 10 && plan.item.bytes == 40));
        let done: Vec<_> = plans.iter().map(|plan| run_with(&f.ctx, plan, || Ok(()), &ops).unwrap()).collect();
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
                assert!(!root.join("History").exists() && !root.join(r"Cache\data").exists());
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
            let skipped = targets(&f.ctx, &keys(&[key]), &ops).unwrap();
            assert!(skipped[0].item.skipped);
            assert_eq!(skipped[0].item.note, browser_note(key));
            ops.running.set(false);
            let plans = targets(&f.ctx, &keys(&[key]), &ops).unwrap();
            let done = run_with(
                &f.ctx,
                &plans[0],
                || {
                    ops.running.set(true);
                    Ok(())
                },
                &ops,
            )
            .unwrap();
            assert_eq!(done.removed, 0);
            assert_eq!(done.note, browser_note(key));
            assert!(f.browser(key).join(r"Default\History").exists());
        }
    }

    #[test]
    fn head_browser_recheck_stops_before_z064_after_filtering_sessions() {
        let f = Fixture::new();
        let ops = FakeOps::default();
        let cache = f.browser("browser_chrome").join(r"Default\Cache");
        f.put(cache.join(r"Sessions\a"));
        for i in 1..=64 {
            f.put(cache.join(format!("z{i:03}")));
        }
        let mut plan = targets(&f.ctx, &keys(&["browser_chrome"]), &ops).unwrap().remove(0);
        // Reproduce the reviewed enumeration order before applying HEAD's 64-entry boundary.
        plan.files.sort_by(|a, b| a.path.cmp(&b.path));
        let last = plan.files[63].path.clone();
        assert_eq!(last, cache.join("z063"));
        assert_eq!(plan.files[64].path, cache.join("z064"));
        plan.protect_logins(&f.ctx.profile);
        let done = run_with(&f.ctx, &plan, || {
            ops.running.set(!last.exists());
            Ok(())
        }, &ops).unwrap();
        assert_eq!(done.removed, 63);
        assert!(done.unsuccessful() && !last.exists());
        assert!(cache.join(r"Sessions\a").exists() && cache.join("z064").exists());
    }

    #[test]
    fn browser_block_survives_note_truncation() {
        let f = Fixture::new();
        let ops = FakeOps::default();
        f.put(f.browser("browser_edge").join(r"Default\History"));
        let mut plans = targets(&f.ctx, &keys(&["browser_edge"]), &ops).unwrap();
        plans[0].item.note = "长".repeat(80);
        ops.running.set(true);
        let mut done = run_with(&f.ctx, &plans[0], || Ok(()), &ops).unwrap();
        done.note = done.note.chars().take(80).collect();
        assert_eq!(done.note, plans[0].item.note);
        assert_eq!((done.removed, done.failed), (0, 0));
        assert!(done.unsuccessful());
        assert!(serde_json::to_value(done).unwrap().get("blocked").is_none());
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
        let items = scan_items(&f.ctx, &keys(&["temp"])).unwrap();
        assert_eq!(items[0].count, 2);
        let done = run_selected(&f.ctx, &keys(&["temp"]), || Ok(())).unwrap();
        assert_eq!((done[0].removed, done[0].failed), (1, 1));
        assert!(locked.exists() && !ordinary.exists() && f.ctx.temp.is_dir());
        assert!(!done[0].note.contains("private-"));
        drop(held);
    }

    #[test]
    fn cleanup_interruption_preserves_removed_count_without_path_leak() {
        let f = Fixture::new();
        let root = &f.ctx.known["downloads"];
        for i in 0..3 {
            f.put(root.join(format!("private-{i}.txt")));
        }
        let done = run_selected(&f.ctx, &keys(&["downloads"]), || {
            if fs::read_dir(root).unwrap().count() == 3 {
                Ok(())
            } else {
                Err("private-name C:\\private".to_owned())
            }
        })
        .unwrap();
        assert_eq!(fs::read_dir(root).unwrap().count(), 2);
        assert_eq!((done[0].removed, done[0].failed), (1, 2));
        assert!(done[0].note.contains("部分完成") && done[0].note.contains("租约") && !done[0].note.contains("private"));
    }

    #[test]
    fn head_budget_includes_downloads_sessions_before_filtering() {
        let f = Fixture::new();
        let root = &f.ctx.known["downloads"];
        let ordinary = root.join("ordinary");
        let session = root.join(r"Sessions\entry");
        f.put(&ordinary);
        f.put(&session);
        let selected = keys(&["downloads"]);
        assert_eq!(scan(&f.ctx, &selected).unwrap()[0].item.count, 1);
        let mut plan = scan_candidates(&f.ctx, &selected).unwrap().remove(0);
        let mut remaining = MAX_CLEANUP_SNAPSHOT;
        let mut head_bytes = 1;
        plan.item.count = 0;
        plan.item.bytes = 0;
        // Scale the two real scan entries to the reviewed 3 MiB + 2 MiB manifest.
        for stamp in std::mem::take(&mut plan.files) {
            let mib = if stamp.path == ordinary { 3 } else { 2 };
            let entry = serde_json::to_vec(&stamp).unwrap();
            for _ in 0..(mib * 1024 * 1024 / (entry.len() + 1)) {
                head_bytes += entry.len() + 1;
                plan.record(serde_json::from_slice(&entry).unwrap(), &mut remaining).unwrap();
            }
        }
        assert!(head_bytes > MAX_CLEANUP_SNAPSHOT);
        plan.protect_logins(&f.ctx.profile);
        assert!(plan.item.skipped && plan.files.is_empty());
        assert_eq!(run(&f.ctx, &plan, || Ok(())).unwrap().removed, 0);
        assert!(ordinary.exists() && session.exists());
    }

    #[test]
    fn cleanup_over_budget_discards_the_entire_category() {
        let f = Fixture::new();
        let root = &f.ctx.known["downloads"];
        f.put(root.join("first"));
        let mut plan = scan(&f.ctx, &keys(&["downloads"])).unwrap().remove(0);
        f.put(root.join("second"));
        let mut remaining = 1;
        collect(&f.ctx, &root.join("second"), false, false, 1, &mut plan, &mut remaining).unwrap();
        assert!(plan.item.skipped && plan.files.is_empty());
        assert_eq!(plan.item.note, CLEANUP_TOO_MANY);
        assert!(root.join("first").is_file() && root.join("second").is_file());
    }

    #[test]
    fn zhidie_cleanup_rechecks_selected_category_for_each_snapshot_entry() {
        let f = Fixture::new();
        let ops = FakeOps::default();
        let profile = f.browser("browser_chrome").join("Default");
        let history = profile.join("History");
        let outside = f.ctx.known["downloads"].join("outside.txt");
        let excluded = profile.join("Preferences");
        for path in [&history, &outside, &excluded] {
            f.put(path);
        }
        let mut plans = targets(&f.ctx, &keys(&["browser_chrome"]), &ops).unwrap();
        let plan = &mut plans[0];
        plan.files.push(FileStamp::scan(&outside).unwrap());
        plan.files.push(FileStamp::scan(&excluded).unwrap());
        let done = run_with(&f.ctx, plan, || Ok(()), &ops).unwrap();
        assert_eq!((done.removed, done.failed), (1, 2));
        assert!(!history.exists());
        assert!(outside.is_file() && excluded.is_file());
    }

    #[test]
    fn zhidie_cleanup_skips_unscanned_and_changed_files() {
        let f = Fixture::new();
        let root = &f.ctx.known["downloads"];
        let existing = root.join("existing.txt");
        let resized = root.join("resized.txt");
        let touched = root.join("touched.txt");
        let rewritten = root.join("rewritten.txt");
        let added = root.join("added.txt");
        for file in [&existing, &resized, &touched, &rewritten] {
            f.put(file);
        }
        let plans = scan(&f.ctx, &keys(&["downloads"])).unwrap();
        f.put(&added);
        let scanned_time = fs::metadata(&resized).unwrap().modified().unwrap();
        fs::write(&resized, b"longer").unwrap();
        OpenOptions::new().write(true).open(&resized).unwrap()
            .set_modified(scanned_time).unwrap();
        OpenOptions::new().write(true).open(&touched).unwrap()
            .set_modified(std::time::UNIX_EPOCH).unwrap();
        let rewritten_time = fs::metadata(&rewritten).unwrap().modified().unwrap();
        fs::write(&rewritten, b"new!").unwrap();
        OpenOptions::new().write(true).open(&rewritten).unwrap().set_modified(rewritten_time).unwrap();
        let done = run(&f.ctx, &plans[0], || Ok(())).unwrap();
        assert_eq!((done.removed, done.failed), (1, 3));
        assert!(done.note.contains("已变化，未删除"));
        assert!(!existing.exists());
        assert!(added.is_file() && resized.is_file() && touched.is_file());
        assert_eq!(fs::read(rewritten).unwrap(), b"new!");
    }

    #[test]
    fn zhidie_cleanup_skips_categories_that_only_support_bulk_deletion() {
        let f = Fixture::new();
        let plans = scan(&f.ctx, &keys(&["recycle", "clipboard"])).unwrap();
        assert!(plans.iter().all(|p| p.item.skipped && p.files.is_empty()));
    }
}
