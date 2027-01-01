//! Studio consumes snapshots. The PNG folder's index cannot recreate a camera or an occurrence.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use egui::Ui;
use solidcraft_ui_egui::{SolveApp, tr};
use solidcraft_ui_kit as kit;
use sop_model::{BomMatchState, Projection, ViewerOthers, ViewerScope, ViewerSnapshot};

use super::{Viewer, snapshot};
use crate::panel::within;
use crate::viewbook::{self, ViewBookAction};

#[derive(Default)]
pub(super) struct Report {
    errors: Vec<String>,
    warnings: Vec<String>,
}

impl Report {
    pub(super) fn show(&self, ui: &mut Ui, entries: &[viewbook::ViewEntry]) -> Option<ViewBookAction> {
        let count = entries.len();
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            if kit::button(ui, tr!("viewer.book.back"), kit::Button::Small).clicked() {
                action = Some(ViewBookAction::Close)
            }
            kit::text(ui, &tr!("viewer.book.summary", count = &count.to_string()), kit::Text::Inline);
        });
        ui.separator();
        let height = (ui.available_height() - solidcraft_theme::Tokens::get().control_height * 2.0).max(1.);
        egui::ScrollArea::vertical().id_salt("handover-report").max_height(height).min_scrolled_height(0.).auto_shrink([false, false]).show(
            ui,
            |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                if self.errors.is_empty() {
                    kit::settings_state_badge(ui, tr!("viewer.book.ready"), kit::SettingsBadgeTone::Success);
                }
                for note in &self.errors {
                    kit::text(ui, note, kit::Text::Inline);
                    ui.separator();
                }
                for note in &self.warnings {
                    kit::settings_state_badge(ui, tr!("viewer.book.check"), kit::SettingsBadgeTone::Warning);
                    kit::text(ui, note, kit::Text::Inline);
                    ui.separator();
                }
                for (i, entry) in entries.iter().enumerate() {
                    let focus = &entry.snapshot.focus;
                    let places = crate::panel::position_roots(focus.iter().flat_map(|f| f.occurrences.iter().map(|p| p.id.as_str()))).len();
                    let refs = entry.snapshot.display.as_ref().map_or(0, |d| d.references.len());
                    let row = kit::Row {
                        label: &format!("{:02}   {}", i + 1, entry.name),
                        subtitle: &tr!("viewer.book.row", rows = &focus.len().to_string(), count = &places.to_string()),
                        count: &tr!("viewer.place.reference_count", count = &refs.to_string()),
                        name: true,
                        icon: "image",
                        ..Default::default()
                    };
                    if kit::tree_row(ui, ui.make_persistent_id(("checked-view", i)), &row).clicked {
                        action = Some(ViewBookAction::Activate(i))
                    }
                }
            },
        );
        if ui.add_enabled_ui(self.errors.is_empty(), |ui| kit::primary_button(ui, tr!("viewer.book.export"))).inner.clicked() {
            action = Some(ViewBookAction::ExportBook)
        }
        action
    }
}

fn supported_camera(camera: &sop_model::Camera) -> bool {
    if camera.projection != Projection::Orthographic {
        return false;
    }
    // A level Studio orbit has a Z-up frame with no roll. Reuse the native snapshot conversion.
    let base = solidcraft_viewport::Camera { yaw: 0., ..Default::default() };
    snapshot::camera_from(camera, base).is_ok_and(|view| view.roll.abs() <= 1e-6)
}

