use std::{
    assert_matches,
    collections::HashSet,
    num::NonZeroU32,
    time::{Duration, Instant},
};

use math::{DVec3, Quat, Vec3};
use proptest::prelude::*;
use uuid::Uuid;
use wgpu::{CommandEncoderDescriptor, Device, DeviceDescriptor, TextureFormat};
use world::{
    Appearance, Entity, FaceAppearance, FieldUpdate, Kind, LinearMotion, ObjectObservation, ObjectPatch, OrderEvidence, Parent,
    ParentUpdate, Pose, PrimShape, Region, RegionInfo, Shape, SurfaceAppearance, UpdateSource, World, WorldLimits,
};

use super::{CacheRebuild, CacheUpdate, FrameCache, ItemId, ItemIndex, MeshInfoBuild, in_range, item_is_live};
use crate::{
    Limits,
    geometry::{
        GeometryRenderer, ShadingMode, fixtures,
        instance::instance_base,
        items::{CachedItem, CachedReplacement, mesh_info},
    },
    scene::{Budget, Camera, RANGE_MARGIN, Reconciler, SceneView, SharedMesh, motion},
    test_support,
};

#[test]
fn item_order_tracks_lifecycle() {
    let (_region_world, region) = test_support::registered_region();
    let (_scene, view, _) = fixtures::scene(255);
    let mesh = view.objects().next().expect("fixture object").mesh().expect("fixture mesh").1.clone();
    let mut cache = FrameCache::default();
    let high = (2, 9, 0);
    let middle = (1, 9, 0);
    let low = (0, 9, 0);
    let high_index = cache.insert_item(item(high, &mesh, region)).expect("high item index");
    let middle_index = cache.insert_item(item(middle, &mesh, region)).expect("middle item index");
    let low_index = cache.insert_item(item(low, &mesh, region)).expect("low item index");

    assert_eq!(ordered_ids(&mut cache), vec![low, middle, high]);

    assert_eq!(cache.insert_item(item(high, &mesh, region)), Some(high_index));
    assert_eq!(ordered_ids(&mut cache), vec![low, middle, high]);

    assert!(cache.remove_item(middle_index).is_some());
    let earlier = (0, 1, 0);
    assert_eq!(cache.insert_item(item(earlier, &mesh, region)), Some(middle_index));
    assert_eq!(ordered_ids(&mut cache), vec![earlier, low, high]);

    cache.items.get_mut(high_index).expect("high item").replacement = Some(Box::new(CachedReplacement { item: item(high, &mesh, region) }));
    cache.replacements.insert(high_index);
    assert_eq!(cache.promote_replacement(high_index).expect("promoted item").id, high);
    assert!(cache.items.get(high_index).is_some_and(|item| item.replacement.is_none()));
    assert!(!cache.replacements.contains(&high_index));
    assert_eq!(ordered_ids(&mut cache), vec![earlier, low, high]);

    cache.clear_items();
    assert!(ordered_ids(&mut cache).is_empty());
    cache.insert_item(item(high, &mesh, region)).expect("recovered high item index");
    cache.insert_item(item(low, &mesh, region)).expect("recovered low item index");
    assert_eq!(ordered_ids(&mut cache), vec![low, high]);

    assert!(cache.items.get(low_index).is_none());
}

#[test]
fn camera_recovery_progresses() {
    let (world, _scene, view) = fixtures::object_scene(1_100);
    let region = world.region_page(None, 1).expect("fixture region page").regions[0].region;
    let mesh = view.objects().next().expect("fixture object").mesh().expect("fixture mesh").1.clone();
    let mut cache = FrameCache::default();
    for object in view.objects() {
        let summary = &object.detail().summary;
        let mut cached = item((2, summary.id.as_u128(), 0), &mesh, region);
        cached.entity = Some(summary.entity);
        let index = cache.insert_item(cached).expect("cached object index");
        cache.objects.insert(summary.entity, index);
    }
    let camera = |turn: u32| {
        Camera::new(DVec3::new(0.0, 0.0, f64::from(turn) * RANGE_MARGIN), Vec3::X, 1.0, [128, 128]).expect("moving fixture camera")
    };
    let mut rebuild = CacheRebuild::new(&view, cache.slot_count(), false);
    rebuild.object_change_page_complete = true;
    rebuild.added_object_page_complete = true;
    rebuild.note_camera(camera(0));
    rebuild.note_camera(camera(1));
    rebuild.finish_mesh_info();
    cache.rebuild = Some(rebuild);

    let mut visited = HashSet::new();
    let mut pass_cameras = Vec::new();
    let mut erased_cursors = 0;
    let mut completed = None;
    for turn in 2..1_000 {
        let rebuild = cache.rebuild.as_mut().expect("recovery is pending until it completes");
        let cursor = rebuild.visibility_object_after;
        pass_cameras.push(rebuild.note_camera(camera(turn)));
        erased_cursors += usize::from(cursor.is_some() && rebuild.visibility_object_after.is_none());
        let mut update = CacheUpdate::default();
        let mut items = 0;
        while cache.advance_visibility(&view, view.sequence(), Instant::now(), &mut items, &mut update) {}
        visited.extend(update.visibility_items);
        if update.rebuild_completed {
            completed = Some(turn);
            break;
        }
    }

    assert!(
        completed.is_some(),
        "visibility recovery never completed while the camera moved every turn: {:?}",
        cache.rebuild.as_ref().map(CacheRebuild::progress)
    );
    assert_eq!(erased_cursors, 0, "camera updates must not erase the in-progress pass cursor");
    assert_eq!(visited.len(), cache.objects.len(), "the pass revisits every cached object");
    assert!(pass_cameras.iter().all(|pass| *pass == camera(1)), "the whole pass evaluates its snapshot camera");
}

#[test]
fn info_resumes_within_limit() {
    let (_scene, view, _) = fixtures::scene(255);
    let mesh = view.objects().next().expect("fixture object").mesh().expect("fixture mesh").1.clone();
    let indices = mesh.mesh().indices().len();
    let bytes_per_index = size_of::<u32>() + size_of::<Vec3>();
    let limit = 3 * bytes_per_index;
    let mut build = MeshInfoBuild::new(mesh.clone());
    let mut total = 0;
    let mut steps = 0;
    while !build.is_complete() {
        let (bytes, _) = build.advance(limit, usize::MAX, Duration::MAX);
        assert!(bytes <= limit, "one step stays within its byte limit: {bytes}");
        total += bytes;
        steps += 1;
        assert!(steps <= indices + mesh.mesh().faces().len(), "every step makes progress");
    }
    assert!(steps > mesh.mesh().faces().len(), "faces larger than the limit resume across steps");
    assert_eq!(total, indices * bytes_per_index, "each index is processed exactly once");
    assert_eq!(build.centers, mesh_info(&mesh).centers, "a resumed build matches the one-shot build");
}

