use std::{
    collections::hash_map::Entry,
    ffi::OsStr,
    fs::{self, FileType},
    io,
    path::{Path, PathBuf},
};

use tracing::{info, warn};

use super::{Asset, AssetId, AssetRegistry, ImportSettings, PathSlot, Slot, meta};
use crate::project::Project;

const MAX_ASSETS: usize = 65_536;
const MAX_DEPTH: usize = 16;
const MODEL_EXTENSIONS: [&str; 2] = ["gltf", "glb"];
const SKY_EXTENSIONS: [&str; 2] = ["hdr", "exr"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AssetKind {
    Model,
    Sky,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetaPolicy {
    Create,
    ReadOnly,
}

struct Walk {
    files: Vec<PathBuf>,
    max_assets: usize,
    max_depth: usize,
    full: bool,
    too_deep: bool,
}

impl AssetRegistry {
    pub fn scan(project: &Project, policy: MetaPolicy) -> Self {
        Self::scan_limited(project.root(), policy, MAX_ASSETS, MAX_DEPTH)
    }

    fn scan_limited(root: &Path, policy: MetaPolicy, max_assets: usize, max_depth: usize) -> Self {
        let mut walk =
            Walk { files: Vec::new(), max_assets, max_depth, full: false, too_deep: false };
        walk.visit(root, 0);
        if walk.full {
            warn!(max_assets, "the project has more assets than the limit, so the rest have no ID");
        }
        if walk.too_deep {
            warn!(
                max_depth,
                "the project has folders deeper than the limit, so they weren't scanned"
            );
        }
        let mut registry = Self::default();
        let mut created = 0usize;
        for path in walk.files {
            created += usize::from(registry.add(path, policy));
        }
        info!(
            assets = registry.paths.len(),
            created,
            read_only = policy == MetaPolicy::ReadOnly,
            "scanned the project for assets"
        );
        registry
    }

    fn add(&mut self, path: PathBuf, policy: MetaPolicy) -> bool {
        let meta_path = meta::meta_path(&path);
        let (loaded, created) = match meta::read(&meta_path) {
            Ok(Some(file)) => (Ok(file), false),
            Ok(None) if policy == MetaPolicy::Create => (meta::create(&meta_path), true),
            Ok(None) => return false,
            Err(error) => (Err(error), false),
        };
        match loaded {
            Ok(file) => {
                self.register(path, file.id, file.import);
                created
            }
            Err(error) => {
                warn!(%error, "an asset has no ID");
                self.paths.insert(path, PathSlot::Unusable(error.to_string()));
                false
            }
        }
    }

    fn register(&mut self, path: PathBuf, id: AssetId, import: ImportSettings) {
        match self.assets.entry(id) {
            Entry::Vacant(slot) => {
                slot.insert(Slot::Unique(Asset { id, path: path.clone(), import }));
            }
            Entry::Occupied(mut slot) => {
                let first = match slot.get() {
                    Slot::Unique(existing) => existing.path.clone(),
                    Slot::Ambiguous { first, .. } => first.clone(),
                };
                warn!(
                    %id,
                    first = %first.display(),
                    second = %path.display(),
                    "two assets share an ID; delete the .meta file of the copy"
                );
                if let Slot::Unique(_) = slot.get() {
                    slot.insert(Slot::Ambiguous { first, second: path.clone() });
                }
            }
        }
        self.paths.insert(path, PathSlot::Id(id));
    }
}

impl Walk {
    fn visit(&mut self, dir: &Path, depth: usize) {
        let entries = match sorted_entries(dir) {
            Ok(entries) => entries,
            Err(error) => {
                warn!(path = %dir.display(), %error, "couldn't list a folder while scanning for assets");
                return;
            }
        };
        let mut folders = Vec::new();
        for (path, kind) in entries {
            if kind.is_dir() {
                folders.push(path);
            } else if kind.is_file() && is_referenceable(&path) {
                if self.files.len() == self.max_assets {
                    self.full = true;
                    return;
                }
                self.files.push(path);
            }
        }
        for folder in folders {
            if self.full {
                return;
            }
            if depth >= self.max_depth {
                self.too_deep = true;
                return;
            }
            self.visit(&folder, depth + 1);
        }
    }
}

fn sorted_entries(dir: &Path) -> io::Result<Vec<(PathBuf, FileType)>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        entries.push((entry.path(), entry.file_type()?));
    }
    entries.sort_by(|(left, _), (right, _)| left.file_name().cmp(&right.file_name()));
    Ok(entries)
}

