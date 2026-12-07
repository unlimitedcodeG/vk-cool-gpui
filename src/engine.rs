use crate::{
    compositor::{DisplayConfig, RenderSet},
    telemetry::{TelemetryCollector, TelemetrySnapshot},
    usb_display::{DisplayTarget, UsbDisplay},
};
use parking_lot::Mutex;
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub fn config_path() -> PathBuf {
    std::env::var_os("VK_GPUI_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("VK-Cool-GPUI")
        })
        .join("config.json")
}
pub fn load_config() -> DisplayConfig {
    let mut cfg: DisplayConfig = std::fs::read(config_path())
        .ok()
        .and_then(|s| serde_json::from_slice(&s).ok())
        .unwrap_or_default();
    cfg.fps = if [0, 15, 24, 30, 60].contains(&cfg.fps) {
        cfg.fps
    } else {
        24
    };
    cfg.brightness = cfg.brightness.min(100);
    cfg.normalize_media();
    cfg.restore_missing_media();
    cfg
}
fn save_config_to(path: &Path, cfg: &DisplayConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    let payload = serde_json::to_vec_pretty(cfg).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::write(&tmp, payload) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    let mut last_err = None;
    for attempt in 0..4 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e)
                if (e.kind() == std::io::ErrorKind::PermissionDenied
                    || e.raw_os_error() == Some(32))
                    && attempt < 3 =>
            {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                last_err = Some(e);
                break;
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last_err
        .map(|e| e.to_string())
        .unwrap_or_else(|| "无法替换配置文件".to_string()))
}
fn save_config(cfg: &DisplayConfig, override_path: Option<&Path>) -> Result<(), String> {
    match override_path {
        Some(path) => save_config_to(path, cfg),
        None => save_config_to(&config_path(), cfg),
    }
}
pub fn mock_targets() -> Vec<DisplayTarget> {
    vec![
        DisplayTarget {
            id: "preview:case".into(),
            name: "机箱条屏 · 预览".into(),
            width: 360,
            height: 960,
            mount_rotation: 90,
        },
        DisplayTarget {
            id: "preview:cooler".into(),
            name: "水冷头 · 预览".into(),
            width: 320,
            height: 240,
            mount_rotation: 0,
        },
    ]
}
pub fn fixture_telemetry() -> TelemetrySnapshot {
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

pub enum Command {
    Apply(DisplayConfig),
    Select(String),
    Hardware(bool),
    Refresh,
    Visibility(bool),
    Stop,
}
pub struct Snapshot {
    pub config: DisplayConfig,
    pub active_config: DisplayConfig,
    pub targets: Vec<DisplayTarget>,
    pub selected: String,
    pub telemetry: TelemetrySnapshot,
    pub preview: Arc<Vec<u8>>,
    pub preview_revision: u64,
    pub state_revision: u64,
    pub hardware: bool,
    pub hardware_requested: bool,
    pub status: String,
    pub error: Option<String>,
    pub frames: u64,
    pub last_render_ms: f64,
}
impl Snapshot {
    pub fn set_error(&mut self, error: Option<String>) {
        if self.error != error {
            self.error = error;
            self.state_revision += 1;
        }
    }
    fn set_status(&mut self, status: impl Into<String>) {
        let next = status.into();
        if self.status != next {
            self.status = next;
            self.state_revision += 1;
        }
    }
    fn set_config(&mut self, config: DisplayConfig) {
        if self.config != config {
            self.config = config;
            self.state_revision += 1;
        }
    }
    fn set_active_config(&mut self, config: DisplayConfig) {
        if self.active_config != config {
            self.active_config = config;
            self.state_revision += 1;
        }
    }
    fn set_telemetry(&mut self, telemetry: TelemetrySnapshot) {
        if self.telemetry != telemetry {
            self.telemetry = telemetry;
            self.state_revision += 1;
        }
    }
    fn set_hardware(&mut self, hardware: bool, hardware_requested: bool) {
        if self.hardware != hardware || self.hardware_requested != hardware_requested {
            self.hardware = hardware;
            self.hardware_requested = hardware_requested;
            self.state_revision += 1;
        }
    }
    fn set_targets_and_selected(
        &mut self,
        targets: Vec<DisplayTarget>,
        selected: String,
        clear_preview: bool,
    ) {
        let mut changed = false;
        if self.targets != targets {
            self.targets = targets;
            changed = true;
        }
        if self.selected != selected {
            self.selected = selected;
            changed = true;
        }
        if clear_preview {
            self.preview = Arc::new(Vec::new());
            self.preview_revision += 1;
            changed = true;
        }
        if changed {
            self.state_revision += 1;
        }
    }
}
#[derive(Clone)]
pub struct Engine {
    pub state: Arc<Mutex<Snapshot>>,
    tx: mpsc::Sender<Command>,
    stop_requested: Arc<AtomicBool>,
    worker: Arc<Mutex<Option<thread::JoinHandle<()>>>>,
}
impl Engine {
    pub fn start(config: DisplayConfig, fixed_telemetry: bool) -> Self {
        Self::start_with_config_path(config, fixed_telemetry, None)
    }
    fn start_with_config_path(
        config: DisplayConfig,
        fixed_telemetry: bool,
        config_path_override: Option<PathBuf>,
    ) -> Self {
        let targets = mock_targets();
        let selected = targets[0].id.clone();
        let state = Arc::new(Mutex::new(Snapshot {
            active_config: config.clone(),
            config,
            targets,
            selected,
            telemetry: fixture_telemetry(),
            preview: Arc::new(Vec::new()),
            preview_revision: 0,
            state_revision: 0,
            hardware: false,
            hardware_requested: false,
            status: "本地预览 · 未访问 USB".into(),
            error: None,
            frames: 0,
            last_render_ms: 0.0,
        }));
        let (tx, rx) = mpsc::channel();
        let stop_requested = Arc::new(AtomicBool::new(false));
        let worker = thread::Builder::new()
            .name("lcd-engine".into())
            .spawn({
                let state = state.clone();
                let stop_requested = stop_requested.clone();
                move || {
                    run(
                        state,
                        rx,
                        stop_requested,
                        fixed_telemetry,
                        config_path_override,
                    )
                }
            })
            .expect("start renderer");
        Self {
            state,
            tx,
            stop_requested,
            worker: Arc::new(Mutex::new(Some(worker))),
        }
    }
    pub fn shutdown(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        self.send(Command::Stop);
        if let Some(worker) = self.worker.lock().take() {
            let _ = worker.join();
        }
    }
    pub fn send(&self, command: Command) {
        if matches!(command, Command::Stop) {
            self.stop_requested.store(true, Ordering::SeqCst);
        }
        let _ = self.tx.send(command);
    }
    pub fn is_stopped(&self) -> bool {
        self.stop_requested.load(Ordering::SeqCst)
    }
    pub fn set_error(&self, error: Option<String>) {
        self.state.lock().set_error(error);
    }
}

fn mutex_exists(name: &str) -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, ERROR_ACCESS_DENIED},
        System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE},
    };
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    match unsafe {
        OpenMutexW(
            SYNCHRONIZATION_SYNCHRONIZE,
            false,
            windows::core::PCWSTR(wide.as_ptr()),
        )
    } {
        Ok(handle) => {
            unsafe {
                let _ = CloseHandle(handle);
            }
            true
        }
        Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
    }
}

