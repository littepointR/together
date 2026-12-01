// SPDX-License-Identifier: GPL-3.0-only
// Design informed by MiniRTC src/media/video/encode/wmf/wmf_video_encoder.cpp @ eb20825de6b58335d9e5a14981efc252c6749dec; no code copied.

use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use together_media::{EncodedFrame, PixelBuffer, now_ns};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncVideoForceKeyFrame,
    CODECAPI_AVLowLatencyMode, ICodecAPI, IMFMediaType, IMFTransform, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE, MFCreateMediaType,
    MFMediaType_Video, MFT_CATEGORY_VIDEO_ENCODER, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_REGISTER_TYPE_INFO, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive,
};
use windows::Win32::System::Variant::VARIANT;
use windows_core::Interface;

use super::{
    ActivatedMft, AsyncEventPump, MfSessionGuard, activate_mft, activate_sync_mft, copy_bytes_to_mf_sample,
    drain_mft_output, pack_u32_pair, read_mf_sample_bytes,
};
use crate::h264::{find_parameter_sets, nal_type, split_annexb};
use crate::{CodecError, EncoderConfig};

type EncoderCallback = Box<dyn FnMut(Result<EncodedFrame, CodecError>) + Send + 'static>;

struct EncoderState {
    _mf: MfSessionGuard,
    config: EncoderConfig,
    mft: IMFTransform,
    events: AsyncEventPump,
    codec_api: Option<ICodecAPI>,
    fps: u32,
    bitrate_bps: u32,
    hardware: bool,
    on_output: EncoderCallback,
    cached_sps: Vec<u8>,
    cached_pps: Vec<u8>,
}

// SAFETY: `EncoderState` 仅通过内部 `Mutex` 串行访问并已随会话持有一枚 COM/MF 初始化计数。
unsafe impl Send for EncoderState {}

/// 基于 Windows Media Foundation（MFT）的低延迟 H.264 编码器（禁止 B 帧重排）。
pub struct H264Encoder {
    inner: Mutex<EncoderState>,
    hardware: std::sync::atomic::AtomicBool,
    first_frame: AtomicBool,
}

fn configure_encoder_mft(
    config: &EncoderConfig,
    activated: ActivatedMft,
) -> Result<(IMFTransform, AsyncEventPump, Option<ICodecAPI>, bool), CodecError> {
    let mft = activated.mft;
    let events = AsyncEventPump::new(&mft, activated.is_async)?;
    let codec_api: Option<ICodecAPI> = mft.cast().ok();
    if let Some(api) = codec_api.as_ref() {
        let low_lat = VARIANT::from(true);
        let zero_b = VARIANT::from(0u32);
        let bitrate = VARIANT::from(config.bitrate_bps);
        // SAFETY: 按微软 CodecAPI 文档尽力写入低延迟/零 B 帧/目标码率参数。
        unsafe {
            let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &low_lat);
            let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &zero_b);
            let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &bitrate);
        }
    }

    // SAFETY: 按 WMF 顺序：先设置 H.264 输出媒体类型，再设置 NV12 输入媒体类型。
    let out_type: IMFMediaType = unsafe { MFCreateMediaType() }.map_err(|e| CodecError::Os(e.code().0))?;
    let packed_size = pack_u32_pair(config.width, config.height);
    let packed_rate = pack_u32_pair(config.fps, 1);
    // SAFETY: 填充输出 `IMFMediaType` 标准视频属性字段。
    unsafe {
        out_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| CodecError::Os(e.code().0))?;
        out_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
            .map_err(|e| CodecError::Os(e.code().0))?;
        out_type
            .SetUINT32(&MF_MT_AVG_BITRATE, config.bitrate_bps)
            .map_err(|e| CodecError::Os(e.code().0))?;
        out_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| CodecError::Os(e.code().0))?;
        out_type
            .SetUINT64(&MF_MT_FRAME_SIZE, packed_size)
            .map_err(|e| CodecError::Os(e.code().0))?;
        out_type
            .SetUINT64(&MF_MT_FRAME_RATE, packed_rate)
            .map_err(|e| CodecError::Os(e.code().0))?;
        // 77 = eAVEncH264VProfile_Main，部分驱动仅接受 Main/Baseline。
        let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, 77);
        if let Err(err) = mft.SetOutputType(0, &out_type, 0) {
            let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, 66);
            mft.SetOutputType(0, &out_type, 0)
                .map_err(|_| CodecError::Os(err.code().0))?;
        }
    }

    // SAFETY: 填充并应用 NV12 输入媒体类型。
    let in_type: IMFMediaType = unsafe { MFCreateMediaType() }.map_err(|e| CodecError::Os(e.code().0))?;
    // SAFETY: 输入尺寸与帧率同输出保持一致（Progressive NV12）。
    unsafe {
        in_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| CodecError::Os(e.code().0))?;
        in_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(|e| CodecError::Os(e.code().0))?;
        in_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| CodecError::Os(e.code().0))?;
        in_type
            .SetUINT64(&MF_MT_FRAME_SIZE, packed_size)
            .map_err(|e| CodecError::Os(e.code().0))?;
        in_type
            .SetUINT64(&MF_MT_FRAME_RATE, packed_rate)
            .map_err(|e| CodecError::Os(e.code().0))?;
        mft.SetInputType(0, &in_type, 0)
            .map_err(|e| CodecError::Os(e.code().0))?;
        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
    }

    Ok((mft, events, codec_api, activated.hardware))
}

