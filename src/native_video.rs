//! Video decoding through Windows Media Foundation. No child process or codec executable.
use image::{DynamicImage, RgbaImage};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{Interface, PCWSTR};

const CANCELLED_ERR: &str = "媒体解码已取消";

struct Runtime {
    com_initialized: bool,
}
impl Runtime {
    unsafe fn start() -> windows::core::Result<Self> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let com_initialized = if hr.is_ok() {
                true
            } else if hr == RPC_E_CHANGED_MODE {
                false
            } else {
                return Err(hr.into());
            };
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                if com_initialized {
                    CoUninitialize();
                }
                return Err(e);
            }
            Ok(Self { com_initialized })
        }
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            if self.com_initialized {
                CoUninitialize();
            }
        }
    }
}

enum DecodeFailure {
    Cancelled,
    MediaFoundation(windows::core::Error),
}

impl From<windows::core::Error> for DecodeFailure {
    fn from(value: windows::core::Error) -> Self {
        Self::MediaFoundation(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VideoFormat {
    width: u32,
    height: u32,
    stride: i32,
}

fn invalid_arg_error() -> windows::core::Error {
    windows::core::Error::from_hresult(windows::core::HRESULT(0x80070057u32 as i32))
}

fn invalid_media_type_error() -> windows::core::Error {
    windows::core::Error::from_hresult(windows::core::HRESULT(0xC00D36B4u32 as i32))
}

fn validate_frame_dimensions(width: u32, height: u32) -> windows::core::Result<()> {
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 33_177_600 {
        return Err(invalid_arg_error());
    }
    Ok(())
}

fn validate_2d_lock(data: *const u8, pitch: i32, source_w: u32) -> windows::core::Result<()> {
    let min_stride = source_w.checked_mul(4).ok_or_else(invalid_arg_error)?;
    if data.is_null() || pitch == i32::MIN || pitch.unsigned_abs() < min_stride {
        return Err(invalid_arg_error());
    }
    Ok(())
}

fn validate_2d_bounds(
    buffer_start: *const u8,
    buffer_len: usize,
    scanline0: *const u8,
    pitch: i32,
    source_w: u32,
    source_h: u32,
) -> windows::core::Result<()> {
    validate_2d_lock(scanline0, pitch, source_w)?;
    if buffer_start.is_null() || source_w == 0 || source_h == 0 || buffer_len == 0 {
        return Err(invalid_arg_error());
    }
    let row_bytes = (source_w as usize)
        .checked_mul(4)
        .ok_or_else(invalid_arg_error)?;
    let abs_pitch = pitch.unsigned_abs() as usize;
    let span_between_rows = abs_pitch
        .checked_mul(source_h as usize - 1)
        .ok_or_else(invalid_arg_error)?;
    let buf_begin = buffer_start as usize;
    let buf_end = buf_begin
        .checked_add(buffer_len)
        .ok_or_else(invalid_arg_error)?;
    let first = scanline0 as usize;

    let (min_addr, max_end) = if pitch >= 0 {
        let last_row = first
            .checked_add(span_between_rows)
            .ok_or_else(invalid_arg_error)?;
        let last_end = last_row
            .checked_add(row_bytes)
            .ok_or_else(invalid_arg_error)?;
        (first, last_end)
    } else {
        let lowest_row = first
            .checked_sub(span_between_rows)
            .ok_or_else(invalid_arg_error)?;
        let top_end = first
            .checked_add(row_bytes)
            .ok_or_else(invalid_arg_error)?;
        (lowest_row, top_end)
    };
    if min_addr < buf_begin || max_end > buf_end {
        return Err(invalid_arg_error());
    }
    Ok(())
}

unsafe fn copy_2d_rows_bounded(
    buffer_start: *const u8,
    buffer_len: usize,
    data: *const u8,
    pitch: i32,
    source_w: u32,
    source_h: u32,
    rgba: &mut [u8],
) -> windows::core::Result<()> {
    validate_2d_bounds(buffer_start, buffer_len, data, pitch, source_w, source_h)?;
    let row_bytes = (source_w as usize)
        .checked_mul(4)
        .ok_or_else(invalid_arg_error)?;
    let total_bytes = row_bytes
        .checked_mul(source_h as usize)
        .ok_or_else(invalid_arg_error)?;
    if rgba.len() < total_bytes {
        return Err(invalid_arg_error());
    }
    // Lock2DSize returns the top scanline, with a signed stride (including bottom-up images).
    for y in 0..source_h as usize {
        let offset = (y as isize)
            .checked_mul(pitch as isize)
            .ok_or_else(invalid_arg_error)?;
        let row = unsafe { std::slice::from_raw_parts(data.offset(offset), row_bytes) };
        rgba[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(row);
    }
    Ok(())
}

unsafe fn copy_contiguous_rows(
    data: *const u8,
    length: u32,
    stride: i32,
    source_w: u32,
    source_h: u32,
    rgba: &mut [u8],
) -> windows::core::Result<()> {
    let min_stride = source_w.checked_mul(4).ok_or_else(invalid_arg_error)?;
    if source_w == 0
        || source_h == 0
        || data.is_null()
        || stride == i32::MIN
        || stride.unsigned_abs() < min_stride
    {
        return Err(invalid_arg_error());
    }
    let row_bytes = min_stride as usize;
    let abs_stride = stride.unsigned_abs() as usize;
    let needed = abs_stride
        .checked_mul(source_h as usize - 1)
        .and_then(|n| n.checked_add(row_bytes))
        .ok_or_else(invalid_arg_error)?;
    let total_bytes = row_bytes
        .checked_mul(source_h as usize)
        .ok_or_else(invalid_arg_error)?;
    if needed > length as usize || rgba.len() < total_bytes {
        return Err(invalid_arg_error());
    }
    for y in 0..source_h as usize {
        let source_y = if stride < 0 {
            source_h as usize - 1 - y
        } else {
            y
        };
        let row = unsafe { std::slice::from_raw_parts(data.add(source_y * abs_stride), row_bytes) };
        rgba[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(row);
    }
    Ok(())
}

unsafe fn query_video_format(
    reader: &IMFSourceReader,
    video: u32,
) -> windows::core::Result<VideoFormat> {
    let actual = unsafe { reader.GetCurrentMediaType(video)? };
    let subtype = unsafe { actual.GetGUID(&MF_MT_SUBTYPE)? };
    if subtype != MFVideoFormat_RGB32 {
        return Err(invalid_media_type_error());
    }
    let size = unsafe { actual.GetUINT64(&MF_MT_FRAME_SIZE)? };
    let (width, height) = ((size >> 32) as u32, size as u32);
    validate_frame_dimensions(width, height)?;
    let stride = unsafe { actual.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.unwrap_or(width * 4) as i32;
    Ok(VideoFormat {
        width,
        height,
        stride,
    })
}

pub fn decode(
    path: &str,
    fps: u32,
    limit: usize,
    width: u32,
    height: u32,
    cancel: &AtomicBool,
) -> Result<Vec<Vec<u16>>, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED_ERR.into());
    }
    match unsafe { decode_inner(path, fps, limit, width, height, cancel) } {
        Ok(frames) => Ok(frames),
        Err(DecodeFailure::Cancelled) => Err(CANCELLED_ERR.into()),
        Err(DecodeFailure::MediaFoundation(e)) => Err(format!(
            "Windows Media Foundation 无法解码视频（请确认系统支持此编码）: {e}"
        )),
    }
}

/// Generate an H.264/MP4 test clip using the system encoder (test tooling only).
pub fn write_test_clip(path: &std::path::Path) -> Result<(), String> {
    unsafe { write_test_clip_inner(path, 320, 240) }
        .map_err(|e| format!("生成 H.264 测试素材失败: {e}"))
}

unsafe fn write_test_clip_inner(
    path: &std::path::Path,
    clip_w: u32,
    clip_h: u32,
) -> windows::core::Result<()> {
    let _runtime = unsafe { Runtime::start()? };
    let wide: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let writer = unsafe {
        MFCreateSinkWriterFromURL(
            PCWSTR(wide.as_ptr()),
            None::<&IMFByteStream>,
            None::<&IMFAttributes>,
        )?
    };
    let frame_size = (u64::from(clip_w) << 32) | u64::from(clip_h);
    let output = unsafe { MFCreateMediaType()? };
    unsafe {
        output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        output.SetUINT32(&MF_MT_AVG_BITRATE, 800_000)?;
        output.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        output.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
        output.SetUINT64(&MF_MT_FRAME_RATE, (24u64 << 32) | 1)?;
        output.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
    }
    let stream = unsafe { writer.AddStream(&output)? };
    let input = unsafe { MFCreateMediaType()? };
    unsafe {
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        input.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
        input.SetUINT64(&MF_MT_FRAME_RATE, (24u64 << 32) | 1)?;
        input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        writer.SetInputMediaType(stream, &input, None::<&IMFAttributes>)?;
        writer.BeginWriting()?;
    }
    let buf_bytes = (clip_w * clip_h * 4) as usize;
    for frame in 0..48u32 {
        let buffer = unsafe { MFCreateMemoryBuffer(buf_bytes as u32)? };
        let mut data = std::ptr::null_mut();
        unsafe {
            buffer.Lock(&mut data, None, None)?;
        }
        let bytes = unsafe { std::slice::from_raw_parts_mut(data, buf_bytes) };
        let (clip_w_usize, clip_h_usize) = (clip_w as usize, clip_h as usize);
        for y in 0..clip_h_usize {
            for x in 0..clip_w_usize {
                let at = (y * clip_w_usize + x) * 4;
                bytes[at..at + 4].copy_from_slice(&[
                    ((x + frame as usize * 9) % 256) as u8,
                    (y * 200 / clip_h_usize) as u8,
                    if (x + frame as usize * 9) % clip_w_usize < 65 {
                        220
                    } else {
                        30
                    },
                    255,
                ]);
            }
        }
        unsafe {
            buffer.Unlock()?;
            buffer.SetCurrentLength(buf_bytes as u32)?;
        }
        let sample = unsafe { MFCreateSample()? };
        unsafe {
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(frame as i64 * 10_000_000 / 24)?;
            sample.SetSampleDuration(10_000_000 / 24)?;
            writer.WriteSample(stream, &sample)?;
        }
    }
    unsafe {
        writer.Finalize()?;
    }
    Ok(())
}

unsafe fn decode_inner(
    path: &str,
    fps: u32,
    limit: usize,
    width: u32,
    height: u32,
    cancel: &AtomicBool,
) -> Result<Vec<Vec<u16>>, DecodeFailure> {
    if cancel.load(Ordering::Relaxed) {
        return Err(DecodeFailure::Cancelled);
    }
    let _runtime = unsafe { Runtime::start()? };
    let mut attributes = None;
    unsafe {
        MFCreateAttributes(&mut attributes, 1)?;
    }
    let attributes = attributes.ok_or_else(invalid_arg_error)?;
    unsafe {
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
    }
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attributes)? };
    let video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    unsafe {
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(video, true)?;
    }
    let media = unsafe { MFCreateMediaType()? };
    unsafe {
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(video, None, &media)?;
    }
    let mut format = unsafe { query_video_format(&reader, video)? };
    let interval = 10_000_000i64 / fps.clamp(1, 60) as i64;
    let mut origin = None;
    let mut next = 0;
    let mut frames = Vec::new();
    while frames.len() < limit {
        if cancel.load(Ordering::Relaxed) {
            return Err(DecodeFailure::Cancelled);
        }
        let (mut flags, mut timestamp, mut sample) = (0, 0, None);
        unsafe {
            reader.ReadSample(
                video,
                0,
                None,
                Some(&mut flags),
                Some(&mut timestamp),
                Some(&mut sample),
            )?;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(DecodeFailure::Cancelled);
        }
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                0x80004005u32 as i32,
            ))
            .into());
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
        // Re-query dimensions/stride when Media Foundation updates the negotiated output format
        // (common on first sample for non-16-aligned heights like 1080p H.264/HEVC).
        if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
            format = unsafe { query_video_format(&reader, video)? };
        }
        let Some(sample) = sample else {
            if flags & MF_SOURCE_READERF_STREAMTICK.0 as u32 != 0 && origin.is_some() {
                next = timestamp.saturating_sub(origin.unwrap_or(timestamp));
            }
            continue;
        };
        let elapsed = timestamp.saturating_sub(*origin.get_or_insert(timestamp));
        if elapsed < next {
            continue;
        }
        // Guard against VFR timestamp discontinuities: resync instead of cloning one frame to fill the cache.
        if elapsed.saturating_sub(next) > 10_000_000 {
            next = elapsed;
        }
        let (source_w, source_h, stride) = (format.width, format.height, format.stride);
        let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
        let mut rgba = vec![0u8; (source_w * source_h * 4) as usize];
        if let Ok(two_d) = buffer.cast::<IMF2DBuffer2>() {
            let (mut data, mut pitch, mut buf_start, mut buf_len) =
                (std::ptr::null_mut(), 0, std::ptr::null_mut(), 0);
            unsafe {
                two_d.Lock2DSize(
                    MF2DBuffer_LockFlags_Read,
                    &mut data,
                    &mut pitch,
                    &mut buf_start,
                    &mut buf_len,
                )?;
            }
            let copy_result = unsafe {
                copy_2d_rows_bounded(
                    buf_start,
                    buf_len as usize,
                    data,
                    pitch,
                    source_w,
                    source_h,
                    &mut rgba,
                )
            };
            let unlock_result = unsafe { two_d.Unlock2D() };
            copy_result?;
            unlock_result?;
        } else {
            let (mut data, mut length) = (std::ptr::null_mut(), 0);
            unsafe {
                buffer.Lock(&mut data, None, Some(&mut length))?;
            }
            let copy_result = unsafe {
                copy_contiguous_rows(data, length, stride, source_w, source_h, &mut rgba)
            };
            let unlock_result = unsafe { buffer.Unlock() };
            copy_result?;
            unlock_result?;
        }
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            px[3] = 255;
        }
        let rgba_image =
            RgbaImage::from_raw(source_w, source_h, rgba).ok_or_else(invalid_arg_error)?;
        let frame = crate::compositor::resize_cover_to_rgb565(
            &DynamicImage::ImageRgba8(rgba_image),
            width,
            height,
        );
        // Resample to a fixed presentation cadence without dropping every second 24/30fps sample,
        // capping repeats per sample so VFR stalls never flood the frame budget.
        let mut repeats = 0usize;
        while next <= elapsed && frames.len() < limit && repeats < 8 {
            next += interval;
            repeats += 1;
            if next <= elapsed && frames.len() + 1 < limit && repeats < 8 {
                frames.push(frame.clone());
            } else {
                frames.push(frame);
                break;
            }
        }
        if next <= elapsed {
            next = elapsed.saturating_add(interval);
        }
    }
    if frames.is_empty() {
        return Err(invalid_media_type_error().into());
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock2d_validation_rejects_null_and_undersized_pitch() {
        let mut buf = [0u8; 32];
        assert!(validate_2d_lock(std::ptr::null(), 16, 4).is_err());
        assert!(validate_2d_lock(buf.as_mut_ptr(), 0, 4).is_err());
        assert!(validate_2d_lock(buf.as_mut_ptr(), 12, 4).is_err());
        assert!(validate_2d_lock(buf.as_mut_ptr(), -12, 4).is_err());
        assert!(validate_2d_lock(buf.as_mut_ptr(), i32::MIN, 4).is_err());
        assert!(validate_2d_lock(buf.as_mut_ptr(), 16, 4).is_ok());
        assert!(validate_2d_lock(buf.as_mut_ptr(), -16, 4).is_ok());
    }

    #[test]
    fn copy_2d_rows_supports_top_down_and_bottom_up_pitch() {
        // 2x2 image with padded stride of 12 bytes (row_bytes = 8).
        let src = [
            1, 2, 3, 4, 5, 6, 7, 8, 99, 99, 99, 99, // row A
            11, 12, 13, 14, 15, 16, 17, 18, 88, 88, 88, 88, // row B
        ];
        let mut top_down = vec![0u8; 16];
        unsafe {
            copy_2d_rows_bounded(src.as_ptr(), src.len(), src.as_ptr(), 12, 2, 2, &mut top_down)
                .unwrap()
        };
        assert_eq!(
            top_down,
            [1, 2, 3, 4, 5, 6, 7, 8, 11, 12, 13, 14, 15, 16, 17, 18]
        );

        let mut bottom_up = vec![0u8; 16];
        // Lock2DSize returns pointer to the top scanline (row B at offset 12), stepping backward by -12.
        unsafe {
            copy_2d_rows_bounded(
                src.as_ptr(),
                src.len(),
                src.as_ptr().add(12),
                -12,
                2,
                2,
                &mut bottom_up,
            )
            .unwrap()
        };
        assert_eq!(
            bottom_up,
            [11, 12, 13, 14, 15, 16, 17, 18, 1, 2, 3, 4, 5, 6, 7, 8]
        );

        // Out-of-bounds buffer length must be rejected safely for both positive and negative pitch.
        assert!(
            unsafe {
                copy_2d_rows_bounded(src.as_ptr(), 16, src.as_ptr(), 12, 2, 2, &mut top_down)
            }
            .is_err()
        );
        assert!(
            unsafe {
                copy_2d_rows_bounded(
                    src.as_ptr().add(4),
                    src.len() - 4,
                    src.as_ptr().add(12),
                    -12,
                    2,
                    2,
                    &mut bottom_up,
                )
            }
            .is_err()
        );
    }

    #[test]
    fn decode_honors_pre_set_cancellation() {
        let cancel = AtomicBool::new(true);
        let err = decode("Z:\\does-not-exist.mp4", 24, 10, 320, 240, &cancel).unwrap_err();
        assert!(err.contains("取消"), "unexpected error: {err}");
    }

    #[test]
    fn non_16_aligned_h264_clip_decodes_cleanly() {
        let path =
            std::env::temp_dir().join(format!("vk-gpui-mf-non16-{}.mp4", std::process::id()));
        unsafe { write_test_clip_inner(&path, 320, 180) }.unwrap();
        let cancel = AtomicBool::new(false);
        let frames = decode(path.to_str().unwrap(), 24, 24, 320, 240, &cancel).unwrap();
        assert!(frames.len() >= 20);
        assert_eq!(frames[0].len(), 320 * 240);
        let _ = std::fs::remove_file(path);
    }
}
