//! A station's view book: the named views of one assembly, kept beside its cache, and the
//! batch that draws every one of them on a white sheet.
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use egui::{Align, Layout, Ui};
use serde_json::{Value, json};
use solidcraft_theme::Tokens;
use solidcraft_ui_egui::tr;
use solidcraft_ui_kit as kit;
use sop_model::ViewerSnapshot;

/// The index a batch export writes beside its pictures.
pub(crate) const MANIFEST: &str = "pictures-manifest.json";
pub(crate) const LEGACY_INDEX: &str = "viewbook.json";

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
#[derive(Default, Clone)]
pub(crate) struct ViewBook {
    entries: Vec<ViewEntry>,
    next: u64,
    renaming: Option<StationEdit>,
    confirm: Option<ViewBookAction>,
}

#[derive(Clone)]
struct StationEdit {
    index: usize,
    name: String,
    note: String,
    focus: bool,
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

fn numbered_title(base: &str, n: usize) -> String {
    let suffix = format!(" ({n})");
    let prefix = base.chars().take(120 - suffix.len()).collect::<String>();
    format!("{}{suffix}", prefix.trim_end())
}

impl ViewBook {
    pub(crate) fn entries(&self) -> &[ViewEntry] {
        &self.entries
    }

    pub(crate) fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    pub(crate) fn edit_station_details(&mut self, index: usize) {
        self.confirm = None;
        self.renaming = self.entries.get(index).map(|entry| StationEdit { index, name: entry.name.clone(), note: entry.note.clone(), focus: true });
    }

    pub(crate) fn cancel_rename(&mut self) {
        self.renaming = None;
    }

    /// Add a view under `name` (or the next free "视图 NN"), at the end.
    pub(crate) fn add_entry(&mut self, name: Option<&str>, note: &str, snapshot: ViewerSnapshot) -> usize {
        let index = self.entries.len();
        let base = name
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .map(|s| s.chars().take(120).collect::<String>())
            .unwrap_or_else(|| format!("视图 {:02}", index + 1));
        let mut name = base.clone();
        let mut n = 1;
        while self.entries.iter().any(|v| v.name.trim() == name) {
            n += 1;
            name = numbered_title(&base, n);
        }
        let ts = now_ms();
        let id = loop {
            self.next = self.next.wrapping_add(1);
            let id = format!("v{ts}-{}", self.next);
            if !self.entries.iter().any(|e| e.id == id) {
                break id;
            }
        };
        self.entries.push(ViewEntry { id, name, note: note.to_owned(), snapshot, updated_at_ms: ts });
        self.entries.len() - 1
    }

    pub(crate) fn edit_entry(&mut self, index: usize, name: &str, note: String) -> bool {
        if !Self::valid_name(&self.entries, index, name) {
            return false;
        }
        let name = name.trim();
        let Some(entry) = self.entries.get_mut(index) else { return false };
        entry.name = name.to_owned();
        entry.note = note;
        entry.updated_at_ms = now_ms();
        true
    }

    fn valid_name(entries: &[ViewEntry], index: usize, name: &str) -> bool {
        !name.trim().is_empty()
            && name.trim().chars().count() <= 120
            && !name.chars().any(char::is_control)
            && !entries.iter().enumerate().any(|(i, v)| i != index && v.name.trim() == name.trim())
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

    pub(crate) fn to_value(&self, step: &str, bom: Option<&str>) -> Result<Value, String> {
        let entries: Vec<Value> = self.entries.iter().map(entry_value).collect::<Result<_, _>>()?;
        Ok(json!({ "version": 1, "step_sha256": step, "bom_sha256": bom, "entries": entries }))
    }

    fn from_value(value: &Value) -> Result<Self, String> {
        if value.get("step_sha256").is_none()
            && (value.get("saved").is_some()
                || value.get("entries").and_then(Value::as_array).is_some_and(|a| a.iter().any(|x| x.get("file").is_some())))
        {
            return Err(tr!("viewer.book.index").to_owned());
        }
        let version = value.get("version").and_then(Value::as_u64).unwrap_or(0);
        if version != 1 {
            return Err("视图册的格式版本不受支持".into());
        }
        let entries =
            value.get("entries").and_then(Value::as_array).ok_or("视图册缺少条目")?.iter().map(entry_from).collect::<Result<Vec<_>, _>>()?;
        Ok(Self { next: entries.len() as u64, entries, ..Self::default() })
    }

    pub(crate) fn read_exchange(path: &Path, step: &str, bom: Option<&str>) -> Result<Self, String> {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(path).and_then(|f| f.take(ViewerSnapshot::MAX_BYTES + 1).read_to_end(&mut bytes)).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > ViewerSnapshot::MAX_BYTES {
            return Err(tr!("viewer.book.size").to_owned());
        }
        let root: Value = serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes)).map_err(|e| e.to_string())?;
        let book = Self::from_value(&root)?;
        if root.get("step_sha256").and_then(Value::as_str) != Some(step) || root.get("bom_sha256").and_then(Value::as_str) != bom {
            return Err(tr!("viewer.book.source").to_owned());
        }
        if !(1..=16).contains(&book.entries.len()) {
            return Err(tr!("viewer.book.global").to_owned());
        }
        for (i, entry) in book.entries.iter().enumerate() {
            if entry.snapshot.step_sha256 != step || entry.snapshot.bom_sha256.as_deref() != bom {
                return Err(format!("{:02} · {}　{}", i + 1, entry.name, tr!("viewer.book.source")));
            }
            if !Self::valid_name(&book.entries, i, &entry.name)
                || entry.id.trim().is_empty()
                || book.entries[..i].iter().any(|other| other.id.trim() == entry.id.trim())
            {
                return Err(tr!("viewer.book.identifiers").to_owned());
            }
        }
        Ok(book)
    }

