use std::{
    fs::{self, File},
    io::BufReader,
    path::Path,
};

use super::{
    CACHED_TEXTURE_BYTES, ImportError, ImportNote, Importer, TAG_BASE_COLOR, TAG_NORMAL,
    TAG_OCCLUSION, TAG_ROUGHNESS_METALLIC, budget_error,
};
use crate::{
    budget::Reservation,
    cache::{ProductKey, ProductKind},
    cancel::CancelToken,
    material::TextureJob,
    texture::{
        Channel, ChannelSource, CompiledTexture, DecodedImage, ImageHeader,
        TEXTURE_IMPORTER_VERSION, TextureError, compress, decode_png, level0_size, peak_bytes,
        process_base_color, process_normal, process_occlusion, process_roughness_metallic,
        read_header,
    },
};

#[derive(Debug)]
pub struct TextureImport {
    pub key: Option<ProductKey>,
    pub from_cache: bool,
    pub texture: CompiledTexture,
    pub note: Option<ImportNote>,
    pub reservation: Reservation,
}

impl Importer {
    pub fn import_texture(
        &self,
        job: &TextureJob,
        cancel: &CancelToken,
    ) -> Result<TextureImport, ImportError> {
        if cancel.is_canceled() {
            return Err(ImportError::Canceled);
        }
        let (image_path, raw_normal, tag) = match job {
            TextureJob::BaseColor { image } => (image.as_path(), None, TAG_BASE_COLOR),
            TextureJob::Normal { image } => (image.as_path(), None, TAG_NORMAL),
            TextureJob::RoughnessMetallic { image, normal } => {
                (image.as_path(), normal.as_deref(), TAG_ROUGHNESS_METALLIC)
            }
            TextureJob::Occlusion { image } => (image.as_path(), None, TAG_OCCLUSION),
        };
        let image_header = read_file_header(image_path)?;
        let (normal_source, note) = match raw_normal {
            Some(normal_path) => {
                let normal_header = read_file_header(normal_path)?;
                let image_l0 = level0_size(image_header.width, image_header.height);
                let normal_l0 = level0_size(normal_header.width, normal_header.height);
                if image_l0 == normal_l0 {
                    (Some((normal_path, normal_header)), None)
                } else {
                    (None, Some(ImportNote::BakeSkipped { normal: normal_l0, roughness: image_l0 }))
                }
            }
            None => (None, None),
        };
        let mut sources = Vec::with_capacity(2);
        sources.push(image_path);
        if let Some((normal_path, _)) = normal_source {
            sources.push(normal_path);
        }
        let key = self.product_key(&sources, TEXTURE_IMPORTER_VERSION, &[tag]);
        if let (Some(cache), Some(product_key)) = (&self.cache, key) {
            let mut reservation =
                self.budget.reserve(CACHED_TEXTURE_BYTES, cancel).map_err(budget_error)?;
            match cache.read(ProductKind::Texture, product_key) {
                Ok(Some(bytes)) => match CompiledTexture::from_bytes(&bytes) {
                    Ok(texture) => {
                        reservation.shrink_to(compiled_texture_bytes(&texture));
                        return Ok(TextureImport {
                            key,
                            from_cache: true,
                            texture,
                            note,
                            reservation,
                        });
                    }
                    Err(error) => self.cache_failed(&error),
                },
                Ok(None) => {}
                Err(error) => self.cache_failed(&error),
            }
        }
        if cancel.is_canceled() {
            return Err(ImportError::Canceled);
        }
        let mut file_bytes = 0u64;
        for path in &sources {
            let len = fs::metadata(path)
                .map_err(|source| ImportError::Io { path: (*path).to_owned(), source })?
                .len();
            file_bytes = file_bytes.saturating_add(len);
        }
        let mut headers = Vec::with_capacity(2);
        headers.push(image_header);
        if let Some((_, normal_header)) = normal_source {
            headers.push(normal_header);
        }
        let reserve_bytes = file_bytes
            .saturating_add(peak_bytes(job.kind(), &headers))
            .saturating_add(CACHED_TEXTURE_BYTES);
        let mut reservation = self.budget.reserve(reserve_bytes, cancel).map_err(budget_error)?;
        let image = read_and_decode(image_path, image_header)?;
        if cancel.is_canceled() {
            return Err(ImportError::Canceled);
        }
        let normal = match normal_source {
            Some((normal_path, normal_header)) => {
                let decoded = read_and_decode(normal_path, normal_header)?;
                if cancel.is_canceled() {
                    return Err(ImportError::Canceled);
                }
                Some((normal_path, decoded))
            }
            None => None,
        };
        let chain = match job {
            TextureJob::BaseColor { .. } => {
                process_base_color(&image).map_err(|source| texture_error(image_path, source))?
            }
            TextureJob::Normal { .. } => {
                process_normal(&image).map_err(|source| texture_error(image_path, source))?.chain
            }
            TextureJob::RoughnessMetallic { .. } => {
                let lengths = match &normal {
                    Some((normal_path, normal_image)) => {
                        let processed = process_normal(normal_image)
                            .map_err(|source| texture_error(normal_path, source))?;
                        if cancel.is_canceled() {
                            return Err(ImportError::Canceled);
                        }
                        Some(processed.lengths)
                    }
                    None => None,
                };
                let (chain, _) = process_roughness_metallic(
                    ChannelSource { image: &image, channel: Channel::G },
                    ChannelSource { image: &image, channel: Channel::B },
                    lengths.as_ref(),
                )
                .map_err(|source| texture_error(image_path, source))?;
                chain
            }
            TextureJob::Occlusion { .. } => {
                process_occlusion(&image).map_err(|source| texture_error(image_path, source))?
            }
        };
        drop(image);
        drop(normal);
        let texture =
            compress(&chain, cancel).map_err(|source| texture_error(image_path, source))?;
        if let (Some(cache), Some(product_key)) = (&self.cache, key) {
            let bytes = texture.to_bytes()?;
            if let Err(error) = cache.write(ProductKind::Texture, product_key, &bytes) {
                self.cache_failed(&error);
            }
        }
        reservation.shrink_to(compiled_texture_bytes(&texture));
        Ok(TextureImport { key, from_cache: false, texture, note, reservation })
    }

