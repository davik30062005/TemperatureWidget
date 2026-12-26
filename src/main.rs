#![windows_subsystem = "windows"]
//! Temperature Widget — widget nổi hiển thị nhiệt độ, công suất, tải CPU/GPU, RAM dạng vòng tròn.
//! Win32 + Direct2D thuần, không runtime nặng.

mod render;
mod dxgpu;
mod fps;
mod pdh;
mod sensors;
mod settings;
mod system;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::OnceLock;
use std::time::Instant;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use render::{Frame, Renderer, HISTORY};
use sensors::{Kind, Reading, Sensors, METRICS, METRIC_COUNT, M_CPU_TEMP, M_GPU_TEMP};
use settings::Settings;

pub const APP_NAME: &str = "Temperature Widget";
const CLASS: PCWSTR = w!("TemperatureWidgetWnd");
const WM_TRAY: u32 = WM_APP + 1;
const WM_INIT_SENSORS: u32 = WM_APP + 2;
const WM_MOUSELEAVE: u32 = 0x02A3;

const TIMER_READ: usize = 1;
const TIMER_ANIM: usize = 2;
const TIMER_SLIDER: usize = 3; // tự ẩn thanh trượt khi không dùng
const TIMER_HOVER: usize = 4; // thu biểu đồ khi chuột rời đi
const TIMER_WATCH: usize = 5; // dò nền phía sau + game toàn màn hình
const TIMER_FPS: usize = 6; // đọc FPS nhanh hơn các cảm biến khác
const FPS_INTERVAL_MS: u32 = 250;
/// Các chỉ số khác FPS hiện trung bình của chừng này lần đọc gần nhất (mỗi giây một lần) cho đỡ nhảy số
const SMOOTH: usize = 3;

// ID menu
const ID_TOPMOST: usize = 1;
const ID_GLASS: usize = 2; // 2..=4
const ID_SLIDER: usize = 10;
const ID_SLIDER_ALWAYS: usize = 11;
const ID_SCALE: usize = 20; // 20..=23
const ID_STARTUP: usize = 30;
const ID_AUTOINK: usize = 31;
const ID_ALERT: usize = 32;
const ID_CLICK: usize = 33;
const ID_FULLSCREEN: usize = 34;
const ID_TOGGLE_SHOW: usize = 40;
const ID_EXIT: usize = 41;
const ID_METRIC: usize = 50; // 50..57
const ID_ALERT_T: usize = 60; // 60..65
const ID_GPU: usize = 100; // 100+

const SCALES: [f32; 4] = [0.75, 1.0, 1.25, 1.5];
const ALERT_TEMPS: [f32; 6] = [70.0, 75.0, 80.0, 85.0, 90.0, 95.0];

/// Chạy thử không cần Admin, dùng file cài đặt riêng (để kiểm tra giao diện).
pub fn test_mode() -> bool {
    static T: OnceLock<bool> = OnceLock::new();
    *T.get_or_init(|| std::env::args().any(|a| a == "--test"))
}

fn arg_value(name: &str) -> Option<String> {
    std::env::args().find_map(|a| a.strip_prefix(&format!("{name}=")).map(str::to_string))
}