    /// Imports are applied to a private draft. Preserve source identifiers and timestamps where possible.
    pub(crate) fn append_unique(&mut self, incoming: Self) -> Result<usize, String> {
        let before = self.entries.len();
        for mut entry in incoming.entries {
            let base = entry.name.trim();
            let mut previous = self.entries.iter().filter(|old| old.note == entry.note && old.snapshot == entry.snapshot);
            if previous
                .any(|old| old.id == entry.id || old.name.trim() == base || (2..=self.entries.len() + 1).any(|n| numbered_title(base, n) == old.name))
            {
                continue;
            }
            if self.entries.len() >= 16 {
                return Err(tr!("viewer.book.global").to_owned());
            }
            let mut name = base.to_owned();
            let mut n = 1;
            while self.entries.iter().any(|old| old.name.trim() == name) {
                n += 1;
                name = numbered_title(base, n)
            }
            entry.name = name;
            while self.entries.iter().any(|old| old.id.trim() == entry.id.trim()) {
                self.next = self.next.wrapping_add(1);
                entry.id = format!("v{}-{}", entry.updated_at_ms, self.next);
            }
            self.entries.push(entry);
        }
        Ok(self.entries.len() - before)
    }

    pub(crate) fn bytes(&self, step: &str, bom: Option<&str>) -> Result<Vec<u8>, String> {
        let bytes = serde_json::to_vec_pretty(&self.to_value(step, bom)?).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > ViewerSnapshot::MAX_BYTES {
            return Err(tr!("viewer.book.size").to_owned());
        }
        Ok(bytes)
    }

    pub(crate) fn save_to_dir(&self, dir: &Path, step: &str, bom: Option<&str>) -> Result<PathBuf, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("无法建立视图册目录：{e}"))?;
        let path = book_path(dir, step, bom);
        let bytes = self.bytes(step, bom)?;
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
    Edit { index: usize, name: String, note: String },
    Replace(usize),
    Move { from: usize, to: usize },
    Delete(usize),
    ExportAllPng,
    Check,
    ImportBook,
    ExportBook,
    Switch(usize),
    LoadExternal(PathBuf),
    ShowStep(usize),
    CancelExport,
    Close,
}

impl ViewBook {
    pub(crate) fn ask_switch(&mut self, action: ViewBookAction) {
        self.renaming = None;
        self.confirm = Some(action)
    }

    pub(crate) fn end_edit(&mut self) {
        self.renaming = None;
        self.confirm = None;
    }

    fn edit_station(&mut self, ui: &mut Ui) -> Option<ViewBookAction> {
        let edit = self.renaming.as_mut()?;
        let t = Tokens::get();
        let mut cancel = false;
        let mut action = None;
        egui::ScrollArea::vertical().id_salt("station-editor").show(ui, |ui| {
            kit::text(ui, tr!("viewer.book.station_name"), kit::Text::Inline);
            let (enter, field) = kit::checked_field(ui, &mut edit.name, tr!("viewer.book.station_name"), false);
            if std::mem::take(&mut edit.focus) {
                field.request_focus()
            }
            let note_id = ui.make_persistent_id("station-note");
            let width = ui.available_width();
            kit::text(ui, tr!("viewer.book.instruction"), kit::Text::Inline);
            let (_, submit) = kit::note_field(ui, note_id, &mut edit.note, tr!("viewer.book.instruction"), None, width, 4. * t.control_height);
            let valid = Self::valid_name(&self.entries, edit.index, &edit.name);
            if !valid {
                kit::settings_state_badge(ui, tr!("viewer.book.name"), kit::SettingsBadgeTone::Warning);
            }
            ui.horizontal_wrapped(|ui| {
                cancel = kit::button(ui, tr!("viewer.book.cancel"), kit::Button::Small).clicked();
                let save = ui.add_enabled_ui(valid, |ui| kit::primary_button(ui, tr!("viewer.book.edit_save"))).inner.clicked();
                if valid && (enter || submit || save) {
                    action = Some(ViewBookAction::Edit { index: edit.index, name: edit.name.trim().to_owned(), note: edit.note.clone() });
                }
            });
        });
        if cancel {
            self.end_edit()
        }
        action
    }

