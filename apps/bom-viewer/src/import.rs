use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use solidcraft_engine::Session;
use solidcraft_engine::doc::progress;
use solidcraft_ui_egui::viewer::plain;
use sop_ingest::{Occurrence, file_sha256, judge_bom, match_bom, read_bom_snapshot, read_occurrences};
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
    if let Some(assembly) = current {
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
    #[cfg(feature = "bench-view")]
    let started = std::time::Instant::now();
    let report = session.execute("doc.open", &json!({ "path": path })).map_err(|e| format!("STEP 导入失败：{}", plain(&e.to_string())))?;
    #[cfg(feature = "bench-view")]
    crate::viewer::bench::opened(started.elapsed());
    if progress::cancelled() {
        return Err("已取消".into());
    }
    progress::item(Some(("整理装配层级", 2, 3)));
    // A file of one part has no placements to list.
    let (parts, transform_sha256) = if session.doc.occurrences.is_empty() {
        (Vec::new(), None)
    } else {
        let components = session.execute("component.list", &json!({})).map_err(|e| e.to_string())?;
        let transforms = sop_ingest::placement_transforms_sha256(&components).map_err(|e| plain(&e.to_string()))?;
        let parts = read_occurrences(&serde_json::to_vec(&components).map_err(|e| e.to_string())?).map_err(|e| plain(&e.to_string()))?;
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
