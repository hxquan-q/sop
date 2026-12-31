//! Manual review belongs to one pair of input files. Keep the automatic results intact
//! so a withdrawal, including after a restart, can restore the same evidence.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use solidcraft_engine::doc::DesignLink;
use solidcraft_engine::io::{safe_write, vfs};
use sop_model::{BomCandidateGroup, BomMatchState, ViewerMaterial};

const VERSION: u64 = 1;
const MAX_BYTES: usize = 16 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReviewVerdict {
    Confirmed,
    Claimed { occurrences: Vec<String>, note: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReviewDecision {
    pub(crate) bom_row: u32,
    pub(crate) part_no: String,
    pub(crate) verdict: ReviewVerdict,
    pub(crate) updated_at_ms: u64,
    /// The row's own content. A decision follows its row to a re-saved list, never to a changed row.
    pub(crate) row_sha256: Option<String>,
}

/// Decisions that followed their rows into a changed BOM, and those left for review.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Carried {
    pub(crate) kept: usize,
    pub(crate) dropped: usize,
}

/// What one BOM row says, apart from how it matched the drawing.
fn row_digest(row: &ViewerMaterial) -> Result<String, String> {
    let text = serde_json::to_vec(&json!([row.part_no, row.drawing_no, row.name, row.specification, row.qty_product])).map_err(|e| e.to_string())?;
    Ok(DesignLink::file_digest(&text))
}

#[derive(Clone, Debug)]
pub(crate) struct ReviewStore {
    step_sha256: String,
    bom_sha256: Option<String>,
    decisions: BTreeMap<u32, ReviewDecision>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReviewSummary {
    pub(crate) total: usize,
    pub(crate) matched: usize,
    pub(crate) confirmed: usize,
    pub(crate) needs_review: usize,
    pub(crate) not_found: usize,
    /// Subset of confirmed rows, never an extra state.
    pub(crate) claimed_count: usize,
}

pub(crate) fn default_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(path).join(crate::app_id()).join(crate::obf::obf_str!(0x3D, "reviews")))
}

#[cfg(test)]
fn directory() -> Result<PathBuf, String> {
    default_dir().ok_or_else(|| "找不到本机应用数据目录".to_owned())
}

fn path_text(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| format!("无法读取路径 {}", path.display()))
}

