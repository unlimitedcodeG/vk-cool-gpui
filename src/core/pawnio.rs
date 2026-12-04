use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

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
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: *mut c_void,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PawnIoStatus {
    Ready,
    NotInstalled,
    NeedAdmin,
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
        let mut s = Self {
            handle: INVALID_HANDLE_VALUE,
            status: PawnIoStatus::NotInstalled,
            last_retry: Instant::now() - Duration::from_secs(10),
            energy_unit_joules: None,
            prev_pkg_energy: None,
            last_pkg_watts: None,
        };
        s.try_init();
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
    }

    fn try_init(&mut self) {
        self.close();
        self.last_retry = Instant::now();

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
            self.status = PawnIoStatus::NotInstalled;
            return;
        }

        self.handle = handle;
        self.status = PawnIoStatus::Ready;
    }

    fn read_smn(&mut self, offset: u32) -> Option<u32> {
        if self.status != PawnIoStatus::Ready {
            if self.last_retry.elapsed() >= Duration::from_secs(3) {
                self.try_init();
            }
            if self.status != PawnIoStatus::Ready {
                return None;
            }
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
            self.status = PawnIoStatus::NotInstalled;
            return None;
        }

        let val = u64::from_le_bytes(out_buf);
        Some((val & 0xFFFF_FFFF) as u32)
    }

    fn read_msr(&mut self, msr: u32) -> Option<u64> {
        if self.status != PawnIoStatus::Ready {
            if self.last_retry.elapsed() >= Duration::from_secs(3) {
                self.try_init();
            }
            if self.status != PawnIoStatus::Ready {
                return None;
            }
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
            if dt >= 0.2 {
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

/// Extract embedded official signed PawnIO_setup.exe to %TEMP% and launch elevated installer.
pub fn install_embedded_pawnio() -> Result<(), String> {
    let temp_dir = std::env::temp_dir();
    let installer_path = temp_dir.join("VKCoolGPUI_PawnIO_setup.exe");
    std::fs::write(&installer_path, PAWNIO_SETUP_EXE)
        .map_err(|e| format!("释放 PawnIO 安装器失败: {e}"))?;

    let path_w: Vec<u16> = installer_path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let verb_w: Vec<u16> = "runas\0".encode_utf16().collect();
    let params_w: Vec<u16> = "-install\0".encode_utf16().collect();

    let ret = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            verb_w.as_ptr(),
            path_w.as_ptr(),
            params_w.as_ptr(),
            ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    if ret <= 32 {
        return Err("用户取消了安装授权或启动安装器失败".to_string());
    }
    Ok(())
}
