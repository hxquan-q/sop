use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use egui::{Align, Key, Layout, ScrollArea, Ui};
use solidcraft_theme::Tokens;
use solidcraft_ui_kit as kit;
use solidcraft_ui_kit::{BackingTooltipExt as _, checkbox_indeterminate, search_field};
use sop_model::{BomDifferenceField, BomMatchState, Quantity, ViewerMaterial};

use crate::blocks::BlockBook;

#[path = "colour.rs"]
mod colour;
#[path = "count.rs"]
mod count;
#[path = "install.rs"]
mod install;
#[path = "labels.rs"]
mod labels;

const INSTANCE_LIST_HEIGHT: f32 = 220.0;
const SPLITTER_HEIGHT: f32 = 10.0;
const HISTORY_LIMIT: usize = 24;

/// The viewport applies an exact pick before the next frame consumes the selection.
pub(crate) fn pick_actions(ui: &mut Ui, ready: bool) -> Option<bool> {
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let apply = ui.add_enabled_ui(ready, |ui| kit::primary_button(ui, "完成")).inner.clicked();
        let cancel = kit::button(ui, "取消", kit::Button::Normal).clicked();
        (apply || cancel).then_some(apply)
    })
    .inner
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Selected,
    Matched,
    Review,
    Missing,
}

impl Filter {
    const OPTIONS: [Self; 5] = [Self::All, Self::Selected, Self::Matched, Self::Review, Self::Missing];

    fn includes(self, state: BomMatchState) -> bool {
        match self {
            Self::All | Self::Selected => true,
            Self::Matched => matches!(state, BomMatchState::Matched | BomMatchState::Confirmed),
            Self::Review => state == BomMatchState::NeedsReview,
            Self::Missing => state == BomMatchState::NotFound,
        }
    }
}

#[derive(Default, Clone)]
struct Highlights {
    label: Option<Range<usize>>,
    subtitle: Option<Range<usize>>,
    specification: Option<Range<usize>>,
    pasted: bool,
}

impl Highlights {
    fn show_specification(&self) -> bool {
        self.specification.is_some() && (self.pasted || self.label.is_none() && self.subtitle.is_none())
    }
}

#[derive(Default)]
struct Results {
    groups: [Vec<usize>; Filter::OPTIONS.len()],
    highlights: Vec<Highlights>,
    shows_specifications: bool,
    joined: String,
    positions: BTreeMap<u32, Vec<String>>,
    keys: Vec<u32>,
}

impl Results {
    fn sync_selected(&mut self, selection: &BTreeMap<u32, Vec<String>>) {
        self.groups[Filter::Selected as usize] = self
            .listed(Filter::All)
            .iter()
            .copied()
            .filter(|&index| {
                let key = self.keys[index];
                selection.get(&key).is_some_and(|ids| self.positions.get(&key).is_none_or(|scope| ids.iter().any(|p| scope.contains(p))))
            })
            .collect();
    }

    fn listed(&self, filter: Filter) -> &[usize] {
        &self.groups[filter as usize]
    }
}

enum Reveal {
    Row(u32),
    Review,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PanelTab {
    #[default]
    List,
    Selected,
    Blocks,
}

/// A visible assembly occurrence returned by a 3D marquee drag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BoxHit {
    pub path: String,
    pub rows: Vec<u32>,
    pub name: String,
}

/// The part picked in the view.
#[derive(Clone)]
pub struct Picked {
    pub path: String,
    pub name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReviewAction {
    ConfirmRow(u32),
    WithdrawRow(u32),
    ClaimRow { bom_row: u32, occurrences: Vec<String> },
    ExportCsv,
}

/// 模块页签发出的动作，由查看器改模块表并写盘。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BlockAction {
    Save,
    Show(usize),
    Add(usize),
    Step(usize),
    Rename(usize, String),
    Remove(usize),
    Move(usize, isize),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ViewRequest {
    Only,
    SwitchGroup,
    Whole,
    Locate(String),
    Claim(u32),
}

#[derive(Default)]
struct ExtraParts {
    names: BTreeMap<String, String>,
}

impl ExtraParts {
    fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Only placed components have keys in the occurrence colour table.
    fn keys(&self) -> impl Iterator<Item = &String> {
        self.names.keys().filter(|id| !id.starts_with("body:"))
    }
}

/// BOM 列表和选择状态。换一份装配时用 `Panel::new()` 重建。
#[derive(Default)]
pub struct Panel {
    /// The rows are a BOM's, not the assembly's own parts.
    bom: bool,
    filter: Filter,
    counter: Option<count::Counter>,
    count_search: Option<String>,
    names: BTreeMap<u64, String>,
    palette: colour::Palette,
    labels: labels::Labels,
    /// The search field takes the keyboard in the next frame.
    find: bool,
    /// BOM 行号到选中实例完整 ID，不保留空列表。
    selection: BTreeMap<u32, Vec<String>>,
    presented: BTreeMap<u32, Vec<String>>,
    /// 3D 框选命中但未挂接任何 BOM 行的装配实例（路径 → 零件名称）。
    extra_selection: ExtraParts,
    extra_paths: OnceCell<BTreeSet<String>>,
    presented_extra: BTreeMap<String, String>,
    history: Vec<(BTreeMap<u32, Vec<String>>, BTreeMap<String, String>)>,
    tab: PanelTab,
    pub(crate) split: bool,
    active: Option<u32>,
    pub(crate) components: BTreeMap<u64, u64>,
    positions: Option<install::Locations>,
    group_folds: BTreeSet<(u32, String)>,
    compact_inspector: bool,
    jump_to: Option<u32>,
    pinned_height: Option<f32>,
    locate_cursor: BTreeMap<u32, String>,
    combo_expanded: BTreeSet<u32>,
    request: Option<ViewRequest>,
    review: Option<ReviewAction>,
    selected_indices: OnceCell<Vec<usize>>,
    selected_paths: BTreeSet<String>,
    selected_positions: usize,
    position: Option<String>,
    scroll_position: bool,
    totals: BTreeMap<u32, (usize, usize)>,
    selected_collapsed: bool,
    reveal_selected: Option<Reveal>,
    expanded: BTreeSet<u32>,
    query: String,
    /// The viewer replaces the panel together with the assembly's immutable rows.
    index: Vec<SearchFields>,
    results: Results,
    /// The placement last picked in the view; its rows are shown once.
    picked: Option<String>,
    lit: Vec<u32>,
    fold: Fold,
    block_action: Option<BlockAction>,
    /// 正在改名的模块及其名称草稿。
    block_rename: Option<(usize, String)>,
    /// 逐条核对卡片当前的行；None 表示不在卡片里。
    card: Option<u32>,
    card_skipped: BTreeSet<u32>,
}

impl Panel {
    pub fn new(bom: bool) -> Self {
        Self { bom, pinned_height: crate::start::pinned_height(), ..Self::default() }
    }

    pub fn request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    pub(crate) fn take_review(&mut self) -> Option<ReviewAction> {
        self.review.take()
    }

    pub(crate) fn has_bom(&self) -> bool {
        self.bom
    }

    pub(crate) fn take_block(&mut self) -> Option<BlockAction> {
        self.block_action.take()
    }

    /// 删改模块后不再保留指向旧下标的改名草稿。
    pub(crate) fn clear_block_rename(&mut self) {
        self.block_rename = None;
    }

    pub(crate) fn review_changed(&mut self, rows: &[ViewerMaterial], key: u32) {
        self.totals.remove(&key);
        self.index.clear();
        self.positions = None;
        self.update_search(rows);
        self.lit = self.picked.as_deref().map(|p| rows_of(rows, p)).unwrap_or_default();
    }

    /// A manual mapping changes which paths belong to this row, including in undo entries.
    pub(crate) fn mapping_changed(&mut self, key: u32, paths: &BTreeSet<String>) {
        let forget = |rows: &mut BTreeMap<u32, Vec<String>>, extras: &mut BTreeMap<String, String>| {
            rows.remove(&key);
            extras.retain(|id, _| !paths.contains(id));
        };
        forget(&mut self.selection, &mut self.extra_selection.names);
        forget(&mut self.presented, &mut self.presented_extra);
        for (rows, extras) in &mut self.history {
            forget(rows, extras);
        }
        self.history.dedup();
        if self.history.last().is_some_and(|(rows, extras)| *rows == self.selection && *extras == self.extra_selection.names) {
            self.history.pop();
        }
        self.refresh_selection(None);
    }

    pub(crate) fn selected(&self) -> &BTreeMap<u32, Vec<String>> {
        &self.selection
    }

    pub(crate) fn extra_selected(&self) -> &BTreeMap<String, String> {
        &self.extra_selection.names
    }

    pub(crate) fn extra_selection(&self) -> &BTreeSet<String> {
        self.extra_paths.get_or_init(|| self.extra_selection.names.keys().cloned().collect())
    }

    pub(crate) fn set_extra_selection(&mut self, paths: BTreeSet<String>) {
        self.extra_selection.names = paths
            .into_iter()
            .map(|path| {
                let name = self
                    .extra_selection
                    .names
                    .get(&path)
                    .map(String::as_str)
                    .or_else(|| path.rsplit('/').next()?.parse().ok().and_then(|id| self.name_of(id)))
                    .or_else(|| path.strip_prefix("body:"))
                    .unwrap_or(&path)
                    .to_owned();
                (path, name)
            })
            .collect();
        self.refresh_selection(None);
    }

    #[cfg(test)]
    pub(crate) fn is_selected_tab(&self) -> bool {
        self.tab == PanelTab::Selected
    }

    pub fn can_undo_selection(&self) -> bool {
        !self.history.is_empty()
    }

    pub(super) fn push_history(&mut self) {
        let entry = (self.selection.clone(), self.extra_selection.names.clone());
        if self.history.last() == Some(&entry) {
            return;
        }
        if self.history.len() >= HISTORY_LIMIT {
            self.history.remove(0);
        }
        self.history.push(entry);
    }

    pub fn undo_selection(&mut self) -> bool {
        let Some((selection, extra)) = self.history.pop() else { return false };
        self.selection = selection;
        self.extra_selection.names = extra;
        self.refresh_selection(None);
        true
    }

    pub(crate) fn restore_selection(&mut self, selection: BTreeMap<u32, Vec<String>>) {
        self.selection = selection;
        self.extra_selection.names.clear();
        self.refresh_selection(None);
        self.request = None;
    }

    pub(crate) fn set_position(&mut self, path: Option<&str>) {
        if self.position.as_deref() != path {
            if let Some(id) = path {
                // Other actions may clear the highlight. Keep the last actual placement, not a stale cycle index.
                self.locate_cursor.clear();
                for (&row, paths) in &self.selection {
                    if let Some(own) = paths.iter().filter(|p| within(id, p)).max_by_key(|s| s.len()) {
                        self.locate_cursor.insert(row, own.clone());
                    }
                }
                if self.locate_cursor.len() == 1 {
                    self.active = self.locate_cursor.keys().next().copied();
                }
            }
            self.position = path.map(str::to_owned);
            self.scroll_position = path.is_some();
        }
    }

    pub(crate) fn location_target(&self, picked: Option<String>) -> Option<String> {
        if !self.has_selection() {
            return picked;
        }
        picked
            .as_deref()
            .or(self.position.as_deref())
            .and_then(|hit| self.selected_paths.iter().filter(|p| within(hit, p)).max_by_key(|p| p.len()))
            .or_else(|| self.active.and_then(|row| self.locate_cursor.get(&row).or_else(|| self.selection.get(&row)?.first())))
            .or_else(|| self.selected_paths.first())
            .cloned()
    }

    pub(crate) fn keep_at(&mut self, row: &ViewerMaterial, path: &str) -> bool {
        self.choose_positions(row, &[path.to_owned()], true)
    }

    fn locate(&mut self, path: &str) {
        self.set_position(Some(path));
        self.request = Some(ViewRequest::Locate(path.to_owned()));
    }

    pub fn name_of(&self, id: u64) -> Option<&str> {
        self.names.get(&id).map(String::as_str)
    }

    pub fn find(&mut self) {
        self.tab = PanelTab::List;
        self.compact_inspector = false;
        self.card = None;
        self.find = true;
    }

    /// The viewport's review badge reveals the first warning without losing the current search.
    pub fn show_selected(&mut self) {
        self.selected_collapsed = false;
        self.reveal_selected = Some(Reveal::Review);
    }

    /// 只有选中的实例变了才返回 true。
    pub fn show(&mut self, ui: &mut Ui, rows: &[ViewerMaterial], picked: Option<&Picked>, picking: bool, blocks: &BlockBook) -> bool {
        let t = Tokens::get();
        let inset = egui::Margin::symmetric(t.space_10 as i8, t.space_6 as i8);
        egui::Frame::new()
            .inner_margin(inset)
            .show(ui, |ui| {
                if self.counting() { self.counting_panel(ui, rows, !picking && picked.is_none()) } else { self.contents(ui, rows, picked, blocks) }
            })
            .inner
    }

