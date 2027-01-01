//! The selected BOM row and its exact installation positions share the same selection as the tree.
use super::{
    Filter, Panel, PanelTab, Picked, SearchFields, count, normalize, occurrences, placement, position_roots, quantity, rows_of, search_fields,
    selectable, short_difference, state_label, title, within,
};
use egui::{Align, Layout, ScrollArea, Ui};
use solidcraft_theme::Tokens;
use solidcraft_ui_egui::tr;
use solidcraft_ui_kit::{self as kit, BackingTooltipExt as _};
use sop_model::{BomMatchState, ViewerMaterial};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Locations {
    key: u32,
    scoped: bool,
    paths: Vec<String>,
    groups: Vec<count::Group>,
}

pub(super) fn place_match(term: &str, id: &str, names: &[String]) -> bool {
    if term.starts_with('@') || term.contains('/') && term.bytes().all(|b| b.is_ascii_digit() || b == b'/') {
        let scope = term.strip_prefix('@').unwrap_or(term);
        !scope.is_empty() && within(id, scope)
    } else {
        names.iter().any(|name| name.contains(term))
    }
}

fn changed_paths(row: &ViewerMaterial, current: &[String], subset: &[String], only: bool) -> Vec<String> {
    let checked: BTreeSet<_> = current.iter().map(String::as_str).collect();
    let desired: BTreeSet<_> = subset.iter().map(String::as_str).collect();
    let remove = !only && desired.is_subset(&checked);
    occurrences(row)
        .into_iter()
        .filter(|id| {
            let member = desired.contains(id) || id.match_indices('/').any(|(i, _)| desired.contains(&id[..i]));
            if remove {
                checked.contains(id) && !member && !desired.iter().any(|child| within(child, id))
            } else {
                member || !only && checked.contains(id)
            }
        })
        .map(str::to_owned)
        .collect()
}

impl Panel {
    pub(super) fn index_row(&self, row: &ViewerMaterial) -> SearchFields {
        let mut index = search_fields(row);
        index.positions = occurrences(row)
            .into_iter()
            .map(|path| {
                let chain = path.split('/').filter_map(|id| self.names.get(&id.parse::<u64>().ok()?)).map(|name| normalize(name)).collect();
                (path.to_owned(), chain)
            })
            .collect();
        index
    }

    pub(super) fn follow_pick(&mut self, rows: &[ViewerMaterial], picked: Option<&Picked>) -> bool {
        let path = picked.map(|p| p.path.as_str());
        if self.picked.as_deref() == path {
            return false;
        }
        self.picked = path.map(str::to_owned);
        if path.is_some() {
            self.set_position(path)
        }
        self.lit = path.map(|p| rows_of(rows, p)).unwrap_or_default();
        if let [key] = self.lit.as_slice() {
            self.active = Some(*key)
        }
        if !self.lit.is_empty()
            && !self.listed(rows).any(|row| {
                self.lit.contains(&row.bom_row)
                    && self.results.positions.get(&row.bom_row).is_none_or(|ids| ids.iter().any(|id| path.is_some_and(|p| within(p, id))))
            })
        {
            self.clear_query(rows);
            self.filter = Filter::All;
        }
        true
    }

    pub(super) fn shown_count(&self, row: &ViewerMaterial, total: usize) -> (usize, usize) {
        let checked = self.selection.get(&row.bom_row).map(Vec::as_slice).unwrap_or_default();
        match self.results.positions.get(&row.bom_row) {
            Some(paths) => (paths.iter().filter(|id| checked.contains(id)).count(), paths.len()),
            None => (checked.len(), total),
        }
    }

    pub(super) fn toggle_shown(&mut self, row: &ViewerMaterial) -> bool {
        if let Some(ids) = self.results.positions.get(&row.bom_row).cloned() { self.choose_positions(row, &ids, false) } else { self.toggle_row(row) }
    }

    /// A group or place selection changes just this row. A separate command isolates a single part.
    pub(super) fn choose_positions(&mut self, row: &ViewerMaterial, ids: &[String], only: bool) -> bool {
        if !selectable(row) || ids.is_empty() {
            return false;
        }
        let current = self.selection.get(&row.bom_row).map(Vec::as_slice).unwrap_or_default();
        let next = changed_paths(row, current, ids, only);
        if next == current {
            return false;
        }
        if next.is_empty() {
            return self.remove_row(row.bom_row);
        }
        self.push_history();
        self.selection.insert(row.bom_row, next);
        self.selected_changed(row.bom_row);
        true
    }

