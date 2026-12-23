//! The System page (CPU, graphics card, memory, network) and its settings.

use super::{banner, card_frame, primary_button, ring, section_title, segmented, setting_row, toggle, Action, App};
use crate::history::Range;
use crate::sensors::{self, Driver, SensorState, SysPoint};
use crate::settings::Settings;
use crate::theme::{self, Palette};
use eframe::egui::{self, Align, Align2, Color32, Layout, Pos2, Rect, RichText, Rounding, Sense, Shape, Stroke, Ui};

/// Temperature in the user's unit, without the unit: "58°".
fn deg(c: f32, celsius: bool) -> String {
    let v = if celsius { c } else { c * 9.0 / 5.0 + 32.0 };
    format!("{:.0}°", v)
}

fn temp_full(c: f32, celsius: bool) -> String {
    let v = if celsius { c } else { c * 9.0 / 5.0 + 32.0 };
    format!("{:.0} {}", v, if celsius { "°C" } else { "°F" })
}

fn limit_text(c: i32, celsius: bool) -> String {
    deg(c as f32, celsius)
}

fn gb(b: u64) -> String {
    let g = b as f64 / 1_073_741_824.0;
    if g >= 10.0 {
        format!("{:.0} GB", g)
    } else {
        format!("{:.1} GB", g)
    }
}

fn rate(bps: f64) -> String {
    if bps >= 1_048_576.0 {
        format!("{:.1} MB/s", bps / 1_048_576.0)
    } else {
        format!("{:.0} KB/s", bps / 1024.0)
    }
}

fn level_color(p: &Palette, t: Option<f32>, warn: i32, crit: i32) -> (Color32, &'static str) {
    match t {
        Some(t) if t >= crit as f32 => (p.bad, "Critical"),
        Some(t) if t >= warn as f32 => (p.caution, "Warm"),
        Some(_) => (p.good, "Normal"),
        None => (p.unknown, "No reading"),
    }
}

/// Everything one CPU / GPU card shows.
struct Chip {
    label: &'static str,
    name: String,
    temp: Option<f32>,
    temp_what: &'static str,
    warn: i32,
    crit: i32,
    min: Option<f32>,
    max: Option<f32>,
    stats: Vec<(String, String)>,
    bars_title: String,
    bars: Vec<(String, f32, String, Color32)>,
    note: Option<String>,
}

const CHART_RANGES: [(Option<Range>, &str); 5] = [
    (None, "1 hour"),
    (Some(Range::Day), "24 h"),
    (Some(Range::Week), "7 days"),
    (Some(Range::Month), "30 days"),
    (Some(Range::All), "All"),
];

impl App {
    /// Line under "System" in the sidebar: "CPU 58° · GPU 64°".
    pub(super) fn system_summary(&self, p: &Palette) -> (String, Color32) {
        let st = self.sensor_state();
        let snap = st.latest.as_ref();
        let cpu = snap.and_then(|s| s.cpu.as_ref()).and_then(|c| c.temp);
        let gpu = snap.and_then(|s| s.gpu.as_ref()).and_then(|g| g.temp);
        let mut parts = Vec::new();
        if let Some(t) = cpu {
            parts.push(format!("CPU {}", deg(t, self.s.celsius)));
        }
        if let Some(t) = gpu {
            parts.push(format!("GPU {}", deg(t, self.s.celsius)));
        }
        let text = if parts.is_empty() {
            if snap.is_some() { "Load, memory, network".to_string() } else { "Reading sensors…".to_string() }
        } else {
            parts.join(" · ")
        };
        let lc = level_color(p, cpu, self.s.cpu_warn, self.s.cpu_crit).0;
        let lg = level_color(p, gpu, self.s.gpu_warn, self.s.gpu_crit).0;
        let worst = if lc == p.bad || lg == p.bad {
            p.bad
        } else if lc == p.caution || lg == p.caution {
            p.caution
        } else if cpu.is_some() || gpu.is_some() {
            p.good
        } else {
            p.unknown
        };
        (text, worst)
    }

