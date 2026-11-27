#!/usr/bin/env python3
"""Bounded by the caller; print the last native Vulkan discovery call before a stall."""

import ctypes as C


class ApplicationInfo(C.Structure):
    _fields_ = [
        ("sType", C.c_uint32),
        ("pNext", C.c_void_p),
        ("pApplicationName", C.c_char_p),
        ("applicationVersion", C.c_uint32),
        ("pEngineName", C.c_char_p),
        ("engineVersion", C.c_uint32),
        ("apiVersion", C.c_uint32),
    ]


class InstanceCreateInfo(C.Structure):
    _fields_ = [
        ("sType", C.c_uint32),
        ("pNext", C.c_void_p),
        ("flags", C.c_uint32),
        ("pApplicationInfo", C.POINTER(ApplicationInfo)),
        ("enabledLayerCount", C.c_uint32),
        ("ppEnabledLayerNames", C.c_void_p),
        ("enabledExtensionCount", C.c_uint32),
        ("ppEnabledExtensionNames", C.c_void_p),
    ]


def invoke(lib, name, argtypes, *args, result=True):
    print(f"LIMEN_VULKAN_CALL:{name}:begin", flush=True)
    function = getattr(lib, name)
    function.argtypes = argtypes
    function.restype = C.c_int32 if result else None
    value = function(*args)
    print(f"LIMEN_VULKAN_CALL:{name}:end:{value}", flush=True)
    if result and value != 0:
        raise RuntimeError(f"{name}: VkResult {value}")


def main():
    lib = C.CDLL("libvulkan.so.1")
    count = C.c_uint32()
    invoke(
        lib,
        "vkEnumerateInstanceExtensionProperties",
        [C.c_char_p, C.POINTER(C.c_uint32), C.c_void_p],
        None,
        C.byref(count),
        None,
    )
    app = ApplicationInfo(
        sType=0,
        pApplicationName=b"limen-native-probe",
        apiVersion=(1 << 22) | (3 << 12),
    )
    info = InstanceCreateInfo(sType=1, pApplicationInfo=C.pointer(app))
    instance = C.c_void_p()
    invoke(
        lib,
        "vkCreateInstance",
        [C.POINTER(InstanceCreateInfo), C.c_void_p, C.POINTER(C.c_void_p)],
        C.byref(info),
        None,
        C.byref(instance),
    )
    try:
        invoke(
            lib,
            "vkEnumeratePhysicalDevices",
            [C.c_void_p, C.POINTER(C.c_uint32), C.c_void_p],
            instance,
            C.byref(count),
            None,
        )
        if not 0 < count.value <= 64:
            raise RuntimeError(f"unexpected device count: {count.value}")
        devices = (C.c_void_p * count.value)()
        invoke(
            lib,
            "vkEnumeratePhysicalDevices",
            [C.c_void_p, C.POINTER(C.c_uint32), C.c_void_p],
            instance,
            C.byref(count),
            devices,
        )
        for device in devices[: count.value]:
            properties = C.create_string_buffer(4096)
            invoke(
                lib,
                "vkGetPhysicalDeviceProperties",
                [C.c_void_p, C.c_void_p],
                device,
                properties,
                result=False,
            )
            # The fixed Vulkan 1.0 prefix is five uint32_t values, then deviceName[256].
            name = (
                properties.raw[20:276]
                .split(b"\0", 1)[0]
                .decode("utf-8", errors="replace")
            )
            print(f"LIMEN_VULKAN_DEVICE:{name}", flush=True)
            words = (C.c_uint32 * 5).from_buffer_copy(properties)
            version = words[0]
            print(
                f"LIMEN_VULKAN_API:{version >> 22}.{(version >> 12) & 1023}.{version & 4095}:raw={version:#x}",
                flush=True,
            )
            print(
                f"LIMEN_VULKAN_IDS:driver={words[1]:#x}:vendor={words[2]:#x}:device={words[3]:#x}",
                flush=True,
            )
            queue_count = C.c_uint32()
            invoke(
                lib,
                "vkGetPhysicalDeviceQueueFamilyProperties",
                [C.c_void_p, C.POINTER(C.c_uint32), C.c_void_p],
                device,
                C.byref(queue_count),
                None,
                result=False,
            )
            invoke(
                lib,
                "vkEnumerateDeviceExtensionProperties",
                [C.c_void_p, C.c_char_p, C.POINTER(C.c_uint32), C.c_void_p],
                device,
                None,
                C.byref(count),
                None,
            )
        print("LIMEN_NATIVE_VULKAN_DISCOVERY_OK", flush=True)
    finally:
        invoke(
            lib,
            "vkDestroyInstance",
            [C.c_void_p, C.c_void_p],
            instance,
            None,
            result=False,
        )


if __name__ == "__main__":
    main()
