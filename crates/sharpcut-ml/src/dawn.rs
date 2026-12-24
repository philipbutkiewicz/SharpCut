//! Dawn, which ONNX Runtime's WebGPU provider draws with, loaded only when detection asks for the
//! GPU. Linked as usual the program would not start without the file; instead every symbol ONNX
//! Runtime takes from it is defined here and jumps to what `dlopen` found. The list is that of the
//! pinned `ort` build: a missing name brings the link dependency back, which packaging rejects.

use std::ffi::{CString, c_char, c_void};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering::Relaxed};

const LIBRARY: &str = "libwebgpu_dawn.so";

macro_rules! forward {
    ($($name:literal),+) => {
        const NAMES: &[&str] = &[$($name),+];
        static SLOTS: [AtomicUsize; NAMES.len()] = [const { AtomicUsize::new(0) }; NAMES.len()];
        std::arch::global_asm!(
            ".set .Ldawn_slot, 0",
            $(concat!(
                ".pushsection .text.", $name, ",\"ax\",@progbits\n",
                ".globl ", $name, "\n",
                ".hidden ", $name, "\n",
                ".type ", $name, ",@function\n",
                $name, ":\n",
                "jmp qword ptr [rip + {slots} + .Ldawn_slot]\n",
                ".popsection\n",
                ".set .Ldawn_slot, .Ldawn_slot + 8"
            ),)+
            slots = sym SLOTS,
        );
    };
}

forward!(
    "_ZN4dawn6native22DawnInstanceDescriptorC1Ev",
    "_ZN4dawn6native7AdapterD1Ev",
    "_ZN4dawn6native8GetProcsEv",
    "_ZN4dawn6native8InstanceC1EPNS0_12InstanceBaseE",
    "_ZN4dawn6native8InstanceD1Ev",
    "_ZNK4dawn6native7Adapter3GetEv",
    "_ZNK4dawn6native8Instance17EnumerateAdaptersEPKN4wgpu21RequestAdapterOptionsE",
    "wgpuAdapterAddRef",
    "wgpuAdapterGetInfo",
    "wgpuAdapterGetLimits",
    "wgpuAdapterHasFeature",
    "wgpuAdapterInfoFreeMembers",
    "wgpuAdapterPropertiesMemoryHeapsFreeMembers",
    "wgpuAdapterPropertiesSubgroupMatrixConfigsFreeMembers",
    "wgpuAdapterRelease",
    "wgpuAdapterRequestDevice",
    "wgpuBindGroupLayoutAddRef",
    "wgpuBindGroupLayoutRelease",
    "wgpuBindGroupRelease",
    "wgpuBufferAddRef",
    "wgpuBufferDestroy",
    "wgpuBufferGetConstMappedRange",
    "wgpuBufferGetMapState",
    "wgpuBufferGetMappedRange",
    "wgpuBufferGetSize",
    "wgpuBufferGetUsage",
    "wgpuBufferMapAsync",
    "wgpuBufferRelease",
    "wgpuBufferUnmap",
    "wgpuCommandBufferRelease",
    "wgpuCommandEncoderBeginComputePass",
    "wgpuCommandEncoderClearBuffer",
    "wgpuCommandEncoderCopyBufferToBuffer",
    "wgpuCommandEncoderFinish",
    "wgpuCommandEncoderRelease",
    "wgpuCommandEncoderResolveQuerySet",
    "wgpuComputePassEncoderDispatchWorkgroups",
    "wgpuComputePassEncoderDispatchWorkgroupsIndirect",
    "wgpuComputePassEncoderEnd",
    "wgpuComputePassEncoderRelease",
    "wgpuComputePassEncoderSetBindGroup",
    "wgpuComputePassEncoderSetPipeline",
    "wgpuComputePassEncoderWriteTimestamp",
    "wgpuComputePipelineAddRef",
    "wgpuComputePipelineRelease",
    "wgpuCreateInstance",
    "wgpuDeviceAddRef",
    "wgpuDeviceCreateBindGroup",
    "wgpuDeviceCreateBindGroupLayout",
    "wgpuDeviceCreateBuffer",
    "wgpuDeviceCreateCommandEncoder",
    "wgpuDeviceCreateComputePipelineAsync",
    "wgpuDeviceCreatePipelineLayout",
    "wgpuDeviceCreateQuerySet",
    "wgpuDeviceCreateShaderModule",
    "wgpuDeviceGetAdapterInfo",
    "wgpuDeviceGetFeatures",
    "wgpuDeviceGetLimits",
    "wgpuDeviceGetLostFuture",
    "wgpuDeviceGetQueue",
    "wgpuDevicePopErrorScope",
    "wgpuDevicePushErrorScope",
    "wgpuDeviceRelease",
    "wgpuInstanceAddRef",
    "wgpuInstanceRelease",
    "wgpuInstanceRequestAdapter",
    "wgpuInstanceWaitAny",
    "wgpuPipelineLayoutAddRef",
    "wgpuPipelineLayoutRelease",
    "wgpuQuerySetAddRef",
    "wgpuQuerySetRelease",
    "wgpuQueueOnSubmittedWorkDone",
    "wgpuQueueRelease",
    "wgpuQueueSubmit",
    "wgpuQueueWriteBuffer",
    "wgpuShaderModuleAddRef",
    "wgpuShaderModuleRelease",
    "wgpuSupportedFeaturesFreeMembers",
    "wgpuSurfaceRelease"
);

/// Whether detection may run on the GPU: Dawn loads and the adapter it would take is a Vulkan
/// device that is not a software driver such as llvmpipe.
pub(crate) fn usable() -> bool {
    static USABLE: OnceLock<bool> = OnceLock::new();
    *USABLE.get_or_init(|| load() && adapter().is_some_and(hardware))
}

