//! Native-size layouts for rectangular panels. Coordinates are physical pixels.
use crate::compositor::{BuiltinTheme, DisplayConfig, MediaKind};
use crate::telemetry::TelemetrySnapshot;
use ab_glyph::{Font, FontArc, PxScale, ScaleFont, point};
use std::f32::consts::{PI, TAU};

type Color = [u8; 3];
fn pack(c: Color) -> u16 {
    ((c[0] as u16 & 248) << 8) | ((c[1] as u16 & 252) << 3) | (c[2] as u16 >> 3)
}
fn palette(theme: BuiltinTheme) -> (Color, Color, Color, Color) {
    match theme {
        BuiltinTheme::Glacier => (
            [237, 246, 251],
            [255, 255, 255],
            [15, 23, 42],
            [2, 132, 199],
        ),
        BuiltinTheme::Daylight => (
            [246, 242, 236],
            [255, 253, 249],
            [28, 25, 23],
            [220, 38, 38],
        ),
        BuiltinTheme::Sky => (
            [224, 244, 255],
            [247, 253, 255],
            [12, 45, 72],
            [14, 165, 233],
        ),
        BuiltinTheme::Mint => ([231, 247, 238], [248, 255, 251], [6, 64, 45], [5, 150, 105]),
        BuiltinTheme::Aurora => ([10, 21, 38], [18, 35, 55], [240, 249, 255], [45, 212, 191]),
        BuiltinTheme::Precision => ([13, 18, 30], [23, 31, 46], [241, 245, 249], [248, 113, 113]),
    }
}

pub fn background(theme: BuiltinTheme, width: u32, height: u32) -> Vec<u16> {
    let (bg, _, _, accent) = palette(theme);
    let mut pixels = vec![0; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            let glow = (1.0
                - ((x as f32 / width as f32 - 0.5).powi(2)
                    + (y as f32 / height as f32 - 0.25).powi(2))
                .sqrt())
            .max(0.0)
                * 0.12;
            let mut c = bg;
            for i in 0..3 {
                c[i] = (bg[i] as f32 * (1.0 - glow) + accent[i] as f32 * glow) as u8;
            }
            pixels[(y * width + x) as usize] = pack(c);
        }
    }
    pixels
}

