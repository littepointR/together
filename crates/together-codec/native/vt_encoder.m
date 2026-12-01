// SPDX-License-Identifier: GPL-3.0-only
// Design informed by MiniRTC src/media/video/encode/video_toolbox/video_toolbox_encoder.mm @ eb20825de6b58335d9e5a14981efc252c6749dec; no code copied.

#import <CoreFoundation/CoreFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>

typedef void (*together_enc_cb)(void *ctx, int32_t status, const uint8_t *avcc, size_t len,
                                const uint8_t *sps, size_t sps_len, const uint8_t *pps,
                                size_t pps_len, int32_t keyframe, int64_t pts_ns);

typedef struct TogetherVtEncoder {
    VTCompressionSessionRef session;
    together_enc_cb cb;
    void *ctx;
} TogetherVtEncoder;

static int64_t cmtime_to_ns(CMTime t) {
    if (!CMTIME_IS_VALID(t) || CMTIME_IS_INDEFINITE(t)) {
        return 0;
    }
    CMTime scaled = CMTimeConvertScale(t, 1000000000, kCMTimeRoundingMethod_RoundHalfAwayFromZero);
    return scaled.value;
}

static bool sample_is_keyframe(CMSampleBufferRef sample) {
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, false);
    if (attachments == NULL || CFArrayGetCount(attachments) == 0) {
        return true;
    }
    CFDictionaryRef dict = (CFDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
    if (dict == NULL) {
        return true;
    }
    const void *not_sync = NULL;
    if (CFDictionaryGetValueIfPresent(dict, kCMSampleAttachmentKey_NotSync, &not_sync) &&
        not_sync != NULL && CFGetTypeID(not_sync) == CFBooleanGetTypeID()) {
        return !CFBooleanGetValue((CFBooleanRef)not_sync);
    }
    return true;
}

static void vt_enc_output_cb(void *outputCallbackRefCon, void *sourceFrameRefCon, OSStatus status,
                             VTEncodeInfoFlags infoFlags, CMSampleBufferRef sampleBuffer) {
    (void)sourceFrameRefCon;
    TogetherVtEncoder *enc = (TogetherVtEncoder *)outputCallbackRefCon;
    if (enc == NULL || enc->cb == NULL) {
        return;
    }
    if (status != noErr) {
        enc->cb(enc->ctx, (int32_t)status, NULL, 0, NULL, 0, NULL, 0, 0, 0);
        return;
    }
    if (sampleBuffer == NULL) {
        int32_t err = (infoFlags & kVTEncodeInfo_FrameDropped) ? -12902 : -1;
        enc->cb(enc->ctx, err, NULL, 0, NULL, 0, NULL, 0, 0, 0);
        return;
    }

    int64_t pts_ns = cmtime_to_ns(CMSampleBufferGetPresentationTimeStamp(sampleBuffer));
    int32_t keyframe = sample_is_keyframe(sampleBuffer) ? 1 : 0;

    const uint8_t *sps = NULL;
    size_t sps_len = 0;
    const uint8_t *pps = NULL;
    size_t pps_len = 0;
    if (keyframe) {
        CMFormatDescriptionRef fmt = CMSampleBufferGetFormatDescription(sampleBuffer);
        if (fmt != NULL) {
            int nal_hdr_len = 0;
            size_t count = 0;
            if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, 0, &sps, &sps_len, &count,
                                                                   &nal_hdr_len) != noErr ||
                nal_hdr_len != 4) {
                sps = NULL;
                sps_len = 0;
            }
            if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, 1, &pps, &pps_len, NULL,
                                                                   &nal_hdr_len) != noErr ||
                nal_hdr_len != 4) {
                pps = NULL;
                pps_len = 0;
            }
        }
    }

    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sampleBuffer);
    if (block == NULL) {
        enc->cb(enc->ctx, -1, NULL, 0, NULL, 0, NULL, 0, 0, pts_ns);
        return;
    }

    size_t len_at_offset = 0;
    size_t total_len = 0;
    char *data_ptr = NULL;
    OSStatus blk_st = CMBlockBufferGetDataPointer(block, 0, &len_at_offset, &total_len, &data_ptr);
    if (blk_st != noErr) {
        enc->cb(enc->ctx, (int32_t)blk_st, NULL, 0, NULL, 0, NULL, 0, 0, pts_ns);
        return;
    }

    if (len_at_offset == total_len && data_ptr != NULL) {
        enc->cb(enc->ctx, 0, (const uint8_t *)data_ptr, total_len, sps, sps_len, pps, pps_len,
                keyframe, pts_ns);
        return;
    }

    @autoreleasepool {
        NSMutableData *scratch = [NSMutableData dataWithLength:total_len];
        OSStatus copy_st = CMBlockBufferCopyDataBytes(block, 0, total_len, scratch.mutableBytes);
        if (copy_st != noErr) {
            enc->cb(enc->ctx, (int32_t)copy_st, NULL, 0, NULL, 0, NULL, 0, 0, pts_ns);
            return;
        }
        enc->cb(enc->ctx, 0, (const uint8_t *)scratch.bytes, total_len, sps, sps_len, pps, pps_len,
                keyframe, pts_ns);
    }
}

