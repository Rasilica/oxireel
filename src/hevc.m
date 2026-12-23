// AVFoundation supplies decoded frames in presentation order. This bridge calls Rust
// synchronously while each CoreVideo pixel buffer is locked.
#import <AVFoundation/AVFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#include <stdint.h>
#include <string.h>
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
typedef int (*FFHEVCFrame)(void *, size_t, size_t, size_t, size_t,
                           const uint8_t *, size_t, const uint8_t *, size_t);
enum { OK = 0, UNSUPPORTED = 1, ERROR = 2, INVALID = 3 };
static int fail(char *error, size_t capacity, int status, NSString *message) {
    if (capacity) strlcpy(error, message.UTF8String ?: "HEVC decode failed", capacity);
    return status;
}
static BOOL validSize(size_t width, size_t height) {
    return width && height && !(width & 1) && !(height & 1) &&
           width <= 4096 && height <= 4096 && width * height <= 8294400;
}
static BOOL hevc(CMFormatDescriptionRef format) {
    FourCharCode type = CMFormatDescriptionGetMediaSubType(format);
    return type == kCMVideoCodecType_HEVC || type == 'hev1';
}
static int decodeFile(const char *input, int ten, FFHEVCFrame emit, void *context,
                      char *error, size_t capacity) {
    NSURL *url = [NSURL fileURLWithFileSystemRepresentation:input isDirectory:NO relativeToURL:nil];
    if (!url) return fail(error, capacity, INVALID, @"invalid input path");
    AVURLAsset *asset = [AVURLAsset URLAssetWithURL:url options:nil];
    AVAssetTrack *video = nil;
    CMFormatDescriptionRef format = NULL;
    for (AVAssetTrack *track in [asset tracksWithMediaType:AVMediaTypeVideo]) {
        for (id description in track.formatDescriptions) {
            CMFormatDescriptionRef candidate = (__bridge CMFormatDescriptionRef)description;
            if (candidate && hevc(candidate)) { video = track; format = candidate; break; }
        }
        if (video) break;
    }
    if (!video || !format) return fail(error, capacity, INVALID, @"no HEVC video track");
    CMVideoDimensions dimensions = CMVideoFormatDescriptionGetDimensions(format);
    if (dimensions.width <= 0 || dimensions.height <= 0 ||
        !validSize((size_t)dimensions.width, (size_t)dimensions.height))
        return fail(error, capacity, INVALID, @"invalid HEVC coded dimensions");
    CFTypeRef range = CMFormatDescriptionGetExtension(format, kCMFormatDescriptionExtension_FullRangeVideo);
    BOOL full = range && CFGetTypeID(range) == CFBooleanGetTypeID() && CFBooleanGetValue(range);
    // A change of codec or range within a track would require per-description settings.
    for (id description in video.formatDescriptions) {
        CMFormatDescriptionRef candidate = (__bridge CMFormatDescriptionRef)description;
        CFTypeRef candidateRange = CMFormatDescriptionGetExtension(candidate, kCMFormatDescriptionExtension_FullRangeVideo);
        BOOL candidateFull = candidateRange && CFGetTypeID(candidateRange) == CFBooleanGetTypeID() && CFBooleanGetValue(candidateRange);
        CMVideoDimensions size = CMVideoFormatDescriptionGetDimensions(candidate);
        if (size.width <= 0 || size.height <= 0 || !validSize((size_t)size.width, (size_t)size.height))
            return fail(error, capacity, INVALID, @"invalid HEVC coded dimensions");
        if (!hevc(candidate) || candidateFull != full)
            return fail(error, capacity, UNSUPPORTED, @"changing HEVC format or range is unsupported");
    }
    OSType pixel = ten ? (full ? kCVPixelFormatType_420YpCbCr10BiPlanarFullRange : kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange)
                        : (full ? kCVPixelFormatType_420YpCbCr8BiPlanarFullRange : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
    NSError *cause = nil;
    AVAssetReader *reader = [[AVAssetReader alloc] initWithAsset:asset error:&cause];
    if (!reader) return fail(error, capacity, INVALID, cause.localizedDescription ?: @"cannot open HEVC input");
    NSDictionary *settings = @{ (__bridge id)kCVPixelBufferPixelFormatTypeKey: @(pixel), AVVideoAllowWideColorKey: @YES };
    AVAssetReaderTrackOutput *output = [[AVAssetReaderTrackOutput alloc] initWithTrack:video outputSettings:settings];
    if (!output) return fail(error, capacity, UNSUPPORTED, @"HEVC output format unavailable");
    output.alwaysCopiesSampleData = NO;
    if (![reader canAddOutput:output]) return fail(error, capacity, UNSUPPORTED, @"HEVC output format unavailable");
    [reader addOutput:output];
    if (![reader startReading]) return fail(error, capacity, ERROR, reader.error.localizedDescription ?: @"cannot start HEVC reader");
    size_t frames = 0;
    for (;;) {
        @autoreleasepool {
            CMSampleBufferRef sample = [output copyNextSampleBuffer];
            if (!sample) break;
            if (!CMSampleBufferGetNumSamples(sample)) { CFRelease(sample); continue; }
            CVPixelBufferRef buffer = CMSampleBufferGetImageBuffer(sample);
            if (!buffer || CVPixelBufferGetPixelFormatType(buffer) != pixel ||
                !CVPixelBufferIsPlanar(buffer) || CVPixelBufferGetPlaneCount(buffer) != 2) {
                CFRelease(sample);
                [reader cancelReading];
                return fail(error, capacity, INVALID, @"unexpected HEVC pixel format");
            }
            size_t w = CVPixelBufferGetWidth(buffer), h = CVPixelBufferGetHeight(buffer);
            size_t ys = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0);
            size_t uvs = CVPixelBufferGetBytesPerRowOfPlane(buffer, 1);
            size_t row = w * (ten ? 2 : 1);
            if (!validSize(w, h) || ys < row || uvs < row || ys > 65536 || uvs > 65536 ||
                CVPixelBufferGetWidthOfPlane(buffer, 0) < w || CVPixelBufferGetHeightOfPlane(buffer, 0) < h ||
                CVPixelBufferGetWidthOfPlane(buffer, 1) < w / 2 || CVPixelBufferGetHeightOfPlane(buffer, 1) < h / 2) {
                CFRelease(sample);
                [reader cancelReading];
                return fail(error, capacity, INVALID, @"invalid HEVC pixel buffer layout");
            }
            if (CVPixelBufferLockBaseAddress(buffer, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
                CFRelease(sample);
                [reader cancelReading];
                return fail(error, capacity, ERROR, @"cannot lock HEVC pixel buffer");
            }
            const uint8_t *y = CVPixelBufferGetBaseAddressOfPlane(buffer, 0);
            const uint8_t *uv = CVPixelBufferGetBaseAddressOfPlane(buffer, 1);
            int result = (!y || !uv) ? 1 : emit(context, w, h, ys, uvs, y, (h - 1) * ys + row,
                                                uv, (h / 2 - 1) * uvs + row);
            CVReturn unlock = CVPixelBufferUnlockBaseAddress(buffer, kCVPixelBufferLock_ReadOnly);
            CFRelease(sample);
            if (result || unlock != kCVReturnSuccess) {
                [reader cancelReading];
                return fail(error, capacity, ERROR, @"cannot write HEVC frame or unlock pixel buffer");
            }
            frames++;
        }
    }
    if (reader.status != AVAssetReaderStatusCompleted)
        return fail(error, capacity, ERROR, reader.error.localizedDescription ?: @"HEVC reader did not complete");
    if (!frames) return fail(error, capacity, INVALID, @"HEVC track has no decoded frames");
    return OK;
}
int ff_hevc_decode(const char *input, int ten, FFHEVCFrame emit, void *context,
                   char *error, size_t capacity) {
    @autoreleasepool {
        @try {
            if (!input || !emit || !context || (!error && capacity)) return ERROR;
            return decodeFile(input, ten, emit, context, error, capacity);
        } @catch (NSException *exception) {
            return fail(error, capacity, ERROR, exception.reason ?: @"HEVC decoder exception");
        }
    }
}