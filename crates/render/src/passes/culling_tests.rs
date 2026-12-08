use std::{f32::consts::FRAC_PI_2, sync::mpsc};

use futures_executor::block_on;
use glam::{Mat4, Quat, Vec3, camera::rh::proj::directx};

use super::*;
use crate::{
    device::TEXTURE_SLOTS,
    pipelines::{self, DEPTH},
    shader::Sources,
};

const SEED_DEPTH_WGSL: &str = "
@group(0) @binding(0) var source: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4f {
    let positions = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    return vec4f(positions[index], 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) position: vec4f) -> @builtin(frag_depth) f32 {
    return textureLoad(source, vec2i(position.xy), 0).r;
}
";

#[test]
fn structs_have_expected_gpu_sizes() {
    assert_eq!(size_of::<DrawIndexedIndirectArgs>(), 20);
    assert_eq!(size_of::<GpuMeshSpan>(), 32);
    assert_eq!(size_of::<GpuCullObject>(), 32);
    assert_eq!(size_of::<CullParams>() % 16, 0);
    assert_eq!(VISIBILITY_BYTES, 8192);
}

#[test]
fn frustum_culling_handles_all_six_planes_and_boundaries() {
    let proj = directx::perspective(FRAC_PI_2, 1.0, 100.0, 1.0);
    let planes = extract_frustum_planes(proj);

    let cases = [
        ("inside center", Vec3::new(0.0, 0.0, -10.0), 1.0, true),
        ("outside left", Vec3::new(-15.0, 0.0, -10.0), 1.0, false),
        ("outside right", Vec3::new(15.0, 0.0, -10.0), 1.0, false),
        ("outside bottom", Vec3::new(0.0, -15.0, -10.0), 1.0, false),
        ("outside top", Vec3::new(0.0, 15.0, -10.0), 1.0, false),
        ("outside far", Vec3::new(0.0, 0.0, -105.0), 1.0, false),
        ("outside near", Vec3::new(0.0, 0.0, 1.0), 0.5, false),
        ("behind camera", Vec3::new(0.0, 0.0, 20.0), 2.0, false),
        ("straddling left", Vec3::new(-10.5, 0.0, -10.0), 1.0, true),
        ("straddling near", Vec3::new(0.0, 0.0, -0.5), 1.0, true),
        ("straddling far", Vec3::new(0.0, 0.0, -100.5), 1.0, true),
    ];

    for (label, center, radius, expected) in cases {
        assert_eq!(sphere_in_frustum(&planes, center, radius), expected, "{label}");
    }

    let infinite_proj = directx::perspective_infinite_reverse(FRAC_PI_2, 1.0, 0.05);
    let infinite_planes = extract_frustum_planes(infinite_proj);
    assert!(infinite_planes.iter().flatten().all(|v| v.is_finite()));
    assert!(sphere_in_frustum(&infinite_planes, Vec3::new(0.0, 0.0, -10_000.0), 1.0));
    assert!(!sphere_in_frustum(&infinite_planes, Vec3::new(0.0, 0.0, 5.0), 1.0));
}

#[test]
fn world_bounding_sphere_transforms_center_and_scales_radius() {
    let translation = Affine3A::from_translation(Vec3::new(3.0, -4.0, 5.0));
    let sphere = world_bounding_sphere(&translation, [1.0, 2.0, -1.0], 2.5);
    assert_eq!(sphere, [4.0, -2.0, 4.0, 2.5]);

    let rotated = Affine3A::from_rotation_y(FRAC_PI_2);
    let sphere = world_bounding_sphere(&rotated, [1.0, 0.0, 0.0], 2.0);
    assert!((sphere[0] - 0.0).abs() < 1e-5);
    assert!((sphere[1] - 0.0).abs() < 1e-5);
    assert!((sphere[2] - (-1.0)).abs() < 1e-5);
    assert!((sphere[3] - 2.0).abs() < 1e-5);

    let non_uniform = Affine3A::from_scale_rotation_translation(
        Vec3::new(2.0, 5.0, 3.0),
        Quat::from_rotation_z(0.4),
        Vec3::new(1.0, 2.0, 3.0),
    );
    let sphere = world_bounding_sphere(&non_uniform, [0.0, 0.0, 0.0], 1.5);
    assert!((sphere[0] - 1.0).abs() < 1e-5);
    assert!((sphere[1] - 2.0).abs() < 1e-5);
    assert!((sphere[2] - 3.0).abs() < 1e-5);
    assert!((sphere[3] - 7.5).abs() < 1e-5);

    let negative = Affine3A::from_scale_rotation_translation(
        Vec3::new(-4.0, 2.0, -1.0),
        Quat::IDENTITY,
        Vec3::ZERO,
    );
    let sphere = world_bounding_sphere(&negative, [1.0, 0.0, 0.0], 2.0);
    assert!((sphere[0] - (-4.0)).abs() < 1e-5);
    assert!((sphere[3] - 8.0).abs() < 1e-5);
}

