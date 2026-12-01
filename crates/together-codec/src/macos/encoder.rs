// SPDX-License-Identifier: GPL-3.0-only
// Design informed by MiniRTC src/media/video/encode/video_toolbox/video_toolbox_encoder.mm @ eb20825de6b58335d9e5a14981efc252c6749dec; no code copied.

use std::ffi::c_void;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;
use std::slice;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use together_media::{EncodedFrame, PixelBuffer, now_ns};

use crate::h264::avcc_to_annexb;
use crate::{CodecError, EncoderConfig};

type EncoderCallback = Box<dyn FnMut(Result<EncodedFrame, CodecError>) + Send + 'static>;

unsafe extern "C" {
    fn together_enc_create(
        w: u32,
        h: u32,
        fps: u32,
        bitrate_bps: u32,
        keyframe_interval: u32,
        require_hw: i32,
        cb: extern "C" fn(
            ctx: *mut c_void,
            status: i32,
            avcc: *const u8,
            len: usize,
            sps: *const u8,
            sps_len: usize,
            pps: *const u8,
            pps_len: usize,
            keyframe: i32,
            pts_ns: i64,
        ),
        ctx: *mut c_void,
        out_status: *mut i32,
    ) -> *mut c_void;
    fn together_enc_encode(enc: *mut c_void, pixel_buffer: *mut c_void, pts_ns: i64, force_keyframe: i32) -> i32;
    fn together_enc_set_bitrate(enc: *mut c_void, bitrate_bps: u32) -> i32;
    fn together_enc_flush(enc: *mut c_void) -> i32;
    fn together_enc_is_hardware(enc: *mut c_void) -> i32;
    fn together_enc_destroy(enc: *mut c_void);
}

extern "C" fn encoder_trampoline(
    ctx: *mut c_void,
    status: i32,
    avcc: *const u8,
    len: usize,
    sps: *const u8,
    sps_len: usize,
    pps: *const u8,
    pps_len: usize,
    keyframe: i32,
    pts_ns: i64,
) {
    if ctx.is_null() {
        return;
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `ctx` 指向由 `H264Encoder` 拥有且在销毁完成后才释放的 `Mutex<EncoderCallback>`。
        let cb_mutex = unsafe { &*(ctx as *const Mutex<EncoderCallback>) };
        let Ok(mut cb) = cb_mutex.lock() else {
            return;
        };

        if status != 0 || avcc.is_null() || len == 0 {
            cb(Err(CodecError::Os(status)));
            return;
        }

        // SAFETY: 原生层仅在回调期间借用由 `CMBlockBuffer` / `NSMutableData` 担保有效的字节切片。
        let avcc_bytes = unsafe { slice::from_raw_parts(avcc, len) };
        let is_key = keyframe != 0;
        let mut annexb = Vec::with_capacity(len + sps_len + pps_len + 16);
        if is_key && !sps.is_null() && sps_len > 0 && !pps.is_null() && pps_len > 0 {
            // SAFETY: 原生层从格式描述取出的有效 SPS 切片。
            let sps_bytes = unsafe { slice::from_raw_parts(sps, sps_len) };
            // SAFETY: 原生层从格式描述取出的有效 PPS 切片。
            let pps_bytes = unsafe { slice::from_raw_parts(pps, pps_len) };
            annexb.extend_from_slice(&[0, 0, 0, 1]);
            annexb.extend_from_slice(sps_bytes);
            annexb.extend_from_slice(&[0, 0, 0, 1]);
            annexb.extend_from_slice(pps_bytes);
        }

        if let Err(err) = avcc_to_annexb(avcc_bytes, &mut annexb) {
            cb(Err(CodecError::Bitstream(err.to_string())));
            return;
        }

        cb(Ok(EncodedFrame {
            data: annexb,
            keyframe: is_key,
            pts_ns,
            encoded_ns: now_ns(),
        }));
    }));
    if let Err(payload) = result {
        tracing::error!("VideoToolbox encoder callback panicked: {:?}", payload);
    }
}

/// 基于 macOS VideoToolbox 的低延迟 H.264 编码器（禁止 B 帧重排）。
pub struct H264Encoder {
    handle: NonNull<c_void>,
    cb_ctx: NonNull<Mutex<EncoderCallback>>,
    first_frame: AtomicBool,
}

