//! Các tiện ích hệ thống: quyền Admin, một bản chạy, nền kính DWM, icon khay, khởi động cùng Windows.

use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::process::Command;
use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

const TASK_NAME: &str = "TemperatureWidget";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut e as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && e.TokenIsElevated != 0
    }
}

pub fn relaunch_as_admin() {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe: Vec<u16> = exe.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    unsafe {
        ShellExecuteW(None, w!("runas"), PCWSTR(exe.as_ptr()), None, None, SW_SHOWNORMAL);
    }
}

pub fn single_instance() -> bool {
    unsafe {
        let h = CreateMutexW(None, true, w!("TemperatureWidget_SingleInstance"));
        // Giữ handle suốt đời chương trình (không đóng)
        h.is_ok() && GetLastError() != ERROR_ALREADY_EXISTS
    }
}

pub fn work_area(hwnd: HWND) -> RECT {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT { left: 0, top: 0, right: 1920, bottom: 1040 }
        }
    }
}

#[repr(C)]
struct AccentPolicy {
    state: u32,
    flags: u32,
    gradient: u32,
    animation: u32,
}

#[repr(C)]
struct WinCompAttrData {
    attrib: u32,
    data: *mut c_void,
    size: usize,
}

type SetWca = unsafe extern "system" fn(HWND, *mut WinCompAttrData) -> BOOL;

fn set_accent(hwnd: HWND, state: u32, flags: u32, gradient: u32) {
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else { return };
        let Some(p) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) else { return };
        let f: SetWca = std::mem::transmute(p);
        let mut accent = AccentPolicy { state, flags, gradient, animation: 0 };
        let mut data = WinCompAttrData {
            attrib: 19, // WCA_ACCENT_POLICY
            data: &mut accent as *mut _ as *mut c_void,
            size: std::mem::size_of::<AccentPolicy>(),
        };
        let _ = f(hwnd, &mut data);
    }
}

fn dwm_set(hwnd: HWND, attr: i32, value: u32) {
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(attr), &value as *const u32 as *const c_void, 4);
    }
}

/// Nền kính. mode 0 = trong suốt (không làm mờ, kiểu "Trong suốt" của iOS),
/// 1 = kính mờ (blur), 2 = Acrylic Windows 11. Góc bo: góc mặc định Windows 11.
pub fn apply_glass(hwnd: HWND, mode: u8) {
    unsafe {
        let m = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
    }
    dwm_set(hwnd, 20, 1); // DWMWA_USE_IMMERSIVE_DARK_MODE
    dwm_set(hwnd, 33, 2); // DWMWA_WINDOW_CORNER_PREFERENCE = ROUND
    match mode {
        0 => {
            dwm_set(hwnd, 38, 1); // DWMWA_SYSTEMBACKDROP_TYPE = NONE
            // ACCENT_ENABLE_TRANSPARENTGRADIENT; cờ 2 = dùng màu riêng (ABGR), alpha 0 -> nhìn xuyên hoàn toàn
            set_accent(hwnd, 2, 2, 0x0000_0000);
        }
        1 => {
            dwm_set(hwnd, 38, 1);
            set_accent(hwnd, 3, 0, 0); // ACCENT_ENABLE_BLURBEHIND
        }
        _ => {
            set_accent(hwnd, 0, 0, 0);
            dwm_set(hwnd, 38, 3); // DWMSBT_TRANSIENTWINDOW (Acrylic)
        }
    }
}

/// Vẽ icon khay 32x32: vòng tròn xám + cung xanh.
pub fn make_tray_icon() -> HICON {
    const N: i32 = 32;
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: N,
                biHeight: -N,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        };
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (N * N) as usize);
        let (c, r_in, r_out) = (15.5f32, 9.0f32, 14.5f32);
        for y in 0..N {
            for x in 0..N {
                let (dx, dy) = (x as f32 - c, y as f32 - c);
                let d = (dx * dx + dy * dy).sqrt();
                let cov = ((d - r_in).min(r_out - d) + 0.5).clamp(0.0, 1.0);
                // góc tính từ đỉnh, theo chiều kim đồng hồ
                let ang = (dx.atan2(-dy).to_degrees() + 360.0) % 360.0;
                let (r, g, b, a) = if ang < 240.0 { (48u32, 209u32, 88u32, 255.0) } else { (255, 255, 255, 110.0) };
                let a = (a * cov) as u32;
                px[(y * N + x) as usize] = (a << 24) | (r << 16) | (g << 8) | b;
            }
        }
        let mask = CreateBitmap(N, N, 1, 1, None);
        let info = ICONINFO { fIcon: TRUE, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        CreateIconIndirect(&info).unwrap_or_default()
    }
}

// ───────────── Khởi động cùng Windows qua Task Scheduler (chạy quyền cao nhất, không hỏi UAC) ─────────────

fn schtasks(args: &[&str]) -> bool {
    Command::new("schtasks.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn startup_enabled() -> bool {
    schtasks(&["/Query", "/TN", TASK_NAME])
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn set_startup(enable: bool) {
    if !enable {
        schtasks(&["/Delete", "/TN", TASK_NAME, "/F"]);
        return;
    }
    let user = format!(
        "{}\\{}",
        std::env::var("USERDOMAIN").unwrap_or_default(),
        std::env::var("USERNAME").unwrap_or_default()
    );
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let (user, exe) = (xml_escape(&user), xml_escape(&exe));
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId><Delay>PT5S</Delay></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="Author"><Exec><Command>{exe}</Command></Exec></Actions>
</Task>"#
    );
    let path = std::env::temp_dir().join("TemperatureWidget_task.xml");
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    if std::fs::write(&path, bytes).is_ok() {
        let p = path.display().to_string();
        schtasks(&["/Create", "/TN", TASK_NAME, "/XML", &p, "/F"]);
        let _ = std::fs::remove_file(path);
    }
}
