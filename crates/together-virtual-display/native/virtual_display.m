// SPDX-License-Identifier: GPL-3.0-only

#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

@protocol TogetherCGVirtualDisplayModeProto <NSObject>
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)refreshRate;
@end

@protocol TogetherCGVirtualDisplaySettingsProto <NSObject>
@property(nonatomic, assign) unsigned int hiDPI;
@property(nonatomic, copy) NSArray *modes;
@end

@protocol TogetherCGVirtualDisplayDescriptorProto <NSObject>
@property(nonatomic, copy) NSString *name;
@property(nonatomic, assign) unsigned int maxPixelsWide;
@property(nonatomic, assign) unsigned int maxPixelsHigh;
@property(nonatomic, assign) CGSize sizeInMillimeters;
@property(nonatomic, assign) uint32_t vendorID;
@property(nonatomic, assign) uint32_t productID;
@property(nonatomic, assign) uint32_t serialNum;
@property(nonatomic, strong) dispatch_queue_t queue;
@property(nonatomic, assign) CGPoint redPrimary;
@property(nonatomic, assign) CGPoint greenPrimary;
@property(nonatomic, assign) CGPoint bluePrimary;
@property(nonatomic, assign) CGPoint whitePoint;
@end

@protocol TogetherCGVirtualDisplayProto <NSObject>
- (instancetype)initWithDescriptor:(id)descriptor;
- (BOOL)applySettings:(id)settings;
@property(nonatomic, readonly) CGDirectDisplayID displayID;
@end

typedef struct TogetherVirtualDisplayHandle {
    id __strong display;
    uint32_t display_id;
} TogetherVirtualDisplayHandle;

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

int32_t together_vd_probe(void) {
    @autoreleasepool {
        Class descCls = NSClassFromString(@"CGVirtualDisplayDescriptor");
        Class dispCls = NSClassFromString(@"CGVirtualDisplay");
        Class modeCls = NSClassFromString(@"CGVirtualDisplayMode");
        Class settingsCls = NSClassFromString(@"CGVirtualDisplaySettings");
        return (descCls != Nil && dispCls != Nil && modeCls != Nil && settingsCls != Nil) ? 1 : 0;
    }
}

void *together_vd_create(const char *name, uint32_t logical_w, uint32_t logical_h, uint32_t refresh_hz,
                         int32_t hidpi, uint32_t serial_num, uint32_t *out_display_id,
                         int32_t *out_code, char *err, size_t err_len) {
    if (out_display_id != NULL) {
        *out_display_id = 0;
    }
    @autoreleasepool {
        Class descCls = NSClassFromString(@"CGVirtualDisplayDescriptor");
        Class dispCls = NSClassFromString(@"CGVirtualDisplay");
        Class modeCls = NSClassFromString(@"CGVirtualDisplayMode");
        Class settingsCls = NSClassFromString(@"CGVirtualDisplaySettings");
        if (descCls == Nil || dispCls == Nil || modeCls == Nil || settingsCls == Nil) {
            if (out_code != NULL) *out_code = 1;
            copy_err(err, err_len, "CGVirtualDisplay runtime classes unavailable");
            return NULL;
        }

        id<TogetherCGVirtualDisplayDescriptorProto> desc = [[descCls alloc] init];
        if (desc == nil) {
            if (out_code != NULL) *out_code = 3;
            copy_err(err, err_len, "failed to allocate CGVirtualDisplayDescriptor");
            return NULL;
        }

        NSString *nsName = (name != NULL && name[0] != '\0') ? [NSString stringWithUTF8String:name] : @"Together Virtual";
        uint32_t scale = hidpi ? 2u : 1u;
        uint32_t max_w = logical_w * scale;
        uint32_t max_h = logical_h * scale;

        desc.name = nsName;
        desc.maxPixelsWide = max_w;
        desc.maxPixelsHigh = max_h;
        desc.sizeInMillimeters = CGSizeMake((double)logical_w * 0.28, (double)logical_h * 0.28);
        desc.vendorID = 0x5447u; // 'TG'
        desc.productID = 0x0001u;
        desc.serialNum = serial_num;
        desc.queue = dispatch_get_main_queue();
        if ([(id)desc respondsToSelector:@selector(setRedPrimary:)]) {
            desc.redPrimary = CGPointMake(0.6400, 0.3300);
        }
        if ([(id)desc respondsToSelector:@selector(setGreenPrimary:)]) {
            desc.greenPrimary = CGPointMake(0.3000, 0.6000);
        }
        if ([(id)desc respondsToSelector:@selector(setBluePrimary:)]) {
            desc.bluePrimary = CGPointMake(0.1500, 0.0600);
        }
        if ([(id)desc respondsToSelector:@selector(setWhitePoint:)]) {
            desc.whitePoint = CGPointMake(0.3127, 0.3290);
        }

        id<TogetherCGVirtualDisplayProto> display = [[dispCls alloc] initWithDescriptor:desc];
        if (display == nil || [display displayID] == 0) {
            if (out_code != NULL) *out_code = 2;
            copy_err(err, err_len, "CGVirtualDisplay creation denied or returned displayID 0");
            return NULL;
        }

        NSMutableArray *modes = [NSMutableArray array];
        id modeLogical = [[modeCls alloc] initWithWidth:logical_w height:logical_h refreshRate:(double)refresh_hz];
        if (modeLogical != nil) {
            [modes addObject:modeLogical];
        }
        if (hidpi) {
            id modeBacking = [[modeCls alloc] initWithWidth:max_w height:max_h refreshRate:(double)refresh_hz];
            if (modeBacking != nil) {
                [modes addObject:modeBacking];
            }
        }

        id<TogetherCGVirtualDisplaySettingsProto> settings = [[settingsCls alloc] init];
        settings.hiDPI = hidpi ? 1u : 0u;
        settings.modes = modes;
        if (![display applySettings:settings]) {
            if (out_code != NULL) *out_code = 2;
            copy_err(err, err_len, "CGVirtualDisplay applySettings rejected");
            return NULL;
        }

        uint32_t did = (uint32_t)[display displayID];
        TogetherVirtualDisplayHandle *handle =
            (TogetherVirtualDisplayHandle *)calloc(1, sizeof(TogetherVirtualDisplayHandle));
        if (handle == NULL) {
            if (out_code != NULL) *out_code = 3;
            copy_err(err, err_len, "out of memory allocating virtual display handle");
            return NULL;
        }
        handle->display = display;
        handle->display_id = did;
        if (out_display_id != NULL) {
            *out_display_id = did;
        }
        if (out_code != NULL) {
            *out_code = 0;
        }
        return (void *)handle;
    }
}

void together_vd_destroy(void *ptr) {
    if (ptr == NULL) {
        return;
    }
    TogetherVirtualDisplayHandle *handle = (TogetherVirtualDisplayHandle *)ptr;
    handle->display = nil;
    free(handle);
}
