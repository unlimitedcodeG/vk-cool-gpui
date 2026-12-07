use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    component::{
        StyledExt, Theme,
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
    TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuId, MenuItem},
};
use vk_cool_gpui::{
    branding,
    compositor::{BuiltinTheme, DisplayConfig, MediaConfig, MediaKind, VideoDecoder},
    display_geometry::{self, Orientation},
    engine::{self, Command, Engine},
    telemetry,
    usb_display::DisplayTarget,
};
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{IsIconic, SW_HIDE, SW_RESTORE, SW_SHOW, ShowWindow},
};

mod palette {
    use gpui_kit::*;

    pub const CANVAS: u32 = 0xf1f5f9;
    pub const SURFACE: u32 = 0xffffff;
    pub const SURFACE_SUBTLE: u32 = 0xf8fafc;
    pub const TRACK: u32 = 0xf1f5f9;
    pub const BORDER: u32 = 0xe2e8f0;
    pub const BORDER_STRONG: u32 = 0xcbd5e1;
    pub const DIVIDER: u32 = 0xf1f5f9;

    pub const INK_PRIMARY: u32 = 0x0f172a;
    pub const INK_BODY: u32 = 0x334155;
    pub const INK_MUTED: u32 = 0x64748b;
    pub const INK_SUBTLE: u32 = 0x94a3b8;

    pub const ACCENT: u32 = 0x0284c7;
    pub const ACCENT_BRIGHT: u32 = 0x0ea5e9;
    pub const ACCENT_HOVER: u32 = 0x0369a1;
    pub const ACCENT_ACTIVE: u32 = 0x075985;
    pub const ACCENT_SOFT: u32 = 0xf0f9ff;
    pub const ACCENT_BADGE: u32 = 0xe0f2fe;
    pub const ACCENT_BORDER: u32 = 0x7dd3fc;

    pub const EMERALD: u32 = 0x10b981;
    pub const EMERALD_SOFT: u32 = 0xecfdf5;
    pub const EMERALD_BORDER: u32 = 0xa7f3d0;
    pub const EMERALD_INK: u32 = 0x047857;

    pub const AMBER_SOFT: u32 = 0xfffbeb;
    pub const AMBER_BORDER: u32 = 0xfde68a;
    pub const AMBER_INK: u32 = 0xb45309;

    pub const DANGER_SOFT: u32 = 0xfef2f2;
    pub const DANGER_BORDER: u32 = 0xfecaca;
    pub const DANGER_INK: u32 = 0xb91c1c;

    pub fn card_shadow() -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: hsla(215. / 360., 0.28, 0.16, 0.045),
            offset: point(px(0.), px(2.)),
            blur_radius: px(10.),
            spread_radius: px(0.),
            inset: false,
        }]
    }

    pub fn pill_shadow() -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: hsla(215. / 360., 0.25, 0.16, 0.08),
            offset: point(px(0.), px(1.)),
            blur_radius: px(3.),
            spread_radius: px(0.),
            inset: false,
        }]
    }

    pub fn preview_shadow() -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: hsla(215. / 360., 0.30, 0.15, 0.10),
                offset: point(px(0.), px(8.)),
                blur_radius: px(22.),
                spread_radius: px(-2.),
                inset: false,
            },
            BoxShadow {
                color: hsla(215. / 360., 0.25, 0.15, 0.05),
                offset: point(px(0.), px(2.)),
                blur_radius: px(6.),
                spread_radius: px(0.),
                inset: false,
            },
        ]
    }
}

