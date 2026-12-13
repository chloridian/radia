use std::{fs, path::Path};

use super::{
    ImportError, ImportNote, Importer, JSON_PEAK_FACTOR, MODEL_PEAK_DENOMINATOR,
    MODEL_PEAK_NUMERATOR, budget_error,
};
use crate::{
    budget::Reservation,
    cache::{ProductKey, ProductKind},
    cancel::CancelToken,
    gltf::{GltfFile, MAX_JSON_BYTES},
    material::{Image, Material, MaterialTextures, TextureJob, plan_textures},
    model::{CompiledModel, MODEL_IMPORTER_VERSION, compile_model},
    registry::Asset,
};

#[derive(Debug)]
pub struct ModelImport {
    pub key: Option<ProductKey>,
    pub from_cache: bool,
    pub model: CompiledModel,
    pub materials: Vec<Material>,
    pub textures: Vec<TextureJob>,
    pub material_textures: Vec<MaterialTextures>,
    pub notes: Vec<ImportNote>,
    pub reservation: Reservation,
}

impl Importer {
    pub fn import_model(
        &self,
        asset: &Asset,
        root: &Path,
        cancel: &CancelToken,
    ) -> Result<ModelImport, ImportError> {
        let path = asset.path.as_path();
        if cancel.is_canceled() {
            return Err(ImportError::Canceled);
        }
        let json_bytes = fs::metadata(path)
            .map_err(|source| ImportError::Io { path: path.to_owned(), source })?
            .len()
            .min(MAX_JSON_BYTES);
        let json_peak = json_bytes.saturating_mul(JSON_PEAK_FACTOR);
        let open_reservation = self.budget.reserve(json_peak, cancel).map_err(budget_error)?;
        let file = GltfFile::open(path, root)?;
        drop(open_reservation);

        let materials = file.materials().to_vec();
        let images = file.images().to_vec();
        let notes: Vec<ImportNote> = images
            .iter()
            .enumerate()
            .filter_map(|(index, image)| match image {
                Image::File(_) => None,
                Image::Unusable { problem } => {
                    Some(ImportNote::UnusableImage { index, problem: *problem })
                }
            })
            .collect();
        let plan = plan_textures(&materials, &images);

        let mut sources = Vec::with_capacity(1 + file.buffer_paths().len());
        sources.push(file.path());
        for buffer_path in file.buffer_paths() {
            sources.push(buffer_path.as_path());
        }
        let key = self.product_key(&sources, MODEL_IMPORTER_VERSION, &asset.import.key_bytes());

        if cancel.is_canceled() {
            return Err(ImportError::Canceled);
        }
        let buffer_peak =
            file.buffer_bytes().saturating_mul(MODEL_PEAK_NUMERATOR) / MODEL_PEAK_DENOMINATOR;
        let reserve_bytes = json_peak.saturating_add(buffer_peak);
        let mut reservation = self.budget.reserve(reserve_bytes, cancel).map_err(budget_error)?;

        let mut cached = None;
        if let (Some(cache), Some(product_key)) = (&self.cache, key) {
            match cache.read(ProductKind::Model, product_key) {
                Ok(Some(bytes)) => match CompiledModel::from_bytes(&bytes) {
                    Ok(model) => cached = Some(model),
                    Err(error) => self.cache_failed(&error),
                },
                Ok(None) => {}
                Err(error) => self.cache_failed(&error),
            }
        }

        let (model, from_cache) = match cached {
            Some(model) => (model, true),
            None => {
                if cancel.is_canceled() {
                    return Err(ImportError::Canceled);
                }
                let model_path = file.path().to_owned();
                let raw = file.read_model()?;
                if cancel.is_canceled() {
                    return Err(ImportError::Canceled);
                }
                let model = compile_model(raw)
                    .map_err(|source| ImportError::Compile { path: model_path, source })?;
                if let (Some(cache), Some(product_key)) = (&self.cache, key) {
                    let bytes = model.to_bytes()?;
                    if let Err(error) = cache.write(ProductKind::Model, product_key, &bytes) {
                        self.cache_failed(&error);
                    }
                }
                (model, false)
            }
        };

        reservation.shrink_to(compiled_model_bytes(&model));
        Ok(ModelImport {
            key,
            from_cache,
            model,
            materials,
            textures: plan.jobs,
            material_textures: plan.materials,
            notes,
            reservation,
        })
    }
}

fn compiled_model_bytes(model: &CompiledModel) -> u64 {
    model.meshes.iter().flat_map(|mesh| &mesh.primitives).fold(0u64, |acc, primitive| {
        let positions = (primitive.positions.len() as u64).saturating_mul(12);
        let attributes = (primitive.attributes.len() as u64).saturating_mul(12);
        let indices = (primitive.indices.len() as u64).saturating_mul(4);
        acc.saturating_add(positions).saturating_add(attributes).saturating_add(indices)
    })
}

#[cfg(test)]
mod tests {
    use std::{assert_matches, fs};

    use png::{BitDepth, ColorType, Encoder};
    use serde_json::json;

    use super::*;
    use crate::{
        budget::CpuBudget,
        cache::Cache,
        material::ImageProblem,
        registry::{AssetId, ImportSettings},
        test_dir::TempDir,
        test_gltf::{base_bin, base_document, canonical, write_model},
    };

    fn asset(path: &Path) -> Asset {
        Asset { id: AssetId::generate(), path: path.to_owned(), import: ImportSettings::default() }
    }

