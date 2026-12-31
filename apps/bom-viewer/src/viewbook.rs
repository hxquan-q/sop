//! A station's view book: the named views of one assembly, kept beside its cache, and the
//! batch that draws every one of them on a white sheet.
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use egui::{Id, Rect};
use serde_json::{Value, json};
use solidcraft_theme::Tokens;
use solidcraft_ui_egui::SolveApp;
use solidcraft_ui_kit as kit;
use sop_model::ViewerSnapshot;

/// The index a batch export writes beside its pictures.
pub(crate) const MANIFEST: &str = "viewbook.json";

/// One named view of the assembly.
#[derive(Clone, Debug)]
pub(crate) struct ViewEntry {
    pub id: String,
    pub name: String,
    pub note: String,
    pub snapshot: ViewerSnapshot,
    pub updated_at_ms: u64,
}

/// The named views of the assembly open, in the order the station keeps them.
#[derive(Default)]
pub(crate) struct ViewBook {
    entries: Vec<ViewEntry>,
    next: u64,
    renaming: Option<(usize, String, bool)>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// A name no file system will read as a path.
pub(crate) fn clean_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        out.push(match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            ch if ch.is_control() => '_',
            ch => ch,
        });
    }
    let trimmed = out.trim().trim_matches('.').trim();
    if trimmed.is_empty() { "视图".to_owned() } else { trimmed.chars().take(80).collect() }
}

/// `01_<name>.png`, numbered so two views of one name never share a file.
pub(crate) fn output_name(index: usize, name: &str) -> String {
    format!("{:02}_{}.png", index + 1, clean_name(name))
}

fn key_hash(step: &str, bom: Option<&str>) -> u64 {
    let mut hasher = DefaultHasher::new();
    step.hash(&mut hasher);
    bom.hash(&mut hasher);
    hasher.finish()
}

/// The book of one assembly, under a directory of books.
pub(crate) fn book_path(dir: &Path, step: &str, bom: Option<&str>) -> PathBuf {
    dir.join(format!("{:016x}.json", key_hash(step, bom)))
}

fn entry_value(entry: &ViewEntry) -> Result<Value, String> {
    let snapshot = serde_json::to_value(&entry.snapshot).map_err(|e| e.to_string())?;
    Ok(json!({
        "id": entry.id,
        "name": entry.name,
        "note": entry.note,
        "updatedAtMs": entry.updated_at_ms,
        "snapshot": snapshot,
    }))
}

fn entry_from(value: &Value) -> Result<ViewEntry, String> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let snapshot = value.get("snapshot").ok_or("视图册缺少视图内容")?;
    Ok(ViewEntry {
        id: text("id"),
        name: text("name"),
        note: text("note"),
        snapshot: serde_json::from_value(snapshot.clone()).map_err(|e| e.to_string())?,
        updated_at_ms: value.get("updatedAtMs").and_then(Value::as_u64).unwrap_or(0),
    })
}

impl ViewBook {
    pub(crate) fn entries(&self) -> &[ViewEntry] {
        &self.entries
    }

    pub(crate) fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    pub(crate) fn cancel_rename(&mut self) {
        self.renaming = None;
    }

    /// Add a view under `name` (or the next free "视图 NN"), at the end.
    pub(crate) fn add_entry(&mut self, name: Option<&str>, note: &str, snapshot: ViewerSnapshot) -> usize {
        let index = self.entries.len();
        let name = name.map(str::to_owned).filter(|name| !name.trim().is_empty()).unwrap_or_else(|| format!("视图 {:02}", index + 1));
        self.next = self.next.wrapping_add(1);
        let ts = now_ms();
        self.entries.push(ViewEntry { id: format!("v{ts}-{}", self.next), name, note: note.to_owned(), snapshot, updated_at_ms: ts });
        self.entries.len() - 1
    }

    pub(crate) fn rename_entry(&mut self, index: usize, name: &str) -> bool {
        let Some(entry) = self.entries.get_mut(index) else { return false };
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        entry.name = name.chars().take(80).collect();
        entry.updated_at_ms = now_ms();
        true
    }

