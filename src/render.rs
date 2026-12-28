//! Vẽ widget bằng Direct2D + DirectWrite. Toạ độ vẽ theo đơn vị gốc (DIP ở tỉ lệ 100%),
//! được nhân hệ số k = DPI * tỉ lệ người dùng.

use std::collections::VecDeque;
use windows::core::{w, Result};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use crate::sensors::{Kind, METRICS, METRIC_COUNT, M_GPU_TEMP};

pub const RING: f32 = 78.0;
pub const COL_W: f32 = 82.0;
pub const GAP: f32 = 18.0;
pub const LEFT: f32 = 24.0;
pub const TOP: f32 = 20.0;
/// Chiều cao phần vòng tròn + số
pub const BASE_H: f32 = 156.0;
/// Chiều cao thêm khi hiện biểu đồ mini
pub const GRAPH_H: f32 = 92.0;
/// Chiều cao thêm khi hiện thanh trượt độ đậm
pub const SLIDER_H: f32 = 40.0;
/// Số mẫu lịch sử (1 mẫu/giây = 5 phút)
pub const HISTORY: usize = 300;

/// Chiều rộng widget theo số vòng đang hiện -> cửa sổ tự giãn/co.
pub fn base_w(n: usize) -> f32 {
    let n = n.max(1) as f32;
    (LEFT * 2.0 + n * COL_W + (n - 1.0) * GAP).max(250.0)
}

fn content_x0(n: usize) -> f32 {
    let n1 = n.max(1) as f32;
    let used = LEFT * 2.0 + n1 * COL_W + (n1 - 1.0) * GAP;
    LEFT + (base_w(n) - used) / 2.0
}

pub fn total_h(graph: bool, slider: bool) -> f32 {
    BASE_H + if graph { GRAPH_H } else { 0.0 } + if slider { SLIDER_H } else { 0.0 }
}

pub fn slider_x(n: usize) -> (f32, f32) {
    (66.0, base_w(n) - 66.0)
}

pub fn slider_cy(graph: bool) -> f32 {
    BASE_H + if graph { GRAPH_H } else { 0.0 } + 12.0
}

/// Vòng tròn nào (thứ tự trong danh sách) đang ở dưới toạ độ (bx, by)
pub fn ring_at(n: usize, bx: f32, by: f32) -> Option<usize> {
    if !(TOP - 6.0..=TOP + RING + 40.0).contains(&by) {
        return None;
    }
    let x00 = content_x0(n);
    (0..n).find(|&i| {
        let x0 = x00 + i as f32 * (COL_W + GAP);
        (x0 - GAP / 2.0..=x0 + COL_W + GAP / 2.0).contains(&bx)
    })
}

pub struct Frame<'a> {
    pub k: f32,
    pub rings: &'a [usize],
    /// (giá trị đang chạy hiệu ứng cho vòng, giá trị thật cho chữ) theo id chỉ số
    pub values: [(Option<f32>, Option<f32>); METRIC_COUNT],
    pub maxes: [f32; METRIC_COUNT],
    pub opacity: f32,
    /// Vị trí núm thanh trượt (giá trị đích, núm bám tay ngay)
    pub knob: f32,
    pub glass: u8,
    /// 0 = chữ trắng, 1 = chữ tối (nền phía sau sáng)
    pub ink: f32,
    /// 0..1 cường độ viền đỏ cảnh báo
    pub alert: f32,
    pub slider: bool,
    /// Biểu đồ: (id chỉ số, lịch sử)
    pub graph: Option<(usize, &'a VecDeque<f32>)>,
}

pub struct Renderer {
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    round: ID2D1StrokeStyle,
    icons: [ID2D1PathGeometry; 6],
    value_fmt: IDWriteTextFormat,
    caption_fmt: IDWriteTextFormat,
    small_fmt: IDWriteTextFormat,
}

pub fn color(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}

fn mix(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: a.a + (b.a - a.a) * t }
}

fn pt(x: f32, y: f32) -> D2D_POINT_2F {
    D2D_POINT_2F { x, y }
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

fn rr(l: f32, t: f32, r: f32, b: f32, rad: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: rect(l, t, r, b), radiusX: rad, radiusY: rad }
}

