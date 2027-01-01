//! Viewer-only callouts. Both the live view and PNG pass use the same projected anchors.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use egui::{Color32, Id, Pos2, Rect, Ui, pos2, vec2};
use solidcraft_engine::{Sel, geom::Aabb3, point_cloud_pick};
use solidcraft_theme::Tokens;
use solidcraft_ui_egui::{SolveApp, viewport};
use solidcraft_ui_kit as kit;
use sop_model::{ViewerLabelOffset, ViewerMaterial, ViewerNote, ViewerRowStyle};

use super::{Panel, position_roots, title};

#[path = "anchors.rs"]
mod anchors;
use anchors::Anchor;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Target {
    Occurrence(Vec<u64>),
    Body(String),
}

// X/Y/Z section controls retain a half-space. Anchor in the surviving span, not in the
// clipped-off half of a long screw. Section coordinates are world coordinates.
fn kept_bounds(mut b: Aabb3, cuts: &[solidcraft_engine::SectionPlane]) -> Option<Aabb3> {
    for plane in cuts {
        let o = plane.origin;
        let n = plane.normal;
        if n.x > 0.999999 {
            b.max.x = b.max.x.min(o.x);
        } else if n.x < -0.999999 {
            b.min.x = b.min.x.max(o.x);
        } else if n.y > 0.999999 {
            b.max.y = b.max.y.min(o.y);
        } else if n.y < -0.999999 {
            b.min.y = b.min.y.max(o.y);
        } else if n.z > 0.999999 {
            b.max.z = b.max.z.min(o.z);
        } else if n.z < -0.999999 {
            b.min.z = b.min.z.max(o.z);
        }
    }
    (!b.is_empty() && point_cloud_pick::section_keeps(cuts, b.center())).then_some(b)
}

impl Target {
    fn picked(app: &SolveApp) -> Option<Self> {
        match app.session.selection.as_slice() {
            [Sel::Occurrence { path }] => Some(Self::Occurrence(path.clone())),
            [Sel::Body { name }] => Some(Self::Body(name.clone())),
            _ => None,
        }
    }

    fn name(&self, app: &SolveApp) -> String {
        match self {
            Self::Occurrence(path) => {
                app.session.occurrence_placement(path).map_or_else(|_| path.iter().map(u64::to_string).collect::<Vec<_>>().join("/"), |p| p.name)
            }
            Self::Body(name) => name.clone(),
        }
    }
}

pub(super) struct Editor {
    target: Target,
    text: String,
    focus: bool,
}

/// What a dragged callout belongs to: a row's summary, or one part's callout.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum OffsetKey {
    Row(u32),
    Target(Target),
}

#[derive(Default)]
pub(super) struct Labels {
    all: bool,
    anchors: anchors::Cache,
    exceptions: BTreeSet<u32>,
    titles: BTreeMap<u32, String>,
    notes: BTreeMap<Target, String>,
    /// Where the user dragged each callout, in logical pixels from its packed place.
    offsets: BTreeMap<OffsetKey, [f32; 2]>,
    pub(super) editing_summary: Option<u32>,
    summary_text: String,
    summary_focus: bool,
    pub(super) editor: Option<Editor>,
    locate: bool,
}

fn default_title(row: &ViewerMaterial) -> String {
    let name = row.name.trim();
    if name.is_empty() || name == title(row) { title(row).to_string() } else { format!("{name}\n{}", title(row)) }
}

impl Labels {
    fn enabled(&self, key: u32) -> bool {
        self.all != self.exceptions.contains(&key)
    }

    fn set_enabled(&mut self, key: u32, on: bool) {
        if on == self.all {
            self.exceptions.remove(&key);
        } else {
            self.exceptions.insert(key);
        }
    }

    fn summary(&self, row: &ViewerMaterial, n: usize) -> String {
        let title = self.titles.get(&row.bom_row).map(|s| s.trim()).filter(|s| !s.is_empty()).map_or_else(|| default_title(row), str::to_owned);
        format!("{title} × {n}")
    }

