//! Foreground, reference placements and temporary occluders are independent view state.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use egui::{ScrollArea, Ui};
use serde_json::json;
use solidcraft_engine::doc::display_opacity::DisplayOpacity;
use solidcraft_engine::schema::view_navigation::IsolateShow;
use solidcraft_ui_egui::SolveApp;
use solidcraft_ui_kit as kit;
use sop_model::{ViewerDisplay, ViewerOthers, ViewerPlacement, ViewerScope};

use super::{Viewer, picked};
use crate::{
    import,
    panel::{Panel, Picked},
};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    Parts,
    Assembly,
    Detail,
}

#[derive(Clone)]
struct Choosing {
    previous: BTreeMap<String, String>,
    section: Option<Box<(solidcraft_engine::SectionState, Option<solidcraft_ui_egui::dialogs::Dialog>)>>,
    initial_opacity: u8,
    initial_show: IsolateShow,
    hidden: BTreeMap<String, String>,
    query: String,
    positions: Vec<Picked>,
    matches: Vec<usize>,
}

impl Choosing {
    fn filter(&mut self) {
        let terms: Vec<_> = self.query.split_whitespace().map(crate::panel::normalize).collect();
        self.matches.clear();
        for (index, part) in self.positions.iter().enumerate() {
            if !terms.is_empty() {
                let key = crate::panel::normalize(&part.name);
                if !terms.iter().all(|term| key.contains(term) || part.path.contains(term)) {
                    continue;
                }
            }
            self.matches.push(index);
        }
    }
}

#[derive(Clone)]
pub(crate) struct Focus {
    pub mode: Mode,
    pub inset: bool,
    references: BTreeMap<String, String>,
    hidden: BTreeMap<String, String>,
    opacity: u8,
    choosing: Option<Choosing>,
    original: Option<Arc<DisplayOpacity>>,
    painted: BTreeMap<String, u8>,
    restore_show: Option<IsolateShow>,
    transparent: bool,
}

impl Default for Focus {
    fn default() -> Self {
        Self {
            mode: Mode::Parts,
            inset: false,
            references: BTreeMap::new(),
            hidden: BTreeMap::new(),
            opacity: 35,
            choosing: None,
            original: None,
            painted: BTreeMap::new(),
            restore_show: None,
            transparent: false,
        }
    }
}

pub(super) fn placed_bodies<'a>(app: &SolveApp, paths: impl IntoIterator<Item = &'a String>) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    for path in paths {
        if let Some(name) = path.strip_prefix("body:") {
            names.insert(name.to_owned());
            continue;
        }
        let bodies = app.session.occurrence_bodies_shared(&import::path_ids(path)?, true).map_err(|e| e.to_string())?;
        names.extend(bodies.iter().cloned());
    }
    Ok(names)
}

/// A standalone solid has a browser item, but no occurrence path.
pub(super) fn isolate(app: &mut SolveApp, paths: &BTreeSet<String>) -> Result<(), String> {
    if paths.iter().any(|p| p.starts_with("body:")) {
        let bodies = placed_bodies(app, paths)?;
        app.session.execute("browser.visibility", &json!({"visible":true,"isolate":true,"items":bodies})).map_err(|e| e.to_string())?;
        Ok(())
    } else {
        import::isolate(&mut app.session, paths)
    }
}

fn member_of(path: &str, foreground: &BTreeSet<String>) -> bool {
    foreground.iter().any(|root| crate::panel::within(path, root))
}

impl Focus {
    pub(super) fn save_context(&self, source: &import::Assembly, display: &mut ViewerDisplay) -> Result<(), String> {
        display.scope = match self.mode {
            Mode::Parts => ViewerScope::Parts,
            Mode::Assembly => ViewerScope::Assembly,
            Mode::Detail => ViewerScope::Detail,
        };
        display.references = self.references.keys().map(|id| source.placement(id)).collect::<Result<_, _>>()?;
        display.hidden = self.hidden.keys().map(|id| source.placement(id)).collect::<Result<_, _>>()?;
        display.opacity = self.opacity;
        display.locator = self.inset;
        Ok(())
    }

