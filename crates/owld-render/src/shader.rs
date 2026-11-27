//! WGSL shader-pack runtime: fullscreen render pipelines driven by pack
//! uniforms.
//!
//! A [`ShaderProgram`] owns one render pipeline compiled from a pack's WGSL
//! source. The vertex stage is the fixed fullscreen triangle in
//! `shaders/fullscreen.wgsl`; the pack supplies only the fragment entry point.
//!
//! Bindings (group 0):
//!
//! - binding 0: [`Builtins`] uniform, 32 bytes, always present;
//! - binding 1: pack parameters, present only when the pack declares any.
//!
//! Render targets must use [`wgpu::TextureFormat::Rgba8Unorm`]; this matches
//! [`crate::gpu::HeadlessGpu`] previews and the offscreen path the daemon uses
//! before handing a frame to the presenter.

use std::collections::BTreeMap;
use std::time::Duration;

use owld_core::{ParamType, ParamValue, UniformLayout};
use thiserror::Error;

use crate::gpu::ReadbackBuffer;

/// Size of the fixed built-in uniform block.
pub const BUILTINS_SIZE: u64 = 32;

/// Format every shader pipeline is built for.
pub const SHADER_TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

const FULLSCREEN_VERTEX: &str = include_str!("shaders/fullscreen.wgsl");

/// Errors from shader compilation, parameter upload, and preview readback.
#[derive(Debug, Error)]
pub enum ShaderRenderError {
    /// WGSL compilation or pipeline validation failed.
    #[error("shader entry point `{entrypoint}` failed validation: {message}")]
    Compile {
        /// Fragment entry point that was requested.
        entrypoint: String,
        /// wgpu's validation text.
        message: String,
    },

    /// A parameter value did not match its declared type.
    #[error("parameter `{name}`: {message}")]
    InvalidParam {
        /// Parameter name.
        name: String,
        /// What was wrong.
        message: String,
    },

    /// A declared parameter was missing from the supplied value map.
    #[error("parameter `{name}` is missing from the value map")]
    MissingParam {
        /// Parameter name.
        name: String,
    },

    /// A value was supplied for a parameter the layout does not declare.
    #[error("parameter `{name}` is not declared by this shader pack")]
    UnknownParam {
        /// Parameter name.
        name: String,
    },

    /// The requested preview or render target has no pixels.
    #[error("render target is empty ({width}x{height})")]
    EmptyTarget {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
    },

    /// Copying preview pixels back from the GPU failed.
    #[error("preview readback failed: {0}")]
    Preview(String),
}

/// A compiled shader-pack pipeline plus its uniform buffers.
pub struct ShaderProgram {
    layout: UniformLayout,
    pipeline: wgpu::RenderPipeline,
    pipeline_layout: wgpu::PipelineLayout,
    bind_group: wgpu::BindGroup,
    device: wgpu::Device,
    builtins: wgpu::Buffer,
    params: Option<wgpu::Buffer>,
    params_data: Vec<u8>,
    resolution: (u32, u32),
}

impl std::fmt::Debug for ShaderProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShaderProgram")
            .field("params", &self.layout.fields.len())
            .field("param_bytes", &self.layout.size)
            .finish_non_exhaustive()
    }
}

