//! Đọc cảm biến trực tiếp, không cần LibreHardwareMonitor:
//!  - CPU AMD Zen (17h/19h/1Ah): nhiệt Tctl (SMN) + công suất Package (RAPL MSR) qua PawnIO + module AMDFamily17.
//!  - CPU Intel: nhiệt Package (IA32_PACKAGE_THERM_STATUS) + công suất (RAPL) qua PawnIO + module IntelMSR.
//!    (Module PawnIO: namazso/PawnIO.Modules, LGPL-2.1.)
//!  - GPU AMD: ADL (atiadlxx.dll của driver đang chạy). GPU NVIDIA: NVML (nvml.dll).
//!  - Tải CPU (GetSystemTimes), RAM (GlobalMemoryStatusEx).
//! Hằng số và công thức theo mã nguồn LibreHardwareMonitor.

use std::ffi::{c_void, CStr};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::core::{s, w, PCSTR};
use windows::Win32::Foundation::{FILETIME, HANDLE, HMODULE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{CreateMutexW, GetSystemTimes, ReleaseMutex, WaitForSingleObject};

/// Các chỉ số có thể hiển thị (chỉ số mảng = id).
pub const METRIC_COUNT: usize = 8;
pub const M_CPU_TEMP: usize = 0;
pub const M_CPU_POWER: usize = 1;
pub const M_GPU_TEMP: usize = 2;
pub const M_GPU_POWER: usize = 3;
pub const M_CPU_LOAD: usize = 4;
pub const M_GPU_LOAD: usize = 5;
pub const M_RAM: usize = 6;
pub const M_FPS: usize = 7;

/// Thứ tự hiện trên widget và trong menu: nhóm CPU, nhóm GPU, rồi RAM và FPS.
/// Tách khỏi id vì id được lưu trong settings.ini, đổi id sẽ làm hỏng cài đặt cũ.
pub const DISPLAY_ORDER: [usize; METRIC_COUNT] =
    [M_CPU_TEMP, M_CPU_POWER, M_CPU_LOAD, M_GPU_TEMP, M_GPU_POWER, M_GPU_LOAD, M_RAM, M_FPS];

/// Xếp các vòng theo DISPLAY_ORDER và bỏ id trùng.
pub fn sort_rings(rings: &mut Vec<usize>) {
    rings.sort_by_key(|id| DISPLAY_ORDER.iter().position(|d| d == id));
    rings.dedup();
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Temp,
    Power,
    Load,
    Ram,
    Fps,
}

pub struct MetricInfo {
    pub kind: Kind,
    pub caption: &'static str,
    pub name: &'static str,
    pub max: f32,
}

pub const METRICS: [MetricInfo; METRIC_COUNT] = [
    MetricInfo { kind: Kind::Temp, caption: "CPU", name: "Nhiệt độ CPU", max: 100.0 },
    MetricInfo { kind: Kind::Power, caption: "CPU", name: "Công suất CPU", max: 125.0 },
    MetricInfo { kind: Kind::Temp, caption: "GPU", name: "Nhiệt độ GPU", max: 100.0 },
    MetricInfo { kind: Kind::Power, caption: "GPU", name: "Công suất GPU", max: 200.0 },
    MetricInfo { kind: Kind::Load, caption: "CPU", name: "Tải CPU", max: 100.0 },
    MetricInfo { kind: Kind::Load, caption: "GPU", name: "Tải GPU", max: 100.0 },
    MetricInfo { kind: Kind::Ram, caption: "RAM", name: "RAM đang dùng", max: 100.0 },
    MetricInfo { kind: Kind::Fps, caption: "FPS", name: "FPS game đang chơi", max: 144.0 },
];

pub type Reading = [Option<f32>; METRIC_COUNT];

pub struct Sensors {
    cpu: Option<CpuSensor>,
    cpu_error: Option<String>,
    /// Dự phòng khi không đọc trực tiếp được: nhiệt ACPI và công suất RAPL do Windows cung cấp
    thermal: Option<crate::pdh::Counter>,
    energy: Option<crate::pdh::Counter>,
    cpu_src: (&'static str, &'static str),
    adl: Option<Adl>,
    nv: Option<Nvml>,
    dx: crate::dxgpu::DxGpus,
    /// Lần gần nhất lấy tải GPU của Windows cho card AMD
    dx_sampled: Option<Instant>,
    gpus: Vec<GpuRef>,
    pub gpu_index: usize,
    last_times: Option<(u64, u64)>,
    fps: Option<crate::fps::Fps>,
    own_hwnd: windows::Win32::Foundation::HWND,
}

#[derive(Clone, Copy)]
enum GpuRef {
    Amd(usize),
    Nv(usize),
    /// GPU đọc qua API chung của Windows (Intel, hoặc card không có ADL/NVML)
    Dx(usize),
}

impl Sensors {
    pub fn new() -> Self {
        // Mở DXGI trước để biết thư mục driver AMD đang chạy
        let dx = crate::dxgpu::DxGpus::open();
        let adl = Adl::open(&dx.amd_driver_dirs());
        let nv = Nvml::open();
        // Card rời trước, GPU tích hợp sau
        let mut gpus: Vec<(bool, GpuRef)> = Vec::new();
        if let Some(n) = &nv {
            for i in 0..n.devices.len() {
                gpus.push((false, GpuRef::Nv(i)));
            }
        }
        if let Some(a) = &adl {
            for (i, g) in a.gpus.iter().enumerate() {
                // Tên ADL của iGPU không phải lúc nào cũng nhận ra được, nên hỏi thêm DXGI theo vị trí PCI
                let small = dx.gpus.iter().any(|d| d.pci == Some(g.pci) && d.integrated);
                gpus.push((small || is_integrated(&g.name), GpuRef::Amd(i)));
            }
        }
        use crate::dxgpu::{VENDOR_AMD, VENDOR_INTEL, VENDOR_NVIDIA};
        let force = std::env::var_os("TW_FORCE_DXGI").is_some(); // để thử đường đọc chung trên mọi card
        let has_adl = adl.as_ref().is_some_and(|a| !a.gpus.is_empty());
        let has_nv = nv.as_ref().is_some_and(|n| !n.devices.is_empty());
        for (i, g) in dx.gpus.iter().enumerate() {
            let take = force
                || g.vendor == VENDOR_INTEL
                || (g.vendor == VENDOR_AMD && !has_adl)
                || (g.vendor == VENDOR_NVIDIA && !has_nv);
            if take {
                gpus.push((g.integrated, GpuRef::Dx(i)));
            }
        }
        gpus.sort_by_key(|g| g.0);
        let (cpu, cpu_error) = match CpuSensor::open() {
            Ok(c) => (Some(c), None),
            Err(e) => (None, Some(e)),
        };
        Self {
            cpu,
            cpu_error,
            thermal: crate::pdh::Counter::open("\\Thermal Zone Information(*)\\High Precision Temperature"),
            energy: crate::pdh::Counter::open("\\Energy Meter(*)\\Power"),
            cpu_src: ("", ""),
            adl,
            nv,
            dx,
            dx_sampled: None,
            gpus: gpus.into_iter().map(|g| g.1).collect(),
            gpu_index: 0,
            last_times: None,
            fps: None,
            own_hwnd: Default::default(),
        }
    }

    /// Chỉ đọc FPS (gọi thường xuyên hơn các cảm biến khác để số FPS gần như tức thì)
    pub fn read_fps(&mut self) -> Option<f32> {
        let own = self.own_hwnd;
        self.fps.as_mut()?.read(own)
    }

    pub fn fps_on(&self) -> bool {
        self.fps.is_some()
    }

    /// Bật/tắt bộ đếm FPS (chỉ chạy khi vòng FPS đang hiện)
    pub fn set_fps(&mut self, on: bool, own: windows::Win32::Foundation::HWND) {
        self.own_hwnd = own;
        if !on {
            self.fps = None;
        } else if self.fps.is_none() {
            self.fps = crate::fps::Fps::start();
        }
    }

    /// Một dòng mô tả nguồn đọc cảm biến CPU (hiện trong menu để dễ tìm lỗi)
    pub fn cpu_status(&self) -> String {
        let direct = match (&self.cpu, &self.cpu_error) {
            (Some(c), _) if c.last_hr.get() < 0 => format!("PawnIO đọc lỗi 0x{:08X}", c.last_hr.get() as u32),
            (Some(_), _) => "đọc trực tiếp qua PawnIO".to_string(),
            (None, Some(e)) => e.clone(),
            (None, None) => "không rõ".to_string(),
        };
        let mut s = format!("Cảm biến CPU: {direct}");
        if self.cpu_src.0 == "ACPI" {
            s += " · nhiệt lấy từ ACPI của Windows";
        }
        if self.cpu_src.1 == "Windows" {
            s += " · điện lấy từ Windows";
        }
        s
    }

    pub fn gpu_names(&self) -> Vec<String> {
        self.gpus
            .iter()
            .map(|g| match *g {
                GpuRef::Amd(i) => self.adl.as_ref().map(|a| a.gpus[i].name.clone()).unwrap_or_default(),
                GpuRef::Nv(i) => self.nv.as_ref().map(|n| n.devices[i].1.clone()).unwrap_or_default(),
                GpuRef::Dx(i) => self.dx.gpus[i].name.clone(),
            })
            .collect()
    }

    pub fn read(&mut self) -> Reading {
        let mut r: Reading = [None; METRIC_COUNT];
        if let Some(cpu) = self.cpu.as_mut() {
            r[M_CPU_TEMP] = cpu.temperature();
            r[M_CPU_POWER] = cpu.package_power();
        }
        // Dự phòng khi không đọc trực tiếp được (chưa cài PawnIO, driver lỗi…):
        // nhiệt từ vùng nhiệt ACPI (laptop thường có), công suất từ Energy Meter của Windows.
        let mut src = ("", "");
        if r[M_CPU_TEMP].is_none() {
            if let Some(c) = &self.thermal {
                // "High Precision Temperature" tính bằng 1/10 độ Kelvin
                let t = c
                    .values()
                    .into_iter()
                    .map(|(_, v)| v / 10.0 - 273.15)
                    .filter(|t| *t > 0.0 && *t < 150.0)
                    .fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.max(t))));
                if let Some(t) = t {
                    r[M_CPU_TEMP] = Some(t as f32);
                    src.0 = "ACPI";
                }
            }
        }
        if r[M_CPU_POWER].is_none() {
            if let Some(c) = &self.energy {
                // mW, instance dạng "rapl_package0_pkg"
                let mw: f64 = c.values().iter().filter(|(n, _)| n.to_ascii_lowercase().ends_with("_pkg")).map(|x| x.1).sum();
                if mw > 0.0 {
                    r[M_CPU_POWER] = Some((mw / 1000.0) as f32);
                    src.1 = "Windows";
                }
            }
        }
        self.cpu_src = src;
        match self.gpus.get(self.gpu_index).copied() {
            Some(GpuRef::Amd(i)) => {
                if let Some(a) = &self.adl {
                    let g = &a.gpus[i];
                    r[M_GPU_TEMP] = a.temperature(g);
                    r[M_GPU_POWER] = a.power(g);
                    let same = self.dx.gpus.iter().position(|d| d.pci == Some(g.pci));
                    // Tải: ưu tiên bộ đếm của Windows (trung bình cả giây, giống Task Manager).
                    // ADL trên Polaris trả về mức tức thời, nhảy 0 ↔ 99% dù card gần như rảnh.
                    r[M_GPU_LOAD] = match same {
                        Some(j) => {
                            self.dx.sample();
                            // Số đầu tiên sau một lúc không thu thập là trung bình cả quãng đó: bỏ.
                            let last = self.dx_sampled.replace(Instant::now());
                            if last.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                                self.dx.load(&self.dx.gpus[j]).or_else(|| a.activity(g))
                            } else {
                                None
                            }
                        }
                        None => a.activity(g),
                    };
                    // ADL không đọc được nhiệt: lấy của cùng card (theo vị trí PCI) qua API của Windows.
                    // Không lấy điện: Windows chỉ báo theo %, không phải watt.
                    if r[M_GPU_TEMP].is_none() {
                        if let Some(j) = same {
                            r[M_GPU_TEMP] = self.dx.temperature(&self.dx.gpus[j]);
                        }
                    }
                }
            }
            Some(GpuRef::Nv(i)) => {
                if let Some(n) = &self.nv {
                    let (t, p, l) = n.read(i);
                    r[M_GPU_TEMP] = t;
                    r[M_GPU_POWER] = p;
                    r[M_GPU_LOAD] = l;
                }
            }
            Some(GpuRef::Dx(i)) => {
                self.dx.sample();
                let g = &self.dx.gpus[i];
                let intel_igpu = g.integrated && g.vendor == crate::dxgpu::VENDOR_INTEL;
                r[M_GPU_TEMP] = self.dx.temperature(g);
                r[M_GPU_LOAD] = self.dx.load(g);
                if intel_igpu {
                    if let Some(cpu) = self.cpu.as_mut().filter(|c| c.vendor == Vendor::Intel) {
                        // GPU tích hợp nằm chung đế với CPU và không có cảm biến nhiệt riêng:
                        // dùng nhiệt package (chính là nhiệt của đế chip). Điện: RAPL PP1 (phần đồ họa).
                        if r[M_GPU_TEMP].is_none() {
                            r[M_GPU_TEMP] = r[M_CPU_TEMP];
                        }
                        r[M_GPU_POWER] = cpu.gt_power();
                    }
                }
            }
            None => {}
        }
        if let Some(f) = self.fps.as_mut() {
            r[M_FPS] = f.read(self.own_hwnd);
        }
        r[M_CPU_LOAD] = self.cpu_load();
        r[M_RAM] = ram_load();
        r
    }

    fn cpu_load(&mut self) -> Option<f32> {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()? };
        let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        let (idle, total) = (ft(idle), ft(kernel) + ft(user)); // kernel đã gồm idle
        let prev = self.last_times.replace((idle, total));
        let (pi, pt) = prev?;
        let dt = total.saturating_sub(pt);
        if dt == 0 {
            return None;
        }
        let busy = dt.saturating_sub(idle.saturating_sub(pi));
        Some((busy as f64 * 100.0 / dt as f64) as f32)
    }
}

