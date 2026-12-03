//! Drive self-test status and log parsing (ATA SMART and NVMe log page 06h).
//! Pure parsing only; the commands are sent from `windows.rs`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestKind {
    Short,
    Extended,
}

impl TestKind {
    pub fn label(self) -> &'static str {
        match self {
            TestKind::Short => "Short",
            TestKind::Extended => "Extended",
        }
    }
}

/// Outcome category for colouring a log entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed,
    Aborted,
    Running,
}

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub kind: String,
    pub result: String,
    pub outcome: Outcome,
    /// Drive power-on hours when the test ran.
    pub hours: u64,
    pub failing_lba: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    /// The drive supports self-tests that Flash Health can start.
    pub supported: bool,
    pub running: Option<TestKind>,
    /// 0..=100 while running.
    pub percent_done: u8,
    /// Drive's own estimate in minutes.
    pub short_minutes: Option<u32>,
    pub extended_minutes: Option<u32>,
    /// Newest first.
    pub log: Vec<LogEntry>,
    pub note: Option<String>,
}

fn ata_status_text(code: u8) -> (&'static str, Outcome) {
    match code {
        0 => ("Passed", Outcome::Passed),
        1 => ("Cancelled", Outcome::Aborted),
        2 => ("Interrupted by a reset", Outcome::Aborted),
        3 => ("Fatal error", Outcome::Failed),
        4 => ("Failed (unknown element)", Outcome::Failed),
        5 => ("Failed: electrical element", Outcome::Failed),
        6 => ("Failed: servo / seek element", Outcome::Failed),
        7 => ("Read failure", Outcome::Failed),
        8 => ("Failed: handling damage", Outcome::Failed),
        15 => ("In progress", Outcome::Running),
        _ => ("Unknown result", Outcome::Aborted),
    }
}

fn ata_kind(lba_low: u8) -> &'static str {
    match lba_low {
        1 | 129 => "Short",
        2 | 130 => "Extended",
        3 | 131 => "Conveyance",
        4 | 132 => "Selective",
        0 => "Offline scan",
        _ => "Vendor test",
    }
}

/// Status from the 512-byte SMART READ DATA sector, plus the self-test log
/// (log address 06h) when it could be read.
pub fn parse_ata(smart_data: &[u8], log: Option<&[u8]>) -> Status {
    let mut st = Status::default();
    if smart_data.len() < 377 {
        st.note = Some("This drive did not report self-test information.".into());
        return st;
    }
    let exec = smart_data[363];
    let capability = smart_data[367];
    st.supported = capability & 0x01 != 0 && capability & 0x10 != 0;
    if exec >> 4 == 15 {
        let remaining = ((exec & 0x0F) as u32 * 10).min(100);
        st.percent_done = (100 - remaining) as u8;
        st.running = Some(TestKind::Extended); // refined from the log below
    }
    let short = smart_data[372];
    let ext = smart_data[373];
    if short > 0 {
        st.short_minutes = Some(short as u32);
    }
    st.extended_minutes = if ext == 0xFF {
        let w = u16::from_le_bytes([smart_data[375], smart_data[376]]) as u32;
        if w > 0 {
            Some(w)
        } else {
            None
        }
    } else if ext > 0 {
        Some(ext as u32)
    } else {
        None
    };

    if let Some(log) = log {
        if log.len() >= 512 {
            let index = log[508] as usize; // 1-based, 0 = empty
            if (1..=21).contains(&index) {
                for k in 0..21 {
                    let i = (index - 1 + 21 - k) % 21;
                    let o = 2 + i * 24;
                    let e = &log[o..o + 24];
                    if e.iter().all(|b| *b == 0) {
                        continue;
                    }
                    let (text, outcome) = ata_status_text(e[1] >> 4);
                    let lba = u32::from_le_bytes([e[5], e[6], e[7], e[8]]) as u64;
                    let mut result = text.to_string();
                    if outcome == Outcome::Running {
                        result = format!("In progress ({}%)", st.percent_done);
                    }
                    let failing = if outcome == Outcome::Failed && lba != 0 && lba != 0xFFFF_FFFF {
                        result = format!("{} at LBA {}", text, super::group_digits(lba as u128));
                        Some(lba)
                    } else {
                        None
                    };
                    st.log.push(LogEntry {
                        kind: ata_kind(e[0]).to_string(),
                        result,
                        outcome,
                        hours: u16::from_le_bytes([e[2], e[3]]) as u64,
                        failing_lba: failing,
                    });
                }
            }
        }
    }
    if st.running.is_some() {
        if let Some(first) = st.log.first() {
            if first.outcome == Outcome::Running && first.kind == "Short" {
                st.running = Some(TestKind::Short);
            }
        }
    }
    st
}