    pub(super) fn restore(source: &import::Assembly, display: &ViewerDisplay) -> Result<Self, String> {
        // A reference stays a reference while temporarily hidden.
        let resolve = |items: &[ViewerPlacement]| -> Result<BTreeMap<String, String>, String> {
            let mut result = BTreeMap::new();
            for item in items {
                source.check_placement(item)?;
                let name = item.path.last().ok_or("缺少参照件名称")?;
                if result.insert(item.id.clone(), name.clone()).is_some() {
                    return Err("参照件或隐藏件位置重复".into());
                }
            }
            Ok(result)
        };
        if !(10..=100).contains(&display.opacity) || display.style > 3 {
            return Err("视图的背景透明度或显示样式无效".into());
        }
        Ok(Self {
            mode: match display.scope {
                ViewerScope::Parts => Mode::Parts,
                ViewerScope::Assembly => Mode::Assembly,
                ViewerScope::Detail => Mode::Detail,
            },
            references: resolve(&display.references)?,
            hidden: resolve(&display.hidden)?,
            opacity: display.opacity,
            inset: display.locator,
            // Snapshot framing queries the visible bounds before updating preferences.
            restore_show: Some(match display.others {
                ViewerOthers::Transparent => IsolateShow::Transparent,
                ViewerOthers::Hidden => IsolateShow::Hidden,
                ViewerOthers::Wireframe => IsolateShow::Wireframe,
            }),
            ..Self::default()
        })
    }

    pub fn choosing(&self) -> bool {
        self.choosing.is_some()
    }

    pub fn reset_scope(&mut self) {
        self.mode = Mode::Parts;
        self.references.clear();
        self.inset = false;
    }

    pub fn has_hidden(&self) -> bool {
        !self.hidden.is_empty()
    }

    pub(super) fn hidden(&self) -> &BTreeMap<String, String> {
        &self.hidden
    }

    pub(super) fn shows_opacity(&self) -> bool {
        self.mode == Mode::Detail || self.mode == Mode::Assembly || self.transparent
    }

    pub(super) fn opacity(&self) -> u8 {
        self.opacity
    }

    pub(super) fn reveal_for_claim(&self, app: &mut SolveApp) -> Result<(), String> {
        import::isolate(&mut app.session, &BTreeSet::new())?;
        self.clone().apply_opacity(app, BTreeMap::new())
    }

    pub fn counts(&self) -> (usize, usize) {
        (self.references.len(), self.hidden.len())
    }

    pub fn local_inset(&self, panel: &Panel) -> bool {
        self.inset && !self.choosing() && !panel.counting() && panel.has_selection() && self.mode != Mode::Assembly
    }

    fn toggle(&mut self, part: Picked) {
        if self.references.remove(&part.path).is_none() {
            self.hidden.remove(&part.path);
            self.references.insert(part.path, part.name);
        }
    }

    pub fn paths(&self, panel: &Panel) -> BTreeSet<String> {
        if panel.counting() {
            return panel.displayed_paths();
        }
        self.display_paths(panel.paths())
    }

    fn display_paths(&self, mut paths: BTreeSet<String>) -> BTreeSet<String> {
        if self.choosing() || self.mode == Mode::Assembly {
            return BTreeSet::new();
        }
        if self.mode == Mode::Detail && !paths.is_empty() {
            paths.extend(self.references.keys().cloned());
        }
        paths
    }

    fn background(&self, app: &SolveApp, foreground: &BTreeSet<String>) -> Result<BTreeMap<String, u8>, String> {
        let mut wanted = BTreeMap::new();
        let has_bg = self.choosing() || self.shows_opacity() && !foreground.is_empty();
        if !has_bg && self.hidden.is_empty() {
            return Ok(wanted);
        }
        let primary = placed_bodies(app, foreground)?;
        if has_bg {
            let names = placed_bodies(app, self.references.keys())?;
            if self.choosing() || self.mode == Mode::Assembly || self.transparent {
                let world = app.session.world_state().map_err(|e| e.to_string())?;
                for body in &world.bodies {
                    if !primary.contains(&body.name) && !(self.choosing() && names.contains(&body.name)) {
                        wanted.insert(body.name.clone(), self.opacity);
                    }
                }
            } else {
                for name in names.difference(&primary) {
                    wanted.insert(name.clone(), self.opacity);
                }
            }
        }
        // A manually hidden cover must also disappear from the translucent isolate layer.
        for name in placed_bodies(app, self.hidden.keys())? {
            wanted.insert(name, 0);
        }
        Ok(wanted)
    }

