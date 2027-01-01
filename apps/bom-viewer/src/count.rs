//! Choose physical placements, including repeated copies of the same subassembly.
use std::collections::{BTreeMap, BTreeSet};

use egui::{Align, Layout, ScrollArea, Ui};
use solidcraft_theme::Tokens;
use solidcraft_ui_kit as kit;
use sop_model::{BomMatchState, ViewerMaterial};

use super::{Panel, differences, occurrences, placement, position_roots, quantity, selectable, title, within};

#[derive(Default)]
pub(super) struct Group {
    pub(super) parent: String,
    pub(super) name: String,
    pub(super) slots: Vec<usize>,
    open: bool,
}

pub(super) struct Counter {
    key: u32,
    paths: Vec<String>,
    positions: usize,
    groups: Vec<Group>,
    pub(super) chosen: BTreeSet<String>,
    reference: usize,
    scroll: Option<usize>,
    last: Option<usize>,
    mismatch: bool,
    pub(super) repaint: bool,
}

pub(super) fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

pub(super) fn groups(paths: &[String], names: &BTreeMap<u64, String>) -> Vec<Group> {
    let mut result = Vec::<Group>::new();
    let mut index = BTreeMap::new();
    for (slot, path) in paths.iter().enumerate() {
        let parent = parent_of(path);
        let i = *index.entry(parent).or_insert_with(|| {
            let name = parent.split('/').rev().filter_map(|n| names.get(&n.parse::<u64>().ok()?)).find(|n| !n.is_empty());
            result.push(Group {
                name: name.cloned().unwrap_or_else(|| if parent.is_empty() { "顶层".into() } else { "装配".into() }),
                parent: parent.to_owned(),
                ..Default::default()
            });
            result.len() - 1
        });
        result[i].slots.push(slot);
    }
    result
}

impl Counter {
    fn new(row: &ViewerMaterial, previous: Option<&Vec<String>>, seed: Option<&str>, names: &BTreeMap<u64, String>) -> Self {
        let paths: Vec<_> = occurrences(row).into_iter().map(str::to_owned).collect();
        let chosen = previous.into_iter().flatten().cloned().collect();
        let groups = groups(&paths, names);
        let positions = position_roots(paths.iter().map(String::as_str)).len();
        let mut draft =
            Self { key: row.bom_row, groups, paths, positions, chosen, reference: 0, scroll: None, last: None, mismatch: false, repaint: true };
        if let Some(slot) = seed.and_then(|seed| draft.slot(seed)) {
            draft.change(slot, true);
            draft.reveal(slot);
        }
        draft
    }

    fn selected_positions(&self) -> usize {
        position_roots(self.chosen.iter().map(String::as_str)).len()
    }

    fn slot(&self, path: &str) -> Option<usize> {
        self.paths.iter().enumerate().filter(|(_, own)| within(path, own)).max_by_key(|(_, own)| own.len()).map(|(i, _)| i)
    }

    fn change(&mut self, slot: usize, checked: bool) {
        let id = &self.paths[slot];
        if checked {
            self.chosen.extend(self.paths.iter().filter(|p| within(p, id)).cloned());
        } else {
            // An unchecked child would still be shown if its parent stayed selected.
            self.chosen.retain(|p| !within(p, id) && !within(id, p));
        }
        self.last = Some(slot);
        self.mismatch = false;
        self.repaint = true;
    }

    fn reveal(&mut self, slot: usize) {
        self.scroll = Some(slot);
        if let Some(group) = self.groups.iter_mut().find(|g| g.slots.contains(&slot)) {
            group.open = true;
        }
    }

    fn pick(&mut self, path: &str) {
        if let Some(slot) = self.slot(path) {
            self.change(slot, !self.chosen.contains(&self.paths[slot]));
            self.reveal(slot);
        } else {
            self.mismatch = true;
        }
    }

    fn group_choice(&mut self, index: usize, check: bool, only: bool) {
        if only {
            self.chosen.clear();
        }
        for slot in self.groups[index].slots.clone() {
            self.change(slot, check);
        }
        self.last = None;
    }

    fn all(&mut self, all: bool) {
        self.chosen.clear();
        if all {
            self.chosen.extend(self.paths.iter().cloned());
        }
        self.repaint = true;
        self.last = None;
        self.mismatch = false;
    }