    fn contents(&mut self, ui: &mut Ui, rows: &[ViewerMaterial], picked: Option<&Picked>, blocks: &BlockBook) -> bool {
        if !self.bom && rows.is_empty() && !self.has_selection() {
            kit::text(ui, "单零件", kit::Text::Inline);
            return false;
        }
        let reveal = self.follow_pick(rows, picked);
        let t = Tokens::get();
        let list_tab = format!("{} {}", if self.bom { "物料清单" } else { "零件清单" }, rows.len());
        let combo_tab = if self.has_selection() { format!("已选组合 · {}处", self.selected_positions) } else { "已选组合".to_owned() };
        let blocks_tab = if blocks.blocks.is_empty() { "模块".to_owned() } else { format!("模块 · {}", blocks.blocks.len()) };
        let mut tab_index = match self.tab {
            PanelTab::List => 0,
            PanelTab::Selected => 1,
            PanelTab::Blocks => 2,
        };
        let tab_labels = [list_tab.as_str(), combo_tab.as_str(), blocks_tab.as_str()];
        ui.push_id("bom-panel-tabs", |ui| {
            kit::segmented(
                ui,
                &mut tab_index,
                &tab_labels,
                kit::Segments {
                    small: true,
                    compact: true,
                    proportional: true,
                    targets: &["bom-tab:list", "bom-tab:selected", "bom-tab:blocks"],
                    ..Default::default()
                },
            );
        });
        self.tab = match tab_index {
            0 => PanelTab::List,
            1 => PanelTab::Selected,
            _ => PanelTab::Blocks,
        };
        if self.compact_inspector && !self.split && self.tab == PanelTab::List && self.card.is_none() {
            if kit::button(ui, solidcraft_ui_egui::tr!("viewer.place.rows"), kit::Button::Small).clicked() {
                self.compact_inspector = false
            }
            return self.inspect_row(ui, rows);
        }
        if self.tab == PanelTab::Selected {
            return self.selected_page(ui, rows);
        }
        if self.tab == PanelTab::Blocks {
            return self.blocks_page(ui, blocks);
        }
        if let Some(key) = self.card {
            return self.review_card(ui, rows, key);
        }
        let mut changed = false;
        let mut searched = false;
        let mut enter = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !self.query.is_empty() && kit::icon_action(ui, "清空搜索", "close", true, false).clicked() {
                    self.query.clear();
                    searched = true;
                    self.find();
                }
                let hint = if self.bom { solidcraft_ui_egui::tr!("viewer.place.search") } else { "搜索零件名称  Ctrl+F" };
                let field = search_field(ui, ui.make_persistent_id("bom-search"), &mut self.query, hint);
                if std::mem::take(&mut self.find) {
                    kit::hold_focus(&field);
                    kit::select_all_text(ui.ctx(), field.id, &self.query);
                }
                searched |= field.changed();
                if field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                    enter = true;
                    field.request_focus();
                }
            });
        });
        if searched || self.index.len() != rows.len() {
            self.update_search(rows);
        }
        if enter {
            changed |= self.select_result(rows);
        }
        let mut top = ui.available_rect_before_wrap();
        let mut jump = self.jump_to.take();
        let mut removed = false;
        if self.has_selection() && !self.split {
            // Reserve from the bottom, so the next checkbox remains under the pointer.
            let item_count = self.selection.len() + self.extra_selection.names.len();
            let header = t.control_height + ui.spacing().item_spacing.y + t.space_8;
            let row_height = material_height(ui, self.bom || !self.extra_selection.names.is_empty()) + t.space_2;
            let (cap, min_cap, max_cap) =
                pinned_layout(top.height(), header, row_height, item_count, self.selected_collapsed, self.pinned_height, t.control_height * 3.0);
            let mut bottom = top;
            bottom.min.y = (bottom.bottom() - header - cap).max(top.top());
            let splitter_top = (bottom.top() - SPLITTER_HEIGHT).max(top.top());
            let splitter_rect = egui::Rect::from_min_max(egui::pos2(top.left(), splitter_top), egui::pos2(top.right(), bottom.top()));
            top.max.y = splitter_top;
            if !self.selected_collapsed && splitter_rect.height() >= 4.0 && max_cap > min_cap {
                let drag = ui.interact(splitter_rect, ui.make_persistent_id("bom-pinned-splitter"), egui::Sense::drag());
                let active = drag.hovered() || drag.dragged();
                if active {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
                }
                let line_y = splitter_rect.center().y;
                ui.painter().hline(splitter_rect.x_range(), line_y, egui::Stroke::new(1.0, t.border));
                let grip = egui::Rect::from_center_size(splitter_rect.center(), egui::vec2(34.0, 3.0));
                ui.painter().rect_filled(grip, 2.0, if active { t.accent } else { t.text_dim.gamma_multiply(0.45) });
                if drag.dragged() {
                    let next = (cap - drag.drag_delta().y).clamp(min_cap, max_cap);
                    self.pinned_height = Some(next);
                }
                if drag.drag_stopped()
                    && let Some(height) = self.pinned_height
                {
                    let _ = crate::start::set_pinned_height(height);
                }
            } else {
                ui.painter().hline(splitter_rect.x_range(), splitter_rect.center().y, egui::Stroke::new(1.0, t.border));
            }
            let mut pinned = ui.new_child(egui::UiBuilder::new().id_salt("pinned").max_rect(bottom).layout(Layout::top_down(Align::Min)));
            pinned.shrink_clip_rect(bottom);
            (removed, jump, _) = self.selected_section(&mut pinned, rows, cap);
        }
        let mut list = ui.new_child(egui::UiBuilder::new().id_salt("catalogue").max_rect(top).layout(Layout::top_down(Align::Min)));
        list.shrink_clip_rect(top);
        let ui = &mut list;
        changed |= removed;
        if self.bom {
            searched |= self.filters(ui);
            ui.horizontal(|ui| {
                let settled = rows.iter().filter(|row| row.state.is_settled()).count();
                kit::text(ui, &format!("已核对 {settled}/{}", rows.len()), kit::Text::Inline);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if kit::button(ui, "导出核对表", kit::Button::Small).clicked() {
                        self.review = Some(ReviewAction::ExportCsv);
                    }
                    let pending = rows.iter().any(|row| row.state == BomMatchState::NeedsReview);
                    if kit::button(ui, "逐条核对", kit::Button::Enabled(pending)).clicked() {
                        self.card_skipped.clear();
                        self.card = self.next_review_row(rows, None, &self.card_skipped);
                    }
                });
            });
        }
        if let Some(part) = picked.filter(|_| self.lit.is_empty()) {
            ui.horizontal(|ui| {
                kit::settings_state_badge(ui, "不在清单中", kit::SettingsBadgeTone::Neutral);
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                kit::text(ui, &part.name, kit::Text::Inline);
            });
        }
        ui.separator();
        let listed = self.listed_heads();
        let count = listed.len();
        let mut area = ScrollArea::vertical().id_salt("bom-rows").auto_shrink([false, false]);
        if searched {
            area = area.vertical_scroll_offset(0.0);
        }
        if count == 0 {
            area.show(ui, |ui| {
                kit::text(ui, if self.bom { "没有匹配的物料" } else { "没有匹配的零件" }, kit::Text::Hint("bom-empty"));
            });
            return changed;
        }
        ui.spacing_mut().item_spacing.y = t.space_2;
        let height = material_height(ui, self.bom);
        let variable = !self.expanded.is_empty() || self.results.shows_specifications;
        let mut draw = |ui: &mut Ui, range: Range<usize>| {
            for position in range {
                let index = listed[position];
                let row = &rows[index];
                let lit = self.lit.contains(&row.bom_row) || self.fold.kids(index).any(|i| self.lit.contains(&rows[i].bom_row));
                let hit = self.results.highlights.get(index);
                // A search that only matched a process row shows its part, expanded.
                let kid_hit = self
                    .fold
                    .kids(index)
                    .any(|i| self.results.highlights.get(i).is_some_and(|h| h.label.is_some() || h.subtitle.is_some() || h.specification.is_some()));
                if kid_hit {
                    self.expanded.insert(row.bom_row);
                }
                let rect = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), height));
                let folded = !self.expanded.contains(&row.bom_row) && !hit.is_some_and(Highlights::show_specification);
                let rect = if folded && !ui.is_rect_visible(rect) {
                    ui.allocate_space(rect.size()).1
                } else {
                    let hits = hit.cloned().unwrap_or_default();
                    ui.push_id(row.bom_row, |ui| changed |= self.material(ui, rows, row, lit, hits)).response.rect
                };
                if jump == Some(row.bom_row) {
                    ui.scroll_to_rect(rect, Some(Align::Min));
                } else if jump.is_none() && lit && reveal {
                    ui.scroll_to_rect(rect, Some(Align::Center));
                }
            }
        };
        if variable || jump.is_some() || (reveal && picked.is_some()) {
            area.show(ui, |ui| draw(ui, 0..count));
        } else {
            area.show_rows(ui, height, count, draw);
        }
        changed
    }

    /// The pinned group and the search results are independent views of the same BOM rows.
    fn selected_rows<'a>(&self, rows: &'a [ViewerMaterial]) -> Vec<&'a ViewerMaterial> {
        if self.selection.is_empty() {
            return Vec::new();
        }
        let indices = self
            .selected_indices
            .get_or_init(|| rows.iter().enumerate().filter_map(|(index, row)| self.selection.contains_key(&row.bom_row).then_some(index)).collect());
        indices.iter().map(|&index| &rows[index]).collect()
    }

    fn selection_summary(&self) -> String {
        let positions = self.selected_positions;
        let unit = if self.bom { "行" } else { "种" };
        match (self.selection.len(), self.extra_selection.names.len()) {
            (rows, 0) => format!("已选 {rows} {unit} · {positions} 处"),
            (0, extra) => format!("已选 {extra} 清单外 · {positions} 处"),
            (rows, extra) => format!("已选 {rows} {unit} + {extra} 清单外 · {positions} 处"),
        }
    }

    fn cursor_index(&self, key: u32) -> Option<usize> {
        let path = self.locate_cursor.get(&key)?;
        self.selection.get(&key)?.iter().position(|p| p == path)
    }

    fn cycle_locate_row(&mut self, key: u32) {
        let Some(paths) = self.selection.get(&key) else { return };
        if paths.is_empty() {
            return;
        }
        let next = self.cursor_index(key).map_or(0, |last| (last + 1) % paths.len());
        let target = paths[next].clone();
        self.locate(&target);
    }

    pub(crate) fn select_all_row(&mut self, row: &ViewerMaterial) -> bool {
        if !selectable(row) {
            return false;
        }
        let all: Vec<String> = occurrences(row).into_iter().map(str::to_owned).collect();
        if self.selection.get(&row.bom_row) == Some(&all) {
            return false;
        }
        self.push_history();
        self.selection.insert(row.bom_row, all);
        self.selected_changed(row.bom_row);
        true
    }

    fn current_in_row(&self, row: &ViewerMaterial) -> Option<&str> {
        let paths = self.selection.get(&row.bom_row)?;
        match self.position.as_deref() {
            Some(id) => paths.iter().filter(|p| within(id, p)).max_by_key(|s| s.len()).map(String::as_str),
            None => self.locate_cursor.get(&row.bom_row).filter(|p| paths.contains(p)).map(String::as_str),
        }
    }

    fn keep_current_instance(&mut self, row: &ViewerMaterial) -> bool {
        let Some(paths) = self.selection.get(&row.bom_row) else { return false };
        if paths.len() <= 1 {
            return false;
        }
        let Some(keep) = self.current_in_row(row) else { return false };
        let keep = keep.to_owned();
        let kept: Vec<String> = occurrences(row).into_iter().filter(|path| within(path, &keep)).map(str::to_owned).collect();
        if kept.is_empty() || kept.len() == paths.len() {
            return false;
        }
        self.push_history();
        self.selection.insert(row.bom_row, kept);
        self.locate_cursor.insert(row.bom_row, keep);
        self.selected_changed(row.bom_row);
        true
    }

    /// Ctrl+click in the 3D view: add one placement to the combination, or take it out again.
    pub(crate) fn combo_toggle(&mut self, rows: &[ViewerMaterial], hit: &BoxHit) -> bool {
        let path = hit.path.as_str();
        if path.is_empty() {
            return false;
        }
        let lit = &hit.rows;
        if lit.is_empty() {
            if self.extra_selection().contains(path) {
                return self.remove_extra(path);
            }
            self.push_history();
            let mut extra = self.extra_selection().clone();
            extra.insert(path.to_owned());
            self.set_extra_selection(extra);
            return true;
        }
        if lit.len() > 1 {
            return false;
        }
        for &key in lit {
            let Some(row) = rows.iter().find(|r| r.bom_row == key) else { continue };
            let Some(own) = placement(row, path).map(str::to_owned) else { continue };
            if selectable(row) {
                return self.toggle_instance(row, &own);
            }
        }
        false
    }

    fn remove_extra(&mut self, path: &str) -> bool {
        if !self.extra_selection.names.contains_key(path) {
            return false;
        }
        self.push_history();
        self.extra_selection.names.remove(path);
        self.refresh_selection(None);
        true
    }

    pub(crate) fn box_hit_selected(&self, rows: &[ViewerMaterial], hit: &BoxHit) -> bool {
        if hit.rows.is_empty() {
            return self.extra_selection.names.contains_key(&hit.path);
        }
        hit.rows.iter().any(|&key| {
            rows.iter()
                .find(|row| row.bom_row == key)
                .and_then(|row| placement(row, &hit.path))
                .is_some_and(|own| self.selection.get(&key).is_some_and(|paths| paths.iter().any(|path| path == own)))
        })
    }

    pub(crate) fn apply_box_local(&mut self, rows: &[ViewerMaterial], hits: &[BoxHit], replace: bool, only_view: bool) -> bool {
        if hits.is_empty() {
            return false;
        }
        let mut next_selection = if replace { BTreeMap::new() } else { self.selection.clone() };
        let mut next_extra = if replace { BTreeMap::new() } else { self.extra_selection.names.clone() };
        let mut last_row = None;
        for hit in hits {
            let mut matched_row = false;
            for &key in &hit.rows {
                let Some(row) = rows.iter().find(|row| row.bom_row == key) else { continue };
                if !selectable(row) {
                    continue;
                }
                let Some(own) = placement(row, &hit.path) else { continue };
                matched_row = true;
                last_row = Some(key);
                let all = occurrences(row);
                let current = next_selection.remove(&key).unwrap_or_default();
                let merged: Vec<String> =
                    all.into_iter().filter(|path| current.iter().any(|selected| selected == path) || within(path, own)).map(str::to_owned).collect();
                if !merged.is_empty() {
                    next_selection.insert(key, merged);
                }
            }
            if !matched_row {
                next_extra.entry(hit.path.clone()).or_insert_with(|| hit.name.clone());
            }
        }
        let changed = next_selection != self.selection || next_extra != self.extra_selection.names;
        if changed {
            self.push_history();
            self.selection = next_selection;
            self.extra_selection.names = next_extra;
            self.refresh_selection(last_row);
        }
        if only_view && self.has_selection() {
            self.request = Some(ViewRequest::Only);
            return true;
        }
        changed
    }

    pub(crate) fn apply_box_rows(&mut self, rows: &[ViewerMaterial], hits: &[BoxHit]) -> bool {
        if hits.is_empty() {
            return false;
        }
        let mut next_selection = self.selection.clone();
        let mut next_extra = self.extra_selection.names.clone();
        let mut last_row = None;
        for hit in hits {
            let mut matched_row = false;
            for &key in &hit.rows {
                let Some(row) = rows.iter().find(|row| row.bom_row == key) else { continue };
                if !selectable(row) {
                    continue;
                }
                matched_row = true;
                last_row = Some(key);
                next_selection.insert(key, occurrences(row).into_iter().map(str::to_owned).collect());
            }
            if !matched_row {
                next_extra.entry(hit.path.clone()).or_insert_with(|| hit.name.clone());
            }
        }
        let changed = next_selection != self.selection || next_extra != self.extra_selection.names;
        if changed {
            self.push_history();
            self.selection = next_selection;
            self.extra_selection.names = next_extra;
            self.refresh_selection(last_row);
        }
        changed
    }

    pub(crate) fn remove_box_hits(&mut self, rows: &[ViewerMaterial], hits: &[BoxHit]) -> bool {
        if hits.is_empty() {
            return false;
        }
        let mut next_selection = self.selection.clone();
        let mut next_extra = self.extra_selection.names.clone();
        for hit in hits {
            next_extra.remove(&hit.path);
            for &key in &hit.rows {
                let Some(row) = rows.iter().find(|row| row.bom_row == key) else { continue };
                let Some(own) = placement(row, &hit.path) else { continue };
                let Some(previous) = next_selection.remove(&key) else { continue };
                let kept: Vec<String> = previous.into_iter().filter(|path| !within(path, own) && !within(own, path)).collect();
                if !kept.is_empty() {
                    next_selection.insert(key, kept);
                }
            }
        }
        let changed = next_selection != self.selection || next_extra != self.extra_selection.names;
        if changed {
            self.push_history();
            self.selection = next_selection;
            self.extra_selection.names = next_extra;
            self.refresh_selection(None);
        }
        changed
    }

    fn selected_section(&mut self, ui: &mut Ui, rows: &[ViewerMaterial], cap: f32) -> (bool, Option<u32>, bool) {
        let t = Tokens::get();
        let mut clear = false;
        let mut open_tab = false;
        let summary = self.selection_summary();
        ui.add_space(t.space_2);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                clear = kit::compact_icon_label_button(ui, solidcraft_ui_egui::tr!("viewer.place.clear"), "isolate_off", !self.editing()).clicked();
                open_tab = kit::icon_action(ui, "在「已选组合」页完整查看", "expand", true, false).clicked();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let header = kit::Row {
                        label: &summary,
                        name: true,
                        handle: Some("bom-selection"),
                        fold: Some(!self.selected_collapsed),
                        compact: true,
                        ..Default::default()
                    };
                    let response = kit::tree_row(ui, ui.make_persistent_id("bom-selection"), &header);
                    if response.fold || response.clicked {
                        self.selected_collapsed = !self.selected_collapsed;
                    }
                });
            });
        });
        if clear {
            // The viewer clears the selection together with the isolation, once the request succeeds.
            self.request = Some(ViewRequest::Whole);
            return (true, None, false);
        }
        if open_tab {
            self.tab = PanelTab::Selected;
            return (false, None, true);
        }
        let mut remove = None;
        let mut remove_extra = None;
        let mut jump = None;
        let cap = cap.min(ui.available_height()).max(0.0);
        if !self.selected_collapsed && cap > 0.0 {
            let selected = self.selected_rows(rows);
            let target = match self.reveal_selected.take() {
                Some(Reveal::Review) => selected.iter().find(|row| row.state == BomMatchState::NeedsReview).map(|row| row.bom_row),
                Some(Reveal::Row(key)) => Some(key),
                None => None,
            };
            ScrollArea::vertical().id_salt("bom-selected").min_scrolled_height(0.0).max_height(cap).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = t.space_2;
                for row in selected {
                    let key = row.bom_row;
                    let handle = format!("bom-selected:{key}");
                    let dismiss = format!("bom-remove:{key}");
                    let edit = format!("bom-paint:{key}");
                    let locate = format!("bom-locate:{key}");
                    let locate_label = match (self.cursor_index(key), self.selection.get(&key)) {
                        (Some(idx), Some(paths)) if paths.len() > 1 && idx < paths.len() => format!("循环定位 ({}/{})", idx + 1, paths.len()),
                        (_, Some(paths)) if paths.len() > 1 => format!("循环定位 (共 {} 处)", paths.len()),
                        _ => "定位已选位置".to_owned(),
                    };
                    let actions = [
                        kit::TreeAction { icon: "focus", hover_only: false, label: &locate_label, reason: None, target: &locate },
                        kit::TreeAction { icon: "palette", hover_only: false, label: "物料配色与标注", reason: None, target: &edit },
                        kit::TreeAction { icon: "close", hover_only: false, label: "移出已选", reason: None, target: &dismiss },
                    ];
                    let review = row.state == BomMatchState::NeedsReview;
                    let count = self.position_count(row);
                    let subtitle =
                        if self.bom { format!("{}{} · 第 {key} 行", if review { "待复核 · " } else { "" }, row.name) } else { String::new() };
                    let entry = kit::Row {
                        label: title(row),
                        name: true,
                        handle: Some(&handle),
                        subtitle: &subtitle,
                        count: &count,
                        selected: true,
                        actions: &actions,
                        swatch: self.palette.swatch(key),
                        status: review.then_some(kit::Status::Warning),
                        ..Default::default()
                    };
                    let shown = kit::tree_row(ui, ui.make_persistent_id(("bom-selected", key)), &entry);
                    if target == Some(key)
                        && let Some(rect) = shown.rect
                    {
                        ui.scroll_to_rect(rect, Some(Align::Center));
                    }
                    if shown.actions.first().is_some_and(egui::Response::clicked) {
                        self.cycle_locate_row(key);
                    } else if shown.actions.get(1).is_some_and(egui::Response::clicked) {
                        self.palette.editor = Some(key);
                    } else if shown.actions.get(2).is_some_and(egui::Response::clicked) {
                        remove = Some(key);
                    } else if shown.clicked {
                        jump = Some(key);
                    }
                }
                let extras: Vec<(String, String)> = self.extra_selection.names.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                for (path, name) in extras {
                    let handle = format!("bom-extra:{path}");
                    let locate = format!("bom-extra-locate:{path}");
                    let dismiss = format!("bom-extra-remove:{path}");
                    let actions = [
                        kit::TreeAction { icon: "focus", hover_only: false, label: "定位零件", reason: None, target: &locate },
                        kit::TreeAction { icon: "close", hover_only: false, label: "移出已选", reason: None, target: &dismiss },
                    ];
                    let entry = kit::Row {
                        label: &name,
                        name: true,
                        handle: Some(&handle),
                        subtitle: "清单外零件",
                        count: "1 处",
                        selected: true,
                        actions: &actions,
                        ..Default::default()
                    };
                    let shown = kit::tree_row(ui, ui.make_persistent_id(("bom-extra", &path)), &entry);
                    if shown.actions.first().is_some_and(egui::Response::clicked) {
                        self.locate(&path);
                    } else if shown.actions.get(1).is_some_and(egui::Response::clicked) {
                        remove_extra = Some(path);
                    }
                }
                ui.add_space(t.space_2);
            });
        }
        if let Some(key) = jump {
            self.reveal_row(rows, key);
        }
        let mut changed = remove.is_some_and(|key| self.remove_row(key));
        if let Some(path) = remove_extra {
            changed |= self.remove_extra(&path);
        }
        (changed, jump, false)
    }

    fn selected_page(&mut self, ui: &mut Ui, rows: &[ViewerMaterial]) -> bool {
        let t = Tokens::get();
        let mut changed = false;
        let has_sel = self.has_selection();
        ui.add_space(t.space_4);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = t.space_4;
            if kit::compact_icon_label_button(ui, "仅选件", "isolate", has_sel && !self.editing()).clicked() {
                self.request = Some(ViewRequest::Only);
                changed = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kit::compact_icon_label_button(ui, solidcraft_ui_egui::tr!("viewer.place.clear"), "isolate_off", has_sel && !self.editing())
                    .clicked()
                {
                    self.request = Some(ViewRequest::Whole);
                    changed = true;
                }
            });
        });
        ui.separator();
        if !has_sel {
            ui.add_space(t.space_16);
            kit::text(ui, "当前未选零件", kit::Text::Hint("combo-empty"));
            kit::text(ui, "勾选清单物料，或按住 Shift 在 3D 视图拉框组合", kit::Text::Note("combo-tip"));
            return changed;
        }
        let mut remove_row = None;
        let mut remove_extra = None;
        let mut jump_to_list = None;
        let selected_rows = self.selected_rows(rows);
        let target = match self.reveal_selected.take() {
            Some(Reveal::Review) => selected_rows.iter().find(|row| row.state == BomMatchState::NeedsReview).map(|row| row.bom_row),
            Some(Reveal::Row(key)) => Some(key),
            None => None,
        };
        let selected_keys: Vec<u32> = selected_rows.into_iter().map(|row| row.bom_row).collect();
        ScrollArea::vertical().id_salt("bom-combo-page").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = t.space_4;
            for key in selected_keys {
                let Some(row) = rows.iter().find(|row| row.bom_row == key) else { continue };
                ui.push_id(key, |ui| {
                    let open = self.combo_expanded.contains(&key);
                    let handle = format!("combo-row:{key}");
                    let locate = format!("combo-locate:{key}");
                    let edit = format!("combo-paint:{key}");
                    let reveal = format!("combo-reveal:{key}");
                    let dismiss = format!("combo-remove:{key}");
                    let locate_label = match (self.cursor_index(key), self.selection.get(&key)) {
                        (Some(idx), Some(paths)) if paths.len() > 1 && idx < paths.len() => format!("循环定位 ({}/{})", idx + 1, paths.len()),
                        (_, Some(paths)) if paths.len() > 1 => format!("循环定位 (共 {} 处)", paths.len()),
                        _ => "定位已选位置".to_owned(),
                    };
                    let actions = [
                        kit::TreeAction { icon: "focus", hover_only: false, label: &locate_label, reason: None, target: &locate },
                        kit::TreeAction { icon: "palette", hover_only: false, label: "物料配色与标注", reason: None, target: &edit },
                        kit::TreeAction { icon: "search", hover_only: false, label: "在物料清单中查看", reason: None, target: &reveal },
                        kit::TreeAction { icon: "close", hover_only: false, label: "移出已选", reason: None, target: &dismiss },
                    ];
                    let review = row.state == BomMatchState::NeedsReview;
                    let count = self.position_count(row);
                    let subtitle =
                        if self.bom { format!("{}{} · 第 {key} 行", if review { "待复核 · " } else { "" }, row.name) } else { String::new() };
                    let entry = kit::Row {
                        label: title(row),
                        name: true,
                        handle: Some(&handle),
                        subtitle: &subtitle,
                        count: &count,
                        fold: Some(open),
                        selected: true,
                        actions: &actions,
                        swatch: self.palette.swatch(key),
                        status: review.then_some(kit::Status::Warning),
                        ..Default::default()
                    };
                    let shown = kit::tree_row(ui, ui.make_persistent_id(("bom-combo", key)), &entry);
                    if target == Some(key)
                        && let Some(rect) = shown.rect
                    {
                        ui.scroll_to_rect(rect, Some(Align::Center));
                    }
                    if shown.fold {
                        if !self.combo_expanded.remove(&key) {
                            self.combo_expanded.insert(key);
                        }
                        ui.ctx().request_repaint();
                    } else if shown.actions.first().is_some_and(egui::Response::clicked) {
                        self.cycle_locate_row(key);
                    } else if shown.actions.get(1).is_some_and(egui::Response::clicked) {
                        self.palette.editor = Some(key);
                    } else if shown.actions.get(2).is_some_and(egui::Response::clicked) || shown.clicked {
                        jump_to_list = Some(key);
                    } else if shown.actions.get(3).is_some_and(egui::Response::clicked) {
                        remove_row = Some(key);
                    }
                    if self.combo_expanded.contains(&key) {
                        let (total_paths, roots) = self.total(row);
                        let chosen = self.selection.get(&key).map_or(0, Vec::len);
                        if total_paths > 1 {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = t.space_4;
                                ui.add_space(t.space_16);
                                if kit::button(ui, format!("全选此行 ({total_paths})"), kit::Button::Enabled(chosen < total_paths)).clicked() {
                                    changed |= self.select_all_row(row);
                                }
                                if kit::button(ui, "仅留当前位置", kit::Button::Enabled(chosen > 1 && self.current_in_row(row).is_some())).clicked()
                                {
                                    changed |= self.keep_current_instance(row);
                                }
                            });
                        }
                        changed |= self.instances(ui, row, roots);
                    }
                });
            }
            if !self.extra_selection.names.is_empty() {
                ui.add_space(t.space_6);
                kit::text(ui, &format!("清单外零件 · {} 件", self.extra_selection.names.len()), kit::Text::Note("combo-extra-head"));
                let extras: Vec<(String, String)> = self.extra_selection.names.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                for (path, name) in extras {
                    let handle = format!("combo-extra:{path}");
                    let locate = format!("combo-extra-locate:{path}");
                    let dismiss = format!("combo-extra-remove:{path}");
                    let actions = [
                        kit::TreeAction { icon: "focus", hover_only: false, label: "定位零件", reason: None, target: &locate },
                        kit::TreeAction { icon: "close", hover_only: false, label: "移出已选", reason: None, target: &dismiss },
                    ];
                    let entry = kit::Row {
                        label: &name,
                        name: true,
                        handle: Some(&handle),
                        subtitle: "3D 框选命中",
                        count: "1 处",
                        selected: true,
                        actions: &actions,
                        ..Default::default()
                    };
                    let shown = kit::tree_row(ui, ui.make_persistent_id(("bom-combo-extra", &path)), &entry);
                    if shown.actions.first().is_some_and(egui::Response::clicked) {
                        self.locate(&path);
                    } else if shown.actions.get(1).is_some_and(egui::Response::clicked) {
                        remove_extra = Some(path);
                    }
                }
            }
            ui.add_space(t.space_4);
        });
        if let Some(key) = jump_to_list {
            self.tab = PanelTab::List;
            self.reveal_row(rows, key);
        }
        if let Some(key) = remove_row {
            changed |= self.remove_row(key);
        }
        if let Some(path) = remove_extra {
            changed |= self.remove_extra(&path);
        }
        changed
    }

    fn next_review_row(&self, rows: &[ViewerMaterial], after: Option<u32>, skipped: &BTreeSet<u32>) -> Option<u32> {
        let pending: Vec<u32> =
            rows.iter().filter(|row| row.state == BomMatchState::NeedsReview && !skipped.contains(&row.bom_row)).map(|row| row.bom_row).collect();
        let start = after.and_then(|target| pending.iter().position(|&key| key == target).map(|i| i + 1)).unwrap_or(0);
        pending.get(start).copied().or_else(|| pending.first().copied().filter(|_| after.is_some()))
    }

    fn advance_card(&mut self, rows: &[ViewerMaterial], key: u32) {
        self.card = self.next_review_row(rows, Some(key), &self.card_skipped);
        if self.card.is_none() {
            self.card_skipped.clear();
        }
    }

    /// 逐条核对卡片：把清单与模型的分歧逐项摆出来，确认一条就换下一条。
    fn review_card(&mut self, ui: &mut Ui, rows: &[ViewerMaterial], key: u32) -> bool {
        let t = Tokens::get();
        let Some(row) = rows.iter().find(|row| row.bom_row == key) else {
            self.card = self.next_review_row(rows, None, &self.card_skipped);
            ui.ctx().request_repaint();
            return false;
        };
        if row.state != BomMatchState::NeedsReview {
            self.advance_card(rows, key);
            ui.ctx().request_repaint();
            return false;
        }
        let total = rows.len();
        let settled = rows.iter().filter(|row| row.state.is_settled()).count();
        let pending = rows.iter().filter(|row| row.state == BomMatchState::NeedsReview).count();
        ui.horizontal(|ui| {
            kit::text(ui, "逐条核对", kit::Text::Inline);
            kit::text(ui, &format!("已核对 {settled}/{total} · 待复核 {pending}"), kit::Text::Note("card-progress"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kit::button(ui, "回到清单", kit::Button::Small).clicked() {
                    self.card = None;
                    self.card_skipped.clear();
                }
            });
        });
        ui.separator();
        let enter = ui.input(|input| input.key_pressed(Key::Enter)) && ui.memory(|m| m.focused().is_none());
        let can_confirm = !row.candidates.is_empty();
        ScrollArea::vertical().id_salt("bom-review-card").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = t.space_6;
            ui.horizontal(|ui| {
                kit::settings_state_badge(ui, state_label(row.state), kit::SettingsBadgeTone::Warning);
                kit::text(ui, title(row), kit::Text::Inline);
            });
            let subtitle = subtitle(row);
            if !subtitle.is_empty() {
                kit::text(ui, &subtitle, kit::Text::Note("card-sub"));
            }
            let chain = chain_rows(rows, row.bom_row);
            let mut meta = format!("第 {} 行 · {}", row.bom_row, quantity(row.qty_product.as_ref()));
            if !row.sequence.is_empty() {
                meta = format!("{} · {meta}", row.sequence);
            }
            if chain.len() > 1 {
                meta = format!("{meta} · 同一零件 {} 行，确认时一起确认", chain.len());
            }
            kit::text(ui, &meta, kit::Text::Note("card-meta"));
            ui.add_space(t.space_6);
            if row.differences.is_empty() {
                kit::text(ui, &format!("清单与模型一致：{}", differences(row)), kit::Text::Inline);
            } else {
                egui::Grid::new("card-diff-table").num_columns(3).spacing([t.space_12, t.space_4]).striped(true).show(ui, |ui| {
                    kit::text(ui, "字段", kit::Text::Note("card-field"));
                    kit::text(ui, "物料清单", kit::Text::Note("card-bom"));
                    kit::text(ui, "模型", kit::Text::Note("card-model"));
                    ui.end_row();
                    for difference in &row.differences {
                        kit::text(ui, difference_field(difference.field), kit::Text::Inline);
                        kit::text(ui, difference.bom.as_deref().unwrap_or("—"), kit::Text::Inline);
                        kit::text(ui, difference.model.as_deref().unwrap_or("—"), kit::Text::Inline);
                        ui.end_row();
                    }
                });
            }
            for group in &row.candidates {
                kit::text(ui, &format!("模型候选：{} · {} 处 · {}", group.component, group.count, group.reason), kit::Text::Note("card-candidate"));
            }
            ui.add_space(t.space_8);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = t.space_6;
                if kit::button(ui, "是同一件，确认匹配", kit::Button::Enabled(can_confirm)).clicked() || (enter && can_confirm) {
                    self.review = Some(ReviewAction::ConfirmRow(row.bom_row));
                }
                if kit::button(ui, "先放着", kit::Button::Small).clicked() {
                    self.card_skipped.insert(row.bom_row);
                    self.advance_card(rows, row.bom_row);
                }
                if kit::button(ui, "下一条", kit::Button::Small).clicked() {
                    self.advance_card(rows, row.bom_row);
                }
            });
        });
        false
    }

    /// 模块页：已选组合存成命名模块，按顺序逐步显示或合并进已选。
    fn blocks_page(&mut self, ui: &mut Ui, blocks: &BlockBook) -> bool {
        let t = Tokens::get();
        let changed = false;
        ui.add_space(t.space_4);
        if kit::button(ui, "把已选组合存为模块", kit::Button::Enabled(self.has_selection())).clicked() {
            self.block_action = Some(BlockAction::Save);
        }
        ui.separator();
        if blocks.blocks.is_empty() {
            ui.add_space(t.space_16);
            kit::text(ui, "还没有模块", kit::Text::Hint("blocks-empty"));
            kit::text(ui, "先勾选或框选零件，再存为模块", kit::Text::Note("blocks-tip"));
            return changed;
        }
        ScrollArea::vertical().id_salt("bom-blocks-page").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = t.space_6;
            for (index, block) in blocks.blocks.iter().enumerate() {
                ui.push_id(&block.id, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = t.space_4;
                        kit::text(ui, &block.name, kit::Text::Inline);
                        let positions = position_roots(block.paths.iter().map(String::as_str)).len();
                        kit::text(ui, &format!("{positions} 处"), kit::Text::Note("block-count"));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if kit::icon_action(ui, "删除", "close", true, false).clicked() {
                                self.block_action = Some(BlockAction::Remove(index));
                            }
                            if kit::icon_action(ui, "下移", "arrow_right", index + 1 < blocks.blocks.len(), false).clicked() {
                                self.block_action = Some(BlockAction::Move(index, 1));
                            }
                            if kit::icon_action(ui, "上移", "arrow_left", index > 0, false).clicked() {
                                self.block_action = Some(BlockAction::Move(index, -1));
                            }
                        });
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = t.space_4;
                        if kit::button(ui, "只看这个", kit::Button::Small).clicked() {
                            self.block_action = Some(BlockAction::Show(index));
                        }
                        if kit::button(ui, "加入已选", kit::Button::Small).clicked() {
                            self.block_action = Some(BlockAction::Add(index));
                        }
                        if kit::button(ui, "看到这一步", kit::Button::Small).clicked() {
                            self.block_action = Some(BlockAction::Step(index));
                        }
                        if kit::button(ui, "改名", kit::Button::Small).clicked() {
                            self.block_rename = match self.block_rename.take() {
                                Some((at, _)) if at == index => None,
                                _ => Some((index, block.name.clone())),
                            };
                        }
                    });
                    if self.block_rename.as_ref().is_some_and(|(at, _)| *at == index)
                        && let Some((_, mut name)) = self.block_rename.take()
                    {
                        ui.horizontal(|ui| {
                            let edit = ui.add(egui::TextEdit::singleline(&mut name).desired_width(140.0));
                            let enter = edit.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
                            if kit::button(ui, "保存名称", kit::Button::Small).clicked() || enter {
                                if !name.trim().is_empty() {
                                    self.block_action = Some(BlockAction::Rename(index, name));
                                }
                            } else {
                                self.block_rename = Some((index, name));
                            }
                        });
                    }
                });
            }
            ui.add_space(t.space_4);
        });
        changed
    }

    fn total(&mut self, row: &ViewerMaterial) -> (usize, usize) {
        *self.totals.entry(row.bom_row).or_insert_with(|| {
            let paths = occurrences(row);
            (paths.len(), position_roots(paths).len())
        })
    }

    fn position_count(&self, row: &ViewerMaterial) -> String {
        let paths = self.selection.get(&row.bom_row).map(Vec::as_slice).unwrap_or_default();
        let (selected, total) = position_counts(row, paths);
        match total {
            Some(n) if selected < n => format!("{selected}/{n} 处"),
            _ => format!("{selected} 处"),
        }
    }

    fn reveal_row(&mut self, rows: &[ViewerMaterial], key: u32) {
        let Some(row) = rows.iter().find(|row| row.bom_row == key) else { return };
        if !self.results.listed(Filter::All).iter().any(|&index| rows[index].bom_row == key) {
            self.clear_query(rows);
        }
        if !self.filter.includes(row.state) || self.filter == Filter::Selected && !self.selection.contains_key(&key) {
            self.filter = Filter::All;
        }
        if let Some(index) = rows.iter().position(|row| row.bom_row == key) {
            let head = self.fold.head.get(index).copied().unwrap_or(index);
            self.expanded.insert(rows[head].bom_row);
        }
    }

    fn clear_query(&mut self, rows: &[ViewerMaterial]) {
        if !self.query.is_empty() {
            self.query.clear();
            self.update_search(rows);
        }
    }

    fn remove_row(&mut self, key: u32) -> bool {
        if !self.selection.contains_key(&key) {
            return false;
        }
        self.push_history();
        self.selection.remove(&key);
        self.refresh_selection(None);
        true
    }

    fn selected_changed(&mut self, key: u32) {
        self.active = Some(key);
        self.refresh_selection(Some(key));
    }

    fn refresh_selection(&mut self, reveal: Option<u32>) {
        self.extra_paths.take();
        self.selected_indices.take();
        self.results.sync_selected(&self.selection);
        self.reveal_selected = reveal.map(Reveal::Row);
        self.locate_cursor.retain(|key, path| self.selection.get(key).is_some_and(|v| v.contains(path)));
        self.combo_expanded.retain(|key| self.selection.contains_key(key));
        self.selected_paths = self.selected().values().flatten().chain(self.extra_selection.names.keys()).cloned().collect();
        self.selected_positions = position_roots(self.selected_paths.iter().map(String::as_str)).len();
        self.set_position(None);
    }

    fn listed<'a>(&'a self, rows: &'a [ViewerMaterial]) -> impl Iterator<Item = &'a ViewerMaterial> {
        self.results.listed(self.filter).iter().map(move |&index| &rows[index])
    }

    fn filters(&mut self, ui: &mut Ui) -> bool {
        let choices = Filter::OPTIONS.map(|filter| {
            let label = match filter {
                Filter::All => "全部",
                Filter::Selected => solidcraft_ui_egui::tr!("viewer.place.staged"),
                Filter::Matched => state_label(BomMatchState::Matched),
                Filter::Review => state_label(BomMatchState::NeedsReview),
                Filter::Missing => state_label(BomMatchState::NotFound),
            };
            format!("{label} {}", self.results.listed(filter).len())
        });
        let mut at = self.filter as usize;
        let labels = choices.each_ref().map(String::as_str);
        let changed = ui
            .push_id("bom-status-filter", |ui| {
                kit::segmented(ui, &mut at, &labels, kit::Segments { small: true, compact: true, proportional: true, ..Default::default() })
            })
            .inner;
        self.filter = Filter::OPTIONS[at];
        if changed {
            self.active = None
        }
        changed
    }

    /// 去重后的选中实例完整 ID。空集表示整机。
    pub fn paths(&self) -> BTreeSet<String> {
        self.selected_paths.clone()
    }

    /// A module records physical paths, not their possibly ambiguous BOM owner.
    pub(crate) fn path_hits(&self, rows: &[ViewerMaterial], paths: &[String]) -> Vec<BoxHit> {
        paths
            .iter()
            .map(|path| {
                let mut keys = rows_of(rows, path);
                if keys.len() > 1 {
                    let assigned = keys
                        .iter()
                        .copied()
                        .filter(|key| self.selection.get(key).is_some_and(|ids| ids.iter().any(|id| within(path, id))))
                        .collect::<Vec<_>>();
                    if assigned.len() == 1 {
                        keys = assigned
                    }
                }
                let name = self
                    .extra_selection
                    .names
                    .get(path)
                    .map(String::as_str)
                    .or_else(|| path.rsplit('/').next()?.parse().ok().and_then(|id| self.name_of(id)))
                    .or_else(|| path.strip_prefix("body:"))
                    .unwrap_or(path);
                BoxHit { path: path.clone(), rows: keys, name: name.to_owned() }
            })
            .collect()
    }

    pub fn selection_shown(&mut self) {
        if !self.counting() {
            self.presented.clone_from(&self.selection);
            self.presented_extra.clone_from(&self.extra_selection.names);
        }
    }

    pub fn restore_shown(&mut self) {
        self.counter = None;
        self.selection = self.presented.clone();
        self.extra_selection.names = self.presented_extra.clone();
        self.refresh_selection(None);
        self.request = None;
    }

    /// A name for a picture of what is shown: its only row's, else how many kinds there are.
    pub fn picture_name(&self, rows: &[ViewerMaterial], assembly: &str) -> String {
        let mut selected = rows.iter().filter(|row| self.selection.contains_key(&row.bom_row));
        let name = match (selected.next(), self.selection.len()) {
            (None, _) => assembly.to_owned(),
            (Some(row), 1) => format!("{} {}", title(row), row.name),
            (Some(_), count) => format!("{assembly} {count} 种"),
        };
        name.trim().chars().map(|ch| if r#"<>:"/\|?*"#.contains(ch) || ch.is_control() { '_' } else { ch }).collect()
    }

    /// The menu of the part at `path`: a group for each row that lists it.
    pub fn part_menu(&self, rows: &[ViewerMaterial], path: &str) -> Vec<kit::Item> {
        let lit = rows_of(rows, path);
        if lit.is_empty() && !path.is_empty() {
            let selected = self.extra_selection().contains(path);
            return vec![
                kit::Item::action("extra.only", "仅看此处", "isolate"),
                kit::Item::action("extra.toggle", if selected { "移出组合" } else { "加入组合" }, if selected { "eye_off" } else { "eye" }),
                kit::Item::sep(),
            ];
        }
        let mut items = Vec::new();
        for row in rows.iter().filter(|row| lit.contains(&row.bom_row)) {
            let Some(id) = placement(row, path) else { continue };
            if lit.len() > 1 {
                let number = solidcraft_ui_egui::tr!("viewer.place.rows_title", row = &row.bom_row.to_string());
                items.push(kit::Item::heading(&format!("{number} · {} · {}", title(row), row.part_no)));
            }
            let action = |verb: &str, label: &str, icon: &str| kit::Item::action(&format!("{verb}:{}", row.bom_row), label, icon);
            items.push(action("only", "仅看此处", "isolate"));
            let paths = occurrences(row);
            if paths.len() > 1 {
                let total = position_roots(paths).len();
                items.push(action("kind", &format!("仅看这种零件 · {total} 处"), "isolate"));
                if let Some(n) = self.siblings(row, path) {
                    items.push(action("siblings", &format!("选本装配同料 · {n} 处"), "layers"));
                }
                items.push(action("count", "从此处点选计数", "list"));
            }
            let shown = self.selection.get(&row.bom_row).is_some_and(|paths| paths.iter().any(|own| own == id));
            items.push(if shown { action("toggle", "移出组合", "eye_off") } else { action("toggle", "加入组合", "eye") });
            items.push(action("appearance", "配色与标注…", "palette"));
            items.push(action("copy", if row.drawing_no.is_some() { "复制图号" } else { "复制名称" }, "copy"));
            items.push(kit::Item::sep());
        }
        items
    }

    /// Run a [`Self::part_menu`] item; whether the selection changed, and any text to copy.
    pub fn run_part_menu(&mut self, rows: &[ViewerMaterial], path: &str, id: &str) -> (bool, Option<String>) {
        if matches!(id, "extra.only" | "extra.toggle") && !path.is_empty() && rows_of(rows, path).is_empty() {
            if id == "extra.toggle" && self.extra_selection().contains(path) {
                return (self.remove_extra(path), None);
            }
            self.push_history();
            let mut extra = if id == "extra.only" {
                self.selection.clear();
                self.request = Some(ViewRequest::Only);
                BTreeSet::new()
            } else {
                self.extra_selection().clone()
            };
            extra.insert(path.to_owned());
            self.set_extra_selection(extra);
            return (true, None);
        }
        let Some((verb, row)) = id.split_once(':').and_then(|(verb, row)| Some((verb, row.parse::<u32>().ok()?))) else { return (false, None) };
        let Some(row) = rows.iter().find(|own| own.bom_row == row) else { return (false, None) };
        if verb != "copy" && !selectable(row) {
            return (false, None);
        }
        let Some(own) = placement(row, path) else { return (false, None) };
        match verb {
            "only" => (self.only(row, own), None),
            "appearance" => {
                let checked = self.selection.get(&row.bom_row).is_some_and(|v| v.iter().any(|s| s == own));
                (!checked && self.toggle_instance(row, own), None)
            }
            "kind" => {
                self.push_history();
                self.selection.clear();
                self.extra_selection.names.clear();
                self.counter = None;
                self.count_search = None;
                self.palette.editor = None;
                self.request = Some(ViewRequest::Only);
                self.selection.insert(row.bom_row, occurrences(row).into_iter().map(str::to_owned).collect());
                self.selected_changed(row.bom_row);
                (true, None)
            }
            "toggle" => (self.toggle_instance(row, own), None),
            "siblings" => (self.choose_siblings(row, path), None),
            "count" => (self.start_count(row, Some(own)), None),
            "copy" => (false, Some(title(row).to_owned())),
            _ => (false, None),
        }
    }

    /// 每个选中的待复核 BOM 行一条。
    pub fn warnings(&self, rows: &[ViewerMaterial]) -> Vec<String> {
        self.selected_rows(rows)
            .into_iter()
            .filter(|row| row.state == BomMatchState::NeedsReview)
            .map(|row| {
                let (selected, total) = position_counts(row, &self.selection[&row.bom_row]);
                let count = total.map_or_else(|| selected.to_string(), |n| format!("{selected}/{n}"));
                let text = format!(
                    "{} {} · 已选 {count} 个候选位置，用量 {} · {}",
                    title(row),
                    row.name,
                    quantity(row.qty_product.as_ref()),
                    differences(row),
                );
                text.split_whitespace().collect::<Vec<_>>().join(" ")
            })
            .collect()
    }

    /// 恢复整机，保留搜索词和展开状态。
    pub fn clear(&mut self) {
        if self.has_selection() {
            self.push_history();
        }
        self.restore_selection(BTreeMap::new());
        self.counter = None;
        self.count_search = None;
        self.palette.editor = None;
    }

    fn update_search(&mut self, rows: &[ViewerMaterial]) {
        if self.index.len() != rows.len() {
            self.index = rows.iter().map(|row| self.index_row(row)).collect();
        }
        self.fold = Fold::of(rows);
        self.results = Results::new(rows, &self.index, &self.query);
        self.positions = None;
        self.results.sync_selected(&self.selection);
        if !self.query.trim().is_empty() {
            self.active = match self.results.listed(self.filter) {
                [index] => Some(rows[*index].bom_row),
                _ => None,
            }
        }
    }

    /// The top-level rows listed under the current filter and search, in listed order.
    fn listed_heads(&self) -> Vec<usize> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for &index in self.results.listed(self.filter) {
            let head = self.fold.head.get(index).copied().unwrap_or(index);
            if seen.insert(head) {
                out.push(head);
            }
        }
        out
    }

    /// 搜索只剩一行，且图号或料号完全一致时选中整行。选择没变时返回 false。
    pub fn select_exact(&mut self, rows: &[ViewerMaterial], query: &str) -> bool {
        query.clone_into(&mut self.query);
        self.update_search(rows);
        self.select_result(rows)
    }

    fn select_result(&mut self, rows: &[ViewerMaterial]) -> bool {
        let &[index] = self.results.listed(self.filter) else { return false };
        let row = &rows[index];
        self.index[index].is_exact(&self.results.joined) && !self.selection.contains_key(&row.bom_row) && self.toggle_row(row)
    }

    fn material(&mut self, ui: &mut Ui, rows: &[ViewerMaterial], row: &ViewerMaterial, lit: bool, hits: Highlights) -> bool {
        let t = Tokens::get();
        let (path_count, roots) = self.total(row);
        let (checked_paths, shown_paths) = self.shown_count(row, path_count);
        let available = selectable(row);
        let open = self.expanded.contains(&row.bom_row);
        let label = title(row);
        let subtitle = subtitle(row);
        let status = if self.bom { state_label(row.state) } else { "" };
        let count = match &row.qty_product {
            _ if row.state == BomMatchState::NotFound && !subtitle.is_empty() => status.to_owned(),
            None if !self.bom => drawing_positions(roots, path_count),
            other => quantity(other.as_ref()),
        };
        let count =
            if shown_paths != path_count || checked_paths > 0 && roots == path_count { format!("{checked_paths}/{shown_paths} 处") } else { count };
        let review = (row.state == BomMatchState::NeedsReview).then(|| kit::StatusTip {
            head: state_label(row.state).to_owned(),
            warning: Some(differences(row)),
            ..Default::default()
        });
        let mut checked = checked_paths > 0 && checked_paths == shown_paths;
        let mut toggle = false;
        let mut inset = 0.0;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = t.space_2;
            let line = egui::vec2(t.control_height, kit::TREE_ROW_HEIGHT);
            ui.allocate_ui_with_layout(line, Layout::left_to_right(Align::Center), |ui| {
                if !available {
                    ui.disable();
                }
                let check = checkbox_indeterminate(ui, "", &mut checked, checked_paths > 0 && checked_paths < shown_paths);
                solidcraft_ui_egui::scenario::publish_target(&format!("bom-check:{}", row.bom_row), check.rect);
                check.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, available, checked, label));
                toggle = check.changed();
            });
            let id = ui.make_persistent_id(("material", row.bom_row));
            let entry = kit::Row {
                label,
                handle: Some(&format!("bom-line:{}", row.bom_row)),
                name: true,
                subtitle: if subtitle.is_empty() { status } else { &subtitle },
                count: &count,
                secondary: if subtitle.is_empty() || review.is_some() || !available { "" } else { status },
                fold: Some(open),
                selected: checked_paths > 0,
                colour_bar: self.bom.then_some(match row.state {
                    BomMatchState::Matched | BomMatchState::Confirmed => t.form_success,
                    BomMatchState::NeedsReview => t.warning,
                    BomMatchState::NotFound => t.form_error,
                }),
                swatch: if checked_paths > 0 { self.palette.swatch(row.bom_row) } else { None },
                mark: if lit || self.split && self.active == Some(row.bom_row) { kit::Mark::Here } else { kit::Mark::None },
                status: review.as_ref().map(|_| kit::Status::Warning),
                status_tip: review.as_ref(),
                emphasis: hits.label.clone(),
                subtitle_emphasis: hits.subtitle.clone(),
                ..Default::default()
            };
            let review_label = match row.state {
                BomMatchState::NeedsReview if available => Some("确认匹配"),
                BomMatchState::Confirmed => Some("退回复核"),
                BomMatchState::NotFound => Some("3D 指定零件"),
                _ => None,
            }
            .filter(|_| self.bom);
            let response = if let Some(action) = review_label {
                let height = material_height(ui, true);
                let width = ui.painter().layout_no_wrap(action.to_owned(), egui::FontId::proportional(t.font_button), t.text).size().x + t.space_16;
                let left = (ui.available_width() - width - t.space_4).max(1.0);
                let cell =
                    ui.allocate_ui_with_layout(egui::vec2(left, height), Layout::top_down(Align::Min), |ui| kit::tree_row(ui, id, &entry)).inner;
                let button = ui
                    .allocate_ui_with_layout(egui::vec2(width, height), Layout::left_to_right(Align::Center), |ui| {
                        kit::button(ui, action, kit::Button::Small)
                    })
                    .inner;
                if button.backing_on_hover_text(format!("第 {} 行 · {action}", row.bom_row)).clicked() {
                    match row.state {
                        BomMatchState::NeedsReview => self.review = Some(ReviewAction::ConfirmRow(row.bom_row)),
                        BomMatchState::Confirmed => self.review = Some(ReviewAction::WithdrawRow(row.bom_row)),
                        BomMatchState::NotFound => self.request = Some(ViewRequest::Claim(row.bom_row)),
                        BomMatchState::Matched => {}
                    }
                }
                cell
            } else {
                kit::tree_row(ui, id, &entry)
            };
            if response.clicked || response.fold || toggle {
                self.active = Some(row.bom_row);
            }
            if response.fold || response.clicked && !self.split {
                if !self.expanded.remove(&row.bom_row) {
                    self.expanded.insert(row.bom_row);
                }
                ui.ctx().request_repaint();
            }
            inset = response.label_rect.map_or(t.space_24 * 2.0, |rect| rect.left() - ui.min_rect().left());
        });
        let mut changed = toggle && self.toggle_shown(row);
        let expanded = self.expanded.contains(&row.bom_row);
        if expanded && self.bom {
            let mut identity = label.to_owned();
            for value in [row.part_no.as_str(), &row.name] {
                if !value.is_empty() && value != label {
                    identity.push_str(" · ");
                    identity.push_str(value);
                }
            }
            detail(ui, inset, &identity, hits.label.clone());
        }
        if (expanded || hits.show_specification())
            && let Some(value) = filled(row.specification.as_deref())
        {
            detail(ui, inset, value, hits.specification);
        }
        if expanded {
            if self.bom {
                let total = drawing_positions(roots, path_count);
                let selected = position_roots(self.selection.get(&row.bom_row).into_iter().flatten().map(String::as_str)).len();
                detail(ui, inset, &format!("清单 {} · {total} · 已选 {selected} 处", quantity(row.qty_product.as_ref())), None);
            }
            if let Some(reason) = review.and_then(|tip| tip.warning) {
                detail(ui, inset, &format!("{}：{reason}", state_label(row.state)), None);
            }
            if available {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = t.space_4;
                    ui.add_space(t.space_16);
                    if !self.split && kit::compact_icon_label_button(ui, solidcraft_ui_egui::tr!("viewer.place.title"), "layers", true).clicked() {
                        self.active = Some(row.bom_row);
                        self.compact_inspector = true;
                    }
                    if path_count > 1 && kit::compact_icon_label_button(ui, "点选计数", "list", true).clicked() {
                        changed |= self.start_count(row, None);
                    }
                    if kit::compact_icon_label_button(ui, "配色与标注", "palette", self.selection.contains_key(&row.bom_row)).clicked() {
                        self.palette.editor = Some(row.bom_row);
                    }
                });
                changed |= self.instances(ui, row, roots);
            }
        }
        if expanded && self.bom {
            changed |= self.chain_details(ui, rows, row.bom_row);
        }
        changed
    }

    /// Under an expanded top-level row: the other rows of the same part, as their own list lines.
    fn chain_details(&mut self, ui: &mut Ui, rows: &[ViewerMaterial], head: u32) -> bool {
        let Some(head_index) = rows.iter().position(|row| row.bom_row == head).filter(|&i| self.fold.head[i] == i) else { return false };
        let kids: Vec<usize> = self.fold.kids(head_index).collect();
        if kids.is_empty() {
            return false;
        }
        let t = Tokens::get();
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.add_space(t.space_24 + t.space_8);
            kit::text(ui, &format!("同一零件的 {} 行", kids.len() + 1), kit::Text::Note("chain-head"));
        });
        for i in kids {
            let row = &rows[i];
            let number = if row.sequence.is_empty() { row.bom_row.to_string() } else { row.sequence.clone() };
            let text = if row.name.is_empty() { row.part_no.clone() } else { row.name.clone() };
            let available = selectable(row);
            let all = occurrences(row);
            let (chosen, shown) = self.shown_count(row, all.len());
            let mut checked = chosen > 0 && chosen == shown;
            let mixed = chosen > 0 && chosen < shown;
            ui.horizontal(|ui| {
                ui.add_space(t.space_24 + t.space_8);
                ui.spacing_mut().item_spacing.x = t.space_4;
                ui.add_enabled_ui(available, |ui| {
                    let check = checkbox_indeterminate(ui, &format!("{number} {text}"), &mut checked, mixed);
                    if check.changed() {
                        self.active = Some(row.bom_row);
                        changed |= self.toggle_shown(row);
                    }
                });
                let (badge, tone) = match row.state {
                    BomMatchState::NeedsReview => ("待复核", kit::SettingsBadgeTone::Warning),
                    BomMatchState::NotFound => ("图上未找到", kit::SettingsBadgeTone::Warning),
                    BomMatchState::Confirmed => ("已确认", kit::SettingsBadgeTone::Success),
                    BomMatchState::Matched => ("已匹配", kit::SettingsBadgeTone::Neutral),
                };
                kit::settings_state_badge(ui, badge, tone);
                let action = match row.state {
                    BomMatchState::NeedsReview if available => Some("确认匹配"),
                    BomMatchState::Confirmed => Some("退回复核"),
                    BomMatchState::NotFound => Some("3D 指定零件"),
                    _ => None,
                };
                if let Some(action) = action
                    && kit::button(ui, action, kit::Button::Small).clicked()
                {
                    match row.state {
                        BomMatchState::NeedsReview => self.review = Some(ReviewAction::ConfirmRow(row.bom_row)),
                        BomMatchState::Confirmed => self.review = Some(ReviewAction::WithdrawRow(row.bom_row)),
                        BomMatchState::NotFound => self.request = Some(ViewRequest::Claim(row.bom_row)),
                        BomMatchState::Matched => {}
                    }
                }
            });
        }
        changed
    }

    fn can_focus(&self, path: &str) -> bool {
        self.selected_paths.is_empty()
            || self.selected_paths.contains(path)
            || path.match_indices('/').any(|(end, _)| self.selected_paths.contains(&path[..end]))
    }

    fn instances(&mut self, ui: &mut Ui, row: &ViewerMaterial, roots: usize) -> bool {
        let t = Tokens::get();
        let entries: Vec<_> = placements(row).collect();
        let current = self.position.as_deref().and_then(|path| placement(row, path));
        let mut active = entries.iter().position(|&(id, _)| Some(id) == current);
        if entries.len() > 1 {
            let visible: Vec<_> = entries.iter().enumerate().filter_map(|(i, &(id, _))| self.can_focus(id).then_some(i)).collect();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = t.space_4;
                ui.add_space(t.space_16);
                let step =
                    |ui: &mut Ui, label: &str| ui.add_enabled_ui(visible.len() > 1, |ui| kit::button(ui, label, kit::Button::Small)).inner.clicked();
                let previous = step(ui, "上一处");
                let next = step(ui, "下一处");
                if previous || next {
                    let i = adjacent(&visible, active, next);
                    self.locate(entries[i].0);
                    active = Some(i);
                }
                let label = active.map_or_else(|| drawing_positions(roots, entries.len()), |i| format!("位置 {}/{}", i + 1, entries.len()));
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                kit::text(ui, &label, kit::Text::Inline);
            });
        }
        let mut changed = false;
        let height = ui.spacing().interact_size.y.max(t.control_height);
        let mut area = ScrollArea::vertical().id_salt("instances").max_height(INSTANCE_LIST_HEIGHT).auto_shrink([false, true]);
        if let Some(index) = active
            && self.scroll_position
        {
            let y = index as f32 * (height + ui.spacing().item_spacing.y);
            area = area.vertical_scroll_offset((y - (INSTANCE_LIST_HEIGHT - height) * 0.5).max(0.0));
            self.scroll_position = false;
        }
        area.show_rows(ui, height, entries.len(), |ui, range| {
            for i in range {
                let (id, component) = entries[i];
                ui.push_id(id, |ui| changed |= self.instance(ui, row, component, i + 1, id, active == Some(i)));
            }
        });
        changed
    }

    fn instance(&mut self, ui: &mut Ui, row: &ViewerMaterial, component: &str, number: usize, id: &str, active: bool) -> bool {
        let t = Tokens::get();
        let mut changed = false;
        let mut checked = self.selection.get(&row.bom_row).is_some_and(|paths| paths.iter().any(|path| path == id));
        ui.horizontal(|ui| {
            ui.set_min_height(t.control_height);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
            ui.spacing_mut().item_spacing.x = t.space_4;
            ui.add_space(t.space_16);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kit::button(ui, solidcraft_ui_egui::tr!("viewer.place.only"), kit::Button::Small).clicked() {
                    changed |= self.keep_at(row, id);
                }
                let style = if active { kit::Button::SmallSelected } else { kit::Button::Small };
                if ui.add_enabled_ui(self.can_focus(id), |ui| kit::button(ui, "定位", style)).inner.clicked() {
                    self.locate(id);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if kit::checkbox(ui, &format!("位置 {number} · {component}"), &mut checked).changed() {
                        changed |= self.toggle_instance(row, id);
                    }
                });
            });
        });
        changed
    }

    pub(crate) fn toggle_row(&mut self, row: &ViewerMaterial) -> bool {
        if !selectable(row) {
            return false;
        }
        let all = occurrences(row);
        let selected = self.selection.get(&row.bom_row).map_or(0, Vec::len);
        if selected == all.len() {
            return self.remove_row(row.bom_row);
        }
        self.push_history();
        let paths = all.into_iter().map(str::to_owned).collect();
        self.selection.insert(row.bom_row, paths);
        self.selected_changed(row.bom_row);
        true
    }

    fn toggle_instance(&mut self, row: &ViewerMaterial, id: &str) -> bool {
        let all = occurrences(row);
        if !selectable(row) || !all.contains(&id) {
            return false;
        }
        self.push_history();
        let previous = self.selection.remove(&row.bom_row).unwrap_or_default();
        let was_selected = previous.iter().any(|path| path == id);
        let next: Vec<String> = all
            .into_iter()
            .filter(|path| {
                let kept = previous.iter().any(|selected| selected == path);
                if was_selected {
                    // 父装配还选着的话，会把刚取消的子件重新带回画面。
                    kept && !within(path, id) && !within(id, path)
                } else {
                    kept || within(path, id)
                }
            })
            .map(str::to_owned)
            .collect();
        let reveal = !next.is_empty();
        if reveal {
            self.selection.insert(row.bom_row, next);
        }
        self.refresh_selection(reveal.then_some(row.bom_row));
        true
    }

    pub(crate) fn only(&mut self, row: &ViewerMaterial, id: &str) -> bool {
        let all = occurrences(row);
        if !selectable(row) || !all.contains(&id) {
            return false;
        }
        self.request = Some(ViewRequest::Only);
        let paths: Vec<String> = all.into_iter().filter(|path| within(path, id)).map(str::to_owned).collect();
        let next = BTreeMap::from([(row.bom_row, paths)]);
        let changed = next != self.selection || !self.extra_selection.names.is_empty();
        if changed {
            self.push_history();
        }
        self.selection = next;
        self.extra_selection.names.clear();
        self.selected_changed(row.bom_row);
        changed
    }
}