fn display_issues(view: &ViewerSnapshot) -> Vec<&'static str> {
    let mut errors = Vec::new();
    let [w, h] = view.viewport;
    if w.min(h) == 0 || w.max(h) > w.min(h).saturating_mul(5) {
        errors.push(tr!("viewer.book.viewport"))
    }
    if !supported_camera(&view.camera) {
        errors.push(tr!("viewer.book.camera"))
    }
    if !(1..=sop_model::LABEL_GROUP_COLORS.len()).contains(&view.focus.len()) {
        errors.push(tr!("viewer.book.rows"))
    }
    if let Some(d) = &view.display {
        if d.scope == ViewerScope::Assembly || d.others != ViewerOthers::Hidden {
            errors.push(tr!("viewer.book.assembly"))
        }
        if !d.extra_selection.is_empty() {
            errors.push(tr!("viewer.book.extra"))
        }
        if !d.hidden.is_empty() {
            errors.push(tr!("viewer.book.hidden"))
        }
        if d.explode_factor.is_some_and(|f| f != 0.0) {
            errors.push(tr!("viewer.book.explode"))
        }
        if d.sections.len() > 1
            || d.sections.iter().any(|s| s.normal.iter().all(|x| *x == 0.) || s.origin.iter().chain(&s.normal).any(|x| !x.is_finite()))
        {
            errors.push(tr!("viewer.book.section"))
        }
    }
    errors
}

fn positions(view: &ViewerSnapshot) -> Result<BTreeMap<&str, Option<u32>>, &'static str> {
    let mut owners: BTreeMap<&str, Option<u32>> = BTreeMap::new();
    let targets = view.focus.iter().flat_map(|f| f.occurrences.iter().map(move |p| (p.id.as_str(), Some(f.row))));
    let background = view.display.iter().filter(|d| d.scope == ViewerScope::Detail).flat_map(|d| d.references.iter().map(|p| (p.id.as_str(), None)));
    for (id, owner) in targets.chain(background) {
        if owners.len() >= 128 || id.is_empty() || owners.keys().any(|p| within(id, p) || within(p, id)) {
            return Err(tr!("viewer.book.invalid"));
        }
        owners.insert(id, owner);
    }
    Ok(owners)
}

#[derive(Default)]
struct Conflicts {
    shared: BTreeSet<String>,
    nested: BTreeSet<String>,
    multiple: bool,
}

impl Viewer {
    fn conflicts(&self, owners: &BTreeMap<&str, Option<u32>>) -> Conflicts {
        let mut result = Conflicts::default();
        let Some(source) = &self.source else { return result };
        let mut primary = BTreeMap::new();
        let mut background = Vec::new();
        for part in source.assembly.placements().iter().filter(|p| !p.bodies.is_empty()) {
            let path = part.occurrence_id.as_str();
            let Some(def) = path.rsplit('/').next().and_then(|v| v.parse().ok()).and_then(|key| self.panel.components.get(&key)) else { continue };
            let mut parent = path;
            loop {
                if let Some(owner) = owners.get(parent) {
                    if let Some(key) = owner {
                        if primary.insert(*def, *key).is_some_and(|first| first != *key) {
                            result.multiple = true
                        }
                    } else {
                        background.push((*def, parent, path))
                    }
                    break;
                }
                let Some((head, _)) = parent.rsplit_once('/') else { break };
                parent = head;
            }
        }
        for (def, id, path) in background {
            if primary.contains_key(&def) {
                if path == id {
                    result.shared.insert(id.to_owned());
                } else {
                    result.nested.insert(id.to_owned());
                }
            }
        }
        result
    }

    pub(super) fn shared_references(&self, app: &SolveApp) -> Result<Vec<String>, String> {
        let view = self.snapshot(app)?;
        let owners = positions(&view).map_err(str::to_owned)?;
        let conflicts = self.conflicts(&owners);
        if !conflicts.nested.is_empty() {
            return Err(tr!("viewer.book.nested").to_owned());
        }
        let Some(source) = &self.source else { return Err(tr!("viewer.book.none_ready").to_owned()) };
        // Never remove a subassembly just because some of its leaves share a definition.
        if source.assembly.placements().iter().any(|p| conflicts.shared.contains(&p.occurrence_id) && p.subtree_body_count > p.bodies.len()) {
            return Err(tr!("viewer.book.nested").to_owned());
        }
        Ok(conflicts.shared.into_iter().collect())
    }

