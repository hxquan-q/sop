//! Stable document-local definition keys and occurrence identities for machine consumers.
//!
//! Canonical paths are `/sc/v1/` plus unpadded base64url of the UTF-8 compact JSON
//! `[path_ids, body_key]`. IDs are unsigned decimal strings; body keys are `bN`.
//! Names never enter this encoding. Matrices are column-major (`matrix[column][row]`).

use std::collections::HashMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use solidcraft_doc::{DefinitionPlacement, Document, IDENTITY, Mat, ModelBody, ModelState};

use crate::{EngineError, Result, Session};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Manifest {
    pub version: String,
    /// Evaluated geometry and boxes use millimetres.
    pub units: String,
    pub leaves: Vec<Leaf>,
    /// Evaluation failures are explicit; missing geometry is not invented.
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Bounds {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Leaf {
    pub occurrence_path: String,
    pub path_ids: Vec<String>,
    pub body_key: String,
    pub world_name: String,
    /// Full u64 component ID, as decimal text (0 is the document root).
    pub component: String,
    pub component_name: String,
    pub definition_name: String,
    pub feature: String,
    /// This occurrence's local component-to-parent transform; identity at the root.
    pub local: Mat,
    /// Component-to-world transform, including live occurrence positions.
    pub world: Mat,
    /// Evaluated body frame to component frame; identity if no legacy offset applies.
    pub body_offset: Mat,
    /// Original definition geometry to the evaluated definition body's frame.
    pub source_transform: Mat,
    /// Evaluated definition body's geometry to world (`world * body_offset`).
    pub geometry_to_world: Mat,
    /// World-space bounds from the exact kernel or mesh body's triangles; null on failure.
    pub bbox: Option<Bounds>,
    pub bbox_method: String,
    pub bbox_error: Option<String>,
}

/// Undo and checkpoints can restore a document from before an ID was issued.
pub(crate) fn retain_issued(s: &mut Session, previous: Option<&solidcraft_doc::BodyKeyHistory>) {
    let next = s.doc.metadata.next_body_key().unwrap_or(1);
    if s.next_sop_body > next {
        let floor = s.next_sop_body;
        s.doc_mut().retain_body_keys(previous, floor);
    } else {
        s.next_sop_body = next;
    }
}

/// Snapshot the evaluated model and persist missing shared definition keys in `s.doc`.
/// Call this before native save when the saved design must carry the manifest identities.
pub fn snapshot(s: &mut Session) -> Result<Manifest> {
    with_snapshot(s, |_, _, _, manifest| Ok(manifest))
}

/// Keep the native document, the preview and the picture on the same placement snapshot.
/// No new keys are installed until the consumer (including any file writes) succeeds.
pub(crate) fn with_snapshot<R>(s: &mut Session, use_snapshot: impl FnOnce(&Session, &Document, &ModelState, Manifest) -> Result<R>) -> Result<R> {
    s.settle_import_checks();
    s.model.settle_feature_checks(true);
    if s.model.is_stale() {
        s.refresh();
    }
    if s.model.has_pending_import_checks() || s.model.checking_features() {
        return Err(EngineError::Other("geometry checks are still pending; retry after evaluation finishes".into()));
    }
    let mut doc = s.placed_document();
    let drag = s.drag_moves();
    if !drag.is_empty() {
        let shown = doc.to_mut();
        for o in &mut shown.occurrences {
            if let Some(m) = drag.get(&o.id) {
                o.transform = *m;
            }
        }
        for pose in &mut shown.assembly.poses {
            if let Some(m) = drag.get(&pose.inner) {
                pose.transform = *m;
            }
        }
    }
    let state = s.model.state();
    let placements = doc.definition_placements(&state)?;
    let world = s.world_state()?;
    let mut bodies = world.bodies_by_name();
    if bodies.len() != world.bodies.len() {
        return Err(EngineError::Other("duplicate world-body names in manifest".into()));
    }
    let mut metadata = s.doc.metadata.clone();
    // The evaluated name is unique within a document. A transferred body's source label need not be.
    let keys = metadata.register_body_keys(state.bodies.iter().map(|b| (b.name.clone(), b.feature)), s.next_sop_body)?;
    let components: HashMap<_, _> = doc.components.iter().map(|c| (c.id, c.name.as_str())).collect();
    let occurrences: HashMap<_, _> = doc.occurrences.iter().map(|o| (o.id, o)).collect();
    let mut warnings = Vec::new();
    for result in &s.model.results {
        if let Some(error) = &result.error {
            warnings.push(format!("feature {}: {error}", result.id));
        }
        if let Some(report) = result.import_report.as_deref() {
            let current = report.current();
            if !current.issues.is_empty() {
                for issue in &current.issues {
                    warnings.push(format!("feature {}: {}", result.id, issue.detail));
                }
            } else if let Some(note) = &result.warning {
                warnings.push(format!("feature {}: {note}", result.id));
            }
        } else if let Some(note) = &result.warning {
            warnings.push(format!("feature {}: {note}", result.id));
        }
    }
    let mut leaves = Vec::with_capacity(bodies.len());
    for DefinitionPlacement { definition, world_name, component, path, world: matrix } in placements {
        let body = &state.bodies[definition];
        let local = match path.last() {
            None => IDENTITY,
            Some(id) => {
                let occurrence = occurrences.get(id).ok_or_else(|| EngineError::Other(format!("missing occurrence {id}")))?;
                doc.posed_local(&path, occurrence)
            }
        };
        let label = if component == 0 {
            doc.name.as_str()
        } else {
            *components.get(&component).ok_or_else(|| EngineError::Other(format!("missing component {component}")))?
        };
        let path_ids: Vec<_> = path.iter().map(u64::to_string).collect();
        let placed =
            bodies.remove(world_name.as_str()).ok_or_else(|| EngineError::Other(format!("missing or duplicate world body `{world_name}`")))?;
        let key = keys.get(&body.name).ok_or_else(|| EngineError::Other(format!("missing definition key for `{world_name}`")))?;
        // Without any occurrences world_state returns the evaluated bodies unchanged.
        let (body_offset, geometry_to_world) = if doc.occurrences.is_empty() {
            (IDENTITY, IDENTITY)
        } else {
            (doc.model_body_offset(body).copied().unwrap_or(IDENTITY), doc.placed_body_frame(body, &matrix))
        };
        let source_transform = *body.source_transform;
        for transform in [&local, &matrix, &body_offset, &source_transform, &geometry_to_world] {
            if !transform.iter().flatten().all(|x| x.is_finite()) {
                return Err(EngineError::Other(format!("nonfinite transform for `{world_name}`")));
            }
        }
        let occurrence_path = encode_reference(&path_ids, key)?;
        let (bbox, bbox_error) = match bounds(placed) {
            Ok(b) => (Some(b), None),
            Err(e) => {
                warnings.push(format!("{occurrence_path}: {e}"));
                (None, Some(e))
            }
        };
        leaves.push(Leaf {
            occurrence_path,
            path_ids,
            body_key: key.clone(),
            world_name,
            component: component.to_string(),
            component_name: label.into(),
            definition_name: body.definition_name().into(),
            feature: body.feature.to_string(),
            local,
            world: matrix,
            body_offset,
            source_transform,
            geometry_to_world,
            bbox,
            bbox_method: if placed.body.is_mesh() { "mesh_triangle_bounds" } else { "kernel_exact_bounds" }.into(),
            bbox_error,
        });
    }
    if !bodies.is_empty() {
        return Err(EngineError::Other(format!("{} world bodies have no placement in the manifest", bodies.len())));
    }
    leaves.sort_unstable_by(|a, b| a.occurrence_path.cmp(&b.occurrence_path));
    if leaves.windows(2).any(|pair| pair[0].occurrence_path == pair[1].occurrence_path) {
        return Err(EngineError::Other("duplicate manifest occurrence path".into()));
    }
    let manifest = Manifest { version: "sc/v1".into(), units: "mm".into(), leaves, warnings };
    let output = use_snapshot(s, &doc, &world, manifest)?;
    if metadata != s.doc.metadata {
        s.next_sop_body = metadata.next_body_key().unwrap_or(s.next_sop_body);
        s.doc_mut().metadata = metadata;
    }
    Ok(output)
}

fn bounds(body: &ModelBody) -> std::result::Result<Bounds, String> {
    let b = body.body.exact_bounds().map_err(|error| error.to_string())?;
    if b.is_empty() || !b.min.is_finite() || !b.max.is_finite() {
        return Err("kernel returned empty or nonfinite bounds".into());
    }
    Ok(Bounds { min: b.min.into(), max: b.max.into() })
}

fn encode_reference(path_ids: &[String], body_key: &str) -> Result<String> {
    Ok(solidcraft_io::GlbIdentity::reference(path_ids, body_key)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use solidcraft_doc::MAX_PLACEMENT_DEPTH;
    use std::collections::BTreeMap;
    use std::io::Cursor;
    use std::sync::Arc;

    fn run(s: &mut Session, command: &str, params: serde_json::Value) -> serde_json::Value {
        s.execute(command, &params).unwrap()
    }

    #[test]
    fn sop_manifest_reference_matches_python_contract_vectors() {
        assert_eq!(encode_reference(&[], "b1").unwrap(), "/sc/v1/W1tdLCJiMSJd");
        assert_eq!(
            encode_reference(&["1".into(), "18446744073709551615".into()], "b12").unwrap(),
            "/sc/v1/W1siMSIsIjE4NDQ2NzQ0MDczNzA5NTUxNjE1Il0sImIxMiJd"
        );
    }

    #[test]
    fn sop_manifest_shared_nested_multibody_keys_survive_native_reopen_and_rename() {
        let mut s = Session::default();
        let outer = run(&mut s, "component.create", json!({"name":"Assembly", "grounded":false}));
        let inner = run(&mut s, "component.create", json!({"name":"Part", "grounded":false}));
        for name in ["A (Occ:999)/原件", "B"] {
            run(&mut s, "solid.box", json!({"length":2,"width":3,"height":4,"corner":[0,0,0],"body_name":name,"operation":"new"}));
        }
        run(&mut s, "component.activate", json!({"component":outer["component"]}));
        run(&mut s, "occurrence.copy", json!({"component":inner["component"],"translate":[0,0,30]}));
        run(&mut s, "occurrence.move", json!({"occurrence":inner["occurrence"],"translate":[0,20,0]}));
        run(&mut s, "component.activate", json!({"component":0}));
        run(&mut s, "occurrence.move", json!({"occurrence":outer["occurrence"],"translate":[100,0,0]}));
        run(&mut s, "occurrence.copy", json!({"component":outer["component"],"translate":[50,0,0]}));
        let first = snapshot(&mut s).unwrap();
        assert!(first.warnings.is_empty(), "{:?}", first.warnings);
        assert_eq!(first.leaves.len(), 8);
        let mut shared = BTreeMap::<String, Vec<&Leaf>>::new();
        let mut references = std::collections::BTreeSet::new();
        for leaf in &first.leaves {
            assert_eq!(leaf.path_ids.len(), 2);
            assert!(references.insert(&leaf.occurrence_path));
            assert_eq!(leaf.component, inner["component"].as_u64().unwrap().to_string());
            assert_eq!(leaf.bbox_error, None);
            shared.entry(leaf.body_key.clone()).or_default().push(leaf);
        }
        assert_eq!(shared.len(), 2, "two definitions in the same component never share a key");
        assert!(shared.values().all(|leaves| leaves.len() == 4 && leaves.iter().all(|leaf| leaf.definition_name == leaves[0].definition_name)));
        let path = vec![outer["occurrence"].as_u64().unwrap().to_string(), inner["occurrence"].as_u64().unwrap().to_string()];
        let leaf = first.leaves.iter().find(|leaf| leaf.path_ids == path).unwrap();
        assert_eq!(leaf.local[3], [0., 20., 0., 1.]);
        assert_eq!(leaf.world[3], [100., 20., 0., 1.]);
        let bounds = leaf.bbox.as_ref().unwrap();
        for (actual, expected) in bounds.min.into_iter().zip([100., 20., 0.]).chain(bounds.max.into_iter().zip([102., 23., 4.])) {
            assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
        }
        let before = s.doc.clone();
        assert_eq!(snapshot(&mut s).unwrap(), first);
        assert!(Arc::ptr_eq(&before, &s.doc), "a repeated snapshot does not rewrite keys");
        let bytes = crate::io::write_design_container(&s.doc).unwrap();
        let reopened = crate::io::DesignContainerReader::new(Cursor::new(bytes)).unwrap().read_document().unwrap();
        let mut reopened = Session::new(reopened);
        assert_eq!(snapshot(&mut reopened).unwrap(), first);
        let old = "A (Occ:999)/原件";
        let original: Vec<_> = first.leaves.iter().filter(|leaf| leaf.definition_name == old).map(|leaf| leaf.occurrence_path.clone()).collect();
        run(&mut reopened, "body.rename", json!({"body":old,"name":"Renamed (@occ[custom])/"}));
        run(&mut reopened, "component.rename", json!({"component":outer["component"],"name":"Changed/Label"}));
        let renamed = snapshot(&mut reopened).unwrap();
        let renamed_paths: Vec<_> =
            renamed.leaves.iter().filter(|leaf| leaf.definition_name == "Renamed (@occ[custom])/").map(|leaf| leaf.occurrence_path.clone()).collect();
        assert_eq!(renamed_paths, original);
        let command = run(&mut reopened, "sop.manifest", json!({}));
        assert_eq!(serde_json::from_value::<Manifest>(command).unwrap(), renamed);
    }

    #[test]
    fn sop_manifest_retains_complete_u64_paths_and_live_offsets() {
        let mut s = Session::default();
        run(&mut s, "component.create", json!({"name":"Outer","grounded":false}));
        run(&mut s, "component.create", json!({"name":"Inner","grounded":false}));
        run(&mut s, "solid.box", json!({"length":1,"width":1,"height":1,"corner":[0,0,0],"body_name":"Body"}));
        let mut doc = (*s.doc).clone();
        let mut ids = [u64::MAX - 6, u64::MAX - 5].into_iter();
        for occurrence in &mut doc.occurrences {
            occurrence.id = ids.next().unwrap();
        }
        let mut offset = IDENTITY;
        offset[3] = [0., 0., 7., 1.];
        doc.body_offsets.insert("Body".into(), offset);
        let mut s = Session::new(doc);
        let mut live = IDENTITY;
        live[3] = [11., 0., 0., 1.];
        s.pending_moves.insert(u64::MAX - 6, live);
        let manifest = snapshot(&mut s).unwrap();
        let leaf = &manifest.leaves[0];
        assert_eq!(leaf.path_ids, vec![(u64::MAX - 6).to_string(), (u64::MAX - 5).to_string()]);
        assert_eq!(leaf.world[3], [11., 0., 0., 1.]);
        assert_eq!(leaf.body_offset, offset);
        assert_eq!(leaf.geometry_to_world[3], [11., 0., 7., 1.]);
        assert_eq!(leaf.source_transform, IDENTITY);
        let json = serde_json::to_value(manifest).unwrap();
        assert!(json["leaves"][0]["path_ids"][0].is_string());
    }

    #[test]
    fn sop_manifest_does_not_reissue_an_exported_key_after_checkpoint_restore() {
        let mut s = Session::default();
        let checkpoint = run(&mut s, "edit.checkpoint", json!({}))["checkpoint"].clone();
        let make = |s: &mut Session| {
            run(s, "solid.box", json!({"length": 2, "width": 2, "height": 3, "body_name": "Pin"}));
            run(s, "sop.manifest", json!({}))["leaves"][0]["body_key"].clone()
        };
        assert_eq!(make(&mut s), "b1");
        run(&mut s, "edit.restore_checkpoint", json!({"checkpoint":checkpoint}));
        assert_eq!(make(&mut s), "b2");
        assert_eq!(s.doc.metadata.next_body_key(), Some(3));
    }

    fn pin(s: &mut Session, name: &str, x: i32) {
        run(s, "solid.box", json!({"length":2, "width":3, "height":4, "body_name":name, "operation":"new", "corner":[x,0,0]}));
    }

    fn native_reopen(s: &Session) -> Session {
        let bytes = crate::io::write_design_container(&s.doc).unwrap();
        let doc = crate::io::DesignContainerReader::new(Cursor::new(bytes)).unwrap().read_document().unwrap();
        Session::new(doc)
    }

    #[test]
    fn sop_restore_then_immediate_save_does_not_reissue_a_reference() {
        for undo in [false, true] {
            let mut s = Session::default();
            pin(&mut s, "First", 0);
            let first = run(&mut s, "sop.manifest", json!({}));
            let checkpoint = run(&mut s, "edit.checkpoint", json!({}))["checkpoint"].clone();
            pin(&mut s, "Second", 10);
            let old = run(&mut s, "sop.manifest", json!({}));
            if undo {
                run(&mut s, "edit.undo", json!({}));
            } else {
                run(&mut s, "edit.restore_checkpoint", json!({"checkpoint":checkpoint}));
            }
            let mut reopened = native_reopen(&s);
            assert_eq!(reopened.doc.metadata.next_body_key(), Some(3));
            assert_eq!(run(&mut reopened, "sop.manifest", json!({})), first);
            pin(&mut reopened, "Third", 20);
            let current = run(&mut reopened, "sop.manifest", json!({}));
            let key = |m: &serde_json::Value, name: &str| {
                m["leaves"].as_array().unwrap().iter().find(|leaf| leaf["definition_name"] == name).unwrap()["body_key"].clone()
            };
            assert_eq!(key(&old, "Second"), "b2");
            assert_eq!(key(&current, "Third"), "b3");
        }
    }

    #[test]
    fn sop_restore_after_changing_design_recovers_the_previous_issuance_floor() {
        let mut s = Session::default();
        pin(&mut s, "First", 0);
        run(&mut s, "sop.manifest", json!({}));
        let checkpoint = run(&mut s, "edit.checkpoint", json!({}))["checkpoint"].clone();
        pin(&mut s, "Second", 10);
        run(&mut s, "sop.manifest", json!({}));
        run(&mut s, "file.new", json!({}));
        assert_eq!(s.next_sop_body, 1);
        run(&mut s, "edit.restore_checkpoint", json!({"checkpoint":checkpoint}));
        let mut restored = native_reopen(&s);
        assert_eq!(restored.next_sop_body, 3);
        pin(&mut restored, "New", 20);
        let m = snapshot(&mut restored).unwrap();
        assert_eq!(m.leaves.iter().find(|l| l.definition_name == "New").unwrap().body_key, "b3");
    }

    #[test]
    fn sop_restore_another_design_keeps_existing_alternative_bindings() {
        let mut s = Session::default();
        for (name, height) in [("Short", 4), ("Long", 6)] {
            run(&mut s, "solid.box", json!({"name":name,"length":4,"width":5,"height":height,"body_name":"Nut","operation":"new"}));
            if name == "Short" {
                run(&mut s, "timeline.suppress", json!({"feature":"Short","suppressed":true}));
            }
        }
        run(&mut s, "config.configure", json!({"params":[],"features":["Short","Long"]}));
        for (row, short) in [("A", true), ("B", false)] {
            run(&mut s, "config.row", json!({"name":row, "values":{"suppress:Short":!short,"suppress:Long":short}}));
        }
        let in_row = |s: &mut Session, row: &str| {
            run(s, "config.activate", json!({"row":row}));
            let m = snapshot(s).unwrap();
            assert_eq!(m.leaves.len(), 1);
            assert_eq!(m.leaves[0].definition_name, "Nut");
            m.leaves[0].occurrence_path.clone()
        };
        let a = in_row(&mut s, "A");
        let checkpoint = run(&mut s, "edit.checkpoint", json!({}))["checkpoint"].clone();
        let b = in_row(&mut s, "B");
        assert_ne!(a, b);
        for (row, name, key) in [("A", "ShortPin", &a), ("B", "LongPin", &b)] {
            run(&mut s, "config.activate", json!({"row":row}));
            run(&mut s, "body.rename", json!({"body":"Nut","name":name}));
            assert_eq!(&snapshot(&mut s).unwrap().leaves[0].occurrence_path, key);
        }
        run(&mut s, "file.new", json!({}));
        run(&mut s, "edit.restore_checkpoint", json!({"checkpoint":checkpoint}));
        let mut restored = native_reopen(&s);
        assert_eq!(in_row(&mut restored, "B"), b);
        assert_eq!(in_row(&mut restored, "A"), a);
    }

    #[test]
    fn sop_restore_tracks_the_two_outputs_of_one_feature_through_a_name_swap() {
        let mut s = Session::default();
        run(&mut s, "sketch.create", json!({"plane":"XY"}));
        for x in [0, 30] {
            run(&mut s, "sketch.circle.center", json!({"center":[x,0],"radius":5}));
        }
        run(&mut s, "sketch.finish", json!({}));
        run(&mut s, "solid.extrude", json!({"distance":5,"operation":"new_body"}));
        let model = s.model.state();
        assert_eq!(model.bodies.len(), 2);
        assert_eq!(model.bodies[0].feature, model.bodies[1].feature);
        let (a, b) = (&model.bodies[0].name, &model.bodies[1].name);
        // A rename of a different configuration's output must not move either stable slot.
        let feature = model.bodies[0].feature;
        let pair = [(a.clone(), feature), (b.clone(), feature)];
        for register_before in [false, true] {
            let mut issued = (*s.doc).clone();
            if register_before {
                issued.ensure_body_keys(pair.clone()).unwrap();
            }
            issued.rename_body_keys(b, a);
            issued.note_body_renames([(b.to_string(), a.to_string())]);
            let registered = issued.ensure_body_keys(pair.clone()).unwrap();
            assert_eq!(issued.metadata.next_body_key(), Some(3));
            let mut old = (*s.doc).clone();
            old.retain_body_keys(issued.body_key_history().as_ref(), 3);
            assert_eq!(old.ensure_body_keys(pair.clone()).unwrap(), registered);
        }
        let checkpoint = run(&mut s, "edit.checkpoint", json!({}))["checkpoint"].clone();
        for (old, new) in [(a.as_str(), "Temp"), (b.as_str(), a.as_str()), ("Temp", b.as_str())] {
            run(&mut s, "body.rename", json!({"body":old, "name":new}));
        }
        let keys_by_position =
            |m: Manifest| m.leaves.into_iter().map(|l| (l.bbox.unwrap().min[0] > 10., l.occurrence_path)).collect::<BTreeMap<_, _>>();
        let before = keys_by_position(snapshot(&mut s).unwrap());
        assert_eq!(before.len(), 2);
        run(&mut s, "edit.restore_checkpoint", json!({"checkpoint":checkpoint}));
        let mut restored = native_reopen(&s);
        assert_eq!(keys_by_position(snapshot(&mut restored).unwrap()), before);
    }

    #[test]
    fn sop_restore_retains_only_live_configuration_alternatives() {
        let mut s = Session::default();
        pin(&mut s, "First", 0);
        let first = s.model.state().bodies[0].feature;
        let mut base = (*s.doc).clone();
        pin(&mut s, "Second", 10);
        let second = s.model.state().bodies.iter().find(|b| b.name == "Second").unwrap().feature;
        let mut two = (*s.doc).clone();
        two.ensure_body_keys([("Nut".into(), first)]).unwrap();
        let mut previous = two.clone();
        previous.ensure_body_keys([("Nut".into(), second)]).unwrap();
        let keys = previous.body_key_history().unwrap();
        base.retain_body_keys(Some(&keys), 3);
        two.retain_body_keys(Some(&keys), 3);
        let mut base = Document::from_json(&base.to_json()).unwrap();
        let mut two = Document::from_json(&two.to_json()).unwrap();
        // A later feature may use a numeric feature ID removed by restoring the checkpoint.
        assert_eq!(base.ensure_body_keys([("Nut".into(), second)]).unwrap()["Nut"], "b3");
        assert_eq!(two.ensure_body_keys([("Nut".into(), second)]).unwrap()["Nut"], "b2");
        assert_eq!(two.ensure_body_keys([("Nut".into(), first)]).unwrap()["Nut"], "b1");
    }

    #[test]
    fn sop_first_registration_does_not_discard_redo_or_rekey_surviving_parts() {
        for preview in [false, true] {
            let mut s = Session::default();
            pin(&mut s, "First", 0);
            pin(&mut s, "Second", 10);
            run(&mut s, "edit.undo", json!({}));
            if preview {
                let folder = crate::tests::Folder::new("sop-redo");
                run(&mut s, "sop.export_preview", json!({"out_dir":folder.path("attempt")}));
            } else {
                run(&mut s, "sop.manifest", json!({}));
            }
            run(&mut s, "edit.redo", json!({}));
            let result = snapshot(&mut s).unwrap();
            assert_eq!(result.leaves.len(), 2);
            assert_eq!(result.leaves.iter().find(|l| l.definition_name == "First").unwrap().body_key, "b1");
        }
    }

    #[test]
    fn sop_root_only_body_uses_the_evaluated_world_frame() {
        let mut s = Session::default();
        pin(&mut s, "Root", 0);
        let mut offset = IDENTITY;
        offset[3][0] = 100.;
        s.doc_mut().body_offsets.insert("Root".into(), offset);
        let leaf = snapshot(&mut s).unwrap().leaves.remove(0);
        assert_eq!(leaf.geometry_to_world, IDENTITY);
        assert_eq!(leaf.body_offset, IDENTITY);
        let bbox = leaf.bbox.unwrap();
        assert!(bbox.min[0].abs() < 1e-6 && (bbox.max[0] - 2.).abs() < 1e-6);
    }

    #[test]
    fn sop_manifest_refuses_orphaned_bodies_without_registering_partial_results() {
        let mut s = Session::default();
        pin(&mut s, "Pin", 0);
        run(&mut s, "component.create", json!({"name":"Fixture"}));
        pin(&mut s, "Plate", 20);
        s.doc_mut().body_components.insert("Pin".into(), 123456);
        assert!(snapshot(&mut s).unwrap_err().to_string().contains("missing owning component"));
        assert_eq!(s.doc.metadata.next_body_key(), None);
    }

    #[test]
    fn sop_manifest_a_new_definition_is_not_another_placement() {
        let mut s = Session::default();
        let part = run(&mut s, "component.create", json!({"name":"Bearing","grounded":false}));
        run(&mut s, "solid.box", json!({"length":2,"width":3,"height":4,"body_name":"Pin"}));
        run(&mut s, "component.activate", json!({"component":0}));
        let key = snapshot(&mut s).unwrap().leaves[0].body_key.clone();
        run(&mut s, "occurrence.copy", json!({"component":part["component"],"translate":[5,0,0]}));
        run(&mut s, "component.paste_new", json!({"component":part["component"],"translate":[10,0,0]}));
        let m = snapshot(&mut s).unwrap();
        assert_eq!(m.leaves.len(), 3);
        assert_eq!(m.leaves.iter().filter(|l| l.body_key == key).count(), 2);
        let copy = m.leaves.iter().find(|l| l.body_key != key).unwrap();
        assert_ne!(copy.component, part["component"].as_u64().unwrap().to_string());
        assert!(m.leaves.windows(2).all(|w| w[0].occurrence_path < w[1].occurrence_path));
    }

    #[test]
    fn sop_manifest_failed_consumer_keeps_the_registry_and_undo_history() {
        let mut s = Session::default();
        run(&mut s, "solid.box", json!({"length": 2, "width": 3, "height": 4}));
        let doc = s.doc.clone();
        let result: Result<()> = with_snapshot(&mut s, |_, _, _, manifest| {
            assert_eq!(manifest.leaves[0].occurrence_path, "/sc/v1/W1tdLCJiMSJd");
            Err(EngineError::Other("picture refused".into()))
        });
        assert!(result.is_err());
        assert!(Arc::ptr_eq(&doc, &s.doc));
        assert_eq!(s.next_sop_body, 1);
    }

    #[test]
    fn sop_manifest_contract_refuses_unknown_input_without_document_changes() {
        for level in [crate::schema::ParamCheck::Off, crate::schema::ParamCheck::Strict] {
            let mut s = Session { param_check: level, ..Session::default() };
            let before = s.doc.clone();
            assert!(s.execute("sop.manifest", &json!({"unexpected":true})).is_err());
            assert!(Arc::ptr_eq(&before, &s.doc));
            assert!(s.execute("sop.manifest", &json!([])).is_err());
            assert!(Arc::ptr_eq(&before, &s.doc));
        }
        let spec = crate::find_command("sop.manifest").unwrap();
        assert!(spec.contract.is_some() && spec.output.is_some());
    }

    #[test]
    fn sop_manifest_refuses_a_truncated_assembly_without_persisting_keys() {
        let mut doc = solidcraft_doc::Document::new("Deep");
        let mut parent = 0;
        for _ in 0..=MAX_PLACEMENT_DEPTH {
            parent = doc.add_component(Some("Part"), parent).unwrap();
        }
        let mut s = Session::new(doc);
        let before = s.doc.clone();
        assert!(snapshot(&mut s).unwrap_err().to_string().contains("manifest traversal limits"));
        assert!(Arc::ptr_eq(&before, &s.doc));
    }

    #[test]
    fn sop_manifest_lists_every_import_report_issue_without_truncating() {
        let mut s = Session::default();
        run(&mut s, "solid.box", json!({"length": 2, "width": 3, "height": 4}));
        let issues = [
            (solidcraft_kernel::IssueKind::File, "property `AG` has no text value; skipped (×2)"),
            (solidcraft_kernel::IssueKind::File, "property `AREA` has no text value; skipped (×20)"),
            (solidcraft_kernel::IssueKind::File, "property `CAREA` has no text value; skipped (×14)"),
            (solidcraft_kernel::IssueKind::File, "property `DENSITY` has no text value; skipped"),
            (solidcraft_kernel::IssueKind::ImportedAsSurfaces, "solid 'Lid': imported as surfaces: the outer shell is not closed"),
        ]
        .into_iter()
        .map(|(kind, detail)| solidcraft_kernel::ImportIssue {
            kind,
            item: None,
            part: String::new(),
            paths: Vec::new(),
            faces: 0,
            times: 1,
            detail: detail.into(),
        })
        .collect();
        let feature = &mut s.model.results[0];
        let fid = feature.id;
        feature.warning = Some(
            "property `AG` has no text value; skipped (×2); property `AREA` has no text value; skipped (×20); property `CAREA` has no text value; skipped (×14) (+2 more)".into(),
        );
        feature.import_report = Some(Arc::new(solidcraft_kernel::ImportReport {
            parts: 1,
            solids: 0,
            issues,
            single_root: false,
            split_edges: 0,
            checks: Default::default(),
        }));
        let manifest = snapshot(&mut s).unwrap();
        assert_eq!(manifest.warnings.len(), 5);
        assert!(manifest.warnings.iter().all(|w| !w.contains("(+")));
        assert_eq!(
            manifest.warnings[4],
            format!("feature {fid}: solid 'Lid': imported as surfaces: the outer shell is not closed")
        );
    }
}
