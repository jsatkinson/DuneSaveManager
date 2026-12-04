//! Renaming snapshots: folder + meta.json stay in sync, bad names are refused.
use dune_save_manager::*;
use std::{fs, path::Path};

fn make(vault: &Path, name: &str) {
    let dir = vault.join(name);
    fs::create_dir_all(dir.join("data")).unwrap();
    let meta = Meta {
        name: name.into(),
        created: "2026-01-01 00:00".into(),
        unix: 0,
        note: Some("keep me".into()),
        character: CharInfo::default(),
        screenshot: None,
        bytes: 0,
        source_profile: String::new(),
        source_env: None,
    };
    fs::write(dir.join("meta.json"), serde_json::to_string(&meta).unwrap()).unwrap();
}

#[test]
fn renames_folder_and_meta() {
    let vault = std::env::temp_dir().join(format!("dsm-rename-{}", std::process::id()));
    let _ = fs::remove_dir_all(&vault);
    make(&vault, "one");
    make(&vault, "two");

    rename_snapshot(&vault, "one", "  uno ").unwrap();
    assert!(!vault.join("one").exists() && vault.join("uno").join("data").exists());
    let m = read_meta(&vault, "uno").unwrap();
    assert_eq!((m.name.as_str(), m.note.as_deref()), ("uno", Some("keep me")));

    assert!(rename_snapshot(&vault, "uno", "two").is_err(), "name already taken");
    assert!(rename_snapshot(&vault, "uno", "_auto-x").is_err(), "reserved prefix");
    assert!(rename_snapshot(&vault, "uno", "a/b").is_err(), "invalid characters");
    assert!(rename_snapshot(&vault, "uno", "").is_err(), "empty");
    assert!(rename_snapshot(&vault, "missing", "x").is_err(), "unknown snapshot");
    assert!(rename_snapshot(&vault, "uno", "uno").is_ok(), "same name is a no-op");
    assert!(vault.join("uno").exists() && vault.join("two").exists());
    let _ = fs::remove_dir_all(&vault);
}
