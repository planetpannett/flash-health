//! Flash Health user interface.
//!
//! Rendering functions take `&self` and push `Action`s; the actions are
//! applied after the frame. This keeps borrowing simple and all state changes
//! in one place (`apply`).

use crate::disk::selftest::{self, Outcome, TestKind};
use crate::disk::{self, Disk, Health, Protocol};
use crate::export::{self, Format};
use crate::history::{self, Range, Record};
use crate::monitor::Monitor;
use crate::settings::{Settings, ThemeMode};
use crate::theme::{self, Palette};
use crate::update::{self, Release};

mod system;
use eframe::egui::{
    self, Align, Align2, Color32, Layout, Pos2, Rect, Response, RichText, Rounding, Sense, Shape, Stroke, Ui,
};
use std::collections::HashMap;
use std::f32::consts::PI;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Total length of the warning highlight: three pulses.
const FLASH_SECS: f64 = 1.8;
const SESSION_TEMPS: usize = 60;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum View {
    Overview,
    Drive,
    Settings,
    System,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DriveTab {
    Overview,
    History,
    SelfTest,
}

/// Everything the user can do in a frame.
enum Action {
    OpenOverview,
    OpenSettings,
    SelectDrive(usize),
    ShowIssues(usize),
    Tab(DriveTab),
    Refresh,
    Export(Format),
    CopyReport,
    ExportScopeAll(bool),
    ToggleUnit,
    ShowAbout(bool),
    Range(Range),
    StartTest(TestKind),
    AbortTest,
    ToggleSerial,
    ScrolledToSmart,
    RevealFile(PathBuf),
    ClearHistory,
    OpenHistoryFolder,
    CloseWindow,
    PickThresholdDrive(usize),
    CheckUpdates,
    ShowUpdate(bool),
    InstallUpdate,
    OpenUrl(String),
    OpenSystem,
    SysRange(Option<Range>),
    ResetMinMax,
    InstallDriver,
    OpenSensorLogs,
}

/// Result messages from background jobs.
enum JobResult {
    SelfTest(u32, selftest::Status),
    TestStarted(u32, TestKind, Result<(), String>),
    TestAborted(u32, Result<(), String>),
    Autostart(Result<(), String>, bool),
    AutostartState(bool),
    /// Result of an update check; the bool is true when the user asked for it.
    Update(Result<Option<Release>, String>, bool),
    UpdateInstall(Result<(), String>),
    Driver(Result<(), String>),
}

/// Where the update check has got to.
#[derive(Clone, PartialEq)]
enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading(Release),
    Failed(String),
}

/// What happened when a drive card in the sidebar was clicked.
enum CardClick {
    None,
    Select,
    ShowIssues,
}

pub struct App {
    shared_settings: Arc<Mutex<Settings>>,
    s: Settings,
    monitor: Monitor,
    sensors: crate::sensors::SensorHub,
    sys_range: Option<Range>,
    sys_file: Option<(Instant, Vec<crate::sensors::SysPoint>)>,
    driver_busy: bool,
    #[cfg(windows)]
    tray: Option<crate::tray::TrayHandle>,

    disks: Vec<Disk>,
    seen_version: u64,
    scanning: bool,
    last_scan: Option<Instant>,

    view: View,
    tab: DriveTab,
    selected: usize,
    range: Range,
    export_all: bool,

    session_temps: HashMap<String, Vec<i32>>,
    history_cache: HashMap<String, (u64, Vec<Record>)>,

    selftests: HashMap<u32, (Instant, selftest::Status)>,
    selftest_pending: Option<u32>,
    test_busy: bool,
    jobs_tx: std::sync::mpsc::Sender<JobResult>,
    jobs_rx: Receiver<JobResult>,

    autostart_actual: Option<bool>,
    autostart_busy: bool,
    clear_confirm: Option<Instant>,
    threshold_drive: usize,

