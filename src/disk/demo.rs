//! Sample drives used for previewing the interface (`--demo`) and on
//! platforms without a SMART backend.

use super::*;

fn ata_block(entries: &[(u8, u8, u8, u64)]) -> Vec<u8> {
    let mut d = vec![0u8; 512];
    for (i, (id, cur, worst, raw)) in entries.iter().enumerate() {
        let o = 2 + i * 12;
        d[o] = *id;
        d[o + 3] = *cur;
        d[o + 4] = *worst;
        d[o + 5..o + 11].copy_from_slice(&raw.to_le_bytes()[..6]);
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

pub fn sample() -> Vec<Disk> {
    let mut out = Vec::new();

    // NVMe system drive.
    let mut n = Disk::new(0);
    n.model = "Samsung SSD 990 PRO 2TB".into();
    n.serial = "S7DNNJ0W512345A".into();
    n.firmware = "4B2QJXD7".into();
    n.interface = "NVM Express".into();
    n.transfer_mode = "PCIe 4.0 x4 | PCIe 4.0 x4".into();
    n.standard = "NVM Express 2.0".into();
    n.protocol = Protocol::Nvme;
    n.is_ssd = true;
    n.size_bytes = 2_000_398_934_016;
    n.features = vec![
        ("S.M.A.R.T.".into(), true),
        ("TRIM".into(), true),
        ("Write Cache".into(), true),
    ];
    n.volumes = vec![Volume {
        letter: 'C',
        label: "Windows".into(),
        total: 2_000_000_000_000,
        free: 812_000_000_000,
    }];
    let mut log = vec![0u8; 512];
    log[1..3].copy_from_slice(&(273u16 + 42).to_le_bytes());
    log[3] = 100;
    log[4] = 10;
    log[5] = 3;
    log[32..40].copy_from_slice(&(61_204_118u64).to_le_bytes());
    log[48..56].copy_from_slice(&(47_910_552u64).to_le_bytes());
    log[64..72].copy_from_slice(&(712_334_901u64).to_le_bytes());
    log[80..88].copy_from_slice(&(655_120_337u64).to_le_bytes());
    log[96..104].copy_from_slice(&(1_402u64).to_le_bytes());
    log[112..120].copy_from_slice(&(1_187u64).to_le_bytes());
    log[128..136].copy_from_slice(&(6_841u64).to_le_bytes());
    log[144..152].copy_from_slice(&(52u64).to_le_bytes());
    log[176..184].copy_from_slice(&(3_210u64).to_le_bytes());
    log[200..202].copy_from_slice(&(273u16 + 42).to_le_bytes());
    log[202..204].copy_from_slice(&(273u16 + 51).to_le_bytes());
    apply_nvme_health(&mut n, &log, 273 + 82, 273 + 85);
    n.link = Some("PCIe 4.0 x4 | PCIe 4.0 x4".into());
    out.push(n);

    // SATA SSD.
    let mut s = Disk::new(1);
    s.model = "CT1000MX500SSD1".into();
    s.serial = "2245E6A1B2C3".into();
    s.firmware = "M3CR046".into();
    s.interface = "SATA".into();
    s.transfer_mode = "SATA/600 | SATA/600".into();
    s.standard = "ACS-3 | SATA 3.3".into();
    s.protocol = Protocol::Ata;
    s.is_ssd = true;
    s.size_bytes = 1_000_204_886_016;
    s.features = vec![
        ("S.M.A.R.T.".into(), true),
        ("48-bit LBA".into(), true),
        ("APM".into(), true),
        ("NCQ".into(), true),
        ("TRIM".into(), true),
        ("Write Cache".into(), true),
    ];
    s.volumes = vec![Volume {
        letter: 'D',
        label: "Games".into(),
        total: 1_000_000_000_000,
        free: 143_000_000_000,
    }];
    let data = ata_block(&[
        (0x01, 100, 100, 0),
        (0x05, 100, 100, 0),
        (0x09, 100, 100, 14_322),
        (0x0C, 100, 100, 2_104),
        (0xAB, 100, 100, 0),
        (0xAC, 100, 100, 0),
        (0xAD, 86, 86, 214),
        (0xAE, 100, 100, 77),
        (0xB4, 0, 0, 51),
        (0xB7, 100, 100, 0),
        (0xB8, 100, 100, 0),
        (0xBB, 100, 100, 0),
        (0xC2, 66, 45, 34),
        (0xC4, 100, 100, 0),
        (0xC5, 100, 100, 0),
        (0xC6, 100, 100, 0),
        (0xC7, 100, 100, 0),
        (0xCA, 86, 86, 14),
        (0xCE, 100, 100, 0),
        (0xD2, 100, 100, 0),
        (0xF6, 100, 100, 61_377_204_112),
        (0xF7, 100, 100, 1_937_210_220),
        (0xF8, 100, 100, 2_601_877_515),
    ]);
    let thr = thr_block(&[
        (0x01, 0),
        (0x05, 10),
        (0x09, 0),
        (0x0C, 1),
        (0xAB, 0),
        (0xAC, 0),
        (0xAD, 0),
        (0xAE, 0),
        (0xB4, 0),
        (0xB7, 0),
        (0xB8, 0),
        (0xBB, 0),
        (0xC2, 0),
        (0xC4, 0),
        (0xC5, 0),
        (0xC6, 0),
        (0xC7, 0),
        (0xCA, 1),
        (0xCE, 0),
        (0xD2, 0),
        (0xF6, 0),
        (0xF7, 0),
        (0xF8, 0),
    ]);
    apply_ata_smart(&mut s, &data, Some(&thr));
    s.host_writes_gb = Some(31_425);
    s.host_reads_gb = Some(48_870);
    out.push(s);

    // Hard drive with a few reallocated sectors -> Caution.
    let mut h = Disk::new(2);
    h.model = "WDC WD40EZAZ-00SF3B0".into();
    h.serial = "WD-WX12D81ABCDE".into();
    h.firmware = "80.00A80".into();
    h.interface = "SATA".into();
    h.transfer_mode = "SATA/600 | SATA/600".into();
    h.standard = "ACS-3 | SATA 3.1".into();
    h.protocol = Protocol::Ata;
    h.is_ssd = false;
    h.rotation_rpm = Some(5400);
    h.size_bytes = 4_000_787_030_016;
    h.features = vec![
        ("S.M.A.R.T.".into(), true),
        ("48-bit LBA".into(), true),
        ("APM".into(), false),
        ("NCQ".into(), true),
        ("Write Cache".into(), true),
    ];
    let pool = PoolInfo {
        name: "Media Pool".into(),
        virtual_disks: vec![PoolVirtualDisk {
            name: "Media".into(),
            resiliency: "Mirror".into(),
            volumes: vec![Volume {
                letter: 'E',
                label: "Media".into(),
                total: 7_900_000_000_000,
                free: 2_400_000_000_000,
            }],
        }],
        members: vec![2, 3],
    };
    h.pool = Some(pool.clone());
    let data = ata_block(&[
        (0x01, 200, 200, 0),
        (0x03, 186, 175, 5_675),
        (0x04, 100, 100, 3_311),
        (0x05, 200, 200, 8),
        (0x07, 200, 200, 0),
        (0x09, 61, 61, 28_734),
        (0x0A, 100, 100, 0),
        (0x0B, 100, 100, 0),
        (0x0C, 100, 100, 1_402),
        (0xC0, 200, 200, 210),
        (0xC1, 185, 185, 46_021),
        (0xC2, 112, 98, 38),
        (0xC4, 200, 200, 8),
        (0xC5, 200, 200, 0),
        (0xC6, 100, 253, 0),
        (0xC7, 200, 200, 0),
        (0xC8, 100, 253, 0),
    ]);
    let thr = thr_block(&[
        (0x01, 51),
        (0x03, 21),
        (0x04, 0),
        (0x05, 140),
        (0x07, 0),
        (0x09, 0),
        (0x0A, 0),
        (0x0B, 0),
        (0x0C, 0),
        (0xC0, 0),
        (0xC1, 0),
        (0xC2, 0),
        (0xC4, 0),
        (0xC5, 0),
        (0xC6, 0),
        (0xC7, 0),
        (0xC8, 0),
    ]);
    apply_ata_smart(&mut h, &data, Some(&thr));
    out.push(h);

    // Second pool member, healthy.
    let mut g = Disk::new(3);
    g.model = "ST4000VN006-3CW104".into();
    g.serial = "ZW60A1B2".into();
    g.firmware = "SC60".into();
    g.interface = "SATA".into();
    g.transfer_mode = "SATA/600 | SATA/600".into();
    g.standard = "ACS-4 | SATA 3.3".into();
    g.protocol = Protocol::Ata;
    g.rotation_rpm = Some(5400);
    g.size_bytes = 4_000_787_030_016;
    g.features = vec![
        ("S.M.A.R.T.".into(), true),
        ("48-bit LBA".into(), true),
        ("NCQ".into(), true),
        ("Write Cache".into(), true),
    ];
    g.pool = Some(pool);
    let data = ata_block(&[
        (0x01, 78, 64, 61_231_880),
        (0x03, 95, 94, 0),
        (0x05, 100, 100, 0),
        (0x09, 79, 79, 19_210),
        (0x0C, 100, 100, 640),
        (0xC2, 36, 45, 36),
        (0xC5, 100, 100, 0),
        (0xC6, 100, 100, 0),
    ]);
    let thr = thr_block(&[
        (0x01, 6),
        (0x03, 0),
        (0x05, 10),
        (0x09, 0),
        (0x0C, 20),
        (0xC2, 0),
        (0xC5, 0),
        (0xC6, 0),
    ]);
    apply_ata_smart(&mut g, &data, Some(&thr));
    out.push(g);

    // USB SSD read through a SATA bridge.
    let mut u = Disk::new(4);
    u.model = "SanDisk Extreme 55AE".into();
    u.serial = "32143A801234".into();
    u.firmware = "U0110".into();
    u.interface = "USB".into();
    u.transfer_mode = "USB 3.2".into();
    u.standard = "ACS-4".into();
    u.protocol = Protocol::Ata;
    u.is_ssd = true;
    u.via_usb = true;
    u.removable = true;
    u.link = Some("USB".into());
    u.size_bytes = 1_000_204_886_016;
    u.features = vec![
        ("S.M.A.R.T.".into(), true),
        ("48-bit LBA".into(), true),
        ("TRIM".into(), true),
    ];
    u.volumes = vec![Volume {
        letter: 'F',
        label: "Portable".into(),
        total: 1_000_000_000_000,
        free: 655_000_000_000,
    }];
    let data = ata_block(&[
        (0x05, 100, 100, 0),
        (0x09, 100, 100, 960),
        (0x0C, 100, 100, 211),
        (0xA9, 99, 99, 99),
        (0xC2, 69, 52, 31),
        (0xF1, 100, 100, 3_221),
        (0xF2, 100, 100, 5_870),
    ]);
    let thr = thr_block(&[
        (0x05, 10),
        (0x09, 0),
        (0x0C, 0),
        (0xA9, 10),
        (0xC2, 0),
        (0xF1, 0),
        (0xF2, 0),
    ]);
    apply_ata_smart(&mut u, &data, Some(&thr));
    out.push(u);

    out
}