impl ShaderProgram {
    /// Compile `source` and build a fullscreen pipeline.
    ///
    /// `entrypoint` is the fragment entry point; the vertex entry point is
    /// always `vs_main` from the built-in fullscreen triangle. Compilation
    /// errors are returned, never panicked.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: &str,
        entrypoint: &str,
        layout: &UniformLayout,
    ) -> Result<Self, ShaderRenderError> {
        let builtins = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("owld-shader-builtins"),
            size: BUILTINS_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let params = if layout.size > 0 {
            Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("owld-shader-params"),
                size: u64::from(layout.size),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }))
        } else {
            None
        };

        let bind_group_layout = create_bind_group_layout(device, layout);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("owld-shader-pipeline-layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        let pipeline = build_pipeline(device, &pipeline_layout, source, entrypoint)?;

        let mut entries = vec![wgpu::BindGroupEntry {
            binding: 0,
            resource: builtins.as_entire_binding(),
        }];
        if let Some(buffer) = &params {
            entries.push(wgpu::BindGroupEntry {
                binding: 1,
                resource: buffer.as_entire_binding(),
            });
        }
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("owld-shader-bind-group"),
            layout: &bind_group_layout,
            entries: &entries,
        });

        let program = Self {
            layout: layout.clone(),
            pipeline,
            pipeline_layout,
            bind_group,
            device: device.clone(),
            builtins,
            params,
            params_data: vec![0; layout.size as usize],
            resolution: (0, 0),
        };
        queue.write_buffer(&program.builtins, 0, &[0u8; BUILTINS_SIZE as usize]);
        Ok(program)
    }

    /// Replace the shader while keeping the current pipeline live until the
    /// replacement has compiled successfully.
    ///
    /// On error the existing pipeline, bind group, and uniforms are unchanged.
    pub fn reload(
        &mut self,
        device: &wgpu::Device,
        _queue: &wgpu::Queue,
        source: &str,
        entrypoint: &str,
    ) -> Result<(), ShaderRenderError> {
        let pipeline = build_pipeline(device, &self.pipeline_layout, source, entrypoint)?;
        self.pipeline = pipeline;
        Ok(())
    }

    /// Write the current parameter values into the uniform buffer.
    ///
    /// The map must contain every declared parameter and nothing else. Values
    /// are range-checked against the layout's declared types; failures leave
    /// the previous values in place.
    pub fn set_params(
        &mut self,
        values: &BTreeMap<String, ParamValue>,
    ) -> Result<(), ShaderRenderError> {
        if self.layout.size == 0 {
            if let Some(name) = values.keys().next() {
                return Err(ShaderRenderError::UnknownParam { name: name.clone() });
            }
            return Ok(());
        }
        self.params_data = encode_params(&self.layout, values)?;
        Ok(())
    }

    /// Tell the program the render target size written into `u_resolution`.
    ///
    /// The `render` signature only receives a texture view, which does not
    /// expose its dimensions. Callers that render into a surface must set this
    /// once per resize (and once at startup); `render_preview` does it for you.
    pub fn set_target_size(&mut self, width: u32, height: u32) {
        self.resolution = (width, height);
    }

    /// Draw one frame into `target_view`.
    ///
    /// `target_view` must come from an `Rgba8Unorm` texture. Built-ins are
    /// written every frame; parameter data is uploaded from the values last
    /// passed to [`Self::set_params`]. `u_resolution` comes from
    /// [`Self::set_target_size`] (zero until set).
    pub fn render(
        &mut self,
        queue: &wgpu::Queue,
        target_view: &wgpu::TextureView,
        time: Duration,
        fps: f32,
        cursor: Option<(f32, f32)>,
    ) {
        let (width, height) = self.resolution;
        self.render_sized(queue, target_view, time, fps, cursor, (width, height));
    }

    fn render_sized(
        &mut self,
        queue: &wgpu::Queue,
        target_view: &wgpu::TextureView,
        time: Duration,
        fps: f32,
        cursor: Option<(f32, f32)>,
        size: (u32, u32),
    ) {
        let (width, height) = size;
        let mut bytes = [0u8; BUILTINS_SIZE as usize];
        put_f32(&mut bytes, 0, time.as_secs_f64() as f32);
        put_f32(&mut bytes, 4, fps);
        put_f32(&mut bytes, 8, width as f32);
        put_f32(&mut bytes, 12, height as f32);
        let (cursor_x, cursor_y, active) = match cursor {
            Some((x, y)) => (x, y, 1u32),
            None => (0.0, 0.0, 0u32),
        };
        put_f32(&mut bytes, 16, cursor_x);
        put_f32(&mut bytes, 20, cursor_y);
        put_u32(&mut bytes, 24, active);
        queue.write_buffer(&self.builtins, 0, &bytes);
        if let Some(buffer) = &self.params {
            queue.write_buffer(buffer, 0, &self.params_data);
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("owld-shader-encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("owld-shader-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit(Some(encoder.finish()));
    }
}

/// A reusable offscreen render target for a live shader clock.
///
/// Shader wallpapers redraw continuously; allocating a texture and a staging
/// buffer per frame is measurable driver churn. This keeps both alive for the
/// lifetime of the output clock.
pub struct ShaderTarget {
    width: u32,
    height: u32,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    readback: ReadbackBuffer,
}

impl std::fmt::Debug for ShaderTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShaderTarget")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

impl ShaderTarget {
    /// Allocate a target for `width × height`.
    pub fn new(device: &wgpu::Device, width: u32, height: u32) -> Result<Self, ShaderRenderError> {
        if width == 0 || height == 0 {
            return Err(ShaderRenderError::EmptyTarget { width, height });
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("owld-shader-target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: SHADER_TARGET_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let readback = ReadbackBuffer::new(device, (width, height))
            .map_err(|error| ShaderRenderError::Preview(error.to_string()))?;
        Ok(Self {
            width,
            height,
            texture,
            view,
            readback,
        })
    }

    /// Reallocate when the compositor configures a new surface size.
    pub fn resize(
        &mut self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> Result<(), ShaderRenderError> {
        if (width, height) == (self.width, self.height) {
            return Ok(());
        }
        *self = Self::new(device, width, height)?;
        Ok(())
    }

    /// Target size.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Draw one frame and return tightly packed RGBA8 pixels.
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        program: &mut ShaderProgram,
        time: Duration,
        fps: f32,
        cursor: Option<(f32, f32)>,
    ) -> Result<Vec<u8>, ShaderRenderError> {
        program.render_sized(
            queue,
            &self.view,
            time,
            fps,
            cursor,
            (self.width, self.height),
        );
        self.readback
            .read(device, queue, &self.texture, (self.width, self.height))
            .map_err(|error| ShaderRenderError::Preview(error.to_string()))
    }
}

/// Render a WGSL program into an offscreen `Rgba8Unorm` texture and return
/// tightly packed RGBA8 pixels (row-major, top-left origin).
///
/// This is the golden-test and daemon-preview entry point. `fps` is reported as
/// zero and the cursor is inactive; use [`ShaderProgram::render`] directly when
/// those built-ins matter.
pub fn render_preview(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    program: &mut ShaderProgram,
    width: u32,
    height: u32,
    time: Duration,
) -> Result<Vec<u8>, ShaderRenderError> {
    render_preview_at(device, queue, program, width, height, time, 0.0, None)
}

/// Like [`render_preview`], with the animation values a live clock supplies.
#[allow(clippy::too_many_arguments)] // device/queue/program/target/time/fps/cursor are independent inputs
pub fn render_preview_at(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    program: &mut ShaderProgram,
    width: u32,
    height: u32,
    time: Duration,
    fps: f32,
    cursor: Option<(f32, f32)>,
) -> Result<Vec<u8>, ShaderRenderError> {
    if width == 0 || height == 0 {
        return Err(ShaderRenderError::EmptyTarget { width, height });
    }

    let mut target = ShaderTarget::new(device, width, height)?;
    target.render(device, queue, program, time, fps, cursor)
}

fn create_bind_group_layout(
    device: &wgpu::Device,
    layout: &UniformLayout,
) -> wgpu::BindGroupLayout {
    let mut entries = vec![wgpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: wgpu::BufferSize::new(BUILTINS_SIZE),
        },
        count: None,
    }];
    if layout.size > 0 {
        entries.push(wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(u64::from(layout.size)),
            },
            count: None,
        });
    }

    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("owld-shader-bind-group-layout"),
        entries: &entries,
    })
}