fn build_encoder_pipeline(
    config: &EncoderConfig,
    allow_hardware: bool,
) -> Result<(IMFTransform, AsyncEventPump, Option<ICodecAPI>, bool), CodecError> {
    let in_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let out_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    if allow_hardware {
        match activate_mft(MFT_CATEGORY_VIDEO_ENCODER, in_info, out_info, config.require_hardware) {
            Ok(activated) => match configure_encoder_mft(config, activated) {
                Ok(res) => return Ok(res),
                Err(hw_err) if !config.require_hardware => {
                    tracing::warn!(
                        ?hw_err,
                        "hardware WMF H.264 encoder setup failed; falling back to sync software MFT"
                    );
                }
                Err(err) => return Err(err),
            },
            Err(err) if config.require_hardware => return Err(err),
            Err(hw_err) => {
                tracing::warn!(
                    ?hw_err,
                    "hardware WMF H.264 encoder unavailable; falling back to sync software MFT"
                );
            }
        }
    }
    let sync = activate_sync_mft(MFT_CATEGORY_VIDEO_ENCODER, in_info, out_info)?;
    configure_encoder_mft(config, sync)
}

impl H264Encoder {
    /// 按给定配置创建 Windows H.264 编码器，优先选用硬件 MFT，不支持且允许软件回退时使用系统编码器。
    pub fn new(
        config: EncoderConfig,
        on_output: impl FnMut(Result<EncodedFrame, CodecError>) + Send + 'static,
    ) -> Result<Self, CodecError> {
        config.validate()?;
        let _mf = MfSessionGuard::start()?;
        let (mft, events, codec_api, hardware) = build_encoder_pipeline(&config, true)?;

        Ok(Self {
            inner: Mutex::new(EncoderState {
                _mf,
                fps: config.fps,
                bitrate_bps: config.bitrate_bps,
                config,
                mft,
                events,
                codec_api,
                hardware,
                on_output: Box::new(on_output),
                cached_sps: Vec::new(),
                cached_pps: Vec::new(),
            }),
            hardware: AtomicBool::new(hardware),
            first_frame: AtomicBool::new(true),
        })
    }

