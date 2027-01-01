// This file is used with -fsyntax-only. Compare the Blood-generated header
// with the exact Dawn SDK used for this build, including the callback ABI.
#include <stddef.h>
#include <dawn/webgpu.h>
#include "adapter.h"

#define SHAPE(local, sdk) \
    _Static_assert(sizeof(photonic_dawn_##local) == sizeof(WGPU##sdk), #sdk " size"); \
    _Static_assert(_Alignof(photonic_dawn_##local) == _Alignof(WGPU##sdk), #sdk " alignment")
#define FIELD(local, f, sdk, member) \
    _Static_assert(offsetof(photonic_dawn_##local, f) == offsetof(WGPU##sdk, member), #sdk "." #member)
#define CALLBACK(sdk) \
    SHAPE(Callback, sdk); \
    FIELD(Callback, next, sdk, nextInChain); \
    FIELD(Callback, mode, sdk, mode); \
    FIELD(Callback, callback, sdk, callback); \
    FIELD(Callback, user1, sdk, userdata1); \
    FIELD(Callback, user2, sdk, userdata2)

CALLBACK(RequestAdapterCallbackInfo);
CALLBACK(RequestDeviceCallbackInfo);
CALLBACK(PopErrorScopeCallbackInfo);
CALLBACK(QueueWorkDoneCallbackInfo);
CALLBACK(DeviceLostCallbackInfo);
SHAPE(Message, StringView);
FIELD(Message, data, StringView, data);
FIELD(Message, length, StringView, length);
SHAPE(Instance, InstanceDescriptor);
FIELD(Instance, next, InstanceDescriptor, nextInChain);
FIELD(Instance, count, InstanceDescriptor, requiredFeatureCount);
FIELD(Instance, features, InstanceDescriptor, requiredFeatures);
FIELD(Instance, limits, InstanceDescriptor, requiredLimits);
SHAPE(Options, RequestAdapterOptions);
FIELD(Options, next, RequestAdapterOptions, nextInChain);
FIELD(Options, level, RequestAdapterOptions, featureLevel);
FIELD(Options, power, RequestAdapterOptions, powerPreference);
FIELD(Options, fallback, RequestAdapterOptions, forceFallbackAdapter);
FIELD(Options, backend, RequestAdapterOptions, backendType);
FIELD(Options, surface, RequestAdapterOptions, compatibleSurface);
SHAPE(Device, DeviceDescriptor);
FIELD(Device, next, DeviceDescriptor, nextInChain);
FIELD(Device, label, DeviceDescriptor, label.data);
FIELD(Device, length, DeviceDescriptor, label.length);
FIELD(Device, count, DeviceDescriptor, requiredFeatureCount);
FIELD(Device, features, DeviceDescriptor, requiredFeatures);
FIELD(Device, limits, DeviceDescriptor, requiredLimits);
FIELD(Device, queue_next, DeviceDescriptor, defaultQueue.nextInChain);
FIELD(Device, queue_label, DeviceDescriptor, defaultQueue.label.data);
FIELD(Device, queue_length, DeviceDescriptor, defaultQueue.label.length);
FIELD(Device, lost, DeviceDescriptor, deviceLostCallbackInfo);
FIELD(Device, errors, DeviceDescriptor, uncapturedErrorCallbackInfo);
SHAPE(Surface, SurfaceDescriptor);
FIELD(Surface, next, SurfaceDescriptor, nextInChain);
FIELD(Surface, label, SurfaceDescriptor, label.data);
FIELD(Surface, length, SurfaceDescriptor, label.length);
_Static_assert(sizeof(void *) == 8 && sizeof(WGPUFuture) == 8 && offsetof(WGPUFuture, id) == 0);
_Static_assert(sizeof(WGPUFutureWaitInfo) == 16 && offsetof(WGPUFutureWaitInfo, completed) == 8);
_Static_assert(offsetof(WGPUChainedStruct, sType) == 8 && offsetof(WGPUSurfaceSourceXCBWindow, window) == 24);
_Static_assert(sizeof(WGPUSurfaceSourceXlibWindow) == 32 && offsetof(WGPUSurfaceSourceXlibWindow, display) == 16
               && offsetof(WGPUSurfaceSourceXlibWindow, window) == 24);
_Static_assert(WGPUInstanceFeatureName_TimedWaitAny == 1 && WGPUCallbackMode_WaitAnyOnly == 1 && WGPUWaitStatus_Success == 1);
_Static_assert(WGPUPowerPreference_LowPower == 1 && WGPUPowerPreference_HighPerformance == 2);
_Static_assert(WGPUDeviceLostReason_Destroyed == 2 && WGPUDeviceLostReason_CallbackCancelled == 3);
_Static_assert(WGPUPopErrorScopeStatus_Error == 3 && WGPUErrorType_Unknown == 5);
_Static_assert(WGPUSType_SurfaceSourceXlibWindow == 6 && WGPUSType_SurfaceSourceXCBWindow == 9);
