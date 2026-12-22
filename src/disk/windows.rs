//! Windows backend: talks to \\.\PhysicalDriveN with DeviceIoControl.
//!
//! * ATA / SATA drives: SMART_RCV_DRIVE_DATA (IDENTIFY, READ ATTRIBUTES,
//!   READ THRESHOLDS) with an IOCTL_ATA_PASS_THROUGH fallback.
//! * NVMe drives: IOCTL_STORAGE_QUERY_PROPERTY protocol-specific queries
//!   (Identify Controller + SMART / Health log page 02h) on the inbox
//!   stornvme driver.
//!
//! Everything here is read-only. Admin rights are required for SMART access.
//! The FFI is declared by hand so the crate has no Windows binding
//! dependencies.

#![allow(non_snake_case, clippy::upper_case_acronyms)]

use super::*;
use std::ffi::c_void;
use std::ptr::null_mut;

type HANDLE = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(
        lpFileName: *const u16,
        dwDesiredAccess: u32,
        dwShareMode: u32,
        lpSecurityAttributes: *mut c_void,
        dwCreationDisposition: u32,
        dwFlagsAndAttributes: u32,
        hTemplateFile: HANDLE,
    ) -> HANDLE;
    fn DeviceIoControl(
        hDevice: HANDLE,
        dwIoControlCode: u32,
        lpInBuffer: *mut c_void,
        nInBufferSize: u32,
        lpOutBuffer: *mut c_void,
        nOutBufferSize: u32,
        lpBytesReturned: *mut u32,
        lpOverlapped: *mut c_void,
    ) -> i32;
    fn CloseHandle(hObject: HANDLE) -> i32;
    fn GetLogicalDrives() -> u32;
    fn GetDriveTypeW(lpRootPathName: *const u16) -> u32;
    fn GetDiskFreeSpaceExW(
        lpDirectoryName: *const u16,
        lpFreeBytesAvailableToCaller: *mut u64,
        lpTotalNumberOfBytes: *mut u64,
        lpTotalNumberOfFreeBytes: *mut u64,
    ) -> i32;
    fn GetVolumeInformationW(
        lpRootPathName: *const u16,
        lpVolumeNameBuffer: *mut u16,
        nVolumeNameSize: u32,
        lpVolumeSerialNumber: *mut u32,
        lpMaximumComponentLength: *mut u32,
        lpFileSystemFlags: *mut u32,
        lpFileSystemNameBuffer: *mut u16,
        nFileSystemNameSize: u32,
    ) -> i32;
    fn SetErrorMode(uMode: u32) -> u32;
}

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_READ: u32 = 0x1;
const FILE_SHARE_WRITE: u32 = 0x2;
const OPEN_EXISTING: u32 = 3;
const SEM_FAILCRITICALERRORS: u32 = 0x0001;

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const IOCTL_STORAGE_GET_DEVICE_NUMBER: u32 = 0x002D_1080;
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const SMART_RCV_DRIVE_DATA: u32 = 0x0007_C088;
const IOCTL_ATA_PASS_THROUGH: u32 = 0x0004_D02C;

// STORAGE_PROPERTY_ID values
const STORAGE_DEVICE_PROPERTY: u32 = 0;
const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: u32 = 7;
const STORAGE_ADAPTER_PROTOCOL_SPECIFIC_PROPERTY: u32 = 49;
const STORAGE_DEVICE_PROTOCOL_SPECIFIC_PROPERTY: u32 = 50;

const PROTOCOL_TYPE_NVME: u32 = 3;
const NVME_DATA_TYPE_IDENTIFY: u32 = 1;
const NVME_DATA_TYPE_LOG_PAGE: u32 = 2;

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

struct Handle(HANDLE);

