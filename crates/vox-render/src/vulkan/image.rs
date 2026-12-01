//! A device-local 2D image with its memory and one view: the render targets of a shader pack
//! (the scene image, the ping-pong images and the shadow map, decision 0021).

use ash::vk;

use super::gpu::Gpu;
use super::memory;
use crate::RenderError;

/// An image with one mip level and one layer, its memory and a view of `aspect`.
pub struct GpuImage {
    device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
}

impl GpuImage {
    /// Creates an image of `format` and `extent` for `usage`, in device-local memory, with a
    /// view of `aspect`. The format must support `usage` with optimal tiling.
    pub fn new(
        gpu: &Gpu,
        format: vk::Format,
        extent: vk::Extent2D,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
    ) -> Result<Self, RenderError> {
        let device = gpu.device();
        // Null handles until created: `Drop` destroys whatever exists if a step fails.
        let mut target = Self {
            device: device.clone(),
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
        };
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width: extent.width,
                height: extent.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: the device is alive, `info` outlives the call, and the caller checked that the
        // format supports the usage with optimal tiling.
        target.image = unsafe { device.create_image(&info, None)? };
        // SAFETY: the image was just created from this device.
        let requirements = unsafe { device.get_image_memory_requirements(target.image) };
        target.memory = memory::allocate(
            device,
            gpu.memory_properties(),
            requirements,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )?;
        // SAFETY: the memory was allocated for this image's requirements and is unbound.
        unsafe { device.bind_image_memory(target.image, target.memory, 0)? };
        let view_info = vk::ImageViewCreateInfo::default()
            .image(target.image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: aspect,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        // SAFETY: the image is alive, bound to memory and was created with `format`, which has
        // the aspect.
        target.view = unsafe { device.create_image_view(&view_info, None)? };
        Ok(target)
    }

    /// The image's view.
    pub fn view(&self) -> vk::ImageView {
        self.view
    }
}

impl Drop for GpuImage {
    fn drop(&mut self) {
        // SAFETY: the owner drops this after the device went idle and after the framebuffers
        // and descriptor writes that point at the view are gone or never used again. View,
        // then image, then memory. Null handles are ignored.
        unsafe {
            self.device.destroy_image_view(self.view, None);
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}
