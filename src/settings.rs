//! Lưu cài đặt dạng key=value đơn giản ở %APPDATA%\NhietDoWidget\settings.ini

use std::fs;
use std::path::PathBuf;

use crate::sensors::{self, METRIC_COUNT};

#[derive(Clone, Debug)]
pub struct Settings {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub topmost: bool,
    pub scale: f32,
    /// Độ đậm lớp phủ nền, 0.0 = trong hẳn .. 1.0 = che kín
    pub opacity: f32,
    /// 0 = trong suốt (không mờ), 1 = kính mờ (blur), 2 = acrylic Windows 11
    pub glass: u8,
    pub gpu: Option<String>,
    /// Các vòng đang hiện (id chỉ số, theo thứ tự)
    pub rings: Vec<usize>,
    /// Chữ tự đổi màu theo độ sáng nền phía sau
    pub auto_ink: bool,
    /// Cảnh báo khi nhiệt CPU/GPU >= alert_temp
    pub alert: bool,
    pub alert_temp: f32,
    /// Chuột bấm xuyên qua widget
    pub click_through: bool,
    /// Tự ẩn khi có app/game toàn màn hình
    pub hide_fullscreen: bool,
    /// Luôn hiện thanh chỉnh độ đậm ở đáy widget
    pub slider_always: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            topmost: false,
            scale: 1.0,
            opacity: 0.35,
            glass: 0,
            gpu: None,
            rings: vec![0, 1, 2, 3],
            auto_ink: true,
            alert: true,
            alert_temp: 85.0,
            click_through: false,
            hide_fullscreen: true,
            slider_always: true,
        }
    }
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")?;
    let file = if crate::test_mode() { "settings-test.ini" } else { "settings.ini" };
    Some(PathBuf::from(base).join("TemperatureWidget").join(file))
}

/// Cài đặt của bản cũ (tên NhietDoWidget) để chuyển sang
fn old_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("NhietDoWidget").join("settings.ini"))
}

impl Settings {
    pub fn load() -> Self {
        let mut s = Settings::default();
        let Some(p) = path() else { return s };
        let text = fs::read_to_string(&p).or_else(|e| match old_path() {
            Some(o) if !crate::test_mode() => fs::read_to_string(o),
            _ => Err(e),
        });
        let Ok(text) = text else { return s };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            let b = v == "1";
            match k.trim() {
                "x" => s.x = v.parse().ok(),
                "y" => s.y = v.parse().ok(),
                "topmost" => s.topmost = b,
                "scale" => s.scale = v.parse().unwrap_or(1.0f32).clamp(0.5, 2.0),
                "opacity" => s.opacity = v.parse().unwrap_or(0.35f32).clamp(0.0, 1.0),
                "glass" => s.glass = v.parse().unwrap_or(0).min(2),
                "gpu" if !v.is_empty() => s.gpu = Some(v.to_string()),
                "rings" => {
                    let mut r: Vec<usize> = v.split(',').filter_map(|x| x.trim().parse().ok()).filter(|&x| x < METRIC_COUNT).collect();
                    sensors::sort_rings(&mut r);
                    if !r.is_empty() {
                        s.rings = r;
                    }
                }
                "auto_ink" => s.auto_ink = b,
                "alert" => s.alert = b,
                "alert_temp" => s.alert_temp = v.parse().unwrap_or(85.0f32).clamp(40.0, 110.0),
                "click_through" => s.click_through = b,
                "hide_fullscreen" => s.hide_fullscreen = b,
                "slider_always" => s.slider_always = b,
                _ => {}
            }
        }
        s
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Some(dir) = p.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let mut out = String::new();
        if let Some(x) = self.x { out += &format!("x={x}\n"); }
        if let Some(y) = self.y { out += &format!("y={y}\n"); }
        out += &format!("topmost={}\n", self.topmost as u8);
        out += &format!("scale={}\n", self.scale);
        out += &format!("opacity={:.2}\n", self.opacity);
        out += &format!("glass={}\n", self.glass);
        if let Some(g) = &self.gpu { out += &format!("gpu={g}\n"); }
        let rings: Vec<String> = self.rings.iter().map(|r| r.to_string()).collect();
        out += &format!("rings={}\n", rings.join(","));
        out += &format!("auto_ink={}\n", self.auto_ink as u8);
        out += &format!("alert={}\n", self.alert as u8);
        out += &format!("alert_temp={}\n", self.alert_temp);
        out += &format!("click_through={}\n", self.click_through as u8);
        out += &format!("hide_fullscreen={}\n", self.hide_fullscreen as u8);
        out += &format!("slider_always={}\n", self.slider_always as u8);
        let _ = fs::write(p, out);
    }
}