fn pinned_layout(
    available: f32,
    header: f32,
    row_height: f32,
    item_count: usize,
    collapsed: bool,
    preferred: Option<f32>,
    min_catalogue: f32,
) -> (f32, f32, f32) {
    if collapsed || item_count == 0 {
        return (0.0, 0.0, 0.0);
    }
    let max_cap = (available * 0.72).min(available - SPLITTER_HEIGHT - header - min_catalogue).max(0.0);
    let default_cap = (row_height * item_count.min(4) as f32 + 4.0).min(max_cap);
    let min_cap = (row_height + 4.0).min(max_cap);
    let cap = preferred.map_or(default_cap, |height| height.clamp(min_cap, max_cap));
    (cap, min_cap, max_cap)
}

fn adjacent(visible: &[usize], current: Option<usize>, next: bool) -> usize {
    let at = visible.iter().position(|&i| Some(i) == current);
    let count = visible.len();
    let index = if next { at.map_or(0, |i| (i + 1) % count) } else { (at.unwrap_or(0) + count - 1) % count };
    visible[index]
}

fn material_height(ui: &Ui, bom: bool) -> f32 {
    let t = Tokens::get();
    let subtitle = if bom { t.font_small + t.space_4 } else { 0.0 };
    (kit::TREE_ROW_HEIGHT + subtitle).max(ui.spacing().interact_size.y)
}