#[test]
fn hiz_mip_count_and_dimensions_match_expected() {
    let cases =
        [(1920, 1080, 11), (1600, 900, 11), (1024, 1024, 11), (512, 256, 10), (2, 2, 2), (1, 1, 1)];
    for (width, height, expected) in cases {
        let mips = hiz_mip_count(width, height);
        assert_eq!(mips, expected, "{width}x{height}");
        assert_eq!(hiz_mip_size(width, height, 0), (width, height));
        assert_eq!(hiz_mip_size(width, height, mips - 1), (1, 1));
    }
    assert_eq!(hiz_mip_size(1920, 1080, 1), (960, 540));
    assert_eq!(hiz_mip_size(1920, 1080, 4), (120, 67));
    assert_eq!(hiz_mip_size(1600, 900, 1), (800, 450));
    assert_eq!(hiz_mip_size(1600, 900, 2), (400, 225));
}

fn downsample_coverage(size: u32, mips: u32) -> Vec<Vec<(u32, u32)>> {
    let mut levels = vec![(0..size).map(|pixel| (pixel, pixel + 1)).collect::<Vec<_>>()];
    for _ in 1..mips {
        let source = levels.last().expect("mip 0 coverage exists");
        let source_size = source.len() as u32;
        let target_size = (source_size / 2).max(1);
        let level = (0..target_size)
            .map(|texel| {
                let folds_odd_tail =
                    source_size > 1 && source_size % 2 == 1 && texel == target_size - 1;
                let last = (2 * texel + 1 + u32::from(folds_odd_tail)).min(source_size - 1);
                (source[(2 * texel) as usize].0, source[last as usize].1)
            })
            .collect();
        levels.push(level);
    }
    levels
}

#[test]
fn hiz_texel_mapping_covers_object_pixels() {
    for (width, height) in [(1920, 1080), (1366, 767), (7, 5)] {
        let mips = hiz_mip_count(width, height);
        let columns = downsample_coverage(width, mips);
        let rows = downsample_coverage(height, mips);
        for mip in 0..mips {
            let (mip_width, mip_height) = hiz_mip_size(width, height, mip);
            assert_eq!(columns[mip as usize].len() as u32, mip_width, "{width}x{height} mip {mip}");
            assert_eq!(rows[mip as usize].len() as u32, mip_height, "{width}x{height} mip {mip}");
        }
        let covers = |min_pixel: [u32; 2], max_pixel: [u32; 2]| {
            let texels = hiz_texels(width, height, min_pixel, max_pixel);
            let mip = texels.mip as usize;
            let column_start = columns[mip][texels.min[0] as usize].0;
            let column_end = columns[mip][texels.max[0] as usize].1;
            let row_start = rows[mip][texels.min[1] as usize].0;
            let row_end = rows[mip][texels.max[1] as usize].1;
            assert!(
                texels.max[0] - texels.min[0] <= 1 && texels.max[1] - texels.min[1] <= 1,
                "{width}x{height} {min_pixel:?}..={max_pixel:?} needs more than 2x2 texels: {texels:?}"
            );
            assert!(
                column_start <= min_pixel[0]
                    && max_pixel[0] < column_end
                    && row_start <= min_pixel[1]
                    && max_pixel[1] < row_end,
                "{width}x{height} {min_pixel:?}..={max_pixel:?} not covered by {texels:?}"
            );
        };
        for start in 0..width {
            for end in start..width {
                let row = start % height;
                covers([start, row], [end, (row + (end - start) / 2).min(height - 1)]);
            }
        }
        for start in 0..height {
            for end in start..height {
                let column = start % width;
                covers([column, start], [(column + (end - start) / 2).min(width - 1), end]);
            }
        }
    }
}