impl Handle {
    fn open(path: &str, access: u32) -> Option<Handle> {
        let w = wide(path);
        let h = unsafe {
            CreateFileW(
                w.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null_mut(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if h.is_null() || h as isize == -1 {
            None
        } else {
            Some(Handle(h))
        }
    }

    /// Issue an IOCTL with separate in/out byte buffers. Returns bytes
    /// written to `out` on success.
    fn ioctl(&self, code: u32, input: &mut [u8], out: &mut [u8]) -> Option<usize> {
        let mut returned = 0u32;
        let (ip, il) = if input.is_empty() {
            (null_mut(), 0)
        } else {
            (input.as_mut_ptr() as *mut c_void, input.len() as u32)
        };
        let ok = unsafe {
            DeviceIoControl(
                self.0,
                code,
                ip,
                il,
                out.as_mut_ptr() as *mut c_void,
                out.len() as u32,
                &mut returned,
                null_mut(),
            )
        };
        if ok != 0 {
            Some(returned as usize)
        } else {
            None
        }
    }

    /// IOCTL where the same buffer is used for input and output.
    fn ioctl_inout(&self, code: u32, buf: &mut [u8]) -> Option<usize> {
        let mut returned = 0u32;
        let p = buf.as_mut_ptr() as *mut c_void;
        let ok = unsafe {
            DeviceIoControl(
                self.0,
                code,
                p,
                buf.len() as u32,
                p,
                buf.len() as u32,
                &mut returned,
                null_mut(),
            )
        };
        if ok != 0 {
            Some(returned as usize)
        } else {
            None
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn rd_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn wr_u32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn c_string_at(buf: &[u8], off: u32) -> String {
    let off = off as usize;
    if off == 0 || off >= buf.len() {
        return String::new();
    }
    let end = buf[off..]
        .iter()
        .position(|c| *c == 0)
        .map(|p| off + p)
        .unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[off..end]).trim().to_string()
}

fn bus_name(bus: u32) -> &'static str {
    match bus {
        0x01 => "SCSI",
        0x02 => "ATAPI",
        0x03 => "ATA",
        0x04 => "IEEE 1394",
        0x06 => "Fibre Channel",
        0x07 => "USB",
        0x08 => "RAID",
        0x09 => "iSCSI",
        0x0A => "SAS",
        0x0B => "SATA",
        0x0C => "SD",
        0x0D => "MMC",
        0x0E | 0x0F => "Virtual",
        0x10 => "Storage Spaces",
        0x11 => "NVM Express",
        0x12 => "SCM",
        0x13 => "UFS",
        _ => "Unknown",
    }
}

const BUS_USB: u32 = 0x07;
const BUS_NVME: u32 = 0x11;

/// STORAGE_DEVICE_DESCRIPTOR: (vendor, product, revision, serial, bus, removable)
fn query_device(h: &Handle) -> Option<(String, String, String, String, u32, bool)> {
    let mut q = [0u8; 12];
    wr_u32(&mut q, 0, STORAGE_DEVICE_PROPERTY);
    let mut out = vec![0u8; 1024];
    let n = h.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, &mut q, &mut out)?;
    if n < 36 {
        return None;
    }
    let removable = out[10] != 0;
    let vendor = c_string_at(&out, rd_u32(&out, 12));
    let product = c_string_at(&out, rd_u32(&out, 16));
    let rev = c_string_at(&out, rd_u32(&out, 20));
    let serial = c_string_at(&out, rd_u32(&out, 24));
    let bus = rd_u32(&out, 28);
    Some((vendor, product, rev, serial, bus, removable))
}

fn query_seek_penalty(h: &Handle) -> Option<bool> {
    let mut q = [0u8; 12];
    wr_u32(&mut q, 0, STORAGE_DEVICE_SEEK_PENALTY_PROPERTY);
    let mut out = [0u8; 12];
    let n = h.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, &mut q, &mut out)?;
    if n < 9 {
        return None;
    }
    Some(out[8] != 0)
}

fn query_size(h: &Handle) -> Option<u64> {
    let mut out = [0u8; 256];
    let n = h.ioctl(IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &mut [], &mut out)?;
    if n < 32 {
        return None;
    }
    Some(u64::from_le_bytes(out[24..32].try_into().ok()?))
}

// --- ATA commands -------------------------------------------------------------
//
// Three ways to talk ATA, tried in order:
//   1. SMART_RCV_DRIVE_DATA / SMART_SEND_DRIVE_COMMAND (classic, AHCI / RST)
//   2. IOCTL_ATA_PASS_THROUGH
//   3. SCSI ATA PASS-THROUGH(16) via IOCTL_SCSI_PASS_THROUGH (USB-SATA bridges, "SAT")

const SMART_SEND_DRIVE_COMMAND: u32 = 0x0007_C084;
const IOCTL_SCSI_PASS_THROUGH: u32 = 0x0004_D004;

/// One ATA register set. `count` / `lba_low` double as the SMART log address
/// and self-test sub-command.
#[derive(Clone, Copy)]
struct AtaCmd {
    features: u8,
    count: u8,
    lba_low: u8,
    lba_mid: u8,
    lba_hi: u8,
    command: u8,
}

impl AtaCmd {
    const fn identify() -> Self {
        AtaCmd {
            features: 0,
            count: 1,
            lba_low: 1,
            lba_mid: 0,
            lba_hi: 0,
            command: 0xEC,
        }
    }
    /// SMART sub-command (B0h) with the 4Fh/C2h signature.
    const fn smart(feature: u8, lba_low: u8) -> Self {
        AtaCmd {
            features: feature,
            count: 1,
            lba_low,
            lba_mid: 0x4F,
            lba_hi: 0xC2,
            command: 0xB0,
        }
    }
}

/// Build a SENDCMDINPARAMS (packed, 32 bytes + 1 byte buffer).
fn sendcmd(drive: u8, c: AtaCmd, buffer_size: u32) -> [u8; 33] {
    let mut b = [0u8; 33];
    wr_u32(&mut b, 0, buffer_size); // cBufferSize
                                    // IDEREGS at offset 4
    b[4] = c.features; // bFeaturesReg
    b[5] = c.count; // bSectorCountReg
    b[6] = c.lba_low; // bSectorNumberReg
    b[7] = c.lba_mid; // bCylLowReg
    b[8] = c.lba_hi; // bCylHighReg
    b[9] = 0xA0 | ((drive & 1) << 4); // bDriveHeadReg
    b[10] = c.command; // bCommandReg
    b[12] = drive; // bDriveNumber
    b
}

fn smart_rcv(h: &Handle, drive: u8, c: AtaCmd) -> Option<Vec<u8>> {
    let mut input = sendcmd(drive, c, 512);
    // SENDCMDOUTPARAMS header is 16 bytes, followed by the 512-byte sector.
    let mut out = vec![0u8; 16 + 512];
    let n = h.ioctl(SMART_RCV_DRIVE_DATA, &mut input[..32], &mut out)?;
    if n < 16 + 362 {
        return None;
    }
    // DriverStatus.bDriverError
    if out[4] != 0 {
        return None;
    }
    let data = out[16..16 + 512].to_vec();
    if data.iter().all(|b| *b == 0) {
        return None;
    }
    Some(data)
}

/// Non-data SMART command (e.g. EXECUTE OFF-LINE IMMEDIATE).
fn smart_send(h: &Handle, drive: u8, c: AtaCmd) -> bool {
    let mut input = sendcmd(drive, c, 0);
    let mut out = vec![0u8; 16 + 4];
    match h.ioctl(SMART_SEND_DRIVE_COMMAND, &mut input[..32], &mut out) {
        Some(_) => out[4] == 0,
        None => false,
    }
}

/// ATA_PASS_THROUGH_EX (x64 layout = 48 bytes) followed by a 512-byte buffer.
const APT_SIZE: usize = 48;

fn ata_pass_through(h: &Handle, c: AtaCmd, data_in: bool) -> Option<Vec<u8>> {
    let ptr_size = std::mem::size_of::<usize>();
    let header = if ptr_size == 8 { APT_SIZE } else { 40 };
    let len = if data_in { 512 } else { 0 };
    let mut b = vec![0u8; header + 512];
    b[0..2].copy_from_slice(&(header as u16).to_le_bytes()); // Length
    let flags: u16 = 0x0001 | if data_in { 0x0002 } else { 0 }; // DRDY_REQUIRED | DATA_IN
    b[2..4].copy_from_slice(&flags.to_le_bytes());
    wr_u32(&mut b, 8, len); // DataTransferLength
    wr_u32(&mut b, 12, 5); // TimeOutValue (s)
                           // DataBufferOffset (ULONG_PTR)
    if ptr_size == 8 {
        b[24..32].copy_from_slice(&(header as u64).to_le_bytes());
    } else {
        wr_u32(&mut b, 20, header as u32);
    }
    let tf = header - 8; // CurrentTaskFile is the last 8 bytes of the header
    b[tf] = c.features;
    b[tf + 1] = c.count;
    b[tf + 2] = c.lba_low;
    b[tf + 3] = c.lba_mid;
    b[tf + 4] = c.lba_hi;
    b[tf + 5] = 0xA0; // device
    b[tf + 6] = c.command;
    h.ioctl_inout(IOCTL_ATA_PASS_THROUGH, &mut b)?;
    // Status register: bit 0 = ERR
    if b[tf + 6] & 0x01 != 0 {
        return None;
    }
    if !data_in {
        return Some(Vec::new());
    }
    let data = b[header..header + 512].to_vec();
    if data.iter().all(|x| *x == 0) {
        return None;
    }
    Some(data)
}

/// SCSI ATA PASS-THROUGH(16) for USB-to-SATA bridges (SAT).
/// SCSI_PASS_THROUGH x64 layout: 56-byte header, 32-byte sense, then data.
fn sat_pass_through(h: &Handle, c: AtaCmd, data_in: bool) -> Option<Vec<u8>> {
    let ptr_size = std::mem::size_of::<usize>();
    let header: usize = if ptr_size == 8 { 56 } else { 44 };
    let sense_off = header;
    let data_off = header + 32;
    let len: usize = if data_in { 512 } else { 0 };
    let mut b = vec![0u8; data_off + 512];
    b[0..2].copy_from_slice(&(header as u16).to_le_bytes()); // Length
    b[6] = 16; // CdbLength
    b[7] = 32; // SenseInfoLength
    b[8] = if data_in { 1 } else { 2 }; // DataIn: SCSI_IOCTL_DATA_IN / UNSPECIFIED
    wr_u32(&mut b, 12, len as u32); // DataTransferLength
    wr_u32(&mut b, 16, 5); // TimeOutValue
    let cdb_off = if ptr_size == 8 {
        b[24..32].copy_from_slice(&(data_off as u64).to_le_bytes()); // DataBufferOffset
        wr_u32(&mut b, 32, sense_off as u32); // SenseInfoOffset
        36
    } else {
        wr_u32(&mut b, 20, data_off as u32);
        wr_u32(&mut b, 24, sense_off as u32);
        28
    };
    let cdb = &mut b[cdb_off..cdb_off + 16];
    cdb[0] = 0x85; // ATA PASS-THROUGH(16)
    if data_in {
        cdb[1] = 4 << 1; // protocol: PIO data-in
        cdb[2] = 0x0E; // T_DIR=in, BYT_BLOK=1, T_LENGTH=sector count
    } else {
        cdb[1] = 3 << 1; // protocol: non-data
        cdb[2] = 0x20; // CK_COND
    }
    cdb[4] = c.features;
    cdb[6] = c.count;
    cdb[8] = c.lba_low;
    cdb[10] = c.lba_mid;
    cdb[12] = c.lba_hi;
    cdb[13] = 0xA0;
    cdb[14] = c.command;
    h.ioctl_inout(IOCTL_SCSI_PASS_THROUGH, &mut b)?;
    let scsi_status = b[2];
    if scsi_status != 0 && data_in {
        return None;
    }
    if !data_in {
        return Some(Vec::new());
    }
    let data = b[data_off..data_off + 512].to_vec();
    if data.iter().all(|x| *x == 0) {
        return None;
    }
    Some(data)
}

/// Read one 512-byte sector with an ATA data-in command, trying each route.
fn ata_read(h: &Handle, drive: u8, c: AtaCmd, usb: bool) -> Option<Vec<u8>> {
    if usb {
        return sat_pass_through(h, c, true).or_else(|| ata_pass_through(h, c, true));
    }
    smart_rcv(h, drive, c).or_else(|| ata_pass_through(h, c, true))
}

/// Send a non-data ATA command, trying each route.
fn ata_exec(h: &Handle, drive: u8, c: AtaCmd, usb: bool) -> bool {
    if usb {
        return sat_pass_through(h, c, false).is_some() || ata_pass_through(h, c, false).is_some();
    }
    smart_send(h, drive, c) || ata_pass_through(h, c, false).is_some()
}

fn read_ata(h: &Handle, drive: u8, disk: &mut Disk, usb: bool) -> bool {
    let Some(ident) = ata_read(h, drive, AtaCmd::identify(), usb) else {
        return false;
    };
    apply_ata_identify(disk, &ident);
    disk.via_usb = usb;

    // SMART READ DATA (B0h / D0h), READ THRESHOLDS (B0h / D1h)
    let data = ata_read(h, drive, AtaCmd::smart(0xD0, 1), usb);
    let thr = ata_read(h, drive, AtaCmd::smart(0xD1, 1), usb);
    disk.protocol = Protocol::Ata;
    match data {
        Some(d) => {
            apply_ata_smart(disk, &d, thr.as_deref());
            true
        }
        None => {
            disk.smart_note = Some("This drive did not return S.M.A.R.T. data.".into());
            true
        }
    }
}

// --- NVMe via IOCTL_STORAGE_QUERY_PROPERTY ----------------------------------

/// STORAGE_PROPERTY_QUERY (8 bytes) + STORAGE_PROTOCOL_SPECIFIC_DATA (40 bytes)
/// followed by the data buffer.
fn nvme_query(h: &Handle, property: u32, data_type: u32, value: u32, sub_value: u32, len: usize) -> Option<Vec<u8>> {
    const HDR: usize = 8 + 40;
    let mut b = vec![0u8; HDR + len];
    wr_u32(&mut b, 0, property); // PropertyId
    wr_u32(&mut b, 4, 0); // QueryType = PropertyStandardQuery
    let p = 8;
    wr_u32(&mut b, p, PROTOCOL_TYPE_NVME); // ProtocolType
    wr_u32(&mut b, p + 4, data_type); // DataType
    wr_u32(&mut b, p + 8, value); // ProtocolDataRequestValue
    wr_u32(&mut b, p + 12, sub_value); // ProtocolDataRequestSubValue
    wr_u32(&mut b, p + 16, 40); // ProtocolDataOffset
    wr_u32(&mut b, p + 20, len as u32); // ProtocolDataLength
    let n = h.ioctl_inout(IOCTL_STORAGE_QUERY_PROPERTY, &mut b)?;
    // Output: STORAGE_PROTOCOL_DATA_DESCRIPTOR { Version, Size, ProtocolSpecificData }
    let off = rd_u32(&b, 8 + 16) as usize;
    let dlen = rd_u32(&b, 8 + 20) as usize;
    let start = 8 + off;
    if n < start || dlen == 0 || start + dlen.min(len) > b.len() {
        return None;
    }
    let data = b[start..start + dlen.min(len)].to_vec();
    if data.iter().all(|x| *x == 0) {
        return None;
    }
    Some(data)
}

fn read_nvme(h: &Handle, disk: &mut Disk) -> bool {
    let ident = nvme_query(
        h,
        STORAGE_ADAPTER_PROTOCOL_SPECIFIC_PROPERTY,
        NVME_DATA_TYPE_IDENTIFY,
        1,
        0,
        4096,
    )
    .or_else(|| {
        nvme_query(
            h,
            STORAGE_DEVICE_PROTOCOL_SPECIFIC_PROPERTY,
            NVME_DATA_TYPE_IDENTIFY,
            1,
            0,
            4096,
        )
    });
    let (wc, cc) = match &ident {
        Some(id) => apply_nvme_identify(disk, id),
        None => (0, 0),
    };
    let log = nvme_query(
        h,
        STORAGE_DEVICE_PROTOCOL_SPECIFIC_PROPERTY,
        NVME_DATA_TYPE_LOG_PAGE,
        2,
        0,
        512,
    )
    .or_else(|| {
        nvme_query(
            h,
            STORAGE_ADAPTER_PROTOCOL_SPECIFIC_PROPERTY,
            NVME_DATA_TYPE_LOG_PAGE,
            2,
            0,
            512,
        )
    });
    match log {
        Some(l) => {
            disk.protocol = Protocol::Nvme;
            disk.is_ssd = true;
            disk.interface = "NVM Express".into();
            if disk.transfer_mode == "----" {
                disk.transfer_mode = "PCIe".into();
            }
            apply_nvme_health(disk, &l, wc, cc);
            true
        }
        None => ident.is_some(),
    }
}

// --- Volumes ----------------------------------------------------------------

/// Map drive letters to physical drive numbers.
fn volumes() -> Vec<(u32, Volume)> {
    let mut out = Vec::new();
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = wide(&format!("{}:\\", letter));
        let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
        if kind != DRIVE_FIXED && kind != DRIVE_REMOVABLE {
            continue;
        }
        let Some(h) = Handle::open(&format!("\\\\.\\{}:", letter), 0) else {
            continue;
        };
        let mut out_num = [0u8; 12];
        if h.ioctl(IOCTL_STORAGE_GET_DEVICE_NUMBER, &mut [], &mut out_num)
            .is_none()
        {
            continue;
        }
        drop(h);
        let disk_no = rd_u32(&out_num, 4);
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        unsafe {
            GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, &mut free);
        }
        let mut name = [0u16; 261];
        unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                name.as_mut_ptr(),
                name.len() as u32,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                0,
            );
        }
        out.push((
            disk_no,
            Volume {
                letter,
                label: from_wide(&name),
                total,
                free,
            },
        ));
    }
    out
}

