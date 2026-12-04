//! A Win32 tray/message loop with no GPUI window or graphics device.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tray_icon::{
    TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem},
};
use vk_cool_gpui::engine::{Command, Engine};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage, WM_QUIT,
};

pub enum Action {
    Show,
    Quit,
}
pub fn run(
    engine: &Engine,
    wake: &Arc<AtomicBool>,
    deadline: Option<Instant>,
    test_reopen: bool,
) -> Action {
    engine.send(Command::Visibility(false));
    let menu = Menu::new();
    let show = MenuItem::new("打开设置", true, None);
    let quit = MenuItem::new("退出 VK-Cool GPUI", true, None);
    let _ = menu.append(&show);
    let _ = menu.append(&quit);
    let tray = vk_cool_gpui::branding::tray_icon().ok().and_then(|icon| {
        TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip("VK-Cool GPUI · 低内存后台")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .ok()
    });
    // Fail visibly rather than leave an unreachable process when tray creation fails.
    if tray.is_none() {
        return Action::Show;
    }
    let started = Instant::now();
    loop {
        let mut message = MSG::default();
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if message.message == WM_QUIT {
                    return Action::Quit;
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == *show.id() {
                return Action::Show;
            }
            if event.id == *quit.id() {
                return Action::Quit;
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if vk_cool_gpui::branding::is_tray_wake_event(&event) {
                return Action::Show;
            }
        }
        if engine.is_stopped() {
            return Action::Quit;
        }
        if wake.swap(false, Ordering::Relaxed)
            || (test_reopen && started.elapsed() > Duration::from_millis(350))
        {
            return Action::Show;
        }
        if deadline.is_some_and(|at| Instant::now() >= at) {
            return Action::Quit;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
