//! Serializes `wgpu::Instance::new`, strips Vulkan `DEBUG` names unless `WGPU_DEBUG` is set, and pins the Vulkan loader.
//! Concurrent instance/device creation with `vkSetDebugUtilsObjectNameEXT` UAFs in `vulkan-1.dll` when walking process devices.

use std::sync::{Mutex, OnceLock, PoisonError};

/// Serialized `wgpu::Instance::new` without Vulkan debug names (unless `WGPU_DEBUG` asks) and with the Vulkan loader pinned.
pub fn new_instance(mut desc: wgpu::InstanceDescriptor) -> wgpu::Instance {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    if desc.backends.contains(wgpu::Backends::VULKAN) {
        desc.flags = without_vulkan_debug_names(desc.flags, std::env::var("WGPU_DEBUG").ok().as_deref());
        keep_vulkan_loaded();
    }
    #[allow(clippy::disallowed_methods)] // the one place instances are made
    wgpu::Instance::new(desc)
}

fn without_vulkan_debug_names(mut flags: wgpu::InstanceFlags, wgpu_debug: Option<&str>) -> wgpu::InstanceFlags {
    if wgpu_debug.is_none_or(|v| v.trim() == "0") {
        flags.remove(wgpu::InstanceFlags::DEBUG);
    }
    flags
}

fn keep_vulkan_loaded() {
    static KEEP: OnceLock<wgpu::Instance> = OnceLock::new();
    KEEP.get_or_init(|| {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::VULKAN;
        desc.flags = without_vulkan_debug_names(crate::backend::instance_flags_from_env(desc.flags), std::env::var("WGPU_DEBUG").ok().as_deref());
        #[allow(clippy::disallowed_methods)] // see `new_instance`
        wgpu::Instance::new(desc)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vulkan_instances_name_objects_only_when_wgpu_debug_asks() {
        let both = wgpu::InstanceFlags::DEBUG | wgpu::InstanceFlags::VALIDATION;
        assert_eq!(without_vulkan_debug_names(both, None), wgpu::InstanceFlags::VALIDATION);
        assert_eq!(without_vulkan_debug_names(both, Some("0")), wgpu::InstanceFlags::VALIDATION);
        assert_eq!(without_vulkan_debug_names(both, Some("1")), both);
        assert_eq!(without_vulkan_debug_names(wgpu::InstanceFlags::empty(), Some("1")), wgpu::InstanceFlags::empty());
    }

    #[test]
    fn instances_made_and_dropped_on_many_threads_at_once_are_safe() {
        let backends = wgpu::Backends::VULKAN | wgpu::Backends::DX12 | wgpu::Backends::METAL;
        let probe = new_instance(wgpu::InstanceDescriptor { backends, ..wgpu::InstanceDescriptor::new_without_display_handle() });
        if pollster::block_on(probe.enumerate_adapters(backends)).is_empty() {
            lcc_testkit::skip!(Gpu, "no GPU adapter");
            return;
        }
        let threads: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || {
                    for _ in 0..3 {
                        let instance = new_instance(wgpu::InstanceDescriptor { backends, ..wgpu::InstanceDescriptor::new_without_display_handle() });
                        if let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) {
                            drop(pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())));
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
    }
}
