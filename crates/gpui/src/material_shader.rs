//! Material shaders: an app's own WGSL, drawn as an element's backdrop ([`crate::Backdrop::Custom`]).
//!
//! An app registers a shader once ([`crate::App::register_material_shader`]). Registration joins it with the
//! versioned prelude (`material_prelude.wgsl`) and the stage (`material_stage.wgsl`), parses and validates the
//! module with naga (the version wgpu uses), and translates it for the platform's renderer: MSL on Apple targets,
//! HLSL (shader model 5.0) on Windows. Renderers compile the result once per shader and surface format. A shader
//! that fails anywhere draws its material's fallback colour.

use crate::{
    Bounds, ContentMask, CornerShape, Corners, DrawOrder, Edges, Hsla, MaterialTier, Primitive,
    Quad, ScaledPixels,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
};

/// The prelude version this GPUI provides. A material shader names the version it was written against in its first
/// line, `// material prelude 1`, and registers only where that version is provided.
pub const MATERIAL_PRELUDE_VERSION: u32 = 1;

/// How many `vec4<f32>` parameters a material shader receives ([`CustomMaterial::param`]).
pub const MATERIAL_PARAMS: usize = 8;

const PRELUDE: &str = include_str!("material_prelude.wgsl");
const STAGE: &str = include_str!("material_stage.wgsl");
const VERSION_LINE: &str = "// material prelude ";
const ENTRY_POINT: &str = "material";
/// The material the renderers draw when a shader can't be drawn: the fallback colour, in the material's shape.
const FALLBACK_SOURCE: &str = "// material prelude 1
fn material(i: MaterialInput) -> vec4<f32> {
    return prelude_material.fallback;
}
";

/// A registered material shader: the hash of its source.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub struct ShaderId(pub u64);

impl ShaderId {
    fn of(source: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        source.hash(&mut hasher);
        ShaderId(hasher.finish())
    }
}

/// A material drawn by an app's shader: [`crate::Backdrop::Custom`].
///
/// Lengths are logical pixels. Build one with [`CustomMaterial::new`] and its setters.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CustomMaterial {
    /// The shader that draws it ([`crate::App::register_material_shader`]).
    pub shader: ShaderId,
    /// What the shader reads as `MaterialInput.params`.
    pub params: [[f32; 4]; MATERIAL_PARAMS],
    /// How far outside its bounds the shader reads the backdrop, blur included. Renderers capture the bounds grown
    /// by this much.
    pub reach: f32,
    /// How much of the material shows: 1 all, 0 none. The element's opacity multiplies it when painted.
    pub opacity: f32,
    /// What draws instead at the Solid tier and when the shader can't be drawn.
    pub fallback: Hsla,
}

impl CustomMaterial {
    /// The material `shader` draws, with zero parameters, no reach and `fallback` for when it can't.
    pub const fn new(shader: ShaderId, fallback: Hsla) -> Self {
        Self {
            shader,
            params: [[0.; 4]; MATERIAL_PARAMS],
            reach: 0.,
            opacity: 1.,
            fallback,
        }
    }

    /// Sets parameter `index` (`MaterialInput.params[index]`). An index from [`MATERIAL_PARAMS`] on changes nothing.
    pub const fn param(mut self, index: usize, value: [f32; 4]) -> Self {
        if index < MATERIAL_PARAMS {
            self.params[index] = value;
        }
        self
    }

    /// Sets `reach`.
    pub const fn reach(mut self, reach: f32) -> Self {
        self.reach = reach;
        self
    }

    /// Sets `opacity`.
    pub const fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    /// Sets `fallback`.
    pub const fn fallback(mut self, fallback: Hsla) -> Self {
        self.fallback = fallback;
        self
    }
}

/// A custom material in the scene: the renderer draws it with its shader, from what it drew before it.
///
/// The scene never holds a Solid one: it inserts that as its fallback quad.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaintCustomMaterial {
    /// Its position among the scene's other primitives.
    pub order: DrawOrder,
    /// [`MaterialTier::Blur`] or [`MaterialTier::Full`]: the shader draws at both.
    pub tier: MaterialTier,
    /// The shape of the corners.
    pub corner_shape: CornerShape,
    /// Where the material shows.
    pub bounds: Bounds<ScaledPixels>,
    /// The clip applied to it.
    pub content_mask: ContentMask<ScaledPixels>,
    /// The radii of its corners.
    pub corner_radii: Corners<ScaledPixels>,
    /// The material; `reach` in device pixels.
    pub material: CustomMaterial,
    /// Seconds since the window opened, when it was painted.
    pub time: f32,
    /// Device pixels per logical pixel.
    pub scale: f32,
}

