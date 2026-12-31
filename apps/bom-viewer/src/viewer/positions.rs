use egui::{Align, Key, Layout, Modifiers, Rect, Ui, UiBuilder};
use solidcraft_engine::Sel;
use solidcraft_theme::Tokens;
use solidcraft_ui_egui::{SolveApp, viewport};
use solidcraft_ui_kit as kit;
use solidcraft_viewport::Camera;

use super::{Viewer, import, picked};

pub(super) struct Positions {
    original: Camera,
    paths: Vec<String>,
    index: usize,
}

/// Use the same framing as a viewport pick, leaving the click and all BOM checkboxes intact.
fn frame(app: &mut SolveApp, id: &str) -> Result<(), String> {
    if app.is_loading_parts() {
        return Err("零件仍在加载".into());
    }
    let path = import::path_ids(id)?;
    let original = std::mem::replace(&mut app.session.selection, vec![Sel::Occurrence { path }]);
    let bounds = viewport::selection_bounds(app);
    app.session.selection = original;
    let bounds = bounds.ok_or("这个位置没有可见零件")?;
    app.animate_to_bounds(with_context(bounds));
    Ok(())
}

/// The host around one position, so the view shows where the part sits and not just the part.
fn with_context(bounds: solidcraft_engine::geom::Aabb3) -> solidcraft_engine::geom::Aabb3 {
    use solidcraft_engine::kernel::api::Vec3;
    let c = bounds.center();
    let (lo, hi) = (bounds.min, bounds.max);
    let grow = 2.2;
    let (hx, hy, hz) = ((hi.x - lo.x) * 0.5 * grow, (hi.y - lo.y) * 0.5 * grow, (hi.z - lo.z) * 0.5 * grow);
    solidcraft_engine::geom::Aabb3 { min: Vec3::new(c.x - hx, c.y - hy, c.z - hz), max: Vec3::new(c.x + hx, c.y + hy, c.z + hz) }
}

impl Viewer {
    pub(crate) fn locating(&self) -> bool {
        self.positions.is_some()
    }

    pub(crate) fn fit_projection(&mut self, app: &mut SolveApp) -> Result<(), String> {
        if let Some(pos) = &mut self.positions {
            pos.original = app.fitted(pos.original);
            frame(app, &pos.paths[pos.index])
        } else {
            app.fit_view();
            Ok(())
        }
    }

    pub(crate) fn can_locate(&self, app: &SolveApp) -> bool {
        !app.is_loading_parts() && (self.panel.has_selection() || matches!(app.session.selection.as_slice(), [Sel::Occurrence { .. }]))
    }

    pub(crate) fn locate_selected(&mut self, app: &mut SolveApp) {
        let visible =
            picked(app).map(|p| p.path).filter(|path| !self.panel.has_selection() || self.panel.paths().contains(path));
        if let Some(path) = visible.or_else(|| self.panel.paths().into_iter().next()) {
            self.locate(app, path);
        }
    }

    pub(super) fn locate(&mut self, app: &mut SolveApp, path: String) {
        app.viewport.cancel_part_pick();
        let original = self.positions.as_ref().map_or_else(|| app.settled_cam(), |pos| pos.original);
        if let Err(error) = frame(app, &path) {
            app.set_status(error, true);
            return;
        }
        let mut paths: Vec<_> = if !self.panel.has_selection() {
            let mut groups = self.rows.iter().flat_map(|r| &r.candidates).filter(|g| g.occurrences.contains(&path));
            match (groups.next(), groups.next()) {
                (Some(group), None) => group.occurrences.clone(),
                _ => Vec::new(),
            }
        } else {
            let mut seen = std::collections::BTreeSet::new();
            self.panel
                .selected()
                .values()
                .flatten()
                .chain(self.panel.extra_selected().keys())
                .filter(|id| seen.insert(*id))
                .cloned()
                .collect()
        };
        let index = paths.iter().position(|id| *id == path).unwrap_or_else(|| {
            paths.push(path.clone());
            paths.len() - 1
        });
        self.panel.set_position(Some(&path));
        self.positions = Some(Positions { original, paths, index });
    }