// Opening an existing mutex is read-only and never claims the original application's lock.
pub fn original_running() -> bool {
    mutex_exists("Local\\VKCoolLiteSingleInstanceMutex")
}

fn sync_non_media_fields(dst: &mut DisplayConfig, src: &DisplayConfig) {
    dst.video_decoder = src.video_decoder;
    dst.ffmpeg_path = src.ffmpeg_path.clone();
    dst.fps = src.fps;
    dst.brightness = src.brightness;
    dst.pushing = src.pushing;
    dst.swap_rb = src.swap_rb;
    dst.show_cpu_temp = src.show_cpu_temp;
    dst.show_cpu_usage = src.show_cpu_usage;
    dst.show_cpu_power = src.show_cpu_power;
    dst.show_cpu_freq = src.show_cpu_freq;
    dst.show_gpu_temp = src.show_gpu_temp;
    dst.show_gpu_usage = src.show_gpu_usage;
    dst.show_gpu_power = src.show_gpu_power;
    dst.show_gpu_freq = src.show_gpu_freq;
    dst.show_ram_usage = src.show_ram_usage;
    dst.show_clock = src.show_clock;
    dst.screen_orientations = src.screen_orientations.clone();
}

fn commit_validated_media(
    persisted: &mut DisplayConfig,
    requested: &DisplayConfig,
    succeeded_ids: &[String],
    targets: &[DisplayTarget],
    media_errors: &BTreeMap<String, String>,
) {
    let legacy_failed = targets
        .iter()
        .any(|t| !requested.screen_media.contains_key(&t.id) && media_errors.contains_key(&t.id));
    let legacy_succeeded = targets.iter().any(|t| {
        !requested.screen_media.contains_key(&t.id) && succeeded_ids.iter().any(|id| id == &t.id)
    });
    for id in succeeded_ids {
        if let Some(media) = requested.screen_media.get(id) {
            persisted.screen_media.insert(id.clone(), media.clone());
        } else if !legacy_failed {
            persisted.screen_media.remove(id);
        } else {
            persisted
                .screen_media
                .insert(id.clone(), requested.media_for(id));
        }
    }
    if !legacy_failed && legacy_succeeded {
        persisted.media_kind = requested.media_kind.clone();
        persisted.builtin_theme = requested.builtin_theme;
        persisted.media_path = requested.media_path.clone();
    }
}

fn combine_errors(
    usb_error: &Option<String>,
    media_errors: &BTreeMap<String, String>,
    save_error: &Option<String>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(err) = usb_error {
        parts.push(err.clone());
    }
    if !media_errors.is_empty() {
        if media_errors.len() == 1 {
            if let Some((_, err)) = media_errors.iter().next() {
                parts.push(err.clone());
            }
        } else {
            for (id, err) in media_errors {
                parts.push(format!("{id}: {err}"));
            }
        }
    }
    if let Some(err) = save_error {
        parts.push(err.clone());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("；"))
    }
}

fn sync_engine_error(
    state: &Arc<Mutex<Snapshot>>,
    usb_error: &Option<String>,
    media_errors: &BTreeMap<String, String>,
    save_error: &Option<String>,
    last_engine_error: &mut Option<String>,
    force: bool,
) {
    let combined = combine_errors(usb_error, media_errors, save_error);
    if force || *last_engine_error != combined {
        *last_engine_error = combined.clone();
        state.lock().set_error(combined);
    }
}

trait FrameSink {
    fn push_frame(&mut self, target: &str, frame_rgb565: &[u8]) -> Result<(), String>;
    fn is_connected(&self) -> bool;
    fn status_error(&self) -> Option<String>;
}

impl FrameSink for UsbDisplay {
    fn push_frame(&mut self, target: &str, frame_rgb565: &[u8]) -> Result<(), String> {
        UsbDisplay::push_frame(self, target, frame_rgb565)
    }
    fn is_connected(&self) -> bool {
        UsbDisplay::is_connected(self)
    }
    fn status_error(&self) -> Option<String> {
        self.status().error
    }
}

struct PushStepOutcome {
    pushed_any: bool,
    disconnected: bool,
    usb_error: Option<String>,
}

struct PushStepOpts<'a> {
    dirty: bool,
    due: bool,
    push_enabled: bool,
    only_target: Option<&'a str>,
}

fn push_entries_step_selected<S: FrameSink>(
    entries: &mut [crate::compositor::DisplayRenderer],
    cfg: &DisplayConfig,
    telemetry: &TelemetrySnapshot,
    opts: PushStepOpts<'_>,
    sink: &mut S,
) -> PushStepOutcome {
    let mut pushed_any = false;
    let mut disconnected = false;
    let mut usb_error = None;
    for entry in entries {
        if !opts.push_enabled
            && let Some(target_id) = opts.only_target
            && entry.target.id != target_id
        {
            continue;
        }
        let entry_animated = entry.is_animated(cfg);
        // Static panels only update when dirty or retrying a failed USB frame push.
        if !opts.dirty
            && !(opts.due && entry_animated)
            && !(opts.push_enabled && entry.needs_frame)
        {
            continue;
        }
        let id = entry.target.id.clone();
        let frame = entry.render_next(cfg, telemetry, opts.due && entry_animated);
        if opts.push_enabled {
            pushed_any = true;
            match sink.push_frame(&id, frame) {
                Ok(()) => {
                    entry.needs_frame = false;
                }
                Err(e) => {
                    entry.needs_frame = true;
                    if !sink.is_connected() {
                        // Preserve root USB disconnect cause without probing sibling displays.
                        usb_error = sink.status_error().or_else(|| Some(format!("{id}: {e}")));
                        disconnected = true;
                        break;
                    }
                }
            }
        }
    }
    if pushed_any && !disconnected {
        if !sink.is_connected() {
            disconnected = true;
            usb_error = sink.status_error();
        } else {
            // Sync sink error so recovered transient errors clear automatically.
            usb_error = sink.status_error();
        }
    }
    PushStepOutcome {
        pushed_any,
        disconnected,
        usb_error,
    }
}