pub struct App {
    hwnd: HWND,
    settings: Settings,
    sensors: Option<Sensors>,
    /// Giá trị mục tiêu và giá trị đang hiển thị (để chạy hiệu ứng mượt)
    target: Reading,
    shown: [f32; METRIC_COUNT],
    maxes: [f32; METRIC_COUNT],
    history: Vec<VecDeque<f32>>,
    renderer: Renderer,
    tray_added: bool,
    taskbar_created: u32,
    slider: bool,
    dragging: bool,
    /// Chỉ số đang xem biểu đồ (khi rê chuột lên vòng)
    hover: Option<usize>,
    hover_pinned: bool,
    tracking: bool,
    /// Góc trên-trái người dùng đặt; cửa sổ giãn ra/thu lại quanh điểm này
    anchor: (i32, i32),
    ink: f32,
    ink_target: f32,
    /// Độ đậm đang hiển thị (chạy mượt dần về settings.opacity)
    op_shown: f32,
    knob_shown: f32,
    alert_on: bool,
    alert_notified: bool,
    t0: Instant,
    /// Đang tự ẩn vì có game/app toàn màn hình
    auto_hidden: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Chạy closure với App nếu đang không bị mượn (tránh panic khi wndproc bị gọi lồng nhau).
/// Không gọi API làm phát sinh message (SetWindowPos, ShowWindow…) bên trong closure.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| cell.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    // Bộ cài đặt gọi: tạo hoặc xóa task "khởi động cùng Windows" rồi thoát
    // Cú pháp: --install-startup [TÊN | MÁY\TÊN | SID]   hoặc   --remove-startup
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--install-startup" || a == "--remove-startup") {
        let ok = system::set_startup(args[i] == "--install-startup", args.get(i + 1).map(String::as_str));
        std::process::exit(if ok { 0 } else { 1 });
    }
    if !test_mode() {
        // Cần quyền Admin để đọc cảm biến CPU qua PawnIO
        if !system::is_elevated() {
            system::relaunch_as_admin();
            return;
        }
        // Chỉ một bản chạy
        if !system::single_instance() {
            unsafe {
                if let Ok(h) = FindWindowW(CLASS, None) {
                    let _ = ShowWindow(h, SW_SHOW);
                    let _ = SetForegroundWindow(h);
                }
            }
            return;
        }
    }

    let settings = Settings::load();
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
        let icon = system::make_tray_icon();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hIcon: icon,
            hIconSm: icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let mut ex = WS_EX_TOOLWINDOW;
        if settings.topmost {
            ex |= WS_EX_TOPMOST;
        }
        let title: Vec<u16> = APP_NAME.encode_utf16().chain([0]).collect();
        let hwnd = CreateWindowExW(ex, CLASS, PCWSTR(title.as_ptr()), WS_POPUP, 0, 0, 400, 156, None, None, hinst, None)
            .expect("CreateWindowExW");

        let renderer = Renderer::new().expect("Direct2D");
        let hover = arg_value("--graph").and_then(|v| v.parse::<usize>().ok()).filter(|&v| v < METRIC_COUNT);
        let app = App {
            hwnd,
            settings,
            sensors: None,
            target: [None; METRIC_COUNT],
            shown: [0.0; METRIC_COUNT],
            maxes: METRICS.map(|m| m.max),
            history: (0..METRIC_COUNT).map(|_| VecDeque::with_capacity(HISTORY)).collect(),
            renderer,
            tray_added: false,
            slider: false,
            dragging: false,
            hover,
            hover_pinned: hover.is_some(),
            tracking: false,
            anchor: (0, 0),
            ink: 0.0,
            ink_target: 0.0,
            op_shown: -1.0,
            knob_shown: -1.0,
            alert_on: false,
            alert_notified: false,
            t0: Instant::now(),
            auto_hidden: false,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
        };
        APP.with(|c| *c.borrow_mut() = Some(app));

        system::apply_glass(hwnd, with_app(|a| a.settings.glass).unwrap_or(0));
        apply_click_through(hwnd);
        restore_position(hwnd);
        // Cho phép app thường (không Admin) gửi thao tác cuộn chuột tới widget để chỉnh độ đậm
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_MOUSEWHEEL, MSGFLT_ALLOW, None);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        add_tray(hwnd);
        let _ = PostMessageW(hwnd, WM_INIT_SENSORS, WPARAM(0), LPARAM(0));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn scale_k(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0;
    dpi * with_app(|a| a.settings.scale).unwrap_or(1.0)
}

/// Kích thước cửa sổ (pixel): rộng theo số vòng, cao theo biểu đồ + thanh trượt.
fn window_size(hwnd: HWND) -> (i32, i32) {
    let k = scale_k(hwnd);
    let (n, graph, slider) = with_app(|a| (a.settings.rings.len(), a.hover.is_some(), a.slider)).unwrap_or((4, false, false));
    let w = render::base_w(n) * k;
    let h = render::total_h(graph, slider) * k;
    (w.round() as i32, h.round() as i32)
}

/// Lấy vị trí đã lưu (hoặc góc trên phải nếu chưa có / nằm ngoài màn hình).
fn restore_position(hwnd: HWND) {
    let pos = with_app(|a| (a.settings.x, a.settings.y)).unwrap_or((None, None));
    let (w, h) = window_size(hwnd);
    let anchor = unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        match pos {
            (Some(px), Some(py)) if px > vx - w / 2 && px < vx + vw - 40 && py >= vy - 10 && py < vy + vh - 40 => (px, py),
            _ => {
                let wa = system::work_area(hwnd);
                (wa.right - w - 24, wa.top + 24)
            }
        }
    };
    with_app(|a| a.anchor = anchor);
    let _ = h;
    relayout(hwnd);
}

