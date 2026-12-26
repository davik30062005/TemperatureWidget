//! Đọc GPU qua các API chung của Windows (không phụ thuộc hãng) — dùng cho GPU Intel
//! (Arc và GPU tích hợp), và làm đường dự phòng cho card khác:
//!  - Danh sách card: DXGI.
//!  - Nhiệt độ: D3DKMTQueryAdapterInfo(KMTQAITYPE_ADAPTERPERFDATA) — cùng nguồn Task Manager dùng
//!    để hiện "GPU temperature" (driver WDDM 2.4+; thường chỉ card rời có).
//!  - Tải: bộ đếm hiệu năng "\GPU Engine(*)\Utilization Percentage" (giống Task Manager).

use std::ffi::c_void;
use std::path::PathBuf;
use windows::core::s;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::System::LibraryLoader::GetProcAddress;

pub const VENDOR_AMD: u32 = 0x1002;
pub const VENDOR_NVIDIA: u32 = 0x10DE;
pub const VENDOR_INTEL: u32 = 0x8086;

pub struct DxGpu {
    pub name: String,
    pub vendor: u32,
    pub luid: LUID,
    /// GPU tích hợp (bộ nhớ riêng rất nhỏ)
    pub integrated: bool,
    /// Vị trí PCI (bus, thiết bị), để ghép với card mà ADL thấy (tên hai bên có thể khác nhau)
    pub pci: Option<(i32, i32)>,
    /// Thư mục của driver đang chạy (trong DriverStore)
    pub driver_dir: Option<PathBuf>,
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

/// D3DKMT_UMDFILENAMEINFO
#[repr(C)]
struct UmdFileName {
    /// KMTUMDVERSION: 2 = DirectX 11
    version: i32,
    path: [u16; 260],
}

const KMTQAITYPE_UMDRIVERNAME: u32 = 1;
const KMTQAITYPE_ADAPTERADDRESS: u32 = 6;
const KMTQAITYPE_ADAPTERPERFDATA: u32 = 62;

type FnOpenLuid = unsafe extern "system" fn(*mut OpenFromLuid) -> i32;
type FnQuery = unsafe extern "system" fn(*const QueryAdapterInfo) -> i32;

/// Bộ đếm tải GPU
struct Pdh(crate::pdh::Counter);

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
            if let Some(gdi) = crate::system::load_system("gdi32.dll") {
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
                    // D3DKMT_ADAPTERADDRESS: bus, thiết bị, chức năng
                    let mut at = [0u32; 3];
                    let pci = if query_info(query, kmt, KMTQAITYPE_ADAPTERADDRESS, &mut at) {
                        i32::try_from(at[0]).ok().zip(i32::try_from(at[1]).ok())
                    } else {
                        None
                    };
                    let mut umd = UmdFileName { version: 2, path: [0; 260] };
                    let driver_dir = if query_info(query, kmt, KMTQAITYPE_UMDRIVERNAME, &mut umd) {
                        let end = umd.path.iter().position(|&c| c == 0).unwrap_or(umd.path.len());
                        driver_store_dir(&String::from_utf16_lossy(&umd.path[..end]))
                    } else {
                        None
                    };
                    gpus.push(DxGpu {
                        pci,
                        driver_dir,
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

    /// Thư mục driver của các card AMD, card rời trước: atiadlxx.dll đúng phiên bản nằm ở đây.
    pub fn amd_driver_dirs(&self) -> Vec<PathBuf> {
        let mut amd: Vec<&DxGpu> = self.gpus.iter().filter(|g| g.vendor == VENDOR_AMD).collect();
        amd.sort_by_key(|g| g.integrated);
        amd.into_iter().filter_map(|g| g.driver_dir.clone()).collect()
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

fn query_info<T>(query: Option<FnQuery>, adapter: u32, kind: u32, data: &mut T) -> bool {
    let Some(q) = query else { return false };
    if adapter == 0 {
        return false;
    }
    let info = QueryAdapterInfo {
        adapter,
        kind,
        data: data as *mut T as *mut c_void,
        size: std::mem::size_of::<T>() as u32,
    };
    unsafe { q(&info) == 0 }
}

/// Thư mục chứa file driver, chỉ nhận khi nằm trong DriverStore của Windows (app chạy quyền Admin,
/// không nạp DLL từ nơi khác). Card phần mềm trả về tên không kèm đường dẫn nên bị bỏ.
fn driver_store_dir(file: &str) -> Option<PathBuf> {
    let store = format!("{}\\DriverStore\\", crate::system::system_dir().display()).to_ascii_lowercase();
    if !file.to_ascii_lowercase().starts_with(&store) {
        return None;
    }
    file.rsplit_once('\\').map(|(dir, _)| PathBuf::from(dir))
}

impl Pdh {
    fn open() -> Option<Self> {
        crate::pdh::Counter::open("\\GPU Engine(*)\\Utilization Percentage").map(Pdh)
    }

    fn loads(&self) -> Vec<(LUID, f32)> {
        busiest_engine(self.0.values())
    }
}

/// Tải mỗi GPU = engine bận nhất, mỗi engine là tổng của mọi tiến trình (cách Task Manager tính).
fn busiest_engine(values: Vec<(String, f64)>) -> Vec<(LUID, f32)> {
    let mut per: Vec<(LUID, String, f32)> = Vec::new();
    for (name, value) in values {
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

fn same(a: &LUID, b: &LUID) -> bool {
    a.LowPart == b.LowPart && a.HighPart == b.HighPart
}

/// "pid_1234_luid_0x00000000_0x0000D5A3_phys_0_eng_0_engtype_3D" -> (LUID, "phys_0_eng_0_engtype_3D")
fn parse_instance(name: &str) -> Option<(LUID, String)> {
    let rest = &name[name.find("luid_0x")? + 7..];
    let hi = u32::from_str_radix(rest.get(..8)?, 16).ok()?;
    let rest = rest.get(8..)?.strip_prefix("_0x")?;
    let lo = u32::from_str_radix(rest.get(..8)?, 16).ok()?;
    let eng = rest.get(8..)?.trim_start_matches('_').to_string();
    Some((LUID { LowPart: lo, HighPart: hi as i32 }, eng))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_is_the_busiest_engine_summed_over_processes() {
        let v = |pid: u32, luid: &str, eng: &str, x: f64| (format!("pid_{pid}_luid_0x00000000_0x{luid}_phys_0_{eng}"), x);
        let out = busiest_engine(vec![
            v(1, "0000D5A3", "eng_0_engtype_3D", 20.0),
            v(2, "0000D5A3", "eng_0_engtype_3D", 10.0),
            v(1, "0000D5A3", "eng_2_engtype_3D", 25.0), // engine khác cùng loại: không cộng dồn
            v(1, "0000D5A3", "eng_9_engtype_Copy", 5.0),
            v(1, "0000BEEF", "eng_0_engtype_3D", 70.0),
        ]);
        let got: Vec<(u32, f32)> = out.iter().map(|(l, x)| (l.LowPart, *x)).collect();
        assert_eq!(got, [(0xD5A3, 30.0), (0xBEEF, 70.0)]);
    }
}
