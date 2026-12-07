use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const AMD_FAMILY17_BIN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/AMDFamily17.bin"
));
const PAWNIO_SETUP_EXE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/PawnIO_setup.exe"
));

const DEVICE_TYPE: u32 = 41394u32 << 16;
const IOCTL_PIO_LOAD_BINARY: u32 = DEVICE_TYPE | (0x821u32 << 2);
const IOCTL_PIO_EXECUTE_FN: u32 = DEVICE_TYPE | (0x841u32 << 2);
const FN_NAME_LENGTH: usize = 32;

const F17H_M01H_THM_TCON_CUR_TMP: u32 = 0x0005_9800;
const F17H_TEMP_RANGE_SEL_MASK: u32 = 0x0008_0000;
const MSR_AMD_RAPL_PWR_UNIT: u32 = 0xC001_0299;
const MSR_AMD_PKG_ENERGY_STAT: u32 = 0xC001_029B;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const OPEN_EXISTING: u32 = 3;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;

const ERROR_ACCESS_DENIED: u32 = 5;
const SEE_MASK_NOCLOSEPROCESS: u32 = 0x0000_0040;
const SEE_MASK_NOASYNC: u32 = 0x0000_0100;
const WAIT_OBJECT_0: u32 = 0;

static INSTALLING_PAWNIO: AtomicBool = AtomicBool::new(false);
static INSTALL_NONCE: AtomicU64 = AtomicU64::new(1);

#[repr(C)]
struct ShellExecuteInfoW {
    cb_size: u32,
    f_mask: u32,
    hwnd: *mut c_void,
    lp_verb: *const u16,
    lp_file: *const u16,
    lp_parameters: *const u16,
    lp_directory: *const u16,
    n_show: i32,
    h_inst_app: *mut c_void,
    lp_id_list: *mut c_void,
    lp_class: *const u16,
    hkey_class: *mut c_void,
    dw_hot_key: u32,
    h_icon_or_monitor: *mut c_void,
    h_process: *mut c_void,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(
        lp_file_name: *const u16,
        dw_desired_access: u32,
        dw_share_mode: u32,
        lp_security_attributes: *mut c_void,
        dw_creation_disposition: u32,
        dw_flags_and_attributes: u32,
        h_template_file: *mut c_void,
    ) -> *mut c_void;

    fn DeviceIoControl(
        h_device: *mut c_void,
        dw_io_control_code: u32,
        lp_in_buffer: *const u8,
        n_in_buffer_size: u32,
        lp_out_buffer: *mut u8,
        n_out_buffer_size: u32,
        lp_bytes_returned: *mut u32,
        lp_overlapped: *mut c_void,
    ) -> i32;

    fn CloseHandle(h_object: *mut c_void) -> i32;
    fn GetLastError() -> u32;
    fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
    fn GetExitCodeProcess(h_process: *mut c_void, lp_exit_code: *mut u32) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteExW(p_exec_info: *mut ShellExecuteInfoW) -> i32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PawnIoStatus {
    Ready,
    NotInstalled,
    NeedAdmin,
    Unsupported,
    LoadFailed,
}

fn is_amd_family_17h_or_newer() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        #[cfg(target_arch = "x86")]
        use std::arch::x86::__cpuid;
        #[cfg(target_arch = "x86_64")]
        use std::arch::x86_64::__cpuid;

