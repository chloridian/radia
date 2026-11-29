use std::{array, assert_matches, collections::HashMap, f64::consts::PI, num::NonZeroU32, time::Instant};

use assets::{Content, FetchResponse, LoadJob, Priority, Request, Store, TextureSize, mesh::MeshLod};
use math::{DVec3, Quat, Vec3};
use render::scene::{
    AssetChange, AssetRequest, AssetTicket, Budget, Camera, Detail, DrawnMeshKey, MeshJob, ReadFailure, ReadJob, ReadQuery, ReadReply,
    ReconcileStep, Reconciler, SceneView, Status,
};
use test_support::{
    mesh,
    texture::{GRAY_4096_J2C, RGB_J2C},
};
use utils::AssetId;
use uuid::Uuid;
use world::{
    Appearance, FaceAppearance, FieldUpdate, Kind, ObjectObservation, ObjectPatch, OrderEvidence::Ordered, ParentUpdate, Pose, PrimShape,
    Region, RegionInfo, SculptFlags, Shape, SurfaceAppearance, TerrainPatch, TerrainSettings, TextureAnimation, UpdateSource, World,
    WorldLimits, WorldReadError,
};

const INITIAL_ORDER: u64 = 100_000;
const DEFAULT_TEXTURE_ID: u128 = 9_999_999;

pub struct Row {
    region: Region,
    local_id: NonZeroU32,
    entity: world::Entity,
}

pub struct BenchmarkTextures {
    pub store: Store,
    pub route: assets::Route,
    pub textures: HashMap<AssetId, assets::TextureHandle>,
}

pub struct AssetWork {
    pub requested: Vec<AssetRequest>,
    pub released: Vec<AssetTicket>,
}

pub fn scene_world(count: usize, region_count: usize) -> (World, Vec<Row>) {
    scene_world_with(count, region_count, 1, prim_shape, false, None)
}

pub fn live_prepare_world_with_regions(count: usize, mesh_count: usize, texture_count: usize, region_count: usize) -> (World, Vec<Row>) {
    let object_textures = texture_count.saturating_sub(4).max(1);
    let (mut world, rows) =
        scene_world_with(count, region_count, object_textures, |index| prepare_shape(index % mesh_count), true, Some(object_textures));
    let order_base = INITIAL_ORDER + count as u64 + 100;
    for (index, row) in rows.iter().enumerate() {
        let current = order_base + index as u64;
        let x = ((index * 137) % 256) as f32;
        let y = (row.local_id.get() / 100) as f32;
        let mut patch = ObjectPatch::new(UpdateSource::new(row.region, current as u32, Ordered(current), 0), row.local_id);
        patch.pose = Some(Pose { position: Some(Vec3::new(x, y, 0.0)), rotation: Some(Quat::IDENTITY) });
        let _applied = world.patch_object(patch).expect("benchmark object layout");
    }
    (world, rows)
}

pub fn add_meshes(world: &mut World, rows: &[Row], count: usize, order: &mut u64) -> HashMap<AssetId, Vec<u8>> {
    let mut assets = HashMap::with_capacity(count);
    for (index, row) in rows.iter().take(count).enumerate() {
        let id = AssetId::new(Uuid::from_u128(50_000_000 + index as u128));
        let current = *order;
        *order += 1;
        let mut patch = ObjectPatch::new(UpdateSource::new(row.region, current as u32, Ordered(current), 0), row.local_id);
        patch.shape = FieldUpdate::Set(Shape::Mesh { asset_id: id, flags: SculptFlags::default() });
        patch.pose = Some(Pose {
            position: Some(Vec3::new(240.0 + (index % 7) as f32 * 0.1, 15.0 + (index / 7) as f32 * 0.1, 0.0)),
            rotation: Some(Quat::IDENTITY),
        });
        let _applied = world.patch_object(patch).expect("benchmark mesh shape update");
        let vertices = 300 + index * 3;
        let faces = if index < 8 { 2 } else { 1 };
        let bytes = mesh::asset_with_lod_geometry(&[(3, faces, vertices, vertices)]);
        assets.insert(id, bytes);
    }
    assets
}

pub fn update_mesh_one(world: &mut World, row: &Row, index: usize, order: &mut u64, generation: u64) {
    let current = *order;
    *order += 1;
    let offset = (generation % 2) as f32 * 0.01;
    let mut patch = ObjectPatch::new(UpdateSource::new(row.region, current as u32, Ordered(current), 0), row.local_id);
    patch.pose = Some(Pose {
        position: Some(Vec3::new(240.0 + (index % 7) as f32 * 0.1 + offset, 15.0 + (index / 7) as f32 * 0.1, 0.0)),
        rotation: Some(Quat::IDENTITY),
    });
    let _applied = world.patch_object(patch).expect("benchmark mesh update");
}