    fn commit(&mut self) {
        if let Some(editor) = self.editor.take() {
            let text = editor.text.trim();
            if !text.is_empty() {
                self.notes.insert(editor.target, text.to_owned());
            }
        }
    }
}

/// The furthest a saved offset may sit from its packed place, in logical pixels.
const MAX_OFFSET: f32 = 4096.0;

fn saved_offset(offset: [f32; 2]) -> [f32; 2] {
    [offset[0].clamp(-MAX_OFFSET, MAX_OFFSET), offset[1].clamp(-MAX_OFFSET, MAX_OFFSET)]
}

impl Panel {
    /// Put every callout back where its packing put it. Wired to the viewer's own menu when the
    /// view book is attached; kept here so the offsets have one owner.
    pub fn reset_label_offsets(&mut self) {
        self.labels.offsets.clear();
    }

    pub fn has_label_offsets(&self) -> bool {
        !self.labels.offsets.is_empty()
    }

    pub fn cancel_summary_editor(&mut self) {
        self.labels.editing_summary = None;
    }

    pub(crate) fn save_label_offsets(&self, source: &crate::import::Assembly) -> Result<Vec<ViewerLabelOffset>, String> {
        self.labels
            .offsets
            .iter()
            .map(|(key, offset)| {
                Ok(match key {
                    OffsetKey::Row(row) => ViewerLabelOffset::Row { row: *row, offset: saved_offset(*offset) },
                    OffsetKey::Target(Target::Body(name)) => ViewerLabelOffset::Body { name: name.clone(), offset: saved_offset(*offset) },
                    OffsetKey::Target(Target::Occurrence(path)) => ViewerLabelOffset::Placement {
                        placement: source.placement(&path.iter().map(u64::to_string).collect::<Vec<_>>().join("/"))?,
                        offset: saved_offset(*offset),
                    },
                })
            })
            .collect()
    }

    /// `rows_map` 把保存时的行号映到重排后当前行号；当前清单已没有该行时跳过它的标注偏移。
    pub(crate) fn restore_label_offsets(
        &mut self,
        offsets: &[ViewerLabelOffset],
        source: &crate::import::Assembly,
        rows: &[ViewerMaterial],
        rows_map: &BTreeMap<u32, u32>,
    ) -> Result<(), String> {
        let mut restored = BTreeMap::new();
        for entry in offsets {
            let (key, offset) = match entry {
                ViewerLabelOffset::Row { row, offset } => {
                    let row = rows_map.get(row).copied().unwrap_or(*row);
                    if !rows.iter().any(|material| material.bom_row == row) {
                        continue;
                    }
                    (OffsetKey::Row(row), *offset)
                }
                ViewerLabelOffset::Body { name, offset } => (OffsetKey::Target(Target::Body(name.clone())), *offset),
                ViewerLabelOffset::Placement { placement, offset } => {
                    source.check_placement(placement)?;
                    (OffsetKey::Target(Target::Occurrence(crate::import::path_ids(&placement.id)?)), *offset)
                }
            };
            if !offset.iter().all(|value| value.is_finite()) || offset.iter().any(|value| value.abs() > MAX_OFFSET) {
                return Err("标注的拖动位置无效".into());
            }
            if restored.insert(key, offset).is_some() {
                return Err("同一标注的拖动位置重复".into());
            }
        }
        self.labels.offsets = restored;
        Ok(())
    }

    pub(crate) fn summary_default(&self) -> bool {
        self.labels.all
    }

    pub(crate) fn has_notes(&self) -> bool {
        !self.labels.notes.is_empty()
    }

    pub(crate) fn validate_labels(&self) -> Result<(), String> {
        self.labels.titles.values().chain(self.labels.notes.values()).try_for_each(|text| check_text(text))
    }

    pub(super) fn saved_label(&self, row: u32) -> (bool, Option<String>) {
        (self.labels.enabled(row), self.labels.titles.get(&row).cloned())
    }