/// Đặt lại kích thước theo nội dung, neo ở góc người dùng chọn; nếu giãn ra mà tràn màn hình thì đẩy vào trong.
fn relayout(hwnd: HWND) {
    let (w, h) = window_size(hwnd);
    let Some((mut x, mut y)) = with_app(|a| a.anchor) else { return };
    unsafe {
        let mon = MonitorFromPoint(POINT { x: x + w / 2, y: y + 10 }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let wa = mi.rcWork;
            if x + w > wa.right {
                x = (wa.right - w).max(wa.left);
            }
            if y + h > wa.bottom {
                y = (wa.bottom - h).max(wa.top);
            }
        }
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn add_tray(hwnd: HWND) {
    let mut nid = tray_data(hwnd);
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = system::make_tray_icon();
    copy_w(&mut nid.szTip, APP_NAME);
    let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
    with_app(|a| a.tray_added = ok);
}

fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

fn copy_w(dst: &mut [u16], text: &str) {
    let wide: Vec<u16> = text.encode_utf16().take(dst.len() - 1).collect();
    dst[..wide.len()].copy_from_slice(&wide);
    dst[wide.len()] = 0;
}

/// Thông báo Windows (bong bóng khay) khi quá nhiệt.
fn notify(hwnd: HWND, title: &str, text: &str) {
    if !with_app(|a| a.tray_added).unwrap_or(false) {
        return;
    }
    let mut nid = tray_data(hwnd);
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_WARNING;
    copy_w(&mut nid.szInfoTitle, title);
    copy_w(&mut nid.szInfo, text);
    unsafe { let _ = Shell_NotifyIconW(NIM_MODIFY, &nid); }
}

/// Đọc cảm biến, cập nhật mục tiêu, lịch sử, cảnh báo và bật hiệu ứng.
fn refresh(hwnd: HWND) {
    let out = with_app(|a| {
        let s = a.sensors.as_mut()?;
        let r = s.read();
        for id in 0..METRIC_COUNT {
            let mut show = r[id];
            if let Some(v) = r[id] {
                // Tự nới thang đo nếu vượt
                if v > a.maxes[id] {
                    a.maxes[id] = (v / 25.0).ceil() * 25.0;
                }
                let h = &mut a.history[id];
                if h.len() >= HISTORY {
                    h.pop_front();
                }
                h.push_back(v);
                if id != sensors::M_FPS {
                    show = Some(recent_mean(h));
                }
            }
            a.target[id] = show;
        }
        // Chú thích khay: các chỉ số đang hiện
        let tip: Vec<String> = a
            .settings
            .rings
            .iter()
            .map(|&id| format!("{} {}", short_name(id), render::fmt_value(a.target[id], METRICS[id].kind)))
            .collect();
        let tip = tip.join(" · ");

        // Cảnh báo quá nhiệt: dùng số đo thật, không chờ số trung bình
        let hot = [M_CPU_TEMP, M_GPU_TEMP].into_iter().filter_map(|id| r[id].map(|v| (id, v))).max_by(|x, y| x.1.total_cmp(&y.1));
        let th = a.settings.alert_temp;
        let mut toast = None;
        match hot {
            Some((id, v)) if a.settings.alert && v >= th => {
                a.alert_on = true;
                if !a.alert_notified {
                    a.alert_notified = true;
                    toast = Some(format!("{} đang {:.0}°C (ngưỡng {:.0}°C)", METRICS[id].name, v, th));
                }
            }
            Some((_, v)) => {
                a.alert_on = false;
                if v < th - 5.0 {
                    a.alert_notified = false; // hạ nhiệt rõ ràng rồi mới cho báo lại
                }
            }
            None => a.alert_on = false,
        }
        Some((tip, toast))
    })
    .flatten();

    if let Some((tip, toast)) = out {
        if with_app(|a| a.tray_added).unwrap_or(false) {
            let mut nid = tray_data(hwnd);
            nid.uFlags = NIF_TIP;
            copy_w(&mut nid.szTip, &tip);
            unsafe { let _ = Shell_NotifyIconW(NIM_MODIFY, &nid); }
        }
        if let Some(t) = toast {
            notify(hwnd, "Cảnh báo quá nhiệt", &t);
        }
    }
    unsafe {
        SetTimer(hwnd, TIMER_ANIM, 16, None);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

/// Trung bình `SMOOTH` lần đọc gần nhất (ít hơn khi mới chạy).
fn recent_mean(h: &VecDeque<f32>) -> f32 {
    let n = h.len().clamp(1, SMOOTH);
    h.iter().rev().take(n).sum::<f32>() / n as f32
}

fn short_name(id: usize) -> String {
    let m = &METRICS[id];
    match m.kind {
        Kind::Temp => format!("{} nhiệt", m.caption),
        Kind::Power => format!("{} điện", m.caption),
        Kind::Load => format!("{} tải", m.caption),
        Kind::Ram => "RAM".into(),
        Kind::Fps => "FPS".into(),
    }
}

/// Mỗi khung hình: tiến giá trị hiển thị về mục tiêu. Trả về true nếu cần vẽ tiếp.
fn animate() -> bool {
    with_app(|a| {
        let mut moving = false;
        for i in 0..METRIC_COUNT {
            let t = a.target[i].unwrap_or(0.0);
            let d = t - a.shown[i];
            // FPS bám sát giá trị thật (~0,1s); các chỉ số khác trôi êm hơn
            let f = if i == sensors::M_FPS { 0.45 } else { 0.16 };
            if d.abs() > 0.05 {
                a.shown[i] += d * f;
                moving = true;
            } else {
                a.shown[i] = t;
            }
        }
        let d = a.ink_target - a.ink;
        if d.abs() > 0.01 {
            a.ink += d * 0.12;
            moving = true;
        } else {
            a.ink = a.ink_target;
        }
        let target = a.settings.opacity;
        if a.op_shown < 0.0 {
            a.op_shown = target;
            a.knob_shown = target;
        }
        // Nền chuyển chậm, êm (~0,5s); núm trượt nhanh hơn để vẫn bám tay
        if a.dragging {
            a.knob_shown = target; // đang kéo: núm dính chặt con trỏ
        }
        for (v, f) in [(&mut a.op_shown, 0.10f32), (&mut a.knob_shown, 0.38)] {
            let d = target - *v;
            if d.abs() > 0.001 {
                *v += d * f;
                moving = true;
            } else {
                *v = target;
            }
        }
        moving || a.alert_on
    })
    .unwrap_or(false)
}

fn paint(hwnd: HWND) {
    let k = scale_k(hwnd);
    with_app(|a| {
        let mut values = [(None, None); METRIC_COUNT];
        for i in 0..METRIC_COUNT {
            values[i] = (a.target[i].map(|_| a.shown[i]), a.target[i]);
        }
        let alert = if a.alert_on {
            let t = a.t0.elapsed().as_secs_f32();
            0.5 + 0.5 * (t * std::f32::consts::TAU / 1.4).sin()
        } else {
            0.0
        };
        let rings = a.settings.rings.clone();
        let frame = Frame {
            k,
            rings: &rings,
            values,
            maxes: a.maxes,
            opacity: if a.op_shown < 0.0 { a.settings.opacity } else { a.op_shown },
            knob: if a.dragging || a.knob_shown < 0.0 { a.settings.opacity } else { a.knob_shown },
            glass: a.settings.glass,
            ink: if a.settings.auto_ink { a.ink } else { 0.0 },
            alert,
            slider: a.slider,
            graph: a.hover.map(|id| (id, &a.history[id])),
        };
        a.renderer.draw(hwnd, &frame);
    });
    unsafe { let _ = ValidateRect(hwnd, None); }
}

/// Hiện / ẩn thanh trượt độ đậm ở đáy widget (cửa sổ cao thêm).
fn show_slider(hwnd: HWND, on: bool) {
    let always = with_app(|a| a.settings.slider_always).unwrap_or(false);
    if !on && always {
        return; // chế độ luôn hiện thanh độ đậm
    }
    let changed = with_app(|a| std::mem::replace(&mut a.slider, on) != on).unwrap_or(false);
    unsafe {
        if on && always {
            let _ = KillTimer(hwnd, TIMER_SLIDER);
        } else if on {
            SetTimer(hwnd, TIMER_SLIDER, 4000, None); // gọi lại = đặt lại hẹn giờ tự ẩn
        } else {
            let _ = KillTimer(hwnd, TIMER_SLIDER);
        }
    }
    if changed {
        relayout(hwnd);
    }
}

fn set_hover(hwnd: HWND, id: Option<usize>) {
    let changed = with_app(|a| {
        if a.hover_pinned {
            return false;
        }
        std::mem::replace(&mut a.hover, id) != id
    })
    .unwrap_or(false);
    if changed {
        relayout(hwnd);
    }
}

/// Toạ độ chuột (pixel trong cửa sổ) -> toạ độ gốc.
fn to_base(hwnd: HWND, lp: LPARAM) -> (f32, f32) {
    let x = (lp.0 & 0xFFFF) as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
    let k = scale_k(hwnd);
    (x / k, y / k)
}

fn in_slider(bx: f32, by: f32) -> bool {
    with_app(|a| {
        let n = a.settings.rings.len();
        let cy = render::slider_cy(a.hover.is_some());
        let (x0, x1) = render::slider_x(n);
        a.slider && (cy - 18.0..=cy + 18.0).contains(&by) && (x0 - 24.0..=x1 + 24.0).contains(&bx)
    })
    .unwrap_or(false)
}

fn slider_value(bx: f32) -> f32 {
    let n = with_app(|a| a.settings.rings.len()).unwrap_or(4);
    let (x0, x1) = render::slider_x(n);
    (bx - x0) / (x1 - x0)
}

fn set_opacity(hwnd: HWND, v: f32, save: bool) {
    with_app(|a| {
        a.settings.opacity = v.clamp(0.0, 1.0);
        if save {
            a.settings.save();
        }
    });
    if save {
        update_ink(hwnd); // dò nền tốn công: chỉ làm khi thả tay, không làm mỗi lần di chuột
    }
    unsafe { let _ = InvalidateRect(hwnd, None, false); SetTimer(hwnd, TIMER_ANIM, 16, None); }
}

// ───────────── Chuột xuyên qua ─────────────

fn apply_click_through(hwnd: HWND) {
    let on = with_app(|a| a.settings.click_through).unwrap_or(false);
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let flags = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
        let new = if on { ex | flags } else { ex & !flags };
        if new != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new as isize);
            if on {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            }
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

// ───────────── Chữ tự đổi màu theo độ sáng nền ─────────────

/// Độ sáng trung bình (0..1) của dải màn hình bao quanh widget.
fn backdrop_luma(hwnd: HWND) -> Option<f32> {
    unsafe {
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return None;
        }
        let m = mi.rcMonitor;
        let pad = 14;
        let (x0, y0) = ((r.left - pad).max(m.left), (r.top - pad).max(m.top));
        let (x1, y1) = ((r.right + pad).min(m.right), (r.bottom + pad).min(m.bottom));
        let (w, h) = (x1 - x0, y1 - y0);
        if w <= 0 || h <= 0 {
            return None;
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(screen);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut result = None;
        if let Ok(bmp) = CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(mem, bmp);
            if BitBlt(mem, 0, 0, w, h, screen, x0, y0, SRCCOPY).is_ok() {
                let px = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize);
                let (mut sum, mut cnt) = (0f32, 0u32);
                // Chỉ lấy mẫu dải viền bên ngoài cửa sổ (phía sau widget là chính nó)
                for y in (0..h).step_by(3) {
                    for x in (0..w).step_by(3) {
                        let (sx, sy) = (x0 + x, y0 + y);
                        if sx >= r.left && sx < r.right && sy >= r.top && sy < r.bottom {
                            continue;
                        }
                        let p = px[(y * w + x) as usize];
                        let (rr, gg, bb) = (((p >> 16) & 0xFF) as f32, ((p >> 8) & 0xFF) as f32, (p & 0xFF) as f32);
                        sum += (0.2126 * rr + 0.7152 * gg + 0.0722 * bb) / 255.0;
                        cnt += 1;
                    }
                }
                if cnt > 0 {
                    result = Some(sum / cnt as f32);
                }
            }
            SelectObject(mem, old);
            let _ = DeleteObject(bmp);
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        result
    }
}

fn update_ink(hwnd: HWND) {
    if !with_app(|a| a.settings.auto_ink).unwrap_or(false) {
        return;
    }
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return;
    }
    let Some(luma) = backdrop_luma(hwnd) else { return };
    let start = with_app(|a| {
        // Độ sáng thực sau lớp phủ xanh đêm
        let cover = 0.93 * a.settings.opacity.clamp(0.0, 1.0).powf(1.3);
        let eff = luma * (1.0 - cover) + 0.06 * cover;
        let old = a.ink_target;
        if eff > 0.60 {
            a.ink_target = 1.0;
        } else if eff < 0.48 {
            a.ink_target = 0.0;
        }
        old != a.ink_target
    })
    .unwrap_or(false);
    if start {
        unsafe { SetTimer(hwnd, TIMER_ANIM, 16, None); }
    }
}

// ───────────── Tự ẩn khi có game / app toàn màn hình ─────────────

fn fullscreen_active(hwnd: HWND) -> bool {
    unsafe {
        if let Ok(state) = SHQueryUserNotificationState() {
            if state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE {
                return true;
            }
        }
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == hwnd {
            return false;
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(fg, &mut cls) as usize;
        let cls = String::from_utf16_lossy(&cls[..n]);
        if matches!(cls.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        if mon != MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) {
            return false;
        }
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut r = RECT::default();
        if !GetMonitorInfoW(mon, &mut mi).as_bool() || GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        let m = mi.rcMonitor;
        r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }
}

fn check_fullscreen(hwnd: HWND) {
    let Some((enabled, hidden)) = with_app(|a| (a.settings.hide_fullscreen, a.auto_hidden)) else { return };
    let fs = enabled && fullscreen_active(hwnd);
    unsafe {
        if fs && !hidden && IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_HIDE);
            with_app(|a| a.auto_hidden = true);
        } else if !fs && hidden {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            with_app(|a| a.auto_hidden = false);
        }
    }
}

// ───────────── Menu ─────────────

fn show_menu(hwnd: HWND) {
    let Some((s, gpus, visible, status)) = with_app(|a| {
        let gpus = a.sensors.as_ref().map(|s| (s.gpu_names(), s.gpu_index)).unwrap_or_default();
        let status = a.sensors.as_ref().map(|s| s.cpu_status()).unwrap_or_default();
        (a.settings.clone(), gpus, unsafe { IsWindowVisible(a.hwnd) }.as_bool(), status)
    }) else {
        return;
    };
    let startup = system::startup_enabled();

    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let chk = |b: bool| if b { MF_CHECKED } else { MF_UNCHECKED };
        let add = |menu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, text: &str| {
            let t: Vec<u16> = text.encode_utf16().chain([0]).collect();
            let _ = AppendMenuW(menu, MF_STRING | flags, id, PCWSTR(t.as_ptr()));
        };
        let sub = |menu: HMENU, child: HMENU, text: &str| {
            let t: Vec<u16> = text.encode_utf16().chain([0]).collect();
            let _ = AppendMenuW(menu, MF_POPUP, child.0 as usize, PCWSTR(t.as_ptr()));
        };
        let sep = |menu: HMENU| {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        };

        if !status.is_empty() {
            add(m, MF_GRAYED, 0, &status); // nguồn đọc cảm biến CPU, để dễ tìm lỗi
            sep(m);
        }
        add(m, MF_STRING, ID_TOGGLE_SHOW, if visible { "Ẩn widget" } else { "Hiện widget" });
        sep(m);
        if let Ok(g) = CreatePopupMenu() {
            for id in sensors::DISPLAY_ORDER {
                add(g, chk(s.rings.contains(&id)), ID_METRIC + id, METRICS[id].name);
            }
            sub(m, g, "Thông số hiển thị");
        }
        if let Ok(g) = CreatePopupMenu() {
            let (names, idx) = &gpus;
            if names.is_empty() {
                add(g, MF_GRAYED, 0, "(không tìm thấy GPU)");
            }
            for (i, n) in names.iter().enumerate() {
                add(g, chk(i == *idx), ID_GPU + i, n);
            }
            sub(m, g, "Chọn card đồ họa");
        }
        if let Ok(g) = CreatePopupMenu() {
            add(g, chk(s.alert), ID_ALERT, "Bật cảnh báo (viền đỏ + thông báo)");
            sep(g);
            for (i, t) in ALERT_TEMPS.iter().enumerate() {
                let flags = chk((s.alert_temp - t).abs() < 0.1) | if s.alert { MF_ENABLED } else { MF_GRAYED };
                add(g, flags, ID_ALERT_T + i, &format!("Ngưỡng {t:.0}°C"));
            }
            sub(m, g, "Cảnh báo quá nhiệt");
        }
        sep(m);
        if let Ok(g) = CreatePopupMenu() {
            for (i, n) in ["Trong suốt (liquid glass)", "Kính mờ", "Acrylic Windows 11"].iter().enumerate() {
                add(g, chk(s.glass as usize == i), ID_GLASS + i, n);
            }
            sub(m, g, "Kiểu kính");
        }
        add(m, chk(s.slider_always), ID_SLIDER_ALWAYS, "Luôn hiện thanh chỉnh độ đậm");
        if !s.slider_always {
            add(m, MF_STRING, ID_SLIDER, "Chỉnh độ đậm nền… (hoặc cuộn chuột trên widget)");
        }
        add(m, chk(s.auto_ink), ID_AUTOINK, "Chữ tự đổi màu theo nền sáng/tối");
        if let Ok(g) = CreatePopupMenu() {
            for (i, sc) in SCALES.iter().enumerate() {
                add(g, chk((s.scale - sc).abs() < 0.01), ID_SCALE + i, &format!("{:.0}%", sc * 100.0));
            }
            sub(m, g, "Kích thước");
        }
        sep(m);
        add(m, chk(s.topmost), ID_TOPMOST, "Ghim lên trên cùng");
        add(m, chk(s.click_through), ID_CLICK, "Chuột bấm xuyên qua widget (tắt lại ở icon khay)");
        add(m, chk(s.hide_fullscreen), ID_FULLSCREEN, "Tự ẩn khi chơi game / xem toàn màn hình");
        add(m, chk(startup), ID_STARTUP, "Khởi động cùng Windows");
        sep(m);
        add(m, MF_STRING, ID_EXIT, "Thoát");

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, None).0 as usize;
        let _ = DestroyMenu(m);
        if cmd != 0 {
            on_command(hwnd, cmd, startup);
        }
    }
}

