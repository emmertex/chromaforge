//! GPU memory budget query via wgpu-hal (Vulkan/DX12/Metal); `None` on GL/WebGPU/failure.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

/// GPU memory in bytes, or `None` if unavailable.
pub fn adapter_memory(adapter: &wgpu::Adapter) -> Option<u64> {
    let bytes = match adapter.get_info().backend {
        #[cfg(any(windows, all(unix, not(target_vendor = "apple"), not(target_arch = "wasm32"))))]
        wgpu::Backend::Vulkan => vulkan::memory(adapter),
        #[cfg(windows)]
        wgpu::Backend::Dx12 => dx12::memory(adapter),
        #[cfg(target_vendor = "apple")]
        wgpu::Backend::Metal => metal::memory(adapter),
        _ => None,
    };
    bytes.filter(|b| *b > 0)
}

#[cfg(any(windows, all(unix, not(target_vendor = "apple"), not(target_arch = "wasm32"))))]
#[allow(unsafe_code)]
mod vulkan {
    use ash::vk;

    pub fn memory(adapter: &wgpu::Adapter) -> Option<u64> {
        // SAFETY: `as_hal` borrows adapter's Vulkan object while `adapter` is alive; query fills an owned struct.
        let props = unsafe {
            let hal = adapter.as_hal::<wgpu_hal::vulkan::Api>()?;
            hal.shared_instance().raw_instance().get_physical_device_memory_properties(hal.raw_physical_device())
        };
        let local = props.memory_heaps_as_slice().iter().filter(|h| h.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL));
        Some(local.fold(0u64, |sum, h| sum.saturating_add(h.size)))
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod dx12 {
    pub fn memory(adapter: &wgpu::Adapter) -> Option<u64> {
        // SAFETY: `as_hal` borrows adapter's DX12 object while `adapter` is alive; `query_video_memory_info` is wgpu-hal's safe wrapper.
        let info = unsafe {
            let hal = adapter.as_hal::<wgpu_hal::dx12::Api>()?;
            hal.raw_adapter().query_video_memory_info(windows::Win32::Graphics::Dxgi::DXGI_MEMORY_SEGMENT_GROUP_LOCAL).ok()?
        };
        Some(info.Budget)
    }
}

#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
mod metal {
    use objc2_metal::MTLDevice;

    pub fn memory(adapter: &wgpu::Adapter) -> Option<u64> {
        // SAFETY: `as_hal` borrows adapter's Metal object while `adapter` is alive; `recommendedMaxWorkingSetSize` is a thread-safe getter.
        unsafe {
            let hal = adapter.as_hal::<wgpu_hal::metal::Api>()?;
            Some(hal.raw_device().recommendedMaxWorkingSetSize())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gpu_reports_its_memory_where_the_backend_can_say() {
        let instance = wgpu::Instance::default();
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            lcc_testkit::skip!(Gpu, "no GPU adapter");
            return;
        };
        let info = adapter.get_info();
        let memory = adapter_memory(&adapter);
        match info.backend {
            wgpu::Backend::Vulkan | wgpu::Backend::Dx12 | wgpu::Backend::Metal => {
                assert!(memory.is_some_and(|b| b >= 64 << 20), "{} on {:?}: {memory:?}", info.name, info.backend);
            }
            _ => assert_eq!(memory, None, "{:?} can't say", info.backend),
        }
    }
}
