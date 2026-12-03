use std::{
    collections::HashSet,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use tracing::{debug, warn};

use super::{
    Cache, CacheError, EvictReport, ProductKey, ProductKind, TEMP_MARKER, io_error, write_atomic,
};
use crate::le_bytes::LeBytes;

const MAGIC: [u8; 8] = *b"RADIAPRD";
const PRODUCT_FORMAT_VERSION: u32 = 1;
const HEADER_BYTES: usize = 56;
const MAX_PRODUCT_BYTES: u64 = 1 << 30;
const ABANDONED_TEMP_AGE: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Defect {
    Short,
    Magic,
    Version,
    Kind,
    Padding,
    Length,
    Hash,
}

struct Header {
    payload_bytes: u64,
    payload_hash: [u8; 32],
}

struct StoredProduct {
    path: PathBuf,
    kind: ProductKind,
    key: ProductKey,
    bytes: u64,
    modified: SystemTime,
}

enum Removal {
    Removed,
    Failed,
}

impl Cache {
    pub fn open(root: PathBuf) -> Result<Self, CacheError> {
        let assets = root.join("assets");
        let sources = root.join("sources");
        fs::create_dir_all(&assets).map_err(io_error(&assets))?;
        fs::create_dir_all(&sources).map_err(io_error(&sources))?;
        Ok(Self { assets, sources })
    }

    pub fn write(
        &self,
        kind: ProductKind,
        key: ProductKey,
        payload: &[u8],
    ) -> Result<(), CacheError> {
        let path = self.product_path(kind, key);
        let bytes = payload.len() as u64;
        if !check_size(bytes) {
            return Err(CacheError::TooLarge { path, bytes });
        }
        write_atomic(&path, &[&encode_header(kind, payload), payload])
    }

    pub fn read(&self, kind: ProductKind, key: ProductKey) -> Result<Option<Vec<u8>>, CacheError> {
        let path = self.product_path(kind, key);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_error(&path)(error)),
        };
        match read_verified(file, kind).map_err(io_error(&path))? {
            Ok(payload) => {
                mark_used(&path);
                Ok(Some(payload))
            }
            Err(defect) => {
                warn!(path = %path.display(), ?defect, "deleting a damaged cached product");
                remove_if_present(&path).map_err(io_error(&path))?;
                Ok(None)
            }
        }
    }

    pub fn evict(
        &self,
        budget_bytes: u64,
        keep: &HashSet<(ProductKind, ProductKey)>,
    ) -> Result<EvictReport, CacheError> {
        let mut report = EvictReport::default();
        let mut products = Vec::new();
        let now = SystemTime::now();
        for entry in fs::read_dir(&self.assets).map_err(io_error(&self.assets))? {
            let entry = entry.map_err(io_error(&self.assets))?;
            let path = entry.path();
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(metadata) = entry_metadata(&path, entry.metadata()) else { continue };
            let modified = metadata.modified().ok();
            if name.contains(TEMP_MARKER) {
                let abandoned = modified.is_some_and(|modified| {
                    now.duration_since(modified).is_ok_and(|age| age > ABANDONED_TEMP_AGE)
                });
                if abandoned && matches!(remove_counted(&path), Removal::Removed) {
                    report.removed_files = report.removed_files.saturating_add(1);
                    report.removed_bytes = report.removed_bytes.saturating_add(metadata.len());
                }
                continue;
            }
            let Some((kind, key)) = parse_product_name(name) else { continue };
            products.push(StoredProduct {
                path,
                kind,
                key,
                bytes: metadata.len(),
                modified: modified.unwrap_or(SystemTime::UNIX_EPOCH),
            });
        }
        products.sort_by_key(|product| product.modified);
        let mut total =
            products.iter().fold(0, |total: u64, product| total.saturating_add(product.bytes));
        for product in &products {
            if total <= budget_bytes {
                break;
            }
            if keep.contains(&(product.kind, product.key)) {
                continue;
            }
            if matches!(remove_counted(&product.path), Removal::Removed) {
                total = total.saturating_sub(product.bytes);
                report.removed_files = report.removed_files.saturating_add(1);
                report.removed_bytes = report.removed_bytes.saturating_add(product.bytes);
            }
        }
        report.kept_bytes = total;
        Ok(report)
    }

    fn product_path(&self, kind: ProductKind, key: ProductKey) -> PathBuf {
        self.assets.join(format!("{key}.{}", kind.extension()))
    }
}