// --- Scan -------------------------------------------------------------------

const BUS_SPACES: u32 = 0x10;

/// Mounted .vhd / .vhdx files (BusTypeFileBackedVirtual).
const BUS_FILE_VIRTUAL: u32 = 0x0F;

/// Microsoft's virtual disks are not real drives and have no S.M.A.R.T., so
/// they are hidden from the list: Storage Spaces virtual disks ("Msft Storage
/// Space Device") and mounted VHD/VHDX files ("Msft Virtual Disk", used by
/// Windows Backup, Dev Drive, WSL, Hyper-V and others).
fn is_virtual_disk(vendor: &str, product: &str, bus: u32) -> bool {
    let p = product.to_ascii_lowercase();
    let msft = vendor.eq_ignore_ascii_case("msft") || p.starts_with("msft ");
    bus == BUS_SPACES
        || bus == BUS_FILE_VIRTUAL
        || p.contains("storage space")
        || (msft && (p.contains("space") || p.contains("virtual disk")))
}

/// One pool as reported by Windows Storage Management.
struct RawPool {
    name: String,
    members: Vec<u32>,
    /// (virtual disk name, resiliency, disk number of the virtual disk)
    vdisks: Vec<(String, String, Option<u32>)>,
}

#[cfg(test)]
mod virtual_disk_tests {
    use super::*;