fn toggle(hwnd: HWND, f: impl FnOnce(&mut Settings)) {
    with_app(|a| {
        f(&mut a.settings);
        a.settings.save();
    });
    unsafe { let _ = InvalidateRect(hwnd, None, false); }
}

fn on_command(hwnd: HWND, cmd: usize, startup: bool) {
    unsafe {
        match cmd {
            ID_TOGGLE_SHOW => {
                if IsWindowVisible(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                } else {
                    with_app(|a| a.auto_hidden = false);
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
            ID_TOPMOST => {
                let mut on = false;
                toggle(hwnd, |s| {
                    s.topmost = !s.topmost;
                    on = s.topmost;
                });
                let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
                let _ = SetWindowPos(hwnd, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            c if (ID_GLASS..ID_GLASS + 3).contains(&c) => {
                let mode = (c - ID_GLASS) as u8;
                toggle(hwnd, |s| s.glass = mode);
                system::apply_glass(hwnd, mode);
            }
            ID_SLIDER => show_slider(hwnd, true),
            ID_SLIDER_ALWAYS => {
                toggle(hwnd, |s| s.slider_always = !s.slider_always);
                show_slider(hwnd, true); // bật: hiện luôn; tắt: tự ẩn sau 4 giây
            }
            ID_AUTOINK => {
                toggle(hwnd, |s| s.auto_ink = !s.auto_ink);
                update_ink(hwnd);
            }
            ID_ALERT => toggle(hwnd, |s| s.alert = !s.alert),
            c if (ID_ALERT_T..ID_ALERT_T + ALERT_TEMPS.len()).contains(&c) => {
                toggle(hwnd, |s| s.alert_temp = ALERT_TEMPS[c - ID_ALERT_T]);
                with_app(|a| a.alert_notified = false);
            }
            ID_CLICK => {
                toggle(hwnd, |s| s.click_through = !s.click_through);
                apply_click_through(hwnd);
            }
            ID_FULLSCREEN => {
                toggle(hwnd, |s| s.hide_fullscreen = !s.hide_fullscreen);
                check_fullscreen(hwnd);
            }
            c if (ID_METRIC..ID_METRIC + METRIC_COUNT).contains(&c) => {
                let id = c - ID_METRIC;
                toggle(hwnd, |s| {
                    if let Some(p) = s.rings.iter().position(|&r| r == id) {
                        if s.rings.len() > 1 {
                            s.rings.remove(p);
                        }
                    } else {
                        s.rings.push(id);
                        sensors::sort_rings(&mut s.rings);
                    }
                });
                with_app(|a| {
                    if a.hover.is_some_and(|h| !a.settings.rings.contains(&h)) {
                        a.hover = None;
                    }
                });
                relayout(hwnd); // cửa sổ tự giãn/co theo số vòng
                if id == sensors::M_FPS {
                    let on = with_app(|a| {
                        let on = a.settings.rings.contains(&sensors::M_FPS);
                        if on {
                            // Muốn thấy FPS khi chơi thì widget phải nổi trên game và không tự ẩn
                            a.settings.topmost = true;
                            a.settings.hide_fullscreen = false;
                            a.settings.save();
                        }
                        on
                    })
                    .unwrap_or(false);
                    sync_fps(hwnd);
                    if on {
                        let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                        if with_app(|a| a.auto_hidden).unwrap_or(false) {
                            with_app(|a| a.auto_hidden = false);
                            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        }
                    }
                }
            }
            c if (ID_SCALE..ID_SCALE + SCALES.len()).contains(&c) => {
                toggle(hwnd, |s| s.scale = SCALES[c - ID_SCALE]);
                relayout(hwnd);
            }
            ID_STARTUP => {
                system::set_startup(!startup, None);
            }
            ID_EXIT => {
                let _ = DestroyWindow(hwnd);
            }
            c if c >= ID_GPU => {
                with_app(|a| {
                    if let Some(s) = a.sensors.as_mut() {
                        s.gpu_index = c - ID_GPU;
                        a.settings.gpu = s.gpu_names().get(s.gpu_index).cloned();
                        a.settings.save();
                    }
                    for id in [sensors::M_GPU_TEMP, sensors::M_GPU_POWER, sensors::M_GPU_LOAD] {
                        a.maxes[id] = METRICS[id].max;
                        a.history[id].clear();
                    }
                });
                refresh(hwnd);
            }
            _ => {}
        }
    }
}

/// Bật bộ đếm FPS khi vòng FPS đang hiện, tắt khi không (để không tốn tài nguyên).
fn sync_fps(hwnd: HWND) {
    with_app(|a| {
        let on = a.settings.rings.contains(&sensors::M_FPS);
        if let Some(s) = a.sensors.as_mut() {
            s.set_fps(on, hwnd);
        }
    });
    let running = with_app(|a| a.sensors.as_ref().is_some_and(|s| s.fps_on())).unwrap_or(false);
    unsafe {
        if running {
            SetTimer(hwnd, TIMER_FPS, FPS_INTERVAL_MS, None);
        } else {
            let _ = KillTimer(hwnd, TIMER_FPS);
        }
    }
}

/// Cập nhật riêng FPS giữa hai lần đọc cảm biến (lịch sử vẫn ghi mỗi giây trong `refresh`).
fn refresh_fps(hwnd: HWND) {
    let changed = with_app(|a| {
        let v = a.sensors.as_mut()?.read_fps();
        let id = sensors::M_FPS;
        if let Some(v) = v {
            if v > a.maxes[id] {
                a.maxes[id] = (v / 25.0).ceil() * 25.0;
            }
        }
        let changed = a.target[id] != v;
        a.target[id] = v;
        Some(changed)
    })
    .flatten()
    .unwrap_or(false);
    if changed {
        unsafe {
            SetTimer(hwnd, TIMER_ANIM, 16, None);
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

/// Hít vào mép màn hình khi thả gần (giống sticky note) rồi lưu vị trí.
fn snap_and_save(hwnd: HWND) {
    unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        let wa = system::work_area(hwnd);
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let snap = 18 * dpi / 96;
        let gap = 12 * dpi / 96;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let (mut x, mut y) = (r.left, r.top);
        if (x - wa.left).abs() < snap { x = wa.left + gap; }
        if (y - wa.top).abs() < snap { y = wa.top + gap; }
        if (wa.right - (x + w)).abs() < snap { x = wa.right - w - gap; }
        if (wa.bottom - (y + h)).abs() < snap { y = wa.bottom - h - gap; }
        if (x, y) != (r.left, r.top) {
            let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        with_app(|a| {
            a.anchor = (x, y);
            a.settings.x = Some(x);
            a.settings.y = Some(y);
            a.settings.save();
        });
    }
    update_ink(hwnd);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            with_app(|a| a.renderer.resize(lp.0 as u32 & 0xFFFF, (lp.0 as u32 >> 16) & 0xFFFF));
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            with_app(|a| a.anchor = (r.left, r.top));
            relayout(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (bx, by) = to_base(hwnd, lp);
            if in_slider(bx, by) {
                with_app(|a| a.dragging = true);
                SetCapture(hwnd);
                set_opacity(hwnd, slider_value(bx), false);
                show_slider(hwnd, true);
                return LRESULT(0);
            }
            // Kéo thả cửa sổ bằng cơ chế kéo thanh tiêu đề của Windows
            let _ = ReleaseCapture();
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(0));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (bx, by) = to_base(hwnd, lp);
            if with_app(|a| a.dragging).unwrap_or(false) {
                set_opacity(hwnd, slider_value(bx), false);
                paint(hwnd); // vẽ ngay theo tay, không chờ hàng đợi WM_PAINT
                return LRESULT(0);
            }
            if !with_app(|a| std::mem::replace(&mut a.tracking, true)).unwrap_or(true) {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
            let _ = KillTimer(hwnd, TIMER_HOVER);
            // Rê lên vòng nào thì hiện biểu đồ 5 phút của vòng đó
            let id = with_app(|a| render::ring_at(a.settings.rings.len(), bx, by).map(|i| a.settings.rings[i])).flatten();
            if id.is_some() {
                set_hover(hwnd, id);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_app(|a| a.tracking = false);
            SetTimer(hwnd, TIMER_HOVER, 450, None);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if with_app(|a| std::mem::replace(&mut a.dragging, false)).unwrap_or(false) {
                let _ = ReleaseCapture();
                let v = with_app(|a| a.settings.opacity).unwrap_or(0.35);
                set_opacity(hwnd, v, true);
                show_slider(hwnd, true);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            // Cuộn chuột trên widget = chỉnh độ đậm
            let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
            let v = with_app(|a| a.settings.opacity).unwrap_or(0.35) + delta * 0.03;
            set_opacity(hwnd, v, true);
            show_slider(hwnd, true);
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            snap_and_save(hwnd);
            LRESULT(0)
        }
        WM_NCRBUTTONUP | WM_RBUTTONUP => {
            show_menu(hwnd);
            LRESULT(0)
        }
        WM_TRAY => {
            match (lp.0 as u32) & 0xFFFF {
                WM_LBUTTONUP => {
                    with_app(|a| a.auto_hidden = false);
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                }
                WM_RBUTTONUP => show_menu(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_INIT_SENSORS => {
            let s = Sensors::new();
            with_app(move |a| {
                let mut s = s;
                if let Some(name) = &a.settings.gpu {
                    if let Some(i) = s.gpu_names().iter().position(|n| n == name) {
                        s.gpu_index = i;
                    }
                }
                if let Some(i) = arg_value("--gpu").and_then(|v| v.parse::<usize>().ok()) {
                    s.gpu_index = i; // chọn GPU khi chạy thử
                }
                a.sensors = Some(s);
            });
            sync_fps(hwnd);
            refresh(hwnd);
            SetTimer(hwnd, TIMER_READ, 1000, None);
            SetTimer(hwnd, TIMER_WATCH, 1500, None);
            update_ink(hwnd);
            if with_app(|a| a.settings.slider_always).unwrap_or(false) || std::env::args().any(|a| a == "--slider") {
                show_slider(hwnd, true);
                let _ = KillTimer(hwnd, TIMER_SLIDER);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_READ => refresh(hwnd),
                TIMER_FPS => refresh_fps(hwnd),
                TIMER_SLIDER => {
                    if !with_app(|a| a.dragging).unwrap_or(false) {
                        show_slider(hwnd, false);
                    }
                }
                TIMER_HOVER => {
                    let _ = KillTimer(hwnd, TIMER_HOVER);
                    set_hover(hwnd, None);
                }
                TIMER_WATCH => {
                    check_fullscreen(hwnd);
                    update_ink(hwnd);
                }
                TIMER_ANIM => {
                    if !animate() {
                        let _ = KillTimer(hwnd, TIMER_ANIM);
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // Alt+F4 chỉ ẩn, giống sticky note. Thoát hẳn từ menu.
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            let nid = tray_data(hwnd);
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            if msg != 0 && Some(msg) == with_app(|a| a.taskbar_created) {
                add_tray(hwnd); // Explorer khởi động lại -> thêm lại icon khay
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_value_is_the_mean_of_the_last_readings() {
        assert_eq!(recent_mean(&VecDeque::from([10.0])), 10.0);
        assert_eq!(recent_mean(&VecDeque::from([10.0, 20.0])), 15.0);
        assert_eq!(recent_mean(&VecDeque::from([99.0, 10.0, 20.0, 60.0])), 30.0);
    }
}