    /// Move the entry at `from` to `to`, keeping every other entry's order.
    pub(crate) fn move_entry(&mut self, from: usize, to: usize) -> bool {
        if from >= self.entries.len() || to >= self.entries.len() || from == to {
            return false;
        }
        self.renaming = None;
        let entry = self.entries.remove(from);
        self.entries.insert(to, entry);
        true
    }

    pub(crate) fn delete_entry(&mut self, index: usize) -> bool {
        if index >= self.entries.len() {
            return false;
        }
        self.renaming = None;
        self.entries.remove(index);
        true
    }

    pub(crate) fn replace_entry(&mut self, index: usize, snapshot: ViewerSnapshot) -> bool {
        let Some(entry) = self.entries.get_mut(index) else { return false };
        entry.snapshot = snapshot;
        entry.updated_at_ms = now_ms();
        true
    }

    fn to_value(&self, step: &str, bom: Option<&str>) -> Result<Value, String> {
        let entries: Vec<Value> = self.entries.iter().map(entry_value).collect::<Result<_, _>>()?;
        Ok(json!({ "version": 1, "step_sha256": step, "bom_sha256": bom, "entries": entries }))
    }

    fn from_value(value: &Value) -> Result<Self, String> {
        let version = value.get("version").and_then(Value::as_u64).unwrap_or(0);
        if version != 1 {
            return Err("视图册的格式版本不受支持".into());
        }
        let entries = value
            .get("entries")
            .and_then(Value::as_array)
            .ok_or("视图册缺少条目")?
            .iter()
            .map(entry_from)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { entries, next: 0, renaming: None })
    }

    pub(crate) fn save_to_dir(&self, dir: &Path, step: &str, bom: Option<&str>) -> Result<PathBuf, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("无法建立视图册目录：{e}"))?;
        let path = book_path(dir, step, bom);
        let bytes = serde_json::to_vec_pretty(&self.to_value(step, bom)?).map_err(|e| e.to_string())?;
        solidcraft_engine::io::safe_write::write_atomic_no_follow(&path, &bytes).map_err(|e| format!("视图册保存失败：{e}"))?;
        Ok(path)
    }

    pub(crate) fn load_from_dir(dir: &Path, step: &str, bom: Option<&str>) -> Result<Self, String> {
        let path = book_path(dir, step, bom);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            // The list was re-saved: the book of the same drawing still stands.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::load_for_step(dir, step),
            Err(error) => return Err(format!("视图册读取失败：{error}")),
        };
        let value: Value = serde_json::from_slice(&bytes).map_err(|e| format!("视图册格式无效：{e}"))?;
        Self::from_value(&value)
    }

    /// The newest book of `step` saved under another list version.
    fn load_for_step(dir: &Path, step: &str) -> Result<Self, String> {
        let Ok(entries) = std::fs::read_dir(dir) else { return Ok(Self::default()) };
        let mut newest: Option<(SystemTime, PathBuf)> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") || path.is_symlink() {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let Ok(value) = serde_json::from_slice::<Value>(&bytes) else { continue };
            if value.get("step_sha256").and_then(Value::as_str) != Some(step) {
                continue;
            }
            let modified = entry.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
            if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
                newest = Some((modified, path));
            }
        }
        let Some((_, path)) = newest else { return Ok(Self::default()) };
        let bytes = std::fs::read(&path).map_err(|e| format!("视图册读取失败：{e}"))?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|e| format!("视图册格式无效：{e}"))?;
        Self::from_value(&value)
    }

    /// Write the index of the book into an export folder, besides the pictures.
    #[cfg(test)]
    pub(crate) fn export_manifest_json(&self, dir: &Path) -> Result<PathBuf, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("无法建立导出目录：{e}"))?;
        let entries: Vec<Value> = self
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| json!({ "file": output_name(index, &entry.name), "id": entry.id, "name": entry.name, "note": entry.note, "updatedAtMs": entry.updated_at_ms }))
            .collect();
        let value = json!({ "version": 1, "entries": entries });
        let path = dir.join(MANIFEST);
        let bytes = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
        solidcraft_engine::io::safe_write::write_atomic_no_follow(&path, &bytes).map_err(|e| format!("视图册索引保存失败：{e}"))?;
        Ok(path)
    }
}

