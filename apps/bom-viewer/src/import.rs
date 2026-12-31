use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use sha2::{Digest, Sha256};
use solidcraft_engine::Session;
use solidcraft_engine::doc::progress;
use solidcraft_ui_egui::viewer::plain;
use sop_ingest::{Occurrence, file_sha256, judge_bom, match_bom, read_bom_snapshot};
use sop_model::{BomCandidateGroup, BomMatchState, ViewerMaterial, ViewerPlacement};

pub enum Loaded {
    Assembly { session: Box<Session>, report: serde_json::Value, materials: Materials, display: crate::display::DisplayCache },
    Materials(Materials),
}

pub struct Materials {
    pub rows: Vec<ViewerMaterial>,
    pub source: Source,
}

pub struct Source {
    pub assembly: Arc<Assembly>,
    pub bom_sha256: Option<String>,
    pub bom: Option<PathBuf>,
    pub bom_target: Option<PathBuf>,
}

pub struct Assembly {
    pub step: PathBuf,
    pub step_target: PathBuf,
    pub sha256: String,
    pub placement_index_sha256: String,
    pub transform_sha256: Option<String>,
    parts: Vec<Occurrence>,
    index: HashMap<String, usize>,
}

impl Assembly {
    #[cfg(feature = "bench-view")]
    pub(crate) fn placements(&self) -> &[Occurrence] {
        &self.parts
    }

    pub fn placement(&self, id: &str) -> Result<ViewerPlacement, String> {
        let path = self.names(id).ok_or("找不到选定的安装位置")?;
        Ok(ViewerPlacement { id: id.to_owned(), path: path.clone() })
    }

    pub fn check_placement(&self, item: &ViewerPlacement) -> Result<(), String> {
        if self.names(&item.id) != Some(&item.path) {
            return Err("视图中的安装位置与当前装配不一致".into());
        }
        Ok(())
    }

    pub fn names(&self, id: &str) -> Option<&Vec<String>> {
        self.index.get(id).map(|&i| &self.parts[i].path)
    }
}

fn materials(
    assembly: Arc<Assembly>,
    bom: Option<&Path>,
    bom_target: Option<PathBuf>,
    bom_sha256: Option<String>,
    lines: Option<Vec<sop_ingest::BomLine>>,
) -> Result<Materials, String> {
    progress::item(Some((if lines.is_some() { "匹配物料与装配位置" } else { "整理零件清单" }, 2, 3)));
    let rows = match lines {
        Some(_) if assembly.parts.is_empty() => return Err("这份 STEP 没有可用的装配层级，请导出保留装配层级的 STEP 文件".into()),
        Some(lines) => material_rows(lines, &assembly.parts),
        None => part_rows(&assembly.parts),
    };
    Ok(Materials { rows, source: Source { assembly, bom_sha256, bom: bom.map(Path::to_path_buf), bom_target } })
}