        let leaf0 = __cpuid(0);
        let mut vendor = [0u8; 12];
        vendor[0..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
        vendor[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
        vendor[8..12].copy_from_slice(&leaf0.ecx.to_le_bytes());
        if &vendor != b"AuthenticAMD" || leaf0.eax < 1 {
            return false;
        }
        let leaf1 = __cpuid(1);
        let base_family = (leaf1.eax >> 8) & 0x0F;
        let ext_family = (leaf1.eax >> 20) & 0xFF;
        let family = if base_family == 0x0F {
            base_family + ext_family
        } else {
            base_family
        };
        family >= 0x17
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

pub struct PawnIoAmdSensor {
    handle: *mut c_void,
    status: PawnIoStatus,
    last_retry: Instant,
    energy_unit_joules: Option<f64>,
    prev_pkg_energy: Option<(u32, Instant)>,
    last_pkg_watts: Option<u32>,
}

// SAFETY: `handle` is a Win32 kernel device HANDLE owned exclusively by this `PawnIoAmdSensor`,
// never aliased across threads, only used via `&mut self`, and closed in `Drop`.
unsafe impl Send for PawnIoAmdSensor {}

impl Default for PawnIoAmdSensor {
    fn default() -> Self {
        Self::new()
    }
}

impl PawnIoAmdSensor {
    pub fn new() -> Self {
        let supported = is_amd_family_17h_or_newer();
        let mut s = Self {
            handle: INVALID_HANDLE_VALUE,
            status: if supported {
                PawnIoStatus::NotInstalled
            } else {
                PawnIoStatus::Unsupported
            },
            last_retry: Instant::now(),
            energy_unit_joules: None,
            prev_pkg_energy: None,
            last_pkg_watts: None,
        };
        if supported {
            s.try_init();
        }
        s
    }

    pub fn status(&self) -> PawnIoStatus {
        self.status
    }

    fn close(&mut self) {
        if self.handle != INVALID_HANDLE_VALUE && !self.handle.is_null() {
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = INVALID_HANDLE_VALUE;
        }
        self.prev_pkg_energy = None;
    }

    fn try_init(&mut self) {
        self.close();
        self.last_retry = Instant::now();

        if !is_amd_family_17h_or_newer() {
            self.status = PawnIoStatus::Unsupported;
            return;
        }

        let dev_path: Vec<u16> = "\\\\?\\GLOBALROOT\\Device\\PawnIO\0"
            .encode_utf16()
            .collect();
        let handle = unsafe {
            CreateFileW(
                dev_path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null_mut(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };

        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            let err = unsafe { GetLastError() };
            self.status = if err == ERROR_ACCESS_DENIED {
                PawnIoStatus::NeedAdmin
            } else {
                PawnIoStatus::NotInstalled
            };
            return;
        }

        let mut bytes_returned = 0u32;
        let loaded = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_PIO_LOAD_BINARY,
                AMD_FAMILY17_BIN.as_ptr(),
                AMD_FAMILY17_BIN.len() as u32,
                ptr::null_mut(),
                0,
                &mut bytes_returned,
                ptr::null_mut(),
            )
        };

        if loaded == 0 {
            unsafe {
                CloseHandle(handle);
            }
            self.status = PawnIoStatus::LoadFailed;
            return;
        }

        self.handle = handle;
        self.status = PawnIoStatus::Ready;
    }

    fn ensure_ready(&mut self) -> bool {
        if self.status == PawnIoStatus::Ready {
            return true;
        }
        let retry_interval = match self.status {
            PawnIoStatus::Unsupported => return false,
            PawnIoStatus::LoadFailed => Duration::from_secs(30),
            PawnIoStatus::NotInstalled | PawnIoStatus::NeedAdmin => Duration::from_secs(3),
            PawnIoStatus::Ready => unreachable!(),
        };
        if self.last_retry.elapsed() >= retry_interval {
            self.try_init();
        }
        self.status == PawnIoStatus::Ready
    }

    fn read_smn(&mut self, offset: u32) -> Option<u32> {
        if !self.ensure_ready() {
            return None;
        }

        let mut in_buf = [0u8; FN_NAME_LENGTH + 8];
        let fn_name = b"ioctl_read_smn";
        in_buf[..fn_name.len()].copy_from_slice(fn_name);
        in_buf[FN_NAME_LENGTH..FN_NAME_LENGTH + 8].copy_from_slice(&(offset as u64).to_le_bytes());

        let mut out_buf = [0u8; 8];
        let mut bytes_returned = 0u32;

        let ok = unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_PIO_EXECUTE_FN,
                in_buf.as_ptr(),
                in_buf.len() as u32,
                out_buf.as_mut_ptr(),
                out_buf.len() as u32,
                &mut bytes_returned,
                ptr::null_mut(),
            )
        };

        if ok == 0 || bytes_returned < 4 {
            self.close();
            self.status = PawnIoStatus::LoadFailed;
            return None;
        }

        let val = u64::from_le_bytes(out_buf);
        Some((val & 0xFFFF_FFFF) as u32)
    }

