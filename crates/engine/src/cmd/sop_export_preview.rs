//! Exact manifest-to-GLB mapping at the point each world body is exported.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;
use solidcraft_io::{GlbIdentity, MeshQuality};

use super::CommandSpec;
use crate::params::bad;
use crate::schema::sop_export_preview::{PreviewParams, PreviewResult};
use crate::schema::{TypedContract, output_schema_for};
use crate::{EngineError, Result, Session};

const COMMAND: &str = "sop.export_preview";
const CONTRACT: TypedContract<PreviewParams> = TypedContract::new();

pub static COMMANDS: &[CommandSpec] = &[CommandSpec::new(COMMAND, "Identified Assembly Preview", crate::checked!("sop.export_preview", run))
    .icon("export")
    .noundo()
    .contract(&CONTRACT)
    .output(output_schema_for::<PreviewResult>)
    .params("{out_dir} → model.glb and manifest.json; every mesh node has exact occurrence_path, path_ids and body_key extras; standard quality, one mm/Z-up to m/Y-up conversion root; out_dir must not exist")];

fn run(s: &mut Session, value: &Value) -> Result<Value> {
    let p: PreviewParams = serde_json::from_value(value.clone()).map_err(|e| bad(COMMAND, e.to_string()))?;
    let out = output_directory(COMMAND, &p.out_dir)?;
    crate::sop_manifest::with_snapshot(s, |s, placed, world, manifest| {
        let textured = super::render::textured_bodies(s, COMMAND)?;
        if let Some((body, setup)) = textured.iter().next() {
            return Err(bad(COMMAND, format!("{body}: render setup `{setup}` has an image texture that GLB cannot represent")));
        }
        let identities: BTreeMap<_, _> = manifest
            .leaves
            .iter()
            .map(|leaf| {
                (
                    leaf.world_name.clone(),
                    GlbIdentity { occurrence_path: leaf.occurrence_path.clone(), path_ids: leaf.path_ids.clone(), body_key: leaf.body_key.clone() },
                )
            })
            .collect();
        let opts =
            solidcraft_io::GlbOptions { quality: MeshQuality::Standard, hierarchy: true, glass: super::render::glass_bodies(s, COMMAND, &[])? };
        let bytes = solidcraft_io::export_identified_glb(placed, &s.model.state(), world, &[], &s.doc.name, &opts, &identities)?;
        let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| EngineError::Other(e.to_string()))?;
        let preview = out.join("model.glb");
        let map = out.join("manifest.json");
        publish(COMMAND, out, &[(&preview, &bytes), (&map, &manifest_bytes)])?;
        let result = PreviewResult {
            preview: preview.to_string_lossy().into_owned(),
            manifest: map.to_string_lossy().into_owned(),
            leaf_count: manifest.leaves.len(),
            units: manifest.units,
            warnings: manifest.warnings,
        };
        serde_json::to_value(result).map_err(|e| EngineError::Other(e.to_string()))
    })
}

/// Refuse an existing attempt before meshing. create_dir below owns the final exclusive check.
pub(super) fn output_directory<'a>(cmd: &str, path: &'a str) -> Result<&'a Path> {
    if path.trim().is_empty() {
        return Err(bad(cmd, "out_dir must name a new attempt directory"));
    }
    solidcraft_io::vfs::check_new(path).map_err(|e| EngineError::Other(e.to_string()))?;
    let out = Path::new(path);
    if out.try_exists().map_err(|e| EngineError::Other(format!("{path}: {e}")))? {
        return Err(bad(cmd, format!("out_dir already exists: {path}")));
    }
    Ok(out)
}

