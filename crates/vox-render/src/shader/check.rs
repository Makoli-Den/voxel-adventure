//! Checks that a shader only asks for what its pipeline provides.
//!
//! naga's validator proves a module is well formed, but not that it fits our pipeline.
//! A shader that declares a larger push-constant block, an unknown vertex input or a
//! descriptor resource the layout lacks would make pipeline creation invalid, which Vulkan
//! does not have to report and a driver may crash on. These checks turn that into an error.
//!
//! Every check compares against the pipeline's own [`PipelineInterface`] from
//! `crate::interface`. Checked: descriptor resources (every buffer, image or sampler the
//! module declares, used or not, must be one the interface lists, at its set and binding,
//! of its kind, in one of its stages; storage buffers read-only; the `Frame` uniform block a
//! prefix of the engine's), push constants (only in the interface's stages, at most its size
//! in bytes), vertex inputs (locations and exact types of the interface's attributes,
//! built-ins limited to vertex and instance index), fragment outputs (only colour location 0
//! and the depth), and every fragment input location against a vertex output of the same
//! scalar or vector type. Not checked: interpolation qualifiers. Matrices, arrays and structs
//! are rejected as fragment inputs rather than compared. Storage images cannot pass: no
//! interface lists one, so the only writes left are colour output 0 and the depth
//! (decision 0021, point 4).

use naga::proc::Layouter;
use naga::{
    AddressSpace, ArraySize, Binding, BuiltIn, EntryPoint, Expression, Function, GlobalVariable,
    Handle, ImageClass, ImageDimension, Module, Scalar, ScalarKind, ShaderStage, StorageAccess,
    Type, TypeInner, VectorSize,
};

use crate::interface::pack::{
    FRAME_MEMBERS, FRAME_SET, FRAME_SIZE, FrameMember, LINEAR_CLAMP_BINDING, SCENE_DEPTH_BINDING,
    SHADOW_MAP_BINDING, frame_member_offsets,
};
use crate::interface::{PipelineInterface, ResourceKind, Stage, stage_names};

/// A scalar or vector type: the only types the checks compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
    components: u32,
    scalar: Scalar,
}

/// A value crossing a stage boundary: its binding and type.
type Io = (Binding, Handle<Type>);

/// Checks one stage's module against what `interface` provides for that stage.
pub(super) fn check_stage(
    module: &Module,
    stage: ShaderStage,
    interface: &PipelineInterface,
) -> Result<(), String> {
    check_resources(module, stage, interface)?;
    check_depth_sampling(module)?;
    check_push_constants(module, stage, interface)?;
    match stage {
        ShaderStage::Vertex => check_vertex_inputs(module, interface)?,
        ShaderStage::Fragment => check_fragment_outputs(module)?,
        ShaderStage::Compute | ShaderStage::Task | ShaderStage::Mesh => {}
    }
    Ok(())
}

/// Fragment outputs: only the colour at location 0 and the depth. Every render pass has at
/// most one colour attachment, and a pack must not write anything else (decision 0021).
fn check_fragment_outputs(module: &Module) -> Result<(), String> {
    let entry = entry_point(module, ShaderStage::Fragment)?;
    for (binding, _) in outputs(module, entry) {
        match binding {
            Binding::Location { location: 0, .. } | Binding::BuiltIn(BuiltIn::FragDepth) => {}
            Binding::Location { location, .. } => {
                return Err(format!(
                    "fragment output at location {location} does not exist; only location 0 (the colour) and gl_FragDepth may be written"
                ));
            }
            Binding::BuiltIn(other) => {
                return Err(format!(
                    "fragment output built-in {other:?} is not available"
                ));
            }
        }
    }
    Ok(())
}

