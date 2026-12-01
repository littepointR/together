// SPDX-License-Identifier: GPL-3.0-only
// Design informed by CrossDesk apps/desktop/src/platform/macos/screen_capturer/screen_capturer_sck_impl.mm @ cc2ca42098e8746444861beabdebfde8bba3d542; no code copied.

#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#include <math.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

extern uint64_t together_mach_to_ns(uint64_t mach);

typedef void (*together_cap_frame_cb)(void *ctx, void *pixel_buffer, uint64_t display_time_ns,
                                      uint32_t w, uint32_t h);
typedef void (*together_cap_stopped_cb)(void *ctx, int32_t code, const char *msg);

typedef struct TogetherSckSession TogetherSckSession;

@interface TogetherSckDelegate : NSObject <SCStreamOutput, SCStreamDelegate>
@property(nonatomic, assign) TogetherSckSession *session;
@end

struct TogetherSckSession {
    SCStream *__strong stream;
    TogetherSckDelegate *__strong delegate;
    dispatch_queue_t queue;
    together_cap_frame_cb frame_cb;
    together_cap_stopped_cb stopped_cb;
    void *ctx;
    atomic_bool stopping;
};

@implementation TogetherSckDelegate

- (void)stream:(SCStream *)stream
    didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
                   ofType:(SCStreamOutputType)type {
    (void)stream;
    if (type != SCStreamOutputTypeScreen || sampleBuffer == NULL || !CMSampleBufferIsValid(sampleBuffer)) {
        return;
    }
    TogetherSckSession *s = self.session;
    if (s == NULL || atomic_load_explicit(&s->stopping, memory_order_acquire)) {
        return;
    }

    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
    if (attachments == NULL || CFArrayGetCount(attachments) == 0) {
        return;
    }
    NSDictionary *info = (__bridge NSDictionary *)CFArrayGetValueAtIndex(attachments, 0);
    NSNumber *status = info[SCStreamFrameInfoStatus];
    if (status == nil || (SCFrameStatus)[status integerValue] != SCFrameStatusComplete) {
        return;
    }

    CVImageBufferRef img = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (img == NULL) {
        return;
    }

    uint64_t display_ns = 0;
    NSNumber *display_mach = info[SCStreamFrameInfoDisplayTime];
    if (display_mach != nil) {
        display_ns = together_mach_to_ns([display_mach unsignedLongLongValue]);
    }
    uint32_t w = (uint32_t)CVPixelBufferGetWidth(img);
    uint32_t h = (uint32_t)CVPixelBufferGetHeight(img);
    if (s->frame_cb != NULL && !atomic_load_explicit(&s->stopping, memory_order_acquire)) {
        s->frame_cb(s->ctx, (void *)img, display_ns, w, h);
    }
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    (void)stream;
    TogetherSckSession *s = self.session;
    if (s == NULL || atomic_load_explicit(&s->stopping, memory_order_acquire)) {
        return;
    }
    if (s->stopped_cb != NULL) {
        const char *msg = error != nil ? error.localizedDescription.UTF8String : NULL;
        int32_t code = error != nil ? (int32_t)error.code : 0;
        s->stopped_cb(s->ctx, code, msg);
    }
}

@end

static void copy_err(char *buf, size_t len, const char *msg) {
    if (buf == NULL || len == 0) {
        return;
    }
    if (msg == NULL) {
        buf[0] = '\0';
        return;
    }
    snprintf(buf, len, "%s", msg);
}

int32_t together_cap_preflight(void) {
    return CGPreflightScreenCaptureAccess() ? 1 : 0;
}

int32_t together_cap_request(void) {
    return CGRequestScreenCaptureAccess() ? 1 : 0;
}

uint32_t together_cap_list_displays(uint32_t *ids, uint32_t max) {
    uint32_t count = 0;
    if (ids == NULL || max == 0) {
        CGError err = CGGetActiveDisplayList(0, NULL, &count);
        return err == kCGErrorSuccess ? count : 0;
    }
    CGDirectDisplayID *cg_ids = (CGDirectDisplayID *)calloc(max, sizeof(CGDirectDisplayID));
    if (cg_ids == NULL) {
        return 0;
    }
    CGError err = CGGetActiveDisplayList(max, cg_ids, &count);
    if (err == kCGErrorSuccess) {
        for (uint32_t i = 0; i < count; ++i) {
            ids[i] = (uint32_t)cg_ids[i];
        }
    } else {
        count = 0;
    }
    free(cg_ids);
    return count;
}

