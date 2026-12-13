use std::{
    fs, io,
    path::{Path, PathBuf},
};
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
#[cfg(windows)]
use windows::Win32::{
    Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, WIN32_ERROR},
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
};

pub(super) enum Selection {
    Normal(PathBuf, bool),
    Fresh(PathBuf),
}

pub(super) fn select_dir(
    dir: &Path,
    clear: bool,
    ts: &mut u64,
    timestamp_matches: impl Fn(&Path, &mut u64) -> bool,
    in_use: impl Fn(&Path, &mut bool) -> bool,
) -> io::Result<Selection> {
    let mut incomplete = false;
    let wipe = clear || !timestamp_matches(dir, ts);
    if !wipe || !in_use(dir, &mut incomplete) {
        return Ok(Selection::Normal(dir.to_path_buf(), wipe));
    }
    // A forced clear normally skips reading the package timestamp.
    if clear {
        timestamp_matches(dir, ts);
    }
    let mut sibling = dir.as_os_str().to_owned();
    sibling.push(format!("-{ts}"));
    if incomplete {
        // Older shells ignored enumeration failures and might never have touched any sibling.
        if let Err(err) = fs::create_dir(&sibling) {
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
            // Keep the suffix digits only: both cleanups recognise `<app>-<digits>` and nothing else.
            sibling.push(std::process::id().to_string());
            fs::create_dir(&sibling)?;
        }
        return Ok(Selection::Fresh(PathBuf::from(sibling)));
    }
    let sibling = PathBuf::from(sibling);
    let wipe = (clear || !timestamp_matches(&sibling, ts)) && !in_use(&sibling, &mut incomplete);
    Ok(Selection::Normal(sibling, wipe))
}

fn probe_error_is_busy(kind: std::io::ErrorKind) -> bool {
    kind != std::io::ErrorKind::NotFound
}

#[cfg(windows)]
fn entries<'a>(
    dir: &Path,
    incomplete: &'a mut bool,
) -> impl Iterator<Item = (PathBuf, fs::Metadata)> + 'a {
    let entries = fs::read_dir(dir).map_err(|err| {
        if probe_error_is_busy(err.kind()) {
            *incomplete = true;
            eprintln!("cannot read {}: {err}", dir.display());
        }
    });
    entries.into_iter().flatten().filter_map(move |entry| {
        let result = entry.and_then(|e| Ok((e.path(), e.metadata()?)));
        match result {
            Ok((path, meta)) if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 => {
                Some((path, meta))
            }
            Ok(_) => None,
            Err(err) => {
                if probe_error_is_busy(err.kind()) {
                    *incomplete = true;
                    eprintln!("cannot inspect extraction entry: {err}");
                }
                None
            }
        }
    })
}

#[cfg(windows)]
pub(super) fn in_use(dir: &Path, enumeration_failed: &mut bool) -> bool {
    let mut incomplete = false;
    let busy = entries(dir, &mut incomplete).any(|(path, meta)| {
        if meta.is_dir() {
            return in_use(&path, enumeration_failed);
        }
        let Err(err) = fs::OpenOptions::new().write(true).open(&path) else {
            return false;
        };
        let code = err.raw_os_error().map(|code| WIN32_ERROR(code as u32));
        if matches!(code, Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)) {
            return true;
        }
        // A file that cannot be probed may still be held open: treat the directory as busy.
        if !probe_error_is_busy(err.kind()) {
            return false;
        }
        eprintln!("cannot probe {}: {err}", path.display());
        true
    });
    *enumeration_failed |= incomplete;
    busy || incomplete
}

fn is_sibling(app: &str, name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let Some(suffix) = name.strip_prefix(app) else {
        return false;
    };
    suffix.strip_prefix('-').is_some_and(digits)
        || suffix
            .strip_prefix(".deleting-")
            .and_then(|s| s.split_once('-'))
            .is_some_and(|(pid, index)| digits(pid) && digits(index))
}

#[cfg(windows)]
pub(super) fn clean_siblings(dir: &Path, selected: &Path, exe: &str) {
    let (Some(parent), Some(app)) = (dir.parent(), dir.file_name().and_then(|s| s.to_str())) else {
        return;
    };
    let mut incomplete = false;
    let candidates: Vec<_> = entries(parent, &mut incomplete)
        .filter_map(|(path, meta)| {
            let name = path.file_name()?.to_str()?;
            (meta.is_dir() && path != selected && is_sibling(app, name) && is_ours(&path, app, exe))
                .then_some(path)
        })
        .collect();
    if incomplete {
        return;
    }
    for (index, path) in candidates.into_iter().enumerate() {
        // Windows can rename a directory even while an executable inside it is running.
        if in_use(&path, &mut false) {
            continue;
        }
        let tombstone = parent.join(format!("{app}.deleting-{}-{index}", std::process::id()));
        if tombstone == path {
            continue;
        }
        if let Err(err) = fs::rename(&path, &tombstone) {
            eprintln!("cannot rename {}: {err}", path.display());
            continue;
        }
        if let Err(err) = fs::remove_dir_all(&tombstone) {
            eprintln!("cannot remove {}: {err}", tombstone.display());
        }
    }
}

