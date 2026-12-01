//! Vulkan backend.
//!
//! Vulkan calls are `unsafe` by nature. This module tree is the one place in the
//! project where `unsafe` is allowed. Every block carries a `// SAFETY:` comment,
//! and every `unsafe fn` documents its contract in a `# Safety` section.
//! The target is plain Vulkan 1.0 so that old GPUs keep working.
#![allow(unsafe_code)]

mod buffer;
mod chunk_sets;
mod context;
mod depth;
mod draws;
mod frame_sets;
mod frames;
mod gpu;
mod image;
mod interface;
mod memory;
mod mesh;
mod one_time;
mod overlay;
mod pack;
mod pipeline;
mod render_pass;
mod renderer;
mod retired;
mod swapchain;
mod texture;
mod timestamps;

use ash::vk;
use raw_window_handle::HandleError;

use crate::RenderError;

pub(crate) use renderer::VulkanRenderer;

/// Timeout for fence waits and image acquisition that means "wait as long as it takes":
/// Vulkan treats `u64::MAX` nanoseconds as no timeout at all.
const NO_TIMEOUT: u64 = u64::MAX;

// Backend errors are wrapped here, so `RenderError` itself stays free of Vulkan types.

impl From<vk::Result> for RenderError {
    fn from(error: vk::Result) -> Self {
        match error {
            vk::Result::ERROR_DEVICE_LOST => Self::DeviceLost,
            _ => Self::Backend(Box::new(error)),
        }
    }
}

impl From<ash::LoadingError> for RenderError {
    fn from(error: ash::LoadingError) -> Self {
        Self::Backend(Box::new(error))
    }
}

impl From<HandleError> for RenderError {
    fn from(error: HandleError) -> Self {
        Self::Backend(Box::new(error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_device_is_its_own_error() {
        assert!(matches!(
            RenderError::from(vk::Result::ERROR_DEVICE_LOST),
            RenderError::DeviceLost
        ));
        assert!(matches!(
            RenderError::from(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY),
            RenderError::Backend(_)
        ));
    }
}
