//! Single-scene, opaque per-occurrence colour and RGB24 identification pictures.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenderBundleParams {
    pub camera: OrthoCamera,
    pub width: u32,
    pub height: u32,
    /// Only these leaf occurrences are visible. IDs follow canonical manifest order.
    pub visible: Vec<OccurrenceStyle>,
    /// A new attempt directory; an existing directory is always refused.
    pub out_dir: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrthoCamera {
    pub target: [f64; 3],
    pub yaw: f64,
    pub pitch: f64,
    #[serde(default)]
    pub roll: f64,
    pub distance: f64,
    /// Orthographic only: must be zero.
    pub fov: f64,
    #[serde(default)]
    pub up: ZUp,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema)]
pub enum ZUp {
    #[default]
    #[serde(rename = "z")]
    Z,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OccurrenceStyle {
    pub occurrence_path: String,
    pub rgb_srgb: [u8; 3],
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RenderBundleResult {
    pub out_dir: String,
    pub color: String,
    pub id: String,
    pub instances: String,
    pub width: u32,
    pub height: u32,
    pub renderer: String,
    pub adapter: String,
    pub samples: u32,
    pub warnings: Vec<String>,
}
