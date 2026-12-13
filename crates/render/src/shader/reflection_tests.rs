use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs,
    mem::{offset_of, size_of},
    path::PathBuf,
    process,
};

use serde_json::Value;

use super::{ALL, compile::compile_all, sources::slangc};
use crate::{
    passes::{
        bloom::{BloomParams, LensFlareParams, ToneMapParams},
        clouds::CloudUniforms,
        culling::{CullParams, DrawIndexedIndirectArgs, GpuCullObject, GpuMeshSpan},
        exposure::{ExposureParams, ExposureState},
        gtao::GtaoUniforms,
        ibl::{CaptureSkyParams, IRRADIANCE_SH_BYTES, PrefilterParams},
        shadows::{
            ContactShadowParams, ShadowCascadeUniform, ShadowCullParams, ShadowDenoiseParams,
            ShadowMaskParams, ShadowUniforms,
        },
        sky::AtmosphereUniforms,
        taa::{ScalarTaaParams, TaaParams},
    },
    renderer::FrameUniforms,
    scene::{GpuInstance, GpuMaterial},
};

const VEC4_BYTES: usize = 16;

struct Layout {
    size: usize,
    fields: Vec<(String, usize)>,
}

struct Reflected {
    program: &'static str,
    name: String,
    size: usize,
    fields: Vec<(String, usize)>,
}

fn camel_case(snake: &str) -> String {
    let mut camel = String::new();
    let mut upper = false;
    for ch in snake.chars() {
        if ch == '_' {
            upper = true;
        } else if upper {
            camel.extend(ch.to_uppercase());
            upper = false;
        } else {
            camel.push(ch);
        }
    }
    camel
}

fn vec4_rows(rust_name: &str, count: usize, offset: usize) -> Vec<(String, usize)> {
    let stem = camel_case(rust_name);
    let stem = stem.strip_suffix('s').unwrap_or(&stem);
    (0..count).map(|row| (format!("{stem}{row}"), offset + row * VEC4_BYTES)).collect()
}

macro_rules! layout {
    ($type:ty { $($field:ident $(=> $count:literal)?),* $(,)? }) => {{
        let mut fields = Vec::new();
        $(fields.extend(field!($type, $field $(, $count)?));)*
        Layout { size: size_of::<$type>(), fields }
    }};
}

macro_rules! field {
    ($type:ty, $field:ident) => {
        vec![(camel_case(stringify!($field)), offset_of!($type, $field))]
    };
    ($type:ty, $field:ident, $count:literal) => {
        vec4_rows(stringify!($field), $count, offset_of!($type, $field))
    };
}

