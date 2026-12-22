//! CPU, graphics card, memory and network sensors for the System page.
//!
//! Everything is read natively:
//! * NVIDIA graphics cards through NVML (nvml.dll, part of the NVIDIA driver)
//! * CPU temperatures and power through the PawnIO driver and its signed
//!   IntelMSR / AMDFamily17 modules (the same ones LibreHardwareMonitor uses)
//! * CPU load and clock, network speed through Windows performance counters
//! * memory through GlobalMemoryStatusEx
//!
//! A background thread (`SensorHub`) reads them, keeps the last hour in
//! memory, logs one row a minute to %APPDATA%\FlashHealth\system\temps.csv for
//! the history chart, writes the optional CSV log, raises temperature
//! alerts and feeds the tray icon.

#[cfg(windows)]
pub mod win;

use crate::history::{self, Range};
use crate::monitor::{Monitor, Notifier};
use crate::settings::Settings;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One CPU core (Intel) or chiplet (AMD) temperature.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub label: String,
    pub temp: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CpuReading {
    pub name: String,
    /// Package (Intel) or Tctl/Tdie (AMD) temperature.
    pub temp: Option<f32>,
    /// Per-core (Intel) or per-chiplet (AMD) temperatures.
    pub parts: Vec<Part>,
    /// "CORE TEMPERATURES" or "CHIPLET (CCD) TEMPERATURES".
    pub parts_title: &'static str,
    pub load: Option<f32>,
    pub clock_mhz: Option<f32>,
    pub power_w: Option<f32>,
    pub voltage: Option<f32>,
    /// Why there is no temperature, when there isn't one.
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuReading {
    pub name: String,
    pub temp: Option<f32>,
    pub load: Option<f32>,
    pub mem_load: Option<f32>,
    pub video_load: Option<f32>,
    pub clock_mhz: Option<f32>,
    pub mem_clock_mhz: Option<f32>,
    pub power_w: Option<f32>,
    pub power_limit_w: Option<f32>,
    pub fan_pct: Option<f32>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub unix: i64,
    pub cpu: Option<CpuReading>,
    pub gpu: Option<GpuReading>,
    /// Why there is no graphics card reading, when there isn't one.
    pub gpu_note: Option<String>,
    pub mem_used: Option<u64>,
    pub mem_total: Option<u64>,
    pub net_down: Option<f64>,
    pub net_up: Option<f64>,
}

/// State of the PawnIO sensor driver.
#[derive(Clone, Debug, PartialEq)]
pub enum Driver {
    Unknown,
    Missing,
    Installed(String),
    /// Installed, but this processor isn't supported for temperatures.
    Unsupported(String),
}

/// One point of the system chart (average over its bucket).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SysPoint {
    pub t: i64,
    pub cpu: Option<f32>,
    pub gpu: Option<f32>,
}

/// What the UI reads each frame.
#[derive(Clone, Debug)]
pub struct SensorState {
    pub latest: Option<Snapshot>,
    /// The last hour of readings.
    pub live: VecDeque<SysPoint>,
    pub cpu_min: Option<f32>,
    pub cpu_max: Option<f32>,
    pub gpu_min: Option<f32>,
    pub gpu_max: Option<f32>,
    pub driver: Driver,
    /// Bumped whenever a new reading arrives.
    pub version: u64,
}

impl Default for SensorState {
    fn default() -> Self {
        SensorState {
            latest: None,
            live: VecDeque::new(),
            cpu_min: None,
            cpu_max: None,
            gpu_min: None,
            gpu_max: None,
            driver: Driver::Unknown,
            version: 0,
        }
    }
}

/// Shows a temperature on the tray icon: (value in the user's unit, level 0
/// normal / 1 warning / 2 critical), plus a line for the tooltip.
pub type TraySink = Arc<dyn Fn(Option<(i32, u8)>, String) + Send + Sync>;

#[derive(Clone)]
pub struct SensorHub {
    pub state: Arc<Mutex<SensorState>>,
    /// Until when to read at the chosen rate: the System page pings this
    /// every frame it is on screen, so a hidden window falls back to 5 s.
    fast: Arc<Mutex<Option<Instant>>>,
    reset: Arc<AtomicBool>,
    /// Set after the driver was installed, so the reader reopens it.
    reopen: Arc<AtomicBool>,
}

