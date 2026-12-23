use std::fs;
use std::path::{Path, PathBuf};

use sev_config::{
    Backend, Config, ConfigError, config_path, is_excluded, load, normalize_exclusion, save,
};

fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("sev-config-tests").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn absent_config_uses_defaults() {
    let path = test_dir("absent").join("sev.json");
    let result = load(&path);
    assert_eq!(result.config.backend, Backend::Hook);
    assert!(result.config.enabled);
    assert!(result.config.excluded_apps.is_empty());
    assert_eq!(result.config.toggle_hotkey, None);
    assert_eq!(result.diagnostic, None);
}

#[test]
fn partial_config_fills_defaults_and_empty_hotkey_is_none() {
    let path = test_dir("partial").join("sev.json");
    fs::write(&path, br#"{"enabled": false, "toggle_hotkey": ""}"#).unwrap();
    let result = load(&path);
    assert!(!result.config.enabled);
    assert_eq!(result.config.backend, Backend::Hook);
    assert_eq!(result.config.toggle_hotkey, None);
    assert_eq!(result.diagnostic, None);
}

#[test]
fn config_path_is_sibling_of_executable() {
    let exe = Path::new("portable").join("sev-tray.exe");
    assert_eq!(config_path(&exe), Path::new("portable").join("sev.json"));
}

#[test]
fn round_trip_preserves_values_with_normalized_exclusions() {
    let path = test_dir("round_trip").join("sev.json");
    let config = Config {
        enabled: false,
        backend: Backend::Tsf,
        excluded_apps: vec!["  Code.EXE ".into(), "devenv.exe".into()],
        toggle_hotkey: Some("Ctrl+Shift+V".into()),
    };
    save(&path, &config).unwrap();
    let result = load(&path);
    assert_eq!(result.diagnostic, None);
    assert_eq!(
        result.config,
        Config {
            excluded_apps: vec!["code.exe".into(), "devenv.exe".into()],
            ..config
        }
    );
}

#[test]
fn exclusion_matching_is_case_insensitive() {
    let excluded = vec!["code.exe".to_string()];
    assert!(is_excluded(&excluded, "CODE.exe"));
    assert!(is_excluded(&excluded, "code.exe"));
    assert!(!is_excluded(&excluded, "notepad.exe"));
    assert!(!is_excluded(&[], "code.exe"));
}

#[test]
fn exclusion_entries_are_lowercase_basenames() {
    assert_eq!(normalize_exclusion("  Code.EXE ").unwrap(), "code.exe");
    assert!(matches!(
        normalize_exclusion(""),
        Err(ConfigError::InvalidExclusion(_))
    ));
    assert!(matches!(
        normalize_exclusion("   "),
        Err(ConfigError::InvalidExclusion(_))
    ));
    assert!(matches!(
        normalize_exclusion(r"C:\apps\code.exe"),
        Err(ConfigError::InvalidExclusion(_))
    ));
    assert!(matches!(
        normalize_exclusion("bin/code.exe"),
        Err(ConfigError::InvalidExclusion(_))
    ));
}

#[test]
fn corrupt_json_is_preserved_and_reported() {
    let path = test_dir("corrupt").join("sev.json");
    fs::write(&path, b"{ not json").unwrap();
    let result = load(&path);
    assert_eq!(result.config, Config::default());
    assert!(result.diagnostic.is_some());
    assert_eq!(fs::read(&path).unwrap(), b"{ not json");
}

#[test]
fn invalid_exclusion_in_file_is_treated_as_corrupt() {
    let path = test_dir("bad_exclusion_load").join("sev.json");
    fs::write(&path, br#"{"excluded_apps": ["bin/code.exe"]}"#).unwrap();
    let result = load(&path);
    assert_eq!(result.config, Config::default());
    assert!(result.diagnostic.is_some());
}

#[test]
fn save_rejects_invalid_exclusion_without_writing() {
    let dir = test_dir("invalid_save");
    let path = dir.join("sev.json");
    let config = Config {
        excluded_apps: vec!["bin/code.exe".into()],
        ..Config::default()
    };
    assert!(matches!(
        save(&path, &config),
        Err(ConfigError::InvalidExclusion(_))
    ));
    assert!(!path.exists());
}

#[test]
fn failed_write_keeps_active_config() {
    let dir = test_dir("failed_write");
    let path = dir.join("sev.json");
    fs::write(&path, b"{\"enabled\":false}").unwrap();
    // A directory at the temporary path makes the write fail before the active file is touched.
    fs::create_dir(dir.join("sev.json.tmp")).unwrap();
    assert!(save(&path, &Config::default()).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"{\"enabled\":false}");
    assert!(!dir.join("sev.json.bak").exists());
}

#[test]
fn save_keeps_replaced_file_as_backup() {
    let dir = test_dir("backup");
    let path = dir.join("sev.json");
    fs::write(&path, b"{ corrupt").unwrap();
    save(
        &path,
        &Config {
            enabled: false,
            ..Config::default()
        },
    )
    .unwrap();
    assert_eq!(fs::read(dir.join("sev.json.bak")).unwrap(), b"{ corrupt");

    save(&path, &Config::default()).unwrap();
    assert!(!load(&dir.join("sev.json.bak")).config.enabled);
    assert!(load(&path).config.enabled);
    assert!(!dir.join("sev.json.tmp").exists());
}
