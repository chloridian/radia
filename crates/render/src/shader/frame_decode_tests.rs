use std::{env, fs, process, sync::mpsc};

use futures_executor::block_on;

use super::{compile::compile_all, sources::slangc};

const NORMAL_TOLERANCE: f32 = 1e-5;
const TANGENT_TOLERANCE: f32 = 1e-3;
const KERNEL: &str = "
import common;

[[vk::binding(0, 1)]] StructuredBuffer<uint> inputs;
[[vk::binding(1, 1)]] RWStructuredBuffer<float4> outputs;

[shader(\"compute\")]
[numthreads(1, 1, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    let decoded = TangentFrame.decode(inputs[id.x]);
    outputs[id.x * 2] = float4(decoded.normal, decoded.handedness);
    outputs[id.x * 2 + 1] = float4(decoded.tangent, 0.0);
}
";

struct Golden {
    bits: u32,
    normal: [f32; 3],
    tangent: [f32; 3],
    handedness: f32,
}

const GOLDENS: [Golden; 8] = [
    Golden {
        bits: 0x001ffffe,
        normal: [1.0, 0.0, 0.0],
        tangent: [0.0, 0.0, -1.0],
        handedness: 1.0,
    },
    Golden {
        bits: 0x801ff800,
        normal: [-1.0, 0.0, 0.0],
        tangent: [0.0, 0.0, 1.0],
        handedness: -1.0,
    },
    Golden { bits: 0x003ff3ff, normal: [0.0, 1.0, 0.0], tangent: [1.0, 0.0, 0.0], handedness: 1.0 },
    Golden {
        bits: 0x800003ff,
        normal: [0.0, -1.0, 0.0],
        tangent: [1.0, 0.0, 0.0],
        handedness: -1.0,
    },
    Golden { bits: 0x001ffbff, normal: [0.0, 0.0, 1.0], tangent: [1.0, 0.0, 0.0], handedness: 1.0 },
    Golden {
        bits: 0xa01ffbff,
        normal: [0.0, 0.0, 1.0],
        tangent: [0.0, 1.0, 0.0],
        handedness: -1.0,
    },
    Golden {
        bits: 0x72eb251c,
        normal: [0.479120, 0.600161, 0.640508],
        tangent: [0.790610, -0.612059, -0.017897],
        handedness: 1.0,
    },
    Golden {
        bits: 0x8d770e99,
        normal: [0.479120, 0.600161, -0.640508],
        tangent: [0.790610, -0.612059, 0.017897],
        handedness: -1.0,
    },
];

fn compile_kernel() -> String {
    let path = env::temp_dir().join(format!("radia-frame-decode-{}.slang", process::id()));
    fs::write(&path, KERNEL).expect("writing the kernel failed");
    let program = path.to_str().expect("the temp path isn't UTF-8");
    let mut results = compile_all(&slangc(), &[program], |_| Vec::new());
    fs::remove_file(&path).expect("removing the kernel failed");
    results.remove(0).expect("compiling the kernel failed").wgsl
}

#[test]
#[ignore = "needs a GPU"]
fn tangent_frame_decode_matches_reference() {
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
        label: Some("frame decode test"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .expect("requesting a GPU device failed");

    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("frame decode test"),
        source: wgpu::ShaderSource::Wgsl(compile_kernel().into()),
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("frame decode test"),
        layout: None,
        module: &module,
        entry_point: Some("computeMain"),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    });

    let inputs: Vec<u32> = GOLDENS.iter().map(|golden| golden.bits).collect();
    let input_bytes = bytemuck::cast_slice(&inputs);
    let input_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("frame inputs"),
        size: input_bytes.len() as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&input_buffer, 0, input_bytes);

    let output_size = (GOLDENS.len() * 2 * size_of::<[f32; 4]>()) as u64;
    let output_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("frame outputs"),
        size: output_size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("frame readback"),
        size: output_size,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("frame decode"),
        layout: &pipeline.get_bind_group_layout(1),
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: input_buffer.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: output_buffer.as_entire_binding() },
        ],
    });

    let mut encoder = device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame decode") });
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("frame decode"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(1, &bind_group, &[]);
        pass.dispatch_workgroups(GOLDENS.len() as u32, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&output_buffer, 0, &readback, 0, output_size);
    queue.submit([encoder.finish()]);

    let slice = readback.slice(..);
    let (sender, receiver) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        sender.send(result).expect("map receiver dropped");
    });
    device
        .poll(wgpu::PollType::Wait { submission_index: None, timeout: None })
        .expect("polling GPU device failed");
    receiver.recv().expect("map callback dropped").expect("mapping readback buffer failed");

    let view = slice.get_mapped_range().expect("getting mapped range failed");
    let decoded: &[[f32; 4]] = bytemuck::cast_slice(&view);
    for (index, golden) in GOLDENS.iter().enumerate() {
        let normal_handedness = decoded[index * 2];
        let tangent_pad = decoded[index * 2 + 1];
        let actual_normal = [normal_handedness[0], normal_handedness[1], normal_handedness[2]];
        let actual_handedness = normal_handedness[3];
        let actual_tangent = [tangent_pad[0], tangent_pad[1], tangent_pad[2]];
        for axis in 0..3 {
            assert!(
                (actual_normal[axis] - golden.normal[axis]).abs() <= NORMAL_TOLERANCE,
                "bits {:#010x} normal[{axis}]: expected {:?}, got {:?}",
                golden.bits,
                golden.normal,
                actual_normal,
            );
            assert!(
                (actual_tangent[axis] - golden.tangent[axis]).abs() <= TANGENT_TOLERANCE,
                "bits {:#010x} tangent[{axis}]: expected {:?}, got {:?}",
                golden.bits,
                golden.tangent,
                actual_tangent,
            );
        }
        assert_eq!(
            actual_handedness, golden.handedness,
            "bits {:#010x} handedness: expected {}, got {}",
            golden.bits, golden.handedness, actual_handedness,
        );
    }
}