fn detail(ui: &mut Ui, inset: f32, value: &str, hit: Option<Range<usize>>) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(inset);
        if let Some(span) = hit {
            let t = Tokens::get();
            let normal = egui::TextFormat::simple(egui::FontId::proportional(t.font_small), t.text_dim);
            let strong = egui::TextFormat::simple(kit::type_face::semibold(t.font_small), t.text);
            let mut job = egui::text::LayoutJob::default();
            job.append(&value[..span.start], 0.0, normal.clone());
            job.append(&value[span.clone()], 0.0, strong);
            job.append(&value[span.end..], 0.0, normal);
            ui.add(egui::Label::new(job).wrap());
        } else {
            kit::text(ui, value, kit::Text::Note("specification"));
        }
    });
}

/// Rows of one part fold under their top-level row: the same part's process or alternative rows.
#[derive(Default)]
struct Fold {
    /// For each row, the index in `rows` of the top-level row it hangs under.
    head: Vec<usize>,
}

/// 同一零件的两行：共享候选安装位置，或料号、图号一致。子装配下不同子零件的行不合并。
fn same_part(a: &ViewerMaterial, b: &ViewerMaterial) -> bool {
    fn paths(row: &ViewerMaterial) -> BTreeSet<&str> {
        row.candidates.iter().flat_map(|group| &group.occurrences).map(String::as_str).collect()
    }
    fn drawing(row: &ViewerMaterial) -> Option<&str> {
        row.drawing_no.as_deref().map(str::trim).filter(|drawing| !drawing.is_empty())
    }
    !paths(a).is_disjoint(&paths(b)) || (!a.part_no.trim().is_empty() && a.part_no == b.part_no) || (drawing(a).is_some() && drawing(a) == drawing(b))
}

