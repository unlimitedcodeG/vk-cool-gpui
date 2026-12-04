//! Reproducible headless renderer measurements, without touching USB.
use crate::{
    compositor::{DisplayConfig, RenderSet},
    engine::{fixture_telemetry, mock_targets},
};
use serde_json::json;
use std::{hint::black_box, path::Path, time::Instant};

pub fn run_cli(args: &[String]) {
    let result = run();
    let out = args
        .windows(2)
        .find(|a| a[0] == "--bench-render")
        .map(|a| a[1].as_str())
        .unwrap_or("render-benchmark.json");
    std::fs::write(out, serde_json::to_vec_pretty(&result).unwrap()).expect("write benchmark");
}
pub fn run() -> serde_json::Value {
    let cfg = DisplayConfig::default();
    let telemetry = fixture_telemetry();
    let mut cases = Vec::new();
    for (name, targets) in [
        ("320x240", vec![mock_targets().remove(1)]),
        ("960x360_rotated", vec![mock_targets().remove(0)]),
        ("two_displays", mock_targets()),
    ] {
        let start = Instant::now();
        let mut set = RenderSet::prepare(&cfg, &targets).unwrap();
        let prepare_ms = start.elapsed().as_secs_f64() * 1000.0;
        for _ in 0..50 {
            for entry in &mut set.entries {
                black_box(entry.render_next(&cfg, &telemetry, false));
            }
        }
        let mut compose = Vec::new();
        let mut full = Vec::new();
        for _ in 0..500 {
            let start = Instant::now();
            for entry in &mut set.entries {
                black_box(entry.render_next(&cfg, &telemetry, false));
            }
            compose.push(start.elapsed().as_secs_f64() * 1000.0);
            let start = Instant::now();
            for entry in &mut set.entries {
                black_box(entry.render_next(&cfg, &telemetry, false));
                black_box(entry.compositor.current_preview());
            }
            full.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        cases.push(json!({"case":name,"samples":500,"warmup_frames":50,"prepare_ms":prepare_ms,"hud_command_cache_bytes":set.entries.iter().map(|e|e.compositor.hud_cache_storage_bytes()).sum::<usize>(),"compose":stats(compose),"compose_rotate_preview":stats(full)}));
    }
    build_report(cases)
}
fn build_profile() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    }
}
fn build_report(cases: Vec<serde_json::Value>) -> serde_json::Value {
    json!({"schema":1,"mode":"headless_no_usb_fixed_telemetry","build":build_profile(),"timestamp":chrono::Utc::now().to_rfc3339(),"cases":cases})
}
fn stats(mut values: Vec<f64>) -> serde_json::Value {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    json!({"mean_ms":values.iter().sum::<f64>()/n as f64,"p50_ms":values[n/2],"p95_ms":values[(n as f64*0.95) as usize],"p99_ms":values[(n as f64*0.99) as usize]})
}

