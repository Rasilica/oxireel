// Hardware H.264 or HEVC (+ optional AAC) MP4 export through AVAssetReader/AVAssetWriter.
// ff_hardware_filter adds a GPU CoreImage (Metal) resize + brightness/contrast stage between
// reader and writer through AVAssetReaderVideoCompositionOutput; links CoreImage too.
// VideoToolbox must supply a hardware encoder; there is no software fallback.
// Build with ARC and -fblocks; links AVFoundation VideoToolbox Foundation CoreMedia CoreVideo AudioToolbox CoreImage.
#import <AVFoundation/AVFoundation.h>
#import <CoreImage/CoreImage.h>
#import <Metal/Metal.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>
#include <math.h>
#include <stdatomic.h>
#include <string.h>

// Reading tracks synchronously is fine for local files, and the async API needs macOS 12+.
#pragma clang diagnostic ignored "-Wdeprecated-declarations"

// Must match the status codes in hardware.rs.
enum { FF_HW_OK = 0, FF_HW_UNSUPPORTED = 1, FF_HW_ERROR = 2, FF_HW_INVALID = 3 };

// Which 10-bit HEVC Main10 mode an export uses; OFF is the existing 8-bit paths.
enum { FF_MAIN10_OFF = 0, FF_MAIN10_SDR = 1, FF_MAIN10_HDR = 2 };

static const int MAX_DIMENSION = 16384;
static const int MIN_FILTER_SIDE = 16;
static const int MAX_FILTER_SIDE = 8192;
static const long MAX_FILTER_PIXELS = 33554432;
static const int MAX_BRIGHTNESS = 100;
static const int MAX_CONTRAST = 300;
static const int STALL_SECONDS = 60;   // no sample appended for this long means a hung encoder
static const int FINISH_SECONDS = 120; // finishWriting flushes the encoder and writes the moov atom
static const double BITS_PER_PIXEL = 0.1;
static const double DEFAULT_FPS = 30.0;
static const double MAX_AAC_RATE = 48000.0;

// Target size and CoreImage color controls for one filtered export.
typedef struct {
    int32_t width, height, brightness, contrast;
} FFFilter;

static int fail(char *error, size_t capacity, int status, NSString *message) {
    if (capacity > 0) strlcpy(error, message.UTF8String, capacity);
    return status;
}

static NSString *describe(NSString *what, NSError *cause) {
    return cause ? [NSString stringWithFormat:@"%@: %@", what, cause.localizedDescription] : what;
}

// Shared by the pump blocks and the waiting thread. The first failure wins.
@interface FFExport : NSObject {
@public
    _Atomic long progress;
}
- (void)fail:(NSString *)message;
- (NSString *)failure;
@end

@implementation FFExport {
    NSString *_failure;
}
- (void)fail:(NSString *)message {
    @synchronized(self) {
        if (!_failure) _failure = message;
    }
}
- (NSString *)failure {
    @synchronized(self) {
        return _failure;
    }
}
@end

// Moves samples from one reader output to one writer input on its own queue. Every exit path
// marks the input finished and leaves the group, so the waiter can never block forever on it.
static void pump(FFExport *state, AVAssetReader *reader, AVAssetReaderOutput *output,
                 AVAssetWriter *writer, AVAssetWriterInput *input, dispatch_queue_t queue,
                 dispatch_group_t group) {
    dispatch_group_enter(group);
    __block BOOL done = NO;
    [input requestMediaDataWhenReadyOnQueue:queue usingBlock:^{
        while (!done && input.isReadyForMoreMediaData) {
            CMSampleBufferRef sample = [output copyNextSampleBuffer];
            NSString *problem = nil;
            if (!sample) {
                if (reader.status == AVAssetReaderStatusFailed)
                    problem = describe(@"cannot read input", reader.error);
            } else {
                BOOL appended = [input appendSampleBuffer:sample];
                CFRelease(sample);
                if (!appended) problem = describe(@"cannot write output", writer.error);
            }
            if (sample && !problem) {
                atomic_fetch_add(&state->progress, 1);
                continue;
            }
            if (problem) {
                [state fail:problem];
                [reader cancelReading];
            }
            done = YES;
            [input markAsFinished];
            dispatch_group_leave(group);
        }
    }];
}

