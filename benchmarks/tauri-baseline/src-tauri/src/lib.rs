mod compositor;
mod display_geometry;
mod ms9132;
mod native_renderer;
mod pawnio;
mod telemetry;
mod usb_display;

use compositor::{DisplayConfig, RenderSet};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};
use telemetry::{
    acquire_single_instance_mutex, bring_hwnd_to_foreground, is_elevated, relaunch_as_admin,
    release_single_instance_mutex, spawn_wake_event_listener, TelemetryCollector,
    TelemetrySnapshot,
};
use usb_display::{DeviceStatus, UsbDisplay};

#[derive(Debug, Clone, serde::Serialize)]
pub struct AppStateSnapshot {
    pub config: DisplayConfig,
    pub telemetry: TelemetrySnapshot,
    pub device: DeviceStatus,
    pub cached_frames: usize,
    pub views: Vec<display_geometry::DisplayView>,
}

pub struct SharedEngine {
    pub config: Mutex<DisplayConfig>,
    pub telemetry: Mutex<TelemetrySnapshot>,
    pub device: Mutex<DeviceStatus>,
    pub compositor: Mutex<RenderSet>,
    pub config_revision: AtomicU64,
    pub config_dirty: AtomicBool,
    pub force_quit: AtomicBool,
}

fn config_file_path() -> PathBuf {
    if let Some(root)=std::env::var_os("VK_GPUI_CONFIG_DIR") { return PathBuf::from(root).join("config.json"); }
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(base).join("VK-Cool-GPUI-Baseline").join("config.json")
}

fn load_persisted_config() -> DisplayConfig {
    let path = config_file_path();
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Ok(mut cfg) = serde_json::from_str::<DisplayConfig>(&text) {
            cfg.restore_missing_media();
            return cfg;
        }
    }
    DisplayConfig::default()
}

fn save_persisted_config(cfg: &DisplayConfig) {
    let path = config_file_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(path, json);
    }
}

impl SharedEngine {
    pub fn new() -> Self {
        let cfg = load_persisted_config();
        let initial_telemetry = baseline_telemetry();
        let compositor = RenderSet::new();
        Self {
            config: Mutex::new(cfg),
            telemetry: Mutex::new(initial_telemetry),
            device: Mutex::new(DeviceStatus {
                connected: false,
                device_name: "USB LCD".to_string(),
                resolution: "--".to_string(),
                error: Some("正在连接设备...".to_string()),
                targets: Vec::new(),
            }),
            compositor: Mutex::new(compositor),
            config_revision: AtomicU64::new(0),
            config_dirty: AtomicBool::new(true),
            force_quit: AtomicBool::new(false),
        }
    }
}

