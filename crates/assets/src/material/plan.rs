use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use super::{Image, Material};
use crate::texture::TextureKind;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TextureJob {
    BaseColor { image: PathBuf },
    Normal { image: PathBuf },
    RoughnessMetallic { image: PathBuf, normal: Option<PathBuf> },
    Occlusion { image: PathBuf },
}

impl TextureJob {
    #[must_use]
    pub fn kind(&self) -> TextureKind {
        match self {
            Self::BaseColor { .. } => TextureKind::BaseColor,
            Self::Normal { .. } => TextureKind::Normal,
            Self::RoughnessMetallic { .. } => TextureKind::RoughnessMetallic,
            Self::Occlusion { .. } => TextureKind::Occlusion,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MaterialTextures {
    pub base_color: Option<usize>,
    pub normal: Option<usize>,
    pub roughness_metallic: Option<usize>,
    pub occlusion: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TexturePlan {
    pub jobs: Vec<TextureJob>,
    pub materials: Vec<MaterialTextures>,
}

#[must_use]
pub fn plan_textures(materials: &[Material], images: &[Image]) -> TexturePlan {
    let mut jobs = Vec::new();
    let mut index_by_job = HashMap::new();
    let mut planned = Vec::with_capacity(materials.len());
    for material in materials {
        let base_color = usable_image(material.base_color, images).map(|image| {
            intern(
                TextureJob::BaseColor { image: image.to_path_buf() },
                &mut jobs,
                &mut index_by_job,
            )
        });
        let normal_image = usable_image(material.normal, images);
        let normal = normal_image.map(|image| {
            intern(TextureJob::Normal { image: image.to_path_buf() }, &mut jobs, &mut index_by_job)
        });
        let roughness_metallic = usable_image(material.metallic_roughness, images).map(|image| {
            intern(
                TextureJob::RoughnessMetallic {
                    image: image.to_path_buf(),
                    normal: normal_image.map(Path::to_path_buf),
                },
                &mut jobs,
                &mut index_by_job,
            )
        });
        let occlusion = usable_image(material.occlusion, images).map(|image| {
            intern(
                TextureJob::Occlusion { image: image.to_path_buf() },
                &mut jobs,
                &mut index_by_job,
            )
        });
        planned.push(MaterialTextures { base_color, normal, roughness_metallic, occlusion });
    }
    TexturePlan { jobs, materials: planned }
}

fn usable_image(index: Option<usize>, images: &[Image]) -> Option<&Path> {
    match images.get(index?) {
        Some(Image::File(path)) => Some(path.as_path()),
        _ => None,
    }
}

fn intern(
    job: TextureJob,
    jobs: &mut Vec<TextureJob>,
    index_by_job: &mut HashMap<TextureJob, usize>,
) -> usize {
    if let Some(&index) = index_by_job.get(&job) {
        return index;
    }
    let index = jobs.len();
    jobs.push(job.clone());
    index_by_job.insert(job, index);
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::material::{AlphaMode, ImageProblem};

    fn material(
        base: Option<usize>,
        normal: Option<usize>,
        mr: Option<usize>,
        occlusion: Option<usize>,
    ) -> Material {
        Material {
            name: None,
            base_color_factor: [1.0; 4],
            metallic_factor: 1.0,
            roughness_factor: 1.0,
            emissive_factor: [0.0; 3],
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            alpha_mode: AlphaMode::Opaque,
            double_sided: false,
            base_color: base,
            normal,
            metallic_roughness: mr,
            occlusion,
        }
    }

    fn file(name: &str) -> Image {
        Image::File(PathBuf::from(name))
    }

    #[test]
    fn plan_textures_shares_identical_jobs() {
        let images = vec![file("base.png"), file("normal.png"), file("mr.png"), file("ao.png")];
        let materials = vec![
            material(Some(0), Some(1), Some(2), Some(3)),
            material(Some(0), Some(1), Some(2), Some(3)),
        ];
        let plan = plan_textures(&materials, &images);
        assert_eq!(
            plan.jobs,
            vec![
                TextureJob::BaseColor { image: PathBuf::from("base.png") },
                TextureJob::Normal { image: PathBuf::from("normal.png") },
                TextureJob::RoughnessMetallic {
                    image: PathBuf::from("mr.png"),
                    normal: Some(PathBuf::from("normal.png")),
                },
                TextureJob::Occlusion { image: PathBuf::from("ao.png") },
            ]
        );
        let expected = MaterialTextures {
            base_color: Some(0),
            normal: Some(1),
            roughness_metallic: Some(2),
            occlusion: Some(3),
        };
        assert_eq!(plan.materials, vec![expected, expected]);
    }

    #[test]
    fn plan_textures_separates_shared_orm_image_by_kind() {
        let images = vec![file("orm.png")];
        let materials = vec![material(None, None, Some(0), Some(0))];
        let plan = plan_textures(&materials, &images);
        assert_eq!(
            plan.jobs,
            vec![
                TextureJob::RoughnessMetallic { image: PathBuf::from("orm.png"), normal: None },
                TextureJob::Occlusion { image: PathBuf::from("orm.png") },
            ]
        );
        assert_eq!(
            plan.materials,
            vec![MaterialTextures {
                base_color: None,
                normal: None,
                roughness_metallic: Some(0),
                occlusion: Some(1),
            }]
        );
    }

    #[test]
    fn plan_textures_merges_images_with_one_path() {
        let images = vec![file("base.png"), file("base.png")];
        let materials =
            vec![material(Some(0), None, None, None), material(Some(1), None, None, None)];
        let plan = plan_textures(&materials, &images);
        assert_eq!(plan.jobs, vec![TextureJob::BaseColor { image: PathBuf::from("base.png") }]);
        let expected = MaterialTextures {
            base_color: Some(0),
            normal: None,
            roughness_metallic: None,
            occlusion: None,
        };
        assert_eq!(plan.materials, vec![expected, expected]);
    }

    #[test]
    fn plan_textures_splits_roughness_by_normal_map() {
        let images = vec![file("n0.png"), file("n1.png"), file("mr.png")];
        let materials =
            vec![material(None, Some(0), Some(2), None), material(None, Some(1), Some(2), None)];
        let plan = plan_textures(&materials, &images);
        assert_eq!(
            plan.jobs,
            vec![
                TextureJob::Normal { image: PathBuf::from("n0.png") },
                TextureJob::RoughnessMetallic {
                    image: PathBuf::from("mr.png"),
                    normal: Some(PathBuf::from("n0.png")),
                },
                TextureJob::Normal { image: PathBuf::from("n1.png") },
                TextureJob::RoughnessMetallic {
                    image: PathBuf::from("mr.png"),
                    normal: Some(PathBuf::from("n1.png")),
                },
            ]
        );
        assert_eq!(
            plan.materials,
            vec![
                MaterialTextures {
                    base_color: None,
                    normal: Some(0),
                    roughness_metallic: Some(1),
                    occlusion: None,
                },
                MaterialTextures {
                    base_color: None,
                    normal: Some(2),
                    roughness_metallic: Some(3),
                    occlusion: None,
                },
            ]
        );
    }

    #[test]
    fn plan_textures_skips_unusable_images() {
        let images = vec![Image::Unusable { problem: ImageProblem::Missing }, file("mr.png")];
        let materials = vec![material(Some(0), Some(9), Some(1), Some(0))];
        let plan = plan_textures(&materials, &images);
        assert_eq!(
            plan.jobs,
            vec![TextureJob::RoughnessMetallic { image: PathBuf::from("mr.png"), normal: None }]
        );
        assert_eq!(
            plan.materials,
            vec![MaterialTextures {
                base_color: None,
                normal: None,
                roughness_metallic: Some(0),
                occlusion: None,
            }]
        );
    }

    #[test]
    fn plan_textures_orders_jobs_by_first_use() {
        let images = vec![file("a.png"), file("b.png"), file("c.png"), file("d.png")];
        let materials = vec![
            material(Some(0), Some(1), None, None),
            material(Some(0), None, Some(2), None),
            material(Some(3), Some(1), Some(2), None),
        ];
        let plan = plan_textures(&materials, &images);
        assert_eq!(
            plan.jobs,
            vec![
                TextureJob::BaseColor { image: PathBuf::from("a.png") },
                TextureJob::Normal { image: PathBuf::from("b.png") },
                TextureJob::RoughnessMetallic { image: PathBuf::from("c.png"), normal: None },
                TextureJob::BaseColor { image: PathBuf::from("d.png") },
                TextureJob::RoughnessMetallic {
                    image: PathBuf::from("c.png"),
                    normal: Some(PathBuf::from("b.png")),
                },
            ]
        );
        assert_eq!(
            plan.materials,
            vec![
                MaterialTextures {
                    base_color: Some(0),
                    normal: Some(1),
                    roughness_metallic: None,
                    occlusion: None,
                },
                MaterialTextures {
                    base_color: Some(0),
                    normal: None,
                    roughness_metallic: Some(2),
                    occlusion: None,
                },
                MaterialTextures {
                    base_color: Some(3),
                    normal: Some(1),
                    roughness_metallic: Some(4),
                    occlusion: None,
                },
            ]
        );
    }

    #[test]
    fn texture_job_kind_matches_variant() {
        let cases = [
            (TextureJob::BaseColor { image: PathBuf::from("a.png") }, TextureKind::BaseColor),
            (TextureJob::Normal { image: PathBuf::from("a.png") }, TextureKind::Normal),
            (
                TextureJob::RoughnessMetallic { image: PathBuf::from("a.png"), normal: None },
                TextureKind::RoughnessMetallic,
            ),
            (TextureJob::Occlusion { image: PathBuf::from("a.png") }, TextureKind::Occlusion),
        ];
        for (job, expected) in cases {
            assert_eq!(job.kind(), expected);
        }
    }
}
