//! Windows sensor reading: performance counters, NVML and PawnIO.
//!
//! The CPU temperature and power logic follows LibreHardwareMonitor
//! (IntelCpu.cs, Amd17Cpu.cs, PawnIo.cs; MPL-2.0,
//! https://github.com/LibreHardwareMonitor/LibreHardwareMonitor). The PawnIO
//! modules in assets/pawnio are the signed builds from PawnIO.Modules 0.1.6
//! (LGPL-2.1, https://github.com/namazso/PawnIO.Modules), shipped unchanged.

#![allow(clippy::upper_case_acronyms)]

use super::{CpuReading, Driver, GpuReading, Part, Snapshot};
use crate::settings::Settings;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::time::Instant;

type HANDLE = *mut c_void;

const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        sa: *mut c_void,
        disposition: u32,
        flags: u32,
        template: HANDLE,
    ) -> HANDLE;
    fn DeviceIoControl(
        h: HANDLE,
        code: u32,
        inb: *const c_void,
        insize: u32,
        outb: *mut c_void,
        outsize: u32,
        ret: *mut u32,
        ov: *mut c_void,
    ) -> i32;
    fn CloseHandle(h: HANDLE) -> i32;
    fn LoadLibraryExW(name: *const u16, file: HANDLE, flags: u32) -> HANDLE;
    fn GetProcAddress(module: HANDLE, name: *const u8) -> *const c_void;
    fn GlobalMemoryStatusEx(m: *mut MemoryStatusEx) -> i32;
    fn GetLogicalProcessorInformationEx(rel: u32, buf: *mut u8, len: *mut u32) -> i32;
    fn GetCurrentThread() -> HANDLE;
    fn SetThreadGroupAffinity(t: HANDLE, aff: *const GroupAffinity, prev: *mut GroupAffinity) -> i32;
    fn CreateMutexW(sa: *mut c_void, owner: i32, name: *const u16) -> HANDLE;
    fn WaitForSingleObject(h: HANDLE, ms: u32) -> u32;
    fn ReleaseMutex(h: HANDLE) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(
        hkey: HANDLE,
        sub: *const u16,
        value: *const u16,
        flags: u32,
        ty: *mut u32,
        data: *mut c_void,
        cb: *mut u32,
    ) -> i32;
}

#[link(name = "pdh")]
extern "system" {
    fn PdhOpenQueryW(src: *const u16, user: usize, q: *mut isize) -> u32;
    fn PdhAddEnglishCounterW(q: isize, path: *const u16, user: usize, c: *mut isize) -> u32;
    fn PdhCollectQueryData(q: isize) -> u32;
    fn PdhGetFormattedCounterValue(c: isize, fmt: u32, ty: *mut u32, v: *mut PdhValue) -> u32;
    fn PdhGetFormattedCounterArrayW(c: isize, fmt: u32, size: *mut u32, count: *mut u32, items: *mut u8) -> u32;
    fn PdhCloseQuery(q: isize) -> u32;
}

#[repr(C)]
#[derive(Default)]
struct MemoryStatusEx {
    len: u32,
    load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page: u64,
    avail_page: u64,
    total_virt: u64,
    avail_virt: u64,
    avail_ext: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct PdhValue {
    status: u32,
    pad: u32,
    value: f64,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn reg_string(sub: &str, value: &str) -> Option<String> {
    const HKLM: isize = 0x8000_0002u32 as i32 as isize;
    const RRF_RT_REG_SZ: u32 = 0x2;
    const RRF_SUBKEY_WOW6464KEY: u32 = 0x0001_0000;
    let sub = wide(sub);
    let value = wide(value);
    let mut buf = [0u16; 256];
    let mut cb = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKLM as HANDLE,
            sub.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            null_mut(),
            buf.as_mut_ptr() as *mut c_void,
            &mut cb,
        )
    };
    if r != 0 {
        return None;
    }
    let n = (cb as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.trim_end_matches('\0').trim().to_string())
}