pub fn blend_alternate_objects(world: &mut World, rows: &[Row]) {
    let order_base = INITIAL_ORDER + rows.len() as u64 * 3 + 100;
    for (index, row) in rows.iter().step_by(2).enumerate() {
        let order = order_base + index as u64;
        let mut patch = ObjectPatch::new(UpdateSource::new(row.region, order as u32, Ordered(order), 0), row.local_id);
        let mut default_face = *world
            .object_detail(row.entity)
            .expect("blended benchmark object detail")
            .surface_appearance
            .as_ref()
            .expect("blended benchmark object appearance")
            .default_face();
        default_face.color[3] = 160;
        patch.surface_appearance = Some(SurfaceAppearance::new(default_face, Vec::new()).expect("blended benchmark appearance"));
        let applied = world.patch_object(patch).expect("benchmark blend update");
        assert_matches!(applied.outcome, world::ApplyOutcome::Updated(_));
    }
}

pub fn animate_objects(world: &mut World, rows: &[Row], count: usize, rate: f32, smooth: bool) {
    let mut bytes = [0; 16];
    bytes[0] = 0x03 | if smooth { 0x10 } else { 0 };
    bytes[1] = u8::MAX;
    bytes[2] = if smooth { 0 } else { 2 };
    bytes[3] = if smooth { 0 } else { 2 };
    bytes[8..12].copy_from_slice(&1.0_f32.to_le_bytes());
    bytes[12..16].copy_from_slice(&rate.to_le_bytes());
    let animation = TextureAnimation::from_wire(&bytes).expect("benchmark texture animation");
    let order_base = INITIAL_ORDER + rows.len() as u64 * 2 + 100;
    for (index, row) in rows.iter().take(count).enumerate() {
        let order = order_base + index as u64;
        let mut patch = ObjectPatch::new(UpdateSource::new(row.region, order as u32, Ordered(order), 0), row.local_id);
        patch.texture_animation = FieldUpdate::Set(animation);
        let mut default_face = *world
            .object_detail(row.entity)
            .expect("animated benchmark object detail")
            .surface_appearance
            .as_ref()
            .expect("animated benchmark object appearance")
            .default_face();
        default_face.color[3] = 160;
        patch.surface_appearance = Some(SurfaceAppearance::new(default_face, Vec::new()).expect("blended benchmark appearance"));
        let applied = world.patch_object(patch).expect("benchmark texture animation update");
        match applied.outcome {
            world::ApplyOutcome::Updated(entity) => {
                assert_eq!(world.object(entity).expect("animated object").texture_animation(), Some(animation));
                assert_eq!(world.object_detail(entity).expect("animated object detail").texture_animation, Some(animation));
            }
            outcome => panic!("benchmark texture animation update was not applied: {outcome:?}"),
        }
    }
}

fn scene_world_with(
    count: usize,
    region_count: usize,
    texture_count: usize,
    shape: impl Fn(usize) -> PrimShape,
    terrain: bool,
    terrain_texture_start: Option<usize>,
) -> (World, Vec<Row>) {
    let mut world = World::new(WorldLimits {
        max_regions: 8,
        max_entities: 65_536,
        max_entities_per_region: count.max(32_768),
        max_tombstones_per_region: 16_384,
        max_tombstones: 32_768,
        max_tombstone_bytes_per_region: WorldLimits::tombstone_bytes_for_count(16_384),
        max_tombstone_bytes: WorldLimits::tombstone_bytes_for_count(32_768),
        max_journal_entries: 4_096,
        max_journal_changes: 65_536,
        max_region_name_bytes: 256,
        max_recovery_targets: 256,
    });
    let regions = (0..region_count).map(|_| world.register_region().expect("benchmark region registers")).collect::<Vec<_>>();
    for (index, region) in regions.iter().copied().enumerate() {
        let _metadata = world
            .patch_region(region, RegionInfo { origin: Some(DVec3::new(index as f64 * 256.0, 0.0, 0.0)), ..RegionInfo::default() })
            .expect("benchmark region metadata");
        if terrain && index == 0 {
            let first = terrain_texture_start.unwrap_or_else(|| texture_count.saturating_sub(4));
            let texture_ids = array::from_fn(|slot| Uuid::from_u128(DEFAULT_TEXTURE_ID + (first + slot) as u128));
            let settings = TerrainSettings::new(texture_ids, [0.0; 4], [64.0; 4]).expect("benchmark terrain settings");
            let order = INITIAL_ORDER - 1;
            let _settings = world
                .observe_terrain_settings(UpdateSource::new(region, order as u32, Ordered(order), 0), settings)
                .expect("benchmark terrain settings observation");
        }
    }
    let per_region = count.div_ceil(region_count);
    let mut rows = Vec::with_capacity(count);
    for index in 0..count {
        let region_index = index / per_region;
        let region = regions[region_index];
        let local_id = NonZeroU32::new((index % per_region + 1) as u32).expect("benchmark local ID");
        let id = Uuid::from_u128(index as u128 + 1);
        let order = INITIAL_ORDER + index as u64;
        let mut observation = ObjectObservation::new(
            UpdateSource::new(region, order as u32, Ordered(order), 0),
            id,
            local_id,
            Kind::Object,
            ParentUpdate::Root,
        );
        observation.pose = Some(Pose {
            position: Some(Vec3::new((local_id.get() % 100) as f32, (local_id.get() / 100) as f32, 0.0)),
            rotation: Some(Quat::IDENTITY),
        });
        observation.scale = Some(Vec3::ONE);
        observation.shape = FieldUpdate::Set(Shape::Prim(shape(index)));
        observation.appearance = FieldUpdate::Set(Appearance::Surface);
        observation.surface_appearance = Some(
            SurfaceAppearance::new(
                FaceAppearance { texture: Some(texture_asset(index % texture_count)), ..FaceAppearance::default() },
                Vec::new(),
            )
            .expect("benchmark surface appearance"),
        );
        let applied = world.observe_object(observation).expect("benchmark object introduction");
        let world::ApplyOutcome::Introduced(entity) = applied.outcome else { panic!("benchmark object was not introduced") };
        rows.push(Row { region, local_id, entity });
    }
    if terrain {
        let region = regions[0];
        let mut order = INITIAL_ORDER + count as u64;
        for y in 0..6 {
            for x in 0..6 {
                let source = UpdateSource::new(region, order as u32, Ordered(order), 0);
                let patch = TerrainPatch::new(x, y, Box::new([0.0; 256])).expect("benchmark terrain patch");
                let _applied = world.observe_terrain_patch(source, patch).expect("benchmark terrain observation");
                order += 1;
            }
        }
    }
    (world, rows)
}