/// NVMe Device Self-test log (log page 06h, 564 bytes).
pub fn parse_nvme(log: &[u8], supported: bool) -> Status {
    let mut st = Status {
        supported,
        // NVMe drives don't report estimated times in this log; typical values.
        short_minutes: Some(2),
        ..Default::default()
    };
    if log.len() < 32 {
        st.note = Some("This drive did not report a self-test log.".into());
        return st;
    }
    match log[0] & 0x0F {
        1 => st.running = Some(TestKind::Short),
        2 => st.running = Some(TestKind::Extended),
        _ => {}
    }
    if st.running.is_some() {
        st.percent_done = (log[1] & 0x7F).min(100);
    }
    for i in 0..20 {
        let o = 4 + i * 28;
        if o + 28 > log.len() {
            break;
        }
        let e = &log[o..o + 28];
        let result = e[0] & 0x0F;
        if result == 0x0F {
            continue; // unused entry
        }
        let kind = match e[0] >> 4 {
            1 => "Short",
            2 => "Extended",
            0xE => "Vendor test",
            _ => "Test",
        };
        let (text, outcome) = match result {
            0 => ("Passed", Outcome::Passed),
            1 => ("Cancelled", Outcome::Aborted),
            2 => ("Interrupted by a reset", Outcome::Aborted),
            3 => ("Interrupted (namespace removed)", Outcome::Aborted),
            4 => ("Interrupted by a format", Outcome::Aborted),
            5 => ("Fatal or unknown error", Outcome::Failed),
            6 => ("Failed (unknown segment)", Outcome::Failed),
            7 => ("Failed", Outcome::Failed),
            8 => ("Aborted", Outcome::Aborted),
            9 => ("Interrupted by a sanitize", Outcome::Aborted),
            _ => ("Unknown result", Outcome::Aborted),
        };
        let hours = u64::from_le_bytes(e[4..12].try_into().unwrap_or([0; 8]));
        let lba_valid = e[2] & 0x02 != 0;
        let lba = u64::from_le_bytes(e[16..24].try_into().unwrap_or([0; 8]));
        let failing = if outcome == Outcome::Failed && lba_valid {
            Some(lba)
        } else {
            None
        };
        let result = match failing {
            Some(l) => format!("{} at LBA {}", text, super::group_digits(l as u128)),
            None => text.to_string(),
        };
        st.log.push(LogEntry {
            kind: kind.to_string(),
            result,
            outcome,
            hours,
            failing_lba: failing,
        });
    }
    if let Some(k) = st.running {
        st.log.insert(
            0,
            LogEntry {
                kind: k.label().to_string(),
                result: format!("In progress ({}%)", st.percent_done),
                outcome: Outcome::Running,
                hours: 0,
                failing_lba: None,
            },
        );
    }
    st
}

/// Sample status for the demo / preview mode.
pub fn demo(index: u32) -> Status {
    let mut st = Status {
        supported: true,
        short_minutes: Some(2),
        extended_minutes: Some(if index >= 2 { 570 } else { 45 }),
        ..Default::default()
    };
    st.log = vec![
        LogEntry {
            kind: "Short".into(),
            result: "Passed".into(),
            outcome: Outcome::Passed,
            hours: 28_731,
            failing_lba: None,
        },
        LogEntry {
            kind: "Extended".into(),
            result: "Passed".into(),
            outcome: Outcome::Passed,
            hours: 21_880,
            failing_lba: None,
        },
    ];
    st
}

/// "about 6 h 15 min" style text.
pub fn format_minutes(m: u32) -> String {
    if m >= 60 {
        let h = m / 60;
        let r = m % 60;
        if r == 0 {
            format!("{} h", h)
        } else {
            format!("{} h {} min", h, r)
        }
    } else {
        format!("{} min", m.max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ata_status_and_log() {
        let mut data = vec![0u8; 512];
        data[363] = 0xF6; // in progress, 60% remaining
        data[367] = 0x11; // offline immediate + self-test supported
        data[372] = 2;
        data[373] = 0xFF;
        data[375..377].copy_from_slice(&570u16.to_le_bytes());
        let mut log = vec![0u8; 512];
        // entry 1: extended, read failure at LBA 1234, hour 100
        log[2] = 2;
        log[3] = 0x70;
        log[4..6].copy_from_slice(&100u16.to_le_bytes());
        log[7..11].copy_from_slice(&1234u32.to_le_bytes());
        // entry 2: short, in progress
        log[26] = 1;
        log[27] = 0xF6;
        log[28..30].copy_from_slice(&200u16.to_le_bytes());
        log[508] = 2;
        let st = parse_ata(&data, Some(&log));
        assert!(st.supported);
        assert_eq!(st.percent_done, 40);
        assert_eq!(st.running, Some(TestKind::Short));
        assert_eq!(st.short_minutes, Some(2));
        assert_eq!(st.extended_minutes, Some(570));
        assert_eq!(st.log.len(), 2);
        assert_eq!(st.log[0].outcome, Outcome::Running);
        assert_eq!(st.log[1].outcome, Outcome::Failed);
        assert_eq!(st.log[1].failing_lba, Some(1234));
        assert_eq!(st.log[1].hours, 100);
    }

    #[test]
    fn nvme_log() {
        let mut log = vec![0u8; 564];
        log[0] = 2;
        log[1] = 37;
        for i in 0..20 {
            log[4 + i * 28] = 0x0F;
        }
        log[4] = 0x10; // short, passed
        log[8..16].copy_from_slice(&6800u64.to_le_bytes());
        let st = parse_nvme(&log, true);
        assert_eq!(st.running, Some(TestKind::Extended));
        assert_eq!(st.percent_done, 37);
        assert_eq!(st.log.len(), 2);
        assert_eq!(st.log[1].kind, "Short");
        assert_eq!(st.log[1].outcome, Outcome::Passed);
        assert_eq!(st.log[1].hours, 6800);
    }

    #[test]
    fn minutes() {
        assert_eq!(format_minutes(375), "6 h 15 min");
        assert_eq!(format_minutes(120), "2 h");
        assert_eq!(format_minutes(2), "2 min");
    }
}
