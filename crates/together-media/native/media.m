// SPDX-License-Identifier: GPL-3.0-only

#import <CoreFoundation/CoreFoundation.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#include <mach/mach_time.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>
#include <time.h>

uint64_t together_now_ns(void) {
    return clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
}

uint64_t together_mach_to_ns(uint64_t mach) {
    static mach_timebase_info_data_t timebase = {0, 0};
    if (timebase.denom == 0) {
        mach_timebase_info(&timebase);
    }
    if (timebase.denom == 0) {
        return mach;
    }
    __uint128_t scaled = ((__uint128_t)mach * (__uint128_t)timebase.numer) /
                         (__uint128_t)timebase.denom;
    return (uint64_t)scaled;
}

static bool valid_nv12_dims(uint32_t w, uint32_t h) {
    return w > 0 && h > 0 && (w & 1u) == 0 && (h & 1u) == 0;
}

static NSDictionary *nv12_surface_attrs(void) {
    return @{
        (id)kCVPixelBufferIOSurfacePropertiesKey : @{},
        (id)kCVPixelBufferMetalCompatibilityKey : @YES,
    };
}

void *together_pb_create_nv12(uint32_t w, uint32_t h) {
    if (!valid_nv12_dims(w, h)) {
        return NULL;
    }
    @autoreleasepool {
        CVPixelBufferRef pb = NULL;
        NSDictionary *attrs = nv12_surface_attrs();
        CVReturn status = CVPixelBufferCreate(
            kCFAllocatorDefault, (size_t)w, (size_t)h,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            (__bridge CFDictionaryRef)attrs, &pb);
        if (status != kCVReturnSuccess || pb == NULL) {
            return NULL;
        }
        return (void *)pb;
    }
}

void *together_pb_pool_create(uint32_t w, uint32_t h) {
    if (!valid_nv12_dims(w, h)) {
        return NULL;
    }
    @autoreleasepool {
        NSDictionary *pbAttrs = @{
            (id)kCVPixelBufferWidthKey : @(w),
            (id)kCVPixelBufferHeightKey : @(h),
            (id)kCVPixelBufferPixelFormatTypeKey :
                @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            (id)kCVPixelBufferIOSurfacePropertiesKey : @{},
            (id)kCVPixelBufferMetalCompatibilityKey : @YES,
        };
        CVPixelBufferPoolRef pool = NULL;
        CVReturn status = CVPixelBufferPoolCreate(
            kCFAllocatorDefault, NULL, (__bridge CFDictionaryRef)pbAttrs, &pool);
        if (status != kCVReturnSuccess || pool == NULL) {
            return NULL;
        }
        return (void *)pool;
    }
}

void *together_pb_pool_get(void *pool_ptr) {
    if (pool_ptr == NULL) {
        return NULL;
    }
    CVPixelBufferPoolRef pool = (CVPixelBufferPoolRef)pool_ptr;
    CVPixelBufferRef pb = NULL;
    CVReturn status = CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, pool, &pb);
    if (status != kCVReturnSuccess || pb == NULL) {
        return NULL;
    }
    return (void *)pb;
}

void together_pb_pool_destroy(void *pool_ptr) {
    if (pool_ptr != NULL) {
        CFRelease((CVPixelBufferPoolRef)pool_ptr);
    }
}

void together_pb_fill_pattern(void *pb_ptr, uint64_t frame_index) {
    if (pb_ptr == NULL) {
        return;
    }
    CVPixelBufferRef pb = (CVPixelBufferRef)pb_ptr;
    if (CVPixelBufferLockBaseAddress(pb, 0) != kCVReturnSuccess) {
        return;
    }
    size_t width = CVPixelBufferGetWidth(pb);
    size_t height = CVPixelBufferGetHeight(pb);
    uint8_t *y_base = (uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 0);
    size_t y_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
    if (y_base != NULL) {
        const uint64_t period = 320;
        const uint64_t band = 120;
        const uint64_t phase = (frame_index * 13u) % period;
        const uint8_t bg_luma = (uint8_t)(32u + ((frame_index * 11u) % 64u));
        for (size_t y = 0; y < height; ++y) {
            uint64_t pos = ((uint64_t)y + phase) % period;
            uint8_t luma = (pos < band) ? 210 : bg_luma;
            if ((pos < 6) || (pos >= band - 6 && pos < band)) {
                luma = 235;
            }
            memset(y_base + y * y_stride, luma, width);
        }
    }

    uint8_t *uv_base = (uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 1);
    size_t uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1);
    size_t uv_height = CVPixelBufferGetHeightOfPlane(pb, 1);
    size_t uv_width_bytes = CVPixelBufferGetWidthOfPlane(pb, 1) * 2;
    if (uv_base != NULL) {
        for (size_t y = 0; y < uv_height; ++y) {
            memset(uv_base + y * uv_stride, 128, uv_width_bytes);
        }
    }
    CVPixelBufferUnlockBaseAddress(pb, 0);
}

double together_pb_luma_mean(void *pb_ptr) {
    if (pb_ptr == NULL) {
        return 0.0;
    }
    CVPixelBufferRef pb = (CVPixelBufferRef)pb_ptr;
    if (CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return 0.0;
    }
    size_t width = CVPixelBufferGetWidth(pb);
    size_t height = CVPixelBufferGetHeight(pb);
    const uint8_t *y_base = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 0);
    size_t y_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);

    uint64_t sum = 0;
    uint64_t count = 0;
    if (y_base != NULL) {
        for (size_t y = 0; y < height; ++y) {
            const uint8_t *row = y_base + y * y_stride;
            for (size_t x = 0; x < width; x += 4) {
                sum += row[x];
                ++count;
            }
        }
    }
    CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
    return count > 0 ? ((double)sum / (double)count) : 0.0;
}

uint32_t together_pb_width(void *pb_ptr) {
    if (pb_ptr == NULL) {
        return 0;
    }
    return (uint32_t)CVPixelBufferGetWidth((CVPixelBufferRef)pb_ptr);
}

uint32_t together_pb_height(void *pb_ptr) {
    if (pb_ptr == NULL) {
        return 0;
    }
    return (uint32_t)CVPixelBufferGetHeight((CVPixelBufferRef)pb_ptr);
}

uint32_t together_pb_format(void *pb_ptr) {
    if (pb_ptr == NULL) {
        return 0;
    }
    return (uint32_t)CVPixelBufferGetPixelFormatType((CVPixelBufferRef)pb_ptr);
}
