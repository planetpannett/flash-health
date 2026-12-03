//! Drive model, SMART interpretation and health evaluation.
//!
//! This module is pure Rust (std only). The platform specific code that talks
//! to the drives lives in `windows.rs`; `demo.rs` provides sample drives for
//! previewing the UI on machines without SMART access.

pub mod demo;
pub mod selftest;
#[cfg(any(windows, feature = "wincheck"))]
pub mod windows;

use std::fmt::Write as _;

/// Overall health verdict, ordered from best to worst (Unknown sorts first).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Health {
    Unknown,
    Good,
    Caution,
    Bad,
}

impl Health {
    pub fn label(self) -> &'static str {
        match self {
            Health::Good => "Good",
            Health::Caution => "Caution",
            Health::Bad => "Bad",
            Health::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Ata,
    Nvme,
    Other,
}

#[derive(Clone, Debug)]
pub struct SmartAttr {
    pub id: u8,
    pub name: String,
    /// Normalised value (ATA only).
    pub current: Option<u8>,
    pub worst: Option<u8>,
    pub threshold: Option<u8>,
    /// Raw bytes, little-endian (6 bytes for ATA).
    pub raw: Vec<u8>,
    /// Human friendly decoded raw value.
    pub raw_display: String,
    pub status: Health,
}

#[derive(Clone, Debug)]
pub struct Volume {
    pub letter: char,
    pub label: String,
    pub total: u64,
    pub free: u64,
}

/// A Storage Spaces virtual disk carved out of a pool.
#[derive(Clone, Debug)]
pub struct PoolVirtualDisk {
    pub name: String,
    /// e.g. "Mirror", "Simple", "Parity".
    pub resiliency: String,
    pub volumes: Vec<Volume>,
}

/// Storage pool a physical drive belongs to.
#[derive(Clone, Debug)]
pub struct PoolInfo {
    pub name: String,
    pub virtual_disks: Vec<PoolVirtualDisk>,
    /// Physical drive numbers of every drive in the pool.
    pub members: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct Disk {
    pub index: u32,
    pub model: String,
    pub serial: String,
    pub firmware: String,
    pub interface: String,
    pub transfer_mode: String,
    pub standard: String,
    pub protocol: Protocol,
    pub is_ssd: bool,
    pub removable: bool,
    pub size_bytes: u64,
    pub rotation_rpm: Option<u32>,
    pub features: Vec<(String, bool)>,
    pub volumes: Vec<Volume>,

    pub smart_available: bool,
    pub smart_note: Option<String>,
    pub attributes: Vec<SmartAttr>,

    pub temperature_c: Option<i32>,
    pub temp_warn_c: i32,
    pub temp_crit_c: i32,
    pub power_on_hours: Option<u64>,
    pub power_cycles: Option<u64>,
    pub host_reads_gb: Option<u64>,
    pub host_writes_gb: Option<u64>,
    pub nand_writes_gb: Option<u64>,
    /// Remaining life in percent (SSDs).
    pub life_percent: Option<u8>,
    pub health: Health,
    /// Set when this drive is a member of a Storage Spaces pool.
    pub pool: Option<PoolInfo>,
    /// Reallocated / pending / uncorrectable sector count at which a hard
    /// drive turns Caution (per-drive setting, default 1).
    pub sector_caution: u64,
    /// PCIe link for NVMe drives, e.g. "PCIe 4.0 x4 | PCIe 4.0 x4"
    /// (current | maximum).
    pub link: Option<String>,
    /// Read through a USB-to-SATA bridge.
    pub via_usb: bool,
    /// User chose to ignore this drive for the tray colour and notifications.
    pub ignored: bool,
}

impl Disk {
    pub fn new(index: u32) -> Self {
        Disk {
            index,
            model: String::new(),
            serial: String::new(),
            firmware: String::new(),
            interface: String::new(),
            transfer_mode: "----".into(),
            standard: "----".into(),
            protocol: Protocol::Other,
            is_ssd: false,
            removable: false,
            size_bytes: 0,
            rotation_rpm: None,
            features: Vec::new(),
            volumes: Vec::new(),
            smart_available: false,
            smart_note: None,
            attributes: Vec::new(),
            temperature_c: None,
            temp_warn_c: 50,
            temp_crit_c: 55,
            power_on_hours: None,
            power_cycles: None,
            host_reads_gb: None,
            host_writes_gb: None,
            nand_writes_gb: None,
            life_percent: None,
            health: Health::Unknown,
            pool: None,
            sector_caution: 1,
            link: None,
            via_usb: false,
            ignored: false,
        }
    }

    /// Stable identity used for settings and history files.
    pub fn key(&self) -> String {
        format!("{}|{}", self.model, self.serial)
    }

    /// Re-apply health rules with the user's per-drive overrides.
    pub fn apply_overrides(
        &mut self,
        temp_warn: Option<i32>,
        temp_crit: Option<i32>,
        sector_caution: Option<u64>,
        ignored: bool,
    ) {
        self.ignored = ignored;
        if let Some(sc) = sector_caution {
            self.sector_caution = sc.max(1);
            if self.protocol == Protocol::Ata && self.smart_available {
                evaluate_ata_health(self);
            }
        }
        if let Some(w) = temp_warn {
            self.temp_warn_c = w;
        }
        if let Some(c) = temp_crit {
            self.temp_crit_c = c.max(self.temp_warn_c + 1);
        }
    }