fn ram_load() -> Option<f32> {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut m).ok()? };
    if m.ullTotalPhys == 0 {
        return None;
    }
    Some(((m.ullTotalPhys - m.ullAvailPhys) as f64 * 100.0 / m.ullTotalPhys as f64) as f32)
}

// ───────────────────────── CPU (PawnIO) ─────────────────────────

fn cpuid(leaf: u32) -> [u32; 4] {
    #[allow(unused_unsafe)]
    let r = unsafe { core::arch::x86_64::__cpuid(leaf) };
    [r.eax, r.ebx, r.ecx, r.edx]
}

#[derive(Clone, Copy, PartialEq)]
enum Vendor {
    AmdZen,
    Intel,
}

fn cpu_vendor() -> Option<Vendor> {
    let v = cpuid(0);
    let vendor: Vec<u8> = [v[1], v[3], v[2]].iter().flat_map(|r| r.to_le_bytes()).collect();
    match &vendor[..] {
        b"AuthenticAMD" => {
            let eax = cpuid(1)[0];
            let family = ((eax >> 8) & 0xF) + ((eax >> 20) & 0xFF);
            matches!(family, 0x17 | 0x19 | 0x1A).then_some(Vendor::AmdZen)
        }
        b"GenuineIntel" => Some(Vendor::Intel),
        _ => None,
    }
}