    pub(crate) fn list(
        &mut self,
        ui: &mut Ui,
        thumbnails: &crate::start::previews::Stations,
        active_index: Option<usize>,
        dirty: bool,
        export_progress: Option<(usize, usize)>,
        ready: bool,
    ) -> Option<ViewBookAction> {
        use ViewBookAction as Action;
        let t = Tokens::get();
        let mut action = None;
        let busy = export_progress.is_some();
        if busy {
            self.end_edit()
        }
        if self.renaming.is_some() {
            return self.edit_station(ui);
        }
        ui.horizontal(|ui| {
            if kit::compact_icon_label_button(ui, tr!("viewer.book.add"), "image", !busy && ready).clicked() {
                action = Some(Action::CaptureCurrent);
            }
            if kit::compact_icon_label_button(ui, tr!("viewer.book.append"), "folder-open", !busy && ready).clicked() {
                action = Some(Action::ImportBook);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kit::icon_action(ui, tr!("viewer.place.lanes"), "list", !busy, false).clicked() {
                    action = Some(Action::Close)
                }
                kit::settings_state_badge(
                    ui,
                    &format!("{} / 16", self.entries.len()),
                    if self.entries.len() > 16 { kit::SettingsBadgeTone::Warning } else { kit::SettingsBadgeTone::Neutral },
                );
            });
        });
        ui.separator();
        if self.entries.is_empty() {
            kit::text(ui, tr!("viewer.book.none"), kit::Text::Inline);
            return action;
        }
        let editing = self.renaming.is_some() || self.confirm.is_some();
        let reserved = if editing { t.control_height * 4.0 } else { t.control_height * 3.0 };
        // A fixed action strip keeps every station in the same place when its neighbour is opened.
        if !busy && !editing {
            ui.add_enabled_ui(active_index.is_some() && ready, |ui| {
                let index = active_index.unwrap_or_default();
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = t.space_2;
                    if kit::button(ui, tr!("viewer.book.change"), kit::Button::Small).clicked() && ready {
                        self.confirm = Some(Action::Replace(index));
                        self.renaming = None;
                    }
                    if ui.add_enabled_ui(index > 0, |ui| kit::button(ui, tr!("viewer.book.earlier"), kit::Button::Small)).inner.clicked() {
                        action = Some(Action::Move { from: index, to: index.saturating_sub(1) });
                    }
                    if ui
                        .add_enabled_ui(index + 1 < self.entries.len(), |ui| kit::button(ui, tr!("viewer.book.later"), kit::Button::Small))
                        .inner
                        .clicked()
                    {
                        action = Some(Action::Move { from: index, to: index + 1 });
                    }
                    if kit::button(ui, tr!("viewer.book.rename"), kit::Button::Small).clicked() {
                        self.edit_station_details(index);
                    }
                    if kit::icon_action(ui, tr!("viewer.book.delete"), "trash", true, false).clicked() {
                        self.renaming = None;
                        self.confirm = Some(Action::Delete(index))
                    }
                });
            });
            ui.separator();
        }
        let height = (ui.available_height() - reserved - t.space_12).max(t.control_height);
        egui::ScrollArea::vertical().id_salt("station-views").max_height(height).min_scrolled_height(0.).auto_shrink([false, false]).show(ui, |ui| {
            for (index, entry) in self.entries.iter().enumerate() {
                ui.push_id(&entry.id, |ui| {
                    let active = Some(index) == active_index;
                    let focus = &entry.snapshot.focus;
                    let places = crate::panel::position_roots(focus.iter().flat_map(|f| f.occurrences.iter().map(|p| p.id.as_str()))).len();
                    let note = tr!("viewer.book.row", rows = &focus.len().to_string(), count = &places.to_string());
                    let title = format!("{:02}   {}", index + 1, entry.name);
                    let id = format!("station:{index}");
                    let art = thumbnails.art(&entry.id);
                    let icon = if art.is_some() { "" } else { "image" };
                    let status = if active && dirty { tr!("viewer.book.dirty") } else { "" };
                    let row = kit::Row {
                        label: &title,
                        subtitle: &note,
                        icon,
                        count: status,
                        name: true,
                        selected: active,
                        handle: Some(&id),
                        ..Default::default()
                    };
                    ui.horizontal(|ui| {
                        ui.set_min_height(51.);
                        let mut clicked = false;
                        if art.is_some() {
                            let (rect, response) = ui.allocate_exact_size(egui::vec2(68., 51.), egui::Sense::click());
                            kit::file_preview(ui, ui.make_persistent_id("thumbnail"), rect, art, active, 1.0);
                            clicked = response.clicked();
                        }
                        let title = ui.add_enabled_ui(!busy && ready && !editing, |ui| kit::tree_row(ui, ui.make_persistent_id("view"), &row));
                        if !busy && ready && !editing && (title.inner.clicked || clicked) {
                            action = Some(Action::Activate(index))
                        }
                    });
                    ui.separator();
                });
            }
        });
        if let Some(ask) = self.confirm.clone() {
            let deleting = matches!(ask, Action::Delete(_));
            let prompt = match ask {
                Action::Delete(_) => tr!("viewer.book.confirm_delete"),
                Action::Switch(_) | Action::LoadExternal(_) | Action::ShowStep(_) => tr!("viewer.book.unsaved"),
                _ => tr!("viewer.book.update"),
            };
            kit::text(ui, prompt, kit::Text::Inline);
            ui.horizontal(|ui| {
                if kit::button(ui, tr!("viewer.book.cancel"), kit::Button::Small).clicked() {
                    self.confirm = None
                }
                if kit::button(ui, tr!("viewer.book.ok"), kit::Button::Enabled(deleting || ready)).clicked() {
                    action = Some(ask)
                }
            });
        } else if let Some((done, total)) = export_progress {
            ui.horizontal(|ui| {
                kit::text(ui, &format!("正在出图 {done}/{total}"), kit::Text::Inline);
                if kit::button(ui, "取消出图", kit::Button::Small).clicked() {
                    action = Some(Action::CancelExport)
                }
            });
        } else {
            kit::text(ui, tr!("viewer.book.prompt"), kit::Text::Inline);
            ui.horizontal_wrapped(|ui| {
                if kit::button(ui, tr!("viewer.book.batch"), kit::Button::Enabled(ready)).clicked() {
                    action = Some(Action::ExportAllPng)
                }
                if kit::primary_button(ui, tr!("viewer.book.check")).clicked() {
                    action = Some(Action::Check)
                }
            });
        }
        if action.is_some() {
            self.end_edit()
        }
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
        if self.dir.join(LEGACY_INDEX).try_exists().map_err(|e| e.to_string())? {
            return Err(tr!("viewer.book.overwrite").to_owned());
        }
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
        assert!(book.edit_entry(0, "整机", String::new()));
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

    #[test]
    fn repeated_imports_preserve_long_names_and_do_not_fill_the_book() {
        let name = "支座".repeat(60);
        let mut original = ViewBook::default();
        let mut incoming = ViewBook::default();
        original.add_entry(Some(&name), "", snapshot("A"));
        incoming.add_entry(Some(&name), "", snapshot("B"));
        incoming.add_entry(Some("安装"), "", snapshot("C"));
        let saved = incoming.entries()[1].clone();
        assert_eq!(original.append_unique(incoming.clone()), Ok(2));
        assert_eq!(original.entries()[1].name.chars().count(), 120);
        assert!(original.entries()[1].name.ends_with(" (2)"));
        assert_eq!(original.entries()[2].updated_at_ms, saved.updated_at_ms);
        assert_eq!(original.append_unique(incoming.clone()), Ok(0));
        for _ in 3..16 {
            original.add_entry(None, "", snapshot("D"));
        }
        assert_eq!(original.append_unique(incoming), Ok(0));
        let mut more = ViewBook::default();
        more.add_entry(None, "", snapshot("E"));
        assert!(original.append_unique(more).is_err());
        assert_eq!(original.entries().len(), 16);
    }

    #[test]
    fn station_delivery_preserves_snapshot_contents_and_avoids_duplicate_titles() {
        let mut book = ViewBook::default();
        book.add_entry(Some(" 装配 "), "", snapshot("A"));
        book.add_entry(Some("装配"), "", snapshot("B"));
        assert_eq!(book.entries()[1].name, "装配 (2)");
        assert!(!book.edit_entry(1, " 装配", String::new()));
        assert!(!book.edit_entry(1, "新\n标题", String::new()));
        let value = book.to_value("step", Some("bom")).expect("encode");
        assert_eq!(value.as_object().expect("object").len(), 4);
        assert_eq!(value["entries"][1]["snapshot"]["title"], "B");
        assert_eq!(value["entries"][0]["name"], "装配");
        assert!(value["entries"][0]["updatedAtMs"].is_u64());
        let mut restored = ViewBook::from_value(&value).expect("read book");
        restored.add_entry(Some("装配"), "", snapshot("C"));
        let ids: std::collections::BTreeSet<_> = restored.entries().iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids.len(), 3);
        assert_ne!(MANIFEST, "viewbook.json");
        assert!(ViewBook::from_value(&json!({"version":1,"entries":[],"saved":0})).is_err());
    }
}
