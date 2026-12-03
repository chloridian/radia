use std::collections::HashMap;

use super::{Image, Material};
use crate::texture::TextureKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureJob {
    BaseColor { image: usize },
    Normal { image: usize },
    RoughnessMetallic { image: usize, normal: Option<usize> },
}

impl TextureJob {
    pub fn kind(self) -> TextureKind {
        match self {
            Self::BaseColor { .. } => TextureKind::BaseColor,
            Self::Normal { .. } => TextureKind::Normal,
            Self::RoughnessMetallic { .. } => TextureKind::RoughnessMetallic,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaterialTextures {
    pub base_color: Option<usize>,
    pub normal: Option<usize>,
    pub roughness_metallic: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TexturePlan {
    pub jobs: Vec<TextureJob>,
    pub materials: Vec<MaterialTextures>,
}

pub fn plan_textures(materials: &[Material], images: &[Image]) -> TexturePlan {
    let mut jobs = Vec::new();
    let mut index_by_job = HashMap::new();
    let mut planned = Vec::with_capacity(materials.len());
    for material in materials {
        let base_color = usable_image(material.base_color, images)
            .map(|image| intern(TextureJob::BaseColor { image }, &mut jobs, &mut index_by_job));
        let normal_image = usable_image(material.normal, images);
        let normal = normal_image
            .map(|image| intern(TextureJob::Normal { image }, &mut jobs, &mut index_by_job));
        let roughness_metallic = usable_image(material.metallic_roughness, images).map(|image| {
            intern(
                TextureJob::RoughnessMetallic { image, normal: normal_image },
                &mut jobs,
                &mut index_by_job,
            )
        });
        planned.push(MaterialTextures { base_color, normal, roughness_metallic });
    }
    TexturePlan { jobs, materials: planned }
}

fn usable_image(index: Option<usize>, images: &[Image]) -> Option<usize> {
    let index = index?;
    matches!(images.get(index), Some(Image::File(_))).then_some(index)
}

fn intern(
    job: TextureJob,
    jobs: &mut Vec<TextureJob>,
    index_by_job: &mut HashMap<TextureJob, usize>,
) -> usize {
    *index_by_job.entry(job).or_insert_with(|| {
        let index = jobs.len();
        jobs.push(job);
        index
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::material::{AlphaMode, ImageProblem};

    fn material(base: Option<usize>, normal: Option<usize>, mr: Option<usize>) -> Material {
        Material {
            name: None,
            base_color_factor: [1.0; 4],
            metallic_factor: 1.0,
            roughness_factor: 1.0,
            emissive_factor: [0.0; 3],
            normal_scale: 1.0,
            alpha_mode: AlphaMode::Opaque,
            double_sided: false,
            base_color: base,
            normal,
            metallic_roughness: mr,
        }
    }

    fn file(name: &str) -> Image {
        Image::File(PathBuf::from(name))
    }

    #[test]
    fn plan_textures_shares_identical_jobs() {
        let images = vec![file("base.png"), file("normal.png"), file("mr.png")];
        let materials =
            vec![material(Some(0), Some(1), Some(2)), material(Some(0), Some(1), Some(2))];
        let plan = plan_textures(&materials, &images);
        assert_eq!(
            plan.jobs,
            vec![
                TextureJob::BaseColor { image: 0 },
                TextureJob::Normal { image: 1 },
                TextureJob::RoughnessMetallic { image: 2, normal: Some(1) },
            ]
        );
        let expected =
            MaterialTextures { base_color: Some(0), normal: Some(1), roughness_metallic: Some(2) };
        assert_eq!(plan.materials, vec![expected, expected]);
    }

    #[test]
    fn plan_textures_splits_roughness_by_normal_map() {
        let images = vec![file("n0.png"), file("n1.png"), file("mr.png")];
        let materials = vec![material(None, Some(0), Some(2)), material(None, Some(1), Some(2))];
        let plan = plan_textures(&materials, &images);
        assert_eq!(
            plan.jobs,
            vec![
                TextureJob::Normal { image: 0 },
                TextureJob::RoughnessMetallic { image: 2, normal: Some(0) },
                TextureJob::Normal { image: 1 },
                TextureJob::RoughnessMetallic { image: 2, normal: Some(1) },
            ]
        );
        assert_eq!(
            plan.materials,
            vec![
                MaterialTextures { base_color: None, normal: Some(0), roughness_metallic: Some(1) },
                MaterialTextures { base_color: None, normal: Some(2), roughness_metallic: Some(3) },
            ]
        );
    }

    #[test]
    fn plan_textures_skips_unusable_images() {
        let images = vec![Image::Unusable { problem: ImageProblem::Missing }, file("mr.png")];
        let materials = vec![material(Some(0), Some(9), Some(1))];
        let plan = plan_textures(&materials, &images);
        assert_eq!(plan.jobs, vec![TextureJob::RoughnessMetallic { image: 1, normal: None }]);
        assert_eq!(
            plan.materials,
            vec![MaterialTextures { base_color: None, normal: None, roughness_metallic: Some(0) }]
        );
    }

    #[test]
    fn plan_textures_orders_jobs_by_first_use() {
        let images = vec![file("a.png"), file("b.png"), file("c.png"), file("d.png")];
        let materials = vec![
            material(Some(0), Some(1), None),
            material(Some(0), None, Some(2)),
            material(Some(3), Some(1), Some(2)),
        ];
        let plan = plan_textures(&materials, &images);
        assert_eq!(
            plan.jobs,
            vec![
                TextureJob::BaseColor { image: 0 },
                TextureJob::Normal { image: 1 },
                TextureJob::RoughnessMetallic { image: 2, normal: None },
                TextureJob::BaseColor { image: 3 },
                TextureJob::RoughnessMetallic { image: 2, normal: Some(1) },
            ]
        );
        assert_eq!(
            plan.materials,
            vec![
                MaterialTextures { base_color: Some(0), normal: Some(1), roughness_metallic: None },
                MaterialTextures { base_color: Some(0), normal: None, roughness_metallic: Some(2) },
                MaterialTextures {
                    base_color: Some(3),
                    normal: Some(1),
                    roughness_metallic: Some(4),
                },
            ]
        );
    }

    #[test]
    fn texture_job_kind_matches_variant() {
        let cases = [
            (TextureJob::BaseColor { image: 0 }, TextureKind::BaseColor),
            (TextureJob::Normal { image: 0 }, TextureKind::Normal),
            (
                TextureJob::RoughnessMetallic { image: 0, normal: None },
                TextureKind::RoughnessMetallic,
            ),
        ];
        for (job, expected) in cases {
            assert_eq!(job.kind(), expected);
        }
    }
}
