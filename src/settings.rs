//! Settings in %APPDATA%\FlashHealth\settings.ini (simple key=value lines).

use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

/// Per-drive thresholds chosen by the user. `None` = use the default.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DriveOverride {
    pub temp_warn: Option<i32>,
    pub temp_crit: Option<i32>,
    pub sector_caution: Option<u64>,
    pub ignore: bool,
}

impl DriveOverride {
    pub fn is_default(&self) -> bool {
        *self == DriveOverride::default()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub theme: ThemeMode,
    pub celsius: bool,
    /// Check interval in minutes (0 = manual only). Also the history interval.
    pub refresh_mins: u32,
    pub show_serial: bool,
    /// Interface size: 0.8 – 1.6 (1.0 = 100%).
    pub ui_scale: f32,

    pub start_with_windows: bool,
    pub tray: bool,
    pub close_to_tray: bool,
    pub start_minimized: bool,

    pub notify: bool,
    pub notify_health: bool,
    pub notify_temp: bool,
    pub notify_count: bool,
    pub notify_test: bool,
    pub notify_sound: bool,

    /// Keep history for this many days (0 = forever).
    pub history_days: u32,

    /// Look for a newer release on GitHub when the app starts.
    pub check_updates: bool,

    /// System page: CPU / graphics card / memory / network sensors.
    pub sensors_page: bool,
    /// Small CPU / GPU cards at the top of the Overview.
    pub overview_system: bool,
    pub sensor_cpu: bool,
    pub sensor_gpu: bool,
    /// Seconds between readings while the System page is open.
    pub sensor_rate_s: u32,
    pub cpu_warn: i32,
    pub cpu_crit: i32,
    pub gpu_warn: i32,
    pub gpu_crit: i32,
    /// Tray icon shows: 0 = worst drive, 1 = CPU temperature, 2 = GPU temperature.
    pub tray_shows: u8,
    pub alert_cpu: bool,
    pub alert_gpu: bool,
    /// Write every reading to Documents\Flash Health\Sensor logs.
    pub sensor_log: bool,

    /// Keyed by `Disk::key()`.
    pub overrides: BTreeMap<String, DriveOverride>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: ThemeMode::System,
            celsius: true,
            refresh_mins: 5,
            show_serial: false,
            ui_scale: 1.0,
            start_with_windows: false,
            tray: true,
            close_to_tray: true,
            start_minimized: false,
            notify: true,
            notify_health: true,
            notify_temp: true,
            notify_count: true,
            notify_test: true,
            notify_sound: false,
            history_days: 365,
            check_updates: true,
            sensors_page: true,
            overview_system: true,
            sensor_cpu: true,
            sensor_gpu: true,
            sensor_rate_s: 2,
            cpu_warn: 85,
            cpu_crit: 95,
            gpu_warn: 83,
            gpu_crit: 90,
            tray_shows: 0,
            alert_cpu: true,
            alert_gpu: true,
            sensor_log: false,
            overrides: BTreeMap::new(),
        }
    }
}

fn dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(base).join("FlashHealth"))
}

fn b(v: bool) -> u8 {
    v as u8
}

impl Settings {
    pub fn load() -> Self {
        let mut s = Settings::default();
        let Some(d) = dir() else { return s };
        let Ok(text) = std::fs::read_to_string(d.join("settings.ini")) else {
            return s;
        };
        s.parse(&text);
        s
    }