/// The station's view books, under the local application data.
pub(crate) fn books_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join(crate::app_id()).join(crate::obf::obf_str!(0x51, "viewbooks"))
}

/// What the drawer asks the window to do.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ViewBookAction {
    CaptureCurrent,
    Activate(usize),
    Rename { index: usize, name: String },
    Replace(usize),
    Move { from: usize, to: usize },
    Delete(usize),
    ExportAllPng,
    CancelExport,
    Close,
}

impl ViewBook {
    /// The right-hand drawer: capture, pick, rename, move, delete, and draw them all.
    pub(crate) fn show_drawer(
        &mut self,
        ctx: &egui::Context,
        app: &mut SolveApp,
        view: Rect,
        active_index: Option<usize>,
        export_progress: Option<(usize, usize)>,
    ) -> Option<ViewBookAction> {
        let t = Tokens::get();
        let width = (18.0 * t.space_24).min((view.width() - t.space_16).max(200.0));
        let rect = Rect::from_min_size(egui::pos2(view.right() - width, view.top()), egui::vec2(width, view.height().max(120.0)));
        let mut action = None;
        let busy = export_progress.is_some();
        if busy {
            self.renaming = None;
        }
        let shown = kit::Container::new(ctx, kit::Surface::Popup).area(Id::unique("bom-viewbook")).fixed_pos(rect.min).order(egui::Order::Foreground).show(ctx, |ui| {
            egui::Frame::new().fill(t.dialog_body).stroke(egui::Stroke::new(1.0, t.border)).inner_margin(t.space_12).show(ui, |ui| {
                ui.set_width(width - 2.0 * t.space_12);
                ui.horizontal(|ui| {
                    kit::text(ui, "视图册", kit::Text::Inline);
                    if kit::button(ui, "关闭", kit::Button::Enabled(true)).clicked() {
                        self.renaming = None;
                        action = Some(ViewBookAction::Close);
                    }
                });
                if kit::button(ui, "抓取当前视图", kit::Button::Enabled(!busy)).clicked() {
                    action = Some(ViewBookAction::CaptureCurrent);
                }
                egui::ScrollArea::vertical().id_salt("viewbook-entries").max_height(ui.available_height() - 6.0 * t.control_height).show(ui, |ui| {
                    for (index, entry) in self.entries.iter().enumerate() {
                        ui.horizontal(|ui| {
                            let active = active_index == Some(index);
                            if kit::button(ui, entry.name.as_str(), kit::Button::Enabled(!active && !busy)).clicked() {
                                action = Some(ViewBookAction::Activate(index));
                            }
                            if kit::icon_action(ui, "更新为当前视图", "rotate-ccw", !busy, false).clicked() {
                                action = Some(ViewBookAction::Replace(index));
                            }
                            if kit::icon_action(ui, "上移", "arrow_left", !busy && index > 0, false).clicked()
                                && let Some(from) = index.checked_sub(1)
                            {
                                action = Some(ViewBookAction::Move { from: index, to: from });
                            }
                            if kit::icon_action(ui, "下移", "arrow_right", !busy && index + 1 < self.entries.len(), false).clicked() {
                                action = Some(ViewBookAction::Move { from: index, to: index + 1 });
                            }
                            if kit::icon_action(ui, "重命名", "pencil", !busy, false).clicked() {
                                self.renaming = Some((index, entry.name.clone(), true));
                            }
                            if kit::icon_action(ui, "删除", "trash", !busy, false).clicked() {
                                action = Some(ViewBookAction::Delete(index));
                            }
                        });
                    }
                });
                let mut finish_rename: Option<Option<(usize, String)>> = None;
                if let Some((index, name, focus)) = &mut self.renaming {
                    ui.horizontal(|ui| {
                        let response = ui.text_edit_singleline(name);
                        if *focus {
                            response.request_focus();
                            *focus = false;
                        }
                        let enter = ui.input(|input| input.key_pressed(egui::Key::Enter));
                        let esc = ui.input(|input| input.key_pressed(egui::Key::Escape));
                        if (response.lost_focus() && enter) || kit::button(ui, "确定", kit::Button::Small).clicked() {
                            finish_rename = Some(Some((*index, name.clone())));
                        } else if esc || kit::button(ui, "取消", kit::Button::Small).clicked() {
                            finish_rename = Some(None);
                        }
                    });
                }
                if let Some(outcome) = finish_rename {
                    self.renaming = None;
                    if let Some((index, name)) = outcome {
                        action = Some(ViewBookAction::Rename { index, name });
                    }
                }
                if let Some((done, total)) = export_progress {
                    kit::text(ui, &format!("正在出图 {done}/{total}"), kit::Text::Inline);
                    if kit::button(ui, "取消出图", kit::Button::Enabled(true)).clicked() {
                        action = Some(ViewBookAction::CancelExport);
                    }
                } else if !self.entries.is_empty() && kit::button(ui, "全部导出 PNG", kit::Button::Enabled(true)).clicked() {
                    action = Some(ViewBookAction::ExportAllPng);
                }
            });
        });
        app.register_viewer_overlay(shown.response.rect);
        action
    }
}

