//! Flash Health Setup: a self-contained installer / uninstaller with the same
//! look as the app (egui, frameless, Midnight dark theme).
//!
//! FlashHealth.exe is embedded at compile time, so build the app first:
//!   cargo build --release --bin FlashHealth
//!   cargo build --release --bin FlashHealth-Setup --features installer
//!
//! Command line:
//!   FlashHealth-Setup.exe              install / update wizard
//!   FlashHealth-Setup.exe /silent      install with default options, no window
//!   "Uninstall Flash Health.exe" /uninstall [/quiet]

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use eframe::egui::{
    self, Align, Align2, Color32, FontFamily, FontId, Layout, Pos2, Rect, RichText, Rounding,
    Sense, Stroke, Ui,
};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const APP_EXE: &str = "FlashHealth.exe";
const UNINSTALL_EXE: &str = "Uninstall Flash Health.exe";
const REG_KEY: &str = r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\FlashHealth";

static PAYLOAD_APP: &[u8] = include_bytes!("../../target/release/FlashHealth.exe");
static PAYLOAD_LICENSE: &[u8] = include_bytes!("../../LICENSE");
static PAYLOAD_NOTICES: &[u8] = include_bytes!("../../THIRD_PARTY_NOTICES.txt");
static LOGO_RGBA: &[u8] = include_bytes!("../../assets/logo_128.rgba");
static ICON_RGBA: &[u8] = include_bytes!("../../assets/icon_64.rgba");

// ---------------------------------------------------------------------------
// Colours (Flash Health "Midnight")
// ---------------------------------------------------------------------------

struct Pal;
impl Pal {
    const BG: Color32 = Color32::from_rgb(0x0E, 0x13, 0x1C);
    const SIDE: Color32 = Color32::from_rgb(0x0A, 0x0E, 0x15);
    const LINE: Color32 = Color32::from_rgb(0x1C, 0x24, 0x33);
    const CARD: Color32 = Color32::from_rgb(0x15, 0x1B, 0x26);
    const TEXT: Color32 = Color32::from_rgb(0xE8, 0xEC, 0xF3);
    const DIM: Color32 = Color32::from_rgb(0x93, 0x9D, 0xB0);
    const ACCENT: Color32 = Color32::from_rgb(0x5B, 0x8D, 0xEF);
    const ACCENT_SOFT: Color32 = Color32::from_rgb(0x1A, 0x26, 0x3E);
    const ACCENT_BORDER: Color32 = Color32::from_rgb(0x2C, 0x45, 0x75);
    const BUTTON: Color32 = Color32::from_rgb(0x23, 0x2C, 0x3B);
    const GOOD: Color32 = Color32::from_rgb(0x34, 0xD3, 0x99);
    const BAD: Color32 = Color32::from_rgb(0xF8, 0x71, 0x71);
}

fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}
fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let load = |paths: &[&str]| paths.iter().find_map(|p| std::fs::read(p).ok());
    let mut prop = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut bold_fam = prop.clone();
    if let Some(b) = load(&[r"C:\Windows\Fonts\segoeui.ttf"][..]) {
        fonts
            .font_data
            .insert("ui".into(), egui::FontData::from_owned(b));
        prop.insert(0, "ui".into());
    }
    if let Some(b) = load(
        &[
            r"C:\Windows\Fonts\seguisb.ttf",
            r"C:\Windows\Fonts\segoeuib.ttf",
        ][..],
    ) {
        fonts
            .font_data
            .insert("ui-bold".into(), egui::FontData::from_owned(b));
        bold_fam.insert(0, "ui-bold".into());
    } else {
        bold_fam = prop.clone();
    }
    fonts.families.insert(FontFamily::Proportional, prop);
    fonts
        .families
        .insert(FontFamily::Name("bold".into()), bold_fam);
    ctx.set_fonts(fonts);
}

// ---------------------------------------------------------------------------
// System helpers
// ---------------------------------------------------------------------------

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

fn hidden(cmd: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// Run a hidden PowerShell script and return its output.
fn powershell(script: &str) -> String {
    let utf16: Vec<u8> = script
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let out = hidden(
        std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-EncodedCommand",
            ])
            .arg(base64(&utf16)),
    )
    .output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn run_hidden(exe: &str, args: &[&str]) -> bool {
    hidden(std::process::Command::new(exe).args(args))
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Value from our own uninstall key.
fn reg_read(name: &str) -> Option<String> {
    let out = hidden(std::process::Command::new("reg.exe").args(["query", REG_KEY, "/v", name]))
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with(name) {
            // "Name    REG_SZ    Value"
            let mut parts = l.splitn(3, "    ");
            parts.next();
            parts.next();
            return parts
                .next()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty());
        }
    }
    None
}

fn reg_set(name: &str, kind: &str, value: &str) -> bool {
    run_hidden(
        "reg.exe",
        &["add", REG_KEY, "/v", name, "/t", kind, "/d", value, "/f"],
    )
}

