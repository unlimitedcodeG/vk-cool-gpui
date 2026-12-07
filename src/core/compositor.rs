use crate::display_geometry::{self, Orientation};
use crate::telemetry::TelemetrySnapshot;
use crate::usb_display::{FRAME_HEIGHT, FRAME_WIDTH};
use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use image::codecs::gif::GifDecoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, DynamicImage, ImageDecoder, Limits};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const PIXEL_COUNT: usize = (FRAME_WIDTH * FRAME_HEIGHT) as usize;
const CANCELLED_ERR: &str = "媒体解码已取消";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Builtin,
    Image,
    Gif,
    Video,
}
#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VideoDecoder {
    #[default]
    Ffmpeg,
    WindowsNative,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BuiltinTheme {
    #[default]
    Glacier,
    Daylight,
    Sky,
    Mint,
    Aurora,
    Precision,
}

impl BuiltinTheme {
    pub fn is_light(self) -> bool {
        matches!(
            self,
            Self::Glacier | Self::Daylight | Self::Sky | Self::Mint
        )
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(default)]
pub struct MediaConfig {
    pub media_kind: MediaKind,
    pub builtin_theme: BuiltinTheme,
    pub media_path: Option<String>,
}
impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            media_kind: MediaKind::Builtin,
            builtin_theme: BuiltinTheme::Glacier,
            media_path: None,
        }
    }
}
impl MediaConfig {
    pub fn normalize(&mut self) {
        match self.media_path.as_deref() {
            Some(path) if !path.trim().is_empty() => self.media_kind = detect_media_kind(path),
            _ => {
                self.media_kind = MediaKind::Builtin;
                self.media_path = None;
            }
        }
    }
    pub fn restore_missing_file(&mut self) {
        if self
            .media_path
            .as_ref()
            .is_some_and(|path| !Path::new(path).exists())
        {
            self.media_kind = MediaKind::Builtin;
            self.media_path = None;
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(default)]
pub struct DisplayConfig {
    pub video_decoder: VideoDecoder,
    pub ffmpeg_path: Option<String>,
    pub media_kind: MediaKind,
    pub builtin_theme: BuiltinTheme,
    pub media_path: Option<String>,
    pub fps: u32, // 0 = Static, 15, 24, 30
    pub brightness: u8,
    pub pushing: bool,
    pub swap_rb: bool,
    pub show_cpu_temp: bool,
    pub show_cpu_usage: bool,
    pub show_cpu_power: bool,
    pub show_cpu_freq: bool,
    pub show_gpu_temp: bool,
    pub show_gpu_usage: bool,
    pub show_gpu_power: bool,
    pub show_gpu_freq: bool,
    pub show_ram_usage: bool,
    pub show_clock: bool,
    pub screen_orientations: BTreeMap<String, Orientation>,
    pub screen_media: BTreeMap<String, MediaConfig>,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            video_decoder: VideoDecoder::Ffmpeg,
            ffmpeg_path: None,
            media_kind: MediaKind::Builtin,
            builtin_theme: BuiltinTheme::Glacier,
            media_path: None,
            fps: 24,
            brightness: 88,
            pushing: true,
            swap_rb: true,
            show_cpu_temp: true,
            show_cpu_usage: true,
            show_cpu_power: false,
            show_cpu_freq: false,
            show_gpu_temp: true,
            show_gpu_usage: false,
            show_gpu_power: false,
            show_gpu_freq: false,
            show_ram_usage: false,
            show_clock: true,
            screen_orientations: BTreeMap::new(),
            screen_media: BTreeMap::new(),
        }
    }
}

impl DisplayConfig {
    pub fn media_for(&self, id: &str) -> MediaConfig {
        self.screen_media
            .get(id)
            .cloned()
            .unwrap_or_else(|| MediaConfig {
                media_kind: self.media_kind.clone(),
                builtin_theme: self.builtin_theme,
                media_path: self.media_path.clone(),
            })
    }
    pub fn normalize_media(&mut self) {
        let mut legacy = self.media_for("");
        legacy.normalize();
        self.media_kind = legacy.media_kind;
        self.builtin_theme = legacy.builtin_theme;
        self.media_path = legacy.media_path;
        for media in self.screen_media.values_mut() {
            media.normalize();
        }
    }
    pub fn restore_missing_media(&mut self) {
        if self
            .media_path
            .as_ref()
            .is_some_and(|path| !Path::new(path).exists())
        {
            self.media_kind = MediaKind::Builtin;
            self.media_path = None;
        }
        for media in self.screen_media.values_mut() {
            media.restore_missing_file();
        }
    }
}

/// Pre-decoded native-size RGB565 frames (two bytes per pixel).
pub struct DecodedMedia {
    pub width: u32,
    pub height: u32,
    pub frames_rgb565: Vec<Vec<u16>>,
}

pub struct FrameCompositor {
    pub width: u32,
    pub height: u32,
    last_swap_rb: bool,
    hud_cache: Option<(u16, BuiltinTheme, bool, TelemetrySnapshot)>,
    hud_ops: Vec<crate::native_renderer::PaintOp>,
    frames_rgb565: Vec<Vec<u16>>,
    frame_index: usize,
    font: Option<FontArc>,
    /// Reusable working RGB565 pixel buffer (zero per-frame heap allocation)
    work_pixels: Vec<u16>,
    /// Reusable native-size RGB565 byte buffer
    out_bytes: Vec<u8>,
}

impl FrameCompositor {
    pub fn new(initial_theme: &BuiltinTheme, width: u32, height: u32) -> Self {
        let font = load_system_font();
        let frames = vec![builtin_for_size(initial_theme, width, height)];
        Self {
            width,
            height,
            last_swap_rb: false,
            hud_cache: None,
            hud_ops: Vec::new(),
            frames_rgb565: frames,
            frame_index: 0,
            font,
            work_pixels: vec![0u16; (width * height) as usize],
            out_bytes: vec![0u8; (width * height * 2) as usize],
        }
    }

    pub fn replace_media(&mut self, decoded: DecodedMedia) {
        assert_eq!((decoded.width, decoded.height), (self.width, self.height));
        self.frames_rgb565 = decoded.frames_rgb565;
        self.frame_index = 0;
    }

    pub fn frame_count(&self) -> usize {
        self.frames_rgb565.len()
    }
    pub fn hud_cache_storage_bytes(&self) -> usize {
        self.hud_ops.capacity() * std::mem::size_of::<crate::native_renderer::PaintOp>()
    }

    /// Preview the composed native frame, preserving its aspect ratio. The
    /// binary packet starts with little-endian u32 width and height.
    pub fn current_preview(&self) -> Vec<u8> {
        let scale = (640.0 / self.width.max(self.height) as f32).min(1.0);
        let width = (self.width as f32 * scale).round().max(1.0) as u32;
        let height = (self.height as f32 * scale).round().max(1.0) as u32;
        let mut out = Vec::with_capacity(8 + (width * height * 4) as usize);
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        for y in 0..height {
            for x in 0..width {
                let at = (((y * self.height / height) * self.width + x * self.width / width) * 2)
                    as usize;
                let pixel = u16::from_le_bytes([self.out_bytes[at], self.out_bytes[at + 1]]);
                let (r, g, b) = (
                    ((pixel >> 11) & 31) as u8,
                    ((pixel >> 5) & 63) as u8,
                    (pixel & 31) as u8,
                );
                let (r, b) = if self.last_swap_rb { (b, r) } else { (r, b) };
                out.extend_from_slice(&[
                    (r << 3) | (r >> 2),
                    (g << 2) | (g >> 4),
                    (b << 3) | (b >> 2),
                    255,
                ]);
            }
        }
        out
    }

    /// Compose next frame directly in RGB565 with zero per-frame allocations and integer LUT brightness.
    pub fn render_next_rgb565(
        &mut self,
        cfg: &DisplayConfig,
        telemetry: &TelemetrySnapshot,
        advance_frame: bool,
    ) -> &[u8] {
        if self.frames_rgb565.is_empty() {
            self.frames_rgb565 = vec![builtin_for_size(
                &cfg.builtin_theme,
                self.width,
                self.height,
            )];
        }
        if advance_frame && self.frames_rgb565.len() > 1 {
            self.frame_index = (self.frame_index + 1) % self.frames_rgb565.len();
        } else if self.frame_index >= self.frames_rgb565.len() {
            self.frame_index = 0;
        }

        let src = &self.frames_rgb565[self.frame_index];
        self.work_pixels.copy_from_slice(src);

        let is_light_hud = cfg.media_kind == MediaKind::Builtin && cfg.builtin_theme.is_light();
        self.draw_hud(cfg, telemetry, is_light_hud);

        // Apply brightness + optional RB channel swap via precomputed integer LUT (zero float ops per pixel)
        let b = cfg.brightness.min(100) as u32;
        let mut r_lut = [0u16; 32];
        let mut g_lut = [0u16; 64];
        let mut b_lut = [0u16; 32];
        for i in 0..32 {
            r_lut[i] = ((i as u32 * b + 50) / 100).min(31) as u16;
            b_lut[i] = r_lut[i];
        }
        for (i, slot) in g_lut.iter_mut().enumerate() {
            *slot = ((i as u32 * b + 50) / 100).min(63) as u16;
        }

        if cfg.swap_rb {
            for (i, &px) in self.work_pixels.iter().enumerate() {
                let r = r_lut[((px >> 11) & 0x1F) as usize];
                let g = g_lut[((px >> 5) & 0x3F) as usize];
                let bl = b_lut[(px & 0x1F) as usize];
                let out_px = (bl << 11) | (g << 5) | r;
                let bytes = out_px.to_le_bytes();
                self.out_bytes[i * 2] = bytes[0];
                self.out_bytes[i * 2 + 1] = bytes[1];
            }
        } else if cfg.brightness >= 100 {
            for (i, &px) in self.work_pixels.iter().enumerate() {
                let bytes = px.to_le_bytes();
                self.out_bytes[i * 2] = bytes[0];
                self.out_bytes[i * 2 + 1] = bytes[1];
            }
        } else {
            for (i, &px) in self.work_pixels.iter().enumerate() {
                let r = r_lut[((px >> 11) & 0x1F) as usize];
                let g = g_lut[((px >> 5) & 0x3F) as usize];
                let bl = b_lut[(px & 0x1F) as usize];
                let out_px = (r << 11) | (g << 5) | bl;
                let bytes = out_px.to_le_bytes();
                self.out_bytes[i * 2] = bytes[0];
                self.out_bytes[i * 2 + 1] = bytes[1];
            }
        }

        self.last_swap_rb = cfg.swap_rb;
        &self.out_bytes
    }