fn build_pipeline(
    device: &wgpu::Device,
    pipeline_layout: &wgpu::PipelineLayout,
    source: &str,
    entrypoint: &str,
) -> Result<wgpu::RenderPipeline, ShaderRenderError> {
    device.push_error_scope(wgpu::ErrorFilter::Validation);

    let vertex = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("owld-shader-vertex"),
        source: wgpu::ShaderSource::Wgsl(FULLSCREEN_VERTEX.into()),
    });
    let fragment = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("owld-shader-fragment"),
        source: wgpu::ShaderSource::Wgsl(source.to_string().into()),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("owld-shader-pipeline"),
        layout: Some(pipeline_layout),
        vertex: wgpu::VertexState {
            module: &vertex,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &fragment,
            entry_point: Some(entrypoint),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: SHADER_TARGET_FORMAT,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview: None,
        cache: None,
    });

    match pollster::block_on(device.pop_error_scope()) {
        Some(error) => Err(ShaderRenderError::Compile {
            entrypoint: entrypoint.to_string(),
            message: error.to_string(),
        }),
        None => Ok(pipeline),
    }
}

fn encode_params(
    layout: &UniformLayout,
    values: &BTreeMap<String, ParamValue>,
) -> Result<Vec<u8>, ShaderRenderError> {
    let mut bytes = vec![0u8; layout.size as usize];
    for field in &layout.fields {
        let name = &field.name;
        let value = values
            .get(name)
            .ok_or_else(|| ShaderRenderError::MissingParam { name: name.clone() })?;
        let offset = field.offset as usize;
        match (field.ty, value) {
            (ParamType::Float { min, max }, ParamValue::Float(value)) => {
                check_float(name, *value, Some((min, max)))?;
                put_f32(&mut bytes, offset, *value);
            }
            (ParamType::Int { min, max }, ParamValue::Int(value)) => {
                if *value < min || *value > max {
                    return Err(invalid(
                        name,
                        format!("value {value} is outside {min}..={max}"),
                    ));
                }
                put_i32(&mut bytes, offset, *value);
            }
            (ParamType::Bool, ParamValue::Bool(value)) => {
                put_u32(&mut bytes, offset, u32::from(*value));
            }
            (ParamType::Color, ParamValue::Color(value)) => {
                for (index, channel) in value.iter().enumerate() {
                    check_float(name, *channel, Some((0.0, 1.0)))?;
                    put_f32(&mut bytes, offset + index * 4, *channel);
                }
            }
            (ParamType::Vec2 { min, max }, ParamValue::Vec2(value)) => {
                for (index, component) in value.iter().enumerate() {
                    let bounds = match (min, max) {
                        (Some(min), Some(max)) => Some((min[index], max[index])),
                        (Some(min), None) => Some((min[index], f32::INFINITY)),
                        (None, Some(max)) => Some((f32::NEG_INFINITY, max[index])),
                        (None, None) => None,
                    };
                    check_float(name, *component, bounds)?;
                    put_f32(&mut bytes, offset + index * 4, *component);
                }
            }
            (expected, actual) => {
                return Err(invalid(
                    name,
                    format!(
                        "expected {}, got {}",
                        type_name(expected),
                        value_name(actual)
                    ),
                ));
            }
        }
    }

    for name in values.keys() {
        if !layout.fields.iter().any(|field| &field.name == name) {
            return Err(ShaderRenderError::UnknownParam { name: name.clone() });
        }
    }
    Ok(bytes)
}

