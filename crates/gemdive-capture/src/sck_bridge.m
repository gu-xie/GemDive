#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <stdatomic.h>
#import <stdbool.h>
#import <stdint.h>
#import <unistd.h>

typedef void (*GdSckFrameCallback)(
    void *ctx,
    uint32_t display_id,
    double origin_x,
    double origin_y,
    double logical_w,
    double logical_h,
    uint32_t width,
    uint32_t height,
    uint32_t bytes_per_row,
    const uint8_t *bgra,
    uint64_t timestamp_ms
);

static void gd_compute_scaled_size(
    CGRect bounds,
    uint32_t max_long_edge,
    size_t *out_w,
    size_t *out_h
) {
    double w = bounds.size.width > 0.0 ? bounds.size.width : 1440.0;
    double h = bounds.size.height > 0.0 ? bounds.size.height : 900.0;
    double long_edge = w > h ? w : h;
    if (max_long_edge > 0 && long_edge > (double)max_long_edge) {
        double ratio = (double)max_long_edge / long_edge;
        w *= ratio;
        h *= ratio;
    }
    // Round to even dimensions for GPU IOSurface / SCStreamConfiguration friendliness.
    size_t iw = (size_t)llround(w);
    size_t ih = (size_t)llround(h);
    if (iw < 2) iw = 2;
    if (ih < 2) ih = 2;
    iw &= ~(size_t)1;
    ih &= ~(size_t)1;
    *out_w = iw;
    *out_h = ih;
}

API_AVAILABLE(macos(12.3))
@interface GdSckBridge : NSObject <SCStreamOutput, SCStreamDelegate> {
@public
    dispatch_queue_t _stateQueue;
    dispatch_queue_t _outputQueue;
    SCStream *_stream;
    GdSckFrameCallback _cb;
    void *_ctx;
    uint32_t _targetDisplayID;   // _stateQueue only
    uint32_t _outputDisplayID;   // _outputQueue only
    uint32_t _maxLongEdge;
    uint32_t _maxFps;
    uint64_t _generation;
    CGRect _outputBounds;        // _outputQueue only
    atomic_bool _stopped;
    atomic_bool _running;
}
- (instancetype)initWithDisplay:(uint32_t)displayID
                    maxLongEdge:(uint32_t)maxLongEdge
                         maxFps:(uint32_t)maxFps
                       callback:(GdSckFrameCallback)cb
                            ctx:(void *)ctx;
- (void)start;
- (void)setDisplay:(uint32_t)displayID maxLongEdge:(uint32_t)maxLongEdge;
- (void)stopSync;
@end

API_AVAILABLE(macos(12.3))
@implementation GdSckBridge

- (instancetype)initWithDisplay:(uint32_t)displayID
                    maxLongEdge:(uint32_t)maxLongEdge
                         maxFps:(uint32_t)maxFps
                       callback:(GdSckFrameCallback)cb
                            ctx:(void *)ctx {
    self = [super init];
    if (self) {
        _stateQueue = dispatch_queue_create("com.gemdive.sck.state", DISPATCH_QUEUE_SERIAL);
        dispatch_queue_attr_t outAttr = dispatch_queue_attr_make_with_qos_class(
            DISPATCH_QUEUE_SERIAL, QOS_CLASS_USER_INITIATED, 0
        );
        _outputQueue = dispatch_queue_create("com.gemdive.sck.output", outAttr);
        _cb = cb;
        _ctx = ctx;
        uint32_t resolved = displayID == 0 ? CGMainDisplayID() : displayID;
        _targetDisplayID = resolved;
        _outputDisplayID = resolved;
        _maxLongEdge = maxLongEdge;
        _maxFps = maxFps > 0 ? maxFps : 15;
        _generation = 0;
        _outputBounds = CGDisplayBounds(resolved);
        atomic_init(&_stopped, false);
        atomic_init(&_running, false);
    }
    return self;
}

- (SCStreamConfiguration *)makeConfigForBounds:(CGRect)bounds {
    SCStreamConfiguration *cfg = [[SCStreamConfiguration alloc] init];
    size_t w = 0, h = 0;
    gd_compute_scaled_size(bounds, _maxLongEdge, &w, &h);
    cfg.width = w;
    cfg.height = h;
    cfg.sourceRect = CGRectMake(0, 0, bounds.size.width, bounds.size.height);
    cfg.scalesToFit = YES;
    if (@available(macOS 14.0, *)) {
        cfg.preservesAspectRatio = NO;
    }
    cfg.pixelFormat = kCVPixelFormatType_32BGRA;
    cfg.minimumFrameInterval = CMTimeMake(1, (int32_t)_maxFps);
    cfg.queueDepth = 3;
    cfg.showsCursor = NO;
    cfg.capturesAudio = NO;
    return cfg;
}