#[test]
fn indirect_buffer_sizing_enforces_max_objects_cap() {
    assert_eq!(indirect_buffer_bytes(0), Some(0));
    assert_eq!(indirect_buffer_bytes(256), Some(256 * 6 * 20));
    assert_eq!(indirect_buffer_bytes(MAX_OBJECTS), Some(MAX_OBJECTS as u64 * 6 * 20));
    assert_eq!(indirect_buffer_bytes(MAX_OBJECTS + 1), None);
    assert_eq!(indirect_buffer_bytes(usize::MAX), None);
}

#[test]
fn cull_params_pair_sets_phase_and_hiz_flags() {
    let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_2 };
    let (p1, p2) = CullParams::pair(&CullFrameInput {
        camera: &camera,
        aspect: 16.0 / 9.0,
        hiz_width: 1920,
        hiz_height: 1080,
        hiz_mips: 11,
        object_count: 100,
        list_stride: 256,
        show_ground: true,
        multi_draw_count: true,
    });
    assert_eq!(p1.flags, CULL_SHOW_GROUND | CULL_MULTI_DRAW_COUNT);
    assert_eq!(
        p2.flags,
        CULL_SHOW_GROUND | CULL_MULTI_DRAW_COUNT | CULL_PHASE_2 | CULL_HIZ_ENABLED
    );
    assert_eq!(Mat4::from_cols_array_2d(&p1.view_projection), camera.view_projection(16.0 / 9.0));
}

struct OcclusionHarness {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipelines: Pipelines,
    seed_pipeline: wgpu::RenderPipeline,
    seed_group: wgpu::BindGroup,
    seed_source: wgpu::Texture,
    depth_view: wgpu::TextureView,
    hiz_build: HiZBuild,
    hiz_group: wgpu::BindGroup,
    layouts: Layouts,
}

struct ProbeSphere {
    bounds: [f32; 4],
    hole: (u32, u32),
    pixel_radius: f32,
}

impl OcclusionHarness {
    const WIDTH: u32 = 1366;
    const HEIGHT: u32 = 767;

