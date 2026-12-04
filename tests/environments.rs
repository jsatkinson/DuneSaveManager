//! Environments (FLS_retail, FLS_beta, ...): naming, detection, per-environment resolution, snapshot tagging and
//! loading into an environment that has no save folder yet.
use dune_save_manager::*;
use std::{fs, path::{Path, PathBuf}};

const ID: &str = "76561198000000001";

/// A fresh `PlayerClientStorage` with the given `FLS_*` folders; each `(folder, has_save)` gets `<id>/game.db` if asked.
fn storage(tag: &str, envs: &[(&str, bool)]) -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("dsm-env-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let pcs = base.join("PlayerClientStorage");
    for (folder, save) in envs {
        let d = pcs.join(folder);
        fs::create_dir_all(&d).unwrap();
        if *save {
            fs::create_dir_all(d.join(ID)).unwrap();
            fs::write(d.join(ID).join("game.db"), format!("db of {folder}")).unwrap();
        }
    }
    let vault = base.join("vault");
    fs::create_dir_all(&vault).unwrap();
    (pcs, vault)
}

fn cfg_at(root: &Path) -> Config {
    Config { saves_root: Some(root.to_path_buf()), ..Config::default() }
}

#[test]
fn names_are_normalised_and_labelled() {
    assert_eq!(norm_env("Beta"), "beta");
    assert_eq!(norm_env(" FLS_Beta "), "beta");
    assert_eq!(norm_env("fls_retail"), "retail");
    assert_eq!(env_label("beta"), "Beta");
    assert_eq!(env_label(""), "");
    assert_eq!(env_of_path(Path::new("/x/PlayerClientStorage/FLS_beta/123")), "beta");
    assert_eq!(env_of_path(Path::new("/somewhere/else")), "retail", "no FLS_ folder = Retail");
}

#[test]
fn env_span_marks_the_name_after_fls() {
    let p = r"C:\Users\me\AppData\Local\DuneSandbox\Saved\Cloud\PlayerClientStorage\FLS_retail\765";
    let (a, b) = env_span(p).unwrap();
    assert_eq!(&p[a..b], "retail");
    let (a, b) = env_span("/x/FLS_beta").unwrap();
    assert_eq!(&"/x/FLS_beta"[a..b], "beta");
    assert!(env_span("/x/myFLS_beta/1").is_none(), "only whole folder names");
    assert!(env_span("/no/environment/here").is_none());
}

#[test]
fn live_envs_and_detection() {
    let (pcs, vault) = storage("detect", &[("FLS_retail", true), ("FLS_beta", true), ("FLS_empty", false)]);
    let cfg = cfg_at(&pcs.join("FLS_retail"));
    let mut live = live_envs(&None, &cfg);
    live.sort();
    assert_eq!(live, vec!["beta", "retail"], "a folder without a save is not a live environment");

    let envs = detected_envs(&None, &cfg, &[]);
    assert_eq!(envs, vec!["retail", "beta"], "Retail first, then the rest");

    // An environment only the vault knows about still shows up (e.g. a retired beta).
    let (pcs2, vault2) = storage("vaultonly", &[("FLS_retail", true)]);
    let cfg2 = cfg_at(&pcs2.join("FLS_retail"));
    assert_eq!(detected_envs(&None, &cfg2, &[]), vec!["retail"], "single environment: multi-env features stay off");
    let live2 = pcs2.join("FLS_retail").join(ID);
    take_snapshot(&vault2, "old", &live2, &cfg2, None, Shot::None).unwrap();
    let mut m = read_meta(&vault2, "old").unwrap();
    m.source_env = Some("beta".into());
    fs::write(vault2.join("old").join("meta.json"), serde_json::to_string(&m).unwrap()).unwrap();
    assert_eq!(detected_envs(&None, &cfg2, &all_meta(&vault2)), vec!["retail", "beta"]);
    let _ = vault;
}

#[test]
fn resolves_each_environment_and_prefers_the_same_profile() {
    let (pcs, _) = storage("resolve", &[("FLS_retail", true), ("FLS_beta", true)]);
    // A second profile in beta must not confuse the lookup when the Steam ID matches.
    fs::create_dir_all(pcs.join("FLS_beta").join("999")).unwrap();
    fs::write(pcs.join("FLS_beta").join("999").join("game.db"), b"other").unwrap();

    // Configured as the FLS_retail folder ...
    let cfg = cfg_at(&pcs.join("FLS_retail"));
    assert_eq!(resolve_live_in(&None, &cfg, "retail").unwrap(), pcs.join("FLS_retail").join(ID));
    assert!(resolve_live_in(&None, &cfg, "beta").is_err(), "two profiles in beta and none chosen: ambiguous");
    // ... or as the Steam ID folder: its ID is preferred in the other environment.
    let cfg_id = cfg_at(&pcs.join("FLS_retail").join(ID));
    assert_eq!(resolve_live_in(&None, &cfg_id, "retail").unwrap(), pcs.join("FLS_retail").join(ID));
    assert_eq!(resolve_live_in(&None, &cfg_id, "beta").unwrap(), pcs.join("FLS_beta").join(ID));
    // A configured profile that exists in both is used in both.
    let mut cfg_p = cfg_at(&pcs.join("FLS_retail"));
    cfg_p.profile = Some(ID.into());
    assert_eq!(resolve_live_in(&None, &cfg_p, "beta").unwrap(), pcs.join("FLS_beta").join(ID));
    // Names are accepted in any spelling.
    assert_eq!(resolve_live_in(&None, &cfg_p, "FLS_Beta").unwrap(), pcs.join("FLS_beta").join(ID));
}

