mod mesh;
mod sculpt;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque, btree_map},
    mem,
    ops::Bound::{Excluded, Unbounded},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use assets::{
    Content, Failure, Kind, MAX_TEXTURE_EDGE, MaterialDescription, Priority, Request, Resource, Status, TextureHandle, TextureRef,
    TextureSize,
    mesh::{LodGeometry, MeshLod},
};
use math::DVec3;
use utils::AssetId;
use uuid::Uuid;
use world::{Entity, FaceAppearance, Region, SculptFlags, SculptType};

pub(in crate::scene) use self::{
    mesh::MeshPublication,
    sculpt::{SculptCompletion, SculptJob},
};
use self::{
    mesh::{MeshAssets, MeshResolution},
    sculpt::{SculptAssets, SculptResolution},
};
use crate::{
    material::{self, AssetState, FaceMaterial, FaceParams, Resolution},
    scene::{
        Budget, Camera, Detail, DrawnMeshKey, Geometry, MAX_OBJECTS, MeshJob, Object, Placement, SculptMeshKey, budget::Lease,
        model::Mirror, planning::Work,
    },
};

const MAX_TARGETS: usize = MAX_OBJECTS;
const FACE_METADATA_BYTES: usize = 512;
const METADATA_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct AssetTicket(u64);

impl AssetTicket {
    pub(in crate::scene) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1)).expect("asset tickets exhausted"))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AssetRequest {
    pub ticket: AssetTicket,
    pub region: Region,
    pub request: Request,
    pub priority: Priority,
    pub importance: u16,
}

#[derive(Debug)]
pub enum AssetChange {
    Request(AssetRequest),
    Release(AssetTicket),
    UpdateImportance { ticket: AssetTicket, importance: u16 },
    UpdatePriority { ticket: AssetTicket, priority: Priority },
    UpdateSize { ticket: AssetTicket, size: TextureSize },
}

#[derive(Clone)]
pub(in crate::scene) struct Materials(Arc<Retained>);

impl Materials {
    pub(in crate::scene) fn faces(&self) -> &[FaceMaterial] {
        &self.0.faces
    }
}

struct Retained {
    faces: Vec<FaceMaterial>,
    _lease: Lease,
}