- (SCDisplay *)pickDisplayFrom:(NSArray<SCDisplay *> *)displays target:(uint32_t)targetID {
    for (SCDisplay *d in displays) {
        if (d.displayID == targetID) {
            return d;
        }
    }
    uint32_t mainID = CGMainDisplayID();
    for (SCDisplay *d in displays) {
        if (d.displayID == mainID) {
            return d;
        }
    }
    return displays.firstObject;
}

- (void)start {
    dispatch_async(_stateQueue, ^{
        [self startOnStateQueue];
    });
}

- (void)startOnStateQueue {
    if (atomic_load(&self->_stopped)) return;
    uint32_t targetID = self->_targetDisplayID;
    uint64_t gen = ++self->_generation;
    [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                               onScreenWindowsOnly:YES
                                 completionHandler:^(SCShareableContent *content, NSError *error) {
        if (error || !content || content.displays.count == 0) {
            atomic_store(&self->_running, false);
            return;
        }
        dispatch_async(self->_stateQueue, ^{
            if (atomic_load(&self->_stopped) || self->_generation != gen) return;
            SCDisplay *disp = [self pickDisplayFrom:content.displays target:targetID];
            if (!disp) {
                atomic_store(&self->_running, false);
                return;
            }
            CGRect bounds = CGDisplayBounds(disp.displayID);
            SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:disp
                                                              excludingWindows:@[]];
            if (@available(macOS 14.2, *)) {
                filter.includeMenuBar = YES;
            }
            SCStreamConfiguration *cfg = [self makeConfigForBounds:bounds];
            SCStream *stream = [[SCStream alloc] initWithFilter:filter
                                                  configuration:cfg
                                                       delegate:self];
            NSError *addErr = nil;
            if (![stream addStreamOutput:self
                                    type:SCStreamOutputTypeScreen
                      sampleHandlerQueue:self->_outputQueue
                                   error:&addErr]) {
                atomic_store(&self->_running, false);
                return;
            }
            self->_stream = stream;
            uint32_t outID = disp.displayID;
            dispatch_async(self->_outputQueue, ^{
                self->_outputDisplayID = outID;
                self->_outputBounds = bounds;
            });
            [stream startCaptureWithCompletionHandler:^(NSError *startErr) {
                dispatch_async(self->_stateQueue, ^{
                    if (startErr || atomic_load(&self->_stopped) || self->_generation != gen) {
                        atomic_store(&self->_running, false);
                        if (self->_stream == stream && !startErr) {
                            [stream stopCaptureWithCompletionHandler:nil];
                            self->_stream = nil;
                        }
                        return;
                    }
                    atomic_store(&self->_running, true);
                });
            }];
        });
    }];
}

- (void)setDisplay:(uint32_t)displayID maxLongEdge:(uint32_t)maxLongEdge {
    uint32_t resolved = displayID == 0 ? CGMainDisplayID() : displayID;
    dispatch_async(_stateQueue, ^{
        if (atomic_load(&self->_stopped)) return;
        self->_targetDisplayID = resolved;
        if (maxLongEdge > 0) {
            self->_maxLongEdge = maxLongEdge;
        }
        SCStream *stream = self->_stream;
        uint64_t gen = ++self->_generation;
        if (!stream) {
            [self startOnStateQueue];
            return;
        }
        [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                   onScreenWindowsOnly:YES
                                     completionHandler:^(SCShareableContent *content, NSError *error) {
            if (error || !content || content.displays.count == 0) return;
            dispatch_async(self->_stateQueue, ^{
                if (atomic_load(&self->_stopped) || self->_generation != gen || self->_stream != stream) {
                    return;
                }
                SCDisplay *disp = [self pickDisplayFrom:content.displays target:resolved];
                if (!disp) return;
                CGRect bounds = CGDisplayBounds(disp.displayID);
                SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:disp
                                                                  excludingWindows:@[]];
                if (@available(macOS 14.2, *)) {
                    filter.includeMenuBar = YES;
                }
                SCStreamConfiguration *cfg = [self makeConfigForBounds:bounds];
                [stream updateContentFilter:filter completionHandler:^(NSError *filterErr) {
                    if (filterErr) return;
                    [stream updateConfiguration:cfg completionHandler:^(NSError *cfgErr) {
                        if (cfgErr) return;
                        uint32_t outID = disp.displayID;
                        dispatch_async(self->_outputQueue, ^{
                            if (!atomic_load(&self->_stopped)) {
                                self->_outputDisplayID = outID;
                                self->_outputBounds = bounds;
                            }
                        });
                    }];
                }];
            });
        }];
    });
}