fn check_size(len: u64) -> bool {
    len <= MAX_PRODUCT_BYTES
}

fn encode_header(kind: ProductKind, payload: &[u8]) -> Vec<u8> {
    let mut header = Vec::with_capacity(HEADER_BYTES);
    header.extend_from_slice(&MAGIC);
    header.extend_from_slice(&PRODUCT_FORMAT_VERSION.to_le_bytes());
    header.extend_from_slice(&[kind.tag(), 0, 0, 0]);
    header.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    header.extend_from_slice(blake3::hash(payload).as_bytes());
    header
}

fn decode_header(bytes: &[u8; HEADER_BYTES], kind: ProductKind) -> Result<Header, Defect> {
    let mut fields = LeBytes(bytes);
    if fields.array() != Some(MAGIC) {
        return Err(Defect::Magic);
    }
    if fields.u32() != Some(PRODUCT_FORMAT_VERSION) {
        return Err(Defect::Version);
    }
    let Some([tag, padding @ ..]) = fields.array::<4>() else { return Err(Defect::Short) };
    if tag != kind.tag() {
        return Err(Defect::Kind);
    }
    if padding != [0; 3] {
        return Err(Defect::Padding);
    }
    let (Some(payload_bytes), Some(payload_hash)) = (fields.u64(), fields.array()) else {
        return Err(Defect::Short);
    };
    Ok(Header { payload_bytes, payload_hash })
}

fn read_verified(mut file: File, kind: ProductKind) -> io::Result<Result<Vec<u8>, Defect>> {
    let file_bytes = file.metadata()?.len();
    let Some(stored_payload_bytes) = file_bytes.checked_sub(HEADER_BYTES as u64) else {
        return Ok(Err(Defect::Short));
    };
    let mut header_bytes = [0; HEADER_BYTES];
    file.read_exact(&mut header_bytes)?;
    let header = match decode_header(&header_bytes, kind) {
        Ok(header) => header,
        Err(defect) => return Ok(Err(defect)),
    };
    if !check_size(header.payload_bytes) || header.payload_bytes != stored_payload_bytes {
        return Ok(Err(Defect::Length));
    }
    let Ok(payload_len) = usize::try_from(header.payload_bytes) else {
        return Ok(Err(Defect::Length));
    };
    let mut payload = vec![0; payload_len];
    file.read_exact(&mut payload)?;
    if *blake3::hash(&payload).as_bytes() != header.payload_hash {
        return Ok(Err(Defect::Hash));
    }
    Ok(Ok(payload))
}

fn mark_used(path: &Path) {
    let result = OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(SystemTime::now()));
    if let Err(error) = result {
        debug!(path = %path.display(), %error, "couldn't mark a cached product as recently used");
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn remove_counted(path: &Path) -> Removal {
    match remove_if_present(path) {
        Ok(()) => Removal::Removed,
        Err(error) => {
            warn!(path = %path.display(), %error, "couldn't evict a cache file");
            Removal::Failed
        }
    }
}

fn entry_metadata(path: &Path, metadata: io::Result<Metadata>) -> Option<Metadata> {
    match metadata {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            warn!(path = %path.display(), %error, "couldn't inspect a cache file for eviction");
            None
        }
    }
}

fn parse_product_name(name: &str) -> Option<(ProductKind, ProductKey)> {
    let (stem, extension) = name.split_once('.')?;
    let kind = ProductKind::ALL.into_iter().find(|kind| kind.extension() == extension)?;
    if stem.len() != 64 {
        return None;
    }
    let mut key = [0; 32];
    let (pairs, _) = stem.as_bytes().as_chunks::<2>();
    for (byte, &[high, low]) in key.iter_mut().zip(pairs) {
        *byte = (hex_digit(high)? << 4) | hex_digit(low)?;
    }
    Some((kind, ProductKey(key)))
}