    fn group_row(&mut self, ui: &mut Ui, index: usize) {
        let group = &mut self.groups[index];
        let total = group.slots.len();
        let count = group.slots.iter().filter(|&&slot| self.chosen.contains(&self.paths[slot])).count();
        let mut checked = count == total;
        let mut change = false;
        let mut only = false;
        ui.horizontal(|ui| {
            change = kit::checkbox_indeterminate(ui, "", &mut checked, count > 0 && count < total).changed();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                only = kit::button(ui, "仅此组", kit::Button::Small).clicked();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let entry = kit::Row {
                        label: &group.name,
                        subtitle: &group.parent,
                        fold: Some(group.open),
                        count: &format!("{count}/{total}"),
                        selected: count > 0,
                        name: true,
                        ..Default::default()
                    };
                    let response = kit::tree_row(ui, ui.make_persistent_id("parent"), &entry);
                    if response.fold || response.clicked {
                        group.open = !group.open;
                    }
                });
            });
        });
        if change || only {
            self.group_choice(index, checked || only, only);
        }
    }

    fn position(&mut self, ui: &mut Ui, slot: usize) {
        let path = &self.paths[slot];
        let mut checked = self.chosen.contains(path);
        let mut change = false;
        let response = ui.horizontal(|ui| {
            if self.groups.len() > 1 {
                ui.add_space(Tokens::get().space_16);
            }
            change = kit::checkbox(ui, "", &mut checked).changed();
            let entry = kit::Row {
                label: &format!("位置 {}", slot + 1),
                count: path,
                selected: checked,
                mark: if self.last == Some(slot) { kit::Mark::Here } else { kit::Mark::None },
                ..Default::default()
            };
            if kit::tree_row(ui, ui.make_persistent_id("placement"), &entry).clicked {
                checked = !checked;
                change = true;
            }
        });
        if change {
            self.change(slot, checked);
        }
        if self.scroll == Some(slot) {
            response.response.scroll_to_me(Some(Align::Center));
            self.scroll = None;
        }
    }

    fn show(&mut self, ui: &mut Ui, row: &ViewerMaterial, bom: bool, ready: bool) -> (Option<bool>, bool) {
        let t = Tokens::get();
        let mut done = None;
        ui.horizontal(|ui| {
            kit::text(ui, "点选计数", kit::Text::Inline);
            done = super::pick_actions(ui, ready);
        });
        let count = format!("已选 {} 处", self.selected_positions());
        let mut info = super::drawing_positions(self.positions, self.paths.len());
        if bom {
            info.push_str(&format!(" · 清单 {}", quantity(row.qty_product.as_ref())));
        }
        let summary = kit::Row { label: title(row), name: true, subtitle: &row.name, count: &count, selected: true, ..Default::default() };
        kit::tree_row(ui, ui.make_persistent_id("count-row"), &summary);
        kit::text(ui, &info, kit::Text::Inline);
        if row.state == BomMatchState::NeedsReview {
            kit::text(ui, &format!("待复核 · {}", differences(row)), kit::Text::Note("count-review"));
        }
        let scope = kit::segmented(ui, &mut self.reference, &["同种物料", "整机参照"], kit::Segments { small: true, ..Default::default() });
        if self.mismatch {
            kit::settings_state_badge(ui, "此处不属于当前物料", kit::SettingsBadgeTone::Warning);
        }
        ui.horizontal(|ui| {
            if self.groups.len() > 1 {
                kit::text(ui, &format!("{} 组装配", self.groups.len()), kit::Text::Inline);
            } else {
                kit::text(ui, "装配位置", kit::Text::Inline);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kit::button(ui, "清空", kit::Button::Small).clicked() {
                    self.all(false);
                }
                if kit::button(ui, "全选", kit::Button::Small).clicked() {
                    self.all(true);
                }
            });
        });
        ui.separator();
        ScrollArea::vertical().id_salt(("count-positions", self.key)).auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = t.space_2;
            for index in 0..self.groups.len() {
                if self.groups.len() > 1 {
                    ui.push_id(("parent", index), |ui| self.group_row(ui, index));
                    if !self.groups[index].open {
                        continue;
                    }
                }
                for i in 0..self.groups[index].slots.len() {
                    let slot = self.groups[index].slots[i];
                    ui.push_id(("slot", slot), |ui| self.position(ui, slot));
                }
            }
        });
        (done, scope)
    }
}

impl Panel {
    pub fn counting(&self) -> bool {
        self.counter.is_some()
    }

    pub fn count_pick(&mut self, path: &str) {
        if let Some(draft) = self.counter.as_mut() {
            draft.pick(path);
        }
    }

    pub(super) fn start_count(&mut self, row: &ViewerMaterial, seed: Option<&str>) -> bool {
        if !selectable(row) {
            return false;
        }
        self.counter = Some(Counter::new(row, self.selection.get(&row.bom_row), seed, &self.names));
        true
    }