pub fn load(step: &Path, bom: Option<&Path>, current: Option<Arc<Assembly>>) -> Result<Loaded, String> {
    // Keep both the selected name and the input it resolved to, even after a link is moved.
    let step_target = step.canonicalize().map_err(|e| format!("无法核对图纸：{e}"))?;
    let bom_target = bom.map(Path::canonicalize).transpose().map_err(|e| format!("无法核对物料清单：{e}"))?;
    let size = step.metadata().map_err(|e| e.to_string())?.len();
    if size > 512 * 1024 * 1024 {
        return Err("STEP 文件超过 512 MB，请先按子装配拆分".into());
    }
    if let Some(assembly) = current {
        let (lines, bom_sha256) = match bom {
            Some(path) => {
                progress::item(Some(("读取物料清单", 0, 3)));
                let (book, digest) = read_bom_snapshot(path).map_err(|e| format!("生产物料清单读取失败：{e}"))?;
                (Some(book.lines), Some(digest))
            }
            None => (None, None),
        };
        if progress::cancelled() {
            return Err("已取消".into());
        }
        progress::item(Some(("核对 STEP 原件", 1, 3)));
        if step != assembly.step || file_sha256(step).map_err(|e| e.to_string())? != assembly.sha256 {
            return Err("STEP 原件已更改，请重新打开装配".into());
        }
        return materials(assembly, bom, bom_target, bom_sha256, lines).map(Loaded::Materials);
    }
    let mut session = Session::default();
    // Like an interactive file open, hand over the assembly while the shell tracks
    // the part checks. Publishing the model still waits for the settled report.
    session.set_answers_import_checks(false);
    let path = step.to_str().ok_or("STEP 文件路径无效")?;
    let short = solidcraft_engine::io::limits::memory_short(path, size).is_some();
    progress::item(Some((if short { "解析 STEP 装配 · 内存可能不足" } else { "解析 STEP 装配" }, 1, 3)));
    let (report, bom_result) = std::thread::scope(|scope| {
        let bom_handle = bom.map(|bom_path| scope.spawn(move || read_bom_snapshot(bom_path)));
        #[cfg(feature = "bench-view")]
        let started = std::time::Instant::now();
        let opened = session.execute("doc.open", &json!({ "path": path })).map_err(|e| format!("STEP 导入失败：{}", plain(&e.to_string())));
        #[cfg(feature = "bench-view")]
        crate::viewer::bench::opened(started.elapsed());
        let bom_res = bom_handle.map(|handle| {
            handle
                .join()
                .map_err(|_| "生产物料清单读取线程异常".to_owned())
                .and_then(|res| res.map_err(|err| format!("生产物料清单读取失败：{err}")))
        });
        (opened, bom_res)
    });
    let report = report?;
    if progress::cancelled() {
        return Err("已取消".into());
    }
    let (lines, bom_sha256) = match bom_result {
        Some(res) => {
            let (book, digest) = res?;
            (Some(book.lines), Some(digest))
        }
        None => (None, None),
    };
    progress::item(Some(("整理装配层级", 2, 3)));
    // A file of one part has no placements to list.
    let (parts, transform_sha256) = if session.doc.occurrences.is_empty() {
        (Vec::new(), None)
    } else {
        let (parts, transforms) = extract_assembly(&session)?;
        (parts, Some(transforms))
    };
    let assembly = Arc::new(Assembly {
        step: step.to_owned(),
        step_target,
        transform_sha256,
        sha256: report["content_sha256"].as_str().ok_or("缺少图纸摘要")?.to_owned(),
        placement_index_sha256: sop_ingest::placement_index_sha256(
            parts.iter().map(|part| (part.occurrence_id.as_str(), part.component_name.as_str(), part.path.as_slice())),
        )
        .map_err(|error| error.to_string())?,
        index: parts.iter().enumerate().map(|(i, part)| (part.occurrence_id.clone(), i)).collect(),
        parts,
    });
    let materials = materials(assembly, bom, bom_target, bom_sha256, lines)?;
    progress::item(Some(("准备显示几何", 2, 3)));
    let display = crate::display::DisplayCache::open(&session, report["import_reused"].as_bool() == Some(true))?;
    Ok(Loaded::Assembly { session: Box::new(session), report, materials, display })
}

fn material_rows(lines: Vec<sop_ingest::BomLine>, parts: &[Occurrence]) -> Vec<ViewerMaterial> {
    let (matches, _) = match_bom(&lines, parts, &[]);
    judge_bom(&lines, &matches, &[], &[])
        .into_iter()
        .zip(lines)
        .map(|(judge, line)| ViewerMaterial {
            bom_row: line.row,
            part_no: line.part_no,
            drawing_no: line.drawing_no,
            name: line.name,
            specification: line.specification,
            qty_product: line.qty_product,
            state: judge.state,
            candidates: judge.candidates,
            differences: judge.differences,
            sequence: line.sequence,
            parent_sequence: line.parent_sequence,
        })
        .collect()
}

