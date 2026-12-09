use std::{
    fs::{self, File},
    io::{self, BufReader, Read},
    path::Path,
    time::UNIX_EPOCH,
};

use super::{Cache, CacheError, ContentHash, io_error, write_atomic};
use crate::{le_bytes::LeBytes, paths};

const STAMP_MAGIC: [u8; 8] = *b"ASSETSRC";
const STAMP_FORMAT_VERSION: u32 = 1;
const MAX_STAMP_PATH_BYTES: u32 = 32_768;
const STAMP_FIXED_BYTES: u64 = 68;
const HASH_CHUNK_BYTES: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Modified {
    seconds: u64,
    nanos: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Observed {
    length: u64,
    modified: Option<Modified>,
}

struct Stamp<'a> {
    length: u64,
    modified: Modified,
    hash: ContentHash,
    path: &'a [u8],
}

impl Cache {
    pub fn source_hash(&self, path: &Path) -> Result<ContentHash, CacheError> {
        let canonical = paths::canonical(path).map_err(io_error(path))?;
        let canonical_bytes = canonical.as_os_str().as_encoded_bytes();
        let stamp_path = self.sources.join(blake3::hash(canonical_bytes).to_hex().as_str());
        let before = observe(&canonical)?;
        if let Some(modified) = before.modified
            && let Some(hash) = read_stamp(&stamp_path, canonical_bytes, before.length, modified)?
        {
            return Ok(hash);
        }
        let hash = hash_file(&canonical)?;
        if observe(&canonical)? != before {
            return Err(CacheError::SourceChanged { path: canonical });
        }
        if let Some(modified) = before.modified
            && let Some(stamp) = encode_stamp(canonical_bytes, before.length, modified, hash)
        {
            write_atomic(&stamp_path, &[&stamp])?;
        }
        Ok(hash)
    }
}

fn observe(path: &Path) -> Result<Observed, CacheError> {
    let metadata = fs::metadata(path).map_err(io_error(path))?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|since| Modified { seconds: since.as_secs(), nanos: since.subsec_nanos() });
    Ok(Observed { length: metadata.len(), modified })
}

fn hash_file(path: &Path) -> Result<ContentHash, CacheError> {
    let file = File::open(path).map_err(io_error(path))?;
    let mut hasher = blake3::Hasher::new();
    io::copy(&mut BufReader::with_capacity(HASH_CHUNK_BYTES, file), &mut hasher)
        .map_err(io_error(path))?;
    Ok(ContentHash(*hasher.finalize().as_bytes()))
}

fn read_stamp(
    stamp_path: &Path,
    canonical_bytes: &[u8],
    length: u64,
    modified: Modified,
) -> Result<Option<ContentHash>, CacheError> {
    let file = match File::open(stamp_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(stamp_path)(error)),
    };
    let mut bytes = Vec::new();
    file.take(STAMP_FIXED_BYTES + u64::from(MAX_STAMP_PATH_BYTES) + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error(stamp_path))?;
    Ok(decode_stamp(&bytes)
        .filter(|stamp| {
            stamp.length == length && stamp.modified == modified && stamp.path == canonical_bytes
        })
        .map(|stamp| stamp.hash))
}

fn decode_stamp(bytes: &[u8]) -> Option<Stamp<'_>> {
    let mut fields = LeBytes(bytes);
    if fields.array()? != STAMP_MAGIC || fields.u32()? != STAMP_FORMAT_VERSION {
        return None;
    }
    let length = fields.u64()?;
    let modified = Modified { seconds: fields.u64()?, nanos: fields.u32()? };
    let hash = ContentHash(fields.array()?);
    let path_bytes = fields.u32()?;
    let path = fields.rest();
    let valid = path_bytes <= MAX_STAMP_PATH_BYTES && u64::from(path_bytes) == path.len() as u64;
    valid.then_some(Stamp { length, modified, hash, path })
}

