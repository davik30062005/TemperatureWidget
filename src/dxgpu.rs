//! Đọc GPU qua các API chung của Windows (không phụ thuộc hãng) — dùng cho GPU Intel
//! (Arc và GPU tích hợp), và làm đường dự phòng cho card khác:
//!  - Danh sách card: DXGI.
//!  - Nhiệt độ: D3DKMTQueryAdapterInfo(KMTQAITYPE_ADAPTERPERFDATA) — cùng nguồn Task Manager dùng
//!    để hiện "GPU temperature" (driver WDDM 2.4+; thường chỉ card rời có).
//!  - Tải: bộ đếm hiệu năng "\GPU Engine(*)\Utilization Percentage" (giống Task Manager).

use std::ffi::c_void;
use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

pub const VENDOR_AMD: u32 = 0x1002;
pub const VENDOR_NVIDIA: u32 = 0x10DE;
pub const VENDOR_INTEL: u32 = 0x8086;

pub struct DxGpu {
    pub name: String,
    pub vendor: u32,
    pub luid: LUID,
    /// GPU tích hợp (bộ nhớ riêng rất nhỏ)
    pub integrated: bool,
    kmt: u32,
}

#[repr(C)]
struct OpenFromLuid {
    luid: LUID,
    adapter: u32,
}

#[repr(C)]
struct QueryAdapterInfo {
    adapter: u32,
    kind: u32,
    data: *mut c_void,
    size: u32,
}

#[repr(C)]
#[derive(Default)]
struct AdapterPerfData {
    physical_adapter_index: u32,
    memory_frequency: u64,
    max_memory_frequency: u64,
    max_memory_frequency_oc: u64,
    memory_bandwidth: u64,
    pcie_bandwidth: u64,
    fan_rpm: u32,
    power: u32,
    /// deci-độ C (1 = 0,1°C)
    temperature: u32,
    power_state_override: u8,
}

const KMTQAITYPE_ADAPTERPERFDATA: u32 = 62;

type FnOpenLuid = unsafe extern "system" fn(*mut OpenFromLuid) -> i32;
type FnQuery = unsafe extern "system" fn(*const QueryAdapterInfo) -> i32;

type PdhOpen = unsafe extern "system" fn(PCWSTR, usize, *mut isize) -> u32;
type PdhAdd = unsafe extern "system" fn(isize, PCWSTR, usize, *mut isize) -> u32;
type PdhCollect = unsafe extern "system" fn(isize) -> u32;
type PdhArray = unsafe extern "system" fn(isize, u32, *mut u32, *mut u32, *mut u8) -> u32;

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
const PDH_MORE_DATA: u32 = 0x8000_07D2;

struct Pdh {
    query: isize,
    counter: isize,
    collect: PdhCollect,
    array: PdhArray,
}

pub struct DxGpus {
    pub gpus: Vec<DxGpu>,
    query: Option<FnQuery>,
    pdh: Option<Pdh>,
    /// Tải đã tính ở lần thu thập gần nhất: (luid, %)
    loads: Vec<(LUID, f32)>,
}

impl DxGpus {
    pub fn open() -> Self {
        let mut gpus = Vec::new();
        let (mut open, mut query) = (None::<FnOpenLuid>, None::<FnQuery>);
        unsafe {
            if let Ok(gdi) = LoadLibraryW(w!("gdi32.dll")) {
                open = GetProcAddress(gdi, s!("D3DKMTOpenAdapterFromLuid")).map(|p| std::mem::transmute(p));
                query = GetProcAddress(gdi, s!("D3DKMTQueryAdapterInfo")).map(|p| std::mem::transmute(p));
            }
            if let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() {
                let mut i = 0;
                while let Ok(a) = f.EnumAdapters1(i) {
                    i += 1;
                    let Ok(d) = a.GetDesc1() else { continue };
                    if d.Flags & 2 != 0 || d.VendorId == 0x1414 {
                        continue; // bỏ card phần mềm (Microsoft Basic Render)
                    }
                    if gpus.iter().any(|g: &DxGpu| g.luid.LowPart == d.AdapterLuid.LowPart && g.luid.HighPart == d.AdapterLuid.HighPart) {
                        continue;
                    }
                    let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                    let mut o = OpenFromLuid { luid: d.AdapterLuid, adapter: 0 };
                    let kmt = match open {
                        Some(f) if f(&mut o) == 0 => o.adapter,
                        _ => 0,
                    };
                    gpus.push(DxGpu {
                        name: String::from_utf16_lossy(&d.Description[..end]).trim().to_string(),
                        vendor: d.VendorId,
                        luid: d.AdapterLuid,
                        integrated: d.DedicatedVideoMemory < 512 * 1024 * 1024,
                        kmt,
                    });
                }
            }
        }
        Self { gpus, query, pdh: Pdh::open(), loads: Vec::new() }
    }