    pending_png: Option<PathBuf>,
    logo: egui::TextureHandle,
    applied_dark: Option<bool>,
    system_dark: bool,
    system_checked: Option<Instant>,
    titlebar_done: Option<bool>,
    applied_scale: f32,
    show_about: bool,
    update: UpdateState,
    show_update: bool,
    toast: Option<(String, Instant, Option<PathBuf>)>,
    demo: bool,
    admin: bool,
    flash_start: Option<f64>,
    scroll_to_smart: bool,
    now: f64,
    offset: i64,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, _start_hidden: bool) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        let demo = std::env::args().any(|a| a.eq_ignore_ascii_case("--demo") || a.eq_ignore_ascii_case("/demo"))
            || std::env::var_os("FLASH_HEALTH_DEMO").is_some();
        #[cfg(windows)]
        let admin = disk::windows::is_admin();
        #[cfg(not(windows))]
        let admin = true;
        #[cfg(windows)]
        let offset = disk::windows::local_offset_secs();
        #[cfg(not(windows))]
        let offset = 0;

        let logo_rgba = include_bytes!("../assets/logo_128.rgba");
        let logo = cc.egui_ctx.load_texture(
            "logo",
            egui::ColorImage::from_rgba_unmultiplied([128, 128], logo_rgba),
            egui::TextureOptions::LINEAR,
        );

        let s = Settings::load();
        let shared_settings = Arc::new(Mutex::new(s.clone()));
        let ctx = cc.egui_ctx.clone();
        let repaint: crate::monitor::Repaint = Arc::new(move || ctx.request_repaint());
        let ctx_s = cc.egui_ctx.clone();
        let repaint_sensors: crate::monitor::Repaint = Arc::new(move || ctx_s.request_repaint());

        // Tray + notifications (Windows). The tray needs the monitor for its
        // menu, and the monitor needs the tray to notify: break the cycle with
        // a OnceLock.
        #[cfg(windows)]
        let (monitor, tray, sensors) = {
            use crate::tray::{TrayCmd, TrayEvent};
            let slot: Arc<std::sync::OnceLock<Monitor>> = Arc::new(std::sync::OnceLock::new());
            let slot2 = slot.clone();
            let ctx2 = cc.egui_ctx.clone();
            let on_event: Arc<dyn Fn(TrayEvent) + Send + Sync> = Arc::new(move |e: TrayEvent| match e {
                TrayEvent::Open => {
                    disk::windows::show_app_window(true);
                    ctx2.request_repaint();
                }
                TrayEvent::Refresh => {
                    if let Some(m) = slot2.get() {
                        m.refresh();
                    }
                }
                TrayEvent::TogglePause => {
                    if let Some(m) = slot2.get() {
                        m.toggle_pause();
                    }
                }
                TrayEvent::Exit => std::process::exit(0),
            });
            let tray = crate::tray::start(on_event);
            let notifier: Option<crate::monitor::Notifier> = tray.clone().map(|t| {
                let f: crate::monitor::Notifier = Arc::new(move |title: String, body: String, sound: bool| {
                    t.send(TrayCmd::Notify { title, body, sound })
                });
                f
            });
            let status: Option<crate::monitor::StatusSink> = tray.clone().map(|t| {
                let f: crate::monitor::StatusSink = Arc::new(move |health: Health, tip: String, paused: bool| {
                    t.send(TrayCmd::SetStatus { health, tip, paused })
                });
                f
            });
            if let Some(t) = &tray {
                t.send(TrayCmd::SetVisible(s.tray || s.notify));
            }
            let tray_sink: Option<crate::sensors::TraySink> = tray.clone().map(|t| {
                let f: crate::sensors::TraySink = Arc::new(move |value: Option<(i32, u8)>, tip: String| {
                    t.send(TrayCmd::SetSensor { value, tip })
                });
                f
            });
            let monitor = Monitor::start(shared_settings.clone(), demo, repaint, notifier.clone(), status);
            let _ = slot.set(monitor.clone());
            let sensors = crate::sensors::SensorHub::start(
                shared_settings.clone(),
                demo,
                repaint_sensors,
                notifier,
                tray_sink,
                monitor.clone(),
            );
            (monitor, tray, sensors)
        };
        #[cfg(not(windows))]
        let monitor = Monitor::start(shared_settings.clone(), demo, repaint, None, None);
        #[cfg(not(windows))]
        let sensors =
            crate::sensors::SensorHub::start(shared_settings.clone(), demo, repaint_sensors, None, None, monitor.clone());

        let (jobs_tx, jobs_rx) = channel();

        // Check whether the start-with-Windows task really exists.
        #[cfg(windows)]
        if !demo {
            let tx = jobs_tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(JobResult::AutostartState(disk::windows::autostart_enabled()));
            });
        }

        // Look for a newer release on GitHub (Settings > Check for updates).
        let check_now = s.check_updates && !demo;
        if check_now {
            let tx = jobs_tx.clone();
            let ctx = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(JobResult::Update(update::check(), false));
                ctx.request_repaint();
            });
        }

        cc.egui_ctx.set_zoom_factor(s.ui_scale);
        let applied_scale = s.ui_scale;

        App {
            shared_settings,
            s,
            monitor,
            sensors,
            sys_range: None,
            sys_file: None,
            driver_busy: false,
            #[cfg(windows)]
            tray,
            disks: Vec::new(),
            seen_version: 0,
            scanning: true,
            last_scan: None,
            view: View::Drive,
            tab: DriveTab::Overview,
            selected: 0,
            range: Range::Month,
            export_all: false,
            session_temps: HashMap::new(),
            history_cache: HashMap::new(),
            selftests: HashMap::new(),
            selftest_pending: None,
            test_busy: false,
            jobs_tx,
            jobs_rx,
            autostart_actual: None,
            autostart_busy: false,
            clear_confirm: None,
            threshold_drive: 0,
            pending_png: None,
            logo,
            applied_dark: None,
            system_dark: true,
            system_checked: None,
            titlebar_done: None,
            applied_scale,
            show_about: false,
            update: if check_now { UpdateState::Checking } else { UpdateState::Idle },
            show_update: false,
            toast: None,
            demo,
            admin,
            flash_start: None,
            scroll_to_smart: false,
            now: 0.0,
            offset,
        }
    }

    // --- state helpers -------------------------------------------------------

    fn selected_disk(&self) -> Option<&Disk> {
        self.disks.get(self.selected)
    }

    fn toast(&mut self, msg: &str, file: Option<PathBuf>) {
        self.toast = Some((msg.to_string(), Instant::now(), file));
    }

    /// 0..1 strength of the yellow highlight right now (three pulses).
    fn flash_strength(&self) -> f32 {
        match self.flash_start {
            Some(t0) => {
                let t = self.now - t0;
                if !(0.0..FLASH_SECS).contains(&t) {
                    return 0.0;
                }
                let phase = (t / (FLASH_SECS / 3.0)).fract() as f32;
                (phase * PI).sin()
            }
            None => 0.0,
        }
    }

    fn effective_dark(&mut self) -> bool {
        match self.s.theme {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => {
                let stale = self
                    .system_checked
                    .map(|t| t.elapsed() > Duration::from_secs(2))
                    .unwrap_or(true);
                if stale {
                    #[cfg(windows)]
                    {
                        self.system_dark = disk::windows::system_prefers_dark().unwrap_or(true);
                    }
                    self.system_checked = Some(Instant::now());
                }
                self.system_dark
            }
        }
    }

    /// Pull the latest scan from the background monitor.
    fn sync_from_monitor(&mut self) {
        let mut fresh: Option<(Vec<Disk>, u64, Option<Instant>)> = None;
        if let Ok(sh) = self.monitor.shared.lock() {
            self.scanning = sh.scanning;
            if sh.version != self.seen_version {
                fresh = Some((sh.disks.clone(), sh.version, sh.last_scan));
            }
        }
        let Some((disks, version, last)) = fresh else { return };
        for d in &disks {
            if let Some(t) = d.temperature_c {
                let h = self.session_temps.entry(d.key()).or_default();
                h.push(t);
                if h.len() > SESSION_TEMPS {
                    h.remove(0);
                }
            }
        }
        let prev = self.selected_disk().map(|d| d.key());
        self.disks = disks;
        self.seen_version = version;
        self.last_scan = last;
        self.selected = prev
            .and_then(|k| self.disks.iter().position(|d| d.key() == k))
            .unwrap_or(self.selected)
            .min(self.disks.len().saturating_sub(1));
        self.threshold_drive = self.threshold_drive.min(self.disks.len().saturating_sub(1));
    }

    /// History rows for a drive (cached per scan).
    fn history_for(&mut self, d: &Disk) -> Vec<Record> {
        let key = d.key();
        if let Some((v, recs)) = self.history_cache.get(&key) {
            if *v == self.seen_version {
                return recs.clone();
            }
        }
        let recs = if self.demo {
            history::demo_records(d, history::now_unix())
        } else {
            history::default_dir()
                .map(|dir| history::load(&dir, &key))
                .unwrap_or_default()
        };
        self.history_cache.insert(key, (self.seen_version, recs.clone()));
        recs
    }

    /// Temperatures for the small graph on the Overview tab.
    fn spark_temps(&mut self, d: &Disk) -> Vec<i32> {
        let mut v: Vec<i32> = self
            .history_for(d)
            .iter()
            .rev()
            .filter_map(|r| r.temp)
            .take(48)
            .collect();
        v.reverse();
        if v.len() < 2 {
            v = self.session_temps.get(&d.key()).cloned().unwrap_or_default();
        }
        v
    }

    /// Fetch self-test status in the background (throttled).
    fn poll_selftest(&mut self, index: u32, force: bool) {
        if self.selftest_pending.is_some() {
            return;
        }
        let running = self
            .selftests
            .get(&index)
            .map(|(_, s)| s.running.is_some())
            .unwrap_or(false);
        let max_age = if running {
            Duration::from_secs(5)
        } else {
            Duration::from_secs(30)
        };
        let fresh = self
            .selftests
            .get(&index)
            .map(|(t, _)| t.elapsed() < max_age)
            .unwrap_or(false);
        if fresh && !force {
            return;
        }
        if self.demo {
            self.selftests.insert(index, (Instant::now(), selftest::demo(index)));
            return;
        }
        #[cfg(windows)]
        {
            self.selftest_pending = Some(index);
            let tx = self.jobs_tx.clone();
            std::thread::spawn(move || {
                let st = disk::windows::self_test_status(index);
                let _ = tx.send(JobResult::SelfTest(index, st));
            });
        }
        #[cfg(not(windows))]
        {
            self.selftests.insert(index, (Instant::now(), selftest::demo(index)));
        }
    }

    fn handle_jobs(&mut self, ctx: &egui::Context) {
        while let Ok(job) = self.jobs_rx.try_recv() {
            match job {
                JobResult::SelfTest(i, st) => {
                    self.selftests.insert(i, (Instant::now(), st));
                    self.selftest_pending = None;
                }
                JobResult::TestStarted(i, kind, r) => {
                    self.test_busy = false;
                    match r {
                        Ok(()) => {
                            let model = self
                                .disks
                                .iter()
                                .find(|d| d.index == i)
                                .map(|d| d.model.clone())
                                .unwrap_or_default();
                            self.monitor.watch_test(i, &model, kind.label());
                            self.toast(&format!("{} self-test started", kind.label()), None);
                            self.poll_selftest(i, true);
                        }
                        Err(e) => self.toast(&e, None),
                    }
                }
                JobResult::TestAborted(i, r) => {
                    self.test_busy = false;
                    match r {
                        Ok(()) => self.toast("Self-test cancelled", None),
                        Err(e) => self.toast(&e, None),
                    }
                    self.poll_selftest(i, true);
                }
                JobResult::Autostart(r, enabled) => {
                    self.autostart_busy = false;
                    match r {
                        Ok(()) => self.autostart_actual = Some(enabled),
                        Err(e) => {
                            self.toast(&e, None);
                            self.s.start_with_windows = !enabled;
                            self.commit_settings();
                        }
                    }
                }
                JobResult::AutostartState(on) => self.autostart_actual = Some(on),
                JobResult::Update(r, manual) => {
                    self.update = match r {
                        Ok(Some(rel)) => {
                            if manual {
                                self.show_update = true;
                            }
                            UpdateState::Available(rel)
                        }
                        Ok(None) => {
                            if manual {
                                self.toast("Flash Health is up to date", None);
                            }
                            UpdateState::UpToDate
                        }
                        Err(e) => {
                            if manual {
                                self.toast(&e, None);
                            }
                            UpdateState::Failed(e)
                        }
                    };
                }
                JobResult::Driver(r) => {
                    self.driver_busy = false;
                    match r {
                        Ok(()) => {
                            self.sensors.driver_installed();
                            self.toast("Sensor driver installed", None);
                        }
                        Err(e) => self.toast(&e, None),
                    }
                }
                JobResult::UpdateInstall(r) => match r {
                    // The setup is running and will replace the files: quit now
                    // (not to the tray) so nothing is locked.
                    Ok(()) => std::process::exit(0),
                    Err(e) => {
                        self.toast(&e, None);
                        if let UpdateState::Downloading(rel) = &self.update {
                            self.update = UpdateState::Available(rel.clone());
                        }
                    }
                },
            }
            ctx.request_repaint();
        }
    }

    /// Save settings and share them with the monitor thread.
    fn commit_settings(&mut self) {
        self.s.save();
        if let Ok(mut g) = self.shared_settings.lock() {
            *g = self.s.clone();
        }
    }

    /// React to a settings change made in the UI.
    fn settings_changed(&mut self, old: &Settings, ctx: &egui::Context) {
        let new = self.s.clone();
        self.commit_settings();
        #[cfg(windows)]
        {
            if old.tray != new.tray || old.notify != new.notify {
                if let Some(t) = &self.tray {
                    t.send(crate::tray::TrayCmd::SetVisible(new.tray || new.notify));
                }
            }
            if (old.start_with_windows != new.start_with_windows || old.start_minimized != new.start_minimized)
                && !self.demo
            {
                self.autostart_busy = true;
                let tx = self.jobs_tx.clone();
                let (en, min) = (new.start_with_windows, new.start_minimized);
                std::thread::spawn(move || {
                    let r = disk::windows::set_autostart(en, min);
                    let _ = tx.send(JobResult::Autostart(r, en));
                });
            }
        }
        if old.overrides != new.overrides || old.refresh_mins != new.refresh_mins {
            self.monitor.refresh();
        }
        if !new.sensors_page && self.view == View::System {
            self.view = View::Overview;
        }
        if (old.ui_scale - new.ui_scale).abs() > 0.001 {
            ctx.set_zoom_factor(new.ui_scale);
            self.applied_scale = new.ui_scale;
        }
    }

    fn do_export(&mut self, ctx: &egui::Context, fmt: Format) {
        let all = self.export_all || self.view == View::Overview;
        let disks: Vec<Disk> = if all {
            self.disks.clone()
        } else {
            self.selected_disk().cloned().into_iter().collect()
        };
        let scope = if all {
            "all-drives".to_string()
        } else {
            format!("disk{}", disks.first().map(|d| d.index).unwrap_or(0))
        };
        #[cfg(windows)]
        let docs = disk::windows::documents_dir();
        #[cfg(not(windows))]
        let docs = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Documents");
        let path = export::default_path(&docs, &scope, fmt, history::now_unix(), self.offset);
        if fmt == Format::Png {
            self.pending_png = Some(path);
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
            return;
        }
        match export::write_report(&path, fmt, &disks, self.s.celsius) {
            Ok(()) => self.toast("Exported to Documents\\Flash Health", Some(path)),
            Err(e) => self.toast(&format!("Export failed: {}", e), None),
        }
    }

    fn save_screenshot(&mut self, image: &egui::ColorImage) {
        let Some(path) = self.pending_png.take() else { return };
        let mut rgba = Vec::with_capacity(image.pixels.len() * 4);
        for c in &image.pixels {
            rgba.extend_from_slice(&c.to_srgba_unmultiplied());
        }
        let png = export::png_rgba(image.size[0] as u32, image.size[1] as u32, &rgba);
        let r = path
            .parent()
            .map(std::fs::create_dir_all)
            .unwrap_or(Ok(()))
            .and_then(|_| std::fs::write(&path, png));
        match r {
            Ok(()) => self.toast("Screenshot saved to Documents\\Flash Health", Some(path)),
            Err(e) => self.toast(&format!("Could not save the image: {}", e), None),
        }
    }

    fn close_window(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        {
            if self.s.close_to_tray && (self.s.tray || self.s.notify) && self.tray.is_some() {
                disk::windows::show_app_window(false);
                return;
            }
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn apply(&mut self, ctx: &egui::Context, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::OpenOverview => {
                    self.view = View::Overview;
                    self.flash_start = None;
                }
                Action::OpenSettings => self.view = View::Settings,
                Action::OpenSystem => {
                    self.view = View::System;
                    self.sensors.ping_fast();
                }
                Action::SysRange(r) => {
                    self.sys_range = r;
                    self.sys_file = None;
                }
                Action::ResetMinMax => {
                    self.sensors.reset_min_max();
                    self.toast("Min and max reset", None);
                }
                Action::InstallDriver => {
                    #[cfg(windows)]
                    if !self.driver_busy {
                        self.driver_busy = true;
                        let tx = self.jobs_tx.clone();
                        let c = ctx.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(JobResult::Driver(crate::sensors::win::install_driver()));
                            c.request_repaint();
                        });
                    }
                }
                Action::OpenSensorLogs => {
                    let dir = crate::sensors::log_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    update::open_url(&dir.display().to_string());
                }
                Action::SelectDrive(i) => {
                    self.selected = i;
                    self.view = View::Drive;
                    self.flash_start = None;
                }
                Action::ShowIssues(i) => {
                    self.selected = i;
                    self.view = View::Drive;
                    self.tab = DriveTab::Overview;
                    self.scroll_to_smart = true;
                    let has = self.disks.get(i).map(|d| d.issue_count() > 0).unwrap_or(false);
                    self.flash_start = if has { Some(self.now) } else { None };
                }
                Action::Tab(t) => {
                    self.tab = t;
                    if t == DriveTab::SelfTest {
                        if let Some(i) = self.selected_disk().map(|d| d.index) {
                            self.poll_selftest(i, true);
                        }
                    }
                }
                Action::Refresh => self.monitor.refresh(),
                Action::Export(f) => self.do_export(ctx, f),
                Action::CopyReport => {
                    let disks: Vec<Disk> = if self.export_all || self.view == View::Overview {
                        self.disks.clone()
                    } else {
                        self.selected_disk().cloned().into_iter().collect()
                    };
                    let text = disk::text_report(&disks, self.s.celsius);
                    ctx.output_mut(|o| o.copied_text = text);
                    self.toast("Report copied to clipboard", None);
                }
                Action::ExportScopeAll(b) => self.export_all = b,
                Action::ToggleUnit => {
                    self.s.celsius = !self.s.celsius;
                    self.commit_settings();
                }
                Action::ShowAbout(b) => self.show_about = b,
                Action::CheckUpdates => {
                    if !matches!(self.update, UpdateState::Checking | UpdateState::Downloading(_)) {
                        self.update = UpdateState::Checking;
                        let tx = self.jobs_tx.clone();
                        let c = ctx.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(JobResult::Update(update::check(), true));
                            c.request_repaint();
                        });
                    }
                }
                Action::ShowUpdate(b) => self.show_update = b,
                Action::InstallUpdate => {
                    if let UpdateState::Available(rel) = self.update.clone() {
                        if rel.setup_url.is_some() {
                            self.update = UpdateState::Downloading(rel.clone());
                            let tx = self.jobs_tx.clone();
                            let c = ctx.clone();
                            std::thread::spawn(move || {
                                let _ = tx.send(JobResult::UpdateInstall(update::download_and_run(&rel)));
                                c.request_repaint();
                            });
                        } else {
                            update::open_url(&rel.page);
                        }
                    }
                }
                Action::OpenUrl(u) => update::open_url(&u),
                Action::Range(r) => self.range = r,
                Action::StartTest(kind) => {
                    let Some(i) = self.selected_disk().map(|d| d.index) else {
                        continue;
                    };
                    if self.demo {
                        self.toast("Self-tests don't run in demo mode", None);
                        continue;
                    }
                    #[cfg(windows)]
                    {
                        self.test_busy = true;
                        let tx = self.jobs_tx.clone();
                        std::thread::spawn(move || {
                            let r = disk::windows::start_self_test(i, kind);
                            let _ = tx.send(JobResult::TestStarted(i, kind, r));
                        });
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = (i, kind);
                    }
                }
                Action::AbortTest => {
                    let Some(i) = self.selected_disk().map(|d| d.index) else {
                        continue;
                    };
                    #[cfg(windows)]
                    {
                        self.test_busy = true;
                        let tx = self.jobs_tx.clone();
                        std::thread::spawn(move || {
                            let r = disk::windows::abort_self_test(i);
                            let _ = tx.send(JobResult::TestAborted(i, r));
                        });
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = i;
                    }
                }
                Action::ToggleSerial => {
                    self.s.show_serial = !self.s.show_serial;
                    self.commit_settings();
                }
                Action::ScrolledToSmart => self.scroll_to_smart = false,
                Action::RevealFile(p) => {
                    #[cfg(windows)]
                    disk::windows::reveal_in_explorer(&p);
                    #[cfg(not(windows))]
                    let _ = p;
                }
                Action::ClearHistory => {
                    let confirmed = self
                        .clear_confirm
                        .map(|t| t.elapsed() < Duration::from_secs(4))
                        .unwrap_or(false);
                    if confirmed {
                        if let Some(dir) = history::default_dir() {
                            history::clear(&dir);
                        }
                        crate::sensors::clear_history();
                        self.sys_file = None;
                        self.history_cache.clear();
                        self.clear_confirm = None;
                        self.toast("History cleared", None);
                    } else {
                        self.clear_confirm = Some(Instant::now());
                    }
                }
                Action::OpenHistoryFolder => {
                    if let Some(dir) = history::default_dir() {
                        let _ = std::fs::create_dir_all(&dir);
                        #[cfg(windows)]
                        {
                            let _ = std::process::Command::new("explorer.exe").arg(&dir).spawn();
                        }
                    }
                }
                Action::CloseWindow => self.close_window(ctx),
                Action::PickThresholdDrive(i) => self.threshold_drive = i,
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Theme.
        let dark = self.effective_dark();
        let pal = if dark { Palette::dark() } else { Palette::light() };
        if self.applied_dark != Some(dark) || ctx.style().visuals.panel_fill != pal.bg {
            theme::apply(ctx, &pal);
            self.applied_dark = Some(dark);
            self.titlebar_done = None;
        }
        #[cfg(windows)]
        {
            if self.titlebar_done != Some(dark) {
                let c = pal.sidebar;
                let t = pal.text;
                if disk::windows::style_title_bar(dark, (c.r(), c.g(), c.b()), (t.r(), t.g(), t.b())) {
                    self.titlebar_done = Some(dark);
                }
            }
        }

        // Interface size: keep the setting in step with Ctrl +/- zooming.
        let z = ctx.zoom_factor();
        if (z - self.applied_scale).abs() > 0.001 {
            self.applied_scale = z;
            self.s.ui_scale = z.clamp(0.8, 1.6);
            self.commit_settings();
        }

        self.now = ctx.input(|i| i.time);
        if let Some(t0) = self.flash_start {
            if self.now - t0 < FLASH_SECS {
                ctx.request_repaint();
            } else {
                self.flash_start = None;
            }
        }
        self.sync_from_monitor();
        self.handle_jobs(ctx);

        // Screenshots for PNG export.
        let shots: Vec<Arc<egui::ColorImage>> = ctx.input(|i| {
            i.raw
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
                .collect()
        });
        for img in shots {
            self.save_screenshot(&img);
        }

        // Alt+F4 / taskbar close: go to the tray instead when set up to.
        if ctx.input(|i| i.viewport().close_requested()) {
            #[cfg(windows)]
            {
                if self.s.close_to_tray && (self.s.tray || self.s.notify) && self.tray.is_some() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    disk::windows::show_app_window(false);
                }
            }
        }

        if ctx.input(|i| i.key_pressed(egui::Key::F5)) {
            self.monitor.refresh();
        }
        if self.view == View::System {
            self.sensors.ping_fast();
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if self.view == View::Drive && self.tab == DriveTab::SelfTest {
            if let Some(i) = self.selected_disk().map(|d| d.index) {
                self.poll_selftest(i, false);
            }
            ctx.request_repaint_after(Duration::from_secs(5));
        }
        ctx.request_repaint_after(Duration::from_secs(30));

        let mut actions: Vec<Action> = Vec::new();
        let old_settings = self.s.clone();
        let mut s_edit = self.s.clone();

        window_resize_edges(ctx);
        self.sidebar(ctx, &pal, &mut actions);
        self.title_bar(ctx, &pal, &mut actions);
        self.toolbar(ctx, &pal, &mut actions);

        // Data that needs &mut self is gathered before the read-only render.
        let view_data = self.prepare_view();
        self.central(ctx, &pal, &mut actions, &mut s_edit, &view_data);
        self.about_window(ctx, &pal, &mut actions);
        self.update_window(ctx, &pal, &mut actions);
        self.draw_toast(ctx, &pal, &mut actions);

        if s_edit != old_settings {
            self.s = s_edit;
            self.settings_changed(&old_settings, ctx);
        }
        self.apply(ctx, actions);

        if self
            .toast
            .as_ref()
            .map(|t| t.1.elapsed() > Duration::from_secs(5))
            .unwrap_or(false)
        {
            self.toast = None;
        }
    }
}

/// Per-frame data for the central area that needs `&mut self` to compute.
#[derive(Default)]
struct ViewData {
    sys: Option<crate::sensors::SensorState>,
    sys_series: Vec<crate::sensors::SysPoint>,
    spark: Vec<i32>,
    history: Vec<Record>,
    selftest: Option<selftest::Status>,
}

impl App {
    fn prepare_view(&mut self) -> ViewData {
        let mut vd = ViewData::default();
        if self.view == View::System {
            let st = self.sensor_state();
            vd.sys_series = self.system_series(&st);
            vd.sys = Some(st);
            return vd;
        }
        if self.view != View::Drive {
            return vd;
        }
        let Some(d) = self.selected_disk().cloned() else {
            return vd;
        };
        match self.tab {
            DriveTab::Overview => vd.spark = self.spark_temps(&d),
            DriveTab::History => vd.history = self.history_for(&d),
            DriveTab::SelfTest => vd.selftest = self.selftests.get(&d.index).map(|(_, s)| s.clone()),
        }
        vd
    }
}

// ---------------------------------------------------------------------------
// Small drawing helpers
// ---------------------------------------------------------------------------

fn card_frame(p: &Palette) -> egui::Frame {
    let mut f = egui::Frame::none()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .rounding(Rounding::same(14.0))
        .inner_margin(egui::Margin::symmetric(16.0, 14.0));
    if !p.dark {
        f = f.shadow(egui::epaint::Shadow {
            offset: egui::vec2(0.0, 2.0),
            blur: 10.0,
            spread: 0.0,
            color: Color32::from_black_alpha(14),
        });
    }
    f
}

fn section_title(ui: &mut Ui, p: &Palette, text: &str) {
    ui.label(RichText::new(text).font(theme::bold(11.5)).color(p.text_dim));
}

fn pill(ui: &mut Ui, text: &str, fg: Color32, bg: Color32, size: f32) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), theme::bold(size), fg);
    let pad = egui::vec2(10.0, 4.0);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + pad * 2.0, Sense::hover());
    ui.painter().rect_filled(rect, Rounding::same(rect.height() / 2.0), bg);
    ui.painter().galley(rect.min + pad, galley, fg);
    resp
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let t: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", t)
    }
}

/// A filled ring segment (annulus) built as a triangle mesh: exactly
/// circular, flat ends, and a one-pixel soft edge for anti-aliasing.
fn annulus(painter: &egui::Painter, center: Pos2, r_in: f32, r_out: f32, a0: f32, a1: f32, color: Color32) {
    let feather = 1.0 / painter.ctx().pixels_per_point();
    let sweep = a1 - a0;
    let steps = ((sweep.abs() / (2.0 * PI)) * 240.0).ceil().max(2.0) as u32;
    let radii = [r_in - feather, r_in, r_out, r_out + feather];
    let colors = [Color32::TRANSPARENT, color, color, Color32::TRANSPARENT];
    let mut mesh = egui::epaint::Mesh::default();
    for i in 0..=steps {
        let a = a0 + sweep * (i as f32 / steps as f32);
        let dir = egui::vec2(a.cos(), a.sin());
        for k in 0..4 {
            mesh.colored_vertex(center + dir * radii[k], colors[k]);
        }
    }
    for i in 0..steps {
        let b = i * 4;
        let n = b + 4;
        for k in 0..3 {
            mesh.add_triangle(b + k, b + k + 1, n + k);
            mesh.add_triangle(b + k + 1, n + k + 1, n + k);
        }
    }
    painter.add(Shape::mesh(mesh));
}