fn mat(k: f32, ox: f32, oy: f32) -> Matrix3x2 {
    Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: ox, M32: oy }
}

/// Đường gấp khúc (khung 24x24): `figures` = danh sách (điểm, đóng hình?)
unsafe fn poly(f: &ID2D1Factory, figures: &[(&[(f32, f32)], bool)]) -> Result<ID2D1PathGeometry> {
    let g = f.CreatePathGeometry()?;
    let s = g.Open()?;
    for (pts, closed) in figures {
        s.BeginFigure(pt(pts[0].0, pts[0].1), D2D1_FIGURE_BEGIN_HOLLOW);
        for p in &pts[1..] {
            s.AddLine(pt(p.0, p.1));
        }
        s.EndFigure(if *closed { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
    }
    s.Close()?;
    Ok(g)
}

impl Renderer {
    pub fn new() -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let round = factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )?;

            // Nhiệt kế
            let thermo = factory.CreatePathGeometry()?;
            {
                let s = thermo.Open()?;
                s.BeginFigure(pt(10.0, 13.6), D2D1_FIGURE_BEGIN_HOLLOW);
                s.AddLine(pt(10.0, 5.0));
                s.AddArc(&D2D1_ARC_SEGMENT {
                    point: pt(14.0, 5.0),
                    size: D2D_SIZE_F { width: 2.0, height: 2.0 },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
                s.AddLine(pt(14.0, 13.6));
                s.AddArc(&D2D1_ARC_SEGMENT {
                    point: pt(10.0, 13.6),
                    size: D2D_SIZE_F { width: 4.0, height: 4.0 },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_LARGE,
                });
                s.EndFigure(D2D1_FIGURE_END_CLOSED);
                s.BeginFigure(pt(12.0, 9.0), D2D1_FIGURE_BEGIN_HOLLOW);
                s.AddLine(pt(12.0, 16.0));
                s.EndFigure(D2D1_FIGURE_END_OPEN);
                s.Close()?;
            }
            // Card đồ họa hai quạt (nhiệt GPU)
            let gpu_card = factory.CreatePathGeometry()?;
            {
                let s = gpu_card.Open()?;
                let lines: [&[(f32, f32)]; 3] = [
                    &[(1.5, 4.0), (1.5, 20.0)],
                    &[(1.5, 6.0), (22.5, 6.0), (22.5, 17.0), (1.5, 17.0)],
                    &[(5.0, 17.0), (5.0, 19.5), (12.0, 19.5), (12.0, 17.0)],
                ];
                for pts in lines {
                    s.BeginFigure(pt(pts[0].0, pts[0].1), D2D1_FIGURE_BEGIN_HOLLOW);
                    for p in &pts[1..] {
                        s.AddLine(pt(p.0, p.1));
                    }
                    s.EndFigure(D2D1_FIGURE_END_OPEN);
                }
                let (cy, rad) = (11.5, 2.8);
                for cx in [8.0, 16.5] {
                    // Mỗi quạt là hai nửa đường tròn
                    s.BeginFigure(pt(cx - rad, cy), D2D1_FIGURE_BEGIN_HOLLOW);
                    for x in [cx + rad, cx - rad] {
                        s.AddArc(&D2D1_ARC_SEGMENT {
                            point: pt(x, cy),
                            size: D2D_SIZE_F { width: rad, height: rad },
                            rotationAngle: 0.0,
                            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                            arcSize: D2D1_ARC_SIZE_SMALL,
                        });
                    }
                    s.EndFigure(D2D1_FIGURE_END_CLOSED);
                }
                s.Close()?;
            }
            // Tia sét (công suất)
            let bolt = poly(&factory, &[(&[(13.0, 2.0), (4.5, 13.5), (11.0, 13.5), (10.0, 22.0), (19.5, 10.0), (13.0, 10.0)], true)])?;
            // Nhịp hoạt động (tải)
            let pulse = poly(&factory, &[(&[(2.0, 13.0), (7.0, 13.0), (9.5, 6.0), (14.0, 19.0), (16.5, 11.0), (22.0, 11.0)], false)])?;
            // Đồng hồ tốc độ (FPS)
            let gauge = poly(&factory, &[
                (&[(3.5, 17.0), (3.2, 13.5), (4.4, 9.8), (6.9, 6.9), (10.2, 5.2), (13.8, 5.2), (17.1, 6.9), (19.6, 9.8), (20.8, 13.5), (20.5, 17.0)], false),
                (&[(12.0, 15.5), (16.0, 9.5)], false),
            ])?;
            // Thanh RAM
            let ram = poly(&factory, &[
                (&[(3.0, 7.0), (21.0, 7.0), (21.0, 15.0), (3.0, 15.0)], true),
                (&[(7.0, 15.0), (7.0, 18.5)], false),
                (&[(12.0, 15.0), (12.0, 18.5)], false),
                (&[(17.0, 15.0), (17.0, 18.5)], false),
                (&[(7.0, 10.0), (10.0, 10.0), (10.0, 12.0), (7.0, 12.0)], true),
                (&[(14.0, 10.0), (17.0, 10.0), (17.0, 12.0), (14.0, 12.0)], true),
            ])?;

            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mk = |size: f32, weight: DWRITE_FONT_WEIGHT| {
                dw.CreateTextFormat(w!("Segoe UI Variable Display"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("vi-vn"))
            };
            let value_fmt = mk(22.0, DWRITE_FONT_WEIGHT_NORMAL)?;
            let caption_fmt = mk(9.75, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
            let small_fmt = mk(11.0, DWRITE_FONT_WEIGHT_NORMAL)?;
            for f in [&value_fmt, &caption_fmt] {
                f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            }
            small_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

            Ok(Self { factory, target: None, round, icons: [thermo, bolt, pulse, ram, gauge, gpu_card], value_fmt, caption_fmt, small_fmt })
        }
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if let Some(t) = &self.target {
            unsafe {
                let _ = t.Resize(&D2D_SIZE_U { width: w, height: h });
            }
        }
    }

    fn ensure_target(&mut self, hwnd: HWND) -> Result<ID2D1HwndRenderTarget> {
        if let Some(t) = &self.target {
            return Ok(t.clone());
        }
        unsafe {
            let mut rc = Default::default();
            GetClientRect(hwnd, &mut rc)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U { width: (rc.right - rc.left) as u32, height: (rc.bottom - rc.top) as u32 },
                presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            };
            let t = self.factory.CreateHwndRenderTarget(&props, &hprops)?;
            t.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            t.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            self.target = Some(t.clone());
            Ok(t)
        }
    }

    pub fn draw(&mut self, hwnd: HWND, f: &Frame) {
        let Ok(t) = self.ensure_target(hwnd) else { return };
        // Bảo đảm bề mặt vẽ khớp kích thước cửa sổ (cửa sổ giãn/co theo số vòng, biểu đồ, thanh trượt)
        unsafe {
            let mut rc = Default::default();
            if GetClientRect(hwnd, &mut rc).is_ok() {
                let (w, h) = ((rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32);
                let s = t.GetPixelSize();
                if (s.width, s.height) != (w, h) {
                    let _ = t.Resize(&D2D_SIZE_U { width: w, height: h });
                }
            }
        }
        if unsafe { self.draw_inner(&t, f) }.is_err() {
            self.target = None; // D2DERR_RECREATE_TARGET -> tạo lại lần sau
        }
    }

    unsafe fn draw_inner(&self, t: &ID2D1HwndRenderTarget, f: &Frame) -> Result<()> {
        let k = f.k;
        let n = f.rings.len();
        let bw = base_w(n);
        let bh = total_h(f.graph.is_some(), f.slider);
        t.BeginDraw();
        t.SetTransform(&mat(k, 0.0, 0.0));
        t.Clear(Some(&color(0, 0, 0, 0.0)));

        // ── Lớp phủ nền: nội suy theo thanh trượt (0 = trong hẳn, 1 = gần như che kín) ──
        let ((t0, t1), (b0, b1)) = match f.glass {
            0 => ((0.0, 0.94), (0.0, 0.92)),
            1 => ((0.02, 0.94), (0.01, 0.92)),
            _ => ((0.03, 0.96), (0.01, 0.94)),
        };
        let op = f.opacity.clamp(0.0, 1.0);
        let curve = op.powf(1.3); // chỉnh mịn hơn ở mức thấp
        let (a_top, a_bot) = (t0 + (t1 - t0) * curve, b0 + (b1 - b0) * curve);
        let full = rect(0.0, 0.0, bw, bh);
        let bg = self.linear(t, pt(0.0, 0.0), pt(bw * 0.4, bh), &[
            (0.0, color(0x1E, 0x3A, 0x8A, a_top)),
            (1.0, color(0x0A, 0x14, 0x40, a_bot)),
        ])?;
        t.FillRectangle(&full, &bg);

        let shine = self.linear(t, pt(0.0, 0.0), pt(0.0, bh), &[
            (0.0, color(255, 255, 255, 0.16)),
            (0.35, color(255, 255, 255, 0.04)),
            (0.6, color(255, 255, 255, 0.0)),
            (1.0, color(255, 255, 255, 0.06)),
        ])?;
        t.FillRectangle(&full, &shine);

        // Viền kính: sáng ở góc trên-trái và dưới-phải
        let edge = self.linear(t, pt(0.0, 0.0), pt(bw, bh), &[
            (0.0, color(255, 255, 255, 0.70)),
            (0.18, color(255, 255, 255, 0.22)),
            (0.5, color(255, 255, 255, 0.06)),
            (0.82, color(255, 255, 255, 0.20)),
            (1.0, color(255, 255, 255, 0.55)),
        ])?;
        t.DrawRoundedRectangle(&rr(0.6, 0.6, bw - 0.6, bh - 0.6, 8.0), &edge, 1.2, &self.round);
        let inner = self.linear(t, pt(0.0, 0.0), pt(bw, bh), &[
            (0.0, color(255, 255, 255, 0.18)),
            (0.5, color(255, 255, 255, 0.0)),
            (1.0, color(255, 255, 255, 0.12)),
        ])?;
        t.DrawRoundedRectangle(&rr(2.5, 2.5, bw - 2.5, bh - 2.5, 6.5), &inner, 3.0, &self.round);

        // Cảnh báo quá nhiệt: viền đỏ nhấp nháy
        if f.alert > 0.01 {
            let red = t.CreateSolidColorBrush(&color(0xFF, 0x45, 0x3A, 0.35 + 0.6 * f.alert), None)?;
            t.DrawRoundedRectangle(&rr(1.5, 1.5, bw - 1.5, bh - 1.5, 7.5), &red, 3.0, &self.round);
        }

        // ── Màu "mực": trắng trên nền tối, xám đậm trên nền sáng ──
        let ink = f.ink.clamp(0.0, 1.0);
        let fg = mix(color(255, 255, 255, 1.0), color(0x1C, 0x1C, 0x1E, 1.0), ink);
        let fg_dim = mix(color(255, 255, 255, 0.72), color(0x1C, 0x1C, 0x1E, 0.72), ink);
        let track_c = mix(color(255, 255, 255, 0.22), color(0, 0, 0, 0.16), ink);
        let shadow_a = (0.12 + 0.25 * (1.0 - op)) * (1.0 - ink);
        let white = t.CreateSolidColorBrush(&fg, None)?;
        let dim = t.CreateSolidColorBrush(&fg_dim, None)?;
        let track = t.CreateSolidColorBrush(&track_c, None)?;
        let shadow = t.CreateSolidColorBrush(&color(0, 0, 0, shadow_a), None)?;
        let off = |r: D2D_RECT_F| rect(r.left, r.top + 1.0, r.right, r.bottom + 1.0);

        let th = RING * 0.105;
        let r = RING / 2.0 - th / 2.0;
        let x00 = content_x0(n);
        for (i, &id) in f.rings.iter().enumerate() {
            let m = &METRICS[id];
            let col_x = x00 + i as f32 * (COL_W + GAP);
            let cx = col_x + COL_W / 2.0;
            let cy = TOP + RING / 2.0;
            let hovered = f.graph.map(|g| g.0) == Some(id);

            t.DrawEllipse(&D2D1_ELLIPSE { point: pt(cx, cy), radiusX: r, radiusY: r }, &track, th, &self.round);
            if let (Some(v), _) = f.values[id] {
                let frac = (v / f.maxes[id]).clamp(0.0, 1.0);
                if frac > 0.003 {
                    let brush = t.CreateSolidColorBrush(&ring_color(frac, m.kind), None)?;
                    if frac >= 0.999 {
                        t.DrawEllipse(&D2D1_ELLIPSE { point: pt(cx, cy), radiusX: r, radiusY: r }, &brush, th, &self.round);
                    } else {
                        let arc = self.arc(cx, cy, r, frac * 360.0)?;
                        t.DrawGeometry(&arc, &brush, th, &self.round);
                    }
                }
            }
            if hovered {
                // Vòng sáng mảnh quanh vòng đang xem biểu đồ
                t.DrawEllipse(&D2D1_ELLIPSE { point: pt(cx, cy), radiusX: r + th * 0.9, radiusY: r + th * 0.9 }, &dim, 1.0, &self.round);
            }

            // Icon giữa vòng
            let icon = match m.kind {
                // Nhiệt GPU dùng hình card đồ họa để không lẫn với nhiệt CPU
                Kind::Temp if id == M_GPU_TEMP => &self.icons[5],
                Kind::Temp => &self.icons[0],
                Kind::Power => &self.icons[1],
                Kind::Load => &self.icons[2],
                Kind::Ram => &self.icons[3],
                Kind::Fps => &self.icons[4],
            };
            let s = RING * 0.34 / 24.0;
            let (ox, oy) = (cx - 12.0 * s, cy - 12.0 * s - RING * 0.07);
            t.SetTransform(&mat(s * k, ox * k, oy * k));
            t.DrawGeometry(icon, &white, (RING * 0.022) / s, &self.round);
            t.SetTransform(&mat(k, 0.0, 0.0));

            let cap: Vec<u16> = m.caption.encode_utf16().collect();
            let cr = rect(cx - 30.0, cy + RING * 0.12, cx + 30.0, cy + RING * 0.12 + 14.0);
            t.DrawText(&cap, &self.caption_fmt, &cr, &dim, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);

            let txt: Vec<u16> = fmt_value(f.values[id].1, m.kind).encode_utf16().collect();
            let vr = rect(col_x - 10.0, TOP + RING + 6.0, col_x + COL_W + 10.0, TOP + RING + 38.0);
            t.DrawText(&txt, &self.value_fmt, &off(vr), &shadow, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
            t.DrawText(&txt, &self.value_fmt, &vr, &white, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
        }

        if let Some((id, hist)) = f.graph {
            self.draw_graph(t, bw, id, hist, f.maxes[id], &white, &dim)?;
        }
        if f.slider {
            self.draw_slider(t, n, f.graph.is_some(), f.knob.clamp(0.0, 1.0))?;
        }

        t.EndDraw(None, None)
    }

    /// Biểu đồ lịch sử 5 phút của một chỉ số
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_graph(
        &self, t: &ID2D1HwndRenderTarget, bw: f32, id: usize, hist: &VecDeque<f32>, max: f32,
        fg: &ID2D1SolidColorBrush, dim: &ID2D1SolidColorBrush,
    ) -> Result<()> {
        let m = &METRICS[id];
        let (x0, x1) = (20.0, bw - 20.0);
        let (y0, y1) = (BASE_H - 4.0, BASE_H + GRAPH_H - 8.0);
        let panel = t.CreateSolidColorBrush(&color(0, 0, 0, 0.22), None)?;
        t.FillRoundedRectangle(&rr(x0, y0, x1, y1, 10.0), &panel);

        let title = if hist.is_empty() {
            format!("{} — đang thu thập…", m.name)
        } else {
            let lo = hist.iter().cloned().fold(f32::MAX, f32::min);
            let hi = hist.iter().cloned().fold(f32::MIN, f32::max);
            format!("{} · 5 phút   thấp {} · cao {}", m.name, fmt_value(Some(lo), m.kind), fmt_value(Some(hi), m.kind))
        };
        let title: Vec<u16> = title.encode_utf16().collect();
        t.DrawText(&title, &self.small_fmt, &rect(x0 + 12.0, y0 + 4.0, x1 - 12.0, y0 + 22.0), fg, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);

        if hist.len() >= 2 {
            let (gx0, gx1, gy0, gy1) = (x0 + 12.0, x1 - 12.0, y0 + 26.0, y1 - 8.0);
            let step = (gx1 - gx0) / (HISTORY as f32 - 1.0);
            let start = gx1 - step * (hist.len() as f32 - 1.0);
            let y_of = |v: f32| gy1 - (v / max).clamp(0.0, 1.0) * (gy1 - gy0);

            let line = self.factory.CreatePathGeometry()?;
            let area = self.factory.CreatePathGeometry()?;
            {
                let s = line.Open()?;
                let a = area.Open()?;
                for (i, v) in hist.iter().enumerate() {
                    let p = pt(start + i as f32 * step, y_of(*v));
                    if i == 0 {
                        s.BeginFigure(p, D2D1_FIGURE_BEGIN_HOLLOW);
                        a.BeginFigure(pt(p.x, gy1), D2D1_FIGURE_BEGIN_FILLED);
                        a.AddLine(p);
                    } else {
                        s.AddLine(p);
                        a.AddLine(p);
                    }
                }
                a.AddLine(pt(gx1, gy1));
                s.EndFigure(D2D1_FIGURE_END_OPEN);
                a.EndFigure(D2D1_FIGURE_END_CLOSED);
                s.Close()?;
                a.Close()?;
            }
            let c = ring_color((hist.back().copied().unwrap_or(0.0) / max).clamp(0.0, 1.0), m.kind);
            let fill = self.linear(t, pt(0.0, gy0), pt(0.0, gy1), &[
                (0.0, D2D1_COLOR_F { a: 0.40, ..c }),
                (1.0, D2D1_COLOR_F { a: 0.02, ..c }),
            ])?;
            let mid = (gy0 + gy1) / 2.0;
            t.DrawLine(pt(gx0, mid), pt(gx1, mid), dim, 0.5, &self.round);
            t.FillGeometry(&area, &fill, None);
            let stroke = t.CreateSolidColorBrush(&c, None)?;
            t.DrawGeometry(&line, &stroke, 1.6, &self.round);
        }
        Ok(())
    }

    /// Thanh trượt độ đậm kiểu iOS: icon trong | rãnh + núm | icon đậm
    unsafe fn draw_slider(&self, t: &ID2D1HwndRenderTarget, n: usize, graph: bool, op: f32) -> Result<()> {
        let bw = base_w(n);
        let cy = slider_cy(graph);
        let (sx0, sx1) = slider_x(n);
        let bar = t.CreateSolidColorBrush(&color(0, 0, 0, 0.28), None)?;
        let track = t.CreateSolidColorBrush(&color(255, 255, 255, 0.22), None)?;
        let fill = t.CreateSolidColorBrush(&color(255, 255, 255, 0.55), None)?;
        let white = t.CreateSolidColorBrush(&color(255, 255, 255, 1.0), None)?;
        let icon = t.CreateSolidColorBrush(&color(255, 255, 255, 0.85), None)?;

        t.FillRoundedRectangle(&rr(20.0, cy - 17.0, bw - 20.0, cy + 17.0, 17.0), &bar);
        t.DrawRoundedRectangle(&rr(30.0, cy - 7.0, 43.0, cy + 4.0, 3.0), &icon, 1.3, &self.round);
        t.DrawRoundedRectangle(&rr(34.0, cy - 4.0, 47.0, cy + 7.0, 3.0), &icon, 1.3, &self.round);
        let rx = bw - 47.0;
        t.FillRoundedRectangle(&rr(rx, cy - 7.0, rx + 13.0, cy + 4.0, 3.0), &track);
        t.FillRoundedRectangle(&rr(rx + 4.0, cy - 4.0, rx + 17.0, cy + 7.0, 3.0), &icon);

        t.FillRoundedRectangle(&rr(sx0, cy - 3.0, sx1, cy + 3.0, 3.0), &track);
        let kx = sx0 + (sx1 - sx0) * op;
        t.FillRoundedRectangle(&rr(sx0, cy - 3.0, kx, cy + 3.0, 3.0), &fill);
        t.FillRoundedRectangle(&rr(kx - 17.0, cy - 11.0, kx + 17.0, cy + 11.0, 11.0), &white);
        Ok(())
    }

    unsafe fn linear(&self, t: &ID2D1HwndRenderTarget, a: D2D_POINT_2F, b: D2D_POINT_2F, stops: &[(f32, D2D1_COLOR_F)]) -> Result<ID2D1LinearGradientBrush> {
        let stops: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|(p, c)| D2D1_GRADIENT_STOP { position: *p, color: *c }).collect();
        let coll = t.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        t.CreateLinearGradientBrush(&D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: a, endPoint: b }, None, &coll)
    }

    /// Cung bắt đầu từ đỉnh, chạy theo chiều kim đồng hồ.
    unsafe fn arc(&self, cx: f32, cy: f32, r: f32, sweep: f32) -> Result<ID2D1PathGeometry> {
        let p = |deg: f32| {
            let a = (deg - 90.0).to_radians();
            pt(cx + r * a.cos(), cy + r * a.sin())
        };
        let g = self.factory.CreatePathGeometry()?;
        let s = g.Open()?;
        s.BeginFigure(p(0.0), D2D1_FIGURE_BEGIN_HOLLOW);
        s.AddArc(&D2D1_ARC_SEGMENT {
            point: p(sweep),
            size: D2D_SIZE_F { width: r, height: r },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if sweep > 180.0 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
        });
        s.EndFigure(D2D1_FIGURE_END_OPEN);
        s.Close()?;
        Ok(g)
    }
}

pub fn fmt_value(v: Option<f32>, kind: Kind) -> String {
    match v {
        None => "--".into(),
        Some(v) => match kind {
            Kind::Temp => format!("{v:.0}°"),
            Kind::Power => format!("{v:.0}W"),
            Kind::Load | Kind::Ram => format!("{v:.0}%"),
            Kind::Fps => format!("{v:.0}"),
        },
    }
}

/// Nhiệt: xanh → vàng → cam → đỏ. Công suất: vàng → cam → đỏ. Tải/RAM: xanh dương → tím → hồng.
fn ring_color(frac: f32, kind: Kind) -> D2D1_COLOR_F {
    const T: [(f32, [u8; 3]); 5] = [
        (0.00, [0x30, 0xD1, 0x58]), (0.55, [0x30, 0xD1, 0x58]),
        (0.72, [0xFF, 0xD6, 0x0A]), (0.86, [0xFF, 0x9F, 0x0A]), (1.00, [0xFF, 0x45, 0x3A]),
    ];
    const P: [(f32, [u8; 3]); 4] = [
        (0.00, [0xFF, 0xD6, 0x0A]), (0.65, [0xFF, 0xD6, 0x0A]),
        (0.85, [0xFF, 0x9F, 0x0A]), (1.00, [0xFF, 0x45, 0x3A]),
    ];
    const L: [(f32, [u8; 3]); 4] = [
        (0.00, [0x64, 0xD2, 0xFF]), (0.50, [0x0A, 0x84, 0xFF]),
        (0.80, [0xBF, 0x5A, 0xF2]), (1.00, [0xFF, 0x37, 0x5F]),
    ];
    // FPS: thấp = đỏ, vừa = vàng, cao = xanh
    const F: [(f32, [u8; 3]); 4] = [
        (0.00, [0xFF, 0x45, 0x3A]), (0.25, [0xFF, 0x9F, 0x0A]),
        (0.45, [0xFF, 0xD6, 0x0A]), (0.60, [0x30, 0xD1, 0x58]),
    ];
    let stops: &[(f32, [u8; 3])] = match kind {
        Kind::Fps => &F,
        Kind::Temp => &T,
        Kind::Power => &P,
        Kind::Load | Kind::Ram => &L,
    };
    for w in stops.windows(2) {
        let ((a0, c0), (a1, c1)) = (w[0], w[1]);
        if frac <= a1 {
            let k = if a1 > a0 { (frac - a0) / (a1 - a0) } else { 0.0 };
            let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * k) / 255.0;
            return D2D1_COLOR_F { r: lerp(c0[0], c1[0]), g: lerp(c0[1], c1[1]), b: lerp(c0[2], c1[2]), a: 1.0 };
        }
    }
    let c = stops[stops.len() - 1].1;
    color(c[0], c[1], c[2], 1.0)
}