    /// Nhiệt độ (°C) do driver báo qua WDDM; None nếu driver không hỗ trợ.
    pub fn temperature(&self, g: &DxGpu) -> Option<f32> {
        let q = self.query?;
        if g.kmt == 0 {
            return None;
        }
        let mut perf = AdapterPerfData::default();
        let info = QueryAdapterInfo {
            adapter: g.kmt,
            kind: KMTQAITYPE_ADAPTERPERFDATA,
            data: &mut perf as *mut _ as *mut c_void,
            size: std::mem::size_of::<AdapterPerfData>() as u32,
        };
        if unsafe { q(&info) } != 0 || perf.temperature == 0 {
            return None;
        }
        let t = perf.temperature as f32 / 10.0;
        (t > 0.0 && t < 150.0).then_some(t)
    }

    /// Thu thập bộ đếm tải GPU (gọi mỗi giây một lần).
    pub fn sample(&mut self) {
        if let Some(p) = &self.pdh {
            self.loads = p.loads();
        }
    }

    pub fn load(&self, g: &DxGpu) -> Option<f32> {
        self.loads
            .iter()
            .find(|(l, _)| l.LowPart == g.luid.LowPart && l.HighPart == g.luid.HighPart)
            .map(|x| x.1.clamp(0.0, 100.0))
    }
}

impl Pdh {
    fn open() -> Option<Self> {
        unsafe {
            let lib = LoadLibraryW(w!("pdh.dll")).ok()?;
            let open: PdhOpen = std::mem::transmute(GetProcAddress(lib, s!("PdhOpenQueryW"))?);
            let add: PdhAdd = std::mem::transmute(GetProcAddress(lib, s!("PdhAddEnglishCounterW"))?);
            let collect: PdhCollect = std::mem::transmute(GetProcAddress(lib, s!("PdhCollectQueryData"))?);
            let array: PdhArray = std::mem::transmute(GetProcAddress(lib, s!("PdhGetFormattedCounterArrayW"))?);
            let mut query = 0isize;
            if open(PCWSTR::null(), 0, &mut query) != 0 {
                return None;
            }
            let mut counter = 0isize;
            if add(query, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut counter) != 0 {
                return None;
            }
            collect(query); // mẫu đầu tiên làm mốc
            Some(Self { query, counter, collect, array })
        }
    }

    /// Tải mỗi GPU = max theo loại engine của tổng các engine cùng loại (cách Task Manager tính).
    fn loads(&self) -> Vec<(LUID, f32)> {
        unsafe {
            if (self.collect)(self.query) != 0 {
                return Vec::new();
            }
            let fmt = PDH_FMT_DOUBLE | PDH_FMT_NOCAP100;
            let (mut size, mut count) = (0u32, 0u32);
            let r = (self.array)(self.counter, fmt, &mut size, &mut count, std::ptr::null_mut());
            if r != PDH_MORE_DATA || size == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            if (self.array)(self.counter, fmt, &mut size, &mut count, buf.as_mut_ptr() as *mut u8) != 0 {
                return Vec::new();
            }
            // PDH_FMT_COUNTERVALUE_ITEM_W (x64): szName (8) | CStatus (4) + đệm (4) | double (8)
            let base = buf.as_ptr() as *const u8;
            let mut per: Vec<(LUID, String, f32)> = Vec::new();
            for i in 0..count as usize {
                let item = base.add(i * 24);
                let name_ptr = *(item as *const *const u16);
                let status = *(item.add(8) as *const u32);
                let value = *(item.add(16) as *const f64);
                if name_ptr.is_null() || status > 1 {
                    continue;
                }
                let mut n = 0;
                while *name_ptr.add(n) != 0 && n < 512 {
                    n += 1;
                }
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(name_ptr, n));
                let Some((luid, eng)) = parse_instance(&name) else { continue };
                match per.iter_mut().find(|p| same(&p.0, &luid) && p.1 == eng) {
                    Some(p) => p.2 += value as f32,
                    None => per.push((luid, eng, value as f32)),
                }
            }
            let mut out: Vec<(LUID, f32)> = Vec::new();
            for (l, _, v) in per {
                match out.iter_mut().find(|o| same(&o.0, &l)) {
                    Some(o) => o.1 = o.1.max(v),
                    None => out.push((l, v)),
                }
            }
            out
        }
    }
}

fn same(a: &LUID, b: &LUID) -> bool {
    a.LowPart == b.LowPart && a.HighPart == b.HighPart
}

/// "pid_1234_luid_0x00000000_0x0000D5A3_phys_0_eng_0_engtype_3D" -> (LUID, "3D")
fn parse_instance(name: &str) -> Option<(LUID, String)> {
    let rest = &name[name.find("luid_0x")? + 7..];
    let hi = u32::from_str_radix(rest.get(..8)?, 16).ok()?;
    let rest = rest.get(8..)?.strip_prefix("_0x")?;
    let lo = u32::from_str_radix(rest.get(..8)?, 16).ok()?;
    let eng = name.rsplit("engtype_").next().unwrap_or("").to_string();
    Some((LUID { LowPart: lo, HighPart: hi as i32 }, eng))
}
