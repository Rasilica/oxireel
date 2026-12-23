#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <dispatch/dispatch.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

// Must match the status codes in gpu.rs.
enum { FF_OK = 0, FF_NO_DEVICE = 1, FF_FAILED = 2 };

static NSString *const kKernel =
    @"#include <metal_stdlib>\n"
     "using namespace metal;\n"
     "kernel void invert(device uchar *bytes [[buffer(0)]],\n"
     "                   constant uint &length [[buffer(1)]],\n"
     "                   uint index [[thread_position_in_grid]]) {\n"
     "    if (index < length) bytes[index] = ~bytes[index];\n"
     "}\n"
     // params = (brightness, contrast). int division truncates toward zero, like the Rust oracle.
     "kernel void adjust(device uchar *bytes [[buffer(0)]],\n"
     "                   constant uint &length [[buffer(1)]],\n"
     "                   constant int2 &params [[buffer(2)]],\n"
     "                   uint index [[thread_position_in_grid]]) {\n"
     "    if (index >= length) return;\n"
     "    int value = ((int(bytes[index]) - 128) * params.y) / 100 + 128 + params.x;\n"
     "    bytes[index] = uchar(clamp(value, 0, 255));\n"
     "}\n"
     // Linear output index selects Y, U, or V; each plane has its own dimensions.
     "kernel void resize420(device const uchar *src [[buffer(0)]],\n"
     "                      device uchar *dst [[buffer(1)]],\n"
     "                      constant uint4 &dims [[buffer(2)]],\n"
     "                      uint i [[thread_position_in_grid]]) {\n"
     "    uint sw = dims.x, sh = dims.y, dw = dims.z, dh = dims.w;\n"
     "    uint sy = sw * sh, dy = dw * dh, dc = dy / 4;\n"
     "    if (i >= dy + 2 * dc) return;\n"
     "    uint so = 0, offset = i;\n"
     "    if (i >= dy) {\n"
     "        uint plane = (i - dy) / dc;\n"
     "        offset = (i - dy) % dc; so = sy + plane * (sy / 4);\n"
     "        sw /= 2; sh /= 2; dw /= 2; dh /= 2;\n"
     "    }\n"
     "    uint x = offset % dw, y = offset / dw;\n"
     "    float fx = clamp((float(x) + 0.5f) * float(sw) / float(dw) - 0.5f, 0.0f, float(sw - 1));\n"
     "    float fy = clamp((float(y) + 0.5f) * float(sh) / float(dh) - 0.5f, 0.0f, float(sh - 1));\n"
     "    uint x0 = uint(fx), y0 = uint(fy), x1 = min(x0 + 1, sw - 1), y1 = min(y0 + 1, sh - 1);\n"
     "    float a = mix(float(src[so + y0 * sw + x0]), float(src[so + y0 * sw + x1]), fx - float(x0));\n"
     "    float b = mix(float(src[so + y1 * sw + x0]), float(src[so + y1 * sw + x1]), fx - float(x0));\n"
     "    dst[i] = uchar(round(mix(a, b, fy - float(y0))));\n"
     "}\n";

static int fail(char *error, size_t capacity, NSString *what, NSError *cause) {
    snprintf(error, capacity, "%s: %s", what.UTF8String,
             cause ? cause.localizedDescription.UTF8String : "no details");
    return FF_FAILED;
}

// ARC retains these process-wide objects and initialization errors after dispatch_once returns.
static id<MTLDevice> device;
static id<MTLComputePipelineState> invertPipeline;
static id<MTLComputePipelineState> adjustPipeline;
static id<MTLComputePipelineState> resizePipeline;
static id<MTLCommandQueue> queue;
static int initializationStatus;
static NSString *initializationError;
static NSError *initializationCause;

// Records the failure in the initialization state and returns nil when the kernel is unusable.
static id<MTLComputePipelineState> makePipeline(id<MTLLibrary> library, NSString *name) {
    id<MTLFunction> function = [library newFunctionWithName:name];
    if (!function) {
        initializationStatus = FF_FAILED;
        initializationError = @"Metal kernel missing";
        return nil;
    }
    NSError *cause = nil;
    id<MTLComputePipelineState> state = [device newComputePipelineStateWithFunction:function
                                                                              error:&cause];
    if (!state) {
        initializationStatus = FF_FAILED;
        initializationError = @"Metal pipeline failed";
        initializationCause = cause;
    }
    return state;
}

static void initializeMetal(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        device = MTLCreateSystemDefaultDevice();
        if (!device) {
            initializationStatus = FF_NO_DEVICE;
            return;
        }
        NSError *cause = nil;
        id<MTLLibrary> library = [device newLibraryWithSource:kKernel options:nil error:&cause];
        if (!library) {
            initializationStatus = FF_FAILED;
            initializationError = @"Metal kernel compile failed";
            initializationCause = cause;
            return;
        }
        invertPipeline = makePipeline(library, @"invert");
        if (!invertPipeline) return;
        adjustPipeline = makePipeline(library, @"adjust");
        if (!adjustPipeline) return;
        resizePipeline = makePipeline(library, @"resize420");
        if (!resizePipeline) return;
        queue = [device newCommandQueue];
        if (!queue) {
            initializationStatus = FF_FAILED;
            initializationError = @"Metal allocation failed";
        }
    });
}

static int ready(char *error, size_t capacity) {
    initializeMetal();
    if (initializationStatus == FF_NO_DEVICE) {
        snprintf(error, capacity, "no Metal device");
        return FF_NO_DEVICE;
    }
    if (initializationStatus != FF_OK)
        return fail(error, capacity, initializationError, initializationCause);
    return FF_OK;
}