    pub(super) fn restore_label(&mut self, style: &ViewerRowStyle) -> Result<(), String> {
        self.labels.set_enabled(style.row, style.label);
        if let Some(title) = &style.title {
            check_text(title)?;
            self.labels.titles.insert(style.row, title.clone());
        }
        Ok(())
    }

    pub(crate) fn save_notes(&self, source: &crate::import::Assembly) -> Result<Vec<ViewerNote>, String> {
        self.labels
            .notes
            .iter()
            .map(|(target, text)| {
                Ok(match target {
                    Target::Body(name) => ViewerNote::Body { name: name.clone(), text: text.clone() },
                    Target::Occurrence(path) => ViewerNote::Placement {
                        placement: source.placement(&path.iter().map(u64::to_string).collect::<Vec<_>>().join("/"))?,
                        text: text.clone(),
                    },
                })
            })
            .collect()
    }

    pub(crate) fn restore_notes(&mut self, notes: &[ViewerNote], source: &crate::import::Assembly, app: &SolveApp) -> Result<(), String> {
        for note in notes {
            let (target, text) = match note {
                ViewerNote::Body { name, text } => {
                    if app.session.model.state().body(name).is_none() {
                        return Err("找不到标注的实体".into());
                    }
                    (Target::Body(name.clone()), text)
                }
                ViewerNote::Placement { placement, text } => {
                    source.check_placement(placement)?;
                    (Target::Occurrence(crate::import::path_ids(&placement.id)?), text)
                }
            };
            check_text(text)?;
            if self.labels.notes.insert(target, text.clone()).is_some() {
                return Err("同一位置的标注重复".into());
            }
        }
        Ok(())
    }

    pub fn locate_in_assembly(&mut self, on: bool) {
        self.labels.locate = on;
    }

    pub fn summaries_enabled(&self) -> bool {
        !self.selection.is_empty() && self.selection.keys().all(|&key| self.labels.enabled(key))
    }

    pub fn toggle_summaries(&mut self) {
        self.labels.all = !self.summaries_enabled();
        self.labels.exceptions.clear();
    }

    pub(super) fn material_editor(&mut self, ui: &mut Ui, row: &ViewerMaterial) {
        let key = row.bom_row;
        let mut enabled = self.labels.enabled(key);
        let count = self.selection.get(&key).map_or(0, |v| position_roots(v.iter().map(String::as_str)).len());
        ui.horizontal(|ui| {
            if kit::checkbox(ui, &format!("物料标注 × {count}"), &mut enabled).changed() {
                self.labels.set_enabled(key, enabled);
            }
            if kit::button(ui, "恢复名称", kit::Button::Enabled(self.labels.titles.contains_key(&key))).clicked() {
                self.labels.titles.remove(&key);
            }
        });
        if enabled {
            let mut value = self.labels.titles.get(&key).cloned().unwrap_or_else(|| default_title(row));
            let t = Tokens::get();
            if kit::note_field(
                ui,
                ui.make_persistent_id("summary-text"),
                &mut value,
                "物料名称与图号",
                None,
                ui.available_width(),
                4.0 * t.control_height,
            )
            .0
            .changed()
            {
                match check_text(&value) {
                    Ok(()) => {
                        self.labels.titles.insert(key, value);
                    }
                    Err(error) => {
                        kit::settings_state_badge(ui, &error, kit::SettingsBadgeTone::Warning);
                    }
                }
            }
        }
    }

    pub fn edit_note(&mut self, app: &SolveApp) {
        if let Some(target) = Target::picked(app) {
            let text = self.labels.notes.get(&target).cloned().unwrap_or_default();
            self.palette.editor = None;
            self.labels.editor = Some(Editor { target, text, focus: true });
        }
    }

    pub fn note_exists(&self, app: &SolveApp) -> bool {
        Target::picked(app).is_some_and(|key| self.labels.notes.contains_key(&key))
    }