// Creating a real compression session is the only reliable way to learn that VideoToolbox
// has a hardware encoder for the requested codec, since AVAssetWriter reports that late and vaguely.
static OSStatus probeHardware(int32_t width, int32_t height, CMVideoCodecType codec, int main10) {
    NSDictionary *spec = @{
        (__bridge id)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder : @YES
    };
    // Main10 must be probed with P010 input and the Main10 profile, or an 8-bit-only encoder passes.
    NSDictionary *source = main10 ? @{
        (__bridge id)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange)
    } : nil;
    VTCompressionSessionRef session = NULL;
    OSStatus status = VTCompressionSessionCreate(NULL, width, height, codec,
                                                 (__bridge CFDictionaryRef)spec,
                                                 (__bridge CFDictionaryRef)source, NULL, NULL,
                                                 NULL, &session);
    if (status == noErr && session && main10)
        status = VTSessionSetProperty(session, kVTCompressionPropertyKey_ProfileLevel,
                                      kVTProfileLevel_HEVC_Main10_AutoLevel);
    if (session) {
        VTCompressionSessionInvalidate(session);
        CFRelease(session);
    }
    return status;
}

// BT.2020 + PQ for HDR, BT.709 for SDR. The writer stamps these on the output track.
static NSDictionary *colorTags(BOOL hdr) {
    return @{
        AVVideoColorPrimariesKey : hdr ? AVVideoColorPrimaries_ITU_R_2020 : AVVideoColorPrimaries_ITU_R_709_2,
        AVVideoTransferFunctionKey : hdr ? AVVideoTransferFunction_SMPTE_ST_2084_PQ
                                         : AVVideoTransferFunction_ITU_R_709_2,
        AVVideoYCbCrMatrixKey : hdr ? AVVideoYCbCrMatrix_ITU_R_2020 : AVVideoYCbCrMatrix_ITU_R_709_2,
    };
}

static id formatExtension(CMFormatDescriptionRef format, CFStringRef key) {
    return format ? (__bridge id)CMFormatDescriptionGetExtension(format, key) : nil;
}

// True when `format` is tagged BT.2020 primaries, PQ transfer and BT.2020 non-constant matrix.
// Untagged or partially tagged formats do not match.
static BOOL isPQ2020(CMFormatDescriptionRef format) {
    return [formatExtension(format, kCMFormatDescriptionExtension_ColorPrimaries)
               isEqual:(__bridge id)kCMFormatDescriptionColorPrimaries_ITU_R_2020] &&
           [formatExtension(format, kCMFormatDescriptionExtension_TransferFunction)
               isEqual:(__bridge id)kCMFormatDescriptionTransferFunction_SMPTE_ST_2084_PQ] &&
           [formatExtension(format, kCMFormatDescriptionExtension_YCbCrMatrix)
               isEqual:(__bridge id)kCMFormatDescriptionYCbCrMatrix_ITU_R_2020];
}

// True for any HDR transfer function (PQ or HLG), which an SDR-tagged export would mislabel.
static BOOL hasHDRTransfer(CMFormatDescriptionRef format) {
    id transfer = formatExtension(format, kCMFormatDescriptionExtension_TransferFunction);
    return [transfer isEqual:(__bridge id)kCMFormatDescriptionTransferFunction_SMPTE_ST_2084_PQ] ||
           [transfer isEqual:(__bridge id)kCMFormatDescriptionTransferFunction_ITU_R_2100_HLG];
}

// Re-reads the finished file: the first video track must carry the tags the writer was asked for
// (PQ/BT.2020 for HDR, a non-HDR transfer for SDR).
static BOOL outputTagsOK(NSURL *target, BOOL hdr) {
    AVURLAsset *asset = [AVURLAsset URLAssetWithURL:target options:nil];
    AVAssetTrack *video = [asset tracksWithMediaType:AVMediaTypeVideo].firstObject;
    CMFormatDescriptionRef format = (__bridge CMFormatDescriptionRef)video.formatDescriptions.firstObject;
    return hdr ? isPQ2020(format) : (format && !hasHDRTransfer(format));
}