#[test]
fn rebuild_finalizes_under_object_churn() {
    let (device, queue) = Device::noop(&DeviceDescriptor::default());
    let mut geometry = GeometryRenderer::new(&device, &queue, TextureFormat::Rgba8UnormSrgb, Limits::default());
    let (mut world, mut scene, mut view) = fixtures::object_scene(1_100);
    let region = world.region_page(None, 1).expect("fixture region page").regions[0].region;

    let initial = geometry.update_cache_for_frame(&view, false);
    assert!(initial.rebuild_started, "first frame starts a geometry rebuild");
    assert!(!initial.rebuild_completed, "1,100 objects require more than one rebuild frame");

    let mut completed = None;
    for turn in 1..1_000_u32 {
        let sequence_before = view.sequence();
        let order = 1_100 + u64::from(turn);
        let mut observation = ObjectObservation::new(
            UpdateSource::new(region, 1_100 + turn, OrderEvidence::Ordered(order), 0),
            Uuid::from_u128(1),
            NonZeroU32::new(1).expect("object local id"),
            Kind::Object,
            ParentUpdate::Root,
        );
        observation.pose = Some(Pose { position: Some(Vec3::new(10.0, turn as f32 * 0.01, 0.0)), rotation: Some(Quat::IDENTITY) });
        observation.scale = Some(Vec3::ONE);
        observation.shape = FieldUpdate::Set(Shape::Prim(PrimShape::default()));
        observation.appearance = FieldUpdate::Set(Appearance::Surface);
        observation.surface_appearance = Some(SurfaceAppearance::new(FaceAppearance::default(), Vec::new()).expect("fixture appearance"));
        let _ = world.observe_object(observation).expect("object update applies");
        scene.notify_world_change();
        fixtures::settle(&world, &mut scene, &mut view);
        assert!(view.sequence() > sequence_before, "each turn advances the scene sequence");

        let update = geometry.update_cache_for_frame(&view, false);
        if update.rebuild_completed {
            completed = Some(turn);
            break;
        }
    }

    let completed = completed.unwrap_or_else(|| {
        panic!(
            "geometry rebuild never finalized while objects kept changing: {:?}",
            geometry.cache.rebuild.as_ref().map(CacheRebuild::progress)
        )
    });
    assert!(geometry.cache.rebuild.is_none(), "completed rebuild clears active state");

    let target_entity = view
        .objects()
        .find(|object| object.detail().summary.id == Uuid::from_u128(1))
        .expect("updated object exists")
        .detail()
        .summary
        .entity;
    let cached_index = geometry.cache.objects.get(&target_entity).copied().expect("updated object is cached");
    assert_eq!(
        geometry.cache.items.get(cached_index).expect("cached item exists").position,
        DVec3::new(10.0, f64::from(completed as f32 * 0.01), 0.0),
        "the change from the finalizing turn is reflected in the cache"
    );

    let follow_up_turn = completed + 1;
    let follow_up_y = follow_up_turn as f32 * 0.01;
    let mut follow_up = ObjectObservation::new(
        UpdateSource::new(region, 1_100 + follow_up_turn, OrderEvidence::Ordered(1_100 + u64::from(follow_up_turn)), 0),
        Uuid::from_u128(1),
        NonZeroU32::new(1).expect("object local id"),
        Kind::Object,
        ParentUpdate::Root,
    );
    follow_up.pose = Some(Pose { position: Some(Vec3::new(10.0, follow_up_y, 0.0)), rotation: Some(Quat::IDENTITY) });
    follow_up.scale = Some(Vec3::ONE);
    follow_up.shape = FieldUpdate::Set(Shape::Prim(PrimShape::default()));
    follow_up.appearance = FieldUpdate::Set(Appearance::Surface);
    follow_up.surface_appearance = Some(SurfaceAppearance::new(FaceAppearance::default(), Vec::new()).expect("fixture appearance"));
    let _ = world.observe_object(follow_up).expect("post-finalize update applies");
    scene.notify_world_change();
    fixtures::settle(&world, &mut scene, &mut view);

    let incremental = geometry.update_cache_for_frame(&view, false);
    assert!(!incremental.rebuild_started && !incremental.rebuild_pending, "post-finalize update uses the incremental path");
    let cached_index = geometry.cache.objects.get(&target_entity).copied().expect("updated object remains cached");
    assert_eq!(
        geometry.cache.items.get(cached_index).expect("cached item exists").position,
        DVec3::new(10.0, f64::from(follow_up_y), 0.0),
        "post-finalize object change is reflected in the cache without losing updates"
    );
}

#[test]
fn rebuild_finalizes_under_visibility_churn() {
    let (device, queue) = Device::noop(&DeviceDescriptor::default());
    let mut geometry = GeometryRenderer::new(&device, &queue, TextureFormat::Rgba8UnormSrgb, Limits::default());
    let count = 1_100_u32;
    let (mut world, region, mut scene, mut view) = removable_object_scene(count, 1_024);

    let initial = geometry.update_cache_for_frame(&view, false);
    assert!(initial.rebuild_started, "first frame starts a geometry rebuild");
    assert!(!initial.rebuild_completed, "1,100 objects require more than one rebuild frame");

    let mut completed = None;
    for turn in 1..1_000_u32 {
        let visibility_before = view.visibility_version();
        let order = u64::from(count) + u64::from(turn);
        let _ = world
            .remove_object(
                UpdateSource::new(region, count + turn, OrderEvidence::Ordered(order), 0),
                NonZeroU32::new(turn).expect("removed local id"),
            )
            .expect("object removal applies");
        scene.notify_world_change();
        fixtures::settle(&world, &mut scene, &mut view);
        assert_ne!(view.visibility_version(), visibility_before, "each removal advances the visibility version");

        let update = geometry.update_cache_for_frame(&view, false);
        if update.rebuild_completed {
            completed = Some(turn);
            break;
        }
    }

    let removed = completed.unwrap_or_else(|| {
        panic!(
            "geometry rebuild never finalized while visibility kept changing: {:?}",
            geometry.cache.rebuild.as_ref().map(CacheRebuild::progress)
        )
    });
    let settled = geometry.update_cache_for_frame(&view, false);
    assert!(!settled.rebuild_pending, "a quiet frame after the rebuild starts no new work");
    let live = usize::try_from(count - removed).expect("live count fits usize");
    assert_eq!(geometry.cache.objects.len(), live, "every removed object leaves the cache once the scene settles");
}