    fn new() -> Self {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::VULKAN | wgpu::Backends::METAL;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .expect("no Vulkan or Metal GPU adapter found");
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("occlusion test"),
            required_features: wgpu::Features::TEXTURE_BINDING_ARRAY
                | wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING
                | wgpu::Features::TEXTURE_COMPRESSION_BC
                | wgpu::Features::INDIRECT_FIRST_INSTANCE,
            required_limits: wgpu::Limits {
                max_binding_array_elements_per_shader_stage: TEXTURE_SLOTS,
                ..wgpu::Limits::default()
            },
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .expect("requesting a GPU device failed");
        let layouts = Layouts::new(&device);
        let sources = Sources::load().expect("loading shader sources failed");
        let pipelines = pipelines::build(&device, &layouts, false, &sources, None)
            .expect("building pipelines failed");

        let size =
            wgpu::Extent3d { width: Self::WIDTH, height: Self::HEIGHT, depth_or_array_layers: 1 };
        let seed_source = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("occlusion test seed"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let seed_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("occlusion test seed"),
            source: wgpu::ShaderSource::Wgsl(SEED_DEPTH_WGSL.into()),
        });
        let seed_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("occlusion test seed"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &seed_shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &seed_shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[],
            }),
            multiview_mask: None,
            cache: None,
        });
        let seed_view = seed_source.create_view(&wgpu::TextureViewDescriptor::default());
        let seed_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("occlusion test seed"),
            layout: &seed_pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&seed_view),
            }],
        });
        let depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("occlusion test depth"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
        let hiz = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("occlusion test hiz"),
            size,
            mip_level_count: hiz_mip_count(Self::WIDTH, Self::HEIGHT),
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: HIZ,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            view_formats: &[],
        });
        let hiz_build = HiZBuild::new(&device, &layouts, &depth_view, &hiz);
        let hiz_view = hiz.create_view(&wgpu::TextureViewDescriptor::default());
        let hiz_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("occlusion test cull hiz"),
            layout: &layouts.cull_hiz,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&hiz_view),
            }],
        });
        Self {
            device,
            queue,
            pipelines,
            seed_pipeline,
            seed_group,
            seed_source,
            depth_view,
            hiz_build,
            hiz_group,
            layouts,
        }
    }

    fn storage(&self, label: &str, contents: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: (contents.len() as u64).max(16),
            usage: usage | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&buffer, 0, contents);
        buffer
    }

    fn visible_after_phase2(
        &self,
        depth: &[f32],
        camera: &Camera,
        spheres: &[ProbeSphere],
    ) -> Vec<bool> {
        self.queue.write_texture(
            self.seed_source.as_image_copy(),
            bytemuck::cast_slice(depth),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(Self::WIDTH * 4),
                rows_per_image: Some(Self::HEIGHT),
            },
            wgpu::Extent3d { width: Self::WIDTH, height: Self::HEIGHT, depth_or_array_layers: 1 },
        );
        let object_count = u32::try_from(spheres.len()).expect("too many probe spheres");
        let (_, phase2) = CullParams::pair(&CullFrameInput {
            camera,
            aspect: Self::WIDTH as f32 / Self::HEIGHT as f32,
            hiz_width: Self::WIDTH,
            hiz_height: Self::HEIGHT,
            hiz_mips: hiz_mip_count(Self::WIDTH, Self::HEIGHT),
            object_count,
            list_stride: object_count,
            show_ground: true,
            multi_draw_count: false,
        });
        let objects: Vec<GpuCullObject> = spheres
            .iter()
            .map(|sphere| GpuCullObject {
                world_bounds: sphere.bounds,
                instance_index: 0,
                mesh_index: 0,
                flags: FLAG_RESIDENT,
                _pad: 0,
            })
            .collect();
        let mesh = GpuMeshSpan { index_count: 3, resident: 1, ..GpuMeshSpan::default() };
        let indirect_bytes = indirect_buffer_bytes(spheres.len()).expect("too many probe spheres");
        let storage = wgpu::BufferUsages::STORAGE;
        let params = self.storage(
            "occlusion test params",
            bytemuck::bytes_of(&phase2),
            wgpu::BufferUsages::UNIFORM,
        );
        let objects =
            self.storage("occlusion test objects", bytemuck::cast_slice(&objects), storage);
        let meshes = self.storage("occlusion test meshes", bytemuck::bytes_of(&mesh), storage);
        let zeros = vec![0u8; VISIBILITY_BYTES as usize];
        let prev_visible = self.storage("occlusion test prev visible", &zeros, storage);
        let next_visible = self.storage(
            "occlusion test next visible",
            &zeros,
            storage | wgpu::BufferUsages::COPY_SRC,
        );
        let indirect =
            self.storage("occlusion test indirect", &vec![0u8; indirect_bytes as usize], storage);
        let counts =
            self.storage("occlusion test counts", &[0u8; DRAW_COUNTS_BYTES as usize], storage);
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("occlusion test readback"),
            size: VISIBILITY_BYTES,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let cull_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("occlusion test cull"),
            layout: &self.layouts.cull,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: objects.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: meshes.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: prev_visible.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: next_visible.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: indirect.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: counts.as_entire_binding() },
            ],
        });

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("occlusion test"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("occlusion test seed"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.seed_pipeline);
            pass.set_bind_group(0, &self.seed_group, &[]);
            pass.draw(0..3, 0..1);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("occlusion test hiz"),
                timestamp_writes: None,
            });
            self.hiz_build.encode(&mut pass, &self.pipelines);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("occlusion test cull"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipelines.cull_phase2);
            pass.set_bind_group(0, &cull_group, &[]);
            pass.set_bind_group(1, &self.hiz_group, &[]);
            pass.dispatch_workgroups(object_count.div_ceil(CULL_WORKGROUP_SIZE), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&next_visible, 0, &readback, 0, VISIBILITY_BYTES);
        self.queue.submit([encoder.finish()]);

        let slice = readback.slice(..);
        let (sender, receiver) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            sender.send(result).expect("map receiver dropped");
        });
        self.device
            .poll(wgpu::PollType::Wait { submission_index: None, timeout: None })
            .expect("polling GPU device failed");
        receiver.recv().expect("map callback dropped").expect("mapping readback failed");
        let mapped = slice.get_mapped_range().expect("getting mapped range failed");
        let words: &[u32] = bytemuck::cast_slice(&mapped);
        (0..spheres.len()).map(|id| words[id / 32] & (1 << (id % 32)) != 0).collect()
    }
}