fn default_dir() -> PathBuf {
    let pf = std::env::var_os("ProgramW6432")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .unwrap_or_else(|| "C:\\Program Files".into());
    PathBuf::from(pf).join("Flash Health")
}

/// Free bytes on the drive that holds `path` (or its nearest existing parent).
fn free_space(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDiskFreeSpaceExW(
                dir: *const u16,
                avail: *mut u64,
                total: *mut u64,
                free: *mut u64,
            ) -> i32;
        }
        let mut p = path.to_path_buf();
        while !p.exists() {
            p = p.parent()?.to_path_buf();
        }
        let w: Vec<u16> = p
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let (mut a, mut t, mut f) = (0u64, 0u64, 0u64);
        let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut a, &mut t, &mut f) };
        if ok != 0 {
            return Some(a);
        }
        None
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

fn fmt_mb(b: u64) -> String {
    if b >= 1_000_000_000 {
        format!("{:.1} GB", b as f64 / 1e9)
    } else {
        format!("{:.1} MB", b as f64 / 1e6)
    }
}

/// Another Flash Health install (ours, the old .msi or the old Inno setup).
fn detect_installed() -> Option<String> {
    if let Some(v) = reg_read("DisplayVersion") {
        return Some(v);
    }
    let out = powershell(
        "Get-ItemProperty 'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*' -ErrorAction SilentlyContinue | \
         Where-Object { $_.DisplayName -eq 'Flash Health' } | Select-Object -First 1 -ExpandProperty DisplayVersion",
    );
    let v = out.trim().to_string();
    if v.is_empty() {
        None
    } else {
        Some(v)
    }
}

/// Remove older installs made by the .msi or the Inno Setup wizard.
fn remove_old_installers() {
    powershell(
        "$items = Get-ItemProperty 'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*' -ErrorAction SilentlyContinue | \
           Where-Object { $_.DisplayName -eq 'Flash Health' -and $_.PSChildName -ne 'FlashHealth' }\n\
         foreach ($i in $items) {\n\
           if ($i.WindowsInstaller -eq 1) {\n\
             Start-Process msiexec.exe -ArgumentList \"/x $($i.PSChildName) /qn /norestart\" -Wait\n\
           } elseif ($i.UninstallString) {\n\
             $exe = $i.UninstallString.Trim('\"')\n\
             if (Test-Path $exe) { Start-Process -FilePath $exe -ArgumentList '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART' -Wait }\n\
           }\n\
         }",
    );
}

fn shortcut_script(target: &Path, desktop: bool, start_menu: bool) -> String {
    let t = ps_quote(&target.to_string_lossy());
    let dir = ps_quote(
        &target
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    let mut s = String::from("$w = New-Object -ComObject WScript.Shell\n");
    for (want, folder) in [
        (desktop, "CommonDesktopDirectory"),
        (start_menu, "CommonPrograms"),
    ] {
        s.push_str(&format!(
            "$p = Join-Path ([Environment]::GetFolderPath('{}')) 'Flash Health.lnk'\n",
            folder
        ));
        if want {
            s.push_str(&format!(
                "$l = $w.CreateShortcut($p); $l.TargetPath = {t}; $l.WorkingDirectory = {dir}; $l.IconLocation = {t} + ',0'; $l.Description = 'Drive health monitor'; $l.Save()\n"
            ));
        } else {
            s.push_str("if (Test-Path $p) { Remove-Item $p -Force }\n");
        }
    }
    s
}

fn kill_app() {
    run_hidden("taskkill.exe", &["/F", "/IM", APP_EXE]);
    std::thread::sleep(Duration::from_millis(600));
}

fn write_with_retry(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut last = None;
    for _ in 0..10 {
        match std::fs::write(path, data) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(400));
            }
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("write failed")))
}

// ---------------------------------------------------------------------------
// Install / uninstall jobs
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Options {
    desktop: bool,
    start_menu: bool,
    autostart: bool,
    /// Install PawnIO, needed for CPU temperatures.
    driver: bool,
}