    /// Only copies of the same assembly definition with the same relative slots are interchangeable.
    pub(super) fn moved_group(&self, rows: &[ViewerMaterial], target: &str) -> Option<BTreeMap<u32, Vec<String>>> {
        if self.selection.len() < 2 || !self.extra_selection.is_empty() {
            return None;
        }
        let source = count::parent_of(self.selection.values().next()?.first()?);
        if source == target || source.is_empty() || target.is_empty() {
            return None;
        }
        let component = |id: &str| self.components.get(&id.rsplit('/').next()?.parse::<u64>().ok()?);
        if component(source)? != component(target)? {
            return None;
        }
        let mut next = BTreeMap::new();
        for (&key, selected) in &self.selection {
            let row = rows.iter().find(|r| r.bom_row == key)?;
            let mut mapped = BTreeSet::new();
            for id in selected {
                if count::parent_of(id) != source {
                    return None;
                }
                let new_id = format!("{target}/{}", id.rsplit('/').next()?);
                mapped.insert(new_id);
            }
            let ids: Vec<_> = occurrences(row).into_iter().filter(|id| mapped.contains(*id)).map(str::to_owned).collect();
            if ids.len() != selected.len() {
                return None;
            }
            next.insert(key, ids);
        }
        Some(next)
    }

    pub(super) fn switch_group(&mut self, key: u32, next: BTreeMap<u32, Vec<String>>) {
        self.push_history();
        self.selection = next;
        self.locate_cursor.clear();
        self.selected_changed(key);
        self.request = Some(super::ViewRequest::SwitchGroup);
    }

