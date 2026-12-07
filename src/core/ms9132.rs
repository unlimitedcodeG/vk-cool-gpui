//! MacroSilicon MS9132 (345F:9132), using the installed libusb-win32 driver.
//! Control and pixels share one physical device handle. The Flash serial/EDID
//! selects each panel's native mode; the same VID/PID covers different panels.

use std::ffi::{CStr, c_void};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const VID: u16 = 0x345F;
const PID: u16 = 0x9132;
const VIDEO_INTERFACE: i32 = 3;
const CHUNK_SIZE: usize = 64 * 1024;
const KEEP_ALIVE: Duration = Duration::from_millis(150);
const FOOTER: [u8; 8] = [0xFF, 0xC0, 0, 0, 0, 0, 0, 0];

// libusb-win32's public USB structs use #pragma pack(1), including pointers.
// Only enumeration prefixes are used; configurations are parsed as raw bytes.
#[repr(C, packed)]
struct UsbDevice {
    next: *mut UsbDevice,
    prev: *mut UsbDevice,
    filename: [u8; 512],
    bus: *mut UsbBus,
    descriptor: UsbDeviceDescriptor,
}

#[repr(C, packed)]
struct UsbBus {
    next: *mut UsbBus,
    prev: *mut UsbBus,
    dirname: [u8; 512],
    devices: *mut UsbDevice,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct UsbDeviceDescriptor {
    length: u8,
    descriptor_type: u8,
    usb_version: u16,
    class: u8,
    subclass: u8,
    protocol: u8,
    max_packet_size: u8,
    vendor: u16,
    product: u16,
    device_version: u16,
    manufacturer: u8,
    product_string: u8,
    serial: u8,
    configurations: u8,
}

type Control = unsafe extern "C" fn(*mut c_void, i32, i32, i32, i32, *mut u8, i32, i32) -> i32;

struct Libusb {
    init: unsafe extern "C" fn(),
    find_busses: unsafe extern "C" fn() -> i32,
    find_devices: unsafe extern "C" fn() -> i32,
    get_busses: unsafe extern "C" fn() -> *mut UsbBus,
    open: unsafe extern "C" fn(*mut UsbDevice) -> *mut c_void,
    close: unsafe extern "C" fn(*mut c_void) -> i32,
    claim: unsafe extern "C" fn(*mut c_void, i32) -> i32,
    release: unsafe extern "C" fn(*mut c_void, i32) -> i32,
    clear_halt: unsafe extern "C" fn(*mut c_void, u32) -> i32,
    get_descriptor: unsafe extern "C" fn(*mut c_void, u8, u8, *mut u8, i32) -> i32,
    control: Control,
    bulk_write: unsafe extern "C" fn(*mut c_void, i32, *mut u8, i32, i32) -> i32,
    strerror: unsafe extern "C" fn() -> *const i8,
}

struct CachedLoader<T> {
    cached: OnceLock<T>,
    init_lock: Mutex<()>,
}

impl<T> CachedLoader<T> {
    const fn new() -> Self {
        Self {
            cached: OnceLock::new(),
            init_lock: Mutex::new(()),
        }
    }

    fn get_or_try_init<E>(&self, load: impl FnOnce() -> Result<T, E>) -> Result<&T, E> {
        if let Some(value) = self.cached.get() {
            return Ok(value);
        }
        let _guard = self.init_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(value) = self.cached.get() {
            return Ok(value);
        }
        let value = load()?;
        Ok(self.cached.get_or_init(|| value))
    }
}

fn libusb() -> Result<&'static Libusb, String> {
    static API: CachedLoader<Libusb> = CachedLoader::new();
    API.get_or_try_init(|| unsafe { load_libusb() })
}

unsafe fn symbol<T: Copy>(dll: *mut c_void, name: &[u8]) -> Result<T, String> {
    unsafe {
        let address = GetProcAddress(dll, name.as_ptr());
        if address.is_null() {
            return Err(format!(
                "libusb0.dll 缺少 {}",
                String::from_utf8_lossy(&name[..name.len() - 1])
            ));
        }
        Ok(std::mem::transmute_copy(&address))
    }
}

unsafe fn resolve_libusb_symbols(dll: *mut c_void) -> Result<Libusb, String> {
    unsafe {
        Ok(Libusb {
            init: symbol(dll, b"usb_init\0")?,
            find_busses: symbol(dll, b"usb_find_busses\0")?,
            find_devices: symbol(dll, b"usb_find_devices\0")?,
            get_busses: symbol(dll, b"usb_get_busses\0")?,
            open: symbol(dll, b"usb_open\0")?,
            close: symbol(dll, b"usb_close\0")?,
            claim: symbol(dll, b"usb_claim_interface\0")?,
            release: symbol(dll, b"usb_release_interface\0")?,
            clear_halt: symbol(dll, b"usb_clear_halt\0")?,
            get_descriptor: symbol(dll, b"usb_get_descriptor\0")?,
            control: symbol(dll, b"usb_control_msg\0")?,
            bulk_write: symbol(dll, b"usb_bulk_write\0")?,
            strerror: symbol(dll, b"usb_strerror\0")?,
        })
    }
}