/// Installed PawnIO version, from its uninstall entry.
pub fn pawnio_version() -> Option<String> {
    reg_string(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO", "DisplayVersion")
}

// ---------------------------------------------------------------------------
// Performance counters (CPU load and clock, network)
// ---------------------------------------------------------------------------

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
const PDH_MORE_DATA: u32 = 0x8000_07D2;

struct Pdh {
    query: isize,
    utility: isize,
    time: isize,
    freq: isize,
    perf: isize,
    rx: isize,
    tx: isize,
}

impl Pdh {
    fn open() -> Option<Pdh> {
        let mut q = 0isize;
        if unsafe { PdhOpenQueryW(null(), 0, &mut q) } != 0 {
            return None;
        }
        let add = |path: &str| -> isize {
            let w = wide(path);
            let mut c = 0isize;
            if unsafe { PdhAddEnglishCounterW(q, w.as_ptr(), 0, &mut c) } == 0 {
                c
            } else {
                0
            }
        };
        let p = Pdh {
            query: q,
            utility: add(r"\Processor Information(_Total)\% Processor Utility"),
            time: add(r"\Processor(_Total)\% Processor Time"),
            freq: add(r"\Processor Information(_Total)\Processor Frequency"),
            perf: add(r"\Processor Information(_Total)\% Processor Performance"),
            rx: add(r"\Network Interface(*)\Bytes Received/sec"),
            tx: add(r"\Network Interface(*)\Bytes Sent/sec"),
        };
        unsafe {
            PdhCollectQueryData(q);
        }
        Some(p)
    }

    fn collect(&self) {
        unsafe {
            PdhCollectQueryData(self.query);
        }
    }

    fn value(&self, c: isize) -> Option<f64> {
        if c == 0 {
            return None;
        }
        let mut v = PdhValue::default();
        let r = unsafe { PdhGetFormattedCounterValue(c, PDH_FMT_DOUBLE | PDH_FMT_NOCAP100, null_mut(), &mut v) };
        (r == 0 && v.status == 0 && v.value.is_finite()).then_some(v.value)
    }

    /// Sum of a wildcard counter over real network adapters.
    fn sum(&self, c: isize) -> Option<f64> {
        if c == 0 {
            return None;
        }
        let mut size = 0u32;
        let mut count = 0u32;
        let r = unsafe { PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, null_mut()) };
        if r != PDH_MORE_DATA || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize + 64];
        let r = unsafe { PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, buf.as_mut_ptr()) };
        if r != 0 {
            return None;
        }
        let mut total = 0.0;
        for i in 0..count as usize {
            // PDH_FMT_COUNTERVALUE_ITEM_W: name pointer, then the value.
            let base = i * 24;
            if base + 24 > buf.len() {
                break;
            }
            let name_ptr = usize::from_ne_bytes(buf[base..base + 8].try_into().unwrap()) as *const u16;
            let status = u32::from_ne_bytes(buf[base + 8..base + 12].try_into().unwrap());
            let value = f64::from_ne_bytes(buf[base + 16..base + 24].try_into().unwrap());
            let name = unsafe { read_wide(name_ptr) }.to_ascii_lowercase();
            let skip = ["loopback", "isatap", "teredo", "6to4", "pseudo", "vethernet", "wan miniport"];
            if status == 0 && value.is_finite() && !skip.iter().any(|s| name.contains(s)) {
                total += value;
            }
        }
        Some(total)
    }
}

