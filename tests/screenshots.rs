//! The screenshots setting: default on, stored as `screenshots = false`, and honored when taking a snapshot.
use dune_save_manager::*;
use std::fs;

#[test]
fn setting_defaults_to_on_and_roundtrips() {
    let c = Config::default();
    assert!(c.screenshots_enabled());
    assert!(!toml::to_string_pretty(&c).unwrap().contains("screenshots"), "unset stays out of the file");
    let off: Config = toml::from_str("screenshots = false").unwrap();
    assert!(!off.screenshots_enabled());
    let on: Config = toml::from_str("screenshots = true").unwrap();
    assert!(on.screenshots_enabled());
    let back: Config = toml::from_str(&toml::to_string_pretty(&off).unwrap()).unwrap();
    assert!(!back.screenshots_enabled());
}

#[test]
fn snapshot_has_no_screenshot_when_disabled() {
    let base = std::env::temp_dir().join(format!("dsm-shots-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let (live, vault) = (base.join("live"), base.join("vault"));
    fs::create_dir_all(&live).unwrap();
    fs::create_dir_all(&vault).unwrap();
    fs::write(live.join("autosave"), b"x").unwrap();
    let img = base.join("pic.png");
    fs::write(&img, b"not really a png").unwrap();

    let on = Config::default();
    let m = take_snapshot(&vault, "with", &live, &on, None, Shot::File(img.clone())).unwrap();
    assert_eq!(m.screenshot.as_deref(), Some("screenshot.png"));
    assert!(vault.join("with").join("screenshot.png").exists());

    let off = Config { screenshots: Some(false), ..Config::default() };
    let m = take_snapshot(&vault, "without", &live, &off, None, Shot::File(img)).unwrap();
    assert!(m.screenshot.is_none());
    assert!(!vault.join("without").join("screenshot.png").exists());

    let html = fs::read_to_string(gallery(&vault, false).unwrap()).unwrap();
    assert!(!html.contains("<img") && !html.contains("no screenshot</div>"));
    let html = fs::read_to_string(gallery(&vault, true).unwrap()).unwrap();
    assert!(html.contains("<img") && html.contains("no screenshot</div>"));
    let _ = fs::remove_dir_all(&base);
}