/// Without a BOM the list is the assembly's own parts, one row a name.
fn part_rows(parts: &[Occurrence]) -> Vec<ViewerMaterial> {
    let mut rows: Vec<ViewerMaterial> = Vec::new();
    let mut at = HashMap::new();
    for part in parts.iter().filter(|part| part.effective_body_count() > 0) {
        let index = *at.entry(part.component_name.as_str()).or_insert_with(|| {
            rows.push(ViewerMaterial {
                bom_row: rows.len() as u32,
                part_no: part.component_name.clone(),
                drawing_no: None,
                name: String::new(),
                specification: None,
                qty_product: None,
                sequence: String::new(),
                parent_sequence: None,
                state: BomMatchState::Matched,
                candidates: vec![BomCandidateGroup {
                    component: part.component_name.clone(),
                    count: 0,
                    occurrences: Vec::new(),
                    reason: String::new(),
                }],
                differences: Vec::new(),
            });
            rows.len() - 1
        });
        if let Some(group) = rows.get_mut(index).and_then(|row| row.candidates.first_mut()) {
            group.count += 1;
            group.occurrences.push(part.occurrence_id.clone());
        }
    }
    rows
}

pub fn path_ids(id: &str) -> Result<Vec<u64>, String> {
    id.split('/').map(str::parse::<u64>).collect::<Result<Vec<_>, _>>().map_err(|e| format!("实例路径错误：{e}"))
}

pub fn isolate(session: &mut Session, ids: &BTreeSet<String>) -> Result<(), String> {
    let parameters = if ids.is_empty() {
        json!({"visible": true, "unisolate": true})
    } else {
        let paths = ids.iter().map(|id| path_ids(id)).collect::<Result<Vec<_>, _>>()?;
        json!({"visible": true, "paths": paths, "isolate": true})
    };
    let previous = session.visibility.clone();
    let result = session.execute("browser.visibility", &parameters).map_err(|e| e.to_string()).and_then(|_| {
        let world = session.world_state().map_err(|e| e.to_string())?;
        let visible = session.body_visibility();
        if world.bodies.iter().any(|body| visible(&body.name)) { Ok(()) } else { Err("选中位置没有可显示的实体".into()) }
    });
    if result.is_err() {
        session.visibility = previous;
    }
    result
}