#[derive(Clone)]
pub enum PaintOp {
    Fill {
        index: u32,
        length: u32,
        color: u16,
    },
    Blend {
        index: u32,
        color: Color,
        alpha: f32,
    },
}
fn blend(pixel: &mut u16, c: Color, a: f32) {
    if a <= 0.0 {
        return;
    }
    if a >= 1.0 {
        *pixel = pack(c);
        return;
    }
    let old = [
        ((*pixel >> 11) & 31) as f32 * 255.0 / 31.0,
        ((*pixel >> 5) & 63) as f32 * 255.0 / 63.0,
        (*pixel & 31) as f32 * 255.0 / 31.0,
    ];
    let mut result = [0; 3];
    for i in 0..3 {
        result[i] = (old[i] * (1.0 - a) + c[i] as f32 * a) as u8;
    }
    *pixel = pack(result);
}
pub fn replay(pixels: &mut [u16], ops: &[PaintOp]) {
    for op in ops {
        match op {
            PaintOp::Fill {
                index,
                length,
                color,
            } => {
                pixels[*index as usize..*index as usize + *length as usize].fill(*color);
            }
            PaintOp::Blend {
                index,
                color,
                alpha,
            } => blend(&mut pixels[*index as usize], *color, *alpha),
        }
    }
}
struct Canvas<'a> {
    pixels: &'a mut [u16],
    width: u32,
    height: u32,
    font: Option<&'a FontArc>,
    ops: Option<&'a mut Vec<PaintOp>>,
}
impl Canvas<'_> {
    fn pixel(&mut self, x: i32, y: i32, c: Color, a: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || a <= 0.0 {
            return;
        }
        let index = (y as u32 * self.width + x as u32) as usize;
        let alpha = a.clamp(0.0, 1.0);
        if let Some(ops) = self.ops.as_mut() {
            if alpha >= 1.0 {
                let packed = pack(c);
                match ops.last_mut() {
                    Some(PaintOp::Fill {
                        index: start,
                        length,
                        color,
                    }) if *color == packed
                        && *length < u32::MAX
                        && *start as usize + *length as usize == index =>
                    {
                        *length += 1;
                    }
                    _ => ops.push(PaintOp::Fill {
                        index: index as u32,
                        length: 1,
                        color: packed,
                    }),
                }
            } else {
                ops.push(PaintOp::Blend {
                    index: index as u32,
                    color: c,
                    alpha,
                });
            }
        }
        blend(&mut self.pixels[index], c, alpha);
    }
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Color) {
        for py in y.max(0.0) as i32..(y + h).ceil().min(self.height as f32) as i32 {
            for px in x.max(0.0) as i32..(x + w).ceil().min(self.width as f32) as i32 {
                let dx = ((px as f32 + 0.5 - (x + w / 2.0)).abs() - (w / 2.0 - r)).max(0.0);
                let dy = ((py as f32 + 0.5 - (y + h / 2.0)).abs() - (h / 2.0 - r)).max(0.0);
                self.pixel(
                    px,
                    py,
                    c,
                    (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0),
                );
            }
        }
    }
    fn line(&mut self, x: f32, y: f32, xx: f32, yy: f32, thickness: f32, c: Color) {
        let (dx, dy) = (xx - x, yy - y);
        let len = dx * dx + dy * dy;
        let r = thickness / 2.0;
        for py in (y.min(yy) - r - 1.0).max(0.0) as i32
            ..(y.max(yy) + r + 1.0).min(self.height as f32) as i32
        {
            for px in (x.min(xx) - r - 1.0).max(0.0) as i32
                ..(x.max(xx) + r + 1.0).min(self.width as f32) as i32
            {
                let t = if len > 0.0 {
                    (((px as f32 + 0.5 - x) * dx + (py as f32 + 0.5 - y) * dy) / len)
                        .clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let d = ((px as f32 + 0.5 - x - t * dx).powi(2)
                    + (py as f32 + 0.5 - y - t * dy).powi(2))
                .sqrt();
                if d < r + 1.0 {
                    self.pixel(px, py, c, (r + 0.5 - d).clamp(0.0, 1.0));
                }
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn ring(&mut self, cx: f32, cy: f32, r: f32, stroke: f32, start: f32, end: f32, c: Color) {
        for y in (cy - r - stroke).max(0.0) as i32..(cy + r + stroke).min(self.height as f32) as i32
        {
            for x in
                (cx - r - stroke).max(0.0) as i32..(cx + r + stroke).min(self.width as f32) as i32
            {
                let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                let angle = (dy.atan2(dx) + PI / 2.0).rem_euclid(TAU);
                if angle >= start && angle <= end {
                    self.pixel(
                        x,
                        y,
                        c,
                        (stroke / 2.0 + 0.5 - ((dx * dx + dy * dy).sqrt() - r).abs())
                            .clamp(0.0, 1.0),
                    );
                }
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn text(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        mut size: f32,
        max_width: f32,
        c: Color,
        center: bool,
    ) {
        let Some(font) = self.font.cloned() else {
            return;
        };
        let measure = |size: f32| {
            let f = font.as_scaled(PxScale::from(size));
            text.chars()
                .map(|ch| f.h_advance(f.glyph_id(ch)))
                .sum::<f32>()
        };
        let width = measure(size);
        if width > max_width && width > 0.0 {
            size *= max_width / width;
        }
        let f = font.as_scaled(PxScale::from(size));
        let mut at = if center { x - measure(size) / 2.0 } else { x };
        for ch in text.chars() {
            let mut glyph = f.scaled_glyph(ch);
            glyph.position = point(at, y + f.ascent());
            at += f.h_advance(glyph.id);
            if let Some(outline) = font.outline_glyph(glyph) {
                let bounds = outline.px_bounds();
                outline.draw(|xx, yy, a| {
                    self.pixel(
                        bounds.min.x as i32 + xx as i32,
                        bounds.min.y as i32 + yy as i32,
                        c,
                        a,
                    )
                });
            }
        }
    }
}

fn metrics(cpu: bool, cfg: &DisplayConfig, t: &TelemetrySnapshot) -> Vec<String> {
    let mut lines = Vec::new();
    if cpu {
        if cfg.show_cpu_temp {
            lines.push(format!(
                "TEMP  {}",
                t.cpu_temp
                    .map(|n| format!("{n}°C"))
                    .unwrap_or("--°C".into())
            ));
        }
        if cfg.show_cpu_usage {
            lines.push(format!("LOAD  {}%", t.cpu_usage));
        }
        if cfg.show_cpu_power {
            lines.push(format!(
                "POWER {}",
                t.cpu_power_w
                    .map(|n| format!("{n} W"))
                    .unwrap_or("-- W".into())
            ));
        }
        if cfg.show_cpu_freq {
            lines.push(format!(
                "CLOCK {}",
                t.cpu_freq_ghz
                    .map(|n| format!("{n:.2} GHz"))
                    .unwrap_or("-- GHz".into())
            ));
        }
    } else {
        if cfg.show_gpu_temp {
            lines.push(format!(
                "TEMP  {}",
                t.gpu_temp
                    .map(|n| format!("{n}°C"))
                    .unwrap_or("--°C".into())
            ));
        }
        if cfg.show_gpu_usage {
            lines.push(format!(
                "LOAD  {}",
                t.gpu_usage.map(|n| format!("{n}%")).unwrap_or("--%".into())
            ));
        }
        if cfg.show_gpu_power {
            lines.push(format!(
                "POWER {}",
                t.gpu_power_w
                    .map(|n| format!("{n} W"))
                    .unwrap_or("-- W".into())
            ));
        }
        if cfg.show_gpu_freq {
            lines.push(format!(
                "CLOCK {}",
                t.gpu_freq_mhz
                    .map(|n| format!("{n} MHz"))
                    .unwrap_or("-- MHz".into())
            ));
        }
    }
    lines
}

pub fn hud(
    pixels: &mut [u16],
    width: u32,
    height: u32,
    font: Option<&FontArc>,
    cfg: &DisplayConfig,
    t: &TelemetrySnapshot,
) {
    hud_with_ops(pixels, width, height, font, cfg, t, None);
}
pub fn record_hud(
    pixels: &mut [u16],
    width: u32,
    height: u32,
    font: Option<&FontArc>,
    cfg: &DisplayConfig,
    t: &TelemetrySnapshot,
    ops: &mut Vec<PaintOp>,
) {
    hud_with_ops(pixels, width, height, font, cfg, t, Some(ops));
}
fn hud_with_ops(
    pixels: &mut [u16],
    width: u32,
    height: u32,
    font: Option<&FontArc>,
    cfg: &DisplayConfig,
    t: &TelemetrySnapshot,
    ops: Option<&mut Vec<PaintOp>>,
) {
    let builtin = cfg.media_kind == MediaKind::Builtin;
    let theme = if builtin {
        cfg.builtin_theme
    } else {
        BuiltinTheme::Precision
    };
    let (_, card, fg, accent) = palette(theme);
    let mut c = Canvas {
        pixels,
        width,
        height,
        font,
        ops,
    };
    let (w, h) = (width as f32, height as f32);
    let tall = h > w * 1.5;
    let wide = w > h * 1.8;
    let s = w.min(h) / 320.0;
    let pad = 12.0 * s;
    let cpu = metrics(true, cfg, t);
    let gpu = metrics(false, cfg, t);
    for (index, (title, lines, color)) in [("CPU", cpu, [2, 132, 199]), ("GPU", gpu, [5, 150, 105])]
        .into_iter()
        .enumerate()
    {
        if lines.is_empty() {
            continue;
        }
        if wide && builtin {
            let cw = (w - h * 1.15) / 2.0 - 2.0 * pad;
            let ch = (h - 2.0 * pad - 44.0 * s).min(180.0 * s);
            let x = if index == 0 { pad } else { w - pad - cw };
            let y = (h - ch) / 2.0 - 12.0 * s;
            c.rect(x, y, cw, ch, 12.0 * s, card);
            c.text(
                title,
                x + 16.0 * s,
                y + 14.0 * s,
                20.0 * s,
                cw - 32.0 * s,
                color,
                false,
            );
            for (i, line) in lines.iter().enumerate() {
                c.text(
                    line,
                    x + 16.0 * s,
                    y + (54.0 + i as f32 * 29.0) * s,
                    23.0 * s,
                    cw - 32.0 * s,
                    fg,
                    false,
                );
            }
        } else if tall {
            let has_footer = (!builtin && cfg.show_clock) || cfg.show_ram_usage;
            let footer_reserve = if has_footer {
                pad + 30.0 * s + 8.0 * s
            } else {
                pad
            };
            let start_y = if builtin { h * 0.52 } else { pad };
            let gap = (14.0 * s).min(((h - start_y - footer_reserve) * 0.08).max(4.0));
            let avail_for_two = (h - start_y - footer_reserve - gap).max(40.0);
            let ch = (142.0 * s).min(avail_for_two / 2.0);
            let card_scale = (ch / (142.0 * s)).min(1.0);
            let y = start_y + index as f32 * (ch + gap);
            c.rect(pad, y, w - 2.0 * pad, ch, 12.0 * s * card_scale, card);
            c.text(
                title,
                pad + 16.0 * s,
                y + 12.0 * s * card_scale,
                (18.0 * s * card_scale).max(11.0),
                w - 4.0 * pad,
                color,
                false,
            );
            for (i, line) in lines.iter().enumerate() {
                c.text(
                    line,
                    pad + 16.0 * s,
                    y + (42.0 + i as f32 * 23.0) * s * card_scale,
                    (19.0 * s * card_scale).max(11.0),
                    w - 4.0 * pad,
                    fg,
                    false,
                );
            }
        } else {
            let cw = (w - 3.0 * pad) / 2.0;
            let x = pad + index as f32 * (cw + pad);
            c.rect(x, pad, cw, 45.0 * s, 8.0 * s, card);
            c.text(
                title,
                x + 8.0 * s,
                pad + 4.0 * s,
                11.0 * s,
                cw - 16.0 * s,
                color,
                false,
            );
            for (i, pair) in lines.chunks(2).enumerate() {
                let line = pair
                    .iter()
                    .map(|m| m.split_once(' ').map(|(_, v)| v.trim()).unwrap_or(m))
                    .collect::<Vec<_>>()
                    .join(" · ");
                c.text(
                    &line,
                    x + 8.0 * s,
                    pad + (18.0 + i as f32 * 12.0) * s,
                    12.0 * s,
                    cw - 16.0 * s,
                    fg,
                    false,
                );
            }
        }
    }
    if builtin && cfg.show_clock {
        let (cx, cy, r) = if tall {
            (w / 2.0, h * 0.28, w * 0.40)
        } else if wide {
            (w / 2.0, h * 0.46, h * 0.37)
        } else {
            (w / 2.0, h * 0.56, (h * 0.30).min(w * 0.30))
        };
        c.ring(
            cx,
            cy,
            r,
            2.0 * s,
            0.0,
            TAU,
            if theme.is_light() {
                [185, 201, 213]
            } else {
                [55, 72, 92]
            },
        );
        for tick in 0..60 {
            let a = tick as f32 * TAU / 60.0 - PI / 2.0;
            let inner = r - if tick % 5 == 0 { 10.0 * s } else { 4.0 * s };
            c.line(
                cx + a.cos() * inner,
                cy + a.sin() * inner,
                cx + a.cos() * (r - 1.0),
                cy + a.sin() * (r - 1.0),
                if tick % 5 == 0 { 2.0 * s } else { 1.0 * s },
                accent,
            );
        }
        if matches!(
            theme,
            BuiltinTheme::Glacier | BuiltinTheme::Mint | BuiltinTheme::Precision
        ) {
            for (value, length, stroke, color) in [
                (
                    (t.hour % 12) as f32 / 12.0 + t.minute as f32 / 720.0,
                    0.46,
                    4.5,
                    fg,
                ),
                (t.minute as f32 / 60.0, 0.70, 3.0, fg),
                (t.second as f32 / 60.0, 0.82, 1.5, accent),
            ] {
                let a = value * TAU - PI / 2.0;
                c.line(
                    cx,
                    cy,
                    cx + a.cos() * r * length,
                    cy + a.sin() * r * length,
                    stroke * s,
                    color,
                );
            }
            c.text(&t.clock, cx, cy + r * 0.35, 22.0 * s, r * 1.3, fg, true);
        } else {
            c.ring(
                cx,
                cy,
                r,
                4.0 * s,
                0.0,
                t.second as f32 / 60.0 * TAU,
                accent,
            );
            c.text(
                &t.clock,
                cx,
                cy - 24.0 * s,
                if tall || wide { 55.0 * s } else { 39.0 * s },
                r * 1.6,
                fg,
                true,
            );
            c.text(
                &format!(":{:02}", t.second),
                cx,
                cy + 23.0 * s,
                23.0 * s,
                r,
                accent,
                true,
            );
        }
        c.text(&t.date_str, cx, cy + r * 0.62, 12.0 * s, r * 1.6, fg, true);
    }
    let mut footer = Vec::new();
    if !builtin && cfg.show_clock {
        footer.push(t.clock.clone());
    }
    if cfg.show_ram_usage {
        footer.push(format!("RAM {}%", t.ram_usage));
    }
    if !footer.is_empty() {
        c.rect(
            pad,
            h - pad - 30.0 * s,
            w - 2.0 * pad,
            30.0 * s,
            8.0 * s,
            card,
        );
        c.text(
            &footer.join("    ·    "),
            w / 2.0,
            h - pad - 25.0 * s,
            16.0 * s,
            w - 4.0 * pad,
            accent,
            true,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portrait_272x480_tall_hud_fits_above_ram_footer_without_overflow() {
        let cfg = DisplayConfig {
            show_cpu_temp: true,
            show_cpu_usage: true,
            show_cpu_power: true,
            show_cpu_freq: true,
            show_gpu_temp: true,
            show_gpu_usage: true,
            show_gpu_power: true,
            show_gpu_freq: true,
            show_ram_usage: true,
            show_clock: true,
            ..Default::default()
        };
        let t = crate::engine::fixture_telemetry();

        let (width, height) = (272u32, 480u32);
        let mut pixels = background(BuiltinTheme::Glacier, width, height);
        let mut ops = Vec::new();
        record_hud(&mut pixels, width, height, None, &cfg, &t, &mut ops);
        // Verify recorded card pixels exist above the footer band and GPU card never overlaps RAM bar.
        let s = 272.0f32 / 320.0;
        let pad = 12.0 * s;
        let footer_top = (480.0 - pad - 30.0 * s) as u32;
        let gpu_start_y = 340u32;
        let has_gpu_card_pixels = ops.iter().any(|op| {
            let y = match *op {
                PaintOp::Fill { index, .. } | PaintOp::Blend { index, .. } => index / width,
            };
            y >= gpu_start_y && y < footer_top - 4
        });
        assert!(has_gpu_card_pixels, "expected GPU card pixels above footer");
        // Ensure gap between GPU card bottom and RAM footer top has no card pixels.
        let gap_y = footer_top - 3;
        let overlap_in_gap = ops.iter().any(|op| {
            let y = match *op {
                PaintOp::Fill { index, .. } | PaintOp::Blend { index, .. } => index / width,
            };
            y == gap_y
        });
        assert!(
            !overlap_in_gap,
            "GPU card must not overflow into the gap above RAM footer (y={gap_y})"
        );
    }
}