    pub(super) fn sensor_state(&self) -> SensorState {
        self.sensors.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Title and subtitle for the toolbar.
    pub(super) fn system_title(&self) -> (String, String) {
        let st = self.sensor_state();
        let mut parts = Vec::new();
        if let Some(s) = &st.latest {
            if let Some(c) = &s.cpu {
                parts.push(c.name.clone());
            }
            if let Some(g) = &s.gpu {
                parts.push(g.name.clone());
            }
            if let Some(t) = s.mem_total {
                parts.push(format!("{} memory", gb(t)));
            }
        }
        let sub = if parts.is_empty() { "Processor, graphics card, memory and network".to_string() } else { parts.join("  ·  ") };
        ("System".to_string(), sub)
    }

    /// Chart points for the selected range (the minute log is re-read at
    /// most once a minute).
    pub(super) fn system_series(&mut self, st: &SensorState) -> Vec<SysPoint> {
        let now = crate::history::now_unix();
        if self.sys_range.is_some() {
            let stale = self.sys_file.as_ref().map(|(t, _)| t.elapsed().as_secs() >= 60).unwrap_or(true);
            if stale {
                let rows = if self.demo { demo_history(now) } else { sensors::load_history() };
                self.sys_file = Some((std::time::Instant::now(), rows));
            }
        }
        let file = self.sys_file.as_ref().map(|(_, r)| r.as_slice()).unwrap_or(&[]);
        sensors::series(self.sys_range, &st.live, file, now)
    }

    pub(super) fn system_view(&self, ui: &mut Ui, p: &Palette, acts: &mut Vec<Action>, st: &SensorState, series: &[SysPoint]) {
        let s = &self.s;
        let celsius = s.celsius;

        if s.sensor_cpu && st.driver == Driver::Missing {
            egui::Frame::none()
                .fill(p.soft(p.accent))
                .rounding(Rounding::same(10.0))
                .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.set_max_width(ui.available_width() - 200.0);
                            ui.label(RichText::new("Install the sensor driver to see CPU temperatures").font(theme::bold(13.5)).color(p.text));
                            ui.label(
                                RichText::new("Windows only lets drivers read the processor's temperature. Flash Health uses PawnIO, a small signed driver also used by LibreHardwareMonitor. Graphics card readings work without it.")
                                    .size(12.0)
                                    .color(p.text_dim),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if self.driver_busy {
                                ui.label(RichText::new("Installing…").color(p.text_dim));
                                ui.spinner();
                            } else if !self.demo && primary_button(ui, p, "Install sensor driver").clicked() {
                                acts.push(Action::InstallDriver);
                            }
                        });
                    });
                });
            ui.add_space(14.0);
        }

        let Some(snap) = &st.latest else {
            ui.add_space(60.0);
            ui.vertical_centered(|ui| {
                ui.spinner();
                ui.label(RichText::new("Reading sensors…").color(p.text_dim));
            });
            return;
        };

        // CPU and graphics card cards.
        let mut chips: Vec<Chip> = Vec::new();
        if let Some(c) = &snap.cpu {
            let mut stats = Vec::new();
            stats.push(("Load".to_string(), c.load.map(|v| format!("{:.0} %", v)).unwrap_or("--".into())));
            stats.push((
                "Clock".to_string(),
                c.clock_mhz
                    .map(|v| if v >= 1000.0 { format!("{:.2} GHz", v / 1000.0) } else { format!("{:.0} MHz", v) })
                    .unwrap_or("--".into()),
            ));
            stats.push(("Power".to_string(), c.power_w.map(|v| format!("{:.0} W", v)).unwrap_or("--".into())));
            if let Some(v) = c.voltage {
                stats.push(("Voltage".to_string(), format!("{:.2} V", v)));
            }
            if let Some(h) = c.parts.iter().map(|x| x.temp).reduce(f32::max) {
                let label = if c.parts_title.starts_with("CHIPLET") { "Hottest chiplet" } else { "Hottest core" };
                stats.push((label.to_string(), temp_full(h, celsius)));
            }
            let bars = c
                .parts
                .iter()
                .map(|x| {
                    let (col, _) = level_color(p, Some(x.temp), s.cpu_warn, s.cpu_crit);
                    (x.label.clone(), (x.temp / 100.0).clamp(0.0, 1.0), temp_full(x.temp, celsius), col)
                })
                .collect();
            chips.push(Chip {
                label: "CPU",
                name: c.name.clone(),
                temp: c.temp,
                temp_what: if c.parts_title.starts_with("CHIPLET") { "Tctl / Tdie" } else { "package" },
                warn: s.cpu_warn,
                crit: s.cpu_crit,
                min: st.cpu_min,
                max: st.cpu_max,
                stats,
                bars_title: c.parts_title.to_string(),
                bars,
                note: c.note.clone(),
            });
        }
        if s.sensor_gpu {
            match &snap.gpu {
                Some(g) => {
                    let pct = |v: Option<f32>| v.map(|x| format!("{:.0} %", x)).unwrap_or("--".into());
                    let mhz = |v: Option<f32>| v.map(|x| format!("{:.0} MHz", x)).unwrap_or("--".into());
                    let stats = vec![
                        ("Load".to_string(), pct(g.load)),
                        ("Clock".to_string(), mhz(g.clock_mhz)),
                        ("Memory clock".to_string(), mhz(g.mem_clock_mhz)),
                        ("Power".to_string(), g.power_w.map(|v| format!("{:.0} W", v)).unwrap_or("--".into())),
                        ("Fan".to_string(), g.fan_pct.map(|v| format!("{:.0} %", v)).unwrap_or("--".into())),
                    ];
                    let bar = |label: &str, v: Option<f32>| {
                        v.map(|x| (label.to_string(), (x / 100.0).clamp(0.0, 1.0), format!("{:.0} %", x), p.accent))
                    };
                    let mut bars: Vec<(String, f32, String, Color32)> = Vec::new();
                    bars.extend(bar("Core load", g.load));
                    bars.extend(bar("Memory load", g.mem_load));
                    bars.extend(bar("Video engine", g.video_load));
                    if let (Some(w), Some(l)) = (g.power_w, g.power_limit_w) {
                        bars.push(("Power limit".into(), (w / l).clamp(0.0, 1.0), format!("{:.0} %", w / l * 100.0), p.accent));
                    }
                    chips.push(Chip {
                        label: "GPU",
                        name: g.name.clone(),
                        temp: g.temp,
                        temp_what: "core",
                        warn: s.gpu_warn,
                        crit: s.gpu_crit,
                        min: st.gpu_min,
                        max: st.gpu_max,
                        stats,
                        bars_title: "GRAPHICS CARD".into(),
                        bars,
                        note: None,
                    });
                }
                None => {
                    if let Some(n) = &snap.gpu_note {
                        chips.push(Chip {
                            label: "GPU",
                            name: String::new(),
                            temp: None,
                            temp_what: "core",
                            warn: s.gpu_warn,
                            crit: s.gpu_crit,
                            min: None,
                            max: None,
                            stats: Vec::new(),
                            bars_title: String::new(),
                            bars: Vec::new(),
                            note: Some(n.clone()),
                        });
                    }
                }
            }
        }
        if !chips.is_empty() {
            if chips.len() == 2 && ui.available_width() > 760.0 {
                ui.columns(2, |cols| {
                    for (i, c) in chips.iter().enumerate() {
                        chip_card(&mut cols[i], p, c, celsius);
                    }
                });
            } else {
                for c in &chips {
                    chip_card(ui, p, c, celsius);
                    ui.add_space(14.0);
                }
            }
            ui.add_space(14.0);
        }

        // Temperature chart.
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                section_title(ui, p, "TEMPERATURE HISTORY");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut r = self.sys_range;
                    segmented(ui, p, &mut r, &CHART_RANGES);
                    if r != self.sys_range {
                        acts.push(Action::SysRange(r));
                    }
                    ui.add_space(10.0);
                    if s.sensor_gpu {
                        legend(ui, p, p.accent2, "GPU");
                    }
                    if s.sensor_cpu {
                        legend(ui, p, p.accent, "CPU");
                    }
                });
            });
            ui.add_space(6.0);
            let warn = if s.sensor_cpu { s.cpu_warn } else { s.gpu_warn };
            sys_chart(ui, p, series, warn, celsius, 180.0);
            ui.add_space(4.0);
            let from = match self.sys_range {
                None => "1 hour ago".to_string(),
                Some(Range::All) => "First reading".to_string(),
                Some(r) => format!("{} ago", r.label()),
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(from).size(11.0).color(p.text_dim));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new("Now").size(11.0).color(p.text_dim));
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new(format!("Dashed line: warning at {}", limit_text(warn, celsius)))
                            .size(11.0)
                            .color(p.text_dim),
                    );
                });
            });
        });
        ui.add_space(14.0);

        // Memory and network.
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            section_title(ui, p, "MEMORY & NETWORK");
            ui.add_space(6.0);
            if let (Some(u), Some(t)) = (snap.mem_used, snap.mem_total) {
                usage_bar(ui, p, "Memory", u, t, p.accent);
            }
            if let Some(g) = &snap.gpu {
                if let (Some(u), Some(t)) = (g.vram_used, g.vram_total) {
                    usage_bar(ui, p, "Graphics memory", u, t, p.accent2);
                }
            }
            let row = |ui: &mut Ui, label: &str, value: String| {
                let r = ui.available_rect_before_wrap();
                ui.painter().line_segment(
                    [Pos2::new(r.left(), r.top()), Pos2::new(r.right(), r.top())],
                    Stroke::new(1.0, p.track),
                );
                ui.add_space(5.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(label).size(13.0).color(p.text_dim));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(value).font(theme::bold(13.5)).color(p.text));
                    });
                });
                ui.add_space(5.0);
            };
            row(ui, "Network down", snap.net_down.map(rate).unwrap_or("--".into()));
            row(ui, "Network up", snap.net_up.map(rate).unwrap_or("--".into()));
        });
        ui.add_space(8.0);
    }

    /// The CPU and GPU cards at the top of the Overview, with a "SYSTEM"
    /// heading. Clicking a card opens the System page.
    pub(super) fn overview_system_cards(&self, ui: &mut Ui, p: &Palette, acts: &mut Vec<Action>) {
        let s = &self.s;
        let st = self.sensor_state();
        let snap = st.latest.as_ref();
        let mut cards: Vec<MiniChip> = Vec::new();
        if s.sensor_cpu {
            let c = snap.and_then(|x| x.cpu.as_ref());
            let clock = c.and_then(|c| c.clock_mhz).map(|v| {
                if v >= 1000.0 {
                    format!("{:.2} GHz", v / 1000.0)
                } else {
                    format!("{:.0} MHz", v)
                }
            });
            cards.push(MiniChip {
                label: "CPU",
                name: c.map(|c| c.name.clone()).unwrap_or_else(|| "Processor".into()),
                temp: c.and_then(|c| c.temp),
                warn: s.cpu_warn,
                crit: s.cpu_crit,
                stats: [
                    ("Load", c.and_then(|c| c.load).map(|v| format!("{:.0} %", v))),
                    ("Clock", clock),
                    ("Power", c.and_then(|c| c.power_w).map(|v| format!("{:.0} W", v))),
                    ("Max", st.cpu_max.map(|v| deg(v, s.celsius))),
                ],
                note: c.and_then(|c| c.note.clone()),
            });
        }
        if s.sensor_gpu {
            let g = snap.and_then(|x| x.gpu.as_ref());
            cards.push(MiniChip {
                label: "GPU",
                name: g
                    .map(|g| g.name.clone())
                    .or_else(|| snap.and_then(|x| x.gpu_note.as_ref()).map(|_| "No supported graphics card".to_string()))
                    .unwrap_or_else(|| "Graphics card".into()),
                temp: g.and_then(|g| g.temp),
                warn: s.gpu_warn,
                crit: s.gpu_crit,
                stats: [
                    ("Load", g.and_then(|g| g.load).map(|v| format!("{:.0} %", v))),
                    ("Clock", g.and_then(|g| g.clock_mhz).map(|v| format!("{:.0} MHz", v))),
                    ("Power", g.and_then(|g| g.power_w).map(|v| format!("{:.0} W", v))),
                    ("Fan", g.and_then(|g| g.fan_pct).map(|v| format!("{:.0} %", v))),
                ],
                note: None,
            });
        }
        if cards.is_empty() {
            return;
        }
        group_heading(ui, p, "SYSTEM");
        ui.add_space(6.0);
        let n = cards.len();
        let cols = if n == 2 && ui.available_width() > 700.0 { 2 } else { 1 };
        for row in cards.chunks(cols) {
            ui.columns(cols, |cs| {
                for (j, c) in row.iter().enumerate() {
                    if mini_chip_card(&mut cs[j], p, c, s.celsius) {
                        acts.push(Action::OpenSystem);
                    }
                }
            });
            ui.add_space(14.0);
        }
        group_heading(ui, p, "STORAGE");
        ui.add_space(6.0);
    }

    /// Settings › System sensors (right column).
    pub(super) fn sensor_settings(&self, ui: &mut Ui, p: &Palette, acts: &mut Vec<Action>, s: &mut Settings) {
        let st = self.sensor_state();
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            section_title(ui, p, "SYSTEM SENSORS");
            setting_row(ui, p, "Show the System page", "CPU, graphics card, memory and network, next to your drives", false, |ui| {
                toggle(ui, p, &mut s.sensors_page, true);
            });
            let en = s.sensors_page;
            setting_row(ui, p, "Show CPU and GPU on Overview", "Two small cards above your drives", true, |ui| {
                toggle(ui, p, &mut s.overview_system, en);
            });
            setting_row(ui, p, "Processor (CPU)", "Temperature, load, clock and power", true, |ui| {
                toggle(ui, p, &mut s.sensor_cpu, en);
            });
            setting_row(ui, p, "Graphics card (GPU)", "Temperature, load, clocks, power, fan and memory (NVIDIA)", true, |ui| {
                toggle(ui, p, &mut s.sensor_gpu, en);
            });
            setting_row(
                ui,
                p,
                "Update readings every",
                "While the System page is open; every 5 seconds in the background",
                false,
                |ui| {
                    segmented(ui, p, &mut s.sensor_rate_s, &[(1u32, "1 s"), (2, "2 s"), (5, "5 s")]);
                },
            );
            let (desc, installed) = match &st.driver {
                Driver::Installed(v) => (format!("PawnIO {} installed. Needed for CPU temperatures and power.", v), true),
                Driver::Unsupported(v) => (format!("PawnIO {} installed, but this processor isn't supported yet.", v), true),
                Driver::Missing => ("Not installed. Needed for CPU temperatures and power; graphics card readings work without it.".to_string(), false),
                Driver::Unknown => ("Checking…".to_string(), true),
            };
            setting_row(ui, p, "Sensor driver", &desc, false, |ui| {
                if self.driver_busy {
                    ui.spinner();
                } else if !installed && !self.demo && primary_button(ui, p, "Install").clicked() {
                    acts.push(Action::InstallDriver);
                }
            });
        });
        ui.add_space(14.0);
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            section_title(ui, p, "SYSTEM TEMPERATURE LIMITS");
            let unit = if s.celsius { "°C" } else { "°F" };
            let limit_row = |ui: &mut Ui, label: &str, desc: &str, warn: &mut i32, crit: &mut i32| {
                setting_row(ui, p, label, desc, false, |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let lo = *warn + 1;
                    ui.add(egui::DragValue::new(&mut *crit).range(lo..=120).suffix(" °C"));
                    ui.label(RichText::new("Critical").size(12.0).color(p.text_dim));
                    ui.add_space(6.0);
                    ui.add(egui::DragValue::new(&mut *warn).range(40..=115).suffix(" °C"));
                    ui.label(RichText::new("Warning").size(12.0).color(p.text_dim));
                });
                if *crit <= *warn {
                    *crit = *warn + 1;
                }
            };
            limit_row(ui, "Processor (CPU)", "Package temperature", &mut s.cpu_warn, &mut s.cpu_crit);
            limit_row(ui, "Graphics card (GPU)", "Core temperature", &mut s.gpu_warn, &mut s.gpu_crit);
            if !s.celsius {
                ui.label(RichText::new(format!("Limits are set in °C; the app shows {}.", unit)).size(11.5).color(p.text_dim));
            }
            if ui
                .add(egui::Button::new(RichText::new("Reset to defaults").size(12.5).color(p.accent)).frame(false))
                .clicked()
            {
                let d = Settings::default();
                s.cpu_warn = d.cpu_warn;
                s.cpu_crit = d.cpu_crit;
                s.gpu_warn = d.gpu_warn;
                s.gpu_crit = d.gpu_crit;
            }
        });
        ui.add_space(14.0);
        card_frame(p).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            section_title(ui, p, "TRAY, ALERTS & LOGGING");
            setting_row(ui, p, "Tray icon shows", "The tooltip always lists drives, CPU and GPU", false, |ui| {
                segmented(ui, p, &mut s.tray_shows, &[(0u8, "Worst drive"), (1, "CPU temp"), (2, "GPU temp")]);
            });
            setting_row(ui, p, "Alert when the CPU gets too hot", "A notification at the warning limit, again at critical", false, |ui| {
                toggle(ui, p, &mut s.alert_cpu, s.notify);
            });
            setting_row(ui, p, "Alert when the graphics card gets too hot", "Uses the same notifications as drive alerts", false, |ui| {
                toggle(ui, p, &mut s.alert_gpu, s.notify);
            });
            let dir = sensors::log_dir().display().to_string();
            let desc = format!("One file a day in {}", dir);
            setting_row(ui, p, "Log readings to a CSV file", &desc, false, |ui| {
                toggle(ui, p, &mut s.sensor_log, true);
                if ui
                    .add(egui::Button::new(RichText::new("Open folder").size(12.5).color(p.accent)).frame(false))
                    .clicked()
                {
                    acts.push(Action::OpenSensorLogs);
                }
            });
        });
    }
}