    fn draw_hud(&mut self, cfg: &DisplayConfig, t: &TelemetrySnapshot, light_mode: bool) {
        if (self.width, self.height) != (480, 480) {
            let flags = [
                cfg.show_cpu_temp,
                cfg.show_cpu_usage,
                cfg.show_cpu_power,
                cfg.show_cpu_freq,
                cfg.show_gpu_temp,
                cfg.show_gpu_usage,
                cfg.show_gpu_power,
                cfg.show_gpu_freq,
                cfg.show_ram_usage,
                cfg.show_clock,
            ]
            .iter()
            .enumerate()
            .fold(0u16, |bits, (i, on)| bits | ((*on as u16) << i));
            let builtin = cfg.media_kind == MediaKind::Builtin;
            let valid = self
                .hud_cache
                .as_ref()
                .is_some_and(|(f, theme, b, cached_t)| {
                    *f == flags && *theme == cfg.builtin_theme && *b == builtin && cached_t == t
                });
            if valid {
                crate::native_renderer::replay(&mut self.work_pixels, &self.hud_ops);
            } else {
                self.hud_ops.clear();
                crate::native_renderer::record_hud(
                    &mut self.work_pixels,
                    self.width,
                    self.height,
                    self.font.as_ref(),
                    cfg,
                    t,
                    &mut self.hud_ops,
                );
                self.hud_cache = Some((flags, cfg.builtin_theme, builtin, t.clone()));
            }
            return;
        }
        let Some(font) = self.font.clone() else {
            return;
        };

        let (pill_bg, cpu_col, gpu_col, ram_col, sub_col, clock_col) = if light_mode {
            (
                [255u8, 255, 255, 218],
                [2u8, 132, 199, 255],  // Sky 600
                [5u8, 150, 105, 255],  // Emerald 600
                [99u8, 102, 241, 255], // Indigo 500
                [51u8, 65, 85, 255],   // Slate 700
                [15u8, 23, 42, 255],   // Slate 900
            )
        } else {
            (
                [10u8, 15, 26, 194],
                [56u8, 189, 248, 255],  // Sky 400
                [52u8, 211, 153, 255],  // Emerald 400
                [167u8, 139, 250, 255], // Violet 400
                [203u8, 213, 225, 255], // Slate 300
                [248u8, 250, 252, 255], // Slate 50
            )
        };

        // Top-left: adaptive CPU pill (1-line or compact 2-line when power/freq enabled)
        let mut cpu_l1 = Vec::new();
        if cfg.show_cpu_temp {
            cpu_l1.push(
                t.cpu_temp
                    .map(|v| format!("{v}°C"))
                    .unwrap_or_else(|| "--°C".to_string()),
            );
        }
        if cfg.show_cpu_usage {
            cpu_l1.push(format!("{}%", t.cpu_usage));
        }
        let mut cpu_l2 = Vec::new();
        if cfg.show_cpu_power {
            cpu_l2.push(
                t.cpu_power_w
                    .map(|v| format!("{v}W"))
                    .unwrap_or_else(|| "--W".to_string()),
            );
        }
        if cfg.show_cpu_freq {
            cpu_l2.push(
                t.cpu_freq_ghz
                    .map(|v| format!("{v:.2}G"))
                    .unwrap_or_else(|| "--G".to_string()),
            );
        }
        if !cpu_l1.is_empty() || !cpu_l2.is_empty() {
            let main_scale = PxScale::from(22.0);
            let sub_scale = PxScale::from(19.0);
            if !cpu_l1.is_empty() && !cpu_l2.is_empty() {
                let s1 = format!("CPU {}", cpu_l1.join(" · "));
                let s2 = cpu_l2.join(" · ");
                let w1 = measure_text_width(&font, main_scale, &s1);
                let w2 = measure_text_width(&font, sub_scale, &s2);
                let pw = (w1.max(w2).ceil() as u32 + 26).clamp(118, 216);
                blend_rounded_rect_565(&mut self.work_pixels, 20, 20, pw, 72, 14, pill_bg);
                draw_text_565(
                    &mut self.work_pixels,
                    &font,
                    main_scale,
                    &s1,
                    20.0 + (pw as f32 - w1) * 0.5,
                    29.0,
                    cpu_col,
                );
                draw_text_565(
                    &mut self.work_pixels,
                    &font,
                    sub_scale,
                    &s2,
                    20.0 + (pw as f32 - w2) * 0.5,
                    59.0,
                    sub_col,
                );
            } else {
                let s1 = if !cpu_l1.is_empty() {
                    format!("CPU {}", cpu_l1.join(" · "))
                } else {
                    format!("CPU {}", cpu_l2.join(" · "))
                };
                let w1 = measure_text_width(&font, main_scale, &s1);
                let pw = (w1.ceil() as u32 + 26).clamp(112, 216);
                blend_rounded_rect_565(&mut self.work_pixels, 20, 22, pw, 44, 14, pill_bg);
                draw_text_565(
                    &mut self.work_pixels,
                    &font,
                    main_scale,
                    &s1,
                    20.0 + (pw as f32 - w1) * 0.5,
                    32.0,
                    cpu_col,
                );
            }
        }

        // Top-right: adaptive GPU pill (1-line or compact 2-line when power/freq enabled)
        let mut gpu_l1 = Vec::new();
        if cfg.show_gpu_temp {
            gpu_l1.push(
                t.gpu_temp
                    .map(|v| format!("{v}°C"))
                    .unwrap_or_else(|| "--°C".to_string()),
            );
        }
        if cfg.show_gpu_usage {
            gpu_l1.push(
                t.gpu_usage
                    .map(|v| format!("{v}%"))
                    .unwrap_or_else(|| "--%".to_string()),
            );
        }
        let mut gpu_l2 = Vec::new();
        if cfg.show_gpu_power {
            gpu_l2.push(
                t.gpu_power_w
                    .map(|v| format!("{v}W"))
                    .unwrap_or_else(|| "--W".to_string()),
            );
        }
        if cfg.show_gpu_freq {
            gpu_l2.push(
                t.gpu_freq_mhz
                    .map(|v| format!("{v}M"))
                    .unwrap_or_else(|| "--M".to_string()),
            );
        }
        if !gpu_l1.is_empty() || !gpu_l2.is_empty() {
            let main_scale = PxScale::from(22.0);
            let sub_scale = PxScale::from(19.0);
            if !gpu_l1.is_empty() && !gpu_l2.is_empty() {
                let s1 = format!("GPU {}", gpu_l1.join(" · "));
                let s2 = gpu_l2.join(" · ");
                let w1 = measure_text_width(&font, main_scale, &s1);
                let w2 = measure_text_width(&font, sub_scale, &s2);
                let pw = (w1.max(w2).ceil() as u32 + 26).clamp(118, 216);
                let x0 = FRAME_WIDTH - 20 - pw;
                blend_rounded_rect_565(&mut self.work_pixels, x0, 20, pw, 72, 14, pill_bg);
                draw_text_565(
                    &mut self.work_pixels,
                    &font,
                    main_scale,
                    &s1,
                    x0 as f32 + (pw as f32 - w1) * 0.5,
                    29.0,
                    gpu_col,
                );
                draw_text_565(
                    &mut self.work_pixels,
                    &font,
                    sub_scale,
                    &s2,
                    x0 as f32 + (pw as f32 - w2) * 0.5,
                    59.0,
                    sub_col,
                );
            } else {
                let s1 = if !gpu_l1.is_empty() {
                    format!("GPU {}", gpu_l1.join(" · "))
                } else {
                    format!("GPU {}", gpu_l2.join(" · "))
                };
                let w1 = measure_text_width(&font, main_scale, &s1);
                let pw = (w1.ceil() as u32 + 26).clamp(112, 216);
                let x0 = FRAME_WIDTH - 20 - pw;
                blend_rounded_rect_565(&mut self.work_pixels, x0, 22, pw, 44, 14, pill_bg);
                draw_text_565(
                    &mut self.work_pixels,
                    &font,
                    main_scale,
                    &s1,
                    x0 as f32 + (pw as f32 - w1) * 0.5,
                    32.0,
                    gpu_col,
                );
            }
        }

        // Center-stage clock (with live ticking second hand / 60s sweeping arc) for Builtin themes + optional bottom RAM pill
        if cfg.media_kind == MediaKind::Builtin {
            if cfg.show_clock {
                self.draw_builtin_clock(&font, cfg.builtin_theme, t);
            }
            if cfg.show_ram_usage {
                let label = format!("RAM {}%", t.ram_usage);
                let scale = PxScale::from(21.0);
                let rw = measure_text_width(&font, scale, &label);
                let pw = (rw.ceil() as u32 + 28).clamp(114, 196);
                let x0 = (FRAME_WIDTH - pw) / 2;
                let y0 = FRAME_HEIGHT - 56;
                blend_rounded_rect_565(&mut self.work_pixels, x0, y0, pw, 38, 13, pill_bg);
                draw_text_565(
                    &mut self.work_pixels,
                    &font,
                    scale,
                    &label,
                    x0 as f32 + (pw as f32 - rw) * 0.5,
                    (y0 + 8) as f32,
                    ram_col,
                );
            }
        } else {
            // Custom Video/GIF/Image: bottom pill(s) — clock & optional RAM side-by-side
            match (cfg.show_clock, cfg.show_ram_usage) {
                (true, true) => {
                    let clock_scale = PxScale::from(38.0);
                    let cw = measure_text_width(&font, clock_scale, &t.clock);
                    let c_pw = (cw.ceil() as u32 + 36).clamp(138, 196);

                    let ram_label = format!("RAM {}%", t.ram_usage);
                    let ram_scale = PxScale::from(24.0);
                    let rw = measure_text_width(&font, ram_scale, &ram_label);
                    let r_pw = (rw.ceil() as u32 + 28).clamp(118, 176);

                    let gap = 12u32;
                    let total_w = c_pw + gap + r_pw;
                    let start_x = (FRAME_WIDTH.saturating_sub(total_w)) / 2;
                    let y0 = FRAME_HEIGHT - 78;

                    blend_rounded_rect_565(
                        &mut self.work_pixels,
                        start_x,
                        y0,
                        c_pw,
                        54,
                        16,
                        pill_bg,
                    );
                    draw_text_565(
                        &mut self.work_pixels,
                        &font,
                        clock_scale,
                        &t.clock,
                        start_x as f32 + (c_pw as f32 - cw) * 0.5,
                        (y0 + 8) as f32,
                        clock_col,
                    );

                    let rx0 = start_x + c_pw + gap;
                    blend_rounded_rect_565(&mut self.work_pixels, rx0, y0, r_pw, 54, 16, pill_bg);
                    draw_text_565(
                        &mut self.work_pixels,
                        &font,
                        ram_scale,
                        &ram_label,
                        rx0 as f32 + (r_pw as f32 - rw) * 0.5,
                        (y0 + 15) as f32,
                        ram_col,
                    );
                }
                (true, false) => {
                    let clock_scale = PxScale::from(42.0);
                    let cw = measure_text_width(&font, clock_scale, &t.clock);
                    let pw = (cw.ceil() as u32 + 44).clamp(152, 240);
                    let x0 = (FRAME_WIDTH - pw) / 2;
                    blend_rounded_rect_565(
                        &mut self.work_pixels,
                        x0,
                        FRAME_HEIGHT - 84,
                        pw,
                        60,
                        18,
                        pill_bg,
                    );
                    let cx = (FRAME_WIDTH as f32 - cw) * 0.5;
                    draw_text_565(
                        &mut self.work_pixels,
                        &font,
                        clock_scale,
                        &t.clock,
                        cx,
                        (FRAME_HEIGHT - 75) as f32,
                        clock_col,
                    );
                }
                (false, true) => {
                    let ram_label = format!("RAM {}%", t.ram_usage);
                    let ram_scale = PxScale::from(24.0);
                    let rw = measure_text_width(&font, ram_scale, &ram_label);
                    let pw = (rw.ceil() as u32 + 34).clamp(128, 200);
                    let x0 = (FRAME_WIDTH - pw) / 2;
                    let y0 = FRAME_HEIGHT - 70;
                    blend_rounded_rect_565(&mut self.work_pixels, x0, y0, pw, 46, 15, pill_bg);
                    draw_text_565(
                        &mut self.work_pixels,
                        &font,
                        ram_scale,
                        &ram_label,
                        x0 as f32 + (pw as f32 - rw) * 0.5,
                        (y0 + 11) as f32,
                        ram_col,
                    );
                }
                (false, false) => {}
            }
        }
    }