impl From<PaintCustomMaterial> for Primitive {
    fn from(material: PaintCustomMaterial) -> Self {
        Primitive::CustomMaterial(material)
    }
}

impl PaintCustomMaterial {
    /// The bounds the shader reads from: its bounds grown by its reach.
    pub fn reach_bounds(&self) -> Bounds<ScaledPixels> {
        self.bounds.dilate(ScaledPixels(self.material.reach))
    }

    /// The plain quad drawn instead at the Solid tier.
    pub(crate) fn fallback_quad(&self) -> Quad {
        Quad {
            order: self.order,
            bounds: self.bounds,
            content_mask: self.content_mask,
            background: self.material.fallback.opacity(self.material.opacity).into(),
            corner_radii: self.corner_radii,
            corner_shape: self.corner_shape,
            border_widths: Edges::default(),
            ..Quad::default()
        }
    }
}

/// Why a material shader was not registered.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ShaderError {
    /// The first line doesn't name the prelude this GPUI provides (`// material prelude 1`).
    #[error("the shader targets material prelude {found:?}, this GPUI provides {provided}")]
    PreludeVersion {
        /// The version the shader names, if it names one.
        found: Option<u32>,
        /// [`MATERIAL_PRELUDE_VERSION`].
        provided: u32,
    },
    /// The source is not WGSL. `line` and `column` count from 1 in the shader's own source.
    #[error("{line}:{column}: {message}")]
    Parse {
        /// The parser's message.
        message: String,
        /// Where, in the shader's source.
        line: u32,
        /// Where, in the shader's source.
        column: u32,
    },
    /// There is no `fn material(i: MaterialInput) -> vec4<f32>`.
    #[error("the shader has no `fn material(i: MaterialInput) -> vec4<f32>`")]
    MissingEntryPoint,
    /// The module doesn't validate.
    #[error("the shader does not validate: {message}")]
    Invalid {
        /// The validator's message.
        message: String,
    },
    /// The renderer's shading language can't express it.
    #[error("the shader does not translate to {language}: {message}")]
    Translate {
        /// `"MSL"` or `"HLSL"`.
        language: &'static str,
        /// The translator's message.
        message: String,
    },
}

/// A material shader translated for a renderer: the source and its two entry points.
#[derive(Debug)]
pub struct TranslatedShader {
    /// The whole module.
    pub source: String,
    /// The vertex function's name in `source`.
    pub vertex: String,
    /// The fragment function's name in `source`.
    pub fragment: String,
}

/// A registered material shader, ready for a renderer.
///
/// Its module binds three resources; [`MATERIAL_BINDINGS`] says where on each backend.
#[non_exhaustive]
#[derive(Debug)]
pub struct MaterialShader {
    /// Its id: the hash of the app's source.
    pub id: ShaderId,
    /// The whole module (shader, prelude and stage) in WGSL, entry points `prelude_vertex` and
    /// `prelude_fragment`.
    pub wgsl: String,
    /// Whether it calls `backdrop`: then the renderer captures what is behind it first.
    pub reads_backdrop: bool,
    /// The module in MSL, on Apple targets.
    #[cfg(any(target_vendor = "apple", test))]
    pub msl: TranslatedShader,
    /// The module in HLSL (shader model 5.0), on Windows.
    #[cfg(any(target_os = "windows", test))]
    pub hlsl: TranslatedShader,
}

/// A resource the material module binds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaterialResource {
    /// The instance: [`MaterialUniforms`] (a uniform buffer).
    Material,
    /// The backdrop pyramid (a 2D texture with mip levels), read by `backdrop`.
    Pyramid,
    /// Where the pyramid sits in the frame (a uniform buffer), read by `backdrop`.
    Capture,
}

