//! Errors produced by the rendering layer.

use std::{error::Error, fmt};

/// Everything that can go wrong while setting up or driving the renderer.
///
/// Deliberately free of graphics API types, so code outside this crate never
/// depends on the backend that produced the error.
#[derive(Debug)]
pub enum RenderError {
    /// The graphics backend reported a failure. The details are in the wrapped error.
    Backend(Box<dyn Error + Send + Sync>),
    /// The GPU stopped working for this program (Vulkan's device loss): a driver reset, a
    /// removed GPU, or a shader that ran too long, such as a shader pack's endless loop. Final
    /// like every error from `render_frame`; the game resets the shader pack to none before it
    /// exits (decision 0021, point 4), so the next start runs the built-in shaders.
    DeviceLost,
    /// No GPU supports everything the renderer needs: drawing and presenting to the window,
    /// and the Vulkan extensions `VK_KHR_swapchain` and `VK_KHR_storage_buffer_storage_class`
    /// (the storage buffers the chunk shader reads its quads from, decision 0018).
    NoSuitableGpu,
    /// The window surface lacks a capability the renderer requires.
    Unsupported(&'static str),
    /// A shader does not compile or does not fit its pipeline. The text names the shader
    /// (its [`crate::ShaderSource::name`]) and carries the compiler's or the check's message.
    Shader(String),
    /// Mesh data from the caller is malformed, for example the quads per face direction do
    /// not add up to the quads. The text says what is wrong.
    InvalidMesh(&'static str),
    /// The mesh pool has no free range large enough for a mesh, or the renderer already holds
    /// its maximum number of meshes. The previous mesh of the tile is kept.
    OutOfMeshMemory,
    /// Overlay data from the caller is malformed, for example a rectangle coordinate is
    /// NaN or infinite. The text says what is wrong.
    InvalidOverlay(&'static str),
    /// Texture data from the caller is malformed or exceeds a limit, for example the tile
    /// size is not a power of two or there are more layers than the device supports, or
    /// the mip chain built from it does not fit into host memory. The text says what is
    /// wrong, with the numbers involved where there are any.
    InvalidTextures(String),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(e) => write!(f, "graphics backend error: {e}"),
            Self::DeviceLost => write!(f, "the GPU device was lost"),
            Self::NoSuitableGpu => write!(
                f,
                "no GPU with the required support was found (it must present to the window and offer the Vulkan extensions VK_KHR_swapchain and VK_KHR_storage_buffer_storage_class)"
            ),
            Self::Unsupported(what) => write!(f, "unsupported: {what}"),
            Self::Shader(details) => write!(f, "shader error in {details}"),
            Self::InvalidMesh(what) => write!(f, "invalid mesh: {what}"),
            Self::OutOfMeshMemory => write!(f, "the mesh pool is full"),
            Self::InvalidOverlay(what) => write!(f, "invalid overlay: {what}"),
            Self::InvalidTextures(what) => write!(f, "invalid textures: {what}"),
        }
    }
}

impl Error for RenderError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Backend(e) => Some(e.as_ref()),
            Self::DeviceLost
            | Self::NoSuitableGpu
            | Self::Unsupported(_)
            | Self::Shader(_)
            | Self::InvalidMesh(_)
            | Self::OutOfMeshMemory
            | Self::InvalidOverlay(_)
            | Self::InvalidTextures(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_mesh_names_the_problem() {
        let text = RenderError::InvalidMesh("too many quads").to_string();
        assert_eq!(text, "invalid mesh: too many quads");
    }

    #[test]
    fn invalid_overlay_names_the_problem() {
        let text = RenderError::InvalidOverlay("a size is NaN").to_string();
        assert_eq!(text, "invalid overlay: a size is NaN");
    }

    #[test]
    fn invalid_textures_names_the_problem() {
        let text = RenderError::InvalidTextures(String::from("there are no layers")).to_string();
        assert_eq!(text, "invalid textures: there are no layers");
    }
}