static void set_int_prop(VTCompressionSessionRef session, CFStringRef key, int64_t val) {
    NSNumber *num = @(val);
    VTSessionSetProperty(session, key, (__bridge CFNumberRef)num);
}

static void apply_bitrate_props(VTCompressionSessionRef session, uint32_t bitrate_bps) {
    set_int_prop(session, kVTCompressionPropertyKey_AverageBitRate, (int64_t)bitrate_bps);
    int64_t peak_bytes_per_sec = (int64_t)(((double)bitrate_bps * 1.5) / 8.0);
    if (peak_bytes_per_sec < 1024) {
        peak_bytes_per_sec = 1024;
    }
    NSArray *limits = @[ @(peak_bytes_per_sec), @(1) ];
    (void)VTSessionSetProperty(session, kVTCompressionPropertyKey_DataRateLimits,
                               (__bridge CFArrayRef)limits);
}

void *together_enc_create(uint32_t w, uint32_t h, uint32_t fps, uint32_t bitrate_bps,
                          uint32_t keyframe_interval, int32_t require_hw,
                          together_enc_cb cb, void *ctx, int32_t *out_status) {
    @autoreleasepool {
        TogetherVtEncoder *enc = (TogetherVtEncoder *)calloc(1, sizeof(TogetherVtEncoder));
        if (enc == NULL) {
            if (out_status != NULL) *out_status = kVTAllocationFailedErr;
            return NULL;
        }
        enc->cb = cb;
        enc->ctx = ctx;

        NSMutableDictionary *spec = [@{
            (id)kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder : @YES,
            (id)kVTVideoEncoderSpecification_EnableLowLatencyRateControl : @YES,
        } mutableCopy];
        if (require_hw != 0) {
            spec[(id)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder] = @YES;
        }

        VTCompressionSessionRef session = NULL;
        OSStatus status = VTCompressionSessionCreate(
            kCFAllocatorDefault, (int32_t)w, (int32_t)h, kCMVideoCodecType_H264,
            (__bridge CFDictionaryRef)spec, NULL, NULL, vt_enc_output_cb, enc, &session);

        if ((status != noErr || session == NULL) && require_hw == 0) {
            [spec removeObjectForKey:(id)kVTVideoEncoderSpecification_EnableLowLatencyRateControl];
            session = NULL;
            status = VTCompressionSessionCreate(
                kCFAllocatorDefault, (int32_t)w, (int32_t)h, kCMVideoCodecType_H264,
                (__bridge CFDictionaryRef)spec, NULL, NULL, vt_enc_output_cb, enc, &session);
        }

        if (status != noErr || session == NULL) {
            if (out_status != NULL) *out_status = (int32_t)(status != noErr ? status : kVTAllocationFailedErr);
            free(enc);
            return NULL;
        }

        VTSessionSetProperty(session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
        VTSessionSetProperty(session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);
        OSStatus prof_st = VTSessionSetProperty(
            session, kVTCompressionPropertyKey_ProfileLevel,
            kVTProfileLevel_H264_ConstrainedHigh_AutoLevel);
        if (prof_st != noErr) {
            VTSessionSetProperty(session, kVTCompressionPropertyKey_ProfileLevel,
                                 kVTProfileLevel_H264_High_AutoLevel);
        }
        set_int_prop(session, kVTCompressionPropertyKey_MaxKeyFrameInterval,
                     (int64_t)keyframe_interval);
        set_int_prop(session, kVTCompressionPropertyKey_ExpectedFrameRate, (int64_t)fps);
        apply_bitrate_props(session, bitrate_bps);
        (void)VTSessionSetProperty(session, kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                                   kCFBooleanTrue);
        set_int_prop(session, kVTCompressionPropertyKey_MaxFrameDelayCount, 0);

        status = VTCompressionSessionPrepareToEncodeFrames(session);
        if (status != noErr) {
            VTCompressionSessionInvalidate(session);
            CFRelease(session);
            if (out_status != NULL) *out_status = (int32_t)status;
            free(enc);
            return NULL;
        }

        enc->session = session;
        if (out_status != NULL) *out_status = 0;
        return (void *)enc;
    }
}

int32_t together_enc_encode(void *enc_ptr, void *pixel_buffer, int64_t pts_ns,
                            int32_t force_keyframe) {
    if (enc_ptr == NULL || pixel_buffer == NULL) {
        return kVTParameterErr;
    }
    TogetherVtEncoder *enc = (TogetherVtEncoder *)enc_ptr;
    @autoreleasepool {
        NSDictionary *frameProps = nil;
        if (force_keyframe != 0) {
            frameProps = @{(id)kVTEncodeFrameOptionKey_ForceKeyFrame : @YES};
        }
        CMTime pts = CMTimeMake(pts_ns, 1000000000);
        OSStatus status = VTCompressionSessionEncodeFrame(
            enc->session, (CVPixelBufferRef)pixel_buffer, pts, kCMTimeInvalid,
            (__bridge CFDictionaryRef)frameProps, NULL, NULL);
        return (int32_t)status;
    }
}

int32_t together_enc_set_bitrate(void *enc_ptr, uint32_t bitrate_bps) {
    if (enc_ptr == NULL) {
        return kVTParameterErr;
    }
    TogetherVtEncoder *enc = (TogetherVtEncoder *)enc_ptr;
    @autoreleasepool {
        OSStatus st = VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_AverageBitRate,
                                           (__bridge CFNumberRef) @(bitrate_bps));
        int64_t peak_bytes_per_sec = (int64_t)(((double)bitrate_bps * 1.5) / 8.0);
        if (peak_bytes_per_sec < 1024) {
            peak_bytes_per_sec = 1024;
        }
        NSArray *limits = @[ @(peak_bytes_per_sec), @(1) ];
        (void)VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_DataRateLimits,
                                   (__bridge CFArrayRef)limits);
        return (int32_t)st;
    }
}

