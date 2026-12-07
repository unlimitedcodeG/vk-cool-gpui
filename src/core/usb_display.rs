use rusb::{Context, DeviceHandle, Direction, Error as UsbError, TransferType, UsbContext};
use std::collections::BTreeMap;
use std::time::Duration;

pub const VK_VID: u16 = 0x374A;
pub const VK_PID: u16 = 0xA005;
pub const FRAME_WIDTH: u32 = 480;
pub const FRAME_HEIGHT: u32 = 480;
const CHUNK_SIZE: usize = 0x20000; // 128 KB

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct DisplayTarget {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// Default clockwise rotation from upright content to the USB framebuffer.
    pub mount_rotation: u16,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DeviceStatus {
    pub connected: bool,
    pub device_name: String,
    pub resolution: String,
    pub error: Option<String>,
    pub targets: Vec<DisplayTarget>,
}

enum Link {
    A005 {
        handle: DeviceHandle<Context>,
        ep_out: u8,
        ep_in: u8,
        iface: u8,
    },
    Ms(crate::ms9132::Session),
}

#[derive(Debug)]
struct PushError {
    message: String,
    disconnected: bool,
}

impl PushError {
    fn from_usb(prefix: &str, err: UsbError) -> Self {
        Self {
            disconnected: matches!(err, UsbError::NoDevice | UsbError::NotFound),
            message: format!("{prefix}: {err}"),
        }
    }
}

fn write_bulk_chunks<F>(data: &[u8], mut write_fn: F) -> Result<(), UsbError>
where
    F: FnMut(&[u8]) -> Result<usize, UsbError>,
{
    let mut offset = 0;
    while offset < data.len() {
        let end = (offset + CHUNK_SIZE).min(data.len());
        let chunk = &data[offset..end];
        let written = write_fn(chunk)?;
        if written == 0 || written > chunk.len() {
            return Err(UsbError::Io);
        }
        offset += written;

        if (written == chunk.len() || offset == data.len()) && written.is_multiple_of(4096) {
            write_fn(&[])?;
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
pub struct KeepAliveReport {
    pub recovered: Vec<String>,
    pub error: Option<String>,
}

impl KeepAliveReport {
    pub fn into_result(self) -> Result<Vec<String>, String> {
        match self.error {
            None => Ok(self.recovered),
            Some(err) => Err(err),
        }
    }
}

pub struct UsbDisplay {
    link: Option<Link>,
    transfer_errors: BTreeMap<String, (u32, String)>,
    last_error: Option<String>,
}

impl Default for UsbDisplay {
    fn default() -> Self {
        Self::new()
    }
}

impl UsbDisplay {
    pub fn new() -> Self {
        Self {
            link: None,
            transfer_errors: BTreeMap::new(),
            last_error: None,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.link.is_some()
    }

    pub fn targets(&self) -> Vec<DisplayTarget> {
        match &self.link {
            Some(Link::A005 { .. }) => vec![DisplayTarget {
                id: "a005".into(),
                name: "Vk-Copl-08".into(),
                width: FRAME_WIDTH,
                height: FRAME_HEIGHT,
                mount_rotation: 0,
            }],
            Some(Link::Ms(session)) => session.targets(),
            None => Vec::new(),
        }
    }

    pub fn status(&self) -> DeviceStatus {
        let (connected, device_name, resolution) = match &self.link {
            Some(Link::A005 { .. }) => (
                true,
                "Vk-Copl-08".to_string(),
                format!("{}x{}", FRAME_WIDTH, FRAME_HEIGHT),
            ),
            Some(Link::Ms(session)) => {
                let n = session.count();
                let name = if n > 1 {
                    format!("MS9132 x{n}")
                } else {
                    "MS9132".to_string()
                };
                (true, name, session.resolution())
            }
            None => (false, "USB LCD".to_string(), "--".to_string()),
        };
        DeviceStatus {
            connected,
            device_name,
            resolution,
            error: self.last_error.clone(),
            targets: self.targets(),
        }
    }

    /// Open Vk-Copl-08 (VID 0x374A, PID 0xA005), claim Bulk interface, and send v2 init handshake (0x1003).
    pub fn connect(&mut self) -> Result<(), String> {
        self.disconnect();

        let ctx = Context::new().map_err(|e| format!("libusb 初始化失败: {e}"))?;
        let devices = ctx
            .devices()
            .map_err(|e| format!("枚举 USB 设备失败: {e}"))?;

        for dev in devices.iter() {
            let Ok(desc) = dev.device_descriptor() else {
                continue;
            };
            if desc.vendor_id() != VK_VID || desc.product_id() != VK_PID {
                continue;
            }

            let config = dev
                .active_config_descriptor()
                .map_err(|e| format!("读取配置描述符失败: {e}"))?;

            let mut found_iface = None;
            let mut ep_out = 0u8;
            let mut ep_in = 0u8;

            for iface in config.interfaces() {
                for idesc in iface.descriptors() {
                    let mut out_addr = None;
                    let mut in_addr = None;
                    for ep in idesc.endpoint_descriptors() {
                        if ep.transfer_type() == TransferType::Bulk {
                            match ep.direction() {
                                Direction::Out => out_addr = Some(ep.address()),
                                Direction::In => in_addr = Some(ep.address()),
                            }
                        }
                    }
                    if let (Some(o), Some(i)) = (out_addr, in_addr) {
                        found_iface = Some(idesc.interface_number());
                        ep_out = o;
                        ep_in = i;
                        break;
                    }
                }
                if found_iface.is_some() {
                    break;
                }
            }

            let iface_num = found_iface.ok_or_else(|| "未找到 Bulk IN/OUT 端点".to_string())?;
            let handle = dev
                .open()
                .map_err(|e| format!("打开 USB 失败 ({e})，请先关闭 MythCool"))?;

            let _ = handle.set_auto_detach_kernel_driver(true);
            handle
                .claim_interface(iface_num)
                .map_err(|e| format!("占用接口 {iface_num} 失败: {e}"))?;

            let _ = handle.clear_halt(ep_out);
            let _ = handle.clear_halt(ep_in);

            self.link = Some(Link::A005 {
                handle,
                ep_out,
                ep_in,
                iface: iface_num,
            });
            self.transfer_errors.clear();
            self.last_error = None;

            // Exact MSDisplay v2 init handshake for PID 0xA005: cmd 0x1003, payload 0x00012345 (u32 LE)
            if let Err(e) = self.send_cmd_v2(0x1003, &0x00012345u32.to_le_bytes()) {
                self.drain_in();
                if let Err(e2) = self.send_cmd_v2(0x1003, &0x00012345u32.to_le_bytes()) {
                    let msg = format!("设备握手失败: {} ({})", e2.message, e.message);
                    self.last_error = Some(msg.clone());
                    self.disconnect();
                    return Err(msg);
                }
            }
            return Ok(());
        }

        match crate::ms9132::open() {
            Ok(session) => {
                self.link = Some(Link::Ms(session));
                self.transfer_errors.clear();
                self.last_error = None;
                Ok(())
            }
            Err(err) => {
                self.last_error = Some(err.clone());
                Err(err)
            }
        }
    }

    pub fn disconnect(&mut self) {
        if let Some(Link::A005 { handle, iface, .. }) = self.link.take() {
            let _ = handle.release_interface(iface);
        }
    }

    /// Keep static MS9132 images alive without retransmitting every frame.
    pub fn keep_alive(&mut self) -> KeepAliveReport {
        if let Some(Link::Ms(session)) = self.link.as_mut() {
            match session.keep_alive() {
                crate::ms9132::KeepAliveOutcome::Ok { recovered } => {
                    if self.transfer_errors.is_empty() {
                        self.last_error = None;
                    }
                    return KeepAliveReport {
                        recovered,
                        error: None,
                    };
                }
                crate::ms9132::KeepAliveOutcome::TransientError { error, recovered } => {
                    self.last_error = Some(error.clone());
                    return KeepAliveReport {
                        recovered,
                        error: Some(error),
                    };
                }
                crate::ms9132::KeepAliveOutcome::FatalDisconnect(err) => {
                    self.last_error = Some(err.clone());
                    self.disconnect();
                    return KeepAliveReport {
                        recovered: Vec::new(),
                        error: Some(err),
                    };
                }
            }
        }
        KeepAliveReport::default()
    }

    fn a005(&self) -> Option<(&DeviceHandle<Context>, u8, u8)> {
        match &self.link {
            Some(Link::A005 {
                handle,
                ep_out,
                ep_in,
                ..
            }) => Some((handle, *ep_out, *ep_in)),
            _ => None,
        }
    }

    fn drain_in(&self) {
        let Some((handle, _, ep_in)) = self.a005() else {
            return;
        };
        let mut junk = [0u8; 512];
        for _ in 0..4 {
            if handle
                .read_bulk(ep_in, &mut junk, Duration::from_millis(20))
                .is_err()
            {
                break;
            }
        }
    }

    fn write_bulk(&self, data: &[u8]) -> Result<(), UsbError> {
        let (handle, ep_out, _) = self.a005().ok_or(UsbError::NoDevice)?;
        let timeout = Duration::from_secs(2);
        write_bulk_chunks(data, |buf| handle.write_bulk(ep_out, buf, timeout))
    }

    fn send_cmd_v2(&self, cmd: u16, payload: &[u8]) -> Result<Vec<u8>, PushError> {
        let (handle, _, ep_in) = self.a005().ok_or_else(|| PushError {
            message: "设备未连接".to_string(),
            disconnected: true,
        })?;
        let mut pkt = Vec::with_capacity(6 + payload.len());
        pkt.extend_from_slice(&cmd.to_le_bytes());
        pkt.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        pkt.extend_from_slice(payload);

        self.write_bulk(&pkt)
            .map_err(|e| PushError::from_usb("命令写入失败", e))?;

        let mut resp = [0u8; 512];
        let n = handle
            .read_bulk(ep_in, &mut resp, Duration::from_secs(2))
            .map_err(|e| PushError::from_usb("命令响应失败", e))?;

        if n < 2 {
            return Err(PushError {
                message: "设备响应包过短".to_string(),
                disconnected: false,
            });
        }
        let resp_cmd = u16::from_le_bytes([resp[0], resp[1]]);
        if resp_cmd != (cmd | 0x8000) {
            return Err(PushError {
                message: format!("响应指令不匹配: {resp_cmd:#06x}"),
                disconnected: false,
            });
        }
        Ok(resp[..n].to_vec())
    }

    fn push_attempt(&mut self, target: &str, frame_rgb565: &[u8]) -> Result<(), PushError> {
        if matches!(self.link, Some(Link::Ms(_))) {
            return match self.link.as_mut() {
                Some(Link::Ms(session)) => session.push(target, frame_rgb565).map_err(|message| {
                    let disconnected = crate::ms9132::is_disconnect_error(&message);
                    PushError {
                        message,
                        disconnected,
                    }
                }),
                _ => Err(PushError {
                    message: "设备未连接".to_string(),
                    disconnected: true,
                }),
            };
        }
        let len_bytes = (frame_rgb565.len() as u32).to_le_bytes();
        self.send_cmd_v2(0x1001, &len_bytes)?;
        self.write_bulk(frame_rgb565)
            .map_err(|e| PushError::from_usb("像素传输失败", e))
    }

    fn recover(&mut self, target: &str) {
        match &self.link {
            Some(Link::A005 {
                handle,
                ep_out,
                ep_in,
                ..
            }) => {
                let _ = handle.clear_halt(*ep_out);
                let _ = handle.clear_halt(*ep_in);
            }
            Some(Link::Ms(_)) => {}
            None => {}
        }
        if let Some(Link::Ms(session)) = self.link.as_mut()
            && let Err(error) = session.recover(target)
        {
            eprintln!("USB recovery {target}: {error}");
        }
        self.drain_in();
    }

    fn clear_transfer_error(&mut self, target: &str) {
        self.transfer_errors.remove(target);
        self.last_error = self
            .transfer_errors
            .values()
            .next()
            .map(|(_, error)| error.clone());
    }

    /// Push a native-size RGB565 frame to one physical screen.
    pub fn push_frame(&mut self, target: &str, frame_rgb565: &[u8]) -> Result<(), String> {
        let screen = self
            .targets()
            .into_iter()
            .find(|s| s.id == target)
            .ok_or("屏幕未连接")?;
        let expected = (screen.width * screen.height * 2) as usize;
        if frame_rgb565.len() != expected {
            return Err(format!(
                "原生帧长度异常: {}, 应为 {expected}",
                frame_rgb565.len()
            ));
        }

        match self.push_attempt(target, frame_rgb565) {
            Ok(()) => {
                self.clear_transfer_error(target);
                Ok(())
            }
            Err(first_err) => {
                eprintln!("USB frame error {target}: {}", first_err.message);
                let mut disconnected = first_err.disconnected;
                if !disconnected {
                    self.recover(target);
                    match self.push_attempt(target, frame_rgb565) {
                        Ok(()) => {
                            self.clear_transfer_error(target);
                            return Ok(());
                        }
                        Err(retry_err) => {
                            disconnected |= retry_err.disconnected;
                        }
                    }
                }

                let error = self
                    .transfer_errors
                    .entry(target.into())
                    .or_insert((0, String::new()));
                error.0 += 1;
                error.1 = format!("{}: {}", screen.name, first_err.message);
                let count = error.0;
                self.last_error = Some(error.1.clone());
                if count >= 3 || disconnected {
                    self.last_error = Some(first_err.message.clone());
                    self.disconnect();
                }
                Err(first_err.message)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn success_on_one_screen_does_not_erase_another_screens_error() {
        let mut usb = UsbDisplay::new();
        usb.transfer_errors
            .insert("first".into(), (2, "first screen stalled".into()));
        usb.clear_transfer_error("second");
        assert_eq!(usb.transfer_errors["first"].0, 2);
        assert_eq!(usb.status().error.as_deref(), Some("first screen stalled"));
        usb.clear_transfer_error("first");
        assert!(usb.transfer_errors.is_empty());
        assert!(usb.status().error.is_none());
    }

    #[test]
    fn write_bulk_chunks_resumes_partial_writes_and_propagates_zlp_errors() {
        let payload: Vec<u8> = (0..8192u32).map(|i| (i & 0xFF) as u8).collect();
        let mut received = Vec::new();
        let mut zlp_count = 0usize;
        let mut step = 0usize;

        write_bulk_chunks(&payload, |buf| {
            if buf.is_empty() {
                zlp_count += 1;
                return Ok(0);
            }
            step += 1;
            let take = if step == 1 { 3000 } else { buf.len() };
            received.extend_from_slice(&buf[..take]);
            Ok(take)
        })
        .expect("partial write must continue until full payload is sent");
        assert_eq!(received, payload);
        assert_eq!(zlp_count, 0, "final transfer 5192 is not a multiple of 4096");

        // Zero-byte transfer must fail instead of looping infinitely.
        let err = write_bulk_chunks(&payload[..16], |_| Ok(0)).unwrap_err();
        assert_eq!(err, UsbError::Io);

        // ZLP error on 4096-byte boundary must propagate instead of being swallowed.
        let err = write_bulk_chunks(&payload[..4096], |buf| {
            if buf.is_empty() {
                Err(UsbError::Timeout)
            } else {
                Ok(buf.len())
            }
        })
        .unwrap_err();
        assert_eq!(err, UsbError::Timeout);

        // Structured disconnect classification must catch rusb::Error::NoDevice directly.
        let push_err = PushError::from_usb("像素传输失败", UsbError::NoDevice);
        assert!(push_err.disconnected);
        assert!(!push_err.message.contains("NoDevice"));
    }

    #[test]
    #[ignore = "requires explicit exclusive USB access; never run in ordinary checks"]
    fn usb_diag() {
        let mut usb = UsbDisplay::new();
        println!("Connecting...");
        usb.connect().expect("connect failed");
        println!("Connected! Pushing 10 frames...");
        let frames: Vec<_> = usb
            .targets()
            .into_iter()
            .map(|target| {
                let frame = vec![0x1Fu8; (target.width * target.height * 2) as usize];
                (target, frame)
            })
            .collect();
        for i in 0..10 {
            for (target, frame) in &frames {
                usb.push_frame(&target.id, frame).unwrap_or_else(|e| {
                    panic!(
                        "{} {}x{} frame {i} failed: {e}",
                        target.name, target.width, target.height
                    )
                });
            }
        }
        println!("All 10 frames pushed cleanly!");
        println!("Checking static keep-alive...");
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(180));
            usb.keep_alive()
                .into_result()
                .expect("static keep-alive failed");
        }
        for (target, frame) in &frames {
            usb.push_frame(&target.id, frame)
                .expect("frame after static idle failed");
        }
        println!("Static keep-alive and subsequent frame passed!");
        usb.disconnect();
    }
}