#[allow(clippy::too_many_arguments)]
fn ring(ui: &mut Ui, p: &Palette, size: f32, width: f32, fraction: f32, color: Color32, center_text: &str, sub: &str) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    let painter = ui.painter();
    let c = rect.center();
    let r_out = size / 2.0 - 1.5;
    let r_in = r_out - width;
    let top = -PI / 2.0;
    annulus(painter, c, r_in, r_out, top, top + 2.0 * PI, p.track);
    let frac = fraction.clamp(0.0, 1.0);
    if frac > 0.001 {
        annulus(painter, c, r_in, r_out, top, top + 2.0 * PI * frac, color);
    }
    if sub.is_empty() {
        painter.text(c, Align2::CENTER_CENTER, center_text, theme::bold(size * 0.22), p.text);
    } else {
        painter.text(
            c - egui::vec2(0.0, 5.0),
            Align2::CENTER_CENTER,
            center_text,
            theme::bold(size * 0.2),
            p.text,
        );
        painter.text(
            c + egui::vec2(0.0, size * 0.16),
            Align2::CENTER_CENTER,
            sub,
            theme::regular(10.5),
            p.text_dim,
        );
    }
}

fn ring_values(d: &Disk) -> (f32, String) {
    match d.life_percent {
        Some(l) => (l as f32 / 100.0, format!("{}%", l)),
        None => (
            if d.health == Health::Unknown { 0.0 } else { 1.0 },
            match d.health {
                Health::Good => "OK".to_string(),
                Health::Caution => "!".to_string(),
                Health::Bad => "✖".to_string(),
                Health::Unknown => "?".to_string(),
            },
        ),
    }
}

/// Yellow highlight colour at a given strength (0..1).
fn flash_color(p: &Palette, strength: f32) -> Color32 {
    let c = p.caution;
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (strength.clamp(0.0, 1.0) * 95.0) as u8)
}

fn sparkline(ui: &mut Ui, p: &Palette, values: &[i32], color: Color32, height: f32) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, height), Sense::hover());
    let painter = ui.painter();
    for i in 0..3 {
        let y = rect.top() + rect.height() * (i as f32 / 2.0);
        painter.line_segment(
            [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
            Stroke::new(1.0, p.track),
        );
    }
    if values.len() < 2 {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Temperature history builds up with each check",
            theme::regular(11.5),
            p.text_dim,
        );
        return;
    }
    let min = *values.iter().min().unwrap() as f32 - 2.0;
    let max = *values.iter().max().unwrap() as f32 + 2.0;
    let n = values.len();
    let pts: Vec<Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = rect.left() + rect.width() * (i as f32 / (n - 1) as f32);
            let y = rect.bottom() - rect.height() * ((*v as f32 - min) / (max - min));
            Pos2::new(x, y)
        })
        .collect();
    let last = *pts.last().unwrap();
    painter.add(Shape::line(pts, Stroke::new(2.0, color)));
    painter.circle_filled(last, 4.0, color);
    painter.circle_stroke(last, 7.0, Stroke::new(1.5, p.soft(color)));
}

fn icon_button(ui: &mut Ui, p: &Palette, label: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(label).size(13.5).color(p.text))
            .fill(p.card)
            .stroke(Stroke::new(1.0, p.border))
            .rounding(Rounding::same(9.0))
            .min_size(egui::vec2(34.0, 34.0)),
    )
}

fn primary_button(ui: &mut Ui, p: &Palette, label: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(label).size(13.5).color(Color32::WHITE).strong())
            .fill(p.accent)
            .stroke(Stroke::NONE)
            .rounding(Rounding::same(9.0))
            .min_size(egui::vec2(34.0, 34.0)),
    )
}

fn temp_text(c: Option<i32>, celsius: bool) -> String {
    match c {
        Some(c) => disk::format_temp(c, celsius),
        None => "--".into(),
    }
}

/// Short connection text for tiles: "PCIe 4.0 x4", "SATA/600", "USB".
fn link_short(d: &Disk) -> String {
    if let Some(l) = &d.link {
        return l.split('|').next().unwrap_or(l).trim().to_string();
    }
    let t = d.transfer_mode.split('|').next().unwrap_or("").trim();
    if t.is_empty() || t == "----" {
        d.interface.clone()
    } else {
        t.to_string()
    }
}

/// On/off switch. Returns true when toggled.
fn toggle(ui: &mut Ui, p: &Palette, on: &mut bool, enabled: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(42.0, 24.0),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let mut changed = false;
    if enabled && resp.clicked() {
        *on = !*on;
        changed = true;
    }
    let t = ui.ctx().animate_bool(resp.id, *on);
    let off_bg = if p.dark {
        Color32::from_rgb(0x2E, 0x38, 0x50)
    } else {
        Color32::from_rgb(0xC9, 0xD1, 0xDE)
    };
    let bg = if *on { p.accent } else { off_bg };
    let bg = if enabled { bg } else { bg.gamma_multiply(0.45) };
    let painter = ui.painter();
    painter.rect_filled(rect, Rounding::same(12.0), bg);
    let x = egui::lerp((rect.left() + 12.0)..=(rect.right() - 12.0), t);
    painter.circle_filled(Pos2::new(x, rect.center().y), 9.0, Color32::WHITE);
    if enabled {
        let _ = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    changed
}

/// A settings row: label + description on the left, a control on the right.
/// One settings row: label and description on the left, its control on the
/// right. The control's width is remembered from the last frame; when the
/// text would be squeezed below ~190 px the control moves onto its own line
/// under the text instead, so nothing is cut off.
fn setting_row(ui: &mut Ui, p: &Palette, label: &str, desc: &str, indent: bool, add: impl FnOnce(&mut Ui)) {
    const GAP: f32 = 16.0;
    const MIN_TEXT: f32 = 190.0;
    let r = ui.available_rect_before_wrap();
    ui.painter().line_segment(
        [Pos2::new(r.left(), r.top()), Pos2::new(r.right(), r.top())],
        Stroke::new(
            1.0,
            if p.dark {
                Color32::from_rgb(0x1C, 0x24, 0x31)
            } else {
                p.track
            },
        ),
    );
    ui.add_space(8.0);
    let width_id = ui.id().with(("setting-row-control", label, desc));
    let control_w: f32 = ui.data(|d| d.get_temp(width_id)).unwrap_or(150.0);
    let indent_w = if indent { 14.0 } else { 0.0 };
    let side_by_side = ui.available_width() - indent_w - control_w - GAP >= MIN_TEXT;
    let text = |ui: &mut Ui| {
        ui.label(RichText::new(label).font(theme::bold(13.5)).color(p.text));
        if !desc.is_empty() {
            ui.label(RichText::new(desc).size(12.0).color(p.text_dim));
        }
    };
    let used = if side_by_side {
        ui.horizontal(|ui| {
            ui.add_space(indent_w);
            let text_w = (ui.available_width() - control_w - GAP).max(MIN_TEXT);
            ui.vertical(|ui| {
                ui.set_max_width(text_w);
                text(ui);
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                add(ui);
                ui.min_rect().width()
            })
            .inner
        })
        .inner
    } else {
        ui.horizontal(|ui| {
            ui.add_space(indent_w);
            ui.vertical(|ui| text(ui));
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                add(ui);
                ui.min_rect().width()
            })
            .inner
        })
        .inner
    };
    if (used - control_w).abs() > 1.0 {
        ui.data_mut(|d| d.insert_temp(width_id, used));
        ui.ctx().request_repaint();
    }
    ui.add_space(8.0);
}

fn segmented<T: PartialEq + Copy>(ui: &mut Ui, p: &Palette, value: &mut T, options: &[(T, &str)]) {
    let n = options.len() as f32;
    let seg_w = 74.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(seg_w * n + 8.0, 32.0), Sense::hover());
    ui.painter().rect_filled(rect, Rounding::same(9.0), p.track);
    for (i, (v, label)) in options.iter().enumerate() {
        let r = Rect::from_min_size(
            rect.min + egui::vec2(4.0 + seg_w * i as f32, 4.0),
            egui::vec2(seg_w, 24.0),
        );
        let resp = ui.interact(r, ui.id().with(("seg", *label, i)), Sense::click());
        let on = *value == *v;
        if on {
            ui.painter()
                .rect(r, Rounding::same(7.0), p.card, Stroke::new(1.0, p.border));
        } else if resp.hovered() {
            ui.painter().rect_filled(r, Rounding::same(7.0), p.soft(p.accent));
        }
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            *label,
            if on { theme::bold(12.5) } else { theme::regular(12.5) },
            if on { p.text } else { p.text_dim },
        );
        if resp.clicked() {
            *value = *v;
        }
    }
}

// ---------------------------------------------------------------------------
// Frameless window: resize edges and caption buttons
// ---------------------------------------------------------------------------

/// Lets the borderless window be resized from its edges and corners.
fn window_resize_edges(ctx: &egui::Context) {
    use egui::viewport::ResizeDirection as R;
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    if maximized {
        return;
    }
    let screen = ctx.screen_rect();
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let m = 5.0;
    let left = pos.x <= screen.left() + m;
    let right = pos.x >= screen.right() - m;
    let top = pos.y <= screen.top() + m;
    let bottom = pos.y >= screen.bottom() - m;
    let dir = match (left, right, top, bottom) {
        (true, _, true, _) => Some((R::NorthWest, egui::CursorIcon::ResizeNwSe)),
        (_, true, true, _) => Some((R::NorthEast, egui::CursorIcon::ResizeNeSw)),
        (true, _, _, true) => Some((R::SouthWest, egui::CursorIcon::ResizeNeSw)),
        (_, true, _, true) => Some((R::SouthEast, egui::CursorIcon::ResizeNwSe)),
        (true, _, _, _) => Some((R::West, egui::CursorIcon::ResizeHorizontal)),
        (_, true, _, _) => Some((R::East, egui::CursorIcon::ResizeHorizontal)),
        (_, _, true, _) => Some((R::North, egui::CursorIcon::ResizeVertical)),
        (_, _, _, true) => Some((R::South, egui::CursorIcon::ResizeVertical)),
        _ => None,
    };
    if let Some((d, cursor)) = dir {
        ctx.set_cursor_icon(cursor);
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(d));
        }
    }
}

/// Makes `rect` act like a title bar: drag to move, double-click to
/// maximise / restore.
fn drag_region(ui: &mut Ui, rect: Rect, id: &str) {
    let resp = ui.interact(rect, ui.id().with(id), Sense::click_and_drag());
    if resp.double_clicked() {
        let max = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
    } else if resp.drag_started() {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
}

#[derive(Clone, Copy)]
enum Caption {
    Minimise,
    Maximise,
    Close,
}

/// A Windows 11 style caption button (46 x 34).
fn caption_button(ui: &mut Ui, p: &Palette, kind: Caption, maximized: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(46.0, 34.0), Sense::click());
    let painter = ui.painter();
    let hovered = resp.hovered();
    let close = matches!(kind, Caption::Close);
    if hovered {
        let bg = if close {
            Color32::from_rgb(0xC4, 0x2B, 0x1C)
        } else if p.dark {
            Color32::from_white_alpha(22)
        } else {
            Color32::from_black_alpha(14)
        };
        painter.rect_filled(rect, Rounding::ZERO, bg);
    }
    let fg = if close && hovered { Color32::WHITE } else { p.text };
    let s = Stroke::new(1.0, fg);
    let c = rect.center();
    let h = 5.0;
    match kind {
        Caption::Minimise => {
            painter.line_segment([c + egui::vec2(-h, 0.0), c + egui::vec2(h, 0.0)], s);
        }
        Caption::Maximise => {
            if maximized {
                let back = Rect::from_center_size(c + egui::vec2(1.5, -1.5), egui::vec2(8.0, 8.0));
                painter.rect_stroke(back, Rounding::same(1.5), s);
                let front = Rect::from_center_size(c + egui::vec2(-1.0, 1.0), egui::vec2(8.0, 8.0));
                painter.rect_filled(front, Rounding::same(1.5), if hovered { p.card_hover } else { p.bg });
                painter.rect_stroke(front, Rounding::same(1.5), s);
            } else {
                painter.rect_stroke(
                    Rect::from_center_size(c, egui::vec2(10.0, 10.0)),
                    Rounding::same(1.5),
                    s,
                );
            }
        }
        Caption::Close => {
            painter.line_segment([c + egui::vec2(-h, -h), c + egui::vec2(h, h)], s);
            painter.line_segment([c + egui::vec2(h, -h), c + egui::vec2(-h, h)], s);
        }
    }
    let tip = match kind {
        Caption::Minimise => "Minimise",
        Caption::Maximise if maximized => "Restore down",
        Caption::Maximise => "Maximise",
        Caption::Close => "Close",
    };
    resp.on_hover_text(tip)
}

// ---------------------------------------------------------------------------
// Panels
// ---------------------------------------------------------------------------

