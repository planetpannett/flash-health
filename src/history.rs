//! Per-drive history: one CSV file per drive in %APPDATA%\FlashHealth\history,
//! one row per logged check, plus the summaries the History tab shows.

use crate::disk::{Disk, Health};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// Unix time (UTC seconds).
    pub t: i64,
    pub temp: Option<i32>,
    pub life: Option<u8>,
    pub hours: Option<u64>,
    pub cycles: Option<u64>,
    pub reads_gb: Option<u64>,
    pub writes_gb: Option<u64>,
    pub warn_count: u64,
    pub health: Health,
}

const HEADER: &str = "unix_time,temperature_c,life_percent,power_on_hours,power_cycles,host_reads_gb,host_writes_gb,warning_sectors,health";

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn default_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(base).join("FlashHealth").join("history"))
}

/// File name for a drive: model and serial with unsafe characters replaced.
pub fn file_for(dir: &Path, key: &str) -> PathBuf {
    let safe: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(format!("{}.csv", safe.trim_matches('_')))
}

fn opt<T: ToString>(v: &Option<T>) -> String {
    v.as_ref().map(|x| x.to_string()).unwrap_or_default()
}

pub fn health_char(h: Health) -> char {
    match h {
        Health::Good => 'G',
        Health::Caution => 'C',
        Health::Bad => 'B',
        Health::Unknown => 'U',
    }
}

pub fn health_from(c: &str) -> Health {
    match c.trim() {
        "G" => Health::Good,
        "C" => Health::Caution,
        "B" => Health::Bad,
        _ => Health::Unknown,
    }
}

pub fn record_of(d: &Disk, t: i64) -> Record {
    Record {
        t,
        temp: d.temperature_c,
        life: d.life_percent,
        hours: d.power_on_hours,
        cycles: d.power_cycles,
        reads_gb: d.host_reads_gb,
        writes_gb: d.host_writes_gb,
        warn_count: d.warning_count(),
        health: d.health,
    }
}

pub fn to_line(r: &Record) -> String {
    format!(
        "{},{},{},{},{},{},{},{},{}",
        r.t,
        opt(&r.temp),
        opt(&r.life),
        opt(&r.hours),
        opt(&r.cycles),
        opt(&r.reads_gb),
        opt(&r.writes_gb),
        r.warn_count,
        health_char(r.health)
    )
}

pub fn parse_line(line: &str) -> Option<Record> {
    let p: Vec<&str> = line.split(',').collect();
    if p.len() < 9 {
        return None;
    }
    let num = |s: &str| -> Option<u64> { s.trim().parse().ok() };
    Some(Record {
        t: p[0].trim().parse().ok()?,
        temp: p[1].trim().parse().ok(),
        life: p[2].trim().parse().ok(),
        hours: num(p[3]),
        cycles: num(p[4]),
        reads_gb: num(p[5]),
        writes_gb: num(p[6]),
        warn_count: num(p[7]).unwrap_or(0),
        health: health_from(p[8]),
    })
}

/// Append one row for a drive.
pub fn append(dir: &Path, d: &Disk, t: i64) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = file_for(dir, &d.key());
    let new = !path.exists();
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
    if new {
        writeln!(f, "{}", HEADER)?;
    }
    writeln!(f, "{}", to_line(&record_of(d, t)))
}

/// All rows for a drive, oldest first.
pub fn load(dir: &Path, key: &str) -> Vec<Record> {
    let Ok(text) = std::fs::read_to_string(file_for(dir, key)) else {
        return Vec::new();
    };
    let mut v: Vec<Record> = text.lines().skip(1).filter_map(parse_line).collect();
    v.sort_by_key(|r| r.t);
    v
}

