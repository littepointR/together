// SPDX-License-Identifier: GPL-3.0-only

#import <AVFoundation/AVFoundation.h>
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <QuartzCore/QuartzCore.h>
#include <math.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>

typedef struct TogetherWindowGeometry {
    double x;
    double y;
    double width;
    double height;
    bool active;
    bool fullscreen;
} TogetherWindowGeometry;

typedef void (*together_render_close_cb)(void *ctx);
typedef void (*together_render_geom_cb)(void *ctx, TogetherWindowGeometry geom);

typedef struct TogetherRenderWindow TogetherRenderWindow;

@interface TogetherRenderWindowDelegate : NSObject <NSWindowDelegate>
@property(nonatomic, assign) TogetherRenderWindow *owner;
- (void)appActivationChanged:(NSNotification *)notification;
@end

struct TogetherRenderWindow {
    NSWindow *__strong window;
    AVSampleBufferDisplayLayer *__strong display_layer;
    TogetherRenderWindowDelegate *__strong delegate;
    dispatch_queue_t enqueue_queue;
    together_render_close_cb on_close;
    together_render_geom_cb on_geom;
    void *ctx;
    atomic_bool closing;
    atomic_uint_fast64_t frames_enqueued;
    pthread_mutex_t geom_lock;
    bool has_geom;
    TogetherWindowGeometry last_geom;
};

static bool geom_equals(TogetherWindowGeometry a, TogetherWindowGeometry b) {
    return fabs(a.x - b.x) < 0.25 &&
           fabs(a.y - b.y) < 0.25 &&
           fabs(a.width - b.width) < 0.25 &&
           fabs(a.height - b.height) < 0.25 &&
           a.active == b.active &&
           a.fullscreen == b.fullscreen;
}

static void together_render_update_geometry(TogetherRenderWindow *win, bool notify) {
    if (win == NULL || atomic_load_explicit(&win->closing, memory_order_acquire)) {
        return;
    }
    NSWindow *window = win->window;
    if (window == nil || window.contentView == nil) {
        return;
    }
    NSView *view = window.contentView;
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    win->display_layer.frame = view.bounds;
    win->display_layer.contentsScale = window.backingScaleFactor > 0 ? window.backingScaleFactor : 2.0;
    [CATransaction commit];
    NSRect rectInWin = [view convertRect:view.bounds toView:nil];
    NSRect screenRect = [window convertRectToScreen:rectInWin];
    CGFloat mainH = CGDisplayBounds(CGMainDisplayID()).size.height;
    TogetherWindowGeometry geom = {
        .x = (double)screenRect.origin.x,
        .y = (double)(mainH - (screenRect.origin.y + screenRect.size.height)),
        .width = (double)screenRect.size.width,
        .height = (double)screenRect.size.height,
        .active = window.isVisible && !window.isMiniaturized && (window.isKeyWindow || [NSApp isActive]),
        .fullscreen = (window.styleMask & NSWindowStyleMaskFullScreen) != 0,
    };

    bool changed = false;
    pthread_mutex_lock(&win->geom_lock);
    if (!win->has_geom || !geom_equals(win->last_geom, geom)) {
        win->last_geom = geom;
        win->has_geom = true;
        changed = true;
    }
    pthread_mutex_unlock(&win->geom_lock);

    if (notify && changed && !atomic_load_explicit(&win->closing, memory_order_acquire) &&
        win->on_geom != NULL) {
        win->on_geom(win->ctx, geom);
    }
}

@implementation TogetherRenderWindowDelegate

- (void)windowWillClose:(NSNotification *)notification {
    (void)notification;
    TogetherRenderWindow *w = self.owner;
    if (w == NULL) {
        return;
    }
    if (!atomic_exchange_explicit(&w->closing, true, memory_order_acq_rel)) {
        if (w->on_close != NULL) {
            w->on_close(w->ctx);
        }
    }
}

- (void)windowDidMove:(NSNotification *)notification {
    (void)notification;
    together_render_update_geometry(self.owner, true);
}