pub fn prim_job(shape: PrimShape, detail: Detail) -> (Reconciler, MeshJob) {
    let (mut world, rows) = scene_world(1, 1);
    let row = &rows[0];
    let mut patch = ObjectPatch::new(UpdateSource::new(row.region, 200_000, Ordered(200_000), 0), row.local_id);
    patch.shape = FieldUpdate::Set(Shape::Prim(shape));
    let _applied = world.patch_object(patch).expect("benchmark prim shape");
    let camera = camera(detail);
    let (mut reconciler, mut view) = Reconciler::new(Budget::default());
    reconciler.set_camera(camera);
    let mut now = Instant::now();
    let texture = benchmark_texture();
    for _ in 0..100_000 {
        match reconciler.poll(now) {
            ReconcileStep::Read(job) => {
                let reply = reply(&world, &job);
                reconciler.complete_read(job, reply, now);
            }
            ReconcileStep::Build(job) => return (reconciler, job),
            ReconcileStep::Publish(batch) => view.apply(batch).expect("benchmark scene publication"),
            ReconcileStep::Continue => {}
            ReconcileStep::Wait(until) => now = until,
            ReconcileStep::Asset(AssetChange::Request(request)) if request.request.resource().kind == assets::Kind::Texture => {
                reconciler.complete_asset(request.ticket, assets::Status::Ready(Content::Texture(texture.clone())));
            }
            ReconcileStep::Asset(_) => {}
            ReconcileStep::Idle => panic!("prim benchmark has no mesh work"),
            ReconcileStep::Closed => panic!("benchmark scene closed"),
        }
    }
    panic!("prim benchmark did not produce mesh work");
}

fn benchmark_texture() -> assets::TextureHandle {
    benchmark_texture_for(texture_asset(0))
}

pub fn benchmark_textures(count: usize) -> BenchmarkTextures {
    let now = Instant::now();
    let mut store = Store::new(assets::Budget::default());
    let route = store.register_route().expect("benchmark texture route");
    let mut textures = HashMap::with_capacity(count);
    for index in 0..count {
        let id = texture_asset(index);
        let demand = store
            .request(route, Request::Texture { id, size: TextureSize::new(64) }, Priority::Visible, now)
            .expect("benchmark texture request");
        let LoadJob::Fetch(fetch) = store.next_job(now).expect("benchmark texture fetch") else {
            panic!("unexpected benchmark texture job")
        };
        let input = fetch.complete(Ok(GRAY_4096_J2C.to_vec())).expect("benchmark texture response");
        let decode = store.start_decode(input).expect("benchmark texture decode");
        store.complete(decode.run(), now);
        let assets::Status::Ready(Content::Texture(texture)) = demand.status() else { panic!("benchmark texture did not decode") };
        textures.insert(id, texture);
    }
    BenchmarkTextures { store, route, textures }
}

pub fn complete_texture_refinements(fixture: &mut BenchmarkTextures, indexes: [usize; 2], size: u32, now: Instant) -> usize {
    let mut completed = 0;
    for index in indexes {
        let id = texture_asset(index);
        let demand = fixture
            .store
            .request(fixture.route, Request::Texture { id, size: TextureSize::new(size) }, Priority::Visible, now)
            .expect("benchmark texture refinement request");
        let Some(job) = fixture.store.next_job(now) else {
            assert_matches!(demand.status(), assets::Status::Ready(_), "benchmark texture refinement has no job or ready content");
            continue;
        };
        complete_benchmark_texture_job(&mut fixture.store, job, now);
        assert_matches!(demand.status(), assets::Status::Ready(_), "benchmark texture refinement did not complete");
        completed += 1;
    }
    completed
}