    pub fn finish_count(&mut self, apply: bool) {
        if let Some(draft) = self.counter.take()
            && apply
        {
            let paths: Vec<_> = draft.paths.into_iter().filter(|p| draft.chosen.contains(p)).collect();
            if paths.is_empty() {
                self.remove_row(draft.key);
            } else if self.selection.get(&draft.key) != Some(&paths) {
                self.push_history();
                self.selection.insert(draft.key, paths);
                self.selected_changed(draft.key);
            }
        }
    }

    pub(super) fn counting_panel(&mut self, ui: &mut Ui, rows: &[ViewerMaterial], ready: bool) -> bool {
        let Some(draft) = self.counter.as_mut() else { return false };
        let Some(row) = rows.iter().find(|row| row.bom_row == draft.key) else { return false };
        let (done, scope) = draft.show(ui, row, self.bom, ready);
        if let Some(apply) = done {
            self.finish_count(apply);
        }
        done.is_some() || scope
    }

    pub fn displayed_paths(&self) -> BTreeSet<String> {
        match &self.counter {
            Some(draft) if draft.reference == 0 => draft.paths.iter().cloned().collect(),
            Some(_) => BTreeSet::new(),
            None => self.paths(),
        }
    }

    pub(super) fn choose_siblings(&mut self, row: &ViewerMaterial, path: &str) -> bool {
        let Some(placement) = placement(row, path) else { return false };
        let paths: Vec<_> = occurrences(row).into_iter().filter(|p| parent_of(p) == parent_of(placement)).map(str::to_owned).collect();
        self.push_history();
        self.selection.insert(row.bom_row, paths);
        self.selected_changed(row.bom_row);
        true
    }

    pub(super) fn siblings(&self, row: &ViewerMaterial, path: &str) -> Option<usize> {
        let parent = parent_of(placement(row, path)?);
        let all = occurrences(row);
        let n = all.iter().filter(|p| parent_of(p) == parent).count();
        (!parent.is_empty() && n < all.len()).then_some(n)
    }
}

impl Panel {
    pub fn begin_count(&mut self, rows: &[ViewerMaterial], part: Option<&super::Picked>) -> bool {
        if !self.bom && rows.is_empty() {
            return false;
        }
        let candidates = part.map(|part| super::rows_of(rows, &part.path)).unwrap_or_else(|| self.selection.keys().copied().collect());
        if let [key] = candidates.as_slice()
            && let Some(row) = rows.iter().find(|row| row.bom_row == *key)
        {
            return self.start_count(row, part.map(|p| p.path.as_str()));
        }
        self.count_search = Some(self.query.clone());
        false
    }