    fn apply_opacity(&mut self, app: &mut SolveApp, wanted: BTreeMap<String, u8>) -> Result<(), String> {
        if wanted == self.painted {
            return Ok(());
        }
        let original = self.original.get_or_insert_with(|| app.session.visibility.opacity.clone());
        let mut batch = BTreeMap::<u8, Vec<String>>::new();
        for (name, &percent) in &wanted {
            if self.painted.get(name) != Some(&percent) {
                let pct = (u16::from(original.body(name)) * u16::from(percent) / 100) as u8;
                batch.entry(pct).or_default().push(name.clone());
            }
        }
        for name in self.painted.keys().filter(|n| !wanted.contains_key(*n)) {
            batch.entry(original.body(name)).or_default().push(name.clone());
        }
        for (percent, names) in batch {
            for bodies in names.chunks(10_000) {
                app.session.execute("browser.opacity", &json!({"bodies":bodies,"percent":percent})).map_err(|e| e.to_string())?;
            }
        }
        self.painted = wanted;
        if self.painted.is_empty() {
            self.original = None;
        }
        Ok(())
    }

    pub(super) fn transparent(&self) -> bool {
        self.transparent
    }

    fn paint(&mut self, app: &mut SolveApp, foreground: &BTreeSet<String>) -> Result<(), String> {
        let transparent = self.restore_show.take().unwrap_or(app.preferences.isolate_others) == IsolateShow::Transparent;
        // Isolated ghosts already have a fixed 35% fade. Use real bodies so the
        // requested browser.opacity is applied exactly once.
        if !foreground.is_empty() && self.mode != Mode::Assembly && !self.choosing() {
            if transparent && app.session.visibility.before_isolate.is_some() {
                import::isolate(&mut app.session, &BTreeSet::new())?;
            } else if !transparent && self.transparent && app.session.visibility.before_isolate.is_none() {
                isolate(app, &self.display_paths(foreground.clone()))?;
            }
        }
        self.transparent = transparent;
        let wanted = self.background(app, foreground)?;
        self.apply_opacity(app, wanted)
    }

    pub(super) fn retain_background(&mut self, panel: &Panel) {
        if panel.counting() || self.choosing() || self.references.is_empty() {
            return;
        }
        let primary = panel.paths();
        self.references.retain(|id, _| !primary.iter().any(|p| crate::panel::within(p, id) || crate::panel::within(id, p)));
        if self.references.is_empty() && self.mode == Mode::Detail {
            self.mode = Mode::Parts
        }
    }

    pub(super) fn references(&self) -> &BTreeMap<String, String> {
        &self.references
    }

    pub(super) fn merge_references(&mut self, refs: BTreeMap<String, String>) {
        if self.references.is_empty() {
            self.opacity = 100;
        }
        self.references.extend(refs);
        self.mode = Mode::Detail;
    }

    pub(super) fn use_references(&mut self, refs: BTreeMap<String, String>) {
        if !refs.is_empty() {
            self.opacity = 100
        }
        self.references = refs;
        self.mode = if self.references.is_empty() { Mode::Parts } else { Mode::Detail };
    }

    pub(super) fn remove_shared(&mut self, refs: &[String]) {
        for path in refs {
            self.references.remove(path);
        }
        if self.references.is_empty() {
            self.mode = Mode::Parts
        }
    }

    pub(super) fn sync_panel(&self, panel: &mut Panel) {
        panel.mute_background(self.mode != Mode::Parts || self.choosing());
        panel.locate_in_assembly(self.mode == Mode::Assembly && !self.choosing());
    }

    pub fn refresh(&mut self, app: &mut SolveApp, panel: &mut Panel) -> Result<(), String> {
        self.sync_panel(panel);
        if panel.counting() {
            // Zero opacity also blocks picking. Keep the hidden list for exit.
            self.apply_opacity(app, BTreeMap::new())
        } else {
            self.paint(app, &panel.paths())
        }
    }

    pub(super) fn preview_mapping(&mut self, app: &mut SolveApp, primary: &BTreeSet<String>, claimed: &BTreeSet<String>) -> Result<(), String> {
        if primary.is_empty() {
            self.reset_scope();
        }
        if !claimed.is_empty() {
            let keep = |id: &String, _: &mut String| !claimed.iter().any(|path| crate::panel::within(path, id) || crate::panel::within(id, path));
            self.references.retain(keep);
            self.hidden.retain(keep);
            if self.mode == Mode::Detail && self.references.is_empty() {
                self.mode = Mode::Parts;
            }
        }
        isolate(app, &self.display_paths(primary.clone()))?;
        self.paint(app, primary)
    }