fn check_float(
    name: &str,
    value: f32,
    bounds: Option<(f32, f32)>,
) -> Result<(), ShaderRenderError> {
    if !value.is_finite() {
        return Err(invalid(name, "value must be finite".to_string()));
    }
    if let Some((min, max)) = bounds {
        if value < min || value > max {
            return Err(invalid(
                name,
                format!("value {value} is outside {min}..={max}"),
            ));
        }
    }
    Ok(())
}

fn invalid(name: &str, message: String) -> ShaderRenderError {
    ShaderRenderError::InvalidParam {
        name: name.to_string(),
        message,
    }
}

fn type_name(ty: ParamType) -> &'static str {
    match ty {
        ParamType::Float { .. } => "a float",
        ParamType::Int { .. } => "an int",
        ParamType::Bool => "a bool",
        ParamType::Color => "a colour",
        ParamType::Vec2 { .. } => "a vec2",
    }
}

fn value_name(value: &ParamValue) -> &'static str {
    match value {
        ParamValue::Float(_) => "a float",
        ParamValue::Int(_) => "an int",
        ParamValue::Bool(_) => "a bool",
        ParamValue::Color(_) => "a colour",
        ParamValue::Vec2(_) => "a vec2",
    }
}

fn put_f32(bytes: &mut [u8], offset: usize, value: f32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_i32(bytes: &mut [u8], offset: usize, value: i32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::HeadlessGpu;
    use owld_core::ShaderPack;

    const SOLID_RED: &str = r#"
@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0, 0.0, 0.0, 1.0);
}
"#;

    const SOLID_GREEN: &str = r#"
@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 1.0, 0.0, 1.0);
}
"#;

    const TIME_SHADER: &str = r#"