#[derive(Clone)]
pub(in crate::scene) struct MaterialChange {
    pub(in crate::scene) source: Object,
    pub(in crate::scene) materials: Option<Materials>,
    pub(in crate::scene) mesh: MeshPublication,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct AssetKey {
    region: Region,
    resource: Resource,
    unit: AssetUnit,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum AssetUnit {
    Whole,
    MeshHeader,
    MeshLod(MeshLod),
}

struct Entry {
    ticket: AssetTicket,
    request: Request,
    users: HashMap<AssetUser, UserDemand>,
    extrema: DemandExtrema,
    size: TextureSize,
    priority: Priority,
    importance: u16,
    status: Option<Status>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct UserDemand {
    size: TextureSize,
    priority: Priority,
    importance: u16,
}

#[derive(Default)]
struct DemandExtrema {
    sizes: BTreeMap<TextureSize, usize>,
    priorities: BTreeMap<Priority, usize>,
    importances: BTreeMap<u16, usize>,
    #[cfg(test)]
    work: usize,
}

impl DemandExtrema {
    fn add(&mut self, demand: UserDemand) {
        increment(&mut self.sizes, demand.size);
        increment(&mut self.priorities, demand.priority);
        increment(&mut self.importances, demand.importance);
        #[cfg(test)]
        {
            self.work += 3;
        }
    }

    fn remove(&mut self, demand: UserDemand) {
        decrement(&mut self.sizes, demand.size);
        decrement(&mut self.priorities, demand.priority);
        decrement(&mut self.importances, demand.importance);
        #[cfg(test)]
        {
            self.work += 3;
        }
    }

    fn maxima(&self) -> Option<UserDemand> {
        Some(UserDemand {
            size: *self.sizes.last_key_value()?.0,
            priority: *self.priorities.last_key_value()?.0,
            importance: *self.importances.last_key_value()?.0,
        })
    }
}

struct ObjectDemand {
    id: Uuid,
    keys: HashSet<AssetKey>,
    faces: usize,
    size: TextureSize,
    asset: Option<AssetId>,
    priority: Priority,
    distance: f64,
    lease: Lease,
}

struct Displaceable {
    order: Vec<(u64, Uuid, Entity, usize)>,
    faces: usize,
}

impl Displaceable {
    fn new(targets: &HashMap<Entity, ObjectDemand>) -> Self {
        let mut order: Vec<_> = targets
            .iter()
            .filter(|(_, target)| target.priority == Priority::Background)
            .map(|(entity, target)| (target.distance.to_bits(), target.id, *entity, target.faces))
            .collect();
        order.sort_unstable_by_key(|(distance, id, ..)| (*distance, *id));
        let faces = order.iter().map(|(.., faces)| faces).sum();
        Self { order, faces }
    }
}

struct RejectedObject {
    id: Uuid,
    entity: Entity,
    faces: usize,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::scene) enum AssetUser {
    Object(Entity),
    Terrain(Region),
}

struct TerrainDemand {
    textures: [Uuid; 4],
    keys: HashSet<AssetKey>,
    size: TextureSize,
    priority: Priority,
}

pub(in crate::scene) struct AssetDemand {
    budget: Budget,
    metadata: Option<Lease>,
    camera: Option<Camera>,
    scan: bool,
    rescan: bool,
    deferred: bool,
    cursor: Option<Uuid>,
    dirty: BTreeMap<Uuid, Entity>,
    entries: HashMap<AssetKey, Entry>,
    meshes: MeshAssets,
    sculpts: SculptAssets,
    tickets: HashMap<AssetTicket, AssetKey>,
    targets: HashMap<Entity, ObjectDemand>,
    rejected: VecDeque<RejectedObject>,
    rejected_entities: HashSet<Entity>,
    mesh_budget_omitted: HashSet<Entity>,
    rejected_scan_remaining: usize,
    displaceable: Option<Displaceable>,
    displaced: Vec<Entity>,
    terrain_targets: HashMap<Region, TerrainDemand>,
    dirty_terrain: BTreeSet<Region>,
    terrain_changes: BTreeSet<Region>,
    terrain_rescan: bool,
    events: VecDeque<AssetChange>,
}

impl AssetDemand {
    pub(in crate::scene) fn new(budget: Budget) -> Self {
        Self {
            budget,
            metadata: None,
            camera: None,
            scan: false,
            rescan: false,
            deferred: false,
            cursor: None,
            dirty: BTreeMap::new(),
            entries: HashMap::new(),
            meshes: MeshAssets::default(),
            sculpts: SculptAssets::default(),
            tickets: HashMap::new(),
            targets: HashMap::new(),
            rejected: VecDeque::new(),
            rejected_entities: HashSet::new(),
            mesh_budget_omitted: HashSet::new(),
            rejected_scan_remaining: 0,
            displaceable: None,
            displaced: Vec::new(),
            terrain_targets: HashMap::new(),
            dirty_terrain: BTreeSet::new(),
            terrain_changes: BTreeSet::new(),
            terrain_rescan: false,
            events: VecDeque::new(),
        }
    }

    pub(in crate::scene) fn set_camera(&mut self, camera: Camera) {
        if self.camera != Some(camera) {
            self.camera = Some(camera);
            self.rescan = true;
            self.terrain_rescan = true;
        }
    }

    pub(in crate::scene) fn invalidate(&mut self, object: &Object) {
        if self.dirty.len() < MAX_OBJECTS {
            self.dirty.insert(object.detail().summary.id, object.detail().summary.entity);
        }
    }

    pub(in crate::scene) fn invalidate_all(&mut self) {
        self.rescan = true;
    }

    pub(in crate::scene) fn invalidate_region(&mut self, region: Region) {
        self.dirty_terrain.insert(region);
    }

    pub(in crate::scene) fn event(&mut self) -> Option<AssetChange> {
        self.events.pop_front()
    }

    pub(in crate::scene) fn take_terrain_changes(&mut self) -> Vec<Region> {
        mem::take(&mut self.terrain_changes).into_iter().collect()
    }

    pub(in crate::scene) fn terrain_textures(&self, region: Region) -> [Option<TextureHandle>; 4] {
        let Some(target) = self.terrain_targets.get(&region) else { return [None, None, None, None] };
        target.textures.map(|texture| {
            let key = AssetKey { region, resource: Resource { id: AssetId::new(texture), kind: Kind::Texture }, unit: AssetUnit::Whole };
            self.entries.get(&key).and_then(|entry| entry.status.as_ref()).and_then(Status::content).and_then(|content| match content {
                Content::Texture(texture) => Some(texture.clone()),
                _ => None,
            })
        })
    }

    pub(in crate::scene) fn has_work(&self) -> bool {
        self.camera.is_some()
            && (self.scan
                || self.rescan
                || !self.dirty.is_empty()
                || !self.dirty_terrain.is_empty()
                || self.terrain_rescan
                || self.rejected_scan_remaining > 0)
    }

    pub(in crate::scene) fn retry_admission(&mut self) -> bool {
        if self.deferred {
            self.deferred = false;
            self.rescan = true;
            true
        } else if self.rejected_scan_remaining == 0 && self.rejected.iter().any(|rejected| self.can_admit_rejected(rejected)) {
            self.mark_rejected_for_retry();
            true
        } else {
            false
        }
    }

    pub(in crate::scene) fn complete(&mut self, ticket: AssetTicket, mut status: Status) -> Vec<AssetUser> {
        let Some(key) = self.tickets.get(&ticket).copied() else { return Vec::new() };
        let mut content_update = None;
        if let Status::Ready(content) | Status::Refining(content) | Status::RefinementFailed { content, .. } = &status {
            let valid = match (key.unit, key.resource.kind, content) {
                (AssetUnit::Whole, Kind::Texture, Content::Texture(texture)) => texture.asset() == key.resource.id,
                (AssetUnit::Whole, Kind::LegacyMaterial, Content::Material(material)) => {
                    matches!(**material, MaterialDescription::Legacy(_))
                }
                (AssetUnit::Whole, Kind::PbrMaterial, Content::Material(material)) => matches!(**material, MaterialDescription::Pbr(_)),
                (AssetUnit::MeshHeader, Kind::Mesh, Content::MeshHeader(_)) => true,
                (AssetUnit::MeshLod(lod), Kind::Mesh, Content::Mesh(mesh)) => {
                    mesh.lod() == lod
                        && match mesh.geometry() {
                            LodGeometry::Geometry(mesh) => mesh.faces().len() <= 8,
                            LodGeometry::Empty { face_count } => usize::from(*face_count) <= 8,
                        }
                }
                _ => false,
            };
            if !valid {
                status = Status::Failed { failure: Failure::Malformed, retry_at: None };
            } else {
                content_update = Some(content.clone());
            }
        }
        let users = {
            let Some(entry) = self.entries.get_mut(&key) else { return Vec::new() };
            entry.status = Some(status.retaining(entry.status.as_ref().and_then(Status::content)));
            entry.users.keys().copied().collect::<Vec<_>>()
        };
        self.terrain_changes.extend(users.iter().filter_map(|user| match user {
            AssetUser::Terrain(region) => Some(*region),
            AssetUser::Object(_) => None,
        }));
        let mesh_users = match (key.unit, content_update) {
            (AssetUnit::MeshHeader, Some(Content::MeshHeader(header))) => {
                if self.meshes.set_header(key.resource.id, header) {
                    self.meshes.users(key.resource.id).into_iter().map(AssetUser::Object).collect()
                } else {
                    Vec::new()
                }
            }
            (AssetUnit::MeshLod(_), Some(Content::Mesh(mesh))) => {
                let update = self.meshes.set_lod(key.resource.id, mesh, &self.budget);
                self.deferred |= update.deferred;
                if update.changed || update.deferred {
                    self.meshes.users(key.resource.id).into_iter().map(AssetUser::Object).collect()
                } else {
                    Vec::new()
                }
            }
            (AssetUnit::MeshHeader | AssetUnit::MeshLod(_), None) => {
                self.meshes.users(key.resource.id).into_iter().map(AssetUser::Object).collect()
            }
            _ => Vec::new(),
        };
        if matches!(key.unit, AssetUnit::MeshHeader | AssetUnit::MeshLod(_)) { mesh_users } else { users }
    }

    pub(in crate::scene) fn mesh_budget_omitted(&self) -> usize {
        self.mesh_budget_omitted.len()
    }

    pub(in crate::scene) fn start_sculpt(&mut self) -> Option<MeshJob> {
        self.sculpts.start(&self.budget).map(|job| MeshJob(Work::Sculpt(job)))
    }

    pub(in crate::scene) fn complete_sculpt(&mut self, completion: SculptCompletion) -> Vec<Entity> {
        self.sculpts.complete(completion)
    }

    pub(in crate::scene) fn waiting_sculpt(&self) -> bool {
        self.sculpts.waiting()
    }

    pub(in crate::scene) fn remove(&mut self, entity: Entity) {
        if self.rejected_entities.remove(&entity) {
            self.mark_rejected_for_retry();
        }
        self.drop_target(entity);
    }

    fn drop_target(&mut self, entity: Entity) {
        self.mesh_budget_omitted.remove(&entity);
        self.sculpts.remove_entity(entity);
        if let Some(target) = self.targets.remove(&entity) {
            self.rescan = true;
            self.mark_rejected_for_retry();
            if let Some(asset) = target.asset {
                self.meshes.remove_user(asset, entity);
            }
            for key in target.keys {
                self.release(AssetUser::Object(entity), key);
            }
        }
    }

    pub(in crate::scene) fn remove_region(&mut self, region: Region) {
        self.dirty_terrain.remove(&region);
        self.terrain_changes.remove(&region);
        if let Some(target) = self.terrain_targets.remove(&region) {
            for key in target.keys {
                self.release(AssetUser::Terrain(region), key);
            }
        }
    }

    fn release(&mut self, user: AssetUser, key: AssetKey) {
        self.remove_user(user, key);
        if self.entries.get(&key).is_some_and(|entry| entry.users.is_empty()) {
            let entry = self.entries.remove(&key).expect("entry exists");
            if self.tickets.remove(&entry.ticket).is_some() {
                self.events.push_back(AssetChange::Release(entry.ticket));
            }
        }
        self.refresh(key);
    }

    fn remove_user(&mut self, user: AssetUser, key: AssetKey) {
        if let Some(entry) = self.entries.get_mut(&key) {
            remove_entry_user(entry, user);
        }
    }

    fn queue_rejected(&mut self, id: Uuid, entity: Entity, faces: usize) {
        if self.rejected_entities.contains(&entity) || self.rejected.len() >= MAX_OBJECTS {
            return;
        }
        let rejected = RejectedObject { id, entity, faces };
        self.rejected_entities.insert(entity);
        self.rejected.push_back(rejected);
        if self.can_admit_rejected(self.rejected.back().expect("rejected object was inserted")) {
            self.rejected_scan_remaining = self.rejected.len();
        }
    }

    fn can_admit_rejected(&self, rejected: &RejectedObject) -> bool {
        self.targets.len() < MAX_TARGETS
            && rejected
                .faces
                .checked_mul(FACE_METADATA_BYTES)
                .and_then(|bytes| self.budget.charged_bytes().checked_add(bytes))
                .is_some_and(|total| total <= self.budget.memory_bytes())
    }

    fn mark_rejected_for_retry(&mut self) {
        self.rejected_scan_remaining = self.rejected.len();
    }

    fn displace(&mut self, entity: Entity, faces: usize, target: bool) -> bool {
        let mut pool = self.displaceable.take().unwrap_or_else(|| Displaceable::new(&self.targets));
        let own = self.targets.get(&entity).filter(|own| own.priority == Priority::Background).map_or(0, |own| own.faces);
        let room = pool.faces.saturating_sub(own) >= faces && (!target || !pool.order.is_empty());
        let mut freed = 0;
        let mut slot = !target;
        while room && (freed < faces || !slot) {
            let Some((_, id, candidate, listed)) = pool.order.pop() else { break };
            pool.faces = pool.faces.saturating_sub(listed);
            let Some(displaced) = self.targets.get(&candidate).filter(|displaced| displaced.priority == Priority::Background) else {
                continue;
            };
            if candidate == entity || (displaced.faces == 0 && slot) {
                continue;
            }
            let count = displaced.faces;
            freed += count;
            slot = true;
            self.drop_target(candidate);
            self.queue_rejected(id, candidate, count);
            self.displaced.push(candidate);
        }
        self.displaceable = Some(pool);
        freed >= faces && slot
    }

    fn refresh(&mut self, key: AssetKey) {
        let Some(entry) = self.entries.get_mut(&key) else { return };
        let Some(maxima) = entry.extrema.maxima() else { return };
        let size = maxima.size;
        let priority = maxima.priority;
        let importance = maxima.importance;
        let size_changed = key.unit == AssetUnit::Whole && key.resource.kind == Kind::Texture && entry.size != size;
        let priority_changed = entry.priority != priority;
        let importance_changed = entry.importance != importance;
        if size_changed {
            entry.size = size;
            entry.request = request_with_size(entry.request, size);
            self.events.push_back(AssetChange::UpdateSize { ticket: entry.ticket, size });
        }
        if priority_changed {
            entry.priority = priority;
            self.events.push_back(AssetChange::UpdatePriority { ticket: entry.ticket, priority });
        }
        if importance_changed {
            entry.importance = importance;
            self.events.push_back(AssetChange::UpdateImportance { ticket: entry.ticket, importance });
        }
    }

    fn resolve_terrain(&mut self, camera: Camera, mirror: &Mirror, region: Region) {
        let Some(data) = mirror.regions.get(&region) else {
            self.remove_region(region);
            return;
        };
        let Some(settings) = data.summary().terrain_settings else {
            self.remove_region(region);
            return;
        };
        let textures = *settings.detail_textures();
        let previous = self.terrain_targets.get(&region).map(|target| target.size);
        let background_size = previous.unwrap_or(TextureSize::new(128));
        let (size, priority) = data.summary().info.resolved_origin().map_or((background_size, Priority::Background), |origin| {
            let center = origin + DVec3::new(128.0, 128.0, 0.0);
            let priority = if camera.importance(center, 181.0).is_some() { Priority::Visible } else { Priority::Background };
            let size = if priority == Priority::Visible {
                let position = camera.position();
                let closest =
                    DVec3::new(position.x.clamp(origin.x, origin.x + 256.0), position.y.clamp(origin.y, origin.y + 256.0), origin.z);
                camera.texture_size(closest, 16.0, previous)
            } else {
                background_size
            };
            (size, priority)
        });
        if self
            .terrain_targets
            .get(&region)
            .is_some_and(|target| target.textures == textures && target.size == size && target.priority == priority)
        {
            return;
        }
        let user = AssetUser::Terrain(region);
        if let Some(target) = self.terrain_targets.get(&region) {
            for key in &target.keys {
                if let Some(entry) = self.entries.get_mut(key) {
                    remove_entry_user(entry, user);
                }
            }
        }
        let mut keys = HashSet::new();
        for id in textures {
            self.register(user, region, Request::Texture { id: AssetId::new(id), size }, size, priority, 0, &mut keys);
        }
        let old = self.terrain_targets.remove(&region);
        if let Some(old) = &old {
            for key in old.keys.difference(&keys) {
                self.release(user, *key);
            }
        }
        for key in &keys {
            self.refresh(*key);
        }
        let changed = old.as_ref().is_none_or(|old| old.textures != textures);
        self.terrain_targets.insert(region, TerrainDemand { textures, keys, size, priority });
        if changed {
            self.terrain_changes.insert(region);
        }
    }

    pub(in crate::scene) fn reset(&mut self) {
        for ticket in self.tickets.keys() {
            self.events.push_back(AssetChange::Release(*ticket));
        }
        self.entries.clear();
        self.meshes.clear();
        self.mesh_budget_omitted.clear();
        self.sculpts.clear();
        self.tickets.clear();
        self.targets.clear();
        self.rejected.clear();
        self.rejected_entities.clear();
        self.rejected_scan_remaining = 0;
        self.displaceable = None;
        self.displaced.clear();
        self.terrain_targets.clear();
        self.dirty_terrain.clear();
        self.terrain_changes.clear();
        self.terrain_rescan = false;
        self.dirty.clear();
        self.scan = self.camera.is_some();
        self.rescan = false;
        self.deferred = false;
        self.cursor = None;
    }

    pub(in crate::scene) fn step(&mut self, mirror: &Mirror, identities: &BTreeMap<Uuid, Entity>) -> Vec<MaterialChange> {
        let Some(camera) = self.camera else { return Vec::new() };
        if self.terrain_rescan {
            self.dirty_terrain.extend(mirror.regions.keys().copied());
            self.terrain_rescan = false;
        }
        if let Some(region) = self.dirty_terrain.pop_first() {
            self.resolve_terrain(camera, mirror, region);
        }
        if !self.scan && self.rescan {
            self.scan = true;
            self.rescan = false;
            self.cursor = None;
        }
        if self.metadata.is_none() {
            self.metadata = self.budget.reserve(METADATA_BYTES);
            if self.metadata.is_none() {
                self.deferred = true;
                self.scan = false;
                self.dirty.clear();
                return Vec::new();
            }
        }
        for _ in 0..self.rejected_scan_remaining.min(128) {
            let Some(rejected) = self.rejected.pop_front() else { break };
            self.rejected_scan_remaining = self.rejected_scan_remaining.saturating_sub(1);
            if !self.rejected_entities.contains(&rejected.entity) {
                continue;
            }
            if self.can_admit_rejected(&rejected) {
                self.rejected_entities.remove(&rejected.entity);
                self.dirty.insert(rejected.id, rejected.entity);
            } else {
                self.rejected.push_back(rejected);
            }
        }
        self.displaceable = None;
        let mut changes = Vec::new();
        let mut prefer_scan = true;
        let mut entries = identities.range((self.cursor.map_or(Unbounded, Excluded), Unbounded));
        let mut processed = 0;
        while processed < 128 {
            let has_dirty = !self.dirty.is_empty();
            let take_scan = match (has_dirty, self.scan) {
                (true, true) => {
                    let take_scan = prefer_scan;
                    prefer_scan = !prefer_scan;
                    take_scan
                }
                (true, false) => false,
                (false, true) => true,
                (false, false) => break,
            };
            let entity = if take_scan {
                let Some((id, entity)) = entries.next() else {
                    self.scan = false;
                    continue;
                };
                self.cursor = Some(*id);
                if self.dirty.get(id) == Some(entity) {
                    self.dirty.remove(id);
                }
                *entity
            } else if let Some((_, entity)) = self.dirty.pop_first() {
                entity
            } else {
                continue;
            };
            processed += 1;
            if self.displaced.contains(&entity) {
                continue;
            }
            if let Some(object) = mirror.objects.get(&entity) {
                if !mirror.object_visible(entity) {
                    self.drop_target(entity);
                    if object.materials().is_some() || object.mesh().is_some() {
                        changes.push(MaterialChange { source: object.clone(), materials: None, mesh: MeshPublication::Clear });
                    }
                } else if let Some(change) = self.resolve_object_materials(camera, object) {
                    changes.push(change);
                }
            }
        }
        for entity in self.displaced.drain(..) {
            if let Some(object) = mirror.objects.get(&entity)
                && (object.materials().is_some()
                    || object.mesh().is_some()
                    || changes.iter().any(|change| change.source.detail().summary.entity == entity))
            {
                let mesh = match object.geometry() {
                    Geometry::Mesh(_) | Geometry::Sculpt { .. } => MeshPublication::Clear,
                    _ => MeshPublication::Keep,
                };
                changes.push(MaterialChange { source: object.clone(), materials: None, mesh });
            }
        }
        changes
    }

    fn resolve_object_materials(&mut self, camera: Camera, object: &Object) -> Option<MaterialChange> {
        let entity = object.detail().summary.entity;
        let (previous_faces, previous_size, previous_asset, previous_keys) =
            self.targets.get(&entity).map_or((0, None, None, Vec::new()), |target| {
                (target.faces, Some(target.size), target.asset, target.keys.iter().copied().collect())
            });
        let previous_texture_sizes: HashMap<_, _> = previous_keys
            .iter()
            .filter_map(|key| {
                if key.unit != AssetUnit::Whole || key.resource.kind != Kind::Texture {
                    return None;
                }
                self.entries.get(key)?.users.get(&AssetUser::Object(entity)).map(|demand| (key.resource.id, demand.size))
            })
            .collect();
        let (mesh_asset, sculpt) = match object.geometry() {
            Geometry::Mesh(asset) => (Some(asset), None),
            Geometry::Sculpt { asset_id, sculpt_type, flags } => (None, Some((asset_id, sculpt_type, flags))),
            _ => (None, None),
        };
        if sculpt.is_none() {
            self.sculpts.remove_entity(entity);
        }
        let (interested, importance) = match (mesh_asset, object.placement()) {
            (Some(_), Placement::Ready(transform)) => {
                camera.mesh_importance(transform.pose.position, transform.scale).map_or((false, 0), |importance| (true, importance))
            }
            (None, Placement::Ready(transform)) => {
                (camera.importance(transform.pose.position, 3.0 * transform.scale.as_dvec3().abs().max_element()).is_some(), 0)
            }
            _ => (false, 0),
        };
        let mut tracked_asset = previous_asset.filter(|asset| Some(*asset) == mesh_asset);
        if previous_asset != mesh_asset
            && let Some(asset) = previous_asset
        {
            self.meshes.remove_user(asset, entity);
        }
        if let Some(asset) = mesh_asset
            && tracked_asset.is_none()
        {
            if self.meshes.add_user(asset, entity) {
                tracked_asset = Some(asset);
            } else {
                self.deferred = true;
            }
        }
        let priority = if interested { Priority::Visible } else { Priority::Background };
        let region = object.detail().summary.address.region();
        let size = match object.placement() {
            _ if priority == Priority::Background => previous_size.unwrap_or(TextureSize::new(32)),
            Placement::Ready(transform) => camera.texture_size(transform.pose.position, transform.scale.as_dvec3().length(), previous_size),
            _ => TextureSize::new(32),
        };
        let mut keys = HashSet::new();
        for key in previous_keys {
            self.remove_user(AssetUser::Object(entity), key);
        }
        let mesh_resolution = if let (Some(asset), Some(tracked_asset)) = (mesh_asset, tracked_asset) {
            Some(self.resolve_mesh(camera, object, asset, tracked_asset, size, priority, importance, &mut keys))
        } else if let Some((asset_id, sculpt_type, flags)) = sculpt {
            Some(self.resolve_sculpt(camera, object, asset_id, sculpt_type, flags, priority, &mut keys))
        } else {
            mesh_asset.map(|_| MeshResolution::Failed)
        };
        let publication = mesh::publication(object, mesh_asset.is_some() || sculpt.is_some(), mesh_resolution);
        let slots = mesh::material_slots(object, mesh_asset.is_some(), publication.mesh.as_ref(), priority);
        let count = slots.len();
        let previous_target_faces = self.targets.get(&entity).map(|target| target.faces);
        let (old_keys, lease) = if previous_target_faces.is_some_and(|faces| faces >= count) {
            let mut old = self.targets.remove(&entity).expect("target exists");
            if let Some(surplus) = old.faces.checked_sub(count).and_then(|diff| diff.checked_mul(FACE_METADATA_BYTES))
                && surplus > 0
            {
                drop(old.lease.split(surplus));
            }
            (Some(old.keys), old.lease)
        } else {
            let added = count.saturating_sub(previous_target_faces.unwrap_or(0));
            let lease_bytes = added.checked_mul(FACE_METADATA_BYTES);
            let target = previous_target_faces.is_none() && self.targets.len() == MAX_TARGETS;
            let lease = if target { None } else { lease_bytes.and_then(|bytes| self.budget.reserve(bytes)) };
            let lease = match lease {
                Some(lease) => Some(lease),
                None if priority == Priority::Visible => lease_bytes.and_then(|bytes| {
                    let free = self.budget.memory_bytes().saturating_sub(self.budget.charged_bytes());
                    let missing = bytes.saturating_sub(free).div_ceil(FACE_METADATA_BYTES);
                    self.displace(entity, missing, target).then(|| self.budget.reserve(bytes)).flatten()
                }),
                None => None,
            };
            let Some(lease) = lease else {
                for key in keys.drain() {
                    self.release(AssetUser::Object(entity), key);
                }
                if tracked_asset != previous_asset
                    && let Some(asset) = tracked_asset
                {
                    self.meshes.remove_user(asset, entity);
                }
                self.drop_target(entity);
                self.queue_rejected(object.detail().summary.id, entity, count);
                let keep_mesh = priority == Priority::Visible && mesh_asset.is_some() && object.mesh_matches_geometry();
                if mesh_asset.is_some() && !keep_mesh {
                    self.mesh_budget_omitted.insert(entity);
                } else {
                    self.mesh_budget_omitted.remove(&entity);
                }
                return (object.materials().is_some() || (object.mesh().is_some() && !keep_mesh)).then(|| MaterialChange {
                    source: object.clone(),
                    materials: None,
                    mesh: if mesh_asset.is_some() && !keep_mesh { MeshPublication::Clear } else { MeshPublication::Keep },
                });
            };
            match self.targets.remove(&entity) {
                Some(mut old) => {
                    old.lease.merge(lease);
                    (Some(old.keys), old.lease)
                }
                None => (None, lease),
            }
        };
        let mut faces = Vec::with_capacity(count);
        for slot in slots {
            faces.push(self.face(object, region, slot, size, &previous_texture_sizes, priority, &mut keys));
        }
        if count < previous_faces {
            self.mark_rejected_for_retry();
        }
        if let Some(old_keys) = old_keys {
            for key in old_keys.difference(&keys) {
                self.release(AssetUser::Object(entity), *key);
            }
        }
        for key in &keys {
            self.refresh(*key);
        }
        let distance = match object.placement() {
            Placement::Ready(transform) => transform.pose.position.distance(camera.position()),
            _ => f64::INFINITY,
        };
        self.targets.insert(
            entity,
            ObjectDemand { id: object.detail().summary.id, keys, faces: count, size, asset: tracked_asset, priority, distance, lease },
        );
        let mesh_changed = !matches!(&publication.publication, MeshPublication::Keep);
        let materials_unchanged = object.materials().is_some_and(|old| old == faces) || object.materials().is_none() && faces.is_empty();
        if !mesh_changed && materials_unchanged {
            return None;
        }
        let materials = if faces.is_empty() {
            None
        } else {
            let bytes = size_of::<Retained>() + faces.capacity() * size_of::<FaceMaterial>() + 32;
            let materials = self.budget.reserve(bytes).map(|lease| Materials(Arc::new(Retained { faces, _lease: lease })));
            self.deferred |= materials.is_none();
            materials
        };
        Some(MaterialChange { source: object.clone(), materials, mesh: publication.publication })
    }

    fn resolve_mesh(
        &mut self,
        camera: Camera,
        object: &Object,
        asset: AssetId,
        tracked_asset: AssetId,
        size: TextureSize,
        priority: Priority,
        importance: u16,
        keys: &mut HashSet<AssetKey>,
    ) -> MeshResolution {
        if asset != tracked_asset {
            return MeshResolution::Failed;
        }
        let current = object.mesh().and_then(|(key, _)| match key {
            DrawnMeshKey::Asset { asset: current, lod } if current == asset => Some(lod),
            _ => None,
        });
        let previous_desired = self.meshes.previous_desired(asset, object.detail().summary.entity);
        let Placement::Ready(transform) = object.placement() else {
            self.meshes.set_user_lods(asset, object.detail().summary.entity, None, [None; 2], current);
            return MeshResolution::Waiting;
        };
        let Some(desired) = camera.mesh_lod(transform.pose.position, transform.scale, previous_desired) else {
            self.meshes.set_user_lods(asset, object.detail().summary.entity, None, [None; 2], current);
            return MeshResolution::Waiting;
        };
        let region = object.detail().summary.address.region();
        self.deferred |= self.meshes.retry_pending(asset, &self.budget);
        let entity = object.detail().summary.entity;
        self.mesh_budget_omitted.remove(&entity);
        let mut plan = self.meshes.request_plan(asset, entity, desired, current, priority);
        if plan.needs_header {
            let (resolution, content) =
                self.observe(object.detail().summary.entity, region, Request::MeshHeader(asset), size, priority, importance, keys);
            if let Some(Content::MeshHeader(header)) = content {
                self.meshes.set_header(asset, header);
            } else if let Resolution::Failed(failure) = resolution {
                if failure == Failure::MemoryPressure {
                    if current.is_some() {
                        self.meshes.set_user_lods(asset, object.detail().summary.entity, Some(desired), [None; 2], current);
                        return MeshResolution::Waiting;
                    }
                    self.mesh_budget_omitted.insert(entity);
                }
                self.meshes.set_user_lods(asset, object.detail().summary.entity, Some(desired), [None; 2], None);
                return MeshResolution::Failed;
            }
            plan = self.meshes.request_plan(asset, entity, desired, current, priority);
            if plan.needs_header {
                self.meshes.set_user_lods(asset, object.detail().summary.entity, Some(desired), plan.retained, current);
                return MeshResolution::Waiting;
            }
        }
        let mut permanent_failure = false;
        let mut memory_pressure = false;
        for request in plan.requests {
            let (resolution, content) = self.observe(object.detail().summary.entity, region, request, size, priority, importance, keys);
            let request_failed = match resolution {
                Resolution::Failed(Failure::MemoryPressure) => {
                    memory_pressure = true;
                    true
                }
                Resolution::Failed(_) => {
                    permanent_failure = true;
                    true
                }
                _ => false,
            };
            if request_failed
                && priority == Priority::Background
                && let Request::MeshLod(block) = request
                && block.lod() != MeshLod::Lowest
            {
                plan.retained = plan.retained.map(|lod| lod.filter(|retained| *retained != block.lod()));
                let key = asset_key(region, request);
                keys.remove(&key);
                self.release(AssetUser::Object(entity), key);
            }
            if let Some(Content::Mesh(content)) = content {
                let update = self.meshes.set_lod(asset, content, &self.budget);
                self.deferred |= update.deferred;
            }
        }
        let resolution = match self.meshes.resolve(asset, desired, current) {
            MeshResolution::Waiting if permanent_failure => MeshResolution::Failed,
            MeshResolution::Waiting if memory_pressure && current.is_some() => MeshResolution::Waiting,
            MeshResolution::Waiting if memory_pressure => {
                self.mesh_budget_omitted.insert(entity);
                MeshResolution::Failed
            }
            resolution => resolution,
        };
        let published = match &resolution {
            MeshResolution::Ready(DrawnMeshKey::Asset { asset: published, lod }, _) if *published == asset => Some(*lod),
            MeshResolution::Waiting => current,
            _ => None,
        };
        self.meshes.set_user_lods(asset, object.detail().summary.entity, Some(desired), plan.retained, published);
        resolution
    }

    fn resolve_sculpt(
        &mut self,
        camera: Camera,
        object: &Object,
        asset_id: AssetId,
        sculpt_type: SculptType,
        flags: SculptFlags,
        priority: Priority,
        keys: &mut HashSet<AssetKey>,
    ) -> MeshResolution {
        let entity = object.detail().summary.entity;
        let region = object.detail().summary.address.region();
        let map_size = TextureSize::new(64);
        let (_, content) = self.observe(entity, region, Request::Texture { id: asset_id, size: map_size }, map_size, priority, 0, keys);
        let placeholder = self.sculpts.placeholder(&self.budget);
        let Some(Content::Texture(texture)) = content else {
            self.sculpts.remove_entity(entity);
            return placeholder.map_or(MeshResolution::Waiting, |mesh| MeshResolution::Ready(DrawnMeshKey::SculptPlaceholder, mesh));
        };
        let Some(info) = texture.info() else {
            self.sculpts.remove_entity(entity);
            return placeholder.map_or(MeshResolution::Waiting, |mesh| MeshResolution::Ready(DrawnMeshKey::SculptPlaceholder, mesh));
        };
        let Placement::Ready(transform) = object.placement() else {
            self.sculpts.detach_key(entity);
            return placeholder.map_or(MeshResolution::Waiting, |mesh| MeshResolution::Ready(DrawnMeshKey::SculptPlaceholder, mesh));
        };
        let radius = 3.0 * transform.scale.as_dvec3().abs().max_element();
        let previous = self.sculpts.previous_detail(entity);
        let detail = camera.detail(transform.pose.position, radius, previous).unwrap_or(Detail::Lowest);
        let sculpt_priority = camera.importance(transform.pose.position, radius).unwrap_or(0);
        let key = SculptMeshKey { asset_id, sculpt_type, flags, detail, map_size: info.size, discard_level: info.discard };
        match self.sculpts.request(entity, key, &texture, sculpt_priority) {
            SculptResolution::Ready(drawn_key, mesh) => MeshResolution::Ready(drawn_key, mesh),
            SculptResolution::Pending => {
                let has_generated = matches!(
                    object.mesh(),
                    Some((DrawnMeshKey::Sculpt(current), _))
                        if current.asset_id == asset_id && current.sculpt_type == sculpt_type && current.flags == flags
                );
                if has_generated {
                    MeshResolution::Waiting
                } else {
                    placeholder.map_or(MeshResolution::Waiting, |mesh| MeshResolution::Ready(DrawnMeshKey::SculptPlaceholder, mesh))
                }
            }
            SculptResolution::Placeholder => {
                placeholder.map_or(MeshResolution::Waiting, |mesh| MeshResolution::Ready(DrawnMeshKey::SculptPlaceholder, mesh))
            }
        }
    }

    fn observe(
        &mut self,
        entity: Entity,
        region: Region,
        request: Request,
        size: TextureSize,
        priority: Priority,
        importance: u16,
        keys: &mut HashSet<AssetKey>,
    ) -> (Resolution, Option<Content>) {
        let key = self.register(AssetUser::Object(entity), region, request, size, priority, importance, keys);
        let entry = self.entries.get(&key).expect("registered asset entry");
        match &entry.status {
            Some(Status::Ready(content)) => (Resolution::Ready, Some(content.clone())),
            Some(Status::Refining(content)) => (Resolution::Pending, Some(content.clone())),
            Some(Status::RefinementFailed { content, failure }) => (Resolution::Failed(*failure), Some(content.clone())),
            Some(Status::Failed { failure, .. }) => (Resolution::Failed(*failure), None),
            Some(Status::StaleSession) => (Resolution::Failed(Failure::SessionClosed), None),
            _ => (Resolution::Pending, None),
        }
    }

    fn register(
        &mut self,
        user: AssetUser,
        region: Region,
        request: Request,
        size: TextureSize,
        priority: Priority,
        importance: u16,
        keys: &mut HashSet<AssetKey>,
    ) -> AssetKey {
        let key = asset_key(region, request);
        keys.insert(key);
        let entry = self.entries.entry(key).or_insert_with(|| {
            let ticket = AssetTicket::new();
            self.tickets.insert(ticket, key);
            let request = request_with_size(request, size);
            self.events.push_back(AssetChange::Request(AssetRequest { ticket, region, request, priority, importance }));
            Entry { ticket, request, users: HashMap::new(), extrema: DemandExtrema::default(), size, priority, importance, status: None }
        });
        let demand = UserDemand { size, priority, importance };
        if let Some(previous) = entry.users.get(&user).copied() {
            let demand = UserDemand {
                size: previous.size.max(demand.size),
                priority: previous.priority.max(demand.priority),
                importance: previous.importance.max(demand.importance),
            };
            if demand != previous {
                entry.extrema.remove(previous);
                entry.extrema.add(demand);
                entry.users.insert(user, demand);
            }
        } else {
            entry.users.insert(user, demand);
            entry.extrema.add(demand);
        }
        key
    }

    fn face(
        &mut self,
        object: &Object,
        region: Region,
        slot: u8,
        size: TextureSize,
        previous_texture_sizes: &HashMap<AssetId, TextureSize>,
        priority: Priority,
        keys: &mut HashSet<AssetKey>,
    ) -> FaceMaterial {
        let source = object.detail();
        let entity = source.summary.entity;
        let authored = source
            .surface_appearance
            .as_ref()
            .and_then(|appearance| appearance.face(slot))
            .copied()
            .unwrap_or_else(FaceAppearance::default);
        let (legacy_state, legacy) = if let Some(id) = authored.material {
            let (resolution, content) = self.observe(entity, region, Request::LegacyMaterial(id), size, priority, 0, keys);
            let material = match content {
                Some(Content::Material(material)) => match *material {
                    MaterialDescription::Legacy(material) => Some(material),
                    _ => None,
                },
                _ => None,
            };
            (Some(AssetState { asset: id, resolution }), material)
        } else {
            (None, None)
        };
        let (pbr_state, pbr) = if let Some(id) = source.pbr_materials.as_ref().and_then(|materials| materials.material(slot)) {
            let (resolution, content) = self.observe(entity, region, Request::PbrMaterial(id), size, priority, 0, keys);
            let material = match content {
                Some(Content::Material(material)) => match *material {
                    MaterialDescription::Pbr(material) => Some(material),
                    _ => None,
                },
                _ => None,
            };
            (Some(AssetState { asset: id, resolution }), material)
        } else {
            (None, None)
        };
        let overrides = source.pbr_material_overrides.as_ref().and_then(|overrides| overrides.face(slot));
        let (material, alpha) = material::resolve(authored, legacy, pbr, overrides);
        let mut face = FaceMaterial { slot, material, legacy_state, pbr_state, alpha, base_color_texture: None, emissive_texture: None };
        let params = FaceParams::with_texture_entry_transform(Some(&face), Some(authored.transform));
        if let TextureRef::Asset(id) = material.base_color_texture().source {
            let repeats = match face.material {
                MaterialDescription::Pbr(_) => texture_repeats(params.uv),
                MaterialDescription::Legacy(_) => {
                    let scale = face.material.base_color_texture().transform.scale;
                    f64::from(scale[0].abs().min(scale[1].abs()))
                }
            };
            let (state, image) = self.texture(entity, region, id, repeats, size, previous_texture_sizes, priority, keys);
            face.resolve_base_color(state, image);
        }
        if let MaterialDescription::Pbr(material) = material
            && let TextureRef::Asset(id) = material.emissive.source
        {
            let repeats = texture_repeats(params.emissive_uv);
            let (state, image) = self.texture(entity, region, id, repeats, size, previous_texture_sizes, priority, keys);
            face.resolve_emissive(state, image);
        }
        face
    }

    fn texture(
        &mut self,
        entity: Entity,
        region: Region,
        id: AssetId,
        repeats: f64,
        size: TextureSize,
        previous_texture_sizes: &HashMap<AssetId, TextureSize>,
        priority: Priority,
        keys: &mut HashSet<AssetKey>,
    ) -> (AssetState, Option<TextureHandle>) {
        let repeats = repeats.max(1.0 / 64.0);
        let max_edge = self.camera.map_or(MAX_TEXTURE_EDGE, Camera::max_texture_resolution);
        let size = if priority == Priority::Background {
            previous_texture_sizes
                .get(&id)
                .copied()
                .map(|previous| TextureSize::new(previous.edge().min(max_edge)))
                .unwrap_or_else(|| TextureSize::new(((f64::from(TextureSize::new(32).edge()) / repeats).ceil() as u32).min(max_edge)))
        } else {
            TextureSize::new(((f64::from(size.edge()) / repeats).ceil() as u32).min(max_edge))
        };
        let (resolution, content) = self.observe(entity, region, Request::Texture { id, size }, size, priority, 0, keys);
        let image = match content {
            Some(Content::Texture(image)) => Some(image),
            _ => None,
        };
        (AssetState { asset: id, resolution }, image)
    }
}

fn increment<T: Ord>(counts: &mut BTreeMap<T, usize>, value: T) {
    *counts.entry(value).or_default() += 1;
}

fn decrement<T: Ord>(counts: &mut BTreeMap<T, usize>, value: T) {
    match counts.entry(value) {
        btree_map::Entry::Occupied(mut entry) => {
            if *entry.get() == 1 {
                entry.remove();
            } else {
                *entry.get_mut() -= 1;
            }
        }
        btree_map::Entry::Vacant(_) => unreachable!("every user demand has an aggregate count"),
    }
}

fn remove_entry_user(entry: &mut Entry, user: AssetUser) {
    if let Some(demand) = entry.users.remove(&user) {
        entry.extrema.remove(demand);
    }
}

fn texture_repeats(uv: [[f32; 4]; 2]) -> f64 {
    let [a, b, c, d] = [uv[0][0], uv[0][1], uv[1][0], uv[1][1]].map(f64::from);
    let squared_sum = a * a + b * b + c * c + d * d;
    let determinant = (a * d - b * c).abs();
    let discriminant = (squared_sum * squared_sum - 4.0 * determinant * determinant).max(0.0).sqrt();
    let largest = (0.5 * (squared_sum + discriminant)).sqrt();
    if largest > 0.0 { determinant / largest } else { 0.0 }
}

fn asset_key(region: Region, request: Request) -> AssetKey {
    let unit = match request {
        Request::MeshHeader(_) => AssetUnit::MeshHeader,
        Request::MeshLod(lod) => AssetUnit::MeshLod(lod.lod()),
        _ => AssetUnit::Whole,
    };
    AssetKey { region, resource: request.resource(), unit }
}

fn request_with_size(request: Request, size: TextureSize) -> Request {
    match request {
        Request::Texture { id, .. } => Request::Texture { id, size },
        request => request,
    }
}

#[cfg(test)]
mod tests;