    fn examine(&self) -> Report {
        let mut report = Report::default();
        if let Some(e) = &self.viewbook_error {
            report.errors.push(e.clone());
            return report;
        }
        let Some(source) = self.source.as_ref() else {
            report.errors.push(tr!("viewer.book.none_ready").to_owned());
            return report;
        };
        if source.bom_sha256.is_none() || !(1..=16).contains(&self.viewbook.entries().len()) {
            report.errors.push(tr!("viewer.book.global").to_owned());
            return report;
        }
        let mut chains = BTreeSet::new();
        let mut duplicate = BTreeSet::new();
        for part in source.assembly.placements() {
            if !chains.insert(&part.path) {
                duplicate.insert(&part.path);
            }
        }
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        for (i, item) in self.viewbook.entries().iter().enumerate() {
            let v = &item.snapshot;
            let message = |why: &str| format!("{:02} · {}　{why}", i + 1, item.name);
            let name = item.name.trim();
            if !names.insert(name)
                || name.is_empty()
                || name.chars().count() > 120
                || item.name.chars().any(char::is_control)
                || item.id.trim().is_empty()
                || !ids.insert(item.id.trim())
            {
                report.errors.push(message(tr!("viewer.book.identifiers")))
            }
            if v.bom_sha256 != source.bom_sha256 {
                report.errors.push(message(tr!("viewer.book.source")));
                continue;
            }
            if v.transform_sha256.is_none()
                || v.placement_index_sha256.is_none()
                || v.engine_revision.len() != 40
                || !v.engine_revision.bytes().all(|c| c.is_ascii_hexdigit())
            {
                report.errors.push(message(tr!("viewer.book.origin")));
                continue;
            }
            if let Err(e) = snapshot::check_source(v, source, &self.rows) {
                report.errors.push(message(&e));
                continue;
            }
            for e in display_issues(v) {
                report.errors.push(message(e))
            }
            let selected = v
                .focus
                .iter()
                .filter_map(|f| self.rows.iter().find(|r| r.bom_row == f.row && r.part_no == f.part_no && !r.part_no.trim().is_empty()))
                .collect::<Vec<_>>();
            if selected.len() != v.focus.len() || selected.iter().any(|r| !r.state.is_settled()) {
                report.errors.push(message(tr!("viewer.book.review")))
            } else if selected.iter().any(|r| r.state == BomMatchState::Confirmed) {
                report.warnings.push(message(tr!("viewer.book.confirmed")))
            }
            let owners = match positions(v) {
                Ok(o) => o,
                Err(e) => {
                    report.errors.push(message(e));
                    continue;
                }
            };
            if owners.keys().any(|id| {
                source
                    .assembly
                    .names(id)
                    .is_none_or(|chain| chain.is_empty() || chain.iter().any(|n| n.trim().is_empty()) || duplicate.contains(chain))
            }) {
                report.errors.push(message(tr!("viewer.book.ambiguous")));
            }
            {
                let conflict = self.conflicts(&owners);
                if !conflict.shared.is_empty() || !conflict.nested.is_empty() {
                    report.warnings.push(message(tr!("viewer.book.conflict")))
                }
                if conflict.multiple {
                    report.warnings.push(message(tr!("viewer.book.multiple")))
                }
            }
        }
        report
    }

    fn book_bytes(&self) -> Result<Vec<u8>, String> {
        let source = self.source.as_ref().ok_or_else(|| tr!("viewer.book.none_ready").to_owned())?;
        self.viewbook.bytes(&source.assembly.sha256, source.bom_sha256.as_deref())
    }

    pub(super) fn inspect_book(&mut self) {
        let mut report = self.examine();
        if report.errors.is_empty()
            && let Err(e) = self.book_bytes()
        {
            report.errors.push(e)
        }
        self.book_report = Some(report);
    }