fn claim(occurrences: Vec<String>, note: Option<String>) -> Result<ReviewVerdict, String> {
    let mut seen = BTreeSet::new();
    let mut selected = Vec::new();
    for path in occurrences {
        let path = path.trim();
        let ids = crate::import::path_ids(path)?;
        if ids.iter().zip(path.split('/')).any(|(id, segment)| *id == 0 || segment != id.to_string()) {
            return Err(format!("安装位置无效 {path}"));
        }
        if seen.insert(path.to_owned()) {
            selected.push(path.to_owned());
        }
    }
    if selected.is_empty() {
        return Err("请先指定至少一个零件".to_owned());
    }
    Ok(ReviewVerdict::Claimed { occurrences: selected, note })
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str, String> {
    value.get(name).and_then(Value::as_str).ok_or_else(|| format!("缺少或无效的字段 {name}"))
}

fn can_confirm(row: &ViewerMaterial) -> bool {
    row.state != BomMatchState::NotFound && row.candidates.iter().any(|g| !g.occurrences.is_empty())
}

// Value keeps the last value of a repeated key. After parsing valid JSON, count
// member separators outside strings so a second "decisions" cannot erase a list.
fn member_count(bytes: &[u8]) -> usize {
    let mut in_string = false;
    let mut bytes = bytes.iter();
    let mut count = 0;
    while let Some(&c) = bytes.next() {
        match c {
            b'\\' if in_string => {
                bytes.next();
            }
            b'"' => in_string = !in_string,
            b':' if !in_string => count += 1,
            _ => {}
        }
    }
    count
}

impl ReviewDecision {
    fn encode(&self) -> Value {
        let mut record = json!({
            "bom_row": self.bom_row, "part_no": self.part_no, "updated_at_ms": self.updated_at_ms
        });
        if let Some(hash) = &self.row_sha256 {
            record["row_sha256"] = json!(hash);
        }
        match &self.verdict {
            ReviewVerdict::Confirmed => record["verdict"] = json!("confirmed"),
            ReviewVerdict::Claimed { occurrences, note } => {
                record["verdict"] = json!("claimed");
                record["occurrences"] = json!(occurrences);
                record["note"] = json!(note);
            }
        }
        record
    }

    fn decode(record: &Value) -> Result<Self, String> {
        let bom_row = record["bom_row"].as_u64().and_then(|x| u32::try_from(x).ok()).ok_or("清单行号无效")?;
        let part_no = field(record, "part_no")?.to_owned();
        let updated_at_ms = record["updated_at_ms"].as_u64().ok_or("核对时间无效")?;
        let verdict = match field(record, "verdict")? {
            "confirmed" if record.get("occurrences").is_none() && record.get("note").is_none() => ReviewVerdict::Confirmed,
            "claimed" => {
                let ids: Vec<String> = serde_json::from_value(record["occurrences"].clone()).map_err(|e| format!("安装位置无效 {e}"))?;
                let note: Option<String> = serde_json::from_value(record["note"].clone()).map_err(|e| format!("备注无效 {e}"))?;
                claim(ids, note)?
            }
            _ => return Err(format!("第 {bom_row} 行核对方式无效")),
        };
        let row_sha256 = record.get("row_sha256").and_then(Value::as_str).map(str::to_owned);
        Ok(Self { bom_row, part_no, verdict, updated_at_ms, row_sha256 })
    }
}

impl ReviewStore {
    pub(crate) fn empty(step_sha256: &str, bom_sha256: Option<&str>) -> Self {
        Self { step_sha256: step_sha256.to_owned(), bom_sha256: bom_sha256.map(str::to_owned), decisions: BTreeMap::new() }
    }

    #[cfg(test)]
    pub(crate) fn load(step_sha256: &str, bom_sha256: Option<&str>) -> Result<Self, String> {
        Self::load_from_dir(&directory()?, step_sha256, bom_sha256)
    }

    /// dir is the reviews directory itself. Never put external strings in file names.
    pub(crate) fn load_from_dir(dir: &Path, step_sha256: &str, bom_sha256: Option<&str>) -> Result<Self, String> {
        if step_sha256.trim().is_empty() || bom_sha256.is_some_and(|s| s.trim().is_empty()) {
            return Err("核对记录缺少图纸或清单摘要".to_owned());
        }
        let mut store = Self { step_sha256: step_sha256.into(), bom_sha256: bom_sha256.map(str::to_owned), decisions: BTreeMap::new() };
        let path = store.path(dir);
        vfs::check_new_read(path_text(&path)?).map_err(|e| format!("无法核对文件位置，{e}"))?;
        if path.is_symlink() {
            return Err(format!("核对记录不能是符号链接，{}", path.display()));
        }
        let bytes = match vfs::read(path_text(&path)?, MAX_BYTES) {
            Ok(data) => data,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(store),
            Err(e) => return Err(format!("读取核对记录失败，{}，{e}", path.display())),
        };
        store.decode(&bytes).map_err(|e| format!("核对记录无效，{}，{e}", path.display()))?;
        Ok(store)
    }

    fn path(&self, dir: &Path) -> PathBuf {
        let identity = json!([self.step_sha256, self.bom_sha256]).to_string();
        let digest = DesignLink::file_digest(identity.as_bytes());
        dir.join(format!("{digest}.json"))
    }

    /// Whether the reviews directory already holds decisions for exactly this drawing and list.
    pub(crate) fn exists_in_dir(dir: &Path, step_sha256: &str, bom_sha256: Option<&str>) -> bool {
        Self::empty(step_sha256, bom_sha256).path(dir).is_file()
    }

    /// Decisions from other saved versions of the same drawing's list. A row whose own content is
    /// unchanged keeps its decision; a row that changed is left for review. Only the newest list of
    /// the drawing is the baseline, and anything it cannot place in this list counts as dropped.
    pub(crate) fn carry_from_dir(
        dir: &Path,
        step_sha256: &str,
        bom_sha256: Option<&str>,
        rows: &[ViewerMaterial],
        known_path: impl Fn(&str) -> bool,
    ) -> Result<(Self, Carried), String> {
        let mut store = Self::empty(step_sha256, bom_sha256);
        if bom_sha256.is_none() {
            return Ok((store, Carried::default()));
        }
        let own = store.path(dir);
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok((store, Carried::default())),
            Err(e) => return Err(format!("读取核对记录目录失败，{}，{e}", dir.display())),
        };
        let mut files: Vec<(SystemTime, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") || path.is_symlink() || path == own {
                    return None;
                }
                Some((entry.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH), path))
            })
            .collect();
        files.sort_by_key(|file| std::cmp::Reverse(file.0));
        let mut baseline: Option<Vec<Value>> = None;
        for (_, path) in files {
            let Ok(bytes) = std::fs::read(&path) else { continue };
            if bytes.len() as u64 > MAX_BYTES as u64 {
                continue;
            }
            let Ok(data) = serde_json::from_slice::<Value>(&bytes) else { continue };
            if data["version"].as_u64() != Some(VERSION) || data["step_sha256"].as_str() != Some(step_sha256) {
                continue;
            }
            // A list-less drawing leaves no BOM decisions to carry.
            if data["bom_sha256"].as_str().is_none_or(|bom| bom.trim().is_empty()) {
                continue;
            }
            let Some(records) = data["decisions"].as_array() else { continue };
            baseline = Some(records.clone());
            break;
        }
        let Some(records) = baseline else { return Ok((store, Carried::default())) };
        let digests: Vec<Option<String>> = rows.iter().map(|row| row_digest(row).ok()).collect();
        let mut seen = 0usize;
        for item in &records {
            seen += 1;
            let Ok(mut decision) = ReviewDecision::decode(item) else { continue };
            let found = match &decision.row_sha256 {
                Some(hash) => {
                    let mut hits = rows.iter().enumerate().filter(|(i, _)| digests[*i].as_deref() == Some(hash.as_str()));
                    match (hits.next(), hits.next()) {
                        (Some((i, _)), None) => Some(i),
                        _ => None,
                    }
                }
                None => {
                    let mut hits = rows.iter().enumerate().filter(|(_, row)| row.part_no == decision.part_no);
                    match (hits.next(), hits.next()) {
                        (Some((i, _)), None) => Some(i),
                        _ => None,
                    }
                }
            };
            let Some(i) = found else { continue };
            let row = &rows[i];
            if store.decisions.contains_key(&row.bom_row) {
                continue;
            }
            let placeable = match &decision.verdict {
                ReviewVerdict::Confirmed => can_confirm(row),
                ReviewVerdict::Claimed { occurrences, .. } => occurrences.iter().all(|path| known_path(path)),
            };
            if !placeable {
                continue;
            }
            decision.bom_row = row.bom_row;
            decision.part_no.clone_from(&row.part_no);
            decision.row_sha256 = digests[i].clone();
            store.decisions.insert(row.bom_row, decision);
        }
        let kept = store.decisions.len();
        Ok((store, Carried { kept, dropped: seen.saturating_sub(kept) }))
    }

    fn decode(&mut self, bytes: &[u8]) -> Result<(), String> {
        let data: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if data["version"].as_u64() != Some(VERSION) {
            return Err("不支持的核对记录版本".to_owned());
        }
        if field(&data, "step_sha256")? != self.step_sha256 || data.get("bom_sha256") != Some(&json!(self.bom_sha256)) {
            return Err("图纸或清单摘要不一致".to_owned());
        }
        let records = data["decisions"].as_array().ok_or("核对记录列表无效")?;
        let fields = std::iter::once(&data).chain(records).filter_map(Value::as_object).map(serde_json::Map::len).sum::<usize>();
        if member_count(bytes) != fields {
            return Err("核对记录字段重复、缺失或无效".into());
        }
        for item in records {
            let decision = ReviewDecision::decode(item)?;
            let row = decision.bom_row;
            if self.decisions.insert(row, decision).is_some() {
                return Err(format!("第 {row} 行核对记录重复"));
            }
        }
        Ok(())
    }

    /// Only the host has the loaded assembly. Validate the automatic input rows
    /// and full instance paths before projecting a saved file or publishing a change.
    pub(crate) fn validate_for(&self, source: &crate::import::Source, baseline_rows: &[ViewerMaterial]) -> Result<(), String> {
        if self.step_sha256 != source.assembly.sha256 || self.bom_sha256 != source.bom_sha256 {
            return Err("核对记录与图纸或清单不一致".to_owned());
        }
        let rows: BTreeMap<_, _> = baseline_rows.iter().map(|row| (row.bom_row, row)).collect();
        for (&id, decision) in &self.decisions {
            let row = rows.get(&id).filter(|r| r.part_no == decision.part_no).ok_or_else(|| format!("第 {id} 行物料与核对记录不一致"))?;
            match &decision.verdict {
                ReviewVerdict::Confirmed if !can_confirm(row) => return Err(format!("第 {id} 行没有可确认的候选零件")),
                ReviewVerdict::Claimed { occurrences, .. } => {
                    if let Some(missing) = occurrences.iter().find(|path| source.assembly.names(path).is_none()) {
                        return Err(format!("第 {id} 行指定的安装位置不存在，{missing}"));
                    }
                }
                ReviewVerdict::Confirmed => {}
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn save(&self) -> Result<PathBuf, String> {
        self.save_to_dir(&directory()?)
    }

    pub(crate) fn save_to_dir(&self, dir: &Path) -> Result<PathBuf, String> {
        let path = self.path(dir);
        let bytes = serde_json::to_vec(&json!({
            "version": VERSION, "step_sha256": self.step_sha256, "bom_sha256": self.bom_sha256,
            "decisions": self.decisions.values().map(ReviewDecision::encode).collect::<Vec<_>>(),
        }))
        .map_err(|e| format!("无法编码核对记录，{e}"))?;
        if bytes.len() > MAX_BYTES {
            return Err("核对记录超过 16 MB".to_owned());
        }
        vfs::check_new(path_text(&path)?).map_err(|e| format!("无法核对保存位置，{e}"))?;
        vfs::create_dir_all(path_text(dir)?)
            .and_then(|()| safe_write::write_atomic_no_follow(&path, &bytes))
            .map_err(|e| format!("保存核对记录失败，{}，{e}", path.display()))?;
        Ok(path)
    }

    fn record(&mut self, row: &ViewerMaterial, verdict: ReviewVerdict) -> Result<(), String> {
        let time = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| format!("系统时间无效，{e}"))?;
        let updated_at_ms = u64::try_from(time.as_millis()).map_err(|_| "核对时间超出范围")?;
        let decision =
            ReviewDecision { bom_row: row.bom_row, part_no: row.part_no.clone(), verdict, updated_at_ms, row_sha256: Some(row_digest(row)?) };
        self.decisions.insert(row.bom_row, decision);
        Ok(())
    }

    pub(crate) fn confirm_row(&mut self, row: &ViewerMaterial) -> Result<(), String> {
        if !can_confirm(row) {
            return Err("未找到候选零件，请在三维视图中指定".into());
        }
        if row.state == BomMatchState::Confirmed && self.for_row(row).is_some() {
            return Ok(());
        }
        self.record(row, ReviewVerdict::Confirmed)
    }

    pub(crate) fn claim_row(&mut self, row: &ViewerMaterial, occurrences: Vec<String>, note: Option<String>) -> Result<(), String> {
        self.record(row, claim(occurrences, note)?)
    }

    pub(crate) fn withdraw_row(&mut self, bom_row: u32) -> Result<bool, String> {
        Ok(self.decisions.remove(&bom_row).is_some())
    }

    pub(crate) fn decision(&self, bom_row: u32) -> Option<&ReviewDecision> {
        self.decisions.get(&bom_row)
    }

    pub(crate) fn decisions(&self) -> &BTreeMap<u32, ReviewDecision> {
        &self.decisions
    }

    fn for_row(&self, row: &ViewerMaterial) -> Option<&ReviewVerdict> {
        let decision = self.decision(row.bom_row)?;
        (decision.part_no == row.part_no).then_some(&decision.verdict)
    }

    fn state(&self, row: &ViewerMaterial) -> BomMatchState {
        match self.for_row(row) {
            Some(ReviewVerdict::Claimed { .. }) => BomMatchState::Confirmed,
            Some(ReviewVerdict::Confirmed) if can_confirm(row) => BomMatchState::Confirmed,
            _ => row.state,
        }
    }

    fn project(&self, row: &ViewerMaterial) -> ViewerMaterial {
        let candidates = match self.for_row(row) {
            Some(ReviewVerdict::Claimed { occurrences, .. }) => vec![BomCandidateGroup {
                component: row.drawing_no.as_deref().filter(|text| !text.is_empty()).unwrap_or(&row.part_no).to_owned(),
                count: crate::panel::position_roots(occurrences.iter().map(String::as_str)).len() as u32,
                occurrences: occurrences.clone(),
                reason: "人工指定".to_owned(),
            }],
            _ => row.candidates.clone(),
        };
        ViewerMaterial {
            bom_row: row.bom_row,
            part_no: row.part_no.clone(),
            drawing_no: row.drawing_no.clone(),
            name: row.name.clone(),
            specification: row.specification.clone(),
            qty_product: row.qty_product.clone(),
            state: self.state(row),
            candidates,
            // Keep the original evidence available to the review report after confirmation.
            differences: row.differences.clone(),
            sequence: row.sequence.clone(),
            parent_sequence: row.parent_sequence.clone(),
        }
    }

    /// ViewerMaterial deliberately has no Clone implementation in the shared model.
    pub(crate) fn projected_rows(&self, baseline_rows: &[ViewerMaterial]) -> Vec<ViewerMaterial> {
        baseline_rows.iter().map(|row| self.project(row)).collect()
    }

    pub(crate) fn apply_to_rows(&self, baseline_rows: &[ViewerMaterial], target_rows: &mut [ViewerMaterial]) {
        let originals: BTreeMap<_, _> = baseline_rows.iter().map(|r| (r.bom_row, r)).collect();
        for target in target_rows {
            if let Some(original) = originals.get(&target.bom_row) {
                *target = self.project(original);
            }
        }
    }

    pub(crate) fn summary(&self, rows: &[ViewerMaterial]) -> ReviewSummary {
        let mut counts = ReviewSummary { total: rows.len(), ..ReviewSummary::default() };
        for row in rows {
            match self.state(row) {
                BomMatchState::Matched => counts.matched += 1,
                BomMatchState::Confirmed => counts.confirmed += 1,
                BomMatchState::NeedsReview => counts.needs_review += 1,
                BomMatchState::NotFound => counts.not_found += 1,
            }
            if matches!(self.for_row(row), Some(ReviewVerdict::Claimed { .. })) {
                counts.claimed_count += 1;
            }
        }
        counts
    }
}

fn append_cell(out: &mut String, text: &str) {
    // CSV quoting alone does not stop Excel from executing an imported formula.
    let formula = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}').starts_with(['=', '+', '-', '@']);
    let quoted = text.contains([',', '"', '\r', '\n']);
    if quoted {
        out.push('"');
    }
    if formula {
        out.push('\'');
    }
    if quoted {
        out.push_str(&text.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(text);
    }
}

pub(crate) fn export_review_csv(path: &Path, rows: &[ViewerMaterial], store: &ReviewStore) -> Result<(), String> {
    if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("csv")) {
        return Err("请使用 .csv 文件保存核对表".into());
    }
    vfs::check_new(path_text(path)?).map_err(|e| format!("无法核对导出位置，{e}"))?;
    let mut csv = String::from("\u{feff}行号,料号,图号,名称,规格,BOM用量,匹配件数,当前状态,核对方式,差异说明,备注,匹配路径\r\n");
    for row in rows {
        let state = store.state(row);
        let (method, note, paths) = match store.for_row(row) {
            Some(ReviewVerdict::Claimed { occurrences, note }) => {
                ("人工指定", note.as_deref().unwrap_or_default(), occurrences.iter().map(String::as_str).collect::<Vec<_>>())
            }
            verdict => {
                let method = match state {
                    BomMatchState::Confirmed if verdict.is_some() => "人工确认",
                    BomMatchState::Matched => "自动匹配",
                    _ => "",
                };
                let mut seen = BTreeSet::new();
                let paths = row.candidates.iter().flat_map(|g| &g.occurrences).map(String::as_str).filter(|id| seen.insert(*id)).collect();
                (method, "", paths)
            }
        };
        let count = crate::panel::position_roots(paths.iter().copied()).len();
        let detail = if row.differences.is_empty() && state != BomMatchState::NeedsReview { String::new() } else { crate::panel::differences(row) };
        let columns = [
            &row.bom_row.to_string(),
            row.part_no.as_str(),
            row.drawing_no.as_deref().unwrap_or_default(),
            &row.name,
            row.specification.as_deref().unwrap_or_default(),
            &crate::panel::quantity(row.qty_product.as_ref()),
            &count.to_string(),
            crate::panel::state_label(state),
            method,
            &detail,
            note,
            &paths.join("; "),
        ];
        for (i, value) in columns.iter().enumerate() {
            if i != 0 {
                csv.push(',');
            }
            append_cell(&mut csv, value);
        }
        csv.push_str("\r\n");
    }
    safe_write::write_atomic_no_follow(path, csv.as_bytes()).map_err(|e| format!("导出核对表失败，{}，{e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::tests::material;
    use std::fs;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!("review-{tag}-{}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn load(&self) -> ReviewStore {
            ReviewStore::load_from_dir(&self.0, "drawing", Some("list")).unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn not_found() -> ViewerMaterial {
        let mut row = material(7, "Pin", "销", &[]);
        row.state = BomMatchState::NotFound;
        row.candidates.clear();
        row.differences.clear();
        row
    }

    // Run the two entry points with a private app directory, without changing
    // the environment of other tests in this process.
    fn isolated(tag: &str) -> Option<PathBuf> {
        if let Some(root) = std::env::var_os("BOM_REVIEW_TEST_ROOT") {
            let root = PathBuf::from(root);
            assert_eq!(directory().unwrap(), root.join(crate::app_id()).join("reviews"));
            return Some(root);
        }
        let scratch = Scratch::new(tag);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env("LOCALAPPDATA", &scratch.0)
            .env("BOM_REVIEW_TEST_ROOT", &scratch.0)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::read_dir(scratch.0.join(crate::app_id()).join("reviews")).unwrap().count(), 1);
        None
    }

    #[test]
    fn default_location_is_private_to_the_two_inputs() {
        if isolated("location").is_none() {
            return;
        }
        let mut store = ReviewStore::load("drawing", Some("list")).unwrap();
        assert!(store.decisions().is_empty());
        store.confirm_row(&material(4, "Plate", "板", &["2/4"])).unwrap();
        let path = store.save().unwrap();
        assert_eq!(path.parent(), Some(directory().unwrap().as_path()));
        assert_eq!(path.file_stem().unwrap().to_str().unwrap().len(), 64);
        assert_eq!(ReviewStore::load("drawing", Some("list")).unwrap().decisions(), store.decisions());
        for (step, bom) in [("drawing", None), ("drawing", Some("other")), ("changed", Some("list"))] {
            assert!(ReviewStore::load(step, bom).unwrap().decisions().is_empty());
        }
    }

    #[test]
    fn an_imported_assembly_validates_claims_against_real_paths() {
        let Some(root) = isolated("assembly") else { return };
        solidcraft_engine_app::install();
        let step = root.join("assembly.step");
        fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/step-conformance/cylinder_twice.step"), &step).unwrap();
        let crate::import::Loaded::Assembly { materials, .. } = crate::import::load(&step, None, None).unwrap() else { panic!("expected assembly") };
        let digest = &materials.source.assembly.sha256;
        let mut store = ReviewStore::load(digest, None).unwrap();
        let row = &materials.rows[0];
        let path = &row.candidates[0].occurrences[0];
        store.claim_row(row, vec![path.clone()], Some("注: \"A:B\" \\".into())).unwrap();
        store.validate_for(&materials.source, &materials.rows).unwrap();
        store.save().unwrap();
        let mut restored = ReviewStore::load(digest, None).unwrap();
        restored.validate_for(&materials.source, &materials.rows).unwrap();
        assert_eq!(restored.decisions(), store.decisions());
        assert!(ReviewStore::load("other", None).unwrap().validate_for(&materials.source, &materials.rows).is_err());
        restored.claim_row(row, vec![format!("{path}/9999")], None).unwrap();
        assert!(restored.validate_for(&materials.source, &materials.rows).unwrap_err().contains("安装位置不存在"));
        assert!(restored.withdraw_row(row.bom_row).unwrap());
        restored.validate_for(&materials.source, &materials.rows).unwrap();
        let mut shown = store.projected_rows(&materials.rows);
        restored.apply_to_rows(&materials.rows, &mut shown);
        assert_eq!(shown[0].candidates, row.candidates);
        assert_eq!(shown[0].state, row.state);
    }

    #[test]
    fn manual_review_round_trip_withdrawal_restores_the_complete_baseline() {
        let temp = Scratch::new("roundtrip");
        let mut store = temp.load();
        let mut matched = material(2, "Base", "底座", &["2/1"]);
        matched.state = BomMatchState::Matched;
        matched.differences.clear();
        let rows = vec![matched, material(4, "Plate", "板", &["2/4", "2/5"]), not_found()];
        let original = serde_json::to_value(&rows).unwrap();
        assert_eq!(store.summary(&rows), ReviewSummary { total: 3, matched: 1, needs_review: 1, not_found: 1, ..Default::default() });
        store.confirm_row(&rows[1]).unwrap();
        store.claim_row(&rows[2], vec!["2/9".into(), "2/8".into(), "2/9".into()], Some("检查过".into())).unwrap();
        assert!(store.decision(4).unwrap().updated_at_ms > 0);
        let file = store.save_to_dir(&temp.0).unwrap();
        let mut reopened = temp.load();
        assert_eq!(reopened.decisions(), store.decisions());
        let mut projected = reopened.projected_rows(&rows);
        assert_eq!(projected[1].candidates, rows[1].candidates);
        assert_eq!(projected[2].candidates[0].occurrences, ["2/9", "2/8"]);
        assert_eq!(projected[2].candidates[0].count, 2);
        assert_eq!(projected[2].candidates[0].reason, "人工指定");
        assert_eq!(reopened.summary(&rows), ReviewSummary { total: 3, matched: 1, confirmed: 2, claimed_count: 1, ..Default::default() });
        assert_eq!(reopened.summary(&projected), reopened.summary(&rows));
        assert!(reopened.withdraw_row(4).unwrap());
        assert!(!reopened.withdraw_row(4).unwrap());
        assert!(reopened.withdraw_row(7).unwrap());
        assert_eq!(reopened.save_to_dir(&temp.0).unwrap(), file);
        projected.reverse();
        temp.load().apply_to_rows(&rows, &mut projected);
        projected.reverse();
        assert_eq!(serde_json::to_value(projected).unwrap(), original);
        assert_eq!(serde_json::to_value(&rows).unwrap(), original);
        assert!(temp.load().decisions().is_empty());
    }

    #[test]
    fn an_empty_or_invalid_claim_never_overwrites_the_last_good_decision() {
        let temp = Scratch::new("invalid");
        let row = not_found();
        let mut store = temp.load();
        assert!(store.confirm_row(&row).is_err());
        store.claim_row(&row, vec!["3/5".into()], None).unwrap();
        let previous = store.clone();
        for paths in [vec![], vec![" ".into()], vec!["3/5".into(), "bad".into()], vec!["3//5".into()], vec!["3/0".into()]] {
            assert!(store.claim_row(&row, paths, None).is_err());
            assert_eq!(store.decisions(), previous.decisions());
        }
        let mut other = not_found();
        other.part_no = "Different".into();
        assert_eq!(store.project(&other).state, BomMatchState::NotFound);
        assert_eq!(store.summary(&[other]).claimed_count, 0);
    }

    #[test]
    fn a_corrupt_or_misplaced_file_is_an_error_and_is_not_repaired_on_load() {
        let temp = Scratch::new("corrupt");
        let store = temp.load();
        let file = store.save_to_dir(&temp.0).unwrap();
        let valid: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let row = json!({"bom_row":1,"part_no":"P","updated_at_ms":123,"verdict":"confirmed"});
        let mut data = valid.clone();
        for (k, v) in [
            ("version", json!(3)),
            ("bom_sha256", json!(null)),
            ("step_sha256", json!("changed")),
            ("decisions", json!([row, row])),
            ("decisions", json!([{"bom_row":1,"part_no":"P","updated_at_ms":1,"verdict":"claimed","occurrences":[]}])),
        ] {
            data[k] = v;
            let bytes = serde_json::to_vec(&data).unwrap();
            fs::write(&file, &bytes).unwrap();
            assert!(ReviewStore::load_from_dir(&temp.0, "drawing", Some("list")).is_err());
            assert_eq!(fs::read(&file).unwrap(), bytes);
            data = valid.clone();
        }
        let repeated = valid.to_string().replacen('{', r#"{"decisions":[{"bom_row":42}],"#, 1);
        fs::write(&file, repeated).unwrap();
        assert!(ReviewStore::load_from_dir(&temp.0, "drawing", Some("list")).unwrap_err().contains("重复"));
        assert!(export_review_csv(&file, &[], &store).is_err());
        fs::write(&file, b"{").unwrap();
        assert!(ReviewStore::load_from_dir(&temp.0, "drawing", Some("list")).unwrap_err().contains("核对记录无效"));
    }

    #[test]
    fn csv_pairs_a_utf8_header_and_escaped_evidence_with_effective_paths() {
        let temp = Scratch::new("csv");
        let mut store = temp.load();
        let mut original = material(1, "F,\"1\"", "盖\r\n板", &["2/1", "2/1/8", "2/1"]);
        original.part_no = "=1+2".into();
        let rows = [original, not_found()];
        store.confirm_row(&rows[0]).unwrap();
        store.claim_row(&rows[1], vec!["2/8".into(), "2/7".into()], Some("甲,\"乙\"\n丙".into())).unwrap();
        let file = temp.0.join("review.csv");
        export_review_csv(&file, &rows, &store).unwrap();
        let report = fs::read_to_string(&file).unwrap();
        assert!(report.starts_with("\u{feff}行号,料号,图号,名称,规格,BOM用量,匹配件数,当前状态,核对方式,差异说明,备注,匹配路径\r\n"));
        assert!(report.contains("1,'=1+2,\"F,\"\"1\"\"\",\"盖\r\n板\",M3×8,2 件,1,已确认,人工确认,件数 BOM 2 / 模型 3,,2/1; 2/1/8\r\n"));
        assert!(report.ends_with("2 件,2,已确认,人工指定,,\"甲,\"\"乙\"\"\n丙\",2/8; 2/7\r\n"));
        export_review_csv(&file, &store.projected_rows(&rows), &store).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), report);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_outputs_do_not_follow_a_link_over_an_input() {
        let temp = Scratch::new("links");
        let store = temp.load();
        let original = temp.0.join("input");
        fs::write(&original, b"unchanged").unwrap();
        let file = store.path(&temp.0);
        std::os::unix::fs::symlink(&original, &file).unwrap();
        assert!(store.save_to_dir(&temp.0).is_err());
        let csv = temp.0.join("report.csv");
        std::os::unix::fs::symlink(&original, &csv).unwrap();
        assert!(export_review_csv(&csv, &[], &store).is_err());
        let missing = ReviewStore::load_from_dir(&temp.0, "unlinked", None).unwrap().path(&temp.0);
        std::os::unix::fs::symlink(temp.0.join("gone"), missing).unwrap();
        assert!(ReviewStore::load_from_dir(&temp.0, "unlinked", None).is_err());
        assert_eq!(fs::read(&original).unwrap(), b"unchanged");
    }

    #[test]
    fn carried_decisions_use_one_baseline_and_skip_what_no_longer_fits() {
        let temp = Scratch::new("carry");
        let set_mtime = |path: &Path, secs: u64| {
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1_000_000 + secs)).unwrap();
        };
        let mut older = ReviewStore::empty("drawing", Some("older"));
        for row in [material(1, "A", "盖", &["1/1"]), material(2, "B", "板", &["1/2"]), material(3, "C", "销", &["1/3"])] {
            older.confirm_row(&row).unwrap();
        }
        let older_file = older.save_to_dir(&temp.0).unwrap();
        set_mtime(&older_file, 1);
        // A list-less file is never a baseline for BOM decisions.
        let mut no_bom = ReviewStore::empty("drawing", None);
        no_bom.confirm_row(&material(1, "A", "盖", &["1/1"])).unwrap();
        let no_bom_file = no_bom.save_to_dir(&temp.0).unwrap();
        set_mtime(&no_bom_file, 2);
        let mut newest = ReviewStore::empty("drawing", Some("newest"));
        newest.confirm_row(&material(2, "B", "板", &["1/2"])).unwrap();
        newest.claim_row(&not_found(), vec!["1/9".into()], None).unwrap();
        let newest_file = newest.save_to_dir(&temp.0).unwrap();
        set_mtime(&newest_file, 3);

        // Only the newest list is the baseline: the older revision's decisions are not counted as dropped.
        let rows = [material(2, "B", "板", &["1/2"]), not_found()];
        let (store, carried) = ReviewStore::carry_from_dir(&temp.0, "drawing", Some("current"), &rows, |path| path == "1/9").unwrap();
        assert_eq!(carried, Carried { kept: 2, dropped: 0 });
        assert_eq!(store.decisions().len(), 2);
        assert!(
            matches!(store.decision(7).map(|decision| &decision.verdict), Some(ReviewVerdict::Claimed { occurrences, .. }) if occurrences == &vec!["1/9".to_owned()])
        );

        // A confirmed row that no longer offers a candidate and a claim whose path is gone are both dropped.
        let mut gone = material(2, "B", "板", &["1/2"]);
        gone.state = BomMatchState::NotFound;
        gone.candidates.clear();
        let rows = [gone, not_found()];
        let (store, carried) = ReviewStore::carry_from_dir(&temp.0, "drawing", Some("current"), &rows, |_| false).unwrap();
        assert_eq!(carried, Carried { kept: 0, dropped: 2 });
        assert!(store.decisions().is_empty());

        // Without a BOM there is nothing to carry over.
        let rows = [material(2, "B", "板", &["1/2"]), not_found()];
        let (store, carried) = ReviewStore::carry_from_dir(&temp.0, "drawing", None, &rows, |_| true).unwrap();
        assert_eq!(carried, Carried::default());
        assert!(store.decisions().is_empty());
    }
}