    pub fn parse(&mut self, text: &str) {
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            let on = v == "1";
            match k.trim() {
                "theme" => {
                    self.theme = match v {
                        "light" => ThemeMode::Light,
                        "dark" => ThemeMode::Dark,
                        _ => ThemeMode::System,
                    }
                }
                "celsius" => self.celsius = v != "0",
                "refresh_mins" => self.refresh_mins = v.parse().unwrap_or(5),
                "show_serial" => self.show_serial = on,
                "ui_scale" => self.ui_scale = v.parse::<f32>().unwrap_or(1.0).clamp(0.8, 1.6),
                "start_with_windows" => self.start_with_windows = on,
                "tray" => self.tray = on,
                "close_to_tray" => self.close_to_tray = on,
                "start_minimized" => self.start_minimized = on,
                "notify" => self.notify = on,
                "notify_health" => self.notify_health = on,
                "notify_temp" => self.notify_temp = on,
                "notify_count" => self.notify_count = on,
                "notify_test" => self.notify_test = on,
                "notify_sound" => self.notify_sound = on,
                "history_days" => self.history_days = v.parse().unwrap_or(365),
                "check_updates" => self.check_updates = on,
                "sensors_page" => self.sensors_page = on,
                "overview_system" => self.overview_system = on,
                "sensor_cpu" => self.sensor_cpu = on,
                "sensor_gpu" => self.sensor_gpu = on,
                "sensor_rate_s" => self.sensor_rate_s = v.parse::<u32>().unwrap_or(2).clamp(1, 10),
                "cpu_warn" => self.cpu_warn = v.parse::<i32>().unwrap_or(85).clamp(40, 115),
                "cpu_crit" => self.cpu_crit = v.parse::<i32>().unwrap_or(95).clamp(40, 120),
                "gpu_warn" => self.gpu_warn = v.parse::<i32>().unwrap_or(83).clamp(40, 115),
                "gpu_crit" => self.gpu_crit = v.parse::<i32>().unwrap_or(90).clamp(40, 120),
                "tray_shows" => self.tray_shows = v.parse::<u8>().unwrap_or(0).min(2),
                "alert_cpu" => self.alert_cpu = on,
                "alert_gpu" => self.alert_gpu = on,
                "sensor_log" => self.sensor_log = on,
                "drive" => {
                    // drive=<key>\t<warn>\t<crit>\t<sectors>\t<ignore>
                    let p: Vec<&str> = v.split('\t').collect();
                    if p.len() >= 5 {
                        self.overrides.insert(
                            p[0].to_string(),
                            DriveOverride {
                                temp_warn: p[1].parse().ok(),
                                temp_crit: p[2].parse().ok(),
                                sector_caution: p[3].parse().ok(),
                                ignore: p[4] == "1",
                            },
                        );
                    }
                }
                _ => {}
            }
        }
    }

    pub fn to_text(&self) -> String {
        let theme = match self.theme {
            ThemeMode::System => "system",
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        };
        let mut t = format!(
            "theme={}\ncelsius={}\nrefresh_mins={}\nshow_serial={}\nui_scale={:.2}\n\
             start_with_windows={}\ntray={}\nclose_to_tray={}\nstart_minimized={}\n\
             notify={}\nnotify_health={}\nnotify_temp={}\nnotify_count={}\nnotify_test={}\nnotify_sound={}\n\
             history_days={}\ncheck_updates={}\n",
            theme,
            b(self.celsius),
            self.refresh_mins,
            b(self.show_serial),
            self.ui_scale,
            b(self.start_with_windows),
            b(self.tray),
            b(self.close_to_tray),
            b(self.start_minimized),
            b(self.notify),
            b(self.notify_health),
            b(self.notify_temp),
            b(self.notify_count),
            b(self.notify_test),
            b(self.notify_sound),
            self.history_days,
            b(self.check_updates)
        );
        t.push_str(&format!(
            "sensors_page={}\noverview_system={}\nsensor_cpu={}\nsensor_gpu={}\nsensor_rate_s={}\ncpu_warn={}\ncpu_crit={}\ngpu_warn={}\ngpu_crit={}\ntray_shows={}\nalert_cpu={}\nalert_gpu={}\nsensor_log={}\n",
            b(self.sensors_page),
            b(self.overview_system),
            b(self.sensor_cpu),
            b(self.sensor_gpu),
            self.sensor_rate_s,
            self.cpu_warn,
            self.cpu_crit,
            self.gpu_warn,
            self.gpu_crit,
            self.tray_shows,
            b(self.alert_cpu),
            b(self.alert_gpu),
            b(self.sensor_log)
        ));
        let o = |v: Option<String>| v.unwrap_or_default();
        for (k, d) in &self.overrides {
            if d.is_default() {
                continue;
            }
            t.push_str(&format!(
                "drive={}\t{}\t{}\t{}\t{}\n",
                k.replace(['\t', '\n'], " "),
                o(d.temp_warn.map(|x| x.to_string())),
                o(d.temp_crit.map(|x| x.to_string())),
                o(d.sector_caution.map(|x| x.to_string())),
                b(d.ignore)
            ));
        }
        t
    }

    pub fn save(&self) {
        let Some(d) = dir() else { return };
        let _ = std::fs::create_dir_all(&d);
        // Write then rename so a crash never leaves a half-written file.
        let tmp = d.join("settings.ini.tmp");
        if std::fs::write(&tmp, self.to_text()).is_ok() {
            let _ = std::fs::rename(&tmp, d.join("settings.ini"));
        }
    }

    pub fn override_for(&self, key: &str) -> DriveOverride {
        self.overrides.get(key).cloned().unwrap_or_default()
    }

    /// Whether notifications of a given kind should be shown.
    pub fn wants(&self, kind: NotifyKind) -> bool {
        self.notify
            && match kind {
                NotifyKind::Health => self.notify_health,
                NotifyKind::Temp => self.notify_temp,
                NotifyKind::Count => self.notify_count,
                NotifyKind::Test => self.notify_test,
            }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NotifyKind {
    Health,
    Temp,
    Count,
    Test,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut s = Settings::default();
        s.theme = ThemeMode::Dark;
        s.ui_scale = 1.25;
        s.notify_sound = true;
        s.history_days = 30;
        s.check_updates = false;
        s.tray_shows = 2;
        s.gpu_warn = 80;
        s.sensor_log = true;
        s.overview_system = false;
        s.overrides.insert(
            "WDC WD40|WD-123".into(),
            DriveOverride {
                temp_warn: Some(48),
                temp_crit: None,
                sector_caution: Some(5),
                ignore: true,
            },
        );
        let mut t = Settings::default();
        t.parse(&s.to_text());
        assert_eq!(t.theme, ThemeMode::Dark);
        assert!((t.ui_scale - 1.25).abs() < 0.001);
        assert!(t.notify_sound);
        assert_eq!(t.history_days, 30);
        assert!(!t.check_updates);
        assert_eq!(t.tray_shows, 2);
        assert_eq!(t.gpu_warn, 80);
        assert!(t.sensor_log && t.sensors_page);
        assert!(!t.overview_system);
        assert_eq!(t.override_for("WDC WD40|WD-123").temp_warn, Some(48));
        assert_eq!(t.override_for("WDC WD40|WD-123").sector_caution, Some(5));
        assert!(t.override_for("WDC WD40|WD-123").ignore);
    }
}