unsafe fn load_libusb() -> Result<Libusb, String> {
    unsafe {
        let mut system = [0u16; 32768];
        let len = GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) as usize;
        if len == 0 || len >= system.len() {
            return Err("无法定位 Windows USB 驱动库".into());
        }
        let path = format!("{}\\libusb0.dll", String::from_utf16_lossy(&system[..len]));
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        // Kept loaded for the lifetime of the cached function pointers; freed if symbol lookup fails.
        let dll = LoadLibraryW(wide.as_ptr());
        if dll.is_null() {
            return Err("未找到 64 位 libusb0.dll，MS9132 视频接口需要 libusb-win32 驱动".into());
        }
        let resolved = resolve_libusb_symbols(dll);
        if resolved.is_err() {
            let _ = FreeLibrary(dll);
        }
        resolved
    }
}

fn usb_error(api: &Libusb) -> String {
    unsafe {
        let text = (api.strerror)();
        if text.is_null() {
            "libusb0 错误".into()
        } else {
            CStr::from_ptr(text).to_string_lossy().into_owned()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mode {
    width: u32,
    height: u32,
    vic: u8,
}

fn mode_for_size(width: u32, height: u32) -> Option<Mode> {
    let vic = match (width, height) {
        (480, 480) => 143,
        (240, 320) => 147,
        (320, 240) => 148,
        (240, 240) => 156,
        (480, 272) => 159,
        (360, 960) => 160,
        (376, 960) => 171,
        (600, 1600) => 177,
        (320, 960) => 178,
        _ => return None,
    };
    Some(Mode { width, height, vic })
}

fn mode_from_serial(serial: &str) -> Option<Mode> {
    // New firmware: MCVKC030360*0960S... (four-digit width and height).
    for part in serial.as_bytes().windows(9) {
        if part[4] == b'*'
            && part[..4].iter().all(u8::is_ascii_digit)
            && part[5..].iter().all(u8::is_ascii_digit)
        {
            let width = std::str::from_utf8(&part[..4]).ok()?.parse().ok()?;
            let height = std::str::from_utf8(&part[5..]).ok()?.parse().ok()?;
            return mode_for_size(width, height);
        }
    }
    // Earlier A0 firmware stores the size without '*' or leading zeroes.
    if serial.starts_with("MCVKA0320240") {
        mode_for_size(320, 240)
    } else {
        None
    }
}

fn mode_from_edid(edid: &[u8; 128]) -> Option<Mode> {
    if edid[..8] != [0, 255, 255, 255, 255, 255, 255, 0]
        || edid.iter().fold(0u8, |sum, &b| sum.wrapping_add(b)) != 0
    {
        return None;
    }
    let width = ((edid[0x3A] as u32 & 0xF0) << 4) | edid[0x38] as u32;
    let height = ((edid[0x3D] as u32 & 0xF0) << 4) | edid[0x3B] as u32;
    mode_for_size(width, height)
}

fn frame_header(mode: Mode) -> [u8; 8] {
    let (w, h) = (mode.width, mode.height);
    [
        0xFF,
        0,
        0,
        0,
        0,
        (w >> 4) as u8,
        (((w & 15) << 4) | ((h >> 8) & 15)) as u8,
        h as u8,
    ]
}

#[derive(Debug, PartialEq, Eq)]
struct Endpoint {
    iface: i32,
    address: i32,
}

fn parse_video_endpoint(config: &[u8]) -> Result<Endpoint, String> {
    if config.len() < 9 || config[0] != 9 || config[1] != 2 {
        return Err("USB 配置描述符无效".into());
    }
    let total = u16::from_le_bytes([config[2], config[3]]) as usize;
    if total > config.len() || total < 9 {
        return Err("USB 配置描述符被截断".into());
    }
    let mut offset = 0;
    let mut video = false;
    while offset + 2 <= total {
        let len = config[offset] as usize;
        if len < 2 || offset + len > total {
            return Err("USB 描述符长度无效".into());
        }
        let part = &config[offset..offset + len];
        match part[1] {
            4 if len >= 9 => video = part[2] as i32 == VIDEO_INTERFACE && part[3] == 0,
            5 if len >= 7 && video && part[3] & 3 == 2 && part[2] & 0x80 == 0 => {
                return Ok(Endpoint {
                    iface: VIDEO_INTERFACE,
                    address: part[2] as i32,
                });
            }
            _ => {}
        }
        offset += len;
    }
    Err("未找到 MS9132 视频接口的 Bulk OUT 端点".into())
}

struct Bulk {
    handle: *mut c_void,
    endpoint: Endpoint,
    claimed: bool,
    label: String,
}

impl Drop for Bulk {
    fn drop(&mut self) {
        if let Ok(api) = libusb() {
            unsafe {
                if self.claimed {
                    (api.release)(self.handle, self.endpoint.iface);
                }
                (api.close)(self.handle);
            }
        }
    }
}

impl Bulk {
    fn report(&self, mut payload: [u8; 8], read: bool, pause: bool) -> Result<[u8; 8], String> {
        let api = libusb()?;
        let n = unsafe {
            (api.control)(
                self.handle,
                0x21,
                9,
                0x0300,
                0,
                payload.as_mut_ptr(),
                8,
                1000,
            )
        };
        if n != 8 {
            return Err(format!(
                "{} 控制命令 {:02X?} 写入失败: {n} {}",
                self.label,
                payload,
                usb_error(api)
            ));
        }
        let mut reply = [0; 8];
        if read {
            let n = unsafe {
                (api.control)(self.handle, 0xA1, 1, 0x0300, 0, reply.as_mut_ptr(), 8, 1000)
            };
            if n != 8 {
                return Err(format!(
                    "{} 控制响应失败: {n} {}",
                    self.label,
                    usb_error(api)
                ));
            }
            if payload[0] == 0xB5 && reply[..3] != payload[..3] {
                return Err(format!("{} 控制响应不匹配: {:02X?}", self.label, reply));
            }
        }
        if pause {
            let ms = match (payload[0], payload[1], payload[2]) {
                (0xA6, 7, _) => 105,
                (0xA6, 1 | 3 | 5, _) => 15,
                (0xA6, 2, _) => 25,
                (0xB5, 0, 0x32) => 108,
                _ => 3,
            };
            std::thread::sleep(Duration::from_millis(ms));
        }
        Ok(reply)
    }

    fn serial(&self) -> Result<String, String> {
        let mut serial = Vec::new();
        for (index, at) in [0xE0, 0xE8, 0xF0, 0xF8].into_iter().enumerate() {
            let reply = self.report([0xF5, 0, 0x1F, at, 0, 0, 0, 0], true, true)?;
            if index == 0 && reply[..2] != [0x5A, 0xA5] {
                return Ok(String::new());
            }
            serial.extend_from_slice(if index == 0 { &reply[3..] } else { &reply });
        }
        let end = serial
            .iter()
            .position(|&b| b == 0 || b == 255)
            .unwrap_or(serial.len());
        Ok(String::from_utf8_lossy(&serial[..end]).into_owned())
    }

    fn initialize(self) -> Result<Panel, String> {
        for (payload, read) in power_sequence() {
            self.report(payload, read, true)?;
        }
        let first_serial = self.serial()?;
        for [hi, lo] in [
            [0xC4, 0x24],
            [0xC6, 0x50],
            [0xC3, 0x0F],
            [0xFF, 0],
            [0xF0, 0],
            [0, 0x31],
            [0, 0x30],
            [0, 0x32],
            [0, 0x32],
        ] {
            self.report([0xB5, hi, lo, 0, 0, 0, 0, 0], true, true)?;
        }
        let mut edid = [0; 128];
        for at in (0..128).step_by(4) {
            let reply = self.report([0xB5, 0xC0, at as u8, 0, 0, 0, 0, 0], true, true)?;
            edid[at..at + 4].copy_from_slice(&reply[3..7]);
        }
        let serial = self.serial()?;
        // A serial that explicitly names an unsupported size must not silently
        // fall back to an unrelated timing: that can stall the pixel endpoint.
        let serial = if serial.is_empty() {
            first_serial
        } else {
            serial
        };
        let mode = mode_from_serial(&serial)
            .or_else(|| {
                if serial.contains('*') {
                    None
                } else {
                    mode_from_edid(&edid)
                }
            })
            .ok_or_else(|| format!("{} 无法识别屏幕模式（Flash: {serial}）", self.label))?;
        // Do not arm the bulk gate yet: GIF/video decoding can outlast the
        // device's receive window. Configure it immediately before first data.
        eprintln!(
            "MS9132 {}: {serial}, {}x{}, VIC {}",
            self.label, mode.width, mode.height, mode.vic
        );
        let mut frame = vec![0; 16 + (mode.width * mode.height * 2) as usize];
        frame[..8].copy_from_slice(&frame_header(mode));
        let end = frame.len();
        frame[end - 8..].copy_from_slice(&FOOTER);
        let id = if serial.is_empty() {
            self.label.clone()
        } else {
            format!("ms9132:{serial}")
        };
        let mount_rotation = if serial.starts_with("MCVKC03") && mode.width < mode.height {
            90
        } else {
            0
        };
        Ok(Panel {
            id,
            mount_rotation,
            bulk: self,
            mode,
            frame,
            primed: false,
            last_alive: Instant::now(),
            last_output_enable: Instant::now(),
            keepalive_errors: 0,
        })
    }
}

struct Panel {
    id: String,
    mount_rotation: u16,
    bulk: Bulk,
    mode: Mode,
    frame: Vec<u8>,
    primed: bool,
    last_alive: Instant,
    last_output_enable: Instant,
    keepalive_errors: u8,
}

impl Panel {
    fn push(&mut self, rgb565: &[u8]) -> Result<(), String> {
        if !self.primed {
            for (payload, read) in mode_sequence(self.mode) {
                self.bulk.report(payload, read, true)?;
            }
            self.last_alive = Instant::now();
        }
        encode_frame(rgb565, self.mode, &mut self.frame);
        let api = libusb()?;
        let mut offset = 0;
        while offset < self.frame.len() {
            let end = (offset + CHUNK_SIZE).min(self.frame.len());
            let n = unsafe {
                (api.bulk_write)(
                    self.bulk.handle,
                    self.bulk.endpoint.address,
                    self.frame[offset..end].as_mut_ptr(),
                    (end - offset) as i32,
                    2000,
                )
            };
            if n <= 0 || n as usize > end - offset {
                return Err(format!(
                    "{} 像素传输失败: {n}, 偏移 {offset}/{}: {}",
                    self.bulk.label,
                    self.frame.len(),
                    usb_error(api)
                ));
            }
            offset += n as usize;
        }
        // The frame trailer is pixel-protocol data, not the USB end-of-frame
        // submission. MS9132 panels require a separate zero-length transfer;
        // otherwise writes can succeed while the panel never commits a frame.
        let end = unsafe {
            (api.bulk_write)(
                self.bulk.handle,
                self.bulk.endpoint.address,
                self.frame.as_mut_ptr(),
                0,
                2000,
            )
        };
        if end != 0 {
            return Err(format!(
                "{} 提交帧结束包失败: {end} {}",
                self.id,
                usb_error(api)
            ));
        }
        if !self.primed {
            self.enable_output()?;
            self.primed = true;
            eprintln!(
                "MS9132 {}: first frame committed ({} bytes + USB ZLP), output enabled",
                self.id,
                self.frame.len()
            );
        }
        self.keepalive_errors = 0;
        self.keep_alive()
    }

    fn enable_output(&mut self) -> Result<(), String> {
        for (payload, read) in output_sequence() {
            self.bulk.report(payload, read, false)?;
        }
        self.last_output_enable = Instant::now();
        Ok(())
    }

    fn probe_alive(&mut self) -> Result<(), String> {
        self.bulk
            .report([0xB5, 0, 0x32, 0, 0, 0, 0, 0], true, false)?;
        self.last_alive = Instant::now();
        Ok(())
    }

    fn keep_alive(&mut self) -> Result<(), String> {
        // Initial media decoding can take seconds. The gate needs status
        // traffic even before the very first pixel frame has been submitted.
        if self.last_alive.elapsed() >= KEEP_ALIVE {
            self.probe_alive()?;
        }
        // The panel can silently disable video after an idle interval while
        // USB still answers. Reassert the idempotent output-on commands.
        if self.primed && self.last_output_enable.elapsed() >= Duration::from_secs(1) {
            self.enable_output()?;
        }
        Ok(())
    }

    fn recover(&mut self) -> Result<(), String> {
        self.primed = false;
        self.bulk
            .report([0xA6, 4, 0, 0, 0, 0, 0, 0], false, false)?;
        self.bulk
            .report([0xA6, 4, 1, 0, 0, 0, 0, 0], false, false)?;
        let api = libusb()?;
        let n = unsafe { (api.clear_halt)(self.bulk.handle, self.bulk.endpoint.address as u32) };
        if n < 0 {
            return Err(format!("{} 恢复像素端点失败: {}", self.id, usb_error(api)));
        }
        self.last_alive = Instant::now();
        Ok(())
    }
}

pub enum KeepAliveOutcome {
    Ok { recovered: Vec<String> },
    TransientError { error: String, recovered: Vec<String> },
    FatalDisconnect(String),
}

impl KeepAliveOutcome {
    pub fn into_result(self) -> Result<(), String> {
        match self {
            Self::Ok { .. } => Ok(()),
            Self::TransientError { error, .. } | Self::FatalDisconnect(error) => Err(error),
        }
    }
}

pub fn is_disconnect_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("nodevice")
        || lower.contains("no such device")
        || lower.contains("not connected")
        || lower.contains("device does not exist")
        || lower.contains("disconnected")
        || lower.contains("enodev")
        || lower.contains("1167")
}

fn deduplicate_panel_ids(ids: &mut [String]) {
    let mut used = std::collections::HashSet::with_capacity(ids.len());
    for id in ids.iter_mut() {
        if used.insert(id.clone()) {
            continue;
        }
        let base = id.clone();
        let mut suffix = 2usize;
        loop {
            let candidate = format!("{base}#{suffix}");
            if used.insert(candidate.clone()) {
                *id = candidate;
                break;
            }
            suffix += 1;
        }
    }
}

pub struct Session {
    panels: Vec<Panel>,
}

impl Session {
    pub fn count(&self) -> usize {
        self.panels.len()
    }
    pub fn resolution(&self) -> String {
        let mut sizes: Vec<_> = self
            .panels
            .iter()
            .map(|p| format!("{}x{}", p.mode.width, p.mode.height))
            .collect();
        sizes.sort();
        sizes.dedup();
        sizes.join(" / ")
    }
    pub fn targets(&self) -> Vec<crate::usb_display::DisplayTarget> {
        self.panels
            .iter()
            .enumerate()
            .map(|(i, panel)| crate::usb_display::DisplayTarget {
                id: panel.id.clone(),
                name: format!("MS9132 屏幕 {}", i + 1),
                width: panel.mode.width,
                height: panel.mode.height,
                mount_rotation: panel.mount_rotation,
            })
            .collect()
    }
    pub fn push(&mut self, target: &str, rgb565: &[u8]) -> Result<(), String> {
        let panel = self
            .panels
            .iter_mut()
            .find(|p| p.id == target)
            .ok_or("屏幕已断开或变更")?;
        let expected = (panel.mode.width * panel.mode.height * 2) as usize;
        if rgb565.len() != expected {
            return Err(format!("原生帧长度异常: {}, 应为 {expected}", rgb565.len()));
        }
        panel.push(rgb565)
    }
    pub fn keep_alive(&mut self) -> KeepAliveOutcome {
        let mut first_err: Option<String> = None;
        let mut recovered = Vec::new();
        let mut fatal = false;
        let mut failed_panels = 0usize;
        let total = self.panels.len();

        for panel in &mut self.panels {
            match panel.keep_alive() {
                Ok(()) => {
                    panel.keepalive_errors = 0;
                }
                Err(err) => {
                    // Actively probe the control read channel after recover(); calling keep_alive()
                    // directly would be a no-op because recover() resets last_alive and primed.
                    let ok_after_recover = panel.recover().is_ok() && panel.probe_alive().is_ok();
                    if ok_after_recover {
                        panel.keepalive_errors = 0;
                        recovered.push(panel.id.clone());
                        continue;
                    }
                    panel.keepalive_errors = panel.keepalive_errors.saturating_add(1);
                    failed_panels += 1;
                    if is_disconnect_error(&err) || panel.keepalive_errors >= 3 {
                        fatal = true;
                    }
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }

        match first_err {
            None => KeepAliveOutcome::Ok { recovered },
            Some(err) if fatal || failed_panels >= total => KeepAliveOutcome::FatalDisconnect(err),
            Some(error) => KeepAliveOutcome::TransientError { error, recovered },
        }
    }
    pub fn recover(&mut self, target: &str) -> Result<(), String> {
        self.panels
            .iter_mut()
            .find(|p| p.id == target)
            .ok_or("待恢复的屏幕已断开")?
            .recover()
    }
}

fn open_bulks() -> Result<Vec<Bulk>, String> {
    let api = libusb()?;
    let mut bulks = Vec::new();
    let mut first_err: Option<String> = None;
    let mut record_err = |msg: String| {
        eprintln!("MS9132 open skipped device: {msg}");
        if first_err.is_none() {
            first_err = Some(msg);
        }
    };
    unsafe {
        (api.init)();
        if (api.find_busses)() < 0 || (api.find_devices)() < 0 {
            return Err(format!("枚举 MS9132 失败: {}", usb_error(api)));
        }
        let mut bus = (api.get_busses)();
        while !bus.is_null() {
            let mut device = (*bus).devices;
            while !device.is_null() {
                let desc = (*device).descriptor;
                if desc.vendor == VID && desc.product == PID {
                    let raw = (*device).filename;
                    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                    let label = String::from_utf8_lossy(&raw[..end]).into_owned();
                    let handle = (api.open)(device);
                    if handle.is_null() {
                        record_err(format!(
                            "打开 MS9132 {label} 失败: {}，请退出其他控制软件",
                            usb_error(api)
                        ));
                        device = (*device).next;
                        continue;
                    }
                    let mut bulk = Bulk {
                        handle,
                        endpoint: Endpoint {
                            iface: VIDEO_INTERFACE,
                            address: 4,
                        },
                        claimed: false,
                        label,
                    };
                    let mut config = [0; 4096];
                    let n = (api.get_descriptor)(
                        handle,
                        2,
                        0,
                        config.as_mut_ptr(),
                        config.len() as i32,
                    );
                    if n < 9 || n as usize > config.len() {
                        record_err(format!("读取 MS9132 配置失败: {n} {}", usb_error(api)));
                        device = (*device).next;
                        continue;
                    }
                    match parse_video_endpoint(&config[..n as usize]) {
                        Ok(ep) => bulk.endpoint = ep,
                        Err(err) => {
                            record_err(err);
                            device = (*device).next;
                            continue;
                        }
                    }
                    let result = (api.claim)(handle, bulk.endpoint.iface);
                    if result < 0 {
                        record_err(format!(
                            "占用 MS9132 视频接口失败: {}，请退出其他控制软件",
                            usb_error(api)
                        ));
                        device = (*device).next;
                        continue;
                    }
                    bulk.claimed = true;
                    let result = (api.clear_halt)(handle, bulk.endpoint.address as u32);
                    if result < 0 {
                        record_err(format!("重置 MS9132 像素端点失败: {}", usb_error(api)));
                        device = (*device).next;
                        continue;
                    }
                    bulks.push(bulk);
                }
                device = (*device).next;
            }
            bus = (*bus).next;
        }
    }
    if bulks.is_empty() {
        return Err(first_err.unwrap_or_else(|| {
            "未找到 MS9132 屏幕 (345F:9132)，请检查连接和视频接口驱动".into()
        }));
    }
    Ok(bulks)
}

pub fn open() -> Result<Session, String> {
    let mut panels = Vec::new();
    let mut first_err: Option<String> = None;
    for bulk in open_bulks()? {
        match bulk.initialize() {
            Ok(panel) => panels.push(panel),
            Err(err) => {
                eprintln!("MS9132 panel init skipped: {err}");
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }
    if panels.is_empty() {
        return Err(first_err.unwrap_or_else(|| "MS9132 面板初始化失败".into()));
    }
    let mut ids: Vec<String> = panels.iter().map(|p| p.id.clone()).collect();
    deduplicate_panel_ids(&mut ids);
    for (panel, id) in panels.iter_mut().zip(ids) {
        panel.id = id;
    }
    Ok(Session { panels })
}

type Command = ([u8; 8], bool);

fn power_sequence() -> Vec<Command> {
    vec![
        ([0xA6, 3, 3, 0, 0, 0, 0, 0], false),
        ([0xB5, 0xC5, 0x58, 0, 0, 0, 0, 0], true),
        ([0xB6, 0xDE, 0xEE, 1, 0, 0, 0, 0], false),
        ([0xA6, 7, 1, 2, 0, 0, 0, 0], false),
        ([0xB5, 0xC4, 0x54, 0, 0, 0, 0, 0], true),
        ([0xA6, 5, 0, 0, 0, 0, 0, 0], false),
        ([0xB5, 0xC5, 0x55, 0, 0, 0, 0, 0], true),
        ([0xB5, 0xF0, 4, 0, 0, 0, 0, 0], true),
        ([0xB6, 0xF0, 4, 0x6D, 0, 0, 0, 0], false),
    ]
}

fn mode_sequence(mode: Mode) -> Vec<Command> {
    let (w, h) = (mode.width, mode.height);
    vec![
        ([0xA6, 5, 0, 0, 0, 0, 0, 0], false),
        ([0xB5, 0xC5, 0x55, 0, 0, 0, 0, 0], true),
        ([0xB5, 0xF5, 7, 0, 0, 0, 0, 0], true),
        ([0xB6, 0xF5, 7, 2, 0, 0, 0, 0], false),
        ([0xA6, 4, 0, 0, 0, 0, 0, 0], false),
        ([0xB5, 0xC5, 0x55, 0, 0, 0, 0, 0], true),
        ([0xB5, 0, 0x32, 0, 0, 0, 0, 0], true),
        ([0xA6, 3, 3, 0, 0, 0, 0, 0], false),
        ([0xB5, 0xC5, 0x58, 0, 0, 0, 0, 0], true),
        (
            [
                0xA6,
                1,
                (w >> 8) as u8,
                w as u8,
                (h >> 8) as u8,
                h as u8,
                0x22,
                0,
            ],
            false,
        ),
        ([0xB5, 0xC5, 0x55, 0, 0, 0, 0, 0], true),
        (
            [
                0xA6,
                2,
                mode.vic,
                0,
                (w >> 8) as u8,
                w as u8,
                (h >> 8) as u8,
                h as u8,
            ],
            true,
        ),
        ([0xB5, 0xC5, 0x57, 0, 0, 0, 0, 0], true),
        ([0xA6, 4, 1, 0, 0, 0, 0, 0], false),
        ([0xB5, 0xC5, 0x55, 0, 0, 0, 0, 0], true),
        ([0xB6, 0xF2, 0x4E, 0, 0, 0, 0, 0], false),
        ([0xB5, 0, 0x32, 0, 0, 0, 0, 0], true),
        ([0xB5, 0xF2, 0x42, 0, 0, 0, 0, 0], true),
    ]
}

fn output_sequence() -> Vec<Command> {
    vec![
        ([0xB5, 0xF5, 7, 0, 0, 0, 0, 0], true),
        ([0xB6, 0xF5, 7, 0, 0, 0, 0, 0], false),
        ([0xA6, 5, 1, 0, 0, 0, 0, 0], false),
        ([0xB5, 0xC5, 0x55, 0, 0, 0, 0, 0], true),
    ]
}

fn encode_frame(source: &[u8], mode: Mode, frame: &mut [u8]) {
    let body = &mut frame[8..8 + (mode.width * mode.height * 2) as usize];
    for (src, dst) in source
        .as_chunks::<4>()
        .0
        .iter()
        .zip(body.as_chunks_mut::<4>().0.iter_mut())
    {
        let (u0, y0, v0) = yuv(u16::from_le_bytes([src[0], src[1]]));
        let (u1, y1, v1) = yuv(u16::from_le_bytes([src[2], src[3]]));
        *dst = [u0.midpoint(u1), y0, v0.midpoint(v1), y1];
    }
}

fn yuv(pixel: u16) -> (u8, u8, u8) {
    let (r, g, b) = (
        ((pixel >> 11) & 31) as i32,
        ((pixel >> 5) & 63) as i32,
        (pixel & 31) as i32,
    );
    let (r, g, b) = (
        (r << 3) | (r >> 2),
        (g << 2) | (g >> 4),
        (b << 3) | (b >> 2),
    );
    let y = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8;
    let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
    let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
    (u, y, v)
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "exclusive access to attached MS9132 panels"]
    fn black_screen_diag() {
        let started = Instant::now();
        let telemetry = crate::telemetry::TelemetryCollector::new().sample();
        eprintln!("telemetry initialization: {:?}", started.elapsed());
        let bulks = open_bulks().expect("open diagnostic interfaces");
        for bulk in &bulks {
            eprintln!(
                "PRE-INIT {} {}",
                bulk.label,
                bulk.serial().unwrap_or_default()
            );
            for (hi, lo) in [(0, 0x32), (0xF5, 7), (0xF0, 5), (0xC5, 0x55)] {
                eprintln!(
                    "reg {hi:02X}{lo:02X}: {:02X?}",
                    bulk.report([0xB5, hi, lo, 0, 0, 0, 0, 0], true, false)
                );
            }
        }
        let mut session = Session {
            panels: bulks
                .into_iter()
                .map(Bulk::initialize)
                .collect::<Result<Vec<_>, _>>()
                .unwrap(),
        };
        let cfg = crate::load_persisted_config();
        let decode_started = Instant::now();
        let targets = session.targets();
        let mut maintenance_ticks = 0;
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let prepared =
            crate::compositor::RenderSet::prepare_with_maintenance(&cfg, &targets, &cancel, || {
                maintenance_ticks += 1;
                session.keep_alive().into_result()
            })
            .expect("decode current per-panel media");
        assert!(
            prepared.errors.is_empty(),
            "panel decode errors: {:?}",
            prepared.errors
        );
        let mut bank = prepared.ready;
        eprintln!(
            "media decode: {:?}, maintenance cycles: {maintenance_ticks}",
            decode_started.elapsed()
        );
        for index in 0..60 {
            let started = Instant::now();
            session.keep_alive().into_result().expect("keep alive");
            if index == 20 {
                let target = targets
                    .iter()
                    .find(|t| t.width == 320 && t.height == 240)
                    .unwrap();
                let unaffected: Vec<_> = session
                    .panels
                    .iter()
                    .filter(|p| p.id != target.id)
                    .map(|p| (p.id.clone(), p.primed, p.last_output_enable))
                    .collect();
                session.recover(&target.id).expect("single-panel recovery");
                for (id, primed, last_output_enable) in unaffected {
                    let panel = session.panels.iter().find(|p| p.id == id).unwrap();
                    assert_eq!(panel.primed, primed);
                    assert_eq!(panel.last_output_enable, last_output_enable);
                }
                eprintln!("single-panel recovery injected; other screen state preserved");
            }
            for entry in &mut bank.entries {
                let id = entry.target.id.clone();
                let animated = entry.is_animated(&cfg);
                if !animated && index != 0 && index != 20 {
                    continue;
                }
                let frame = entry.render_next(&cfg, &telemetry, animated);
                if index == 0 {
                    eprintln!(
                        "FRAME {id} bytes={} nonzero={}",
                        frame.len(),
                        frame.iter().filter(|&&b| b != 0).count()
                    );
                }
                session.push(&id, frame).expect("send live frame");
            }
            if index % 15 == 0 {
                for panel in &session.panels {
                    eprintln!(
                        "frame {index} {} reg F507={:02X?} F005={:02X?}",
                        panel.id,
                        panel
                            .bulk
                            .report([0xB5, 0xF5, 7, 0, 0, 0, 0, 0], true, false),
                        panel
                            .bulk
                            .report([0xB5, 0xF0, 5, 0, 0, 0, 0, 0], true, false)
                    );
                }
            }
            if let Some(wait) = Duration::from_millis(66).checked_sub(started.elapsed()) {
                std::thread::sleep(wait);
            }
        }
        eprintln!("60 mixed-media diagnostic cycles completed");
    }

    #[test]
    fn detects_distinct_panels_sharing_vid_pid() {
        assert_eq!(
            mode_from_serial("MCVKC030360*0960S242603374"),
            mode_for_size(360, 960)
        );
        assert_eq!(
            mode_from_serial("MCVKA032024026062"),
            mode_for_size(320, 240)
        );
        assert_eq!(mode_from_serial("MCVK0480*0480"), mode_for_size(480, 480));
        assert_eq!(mode_from_serial("MCVK9999*9999"), None);
        assert_eq!(mode_from_serial("unknown"), None);
    }

    #[test]
    fn non_multiple_of_16_width_is_encoded_in_header() {
        assert_eq!(
            frame_header(mode_for_size(360, 960).unwrap()),
            [0xFF, 0, 0, 0, 0, 0x16, 0x83, 0xC0]
        );
        assert_eq!(
            frame_header(mode_for_size(320, 240).unwrap()),
            [0xFF, 0, 0, 0, 0, 0x14, 0, 0xF0]
        );
    }

    #[test]
    fn endpoint_stays_associated_with_video_interface() {
        let mut config = vec![
            9, 2, 0, 0, 2, 1, 0, 0x80, 50, 9, 4, 3, 0, 1, 0xFF, 0, 0, 0, 7, 5, 4, 2, 0, 2, 0, 9, 4,
            4, 0, 1, 0xFF, 0, 0, 0, 7, 5, 5, 2, 0, 2, 0,
        ];
        let len = config.len() as u16;
        config[2..4].copy_from_slice(&len.to_le_bytes());
        assert_eq!(
            parse_video_endpoint(&config).unwrap(),
            Endpoint {
                iface: 3,
                address: 4
            }
        );
        config.pop();
        assert!(parse_video_endpoint(&config).is_err());
    }

    #[test]
    fn native_pixels_fill_entire_wire_frame_without_letterboxing() {
        let mode = mode_for_size(360, 960).unwrap();
        let mut frame = vec![0; 16 + (mode.width * mode.height * 2) as usize];
        frame[..8].copy_from_slice(&frame_header(mode));
        let end = frame.len();
        frame[end - 8..].copy_from_slice(&FOOTER);
        let source = vec![255; (mode.width * mode.height * 2) as usize];
        encode_frame(&source, mode, &mut frame);
        assert_eq!(&frame[..8], &frame_header(mode));
        assert_eq!(&frame[end - 8..], &FOOTER);
        assert_eq!(&frame[8..12], &[128, 235, 128, 235]);
        assert_eq!(&frame[end - 12..end - 8], &[128, 235, 128, 235]);
        assert_eq!(frame.len(), 691216);
    }

    #[test]
    fn cached_loader_retries_after_transient_error_and_caches_success() {
        let loader = CachedLoader::<u32>::new();
        let mut attempts = 0usize;

        let err1 = loader
            .get_or_try_init(|| {
                attempts += 1;
                Err::<u32, _>("missing libusb0.dll")
            })
            .unwrap_err();
        assert_eq!(err1, "missing libusb0.dll");
        assert_eq!(attempts, 1);

        let err2 = loader
            .get_or_try_init(|| {
                attempts += 1;
                Err::<u32, _>("still missing")
            })
            .unwrap_err();
        assert_eq!(err2, "still missing");
        assert_eq!(attempts, 2);

        let ok1 = *loader
            .get_or_try_init(|| {
                attempts += 1;
                Ok::<u32, &'static str>(42)
            })
            .unwrap();
        assert_eq!(ok1, 42);
        assert_eq!(attempts, 3);

        let ok2 = *loader
            .get_or_try_init(|| -> Result<u32, &'static str> {
                attempts += 1;
                panic!("cached success must not re-invoke loader")
            })
            .unwrap();
        assert_eq!(ok2, 42);
        assert_eq!(attempts, 3);
    }

    #[test]
    fn duplicate_ms9132_serials_are_disambiguated_preserving_first_id() {
        let mut ids = vec![
            "ms9132:MCVK0480*0480".to_string(),
            "ms9132:MCVK0480*0480".to_string(),
            "ms9132:MCVK0480*0480#2".to_string(),
            "ms9132:MCVK0480*0480".to_string(),
        ];
        deduplicate_panel_ids(&mut ids);
        assert_eq!(
            ids,
            vec![
                "ms9132:MCVK0480*0480",
                "ms9132:MCVK0480*0480#2",
                "ms9132:MCVK0480*0480#2#2",
                "ms9132:MCVK0480*0480#3",
            ]
        );
    }

    #[test]
    fn disconnect_error_classifier_matches_rusb_and_libusb0_messages() {
        assert!(is_disconnect_error(
            "像素传输失败: No such device (it may have been disconnected)"
        ));
        assert!(is_disconnect_error("NoDevice"));
        assert!(is_disconnect_error("win32 error 1167: device is not connected"));
        assert!(!is_disconnect_error("Operation timed out"));
    }
}