    pub fn reset(&mut self, app: &mut SolveApp) -> Result<(), String> {
        self.apply_opacity(app, BTreeMap::new())?;
        *self = Self::default();
        Ok(())
    }

    fn choose(&mut self, app: &SolveApp, panel: &Panel) {
        let primary = panel.paths();
        let mut positions = Vec::new();
        for (_, ids, _) in app.session.doc.placements() {
            if ids.is_empty() {
                continue;
            }
            let path = ids.iter().map(u64::to_string).collect::<Vec<_>>().join("/");
            if member_of(&path, &primary) {
                continue;
            }
            if let Some(name) = ids.last().and_then(|&id| panel.name_of(id)) {
                positions.push(Picked { path, name: name.to_owned() });
            }
        }
        self.choosing = Some(Choosing {
            previous: self.references.clone(),
            section: (!app.session.section.is_empty()).then(|| {
                let editor = app.dialog.as_ref().filter(|d| matches!(d.kind, solidcraft_ui_egui::dialogs::Kind::Section { .. })).cloned();
                Box::new((app.session.section_state(), editor))
            }),
            initial_show: app.preferences.isolate_others,
            hidden: self.hidden.clone(),
            initial_opacity: self.opacity,
            query: String::new(),
            matches: (0..positions.len()).collect(),
            positions,
        });
    }

    fn finish(&mut self, apply: bool) {
        let Some(draft) = self.choosing.take() else {
            return;
        };
        if apply {
            self.mode = if self.references.is_empty() { Mode::Parts } else { Mode::Detail };
        } else {
            self.references = draft.previous;
            self.restore_show = Some(draft.initial_show);
            self.opacity = draft.initial_opacity;
            self.hidden = draft.hidden;
        }
    }

    fn choose_panel(&mut self, ui: &mut Ui, ready: bool) -> (Option<bool>, bool) {
        let Some(draft) = &mut self.choosing else {
            return (None, false);
        };
        let mut done = None;
        let mut changed = false;
        let mut toggle = None;
        ui.horizontal(|ui| {
            kit::text(ui, &format!("背景 {} 处", self.references.len()), kit::Text::Inline);
            done = crate::panel::pick_actions(ui, ready);
        });
        ui.horizontal(|ui| {
            kit::text(ui, "不透明度", kit::Text::Inline);
            let options = kit::Slider { integer: true, format: |x| format!("{x:.0}%"), ..Default::default() };
            changed |= kit::slider(ui, &mut self.opacity, 10..=100, options).changed();
        });
        let hint = "搜索装配名称或位置";
        let mut choices = ScrollArea::vertical().id_salt("background-choices").auto_shrink([false, false]);
        if kit::search_field(ui, ui.make_persistent_id("background-search"), &mut draft.query, hint).changed() {
            draft.filter();
            choices = choices.vertical_scroll_offset(0.0);
        }
        if !self.references.is_empty() {
            ui.horizontal(|ui| {
                kit::text(ui, "已选背景", kit::Text::Inline);
                if kit::button(ui, "清空", kit::Button::Small).clicked() {
                    self.references.clear();
                    changed = true;
                }
            });
            let selected = ScrollArea::vertical().id_salt("background-selected").max_height(ui.available_height() * 0.32);
            selected.show_rows(ui, kit::TREE_ROW_HEIGHT, self.references.len(), |ui, range| {
                for (path, name) in self.references.iter().skip(range.start).take(range.len()) {
                    let target = format!("drop-bg:{path}");
                    let remove = kit::TreeAction { icon: "close", hover_only: false, label: "移出背景", reason: None, target: &target };
                    let entry = kit::Row { label: name, count: path, actions: &[remove], selected: true, ..Default::default() };
                    let clicked = kit::tree_row(ui, ui.make_persistent_id(("bg", path)), &entry);
                    if clicked.actions.first().is_some_and(egui::Response::clicked) {
                        toggle = Some(Picked { path: path.clone(), name: name.clone() });
                    }
                }
            });
        }
        ui.separator();
        let height = kit::TREE_ROW_HEIGHT.max(ui.spacing().interact_size.y);
        choices.show_rows(ui, height, draft.matches.len(), |ui, range| {
            for &index in &draft.matches[range] {
                let part = &draft.positions[index];
                ui.push_id(&part.path, |ui| {
                    ui.horizontal(|ui| {
                        let mut selected = self.references.contains_key(&part.path);
                        let check = kit::checkbox(ui, "", &mut selected);
                        let entry = kit::Row { label: &part.name, count: &part.path, selected, ..Default::default() };
                        let row = kit::tree_row(ui, ui.make_persistent_id("reference"), &entry);
                        if row.clicked || check.changed() {
                            toggle = Some(part.clone());
                        }
                    })
                });
            }
        });
        if let Some(part) = toggle {
            self.toggle(part);
            changed = true;
        }
        (done, changed)
    }
}