#[test]
fn default_env_follows_the_configured_location_then_recency() {
    let (pcs, _) = storage("default", &[("FLS_retail", true), ("FLS_beta", true)]);
    // Pointing the app into FLS_beta selects beta.
    assert_eq!(default_env(&None, &cfg_at(&pcs.join("FLS_beta"))), "beta");
    // Otherwise the most recently written game.db wins.
    let newer = std::time::SystemTime::now() + std::time::Duration::from_secs(120);
    let f = fs::OpenOptions::new().write(true).open(pcs.join("FLS_beta").join(ID).join("game.db")).unwrap();
    f.set_modified(newer).unwrap();
    assert_eq!(default_env(&None, &cfg_at(&pcs.join("FLS_retail"))), "beta");
    // A remembered choice beats both, as long as the environment is still known.
    let mut cfg = cfg_at(&pcs.join("FLS_retail"));
    cfg.env = Some("Retail".into());
    let envs = detected_envs(&None, &cfg, &[]);
    assert_eq!(pick_env(&None, &cfg, &envs), "retail");
    cfg.env = Some("gone".into());
    assert_eq!(pick_env(&None, &cfg, &envs), "beta", "unknown remembered env falls back to the default");
}

#[test]
fn snapshots_are_tagged_and_old_ones_count_as_retail() {
    let (pcs, vault) = storage("tag", &[("FLS_retail", true), ("FLS_beta", true)]);
    let cfg = cfg_at(&pcs.join("FLS_retail"));
    let beta = resolve_live_in(&None, &cfg_at(&pcs.join("FLS_retail").join(ID)), "beta").unwrap();
    let m = take_snapshot(&vault, "b", &beta, &cfg, None, Shot::None).unwrap();
    assert_eq!(m.env(), "beta");
    let m = take_snapshot(&vault, "r", &pcs.join("FLS_retail").join(ID), &cfg, None, Shot::None).unwrap();
    assert_eq!(m.env(), "retail");

    // meta.json written before environments existed has no source_env.
    let legacy = r#"{"name":"x","created":"2026-01-01 00:00","unix":0,"note":null,
        "character":{"name":null,"level":null,"name_src":null,"level_src":null},
        "screenshot":null,"bytes":0,"source_profile":"1"}"#;
    let old: Meta = serde_json::from_str(legacy).unwrap();
    assert!(old.source_env.is_none());
    assert_eq!(old.env(), "retail");
}

#[test]
fn load_goes_into_the_chosen_environment_and_backs_up_there() {
    let (pcs, vault) = storage("load", &[("FLS_retail", true), ("FLS_beta", true)]);
    let cfg = cfg_at(&pcs.join("FLS_retail").join(ID));
    let retail = pcs.join("FLS_retail").join(ID);
    let beta = pcs.join("FLS_beta").join(ID);
    take_snapshot(&vault, "from-beta", &beta, &cfg, None, Shot::None).unwrap();

    // Cross-load: the beta snapshot replaces the Retail save; the backup is of Retail and tagged Retail.
    let target = resolve_load_target(&None, &cfg, "retail", ID).unwrap();
    assert_eq!(target, retail);
    let auto = load_snapshot(&vault, "from-beta", &target, &cfg).unwrap().expect("something to back up");
    assert_eq!(fs::read_to_string(retail.join("game.db")).unwrap(), "db of FLS_beta");
    assert_eq!(read_meta(&vault, &auto).unwrap().env(), "retail");
    // The card stays where it came from.
    assert_eq!(read_meta(&vault, "from-beta").unwrap().env(), "beta");
    // And the beta save itself was not touched.
    assert_eq!(fs::read_to_string(beta.join("game.db")).unwrap(), "db of FLS_beta");
}

