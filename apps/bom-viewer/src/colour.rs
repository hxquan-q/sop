//! Transient display colours. A colour belongs to a BOM row, not the shared STEP component.
use std::collections::{BTreeMap, BTreeSet};

use egui::{Color32, Id};
use solidcraft_engine::doc::{
    self,
    component_color::{PALETTE, automatic_color},
};
use solidcraft_ui_egui::SolveApp;
use solidcraft_ui_kit::{self as kit, Button::Enabled};
use sop_model::{LABEL_GROUP_COLORS, ViewerDisplay, ViewerMaterial, ViewerRowStyle};

use super::{Panel, title};

type Rgb = [u8; 3];
type Colours = BTreeMap<Vec<u64>, Rgb>;

#[derive(Default)]
struct Paint {
    rgb: Option<Rgb>,
    rows: Vec<u32>,
}

#[derive(Default)]
pub(super) struct Palette {
    auto: bool,
    muted_background: bool,
    automatic: BTreeMap<u32, Rgb>,
    /// Some(rgb) paints the placement. None keeps it in STEP colours even in automatic mode.
    manual: BTreeMap<u32, Option<Rgb>>,
    /// Only a uniform override across all bodies of a row has a swatch.
    swatches: BTreeMap<u32, Option<Rgb>>,
    mixed: BTreeSet<u32>,
    last: Colours,
    pub(super) bodies: BTreeSet<Vec<u64>>,
    pub(super) editor: Option<u32>,
    /// SOP 出图样式：没有单独上色的零件一律白色。
    white_model: bool,
    dirty: bool,
}

impl Palette {
    pub(super) fn get(&self, key: u32) -> Option<Rgb> {
        self.manual.get(&key).copied().unwrap_or_else(|| if self.auto { self.automatic.get(&key).copied() } else { None })
    }

    pub(super) fn swatch(&self, key: u32) -> Option<Color32> {
        self.swatches.get(&key).copied().flatten().map(|[r, g, b]| Color32::from_rgb(r, g, b))
    }

    fn distinguish(&mut self, selected: impl Iterator<Item = u32>) {
        let keys: BTreeSet<_> = selected.collect();
        self.automatic.retain(|k, _| keys.contains(k));
        // Rows can be ticked one at a time before auto is switched on.
        let mut used: BTreeSet<_> = keys.iter().filter_map(|k| self.manual.get(k).copied().flatten()).collect();
        for key in &keys {
            if self.manual.contains_key(key) {
                self.automatic.remove(key);
            } else if let Some(rgb) = self.automatic.get(key)
                && !used.insert(*rgb)
            {
                self.automatic.remove(key);
            }
        }
        for key in keys {
            if self.manual.contains_key(&key) || self.automatic.contains_key(&key) {
                continue;
            }
            let rgb = LABEL_GROUP_COLORS
                .iter()
                .filter_map(|(_, hex, _)| solidcraft_ui_kit::theme_files::parse_color(hex))
                .map(|c| [c.r(), c.g(), c.b()])
                .chain(PALETTE.iter().copied())
                .find(|rgb| !used.contains(rgb))
                .unwrap_or_else(|| automatic_color(self.automatic.len() as u64));
            self.automatic.insert(key, rgb);
            used.insert(rgb);
        }
    }

    fn set(&mut self, key: u32, rgb: Option<Rgb>) {
        self.manual.insert(key, rgb);
        self.dirty = true;
    }

    fn original(&mut self) {
        self.auto = false;
        self.automatic.clear();
        self.manual.clear();
        self.dirty = true;
    }

    /// The nearest selected ancestor wins, including an explicit original. All enclosing
    /// rows and rows sharing that placement see the same final body colour.
    fn expand(&mut self, roots: &BTreeMap<Vec<u64>, Paint>, muted: bool) -> Colours {
        self.swatches.clear();
        self.mixed.clear();
        let mut out = Colours::new();
        for path in &self.bodies {
            let mut owners = (0..=path.len()).rev().filter_map(|n| roots.get(&path[..n])).peekable();
            let colour = owners.peek().map_or_else(|| muted.then_some([182, 195, 210]), |paint| paint.rgb);
            for &key in owners.flat_map(|paint| &paint.rows) {
                let swatch = self.swatches.entry(key).or_insert(colour);
                if *swatch != colour {
                    *swatch = None;
                    self.mixed.insert(key);
                }
            }
            if let Some(rgb) = colour {
                out.insert(path.clone(), rgb);
            }
        }
        out
    }
}