type PawnOpen = unsafe extern "system" fn(*mut HANDLE) -> i32;
type PawnLoad = unsafe extern "system" fn(HANDLE, *const u8, usize) -> i32;
type PawnExec = unsafe extern "system" fn(HANDLE, PCSTR, *const u64, usize, *mut u64, usize, *mut usize) -> i32;

static AMD_MODULE: &[u8] = include_bytes!("../assets/AMDFamily17.bin");
static INTEL_MODULE: &[u8] = include_bytes!("../assets/IntelMSR.bin");

// AMD
const AMD_THM_TCON_CUR_TMP: u64 = 0x0005_9800;
const AMD_MSR_PWR_UNIT: u64 = 0xC001_0299;
const AMD_MSR_PKG_ENERGY: u64 = 0xC001_029B;
// Intel
const IA32_TEMPERATURE_TARGET: u64 = 0x1A2;
const IA32_THERM_STATUS: u64 = 0x19C;
const IA32_PACKAGE_THERM_STATUS: u64 = 0x1B1;
const INTEL_RAPL_POWER_UNIT: u64 = 0x606;
const INTEL_PKG_ENERGY_STATUS: u64 = 0x611;
/// RAPL PP1 = phần đồ họa tích hợp (GT) trên CPU Intel desktop/laptop
const INTEL_PP1_ENERGY_STATUS: u64 = 0x641;

