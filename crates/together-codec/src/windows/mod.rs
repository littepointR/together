// SPDX-License-Identifier: GPL-3.0-only
// Design informed by MiniRTC src/media/video/encode/wmf/wmf_video_encoder.cpp @ eb20825de6b58335d9e5a14981efc252c6749dec; no code copied.

//! Windows Media Foundation（MFT）低延迟 H.264 硬件/系统编解码后端。

use std::mem::ManuallyDrop;
use std::ptr;

use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaBuffer, IMFMediaEventGenerator, IMFSample, IMFTransform, METransformDrainComplete,
    METransformHaveOutput, METransformNeedInput, MF_E_NO_EVENTS_AVAILABLE, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
    MFCreateMemoryBuffer, MFCreateSample, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup, MFT_ENUM_FLAG_ASYNCMFT,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::core::{GUID, Interface};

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

pub(crate) struct ActivatedMft {
    pub(crate) mft: IMFTransform,
    pub(crate) hardware: bool,
    pub(crate) is_async: bool,
}

pub(crate) struct AsyncEventPump {
    event_gen: Option<IMFMediaEventGenerator>,
    need_input: usize,
    have_output: usize,
    drain_complete: bool,
}

impl AsyncEventPump {
    pub(crate) fn new(mft: &IMFTransform, is_async: bool) -> Result<Self, CodecError> {
        let event_gen = if is_async {
            Some(
                mft.cast::<IMFMediaEventGenerator>()
                    .map_err(|e| CodecError::Os(e.code().0))?,
            )
        } else {
            None
        };
        Ok(Self {
            event_gen,
            need_input: 0,
            have_output: 0,
            drain_complete: false,
        })
    }

    pub(crate) fn is_async(&self) -> bool {
        self.event_gen.is_some()
    }

    pub(crate) fn requeue_have_output(&mut self) {
        if self.event_gen.is_some() {
            self.have_output += 1;
        }
    }

    pub(crate) fn pump(&mut self) -> Result<(), CodecError> {
        let Some(event_gen) = self.event_gen.as_ref() else {
            return Ok(());
        };
        loop {
            // SAFETY: 非阻塞排空所有已到达的异步 MFT 事件。
            match unsafe { event_gen.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(ev) => {
                    // SAFETY: `ev` 为有效的 `IMFMediaEvent`。
                    let ev_type = unsafe { ev.GetType() }.map_err(|e| CodecError::Os(e.code().0))?;
                    if ev_type == METransformNeedInput.0 as u32 {
                        self.need_input += 1;
                    } else if ev_type == METransformHaveOutput.0 as u32 {
                        self.have_output += 1;
                    } else if ev_type == METransformDrainComplete.0 as u32 {
                        self.drain_complete = true;
                    }
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                Err(e) => return Err(CodecError::Os(e.code().0)),
            }
        }
        Ok(())
    }

    pub(crate) fn wait_need_input(&mut self, timeout: std::time::Duration) -> Result<bool, CodecError> {
        if !self.is_async() {
            return Ok(true);
        }
        let deadline = std::time::Instant::now() + timeout;
        loop {
            self.pump()?;
            if self.need_input > 0 {
                self.need_input -= 1;
                return Ok(true);
            }
            if std::time::Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    pub(crate) fn consume_have_output(&mut self, timeout: std::time::Duration) -> Result<bool, CodecError> {
        if !self.is_async() {
            return Ok(true);
        }
        let deadline = std::time::Instant::now() + timeout;
        loop {
            self.pump()?;
            if self.have_output > 0 {
                self.have_output -= 1;
                return Ok(true);
            }
            if std::time::Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

pub(crate) fn activate_mft(
    category: GUID,
    input: MFT_REGISTER_TYPE_INFO,
    output: MFT_REGISTER_TYPE_INFO,
    require_hardware: bool,
) -> Result<ActivatedMft, CodecError> {
    if let Some((mft, is_async)) = try_activate_mft(
        category,
        &input,
        &output,
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
    )? {
        return Ok(ActivatedMft {
            mft,
            hardware: true,
            is_async,
        });
    }
    if require_hardware {
        return Err(CodecError::Unsupported);
    }
    activate_sync_mft(category, input, output)
}

pub(crate) fn activate_sync_mft(
    category: GUID,
    input: MFT_REGISTER_TYPE_INFO,
    output: MFT_REGISTER_TYPE_INFO,
) -> Result<ActivatedMft, CodecError> {
    if let Some((mft, is_async)) = try_activate_mft(
        category,
        &input,
        &output,
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
    )? {
        return Ok(ActivatedMft {
            mft,
            hardware: false,
            is_async,
        });
    }
    if let Some((mft, is_async)) = try_activate_mft(
        category,
        &input,
        &output,
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
    )? {
        return Ok(ActivatedMft {
            mft,
            hardware: false,
            is_async,
        });
    }
    Err(CodecError::Unsupported)
}

fn try_activate_mft(
    category: GUID,
    input: &MFT_REGISTER_TYPE_INFO,
    output: &MFT_REGISTER_TYPE_INFO,
    flags: windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG,
) -> Result<Option<(IMFTransform, bool)>, CodecError> {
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

    let mut chosen: Option<(IMFTransform, bool)> = None;
    // SAFETY: `MFTEnumEx` 保证写入了 `count` 个槽位的 `Option<IMFActivate>`。
    let slice = unsafe { std::slice::from_raw_parts_mut(activates, count as usize) };
    for slot in slice.iter_mut() {
        if chosen.is_none()
            && let Some(act) = slot.as_ref()
            // SAFETY: 激活 MFT 实例并仅在声明为异步 MFT 时解锁。
            && let Ok(mft) = unsafe { act.ActivateObject::<IMFTransform>() }
        {
            let mut is_async = false;
            // SAFETY: 检查 `MF_TRANSFORM_ASYNC`；仅异步 MFT 需要写入 `MF_TRANSFORM_ASYNC_UNLOCK`。
            if let Ok(attrs) = unsafe { mft.GetAttributes() } {
                is_async = unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0;
                if is_async {
                    let _ = unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) };
                }
            }
            chosen = Some((mft, is_async));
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
    async_events: Option<&mut AsyncEventPump>,
    mut on_sample: impl FnMut(IMFSample, i64) -> Result<(), CodecError>,
) -> Result<bool, CodecError> {
    // SAFETY: 查询输出流是否由 MFT 自行分配样本，或需要调用方预分配样本。
    let stream_info = unsafe { mft.GetOutputStreamInfo(0) }.map_err(|e| CodecError::Os(e.code().0))?;
    let mft_provides_samples = (stream_info.dwFlags
        & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32)
        != 0;
    let mut stream_changed = false;
    let mut async_events = async_events;
    let mut first_wait = std::time::Duration::from_millis(25);

    loop {
        if let Some(ev) = async_events.as_deref_mut()
            && ev.is_async()
        {
            if !ev.consume_have_output(first_wait)? {
                break;
            }
            first_wait = std::time::Duration::from_millis(2);
        }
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
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                stream_changed = true;
                break;
            }
            Err(e) => return Err(CodecError::Os(e.code().0)),
        }
    }

    Ok(stream_changed)
}