    /// Draw crisp high-visibility 480x480 clock face with live ticking second hand or 60-second sweeping arc.
    fn draw_builtin_clock(&mut self, font: &FontArc, theme: BuiltinTheme, t: &TelemetrySnapshot) {
        let cx = 240.0f32;
        let cy = 256.0f32;
        let sec = (t.second % 60) as f32;
        let min = (t.minute % 60) as f32 + sec / 60.0;
        let hr = (t.hour % 12) as f32 + min / 60.0;

        let sec_ang = (sec / 60.0) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
        let min_ang = (min / 60.0) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
        let hr_ang = (hr / 12.0) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;

        match theme {
            BuiltinTheme::Glacier | BuiltinTheme::Mint | BuiltinTheme::Precision => {
                // High-contrast analog watch face with bold hour/minute hands, vivid ticking second hand, and digital HH:MM:SS
                let (hr_col, min_col, sec_col, pivot_in, date_col, dig_col, dig_bg) = match theme {
                    BuiltinTheme::Glacier => (
                        [15u8, 23, 42, 255],   // Slate 900
                        [30u8, 41, 59, 255],   // Slate 800
                        [249u8, 115, 22, 255], // Vivid Orange second hand
                        [255u8, 255, 255, 255],
                        [71u8, 85, 105, 255],
                        [2u8, 132, 199, 255],
                        [241u8, 245, 249, 235],
                    ),
                    BuiltinTheme::Mint => (
                        [6u8, 78, 59, 255],    // Emerald 900
                        [15u8, 118, 110, 255], // Teal 700
                        [16u8, 185, 129, 255], // Vivid Emerald second hand
                        [255u8, 255, 255, 255],
                        [15u8, 118, 110, 220],
                        [5u8, 150, 105, 255],
                        [236u8, 253, 245, 235],
                    ),
                    _ => (
                        [248u8, 250, 252, 255], // White hour hand
                        [203u8, 213, 225, 255], // Silver minute hand
                        [239u8, 68, 68, 255],   // Racing Red second hand
                        [15u8, 23, 42, 255],
                        [148u8, 163, 184, 255],
                        [56u8, 189, 248, 255],
                        [15u8, 23, 42, 210],
                    ),
                };

                // Date label cleanly in upper half of dial (above pivot)
                let date_scale = PxScale::from(20.0);
                let dw = measure_text_width(font, date_scale, &t.date_str);
                draw_text_565(
                    &mut self.work_pixels,
                    font,
                    date_scale,
                    &t.date_str,
                    cx - dw * 0.5,
                    cy - 82.0,
                    date_col,
                );

                // Crisp digital HH:MM:SS pill in lower half of dial
                let dig_scale = PxScale::from(24.0);
                let tw = measure_text_width(font, dig_scale, &t.clock_sec);
                let pw = (tw.ceil() as u32 + 24).clamp(116, 168);
                let px0 = (cx as u32).saturating_sub(pw / 2);
                let py0 = (cy + 48.0) as u32;
                blend_rounded_rect_565(&mut self.work_pixels, px0, py0, pw, 34, 10, dig_bg);
                draw_text_565(
                    &mut self.work_pixels,
                    font,
                    dig_scale,
                    &t.clock_sec,
                    cx - tw * 0.5,
                    (py0 + 5) as f32,
                    dig_col,
                );

                // Hour hand (thick, unmistakable at 480x480)
                draw_capsule_line_565(
                    &mut self.work_pixels,
                    cx - hr_ang.cos() * 16.0,
                    cy - hr_ang.sin() * 16.0,
                    cx + hr_ang.cos() * 76.0,
                    cy + hr_ang.sin() * 76.0,
                    5.2,
                    hr_col,
                );
                // Minute hand
                draw_capsule_line_565(
                    &mut self.work_pixels,
                    cx - min_ang.cos() * 20.0,
                    cy - min_ang.sin() * 20.0,
                    cx + min_ang.cos() * 114.0,
                    cy + min_ang.sin() * 114.0,
                    3.6,
                    min_col,
                );
                // Vivid ticking second hand + counterweight tail
                draw_capsule_line_565(
                    &mut self.work_pixels,
                    cx - sec_ang.cos() * 28.0,
                    cy - sec_ang.sin() * 28.0,
                    cx + sec_ang.cos() * 128.0,
                    cy + sec_ang.sin() * 128.0,
                    1.9,
                    sec_col,
                );
                // Center pivot cap
                fill_circle_565(&mut self.work_pixels, cx, cy, 8.5, sec_col);
                fill_circle_565(&mut self.work_pixels, cx, cy, 3.6, pivot_in);
            }
            BuiltinTheme::Daylight | BuiltinTheme::Sky | BuiltinTheme::Aurora => {
                // High-legibility large digital clock + live 60-second sweeping ring + bold :SS readout
                let (ring_col, dot_col, clock_col, sec_col, date_col) = match theme {
                    BuiltinTheme::Daylight => (
                        [239u8, 68, 68, 255], // Swiss Red arc
                        [220u8, 38, 38, 255],
                        [15u8, 23, 42, 255],  // Deep Black digits
                        [239u8, 68, 68, 255], // Red :SS
                        [100u8, 116, 139, 255],
                    ),
                    BuiltinTheme::Sky => (
                        [2u8, 132, 199, 255], // Sky 600 arc
                        [14u8, 165, 233, 255],
                        [12u8, 74, 110, 255], // Deep Ocean digits
                        [2u8, 132, 199, 255], // Sky :SS
                        [71u8, 85, 105, 255],
                    ),
                    _ => (
                        [34u8, 211, 238, 255], // Luminous Cyan arc
                        [224u8, 242, 254, 255],
                        [248u8, 250, 252, 255], // Crisp White digits
                        [34u8, 211, 238, 255],  // Cyan :SS
                        [148u8, 163, 184, 255],
                    ),
                };

                // Sweeping 60-second progress arc along r=156 (starts at 12 o'clock)
                let sweep = ((sec + 1.0) / 60.0) * std::f32::consts::TAU;
                draw_ring_arc_565(
                    &mut self.work_pixels,
                    cx,
                    cy,
                    156.0,
                    5.2,
                    -std::f32::consts::FRAC_PI_2,
                    sweep,
                    ring_col,
                );
                // Prominent live ticking orb at the exact current second position
                let tip_x = cx + sec_ang.cos() * 156.0;
                let tip_y = cy + sec_ang.sin() * 156.0;
                fill_circle_565(&mut self.work_pixels, tip_x, tip_y, 9.0, dot_col);
                fill_circle_565(
                    &mut self.work_pixels,
                    tip_x,
                    tip_y,
                    3.8,
                    [255, 255, 255, 255],
                );

                // Giant legible HH:MM
                let clock_scale = PxScale::from(88.0);
                let cw = measure_text_width(font, clock_scale, &t.clock);
                draw_text_565(
                    &mut self.work_pixels,
                    font,
                    clock_scale,
                    &t.clock,
                    cx - cw * 0.5,
                    cy - 64.0,
                    clock_col,
                );

                // Bold live :SS readout right below HH:MM
                let sec_str = format!(":{:02}", t.second % 60);
                let sec_scale = PxScale::from(36.0);
                let sw = measure_text_width(font, sec_scale, &sec_str);
                draw_text_565(
                    &mut self.work_pixels,
                    font,
                    sec_scale,
                    &sec_str,
                    cx - sw * 0.5,
                    cy + 28.0,
                    sec_col,
                );

                // Crisp date underneath
                let date_scale = PxScale::from(21.0);
                let dw = measure_text_width(font, date_scale, &t.date_str);
                draw_text_565(
                    &mut self.work_pixels,
                    font,
                    date_scale,
                    &t.date_str,
                    cx - dw * 0.5,
                    cy + 74.0,
                    date_col,
                );
            }
        }
    }
}

/// Lock-free media decoding function — safe to run on background threads without blocking UI or USB push.
pub fn decode_media_frames(
    kind: &MediaKind,
    theme: &BuiltinTheme,
    path: Option<&str>,
    target_fps: u32,
    width: u32,
    height: u32,
) -> Result<DecodedMedia, String> {
    decode_media_frames_with_options(
        kind,
        theme,
        path,
        target_fps,
        width,
        height,
        VideoDecoder::Ffmpeg,
        None,
    )
}
#[allow(clippy::too_many_arguments)]
pub fn decode_media_frames_with_options(
    kind: &MediaKind,
    theme: &BuiltinTheme,
    path: Option<&str>,
    target_fps: u32,
    width: u32,
    height: u32,
    decoder: VideoDecoder,
    ffmpeg_path: Option<&str>,
) -> Result<DecodedMedia, String> {
    let never = AtomicBool::new(false);
    decode_media_frames_cancellable(
        kind,
        theme,
        path,
        target_fps,
        width,
        height,
        decoder,
        ffmpeg_path,
        &never,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn decode_media_frames_cancellable(
    kind: &MediaKind,
    theme: &BuiltinTheme,
    path: Option<&str>,
    target_fps: u32,
    width: u32,
    height: u32,
    decoder: VideoDecoder,
    ffmpeg_path: Option<&str>,
    cancel: &AtomicBool,
) -> Result<DecodedMedia, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED_ERR.into());
    }
    let pixel_count = (width * height) as usize;
    // Keep each panel's decoded animation below 96 MiB at its native size.
    let frame_limit = (96 * 1024 * 1024 / (pixel_count * 2)).max(1);
    let detected = match path {
        Some(p) if *kind != MediaKind::Builtin => detect_media_kind(p),
        _ => kind.clone(),
    };

    match detected {
        MediaKind::Builtin => Ok(DecodedMedia {
            width,
            height,
            frames_rgb565: vec![builtin_for_size(theme, width, height)],
        }),
        MediaKind::Image => {
            if cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED_ERR.into());
            }
            let p = path.ok_or("未提供图片路径")?;
            let img = image::open(p).map_err(|e| format!("无法打开图片: {e}"))?;
            if cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED_ERR.into());
            }
            let frame = resize_cover_to_rgb565(&img, width, height);
            Ok(DecodedMedia {
                width,
                height,
                frames_rgb565: vec![frame],
            })
        }
        MediaKind::Gif => {
            if cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED_ERR.into());
            }
            let p = path.ok_or("未提供 GIF 路径")?;
            let file = File::open(p).map_err(|e| format!("无法打开 GIF: {e}"))?;
            let mut decoder =
                GifDecoder::new(BufReader::new(file)).map_err(|e| format!("GIF 解码失败: {e}"))?;
            let mut limits = Limits::default();
            limits.max_image_width = Some(8192);
            limits.max_image_height = Some(8192);
            limits.max_alloc = Some(64 * 1024 * 1024);
            decoder
                .set_limits(limits)
                .map_err(|e| format!("GIF 尺寸或内存超出限制: {e}"))?;
            let frames = decoder.into_frames();
            let limit = if target_fps == 0 {
                1
            } else {
                300.min(frame_limit)
            };
            let mut out = Vec::new();
            for f in frames.into_iter().take(limit) {
                if cancel.load(Ordering::Relaxed) {
                    return Err(CANCELLED_ERR.into());
                }
                let f = f.map_err(|e| format!("GIF 帧读取失败: {e}"))?;
                let dyn_img = DynamicImage::ImageRgba8(f.into_buffer());
                out.push(resize_cover_to_rgb565(&dyn_img, width, height));
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED_ERR.into());
            }
            if out.is_empty() {
                return Err("GIF 中没有有效帧".to_string());
            }
            Ok(DecodedMedia {
                width,
                height,
                frames_rgb565: out,
            })
        }
        MediaKind::Video => {
            if cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED_ERR.into());
            }
            let p = path.ok_or("未提供视频路径")?;
            let max_frames = if target_fps == 0 {
                1
            } else if target_fps >= 60 {
                360
            } else {
                240
            };
            let fps = if target_fps == 0 {
                1
            } else {
                target_fps.clamp(10, 60)
            };
            let frames = match decoder {
                VideoDecoder::Ffmpeg => crate::ffmpeg_video::decode(
                    p,
                    fps,
                    max_frames.min(frame_limit),
                    width,
                    height,
                    ffmpeg_path,
                    cancel,
                )?,
                VideoDecoder::WindowsNative => crate::native_video::decode(
                    p,
                    fps,
                    max_frames.min(frame_limit),
                    width,
                    height,
                    cancel,
                )?,
            };
            Ok(DecodedMedia {
                width,
                height,
                frames_rgb565: frames,
            })
        }
    }
}