/// Where a material module's resource is bound on each backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaterialBinding {
    /// The resource.
    pub resource: MaterialResource,
    /// WGSL `@group`.
    pub group: u32,
    /// WGSL `@binding`.
    pub binding: u32,
    /// Metal argument index: a buffer index for uniforms, a texture index for the pyramid; the same in both stages.
    pub metal: u8,
    /// HLSL register: `b<n>` for uniforms, `t<n>` for the pyramid.
    pub hlsl: u32,
}

/// Where the material module's resources are bound. One row per `@binding` in `material_prelude.wgsl`; a new
/// resource adds a row here and its binding there. The HLSL registers sit above the ones GPUI's own shaders use
/// (b0-b1, t0-t3), so binding a material disturbs no other pipeline.
pub const MATERIAL_BINDINGS: [MaterialBinding; 3] = [
    MaterialBinding {
        resource: MaterialResource::Material,
        group: 0,
        binding: 0,
        metal: 0,
        hlsl: 4,
    },
    MaterialBinding {
        resource: MaterialResource::Pyramid,
        group: 1,
        binding: 0,
        metal: 0,
        hlsl: 8,
    },
    MaterialBinding {
        resource: MaterialResource::Capture,
        group: 1,
        binding: 2,
        metal: 1,
        hlsl: 5,
    },
];

/// One material instance as the module reads it (`PreludeMaterial`): rows of four, the same layout in WGSL, MSL and
/// HLSL. Renderers fill one per draw with [`MaterialUniforms::new`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MaterialUniforms {
    /// Viewport width and height (device pixels), premultiplied alpha (1) or not (0), the corner shape
    /// ([`crate::CornerShape`] as a number).
    pub viewport: [f32; 4],
    /// Origin and size, device pixels.
    pub bounds: [f32; 4],
    /// The content mask: origin and size, device pixels.
    pub clip: [f32; 4],
    /// Corner radii, device pixels: top left, top right, bottom right, bottom left.
    pub radii: [f32; 4],
    /// Opacity, time (seconds), scale factor, unused.
    pub misc: [f32; 4],
    /// The fallback colour: RGBA, not premultiplied.
    pub fallback: [f32; 4],
    /// The material's parameters.
    pub params: [[f32; 4]; MATERIAL_PARAMS],
}

impl MaterialUniforms {
    /// The uniforms for one material in a viewport of `viewport` device pixels.
    pub fn new(
        material: &crate::PaintCustomMaterial,
        viewport: [f32; 2],
        premultiplied_alpha: bool,
    ) -> Self {
        let bounds = material.bounds;
        let clip = material.content_mask.bounds;
        let radii = material.corner_radii;
        let fallback = crate::Rgba::from(material.material.fallback);
        Self {
            viewport: [
                viewport[0],
                viewport[1],
                premultiplied_alpha as u32 as f32,
                material.corner_shape as u16 as f32,
            ],
            bounds: [
                bounds.origin.x.0,
                bounds.origin.y.0,
                bounds.size.width.0,
                bounds.size.height.0,
            ],
            clip: [
                clip.origin.x.0,
                clip.origin.y.0,
                clip.size.width.0,
                clip.size.height.0,
            ],
            radii: [
                radii.top_left.0,
                radii.top_right.0,
                radii.bottom_right.0,
                radii.bottom_left.0,
            ],
            misc: [material.material.opacity, material.time, material.scale, 0.],
            fallback: [fallback.r, fallback.g, fallback.b, fallback.a],
            params: material.material.params,
        }
    }

    /// The bytes a renderer uploads.
    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: `MaterialUniforms` is `repr(C)` and made only of `f32`s, so it has no padding and every byte is
        // initialised.
        unsafe {
            std::slice::from_raw_parts(
                (self as *const Self).cast::<u8>(),
                std::mem::size_of::<Self>(),
            )
        }
    }
}

/// The app's registered material shaders. Cheap to clone: the scene carries them to the renderer every frame.
#[derive(Clone, Debug, Default)]
pub struct MaterialShaders(Arc<Vec<Arc<MaterialShader>>>);

impl MaterialShaders {
    /// The shader registered as `id`.
    pub fn get(&self, id: ShaderId) -> Option<&MaterialShader> {
        self.0
            .iter()
            .find(|shader| shader.id == id)
            .map(|shader| &**shader)
    }

