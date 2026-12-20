//! Đo FPS của game đang chơi (cửa sổ ở phía trước) — cùng cách PresentMon / các app đo FPS:
//! mở một phiên ETW thời gian thực, nghe sự kiện "Present" mà DXGI (DirectX 10/11/12, kể cả
//! Vulkan/OpenGL chạy qua DXGI interop) và D3D9 phát ra mỗi khi game đẩy một khung hình,
//! rồi đếm số khung hình mỗi giây theo từng tiến trình. Cần quyền Admin.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HWND};
use windows::Win32::System::Diagnostics::Etw::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const SESSION: &str = "TemperatureWidgetFPS";

/// Microsoft-Windows-DXGI — sự kiện Present::Start = 42
const DXGI: GUID = GUID::from_u128(0xCA11C036_0102_4A2D_A6AD_F03CFED5D3C9);
/// Microsoft-Windows-D3D9 — sự kiện Present::Start = 1
const D3D9: GUID = GUID::from_u128(0x783ACA0A_790E_4D7F_8451_AA850511C6B9);

/// Cửa sổ đo FPS tức thì: các khung hình trong 0,5 giây gần nhất
const WINDOW: f64 = 0.5;
/// Không có khung hình mới lâu hơn thế này thì coi như tiến trình đó đã ngừng vẽ
const STALE: f64 = 0.5;

/// Thời điểm (QPC) các lần Present gần đây theo PID
static FRAMES: Mutex<Option<HashMap<u32, VecDeque<i64>>>> = Mutex::new(None);

fn qpc_now() -> i64 {
    let mut t = 0i64;
    unsafe { let _ = QueryPerformanceCounter(&mut t); }
    t
}

fn qpc_freq() -> f64 {
    let mut f = 0i64;
    unsafe { let _ = QueryPerformanceFrequency(&mut f); }
    f.max(1) as f64
}

unsafe extern "system" fn on_event(rec: *mut EVENT_RECORD) {
    let Some(rec) = rec.as_ref() else { return };
    let h = &rec.EventHeader;
    let present = (h.ProviderId == DXGI && h.EventDescriptor.Id == 42) || (h.ProviderId == D3D9 && h.EventDescriptor.Id == 1);
    if present {
        // ClientContext = 1 -> TimeStamp tính bằng QPC
        let t = h.TimeStamp;
        let keep = (qpc_freq() * WINDOW * 2.0) as i64;
        if let Ok(mut m) = FRAMES.lock() {
            let q = m.get_or_insert_with(HashMap::new).entry(h.ProcessId).or_default();
            q.push_back(t);
            // Chỉ giữ ~1 giây gần nhất (kèm giới hạn cứng cho game FPS rất cao)
            while q.len() > 4096 || q.front().is_some_and(|&f| t - f > keep) {
                q.pop_front();
            }
        }
    }
}

pub struct Fps {
    control: CONTROLTRACE_HANDLE,
    freq: f64,
}