/// The packaged copy beside the program, so that no other Dawn of the system is taken. The bare
/// name, for `cargo run` and `cargo test`, only where there is no such file.
fn library(program: Option<&Path>) -> PathBuf {
    program
        .and_then(Path::parent)
        .map(|dir| dir.join("lib").join(LIBRARY))
        .filter(|packaged| packaged.exists())
        .unwrap_or_else(|| LIBRARY.into())
}

fn open() -> Option<*mut c_void> {
    let path = library(std::env::current_exe().ok().as_deref());
    let path = CString::new(path.into_os_string().into_vec()).ok()?;
    let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    (!handle.is_null()).then_some(handle)
}

/// Points every forwarded symbol at the library; returns those it does not have.
fn forward_to(library: *mut c_void) -> Vec<&'static str> {
    let mut missing = Vec::new();
    for (name, slot) in NAMES.iter().zip(&SLOTS) {
        let found = CString::new(*name).map_or(std::ptr::null_mut(), |symbol| unsafe {
            libc::dlsym(library, symbol.as_ptr())
        });
        slot.store(found as usize, Relaxed);
        if found.is_null() {
            missing.push(*name);
        }
    }
    missing
}

fn load() -> bool {
    open().is_some_and(|library| forward_to(library).is_empty())
}

// From webgpu.h.
const HIGH_PERFORMANCE: u32 = 2;
const ALLOW_SPONTANEOUS: u32 = 3;
const SUCCESS: u32 = 1;
const VULKAN: u32 = 6;
const CPU: u32 = 3;

#[repr(C)]
struct StringView {
    data: *const c_char,
    length: usize,
}

#[repr(C)]
#[derive(Default)]
struct Options {
    next: usize,
    feature_level: u32,
    power_preference: u32,
    force_fallback: u32,
    backend: u32,
    surface: usize,
}

type Callback = extern "C" fn(u32, *mut c_void, StringView, *mut c_void, *mut c_void);

#[repr(C)]
struct CallbackInfo {
    next: usize,
    mode: u32,
    callback: Callback,
    userdata: [usize; 2],
}

#[repr(C)]
struct AdapterInfo {
    next: usize,
    strings: [[usize; 2]; 4],
    backend: u32,
    kind: u32,
    ids: [u32; 4],
    // Room for members a newer Dawn may write.
    spare: [u64; 4],
}

unsafe extern "C" {
    fn wgpuCreateInstance(descriptor: *const c_void) -> *mut c_void;
    fn wgpuInstanceRequestAdapter(
        instance: *mut c_void,
        options: *const Options,
        callback: CallbackInfo,
    ) -> u64;
    fn wgpuInstanceRelease(instance: *mut c_void);
    fn wgpuAdapterGetInfo(adapter: *mut c_void, info: *mut AdapterInfo) -> u32;
    fn wgpuAdapterInfoFreeMembers(info: AdapterInfo);
    fn wgpuAdapterRelease(adapter: *mut c_void);
}

/// Backend and type of the adapter ONNX Runtime gets: asked for with its options.
fn adapter() -> Option<(u32, u32)> {
    static FOUND: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    extern "C" fn found(
        status: u32,
        adapter: *mut c_void,
        _: StringView,
        _: *mut c_void,
        _: *mut c_void,
    ) {
        if status == SUCCESS {
            FOUND.store(adapter, Relaxed);
        }
    }
    let options = Options {
        power_preference: HIGH_PERFORMANCE,
        ..Options::default()
    };
    let callback = CallbackInfo {
        next: 0,
        mode: ALLOW_SPONTANEOUS,
        callback: found,
        userdata: [0; 2],
    };
    // Only after `load`: the symbols lead nowhere before. Dawn answers within the request.
    unsafe {
        let instance = wgpuCreateInstance(std::ptr::null());
        if instance.is_null() {
            return None;
        }
        wgpuInstanceRequestAdapter(instance, &options, callback);
        let adapter = FOUND.swap(std::ptr::null_mut(), Relaxed);
        let mut answer = None;
        if !adapter.is_null() {
            let mut info: AdapterInfo = std::mem::zeroed();
            if wgpuAdapterGetInfo(adapter, &mut info) == SUCCESS {
                answer = Some((info.backend, info.kind));
                wgpuAdapterInfoFreeMembers(info);
            }
            wgpuAdapterRelease(adapter);
        }
        wgpuInstanceRelease(instance);
        answer
    }
}

fn hardware((backend, kind): (u32, u32)) -> bool {
    backend == VULKAN && kind != CPU
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loading needs no driver, so this also runs where there is no GPU. Without it a renamed
    /// symbol would only mean that detection quietly stays on the CPU.
    #[test]
    fn every_forwarded_symbol_is_in_the_library() {
        let library = open().expect("cargo puts Dawn on the library path");
        assert_eq!(forward_to(library), Vec::<&str>::new());
    }

    #[test]
    fn the_packaged_library_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("sharpcut");
        assert_eq!(library(Some(&program)), Path::new(LIBRARY));
        let packaged = dir.path().join("lib").join(LIBRARY);
        std::fs::create_dir(dir.path().join("lib")).unwrap();
        std::fs::write(&packaged, "").unwrap();
        assert_eq!(library(Some(&program)), packaged);
    }

    #[test]
    fn software_and_other_backends_are_refused() {
        assert!(hardware((VULKAN, 1)) && hardware((VULKAN, 2)) && hardware((VULKAN, 4)));
        assert!(!hardware((VULKAN, CPU)));
        assert!(!hardware((8, 2)));
    }
}
