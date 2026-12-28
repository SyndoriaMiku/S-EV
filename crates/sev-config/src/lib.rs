//! Portable `sev.json` configuration shared by the tray and input backends.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
pub use sev_core::InputMethod;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Hook,
    Tsf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    pub backend: Backend,
    pub input_method: InputMethod,
    pub excluded_apps: Vec<String>,
    pub toggle_hotkey: Option<String>,
    pub toggle_method_hotkey: Option<String>,
    pub start_with_windows: bool,
    pub z_clears_tone: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            backend: Backend::Hook,
            input_method: InputMethod::Telex,
            excluded_apps: Vec::new(),
            toggle_hotkey: None,
            toggle_method_hotkey: None,
            start_with_windows: false,
            z_clears_tone: true,
        }
    }
}

impl Config {
    /// Canonical form written to and read from disk: exclusions are lowercase basenames and
    /// an empty hotkey means "not configured".
    fn normalized(&self) -> Result<Config, ConfigError> {
        let excluded_apps = self
            .excluded_apps
            .iter()
            .map(|entry| normalize_exclusion(entry))
            .collect::<Result<Vec<_>, _>>()?;
        let toggle_hotkey = self
            .toggle_hotkey
            .as_deref()
            .map(str::trim)
            .filter(|hotkey| !hotkey.is_empty())
            .map(str::to_owned);
        let toggle_method_hotkey = self
            .toggle_method_hotkey
            .as_deref()
            .map(str::trim)
            .filter(|hotkey| !hotkey.is_empty())
            .map(str::to_owned);
        Ok(Config {
            excluded_apps,
            toggle_hotkey,
            toggle_method_hotkey,
            ..self.clone()
        })
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Io(std::io::Error),
    Json(serde_json::Error),
    InvalidExclusion(String),
    CorruptExisting { reason: String },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Json(err) => write!(f, "invalid JSON: {err}"),
            Self::InvalidExclusion(entry) => write!(f, "invalid excluded app name: {entry:?}"),
            Self::CorruptExisting { reason } => {
                write!(f, "refusing to overwrite corrupt config: {reason}")
            }
        }
    }
}

pub struct LoadResult {
    pub config: Config,
    pub diagnostic: Option<String>,
}

pub fn config_path(exe_path: &Path) -> PathBuf {
    exe_path.with_file_name("sev.json")
}

pub fn normalize_exclusion(entry: &str) -> Result<String, ConfigError> {
    let name = entry.trim();
    if name.is_empty() || name.contains(['/', '\\']) {
        return Err(ConfigError::InvalidExclusion(entry.to_owned()));
    }
    Ok(name.to_ascii_lowercase())
}

pub fn is_excluded(excluded_apps: &[String], exe_name: &str) -> bool {
    excluded_apps
        .iter()
        .any(|entry| entry.eq_ignore_ascii_case(exe_name))
}

/// Never writes to `path`: a corrupt file stays byte-for-byte for the user to inspect.
pub fn load(path: &Path) -> LoadResult {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return LoadResult {
                config: Config::default(),
                diagnostic: None,
            };
        }
        Err(err) => return defaults_with(ConfigError::Io(err)),
    };
    match parse(&bytes) {
        Ok(config) => LoadResult {
            config,
            diagnostic: None,
        },
        Err(err) => defaults_with(err),
    }
}

fn parse(bytes: &[u8]) -> Result<Config, ConfigError> {
    serde_json::from_slice::<Config>(bytes)
        .map_err(ConfigError::Json)
        .and_then(|config| config.normalized())
}

fn defaults_with(err: ConfigError) -> LoadResult {
    LoadResult {
        config: Config::default(),
        diagnostic: Some(format!("using defaults, config left unchanged: {err}")),
    }
}

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Writes a uniquely named temporary sibling, flushes it, then replaces `path`. The previous file
/// is copied to `sev.json.bak` before replacement. A corrupt existing file is never overwritten,
/// so its bytes survive until a human fixes or deletes it. Any failure leaves the active file
/// untouched.
pub fn save(path: &Path, config: &Config) -> Result<(), ConfigError> {
    let config = config.normalized()?;
    let json = serde_json::to_vec_pretty(&config).map_err(ConfigError::Json)?;
    refuse_corrupt_existing(path)?;
    let tmp = sibling(
        path,
        &format!(
            ".{}-{}.tmp",
            process::id(),
            NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ),
    );
    // `create_new` never truncates a file another writer owns, so failure here removes nothing.
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(ConfigError::Io)?;
    let result = write_tmp(file, &json).and_then(|()| {
        if path.exists() {
            fs::copy(path, sibling(path, ".bak")).map_err(ConfigError::Io)?;
        }
        fs::rename(&tmp, path).map_err(ConfigError::Io)
    });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn refuse_corrupt_existing(path: &Path) -> Result<(), ConfigError> {
    match fs::read(path) {
        Ok(bytes) => parse(&bytes)
            .map(|_| ())
            .map_err(|err| ConfigError::CorruptExisting {
                reason: err.to_string(),
            }),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ConfigError::Io(err)),
    }
}

fn write_tmp(mut file: File, json: &[u8]) -> Result<(), ConfigError> {
    file.write_all(json).map_err(ConfigError::Io)?;
    file.sync_all().map_err(ConfigError::Io)
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}
