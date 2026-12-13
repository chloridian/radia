mod listing;
mod read;
mod validate;

use std::fmt;

pub use listing::{ProjectScene, ProjectSceneError, find_scene, list_scenes};
pub use read::{Scene, SceneError, SceneModel, read_scene, write_scene};
use serde::{Deserialize, Serialize, Serializer};
use serde_saphyr::FlowSeq;
use uuid::Uuid;
pub use validate::SceneFileProblem;

use crate::registry::AssetId;

pub(crate) const MAX_ENTITIES: usize = 32_768;
pub(crate) const MAX_PARENT_DEPTH: usize = 64;
pub(crate) const MAX_NAME_BYTES: usize = 128;
pub(crate) const MAX_FOV_DEGREES: f32 = 179.0;
pub(crate) const MAX_ILLUMINANCE: f32 = 200_000.0;
pub(crate) const MAX_HDRI_INTENSITY: f32 = 100_000.0;
pub(crate) const MAX_HDRI_ROTATION_DEGREES: f32 = 360.0;
pub(crate) const MAX_CELESTIAL_ANGULAR_DIAMETER_DEGREES: f32 = 45.0;
pub(crate) const MAX_TIME_OF_DAY_SCALE: f32 = 1440.0;
pub(crate) const MAX_TIME_OF_DAY_TILT_DEGREES: f32 = 60.0;
pub(crate) const MAX_CLOUD_COVERAGE: f32 = 1.0;
pub(crate) const MAX_CLOUD_DENSITY: f32 = 2.0;
pub(crate) const MAX_CLOUD_WIND_SPEED: f32 = 100.0;
pub(crate) const MAX_CLOUD_SHADOW_STRENGTH: f32 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Id(Uuid);

impl Id {
    #[must_use]
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for Id {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(formatter)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct SceneFile {
    pub scene_id: AssetId,
    pub scene_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_of_day: Option<TimeOfDay>,
    pub entities: Vec<Entity>,
}

impl SceneFile {
    pub fn to_yaml(&self) -> Result<String, serde_saphyr::SerializeError> {
        serde_saphyr::to_string_with_options(
            self,
            serde_saphyr::ser_options! { compact_list_indent: false },
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct TimeOfDay {
    pub scale: f32,
    pub tilt: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct Entity {
    pub id: Id,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<Transform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh: Option<Mesh>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<Camera>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directional_light: Option<DirectionalLight>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub celestial_body: Option<CelestialBody>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdri_sky: Option<HdriSky>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clouds: Option<Clouds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Id>,
}

impl Entity {
    #[must_use]
    pub fn new(id: Id) -> Self {
        Self {
            id,
            tag: None,
            transform: None,
            mesh: None,
            camera: None,
            directional_light: None,
            celestial_body: None,
            hdri_sky: None,
            clouds: None,
            parent: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct Transform {
    #[serde(serialize_with = "flow")]
    pub translation: [f32; 3],
    #[serde(serialize_with = "flow")]
    pub rotation: [f32; 4],
    #[serde(serialize_with = "flow")]
    pub scale: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct Mesh {
    pub mesh_id: AssetId,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct Camera {
    pub is_main: bool,
    pub fov: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct DirectionalLight {
    #[serde(serialize_with = "flow")]
    pub color: [f32; 3],
    pub illuminance: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct CelestialBody {
    pub angular_diameter: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct HdriSky {
    pub sky_id: AssetId,
    pub intensity: f32,
    pub rotation: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct Clouds {
    pub coverage: f32,
    pub density: f32,
    pub wind_speed: f32,
    pub shadow_strength: f32,
}

fn flow<S: Serializer>(value: &[f32], serializer: S) -> Result<S::Ok, S::Error> {
    FlowSeq(value).serialize(serializer)
}