    pub fn note_window(&mut self, app: &SolveApp, ctx: &egui::Context) {
        let Some(editor) = &mut self.labels.editor else { return };
        let existing = self.labels.notes.contains_key(&editor.target);
        let mut enter = false;
        let (closed, action) = kit::Window::new(Id::unique("bom-note"), "pin", "单件标注")
            .fields()
            .actions("确定", "取消", existing.then_some("删除标注"))
            .show(ctx, !editor.text.trim().is_empty() && check_text(&editor.text).is_ok(), |ui| {
                kit::text(ui, &editor.target.name(app), kit::Text::Inline);
                let t = Tokens::get();
                let (field, submitted) = kit::note_field(
                    ui,
                    ui.make_persistent_id("piece-text"),
                    &mut editor.text,
                    "安装说明",
                    None,
                    ui.available_width(),
                    5.0 * t.control_height,
                );
                if std::mem::take(&mut editor.focus) {
                    field.request_focus();
                }
                if let Err(error) = check_text(&editor.text) {
                    kit::settings_state_badge(ui, &error, kit::SettingsBadgeTone::Warning);
                } else {
                    enter = submitted && !editor.text.trim().is_empty();
                }
            });
        if action == kit::Action::Apply {
            self.labels.notes.remove(&editor.target);
            self.labels.editor = None;
        } else if (action == kit::Action::Ok || enter) && check_text(&editor.text).is_ok() {
            self.labels.commit();
        } else if closed || action == kit::Action::Cancel {
            self.labels.editor = None;
        }
    }

    pub fn label_progress(&self) -> Result<bool, &str> {
        let anchors = &self.labels.anchors;
        if let Some(error) = anchors.error.as_deref() {
            return Err(error);
        }
        Ok(!anchors.waiting)
    }