enum Progress {
    Step(usize, &'static str),
    Done,
    Failed(String),
}

const INSTALL_STEPS: [&str; 7] = [
    "Closing Flash Health",
    "Removing older versions",
    "Copying files",
    "Creating shortcuts",
    "Registering with Windows",
    "Installing the sensor driver",
    "Finishing up",
];

fn do_install(dir: PathBuf, opts: Options, tx: Sender<Progress>) {
    let step = |i: usize| {
        let _ = tx.send(Progress::Step(i, INSTALL_STEPS[i]));
    };
    step(0);
    kill_app();

    step(1);
    remove_old_installers();

    step(2);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        let _ = tx.send(Progress::Failed(format!(
            "Could not create {}: {}",
            dir.display(),
            e
        )));
        return;
    }
    let app = dir.join(APP_EXE);
    for (name, data) in [
        (APP_EXE, PAYLOAD_APP),
        ("LICENSE.txt", PAYLOAD_LICENSE),
        ("THIRD_PARTY_NOTICES.txt", PAYLOAD_NOTICES),
    ] {
        if let Err(e) = write_with_retry(&dir.join(name), data) {
            let _ = tx.send(Progress::Failed(format!("Could not write {}: {}", name, e)));
            return;
        }
    }
    let uninstaller = dir.join(UNINSTALL_EXE);
    if let Ok(me) = std::env::current_exe() {
        if me != uninstaller {
            if let Err(e) = std::fs::copy(&me, &uninstaller) {
                let _ = tx.send(Progress::Failed(format!(
                    "Could not write the uninstaller: {}",
                    e
                )));
                return;
            }
        }
    }

    step(3);
    powershell(&shortcut_script(&app, opts.desktop, opts.start_menu));

    step(4);
    let un = format!("\"{}\" /uninstall", uninstaller.display());
    let size_kb = ((PAYLOAD_APP.len() + PAYLOAD_LICENSE.len() + PAYLOAD_NOTICES.len()) / 1024
        + 4096)
        .to_string();
    let ok = reg_set("DisplayName", "REG_SZ", "Flash Health")
        && reg_set("DisplayVersion", "REG_SZ", VERSION)
        && reg_set("Publisher", "REG_SZ", "Anthony Pannett")
        && reg_set("DisplayIcon", "REG_SZ", &format!("{},0", app.display()))
        && reg_set("InstallLocation", "REG_SZ", &dir.to_string_lossy())
        && reg_set("UninstallString", "REG_SZ", &un)
        && reg_set("QuietUninstallString", "REG_SZ", &format!("{} /quiet", un))
        && reg_set("NoModify", "REG_DWORD", "1")
        && reg_set("NoRepair", "REG_DWORD", "1")
        && reg_set("EstimatedSize", "REG_DWORD", &size_kb);
    if !ok {
        let _ = tx.send(Progress::Failed(
            "Could not register Flash Health with Windows (Apps & features).".into(),
        ));
        return;
    }

    step(5);
    if opts.driver {
        // Not fatal: the app offers it again in Settings.
        run_hidden(&app.to_string_lossy(), &["/install-sensor-driver"]);
    }

    step(6);
    if opts.autostart {
        run_hidden(&app.to_string_lossy(), &["/autostart", "on"]);
    }
    let _ = tx.send(Progress::Done);
}

const UNINSTALL_STEPS: [&str; 4] = [
    "Closing Flash Health",
    "Removing start with Windows",
    "Removing shortcuts",
    "Removing files",
];

fn do_uninstall(dir: PathBuf, delete_data: bool, tx: Sender<Progress>) {
    let step = |i: usize| {
        let _ = tx.send(Progress::Step(i, UNINSTALL_STEPS[i]));
    };
    step(0);
    kill_app();
    step(1);
    let app = dir.join(APP_EXE);
    if app.exists() {
        run_hidden(&app.to_string_lossy(), &["/autostart", "off"]);
    }
    step(2);
    powershell(&shortcut_script(&app, false, false));
    run_hidden("reg.exe", &["delete", REG_KEY, "/f"]);
    step(3);
    for name in [APP_EXE, "LICENSE.txt", "THIRD_PARTY_NOTICES.txt"] {
        let _ = std::fs::remove_file(dir.join(name));
    }
    if delete_data {
        if let Some(a) = std::env::var_os("APPDATA") {
            let _ = std::fs::remove_dir_all(PathBuf::from(a).join("FlashHealth"));
        }
    }
    let _ = tx.send(Progress::Done);
}

/// The uninstaller can't delete itself while running: ask cmd to do it a
/// moment after we exit.
fn schedule_self_delete(dir: &Path) {
    let cmd = format!(
        "ping 127.0.0.1 -n 3 > nul & rmdir /s /q \"{}\"",
        dir.display()
    );
    let _ = hidden(std::process::Command::new("cmd.exe").args(["/c", &cmd])).spawn();
}

// ---------------------------------------------------------------------------
// Wizard UI
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Welcome,
    Location,
    Options,
    Install,
    Finish,
}

struct Wizard {
    uninstall: bool,
    page: Page,
    dir: String,
    opts: Options,
    launch: bool,
    delete_data: bool,
    installed: Option<String>,
    detect_rx: Option<Receiver<Option<String>>>,
    browse_rx: Option<Receiver<String>>,
    job_rx: Option<Receiver<Progress>>,
    step: usize,
    step_text: String,
    error: Option<String>,
    logo: egui::TextureHandle,
}