    #[test]
    fn hides_microsoft_virtual_disks() {
        assert!(is_virtual_disk("Msft", "Virtual Disk", 0x0B));
        assert!(is_virtual_disk("", "Msft Virtual Disk", 0x0B));
        assert!(is_virtual_disk("Msft", "Storage Space Device", 0x10));
        assert!(is_virtual_disk("", "Some VHD", 0x0F));
        assert!(!is_virtual_disk("", "Samsung SSD 990 PRO 2TB", 0x11));
        assert!(!is_virtual_disk("WDC", "WD40EFRX-68N32N0", 0x0B));
    }
}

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
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

const POOL_SCRIPT: &str = r#"[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'SilentlyContinue'
foreach ($p in (Get-StoragePool -IsPrimordial $false)) {
  "POOL`t$($p.FriendlyName)"
  foreach ($d in ($p | Get-PhysicalDisk)) { "PD`t$($d.DeviceId)" }
  foreach ($v in ($p | Get-VirtualDisk)) {
    $n = ($v | Get-Disk).Number
    "VD`t$($v.FriendlyName)`t$($v.ResiliencySettingName)`t$n"
  }
}
foreach ($d in (Get-CimInstance Win32_DiskDrive)) {
  $parent = (Get-PnpDeviceProperty -InstanceId $d.PNPDeviceID -KeyName DEVPKEY_Device_Parent).Data
  if (-not $parent) { continue }
  $k = Get-PnpDeviceProperty -InstanceId $parent -KeyName DEVPKEY_PciDevice_CurrentLinkSpeed,DEVPKEY_PciDevice_CurrentLinkWidth,DEVPKEY_PciDevice_MaxLinkSpeed,DEVPKEY_PciDevice_MaxLinkWidth
  $v = @{}; foreach ($x in $k) { $v[$x.KeyName] = $x.Data }
  if ($v['DEVPKEY_PciDevice_CurrentLinkSpeed']) {
    "LINK`t$($d.Index)`t$($v['DEVPKEY_PciDevice_CurrentLinkSpeed'])`t$($v['DEVPKEY_PciDevice_CurrentLinkWidth'])`t$($v['DEVPKEY_PciDevice_MaxLinkSpeed'])`t$($v['DEVPKEY_PciDevice_MaxLinkWidth'])"
  }
}"#;

