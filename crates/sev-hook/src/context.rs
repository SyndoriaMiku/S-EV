//! Foreground-process snapshot for the keyboard callback. The expensive process lookup runs on a
//! context worker. The callback only takes a try-lock on the slot and a try-read on the config,
//! and passes input through whenever either is busy or the snapshot is missing or stale.

use std::sync::RwLock;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sev_config::{Backend, Config, is_excluded};

/// How long a snapshot may be used. The worker refreshes it well inside this bound.
pub const MAX_SNAPSHOT_AGE: Duration = Duration::from_millis(1000);
/// Worker refresh period, so a snapshot stays fresh through idle time while the hook runs.
pub const REFRESH_INTERVAL: Duration = Duration::from_millis(200);

/// Reads the foreground window and its process information. Implemented with Win32 in production
/// and with a fake in tests.
pub trait Foreground: Send {
    /// Handle of the foreground window, or 0 when there is none.
    fn window(&mut self) -> isize;
    /// Lowercase executable basename of the window's process, if it can be read.
    fn basename(&mut self, window: isize) -> Option<String>;
    /// Whether the window's process has Chromium browser modules loaded.
    fn chromium(&mut self, _window: isize) -> bool {
        false
    }
}

/// What the worker last observed about the foreground window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub window: isize,
    pub basename: Option<String>,
    pub chromium: bool,
    pub taken: Instant,
}

/// Shared snapshot slot. The callback only ever try-locks it.
pub type Slot = Mutex<Option<Snapshot>>;

/// Records the current foreground window and its process information. Runs on the worker, never
/// the callback.
pub fn refresh<F: Foreground>(slot: &Slot, foreground: &mut F, now: Instant) {
    let window = foreground.window();
    let (basename, chromium) = if window == 0 {
        (None, false)
    } else {
        let basename = foreground.basename(window);
        let chromium = basename.is_some() && foreground.chromium(window);
        (basename, chromium)
    };
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(Snapshot {
            window,
            basename,
            chromium,
            taken: now,
        });
    }
}

/// Waits for refresh requests and periodic ticks until every requester has gone.
pub fn context_worker<F: Foreground>(slot: Arc<Slot>, requests: Receiver<()>, mut foreground: F) {
    refresh(&slot, &mut foreground, Instant::now());
    while !matches!(
        requests.recv_timeout(REFRESH_INTERVAL),
        Err(RecvTimeoutError::Disconnected)
    ) {
        refresh(&slot, &mut foreground, Instant::now());
    }
}

/// Foreground process basename and Chromium status when Telex applies to `window`, otherwise
/// `None`. Never blocks.
pub fn active_app(
    slot: &Slot,
    requests: &SyncSender<()>,
    config: &RwLock<Config>,
    window: isize,
    now: Instant,
) -> Option<(String, bool)> {
    let Some((basename, chromium)) = fresh_app(slot, window, now) else {
        // Full queue means a refresh is already pending, so skipping is fine.
        let _ = requests.try_send(());
        return None;
    };
    let config = config.try_read().ok()?;
    app_allows(&config, &basename).then_some((basename, chromium))
}

/// Whether Telex applies to the window `window`. Never blocks. A busy lock, a missing, stale or
/// foreign snapshot, or a failed name lookup means "not active", and a refresh is requested.
pub fn telex_active(
    slot: &Slot,
    requests: &SyncSender<()>,
    config: &RwLock<Config>,
    window: isize,
    now: Instant,
) -> bool {
    active_app(slot, requests, config, window, now).is_some()
}

/// Process info from a snapshot of `window` no older than `MAX_SNAPSHOT_AGE`. Busy slot means
/// `None`.
fn fresh_app(slot: &Slot, window: isize, now: Instant) -> Option<(String, bool)> {
    let Ok(guard) = slot.try_lock() else {
        return None;
    };
    let snapshot = guard.as_ref()?;
    if snapshot.window != window || now.saturating_duration_since(snapshot.taken) > MAX_SNAPSHOT_AGE
    {
        return None;
    }
    let basename = snapshot.basename.as_deref()?;
    (!basename.is_empty()).then(|| (basename.to_owned(), snapshot.chromium))
}