fn legend(ui: &mut Ui, p: &Palette, color: Color32, label: &str) {
    ui.label(RichText::new(label).size(12.0).color(p.text));
    let (r, _) = ui.allocate_exact_size(egui::vec2(14.0, 10.0), Sense::hover());
    ui.painter().rect_filled(
        Rect::from_center_size(r.center(), egui::vec2(14.0, 3.0)),
        Rounding::same(1.5),
        color,
    );
}

fn chip_card(ui: &mut Ui, p: &Palette, c: &Chip, celsius: bool) {
    card_frame(p).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let (col, status) = level_color(p, c.temp, c.warn, c.crit);
        ui.horizontal(|ui| {
            section_title(ui, p, c.label);
            ui.label(RichText::new(&c.name).size(12.0).color(p.text_dim));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                super::pill(ui, status, col, p.soft(col), 11.0);
            });
        });
        ui.add_space(8.0);
        if let Some(n) = &c.note {
            if c.temp.is_none() && c.stats.is_empty() {
                banner(ui, p, p.unknown, "ℹ", n);
                return;
            }
        }
        ui.horizontal(|ui| {
            let frac = c.temp.map(|t| t / 100.0).unwrap_or(0.0);
            let center = c.temp.map(|t| deg(t, celsius)).unwrap_or("--".into());
            ring(ui, p, 112.0, 9.0, frac, col, &center, c.temp_what);
            ui.add_space(12.0);
            egui::Grid::new(("chip-stats", c.label))
                .num_columns(2)
                .spacing([18.0, 7.0])
                .show(ui, |ui| {
                    for (k, v) in &c.stats {
                        ui.label(RichText::new(k).size(13.0).color(p.text_dim));
                        ui.label(RichText::new(v).font(theme::bold(13.5)).color(p.text));
                        ui.end_row();
                    }
                });
        });
        if let Some(n) = &c.note {
            ui.add_space(8.0);
            banner(ui, p, p.unknown, "ℹ", n);
        }
        ui.add_space(10.0);
        // Min / max / limits strip.
        egui::Frame::none()
            .fill(if p.dark { p.input_bg } else { p.track })
            .rounding(Rounding::same(8.0))
            .inner_margin(egui::Margin::symmetric(10.0, 6.0))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let item = |ui: &mut Ui, k: &str, v: String, strong: bool| {
                        ui.label(RichText::new(k).size(11.5).color(p.text_dim));
                        let t = RichText::new(v).size(11.5);
                        ui.label(if strong { t.strong().color(p.text) } else { t.color(p.text_dim) });
                        ui.add_space(10.0);
                    };
                    item(ui, "Min", c.min.map(|t| deg(t, celsius)).unwrap_or("--".into()), true);
                    item(ui, "Max", c.max.map(|t| deg(t, celsius)).unwrap_or("--".into()), true);
                    item(ui, "Warning", limit_text(c.warn, celsius), false);
                    item(ui, "Critical", limit_text(c.crit, celsius), false);
                });
            });
        if !c.bars.is_empty() {
            ui.add_space(10.0);
            ui.label(RichText::new(&c.bars_title).font(theme::bold(11.0)).color(p.text_dim));
            ui.add_space(2.0);
            let two = c.bars.len() > 6;
            if two {
                let half = c.bars.len().div_ceil(2);
                ui.columns(2, |cols| {
                    for (i, b) in c.bars.iter().enumerate() {
                        bar_row(&mut cols[if i < half { 0 } else { 1 }], p, b);
                    }
                });
            } else {
                for b in &c.bars {
                    bar_row(ui, p, b);
                }
            }
        }
    });
}