#[test]
fn layout_commits_under_removal_churn() {
    let (device, queue) = Device::noop(&DeviceDescriptor::default());
    let mut geometry = GeometryRenderer::new(&device, &queue, TextureFormat::Rgba8UnormSrgb, Limits::default());
    let count = 1_500_u32;
    let (mut world, region, mut scene, mut view) = removable_object_scene(count, 1_024);
    let camera = Camera::new(DVec3::ZERO, Vec3::X, 1.0, [128, 128]).expect("fixture camera");
    let frame = |geometry: &mut GeometryRenderer, view: &SceneView| {
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
        geometry.prepare(&device, &mut encoder, view, None, camera, [128, 128], None);
    };

    let expected = usize::try_from(count).expect("count fits usize");
    for _ in 0..10_000 {
        frame(&mut geometry, &view);
        if geometry.cache.visible.len() == expected
            && geometry.draw_list.valid()
            && !geometry.stats.layout_pending
            && !geometry.stats.rebuild_active
            && !geometry.stats.rebuild_pending
            && geometry.stats.pending_meshes == 0
            && !geometry.layout_required
        {
            break;
        }
    }
    assert!(geometry.draw_list.valid(), "initial scene settles to a valid layout");
    assert!(!geometry.stats.layout_pending, "initial scene finishes its layout");
    assert_eq!(geometry.cache.visible.len(), expected, "every fixture object becomes visible");

    let committed_before = geometry.layout_counts.committed;
    let entering_id = count + 1;
    let mut observation = ObjectObservation::new(
        UpdateSource::new(region, entering_id, OrderEvidence::Ordered(u64::from(entering_id)), 0),
        Uuid::from_u128(u128::from(entering_id)),
        NonZeroU32::new(entering_id).expect("entering local id"),
        Kind::Object,
        ParentUpdate::Root,
    );
    observation.pose = Some(Pose { position: Some(Vec3::new(10.0, 0.0, 0.0)), rotation: Some(Quat::IDENTITY) });
    observation.scale = Some(Vec3::ONE);
    observation.shape = FieldUpdate::Set(Shape::Prim(PrimShape::default()));
    observation.appearance = FieldUpdate::Set(Appearance::Surface);
    observation.surface_appearance = Some(SurfaceAppearance::new(FaceAppearance::default(), Vec::new()).expect("fixture appearance"));
    let _ = world.observe_object(observation).expect("entering object applies");
    scene.notify_world_change();
    fixtures::settle(&world, &mut scene, &mut view);

    frame(&mut geometry, &view);
    assert!(geometry.stats.layout_pending, "entering item starts a multi-frame layout");

    let mut removed_meshes = Vec::new();
    for turn in 1..=1_000_u32 {
        if !geometry.stats.layout_pending {
            break;
        }
        let target_uuid = Uuid::from_u128(u128::from(turn));
        let target = view.objects().find(|object| object.detail().summary.id == target_uuid).expect("visible object exists");
        let entity = target.detail().summary.entity;
        let mesh_id = target.mesh().expect("object has mesh").1.id();
        let cached_index = geometry.cache.objects.get(&entity).copied().expect("object is cached");
        assert!(geometry.cache.visible.contains(&cached_index), "removed object is currently visible");
        removed_meshes.push(mesh_id);

        let order = u64::from(entering_id) + u64::from(turn);
        let _ = world
            .remove_object(
                UpdateSource::new(region, entering_id + turn, OrderEvidence::Ordered(order), 0),
                NonZeroU32::new(turn).expect("removed local id"),
            )
            .expect("object removal applies");
        scene.notify_world_change();
        fixtures::settle(&world, &mut scene, &mut view);

        frame(&mut geometry, &view);
        if geometry.layout_counts.committed > committed_before {
            break;
        }
    }

    assert!(!removed_meshes.is_empty(), "at least one visible object was removed while layout was pending");
    assert!(
        geometry.layout_counts.committed > committed_before,
        "layout must commit under removal churn (committed: {}, stale: {}, pending: {})",
        geometry.layout_counts.committed,
        geometry.layout_counts.stale,
        geometry.stats.layout_pending
    );
    assert_eq!(geometry.layout_counts.stale, 0, "removals must not stale a pending layout");
    for mesh_id in removed_meshes {
        for draw in geometry.draw_list.draws().iter().filter(|draw| draw.mesh == mesh_id) {
            for slot in draw.first..draw.first + draw.count {
                let transform = geometry.draw_list.instance_transform(slot).expect("committed draw slot has transform bytes");
                assert!(transform.iter().all(|byte| *byte == 0), "removed object mesh {mesh_id:?} still draws at slot {slot}");
            }
        }
    }
}