int32_t together_cap_display_info(uint32_t id, uint32_t *px_w, uint32_t *px_h, uint32_t *pt_w,
                                  uint32_t *pt_h, int32_t *is_main) {
    CGDirectDisplayID did = (CGDirectDisplayID)id;
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(did);
    if (mode == NULL) {
        return -1;
    }
    size_t pw = CGDisplayModeGetPixelWidth(mode);
    size_t ph = CGDisplayModeGetPixelHeight(mode);
    CGDisplayModeRelease(mode);

    CGRect bounds = CGDisplayBounds(did);
    if (px_w != NULL) *px_w = (uint32_t)pw;
    if (px_h != NULL) *px_h = (uint32_t)ph;
    if (pt_w != NULL) *pt_w = (uint32_t)llround(bounds.size.width);
    if (pt_h != NULL) *pt_h = (uint32_t)llround(bounds.size.height);
    if (is_main != NULL) *is_main = (did == CGMainDisplayID()) ? 1 : 0;
    return 0;
}

void *together_cap_start(uint32_t display_id, uint32_t window_id, uint32_t w, uint32_t h, uint32_t fps,
                         uint32_t queue_depth, int32_t show_cursor, int32_t exclude_self,
                         together_cap_frame_cb frame_cb, together_cap_stopped_cb stopped_cb,
                         void *ctx, int32_t *out_code, char *err, size_t err_len) {
    if (!CGPreflightScreenCaptureAccess()) {
        if (out_code != NULL) *out_code = 1;
        copy_err(err, err_len, "Screen Recording permission is not granted");
        return NULL;
    }

    @autoreleasepool {
        CGDirectDisplayID target_id =
            (display_id != 0) ? (CGDirectDisplayID)display_id : CGMainDisplayID();

        __block SCShareableContent *shared = nil;
        __block NSError *content_err = nil;
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        [SCShareableContent
            getShareableContentExcludingDesktopWindows:NO
                                   onScreenWindowsOnly:YES
                                     completionHandler:^(SCShareableContent *content, NSError *error) {
                                         shared = content;
                                         content_err = error;
                                         dispatch_semaphore_signal(sem);
                                     }];
        if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 5LL * NSEC_PER_SEC)) != 0) {
            if (out_code != NULL) *out_code = 2;
            copy_err(err, err_len, "timed out querying SCShareableContent");
            return NULL;
        }
        if (content_err != nil || shared == nil) {
            if (out_code != NULL) *out_code = 4;
            copy_err(err, err_len,
                     content_err != nil ? content_err.localizedDescription.UTF8String
                                        : "SCShareableContent returned nil");
            return NULL;
        }

        SCDisplay *target_display = nil;
        SCWindow *target_window = nil;
        if (window_id != 0) {
            for (SCWindow *win in shared.windows) {
                if ((uint32_t)win.windowID == window_id) {
                    target_window = win;
                    break;
                }
            }
            if (target_window == nil) {
                if (out_code != NULL) *out_code = 5;
                copy_err(err, err_len, "requested window not found in SCShareableContent");
                return NULL;
            }
        } else {
            for (SCDisplay *d in shared.displays) {
                if (d.displayID == target_id) {
                    target_display = d;
                    break;
                }
            }
            if (target_display == nil) {
                if (out_code != NULL) *out_code = 3;
                copy_err(err, err_len, "requested display not found in SCShareableContent");
                return NULL;
            }
        }

        SCContentFilter *filter = nil;
        if (target_window != nil) {
            filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:target_window];
        } else {
            NSMutableArray<SCRunningApplication *> *excluded = [NSMutableArray array];
            if (exclude_self != 0) {
                pid_t self_pid = getpid();
                for (SCRunningApplication *app in shared.applications) {
                    if (app.processID == self_pid) {
                        [excluded addObject:app];
                    }
                }
            }

            filter = [[SCContentFilter alloc] initWithDisplay:target_display
                                          excludingApplications:excluded
                                               exceptingWindows:@[]];
        }

        uint32_t out_w = w;
        uint32_t out_h = h;
        if (out_w == 0 || out_h == 0) {
            if (target_window != nil) {
                CGRect wf = target_window.frame;
                out_w = (uint32_t)llround(wf.size.width * 2.0);
                out_h = (uint32_t)llround(wf.size.height * 2.0);
            } else {
                uint32_t px_w = 0;
                uint32_t px_h = 0;
                if (together_cap_display_info((uint32_t)target_id, &px_w, &px_h, NULL, NULL, NULL) == 0 &&
                    px_w > 0 && px_h > 0) {
                    out_w = px_w;
                    out_h = px_h;
                } else {
                    out_w = (uint32_t)target_display.width;
                    out_h = (uint32_t)target_display.height;
                }
            }
        }
        out_w &= ~1u;
        out_h &= ~1u;
        if (out_w == 0 || out_h == 0) {
            if (out_code != NULL) *out_code = 4;
            copy_err(err, err_len, "invalid display capture dimensions");
            return NULL;
        }

        uint32_t clamped_qd = queue_depth;
        if (clamped_qd < 3) clamped_qd = 3;
        if (clamped_qd > 8) clamped_qd = 8;
        int32_t target_fps = (int32_t)(fps > 0 ? fps : 60);

        SCStreamConfiguration *cfg = [[SCStreamConfiguration alloc] init];
        cfg.width = (size_t)out_w;
        cfg.height = (size_t)out_h;
        cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
        cfg.minimumFrameInterval = CMTimeMake(1, target_fps);
        cfg.queueDepth = (NSInteger)clamped_qd;
        cfg.showsCursor = (show_cursor != 0);
        cfg.captureResolution = SCCaptureResolutionBest;

        TogetherSckSession *session = (TogetherSckSession *)calloc(1, sizeof(TogetherSckSession));
        if (session == NULL) {
            if (out_code != NULL) *out_code = 4;
            copy_err(err, err_len, "out of memory allocating capture session");
            return NULL;
        }
        atomic_init(&session->stopping, false);
        session->frame_cb = frame_cb;
        session->stopped_cb = stopped_cb;
        session->ctx = ctx;

        dispatch_queue_attr_t attr = dispatch_queue_attr_make_with_qos_class(
            DISPATCH_QUEUE_SERIAL, QOS_CLASS_USER_INTERACTIVE, 0);
        dispatch_queue_t queue = dispatch_queue_create("io.github.littepointr.together.capture", attr);

        TogetherSckDelegate *delegate = [[TogetherSckDelegate alloc] init];
        delegate.session = session;

        SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:delegate];
        NSError *add_err = nil;
        if (![stream addStreamOutput:delegate
                                type:SCStreamOutputTypeScreen
                  sampleHandlerQueue:queue
                               error:&add_err]) {
            delegate.session = nil;
            if (out_code != NULL) *out_code = 4;
            copy_err(err, err_len,
                     add_err != nil ? add_err.localizedDescription.UTF8String
                                    : "addStreamOutput failed");
            free(session);
            return NULL;
        }

        session->stream = stream;
        session->delegate = delegate;
        session->queue = queue;

        __block NSError *start_err = nil;
        dispatch_semaphore_t start_sem = dispatch_semaphore_create(0);
        [stream startCaptureWithCompletionHandler:^(NSError *error) {
            start_err = error;
            dispatch_semaphore_signal(start_sem);
        }];
        if (dispatch_semaphore_wait(start_sem, dispatch_time(DISPATCH_TIME_NOW, 5LL * NSEC_PER_SEC)) != 0) {
            atomic_store_explicit(&session->stopping, true, memory_order_release);
            [stream removeStreamOutput:delegate type:SCStreamOutputTypeScreen error:nil];
            dispatch_sync(queue, ^{});
            delegate.session = nil;
            session->stream = nil;
            session->delegate = nil;
            session->queue = nil;
            if (out_code != NULL) *out_code = 2;
            copy_err(err, err_len, "timed out starting SCStream capture");
            free(session);
            return NULL;
        }
        if (start_err != nil) {
            atomic_store_explicit(&session->stopping, true, memory_order_release);
            [stream removeStreamOutput:delegate type:SCStreamOutputTypeScreen error:nil];
            dispatch_sync(queue, ^{});
            delegate.session = nil;
            session->stream = nil;
            session->delegate = nil;
            session->queue = nil;
            if (out_code != NULL) *out_code = 4;
            copy_err(err, err_len, start_err.localizedDescription.UTF8String);
            free(session);
            return NULL;
        }

        if (out_code != NULL) *out_code = 0;
        return (void *)session;
    }
}