// Only an extraction this shell wrote (its meta.toml and the package's main exe), or one of its own
// tombstones, may be deleted: a user's own directory with a similar name is left alone.
#[cfg(windows)]
pub(super) fn is_ours(path: &Path, app: &str, exe: &str) -> bool {
    let tombstone = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(&format!("{app}.deleting-")));
    tombstone
        || (fs::read_to_string(path.join(super::APP_METADATA_CONFIG))
            .is_ok_and(|meta| meta.lines().any(|line| line.starts_with(super::META_LINE_PREFIX_TIMESTAMP)))
            && path.join(exe).is_file())
}

// Skipping a wipe can leave links that the old shell would have unlinked before writing.
#[cfg(windows)]
pub(super) fn check_unowned_outputs<'a>(
    dir: &Path,
    names: impl IntoIterator<Item = &'a str>,
) -> io::Result<()> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        },
    };

    if !dir.try_exists()? {
        return Ok(());
    }
    let mut options = fs::OpenOptions::new();
    options
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0);
    for name in names {
        let target = super::resolve_within(dir, name).ok_or(io::ErrorKind::InvalidInput)?;
        for path in target.ancestors().take_while(|path| path.starts_with(dir)) {
            let file = match options.open(path) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }?;
            if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
                || (path == target.as_path() && info.nNumberOfLinks != 1)
            {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "解压路径含链接，已停止写入"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_missing_entries_are_safe_to_ignore() {
        use std::io::ErrorKind;
        assert!(!probe_error_is_busy(ErrorKind::NotFound));
        assert!(probe_error_is_busy(ErrorKind::PermissionDenied));
        assert!(probe_error_is_busy(ErrorKind::InvalidData));
    }

    #[test]
    fn only_a_busy_extraction_needing_replacement_uses_a_sibling() {
        let parent = Path::new("临时 目录");
        let base = parent.join("zhidiedesk");
        let sibling = parent.join("zhidiedesk-48");
        let select = |clear, matching: &Path, busy: &[&Path]| {
            let selection = select_dir(
                &base,
                clear,
                &mut 0,
                |path, ts| {
                    *ts = 48;
                    path == matching
                },
                |path, _| busy.contains(&path),
            )
            .unwrap();
            match selection {
                Selection::Normal(path, wipe) => (path, wipe),
                Selection::Fresh(_) => panic!("unexpected new directory"),
            }
        };
        assert_eq!(select(false, &base, &[&base]), (base.clone(), false));
        assert_eq!(select(false, parent, &[]), (base.clone(), true));
        assert_eq!(select(false, parent, &[&base]), (sibling.clone(), true));
        assert_eq!(select(false, &sibling, &[&base]), (sibling.clone(), false));
        assert_eq!(
            select(false, &sibling, &[&base, &sibling]),
            (sibling.clone(), false)
        );
        assert_eq!(
            select(false, parent, &[&base, &sibling]),
            (sibling.clone(), false)
        );
        assert_eq!(select(true, &base, &[&base]), (sibling, true));
    }

    #[test]
    fn enumeration_failure_preserves_user_sibling_files() {
        let parent = std::env::temp_dir().join(format!("portable-takeover-{}", std::process::id()));
        fs::create_dir(&parent).unwrap();
        let base = parent.join("zhidiedesk");
        let sibling = parent.join("zhidiedesk-48");
        fs::create_dir(&base).unwrap();
        fs::create_dir(&sibling).unwrap();
        let meta = "timestamp = 48\nfile = notes.txt\n";
        fs::write(sibling.join("meta.toml"), meta).unwrap();
        fs::write(sibling.join("notes.txt"), "keep").unwrap();

        let selected = select_dir(
            &base,
            true,
            &mut 48,
            |_, _| false,
            |path, failed| {
                *failed = path == base.as_path();
                *failed
            },
        )
        .unwrap();
        let Selection::Fresh(dir) = selected else {
            panic!("expected an exclusively created directory");
        };
        assert!(dir.is_dir() && dir != base && dir != sibling);
        super::super::write_meta(&dir, 48, &[]);
        assert_eq!(fs::read_to_string(dir.join("meta.toml")).unwrap(), "timestamp = 48\n");
        assert_eq!(fs::read_to_string(sibling.join("notes.txt")).unwrap(), "keep");
        assert_eq!(fs::read_to_string(sibling.join("meta.toml")).unwrap(), meta);
        fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn unowned_extraction_rejects_linked_metadata() {
        let dir = std::env::temp_dir().join(format!("portable-linked-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("notes.txt"), "keep").unwrap();
        assert!(check_unowned_outputs(&dir, ["notes.txt", "meta.toml"]).is_ok());
        fs::hard_link(dir.join("notes.txt"), dir.join("meta.toml")).unwrap();
        assert!(check_unowned_outputs(&dir, ["meta.toml"]).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cleanup_only_matches_numbered_siblings_and_its_own_tombstones() {
        assert!(is_sibling("知迭 桌面", "知迭 桌面-123"));
        assert!(is_sibling("zhidiedesk", "zhidiedesk.deleting-123-0"));
        for name in [
            "zhidiedesk",
            "zhidiedesk-",
            "zhidiedesk-old",
            "zhidiedesk-12a",
            "zhidiedeskx-1",
            "zhidiedesk.deleting-1",
            "zhidiedesk.deleting-1-2-old",
        ] {
            assert!(!is_sibling("zhidiedesk", name), "{name}");
        }
    }
}