impl Wizard {
    fn new(cc: &eframe::CreationContext<'_>, uninstall: bool) -> Self {
        install_fonts(&cc.egui_ctx);
        let mut v = egui::Visuals::dark();
        v.panel_fill = Pal::BG;
        v.override_text_color = Some(Pal::TEXT);
        v.extreme_bg_color = Pal::SIDE;
        v.selection.bg_fill = Pal::ACCENT_SOFT;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, Pal::LINE);
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, Pal::ACCENT);
        v.widgets.active.bg_stroke = Stroke::new(1.0, Pal::ACCENT);
        cc.egui_ctx.set_visuals(v);
        let mut style = (*cc.egui_ctx.style()).clone();
        style.interaction.selectable_labels = false;
        cc.egui_ctx.set_style(style);

        let logo = cc.egui_ctx.load_texture(
            "logo",
            egui::ColorImage::from_rgba_unmultiplied([128, 128], LOGO_RGBA),
            egui::TextureOptions::LINEAR,
        );
        let existing_dir = reg_read("InstallLocation");
        let dir = existing_dir.map(PathBuf::from).unwrap_or_else(default_dir);
        let (tx, rx) = channel();
        if !uninstall {
            std::thread::spawn(move || {
                let _ = tx.send(detect_installed());
            });
        }
        Wizard {
            uninstall,
            page: Page::Welcome,
            dir: dir.to_string_lossy().into_owned(),
            opts: Options {
                desktop: true,
                start_menu: true,
                autostart: false,
                    driver: true,
            },
            launch: true,
            delete_data: false,
            installed: None,
            detect_rx: if uninstall { None } else { Some(rx) },
            browse_rx: None,
            job_rx: None,
            step: 0,
            step_text: String::new(),
            error: None,
            logo,
        }
    }

    fn steps(&self) -> Vec<(Page, &'static str)> {
        if self.uninstall {
            vec![
                (Page::Welcome, "Confirm"),
                (Page::Install, "Remove"),
                (Page::Finish, "Finish"),
            ]
        } else {
            vec![
                (Page::Welcome, "Welcome"),
                (Page::Location, "Location"),
                (Page::Options, "Options"),
                (Page::Install, "Install"),
                (Page::Finish, "Finish"),
            ]
        }
    }

    fn start_job(&mut self) {
        let (tx, rx) = channel();
        let dir = PathBuf::from(self.dir.trim());
        if self.uninstall {
            let delete = self.delete_data;
            std::thread::spawn(move || do_uninstall(dir, delete, tx));
        } else {
            let opts = self.opts;
            std::thread::spawn(move || do_install(dir, opts, tx));
        }
        self.job_rx = Some(rx);
        self.page = Page::Install;
        self.step = 0;
        self.error = None;
    }

    fn browse(&mut self) {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let out = powershell(
                "Add-Type -AssemblyName System.Windows.Forms\n\
                 $d = New-Object System.Windows.Forms.FolderBrowserDialog\n\
                 $d.Description = 'Choose where to install Flash Health'\n\
                 if ($d.ShowDialog() -eq 'OK') { $d.SelectedPath }",
            );
            let _ = tx.send(out.trim().to_string());
        });
        self.browse_rx = Some(rx);
    }

    fn finish(&mut self, ctx: &egui::Context) {
        if !self.uninstall && self.launch && self.error.is_none() {
            let app = PathBuf::from(self.dir.trim()).join(APP_EXE);
            let _ = std::process::Command::new(app).spawn();
        }
        if self.uninstall && self.error.is_none() {
            schedule_self_delete(Path::new(self.dir.trim()));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

fn toggle(ui: &mut Ui, on: &mut bool) {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(42.0, 24.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
    }
    let t = ui.ctx().animate_bool(resp.id, *on);
    let bg = if *on {
        Pal::ACCENT
    } else {
        Color32::from_rgb(0x2E, 0x38, 0x50)
    };
    ui.painter().rect_filled(rect, Rounding::same(12.0), bg);
    let x = egui::lerp((rect.left() + 12.0)..=(rect.right() - 12.0), t);
    ui.painter()
        .circle_filled(Pos2::new(x, rect.center().y), 9.0, Color32::WHITE);
}

fn option_row(ui: &mut Ui, title: &str, desc: &str, on: &mut bool) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), Sense::hover());
        ui.painter()
            .rect_filled(r, Rounding::same(8.0), Pal::ACCENT_SOFT);
        ui.painter().circle_filled(r.center(), 5.0, Pal::ACCENT);
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.set_max_width(ui.available_width() - 60.0);
            ui.label(RichText::new(title).font(bold(14.0)).color(Pal::TEXT));
            ui.label(RichText::new(desc).font(regular(12.5)).color(Pal::DIM));
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| toggle(ui, on));
    });
    ui.add_space(10.0);
}