fn rust_layouts() -> BTreeMap<&'static str, Layout> {
    BTreeMap::from([
        (
            "DrawIndexedIndirectArgs",
            layout!(DrawIndexedIndirectArgs {
                index_count,
                instance_count,
                first_index,
                base_vertex,
                first_instance
            }),
        ),
        (
            "MeshSpan",
            layout!(GpuMeshSpan {
                first_index,
                index_count,
                first_vertex,
                resident,
                bounds_center,
                bounds_radius
            }),
        ),
        (
            "CullObject",
            layout!(GpuCullObject { world_bounds, instance_index, mesh_index, flags, reserved }),
        ),
        (
            "CullParams",
            layout!(CullParams {
                planes,
                view_projection,
                view,
                proj_00,
                proj_11,
                near,
                hiz_width,
                hiz_height,
                hiz_mips,
                object_count,
                list_stride,
                flags
            }),
        ),
        (
            "GtaoUniforms",
            layout!(GtaoUniforms {
                viewport_size,
                viewport_pixel_size,
                depth_unpack_consts,
                camera_tan_half_fov,
                ndc_to_view_mul,
                ndc_to_view_add,
                ndc_to_view_mul_x_pixel_size,
                radius,
                falloff_range,
                max_mip,
                power,
                denoise_blur_beta,
                sample_distribution_power,
                thin_occluder_compensation,
                depth_mip_offset,
                noise_index,
                slice_count,
                steps_per_slice,
                view_rows => 3
            }),
        ),
        ("CaptureSkyParams", layout!(CaptureSkyParams { face_offset, face_count })),
        ("PrefilterParams", layout!(PrefilterParams { roughness, mip_size })),
        (
            "ShadowMaskParams",
            layout!(ShadowMaskParams {
                inv_view_projection,
                camera_position,
                width,
                height,
                blocker_samples,
                pcf_samples,
                max_penumbra,
                min_filter_texels,
                cone_tan,
                blocker_distance_scale,
                max_compare_offset,
                max_compare_offset_fraction,
                normal_bias_texels,
                normal_slope_bias_texels,
                depth_bias_texels,
                fade_fraction
            }),
        ),
        ("ShadowDenoiseParams", layout!(ShadowDenoiseParams { width, height, near })),
        (
            "ShadowUniforms",
            layout!(ShadowUniforms {
                view_projections,
                cascade_splits,
                texel_sizes,
                depth_ranges,
                camera_forward,
                enabled,
                resolution,
                sun_angular_radius,
                blend_fraction,
                contact_enabled,
                temporal_frame,
                max_cascades
            }),
        ),
        (
            "ContactShadowParams",
            layout!(ContactShadowParams {
                light_coordinate,
                inv_depth_texture_size,
                wave_offset,
                surface_thickness,
                bilinear_threshold,
                shadow_contrast,
                near_depth_value,
                far_depth_value,
                width,
                height,
                sample_count,
                opacity,
                near_plane,
                pixel_size_at_unit_depth,
                length
            }),
        ),
        ("ShadowCascade", layout!(ShadowCascadeUniform { view_projection })),
        (
            "ShadowCullParams",
            layout!(ShadowCullParams {
                planes,
                texel_sizes,
                object_count,
                list_stride,
                flags,
                cascade_modes
            }),
        ),
        ("BloomParams", layout!(BloomParams { texel_size, threshold, knee, radius, first_pass })),
        (
            "ExposureParams",
            layout!(ExposureParams {
                width,
                height,
                metering_mode,
                reset,
                pre_exposure,
                pre_ev100,
                compensation,
                min_ev,
                max_ev,
                low_percent,
                high_percent,
                speed_up,
                speed_down,
                delta_seconds
            }),
        ),
        (
            "ExposureState",
            layout!(ExposureState { exposure_scale, current_ev100, target_ev100, initialized }),
        ),
        (
            "LensFlareParams",
            layout!(LensFlareParams {
                sun_color,
                sun_visibility,
                sun_screen_uv,
                aspect,
                intensity,
                depth_size
            }),
        ),
        (
            "ToneMapParams",
            layout!(ToneMapParams { bloom_intensity, lens_flare_intensity, taa_sharpness }),
        ),
        (
            "AtmosphereUniforms",
            layout!(AtmosphereUniforms {
                inv_view_projection,
                camera_position,
                camera_altitude_km,
                sun_direction,
                sun_angular_radius,
                solar_irradiance,
                aerial_max_distance_km,
                sky_view_basis_x,
                sky_mode,
                sky_view_basis_z,
                hdri_intensity,
                hdri_rotation_radians,
                aureole_intensity,
                aureole_g,
                celestial_body_count,
                celestial_bodies
            }),
        ),
        (
            "CloudUniforms",
            layout!(CloudUniforms {
                inv_view_projection,
                prev_view_projection,
                shadow_view_projection,
                camera_position,
                camera_altitude_km,
                sun_direction,
                coverage,
                solar_irradiance,
                density,
                wind_offset,
                shadow_strength,
                trace_size,
                history_size,
                full_size,
                frame_index,
                reset_history,
                enabled,
                shadow_extent_km
            }),
        ),
        (
            "TaaParams",
            layout!(TaaParams {
                inv_unjittered_view_projection,
                prev_unjittered_view_projection,
                width,
                height,
                reset
            }),
        ),
        (
            "ScalarTaaParams",
            layout!(ScalarTaaParams {
                width,
                height,
                reset,
                write_depth,
                blend_alpha,
                near,
                disocclusion_threshold,
                variance_gamma,
                history_clamp
            }),
        ),
        (
            "Frame",
            layout!(FrameUniforms {
                view_projection,
                unjittered_view_projection,
                prev_unjittered_view_projection,
                camera_position,
                exposure,
                to_light,
                view_mode,
                light,
                tone_mapper,
                jitter_offset
            }),
        ),
        ("Instance", layout!(GpuInstance { rows => 3, prev_rows => 3, material, mesh, reserved })),
        (
            "Material",
            layout!(GpuMaterial {
                base_color,
                metallic,
                roughness,
                normal_scale,
                base_color_texture,
                normal_texture,
                roughness_metallic_texture,
                occlusion_texture,
                occlusion_strength
            }),
        ),
        (
            "IblIrradiance",
            Layout {
                size: IRRADIANCE_SH_BYTES as usize,
                fields: vec![("coefficients".to_owned(), 0)],
            },
        ),
    ])
}