struct CpuSensor {
    vendor: Vendor,
    handle: HANDLE,
    exec: PawnExec,
    pci_mutex: Option<HANDLE>,
    energy_unit: f64,
    tj_max: f32,
    /// CPU có cảm biến nhiệt package (CPUID.06H:EAX bit 6)
    package_sensor: bool,
    pkg: EnergyMeter,
    gt: EnergyMeter,
    /// Mã trả về của lần gọi PawnIO gần nhất (để báo lỗi)
    last_hr: std::cell::Cell<i32>,
}

/// Tính công suất từ bộ đếm năng lượng 32-bit (tự quay vòng): W = ΔJ / Δt
#[derive(Default)]
struct EnergyMeter {
    last: Option<(u32, Instant)>,
    power: Option<f32>,
}

impl EnergyMeter {
    fn update(&mut self, cur: u32, unit: f64) -> Option<f32> {
        let now = Instant::now();
        match self.last {
            Some((last, t0)) => {
                let dt = now.duration_since(t0).as_secs_f64();
                if dt > 0.2 {
                    let p = (unit * cur.wrapping_sub(last) as f64 / dt) as f32;
                    self.last = Some((cur, now));
                    if (0.0..1000.0).contains(&p) {
                        self.power = Some(p);
                    }
                }
            }
            None => self.last = Some((cur, now)),
        }
        self.power
    }
}