impl Panel {
    pub(crate) fn save_styles(&self, rows: &[ViewerMaterial]) -> Vec<ViewerRowStyle> {
        rows.iter()
            .filter_map(|r| {
                let row = r.bom_row;
                let (label, title) = self.saved_label(row);
                let fixed = self.palette.manual.contains_key(&row);
                let color = self.palette.get(row);
                (fixed || color.is_some() || label != self.summary_default() || title.is_some()).then_some(ViewerRowStyle {
                    row,
                    label,
                    title,
                    fixed,
                    color,
                })
            })
            .collect()
    }

    /// `rows_map` 把保存时的行号映到重排后当前行号；映射里没有的行按原行号查，当前清单已没有该行就跳过。
    pub(crate) fn restore_styles(&mut self, rows: &[ViewerMaterial], display: &ViewerDisplay, rows_map: &BTreeMap<u32, u32>) -> Result<(), String> {
        let mut remaining: BTreeSet<_> = rows.iter().map(|r| r.bom_row).collect();
        self.auto_colours(display.auto_colors);
        if display.summaries {
            self.toggle_summaries();
        }
        for style in &display.rows {
            let row = rows_map.get(&style.row).copied().unwrap_or(style.row);
            if !remaining.remove(&row) {
                continue;
            }
            let mut style = style.clone();
            style.row = row;
            self.restore_label(&style)?;
            if style.fixed {
                self.palette.set(row, style.color);
            } else if let Some(color) = style.color {
                self.palette.automatic.insert(row, color);
            }
        }
        Ok(())
    }

    #[cfg(feature = "bench-view")]
    pub(crate) fn coloured_rows(&self) -> usize {
        self.selection.keys().filter(|&&row| self.palette.get(row).is_some()).count()
    }

    pub(crate) fn no_placement_colours(&self) -> bool {
        self.palette.last.is_empty()
    }
    pub fn assembly(&mut self, app: &SolveApp) {
        let doc = &app.session.doc;
        let names: BTreeMap<_, _> = doc.components.iter().map(|c| (c.id, c.name.as_str())).collect();
        self.components = doc.occurrences.iter().map(|item| (item.id, item.component)).collect();
        self.names = doc
            .occurrences
            .iter()
            .map(|o| {
                let useful = |name: &str| !name.trim().is_empty() && !name.to_ascii_lowercase().starts_with("next assembly relationship");
                let name = if useful(&o.name) {
                    o.name.clone()
                } else if let Some(name) = names.get(&o.component).filter(|s| useful(s)) {
                    (*name).to_string()
                } else {
                    format!("装配位置 {}", o.id)
                };
                (o.id, name)
            })
            .collect();
        self.palette.bodies = doc::world_body_paths(doc, &app.session.model.state()).into_iter().collect();
    }

    pub fn has_selection(&self) -> bool {
        !self.selection.is_empty() || !self.extra_selection.is_empty()
    }

    pub fn automatic(&self) -> bool {
        self.palette.auto
    }

    pub fn auto_colours(&mut self, enabled: bool) {
        self.palette.auto = enabled;
        self.palette.dirty = true;
    }

    pub fn original_colours(&mut self) {
        self.palette.original();
    }

    pub fn mute_background(&mut self, muted: bool) {
        if self.palette.muted_background != muted {
            self.palette.muted_background = muted;
            self.palette.dirty = true;
        }
    }

    pub fn refresh_colours(&mut self, app: &mut SolveApp, selection_changed: bool) -> bool {
        match self.try_refresh_colours(app, selection_changed) {
            Ok(repaint) => repaint,
            Err(error) => {
                app.set_status(error, true);
                false
            }
        }
    }