fn spawn_engine_loop(engine: Arc<SharedEngine>) {
    std::thread::spawn(move || {
        let mut usb = UsbDisplay::new();
        let _ = usb.connect();
        *engine.device.lock() = usb.status();

        let mut last_telemetry = Instant::now() - Duration::from_secs(2);
        let mut last_reconnect = Instant::now();

        loop {
            if engine.force_quit.load(Ordering::Relaxed) {
                usb.disconnect();
                break;
            }

            let telemetry_changed = last_telemetry.elapsed() >= Duration::from_millis(1000);
            if telemetry_changed {
                let snap = baseline_telemetry();
                *engine.telemetry.lock() = snap;
                last_telemetry = Instant::now();
            }

            let cfg = engine.config.lock().clone();
            if usb.keep_alive().is_err() {
                *engine.device.lock() = usb.status();
            }
            if !usb.is_connected() {
                if last_reconnect.elapsed() >= Duration::from_secs(3) {
                    let _ = usb.connect();
                    *engine.device.lock() = usb.status();
                    last_reconnect = Instant::now();
                    engine.config_dirty.store(true, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }

            let targets = usb.targets();
            if !engine.compositor.lock().matches(&cfg, &targets) {
                match RenderSet::prepare_with_maintenance(&cfg, &targets, || {
                    if engine.force_quit.load(Ordering::Relaxed) {
                        return Err("程序正在退出".into());
                    }
                    usb.keep_alive()
                }) {
                    Ok(renderers) => {
                        let current = engine.config.lock();
                        if *current == cfg {
                            *engine.compositor.lock() = renderers;
                            engine.config_dirty.store(true, Ordering::Relaxed);
                        } else {
                            continue;
                        }
                    }
                    Err(error) => {
                        let mut device = usb.status();
                        device.error = Some(error);
                        *engine.device.lock() = device;
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                }
            }
            let telem = engine.telemetry.lock().clone();
            if !cfg.pushing {
                for entry in &mut engine.compositor.lock().entries {
                    entry.render_next(&cfg, &telem, false);
                }
                std::thread::sleep(Duration::from_millis(120));
                continue;
            }
            let dirty = engine.config_dirty.swap(false, Ordering::Relaxed);
            let frame_start = Instant::now();
            let mut comp = engine.compositor.lock();
            let mut any_animated = false;
            for entry in &mut comp.entries {
                let animated = entry.is_animated(&cfg);
                any_animated |= animated;
                if !animated && !dirty && !telemetry_changed && !entry.needs_frame {
                    continue;
                }
                let target_id = entry.target.id.clone();
                let frame = entry.render_next(&cfg, &telem, animated);
                let sent = usb.push_frame(&target_id, frame).is_ok();
                entry.needs_frame = !sent;
                if !sent && !usb.is_connected() {
                    break;
                }
            }
            drop(comp);
            *engine.device.lock() = usb.status();
            let interval = if any_animated {
                Duration::from_millis((1000 / cfg.fps.clamp(10, 60)) as u64)
            } else {
                Duration::from_millis(180)
            };
            if let Some(wait) = interval.checked_sub(frame_start.elapsed()) {
                std::thread::sleep(wait);
            }
        }
    });
}

fn snapshot(engine: &SharedEngine) -> AppStateSnapshot {
    let config = engine.config.lock().clone();
    let device = engine.device.lock().clone();
    let views = display_geometry::views(&device.targets, &config.screen_orientations);
    AppStateSnapshot {
        config,
        device,
        views,
        telemetry: engine.telemetry.lock().clone(),
        cached_frames: engine.compositor.lock().frame_count(),
    }
}

#[tauri::command]
fn get_state(engine: tauri::State<'_, Arc<SharedEngine>>) -> AppStateSnapshot {
    snapshot(&engine)
}

#[tauri::command]
async fn apply_config(
    mut new_config: DisplayConfig,
    engine: tauri::State<'_, Arc<SharedEngine>>,
) -> Result<AppStateSnapshot, String> {
    new_config.normalize_media();
    let request = engine.config_revision.fetch_add(1, Ordering::SeqCst) + 1;
    let targets = engine.device.lock().targets.clone();
    let changed_targets = engine
        .compositor
        .lock()
        .pending_targets(&new_config, &targets);
    let prepared = if changed_targets.is_empty() {
        RenderSet::new()
    } else {
        let cfg = new_config.clone();
        tauri::async_runtime::spawn_blocking(move || RenderSet::prepare(&cfg, &changed_targets))
            .await
            .map_err(|e| format!("后台解码任务中断: {e}"))??
    };
    if request != engine.config_revision.load(Ordering::SeqCst) {
        return Err("设置已被较新的请求替代".into());
    }
    // Publish config and matching caches together. The engine rebuilds after a
    // concurrent reconnect, rather than using frames for the wrong dimensions.
    let mut config = engine.config.lock();
    if engine.device.lock().targets == targets {
        engine
            .compositor
            .lock()
            .commit(&new_config, &targets, prepared)?;
    }
    *config = new_config.clone();
    drop(config);

    save_persisted_config(&new_config);
    engine.config_dirty.store(true, Ordering::Relaxed);

    Ok(snapshot(&engine))
}

#[tauri::command]
fn get_preview_frame(
    target_id: String,
    engine: tauri::State<'_, Arc<SharedEngine>>,
) -> Result<tauri::ipc::Response, String> {
    engine
        .compositor
        .lock()
        .preview(&target_id)
        .map(tauri::ipc::Response::new)
}

#[tauri::command]
fn install_pawnio() -> Result<(), String> {
    pawnio::install_embedded_pawnio()
}

#[tauri::command]
fn relaunch_admin(
    app: AppHandle,
    engine: tauri::State<'_, Arc<SharedEngine>>,
) -> Result<(), String> {
    // Release single-instance mutex BEFORE launching elevated process so new instance won't exit immediately
    release_single_instance_mutex();
    if let Err(e) = relaunch_as_admin() {
        // User cancelled UAC: re-acquire mutex and keep current instance running
        let _ = acquire_single_instance_mutex();
        return Err(e);
    }
    engine.force_quit.store(true, Ordering::Relaxed);
    // Explicitly destroy WebView2 window before exiting so no orphaned white window remains
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.destroy();
    }
    std::thread::sleep(Duration::from_millis(260));
    app.exit(0);
    Ok(())
}

fn webview_data_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
    let sub = if is_elevated() {
        "WebView_Admin"
    } else {
        "WebView_User"
    };
    PathBuf::from(base).join("VK-Cool-GPUI-Baseline").join(sub)
}

fn force_focus_window(win: &tauri::WebviewWindow) {
    let _ = win.unminimize();
    let _ = win.show();
    if let Ok(hwnd) = win.hwnd() {
        bring_hwnd_to_foreground(hwnd.0 as isize);
    }
    let _ = win.set_focus();
}

fn open_or_focus_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        force_focus_window(&win);
        return;
    }

    let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("VK-Cool Baseline (USB disabled)")
        .data_directory(webview_data_dir())
        .inner_size(1180.0, 830.0)
        .min_inner_size(900.0, 600.0)
        .resizable(true)
        .focused(true)
        .visible(true)
        .center();
    if let Ok(win_icon) = tauri::image::Image::from_bytes(include_bytes!("../icons/icon.png")) {
        builder = builder.icon(win_icon).unwrap_or_else(|_| {
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        });
    }
    if let Ok(win) = builder.build() {
        force_focus_window(&win);
        // Re-assert foreground once WebView2 completes initial paint so it never drops behind other apps
        let app_clone = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(140));
            let app_inner = app_clone.clone();
            let _ = app_clone.run_on_main_thread(move || {
                if let Some(w) = app_inner.get_webview_window("main") {
                    force_focus_window(&w);
                }
            });
        });
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    if !acquire_single_instance_mutex() {
        return;
    }

    let engine = Arc::new(SharedEngine::new());
    spawn_engine_loop(Arc::clone(&engine));

    let engine_for_run = Arc::clone(&engine);

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(engine)
        .invoke_handler(tauri::generate_handler![
            get_state,
            benchmark_ready,
            get_preview_frame,
            apply_config,
            relaunch_admin,
            install_pawnio
        ])
        .setup(|app| {
            if let Some(ms)=std::env::args().collect::<Vec<_>>().windows(2).find(|a|a[0]=="--duration-ms").and_then(|a|a[1].parse::<u64>().ok()) {
                let handle=app.handle().clone();
                std::thread::spawn(move || {std::thread::sleep(Duration::from_millis(ms));handle.state::<Arc<SharedEngine>>().force_quit.store(true,Ordering::Relaxed);handle.exit(0);});
            }
            let show_item = MenuItem::with_id(app, "show", "打开控制台", true, None::<&str>)?;
            let toggle_item =
                MenuItem::with_id(app, "toggle", "暂停 / 恢复推屏", true, None::<&str>)?;
            let quit_item =
                MenuItem::with_id(app, "quit", "退出 VK-Cool Lite", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_item, &toggle_item, &quit_item])?;

            let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?;
            let _tray = TrayIconBuilder::new()
                .icon(icon)
                .tooltip("VK-Cool Lite · 低功耗推屏引擎运行中")
                .menu(&menu)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => open_or_focus_main_window(app),
                    "toggle" => {
                        let eng = app.state::<Arc<SharedEngine>>();
                        let mut cfg = eng.config.lock();
                        cfg.pushing = !cfg.pushing;
                        save_persisted_config(&cfg);
                        eng.config_dirty.store(true, Ordering::Relaxed);
                    }
                    "quit" => {
                        let eng = app.state::<Arc<SharedEngine>>();
                        eng.force_quit.store(true, Ordering::Relaxed);
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| match event {
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                    | TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    } => {
                        open_or_focus_main_window(tray.app_handle());
                    }
                    _ => {}
                })
                .build(app)?;

            let wake_handle = app.handle().clone();
            spawn_wake_event_listener(move || {
                let h = wake_handle.clone();
                let _ = wake_handle.run_on_main_thread(move || {
                    open_or_focus_main_window(&h);
                });
            });

            let start_silent = std::env::args().any(|a| a == "--silent");
            if !start_silent {
                open_or_focus_main_window(app.handle());
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(move |_app_handle, event| {
            if let RunEvent::ExitRequested { api, .. } = event {
                if !engine_for_run.force_quit.load(Ordering::Relaxed) {
                    api.prevent_exit();
                }
            }
        });
}

fn baseline_telemetry() -> TelemetrySnapshot {
    TelemetrySnapshot { cpu_usage:18,cpu_temp:Some(48),cpu_power_w:Some(52),cpu_freq_ghz:Some(5.0),cpu_temp_note:None,cpu_temp_action:None,gpu_temp:Some(35),gpu_usage:Some(4),gpu_power_w:Some(38),gpu_freq_mhz:Some(472),ram_usage:44,clock:"14:20".into(),clock_sec:"32".into(),hour:14,minute:20,second:32,date_str:"12/03 THU".into() }
}

#[tauri::command]
fn benchmark_ready() {
    if let Some(path)=std::env::args().collect::<Vec<_>>().windows(2).find(|a|a[0]=="--ready-file").map(|a|a[1].clone()) {
        let _=std::fs::write(path,chrono::Utc::now().to_rfc3339());
    }
}