#[cfg(test)]
fn push_entries_step<S: FrameSink>(
    entries: &mut [crate::compositor::DisplayRenderer],
    cfg: &DisplayConfig,
    telemetry: &TelemetrySnapshot,
    dirty: bool,
    due: bool,
    push_enabled: bool,
    sink: &mut S,
) -> PushStepOutcome {
    push_entries_step_selected(
        entries,
        cfg,
        telemetry,
        PushStepOpts {
            dirty,
            due,
            push_enabled,
            only_target: None,
        },
        sink,
    )
}

fn run(
    state: Arc<Mutex<Snapshot>>,
    rx: mpsc::Receiver<Command>,
    stop_requested: Arc<AtomicBool>,
    fixed: bool,
    config_path_override: Option<PathBuf>,
) {
    let mut collector = (!fixed).then(TelemetryCollector::new);
    let mut usb = UsbDisplay::new();
    let mut cfg = state.lock().config.clone();
    let mut persisted_cfg = cfg.clone();
    let mut last_saved_cfg = cfg.clone();
    let mut targets = mock_targets();
    let mut selected = targets[0].id.clone();
    let mut hardware = false;
    let mut hardware_requested = false;
    let mut last_connect = Instant::now();
    let mut renderers = RenderSet::new();
    let mut dirty = true;
    let mut last_tick: Option<Instant> = None;
    let mut last_sample: Option<Instant> = None;
    let mut last_preview: Option<Instant> = None;
    let mut last_keepalive: Option<Instant> = None;
    let mut telemetry = fixture_telemetry();
    let mut usb_error: Option<String> = None;
    let mut media_errors: BTreeMap<String, String> = BTreeMap::new();
    let mut save_error: Option<String> = None;
    let mut last_engine_error: Option<String> = None;
    let mut visible = true;
    let mut pending_commands: VecDeque<Command> = VecDeque::new();
    let mut pending_save: Option<Instant> = None;

    let fallback_to_preview = |hardware: &mut bool,
                               targets: &mut Vec<DisplayTarget>,
                               selected: &mut String,
                               renderers: &mut RenderSet,
                               media_errors: &mut BTreeMap<String, String>,
                               dirty: &mut bool,
                               last_connect: &mut Instant,
                               hardware_requested: bool| {
        *hardware = false;
        *last_connect = Instant::now();
        *targets = mock_targets();
        if !targets.iter().any(|t| t.id == *selected) {
            *selected = targets.first().map(|t| t.id.clone()).unwrap_or_default();
        }
        *renderers = RenderSet::new();
        media_errors.clear();
        *dirty = true;
        let mut s = state.lock();
        s.set_hardware(*hardware, hardware_requested);
        s.set_targets_and_selected(targets.clone(), selected.clone(), true);
        s.set_status(if hardware_requested {
            "正在连接 USB 屏幕…"
        } else {
            "本地预览 · 未访问 USB"
        });
    };

    loop {
        if stop_requested.load(Ordering::SeqCst) {
            if pending_save.is_some() || persisted_cfg != last_saved_cfg {
                let _ = save_config(&persisted_cfg, config_path_override.as_deref());
            }
            usb.disconnect();
            return;
        }
        // Coalesce rapid slider/config changes before expensive decoding.
        while let Some(command) = pending_commands.pop_front().or_else(|| rx.try_recv().ok()) {
            match command {
                Command::Stop => {
                    stop_requested.store(true, Ordering::SeqCst);
                    if pending_save.is_some() || persisted_cfg != last_saved_cfg {
                        let _ = save_config(&persisted_cfg, config_path_override.as_deref());
                    }
                    usb.disconnect();
                    return;
                }
                Command::Visibility(on) => {
                    visible = on;
                    dirty |= on;
                }
                Command::Select(id) => {
                    if targets.iter().any(|t| t.id == id) {
                        selected = id;
                        dirty = true;
                    }
                }
                Command::Apply(mut next) => {
                    next.brightness = next.brightness.min(100);
                    next.normalize_media();
                    cfg = next;
                    dirty = true;
                    save_error = None;
                    sync_non_media_fields(&mut persisted_cfg, &cfg);
                    pending_save = if persisted_cfg != last_saved_cfg {
                        Some(Instant::now())
                    } else {
                        None
                    };
                    {
                        let mut s = state.lock();
                        s.set_active_config(cfg.clone());
                        s.set_config(persisted_cfg.clone());
                    }
                    sync_engine_error(
                        &state,
                        &usb_error,
                        &media_errors,
                        &save_error,
                        &mut last_engine_error,
                        true,
                    );
                }
                Command::Hardware(on) => {
                    if fixed {
                        usb_error = Some("基准预览模式不启用 USB".into());
                        sync_engine_error(
                            &state,
                            &usb_error,
                            &media_errors,
                            &save_error,
                            &mut last_engine_error,
                            true,
                        );
                        continue;
                    }
                    if on && original_running() {
                        usb_error =
                            Some("VKtool 正在运行，连接已取消。请先从原程序托盘退出。".into());
                        sync_engine_error(
                            &state,
                            &usb_error,
                            &media_errors,
                            &save_error,
                            &mut last_engine_error,
                            true,
                        );
                        continue;
                    }
                    usb.disconnect();
                    hardware = false;
                    hardware_requested = on;
                    last_connect = Instant::now();
                    usb_error = None;
                    media_errors.clear();
                    if on {
                        match usb.connect() {
                            Ok(()) => {
                                hardware = true;
                                targets = usb.targets();
                            }
                            Err(e) => {
                                targets = mock_targets();
                                usb_error = Some(e);
                            }
                        }
                    } else {
                        targets = mock_targets();
                    }
                    if !targets.iter().any(|t| t.id == selected) {
                        selected = targets.first().map(|t| t.id.clone()).unwrap_or_default();
                    }
                    renderers = RenderSet::new();
                    dirty = true;
                    {
                        let mut s = state.lock();
                        s.set_hardware(hardware, hardware_requested);
                        s.set_targets_and_selected(targets.clone(), selected.clone(), true);
                    }
                    sync_engine_error(
                        &state,
                        &usb_error,
                        &media_errors,
                        &save_error,
                        &mut last_engine_error,
                        true,
                    );
                }
                Command::Refresh => {
                    renderers.clear_fallbacks();
                    media_errors.clear();
                    usb_error = None;
                    save_error = None;
                    dirty = true;
                    sync_engine_error(
                        &state,
                        &usb_error,
                        &media_errors,
                        &save_error,
                        &mut last_engine_error,
                        true,
                    );
                }
            }
        }
        if pending_save.is_some_and(|at| at.elapsed() >= Duration::from_millis(350)) {
            match save_config(&persisted_cfg, config_path_override.as_deref()) {
                Ok(()) => {
                    last_saved_cfg = persisted_cfg.clone();
                    save_error = None;
                }
                Err(e) => {
                    save_error = Some(format!("保存设置失败: {e}"));
                }
            }
            pending_save = None;
            sync_engine_error(
                &state,
                &usb_error,
                &media_errors,
                &save_error,
                &mut last_engine_error,
                false,
            );
        }
        if hardware_requested && !hardware && last_connect.elapsed() >= Duration::from_secs(3) {
            last_connect = Instant::now();
            if original_running() {
                hardware_requested = false;
                usb_error = Some("VKtool 正在运行，已停止 USB 重连。".into());
                state.lock().set_hardware(hardware, hardware_requested);
                sync_engine_error(
                    &state,
                    &usb_error,
                    &media_errors,
                    &save_error,
                    &mut last_engine_error,
                    true,
                );
            } else {
                match usb.connect() {
                    Ok(()) => {
                        hardware = true;
                        targets = usb.targets();
                        if !targets.iter().any(|t| t.id == selected) {
                            selected = targets.first().map(|t| t.id.clone()).unwrap_or_default();
                        }
                        renderers = RenderSet::new();
                        media_errors.clear();
                        usb_error = None;
                        dirty = true;
                        {
                            let mut s = state.lock();
                            s.set_hardware(hardware, hardware_requested);
                            s.set_targets_and_selected(targets.clone(), selected.clone(), true);
                        }
                        sync_engine_error(
                            &state,
                            &usb_error,
                            &media_errors,
                            &save_error,
                            &mut last_engine_error,
                            true,
                        );
                    }
                    Err(error) => {
                        usb_error = Some(error);
                        sync_engine_error(
                            &state,
                            &usb_error,
                            &media_errors,
                            &save_error,
                            &mut last_engine_error,
                            false,
                        );
                    }
                }
            }
        }
        if hardware
            && last_keepalive.is_none_or(|at| at.elapsed() >= Duration::from_millis(100))
        {
            if original_running() {
                usb.disconnect();
                hardware_requested = false;
                usb_error = Some("检测到 VKtool 启动，已释放 USB 并返回预览。".into());
                fallback_to_preview(
                    &mut hardware,
                    &mut targets,
                    &mut selected,
                    &mut renderers,
                    &mut media_errors,
                    &mut dirty,
                    &mut last_connect,
                    hardware_requested,
                );
                sync_engine_error(
                    &state,
                    &usb_error,
                    &media_errors,
                    &save_error,
                    &mut last_engine_error,
                    true,
                );
            } else {
                let report = usb.keep_alive();
                for recovered_id in &report.recovered {
                    for entry in &mut renderers.entries {
                        if entry.target.id == *recovered_id {
                            entry.needs_frame = true;
                        }
                    }
                }
                if let Some(e) = report.error {
                    usb_error = Some(e);
                    if hardware && !usb.is_connected() {
                        fallback_to_preview(
                            &mut hardware,
                            &mut targets,
                            &mut selected,
                            &mut renderers,
                            &mut media_errors,
                            &mut dirty,
                            &mut last_connect,
                            hardware_requested,
                        );
                    }
                    sync_engine_error(
                        &state,
                        &usb_error,
                        &media_errors,
                        &save_error,
                        &mut last_engine_error,
                        true,
                    );
                } else {
                    // Clear stale transient keep-alive error once all panels answer cleanly.
                    let next_usb_err = usb.status().error;
                    if usb_error != next_usb_err {
                        usb_error = next_usb_err;
                        sync_engine_error(
                            &state,
                            &usb_error,
                            &media_errors,
                            &save_error,
                            &mut last_engine_error,
                            false,
                        );
                    }
                }
            }
            last_keepalive = Some(Instant::now());
        }
        state.lock().set_hardware(hardware, hardware_requested);
        if last_sample.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
            if let Some(collector) = collector.as_mut() {
                telemetry = collector.sample();
            }
            state.lock().set_telemetry(telemetry.clone());
            last_sample = Some(Instant::now());
            dirty = true;
        }
        let push_enabled = hardware && cfg.pushing;
        let need_render = visible || push_enabled;
        if need_render && !renderers.matches(&cfg, &targets) {
            let pending = renderers.pending_targets(&cfg, &targets);
            state.lock().set_status("正在解码媒体…");
            let mut vktool_detected = false;
            let mut interrupted_by_cmd = false;
            let mut interrupted_cmds = Vec::new();
            let mut recovered_during_decode = Vec::new();
            let result =
                RenderSet::prepare_with_maintenance(&cfg, &pending, &stop_requested, || {
                    if stop_requested.load(Ordering::SeqCst) {
                        return Err("程序正在退出".into());
                    }
                    while let Ok(cmd) = rx.try_recv() {
                        let interrupts = matches!(
                            cmd,
                            Command::Stop
                                | Command::Apply(_)
                                | Command::Hardware(_)
                                | Command::Refresh
                        );
                        interrupted_cmds.push(cmd);
                        if interrupts {
                            interrupted_by_cmd = true;
                            return Err(String::new());
                        }
                    }
                    if hardware {
                        if original_running() {
                            vktool_detected = true;
                            usb.disconnect();
                            return Err("检测到 VKtool 启动，已释放 USB 并返回预览。".into());
                        }
                        let report = usb.keep_alive();
                        recovered_during_decode.extend(report.recovered);
                        if let Some(err) = report.error {
                            if !usb.is_connected() {
                                return Err(err);
                            }
                            // Transient single-panel keep-alive failure while USB remains
                            // connected: surface USB error without aborting media decode.
                            usb_error = Some(err);
                            sync_engine_error(
                                &state,
                                &usb_error,
                                &media_errors,
                                &save_error,
                                &mut last_engine_error,
                                false,
                            );
                        } else {
                            let next_usb_err = usb.status().error;
                            if usb_error != next_usb_err {
                                usb_error = next_usb_err;
                                sync_engine_error(
                                    &state,
                                    &usb_error,
                                    &media_errors,
                                    &save_error,
                                    &mut last_engine_error,
                                    false,
                                );
                            }
                        }
                    }
                    Ok(())
                });
            for recovered_id in &recovered_during_decode {
                for entry in &mut renderers.entries {
                    if entry.target.id == *recovered_id {
                        entry.needs_frame = true;
                    }
                }
            }
            for cmd in interrupted_cmds.into_iter().rev() {
                pending_commands.push_front(cmd);
            }
            if stop_requested.load(Ordering::SeqCst) {
                if pending_save.is_some() || persisted_cfg != last_saved_cfg {
                    let _ = save_config(&persisted_cfg, config_path_override.as_deref());
                }
                usb.disconnect();
                return;
            }
            if interrupted_by_cmd {
                continue;
            }
            match result {
                Ok(report) => {
                    let succeeded_ids: Vec<String> = report
                        .ready
                        .entries
                        .iter()
                        .map(|e| e.target.id.clone())
                        .collect();
                    for id in &succeeded_ids {
                        media_errors.remove(id);
                    }
                    for (id, err) in report.errors {
                        media_errors.insert(id, err);
                    }
                    media_errors.retain(|id, _| targets.iter().any(|t| t.id == *id));
                    renderers.commit_or_fallback(&cfg, &targets, report.ready);
                    commit_validated_media(
                        &mut persisted_cfg,
                        &cfg,
                        &succeeded_ids,
                        &targets,
                        &media_errors,
                    );
                    pending_save = if persisted_cfg != last_saved_cfg {
                        Some(Instant::now())
                    } else {
                        None
                    };
                    state.lock().set_config(persisted_cfg.clone());
                    sync_engine_error(
                        &state,
                        &usb_error,
                        &media_errors,
                        &save_error,
                        &mut last_engine_error,
                        false,
                    );
                    dirty = true;
                }
                Err(e) => {
                    if vktool_detected {
                        hardware_requested = false;
                        usb_error = Some(e);
                        fallback_to_preview(
                            &mut hardware,
                            &mut targets,
                            &mut selected,
                            &mut renderers,
                            &mut media_errors,
                            &mut dirty,
                            &mut last_connect,
                            hardware_requested,
                        );
                        sync_engine_error(
                            &state,
                            &usb_error,
                            &media_errors,
                            &save_error,
                            &mut last_engine_error,
                            true,
                        );
                        continue;
                    } else if hardware && !usb.is_connected() {
                        // USB keepalive failure during decode falls back to local preview without
                        // poisoning local media rebuilds.
                        usb_error = Some(e);
                        fallback_to_preview(
                            &mut hardware,
                            &mut targets,
                            &mut selected,
                            &mut renderers,
                            &mut media_errors,
                            &mut dirty,
                            &mut last_connect,
                            hardware_requested,
                        );
                        sync_engine_error(
                            &state,
                            &usb_error,
                            &media_errors,
                            &save_error,
                            &mut last_engine_error,
                            true,
                        );
                        continue;
                    } else {
                        renderers.commit_or_fallback(&cfg, &targets, RenderSet::new());
                        media_errors.insert("_prepare".into(), e);
                        sync_engine_error(
                            &state,
                            &usb_error,
                            &media_errors,
                            &save_error,
                            &mut last_engine_error,
                            true,
                        );
                        dirty = true;
                    }
                }
            }
        }
        let animated = need_render && renderers.entries.iter().any(|e| e.is_animated(&cfg));
        let any_needs_frame =
            push_enabled && renderers.entries.iter().any(|e| e.needs_frame);
        let due = animated
            && cfg.fps > 0
            && last_tick
                .is_none_or(|at| at.elapsed() >= Duration::from_secs_f64(1.0 / cfg.fps as f64));
        if need_render && (dirty || due || any_needs_frame) {
            let started = Instant::now();
            let outcome = push_entries_step_selected(
                &mut renderers.entries,
                &cfg,
                &telemetry,
                PushStepOpts {
                    dirty,
                    due,
                    push_enabled,
                    only_target: if push_enabled {
                        None
                    } else {
                        Some(selected.as_str())
                    },
                },
                &mut usb,
            );
            if outcome.pushed_any {
                if outcome.disconnected {
                    usb_error = outcome.usb_error;
                    fallback_to_preview(
                        &mut hardware,
                        &mut targets,
                        &mut selected,
                        &mut renderers,
                        &mut media_errors,
                        &mut dirty,
                        &mut last_connect,
                        hardware_requested,
                    );
                    sync_engine_error(
                        &state,
                        &usb_error,
                        &media_errors,
                        &save_error,
                        &mut last_engine_error,
                        true,
                    );
                } else {
                    usb_error = outcome.usb_error;
                    sync_engine_error(
                        &state,
                        &usb_error,
                        &media_errors,
                        &save_error,
                        &mut last_engine_error,
                        false,
                    );
                }
            }
            if !outcome.disconnected {
                let packet = if visible
                    && (dirty
                        || last_preview.is_none_or(|at| at.elapsed() >= Duration::from_millis(65)))
                {
                    last_preview = Some(Instant::now());
                    Some(renderers.preview(&selected).unwrap_or_default())
                } else {
                    None
                };
                let mut s = state.lock();
                let mut changed = false;
                if let Some(packet) = packet {
                    s.preview = Arc::new(packet);
                    s.preview_revision += 1;
                    changed = true;
                }
                s.frames += 1;
                if s.selected != selected {
                    s.selected = selected.clone();
                    changed = true;
                }
                if s.targets != targets {
                    s.targets = targets.clone();
                    changed = true;
                }
                if s.hardware != hardware {
                    s.hardware = hardware;
                    changed = true;
                }
                if s.hardware_requested != hardware_requested {
                    s.hardware_requested = hardware_requested;
                    changed = true;
                }
                s.last_render_ms = started.elapsed().as_secs_f64() * 1000.0;
                let next_status = if hardware {
                    if cfg.pushing {
                        "USB 已连接 · 输出中"
                    } else {
                        "USB 已连接 · 暂停输出"
                    }
                } else if hardware_requested {
                    "正在连接 USB 屏幕…"
                } else {
                    "本地预览 · 未访问 USB"
                };
                if s.status != next_status {
                    s.status = next_status.into();
                    changed = true;
                }
                if changed {
                    s.state_revision += 1;
                }
                dirty = false;
            }
            // Only advance the animation cadence timer when an animation frame was actually due.
            if due {
                last_tick = Some(started);
            }
        } else if !need_render && dirty {
            // Hidden with no active USB output: sync status metadata without rendering/rotating pixels.
            let mut s = state.lock();
            let mut changed = false;
            if s.selected != selected {
                s.selected = selected.clone();
                changed = true;
            }
            if s.targets != targets {
                s.targets = targets.clone();
                changed = true;
            }
            let next_status = if hardware {
                "USB 已连接 · 暂停输出"
            } else if hardware_requested {
                "正在连接 USB 屏幕…"
            } else {
                "后台低功耗 · 未访问 USB"
            };
            if s.status != next_status {
                s.status = next_status.into();
                changed = true;
            }
            if changed {
                s.state_revision += 1;
            }
            dirty = false;
        }
        let wait = if dirty && need_render {
            Duration::ZERO
        } else if animated && cfg.fps > 0 {
            let period = Duration::from_secs_f64(1.0 / cfg.fps as f64);
            last_tick
                .map(|at| period.saturating_sub(at.elapsed()))
                .unwrap_or(Duration::ZERO)
                .min(Duration::from_millis(50))
        } else {
            Duration::from_millis(50)
        };
        if let Ok(cmd) = rx.recv_timeout(wait) {
            pending_commands.push_back(cmd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::{BuiltinTheme, MediaConfig};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "vk-gpui-engine-{label}-{}-{stamp}",
            std::process::id(),
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn preview_start_never_opens_usb_and_keeps_two_native_sizes() {
        let engine = Engine::start(DisplayConfig::default(), true);
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.state.lock().preview_revision == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let s = engine.state.lock();
        assert!(!s.hardware);
        assert_eq!(s.targets.len(), 2);
        assert!(!s.preview.is_empty());
        assert!(s.state_revision > 0);
        assert_eq!((s.targets[1].width, s.targets[1].height), (320, 240));
        drop(s);
        engine.shutdown();
    }

    #[test]
    fn settings_namespace_is_independent() {
        assert!(!config_path().to_string_lossy().contains("VK-Cool-Lite"));
    }

    #[test]
    fn mutex_exists_treats_access_denied_as_running() {
        use std::ffi::c_void;
        #[repr(C)]
        struct SecurityAttributes {
            n_length: u32,
            lp_security_descriptor: *mut c_void,
            b_inherit_handle: i32,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateMutexW(
                lp_mutex_attributes: *mut c_void,
                b_initial_owner: i32,
                lp_name: *const u16,
            ) -> *mut c_void;
            fn CloseHandle(h_object: *mut c_void) -> i32;
            fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
        }
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
                string_security_descriptor: *const u16,
                string_sd_revision: u32,
                security_descriptor: *mut *mut c_void,
                security_descriptor_size: *mut u32,
            ) -> i32;
        }

        let name = format!("Local\\VKCoolGPUITestDeniedOpen_{}", std::process::id());
        assert!(!mutex_exists(&name));

        let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let sddl_w: Vec<u16> = "D:(D;;GA;;;WD)\0".encode_utf16().collect();
        let restricted = unsafe {
            let mut sd: *mut c_void = std::ptr::null_mut();
            let ok = ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_w.as_ptr(),
                1,
                &mut sd,
                std::ptr::null_mut(),
            );
            assert!(ok != 0 && !sd.is_null());
            let mut sa = SecurityAttributes {
                n_length: std::mem::size_of::<SecurityAttributes>() as u32,
                lp_security_descriptor: sd,
                b_inherit_handle: 0,
            };
            let h = CreateMutexW(
                (&mut sa as *mut SecurityAttributes).cast(),
                1,
                name_w.as_ptr(),
            );
            LocalFree(sd);
            h
        };
        assert!(!restricted.is_null());
        let detected = mutex_exists(&name);
        unsafe {
            CloseHandle(restricted);
        }
        assert!(
            detected,
            "OpenMutexW ERROR_ACCESS_DENIED must report mutex as running"
        );
    }

    #[test]
    fn bad_media_isolates_failure_bumps_state_revision_and_never_persists_bad_path() {
        let dir = unique_temp_dir("bad-media");
        let cfg_file = dir.join("config.json");
        let corrupt = dir.join("corrupt.png");
        std::fs::write(&corrupt, b"not a valid png file").unwrap();

        let engine =
            Engine::start_with_config_path(DisplayConfig::default(), true, Some(cfg_file.clone()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.state.lock().preview_revision == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }

        let rev_before = engine.state.lock().state_revision;
        let mut next = DisplayConfig::default();
        next.screen_media.insert(
            "preview:case".into(),
            MediaConfig {
                media_path: Some(corrupt.to_string_lossy().into_owned()),
                builtin_theme: BuiltinTheme::Glacier,
                ..Default::default()
            },
        );
        next.screen_media.insert(
            "preview:cooler".into(),
            MediaConfig {
                builtin_theme: BuiltinTheme::Mint,
                ..Default::default()
            },
        );
        engine.send(Command::Apply(next.clone()));

        let deadline = Instant::now() + Duration::from_secs(5);
        while (engine.state.lock().error.is_none()
            || engine.state.lock().state_revision == rev_before)
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
        {
            let s = engine.state.lock();
            assert!(s.error.is_some(), "bad image should surface decode error");
            assert!(s.state_revision > rev_before);
            assert!(
                !s.preview.is_empty(),
                "failed screen should fall back to builtin instead of blanking"
            );
        }

        // Healthy sibling screen must still render a full preview.
        engine.send(Command::Select("preview:cooler".into()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.state.lock().selected != "preview:cooler" && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !engine.state.lock().preview.is_empty(),
            "healthy sibling screen must not be blanked"
        );

        // Adjusting brightness while bad media remains in requested config should persist brightness
        // and the healthy screen's theme, but NEVER persist the corrupt path.
        next.brightness = 64;
        engine.send(Command::Apply(next.clone()));
        let save_deadline = Instant::now() + Duration::from_secs(3);
        let saved_text = loop {
            if let Ok(text) = std::fs::read_to_string(&cfg_file)
                && serde_json::from_str::<DisplayConfig>(&text).is_ok_and(|c| c.brightness == 64)
            {
                break text;
            }
            assert!(
                Instant::now() < save_deadline,
                "timed out waiting for validated settings save"
            );
            thread::sleep(Duration::from_millis(20));
        };
        assert!(
            !saved_text.contains("corrupt.png"),
            "corrupt unvalidated media path must never be persisted: {saved_text}"
        );
        let saved: DisplayConfig = serde_json::from_str(&saved_text).unwrap();
        assert_eq!(saved.brightness, 64);
        assert_eq!(
            saved.media_for("preview:cooler").builtin_theme,
            BuiltinTheme::Mint
        );
        assert!(
            engine.state.lock().error.is_some(),
            "slider edit should not falsely clear active decode error"
        );

        // Switching the failed screen back to a valid builtin theme clears the error.
        next.screen_media.insert(
            "preview:case".into(),
            MediaConfig {
                builtin_theme: BuiltinTheme::Aurora,
                ..Default::default()
            },
        );
        engine.send(Command::Apply(next));
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.state.lock().error.is_some() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(engine.state.lock().error.is_none());

        engine.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn state_revision_increments_on_error_even_when_preview_is_paused() {
        let engine = Engine::start(DisplayConfig::default(), true);
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.state.lock().preview_revision == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        engine.send(Command::Visibility(false));
        thread::sleep(Duration::from_millis(60));
        let (prev_rev, state_rev) = {
            let s = engine.state.lock();
            (s.preview_revision, s.state_revision)
        };

        engine.send(Command::Hardware(true));
        let deadline = Instant::now() + Duration::from_secs(3);
        while engine.state.lock().error.is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        {
            let s = engine.state.lock();
            assert!(s.error.is_some());
            assert!(s.state_revision > state_rev);
            assert_eq!(s.preview_revision, prev_rev);
        }

        let before_ui_err = engine.state.lock().state_revision;
        engine.set_error(Some("UI 级错误提示".into()));
        assert!(engine.state.lock().state_revision > before_ui_err);

        engine.shutdown();
    }

    #[test]
    fn stop_command_sets_stop_requested_flag_immediately() {
        let engine = Engine::start(DisplayConfig::default(), true);
        assert!(!engine.is_stopped());
        engine.send(Command::Stop);
        assert!(engine.is_stopped());
        engine.shutdown();
    }

    #[test]
    fn push_step_handles_needs_frame_transient_recovery_and_disconnect_break() {
        struct MockSink {
            connected: bool,
            fail_target: Option<&'static str>,
            disconnect_on_fail: bool,
            error: Option<String>,
            pushed: Vec<String>,
        }
        impl FrameSink for MockSink {
            fn push_frame(&mut self, target: &str, _frame_rgb565: &[u8]) -> Result<(), String> {
                self.pushed.push(target.to_string());
                if self.fail_target == Some(target) {
                    if self.disconnect_on_fail {
                        self.connected = false;
                        self.error = Some("NoDevice root cause".into());
                    } else {
                        self.error = Some(format!("{target}: transient stall"));
                    }
                    Err("NoDevice".into())
                } else {
                    if self.fail_target.is_none() {
                        self.error = None;
                    }
                    Ok(())
                }
            }
            fn is_connected(&self) -> bool {
                self.connected
            }
            fn status_error(&self) -> Option<String> {
                self.error.clone()
            }
        }

        let cfg = DisplayConfig::default();
        let telemetry = fixture_telemetry();
        let mut set = RenderSet::prepare(&cfg, &mock_targets()).unwrap();

        // 1. Transient failure on screen 0: screen 0 keeps needs_frame=true, screen 1 succeeds.
        let mut sink = MockSink {
            connected: true,
            fail_target: Some("preview:case"),
            disconnect_on_fail: false,
            error: None,
            pushed: Vec::new(),
        };
        let out1 = push_entries_step(
            &mut set.entries,
            &cfg,
            &telemetry,
            true,
            false,
            true,
            &mut sink,
        );
        assert!(out1.pushed_any);
        assert!(!out1.disconnected);
        assert_eq!(
            out1.usb_error.as_deref(),
            Some("preview:case: transient stall")
        );
        assert!(set.entries[0].needs_frame);
        assert!(!set.entries[1].needs_frame);
        assert_eq!(sink.pushed, vec!["preview:case", "preview:cooler"]);

        // 2. Next tick (dirty=false, due=false): only screen 0 retries because needs_frame=true;
        //    on recovery, transient error clears automatically.
        sink.pushed.clear();
        sink.fail_target = None;
        let out2 = push_entries_step(
            &mut set.entries,
            &cfg,
            &telemetry,
            false,
            false,
            true,
            &mut sink,
        );
        assert!(out2.pushed_any);
        assert!(!out2.disconnected);
        assert!(out2.usb_error.is_none());
        assert!(!set.entries[0].needs_frame);
        assert_eq!(sink.pushed, vec!["preview:case"]);

        // 3. Disconnect on screen 0: breaks immediately without pushing to screen 1 or overwriting
        //    the root USB error.
        sink.pushed.clear();
        sink.fail_target = Some("preview:case");
        sink.disconnect_on_fail = true;
        let out3 = push_entries_step(
            &mut set.entries,
            &cfg,
            &telemetry,
            true,
            false,
            true,
            &mut sink,
        );
        assert!(out3.pushed_any);
        assert!(out3.disconnected);
        assert_eq!(out3.usb_error.as_deref(), Some("NoDevice root cause"));
        assert_eq!(
            sink.pushed,
            vec!["preview:case"],
            "disconnect on first display must break before probing sibling displays"
        );
    }

    #[test]
    fn rapid_dirty_applies_do_not_freeze_gif_animation() {
        let dir = unique_temp_dir("gif-cadence");
        let gif_file = dir.join("tiny.gif");
        {
            let mut encoder =
                image::codecs::gif::GifEncoder::new(std::fs::File::create(&gif_file).unwrap());
            encoder
                .set_repeat(image::codecs::gif::Repeat::Infinite)
                .unwrap();
            for rgb in [[220u8, 30, 30], [30, 220, 30], [30, 30, 220]] {
                let rgba =
                    image::RgbaImage::from_pixel(8, 8, image::Rgba([rgb[0], rgb[1], rgb[2], 255]));
                encoder
                    .encode_frame(image::Frame::from_parts(
                        rgba,
                        0,
                        0,
                        image::Delay::from_numer_denom_ms(1000, 24),
                    ))
                    .unwrap();
            }
        }
        let gif_path = gif_file.to_string_lossy().into_owned();

        let mut cfg = DisplayConfig {
            fps: 24,
            ..Default::default()
        };
        cfg.screen_media.insert(
            "preview:cooler".into(),
            MediaConfig {
                media_path: Some(gif_path),
                ..Default::default()
            },
        );
        cfg.normalize_media();

        let engine = Engine::start_with_config_path(cfg.clone(), true, Some(dir.join("cfg.json")));
        engine.send(Command::Select("preview:cooler".into()));
        let deadline = Instant::now() + Duration::from_secs(10);
        let first_preview = loop {
            {
                let s = engine.state.lock();
                if s.selected == "preview:cooler" && !s.preview.is_empty() {
                    break s.preview.clone();
                }
            }
            if Instant::now() >= deadline {
                break Arc::new(Vec::new());
            }
            thread::sleep(Duration::from_millis(10));
        };

        // Send dirty Apply updates faster than the 24 FPS frame period (~41.7ms); animation must
        // still advance because last_tick is only updated when `due` is true.
        let mut advanced = false;
        if !first_preview.is_empty() {
            let flood_deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < flood_deadline {
                engine.send(Command::Apply(cfg.clone()));
                thread::sleep(Duration::from_millis(15));
                let s = engine.state.lock();
                if s.selected == "preview:cooler" && *s.preview != *first_preview {
                    advanced = true;
                    break;
                }
            }
        }
        engine.shutdown();
        let _ = std::fs::remove_dir_all(dir);
        assert!(
            !first_preview.is_empty(),
            "timed out waiting for initial GIF preview"
        );
        assert!(
            advanced,
            "animated GIF must keep advancing despite rapid dirty Apply updates"
        );
    }

    #[test]
    fn reverting_config_within_debounce_window_keeps_snapshot_synced_and_active_config_tracks_bad_media()
    {
        let dir = unique_temp_dir("debounce-revert");
        let cfg_file = dir.join("cfg.json");
        let initial = DisplayConfig {
            brightness: 88,
            ..Default::default()
        };
        let engine = Engine::start_with_config_path(initial.clone(), true, Some(cfg_file.clone()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.state.lock().preview_revision == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }

        // Mutate brightness to 50 and revert back to 88 well before the 350ms debounce fires.
        let mut temp = initial.clone();
        temp.brightness = 50;
        engine.send(Command::Apply(temp));
        thread::sleep(Duration::from_millis(40));
        engine.send(Command::Apply(initial.clone()));
        thread::sleep(Duration::from_millis(120));
        {
            let s = engine.state.lock();
            assert_eq!(s.config.brightness, 88);
            assert_eq!(s.active_config.brightness, 88);
        }

        // Bad media keeps active_config reflecting the attempted file while persisted config stays clean.
        let bad_img = dir.join("broken.png");
        std::fs::write(&bad_img, b"not png").unwrap();
        let bad_path = bad_img.to_string_lossy().into_owned();
        let mut with_bad = initial.clone();
        with_bad.screen_media.insert(
            "preview:case".into(),
            MediaConfig {
                media_path: Some(bad_path.clone()),
                ..Default::default()
            },
        );
        engine.send(Command::Apply(with_bad));
        let err_deadline = Instant::now() + Duration::from_secs(5);
        while engine.state.lock().error.is_none() && Instant::now() < err_deadline {
            thread::sleep(Duration::from_millis(10));
        }
        {
            let s = engine.state.lock();
            assert_eq!(
                s.active_config.media_for("preview:case").media_path.as_deref(),
                Some(bad_path.as_str())
            );
            assert!(s.config.media_for("preview:case").media_path.is_none());
        }

        engine.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hidden_without_usb_stops_background_animation_rendering() {
        let dir = unique_temp_dir("hidden-idle");
        let gif_file = dir.join("tiny.gif");
        {
            let mut encoder =
                image::codecs::gif::GifEncoder::new(std::fs::File::create(&gif_file).unwrap());
            encoder
                .set_repeat(image::codecs::gif::Repeat::Infinite)
                .unwrap();
            for rgb in [[200u8, 40, 40], [40, 200, 40]] {
                let rgba =
                    image::RgbaImage::from_pixel(8, 8, image::Rgba([rgb[0], rgb[1], rgb[2], 255]));
                encoder
                    .encode_frame(image::Frame::from_parts(
                        rgba,
                        0,
                        0,
                        image::Delay::from_numer_denom_ms(1000, 24),
                    ))
                    .unwrap();
            }
        }
        let mut cfg = DisplayConfig {
            fps: 30,
            ..Default::default()
        };
        cfg.screen_media.insert(
            "preview:case".into(),
            MediaConfig {
                media_path: Some(gif_file.to_string_lossy().into_owned()),
                ..Default::default()
            },
        );
        cfg.normalize_media();

        let engine = Engine::start_with_config_path(cfg, true, Some(dir.join("cfg.json")));
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.state.lock().preview_revision == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        engine.send(Command::Visibility(false));
        thread::sleep(Duration::from_millis(80));
        let frames_after_hide = engine.state.lock().frames;
        thread::sleep(Duration::from_millis(250));
        let frames_later = engine.state.lock().frames;
        engine.shutdown();
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!(
            frames_later, frames_after_hide,
            "hidden engine without USB must not keep rendering/rotating animation frames"
        );
    }
}