    pub(crate) fn try_refresh_colours(&mut self, app: &mut SolveApp, selection_changed: bool) -> Result<bool, String> {
        let repaint = self.counter.as_mut().is_some_and(|draft| std::mem::take(&mut draft.repaint));
        if !std::mem::take(&mut self.palette.dirty) && !repaint && !selection_changed {
            return Ok(false);
        }
        self.palette.distinguish(self.selection.keys().copied());
        let next = self.colour_table()?;
        let whole = self.palette.auto && !self.has_selection() && !self.counting();
        if whole != app.session.colored_components.is_some() {
            app.run("inspect.colored_components", serde_json::json!({"enabled":whole}))?;
        }
        if next == self.palette.last {
            return Ok(false);
        }
        app.set_viewer_colours(next.clone());
        self.palette.last = next;
        Ok(true)
    }

    fn colour_table(&mut self) -> Result<Colours, String> {
        let mut roots = BTreeMap::<_, Paint>::new();
        if let Some(draft) = &self.counter {
            for path in &draft.chosen {
                roots.entry(crate::import::path_ids(path)?).or_default().rgb = Some(automatic_color(4));
            }
        } else {
            for (&key, selected) in &self.selection {
                let rgb = self.palette.get(key);
                for path in selected {
                    // Contested rows share one physical part. Show the first assigned colour.
                    let paint = roots.entry(crate::import::path_ids(path)?).or_default();
                    paint.rgb = paint.rgb.or(rgb);
                    paint.rows.push(key);
                }
            }
            for path in self.extra_selection.keys() {
                roots.entry(crate::import::path_ids(path)?).or_default();
            }
        }
        let muted = self.palette.muted_background && !self.counting() && !self.palette.white_model;
        let mut out = self.palette.expand(&roots, muted);
        if self.palette.white_model {
            for path in &self.palette.bodies {
                out.entry(path.clone()).or_insert([245, 246, 248]);
            }
        }
        Ok(out)
    }

    pub fn white_model(&self) -> bool {
        self.palette.white_model
    }

    #[cfg(test)]
    pub(crate) fn test_colour(&mut self, path: &str) -> Option<[u8; 3]> {
        let ids = crate::import::path_ids(path).ok()?;
        self.colour_table().ok()?.get(&ids).copied()
    }

    pub fn set_white_model(&mut self, on: bool) {
        self.palette.white_model = on;
        self.palette.dirty = true;
    }

    pub(crate) fn edit_color(&mut self, key: u32) {
        self.palette.editor = Some(key);
    }

    pub fn edit_appearance(&mut self) {
        self.palette.editor = self.selection.keys().next().copied();
    }

    pub fn editing(&self) -> bool {
        self.palette.editor.is_some() || self.labels.editor.is_some() || self.labels.editing_summary.is_some() || self.count_search.is_some()
    }