pub fn apply_theme(cx: &mut App) {
    Theme::update(cx, |theme| {
        theme.colors.background = rgb(palette::SURFACE).into();
        theme.colors.foreground = rgb(palette::INK_PRIMARY).into();
        theme.colors.muted = rgb(palette::CANVAS).into();
        theme.colors.muted_foreground = rgb(palette::INK_MUTED).into();
        theme.colors.border = rgb(palette::BORDER).into();
        theme.colors.primary = rgb(palette::ACCENT).into();
        theme.colors.primary_hover = rgb(palette::ACCENT_HOVER).into();
        theme.colors.primary_active = rgb(palette::ACCENT_ACTIVE).into();
        theme.colors.primary_foreground = rgb(0xffffff).into();
        theme.colors.button_primary = rgb(palette::ACCENT).into();
        theme.colors.button_primary_hover = rgb(palette::ACCENT_HOVER).into();
        theme.colors.button_primary_active = rgb(palette::ACCENT_ACTIVE).into();
        theme.colors.button_primary_foreground = rgb(0xffffff).into();
        theme.colors.slider_bar = rgb(palette::ACCENT_BRIGHT).into();
        theme.colors.slider_thumb = rgb(palette::ACCENT).into();
        theme.colors.switch = rgb(palette::BORDER_STRONG).into();
        theme.colors.switch_thumb = rgb(0xffffff).into();
        theme.radius = px(10.);
        theme.radius_lg = px(16.);
    });
}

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
        foreground_on_open: bool,
    ) -> Self {
        let (cfg, selected) = {
            let s = engine.state.lock();
            (s.active_config.clone(), s.selected.clone())
        };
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
                    .with_guid(branding::tray_guid())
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
                    this.wake.store(false, Ordering::Relaxed);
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
        } else if foreground_on_open {
            telemetry::bring_hwnd_to_foreground(hwnd);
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
        if self.engine.is_stopped() {
            self.quit(None, cx);
            return;
        }
        if self.cycle_test && self.started.elapsed() > Duration::from_millis(900) {
            self.set_engine_visibility(false);
            self.clear_preview(None, cx);
            self.background_requested.store(true, Ordering::Relaxed);
            cx.quit();
            return;
        }
        let mut should_show = self.wake.swap(false, Ordering::Relaxed);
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
    fn card(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(rgb(palette::SURFACE))
            .border_1()
            .border_color(rgb(palette::BORDER))
            .rounded_2xl()
            .shadow(palette::card_shadow())
    }
    fn hud_row(
        &self,
        key: usize,
        label: &str,
        value: Option<String>,
        checked: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .py_0p5()
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette::INK_BODY))
                    .child(label.to_owned()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .when_some(value, |d, val| {
                        d.child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(if checked {
                                    rgb(palette::INK_BODY)
                                } else {
                                    rgb(palette::INK_SUBTLE)
                                })
                                .child(val),
                        )
                    })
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
                    ),
            )
    }
    fn theme_card(
        &self,
        index: usize,
        spec: ThemeCardSpec,
        active: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = spec.theme;
        div()
            .id(("theme-card", index))
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2p5()
            .px_2p5()
            .py_2()
            .rounded_xl()
            .border_1()
            .cursor_pointer()
            .when(active, |d| {
                d.bg(rgb(palette::ACCENT_SOFT))
                    .border_color(rgb(palette::ACCENT_BORDER))
                    .shadow(palette::pill_shadow())
            })
            .when(!active, |d| {
                d.bg(rgb(palette::SURFACE_SUBTLE))
                    .border_color(rgb(palette::BORDER))
                    .hover(|s| {
                        s.bg(rgb(palette::TRACK))
                            .border_color(rgb(palette::BORDER_STRONG))
                    })
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.config.screen_media.insert(
                    this.selected.clone(),
                    MediaConfig {
                        builtin_theme: theme,
                        ..Default::default()
                    },
                );
                this.apply(cx);
            }))
            .child(
                div()
                    .w(px(28.))
                    .h(px(28.))
                    .flex_none()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(spec.swatch_border))
                    .bg(linear_gradient(
                        135.,
                        linear_color_stop(rgb(spec.swatch_start), 0.0),
                        linear_color_stop(rgb(spec.swatch_end), 1.0),
                    ))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(6.))
                            .h(px(6.))
                            .rounded_full()
                            .bg(rgb(spec.dot_color)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(if active {
                                rgb(palette::ACCENT_HOVER)
                            } else {
                                rgb(palette::INK_PRIMARY)
                            })
                            .child(spec.title),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(palette::INK_MUTED))
                            .child(spec.subtitle),
                    ),
            )
    }
}

