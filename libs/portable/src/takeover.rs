use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::{fs, os::windows::fs::MetadataExt};
#[cfg(windows)]
use windows::Win32::{
    Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, WIN32_ERROR},
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
};

pub(super) fn select_dir(
    dir: &Path,
    clear: bool,
    ts: &mut u64,
    timestamp_matches: impl Fn(&Path, &mut u64) -> bool,
    in_use: impl Fn(&Path) -> bool,
) -> (PathBuf, bool) {
    let wipe = clear || !timestamp_matches(dir, ts);
    if !wipe || !in_use(dir) {
        return (dir.to_path_buf(), wipe);
    }
    // A forced clear normally skips reading the package timestamp.
    if clear {
        timestamp_matches(dir, ts);
    }
    let mut sibling = dir.as_os_str().to_owned();
    sibling.push(format!("-{ts}"));
    let sibling = PathBuf::from(sibling);
    let wipe = (clear || !timestamp_matches(&sibling, ts)) && !in_use(&sibling);
    (sibling, wipe)
}

#[cfg(windows)]
fn entries(dir: &Path) -> impl Iterator<Item = (PathBuf, fs::Metadata)> {
    let entries = fs::read_dir(dir).map_err(|err| {
        if err.kind() != std::io::ErrorKind::NotFound {
            eprintln!("cannot read {}: {err}", dir.display());
        }
    });
    entries.into_iter().flatten().filter_map(|entry| {
        let result = entry.and_then(|e| Ok((e.path(), e.metadata()?)));
        match result {
            Ok((path, meta)) if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 => {
                Some((path, meta))
            }
            Ok(_) => None,
            Err(err) => {
                eprintln!("cannot inspect extraction entry: {err}");
                None
            }
        }
    })
}

#[cfg(windows)]
pub(super) fn in_use(dir: &Path) -> bool {
    entries(dir).any(|(path, meta)| {
        if meta.is_dir() {
            return in_use(&path);
        }
        let Err(err) = fs::OpenOptions::new().write(true).open(&path) else {
            return false;
        };
        let code = err.raw_os_error().map(|code| WIN32_ERROR(code as u32));
        if matches!(code, Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)) {
            return true;
        }
        // A file that cannot be probed may still be held open: treat the directory as busy.
        if err.kind() == std::io::ErrorKind::NotFound {
            return false;
        }
        eprintln!("cannot probe {}: {err}", path.display());
        true
    })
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
    let candidates: Vec<_> = entries(parent)
        .filter_map(|(path, meta)| {
            let name = path.file_name()?.to_str()?;
            (meta.is_dir() && path != selected && is_sibling(app, name) && is_ours(&path, app, exe))
                .then_some(path)
        })
        .collect();
    for (index, path) in candidates.into_iter().enumerate() {
        // Windows can rename a directory even while an executable inside it is running.
        if in_use(&path) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_busy_extraction_needing_replacement_uses_a_sibling() {
        let parent = Path::new("临时 目录");
        let base = parent.join("zhidiedesk");
        let sibling = parent.join("zhidiedesk-48");
        let select = |clear, matching: &Path, busy: &[&Path]| {
            select_dir(
                &base,
                clear,
                &mut 0,
                |path, ts| {
                    *ts = 48;
                    path == matching
                },
                |path| busy.contains(&path),
            )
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