fn bar_row(ui: &mut Ui, p: &Palette, b: &(String, f32, String, Color32)) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 20.0), Sense::hover());
    let painter = ui.painter();
    let label_w = 84.0;
    let value_w = 58.0;
    painter.text(
        Pos2::new(rect.left(), rect.center().y),
        Align2::LEFT_CENTER,
        &b.0,
        theme::regular(12.0),
        p.text_dim,
    );
    painter.text(
        Pos2::new(rect.right(), rect.center().y),
        Align2::RIGHT_CENTER,
        &b.2,
        theme::bold(12.0),
        p.text,
    );
    let track = Rect::from_min_max(
        Pos2::new(rect.left() + label_w, rect.center().y - 3.0),
        Pos2::new((rect.right() - value_w).max(rect.left() + label_w + 10.0), rect.center().y + 3.0),
    );
    painter.rect_filled(track, Rounding::same(3.0), p.track);
    let mut fill = track;
    fill.set_width(track.width() * b.1.clamp(0.0, 1.0));
    if fill.width() > 0.5 {
        painter.rect_filled(fill, Rounding::same(3.0), b.3);
    }
}

fn usage_bar(ui: &mut Ui, p: &Palette, label: &str, used: u64, total: u64, color: Color32) {
    let frac = if total > 0 { used as f32 / total as f32 } else { 0.0 };
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).font(theme::bold(13.0)).color(p.text));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new(format!("{} of {} · {:.0}%", gb(used), gb(total), frac * 100.0))
                    .size(12.5)
                    .color(p.text_dim),
            );
        });
    });
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(egui::vec2(w, 7.0), Sense::hover());
    ui.painter().rect_filled(r, Rounding::same(3.5), p.track);
    let mut f = r;
    f.set_width(r.width() * frac.clamp(0.0, 1.0));
    ui.painter().rect_filled(f, Rounding::same(3.5), color);
    ui.add_space(10.0);
}

