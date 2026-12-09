use std::{ffi::OsStr, path::Path};

use super::{
    GltfError, MaterialProblem,
    document::{Document, ImageEntry, MaterialEntry},
};
use crate::{
    material::{AlphaMode, Image, ImageProblem, MIN_ROUGHNESS, Material},
    paths::{self, ResolveError},
};

const FACTOR_TOLERANCE: f32 = 1e-3;

pub(super) fn read_images(folder: &Path, images: &[ImageEntry]) -> Vec<Image> {
    images.iter().map(|entry| read_image(folder, entry)).collect()
}

pub(super) fn read_materials(path: &Path, document: &Document) -> Result<Vec<Material>, GltfError> {
    document
        .materials
        .iter()
        .enumerate()
        .map(|(index, entry)| read_material(path, document, index, entry))
        .collect()
}

fn read_image(folder: &Path, entry: &ImageEntry) -> Image {
    let (None, Some(uri)) = (entry.buffer_view, &entry.uri) else {
        return Image::Unusable { problem: ImageProblem::Embedded };
    };
    let Some(decoded) = super::percent_decode(uri) else {
        return Image::Unusable { problem: ImageProblem::BadPercentEncoding };
    };
    let resolved = match paths::resolve_inside(folder, &decoded) {
        Ok(resolved) => resolved,
        Err(ResolveError::Rule(rule)) => {
            return Image::Unusable { problem: ImageProblem::Uri(rule) };
        }
        Err(ResolveError::Io(_)) => {
            return Image::Unusable { problem: ImageProblem::Missing };
        }
    };
    let bad_mime = entry.mime_type.as_deref().is_some_and(|mime| mime != "image/png");
    let is_png = resolved
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"));
    if bad_mime || !is_png {
        return Image::Unusable { problem: ImageProblem::NotPng };
    }
    Image::File(resolved)
}

fn read_material(
    path: &Path,
    document: &Document,
    index: usize,
    entry: &MaterialEntry,
) -> Result<Material, GltfError> {
    let problem = |problem| GltfError::Material { path: path.to_owned(), index, problem };
    let pbr = entry.pbr_metallic_roughness.as_ref();
    let base_color_factor = pbr.and_then(|pbr| pbr.base_color_factor).unwrap_or([1.0; 4]);
    let metallic_factor = pbr.and_then(|pbr| pbr.metallic_factor).unwrap_or(1.0);
    let roughness_factor = pbr.and_then(|pbr| pbr.roughness_factor).unwrap_or(1.0);
    let emissive_factor = entry.emissive_factor;
    let normal_scale = entry.normal_texture.as_ref().and_then(|info| info.scale).unwrap_or(1.0);
    let occlusion_strength =
        entry.occlusion_texture.as_ref().and_then(|info| info.strength).unwrap_or(1.0);
    let alpha_cutoff = entry.alpha_cutoff.unwrap_or(0.5);
    let valid_factors = base_color_factor.into_iter().all(in_unit_range)
        && in_unit_range(metallic_factor)
        && in_unit_range(roughness_factor)
        && emissive_factor.into_iter().all(in_unit_range)
        && normal_scale.is_finite()
        && in_unit_range(occlusion_strength)
        && alpha_cutoff.is_finite()
        && alpha_cutoff >= 0.0;
    if !valid_factors {
        return Err(problem(MaterialProblem::Factor));
    }
    let alpha_mode = match entry.alpha_mode.as_deref() {
        None | Some("OPAQUE") => AlphaMode::Opaque,
        Some("MASK") => AlphaMode::Mask { cutoff: alpha_cutoff },
        Some("BLEND") => AlphaMode::Blend,
        Some(_) => return Err(problem(MaterialProblem::AlphaMode)),
    };
    let base_color = pbr
        .and_then(|pbr| pbr.base_color_texture.as_ref())
        .map(|info| resolve_texture(document, info.index, info.tex_coord).map_err(problem))
        .transpose()?;
    let normal = entry
        .normal_texture
        .as_ref()
        .map(|info| resolve_texture(document, info.index, info.tex_coord).map_err(problem))
        .transpose()?;
    let metallic_roughness = pbr
        .and_then(|pbr| pbr.metallic_roughness_texture.as_ref())
        .map(|info| resolve_texture(document, info.index, info.tex_coord).map_err(problem))
        .transpose()?;
    let occlusion = entry
        .occlusion_texture
        .as_ref()
        .map(|info| resolve_texture(document, info.index, info.tex_coord).map_err(problem))
        .transpose()?;
    Ok(Material {
        name: entry.name.clone(),
        base_color_factor: base_color_factor.map(clamp_unit),
        metallic_factor: clamp_unit(metallic_factor),
        roughness_factor: clamp_unit(roughness_factor).max(MIN_ROUGHNESS),
        emissive_factor: emissive_factor.map(clamp_unit),
        normal_scale,
        occlusion_strength: clamp_unit(occlusion_strength),
        alpha_mode,
        double_sided: entry.double_sided,
        base_color,
        normal,
        metallic_roughness,
        occlusion,
    })
}

fn resolve_texture(
    document: &Document,
    index: usize,
    tex_coord: u32,
) -> Result<usize, MaterialProblem> {
    if tex_coord != 0 {
        return Err(MaterialProblem::TexCoord);
    }
    let source = document
        .textures
        .get(index)
        .and_then(|texture| texture.source)
        .filter(|&source| source < document.images.len())
        .ok_or(MaterialProblem::BadTexture)?;
    Ok(source)
}

fn in_unit_range(value: f32) -> bool {
    (-FACTOR_TOLERANCE..=1.0 + FACTOR_TOLERANCE).contains(&value)
}

fn clamp_unit(value: f32) -> f32 {
    value.clamp(0.0, 1.0)
}