pub fn detect_media_kind(path: &str) -> MediaKind {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "gif" => MediaKind::Gif,
        "png" | "jpg" | "jpeg" | "webp" | "bmp" => MediaKind::Image,
        _ => MediaKind::Video,
    }
}

/// Generate crisp 480x480 procedural themes (4 bright light faces + 2 high-contrast dark faces).
fn generate_builtin_theme(theme: &BuiltinTheme) -> Vec<u16> {
    let mut pixels = vec![0u16; PIXEL_COUNT];
    let w = FRAME_WIDTH as f32;
    let h = FRAME_HEIGHT as f32;
    let cx = 240.0f32;
    let cy = 256.0f32;

    match theme {
        BuiltinTheme::Glacier => {
            // Crisp bright ice-white studio backdrop + pure white analog dial face
            for y in 0..FRAME_HEIGHT {
                for x in 0..FRAME_WIDTH {
                    let u = x as f32 / w;
                    let v = y as f32 / h;
                    let t = (u * 0.35 + v * 0.65).clamp(0.0, 1.0);
                    let r = 244.0 - t * 24.0;
                    let g = 249.0 - t * 14.0;
                    let b = 255.0 - t * 6.0;
                    pixels[(y * FRAME_WIDTH + x) as usize] = pack_rgb565(r as u8, g as u8, b as u8);
                }
            }
            // Crisp pure-white raised dial face + bold ocean-blue rim + 12 bold hour ticks
            fill_circle_565(&mut pixels, cx, cy, 160.0, [203, 213, 225, 255]);
            fill_circle_565(&mut pixels, cx, cy, 156.0, [255, 255, 255, 255]);
            draw_watch_ticks_565(
                &mut pixels,
                cx,
                cy,
                148.0,
                [15, 23, 42, 240],
                [100, 116, 139, 150],
                [2, 132, 199, 255],
            );
        }
        BuiltinTheme::Daylight => {
            // Warm Swiss gallery white + subtle precision 60s track ring
            for y in 0..FRAME_HEIGHT {
                for x in 0..FRAME_WIDTH {
                    let v = y as f32 / h;
                    let r = 253.0 - v * 10.0;
                    let g = 252.0 - v * 12.0;
                    let b = 248.0 - v * 16.0;
                    pixels[(y * FRAME_WIDTH + x) as usize] = pack_rgb565(r as u8, g as u8, b as u8);
                }
            }
            fill_circle_565(&mut pixels, cx, cy, 162.0, [255, 255, 255, 230]);
            draw_ring_arc_565(
                &mut pixels,
                cx,
                cy,
                156.0,
                5.2,
                0.0,
                std::f32::consts::TAU,
                [226, 232, 240, 255],
            );
            for i in 0..12 {
                let a = (i as f32 / 12.0) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
                let tx = cx + a.cos() * 138.0;
                let ty = cy + a.sin() * 138.0;
                fill_circle_565(
                    &mut pixels,
                    tx,
                    ty,
                    if i % 3 == 0 { 3.5 } else { 2.2 },
                    [148, 163, 184, 220],
                );
            }
        }
        BuiltinTheme::Sky => {
            // Luminous sky-blue-to-white airy gradient + crisp sky track ring
            for y in 0..FRAME_HEIGHT {
                for x in 0..FRAME_WIDTH {
                    let u = x as f32 / w;
                    let v = y as f32 / h;
                    let t = (u * 0.25 + v * 0.75).clamp(0.0, 1.0);
                    let r = 207.0 + t * 44.0;
                    let g = 235.0 + t * 18.0;
                    let b = 254.0;
                    pixels[(y * FRAME_WIDTH + x) as usize] =
                        pack_rgb565(r.min(255.0) as u8, g.min(255.0) as u8, b as u8);
                }
            }
            fill_circle_565(&mut pixels, cx, cy, 162.0, [255, 255, 255, 236]);
            draw_ring_arc_565(
                &mut pixels,
                cx,
                cy,
                156.0,
                5.2,
                0.0,
                std::f32::consts::TAU,
                [186, 230, 253, 255],
            );
            for i in 0..12 {
                let a = (i as f32 / 12.0) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
                let tx = cx + a.cos() * 138.0;
                let ty = cy + a.sin() * 138.0;
                fill_circle_565(
                    &mut pixels,
                    tx,
                    ty,
                    if i % 3 == 0 { 3.6 } else { 2.2 },
                    [56, 189, 248, 220],
                );
            }
        }
        BuiltinTheme::Mint => {
            // Fresh pale mint-ceramic bright backdrop + pure white watch face + forest-teal ticks
            for y in 0..FRAME_HEIGHT {
                for x in 0..FRAME_WIDTH {
                    let u = x as f32 / w;
                    let v = y as f32 / h;
                    let t = (u * 0.35 + v * 0.65).clamp(0.0, 1.0);
                    let r = 236.0 - t * 28.0;
                    let g = 253.0 - t * 10.0;
                    let b = 245.0 - t * 18.0;
                    pixels[(y * FRAME_WIDTH + x) as usize] = pack_rgb565(r as u8, g as u8, b as u8);
                }
            }
            fill_circle_565(&mut pixels, cx, cy, 160.0, [167, 243, 208, 255]);
            fill_circle_565(&mut pixels, cx, cy, 156.0, [255, 255, 255, 255]);
            draw_watch_ticks_565(
                &mut pixels,
                cx,
                cy,
                148.0,
                [6, 78, 59, 240],
                [110, 175, 150, 160],
                [16, 185, 129, 255],
            );
        }
        BuiltinTheme::Aurora => {
            // Smooth silk aurora ribbons on deep midnight slate + luminous track ring
            for y in 0..FRAME_HEIGHT {
                for x in 0..FRAME_WIDTH {
                    let u = x as f32 / w;
                    let v = y as f32 / h;
                    let wave1 = (u * 4.2 + v * 1.4).sin() * 0.16 + 0.42;
                    let band1 = (-((v - wave1) * 5.2).powi(2)).exp();
                    let wave2 = (u * 3.1 - v * 1.1 + 1.8).cos() * 0.14 + 0.60;
                    let band2 = (-((v - wave2) * 4.5).powi(2)).exp();
                    let dx = u - 0.5;
                    let dy = v - 0.5;
                    let vig = (1.0 - (dx * dx + dy * dy).sqrt() * 0.65).clamp(0.45, 1.0);
                    let r = (10.0 + band1 * 22.0 + band2 * 95.0) * vig;
                    let g = (18.0 + band1 * 185.0 + band2 * 105.0) * vig;
                    let b = (36.0 + band1 * 210.0 + band2 * 225.0) * vig;
                    pixels[(y * FRAME_WIDTH + x) as usize] = pack_rgb565(
                        r.clamp(0.0, 255.0) as u8,
                        g.clamp(0.0, 255.0) as u8,
                        b.clamp(0.0, 255.0) as u8,
                    );
                }
            }
            fill_circle_565(&mut pixels, cx, cy, 162.0, [10, 18, 34, 150]);
            draw_ring_arc_565(
                &mut pixels,
                cx,
                cy,
                156.0,
                5.2,
                0.0,
                std::f32::consts::TAU,
                [51, 65, 85, 200],
            );
        }
        BuiltinTheme::Precision => {
            // High-contrast obsidian luxury chronograph + bold luminous watch indices
            for y in 0..FRAME_HEIGHT {
                for x in 0..FRAME_WIDTH {
                    let dx = x as f32 - cx;
                    let dy = y as f32 - cy;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let radial = (1.0 - (dist / 290.0).min(1.0)).powf(1.5);
                    let r = 13.0 + radial * 18.0;
                    let g = 18.0 + radial * 24.0;
                    let b = 28.0 + radial * 32.0;
                    pixels[(y * FRAME_WIDTH + x) as usize] = pack_rgb565(r as u8, g as u8, b as u8);
                }
            }
            fill_circle_565(&mut pixels, cx, cy, 160.0, [51, 65, 85, 255]);
            fill_circle_565(&mut pixels, cx, cy, 156.0, [15, 23, 42, 255]);
            draw_watch_ticks_565(
                &mut pixels,
                cx,
                cy,
                148.0,
                [241, 245, 249, 245],
                [100, 116, 139, 175],
                [56, 189, 248, 255],
            );
        }
    }

    pixels
}

fn draw_watch_ticks_565(
    pixels: &mut [u16],
    cx: f32,
    cy: f32,
    r_outer: f32,
    major_col: [u8; 4],
    minor_col: [u8; 4],
    cardinal_col: [u8; 4],
) {
    for i in 0..60 {
        let a = (i as f32 / 60.0) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
        let is_cardinal = i % 15 == 0;
        let is_major = i % 5 == 0;
        let (r_in, hw, col) = if is_cardinal {
            (r_outer - 20.0, 3.4, cardinal_col)
        } else if is_major {
            (r_outer - 15.0, 2.3, major_col)
        } else {
            (r_outer - 7.0, 1.0, minor_col)
        };
        draw_capsule_line_565(
            pixels,
            cx + a.cos() * r_in,
            cy + a.sin() * r_in,
            cx + a.cos() * r_outer,
            cy + a.sin() * r_outer,
            hw,
            col,
        );
    }
}

fn load_system_font() -> Option<FontArc> {
    let candidates = [
        r"C:\Windows\Fonts\segoeuib.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\consolab.ttf",
        r"C:\Windows\Fonts\arialbd.ttf",
        r"C:\Windows\Fonts\arial.ttf",
    ];
    for p in candidates {
        if Path::new(p).exists()
            && let Ok(bytes) = std::fs::read(p)
            && let Ok(font) = FontArc::try_from_vec(bytes)
        {
            return Some(font);
        }
    }
    None
}

pub(crate) fn crop_cover_rect(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (u32, u32, u32, u32) {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return (0, 0, src_w, src_h);
    }
    let lhs = u64::from(src_w) * u64::from(dst_h);
    let rhs = u64::from(dst_w) * u64::from(src_h);
    if lhs > rhs {
        let cw = ((u64::from(src_h) * u64::from(dst_w) + u64::from(dst_h) / 2) / u64::from(dst_h))
            .clamp(1, u64::from(src_w)) as u32;
        ((src_w - cw) / 2, 0, cw, src_h)
    } else if lhs < rhs {
        let ch = ((u64::from(src_w) * u64::from(dst_h) + u64::from(dst_w) / 2) / u64::from(dst_w))
            .clamp(1, u64::from(src_h)) as u32;
        (0, (src_h - ch) / 2, src_w, ch)
    } else {
        (0, 0, src_w, src_h)
    }
}