/// PCIe link from the PowerShell lookup: (disk number, "PCIe 4.0 x4 | PCIe 4.0 x4").
fn parse_links(text: &str) -> Vec<(u32, String)> {
    let gen = |s: &str| -> Option<String> {
        let n: u32 = s.trim().parse().ok()?;
        if (1..=7).contains(&n) {
            Some(format!("PCIe {}.0", n))
        } else {
            None
        }
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let p: Vec<&str> = line.trim_end_matches('\r').split('\t').collect();
        if p.len() >= 4 && p[0] == "LINK" {
            let Ok(idx) = p[1].trim().parse::<u32>() else { continue };
            let Some(cur) = gen(p[2]) else { continue };
            let cur = format!("{} x{}", cur, p[3].trim());
            let max = match (p.get(4).and_then(|s| gen(s)), p.get(5)) {
                (Some(g), Some(w)) if !w.trim().is_empty() => format!("{} x{}", g, w.trim()),
                _ => cur.clone(),
            };
            out.push((idx, format!("{} | {}", cur, max)));
        }
    }
    out
}

fn parse_pools(text: &str) -> Vec<RawPool> {
    let mut pools: Vec<RawPool> = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.trim_end_matches('\r').split('\t').collect();
        match parts.first().copied() {
            Some("POOL") if parts.len() >= 2 => pools.push(RawPool {
                name: parts[1].trim().to_string(),
                members: Vec::new(),
                vdisks: Vec::new(),
            }),
            Some("PD") if parts.len() >= 2 => {
                if let (Some(p), Ok(n)) = (pools.last_mut(), parts[1].trim().parse::<u32>()) {
                    p.members.push(n);
                }
            }
            Some("VD") if parts.len() >= 2 => {
                if let Some(p) = pools.last_mut() {
                    let res = parts.get(2).map(|s| s.trim().to_string()).unwrap_or_default();
                    let num = parts.get(3).and_then(|s| s.trim().parse::<u32>().ok());
                    p.vdisks.push((parts[1].trim().to_string(), res, num));
                }
            }
            _ => {}
        }
    }
    pools
}

/// Ask Windows which physical drives belong to which storage pool. Runs a
/// hidden PowerShell (Storage module) with a time limit; returns nothing on
/// systems without pools or if it fails.
fn query_pools() -> (Vec<RawPool>, Vec<(u32, String)>) {
    let text = run_powershell(POOL_SCRIPT, 15);
    (parse_pools(&text), parse_links(&text))
}

/// Run a PowerShell script hidden, with a time limit. Returns its output
/// (empty on failure or timeout).
pub fn run_powershell(script: &str, timeout_secs: u64) -> String {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let child = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-EncodedCommand",
            ])
            .arg(base64(&utf16))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        let Ok(mut child) = child else { return String::new() };
        let Some(mut stdout) = child.stdout.take() else { return String::new() };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let _ = std::io::Read::read_to_end(&mut stdout, &mut out);
            let _ = tx.send(out);
        });
        let out = rx.recv_timeout(std::time::Duration::from_secs(timeout_secs));
        if out.is_err() {
            // Out of time: end it, or stuck ones would pile up scan after scan.
            let _ = child.kill();
        }
        let _ = child.wait();
        String::from_utf8_lossy(&out.unwrap_or_default()).into_owned()
    }
    #[cfg(not(windows))]
    {
        let _ = (timeout_secs, base64(script.as_bytes()));
        String::new()
    }
}