impl App {
    fn sidebar(&self, ctx: &egui::Context, p: &Palette, acts: &mut Vec<Action>) {
        egui::SidePanel::left("drives")
            .exact_width(276.0)
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(p.sidebar)
                    .stroke(Stroke::new(1.0, p.side_border))
                    .inner_margin(egui::Margin {
                        left: 14.0,
                        right: 14.0,
                        top: 18.0,
                        bottom: 14.0,
                    }),
            )
            .show(ctx, |ui| {
                let brand_rect =
                    Rect::from_min_size(ui.max_rect().min - egui::vec2(14.0, 18.0), egui::vec2(276.0, 64.0));
                drag_region(ui, brand_rect, "brand-drag");
                ui.horizontal(|ui| {
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                        self.logo.id(),
                        egui::vec2(40.0, 40.0),
                    )));
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.add_space(1.0);
                        ui.label(RichText::new("Flash Health").font(theme::bold(19.0)).color(p.text));
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION")))
                                    .size(12.0)
                                    .color(p.side_dim),
                            );
                            self.update_pill(ui, p, acts);
                        });
                    });
                });
                ui.add_space(14.0);

                // Overview entry.
                let warn_drives = self
                    .disks
                    .iter()
                    .filter(|d| !d.ignored && matches!(d.health, Health::Caution | Health::Bad))
                    .count();
                let badge = if warn_drives > 0 {
                    Some(format!(
                        "{} warning{}",
                        warn_drives,
                        if warn_drives == 1 { "" } else { "s" }
                    ))
                } else {
                    None
                };
                if nav_item(ui, p, "▦", "Overview", badge.as_deref(), self.view == View::Overview) {
                    acts.push(Action::OpenOverview);
                }
                if self.s.sensors_page {
                    ui.add_space(4.0);
                    let (sub, dot) = self.system_summary(p);
                    if nav_item_sub(ui, p, "▣", "System", &sub, dot, self.view == View::System) {
                        acts.push(Action::OpenSystem);
                    }
                }
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    ui.label(RichText::new("DRIVES").font(theme::bold(11.5)).color(p.side_dim));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !self.disks.is_empty() {
                            ui.label(
                                RichText::new(self.disks.len().to_string())
                                    .font(theme::bold(11.5))
                                    .color(p.side_dim),
                            );
                        }
                    });
                });
                ui.add_space(2.0);

                let bottom_h = 84.0;
                let list_h = (ui.available_height() - bottom_h).max(120.0);
                egui::ScrollArea::vertical()
                    .max_height(list_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.disks.is_empty() {
                            ui.add_space(24.0);
                            ui.horizontal(|ui| {
                                if self.scanning {
                                    ui.spinner();
                                    ui.label(RichText::new("Scanning drives…").color(p.side_dim));
                                } else {
                                    ui.label(RichText::new("No drives found").color(p.side_dim));
                                }
                            });
                        }
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for (i, d) in self.disks.iter().enumerate() {
                            let sel = self.view == View::Drive && i == self.selected;
                            match drive_card(ui, p, d, i, sel, self.s.celsius) {
                                CardClick::Select => acts.push(Action::SelectDrive(i)),
                                CardClick::ShowIssues => acts.push(Action::ShowIssues(i)),
                                CardClick::None => {}
                            }
                        }
                    });

                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    let mut status = match self.last_scan {
                        _ if self.scanning => "Checking drives…".to_string(),
                        Some(t) => {
                            let s = t.elapsed().as_secs();
                            if s < 60 {
                                "Updated just now".to_string()
                            } else {
                                format!("Updated {} min ago", s / 60)
                            }
                        }
                        None => String::new(),
                    };
                    if self.s.tray && self.s.refresh_mins > 0 {
                        status = format!("Monitoring in the background · {}", status);
                    }
                    if self.monitor.is_paused() {
                        status = format!("Notifications paused · {}", status);
                    }
                    ui.label(RichText::new(status).size(11.0).color(p.side_dim));
                    ui.add_space(4.0);
                    if nav_item(ui, p, "⚙", "Settings", None, self.view == View::Settings) {
                        acts.push(Action::OpenSettings);
                    }
                });
            });
    }

    /// Top strip of the frameless window: drag area plus minimise /
    /// maximise / close in the usual top-right spot.
    fn title_bar(&self, ctx: &egui::Context, p: &Palette, acts: &mut Vec<Action>) {
        egui::TopBottomPanel::top("titlebar")
            .exact_height(34.0)
            .show_separator_line(false)
            .frame(egui::Frame::none().fill(p.bg))
            .show(ctx, |ui| {
                let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                let full = ui.max_rect();
                let drag = Rect::from_min_max(full.min, Pos2::new(full.right() - 46.0 * 3.0, full.bottom()));
                drag_region(ui, drag, "title-drag");
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    if caption_button(ui, p, Caption::Close, maximized).clicked() {
                        acts.push(Action::CloseWindow);
                    }
                    if caption_button(ui, p, Caption::Maximise, maximized).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                    }
                    if caption_button(ui, p, Caption::Minimise, maximized).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    }
                });
            });
    }

    fn toolbar(&self, ctx: &egui::Context, p: &Palette, acts: &mut Vec<Action>) {
        egui::TopBottomPanel::top("toolbar")
            .show_separator_line(false)
            .frame(egui::Frame::none().fill(p.bg).inner_margin(egui::Margin {
                left: 26.0,
                right: 26.0,
                top: 0.0,
                bottom: 6.0,
            }))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (title, sub) = match self.view {
                        View::Overview => {
                            let n = self.disks.len();
                            let good = self.disks.iter().filter(|d| d.health == Health::Good).count();
                            let caution = self.disks.iter().filter(|d| d.health == Health::Caution).count();
                            let bad = self.disks.iter().filter(|d| d.health == Health::Bad).count();
                            let hottest = self.disks.iter().filter_map(|d| d.temperature_c).max();
                            let mut sub = format!("{} drive{} · {} Good", n, if n == 1 { "" } else { "s" }, good);
                            if caution > 0 {
                                sub.push_str(&format!(" · {} Caution", caution));
                            }
                            if bad > 0 {
                                sub.push_str(&format!(" · {} Bad", bad));
                            }
                            if let Some(h) = hottest {
                                sub.push_str(&format!(" · hottest {}", disk::format_temp(h, self.s.celsius)));
                            }
                            if self.s.sensors_page && self.s.overview_system {
                                let (sys, _) = self.system_summary(p);
                                if sys.contains('°') {
                                    sub.push_str(&format!(" · {}", sys));
                                }
                            }
                            ("Overview".to_string(), sub)
                        }
                        View::Settings => ("Settings".to_string(), "Changes save automatically".to_string()),
                        View::System => self.system_title(),
                        View::Drive => match self.selected_disk() {
                            Some(d) => {
                                let mut sub = format!(
                                    "Disk {}  ·  {}  ·  {}",
                                    d.index,
                                    disk::format_capacity(d.size_bytes),
                                    d.kind_label()
                                );
                                if !d.location().is_empty() {
                                    sub.push_str(&format!("  ·  {}", d.location()));
                                }
                                let link = link_short(d);
                                if !link.is_empty() {
                                    sub.push_str(&format!("  ·  {}", link));
                                }
                                (d.model.clone(), sub)
                            }
                            None => ("Flash Health".to_string(), "Reading your drives…".to_string()),
                        },
                    };
                    ui.vertical(|ui| {
                        ui.label(RichText::new(title).font(theme::bold(22.0)).color(p.text));
                        ui.label(RichText::new(sub).size(12.5).color(p.text_dim));
                    });

                    if self.view == View::Settings {
                        return;
                    }
                    if self.view == View::System {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icon_button(ui, p, "ℹ").on_hover_text("About Flash Health").clicked() {
                                acts.push(Action::ShowAbout(true));
                            }
                            let unit = if self.s.celsius { "°C" } else { "°F" };
                            if icon_button(ui, p, unit).on_hover_text("Switch temperature unit").clicked() {
                                acts.push(Action::ToggleUnit);
                            }
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("Reset min / max").size(13.0).color(p.text))
                                        .fill(p.card)
                                        .stroke(Stroke::new(1.0, p.border))
                                        .rounding(Rounding::same(9.0))
                                        .min_size(egui::vec2(34.0, 34.0)),
                                )
                                .clicked()
                            {
                                acts.push(Action::ResetMinMax);
                            }
                        });
                        return;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, p, "ℹ").on_hover_text("About Flash Health").clicked() {
                            acts.push(Action::ShowAbout(true));
                        }
                        let unit = if self.s.celsius { "°C" } else { "°F" };
                        if icon_button(ui, p, unit)
                            .on_hover_text("Switch temperature unit")
                            .clicked()
                        {
                            acts.push(Action::ToggleUnit);
                        }
                        self.export_menu(ui, p, acts);
                        if self.scanning {
                            ui.add_space(6.0);
                            ui.spinner();
                        } else if primary_button(ui, p, "⟳  Refresh")
                            .on_hover_text("Check all drives now (F5)")
                            .clicked()
                        {
                            acts.push(Action::Refresh);
                        }
                    });
                });
            });
    }

    fn export_menu(&self, ui: &mut Ui, p: &Palette, acts: &mut Vec<Action>) {
        let all = self.export_all || self.view == View::Overview;
        let title = RichText::new("Export  ▾").size(13.5).color(p.text);
        ui.menu_button(title, |ui| {
            ui.set_min_width(290.0);
            ui.label(RichText::new("EXPORT").font(theme::bold(11.0)).color(p.text_dim));
            ui.add_space(2.0);
            if self.view == View::Drive {
                ui.horizontal(|ui| {
                    let mut v = all;
                    segmented(ui, p, &mut v, &[(false, "This drive"), (true, "All drives")]);
                    if v != all {
                        acts.push(Action::ExportScopeAll(v));
                    }
                });
                ui.add_space(4.0);
            }
            for f in Format::MENU {
                let job = {
                    let mut job = egui::text::LayoutJob::default();
                    job.append(
                        f.name(),
                        0.0,
                        egui::TextFormat {
                            font_id: theme::bold(13.0),
                            color: p.text,
                            ..Default::default()
                        },
                    );
                    job.append(
                        &format!("\n{}", f.desc()),
                        0.0,
                        egui::TextFormat {
                            font_id: theme::regular(11.5),
                            color: p.text_dim,
                            ..Default::default()
                        },
                    );
                    job
                };
                if ui
                    .add(egui::Button::new(job).frame(false).min_size(egui::vec2(280.0, 38.0)))
                    .clicked()
                {
                    acts.push(Action::Export(f));
                    ui.close_menu();
                }
            }
            ui.separator();
            if ui
                .add(egui::Button::new(RichText::new("Copy report to clipboard").size(13.0)).frame(false))
                .clicked()
            {
                acts.push(Action::CopyReport);
                ui.close_menu();
            }
            ui.label(
                RichText::new("Files are saved in Documents\\Flash Health")
                    .size(11.0)
                    .color(p.text_dim),
            );
        });
    }

    fn central(&self, ctx: &egui::Context, p: &Palette, acts: &mut Vec<Action>, s: &mut Settings, vd: &ViewData) {
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(p.bg).inner_margin(egui::Margin { left: 26.0, right: 26.0, top: 6.0, bottom: 16.0 }))
            .show(ctx, |ui| {
                if !self.admin && !self.demo {
                    banner(ui, p, p.caution, "⚠", "Flash Health needs administrator rights to read S.M.A.R.T. data. Right-click the app and choose \"Run as administrator\".");
                    ui.add_space(10.0);
                }
                match self.view {
                    View::Overview => {
                        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.overview(ui, p, acts));
                    }
                    View::Settings => {
                        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.settings_view(ui, p, acts, s));
                    }
                    View::System => {
                        if let Some(st) = &vd.sys {
                            egui::ScrollArea::vertical()
                                .auto_shrink([false, false])
                                .show(ui, |ui| self.system_view(ui, p, acts, st, &vd.sys_series));
                        }
                    }
                    View::Drive => {
                        let Some(d) = self.selected_disk() else {
                            if self.scanning {
                                ui.add_space(80.0);
                                ui.vertical_centered(|ui| {
                                    ui.spinner();
                                    ui.label(RichText::new("Reading drive information…").color(p.text_dim));
                                });
                            }
                            return;
                        };
                        self.tabs(ui, p, acts);
                        ui.add_space(10.0);
                        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.tab {
                            DriveTab::Overview => self.drive_overview(ui, p, d, vd, acts),
                            DriveTab::History => self.history_tab(ui, p, d, &vd.history),
                            DriveTab::SelfTest => self.selftest_tab(ui, p, d, vd.selftest.as_ref(), acts),
                        });
                    }
                }
            });
    }

    fn tabs(&self, ui: &mut Ui, p: &Palette, acts: &mut Vec<Action>) {
        let full = ui.available_width();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (t, label) in [
                (DriveTab::Overview, "Overview"),
                (DriveTab::History, "History"),
                (DriveTab::SelfTest, "Self-test"),
            ] {
                let on = self.tab == t;
                let galley = ui.painter().layout_no_wrap(
                    label.to_string(),
                    if on { theme::bold(13.5) } else { theme::regular(13.5) },
                    if on { p.text } else { p.text_dim },
                );
                let size = galley.size() + egui::vec2(28.0, 18.0);
                let (r, resp) = ui.allocate_exact_size(size, Sense::click());
                if resp.hovered() && !on {
                    ui.painter()
                        .rect_filled(r.shrink(2.0), Rounding::same(8.0), p.card_hover);
                }
                ui.painter()
                    .galley(r.center() - galley.size() / 2.0 - egui::vec2(0.0, 1.0), galley, p.text);
                if on {
                    let line = Rect::from_min_max(
                        Pos2::new(r.left() + 6.0, r.bottom() - 2.5),
                        Pos2::new(r.right() - 6.0, r.bottom()),
                    );
                    ui.painter().rect_filled(line, Rounding::same(1.0), p.accent);
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    acts.push(Action::Tab(t));
                }
            }
            if self.tab == DriveTab::History {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut r = self.range;
                    let opts: Vec<(Range, &str)> = Range::ALL.iter().map(|x| (*x, x.label())).collect();
                    segmented(ui, p, &mut r, &opts);
                    if r != self.range {
                        acts.push(Action::Range(r));
                    }
                });
            }
        });
        let y = ui.cursor().top();
        let left = ui.max_rect().left();
        ui.painter().line_segment(
            [Pos2::new(left, y), Pos2::new(left + full, y)],
            Stroke::new(1.0, p.border),
        );
    }

    // --- Overview (all drives) ---------------------------------------------------

    fn overview(&self, ui: &mut Ui, p: &Palette, acts: &mut Vec<Action>) {
        ui.add_space(4.0);
        if self.s.sensors_page && self.s.overview_system {
            self.overview_system_cards(ui, p, acts);
        }
        if self.disks.is_empty() {
            ui.label(
                RichText::new(if self.scanning {
                    "Checking drives…"
                } else {
                    "No drives found."
                })
                .color(p.text_dim),
            );
            return;
        }
        let w = ui.available_width();
        let cols = ((w + 14.0) / 304.0).floor().clamp(1.0, 4.0) as usize;
        for (row_i, row) in self.disks.chunks(cols).enumerate() {
            ui.columns(cols, |cs| {
                for (j, d) in row.iter().enumerate() {
                    let i = row_i * cols + j;
                    if let Some(a) = overview_tile(&mut cs[j], p, d, i, self.s.celsius) {
                        acts.push(a);
                    }
                }
            });
            ui.add_space(14.0);
        }
    }

    // --- Drive: Overview tab ----------------------------------------------------

    fn drive_overview(&self, ui: &mut Ui, p: &Palette, d: &Disk, vd: &ViewData, acts: &mut Vec<Action>) {
        let celsius = self.s.celsius;
        let flash = self.flash_strength();
        let issues = d.issue_count();
        let hero_h = 132.0;

        ui.columns(3, |cols| {
            // Health.
            let health_card = card_frame(p).show(&mut cols[0], |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(hero_h);
                section_title(ui, p, "HEALTH STATUS");
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    let col = p.health(d.health);
                    let (frac, center) = ring_values(d);
                    let sub = if d.life_percent.is_some() {
                        "life left"
                    } else {
                        "status"
                    };
                    ring(ui, p, 104.0, 9.0, frac, col, &center, sub);
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.add_space(16.0);
                        ui.label(RichText::new(d.health.label()).font(theme::bold(24.0)).color(col));
                        let msg = match d.health {
                            Health::Good => "This drive is in good condition.",
                            Health::Caution => "Some warning signs. Back up your data.",
                            Health::Bad => "Failure is likely. Back up now and replace.",
                            Health::Unknown => "Health could not be determined.",
                        };
                        ui.label(RichText::new(msg).size(12.0).color(p.text_dim));
                        if issues > 0 {
                            let text = format!("Show {} warning{}", issues, if issues == 1 { "" } else { "s" });
                            if ui
                                .add(
                                    egui::Button::new(RichText::new(text).font(theme::bold(12.5)).color(p.caution))
                                        .frame(false),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                acts.push(Action::ShowIssues(self.selected));
                            }
                        }
                    });
                });
            });
            if flash > 0.0 {
                let r = health_card.response.rect;
                cols[0].painter().rect(
                    r,
                    Rounding::same(14.0),
                    flash_color(p, flash * 0.6),
                    Stroke::new(1.5, flash_color(p, flash * 2.0)),
                );
            }

            // Temperature.
            card_frame(p).show(&mut cols[1], |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(hero_h);
                section_title(ui, p, "TEMPERATURE");
                let ts = d.temp_status();
                let col = if ts == Health::Unknown {
                    p.text_dim
                } else {
                    p.health(ts)
                };
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(temp_text(d.temperature_c, celsius))
                            .font(theme::bold(32.0))
                            .color(col),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (t, c) = match ts {
                            Health::Good => ("Normal", p.good),
                            Health::Caution => ("Warm", p.caution),
                            Health::Bad => ("Hot", p.bad),
                            Health::Unknown => ("No sensor", p.unknown),
                        };
                        let _ = pill(ui, t, c, p.soft(c), 11.0);
                    });
                });
                ui.label(
                    RichText::new(format!(
                        "Warning at {}  ·  Critical at {}",
                        disk::format_temp(d.temp_warn_c, celsius),
                        disk::format_temp(d.temp_crit_c, celsius)
                    ))
                    .size(11.5)
                    .color(p.text_dim),
                );
                ui.add_space(4.0);
                sparkline(ui, p, &vd.spark, p.accent2, 38.0);
            });

            // Usage: compact list.
            card_frame(p).show(&mut cols[2], |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(hero_h);
                section_title(ui, p, "USAGE");
                ui.add_space(2.0);
                let stats: [(&str, Option<String>, Option<String>); 4] = [
                    (
                        "Power-on hours",
                        d.power_on_hours.map(|h| format!("{} h", disk::group_digits(h as u128))),
                        d.power_on_hours.map(disk::format_hours),
                    ),
                    (
                        "Power-on count",
                        d.power_cycles.map(|c| disk::group_digits(c as u128)),
                        None,
                    ),
                    ("Host reads", d.host_reads_gb.map(disk::format_gb), None),
                    (
                        "Host writes",
                        d.host_writes_gb.map(disk::format_gb),
                        d.nand_writes_gb.map(|n| format!("NAND {}", disk::format_gb(n))),
                    ),
                ];
                for (label, value, sub) in stats.iter() {
                    let w = ui.available_width();
                    let (r, _) = ui.allocate_exact_size(egui::vec2(w, 26.0), Sense::hover());
                    let painter = ui.painter();
                    painter.line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, p.track));
                    painter.text(
                        Pos2::new(r.left(), r.center().y),
                        Align2::LEFT_CENTER,
                        *label,
                        theme::regular(12.0),
                        p.text_dim,
                    );
                    let vr = painter.text(
                        Pos2::new(r.right(), r.center().y),
                        Align2::RIGHT_CENTER,
                        value.clone().unwrap_or_else(|| "--".into()),
                        theme::bold(14.0),
                        p.text,
                    );
                    if let Some(s) = sub {
                        painter.text(
                            Pos2::new(vr.left() - 6.0, r.center().y + 1.0),
                            Align2::RIGHT_CENTER,
                            s,
                            theme::regular(11.0),
                            p.text_dim,
                        );
                    }
                }
            });
        });

        ui.add_space(12.0);

        // Details + volumes.
        ui.columns(2, |cols| {
            card_frame(p).show(&mut cols[0], |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(230.0);
                section_title(ui, p, "DRIVE DETAILS");
                ui.add_space(4.0);
                let rows: Vec<(&str, String)> = vec![
                    ("Firmware", d.firmware.clone()),
                    (
                        "Interface",
                        if d.via_usb {
                            "USB (SATA bridge)".to_string()
                        } else {
                            d.interface.clone()
                        },
                    ),
                    ("Transfer mode", d.transfer_mode.clone()),
                    ("Standard", d.standard.clone()),
                    ("Capacity", disk::format_capacity(d.size_bytes)),
                    (
                        "Rotation",
                        match d.rotation_rpm {
                            Some(r) => format!("{} RPM", r),
                            None if d.is_ssd => "Solid state".into(),
                            None => "----".into(),
                        },
                    ),
                ];
                egui::Grid::new("details")
                    .num_columns(2)
                    .spacing([24.0, 7.0])
                    .show(ui, |ui| {
                        for (k, v) in rows {
                            ui.label(RichText::new(k).size(13.0).color(p.text_dim));
                            ui.label(
                                RichText::new(if v.is_empty() { "----".into() } else { v })
                                    .size(13.0)
                                    .color(p.text),
                            );
                            ui.end_row();
                        }
                        ui.label(RichText::new("Serial number").size(13.0).color(p.text_dim));
                        ui.horizontal(|ui| {
                            let shown = if self.s.show_serial {
                                d.serial.clone()
                            } else {
                                "•".repeat(d.serial.chars().count().clamp(8, 16))
                            };
                            ui.label(RichText::new(shown).size(13.0).color(p.text));
                            let eye = if self.s.show_serial { "Hide" } else { "Show" };
                            if ui
                                .add(egui::Button::new(RichText::new(eye).size(12.0).color(p.accent)).frame(false))
                                .clicked()
                            {
                                acts.push(Action::ToggleSerial);
                            }
                        });
                        ui.end_row();
                    });
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    for (name, on) in &d.features {
                        if *on {
                            let _ = pill(ui, &format!("✔ {}", name), p.accent, p.accent_soft, 11.5);
                        } else {
                            let _ = pill(ui, name, p.text_dim, p.track, 11.5);
                        }
                    }
                });
            });

            card_frame(p).show(&mut cols[1], |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(230.0);
                section_title(ui, p, "VOLUMES");
                ui.add_space(4.0);
                if d.volumes.is_empty() && d.pool.is_none() {
                    ui.label(RichText::new("No drive letters on this disk.").color(p.text_dim));
                }
                for v in &d.volumes {
                    volume_row(ui, p, v, None);
                    ui.add_space(6.0);
                }
                if let Some(pool) = &d.pool {
                    ui.horizontal(|ui| {
                        let _ = pill(ui, "STORAGE POOL", p.accent, p.accent_soft, 10.5);
                        ui.label(RichText::new("Member of").size(12.5).color(p.text_dim));
                        ui.label(RichText::new(&pool.name).font(theme::bold(12.5)).color(p.text));
                    });
                    ui.add_space(4.0);
                    for vdisk in &pool.virtual_disks {
                        let caption = if vdisk.resiliency.is_empty() {
                            vdisk.name.clone()
                        } else {
                            format!("{} ({})", vdisk.name, vdisk.resiliency.to_lowercase())
                        };
                        if vdisk.volumes.is_empty() {
                            ui.label(
                                RichText::new(format!("{} · no drive letter", caption))
                                    .size(12.5)
                                    .color(p.text_dim),
                            );
                        }
                        for v in &vdisk.volumes {
                            volume_row(ui, p, v, Some(caption.as_str()));
                            ui.add_space(6.0);
                        }
                    }
                    egui::Frame::none()
                        .fill(p.track)
                        .rounding(Rounding::same(10.0))
                        .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new("DRIVES IN THIS POOL")
                                    .font(theme::bold(10.5))
                                    .color(p.text_dim),
                            );
                            for m in &pool.members {
                                let member = self.disks.iter().find(|x| x.index == *m);
                                let name = member.map(|x| x.model.clone()).unwrap_or_else(|| format!("Disk {}", m));
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(name).size(12.5).color(p.text));
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if *m == d.index {
                                            ui.label(
                                                RichText::new("This drive").font(theme::bold(12.0)).color(p.accent),
                                            );
                                        } else if let Some(x) = member {
                                            ui.label(
                                                RichText::new(x.health.label())
                                                    .font(theme::bold(12.0))
                                                    .color(p.health(x.health)),
                                            );
                                        }
                                    });
                                });
                            }
                        });
                }
            });
        });

        ui.add_space(12.0);

        // S.M.A.R.T. table.
        let smart = card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                section_title(ui, p, "S.M.A.R.T. ATTRIBUTES");
                if issues > 0 {
                    let text = format!("{} warning{}", issues, if issues == 1 { "" } else { "s" });
                    let _ = pill(ui, &text, p.caution, p.soft(p.caution), 10.5);
                }
            });
            ui.add_space(2.0);
            if !d.smart_available {
                banner(
                    ui,
                    p,
                    p.unknown,
                    "ℹ",
                    d.smart_note
                        .as_deref()
                        .unwrap_or("S.M.A.R.T. data is not available for this drive."),
                );
                return;
            }
            smart_table(ui, p, d, flash);
        });
        if self.scroll_to_smart {
            smart.response.scroll_to_me(Some(Align::TOP));
            acts.push(Action::ScrolledToSmart);
        }
        ui.add_space(8.0);
    }

    // --- Drive: History tab -----------------------------------------------------

    fn history_tab(&self, ui: &mut Ui, p: &Palette, d: &Disk, all: &[Record]) {
        let now = history::now_unix();
        let recs = history::in_range(all, self.range, now);
        if all.len() < 2 {
            banner(
                ui,
                p,
                p.accent,
                "ℹ",
                &format!(
                    "History builds up as Flash Health checks this drive{}. Charts appear after a few checks.",
                    if self.s.refresh_mins > 0 {
                        format!(" (every {} min)", self.s.refresh_mins)
                    } else {
                        String::new()
                    }
                ),
            );
            ui.add_space(10.0);
        }
        let celsius = self.s.celsius;

        // Summary cards.
        let projection = history::life_projection(all);
        let wpd = history::writes_per_day(&recs, self.offset);
        let temps: Vec<i32> = recs.iter().filter_map(|r| r.temp).collect();
        let warn_first = recs.first().map(|r| r.warn_count).unwrap_or(0);
        let warn_last = recs.last().map(|r| r.warn_count).unwrap_or(0);

        ui.columns(4, |cols| {
            let card = |ui: &mut Ui, title: &str, value: String, value_col: Color32, sub: String| {
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.set_min_height(84.0);
                    section_title(ui, p, title);
                    ui.label(RichText::new(value).font(theme::bold(24.0)).color(value_col));
                    ui.label(RichText::new(sub).size(11.5).color(p.text_dim));
                });
            };
            // 1: life / age
            if d.life_percent.is_some() {
                match projection {
                    Some((per_day, days_left)) => card(
                        &mut cols[0],
                        "ESTIMATED LIFE LEFT",
                        if days_left > 365.0 * 1.5 {
                            format!("~ {:.1} years", days_left / 365.0)
                        } else {
                            format!("~ {:.0} days", days_left)
                        },
                        if days_left > 365.0 { p.good } else { p.caution },
                        format!("At your current use (1% every {:.0} days)", 1.0 / per_day),
                    ),
                    None => card(
                        &mut cols[0],
                        "ESTIMATED LIFE LEFT",
                        format!("{}% left", d.life_percent.unwrap_or(0)),
                        p.text,
                        "Not enough wear logged yet for an estimate".into(),
                    ),
                }
            } else {
                card(
                    &mut cols[0],
                    "AGE",
                    d.power_on_hours.map(disk::format_hours).unwrap_or_else(|| "--".into()),
                    p.text,
                    "Total power-on time".into(),
                );
            }
            // 2: written per day
            let days = wpd.len().max(1) as u64;
            let total: u64 = wpd.iter().map(|x| x.1).sum();
            if d.host_writes_gb.is_some() && !wpd.is_empty() {
                card(
                    &mut cols[1],
                    "WRITTEN PER DAY",
                    disk::format_gb(total / days),
                    p.text,
                    format!(
                        "{} average · {} in this range",
                        self.range.label(),
                        disk::format_gb(total)
                    ),
                );
            } else {
                card(
                    &mut cols[1],
                    "WRITTEN PER DAY",
                    "--".into(),
                    p.text_dim,
                    "This drive doesn't report host writes".into(),
                );
            }
            // 3: temperature range
            if let (Some(mn), Some(mx)) = (temps.iter().min(), temps.iter().max()) {
                let avg = temps.iter().sum::<i32>() as f32 / temps.len() as f32;
                let over = temps.iter().filter(|t| **t >= d.temp_warn_c).count();
                card(
                    &mut cols[2],
                    "TEMPERATURE RANGE",
                    format!(
                        "{} – {}",
                        disk::format_temp(*mn, celsius).replace(" °C", "").replace(" °F", ""),
                        disk::format_temp(*mx, celsius)
                    ),
                    if over > 0 { p.caution } else { p.text },
                    if over > 0 {
                        format!(
                            "Average {} · above warning {} time{}",
                            disk::format_temp(avg.round() as i32, celsius),
                            over,
                            if over == 1 { "" } else { "s" }
                        )
                    } else {
                        format!(
                            "Average {} · never reached warning",
                            disk::format_temp(avg.round() as i32, celsius)
                        )
                    },
                );
            } else {
                card(
                    &mut cols[2],
                    "TEMPERATURE RANGE",
                    "--".into(),
                    p.text_dim,
                    "No readings in this range".into(),
                );
            }
            // 4: warning signs
            let diff = warn_last as i64 - warn_first as i64;
            card(
                &mut cols[3],
                "WARNING SIGNS",
                if diff > 0 {
                    format!("+{}", diff)
                } else {
                    "No change".into()
                },
                if diff > 0 { p.caution } else { p.good },
                if d.protocol == Protocol::Nvme {
                    format!("Media errors: {}", warn_last)
                } else {
                    format!("Reallocated / pending / uncorrectable: {}", warn_last)
                },
            );
        });

        ui.add_space(12.0);

        // Temperature chart.
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                section_title(ui, p, &format!("TEMPERATURE · {}", self.range.label().to_uppercase()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("- - warning {}", disk::format_temp(d.temp_warn_c, celsius)))
                            .size(11.5)
                            .color(p.caution),
                    );
                    ui.label(
                        RichText::new(if self.range == Range::Day {
                            "━ readings"
                        } else {
                            "━ daily average   ▮ min–max"
                        })
                        .size(11.5)
                        .color(p.accent2),
                    );
                });
            });
            let series = history::temp_series(&recs, self.range, self.offset);
            temp_chart(ui, p, &series, d.temp_warn_c, 170.0);
            ui.horizontal(|ui| {
                let start = series
                    .first()
                    .map(|x| history::format_when(x.t, now, self.offset))
                    .unwrap_or_default();
                ui.label(RichText::new(start).size(11.0).color(p.text_dim));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new("Now").size(11.0).color(p.text_dim));
                });
            });
        });

        ui.add_space(12.0);

        ui.columns(2, |cols| {
            card_frame(p).show(&mut cols[0], |ui| {
                ui.set_min_width(ui.available_width());
                section_title(ui, p, "DATA WRITTEN PER DAY");
                bar_chart(ui, p, &wpd, 120.0);
                if let Some(best) = wpd.iter().max_by_key(|x| x.1) {
                    let (_, m, dd) = history::civil_from_days(best.0);
                    const M: [&str; 12] = [
                        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
                    ];
                    ui.label(
                        RichText::new(format!(
                            "Busiest day: {} ({} {})",
                            disk::format_gb(best.1),
                            dd,
                            M[(m - 1) as usize]
                        ))
                        .size(11.5)
                        .color(p.text_dim),
                    );
                }
            });
            card_frame(p).show(&mut cols[1], |ui| {
                ui.set_min_width(ui.available_width());
                section_title(ui, p, "LIFE LEFT · WITH PROJECTION");
                life_chart(ui, p, all, projection, now, self.offset, 120.0);
            });
        });

        ui.add_space(12.0);

        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            section_title(ui, p, "CHANGES LOGGED");
            ui.add_space(4.0);
            let changes = history::changes(&recs);
            if changes.is_empty() {
                ui.label(
                    RichText::new("Nothing changed in this range.")
                        .size(12.5)
                        .color(p.text_dim),
                );
            }
            for c in changes.iter().take(40) {
                let w = ui.available_width();
                let (r, _) = ui.allocate_exact_size(egui::vec2(w, 30.0), Sense::hover());
                let painter = ui.painter();
                painter.line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, p.track));
                painter.text(
                    Pos2::new(r.left(), r.center().y),
                    Align2::LEFT_CENTER,
                    history::format_when(c.t, now, self.offset),
                    theme::regular(12.5),
                    p.text_dim,
                );
                painter.text(
                    Pos2::new(r.left() + 130.0, r.center().y),
                    Align2::LEFT_CENTER,
                    &c.what,
                    theme::regular(13.0),
                    p.text,
                );
                painter.text(
                    Pos2::new(r.right(), r.center().y),
                    Align2::RIGHT_CENTER,
                    &c.change,
                    theme::bold(13.0),
                    if c.bad { p.caution } else { p.text },
                );
            }
        });
        ui.add_space(8.0);
    }

    // --- Drive: Self-test tab ---------------------------------------------------

    fn selftest_tab(&self, ui: &mut Ui, p: &Palette, d: &Disk, st: Option<&selftest::Status>, acts: &mut Vec<Action>) {
        banner(
            ui,
            p,
            p.accent,
            "ℹ",
            "The drive tests itself in the background. Your files are not changed and you can keep using the PC, though the drive may be slower while an extended test runs.",
        );
        ui.add_space(12.0);
        let Some(st) = st else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Reading self-test information…").color(p.text_dim));
            });
            return;
        };
        if let Some(note) = &st.note {
            banner(ui, p, p.unknown, "ℹ", note);
            ui.add_space(10.0);
        } else if !st.supported {
            banner(
                ui,
                p,
                p.unknown,
                "ℹ",
                "This drive doesn't support self-tests that Windows can start.",
            );
            ui.add_space(10.0);
        }
        let can_start = st.supported && st.running.is_none() && !self.test_busy && d.smart_available;

        ui.columns(2, |cols| {
            for (i, kind) in [TestKind::Short, TestKind::Extended].into_iter().enumerate() {
                let running_this = st.running == Some(kind);
                let frame = if running_this {
                    card_frame(p).stroke(Stroke::new(1.0, p.accent))
                } else {
                    card_frame(p)
                };
                frame.show(&mut cols[i], |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.set_min_height(150.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{} test", kind.label()))
                                .font(theme::bold(16.0))
                                .color(p.text),
                        );
                        if running_this {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let _ = pill(ui, "RUNNING", p.accent, p.accent_soft, 10.5);
                            });
                        }
                    });
                    let desc = match kind {
                        TestKind::Short => "Quick check of the drive's electronics, heads and a sample of the surface.",
                        TestKind::Extended => "Reads the whole surface. The best way to confirm a warning.",
                    };
                    ui.label(RichText::new(desc).size(12.5).color(p.text_dim));
                    let mins = match kind {
                        TestKind::Short => st.short_minutes,
                        TestKind::Extended => st.extended_minutes,
                    };
                    if let Some(m) = mins {
                        ui.label(
                            RichText::new(format!("Takes about {}", selftest::format_minutes(m)))
                                .size(12.5)
                                .color(p.text),
                        );
                    }
                    ui.add_space(4.0);
                    if running_this {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{}% done", st.percent_done))
                                    .font(theme::bold(12.5))
                                    .color(p.text),
                            );
                            if let Some(m) = mins {
                                let left = (m as f32 * (100 - st.percent_done.min(100)) as f32 / 100.0).round() as u32;
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!("about {} left", selftest::format_minutes(left)))
                                            .size(12.0)
                                            .color(p.text_dim),
                                    );
                                });
                            }
                        });
                        let w = ui.available_width();
                        let (bar, _) = ui.allocate_exact_size(egui::vec2(w, 8.0), Sense::hover());
                        ui.painter().rect_filled(bar, Rounding::same(4.0), p.track);
                        let mut fr = bar;
                        fr.set_width((bar.width() * st.percent_done as f32 / 100.0).max(8.0));
                        ui.painter().rect_filled(fr, Rounding::same(4.0), p.accent);
                        ui.add_space(4.0);
                        let cancel = egui::Button::new(RichText::new("Cancel test").size(13.0).color(p.bad))
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::new(1.0, p.bad))
                            .rounding(Rounding::same(9.0))
                            .min_size(egui::vec2(34.0, 32.0));
                        if ui.add_enabled(!self.test_busy, cancel).clicked() {
                            acts.push(Action::AbortTest);
                        }
                    } else {
                        let start = egui::Button::new(
                            RichText::new(format!("Start {} test", kind.label().to_lowercase()))
                                .size(13.0)
                                .color(if can_start { Color32::WHITE } else { p.text_dim }),
                        )
                        .fill(if can_start { p.accent } else { p.track })
                        .stroke(Stroke::NONE)
                        .rounding(Rounding::same(9.0))
                        .min_size(egui::vec2(34.0, 32.0));
                        if ui.add_enabled(can_start, start).clicked() {
                            acts.push(Action::StartTest(kind));
                        }
                    }
                });
            }
        });

        ui.add_space(12.0);
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            section_title(ui, p, "SELF-TEST LOG (STORED ON THE DRIVE)");
            ui.add_space(4.0);
            if st.log.is_empty() {
                ui.label(
                    RichText::new("No tests have been run on this drive yet.")
                        .size(12.5)
                        .color(p.text_dim),
                );
                return;
            }
            let w = ui.available_width();
            let (hr, _) = ui.allocate_exact_size(egui::vec2(w, 24.0), Sense::hover());
            let cols_x = [0.0, 0.06, 0.20, 0.82];
            let heads = ["#", "Type", "Result", "At power-on hour"];
            for (k, h) in heads.iter().enumerate() {
                let x = hr.left() + w * cols_x[k];
                let (pos, al) = if k == 3 {
                    (hr.right(), Align2::RIGHT_CENTER)
                } else {
                    (x, Align2::LEFT_CENTER)
                };
                ui.painter()
                    .text(Pos2::new(pos, hr.center().y), al, *h, theme::bold(11.0), p.text_dim);
            }
            for (n, e) in st.log.iter().enumerate() {
                let (r, _) = ui.allocate_exact_size(egui::vec2(w, 30.0), Sense::hover());
                let painter = ui.painter();
                painter.line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, p.track));
                let col = match e.outcome {
                    Outcome::Passed => p.good,
                    Outcome::Failed => p.bad,
                    Outcome::Aborted => p.caution,
                    Outcome::Running => p.accent,
                };
                let y = r.center().y;
                painter.text(
                    Pos2::new(r.left() + w * cols_x[0], y),
                    Align2::LEFT_CENTER,
                    (n + 1).to_string(),
                    theme::regular(12.5),
                    p.text_dim,
                );
                painter.text(
                    Pos2::new(r.left() + w * cols_x[1], y),
                    Align2::LEFT_CENTER,
                    &e.kind,
                    theme::regular(13.0),
                    p.text,
                );
                painter.circle_filled(Pos2::new(r.left() + w * cols_x[2] + 4.0, y), 4.0, col);
                painter.text(
                    Pos2::new(r.left() + w * cols_x[2] + 14.0, y),
                    Align2::LEFT_CENTER,
                    &e.result,
                    theme::bold(13.0),
                    col,
                );
                let hours = if e.hours > 0 {
                    disk::group_digits(e.hours as u128)
                } else {
                    "–".into()
                };
                painter.text(
                    Pos2::new(r.right(), y),
                    Align2::RIGHT_CENTER,
                    hours,
                    theme::regular(13.0),
                    p.text,
                );
            }
        });
    }

    // --- Settings ---------------------------------------------------------------

    fn settings_view(&self, ui: &mut Ui, p: &Palette, acts: &mut Vec<Action>, s: &mut Settings) {
        ui.add_space(4.0);
        ui.columns(2, |cols| {
            // Left column.
            {
                let ui = &mut cols[0];
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    section_title(ui, p, "APPEARANCE");
                    setting_row(ui, p, "Theme", "Auto follows your Windows setting", false, |ui| {
                        segmented(
                            ui,
                            p,
                            &mut s.theme,
                            &[
                                (ThemeMode::Light, "Light"),
                                (ThemeMode::Dark, "Dark"),
                                (ThemeMode::System, "Auto"),
                            ],
                        );
                    });
                    let pct = (s.ui_scale * 100.0).round() as i32;
                    setting_row(
                        ui,
                        p,
                        "Interface size",
                        "Makes text and controls bigger or smaller (Ctrl + / Ctrl − also work)",
                        false,
                        |ui| {
                            if icon_button(ui, p, "+").on_hover_text("Bigger").clicked() {
                                s.ui_scale = ((s.ui_scale * 10.0).round() / 10.0 + 0.1).min(1.6);
                            }
                            ui.label(RichText::new(format!("{}%", pct)).font(theme::bold(13.5)).color(p.text));
                            if icon_button(ui, p, "−").on_hover_text("Smaller").clicked() {
                                s.ui_scale = ((s.ui_scale * 10.0).round() / 10.0 - 0.1).max(0.8);
                            }
                            if pct != 100
                                && ui
                                    .add(
                                        egui::Button::new(RichText::new("Reset").size(12.0).color(p.accent))
                                            .frame(false),
                                    )
                                    .clicked()
                            {
                                s.ui_scale = 1.0;
                            }
                        },
                    );
                    setting_row(ui, p, "Temperature unit", "", false, |ui| {
                        segmented(ui, p, &mut s.celsius, &[(true, "°C"), (false, "°F")]);
                    });
                });
                ui.add_space(14.0);
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    section_title(ui, p, "STARTUP & TRAY");
                    let busy = if self.autostart_busy { " (updating…)" } else { "" };
                    let desc = format!("Opens with admin rights and no UAC prompt when you sign in{}", busy);
                    setting_row(ui, p, "Start with Windows", &desc, false, |ui| {
                        toggle(ui, p, &mut s.start_with_windows, !self.autostart_busy && !self.demo);
                    });
                    if let Some(actual) = self.autostart_actual {
                        if actual != s.start_with_windows && !self.autostart_busy {
                            ui.label(
                                RichText::new("The Windows task doesn't match this setting. Toggle it to fix.")
                                    .size(11.5)
                                    .color(p.caution),
                            );
                        }
                    }
                    setting_row(
                        ui,
                        p,
                        "Show in system tray",
                        "Keep checking drives in the background",
                        false,
                        |ui| {
                            toggle(ui, p, &mut s.tray, true);
                        },
                    );
                    setting_row(
                        ui,
                        p,
                        "Close button minimises to tray",
                        "Use Exit in the tray menu to quit fully",
                        false,
                        |ui| {
                            let en = s.tray || s.notify;
                            toggle(ui, p, &mut s.close_to_tray, en);
                        },
                    );
                    setting_row(
                        ui,
                        p,
                        "Start minimised",
                        "When Windows starts Flash Health, open straight to the tray",
                        false,
                        |ui| {
                            toggle(ui, p, &mut s.start_minimized, true);
                        },
                    );
                });
                ui.add_space(14.0);
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    section_title(ui, p, "NOTIFICATIONS");
                    setting_row(
                        ui,
                        p,
                        "Enable notifications",
                        "Windows pop-ups from Flash Health (they use the tray icon)",
                        false,
                        |ui| {
                            toggle(ui, p, &mut s.notify, true);
                        },
                    );
                    let en = s.notify;
                    setting_row(
                        ui,
                        p,
                        "Health changes",
                        "A drive goes from Good to Caution or Bad",
                        true,
                        |ui| {
                            toggle(ui, p, &mut s.notify_health, en);
                        },
                    );
                    setting_row(
                        ui,
                        p,
                        "Temperature warnings",
                        "A drive goes above its warning temperature",
                        true,
                        |ui| {
                            toggle(ui, p, &mut s.notify_temp, en);
                        },
                    );
                    setting_row(
                        ui,
                        p,
                        "Warning counts rise",
                        "Reallocated, pending or uncorrectable sectors go up",
                        true,
                        |ui| {
                            toggle(ui, p, &mut s.notify_count, en);
                        },
                    );
                    setting_row(
                        ui,
                        p,
                        "Self-test finished",
                        "Result of short or extended tests",
                        true,
                        |ui| {
                            toggle(ui, p, &mut s.notify_test, en);
                        },
                    );
                    setting_row(
                        ui,
                        p,
                        "Play a sound",
                        "Uses the Windows notification sound",
                        true,
                        |ui| {
                            toggle(ui, p, &mut s.notify_sound, en);
                        },
                    );
                });
                ui.add_space(14.0);
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    section_title(ui, p, "MONITORING & HISTORY");
                    setting_row(
                        ui,
                        p,
                        "Check drives every",
                        "Also how often history is logged",
                        false,
                        |ui| {
                            let label = match s.refresh_mins {
                                0 => "Manual only".to_string(),
                                60 => "Hour".to_string(),
                                m => format!("{} minutes", m),
                            };
                            egui::ComboBox::from_id_salt("refresh")
                                .selected_text(label)
                                .width(130.0)
                                .show_ui(ui, |ui| {
                                    for (v, t) in [
                                        (1u32, "1 minute"),
                                        (5, "5 minutes"),
                                        (10, "10 minutes"),
                                        (30, "30 minutes"),
                                        (60, "Hour"),
                                        (0, "Manual only"),
                                    ] {
                                        ui.selectable_value(&mut s.refresh_mins, v, t);
                                    }
                                });
                        },
                    );
                    setting_row(
                        ui,
                        p,
                        "Keep history for",
                        "About 2 MB per drive per year at 5-minute checks",
                        false,
                        |ui| {
                            let label = match s.history_days {
                                0 => "Forever".to_string(),
                                30 => "30 days".to_string(),
                                90 => "90 days".to_string(),
                                365 => "1 year".to_string(),
                                730 => "2 years".to_string(),
                                d => format!("{} days", d),
                            };
                            egui::ComboBox::from_id_salt("keep")
                                .selected_text(label)
                                .width(130.0)
                                .show_ui(ui, |ui| {
                                    for (v, t) in [
                                        (30u32, "30 days"),
                                        (90, "90 days"),
                                        (365, "1 year"),
                                        (730, "2 years"),
                                        (0, "Forever"),
                                    ] {
                                        ui.selectable_value(&mut s.history_days, v, t);
                                    }
                                });
                        },
                    );
                    let dir = history::default_dir()
                        .map(|d| d.display().to_string())
                        .unwrap_or_default();
                    setting_row(ui, p, "History files", &dir, false, |ui| {
                        let confirm = self
                            .clear_confirm
                            .map(|t| t.elapsed() < Duration::from_secs(4))
                            .unwrap_or(false);
                        let clear = egui::Button::new(
                            RichText::new(if confirm {
                                "Click again to clear"
                            } else {
                                "Clear history"
                            })
                            .size(12.5)
                            .color(p.bad),
                        )
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::new(1.0, p.bad))
                        .rounding(Rounding::same(8.0));
                        if ui.add(clear).clicked() {
                            acts.push(Action::ClearHistory);
                        }
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Open folder").size(12.5).color(p.accent)).frame(false),
                            )
                            .clicked()
                        {
                            acts.push(Action::OpenHistoryFolder);
                        }
                    });
                });
                ui.add_space(14.0);
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    section_title(ui, p, "ABOUT");
                    ui.horizontal(|ui| {
                        ui.add(egui::Image::new(egui::load::SizedTexture::new(
                            self.logo.id(),
                            egui::vec2(44.0, 44.0),
                        )));
                        ui.vertical(|ui| {
                            ui.set_max_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("Flash Health {}", env!("CARGO_PKG_VERSION")))
                                        .font(theme::bold(14.0))
                                        .color(p.text),
                                );
                                self.update_pill(ui, p, acts);
                            });
                            ui.add(
                                egui::Label::new(
                                    RichText::new(
                                        "S.M.A.R.T. interpretation based on CrystalDiskInfo by hiyohiyo (MIT License).",
                                    )
                                    .size(12.0)
                                    .color(p.text_dim),
                                )
                                .wrap(),
                            );
                        });
                    });
                    ui.add_space(8.0);
                    setting_row(
                        ui,
                        p,
                        "Check for updates on launch",
                        "Looks for a newer release on GitHub each time Flash Health starts",
                        false,
                        |ui| {
                            toggle(ui, p, &mut s.check_updates, true);
                        },
                    );
                    let status = match &self.update {
                        UpdateState::Idle => "Not checked yet".to_string(),
                        UpdateState::Checking => "Checking GitHub…".to_string(),
                        UpdateState::UpToDate => "You have the latest version".to_string(),
                        UpdateState::Available(r) => format!("Version {} is available", r.version),
                        UpdateState::Downloading(r) => format!("Downloading version {}…", r.version),
                        UpdateState::Failed(e) => e.clone(),
                    };
                    setting_row(ui, p, "Updates", &status, false, |ui| {
                        let busy = matches!(self.update, UpdateState::Checking | UpdateState::Downloading(_));
                        if let UpdateState::Available(_) = self.update {
                            if primary_button(ui, p, "Update").clicked() {
                                acts.push(Action::ShowUpdate(true));
                            }
                        } else if ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(RichText::new("Check now").size(13.0).color(p.text))
                                    .fill(p.card)
                                    .stroke(Stroke::new(1.0, p.border))
                                    .rounding(Rounding::same(8.0))
                                    .min_size(egui::vec2(96.0, 30.0)),
                            )
                            .clicked()
                        {
                            acts.push(Action::CheckUpdates);
                        }
                    });
                    setting_row(ui, p, "Releases", "Every version and its notes on GitHub", false, |ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Open on GitHub ↗").size(13.0).color(p.accent))
                                    .frame(false),
                            )
                            .clicked()
                        {
                            acts.push(Action::OpenUrl(update::releases_url()));
                        }
                    });
                    setting_row(
                        ui,
                        p,
                        "Command line",
                        "FlashHealth.exe /report <file> [/format txt|html|pdf|csv|history] [/drive <n>]",
                        false,
                        |ui| {
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("Copy").size(13.0).color(p.accent)).frame(false),
                                )
                                .on_hover_text("Copy the example command")
                                .clicked()
                            {
                                ui.ctx().output_mut(|o| {
                                    o.copied_text = "FlashHealth.exe /report \"%USERPROFILE%\\Documents\\Flash Health report.html\"".into()
                                });
                            }
                        },
                    );
                });
            }

            // Right column.
            {
                let ui = &mut cols[1];
                self.sensor_settings(ui, p, acts, s);
                ui.add_space(14.0);
                card_frame(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    section_title(ui, p, "DRIVE THRESHOLDS");
                    if self.disks.is_empty() {
                        ui.label(RichText::new("No drives found yet.").color(p.text_dim));
                        return;
                    }
                    let idx = self.threshold_drive.min(self.disks.len() - 1);
                    let d = &self.disks[idx];
                    let key = d.key();
                    setting_row(ui, p, "Drive", "", false, |ui| {
                        egui::ComboBox::from_id_salt("thr-drive")
                            .selected_text(truncate(&format!("{} (Disk {})", d.model, d.index), 34))
                            .width(250.0)
                            .show_ui(ui, |ui| {
                                for (i, x) in self.disks.iter().enumerate() {
                                    if ui
                                        .selectable_label(i == idx, format!("{} (Disk {})", x.model, x.index))
                                        .clicked()
                                    {
                                        acts.push(Action::PickThresholdDrive(i));
                                    }
                                }
                            });
                    });
                    let mut o = s.override_for(&key);
                    let default_warn = if d.is_ssd {
                        if d.protocol == Protocol::Nvme {
                            d.temp_warn_c
                        } else {
                            60
                        }
                    } else {
                        50
                    };
                    let default_crit = if d.is_ssd {
                        if d.protocol == Protocol::Nvme {
                            d.temp_crit_c
                        } else {
                            70
                        }
                    } else {
                        55
                    };
                    let unit = if s.celsius { " °C" } else { " °F" };
                    let to_disp = |c: i32| if s.celsius { c } else { c * 9 / 5 + 32 };
                    let from_disp = |v: i32| {
                        if s.celsius {
                            v
                        } else {
                            ((v - 32) as f32 * 5.0 / 9.0).round() as i32
                        }
                    };

                    let mut warn = to_disp(o.temp_warn.unwrap_or(default_warn));
                    setting_row(
                        ui,
                        p,
                        "Temperature warning",
                        &if o.temp_warn.is_some() {
                            "Custom".to_string()
                        } else {
                            format!("Default {}{}", to_disp(default_warn), unit)
                        },
                        false,
                        |ui| {
                            ui.add(
                                egui::DragValue::new(&mut warn)
                                    .range(to_disp(25)..=to_disp(95))
                                    .suffix(unit)
                                    .speed(0.2),
                            );
                        },
                    );
                    if from_disp(warn) != o.temp_warn.unwrap_or(default_warn) {
                        o.temp_warn = Some(from_disp(warn));
                    }
                    let mut crit = to_disp(o.temp_crit.unwrap_or(default_crit));
                    setting_row(
                        ui,
                        p,
                        "Temperature critical",
                        &if o.temp_crit.is_some() {
                            "Custom".to_string()
                        } else {
                            format!("Default {}{}", to_disp(default_crit), unit)
                        },
                        false,
                        |ui| {
                            ui.add(
                                egui::DragValue::new(&mut crit)
                                    .range(to_disp(30)..=to_disp(110))
                                    .suffix(unit)
                                    .speed(0.2),
                            );
                        },
                    );
                    if from_disp(crit) != o.temp_crit.unwrap_or(default_crit) {
                        o.temp_crit = Some(from_disp(crit));
                    }
                    if d.protocol != Protocol::Nvme && !d.is_ssd {
                        let mut sectors = o.sector_caution.unwrap_or(1);
                        setting_row(
                            ui,
                            p,
                            "Sectors before Caution",
                            "Reallocated, pending or uncorrectable sectors (default 1)",
                            false,
                            |ui| {
                                ui.add(
                                    egui::DragValue::new(&mut sectors)
                                        .range(1..=10_000u64)
                                        .suffix(" sectors")
                                        .speed(0.2),
                                );
                            },
                        );
                        if sectors != o.sector_caution.unwrap_or(1) {
                            o.sector_caution = Some(sectors);
                        }
                    }
                    setting_row(
                        ui,
                        p,
                        "Ignore this drive",
                        "Leave it out of the tray colour and notifications",
                        false,
                        |ui| {
                            toggle(ui, p, &mut o.ignore, true);
                        },
                    );
                    ui.horizontal(|ui| {
                        if !o.is_default() {
                            ui.label(
                                RichText::new("Custom values set for this drive")
                                    .size(12.0)
                                    .color(p.caution),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Reset to defaults").size(12.5).color(p.accent),
                                        )
                                        .frame(false),
                                    )
                                    .clicked()
                                {
                                    o = Default::default();
                                }
                            });
                        }
                    });
                    if o != s.override_for(&key) {
                        if o.is_default() {
                            s.overrides.remove(&key);
                        } else {
                            s.overrides.insert(key.clone(), o);
                        }
                    }
                });
            }
        });
        ui.add_space(8.0);
    }

    /// Small "1.1.3 available" pill shown next to the version number.
    fn update_pill(&self, ui: &mut Ui, p: &Palette, acts: &mut Vec<Action>) {
        let text = match &self.update {
            UpdateState::Available(r) => format!("↑ {} available", r.version),
            UpdateState::Downloading(_) => "Downloading…".to_string(),
            _ => return,
        };
        let resp = pill(ui, &text, Color32::WHITE, p.accent, 11.0);
        let resp = ui
            .interact(resp.rect, ui.id().with("update-pill"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("A newer version of Flash Health is on GitHub");
        if resp.clicked() {
            acts.push(Action::ShowUpdate(true));
        }
    }

    fn update_window(&self, ctx: &egui::Context, p: &Palette, acts: &mut Vec<Action>) {
        if !self.show_update {
            return;
        }
        let rel = match &self.update {
            UpdateState::Available(r) | UpdateState::Downloading(r) => r.clone(),
            _ => return,
        };
        let downloading = matches!(self.update, UpdateState::Downloading(_));
        egui::Window::new("Update")
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(400.0)
            .frame(card_frame(p).inner_margin(egui::Margin::same(24.0)))
            .show(ctx, |ui| {
                ui.set_width(360.0);
                ui.horizontal(|ui| {
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                        self.logo.id(),
                        egui::vec2(48.0, 48.0),
                    )));
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Update available").font(theme::bold(20.0)).color(p.text));
                        ui.label(
                            RichText::new(format!(
                                "Version {}  →  {}",
                                env!("CARGO_PKG_VERSION"),
                                rel.version
                            ))
                            .size(13.0)
                            .color(p.text_dim),
                        );
                    });
                });
                ui.add_space(12.0);
                let body = if rel.setup_url.is_some() {
                    "Flash Health will download the new setup, close, and update itself. Your settings and history are kept."
                } else {
                    "This release has no installer attached. Open the release page to download it."
                };
                ui.add(egui::Label::new(RichText::new(body).size(13.0).color(p.text)).wrap());
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    let label = if downloading {
                        "Downloading…"
                    } else if rel.setup_url.is_some() {
                        "Download and install"
                    } else {
                        "Open release page"
                    };
                    if ui
                        .add_enabled(
                            !downloading,
                            egui::Button::new(RichText::new(label).size(13.5).color(Color32::WHITE).strong())
                                .fill(p.accent)
                                .stroke(Stroke::NONE)
                                .rounding(Rounding::same(9.0))
                                .min_size(egui::vec2(34.0, 34.0)),
                        )
                        .clicked()
                    {
                        acts.push(Action::InstallUpdate);
                    }
                    if downloading {
                        ui.spinner();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !downloading,
                                egui::Button::new(RichText::new("Later").size(13.5).color(p.text))
                                    .fill(p.card)
                                    .stroke(Stroke::new(1.0, p.border))
                                    .rounding(Rounding::same(9.0))
                                    .min_size(egui::vec2(34.0, 34.0)),
                            )
                            .clicked()
                        {
                            acts.push(Action::ShowUpdate(false));
                        }
                        if ui
                            .add(
                                egui::Button::new(RichText::new("What's new ↗").size(13.0).color(p.accent))
                                    .frame(false),
                            )
                            .clicked()
                        {
                            acts.push(Action::OpenUrl(rel.page.clone()));
                        }
                    });
                });
            });
    }

    fn about_window(&self, ctx: &egui::Context, p: &Palette, acts: &mut Vec<Action>) {
        if !self.show_about {
            return;
        }
        let mut open = true;
        egui::Window::new("About")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(380.0)
            .frame(card_frame(p).inner_margin(egui::Margin::same(24.0)))
            .show(ctx, |ui| {
                ui.set_width(330.0);
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                        self.logo.id(),
                        egui::vec2(84.0, 84.0),
                    )));
                    ui.add_space(6.0);
                    ui.label(RichText::new("Flash Health").font(theme::bold(24.0)).color(p.text));
                    ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).color(p.text_dim));
                    if matches!(self.update, UpdateState::Available(_) | UpdateState::Downloading(_)) {
                        ui.add_space(4.0);
                        self.update_pill(ui, p, acts);
                    }
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(
                            "Monitors the health and temperature of your SATA, NVMe and USB drives using S.M.A.R.T.",
                        )
                        .size(13.0)
                        .color(p.text),
                    );
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("S.M.A.R.T. interpretation based on CrystalDiskInfo by hiyohiyo (MIT License).")
                            .size(11.5)
                            .color(p.text_dim),
                    );
                    ui.add_space(14.0);
                    if primary_button(ui, p, "Close").clicked() {
                        acts.push(Action::ShowAbout(false));
                    }
                });
            });
        if !open {
            acts.push(Action::ShowAbout(false));
        }
    }

    fn draw_toast(&self, ctx: &egui::Context, p: &Palette, acts: &mut Vec<Action>) {
        let Some((msg, _at, file)) = &self.toast else { return };
        ctx.request_repaint_after(Duration::from_millis(500));
        egui::Area::new(egui::Id::new("toast"))
            .anchor(Align2::CENTER_BOTTOM, [0.0, -28.0])
            .interactable(file.is_some())
            .show(ctx, |ui| {
                let (bg, fg) = if p.dark {
                    (Color32::from_rgb(0xE8, 0xEC, 0xF3), p.bg)
                } else {
                    (Color32::from_rgb(0x0F, 0x17, 0x2A), Color32::WHITE)
                };
                egui::Frame::none()
                    .fill(bg)
                    .rounding(Rounding::same(10.0))
                    .inner_margin(egui::Margin::symmetric(16.0, 10.0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("✔  {}", msg)).size(13.5).color(fg));
                            if let Some(f) = file {
                                ui.add_space(8.0);
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Show in folder").font(theme::bold(13.0)).color(p.accent),
                                        )
                                        .frame(false),
                                    )
                                    .clicked()
                                {
                                    acts.push(Action::RevealFile(f.clone()));
                                }
                            }
                        });
                    });
            });
    }
}