static NSDictionary *videoSettings(int32_t width, int32_t height, double fps, BOOL hevc, int main10) {
    double rate = fps > 0 ? fps : DEFAULT_FPS;
    double bitrate = fmax(500000.0, fmin(200000000.0, (double)width * height * rate * BITS_PER_PIXEL));
    NSMutableDictionary *settings = [@{
        AVVideoCodecKey : hevc ? AVVideoCodecTypeHEVC : AVVideoCodecTypeH264,
        AVVideoWidthKey : @(width),
        AVVideoHeightKey : @(height),
        AVVideoEncoderSpecificationKey : @{
            (__bridge id)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder : @YES
        },
        AVVideoCompressionPropertiesKey : hevc
            ? @{ AVVideoAverageBitRateKey : @((long)bitrate) }
            : @{ AVVideoAverageBitRateKey : @((long)bitrate),
                 AVVideoProfileLevelKey : AVVideoProfileLevelH264HighAutoLevel },
    } mutableCopy];
    if (main10) {
        settings[AVVideoCompressionPropertiesKey] = @{
            AVVideoAverageBitRateKey : @((long)bitrate),
            AVVideoProfileLevelKey : (__bridge id)kVTProfileLevel_HEVC_Main10_AutoLevel,
        };
        settings[AVVideoColorPropertiesKey] = colorTags(main10 == FF_MAIN10_HDR);
    }
    return settings;
}

// Mixes every audio track to 16-bit PCM (at most stereo, at most the AAC rate limit) and
// returns the matching AAC writer settings through `aac`.
static AVAssetReaderOutput *audioOutput(NSArray<AVAssetTrack *> *tracks, NSDictionary **aac) {
    CMFormatDescriptionRef format = (__bridge CMFormatDescriptionRef)tracks[0].formatDescriptions.firstObject;
    const AudioStreamBasicDescription *basic =
        format ? CMAudioFormatDescriptionGetStreamBasicDescription(format) : NULL;
    double rate = basic && basic->mSampleRate > 0 ? fmin(basic->mSampleRate, MAX_AAC_RATE) : 44100.0;
    int channels = basic && basic->mChannelsPerFrame > 0 ? (int)MIN(basic->mChannelsPerFrame, 2u) : 2;
    *aac = @{
        AVFormatIDKey : @(kAudioFormatMPEG4AAC),
        AVSampleRateKey : @(rate),
        AVNumberOfChannelsKey : @(channels),
        AVEncoderBitRateKey : @((rate >= 32000.0 ? 64000 : 32000) * channels),
    };
    return [AVAssetReaderAudioMixOutput assetReaderAudioMixOutputWithAudioTracks:tracks audioSettings:@{
        AVFormatIDKey : @(kAudioFormatLinearPCM),
        AVSampleRateKey : @(rate),
        AVNumberOfChannelsKey : @(channels),
        AVLinearPCMBitDepthKey : @16,
        AVLinearPCMIsFloatKey : @NO,
        AVLinearPCMIsBigEndianKey : @NO,
        AVLinearPCMIsNonInterleaved : @NO,
    }];
}

// Waits for every pump, giving up once no sample has moved for STALL_SECONDS.
static BOOL waitForPumps(FFExport *state, dispatch_group_t group, AVAssetReader *reader,
                         AVAssetWriter *writer) {
    long last = -1;
    int idle = 0;
    while (dispatch_group_wait(group, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC)) != 0) {
        long now = atomic_load(&state->progress);
        idle = now == last ? idle + 1 : 0;
        last = now;
        if (idle >= STALL_SECONDS) {
            [state fail:@"hardware encoder stalled"];
            [reader cancelReading];
            [writer cancelWriting];
            return NO;
        }
    }
    return YES;
}

static int abortExport(AVAssetReader *reader, AVAssetWriter *writer, char *error, size_t capacity,
                       int status, NSString *message) {
    [reader cancelReading];
    [writer cancelWriting];
    return fail(error, capacity, status, message);
}