impl Fold {
    fn of(rows: &[ViewerMaterial]) -> Self {
        let by_seq: BTreeMap<&str, usize> =
            rows.iter().enumerate().filter(|(_, row)| !row.sequence.is_empty()).map(|(i, row)| (row.sequence.as_str(), i)).collect();
        let mut head = vec![0; rows.len()];
        for (i, slot) in head.iter_mut().enumerate() {
            let mut cur = i;
            for _ in 0..64 {
                let Some(parent) = rows[cur].parent_sequence.as_deref().and_then(|seq| by_seq.get(seq)) else { break };
                // A parent row may also be an assembly: only the same part hangs under it.
                if *parent == cur || !same_part(&rows[cur], &rows[*parent]) {
                    break;
                }
                cur = *parent;
            }
            *slot = cur;
        }
        Self { head }
    }

    fn kids(&self, head: usize) -> impl Iterator<Item = usize> + '_ {
        self.head.iter().enumerate().filter(move |&(i, h)| *h == head && i != head).map(|(i, _)| i)
    }
}

/// Every BOM row of the same part: its top-level row and the process or alternative rows below it.
pub(crate) fn chain_rows(rows: &[ViewerMaterial], key: u32) -> Vec<u32> {
    let Some(pos) = rows.iter().position(|row| row.bom_row == key) else { return vec![key] };
    let fold = Fold::of(rows);
    let head = fold.head[pos];
    std::iter::once(rows[head].bom_row).chain(fold.kids(head).map(|i| rows[i].bom_row)).collect()
}

/// The BOM rows of the part at `path`, or of the nearest assembly around it that has one.
pub(crate) fn rows_of(rows: &[ViewerMaterial], path: &str) -> Vec<u32> {
    let mut nearest = 0;
    let mut lit = Vec::new();
    for row in rows {
        let Some(own) = placement(row, path) else { continue };
        if own.len() > nearest {
            nearest = own.len();
            lit.clear();
        }
        if own.len() == nearest {
            lit.push(row.bom_row);
        }
    }
    lit
}

/// The row's own placement of the part at `path`: itself, or the nearest assembly around it.
fn placement<'a>(row: &'a ViewerMaterial, path: &str) -> Option<&'a str> {
    row.candidates.iter().flat_map(|group| &group.occurrences).map(String::as_str).filter(|own| within(path, own)).max_by_key(|own| own.len())
}

fn placements(row: &ViewerMaterial) -> impl Iterator<Item = (&str, &str)> {
    let mut seen = BTreeSet::new();
    row.candidates
        .iter()
        .flat_map(|group| group.occurrences.iter().map(move |id| (id.as_str(), group.component.as_str())))
        .filter(move |(path, _)| seen.insert(*path))
}

fn occurrences(row: &ViewerMaterial) -> Vec<&str> {
    placements(row).map(|(path, _)| path).collect()
}

/// Only counts collapse descendants. Selection and visibility keep every candidate path.
pub(super) fn position_roots<'a>(paths: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
    let all: BTreeSet<_> = paths.into_iter().collect();
    all.iter().copied().filter(|path| !path.match_indices('/').any(|(end, _)| all.contains(&path[..end]))).collect()
}

fn position_counts(row: &ViewerMaterial, selected: &[String]) -> (usize, Option<usize>) {
    let chosen = position_roots(selected.iter().map(String::as_str)).len();
    let paths = occurrences(row);
    let total = paths.len();
    // Selecting two children instead of their parent can increase the number of positions.
    (chosen, (position_roots(paths).len() == total).then_some(total))
}

fn selectable(row: &ViewerMaterial) -> bool {
    row.state != BomMatchState::NotFound && row.candidates.iter().any(|group| !group.occurrences.is_empty())
}

/// path 是 ancestor 本身或它的下级。
pub(crate) fn within(path: &str, ancestor: &str) -> bool {
    path.strip_prefix(ancestor).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn filled(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !text.trim().is_empty())
}

fn title(row: &ViewerMaterial) -> &str {
    filled(row.drawing_no.as_deref()).unwrap_or(&row.part_no)
}

fn subtitle(row: &ViewerMaterial) -> String {
    let mut text = row.name.clone();
    let mut append = |value: &str| {
        if value.is_empty() {
            return;
        }
        if !text.is_empty() {
            text.push_str(" · ");
        }
        text.push_str(value);
    };
    if row.state == BomMatchState::NeedsReview {
        append(&short_difference(row));
    }
    if title(row) != row.part_no {
        append(&row.part_no);
    }
    text
}

pub(crate) fn normalize(value: &str) -> String {
    value.chars().flat_map(fold_char).collect()
}

fn fold_char(ch: char) -> impl Iterator<Item = char> {
    std::iter::once(ch)
        .map(|character| match character {
            // 全角 ASCII 转半角。
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(character as u32 - 0xfee0).unwrap_or(character),
            _ => character,
        })
        .flat_map(char::to_lowercase)
        .filter(|character| !character.is_whitespace() && !matches!(character, '.' | '-' | '_' | '\\' | '\u{2010}'..='\u{2015}' | '\u{2212}'))
        .map(|character| match character {
            '×' | '*' => 'x',
            'ø' | '⌀' => 'φ',
            _ => character,
        })
}

struct SearchFields {
    drawing: String,
    part: String,
    description: String,
    name_end: usize,
    positions: Vec<(String, Vec<String>)>,
}

impl SearchFields {
    fn is_exact(&self, query: &str) -> bool {
        !query.is_empty() && (self.drawing == query || self.part == query)
    }
}

fn search_fields(row: &ViewerMaterial) -> SearchFields {
    // Excel stores the name and specification together. Keep the byte boundary for highlighting each field.
    let mut description = normalize(&row.name);
    let name_end = description.len();
    if let Some(specification) = &row.specification {
        description.extend(specification.chars().flat_map(fold_char));
    }
    SearchFields {
        drawing: normalize(row.drawing_no.as_deref().unwrap_or_default()),
        part: normalize(&row.part_no),
        description,
        name_end,
        positions: Vec::new(),
    }
}

struct Query {
    terms: Vec<String>,
    joined: String,
    fragments: Vec<String>,
}

impl Query {
    fn new(input: &str) -> Self {
        let terms: Vec<_> = input.split_whitespace().map(normalize).filter(|term| !term.is_empty()).collect();
        let fragments = if input.contains(['\\', '＼']) {
            input.split(|ch: char| ch.is_whitespace() || matches!(ch, '\\' | '＼')).map(normalize).filter(|term| !term.is_empty()).collect()
        } else {
            Vec::new()
        };
        Self { joined: terms.concat(), terms, fragments }
    }

    fn ranked(&self, index: &[SearchFields], positions: &mut BTreeMap<usize, Vec<String>>) -> Vec<usize> {
        if self.terms.is_empty() {
            return (0..index.len()).collect();
        }
        let mut exact = Vec::new();
        let mut others = Vec::new();
        for (i, fields) in index.iter().enumerate() {
            let values = [&fields.drawing, &fields.part, &fields.description];
            if fields.is_exact(&self.joined) {
                exact.push(i);
            } else {
                let scoped: Vec<_> = self.terms.iter().filter(|term| !values.iter().any(|field| field.contains(term.as_str()))).collect();
                if scoped.is_empty() {
                    others.push(i);
                    continue;
                }
                let found: Vec<_> = fields
                    .positions
                    .iter()
                    .filter(|(id, names)| scoped.iter().all(|term| install::place_match(term, id, names)))
                    .map(|(id, _)| id.clone())
                    .collect();
                if !found.is_empty() {
                    if found.len() != fields.positions.len() {
                        positions.insert(i, found);
                    }
                    others.push(i);
                }
            }
        }
        exact.extend(others);
        exact
    }

    fn highlights(&self, row: &ViewerMaterial, fields: &SearchFields) -> Highlights {
        let (name, specification) = fields.description.split_at(fields.name_end);
        let pasted = !self.fragments.is_empty();
        let terms = if pasted { &self.fragments } else { &self.terms };
        let hit = |text: &str, normalized: &str| emphasis(text, normalized, &self.joined, terms);
        let label = title(row);
        let subtitle = hit(&row.name, name).or_else(|| {
            if label == row.part_no {
                return None;
            }
            let span = hit(&row.part_no, &fields.part)?;
            let offset = subtitle(row).len() - row.part_no.len();
            Some(offset + span.start..offset + span.end)
        });
        Highlights {
            label: hit(label, if label == row.part_no { &fields.part } else { &fields.drawing }),
            subtitle,
            specification: row.specification.as_deref().and_then(|value| hit(value, specification)),
            pasted,
        }
    }
}