// ---------------------------------------------------------------------------
// Widgets
// ---------------------------------------------------------------------------

/// Sidebar navigation entry (Overview / Settings). Returns true when clicked.
fn nav_item(ui: &mut Ui, p: &Palette, icon: &str, label: &str, badge: Option<&str>, active: bool) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 38.0), Sense::click());
    let painter = ui.painter();
    let fill = if active {
        p.accent_soft
    } else if resp.hovered() {
        p.side_hover
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if active {
        Stroke::new(1.0, p.accent)
    } else {
        Stroke::NONE
    };
    painter.rect(rect, Rounding::same(10.0), fill, stroke);
    painter.text(
        Pos2::new(rect.left() + 18.0, rect.center().y),
        Align2::CENTER_CENTER,
        icon,
        theme::regular(15.0),
        p.text,
    );
    painter.text(
        Pos2::new(rect.left() + 34.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::bold(13.5),
        p.text,
    );
    if let Some(b) = badge {
        let galley = painter.layout_no_wrap(b.to_string(), theme::bold(11.0), p.caution);
        let size = galley.size() + egui::vec2(16.0, 4.0);
        let r = Rect::from_min_size(
            Pos2::new(rect.right() - 8.0 - size.x, rect.center().y - size.y / 2.0),
            size,
        );
        painter.rect_filled(r, Rounding::same(size.y / 2.0), p.soft(p.caution));
        painter.galley(r.min + egui::vec2(8.0, 2.0), galley, p.caution);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Sidebar entry with a second line and a status dot (the System page).
fn nav_item_sub(ui: &mut Ui, p: &Palette, icon: &str, label: &str, sub: &str, dot: Color32, active: bool) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 46.0), Sense::click());
    let painter = ui.painter();
    let fill = if active {
        p.accent_soft
    } else if resp.hovered() {
        p.side_hover
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if active { Stroke::new(1.0, p.accent) } else { Stroke::NONE };
    painter.rect(rect, Rounding::same(10.0), fill, stroke);
    painter.text(
        Pos2::new(rect.left() + 18.0, rect.center().y),
        Align2::CENTER_CENTER,
        icon,
        theme::regular(15.0),
        p.text,
    );
    painter.text(
        Pos2::new(rect.left() + 34.0, rect.center().y - 8.0),
        Align2::LEFT_CENTER,
        label,
        theme::bold(13.5),
        p.text,
    );
    painter.text(
        Pos2::new(rect.left() + 34.0, rect.center().y + 9.0),
        Align2::LEFT_CENTER,
        sub,
        theme::regular(11.5),
        p.side_dim,
    );
    painter.circle_filled(Pos2::new(rect.right() - 16.0, rect.center().y), 4.0, dot);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// One drive tile on the Overview screen. Clicking opens the drive (and
/// jumps to its warnings when it has any).
fn overview_tile(ui: &mut Ui, p: &Palette, d: &Disk, i: usize, celsius: bool) -> Option<Action> {
    let issues = d.issue_count();
    let border = if matches!(d.health, Health::Caution | Health::Bad) {
        let c = p.health(d.health);
        Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 140)
    } else {
        p.border
    };
    let resp = card_frame(p).stroke(Stroke::new(1.0, border)).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            let (frac, center) = ring_values(d);
            ring(ui, p, 58.0, 6.0, frac, p.health(d.health), &center, "");
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(truncate(&d.model, 26))
                        .font(theme::bold(14.0))
                        .color(p.text),
                );
                let mut sub = format!("{} · {}", disk::format_capacity(d.size_bytes), d.kind_label());
                if !d.location().is_empty() {
                    sub.push_str(&format!(" · {}", d.location()));
                }
                ui.label(RichText::new(truncate(&sub, 40)).size(12.0).color(p.text_dim));
                ui.label(
                    RichText::new(d.health.label())
                        .font(theme::bold(12.0))
                        .color(p.health(d.health)),
                );
            });
        });
        ui.add_space(4.0);
        let w = ui.available_width();
        let (r, _) = ui.allocate_exact_size(egui::vec2(w, 40.0), Sense::hover());
        let painter = ui.painter();
        painter.line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, p.track));
        let ts = d.temp_status();
        let stats = [
            (
                "Temp",
                temp_text(d.temperature_c, celsius),
                if ts == Health::Unknown {
                    p.text_dim
                } else {
                    p.health(ts)
                },
            ),
            (
                "Power-on",
                d.power_on_hours.map(disk::format_hours).unwrap_or_else(|| "--".into()),
                p.text,
            ),
            ("Link", link_short(d), p.text),
        ];
        for (k, (label, value, col)) in stats.iter().enumerate() {
            let x = r.left() + w * (k as f32 / 3.0);
            painter.text(
                Pos2::new(x, r.top() + 8.0),
                Align2::LEFT_TOP,
                *label,
                theme::regular(11.0),
                p.text_dim,
            );
            painter.text(
                Pos2::new(x, r.top() + 22.0),
                Align2::LEFT_TOP,
                truncate(value, 14),
                theme::bold(13.5),
                *col,
            );
        }
        if issues > 0 {
            let first = d
                .attributes
                .iter()
                .find(|a| matches!(a.status, Health::Caution | Health::Bad));
            let text = match first {
                Some(a) if issues == 1 => format!("1 warning: {} ({}) – click to view", a.name, a.raw_display),
                _ => format!("{} warnings – click to view", issues),
            };
            ui.label(RichText::new(text).font(theme::bold(12.5)).color(p.caution));
        }
    });
    let click = ui.interact(resp.response.rect, ui.id().with(("tile", i)), Sense::click());
    if click.hovered() {
        ui.painter()
            .rect_stroke(resp.response.rect, Rounding::same(14.0), Stroke::new(1.0, p.accent));
    }
    if click.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        Some(if issues > 0 {
            Action::ShowIssues(i)
        } else {
            Action::SelectDrive(i)
        })
    } else {
        None
    }
}