impl CpuSensor {
    fn open() -> Result<Self, String> {
        let vendor = cpu_vendor().ok_or("CPU chưa được hỗ trợ")?;
        unsafe {
            let dll = crate::system::program_files().join("PawnIO").join("PawnIOLib.dll");
            let lib = crate::system::load_full(&dll).ok_or("chưa cài PawnIO".to_string())?;
            let f = |n: PCSTR| GetProcAddress(lib, n).ok_or("PawnIO quá cũ, hãy cài bản mới".to_string());
            let open: PawnOpen = std::mem::transmute(f(s!("pawnio_open"))?);
            let load: PawnLoad = std::mem::transmute(f(s!("pawnio_load"))?);
            let exec: PawnExec = std::mem::transmute(f(s!("pawnio_execute"))?);

            let mut h = HANDLE::default();
            let hr = open(&mut h);
            if hr < 0 {
                return Err(format!("không mở được driver PawnIO (0x{:08X}) — cần quyền Admin", hr as u32));
            }
            let module = if vendor == Vendor::AmdZen { AMD_MODULE } else { INTEL_MODULE };
            let hr = load(h, module.as_ptr(), module.len());
            if hr < 0 {
                return Err(format!("PawnIO không nạp được module (0x{:08X}) — hãy cập nhật PawnIO", hr as u32));
            }
            // Mutex dùng chung với HWiNFO / LHM khi truy cập bus PCI
            let pci_mutex = CreateMutexW(None, false, w!("Global\\Access_PCI")).ok();
            let mut cpu = Self {
                vendor, handle: h, exec, pci_mutex, energy_unit: 0.0, tj_max: 100.0, package_sensor: cpuid(6)[0] & (1 << 6) != 0, pkg: EnergyMeter::default(), gt: EnergyMeter::default(), last_hr: std::cell::Cell::new(0),
            };
            let unit_msr = if vendor == Vendor::AmdZen { AMD_MSR_PWR_UNIT } else { INTEL_RAPL_POWER_UNIT };
            if let Some(unit) = cpu.call("ioctl_read_msr", unit_msr) {
                cpu.energy_unit = 0.5f64.powi((((unit as u32) >> 8) & 0x1F) as i32);
            }
            if vendor == Vendor::Intel {
                if let Some(t) = cpu.call("ioctl_read_msr", IA32_TEMPERATURE_TARGET) {
                    let tj = ((t as u32) >> 16) & 0xFF;
                    if tj > 0 {
                        cpu.tj_max = tj as f32;
                    }
                }
            }
            Ok(cpu)
        }
    }

    fn call(&self, func: &str, arg: u64) -> Option<u64> {
        let mut name = [0u8; 32];
        name[..func.len()].copy_from_slice(func.as_bytes());
        let input = [arg];
        let mut out = [0u64; 1];
        let mut n = 0usize;
        let hr = unsafe {
            (self.exec)(self.handle, PCSTR(name.as_ptr()), input.as_ptr(), 1, out.as_mut_ptr(), 1, &mut n)
        };
        self.last_hr.set(hr);
        (hr >= 0 && n >= 1).then_some(out[0])
    }

    fn temperature(&self) -> Option<f32> {
        match self.vendor {
            Vendor::AmdZen => self.amd_tctl(),
            Vendor::Intel => {
                // Nhiệt = TjMax - khoảng cách tới TjMax (bit 22:16).
                // Thanh ghi PACKAGE không có bit "reading valid" (bit 31 để trống), chỉ thanh ghi
                // của từng core mới có -> không được kiểm tra bit 31 ở đây.
                let from = |raw: u32| {
                    let t = self.tj_max - ((raw >> 16) & 0x7F) as f32;
                    (t > 0.0 && t < 150.0).then_some(t)
                };
                if self.package_sensor {
                    if let Some(t) = self.call("ioctl_read_msr", IA32_PACKAGE_THERM_STATUS).and_then(|r| from(r as u32)) {
                        return Some(t);
                    }
                }
                // CPU đời cũ không có cảm biến package: dùng cảm biến của core
                let raw = self.call("ioctl_read_msr", IA32_THERM_STATUS)? as u32;
                if raw & 0x8000_0000 == 0 {
                    return None;
                }
                from(raw)
            }
        }
    }