- (void)windowDidResize:(NSNotification *)notification {
    (void)notification;
    together_render_update_geometry(self.owner, true);
}

- (void)windowDidChangeScreen:(NSNotification *)notification {
    (void)notification;
    together_render_update_geometry(self.owner, true);
}

- (void)windowDidBecomeKey:(NSNotification *)notification {
    (void)notification;
    together_render_update_geometry(self.owner, true);
}

- (void)windowDidResignKey:(NSNotification *)notification {
    (void)notification;
    together_render_update_geometry(self.owner, true);
}

- (void)windowDidMiniaturize:(NSNotification *)notification {
    (void)notification;
    together_render_update_geometry(self.owner, true);
}

- (void)windowDidDeminiaturize:(NSNotification *)notification {
    (void)notification;
    together_render_update_geometry(self.owner, true);
}

- (void)windowDidEnterFullScreen:(NSNotification *)notification {
    (void)notification;
    together_render_update_geometry(self.owner, true);
}

- (void)windowDidExitFullScreen:(NSNotification *)notification {
    (void)notification;
    together_render_update_geometry(self.owner, true);
}

- (void)appActivationChanged:(NSNotification *)notification {
    (void)notification;
    together_render_update_geometry(self.owner, true);
}

@end

static void activate_window_and_app(NSWindow *window) {
    if (window == nil) {
        return;
    }
    if ([window isMiniaturized]) {
        [window deminiaturize:nil];
    }
    [window orderFrontRegardless];
    [window makeKeyAndOrderFront:nil];
    if (@available(macOS 14.0, *)) {
        [NSApp activate];
    } else {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        [NSApp activateIgnoringOtherApps:YES];
#pragma clang diagnostic pop
    }
}

static void run_on_main_sync(dispatch_block_t block) {
    if ([NSThread isMainThread]) {
        block();
    } else {
        dispatch_sync(dispatch_get_main_queue(), block);
    }
}

void together_render_app_init(void) {
    @autoreleasepool {
        NSApplication *app = [NSApplication sharedApplication];
        [app setActivationPolicy:NSApplicationActivationPolicyRegular];
    }
}

void together_render_app_run(void) {
    @autoreleasepool {
        [NSApp activateIgnoringOtherApps:YES];
        [NSApp run];
    }
}

void together_render_app_stop(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        @autoreleasepool {
            [NSApp stop:nil];
            NSEvent *wake = [NSEvent otherEventWithType:NSEventTypeApplicationDefined
                                               location:NSZeroPoint
                                          modifierFlags:0
                                              timestamp:0
                                           windowNumber:0
                                                context:nil
                                                subtype:0
                                                  data1:0
                                                  data2:0];
            if (wake != nil) {
                [NSApp postEvent:wake atStart:YES];
            }
        }
    });
}

