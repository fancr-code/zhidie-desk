use hbb_common::{anyhow::anyhow, bail, ResultType};
use std::{fs, path::Path};

const BUNDLE_ID: &str = "top.fancr.zhidiedesk";
const LEAF: &str = "5af7e265fbb924c2388014beb9e297e17d7499e1";

fn requirements() -> [String; 2] {
    [
        format!(r#"identifier "{BUNDLE_ID}" and certificate leaf = H"{LEAF}""#),
        format!(r#"identifier service and certificate leaf = H"{LEAF}""#),
    ]
}

fn check_build(candidate: u64, expected: u64, installed: u64) -> ResultType<()> {
    if candidate != expected || installed == 0 || candidate <= installed {
        bail!("安装包构建号校验失败");
    }
    Ok(())
}

fn swap(target: &Path, staged: &Path) -> ResultType<()> {
    let backup = target.with_file_name(format!(".ZhidieDesk.app.old.{}", std::process::id()));
    if backup.try_exists()? {
        bail!("上次更新的备份仍在，请先恢复旧版本");
    }
    fs::rename(target, &backup)?;
    if let Err(error) = fs::rename(staged, target) {
        fs::rename(&backup, target).map_err(|rollback| {
            anyhow!(
                "安装失败：{error}，恢复失败：{rollback}，旧版本保留在 {}",
                backup.display()
            )
        })?;
        return Err(error.into());
    }
    if let Err(error) = fs::remove_dir_all(&backup) {
        hbb_common::log::warn!("Failed to remove previous ZhidieDesk bundle: {error}");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) use native::*;

#[cfg(target_os = "macos")]
mod native {
    use super::{check_build, requirements, swap, BUNDLE_ID};
    use crate::platform::macos::{
        attach_dmg, is_installed_daemon, quit_gui, read_bundle_plist_value, relaunch_after_update_exit,
        try_remove_temp_update_dir, update_temp, update_to_verified_dmg, validate_update_tree,
    };
    use cocoa::{
        appkit::NSApp,
        base::{id, YES},
    };
    use dispatch::Queue;
    use hbb_common::{anyhow::anyhow, bail, libc, ResultType};
    use objc::{msg_send, sel, sel_impl};
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, MetadataExt},
        path::{Path, PathBuf},
        process::Command,
    };

    const TARGET: &str = "/Applications/ZhidieDesk.app";
    pub(crate) const CANCELLED: &str = "已取消管理员授权，请重试并输入密码";

    pub(crate) fn is_client() -> bool {
        crate::get_app_name() == "ZhidieDesk" && !hbb_common::config::is_incoming_only()
    }

    pub(crate) fn main_window_visible() -> bool {
        let mut visible = false;
        Queue::main().exec_sync(|| unsafe {
            let window: id = msg_send![NSApp(), mainWindow];
            if !window.is_null() {
                let shown: cocoa::base::BOOL = msg_send![window, isVisible];
                let minimized: cocoa::base::BOOL = msg_send![window, isMiniaturized];
                visible = shown == YES && minimized != YES;
            }
        });
        visible
    }

    pub(crate) fn create_download() -> ResultType<(fs::File, PathBuf)> {
        update_temp::create_update_temp_dmg_file()
    }

    fn read_build(app: &Path) -> ResultType<u64> {
        let value = read_bundle_plist_value(app, "ZhidieBuild")?;
        if !value.bytes().all(|b| b.is_ascii_digit()) {
            bail!("安装包构建号无效");
        }
        Ok(value.parse()?)
    }

    fn verify_app(app: &Path, expected: u64) -> ResultType<u64> {
        validate_update_tree(app, None)?;
        if read_bundle_plist_value(app, "CFBundleIdentifier")? != BUNDLE_ID
            || read_bundle_plist_value(app, "CFBundleExecutable")? != "ZhidieDesk"
        {
            bail!("安装包标识校验失败");
        }
        let build = read_build(app)?;
        if build != expected
            || build == 0
            || !Command::new("/usr/bin/plutil")
                .args(["-extract", "ZhidieBuild", "raw", "-expect", "integer", "-o", "-"])
                .arg(app.join("Contents/Info.plist"))
                .output()?
                .status
                .success()
        {
            bail!("安装包构建号校验失败");
        }
        let bin = app.join("Contents/MacOS/ZhidieDesk");
        let service = app.join("Contents/MacOS/service");
        if !Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(app)
            .status()?
            .success()
        {
            bail!("安装包签名校验失败");
        }
        let [app_req, service_req] = requirements();
        for (path, req) in [(app, app_req), (service.as_path(), service_req)] {
            if !Command::new("/usr/bin/codesign")
                .arg("-v")
                .arg(format!("-R={req}"))
                .arg(path)
                .status()?
                .success()
            {
                bail!("安装包签名证书校验失败");
            }
        }
        for path in [bin, service] {
            let arch = Command::new("/usr/bin/lipo").arg("-archs").arg(path).output()?;
            if !arch.status.success() || String::from_utf8(arch.stdout)?.trim() != "arm64" {
                bail!("安装包架构校验失败");
            }
        }
        Ok(build)
    }

    pub(crate) fn has_service() -> ResultType<bool> {
        // Even a partial service installation must stay root-owned.
        Ok(is_installed_daemon(false)
            || crate::zhidie_lan_mac::installed()?
            || Path::new("/Library/LaunchDaemons/com.carriez.ZhidieDesk_service.plist").try_exists()?
            || Path::new("/Library/LaunchAgents/com.carriez.ZhidieDesk_server.plist").try_exists()?)
    }

    pub(crate) fn finish_update() -> ResultType<()> {
        relaunch_after_update_exit("ZhidieDesk")?;
        try_remove_temp_update_dir(Some(&update_temp::get_update_temp_dir_string()));
        Queue::main().exec_async(quit_gui);
        Ok(())
    }

    pub(crate) fn install(
        dmg: &Path,
        build: u64,
        sha256: &str,
        size: u64,
        installing: impl FnOnce(),
    ) -> ResultType<()> {
        let target = Path::new(TARGET);
        let service = has_service()?;
        if install_at(dmg, build, sha256, size, target, service, installing)? {
            finish_update()?;
        }
        Ok(())
    }

    // The privileged updater handles its own relaunch. A test target never goes to osascript.
    fn install_at(
        dmg: &Path,
        build: u64,
        sha256: &str,
        size: u64,
        target: &Path,
        service: bool,
        installing: impl FnOnce(),
    ) -> ResultType<bool> {
        let file = dmg.to_str().ok_or_else(|| anyhow!("安装包路径无效"))?;
        let meta = fs::symlink_metadata(target)?;
        if !meta.is_dir() || read_bundle_plist_value(target, "CFBundleIdentifier")? != BUNDLE_ID {
            bail!("已安装的应用标识校验失败");
        }
        let mut user = !service && meta.uid() == unsafe { libc::geteuid() };
        let local = target.with_file_name(format!(".ZhidieDesk.app.new.{}", std::process::id()));
        let private = dmg.with_extension("stage");
        let create = |path: &Path| fs::DirBuilder::new().mode(0o700).create(path);
        if user {
            match create(&local) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => user = false,
                Err(e) => return Err(e.into()),
            }
        }
        let staging = if user {
            &local
        } else {
            create(&private)?;
            &private
        };
        let result = (|| -> ResultType<()> {
            let app = staging.join("ZhidieDesk.app");
            let guard = attach_dmg(file)?;
            let source = Path::new(guard.mount_point()).join("ZhidieDesk.app");
            if !fs::symlink_metadata(&source)?.is_dir()
                || !Command::new("/usr/bin/ditto")
                    .arg(source)
                    .arg(&app)
                    .status()?
                    .success()
            {
                bail!("安装包解压失败");
            }
            drop(guard);
            let candidate = verify_app(&app, build)?;
            check_build(candidate, build, read_build(target)?)?;
            installing();
            if user {
                swap(target, &app)
            } else if target == Path::new(TARGET) {
                update_to_verified_dmg(file, sha256, Some(size)).map_err(|err| {
                    if err.to_string().contains("(-128)") {
                        anyhow!(CANCELLED)
                    } else {
                        err
                    }
                })
            } else {
                bail!("无法在测试目录执行管理员安装");
            }
        })();
        if let Err(error) = fs::remove_dir_all(staging) {
            if error.kind() != std::io::ErrorKind::NotFound {
                hbb_common::log::warn!("Failed to clean ZhidieDesk staging directory: {error}");
            }
        }
        result.map(|()| user)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::{platform::macos::copy_and_verify_dmg_file, update_hash::sha256_reader_hex};

        #[test]
        #[ignore = "set ZHIDIE_OLD_DMG and ZHIDIE_NEW_DMG to two signed arm64 releases"]
        fn zhidie_local_dmgs() -> ResultType<()> {
            let old = std::env::var("ZHIDIE_OLD_DMG")?;
            let new = std::env::var("ZHIDIE_NEW_DMG")?;
            let dir = std::env::temp_dir().join(format!("zhidie-test-{}", uuid::Uuid::new_v4()));
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
            let target = dir.join("ZhidieDesk.app");
            let previous = attach_dmg(&old)?;
            assert!(Command::new("/usr/bin/ditto")
                .arg(Path::new(previous.mount_point()).join("ZhidieDesk.app"))
                .arg(&target)
                .status()?
                .success());
            drop(previous);
            let before = read_build(&target)?;
            let size = fs::metadata(&new)?.len();
            let hash = sha256_reader_hex(&mut fs::File::open(&new)?)?;
            let copy = copy_and_verify_dmg_file(&new, &hash, Some(size))?;
            let mounted = attach_dmg(copy.path.to_str().unwrap())?;
            let build = read_build(&Path::new(mounted.mount_point()).join("ZhidieDesk.app"))?;
            drop(mounted);
            assert!(build > before);
            let apply = |expected| install_at(&copy.path, expected, &hash, size, &target, false, || {});
            assert!(apply(before).is_err());
            assert_eq!(read_build(&target)?, before);
            assert!(apply(build)?);
            assert_eq!(read_build(&target)?, build);
            assert!(swap(&target, &dir.join("missing.app")).is_err());
            assert_eq!(read_build(&target)?, build);
            assert!(Command::new("/usr/bin/codesign")
                .args(["--force", "--deep", "-s", "-"])
                .arg(&target)
                .status()?
                .success());
            assert!(verify_app(&target, build)
                .unwrap_err()
                .to_string()
                .contains("证书"));
            assert!(Command::new("/usr/libexec/PlistBuddy")
                .args(["-c", "Set :CFBundleIdentifier example.invalid"])
                .arg(target.join("Contents/Info.plist"))
                .status()?
                .success());
            assert!(verify_app(&target, build)
                .unwrap_err()
                .to_string()
                .contains("标识"));
            fs::remove_dir_all(dir)?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_the_manifest_build_and_an_upgrade_over_disk() {
        assert!(check_build(42, 42, 41).is_ok());
        for (candidate, expected, installed) in [(42, 43, 41), (42, 42, 42), (42, 42, 43), (42, 42, 0)] {
            assert!(check_build(candidate, expected, installed).is_err());
        }
    }

    #[test]
    fn both_identifiers_are_bound_to_the_release_certificate() {
        assert_eq!(
            requirements(),
            [
                r#"identifier "top.fancr.zhidiedesk" and certificate leaf = H"5af7e265fbb924c2388014beb9e297e17d7499e1""#,
                r#"identifier service and certificate leaf = H"5af7e265fbb924c2388014beb9e297e17d7499e1""#,
            ]
        );
    }

    #[test]
    fn user_swap_commits_or_restores_the_previous_app() {
        let dir = std::env::temp_dir().join(format!("zhidie-swap-{}", uuid::Uuid::new_v4()));
        let target = dir.join("ZhidieDesk.app");
        let staged = dir.join("staged.app");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("version"), "old").unwrap();
        assert!(swap(&target, &staged).is_err());
        assert_eq!(fs::read_to_string(target.join("version")).unwrap(), "old");
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("version"), "new").unwrap();
        swap(&target, &staged).unwrap();
        assert_eq!(fs::read_to_string(target.join("version")).unwrap(), "new");
        fs::remove_dir_all(dir).unwrap();
    }
}
