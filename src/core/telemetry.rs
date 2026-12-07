use crate::pawnio::{PawnIoAmdSensor, PawnIoStatus};
use chrono::{Local, Timelike};
use nvml_wrapper::Nvml;
use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureSensor};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::thread::JoinHandle;

static SINGLE_INSTANCE_MUTEX: AtomicIsize = AtomicIsize::new(0);
static WAKE_EVENT_HANDLE: Mutex<Option<isize>> = Mutex::new(None);
static WAKE_EVENT_STOPPING: AtomicBool = AtomicBool::new(false);
static WAKE_LISTENER_THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
static RELAUNCHING_ADMIN: AtomicBool = AtomicBool::new(false);

#[repr(C)]
struct SecurityAttributes {
    n_length: u32,
    lp_security_descriptor: *mut c_void,
    b_inherit_handle: i32,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct TelemetrySnapshot {
    pub cpu_usage: u32,
    pub cpu_temp: Option<u32>,
    pub cpu_power_w: Option<u32>,
    pub cpu_freq_ghz: Option<f32>,
    pub cpu_temp_note: Option<String>,
    pub cpu_temp_action: Option<String>, // "install_pawnio" | "relaunch_admin"
    pub gpu_temp: Option<u32>,
    pub gpu_usage: Option<u32>,
    pub gpu_power_w: Option<u32>,
    pub gpu_freq_mhz: Option<u32>,
    pub ram_usage: u32,
    pub clock: String,
    pub clock_sec: String,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub date_str: String,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FileTime {
    low: u32,
    high: u32,
}

impl FileTime {
    fn to_u64(self) -> u64 {
        ((self.high as u64) << 32) | (self.low as u64)
    }
}

#[repr(C)]
struct MemoryStatusEx {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessorPowerInformation {
    number: u32,
    max_mhz: u32,
    current_mhz: u32,
    mhz_limit: u32,
    max_idle_state: u32,
    current_idle_state: u32,
}

#[repr(C)]
struct PdhFmtCounterValueDouble {
    c_status: u32,
    _pad: u32,
    double_value: f64,
}

#[repr(C)]
struct PdhFmtCountervalueItemW {
    sz_name: *const u16,
    fmt_value: PdhFmtCounterValueDouble,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    fn GetSystemTimes(
        lp_idle_time: *mut FileTime,
        lp_kernel_time: *mut FileTime,
        lp_user_time: *mut FileTime,
    ) -> i32;

    fn OpenFileMappingW(
        dw_desired_access: u32,
        b_inherit_handle: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn MapViewOfFile(
        h_file_mapping_object: *mut c_void,
        dw_desired_access: u32,
        dw_file_offset_high: u32,
        dw_file_offset_low: u32,
        dw_number_of_bytes_to_map: usize,
    ) -> *const u8;
    fn UnmapViewOfFile(lp_base_address: *const u8) -> i32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
    fn CreateMutexW(
        lp_mutex_attributes: *mut c_void,
        b_initial_owner: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn OpenMutexW(
        dw_desired_access: u32,
        b_inherit_handle: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn ReleaseMutex(h_mutex: *mut c_void) -> i32;
    fn CreateEventW(
        lp_event_attributes: *mut SecurityAttributes,
        b_manual_reset: i32,
        b_initial_state: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn OpenEventW(
        dw_desired_access: u32,
        b_inherit_handle: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn SetEvent(h_event: *mut c_void) -> i32;
    fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
    fn GetCurrentThreadId() -> u32;
    fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    fn GetLastError() -> u32;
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

#[link(name = "user32")]
unsafe extern "system" {
    fn AllowSetForegroundWindow(dw_process_id: u32) -> i32;
    fn GetForegroundWindow() -> *mut c_void;
    fn GetWindowThreadProcessId(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
    fn AttachThreadInput(id_attach: u32, id_attach_to: u32, f_attach: i32) -> i32;
    fn IsIconic(hwnd: *mut c_void) -> i32;
    fn ShowWindow(hwnd: *mut c_void, n_cmd_show: i32) -> i32;
    fn BringWindowToTop(hwnd: *mut c_void) -> i32;
    fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
    fn SetActiveWindow(hwnd: *mut c_void) -> *mut c_void;
    fn SetWindowPos(
        hwnd: *mut c_void,
        hwnd_insert_after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        u_flags: u32,
    ) -> i32;
}

#[link(name = "powrprof")]
unsafe extern "system" {
    fn CallNtPowerInformation(
        information_level: i32,
        input_buffer: *const c_void,
        input_buffer_length: u32,
        output_buffer: *mut c_void,
        output_buffer_length: u32,
    ) -> i32;
}

#[link(name = "pdh")]
unsafe extern "system" {
    fn PdhOpenQueryW(
        sz_data_source: *const u16,
        dw_user_data: usize,
        ph_query: *mut *mut c_void,
    ) -> u32;
    fn PdhAddEnglishCounterW(
        h_query: *mut c_void,
        sz_full_counter_path: *const u16,
        dw_user_data: usize,
        ph_counter: *mut *mut c_void,
    ) -> u32;
    fn PdhCollectQueryData(h_query: *mut c_void) -> u32;
    fn PdhGetFormattedCounterValue(
        h_counter: *mut c_void,
        dw_format: u32,
        lpdw_type: *mut u32,
        p_value: *mut PdhFmtCounterValueDouble,
    ) -> u32;
    fn PdhGetFormattedCounterArrayW(
        h_counter: *mut c_void,
        dw_format: u32,
        lpdw_buffer_size: *mut u32,
        lpdw_item_count: *mut u32,
        item_buffer: *mut PdhFmtCountervalueItemW,
    ) -> u32;
    fn PdhCloseQuery(h_query: *mut c_void) -> u32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn IsUserAnAdmin() -> i32;
    fn ShellExecuteW(
        hwnd: *mut c_void,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
}

pub fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

fn object_name(kind: &str) -> String {
    let namespace = std::env::var("VK_GPUI_BENCH_NAMESPACE")
        .ok()
        .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    let extra = namespace
        .map(|n| format!("Benchmark_{n}_"))
        .unwrap_or_default();
    format!("Local\\VKCoolGPUI{extra}{kind}\0")
}

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_ALREADY_EXISTS: u32 = 183;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MutexCreateOutcome {
    Acquired,
    AlreadyExists,
    UnexpectedFailure,
}

fn classify_create_mutex_result(handle_is_null: bool, last_error: u32) -> MutexCreateOutcome {
    if handle_is_null {
        if last_error == ERROR_ACCESS_DENIED {
            MutexCreateOutcome::AlreadyExists
        } else {
            MutexCreateOutcome::UnexpectedFailure
        }
    } else if last_error == ERROR_ALREADY_EXISTS {
        MutexCreateOutcome::AlreadyExists
    } else {
        MutexCreateOutcome::Acquired
    }
}

enum AcquireNamedMutex {
    Owned(*mut c_void),
    FailOpen,
    AlreadyRunning,
}

fn acquire_named_mutex_with_retry(
    name: &[u16],
    max_attempts: u32,
    retry_delay: std::time::Duration,
) -> AcquireNamedMutex {
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        unsafe {
            let handle = CreateMutexW(std::ptr::null_mut(), 1, name.as_ptr());
            let last_err = GetLastError();
            match classify_create_mutex_result(handle.is_null(), last_err) {
                MutexCreateOutcome::Acquired => return AcquireNamedMutex::Owned(handle),
                MutexCreateOutcome::UnexpectedFailure => return AcquireNamedMutex::FailOpen,
                MutexCreateOutcome::AlreadyExists => {
                    if !handle.is_null() {
                        CloseHandle(handle);
                    }
                    if attempt + 1 < attempts {
                        std::thread::sleep(retry_delay);
                        continue;
                    }
                    return AcquireNamedMutex::AlreadyRunning;
                }
            }
        }
    }
    AcquireNamedMutex::AlreadyRunning
}

/// Ensure single instance across user session.
/// When another instance is already running (including an elevated instance that returns
/// `ERROR_ACCESS_DENIED`), immediately signals its wake event so the existing window pops to
/// the foreground (unless `--wait-handoff` retries succeed during UAC elevation restart).
pub fn acquire_single_instance_mutex() -> bool {
    let name: Vec<u16> = object_name("SingleInstanceMutex").encode_utf16().collect();
    let wait_handoff = std::env::args().any(|a| a == "--wait-handoff");
    let max_attempts = if wait_handoff { 150 } else { 1 };

    match acquire_named_mutex_with_retry(&name, max_attempts, std::time::Duration::from_millis(100))
    {
        AcquireNamedMutex::Owned(handle) => {
            let prev = SINGLE_INSTANCE_MUTEX.swap(handle as isize, Ordering::SeqCst);
            if prev != 0 {
                unsafe {
                    CloseHandle(prev as *mut c_void);
                }
            }
            true
        }
        AcquireNamedMutex::FailOpen => true,
        AcquireNamedMutex::AlreadyRunning => {
            signal_existing_instance_wake();
            false
        }
    }
}

fn signal_named_wake_event(name: &[u16]) {
    const EVENT_MODIFY_STATE: u32 = 0x0002;
    const ASFW_ANY: u32 = 0xFFFF_FFFF;
    unsafe {
        AllowSetForegroundWindow(ASFW_ANY);
        for attempt in 0..10 {
            let ev = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
            if !ev.is_null() {
                SetEvent(ev);
                CloseHandle(ev);
                return;
            }
            if GetLastError() != ERROR_FILE_NOT_FOUND || attempt == 9 {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// Signal the already-running instance to open and foreground its main window.
pub fn signal_existing_instance_wake() {
    let name: Vec<u16> = object_name("WakeEvent").encode_utf16().collect();
    signal_named_wake_event(&name);
}

fn spawn_named_wake_event_listener<F>(name: &[u16], on_wake: F)
where
    F: Fn() + Send + 'static,
{
    const SDDL_REVISION_1: u32 = 1;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WAIT_OBJECT_0: u32 = 0;

    stop_wake_event_listener();
    WAKE_EVENT_STOPPING.store(false, Ordering::SeqCst);

    // Allow Everyone (WD) access + Low Mandatory Label (LW) so an unelevated click can wake an elevated instance
    let sddl: Vec<u16> = "D:(A;;GA;;;WD)S:(ML;;NW;;;LW)\0".encode_utf16().collect();

    let ev_raw = unsafe {
        let mut sd: *mut c_void = std::ptr::null_mut();
        let ok = ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        );
        let handle = if ok != 0 && !sd.is_null() {
            let mut sa = SecurityAttributes {
                n_length: std::mem::size_of::<SecurityAttributes>() as u32,
                lp_security_descriptor: sd,
                b_inherit_handle: 0,
            };
            let h = CreateEventW(&mut sa, 0, 0, name.as_ptr());
            LocalFree(sd);
            h
        } else {
            CreateEventW(std::ptr::null_mut(), 0, 0, name.as_ptr())
        };
        handle as isize
    };

    if ev_raw == 0 {
        return;
    }
    *WAKE_EVENT_HANDLE.lock() = Some(ev_raw);

    match std::thread::Builder::new()
        .name("wake-event-listener".into())
        .spawn(move || {
            let h = ev_raw as *mut c_void;
            loop {
                if WAKE_EVENT_STOPPING.load(Ordering::SeqCst) {
                    break;
                }
                let res = unsafe { WaitForSingleObject(h, INFINITE) };
                if res != WAIT_OBJECT_0 || WAKE_EVENT_STOPPING.load(Ordering::SeqCst) {
                    break;
                }
                on_wake();
            }
            // Listener thread exclusively closes its own handle after exiting WaitForSingleObject.
            let mut guard = WAKE_EVENT_HANDLE.lock();
            if *guard == Some(ev_raw) {
                *guard = None;
            }
            unsafe {
                CloseHandle(h);
            }
        }) {
        Ok(thread) => {
            *WAKE_LISTENER_THREAD.lock() = Some(thread);
        }
        Err(_) => {
            let mut guard = WAKE_EVENT_HANDLE.lock();
            if *guard == Some(ev_raw) {
                *guard = None;
            }
            unsafe {
                CloseHandle(ev_raw as *mut c_void);
            }
        }
    }
}

/// Spawn a 0% CPU background listener waiting on a cross-integrity named event so clicking
/// the desktop shortcut or exe immediately wakes and foregrounds this instance.
pub fn spawn_wake_event_listener<F>(on_wake: F)
where
    F: Fn() + Send + 'static,
{
    let name: Vec<u16> = object_name("WakeEvent").encode_utf16().collect();
    spawn_named_wake_event_listener(&name, on_wake);
}

/// Cleanly stop the wake event listener thread; the listener closes its own Win32 handle
/// after returning from `WaitForSingleObject` so we never close a handle being waited on.
pub fn stop_wake_event_listener() {
    WAKE_EVENT_STOPPING.store(true, Ordering::SeqCst);
    {
        let guard = WAKE_EVENT_HANDLE.lock();
        if let Some(ev) = *guard {
            unsafe {
                SetEvent(ev as *mut c_void);
            }
        }
    }
    if let Some(thread) = WAKE_LISTENER_THREAD.lock().take() {
        let _ = thread.join();
    }
}

/// Reliably bring a Windows HWND above all normal windows and give it foreground focus,
/// working around Windows foreground-lock restrictions when invoked from tray or background wake.
pub fn bring_hwnd_to_foreground(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;
    const HWND_TOPMOST: isize = -1;
    const HWND_NOTOPMOST: isize = -2;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_SHOWWINDOW: u32 = 0x0040;
    const ASFW_ANY: u32 = 0xFFFF_FFFF;

    let hwnd = hwnd_raw as *mut c_void;
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }

        let fg = GetForegroundWindow();
        let fg_tid = if !fg.is_null() {
            GetWindowThreadProcessId(fg, std::ptr::null_mut())
        } else {
            0
        };
        let cur_tid = GetCurrentThreadId();
        let attached =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(fg_tid, cur_tid, 1) != 0;

        AllowSetForegroundWindow(ASFW_ANY);
        // Brief TOPMOST -> NOTOPMOST reliably promotes Z-order even when Windows denies SetForegroundWindow
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        SetWindowPos(
            hwnd,
            HWND_NOTOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
        SetActiveWindow(hwnd);

        if attached {
            AttachThreadInput(fg_tid, cur_tid, 0);
        }
    }
}

/// Release the single-instance mutex (separated from `stop_wake_event_listener()` so UAC
/// cancellation never destroys wake listening, and process exit releases the mutex only after
/// `engine.shutdown()` and wake listener teardown finish).
pub fn release_single_instance_mutex() {
    let raw = SINGLE_INSTANCE_MUTEX.swap(0, Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            CloseHandle(raw as *mut c_void);
        }
    }
}

/// Relaunch current executable with UAC elevation so Global\HWiNFO_SENS_SM2 / PawnIO can be read.
pub fn relaunch_as_admin() -> Result<(), String> {
    if RELAUNCHING_ADMIN
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("管理员重启请求正在进行中，请完成当前 UAC 提示".to_string());
    }
    struct RelaunchGuard;
    impl Drop for RelaunchGuard {
        fn drop(&mut self) {
            RELAUNCHING_ADMIN.store(false, Ordering::SeqCst);
        }
    }
    let _guard = RelaunchGuard;

    let exe = std::env::current_exe().map_err(|e| format!("Failed to get exe path: {e}"))?;
    let exe_w: Vec<u16> = exe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let verb_w: Vec<u16> = "runas\0".encode_utf16().collect();
    let args_w: Vec<u16> = "--wait-handoff\0".encode_utf16().collect();
    let ret = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb_w.as_ptr(),
            exe_w.as_ptr(),
            args_w.as_ptr(),
            std::ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    if ret <= 32 {
        return Err("用户取消了管理员授权或启动失败".to_string());
    }
    Ok(())
}

pub struct TelemetryCollector {
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    has_prev: bool,
    nvml: Option<Nvml>,
    pawnio: PawnIoAmdSensor,
    cpu_base_mhz: u32,
    pdh_query: *mut c_void,
    pdh_perf_counter: *mut c_void,
    pdh_gpu_counter: *mut c_void,
    pdh_gpu_buf: Vec<u64>,
}

// SAFETY: `pdh_query`, `pdh_perf_counter`, and `pdh_gpu_counter` are opaque Win32 PDH handles
// exclusively owned by this `TelemetryCollector`, accessed only through `&mut self`, and closed
// in `Drop` without cross-thread aliasing.
unsafe impl Send for TelemetryCollector {}

impl Drop for TelemetryCollector {
    fn drop(&mut self) {
        if !self.pdh_query.is_null() {
            unsafe {
                PdhCloseQuery(self.pdh_query);
            }
            self.pdh_query = std::ptr::null_mut();
        }
    }
}

fn query_cpu_base_mhz() -> u32 {
    let n_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(16)
        .clamp(1, 256);
    let mut infos = vec![ProcessorPowerInformation::default(); n_cpus];
    let byte_len = (infos.len() * std::mem::size_of::<ProcessorPowerInformation>()) as u32;
    let status = unsafe {
        CallNtPowerInformation(
            11, // ProcessorInformation
            std::ptr::null(),
            0,
            infos.as_mut_ptr() as *mut c_void,
            byte_len,
        )
    };
    if status == 0 && !infos.is_empty() && infos[0].max_mhz > 500 {
        infos[0].max_mhz
    } else {
        0
    }
}

fn sample_ram_usage() -> u32 {
    let mut ms = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    if unsafe { GlobalMemoryStatusEx(&mut ms) } != 0 {
        ms.dw_memory_load.min(100)
    } else {
        0
    }
}

impl Default for TelemetryCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetryCollector {
    pub fn new() -> Self {
        let mut pdh_query: *mut c_void = std::ptr::null_mut();
        let mut pdh_perf_counter: *mut c_void = std::ptr::null_mut();
        let mut pdh_gpu_counter: *mut c_void = std::ptr::null_mut();
        let cpu_counter_path: Vec<u16> =
            "\\Processor Information(_Total)\\% Processor Performance\0"
                .encode_utf16()
                .collect();
        let gpu_counter_path: Vec<u16> = "\\GPU Engine(*)\\Utilization Percentage\0"
            .encode_utf16()
            .collect();
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut pdh_query) == 0 && !pdh_query.is_null() {
                if PdhAddEnglishCounterW(
                    pdh_query,
                    cpu_counter_path.as_ptr(),
                    0,
                    &mut pdh_perf_counter,
                ) != 0
                {
                    pdh_perf_counter = std::ptr::null_mut();
                }
                if PdhAddEnglishCounterW(
                    pdh_query,
                    gpu_counter_path.as_ptr(),
                    0,
                    &mut pdh_gpu_counter,
                ) != 0
                {
                    pdh_gpu_counter = std::ptr::null_mut();
                }
                if !pdh_perf_counter.is_null() || !pdh_gpu_counter.is_null() {
                    let _ = PdhCollectQueryData(pdh_query);
                } else {
                    PdhCloseQuery(pdh_query);
                    pdh_query = std::ptr::null_mut();
                }
            }
        }

        let mut c = Self {
            prev_idle: 0,
            prev_kernel: 0,
            prev_user: 0,
            has_prev: false,
            nvml: Nvml::init().ok(),
            pawnio: PawnIoAmdSensor::new(),
            cpu_base_mhz: query_cpu_base_mhz(),
            pdh_query,
            pdh_perf_counter,
            pdh_gpu_counter,
            pdh_gpu_buf: Vec::new(),
        };
        let _ = c.sample_cpu_usage();
        let _ = c.pawnio.read_cpu_power_w();
        c
    }

    fn collect_pdh(&mut self) -> (Option<f32>, Option<u32>) {
        if self.pdh_query.is_null() {
            return (self.fallback_cpu_freq(), None);
        }
        let collected = unsafe { PdhCollectQueryData(self.pdh_query) == 0 };
        if !collected {
            return (self.fallback_cpu_freq(), None);
        }

        // 1. CPU frequency via % Processor Performance * nominal base MHz
        const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
        let mut cpu_freq = self.fallback_cpu_freq();
        if self.cpu_base_mhz > 0 && !self.pdh_perf_counter.is_null() {
            let mut val = PdhFmtCounterValueDouble {
                c_status: 0,
                _pad: 0,
                double_value: 0.0,
            };
            let ok = unsafe {
                PdhGetFormattedCounterValue(
                    self.pdh_perf_counter,
                    PDH_FMT_DOUBLE,
                    std::ptr::null_mut(),
                    &mut val,
                ) == 0
            };
            if ok
                && (val.c_status == 0 || val.c_status == 1)
                && val.double_value > 10.0
                && val.double_value < 600.0
            {
                let ghz = (self.cpu_base_mhz as f64 * (val.double_value / 100.0)) / 1000.0;
                cpu_freq = Some(((ghz * 100.0).round() / 100.0) as f32);
            }
        }

        // 2. GPU utilization matching Windows Task Manager exact formula:
        //    Sum utilization per (adapter LUID, engine type), then take max across engines.
        let mut gpu_pct: Option<u32> = None;
        if !self.pdh_gpu_counter.is_null() {
            const PDH_MORE_DATA: u32 = 0x8000_07D2;
            let mut buf_size = 0u32;
            let mut item_count = 0u32;
            let st1 = unsafe {
                PdhGetFormattedCounterArrayW(
                    self.pdh_gpu_counter,
                    PDH_FMT_DOUBLE,
                    &mut buf_size,
                    &mut item_count,
                    std::ptr::null_mut(),
                )
            };
            if (st1 == PDH_MORE_DATA || st1 == 0) && buf_size > 0 && buf_size < 4 * 1024 * 1024 {
                let needed_words = (buf_size as usize).div_ceil(std::mem::size_of::<u64>());
                if self.pdh_gpu_buf.len() < needed_words {
                    self.pdh_gpu_buf.resize(needed_words, 0);
                }
                let buf_byte_len = self.pdh_gpu_buf.len() * std::mem::size_of::<u64>();
                let mut actual_size = buf_byte_len as u32;
                let mut actual_count = 0u32;
                let st2 = unsafe {
                    PdhGetFormattedCounterArrayW(
                        self.pdh_gpu_counter,
                        PDH_FMT_DOUBLE,
                        &mut actual_size,
                        &mut actual_count,
                        self.pdh_gpu_buf.as_mut_ptr() as *mut PdhFmtCountervalueItemW,
                    )
                };
                let item_bytes = (actual_count as usize)
                    .checked_mul(std::mem::size_of::<PdhFmtCountervalueItemW>());
                if st2 == 0
                    && actual_count > 0
                    && item_bytes.is_some_and(|bytes| bytes <= buf_byte_len)
                {
                    // SAFETY: `self.pdh_gpu_buf` is `Vec<u64>`, which satisfies the 8-byte alignment
                    // of `PdhFmtCountervalueItemW`, and we verified `actual_count * size_of` fits.
                    let items = unsafe {
                        std::slice::from_raw_parts(
                            self.pdh_gpu_buf.as_ptr() as *const PdhFmtCountervalueItemW,
                            actual_count as usize,
                        )
                    };
                    let mut by_engine: HashMap<String, f64> = HashMap::new();
                    let mut saw_valid_engine = false;
                    for item in items {
                        if (item.fmt_value.c_status != 0 && item.fmt_value.c_status != 1)
                            || item.sz_name.is_null()
                        {
                            continue;
                        }
                        let v = item.fmt_value.double_value;
                        if !v.is_finite() || v < 0.0 {
                            continue;
                        }
                        let name = wide_ptr_to_string(item.sz_name);
                        if let Some(eng_pos) = name.find("engtype_") {
                            saw_valid_engine = true;
                            if v == 0.0 {
                                continue;
                            }
                            let eng = &name[eng_pos + 8..];
                            let luid = name
                                .find("luid_")
                                .and_then(|p| {
                                    name[p + 5..]
                                        .find("_phys_")
                                        .map(|q| &name[p + 5..p + 5 + q])
                                })
                                .unwrap_or("0");
                            let key = format!("{luid}|{eng}");
                            *by_engine.entry(key).or_insert(0.0) += v;
                        }
                    }
                    if saw_valid_engine {
                        let max_val = by_engine.values().copied().fold(0.0_f64, f64::max);
                        gpu_pct = Some(max_val.round().clamp(0.0, 100.0) as u32);
                    }
                }
            }
        }

        (cpu_freq, gpu_pct)
    }

    fn fallback_cpu_freq(&self) -> Option<f32> {
        if self.cpu_base_mhz == 0 {
            None
        } else {
            Some(((self.cpu_base_mhz as f64 / 1000.0 * 100.0).round() / 100.0) as f32)
        }
    }

    fn sample_cpu_usage(&mut self) -> u32 {
        let mut idle = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        if ok == 0 {
            return 0;
        }
        let i = idle.to_u64();
        let k = kernel.to_u64();
        let u = user.to_u64();

        if !self.has_prev {
            self.prev_idle = i;
            self.prev_kernel = k;
            self.prev_user = u;
            self.has_prev = true;
            return 0;
        }

        let di = i.saturating_sub(self.prev_idle);
        let dk = k.saturating_sub(self.prev_kernel);
        let du = u.saturating_sub(self.prev_user);
        self.prev_idle = i;
        self.prev_kernel = k;
        self.prev_user = u;

        let total = dk + du;
        if total == 0 {
            return 0;
        }
        let busy = total.saturating_sub(di);
        ((busy as f64 / total as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u32
    }

    pub fn sample(&mut self) -> TelemetrySnapshot {
        let cpu_usage = self.sample_cpu_usage();

        // Priority 1: Direct hardware SMN read via signed PawnIO driver (works standalone, zero external apps)
        let (cpu_temp, cpu_temp_note, cpu_temp_action) = if let Some(t) =
            self.pawnio.read_cpu_temp()
        {
            (Some(t), None, None)
        } else if let (Some(t), _) = read_hwinfo_cpu_temp() {
            // Priority 2: Fallback to HWiNFO64 shared memory if running
            (Some(t), None, None)
        } else {
            match self.pawnio.status() {
                PawnIoStatus::NotInstalled => (
                    None,
                    Some("需安装内置 PawnIO 签名驱动以直读 CPU 温度".to_string()),
                    Some("install_pawnio".to_string()),
                ),
                PawnIoStatus::NeedAdmin => {
                    if is_elevated() {
                        (
                            None,
                            Some("已以管理员运行，但访问 PawnIO 驱动仍被系统拦截".to_string()),
                            None,
                        )
                    } else {
                        (
                            None,
                            Some("需管理员权限访问 PawnIO 温度传感器".to_string()),
                            Some("relaunch_admin".to_string()),
                        )
                    }
                }
                PawnIoStatus::Unsupported => (
                    None,
                    Some("内置 PawnIO 仅支持 AMD Ryzen，可开启 HWiNFO64 共享内存".to_string()),
                    None,
                ),
                PawnIoStatus::LoadFailed => (
                    None,
                    Some("PawnIO 传感器模块加载失败，请检查安全策略或改用 HWiNFO64".to_string()),
                    None,
                ),
                PawnIoStatus::Ready => (None, Some("未能解析 CPU 温度传感器".to_string()), None),
            }
        };

        let cpu_power_w = self.pawnio.read_cpu_power_w();
        let (cpu_freq_ghz, pdh_gpu_usage) = self.collect_pdh();
        let ram_usage = sample_ram_usage();

        let (gpu_temp, nvml_gpu_usage, gpu_power_w, gpu_freq_mhz) =
            if let Some(ref nvml) = self.nvml {
                if let Ok(dev) = nvml.device_by_index(0) {
                    let t = dev.temperature(TemperatureSensor::Gpu).ok();
                    let u = dev.utilization_rates().ok().map(|r| r.gpu);
                    let pw = dev
                        .power_usage()
                        .ok()
                        .map(|mw| ((mw as f64) / 1000.0).round() as u32);
                    let clk = dev.clock_info(Clock::Graphics).ok();
                    (t, u, pw, clk)
                } else {
                    (None, None, None, None)
                }
            } else {
                (None, None, None, None)
            };
        // Prefer Windows PDH GPU Engine utilization (matches Task Manager & avoids NVML low-clock inflation)
        let gpu_usage = pdh_gpu_usage.or(nvml_gpu_usage);

        let now = Local::now();
        let clock = now.format("%H:%M").to_string();
        let clock_sec = now.format("%H:%M:%S").to_string();
        let hour = now.hour();
        let minute = now.minute();
        let second = now.second();
        let date_str = now.format("%m/%d %a").to_string().to_uppercase();

        TelemetrySnapshot {
            cpu_usage,
            cpu_temp,
            cpu_power_w,
            cpu_freq_ghz,
            cpu_temp_note,
            cpu_temp_action,
            gpu_temp,
            gpu_usage,
            gpu_power_w,
            gpu_freq_mhz,
            ram_usage,
            clock,
            clock_sec,
            hour,
            minute,
            second,
            date_str,
        }
    }
}

fn parse_hwinfo_header(hdr: &[u8]) -> Option<(usize, usize, usize, usize)> {
    if hdr.len() < 44 {
        return None;
    }
    let magic = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    if magic != 0x53695748 {
        return None;
    }
    // HWiNFO_SENSORS_SHARED_MEM2 (#pragma pack(1)):
    // 0..4 dwSignature, 4..8 dwVersion, 8..12 dwRevision, 12..20 __time64_t poll_time,
    // 20..24 dwOffsetOfSensorSection, 24..28 dwSizeOfSensorElement, 28..32 dwNumSensorElements,
    // 32..36 dwOffsetOfReadingSection, 36..40 dwSizeOfReadingElement, 40..44 dwNumReadingElements.
    let reading_offset = u32::from_le_bytes([hdr[32], hdr[33], hdr[34], hdr[35]]) as usize;
    let reading_size = u32::from_le_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]) as usize;
    let reading_count = u32::from_le_bytes([hdr[40], hdr[41], hdr[42], hdr[43]]) as usize;

    if !(44..=16 * 1024 * 1024).contains(&reading_offset)
        || reading_count == 0
        || reading_count > 4096
        || !(300..=4096).contains(&reading_size)
    {
        return None;
    }
    let readings_bytes = reading_size.checked_mul(reading_count)?;
    let total_size = reading_offset.checked_add(readings_bytes)?;
    if total_size > 32 * 1024 * 1024 {
        return None;
    }
    Some((reading_offset, reading_size, reading_count, total_size))
}

fn parse_hwinfo_cpu_temp(
    data: &[u8],
    reading_offset: usize,
    reading_size: usize,
    reading_count: usize,
) -> Option<u32> {
    for idx in 0..reading_count {
        let base = reading_offset.checked_add(idx.checked_mul(reading_size)?)?;
        let end = base.checked_add(reading_size)?;
        if end > data.len() {
            break;
        }
        let entry = &data[base..end];
        let t_reading = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
        if t_reading != 1 {
            continue;
        }

        let label_orig = cstr_lossy(&entry[12..140]).trim().to_ascii_lowercase();
        let label_user = cstr_lossy(&entry[140..268]).trim().to_ascii_lowercase();
        let matches_cpu_label = |label: &str| {
            label.contains("tctl/tdie")
                || label.contains("cpu package")
                || label.contains("cpu (tctl")
                || label == "cpu"
        };

        if (matches_cpu_label(&label_orig) || matches_cpu_label(&label_user)) && entry.len() >= 292
        {
            let val = f64::from_le_bytes(entry[284..292].try_into().unwrap_or([0; 8]));
            if val > 10.0 && val < 120.0 {
                return Some(val.round() as u32);
            }
        }
    }
    None
}

unsafe fn copy_shared_memory_snapshot(ptr: *const u8, len: usize) -> Vec<u8> {
    let mut snapshot = Vec::with_capacity(len);
    for i in 0..len {
        snapshot.push(unsafe { std::ptr::read_volatile(ptr.add(i)) });
    }
    snapshot
}

/// Read CPU temperature from HWiNFO Shared Memory (Global\HWiNFO_SENS_SM2) if available.
fn read_hwinfo_cpu_temp() -> (Option<u32>, Option<String>) {
    const FILE_MAP_READ: u32 = 0x0004;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_ABANDONED: u32 = 0x0000_0080;

    let name: Vec<u16> = "Global\\HWiNFO_SENS_SM2\0".encode_utf16().collect();
    let mutex_name: Vec<u16> = "Global\\HWiNFO_SM2_MUTEX\0".encode_utf16().collect();

    unsafe {
        let handle = OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr());
        if handle.is_null() {
            return (
                None,
                Some("开启 HWiNFO 共享内存并授权管理员即可显示".to_string()),
            );
        }

        let mutex = OpenMutexW(SYNCHRONIZE, 0, mutex_name.as_ptr());
        let mutex_locked = if !mutex.is_null() {
            let wait = WaitForSingleObject(mutex, 50);
            wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED
        } else {
            false
        };

        let result = (|| {
            let hdr_ptr = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 44);
            if hdr_ptr.is_null() {
                return (None, Some("无法映射 HWiNFO 共享内存".to_string()));
            }
            let hdr = copy_shared_memory_snapshot(hdr_ptr, 44);
            UnmapViewOfFile(hdr_ptr);

            let Some((reading_offset, reading_size, reading_count, total_size)) =
                parse_hwinfo_header(&hdr)
            else {
                return (None, Some("HWiNFO 共享内存格式不匹配".to_string()));
            };

            let full_ptr = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, total_size);
            if full_ptr.is_null() {
                return (None, None);
            }
            let snapshot = copy_shared_memory_snapshot(full_ptr, total_size);
            UnmapViewOfFile(full_ptr);

            (
                parse_hwinfo_cpu_temp(&snapshot, reading_offset, reading_size, reading_count),
                None,
            )
        })();

        if mutex_locked {
            ReleaseMutex(mutex);
        }
        if !mutex.is_null() {
            CloseHandle(mutex);
        }
        CloseHandle(handle);
        result
    }
}

fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    unsafe {
        while len < 512 && *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

fn cstr_lossy(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    #[test]
    fn create_mutex_classifies_access_denied_as_already_exists() {
        assert_eq!(
            classify_create_mutex_result(false, 0),
            MutexCreateOutcome::Acquired
        );
        assert_eq!(
            classify_create_mutex_result(false, ERROR_ALREADY_EXISTS),
            MutexCreateOutcome::AlreadyExists
        );
        assert_eq!(
            classify_create_mutex_result(true, ERROR_ACCESS_DENIED),
            MutexCreateOutcome::AlreadyExists
        );
        assert_eq!(
            classify_create_mutex_result(true, 2),
            MutexCreateOutcome::UnexpectedFailure
        );
    }

    #[test]
    fn named_mutex_handoff_retries_until_released_and_blocks_without_retry() {
        let name: Vec<u16> = format!("Local\\VKCoolGPUITestHandoffMutex_{}\0", std::process::id())
            .encode_utf16()
            .collect();

        let h1 = match acquire_named_mutex_with_retry(&name, 1, Duration::from_millis(10)) {
            AcquireNamedMutex::Owned(h) => h as isize,
            _ => panic!("expected first mutex acquisition to succeed"),
        };

        assert!(matches!(
            acquire_named_mutex_with_retry(&name, 1, Duration::from_millis(10)),
            AcquireNamedMutex::AlreadyRunning
        ));

        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            unsafe {
                CloseHandle(h1 as *mut c_void);
            }
        });

        let h2 = match acquire_named_mutex_with_retry(&name, 25, Duration::from_millis(20)) {
            AcquireNamedMutex::Owned(h) => h,
            _ => panic!("expected handoff retry to acquire mutex after release"),
        };
        let _ = releaser.join();
        unsafe {
            CloseHandle(h2);
        }
    }

    #[test]
    fn named_mutex_access_denied_is_treated_as_already_running() {
        const SDDL_REVISION_1: u32 = 1;
        let name: Vec<u16> = format!("Local\\VKCoolGPUITestDeniedMutex_{}\0", std::process::id())
            .encode_utf16()
            .collect();
        // Deny Everyone access so a subsequent CreateMutexW on the existing object fails with ERROR_ACCESS_DENIED.
        let sddl: Vec<u16> = "D:(D;;GA;;;WD)\0".encode_utf16().collect();
        let restricted = unsafe {
            let mut sd: *mut c_void = std::ptr::null_mut();
            let ok = ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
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
                name.as_ptr(),
            );
            LocalFree(sd);
            h
        };
        assert!(
            !restricted.is_null(),
            "failed to create restricted test mutex"
        );

        let outcome = acquire_named_mutex_with_retry(&name, 1, Duration::from_millis(10));
        unsafe {
            CloseHandle(restricted);
        }
        assert!(
            matches!(outcome, AcquireNamedMutex::AlreadyRunning),
            "ERROR_ACCESS_DENIED mutex must be detected as AlreadyRunning"
        );
    }

    #[test]
    fn wake_event_listener_signals_survives_mutex_release_and_stops_cleanly() {
        let name: Vec<u16> = format!("Local\\VKCoolGPUITestWakeEvent_{}\0", std::process::id())
            .encode_utf16()
            .collect();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = wakes.clone();
        spawn_named_wake_event_listener(&name, move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        });

        let wait_for = |target: usize| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while wakes.load(Ordering::SeqCst) < target && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(wakes.load(Ordering::SeqCst), target);
        };

        signal_named_wake_event(&name);
        wait_for(1);

        // Releasing the single-instance mutex must NOT stop the wake listener.
        release_single_instance_mutex();
        signal_named_wake_event(&name);
        wait_for(2);

        // Stopping the wake listener must join the thread and close the handle cleanly.
        stop_wake_event_listener();
        assert!(WAKE_EVENT_HANDLE.lock().is_none());
        assert!(WAKE_LISTENER_THREAD.lock().is_none());
        // Calling stop a second time is a safe no-op.
        stop_wake_event_listener();

        // Signaling after teardown must not trigger callbacks.
        signal_named_wake_event(&name);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn hwinfo_sm2_header_parses_8byte_poll_time_offsets_and_exact_cpu_label() {
        let reading_offset = 1024usize;
        let reading_size = 316usize;
        let reading_count = 2usize;
        let total = reading_offset + reading_size * reading_count;
        let mut buf = vec![0u8; total];

        // Signature "HWiS" (0x53695748), version 1, revision 1, 8-byte poll_time at 12..20
        buf[0..4].copy_from_slice(&0x53695748u32.to_le_bytes());
        buf[4..8].copy_from_slice(&1u32.to_le_bytes());
        buf[8..12].copy_from_slice(&1u32.to_le_bytes());
        buf[12..20].copy_from_slice(&1_796_635_800i64.to_le_bytes());
        // Sensor section metadata at 20..32
        buf[20..24].copy_from_slice(&44u32.to_le_bytes());
        buf[24..28].copy_from_slice(&264u32.to_le_bytes());
        buf[28..32].copy_from_slice(&3u32.to_le_bytes());
        // Reading section metadata at 32..44
        buf[32..36].copy_from_slice(&(reading_offset as u32).to_le_bytes());
        buf[36..40].copy_from_slice(&(reading_size as u32).to_le_bytes());
        buf[40..44].copy_from_slice(&(reading_count as u32).to_le_bytes());

        let parsed = parse_hwinfo_header(&buf[..44]).expect("valid HWiNFO SM2 header");
        assert_eq!(parsed, (reading_offset, reading_size, reading_count, total));

        // Reading 0: non-temp reading (type 2 = voltage)
        buf[reading_offset..reading_offset + 4].copy_from_slice(&2u32.to_le_bytes());
        // Reading 1: temp reading (type 1) with exact "CPU" label
        let e1 = reading_offset + reading_size;
        buf[e1..e1 + 4].copy_from_slice(&1u32.to_le_bytes());
        buf[e1 + 12..e1 + 15].copy_from_slice(b"CPU");
        buf[e1 + 140..e1 + 143].copy_from_slice(b"CPU");
        buf[e1 + 284..e1 + 292].copy_from_slice(&63.6f64.to_le_bytes());

        assert_eq!(
            parse_hwinfo_cpu_temp(&buf, reading_offset, reading_size, reading_count),
            Some(64)
        );

        // Overflowing reading_size must be rejected safely.
        buf[36..40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_hwinfo_header(&buf[..44]).is_none());
    }
}
