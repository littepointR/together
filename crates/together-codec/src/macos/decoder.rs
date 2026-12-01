// SPDX-License-Identifier: GPL-3.0-only
// Design informed by MiniRTC src/media/video/decode/video_toolbox/video_toolbox_decoder.mm @ eb20825de6b58335d9e5a14981efc252c6749dec; no code copied.

use std::ffi::c_void;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;
use std::sync::Mutex;

use together_media::{PixelBuffer, now_ns};

use crate::h264::{find_parameter_sets, nal_type, nals_to_avcc, split_annexb};
use crate::{CodecError, DecodedFrame};

type DecoderCallback = Box<dyn FnMut(Result<DecodedFrame, CodecError>) + Send + 'static>;

unsafe extern "C" {
    fn together_dec_create(
        sps: *const u8,
        sps_len: usize,
        pps: *const u8,
        pps_len: usize,
        cb: extern "C" fn(ctx: *mut c_void, status: i32, pixel_buffer: *mut c_void, pts_ns: i64),
        ctx: *mut c_void,
        out_status: *mut i32,
    ) -> *mut c_void;
    fn together_dec_decode(dec: *mut c_void, avcc: *const u8, len: usize, pts_ns: i64) -> i32;
    fn together_dec_destroy(dec: *mut c_void);
}

extern "C" fn decoder_trampoline(ctx: *mut c_void, status: i32, pixel_buffer: *mut c_void, pts_ns: i64) {
    if ctx.is_null() {
        return;
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `ctx` 指向由 `H264Decoder` 持有且所有会话销毁后才释放的 `Mutex<DecoderCallback>`。
        let cb_mutex = unsafe { &*(ctx as *const Mutex<DecoderCallback>) };
        let Ok(mut cb) = cb_mutex.lock() else {
            return;
        };
        if status != 0 || pixel_buffer.is_null() {
            cb(Err(CodecError::Os(status)));
            return;
        }
        // SAFETY: 原生层传入借用 `CVImageBufferRef`，`from_unretained` 会立即执行 `CFRetain`。
        let Some(buffer) = (unsafe { PixelBuffer::from_unretained(pixel_buffer) }) else {
            cb(Err(CodecError::Os(-1)));
            return;
        };
        cb(Ok(DecodedFrame {
            buffer,
            pts_ns,
            decoded_ns: now_ns(),
        }));
    }));
    if let Err(payload) = result {
        tracing::error!("VideoToolbox decoder callback panicked: {:?}", payload);
    }
}

struct SessionHandle(NonNull<c_void>);

impl Drop for SessionHandle {
    fn drop(&mut self) {
        // SAFETY: 等待异步帧排空并失效释放解码器会话，返回后不再触发回调。
        unsafe { together_dec_destroy(self.0.as_ptr()) }
    }
}

/// 基于 macOS VideoToolbox 的低延迟 H.264 硬件解码器。
pub struct H264Decoder {
    session: Option<SessionHandle>,
    cached_sps: Vec<u8>,
    cached_pps: Vec<u8>,
    cb_ctx: NonNull<Mutex<DecoderCallback>>,
}

// SAFETY: 原生解码器句柄每次按需重建且回调受 `Mutex` 保护，`Drop` 中先销毁会话再释放上下文。
unsafe impl Send for H264Decoder {}
// SAFETY: `&mut self` 约束确保内部字段并发安全。
unsafe impl Sync for H264Decoder {}

impl H264Decoder {
    /// 创建 H.264 解码器，收到首个携带 SPS/PPS 的关键帧时延迟初始化会话。
    pub fn new(on_output: impl FnMut(Result<DecodedFrame, CodecError>) + Send + 'static) -> Result<Self, CodecError> {
        let boxed: DecoderCallback = Box::new(on_output);
        let cb_ptr = Box::into_raw(Box::new(Mutex::new(boxed)));
        Ok(Self {
            session: None,
            cached_sps: Vec::new(),
            cached_pps: Vec::new(),
            // SAFETY: `Box::into_raw` 非空。
            cb_ctx: unsafe { NonNull::new_unchecked(cb_ptr) },
        })
    }

    fn recreate_session(&mut self, sps: &[u8], pps: &[u8]) -> Result<(), CodecError> {
        self.session.take();
        let mut status = 0i32;
        // SAFETY: `sps`/`pps` 非空且在同步创建期内有效，`cb_ctx` 生命周期覆盖会话。
        let ptr = unsafe {
            together_dec_create(
                sps.as_ptr(),
                sps.len(),
                pps.as_ptr(),
                pps.len(),
                decoder_trampoline,
                self.cb_ctx.as_ptr() as *mut c_void,
                &mut status,
            )
        };
        let Some(handle) = NonNull::new(ptr) else {
            return Err(CodecError::Os(status));
        };
        self.session = Some(SessionHandle(handle));
        self.cached_sps.clear();
        self.cached_sps.extend_from_slice(sps);
        self.cached_pps.clear();
        self.cached_pps.extend_from_slice(pps);
        Ok(())
    }

    /// 输入一帧 Annex-B 数据进行解码；参数集变化时自动重建解码器会话。
    pub fn decode(&mut self, annexb: &[u8], pts_ns: i64) -> Result<(), CodecError> {
        let nals = split_annexb(annexb);
        let (sps, pps) = find_parameter_sets(&nals);
        if let (Some(sps), Some(pps)) = (sps, pps)
            && (self.session.is_none() || sps != self.cached_sps || pps != self.cached_pps)
        {
            self.recreate_session(sps, pps)?;
        }

        let Some(session) = self.session.as_ref() else {
            return Err(CodecError::NeedKeyframe);
        };

        let vcl: Vec<&[u8]> = nals.into_iter().filter(|n| matches!(nal_type(n), 1 | 5)).collect();
        if vcl.is_empty() {
            return Ok(());
        }

        let avcc = nals_to_avcc(&vcl);
        // SAFETY: `session` 在上一步确认存活，`avcc` 切片在解码提交期间有效。
        let status = unsafe { together_dec_decode(session.0.as_ptr(), avcc.as_ptr(), avcc.len(), pts_ns) };
        if status == 0 {
            Ok(())
        } else {
            Err(CodecError::Os(status))
        }
    }
}

impl Drop for H264Decoder {
    fn drop(&mut self) {
        self.session.take();
        // SAFETY: 所有 `SessionHandle` 已在上方 drop 销毁排空，此后原生层不再回调。
        unsafe { drop(Box::from_raw(self.cb_ctx.as_ptr())) };
    }
}

impl fmt::Debug for H264Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("H264Decoder")
            .field("initialized", &self.session.is_some())
            .finish()
    }
}