// SAFETY: `VTCompressionSessionRef` 由系统 API 序列化帧队列，且 `cb_ctx` 由 `Mutex` 同步；
// `Drop` 先销毁会话再释放上下文。
unsafe impl Send for H264Encoder {}
// SAFETY: 同上。
unsafe impl Sync for H264Encoder {}

impl H264Encoder {
    /// 按给定配置创建 H.264 硬件编码器并绑定异步输出回调。
    pub fn new(
        config: EncoderConfig,
        on_output: impl FnMut(Result<EncodedFrame, CodecError>) + Send + 'static,
    ) -> Result<Self, CodecError> {
        config.validate()?;
        let boxed_cb: EncoderCallback = Box::new(on_output);
        let cb_ptr = Box::into_raw(Box::new(Mutex::new(boxed_cb)));
        let mut status = 0i32;
        // SAFETY: 所有指针均有效，且会话销毁前 `cb_ptr` 不会被提前释放。
        let handle = unsafe {
            together_enc_create(
                config.width,
                config.height,
                config.fps,
                config.bitrate_bps,
                config.keyframe_interval,
                i32::from(config.require_hardware),
                encoder_trampoline,
                cb_ptr as *mut c_void,
                &mut status,
            )
        };
        let Some(handle) = NonNull::new(handle) else {
            // SAFETY: 创建失败时原生层未保留 `cb_ptr`，可直接回收。
            unsafe { drop(Box::from_raw(cb_ptr)) };
            return Err(CodecError::Os(status));
        };
        Ok(Self {
            handle,
            // SAFETY: `Box::into_raw` 永不为空。
            cb_ctx: unsafe { NonNull::new_unchecked(cb_ptr) },
            first_frame: AtomicBool::new(true),
        })
    }

    /// 提交一帧 NV12 像素缓冲编码（首帧会强制产生 IDR 关键帧）。
    pub fn encode(&self, buffer: &PixelBuffer, pts_ns: i64, force_keyframe: bool) -> Result<(), CodecError> {
        let is_first = self.first_frame.swap(false, Ordering::AcqRel);
        let force = force_keyframe || is_first;
        // SAFETY: `self.handle` 与 `buffer.as_ptr()` 在调用期有效。
        let status = unsafe { together_enc_encode(self.handle.as_ptr(), buffer.as_ptr(), pts_ns, i32::from(force)) };
        if status == 0 {
            Ok(())
        } else {
            Err(CodecError::Os(status))
        }
    }

    /// 动态调整目标平均码率（bps）。
    pub fn set_bitrate(&self, bitrate_bps: u32) -> Result<(), CodecError> {
        if bitrate_bps == 0 {
            return Err(CodecError::InvalidConfig("bitrate_bps must be > 0".into()));
        }
        // SAFETY: `self.handle` 为有效的原生编码器包装。
        let status = unsafe { together_enc_set_bitrate(self.handle.as_ptr(), bitrate_bps) };
        if status == 0 {
            Ok(())
        } else {
            Err(CodecError::Os(status))
        }
    }

    /// 冲刷所有已提交帧直到全部输出回调触发完毕。
    pub fn flush(&self) -> Result<(), CodecError> {
        // SAFETY: `self.handle` 有效，内部调用 `VTCompressionSessionCompleteFrames`。
        let status = unsafe { together_enc_flush(self.handle.as_ptr()) };
        if status == 0 {
            Ok(())
        } else {
            Err(CodecError::Os(status))
        }
    }

    /// 查询当前会话是否正使用硬件加速编码器。
    pub fn is_hardware(&self) -> bool {
        // SAFETY: `self.handle` 有效。
        unsafe { together_enc_is_hardware(self.handle.as_ptr()) != 0 }
    }
}

impl Drop for H264Encoder {
    fn drop(&mut self) {
        // SAFETY: 先等待完成、失效并销毁原生编码器，确保返回后不再有任何回调，然后再释放回调上下文。
        unsafe {
            together_enc_destroy(self.handle.as_ptr());
            drop(Box::from_raw(self.cb_ctx.as_ptr()));
        }
    }
}

impl fmt::Debug for H264Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("H264Encoder")
            .field("hardware", &self.is_hardware())
            .finish()
    }
}
