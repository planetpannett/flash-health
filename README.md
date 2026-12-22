# Flash Health

<p align="center"><img src="assets/icon.png" alt="Flash Health logo" width="128"></p>

A modern Rust rebuild of CrystalDiskInfo's drive health monitor for Windows, with
light, dark and automatic (follows Windows) themes.


![Flash Health](docs/screenshots/drive-details.png)

## Features

- Reads S.M.A.R.T. from **SATA/ATA**, **NVMe** and **USB-to-SATA** drives, with CrystalDiskInfo's health rules
- **Overview** of every drive as tiles; each drive has **Overview / History / Self-test** tabs
- **History**: every check is logged (temperature, life left, writes, warning sectors) with charts for
  24 h / 7 days / 30 days / 1 year / all, an SSD life estimate with projection, and a log of changes
- **Self-tests**: start a short or extended test, see progress, cancel it, and read the drive's own test log
- **System tray** with a status dot (green / yellow / red), right-click menu, **start with Windows**
  (no UAC prompt), close-to-tray and start minimised
- **Notifications** for health changes, high temperature, rising warning counts and finished self-tests
  (each one can be turned off; pause for an hour from the tray)
- **Per-drive thresholds**: temperature warning / critical, sectors before Caution, or ignore a drive
- **Export** to text, HTML, PDF, CSV, history CSV or a PNG screenshot (saved in Documents\Flash Health)
- NVMe **PCIe link speed**, storage pools, light / dark / auto theme, adjustable **interface size**
- Frameless window with its own minimise / maximise / close buttons
- **System page** (new in 1.2): live CPU and graphics card temperatures, load, clocks, power and fan, per-core
  (Intel) or per-chiplet (AMD) temperatures, min/max, memory and network, and a CPU/GPU temperature history
  chart (1 hour to All). Limits and hot-CPU/GPU alerts in Settings, the tray icon can show the CPU or GPU
  temperature, and readings can be logged to CSV. Written in Rust only: NVIDIA cards through the driver's NVML,
  CPU temperatures through the signed PawnIO driver (the setup offers to install it)
- **Update check**: looks for a newer release on GitHub at launch (can be turned off in Settings), shows
  "↑ x.y.z available" next to the version number and can download and run the new setup for you
- **Command line**: `FlashHealth.exe /report C:\report.html [/format html|pdf|csv|txt|history] [/drive 2]`
  (exit code 0 = Good, 1 = Caution, 2 = Bad, 3 = error)

Settings are in `%APPDATA%\FlashHealth\settings.ini`, history in `%APPDATA%\FlashHealth\history\`.

## Build

Double-click **build.bat**. It will:

1. `cargo build --release --bin FlashHealth` → `dist\FlashHealth.exe` (portable)
2. `cargo build --release --bin FlashHealth-Setup --features installer` → `dist\FlashHealth-Setup-<version>.exe`

No other tools are needed: the setup wizard is a small Rust app in the same style as Flash Health
(`src/bin/setup.rs`) with FlashHealth.exe built into it. Its pages are Welcome, Location, Options
(desktop shortcut, Start menu shortcut, start with Windows), Install and Finish ("Launch Flash Health").

- Running a newer setup over an installed copy says so on the Welcome page, closes the app if it is
  running and replaces the files. Settings and history are kept. Older .msi or Inno Setup installs are removed.
- It is listed in Windows **Apps** as Flash Health. Uninstalling opens the same style of window and offers
  to delete settings and history too.
- Silent install: `FlashHealth-Setup-<version>.exe /silent`. Silent uninstall:
  `"C:\Program Files\Flash Health\Uninstall Flash Health.exe" /uninstall /quiet`.

The version comes from `Cargo.toml`. Requirements: Rust (MSVC toolchain, via rustup) with the Visual
Studio C++ build tools / Windows SDK.

`run_demo.bat` opens the app with sample drives to preview the design.

The exe asks for administrator rights on launch, because Windows only gives S.M.A.R.T. data to admin
processes.

## Project layout

| Path | What it is |
| --- | --- |
| `src/disk/windows.rs` | Talks to the drives (DeviceIoControl, no external crates) |
| `src/disk/mod.rs` | Drive model, attribute names, health rules, text report, unit tests |
| `src/disk/demo.rs` | Sample drives for `--demo` |
| `src/app.rs` | The interface (egui) |
| `src/app/system.rs` | System page and its settings |
| `src/sensors/` | CPU / GPU / memory / network sensors (NVML, PawnIO, performance counters) |
| `src/theme.rs` | Light/dark palettes and fonts (Segoe UI) |
| `assets/` | Logo (SVG, ICO, PNG) |
| `src/bin/setup.rs` | Setup wizard and uninstaller (egui) |

## Credits

S.M.A.R.T. interpretation is based on [CrystalDiskInfo](https://github.com/hiyohiyo/CrystalDiskInfo)
by hiyohiyo, MIT License. Flash Health is a new implementation and does not include CrystalDiskInfo's code
or artwork.