/// Drop rows older than `keep_days` (0 = keep everything).
pub fn prune(dir: &Path, keep_days: u32, now: i64) {
    if keep_days == 0 {
        return;
    }
    let cutoff = now - keep_days as i64 * 86_400;
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("csv") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        let kept: Vec<&str> = lines
            .iter()
            .skip(1)
            .filter(|l| parse_line(l).map(|r| r.t >= cutoff).unwrap_or(false))
            .copied()
            .collect();
        if kept.len() + 1 < lines.len() {
            let mut out = String::from(HEADER);
            out.push('\n');
            for l in kept {
                out.push_str(l);
                out.push('\n');
            }
            // A new file, then swapped in, so a crash can't lose the drive's history.
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, out).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

/// Delete every history file.
pub fn clear(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            if e.path().extension().and_then(|x| x.to_str()) == Some("csv") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Dates (no external crates): days since 1970-01-01 <-> civil date.
// ---------------------------------------------------------------------------

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Local day number for a unix time.
pub fn local_day(t: i64, offset: i64) -> i64 {
    (t + offset).div_euclid(86_400)
}

/// "12 Nov", "12 Nov 2025" (when not this year), or "Today 09:12".
pub fn format_when(t: i64, now: i64, offset: i64) -> String {
    let day = local_day(t, offset);
    let (y, m, d) = civil_from_days(day);
    let (ny, _, _) = civil_from_days(local_day(now, offset));
    let secs = (t + offset).rem_euclid(86_400);
    if day == local_day(now, offset) {
        format!("Today {:02}:{:02}", secs / 3600, (secs % 3600) / 60)
    } else if day == local_day(now, offset) - 1 {
        format!("Yesterday {:02}:{:02}", secs / 3600, (secs % 3600) / 60)
    } else if y == ny {
        format!("{} {}", d, MONTHS[(m - 1) as usize])
    } else {
        format!("{} {} {}", d, MONTHS[(m - 1) as usize], y)
    }
}

/// "2026-11-11_1402" for file names.
pub fn stamp(t: i64, offset: i64) -> String {
    let (y, m, d) = civil_from_days(local_day(t, offset));
    let secs = (t + offset).rem_euclid(86_400);
    format!("{:04}-{:02}-{:02}_{:02}{:02}", y, m, d, secs / 3600, (secs % 3600) / 60)
}

// ---------------------------------------------------------------------------
// Summaries for the History tab
// ---------------------------------------------------------------------------

/// Time ranges offered in the History tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Range {
    Day,
    Week,
    Month,
    Year,
    All,
}

impl Range {
    pub const ALL: [Range; 5] = [Range::Day, Range::Week, Range::Month, Range::Year, Range::All];
    pub fn label(self) -> &'static str {
        match self {
            Range::Day => "24 h",
            Range::Week => "7 days",
            Range::Month => "30 days",
            Range::Year => "1 year",
            Range::All => "All",
        }
    }
    pub fn secs(self) -> Option<i64> {
        match self {
            Range::Day => Some(86_400),
            Range::Week => Some(7 * 86_400),
            Range::Month => Some(30 * 86_400),
            Range::Year => Some(365 * 86_400),
            Range::All => None,
        }
    }
}

pub fn in_range(records: &[Record], range: Range, now: i64) -> Vec<Record> {
    match range.secs() {
        Some(s) => records.iter().filter(|r| r.t >= now - s).cloned().collect(),
        None => records.to_vec(),
    }
}

/// One point of the temperature chart: time, average, min, max.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TempPoint {
    pub t: i64,
    pub avg: f32,
    pub min: f32,
    pub max: f32,
}

/// Raw points for 24 h, daily buckets for longer ranges.
pub fn temp_series(records: &[Record], range: Range, offset: i64) -> Vec<TempPoint> {
    let pts: Vec<(i64, i32)> = records.iter().filter_map(|r| r.temp.map(|t| (r.t, t))).collect();
    if range == Range::Day {
        return pts
            .iter()
            .map(|(t, v)| TempPoint {
                t: *t,
                avg: *v as f32,
                min: *v as f32,
                max: *v as f32,
            })
            .collect();
    }
    let mut out: Vec<TempPoint> = Vec::new();
    let mut cur_day = i64::MIN;
    let mut acc: Vec<i32> = Vec::new();
    let mut first_t = 0;
    let flush = |out: &mut Vec<TempPoint>, acc: &mut Vec<i32>, t: i64| {
        if acc.is_empty() {
            return;
        }
        let sum: i32 = acc.iter().sum();
        out.push(TempPoint {
            t,
            avg: sum as f32 / acc.len() as f32,
            min: *acc.iter().min().unwrap() as f32,
            max: *acc.iter().max().unwrap() as f32,
        });
        acc.clear();
    };
    for (t, v) in pts {
        let day = local_day(t, offset);
        if day != cur_day {
            flush(&mut out, &mut acc, first_t);
            cur_day = day;
            first_t = t;
        }
        acc.push(v);
    }
    flush(&mut out, &mut acc, first_t);
    out
}

