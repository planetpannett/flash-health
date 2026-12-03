//! Report export: text, HTML, PDF, CSV, history CSV and PNG screenshots.
//! Everything is written by hand so no extra libraries are needed.

use crate::disk::{self, Disk, Health, Protocol};
use crate::history;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Text,
    Html,
    Pdf,
    Csv,
    HistoryCsv,
    Png,
}

impl Format {
    pub const MENU: [Format; 6] = [
        Format::Text,
        Format::Html,
        Format::Pdf,
        Format::Csv,
        Format::HistoryCsv,
        Format::Png,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Format::Text => "Text report (.txt)",
            Format::Html => "HTML report (.html)",
            Format::Pdf => "PDF report (.pdf)",
            Format::Csv => "CSV (.csv)",
            Format::HistoryCsv => "History CSV (.csv)",
            Format::Png => "Image (.png)",
        }
    }
    pub fn desc(self) -> &'static str {
        match self {
            Format::Text => "Plain text, like Copy report",
            Format::Html => "Styled page with health and attributes",
            Format::Pdf => "Printable, one section per drive",
            Format::Csv => "S.M.A.R.T. attributes for Excel",
            Format::HistoryCsv => "Logged temperature and attributes",
            Format::Png => "Snapshot of this screen to share",
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            Format::Text => "txt",
            Format::Html => "html",
            Format::Pdf => "pdf",
            Format::Csv | Format::HistoryCsv => "csv",
            Format::Png => "png",
        }
    }
    /// For the command line: pick a format from a name or file extension.
    pub fn from_name(s: &str) -> Option<Format> {
        match s.trim_start_matches('.').to_ascii_lowercase().as_str() {
            "txt" | "text" => Some(Format::Text),
            "html" | "htm" => Some(Format::Html),
            "pdf" => Some(Format::Pdf),
            "csv" => Some(Format::Csv),
            "history" | "historycsv" => Some(Format::HistoryCsv),
            _ => None,
        }
    }
}

/// Default save location: Documents\Flash Health\FlashHealth-<scope>-<time>.<ext>
pub fn default_path(docs: &Path, scope: &str, fmt: Format, now: i64, offset: i64) -> PathBuf {
    let suffix = if fmt == Format::HistoryCsv { "-history" } else { "" };
    docs.join("Flash Health").join(format!(
        "FlashHealth-{}{}-{}.{}",
        scope,
        suffix,
        history::stamp(now, offset),
        fmt.ext()
    ))
}

/// Write a report (not PNG) for the given drives.
pub fn write_report(path: &Path, fmt: Format, disks: &[Disk], celsius: bool) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let bytes: Vec<u8> = match fmt {
        Format::Text => disk::text_report(disks, celsius).into_bytes(),
        Format::Html => html_report(disks, celsius).into_bytes(),
        Format::Pdf => pdf_from_text(&disk::text_report(disks, celsius)),
        Format::Csv => csv_attributes(disks).into_bytes(),
        Format::HistoryCsv => csv_history(disks).into_bytes(),
        Format::Png => return Err(std::io::Error::other("PNG needs a screenshot")),
    };
    std::fs::write(path, bytes)
}

// --- CSV ------------------------------------------------------------------------

fn csv_field(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub fn csv_attributes(disks: &[Disk]) -> String {
    let mut s = String::from("disk,model,serial,health,id,attribute,current,worst,threshold,raw_hex,value,status\n");
    for d in disks {
        for a in &d.attributes {
            let n = |v: Option<u8>| v.map(|x| x.to_string()).unwrap_or_default();
            let _ = writeln!(
                s,
                "{},{},{},{},{:02X},{},{},{},{},{},{},{}",
                d.index,
                csv_field(&d.model),
                csv_field(&d.serial),
                d.health.label(),
                a.id,
                csv_field(&a.name),
                n(a.current),
                n(a.worst),
                n(a.threshold),
                disk::raw_hex(&a.raw),
                csv_field(&a.raw_display),
                a.status.label()
            );
        }
    }
    s
}

pub fn csv_history(disks: &[Disk]) -> String {
    let mut s = String::from(
        "disk,model,unix_time,temperature_c,life_percent,power_on_hours,power_cycles,host_reads_gb,host_writes_gb,warning_sectors,health\n",
    );
    let Some(dir) = history::default_dir() else { return s };
    for d in disks {
        for r in history::load(&dir, &d.key()) {
            let _ = writeln!(s, "{},{},{}", d.index, csv_field(&d.model), history::to_line(&r));
        }
    }
    s
}

// --- HTML -----------------------------------------------------------------------

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn health_css(h: Health) -> &'static str {
    match h {
        Health::Good => "#059669",
        Health::Caution => "#d97706",
        Health::Bad => "#dc2626",
        Health::Unknown => "#64748b",
    }
}