// Builds a composition that renders every source frame through CoreImage on the GPU: one
// Lanczos resize to the target size, then CIColorControls. Frames are produced one at a time
// as the writer asks for them, so memory stays bounded even for 8K sources.
static AVVideoComposition *filterComposition(AVAsset *asset, const FFFilter *filter) {
    const CGFloat width = filter->width, height = filter->height;
    const double brightness = filter->brightness / 100.0, contrast = filter->contrast / 100.0;
    const BOOL adjusts = filter->brightness != 0 || filter->contrast != 100;
    id<MTLDevice> device = MTLCreateSystemDefaultDevice();
    if (!device) return nil;
    CIContext *context = [CIContext contextWithMTLDevice:device options:@{kCIContextCacheIntermediates: @NO}];
    if (!context) return nil;
    AVVideoComposition *base = [AVVideoComposition
        videoCompositionWithAsset:asset
     applyingCIFiltersWithHandler:^(AVAsynchronousCIImageFilteringRequest *request) {
        CIImage *source = request.sourceImage;
        CGRect extent = source.extent;
        // Fit by extent so the result is right whether or not AVFoundation pre-scaled the frame.
        CGFloat scaleY = height / extent.size.height;
        CGFloat scaleX = width / extent.size.width;
        CIImage *image = [source imageByApplyingTransform:CGAffineTransformMakeTranslation(
                                                              -extent.origin.x, -extent.origin.y)];
        image = [image imageByApplyingFilter:@"CILanczosScaleTransform"
                         withInputParameters:@{
                             kCIInputScaleKey : @(scaleY),
                             kCIInputAspectRatioKey : @(scaleX / scaleY),
                         }];
        if (adjusts)
            image = [image imageByApplyingFilter:@"CIColorControls"
                             withInputParameters:@{
                                 kCIInputBrightnessKey : @(brightness),
                                 kCIInputContrastKey : @(contrast),
                             }];
        [request finishWithImage:[image imageByCroppingToRect:CGRectMake(0, 0, width, height)]
                         context:context];
    }];
    AVMutableVideoComposition *composition = [base mutableCopy];
    composition.renderSize = CGSizeMake(width, height);
    return composition;
}