void together_cap_stop(void *ptr) {
    if (ptr == NULL) {
        return;
    }
    TogetherSckSession *session = (TogetherSckSession *)ptr;
    atomic_store_explicit(&session->stopping, true, memory_order_release);

    if (session->stream != nil) {
        dispatch_semaphore_t stop_sem = dispatch_semaphore_create(0);
        [session->stream stopCaptureWithCompletionHandler:^(NSError *error) {
            (void)error;
            dispatch_semaphore_signal(stop_sem);
        }];
        (void)dispatch_semaphore_wait(stop_sem, dispatch_time(DISPATCH_TIME_NOW, 5LL * NSEC_PER_SEC));
        if (session->delegate != nil) {
            [session->stream removeStreamOutput:session->delegate
                                           type:SCStreamOutputTypeScreen
                                          error:nil];
        }
    }

    if (session->queue != nil) {
        dispatch_sync(session->queue, ^{});
    }
    if (session->delegate != nil) {
        session->delegate.session = nil;
    }
    session->stream = nil;
    session->delegate = nil;
    session->queue = nil;
    free(session);
}

typedef struct TogetherWindowInfoC {
    uint32_t window_id;
    uint32_t width;
    uint32_t height;
    int32_t on_screen;
    char app_name[128];
    char title[256];
} TogetherWindowInfoC;