impl Drop for Pdh {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

unsafe fn read_wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 && n < 512 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

// ---------------------------------------------------------------------------
// CPUID and core layout
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct CpuId {
    vendor: String,
    brand: String,
    family: u32,
    model: u32,
    /// Package thermal management (CPUID 6, EAX bit 6).
    package_thermal: bool,
}

#[allow(unused_unsafe)]
fn cpuid() -> CpuId {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use std::arch::x86_64::__cpuid;
        let l0 = __cpuid(0);
        let mut vendor = Vec::new();
        for r in [l0.ebx, l0.edx, l0.ecx] {
            vendor.extend_from_slice(&r.to_le_bytes());
        }
        let l1 = __cpuid(1);
        let base_family = (l1.eax >> 8) & 0xF;
        let base_model = (l1.eax >> 4) & 0xF;
        let ext_family = (l1.eax >> 20) & 0xFF;
        let ext_model = (l1.eax >> 16) & 0xF;
        let family = if base_family == 0xF { base_family + ext_family } else { base_family };
        let model = if base_family == 0x6 || base_family == 0xF {
            (ext_model << 4) | base_model
        } else {
            base_model
        };
        let mut brand = Vec::new();
        if __cpuid(0x8000_0000).eax >= 0x8000_0004 {
            for leaf in 0x8000_0002u32..=0x8000_0004 {
                let r = __cpuid(leaf);
                for v in [r.eax, r.ebx, r.ecx, r.edx] {
                    brand.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
        let package_thermal = l0.eax >= 6 && (__cpuid(6).eax & (1 << 6)) != 0;
        CpuId {
            vendor: String::from_utf8_lossy(&vendor).to_string(),
            brand: String::from_utf8_lossy(&brand)
                .trim_matches(char::from(0))
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            family,
            model,
            package_thermal,
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        CpuId::default()
    }
}

/// One physical core: where to run to read its MSRs, and whether it is an
/// efficiency core on a hybrid CPU.
#[derive(Clone, Copy, Debug)]
struct Core {
    affinity: GroupAffinity,
    efficiency: u8,
}

fn cores() -> Vec<Core> {
    const RELATION_PROCESSOR_CORE: u32 = 0;
    let mut len = 0u32;
    unsafe {
        GetLogicalProcessorInformationEx(RELATION_PROCESSOR_CORE, null_mut(), &mut len);
    }
    if len == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; len as usize];
    if unsafe { GetLogicalProcessorInformationEx(RELATION_PROCESSOR_CORE, buf.as_mut_ptr(), &mut len) } == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 48 <= len as usize {
        let size = u32::from_ne_bytes(buf[off + 4..off + 8].try_into().unwrap()) as usize;
        if size == 0 {
            break;
        }
        let efficiency = buf[off + 9];
        let mask = u64::from_ne_bytes(buf[off + 32..off + 40].try_into().unwrap());
        let group = u16::from_ne_bytes(buf[off + 40..off + 42].try_into().unwrap());
        if mask != 0 {
            // Run on the core's first logical processor.
            let first = mask & mask.wrapping_neg();
            out.push(Core {
                affinity: GroupAffinity { mask: first as usize, group, reserved: [0; 3] },
                efficiency,
            });
        }
        off += size;
    }
    out
}

/// Runs `f` on the given core, then puts the thread back.
fn on_core<T>(core: &Core, f: impl FnOnce() -> T) -> T {
    let mut prev = GroupAffinity::default();
    let ok = unsafe { SetThreadGroupAffinity(GetCurrentThread(), &core.affinity, &mut prev) } != 0;
    let r = f();
    if ok {
        unsafe {
            SetThreadGroupAffinity(GetCurrentThread(), &prev, null_mut());
        }
    }
    r
}

// ---------------------------------------------------------------------------
// PawnIO
// ---------------------------------------------------------------------------

const PAWNIO_DEVICE_TYPE: u32 = 41394 << 16;
const IOCTL_PIO_LOAD_BINARY: u32 = PAWNIO_DEVICE_TYPE | (0x821 << 2);
const IOCTL_PIO_EXECUTE_FN: u32 = PAWNIO_DEVICE_TYPE | (0x841 << 2);

static INTEL_MSR_BIN: &[u8] = include_bytes!("../../assets/pawnio/IntelMSR.bin");
static AMD_FAMILY17_BIN: &[u8] = include_bytes!("../../assets/pawnio/AMDFamily17.bin");

struct PawnIo {
    handle: HANDLE,
}

unsafe impl Send for PawnIo {}

impl PawnIo {
    /// Open the driver and load a module into this handle.
    fn load(module: &[u8]) -> Option<PawnIo> {
        const GENERIC_READ: u32 = 0x8000_0000;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const SHARE_RW: u32 = 0x3;
        const OPEN_EXISTING: u32 = 3;
        const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
        let path = wide(r"\\?\GLOBALROOT\Device\PawnIO");
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                SHARE_RW,
                null_mut(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut ret = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h,
                IOCTL_PIO_LOAD_BINARY,
                module.as_ptr() as *const c_void,
                module.len() as u32,
                null_mut(),
                0,
                &mut ret,
                null_mut(),
            )
        };
        if ok == 0 {
            unsafe {
                CloseHandle(h);
            }
            return None;
        }
        Some(PawnIo { handle: h })
    }

    /// Call a module function: 32-byte name, then 64-bit arguments.
    fn execute(&self, name: &str, input: &[i64], out_len: usize) -> Option<Vec<i64>> {
        let mut inb = vec![0u8; 32 + input.len() * 8];
        let n = name.len().min(31);
        inb[..n].copy_from_slice(&name.as_bytes()[..n]);
        for (i, v) in input.iter().enumerate() {
            inb[32 + i * 8..40 + i * 8].copy_from_slice(&v.to_le_bytes());
        }
        let mut out = vec![0i64; out_len.max(1)];
        let mut ret = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_PIO_EXECUTE_FN,
                inb.as_ptr() as *const c_void,
                inb.len() as u32,
                out.as_mut_ptr() as *mut c_void,
                (out.len() * 8) as u32,
                &mut ret,
                null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        out.truncate(ret as usize / 8);
        Some(out)
    }

    fn read_msr(&self, index: u32) -> Option<u64> {
        self.execute("ioctl_read_msr", &[index as i64], 1)
            .and_then(|v| v.first().copied())
            .map(|v| v as u64)
    }

    fn read_smn(&self, offset: u32) -> Option<u32> {
        self.execute("ioctl_read_smn", &[offset as i64], 1)
            .and_then(|v| v.first().copied())
            .map(|v| v as u32)
    }
}

impl Drop for PawnIo {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

/// The PCI bus mutex shared by hardware monitors (LibreHardwareMonitor,
/// HWiNFO and others), held while reading AMD SMN registers.
struct PciMutex(HANDLE);

unsafe impl Send for PciMutex {}

impl PciMutex {
    fn open() -> PciMutex {
        let name = wide(r"Global\Access_PCI");
        PciMutex(unsafe { CreateMutexW(null_mut(), 0, name.as_ptr()) })
    }

    fn with<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        const WAIT_OBJECT_0: u32 = 0;
        const WAIT_ABANDONED: u32 = 0x80;
        if self.0.is_null() {
            return Some(f());
        }
        let w = unsafe { WaitForSingleObject(self.0, 10) };
        if w != WAIT_OBJECT_0 && w != WAIT_ABANDONED {
            return None;
        }
        let r = f();
        unsafe {
            ReleaseMutex(self.0);
        }
        Some(r)
    }
}

impl Drop for PciMutex {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// CPU temperature readers
// ---------------------------------------------------------------------------

/// Running energy counter -> watts.
#[derive(Default)]
struct Energy {
    last: Option<(u32, Instant)>,
}

impl Energy {
    fn watts(&mut self, raw: u32, unit_j: f64) -> Option<f32> {
        let now = Instant::now();
        let w = self.last.and_then(|(prev, t)| {
            let dt = now.duration_since(t).as_secs_f64();
            (dt > 0.05).then(|| (raw.wrapping_sub(prev) as f64 * unit_j / dt) as f32)
        });
        self.last = Some((raw, now));
        w.filter(|w| w.is_finite() && *w >= 0.0 && *w < 2000.0)
    }
}

struct Intel {
    io: PawnIo,
    cores: Vec<Core>,
    tjmax: Vec<f32>,
    package: bool,
    energy_unit: Option<f64>,
    energy: Energy,
    hybrid: bool,
}

impl Intel {
    const IA32_THERM_STATUS: u32 = 0x19C;
    const IA32_TEMPERATURE_TARGET: u32 = 0x1A2;
    const IA32_PACKAGE_THERM_STATUS: u32 = 0x1B1;
    const IA32_PERF_STATUS: u32 = 0x198;
    const MSR_RAPL_POWER_UNIT: u32 = 0x606;
    const MSR_PKG_ENERGY_STATUS: u32 = 0x611;

    fn open(id: &CpuId) -> Option<Intel> {
        let io = PawnIo::load(INTEL_MSR_BIN)?;
        let cores = cores();
        let tjmax = cores
            .iter()
            .map(|c| {
                on_core(c, || io.read_msr(Self::IA32_TEMPERATURE_TARGET))
                    .map(|v| ((v >> 16) & 0xFF) as f32)
                    .filter(|t| *t > 0.0)
                    .unwrap_or(100.0)
            })
            .collect();
        // RAPL exists from Sandy Bridge (model 0x2A) on.
        let energy_unit = (id.model >= 0x2A)
            .then(|| io.read_msr(Self::MSR_RAPL_POWER_UNIT))
            .flatten()
            .map(|v| 1.0 / (1u64 << ((v >> 8) & 0x1F)) as f64);
        let hybrid = cores.iter().any(|c| c.efficiency != cores[0].efficiency);
        Some(Intel {
            io,
            cores,
            tjmax,
            package: id.package_thermal,
            energy_unit,
            energy: Energy::default(),
            hybrid,
        })
    }

    fn read(&mut self, out: &mut CpuReading) {
        let mut parts = Vec::new();
        let max_eff = self.cores.iter().map(|c| c.efficiency).max().unwrap_or(0);
        let (mut p_n, mut e_n) = (0, 0);
        for (i, c) in self.cores.iter().enumerate() {
            let label = if self.hybrid {
                if c.efficiency == max_eff {
                    p_n += 1;
                    format!("P-core {}", p_n)
                } else {
                    e_n += 1;
                    format!("E-core {}", e_n)
                }
            } else {
                format!("Core {}", i + 1)
            };
            let v = on_core(c, || self.io.read_msr(Self::IA32_THERM_STATUS));
            if let Some(v) = v {
                if v & 0x8000_0000 != 0 {
                    let delta = ((v >> 16) & 0x7F) as f32;
                    parts.push(Part { label, temp: self.tjmax[i] - delta });
                }
            }
        }
        let package = if self.package {
            self.cores.first().and_then(|c| {
                on_core(c, || self.io.read_msr(Self::IA32_PACKAGE_THERM_STATUS))
                    .filter(|v| v & 0x8000_0000 != 0)
                    .map(|v| self.tjmax[0] - ((v >> 16) & 0x7F) as f32)
            })
        } else {
            None
        };
        out.temp = package.or_else(|| parts.iter().map(|p| p.temp).reduce(f32::max));
        out.parts = parts;
        out.parts_title = "CORE TEMPERATURES";
        if let Some(unit) = self.energy_unit {
            if let Some(raw) = self.io.read_msr(Self::MSR_PKG_ENERGY_STATUS) {
                out.power_w = self.energy.watts(raw as u32, unit);
            }
        }
        out.voltage = self
            .io
            .read_msr(Self::IA32_PERF_STATUS)
            .map(|v| ((v >> 32) & 0xFFFF) as f32 / 8192.0)
            .filter(|v| *v > 0.2 && *v < 2.5);
    }
}

struct Amd {
    io: PawnIo,
    pci: PciMutex,
    model: u32,
    tdie_offset: f32,
    energy_unit: Option<f64>,
    energy: Energy,
}

impl Amd {
    const THM_TCON_CUR_TMP: u32 = 0x0005_9800;
    const CCD1_TEMP_M70H: u32 = 0x0005_9954;
    const CCD1_TEMP_M61H: u32 = 0x0005_9B08;
    const TEMP_OFFSET_FLAG: u32 = 0x8_0000;
    const MSR_PWR_UNIT: u32 = 0xC001_0299;
    const MSR_PKG_ENERGY_STAT: u32 = 0xC001_029B;

    fn open(id: &CpuId) -> Option<Amd> {
        let io = PawnIo::load(AMD_FAMILY17_BIN)?;
        let energy_unit = io
            .read_msr(Self::MSR_PWR_UNIT)
            .map(|v| 0.5f64.powi(((v >> 8) & 0x1F) as i32));
        // Tctl offsets, from the Linux k10temp driver.
        let b = &id.brand;
        let tdie_offset = if b.contains("1600X") || b.contains("1700X") || b.contains("1800X") {
            -20.0
        } else if b.contains("Threadripper 19") || b.contains("Threadripper 29") {
            -27.0
        } else if b.contains("2700X") {
            -10.0
        } else {
            0.0
        };
        Some(Amd {
            io,
            pci: PciMutex::open(),
            model: id.model,
            tdie_offset,
            energy_unit,
            energy: Energy::default(),
        })
    }

    fn read(&mut self, out: &mut CpuReading) {
        let per_ccd = matches!(self.model, 0x31 | 0x71 | 0x21 | 0x61 | 0x44);
        let ccd_base = if matches!(self.model, 0x61 | 0x44) {
            Self::CCD1_TEMP_M61H
        } else {
            Self::CCD1_TEMP_M70H
        };
        let io = &self.io;
        let read = self.pci.with(|| {
            let tctl = io.read_smn(Self::THM_TCON_CUR_TMP);
            let mut ccds = Vec::new();
            if per_ccd {
                for i in 0..8u32 {
                    if let Some(raw) = io.read_smn(ccd_base + i * 4) {
                        let raw = raw & 0xFFF;
                        let t = (raw as f32 * 125.0 - 305_000.0) * 0.001;
                        if raw > 0 && t > 0.0 && t < 125.0 {
                            ccds.push(Part { label: format!("CCD {}", i + 1), temp: t });
                        }
                    }
                }
            }
            (tctl, ccds)
        });
        if let Some((tctl, ccds)) = read {
            out.temp = tctl.map(|raw| {
                let mut t = (raw >> 21) as f32 * 0.125;
                if raw & Self::TEMP_OFFSET_FLAG != 0 {
                    t -= 49.0;
                }
                t + self.tdie_offset
            });
            out.parts = ccds;
        }
        out.parts_title = "CHIPLET (CCD) TEMPERATURES";
        if let Some(unit) = self.energy_unit {
            if let Some(raw) = self.io.read_msr(Self::MSR_PKG_ENERGY_STAT) {
                out.power_w = self.energy.watts(raw as u32, unit);
            }
        }
    }
}

enum CpuTemps {
    Intel(Box<Intel>),
    Amd(Box<Amd>),
    None(String),
}

fn open_cpu_temps(id: &CpuId) -> (CpuTemps, Driver) {
    let Some(version) = pawnio_version() else {
        return (
            CpuTemps::None("Install the sensor driver (PawnIO) in Settings to see CPU temperatures.".into()),
            Driver::Missing,
        );
    };
    let intel = id.vendor == "GenuineIntel" && id.family == 6;
    let amd = id.vendor == "AuthenticAMD" && matches!(id.family, 0x17 | 0x19 | 0x1A);
    if intel {
        if let Some(i) = Intel::open(id) {
            return (CpuTemps::Intel(Box::new(i)), Driver::Installed(version));
        }
    } else if amd {
        if let Some(a) = Amd::open(id) {
            return (CpuTemps::Amd(Box::new(a)), Driver::Installed(version));
        }
    } else {
        return (
            CpuTemps::None("Temperatures aren't supported for this processor yet.".into()),
            Driver::Unsupported(version),
        );
    }
    (
        CpuTemps::None("The sensor driver is installed but didn't respond. Restart the PC, then open Flash Health again.".into()),
        Driver::Installed(version),
    )
}

// ---------------------------------------------------------------------------
// NVIDIA (NVML)
// ---------------------------------------------------------------------------

type NvDev = *mut c_void;

struct Nvml {
    devices: Vec<NvDev>,
    get_name: unsafe extern "C" fn(NvDev, *mut u8, u32) -> i32,
    get_temp: unsafe extern "C" fn(NvDev, u32, *mut u32) -> i32,
    get_util: unsafe extern "C" fn(NvDev, *mut [u32; 2]) -> i32,
    get_enc: Option<unsafe extern "C" fn(NvDev, *mut u32, *mut u32) -> i32>,
    get_dec: Option<unsafe extern "C" fn(NvDev, *mut u32, *mut u32) -> i32>,
    get_clock: unsafe extern "C" fn(NvDev, u32, *mut u32) -> i32,
    get_power: Option<unsafe extern "C" fn(NvDev, *mut u32) -> i32>,
    get_limit: Option<unsafe extern "C" fn(NvDev, *mut u32) -> i32>,
    get_fan: Option<unsafe extern "C" fn(NvDev, *mut u32) -> i32>,
    get_mem: Option<unsafe extern "C" fn(NvDev, *mut [u64; 3]) -> i32>,
}

unsafe impl Send for Nvml {}

impl Nvml {
    fn open() -> Result<Nvml, String> {
        const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0800;
        let mut lib = unsafe { LoadLibraryExW(wide("nvml.dll").as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if lib.is_null() {
            let pf = std::env::var("ProgramW6432")
                .or_else(|_| std::env::var("ProgramFiles"))
                .unwrap_or_else(|_| r"C:\Program Files".into());
            let path = format!(r"{}\NVIDIA Corporation\NVSMI\nvml.dll", pf);
            lib = unsafe { LoadLibraryExW(wide(&path).as_ptr(), null_mut(), 0x0000_0008) };
        }
        if lib.is_null() {
            return Err("No NVIDIA graphics card found. Graphics card readings currently need an NVIDIA card.".into());
        }
        unsafe fn sym<T: Copy>(lib: HANDLE, name: &str) -> Option<T> {
            let c = format!("{}\0", name);
            let p = GetProcAddress(lib, c.as_ptr());
            if p.is_null() {
                None
            } else {
                Some(std::mem::transmute_copy::<*const c_void, T>(&p))
            }
        }
        unsafe {
            let init: unsafe extern "C" fn() -> i32 =
                sym(lib, "nvmlInit_v2").ok_or("The NVIDIA driver is too old for sensor readings.")?;
            if init() != 0 {
                return Err("The NVIDIA driver didn't respond.".into());
            }
            let count_fn: unsafe extern "C" fn(*mut u32) -> i32 =
                sym(lib, "nvmlDeviceGetCount_v2").ok_or("The NVIDIA driver is too old.")?;
            let by_index: unsafe extern "C" fn(u32, *mut NvDev) -> i32 =
                sym(lib, "nvmlDeviceGetHandleByIndex_v2").ok_or("The NVIDIA driver is too old.")?;
            let mut count = 0u32;
            count_fn(&mut count);
            let mut devices = Vec::new();
            for i in 0..count {
                let mut d: NvDev = null_mut();
                if by_index(i, &mut d) == 0 && !d.is_null() {
                    devices.push(d);
                }
            }
            if devices.is_empty() {
                return Err("No NVIDIA graphics card found.".into());
            }
            Ok(Nvml {
                devices,
                get_name: sym(lib, "nvmlDeviceGetName").ok_or("The NVIDIA driver is too old.")?,
                get_temp: sym(lib, "nvmlDeviceGetTemperature").ok_or("The NVIDIA driver is too old.")?,
                get_util: sym(lib, "nvmlDeviceGetUtilizationRates").ok_or("The NVIDIA driver is too old.")?,
                get_enc: sym(lib, "nvmlDeviceGetEncoderUtilization"),
                get_dec: sym(lib, "nvmlDeviceGetDecoderUtilization"),
                get_clock: sym(lib, "nvmlDeviceGetClockInfo").ok_or("The NVIDIA driver is too old.")?,
                get_power: sym(lib, "nvmlDeviceGetPowerUsage"),
                get_limit: sym(lib, "nvmlDeviceGetEnforcedPowerLimit"),
                get_fan: sym(lib, "nvmlDeviceGetFanSpeed"),
                get_mem: sym(lib, "nvmlDeviceGetMemoryInfo"),
            })
        }
    }

    /// The first card (the one most PCs have).
    fn read(&self) -> GpuReading {
        let d = self.devices[0];
        let mut g = GpuReading::default();
        unsafe {
            let mut name = [0u8; 96];
            if (self.get_name)(d, name.as_mut_ptr(), name.len() as u32) == 0 {
                let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
                g.name = String::from_utf8_lossy(&name[..end]).to_string();
                if !g.name.starts_with("NVIDIA") {
                    g.name = format!("NVIDIA {}", g.name);
                }
            }
            let mut v = 0u32;
            if (self.get_temp)(d, 0, &mut v) == 0 {
                g.temp = Some(v as f32);
            }
            let mut u = [0u32; 2];
            if (self.get_util)(d, &mut u) == 0 {
                g.load = Some(u[0] as f32);
                g.mem_load = Some(u[1] as f32);
            }
            let mut video = None;
            for f in [self.get_enc, self.get_dec].into_iter().flatten() {
                let (mut a, mut b) = (0u32, 0u32);
                if f(d, &mut a, &mut b) == 0 {
                    video = Some(video.unwrap_or(0.0f32).max(a as f32));
                }
            }
            g.video_load = video;
            if (self.get_clock)(d, 0, &mut v) == 0 {
                g.clock_mhz = Some(v as f32);
            }
            if (self.get_clock)(d, 2, &mut v) == 0 {
                g.mem_clock_mhz = Some(v as f32);
            }
            if let Some(f) = self.get_power {
                if f(d, &mut v) == 0 {
                    g.power_w = Some(v as f32 / 1000.0);
                }
            }
            if let Some(f) = self.get_limit {
                if f(d, &mut v) == 0 && v > 0 {
                    g.power_limit_w = Some(v as f32 / 1000.0);
                }
            }
            if let Some(f) = self.get_fan {
                if f(d, &mut v) == 0 {
                    g.fan_pct = Some(v as f32);
                }
            }
            if let Some(f) = self.get_mem {
                let mut m = [0u64; 3];
                if f(d, &mut m) == 0 && m[0] > 0 {
                    g.vram_total = Some(m[0]);
                    g.vram_used = Some(m[2]);
                }
            }
        }
        g
    }
}

// ---------------------------------------------------------------------------
// The reader
// ---------------------------------------------------------------------------

pub struct Reader {
    id: CpuId,
    pdh: Option<Pdh>,
    cpu: Option<CpuTemps>,
    driver: Driver,
    nvml: Option<Result<Nvml, String>>,
    last_driver_check: Instant,
}

unsafe impl Send for Reader {}

impl Reader {
    pub fn open() -> Reader {
        Reader {
            id: cpuid(),
            pdh: Pdh::open(),
            cpu: None,
            driver: Driver::Unknown,
            nvml: None,
            last_driver_check: Instant::now(),
        }
    }

    pub fn driver(&self) -> Driver {
        self.driver.clone()
    }

    pub fn read(&mut self, s: &Settings) -> Snapshot {
        let mut snap = Snapshot { unix: crate::history::now_unix(), ..Default::default() };
        if let Some(p) = &self.pdh {
            p.collect();
        }

        if s.sensor_cpu {
            // Open the temperature reader once; look again for the driver
            // every 30 s while it is missing.
            let missing = matches!(self.driver, Driver::Missing);
            if self.cpu.is_none() || (missing && self.last_driver_check.elapsed().as_secs() >= 30) {
                let (t, d) = open_cpu_temps(&self.id);
                self.cpu = Some(t);
                self.driver = d;
                self.last_driver_check = Instant::now();
            }
            let mut c = CpuReading {
                name: if self.id.brand.is_empty() { "Processor".into() } else { self.id.brand.clone() },
                parts_title: "CORE TEMPERATURES",
                ..Default::default()
            };
            match self.cpu.as_mut() {
                Some(CpuTemps::Intel(i)) => i.read(&mut c),
                Some(CpuTemps::Amd(a)) => a.read(&mut c),
                Some(CpuTemps::None(note)) => c.note = Some(note.clone()),
                None => {}
            }
            if let Some(p) = &self.pdh {
                c.load = p.value(p.utility).or_else(|| p.value(p.time)).map(|v| v.clamp(0.0, 100.0) as f32);
                if let (Some(f), Some(perf)) = (p.value(p.freq), p.value(p.perf)) {
                    c.clock_mhz = Some((f * perf / 100.0) as f32).filter(|v| *v > 100.0);
                } else {
                    c.clock_mhz = p.value(p.freq).map(|f| f as f32);
                }
            }
            snap.cpu = Some(c);
        } else {
            self.cpu = None;
        }

        if s.sensor_gpu {
            let nv = self.nvml.get_or_insert_with(Nvml::open);
            match nv {
                Ok(n) => snap.gpu = Some(n.read()),
                Err(e) => snap.gpu_note = Some(e.clone()),
            }
        }

        let mut m = MemoryStatusEx { len: std::mem::size_of::<MemoryStatusEx>() as u32, ..Default::default() };
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
            snap.mem_total = Some(m.total_phys);
            snap.mem_used = Some(m.total_phys.saturating_sub(m.avail_phys));
        }
        if let Some(p) = &self.pdh {
            snap.net_down = p.sum(p.rx);
            snap.net_up = p.sum(p.tx);
        }
        snap
    }
}

// ---------------------------------------------------------------------------
// Installing the driver
// ---------------------------------------------------------------------------

static PAWNIO_SETUP: &[u8] = include_bytes!("../../assets/pawnio/PawnIO_setup.exe");

/// Run the official PawnIO installer silently and wait for it.
pub fn install_driver() -> Result<(), String> {
    let path = std::env::temp_dir().join("FlashHealth-PawnIO_setup.exe");
    std::fs::write(&path, PAWNIO_SETUP).map_err(|e| format!("Couldn't unpack the sensor driver: {}", e))?;
    let mut cmd = std::process::Command::new(&path);
    cmd.args(["-install", "-silent"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let status = cmd
        .status()
        .map_err(|e| format!("Couldn't start the sensor driver installer: {}", e))?;
    let _ = std::fs::remove_file(&path);
    if pawnio_version().is_some() {
        Ok(())
    } else if status.success() {
        Err("The sensor driver installer finished, but the driver isn't showing as installed yet. Restart the PC and try again.".into())
    } else {
        Err(format!("The sensor driver installer stopped with code {}", status.code().unwrap_or(-1)))
    }
}