/// Prepare everything in memory first and publish the JSON index last. A partial write
/// never leaves an index claiming that the whole bundle is ready.
pub(super) fn publish(command: &str, out: &Path, files: &[(&Path, &[u8])]) -> Result<()> {
    let check = || {
        if solidcraft_doc::progress::cancelled() { Err(EngineError::Cancelled(command.into())) } else { Ok(()) }
    };
    check()?;
    solidcraft_io::vfs::check_new(&out.to_string_lossy()).map_err(|e| EngineError::Other(e.to_string()))?;
    std::fs::create_dir(out).map_err(|e| EngineError::Other(format!("{}: {e}", out.display())))?;
    for (path, content) in files {
        check()?;
        solidcraft_io::vfs::check_new(&path.to_string_lossy()).map_err(|e| EngineError::Other(e.to_string()))?;
        solidcraft_io::safe_write::create_atomic(path, content).map_err(|e| EngineError::Other(format!("{}: {e}", path.display())))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Folder;
    use serde_json::json;

    #[test]
    fn sop_preview_pairs_every_node_with_a_unique_leaf_and_never_replaces_an_attempt() {
        let temp = Folder::new("sop-preview");
        let args = json!({"out_dir":temp.path("view")});
        let mut s = Session { param_check: crate::schema::ParamCheck::Strict, ..Session::default() };
        let part = s.execute("component.create", &json!({"name":"Fixture","grounded":false})).unwrap();
        s.execute("solid.box", &json!({"corner":[0,0,0],"length":2,"width":3,"height":4})).unwrap();
        s.execute("component.activate", &json!({"component":0})).unwrap();
        s.execute("occurrence.copy", &json!({"component":part["component"],"translate":[12,0,0]})).unwrap();
        let result = s.execute(COMMAND, &args).unwrap();
        let manifest: Value = serde_json::from_slice(&std::fs::read(temp.path("view/manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest, s.execute("sop.manifest", &json!({})).unwrap());
        assert_eq!(result["leaf_count"], 2);
        let bytes = std::fs::read(temp.path("view/model.glb")).unwrap();
        assert_eq!(&bytes[..4], b"glTF");
        let len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let model: Value = serde_json::from_slice(&bytes[20..20 + len]).unwrap();
        let mapped: Vec<_> = model["nodes"].as_array().unwrap().iter().filter_map(|n| n.get("extras")).collect();
        assert_eq!(model["meshes"].as_array().unwrap().len(), 1);
        assert_eq!(mapped.len(), 2);
        for leaf in manifest["leaves"].as_array().unwrap() {
            let id = mapped.iter().find(|id| id["occurrence_path"] == leaf["occurrence_path"]).unwrap();
            assert_eq!(id["path_ids"], leaf["path_ids"]);
            assert_eq!(id["body_key"], leaf["body_key"]);
        }
        assert!(s.execute(COMMAND, &args).unwrap_err().to_string().contains("already exists"));
        assert_eq!(std::fs::read(temp.path("view/model.glb")).unwrap(), bytes);
    }

    #[test]
    fn sop_cancel_before_publishing_leaves_no_index_or_directory() {
        let temp = Folder::new("sop-cancel");
        let out = temp.path("cancelled");
        let dir = Path::new(&out);
        let progress = std::sync::Arc::new(solidcraft_doc::progress::Progress::default());
        let result = solidcraft_doc::progress::watch(progress.clone(), || {
            progress.cancel();
            publish(COMMAND, dir, &[(&dir.join("manifest.json"), b"{}")])
        });
        assert!(matches!(result, Err(EngineError::Cancelled(_))));
        assert!(!dir.exists());
    }

    #[test]
    fn sop_file_commands_require_file_access_and_preview_checks_before_writing() {
        let mut s = Session::default();
        for id in [COMMAND, "sop.render_bundle"] {
            assert_eq!(crate::plugin::command_group(id), Some("file"));
            let spec = crate::find_command(id).unwrap();
            assert!(spec.contract.is_some() && spec.output.is_some());
        }
        assert_eq!(crate::plugin::command_group("sop.manifest"), None);
        let temp = Folder::new("sop-empty");
        let output = temp.path("attempt");
        for args in [json!({"out_dir":output}), json!({"out_dir":" "}), json!({"out_dir":output,"extra":true})] {
            assert!(s.execute(COMMAND, &args).is_err());
        }
        assert!(!Path::new(&output).exists());
        assert_eq!(s.doc.metadata.next_body_key(), None);
    }
}