pub(crate) fn resize_cover_to_rgb565(img: &DynamicImage, width: u32, height: u32) -> Vec<u16> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let (src_w, src_h) = (img.width(), img.height());
    if src_w == 0 || src_h == 0 {
        return vec![0; (width as usize).saturating_mul(height as usize)];
    }
    let (cx, cy, cw, ch) = crop_cover_rect(src_w, src_h, width, height);
    let cropped = if cx == 0 && cy == 0 && cw == src_w && ch == src_h {
        img.resize_exact(width, height, FilterType::Triangle)
    } else {
        img.crop_imm(cx, cy, cw, ch)
            .resize_exact(width, height, FilterType::Triangle)
    };
    let rgb = cropped.to_rgb8();
    rgb.as_raw()
        .as_chunks::<3>()
        .0
        .iter()
        .map(|&[r, g, b]| pack_rgb565(r, g, b))
        .collect()
}

fn builtin_for_size(theme: &BuiltinTheme, width: u32, height: u32) -> Vec<u16> {
    if (width, height) == (480, 480) {
        generate_builtin_theme(theme)
    } else {
        crate::native_renderer::background(*theme, width, height)
    }
}

#[inline]
fn pack_rgb565(r: u8, g: u8, b: u8) -> u16 {
    (((r as u16) & 0xF8) << 8) | (((g as u16) & 0xFC) << 3) | ((b as u16) >> 3)
}

#[inline]
fn blend_pixel_565(dst: &mut u16, sr: u8, sg: u8, sb: u8, alpha: u16) {
    if alpha == 0 {
        return;
    }
    if alpha >= 255 {
        *dst = pack_rgb565(sr, sg, sb);
        return;
    }
    let px = *dst;
    let dr = ((px >> 11) & 0x1F) * 255 / 31;
    let dg = ((px >> 5) & 0x3F) * 255 / 63;
    let db = (px & 0x1F) * 255 / 31;
    let inv = 255 - alpha;
    let r = ((sr as u16 * alpha + dr * inv) / 255) as u8;
    let g = ((sg as u16 * alpha + dg * inv) / 255) as u8;
    let b = ((sb as u16 * alpha + db * inv) / 255) as u8;
    *dst = pack_rgb565(r, g, b);
}

fn fill_circle_565(pixels: &mut [u16], cx: f32, cy: f32, radius: f32, rgba: [u8; 4]) {
    let min_x = ((cx - radius - 1.5).floor() as i32).max(0);
    let max_x = ((cx + radius + 1.5).ceil() as i32).min(FRAME_WIDTH as i32 - 1);
    let min_y = ((cy - radius - 1.5).floor() as i32).max(0);
    let max_y = ((cy + radius + 1.5).ceil() as i32).min(FRAME_HEIGHT as i32 - 1);
    let base_a = rgba[3] as f32;
    for y in min_y..=max_y {
        let dy = y as f32 + 0.5 - cy;
        let row_off = (y as u32 * FRAME_WIDTH) as usize;
        for x in min_x..=max_x {
            let dx = x as f32 + 0.5 - cx;
            let dist = (dx * dx + dy * dy).sqrt();
            let cov = (radius + 0.7 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                let a = (cov * base_a).round() as u16;
                blend_pixel_565(
                    &mut pixels[row_off + x as usize],
                    rgba[0],
                    rgba[1],
                    rgba[2],
                    a,
                );
            }
        }
    }
}

