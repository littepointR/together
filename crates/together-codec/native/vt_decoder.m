// SPDX-License-Identifier: GPL-3.0-only
// Design informed by MiniRTC src/media/video/decode/video_toolbox/video_toolbox_decoder.mm @ eb20825de6b58335d9e5a14981efc252c6749dec; no code copied.

#import <CoreFoundation/CoreFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>
#include <stdint.h>
#include <stdlib.h>

typedef void (*together_dec_cb)(void *ctx, int32_t status, void *pixel_buffer, int64_t pts_ns);

typedef struct TogetherVtDecoder {
    VTDecompressionSessionRef session;
    CMVideoFormatDescriptionRef fmt;
    together_dec_cb cb;
    void *ctx;
} TogetherVtDecoder;

static int64_t dec_cmtime_to_ns(CMTime t) {
    if (!CMTIME_IS_VALID(t) || CMTIME_IS_INDEFINITE(t)) {
        return 0;
    }
    CMTime scaled = CMTimeConvertScale(t, 1000000000, kCMTimeRoundingMethod_RoundHalfAwayFromZero);
    return scaled.value;
}

static void vt_dec_output_cb(void *decompressionOutputRefCon, void *sourceFrameRefCon,
                             OSStatus status, VTDecodeInfoFlags infoFlags,
                             CVImageBufferRef imageBuffer, CMTime presentationTimeStamp,
                             CMTime presentationDuration) {
    (void)sourceFrameRefCon;
    (void)infoFlags;
    (void)presentationDuration;
    TogetherVtDecoder *dec = (TogetherVtDecoder *)decompressionOutputRefCon;
    if (dec == NULL || dec->cb == NULL) {
        return;
    }
    int64_t pts_ns = dec_cmtime_to_ns(presentationTimeStamp);
    if (status != noErr || imageBuffer == NULL) {
        int32_t err = status != noErr ? (int32_t)status : -1;
        dec->cb(dec->ctx, err, NULL, pts_ns);
        return;
    }
    dec->cb(dec->ctx, 0, (void *)imageBuffer, pts_ns);
}

void *together_dec_create(const uint8_t *sps, size_t sps_len, const uint8_t *pps, size_t pps_len,
                          together_dec_cb cb, void *ctx, int32_t *out_status) {
    if (sps == NULL || sps_len == 0 || pps == NULL || pps_len == 0) {
        if (out_status != NULL) *out_status = kVTParameterErr;
        return NULL;
    }
    @autoreleasepool {
        TogetherVtDecoder *dec = (TogetherVtDecoder *)calloc(1, sizeof(TogetherVtDecoder));
        if (dec == NULL) {
            if (out_status != NULL) *out_status = kVTAllocationFailedErr;
            return NULL;
        }
        dec->cb = cb;
        dec->ctx = ctx;

        const uint8_t *const ptrs[2] = { sps, pps };
        const size_t sizes[2] = { sps_len, pps_len };
        CMVideoFormatDescriptionRef fmt = NULL;
        OSStatus status = CMVideoFormatDescriptionCreateFromH264ParameterSets(
            kCFAllocatorDefault, 2, ptrs, sizes, 4, &fmt);
        if (status != noErr || fmt == NULL) {
            if (out_status != NULL) *out_status = (int32_t)(status != noErr ? status : kVTParameterErr);
            free(dec);
            return NULL;
        }

        NSDictionary *dstAttrs = @{
            (id)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            (id)kCVPixelBufferIOSurfacePropertiesKey : @{},
            (id)kCVPixelBufferMetalCompatibilityKey : @YES,
        };
        VTDecompressionOutputCallbackRecord cbRec = {
            .decompressionOutputCallback = vt_dec_output_cb,
            .decompressionOutputRefCon = dec,
        };
        VTDecompressionSessionRef session = NULL;
        status = VTDecompressionSessionCreate(
            kCFAllocatorDefault, fmt, NULL, (__bridge CFDictionaryRef)dstAttrs, &cbRec, &session);
        if (status != noErr || session == NULL) {
            CFRelease(fmt);
            if (out_status != NULL) *out_status = (int32_t)(status != noErr ? status : kVTAllocationFailedErr);
            free(dec);
            return NULL;
        }

        VTSessionSetProperty(session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
        dec->fmt = fmt;
        dec->session = session;
        if (out_status != NULL) *out_status = 0;
        return (void *)dec;
    }
}

int32_t together_dec_decode(void *dec_ptr, const uint8_t *avcc, size_t len, int64_t pts_ns) {
    if (dec_ptr == NULL || avcc == NULL || len == 0) {
        return kVTParameterErr;
    }
    TogetherVtDecoder *dec = (TogetherVtDecoder *)dec_ptr;

    CMBlockBufferRef block = NULL;
    OSStatus status = CMBlockBufferCreateWithMemoryBlock(
        kCFAllocatorDefault, NULL, len, kCFAllocatorDefault, NULL, 0, len,
        kCMBlockBufferAssureMemoryNowFlag, &block);
    if (status != noErr || block == NULL) {
        return (int32_t)(status != noErr ? status : kVTAllocationFailedErr);
    }

    status = CMBlockBufferReplaceDataBytes(avcc, block, 0, len);
    if (status != noErr) {
        CFRelease(block);
        return (int32_t)status;
    }

    CMSampleTimingInfo timing = {
        .duration = kCMTimeInvalid,
        .presentationTimeStamp = CMTimeMake(pts_ns, 1000000000),
        .decodeTimeStamp = kCMTimeInvalid,
    };
    CMSampleBufferRef sample = NULL;
    status = CMSampleBufferCreateReady(kCFAllocatorDefault, block, dec->fmt, 1, 1, &timing, 1,
                                       &len, &sample);
    CFRelease(block);
    if (status != noErr || sample == NULL) {
        return (int32_t)(status != noErr ? status : kVTParameterErr);
    }

    status = VTDecompressionSessionDecodeFrame(dec->session, sample, 0, NULL, NULL);
    CFRelease(sample);
    if (status != noErr) {
        return (int32_t)status;
    }
    status = VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
    return (int32_t)status;
}

void together_dec_destroy(void *dec_ptr) {
    if (dec_ptr == NULL) {
        return;
    }
    TogetherVtDecoder *dec = (TogetherVtDecoder *)dec_ptr;
    if (dec->session != NULL) {
        VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
        VTDecompressionSessionInvalidate(dec->session);
        CFRelease(dec->session);
        dec->session = NULL;
    }
    if (dec->fmt != NULL) {
        CFRelease(dec->fmt);
        dec->fmt = NULL;
    }
    free(dec);
}