    /// The callouts, with the offsets the user dragged them by; a drag or a double click
    /// changes them here. Editors open from a double click, never from a drag.
    pub fn draw_labels(&mut self, app: &mut SolveApp, ui: &Ui, view: Rect, notice_bottom: f32, rows: &[ViewerMaterial], inset: Option<Rect>) {
        let mut groups = Vec::new();
        let mut tags = Vec::new();
        let t = Tokens::get();
        if self.counting() || (!self.labels.locate && self.labels.notes.is_empty() && !self.selection.keys().any(|&k| self.labels.enabled(k))) {
            self.labels.anchors.clear();
            return;
        }
        if self.labels.locate {
            let roots = position_roots(self.selected_paths.iter().map(String::as_str));
            if roots.len() <= 12 {
                for path in roots {
                    if let Ok(path) = crate::import::path_ids(path) {
                        groups.push(vec![Target::Occurrence(path)]);
                        tags.push(None);
                    }
                }
            }
        }
        for (target, text) in &self.labels.notes {
            groups.push(vec![target.clone()]);
            tags.push(Some((OffsetKey::Target(target.clone()), text.clone(), t.accent)));
        }
        for row in self.selected_rows(rows) {
            let key = row.bom_row;
            if !self.labels.enabled(key) {
                continue;
            }
            let Some(paths) = self.selection.get(&key) else { continue };
            let roots = position_roots(paths.iter().map(String::as_str));
            let mut group: Vec<_> = roots.iter().filter_map(|p| crate::import::path_ids(p).ok().map(Target::Occurrence)).collect();
            // Keep the summary off an instance that already carries a separate instruction when possible.
            group.sort_by_key(|t| self.labels.notes.contains_key(t));
            groups.push(group);
            tags.push(Some((OffsetKey::Row(key), self.labels.summary(row, roots.len()), self.palette.swatch(key).unwrap_or(t.accent))));
        }
        let cache = &mut self.labels.anchors;
        if groups.is_empty() {
            cache.clear();
            return;
        }
        let Some(rect) = app.viewport.rect.filter(|r| r.is_finite() && r.is_positive()) else { return };
        let projection = viewport::projection(app, rect);
        let obstacle = inset.map(|rect| locator_corner(rect, view).0);
        let result = cache.anchors(app, ui.ctx(), projection, view, groups, obstacle);
        if let Err(message) = &result {
            if cache.error.as_ref() != Some(message) {
                app.set_status(format!("标注定位失败：{message}"), true);
            }
            cache.error = Some(message.clone());
            return;
        }
        cache.error = None;
        let Ok(Some(anchors)) = result else { return };
        let painter = ui.painter().with_clip_rect(view);
        let mut marks = Vec::new();
        let mut centers = Vec::<Pos2>::new();
        let mut overflow = Missing::default();
        for (tag, hit) in tags.into_iter().zip(anchors) {
            let world = match hit {
                Anchor::Visible(p) | Anchor::Covered(p) => p,
                Anchor::Hidden => continue,
                Anchor::Offscreen => {
                    overflow.outside += usize::from(tag.is_some());
                    continue;
                }
                // An overview ring may denote an area. A leader must end on a verified surface.
                Anchor::Unresolved(Some(center)) if tag.is_none() => center,
                Anchor::Unresolved(_) => {
                    overflow.unresolved += usize::from(tag.is_some());
                    continue;
                }
            };
            let Some(p) = projection.to_screen(world).filter(|p| view.contains(*p) && !obstacle.is_some_and(|r| r.contains(*p))) else {
                overflow.outside += usize::from(tag.is_some());
                continue;
            };
            let covered = matches!(hit, Anchor::Covered(_));
            if let Some((key, mut text, accent)) = tag {
                if covered {
                    text.push_str("（被遮挡）");
                }
                marks.push((key, p, text, accent, covered));
            } else if !centers.iter().any(|c| c.distance(p) < t.space_16) {
                centers.push(p);
                painter.circle_stroke(p, t.space_12, (3.8, Color32::WHITE));
                painter.circle_stroke(p, t.space_12, (2.0, Color32::from_rgb(213, 60, 20)));
            }
        }
        let cards = if !marks.is_empty() || overflow.any() {
            paint(ui, view, notice_bottom, app.is_clean(), inset, marks, overflow, &self.labels.offsets)
        } else {
            Vec::new()
        };
        if app.is_clean() {
            return;
        }
        let area = view.shrink(t.space_16);
        let mut dragged = false;
        let mut open_row = None;
        let mut open_target = None;
        for (key, auto, card) in cards {
            app.register_viewer_overlay(card);
            let response = ui.interact(card, Id::unique(("bom-callout", &key)), egui::Sense::click_and_drag());
            if response.hovered() {
                app.register_viewer_overlay(card);
            }
            if response.dragged() {
                let delta = ui.ctx().input(|input| input.pointer.delta());
                if delta != vec2(0.0, 0.0) {
                    let moved = keep_inside(card.translate(delta), area);
                    self.labels.offsets.insert(key.clone(), [moved.min.x - auto.min.x, moved.min.y - auto.min.y]);
                    dragged = true;
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                }
            }
            if response.double_clicked() {
                match &key {
                    OffsetKey::Row(row) => open_row = Some(*row),
                    OffsetKey::Target(target) => open_target = Some(target.clone()),
                }
            }
        }
        if dragged {
            ui.ctx().request_repaint();
        }
        if let Some(target) = open_target {
            let text = self.labels.notes.get(&target).cloned().unwrap_or_default();
            self.palette.editor = None;
            self.labels.editor = Some(Editor { target, text, focus: true });
        }
        if let Some(row) = open_row {
            self.labels.editing_summary = Some(row);
            self.labels.summary_text = self.labels.titles.get(&row).cloned().unwrap_or_default();
            self.labels.summary_focus = true;
        }
        self.summary_editor(app, ui, rows);
    }