    /// Raw value of an ATA attribute, or an NVMe counter by id.
    pub fn raw_of(&self, id: u8) -> Option<u64> {
        self.attributes.iter().find(|a| a.id == id).map(|a| raw_u64(&a.raw, 6))
    }

    /// Reallocated + pending + uncorrectable sectors (ATA), or media errors
    /// (NVMe). Used to notice warning counts going up.
    pub fn warning_count(&self) -> u64 {
        match self.protocol {
            Protocol::Nvme => self.raw_of(0x0E).unwrap_or(0),
            _ => [0x05u8, 0xC5, 0xC6]
                .iter()
                .filter_map(|id| {
                    let a = self.attributes.iter().find(|a| a.id == *id)?;
                    if a.raw.iter().take(4).all(|b| *b == 0xFF) {
                        None
                    } else {
                        Some(raw_u64(&a.raw, 2))
                    }
                })
                .sum(),
        }
    }

    /// Number of attributes flagged Caution or Bad.
    pub fn issue_count(&self) -> usize {
        self.attributes
            .iter()
            .filter(|a| matches!(a.status, Health::Caution | Health::Bad))
            .count()
    }

    /// Short location text for lists: drive letters, or the pool name.
    pub fn location(&self) -> String {
        if !self.volumes.is_empty() {
            self.letters()
        } else if let Some(p) = &self.pool {
            format!("Pool: {}", p.name)
        } else {
            String::new()
        }
    }

    pub fn letters(&self) -> String {
        if self.volumes.is_empty() {
            return String::new();
        }
        self.volumes
            .iter()
            .map(|v| format!("{}:", v.letter))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn kind_label(&self) -> &'static str {
        match (self.protocol, self.is_ssd) {
            (Protocol::Nvme, _) => "NVMe SSD",
            (_, true) => "SATA SSD",
            (Protocol::Ata, false) => "Hard drive",
            _ => {
                if self.removable {
                    "Removable"
                } else {
                    "Drive"
                }
            }
        }
    }