// Runs the kernel over the whole buffer. params (nil for none) is bound at index 2. The GPU is
// finished with the buffer by the time this returns.
static int dispatch(id<MTLComputePipelineState> pipeline, id<MTLBuffer> buffer,
                    const int32_t *params, char *error, size_t capacity) {
    id<MTLCommandBuffer> command = [queue commandBuffer];
    if (!command) return fail(error, capacity, @"Metal allocation failed", nil);
    // Created last: Metal aborts if an encoder is released without endEncoding.
    id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
    if (!encoder) return fail(error, capacity, @"Metal encoder failed", nil);

    NSUInteger length = buffer.length;
    uint32_t count = (uint32_t)length;
    NSUInteger width = pipeline.threadExecutionWidth;
    [encoder setComputePipelineState:pipeline];
    [encoder setBuffer:buffer offset:0 atIndex:0];
    [encoder setBytes:&count length:sizeof count atIndex:1];
    if (params) [encoder setBytes:params length:2 * sizeof *params atIndex:2];
    // Whole threadgroups work on every GPU; the kernel skips the overshoot.
    [encoder dispatchThreadgroups:MTLSizeMake((length + width - 1) / width, 1, 1)
            threadsPerThreadgroup:MTLSizeMake(width, 1, 1)];
    [encoder endEncoding];
    [command commit];
    [command waitUntilCompleted];
    if (command.status != MTLCommandBufferStatusCompleted)
        return fail(error, capacity, @"Metal dispatch failed", command.error);
    return FF_OK;
}

// Copies bytes into a shared buffer, runs the kernel, and copies back only on success.
// params selects the kernel: nil runs invert, otherwise adjust. It is chosen after ready()
// because the pipelines do not exist before initialization.
static int process(uint8_t *bytes, size_t length, const int32_t *params, char *error,
                   size_t capacity) {
    @autoreleasepool {
        int status = ready(error, capacity);
        if (status != FF_OK) return status;
        id<MTLComputePipelineState> pipeline = params ? adjustPipeline : invertPipeline;
        id<MTLBuffer> buffer = [device newBufferWithBytes:bytes
                                                   length:length
                                                  options:MTLResourceStorageModeShared];
        if (!buffer) return fail(error, capacity, @"Metal allocation failed", nil);
        status = dispatch(pipeline, buffer, params, error, capacity);
        if (status == FF_OK) memcpy(bytes, buffer.contents, length);
        return status;
    }
}

// length must be in 1...UINT32_MAX. bytes is written only when FF_OK is returned.
int ff_metal_invert(uint8_t *bytes, size_t length, char *error, size_t capacity) {
    return process(bytes, length, NULL, error, capacity);
}

// Same contract as ff_metal_invert. brightness is -255...255 and contrast 0...300.
int ff_metal_adjust(uint8_t *bytes, size_t length, int32_t brightness, int32_t contrast,
                    char *error, size_t capacity) {
    const int32_t params[2] = {brightness, contrast};
    return process(bytes, length, params, error, capacity);
}

// length must be in 1...UINT32_MAX. On FF_OK the caller owns *frame until ff_metal_frame_free,
// and *contents points to its length bytes of CPU-visible memory.
int ff_metal_frame_new(size_t length, void **frame, uint8_t **contents, char *error,
                       size_t capacity) {
    @autoreleasepool {
        int status = ready(error, capacity);
        if (status != FF_OK) return status;
        id<MTLBuffer> buffer = [device newBufferWithLength:length
                                                   options:MTLResourceStorageModeShared];
        if (!buffer || !buffer.contents)
            return fail(error, capacity, @"Metal allocation failed", nil);
        // Rust exposes these bytes as a slice, so they must be initialized.
        memset(buffer.contents, 0, length);
        *contents = buffer.contents;
        *frame = (__bridge_retained void *)buffer;
        return FF_OK;
    }
}

// The CPU must not touch the frame's contents during this call.
int ff_metal_frame_invert(void *frame, char *error, size_t capacity) {
    @autoreleasepool {
        return dispatch(invertPipeline, (__bridge id<MTLBuffer>)frame, NULL, error, capacity);
    }
}

void ff_metal_frame_free(void *frame) {
    @autoreleasepool {
        CFRelease(frame); // Balances __bridge_retained in ff_metal_frame_new.
    }
}

// Buffers must have the validated YUV420 sizes. Neither may be accessed until return.
int ff_metal_resize(void *source, void *dest, uint32_t sw, uint32_t sh,
                    uint32_t dw, uint32_t dh, char *error, size_t capacity) {
    @autoreleasepool {
        id<MTLBuffer> output = (__bridge id<MTLBuffer>)dest;
        id<MTLCommandBuffer> command = [queue commandBuffer];
        if (!command) return fail(error, capacity, @"Metal allocation failed", nil);
        id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
        if (!encoder) return fail(error, capacity, @"Metal encoder failed", nil);
        uint32_t dims[4] = {sw, sh, dw, dh};
        NSUInteger width = resizePipeline.threadExecutionWidth;
        [encoder setComputePipelineState:resizePipeline];
        [encoder setBuffer:(__bridge id<MTLBuffer>)source offset:0 atIndex:0];
        [encoder setBuffer:output offset:0 atIndex:1];
        [encoder setBytes:dims length:sizeof dims atIndex:2];
        [encoder dispatchThreadgroups:MTLSizeMake((output.length + width - 1) / width, 1, 1)
                threadsPerThreadgroup:MTLSizeMake(width, 1, 1)];
        [encoder endEncoding];
        [command commit];
        [command waitUntilCompleted];
        if (command.status != MTLCommandBufferStatusCompleted)
            return fail(error, capacity, @"Metal resize failed", command.error);
        return FF_OK;
    }
}