pub fn make_fixtures(root: &Path) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let mut encoder = image::codecs::gif::GifEncoder::new(
        std::fs::File::create(root.join("motion.gif")).map_err(|e| e.to_string())?,
    );
    encoder
        .set_repeat(image::codecs::gif::Repeat::Infinite)
        .map_err(|e| e.to_string())?;
    for frame in 0..24u32 {
        let rgba = image::RgbaImage::from_fn(320, 240, |x, y| {
            let bar = (x + frame * 9) % 320 < 65;
            image::Rgba([
                if bar { 220 } else { 30 },
                ((y * 200 / 240 + frame * 3) % 256) as u8,
                ((x * 180 / 320 + frame * 4) % 256) as u8,
                255,
            ])
        });
        if frame == 0 {
            rgba.save(root.join("still.png"))
                .map_err(|e| e.to_string())?;
        }
        encoder
            .encode_frame(image::Frame::from_parts(
                rgba,
                0,
                0,
                image::Delay::from_numer_denom_ms(1000, 24),
            ))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cached_hud_matches_fresh_render_and_invalidates_for_telemetry_and_flags() {
        use crate::compositor::{BuiltinTheme, DecodedMedia, FrameCompositor, MediaKind};
        for (width, height) in [(320, 240), (240, 320), (960, 360)] {
            let mut cfg = DisplayConfig {
                media_kind: MediaKind::Image,
                show_ram_usage: true,
                ..Default::default()
            };
            let mut t = fixture_telemetry();
            let mut cached = FrameCompositor::new(&BuiltinTheme::Glacier, width, height);
            for step in 0..4u16 {
                if step == 2 {
                    t.cpu_usage = 72;
                    t.ram_usage = 60;
                    t.clock = "17:40".into();
                    t.hour = 17;
                    t.minute = 40;
                    t.second = 51;
                }
                if step == 3 {
                    cfg.show_gpu_temp = false;
                    cfg.show_cpu_power = true;
                }
                let frame = (0..width * height)
                    .map(|i| (i as u16).wrapping_mul(19).wrapping_add(step * 251))
                    .collect::<Vec<_>>();
                cached.replace_media(DecodedMedia {
                    width,
                    height,
                    frames_rgb565: vec![frame.clone()],
                });
                let actual = cached.render_next_rgb565(&cfg, &t, false).to_vec();
                let mut fresh = FrameCompositor::new(&BuiltinTheme::Glacier, width, height);
                fresh.replace_media(DecodedMedia {
                    width,
                    height,
                    frames_rgb565: vec![frame],
                });
                assert_eq!(
                    actual,
                    fresh.render_next_rgb565(&cfg, &t, false),
                    "{width}x{height} step {step}"
                );
            }
        }
    }
    #[test]
    fn default_decoder_is_ffmpeg_and_old_configs_remain_compatible() {
        let cfg: DisplayConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg.video_decoder, crate::compositor::VideoDecoder::Ffmpeg);
        assert!(serde_json::to_string(&cfg).unwrap().contains("ffmpeg"));
    }
    #[test]
    fn benchmark_report_schema_and_build_profile_match_compilation_mode() {
        let report = build_report(Vec::new());
        assert_eq!(report["schema"], 1);
        assert_eq!(report["mode"], "headless_no_usb_fixed_telemetry");
        assert_eq!(
            report["build"],
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
        );
        assert!(report["timestamp"].is_string());
        assert!(report["cases"].is_array());
    }
    #[test]
    fn ffmpeg_streaming_decodes_native_sizes_and_reports_bad_input() {
        let ffmpeg =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/ffmpeg/ffmpeg.exe");
        if !ffmpeg.exists() {
            eprintln!(
                "FFmpeg compatibility fixture not installed; run tools setup before this check"
            );
            return;
        }
        let path = std::env::temp_dir().join(format!("vk-gpui-ffmpeg-{}.mp4", std::process::id()));
        crate::native_video::write_test_clip(&path).unwrap();
        let ffmpeg = ffmpeg.to_str().unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let frames = crate::ffmpeg_video::decode(
            path.to_str().unwrap(),
            30,
            60,
            960,
            360,
            Some(ffmpeg),
            &cancel,
        )
        .unwrap();
        assert!(frames.len() >= 58);
        assert_eq!(frames[0].len(), 960 * 360);
        assert_ne!(frames[0], frames[20]);
        assert!(
            crate::ffmpeg_video::decode(
                "Z:\\missing-video.mp4",
                30,
                1,
                320,
                240,
                Some(ffmpeg),
                &cancel,
            )
            .is_err()
        );
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn image_and_gif_use_native_dimensions() {
        let root = std::env::temp_dir().join(format!("vk-gpui-media-test-{}", std::process::id()));
        make_fixtures(&root).unwrap();
        for name in ["still.png", "motion.gif"] {
            let mut cfg = DisplayConfig {
                media_path: Some(root.join(name).to_string_lossy().into_owned()),
                ..Default::default()
            };
            cfg.normalize_media();
            let set = RenderSet::prepare(&cfg, &mock_targets()).unwrap();
            assert_eq!(set.entries[0].compositor.width, 960);
            assert_eq!(set.entries[1].compositor.width, 320);
            assert_eq!(
                set.entries[1].compositor.frame_count(),
                if name.ends_with("gif") { 24 } else { 1 }
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn invalid_video_fails_without_external_process() {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        assert!(
            crate::native_video::decode("Z:\\does-not-exist.mp4", 24, 1, 320, 240, &cancel)
                .is_err()
        );
    }
    #[test]
    fn h264_mp4_decodes_at_24_and_resamples_to_30() {
        let path = std::env::temp_dir().join(format!("vk-gpui-test-{}.mp4", std::process::id()));
        crate::native_video::write_test_clip(&path).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let frames =
            crate::native_video::decode(path.to_str().unwrap(), 24, 48, 320, 240, &cancel).unwrap();
        assert!(frames.len() >= 46);
        assert_eq!(frames[0].len(), 320 * 240);
        assert_ne!(frames[0], frames[20]);
        let faster =
            crate::native_video::decode(path.to_str().unwrap(), 30, 60, 240, 320, &cancel).unwrap();
        assert!(faster.len() >= 58);
        assert_eq!(faster[0].len(), 240 * 320);
        std::fs::remove_file(path).unwrap();
    }
}
