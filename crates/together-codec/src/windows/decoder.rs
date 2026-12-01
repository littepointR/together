// SPDX-License-Identifier: GPL-3.0-only
// Design informed by MiniRTC src/media/video/decode/video_toolbox/video_toolbox_decoder.mm & WMF decoder conventions; no code copied.

use std::fmt;

use together_media::{PixelBuffer, now_ns};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVLowLatencyMode, ICodecAPI, IMFMediaType, IMFTransform, MF_LOW_LATENCY, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MFCreateMediaType, MFMediaType_Video,
    MFT_CATEGORY_VIDEO_DECODER, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_REGISTER_TYPE_INFO, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
};
use windows::Win32::System::Variant::VARIANT;
use windows_core::Interface;

use super::{
    ActivatedMft, AsyncEventPump, MfSessionGuard, activate_mft, activate_sync_mft, copy_bytes_to_mf_sample,
    drain_mft_output, read_mf_sample_bytes, unpack_u32_pair,
};
use crate::h264::{find_parameter_sets, nal_type, split_annexb};
use crate::{CodecError, DecodedFrame};

type DecoderCallback = Box<dyn FnMut(Result<DecodedFrame, CodecError>) + Send + 'static>;

struct ActiveDecoder {
    _mf: MfSessionGuard,
    mft: IMFTransform,
    events: AsyncEventPump,
    hardware: bool,
    width: u32,
    height: u32,
    stride: usize,
}

// SAFETY: `ActiveDecoder` 为 `&mut self` 独占持有，生命周期覆盖单实例 COM/MF 初始化计数。
unsafe impl Send for ActiveDecoder {}

/// 基于 Windows Media Foundation（MFT）的低延迟 H.264 硬件/系统解码器。
pub struct H264Decoder {
    active: Option<ActiveDecoder>,
    cached_sps: Vec<u8>,
    cached_pps: Vec<u8>,
    on_output: DecoderCallback,
}

fn configure_decoder_mft(
    activated: ActivatedMft,
) -> Result<(IMFTransform, AsyncEventPump, bool, u32, u32, usize), CodecError> {
    let mft = activated.mft;
    let events = AsyncEventPump::new(&mft, activated.is_async)?;
    // SAFETY: 尽可能开启低延迟模式（单帧进单帧出）。
    if let Ok(attrs) = unsafe { mft.GetAttributes() } {
        // SAFETY: 标准 Media Foundation 低延迟属性。
        let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };
    }
    if let Ok(api) = mft.cast::<ICodecAPI>() {
        let low_lat = VARIANT::from(true);
        // SAFETY: 同上，尽力配置低延迟解码属性。
        let _ = unsafe { api.SetValue(&CODECAPI_AVLowLatencyMode, &low_lat) };
    }

    // SAFETY: 创建输入 `IMFMediaType`（`MFMediaType_Video` + `MFVideoFormat_H264`）。
    let in_type: IMFMediaType = unsafe { MFCreateMediaType() }.map_err(|e| CodecError::Os(e.code().0))?;
    // SAFETY: 应用解码输入媒体类型并通知流启动。
    unsafe {
        in_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| CodecError::Os(e.code().0))?;
        in_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
            .map_err(|e| CodecError::Os(e.code().0))?;
        let _ = in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
        mft.SetInputType(0, &in_type, 0)
            .map_err(|e| CodecError::Os(e.code().0))?;
    }

    let (width, height, stride) = select_nv12_output_type(&mft)?;
    // SAFETY: 通知编码/解码流开始。
    unsafe {
        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
    }

    Ok((mft, events, activated.hardware, width, height, stride))
}

impl H264Decoder {
    /// 创建 H.264 解码器，待收到携带 SPS/PPS 的关键帧后初始化底层 MFT 会话。
    pub fn new(on_output: impl FnMut(Result<DecodedFrame, CodecError>) + Send + 'static) -> Result<Self, CodecError> {
        Ok(Self {
            active: None,
            cached_sps: Vec::new(),
            cached_pps: Vec::new(),
            on_output: Box::new(on_output),
        })
    }

    fn init_session(&mut self, sps: &[u8], pps: &[u8], allow_hardware: bool) -> Result<(), CodecError> {
        self.active.take();
        let _mf = MfSessionGuard::start()?;

        let in_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let (mft, events, hardware, width, height, stride) = if allow_hardware {
            match activate_mft(MFT_CATEGORY_VIDEO_DECODER, in_info, out_info, false) {
                Ok(act) => match configure_decoder_mft(act) {
                    Ok(res) => res,
                    Err(hw_err) => {
                        tracing::warn!(
                            ?hw_err,
                            "hardware WMF H.264 decoder setup failed; falling back to sync software MFT"
                        );
                        configure_decoder_mft(activate_sync_mft(MFT_CATEGORY_VIDEO_DECODER, in_info, out_info)?)?
                    }
                },
                Err(hw_err) => {
                    tracing::warn!(
                        ?hw_err,
                        "hardware WMF H.264 decoder unavailable; falling back to sync software MFT"
                    );
                    configure_decoder_mft(activate_sync_mft(MFT_CATEGORY_VIDEO_DECODER, in_info, out_info)?)?
                }
            }
        } else {
            configure_decoder_mft(activate_sync_mft(MFT_CATEGORY_VIDEO_DECODER, in_info, out_info)?)?
        };

        self.active = Some(ActiveDecoder {
            _mf,
            mft,
            events,
            hardware,
            width,
            height,
            stride,
        });
        self.cached_sps = sps.to_vec();
        self.cached_pps = pps.to_vec();
        Ok(())
    }