impl SensorHub {
    pub fn start(
        settings: Arc<Mutex<Settings>>,
        demo: bool,
        repaint: crate::monitor::Repaint,
        notifier: Option<Notifier>,
        tray: Option<TraySink>,
        monitor: Monitor,
    ) -> SensorHub {
        let hub = SensorHub {
            state: Arc::new(Mutex::new(SensorState::default())),
            fast: Arc::new(Mutex::new(None)),
            reset: Arc::new(AtomicBool::new(false)),
            reopen: Arc::new(AtomicBool::new(false)),
        };
        let h = hub.clone();
        std::thread::Builder::new()
            .name("sensors".into())
            .spawn(move || run(h, settings, demo, repaint, notifier, tray, monitor))
            .ok();
        hub
    }

    /// Called each frame the System page is visible.
    pub fn ping_fast(&self) {
        if let Ok(mut f) = self.fast.lock() {
            *f = Some(Instant::now() + Duration::from_secs(3));
        }
    }

    fn is_fast(&self) -> bool {
        self.fast.lock().map(|f| f.map(|t| Instant::now() < t).unwrap_or(false)).unwrap_or(false)
    }

    pub fn reset_min_max(&self) {
        self.reset.store(true, Ordering::Relaxed);
    }

    pub fn driver_installed(&self) {
        self.reopen.store(true, Ordering::Relaxed);
    }

    pub fn set_driver(&self, d: Driver) {
        if let Ok(mut s) = self.state.lock() {
            s.driver = d;
        }
    }
}

// ---------------------------------------------------------------------------
// Background thread
// ---------------------------------------------------------------------------

/// Running min / avg / max for the minute being logged.
#[derive(Default)]
struct Acc {
    n: u32,
    sum: f32,
    min: f32,
    max: f32,
}

impl Acc {
    fn add(&mut self, v: Option<f32>) {
        if let Some(v) = v {
            if self.n == 0 {
                self.min = v;
                self.max = v;
            } else {
                self.min = self.min.min(v);
                self.max = self.max.max(v);
            }
            self.n += 1;
            self.sum += v;
        }
    }
    fn fields(&self) -> String {
        if self.n == 0 {
            ",,".into()
        } else {
            format!("{:.1},{:.1},{:.1}", self.sum / self.n as f32, self.min, self.max)
        }
    }
}

fn level(t: Option<f32>, warn: i32, crit: i32) -> u8 {
    match t {
        Some(t) if t >= crit as f32 => 2,
        Some(t) if t >= warn as f32 => 1,
        _ => 0,
    }
}

fn to_unit(c: f32, celsius: bool) -> i32 {
    if celsius {
        c.round() as i32
    } else {
        (c * 9.0 / 5.0 + 32.0).round() as i32
    }
}

fn wants_any(s: &Settings) -> bool {
    s.sensors_page && (s.sensor_cpu || s.sensor_gpu)
}