fn feature(ui: &mut Ui, title: &str, desc: &str) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), Sense::hover());
        ui.painter()
            .rect_filled(r, Rounding::same(7.0), Pal::ACCENT_SOFT);
        ui.painter().circle_filled(r.center(), 5.0, Pal::ACCENT);
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.label(RichText::new(title).font(bold(14.0)).color(Pal::TEXT));
            ui.label(RichText::new(desc).font(regular(13.0)).color(Pal::DIM));
        });
    });
    ui.add_space(6.0);
}

fn button(ui: &mut Ui, label: &str, primary: bool, enabled: bool) -> bool {
    let fill = if primary { Pal::ACCENT } else { Pal::BUTTON };
    let text_col = if primary { Color32::WHITE } else { Pal::TEXT };
    let b = egui::Button::new(RichText::new(label).font(bold(14.0)).color(text_col))
        .fill(fill)
        .stroke(Stroke::NONE)
        .rounding(Rounding::same(6.0))
        .min_size(egui::vec2(96.0, 38.0));
    ui.add_enabled(enabled, b).clicked()
}

impl eframe::App for Wizard {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Background results.
        if let Some(rx) = &self.detect_rx {
            if let Ok(v) = rx.try_recv() {
                self.installed = v;
                self.detect_rx = None;
            }
        }
        if let Some(rx) = &self.browse_rx {
            if let Ok(p) = rx.try_recv() {
                if !p.is_empty() {
                    let pb = PathBuf::from(&p);
                    let pb = if pb.file_name().map(|n| n == "Flash Health").unwrap_or(false) {
                        pb
                    } else {
                        pb.join("Flash Health")
                    };
                    self.dir = pb.to_string_lossy().into_owned();
                }
                self.browse_rx = None;
            }
        }
        let mut finished = false;
        if let Some(rx) = &self.job_rx {
            while let Ok(p) = rx.try_recv() {
                match p {
                    Progress::Step(i, t) => {
                        self.step = i;
                        self.step_text = t.to_string();
                    }
                    Progress::Done => finished = true,
                    Progress::Failed(e) => {
                        self.error = Some(e);
                        finished = true;
                    }
                }
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if finished {
            self.job_rx = None;
            self.page = Page::Finish;
        }
        if self.detect_rx.is_some() || self.browse_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }

        let title = if self.uninstall {
            "Uninstall Flash Health"
        } else {
            "Flash Health Setup"
        };

        // Title bar.
        egui::TopBottomPanel::top("title")
            .exact_height(32.0)
            .show_separator_line(false)
            .frame(egui::Frame::none().fill(Pal::SIDE))
            .show(ctx, |ui| {
                let full = ui.max_rect();
                let drag =
                    Rect::from_min_max(full.min, Pos2::new(full.right() - 92.0, full.bottom()));
                let resp = ui.interact(drag, ui.id().with("drag"), Sense::click_and_drag());
                if resp.drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                ui.painter().image(
                    self.logo.id(),
                    Rect::from_center_size(
                        Pos2::new(full.left() + 20.0, full.center().y),
                        egui::vec2(18.0, 18.0),
                    ),
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
                ui.painter().text(
                    Pos2::new(full.left() + 38.0, full.center().y),
                    Align2::LEFT_CENTER,
                    title,
                    regular(13.0),
                    Pal::TEXT,
                );
                // Minimise and close.
                let close =
                    Rect::from_min_max(Pos2::new(full.right() - 46.0, full.top()), full.max);
                let min = Rect::from_min_max(
                    Pos2::new(full.right() - 92.0, full.top()),
                    Pos2::new(full.right() - 46.0, full.bottom()),
                );
                let busy = self.job_rx.is_some();
                let cr = ui.interact(close, ui.id().with("close"), Sense::click());
                let mr = ui.interact(min, ui.id().with("min"), Sense::click());
                if cr.hovered() && !busy {
                    ui.painter().rect_filled(
                        close,
                        Rounding::ZERO,
                        Color32::from_rgb(0xC4, 0x2B, 0x1C),
                    );
                }
                if mr.hovered() {
                    ui.painter()
                        .rect_filled(min, Rounding::ZERO, Color32::from_white_alpha(20));
                }
                let s = Stroke::new(1.0, Pal::TEXT);
                let c = close.center();
                ui.painter()
                    .line_segment([c + egui::vec2(-5.0, -5.0), c + egui::vec2(5.0, 5.0)], s);
                ui.painter()
                    .line_segment([c + egui::vec2(5.0, -5.0), c + egui::vec2(-5.0, 5.0)], s);
                let m = min.center();
                ui.painter()
                    .line_segment([m + egui::vec2(-5.0, 0.0), m + egui::vec2(5.0, 0.0)], s);
                if cr.clicked() && !busy {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if mr.clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            });

        // Bottom bar.
        let mut action_next = false;
        let mut action_back = false;
        let mut action_cancel = false;
        egui::TopBottomPanel::bottom("buttons")
            .exact_height(56.0)
            .show_separator_line(false)
            .frame(
                egui::Frame::none()
                    .fill(Pal::SIDE)
                    .inner_margin(egui::Margin::symmetric(16.0, 9.0)),
            )
            .show(ctx, |ui| {
                let top = ui.max_rect().top() - 9.0;
                ui.painter().line_segment(
                    [
                        Pos2::new(ui.max_rect().left() - 16.0, top),
                        Pos2::new(ui.max_rect().right() + 16.0, top),
                    ],
                    Stroke::new(1.0, Pal::LINE),
                );
                ui.horizontal_centered(|ui| {
                    ui.label(
                        RichText::new("Free · No ads · No data collected")
                            .font(regular(12.5))
                            .color(Pal::DIM),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let busy = self.page == Page::Install;
                        if self.page != Page::Finish && button(ui, "Cancel", false, !busy) {
                            action_cancel = true;
                        }
                        let next_label = match (self.uninstall, self.page) {
                            (_, Page::Finish) => "Finish",
                            (true, Page::Welcome) => "Uninstall",
                            (false, Page::Options) => {
                                if self.installed.is_some() {
                                    "Update"
                                } else {
                                    "Install"
                                }
                            }
                            _ => "Next",
                        };
                        let path_ok = !self.dir.trim().is_empty();
                        if button(ui, next_label, true, !busy && path_ok) {
                            action_next = true;
                        }
                        if !self.uninstall
                            && matches!(self.page, Page::Location | Page::Options)
                            && button(ui, "Back", false, true)
                        {
                            action_back = true;
                        }
                    });
                });
            });

        // Left step list.
        egui::SidePanel::left("steps")
            .exact_width(200.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::none()
                    .fill(Pal::SIDE)
                    .inner_margin(egui::Margin {
                        left: 18.0,
                        right: 14.0,
                        top: 18.0,
                        bottom: 14.0,
                    }),
            )
            .show(ctx, |ui| {
                let r = ui.max_rect();
                ui.painter().line_segment(
                    [
                        Pos2::new(r.right() + 14.0, r.top() - 18.0),
                        Pos2::new(r.right() + 14.0, r.bottom() + 14.0),
                    ],
                    Stroke::new(1.0, Pal::LINE),
                );
                ui.horizontal(|ui| {
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                        self.logo.id(),
                        egui::vec2(38.0, 38.0),
                    )));
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Flash Health")
                                .font(bold(16.0))
                                .color(Pal::TEXT),
                        );
                        ui.label(
                            RichText::new(format!("Version {}", VERSION))
                                .font(regular(12.5))
                                .color(Pal::DIM),
                        );
                    });
                });
                ui.add_space(22.0);
                let steps = self.steps();
                let current = steps.iter().position(|(p, _)| *p == self.page).unwrap_or(0);
                for (i, (_, label)) in steps.iter().enumerate() {
                    let (row, _) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), 35.0),
                        Sense::hover(),
                    );
                    let c = Pos2::new(row.left() + 11.0, row.center().y);
                    let done = i < current || (self.page == Page::Finish && self.error.is_none());
                    let active = i == current;
                    if active {
                        ui.painter().circle_filled(c, 11.0, Pal::ACCENT);
                        ui.painter().text(
                            c,
                            Align2::CENTER_CENTER,
                            (i + 1).to_string(),
                            bold(12.0),
                            Color32::WHITE,
                        );
                    } else if done {
                        ui.painter().circle_filled(c, 11.0, Pal::ACCENT_SOFT);
                        ui.painter()
                            .text(c, Align2::CENTER_CENTER, "✔", bold(11.0), Pal::ACCENT);
                    } else {
                        ui.painter()
                            .circle_stroke(c, 10.5, Stroke::new(1.0, Pal::LINE));
                        ui.painter().text(
                            c,
                            Align2::CENTER_CENTER,
                            (i + 1).to_string(),
                            regular(12.0),
                            Pal::DIM,
                        );
                    }
                    ui.painter().text(
                        Pos2::new(row.left() + 33.0, row.center().y),
                        Align2::LEFT_CENTER,
                        *label,
                        if active { bold(14.0) } else { regular(14.0) },
                        if active { Pal::TEXT } else { Pal::DIM },
                    );
                }
            });

        // Page content.
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Pal::BG).inner_margin(egui::Margin { left: 30.0, right: 26.0, top: 26.0, bottom: 12.0 }))
            .show(ctx, |ui| match (self.uninstall, self.page) {
                (false, Page::Welcome) => {
                    ui.label(RichText::new("Welcome to Flash Health").font(bold(25.0)).color(Pal::TEXT));
                    ui.add_space(8.0);
                    if let Some(v) = &self.installed {
                        egui::Frame::none()
                            .fill(Pal::ACCENT_SOFT)
                            .stroke(Stroke::new(1.0, Pal::ACCENT_BORDER))
                            .rounding(Rounding::same(8.0))
                            .inner_margin(egui::Margin::symmetric(12.0, 9.0))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(RichText::new(format!("Flash Health {} is already installed.", v)).font(bold(13.5)).color(Pal::TEXT));
                                ui.label(
                                    RichText::new(format!("Setup will close it, remove it and update to {}. Your settings are kept.", VERSION))
                                        .font(regular(13.0))
                                        .color(Pal::DIM),
                                );
                            });
                        ui.add_space(10.0);
                    }
                    ui.label(
                        RichText::new("Flash Health checks the health and temperature of your drives and warns you before one fails.")
                            .font(regular(13.5))
                            .color(Pal::DIM),
                    );
                    ui.add_space(12.0);
                    feature(ui, "Health at a glance", "S.M.A.R.T. health, temperature and life left for SATA, NVMe and USB drives.");
                    feature(ui, "Warns you early", "Tray icon and notifications when a drive starts to fail.");
                    feature(ui, "History and self-tests", "Charts over time, and the drive's own short and extended tests.");
                }
                (false, Page::Location) => {
                    ui.label(RichText::new("Install location").font(bold(25.0)).color(Pal::TEXT));
                    ui.add_space(6.0);
                    ui.label(RichText::new("Choose the folder Flash Health is installed in.").font(regular(13.5)).color(Pal::DIM));
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        let w = ui.available_width() - 110.0;
                        ui.add(egui::TextEdit::singleline(&mut self.dir).desired_width(w).font(regular(14.0)).margin(egui::vec2(8.0, 8.0)));
                        let browsing = self.browse_rx.is_some();
                        if button(ui, if browsing { "…" } else { "Browse" }, false, !browsing) {
                            self.browse();
                        }
                    });
                    ui.add_space(14.0);
                    let need = (PAYLOAD_APP.len() + PAYLOAD_LICENSE.len() + PAYLOAD_NOTICES.len()) as u64 * 2;
                    ui.label(RichText::new(format!("Space needed: {}", fmt_mb(need))).font(regular(13.0)).color(Pal::DIM));
                    if let Some(free) = free_space(Path::new(self.dir.trim())) {
                        let col = if free < need { Pal::BAD } else { Pal::DIM };
                        ui.label(RichText::new(format!("Space available: {}", fmt_mb(free))).font(regular(13.0)).color(col));
                    }
                    if self.dir.trim() != default_dir().to_string_lossy()
                        && ui.add(egui::Button::new(RichText::new("Use the default folder").font(regular(13.0)).color(Pal::ACCENT)).frame(false)).clicked()
                    {
                        self.dir = default_dir().to_string_lossy().into_owned();
                    }
                }
                (false, Page::Options) => {
                    ui.label(RichText::new("Options").font(bold(25.0)).color(Pal::TEXT));
                    ui.add_space(6.0);
                    ui.label(RichText::new("You can change these later in Flash Health's settings.").font(regular(13.5)).color(Pal::DIM));
                    ui.add_space(16.0);
                    option_row(ui, "Desktop shortcut", "Add Flash Health to the desktop.", &mut self.opts.desktop);
                    option_row(ui, "Start menu shortcut", "Add Flash Health to the Start menu.", &mut self.opts.start_menu);
                    option_row(ui, "Start with Windows", "Runs in the system tray and warns you about drive problems.", &mut self.opts.autostart);
                    option_row(ui, "Install the sensor driver", "PawnIO, a small signed driver. Needed for CPU temperatures on the System page.", &mut self.opts.driver);
                }
                (_, Page::Install) => {
                    let (heading, steps): (&str, &[&str]) = if self.uninstall {
                        ("Removing Flash Health", &UNINSTALL_STEPS[..])
                    } else if self.installed.is_some() {
                        ("Updating Flash Health", &INSTALL_STEPS[..])
                    } else {
                        ("Installing Flash Health", &INSTALL_STEPS[..])
                    };
                    ui.label(RichText::new(heading).font(bold(25.0)).color(Pal::TEXT));
                    ui.add_space(6.0);
                    ui.label(RichText::new(format!("{}…", self.step_text)).font(regular(13.5)).color(Pal::DIM));
                    ui.add_space(14.0);
                    let w = ui.available_width();
                    let (bar, _) = ui.allocate_exact_size(egui::vec2(w, 8.0), Sense::hover());
                    ui.painter().rect_filled(bar, Rounding::same(4.0), Pal::BUTTON);
                    let frac = (self.step as f32 + 0.5) / steps.len() as f32;
                    let mut fill = bar;
                    fill.set_width(bar.width() * frac);
                    ui.painter().rect_filled(fill, Rounding::same(4.0), Pal::ACCENT);
                    ui.add_space(16.0);
                    for (i, s) in steps.iter().enumerate() {
                        let (col, mark) = if i < self.step {
                            (Pal::TEXT, "✔")
                        } else if i == self.step {
                            (Pal::TEXT, "•")
                        } else {
                            (Pal::DIM, "")
                        };
                        ui.horizontal(|ui| {
                            ui.add_sized([18.0, 18.0], egui::Label::new(RichText::new(mark).font(bold(13.0)).color(Pal::ACCENT)));
                            ui.label(RichText::new(*s).font(regular(13.5)).color(col));
                        });
                    }
                }
                (true, Page::Welcome) => {
                    ui.label(RichText::new("Uninstall Flash Health").font(bold(25.0)).color(Pal::TEXT));
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!("This removes Flash Health from {}, along with its shortcuts and start-with-Windows task.", self.dir))
                            .font(regular(13.5))
                            .color(Pal::DIM),
                    );
                    ui.add_space(16.0);
                    option_row(
                        ui,
                        "Also delete settings and history",
                        "Your drive history and settings in %APPDATA%\\FlashHealth.",
                        &mut self.delete_data,
                    );
                }
                (_, Page::Finish) => {
                    match &self.error {
                        Some(e) => {
                            ui.label(RichText::new("Something went wrong").font(bold(25.0)).color(Pal::BAD));
                            ui.add_space(8.0);
                            ui.label(RichText::new(e).font(regular(13.5)).color(Pal::TEXT));
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("Close any open Flash Health windows and run Setup again.").font(regular(13.0)).color(Pal::DIM),
                            );
                        }
                        None if self.uninstall => {
                            ui.label(RichText::new("Flash Health was removed").font(bold(25.0)).color(Pal::TEXT));
                            ui.add_space(8.0);
                            ui.label(RichText::new("Thanks for using Flash Health.").font(regular(13.5)).color(Pal::DIM));
                        }
                        None => {
                            ui.horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), Sense::hover());
                                ui.painter().circle_filled(r.center(), 17.0, Pal::GOOD);
                                ui.painter().text(r.center(), Align2::CENTER_CENTER, "✔", bold(17.0), Pal::BG);
                                ui.label(RichText::new("All done").font(bold(25.0)).color(Pal::TEXT));
                            });
                            ui.add_space(8.0);
                            let verb = if self.installed.is_some() { "updated to" } else { "installed:" };
                            ui.label(RichText::new(format!("Flash Health has been {} version {}.", verb, VERSION)).font(regular(13.5)).color(Pal::DIM));
                            ui.add_space(16.0);
                            option_row(ui, "Launch Flash Health", "Open it now.", &mut self.launch);
                        }
                    }
                }
                _ => {}
            });

        // Button actions.
        if action_cancel {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if action_back {
            self.page = match self.page {
                Page::Options => Page::Location,
                _ => Page::Welcome,
            };
        }
        if action_next {
            match (self.uninstall, self.page) {
                (_, Page::Finish) => self.finish(ctx),
                (true, Page::Welcome) => self.start_job(),
                (false, Page::Welcome) => self.page = Page::Location,
                (false, Page::Location) => self.page = Page::Options,
                (false, Page::Options) => self.start_job(),
                _ => {}
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a.eq_ignore_ascii_case(f));
    let uninstall = flag("/uninstall");
    let quiet = flag("/silent") || flag("/quiet") || flag("/verysilent");

    // Headless install / uninstall.
    if quiet {
        let (tx, rx) = channel();
        if uninstall {
            let dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .unwrap_or_else(default_dir);
            do_uninstall(dir.clone(), false, tx);
            let failed = rx.try_iter().any(|p| matches!(p, Progress::Failed(_)));
            schedule_self_delete(&dir);
            std::process::exit(if failed { 1 } else { 0 });
        } else {
            let dir = reg_read("InstallLocation")
                .map(PathBuf::from)
                .unwrap_or_else(default_dir);
            do_install(
                dir,
                Options {
                    desktop: true,
                    start_menu: true,
                    autostart: false,
                    driver: true,
                },
                tx,
            );
            let failed = rx.try_iter().any(|p| matches!(p, Progress::Failed(_)));
            std::process::exit(if failed { 1 } else { 0 });
        }
    }

    // The uninstaller copy lives in the install folder: use that.
    let icon = egui::IconData {
        rgba: ICON_RGBA.to_vec(),
        width: 64,
        height: 64,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(if uninstall {
                "Uninstall Flash Health"
            } else {
                "Flash Health Setup"
            })
            .with_inner_size([720.0, 506.0])
            .with_resizable(false)
            .with_decorations(false)
            .with_icon(icon),
        centered: true,
        ..Default::default()
    };
    let _ = eframe::run_native(
        "Flash Health Setup",
        options,
        Box::new(move |cc| {
            let mut w = Wizard::new(cc, uninstall);
            if uninstall {
                if let Some(dir) = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(Path::to_path_buf))
                {
                    w.dir = dir.to_string_lossy().into_owned();
                }
            }
            Ok(Box::new(w))
        }),
    );
}