fn hex_digit(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::cache::tests::TempDir;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    enum Damage<'a> {
        Patch(usize, &'a [u8]),
        Truncate(usize),
    }

    fn key(seed: u8) -> ProductKey {
        ProductKey([seed; 32])
    }

    fn set_age(path: &Path, age: Duration) {
        let time = SystemTime::now() - age;
        OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(time))
            .expect("setting the modification time failed");
    }

    fn modified(path: &Path) -> SystemTime {
        fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .expect("reading the time failed")
    }

    fn write_aged(cache: &Cache, seed: u8, bytes: usize, age: Duration) -> PathBuf {
        cache.write(ProductKind::Texture, key(seed), &vec![seed; bytes]).expect("writing failed");
        let path = cache.product_path(ProductKind::Texture, key(seed));
        set_age(&path, age);
        path
    }

    fn stored_bytes(payload_bytes: usize) -> u64 {
        (HEADER_BYTES + payload_bytes) as u64
    }

    #[test]
    fn product_round_trips() {
        let dir = TempDir::new();
        let cache = dir.cache();
        for (index, kind) in ProductKind::ALL.into_iter().enumerate() {
            let payload = vec![index as u8; 100 + index];
            cache.write(kind, key(9), &payload).expect("writing failed");
            assert_eq!(cache.read(kind, key(9)).expect("reading failed"), Some(payload));
        }
    }

    #[test]
    fn product_missing_reads_none() {
        let dir = TempDir::new();
        let cache = dir.cache();
        assert_eq!(cache.read(ProductKind::Model, key(1)).expect("reading failed"), None);
    }

    #[test]
    fn corrupt_product_is_deleted() {
        let payload = b"payload bytes".as_slice();
        let too_long = (MAX_PRODUCT_BYTES + 1).to_le_bytes();
        let one_more = (payload.len() as u64 + 1).to_le_bytes();
        let cases = [
            ("magic", Damage::Patch(0, b"X")),
            ("version", Damage::Patch(8, &[2])),
            ("kind tag", Damage::Patch(12, &[2])),
            ("padding", Damage::Patch(14, &[1])),
            ("length one larger", Damage::Patch(16, &one_more)),
            ("length over limit", Damage::Patch(16, &too_long)),
            ("cut to 10 bytes", Damage::Truncate(10)),
            ("flipped payload byte", Damage::Patch(HEADER_BYTES, &[b'p' ^ 1])),
        ];
        for (name, damage) in cases {
            let dir = TempDir::new();
            let cache = dir.cache();
            cache.write(ProductKind::Texture, key(3), payload).expect("writing failed");
            let path = cache.product_path(ProductKind::Texture, key(3));
            let mut bytes = fs::read(&path).expect("reading the file failed");
            match damage {
                Damage::Patch(offset, patch) => bytes
                    .get_mut(offset..offset + patch.len())
                    .expect("patch out of range")
                    .copy_from_slice(patch),
                Damage::Truncate(len) => bytes.truncate(len),
            }
            fs::write(&path, &bytes).expect("damaging the file failed");
            assert_eq!(
                cache.read(ProductKind::Texture, key(3)).expect("reading failed"),
                None,
                "{name}"
            );
            assert!(!path.exists(), "{name}");
        }
    }

    #[test]
    fn product_over_limit_is_rejected() {
        assert!(check_size(MAX_PRODUCT_BYTES));
        assert!(!check_size(MAX_PRODUCT_BYTES + 1));
    }

    #[test]
    fn product_read_marks_recent_use() {
        let dir = TempDir::new();
        let cache = dir.cache();
        let path = write_aged(&cache, 4, 10, 10 * DAY);
        cache.read(ProductKind::Texture, key(4)).expect("reading failed").expect("product missing");
        let age = SystemTime::now().duration_since(modified(&path)).unwrap_or_default();
        assert!(age < Duration::from_secs(60));
    }

    #[test]
    fn evict_under_budget_removes_nothing() {
        let dir = TempDir::new();
        let cache = dir.cache();
        let paths = [1, 2, 3].map(|seed| write_aged(&cache, seed, 10, DAY * u32::from(seed)));
        let report = cache.evict(stored_bytes(10) * 3, &HashSet::new()).expect("evicting failed");
        assert_eq!(report.removed_files, 0);
        assert!(paths.iter().all(|path| path.exists()));
    }

    #[test]
    fn evict_removes_least_recent_first() {
        let dir = TempDir::new();
        let cache = dir.cache();
        let oldest = write_aged(&cache, 1, 10, 3 * DAY);
        let middle = write_aged(&cache, 2, 10, 2 * DAY);
        let newest = write_aged(&cache, 3, 10, DAY);
        let report = cache.evict(stored_bytes(10) * 2, &HashSet::new()).expect("evicting failed");
        assert_eq!(
            report,
            EvictReport {
                removed_files: 1,
                removed_bytes: stored_bytes(10),
                kept_bytes: stored_bytes(10) * 2
            }
        );
        assert!(!oldest.exists());
        assert!(middle.exists() && newest.exists());
    }

    #[test]
    fn evict_never_removes_kept_products() {
        let dir = TempDir::new();
        let cache = dir.cache();
        let oldest = write_aged(&cache, 1, 30, 3 * DAY);
        let others = [write_aged(&cache, 2, 10, 2 * DAY), write_aged(&cache, 3, 20, DAY)];
        let keep = HashSet::from([(ProductKind::Texture, key(1))]);
        let report = cache.evict(0, &keep).expect("evicting failed");
        assert_eq!(report.kept_bytes, stored_bytes(30));
        assert!(oldest.exists());
        assert!(others.iter().all(|path| !path.exists()));
    }

    #[test]
    fn evict_removes_only_old_temporary_files() {
        let dir = TempDir::new();
        let cache = dir.cache();
        let old = cache.assets.join(format!("{}.tex_c.tmp-1-1", key(1)));
        let fresh = cache.assets.join(format!("{}.tex_c.tmp-1-2", key(2)));
        for (path, age) in [(&old, 2 * 60 * 60), (&fresh, 60)] {
            fs::write(path, b"partial").expect("writing a temporary file failed");
            set_age(path, Duration::from_secs(age));
        }
        cache.evict(u64::MAX, &HashSet::new()).expect("evicting failed");
        assert!(!old.exists());
        assert!(fresh.exists());
    }

    #[test]
    fn evict_ignores_files_with_other_extensions() {
        let dir = TempDir::new();
        let cache = dir.cache();
        let old_extension = cache.assets.join(format!("{}.tex", key(1)));
        fs::write(&old_extension, b"product").expect("writing the file failed");
        let report = cache.evict(0, &HashSet::new()).expect("evicting failed");
        assert_eq!(report, EvictReport::default());
        assert!(old_extension.exists());
    }

    #[test]
    fn evict_recognizes_compiled_map_products() {
        let dir = TempDir::new();
        let cache = dir.cache();
        let kinds = [ProductKind::Map, ProductKind::World, ProductKind::WorldNode];
        for (index, kind) in kinds.into_iter().enumerate() {
            let payload = vec![index as u8; 16];
            let product_key = ProductKey::from_bytes([index as u8 + 1; 32]);
            cache.write(kind, product_key, &payload).expect("writing failed");
            assert_eq!(cache.read(kind, product_key).expect("reading failed"), Some(payload));
        }
        let report = cache.evict(0, &HashSet::new()).expect("evicting failed");
        assert_eq!(
            report,
            EvictReport { removed_files: 3, removed_bytes: stored_bytes(16) * 3, kept_bytes: 0 }
        );
    }
}