    fn amd_tctl(&self) -> Option<f32> {
        let locked = self.pci_mutex.map(|m| unsafe {
            let w = WaitForSingleObject(m, 10);
            w == WAIT_OBJECT_0 || w == WAIT_ABANDONED
        });
        let raw = self.call("ioctl_read_smn", AMD_THM_TCON_CUR_TMP);
        if let (Some(true), Some(m)) = (locked, self.pci_mutex) {
            unsafe { let _ = ReleaseMutex(m); }
        }
        let raw = raw? as u32;
        let mut t = ((raw >> 21) * 125) as f32 * 0.001;
        if raw & 0x80000 != 0 || raw & 0x30000 == 0x30000 {
            t -= 49.0;
        }
        (t > 0.0 && t < 150.0).then_some(t)
    }

    fn package_power(&mut self) -> Option<f32> {
        if self.energy_unit == 0.0 {
            return None;
        }
        let msr = if self.vendor == Vendor::AmdZen { AMD_MSR_PKG_ENERGY } else { INTEL_PKG_ENERGY_STATUS };
        let cur = self.call("ioctl_read_msr", msr)? as u32;
        self.pkg.update(cur, self.energy_unit)
    }

    /// Công suất GPU tích hợp Intel (RAPL PP1)
    fn gt_power(&mut self) -> Option<f32> {
        if self.vendor != Vendor::Intel || self.energy_unit == 0.0 {
            return None;
        }
        let cur = self.call("ioctl_read_msr", INTEL_PP1_ENERGY_STATUS)? as u32;
        self.gt.update(cur, self.energy_unit)
    }
}

// ───────────────────────── GPU AMD (ADL) ─────────────────────────

#[repr(C)]
struct AdapterInfo {
    size: i32,
    adapter_index: i32,
    udid: [u8; 256],
    bus_number: i32,
    device_number: i32,
    function_number: i32,
    vendor_id: i32,
    adapter_name: [u8; 256],
    display_name: [u8; 256],
    present: i32,
    exist: i32,
    driver_path: [u8; 256],
    driver_path_ext: [u8; 256],
    pnp_string: [u8; 256],
    os_display_index: i32,
}

#[repr(C)]
struct PmLogData {
    size: i32,
    sensors: [[i32; 2]; 256],
}

#[repr(C)]
#[derive(Default)]
struct PmActivity {
    size: i32,
    engine_clock: i32,
    memory_clock: i32,
    vddc: i32,
    activity_percent: i32,
    current_perf_level: i32,
    current_bus_speed: i32,
    current_bus_lanes: i32,
    maximum_bus_lanes: i32,
    reserved: i32,
}

type AllocCb = unsafe extern "C" fn(i32) -> *mut c_void;
type FnCreate = unsafe extern "C" fn(AllocCb, i32, *mut *mut c_void) -> i32;
type FnDestroy = unsafe extern "C" fn(*mut c_void) -> i32;
type FnNum = unsafe extern "C" fn(*mut c_void, *mut i32) -> i32;
type FnInfo = unsafe extern "C" fn(*mut c_void, *mut AdapterInfo, i32) -> i32;
type FnCaps = unsafe extern "C" fn(*mut c_void, i32, *mut i32, *mut i32, *mut i32) -> i32;
type FnTempN = unsafe extern "C" fn(*mut c_void, i32, i32, *mut i32) -> i32;
type FnTemp5 = unsafe extern "C" fn(*mut c_void, i32, i32, *mut [i32; 2]) -> i32;
type FnPower6 = unsafe extern "C" fn(*mut c_void, i32, i32, *mut i32) -> i32;
type FnPmLog = unsafe extern "C" fn(*mut c_void, i32, *mut PmLogData) -> i32;
type FnActivity = unsafe extern "C" fn(*mut c_void, i32, *mut PmActivity) -> i32;

unsafe extern "C" fn adl_alloc(size: i32) -> *mut c_void {
    let layout = std::alloc::Layout::from_size_align(size.max(1) as usize, 8).unwrap();
    std::alloc::alloc_zeroed(layout) as *mut c_void
}

pub struct Gpu {
    pub name: String,
    index: i32,
    /// Vị trí PCI (bus, thiết bị)
    pci: (i32, i32),
    od_version: i32,
}

struct Adl {
    ctx: *mut c_void,
    gpus: Vec<Gpu>,
    temp_n: Option<FnTempN>,
    temp_5: Option<FnTemp5>,
    power_6: Option<FnPower6>,
    pmlog: Option<FnPmLog>,
    activity: Option<FnActivity>,
}

unsafe fn proc<T>(lib: HMODULE, name: &CStr) -> Option<T> {
    let p = GetProcAddress(lib, PCSTR(name.as_ptr() as *const u8))?;
    Some(std::mem::transmute_copy(&p))
}

fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

fn is_integrated(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("radeon(tm) graphics") || n == "amd radeon graphics" || n.ends_with("vega graphics")
}

impl Adl {
    /// atiadlxx.dll trong System32 có thể còn sót từ driver khác (mọi phép đọc đều lỗi),
    /// nên thử bản đi kèm driver đang chạy trước.
    fn open(driver_dirs: &[PathBuf]) -> Option<Self> {
        driver_dirs
            .iter()
            .map(|d| d.join("atiadlxx.dll"))
            .chain([crate::system::system_dir().join("atiadlxx.dll")])
            .find_map(|path| {
                let lib = crate::system::load_full(&path)?;
                let adl = Self::start(lib);
                if adl.is_none() {
                    crate::system::free_library(lib);
                }
                adl
            })
    }

    fn start(lib: HMODULE) -> Option<Self> {
        unsafe {
            let create: FnCreate = proc(lib, c"ADL2_Main_Control_Create")?;
            let num: FnNum = proc(lib, c"ADL2_Adapter_NumberOfAdapters_Get")?;
            let info: FnInfo = proc(lib, c"ADL2_Adapter_AdapterInfo_Get")?;
            let caps: Option<FnCaps> = proc(lib, c"ADL2_Overdrive_Caps");

            let mut ctx: *mut c_void = std::ptr::null_mut();
            if create(adl_alloc, 1, &mut ctx) != 0 {
                return None;
            }
            let adapters = || {
                let mut n = 0;
                if num(ctx, &mut n) != 0 || n <= 0 {
                    return None;
                }
                let mut infos: Vec<AdapterInfo> = (0..n).map(|_| std::mem::zeroed()).collect();
                (info(ctx, infos.as_mut_ptr(), n * std::mem::size_of::<AdapterInfo>() as i32) == 0).then_some(infos)
            };
            let Some(infos) = adapters() else {
                if let Some(destroy) = proc::<FnDestroy>(lib, c"ADL2_Main_Control_Destroy") {
                    destroy(ctx);
                }
                return None;
            };

            let mut gpus: Vec<Gpu> = Vec::new();
            let mut seen: Vec<(i32, i32)> = Vec::new();
            for a in &infos {
                let udid = cstr(&a.udid).to_ascii_uppercase();
                if !udid.contains("VEN_1002") || seen.contains(&(a.bus_number, a.device_number)) {
                    continue;
                }
                seen.push((a.bus_number, a.device_number));
                let mut od_version = 0;
                if let Some(caps) = caps {
                    let (mut sup, mut en, mut ver) = (0, 0, 0);
                    if caps(ctx, a.adapter_index, &mut sup, &mut en, &mut ver) == 0 && sup == 1 {
                        od_version = ver;
                    }
                }
                gpus.push(Gpu { name: cstr(&a.adapter_name), index: a.adapter_index, pci: (a.bus_number, a.device_number), od_version });
            }

            Some(Self {
                ctx,
                gpus,
                temp_n: proc(lib, c"ADL2_OverdriveN_Temperature_Get"),
                temp_5: proc(lib, c"ADL2_Overdrive5_Temperature_Get"),
                power_6: proc(lib, c"ADL2_Overdrive6_CurrentPower_Get"),
                pmlog: proc(lib, c"ADL2_New_QueryPMLogData_Get"),
                activity: proc(lib, c"ADL2_Overdrive5_CurrentActivity_Get"),
            })
        }
    }

    fn pmlog(&self, g: &Gpu) -> Option<Box<PmLogData>> {
        let f = self.pmlog?;
        let mut d: Box<PmLogData> = Box::new(unsafe { std::mem::zeroed() });
        (unsafe { f(self.ctx, g.index, &mut *d) } == 0).then_some(d)
    }

    /// `min`: giá trị nhỏ nhất được coi là số đo.
    fn pm_sensor(&self, g: &Gpu, ids: &[usize], min: i32) -> Option<f32> {
        let d = self.pmlog(g)?;
        ids.iter().find_map(|&i| {
            let [sup, v] = d.sensors[i];
            (sup != 0 && v >= min).then_some(v as f32)
        })
    }