int32_t together_enc_flush(void *enc_ptr) {
    if (enc_ptr == NULL) {
        return kVTParameterErr;
    }
    TogetherVtEncoder *enc = (TogetherVtEncoder *)enc_ptr;
    return (int32_t)VTCompressionSessionCompleteFrames(enc->session, kCMTimeInvalid);
}

int32_t together_enc_is_hardware(void *enc_ptr) {
    if (enc_ptr == NULL) {
        return 0;
    }
    TogetherVtEncoder *enc = (TogetherVtEncoder *)enc_ptr;
    CFBooleanRef using_hw = NULL;
    OSStatus st = VTSessionCopyProperty(
        enc->session, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
        kCFAllocatorDefault, &using_hw);
    if (st == noErr && using_hw != NULL) {
        int32_t result = (CFGetTypeID(using_hw) == CFBooleanGetTypeID() && CFBooleanGetValue(using_hw))
                             ? 1
                             : 0;
        CFRelease(using_hw);
        return result;
    }
    if (using_hw != NULL) {
        CFRelease(using_hw);
    }
    // Apple Silicon low-latency rate control selects the hardware `.rtvc` encoder, which does not
    // expose `UsingHardwareAcceleratedVideoEncoder` (returns kVTPropertyNotSupportedErr / -12900).
    CFTypeRef enc_id = NULL;
    if (VTSessionCopyProperty(enc->session, kVTCompressionPropertyKey_EncoderID, kCFAllocatorDefault,
                              &enc_id) == noErr &&
        enc_id != NULL) {
        int32_t result = 0;
        if (CFGetTypeID(enc_id) == CFStringGetTypeID()) {
            NSString *id_str = (__bridge NSString *)enc_id;
            if ([id_str containsString:@".rtvc"] || [id_str containsString:@".ave"] ||
                [id_str containsString:@".gva"]) {
                result = 1;
            }
        }
        CFRelease(enc_id);
        return result;
    }
    return 0;
}

void together_enc_destroy(void *enc_ptr) {
    if (enc_ptr == NULL) {
        return;
    }
    TogetherVtEncoder *enc = (TogetherVtEncoder *)enc_ptr;
    if (enc->session != NULL) {
        VTCompressionSessionCompleteFrames(enc->session, kCMTimeInvalid);
        VTCompressionSessionInvalidate(enc->session);
        CFRelease(enc->session);
        enc->session = NULL;
    }
    free(enc);
}
