mod plan;

use std::path::PathBuf;

pub use plan::{MaterialTextures, TextureJob, TexturePlan, plan_textures};
use thiserror::Error;

use crate::paths::PathRule;

pub const MIN_ROUGHNESS: f32 = 0.045;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AlphaMode {
    Opaque,
    Mask { cutoff: f32 },
    Blend,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    pub name: Option<String>,
    pub base_color_factor: [f32; 4],
    pub metallic_factor: f32,
    pub roughness_factor: f32,
    pub emissive_factor: [f32; 3],
    pub normal_scale: f32,
    pub occlusion_strength: f32,
    pub alpha_mode: AlphaMode,
    pub double_sided: bool,
    pub base_color: Option<usize>,
    pub normal: Option<usize>,
    pub metallic_roughness: Option<usize>,
    pub occlusion: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Image {
    File(PathBuf),
    Unusable { problem: ImageProblem },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum ImageProblem {
    #[error("the image is embedded in a buffer, and only PNG files are supported")]
    Embedded,
    #[error("bad uri: {0}")]
    Uri(PathRule),
    #[error("bad percent encoding in the uri")]
    BadPercentEncoding,
    #[error("the image isn't a PNG file")]
    NotPng,
    #[error("the image file is missing or unreadable")]
    Missing,
}