    pub fn load_cached_texture(
        &self,
        key: ProductKey,
        cancel: &CancelToken,
    ) -> Result<Option<TextureImport>, ImportError> {
        if cancel.is_canceled() {
            return Err(ImportError::Canceled);
        }
        let Some(cache) = self.cache.as_ref() else {
            return Ok(None);
        };
        let mut reservation =
            self.budget.reserve(CACHED_TEXTURE_BYTES, cancel).map_err(budget_error)?;
        match cache.read(ProductKind::Texture, key) {
            Ok(Some(bytes)) => match CompiledTexture::from_bytes(&bytes) {
                Ok(texture) => {
                    reservation.shrink_to(compiled_texture_bytes(&texture));
                    Ok(Some(TextureImport {
                        key: Some(key),
                        from_cache: true,
                        texture,
                        note: None,
                        reservation,
                    }))
                }
                Err(error) => {
                    self.cache_failed(&error);
                    Ok(None)
                }
            },
            Ok(None) => Ok(None),
            Err(error) => {
                self.cache_failed(&error);
                Ok(None)
            }
        }
    }
}

fn read_file_header(path: &Path) -> Result<ImageHeader, ImportError> {
    let file =
        File::open(path).map_err(|source| ImportError::Io { path: path.to_owned(), source })?;
    read_header(BufReader::new(file)).map_err(|source| texture_error(path, source))
}

fn read_and_decode(path: &Path, header: ImageHeader) -> Result<DecodedImage, ImportError> {
    let bytes =
        fs::read(path).map_err(|source| ImportError::Io { path: path.to_owned(), source })?;
    let limit = usize::try_from(header.byte_len()).unwrap_or(usize::MAX);
    decode_png(&bytes, limit).map_err(|source| texture_error(path, source))
}

fn texture_error(path: &Path, source: TextureError) -> ImportError {
    match source {
        TextureError::Canceled => ImportError::Canceled,
        other => ImportError::Texture { path: path.to_owned(), source: other },
    }
}