#[allow(clippy::too_many_arguments)]
fn run(
    hub: SensorHub,
    settings: Arc<Mutex<Settings>>,
    demo: bool,
    repaint: crate::monitor::Repaint,
    notifier: Option<Notifier>,
    tray: Option<TraySink>,
    monitor: Monitor,
) {
    let mut reader: Option<Reader> = None;
    let mut minute = (Acc::default(), Acc::default());
    let mut minute_start = history::now_unix();
    let mut last_prune = 0i64;
    // Alert level already announced per chip, so each level is told once.
    let mut told = [0u8; 2];
    let mut last_tray: Option<(Option<(i32, u8)>, String)> = None;
    let offset = local_offset();

    loop {
        let s = settings.lock().map(|g| g.clone()).unwrap_or_default();
        if !wants_any(&s) {
            if reader.is_some() {
                reader = None;
                if let Ok(mut st) = hub.state.lock() {
                    st.latest = None;
                }
            }
            if let Some(t) = &tray {
                if last_tray.as_ref().map(|l| l.0.is_some() || !l.1.is_empty()).unwrap_or(true) {
                    t(None, String::new());
                    last_tray = Some((None, String::new()));
                }
            }
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        if hub.reopen.swap(false, Ordering::Relaxed) {
            reader = None;
        }
        let r = reader.get_or_insert_with(|| Reader::open(demo));
        hub.set_driver(r.driver());

        let started = Instant::now();
        let snap = r.read(&s);
        let now = snap.unix;

        // Live state for the UI.
        let cpu_t = snap.cpu.as_ref().and_then(|c| c.temp);
        let gpu_t = snap.gpu.as_ref().and_then(|g| g.temp);
        if let Ok(mut st) = hub.state.lock() {
            if hub.reset.swap(false, Ordering::Relaxed) {
                st.cpu_min = None;
                st.cpu_max = None;
                st.gpu_min = None;
                st.gpu_max = None;
            }
            let mm = |v: Option<f32>, lo: &mut Option<f32>, hi: &mut Option<f32>| {
                if let Some(v) = v {
                    *lo = Some(lo.map_or(v, |x| x.min(v)));
                    *hi = Some(hi.map_or(v, |x| x.max(v)));
                }
            };
            let (mut a, mut b, mut c, mut d) = (st.cpu_min, st.cpu_max, st.gpu_min, st.gpu_max);
            mm(cpu_t, &mut a, &mut b);
            mm(gpu_t, &mut c, &mut d);
            st.cpu_min = a;
            st.cpu_max = b;
            st.gpu_min = c;
            st.gpu_max = d;
            st.live.push_back(SysPoint { t: now, cpu: cpu_t, gpu: gpu_t });
            while st.live.front().map(|p| p.t < now - 3600).unwrap_or(false) {
                st.live.pop_front();
            }
            st.latest = Some(snap.clone());
            st.version += 1;
        }
        repaint();

        // History: one row a minute.
        minute.0.add(cpu_t);
        minute.1.add(gpu_t);
        if now - minute_start >= 60 && !demo {
            if minute.0.n > 0 || minute.1.n > 0 {
                append_history(minute_start, &minute.0, &minute.1);
            }
            minute = (Acc::default(), Acc::default());
            minute_start = now;
            if now - last_prune > 86_400 {
                prune_history(s.history_days, now);
                last_prune = now;
            }
        }

        // Optional CSV log.
        if s.sensor_log && !demo {
            write_log(&snap, now, offset);
        }

        // Alerts.
        let levels = [
            level(cpu_t, s.cpu_warn, s.cpu_crit),
            level(gpu_t, s.gpu_warn, s.gpu_crit),
        ];
        for (i, lv) in levels.iter().enumerate() {
            let enabled = if i == 0 { s.alert_cpu } else { s.alert_gpu };
            let temp = if i == 0 { cpu_t } else { gpu_t };
            let warn = if i == 0 { s.cpu_warn } else { s.gpu_warn };
            if *lv > told[i] {
                if enabled && s.notify && !monitor.is_paused() {
                    if let (Some(n), Some(t)) = (&notifier, temp) {
                        let (what, name) = if i == 0 {
                            ("Processor", snap.cpu.as_ref().map(|c| c.name.clone()).unwrap_or_default())
                        } else {
                            ("Graphics card", snap.gpu.as_ref().map(|g| g.name.clone()).unwrap_or_default())
                        };
                        let limit = if *lv == 2 {
                            if i == 0 { s.cpu_crit } else { s.gpu_crit }
                        } else {
                            warn
                        };
                        let title = if *lv == 2 {
                            format!("{} is critically hot", what)
                        } else {
                            format!("{} is running hot", what)
                        };
                        let body = format!(
                            "{} reached {} ({} at {}). Check the fans and airflow.",
                            name,
                            crate::disk::format_temp(t.round() as i32, s.celsius),
                            if *lv == 2 { "critical" } else { "warning" },
                            crate::disk::format_temp(limit, s.celsius)
                        );
                        n(title, body, s.notify_sound);
                    }
                }
                told[i] = *lv;
            } else if temp.map(|t| t < warn as f32 - 3.0).unwrap_or(true) {
                // Cooled down: allow the next alert.
                told[i] = 0;
            } else if *lv < told[i] && *lv >= 1 {
                told[i] = *lv;
            }
        }

        // Tray icon and tooltip.
        if let Some(t) = &tray {
            let value = match s.tray_shows {
                1 => cpu_t.map(|v| (to_unit(v, s.celsius), levels[0])),
                2 => gpu_t.map(|v| (to_unit(v, s.celsius), levels[1])),
                _ => None,
            };
            let unit = if s.celsius { "°C" } else { "°F" };
            let mut parts = Vec::new();
            if let Some(v) = cpu_t {
                parts.push(format!("CPU {}{}", to_unit(v, s.celsius), unit));
            }
            if let Some(v) = gpu_t {
                parts.push(format!("GPU {}{}", to_unit(v, s.celsius), unit));
            }
            let tip = parts.join(" · ");
            let cur = (value, tip);
            if last_tray.as_ref() != Some(&cur) {
                t(cur.0, cur.1.clone());
                last_tray = Some(cur);
            }
        }

        // Wait for the next reading: the chosen rate while the System page
        // is open, otherwise every 5 seconds.
        let every = if hub.is_fast() {
            Duration::from_secs(s.sensor_rate_s.clamp(1, 10) as u64)
        } else {
            Duration::from_secs(5)
        };
        let wait = every.saturating_sub(started.elapsed());
        let end = Instant::now() + wait;
        // Wake early when the page opens, so it fills in quickly.
        let was_fast = hub.is_fast();
        while Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
            if hub.is_fast() != was_fast || hub.reopen.load(Ordering::Relaxed) {
                break;
            }
        }
    }
}