    fn read_msr(&mut self, msr: u32) -> Option<u64> {
        if !self.ensure_ready() {
            return None;
        }

        let mut in_buf = [0u8; FN_NAME_LENGTH + 8];
        let fn_name = b"ioctl_read_msr";
        in_buf[..fn_name.len()].copy_from_slice(fn_name);
        in_buf[FN_NAME_LENGTH..FN_NAME_LENGTH + 8].copy_from_slice(&(msr as u64).to_le_bytes());

        let mut out_buf = [0u8; 8];
        let mut bytes_returned = 0u32;

        let ok = unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_PIO_EXECUTE_FN,
                in_buf.as_ptr(),
                in_buf.len() as u32,
                out_buf.as_mut_ptr(),
                out_buf.len() as u32,
                &mut bytes_returned,
                ptr::null_mut(),
            )
        };

        if ok == 0 || bytes_returned < 8 {
            return None;
        }
        Some(u64::from_le_bytes(out_buf))
    }

    /// Read AMD Ryzen (Zen 1 ~ Zen 5 / 9800X3D) package power in Watts via RAPL MSRs (0xC0010299 / 0xC001029B).
    pub fn read_cpu_power_w(&mut self) -> Option<u32> {
        let unit = match self.energy_unit_joules {
            Some(u) => u,
            None => {
                let raw = self.read_msr(MSR_AMD_RAPL_PWR_UNIT)?;
                let esu = ((raw >> 8) & 0x1F) as i32;
                if esu == 0 || esu > 28 {
                    return None;
                }
                let u = 0.5_f64.powi(esu);
                self.energy_unit_joules = Some(u);
                u
            }
        };

        let raw_energy = self.read_msr(MSR_AMD_PKG_ENERGY_STAT)?;
        let cur = (raw_energy & 0xFFFF_FFFF) as u32;
        let now = Instant::now();

        if let Some((prev, prev_t)) = self.prev_pkg_energy {
            let dt = now.duration_since(prev_t).as_secs_f64();
            if dt > 10.0 {
                // Re-baseline after sleep/resume or long pause so counter wraps do not distort watts.
                self.prev_pkg_energy = Some((cur, now));
            } else if dt >= 0.2 {
                let delta = cur.wrapping_sub(prev) as f64;
                let watts = (delta * unit) / dt;
                self.prev_pkg_energy = Some((cur, now));
                if (1.0..500.0).contains(&watts) {
                    self.last_pkg_watts = Some(watts.round() as u32);
                }
            }
        } else {
            self.prev_pkg_energy = Some((cur, now));
        }

        self.last_pkg_watts
    }

    /// Read AMD Ryzen (Zen 1 ~ Zen 5 / 9800X3D) package Tctl/Tdie temperature via SMN 0x00059800.
    pub fn read_cpu_temp(&mut self) -> Option<u32> {
        let reg = self.read_smn(F17H_M01H_THM_TCON_CUR_TMP)?;
        if reg == 0 || reg == u32::MAX {
            return None;
        }
        let raw_ticks = (reg >> 21) & 0x7FF;
        let mut temp_c = (raw_ticks as f64) * 0.125;
        if (reg & F17H_TEMP_RANGE_SEL_MASK) != 0 {
            temp_c -= 49.0;
        }
        if (5.0..125.0).contains(&temp_c) {
            Some(temp_c.round() as u32)
        } else {
            None
        }
    }
}