#[derive(Clone, Copy)]
struct ThemeCardSpec {
    theme: BuiltinTheme,
    title: &'static str,
    subtitle: &'static str,
    swatch_start: u32,
    swatch_end: u32,
    swatch_border: u32,
    dot_color: u32,
}

const THEME_SPECS: [ThemeCardSpec; 6] = [
    ThemeCardSpec {
        theme: BuiltinTheme::Glacier,
        title: "冰川指针",
        subtitle: "亮白 · 橙秒针",
        swatch_start: 0xf8fafc,
        swatch_end: 0xdbeafe,
        swatch_border: 0xcbd5e1,
        dot_color: 0xf97316,
    },
    ThemeCardSpec {
        theme: BuiltinTheme::Daylight,
        title: "晨曦极简",
        subtitle: "暖白 · 红扫秒",
        swatch_start: 0xfffbeb,
        swatch_end: 0xfef3c7,
        swatch_border: 0xfde68a,
        dot_color: 0xef4444,
    },
    ThemeCardSpec {
        theme: BuiltinTheme::Sky,
        title: "晴空仪表",
        subtitle: "天蓝 · 亮环秒",
        swatch_start: 0xe0f2fe,
        swatch_end: 0x38bdf8,
        swatch_border: 0x7dd3fc,
        dot_color: 0xffffff,
    },
    ThemeCardSpec {
        theme: BuiltinTheme::Mint,
        title: "薄荷青瓷",
        subtitle: "清新 · 绿秒针",
        swatch_start: 0xdcfce7,
        swatch_end: 0x6ee7b7,
        swatch_border: 0x86efac,
        dot_color: 0x059669,
    },
    ThemeCardSpec {
        theme: BuiltinTheme::Aurora,
        title: "极光扫秒",
        subtitle: "深蓝 · 霓虹环",
        swatch_start: 0x0f172a,
        swatch_end: 0x0d9488,
        swatch_border: 0x134e4a,
        dot_color: 0x2dd4bf,
    },
    ThemeCardSpec {
        theme: BuiltinTheme::Precision,
        title: "机械表盘",
        subtitle: "深灰 · 红秒针",
        swatch_start: 0x1e293b,
        swatch_end: 0x0f172a,
        swatch_border: 0x334155,
        dot_color: 0xef4444,
    },
];

fn seg_pill(id: impl Into<ElementId>, label: impl Into<SharedString>, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_2p5()
        .py_1()
        .rounded_md()
        .text_xs()
        .cursor_pointer()
        .when(active, |d| {
            d.bg(rgb(palette::SURFACE))
                .text_color(rgb(palette::INK_PRIMARY))
                .font_semibold()
                .shadow(palette::pill_shadow())
        })
        .when(!active, |d| {
            d.text_color(rgb(palette::INK_MUTED))
                .font_medium()
                .hover(|s| s.text_color(rgb(palette::INK_PRIMARY)))
        })
        .child(label.into())
}