/// Compact drive card: two lines, or three for a storage-pool member (the
/// pool gets its own line so it is never cut off). The status badge on the
/// right is its own button: it jumps to the drive's warnings.
fn drive_card(ui: &mut Ui, p: &Palette, d: &Disk, index: usize, selected: bool, celsius: bool) -> CardClick {
    let w = ui.available_width();
    let pool_name = d.pool.as_ref().map(|pl| pl.name.clone());
    let height = if pool_name.is_some() { 72.0 } else { 54.0 };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, height), Sense::click());
    let hc = p.health(d.health);

    let htext = match d.life_percent {
        Some(l) => format!("{} {}%", d.health.label(), l),
        None => d.health.label().to_string(),
    };
    let galley = ui.painter().layout_no_wrap(htext, theme::bold(11.0), hc);
    let pill_size = galley.size() + egui::vec2(16.0, 4.0);
    let pill_rect = Rect::from_min_size(
        Pos2::new(rect.right() - 9.0 - pill_size.x, rect.bottom() - 8.0 - pill_size.y),
        pill_size,
    );
    let pill_resp = ui
        .interact(pill_rect, ui.id().with(("drive-pill", index)), Sense::click())
        .on_hover_text(if d.issue_count() > 0 {
            "Show this drive's warnings"
        } else {
            "Show this drive's S.M.A.R.T. details"
        });

    let painter = ui.painter();
    let hovered = resp.hovered() || pill_resp.hovered();
    let fill = if selected {
        p.accent_soft
    } else if hovered {
        p.side_hover
    } else {
        p.sidebar
    };
    let stroke = if selected {
        Stroke::new(1.0, p.accent)
    } else {
        Stroke::new(1.0, Color32::TRANSPARENT)
    };
    painter.rect(rect, Rounding::same(10.0), fill, stroke);
    painter.circle_filled(Pos2::new(rect.left() + 14.0, rect.top() + 17.0), 4.0, hc);

    let ts = d.temp_status();
    let tc = if ts == Health::Unknown {
        p.side_dim
    } else {
        p.health(ts)
    };
    let x = rect.left() + 26.0;
    painter.text(
        Pos2::new(rect.right() - 10.0, rect.top() + 9.0),
        Align2::RIGHT_TOP,
        temp_text(d.temperature_c, celsius),
        theme::bold(12.5),
        tc,
    );
    painter.text(
        Pos2::new(x, rect.top() + 8.0),
        Align2::LEFT_TOP,
        truncate(&d.model, 24),
        theme::bold(13.0),
        p.text,
    );

    let mut sub = format!("{} · {}", disk::format_capacity(d.size_bytes), d.kind_label());
    if !d.volumes.is_empty() {
        sub.push_str(&format!(" · {}", d.letters()));
    }
    let line2_right = if pool_name.is_some() {
        rect.right() - 10.0
    } else {
        pill_rect.left() - 6.0
    };
    let line_chars = |right: f32| ((right - x) / 6.2).max(8.0) as usize;
    painter.text(
        Pos2::new(x, rect.top() + 30.0),
        Align2::LEFT_TOP,
        truncate(&sub, line_chars(line2_right)),
        theme::regular(11.5),
        p.side_dim,
    );

    if let Some(name) = &pool_name {
        let y = rect.top() + 49.0;
        let s = Stroke::new(1.1, p.pool_text);
        painter.rect_stroke(
            Rect::from_min_size(Pos2::new(x, y + 1.0), egui::vec2(10.0, 4.0)),
            Rounding::same(1.0),
            s,
        );
        painter.rect_stroke(
            Rect::from_min_size(Pos2::new(x, y + 7.0), egui::vec2(10.0, 4.0)),
            Rounding::same(1.0),
            s,
        );
        painter.text(
            Pos2::new(x + 15.0, y - 1.0),
            Align2::LEFT_TOP,
            truncate(&format!("Pool: {}", name), line_chars(pill_rect.left() - 21.0)),
            theme::regular(11.5),
            p.pool_text,
        );
    }
    let pill_bg = if pill_resp.hovered() {
        Color32::from_rgba_unmultiplied(hc.r(), hc.g(), hc.b(), if p.dark { 70 } else { 50 })
    } else {
        p.soft(hc)
    };
    painter.rect_filled(pill_rect, Rounding::same(pill_rect.height() / 2.0), pill_bg);
    painter.galley(pill_rect.min + egui::vec2(8.0, 2.0), galley, hc);

    if pill_resp.clicked() {
        CardClick::ShowIssues
    } else if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        CardClick::Select
    } else {
        CardClick::None
    }
}

