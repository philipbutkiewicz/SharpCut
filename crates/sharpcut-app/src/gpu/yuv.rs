use slint::wgpu_30::wgpu;

pub const SHADER: &str = r"
struct U { y_off: f32, y_rng: f32, c_off: f32, c_rng: f32, scale: f32, rv: f32, gu: f32, gv: f32, bu: f32, p0: f32, p1: f32, p2: f32 }
@group(0) @binding(0) var ytex: texture_2d<f32>;
@group(0) @binding(1) var ctex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
@group(0) @binding(3) var<uniform> u: U;
@group(0) @binding(4) var<uniform> crop: vec4<f32>;
struct V { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: V;
    o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2<f32>(p.x, 1.0 - p.y) * crop.xy + crop.zw;
    return o;
}
@fragment fn fs(v: V) -> @location(0) vec4<f32> {
    let y = (textureSample(ytex, samp, v.uv).r * u.scale - u.y_off) / u.y_rng;
    // Chroma rows and columns ahead of the picture must not be filtered into its edge.
    let size = vec2<f32>(textureDimensions(ctex));
    let first = (floor(crop.zw * size + 0.01) + 0.5) / size;
    let c = (textureSample(ctex, samp, max(v.uv, first)).rg * u.scale - u.c_off) / u.c_rng;
    let r = y + u.rv * c.y;
    let g = y - u.gu * c.x - u.gv * c.y;
    let b = y + u.bu * c.x;
    return vec4<f32>(clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
";

/// The size of the source textures, and the size and top left corner of the picture inside them.
pub struct Extent {
    pub texture: (u32, u32),
    pub picture: (u32, u32),
    pub offset: (u32, u32),
}

pub struct YuvPass {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniforms: [wgpu::Buffer; 8],
}

impl YuvPass {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> YuvPass {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let uniform_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                tex_entry(0),
                tex_entry(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                uniform_entry(3),
                uniform_entry(4),
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        // Index is full * 4 + ten_bit * 2 + bt709. 10-bit samples are stored in the high bits of 16.
        const TEN: f32 = 65535.0 / 64.0;
        let ranges: [[f32; 5]; 4] = [
            [16.0, 219.0, 128.0, 224.0, 255.0],
            [64.0, 876.0, 512.0, 896.0, TEN],
            [0.0, 255.0, 128.0, 255.0, 255.0],
            [0.0, 1023.0, 512.0, 1023.0, TEN],
        ];
        let matrices: [[f32; 4]; 2] = [
            [1.402, 0.3441, 0.7141, 1.772],
            [1.5748, 0.1873, 0.4681, 1.8556],
        ];
        let params: [[f32; 12]; 8] = std::array::from_fn(|i| {
            let (r, m) = (ranges[i / 2], matrices[i % 2]);
            [
                r[0], r[1], r[2], r[3], r[4], m[0], m[1], m[2], m[3], 0.0, 0.0, 0.0,
            ]
        });
        let uniforms = params.map(|p| {
            let b = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 48,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(
                &b,
                0,
                &p.iter().flat_map(|f| f.to_ne_bytes()).collect::<Vec<_>>(),
            );
            b
        });
        YuvPass {
            device,
            queue,
            pipeline,
            layout,
            sampler,
            uniforms,
        }
    }

    /// The output shows the picture only. The returned index lets a caller wait until the GPU has
    /// finished reading the source views.
    #[cfg(any(not(target_os = "linux"), test))]
    pub fn convert(
        &self,
        yv: &wgpu::TextureView,
        cv: &wgpu::TextureView,
        ten_bit: bool,
        full: bool,
        bt709: bool,
        extent: Extent,
    ) -> (wgpu::Texture, wgpu::SubmissionIndex) {
        self.convert_after(yv, cv, ten_bit, full, bt709, (extent, None))
    }

    /// `convert`, with commands to submit just ahead of it.
    pub fn convert_after(
        &self,
        yv: &wgpu::TextureView,
        cv: &wgpu::TextureView,
        ten_bit: bool,
        full: bool,
        bt709: bool,
        (extent, before): (Extent, Option<wgpu::CommandBuffer>),
    ) -> (wgpu::Texture, wgpu::SubmissionIndex) {
        let (src, (w, h)) = (extent.texture, extent.picture);
        let out = self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let (left, top) = extent.offset;
        let crop = [
            w as f32 / src.0 as f32,
            h as f32 / src.1 as f32,
            left as f32 / src.0 as f32,
            top as f32 / src.1 as f32,
        ];
        let crop_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM,
            mapped_at_creation: true,
        });
        crop_buf
            .slice(..)
            .get_mapped_range_mut()
            .unwrap()
            .copy_from_slice(
                &crop
                    .iter()
                    .flat_map(|f| f.to_ne_bytes())
                    .collect::<Vec<_>>(),
            );
        crop_buf.unmap();
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(yv),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(cv),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.uniforms
                        [full as usize * 4 + ten_bit as usize * 2 + bt709 as usize]
                        .as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: crop_buf.as_entire_binding(),
                },
            ],
        });
        let ov = out.create_view(&Default::default());
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &ov,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        let commands = before.into_iter().chain([enc.finish()]);
        let submitted = self.queue.submit(commands);
        (out, submitted)
    }
}
