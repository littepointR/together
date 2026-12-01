// SPDX-License-Identifier: GPL-3.0-only
#![cfg(target_os = "macos")]

use std::sync::{Arc, Mutex};

use together_codec::h264::{nal_type, split_annexb};
use together_codec::{CodecError, DecodedFrame, EncoderConfig, H264Decoder, H264Encoder};
use together_media::{EncodedFrame, PixelBufferPool};

fn encode_synthetic_sequence(
    width: u32,
    height: u32,
    count: usize,
    force_idr_at: Option<usize>,
) -> (Vec<EncodedFrame>, Vec<f64>, bool) {
    let pool = PixelBufferPool::new(width, height).expect("create pool");
    let encoded = Arc::new(Mutex::new(Vec::<EncodedFrame>::with_capacity(count)));
    let enc_out = Arc::clone(&encoded);

    let cfg = EncoderConfig::new(width, height, 60);
    let encoder = H264Encoder::new(cfg, move |res| {
        let frame = res.expect("encoder output ok");
        enc_out.lock().unwrap().push(frame);
    })
    .expect("create H264Encoder");
    let hw = encoder.is_hardware();
    eprintln!("H264Encoder {width}x{height} is_hardware(before)={hw}");

    let mut source_luma = Vec::with_capacity(count);
    for i in 0..count {
        let pb = pool.get().expect("pool get");
        pb.fill_test_pattern(i as u64);
        source_luma.push(pb.luma_mean());
        let pts_ns = (i as i64) * 16_666_667;
        let force = force_idr_at == Some(i);
        encoder.encode(&pb, pts_ns, force).expect("encode call");
    }
    encoder.flush().expect("encoder flush");
    eprintln!(
        "H264Encoder {width}x{height} is_hardware(after)={}",
        encoder.is_hardware()
    );
    let frames = encoded.lock().unwrap().clone();
    (frames, source_luma, hw)
}

#[test]
fn roundtrip_1080p_120_frames_and_luma_check() {
    let (encoded, source_luma, _hw) = encode_synthetic_sequence(1920, 1080, 120, Some(60));
    assert_eq!(encoded.len(), 120);

    assert!(encoded[0].keyframe);
    let nals0 = split_annexb(&encoded[0].data);
    let types0: Vec<u8> = nals0.into_iter().map(nal_type).collect();
    assert!(types0.contains(&7), "missing SPS in frame 0: {types0:?}");
    assert!(types0.contains(&8), "missing PPS in frame 0: {types0:?}");
    assert!(types0.contains(&5), "missing IDR in frame 0: {types0:?}");

    for w in encoded.windows(2) {
        assert!(
            w[1].pts_ns > w[0].pts_ns,
            "PTS not strictly increasing: {} -> {}",
            w[0].pts_ns,
            w[1].pts_ns
        );
    }
    assert!(encoded[60].keyframe, "frame 60 forced keyframe");

    let decoded = Arc::new(Mutex::new(Vec::<DecodedFrame>::with_capacity(120)));
    let dec_out = Arc::clone(&decoded);
    let mut decoder = H264Decoder::new(move |res| {
        let frame = res.expect("decoder output ok");
        dec_out.lock().unwrap().push(frame);
    })
    .expect("create H264Decoder");

    for frame in &encoded {
        decoder.decode(&frame.data, frame.pts_ns).expect("decode call");
    }

    let dec_frames = decoded.lock().unwrap();
    assert_eq!(dec_frames.len(), 120);
    for idx in [0usize, 30, 60, 119] {
        let df = &dec_frames[idx];
        assert_eq!(df.buffer.width(), 1920);
        assert_eq!(df.buffer.height(), 1080);
        let diff = (df.buffer.luma_mean() - source_luma[idx]).abs();
        assert!(
            diff <= 4.0,
            "frame {idx} luma drift too large: src={} dec={} diff={diff}",
            source_luma[idx],
            df.buffer.luma_mean()
        );
    }
}

#[test]
fn roundtrip_2560x1664_30_frames() {
    let (encoded, _src, _hw) = encode_synthetic_sequence(2560, 1664, 30, None);
    assert_eq!(encoded.len(), 30);

    let decoded = Arc::new(Mutex::new(Vec::<DecodedFrame>::with_capacity(30)));
    let dec_out = Arc::clone(&decoded);
    let mut decoder = H264Decoder::new(move |res| {
        dec_out.lock().unwrap().push(res.expect("decode ok"));
    })
    .expect("create decoder");

    for frame in &encoded {
        decoder.decode(&frame.data, frame.pts_ns).expect("decode call");
    }
    let dec_frames = decoded.lock().unwrap();
    assert_eq!(dec_frames.len(), 30);
    for df in dec_frames.iter() {
        assert_eq!(df.buffer.width(), 2560);
        assert_eq!(df.buffer.height(), 1664);
    }
}

#[test]
fn decoder_requires_keyframe_first() {
    let (encoded, _src, _hw) = encode_synthetic_sequence(1280, 720, 5, None);
    assert!(!encoded[1].keyframe);
    let mut decoder = H264Decoder::new(|_| {}).expect("create decoder");
    let err = decoder
        .decode(&encoded[1].data, encoded[1].pts_ns)
        .expect_err("non-keyframe first must fail");
    assert_eq!(err, CodecError::NeedKeyframe);
}

#[test]
fn decoder_handles_resolution_switch() {
    let (enc_720, _, _) = encode_synthetic_sequence(1280, 720, 5, None);
    let (enc_1080, _, _) = encode_synthetic_sequence(1920, 1080, 5, None);

    let dims = Arc::new(Mutex::new(Vec::<(u32, u32)>::new()));
    let dims_out = Arc::clone(&dims);
    let mut decoder = H264Decoder::new(move |res| {
        let df = res.expect("decode ok");
        dims_out.lock().unwrap().push((df.buffer.width(), df.buffer.height()));
    })
    .expect("create decoder");

    for f in &enc_720 {
        decoder.decode(&f.data, f.pts_ns).expect("decode 720p");
    }
    for f in &enc_1080 {
        decoder.decode(&f.data, f.pts_ns).expect("decode 1080p");
    }

    let dims = dims.lock().unwrap();
    assert_eq!(dims.len(), 10);
    for &(w, h) in &dims[..5] {
        assert_eq!((w, h), (1280, 720));
    }
    for &(w, h) in &dims[5..] {
        assert_eq!((w, h), (1920, 1080));
    }
}