#[test]
fn load_creates_a_missing_environment_with_the_retail_steam_id() {
    let (pcs, vault) = storage("create", &[("FLS_retail", true)]);
    let cfg = cfg_at(&pcs.join("FLS_retail"));
    let retail = pcs.join("FLS_retail").join(ID);
    take_snapshot(&vault, "snap", &retail, &cfg, None, Shot::None).unwrap();

    assert!(!pcs.join("FLS_foo").exists());
    let target = resolve_load_target(&None, &cfg, "Foo", "ignored").unwrap();
    assert_eq!(target, pcs.join("FLS_foo").join(ID), "FLS_foo\\<same Steam ID as Retail>");
    let auto = load_snapshot(&vault, "snap", &target, &cfg).unwrap();
    assert!(auto.is_none(), "nothing there to back up");
    assert_eq!(fs::read_to_string(target.join("game.db")).unwrap(), "db of FLS_retail");
    assert!(live_envs(&None, &cfg).contains(&"foo".to_string()), "the new environment is now live");
    // Loading again now backs up the save that exists, tagged with the new environment.
    let auto = load_snapshot(&vault, "snap", &target, &cfg).unwrap().unwrap();
    assert_eq!(read_meta(&vault, &auto).unwrap().env(), "foo");
}

#[test]
fn creation_mirrors_retail_without_a_steam_id_folder_and_never_guesses() {
    // Retail keeps game.db directly in FLS_retail: so does the new environment.
    let (pcs, _) = storage("flat", &[("FLS_retail", false)]);
    fs::write(pcs.join("FLS_retail").join("game.db"), b"x").unwrap();
    let cfg = cfg_at(&pcs.join("FLS_retail"));
    assert_eq!(resolve_load_target(&None, &cfg, "foo", "").unwrap(), pcs.join("FLS_foo"));

    // An environment folder that already holds a profile is used as is, and an ambiguous one is an error.
    let (pcs, _) = storage("nogue", &[("FLS_retail", true), ("FLS_beta", true)]);
    fs::create_dir_all(pcs.join("FLS_beta").join("999")).unwrap();
    fs::write(pcs.join("FLS_beta").join("999").join("game.db"), b"o").unwrap();
    let cfg = cfg_at(&pcs.join("FLS_retail"));
    assert!(resolve_load_target(&None, &cfg, "beta", ID).is_err());

    // Retail itself is never created, and no Retail save + no usable snapshot id = a clear error.
    let (pcs, _) = storage("noretail", &[("FLS_retail", false)]);
    let cfg = cfg_at(&pcs.join("FLS_retail"));
    assert!(resolve_load_target(&None, &cfg, "retail", ID).is_err());
    assert!(resolve_load_target(&None, &cfg, "foo", "not-a-steam-id").is_err());
    assert_eq!(resolve_load_target(&None, &cfg, "foo", ID).unwrap(), pcs.join("FLS_foo").join(ID), "snapshot's own id as fallback");

    // A save location outside any FLS_* folder can't host other environments.
    let loose = std::env::temp_dir().join(format!("dsm-env-loose-{}", std::process::id()));
    let _ = fs::remove_dir_all(&loose);
    fs::create_dir_all(&loose).unwrap();
    fs::write(loose.join("game.db"), b"x").unwrap();
    let cfg = cfg_at(&loose);
    assert_eq!(resolve_live_in(&None, &cfg, "retail").unwrap(), loose);
    assert!(resolve_load_target(&None, &cfg, "foo", ID).is_err());
}

#[test]
fn autosaves_can_be_deleted_per_environment() {
    let (pcs, vault) = storage("autos", &[("FLS_retail", true), ("FLS_beta", true)]);
    let cfg = cfg_at(&pcs.join("FLS_retail").join(ID));
    take_snapshot(&vault, "_auto-1", &pcs.join("FLS_retail").join(ID), &cfg, None, Shot::None).unwrap();
    take_snapshot(&vault, "_auto-2", &pcs.join("FLS_beta").join(ID), &cfg, None, Shot::None).unwrap();
    take_snapshot(&vault, "keep", &pcs.join("FLS_beta").join(ID), &cfg, None, Shot::None).unwrap();
    assert_eq!(delete_autosaves_in(&vault, "Beta").unwrap(), 1);
    let left: Vec<String> = all_meta(&vault).into_iter().map(|m| m.name).collect();
    assert!(left.contains(&"_auto-1".to_string()) && left.contains(&"keep".to_string()) && !left.contains(&"_auto-2".to_string()));
}

#[test]
fn remembered_environment_roundtrips_in_settings() {
    assert!(!toml::to_string_pretty(&Config::default()).unwrap().contains("env"), "unset stays out of the file");
    let c: Config = toml::from_str("env = \"beta\"").unwrap();
    assert_eq!(c.env.as_deref(), Some("beta"));
    let back: Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
    assert_eq!(back.env.as_deref(), Some("beta"));
    // Settings files from before environments existed still load.
    let old: Config = toml::from_str("saves_root = \"/x\"").unwrap();
    assert!(old.env.is_none());
}