    /// The editor a double click on a summary callout opens: that row's label text.
    fn summary_editor(&mut self, app: &mut SolveApp, ui: &Ui, rows: &[ViewerMaterial]) {
        let Some(row) = self.labels.editing_summary else { return };
        let Some(material) = rows.iter().find(|r| r.bom_row == row) else {
            self.labels.editing_summary = None;
            return;
        };
        let t = Tokens::get();
        let at = ui.ctx().content_rect().center();
        let mut close = false;
        let frame = kit::Container::popup_frame(ui.style());
        let shown = kit::Container::new(ui.ctx(), kit::Surface::Popup)
            .area(Id::unique("bom-summary-editor"))
            .fixed_pos(at)
            .order(egui::Order::Foreground)
            .show(ui.ctx(), |ui| {
                frame.show(ui, |ui| {
                    ui.set_width(18.0 * t.space_24);
                    kit::text(ui, &default_title(material), kit::Text::Inline);
                    let (field, submitted) = kit::note_field(
                        ui,
                        ui.make_persistent_id("summary-editor"),
                        &mut self.labels.summary_text,
                        "物料名称与图号",
                        None,
                        ui.available_width(),
                        4.0 * t.control_height,
                    );
                    if std::mem::take(&mut self.labels.summary_focus) {
                        field.request_focus();
                    }
                    let valid = check_text(&self.labels.summary_text).is_ok();
                    ui.horizontal(|ui| {
                        if kit::button(ui, "确定", kit::Button::Enabled(valid)).clicked() || (submitted && valid) {
                            let text = self.labels.summary_text.trim().to_owned();
                            if text.is_empty() {
                                self.labels.titles.remove(&row);
                            } else {
                                self.labels.titles.insert(row, text);
                            }
                            close = true;
                        }
                        if kit::button(ui, "取消", kit::Button::Enabled(true)).clicked() {
                            close = true;
                        }
                    });
                });
            });
        app.register_viewer_overlay(shown.response.rect);
        if close || ui.ctx().input(|input| input.key_pressed(egui::Key::Escape)) {
            self.labels.editing_summary = None;
        }
    }
}

#[derive(Default)]
struct Missing {
    outside: usize,
    unresolved: usize,
}

impl Missing {
    fn any(&self) -> bool {
        self.outside > 0 || self.unresolved > 0
    }

    fn message(&self) -> String {
        match (self.outside, self.unresolved) {
            (0, n) => format!("{n} 条标注暂未定位"),
            (n, 0) => format!("另有 {n} 条标注未展开"),
            (n, m) => format!("另有 {n} 条标注未展开，{m} 条暂未定位"),
        }
    }
}

// Extend the locator to the viewport corner. Leaders can then skirt its one interior corner.
fn locator_corner(card: Rect, view: Rect) -> (Rect, Pos2) {
    let card = card.expand(9.);
    let right = card.center().x > view.center().x;
    let bottom = card.center().y > view.center().y;
    let edge = pos2(if right { view.right() } else { view.left() }, if bottom { view.bottom() } else { view.top() });
    let bend = pos2(if right { card.left() } else { card.right() }, if bottom { card.top() } else { card.bottom() });
    (Rect::from_two_pos(edge, bend), bend)
}

struct Callout {
    key: OffsetKey,
    covered: bool,
    anchor: Pos2,
    text: Arc<egui::Galley>,
    accent: Color32,
    /// Where the packing put it, before the user's offset.
    auto: Rect,
    card: Rect,
}

/// A dragged card stays wholly inside `area`, so its leader always ends on real text.
fn keep_inside(mut card: Rect, area: Rect) -> Rect {
    if card.left() < area.left() {
        card = card.translate(vec2(area.left() - card.left(), 0.0));
    }
    if card.right() > area.right() {
        card = card.translate(vec2(area.right() - card.right(), 0.0));
    }
    if card.top() < area.top() {
        card = card.translate(vec2(0.0, area.top() - card.top()));
    }
    if card.bottom() > area.bottom() {
        card = card.translate(vec2(0.0, area.bottom() - card.bottom()));
    }
    card
}

fn check_text(text: &str) -> Result<(), String> {
    if text.chars().count() > 1024 || text.contains('\0') {
        return Err("单条标注最多 1024 字，不能包含空字符".into());
    }
    Ok(())
}