- (void)stopSync {
    atomic_store(&_stopped, true);
    atomic_store(&_running, false);
    __block SCStream *streamToStop = nil;
    dispatch_sync(_stateQueue, ^{
        self->_generation++;
        streamToStop = self->_stream;
        self->_stream = nil;
    });
    // Wait for any in-flight frame callback to finish before Rust frees ctx.
    dispatch_sync(_outputQueue, ^{
        self->_cb = NULL;
        self->_ctx = NULL;
    });
    if (streamToStop) {
        [streamToStop stopCaptureWithCompletionHandler:nil];
    }
}

- (void)stream:(SCStream *)stream
    didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
                   ofType:(SCStreamOutputType)type {
    if (type != SCStreamOutputTypeScreen || atomic_load(&_stopped) || !_cb) {
        return;
    }
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
    if (!attachments || CFArrayGetCount(attachments) == 0) {
        return;
    }
    NSDictionary *dict = (__bridge NSDictionary *)CFArrayGetValueAtIndex(attachments, 0);
    NSNumber *status = dict[SCStreamFrameInfoStatus];
    if (status && status.integerValue != SCFrameStatusComplete) {
        return;
    }
    CVImageBufferRef pb = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!pb) {
        return;
    }
    if (CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return;
    }
    const uint8_t *base = (const uint8_t *)CVPixelBufferGetBaseAddress(pb);
    size_t width = CVPixelBufferGetWidth(pb);
    size_t height = CVPixelBufferGetHeight(pb);
    size_t bpr = CVPixelBufferGetBytesPerRow(pb);
    if (base && width > 0 && height > 0 && bpr >= width * 4) {
        uint64_t ts_ms = (uint64_t)([NSDate date].timeIntervalSince1970 * 1000.0);
        _cb(
            _ctx,
            _outputDisplayID,
            _outputBounds.origin.x,
            _outputBounds.origin.y,
            _outputBounds.size.width,
            _outputBounds.size.height,
            (uint32_t)width,
            (uint32_t)height,
            (uint32_t)bpr,
            base,
            ts_ms
        );
    }
    CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    atomic_store(&_running, false);
}

@end

typedef struct GdSckStream GdSckStream;

GdSckStream *gd_sck_start(
    uint32_t display_id,
    uint32_t max_long_edge,
    uint32_t max_fps,
    GdSckFrameCallback cb,
    void *ctx
) {
    if (@available(macOS 12.3, *)) {
        GdSckBridge *bridge = [[GdSckBridge alloc] initWithDisplay:display_id
                                                       maxLongEdge:max_long_edge
                                                            maxFps:max_fps
                                                          callback:cb
                                                               ctx:ctx];
        if (!bridge) return NULL;
        [bridge start];
        return (GdSckStream *)CFBridgingRetain(bridge);
    }
    return NULL;
}

void gd_sck_set_display(GdSckStream *stream, uint32_t display_id, uint32_t max_long_edge) {
    if (!stream) return;
    if (@available(macOS 12.3, *)) {
        GdSckBridge *bridge = (__bridge GdSckBridge *)stream;
        [bridge setDisplay:display_id maxLongEdge:max_long_edge];
    }
}

bool gd_sck_is_running(const GdSckStream *stream) {
    if (!stream) return false;
    if (@available(macOS 12.3, *)) {
        GdSckBridge *bridge = (__bridge GdSckBridge *)stream;
        return atomic_load(&bridge->_running);
    }
    return false;
}

void gd_sck_stop(GdSckStream *stream) {
    if (!stream) return;
    if (@available(macOS 12.3, *)) {
        GdSckBridge *bridge = (GdSckBridge *)CFBridgingRelease(stream);
        [bridge stopSync];
    }
}

