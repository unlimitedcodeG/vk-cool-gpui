#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod background;
mod ui;
use gpui_kit::*;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use vk_cool_gpui::{engine::Engine, telemetry};
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(root) = args.windows(2).find(|a| a[0] == "--make-fixtures") {
        let root = std::path::Path::new(&root[1]);
        vk_cool_gpui::benchmark::make_fixtures(root).expect("media fixtures");
        vk_cool_gpui::native_video::write_test_clip(&root.join("motion.mp4")).expect("MP4 fixture");
        return;
    }
    if args.iter().any(|a| a == "--bench-render") {
        vk_cool_gpui::benchmark::run_cli(&args);
        return;
    }
    if !telemetry::acquire_single_instance_mutex() {
        return;
    }
    let wake = Arc::new(AtomicBool::new(false));
    let wake_event = wake.clone();
    // Register the wake event listener immediately after acquiring the single-instance mutex,
    // before config disk probes or engine startup, so a concurrent second launch never misses it.
    telemetry::spawn_wake_event_listener(move || wake_event.store(true, Ordering::Relaxed));
    let tray_wake = wake.clone();
    tray_icon::TrayIconEvent::set_event_handler(Some(move |event| {
        if vk_cool_gpui::branding::is_tray_wake_event(&event) {
            tray_wake.store(true, Ordering::Relaxed);
        }
    }));
    let fixed = args.iter().any(|a| a == "--fixed-telemetry");
    let engine = Engine::start(vk_cool_gpui::engine::load_config(), fixed);
    let deadline = args
        .windows(2)
        .find(|a| a[0] == "--duration-ms")
        .and_then(|a| a[1].parse::<u64>().ok())
        .map(|ms| Instant::now() + Duration::from_millis(ms));
    let cycle_test = args.iter().any(|a| a == "--cycle-test");
    let mut background_mode = args.iter().any(|a| a == "--hidden" || a == "--silent");
    let mut foreground_on_open = false;
    let mut windows_opened = 0;
    loop {
        if background_mode {
            match background::run(&engine, &wake, deadline, cycle_test) {
                background::Action::Quit => break,
                background::Action::Show => {
                    foreground_on_open = true;
                }
            }
        }
        let requested = Arc::new(AtomicBool::new(false));
        let next = requested.clone();
        let ui_engine = engine.clone();
        let ui_wake = wake.clone();
        let should_foreground = std::mem::take(&mut foreground_on_open);
        let ui_args = args
            .iter()
            .filter(|a| a.as_str() != "--hidden" && a.as_str() != "--silent")
            .cloned()
            .collect::<Vec<_>>();
        engine.send(vk_cool_gpui::engine::Command::Visibility(true));
        application().with_assets(assets::Assets).run(move |cx| {
            init(cx);
            ui::apply_theme(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1120.), px(720.)),
                    cx,
                ))),
                window_min_size: Some(size(px(960.), px(680.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(if std::env::var_os("VK_GPUI_BENCH_NAMESPACE").is_some() {
                        "VK-Cool GPUI · 基准预览".into()
                    } else {
                        "VK-Cool GPUI".into()
                    }),
                    ..Default::default()
                }),
                app_id: Some("VK-Cool-GPUI".into()),
                ..Default::default()
            };
            open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    ui::NativeApp::new(
                        ui_engine,
                        window,
                        cx,
                        &ui_args,
                        ui_wake,
                        next,
                        should_foreground,
                    )
                })
            })
            .expect("open native window");
        });
        windows_opened += 1;
        if cycle_test && windows_opened >= 3 {
            break;
        }
        if !requested.load(Ordering::Relaxed) || engine.is_stopped() {
            break;
        }
        background_mode = true;
    }
    if cycle_test && let Some(path) = args.windows(2).find(|a| a[0] == "--lifecycle-result") {
        let _ = std::fs::write(
            &path[1],
            serde_json::json!({"windows_opened":windows_opened,"engine_frames":engine.state.lock().frames}).to_string(),
        );
    }
    engine.shutdown();
    telemetry::stop_wake_event_listener();
    telemetry::release_single_instance_mutex();
}