fn local_offset() -> i64 {
    #[cfg(windows)]
    {
        crate::disk::windows::local_offset_secs()
    }
    #[cfg(not(windows))]
    {
        0
    }
}

// ---------------------------------------------------------------------------
// Reader: real (Windows) or sample data (demo / other platforms)
// ---------------------------------------------------------------------------

enum Reader {
    #[cfg(windows)]
    Real(Box<win::Reader>),
    Demo(u64),
}

impl Reader {
    fn open(demo: bool) -> Reader {
        #[cfg(windows)]
        {
            if !demo {
                return Reader::Real(Box::new(win::Reader::open()));
            }
        }
        let _ = demo;
        Reader::Demo(0)
    }

    fn driver(&self) -> Driver {
        match self {
            #[cfg(windows)]
            Reader::Real(r) => r.driver(),
            Reader::Demo(_) => Driver::Installed("2.0.1".into()),
        }
    }

    fn read(&mut self, s: &Settings) -> Snapshot {
        match self {
            #[cfg(windows)]
            Reader::Real(r) => r.read(s),
            Reader::Demo(n) => {
                *n += 1;
                demo_snapshot(*n, s)
            }
        }
    }
}

/// Sample readings for `--demo` and for building on other platforms.
pub fn demo_snapshot(n: u64, s: &Settings) -> Snapshot {
    let k = n as f32;
    let wave = |base: f32, amp: f32, ph: f32| base + (k * 0.37 + ph).sin() * amp + (k * 0.11).sin() * amp * 0.6;
    let cpu_t = wave(57.0, 4.0, 0.0);
    Snapshot {
        unix: history::now_unix(),
        cpu: s.sensor_cpu.then(|| CpuReading {
            name: "AMD Ryzen 7 7800X3D 8-Core Processor".into(),
            temp: Some(cpu_t),
            parts: vec![Part { label: "CCD 1".into(), temp: cpu_t - 2.0 }],
            parts_title: "CHIPLET (CCD) TEMPERATURES",
            load: Some(wave(23.0, 8.0, 1.0).max(1.0)),
            clock_mhz: Some(4850.0),
            power_w: Some(wave(62.0, 10.0, 2.0)),
            voltage: None,
            note: None,
        }),
        gpu: s.sensor_gpu.then(|| GpuReading {
            name: "NVIDIA GeForce RTX 4070".into(),
            temp: Some(wave(64.0, 3.0, 1.7)),
            load: Some(wave(41.0, 12.0, 0.5).clamp(0.0, 100.0)),
            mem_load: Some(22.0),
            video_load: Some(8.0),
            clock_mhz: Some(2610.0),
            mem_clock_mhz: Some(10501.0),
            power_w: Some(wave(118.0, 15.0, 0.3)),
            power_limit_w: Some(200.0),
            fan_pct: Some(38.0),
            vram_used: Some(5_100_000_000),
            vram_total: Some(12_878_610_432),
        }),
        gpu_note: None,
        mem_used: Some(14_200_000_000),
        mem_total: Some(34_359_738_368),
        net_down: Some(12.4e6),
        net_up: Some(0.8e6),
    }
}