// `input` and `output` are NUL-terminated file system paths. `output` must not exist. A NULL
// `filter` copies the source size; otherwise the video is resized and adjusted (HEVC callers only).
// On any non-zero status, `error` holds a NUL-terminated message and no output file remains.
// `main10` is an FF_MAIN10_* mode; any mode but OFF encodes HEVC Main10 from P010 frames and
// ignores `hevc`/`filter`.
static int exportMedia(const char *input, const char *output, int hevc, int lowDelay, int main10,
                       const FFFilter *filter, char *error, size_t capacity) {
    @autoreleasepool {
        NSURL *source = [NSURL fileURLWithFileSystemRepresentation:input isDirectory:NO relativeToURL:nil];
        NSURL *target = [NSURL fileURLWithFileSystemRepresentation:output isDirectory:NO relativeToURL:nil];
        if (!source || !target) return fail(error, capacity, FF_HW_INVALID, @"invalid path");

        AVURLAsset *asset = [AVURLAsset URLAssetWithURL:source options:nil];
        AVAssetTrack *video = [asset tracksWithMediaType:AVMediaTypeVideo].firstObject;
        if (!video) return fail(error, capacity, FF_HW_INVALID, @"input has no readable video track");
        CGSize size = video.naturalSize;
        if (!(size.width >= 1 && size.height >= 1 && size.width <= MAX_DIMENSION &&
              size.height <= MAX_DIMENSION))
            return fail(error, capacity, FF_HW_INVALID, @"unsupported video dimensions");
        // 4:2:0 needs even dimensions; rounding up stretches by at most one pixel.
        int32_t width = filter ? filter->width : ((int32_t)ceil(size.width) + 1) & ~1;
        int32_t height = filter ? filter->height : ((int32_t)ceil(size.height) + 1) & ~1;
        if (main10) {
            hevc = 1;
            CMFormatDescriptionRef sourceFormat = (__bridge CMFormatDescriptionRef)video.formatDescriptions.firstObject;
            if (main10 == FF_MAIN10_HDR && !isPQ2020(sourceFormat))
                return fail(error, capacity, FF_HW_INVALID,
                            @"HDR needs a source tagged BT.2020 primaries, PQ transfer and BT.2020 non-constant matrix");
            if (main10 == FF_MAIN10_SDR && hasHDRTransfer(sourceFormat))
                return fail(error, capacity, FF_HW_INVALID, @"SDR Main10 cannot take a PQ or HLG source");
        }
        NSString *codecName = main10 ? @"HEVC Main10" : hevc ? @"HEVC" : @"H.264";
        OSStatus hardware = probeHardware(width, height, hevc ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264, main10);
        if (hardware != noErr)
            return fail(error, capacity, FF_HW_UNSUPPORTED,
                        [NSString stringWithFormat:@"hardware %@ encoder unavailable (OSStatus %d)", codecName, (int)hardware]);

        NSError *cause = nil;
        AVAssetReader *reader = [AVAssetReader assetReaderWithAsset:asset error:&cause];
        if (!reader) return fail(error, capacity, FF_HW_ERROR, describe(@"cannot open input", cause));
        cause = nil;
        AVAssetWriter *writer = [AVAssetWriter assetWriterWithURL:target fileType:AVFileTypeMPEG4 error:&cause];
        if (!writer) return fail(error, capacity, FF_HW_ERROR, describe(@"cannot create output", cause));
        writer.shouldOptimizeForNetworkUse = YES;

        NSMutableArray<NSArray *> *pairs = [NSMutableArray array];
        AVAssetReaderOutput *videoOut = nil;
        if (filter) {
            AVVideoComposition *composition = filterComposition(asset, filter);
            if (!composition) return fail(error, capacity, FF_HW_ERROR, @"cannot build the filter chain");
            // BGRA is the format CoreImage compositions always deliver; the encoder converts it.
            AVAssetReaderVideoCompositionOutput *composed = [AVAssetReaderVideoCompositionOutput
                assetReaderVideoCompositionOutputWithVideoTracks:@[ video ]
                                                   videoSettings:@{
                                                       (__bridge id)kCVPixelBufferPixelFormatTypeKey :
                                                           @(kCVPixelFormatType_32BGRA)
                                                   }];
            composed.videoComposition = composition;
            videoOut = composed;
        } else {
            videoOut = [AVAssetReaderTrackOutput
                assetReaderTrackOutputWithTrack:video
                                 outputSettings:@{
                                     (__bridge id)kCVPixelBufferPixelFormatTypeKey :
                                         @(main10 ? kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
                                                  : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange)
                                 }];
        }
        videoOut.alwaysCopiesSampleData = NO;
        NSDictionary *videoConfig = videoSettings(width, height, video.nominalFrameRate, hevc != 0, main10);
        if (lowDelay) {
            NSMutableDictionary *settings = [videoConfig mutableCopy];
            NSMutableDictionary *compression = [videoConfig[AVVideoCompressionPropertiesKey] mutableCopy];
            compression[AVVideoAllowFrameReorderingKey] = @NO;
            settings[AVVideoCompressionPropertiesKey] = compression;
            videoConfig = settings;
        }
        if (![writer canApplyOutputSettings:videoConfig forMediaType:AVMediaTypeVideo])
            return fail(error, capacity, FF_HW_UNSUPPORTED,
                        [NSString stringWithFormat:@"output settings rejected for %@", codecName]);
        AVAssetWriterInput *videoIn = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo
                                                                         outputSettings:videoConfig];
        // The composition already applies the rotation, so filtered frames are upright.
        videoIn.transform = filter ? CGAffineTransformIdentity : video.preferredTransform;
        videoIn.expectsMediaDataInRealTime = NO;
        [pairs addObject:@[ videoOut, videoIn, @"ff.hardware.video" ]];

        NSArray<AVAssetTrack *> *audio = [asset tracksWithMediaType:AVMediaTypeAudio];
        if (audio.count > 0) {
            NSDictionary *aac = nil;
            AVAssetReaderOutput *audioOut = audioOutput(audio, &aac);
            if (![writer canApplyOutputSettings:aac forMediaType:AVMediaTypeAudio])
                return fail(error, capacity, FF_HW_ERROR, @"output settings rejected for AAC");
            AVAssetWriterInput *audioIn = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeAudio
                                                                             outputSettings:aac];
            audioIn.expectsMediaDataInRealTime = NO;
            [pairs addObject:@[ audioOut, audioIn, @"ff.hardware.audio" ]];
        }
        for (NSArray *pair in pairs) {
            if (![reader canAddOutput:pair[0]] || ![writer canAddInput:pair[1]])
                return fail(error, capacity, FF_HW_ERROR, @"cannot attach a media track");
            [reader addOutput:pair[0]];
            [writer addInput:pair[1]];
        }

        if (![writer startWriting])
            return fail(error, capacity, FF_HW_ERROR, describe(@"cannot start writing", writer.error));
        if (![reader startReading])
            return abortExport(reader, writer, error, capacity, FF_HW_ERROR,
                               describe(@"cannot start reading", reader.error));
        [writer startSessionAtSourceTime:kCMTimeZero];

        FFExport *state = [FFExport new];
        dispatch_group_t group = dispatch_group_create();
        for (NSArray *pair in pairs) {
            dispatch_queue_t queue = dispatch_queue_create([pair[2] UTF8String], DISPATCH_QUEUE_SERIAL);
            pump(state, reader, pair[0], writer, pair[1], queue, group);
        }
        if (!waitForPumps(state, group, reader, writer))
            return fail(error, capacity, FF_HW_ERROR, state.failure);
        if (!state.failure && reader.status != AVAssetReaderStatusCompleted)
            [state fail:describe(@"input read did not complete", reader.error)];
        if (state.failure) return abortExport(reader, writer, error, capacity, FF_HW_ERROR, state.failure);

        dispatch_semaphore_t finished = dispatch_semaphore_create(0);
        [writer finishWritingWithCompletionHandler:^{
            dispatch_semaphore_signal(finished);
        }];
        if (dispatch_semaphore_wait(finished, dispatch_time(DISPATCH_TIME_NOW, FINISH_SECONDS * NSEC_PER_SEC)) != 0)
            return abortExport(reader, writer, error, capacity, FF_HW_ERROR, @"finishing the output timed out");
        if (writer.status != AVAssetWriterStatusCompleted)
            return fail(error, capacity, FF_HW_ERROR, describe(@"cannot finish output", writer.error));
        // The caller discards the partial file on any failure status.
        if (main10 && !outputTagsOK(target, main10 == FF_MAIN10_HDR))
            return fail(error, capacity, FF_HW_ERROR,
                        main10 == FF_MAIN10_HDR ? @"output lost its BT.2020 PQ color tags"
                                                : @"output carries an HDR transfer function");
        return FF_HW_OK;
    }
}