fn banner(ui: &mut Ui, p: &Palette, color: Color32, icon: &str, text: &str) {
    egui::Frame::none()
        .fill(p.soft(color))
        .rounding(Rounding::same(10.0))
        .inner_margin(egui::Margin::symmetric(14.0, 10.0))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(icon).size(15.0).color(color));
                ui.label(RichText::new(text).size(13.0).color(p.text));
            });
        });
}

/// One drive letter with its usage bar. `caption` replaces the volume label
/// (used for a pool's virtual disk, e.g. "Media (mirror)").
fn volume_row(ui: &mut Ui, p: &Palette, v: &disk::Volume, caption: Option<&str>) {
    let used = v.total.saturating_sub(v.free);
    let frac = if v.total > 0 { used as f32 / v.total as f32 } else { 0.0 };
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(38.0, 38.0), Sense::hover());
        ui.painter().rect_filled(r, Rounding::same(10.0), p.accent_soft);
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            format!("{}:", v.letter),
            theme::bold(14.0),
            p.accent,
        );
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                let name = match caption {
                    Some(c) => c.to_string(),
                    None if v.label.is_empty() => "Local Disk".to_string(),
                    None => v.label.clone(),
                };
                ui.label(RichText::new(name).font(theme::bold(13.5)).color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{:.0}%", frac * 100.0))
                            .size(12.5)
                            .color(p.text_dim),
                    );
                });
            });
            let w = ui.available_width();
            let (bar, _) = ui.allocate_exact_size(egui::vec2(w, 8.0), Sense::hover());
            ui.painter().rect_filled(bar, Rounding::same(4.0), p.track);
            let fill_col = if frac > 0.9 { p.caution } else { p.accent };
            let mut fr = bar;
            fr.set_width((bar.width() * frac).max(8.0));
            ui.painter().rect_filled(fr, Rounding::same(4.0), fill_col);
            ui.label(
                RichText::new(format!(
                    "{} free of {}",
                    disk::format_capacity(v.free),
                    disk::format_capacity(v.total)
                ))
                .size(12.0)
                .color(p.text_dim),
            );
        });
    });
}