/// GB written each local day (difference of the host-writes counter).
pub fn writes_per_day(records: &[Record], offset: i64) -> Vec<(i64, u64)> {
    let mut per_day: Vec<(i64, u64, u64)> = Vec::new(); // day, first, last
    for r in records {
        let Some(w) = r.writes_gb else { continue };
        let day = local_day(r.t, offset);
        match per_day.last_mut() {
            Some(last) if last.0 == day => last.2 = w,
            _ => per_day.push((day, w, w)),
        }
    }
    let mut out = Vec::new();
    for i in 0..per_day.len() {
        let (day, first, last) = per_day[i];
        // Count from the previous day's last value so nothing is lost overnight.
        let start = if i > 0 { per_day[i - 1].2 } else { first };
        out.push((day, last.saturating_sub(start)));
    }
    out
}

/// Life-left trend: (% lost per day, estimated days until 0%), when the
/// history shows real wear over at least three days.
pub fn life_projection(records: &[Record]) -> Option<(f64, f64)> {
    let pts: Vec<(f64, f64)> = records
        .iter()
        .filter_map(|r| r.life.map(|l| (r.t as f64 / 86_400.0, l as f64)))
        .collect();
    if pts.len() < 2 {
        return None;
    }
    let span = pts.last()?.0 - pts.first()?.0;
    if span < 3.0 {
        return None;
    }
    let n = pts.len() as f64;
    let mx = pts.iter().map(|p| p.0).sum::<f64>() / n;
    let my = pts.iter().map(|p| p.1).sum::<f64>() / n;
    let sxy: f64 = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    let sxx: f64 = pts.iter().map(|p| (p.0 - mx).powi(2)).sum();
    if sxx == 0.0 {
        return None;
    }
    let slope = sxy / sxx; // % per day (negative when wearing)
    if slope >= -1e-6 {
        return None;
    }
    let current = pts.last()?.1;
    Some((-slope, current / -slope))
}

/// One line in "Changes logged".
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub t: i64,
    pub what: String,
    pub change: String,
    pub bad: bool,
}

/// Notable changes between consecutive rows, newest first.
pub fn changes(records: &[Record]) -> Vec<Change> {
    let mut out = Vec::new();
    let mut max_temp: Option<i32> = None;
    for w in records.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if a.health != b.health {
            out.push(Change {
                t: b.t,
                what: "Health status".into(),
                change: format!("{} → {}", a.health.label(), b.health.label()),
                bad: b.health > a.health && b.health != Health::Unknown,
            });
        }
        if let (Some(x), Some(y)) = (a.life, b.life) {
            if x != y {
                out.push(Change {
                    t: b.t,
                    what: "Life left".into(),
                    change: format!("{}% → {}%", x, y),
                    bad: false,
                });
            }
        }
        if a.warn_count != b.warn_count {
            out.push(Change {
                t: b.t,
                what: "Warning sectors / media errors".into(),
                change: format!("{} → {}", a.warn_count, b.warn_count),
                bad: b.warn_count > a.warn_count,
            });
        }
        if let Some(t) = b.temp {
            let prev_max = max_temp.or(a.temp).unwrap_or(t);
            if t > prev_max && max_temp.is_some() {
                out.push(Change {
                    t: b.t,
                    what: "Highest temperature recorded".into(),
                    change: format!("{} °C", t),
                    bad: false,
                });
            }
            max_temp = Some(prev_max.max(t));
        }
    }
    // Newest first; changes logged at the same moment keep their order.
    out.sort_by(|a, b| b.t.cmp(&a.t));
    out
}