    /// The material renderers draw instead of one they can't draw: its fallback colour in its shape. Present once
    /// any shader is registered.
    pub fn fallback(&self) -> Option<&MaterialShader> {
        self.0.first().map(|shader| &**shader)
    }

    /// Registers `source` ([`crate::App::register_material_shader`]), joined with the prelude and the stage, after parsing, validating and translating it.
    /// Registering a source again returns the same id and does nothing else.
    pub fn register(&mut self, source: &str) -> Result<ShaderId, ShaderError> {
        let id = ShaderId::of(source);
        if self.get(id).is_some() {
            return Ok(id);
        }
        let shader = Arc::new(compile(source)?);
        let fallback = match self.0.is_empty() {
            true => Some(Arc::new(compile(FALLBACK_SOURCE)?)),
            false => None,
        };
        let mut shaders = Vec::with_capacity(self.0.len() + 2);
        shaders.extend(fallback);
        shaders.extend(self.0.iter().cloned());
        shaders.push(shader);
        self.0 = Arc::new(shaders);
        Ok(id)
    }
}

/// The prelude version a source names in its first line.
fn prelude_version(source: &str) -> Option<u32> {
    source
        .lines()
        .next()?
        .trim()
        .strip_prefix(VERSION_LINE.trim_end())?
        .trim()
        .parse()
        .ok()
}

/// Checks, joins, validates and translates one material shader. Pure: the same source gives the same result.
fn compile(source: &str) -> Result<MaterialShader, ShaderError> {
    let found = prelude_version(source);
    if found != Some(MATERIAL_PRELUDE_VERSION) {
        return Err(ShaderError::PreludeVersion {
            found,
            provided: MATERIAL_PRELUDE_VERSION,
        });
    }

    // The app's source comes first, so the parser's line numbers are its own. WGSL declarations may come in any
    // order.
    let with_prelude = format!("{source}\n{PRELUDE}");
    let module = parse(&with_prelude)?;
    let entry_point = module
        .functions
        .iter()
        .find(|(_, function)| function.name.as_deref() == Some(ENTRY_POINT));
    if !entry_point.is_some_and(|(_, function)| is_material_signature(&module, function)) {
        return Err(ShaderError::MissingEntryPoint);
    }

    let wgsl = format!("{with_prelude}\n{STAGE}");
    let module = parse(&wgsl)?;
    // Renderers bind only the prelude's resources.
    let foreign = module.global_variables.iter().find_map(|(_, global)| {
        let binding = global.binding.as_ref()?;
        let known = MATERIAL_BINDINGS
            .iter()
            .any(|row| row.group == binding.group && row.binding == binding.binding);
        (!known).then(|| (global.name.clone().unwrap_or_default(), *binding))
    });
    if let Some((name, binding)) = foreign {
        return Err(ShaderError::Invalid {
            message: format!(
                "`{name}` is bound at @group({}) @binding({}); a material shader reads only what the prelude binds",
                binding.group, binding.binding
            ),
        });
    }
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(&module)
    .map_err(|error| ShaderError::Invalid {
        message: error.emit_to_string(&wgsl),
    })?;

    let reads_backdrop = reads_global(&module, &info, "prelude_pyramid");
    Ok(MaterialShader {
        id: ShaderId::of(source),
        #[cfg(any(target_vendor = "apple", test))]
        msl: to_msl(&module, &info)?,
        #[cfg(any(target_os = "windows", test))]
        hlsl: to_hlsl(&module, &info)?,
        wgsl,
        reads_backdrop,
    })
}

fn parse(source: &str) -> Result<naga::Module, ShaderError> {
    naga::front::wgsl::parse_str(source).map_err(|error| {
        let location = error.location(source);
        ShaderError::Parse {
            message: error.message().to_string(),
            line: location.map_or(0, |location| location.line_number),
            column: location.map_or(0, |location| location.line_position),
        }
    })
}

