//! Background monitoring: scans on a schedule (or on request), applies the
//! user's per-drive thresholds, logs history, raises notifications and keeps
//! the tray status up to date. Runs on its own thread so it keeps working
//! while the window is hidden in the tray.

use crate::disk::{self, Disk, Health};
use crate::history;
use crate::settings::{NotifyKind, Settings};
use std::collections::HashMap;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// title, body, play sound
pub type Notifier = Arc<dyn Fn(String, String, bool) + Send + Sync>;
/// worst health, tooltip, notifications paused
pub type StatusSink = Arc<dyn Fn(Health, String, bool) + Send + Sync>;
pub type Repaint = Arc<dyn Fn() + Send + Sync>;

pub struct Shared {
    pub disks: Vec<Disk>,
    /// Increases on every completed scan.
    pub version: u64,
    pub scanning: bool,
    pub last_scan: Option<Instant>,
    /// Unix time until which notifications are paused.
    pub paused_until: i64,
    /// Self-tests started from the app: (disk index, model, kind label).
    pub watch_tests: Vec<(u32, String, String)>,
}

pub enum Cmd {
    Refresh,
}

#[derive(Clone)]
pub struct Monitor {
    pub shared: Arc<Mutex<Shared>>,
    tx: Sender<Cmd>,
    status: Option<StatusSink>,
}

/// Apply per-drive overrides from settings to freshly scanned drives.
pub fn apply_settings(disks: &mut [Disk], s: &Settings) {
    for d in disks.iter_mut() {
        let o = s.override_for(&d.key());
        d.apply_overrides(o.temp_warn, o.temp_crit, o.sector_caution, o.ignore);
    }
}

/// Worst health among drives that aren't ignored, and the tray tooltip.
pub fn tray_summary(disks: &[Disk]) -> (Health, String) {
    let watched: Vec<&Disk> = disks.iter().filter(|d| !d.ignored).collect();
    let worst = watched
        .iter()
        .map(|d| d.health)
        .filter(|h| *h != Health::Unknown)
        .max()
        .unwrap_or(if watched.is_empty() {
            Health::Unknown
        } else {
            Health::Good
        });
    let attention = watched
        .iter()
        .filter(|d| matches!(d.health, Health::Caution | Health::Bad))
        .count();
    let tip = match attention {
        0 if watched.is_empty() => "Flash Health".to_string(),
        0 => "Flash Health – all drives Good".to_string(),
        1 => "Flash Health – 1 drive needs attention".to_string(),
        n => format!("Flash Health – {} drives need attention", n),
    };
    (worst, tip)
}

/// What the user has last been told about a drive. Kept on disk, so a drive that gets worse while
/// Flash Health is closed is still noticed at the next start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Told {
    pub health: Health,
    pub warnings: u64,
}

impl Told {
    pub fn of(d: &Disk) -> Told {
        Told { health: d.health, warnings: d.warning_count() }
    }
}

fn told_file(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("told.txt")
}

/// One drive per line: health, warning count, drive.
fn load_told(dir: &std::path::Path) -> HashMap<String, Told> {
    let text = std::fs::read_to_string(told_file(dir)).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut p = l.splitn(3, '\t');
            let health = history::health_from(p.next()?);
            let warnings = p.next()?.parse().ok()?;
            Some((p.next()?.to_string(), Told { health, warnings }))
        })
        .collect()
}

fn save_told(dir: &std::path::Path, told: &HashMap<String, Told>) {
    let mut lines: Vec<String> = told
        .iter()
        .filter(|(k, _)| !k.contains(['\n', '\r']))
        .map(|(k, t)| format!("{}\t{}\t{}\n", history::health_char(t.health), t.warnings, k))
        .collect();
    lines.sort();
    let _ = std::fs::create_dir_all(dir);
    let tmp = dir.join("told.tmp");
    if std::fs::write(&tmp, lines.concat()).is_ok() {
        let _ = std::fs::rename(&tmp, told_file(dir));
    }
}