fn complete_benchmark_texture_job(store: &mut Store, mut job: LoadJob, now: Instant) {
    loop {
        match job {
            LoadJob::ReadCache(cache) => {
                job = store.complete_cache_read(cache.run(), now).expect("benchmark cache read continuation");
            }
            LoadJob::Fetch(fetch) => {
                let input = fetch.complete(Ok(GRAY_4096_J2C.to_vec())).expect("benchmark texture response");
                let completion = store.start_decode(input).expect("benchmark texture decode admission").run();
                store.complete(completion, now);
                return;
            }
            LoadJob::Decode(input) => {
                let completion = store.start_decode(input).expect("benchmark texture decode admission").run();
                store.complete(completion, now);
                return;
            }
        }
    }
}

fn benchmark_texture_for(id: AssetId) -> assets::TextureHandle {
    let now = Instant::now();
    let mut store = Store::new(assets::Budget::default());
    let route = store.register_route().expect("benchmark texture route");
    let demand = store
        .request(route, Request::Texture { id, size: TextureSize::new(64) }, Priority::Visible, now)
        .expect("benchmark texture request");
    let LoadJob::Fetch(fetch) = store.next_job(now).expect("benchmark texture fetch") else { panic!("texture cache is empty") };
    let input = fetch.complete(Ok(RGB_J2C.to_vec())).expect("benchmark texture response");
    let decode = store.start_decode(input).expect("benchmark texture decode");
    store.complete(decode.run(), now);
    let assets::Status::Ready(Content::Texture(texture)) = demand.status() else { panic!("benchmark texture did not decode") };
    texture
}

pub fn first_full_view_batch(world: &World, expected_objects: usize) {
    let (mut reconciler, mut view) = Reconciler::new(Budget::default());
    reconciler.set_camera(scene_camera());
    let mut now = Instant::now();
    let mut mesh_jobs = 0;
    let mut asset_requests = 0;
    for _ in 0..100_000 {
        match reconciler.poll(now) {
            ReconcileStep::Read(job) => {
                let reply = reply(world, &job);
                reconciler.complete_read(job, reply, now);
            }
            ReconcileStep::Publish(batch) => {
                view.apply(batch).expect("benchmark scene publication");
                if view.object_count() == expected_objects && mesh_jobs > 0 && asset_requests > 0 {
                    return;
                }
            }
            ReconcileStep::Build(job) => {
                mesh_jobs += 1;
                reconciler.complete_mesh(job.run());
            }
            ReconcileStep::Asset(AssetChange::Request(_)) => asset_requests += 1,
            ReconcileStep::Asset(
                AssetChange::Release(_)
                | AssetChange::UpdateImportance { .. }
                | AssetChange::UpdatePriority { .. }
                | AssetChange::UpdateSize { .. },
            ) => {}
            ReconcileStep::Continue => {}
            ReconcileStep::Wait(until) => now = until,
            ReconcileStep::Idle if view.object_count() == expected_objects => {
                assert!(mesh_jobs > 0, "initial scene did not plan any visible prim meshes");
                assert!(asset_requests > 0, "initial scene did not request the benchmark texture");
                return;
            }
            ReconcileStep::Idle => panic!("initial scene did not publish all objects"),
            ReconcileStep::Closed => panic!("benchmark scene closed"),
        }
    }
    panic!("initial scene did not converge");
}

pub fn settle(world: &World, expected_objects: usize) -> (Reconciler, SceneView, Instant) {
    settle_with_camera(world, expected_objects, scene_camera())
}

pub fn settle_with_camera(world: &World, expected_objects: usize, camera: Camera) -> (Reconciler, SceneView, Instant) {
    let (mut reconciler, mut view) = Reconciler::new(Budget::default());
    reconciler.set_camera(camera);
    let mut now = Instant::now();
    let texture = benchmark_texture();
    for _ in 0..100_000 {
        match reconciler.poll(now) {
            ReconcileStep::Read(job) => {
                let reply = reply(world, &job);
                reconciler.complete_read(job, reply, now);
            }
            ReconcileStep::Publish(batch) => view.apply(batch).expect("benchmark scene publication"),
            ReconcileStep::Build(job) => reconciler.complete_mesh(job.run()),
            ReconcileStep::Continue => {}
            ReconcileStep::Wait(until) => now = until,
            ReconcileStep::Asset(AssetChange::Request(request)) if request.request.resource().kind == assets::Kind::Texture => {
                reconciler.complete_asset(request.ticket, assets::Status::Ready(Content::Texture(texture.clone())));
            }
            ReconcileStep::Asset(_) => {}
            ReconcileStep::Idle => {
                assert_eq!(view.object_count(), expected_objects);
                assert_eq!(view.status(), Status::Ready);
                return (reconciler, view, now);
            }
            ReconcileStep::Closed => panic!("benchmark scene closed"),
        }
    }
    panic!("initial scene did not settle");
}

pub fn settle_with_textures(
    world: &World,
    expected_objects: usize,
    camera: Camera,
    textures: &HashMap<AssetId, assets::TextureHandle>,
) -> (Reconciler, SceneView, Instant) {
    settle_with_assets(world, expected_objects, camera, textures, &HashMap::new())
}

