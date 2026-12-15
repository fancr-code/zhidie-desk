use super::*;
use crate::zhidie_cleanup::{self, Ctx};

#[test]
fn zhidie_locations_seal_only_metadata_and_leave_legacy_results_unchanged() {
    let profile = std::env::temp_dir().join(format!("zhidie-locations-{}", uuid::Uuid::new_v4()));
    let ctx = Ctx { local_appdata: profile.join(r"AppData\Local"), temp: profile.join("Temp"),
        profile: profile.clone(), known: HashMap::new(), protected: vec![] };
    let mut manifest = vec![serde_json::json!({"item":{"key":"desktop"},"files":[]})];
    let mut rows = vec![serde_json::json!({"key":"desktop"})];
    for (key, included, excluded) in [
        ("workbench", r"userdata\providers\codex\one\shadow\auth.json", r"userdata\project"),
        ("claude", ".credentials.json", r"projects\session.json"),
        ("edge_login", r"Default\Network\Cookies", r"Default\History"),
        ("chrome_login", r"Profile 1\Login Data", r"Profile 1\Bookmarks"),
    ] {
        let root = locations::path(&ctx, key).unwrap();
        for file in [included, excluded] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "fixture").unwrap();
        }
        let snapshot = locations::scan(&ctx, key, &|| Ok(()));
        assert_eq!(snapshot.plan.item.count, 1, "{key}");
        rows.push(located_item(&ctx, &snapshot.plan));
        manifest.push(serde_json::to_value(snapshot).unwrap());
    }
    let mut result = serde_json::json!({"items":rows, "cleanup_manifest":manifest});
    sodiumoxide::init().unwrap();
    let (pk, sk) = box_::gen_keypair();
    remote_scan(&mut result, &base64::encode(pk.as_ref(), base64::Variant::Original)).unwrap();
    assert_eq!(result["items"], serde_json::json!([{"key":"desktop"}]));
    let bytes = base64::decode(result["locations"].as_str().unwrap(), base64::Variant::Original).unwrap();
    let plain = sealedbox::open(&bytes, &pk, &sk).unwrap();
    let mut client = serde_json::json!({});
    apply_locations("cleanup-scan", &mut client, serde_json::from_slice(&plain).unwrap()).unwrap();
    assert_eq!(client["items"], serde_json::json!(rows));
    for private in ["fixture", "fingerprint", "digest", "auth.json", "Cookies"] {
        assert!(!client.to_string().contains(private));
    }
    fs::remove_dir_all(profile).unwrap();
}

#[test]
fn zhidie_ssh_selected_only_rechecks_the_scan_and_never_exports_stamps() {
    let profile = std::env::temp_dir().join(format!("zhidie-picked-{}", uuid::Uuid::new_v4()));
    let ssh = profile.join(".ssh");
    fs::create_dir_all(ssh.join("sub")).unwrap();
    let first = ssh.join("first");
    let second = ssh.join(r"sub\second");
    for path in [&first, &second] {
        fs::write(path, "-----BEGIN OPENSSH PRIVATE KEY-----\nFIXTURE").unwrap();
    }
    let plan = cleanup_ssh_plan(&profile, || Ok(()));
    let listing = ssh_listing(&plan.files);
    assert_eq!(listing[1]["path"], second.to_str().unwrap());
    assert_eq!(listing[1].as_object().unwrap().len(), 4);
    assert!(!listing.to_string().contains("FIXTURE"));
    let manifest = serde_json::json!([plan]);
    let run = || cleanup_one(&profile, "ssh_keys", Some(&[1]), &manifest, || Ok(()));
    fs::write(&second, "-----BEGIN OPENSSH PRIVATE KEY-----\nCHANGED").unwrap();
    assert!(run().unwrap_err().contains("变化"));
    assert!(first.exists() && second.exists());
    let files = cleanup_ssh_plan(&profile, || Ok(())).files;
    assert!(selected_ssh_done(&profile, &files, &[2], || Ok(())).is_err());
    let done = selected_ssh_done(&profile, &files, &[1], || Ok(())).unwrap();
    assert_eq!((done.removed, done.failed), (1, 0));
    assert!(first.exists() && !second.exists());
    fs::remove_dir_all(profile).unwrap();
}