fn props_buffer() -> Vec<u64> {
    // EVENT_TRACE_PROPERTIES + chỗ cho tên phiên (căn 8 byte)
    let size = std::mem::size_of::<EVENT_TRACE_PROPERTIES>() + 1024;
    let mut buf = vec![0u64; size.div_ceil(8)];
    let p = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
    unsafe {
        (*p).Wnode.BufferSize = (buf.len() * 8) as u32;
        (*p).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        (*p).Wnode.ClientContext = 1; // QPC
        (*p).LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        (*p).LoggerNameOffset = std::mem::size_of::<EVENT_TRACE_PROPERTIES>() as u32;
        (*p).FlushTimer = 1;
    }
    buf
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

impl Fps {
    pub fn start() -> Option<Self> {
        let name = wide(SESSION);
        unsafe {
            let mut buf = props_buffer();
            let mut control = CONTROLTRACE_HANDLE::default();
            let mut r = StartTraceW(&mut control, PCWSTR(name.as_ptr()), buf.as_mut_ptr() as *mut _);
            if r == ERROR_ALREADY_EXISTS {
                // Phiên cũ còn sót (app bị tắt ngang) -> dừng rồi mở lại
                let mut stop = props_buffer();
                let _ = ControlTraceW(CONTROLTRACE_HANDLE::default(), PCWSTR(name.as_ptr()), stop.as_mut_ptr() as *mut _, EVENT_TRACE_CONTROL_STOP);
                buf = props_buffer();
                r = StartTraceW(&mut control, PCWSTR(name.as_ptr()), buf.as_mut_ptr() as *mut _);
            }
            if r != ERROR_SUCCESS {
                return None;
            }
            for g in [DXGI, D3D9] {
                let _ = EnableTraceEx2(control, &g, EVENT_CONTROL_CODE_ENABLE_PROVIDER.0, TRACE_LEVEL_INFORMATION as u8, 0, 0, 0, None);
            }

            // Luồng riêng nhận sự kiện (ProcessTrace chặn tới khi phiên dừng)
            std::thread::spawn(move || {
                let mut name = wide(SESSION);
                let mut log = EVENT_TRACE_LOGFILEW::default();
                log.LoggerName = PWSTR(name.as_mut_ptr());
                log.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
                log.Anonymous2.EventRecordCallback = Some(on_event);
                let h = OpenTraceW(&mut log);
                if h.Value != u64::MAX {
                    let _ = ProcessTrace(&[h], None, None);
                    let _ = CloseTrace(h);
                }
            });
            Some(Self { control, freq: qpc_freq() })
        }
    }

    /// FPS tức thì của cửa sổ đang ở phía trước, tính từ các khung hình trong `WINDOW` giây
    /// gần nhất (None nếu cửa sổ đó không vẽ khung hình nào).
    pub fn read(&mut self, own: HWND) -> Option<f32> {
        let now = qpc_now();
        let win = (self.freq * WINDOW) as i64;
        let stale = (self.freq * STALE) as i64;
        // PID -> (số khung hình trong cửa sổ, thời điểm khung đầu, thời điểm khung cuối)
        let stats: HashMap<u32, (usize, i64, i64)> = {
            let mut g = FRAMES.lock().ok()?;
            let m = g.get_or_insert_with(HashMap::new);
            // Bỏ tiến trình đã ngừng vẽ để bảng không phình ra
            m.retain(|_, q| q.back().is_some_and(|&t| now - t <= stale * 4));
            m.iter()
                .filter_map(|(&pid, q)| {
                    let last = *q.back()?;
                    if now - last > stale {
                        return None;
                    }
                    let recent = q.iter().rev().take_while(|&&t| now - t <= win);
                    let (n, first) = recent.fold((0usize, last), |(n, _), &t| (n + 1, t));
                    Some((pid, (n, first, last)))
                })
                .collect()
        };
        if let Some(p) = std::env::var_os("TW_FPS_DEBUG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{stats:?}");
            }
        }
        let pid = unsafe {
            let fg = GetForegroundWindow();
            if fg.0.is_null() || fg == own {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            pid
        };
        // Game thường tự vẽ trong tiến trình của cửa sổ; app kiểu Chrome/Electron (hoặc game có
        // tiến trình bọc ngoài) vẽ ở tiến trình con -> lấy tiến trình con vẽ nhiều nhất.
        let (n, first, last) = match stats.get(&pid) {
            Some(&x) => x,
            None => descendants(pid).into_iter().filter_map(|p| stats.get(&p).copied()).max_by_key(|x| x.0)?,
        };
        if n >= 3 && last > first {
            // n khung hình -> n-1 khoảng giữa chúng: chính xác, không bị lượng tử theo chu kỳ đọc
            Some(((n - 1) as f64 * self.freq / (last - first) as f64) as f32)
        } else {
            // FPS rất thấp: đếm thẳng số khung trong cửa sổ
            Some((n as f64 / WINDOW) as f32)
        }
    }
}

/// Các tiến trình con và cháu của `root`
fn descendants(root: u32) -> Vec<u32> {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    let mut pairs = Vec::new(); // (pid, parent)
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return Vec::new() };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                pairs.push((e.th32ProcessID, e.th32ParentProcessID));
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
    }
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() && out.len() < 256 {
        let p = out[i];
        out.extend(pairs.iter().filter(|x| x.1 == p && x.0 != p && !out.contains(&x.0)).map(|x| x.0).collect::<Vec<_>>());
        i += 1;
    }
    out.remove(0);
    out
}

impl Drop for Fps {
    fn drop(&mut self) {
        let name = wide(SESSION);
        let mut buf = props_buffer();
        unsafe {
            let _ = ControlTraceW(self.control, PCWSTR(name.as_ptr()), buf.as_mut_ptr() as *mut _, EVENT_TRACE_CONTROL_STOP);
        }
    }
}