// ---------------------------------------------------------------------------
// History file: %APPDATA%\FlashHealth\system\temps.csv
// ---------------------------------------------------------------------------

const HEADER: &str = "unix_time,cpu_avg,cpu_min,cpu_max,gpu_avg,gpu_min,gpu_max";

pub fn history_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(base).join("FlashHealth").join("system"))
}

fn history_file() -> Option<PathBuf> {
    history_dir().map(|d| d.join("temps.csv"))
}

fn append_history(t: i64, cpu: &Acc, gpu: &Acc) {
    use std::io::Write;
    let Some(path) = history_file() else { return };
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let new = !path.exists();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        if new {
            let _ = writeln!(f, "{}", HEADER);
        }
        let _ = writeln!(f, "{},{},{}", t, cpu.fields(), gpu.fields());
    }
}

/// (time, cpu avg, gpu avg) rows.
fn parse_row(line: &str) -> Option<SysPoint> {
    let mut it = line.split(',');
    let t = it.next()?.trim().parse::<i64>().ok()?;
    let f = |s: Option<&str>| s.and_then(|v| v.trim().parse::<f32>().ok());
    let cpu = f(it.next());
    let _ = (it.next(), it.next());
    let gpu = f(it.next());
    Some(SysPoint { t, cpu, gpu })
}

pub fn load_history() -> Vec<SysPoint> {
    let Some(path) = history_file() else { return Vec::new() };
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    text.lines().skip(1).filter_map(parse_row).collect()
}