impl Results {
    fn new(rows: &[ViewerMaterial], index: &[SearchFields], input: &str) -> Self {
        let query = Query::new(input);
        let mut positions = BTreeMap::new();
        let order = query.ranked(index, &mut positions);
        let mut results = Self::default();
        if !query.terms.is_empty() {
            results.highlights.resize_with(rows.len(), Highlights::default);
        }
        for &i in &order {
            let row = &rows[i];
            if !query.terms.is_empty() {
                let hits = query.highlights(row, &index[i]);
                results.shows_specifications |= hits.show_specification();
                results.highlights[i] = hits;
            }
            for filter in [Filter::Matched, Filter::Review, Filter::Missing] {
                if filter.includes(row.state) {
                    results.groups[filter as usize].push(i);
                }
            }
        }
        results.keys = rows.iter().map(|row| row.bom_row).collect();
        results.positions = positions.into_iter().map(|(index, ids)| (rows[index].bom_row, ids)).collect();
        results.groups[Filter::All as usize] = order;
        results.joined = query.joined;
        results
    }
}

/// The kit highlights a UTF-8 byte range in the original label, before punctuation is removed.
fn emphasis(label: &str, normalized: &str, query: &str, terms: &[String]) -> Option<Range<usize>> {
    let (start, match_len) =
        std::iter::once(query).chain(terms.iter().map(String::as_str)).find_map(|term| normalized.find(term).map(|start| (start, term.len())))?;
    let mut offset = 0;
    let mut first = None;
    for (index, ch) in label.char_indices() {
        let len: usize = fold_char(ch).map(char::len_utf8).sum();
        if len > 0 && offset == start {
            first = Some(index);
        }
        offset += len;
        if offset >= start + match_len {
            return Some(first?..index + ch.len_utf8());
        }
    }
    None
}

/// The count picker has an independent query and consumes the original rows.
fn search<'a>(rows: &'a [ViewerMaterial], input: &str) -> Vec<&'a ViewerMaterial> {
    let query = Query::new(input);
    if query.terms.is_empty() {
        return rows.iter().collect();
    }
    let index: Vec<_> = rows.iter().map(search_fields).collect();
    query.ranked(&index, &mut BTreeMap::new()).into_iter().map(|i| &rows[i]).collect()
}

pub(crate) fn state_label(state: BomMatchState) -> &'static str {
    match state {
        BomMatchState::Matched => "已匹配",
        BomMatchState::Confirmed => "已确认",
        BomMatchState::NeedsReview => "待复核",
        BomMatchState::NotFound => "未找到",
    }
}

fn drawing_positions(roots: usize, paths: usize) -> String {
    if roots == paths { format!("图中 {roots} 处") } else { "多层装配".into() }
}

pub(crate) fn quantity(value: Option<&Quantity>) -> String {
    match value {
        Some(Quantity::Count { value }) => format!("{value} 件"),
        Some(Quantity::Measured { value, unit }) => {
            let rounded = format!("{value:.6}");
            if *value != 0. && matches!(rounded.as_str(), "0.000000" | "-0.000000") {
                format!("{value:e} {unit}")
            } else {
                format!("{} {unit}", rounded.trim_end_matches('0').trim_end_matches('.'))
            }
        }
        Some(Quantity::AsNeeded) => "适量".to_owned(),
        None => "—".to_owned(),
    }
}

/// The difference that matters most, in a few characters, and how many more there are.
fn short_difference(row: &ViewerMaterial) -> String {
    let no_drawing = filled(row.drawing_no.as_deref()).is_none();
    let rank = |field| match field {
        BomDifferenceField::Count => 1,
        BomDifferenceField::DrawingNo => 2,
        BomDifferenceField::Name => 3,
        BomDifferenceField::Specification => 4,
        BomDifferenceField::Revision => 5,
        BomDifferenceField::Contested => 6,
    };
    let Some(first) = row.differences.iter().min_by_key(|difference| rank(difference.field)) else { return differences(row) };
    let sides = || format!("{}≠{}", first.bom.as_deref().unwrap_or("—"), first.model.as_deref().unwrap_or("—"));
    let text = match first.field {
        BomDifferenceField::Count => format!("件数 {}", sides()),
        BomDifferenceField::DrawingNo => {
            let missing = no_drawing || filled(first.bom.as_deref()).is_none() || filled(first.model.as_deref()).is_none();
            let associated = row.candidates.iter().find(|group| Some(group.component.as_str()) == first.model.as_deref());
            let reason = associated
                .or_else(|| if missing && row.candidates.len() == 1 { row.candidates.first() } else { None })
                .and_then(|group| filled(Some(&group.reason)));
            reason.unwrap_or(if missing || associated.is_some() { "图号待核" } else { "图号不同" }).to_owned()
        }
        BomDifferenceField::Name => "名称不同".to_owned(),
        BomDifferenceField::Specification => "规格不同".to_owned(),
        BomDifferenceField::Revision => format!("版次 {}", sides()),
        BomDifferenceField::Contested => "共用零件".to_owned(),
    };
    if row.differences.len() > 1 { format!("{text} +{}", row.differences.len() - 1) } else { text }
}

fn difference_field(field: BomDifferenceField) -> &'static str {
    match field {
        BomDifferenceField::DrawingNo => "图号",
        BomDifferenceField::Revision => "版次",
        BomDifferenceField::Name => "名称",
        BomDifferenceField::Specification => "规格",
        BomDifferenceField::Count => "件数",
        BomDifferenceField::Contested => "共用零件",
    }
}