impl Drop for PawnIoAmdSensor {
    fn drop(&mut self) {
        self.close();
    }
}

struct InstallGuard;
impl Drop for InstallGuard {
    fn drop(&mut self) {
        INSTALLING_PAWNIO.store(false, Ordering::SeqCst);
    }
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn encode_wide_path(path: &std::path::Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn create_private_installer_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join("VK-Cool-GPUI").join("tmp"))
        .unwrap_or_else(|| std::env::temp_dir().join("VK-Cool-GPUI-tmp"));
    std::fs::create_dir_all(&base).map_err(|e| format!("创建临时目录失败: {e}"))?;

    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for _ in 0..8 {
        let seq = INSTALL_NONCE.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("pawnio-{pid}-{nanos}-{seq}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("创建私有安装目录失败: {e}")),
        }
    }
    Err("无法分配唯一的 PawnIO 临时安装目录".to_string())
}

/// Extract embedded official signed PawnIO_setup.exe into a private unique directory,
/// launch it elevated via `ShellExecuteExW`, wait for completion, check its exit code,
/// and remove the temporary directory afterward.
pub fn install_embedded_pawnio() -> Result<(), String> {
    if INSTALLING_PAWNIO
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("PawnIO 安装器已在运行中，请先完成当前安装".to_string());
    }
    let _install_guard = InstallGuard;

    let private_dir = create_private_installer_dir()?;
    let _dir_guard = TempDirGuard(private_dir.clone());
    let installer_path = private_dir.join("PawnIO_setup.exe");

    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&installer_path)
            .map_err(|e| format!("释放 PawnIO 安装器失败: {e}"))?;
        file.write_all(PAWNIO_SETUP_EXE)
            .map_err(|e| format!("写入 PawnIO 安装器失败: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("刷新 PawnIO 安装器失败: {e}"))?;
    }

    let path_w = encode_wide_path(&installer_path);
    let dir_w = encode_wide_path(&private_dir);
    let verb_w: Vec<u16> = "runas\0".encode_utf16().collect();
    let params_w: Vec<u16> = "-install\0".encode_utf16().collect();

    let mut info = ShellExecuteInfoW {
        cb_size: std::mem::size_of::<ShellExecuteInfoW>() as u32,
        f_mask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: ptr::null_mut(),
        lp_verb: verb_w.as_ptr(),
        lp_file: path_w.as_ptr(),
        lp_parameters: params_w.as_ptr(),
        lp_directory: dir_w.as_ptr(),
        n_show: 1, // SW_SHOWNORMAL
        h_inst_app: ptr::null_mut(),
        lp_id_list: ptr::null_mut(),
        lp_class: ptr::null(),
        hkey_class: ptr::null_mut(),
        dw_hot_key: 0,
        h_icon_or_monitor: ptr::null_mut(),
        h_process: ptr::null_mut(),
    };

    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(format!("用户取消了安装授权或启动安装器失败 (Win32 {err})"));
    }

    if !info.h_process.is_null() {
        let wait_res = unsafe { WaitForSingleObject(info.h_process, 600_000) };
        let mut exit_code = 0u32;
        let got_exit = if wait_res == WAIT_OBJECT_0 {
            unsafe { GetExitCodeProcess(info.h_process, &mut exit_code) != 0 }
        } else {
            false
        };
        unsafe {
            CloseHandle(info.h_process);
        }
        if wait_res != WAIT_OBJECT_0 {
            return Err("等待 PawnIO 安装完成超时".to_string());
        }
        if !got_exit {
            return Err("无法读取 PawnIO 安装器退出状态".to_string());
        }
        if exit_code != 0 {
            return Err(format!("PawnIO 安装器返回失败状态码: {exit_code}"));
        }
    }
    Ok(())
}