/// What deserves a notification, given what the user was last told about this drive (None = never
/// seen before) and its temperature at the last scan. Returns (kind, title, body).
pub fn notifications_for(
    told: Option<Told>,
    last_temp: Option<i32>,
    d: &Disk,
    celsius: bool,
    temp_cooldown_over: bool,
) -> Vec<(NotifyKind, String, String)> {
    let mut out = Vec::new();
    if d.ignored {
        return out;
    }
    let name = &d.model;
    let before = told.unwrap_or(Told { health: Health::Good, warnings: 0 });
    if d.health > before.health && matches!(d.health, Health::Caution | Health::Bad) {
        let body = if d.health == Health::Bad {
            "Failure is likely. Back up your data now.".to_string()
        } else if d.warning_count() > before.warnings {
            if told.is_some() {
                format!(
                    "Warning sectors went up from {} to {}. Back up your data.",
                    before.warnings,
                    d.warning_count()
                )
            } else {
                format!("It has {} warning sectors. Back up your data.", d.warning_count())
            }
        } else if let Some(l) = d.life_percent.filter(|l| *l <= disk::LIFE_CAUTION) {
            format!("Only {}% life left. Plan to replace this drive.", l)
        } else {
            "S.M.A.R.T. reported a problem. Back up your data.".to_string()
        };
        out.push((
            NotifyKind::Health,
            format!("{} is {}{}", name, if told.is_some() { "now " } else { "" }, d.health.label()),
            body,
        ));
    } else if told.is_some() && d.warning_count() > before.warnings {
        out.push((
            NotifyKind::Count,
            format!("{}: warning count went up", name),
            format!(
                "Reallocated / pending sectors (or media errors) went from {} to {}.",
                before.warnings,
                d.warning_count()
            ),
        ));
    }
    if let Some(t) = d.temperature_c {
        let was_below = last_temp
            .map(|pt| pt < d.temp_warn_c)
            .unwrap_or(true);
        if t >= d.temp_warn_c && (was_below || temp_cooldown_over) {
            let level = if t >= d.temp_crit_c { "critical" } else { "warning" };
            out.push((
                NotifyKind::Temp,
                format!("{} is running hot", name),
                format!(
                    "{} – above the {} level of {}.",
                    disk::format_temp(t, celsius),
                    level,
                    disk::format_temp(
                        if t >= d.temp_crit_c {
                            d.temp_crit_c
                        } else {
                            d.temp_warn_c
                        },
                        celsius
                    )
                ),
            ));
        }
    }
    out
}