    pub(super) fn publish_book(&self, path: &Path, replace: bool) -> Result<(), String> {
        self.check_destination(path)?;
        if !path.extension().is_some_and(|v| v.eq_ignore_ascii_case("json")) {
            return Err(tr!("viewer.book.limit").to_owned());
        }
        if path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(viewbook::MANIFEST) || replace && n.eq_ignore_ascii_case(viewbook::LEGACY_INDEX)) {
            return Err(tr!("viewer.book.overwrite").to_owned());
        }
        let report = self.examine();
        if let Some(e) = report.errors.first() {
            return Err(e.clone());
        }
        snapshot::publish(path, &self.book_bytes()?, replace)
    }

    pub(super) fn export_book(&mut self, app: &mut SolveApp) {
        let Some(path) = rfd::FileDialog::new().add_filter(tr!("viewer.book.title"), &["json"]).set_file_name("assembly.viewbook.json").save_file()
        else {
            return;
        };
        let result = path.try_exists().map_err(|e| e.to_string()).and_then(|exists| self.publish_book(&path, exists));
        match result {
            Ok(()) => {
                self.book_report = None;
                app.set_status(tr!("viewer.book.saved").to_owned(), false)
            }
            Err(e) => {
                self.inspect_book();
                app.set_status(e, true)
            }
        }
    }
}

impl Viewer {
    pub(super) fn detach_station(&mut self) {
        self.viewbook_active = None;
        self.captured = None;
        self.confirm_shared = None;
        self.book_report = None;
        self.viewbook.end_edit();
    }

    pub(super) fn ask_transition(&mut self, action: ViewBookAction) {
        self.viewbook_open = true;
        self.book_report = None;
        self.viewbook.ask_switch(action)
    }

    pub(super) fn has_station_edits(&self, app: &SolveApp) -> bool {
        if self.viewbook_active.is_none() {
            return false;
        }
        let (Some(saved), Ok(mut current)) = (self.captured.as_ref(), self.snapshot(app)) else { return true };
        // Window resizing alone does not edit the stored framing.
        current.viewport = saved.viewport;
        current != *saved
    }

    pub(super) fn open_stations(&mut self, app: &mut SolveApp, path: &Path) {
        if self.saving_picture() || self.editing() || app.is_loading_parts() {
            return app.set_status(tr!("viewer.place.busy").to_owned(), true);
        }
        match self.import_stations(app, path) {
            Ok(n) => {
                self.viewbook_open = true;
                self.viewbook.end_edit();
                self.book_report = None;
                app.set_status(tr!("viewer.book.appended", count = &n.to_string()), false);
            }
            Err(e) => app.set_status(e, true),
        }
    }

    pub(super) fn import_stations(&mut self, app: &SolveApp, path: &Path) -> Result<usize, String> {
        if let Some(e) = &self.viewbook_error {
            return Err(e.clone());
        }
        let source = self.source.as_ref().ok_or(tr!("viewer.book.none_ready"))?;
        let incoming = viewbook::ViewBook::read_exchange(path, &source.assembly.sha256, source.bom_sha256.as_deref())?;
        if self.viewbook.entries().iter().any(|v| v.snapshot.bom_sha256 != source.bom_sha256 || v.snapshot.step_sha256 != source.assembly.sha256) {
            return Err(tr!("viewer.book.source").to_owned());
        }
        for (i, entry) in incoming.entries().iter().enumerate() {
            self.prepare_view(app, &entry.snapshot).map_err(|e| format!("{:02} · {}　{e}", i + 1, entry.name))?;
        }
        let mut merged = self.viewbook.clone();
        let n = merged.append_unique(incoming)?;
        if n > 0 {
            merged.save_to_dir(&self.viewbooks_dir, &source.assembly.sha256, source.bom_sha256.as_deref())?;
            self.viewbook = merged;
            self.book_report = None;
        }
        Ok(n)
    }
}