/// CPU and GPU temperature lines with a dashed warning line.
fn sys_chart(ui: &mut Ui, p: &Palette, pts: &[SysPoint], warn: i32, celsius: bool, height: f32) {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, height), Sense::hover());
    let painter = ui.painter();
    for i in 0..4 {
        let y = rect.top() + rect.height() * (i as f32 / 3.0);
        painter.line_segment([Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)], Stroke::new(1.0, p.track));
    }
    let vals: Vec<f32> = pts.iter().flat_map(|q| [q.cpu, q.gpu]).flatten().collect();
    if pts.len() < 2 || vals.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Not enough readings in this range yet",
            theme::regular(12.0),
            p.text_dim,
        );
        return;
    }
    let lo = (vals.iter().cloned().fold(f32::MAX, f32::min) - 5.0).min(30.0).floor();
    let hi = (vals.iter().cloned().fold(f32::MIN, f32::max) + 5.0).max(warn as f32 + 3.0).max(60.0).ceil();
    let t0 = pts.first().map(|q| q.t).unwrap_or(0);
    let t1 = pts.last().map(|q| q.t).unwrap_or(1).max(t0 + 1);
    let px = |t: i64| rect.left() + rect.width() * ((t - t0) as f32 / (t1 - t0) as f32);
    let py = |v: f32| rect.bottom() - rect.height() * ((v - lo) / (hi - lo));

    let y = py(warn as f32);
    painter.extend(Shape::dashed_line(
        &[Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
        Stroke::new(1.0, p.caution),
        6.0,
        5.0,
    ));
    // A gap of more than 5 buckets (e.g. the PC was off) breaks the line.
    let step = ((t1 - t0) / pts.len().max(1) as i64).max(1);
    for (pick, color) in [(0usize, p.accent), (1usize, p.accent2)] {
        let mut line: Vec<Pos2> = Vec::new();
        let mut last_t = None;
        for q in pts {
            let v = if pick == 0 { q.cpu } else { q.gpu };
            let gap = last_t.map(|lt: i64| q.t - lt > step * 5 + 10).unwrap_or(false);
            match v {
                Some(v) if !gap => line.push(Pos2::new(px(q.t), py(v))),
                Some(v) => {
                    if line.len() > 1 {
                        painter.add(Shape::line(std::mem::take(&mut line), Stroke::new(2.0, color)));
                    }
                    line.clear();
                    line.push(Pos2::new(px(q.t), py(v)));
                }
                None => {
                    if line.len() > 1 {
                        painter.add(Shape::line(std::mem::take(&mut line), Stroke::new(2.0, color)));
                    }
                    line.clear();
                }
            }
            last_t = Some(q.t);
        }
        if line.len() > 1 {
            painter.add(Shape::line(line, Stroke::new(2.0, color)));
        }
    }
    let unit = |v: f32| deg(v, celsius);
    painter.text(rect.left_top() + egui::vec2(2.0, 2.0), Align2::LEFT_TOP, unit(hi), theme::regular(10.5), p.text_dim);
    painter.text(rect.left_bottom() + egui::vec2(2.0, -2.0), Align2::LEFT_BOTTOM, unit(lo), theme::regular(10.5), p.text_dim);

    // Hover: values at the pointer.
    if let Some(pos) = resp.hover_pos() {
        let t = t0 + (((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) * (t1 - t0) as f32) as i64;
        if let Some(q) = pts.iter().min_by_key(|q| (q.t - t).abs()) {
            let x = px(q.t);
            painter.line_segment([Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())], Stroke::new(1.0, p.text_dim));
            let mut txt = Vec::new();
            if let Some(v) = q.cpu {
                txt.push(format!("CPU {}", unit(v)));
            }
            if let Some(v) = q.gpu {
                txt.push(format!("GPU {}", unit(v)));
            }
            let ago = (crate::history::now_unix() - q.t).max(0);
            let when = if ago < 90 {
                "now".to_string()
            } else if ago < 5400 {
                format!("{} min ago", ago / 60)
            } else if ago < 172_800 {
                format!("{} h ago", ago / 3600)
            } else {
                format!("{} days ago", ago / 86_400)
            };
            txt.push(when);
            let galley = painter.layout_no_wrap(txt.join("  ·  "), theme::regular(11.5), p.text);
            let size = galley.size() + egui::vec2(14.0, 8.0);
            let mut r = Rect::from_min_size(Pos2::new(x + 8.0, rect.top() + 4.0), size);
            if r.right() > rect.right() {
                r = r.translate(egui::vec2(-size.x - 16.0, 0.0));
            }
            painter.rect(r, Rounding::same(6.0), p.card, Stroke::new(1.0, p.border));
            painter.galley(r.min + egui::vec2(7.0, 4.0), galley, p.text);
        }
    }
}