pub(crate) fn differences(row: &ViewerMaterial) -> String {
    if row.differences.is_empty() {
        let reasons: BTreeSet<&str> = row.candidates.iter().map(|group| group.reason.as_str()).collect();
        return reasons.into_iter().collect::<Vec<_>>().join("，");
    }
    row.differences
        .iter()
        .map(|difference| {
            let field = match difference.field {
                BomDifferenceField::DrawingNo => "图号",
                BomDifferenceField::Revision => "版次",
                BomDifferenceField::Name => "名称",
                BomDifferenceField::Specification => "规格",
                BomDifferenceField::Count => "件数",
                BomDifferenceField::Contested => {
                    return format!("与清单{}对应同一零件", difference.model.as_deref().unwrap_or("其他行"));
                }
            };
            format!("{field} BOM {} / 模型 {}", difference.bom.as_deref().unwrap_or("—"), difference.model.as_deref().unwrap_or("—"),)
        })
        .collect::<Vec<_>>()
        .join("，")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use sop_model::{BomCandidateGroup, BomDifference};

    pub(crate) fn material(bom_row: u32, drawing_no: &str, name: &str, paths: &[&str]) -> ViewerMaterial {
        ViewerMaterial {
            bom_row,
            part_no: format!("P-{bom_row}"),
            drawing_no: Some(drawing_no.to_owned()),
            name: name.to_owned(),
            specification: Some("M3×8".to_owned()),
            qty_product: Some(Quantity::Count { value: 2 }),
            state: BomMatchState::NeedsReview,
            candidates: vec![BomCandidateGroup {
                component: "组件".to_owned(),
                count: paths.len() as u32,
                occurrences: paths.iter().map(|path| (*path).to_owned()).collect(),
                reason: "图号一致".to_owned(),
            }],
            differences: vec![BomDifference { field: BomDifferenceField::Count, bom: Some("2".to_owned()), model: Some("3".to_owned()) }],
            sequence: String::new(),
            parent_sequence: None,
        }
    }

    fn shown(panel: &Panel) -> Vec<String> {
        panel.paths().into_iter().collect()
    }

    #[test]
    fn a_step_without_placements_shows_only_the_single_part_state() {
        let mut panel = Panel::new(false);
        assert!(!panel.begin_count(&[], None));
        assert!(panel.count_search.is_none());
        let mut output = egui::Context::default().run_ui(egui::RawInput::default(), |ui| {
            assert!(!panel.show(ui, &[], None, false, &BlockBook::default()));
        });
        output.textures_delta.clear();
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["单零件"]);
    }

    #[test]
    fn a_rejected_update_rolls_back_to_the_displayed_rows() {
        let rows = [material(1, "A", "支架", &["1"]), material(2, "B", "零件", &["2"])];
        let mut panel = Panel::new(true);
        panel.toggle_row(&rows[0]);
        panel.selection_shown();
        panel.toggle_row(&rows[1]);
        assert_eq!(panel.selected_rows(&rows).len(), 2);
        panel.restore_shown();
        assert_eq!(shown(&panel), ["1"]);
        assert_eq!(panel.selected_rows(&rows).len(), 1);
    }

    #[test]
    fn locating_by_hand_replaces_the_cycle_target_even_after_another_toggle() {
        let row = material(4, "A", "螺母", &["4/6", "4/7", "4/9"]);
        let mut panel = Panel::new(true);
        panel.toggle_row(&row);
        panel.cycle_locate_row(4);
        panel.locate("4/7");
        panel.toggle_instance(&row, "4/9");
        assert_eq!(panel.location_target(None).as_deref(), Some("4/7"));
        assert!(panel.keep_current_instance(&row));
        assert_eq!(shown(&panel), ["4/7"]);
        panel.select_all_row(&row);
        panel.set_position(Some("4/9/3"));
        panel.toggle_instance(&row, "4/6");
        assert!(panel.keep_current_instance(&row));
        assert_eq!(shown(&panel), ["4/9"]);
    }

    #[test]
    fn locate_follows_the_active_row_and_the_visible_pick_has_priority() {
        let mut panel = Panel::new(true);
        let main = material(4, "A", "螺钉", &["2/4", "2/9"]);
        let other = material(2, "B", "垫圈", &["2/7"]);
        panel.toggle_row(&other);
        panel.toggle_row(&main);
        assert_eq!(panel.location_target(None).as_deref(), Some("2/4"));
        panel.set_position(Some("2/9"));
        assert_eq!(panel.active, Some(4));
        assert_eq!(panel.location_target(Some("2/7".into())).as_deref(), Some("2/7"));
        assert_eq!(panel.location_target(Some("2/8".into())).as_deref(), Some("2/9"));
        panel.set_position(Some("2/7"));
        assert_eq!(panel.active, Some(2));
        panel.keep_at(&main, "2/9");
        assert_eq!(shown(&panel), ["2/7", "2/9"]);
    }

    #[test]
    fn a_child_of_a_shared_selected_assembly_never_locates_an_unrelated_row() {
        let mut panel = Panel::new(true);
        for row in [material(1, "A", "预制件", &["4/9"]), material(2, "B", "组件", &["4/9"]), material(3, "C", "紧固件", &["8/1", "8/2"])] {
            panel.toggle_row(&row);
        }
        panel.set_position(Some("4/9/3"));
        assert_eq!(panel.location_target(Some("4/9/3".into())).as_deref(), Some("4/9"));
        assert_eq!(panel.location_target(None).as_deref(), Some("4/9"));
        assert_ne!(panel.location_target(Some("4/90/3".into())).as_deref(), Some("4/9"));
        panel.toggle_row(&material(4, "D", "零件", &["4/9/3"]));
        assert_eq!(panel.location_target(Some("4/9/3/7".into())).as_deref(), Some("4/9/3"));
    }

    #[test]
    fn colour_and_module_actions_keep_the_chosen_owner_and_other_occurrences() {
        let rows = [material(1, "A", "柱", &["1", "2"]), material(2, "B", "柱", &["1", "3"]), material(3, "C", "底座", &["4"])];
        let mut p = Panel::new(true);
        let ambiguous = p.path_hits(&rows, &["1".to_string()]);
        assert_eq!(ambiguous[0].rows, [1, 2]);
        assert!(p.part_menu(&rows, "1").iter().any(|i| i.id == "appearance:2"));
        assert!(p.run_part_menu(&rows, "1", "appearance:2").0);
        assert_eq!(shown(&p), ["1"]);
        assert!(!p.run_part_menu(&rows, "1", "appearance:2").0);
        let add = p.path_hits(&rows, &["1".to_string(), "4".to_string(), "7/9".to_string()]);
        assert_eq!(add[0].rows, [2]);
        assert!(p.apply_box_local(&rows, &add, false, false));
        assert_eq!(p.selected().keys().copied().collect::<Vec<_>>(), [2, 3]);
        p.toggle_instance(&rows[1], "3");
        assert!(p.keep_at(&rows[1], "3"));
        assert_eq!(shown(&p), ["3", "4", "7/9"]);
    }

    #[test]
    fn a_part_menu_takes_the_rows_own_placement() {
        let rows = [material(1, "AB-1", "组件", &["1", "2"]), material(2, "AB-2", "盖板", &["3"])];
        let mut panel = Panel::new(true);
        assert_eq!(panel.run_part_menu(&rows, "2/7", "only:1"), (true, None));
        assert_eq!(shown(&panel), ["2"]);
        assert_eq!(panel.run_part_menu(&rows, "3", "toggle:2"), (true, None));
        assert_eq!(shown(&panel), ["2", "3"]);
        assert_eq!(panel.run_part_menu(&rows, "2/7", "kind:1"), (true, None));
        assert_eq!(shown(&panel), ["1", "2"]);
        assert_eq!(panel.run_part_menu(&rows, "3", "copy:2"), (false, Some("AB-2".into())));
        assert!(panel.part_menu(&rows, "9").iter().any(|item| item.id == "extra.only"));
    }

    #[test]
    fn the_selected_rows_are_listed_whatever_is_searched() {
        let mut rows = vec![material(1, "AB-1", "盖板", &["1"]), material(2, "CD-1", "支架", &["2"])];
        rows[1].state = BomMatchState::NotFound;
        let mut panel = Panel::new(true);
        panel.toggle_row(&rows[0]);
        panel.query = "cd".into();
        panel.update_search(&rows);
        let listed = |panel: &Panel| -> Vec<u32> { panel.listed(&rows).map(|row| row.bom_row).collect() };
        assert_eq!(listed(&panel), [2]);
        let pinned = |panel: &Panel| -> Vec<u32> { panel.selected_rows(&rows).iter().map(|row| row.bom_row).collect() };
        assert_eq!(pinned(&panel), [1]);
        panel.filter = Filter::Review;
        assert!(listed(&panel).is_empty());
        assert_eq!(pinned(&panel), [1]);
        assert_eq!(panel.picture_name(&rows, "整机"), "AB-1 盖板");
    }

    #[test]
    fn removing_a_partial_row_keeps_the_other_selection_and_search() {
        let rows = [material(1, "AB-1", "盖板", &["1", "2"]), material(2, "AB-1", "盖板", &["3"])];
        let mut panel = Panel::new(true);
        panel.toggle_instance(&rows[0], "2");
        panel.toggle_row(&rows[1]);
        panel.query = "没有结果".to_owned();
        panel.filter = Filter::Missing;
        assert_eq!(panel.position_count(&rows[0]), "1/2 处");
        assert_eq!(panel.position_count(&rows[1]), "1 处");
        assert_eq!(panel.selected_rows(&rows).len(), 2);
        assert!(panel.remove_row(1));
        assert_eq!(shown(&panel), ["3"]);
        assert_eq!(panel.warnings(&rows).len(), 1);
        assert_eq!(panel.query, "没有结果");
        assert!(panel.filter == Filter::Missing);
        assert!(panel.remove_row(2));
        assert!(panel.paths().is_empty());
        assert!(panel.selected_rows(&rows).is_empty());
    }

    #[test]
    fn only_the_review_badge_forces_the_selection_open() {
        let rows = [material(1, "AB-1", "盖板", &["1", "2"]), material(2, "BC-2", "螺钉", &["3"])];
        let mut panel = Panel::new(true);
        panel.toggle_row(&rows[0]);
        panel.selected_collapsed = true;
        panel.toggle_row(&rows[1]);
        assert!(panel.selected_collapsed && matches!(panel.reveal_selected, Some(Reveal::Row(2))));
        panel.toggle_instance(&rows[0], "1");
        assert!(panel.selected_collapsed && matches!(panel.reveal_selected, Some(Reveal::Row(1))));
        panel.only(&rows[1], "3");
        assert!(panel.selected_collapsed && matches!(panel.reveal_selected, Some(Reveal::Row(2))));
        panel.show_selected();
        assert!(!panel.selected_collapsed && matches!(panel.reveal_selected, Some(Reveal::Review)));
    }

    #[test]
    fn revealing_a_row_preserves_selection_and_removes_only_blocking_filters() {
        let rows = [material(1, "AB-1", "盖板", &["1"]), material(2, "CD-2", "支架", &["2"])];
        let mut panel = Panel::new(true);
        for row in &rows {
            panel.toggle_row(row);
        }
        panel.query = "支架".into();
        panel.update_search(&rows);
        panel.selected_collapsed = true;
        panel.show_selected();
        assert!(!panel.selected_collapsed);
        assert_eq!(panel.query, "支架");
        panel.filter = Filter::Missing;
        panel.reveal_row(&rows, 2);
        assert_eq!(panel.query, "支架");
        assert!(panel.filter == Filter::All);
        panel.filter = Filter::Review;
        panel.reveal_row(&rows, 1);
        assert!(panel.query.is_empty());
        assert!(panel.filter == Filter::Review);
        assert!(panel.expanded.contains(&1));
        assert_eq!(shown(&panel), ["1", "2"]);
    }

    #[test]
    fn the_short_difference_puts_the_count_first() {
        let mut row = material(1, "AB-1", "盖板", &["1"]);
        assert_eq!(short_difference(&row), "件数 2≠3");
        row.differences.insert(0, BomDifference { field: BomDifferenceField::Revision, bom: None, model: Some("B".into()) });
        assert_eq!(short_difference(&row), "件数 2≠3 +1");
        row.differences.truncate(1);
        assert_eq!(short_difference(&row), "版次 —≠B");
    }

    #[test]
    fn enter_cannot_select_a_match_hidden_by_the_status_filter() {
        let mut row = material(1, "AB-1", "盖板", &["1"]);
        row.state = BomMatchState::Matched;
        let mut panel = Panel::new(true);
        panel.filter = Filter::Review;
        assert!(!panel.select_exact(std::slice::from_ref(&row), "AB_1"));
        assert!(!panel.has_selection());
        panel.filter = Filter::All;
        assert!(panel.select_exact(&[row], "AB_1"));
    }

    #[test]
    fn enter_uses_the_unique_exact_match_in_the_visible_group() {
        let mut rows = [material(1, "AB-1", "盖板", &["1"]), material(2, "AB-1", "支架", &["2"])];
        rows[1].state = BomMatchState::Confirmed;
        let mut panel = Panel::new(true);
        assert!(!panel.select_exact(&rows, "AB_1"));
        panel.filter = Filter::Matched;
        assert!(panel.select_result(&rows));
        assert_eq!(shown(&panel), ["2"]);
        assert!(!panel.select_result(&rows));
        panel.filter = Filter::Review;
        assert!(!panel.select_exact(&rows, "盖板"));
        assert_eq!(shown(&panel), ["2"]);
    }

    #[test]
    fn a_missing_drawing_shows_the_matching_candidates_reason() {
        let mut row = material(1, "", "盖板", &["1"]);
        row.drawing_no = None;
        row.candidates[0].reason = "名称相同".into();
        row.differences = vec![BomDifference { field: BomDifferenceField::DrawingNo, bom: None, model: Some("组件".into()) }];
        assert_eq!(short_difference(&row), "名称相同");
        row.candidates
            .push(BomCandidateGroup { component: "另一个组件".into(), count: 1, occurrences: vec!["2".into()], reason: "尺寸相符".into() });
        row.differences[0].model = Some("另一个组件".into());
        assert_eq!(short_difference(&row), "尺寸相符");
        row.differences.push(BomDifference { field: BomDifferenceField::Count, bom: Some("3".into()), model: Some("2".into()) });
        assert_eq!(short_difference(&row), "件数 3≠2 +1");
        row.differences.truncate(1);
        row.candidates[1].reason.clear();
        assert_eq!(short_difference(&row), "图号待核");
        row.drawing_no = Some("A".into());
        row.differences[0].bom = Some("A".into());
        row.differences[0].model = Some("组件".into());
        assert_eq!(short_difference(&row), "名称相同");
        row.differences[0].model = Some("B".into());
        assert_eq!(short_difference(&row), "图号不同");
    }

    #[test]
    fn measured_quantities_round_to_six_decimals_without_padding() {
        let grams = |value| quantity(Some(&Quantity::Measured { value, unit: "g".into() }));
        assert_eq!(grams(0.1 + 0.2), "0.3 g");
        assert_eq!(grams(1.2345678), "1.234568 g");
        assert_eq!(grams(0.000001), "0.000001 g");
        assert_eq!(grams(0.0000004), "4e-7 g");
        assert_eq!(grams(9.9999999), "10 g");
    }

    #[test]
    fn nested_and_shared_positions_are_counted_per_row_and_once_in_the_summary() {
        let rows = [material(1, "A", "组件", &["1/2/3", "1", "1/4", "1/4"]), material(2, "B", "盖板", &["1/2/3", "1/5", "10/1"])];
        let mut panel = Panel::new(true);
        assert!(panel.toggle_row(&rows[0]));
        assert!(panel.toggle_row(&rows[1]));
        assert_eq!(panel.position_count(&rows[0]), "1 处");
        assert_eq!(panel.position_count(&rows[1]), "3 处");
        assert_eq!(panel.selection_summary(), "已选 2 行 · 2 处");
        assert_eq!(shown(&panel), ["1", "1/2/3", "1/4", "1/5", "10/1"]);
        assert_eq!(position_roots(["1/2/3", "10/1", "1", "1"]), BTreeSet::from(["1", "10/1"]));
        assert!(panel.toggle_row(&rows[0]));
        assert_eq!(panel.selection_summary(), "已选 1 行 · 3 处");
    }

    #[test]
    fn deselecting_a_child_releases_its_parent() {
        let row = material(1, "AB-1", "盖板", &["1", "1/1", "1/2", "10/1"]);
        let mut panel = Panel::default();
        assert!(panel.toggle_row(&row));
        assert!(panel.toggle_instance(&row, "1/1"));
        assert_eq!(shown(&panel), ["1/2", "10/1"]);
        assert!(panel.toggle_instance(&row, "1"));
        assert_eq!(shown(&panel), ["1", "1/1", "1/2", "10/1"]);
    }

    #[test]
    fn a_picked_part_lights_its_nearest_rows() {
        let rows = [material(1, "AB-1", "组件", &["1"]), material(2, "AB-2", "盖板", &["1/2"]), material(3, "AB-2", "盖板", &["1/2", "10"])];
        assert_eq!(rows_of(&rows, "1/2/5"), [2, 3]);
        assert_eq!(rows_of(&rows, "1/20"), [1]);
        assert!(rows_of(&rows, "100").is_empty());
    }

    #[test]
    fn only_reports_a_change_once() {
        let row = material(1, "AB-1", "盖板", &["2/4", "2/5"]);
        let mut panel = Panel::default();
        assert!(panel.only(&row, "2/4"));
        assert!(matches!(panel.request(), Some(ViewRequest::Only)));
        assert!(!panel.only(&row, "2/4"));
        assert!(matches!(panel.request(), Some(ViewRequest::Only)));
        assert_eq!(shown(&panel), ["2/4"]);
    }

    #[test]
    fn stepping_skips_hidden_positions_and_never_changes_the_selection() {
        let row = material(7, "AB-1", "盖板", &["1/2/3", "1/20", "3/9", "1/2/3", "30"]);
        let mut panel = Panel::new(true);
        let selection = BTreeMap::from([(1, vec!["1/2".to_owned()]), (2, vec!["3".to_owned()])]);
        panel.restore_selection(selection.clone());
        let paths = occurrences(&row);
        assert_eq!(paths, ["1/2/3", "1/20", "3/9", "30"]);
        let visible: Vec<_> = paths.iter().enumerate().filter_map(|(i, path)| panel.can_focus(path).then_some(i)).collect();
        assert_eq!(visible, [0, 2]);
        assert_eq!(adjacent(&visible, None, true), 0);
        assert_eq!(adjacent(&visible, Some(0), false), 2);
        assert_eq!(adjacent(&visible, Some(2), true), 0);
        panel.locate(paths[2]);
        assert!(matches!(panel.request(), Some(ViewRequest::Locate(path)) if path == "3/9"));
        assert!(panel.request().is_none());
        assert_eq!(panel.selected(), &selection);
        panel.clear();
        assert!(panel.position.is_none());
        assert!(panel.can_focus("1/20"));
    }

    #[test]
    fn restoring_a_partial_selection_preserves_the_search_and_deduplicates_positions() {
        let rows = [material(7, "AB-1", "盖板", &["1/1", "1/2"]), material(9, "CD-1", "支架", &["1/2", "2"])];
        let mut panel = Panel::new(true);
        panel.toggle_instance(&rows[0], "1/2");
        let saved = panel.selected().clone();
        panel.toggle_row(&rows[1]);
        assert_eq!(panel.selected_paths.len(), 2);
        panel.filter = Filter::Review;
        assert!(!panel.select_exact(&rows, "支架"));
        panel.only(&rows[1], "2");
        panel.restore_selection(saved.clone());
        assert_eq!(panel.selected(), &saved);
        assert!(panel.request().is_none());
        assert_eq!(panel.position_count(&rows[0]), "1/2 处");
        assert_eq!(panel.listed(&rows).map(|row| row.bom_row).collect::<Vec<_>>(), [9]);
        assert!(panel.filter == Filter::Review);
        panel.toggle_instance(&rows[0], "1/2");
        assert!(panel.paths().is_empty());
    }

    #[test]
    fn search_joins_fields_and_puts_exact_first() {
        let rows = [material(1, "AB-1.2-A1", "盖板", &["1"]), material(2, "AB-1.2-A", "盖板", &["2"]), material(3, "CD-1", "支架", &["3"])];
        let mut panel = Panel::new(true);
        let mut order = |query: &str| {
            query.clone_into(&mut panel.query);
            panel.update_search(&rows);
            let listed: Vec<_> = panel.listed(&rows).map(|row| row.bom_row).collect();
            assert_eq!(listed, search(&rows, query).iter().map(|row| row.bom_row).collect::<Vec<_>>());
            listed
        };
        assert_eq!(order("ab12a"), [2, 1]);
        assert_eq!(order("ＡＢ－１．２Ａ"), [2, 1]);
        let hit = |label: &str, query: &str| emphasis(label, &normalize(label), &normalize(query), &[]);
        assert_eq!(hit("盖板 AB-1.2-A", "ab12"), Some(7..13));
        assert_eq!(hit("螺钉 M3×8", "m3*8"), Some(7..12));
        assert_eq!(order("支架 m3*8"), [3]);
        assert_eq!(order("支架 M3X8"), [3]);
        assert!(order("支架 ab12").is_empty());
        assert_eq!(order(""), [1, 2, 3]);
    }

    #[test]
    fn settled_filter_and_highlights_follow_the_query() {
        let mut rows = [
            material(1, "AB-12", "盖板", &["1"]),
            material(2, "AB-1", "盖板", &["2"]),
            material(3, "CD-1", "支架", &["3"]),
            material(4, "AB-13", "盖板", &["4"]),
            material(5, "AB-14", "盖板", &[]),
        ];
        rows[0].state = BomMatchState::Matched;
        rows[1].state = BomMatchState::Confirmed;
        rows[2].state = BomMatchState::Matched;
        rows[4].state = BomMatchState::NotFound;
        let mut panel = Panel::new(true);
        assert!(!panel.select_exact(&rows, "ab1"));
        assert_eq!(Filter::OPTIONS.map(|filter| panel.results.listed(filter).len()), [4, 0, 2, 1, 1]);
        panel.filter = Filter::Matched;
        assert_eq!(panel.listed(&rows).map(|row| row.bom_row).collect::<Vec<_>>(), [2, 1]);
        panel.reveal_row(&rows, 2);
        assert!(panel.filter == Filter::Matched);
        assert!(!panel.select_exact(&rows, "M3*8"));
        assert_eq!(Filter::OPTIONS.map(|filter| panel.results.listed(filter).len()), [5, 0, 3, 1, 1]);
        assert!(panel.results.shows_specifications);
        assert_eq!(panel.results.highlights[2].specification, Some(0..5));
        panel.clear_query(&rows);
        assert!(panel.results.highlights.is_empty());
        assert_eq!(panel.listed(&rows).count(), 3);
    }

    #[test]
    fn difference_text_does_not_mask_a_specification_hit() {
        let row = material(7, "AB-1", "盖板", &["1"]);
        let fields = search_fields(&row);
        let hit = Query::new("3").highlights(&row, &fields);
        assert!(hit.show_specification());
        assert_eq!(hit.specification, Some(1..2));
        let range = Query::new("P7").highlights(&row, &fields).subtitle.unwrap();
        assert_eq!(&subtitle(&row)[range], "P-7");
    }

    #[test]
    fn pasted_excel_descriptions_match_across_name_and_specification() {
        let mut rows = [material(1, "AB-12", "定位_销", &["1"]), material(2, "AB-1", "定位销", &["2"])];
        rows[0].specification = Some("Ø6×20".into());
        rows[1].specification = Some("φ6×25".into());
        let order = |query: &str| -> Vec<u32> { search(&rows, query).iter().map(|row| row.bom_row).collect() };
        assert_eq!(order(r"定位销\⌀6*20"), [1]);
        assert_eq!(order(r"定位_销\Ø6x25"), [2]);
        assert_eq!(order("AB_1"), [2, 1]);
        assert_eq!(order("定位销 φ6 20"), [1]);
        assert!(order(r"支架\φ6×20").is_empty());
        let mut panel = Panel::new(true);
        for input in [r"定位销\⌀6*20", "定位_销＼Ø6x20"] {
            assert!(!panel.select_exact(&rows, input));
            assert_eq!(panel.listed(&rows).map(|row| row.bom_row).collect::<Vec<_>>(), [1]);
            let hit = &panel.results.highlights[0];
            assert_eq!(hit.subtitle, Some(0.."定位_销".len()));
            assert_eq!(hit.specification, Some(0.."Ø6×20".len()));
            assert!(hit.show_specification() && panel.results.shows_specifications);
        }
        let query = Query::new(r"定位销\Ø6x20");
        assert_eq!(emphasis("⌀6×20", &normalize("⌀6×20"), &query.joined, &query.fragments), Some(0.."⌀6×20".len()));
    }

    #[test]
    fn exact_selection_needs_one_available_row() {
        let mut rows = vec![material(1, "AB-1", "盖板", &["1"]), material(2, "AB-12", "盖板", &["2"]), material(3, "CD-1", "支架", &["3"])];
        let mut panel = Panel::default();
        assert!(!panel.select_exact(&rows, "ab1"));
        assert!(!panel.select_exact(&rows, "支架"));
        assert!(panel.select_exact(&rows, "cd 1"));
        assert!(!panel.select_exact(&rows, "cd1"));
        assert_eq!(shown(&panel), ["3"]);

        panel.clear();
        rows[2].state = BomMatchState::NotFound;
        assert!(!panel.select_exact(&rows, "cd1"));
        assert!(panel.paths().is_empty());
        panel.toggle_row(&rows[0]);
        for action in ["kind:3", "only:3", "toggle:3"] {
            assert_eq!(panel.run_part_menu(&rows, "3", action), (false, None));
        }
        assert!(!panel.only(&rows[0], "9"));
        assert_eq!(shown(&panel), ["1"]);
    }

    #[test]
    fn contested_reference_is_a_bom_row() {
        let mut row = material(2, "AB-1", "盖板", &["2/4"]);
        row.differences = vec![BomDifference { field: BomDifferenceField::Contested, bom: None, model: Some("第 3 行".into()) }];
        assert_eq!(differences(&row), "与清单第 3 行对应同一零件");
    }

    #[test]
    fn warnings_cover_only_selected_rows() {
        let rows = [material(1, "AB-1", "盖板", &["1", "2", "3"]), material(2, "CD-1", "支架", &["4"])];
        let mut panel = Panel::default();
        assert!(panel.warnings(&rows).is_empty());
        panel.toggle_instance(&rows[0], "2");
        assert_eq!(panel.warnings(&rows), ["AB-1 盖板 · 已选 1/3 个候选位置，用量 2 件 · 件数 BOM 2 / 模型 3"]);
    }

    #[test]
    fn pinned_selection_budget_fits_two_full_rows_without_clipping() {
        let row_height = 43.0;
        let header = 38.0;
        let (cap, min_cap, max_cap) = pinned_layout(760.0, header, row_height, 2, false, None, 78.0);
        assert!(cap >= row_height * 2.0 + 4.0, "cap {cap} must fit 2 full rows without slicing the second subtitle");
        assert!(min_cap >= row_height && max_cap > cap);
        let (dragged, _, _) = pinned_layout(760.0, header, row_height, 2, false, Some(300.0), 78.0);
        assert_eq!(dragged, 300.0);
        assert_eq!(pinned_layout(760.0, header, row_height, 2, true, Some(300.0), 78.0).0, 0.0);
    }

    #[test]
    fn box_select_supports_local_positions_full_rows_removal_non_bom_and_undo() {
        let rows = [material(1, "AB-1", "盖板", &["1", "2", "3", "4"]), material(2, "CD-1", "支架", &["5", "6", "7"])];
        let mut panel = Panel::new(true);
        let hits = vec![
            BoxHit { path: "2".into(), rows: vec![1], name: "盖板".into() },
            BoxHit { path: "6".into(), rows: vec![2], name: "支架".into() },
            BoxHit { path: "99".into(), rows: Vec::new(), name: "定位销".into() },
        ];
        assert!(panel.apply_box_local(&rows, &hits, true, true));
        assert_eq!(panel.request(), Some(ViewRequest::Only));
        assert_eq!(shown(&panel), ["2", "6", "99"]);
        assert_eq!(panel.selection_summary(), "已选 2 行 + 1 清单外 · 3 处");
        assert!(panel.box_hit_selected(&rows, &hits[0]));
        assert!(panel.box_hit_selected(&rows, &hits[2]));

        assert!(panel.apply_box_rows(&rows, &hits[..2]));
        assert_eq!(shown(&panel), ["1", "2", "3", "4", "5", "6", "7", "99"]);
        assert!(panel.remove_box_hits(&rows, &hits[1..]));
        assert_eq!(shown(&panel), ["1", "2", "3", "4", "5", "7"]);
        assert!(panel.extra_selected().is_empty());
        assert_eq!(panel.selection_summary(), "已选 2 行 · 6 处");

        assert!(panel.undo_selection());
        assert_eq!(shown(&panel), ["1", "2", "3", "4", "5", "6", "7", "99"]);
        assert!(panel.undo_selection());
        assert_eq!(shown(&panel), ["2", "6", "99"]);
        assert!(panel.undo_selection());
        assert!(!panel.has_selection());
    }

    #[test]
    fn cycle_locate_and_keep_current_instance_preserve_other_selected_rows() {
        let rows = [material(1, "AB-1", "盖板", &["1", "2", "3"]), material(2, "CD-1", "支架", &["4", "5"])];
        let mut panel = Panel::new(true);
        panel.toggle_row(&rows[0]);
        panel.toggle_row(&rows[1]);
        panel.cycle_locate_row(1);
        assert_eq!(panel.request(), Some(ViewRequest::Locate("1".into())));
        panel.cycle_locate_row(1);
        assert_eq!(panel.request(), Some(ViewRequest::Locate("2".into())));
        assert!(panel.keep_current_instance(&rows[0]));
        assert_eq!(shown(&panel), ["2", "4", "5"]);
        assert!(panel.select_all_row(&rows[0]));
        assert_eq!(shown(&panel), ["1", "2", "3", "4", "5"]);
    }

    #[test]
    fn unlisted_parts_share_box_selection_history_and_the_same_menu_as_bom_items() {
        let rows = [material(11, "A", "盖板", &["2", "3"])];
        let mut panel = Panel::new(true);
        panel.names.insert(9, "销".into());
        assert!(panel.part_menu(&rows, "2").iter().any(|item| item.id == "toggle:11"));
        assert!(panel.run_part_menu(&rows, "1/9", "extra.only").0);
        assert_eq!(panel.request(), Some(ViewRequest::Only));
        assert_eq!(panel.extra_selected()["1/9"], "销");
        assert!(panel.run_part_menu(&rows, "2", "toggle:11").0);
        assert_eq!(shown(&panel), ["1/9", "2"]);
        assert!(panel.run_part_menu(&rows, "1/9", "extra.toggle").0);
        assert_eq!(shown(&panel), ["2"]);
        assert!(panel.undo_selection());
        assert_eq!(shown(&panel), ["1/9", "2"]);
        assert!(!panel.run_part_menu(&rows, "2", "extra.toggle").0);
        panel.selection_shown();
        panel.clear();
        assert!(panel.extra_selection().is_empty());
        panel.restore_shown();
        assert_eq!(panel.extra_selection(), &BTreeSet::from(["1/9".into()]));
        let mut other = Panel::new(true);
        other.names.clone_from(&panel.names);
        other.set_extra_selection(panel.extra_selection().clone());
        assert_eq!(other.extra_selected(), panel.extra_selected());
        assert_eq!(shown(&other), ["1/9"]);
    }

    #[test]
    fn review_actions_are_clickable_without_changing_the_checkbox() {
        let mut rows = [material(4, "A", "盖板", &["1"]), material(9, "B", "外壳", &["2"]), material(12, "C", "销", &[])];
        rows[1].state = BomMatchState::Confirmed;
        rows[2].state = BomMatchState::NotFound;
        let mut panel = Panel::new(true);
        let ctx = egui::Context::default();
        let frame = |panel: &mut Panel, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(326.0, 640.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    panel.show(ui, &rows, None, false, &BlockBook::default());
                });
            });
            output.textures_delta.clear();
        };
        let click = |panel: &mut Panel, label: &str| {
            solidcraft_ui_egui::scenario::clear_handles();
            frame(panel, Vec::new());
            let target = format!("dialog:button::{label}");
            let pos = solidcraft_ui_egui::scenario::handle_at(&target).expect("review button");
            assert!(pos.x < 326.0 && pos.y < 640.0);
            for pressed in [true, false] {
                let button = egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                frame(panel, vec![egui::Event::PointerMoved(pos), button]);
            }
            assert!(!panel.has_selection());
        };
        click(&mut panel, "确认匹配");
        assert_eq!(panel.take_review(), Some(ReviewAction::ConfirmRow(4)));
        click(&mut panel, "退回复核");
        assert_eq!(panel.take_review(), Some(ReviewAction::WithdrawRow(9)));
        click(&mut panel, "3D 指定零件");
        assert_eq!(panel.request(), Some(ViewRequest::Claim(12)));
        click(&mut panel, "导出核对表");
        assert_eq!(panel.take_review(), Some(ReviewAction::ExportCsv));
    }

    #[test]
    fn top_tabs_switch_without_colliding_with_status_filter_segments() {
        let rows = [material(1, "AB-1", "盖板", &["1", "2"]), material(2, "CD-1", "支架", &["3"])];
        let mut panel = Panel::new(true);
        panel.toggle_row(&rows[0]);
        let ctx = egui::Context::default();
        let run_frame = |panel: &mut Panel, events: Vec<egui::Event>| {
            solidcraft_ui_egui::scenario::clear_handles();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 760.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    panel.show(ui, &rows, None, false, &BlockBook::default());
                });
            });
            output.textures_delta.clear();
        };
        run_frame(&mut panel, Vec::new());
        let selected_tab = solidcraft_ui_egui::scenario::handle_at("bom-tab:selected").expect("bom-tab:selected target");
        run_frame(
            &mut panel,
            vec![
                egui::Event::PointerMoved(selected_tab),
                egui::Event::PointerButton { pos: selected_tab, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() },
            ],
        );
        run_frame(
            &mut panel,
            vec![egui::Event::PointerButton {
                pos: selected_tab,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            }],
        );
        run_frame(&mut panel, Vec::new());
        assert!(panel.is_selected_tab(), "clicking 已选组合 tab must switch pages alongside status filter");

        let list_tab = solidcraft_ui_egui::scenario::handle_at("bom-tab:list").expect("bom-tab:list target");
        run_frame(
            &mut panel,
            vec![
                egui::Event::PointerMoved(list_tab),
                egui::Event::PointerButton { pos: list_tab, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() },
            ],
        );
        run_frame(
            &mut panel,
            vec![egui::Event::PointerButton { pos: list_tab, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() }],
        );
        run_frame(&mut panel, Vec::new());
        assert!(!panel.is_selected_tab(), "clicking 物料清单 tab must switch back");
    }

    #[test]
    fn blocks_tab_switches_and_emits_module_actions() {
        let rows = [material(1, "AB-1", "盖板", &["1", "2"]), material(2, "CD-1", "支架", &["3"])];
        let mut panel = Panel::new(true);
        panel.toggle_row(&rows[1]);
        let mut book = BlockBook::default();
        book.add(vec!["3".into()]);
        let ctx = egui::Context::default();
        let run = |panel: &mut Panel, events: Vec<egui::Event>| {
            solidcraft_ui_egui::scenario::clear_handles();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 760.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    panel.show(ui, &rows, None, false, &book);
                });
            });
            output.textures_delta.clear();
        };
        let click = |panel: &mut Panel, target: &str| {
            run(panel, Vec::new());
            let pos = solidcraft_ui_egui::scenario::handle_at(target).unwrap_or_else(|| panic!("missing target {target}"));
            for pressed in [true, false] {
                let button = egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                run(panel, vec![egui::Event::PointerMoved(pos), button]);
            }
            run(panel, Vec::new());
        };
        click(&mut panel, "bom-tab:blocks");
        assert!(panel.tab == PanelTab::Blocks);
        click(&mut panel, "dialog:button::把已选组合存为模块");
        assert_eq!(panel.take_block(), Some(BlockAction::Save));
        click(&mut panel, "dialog:button::只看这个");
        assert_eq!(panel.take_block(), Some(BlockAction::Show(0)));
        click(&mut panel, "dialog:button::加入已选");
        assert_eq!(panel.take_block(), Some(BlockAction::Add(0)));
        click(&mut panel, "dialog:button::看到这一步");
        assert_eq!(panel.take_block(), Some(BlockAction::Step(0)));
        click(&mut panel, "bom-tab:list");
        assert!(panel.tab == PanelTab::List);

        let hits = panel.path_hits(&rows, &["1".into(), "3".into(), "7/9".into()]);
        assert!(panel.apply_box_local(&rows, &hits, true, false));
        assert_eq!(shown(&panel), ["1", "3", "7/9"]);
        assert_eq!(panel.extra_selected()["7/9"], "7/9");
        assert!(!panel.apply_box_local(&rows, &hits, true, false));
    }

    #[test]
    fn review_card_confirms_rows_and_steps_over_skipped() {
        let mut rows = [material(1, "AB-1", "盖板", &["1"]), material(2, "CD-1", "支架", &["2"]), material(3, "EF-1", "销", &["3"])];
        rows[2].state = BomMatchState::Matched;
        let mut panel = Panel::new(true);
        let ctx = egui::Context::default();
        let run = |panel: &mut Panel, rows: &[ViewerMaterial], events: Vec<egui::Event>| {
            solidcraft_ui_egui::scenario::clear_handles();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 760.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    panel.show(ui, rows, None, false, &BlockBook::default());
                });
            });
            output.textures_delta.clear();
        };
        let click = |panel: &mut Panel, rows: &[ViewerMaterial], target: &str| {
            run(panel, rows, Vec::new());
            let pos = solidcraft_ui_egui::scenario::handle_at(target).unwrap_or_else(|| panic!("missing target {target}"));
            for pressed in [true, false] {
                let button = egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                run(panel, rows, vec![egui::Event::PointerMoved(pos), button]);
            }
            run(panel, rows, Vec::new());
        };
        click(&mut panel, &rows, "dialog:button::逐条核对");
        assert_eq!(panel.card, Some(1));
        run(
            &mut panel,
            &rows,
            vec![egui::Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }],
        );
        assert_eq!(panel.take_review(), Some(ReviewAction::ConfirmRow(1)));
        assert_eq!(panel.card, Some(1), "Enter requests a decision but does not advance before a successful write");
        run(&mut panel, &rows, Vec::new());
        assert_eq!(panel.card, Some(1), "a rejected write keeps the current differences");
        rows[0].state = BomMatchState::Confirmed;
        run(&mut panel, &rows, Vec::new());
        assert_eq!(panel.card, Some(2), "the stored decision advances the card");
        click(&mut panel, &rows, "dialog:button::先放着");
        assert_eq!(panel.card, None, "the only pending row was set aside");
        click(&mut panel, &rows, "dialog:button::逐条核对");
        assert_eq!(panel.card, Some(2), "set-aside rows come back on the next pass");
    }

    #[test]
    fn folding_and_chain_confirmation_keep_different_child_parts_apart() {
        let mut parent = material(1, "ASM-1", "总成", &["10"]);
        parent.sequence = "1.0".into();
        parent.part_no = "P-1".into();
        let mut process = material(2, "ASM-1", "总成", &["10"]);
        process.sequence = "1.1".into();
        process.parent_sequence = Some("1.0".into());
        process.part_no = "P-1".into();
        let mut child = material(3, "PART-9", "垫片", &["11"]);
        child.sequence = "1.2".into();
        child.parent_sequence = Some("1.0".into());
        child.part_no = "P-9".into();
        let rows = [parent, process, child];
        assert_eq!(chain_rows(&rows, 1), vec![1, 2]);
        assert_eq!(chain_rows(&rows, 2), vec![1, 2]);
        assert_eq!(chain_rows(&rows, 3), vec![3], "another child part never shares the chain");
        assert_eq!(Fold::of(&rows).head, vec![0, 0, 2]);
        let mut panel = Panel::new(true);
        panel.update_search(&rows);
        assert_eq!(panel.listed_heads(), vec![0, 2], "the other child part stays listed on its own");
    }

    #[test]
    fn chain_details_offer_the_same_review_actions_for_child_rows() {
        let mut parent = material(1, "D-1", "总成", &["10"]);
        parent.state = BomMatchState::Matched;
        parent.sequence = "1.0".into();
        parent.part_no = "P-1".into();
        let mut kid = material(2, "D-1", "总成", &["10"]);
        kid.sequence = "1.1".into();
        kid.parent_sequence = Some("1.0".into());
        kid.part_no = "P-1".into();
        let mut lost = material(3, "D-1", "总成", &[]);
        lost.state = BomMatchState::NotFound;
        lost.candidates.clear();
        lost.sequence = "1.2".into();
        lost.parent_sequence = Some("1.0".into());
        lost.part_no = "P-1".into();
        let mut rows = [parent, kid, lost];
        let mut panel = Panel::new(true);
        panel.expanded.insert(1);
        let ctx = egui::Context::default();
        let run = |panel: &mut Panel, rows: &[ViewerMaterial], events: Vec<egui::Event>| {
            solidcraft_ui_egui::scenario::clear_handles();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 760.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    panel.show(ui, rows, None, false, &BlockBook::default());
                });
            });
            output.textures_delta.clear();
        };
        let click = |panel: &mut Panel, rows: &[ViewerMaterial], target: &str| {
            run(panel, rows, Vec::new());
            let pos = solidcraft_ui_egui::scenario::handle_at(target).unwrap_or_else(|| panic!("missing target {target}"));
            for pressed in [true, false] {
                let button = egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                run(panel, rows, vec![egui::Event::PointerMoved(pos), button]);
            }
            run(panel, rows, Vec::new());
        };
        click(&mut panel, &rows, "dialog:button::确认匹配");
        assert_eq!(panel.take_review(), Some(ReviewAction::ConfirmRow(2)));
        click(&mut panel, &rows, "dialog:button::3D 指定零件");
        assert_eq!(panel.request(), Some(ViewRequest::Claim(3)));
        rows[1].state = BomMatchState::Confirmed;
        click(&mut panel, &rows, "dialog:button::退回复核");
        assert_eq!(panel.take_review(), Some(ReviewAction::WithdrawRow(2)));
    }

    #[test]
    fn assembly_queries_only_change_positions_in_one_matching_path() {
        let rows = [material(1, "SC.03-08", "螺钉", &["2/6/8", "2/6/9", "2/60/8", "2/60/9"]), material(2, "PL", "压板", &["2/17"])];
        let mut p = Panel::new(true);
        p.names = BTreeMap::from([(6, "左支座".into()), (60, "右支座".into())]);
        p.toggle_row(&rows[1]);
        assert!(!p.select_exact(&rows, "左支座 M3*8"));
        assert_eq!(p.shown_count(&rows[0], 4), (0, 2));
        assert!(p.toggle_shown(&rows[0]));
        assert_eq!(shown(&p), ["2/17", "2/6/8", "2/6/9"]);
        assert!(!p.select_exact(&rows, "右支座 螺钉"));
        assert_eq!(p.shown_count(&rows[0], 4), (0, 2));
        assert!(p.results.listed(Filter::Selected).is_empty());
        assert!(p.toggle_shown(&rows[0]));
        assert_eq!(p.results.listed(Filter::Selected), [0]);
        assert!(!p.select_exact(&rows, "@2/6 SC0308"));
        assert!(p.toggle_shown(&rows[0]));
        assert_eq!(shown(&p), ["2/17", "2/60/8", "2/60/9"]);
        assert!(p.undo_selection());
        assert_eq!(p.paths().len(), 5);
        assert!(!p.select_exact(&rows, "左支座 右支座"));
        assert_eq!(p.listed(&rows).count(), 0);
        assert!(!p.select_exact(&rows, "2/6/8 螺钉"));
        assert_eq!(p.shown_count(&rows[0], 4), (1, 1));
    }

    #[test]
    fn switching_prefab_preserves_relative_positions_in_every_selected_row_or_changes_nothing() {
        let rows = [material(1, "A", "螺钉", &["4/6/8", "4/6/9", "4/60/8", "4/60/9"]), material(2, "B", "垫圈", &["4/6/12", "4/60/12"])];
        let mut p = Panel::new(true);
        p.components = BTreeMap::from([(6, 3), (60, 3), (61, 5), (66, 3)]);
        p.toggle_instance(&rows[0], "4/6/9");
        p.toggle_instance(&rows[1], "4/6/12");
        let old = p.paths();
        assert!(p.moved_group(&rows, "4/61").is_none());
        assert!(p.moved_group(&rows, "4/66").is_none());
        let next = p.moved_group(&rows, "4/60").expect("second copy");
        p.switch_group(1, next);
        assert_eq!(p.request(), Some(ViewRequest::SwitchGroup));
        assert_eq!(shown(&p), ["4/60/12", "4/60/9"]);
        assert!(p.undo_selection());
        assert_eq!(p.paths(), old);
        assert!(p.choose_positions(&rows[0], &["4/60/8".into(), "4/60/9".into()], true));
        assert_eq!(shown(&p), ["4/6/12", "4/60/8", "4/60/9"]);
        assert!(p.moved_group(&rows, "4/60").is_none());
    }

    #[test]
    fn combo_uses_the_latest_pick_and_never_guesses_an_ambiguous_bom_row() {
        let rows = [material(1, "A", "轴", &["1/3", "1/7"]), material(2, "B", "端盖", &["2/4"])];
        let mut p = Panel::new(true);
        p.toggle_row(&rows[0]);
        p.toggle_row(&rows[1]);
        p.tab = PanelTab::Selected;
        let picked = Picked { path: "1/7".into(), name: "轴".into() };
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            p.show(ui, &rows, Some(&picked), false, &BlockBook::default());
        })
        .textures_delta
        .clear();
        assert!(p.keep_current_instance(&rows[0]));
        assert_eq!(shown(&p), ["1/7", "2/4"]);
        let other = [material(2, "B", "端盖", &["2/4"]), material(3, "C", "端盖", &["2/4"])];
        let unresolved = BoxHit { path: "2/4".into(), rows: vec![2, 3], name: String::new() };
        assert!(!p.combo_toggle(&other, &unresolved));
        assert_eq!(shown(&p), ["1/7", "2/4"]);
    }

    #[test]
    fn removing_a_preceding_slot_keeps_the_cursor_on_the_same_path() {
        let mut p = Panel::new(true);
        let row = material(1, "PN", "控制件", &["3/1", "3/2", "3/3"]);
        p.toggle_row(&row);
        assert!(p.current_in_row(&row).is_none());
        p.cycle_locate_row(1);
        p.cycle_locate_row(1);
        assert!(p.toggle_instance(&row, "3/1"));
        assert_eq!(p.current_in_row(&row), Some("3/2"));
        assert!(p.keep_current_instance(&row));
        assert_eq!(shown(&p), ["3/2"]);
    }

    #[test]
    fn review_card_owns_the_inspector_until_dismissed() {
        let rows = [material(1, "A", "紧固件", &["1"]), material(2, "B", "定位件", &["2"])];
        let mut p = Panel::new(true);
        p.active = Some(1);
        p.card = Some(2);
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            p.inspect_row(ui, &rows);
        })
        .textures_delta
        .clear();
        assert_eq!(p.active, Some(2));
    }
}