impl Monitor {
    pub fn start(
        settings: Arc<Mutex<Settings>>,
        demo: bool,
        repaint: Repaint,
        notifier: Option<Notifier>,
        status: Option<StatusSink>,
    ) -> Monitor {
        let shared = Arc::new(Mutex::new(Shared {
            disks: Vec::new(),
            version: 0,
            scanning: false,
            last_scan: None,
            paused_until: 0,
            watch_tests: Vec::new(),
        }));
        let (tx, rx) = channel::<Cmd>();
        let sh = shared.clone();
        let status_thread = status.clone();
        std::thread::spawn(move || {
            let told_dir = history::default_dir().and_then(|d| d.parent().map(|p| p.to_path_buf())).filter(|_| !demo);
            let mut told: HashMap<String, Told> = told_dir.as_deref().map(load_told).unwrap_or_default();
            let mut last_temp: HashMap<String, i32> = HashMap::new();
            let mut last_temp_note: HashMap<String, i64> = HashMap::new();
            let mut last_logged: HashMap<String, i64> = HashMap::new();
            let mut last_prune: i64 = 0;
            let mut first = true;
            loop {
                if !first {
                    let mins = settings.lock().map(|s| s.refresh_mins).unwrap_or(5);
                    let wait = if mins == 0 {
                        Duration::from_secs(3600)
                    } else {
                        Duration::from_secs(mins as u64 * 60)
                    };
                    match rx.recv_timeout(wait) {
                        Ok(Cmd::Refresh) => {}
                        Err(RecvTimeoutError::Timeout) => {
                            if mins == 0 {
                                continue; // manual refresh only
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    // Collapse several queued refreshes into one scan.
                    while rx.try_recv().is_ok() {}
                }
                first = false;
                if let Ok(mut s) = sh.lock() {
                    s.scanning = true;
                }
                repaint();

                let s = settings.lock().map(|s| s.clone()).unwrap_or_default();
                let mut disks = disk::scan(demo);
                apply_settings(&mut disks, &s);
                let now = history::now_unix();

                // History.
                if !demo {
                    if let Some(dir) = history::default_dir() {
                        for d in &disks {
                            if !d.smart_available {
                                continue;
                            }
                            let k = d.key();
                            if now - last_logged.get(&k).copied().unwrap_or(0) >= 55
                                && history::append(&dir, d, now).is_ok()
                            {
                                last_logged.insert(k, now);
                            }
                        }
                        if now - last_prune > 86_400 {
                            history::prune(&dir, s.history_days, now);
                            last_prune = now;
                        }
                    }
                }

                // Notifications.
                let paused = sh.lock().map(|x| x.paused_until > now).unwrap_or(false);
                let mut notes: Vec<(String, String)> = Vec::new();
                let before = told.clone();
                for d in &disks {
                    let k = d.key();
                    // While notifications are paused nothing counts as told, so whatever is still
                    // true when the pause ends is shown then. The demo's drives aren't real.
                    if !paused && !demo {
                        let cooldown_over = now - last_temp_note.get(&k).copied().unwrap_or(0) > 3600;
                        for (kind, title, body) in
                            notifications_for(told.get(&k).copied(), last_temp.get(&k).copied(), d, s.celsius, cooldown_over)
                        {
                            if kind == NotifyKind::Temp {
                                if !cooldown_over {
                                    continue;
                                }
                                last_temp_note.insert(k.clone(), now);
                            }
                            if s.wants(kind) {
                                notes.push((title, body));
                            }
                        }
                        // A scan that couldn't read the drive's health says nothing about it.
                        if !d.ignored && d.health != Health::Unknown {
                            told.insert(k.clone(), Told::of(d));
                        }
                    }
                    match d.temperature_c {
                        Some(t) if !paused => last_temp.insert(k, t),
                        _ => None,
                    };
                }
                if told != before {
                    if let Some(dir) = &told_dir {
                        save_told(dir, &told);
                    }
                }

                // Self-tests started from the app: tell the user when they finish.
                let watched: Vec<(u32, String, String)> = sh.lock().map(|x| x.watch_tests.clone()).unwrap_or_default();
                #[allow(unused_mut)]
                let mut still_running = Vec::new();
                for (index, model, kind) in watched {
                    #[cfg(windows)]
                    {
                        let st = disk::windows::self_test_status(index);
                        if st.running.is_some() || paused {
                            // (finished during a pause: said once the pause is over)
                            still_running.push((index, model, kind));
                        } else if s.wants(NotifyKind::Test) {
                            let result = st
                                .log
                                .first()
                                .map(|e| e.result.clone())
                                .unwrap_or_else(|| "Finished".into());
                            notes.push((format!("{}: {} self-test finished", model, kind.to_lowercase()), result));
                        }
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = (index, model, kind);
                    }
                }

                if !paused {
                    if let Some(n) = &notifier {
                        for (title, body) in notes {
                            n(title, body, s.notify_sound);
                        }
                    }
                }

                let (worst, tip) = tray_summary(&disks);
                if let Some(st) = &status_thread {
                    st(worst, tip, paused);
                }

                if let Ok(mut x) = sh.lock() {
                    x.disks = disks;
                    x.version += 1;
                    x.scanning = false;
                    x.last_scan = Some(Instant::now());
                    x.watch_tests = still_running;
                }
                repaint();
            }
        });
        Monitor { shared, tx, status }
    }

    pub fn refresh(&self) {
        let _ = self.tx.send(Cmd::Refresh);
    }

    /// Keep an eye on a self-test so the user is told when it finishes.
    pub fn watch_test(&self, index: u32, model: &str, kind: &str) {
        if let Ok(mut s) = self.shared.lock() {
            s.watch_tests.retain(|w| w.0 != index);
            s.watch_tests.push((index, model.to_string(), kind.to_string()));
        }
    }

    /// Pause notifications for an hour, or resume them.
    pub fn toggle_pause(&self) -> bool {
        let now = history::now_unix();
        let (paused, disks) = match self.shared.lock() {
            Ok(mut s) => {
                s.paused_until = if s.paused_until > now { 0 } else { now + 3600 };
                (s.paused_until > now, s.disks.clone())
            }
            Err(_) => return false,
        };
        if let Some(st) = &self.status {
            let (worst, tip) = tray_summary(&disks);
            st(worst, tip, paused);
        }
        if !paused {
            self.refresh(); // anything that came up during the pause is shown now
        }
        paused
    }

    pub fn is_paused(&self) -> bool {
        self.shared
            .lock()
            .map(|s| s.paused_until > history::now_unix())
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_and_temp_notes() {
        let disks = disk::demo::sample();
        let mut good = disks[2].clone(); // WD (Caution in demo)
        good.health = Health::Good;
        let caution = disks[2].clone();
        let kinds = |told, last_temp, d: &Disk, over| -> Vec<NotifyKind> {
            notifications_for(told, last_temp, d, true, over).into_iter().map(|n| n.0).collect()
        };
        assert!(kinds(Some(Told::of(&good)), None, &caution, false).contains(&NotifyKind::Health));
        // Said once, not at every scan or start
        assert!(!kinds(Some(Told::of(&caution)), None, &caution, false).contains(&NotifyKind::Health));
        // Already failing the first time it's seen
        assert!(kinds(None, None, &caution, false).contains(&NotifyKind::Health));
        assert!(!kinds(None, None, &good, false).contains(&NotifyKind::Health));
        // More bad sectors since the last time
        let mut told = Told::of(&caution);
        assert!(told.warnings > 0);
        told.warnings -= 1;
        assert!(kinds(Some(told), None, &caution, false).contains(&NotifyKind::Count));

        let mut hot = disks[0].clone();
        hot.temperature_c = Some(hot.temp_warn_c + 1);
        assert!(kinds(Some(Told::of(&hot)), disks[0].temperature_c, &hot, false).contains(&NotifyKind::Temp));

        let mut ign = caution.clone();
        ign.ignored = true;
        assert!(kinds(Some(Told::of(&good)), None, &ign, true).is_empty());

        let (worst, tip) = tray_summary(&disks);
        assert_eq!(worst, Health::Caution);
        assert!(tip.contains("1 drive"));
    }

    #[test]
    fn what_was_told_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("flash-health-told-{}", std::process::id()));
        let mut told = HashMap::new();
        told.insert("WD Red\tS/N 1".to_string(), Told { health: Health::Caution, warnings: 8 });
        told.insert("Samsung 990".to_string(), Told { health: Health::Good, warnings: 0 });
        save_told(&dir, &told);
        assert_eq!(load_told(&dir), told);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(load_told(&dir).is_empty());
    }
}