fn draw_capsule_line_565(
    pixels: &mut [u16],
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    half_width: f32,
    rgba: [u8; 4],
) {
    let min_x = (x0.min(x1) - half_width - 1.5).floor().max(0.0) as i32;
    let max_x = (x0.max(x1) + half_width + 1.5)
        .ceil()
        .min(FRAME_WIDTH as f32 - 1.0) as i32;
    let min_y = (y0.min(y1) - half_width - 1.5).floor().max(0.0) as i32;
    let max_y = (y0.max(y1) + half_width + 1.5)
        .ceil()
        .min(FRAME_HEIGHT as f32 - 1.0) as i32;
    let vx = x1 - x0;
    let vy = y1 - y0;
    let len_sq = (vx * vx + vy * vy).max(1e-6);
    let base_a = rgba[3] as f32;

    for y in min_y..=max_y {
        let py = y as f32 + 0.5;
        let row_off = (y as u32 * FRAME_WIDTH) as usize;
        for x in min_x..=max_x {
            let px = x as f32 + 0.5;
            let t = (((px - x0) * vx + (py - y0) * vy) / len_sq).clamp(0.0, 1.0);
            let dx = px - (x0 + t * vx);
            let dy = py - (y0 + t * vy);
            let dist = (dx * dx + dy * dy).sqrt();
            let cov = (half_width + 0.75 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                let a = (cov * base_a).round() as u16;
                blend_pixel_565(
                    &mut pixels[row_off + x as usize],
                    rgba[0],
                    rgba[1],
                    rgba[2],
                    a,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_ring_arc_565(
    pixels: &mut [u16],
    cx: f32,
    cy: f32,
    radius: f32,
    half_width: f32,
    start_angle: f32,
    sweep_angle: f32,
    rgba: [u8; 4],
) {
    let outer = radius + half_width + 1.5;
    let min_x = (cx - outer).floor().max(0.0) as i32;
    let max_x = (cx + outer).ceil().min(FRAME_WIDTH as f32 - 1.0) as i32;
    let min_y = (cy - outer).floor().max(0.0) as i32;
    let max_y = (cy + outer).ceil().min(FRAME_HEIGHT as f32 - 1.0) as i32;
    let base_a = rgba[3] as f32;
    let full = sweep_angle >= std::f32::consts::TAU - 0.001;

    for y in min_y..=max_y {
        let dy = y as f32 + 0.5 - cy;
        let row_off = (y as u32 * FRAME_WIDTH) as usize;
        for x in min_x..=max_x {
            let dx = x as f32 + 0.5 - cx;
            let dist = (dx * dx + dy * dy).sqrt();
            let radial_cov = (half_width + 0.75 - (dist - radius).abs()).clamp(0.0, 1.0);
            if radial_cov <= 0.0 {
                continue;
            }
            if !full {
                let ang = (dy.atan2(dx) - start_angle).rem_euclid(std::f32::consts::TAU);
                if ang > sweep_angle {
                    continue;
                }
            }
            let a = (radial_cov * base_a).round() as u16;
            blend_pixel_565(
                &mut pixels[row_off + x as usize],
                rgba[0],
                rgba[1],
                rgba[2],
                a,
            );
        }
    }
}

fn blend_rounded_rect_565(
    pixels: &mut [u16],
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    radius: u32,
    rgba: [u8; 4],
) {
    let alpha = rgba[3] as u16;
    let r_sq = (radius * radius) as i32;

    for dy in 0..h {
        let py = y0 + dy;
        if py >= FRAME_HEIGHT {
            continue;
        }
        let row_off = (py * FRAME_WIDTH) as usize;
        for dx in 0..w {
            let px = x0 + dx;
            if px >= FRAME_WIDTH {
                continue;
            }
            let cx = if dx < radius {
                Some(radius as i32 - dx as i32)
            } else if dx >= w - radius {
                Some(dx as i32 - (w - radius - 1) as i32)
            } else {
                None
            };
            let cy = if dy < radius {
                Some(radius as i32 - dy as i32)
            } else if dy >= h - radius {
                Some(dy as i32 - (h - radius - 1) as i32)
            } else {
                None
            };
            if let (Some(rx), Some(ry)) = (cx, cy)
                && rx * rx + ry * ry > r_sq
            {
                continue;
            }
            blend_pixel_565(
                &mut pixels[row_off + px as usize],
                rgba[0],
                rgba[1],
                rgba[2],
                alpha,
            );
        }
    }
}

fn measure_text_width(font: &FontArc, scale: PxScale, text: &str) -> f32 {
    let scaled = font.as_scaled(scale);
    let mut total_w = 0.0f32;
    let mut prev = None;
    for ch in text.chars() {
        let gid = scaled.glyph_id(ch);
        if let Some(p) = prev {
            total_w += scaled.kern(p, gid);
        }
        total_w += scaled.h_advance(gid);
        prev = Some(gid);
    }
    total_w
}

fn draw_text_565(
    pixels: &mut [u16],
    font: &FontArc,
    scale: PxScale,
    text: &str,
    mut x_cursor: f32,
    y_top: f32,
    rgba: [u8; 4],
) {
    let scaled = font.as_scaled(scale);
    let baseline = y_top + scaled.ascent();
    let mut prev = None;
    let base_alpha = rgba[3] as f32;

    for ch in text.chars() {
        let gid = scaled.glyph_id(ch);
        if let Some(p) = prev {
            x_cursor += scaled.kern(p, gid);
        }
        let glyph = gid.with_scale_and_position(scale, ab_glyph::point(x_cursor, baseline));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, cov| {
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                if px >= 0 && py >= 0 && px < FRAME_WIDTH as i32 && py < FRAME_HEIGHT as i32 {
                    let a = (cov * base_alpha).round().clamp(0.0, 255.0) as u16;
                    let idx = (py as u32 * FRAME_WIDTH + px as u32) as usize;
                    blend_pixel_565(&mut pixels[idx], rgba[0], rgba[1], rgba[2], a);
                }
            });
        }
        x_cursor += scaled.h_advance(gid);
        prev = Some(gid);
    }
}

/// Decode identity excludes shared brightness/HUD toggles, so those do not
/// reload media, and changing another screen does not restart this animation.
#[derive(Clone, PartialEq)]
struct RenderSpec {
    geometry: display_geometry::Geometry,
    media: MediaConfig,
    decode_fps: u32,
    video_options: Option<(VideoDecoder, Option<String>)>,
}
impl RenderSpec {
    fn new(cfg: &DisplayConfig, target: &crate::usb_display::DisplayTarget) -> Self {
        let media = cfg.media_for(&target.id);
        let decode_fps = match media.media_kind {
            MediaKind::Video => cfg.fps,
            MediaKind::Gif => u32::from(cfg.fps != 0),
            _ => 0,
        };
        Self {
            geometry: display_geometry::resolve(
                target,
                cfg.screen_orientations
                    .get(&target.id)
                    .copied()
                    .unwrap_or_default(),
            ),
            video_options: (media.media_kind == MediaKind::Video)
                .then(|| (cfg.video_decoder, cfg.ffmpeg_path.clone())),
            media,
            decode_fps,
        }
    }
}

pub struct DisplayRenderer {
    pub target: crate::usb_display::DisplayTarget,
    pub compositor: FrameCompositor,
    pub rotation: u16,
    pub needs_frame: bool,
    is_fallback: bool,
    spec: RenderSpec,
    wire_bytes: Vec<u8>,
    effective: DisplayConfig,
}
impl DisplayRenderer {
    fn prepare(
        cfg: &DisplayConfig,
        target: &crate::usb_display::DisplayTarget,
    ) -> Result<Self, String> {
        let never = AtomicBool::new(false);
        Self::prepare_cancellable(cfg, target, &never)
    }
    fn prepare_cancellable(
        cfg: &DisplayConfig,
        target: &crate::usb_display::DisplayTarget,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED_ERR.into());
        }
        let spec = RenderSpec::new(cfg, target);
        let geometry = spec.geometry;
        let mut compositor =
            FrameCompositor::new(&spec.media.builtin_theme, geometry.width, geometry.height);
        if spec.media.media_kind != MediaKind::Builtin {
            compositor.replace_media(decode_media_frames_cancellable(
                &spec.media.media_kind,
                &spec.media.builtin_theme,
                spec.media.media_path.as_deref(),
                cfg.fps,
                geometry.width,
                geometry.height,
                cfg.video_decoder,
                cfg.ffmpeg_path.as_deref(),
                cancel,
            )?);
        }
        Ok(Self {
            target: target.clone(),
            compositor,
            rotation: geometry.rotation,
            needs_frame: true,
            is_fallback: false,
            effective: DisplayConfig {
                media_kind: spec.media.media_kind.clone(),
                media_path: spec.media.media_path.clone(),
                builtin_theme: spec.media.builtin_theme,
                ..Default::default()
            },
            spec,
            wire_bytes: vec![0; (target.width * target.height * 2) as usize],
        })
    }
    fn fallback_builtin(cfg: &DisplayConfig, target: &crate::usb_display::DisplayTarget) -> Self {
        let spec = RenderSpec::new(cfg, target);
        let geometry = spec.geometry;
        let compositor =
            FrameCompositor::new(&spec.media.builtin_theme, geometry.width, geometry.height);
        Self {
            target: target.clone(),
            compositor,
            rotation: geometry.rotation,
            needs_frame: true,
            is_fallback: true,
            effective: DisplayConfig {
                media_kind: MediaKind::Builtin,
                media_path: None,
                builtin_theme: spec.media.builtin_theme,
                ..Default::default()
            },
            spec,
            wire_bytes: vec![0; (target.width * target.height * 2) as usize],
        }
    }
    fn matches(&self, cfg: &DisplayConfig, target: &crate::usb_display::DisplayTarget) -> bool {
        let media_matches = if let Some(media) = cfg.screen_media.get(&target.id) {
            self.spec.media == *media
        } else {
            self.spec.media.media_kind == cfg.media_kind
                && self.spec.media.builtin_theme == cfg.builtin_theme
                && self.spec.media.media_path == cfg.media_path
        };
        let fps = match self.spec.media.media_kind {
            MediaKind::Video => cfg.fps,
            MediaKind::Gif => u32::from(cfg.fps != 0),
            _ => 0,
        };
        self.target == *target
            && media_matches
            && self.spec.decode_fps == fps
            && self.spec.geometry
                == display_geometry::resolve(
                    target,
                    cfg.screen_orientations
                        .get(&target.id)
                        .copied()
                        .unwrap_or_default(),
                )
            && self
                .spec
                .video_options
                .as_ref()
                .is_none_or(|(decoder, path)| {
                    *decoder == cfg.video_decoder && *path == cfg.ffmpeg_path
                })
    }
    pub fn is_animated(&self, cfg: &DisplayConfig) -> bool {
        !self.is_fallback
            && cfg.fps > 0
            && matches!(
                self.spec.media.media_kind,
                MediaKind::Gif | MediaKind::Video
            )
    }
    pub fn render_next(
        &mut self,
        cfg: &DisplayConfig,
        telemetry: &TelemetrySnapshot,
        advance: bool,
    ) -> &[u8] {
        let effective = &mut self.effective;
        effective.brightness = cfg.brightness;
        effective.swap_rb = cfg.swap_rb;
        effective.show_cpu_temp = cfg.show_cpu_temp;
        effective.show_cpu_usage = cfg.show_cpu_usage;
        effective.show_cpu_power = cfg.show_cpu_power;
        effective.show_cpu_freq = cfg.show_cpu_freq;
        effective.show_gpu_temp = cfg.show_gpu_temp;
        effective.show_gpu_usage = cfg.show_gpu_usage;
        effective.show_gpu_power = cfg.show_gpu_power;
        effective.show_gpu_freq = cfg.show_gpu_freq;
        effective.show_ram_usage = cfg.show_ram_usage;
        effective.show_clock = cfg.show_clock;
        let (width, height) = (self.compositor.width, self.compositor.height);
        let frame = self
            .compositor
            .render_next_rgb565(effective, telemetry, advance);
        if self.rotation == 0 {
            return frame;
        }
        display_geometry::rotate_rgb565(frame, width, height, self.rotation, &mut self.wire_bytes);
        &self.wire_bytes
    }
}
pub struct PreparedRenderSet {
    pub ready: RenderSet,
    pub errors: Vec<(String, String)>,
}

struct AbortOnDrop<'a>(&'a AtomicBool);
impl Drop for AbortOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub struct RenderSet {
    pub entries: Vec<DisplayRenderer>,
}
impl Default for RenderSet {
    fn default() -> Self {
        Self::new()
    }
}
impl RenderSet {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
    pub fn prepare(
        cfg: &DisplayConfig,
        targets: &[crate::usb_display::DisplayTarget],
    ) -> Result<Self, String> {
        let entries = targets
            .iter()
            .map(|target| DisplayRenderer::prepare(cfg, target))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { entries })
    }
    fn prepare_isolated_cancellable(
        cfg: &DisplayConfig,
        targets: &[crate::usb_display::DisplayTarget],
        abort: &AtomicBool,
        caller_cancel: &AtomicBool,
    ) -> Result<PreparedRenderSet, String> {
        let mut ready = RenderSet::new();
        let mut errors = Vec::new();
        for target in targets {
            if abort.load(Ordering::Relaxed) || caller_cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED_ERR.into());
            }
            match DisplayRenderer::prepare_cancellable(cfg, target, abort) {
                Ok(renderer) => ready.entries.push(renderer),
                Err(err) => {
                    if abort.load(Ordering::Relaxed) || caller_cancel.load(Ordering::Relaxed) {
                        return Err(CANCELLED_ERR.into());
                    }
                    errors.push((target.id.clone(), err));
                }
            }
        }
        if abort.load(Ordering::Relaxed) || caller_cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED_ERR.into());
        }
        Ok(PreparedRenderSet { ready, errors })
    }
    /// Keep USB control traffic running on its owner thread during CPU-heavy
    /// decoding. Only decoded pixel storage crosses the worker channel.
    ///
    /// Returns `Err(msg)` only when aborted by `cancel` or `maintain()`.
    /// Never mutates caller's `cancel`; per-screen decode failures are isolated
    /// into `PreparedRenderSet::errors` so healthy sibling screens stay intact.
    pub fn prepare_with_maintenance(
        cfg: &DisplayConfig,
        targets: &[crate::usb_display::DisplayTarget],
        cancel: &Arc<AtomicBool>,
        mut maintain: impl FnMut() -> Result<(), String>,
    ) -> Result<PreparedRenderSet, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED_ERR.into());
        }
        if targets.is_empty() {
            maintain()?;
            return Ok(PreparedRenderSet {
                ready: Self::new(),
                errors: Vec::new(),
            });
        }
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let cfg = cfg.clone();
        let targets = targets.to_vec();
        let abort = Arc::new(AtomicBool::new(false));
        let worker_abort = abort.clone();
        let worker_caller_cancel = cancel.clone();
        let worker = std::thread::spawn(move || {
            let _ = sender.send(Self::prepare_isolated_cancellable(
                &cfg,
                &targets,
                &worker_abort,
                &worker_caller_cancel,
            ));
        });
        let _abort_guard = AbortOnDrop(&abort);
        loop {
            if cancel.load(Ordering::Relaxed) {
                abort.store(true, Ordering::Relaxed);
                let _ = worker.join();
                return Err(CANCELLED_ERR.into());
            }
            if let Err(err) = maintain() {
                abort.store(true, Ordering::Relaxed);
                let _ = worker.join();
                return Err(err);
            }
            match receiver.recv_timeout(std::time::Duration::from_millis(25)) {
                Ok(result) => {
                    let _ = worker.join();
                    return result;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    abort.store(true, Ordering::Relaxed);
                    let _ = worker.join();
                    return Err("媒体解码线程已退出".into());
                }
            }
        }
    }

    pub fn pending_targets(
        &self,
        cfg: &DisplayConfig,
        targets: &[crate::usb_display::DisplayTarget],
    ) -> Vec<crate::usb_display::DisplayTarget> {
        targets
            .iter()
            .filter(|target| !self.entries.iter().any(|entry| entry.matches(cfg, target)))
            .cloned()
            .collect()
    }
    /// Atomically install changed displays while preserving every unaffected
    /// display's decoded frames and playback position.
    pub fn commit(
        &mut self,
        cfg: &DisplayConfig,
        targets: &[crate::usb_display::DisplayTarget],
        mut prepared: Self,
    ) -> Result<(), String> {
        if targets.iter().any(|target| {
            !self
                .entries
                .iter()
                .chain(prepared.entries.iter())
                .any(|e| e.matches(cfg, target))
        }) {
            return Err("屏幕配置已变化，请重新应用媒体".into());
        }
        let mut next = Vec::with_capacity(targets.len());
        for target in targets {
            if let Some(index) = self
                .entries
                .iter()
                .position(|e| !e.is_fallback && e.matches(cfg, target))
            {
                next.push(self.entries.remove(index));
            } else if let Some(index) = prepared.entries.iter().position(|e| e.matches(cfg, target))
            {
                next.push(prepared.entries.remove(index));
            } else {
                let index = self
                    .entries
                    .iter()
                    .position(|e| e.matches(cfg, target))
                    .expect("validated render set");
                next.push(self.entries.remove(index));
            }
        }
        self.entries = next;
        Ok(())
    }
    /// Install healthy existing and newly prepared displays while building a
    /// static Builtin fallback renderer for any target whose media failed to decode.
    pub fn commit_or_fallback(
        &mut self,
        cfg: &DisplayConfig,
        targets: &[crate::usb_display::DisplayTarget],
        mut prepared: Self,
    ) {
        let mut next = Vec::with_capacity(targets.len());
        for target in targets {
            if let Some(index) = self
                .entries
                .iter()
                .position(|e| !e.is_fallback && e.matches(cfg, target))
            {
                next.push(self.entries.remove(index));
            } else if let Some(index) = prepared.entries.iter().position(|e| e.matches(cfg, target))
            {
                next.push(prepared.entries.remove(index));
            } else if let Some(index) = self.entries.iter().position(|e| e.matches(cfg, target)) {
                next.push(self.entries.remove(index));
            } else {
                next.push(DisplayRenderer::fallback_builtin(cfg, target));
            }
        }
        self.entries = next;
    }
    /// Drop only fallback entries so `Command::Refresh` retries failed displays
    /// without re-decoding healthy sibling screens.
    pub fn clear_fallbacks(&mut self) {
        self.entries.retain(|entry| !entry.is_fallback);
    }
    pub fn matches(
        &self,
        cfg: &DisplayConfig,
        targets: &[crate::usb_display::DisplayTarget],
    ) -> bool {
        self.entries.len() == targets.len()
            && self
                .entries
                .iter()
                .zip(targets)
                .all(|(entry, target)| entry.matches(cfg, target))
    }
    pub fn frame_count(&self) -> usize {
        self.entries
            .iter()
            .map(|e| e.compositor.frame_count())
            .sum()
    }
    pub fn preview(&self, id: &str) -> Result<Vec<u8>, String> {
        self.entries
            .iter()
            .find(|e| e.target.id == id)
            .map(|e| e.compositor.current_preview())
            .ok_or_else(|| "屏幕尚未准备好".into())
    }
}