#[test]
fn incremental_churn_avoids_full_rebuild() {
    let (device, queue) = Device::noop(&DeviceDescriptor::default());
    let mut geometry = GeometryRenderer::new(&device, &queue, TextureFormat::Rgba8UnormSrgb, Limits::default());
    let (mut world, region, mut scene, mut view) = removable_object_scene(33, 64);
    let camera = membership_camera(0.0, 256.0);
    scene.set_camera(camera);
    fixtures::settle(&world, &mut scene, &mut view);

    let step = |geometry: &mut GeometryRenderer, view: &SceneView, camera: Camera| {
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
        geometry.prepare(&device, &mut encoder, view, None, camera, [128, 128], None);
    };

    for _ in 0..256 {
        step(&mut geometry, &view, camera);
        if !geometry.stats.rebuild_pending && geometry.stats.pending_meshes == 0 {
            break;
        }
    }
    assert!(!geometry.stats.rebuild_pending, "initial scene must settle");
    let before = geometry.stats.full_range_rebuilds;
    let mut order = 100u64;
    let mut next_source = || {
        let current = order;
        order += 1;
        UpdateSource::new(region, current as u32, OrderEvidence::Ordered(current), 0)
    };

    let inserted = NonZeroU32::new(100).expect("inserted local id");
    let _ = world.observe_object(membership_observation(next_source(), 100, inserted, 0, true, 1)).expect("insert applies");
    scene.notify_world_change();
    fixtures::settle(&world, &mut scene, &mut view);
    step(&mut geometry, &view, camera);
    assert_eq!(geometry.stats.full_range_rebuilds, before, "insert must not trigger a full range rebuild");

    let removed = NonZeroU32::new(1).expect("removed local id");
    let _ = world.remove_object(next_source(), removed).expect("remove applies");
    scene.notify_world_change();
    fixtures::settle(&world, &mut scene, &mut view);
    step(&mut geometry, &view, camera);
    assert_eq!(geometry.stats.full_range_rebuilds, before, "remove must not trigger a full range rebuild");

    let replaced = NonZeroU32::new(2).expect("replaced local id");
    let mut patch = ObjectPatch::new(next_source(), replaced);
    patch.shape = FieldUpdate::Set(membership_shape(7));
    let _ = world.patch_object(patch).expect("replace applies");
    scene.notify_world_change();
    fixtures::settle(&world, &mut scene, &mut view);
    for _ in 0..4 {
        step(&mut geometry, &view, camera);
    }
    assert_eq!(geometry.stats.full_range_rebuilds, before, "replace and promote must not trigger a full range rebuild");

    let id_changed = NonZeroU32::new(3).expect("id-changed local id");
    let _ = world.observe_object(membership_observation(next_source(), 200, id_changed, 3, true, 2)).expect("id change applies");
    scene.notify_world_change();
    fixtures::settle(&world, &mut scene, &mut view);
    step(&mut geometry, &view, camera);
    assert_eq!(geometry.stats.full_range_rebuilds, before, "id change must not trigger a full range rebuild");

    for offset in 0..10u32 {
        let local = NonZeroU32::new(300 + offset).expect("batch local id");
        let _ = world
            .observe_object(membership_observation(next_source(), 300 + offset, local, offset as usize, true, (offset % 8) as u8))
            .expect("batch insert applies");
    }
    scene.notify_world_change();
    fixtures::settle(&world, &mut scene, &mut view);
    step(&mut geometry, &view, camera);
    assert_eq!(geometry.stats.full_range_rebuilds, before, "batch merge must not trigger a full range rebuild");

    let moved_camera = membership_camera(RANGE_MARGIN, 256.0);
    step(&mut geometry, &view, moved_camera);
    assert_eq!(geometry.stats.full_range_rebuilds, before + 1, "camera range move must trigger a full range rebuild");
}

fn removable_object_scene(count: u32, tombstones: usize) -> (World, Region, Reconciler, SceneView) {
    let capacity = usize::try_from(count).expect("object count fits usize").next_power_of_two();
    let mut world = World::new(WorldLimits {
        max_regions: 1,
        max_entities: capacity,
        max_entities_per_region: capacity,
        max_tombstones_per_region: tombstones,
        max_tombstones: tombstones,
        max_tombstone_bytes_per_region: WorldLimits::tombstone_bytes_for_count(tombstones),
        max_tombstone_bytes: WorldLimits::tombstone_bytes_for_count(tombstones),
        max_journal_entries: 16,
        max_journal_changes: 64,
        max_region_name_bytes: 64,
        max_recovery_targets: capacity,
    });
    let region = world.register_region().expect("fixture region registers");
    let _ = world.patch_region(region, RegionInfo { origin: Some(DVec3::ZERO), ..Default::default() }).expect("fixture origin applies");
    for id in 1..=count {
        let mut observation = ObjectObservation::new(
            UpdateSource::new(region, id, OrderEvidence::Ordered(u64::from(id)), 0),
            Uuid::from_u128(u128::from(id)),
            NonZeroU32::new(id).expect("fixture local id"),
            Kind::Object,
            ParentUpdate::Root,
        );
        observation.pose = Some(Pose { position: Some(Vec3::new(10.0, 0.0, 0.0)), rotation: Some(Quat::IDENTITY) });
        observation.scale = Some(Vec3::ONE);
        observation.shape = FieldUpdate::Set(Shape::Prim(PrimShape {
            path_scale_x: u8::try_from(100 + (id % 100)).expect("scale x fits u8"),
            path_scale_y: u8::try_from(100 + ((id / 100) % 100)).expect("scale y fits u8"),
            ..PrimShape::default()
        }));
        observation.appearance = FieldUpdate::Set(Appearance::Surface);
        observation.surface_appearance = Some(SurfaceAppearance::new(FaceAppearance::default(), Vec::new()).expect("fixture appearance"));
        assert_matches!(world.observe_object(observation).expect("fixture object applies").outcome, world::ApplyOutcome::Introduced(_));
    }
    let (mut scene, mut view) = Reconciler::new(Budget::default());
    scene.set_camera(Camera::new(DVec3::ZERO, Vec3::X, 1.0, [128, 128]).expect("fixture camera"));
    fixtures::settle(&world, &mut scene, &mut view);
    assert_eq!(view.object_count(), usize::try_from(count).expect("object count fits usize"));
    (world, region, scene, view)
}

fn ordered_ids(cache: &mut FrameCache) -> Vec<ItemId> {
    cache.rebuild_item_order();
    cache.item_order.iter().map(|index| cache.items.get(*index).expect("ordered item exists").id).collect()
}

fn item(id: ItemId, mesh: &SharedMesh, region: Region) -> CachedItem {
    let position = DVec3::ZERO;
    let rotation = Quat::IDENTITY;
    let scale = Vec3::ONE;
    CachedItem {
        id,
        entity: None,
        region,
        mesh: mesh.clone(),
        info: mesh_info(mesh),
        position,
        rotation,
        scale,
        invert_normals: false,
        replacement: None,
        transform: instance_base(position, rotation, scale, false, DVec3::ZERO),
        pickable: true,
        shading: ShadingMode::Surface,
        terrain_textures: None,
        terrain_composition: None,
        surface_kind: None,
        source: None,
        faces: Vec::new(),
        animated_faces: Vec::new(),
        animation_deadline: None,
        parameters_dirty: false,
    }
}

const MOTION_SLOTS: usize = 8;

#[derive(Clone, Copy, Debug)]
enum MotionOp {
    Add { slot: usize, parent: Option<usize>, moving: bool, cached: bool },
    Remove { slot: usize },
    Reparent { slot: usize, parent: Option<usize> },
    SetMotion { slot: usize, velocity_x: i8, omega_z: i8 },
    Idle,
}