    pub(super) fn step_position(&mut self, app: &mut SolveApp, next: bool) {
        let Some(pos) = self.positions.as_mut() else { return };
        let count = pos.paths.len();
        let index = if next { (pos.index + 1) % count } else { (pos.index + count - 1) % count };
        if let Some(path) = pos.paths.get(index) {
            match frame(app, path) {
                Ok(()) => {
                    pos.index = index;
                    self.panel.set_position(Some(path));
                }
                Err(error) => app.set_status(error, true),
            }
        }
    }

    pub(crate) fn return_to_group(&mut self, app: &mut SolveApp) {
        if let Some(pos) = self.positions.take() {
            self.panel.set_position(None);
            app.cancel_view_animation();
            app.cam = pos.original;
        }
    }

    fn position_owner(&self) -> Option<u32> {
        let pos = self.positions.as_ref()?;
        let path = &pos.paths[pos.index];
        let mut rows = self.rows.iter().filter(|row| {
            if !self.panel.has_selection() {
                row.candidates.iter().any(|g| g.occurrences.contains(path))
            } else {
                self.panel.selected().get(&row.bom_row).is_some_and(|ids| ids.contains(path))
            }
        });
        let owner = rows.next()?;
        rows.next().is_none().then_some(owner.bom_row)
    }

    pub(super) fn only_position(&mut self, app: &mut SolveApp) {
        let (Some(pos), Some(row)) = (&self.positions, self.position_owner()) else { return };
        if self.panel.run_part_menu(&self.rows, &pos.paths[pos.index], &format!("only:{row}")).0 {
            self.update_selection(app, true);
            app.fit_view();
        }
    }

    pub(super) fn position_keys(&mut self, app: &mut SolveApp, ctx: &egui::Context) {
        if self.positions.is_none() || app.is_clean() || app.dialog.is_some() || ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        let pressed = |key| ctx.input_mut(|input| input.consume_key(Modifiers::NONE, key));
        if pressed(Key::Escape) {
            self.return_to_group(app);
        } else if pressed(Key::ArrowRight) {
            self.step_position(app, true);
        } else if pressed(Key::ArrowLeft) {
            self.step_position(app, false);
        } else {
            return;
        }
        ctx.request_repaint();
    }

    pub(super) fn position_bar(&mut self, app: &mut SolveApp, ui: &mut Ui, view: Rect) {
        let Some(pos) = self.positions.as_ref() else { return };
        let (index, count) = (pos.index + 1, pos.paths.len());
        let t = Tokens::get();
        let width = 318.0;
        let top = view.top() + t.space_12 + if app.session.section.is_empty() { 0.0 } else { super::STATUS_HEIGHT };
        let rect = Rect::from_min_size(egui::pos2(view.center().x - width * 0.5, top), egui::vec2(width, 36.0));
        let mut bar = ui.new_child(UiBuilder::new().id_salt("installation-positions").max_rect(rect).layout(Layout::left_to_right(Align::Center)));
        let shown = kit::Container::completion_notice_frame(ui.ctx()).inner_margin(egui::Margin::symmetric(8, 4)).show(&mut bar, |ui| {
            ui.horizontal(|ui| {
                if kit::icon_action(ui, "上一处", "arrow_left", count > 1, false).clicked() {
                    self.step_position(app, false);
                }
                kit::text(ui, &format!("位置 {index} / {count}"), kit::Text::Inline);
                if kit::icon_action(ui, "下一处", "arrow_right", count > 1, false).clicked() {
                    self.step_position(app, true);
                }
                ui.separator();
                let unique = self.panel.paths().len() != 1 && self.position_owner().is_some();
                if ui.add_enabled_ui(unique, |ui| kit::button(ui, "仅选此处", kit::Button::Small)).inner.clicked() {
                    self.only_position(app);
                }
                if kit::button(ui, "返回组合", kit::Button::Small).clicked() {
                    self.return_to_group(app);
                }
            });
        });
        app.register_viewer_overlay(shown.response.rect);
    }
}
