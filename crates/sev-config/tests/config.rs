use std::fs;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::thread;

use sev_config::{
    Backend, Config, ConfigError, InputMethod, config_path, is_excluded, load, normalize_exclusion,
    save,
};

fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("sev-config-tests").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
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
    assert_eq!(result.config.input_method, InputMethod::Telex);
    assert!(result.config.z_clears_tone);
    assert_eq!(result.config.toggle_hotkey, None);
    assert_eq!(result.config.toggle_method_hotkey, None);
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
        input_method: InputMethod::Vni,
        excluded_apps: vec!["  Code.EXE ".into(), "devenv.exe".into()],
        toggle_hotkey: Some("Ctrl+Shift+V".into()),
        toggle_method_hotkey: Some("Alt+F8".into()),
        start_with_windows: false,
        z_clears_tone: false,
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
    let missing = dir.join("missing");
    let path = missing.join("sev.json");
    // The parent directory does not exist, so creating the temporary file fails.
    assert!(matches!(
        save(&path, &Config::default()),
        Err(ConfigError::Io(_))
    ));
    assert!(!missing.exists());
    assert_eq!(file_names(&dir), Vec::<String>::new());
}

#[cfg(windows)]
#[test]
fn rename_failure_keeps_active_config() {
    let dir = test_dir("rename_failure");
    let path = dir.join("sev.json");
    fs::write(&path, b"{\"enabled\":false}").unwrap();
    // Without FILE_SHARE_DELETE, replacing the active file fails after the backup step.
    let _held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE
        .open(&path)
        .unwrap();
    assert!(save(&path, &Config::default()).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"{\"enabled\":false}");
    assert_eq!(file_names(&dir), ["sev.json", "sev.json.bak"]);
}

#[test]
fn foreign_file_at_old_temp_name_is_untouched() {
    let dir = test_dir("foreign_temp");
    let path = dir.join("sev.json");
    fs::write(dir.join("sev.json.tmp"), b"other writer").unwrap();
    save(&path, &Config::default()).unwrap();
    assert_eq!(fs::read(dir.join("sev.json.tmp")).unwrap(), b"other writer");
    assert!(load(&path).config.enabled);
}

#[test]
fn concurrent_saves_leave_one_complete_config() {
    let dir = test_dir("concurrent");
    let path = dir.join("sev.json");
    let writers: Vec<_> = (0..4)
        .map(|id| {
            let path = path.clone();
            thread::spawn(move || {
                for round in 0..25 {
                    let config = Config {
                        excluded_apps: (0..200)
                            .map(|n| format!("w{id}-r{round}-{n}.exe"))
                            .collect(),
                        ..Config::default()
                    };
                    // Concurrent renames can fail with a sharing violation on Windows; that is
                    // acceptable as long as the active file is never left partial or mixed.
                    if let Err(err) = save(&path, &config) {
                        assert!(matches!(err, ConfigError::Io(_)), "unexpected: {err}");
                    }
                }
            })
        })
        .collect();
    for writer in writers {
        writer.join().unwrap();
    }
    let result = load(&path);
    assert_eq!(result.diagnostic, None);
    assert_eq!(result.config.excluded_apps.len(), 200);
    let writer = result.config.excluded_apps[0].split("-r").next().unwrap();
    assert!(
        result
            .config
            .excluded_apps
            .iter()
            .all(|app| app.starts_with(&format!("{writer}-r")))
    );
    assert!(file_names(&dir).iter().all(|name| !name.ends_with(".tmp")));
}

#[test]
fn save_refuses_corrupt_existing_file_on_every_attempt() {
    let dir = test_dir("refuse_corrupt");
    let path = dir.join("sev.json");
    fs::write(&path, b"{ corrupt").unwrap();
    for _ in 0..2 {
        assert!(matches!(
            save(&path, &Config::default()),
            Err(ConfigError::CorruptExisting { .. })
        ));
    }
    assert_eq!(fs::read(&path).unwrap(), b"{ corrupt");
    assert_eq!(file_names(&dir), ["sev.json"]);
}

#[test]
fn save_refuses_invalid_existing_exclusion() {
    let path = test_dir("refuse_bad_exclusion").join("sev.json");
    fs::write(&path, br#"{"excluded_apps": ["bin/code.exe"]}"#).unwrap();
    assert!(matches!(
        save(&path, &Config::default()),
        Err(ConfigError::CorruptExisting { .. })
    ));
    assert_eq!(
        fs::read(&path).unwrap(),
        br#"{"excluded_apps": ["bin/code.exe"]}"#
    );
}

#[test]
fn save_keeps_replaced_file_as_backup() {
    let dir = test_dir("backup");
    let path = dir.join("sev.json");
    fs::write(&path, b"{\"enabled\":false}").unwrap();
    save(&path, &Config::default()).unwrap();
    assert_eq!(
        fs::read(dir.join("sev.json.bak")).unwrap(),
        b"{\"enabled\":false}"
    );
    assert!(load(&path).config.enabled);
    assert_eq!(file_names(&dir), ["sev.json", "sev.json.bak"]);
}
