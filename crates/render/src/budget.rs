#[cfg(not(target_os = "macos"))]
use ash::{ext::memory_budget, vk};
use profiler::OsBudget;
#[cfg(not(target_os = "macos"))]
use wgpu::hal::api::Vulkan;

#[cfg(not(target_os = "macos"))]
pub(crate) fn device_local(device: &wgpu::Device) -> Option<OsBudget> {
    // SAFETY: The HAL guard is used only for read-only memory queries and dropped before returning.
    let hal = unsafe { device.as_hal::<Vulkan>() }?;
    let instance = hal.shared_instance();
    if instance.instance_api_version() < vk::API_VERSION_1_1
        || !hal.enabled_device_extensions().contains(&memory_budget::NAME)
    {
        return None;
    }
    let mut heaps = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
    let mut properties = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut heaps);
    // SAFETY: Vulkan 1.1+ and `VK_EXT_memory_budget` are verified; `heaps` outlives `properties`.
    unsafe {
        instance
            .raw_instance()
            .get_physical_device_memory_properties2(hal.raw_physical_device(), &mut properties);
    }
    let memory = properties.memory_properties;
    let count = (memory.memory_heap_count as usize).min(vk::MAX_MEMORY_HEAPS);
    let mut total = OsBudget::default();
    for (index, heap) in memory.memory_heaps[..count].iter().enumerate() {
        if heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL) {
            total.usage = total.usage.saturating_add(heaps.heap_usage[index]);
            total.budget = total.budget.saturating_add(heaps.heap_budget[index]);
        }
    }
    (total.budget > 0).then_some(total)
}

#[cfg(target_os = "macos")]
pub(crate) fn device_local(_: &wgpu::Device) -> Option<OsBudget> {
    None
}