    fn decode_on_active(&mut self, annexb: &[u8], pts_ns: i64) -> Result<(), CodecError> {
        let Some(active) = self.active.as_mut() else {
            return Err(CodecError::NeedKeyframe);
        };
        let sample = copy_bytes_to_mf_sample(annexb, pts_ns, 60)?;
        if !active.events.wait_need_input(std::time::Duration::from_millis(200))? {
            return Err(CodecError::Os(-1));
        }
        // SAFETY: MFT 已配置输入输出类型，`sample` 包含有效 Annex-B 数据。
        unsafe { active.mft.ProcessInput(0, &sample, 0) }.map_err(|e| CodecError::Os(e.code().0))?;

        loop {
            let mft = active.mft.clone();
            let mut produced = Vec::new();
            let stream_changed = drain_mft_output(&mft, Some(&mut active.events), |out_sample, out_pts_ns| {
                let raw = read_mf_sample_bytes(&out_sample)?;
                let (w, h, stride) = current_output_geometry(&mft, active.width, active.height, active.stride);
                active.width = w;
                active.height = h;
                active.stride = stride;
                if w >= 2 && h >= 2 {
                    let y_offset = stride * (h as usize);
                    if raw.len() >= y_offset + stride * ((h as usize) / 2)
                        && let Some(buffer) =
                            PixelBuffer::from_nv12_planes(w, h, &raw[..y_offset], stride, &raw[y_offset..], stride)
                    {
                        produced.push(DecodedFrame {
                            buffer,
                            pts_ns: out_pts_ns,
                            decoded_ns: now_ns(),
                        });
                    }
                }
                Ok(())
            })?;

            for frame in produced {
                (self.on_output)(Ok(frame));
            }

            if !stream_changed {
                break;
            }
            let (w, h, stride) = select_nv12_output_type(&active.mft)?;
            active.width = w;
            active.height = h;
            active.stride = stride;
            active.events.requeue_have_output();
        }

        Ok(())
    }

    /// 输入一帧 Annex-B 数据进行解码；参数集变更时自动重建解码器会话。
    pub fn decode(&mut self, annexb: &[u8], pts_ns: i64) -> Result<(), CodecError> {
        let nals = split_annexb(annexb);
        let (sps, pps) = find_parameter_sets(&nals);
        if let (Some(sps), Some(pps)) = (sps, pps)
            && (self.active.is_none() || sps != self.cached_sps || pps != self.cached_pps)
        {
            self.init_session(sps, pps, true)?;
        }

        if self.active.is_none() {
            return Err(CodecError::NeedKeyframe);
        }

        if !nals.iter().any(|n| matches!(nal_type(n), 1 | 5 | 7 | 8)) {
            return Ok(());
        }

        match self.decode_on_active(annexb, pts_ns) {
            Ok(()) => Ok(()),
            Err(err) if self.active.as_ref().is_some_and(|a| a.hardware) => {
                tracing::warn!(?err, "hardware WMF H.264 decode failed; switching to sync software MFT");
                let sps = self.cached_sps.clone();
                let pps = self.cached_pps.clone();
                if sps.is_empty() || pps.is_empty() {
                    return Err(CodecError::NeedKeyframe);
                }
                self.init_session(&sps, &pps, false)?;
                self.decode_on_active(annexb, pts_ns)
            }
            Err(err) => Err(err),
        }
    }
}

fn select_nv12_output_type(mft: &IMFTransform) -> Result<(u32, u32, usize), CodecError> {
    let mut idx = 0u32;
    loop {
        // SAFETY: 按索引枚举解码器支持的可用输出媒体类型，筛选 NV12。
        let Ok(candidate) = (unsafe { mft.GetOutputAvailableType(0, idx) }) else {
            break;
        };
        idx += 1;
        // SAFETY: 读取候选类型子格式 GUID。
        if let Ok(subtype) = unsafe { candidate.GetGUID(&MF_MT_SUBTYPE) }
            && subtype == MFVideoFormat_NV12
        {
            // SAFETY: 应用 NV12 作为输出媒体类型。
            unsafe { mft.SetOutputType(0, &candidate, 0) }.map_err(|e| CodecError::Os(e.code().0))?;
            // SAFETY: 读取帧宽高，未就绪时由首次帧变化更新。
            let (w, h) = unsafe { candidate.GetUINT64(&MF_MT_FRAME_SIZE) }
                .map(unpack_u32_pair)
                .unwrap_or((0, 0));
            // SAFETY: 查询默认行跨距。
            let stride = unsafe { candidate.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
                .map(|s| s as usize)
                .unwrap_or(w as usize)
                .max(w as usize);
            return Ok((w, h, stride));
        }
    }
    Err(CodecError::Unsupported)
}

fn current_output_geometry(mft: &IMFTransform, cur_w: u32, cur_h: u32, cur_stride: usize) -> (u32, u32, usize) {
    // SAFETY: 读取当前激活的输出媒体类型几何参数。
    let Ok(ty) = (unsafe { mft.GetOutputCurrentType(0) }) else {
        return (cur_w, cur_h, cur_stride);
    };
    // SAFETY: 读取像素宽高。
    let (w, h) = unsafe { ty.GetUINT64(&MF_MT_FRAME_SIZE) }
        .map(unpack_u32_pair)
        .unwrap_or((cur_w, cur_h));
    // SAFETY: 读取默认行步长（可能大于 `w`）。
    let stride = unsafe { ty.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map(|s| s as usize)
        .unwrap_or(w as usize)
        .max(w as usize);
    (w, h, stride)
}

impl fmt::Debug for H264Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("H264Decoder")
            .field("initialized", &self.active.is_some())
            .finish()
    }
}
