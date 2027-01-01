//! Stable, persisted definition and occurrence identities.

use serde_json::Value;

use super::CommandSpec;
use crate::schema::sop_manifest::ManifestParams;
use crate::schema::{TypedContract, output_schema_for};
use crate::sop_manifest::{Manifest, snapshot};
use crate::{Result, Session};

const CONTRACT: TypedContract<ManifestParams> = TypedContract::new();

pub static COMMANDS: &[CommandSpec] = &[CommandSpec::new("sop.manifest", "Occurrence Manifest", crate::checked!("sop.manifest", run))
    .icon("list")
    .noundo()
    .contract(&CONTRACT)
    .output(output_schema_for::<Manifest>)
    .params("{} → leaves with persistent body_key and /sc/v1/ occurrence identities; allocates missing keys in the document before saving")];

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    if !p.is_object() {
        return Err(crate::params::bad("sop.manifest", "parameters must be an empty object"));
    }
    serde_json::from_value::<ManifestParams>(p.clone()).map_err(|e| crate::params::bad("sop.manifest", e.to_string()))?;
    serde_json::to_value(snapshot(s)?).map_err(|e| crate::EngineError::Other(e.to_string()))
}
