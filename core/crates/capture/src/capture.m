#import <ApplicationServices/ApplicationServices.h>
#import <Foundation/Foundation.h>
#import <IOKit/IOKitLib.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#include <bsm/audit.h>
#include <dlfcn.h>
#include <unistd.h>

// The LaunchDaemon has no Quartz session. Match kernel audit credentials to
// the active console account, independently of the worker's IPC claims.
uint32_t desk_console(uint32_t peer_asid, uint32_t uid, int *locked) {
    @autoreleasepool {
        *locked = -1;
        uint32_t asid;
        if (peer_asid == 0) {
            auditinfo_addr_t info = {};
            if (getaudit_addr(&info,sizeof(info))) return 0;
            asid = info.ai_asid;
            uid = geteuid();
        } else {
            // Supplied by LOCAL_PEERTOKEN on the service's accepted socket.
            asid = peer_asid;
        }
        if (!uid || !asid) return 0;
        io_registry_entry_t root = IORegistryGetRootEntry(kIOMainPortDefault);
        if (!root) return 0;
        NSArray *users = CFBridgingRelease(IORegistryEntryCreateCFProperty(root,CFSTR("IOConsoleUsers"),NULL,0));
        NSNumber *globalLock = CFBridgingRelease(IORegistryEntryCreateCFProperty(root,CFSTR("IOConsoleLocked"),NULL,0));
        IOObjectRelease(root);
        if (![users isKindOfClass:NSArray.class]) return 0;
        for (NSDictionary *s in users) {
            if (![s isKindOfClass:NSDictionary.class] ||
                ![s[@"kCGSSessionUserIDKey"] isEqual:@(uid)] ||
                ![s[@"kCGSSessionAuditIDKey"] isEqual:@(asid)] ||
                ![s[@"kCGSSessionOnConsoleKey"] isEqual:@YES] ||
                ![s[@"kCGSessionLoginDoneKey"] isEqual:@YES]) continue;
            NSNumber *screenLock = s[@"CGSSessionScreenIsLocked"];
            if ([globalLock isEqual:@YES] || [screenLock isEqual:@YES]) *locked = 1;
            else if ([globalLock isEqual:@NO] && (!screenLock || [screenLock isEqual:@NO])) *locked = 0;
            return asid;
        }
        return 0;
    }
}

// macOS has no public call to lock the screen at once. Resolve the private
// entry point at run time so that a system without it fails gracefully.
int desk_lock_screen(void) {
    static int (*lock)(void) = NULL;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        void *login = dlopen("/System/Library/PrivateFrameworks/login.framework/login",
                             RTLD_LAZY | RTLD_LOCAL);
        if (login) lock = (int (*)(void))dlsym(login, "SACLockScreenImmediate");
    });
    return lock && lock() == 0;
}

int desk_permissions(int prompt) {
    @autoreleasepool {
        if (@available(macOS 14.0, *)) {
            BOOL screen = CGPreflightScreenCaptureAccess();
            // Input only posts events, which has its own grant. Either one
            // switches on in the same Accessibility pane.
            BOOL ax = AXIsProcessTrusted() || CGPreflightPostEventAccess();
            if (prompt && !screen) screen = CGRequestScreenCaptureAccess();
            if (prompt && !ax) {
                // The App Sandbox drops the Accessibility prompt and never
                // lists the app, so the user would find nothing to switch on.
                if (getenv("APP_SANDBOX_CONTAINER_ID")) {
                    ax = CGRequestPostEventAccess();
                } else {
                    NSDictionary *options = @{(__bridge NSString *)kAXTrustedCheckOptionPrompt:@YES};
                    ax = AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)options);
                }
            }
            return (int)screen | ((int)ax << 1);
        }
        return -1;
    }
}

uint32_t desk_dimensions(uint32_t *w, uint32_t *h) {
    CGDirectDisplayID display = CGMainDisplayID();
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(display);
    if (!mode) return 0;
    *w = (uint32_t)CGDisplayModeGetPixelWidth(mode);
    *h = (uint32_t)CGDisplayModeGetPixelHeight(mode);
    CGDisplayModeRelease(mode);
    return display;
}

void *desk_filter(uint32_t display) {
    @autoreleasepool {
        if (@available(macOS 14.0, *)) {
            dispatch_semaphore_t ready = dispatch_semaphore_create(0);
            __block SCContentFilter *filter = nil;
            [SCShareableContent getShareableContentWithCompletionHandler:^(SCShareableContent *content, NSError *error){
                if (!error) for (SCDisplay *d in content.displays) {
                    if (d.displayID == display) {
                        filter = [[SCContentFilter alloc] initWithDisplay:d excludingWindows:@[]];
                        break;
                    }
                }
                dispatch_semaphore_signal(ready);
            }];
            if (!dispatch_semaphore_wait(ready,dispatch_time(DISPATCH_TIME_NOW,2*NSEC_PER_SEC)))
                return (__bridge_retained void *)filter;
        }
        return NULL;
    }
}

void desk_free_filter(void *filter) {
    @autoreleasepool { (void)CFBridgingRelease(filter); }
}

// A single request per worker tick. No live sample queue can keep acquiring
// while paused. A late callback owns its sample and never sees Rust's buffer.
int desk_pixels(void *filter,uint32_t w,uint32_t h,uint8_t *dst) {
    @autoreleasepool {
        if (@available(macOS 14.0, *)) {
            SCStreamConfiguration *config = [SCStreamConfiguration new];
            config.width = w;
            config.height = h;
            config.pixelFormat = kCVPixelFormatType_32BGRA;
            config.showsCursor = YES;
            dispatch_semaphore_t ready = dispatch_semaphore_create(0);
            __block id image = nil;
            [SCScreenshotManager captureSampleBufferWithFilter:(__bridge SCContentFilter *)filter
                    configuration:config completionHandler:^(CMSampleBufferRef sample,NSError *error){
                if (sample && !error) image = (__bridge id)CMSampleBufferGetImageBuffer(sample);
                dispatch_semaphore_signal(ready);
            }];
            if (dispatch_semaphore_wait(ready,dispatch_time(DISPATCH_TIME_NOW,NSEC_PER_SEC))) return 0;
            CVPixelBufferRef pixels = (__bridge CVPixelBufferRef)image;
            if (!pixels || CVPixelBufferGetPixelFormatType(pixels) != kCVPixelFormatType_32BGRA ||
                CVPixelBufferGetWidth(pixels) != w || CVPixelBufferGetHeight(pixels) != h ||
                CVPixelBufferLockBaseAddress(pixels,kCVPixelBufferLock_ReadOnly)) return 0;
            const uint8_t *src = CVPixelBufferGetBaseAddress(pixels);
            size_t pitch = CVPixelBufferGetBytesPerRow(pixels);
            BOOL valid = src && pitch >= w*4;
            if (valid) for (size_t y=0;y<h;y++) memcpy(dst+y*w*4,src+y*pitch,w*4);
            CVPixelBufferUnlockBaseAddress(pixels,kCVPixelBufferLock_ReadOnly);
            return valid;
        }
        return 0;
    }
}
