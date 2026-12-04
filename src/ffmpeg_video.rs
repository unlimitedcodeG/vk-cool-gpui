//! Bounded FFmpeg streaming decoder, preserving compatibility with the original application.
use std::{
    io::{ErrorKind, Read},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};

const CANCELLED_ERR: &str = "媒体解码已取消";

struct ChildGuard<'a> {
    child: &'a Mutex<Option<Child>>,
}

impl Drop for ChildGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn kill_child(child_slot: &Mutex<Option<Child>>) {
    let mut guard = child_slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(child) = guard.as_mut() {
        let _ = child.kill();
    }
}

fn wait_child_cancellable(
    child_slot: &Mutex<Option<Child>>,
    cancel: &AtomicBool,
    cancelled: &mut bool,
    force_kill: bool,
) -> Result<ExitStatus, String> {
    loop {
        if cancel.load(Ordering::Relaxed) {
            *cancelled = true;
        }
        let mut guard = child_slot.lock().unwrap_or_else(|e| e.into_inner());
        let child = guard
            .as_mut()
            .ok_or_else(|| "FFmpeg 进程状态异常".to_string())?;
        if *cancelled || force_kill {
            let _ = child.kill();
            let status = child.wait().map_err(|e| format!("等待 FFmpeg 失败: {e}"))?;
            *guard = None;
            return Ok(status);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                *guard = None;
                return Ok(status);
            }
            Ok(None) => {
                drop(guard);
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                *guard = None;
                return Err(format!("等待 FFmpeg 失败: {e}"));
            }
        }
    }
}

pub fn executable(custom: Option<&str>) -> PathBuf {
    if let Some(path) = custom.filter(|p| !p.trim().is_empty()) {
        return PathBuf::from(path);
    }
    let adjacent = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.join("ffmpeg.exe")));
    if let Some(path) = adjacent.filter(|p| p.exists()) {
        return path;
    }
    let original = Path::new(r"C:\tools\ffmpeg\bin\ffmpeg.exe");
    if original.exists() {
        original.into()
    } else {
        "ffmpeg".into()
    }
}

pub fn decode(
    path: &str,
    fps: u32,
    limit: usize,
    width: u32,
    height: u32,
    custom: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Vec<Vec<u16>>, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED_ERR.into());
    }
    if width == 0 || height == 0 {
        return Err("无效的视频目标尺寸".into());
    }
    let vf = format!(
        "fps={},scale={width}:{height}:force_original_aspect_ratio=increase,crop={width}:{height}",
        fps.clamp(1, 60)
    );
    let child = Command::new(executable(custom))
        .creation_flags(0x08000000)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-threads",
            "4",
            "-i",
            path,
            "-an",
            "-sn",
            "-dn",
            "-vf",
            &vf,
            "-frames:v",
            &limit.max(1).to_string(),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb565le",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            format!("无法启动 FFmpeg: {e}。请指定 ffmpeg.exe，或切换 Windows 原生解码。")
        })?;
    collect_frames_cancellable(child, width, height, limit, cancel)
}

