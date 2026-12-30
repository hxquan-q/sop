//! Identified GLB preview exported together with its authoritative leaf manifest.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewParams {
    /// A new attempt directory. Existing artifacts are never overwritten.
    pub out_dir: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PreviewResult {
    pub preview: String,
    pub manifest: String,
    pub leaf_count: usize,
    pub units: String,
    pub warnings: Vec<String>,
}