    pub fn temp_status(&self) -> Health {
        match self.temperature_c {
            None => Health::Unknown,
            Some(t) if t >= self.temp_crit_c => Health::Bad,
            Some(t) if t >= self.temp_warn_c => Health::Caution,
            Some(_) => Health::Good,
        }
    }
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

pub fn format_capacity(bytes: u64) -> String {
    // Drive makers use decimal units.
    let b = bytes as f64;
    if b >= 1e12 {
        format!("{:.1} TB", b / 1e12)
    } else if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else {
        format!("{} B", bytes)
    }
}

pub fn format_gb(gb: u64) -> String {
    if gb >= 1000 {
        format!("{:.2} TB", gb as f64 / 1000.0)
    } else {
        format!("{} GB", gb)
    }
}

pub fn format_hours(h: u64) -> String {
    let days = h / 24;
    if days >= 365 {
        format!("{:.1} years", days as f64 / 365.0)
    } else {
        format!("{} days", days)
    }
}

pub fn raw_hex(raw: &[u8]) -> String {
    raw.iter().rev().map(|b| format!("{:02X}", b)).collect()
}

pub fn raw_u64(raw: &[u8], bytes: usize) -> u64 {
    let mut v = 0u64;
    for (i, b) in raw.iter().take(bytes.min(8)).enumerate() {
        v |= (*b as u64) << (8 * i);
    }
    v
}

pub fn group_digits(n: u128) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

// ---------------------------------------------------------------------------
// ATA SMART attribute names
// ---------------------------------------------------------------------------

pub fn ata_attr_name(id: u8, ssd: bool) -> &'static str {
    if ssd {
        let n = match id {
            0xA0 => Some("Uncorrectable Sectors (R/W)"),
            0xA1 => Some("Valid Spare Blocks"),
            0xA3 => Some("Initial Invalid Blocks"),
            0xA4 => Some("Total TLC Erase Count"),
            0xA5 => Some("Maximum Erase Count"),
            0xA6 => Some("Minimum Erase Count"),
            0xA7 => Some("Average Erase Count"),
            0xA8 => Some("Max NAND Erase Count Spec"),
            0xA9 => Some("Remaining Life"),
            0xAA => Some("Available Reserved Space"),
            0xAB => Some("Program Fail Count"),
            0xAC => Some("Erase Fail Count"),
            0xAD => Some("Wear Leveling Count"),
            0xAE => Some("Unexpected Power Loss Count"),
            0xAF => Some("Power Loss Protection Failure"),
            0xB0 => Some("Erase Fail Count"),
            0xB1 => Some("Wear Range Delta / Wear Leveling"),
            0xB2 => Some("Used Reserved Block Count"),
            0xB3 => Some("Used Reserved Block Count (Total)"),
            0xB4 => Some("Unused Reserved Block Count"),
            0xB5 => Some("Program Fail Count"),
            0xB6 => Some("Erase Fail Count"),
            0xB7 => Some("SATA Downshift Error Count"),
            0xBB => Some("Reported Uncorrectable Errors"),
            0xC0 => Some("Unsafe Shutdown Count"),
            0xC3 => Some("ECC Error Rate"),
            0xC4 => Some("Reallocation Event Count"),
            0xC7 => Some("CRC Error Count"),
            0xCA => Some("Percent Lifetime Remaining"),
            0xCE => Some("Write Error Rate"),
            0xD2 => Some("Successful RAIN Recovery Count"),
            0xE6 => Some("Drive Life Protection Status"),
            0xE7 => Some("SSD Life Left"),
            0xE8 => Some("Available Reserved Space"),
            0xE9 => Some("Media Wearout Indicator"),
            0xEA => Some("Average / Max Erase Count"),
            0xEB => Some("Good Block / System Free Count"),
            0xF1 => Some("Total Host Writes"),
            0xF2 => Some("Total Host Reads"),
            0xF3 => Some("Total Host Writes (Expanded)"),
            0xF4 => Some("Total Host Reads (Expanded)"),
            0xF5 => Some("Remaining Rated Write Endurance"),
            0xF6 => Some("Cumulative Host Sectors Written"),
            0xF9 => Some("Total NAND Writes"),
            0xFA => Some("Read Error Retry Rate"),
            _ => None,
        };
        if let Some(n) = n {
            return n;
        }
    }
    match id {
        0x01 => "Read Error Rate",
        0x02 => "Throughput Performance",
        0x03 => "Spin-Up Time",
        0x04 => "Start/Stop Count",
        0x05 => "Reallocated Sectors Count",
        0x06 => "Read Channel Margin",
        0x07 => "Seek Error Rate",
        0x08 => "Seek Time Performance",
        0x09 => "Power-On Hours",
        0x0A => "Spin Retry Count",
        0x0B => "Recalibration Retries",
        0x0C => "Power Cycle Count",
        0x0D => "Soft Read Error Rate",
        0x16 => "Current Helium Level",
        0x17 => "Helium Condition Lower",
        0x18 => "Helium Condition Upper",
        0xAA => "Available Reserved Space",
        0xAB => "Program Fail Count",
        0xAC => "Erase Fail Count",
        0xAE => "Unexpected Power Loss Count",
        0xB7 => "SATA Downshift Error Count",
        0xB8 => "End-to-End Error",
        0xBB => "Reported Uncorrectable Errors",
        0xBC => "Command Timeout",
        0xBD => "High Fly Writes",
        0xBE => "Airflow Temperature",
        0xBF => "G-Sense Error Rate",
        0xC0 => "Power-off Retract Count",
        0xC1 => "Load/Unload Cycle Count",
        0xC2 => "Temperature",
        0xC3 => "Hardware ECC Recovered",
        0xC4 => "Reallocation Event Count",
        0xC5 => "Current Pending Sector Count",
        0xC6 => "Uncorrectable Sector Count",
        0xC7 => "UltraDMA CRC Error Count",
        0xC8 => "Write Error Rate",
        0xC9 => "Soft Read Error Rate",
        0xCA => "Data Address Mark Error",
        0xCB => "Run Out Cancel",
        0xCC => "Soft ECC Correction",
        0xCD => "Thermal Asperity Rate",
        0xCE => "Flying Height",
        0xCF => "Spin High Current",
        0xD0 => "Spin Buzz",
        0xD1 => "Offline Seek Performance",
        0xD3 => "Vibration During Write",
        0xD4 => "Shock During Write",
        0xDC => "Disk Shift",
        0xDD => "G-Sense Error Rate",
        0xDE => "Loaded Hours",
        0xDF => "Load/Unload Retry Count",
        0xE0 => "Load Friction",
        0xE1 => "Load/Unload Cycle Count",
        0xE2 => "Load 'In'-time",
        0xE3 => "Torque Amplification Count",
        0xE4 => "Power-Off Retract Cycle",
        0xE6 => "GMR Head Amplitude",
        0xE7 => "Temperature",
        0xF0 => "Head Flying Hours",
        0xF1 => "Total Host Writes",
        0xF2 => "Total Host Reads",
        0xFA => "Read Error Retry Rate",
        0xFE => "Free Fall Protection",
        _ => "Vendor Specific",
    }
}

/// Attributes for which a normalised value below threshold indicates failure
/// on hard drives (mirrors the set CrystalDiskInfo treats as meaningful).
fn hdd_threshold_matters(id: u8) -> bool {
    matches!(id,
        0x01..=0x0D | 0x16 | 0xBB..=0xBD | 0xBF..=0xC1 | 0xC3..=0xD1 |
        0xD3..=0xD4 | 0xDC..=0xE4 | 0xE6..=0xE7 | 0xF0 | 0xFA | 0xFE)
}

/// Life attributes, checked in priority order for SATA SSDs.
const LIFE_ATTRS: [u8; 7] = [0xE7, 0xA9, 0xB1, 0xCA, 0xE9, 0xAD, 0xE8];

/// Remaining life percent at or below which an SSD is flagged "Caution".
pub const LIFE_CAUTION: u8 = 10;

/// Build the ATA attribute list from the raw 512-byte SMART data and
/// thresholds sectors, then derive temperature, hours, life and health.
pub fn apply_ata_smart(disk: &mut Disk, data: &[u8], thresholds: Option<&[u8]>) {
    disk.attributes.clear();
    if data.len() < 362 {
        return;
    }
    let ssd = disk.is_ssd;
    for i in 0..30 {
        let o = 2 + i * 12;
        let id = data[o];
        if id == 0 {
            continue;
        }
        let current = data[o + 3];
        let worst = data[o + 4];
        let raw = data[o + 5..o + 11].to_vec();
        let threshold = thresholds.and_then(|t| {
            if t.len() < 362 {
                return None;
            }
            (0..30).map(|k| 2 + k * 12).find(|&to| t[to] == id).map(|to| t[to + 1])
        });
        let raw_display = decode_ata_raw(id, &raw, ssd);
        disk.attributes.push(SmartAttr {
            id,
            name: ata_attr_name(id, ssd).to_string(),
            current: Some(current),
            worst: Some(worst),
            threshold,
            raw,
            raw_display,
            status: Health::Good,
        });
    }
    disk.smart_available = !disk.attributes.is_empty();
    derive_ata_metrics(disk);
    evaluate_ata_health(disk);
}

fn decode_ata_raw(id: u8, raw: &[u8], ssd: bool) -> String {
    match id {
        0xC2 | 0xBE => format!("{} °C", raw[0]),
        0xE7 if !ssd => format!("{} °C", raw[0]),
        0x09 => group_digits(raw_u64(raw, 4) as u128) + " h",
        _ => group_digits(raw_u64(raw, 6) as u128),
    }
}

fn find<'a>(disk: &'a Disk, id: u8) -> Option<&'a SmartAttr> {
    disk.attributes.iter().find(|a| a.id == id)
}