pub fn scan() -> Vec<Disk> {
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS);
    }
    // Pool lookup runs alongside the drive scan.
    let pools_job = std::thread::spawn(query_pools);
    let vols = volumes();
    let mut disks = Vec::new();
    let mut misses = 0;
    for idx in 0..64u32 {
        let path = format!("\\\\.\\PhysicalDrive{}", idx);
        let Some(qh) = Handle::open(&path, 0) else {
            misses += 1;
            if misses > 8 && idx > 16 {
                break;
            }
            continue;
        };
        let Some((vendor, product, rev, serial, bus, removable)) = query_device(&qh) else {
            continue;
        };
        if is_virtual_disk(&vendor, &product, bus) {
            continue;
        }
        let mut d = Disk::new(idx);
        d.model = if vendor.is_empty() || product.starts_with(&vendor) {
            product.clone()
        } else {
            format!("{} {}", vendor, product)
        };
        d.firmware = rev;
        d.serial = serial;
        d.removable = removable;
        d.interface = bus_name(bus).to_string();
        d.size_bytes = query_size(&qh).unwrap_or(0);
        if let Some(seek) = query_seek_penalty(&qh) {
            d.is_ssd = !seek;
        }
        drop(qh);

        // SMART needs read/write access (and administrator rights).
        let rw = Handle::open(&path, GENERIC_READ | GENERIC_WRITE);
        match rw {
            None => {
                d.smart_note = Some("Run Flash Health as administrator to read S.M.A.R.T. data.".into());
            }
            Some(h) => {
                let ok = if bus == BUS_NVME {
                    read_nvme(&h, &mut d) || read_ata(&h, idx as u8, &mut d, false)
                } else {
                    read_ata(&h, idx as u8, &mut d, bus == BUS_USB) || read_nvme(&h, &mut d)
                };
                if !ok {
                    d.smart_note = Some(if bus == BUS_USB {
                        "S.M.A.R.T. is not available through this USB adapter.".into()
                    } else {
                        "S.M.A.R.T. data is not available for this drive.".into()
                    });
                }
            }
        }
        if !d.smart_available && d.smart_note.is_none() {
            d.smart_note = Some("S.M.A.R.T. data is not available for this drive.".into());
        }
        if bus == BUS_NVME && d.interface != "NVM Express" {
            d.interface = "NVM Express".into();
        }
        if bus == BUS_USB {
            d.via_usb = true;
            d.link = Some("USB".into());
        }
        d.volumes = vols.iter().filter(|(n, _)| *n == idx).map(|(_, v)| v.clone()).collect();
        disks.push(d);
    }

    // Attach PCIe link speed and storage pool membership.
    let (pools, links) = pools_job.join().unwrap_or_default();
    for (idx, link) in links {
        if let Some(d) = disks.iter_mut().find(|d| d.index == idx) {
            if d.protocol == Protocol::Nvme {
                d.transfer_mode = link.clone();
            }
            d.link = Some(link);
        }
    }
    for p in pools {
        let info = PoolInfo {
            name: p.name.clone(),
            virtual_disks: p
                .vdisks
                .iter()
                .map(|(name, res, num)| PoolVirtualDisk {
                    name: name.clone(),
                    resiliency: res.clone(),
                    volumes: match num {
                        Some(n) => vols.iter().filter(|(dn, _)| dn == n).map(|(_, v)| v.clone()).collect(),
                        None => Vec::new(),
                    },
                })
                .collect(),
            members: p.members.clone(),
        };
        for d in disks.iter_mut() {
            if p.members.contains(&d.index) {
                d.pool = Some(info.clone());
            }
        }
    }
    disks
}

/// Used by the UI to warn when not elevated.
pub fn is_admin() -> bool {
    #[link(name = "shell32")]
    extern "system" {
        fn IsUserAnAdmin() -> i32;
    }
    unsafe { IsUserAnAdmin() != 0 }
}

/// Windows "app mode" (Settings > Personalisation > Colours).
pub fn system_prefers_dark() -> Option<bool> {
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: *mut c_void,
            lpSubKey: *const u16,
            lpValue: *const u16,
            dwFlags: u32,
            pdwType: *mut u32,
            pvData: *mut c_void,
            pcbData: *mut u32,
        ) -> i32;
    }
    let hkcu = 0x8000_0001u32 as i32 as isize as *mut c_void;
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let val = wide("AppsUseLightTheme");
    let mut data = 0u32;
    let mut size = 4u32;
    let r = unsafe {
        RegGetValueW(
            hkcu,
            key.as_ptr(),
            val.as_ptr(),
            0x0000_0010, // RRF_RT_REG_DWORD
            null_mut(),
            &mut data as *mut u32 as *mut c_void,
            &mut size,
        )
    };
    if r == 0 {
        Some(data == 0)
    } else {
        None
    }
}

/// Colour the native title bar to match the app theme (Windows 10 1809+ for
/// dark mode, Windows 11 for the custom caption colour). Finds this
/// process's top-level window(s) and applies DWM attributes.
pub fn style_title_bar(dark: bool, caption: (u8, u8, u8), text: (u8, u8, u8)) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(cb: unsafe extern "system" fn(*mut c_void, isize) -> i32, lparam: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
        fn IsWindowVisible(hwnd: *mut c_void) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
    }
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(hwnd: *mut c_void, attr: u32, value: *const c_void, size: u32) -> i32;
    }

    struct Ctx {
        pid: u32,
        found: Vec<isize>,
    }
    unsafe extern "system" fn cb(hwnd: *mut c_void, lparam: isize) -> i32 {
        let ctx = &mut *(lparam as *mut Ctx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == ctx.pid && IsWindowVisible(hwnd) != 0 {
            ctx.found.push(hwnd as isize);
        }
        1
    }

    let mut ctx = Ctx {
        pid: unsafe { GetCurrentProcessId() },
        found: Vec::new(),
    };
    unsafe {
        EnumWindows(cb, &mut ctx as *mut Ctx as isize);
    }
    let colorref = |c: (u8, u8, u8)| -> u32 { (c.0 as u32) | ((c.1 as u32) << 8) | ((c.2 as u32) << 16) };
    let dark_flag: i32 = dark as i32;
    let cap = colorref(caption);
    let txt = colorref(text);
    for h in &ctx.found {
        let hwnd = *h as *mut c_void;
        unsafe {
            // DWMWA_USE_IMMERSIVE_DARK_MODE (20, or 19 on older Windows 10)
            if DwmSetWindowAttribute(hwnd, 20, &dark_flag as *const i32 as *const c_void, 4) != 0 {
                DwmSetWindowAttribute(hwnd, 19, &dark_flag as *const i32 as *const c_void, 4);
            }
            // DWMWA_CAPTION_COLOR (35) and DWMWA_TEXT_COLOR (36): Windows 11
            DwmSetWindowAttribute(hwnd, 35, &cap as *const u32 as *const c_void, 4);
            DwmSetWindowAttribute(hwnd, 36, &txt as *const u32 as *const c_void, 4);
            // DWMWA_WINDOW_CORNER_PREFERENCE (33) = DWMWCP_ROUND (2): rounded
            // corners for the frameless window on Windows 11.
            let round: u32 = 2;
            DwmSetWindowAttribute(hwnd, 33, &round as *const u32 as *const c_void, 4);
        }
    }
    !ctx.found.is_empty()
}