/// Checks that every fragment input is written by the vertex stage with the same type.
pub(super) fn check_link(vertex: &Module, fragment: &Module) -> Result<(), String> {
    let outputs = outputs(vertex, entry_point(vertex, ShaderStage::Vertex)?);
    for (binding, ty) in inputs(fragment, entry_point(fragment, ShaderStage::Fragment)?) {
        let Binding::Location { location, .. } = binding else {
            continue; // built-ins come from the rasterizer, not the vertex shader
        };
        let Some(input) = shape(fragment, ty) else {
            return Err(format!(
                "fragment input at location {location} must be a scalar or a vector"
            ));
        };
        let written = outputs.iter().find_map(|(binding, ty)| match binding {
            Binding::Location { location: l, .. } if *l == location => Some(shape(vertex, *ty)),
            _ => None,
        });
        match written {
            None => {
                return Err(format!(
                    "fragment input at location {location} is not written by the vertex shader"
                ));
            }
            Some(output) if output != Some(input) => {
                return Err(format!(
                    "fragment input at location {location} has a different type than the vertex output"
                ));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

/// Every descriptor resource the module declares must be one the interface provides to
/// this stage, declared with its exact kind. Unused declarations count too: rejecting them
/// is simpler than proving they are unused, and costs a pack author nothing.
fn check_resources(
    module: &Module,
    stage: ShaderStage,
    interface: &PipelineInterface,
) -> Result<(), String> {
    for (_, global) in module.global_variables.iter() {
        if is_resource(global.space) {
            check_resource(module, global, stage, interface)?;
        }
    }
    Ok(())
}

/// The depth images of set 1 must not be sampled through `linear_clamp`: linear filtering of
/// depth formats is not guaranteed, and sampling a format without it is invalid. They are read
/// with `texelFetch` (no sampler) or through `shadow_compare`. Best effort: a sample is seen
/// when image and sampler are the globals themselves, the only form naga's GLSL front end
/// produces for `texture(sampler2D(image, sampler), ...)`.
fn check_depth_sampling(module: &Module) -> Result<(), String> {
    let functions = module
        .functions
        .iter()
        .map(|(_, function)| function)
        .chain(module.entry_points.iter().map(|entry| &entry.function));
    for function in functions {
        for (_, expression) in function.expressions.iter() {
            let Expression::ImageSample { image, sampler, .. } = *expression else {
                continue;
            };
            let binding_of = |handle| global_binding(module, function, handle);
            let depth_image = matches!(
                binding_of(image),
                Some((FRAME_SET, SHADOW_MAP_BINDING | SCENE_DEPTH_BINDING))
            );
            if depth_image && binding_of(sampler) == Some((FRAME_SET, LINEAR_CLAMP_BINDING)) {
                return Err(String::from(
                    "a depth image (set 1, binding 3 or 4) is sampled through linear_clamp; read it with texelFetch or through shadow_compare",
                ));
            }
        }
    }
    Ok(())
}

/// The set and binding of the global `handle` names in `function`, if it names one.
fn global_binding(
    module: &Module,
    function: &Function,
    handle: Handle<Expression>,
) -> Option<(u32, u32)> {
    let Expression::GlobalVariable(global) = function.expressions[handle] else {
        return None;
    };
    let binding = module.global_variables[global].binding.as_ref()?;
    Some((binding.group, binding.binding))
}

/// Whether a global in `space` is a descriptor resource: a buffer, an image or a sampler.
fn is_resource(space: AddressSpace) -> bool {
    matches!(
        space,
        AddressSpace::Uniform | AddressSpace::Storage { .. } | AddressSpace::Handle
    )
}

/// Checks one descriptor resource against the interface.
fn check_resource(
    module: &Module,
    global: &GlobalVariable,
    stage: ShaderStage,
    interface: &PipelineInterface,
) -> Result<(), String> {
    let name = global.name.as_deref().unwrap_or("(unnamed)");
    let Some(binding) = &global.binding else {
        return Err(format!(
            "descriptor resource `{name}` has no set and binding"
        ));
    };
    let (set, index) = (binding.group, binding.binding);
    let Some(provided) = interface.resource(set, index) else {
        return Err(format!(
            "descriptor resource `{name}` at set {set}, binding {index} does not exist; {}",
            provided_resources(interface)
        ));
    };
    if !pipeline_stage(stage).is_some_and(|stage| provided.stages.contains(&stage)) {
        return Err(format!(
            "descriptor resource `{name}` at set {set}, binding {index} is only available in the {} stage",
            stage_names(provided.stages)
        ));
    }
    if provided.kind == ResourceKind::UniformFrame {
        return check_frame(module, global, name);
    }
    if !is_kind(
        module,
        provided.kind,
        global.space,
        &module.types[global.ty].inner,
    ) {
        return Err(format!(
            "descriptor resource `{name}` at set {set}, binding {index} must be declared as `{}`",
            provided.kind.glsl_type()
        ));
    }
    Ok(())
}

/// Lists the interface's resources for an error message.
fn provided_resources(interface: &PipelineInterface) -> String {
    if interface.resources.is_empty() {
        return String::from("the pipeline has no descriptor resources");
    }
    let list: Vec<String> = interface
        .resources
        .iter()
        .map(|r| {
            format!(
                "set {}, binding {} (`{}`, {} stage)",
                r.set,
                r.binding,
                r.kind.glsl_type(),
                stage_names(r.stages)
            )
        })
        .collect();
    format!("the pipeline provides {}", list.join("; "))
}

/// Whether a global in `space` with type `inner` is exactly a resource of `kind`. A storage
/// buffer must be read-only and its block a single runtime-sized array (`T name[];`): the
/// SPIR-V writer clamps an index into such an array by the length of the bound range
/// (`BoundsCheckPolicy::Restrict`), so reads stay inside it. A fixed-size array or another
/// member could reach past the range, so those are refused; the element type is not compared.
fn is_kind(module: &Module, kind: ResourceKind, space: AddressSpace, inner: &TypeInner) -> bool {
    if kind == ResourceKind::StorageBuffer {
        let read_only = space
            == AddressSpace::Storage {
                access: StorageAccess::LOAD,
            };
        return read_only && is_one_runtime_array(module, inner);
    }
    if space != AddressSpace::Handle {
        return false; // a buffer where an image or a sampler is bound
    }
    match kind {
        ResourceKind::SampledImage2DArray => matches!(
            inner,
            TypeInner::Image {
                dim: ImageDimension::D2,
                arrayed: true,
                class: ImageClass::Sampled {
                    kind: ScalarKind::Float,
                    multi: false,
                },
            }
        ),
        ResourceKind::SampledImage2D => matches!(
            inner,
            TypeInner::Image {
                dim: ImageDimension::D2,
                arrayed: false,
                class: ImageClass::Sampled {
                    kind: ScalarKind::Float,
                    multi: false,
                } | ImageClass::Depth { multi: false },
            }
        ),
        ResourceKind::Sampler => matches!(inner, TypeInner::Sampler { comparison: false }),
        ResourceKind::ComparisonSampler => {
            matches!(inner, TypeInner::Sampler { comparison: true })
        }
        // Handled above and in `check_frame`.
        ResourceKind::StorageBuffer | ResourceKind::UniformFrame => false,
    }
}

/// The `Frame` uniform block: a std140 `uniform` block whose members are a prefix of the
/// engine's ([`FRAME_MEMBERS`]): the same types at the same offsets, names free. A larger
/// block would read past the bound range.
fn check_frame(module: &Module, global: &GlobalVariable, name: &str) -> Result<(), String> {
    let TypeInner::Struct { members, .. } = &module.types[global.ty].inner else {
        return Err(format!(
            "descriptor resource `{name}` must be declared as a `uniform` block (std140)"
        ));
    };
    if global.space != AddressSpace::Uniform {
        return Err(format!(
            "descriptor resource `{name}` must be declared as a `uniform` block (std140)"
        ));
    }
    if members.len() > FRAME_MEMBERS.len() {
        return Err(format!(
            "uniform block `{name}` is larger than the engine's Frame ({} members, {FRAME_SIZE} bytes)",
            FRAME_MEMBERS.len()
        ));
    }
    for (member, (offset, expected)) in members.iter().zip(frame_member_offsets()) {
        if member.offset != offset || !is_frame_member(&module.types[member.ty].inner, expected) {
            let glsl = match expected {
                FrameMember::Mat4 => "mat4",
                FrameMember::Vec4 => "vec4",
            };
            return Err(format!(
                "uniform block `{name}` must have a `{glsl}` at byte {offset}, as the engine's Frame"
            ));
        }
    }
    Ok(())
}

/// Whether `inner` is the `f32` matrix or vector `member` stands for.
fn is_frame_member(inner: &TypeInner, member: FrameMember) -> bool {
    match member {
        FrameMember::Mat4 => matches!(
            inner,
            TypeInner::Matrix {
                columns: VectorSize::Quad,
                rows: VectorSize::Quad,
                scalar: Scalar::F32,
            }
        ),
        FrameMember::Vec4 => matches!(
            inner,
            TypeInner::Vector {
                size: VectorSize::Quad,
                scalar: Scalar::F32,
            }
        ),
    }
}

/// Whether `inner` is a struct whose only member is a runtime-sized array.
fn is_one_runtime_array(module: &Module, inner: &TypeInner) -> bool {
    let TypeInner::Struct { members, .. } = inner else {
        return false;
    };
    let [member] = members.as_slice() else {
        return false;
    };
    matches!(
        module.types[member.ty].inner,
        TypeInner::Array {
            size: ArraySize::Dynamic,
            ..
        }
    )
}

/// Push constants exist only in the interface's stages, and only as many bytes as it has.
fn check_push_constants(
    module: &Module,
    stage: ShaderStage,
    interface: &PipelineInterface,
) -> Result<(), String> {
    let provided = interface.push_constants;
    let visible = pipeline_stage(stage).is_some_and(|stage| provided.visible_to(stage));
    match push_constant_size(module)? {
        None => Ok(()),
        Some(_) if !visible => Err(format!(
            "push constants are only available in the {} stage",
            provided.stage_names()
        )),
        Some(size) if size > provided.size => Err(format!(
            "push constants use {size} bytes, the pipeline provides {} bytes",
            provided.size
        )),
        Some(_) => Ok(()),
    }
}

/// The pipeline stage a naga stage stands for, or `None` for the stages no pipeline of
/// the renderer has (compute, task and mesh shaders), which then match no interface.
fn pipeline_stage(stage: ShaderStage) -> Option<Stage> {
    match stage {
        ShaderStage::Vertex => Some(Stage::Vertex),
        ShaderStage::Fragment => Some(Stage::Fragment),
        ShaderStage::Compute | ShaderStage::Task | ShaderStage::Mesh => None,
    }
}

/// Total size of all push-constant blocks, or `None` if the module declares none.
pub(super) fn push_constant_size(module: &Module) -> Result<Option<u32>, String> {
    let mut layouter = Layouter::default();
    layouter
        .update(module.to_ctx())
        .map_err(|error| format!("cannot compute type sizes: {error}"))?;
    let sizes = module
        .global_variables
        .iter()
        .filter(|(_, global)| global.space == AddressSpace::Immediate)
        .map(|(_, global)| layouter[global.ty].size);
    Ok(sizes.reduce(|total, size| total.saturating_add(size)))
}

/// Vertex inputs must be attributes the pipeline feeds, declared with their exact type.
fn check_vertex_inputs(module: &Module, interface: &PipelineInterface) -> Result<(), String> {
    let entry = entry_point(module, ShaderStage::Vertex)?;
    for (binding, ty) in inputs(module, entry) {
        match binding {
            Binding::BuiltIn(BuiltIn::VertexIndex | BuiltIn::InstanceIndex) => {}
            Binding::BuiltIn(other) => {
                return Err(format!("vertex input built-in {other:?} is not available"));
            }
            Binding::Location { location, .. } => {
                check_attribute(interface, location, shape(module, ty))?;
            }
        }
    }
    Ok(())
}

/// Checks one vertex input against the attribute the pipeline feeds at `location`.
fn check_attribute(
    interface: &PipelineInterface,
    location: u32,
    declared: Option<Shape>,
) -> Result<(), String> {
    let Some(attribute) = interface.attribute(location) else {
        if interface.attributes.is_empty() {
            return Err(format!(
                "vertex input at location {location} does not exist; the pipeline has no vertex inputs"
            ));
        }
        let provided: Vec<String> = interface
            .attributes
            .iter()
            .map(|a| a.location.to_string())
            .collect();
        return Err(format!(
            "vertex input at location {location} does not exist; the pipeline provides locations {}",
            provided.join(", ")
        ));
    };
    let expected = Shape {
        components: attribute.format.components(),
        scalar: attribute.format.shader_scalar(),
    };
    if declared != Some(expected) {
        return Err(format!(
            "vertex input at location {location} must be declared as `{}`",
            attribute.format.glsl_type()
        ));
    }
    Ok(())
}

/// The entry point of `stage`; a GLSL module has exactly one.
fn entry_point(module: &Module, stage: ShaderStage) -> Result<&EntryPoint, String> {
    module
        .entry_points
        .iter()
        .find(|entry| entry.stage == stage)
        .ok_or_else(|| format!("no {stage:?} entry point"))
}

/// All inputs of an entry point, with struct arguments flattened to their members.
fn inputs(module: &Module, entry: &EntryPoint) -> Vec<Io> {
    let mut io = Vec::new();
    for argument in &entry.function.arguments {
        flatten(module, argument.ty, argument.binding.as_ref(), &mut io);
    }
    io
}

/// All outputs of an entry point, with a struct result flattened to its members.
fn outputs(module: &Module, entry: &EntryPoint) -> Vec<Io> {
    let mut io = Vec::new();
    if let Some(result) = &entry.function.result {
        flatten(module, result.ty, result.binding.as_ref(), &mut io);
    }
    io
}

/// Collects bound values: a value with a binding as is, an unbound struct by its members.
fn flatten(module: &Module, ty: Handle<Type>, binding: Option<&Binding>, io: &mut Vec<Io>) {
    match binding {
        Some(binding) => io.push((binding.clone(), ty)),
        None => {
            if let TypeInner::Struct { members, .. } = &module.types[ty].inner {
                for member in members {
                    flatten(module, member.ty, member.binding.as_ref(), io);
                }
            }
        }
    }
}

/// The shape of a scalar or vector type, `None` for anything else.
fn shape(module: &Module, ty: Handle<Type>) -> Option<Shape> {
    match module.types[ty].inner {
        TypeInner::Scalar(scalar) => Some(Shape {
            components: 1,
            scalar,
        }),
        TypeInner::Vector { size, scalar } => Some(Shape {
            components: size as u32,
            scalar,
        }),
        _ => None,
    }
}
