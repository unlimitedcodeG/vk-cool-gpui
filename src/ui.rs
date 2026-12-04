use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    component::{
        ActiveTheme, Sizable, StyledExt,
        button::{Button, ButtonVariants},
        slider::{Slider, SliderEvent, SliderState},
        switch::Switch,
    },
    *,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tray_icon::{
    TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId, MenuItem},
};
use vk_cool_gpui::{
    branding,
    compositor::{BuiltinTheme, DisplayConfig, MediaConfig, VideoDecoder},
    display_geometry::{self, Orientation},
    engine::{self, Command, Engine},
    telemetry,
    usb_display::DisplayTarget,
};
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{IsIconic, SW_HIDE, SW_RESTORE, SW_SHOW, ShowWindow},
};

pub struct NativeApp {
    engine: Engine,
    config: DisplayConfig,
    selected: String,
    preview: Option<Arc<RenderImage>>,
    revision: u64,
    state_revision: u64,
    brightness: Entity<SliderState>,
    _subscriptions: Vec<Subscription>,
    _tray: Option<TrayIcon>,
    show_id: Option<MenuId>,
    quit_id: Option<MenuId>,
    hidden: bool,
    engine_visible: bool,
    started: Instant,
    quit_after: Option<Duration>,
    hwnd: isize,
    wake: Arc<AtomicBool>,
    background_requested: Arc<AtomicBool>,
    cycle_test: bool,
    ready_file: Option<std::path::PathBuf>,
}
impl NativeApp {
    pub fn new(
        engine: Engine,
        window: &mut Window,
        cx: &mut Context<Self>,
        args: &[String],
        wake: Arc<AtomicBool>,
        background_requested: Arc<AtomicBool>,
    ) -> Self {
        let cfg = engine.state.lock().config.clone();
        let selected = engine.state.lock().selected.clone();
        let brightness = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(100.)
                .step(1.)
                .default_value(cfg.brightness as f32)
        });
        let subscriptions = vec![cx.subscribe(&brightness, |this, _, event, cx| {
            if let SliderEvent::Change(v) = event {
                this.config.brightness = v.start().round() as u8;
                this.apply(cx);
            }
        })];
        let (tray, show_id, quit_id) = if args.iter().any(|a| a == "--no-tray") {
            (None, None, None)
        } else {
            let menu = Menu::new();
            let show = MenuItem::new("打开设置", true, None);
            let quit = MenuItem::new("退出 VK-Cool GPUI", true, None);
            let _ = menu.append(&show);
            let _ = menu.append(&quit);
            let tray = branding::tray_icon().ok().and_then(|icon| {
                TrayIconBuilder::new()
                    .with_tooltip("VK-Cool GPUI · 原生 Rust")
                    .with_icon(icon)
                    .with_menu(Box::new(menu))
                    .with_menu_on_left_click(false)
                    .build()
                    .ok()
            });
            (tray, Some(show.id().clone()), Some(quit.id().clone()))
        };
        let hwnd = match HasWindowHandle::window_handle(window)
            .expect("window handle")
            .as_raw()
        {
            RawWindowHandle::Win32(h) => h.hwnd.get(),
            _ => 0,
        };
        if let Err(error) = branding::set_window_icon(hwnd) {
            engine.set_error(Some(format!("窗口图标加载失败: {error}")));
        }
        let weak = cx.entity().downgrade();
        if tray.is_some() {
            window.on_window_should_close(cx, move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.hidden = true;
                    this.set_engine_visibility(false);
                    this.clear_preview(Some(window), cx);
                    this.background_requested.store(true, Ordering::Relaxed);
                    cx.quit();
                });
                false
            });
        }
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(delay) = this.update(cx, |this, cx| {
                    this.poll(cx);
                    if this.hidden || this.is_minimized() {
                        100
                    } else if matches!(
                        this.config.media_for(&this.selected).media_kind,
                        vk_cool_gpui::compositor::MediaKind::Gif
                            | vk_cool_gpui::compositor::MediaKind::Video
                    ) {
                        16
                    } else {
                        50
                    }
                }) else {
                    break;
                };
                cx.background_executor()
                    .timer(Duration::from_millis(delay))
                    .await;
            }
        })
        .detach();
        let quit_after = args
            .windows(2)
            .find(|a| a[0] == "--duration-ms")
            .and_then(|a| a[1].parse().ok())
            .map(Duration::from_millis);
        let hidden = args.iter().any(|a| a == "--hidden");
        if hidden {
            unsafe {
                let _ = ShowWindow(HWND(hwnd as _), SW_HIDE);
            }
            engine.send(Command::Visibility(false));
        }
        let ready_file = args
            .windows(2)
            .find(|a| a[0] == "--ready-file")
            .map(|a| std::path::PathBuf::from(&a[1]));
        let mut app = Self {
            engine,
            config: cfg,
            selected,
            preview: None,
            revision: 0,
            state_revision: 0,
            brightness,
            _subscriptions: subscriptions,
            _tray: tray,
            show_id,
            quit_id,
            hidden,
            engine_visible: !hidden,
            started: Instant::now(),
            quit_after,
            hwnd,
            wake,
            background_requested,
            cycle_test: args.iter().any(|a| a == "--cycle-test"),
            ready_file,
        };
        app.poll(cx);
        app
    }
    fn is_minimized(&self) -> bool {
        self.hwnd != 0 && unsafe { IsIconic(HWND(self.hwnd as _)).as_bool() }
    }
    fn set_engine_visibility(&mut self, visible: bool) {
        if self.engine_visible != visible {
            self.engine_visible = visible;
            self.engine.send(Command::Visibility(visible));
        }
    }
    fn clear_preview(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if let Some(previous) = self.preview.take() {
            cx.drop_image(previous, window);
        }
        self.revision = 0;
    }
    fn quit(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.background_requested.store(false, Ordering::Relaxed);
        self.clear_preview(window, cx);
        self.engine.send(Command::Stop);
        cx.quit();
    }
    fn reconcile_selected(&mut self, targets: &[DisplayTarget], engine_selected: &str) -> bool {
        if targets.iter().any(|t| t.id == self.selected) {
            return false;
        }
        let fallback = if targets.iter().any(|t| t.id == engine_selected) {
            engine_selected.to_owned()
        } else {
            targets.first().map(|t| t.id.clone()).unwrap_or_default()
        };
        if self.selected != fallback {
            self.selected = fallback;
            true
        } else {
            false
        }
    }
    fn apply(&mut self, cx: &mut Context<Self>) {
        self.engine.send(Command::Apply(self.config.clone()));
        cx.notify();
    }
    fn poll(&mut self, cx: &mut Context<Self>) {
        if self.cycle_test && self.started.elapsed() > Duration::from_millis(900) {
            self.set_engine_visibility(false);
            self.clear_preview(None, cx);
            self.background_requested.store(true, Ordering::Relaxed);
            cx.quit();
            return;
        }
        let mut should_show = self.wake.swap(false, Ordering::Relaxed);
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if branding::is_tray_wake_event(&event) {
                should_show = true;
            }
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if self.quit_id.as_ref() == Some(&event.id) {
                self.quit(None, cx);
                return;
            }
            if self.show_id.as_ref() == Some(&event.id) {
                should_show = true;
            }
        }
        if self.quit_after.is_some_and(|d| self.started.elapsed() >= d) {
            self.quit(None, cx);
            return;
        }
        if should_show {
            self.show(cx);
        }
        let visible = !self.hidden && !self.is_minimized();
        self.set_engine_visibility(visible);
        if !visible {
            self.clear_preview(None, cx);
            return;
        }
        let (state_rev, preview_rev, packet, engine_selected, targets) = {
            let s = self.engine.state.lock();
            (
                s.state_revision,
                s.preview_revision,
                s.preview.clone(),
                s.selected.clone(),
                s.targets.clone(),
            )
        };
        let mut changed = state_rev != self.state_revision;
        if changed {
            self.state_revision = state_rev;
        }
        changed |= self.reconcile_selected(&targets, &engine_selected);
        if engine_selected == self.selected && preview_rev != self.revision {
            if packet.len() >= 8 {
                let w = u32::from_le_bytes(packet[0..4].try_into().unwrap());
                let h = u32::from_le_bytes(packet[4..8].try_into().unwrap());
                let mut bgra = packet[8..].to_vec();
                for px in bgra.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
                if let Some(buffer) = image::RgbaImage::from_raw(w, h, bgra) {
                    let next = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
                    if let Some(previous) = self.preview.replace(next) {
                        cx.drop_image(previous, None);
                    }
                } else if let Some(previous) = self.preview.take() {
                    cx.drop_image(previous, None);
                }
            } else if let Some(previous) = self.preview.take() {
                cx.drop_image(previous, None);
            }
            self.revision = preview_rev;
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }
    fn show(&mut self, cx: &mut Context<Self>) {
        self.hidden = false;
        if self.hwnd != 0 {
            unsafe {
                let hwnd = HWND(self.hwnd as _);
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
            }
        }
        telemetry::bring_hwnd_to_foreground(self.hwnd);
        self.set_engine_visibility(true);
        cx.notify();
    }
    fn pick_media(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择图片、GIF 或视频".into()),
        });
        let selected = self.selected.clone();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(path) = paths.first()
            {
                let path = path.to_string_lossy().into_owned();
                let _ = this.update(cx, |this, cx| {
                    let mut media = this.config.media_for(&selected);
                    media.media_path = Some(path);
                    media.normalize();
                    this.config.screen_media.insert(selected, media);
                    this.apply(cx);
                });
            }
        })
        .detach();
    }
    fn pick_ffmpeg(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择 ffmpeg.exe".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(path) = paths.first()
            {
                let path = path.to_string_lossy().into_owned();
                let _ = this.update(cx, |this, cx| {
                    this.config.ffmpeg_path = Some(path);
                    this.config.video_decoder = VideoDecoder::Ffmpeg;
                    this.apply(cx);
                });
            }
        })
        .detach();
    }
    fn card(&self, cx: &App) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .rounded_xl()
    }
    fn toggle(
        &self,
        key: usize,
        label: &str,
        checked: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(label.to_owned())
            .child(
                Switch::new(("hud", key))
                    .accessibility_label(label.to_owned())
                    .checked(checked)
                    .on_change(cx.listener(move |this, v, _, cx| {
                        let c = &mut this.config;
                        *match key {
                            0 => &mut c.show_cpu_temp,
                            1 => &mut c.show_cpu_usage,
                            2 => &mut c.show_cpu_power,
                            3 => &mut c.show_cpu_freq,
                            4 => &mut c.show_gpu_temp,
                            5 => &mut c.show_gpu_usage,
                            6 => &mut c.show_gpu_power,
                            7 => &mut c.show_gpu_freq,
                            8 => &mut c.show_ram_usage,
                            9 => &mut c.show_clock,
                            _ => &mut c.swap_rb,
                        } = *v;
                        this.apply(cx);
                    })),
            )
    }
}
impl Render for NativeApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.preview.is_some()
            && let Some(path) = self.ready_file.take()
        {
            window.on_next_frame(move |_, _| {
                let _ = std::fs::write(path, chrono::Utc::now().to_rfc3339());
            });
            window.request_animation_frame();
        }
        let (targets, engine_selected, status, error, hardware, timing, t) = {
            let s = self.engine.state.lock();
            (
                s.targets.clone(),
                s.selected.clone(),
                s.status.clone(),
                s.error.clone(),
                s.hardware_requested,
                s.last_render_ms,
                s.telemetry.clone(),
            )
        };
        self.reconcile_selected(&targets, &engine_selected);
        let target = targets
            .iter()
            .find(|t| t.id == self.selected)
            .or(targets.first());
        let orientation = self
            .config
            .screen_orientations
            .get(&self.selected)
            .copied()
            .unwrap_or_default();
        let geometry = target.map(|t| display_geometry::resolve(t, orientation));
        let media = self.config.media_for(&self.selected);
        let mut displays = div().flex().flex_wrap().gap_2();
        for (i, target) in targets.iter().enumerate() {
            let id = target.id.clone();
            let active = id == self.selected;
            displays = displays.child(
                Button::new(("display", i))
                    .label(target.name.clone())
                    .when(active, |b| b.primary())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = id.clone();
                        this.engine.send(Command::Select(id.clone()));
                        cx.notify();
                    })),
            );
        }
        let mut orientations = div().flex().flex_wrap().gap_2();
        for (i, (value, label)) in [
            (Orientation::Auto, "自动"),
            (Orientation::Landscape, "横屏"),
            (Orientation::Portrait, "竖屏"),
            (Orientation::LandscapeFlipped, "横屏反向"),
            (Orientation::PortraitFlipped, "竖屏反向"),
        ]
        .into_iter()
        .enumerate()
        {
            orientations = orientations.child(
                Button::new(("orientation", i))
                    .small()
                    .label(label)
                    .when(value == orientation, |b| b.primary())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.config
                            .screen_orientations
                            .insert(this.selected.clone(), value);
                        this.apply(cx);
                    })),
            );
        }
        let mut themes = div().flex().flex_wrap().gap_2();
        for (i, (theme, label)) in [
            (BuiltinTheme::Glacier, "冰川指针"),
            (BuiltinTheme::Daylight, "晨曦极简"),
            (BuiltinTheme::Sky, "晴空仪表"),
            (BuiltinTheme::Mint, "薄荷青瓷"),
            (BuiltinTheme::Aurora, "极光扫秒"),
            (BuiltinTheme::Precision, "机械表盘"),
        ]
        .into_iter()
        .enumerate()
        {
            themes = themes.child(
                Button::new(("theme", i))
                    .label(label)
                    .when(
                        media.media_path.is_none() && media.builtin_theme == theme,
                        |b| b.primary(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.config.screen_media.insert(
                            this.selected.clone(),
                            MediaConfig {
                                builtin_theme: theme,
                                ..Default::default()
                            },
                        );
                        this.apply(cx);
                    })),
            );
        }
        let mut fps = div().flex().gap_2();
        for rate in [0, 15, 24, 30, 60] {
            fps = fps.child(
                Button::new(("fps", rate as usize))
                    .small()
                    .label(if rate == 0 {
                        "静态".into()
                    } else {
                        rate.to_string()
                    })
                    .when(self.config.fps == rate, |b| b.primary())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.config.fps = rate;
                        this.apply(cx);
                    })),
            );
        }
        let mut preview = div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .min_h(px(250.))
            .h(px(280.))
            .w_full()
            .rounded_lg()
            .bg(cx.theme().muted);
        if let (Some(image), Some(g)) = (&self.preview, geometry) {
            let scale = (440.0 / g.width as f32)
                .min(260.0 / g.height as f32)
                .min(1.5);
            preview = preview.child(
                img(image.clone())
                    .w(px(g.width as f32 * scale))
                    .h(px(g.height as f32 * scale))
                    .object_fit(ObjectFit::Contain),
            );
        } else {
            preview = preview.child("正在准备原生帧…");
        }
        let resolution = target
            .zip(geometry)
            .map(|(t, g)| {
                format!(
                    "原生 {}×{} · 画布 {}×{} · 旋转 {}°",
                    t.width, t.height, g.width, g.height, g.rotation
                )
            })
            .unwrap_or_default();
        let file_label = media
            .media_path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).file_name())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "PNG / JPG / WebP / GIF / MP4".into());
        let left = self
            .card(cx)
            .flex_1()
            .min_w_0()
            .child(div().font_semibold().child("屏幕预览"))
            .child(displays)
            .child(orientations)
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(resolution),
            )
            .child(preview)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("亮度")
                    .child(format!("{}%", self.config.brightness)),
            )
            .child(
                Slider::new(&self.brightness)
                    .flex_none()
                    .h(px(28.))
                    .accessibility_label("亮度"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("帧率")
                    .child(fps),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("屏幕输出")
                    .child(
                        Switch::new("output")
                            .checked(self.config.pushing)
                            .on_change(cx.listener(|this, v, _, cx| {
                                this.config.pushing = *v;
                                this.apply(cx);
                            })),
                    ),
            );
        let c = self.config.clone();
        let hud = self
            .card(cx)
            .child(div().font_semibold().child("信息监控叠加"))
            .child(
                div()
                    .flex()
                    .gap_6()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .flex_1()
                            .child(self.toggle(0, "CPU 温度", c.show_cpu_temp, cx))
                            .child(self.toggle(1, "CPU 占用", c.show_cpu_usage, cx))
                            .child(self.toggle(2, "CPU 功耗", c.show_cpu_power, cx))
                            .child(self.toggle(3, "CPU 频率", c.show_cpu_freq, cx))
                            .child(self.toggle(8, "内存占用", c.show_ram_usage, cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .flex_1()
                            .child(self.toggle(4, "GPU 温度", c.show_gpu_temp, cx))
                            .child(self.toggle(5, "GPU 占用", c.show_gpu_usage, cx))
                            .child(self.toggle(6, "GPU 功耗", c.show_gpu_power, cx))
                            .child(self.toggle(7, "GPU 频率", c.show_gpu_freq, cx))
                            .child(self.toggle(9, "时钟日期", c.show_clock, cx)),
                    ),
            )
            .child(self.toggle(10, "红蓝通道校准（RGB / BGR）", c.swap_rb, cx));
        let action = t.cpu_temp_action.clone();
        let mut device =
            self.card(cx)
                .child(div().font_semibold().child("设备与状态"))
                .child(div().text_sm().child(format!(
                        "CPU {}% · GPU {}°C / {}% · RAM {}%",
                        t.cpu_usage,
                        t.gpu_temp
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "--".into()),
                        t.gpu_usage.unwrap_or(0),
                        t.ram_usage
                    )))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("合成 {:.2} ms · {}", timing, status)),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            Button::new("connect")
                                .label(if hardware {
                                    "释放 USB · 返回预览"
                                } else {
                                    "连接 USB 屏幕"
                                })
                                .on_click(cx.listener(move |this, _, _, _| {
                                    this.engine.send(Command::Hardware(!hardware))
                                })),
                        )
                        .child(Button::new("retry").label("重新加载").on_click(
                            cx.listener(|this, _, _, _| this.engine.send(Command::Refresh)),
                        )),
                );
        if action.is_some() {
            device = device.child(Button::new("sensor").label("启用 CPU 温度").on_click(
                cx.listener(move |this, _, window, cx| {
                    if action.as_deref() == Some("install_pawnio") {
                        if let Err(e) = vk_cool_gpui::pawnio::install_embedded_pawnio() {
                            this.engine.set_error(Some(e));
                            cx.notify();
                        }
                        return;
                    }
                    match telemetry::relaunch_as_admin() {
                        Ok(()) => this.quit(Some(window), cx),
                        Err(e) => {
                            this.engine.set_error(Some(e));
                            cx.notify();
                        }
                    }
                }),
            ));
        }
        let mut right = div()
            .flex()
            .flex_col()
            .gap_4()
            .flex_1()
            .min_w_0()
            .child(
                self.card(cx)
                    .child(div().font_semibold().child("每块屏幕独立的主题与媒体"))
                    .child(themes)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child("视频解码")
                            .child(
                                Button::new("decoder-ffmpeg")
                                    .small()
                                    .label("FFmpeg（默认）")
                                    .when(self.config.video_decoder == VideoDecoder::Ffmpeg, |b| {
                                        b.primary()
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.config.video_decoder = VideoDecoder::Ffmpeg;
                                        this.apply(cx);
                                    })),
                            )
                            .child(
                                Button::new("decoder-native")
                                    .small()
                                    .label("Windows 原生")
                                    .when(
                                        self.config.video_decoder == VideoDecoder::WindowsNative,
                                        |b| b.primary(),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.config.video_decoder = VideoDecoder::WindowsNative;
                                        this.apply(cx);
                                    })),
                            )
                            .child(
                                Button::new("ffmpeg-path")
                                    .small()
                                    .label("指定 FFmpeg")
                                    .on_click(cx.listener(|this, _, _, cx| this.pick_ffmpeg(cx))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(div().text_sm().overflow_hidden().child(file_label))
                            .child(Button::new("browse").label("选择文件").on_click(
                                cx.listener(|this, _, window, cx| this.pick_media(window, cx)),
                            )),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("更改仅应用于当前选择的屏幕"),
                    ),
            )
            .child(hud)
            .child(device);
        if let Some(error) = error {
            right = right.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(cx.theme().background)
                    .text_sm()
                    .child(error),
            );
        }
        div()
            .id("native-app")
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    let mut media = this.config.media_for(&this.selected);
                    media.media_path = Some(path.to_string_lossy().into_owned());
                    media.normalize();
                    this.config
                        .screen_media
                        .insert(this.selected.clone(), media);
                    this.apply(cx);
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().muted)
            .text_color(cx.theme().foreground)
            .font_family("Microsoft YaHei UI")
            .text_sm()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_6()
                    .py_4()
                    .bg(cx.theme().background)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .items_center()
                            .child(div().text_xl().font_semibold().child("VK-Cool GPUI"))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Rust 原生"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(Button::new("folder").small().label("配置目录").on_click(
                                cx.listener(|this, _, _, cx| {
                                    let path = engine::config_path();
                                    if let Some(dir) = path.parent() {
                                        if let Err(e) = std::fs::create_dir_all(dir) {
                                            this.engine
                                                .set_error(Some(format!("无法创建配置目录: {e}")));
                                            cx.notify();
                                            return;
                                        }
                                        if path.exists() {
                                            cx.reveal_path(&path);
                                        } else {
                                            cx.open_with_system(dir);
                                        }
                                    } else {
                                        cx.reveal_path(&path);
                                    }
                                }),
                            ))
                            .child(Button::new("quit").small().label("退出").on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.quit(Some(window), cx);
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .id("content")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_5()
                    .child(div().flex().gap_5().child(left).child(right)),
            )
            .child(
                div()
                    .px_6()
                    .pb_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("独立配置 · 关闭窗口收至托盘 · 连接实体屏幕前请退出 VKtool"),
            )
    }
}