/// One batch of white-sheet pictures, one per view, and the index beside them.
pub(crate) struct BatchExport {
    dir: PathBuf,
    queue: Vec<(String, ViewerSnapshot)>,
    index: usize,
    saved: usize,
    failed: usize,
    cancelled: bool,
    manifest: Vec<Value>,
}

impl BatchExport {
    pub(crate) fn start(dir: PathBuf, entries: &[ViewEntry]) -> Self {
        let queue = entries.iter().enumerate().map(|(index, entry)| (output_name(index, &entry.name), entry.snapshot.clone())).collect();
        Self { dir, queue, index: 0, saved: 0, failed: 0, cancelled: false, manifest: Vec::new() }
    }

    pub(crate) fn check_targets(&self) -> Result<(), String> {
        let manifest = self.dir.join(MANIFEST);
        if manifest.try_exists().map_err(|e| format!("无法核对导出目录：{e}"))? {
            return Err(format!("导出目录已存在 {MANIFEST}，请新建或选择空目录"));
        }
        for (name, _) in &self.queue {
            let target = self.dir.join(name);
            if target.try_exists().map_err(|e| format!("无法核对导出目录：{e}"))? {
                return Err(format!("导出目录已存在同名文件 {name}，请新建或选择空目录"));
            }
        }
        Ok(())
    }

    pub(crate) fn current_entry(&self) -> Option<(&str, &ViewerSnapshot)> {
        self.queue.get(self.index).map(|(name, snapshot)| (name.as_str(), snapshot))
    }

    pub(crate) fn next_output_path(&self) -> Option<PathBuf> {
        self.current_entry().map(|(name, _)| self.dir.join(name))
    }

    pub(crate) fn mark_saved(&mut self) {
        if let Some((name, _)) = self.queue.get(self.index) {
            self.manifest.push(json!({ "file": name, "saved": true }));
        }
        self.saved += 1;
        self.index += 1;
    }

    pub(crate) fn mark_failed(&mut self, reason: &str) {
        if let Some((name, _)) = self.queue.get(self.index) {
            self.manifest.push(json!({ "file": name, "saved": false, "reason": reason }));
        }
        self.failed += 1;
        self.index += 1;
    }

    pub(crate) fn cancel(&mut self) {
        self.cancelled = true;
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.cancelled
    }

    pub(crate) fn progress(&self) -> (usize, usize) {
        (self.index.min(self.queue.len()), self.queue.len())
    }

    pub(crate) fn finished(&self) -> bool {
        self.index >= self.queue.len()
    }