pub fn html_report(disks: &[Disk], celsius: bool) -> String {
    let mut s = String::new();
    s.push_str(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Flash Health report</title>\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><style>\
body{font-family:'Segoe UI',system-ui,sans-serif;background:#f3f5fa;color:#0f172a;margin:0;padding:24px}\
h1{margin:0 0 4px;font-size:24px}.sub{color:#5b6780;margin-bottom:20px}\
.card{background:#fff;border:1px solid #e1e6ef;border-radius:14px;padding:18px 20px;margin-bottom:18px;max-width:1000px}\
.head{display:flex;justify-content:space-between;align-items:center;gap:12px;flex-wrap:wrap}\
.pill{font-weight:700;padding:3px 12px;border-radius:999px;color:#fff;font-size:13px}\
.grid{display:grid;grid-template-columns:170px 1fr;gap:4px 16px;margin:12px 0;font-size:14px}\
.k{color:#5b6780}table{border-collapse:collapse;width:100%;font-size:13px}\
th{text-align:left;color:#5b6780;font-weight:600;border-bottom:1px solid #e1e6ef;padding:6px}\
td{padding:6px;border-bottom:1px solid #f0f2f7}td.n{text-align:right}tr.w td{background:#fff7e6}\
.dot{display:inline-block;width:9px;height:9px;border-radius:5px}\
@media print{body{background:#fff}.card{break-inside:avoid}}</style></head><body>",
    );
    let _ = write!(
        s,
        "<h1>Flash Health report</h1><div class=\"sub\">{} drive{} · generated {}</div>",
        disks.len(),
        if disks.len() == 1 { "" } else { "s" },
        esc(&history::format_when(history::now_unix(), history::now_unix(), 0).replace("Today ", "today "))
    );
    for d in disks {
        let hc = health_css(d.health);
        let health = match d.life_percent {
            Some(l) => format!("{} · {}% life left", d.health.label(), l),
            None => d.health.label().to_string(),
        };
        let _ = write!(
            s,
            "<div class=\"card\"><div class=\"head\"><div><h2 style=\"margin:0;font-size:19px\">{}</h2>\
<div class=\"sub\" style=\"margin:2px 0 0\">Disk {} · {} · {}</div></div>\
<span class=\"pill\" style=\"background:{}\">{}</span></div><div class=\"grid\">",
            esc(&d.model),
            d.index,
            esc(&disk::format_capacity(d.size_bytes)),
            esc(d.kind_label()),
            hc,
            esc(&health)
        );
        let mut kv = |k: &str, v: String| {
            if !v.is_empty() {
                let _ = write!(s, "<div class=\"k\">{}</div><div>{}</div>", esc(k), esc(&v));
            }
        };
        kv("Firmware", d.firmware.clone());
        kv("Serial number", d.serial.clone());
        kv("Interface", d.interface.clone());
        kv("Transfer mode", d.transfer_mode.clone());
        kv("Standard", d.standard.clone());
        kv("Drive letters", d.location());
        kv(
            "Temperature",
            d.temperature_c
                .map(|t| disk::format_temp(t, celsius))
                .unwrap_or_default(),
        );
        kv(
            "Power-on hours",
            d.power_on_hours
                .map(|h| format!("{} h", disk::group_digits(h as u128)))
                .unwrap_or_default(),
        );
        kv(
            "Power-on count",
            d.power_cycles
                .map(|c| disk::group_digits(c as u128))
                .unwrap_or_default(),
        );
        kv("Host reads", d.host_reads_gb.map(disk::format_gb).unwrap_or_default());
        kv("Host writes", d.host_writes_gb.map(disk::format_gb).unwrap_or_default());
        let feats: Vec<String> = d.features.iter().filter(|f| f.1).map(|f| f.0.clone()).collect();
        kv("Features", feats.join(", "));
        s.push_str("</div>");
        if !d.attributes.is_empty() {
            if d.protocol == Protocol::Nvme {
                s.push_str("<table><tr><th></th><th>ID</th><th>Attribute</th><th class=\"n\">Value</th></tr>");
            } else {
                s.push_str(
                    "<table><tr><th></th><th>ID</th><th>Attribute</th><th class=\"n\">Current</th>\
<th class=\"n\">Worst</th><th class=\"n\">Threshold</th><th class=\"n\">Raw value</th></tr>",
                );
            }
            for a in &d.attributes {
                let warn = matches!(a.status, Health::Caution | Health::Bad);
                let dot = format!(
                    "<span class=\"dot\" style=\"background:{}\"></span>",
                    health_css(a.status)
                );
                let n = |v: Option<u8>| v.map(|x| x.to_string()).unwrap_or_else(|| "-".into());
                if d.protocol == Protocol::Nvme {
                    let _ = write!(
                        s,
                        "<tr{}><td>{}</td><td>{:02X}</td><td>{}</td><td class=\"n\">{}</td></tr>",
                        if warn { " class=\"w\"" } else { "" },
                        dot,
                        a.id,
                        esc(&a.name),
                        esc(&a.raw_display)
                    );
                } else {
                    let _ = write!(
                        s,
                        "<tr{}><td>{}</td><td>{:02X}</td><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td>\
<td class=\"n\">{}</td><td class=\"n\">{}</td></tr>",
                        if warn { " class=\"w\"" } else { "" },
                        dot,
                        a.id,
                        esc(&a.name),
                        n(a.current),
                        n(a.worst),
                        n(a.threshold),
                        esc(&a.raw_display)
                    );
                }
            }
            s.push_str("</table>");
        } else if let Some(note) = &d.smart_note {
            let _ = write!(s, "<p class=\"sub\">{}</p>", esc(note));
        }
        s.push_str("</div>");
    }
    s.push_str(
        "<p class=\"sub\">Flash Health · S.M.A.R.T. interpretation based on CrystalDiskInfo (MIT)</p></body></html>",
    );
    s
}

// --- PDF (text, Courier, A4) -------------------------------------------------------

/// Map a char to a WinAnsi byte for the built-in Courier font.
fn win_ansi(c: char) -> Option<u8> {
    match c {
        ' '..='~' => Some(c as u8),
        '°' => Some(0xB0),
        '·' => Some(0xB7),
        '•' => Some(0x95),
        '–' => Some(0x96),
        '—' => Some(0x97),
        '→' => Some(b'>'),
        _ => None,
    }
}

fn pdf_text(line: &str) -> String {
    let mut s = String::new();
    for c in line.chars() {
        match c {
            '(' | ')' | '\\' => {
                s.push('\\');
                s.push(c);
            }
            _ => match win_ansi(c) {
                Some(b) if b < 0x80 => s.push(b as char),
                Some(b) => {
                    let _ = write!(s, "\\{:03o}", b);
                }
                None => s.push('?'),
            },
        }
    }
    s
}

/// A plain multi-page PDF of monospaced text lines.
pub fn pdf_from_text(text: &str) -> Vec<u8> {
    const LINES_PER_PAGE: usize = 64;
    let lines: Vec<&str> = text.lines().collect();
    let pages: Vec<&[&str]> = if lines.is_empty() {
        vec![&[][..]]
    } else {
        lines.chunks(LINES_PER_PAGE).collect()
    };
    // Objects: 1 catalog, 2 pages, 3 font, then per page: page + content.
    let mut objects: Vec<String> = Vec::new();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".into());
    let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", 4 + i * 2)).collect();
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages.len()
    ));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>".into());
    for (i, page) in pages.iter().enumerate() {
        let mut content = String::from("BT /F1 9 Tf 11 TL 40 800 Td\n");
        for l in page.iter() {
            let _ = writeln!(content, "({}) Tj T*", pdf_text(l));
        }
        content.push_str("ET");
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            5 + i * 2
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            content.len(),
            content
        ));
    }
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", i + 1, o).as_bytes());
    }
    let xref = out.len();
    let mut tail = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for off in offsets {
        let _ = writeln!(tail, "{:010} 00000 n ", off);
    }
    let _ = write!(
        tail,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
        objects.len() + 1,
        xref
    );
    out.extend_from_slice(tail.as_bytes());
    out
}

// --- PNG (uncompressed deflate, no libraries) -------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (n, slot) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for b in data {
        crc = table[((crc ^ *b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for x in chunk {
            a += *x as u32;
            b += a;
        }
        a %= 65_521;
        b %= 65_521;
    }
    (b << 16) | a
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut c = kind.to_vec();
    c.extend_from_slice(data);
    out.extend_from_slice(&c);
    out.extend_from_slice(&crc32(&c).to_be_bytes());
}

/// Encode RGBA pixels as a PNG (stored deflate blocks: larger but simple).
pub fn png_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width as usize * 4 + 1) * height as usize);
    for row in rgba.chunks(width as usize * 4).take(height as usize) {
        raw.push(0); // filter: none
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push(if i + 1 == blocks.len() { 1 } else { 0 });
        let len = b.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(b);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_and_adler() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn png_header() {
        let px = vec![255u8; 3 * 2 * 4];
        let png = png_rgba(3, 2, &px);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&png[12..16], b"IHDR");
    }

    #[test]
    fn pdf_and_reports() {
        let disks = disk::demo::sample();
        let pdf = pdf_from_text(&disk::text_report(&disks, true));
        let s = String::from_utf8_lossy(&pdf);
        assert!(s.starts_with("%PDF-1.4") && s.trim_end().ends_with("%%EOF"));
        assert!(pdf_text("40 °C (x)").contains("\\260") && pdf_text("(x)").contains("\\("));
        let html = html_report(&disks, true);
        assert!(html.contains("Caution") && html.contains("</html>"));
        let csv = csv_attributes(&disks);
        assert!(csv.lines().count() > 20);
        assert_eq!(Format::from_name("HTML"), Some(Format::Html));
    }
}