fn encode_stamp(
    canonical_bytes: &[u8],
    length: u64,
    modified: Modified,
    hash: ContentHash,
) -> Option<Vec<u8>> {
    let path_bytes =
        u32::try_from(canonical_bytes.len()).ok().filter(|&bytes| bytes <= MAX_STAMP_PATH_BYTES)?;
    let mut stamp =
        Vec::with_capacity(canonical_bytes.len().saturating_add(STAMP_FIXED_BYTES as usize));
    stamp.extend_from_slice(&STAMP_MAGIC);
    stamp.extend_from_slice(&STAMP_FORMAT_VERSION.to_le_bytes());
    stamp.extend_from_slice(&length.to_le_bytes());
    stamp.extend_from_slice(&modified.seconds.to_le_bytes());
    stamp.extend_from_slice(&modified.nanos.to_le_bytes());
    stamp.extend_from_slice(&hash.0);
    stamp.extend_from_slice(&path_bytes.to_le_bytes());
    stamp.extend_from_slice(canonical_bytes);
    Some(stamp)
}

#[cfg(test)]
mod tests {
    use std::{
        fs::OpenOptions,
        path::PathBuf,
        time::{Duration, SystemTime},
    };

    use super::*;
    use crate::cache::tests::TempDir;

    fn set_modified(path: &Path, time: SystemTime) {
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

    fn expected(bytes: &[u8]) -> ContentHash {
        ContentHash(*blake3::hash(bytes).as_bytes())
    }

    fn stamp_path(cache: &Cache, source: &Path) -> PathBuf {
        let canonical = paths::canonical(source).expect("canonicalizing failed");
        cache.sources.join(blake3::hash(canonical.as_os_str().as_encoded_bytes()).to_hex().as_str())
    }

    #[test]
    fn source_hash_matches_blake3() {
        let dir = TempDir::new();
        let cache = dir.cache();
        let source = dir.0.join("scene.gltf");
        let bytes: Vec<u8> = (0..3_000_000u32).map(|index| index.to_le_bytes()[0]).collect();
        fs::write(&source, &bytes).expect("writing the source failed");
        assert_eq!(cache.source_hash(&source).expect("hashing failed"), expected(&bytes));
    }

    #[test]
    fn source_unchanged_time_skips_hashing() {
        let dir = TempDir::new();
        let cache = dir.cache();
        let source = dir.0.join("scene.gltf");
        fs::write(&source, b"original").expect("writing the source failed");
        let first = cache.source_hash(&source).expect("hashing failed");
        let time = modified(&source);
        fs::write(&source, b"replaced").expect("rewriting the source failed");
        set_modified(&source, time);
        assert_eq!(cache.source_hash(&source).expect("hashing again failed"), first);
    }

    #[test]
    fn source_changed_time_rehashes() {
        let dir = TempDir::new();
        let cache = dir.cache();
        let source = dir.0.join("scene.gltf");
        fs::write(&source, b"original").expect("writing the source failed");
        let time = modified(&source);
        cache.source_hash(&source).expect("hashing failed");
        fs::write(&source, b"replaced").expect("rewriting the source failed");
        set_modified(&source, time + Duration::from_secs(5));
        assert_eq!(
            cache.source_hash(&source).expect("hashing again failed"),
            expected(b"replaced")
        );
    }

    #[test]
    fn source_same_content_new_time_keeps_hash() {
        let dir = TempDir::new();
        let cache = dir.cache();
        let source = dir.0.join("scene.gltf");
        fs::write(&source, b"original").expect("writing the source failed");
        let first = cache.source_hash(&source).expect("hashing failed");
        set_modified(&source, modified(&source) + Duration::from_secs(5));
        assert_eq!(cache.source_hash(&source).expect("hashing again failed"), first);
    }

    #[test]
    fn source_corrupt_stamp_is_rebuilt() {
        let dir = TempDir::new();
        let cache = dir.cache();
        let source = dir.0.join("scene.gltf");
        fs::write(&source, b"original").expect("writing the source failed");
        cache.source_hash(&source).expect("hashing failed");
        let stamp = stamp_path(&cache, &source);
        let valid = fs::read(&stamp).expect("reading the stamp failed");
        fs::write(&stamp, b"short").expect("damaging the stamp failed");
        assert_eq!(
            cache.source_hash(&source).expect("hashing again failed"),
            expected(b"original")
        );
        assert_eq!(fs::read(&stamp).expect("reading the rebuilt stamp failed"), valid);
    }
}