fn motion_op_strategy() -> impl Strategy<Value = MotionOp> {
    let slot = 0..MOTION_SLOTS;
    let parent = prop::option::of(0..MOTION_SLOTS);
    prop_oneof![
        3 => (slot.clone(), parent.clone(), any::<bool>(), any::<bool>())
            .prop_map(|(slot, parent, moving, cached)| MotionOp::Add { slot, parent, moving, cached }),
        2 => slot.clone().prop_map(|slot| MotionOp::Remove { slot }),
        3 => (slot.clone(), parent).prop_map(|(slot, parent)| MotionOp::Reparent { slot, parent }),
        4 => (slot, -1i8..=1i8, -1i8..=1i8).prop_map(|(slot, velocity_x, omega_z)| MotionOp::SetMotion { slot, velocity_x, omega_z }),
        1 => Just(MotionOp::Idle),
    ]
}

fn creates_cycle(parents: &[Option<usize>; MOTION_SLOTS], child: usize, candidate_parent: usize) -> bool {
    let mut cursor = Some(candidate_parent);
    for _ in 0..=MOTION_SLOTS {
        let Some(current) = cursor else { return false };
        if current == child {
            return true;
        }
        cursor = parents[current];
    }
    true
}

fn expected_moving_entities(geometry: &GeometryRenderer, view: &SceneView) -> HashSet<Entity> {
    geometry
        .cache
        .items
        .iter()
        .filter_map(|(_, item)| item.entity.filter(|entity| view.object_is_live(*entity)))
        .filter(|entity| motion::needs_evaluation(view, *entity))
        .collect()
}

fn has_changed_ancestor(view: &SceneView, entity: Entity, changed: &HashSet<Entity>) -> bool {
    let mut ancestor = view.object(entity).and_then(|object| match object.detail().summary.parent {
        Parent::Resolved(parent) => Some(parent),
        Parent::Root | Parent::Unknown | Parent::Pending { .. } => None,
    });
    for _ in 0..motion::MAX_PARENT_EDGES {
        let Some(current) = ancestor else { return false };
        if changed.contains(&current) {
            return true;
        }
        ancestor = view.object(current).and_then(|object| match object.detail().summary.parent {
            Parent::Resolved(parent) => Some(parent),
            Parent::Root | Parent::Unknown | Parent::Pending { .. } => None,
        });
    }
    false
}

fn expected_motion_entities(
    geometry: &GeometryRenderer,
    view: &SceneView,
    previous_moving: &HashSet<Entity>,
    motion_changed: &HashSet<Entity>,
) -> HashSet<Entity> {
    geometry
        .cache
        .items
        .iter()
        .filter_map(|(_, item)| item.entity.filter(|entity| view.object_is_live(*entity)))
        .filter(|entity| {
            motion::needs_evaluation(view, *entity)
                || previous_moving.contains(entity)
                || has_changed_ancestor(view, *entity, motion_changed)
        })
        .collect()
}