/// Two months of made-up history for demo mode (one row every 6 hours).
pub fn demo_records(d: &Disk, now: i64) -> Vec<Record> {
    let n = 60 * 4;
    let mut out = Vec::with_capacity(n);
    let base_t = d.temperature_c.unwrap_or(36);
    let life_now = d.life_percent;
    let writes_now = d.host_writes_gb.unwrap_or(0);
    let hours_now = d.power_on_hours.unwrap_or(1000);
    let warn_now = d.warning_count();
    for i in 0..n {
        let back = (n - 1 - i) as i64; // steps before now
        let t = now - back * 6 * 3600;
        let k = i as f32;
        let temp =
            base_t as f32 - 2.0 + (k * 0.9).sin() * 2.5 + ((k * 0.37).cos() * 1.5) + if i % 4 == 2 { 3.0 } else { 0.0 };
        let wear_steps = (back / 80) as u8; // 1% every 20 days
        let day_writes = if (i / 4) % 11 == 7 {
            160
        } else {
            30 + ((k * 1.7).sin().abs() * 40.0) as u64
        };
        let writes = writes_now.saturating_sub(back as u64 / 4 * day_writes.min(60));
        let warn = if back > 40 {
            warn_now.saturating_sub(4)
        } else {
            warn_now
        };
        out.push(Record {
            t,
            temp: Some(temp.round() as i32),
            life: life_now.map(|l| l.saturating_add(wear_steps).min(100)),
            hours: Some(hours_now.saturating_sub(back as u64 * 6)),
            cycles: d.power_cycles,
            reads_gb: d.host_reads_gb,
            writes_gb: d.host_writes_gb.map(|_| writes),
            warn_count: warn,
            health: if warn > 0 && d.health != Health::Good {
                d.health
            } else {
                Health::Good
            },
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(t: i64, temp: i32, life: u8, writes: u64, warn: u64) -> Record {
        Record {
            t,
            temp: Some(temp),
            life: Some(life),
            hours: Some(100),
            cycles: Some(5),
            reads_gb: Some(1),
            writes_gb: Some(writes),
            warn_count: warn,
            health: if warn > 0 { Health::Caution } else { Health::Good },
        }
    }

    #[test]
    fn line_round_trip() {
        let r = rec(1_700_000_000, 41, 97, 1234, 0);
        assert_eq!(parse_line(&to_line(&r)), Some(r));
        let mut r2 = rec(5, 30, 50, 1, 2);
        r2.temp = None;
        r2.life = None;
        assert_eq!(parse_line(&to_line(&r2)), Some(r2));
    }

    #[test]
    fn dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(days_from_civil(2026, 11, 11)), (2026, 11, 11));
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        let t = days_from_civil(2026, 11, 11) * 86_400 + 14 * 3600 + 2 * 60;
        assert_eq!(stamp(t, 0), "2026-11-11_1402");
        assert_eq!(format_when(t, t, 0), "Today 14:02");
        assert_eq!(format_when(t - 3 * 86_400, t, 0), "8 Nov");
    }

    #[test]
    fn summaries() {
        let day = 86_400;
        let base = days_from_civil(2026, 10, 1) * day;
        let mut v = Vec::new();
        for i in 0..30 {
            v.push(rec(
                base + i * day + 3600,
                35 + (i % 3) as i32,
                90 - (i / 10) as u8,
                1000 + i as u64 * 50,
                0,
            ));
            v.push(rec(
                base + i * day + 7200,
                40,
                90 - (i / 10) as u8,
                1000 + i as u64 * 50 + 10,
                0,
            ));
        }
        v.push(rec(base + 30 * day, 33, 87, 2600, 2));
        let temps = temp_series(&v, Range::Month, 0);
        assert_eq!(temps.len(), 31);
        assert_eq!(temps[0].max, 40.0);
        let w = writes_per_day(&v, 0);
        assert_eq!(w[0].1, 10);
        assert_eq!(w[1].1, 50); // 1060 (prev last) -> 1110
        let (per_day, days_left) = life_projection(&v).unwrap();
        assert!(per_day > 0.0 && days_left > 100.0);
        let c = changes(&v);
        assert_eq!(c[0].what, "Health status");
        assert!(c.iter().any(|x| x.what == "Warning sectors / media errors" && x.bad));
    }
}