#[cfg(test)]
mod native_tests {
    use super::*;
    fn telemetry() -> TelemetrySnapshot {
        TelemetrySnapshot {
            cpu_usage: 18,
            cpu_temp: Some(48),
            cpu_power_w: Some(52),
            cpu_freq_ghz: Some(5.0),
            cpu_temp_note: None,
            cpu_temp_action: None,
            gpu_temp: Some(35),
            gpu_usage: Some(4),
            gpu_power_w: Some(38),
            gpu_freq_mhz: Some(472),
            ram_usage: 44,
            clock: "14:20".into(),
            clock_sec: "14:20:32".into(),
            hour: 14,
            minute: 20,
            second: 32,
            date_str: "12/03 THU".into(),
        }
    }
    #[test]
    fn native_render_and_preview_use_each_panels_dimensions() {
        let mut cfg = DisplayConfig {
            brightness: 100,
            swap_rb: false,
            builtin_theme: BuiltinTheme::Daylight,
            show_cpu_power: true,
            show_cpu_freq: true,
            show_gpu_power: true,
            show_gpu_freq: true,
            show_ram_usage: true,
            ..DisplayConfig::default()
        };
        for (width, height) in [(360, 960), (960, 360), (320, 240), (240, 320), (480, 480)] {
            for theme in [
                BuiltinTheme::Glacier,
                BuiltinTheme::Daylight,
                BuiltinTheme::Sky,
                BuiltinTheme::Mint,
                BuiltinTheme::Aurora,
                BuiltinTheme::Precision,
            ] {
                cfg.builtin_theme = theme;
                let mut comp = FrameCompositor::new(&theme, width, height);
                assert_eq!(
                    comp.render_next_rgb565(&cfg, &telemetry(), false).len(),
                    (width * height * 2) as usize
                );
                let preview = comp.current_preview();
                let pw = u32::from_le_bytes(preview[..4].try_into().unwrap());
                let ph = u32::from_le_bytes(preview[4..8].try_into().unwrap());
                assert_eq!(preview.len(), 8 + (pw * ph * 4) as usize);
                assert_eq!(pw * height, ph * width);
                if std::env::var_os("VK_DUMP_PREVIEWS").is_some() {
                    let dir = std::path::Path::new("target/usb-investigation/native-previews");
                    std::fs::create_dir_all(dir).unwrap();
                    image::save_buffer(
                        dir.join(format!("{width}x{height}-{theme:?}.png")),
                        &preview[8..],
                        pw,
                        ph,
                        image::ColorType::Rgba8,
                    )
                    .unwrap();
                }
            }
        }
    }
    #[test]
    fn oriented_renderer_sends_native_wire_dimensions_and_previews_upright_content() {
        use crate::display_geometry::{self, Orientation};
        let target = crate::usb_display::DisplayTarget {
            id: "panel".into(),
            name: "panel".into(),
            width: 360,
            height: 960,
            mount_rotation: 90,
        };
        let corners = [0xF800u16, 0x07E0, 0x001F, 0xFFFF];
        for orientation in [
            Orientation::Auto,
            Orientation::Landscape,
            Orientation::Portrait,
            Orientation::LandscapeFlipped,
            Orientation::PortraitFlipped,
        ] {
            let mut cfg = DisplayConfig {
                brightness: 100,
                swap_rb: false,
                show_clock: false,
                show_cpu_temp: false,
                show_cpu_usage: false,
                show_gpu_temp: false,
                ..DisplayConfig::default()
            };
            cfg.screen_orientations
                .insert(target.id.clone(), orientation);
            let mut bank = RenderSet::prepare(&cfg, std::slice::from_ref(&target)).unwrap();
            let geometry = display_geometry::resolve(&target, orientation);
            let (w, h) = (geometry.width, geometry.height);
            let mut pixels = vec![0; (w * h) as usize];
            for y in 0..h {
                for x in 0..w {
                    let corner = match (x < 16, x >= w - 16, y < 16, y >= h - 16) {
                        (true, _, true, _) => Some(0),
                        (_, true, true, _) => Some(1),
                        (true, _, _, true) => Some(2),
                        (_, true, _, true) => Some(3),
                        _ => None,
                    };
                    if let Some(corner) = corner {
                        pixels[(y * w + x) as usize] = corners[corner];
                    }
                }
            }
            let renderer = &mut bank.entries[0];
            renderer.compositor.replace_media(DecodedMedia {
                width: w,
                height: h,
                frames_rgb565: vec![pixels],
            });
            let wire = renderer.render_next(&cfg, &telemetry(), false);
            assert_eq!(wire.len(), (target.width * target.height * 2) as usize);
            let wire_corners = [
                0,
                target.width - 1,
                (target.height - 1) * target.width,
                target.width * target.height - 1,
            ]
            .map(|i| u16::from_le_bytes([wire[i as usize * 2], wire[i as usize * 2 + 1]]));
            let expected = match geometry.rotation {
                0 => corners,
                90 => [corners[2], corners[0], corners[3], corners[1]],
                180 => [corners[3], corners[2], corners[1], corners[0]],
                270 => [corners[1], corners[3], corners[0], corners[2]],
                _ => unreachable!(),
            };
            assert_eq!(wire_corners, expected, "{orientation:?}");
            let preview = renderer.compositor.current_preview();
            let pw = u32::from_le_bytes(preview[..4].try_into().unwrap());
            let ph = u32::from_le_bytes(preview[4..8].try_into().unwrap());
            assert_eq!(pw * h, ph * w);
            assert_eq!(
                &preview[8..12],
                &[255, 0, 0, 255],
                "preview remains upright"
            );
        }
    }