static void copy_nsstring_utf8(NSString *str, char *dst, size_t dst_len) {
    if (dst == NULL || dst_len == 0) {
        return;
    }
    dst[0] = '\0';
    if (str == nil) {
        return;
    }
    const char *utf8 = str.UTF8String;
    if (utf8 != NULL) {
        snprintf(dst, dst_len, "%s", utf8);
    }
}

uint32_t together_cap_list_windows(TogetherWindowInfoC *out, uint32_t max) {
    if (out == NULL || max == 0) {
        return 0;
    }
    @autoreleasepool {
        CFArrayRef raw = CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
            kCGNullWindowID);
        if (raw == NULL) {
            return 0;
        }
        NSArray *list = (__bridge_transfer NSArray *)raw;
        pid_t self_pid = getpid();
        uint32_t count = 0;
        for (NSDictionary *entry in list) {
            if (count >= max) {
                break;
            }
            NSNumber *pidNum = entry[(id)kCGWindowOwnerPID];
            if (pidNum != nil && (pid_t)[pidNum intValue] == self_pid) {
                continue;
            }
            NSNumber *layerNum = entry[(id)kCGWindowLayer];
            if (layerNum != nil && [layerNum intValue] != 0) {
                continue;
            }
            NSNumber *widNum = entry[(id)kCGWindowNumber];
            if (widNum == nil || [widNum unsignedIntValue] == 0) {
                continue;
            }
            CGRect bounds = CGRectZero;
            CFDictionaryRef boundsDict = (__bridge CFDictionaryRef)entry[(id)kCGWindowBounds];
            if (boundsDict == NULL || !CGRectMakeWithDictionaryRepresentation(boundsDict, &bounds)) {
                continue;
            }
            uint32_t bw = (uint32_t)llround(bounds.size.width);
            uint32_t bh = (uint32_t)llround(bounds.size.height);
            if (bw < 80 || bh < 60) {
                continue;
            }
            NSString *owner = entry[(id)kCGWindowOwnerName];
            NSString *title = entry[(id)kCGWindowName];
            if ((owner == nil || owner.length == 0) && (title == nil || title.length == 0)) {
                continue;
            }
            NSNumber *onScreenNum = entry[(id)kCGWindowIsOnscreen];
            TogetherWindowInfoC *item = &out[count++];
            memset(item, 0, sizeof(*item));
            item->window_id = [widNum unsignedIntValue];
            item->width = bw;
            item->height = bh;
            item->on_screen = (onScreenNum == nil || [onScreenNum boolValue]) ? 1 : 0;
            copy_nsstring_utf8(owner != nil ? owner : @"App", item->app_name, sizeof(item->app_name));
            copy_nsstring_utf8((title != nil && title.length > 0) ? title : owner, item->title,
                               sizeof(item->title));
        }
        return count;
    }
}

int32_t together_cap_activate_window(uint32_t window_id) {
    if (window_id == 0) {
        return -1;
    }
    @autoreleasepool {
        CFArrayRef raw = CGWindowListCopyWindowInfo(
            kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements,
            kCGNullWindowID);
        if (raw == NULL) {
            return -1;
        }
        NSArray *list = (__bridge_transfer NSArray *)raw;
        pid_t target_pid = 0;
        for (NSDictionary *entry in list) {
            NSNumber *widNum = entry[(id)kCGWindowNumber];
            if (widNum != nil && [widNum unsignedIntValue] == window_id) {
                NSNumber *pidNum = entry[(id)kCGWindowOwnerPID];
                if (pidNum != nil) {
                    target_pid = (pid_t)[pidNum intValue];
                }
                break;
            }
        }
        if (target_pid <= 0) {
            return -1;
        }
        __block BOOL ok = NO;
        void (^activateBlock)(void) = ^{
            NSRunningApplication *app =
                [NSRunningApplication runningApplicationWithProcessIdentifier:target_pid];
            if (app != nil) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
                ok = [app activateWithOptions:NSApplicationActivateAllWindows];
#pragma clang diagnostic pop
            }
        };
        if ([NSThread isMainThread]) {
            activateBlock();
        } else {
            dispatch_sync(dispatch_get_main_queue(), activateBlock);
        }
        return ok ? 0 : -1;
    }
}