fn derive_ata_metrics(disk: &mut Disk) {
    let ssd = disk.is_ssd;
    // Temperature: 0xC2, then 0xBE (airflow), then 0xE7 on hard drives.
    let mut temp = None;
    for id in [0xC2u8, 0xBE] {
        if let Some(a) = find(disk, id) {
            let t = a.raw[0] as i32;
            if t > 0 && t < 120 {
                temp = Some(t);
                break;
            }
        }
    }
    if temp.is_none() && !ssd {
        if let Some(a) = find(disk, 0xE7) {
            let t = a.raw[0] as i32;
            if t > 0 && t < 120 {
                temp = Some(t);
            }
        }
    }
    disk.temperature_c = temp;
    disk.power_on_hours = find(disk, 0x09).map(|a| raw_u64(&a.raw, 4));
    disk.power_cycles = find(disk, 0x0C).map(|a| raw_u64(&a.raw, 4));

    if ssd {
        // Host writes/reads: 0xF1 / 0xF2 are usually reported in LBAs (512 B)
        // on most controllers, or already in GB / 32 MB units on some. We use
        // a heuristic: a value that would exceed a petabyte as GB is LBAs.
        let to_gb = |v: u64| -> u64 {
            if v > 10_000_000 {
                v.saturating_mul(512) / 1_000_000_000
            } else {
                v
            }
        };
        disk.host_writes_gb = find(disk, 0xF1).map(|a| to_gb(raw_u64(&a.raw, 6)));
        disk.host_reads_gb = find(disk, 0xF2).map(|a| to_gb(raw_u64(&a.raw, 6)));
        disk.nand_writes_gb = find(disk, 0xF9).map(|a| raw_u64(&a.raw, 6));

        let mut life = None;
        for id in LIFE_ATTRS {
            if let Some(a) = find(disk, id) {
                if let Some(c) = a.current {
                    if (1..=100).contains(&c) {
                        life = Some(c);
                        break;
                    }
                }
            }
        }
        disk.life_percent = life;
    }
}

pub fn evaluate_ata_health(disk: &mut Disk) {
    let ssd = disk.is_ssd;
    let sector_caution = disk.sector_caution.max(1);
    let mut verdict = Health::Good;
    let mut any_threshold = false;

    for a in disk.attributes.iter_mut() {
        let mut st = Health::Good;
        if let (Some(cur), Some(th)) = (a.current, a.threshold) {
            if th != 0 {
                any_threshold = true;
            }
            // Temperature thresholds are unreliable on many drives; skip.
            let ignore = a.id == 0xC2;
            let relevant = if ssd { true } else { hdd_threshold_matters(a.id) };
            if !ignore && relevant && th != 0 && cur < th {
                st = Health::Bad;
            }
        }
        if !ssd && matches!(a.id, 0x05 | 0xC5 | 0xC6) {
            let raw = raw_u64(&a.raw, 2);
            let saturated = a.raw.iter().take(4).all(|b| *b == 0xFF);
            if raw >= sector_caution && !saturated && st == Health::Good {
                st = Health::Caution;
            }
        }
        a.status = st;
        if st > verdict {
            verdict = st;
        }
    }

    if ssd {
        if let Some(life) = disk.life_percent {
            for a in disk.attributes.iter_mut() {
                if LIFE_ATTRS.contains(&a.id)
                    && a.current == Some(life)
                    && life <= LIFE_CAUTION
                    && a.status == Health::Good
                {
                    a.status = Health::Caution;
                }
            }
            if life == 0 {
                verdict = Health::Bad;
            } else if life <= LIFE_CAUTION && verdict < Health::Caution {
                verdict = Health::Caution;
            }
        }
    }

    if disk.attributes.is_empty() || (!ssd && !any_threshold) {
        verdict = Health::Unknown;
    }
    disk.health = verdict;

    if ssd {
        disk.temp_warn_c = 60;
        disk.temp_crit_c = 70;
    } else {
        disk.temp_warn_c = 50;
        disk.temp_crit_c = 55;
    }
}

// ---------------------------------------------------------------------------
// NVMe
// ---------------------------------------------------------------------------