    fn per_screen_fixture(name: &str, extension: &str) -> std::path::PathBuf {
        let dir = Path::new("target/usb-investigation/per-screen-media");
        std::fs::create_dir_all(dir).unwrap();
        dir.join(format!("{}-{name}.{extension}", std::process::id()))
    }
    #[test]
    fn different_images_render_independently_and_round_trip_in_config() {
        let red = per_screen_fixture("red", "png");
        let blue = per_screen_fixture("blue", "png");
        image::RgbImage::from_pixel(8, 8, image::Rgb([255u8, 0, 0]))
            .save(&red)
            .unwrap();
        image::RgbImage::from_pixel(8, 8, image::Rgb([0u8, 0, 255]))
            .save(&blue)
            .unwrap();
        let targets = vec![
            crate::usb_display::DisplayTarget {
                id: "first".into(),
                name: "first".into(),
                width: 360,
                height: 960,
                mount_rotation: 90,
            },
            crate::usb_display::DisplayTarget {
                id: "second".into(),
                name: "second".into(),
                width: 320,
                height: 240,
                mount_rotation: 0,
            },
        ];
        let mut cfg = DisplayConfig {
            brightness: 100,
            swap_rb: false,
            show_clock: false,
            show_cpu_temp: false,
            show_cpu_usage: false,
            show_gpu_temp: false,
            ..DisplayConfig::default()
        };
        for (id, path) in [("first", &red), ("second", &blue)] {
            cfg.screen_media.insert(
                id.into(),
                MediaConfig {
                    media_kind: MediaKind::Image,
                    media_path: Some(path.to_string_lossy().into()),
                    ..MediaConfig::default()
                },
            );
        }
        let serialized = serde_json::to_string(&cfg).unwrap();
        let restored: DisplayConfig = serde_json::from_str(&serialized).unwrap();
        assert_eq!(restored, cfg);
        let mut bank = RenderSet::prepare(&restored, &targets).unwrap();
        for (entry, color) in bank.entries.iter_mut().zip([0xF800u16, 0x001F]) {
            assert!(!entry.is_animated(&cfg));
            let frame = entry.render_next(&cfg, &telemetry(), false);
            assert!(
                frame
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .all(|&p| u16::from_le_bytes(p) == color)
            );
        }
        assert_eq!(
            cfg.media_for("first").media_path,
            Some(red.to_string_lossy().into())
        );
        assert_eq!(
            cfg.media_for("second").media_path,
            Some(blue.to_string_lossy().into())
        );
    }
    #[test]
    fn changing_one_panel_preserves_the_other_animation_cache_and_position() {
        let gif = per_screen_fixture("animation", "gif");
        let mut encoder = image::codecs::gif::GifEncoder::new(File::create(&gif).unwrap());
        for color in [[0u8, 0, 255, 255], [255u8, 255, 255, 255]] {
            encoder
                .encode_frame(image::Frame::new(image::RgbaImage::from_pixel(
                    8,
                    8,
                    image::Rgba(color),
                )))
                .unwrap();
        }
        drop(encoder);
        let targets = vec![
            crate::usb_display::DisplayTarget {
                id: "first".into(),
                name: "first".into(),
                width: 320,
                height: 240,
                mount_rotation: 0,
            },
            crate::usb_display::DisplayTarget {
                id: "second".into(),
                name: "second".into(),
                width: 320,
                height: 240,
                mount_rotation: 0,
            },
        ];
        let mut cfg = DisplayConfig::default();
        cfg.screen_media.insert(
            "second".into(),
            MediaConfig {
                media_kind: MediaKind::Gif,
                media_path: Some(gif.to_string_lossy().into()),
                ..MediaConfig::default()
            },
        );
        let mut bank = RenderSet::prepare(&cfg, &targets).unwrap();
        assert!(!bank.entries[0].is_animated(&cfg));
        assert!(bank.entries[1].is_animated(&cfg));
        bank.entries[1].render_next(&cfg, &telemetry(), true);
        bank.entries[1].needs_frame = false;
        let original_pointer = bank.entries[1].compositor.frames_rgb565.as_ptr();
        let original_index = bank.entries[1].compositor.frame_index;
        cfg.screen_media.insert(
            "first".into(),
            MediaConfig {
                builtin_theme: BuiltinTheme::Mint,
                ..MediaConfig::default()
            },
        );
        let pending = bank.pending_targets(&cfg, &targets);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "first");
        let prepared = RenderSet::prepare(&cfg, &pending).unwrap();
        bank.commit(&cfg, &targets, prepared).unwrap();
        assert_eq!(
            bank.entries[1].compositor.frames_rgb565.as_ptr(),
            original_pointer
        );
        assert_eq!(bank.entries[1].compositor.frame_index, original_index);
        assert!(!bank.entries[1].needs_frame);
        assert_eq!(bank.entries[0].spec.media.builtin_theme, BuiltinTheme::Mint);
        assert!(bank.matches(&cfg, &targets));
    }
    #[test]
    fn missing_media_falls_back_only_for_the_affected_display() {
        let valid = per_screen_fixture("valid", "png");
        image::RgbImage::from_pixel(8, 8, image::Rgb([0u8, 255, 0]))
            .save(&valid)
            .unwrap();
        let mut cfg = DisplayConfig::default();
        cfg.screen_media.insert(
            "missing".into(),
            MediaConfig {
                media_kind: MediaKind::Image,
                media_path: Some(
                    per_screen_fixture("not-created", "png")
                        .to_string_lossy()
                        .into(),
                ),
                ..MediaConfig::default()
            },
        );
        cfg.screen_media.insert(
            "valid".into(),
            MediaConfig {
                media_kind: MediaKind::Image,
                media_path: Some(valid.to_string_lossy().into()),
                ..MediaConfig::default()
            },
        );
        cfg.restore_missing_media();
        assert_eq!(cfg.media_for("missing").media_kind, MediaKind::Builtin);
        assert_eq!(cfg.media_for("valid").media_kind, MediaKind::Image);
        let old: DisplayConfig =
            serde_json::from_str(r#"{"media_kind":"gif","media_path":"legacy.gif"}"#).unwrap();
        assert!(old.screen_media.is_empty());
        assert_eq!(
            old.media_for("unconfigured-screen").media_path,
            Some("legacy.gif".into())
        );
    }

    #[test]
    fn media_cover_targets_rectangular_pixels_without_borders() {
        let image = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            640,
            360,
            image::Rgb([255, 255, 255]),
        ));
        for (w, h) in [(360, 960), (320, 240)] {
            let frame = resize_cover_to_rgb565(&image, w, h);
            assert_eq!(frame.len(), (w * h) as usize);
            assert!(frame.iter().all(|&p| p == 0xFFFF));
        }
    }
    #[test]
    fn renderer_bank_keeps_separate_native_buffers() {
        let cfg = DisplayConfig::default();
        let targets = vec![
            crate::usb_display::DisplayTarget {
                id: "a".into(),
                name: "a".into(),
                width: 360,
                height: 960,
                mount_rotation: 0,
            },
            crate::usb_display::DisplayTarget {
                id: "b".into(),
                name: "b".into(),
                width: 320,
                height: 240,
                mount_rotation: 0,
            },
        ];
        let bank = RenderSet::prepare(&cfg, &targets).unwrap();
        assert!(bank.matches(&cfg, &targets));
        assert_eq!(bank.entries[0].compositor.out_bytes.len(), 691200);
        assert_eq!(bank.entries[1].compositor.out_bytes.len(), 153600);
        assert!(bank.preview("missing").is_err());
    }

    #[test]
    fn cached_hud_matches_fresh_render_for_builtin_themes_and_dials() {
        for (width, height) in [(320, 240), (240, 320), (360, 960), (960, 360)] {
            for initial_theme in [
                BuiltinTheme::Glacier,
                BuiltinTheme::Daylight,
                BuiltinTheme::Aurora,
                BuiltinTheme::Precision,
            ] {
                let mut cfg = DisplayConfig {
                    media_kind: MediaKind::Builtin,
                    builtin_theme: initial_theme,
                    show_clock: true,
                    show_ram_usage: true,
                    show_cpu_power: true,
                    show_gpu_usage: true,
                    ..DisplayConfig::default()
                };
                let mut t = telemetry();
                let mut cached = FrameCompositor::new(&initial_theme, width, height);

                // Step 0: cold miss records PaintOps; Step 1: hot hit replays cached PaintOps.
                let cold = cached.render_next_rgb565(&cfg, &t, false).to_vec();
                assert!(
                    cached.hud_cache_storage_bytes() > 0,
                    "{width}x{height} {initial_theme:?} should record HUD ops"
                );
                let hot = cached.render_next_rgb565(&cfg, &t, false).to_vec();
                let mut fresh = FrameCompositor::new(&initial_theme, width, height);
                let expected = fresh.render_next_rgb565(&cfg, &t, false).to_vec();
                assert_eq!(cold, expected, "{width}x{height} {initial_theme:?} cold");
                assert_eq!(
                    hot, expected,
                    "{width}x{height} {initial_theme:?} hot replay"
                );

                // Step 2: advance second hand / sweeping arc and telemetry; cache must invalidate.
                t.second = (t.second + 17) % 60;
                t.clock = "15:45".into();
                t.clock_sec = "15:45:49".into();
                t.cpu_temp = Some(63);
                t.cpu_usage = 77;
                t.ram_usage = 68;
                let updated_cold = cached.render_next_rgb565(&cfg, &t, false).to_vec();
                let updated_hot = cached.render_next_rgb565(&cfg, &t, false).to_vec();
                let mut fresh_updated = FrameCompositor::new(&initial_theme, width, height);
                let expected_updated = fresh_updated.render_next_rgb565(&cfg, &t, false).to_vec();
                assert_eq!(
                    updated_cold, expected_updated,
                    "{width}x{height} {initial_theme:?} updated cold"
                );
                assert_eq!(
                    updated_hot, expected_updated,
                    "{width}x{height} {initial_theme:?} updated hot"
                );
                assert_ne!(
                    updated_hot, hot,
                    "{width}x{height} {initial_theme:?} dial/telemetry change must repaint"
                );

                // Step 3: switch theme and HUD flags; cache key must invalidate cleanly.
                let next_theme = if initial_theme == BuiltinTheme::Glacier {
                    BuiltinTheme::Aurora
                } else {
                    BuiltinTheme::Glacier
                };
                cfg.builtin_theme = next_theme;
                cfg.show_gpu_freq = true;
                cfg.show_cpu_power = false;
                let switched_cold = cached.render_next_rgb565(&cfg, &t, false).to_vec();
                let switched_hot = cached.render_next_rgb565(&cfg, &t, false).to_vec();
                let mut fresh_switched = FrameCompositor::new(&initial_theme, width, height);
                let expected_switched = fresh_switched.render_next_rgb565(&cfg, &t, false).to_vec();
                assert_eq!(
                    switched_cold, expected_switched,
                    "{width}x{height} {initial_theme:?}->{next_theme:?} cold"
                );
                assert_eq!(
                    switched_hot, expected_switched,
                    "{width}x{height} {initial_theme:?}->{next_theme:?} hot"
                );
            }
        }
    }

    #[test]
    fn prepare_with_maintenance_isolates_single_screen_decode_failure_and_preserves_siblings() {
        let valid_png = per_screen_fixture("isolated-ok", "png");
        let corrupt_gif = per_screen_fixture("isolated-bad", "gif");
        image::RgbImage::from_pixel(8, 8, image::Rgb([0u8, 255, 0]))
            .save(&valid_png)
            .unwrap();
        std::fs::write(&corrupt_gif, b"not-a-valid-gif-payload").unwrap();

        let targets = vec![
            crate::usb_display::DisplayTarget {
                id: "healthy".into(),
                name: "healthy".into(),
                width: 320,
                height: 240,
                mount_rotation: 0,
            },
            crate::usb_display::DisplayTarget {
                id: "broken".into(),
                name: "broken".into(),
                width: 320,
                height: 240,
                mount_rotation: 0,
            },
        ];
        let mut cfg = DisplayConfig::default();
        cfg.screen_media.insert(
            "healthy".into(),
            MediaConfig {
                media_kind: MediaKind::Image,
                media_path: Some(valid_png.to_string_lossy().into()),
                ..MediaConfig::default()
            },
        );
        cfg.screen_media.insert(
            "broken".into(),
            MediaConfig {
                media_kind: MediaKind::Gif,
                builtin_theme: BuiltinTheme::Aurora,
                media_path: Some(corrupt_gif.to_string_lossy().into()),
            },
        );

        let cancel = Arc::new(AtomicBool::new(false));
        let prepared =
            RenderSet::prepare_with_maintenance(&cfg, &targets, &cancel, || Ok(())).unwrap();
        assert_eq!(prepared.ready.entries.len(), 1);
        assert_eq!(prepared.ready.entries[0].target.id, "healthy");
        assert_eq!(prepared.errors.len(), 1);
        assert_eq!(prepared.errors[0].0, "broken");

        let mut bank = RenderSet::new();
        bank.commit_or_fallback(&cfg, &targets, prepared.ready);
        assert_eq!(bank.entries.len(), 2);
        assert!(bank.matches(&cfg, &targets));
        assert!(!bank.entries[1].is_animated(&cfg));
        assert!(bank.entries[1].needs_frame);
        assert_eq!(bank.entries[1].effective.media_kind, MediaKind::Builtin);
        assert_eq!(bank.entries[1].effective.media_path, None);
        assert_eq!(
            bank.entries[1].effective.builtin_theme,
            BuiltinTheme::Aurora
        );

        // Brightness/HUD changes must not cause the failed screen to retry decoding.
        cfg.brightness = 55;
        cfg.show_ram_usage = true;
        assert!(bank.matches(&cfg, &targets));
        assert!(bank.pending_targets(&cfg, &targets).is_empty());

        // Refresh clears only fallback entries while preserving healthy sibling media.
        let healthy_ptr = bank.entries[0].compositor.frames_rgb565.as_ptr();
        bank.clear_fallbacks();
        assert_eq!(bank.entries.len(), 1);
        assert_eq!(bank.entries[0].target.id, "healthy");
        assert_eq!(
            bank.entries[0].compositor.frames_rgb565.as_ptr(),
            healthy_ptr
        );
        let pending = bank.pending_targets(&cfg, &targets);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "broken");
    }

    #[test]
    fn prepare_with_maintenance_cancels_without_mutating_caller_cancel() {
        let target = crate::usb_display::DisplayTarget {
            id: "screen".into(),
            name: "screen".into(),
            width: 320,
            height: 240,
            mount_rotation: 0,
        };
        let cfg = DisplayConfig::default();

        // Pre-set cancel aborts before decoding.
        let preset_cancel = Arc::new(AtomicBool::new(true));
        let err = RenderSet::prepare_with_maintenance(
            &cfg,
            std::slice::from_ref(&target),
            &preset_cancel,
            || Ok(()),
        )
        .err()
        .expect("preset cancel should abort");
        assert!(err.contains("取消"), "unexpected error: {err}");

        // Maintenance error aborts prepare without mutating caller's cancel flag.
        let caller_cancel = Arc::new(AtomicBool::new(false));
        let err = RenderSet::prepare_with_maintenance(
            &cfg,
            std::slice::from_ref(&target),
            &caller_cancel,
            || Err("USB 已断开".into()),
        )
        .err()
        .expect("maintenance error should abort");
        assert_eq!(err, "USB 已断开");
        assert!(
            !caller_cancel.load(Ordering::Relaxed),
            "prepare_with_maintenance must never mutate caller's cancel flag"
        );
    }

    #[test]
    fn decode_media_frames_cancellable_aborts_when_cancelled() {
        let cancel = AtomicBool::new(true);
        let err = decode_media_frames_cancellable(
            &MediaKind::Gif,
            &BuiltinTheme::Glacier,
            Some("Z:\\missing.gif"),
            24,
            320,
            240,
            VideoDecoder::Ffmpeg,
            None,
            &cancel,
        )
        .err()
        .expect("cancelled decode must return Err");
        assert!(err.contains("取消"), "unexpected error: {err}");
    }

    #[test]
    fn oversized_gif_logical_canvas_is_rejected_without_oom() {
        let path = std::env::temp_dir().join(format!(
            "vk-gpui-giant-gif-header-{}.gif",
            std::process::id()
        ));
        // Minimal GIF89a header with 65535x65535 logical screen descriptor + trailer.
        let giant_gif = [
            b'G', b'I', b'F', b'8', b'9', b'a', 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x3B,
        ];
        std::fs::write(&path, giant_gif).expect("write test gif");
        let cancel = AtomicBool::new(false);
        let result = decode_media_frames_cancellable(
            &MediaKind::Gif,
            &BuiltinTheme::Glacier,
            Some(path.to_str().unwrap()),
            24,
            320,
            240,
            VideoDecoder::Ffmpeg,
            None,
            &cancel,
        );
        let _ = std::fs::remove_file(&path);
        assert!(
            result.is_err(),
            "65535x65535 GIF must be rejected by decoder limits"
        );
    }

    #[test]
    fn extreme_aspect_ratio_cover_crops_before_resize() {
        assert_eq!(crop_cover_rect(10, 50_000, 1600, 600), (0, 24_998, 10, 4));
        let img = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            10,
            50_000,
            image::Rgba([200, 100, 50, 255]),
        ));
        let rgb565 = resize_cover_to_rgb565(&img, 1600, 600);
        assert_eq!(rgb565.len(), 1600 * 600);
        assert_eq!(rgb565[0], pack_rgb565(200, 100, 50));
    }
}