// Front-to-back geometry only. Never copy window titles or field values.
#import <ApplicationServices/ApplicationServices.h>
typedef struct { double x,y,w,h; uint64_t owner; } GDWindow;
size_t gd_windows(GDWindow *out, size_t limit) {
    @autoreleasepool {
        NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
        size_t count = 0;
        for (NSDictionary *item in windows) {
            CGRect box;
            if (![item[(id)kCGWindowAlpha] doubleValue] ||
                !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)item[(id)kCGWindowBounds], &box)) continue;
            uint64_t pid = [item[(id)kCGWindowOwnerPID] unsignedIntValue];
            uint64_t wid = [item[(id)kCGWindowNumber] unsignedIntValue];
            out[count++] = (GDWindow){box.origin.x,box.origin.y,box.size.width,box.size.height,(pid<<32)|wid};
            if (count == limit) break;
        }
        return count;
    }
}

static bool gd_is_system_chrome_owner(NSString *owner) {
    if (!owner || owner.length == 0) return true;
    return [owner caseInsensitiveCompare:@"Window Server"] == NSOrderedSame ||
           [owner caseInsensitiveCompare:@"loginwindow"] == NSOrderedSame ||
           [owner caseInsensitiveCompare:@"Dock"] == NSOrderedSame ||
           [owner caseInsensitiveCompare:@"Wallpaper"] == NSOrderedSame ||
           [owner caseInsensitiveCompare:@"WindowManager"] == NSOrderedSame ||
           [owner caseInsensitiveCompare:@"ScreenSaverEngine"] == NSOrderedSame ||
           [owner caseInsensitiveCompare:@"Control Center"] == NSOrderedSame ||
           [owner caseInsensitiveCompare:@"Notification Center"] == NSOrderedSame;
}

// Resolves the frontmost normal (layer 0) application PID using pure CoreGraphics
// SkyLight IPC — NEVER calling AXUIElementCreateSystemWide() or AppKit on a
// background thread. Returns 0 if GemDive itself is frontmost or no external app is visible.
static pid_t gd_frontmost_external_pid(pid_t self_pid) {
    @autoreleasepool {
        NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
            kCGNullWindowID));
        if (!windows) return 0;
        for (NSDictionary *item in windows) {
            if ([item[(id)kCGWindowAlpha] doubleValue] <= 0.01) continue;
            if ([item[(id)kCGWindowLayer] intValue] != 0) continue;
            CGRect box;
            if (!CGRectMakeWithDictionaryRepresentation(
                    (__bridge CFDictionaryRef)item[(id)kCGWindowBounds], &box)) continue;
            if (box.size.width < 50.0 || box.size.height < 50.0) continue;
            NSString *owner = item[(id)kCGWindowOwnerName];
            if (gd_is_system_chrome_owner(owner)) continue;
            pid_t pid = (pid_t)[item[(id)kCGWindowOwnerPID] intValue];
            if (pid <= 0 || pid == self_pid) return 0;
            return pid;
        }
        return 0;
    }
}

uint64_t gd_focus(void) {
    pid_t self_pid = getpid();
    // CRITICAL: Never call AXUIElementCreateSystemWide() from a background thread.
    // On macOS, HIServices can synchronously dispatch into our own NSApplication /
    // WKWebView on the caller's background thread even for kAXFocusedApplicationAttribute,
    // causing _dispatch_assert_queue_fail (SIGTRAP). Target only a verified external PID.
    pid_t app_pid = gd_frontmost_external_pid(self_pid);
    if (app_pid <= 0 || app_pid == self_pid) return 0;

    AXUIElementRef app = AXUIElementCreateApplication(app_pid);
    if (!app) return 0;
    AXUIElementSetMessagingTimeout(app, 0.1);
    CFTypeRef field = NULL, role = NULL;
    AXError field_err = AXUIElementCopyAttributeValue(app, kAXFocusedUIElementAttribute, &field);
    CFRelease(app);
    if (field_err != kAXErrorSuccess || !field || CFGetTypeID(field) != AXUIElementGetTypeID()) {
        if (field) CFRelease(field);
        return 0;
    }
    pid_t pid = 0;
    AXError fpid_err = AXUIElementGetPid((AXUIElementRef)field, &pid);
    if (fpid_err != kAXErrorSuccess || pid <= 0 || pid == self_pid) {
        CFRelease(field);
        return 0;
    }
    AXUIElementSetMessagingTimeout((AXUIElementRef)field, 0.1);
    AXError role_err = AXUIElementCopyAttributeValue((AXUIElementRef)field, kAXSubroleAttribute, &role);
    uint64_t stamp = (role_err == kAXErrorSuccess && role && CFEqual(role, kAXSecureTextFieldSubrole)) ? 0 :
        ((uint64_t)pid << 32) | (uint32_t)CFHash(field);
    if (role) CFRelease(role);
    CFRelease(field);
    return stamp;
}