fn le_u128(b: &[u8]) -> u128 {
    let mut v = 0u128;
    for (i, x) in b.iter().take(16).enumerate() {
        v |= (*x as u128) << (8 * i);
    }
    v
}

fn le_u16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Parse the 512-byte NVMe SMART / Health Information log (page 02h).
/// `wctemp_k` / `cctemp_k` come from Identify Controller (0 = not reported).
pub fn apply_nvme_health(disk: &mut Disk, log: &[u8], wctemp_k: u16, cctemp_k: u16) {
    disk.attributes.clear();
    if log.len() < 232 {
        return;
    }
    let crit = log[0];
    let temp_k = le_u16(&log[1..3]);
    let spare = log[3];
    let spare_th = log[4];
    let used = log[5];
    let dur = le_u128(&log[32..48]);
    let duw = le_u128(&log[48..64]);

    let k2c = |k: u16| -> i32 { k as i32 - 273 };
    let push = |attrs: &mut Vec<SmartAttr>, id: u8, name: &str, raw: Vec<u8>, disp: String, st: Health| {
        attrs.push(SmartAttr {
            id,
            name: name.to_string(),
            current: None,
            worst: None,
            threshold: None,
            raw,
            raw_display: disp,
            status: st,
        });
    };

    let mut a = Vec::new();
    let crit_desc = if crit == 0 {
        "None".to_string()
    } else {
        let mut parts = Vec::new();
        if crit & 0x01 != 0 {
            parts.push("spare low");
        }
        if crit & 0x02 != 0 {
            parts.push("temperature");
        }
        if crit & 0x04 != 0 {
            parts.push("reliability degraded");
        }
        if crit & 0x08 != 0 {
            parts.push("read-only");
        }
        if crit & 0x10 != 0 {
            parts.push("backup failed");
        }
        if crit & 0x20 != 0 {
            parts.push("PMR read-only");
        }
        format!("0x{:02X} ({})", crit, parts.join(", "))
    };
    push(
        &mut a,
        0x01,
        "Critical Warning",
        vec![crit],
        crit_desc,
        if crit != 0 { Health::Bad } else { Health::Good },
    );
    push(
        &mut a,
        0x02,
        "Composite Temperature",
        log[1..3].to_vec(),
        if temp_k > 0 {
            format!("{} °C", k2c(temp_k))
        } else {
            "—".into()
        },
        Health::Good,
    );
    let spare_st = if spare_th > 0 && spare_th <= 100 && spare < spare_th {
        Health::Bad
    } else if spare_th > 0 && spare_th < 100 && spare == spare_th {
        Health::Caution
    } else {
        Health::Good
    };
    push(
        &mut a,
        0x03,
        "Available Spare",
        vec![spare],
        format!("{} %", spare),
        spare_st,
    );
    push(
        &mut a,
        0x04,
        "Available Spare Threshold",
        vec![spare_th],
        format!("{} %", spare_th),
        Health::Good,
    );
    let life = 100u8.saturating_sub(used.min(100));
    let used_st = if life == 0 {
        Health::Bad
    } else if life <= LIFE_CAUTION {
        Health::Caution
    } else {
        Health::Good
    };
    push(
        &mut a,
        0x05,
        "Percentage Used",
        vec![used],
        format!("{} %", used),
        used_st,
    );

    let big = |off: usize| le_u128(&log[off..off + 16]);
    let names16: [(u8, &str, usize); 9] = [
        (0x06, "Data Units Read", 32),
        (0x07, "Data Units Written", 48),
        (0x08, "Host Read Commands", 64),
        (0x09, "Host Write Commands", 80),
        (0x0A, "Controller Busy Time", 96),
        (0x0B, "Power Cycles", 112),
        (0x0C, "Power On Hours", 128),
        (0x0D, "Unsafe Shutdowns", 144),
        (0x0E, "Media and Data Integrity Errors", 160),
    ];
    for (id, name, off) in names16 {
        let v = big(off);
        let disp = match id {
            0x06 | 0x07 => format!(
                "{}  ({})",
                group_digits(v),
                format_gb((v * 512_000 / 1_000_000_000) as u64)
            ),
            0x0A => format!("{} min", group_digits(v)),
            0x0C => format!("{} h", group_digits(v)),
            _ => group_digits(v),
        };
        let st = if id == 0x0E && v > 0 {
            Health::Caution
        } else {
            Health::Good
        };
        push(&mut a, id, name, log[off..off + 16].to_vec(), disp, st);
    }
    let errs = big(176);
    push(
        &mut a,
        0x0F,
        "Error Information Log Entries",
        log[176..192].to_vec(),
        group_digits(errs),
        Health::Good,
    );
    let wt = le_u32(&log[192..196]);
    let ct = le_u32(&log[196..200]);
    push(
        &mut a,
        0x10,
        "Warning Composite Temp Time",
        log[192..196].to_vec(),
        format!("{} min", wt),
        Health::Good,
    );
    push(
        &mut a,
        0x11,
        "Critical Composite Temp Time",
        log[196..200].to_vec(),
        format!("{} min", ct),
        Health::Good,
    );
    for s in 0..8usize {
        let off = 200 + s * 2;
        let k = le_u16(&log[off..off + 2]);
        if k > 0 {
            push(
                &mut a,
                0x12 + s as u8,
                &format!("Temperature Sensor {}", s + 1),
                log[off..off + 2].to_vec(),
                format!("{} °C", k2c(k)),
                Health::Good,
            );
        }
    }

    disk.attributes = a;
    disk.smart_available = true;
    disk.temperature_c = if temp_k > 200 { Some(k2c(temp_k)) } else { None };
    disk.power_on_hours = Some(big(128) as u64);
    disk.power_cycles = Some(big(112) as u64);
    disk.host_reads_gb = Some((dur * 512_000 / 1_000_000_000) as u64);
    disk.host_writes_gb = Some((duw * 512_000 / 1_000_000_000) as u64);
    disk.life_percent = Some(life);

    // Temperature thresholds from the controller when it reports sane ones.
    let wc = if wctemp_k > 273 { k2c(wctemp_k) } else { 0 };
    let cc = if cctemp_k > 273 { k2c(cctemp_k) } else { 0 };
    disk.temp_warn_c = if (50..=95).contains(&wc) { wc } else { 70 };
    disk.temp_crit_c = if (55..=110).contains(&cc) && cc > disk.temp_warn_c {
        cc
    } else {
        disk.temp_warn_c + 10
    };

    // Verdict.
    let lower = disk.model.to_ascii_lowercase();
    if lower.starts_with("vmware") || lower.starts_with("qemu") || lower.starts_with("parallels") {
        disk.health = Health::Unknown;
        return;
    }
    let mut v = Health::Good;
    for x in &disk.attributes {
        if x.status > v {
            v = x.status;
        }
    }
    disk.health = v;
}