#[test]
fn uncached_intermediate_propagates_motion() {
    let (device, queue) = Device::noop(&DeviceDescriptor::default());
    let mut geometry = GeometryRenderer::new(&device, &queue, TextureFormat::Rgba8UnormSrgb, Limits::default());
    let mut world = World::new(WorldLimits {
        max_regions: 1,
        max_entities: 16,
        max_entities_per_region: 16,
        max_tombstones_per_region: 16,
        max_tombstones: 16,
        max_tombstone_bytes_per_region: WorldLimits::tombstone_bytes_for_count(16),
        max_tombstone_bytes: WorldLimits::tombstone_bytes_for_count(16),
        max_journal_entries: 32,
        max_journal_changes: 64,
        max_region_name_bytes: 64,
        max_recovery_targets: 16,
    });
    let region = world.register_region().expect("fixture region registers");
    let _ = world.patch_region(region, RegionInfo { origin: Some(DVec3::ZERO), ..Default::default() }).expect("fixture origin applies");
    let camera = Camera::new(DVec3::ZERO, Vec3::X, 1.0, [128, 128]).expect("fixture camera");
    let (mut scene, mut view) = Reconciler::new(Budget::default());
    scene.set_camera(camera);

    let mut order = 1u64;
    let mut next_source = || {
        let current = order;
        order += 1;
        UpdateSource::new(region, current as u32, OrderEvidence::Ordered(current), 0)
    };
    let root_local = NonZeroU32::new(1).expect("root local id");
    let mid_local = NonZeroU32::new(2).expect("intermediate local id");
    let child_local = NonZeroU32::new(3).expect("child local id");

    let mut root = ObjectObservation::new(next_source(), Uuid::from_u128(1), root_local, Kind::Object, ParentUpdate::Root);
    root.pose = Some(Pose { position: Some(Vec3::new(10.0, 0.0, 0.0)), rotation: Some(Quat::IDENTITY) });
    root.scale = Some(Vec3::ONE);
    let _ = world.observe_object(root).expect("root adds");

    let mut mid = ObjectObservation::new(next_source(), Uuid::from_u128(2), mid_local, Kind::Object, ParentUpdate::Local(root_local));
    mid.pose = Some(Pose { position: Some(Vec3::new(1.0, 0.0, 0.0)), rotation: Some(Quat::IDENTITY) });
    mid.scale = Some(Vec3::ONE);
    let _ = world.observe_object(mid).expect("intermediate adds");

    let mut child = ObjectObservation::new(next_source(), Uuid::from_u128(3), child_local, Kind::Object, ParentUpdate::Local(mid_local));
    child.pose = Some(Pose { position: Some(Vec3::new(1.0, 0.0, 0.0)), rotation: Some(Quat::IDENTITY) });
    child.scale = Some(Vec3::ONE);
    child.shape = FieldUpdate::Set(Shape::Prim(PrimShape::default()));
    child.appearance = FieldUpdate::Set(Appearance::Surface);
    child.surface_appearance = Some(SurfaceAppearance::new(FaceAppearance::default(), Vec::new()).expect("fixture appearance"));
    let _ = world.observe_object(child).expect("child adds");

    fixtures::settle(&world, &mut scene, &mut view);
    let root_entity = world.entity(Uuid::from_u128(1)).expect("root entity");
    let mid_entity = world.entity(Uuid::from_u128(2)).expect("intermediate entity");
    let child_entity = world.entity(Uuid::from_u128(3)).expect("child entity");

    let step_frame = |geometry: &mut GeometryRenderer, view: &SceneView| {
        for _ in 0..64 {
            let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
            geometry.prepare(&device, &mut encoder, view, None, camera, [128, 128], None);
            if !geometry.stats.rebuild_pending {
                break;
            }
        }
        assert!(!geometry.stats.rebuild_pending);
    };

    step_frame(&mut geometry, &view);
    assert!(!geometry.cache.objects.contains_key(&root_entity), "root has no cached item");
    assert!(!geometry.cache.objects.contains_key(&mid_entity), "intermediate has no cached item");
    assert!(geometry.cache.objects.contains_key(&child_entity), "child is cached");
    assert!(geometry.moving_entities.is_empty());

    let mut start = ObjectPatch::new(next_source(), root_local);
    start.linear_motion = LinearMotion { velocity: Some(Vec3::X), acceleration: None };
    let _ = world.patch_object(start).expect("root starts moving");
    scene.notify_world_change();
    fixtures::settle(&world, &mut scene, &mut view);
    step_frame(&mut geometry, &view);
    assert_eq!(geometry.moving_entities, HashSet::from([child_entity]), "cached child follows moving root through uncached intermediate");
    assert_eq!(geometry.motion_entities, vec![child_entity]);

    let mut stop = ObjectPatch::new(next_source(), root_local);
    stop.linear_motion = LinearMotion { velocity: Some(Vec3::ZERO), acceleration: None };
    let _ = world.patch_object(stop).expect("root stops moving");
    scene.notify_world_change();
    fixtures::settle(&world, &mut scene, &mut view);
    step_frame(&mut geometry, &view);
    assert!(geometry.moving_entities.is_empty(), "cached child stops when root stops");
    assert_eq!(geometry.motion_entities, vec![child_entity], "stopped root still repositions cached child");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn incremental_motion_matches_full_scan(ops in prop::collection::vec(motion_op_strategy(), 1..40)) {
        let (device, queue) = Device::noop(&DeviceDescriptor::default());
        let mut geometry = GeometryRenderer::new(&device, &queue, TextureFormat::Rgba8UnormSrgb, Limits::default());
        let mut world = World::new(WorldLimits {
            max_regions: 1,
            max_entities: 128,
            max_entities_per_region: 128,
            max_tombstones_per_region: 128,
            max_tombstones: 128,
            max_tombstone_bytes_per_region: WorldLimits::tombstone_bytes_for_count(128),
            max_tombstone_bytes: WorldLimits::tombstone_bytes_for_count(128),
            max_journal_entries: 128,
            max_journal_changes: 512,
            max_region_name_bytes: 64,
            max_recovery_targets: 128,
        });
        let region = world.register_region().expect("fixture region registers");
        let _ = world.patch_region(region, RegionInfo { origin: Some(DVec3::ZERO), ..Default::default() }).expect("fixture origin applies");
        let camera = Camera::new(DVec3::ZERO, Vec3::X, 1.0, [128, 128]).expect("fixture camera");
        let (mut scene, mut view) = Reconciler::new(Budget::default());
        scene.set_camera(camera);
        fixtures::settle(&world, &mut scene, &mut view);

        let mut live_ids: [Option<NonZeroU32>; MOTION_SLOTS] = [None; MOTION_SLOTS];
        let mut parents: [Option<usize>; MOTION_SLOTS] = [None; MOTION_SLOTS];
        let mut next_id = 1u32;
        let mut order = 1u64;
        let mut next_source = || {
            let current = order;
            order += 1;
            UpdateSource::new(region, current as u32, OrderEvidence::Ordered(current), 0)
        };

        let prepare_until_settled = |geometry: &mut GeometryRenderer, view: &SceneView| {
            for _ in 0..64 {
                let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
                geometry.prepare(&device, &mut encoder, view, None, camera, [128, 128], None);
                if !geometry.stats.rebuild_pending {
                    break;
                }
            }
            assert!(!geometry.stats.rebuild_pending, "motion test frame must settle");
        };

        prepare_until_settled(&mut geometry, &view);

        for (step, op) in ops.into_iter().enumerate() {
            let version_before = view.version();
            let previous_moving = geometry.moving_entities.clone();
            match op {
                MotionOp::Add { slot, parent, moving, cached } => {
                    if live_ids[slot].is_some() {
                        continue;
                    }
                    let id = next_id;
                    next_id += 1;
                    let local_id = NonZeroU32::new(id).expect("non-zero local id");
                    let chosen_parent = parent.filter(|p| *p != slot && live_ids[*p].is_some());
                    let parent_update = match chosen_parent.and_then(|p| live_ids[p]) {
                        Some(parent_local_id) => ParentUpdate::Local(parent_local_id),
                        None => ParentUpdate::Root,
                    };
                    let mut observation = ObjectObservation::new(
                        next_source(),
                        Uuid::from_u128(u128::from(id)),
                        local_id,
                        Kind::Object,
                        parent_update,
                    );
                    observation.pose = Some(Pose {
                        position: Some(Vec3::new(10.0 + slot as f32, 0.0, 0.0)),
                        rotation: Some(Quat::IDENTITY),
                    });
                    observation.scale = Some(Vec3::ONE);
                    if cached {
                        observation.shape = FieldUpdate::Set(Shape::Prim(PrimShape::default()));
                        observation.appearance = FieldUpdate::Set(Appearance::Surface);
                        observation.surface_appearance =
                            Some(SurfaceAppearance::new(FaceAppearance::default(), Vec::new()).expect("fixture appearance"));
                    }
                    if moving {
                        observation.linear_motion = Some(LinearMotion { velocity: Some(Vec3::X), acceleration: None });
                    }
                    let _ = world.observe_object(observation).expect("object add applies");
                    live_ids[slot] = Some(local_id);
                    parents[slot] = chosen_parent;
                }
                MotionOp::Remove { slot } => {
                    let Some(local_id) = live_ids[slot].take() else { continue };
                    let _ = world.remove_object(next_source(), local_id).expect("object removal applies");
                    parents[slot] = None;
                    for child_parent in &mut parents {
                        if *child_parent == Some(slot) {
                            *child_parent = None;
                        }
                    }
                }
                MotionOp::Reparent { slot, parent } => {
                    let Some(local_id) = live_ids[slot] else { continue };
                    let chosen_parent = parent.filter(|p| live_ids[*p].is_some() && !creates_cycle(&parents, slot, *p));
                    let parent_update = match chosen_parent.and_then(|p| live_ids[p]) {
                        Some(parent_local_id) => ParentUpdate::Local(parent_local_id),
                        None => ParentUpdate::Root,
                    };
                    let mut patch = ObjectPatch::new(next_source(), local_id);
                    patch.parent = Some(parent_update);
                    let _ = world.patch_object(patch).expect("reparent applies");
                    parents[slot] = chosen_parent;
                }
                MotionOp::SetMotion { slot, velocity_x, omega_z } => {
                    let Some(local_id) = live_ids[slot] else { continue };
                    let mut patch = ObjectPatch::new(next_source(), local_id);
                    patch.linear_motion = LinearMotion {
                        velocity: Some(Vec3::new(f32::from(velocity_x), 0.0, 0.0)),
                        acceleration: None,
                    };
                    patch.angular_velocity = Some(Vec3::new(0.0, 0.0, f32::from(omega_z)));
                    let _ = world.patch_object(patch).expect("motion patch applies");
                }
                MotionOp::Idle => {}
            }

            scene.notify_world_change();
            fixtures::settle(&world, &mut scene, &mut view);

            let mut incremental = false;
            let mut motion_changed = HashSet::new();
            if let Some(changes) = view.changes_since(&version_before) {
                incremental = true;
                for change in changes {
                    if change.full || change.reconcile_all || !change.retired.is_empty() {
                        incremental = false;
                        break;
                    }
                    motion_changed.extend(change.motion_changed.iter().copied());
                }
            }
            let same_frame = geometry.cache.version.as_ref() == Some(&view.version());
            let mut rebuild_ran = false;
            for _ in 0..64 {
                let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
                geometry.prepare(&device, &mut encoder, &view, None, camera, [128, 128], None);
                if !geometry.stats.rebuild_pending {
                    break;
                }
                rebuild_ran = true;
            }
            assert!(!geometry.stats.rebuild_pending, "motion test frame must settle");

            let expected = expected_moving_entities(&geometry, &view);
            prop_assert_eq!(
                &geometry.moving_entities,
                &expected,
                "moving_entities mismatch at step {} ({:?})",
                step,
                op
            );
            if incremental && !rebuild_ran && !same_frame {
                let actual_motion: HashSet<Entity> = geometry.motion_entities.iter().copied().collect();
                let expected_motion = expected_motion_entities(&geometry, &view, &previous_moving, &motion_changed);
                prop_assert_eq!(
                    actual_motion,
                    expected_motion,
                    "motion_entities mismatch at step {} ({:?})",
                    step,
                    op
                );
            }
        }
    }

    #[test]
    fn membership_matches_full_rebuild(ops in prop::collection::vec(membership_op_strategy(), 1..48)) {
        let (device, queue) = Device::noop(&DeviceDescriptor::default());
        let mut geometry = GeometryRenderer::new(&device, &queue, TextureFormat::Rgba8UnormSrgb, Limits::default());
        let mut world = World::new(WorldLimits {
            max_regions: 1,
            max_entities: 256,
            max_entities_per_region: 256,
            max_tombstones_per_region: 256,
            max_tombstones: 256,
            max_tombstone_bytes_per_region: WorldLimits::tombstone_bytes_for_count(256),
            max_tombstone_bytes: WorldLimits::tombstone_bytes_for_count(256),
            max_journal_entries: 128,
            max_journal_changes: 512,
            max_region_name_bytes: 64,
            max_recovery_targets: 256,
        });
        let region = world.register_region().expect("fixture region registers");
        let _ = world.patch_region(region, RegionInfo { origin: Some(DVec3::ZERO), ..Default::default() }).expect("fixture origin applies");
        let mut camera = membership_camera(0.0, 128.0);
        let (mut scene, mut view) = Reconciler::new(Budget::default());
        scene.set_camera(camera);
        fixtures::settle(&world, &mut scene, &mut view);

        let mut live_ids: [Option<NonZeroU32>; MEMBERSHIP_SLOTS] = [None; MEMBERSHIP_SLOTS];
        let mut next_id = 1u32;
        let mut order = 1u64;
        let mut next_source = || {
            let current = order;
            order += 1;
            UpdateSource::new(region, current as u32, OrderEvidence::Ordered(current), 0)
        };

        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
        geometry.prepare(&device, &mut encoder, &view, None, camera, [128, 128], None);

        for (step, op) in ops.into_iter().enumerate() {
            match op {
                MembershipOp::Insert { slot, near, shape_variant } => {
                    if live_ids[slot].is_some() {
                        continue;
                    }
                    let id = next_id;
                    next_id += 1;
                    let local_id = NonZeroU32::new(id).expect("non-zero local id");
                    let observation = membership_observation(next_source(), id, local_id, slot, near, shape_variant);
                    let _ = world.observe_object(observation).expect("object insert applies");
                    live_ids[slot] = Some(local_id);
                }
                MembershipOp::Remove { slot } => {
                    let Some(local_id) = live_ids[slot].take() else { continue };
                    let _ = world.remove_object(next_source(), local_id).expect("object removal applies");
                }
                MembershipOp::ReplaceMesh { slot, shape_variant } => {
                    let Some(local_id) = live_ids[slot] else { continue };
                    let mut patch = ObjectPatch::new(next_source(), local_id);
                    patch.shape = FieldUpdate::Set(membership_shape(shape_variant));
                    let _ = world.patch_object(patch).expect("shape patch applies");
                }
                MembershipOp::ReplaceId { slot, near, shape_variant } => {
                    let Some(local_id) = live_ids[slot] else { continue };
                    let id = next_id;
                    next_id += 1;
                    let observation = membership_observation(next_source(), id, local_id, slot, near, shape_variant);
                    let _ = world.observe_object(observation).expect("id replacement applies");
                }
                MembershipOp::MovePose { slot, near } => {
                    let Some(local_id) = live_ids[slot] else { continue };
                    let mut patch = ObjectPatch::new(next_source(), local_id);
                    patch.pose = Some(Pose { position: Some(membership_position(slot, near)), rotation: Some(Quat::IDENTITY) });
                    let _ = world.patch_object(patch).expect("pose patch applies");
                }
                MembershipOp::MoveCamera { x_step, wide_draw } => {
                    let x = f64::from(x_step) * (RANGE_MARGIN * 0.4);
                    let draw_distance = if wide_draw { 1024.0 } else { 128.0 };
                    camera = membership_camera(x, draw_distance);
                    scene.set_camera(camera);
                }
                MembershipOp::BatchChurn { remove_mask, add_mask, near, shape_variant } => {
                    for (slot, entry) in live_ids.iter_mut().enumerate() {
                        if (remove_mask & (1u16 << slot)) != 0
                            && let Some(local_id) = entry.take()
                        {
                            let _ = world.remove_object(next_source(), local_id).expect("batch removal applies");
                        }
                    }
                    for (slot, entry) in live_ids.iter_mut().enumerate() {
                        if (add_mask & (1u16 << slot)) != 0 && entry.is_none() {
                            let id = next_id;
                            next_id += 1;
                            let local_id = NonZeroU32::new(id).expect("non-zero local id");
                            let observation = membership_observation(
                                next_source(),
                                id,
                                local_id,
                                slot,
                                near,
                                shape_variant.wrapping_add(slot as u8),
                            );
                            let _ = world.observe_object(observation).expect("batch insert applies");
                            *entry = Some(local_id);
                        }
                    }
                }
                MembershipOp::StepFrame => {}
            }

            scene.notify_world_change();
            fixtures::settle(&world, &mut scene, &mut view);

            for frame in 0..2 {
                let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
                geometry.prepare(&device, &mut encoder, &view, None, camera, [128, 128], None);
                if !geometry.stats.rebuild_active
                    && let Some(anchor) = geometry.cache.range_camera
                {
                    let expected_range = expected_range_membership(&geometry, &view, anchor);
                    prop_assert_eq!(
                        &geometry.cache.range,
                        &expected_range,
                        "range mismatch at step {} frame {} ({:?})",
                        step,
                        frame,
                        op
                    );
                    let expected_visible = expected_visible_membership(&geometry, &expected_range);
                    prop_assert_eq!(
                        &geometry.cache.visible,
                        &expected_visible,
                        "visible mismatch at step {} frame {} ({:?})",
                        step,
                        frame,
                        op
                    );
                }
            }
        }
    }
}