int ff_hardware_export(const char *input, const char *output, int hevc, int lowDelay, char *error, size_t capacity) {
    return exportMedia(input, output, hevc, lowDelay, FF_MAIN10_OFF, NULL, error, capacity);
}

// Hardware HEVC Main10 + AAC from P010 frames. `hdr` requires a PQ/BT.2020 source and keeps those
// tags; otherwise the output is BT.709 SDR and a PQ/HLG source is rejected. No fallback.
int ff_hardware_main10(const char *input, const char *output, int hdr, char *error, size_t capacity) {
    return exportMedia(input, output, 1, 0, hdr ? FF_MAIN10_HDR : FF_MAIN10_SDR, NULL, error, capacity);
}

// Resizes to an even width x height (16..8192, at most 33554432 pixels), applies brightness
// (-100..100) and contrast (0..300 percent) on the GPU, then encodes hardware HEVC + AAC.
int ff_hardware_filter(const char *input, const char *output, int width, int height, int brightness,
                       int contrast, char *error, size_t capacity) {
    BOOL sides = width >= MIN_FILTER_SIDE && width <= MAX_FILTER_SIDE && height >= MIN_FILTER_SIDE &&
                 height <= MAX_FILTER_SIDE && width % 2 == 0 && height % 2 == 0;
    if (!sides || (long)width * height > MAX_FILTER_PIXELS || brightness < -MAX_BRIGHTNESS || brightness > MAX_BRIGHTNESS ||
        contrast < 0 || contrast > MAX_CONTRAST)
        return fail(error, capacity, FF_HW_INVALID, @"filter arguments out of range");
    FFFilter filter = {width, height, brightness, contrast};
    return exportMedia(input, output, 1, 0, FF_MAIN10_OFF, &filter, error, capacity);
}
