//! Bộ đếm hiệu năng của Windows (PDH), nạp động từ pdh.dll.
//! Dùng cho: tải GPU ("GPU Engine"), nhiệt ACPI ("Thermal Zone Information"),
//! công suất RAPL do Windows cung cấp ("Energy Meter").

use windows::core::{s, w, PCWSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type PdhOpen = unsafe extern "system" fn(PCWSTR, usize, *mut isize) -> u32;
type PdhAdd = unsafe extern "system" fn(isize, PCWSTR, usize, *mut isize) -> u32;
type PdhCollect = unsafe extern "system" fn(isize) -> u32;
type PdhArray = unsafe extern "system" fn(isize, u32, *mut u32, *mut u32, *mut u8) -> u32;

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
const PDH_MORE_DATA: u32 = 0x8000_07D2;

pub struct Counter {
    query: isize,
    counter: isize,
    collect: PdhCollect,
    array: PdhArray,
}

impl Counter {
    /// `path` dạng tiếng Anh, có thể dùng `*` cho instance, ví dụ `\Energy Meter(*)\Power`.
    pub fn open(path: &str) -> Option<Self> {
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
            let p: Vec<u16> = path.encode_utf16().chain([0]).collect();
            let mut counter = 0isize;
            if add(query, PCWSTR(p.as_ptr()), 0, &mut counter) != 0 {
                return None;
            }
            collect(query); // mẫu đầu làm mốc cho bộ đếm dạng tốc độ
            Some(Self { query, counter, collect, array })
        }
    }

    /// Thu mẫu mới và trả về (tên instance, giá trị) của mọi instance hợp lệ.
    pub fn values(&self) -> Vec<(String, f64)> {
        let mut out = Vec::new();
        unsafe {
            if (self.collect)(self.query) != 0 {
                return out;
            }
            let fmt = PDH_FMT_DOUBLE | PDH_FMT_NOCAP100;
            let (mut size, mut count) = (0u32, 0u32);
            let r = (self.array)(self.counter, fmt, &mut size, &mut count, std::ptr::null_mut());
            if r != PDH_MORE_DATA || size == 0 {
                return out;
            }
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            if (self.array)(self.counter, fmt, &mut size, &mut count, buf.as_mut_ptr() as *mut u8) != 0 {
                return out;
            }
            // PDH_FMT_COUNTERVALUE_ITEM_W (x64): szName (8) | CStatus (4) + đệm (4) | double (8)
            let base = buf.as_ptr() as *const u8;
            for i in 0..count as usize {
                let item = base.add(i * 24);
                let name_ptr = *(item as *const *const u16);
                let status = *(item.add(8) as *const u32);
                let value = *(item.add(16) as *const f64);
                if name_ptr.is_null() || status > 1 {
                    continue;
                }
                let mut n = 0;
                while n < 512 && *name_ptr.add(n) != 0 {
                    n += 1;
                }
                out.push((String::from_utf16_lossy(std::slice::from_raw_parts(name_ptr, n)), value));
            }
        }
        out
    }
}