    pub fn count_window(&mut self, ctx: &egui::Context, rows: &[ViewerMaterial]) -> bool {
        let Some(query) = &mut self.count_search else {
            return false;
        };
        let mut chosen = None;
        let close = kit::Window::new(egui::Id::unique("count-target"), "list", "选择计数物料").show_body(ctx, |ui| {
            kit::search_field(ui, ui.make_persistent_id("count-search"), query, "搜索物料");
            let mut found = super::search(rows, query);
            found.retain(|row| selectable(row));
            found.sort_by_key(|row| !self.selection.contains_key(&row.bom_row));
            if found.is_empty() {
                kit::text(ui, "没有匹配的物料", kit::Text::Inline);
            }
            for row in found {
                let n = position_roots(occurrences(row)).len();
                let entry = kit::Row {
                    label: title(row),
                    subtitle: &row.name,
                    count: &format!("{n} 处"),
                    selected: self.selection.contains_key(&row.bom_row),
                    status: (row.state == BomMatchState::NeedsReview).then_some(kit::Status::Warning),
                    ..Default::default()
                };
                if kit::tree_row(ui, ui.make_persistent_id(("count-target", row.bom_row)), &entry).clicked {
                    chosen = Some(row);
                }
            }
        });
        if close || chosen.is_some() {
            self.count_search = None;
        }
        chosen.is_some_and(|row| self.start_count(row, None))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::material;
    use super::*;

    #[test]
    fn group_identity_is_the_parent_path_not_the_reused_component_or_name() {
        let screws = material(1, "P-1", "螺钉", &["2/6/10", "2/6/11", "2/60/10", "2/60/11", "2/60/11"]);
        let names = BTreeMap::from([(6, "底座".to_string()), (60, "底座".to_string())]);
        let mut draft = Counter::new(&screws, None, None, &names);
        assert_eq!(draft.groups.len(), 2);
        assert_eq!(draft.groups[0].name, draft.groups[1].name);
        draft.group_choice(1, true, true);
        assert_eq!(draft.chosen, BTreeSet::from(["2/60/10".into(), "2/60/11".into()]));
        draft.pick("2/6/10/1");
        draft.pick("2/60/10");
        draft.pick("2/6/110");
        assert!(draft.mismatch);
        assert_eq!(draft.chosen, BTreeSet::from(["2/6/10".into(), "2/60/11".into()]));
    }

    #[test]
    fn flat_files_never_invent_groups_cancel_restores_and_commit_changes_only_the_counted_row() {
        let screws = material(1, "P-1", "螺钉", &["2/1", "2/2", "2/3"]);
        let bracket = material(2, "P-2", "支架", &["2/10"]);
        let mut panel = Panel::new(true);
        panel.toggle_row(&bracket);
        panel.toggle_row(&screws);
        let previous = panel.paths();
        assert_eq!(panel.siblings(&screws, "2/1"), None);
        panel.start_count(&screws, None);
        assert_eq!(panel.counter.as_ref().map(Counter::selected_positions), Some(3));
        panel.count_pick("2/2");
        panel.finish_count(false);
        assert_eq!(panel.paths(), previous);
        panel.start_count(&screws, Some("2/1"));
        panel.count_pick("2/3");
        panel.count_pick("2/1");
        panel.finish_count(true);
        assert_eq!(panel.paths(), BTreeSet::from(["2/10".into(), "2/2".into()]));
        assert_eq!(panel.position_count(&screws), "1/3 处");
        panel.start_count(&screws, Some("2/2"));
        panel.count_pick("2/3");
        panel.finish_count(true);
        assert_eq!(panel.position_count(&screws), "2/3 处");
        assert!(panel.warnings(&[screws]).first().is_some_and(|s| s.contains("已选 2/3")));
    }

    #[test]
    fn counting_keeps_all_slots_but_counts_only_the_outermost_choices() {
        let row = material(1, "A", "组件", &["1", "1/1", "1/2", "1/2"]);
        let mut panel = Panel::new(true);
        assert!(panel.start_count(&row, None));
        let all = BTreeSet::from(["1".to_owned(), "1/1".to_owned(), "1/2".to_owned()]);
        assert_eq!(panel.displayed_paths(), all);
        let draft = panel.counter.as_mut().unwrap();
        assert_eq!(draft.positions, 1);
        draft.all(true);
        assert_eq!(draft.chosen, all);
        assert_eq!(draft.selected_positions(), 1);
        draft.pick("1/1");
        draft.pick("1/1");
        assert_eq!(draft.selected_positions(), 2);
        assert_eq!(super::super::drawing_positions(draft.positions, draft.paths.len()), "多层装配");
        panel.finish_count(true);
        assert_eq!(panel.position_count(&row), "2 处");
        assert_eq!(panel.warnings(std::slice::from_ref(&row)), ["A 组件 · 已选 2 个候选位置，用量 2 件 · 件数 BOM 2 / 模型 3"]);

        assert!(panel.start_count(&row, None));
        let draft = panel.counter.as_mut().unwrap();
        assert_eq!(draft.selected_positions(), 2);
        draft.pick("1");
        assert_eq!(draft.selected_positions(), 1);
        panel.finish_count(true);
        assert_eq!(panel.paths(), all);
        assert_eq!(panel.position_count(&row), "1 处");
        assert!(panel.toggle_row(&row));
        assert!(panel.paths().is_empty());
    }

    #[test]
    fn menu_filters_same_row_only_and_counting_releases_selected_ancestors() {
        let rows = [material(1, "P-1", "螺母", &["2/3/4", "2/3/5", "2/30/4"]), material(2, "P-2", "支架", &["1/8"])];
        let mut panel = Panel::new(true);
        panel.toggle_row(&rows[1]);
        assert_eq!(panel.siblings(&rows[0], "2/3/4"), Some(2));
        assert!(panel.run_part_menu(&rows, "2/3/4", "siblings:1").0);
        assert_eq!(panel.paths(), BTreeSet::from(["2/3/4".into(), "2/3/5".into(), "1/8".into()]));
        let nested = material(3, "P-3", "组件", &["1", "1/1", "1/2"]);
        panel.start_count(&nested, None);
        panel.count_pick("1");
        panel.count_pick("1/1");
        panel.finish_count(true);
        assert_eq!(panel.selection.get(&3), Some(&vec![String::from("1/2")]));
    }
}