pub fn settle_with_assets(
    world: &World,
    expected_objects: usize,
    camera: Camera,
    textures: &HashMap<AssetId, assets::TextureHandle>,
    meshes: &HashMap<AssetId, Vec<u8>>,
) -> (Reconciler, SceneView, Instant) {
    let (mut reconciler, mut view) = Reconciler::new(Budget::default());
    reconciler.set_camera(camera);
    let mut now = Instant::now();
    for _ in 0..100_000 {
        match reconciler.poll(now) {
            ReconcileStep::Read(job) => {
                let reply = reply(world, &job);
                reconciler.complete_read(job, reply, now);
            }
            ReconcileStep::Publish(batch) => view.apply(batch).expect("benchmark scene publication"),
            ReconcileStep::Build(job) => reconciler.complete_mesh(job.run()),
            ReconcileStep::Continue => {}
            ReconcileStep::Wait(until) => now = until,
            ReconcileStep::Asset(AssetChange::Request(request)) => match request.request {
                Request::Texture { id, .. } => {
                    let texture = textures.get(&id).expect("benchmark texture fixture contains requested asset").clone();
                    reconciler.complete_asset(request.ticket, assets::Status::Ready(Content::Texture(texture)));
                }
                Request::MeshHeader(_) | Request::MeshLod(_) => {
                    let bytes = meshes.get(&request.request.resource().id).expect("benchmark mesh fixture contains requested asset");
                    reconciler.complete_asset(request.ticket, prepared_asset(request.request, bytes));
                }
                _ => {}
            },
            ReconcileStep::Asset(_) => {}
            ReconcileStep::Idle => {
                assert_eq!(view.object_count(), expected_objects);
                assert_eq!(view.status(), Status::Ready);
                return (reconciler, view, now);
            }
            ReconcileStep::Closed => panic!("benchmark scene closed"),
        }
    }
    panic!("live-like benchmark scene did not settle");
}

pub fn update_geometry(world: &mut World, rows: &[Row], count: usize, order: &mut u64, generation: u64) {
    for (index, row) in rows.iter().take(count).enumerate() {
        let current = *order;
        *order += 1;
        let mut patch = ObjectPatch::new(UpdateSource::new(row.region, current as u32, Ordered(current), 0), row.local_id);
        patch.shape = FieldUpdate::Set(Shape::Prim(prim_shape(index + generation as usize)));
        let _applied = world.patch_object(patch).expect("benchmark geometry update");
    }
}

pub fn update_one_percent(world: &mut World, rows: &[Row], order: &mut u64, generation: u64) {
    let changed = (rows.len() / 100).max(1);
    let offset = (generation % 2) as f32;
    for (index, row) in rows.iter().take(changed).enumerate() {
        let current = *order;
        *order += 1;
        let mut patch = ObjectPatch::new(UpdateSource::new(row.region, current as u32, Ordered(current), 0), row.local_id);
        patch.pose =
            Some(Pose { position: Some(Vec3::new(100.0 + offset + index as f32 / 100.0, 0.0, 0.0)), rotation: Some(Quat::IDENTITY) });
        let _applied = world.patch_object(patch).expect("benchmark object update");
    }
}

pub fn update_one(world: &mut World, row: &Row, order: &mut u64, generation: u64) {
    let current = *order;
    *order += 1;
    let mut patch = ObjectPatch::new(UpdateSource::new(row.region, current as u32, Ordered(current), 0), row.local_id);
    let offset = (generation % 2) as f32;
    patch.pose = Some(Pose {
        position: Some(Vec3::new((row.local_id.get() % 100) as f32 + offset, (row.local_id.get() / 100) as f32, 0.0)),
        rotation: Some(Quat::IDENTITY),
    });
    let _applied = world.patch_object(patch).expect("benchmark object update");
}

pub fn update_texture(world: &mut World, row: &Row, order: &mut u64, generation: u64) -> AssetId {
    let current = *order;
    *order += 1;
    let mut patch = ObjectPatch::new(UpdateSource::new(row.region, current as u32, Ordered(current), 0), row.local_id);
    let mut face = *world
        .object_detail(row.entity)
        .expect("benchmark appearance object detail")
        .surface_appearance
        .as_ref()
        .expect("benchmark appearance object surface")
        .default_face();
    let texture = texture_asset(1 + generation as usize % 2);
    face.texture = Some(texture);
    patch.surface_appearance = Some(SurfaceAppearance::new(face, Vec::new()).expect("benchmark appearance update"));
    let applied = world.patch_object(patch).expect("benchmark appearance patch");
    match applied.outcome {
        world::ApplyOutcome::Updated(entity) => assert_eq!(entity, row.entity),
        outcome => panic!("benchmark appearance update was not applied: {outcome:?}"),
    }
    texture
}