// Keep the order of attachment points down either side. Pack upwards from the bottom first,
// then downwards from the top so two adjacent positions do not produce overlapping text.
fn pack(anchors: &[(f32, f32)], top: f32, bottom: f32, gap: f32) -> Vec<f32> {
    let mut y = bottom;
    let mut out = Vec::with_capacity(anchors.len());
    for &(center, height) in anchors.iter().rev() {
        let start = (center - height * 0.5).min(y - height);
        out.push(start);
        y = start - gap;
    }
    out.reverse();
    y = top;
    for (start, &(_, height)) in out.iter_mut().zip(anchors) {
        *start = start.max(y);
        y = *start + height + gap;
    }
    out
}

fn paint(
    ui: &Ui,
    view: Rect,
    notice_bottom: f32,
    clean: bool,
    inset: Option<Rect>,
    mut marks: Vec<(OffsetKey, Pos2, String, Color32, bool)>,
    mut overflow: Missing,
    offsets: &BTreeMap<OffsetKey, [f32; 2]>,
) -> Vec<(OffsetKey, Rect, Rect)> {
    let t = Tokens::get();
    let painter = ui.painter().with_clip_rect(view);
    let mut area = view.shrink(t.space_16);
    area.min.y = area.top().max(notice_bottom + t.space_6);
    if !clean {
        area.max.y -= 2.0 * t.control_height;
    }
    if !area.is_positive() {
        overflow.outside += marks.len();
        painter.text(view.center_bottom(), egui::Align2::CENTER_BOTTOM, overflow.message(), egui::FontId::proportional(t.font_body), t.text);
        return Vec::new();
    }
    let padding = vec2(t.space_10, t.space_6);
    let width = (area.width() * 0.32).min(280.0).max(t.control_height);
    let mut top = [area.top(), if clean { area.top() } else { area.top().max(crate::viewer::below_compass(view)) }];
    let mut bottom = [area.bottom(); 2];
    if let Some(card) = inset {
        let side = usize::from(card.center().x > view.center().x);
        if card.center().y > area.center().y {
            bottom[side] = bottom[side].min(card.top() - t.space_10);
        } else {
            top[side] = top[side].max(card.bottom() + t.space_10);
        }
    }
    let mut remaining = [bottom[0] - top[0], bottom[1] - top[1]];
    let mut sides: [Vec<Callout>; 2] = Default::default();
    let split = if marks.len() > 1 {
        let min = marks.iter().map(|m| m.1.x).fold(f32::INFINITY, f32::min);
        let max = marks.iter().map(|m| m.1.x).fold(f32::NEG_INFINITY, f32::max);
        ((min + max) * 0.5).clamp(area.left() + area.width() * 0.34, area.left() + area.width() * 0.66)
    } else {
        area.center().x
    };
    marks.sort_by(|a, b| a.1.y.total_cmp(&b.1.y));
    for (key, anchor, value, accent, covered) in marks {
        let text = painter.layout(value, kit::type_face::semibold(t.font_body), t.text, width);
        let size = text.size() + padding * 2.0;
        let preferred = usize::from(anchor.x > split);
        let alternate = 1 - preferred;
        let side = if remaining[preferred] < size.y
            || (remaining[preferred] + area.height() * 0.4 < remaining[alternate] && (area.center().x - anchor.x).abs() < area.width() * 0.18)
        {
            alternate
        } else {
            preferred
        };
        if remaining[side] < size.y || size.x > area.width() * 0.5 {
            overflow.outside += 1;
            continue;
        }
        let x = if side == 0 { area.left() } else { area.right() - size.x };
        let auto = Rect::from_min_size(pos2(x, 0.0), size);
        sides[side].push(Callout { key, anchor, text, accent, covered, auto, card: auto });
        remaining[side] -= size.y + t.space_6;
    }
    let mut cards = Vec::new();
    for (side, items) in sides.iter_mut().enumerate() {
        let anchors: Vec<_> = items.iter().map(|c| (c.anchor.y, c.card.height())).collect();
        for (c, y) in items.iter_mut().zip(pack(&anchors, top[side], bottom[side], t.space_6)) {
            c.card = c.card.translate(vec2(0.0, y));
            c.auto = c.card;
            let offset = offsets.get(&c.key).copied().unwrap_or([0.0, 0.0]);
            c.card = keep_inside(c.card.translate(vec2(offset[0], offset[1])), area);
            cards.push((c.key.clone(), c.auto, c.card));
            let edge = if side == 0 { c.card.right_center() } else { c.card.left_center() };
            let bend = edge + vec2(if side == 0 { t.space_16 } else { -t.space_16 }, 0.0);
            let detour = inset.map(|card| locator_corner(card, view)).filter(|(r, _)| r.intersects(Rect::from_two_pos(c.anchor, bend)));
            for (width, ink) in [(3.5, t.dialog_body), (1.45, t.text)] {
                if let Some((_, corner)) = detour {
                    painter.line_segment([c.anchor, corner], (width, ink));
                    painter.line_segment([corner, bend], (width, ink));
                } else {
                    painter.line_segment([c.anchor, bend], (width, ink));
                }
                painter.line_segment([bend, edge], (width, ink));
            }
            if c.covered {
                painter.circle(c.anchor, 5.0, t.dialog_body, (1.5, t.text));
            } else {
                painter.circle(c.anchor, 4.0, c.accent, (1.5, t.text));
            }
        }
    }
    for c in sides.into_iter().flatten() {
        painter.rect(c.card, t.radius_sm, t.dialog_body, (1.0, t.border), egui::StrokeKind::Inside);
        painter.line_segment([c.card.left_top() + vec2(2.0, 3.0), c.card.left_bottom() + vec2(2.0, -3.0)], (3.0, c.accent));
        painter.galley(c.card.min + padding, c.text, t.text);
    }
    if overflow.any() {
        painter.text(area.center_bottom(), egui::Align2::CENTER_BOTTOM, overflow.message(), egui::FontId::proportional(t.font_body), t.text);
    }
    cards
}