fn compiled_texture_bytes(texture: &CompiledTexture) -> u64 {
    texture.levels.iter().fold(0u64, |acc, level| acc.saturating_add(level.blocks.len() as u64))
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use png::{BitDepth, ColorType, Encoder};

    use super::*;
    use crate::{budget::CpuBudget, cache::Cache, test_dir::TempDir};

    fn write_png(path: &Path, width: u32, height: u32, color_type: ColorType, data: &[u8]) {
        let mut out = Vec::new();
        let mut encoder = Encoder::new(&mut out, width, height);
        encoder.set_color(color_type);
        encoder.set_depth(BitDepth::Eight);
        let mut writer = encoder.write_header().expect("valid PNG header");
        writer.write_image_data(data).expect("valid PNG image data");
        drop(writer);
        fs::write(path, out).expect("writing PNG failed");
    }

    #[test]
    fn import_texture_reads_back_from_cache() {
        let dir = TempDir::new();
        let image = dir.0.join("color.png");
        write_png(&image, 16, 16, ColorType::Rgba, &vec![180u8; 16 * 16 * 4]);
        let cache = Cache::open(dir.0.join("cache")).expect("opening cache failed");
        let importer = Importer::new(Some(cache), CpuBudget::new(1 << 30));
        let job = TextureJob::BaseColor { image };
        let cancel = CancelToken::new();

        let first = importer.import_texture(&job, &cancel).expect("first import failed");
        let second = importer.import_texture(&job, &cancel).expect("second import failed");

        assert!(!first.from_cache);
        assert!(second.from_cache);
        assert!(first.key.is_some());
        assert_eq!(first.key, second.key);
        assert_eq!(first.texture, second.texture);

        drop(first);
        drop(second);
        assert_eq!(importer.budget().in_use(), 0);
    }

    #[test]
    fn import_texture_skips_bake_for_mismatched_normal() {
        let dir = TempDir::new();
        let rm_path = dir.0.join("rm.png");
        let normal_path = dir.0.join("normal.png");
        write_png(&rm_path, 16, 16, ColorType::Rgba, &vec![128u8; 16 * 16 * 4]);
        write_png(&normal_path, 32, 32, ColorType::Rgb, &vec![128u8; 32 * 32 * 3]);
        let cache = Cache::open(dir.0.join("cache")).expect("opening cache failed");
        let importer = Importer::new(Some(cache), CpuBudget::new(1 << 30));
        let cancel = CancelToken::new();

        let with_normal = importer
            .import_texture(
                &TextureJob::RoughnessMetallic {
                    image: rm_path.clone(),
                    normal: Some(normal_path),
                },
                &cancel,
            )
            .expect("import with mismatched normal failed");
        let without_normal = importer
            .import_texture(
                &TextureJob::RoughnessMetallic { image: rm_path, normal: None },
                &cancel,
            )
            .expect("import without normal failed");

        assert_eq!(
            with_normal.note,
            Some(ImportNote::BakeSkipped { normal: (32, 32), roughness: (16, 16) })
        );
        assert_eq!(with_normal.key, without_normal.key);
    }

    #[test]
    fn import_texture_rejects_job_over_budget() {
        let dir = TempDir::new();
        let image = dir.0.join("color.png");
        write_png(&image, 16, 16, ColorType::Rgba, &vec![100u8; 16 * 16 * 4]);
        let importer = Importer::new(None, CpuBudget::new(1024));
        let err = importer
            .import_texture(&TextureJob::BaseColor { image }, &CancelToken::new())
            .expect_err("over-budget job must fail");
        assert!(matches!(err, ImportError::TooLarge(_)));
    }

    #[test]
    fn import_texture_stops_when_canceled() {
        let dir = TempDir::new();
        let image = dir.0.join("color.png");
        write_png(&image, 16, 16, ColorType::Rgba, &vec![100u8; 16 * 16 * 4]);
        let importer = Importer::new(None, CpuBudget::new(1 << 30));
        let cancel = CancelToken::new();
        cancel.cancel();
        let err = importer
            .import_texture(&TextureJob::BaseColor { image }, &cancel)
            .expect_err("canceled import must fail");
        assert!(matches!(err, ImportError::Canceled));
    }

    #[test]
    fn import_texture_rejects_corrupt_png() {
        let dir = TempDir::new();
        let path = dir.0.join("bad.png");
        fs::write(&path, b"not a png").expect("writing corrupt PNG failed");
        let importer = Importer::new(None, CpuBudget::new(1 << 30));
        let err = importer
            .import_texture(&TextureJob::BaseColor { image: path.clone() }, &CancelToken::new())
            .expect_err("corrupt PNG must fail");
        assert!(matches!(err, ImportError::Texture { path: err_path, .. } if err_path == path));
    }

    #[test]
    fn import_texture_keeps_only_output_reserved() {
        let dir = TempDir::new();
        let image = dir.0.join("color.png");
        write_png(&image, 16, 16, ColorType::Rgba, &vec![200u8; 16 * 16 * 4]);
        let importer = Importer::new(None, CpuBudget::new(1 << 30));
        let result = importer
            .import_texture(&TextureJob::BaseColor { image }, &CancelToken::new())
            .expect("import failed");
        let expected: u64 = result.texture.levels.iter().map(|l| l.blocks.len() as u64).sum();
        assert_eq!(result.reservation.bytes(), expected);
        assert_eq!(importer.budget().in_use(), expected);
    }
}