impl Viewer {
    pub(super) fn set_opacity(&mut self, app: &mut SolveApp, opacity: u8) {
        let opacity = opacity.clamp(10, 100);
        if self.focus.opacity != opacity {
            self.focus.opacity = opacity;
            self.refresh_background(app);
        }
    }

    pub(crate) fn refresh_background(&mut self, app: &mut SolveApp) {
        if let Err(error) = self.focus.refresh(app, &mut self.panel) {
            self.display_failed(app, error);
        } else {
            self.remember_display(app);
        }
    }

    pub(super) fn hide_selection(&mut self, app: &mut SolveApp) {
        if self.editing() || app.viewport.picking_part() || self.box_pending.is_some() {
            return;
        }
        let mut parts: BTreeMap<_, _> =
            app.session.selection.iter().filter_map(|item| super::selected_part(app, item)).map(|p| (p.path, p.name)).collect();
        if let [solidcraft_engine::Sel::Face { body, .. } | solidcraft_engine::Sel::CutFace { body, .. }] = app.session.selection.as_slice() {
            let world = match app.session.world_state() {
                Ok(world) => world,
                Err(error) => return app.set_status(error.to_string(), true),
            };
            if let Some(i) = world.bodies.iter().position(|b| &b.name == body) {
                let paths = solidcraft_engine::doc::world_body_paths(&app.session.doc, &app.session.model.state());
                if let Some(path) = paths.get(i) {
                    if let Some(&id) = path.last() {
                        parts.insert(super::path_text(path), self.panel.name_of(id).unwrap_or(body).to_owned());
                    } else {
                        parts.insert(format!("body:{body}"), body.clone());
                    }
                }
            }
        }
        if parts.is_empty() && app.session.selection.is_empty() {
            let paths = self.panel.paths();
            for id in crate::panel::position_roots(paths.iter().map(String::as_str)) {
                let label = self
                    .panel
                    .extra_selected()
                    .get(id)
                    .map(String::as_str)
                    .or_else(|| id.rsplit('/').next()?.parse().ok().and_then(|n| self.panel.name_of(n)))
                    .unwrap_or(id);
                parts.insert(id.to_owned(), label.to_owned());
            }
        }
        if parts.is_empty() {
            app.set_status("请先选中零件", false);
            return;
        }
        self.focus.hidden.extend(parts);
        self.present_context(app, false);
    }

    pub(super) fn restore_hidden(&mut self, app: &mut SolveApp, path: Option<&str>) {
        if let Some(path) = path {
            self.focus.hidden.remove(path);
        } else {
            self.focus.hidden.clear();
        }
        if self.focus.hidden.is_empty() {
            self.hidden_open = false;
        }
        self.refresh_background(app);
    }