    fn process_encoded_sample(
        state: &mut EncoderState,
        raw: &[u8],
        pts_ns: i64,
        force: bool,
    ) -> Result<(), CodecError> {
        let sample = copy_bytes_to_mf_sample(raw, pts_ns, state.fps)?;
        if !state.events.wait_need_input(std::time::Duration::from_millis(200))? {
            return Err(CodecError::Os(-1));
        }
        if force && let Some(api) = state.codec_api.as_ref() {
            let val = VARIANT::from(1u32);
            // SAFETY: 请求下一输入样本强制生成 IDR 关键帧。
            let _ = unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &val) };
        }
        // SAFETY: MFT 已初始化并处于流状态，`sample` 携带有效连续 NV12 数据。
        unsafe { state.mft.ProcessInput(0, &sample, 0) }.map_err(|e| CodecError::Os(e.code().0))?;
        Self::drain_locked(state)
    }

    /// 提交一帧 NV12 像素缓冲编码并排出已就绪输出帧（首帧强制 IDR）。
    pub fn encode(&self, buffer: &PixelBuffer, pts_ns: i64, force_keyframe: bool) -> Result<(), CodecError> {
        let is_first = self.first_frame.swap(false, Ordering::AcqRel);
        let force = force_keyframe || is_first;
        let expected_len = (buffer.width() as usize) * (buffer.height() as usize) * 3 / 2;
        let mut raw = vec![0u8; expected_len];
        let written = buffer
            .copy_nv12_contiguous(&mut raw)
            .ok_or_else(|| CodecError::InvalidConfig("NV12 plane copy mismatch".into()))?;
        raw.truncate(written);

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match Self::process_encoded_sample(&mut guard, &raw, pts_ns, force) {
            Ok(()) => Ok(()),
            Err(err) if guard.hardware && !guard.config.require_hardware => {
                tracing::warn!(?err, "hardware WMF H.264 encode failed; switching to sync software MFT");
                let mut fallback_cfg = guard.config.clone();
                fallback_cfg.bitrate_bps = guard.bitrate_bps;
                let (mft, events, codec_api, hardware) = build_encoder_pipeline(&fallback_cfg, false)?;
                guard.mft = mft;
                guard.events = events;
                guard.codec_api = codec_api;
                guard.hardware = hardware;
                guard.cached_sps.clear();
                guard.cached_pps.clear();
                self.hardware.store(hardware, Ordering::Release);
                Self::process_encoded_sample(&mut guard, &raw, pts_ns, true)
            }
            Err(err) => Err(err),
        }
    }

    fn drain_locked(state: &mut EncoderState) -> Result<(), CodecError> {
        let mut emitted = Vec::new();
        let mft = state.mft.clone();
        let mut cached_sps = std::mem::take(&mut state.cached_sps);
        let mut cached_pps = std::mem::take(&mut state.cached_pps);
        let res = drain_mft_output(&mft, Some(&mut state.events), |sample, out_pts_ns| {
            let mut annexb = read_mf_sample_bytes(&sample)?;
            if annexb.is_empty() {
                return Ok(());
            }
            let nals = split_annexb(&annexb);
            let (sps, pps) = find_parameter_sets(&nals);
            if let Some(s) = sps {
                cached_sps = s.to_vec();
            }
            if let Some(p) = pps {
                cached_pps = p.to_vec();
            }
            let has_idr = nals.iter().any(|n| nal_type(n) == 5);
            let has_sps = sps.is_some();
            if has_idr && !has_sps && !cached_sps.is_empty() && !cached_pps.is_empty() {
                let mut prefixed = Vec::with_capacity(annexb.len() + cached_sps.len() + cached_pps.len() + 8);
                prefixed.extend_from_slice(&[0, 0, 0, 1]);
                prefixed.extend_from_slice(&cached_sps);
                prefixed.extend_from_slice(&[0, 0, 0, 1]);
                prefixed.extend_from_slice(&cached_pps);
                prefixed.extend_from_slice(&annexb);
                annexb = prefixed;
            }
            emitted.push(EncodedFrame {
                data: annexb,
                keyframe: has_idr || has_sps,
                pts_ns: out_pts_ns,
                encoded_ns: now_ns(),
            });
            Ok(())
        });
        state.cached_sps = cached_sps;
        state.cached_pps = cached_pps;
        let _ = res?;
        for frame in emitted {
            (state.on_output)(Ok(frame));
        }
        Ok(())
    }

    /// 动态调整平均目标码率（bps）。
    pub fn set_bitrate(&self, bitrate_bps: u32) -> Result<(), CodecError> {
        if bitrate_bps == 0 {
            return Err(CodecError::InvalidConfig("bitrate_bps must be > 0".into()));
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.bitrate_bps = bitrate_bps;
        if let Some(api) = guard.codec_api.as_ref() {
            let val = VARIANT::from(bitrate_bps);
            // SAFETY: 动态更新编码器目标平均码率。
            unsafe { api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &val) }.map_err(|e| CodecError::Os(e.code().0))?;
        }
        Ok(())
    }

    /// 排空编码器中挂起的输出帧。
    pub fn flush(&self) -> Result<(), CodecError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: 发送 `MFT_MESSAGE_COMMAND_DRAIN` 命令后排空可用输出。
        unsafe {
            let _ = guard.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }
        Self::drain_locked(&mut guard)
    }

    /// 查询当前编码器是否启用了硬件 MFT 加速。
    pub fn is_hardware(&self) -> bool {
        self.hardware.load(Ordering::Acquire)
    }
}

impl fmt::Debug for H264Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("H264Encoder")
            .field("hardware", &self.is_hardware())
            .finish()
    }
}