#[test]
fn zhidie_manual_cleanup_preflights_locks_replacement_and_profile_boundary() {
    use std::os::windows::fs::OpenOptionsExt;
    let base = std::env::temp_dir().join(format!("zhidie-manual-{}", uuid::Uuid::new_v4()));
    let profile = base.join("profile");
    let mut ctx = Ctx { local_appdata: profile.join(r"AppData\Local"), temp: profile.join("Temp"),
        profile, known: HashMap::new(), protected: vec![] };
    let key = "cloud_logs";
    let root = locations::path(&ctx, key).unwrap();
    fs::create_dir_all(root.join("cache")).unwrap();
    let first = root.join("a.log");
    let second = root.join(r"cache\last");
    let keep = root.join("settings.json");
    for file in [&first, &second, &keep] { fs::write(file, "fixture").unwrap(); }
    let snapshot = locations::scan(&ctx, key, &|| Ok(()));
    assert_eq!(snapshot.plan.item.count, 2);
    let mut job = serde_json::json!({"job":"a".repeat(32), "action":"cleanup-one", "keys":[key],
        "privacy_lease":"b".repeat(32), "scan_id":"c".repeat(32)});
    assert!(!valid(&serde_json::from_value(job.clone()).unwrap()));
    job["confirm"] = true.into();
    assert!(valid(&serde_json::from_value(job.clone()).unwrap()));
    job["keys"] = serde_json::json!([key, "codex"]);
    assert!(!valid(&serde_json::from_value(job).unwrap()));
    assert!(first.exists() && second.exists());
    let held = OpenOptions::new().read(true).share_mode(0).open(&second).unwrap();
    let run = || locations::run(&ctx, &snapshot, || Ok(())).unwrap_err();
    assert!(run().contains("被占用"));
    drop(held);
    assert!(first.exists() && second.exists());
    fs::rename(&second, root.join("old")).unwrap();
    fs::write(&second, "changed").unwrap();
    assert!(run().contains("变化"));
    assert!(first.exists() && second.exists());
    let scanned = serde_json::to_value(locations::scan(&ctx, key, &|| Ok(()))).unwrap();
    let snapshot = serde_json::from_value(scanned).unwrap();
    let done = locations::run(&ctx, &snapshot, || Ok(())).unwrap();
    assert_eq!((done.removed, done.failed), (2, 0));
    assert!(keep.exists() && !first.exists() && !second.exists());
    ctx.local_appdata = base.clone();
    assert!(locations::path(&ctx, key).is_err());
    assert!(locations::scan(&ctx, key, &|| Ok(())).plan.item.skipped);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn zhidie_manual_row_over_its_limit_or_budget_is_skipped_and_cannot_be_cleared() {
    let profile = std::env::temp_dir().join(format!("zhidie-limit-{}", uuid::Uuid::new_v4()));
    let ctx = Ctx { local_appdata: profile.join(r"AppData\Local"), temp: profile.join("Temp"),
        profile: profile.clone(), known: HashMap::new(), protected: vec![] };
    let root = locations::path(&ctx, "agents").unwrap();
    fs::create_dir_all(root.join("skills")).unwrap();
    for name in ["a", "b", "c", "d"] { fs::write(root.join("skills").join(name), "fixture").unwrap(); }
    // The root, one folder and four files are six entries.
    let fits = locations::scan_within(&ctx, "agents", 6, &|| Ok(()));
    assert_eq!((fits.plan.item.count, fits.plan.item.skipped), (4, false));
    let large = locations::scan_within(&ctx, "agents", 5, &|| Ok(()));
    assert!(large.plan.item.skipped && large.plan.item.note.contains("文件太多"));
    assert!(locations::run(&ctx, &large, || Ok(())).is_err());
    let slow = locations::scan(&ctx, "agents", &|| Err(locations::SLOW.to_owned()));
    assert!(slow.plan.item.skipped && slow.plan.item.note == locations::SLOW);
    assert!(locations::run(&ctx, &slow, || Ok(())).is_err());
    assert!(["a", "b", "c", "d"].iter().all(|name| root.join("skills").join(name).is_file()));
    fs::remove_dir_all(profile).unwrap();
}

#[test]
fn zhidie_bulk_cleanup_leaves_a_codex_login_inside_a_personal_folder() {
    let profile = std::env::temp_dir().join(format!("zhidie-codex-{}", uuid::Uuid::new_v4()));
    let local_appdata = profile.join(r"AppData\Local");
    let documents = profile.join("Documents");
    let home = documents.join("CodexHome");
    fs::create_dir_all(home.join("sessions")).unwrap();
    for file in ["auth.json", "Config.toml", "notes.txt", r"sessions\auth.json"] {
        fs::write(home.join(file), "fixture").unwrap();
    }
    let ctx = Ctx { profile: profile.clone(), known: HashMap::from([("documents", documents)]),
        temp: local_appdata.join("Temp"), local_appdata, protected: vec![] };
    let mut plans = zhidie_cleanup::scan_candidates(&ctx, &["documents".to_owned()]).unwrap();
    assert_eq!(plans[0].item.count, 4);
    assert!(keep_codex_login(&mut plans[0], &home));
    assert!(!keep_codex_login(&mut plans[0], &home));
    let left: Vec<_> = plans[0].files.iter().map(|file| file.path.strip_prefix(&home).unwrap().to_owned()).collect();
    assert_eq!(plans[0].item.count, 2);
    assert!(left.contains(&PathBuf::from("notes.txt")) && left.contains(&PathBuf::from(r"sessions\auth.json")));
    assert_eq!(plans[0].item.note, "已保留应用数据");
    fs::remove_dir_all(profile).unwrap();
}

#[test]
fn zhidie_default_cleanup_keeps_original_scope_per_category() {
    let profile = std::env::temp_dir().join(format!("zhidie-scope-{}", uuid::Uuid::new_v4()));
    let local_appdata = profile.join(r"AppData\Local");
    let mut ctx = Ctx {
        profile: profile.clone(),
        known: HashMap::new(),
        temp: local_appdata.join("Temp"),
        local_appdata,
        protected: vec![profile.join("zhidie-local"), profile.join(SSH_PROJECTS)],
    };
    let cases = [
        ("desktop", "Desktop", "file", r".ssh\id_rsa"),
        ("documents", "Documents", "file", r"WeChat Files\chat"),
        ("downloads", "Downloads", "file", r"Sessions\login"),
        ("pictures", "Pictures", "file", r".claude\settings.json"),
        ("videos", "Videos", "file", r".codex\auth.json"),
        ("music", "Music", "file", r".gemini\settings.json"),
        ("temp", r"AppData\Local\Temp", "file.tmp", "Cookies"),
        ("recent", r"AppData\Roaming\Microsoft\Windows\Recent", "file.lnk", "Login Data"),
        ("t3_data", ".t3", r"userdata\history", r"userdata\secrets\provider-auth-test.bin"),
        ("bridge", "zhidie-local", "project", r".claude\settings.json"),
        ("ssh_keys", ".ssh", "id_ed25519", "id_ed25519.pub"),
    ];
    for (key, dir, remove, keep) in cases {
        let root = profile.join(dir);
        let kept = root.join(keep);
        fs::create_dir_all(kept.parent().unwrap()).unwrap();
        fs::write(&kept, b"keep").unwrap();
        let target = root.join(remove);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, if key == "ssh_keys" { "-----BEGIN OPENSSH PRIVATE KEY-----\nFIXTURE" } else { "data" }).unwrap();
        if !matches!(key, "t3_data" | "bridge" | "ssh_keys") {
            ctx.known.insert(key, root);
        }
    }
    let keys = PERSONAL_KEYS.map(str::to_owned);
    assert!(cleanup_keys(&keys, false));
    assert!(cleanup_keys(&CLEANUP_KEYS.map(str::to_owned), true));
    let mut plans = zhidie_cleanup::scan_candidates(&ctx, &keys).unwrap();
    for key in ["t3_data", "bridge"] {
        plans.push(cleanup_legacy_plan(&profile, key).unwrap());
    }
    let sizes: Vec<_> = plans.iter().map(|p| serialized_bytes(&p.files).unwrap()).collect();
    cleanup_manifest(&profile, &mut plans, &sizes, MAX_CLEANUP_SNAPSHOT).unwrap();
    plans.push(cleanup_ssh_plan(&profile, || Ok(())));
    for (key, dir, remove, keep) in cases {
        let plan = plans.iter().find(|p| p.item.key == key).unwrap();
        let done = match key {
            "t3_data" | "bridge" => run_legacy_plan(&profile, plan, || Ok(())).unwrap(),
            "ssh_keys" => run_cleanup_ssh_plan(&profile, plan, || Ok(())),
            _ => zhidie_cleanup::run(&ctx, plan, || Ok(())).unwrap(),
        };
        assert_eq!((done.removed, done.failed), (1, 0), "{key}: {}", done.note);
        assert!(!profile.join(dir).join(remove).exists(), "{key}");
        assert!(profile.join(dir).join(keep).is_file(), "{key}");
    }
    for key in ["recycle", "clipboard", "browser_edge", "browser_chrome"] {
        let plan = plans.iter().find(|p| p.item.key == key).unwrap();
        assert!(plan.item.skipped, "{key}");
        assert_eq!(zhidie_cleanup::run(&ctx, plan, || Ok(())).unwrap().removed, 0);
    }
    fs::remove_dir_all(profile).unwrap();
}
