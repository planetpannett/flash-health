// Hide the console window in release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod disk;
mod export;
mod history;
mod monitor;
mod sensors;
mod settings;
mod theme;
mod update;
#[cfg(windows)]
mod tray;

use eframe::egui;

const HELP: &str = "Flash Health - drive health monitor

Usage:
  FlashHealth.exe                     open the app
  FlashHealth.exe /minimized          start in the system tray
  FlashHealth.exe /report <file> [/format txt|html|pdf|csv|history] [/drive <n>]
                                      write a report and exit
  FlashHealth.exe /demo               open with sample drives
  FlashHealth.exe /autostart on|off   turn start-with-Windows on or off
  FlashHealth.exe /install-sensor-driver
                                      install PawnIO (needed for CPU temperatures)

/report exit codes: 0 = all Good, 1 = a drive is Caution, 2 = a drive is Bad, 3 = error.
The format is taken from the file extension when /format is not given.";

fn arg_value(args: &[String], names: &[&str]) -> Option<String> {
    let i = args
        .iter()
        .position(|a| names.iter().any(|n| a.eq_ignore_ascii_case(n)))?;
    args.get(i + 1).cloned()
}

fn has_flag(args: &[String], names: &[&str]) -> bool {
    args.iter().any(|a| names.iter().any(|n| a.eq_ignore_ascii_case(n)))
}

/// Command-line report mode: scan, write the file, print a summary.
fn run_report(args: &[String], path: &str) -> i32 {
    #[cfg(windows)]
    disk::windows::attach_parent_console();

    let demo = has_flag(args, &["/demo", "--demo"]);
    let path = std::path::PathBuf::from(path);
    let fmt = arg_value(args, &["/format", "--format", "-f"])
        .and_then(|f| export::Format::from_name(&f))
        .or_else(|| {
            path.extension()
                .and_then(|e| e.to_str())
                .and_then(export::Format::from_name)
        })
        .unwrap_or(export::Format::Text);

    let s = settings::Settings::load();
    let mut disks = disk::scan(demo);
    monitor::apply_settings(&mut disks, &s);
    if let Some(n) = arg_value(args, &["/drive", "--drive"]).and_then(|v| v.parse::<u32>().ok()) {
        disks.retain(|d| d.index == n);
        if disks.is_empty() {
            eprintln!("Flash Health: no drive number {}", n);
            return 3;
        }
    }
    if let Err(e) = export::write_report(&path, fmt, &disks, s.celsius) {
        eprintln!("Flash Health: could not write {}: {}", path.display(), e);
        return 3;
    }
    println!();
    for d in &disks {
        let life = d.life_percent.map(|l| format!(" {}%", l)).unwrap_or_default();
        let temp = d
            .temperature_c
            .map(|t| disk::format_temp(t, s.celsius))
            .unwrap_or_else(|| "--".into());
        println!(
            "  Disk {}  {:<34} {:<8}{:<6} {}",
            d.index,
            d.model,
            d.health.label(),
            life,
            temp
        );
    }
    println!("\nReport written to {}", path.display());
    let worst = disks.iter().filter(|d| !d.ignored).map(|d| d.health).max();
    match worst {
        Some(disk::Health::Bad) => 2,
        Some(disk::Health::Caution) => 1,
        _ => 0,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if has_flag(&args, &["/?", "-h", "--help", "/help"]) {
        #[cfg(windows)]
        disk::windows::attach_parent_console();
        println!("{}", HELP);
        return;
    }
    if let Some(path) = arg_value(&args, &["/report", "--report", "-report"]) {
        std::process::exit(run_report(&args, &path));
    }
    // Used by the installer / uninstaller: /autostart on|off
    if let Some(v) = arg_value(&args, &["/autostart", "--autostart"]) {
        let on = v.eq_ignore_ascii_case("on");
        let mut s = settings::Settings::load();
        s.start_with_windows = on;
        if on {
            s.tray = true;
            s.start_minimized = true;
        }
        s.save();
        #[cfg(windows)]
        {
            let ok = disk::windows::set_autostart(on, s.start_minimized).is_ok();
            std::process::exit(if ok { 0 } else { 1 });
        }
        #[cfg(not(windows))]
        return;
    }

    // Used by the installer: install the PawnIO sensor driver.
    if has_flag(&args, &["/install-sensor-driver", "--install-sensor-driver"]) {
        #[cfg(windows)]
        {
            if sensors::win::pawnio_version().is_some() {
                std::process::exit(0);
            }
            std::process::exit(if sensors::win::install_driver().is_ok() { 0 } else { 1 });
        }
        #[cfg(not(windows))]
        return;
    }

    // One copy at a time: a second launch just brings the first to the front.
    #[cfg(windows)]
    {
        if tray::already_running() && tray::signal_existing_instance() {
            return;
        }
    }

    let start_hidden = has_flag(&args, &["/minimized", "--minimized", "-minimized"]);

    let icon = egui::IconData {
        rgba: include_bytes!("../assets/icon_64.rgba").to_vec(),
        width: 64,
        height: 64,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Flash Health")
            .with_app_id("FlashHealth")
            .with_inner_size([1280.0, 860.0])
            .with_min_inner_size([1040.0, 680.0])
            // Frameless: the app draws its own minimise / maximise / close
            // buttons in the top-right corner and handles drag + resize.
            .with_decorations(false)
            .with_visible(!start_hidden)
            .with_icon(icon),
        centered: true,
        ..Default::default()
    };
    if let Err(e) = eframe::run_native(
        "Flash Health",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, start_hidden)))),
    ) {
        eprintln!("Flash Health failed to start: {e}");
    }
}