fn extract_assembly(session: &Session) -> Result<(Vec<Occurrence>, String), String> {
    struct Node<'a> {
        id: u64,
        name: &'a str,
        parent: Option<u64>,
    }
    struct Pending<'a> {
        placement: &'a solidcraft_engine::doc::Occurrence,
        parent_ids: String,
        parent_names: Vec<String>,
        ancestors: Vec<u64>,
    }

    let doc = &session.doc;
    let model = session.model.state();
    let mut bodies_of: HashMap<u64, Vec<String>> = HashMap::new();
    for body in &model.bodies {
        bodies_of.entry(doc.model_body_component(body)).or_default().push(body.name.clone());
    }
    let mut children_of: HashMap<u64, Vec<&solidcraft_engine::doc::Occurrence>> = HashMap::new();
    let mut placed: std::collections::HashSet<u64> = std::collections::HashSet::new();
    for occurrence in doc.active_occurrences() {
        children_of.entry(occurrence.parent).or_default().push(occurrence);
        placed.insert(occurrence.component);
    }

    let mut nodes = Vec::with_capacity(doc.components.len() + 1);
    nodes.push(Node { id: 0, name: &doc.name, parent: None });
    for component in &doc.components {
        nodes.push(Node { id: component.id, name: &component.name, parent: Some(component.parent) });
    }

    let mut definitions: HashMap<u64, usize> = HashMap::with_capacity(nodes.len());
    for (index, node) in nodes.iter().enumerate() {
        if definitions.insert(node.id, index).is_some() {
            return Err("SolidCraft 实例清单有重复的组件定义编号".into());
        }
    }

    let mut transforms = Vec::new();
    for node in &nodes {
        if let Some(children) = children_of.get(&node.id) {
            for child in children {
                let matrix = child.transform.map(|column| column.map(|value| if value == 0.0 { 0u64 } else { value.to_bits() }));
                transforms.push((child.id, node.id, child.component, matrix));
            }
        }
    }
    transforms.sort_unstable();
    if transforms.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err("装配放置编号重复".into());
    }
    let transform_bytes = serde_json::to_vec(&transforms).map_err(|err| err.to_string())?;
    let transform_sha256: String = Sha256::digest(&transform_bytes).iter().map(|byte| format!("{byte:02x}")).collect();

    let mut pending: Vec<Pending<'_>> = nodes
        .iter()
        .rev()
        .filter(|node| node.parent.is_none() && !placed.contains(&node.id))
        .flat_map(|root| {
            children_of.get(&root.id).into_iter().flat_map(move |children| {
                children.iter().rev().map(move |placement| Pending {
                    placement,
                    parent_ids: String::new(),
                    parent_names: Vec::new(),
                    ancestors: vec![root.id],
                })
            })
        })
        .collect();
    if pending.is_empty() {
        return Err("SolidCraft 实例清单没有可展开的根装配实例".into());
    }

    let mut occurrences = Vec::new();
    let mut seen = std::collections::HashSet::new();
    while let Some(Pending { placement, parent_ids, mut parent_names, mut ancestors }) = pending.pop() {
        let Some(&def_index) = definitions.get(&placement.component) else {
            return Err(format!("SolidCraft 实例 {} 引用不存在的组件 {}", placement.id, placement.component));
        };
        let definition = &nodes[def_index];
        if ancestors.contains(&definition.id) {
            return Err(format!("SolidCraft 实例 {} 的装配路径出现循环", placement.id));
        }
        let occurrence_id = if parent_ids.is_empty() { placement.id.to_string() } else { format!("{parent_ids}/{}", placement.id) };
        if !seen.insert(occurrence_id.clone()) {
            return Err(format!("SolidCraft 实例路径重复：{occurrence_id}"));
        }
        parent_names.push(placement.name.clone());
        ancestors.push(definition.id);
        if let Some(children) = children_of.get(&definition.id) {
            for child in children.iter().rev() {
                pending.push(Pending {
                    placement: child,
                    parent_ids: occurrence_id.clone(),
                    parent_names: parent_names.clone(),
                    ancestors: ancestors.clone(),
                });
            }
        }
        let bodies = bodies_of.get(&definition.id).cloned().unwrap_or_default();
        occurrences.push(Occurrence {
            occurrence_id,
            path: parent_names,
            component_name: definition.name.to_owned(),
            bodies,
            subtree_body_count: 0,
        });
    }

    let mut subtree_counts = HashMap::<String, usize>::with_capacity(occurrences.len());
    for item in occurrences.iter_mut().rev() {
        let total = item.bodies.len() + subtree_counts.get(&item.occurrence_id).copied().unwrap_or(0);
        item.subtree_body_count = total;
        if let Some((parent, _)) = item.occurrence_id.rsplit_once('/') {
            *subtree_counts.entry(parent.to_owned()).or_default() += total;
        }
    }

    Ok((occurrences, transform_sha256))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sop_ingest::{placement_transforms_sha256, read_occurrences};

    #[test]
    fn direct_assembly_extraction_matches_component_list_and_transform_digest() {
        solidcraft_engine_app::install();
        let mut session = Session::default();
        session.execute("component.create", &json!({ "name": "Sub" })).unwrap();
        let bracket = session.execute("component.create", &json!({ "name": "Bracket" })).unwrap();
        let bracket_id = bracket["component"].as_u64().unwrap();
        session.execute("solid.box", &json!({ "length": 10, "width": 5, "height": 3 })).unwrap();
        session.execute("component.activate", &json!({ "component": 0 })).unwrap();
        session.execute("component.create", &json!({ "name": "Plate" })).unwrap();
        session.execute("solid.box", &json!({ "length": 20, "width": 20, "height": 2 })).unwrap();
        session.execute("component.activate", &json!({ "component": 0 })).unwrap();
        session.execute("occurrence.copy", &json!({ "component": bracket_id, "translate": [30, 0, 0] })).unwrap();

        let listed = session.execute("component.list", &json!({})).unwrap();
        let expected_sha = placement_transforms_sha256(&listed).unwrap();
        let expected_parts = read_occurrences(&serde_json::to_vec(&listed).unwrap()).unwrap();

        let (actual_parts, actual_sha) = extract_assembly(&session).unwrap();
        assert_eq!(actual_sha, expected_sha);
        assert_eq!(actual_parts, expected_parts);
        assert!(actual_parts.iter().filter(|item| item.component_name == "Bracket").count() >= 2);
    }
}
