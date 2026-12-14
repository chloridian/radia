use thiserror::Error;

const BINDING_ARRAY_ENABLE: &str = "enable wgpu_binding_array;\n";
const BINDING_ARRAY: &str = "binding_array<";
const BINDING_PREFIX: &str = "binding_";
const PLAIN_RESOURCE_ARRAY: &str = "array<texture_";
const VERTEX_ENTRY: &str = "@vertex";
const POSITION_FIELD: &str = "@builtin(position) ";
const INVARIANT: &str = "@invariant ";
const R8_FALLBACK_WARNING: &str = "Image format 'r8' is not explicitly supported by the WGSL backend, using supported format 'rgba32float' instead.";
const RG8_FALLBACK_WARNING: &str = "Image format 'rg8' is not explicitly supported by the WGSL backend, using supported format 'rgba32float' instead.";
const R16F_FALLBACK_WARNING: &str = "Image format 'r16f' is not explicitly supported by the WGSL backend, using supported format 'rgba32float' instead.";
const RGBA32FLOAT_STORAGE: &str = "texture_storage_2d<rgba32float, write>";
const R8UNORM_STORAGE: &str = "texture_storage_2d<r8unorm, write>";
const RG8UNORM_STORAGE: &str = "texture_storage_2d<rg8unorm, write>";
const R16FLOAT_STORAGE: &str = "texture_storage_2d<r16float, write>";
const FALLBACK_STORAGE_FORMATS: [(&str, &str); 3] = [
    (R8_FALLBACK_WARNING, R8UNORM_STORAGE),
    (RG8_FALLBACK_WARNING, RG8UNORM_STORAGE),
    (R16F_FALLBACK_WARNING, R16FLOAT_STORAGE),
];

#[derive(Debug, PartialEq, Eq, Error)]
pub(crate) enum WgslFixError {
    #[error(
        "{program}: Slang emitted a resource array as `array<texture_...>` instead of `binding_array<...>`"
    )]
    PlainResourceArray { program: String },
    #[error("{program}: a vertex entry point has no `@builtin(position)` output field")]
    PositionMissing { program: String },
}

pub(crate) fn apply(program: &str, wgsl: &str, warnings: &str) -> Result<String, WgslFixError> {
    let wgsl = enable_binding_arrays(program, wgsl)?;
    let wgsl = mark_position_invariant(program, &wgsl)?;
    Ok(restore_fallback_storage(&wgsl, warnings))
}

fn enable_binding_arrays(program: &str, wgsl: &str) -> Result<String, WgslFixError> {
    let plain = wgsl
        .match_indices(PLAIN_RESOURCE_ARRAY)
        .any(|(start, _)| !wgsl[..start].ends_with(BINDING_PREFIX));
    if plain {
        return Err(WgslFixError::PlainResourceArray { program: program.to_owned() });
    }
    if wgsl.contains(BINDING_ARRAY) {
        Ok(format!("{BINDING_ARRAY_ENABLE}{wgsl}"))
    } else {
        Ok(wgsl.to_owned())
    }
}

fn mark_position_invariant(program: &str, wgsl: &str) -> Result<String, WgslFixError> {
    let mut marked = String::with_capacity(wgsl.len());
    let mut fields = 0usize;
    for line in wgsl.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with(POSITION_FIELD) {
            let (indent, field) = line.split_at(line.len() - trimmed.len());
            marked.push_str(indent);
            marked.push_str(INVARIANT);
            marked.push_str(field);
            fields += 1;
        } else {
            marked.push_str(line);
        }
    }
    if fields == 0 && wgsl.contains(VERTEX_ENTRY) {
        return Err(WgslFixError::PositionMissing { program: program.to_owned() });
    }
    Ok(marked)
}