// --- Self-tests -----------------------------------------------------------------

use super::selftest::{self, TestKind};

const IOCTL_STORAGE_PROTOCOL_COMMAND: u32 = 0x002D_D3C0;

fn open_rw(index: u32) -> Result<Handle, String> {
    Handle::open(&format!("\\\\.\\PhysicalDrive{}", index), GENERIC_READ | GENERIC_WRITE)
        .ok_or_else(|| "Could not open the drive (administrator rights are needed).".to_string())
}

fn drive_bus(h: &Handle) -> u32 {
    query_device(h).map(|d| d.4).unwrap_or(0)
}

/// Send an NVMe admin command with no data transfer through
/// IOCTL_STORAGE_PROTOCOL_COMMAND. Windows only allows some admin commands
/// here; Device Self-test (14h) is allowed on current Windows 10/11.
fn nvme_admin_no_data(h: &Handle, opcode: u8, nsid: u32, cdw10: u32) -> bool {
    const HDR: usize = 80;
    let mut b = vec![0u8; HDR + 64];
    wr_u32(&mut b, 0, 1); // Version = STORAGE_PROTOCOL_STRUCTURE_VERSION
    wr_u32(&mut b, 4, HDR as u32); // Length
    wr_u32(&mut b, 8, PROTOCOL_TYPE_NVME); // ProtocolType
    wr_u32(&mut b, 12, 0x8000_0000); // Flags = ADAPTER_REQUEST
    wr_u32(&mut b, 24, 64); // CommandLength
    wr_u32(&mut b, 40, 10); // TimeOutValue (s)
    wr_u32(&mut b, 56, 1); // CommandSpecific = NVME_ADMIN_COMMAND
    b[HDR] = opcode; // CDW0 opcode
    wr_u32(&mut b, HDR + 4, nsid); // NSID
    wr_u32(&mut b, HDR + 40, cdw10); // CDW10
    if h.ioctl_inout(IOCTL_STORAGE_PROTOCOL_COMMAND, &mut b).is_none() {
        return false;
    }
    rd_u32(&b, 16) == 1 // ReturnStatus == STORAGE_PROTOCOL_STATUS_SUCCESS
}

fn nvme_selftest_supported(h: &Handle) -> bool {
    let ident = nvme_query(
        h,
        STORAGE_ADAPTER_PROTOCOL_SPECIFIC_PROPERTY,
        NVME_DATA_TYPE_IDENTIFY,
        1,
        0,
        4096,
    );
    match ident {
        // OACS (bytes 256-257) bit 4: Device Self-test supported
        Some(id) if id.len() > 257 => u16::from_le_bytes([id[256], id[257]]) & 0x10 != 0,
        _ => false,
    }
}

/// Current self-test state and log for a drive.
pub fn self_test_status(index: u32) -> selftest::Status {
    let h = match open_rw(index) {
        Ok(h) => h,
        Err(e) => {
            return selftest::Status {
                note: Some(e),
                ..Default::default()
            };
        }
    };
    let bus = drive_bus(&h);
    if bus == BUS_NVME {
        let supported = nvme_selftest_supported(&h);
        let log = nvme_query(
            &h,
            STORAGE_DEVICE_PROTOCOL_SPECIFIC_PROPERTY,
            NVME_DATA_TYPE_LOG_PAGE,
            6,
            0,
            564,
        )
        .or_else(|| {
            nvme_query(
                &h,
                STORAGE_ADAPTER_PROTOCOL_SPECIFIC_PROPERTY,
                NVME_DATA_TYPE_LOG_PAGE,
                6,
                0,
                564,
            )
        });
        let mut st = match log {
            Some(l) => selftest::parse_nvme(&l, supported),
            None => selftest::Status {
                supported,
                note: Some("This drive did not return a self-test log.".into()),
                ..Default::default()
            },
        };
        st.extended_minutes = st.extended_minutes.or(Some(30));
        return st;
    }
    let usb = bus == BUS_USB;
    let drive = index as u8;
    let Some(data) = ata_read(&h, drive, AtaCmd::smart(0xD0, 1), usb) else {
        return selftest::Status {
            note: Some("This drive did not return S.M.A.R.T. data, so self-tests are not available.".into()),
            ..Default::default()
        };
    };
    // SMART READ LOG (D5h), log address 06h = self-test log
    let log = ata_read(&h, drive, AtaCmd::smart(0xD5, 6), usb);
    selftest::parse_ata(&data, log.as_deref())
}

/// Start a short or extended self-test. The drive runs it in the background.
pub fn start_self_test(index: u32, kind: TestKind) -> Result<(), String> {
    let h = open_rw(index)?;
    let bus = drive_bus(&h);
    let ok = if bus == BUS_NVME {
        let code = match kind {
            TestKind::Short => 1,
            TestKind::Extended => 2,
        };
        nvme_admin_no_data(&h, 0x14, 0xFFFF_FFFF, code)
    } else {
        let sub = match kind {
            TestKind::Short => 1,
            TestKind::Extended => 2,
        };
        // SMART EXECUTE OFF-LINE IMMEDIATE (D4h), off-line mode
        ata_exec(&h, index as u8, AtaCmd::smart(0xD4, sub), bus == BUS_USB)
    };
    if ok {
        Ok(())
    } else {
        Err("The drive or its driver refused to start the test.".into())
    }
}

/// Cancel a running self-test.
pub fn abort_self_test(index: u32) -> Result<(), String> {
    let h = open_rw(index)?;
    let bus = drive_bus(&h);
    let ok = if bus == BUS_NVME {
        nvme_admin_no_data(&h, 0x14, 0xFFFF_FFFF, 0x0F)
    } else {
        ata_exec(&h, index as u8, AtaCmd::smart(0xD4, 127), bus == BUS_USB)
    };
    if ok {
        Ok(())
    } else {
        Err("The drive did not accept the cancel request.".into())
    }
}

// --- System helpers -------------------------------------------------------------