    pub(crate) fn inspect_row(&mut self, ui: &mut Ui, rows: &[ViewerMaterial]) -> bool {
        let card = self.card.filter(|_| self.tab == PanelTab::List);
        let filtering = self.tab == PanelTab::List && card.is_none() && (!self.query.trim().is_empty() || self.filter != Filter::All);
        let item = if filtering {
            let visible = self.results.listed(self.filter);
            match visible {
                [i] => rows.get(*i),
                _ => visible.iter().map(|&i| &rows[i]).find(|r| Some(r.bom_row) == self.active),
            }
        } else {
            card.or(self.active)
                .and_then(|key| rows.iter().find(|r| r.bom_row == key))
                .or_else(|| rows.iter().find(|r| self.selection.contains_key(&r.bom_row)))
                .or_else(|| rows.first())
        };
        let Some(row) = item else {
            kit::text(ui, tr!("viewer.place.no_row"), kit::Text::Inline);
            return false;
        };
        let key = row.bom_row;
        self.active = Some(key);
        let t = Tokens::get();
        let mut changed = false;
        let needs_review = row.state == BomMatchState::NeedsReview;
        let tone = match row.state {
            BomMatchState::NeedsReview | BomMatchState::NotFound => kit::SettingsBadgeTone::Warning,
            _ => kit::SettingsBadgeTone::Success,
        };
        let label = if row.name.trim().is_empty() { title(row) } else { &row.name };
        let description = match row.specification.as_deref() {
            Some(s) if !s.is_empty() => format!("{} · {s}", title(row)),
            _ => title(row).to_owned(),
        };
        let head = kit::Row {
            label,
            subtitle: &description,
            count: state_label(row.state),
            name: true,
            swatch: self.palette.swatch(key),
            ..Default::default()
        };
        kit::tree_row(ui, ui.make_persistent_id("install-part"), &head);
        ui.add_space(t.space_4);
        let (_, total) = self.total(row);
        let chosen = self.selection.get(&key).map_or(0, |s| position_roots(s.iter().map(String::as_str)).len());
        let mut figures = Vec::new();
        if self.bom {
            figures.push((tr!("viewer.place.bom"), quantity(row.qty_product.as_ref())))
        }
        figures.push((tr!("viewer.place.model"), total.to_string()));
        figures.push((tr!("viewer.place.selected"), chosen.to_string()));
        ui.columns(figures.len(), |columns| {
            for (col, (name, value)) in columns.iter_mut().zip(figures) {
                col.vertical_centered(|ui| {
                    kit::text(ui, name, kit::Text::Inline);
                    kit::settings_state_badge(
                        ui,
                        &value,
                        if name == tr!("viewer.place.selected") { kit::SettingsBadgeTone::Success } else { kit::SettingsBadgeTone::Neutral },
                    );
                });
            }
        });
        if needs_review {
            kit::settings_state_badge(ui, &short_difference(row), tone);
        }
        if !selectable(row) {
            if self.bom && kit::button(ui, "3D 指定零件", kit::Button::Small).clicked() {
                self.request = Some(super::ViewRequest::Claim(key))
            }
            return false;
        }
        let scope = self.results.positions.get(&key).filter(|_| filtering);
        let scoped = scope.is_some();
        let list = self.positions.take().filter(|p| p.key == key && p.scoped == scoped).unwrap_or_else(|| {
            let paths: Vec<_> = scope.cloned().unwrap_or_else(|| occurrences(row).into_iter().map(str::to_owned).collect());
            let groups = count::groups(&paths, &self.names);
            Locations { key, scoped, paths, groups }
        });
        ui.add_space(t.space_6);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = t.space_4;
            let full = self.selection.get(&key).is_some_and(|v| v.len() == list.paths.len());
            let text = if scoped {
                tr!("viewer.place.filtered")
            } else if full {
                tr!("viewer.place.uncheck")
            } else {
                tr!("viewer.place.all")
            };
            if kit::button(ui, text, kit::Button::Small).clicked() {
                changed |= if scoped { self.choose_positions(row, &list.paths, false) } else { self.toggle_row(row) }
            }
            if kit::compact_icon_label_button(ui, tr!("viewer.place.pick"), "focus", true).clicked() {
                changed |= self.start_count(row, None)
            }
            if kit::compact_icon_label_button(ui, tr!("viewer.place.tone"), "palette", chosen > 0).clicked() {
                self.palette.editor = Some(key)
            }
        });
        ui.separator();
        let mut lines = Vec::new();
        let mut seen = BTreeSet::new();
        let mut repeated = BTreeSet::new();
        for (i, g) in list.groups.iter().enumerate() {
            if !seen.insert(&g.name) {
                repeated.insert(&g.name);
            }
            if scoped || list.groups.len() > 1 {
                lines.push((i, None));
                if self.group_folds.contains(&(key, g.parent.clone())) {
                    continue;
                }
            }
            lines.extend(g.slots.iter().map(|&slot| (i, Some(slot))));
        }
        let height = t.control_height.max(kit::TREE_ROW_HEIGHT);
        let mut area = ScrollArea::vertical().id_salt(("install-positions", key)).min_scrolled_height(0.).auto_shrink([false, false]);
        let here = self.position.as_deref().and_then(|id| placement(row, id));
        if self.scroll_position
            && let Some(current) = here
            && let Some(line) = lines.iter().position(|(_, slot)| slot.is_some_and(|i| list.paths[i] == current))
        {
            let y = (line as f32) * (height + ui.spacing().item_spacing.y) - ui.available_height() / 2.;
            area = area.vertical_scroll_offset(y.max(0.));
            self.scroll_position = false
        }
        let checked: BTreeSet<String> = self.selection.get(&key).into_iter().flatten().cloned().collect();
        area.show_rows(ui, height, lines.len(), |ui, visible| {
            for i in visible {
                let (group, slot) = lines[i];
                ui.push_id((key, group, slot), |ui| {
                    ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), height), Layout::left_to_right(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = t.space_4;
                        if let Some(slot) = slot {
                            let path = &list.paths[slot];
                            if scoped || list.groups.len() > 1 {
                                ui.add_space(t.space_12)
                            }
                            let mut selected = checked.contains(path);
                            let check = kit::checkbox_indeterminate(ui, "", &mut selected, false);
                            solidcraft_ui_egui::scenario::publish_target(&format!("install-spot:{path}"), check.rect);
                            if check.changed() {
                                changed |= self.toggle_instance(row, path)
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if kit::icon_action(ui, tr!("viewer.place.locate"), "focus", self.can_focus(path), false).clicked() {
                                    self.locate(path)
                                }
                                if kit::button(ui, tr!("viewer.place.only"), kit::Button::Small).clicked() {
                                    changed |= self.keep_at(row, path)
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    let hint =
                                        self.name_of(path.rsplit('/').next().and_then(|v| v.parse().ok()).unwrap_or_default()).unwrap_or_default();
                                    let entry = kit::Row {
                                        label: path,
                                        selected,
                                        mark: if Some(path.as_str()) == here { kit::Mark::Here } else { kit::Mark::None },
                                        compact: true,
                                        ..Default::default()
                                    };
                                    let shown = kit::tree_row(ui, ui.make_persistent_id("position"), &entry);
                                    if let Some(rect) = shown.rect {
                                        ui.interact(rect, ui.make_persistent_id("position-tip"), egui::Sense::hover()).backing_on_hover_text(hint);
                                    }
                                    if shown.clicked {
                                        changed |= self.toggle_instance(row, path)
                                    }
                                });
                            });
                        } else {
                            let g = &list.groups[group];
                            let ids: Vec<_> = g.slots.iter().map(|&i| list.paths[i].clone()).collect();
                            let n = ids.iter().filter(|id| checked.contains(*id)).count();
                            let mut full = n == ids.len();
                            let mixed = n != 0 && !full;
                            let check = kit::checkbox_indeterminate(ui, "", &mut full, mixed);
                            solidcraft_ui_egui::scenario::publish_target(&format!("install-group:{}", g.parent), check.rect);
                            if check.changed() {
                                changed |= self.choose_positions(row, &ids, false)
                            }
                            let next = self
                                .moved_group(rows, &g.parent)
                                .filter(|next| !scoped || next.get(&key).is_some_and(|paths| paths.iter().all(|p| ids.contains(p))));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if kit::button(ui, tr!("viewer.place.group"), kit::Button::Small).clicked() {
                                    changed |= self.choose_positions(row, &ids, true)
                                }
                                if let Some(next) = next
                                    && kit::button(ui, tr!("viewer.place.swap"), kit::Button::Small)
                                        .backing_on_hover_text(tr!("viewer.place.swap_hint"))
                                        .clicked()
                                {
                                    self.switch_group(key, next);
                                    changed = true;
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    let group = (key, g.parent.clone());
                                    let label = if repeated.contains(&g.name) { format!("{} · {}", g.name, g.parent) } else { g.name.clone() };
                                    let keep_name_end = label.rfind([':', '：', '/', '·']).map(|i| (label.as_str(), &label[i..]));
                                    let entry = kit::Row {
                                        label: &label,
                                        name: true,
                                        keep_name_end,
                                        fold: Some(!self.group_folds.contains(&group)),
                                        compact: true,
                                        count: &format!("{n}/{}", ids.len()),
                                        ..Default::default()
                                    };
                                    let result = kit::tree_row(ui, ui.make_persistent_id("parent"), &entry);
                                    if let Some(rect) = result.rect {
                                        ui.interact(rect, ui.make_persistent_id("group-id"), egui::Sense::hover()).backing_on_hover_text(&g.parent);
                                    }
                                    if (result.fold || result.clicked) && !self.group_folds.remove(&group) {
                                        self.group_folds.insert(group);
                                    }
                                });
                            });
                        }
                    });
                });
            }
        });
        self.positions = Some(list);
        changed
    }

    pub(crate) fn step_height(&self, h: f32) -> f32 {
        if !self.has_selection() {
            return 0.;
        }
        let header = Tokens::get().control_height + Tokens::get().space_16;
        let rows = if self.selected_collapsed { 0 } else { self.selection.len() + self.extra_selection.names.len() };
        let preferred = header + (rows.min(4) as f32) * 49.;
        preferred.min((h * 0.40).clamp(header, 226.)).min(h)
    }

    pub(crate) fn step_materials(&mut self, ui: &mut Ui, rows: &[ViewerMaterial]) -> (bool, bool) {
        let cap = (ui.available_height() - Tokens::get().control_height - Tokens::get().space_12).max(0.);
        let (changed, jump, open_tab) = self.selected_section(ui, rows, cap);
        if let Some(key) = jump {
            self.active = Some(key);
            self.tab = PanelTab::List;
            self.jump_to = Some(key);
        }
        let show_list = jump.is_some() || open_tab;
        if show_list {
            ui.ctx().request_repaint();
        }
        (changed, show_list)
    }
}