fn restore_fallback_storage(wgsl: &str, warnings: &str) -> String {
    let mut fallbacks = Vec::new();
    for line in warnings.lines() {
        for &(warning, storage) in &FALLBACK_STORAGE_FORMATS {
            if line.contains(warning) {
                fallbacks.push(storage);
                break;
            }
        }
    }
    if fallbacks.is_empty() {
        return wgsl.to_owned();
    }
    let occurrences = wgsl.matches(RGBA32FLOAT_STORAGE).count();
    if fallbacks.len() == occurrences {
        let mut restored = String::with_capacity(wgsl.len());
        let mut cursor = 0usize;
        for storage in fallbacks {
            if let Some(offset) = wgsl[cursor..].find(RGBA32FLOAT_STORAGE) {
                let start = cursor + offset;
                restored.push_str(&wgsl[cursor..start]);
                restored.push_str(storage);
                cursor = start + RGBA32FLOAT_STORAGE.len();
            }
        }
        restored.push_str(&wgsl[cursor..]);
        return restored;
    }
    let first = fallbacks[0];
    if fallbacks.iter().all(|&storage| storage == first) {
        return wgsl.replace(RGBA32FLOAT_STORAGE, first);
    }
    wgsl.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_array_gets_the_enable_directive() {
        let wgsl = "@group(2) var textures_0 : binding_array<texture_2d<f32>, i32(4096)>;\n";
        let fixed = apply("opaque", wgsl, "").expect("fix failed");
        assert_eq!(fixed, format!("enable wgpu_binding_array;\n{wgsl}"));
    }

    #[test]
    fn several_binding_arrays_share_one_enable_directive() {
        let wgsl =
            "var a : binding_array<texture_2d<f32>, 4>;\nvar b : binding_array<sampler, 4>;\n";
        let fixed = apply("opaque", wgsl, "").expect("fix failed");
        assert_eq!(fixed.matches("enable wgpu_binding_array;").count(), 1);
        assert!(fixed.starts_with("enable wgpu_binding_array;\n"));
    }

    #[test]
    fn program_without_binding_arrays_is_left_alone() {
        let wgsl = "var a : array<f32, 4>;\n";
        assert_eq!(apply("taa", wgsl, "").as_deref(), Ok(wgsl));
    }

    #[test]
    fn plain_resource_array_is_rejected() {
        let wgsl = "var a : array<texture_2d<f32>, 4>;\n";
        assert_eq!(
            apply("opaque", wgsl, ""),
            Err(WgslFixError::PlainResourceArray { program: "opaque".to_owned() })
        );
    }

    #[test]
    fn vertex_position_is_marked_invariant() {
        let wgsl = "struct Out\n{\n    @builtin(position) clip_0 : vec4<f32>,\n    @location(0) n : vec3<f32>,\n};\n@vertex\nfn vertexMain() -> Out\n";
        let fixed = apply("opaque", wgsl, "").expect("fix failed");
        assert!(
            fixed.contains("    @invariant @builtin(position) clip_0 : vec4<f32>,\n"),
            "{fixed}"
        );
        assert!(fixed.contains("@location(0) n"), "{fixed}");
    }

    #[test]
    fn every_vertex_output_position_is_marked_invariant() {
        let wgsl = "struct A\n{\n    @builtin(position) a : vec4<f32>,\n};\nstruct B\n{\n    @builtin(position) b : vec4<f32>,\n};\n@vertex\nfn f() -> A\n";
        let fixed = apply("opaque", wgsl, "").expect("fix failed");
        assert_eq!(fixed.matches("@invariant @builtin(position)").count(), 2);
    }

    #[test]
    fn vertex_entry_without_position_output_is_rejected() {
        let wgsl = "@vertex\nfn vertexMain() -> vec4<f32>\n";
        assert_eq!(
            apply("opaque", wgsl, ""),
            Err(WgslFixError::PositionMissing { program: "opaque".to_owned() })
        );
    }

    #[test]
    fn r8_fallback_storage_texture_is_restored_to_r8unorm() {
        let wgsl =
            "@binding(2) @group(0) var shadowMask_0 : texture_storage_2d<rgba32float, write>;\n";
        let fixed = apply("contact", wgsl, R8_FALLBACK_WARNING).expect("fix failed");
        assert_eq!(
            fixed,
            "@binding(2) @group(0) var shadowMask_0 : texture_storage_2d<r8unorm, write>;\n"
        );
        assert_eq!(apply("contact", wgsl, "").as_deref(), Ok(wgsl));
    }

    #[test]
    fn rg8_and_r16f_fallback_storage_textures_are_restored_in_order() {
        let wgsl = concat!(
            "@binding(7) @group(0) var destinationValue_0 : texture_storage_2d<rgba32float, write>;\n",
            "@binding(8) @group(0) var destinationDepth_0 : texture_storage_2d<rgba32float, write>;\n",
        );
        let warnings = format!("{RG8_FALLBACK_WARNING}\n{R16F_FALLBACK_WARNING}\n");
        let fixed = apply("taa", wgsl, &warnings).expect("fix failed");
        assert_eq!(
            fixed,
            concat!(
                "@binding(7) @group(0) var destinationValue_0 : texture_storage_2d<rg8unorm, write>;\n",
                "@binding(8) @group(0) var destinationDepth_0 : texture_storage_2d<r16float, write>;\n",
            )
        );
    }

    #[test]
    fn fragment_position_parameter_is_not_marked() {
        let wgsl = "@fragment\nfn fragmentMain(@builtin(position) p : vec4<f32>) -> vec4<f32>\n";
        assert_eq!(apply("copy", wgsl, "").as_deref(), Ok(wgsl));
    }
}