    pub(crate) fn context_command(&mut self, app: &mut SolveApp, id: &str) {
        if self.editing() {
            return;
        }
        let mut fit = true;
        match id {
            "parts" => self.focus.mode = Mode::Parts,
            "assembly" => self.focus.mode = Mode::Assembly,
            "detail" if !self.focus.references.is_empty() => self.focus.mode = Mode::Detail,
            "detail" | "references" => self.focus.choose(app, &self.panel),
            "locator" => {
                if self.locator.error.is_some() {
                    self.locator = Default::default();
                }
                if self.focus.mode != Mode::Assembly {
                    self.focus.inset = !self.focus.inset;
                    self.remember_display(app);
                    return;
                }
                self.focus.inset = true;
                self.focus.mode = if self.focus.references.is_empty() { Mode::Parts } else { Mode::Detail };
            }
            "hide-part" => return self.hide_selection(app),
            "restore-hidden" => return self.restore_hidden(app, None),
            "reference" => {
                let Some(part) = picked(app) else {
                    app.set_status("请点选装配中的零件", true);
                    return;
                };
                let was_primary = member_of(&part.path, &self.panel.paths());
                if was_primary {
                    let hit = crate::panel::BoxHit {
                        rows: crate::panel::rows_of(&self.rows, &part.path),
                        path: part.path.clone(),
                        name: part.name.clone(),
                    };
                    self.panel.remove_box_hits(&self.rows, &[hit]);
                }
                let adding = !self.focus.references.contains_key(&part.path);
                self.focus.toggle(part);
                if self.focus.references.is_empty() || !self.panel.has_selection() {
                    self.focus.mode = Mode::Parts;
                } else if self.focus.mode == Mode::Parts {
                    self.focus.mode = Mode::Detail;
                }
                fit = was_primary || self.panel.has_selection();
                app.set_status(if adding { "已设为参照" } else { "已移出参照" }, false);
            }
            _ => return,
        }
        self.present_context(app, fit);
    }

    pub(super) fn present_context(&mut self, app: &mut SolveApp, fit: bool) {
        app.viewport.cancel_part_pick();
        if fit && !self.prepare_display(app) {
            return;
        }
        self.return_to_group(app);
        app.session.selection.clear();
        if fit {
            let show = self.focus.restore_show.take().unwrap_or(IsolateShow::Hidden);
            if let Err(error) = app.run("view.isolate_others", json!({"show":show})) {
                app.set_status(error, true);
                return;
            }
            let paths = self.focus.paths(&self.panel);
            if let Err(error) = isolate(app, &paths) {
                self.display_failed(app, error);
                return;
            }
        }
        if let Err(error) = self.focus.refresh(app, &mut self.panel) {
            self.display_failed(app, error);
            return;
        }
        if fit {
            self.display_error = None;
        }
        self.shown = self.focus.paths(&self.panel);
        self.remember_display(app);
        self.panel.refresh_colours(app, false);
        if fit {
            app.fit_view();
        }
    }

    pub(super) fn finish_references(&mut self, app: &mut SolveApp, apply: bool) {
        let prior = self.focus.choosing.as_mut().and_then(|draft| draft.section.take());
        self.focus.finish(apply);
        self.present_context(app, true);
        if !apply && let Some(section) = prior {
            let (state, editor) = *section;
            app.session.set_section_state(state);
            if editor.is_some() {
                app.dialog = editor;
            }
        }
    }

    pub(super) fn follow_references(&mut self, app: &mut SolveApp, ctx: &egui::Context) {
        if !app.home.open
            && !app.is_clean()
            && ctx.memory(|m| m.focused().is_none())
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.finish_references(app, false);
            ctx.request_repaint();
        } else if let Some(part) = picked(app) {
            if member_of(&part.path, &self.panel.paths()) {
                app.set_status("此零件已作为主件选中", true);
            } else {
                self.focus.toggle(part);
            }
            self.present_context(app, false);
            ctx.request_repaint();
        }
    }

    pub(super) fn reference_panel(&mut self, app: &mut SolveApp, ui: &mut Ui) {
        let t = solidcraft_theme::Tokens::get();
        let frame = egui::Frame::new().inner_margin(egui::Margin::symmetric(t.space_10 as i8, t.space_6 as i8));
        let ready = !app.viewport.picking_part() && picked(app).is_none();
        let (done, changed) = frame.show(ui, |ui| self.focus.choose_panel(ui, ready)).inner;
        if let Some(apply) = done {
            self.finish_references(app, apply);
        } else if changed {
            self.present_context(app, false);
        }
        if done.is_some() || changed {
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn reference_actions(&self, path: &str, items: &mut Vec<kit::Item>) {
        if path.is_empty() {
            return;
        }
        let label = if self.focus.references.contains_key(path) { "移出参照" } else { "设为参照" };
        items.push(kit::Item::action("reference", label, "layers"));
        items.push(kit::Item::action("hide-part", "隐藏此件", "eye_off").key("H"));
    }
}