pub fn first_publish(reconciler: &mut Reconciler, view: &mut SceneView, world: &World, now: &mut Instant) {
    reconciler.notify_world_change();
    for _ in 0..100_000 {
        match reconciler.poll(*now) {
            ReconcileStep::Read(job) => {
                let reply = reply(world, &job);
                reconciler.complete_read(job, reply, *now);
            }
            ReconcileStep::Publish(batch) => {
                view.apply(batch).expect("benchmark scene publication");
                return;
            }
            ReconcileStep::Build(job) => reconciler.complete_mesh(job.run()),
            ReconcileStep::Continue => {}
            ReconcileStep::Wait(until) => *now = until,
            ReconcileStep::Asset(_) => {}
            ReconcileStep::Idle => panic!("object update did not publish"),
            ReconcileStep::Closed => panic!("benchmark scene closed"),
        }
    }
    panic!("object update did not converge");
}

pub fn row_region(row: &Row) -> Region {
    row.region
}

pub fn insert_streaming_objects(
    world: &mut World,
    region: Region,
    next_id: &mut u32,
    order: &mut u64,
    count: usize,
    mesh_count: usize,
    texture_count: usize,
) -> Vec<Row> {
    let object_textures = texture_count.saturating_sub(4).max(1);
    let mut added = Vec::with_capacity(count);
    for _ in 0..count {
        let id_num = *next_id;
        *next_id += 1;
        let local_id = NonZeroU32::new(id_num).expect("streaming local ID");
        let id = Uuid::from_u128(u128::from(id_num));
        let current = *order;
        *order += 1;
        let index = id_num as usize;
        let mut observation = ObjectObservation::new(
            UpdateSource::new(region, current as u32, Ordered(current), 0),
            id,
            local_id,
            Kind::Object,
            ParentUpdate::Root,
        );
        observation.pose = Some(Pose {
            position: Some(Vec3::new(((index * 137) % 256) as f32, ((index / 100) % 64) as f32, 0.0)),
            rotation: Some(Quat::IDENTITY),
        });
        observation.scale = Some(Vec3::ONE);
        observation.shape = FieldUpdate::Set(Shape::Prim(prepare_shape(index % mesh_count)));
        observation.appearance = FieldUpdate::Set(Appearance::Surface);
        observation.surface_appearance = Some(
            SurfaceAppearance::new(
                FaceAppearance { texture: Some(texture_asset(index % object_textures)), ..FaceAppearance::default() },
                Vec::new(),
            )
            .expect("streaming surface appearance"),
        );
        let applied = world.observe_object(observation).expect("streaming object introduction");
        let world::ApplyOutcome::Introduced(entity) = applied.outcome else { panic!("streaming object was not introduced") };
        added.push(Row { region, local_id, entity });
    }
    added
}

pub fn remove_streaming_objects(world: &mut World, rows: &[Row], order: &mut u64) {
    for row in rows {
        let current = *order;
        *order += 1;
        let mut patch = ObjectPatch::new(UpdateSource::new(row.region, current as u32, Ordered(current), 0), row.local_id);
        patch.shape = FieldUpdate::Clear;
        let _applied = world.patch_object(patch).expect("streaming object removal");
    }
}

pub fn settle_publish(
    reconciler: &mut Reconciler,
    view: &mut SceneView,
    world: &World,
    textures: &HashMap<AssetId, assets::TextureHandle>,
    now: &mut Instant,
) -> usize {
    reconciler.notify_world_change();
    let mut batches = 0;
    for _ in 0..100_000 {
        match reconciler.poll(*now) {
            ReconcileStep::Read(job) => {
                let reply = reply(world, &job);
                reconciler.complete_read(job, reply, *now);
            }
            ReconcileStep::Publish(batch) => {
                view.apply(batch).expect("benchmark scene publication");
                batches += 1;
            }
            ReconcileStep::Build(job) => reconciler.complete_mesh(job.run()),
            ReconcileStep::Continue => {}
            ReconcileStep::Wait(until) => *now = until,
            ReconcileStep::Asset(AssetChange::Request(request)) => {
                if let Request::Texture { id, .. } = request.request {
                    let texture = textures.get(&id).expect("benchmark texture fixture contains requested asset").clone();
                    reconciler.complete_asset(request.ticket, assets::Status::Ready(Content::Texture(texture)));
                }
            }
            ReconcileStep::Asset(_) => {}
            ReconcileStep::Idle => return batches,
            ReconcileStep::Closed => panic!("benchmark scene closed"),
        }
    }
    panic!("streaming update did not converge");
}

pub fn publish_texture_update(
    reconciler: &mut Reconciler,
    view: &mut SceneView,
    world: &World,
    now: &mut Instant,
    row: &Row,
    texture: AssetId,
) {
    reconciler.notify_world_change();
    for _ in 0..100_000 {
        match reconciler.poll(*now) {
            ReconcileStep::Read(job) => {
                let reply = reply(world, &job);
                reconciler.complete_read(job, reply, *now);
            }
            ReconcileStep::Publish(batch) => {
                view.apply(batch).expect("benchmark scene publication");
                if view_texture(view, row) == Some(texture) {
                    return;
                }
            }
            ReconcileStep::Build(job) => reconciler.complete_mesh(job.run()),
            ReconcileStep::Continue => {}
            ReconcileStep::Wait(until) => *now = until,
            ReconcileStep::Asset(_) => {}
            ReconcileStep::Idle if view_texture(view, row) == Some(texture) => return,
            ReconcileStep::Idle => panic!("benchmark texture update did not publish"),
            ReconcileStep::Closed => panic!("benchmark scene closed"),
        }
    }
    panic!("benchmark texture update did not converge");
}