/// Whether `function` is `fn material(i: MaterialInput) -> vec4<f32>`.
fn is_material_signature(module: &naga::Module, function: &naga::Function) -> bool {
    let [argument] = function.arguments.as_slice() else {
        return false;
    };
    let argument_is_input = module.types[argument.ty].name.as_deref() == Some("MaterialInput");
    let returns_vec4 = function.result.as_ref().is_some_and(|result| {
        module.types[result.ty].inner
            == naga::TypeInner::Vector {
                size: naga::VectorSize::Quad,
                scalar: naga::Scalar::F32,
            }
    });
    argument_is_input && returns_vec4
}

/// Whether the fragment entry point uses the global named `name`.
fn reads_global(module: &naga::Module, info: &naga::valid::ModuleInfo, name: &str) -> bool {
    let Some((global, _)) = module
        .global_variables
        .iter()
        .find(|(_, global)| global.name.as_deref() == Some(name))
    else {
        return false;
    };
    module
        .entry_points
        .iter()
        .enumerate()
        .filter(|(_, entry_point)| entry_point.stage == naga::ShaderStage::Fragment)
        .any(|(index, _)| !info.get_entry_point(index)[global].is_empty())
}

/// The two entry points' names after translation, vertex first.
#[cfg(any(target_vendor = "apple", target_os = "windows", test))]
fn entry_point_names(
    module: &naga::Module,
    names: &[Result<String, impl std::fmt::Display>],
    language: &'static str,
) -> Result<(String, String), ShaderError> {
    let name = |stage: naga::ShaderStage| {
        let index = module
            .entry_points
            .iter()
            .position(|entry_point| entry_point.stage == stage);
        match index.and_then(|index| names.get(index)) {
            Some(Ok(name)) => Ok(name.clone()),
            Some(Err(error)) => Err(ShaderError::Translate {
                language,
                message: error.to_string(),
            }),
            None => Err(ShaderError::Translate {
                language,
                message: format!("no {stage:?} entry point"),
            }),
        }
    };
    Ok((
        name(naga::ShaderStage::Vertex)?,
        name(naga::ShaderStage::Fragment)?,
    ))
}

#[cfg(any(target_vendor = "apple", target_os = "windows", test))]
fn resource_binding(binding: &MaterialBinding) -> naga::ResourceBinding {
    naga::ResourceBinding {
        group: binding.group,
        binding: binding.binding,
    }
}

#[cfg(any(target_vendor = "apple", test))]
fn to_msl(
    module: &naga::Module,
    info: &naga::valid::ModuleInfo,
) -> Result<TranslatedShader, ShaderError> {
    use naga::back::msl;
    let resources: msl::BindingMap = MATERIAL_BINDINGS
        .iter()
        .map(|binding| {
            let slot = Some(binding.metal);
            let target = match binding.resource {
                MaterialResource::Material | MaterialResource::Capture => msl::BindTarget {
                    buffer: slot,
                    ..Default::default()
                },
                MaterialResource::Pyramid => msl::BindTarget {
                    texture: slot,
                    ..Default::default()
                },
            };
            (resource_binding(binding), target)
        })
        .collect();
    let per_entry_point_map = module
        .entry_points
        .iter()
        .map(|entry_point| {
            let resources = msl::EntryPointResources {
                resources: resources.clone(),
                ..Default::default()
            };
            (entry_point.name.clone(), resources)
        })
        .collect();
    let options = msl::Options {
        lang_version: (2, 0),
        per_entry_point_map,
        fake_missing_bindings: false,
        ..Default::default()
    };
    let translate = |message: String| ShaderError::Translate {
        language: "MSL",
        message,
    };
    let (source, translation) =
        msl::write_string(module, info, &options, &msl::PipelineOptions::default())
            .map_err(|error| translate(error.to_string()))?;
    let (vertex, fragment) = entry_point_names(module, &translation.entry_point_names, "MSL")?;
    Ok(TranslatedShader {
        source,
        vertex,
        fragment,
    })
}