/// `flash` (0..1) pulses the rows that have warnings in yellow.
fn smart_table(ui: &mut Ui, p: &Palette, d: &Disk, flash: f32) {
    let nvme = d.protocol == Protocol::Nvme;
    let w = ui.available_width();
    let cols: Vec<(f32, &str, Align2)> = if nvme {
        vec![
            (0.0, "", Align2::LEFT_CENTER),
            (0.035, "ID", Align2::LEFT_CENTER),
            (0.10, "Attribute", Align2::LEFT_CENTER),
            (1.0, "Value", Align2::RIGHT_CENTER),
        ]
    } else {
        vec![
            (0.0, "", Align2::LEFT_CENTER),
            (0.035, "ID", Align2::LEFT_CENTER),
            (0.10, "Attribute", Align2::LEFT_CENTER),
            (0.55, "Current", Align2::RIGHT_CENTER),
            (0.63, "Worst", Align2::RIGHT_CENTER),
            (0.73, "Threshold", Align2::RIGHT_CENTER),
            (1.0, "Raw value", Align2::RIGHT_CENTER),
        ]
    };
    let pad = 12.0;
    let inner = w - pad * 2.0;

    let (hr, _) = ui.allocate_exact_size(egui::vec2(w, 30.0), Sense::hover());
    for (fx, title, align) in &cols {
        let x = hr.left() + pad + inner * fx;
        ui.painter().text(
            Pos2::new(x, hr.center().y),
            *align,
            *title,
            theme::bold(11.5),
            p.text_dim,
        );
    }
    ui.painter()
        .line_segment([hr.left_bottom(), hr.right_bottom()], Stroke::new(1.0, p.border));

    for (i, a) in d.attributes.iter().enumerate() {
        let (r, resp) = ui.allocate_exact_size(egui::vec2(w, 30.0), Sense::hover());
        let painter = ui.painter();
        if resp.hovered() {
            painter.rect_filled(r, Rounding::same(8.0), p.card_hover);
        } else if i % 2 == 1 {
            painter.rect_filled(
                r,
                Rounding::same(8.0),
                if p.dark {
                    Color32::from_white_alpha(5)
                } else {
                    Color32::from_black_alpha(6)
                },
            );
        }
        let is_issue = matches!(a.status, Health::Caution | Health::Bad);
        if is_issue && flash > 0.0 {
            painter.rect(
                r,
                Rounding::same(8.0),
                flash_color(p, flash),
                Stroke::new(1.0, flash_color(p, flash * 2.5)),
            );
        }
        let y = r.center().y;
        let x = |fx: f32| r.left() + pad + inner * fx;
        let sc = p.health(a.status);
        painter.circle_filled(Pos2::new(x(0.0) + 5.0, y), 5.0, sc);
        painter.text(
            Pos2::new(x(0.035), y),
            Align2::LEFT_CENTER,
            format!("{:02X}", a.id),
            egui::FontId::monospace(13.0),
            p.text_dim,
        );
        painter.text(
            Pos2::new(x(0.10), y),
            Align2::LEFT_CENTER,
            &a.name,
            theme::regular(13.5),
            p.text,
        );
        let raw_col = if a.status == Health::Good { p.text } else { sc };
        if nvme {
            painter.text(
                Pos2::new(x(1.0), y),
                Align2::RIGHT_CENTER,
                &a.raw_display,
                theme::bold(13.0),
                raw_col,
            );
        } else {
            let n = |v: Option<u8>| v.map(|v| v.to_string()).unwrap_or_else(|| "-".into());
            painter.text(
                Pos2::new(x(0.55), y),
                Align2::RIGHT_CENTER,
                n(a.current),
                theme::regular(13.5),
                p.text,
            );
            painter.text(
                Pos2::new(x(0.63), y),
                Align2::RIGHT_CENTER,
                n(a.worst),
                theme::regular(13.5),
                p.text,
            );
            painter.text(
                Pos2::new(x(0.73), y),
                Align2::RIGHT_CENTER,
                n(a.threshold),
                theme::regular(13.5),
                p.text_dim,
            );
            painter.text(
                Pos2::new(x(1.0), y),
                Align2::RIGHT_CENTER,
                &a.raw_display,
                theme::bold(13.0),
                raw_col,
            );
        }
        resp.on_hover_text(format!("Raw bytes: {}", disk::raw_hex(&a.raw)));
    }
}

// --- Charts ------------------------------------------------------------------

/// Temperature over time: min–max band, average line, dashed warning line.
fn temp_chart(ui: &mut Ui, p: &Palette, series: &[history::TempPoint], warn: i32, height: f32) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, height), Sense::hover());
    let painter = ui.painter();
    for i in 0..3 {
        let y = rect.top() + rect.height() * (i as f32 / 2.0);
        painter.line_segment(
            [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
            Stroke::new(1.0, p.track),
        );
    }
    if series.len() < 2 {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Not enough readings in this range yet",
            theme::regular(12.0),
            p.text_dim,
        );
        return;
    }
    let lo = series.iter().map(|s| s.min).fold(f32::MAX, f32::min) - 3.0;
    let mut hi = series.iter().map(|s| s.max).fold(f32::MIN, f32::max) + 3.0;
    if (warn as f32) < hi + 12.0 {
        hi = hi.max(warn as f32 + 2.0);
    }
    let n = series.len();
    let px = |i: usize| rect.left() + rect.width() * (i as f32 / (n - 1) as f32);
    let py = |v: f32| rect.bottom() - rect.height() * ((v - lo) / (hi - lo));

    // Band as a triangle strip.
    let band = Color32::from_rgba_unmultiplied(
        p.accent2.r(),
        p.accent2.g(),
        p.accent2.b(),
        if p.dark { 40 } else { 50 },
    );
    let mut mesh = egui::epaint::Mesh::default();
    for (i, s) in series.iter().enumerate() {
        mesh.colored_vertex(Pos2::new(px(i), py(s.max)), band);
        mesh.colored_vertex(Pos2::new(px(i), py(s.min)), band);
    }
    for i in 0..(n as u32 - 1) {
        let b = i * 2;
        mesh.add_triangle(b, b + 1, b + 2);
        mesh.add_triangle(b + 1, b + 3, b + 2);
    }
    painter.add(Shape::mesh(mesh));

    if (warn as f32) <= hi {
        let y = py(warn as f32);
        painter.extend(Shape::dashed_line(
            &[Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
            Stroke::new(1.0, p.caution),
            6.0,
            5.0,
        ));
    }
    let pts: Vec<Pos2> = series
        .iter()
        .enumerate()
        .map(|(i, s)| Pos2::new(px(i), py(s.avg)))
        .collect();
    painter.add(Shape::line(pts, Stroke::new(2.0, p.accent2)));
    painter.text(
        rect.left_top() + egui::vec2(2.0, 2.0),
        Align2::LEFT_TOP,
        format!("{:.0}°", hi),
        theme::regular(10.5),
        p.text_dim,
    );
    painter.text(
        rect.left_bottom() + egui::vec2(2.0, -2.0),
        Align2::LEFT_BOTTOM,
        format!("{:.0}°", lo),
        theme::regular(10.5),
        p.text_dim,
    );
}

fn bar_chart(ui: &mut Ui, p: &Palette, values: &[(i64, u64)], height: f32) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, height), Sense::hover());
    let painter = ui.painter();
    painter.line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, p.track));
    if values.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "No write data in this range",
            theme::regular(12.0),
            p.text_dim,
        );
        return;
    }
    let max = values.iter().map(|v| v.1).max().unwrap_or(1).max(1) as f32;
    let n = values.len() as f32;
    let slot = rect.width() / n;
    for (i, (_, v)) in values.iter().enumerate() {
        let h = (*v as f32 / max) * (rect.height() - 4.0);
        let x = rect.left() + slot * i as f32 + slot * 0.15;
        let bar = Rect::from_min_max(
            Pos2::new(x, rect.bottom() - h.max(1.0)),
            Pos2::new(x + slot * 0.7, rect.bottom()),
        );
        painter.rect_filled(bar, Rounding::same(1.5), p.accent);
    }
    painter.text(
        rect.left_top(),
        Align2::LEFT_TOP,
        disk::format_gb(max as u64),
        theme::regular(10.5),
        p.text_dim,
    );
}

fn life_chart(
    ui: &mut Ui,
    p: &Palette,
    recs: &[Record],
    projection: Option<(f64, f64)>,
    now: i64,
    offset: i64,
    height: f32,
) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, height), Sense::hover());
    let painter = ui.painter();
    for y in [rect.top() + 10.0, rect.bottom() - 6.0] {
        painter.line_segment(
            [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
            Stroke::new(1.0, p.track),
        );
    }
    let pts: Vec<(i64, f32)> = recs.iter().filter_map(|r| r.life.map(|l| (r.t, l as f32))).collect();
    if pts.len() < 2 {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Life tracking needs an SSD and some history",
            theme::regular(12.0),
            p.text_dim,
        );
        return;
    }
    let t0 = pts.first().unwrap().0 as f64;
    let t_now = now as f64;
    // Show history on the left 60%, projection on the right 40%.
    let end_t = match projection {
        Some((per_day, days_left)) => {
            let to_caution = (pts.last().unwrap().1 as f64 - disk::LIFE_CAUTION as f64).max(0.0) / per_day;
            t_now + to_caution.min(days_left) * 86_400.0
        }
        None => t_now,
    };
    let split = if projection.is_some() { 0.6 } else { 1.0 };
    let px = |t: f64| {
        if t <= t_now {
            rect.left() + (rect.width() * split as f32) * (((t - t0) / (t_now - t0).max(1.0)) as f32)
        } else {
            rect.left()
                + rect.width() * split as f32
                + rect.width() * (1.0 - split as f32) * (((t - t_now) / (end_t - t_now).max(1.0)) as f32)
        }
    };
    let py = |l: f32| rect.bottom() - 6.0 - (rect.height() - 16.0) * (l / 100.0);
    let line: Vec<Pos2> = pts.iter().map(|(t, l)| Pos2::new(px(*t as f64), py(*l))).collect();
    let last = *line.last().unwrap();
    painter.add(Shape::line(line, Stroke::new(2.0, p.good)));
    painter.circle_filled(last, 4.0, p.good);
    let first_l = pts.first().unwrap().1;
    let last_l = pts.last().unwrap().1;
    if projection.is_some() {
        let end = Pos2::new(rect.right(), py(disk::LIFE_CAUTION as f32));
        painter.extend(Shape::dashed_line(&[last, end], Stroke::new(2.0, p.good), 5.0, 5.0));
    }
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!(
                "{}: {:.0}%",
                history::format_when(pts[0].0, now, offset),
                first_l
            ))
            .size(11.0)
            .color(p.text_dim),
        );
        ui.label(
            RichText::new(format!("Today: {:.0}%", last_l))
                .size(11.0)
                .color(p.text_dim),
        );
        if projection.is_some() {
            let days = history::local_day(end_t as i64, offset);
            let (y, m, _) = history::civil_from_days(days);
            const M: [&str; 12] = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!(
                        "{} {}: {}% (Caution)",
                        M[(m - 1) as usize],
                        y,
                        disk::LIFE_CAUTION
                    ))
                    .size(11.0)
                    .color(p.text_dim),
                );
            });
        }
    });
}
