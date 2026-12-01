// SPDX-License-Identifier: GPL-3.0-only

//! 低延迟 H.264 硬件编解码抽象。

use thiserror::Error;

pub mod h264;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(windows)]
mod windows;

/// H.264 编码器配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderConfig {
    /// 输入像素宽度（非零偶数）。
    pub width: u32,
    /// 输入像素高度（非零偶数）。
    pub height: u32,
    /// 目标帧率。
    pub fps: u32,
    /// 目标平均码率（bps）。
    pub bitrate_bps: u32,
    /// 最大关键帧间隔（帧数）。
    pub keyframe_interval: u32,
    /// 是否强制要求硬件加速。
    pub require_hardware: bool,
}

impl EncoderConfig {
    /// 创建默认配置：默认码率 `(w * h * fps) * 0.1`、关键帧间隔 `fps * 10`。
    pub fn new(width: u32, height: u32, fps: u32) -> Self {
        let bitrate = ((width as f64) * (height as f64) * (fps as f64) * 0.1).round();
        let bitrate_bps = bitrate.clamp(1.0, u32::MAX as f64) as u32;
        Self {
            width,
            height,
            fps,
            bitrate_bps,
            keyframe_interval: fps.saturating_mul(10),
            require_hardware: false,
        }
    }

    pub(crate) fn validate(&self) -> Result<(), CodecError> {
        if self.width == 0 || self.height == 0 || !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2) {
            return Err(CodecError::InvalidConfig(format!(
                "width/height must be non-zero and even, got {}x{}",
                self.width, self.height
            )));
        }
        if self.fps == 0 {
            return Err(CodecError::InvalidConfig("fps must be > 0".into()));
        }
        if self.bitrate_bps == 0 {
            return Err(CodecError::InvalidConfig("bitrate_bps must be > 0".into()));
        }
        if self.keyframe_interval == 0 {
            return Err(CodecError::InvalidConfig("keyframe_interval must be > 0".into()));
        }
        Ok(())
    }
}

/// 编解码器错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CodecError {
    /// 当前平台尚未实现硬件编解码。
    #[error("hardware video codec is unsupported on this platform")]
    Unsupported,
    /// 编码器配置参数不合法。
    #[error("invalid codec configuration: {0}")]
    InvalidConfig(String),
    /// 系统原生编解码 API 返回错误码。
    #[error("platform codec error status {0}")]
    Os(i32),
    /// 解码器尚未收到携带 SPS/PPS 的关键帧。
    #[error("decoder waiting for keyframe with parameter sets")]
    NeedKeyframe,
    /// H.264 码流格式异常。
    #[error("invalid H.264 bitstream: {0}")]
    Bitstream(String),
}

#[cfg(any(target_os = "macos", windows))]
/// 解码输出的视频帧。
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    /// 解码后的 NV12 像素缓冲。
    pub buffer: together_media::PixelBuffer,
    /// 显示时间戳（纳秒）。
    pub pts_ns: i64,
    /// 解码完成时的单调时间戳（纳秒）。
    pub decoded_ns: u64,
}

#[cfg(target_os = "macos")]
pub use macos::{decoder::H264Decoder, encoder::H264Encoder};

#[cfg(windows)]
pub use windows::{decoder::H264Decoder, encoder::H264Encoder};

#[cfg(not(any(target_os = "macos", windows)))]
mod unsupported {
    use super::{CodecError, EncoderConfig};
    use together_media::EncodedFrame;

    /// 非 macOS 平台上的解码输出帧占位定义。
    #[derive(Debug, Clone)]
    pub struct DecodedFrame {
        /// 显示时间戳（纳秒）。
        pub pts_ns: i64,
        /// 解码完成时的单调时间戳（纳秒）。
        pub decoded_ns: u64,
    }

    /// 非 macOS 平台占位编码器。
    #[derive(Debug)]
    pub struct H264Encoder;

    impl H264Encoder {
        /// 当前平台未实现，固定返回 `Unsupported`。
        pub fn new(
            _config: EncoderConfig,
            _on_output: impl FnMut(Result<EncodedFrame, CodecError>) + Send + 'static,
        ) -> Result<Self, CodecError> {
            Err(CodecError::Unsupported)
        }

        /// 动态码率占位方法。
        pub fn set_bitrate(&self, _bitrate_bps: u32) -> Result<(), CodecError> {
            Err(CodecError::Unsupported)
        }

        /// 冲刷占位方法。
        pub fn flush(&self) -> Result<(), CodecError> {
            Err(CodecError::Unsupported)
        }

        /// 查询硬件加速占位方法。
        pub fn is_hardware(&self) -> bool {
            false
        }
    }

    /// 非 macOS 平台占位解码器。
    #[derive(Debug)]
    pub struct H264Decoder;

    impl H264Decoder {
        /// 当前平台未实现，固定返回 `Unsupported`。
        pub fn new(
            _on_output: impl FnMut(Result<DecodedFrame, CodecError>) + Send + 'static,
        ) -> Result<Self, CodecError> {
            Err(CodecError::Unsupported)
        }

        /// 解码占位方法。
        pub fn decode(&mut self, _annexb: &[u8], _pts_ns: i64) -> Result<(), CodecError> {
            Err(CodecError::Unsupported)
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub use unsupported::{DecodedFrame, H264Decoder, H264Encoder};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoder_config_rejects_invalid_dimensions() {
        assert!(EncoderConfig::new(0, 1080, 60).validate().is_err());
        assert!(EncoderConfig::new(1920, 0, 60).validate().is_err());
        assert!(EncoderConfig::new(1921, 1080, 60).validate().is_err());
        assert!(EncoderConfig::new(1920, 1081, 60).validate().is_err());
        assert!(EncoderConfig::new(1920, 1080, 0).validate().is_err());
        let cfg = EncoderConfig::new(1920, 1080, 60);
        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.bitrate_bps, 12_441_600);
        assert_eq!(cfg.keyframe_interval, 600);
        assert!(!cfg.require_hardware);
    }
}
