// SPDX-License-Identifier: GPL-3.0-only
// Design informed by MiniRTC src/media/video/encode/wmf/wmf_video_encoder.cpp @ eb20825de6b58335d9e5a14981efc252c6749dec; no code copied.

//! Windows Media Foundation（MFT）低延迟 H.264 硬件/系统编解码后端。

use std::mem::ManuallyDrop;
use std::ptr;

use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaBuffer, IMFSample, IMFTransform, MFCreateMemoryBuffer, MFCreateSample, MFSTARTUP_NOSOCKET,
    MFShutdown, MFStartup, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::core::GUID;

use crate::CodecError;

pub mod decoder;
pub mod encoder;

pub(crate) struct MfSessionGuard;

impl MfSessionGuard {
    pub(crate) fn start() -> Result<Self, CodecError> {
        // SAFETY: 当前线程按多线程套间初始化 COM，随后配对调用 `CoUninitialize`。
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // SAFETY: 初始化 Media Foundation 平台计数（不加载 Winsock），成功则由 `Drop` 配对释放。
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.map_err(|e| CodecError::Os(e.code().0))?;
        Ok(Self)
    }
}

impl Drop for MfSessionGuard {
    fn drop(&mut self) {
        // SAFETY: 与 `MfSessionGuard::start` 中的 `MFStartup` / `CoInitializeEx` 配对释放。
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

pub(crate) const fn pack_u32_pair(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | (low as u64)
}

pub(crate) const fn unpack_u32_pair(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, (packed & 0xFFFF_FFFF) as u32)
}

pub(crate) fn activate_mft(
    category: GUID,
    input: MFT_REGISTER_TYPE_INFO,
    output: MFT_REGISTER_TYPE_INFO,
    require_hardware: bool,
) -> Result<(IMFTransform, bool), CodecError> {
    if let Some(mft) = try_activate_mft(
        category,
        &input,
        &output,
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
    )? {
        return Ok((mft, true));
    }
    if require_hardware {
        return Err(CodecError::Unsupported);
    }
    if let Some(mft) = try_activate_mft(
        category,
        &input,
        &output,
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
    )? {
        return Ok((mft, false));
    }
    Err(CodecError::Unsupported)
}

fn try_activate_mft(
    category: GUID,
    input: &MFT_REGISTER_TYPE_INFO,
    output: &MFT_REGISTER_TYPE_INFO,
    flags: windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG,
) -> Result<Option<IMFTransform>, CodecError> {
    let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: 输出数组由 Media Foundation 分配并在本函数末尾通过 `CoTaskMemFree` 统一释放。
    unsafe { MFTEnumEx(category, flags, Some(input), Some(output), &mut activates, &mut count) }
        .map_err(|e| CodecError::Os(e.code().0))?;

    if activates.is_null() || count == 0 {
        if !activates.is_null() {
            // SAFETY: 空列表指针仍需按 COM 约定归还任务堆。
            unsafe { CoTaskMemFree(Some(activates.cast())) };
        }
        return Ok(None);
    }

    let mut chosen: Option<IMFTransform> = None;
    // SAFETY: `MFTEnumEx` 保证写入了 `count` 个槽位的 `Option<IMFActivate>`。
    let slice = unsafe { std::slice::from_raw_parts_mut(activates, count as usize) };
    for slot in slice.iter_mut() {
        if chosen.is_none()
            && let Some(act) = slot.as_ref()
            // SAFETY: 激活 MFT 实例并按需解锁异步属性。
            && let Ok(mft) = unsafe { act.ActivateObject::<IMFTransform>() }
        {
            // SAFETY: 若为异步 MFT，解锁后方能同步调用 `SetInputType` / `ProcessInput`。
            if let Ok(attrs) = unsafe { mft.GetAttributes() } {
                // SAFETY: 设置 `MF_TRANSFORM_ASYNC_UNLOCK` 为非零以启用异步 MFT。
                let _ = unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) };
            }
            chosen = Some(mft);
        }
        // SAFETY: 逐项释放 `IMFActivate` COM 引用。
        drop(slot.take());
    }
    // SAFETY: 所有元素句柄已释放，归还 `MFTEnumEx` 分配的指针数组。
    unsafe { CoTaskMemFree(Some(activates.cast())) };
    Ok(chosen)
}