const MEMBERSHIP_SLOTS: usize = 16;

#[derive(Clone, Copy, Debug)]
enum MembershipOp {
    Insert { slot: usize, near: bool, shape_variant: u8 },
    Remove { slot: usize },
    ReplaceMesh { slot: usize, shape_variant: u8 },
    ReplaceId { slot: usize, near: bool, shape_variant: u8 },
    MovePose { slot: usize, near: bool },
    MoveCamera { x_step: i8, wide_draw: bool },
    BatchChurn { remove_mask: u16, add_mask: u16, near: bool, shape_variant: u8 },
    StepFrame,
}

fn membership_op_strategy() -> impl Strategy<Value = MembershipOp> {
    let slot = 0..MEMBERSHIP_SLOTS;
    prop_oneof![
        4 => (slot.clone(), any::<bool>(), 0u8..8).prop_map(|(slot, near, shape_variant)| MembershipOp::Insert { slot, near, shape_variant }),
        3 => slot.clone().prop_map(|slot| MembershipOp::Remove { slot }),
        3 => (slot.clone(), 0u8..8).prop_map(|(slot, shape_variant)| MembershipOp::ReplaceMesh { slot, shape_variant }),
        2 => (slot.clone(), any::<bool>(), 0u8..8).prop_map(|(slot, near, shape_variant)| MembershipOp::ReplaceId { slot, near, shape_variant }),
        3 => (slot, any::<bool>()).prop_map(|(slot, near)| MembershipOp::MovePose { slot, near }),
        2 => (-2i8..=2i8, any::<bool>()).prop_map(|(x_step, wide_draw)| MembershipOp::MoveCamera { x_step, wide_draw }),
        2 => (any::<u16>(), any::<u16>(), any::<bool>(), 0u8..8)
            .prop_map(|(remove_mask, add_mask, near, shape_variant)| MembershipOp::BatchChurn { remove_mask, add_mask, near, shape_variant }),
        2 => Just(MembershipOp::StepFrame),
    ]
}