fn view_texture(view: &SceneView, row: &Row) -> Option<AssetId> {
    view.object(row.entity)?.detail().surface_appearance.as_ref()?.default_face().texture
}

pub fn ready_distinct_mesh_scene(count: usize) -> (Reconciler, SceneView, World, Instant) {
    let world = distinct_mesh_world(count);
    let (mut reconciler, mut view) = Reconciler::new(Budget::default());
    reconciler.set_camera(mesh_camera(false));
    let mut now = Instant::now();
    let bytes = mesh::asset(&[2, 3], 1);

    let work = mesh_asset_work(&mut reconciler, &mut view, &world, &mut now);
    let headers: Vec<_> = work.requested.into_iter().filter(|request| matches!(request.request, Request::MeshHeader(_))).collect();
    assert_eq!(headers.len(), count, "each distinct mesh object requests its own header");
    for header in headers {
        reconciler.complete_asset(header.ticket, prepared_asset(header.request, &bytes));
    }

    let work = mesh_asset_work(&mut reconciler, &mut view, &world, &mut now);
    let highs: Vec<_> = work
        .requested
        .iter()
        .copied()
        .filter(|request| matches!(request.request, Request::MeshLod(block) if block.lod() == MeshLod::High))
        .collect();
    let mediums = work
        .requested
        .iter()
        .filter(|request| matches!(request.request, Request::MeshLod(block) if block.lod() == MeshLod::Medium))
        .count();
    assert_eq!(highs.len(), count, "each distinct mesh object requests its selected LOD");
    assert_eq!(mediums, count, "each distinct mesh object requests its fallback LOD");
    for high in highs {
        reconciler.complete_asset(high.ticket, prepared_asset(high.request, &bytes));
    }
    let work = mesh_asset_work(&mut reconciler, &mut view, &world, &mut now);
    assert_eq!(work.released.len(), 2 * count, "decoded LODs release their fetch requests");
    assert!(view.objects().all(|object| matches!(object.mesh().map(|(key, _)| key), Some(DrawnMeshKey::Asset { lod: MeshLod::High, .. }))));
    (reconciler, view, world, now)
}

pub fn request_distinct_mesh_refinement(reconciler: &mut Reconciler, view: &mut SceneView, world: &World, now: &mut Instant) -> AssetWork {
    reconciler.set_camera(mesh_camera(true));
    mesh_asset_work(reconciler, view, world, now)
}

fn distinct_mesh_world(count: usize) -> World {
    let mut world = World::new(WorldLimits {
        max_regions: 1,
        max_entities: count,
        max_entities_per_region: count,
        max_tombstones_per_region: 1,
        max_tombstones: 1,
        max_tombstone_bytes_per_region: WorldLimits::tombstone_bytes_for_count(1),
        max_tombstone_bytes: WorldLimits::tombstone_bytes_for_count(1),
        max_journal_entries: 4096,
        max_journal_changes: count * 4,
        max_region_name_bytes: 64,
        max_recovery_targets: 4,
    });
    let region = world.register_region().expect("mesh benchmark region registers");
    let _metadata = world
        .patch_region(region, RegionInfo { origin: Some(DVec3::ZERO), ..RegionInfo::default() })
        .expect("mesh benchmark region metadata");
    for index in 0..count {
        let order = INITIAL_ORDER + index as u64;
        let local_id = NonZeroU32::new(u32::try_from(index + 1).expect("mesh benchmark local ID fits u32"))
            .expect("mesh benchmark local ID is nonzero");
        let mut object = ObjectObservation::new(
            UpdateSource::new(region, order as u32, Ordered(order), 0),
            Uuid::from_u128(index as u128 + 1),
            local_id,
            Kind::Object,
            ParentUpdate::Root,
        );
        object.pose = Some(Pose { position: Some(Vec3::new(2.0, 0.0, 0.0)), rotation: Some(Quat::IDENTITY) });
        object.scale = Some(Vec3::ONE);
        object.shape = FieldUpdate::Set(Shape::Mesh {
            asset_id: AssetId::new(Uuid::from_u128(50_000_000 + index as u128)),
            flags: SculptFlags::default(),
        });
        object.appearance = FieldUpdate::Set(Appearance::Surface);
        let _applied = world.observe_object(object).expect("mesh benchmark object introduction");
    }
    world
}

