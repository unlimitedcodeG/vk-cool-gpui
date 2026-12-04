//! Original VK-Cool artwork, shared by the window and both tray lifecycles.
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{IMAGE_ICON, LR_SHARED, LoadImageW, SendMessageW, WM_SETICON},
    },
    core::PCWSTR,
};

pub fn tray_icon() -> Result<tray_icon::Icon, String> {
    let rgba = image::load_from_memory(include_bytes!("../resources/icons/tray.png"))
        .map_err(|e| e.to_string())?
        .into_rgba8();
    let (width, height) = rgba.dimensions();
    tray_icon::Icon::from_rgba(rgba.into_raw(), width, height).map_err(|e| e.to_string())
}
pub fn is_tray_wake_event(event: &tray_icon::TrayIconEvent) -> bool {
    matches!(
        event,
        tray_icon::TrayIconEvent::Click {
            button: tray_icon::MouseButton::Left,
            button_state: tray_icon::MouseButtonState::Up,
            ..
        } | tray_icon::TrayIconEvent::DoubleClick {
            button: tray_icon::MouseButton::Left,
            ..
        }
    )
}

pub fn set_window_icon(hwnd: isize) -> Result<(), String> {
    unsafe {
        let module = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        // Win32 MAKEINTRESOURCEW(1) encodes integer resource ID `1 ICON` from resources/app.rc
        // in the low 16 bits; literal 1 is required (std::ptr::dangling::<u16>() would be 2).
        #[allow(clippy::manual_dangling_ptr)]
        let resource_id = PCWSTR(1usize as *const u16);
        for (kind, size) in [(1, 32), (0, 16)] {
            let icon = LoadImageW(
                Some(HINSTANCE(module.0)),
                resource_id,
                IMAGE_ICON,
                size,
                size,
                LR_SHARED,
            )
            .map_err(|e| e.to_string())?;
            SendMessageW(
                HWND(hwnd as _),
                WM_SETICON,
                Some(WPARAM(kind)),
                Some(LPARAM(icon.0 as isize)),
            );
        }
    }
    Ok(())
}