struct Builtins {
    u_time: f32,
    u_fps: f32,
    u_resolution: vec2<f32>,
    u_cursor: vec2<f32>,
    u_cursor_active: u32,
    _pad: u32,
}
@group(0) @binding(0) var<uniform> builtins: Builtins;

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return vec4<f32>(builtins.u_time / 10.0, 0.0, 0.0, 1.0);
}
"#;

    const PARAM_SHADER: &str = r#"
struct Params {
    value: f32,
}
@group(0) @binding(1) var<uniform> params: Params;

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return vec4<f32>(params.value, 0.0, 0.0, 1.0);
}
"#;

    fn pack(body: &str) -> ShaderPack {
        let text = format!(
            "schema = 1\nid = \"test\"\nname = \"Test\"\nversion = \"1\"\nauthor = \"OWLD\"\nlicense = \"GPL-3.0-or-later\"\nentrypoint = \"fs_main\"\n{body}"
        );
        ShaderPack::from_toml_str(&text).expect("test pack")
    }

    fn gpu() -> Option<HeadlessGpu> {
        match HeadlessGpu::new().expect("device creation must not fail") {
            Some(gpu) => {
                eprintln!("running on adapter: {}", gpu.adapter_info());
                Some(gpu)
            }
            None => {
                eprintln!("skipping: no wgpu adapter on this machine");
                None
            }
        }
    }

    #[test]
    fn a_solid_shader_renders_the_expected_pixels() {
        let Some(gpu) = gpu() else { return };
        let layout = UniformLayout {
            fields: Vec::new(),
            size: 0,
        };
        let mut program =
            ShaderProgram::new(gpu.device(), gpu.queue(), SOLID_RED, "fs_main", &layout)
                .expect("solid shader compiles");

        let pixels = render_preview(
            gpu.device(),
            gpu.queue(),
            &mut program,
            64,
            64,
            Duration::ZERO,
        )
        .expect("preview renders");
        assert_eq!(pixels.len(), 64 * 64 * 4);
        for pixel in pixels.chunks_exact(4) {
            assert_eq!(pixel, [255, 0, 0, 255]);
        }
    }

    #[test]
    fn u_time_changes_the_output() {
        let Some(gpu) = gpu() else { return };
        let layout = UniformLayout {
            fields: Vec::new(),
            size: 0,
        };
        let mut program =
            ShaderProgram::new(gpu.device(), gpu.queue(), TIME_SHADER, "fs_main", &layout)
                .expect("time shader compiles");

        let early = render_preview(
            gpu.device(),
            gpu.queue(),
            &mut program,
            8,
            8,
            Duration::from_secs(1),
        )
        .expect("early preview");
        let late = render_preview(
            gpu.device(),
            gpu.queue(),
            &mut program,
            8,
            8,
            Duration::from_secs(5),
        )
        .expect("late preview");
        assert_ne!(early, late);
        assert!(late[0] > early[0], "red must rise with u_time");
    }

    #[test]
    fn parameter_values_change_the_output() {
        let Some(gpu) = gpu() else { return };
        let layout = pack(
            "[[params]]\nname = \"value\"\ntype = \"float\"\nmin = 0.0\nmax = 1.0\ndefault = 0.0\n",
        )
        .uniform_layout();
        let mut program =
            ShaderProgram::new(gpu.device(), gpu.queue(), PARAM_SHADER, "fs_main", &layout)
                .expect("param shader compiles");

        let mut values = BTreeMap::new();
        values.insert("value".to_string(), ParamValue::Float(0.25));
        program.set_params(&values).expect("valid params");
        let dim = render_preview(
            gpu.device(),
            gpu.queue(),
            &mut program,
            8,
            8,
            Duration::ZERO,
        )
        .expect("dim preview");
        assert!((dim[0] as i32 - 64).abs() <= 1, "0.25 is about 64/255");

        values.insert("value".to_string(), ParamValue::Float(0.75));
        program.set_params(&values).expect("valid params");
        let bright = render_preview(
            gpu.device(),
            gpu.queue(),
            &mut program,
            8,
            8,
            Duration::ZERO,
        )
        .expect("bright preview");
        assert!((bright[0] as i32 - 191).abs() <= 1, "0.75 is about 191/255");
        assert!(bright[0] > dim[0]);
    }

    #[test]
    fn invalid_wgsl_returns_an_error_instead_of_panicking() {
        let Some(gpu) = gpu() else { return };
        let layout = UniformLayout {
            fields: Vec::new(),
            size: 0,
        };
        let error = match ShaderProgram::new(
            gpu.device(),
            gpu.queue(),
            "this is not wgsl",
            "fs_main",
            &layout,
        ) {
            Err(error) => error,
            Ok(_) => panic!("invalid wgsl must not compile"),
        };
        assert!(matches!(error, ShaderRenderError::Compile { .. }));
        assert!(error.to_string().contains("fs_main"));
    }

    #[test]
    fn reload_swaps_on_success_and_keeps_the_old_pipeline_on_failure() {
        let Some(gpu) = gpu() else { return };
        let layout = UniformLayout {
            fields: Vec::new(),
            size: 0,
        };
        let mut program =
            ShaderProgram::new(gpu.device(), gpu.queue(), SOLID_RED, "fs_main", &layout)
                .expect("red shader compiles");
        let red = render_preview(
            gpu.device(),
            gpu.queue(),
            &mut program,
            8,
            8,
            Duration::ZERO,
        )
        .expect("red preview");
        assert_eq!(&red[0..4], &[255, 0, 0, 255]);

        program
            .reload(gpu.device(), gpu.queue(), SOLID_GREEN, "fs_main")
            .expect("valid reload succeeds");
        let green = render_preview(
            gpu.device(),
            gpu.queue(),
            &mut program,
            8,
            8,
            Duration::ZERO,
        )
        .expect("green preview");
        assert_eq!(&green[0..4], &[0, 255, 0, 255]);

        assert!(
            program
                .reload(gpu.device(), gpu.queue(), "this is not wgsl", "fs_main")
                .is_err()
        );
        let still_green = render_preview(
            gpu.device(),
            gpu.queue(),
            &mut program,
            8,
            8,
            Duration::ZERO,
        )
        .expect("old pipeline still renders");
        assert_eq!(&still_green[0..4], &[0, 255, 0, 255]);
    }

    #[test]
    fn preview_rows_are_tightly_packed() {
        let Some(gpu) = gpu() else { return };
        let layout = UniformLayout {
            fields: Vec::new(),
            size: 0,
        };
        let mut program =
            ShaderProgram::new(gpu.device(), gpu.queue(), SOLID_RED, "fs_main", &layout)
                .expect("red shader compiles");

        let pixels = render_preview(
            gpu.device(),
            gpu.queue(),
            &mut program,
            3,
            2,
            Duration::ZERO,
        )
        .expect("odd-width preview");
        assert_eq!(pixels.len(), 3 * 2 * 4, "row padding must be removed");
        assert!(
            pixels
                .chunks_exact(4)
                .all(|pixel| pixel == [255, 0, 0, 255])
        );
    }

    #[test]
    fn all_sixteen_parameters_are_written_at_their_offsets() {
        let mut body = String::new();
        for index in 0..16 {
            body.push_str(&format!(
                "[[params]]\nname = \"p{index}\"\ntype = \"float\"\nmin = 0.0\nmax = 100.0\ndefault = 0.0\n"
            ));
        }
        let layout = pack(&body).uniform_layout();
        assert_eq!(layout.size, 64);
        let values: BTreeMap<String, ParamValue> = (0..16)
            .map(|index| (format!("p{index}"), ParamValue::Float(index as f32)))
            .collect();
        let bytes = encode_params(&layout, &values).expect("all params encode");
        assert_eq!(bytes.len(), 64);
        for index in 0..16 {
            let offset = index * 4;
            let value = f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
            assert_eq!(value, index as f32, "p{index} offset {offset}");
        }
    }

    #[test]
    fn out_of_range_parameters_are_typed_errors() {
        let layout = pack(
            "[[params]]\nname = \"value\"\ntype = \"float\"\nmin = 0.0\nmax = 1.0\ndefault = 0.0\n",
        )
        .uniform_layout();
        let mut values = BTreeMap::new();
        values.insert("value".to_string(), ParamValue::Float(2.0));
        let error = encode_params(&layout, &values).unwrap_err();
        assert!(matches!(error, ShaderRenderError::InvalidParam { .. }));
        assert!(error.to_string().contains("outside 0..=1"));

        values.insert("value".to_string(), ParamValue::Float(f32::NAN));
        assert!(encode_params(&layout, &values).is_err());
    }
}