/// Sample minute log for `--demo`.
fn demo_history(now: i64) -> Vec<SysPoint> {
    (0..(60 * 24 * 10))
        .map(|i| {
            let t = now - (60 * 24 * 10 - i) * 60;
            let k = i as f32;
            let day = ((t % 86_400) as f32 / 86_400.0 * std::f32::consts::TAU).sin();
            SysPoint {
                t,
                cpu: Some(50.0 + day * 8.0 + (k * 0.07).sin() * 4.0),
                gpu: Some(48.0 + day * 12.0 + (k * 0.05).cos() * 6.0),
            }
        })
        .collect()
}

/// Compact CPU / GPU card for the Overview.
struct MiniChip {
    label: &'static str,
    name: String,
    temp: Option<f32>,
    warn: i32,
    crit: i32,
    stats: [(&'static str, Option<String>); 4],
    note: Option<String>,
}

/// "SYSTEM" / "STORAGE" heading with a rule to the right.
fn group_heading(ui: &mut Ui, p: &Palette, text: &str) {
    ui.horizontal(|ui| {
        section_title(ui, p, text);
        let w = ui.available_width();
        let (r, _) = ui.allocate_exact_size(egui::vec2(w, 12.0), Sense::hover());
        ui.painter().line_segment(
            [Pos2::new(r.left() + 4.0, r.center().y), Pos2::new(r.right(), r.center().y)],
            Stroke::new(1.0, p.track),
        );
    });
}

/// Returns true when clicked.
fn mini_chip_card(ui: &mut Ui, p: &Palette, c: &MiniChip, celsius: bool) -> bool {
    let (col, status) = level_color(p, c.temp, c.warn, c.crit);
    let resp = card_frame(p).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            let frac = c.temp.map(|t| t / 100.0).unwrap_or(0.0);
            let center = c.temp.map(|t| deg(t, celsius)).unwrap_or_else(|| "--".into());
            ring(ui, p, 58.0, 6.0, frac, col, &center, "");
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.set_max_width((ui.available_width() - 70.0).max(80.0));
                ui.label(RichText::new(c.label).font(theme::bold(11.0)).color(p.text_dim));
                ui.add(egui::Label::new(RichText::new(&c.name).font(theme::bold(14.0)).color(p.text)).truncate());
                let line = match (&c.note, c.temp) {
                    (Some(n), None) => RichText::new(n).size(11.5).color(p.text_dim),
                    _ => RichText::new(status).font(theme::bold(12.0)).color(col),
                };
                ui.add(egui::Label::new(line).truncate());
            });
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                ui.label(RichText::new("Details ›").font(theme::bold(12.5)).color(p.accent));
            });
        });
        ui.add_space(4.0);
        let w = ui.available_width();
        let (r, _) = ui.allocate_exact_size(egui::vec2(w, 40.0), Sense::hover());
        let painter = ui.painter();
        painter.line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, p.track));
        for (k, (label, value)) in c.stats.iter().enumerate() {
            let x = r.left() + w * (k as f32 / 4.0);
            painter.text(Pos2::new(x, r.top() + 8.0), Align2::LEFT_TOP, *label, theme::regular(11.0), p.text_dim);
            painter.text(
                Pos2::new(x, r.top() + 22.0),
                Align2::LEFT_TOP,
                value.as_deref().unwrap_or("--"),
                theme::bold(13.5),
                p.text,
            );
        }
    });
    let click = ui.interact(resp.response.rect, ui.id().with(("mini-chip", c.label)), Sense::click());
    if click.hovered() {
        ui.painter()
            .rect_stroke(resp.response.rect, Rounding::same(14.0), Stroke::new(1.0, p.accent));
    }
    click.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}