    fn temperature(&self, g: &Gpu) -> Option<f32> {
        unsafe {
            if g.od_version == 7 {
                if let Some(f) = self.temp_n {
                    let mut t = 0;
                    if f(self.ctx, g.index, 1, &mut t) == 0 {
                        let c = t as f32 * 0.001;
                        if c > 0.0 && c < 256.0 {
                            return Some(c);
                        }
                    }
                }
            }
            if g.od_version < 8 {
                if let Some(f) = self.temp_5 {
                    let mut t = [8, 0];
                    if f(self.ctx, g.index, 0, &mut t) == 0 && t[1] > 0 {
                        return Some(t[1] as f32 * 0.001);
                    }
                }
            }
        }
        // GPU đời mới: PMLog. 8 = TEMPERATURE_EDGE, 28 = TEMPERATURE_GFX
        self.pm_sensor(g, &[8, 28], 1)
    }

    fn power(&self, g: &Gpu) -> Option<f32> {
        if (6..8).contains(&g.od_version) {
            if let Some(f) = self.power_6 {
                let mut v = 0;
                // 0 = ODN_GPU_TOTAL_POWER ("GPU Package"), dạng 24.8 fixed point
                if unsafe { f(self.ctx, g.index, 0, &mut v) } == 0 && v > 0 {
                    return Some((v >> 8) as f32);
                }
            }
        }
        // 23 = ASIC_POWER, 73 = BOARD_POWER
        self.pm_sensor(g, &[23, 73], 1)
    }

    fn activity(&self, g: &Gpu) -> Option<f32> {
        if g.od_version < 8 {
            if let Some(f) = self.activity {
                let mut a = PmActivity { size: std::mem::size_of::<PmActivity>() as i32, ..Default::default() };
                if unsafe { f(self.ctx, g.index, &mut a) } == 0 && (0..=100).contains(&a.activity_percent) {
                    return Some(a.activity_percent as f32);
                }
            }
        }
        // 19 = INFO_ACTIVITY_GFX; card đang rảnh thì tải là 0
        self.pm_sensor(g, &[19], 0)
    }
}

// ───────────────────────── GPU NVIDIA (NVML) ─────────────────────────

#[repr(C)]
#[derive(Default)]
struct NvUtil {
    gpu: u32,
    memory: u32,
}

type NvInit = unsafe extern "C" fn() -> i32;
type NvCount = unsafe extern "C" fn(*mut u32) -> i32;
type NvHandle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type NvName = unsafe extern "C" fn(*mut c_void, *mut u8, u32) -> i32;
type NvTemp = unsafe extern "C" fn(*mut c_void, i32, *mut u32) -> i32;
type NvPower = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
type NvUtilFn = unsafe extern "C" fn(*mut c_void, *mut NvUtil) -> i32;

struct Nvml {
    devices: Vec<(*mut c_void, String)>,
    temp: NvTemp,
    power: NvPower,
    util: NvUtilFn,
}

impl Nvml {
    fn open() -> Option<Self> {
        unsafe {
            let lib = crate::system::load_system("nvml.dll")
                .or_else(|| crate::system::load_full(&crate::system::program_files().join(r"NVIDIA Corporation\NVSMI\nvml.dll")))?;
            let init: NvInit = proc(lib, c"nvmlInit_v2")?;
            let count: NvCount = proc(lib, c"nvmlDeviceGetCount_v2")?;
            let handle: NvHandle = proc(lib, c"nvmlDeviceGetHandleByIndex_v2")?;
            let name: NvName = proc(lib, c"nvmlDeviceGetName")?;
            if init() != 0 {
                return None;
            }
            let mut n = 0u32;
            if count(&mut n) != 0 {
                return None;
            }
            let mut devices = Vec::new();
            for i in 0..n {
                let mut h: *mut c_void = std::ptr::null_mut();
                if handle(i, &mut h) == 0 {
                    let mut buf = [0u8; 96];
                    let _ = name(h, buf.as_mut_ptr(), buf.len() as u32);
                    devices.push((h, cstr(&buf)));
                }
            }
            Some(Self {
                devices,
                temp: proc(lib, c"nvmlDeviceGetTemperature")?,
                power: proc(lib, c"nvmlDeviceGetPowerUsage")?,
                util: proc(lib, c"nvmlDeviceGetUtilizationRates")?,
            })
        }
    }

    fn read(&self, i: usize) -> (Option<f32>, Option<f32>, Option<f32>) {
        let Some(&(h, _)) = self.devices.get(i) else { return (None, None, None) };
        unsafe {
            let mut t = 0u32;
            let temp = ((self.temp)(h, 0, &mut t) == 0).then_some(t as f32);
            let mut mw = 0u32;
            let power = ((self.power)(h, &mut mw) == 0).then_some(mw as f32 / 1000.0);
            let mut u = NvUtil::default();
            let load = ((self.util)(h, &mut u) == 0).then_some(u.gpu as f32);
            (temp, power, load)
        }
    }
}
