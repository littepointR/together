// SPDX-License-Identifier: GPL-3.0-only

//! Pure Rust H.264 Annex-B <-> AVCC 码流工具函数。

use thiserror::Error;

/// H.264 码流解析或封包错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum H264Error {
    /// AVCC NAL 长度字段不足 4 字节。
    #[error("truncated AVCC NAL length header")]
    TruncatedLength,
    /// AVCC 载荷长度超过剩余切片边界。
    #[error("truncated AVCC NAL payload: expected {expected} bytes, available {available}")]
    TruncatedNal { expected: usize, available: usize },
    /// 无效的 NAL 单元长度（如 0 或超出 u32 上限）。
    #[error("invalid NAL length: {0}")]
    InvalidNalLength(usize),
}

/// 从 Annex-B 字节流拆出不含起始码的 NAL 切片（兼容 3 字节与 4 字节起始码）。
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let len = data.len();
    let mut i = 0;
    let mut nal_start: Option<usize> = None;

    while i < len {
        let sc_len = if i + 3 < len && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1 {
            4
        } else if i + 2 < len && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else {
            0
        };

        if sc_len > 0 {
            if let Some(start) = nal_start
                && i > start
            {
                nals.push(&data[start..i]);
            }
            i += sc_len;
            nal_start = Some(i);
        } else {
            i += 1;
        }
    }

    if let Some(start) = nal_start
        && len > start
    {
        nals.push(&data[start..len]);
    }

    nals
}

/// 返回 H.264 NAL 类型（低 5 位），空切片返回 0。
pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| b & 0x1f)
}

/// 将若干不含起始码的 NAL 单元封装为 4 字节大端长度前缀的 AVCC 载荷。
pub fn nals_to_avcc(nals: &[&[u8]]) -> Vec<u8> {
    let total: usize = nals.iter().filter(|n| !n.is_empty()).map(|n| 4 + n.len()).sum();
    let mut out = Vec::with_capacity(total);
    for nal in nals {
        if nal.is_empty() {
            continue;
        }
        let Ok(n) = u32::try_from(nal.len()) else {
            continue;
        };
        out.extend_from_slice(&n.to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

/// 将 4 字节大端长度前缀的 AVCC 载荷追加转换为 Annex-B 码流。
pub fn avcc_to_annexb(avcc: &[u8], out: &mut Vec<u8>) -> Result<(), H264Error> {
    let mut pos = 0;
    while pos < avcc.len() {
        if avcc.len() - pos < 4 {
            return Err(H264Error::TruncatedLength);
        }
        let nal_len = u32::from_be_bytes([avcc[pos], avcc[pos + 1], avcc[pos + 2], avcc[pos + 3]]) as usize;
        pos += 4;
        if nal_len == 0 {
            return Err(H264Error::InvalidNalLength(0));
        }
        let available = avcc.len() - pos;
        if nal_len > available {
            return Err(H264Error::TruncatedNal {
                expected: nal_len,
                available,
            });
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&avcc[pos..pos + nal_len]);
        pos += nal_len;
    }
    Ok(())
}

/// 从 NAL 切片列表中提取 SPS (type 7) 与 PPS (type 8)。
pub fn find_parameter_sets<'a>(nals: &[&'a [u8]]) -> (Option<&'a [u8]>, Option<&'a [u8]>) {
    let mut sps = None;
    let mut pps = None;
    for &nal in nals {
        match nal_type(nal) {
            7 => sps = Some(nal),
            8 => pps = Some(nal),
            _ => {}
        }
    }
    (sps, pps)
}

/// 判断 NAL 切片列表中是否包含 IDR 图像单元 (type 5)。
pub fn contains_idr(nals: &[&[u8]]) -> bool {
    nals.iter().any(|n| nal_type(n) == 5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_handles_empty_and_mixed_start_codes() {
        assert!(split_annexb(&[]).is_empty());
        assert!(split_annexb(&[1, 2, 3]).is_empty());

        let stream = [
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, // 4-byte SPS
            0, 0, 1, 0x68, 0xce, 0x3c, 0x80, // 3-byte PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, // 4-byte IDR
            0, 0, 1, 0x41, 0x9a, // 3-byte P-frame
        ];
        let nals = split_annexb(&stream);
        assert_eq!(nals.len(), 4);
        assert_eq!(nal_type(nals[0]), 7);
        assert_eq!(nal_type(nals[1]), 8);
        assert_eq!(nal_type(nals[2]), 5);
        assert_eq!(nal_type(nals[3]), 1);
        assert_eq!(nals[0], &[0x67, 0x42, 0x00, 0x1e]);
        assert_eq!(nals[1], &[0x68, 0xce, 0x3c, 0x80]);

        let (sps, pps) = find_parameter_sets(&nals);
        assert_eq!(sps, Some(&[0x67, 0x42, 0x00, 0x1e][..]));
        assert_eq!(pps, Some(&[0x68, 0xce, 0x3c, 0x80][..]));
        assert!(contains_idr(&nals));
    }

    #[test]
    fn avcc_annexb_roundtrip_and_truncation_errors() {
        let sps: &[u8] = &[0x67, 0x64, 0x00, 0x28];
        let pps: &[u8] = &[0x68, 0xee, 0x3c, 0xb0];
        let idr: &[u8] = &[0x65, 0x88, 0x80, 0x20, 0x11];

        let avcc = nals_to_avcc(&[sps, pps, idr]);
        let mut annexb = Vec::new();
        avcc_to_annexb(&avcc, &mut annexb).expect("convert back to Annex-B");
        let parsed = split_annexb(&annexb);
        assert_eq!(parsed, vec![sps, pps, idr]);

        let mut bad = Vec::new();
        assert_eq!(avcc_to_annexb(&[0, 0, 1], &mut bad), Err(H264Error::TruncatedLength));
        assert_eq!(
            avcc_to_annexb(&[0, 0, 0, 5, 0x65, 0x01], &mut bad),
            Err(H264Error::TruncatedNal {
                expected: 5,
                available: 2,
            })
        );
        assert_eq!(
            avcc_to_annexb(&[0, 0, 0, 0], &mut bad),
            Err(H264Error::InvalidNalLength(0))
        );
    }
}