#[test]
#[ignore = "needs a GPU"]
fn hiz_cull_never_culls_unoccluded_sphere() {
    const PIXEL_RADII: [f32; 7] = [1.5, 2.5, 4.5, 7.0, 12.0, 20.0, 33.0];
    const HOLE_OFFSETS: [[f32; 2]; 4] = [[0.0, 0.0], [0.7, 0.0], [0.0, 0.7], [0.5, 0.5]];
    const PHASES: u32 = 8;
    const OCCLUDER_DISTANCE: f32 = 2.0;
    const SPHERE_DISTANCE: f32 = 10.0;

    let harness = OcclusionHarness::new();
    let (width, height) = (OcclusionHarness::WIDTH, OcclusionHarness::HEIGHT);
    let aspect = width as f32 / height as f32;
    let camera =
        Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 60.0_f32.to_radians() };
    let projection = directx::perspective_infinite_reverse(camera.fov_y, aspect, Camera::NEAR);
    let (proj_00, proj_11) = (projection.x_axis.x, projection.y_axis.y);
    let occluder_depth = Camera::NEAR / OCCLUDER_DISTANCE;

    let mut tested = 0usize;
    let mut misses = Vec::new();
    for pixel_radius in PIXEL_RADII {
        let texel = (2.0 * pixel_radius + 2.0).log2().ceil().exp2();
        let spacing = 4.37 * texel;
        let margin = pixel_radius + 2.0;
        for hole_offset in HOLE_OFFSETS {
            for phase in 0..PHASES {
                let shift = texel * phase as f32 / PHASES as f32;
                let mut spheres = Vec::new();
                let mut y = margin + shift;
                while y < height as f32 - margin {
                    let mut x = margin + shift;
                    while x < width as f32 - margin {
                        let hole_x = x + hole_offset[0] * pixel_radius;
                        let hole_y = y + hole_offset[1] * pixel_radius;
                        let ndc_x = x / width as f32 * 2.0 - 1.0;
                        let ndc_y = 1.0 - y / height as f32 * 2.0;
                        let world_radius =
                            pixel_radius * 2.0 / height as f32 * SPHERE_DISTANCE / proj_11;
                        spheres.push(ProbeSphere {
                            bounds: [
                                ndc_x * SPHERE_DISTANCE / proj_00,
                                ndc_y * SPHERE_DISTANCE / proj_11,
                                -SPHERE_DISTANCE,
                                world_radius,
                            ],
                            hole: (hole_x as u32, hole_y as u32),
                            pixel_radius,
                        });
                        x += spacing;
                    }
                    y += spacing;
                }
                let mut depth = vec![occluder_depth; (width * height) as usize];
                for sphere in &spheres {
                    let (hole_x, hole_y) = sphere.hole;
                    depth[(hole_y * width + hole_x) as usize] = 0.0;
                }
                if phase == 0 && hole_offset == HOLE_OFFSETS[0] {
                    let solid = vec![occluder_depth; (width * height) as usize];
                    let culled = harness.visible_after_phase2(&solid, &camera, &spheres);
                    assert!(
                        culled.iter().all(|visible| !visible),
                        "a solid occluder left {pixel_radius} px spheres visible"
                    );
                }
                let visible = harness.visible_after_phase2(&depth, &camera, &spheres);
                tested += spheres.len();
                misses.extend(
                    spheres
                        .iter()
                        .zip(visible)
                        .filter(|(_, visible)| !visible)
                        .map(|(sphere, _)| (sphere.pixel_radius, sphere.hole)),
                );
            }
        }
    }
    assert!(tested > 1000, "only {tested} probe spheres");
    assert!(
        misses.is_empty(),
        "{} of {tested} spheres visible through a hole were culled; first: {:?}",
        misses.len(),
        &misses[..misses.len().min(8)]
    );
}