fn collect_frames_cancellable(
    mut child: Child,
    width: u32,
    height: u32,
    limit: usize,
    cancel: &AtomicBool,
) -> Result<Vec<Vec<u16>>, String> {
    let stderr = child.stderr.take().ok_or("FFmpeg stderr 管道不可用")?;
    let mut stdout = child.stdout.take().ok_or("FFmpeg stdout 管道不可用")?;
    let child_slot = Mutex::new(Some(child));

    std::thread::scope(|scope| {
        // Drain stderr concurrently; never let a long diagnostic block the stdout pipe.
        let diagnostic = scope.spawn(move || {
            let mut captured = Vec::new();
            let mut pipe = stderr;
            let mut block = [0; 4096];
            while let Ok(n) = pipe.read(&mut block) {
                if n == 0 {
                    break;
                }
                let keep = (16384usize.saturating_sub(captured.len())).min(n);
                captured.extend_from_slice(&block[..keep]);
            }
            captured
        });
        // Ensure child is always killed & reaped before scope joins threads (drop order: done_tx -> _guard).
        let _guard = ChildGuard { child: &child_slot };
        let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
        let child_ref = &child_slot;
        // Terminate child promptly even when the reader thread is blocked in stdout.read_exact.
        let watcher = scope.spawn(move || {
            loop {
                if cancel.load(Ordering::Relaxed) {
                    kill_child(child_ref);
                    break;
                }
                match done_rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
        });

        let mut bytes = vec![0u8; (width * height * 2) as usize];
        let mut frames = Vec::new();
        let mut read_error = None;
        let mut cancelled = false;
        for _ in 0..limit.max(1) {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                kill_child(&child_slot);
                break;
            }
            match stdout.read_exact(&mut bytes) {
                Ok(()) => frames.push(
                    bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&b| u16::from_le_bytes(b))
                        .collect(),
                ),
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => {
                    if cancel.load(Ordering::Relaxed) {
                        cancelled = true;
                    }
                    break;
                }
                Err(e) => {
                    if cancel.load(Ordering::Relaxed) {
                        cancelled = true;
                    } else {
                        read_error = Some(e);
                    }
                    kill_child(&child_slot);
                    break;
                }
            }
        }
        drop(stdout);
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
        }
        if cancelled || read_error.is_some() {
            kill_child(&child_slot);
        }
        drop(done_tx);
        let _ = watcher.join();

        let status =
            wait_child_cancellable(&child_slot, cancel, &mut cancelled, read_error.is_some())?;
        let error = String::from_utf8_lossy(&diagnostic.join().unwrap_or_default())
            .trim()
            .to_owned();
        if cancelled || cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED_ERR.into());
        }
        if let Some(e) = read_error {
            return Err(format!("读取 FFmpeg 帧失败: {e}"));
        }
        if !status.success() || frames.is_empty() {
            return Err(format!("FFmpeg 解码失败: {error}"));
        }
        Ok(frames)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::c_void, sync::Arc, time::Instant};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
        fn GetExitCodeProcess(process: *mut c_void, exit_code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    fn is_process_alive(pid: u32) -> bool {
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut code) != 0;
            CloseHandle(handle);
            ok && code == STILL_ACTIVE
        }
    }

    fn spawn_blocking_child() -> Child {
        Command::new("ping.exe")
            .creation_flags(0x08000000)
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn blocking ping helper")
    }

    #[test]
    fn decode_returns_cancelled_before_spawning() {
        let cancel = AtomicBool::new(true);
        let err = decode(
            "Z:\\missing.mp4",
            24,
            10,
            320,
            240,
            Some("Z:\\nonexistent-ffmpeg.exe"),
            &cancel,
        )
        .unwrap_err();
        assert!(err.contains("取消"), "unexpected error: {err}");
    }

    #[test]
    fn blocked_child_is_killed_and_reaped_promptly_on_cancel() {
        let child = spawn_blocking_child();
        let pid = child.id();
        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = cancel.clone();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            trigger.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let err = collect_frames_cancellable(child, 320, 240, 10, &cancel).unwrap_err();
        let elapsed = started.elapsed();
        stopper.join().unwrap();
        assert!(err.contains("取消"), "unexpected error: {err}");
        assert!(
            elapsed < Duration::from_secs(3),
            "cancellation took too long: {elapsed:?}"
        );
        assert!(
            !is_process_alive(pid),
            "cancelled child process {pid} survived"
        );
    }

    #[test]
    fn child_guard_kills_and_reaps_on_drop() {
        let child = spawn_blocking_child();
        let pid = child.id();
        let slot = Mutex::new(Some(child));
        {
            let _guard = ChildGuard { child: &slot };
        }
        assert!(slot.lock().unwrap().is_none());
        assert!(
            !is_process_alive(pid),
            "guarded child process {pid} survived"
        );
    }
}