fn prune_history(keep_days: u32, now: i64) {
    if keep_days == 0 {
        return;
    }
    let Some(path) = history_file() else { return };
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let cutoff = now - keep_days as i64 * 86_400;
    let lines: Vec<&str> = text.lines().skip(1).collect();
    let kept: Vec<&str> = lines
        .iter()
        .filter(|l| parse_row(l).map(|p| p.t >= cutoff).unwrap_or(false))
        .copied()
        .collect();
    if kept.len() < lines.len() {
        let mut out = format!("{}\n", HEADER);
        for l in kept {
            out.push_str(l);
            out.push('\n');
        }
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, out).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

pub fn clear_history() {
    if let Some(p) = history_file() {
        let _ = std::fs::remove_file(p);
    }
}

/// Points for the chart: the live buffer for 1 hour, otherwise the minute
/// log averaged into at most ~360 buckets.
pub fn series(range: Option<Range>, live: &VecDeque<SysPoint>, file: &[SysPoint], now: i64) -> Vec<SysPoint> {
    let Some(range) = range else {
        return live.iter().copied().collect();
    };
    let from = range.secs().map(|s| now - s).unwrap_or(i64::MIN);
    let rows: Vec<&SysPoint> = file.iter().filter(|p| p.t >= from).collect();
    if rows.is_empty() {
        return Vec::new();
    }
    let first = rows[0].t;
    let span = (now - first).max(60);
    let bucket = (span / 360).max(60);
    let mut out: Vec<SysPoint> = Vec::new();
    let mut cur: Option<(i64, Acc, Acc)> = None;
    for p in rows {
        let b = (p.t - first) / bucket;
        match &mut cur {
            Some((cb, a, g)) if *cb == b => {
                a.add(p.cpu);
                g.add(p.gpu);
            }
            _ => {
                if let Some((cb, a, g)) = cur.take() {
                    out.push(bucket_point(first + cb * bucket, &a, &g));
                }
                let mut a = Acc::default();
                let mut g = Acc::default();
                a.add(p.cpu);
                g.add(p.gpu);
                cur = Some((b, a, g));
            }
        }
    }
    if let Some((cb, a, g)) = cur {
        out.push(bucket_point(first + cb * bucket, &a, &g));
    }
    out
}

fn bucket_point(t: i64, a: &Acc, g: &Acc) -> SysPoint {
    let avg = |x: &Acc| (x.n > 0).then(|| x.sum / x.n as f32);
    SysPoint { t, cpu: avg(a), gpu: avg(g) }
}

// ---------------------------------------------------------------------------
// Optional CSV log: Documents\Flash Health\Sensor logs\sensors-YYYY-MM-DD.csv
// ---------------------------------------------------------------------------

pub fn log_dir() -> PathBuf {
    #[cfg(windows)]
    let docs = crate::disk::windows::documents_dir();
    #[cfg(not(windows))]
    let docs = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    docs.join("Flash Health").join("Sensor logs")
}

fn write_log(s: &Snapshot, now: i64, offset: i64) {
    use std::io::Write;
    let dir = log_dir();
    let _ = std::fs::create_dir_all(&dir);
    let (y, m, d) = history::civil_from_days(history::local_day(now, offset));
    let path = dir.join(format!("sensors-{:04}-{:02}-{:02}.csv", y, m, d));
    let new = !path.exists();
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    if new {
        let _ = writeln!(
            f,
            "Time,CPU temp (C),CPU load (%),CPU clock (MHz),CPU power (W),GPU temp (C),GPU load (%),GPU clock (MHz),GPU power (W),GPU fan (%),GPU memory used (MB),Memory used (MB),Download (KB/s),Upload (KB/s)"
        );
    }
    let o = |v: Option<f32>, p: usize| v.map(|x| format!("{:.*}", p, x)).unwrap_or_default();
    let secs = (now + offset).rem_euclid(86_400);
    let time = format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60);
    let c = s.cpu.clone().unwrap_or_default();
    let g = s.gpu.clone().unwrap_or_default();
    let mb = |v: Option<u64>| v.map(|x| (x / 1_048_576).to_string()).unwrap_or_default();
    let kb = |v: Option<f64>| v.map(|x| format!("{:.0}", x / 1024.0)).unwrap_or_default();
    let _ = writeln!(
        f,
        "{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
        time,
        o(c.temp, 1),
        o(c.load, 0),
        o(c.clock_mhz, 0),
        o(c.power_w, 1),
        o(g.temp, 1),
        o(g.load, 0),
        o(g.clock_mhz, 0),
        o(g.power_w, 1),
        o(g.fan_pct, 0),
        mb(g.vram_used),
        mb(s.mem_used),
        kb(s.net_down),
        kb(s.net_up)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        assert_eq!(level(Some(50.0), 85, 95), 0);
        assert_eq!(level(Some(85.0), 85, 95), 1);
        assert_eq!(level(Some(99.0), 85, 95), 2);
        assert_eq!(level(None, 85, 95), 0);
    }

    #[test]
    fn units() {
        assert_eq!(to_unit(50.0, true), 50);
        assert_eq!(to_unit(50.0, false), 122);
    }

    #[test]
    fn history_rows_and_buckets() {
        let p = parse_row("1000,55.0,50.0,60.0,,,").unwrap();
        assert_eq!(p.cpu, Some(55.0));
        assert_eq!(p.gpu, None);
        let file: Vec<SysPoint> = (0..1000)
            .map(|i| SysPoint { t: i * 60, cpu: Some(50.0), gpu: Some(60.0) })
            .collect();
        let pts = series(Some(Range::All), &VecDeque::new(), &file, 1000 * 60);
        assert!(pts.len() <= 400 && pts.len() > 100);
        assert_eq!(pts[0].cpu, Some(50.0));
        let live: VecDeque<SysPoint> = file.iter().take(3).copied().collect();
        assert_eq!(series(None, &live, &file, 0).len(), 3);
    }
}
