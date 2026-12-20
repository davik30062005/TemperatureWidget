//! Đo FPS của game đang chơi (cửa sổ ở phía trước) — cùng cách PresentMon / các app đo FPS:
//! mở một phiên ETW thời gian thực, nghe sự kiện "Present" mà DXGI (DirectX 10/11/12, kể cả
//! Vulkan/OpenGL chạy qua DXGI interop) và D3D9 phát ra mỗi khi game đẩy một khung hình,
//! rồi đếm số khung hình mỗi giây theo từng tiến trình. Cần quyền Admin.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HWND};
use windows::Win32::System::Diagnostics::Etw::*;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const SESSION: &str = "TemperatureWidgetFPS";

/// Microsoft-Windows-DXGI — sự kiện Present::Start = 42
const DXGI: GUID = GUID::from_u128(0xCA11C036_0102_4A2D_A6AD_F03CFED5D3C9);
/// Microsoft-Windows-D3D9 — sự kiện Present::Start = 1
const D3D9: GUID = GUID::from_u128(0x783ACA0A_790E_4D7F_8451_AA850511C6B9);

/// Số khung hình đã đếm theo PID kể từ lần đọc trước
static COUNTS: Mutex<Option<HashMap<u32, u32>>> = Mutex::new(None);

unsafe extern "system" fn on_event(rec: *mut EVENT_RECORD) {
    let Some(rec) = rec.as_ref() else { return };
    let h = &rec.EventHeader;
    let present = (h.ProviderId == DXGI && h.EventDescriptor.Id == 42) || (h.ProviderId == D3D9 && h.EventDescriptor.Id == 1);
    if present {
        if let Ok(mut m) = COUNTS.lock() {
            *m.get_or_insert_with(HashMap::new).entry(h.ProcessId).or_insert(0) += 1;
        }
    }
}

pub struct Fps {
    control: CONTROLTRACE_HANDLE,
    last: Instant,
    /// FPS đã làm mượt theo PID đang xem
    smooth: Option<(u32, f32)>,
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
            Some(Self { control, last: Instant::now(), smooth: None })
        }
    }

    /// FPS của cửa sổ đang ở phía trước (None nếu cửa sổ đó không vẽ khung hình nào).
    pub fn read(&mut self, own: HWND) -> Option<f32> {
        let dt = self.last.elapsed().as_secs_f32();
        self.last = Instant::now();
        let counts = COUNTS.lock().ok().and_then(|mut m| m.take()).unwrap_or_default();
        if let Some(p) = std::env::var_os("TW_FPS_DEBUG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{dt:.2}s {counts:?}");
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
        let (pid, n) = match counts.get(&pid) {
            Some(&n) => (pid, n),
            None => descendants(pid).into_iter().filter_map(|p| counts.get(&p).map(|&n| (p, n))).max_by_key(|x| x.1)?,
        };
        if dt <= 0.05 {
            return None;
        }
        let fps = n as f32 / dt;
        // Làm mượt nhẹ để số không nhảy liên tục
        let v = match self.smooth {
            Some((p, old)) if p == pid => old * 0.4 + fps * 0.6,
            _ => fps,
        };
        self.smooth = Some((pid, v));
        Some(v)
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