fn uniform_size(value: &Value) -> Option<usize> {
    value["sizes"].as_array()?.iter().find(|size| size["kind"] == "uniform")?["value"]
        .as_u64()
        .and_then(|bytes| usize::try_from(bytes).ok())
}

fn reflect_struct(program: &'static str, value: &Value) -> Reflected {
    let fields = value["fields"]
        .as_array()
        .unwrap_or_else(|| panic!("{program}: a reflected struct has no fields"))
        .iter()
        .map(|field| {
            let name = field["name"].as_str().expect("a field has no name").to_owned();
            let offset = field["binding"]["offset"]
                .as_u64()
                .and_then(|offset| usize::try_from(offset).ok())
                .unwrap_or_else(|| panic!("{program}: field {name} has no uniform offset"));
            (name, offset)
        })
        .collect();
    Reflected {
        program,
        name: value["name"].as_str().expect("a struct has no name").to_owned(),
        size: uniform_size(value)
            .unwrap_or_else(|| panic!("{program}: a reflected struct has no uniform size")),
        fields,
    }
}

fn buffer_structs(program: &'static str, reflection: &Value) -> Vec<Reflected> {
    let mut structs = Vec::new();
    for parameter in reflection["parameters"].as_array().expect("no reflected parameters") {
        let kind = &parameter["type"];
        let element = match kind["kind"].as_str() {
            Some("constantBuffer") => &kind["elementType"],
            Some("resource") if kind["baseShape"] == "structuredBuffer" => &kind["resultType"],
            _ => continue,
        };
        if element["kind"] == "struct" {
            structs.push(reflect_struct(program, element));
        }
    }
    structs
}

fn reflect_all() -> Vec<Reflected> {
    let directory = env::temp_dir().join(format!("reflection-{}", process::id()));
    fs::create_dir_all(&directory).expect("creating the reflection directory failed");
    let files: Vec<PathBuf> = ALL
        .iter()
        .map(|program| directory.join(format!("{}.json", program.name.replace('/', "-"))))
        .collect();
    let programs: Vec<&str> = ALL.iter().map(|program| program.file).collect();
    let results = compile_all(&slangc(), &programs, |program| {
        let index = programs.iter().position(|&candidate| candidate == program);
        let file = index.and_then(|index| files.get(index)).expect("an unknown program");
        vec![OsString::from("-reflection-json"), file.clone().into_os_string()]
    });
    let mut reflected = Vec::new();
    for ((program, result), file) in ALL.iter().zip(results).zip(&files) {
        result.unwrap_or_else(|error| panic!("{} didn't compile: {error}", program.name));
        let text = fs::read_to_string(file).expect("reading the reflection failed");
        let reflection: Value = serde_json::from_str(&text).expect("the reflection isn't JSON");
        reflected.extend(buffer_structs(program.name, &reflection));
    }
    fs::remove_dir_all(&directory).expect("removing the reflection directory failed");
    reflected
}

#[test]
fn slang_buffer_structs_match_rust_layouts() {
    let layouts = rust_layouts();
    let reflected = reflect_all();
    assert!(!reflected.is_empty(), "no buffer structs were reflected");
    let mut problems = Vec::new();
    for buffer in &reflected {
        let Some(expected) = layouts.get(buffer.name.as_str()) else {
            problems.push(format!(
                "{}: {} has no Rust layout in the table",
                buffer.program, buffer.name
            ));
            continue;
        };
        if buffer.size != expected.size {
            problems.push(format!(
                "{}: {} is {} bytes in Slang and {} in Rust",
                buffer.program, buffer.name, buffer.size, expected.size
            ));
        }
        for (name, offset) in &buffer.fields {
            match expected.fields.iter().find(|(rust_name, _)| rust_name == name) {
                Some((_, rust_offset)) if rust_offset == offset => {}
                Some((_, rust_offset)) => problems.push(format!(
                    "{}: {}.{name} is at {offset} in Slang and {rust_offset} in Rust",
                    buffer.program, buffer.name
                )),
                None => problems
                    .push(format!("{}: {}.{name} has no Rust field", buffer.program, buffer.name)),
            }
        }
    }
    assert!(problems.is_empty(), "layout mismatches:\n{}", problems.join("\n"));
}