pub(crate) fn asset_kind(path: &Path) -> Option<AssetKind> {
    let extension = path.extension().and_then(OsStr::to_str)?;
    let matches = |known: &[&str]| known.iter().any(|name| extension.eq_ignore_ascii_case(name));
    if matches(&MODEL_EXTENSIONS) {
        Some(AssetKind::Model)
    } else if matches(&SKY_EXTENSIONS) {
        Some(AssetKind::Sky)
    } else {
        None
    }
}

fn is_referenceable(path: &Path) -> bool {
    asset_kind(path).is_some()
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, ffi::OsString};

    use super::*;
    use crate::{paths, registry::RegistryError, test_dir::TempDir};

    fn touch(root: &Path, relative: &str) -> PathBuf {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("creating the folder failed");
        }
        fs::write(&path, b"data").expect("writing the file failed");
        paths::canonical(&path).expect("canonicalizing failed")
    }

    fn scan(dir: &TempDir, policy: MetaPolicy) -> AssetRegistry {
        AssetRegistry::scan(&dir.open_project(), policy)
    }

    fn asset_id(registry: &AssetRegistry, path: &Path) -> AssetId {
        registry.asset_at(path).expect("the asset has no ID").id
    }

    fn file_names(dir: &Path) -> Vec<OsString> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .expect("listing failed")
            .map(|entry| entry.expect("reading an entry failed").file_name())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn scan_gives_models_and_skies_stable_ids() {
        let dir = TempDir::new();
        let model = touch(&dir.0, "a.gltf");
        let glb = touch(&dir.0, "sub/b.GLB");
        let hdr = touch(&dir.0, "sky/c.hdr");
        let exr = touch(&dir.0, "sky/d.exr");
        let texture = touch(&dir.0, "e.png");
        let first = scan(&dir, MetaPolicy::Create);
        let ids: Vec<_> = [&model, &glb, &hdr, &exr].map(|path| asset_id(&first, path)).into();
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 4);
        assert!(matches!(first.asset_at(&texture), Err(RegistryError::Unregistered { .. })));
        assert!(!dir.0.join("e.png.meta").exists());
        for (path, id) in [&model, &glb, &hdr, &exr].into_iter().zip(&ids) {
            assert_eq!(first.asset(*id).expect("the ID was lost").path, *path);
        }
        let second = scan(&dir, MetaPolicy::Create);
        let again: Vec<_> = [&model, &glb, &hdr, &exr].map(|path| asset_id(&second, path)).into();
        assert_eq!(again, ids);
    }

    #[test]
    fn read_only_scan_writes_nothing_and_reads_existing_ids() {
        let dir = TempDir::new();
        let known = touch(&dir.0, "known.gltf");
        let unknown = touch(&dir.0, "unknown.gltf");
        fs::write(dir.0.join("known.gltf.meta"), "Id: 2a7c9e41-8b3d-4f6a-a1c5-d4e7f9b0c2a8\n")
            .expect("writing the .meta failed");
        let before = file_names(&dir.0);
        let registry = scan(&dir, MetaPolicy::ReadOnly);
        assert_eq!(asset_id(&registry, &known).to_string(), "2a7c9e41-8b3d-4f6a-a1c5-d4e7f9b0c2a8");
        assert!(matches!(registry.asset_at(&unknown), Err(RegistryError::Unregistered { .. })));
        let mut expected = before;
        expected.push(OsString::from("test.proj"));
        expected.sort();
        assert_eq!(file_names(&dir.0), expected);
    }

    #[test]
    fn damaged_meta_is_never_overwritten_and_other_assets_load() {
        let dir = TempDir::new();
        let damaged = touch(&dir.0, "damaged.gltf");
        let healthy = touch(&dir.0, "healthy.gltf");
        let contents = "Id: not-a-uuid\n";
        fs::write(dir.0.join("damaged.gltf.meta"), contents).expect("writing the .meta failed");
        let registry = scan(&dir, MetaPolicy::Create);
        let error = registry.asset_at(&damaged).expect_err("a damaged .meta gave an ID");
        assert!(
            matches!(&error, RegistryError::Unusable { reason, .. } if reason.contains("damaged.gltf.meta")),
            "{error:?}"
        );
        assert_eq!(
            fs::read_to_string(dir.0.join("damaged.gltf.meta")).expect("reading failed"),
            contents
        );
        asset_id(&registry, &healthy);
    }

    #[test]
    fn unreadable_meta_leaves_the_asset_without_an_id_and_the_scan_continues() {
        let dir = TempDir::new();
        let blocked = touch(&dir.0, "blocked.gltf");
        let healthy = touch(&dir.0, "healthy.gltf");
        fs::create_dir(dir.0.join("blocked.gltf.meta")).expect("creating the folder failed");
        let registry = scan(&dir, MetaPolicy::Create);
        assert!(matches!(registry.asset_at(&blocked), Err(RegistryError::Unusable { .. })));
        asset_id(&registry, &healthy);
    }

    #[test]
    fn copied_asset_with_its_meta_makes_the_id_ambiguous() {
        let dir = TempDir::new();
        let original = touch(&dir.0, "a/model.gltf");
        let other = touch(&dir.0, "other.gltf");
        let first = scan(&dir, MetaPolicy::Create);
        let id = asset_id(&first, &original);
        let copy = touch(&dir.0, "b/model.gltf");
        fs::copy(dir.0.join("a/model.gltf.meta"), dir.0.join("b/model.gltf.meta"))
            .expect("copying the .meta failed");
        let registry = scan(&dir, MetaPolicy::Create);
        for path in [&original, &copy] {
            let error = registry.asset_at(path).expect_err("an ambiguous ID resolved");
            let message = error.to_string();
            assert!(matches!(error, RegistryError::Ambiguous { .. }), "{message}");
            assert!(message.contains(&copy.display().to_string()), "{message}");
            assert!(message.contains(&original.display().to_string()), "{message}");
        }
        assert!(matches!(registry.asset(id), Err(RegistryError::Ambiguous { .. })));
        asset_id(&registry, &other);

        fs::remove_file(dir.0.join("b/model.gltf.meta")).expect("removing the .meta failed");
        let repaired = scan(&dir, MetaPolicy::Create);
        assert_eq!(asset_id(&repaired, &original), id);
        assert_ne!(asset_id(&repaired, &copy), id);
    }

    #[test]
    fn moving_an_asset_with_its_meta_keeps_its_id() {
        let dir = TempDir::new();
        let before = touch(&dir.0, "model.gltf");
        let id = asset_id(&scan(&dir, MetaPolicy::Create), &before);
        fs::create_dir(dir.0.join("moved")).expect("creating the folder failed");
        for name in ["model.gltf", "model.gltf.meta"] {
            fs::rename(dir.0.join(name), dir.0.join("moved").join(name)).expect("moving failed");
        }
        let after =
            paths::canonical(&dir.0.join("moved/model.gltf")).expect("canonicalizing failed");
        let registry = scan(&dir, MetaPolicy::Create);
        assert_eq!(registry.asset(id).expect("the ID was lost").path, after);
        assert!(matches!(registry.asset_at(&before), Err(RegistryError::Unregistered { .. })));
    }

    #[test]
    fn moving_an_asset_without_its_meta_gives_it_a_new_id() {
        let dir = TempDir::new();
        let before = touch(&dir.0, "model.gltf");
        let id = asset_id(&scan(&dir, MetaPolicy::Create), &before);
        fs::create_dir(dir.0.join("moved")).expect("creating the folder failed");
        fs::rename(dir.0.join("model.gltf"), dir.0.join("moved/model.gltf"))
            .expect("moving failed");
        let after =
            paths::canonical(&dir.0.join("moved/model.gltf")).expect("canonicalizing failed");
        let registry = scan(&dir, MetaPolicy::Create);
        assert!(matches!(registry.asset(id), Err(RegistryError::UnknownId { .. })));
        assert_ne!(asset_id(&registry, &after), id);
    }

    #[test]
    fn scan_stops_at_the_asset_limit_in_a_stable_order() {
        let dir = TempDir::new();
        let paths: Vec<_> = (0..5).map(|index| touch(&dir.0, &format!("m{index}.gltf"))).collect();
        let registry = AssetRegistry::scan_limited(
            &paths::canonical(&dir.0).expect("canonicalizing failed"),
            MetaPolicy::Create,
            3,
            MAX_DEPTH,
        );
        let known: Vec<bool> = paths.iter().map(|path| registry.asset_at(path).is_ok()).collect();
        assert_eq!(known, [true, true, true, false, false]);
    }

    #[test]
    fn scan_skips_folders_past_the_depth_limit() {
        let dir = TempDir::new();
        let shallow = touch(&dir.0, "a/b/m.gltf");
        let deep = touch(&dir.0, "a/b/c/m.gltf");
        let registry = AssetRegistry::scan_limited(
            &paths::canonical(&dir.0).expect("canonicalizing failed"),
            MetaPolicy::Create,
            MAX_ASSETS,
            2,
        );
        asset_id(&registry, &shallow);
        assert!(matches!(registry.asset_at(&deep), Err(RegistryError::Unregistered { .. })));
    }
}