#[cfg(any(target_os = "windows", test))]
fn to_hlsl(
    module: &naga::Module,
    info: &naga::valid::ModuleInfo,
) -> Result<TranslatedShader, ShaderError> {
    use naga::back::hlsl;
    let binding_map = MATERIAL_BINDINGS
        .iter()
        .map(|binding| {
            let target = hlsl::BindTarget {
                space: 0,
                register: binding.hlsl,
                binding_array_size: None,
                dynamic_storage_buffer_offsets_index: None,
                restrict_indexing: false,
            };
            (resource_binding(binding), target)
        })
        .collect();
    let options = hlsl::Options {
        shader_model: hlsl::ShaderModel::V5_0,
        binding_map,
        fake_missing_bindings: false,
        ..Default::default()
    };
    let mut source = String::new();
    let reflection = hlsl::Writer::new(&mut source, &options, &hlsl::PipelineOptions::default())
        .write(module, info, None)
        .map_err(|error| ShaderError::Translate {
            language: "HLSL",
            message: error.to_string(),
        })?;
    let (vertex, fragment) = entry_point_names(module, &reflection.entry_point_names, "HLSL")?;
    Ok(TranslatedShader {
        source,
        vertex,
        fragment,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rings spreading from a point (params[0].xy, a fraction of the size) in a colour (params[1]). Reads nothing
    /// behind it.
    const RIPPLE: &str = "// material prelude 1
fn material(i: MaterialInput) -> vec4<f32> {
    let centre = i.params[0].xy * i.size;
    let colour = i.params[1];
    let d = distance(i.local, centre);
    let wave = 0.5 + 0.5 * sin(d * 0.25 - i.time * 6.0);
    let fade = exp(-d / max(i.size.x, i.size.y));
    return vec4<f32>(colour.rgb, colour.a * (0.35 + 0.65 * wave * fade));
}
";

    /// A vertical gradient (params[0] at the top, params[1] at the bottom) over the backdrop blurred by
    /// params[2].x.
    const GRADIENT: &str = "// material prelude 1
fn material(i: MaterialInput) -> vec4<f32> {
    let t = clamp(i.local.y / i.size.y, 0.0, 1.0);
    let tint = mix(i.params[0], i.params[1], t);
    let behind = backdrop(i.local, i.params[2].x);
    return vec4<f32>(mix(behind, tint.rgb, tint.a), 1.0);
}
";

    /// What registering a source gives, in a few words, so rows don't depend on the parser's wording.
    fn outcome(result: &Result<MaterialShader, ShaderError>) -> String {
        match result {
            Ok(shader) if shader.reads_backdrop => "reads the backdrop".into(),
            Ok(_) => "draws".into(),
            Err(ShaderError::PreludeVersion { found, .. }) => format!("prelude {found:?}"),
            Err(ShaderError::Parse { line, .. }) => format!("parse error on line {line}"),
            Err(ShaderError::MissingEntryPoint) => "no entry point".into(),
            Err(ShaderError::Invalid { .. }) => "invalid".into(),
            Err(ShaderError::Translate { language, .. }) => format!("no {language}"),
        }
    }

    #[test]
    fn registration_checks_the_shader() {
        // (name, source, outcome). One row per error a source can have, and the two example materials.
        let rows = [
            ("the ripple draws", RIPPLE.to_string(), "draws"),
            (
                "the gradient reads the backdrop",
                GRADIENT.to_string(),
                "reads the backdrop",
            ),
            (
                "bad WGSL is a parse error on its own line",
                "// material prelude 1\nfn material(i: MaterialInput) -> vec4<f32> {\n    return vec4<f32>(1.0, ;\n}\n"
                    .to_string(),
                "parse error on line 3",
            ),
            (
                "a type error does not validate",
                "// material prelude 1\nfn material(i: MaterialInput) -> vec4<f32> {\n    return i.local;\n}\n"
                    .to_string(),
                "invalid",
            ),
            (
                "a missing entry point",
                "// material prelude 1\nfn paint(i: MaterialInput) -> vec4<f32> {\n    return vec4<f32>(1.0);\n}\n"
                    .to_string(),
                "no entry point",
            ),
            (
                "an entry point with another signature",
                "// material prelude 1\nfn material(p: vec2<f32>) -> vec4<f32> {\n    return vec4<f32>(p, 0.0, 1.0);\n}\n"
                    .to_string(),
                "no entry point",
            ),
            (
                "a shader for another prelude version",
                RIPPLE.replace("prelude 1", "prelude 2"),
                "prelude Some(2)",
            ),
            (
                "a shader that names no prelude version",
                RIPPLE.replace("// material prelude 1\n", ""),
                "prelude None",
            ),
            (
                "a shader binding its own resources",
                format!("{RIPPLE}@group(2) @binding(0) var<uniform> extra: vec4<f32>;\n"),
                "invalid",
            ),
        ];
        for (name, source, expected) in rows {
            assert_eq!(outcome(&compile(&source)), expected, "{name}");
        }
    }

    #[test]
    fn registered_shaders_translate_for_every_renderer() {
        // naga's MSL and HLSL for both example materials and the fallback; the renderers compile these on their
        // platform (Metal on pixl-mac, Direct3D 11 in CI).
        for source in [RIPPLE, GRADIENT, FALLBACK_SOURCE] {
            let shader = compile(source).expect("the example materials register");
            // (language, translation, a mark of the language)
            let rows = [
                ("MSL", &shader.msl, "#include <metal_stdlib>"),
                ("HLSL", &shader.hlsl, "cbuffer"),
            ];
            for (language, translated, mark) in rows {
                assert!(
                    translated.source.contains(mark),
                    "{language}: {}",
                    translated.source
                );
                for entry_point in [&translated.vertex, &translated.fragment] {
                    assert!(
                        translated.source.contains(entry_point.as_str()),
                        "{language} names {entry_point}"
                    );
                }
            }
            assert!(
                !shader.hlsl.source.contains("space"),
                "shader model 5.0 has no register spaces"
            );
            assert!(
                !shader.hlsl.source.contains("SamplerState"),
                "Direct3D 11 binds no sampler heap"
            );
        }
    }

    #[test]
    fn the_registry_keeps_one_shader_per_source() {
        let mut shaders = MaterialShaders::default();
        assert!(
            shaders.fallback().is_none(),
            "nothing before the first shader"
        );
        let ripple = shaders.register(RIPPLE).expect("registers");
        assert_eq!(
            shaders.register(RIPPLE),
            Ok(ripple),
            "the same source, the same id"
        );
        let gradient = shaders.register(GRADIENT).expect("registers");
        assert_ne!(ripple, gradient);
        assert!(shaders.register("// material prelude 1\n").is_err());
        let ids: Vec<_> = shaders.0.iter().map(|shader| shader.id).collect();
        assert_eq!(ids, [ShaderId::of(FALLBACK_SOURCE), ripple, gradient]);
        assert_eq!(shaders.fallback().map(|shader| shader.id), Some(ids[0]));
    }

    #[test]
    fn parameters_are_set_by_index() {
        let material = CustomMaterial::new(ShaderId(1), crate::black())
            .param(1, [1., 2., 3., 4.])
            .param(MATERIAL_PARAMS, [9.; 4]);
        assert_eq!(material.params[1], [1., 2., 3., 4.]);
        assert!(
            material
                .params
                .iter()
                .enumerate()
                .all(|(index, row)| index == 1 || *row == [0.; 4]),
            "an index past the last changes nothing"
        );
    }

    #[test]
    fn the_uniforms_are_rows_of_four() {
        // The prelude's `PreludeMaterial`: six vec4 rows, then the parameters.
        assert_eq!(
            std::mem::size_of::<MaterialUniforms>(),
            (6 + MATERIAL_PARAMS) * 16
        );
        assert_eq!(std::mem::offset_of!(MaterialUniforms, params), 6 * 16);
    }

    #[test]
    fn the_uniforms_carry_the_corner_shape() {
        // (shape, `viewport.w`): the stage's `prelude_sdf` picks the distance by this number. One row per shape.
        let rows = [(CornerShape::Circular, 0.), (CornerShape::Continuous, 1.)];
        for (corner_shape, expected) in rows {
            let material = PaintCustomMaterial {
                order: 0,
                tier: MaterialTier::Full,
                corner_shape,
                bounds: Bounds::default(),
                content_mask: ContentMask::default(),
                corner_radii: Corners::default(),
                material: CustomMaterial::new(ShaderId(1), Hsla::default()),
                time: 0.,
                scale: 1.,
            };
            let uniforms = MaterialUniforms::new(&material, [64., 32.], false);
            assert_eq!(uniforms.viewport[3], expected, "{corner_shape:?}");
        }
    }
}