fn app_allows(config: &Config, basename: &str) -> bool {
    config.enabled
        && config.backend == Backend::Hook
        && !is_excluded(&config.excluded_apps, basename)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
    use std::sync::{Arc, Mutex, RwLock};
    use std::time::{Duration, Instant};

    use sev_config::{Backend, Config};

    use super::{
        Foreground, MAX_SNAPSHOT_AGE, Slot, Snapshot, active_app, context_worker, refresh,
        telex_active,
    };

    /// Fake foreground: a fixed window and a table of executable names.
    struct FakeForeground {
        window: isize,
        names: HashMap<isize, String>,
        chromium: HashMap<isize, bool>,
    }

    impl Foreground for FakeForeground {
        fn window(&mut self) -> isize {
            self.window
        }

        fn basename(&mut self, window: isize) -> Option<String> {
            self.names.get(&window).cloned()
        }

        fn chromium(&mut self, window: isize) -> bool {
            self.chromium.get(&window).copied().unwrap_or(false)
        }
    }

    /// Windows 7 is notepad, 8 is code, and 9 has no readable process name.
    fn foreground(window: isize) -> FakeForeground {
        FakeForeground {
            window,
            names: HashMap::from([(7, "notepad.exe".to_owned()), (8, "code.exe".to_owned())]),
            chromium: HashMap::new(),
        }
    }

    fn snapshot(window: isize, basename: Option<&str>, taken: Instant) -> Snapshot {
        Snapshot {
            window,
            basename: basename.map(str::to_owned),
            chromium: false,
            taken,
        }
    }

    fn slot_with(snapshot: Snapshot) -> Slot {
        Mutex::new(Some(snapshot))
    }

    fn requests() -> (SyncSender<()>, Receiver<()>) {
        sync_channel(1)
    }

    #[test]
    fn fresh_snapshot_of_the_same_window_allows_telex_without_a_refresh() {
        let taken = Instant::now();
        let slot = slot_with(snapshot(7, Some("notepad.exe"), taken));
        let (tx, rx) = requests();
        let config = RwLock::new(Config::default());
        assert!(telex_active(&slot, &tx, &config, 7, taken));
        assert!(rx.try_recv().is_err(), "a fresh hit needs no refresh");
    }

    #[test]
    fn excluded_app_is_inactive_even_with_a_fresh_snapshot() {
        let taken = Instant::now();
        let slot = slot_with(snapshot(7, Some("notepad.exe"), taken));
        let (tx, rx) = requests();
        let config = RwLock::new(Config {
            excluded_apps: vec!["notepad.exe".to_owned()],
            ..Config::default()
        });
        assert!(!telex_active(&slot, &tx, &config, 7, taken));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn disabled_or_tsf_config_is_inactive() {
        let taken = Instant::now();
        let slot = slot_with(snapshot(7, Some("notepad.exe"), taken));
        let (tx, _rx) = requests();
        let disabled = RwLock::new(Config {
            enabled: false,
            ..Config::default()
        });
        let tsf = RwLock::new(Config {
            backend: Backend::Tsf,
            ..Config::default()
        });
        assert!(!telex_active(&slot, &tx, &disabled, 7, taken));
        assert!(!telex_active(&slot, &tx, &tsf, 7, taken));
    }

    #[test]
    fn missing_snapshot_is_inactive_and_requests_a_refresh() {
        let (tx, rx) = requests();
        let slot: Slot = Mutex::new(None);
        let config = RwLock::new(Config::default());
        assert!(!telex_active(&slot, &tx, &config, 7, Instant::now()));
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn snapshot_of_another_window_is_inactive_and_requests_a_refresh() {
        let taken = Instant::now();
        let slot = slot_with(snapshot(8, Some("code.exe"), taken));
        let (tx, rx) = requests();
        let config = RwLock::new(Config::default());
        assert!(!telex_active(&slot, &tx, &config, 7, taken));
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn stale_snapshot_is_inactive_and_requests_a_refresh() {
        let taken = Instant::now();
        let slot = slot_with(snapshot(7, Some("notepad.exe"), taken));
        let (tx, rx) = requests();
        let config = RwLock::new(Config::default());
        let later = taken + MAX_SNAPSHOT_AGE + Duration::from_millis(1);
        assert!(!telex_active(&slot, &tx, &config, 7, later));
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn snapshot_at_the_age_limit_is_still_fresh() {
        let taken = Instant::now();
        let slot = slot_with(snapshot(7, Some("notepad.exe"), taken));
        let (tx, _rx) = requests();
        let config = RwLock::new(Config::default());
        assert!(telex_active(
            &slot,
            &tx,
            &config,
            7,
            taken + MAX_SNAPSHOT_AGE
        ));
    }

    #[test]
    fn failed_name_lookup_is_inactive_and_requests_a_refresh() {
        let taken = Instant::now();
        let slot = slot_with(snapshot(9, None, taken));
        let (tx, rx) = requests();
        let config = RwLock::new(Config::default());
        assert!(!telex_active(&slot, &tx, &config, 9, taken));
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn busy_snapshot_slot_never_blocks_and_passes_through() {
        let taken = Instant::now();
        let slot = slot_with(snapshot(7, Some("notepad.exe"), taken));
        let (tx, rx) = requests();
        let config = RwLock::new(Config::default());
        let _held = slot.lock().unwrap();
        assert!(!telex_active(&slot, &tx, &config, 7, taken));
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn busy_config_never_blocks_and_passes_through() {
        let taken = Instant::now();
        let slot = slot_with(snapshot(7, Some("notepad.exe"), taken));
        let (tx, rx) = requests();
        let config = RwLock::new(Config::default());
        let _writer = config.write().unwrap();
        assert!(!telex_active(&slot, &tx, &config, 7, taken));
        assert!(
            rx.try_recv().is_err(),
            "the snapshot was fresh, so no refresh is needed"
        );
    }

    #[test]
    fn refresh_records_the_foreground_window_and_its_name() {
        let taken = Instant::now();
        let slot: Slot = Mutex::new(None);
        refresh(&slot, &mut foreground(8), taken);
        let (tx, _rx) = requests();
        let config = RwLock::new(Config::default());
        assert!(telex_active(&slot, &tx, &config, 8, taken));
    }

    #[test]
    fn refresh_records_chromium_engine_detection_for_the_foreground_app() {
        let taken = Instant::now();
        let slot: Slot = Mutex::new(None);
        let mut fg = foreground(7);
        fg.names.insert(7, "unknown-browser.exe".to_owned());
        fg.chromium.insert(7, true);
        refresh(&slot, &mut fg, taken);
        {
            let recorded = slot.lock().unwrap();
            assert_eq!(
                recorded.as_ref().map(|snapshot| snapshot.chromium),
                Some(true)
            );
        }
        let (tx, _rx) = requests();
        let config = RwLock::new(Config::default());
        assert_eq!(
            active_app(&slot, &tx, &config, 7, taken),
            Some(("unknown-browser.exe".to_owned(), true))
        );
    }

    #[test]
    fn refresh_without_a_readable_name_leaves_telex_inactive() {
        let taken = Instant::now();
        let slot: Slot = Mutex::new(None);
        refresh(&slot, &mut foreground(9), taken);
        let (tx, rx) = requests();
        let config = RwLock::new(Config::default());
        assert!(!telex_active(&slot, &tx, &config, 9, taken));
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn worker_refreshes_on_request_and_exits_when_requests_close() {
        let slot = Arc::new(Mutex::new(None));
        let (tx, rx) = sync_channel(1);
        tx.send(()).unwrap();
        drop(tx);
        context_worker(Arc::clone(&slot), rx, foreground(7));
        let recorded = slot.lock().unwrap();
        assert_eq!(recorded.as_ref().map(|s| s.window), Some(7));
    }
}
