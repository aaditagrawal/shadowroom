// Stands in for wgpu-native's <webgpu/wgpu.h> so BloodUI's wgpu_linux.c builds against Dawn.
// The calls below differ between the two libraries; the Blood adapter bridges them.
#pragma once
#include <stdbool.h>
#include <webgpu/webgpu.h>

#ifdef __cplusplus
extern "C" {
#endif

// The only wgpu-native extension the renderer calls. `submission` is ignored.
WGPU_EXPORT WGPUBool wgpuDevicePoll(WGPUDevice device, WGPUBool wait, const uint64_t *submission);

WGPU_EXPORT WGPUInstance bloodDawnCreateInstance(const WGPUInstanceDescriptor *desc);
WGPU_EXPORT WGPUSurface  bloodDawnCreateSurface(WGPUInstance instance, const WGPUSurfaceDescriptor *desc);
WGPU_EXPORT WGPUFuture   bloodDawnRequestAdapter(WGPUInstance instance, const WGPURequestAdapterOptions *opts, WGPURequestAdapterCallbackInfo cb);
WGPU_EXPORT WGPUFuture   bloodDawnRequestDevice(WGPUAdapter adapter, const WGPUDeviceDescriptor *desc, WGPURequestDeviceCallbackInfo cb);
WGPU_EXPORT WGPUFuture   bloodDawnPopErrorScope(WGPUDevice device, WGPUPopErrorScopeCallbackInfo cb);

#ifdef __cplusplus
}
#endif

#ifndef BLOOD_DAWN_COMPAT_IMPL
#define wgpuCreateInstance        bloodDawnCreateInstance
#define wgpuInstanceCreateSurface bloodDawnCreateSurface
#define wgpuInstanceRequestAdapter bloodDawnRequestAdapter
#define wgpuAdapterRequestDevice  bloodDawnRequestDevice
#define wgpuDevicePopErrorScope   bloodDawnPopErrorScope
#endif