void *together_render_window_create(const char *title, uint32_t w_pt, uint32_t h_pt,
                                    together_render_close_cb on_close,
                                    together_render_geom_cb on_geom, void *ctx) {
    TogetherRenderWindow *win = (TogetherRenderWindow *)calloc(1, sizeof(TogetherRenderWindow));
    if (win == NULL) {
        return NULL;
    }
    atomic_init(&win->closing, false);
    atomic_init(&win->frames_enqueued, 0);
    pthread_mutex_init(&win->geom_lock, NULL);
    win->has_geom = false;
    win->on_close = on_close;
    win->on_geom = on_geom;
    win->ctx = ctx;

    dispatch_queue_attr_t attr = dispatch_queue_attr_make_with_qos_class(
        DISPATCH_QUEUE_SERIAL, QOS_CLASS_USER_INTERACTIVE, 0);
    win->enqueue_queue = dispatch_queue_create("io.github.littepointr.together.render", attr);

    NSString *nsTitle = title != NULL ? @(title) : @"Together Video";
    run_on_main_sync(^{
        @autoreleasepool {
            NSRect frame = NSMakeRect(0, 0, (CGFloat)w_pt, (CGFloat)h_pt);
            NSWindowStyleMask style = NSWindowStyleMaskTitled | NSWindowStyleMaskClosable |
                                      NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable;
            NSWindow *window = [[NSWindow alloc] initWithContentRect:frame
                                                           styleMask:style
                                                             backing:NSBackingStoreBuffered
                                                               defer:NO];
            window.title = nsTitle;
            window.releasedWhenClosed = NO;
            window.collectionBehavior |= NSWindowCollectionBehaviorFullScreenPrimary;
            [window center];

            AVSampleBufferDisplayLayer *layer = [AVSampleBufferDisplayLayer layer];
            layer.videoGravity = AVLayerVideoGravityResizeAspect;
            layer.backgroundColor = CGColorGetConstantColor(kCGColorBlack);

            NSView *view = [[NSView alloc] initWithFrame:frame];
            view.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
            layer.frame = view.bounds;
            layer.autoresizingMask = kCALayerWidthSizable | kCALayerHeightSizable;
            layer.contentsScale = window.backingScaleFactor > 0 ? window.backingScaleFactor : 2.0;
            view.layer = layer;
            view.wantsLayer = YES;
            window.contentView = view;

            TogetherRenderWindowDelegate *delegate = [[TogetherRenderWindowDelegate alloc] init];
            delegate.owner = win;
            window.delegate = delegate;

            [[NSNotificationCenter defaultCenter] addObserver:delegate
                                                     selector:@selector(appActivationChanged:)
                                                         name:NSApplicationDidBecomeActiveNotification
                                                       object:nil];
            [[NSNotificationCenter defaultCenter] addObserver:delegate
                                                     selector:@selector(appActivationChanged:)
                                                         name:NSApplicationDidResignActiveNotification
                                                       object:nil];

            win->window = window;
            win->display_layer = layer;
            win->delegate = delegate;

            if ([NSApp activationPolicy] == NSApplicationActivationPolicyProhibited) {
                [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
            }
            activate_window_and_app(window);
            together_render_update_geometry(win, true);
        }
    });

    return (void *)win;
}

void together_render_window_focus(void *win_ptr) {
    if (win_ptr == NULL) {
        return;
    }
    TogetherRenderWindow *win = (TogetherRenderWindow *)win_ptr;
    if (atomic_load_explicit(&win->closing, memory_order_acquire)) {
        return;
    }
    run_on_main_sync(^{
        @autoreleasepool {
            if (!atomic_load_explicit(&win->closing, memory_order_acquire) && win->window != nil) {
                activate_window_and_app(win->window);
                together_render_update_geometry(win, true);
            }
        }
    });
}

void together_render_window_set_content_size(void *win_ptr, uint32_t w_pt, uint32_t h_pt) {
    if (win_ptr == NULL || w_pt == 0 || h_pt == 0) {
        return;
    }
    TogetherRenderWindow *win = (TogetherRenderWindow *)win_ptr;
    if (atomic_load_explicit(&win->closing, memory_order_acquire)) {
        return;
    }
    run_on_main_sync(^{
        @autoreleasepool {
            if (!atomic_load_explicit(&win->closing, memory_order_acquire) && win->window != nil) {
                NSSize size = NSMakeSize((CGFloat)w_pt, (CGFloat)h_pt);
                [win->window setContentSize:size];
                [win->window setContentAspectRatio:size];
                together_render_update_geometry(win, true);
            }
        }
    });
}

void together_render_window_set_fullscreen(void *win_ptr, bool fullscreen) {
    if (win_ptr == NULL) {
        return;
    }
    TogetherRenderWindow *win = (TogetherRenderWindow *)win_ptr;
    if (atomic_load_explicit(&win->closing, memory_order_acquire)) {
        return;
    }
    run_on_main_sync(^{
        @autoreleasepool {
            if (!atomic_load_explicit(&win->closing, memory_order_acquire) && win->window != nil) {
                bool is_full = (win->window.styleMask & NSWindowStyleMaskFullScreen) != 0;
                if (is_full != fullscreen) {
                    [win->window toggleFullScreen:nil];
                }
            }
        }
    });
}

bool together_render_window_geometry(void *win_ptr, TogetherWindowGeometry *out_geom) {
    if (win_ptr == NULL || out_geom == NULL) {
        return false;
    }
    TogetherRenderWindow *win = (TogetherRenderWindow *)win_ptr;
    pthread_mutex_lock(&win->geom_lock);
    bool has = win->has_geom;
    if (has) {
        *out_geom = win->last_geom;
    }
    pthread_mutex_unlock(&win->geom_lock);
    return has;
}

void together_render_enqueue(void *win_ptr, void *pixel_buffer, int64_t pts_ns) {
    (void)pts_ns;
    if (win_ptr == NULL || pixel_buffer == NULL) {
        return;
    }
    TogetherRenderWindow *win = (TogetherRenderWindow *)win_ptr;
    if (atomic_load_explicit(&win->closing, memory_order_acquire)) {
        return;
    }
    CVPixelBufferRef pb = (CVPixelBufferRef)pixel_buffer;
    dispatch_sync(win->enqueue_queue, ^{
        if (atomic_load_explicit(&win->closing, memory_order_acquire) || win->display_layer == nil) {
            return;
        }
        @autoreleasepool {
            CMVideoFormatDescriptionRef fmt = NULL;
            OSStatus st = CMVideoFormatDescriptionCreateForImageBuffer(kCFAllocatorDefault, pb, &fmt);
            if (st != noErr || fmt == NULL) {
                return;
            }
            CMSampleTimingInfo timing = {
                .duration = kCMTimeInvalid,
                .presentationTimeStamp = CMClockGetTime(CMClockGetHostTimeClock()),
                .decodeTimeStamp = kCMTimeInvalid,
            };
            CMSampleBufferRef sample = NULL;
            st = CMSampleBufferCreateReadyWithImageBuffer(kCFAllocatorDefault, pb, fmt, &timing,
                                                          &sample);
            CFRelease(fmt);
            if (st != noErr || sample == NULL) {
                return;
            }

            CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, true);
            if (attachments != NULL && CFArrayGetCount(attachments) > 0) {
                CFMutableDictionaryRef dict =
                    (CFMutableDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
                if (dict != NULL) {
                    CFDictionarySetValue(dict, kCMSampleAttachmentKey_DisplayImmediately,
                                         kCFBooleanTrue);
                }
            }

            AVSampleBufferVideoRenderer *renderer = win->display_layer.sampleBufferRenderer;
            if (renderer.status == AVQueuedSampleBufferRenderingStatusFailed) {
                [renderer flush];
            }
            [renderer enqueueSampleBuffer:sample];
            CFRelease(sample);
            atomic_fetch_add_explicit(&win->frames_enqueued, 1, memory_order_relaxed);
        }
    });
}

uint64_t together_render_frames_enqueued(void *win_ptr) {
    if (win_ptr == NULL) {
        return 0;
    }
    TogetherRenderWindow *win = (TogetherRenderWindow *)win_ptr;
    return (uint64_t)atomic_load_explicit(&win->frames_enqueued, memory_order_relaxed);
}

void together_render_window_destroy(void *win_ptr) {
    if (win_ptr == NULL) {
        return;
    }
    TogetherRenderWindow *win = (TogetherRenderWindow *)win_ptr;
    atomic_store_explicit(&win->closing, true, memory_order_release);
    if (win->enqueue_queue != nil) {
        dispatch_sync(win->enqueue_queue, ^{});
    }
    run_on_main_sync(^{
        @autoreleasepool {
            if (win->delegate != nil) {
                [[NSNotificationCenter defaultCenter] removeObserver:win->delegate];
                win->delegate.owner = nil;
            }
            if (win->window != nil) {
                win->window.delegate = nil;
                [win->window orderOut:nil];
                [win->window close];
            }
            win->on_close = NULL;
            win->on_geom = NULL;
            win->display_layer = nil;
            win->delegate = nil;
            win->window = nil;
        }
    });
    win->enqueue_queue = nil;
    pthread_mutex_destroy(&win->geom_lock);
    free(win);
}
