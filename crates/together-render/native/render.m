// SPDX-License-Identifier: GPL-3.0-only

#import <AVFoundation/AVFoundation.h>
#import <AppKit/AppKit.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <QuartzCore/QuartzCore.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>

typedef void (*together_render_close_cb)(void *ctx);

typedef struct TogetherRenderWindow TogetherRenderWindow;

@interface TogetherRenderWindowDelegate : NSObject <NSWindowDelegate>
@property(nonatomic, assign) TogetherRenderWindow *owner;
@end

struct TogetherRenderWindow {
    NSWindow *__strong window;
    AVSampleBufferDisplayLayer *__strong display_layer;
    TogetherRenderWindowDelegate *__strong delegate;
    dispatch_queue_t enqueue_queue;
    together_render_close_cb on_close;
    void *ctx;
    atomic_bool closing;
    atomic_uint_fast64_t frames_enqueued;
};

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

@end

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
                                    together_render_close_cb on_close, void *ctx) {
    TogetherRenderWindow *win = (TogetherRenderWindow *)calloc(1, sizeof(TogetherRenderWindow));
    if (win == NULL) {
        return NULL;
    }
    atomic_init(&win->closing, false);
    atomic_init(&win->frames_enqueued, 0);
    win->on_close = on_close;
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
            [window center];

            AVSampleBufferDisplayLayer *layer = [AVSampleBufferDisplayLayer layer];
            layer.videoGravity = AVLayerVideoGravityResizeAspect;
            layer.backgroundColor = CGColorGetConstantColor(kCGColorBlack);

            NSView *view = [[NSView alloc] initWithFrame:frame];
            view.wantsLayer = YES;
            view.layer = layer;
            window.contentView = view;

            TogetherRenderWindowDelegate *delegate = [[TogetherRenderWindowDelegate alloc] init];
            delegate.owner = win;
            window.delegate = delegate;

            if ([NSApp activationPolicy] == NSApplicationActivationPolicyProhibited) {
                [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
            }
            [window makeKeyAndOrderFront:nil];
            [NSApp activateIgnoringOtherApps:YES];

            win->window = window;
            win->display_layer = layer;
            win->delegate = delegate;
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
                [win->window makeKeyAndOrderFront:nil];
                [NSApp activateIgnoringOtherApps:YES];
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
            }
        }
    });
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
            if (win->window != nil) {
                win->window.delegate = nil;
                [win->window orderOut:nil];
                [win->window close];
            }
            if (win->delegate != nil) {
                win->delegate.owner = nil;
            }
            win->display_layer = nil;
            win->delegate = nil;
            win->window = nil;
        }
    });
    win->enqueue_queue = nil;
    free(win);
}