fn mesh_asset_work(reconciler: &mut Reconciler, view: &mut SceneView, world: &World, now: &mut Instant) -> AssetWork {
    let mut work = AssetWork { requested: Vec::new(), released: Vec::new() };
    for _ in 0..100_000 {
        match reconciler.poll(*now) {
            ReconcileStep::Asset(AssetChange::Request(request)) => work.requested.push(request),
            ReconcileStep::Asset(AssetChange::Release(ticket)) => work.released.push(ticket),
            ReconcileStep::Asset(
                AssetChange::UpdateImportance { .. } | AssetChange::UpdatePriority { .. } | AssetChange::UpdateSize { .. },
            ) => {}
            ReconcileStep::Read(job) => {
                let reply = reply(world, &job);
                reconciler.complete_read(job, reply, *now);
            }
            ReconcileStep::Build(job) => reconciler.complete_mesh(job.run()),
            ReconcileStep::Publish(batch) => view.apply(batch).expect("mesh benchmark scene publication"),
            ReconcileStep::Continue => {}
            ReconcileStep::Wait(until) => *now = until,
            ReconcileStep::Idle => return work,
            ReconcileStep::Closed => panic!("mesh benchmark scene closed"),
        }
    }
    panic!("mesh benchmark scene did not converge");
}

fn prepared_asset(request: Request, bytes: &[u8]) -> assets::Status {
    let now = Instant::now();
    let mut store = Store::new(assets::Budget::default());
    let route = store.register_route().expect("mesh benchmark asset route");
    let demand = store.request(route, request, Priority::Visible, now).expect("mesh benchmark asset demand");
    let LoadJob::Fetch(fetch) = store.next_job(now).expect("mesh benchmark asset fetch") else {
        panic!("mesh benchmark asset must be absent from the new store");
    };
    let response = match request {
        Request::MeshLod(block) => {
            let range = block.range();
            let start = usize::try_from(range.start).expect("mesh benchmark LOD offset fits memory");
            let end = usize::try_from(range.end).expect("mesh benchmark LOD end fits memory");
            let bytes = bytes.get(start..end).expect("mesh benchmark asset contains the requested LOD").to_vec();
            fetch.complete_response(Ok(FetchResponse::Partial { bytes, range, total_length: Some(block.asset_length()) }))
        }
        _ => fetch.complete(Ok(bytes.to_vec())),
    };
    let input = response.expect("mesh benchmark asset bytes");
    let completion = store.start_decode(input).expect("mesh benchmark decode admission").run();
    store.complete(completion, now);
    demand.status()
}

fn mesh_camera(medium: bool) -> Camera {
    let position = if medium { DVec3::new(-8.0, 0.0, 0.0) } else { DVec3::ZERO };
    Camera::new(position, Vec3::X, PI / 3.0, [1000, 1000]).expect("mesh benchmark camera")
}

fn camera(detail: Detail) -> Camera {
    let (distance, height) = match detail {
        Detail::Lowest => (10.0, 16),
        Detail::Low => (10.0, 80),
        Detail::Medium => (8.0, 256),
        Detail::High => (3.0, 256),
    };
    Camera::new(DVec3::new(0.0, 0.0, distance), -Vec3::Z, PI / 2.0, [height, height]).expect("benchmark camera")
}

fn prim_shape(index: usize) -> PrimShape {
    match index % 4 {
        0 => PrimShape::default(),
        1 => PrimShape { profile_curve: 0, ..PrimShape::default() },
        2 => PrimShape { path_curve: 0x20, profile_curve: 5, ..PrimShape::default() },
        _ => PrimShape { path_curve: 0x20, profile_curve: 0, path_scale_x: 150, path_scale_y: 150, ..PrimShape::default() },
    }
}

pub fn texture_asset(index: usize) -> AssetId {
    AssetId::new(Uuid::from_u128(DEFAULT_TEXTURE_ID + index as u128))
}

fn scene_camera() -> Camera {
    Camera::new(DVec3::new(128.0, 12.0, 200.0), -Vec3::Z, PI / 2.0, [1024, 1024])
        .expect("benchmark scene camera")
        .with_quality(512.0, 1.0)
        .expect("benchmark camera quality")
}

fn prepare_shape(index: usize) -> PrimShape {
    let twist = (index % 201) as i16;
    let twist = if twist <= 100 { twist } else { twist - 201 };
    PrimShape {
        profile_curve: 2,
        profile_hollow: 12_500,
        path_scale_x: 100 + (index / 201) as u8,
        path_twist: twist as i8,
        ..PrimShape::default()
    }
}

fn reply(world: &World, job: &ReadJob) -> Result<ReadReply, ReadFailure> {
    let result = match job.query() {
        ReadQuery::Barrier => return Ok(ReadReply::Barrier(world.read_barrier())),
        ReadQuery::Objects(cursor) => world.object_list_page(*cursor, 256).map(ReadReply::Objects),
        ReadQuery::Regions(cursor) => world.region_page(*cursor, 64).map(ReadReply::Regions),
        ReadQuery::Details(entities) => world.object_detail_batch(entities).map(ReadReply::Details),
        ReadQuery::Changes(cursor) => world.change_page(*cursor, 256).map(ReadReply::Changes),
        ReadQuery::Terrain(region, cursor) => world.terrain_page(*region, *cursor, 8).map(ReadReply::Terrain),
        ReadQuery::Environment(region) => Ok(ReadReply::Environment(world.environment(*region))),
    };
    result.map_err(|error: WorldReadError| ReadFailure::World(error))
}