#[cfg(test)]
mod tests {
    use super::super::tests::material;
    use super::*;

    #[test]
    fn edited_text_tracks_the_current_count_and_single_notes_are_separate() {
        let row = material(1, "P-1", "螺钉", &["2/3", "2/4"]);
        let mut labels = Labels::default();
        assert_eq!(labels.summary(&row, 2), "螺钉\nP-1 × 2");
        labels.titles.insert(1, "底板螺钉".into());
        assert_eq!(labels.summary(&row, 1), "底板螺钉 × 1");
        labels.editor = Some(Editor { target: Target::Occurrence(vec![2, 3]), text: "先预紧".into(), focus: false });
        labels.commit();
        assert_eq!(labels.notes.len(), 1);
        assert!(!labels.notes.contains_key(&Target::Occurrence(vec![2, 4])));
        labels.set_enabled(1, true);
        assert!(labels.enabled(1));
        labels.set_enabled(1, false);
        assert!(!labels.enabled(1));
    }

    #[test]
    fn clipping_preserves_a_short_visible_end_even_after_the_center_is_cut() {
        use solidcraft_engine::{SectionPlane, kernel::api::Vec3};
        let b = Aabb3 { min: Vec3::new(0., 0., 5.), max: Vec3::new(10., 10., 27.) };
        let mut plane = SectionPlane { id: 1, origin: Vec3::new(0., 0., 13.5), normal: Vec3::new(0., 0., 1.) };
        assert_eq!(kept_bounds(b, &[plane]).map(|b| b.center().z), Some(9.25));
        plane.normal.z = -1.;
        assert_eq!(kept_bounds(b, &[plane]).map(|b| b.center().z), Some(20.25));
        plane.origin.z = 30.;
        assert_eq!(kept_bounds(b, &[plane]), None);
    }

    #[test]
    fn leader_cards_pack_near_both_edges_without_overlaps() {
        let sizes = [(1.0, 20.0), (3.0, 35.0), (182.0, 30.0), (182.0, 20.0)];
        let positions = pack(&sizes, 15.0, 175.0, 5.0);
        let mut y = 15.0;
        for (start, (_, height)) in positions.into_iter().zip(sizes) {
            assert!(start >= y);
            y = start + height + 5.0;
        }
        assert!(y - 5.0 <= 175.0);
    }
}