    pub fn appearance_window(&mut self, ctx: &egui::Context, rows: &[ViewerMaterial]) {
        let Some(key) = self.palette.editor else { return };
        let selected = self.selected_rows(rows);
        let Some(current) =
            selected.iter().find(|r| r.bom_row == key).or_else(|| selected.first()).copied().or_else(|| rows.iter().find(|r| r.bom_row == key))
        else {
            self.palette.editor = None;
            return;
        };
        let key = current.bom_row;
        let mut next = key;
        let (close, action) = kit::Window::new(Id::unique("bom-appearance"), "palette", "物料配色与标注")
            .fields()
            .cards(1.55)
            .actions("完成", "", None)
            .show(ctx, true, |ui| {
                let t = solidcraft_theme::Tokens::get();
                if selected.len() > 1 {
                    egui::ScrollArea::vertical()
                        .id_salt("appearance-list")
                        .max_height(4.0 * (kit::TREE_ROW_HEIGHT + t.font_small + t.space_6))
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for row in &selected {
                                let id = row.bom_row;
                                let entry = kit::Row {
                                    label: title(row),
                                    name: true,
                                    count: &self.position_count(row),
                                    subtitle: &row.name,
                                    selected: key == id,
                                    colour_bar: self.palette.swatch(id),
                                    ..Default::default()
                                };
                                let response = kit::tree_row(ui, ui.make_persistent_id(("paint-row", id)), &entry);
                                if response.clicked {
                                    next = id;
                                }
                            }
                        });
                    ui.separator();
                }
                kit::text(ui, title(current), kit::Text::Inline);
                ui.push_id(key, |ui| {
                    if self.palette.mixed.contains(&key) {
                        kit::settings_state_badge(ui, "当前显示多种颜色", kit::SettingsBadgeTone::Neutral);
                    } else if let Some(&shown) = self.palette.swatches.get(&key)
                        && shown != self.palette.get(key)
                    {
                        let actual = shown.map_or_else(|| "当前显示原色".to_owned(), |[r, g, b]| format!("当前显示 #{r:02X}{g:02X}{b:02X}"));
                        kit::settings_state_badge(ui, &actual, kit::SettingsBadgeTone::Neutral);
                    }
                    ui.horizontal(|ui| {
                        let colour = self.palette.get(key);
                        let mut rgb = colour.or_else(|| self.palette.automatic.get(&key).copied()).unwrap_or_else(|| automatic_color(0));
                        let mut enabled = colour.is_some();
                        if kit::checkbox(ui, "单独配色", &mut enabled).changed() {
                            self.palette.set(key, enabled.then_some(rgb));
                        }
                        if kit::color_field(ui, &mut rgb).changed() {
                            self.palette.set(key, Some(rgb));
                        }
                        if kit::button(ui, "原色", Enabled(enabled)).clicked() {
                            self.palette.set(key, None);
                        }
                    });
                    ui.separator();
                    self.material_editor(ui, current);
                });
            });
        self.palette.editor = if close || action != kit::Action::None { None } else { Some(next) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::material;
    use super::*;

    #[test]
    fn manual_colour_overrides_auto_and_restoring_original_removes_overrides() {
        let mut panel = Panel::new(true);
        panel.palette.bodies = BTreeSet::from([vec![2, 3, 1], vec![2, 30, 1], vec![2, 3, 2]]);
        let screw = material(1, "P-1", "螺钉", &["2/3/1", "2/30/1"]);
        let nut = material(2, "P-2", "螺母", &["2/3/2"]);
        panel.toggle_instance(&screw, "2/3/1");
        panel.toggle_row(&nut);
        assert!(panel.colour_table().is_ok_and(|table| table.is_empty()));
        panel.auto_colours(true);
        panel.palette.distinguish(panel.selection.keys().copied());
        assert_ne!(panel.palette.get(1), panel.palette.get(2));
        let manual = [45, 67, 92];
        panel.palette.set(1, Some(manual));
        let Ok(table) = panel.colour_table() else { panic!("bad path") };
        assert_eq!(table.get(&vec![2, 3, 1]), Some(&manual));
        assert!(!table.contains_key(&vec![2, 30, 1]));
        panel.original_colours();
        assert!(panel.colour_table().is_ok_and(|table| table.is_empty()));
    }

    #[test]
    fn rows_added_before_auto_still_get_distinct_colours() {
        let mut palette = Palette::default();
        palette.distinguish([2].into_iter());
        palette.distinguish([2, 3].into_iter());
        assert_eq!(palette.get(2), None);
        palette.auto = true;
        palette.distinguish([2, 3].into_iter());
        assert_ne!(palette.get(2), palette.get(3));
        let original = palette.get(3);
        palette.set(2, original);
        palette.distinguish([2, 3].into_iter());
        assert_eq!(palette.get(2), original);
        assert_ne!(palette.get(2), palette.get(3));
    }

    #[test]
    fn shared_placements_use_the_painted_swatch_without_replacing_manual_choices() -> Result<(), String> {
        let mut panel = Panel::new(true);
        panel.palette.bodies = BTreeSet::from([vec![2, 3], vec![2, 30]]);
        let first = material(1, "P-1", "支架", &["2/3"]);
        let other = material(2, "P-2", "支架", &["2/3", "2/30"]);
        panel.toggle_row(&first);
        panel.palette.set(1, Some([10, 20, 30]));
        panel.palette.set(2, Some([40, 50, 60]));
        let before = panel.colour_table()?;
        panel.toggle_instance(&other, "2/3");
        assert_eq!(panel.colour_table()?, before);
        assert_eq!(panel.palette.swatch(1), Some(Color32::from_rgb(10, 20, 30)));
        assert_eq!(panel.palette.swatch(2), panel.palette.swatch(1));
        assert_eq!(panel.palette.get(2), Some([40, 50, 60]));
        panel.toggle_row(&other);
        let mixed = panel.colour_table()?;
        assert_eq!(mixed.get(&vec![2, 30]), Some(&[40, 50, 60]));
        assert_eq!(panel.palette.swatch(2), None);
        panel.toggle_row(&first);
        panel.colour_table()?;
        assert_eq!(panel.palette.swatch(1), None);
        assert_eq!(panel.palette.swatch(2), Some(Color32::from_rgb(40, 50, 60)));
        Ok(())
    }

    #[test]
    fn assembly_swatches_follow_uniform_children_and_clear_for_mixed_bodies() -> Result<(), String> {
        let mut panel = Panel::new(true);
        panel.palette.bodies = BTreeSet::from([vec![2, 3, 4, 1], vec![2, 3, 5], vec![2, 30, 5]]);
        panel.toggle_row(&material(1, "P-1", "组件", &["2/3"]));
        let children = material(2, "P-2", "螺钉", &["2/3/4", "2/3/5"]);
        panel.toggle_instance(&children, "2/3/4");
        panel.palette.set(1, Some([30, 65, 150]));
        panel.palette.set(2, Some([70, 80, 90]));
        panel.mute_background(true);
        panel.colour_table()?;
        assert_eq!(panel.palette.swatch(1), None);
        assert!(panel.palette.mixed.contains(&1));
        assert_eq!(panel.palette.swatch(2), Some(Color32::from_rgb(70, 80, 90)));
        panel.toggle_row(&children);
        panel.colour_table()?;
        assert_eq!(panel.palette.swatch(1), Some(Color32::from_rgb(70, 80, 90)));
        assert_eq!(panel.palette.get(1), Some([30, 65, 150]));
        Ok(())
    }

    #[test]
    fn a_child_can_stay_original_inside_a_coloured_subassembly() -> Result<(), String> {
        let rgb = [30, 65, 150];
        let mut panel = Panel::new(true);
        panel.palette.bodies = BTreeSet::from([vec![2, 3, 4, 1], vec![2, 3, 5], vec![2, 30, 5]]);
        panel.toggle_row(&material(1, "P-1", "组件", &["2/3"]));
        panel.toggle_row(&material(2, "P-2", "螺母", &["2/3/4"]));
        panel.auto_colours(true);
        panel.palette.set(1, Some(rgb));
        panel.palette.set(2, None);
        assert_eq!(panel.colour_table()?, BTreeMap::from([(vec![2, 3, 5], rgb)]));
        panel.mute_background(true);
        let muted = panel.colour_table()?;
        assert_eq!(muted.get(&vec![2, 3, 5]), Some(&rgb));
        assert_eq!(muted.get(&vec![2, 30, 5]), Some(&[182, 195, 210]));
        assert!(!muted.contains_key(&vec![2, 3, 4, 1]));
        assert_eq!(panel.palette.swatch(1), None);
        assert_eq!(panel.palette.swatch(2), None);
        Ok(())
    }

    #[test]
    fn white_model_paints_earlier_modules_white_and_keeps_the_selected_colour() -> Result<(), String> {
        let mut panel = Panel::new(true);
        panel.palette.bodies = BTreeSet::from([vec![2, 3, 1], vec![2, 3, 2]]);
        let earlier = material(1, "P-1", "螺钉", &["2/3/1"]);
        let current = material(2, "P-2", "螺母", &["2/3/2"]);
        panel.auto_colours(true);
        panel.toggle_row(&current);
        panel.palette.distinguish(panel.selection.keys().copied());
        panel.set_white_model(true);
        let table = panel.colour_table()?;
        assert_eq!(table.get(&vec![2, 3, 1]), Some(&[245, 246, 248]), "an earlier module is white");
        let coloured = panel.palette.get(current.bom_row).ok_or("the selected row needs a colour")?;
        assert_eq!(table.get(&vec![2, 3, 2]), Some(&coloured), "the current module keeps its colour");
        let _ = earlier;
        Ok(())
    }
}