// ---------------------------------------------------------------------------
// ATA IDENTIFY DEVICE parsing
// ---------------------------------------------------------------------------

pub fn ata_string(id: &[u8], word_start: usize, words: usize) -> String {
    let mut s = Vec::with_capacity(words * 2);
    for w in word_start..word_start + words {
        let o = w * 2;
        if o + 1 >= id.len() {
            break;
        }
        s.push(id[o + 1]);
        s.push(id[o]);
    }
    String::from_utf8_lossy(&s)
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

fn word(id: &[u8], w: usize) -> u16 {
    u16::from_le_bytes([id[w * 2], id[w * 2 + 1]])
}

/// Fill model / serial / firmware / features from a 512-byte IDENTIFY block.
pub fn apply_ata_identify(disk: &mut Disk, id: &[u8]) {
    if id.len() < 512 {
        return;
    }
    let model = ata_string(id, 27, 20);
    if !model.is_empty() {
        disk.model = model;
    }
    let serial = ata_string(id, 10, 10);
    if !serial.is_empty() {
        disk.serial = serial;
    }
    let fw = ata_string(id, 23, 4);
    if !fw.is_empty() {
        disk.firmware = fw;
    }

    let w82 = word(id, 82);
    let w83 = word(id, 83);
    let w85 = word(id, 85);
    let w76 = word(id, 76);
    let w77 = word(id, 77);
    let w169 = word(id, 169);
    let w217 = word(id, 217);
    let w222 = word(id, 222);
    let w80 = word(id, 80);

    let valid = |w: u16| w != 0 && w != 0xFFFF;

    // Rotation rate.
    if w217 == 1 {
        disk.is_ssd = true;
        disk.rotation_rpm = None;
    } else if (0x0401..0xFFFF).contains(&w217) {
        disk.rotation_rpm = Some(w217 as u32);
    }

    // Size from 48-bit LBA count when the geometry call failed.
    if disk.size_bytes == 0 {
        let lba48 = (word(id, 100) as u64)
            | ((word(id, 101) as u64) << 16)
            | ((word(id, 102) as u64) << 32)
            | ((word(id, 103) as u64) << 48);
        let lba28 = (word(id, 60) as u64) | ((word(id, 61) as u64) << 16);
        disk.size_bytes = lba48.max(lba28) * 512;
    }

    // Standard.
    if valid(w80) {
        let std = if w80 & (1 << 12) != 0 {
            "ACS-5"
        } else if w80 & (1 << 11) != 0 {
            "ACS-4"
        } else if w80 & (1 << 10) != 0 {
            "ACS-3"
        } else if w80 & (1 << 9) != 0 {
            "ACS-2"
        } else if w80 & (1 << 8) != 0 {
            "ATA8-ACS"
        } else if w80 & (1 << 7) != 0 {
            "ATA/ATAPI-7"
        } else {
            "ATA"
        };
        let mut s = std.to_string();
        if valid(w222) && (w222 >> 12) == 1 {
            let sata = if w222 & (1 << 10) != 0 {
                "SATA 3.5"
            } else if w222 & (1 << 9) != 0 {
                "SATA 3.4"
            } else if w222 & (1 << 8) != 0 {
                "SATA 3.3"
            } else if w222 & (1 << 7) != 0 {
                "SATA 3.2"
            } else if w222 & (1 << 6) != 0 {
                "SATA 3.1"
            } else if w222 & (1 << 5) != 0 {
                "SATA 3.0"
            } else if w222 & (1 << 4) != 0 {
                "SATA 2.6"
            } else {
                "SATA"
            };
            s = format!("{} | {}", s, sata);
        }
        disk.standard = s;
    }

    // Transfer mode (current | supported).
    if valid(w76) {
        let max = if w76 & (1 << 3) != 0 {
            "SATA/600"
        } else if w76 & (1 << 2) != 0 {
            "SATA/300"
        } else if w76 & (1 << 1) != 0 {
            "SATA/150"
        } else {
            "----"
        };
        let cur = match (w77 >> 1) & 0x7 {
            3 => "SATA/600",
            2 => "SATA/300",
            1 => "SATA/150",
            _ => "----",
        };
        disk.transfer_mode = format!("{} | {}", cur, max);
    }

    let mut f = Vec::new();
    if valid(w82) {
        f.push(("S.M.A.R.T.".to_string(), w82 & 1 != 0));
    }
    if valid(w83) {
        f.push(("48-bit LBA".to_string(), w83 & (1 << 10) != 0));
        f.push(("APM".to_string(), w83 & (1 << 3) != 0));
    }
    if valid(w76) {
        f.push(("NCQ".to_string(), w76 & (1 << 8) != 0));
    }
    if valid(w169) || disk.is_ssd {
        f.push(("TRIM".to_string(), w169 & 1 != 0));
    }
    if valid(w82) && valid(w85) {
        f.push(("Write Cache".to_string(), w82 & (1 << 5) != 0 && w85 & (1 << 5) != 0));
    }
    disk.features = f;
}

/// Model / serial / firmware from NVMe Identify Controller (4096 bytes).
/// Returns (WCTEMP, CCTEMP) in Kelvin.
pub fn apply_nvme_identify(disk: &mut Disk, id: &[u8]) -> (u16, u16) {
    if id.len() < 512 {
        return (0, 0);
    }
    let clean = |b: &[u8]| -> String {
        String::from_utf8_lossy(b)
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .to_string()
    };
    let sn = clean(&id[4..24]);
    let mn = clean(&id[24..64]);
    let fr = clean(&id[64..72]);
    if !mn.is_empty() {
        disk.model = mn;
    }
    if !sn.is_empty() {
        disk.serial = sn;
    }
    if !fr.is_empty() {
        disk.firmware = fr;
    }
    let ver = le_u32(&id[80..84]);
    let major = ver >> 16;
    let minor = (ver >> 8) & 0xFF;
    if major > 0 {
        disk.standard = format!("NVM Express {}.{}", major, minor);
    }
    let oncs = le_u16(&id[520..522]);
    let vwc = id[525];
    disk.features = vec![
        ("S.M.A.R.T.".to_string(), true),
        ("TRIM".to_string(), oncs & (1 << 2) != 0),
        ("Write Cache".to_string(), vwc & 1 != 0),
    ];
    (le_u16(&id[266..268]), le_u16(&id[268..270]))
}

// ---------------------------------------------------------------------------
// Text report
// ---------------------------------------------------------------------------

pub fn text_report(disks: &[Disk], celsius: bool) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "Flash Health report");
    let _ = writeln!(s, "{}", "=".repeat(60));
    for d in disks {
        let _ = writeln!(s);
        let _ = writeln!(s, "({}) {}", d.index, d.model);
        let _ = writeln!(s, "{}", "-".repeat(60));
        let kv = |s: &mut String, k: &str, v: &str| {
            let _ = writeln!(s, "{:>18} : {}", k, v);
        };
        kv(&mut s, "Model", &d.model);
        kv(&mut s, "Firmware", &d.firmware);
        kv(&mut s, "Serial Number", &d.serial);
        kv(&mut s, "Disk Size", &format_capacity(d.size_bytes));
        kv(&mut s, "Type", d.kind_label());
        kv(&mut s, "Interface", &d.interface);
        kv(&mut s, "Transfer Mode", &d.transfer_mode);
        kv(&mut s, "Standard", &d.standard);
        kv(&mut s, "Drive Letter", &d.letters());
        if let Some(p) = &d.pool {
            let vds: Vec<String> = p
                .virtual_disks
                .iter()
                .map(|v| {
                    let letters: Vec<String> = v.volumes.iter().map(|x| format!("{}:", x.letter)).collect();
                    format!("{} ({}) {}", v.name, v.resiliency, letters.join(" "))
                })
                .collect();
            kv(&mut s, "Storage Pool", &format!("{}  ->  {}", p.name, vds.join(", ")));
        }
        if let Some(r) = d.rotation_rpm {
            kv(&mut s, "Rotation Rate", &format!("{} RPM", r));
        }
        let feats: Vec<String> = d.features.iter().filter(|f| f.1).map(|f| f.0.clone()).collect();
        kv(&mut s, "Features", &feats.join(", "));
        if let Some(h) = d.power_on_hours {
            kv(&mut s, "Power On Hours", &format!("{} h", group_digits(h as u128)));
        }
        if let Some(c) = d.power_cycles {
            kv(&mut s, "Power On Count", &group_digits(c as u128));
        }
        if let Some(r) = d.host_reads_gb {
            kv(&mut s, "Host Reads", &format_gb(r));
        }
        if let Some(w) = d.host_writes_gb {
            kv(&mut s, "Host Writes", &format_gb(w));
        }
        if let Some(t) = d.temperature_c {
            kv(&mut s, "Temperature", &format_temp(t, celsius));
        }
        let health = match d.life_percent {
            Some(l) => format!("{} ({} %)", d.health.label(), l),
            None => d.health.label().to_string(),
        };
        kv(&mut s, "Health Status", &health);
        if !d.attributes.is_empty() {
            let _ = writeln!(s);
            if d.protocol == Protocol::Nvme {
                let _ = writeln!(s, "ID  Attribute                          Value");
                for a in &d.attributes {
                    let _ = writeln!(s, "{:02X}  {:<34} {}", a.id, a.name, a.raw_display);
                }
            } else {
                let _ = writeln!(s, "ID Cur Wor Thr RawValues(6)  Attribute");
                for a in &d.attributes {
                    let _ = writeln!(
                        s,
                        "{:02X} {:>3} {:>3} {:>3} {}  {}",
                        a.id,
                        a.current.unwrap_or(0),
                        a.worst.unwrap_or(0),
                        a.threshold.map(|t| t.to_string()).unwrap_or_else(|| "-".into()),
                        raw_hex(&a.raw),
                        a.name
                    );
                }
            }
        }
    }
    s
}