fn membership_camera(x: f64, draw_distance: f64) -> Camera {
    Camera::new(DVec3::new(x, 0.0, 0.0), Vec3::X, 1.0, [128, 128])
        .expect("fixture camera")
        .with_quality(draw_distance, 1.0)
        .expect("fixture camera quality")
}

fn membership_position(slot: usize, near: bool) -> Vec3 {
    let base = if near { 10.0 } else { 600.0 };
    Vec3::new(base + slot as f32, 0.0, 0.0)
}

fn membership_shape(variant: u8) -> Shape {
    Shape::Prim(PrimShape { path_scale_x: 100 + (variant % 8) * 10, ..PrimShape::default() })
}

fn membership_observation(
    source: UpdateSource,
    id: u32,
    local_id: NonZeroU32,
    slot: usize,
    near: bool,
    shape_variant: u8,
) -> ObjectObservation {
    let mut observation = ObjectObservation::new(source, Uuid::from_u128(u128::from(id)), local_id, Kind::Object, ParentUpdate::Root);
    observation.pose = Some(Pose { position: Some(membership_position(slot, near)), rotation: Some(Quat::IDENTITY) });
    observation.scale = Some(Vec3::ONE);
    observation.shape = FieldUpdate::Set(membership_shape(shape_variant));
    observation.appearance = FieldUpdate::Set(Appearance::Surface);
    observation.surface_appearance = Some(SurfaceAppearance::new(FaceAppearance::default(), Vec::new()).expect("fixture appearance"));
    observation
}

fn expected_range_membership(geometry: &GeometryRenderer, view: &SceneView, anchor: Camera) -> Vec<ItemIndex> {
    let mut expected: Vec<(ItemId, ItemIndex)> = geometry
        .cache
        .items
        .iter()
        .filter_map(|(index, item)| (item_is_live(view, item) && in_range(item, anchor)).then_some((item.id, index)))
        .collect();
    expected.sort_unstable_by_key(|(id, _)| *id);
    expected.into_iter().map(|(_, index)| index).collect()
}

fn expected_visible_membership(geometry: &GeometryRenderer, range: &[ItemIndex]) -> Vec<ItemIndex> {
    range
        .iter()
        .copied()
        .filter(|index| {
            geometry.cache.items.get(*index).is_some_and(|item| geometry.meshes.contains_key(&item.mesh.id()) && !item.faces.is_empty())
        })
        .collect()
}