    pub(crate) fn counts(&self) -> (usize, usize) {
        (self.saved, self.failed)
    }

    /// Write the index of what the batch drew, and say how it ended.
    pub(crate) fn finish_manifest(&self) -> Result<PathBuf, String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("无法建立导出目录：{e}"))?;
        let value = json!({ "version": 1, "saved": self.saved, "failed": self.failed, "cancelled": self.cancelled, "entries": self.manifest });
        let path = self.dir.join(MANIFEST);
        let bytes = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
        solidcraft_engine::io::safe_write::create_atomic(&path, &bytes).map_err(|e| format!("视图册索引保存失败：{e}"))?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(title: &str) -> ViewerSnapshot {
        ViewerSnapshot {
            version: ViewerSnapshot::VERSION,
            title: title.into(),
            step_sha256: "00".repeat(32),
            bom_sha256: None,
            engine_revision: "0".repeat(40),
            placement_index_sha256: None,
            transform_sha256: None,
            camera: sop_model::Camera {
                eye: [0.0, 0.0, 10.0],
                target: [0.0, 0.0, 0.0],
                up: [0.0, 1.0, 0.0],
                projection: sop_model::Projection::Orthographic,
                scale: 10.0,
            },
            viewport: [800, 600],
            focus: Vec::new(),
            display: None,
        }
    }

    #[test]
    fn entries_keep_their_order_and_names() {
        let mut book = ViewBook::default();
        book.add_entry(None, "", snapshot("a"));
        book.add_entry(Some("装配总览"), "", snapshot("b"));
        assert_eq!(book.entries().len(), 2);
        assert_eq!(book.entries()[0].name, "视图 01");
        assert!(book.move_entry(1, 0));
        assert_eq!(book.entries()[0].name, "装配总览");
        assert!(book.rename_entry(0, "整机"));
        assert_eq!(book.entries()[0].name, "整机");
        assert!(book.delete_entry(0));
        assert_eq!(book.entries().len(), 1);
        assert!(!book.move_entry(3, 0));
    }

    #[test]
    fn a_book_round_trips_through_its_file() {
        let dir = std::env::temp_dir().join(format!("bom-viewbook-{}", std::process::id()));
        let mut book = ViewBook::default();
        book.add_entry(Some("A"), "note", snapshot("a"));
        book.save_to_dir(&dir, "step", None).expect("save");
        let loaded = ViewBook::load_from_dir(&dir, "step", None).expect("load");
        assert_eq!(loaded.entries().len(), 1);
        assert_eq!(loaded.entries()[0].snapshot.title, "a");
        let manifest = book.export_manifest_json(&dir).expect("manifest");
        let value: Value = serde_json::from_slice(&std::fs::read(manifest).unwrap()).unwrap();
        assert_eq!(value["entries"][0]["file"], "01_A.png");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn output_names_cannot_leave_the_folder() {
        let escaped = output_name(0, "../../etc/passwd");
        assert!(!escaped.contains('/') && !escaped.contains('\\') && !escaped.contains(':'));
        assert!(escaped.starts_with("01_") && escaped.ends_with("etc_passwd.png"));
        assert_eq!(clean_name(".."), "视图");
        assert_eq!(output_name(9, "a\\b:c"), "10_a_b_c.png");
    }

    #[test]
    fn the_batch_advances_one_view_at_a_time() {
        let entries = vec![ViewEntry { id: "1".into(), name: "A".into(), note: String::new(), snapshot: snapshot("a"), updated_at_ms: 0 }];
        let mut batch = BatchExport::start(std::env::temp_dir(), &entries);
        assert_eq!(batch.progress(), (0, 1));
        assert!(batch.next_output_path().is_some_and(|path| path.ends_with("01_A.png")));
        batch.mark_saved();
        assert!(batch.finished());
        assert_eq!(batch.counts(), (1, 0));
        let manifest = batch.finish_manifest().expect("manifest");
        std::fs::remove_file(manifest).ok();
    }
}