pub fn format_temp(c: i32, celsius: bool) -> String {
    if celsius {
        format!("{} °C", c)
    } else {
        format!("{} °F", c * 9 / 5 + 32)
    }
}

/// Scan all drives using the platform backend (or demo data elsewhere).
pub fn scan(demo: bool) -> Vec<Disk> {
    if demo {
        return demo::sample();
    }
    #[cfg(windows)]
    {
        windows::scan()
    }
    #[cfg(not(windows))]
    {
        demo::sample()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ata_block(entries: &[(u8, u8, u8, [u8; 6])]) -> Vec<u8> {
        let mut d = vec![0u8; 512];
        for (i, (id, cur, worst, raw)) in entries.iter().enumerate() {
            let o = 2 + i * 12;
            d[o] = *id;
            d[o + 3] = *cur;
            d[o + 4] = *worst;
            d[o + 5..o + 11].copy_from_slice(raw);
        }
        d
    }

    fn thr_block(entries: &[(u8, u8)]) -> Vec<u8> {
        let mut d = vec![0u8; 512];
        for (i, (id, t)) in entries.iter().enumerate() {
            let o = 2 + i * 12;
            d[o] = *id;
            d[o + 1] = *t;
        }
        d
    }

    #[test]
    fn hdd_good_and_caution() {
        let mut d = Disk::new(0);
        let data = ata_block(&[
            (0x05, 100, 100, [0, 0, 0, 0, 0, 0]),
            (0x09, 90, 90, [0x10, 0x27, 0, 0, 0, 0]),
            (0xC2, 36, 50, [36, 0, 0, 0, 0, 0]),
        ]);
        let thr = thr_block(&[(0x05, 36), (0x09, 0), (0xC2, 0)]);
        apply_ata_smart(&mut d, &data, Some(&thr));
        assert_eq!(d.health, Health::Good);
        assert_eq!(d.temperature_c, Some(36));
        assert_eq!(d.power_on_hours, Some(10000));

        let data = ata_block(&[(0x05, 100, 100, [8, 0, 0, 0, 0, 0])]);
        apply_ata_smart(&mut d, &data, Some(&thr));
        assert_eq!(d.health, Health::Caution);

        let data = ata_block(&[(0x05, 20, 20, [8, 0, 0, 0, 0, 0])]);
        apply_ata_smart(&mut d, &data, Some(&thr));
        assert_eq!(d.health, Health::Bad);
    }

    #[test]
    fn ssd_life() {
        let mut d = Disk::new(0);
        d.is_ssd = true;
        let data = ata_block(&[(0xB1, 8, 8, [0; 6]), (0xF1, 100, 100, [0x00, 0xCA, 0x9A, 0x3B, 0, 0])]);
        let thr = thr_block(&[(0xB1, 0), (0xF1, 0)]);
        apply_ata_smart(&mut d, &data, Some(&thr));
        assert_eq!(d.life_percent, Some(8));
        assert_eq!(d.health, Health::Caution);
        // 1,000,000,000 LBAs * 512 = 512 GB
        assert_eq!(d.host_writes_gb, Some(512));
    }

    #[test]
    fn nvme_parse() {
        let mut d = Disk::new(1);
        let mut log = vec![0u8; 512];
        log[1..3].copy_from_slice(&(273u16 + 41).to_le_bytes());
        log[3] = 100;
        log[4] = 10;
        log[5] = 3;
        log[48..56].copy_from_slice(&(2_000_000u64).to_le_bytes());
        log[128..136].copy_from_slice(&(1234u64).to_le_bytes());
        apply_nvme_health(&mut d, &log, 0, 0);
        assert_eq!(d.temperature_c, Some(41));
        assert_eq!(d.life_percent, Some(97));
        assert_eq!(d.power_on_hours, Some(1234));
        assert_eq!(d.host_writes_gb, Some(1024));
        assert_eq!(d.health, Health::Good);
        log[0] = 0x04;
        apply_nvme_health(&mut d, &log, 0, 0);
        assert_eq!(d.health, Health::Bad);
    }

    #[test]
    fn identify_strings() {
        let mut id = vec![0u8; 512];
        let model = b"Samsung SSD 870 EVO 1TB                 ";
        for (i, pair) in model.chunks(2).enumerate() {
            id[54 + i * 2] = pair[1];
            id[54 + i * 2 + 1] = pair[0];
        }
        id[217 * 2] = 1;
        let mut d = Disk::new(0);
        apply_ata_identify(&mut d, &id);
        assert_eq!(d.model, "Samsung SSD 870 EVO 1TB");
        assert!(d.is_ssd);
    }

    #[test]
    fn report_builds() {
        let r = text_report(&demo::sample(), true);
        assert!(r.contains("Health Status"));
    }
}