const TASK_NAME: &str = "Flash Health";

fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Create or remove the logon task that starts Flash Health elevated (no UAC
/// prompt) and minimised to the tray.
pub fn set_autostart(enable: bool, minimized: bool) -> Result<(), String> {
    let script = if enable {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        format!(
            "$ErrorActionPreference = 'Stop'\n\
             $u = \"$env:USERDOMAIN\\$env:USERNAME\"\n\
             $a = New-ScheduledTaskAction -Execute {}{}\n\
             $t = New-ScheduledTaskTrigger -AtLogOn -User $u\n\
             $t.Delay = 'PT15S'\n\
             $p = New-ScheduledTaskPrincipal -UserId $u -LogonType Interactive -RunLevel Highest\n\
             $s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)\n\
             Register-ScheduledTask -TaskName {} -Action $a -Trigger $t -Principal $p -Settings $s -Force | Out-Null\n\
             'OK'",
            ps_quote(&exe.to_string_lossy()),
            if minimized { " -Argument '/minimized'" } else { "" },
            ps_quote(TASK_NAME)
        )
    } else {
        format!(
            "Unregister-ScheduledTask -TaskName {} -Confirm:$false -ErrorAction SilentlyContinue\n'OK'",
            ps_quote(TASK_NAME)
        )
    };
    if run_powershell(&script, 20).contains("OK") {
        Ok(())
    } else {
        Err("Windows Task Scheduler did not accept the change.".into())
    }
}

/// Whether the logon task exists.
pub fn autostart_enabled() -> bool {
    let script = format!(
        "if (Get-ScheduledTask -TaskName {} -ErrorAction SilentlyContinue) {{ 'YES' }}",
        ps_quote(TASK_NAME)
    );
    run_powershell(&script, 10).contains("YES")
}

/// The user's Documents folder (follows OneDrive / moved folders).
pub fn documents_dir() -> std::path::PathBuf {
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: *mut c_void,
            lpSubKey: *const u16,
            lpValue: *const u16,
            dwFlags: u32,
            pdwType: *mut u32,
            pvData: *mut c_void,
            pcbData: *mut u32,
        ) -> i32;
    }
    let hkcu = 0x8000_0001u32 as i32 as isize as *mut c_void;
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\User Shell Folders");
    let val = wide("Personal");
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    // RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ (expanded automatically)
    let r = unsafe {
        RegGetValueW(
            hkcu,
            key.as_ptr(),
            val.as_ptr(),
            0x0000_0002 | 0x0000_0004,
            null_mut(),
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
        )
    };
    if r == 0 {
        let s = from_wide(&buf);
        if !s.is_empty() {
            return std::path::PathBuf::from(s);
        }
    }
    let home = std::env::var_os("USERPROFILE").unwrap_or_default();
    std::path::PathBuf::from(home).join("Documents")
}

/// Show a file selected in Explorer.
pub fn reveal_in_explorer(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer.exe")
        .arg(format!("/select,{}", path.display()))
        .spawn();
}

/// Attach to the parent console so command-line mode can print output from a
/// GUI-subsystem exe.
pub fn attach_parent_console() {
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(dwProcessId: u32) -> i32;
    }
    unsafe {
        AttachConsole(u32::MAX); // ATTACH_PARENT_PROCESS
    }
}

/// Local time offset from UTC in seconds (includes daylight saving).
pub fn local_offset_secs() -> i64 {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        dow: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        ms: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(t: *mut SystemTime);
        fn GetSystemTime(t: *mut SystemTime);
    }
    let mut l = SystemTime::default();
    let mut u = SystemTime::default();
    unsafe {
        GetLocalTime(&mut l);
        GetSystemTime(&mut u);
    }
    let mins = |t: &SystemTime| -> i64 {
        crate::history::days_from_civil(t.year as i64, t.month as u32, t.day as u32) * 1440
            + t.hour as i64 * 60
            + t.minute as i64
    };
    // Round to the nearest quarter hour to ignore the tiny gap between calls.
    let diff = mins(&l) - mins(&u);
    ((diff as f64 / 15.0).round() as i64) * 15 * 60
}

// --- Main window helpers (used by the tray) -------------------------------------

/// Top-level windows of this process titled "Flash Health" (visible or not).
pub fn app_windows() -> Vec<isize> {
    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(cb: unsafe extern "system" fn(*mut c_void, isize) -> i32, lparam: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
        fn GetWindowTextW(hwnd: *mut c_void, text: *mut u16, max: i32) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
    }
    struct Ctx {
        pid: u32,
        found: Vec<isize>,
    }
    unsafe extern "system" fn cb(hwnd: *mut c_void, lparam: isize) -> i32 {
        let ctx = &mut *(lparam as *mut Ctx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == ctx.pid {
            let mut buf = [0u16; 64];
            let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if n > 0 && String::from_utf16_lossy(&buf[..n as usize]) == "Flash Health" {
                ctx.found.push(hwnd as isize);
            }
        }
        1
    }
    let mut ctx = Ctx {
        pid: unsafe { GetCurrentProcessId() },
        found: Vec::new(),
    };
    unsafe {
        EnumWindows(cb, &mut ctx as *mut Ctx as isize);
    }
    ctx.found
}

/// Show (restore and focus) or hide the main window directly through Win32,
/// so it works even while the window is hidden and egui is idle.
pub fn show_app_window(visible: bool) {
    #[link(name = "user32")]
    extern "system" {
        fn ShowWindowAsync(hwnd: *mut c_void, cmd: i32) -> i32;
        fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
        fn IsIconic(hwnd: *mut c_void) -> i32;
    }
    for h in app_windows() {
        let hwnd = h as *mut c_void;
        unsafe {
            if visible {
                ShowWindowAsync(hwnd, 5); // SW_SHOW
                if IsIconic(hwnd) != 0 {
                    ShowWindowAsync(hwnd, 9); // SW_RESTORE
                }
                SetForegroundWindow(hwnd);
            } else {
                ShowWindowAsync(hwnd, 0); // SW_HIDE
            }
        }
    }
}