pub(crate) fn copy_bytes_to_mf_sample(bytes: &[u8], pts_ns: i64, fps: u32) -> Result<IMFSample, CodecError> {
    let len = u32::try_from(bytes.len()).map_err(|_| CodecError::InvalidConfig("frame too large".into()))?;
    // SAFETY: 创建系统内存缓冲并在锁内精确写入 `len` 字节。
    let buffer: IMFMediaBuffer = unsafe { MFCreateMemoryBuffer(len) }.map_err(|e| CodecError::Os(e.code().0))?;
    let mut dst_ptr = ptr::null_mut();
    let mut max_len = 0u32;
    // SAFETY: `Lock` 返回至少 `max_len >= len` 的可写缓冲指针，随后立即成对 `Unlock`。
    unsafe { buffer.Lock(&mut dst_ptr, Some(&mut max_len), None) }.map_err(|e| CodecError::Os(e.code().0))?;
    if !dst_ptr.is_null() && max_len >= len {
        // SAFETY: `dst_ptr` 在 `Lock..Unlock` 期间独占可写且长度至少为 `len`。
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), dst_ptr, bytes.len()) };
    }
    // SAFETY: 成对解锁并提交有效字节长度。
    unsafe {
        let _ = buffer.Unlock();
        buffer.SetCurrentLength(len).map_err(|e| CodecError::Os(e.code().0))?;
    }

    // SAFETY: 创建样本容器并附加缓冲、时间戳和持续时间（100ns 为单位）。
    let sample: IMFSample = unsafe { MFCreateSample() }.map_err(|e| CodecError::Os(e.code().0))?;
    // SAFETY: `sample` 与 `buffer` 均为刚创建的有效 COM 接口。
    unsafe {
        sample.AddBuffer(&buffer).map_err(|e| CodecError::Os(e.code().0))?;
        let hns = pts_ns / 100;
        let _ = sample.SetSampleTime(hns);
        let dur_hns = 10_000_000i64 / i64::from(fps.max(1));
        let _ = sample.SetSampleDuration(dur_hns);
    }
    Ok(sample)
}

pub(crate) fn read_mf_sample_bytes(sample: &IMFSample) -> Result<Vec<u8>, CodecError> {
    // SAFETY: 合并样本中可能存在的多个缓冲区为单一连续 `IMFMediaBuffer`。
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(|e| CodecError::Os(e.code().0))?;
    let mut ptr = ptr::null_mut();
    let mut cur_len = 0u32;
    // SAFETY: 锁定只读缓冲读取当前长度，保证随后成对 `Unlock`。
    unsafe { buffer.Lock(&mut ptr, None, Some(&mut cur_len)) }.map_err(|e| CodecError::Os(e.code().0))?;
    let bytes = if ptr.is_null() || cur_len == 0 {
        Vec::new()
    } else {
        // SAFETY: `ptr` 在锁持有期内有效覆盖 `cur_len` 字节。
        unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) }.to_vec()
    };
    // SAFETY: 与上方 `Lock` 配对解锁。
    unsafe {
        let _ = buffer.Unlock();
    }
    Ok(bytes)
}

pub(crate) fn drain_mft_output(
    mft: &IMFTransform,
    mut on_sample: impl FnMut(IMFSample, i64) -> Result<(), CodecError>,
) -> Result<bool, CodecError> {
    // SAFETY: 查询输出流是否由 MFT 自行分配样本，或需要调用方预分配样本。
    let stream_info = unsafe { mft.GetOutputStreamInfo(0) }.map_err(|e| CodecError::Os(e.code().0))?;
    let mft_provides_samples =
        (stream_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32)
            != 0;
    let mut stream_changed = false;

    loop {
        let preallocated_sample = if mft_provides_samples {
            None
        } else {
            let alloc_len = stream_info.cbSize.max(1024 * 1024);
            // SAFETY: 按 MFT 报告的输出缓冲最小字节数创建输出样本。
            let buf = unsafe { MFCreateMemoryBuffer(alloc_len) }.map_err(|e| CodecError::Os(e.code().0))?;
            // SAFETY: 同上，封装输出样本。
            let sample = unsafe { MFCreateSample() }.map_err(|e| CodecError::Os(e.code().0))?;
            // SAFETY: `sample` 与 `buf` 均为有效 COM 接口。
            unsafe { sample.AddBuffer(&buf) }.map_err(|e| CodecError::Os(e.code().0))?;
            Some(sample)
        };

        let mut output_buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(preallocated_sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        // SAFETY: 调用 `ProcessOutput` 读取单个可用输出样本并确保释放 `ManuallyDrop` COM 接口。
        let res = unsafe { mft.ProcessOutput(0, &mut output_buffers, &mut status) };
        let out_sample = output_buffers[0].pSample.take();
        let out_events = output_buffers[0].pEvents.take();
        drop(out_events);

        match res {
            Ok(()) => {
                if let Some(sample) = out_sample {
                    // SAFETY: 读取输出样本显示时间戳，缺省回退 0。
                    let hns = unsafe { sample.GetSampleTime() }.unwrap_or(0);
                    on_sample(sample, hns.saturating_mul(100))?;
                }
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
            Err(e) if e.code() == windows::Win32::Media::MediaFoundation::MF_E_TRANSFORM_STREAM_CHANGE => {
                stream_changed = true;
                break;
            }
            Err(e) => return Err(CodecError::Os(e.code().0)),
        }
    }

    Ok(stream_changed)
}