fn ghost_btn(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .px_2p5()
        .py_1()
        .rounded_lg()
        .border_1()
        .border_color(rgb(palette::BORDER))
        .bg(rgb(palette::SURFACE))
        .text_xs()
        .font_medium()
        .text_color(rgb(palette::INK_BODY))
        .cursor_pointer()
        .hover(|s| {
            s.bg(rgb(palette::SURFACE_SUBTLE))
                .border_color(rgb(palette::BORDER_STRONG))
                .text_color(rgb(palette::INK_PRIMARY))
        })
        .child(label.into())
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
        let (targets, engine_selected, status, error, hardware_connected, hardware_requested, timing, t) = {
            let s = self.engine.state.lock();
            (
                s.targets.clone(),
                s.selected.clone(),
                s.status.clone(),
                s.error.clone(),
                s.hardware,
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

        let native_res_badge = target
            .map(|t| format!("{}×{}", t.width, t.height))
            .unwrap_or_else(|| "320×240".into());
        let canvas_caption = target
            .zip(geometry)
            .map(|(t, g)| {
                if g.rotation == 0 {
                    format!("原生 {}×{}", t.width, t.height)
                } else {
                    format!("原生 {}×{} · {}°", t.width, t.height, g.rotation)
                }
            })
            .unwrap_or_default();
        let selected_screen_name = target
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "当前屏幕".into());

        let mode_badge = if self.config.fps == 0 {
            "STATIC"
        } else {
            match media.media_kind {
                MediaKind::Builtin => "BUILTIN",
                MediaKind::Image => "IMAGE",
                MediaKind::Gif => "GIF",
                MediaKind::Video => "VIDEO",
            }
        };
        let media_kind_badge = match media.media_kind {
            MediaKind::Builtin => "THEME",
            MediaKind::Image => "IMAGE",
            MediaKind::Gif => "GIF",
            MediaKind::Video => "VIDEO",
        };

        // Screen selector pills
        let mut displays = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .p_1()
            .rounded_lg()
            .bg(rgb(palette::TRACK));
        for (i, item) in targets.iter().enumerate() {
            let id = item.id.clone();
            let active = id == self.selected;
            let label = format!("{} · {}×{}", item.name, item.width, item.height);
            displays = displays.child(
                seg_pill(("display", i), label, active).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.selected = id.clone();
                        this.engine.send(Command::Select(id.clone()));
                        cx.notify();
                    },
                )),
            );
        }

        // Orientation segmented bar
        let mut orientations = div()
            .flex()
            .items_center()
            .gap_0p5()
            .p_1()
            .rounded_lg()
            .bg(rgb(palette::TRACK));
        for (i, (value, label)) in [
            (Orientation::Auto, "自动"),
            (Orientation::Landscape, "横屏"),
            (Orientation::Portrait, "竖屏"),
            (Orientation::LandscapeFlipped, "横反"),
            (Orientation::PortraitFlipped, "竖反"),
        ]
        .into_iter()
        .enumerate()
        {
            orientations = orientations.child(
                seg_pill(("orientation", i), label, value == orientation).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.config
                            .screen_orientations
                            .insert(this.selected.clone(), value);
                        this.apply(cx);
                    },
                )),
            );
        }

        // FPS segmented bar
        let mut fps = div()
            .flex()
            .items_center()
            .gap_1()
            .p_1()
            .rounded_lg()
            .bg(rgb(palette::TRACK));
        for rate in [0, 15, 24, 30, 60] {
            let label: SharedString = if rate == 0 {
                "静态".into()
            } else {
                rate.to_string().into()
            };
            fps = fps.child(
                seg_pill(("fps", rate as usize), label, self.config.fps == rate).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.config.fps = rate;
                        this.apply(cx);
                    }),
                ),
            );
        }

        // Preview stage with elevated bezel
        let mut preview_stage = div()
            .flex()
            .flex_1()
            .flex_col()
            .items_center()
            .justify_center()
            .min_h(px(268.))
            .w_full()
            .p_4()
            .rounded_xl()
            .bg(rgb(palette::SURFACE_SUBTLE))
            .border_1()
            .border_color(rgb(palette::DIVIDER));
        if let (Some(image), Some(g)) = (&self.preview, geometry) {
            let scale = (390.0 / g.width as f32)
                .min(240.0 / g.height as f32)
                .min(1.4);
            let w = px(g.width as f32 * scale);
            let h = px(g.height as f32 * scale);
            preview_stage = preview_stage.child(
                div()
                    .p_2()
                    .rounded_2xl()
                    .bg(rgb(palette::SURFACE))
                    .border_1()
                    .border_color(rgb(palette::BORDER))
                    .shadow(palette::preview_shadow())
                    .child(
                        div()
                            .w(w)
                            .h(h)
                            .rounded_xl()
                            .overflow_hidden()
                            .child(
                                img(image.clone())
                                    .w(w)
                                    .h(h)
                                    .object_fit(ObjectFit::Contain),
                            ),
                    ),
            );
        } else {
            preview_stage = preview_stage.child(
                div()
                    .text_xs()
                    .text_color(rgb(palette::INK_SUBTLE))
                    .child("正在准备原生帧…"),
            );
        }

        // Left Column: Card 1 (Screen Preview) + Card 2 (Output Controls)
        let preview_card = self
            .card()
            .flex_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(rgb(palette::INK_PRIMARY))
                            .child("屏幕预览"),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .bg(rgb(palette::TRACK))
                            .border_1()
                            .border_color(rgb(palette::BORDER))
                            .text_size(px(11.))
                            .font_semibold()
                            .text_color(rgb(palette::INK_MUTED))
                            .child(mode_badge),
                    ),
            )
            .child(displays)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(rgb(palette::INK_MUTED))
                                    .child("显示方向"),
                            )
                            .child(orientations),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette::INK_SUBTLE))
                            .child(canvas_caption),
                    ),
            )
            .child(preview_stage);

        let output_card = self
            .card()
            .gap_3p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .w(px(56.))
                            .flex_none()
                            .text_sm()
                            .font_medium()
                            .text_color(rgb(palette::INK_BODY))
                            .child("亮度"),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Slider::new(&self.brightness)
                                .flex_none()
                                .h(px(24.))
                                .accessibility_label("亮度"),
                        ),
                    )
                    .child(
                        div()
                            .w(px(40.))
                            .flex_none()
                            .text_right()
                            .text_sm()
                            .font_semibold()
                            .text_color(rgb(palette::ACCENT))
                            .child(format!("{}%", self.config.brightness)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(rgb(palette::INK_BODY))
                            .child("帧率"),
                    )
                    .child(fps),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(rgb(palette::INK_BODY))
                            .child("屏幕输出"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(if self.config.pushing {
                                        rgb(palette::ACCENT)
                                    } else {
                                        rgb(palette::INK_SUBTLE)
                                    })
                                    .child(if self.config.pushing {
                                        "推流中"
                                    } else {
                                        "已暂停"
                                    }),
                            )
                            .child(
                                Switch::new("output")
                                    .checked(self.config.pushing)
                                    .on_change(cx.listener(|this, v, _, cx| {
                                        this.config.pushing = *v;
                                        this.apply(cx);
                                    })),
                            ),
                    ),
            );

        let left = div()
            .flex()
            .flex_col()
            .gap_4()
            .w(px(450.))
            .flex_none()
            .child(preview_card)
            .child(output_card);

        // Right Column: Card 1 (Themes & Custom Media)
        let is_builtin = media.media_path.is_none();
        let mut theme_row_1 = div().flex().gap_2p5();
        for (i, spec) in THEME_SPECS[0..3].iter().enumerate() {
            theme_row_1 = theme_row_1.child(self.theme_card(
                i,
                *spec,
                is_builtin && media.builtin_theme == spec.theme,
                cx,
            ));
        }
        let mut theme_row_2 = div().flex().gap_2p5();
        for (i, spec) in THEME_SPECS[3..6].iter().enumerate() {
            theme_row_2 = theme_row_2.child(self.theme_card(
                i + 3,
                *spec,
                is_builtin && media.builtin_theme == spec.theme,
                cx,
            ));
        }

        let file_label = media
            .media_path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).file_name())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "拖放或选择 PNG / JPG / WebP / GIF / MP4".into());

        let ffmpeg_label: SharedString = self
            .config
            .ffmpeg_path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).file_name())
            .map(|p| format!("FFmpeg: {}", p.to_string_lossy()).into())
            .unwrap_or_else(|| "指定 FFmpeg".into());

        let media_card = self
            .card()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(rgb(palette::INK_PRIMARY))
                            .child("内置主题与自定义媒体"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette::INK_SUBTLE))
                            .child(format!("{} · 独立设置", selected_screen_name)),
                    ),
            )
            .child(div().flex().flex_col().gap_2().child(theme_row_1).child(theme_row_2))
            .child(
                div()
                    .id("media-dropzone")
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_3()
                    .py_2p5()
                    .rounded_xl()
                    .bg(rgb(palette::SURFACE_SUBTLE))
                    .border_1()
                    .border_color(rgb(palette::BORDER_STRONG))
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(rgb(palette::ACCENT_SOFT))
                            .border_color(rgb(palette::ACCENT_BORDER))
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.pick_media(window, cx)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_none()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(rgb(palette::ACCENT_BADGE))
                                    .text_size(px(11.))
                                    .font_semibold()
                                    .text_color(rgb(palette::ACCENT))
                                    .child(media_kind_badge),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(if media.media_path.is_some() {
                                        rgb(palette::INK_PRIMARY)
                                    } else {
                                        rgb(palette::INK_MUTED)
                                    })
                                    .overflow_hidden()
                                    .child(file_label),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .font_semibold()
                            .text_color(rgb(palette::ACCENT))
                            .child("浏览文件"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(rgb(palette::DIVIDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(rgb(palette::INK_MUTED))
                                    .child("视频解码"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_0p5()
                                    .p_0p5()
                                    .rounded_lg()
                                    .bg(rgb(palette::TRACK))
                                    .child(
                                        seg_pill(
                                            "decoder-ffmpeg",
                                            "FFmpeg",
                                            self.config.video_decoder == VideoDecoder::Ffmpeg,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.config.video_decoder = VideoDecoder::Ffmpeg;
                                            this.apply(cx);
                                        })),
                                    )
                                    .child(
                                        seg_pill(
                                            "decoder-native",
                                            "Windows 原生",
                                            self.config.video_decoder == VideoDecoder::WindowsNative,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.config.video_decoder = VideoDecoder::WindowsNative;
                                            this.apply(cx);
                                        })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("ffmpeg-path")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_xs()
                            .font_medium()
                            .text_color(rgb(palette::INK_MUTED))
                            .cursor_pointer()
                            .hover(|s| {
                                s.bg(rgb(palette::TRACK))
                                    .text_color(rgb(palette::INK_PRIMARY))
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.pick_ffmpeg(cx)))
                            .child(ffmpeg_label),
                    ),
            );

        // Right Column: Card 2 (HUD Telemetry Overlay with live values)
        let c = self.config.clone();
        let cpu_temp_str = t
            .cpu_temp
            .map(|v| format!("{v}°C"))
            .unwrap_or_else(|| "--".into());
        let cpu_usage_str = format!("{}%", t.cpu_usage);
        let cpu_power_str = t
            .cpu_power_w
            .map(|v| format!("{v}W"))
            .unwrap_or_else(|| "--".into());
        let cpu_freq_str = t
            .cpu_freq_ghz
            .map(|v| format!("{v:.2}G"))
            .unwrap_or_else(|| "--".into());
        let ram_str = format!("{}%", t.ram_usage);

        let gpu_temp_str = t
            .gpu_temp
            .map(|v| format!("{v}°C"))
            .unwrap_or_else(|| "--".into());
        let gpu_usage_str = t
            .gpu_usage
            .map(|v| format!("{v}%"))
            .unwrap_or_else(|| "--".into());
        let gpu_power_str = t
            .gpu_power_w
            .map(|v| format!("{v}W"))
            .unwrap_or_else(|| "--".into());
        let gpu_freq_str = t
            .gpu_freq_mhz
            .map(|v| format!("{v}M"))
            .unwrap_or_else(|| "--".into());
        let clock_str = t.clock.clone();

        let action = t.cpu_temp_action.clone();
        let hud_header_right = div()
            .flex()
            .items_center()
            .gap_2()
            .when_some(action, |d, act| {
                d.child(
                    div()
                        .id("sensor")
                        .px_2p5()
                        .py_0p5()
                        .rounded_full()
                        .bg(rgb(palette::AMBER_SOFT))
                        .border_1()
                        .border_color(rgb(palette::AMBER_BORDER))
                        .text_size(px(11.))
                        .font_semibold()
                        .text_color(rgb(palette::AMBER_INK))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, _cx| {
                            // Run UAC ShellExecute on an independent OS thread so it neither
                            // pumps nested Win32 messages on the GPUI STA thread nor gets
                            // dropped if the settings window closes to tray before UAC completes.
                            let is_install = act == "install_pawnio";
                            let engine = this.engine.clone();
                            if let Err(e) = std::thread::Builder::new()
                                .name("vk-uac-action".into())
                                .spawn(move || {
                                    let result = if is_install {
                                        vk_cool_gpui::pawnio::install_embedded_pawnio()
                                    } else {
                                        telemetry::relaunch_as_admin()
                                    };
                                    match result {
                                        Ok(()) if !is_install => engine.send(Command::Stop),
                                        Ok(()) => {}
                                        Err(err) => engine.set_error(Some(err)),
                                    }
                                })
                            {
                                this.engine
                                    .set_error(Some(format!("无法启动后台授权线程: {e}")));
                            }
                        }))
                        .child("启用 CPU 温度"),
                )
            })
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette::INK_SUBTLE))
                    .child("原生直读 · 实时同步"),
            );

        let hud_card = self
            .card()
            .flex_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(rgb(palette::INK_PRIMARY))
                            .child("信息监控叠加"),
                    )
                    .child(hud_header_right),
            )
            .child(
                div()
                    .flex()
                    .gap_6()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2p5()
                            .flex_1()
                            .min_w_0()
                            .child(self.hud_row(0, "CPU 温度", Some(cpu_temp_str), c.show_cpu_temp, cx))
                            .child(self.hud_row(1, "CPU 占用", Some(cpu_usage_str), c.show_cpu_usage, cx))
                            .child(self.hud_row(2, "CPU 功耗", Some(cpu_power_str), c.show_cpu_power, cx))
                            .child(self.hud_row(3, "CPU 频率", Some(cpu_freq_str), c.show_cpu_freq, cx))
                            .child(self.hud_row(8, "内存占用", Some(ram_str), c.show_ram_usage, cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2p5()
                            .flex_1()
                            .min_w_0()
                            .child(self.hud_row(4, "GPU 温度", Some(gpu_temp_str), c.show_gpu_temp, cx))
                            .child(self.hud_row(5, "GPU 占用", Some(gpu_usage_str), c.show_gpu_usage, cx))
                            .child(self.hud_row(6, "GPU 功耗", Some(gpu_power_str), c.show_gpu_power, cx))
                            .child(self.hud_row(7, "GPU 频率", Some(gpu_freq_str), c.show_gpu_freq, cx))
                            .child(self.hud_row(9, "时钟日期", Some(clock_str), c.show_clock, cx)),
                    ),
            )
            .child(
                div()
                    .pt_2p5()
                    .mt_auto()
                    .border_t_1()
                    .border_color(rgb(palette::DIVIDER))
                    .child(self.hud_row(10, "红蓝通道校准 (RGB / BGR)", None, c.swap_rb, cx)),
            );

        let mut right = div()
            .flex()
            .flex_col()
            .gap_4()
            .flex_1()
            .min_w_0()
            .child(media_card)
            .child(hud_card);

        if let Some(error) = error {
            right = right.child(
                div()
                    .px_3p5()
                    .py_2p5()
                    .rounded_xl()
                    .bg(rgb(palette::DANGER_SOFT))
                    .border_1()
                    .border_color(rgb(palette::DANGER_BORDER))
                    .text_xs()
                    .text_color(rgb(palette::DANGER_INK))
                    .child(error),
            );
        }

        // Connection pill in header
        let screen_count = targets.len();
        let conn_label = if hardware_connected {
            format!("USB 屏幕 ×{} · 已连接", screen_count)
        } else if hardware_requested {
            "正在连接 USB 屏幕…".into()
        } else {
            format!("预览模式 · {} 屏", screen_count)
        };
        let conn_pill = div()
            .id("connect-pill")
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .rounded_full()
            .border_1()
            .cursor_pointer()
            .when(hardware_connected, |d| {
                d.bg(rgb(palette::EMERALD_SOFT))
                    .border_color(rgb(palette::EMERALD_BORDER))
                    .text_color(rgb(palette::EMERALD_INK))
            })
            .when(!hardware_connected, |d| {
                d.bg(rgb(palette::SURFACE_SUBTLE))
                    .border_color(rgb(palette::BORDER))
                    .text_color(rgb(palette::INK_BODY))
                    .hover(|s| {
                        s.bg(rgb(palette::ACCENT_SOFT))
                            .border_color(rgb(palette::ACCENT_BORDER))
                            .text_color(rgb(palette::ACCENT_HOVER))
                    })
            })
            .on_click(cx.listener(move |this, _, _, _| {
                this.engine.send(Command::Hardware(!hardware_requested))
            }))
            .child(
                div()
                    .w(px(7.))
                    .h(px(7.))
                    .rounded_full()
                    .bg(if hardware_connected {
                        rgb(palette::EMERALD)
                    } else {
                        rgb(palette::ACCENT_BRIGHT)
                    }),
            )
            .child(div().text_xs().font_semibold().child(conn_label))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(if hardware_connected {
                        rgb(palette::EMERALD_INK)
                    } else {
                        rgb(palette::ACCENT)
                    })
                    .child(if hardware_requested {
                        "释放"
                    } else {
                        "连接"
                    }),
            );

        // Top Navigation Header
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .px_5()
            .py_3()
            .bg(rgb(palette::SURFACE))
            .border_b_1()
            .border_color(rgb(palette::BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .w(px(28.))
                            .h(px(28.))
                            .rounded_lg()
                            .bg(rgb(palette::INK_PRIMARY))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .font_bold()
                            .text_color(rgb(0xffffff))
                            .child("VK"),
                    )
                    .child(
                        div()
                            .text_base()
                            .font_bold()
                            .text_color(rgb(palette::INK_PRIMARY))
                            .child("VK-Cool GPUI"),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .bg(rgb(palette::TRACK))
                            .text_size(px(11.))
                            .font_medium()
                            .text_color(rgb(palette::INK_MUTED))
                            .child(native_res_badge),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette::INK_SUBTLE))
                            .mr_1()
                            .child("已同步"),
                    )
                    .child(conn_pill)
                    .child(
                        ghost_btn("retry", "刷新").on_click(cx.listener(|this, _, _, _| {
                            this.engine.send(Command::Refresh);
                        })),
                    )
                    .child(ghost_btn("folder", "配置目录").on_click(cx.listener(
                        |this, _, _, cx| {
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
                        },
                    )))
                    .child(ghost_btn("quit", "退出").on_click(cx.listener(
                        |this, _, window, cx| {
                            this.quit(Some(window), cx);
                        },
                    ))),
            );

        // Footer bar
        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .px_5()
            .pb_3()
            .pt_0p5()
            .text_xs()
            .text_color(rgb(palette::INK_SUBTLE))
            .child("关闭窗口自动销毁界面，仅留托盘后台低功耗运行 · 连接实体屏幕前请退出 VKtool")
            .child(format!("合成 {:.2} ms · {}", timing, status));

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
            .bg(rgb(palette::CANVAS))
            .text_color(rgb(palette::INK_PRIMARY))
            .font_family("Microsoft YaHei UI")
            .text_sm()
            .child(header)
            .child(
                div()
                    .id("content")
                    .flex_1()
                    .overflow_y_scroll()
                    .px_5()
                    .py_4()
                    .child(div().flex().gap_4().items_stretch().child(left).child(right)),
            )
            .child(footer)
    }
}