    fn write_small_png(path: &Path) {
        let mut out = Vec::new();
        let mut encoder = Encoder::new(&mut out, 4, 4);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        let mut writer = encoder.write_header().expect("valid PNG header");
        writer.write_image_data(&[128u8; 4 * 4 * 4]).expect("valid PNG image data");
        drop(writer);
        fs::write(path, out).expect("writing PNG failed");
    }

    #[test]
    fn import_model_reads_back_from_cache() {
        let dir = TempDir::new();
        let path = write_model(&dir.0, &base_document(), &base_bin());
        let root = canonical(&dir.0);
        let cache = Cache::open(dir.0.join("cache")).expect("opening cache failed");
        let importer = Importer::new(Some(cache), CpuBudget::new(1 << 30));
        let cancel = CancelToken::new();

        let first =
            importer.import_model(&asset(&path), &root, &cancel).expect("first import failed");
        let second =
            importer.import_model(&asset(&path), &root, &cancel).expect("second import failed");

        assert!(!first.from_cache);
        assert!(second.from_cache);
        assert!(first.key.is_some());
        assert_eq!(first.key, second.key);
        assert_eq!(first.model, second.model);
    }

    #[test]
    fn import_model_reimports_changed_buffer() {
        let dir = TempDir::new();
        let mut bin = base_bin();
        let path = write_model(&dir.0, &base_document(), &bin);
        let root = canonical(&dir.0);
        let cache = Cache::open(dir.0.join("cache")).expect("opening cache failed");
        let importer = Importer::new(Some(cache), CpuBudget::new(1 << 30));
        let cancel = CancelToken::new();

        let first =
            importer.import_model(&asset(&path), &root, &cancel).expect("first import failed");
        bin[0..4].copy_from_slice(&2.5f32.to_le_bytes());
        fs::write(dir.0.join("model.bin"), &bin).expect("rewriting buffer failed");
        let second =
            importer.import_model(&asset(&path), &root, &cancel).expect("second import failed");

        assert!(!first.from_cache);
        assert!(!second.from_cache);
        assert_ne!(first.key, second.key);
    }

    #[test]
    fn import_model_works_when_cache_breaks() {
        let dir = TempDir::new();
        let path = write_model(&dir.0, &base_document(), &base_bin());
        let root = canonical(&dir.0);
        let cache_root = dir.0.join("cache");
        let cache = Cache::open(cache_root.clone()).expect("opening cache failed");
        fs::remove_dir_all(cache_root.join("assets")).expect("removing cache assets folder failed");
        let importer = Importer::new(Some(cache), CpuBudget::new(1 << 30));
        let cancel = CancelToken::new();

        let first =
            importer.import_model(&asset(&path), &root, &cancel).expect("first import failed");
        let second =
            importer.import_model(&asset(&path), &root, &cancel).expect("second import failed");

        assert!(!first.from_cache);
        assert!(!second.from_cache);
    }

    #[test]
    fn import_model_stops_when_canceled() {
        let dir = TempDir::new();
        let path = write_model(&dir.0, &base_document(), &base_bin());
        let root = canonical(&dir.0);
        let importer = Importer::new(None, CpuBudget::new(1 << 30));
        let cancel = CancelToken::new();
        cancel.cancel();

        let err = importer
            .import_model(&asset(&path), &root, &cancel)
            .expect_err("canceled import must fail");
        assert_matches!(err, ImportError::Canceled);
    }

    #[test]
    fn import_model_plans_textures_and_notes() {
        let dir = TempDir::new();
        let a_png = dir.0.join("a.png");
        write_small_png(&a_png);
        let mut doc = base_document();
        doc["images"] = json!([{ "uri": "a.png" }, { "uri": "missing.png" }]);
        doc["textures"] = json!([{ "source": 0 }, { "source": 1 }]);
        doc["materials"] = json!([{
            "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } },
            "normalTexture": { "index": 1 }
        }]);
        let path = write_model(&dir.0, &doc, &base_bin());
        let root = canonical(&dir.0);
        let importer = Importer::new(None, CpuBudget::new(1 << 30));

        let result = importer
            .import_model(&asset(&path), &root, &CancelToken::new())
            .expect("import failed");

        assert_eq!(result.textures, vec![TextureJob::BaseColor { image: canonical(&a_png) }]);
        assert_eq!(result.material_textures[0].base_color, Some(0));
        assert_eq!(result.material_textures[0].normal, None);
        assert_eq!(
            result.notes,
            vec![ImportNote::UnusableImage { index: 1, problem: ImageProblem::Missing }]
        );
    }

    #[test]
    fn import_model_keeps_only_output_reserved() {
        let dir = TempDir::new();
        let path = write_model(&dir.0, &base_document(), &base_bin());
        let root = canonical(&dir.0);
        let importer = Importer::new(None, CpuBudget::new(1 << 30));

        let result = importer
            .import_model(&asset(&path), &root, &CancelToken::new())
            .expect("import failed");
        let expected: u64 = result
            .model
            .meshes
            .iter()
            .flat_map(|mesh| &mesh.primitives)
            .map(|p| {
                (p.positions.len() as u64) * 12
                    + (p.attributes.len() as u64) * 12
                    + (p.indices.len() as u64) * 4
            })
            .sum();

        assert_eq!(result.reservation.bytes(), expected);
        assert_eq!(importer.budget().in_use(), expected);
    }
}
