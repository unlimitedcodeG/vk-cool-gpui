//! Original VK-Cool artwork, shared by the window and both tray lifecycles.
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{IMAGE_ICON, LR_SHARED, LoadImageW, SendMessageW, WM_SETICON},
    },
    core::PCWSTR,
};

pub fn tray_guid() -> u128 {
    const BASE_GUID: u128 = 0x7c8e_4a31_9f2b_4d6e_a1b5_83c4_9201_7f3a;
    let Ok(ns) = std::env::var("VK_GPUI_BENCH_NAMESPACE") else {
        return BASE_GUID;
    };
    if ns.is_empty() {
        return BASE_GUID;
    }
    // Derive a deterministic, distinct UUIDv4-formatted GUID for isolated benchmark namespaces
    // so benchmark runs never disturb the user's pinned Windows taskbar tray icon.
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for byte in ns.as_bytes() {
        hash ^= *byte as u128;
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    let derived = (hash & !0x0000_0000_0000_f000_c000_0000_0000_0000)
        | 0x0000_0000_0000_4000_8000_0000_0000_0000;
    if derived == BASE_GUID {
        derived ^ 1
    } else {
        derived
    }
}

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
