//! The ribbon: the shell's own tabs and groups, holding the commands that look at an assembly.

use egui::{Id, Rect, Ui, pos2};
use serde_json::json;
use solidcraft_engine::schema::view_navigation::IsolateShow;
use solidcraft_theme::{AccentRamp, TabAccent, Tokens};
use solidcraft_ui_egui::SolveApp;
use solidcraft_ui_kit::{BackingTooltipExt as _, Container, Item, Menu, MenuAnchor, Surface, app_bar, ribbon};

use crate::viewer::{Mode, Viewer, close_display_dialog, one_part};

/// The switcher's menu, or a group's: at most one is open.
type OpenMenu = Option<Id>;

#[derive(Default)]
pub struct State {
    tab: usize,
    open: OpenMenu,
    pub(crate) menu_bounds: Option<Rect>,
}

impl State {
    pub(crate) fn menu_open(&self) -> bool {
        self.open.is_some()
    }

    pub(crate) fn dismiss(&mut self, ctx: &egui::Context) {
        self.menu_bounds = None;
        if let Some(id) = self.open.take() {
            Menu::dismiss(ctx, id);
        }
    }
}

struct Command {
    id: &'static str,
    label: &'static str,
    tip: &'static str,
    /// Its drawing in the picture sheet, and its icon in menus.
    picture: Option<usize>,
    icon: &'static str,
    pressed: bool,
    enabled: bool,
}

struct Group {
    name: &'static str,
    commands: Vec<Command>,
}

const TABS: [&str; 3] = ["查看", "定位与标注", "显示"];
/// What the compass turns to besides the ribbon's own views.
const MORE_VIEWS: [(&str, &str); 3] = [("view.back", "后视"), ("view.left", "左视"), ("view.bottom", "仰视")];
/// `view.visual_style`'s names, in `ui.visual_style`'s order.
const STYLES: [&str; 4] = ["shaded_with_edges", "shaded", "wireframe", "shaded_with_hidden_edges"];

/// 视觉样式下标对应的 `view.visual_style` 名称。
pub(crate) fn style_name(index: u8) -> Option<&'static str> {
    STYLES.get(usize::from(index)).copied()
}

const TAB_HANDLES: ribbon::TabHandles<'static> =
    ribbon::TabHandles { tab: "tab:", tab_rect: "toolbar_tab:", add: "ribbon:add_tab", action: "ribbon:" };
const HANDLES: ribbon::Handles<'static> = ribbon::Handles {
    button: &["button:"],
    button_rect: "button:",
    split: "family:",
    cell: &["button:"],
    collapsed: "collapsed:",
    section: "panel:",
    section_target: "ribbon:section:",
    group: "panel:",
    running: "ribbon:running_section:",
    reveal: "ribbon:reveal",
    more: "toolbar:overflow",
    more_row: "toolbar:",
    collapsed_count: "toolbar_collapsed",
    more_count: "toolbar_more",
    trimmed_count: "toolbar_trimmed",
    drag: "toolbar_drag",
    drag_remove: "toolbar_drag:remove",
};

fn command(id: &'static str, label: &'static str, tip: &'static str, picture: usize, icon: &'static str) -> Command {
    Command { id, label, tip, picture: Some(picture), icon, pressed: false, enabled: true }
}

fn tool(id: &'static str, label: &'static str, icon: &'static str) -> Command {
    Command { id, label, tip: label, picture: None, icon, pressed: false, enabled: true }
}

impl Command {
    fn pressed(self, pressed: bool) -> Self {
        Self { pressed, ..self }
    }

    fn on_if(self, enabled: bool) -> Self {
        Self { enabled, ..self }
    }
}

fn whole_enabled(viewer: &Viewer) -> bool {
    !viewer.editing() && (viewer.panel.has_selection() || viewer.focus.has_hidden() || viewer.focus.counts().0 > 0)
}

fn groups(viewer: &Viewer, app: &SolveApp, tab: usize) -> Vec<Group> {
    let panel = &viewer.panel;
    let idle = !viewer.editing() && !app.is_loading_parts();
    let selected = panel.has_selection();
    let bom_selected = !panel.selected().is_empty();
    let auto = if selected { panel.automatic() } else { app.session.colored_components.is_some() };
    let style =
        |index: u8, label, tip, picture, icon| command(STYLES[usize::from(index)], label, tip, picture, icon).pressed(app.ui.visual_style == index);
    let others = |id, label, tip, picture, icon, show| {
        let enabled = idle && viewer.focus.mode != Mode::Assembly;
        command(id, label, tip, picture, icon).on_if(enabled).pressed(enabled && app.preferences.isolate_others == show)
    };
    let cut = |id, label, tip, axis: usize| {
        let along = app.session.section.first().is_some_and(|plane| [plane.normal.x, plane.normal.y, plane.normal.z][axis].abs() > 0.5);
        command(id, label, tip, 17, "section").pressed(along).on_if(idle)
    };
    let ready = !app.viewport.picking_part();
    let one_part = ready && one_part(app);
    if tab == 0 {
        vec![
            Group {
                name: "视图",
                commands: vec![
                    command("view.fit", "适配", "适配选件或整机 (F)", 1, "fit"),
                    command("view.isometric", "等轴测", "等轴测视图", 2, "design"),
                    command("view.front", "前视", "前视图", 3, "square"),
                    command("view.top", "俯视", "俯视图", 4, "square"),
                    command("view.right", "右视", "右视图", 5, "square"),
                    command("normal", "正视此面", "正视所选面或零件 (N)", 3, "square").on_if(ready && !app.session.selection.is_empty()),
                ],
            },
            Group {
                name: "装配位置",
                commands: vec![
                    tool("parts", "仅选件", "isolate").on_if(selected && idle).pressed(selected && viewer.focus.mode == Mode::Parts),
                    tool("detail", "局部关系", "layers").on_if(selected && idle).pressed(viewer.focus.mode == Mode::Detail),
                    tool("assembly", "整机定位", "model").on_if(selected && idle).pressed(viewer.focus.mode == Mode::Assembly),
                    tool("focus.work", solidcraft_ui_egui::tr!("viewer.place.focus"), "focus").on_if(selected && idle),
                    command("whole", solidcraft_ui_egui::tr!("viewer.place.clear"), "取消勾选，显示整机", 13, "isolate_off")
                        .on_if(whole_enabled(viewer)),
                    tool("locator", "定位小窗", "focus").on_if(selected && idle).pressed(viewer.focus.local_inset(panel)),
                ],
            },
            Group {
                name: "标注与分色",
                commands: vec![
                    command("auto", "自动分色", "按物料区分颜色", 20, "colored_components").pressed(auto).on_if(idle),
                    tool("summaries", "汇总标注", "bom").on_if(bom_selected && idle).pressed(panel.summaries_enabled()),
                ],
            },
            Group {
                name: "输出",
                commands: vec![
                    command("picture", "保存图片", "保存纯净图片 (Ctrl+Shift+S)", 14, "image").on_if(idle && !viewer.saving_picture()),
                    command("clean", "只看图形", "只看图形 (F11)", 15, "maximize").on_if(idle),
                    tool("viewbook", solidcraft_ui_egui::tr!("viewer.place.stations"), "layers").pressed(viewer.viewbook_open).on_if(idle),
                ],
            },
        ]
    } else if tab == 1 {
        vec![
            Group {
                name: "检查",
                commands: vec![
                    command("inspect.measure", "测量", "测量距离、角度、面积和体积 (M)", 16, "measure").pressed(measuring(app)).on_if(idle),
                    command("occurrence.properties", "属性", "点选零件的外形尺寸、体积和面积", 21, "info").on_if(one_part && idle),
                    Command { tip: "双击零件表面即时测量", ..tool("quick.measure", "即时快测", "measure") }
                        .pressed(app.preferences.quick_measure)
                        .on_if(idle),
                ],
            },
            Group {
                name: "逐处查看",
                commands: vec![
                    tool("box.select", "框选组合", "square").on_if(idle).pressed(app.viewer_box_mode()),
                    tool("view.locate", "定位选件", "focus").on_if(idle && ready && viewer.can_locate(app)).pressed(viewer.locating()),
                    tool("view.return", "返回组合", "rotate-ccw").on_if(idle && viewer.locating()),
                    tool("count", "点选计数", "list").on_if(idle && ready),
                ],
            },
            Group {
                name: "参照零件",
                commands: vec![
                    tool("references", "选择背景", "list").on_if(selected && idle),
                    tool("reference", "设为参照", "layers").on_if(one_part && idle),
                    tool("hide-part", "隐藏选件", "eye_off").on_if(ready && idle && (selected || !app.session.selection.is_empty())),
                    tool("restore-hidden", "恢复遮挡件", "eye").on_if(viewer.focus.has_hidden() && idle),
                ],
            },
            Group {
                name: "标注与分色",
                commands: vec![
                    tool("note", "单件标注", "pin").on_if(one_part && idle),
                    tool("label.reset", "重置标注位置", "rotate-ccw")
                        .on_if(idle && (panel.has_label_offsets() || viewer.has_locator_offset() || panel.has_notes() || selected)),
                    tool("appearance", "物料配色", "palette").on_if(bom_selected && idle),
                    tool("original", "恢复原色", "box").on_if(idle),
                ],
            },
            Group {
                name: "视图保存",
                commands: vec![tool("view.save", "保存视图", "pin").on_if(idle), tool("view.load", "载入视图", "folder-open").on_if(idle)],
            },
        ]
    } else {
        let free = app.preferences.navigation.free_orbit;
        let mut compare = vec![
            tool("dark", if app.ui.dark { "浅色界面" } else { "深色界面" }, "contrast"),
            tool("view.compare", if viewer.comparing() { viewer.comparison_label() } else { "BOM 对比" }, "layers").on_if(viewer.can_compare(app)),
        ];
        if viewer.comparing() {
            compare.push(tool("view.end_compare", "结束对比", "close"));
        }
        vec![
            Group {
                name: "显示方式",
                commands: vec![
                    others("others.hidden", "隐藏", "不显示未选的零件", 10, "eye_off", IsolateShow::Hidden),
                    others("others.transparent", "半透明", "未选的零件半透明显示", 11, "eye", IsolateShow::Transparent),
                    others("others.wireframe", "线框显示", "未选的零件只显示棱边", 12, "style_wireframe", IsolateShow::Wireframe),
                    tool("sop_look", "白模", "palette").pressed(panel.white_model()).on_if(idle),
                ],
            },
            Group {
                name: "显示样式",
                commands: vec![
                    style(0, "着色带边", "着色并显示棱边", 6, "style_shaded_edges"),
                    style(1, "着色", "只着色", 7, "style_shaded"),
                    style(2, "线框", "只显示棱边", 8, "style_wireframe"),
                    style(3, "隐藏线", "着色并显示被遮住的棱边", 9, "style_hidden_edges"),
                ],
            },
            Group {
                name: "投影",
                commands: vec![
                    tool("parallel", "正交", "square").pressed(!app.perspective_view()),
                    tool("perspective", "透视", "box").pressed(app.perspective_view()),
                ],
            },
            Group {
                name: "旋转方式",
                commands: vec![
                    tool("orbit.free", "360° 自由", "orbit").pressed(free),
                    tool("orbit.level", "水平转台", "orbit").pressed(!free),
                    tool("view.level", "摆正", "rotate-ccw"),
                    tool("roll.left", "左转 15°", "rotate-ccw"),
                    tool("roll.right", "右转 15°", "arrow_right"),
                ],
            },
            Group {
                name: "拆解与剖切",
                commands: vec![
                    tool("explode", "拆解", "explode").pressed(viewer.explode_open).on_if(idle),
                    cut("section.x", "剖切 X", "垂直于 X 轴剖开可见零件", 0),
                    cut("section.y", "剖切 Y", "垂直于 Y 轴剖开可见零件", 1),
                    cut("section.z", "剖切 Z", "垂直于 Z 轴剖开可见零件", 2),
                    command("section.clear", "取消剖切", "恢复完整零件", 22, "close").on_if(idle && !app.session.section.is_empty()),
                ],
            },
            Group { name: "外观与对比", commands: compare },
        ]
    }
}

fn measuring(app: &SolveApp) -> bool {
    app.dialog.as_ref().is_some_and(|dialog| matches!(dialog.kind, solidcraft_ui_egui::dialogs::Kind::Measure { .. }))
}

/// Reserve the menu before fitting individual actions. A collapsed action stays
/// reachable when the comparison adds two buttons or the interface font changes.
fn quick_count(width: f32, tabs: f32, buttons: &[f32], more: f32) -> usize {
    if width < 460.0 {
        return 0;
    }
    let mut room = width - tabs;
    if buttons.iter().sum::<f32>() <= room {
        return buttons.len();
    }
    room -= more;
    buttons
        .iter()
        .take_while(|w| {
            room -= **w;
            room >= 0.0
        })
        .count()
}

fn rows(group: &Group) -> Vec<Item> {
    let more = MORE_VIEWS.iter().filter(|_| group.name == "视图").map(|(id, label)| Item::action(id, label, "square"));
    group
        .commands
        .iter()
        .map(|command| {
            let item = Item::action(command.id, command.label, command.icon).on_if(command.enabled);
            if command.pressed { item.checked(true) } else { item }
        })
        .chain(more)
        .collect()
}

impl Viewer {
    fn quick_bar(&mut self, app: &mut SolveApp, ui: &mut Ui, row: Rect) -> f32 {
        let t = Tokens::get();
        let gap = t.space_2;
        let font = solidcraft_ui_kit::type_face::semibold(t.font_button);
        let width = |text: &str| ui.painter().layout_no_wrap(text.to_owned(), font.clone(), t.text).size().x.ceil() + 24.0 + gap;
        let actions = self.quick_actions(app, row.width() < 460.0);
        let widths: Vec<_> = actions.iter().map(|a| width(a.label)).collect();
        let tabs = TABS.iter().map(|s| width(s)).sum::<f32>() + t.space_16;
        let more = width("更多");
        let count = quick_count(row.width(), tabs, &widths, more);
        let menu_id = Id::unique("bom-quick-more");
        let mut right = row.right() - t.space_4;
        let mut place = |w: f32| {
            let rect = Rect::from_min_max(pos2(right - w + gap, row.top() + t.space_4), pos2(right, row.bottom() - t.space_4));
            right -= w;
            rect
        };
        let mut run = None;
        if count < actions.len() {
            let at = place(more.min(row.width().max(gap)));
            let clicked = solidcraft_ui_kit::button_at(ui, "quick.more", at, "更多", solidcraft_ui_kit::Button::Small).clicked();
            if clicked {
                self.toggle_menu(menu_id);
            }
            if self.ribbon.open == Some(menu_id) {
                let items: Vec<_> = actions.iter().skip(count).map(|a| Item::action(a.id, a.label, "").on_if(a.ready.is_ok())).collect();
                let out = Menu::popup(ui.ctx(), menu_id, MenuAnchor::Rect(at), &items, clicked);
                self.ribbon.menu_bounds = out.rect;
                if out.close {
                    self.ribbon.open = None;
                }
                run = out.picked.map(|item| item.id);
            }
        } else if self.ribbon.open == Some(menu_id) {
            self.ribbon.dismiss(ui.ctx());
        }
        for (action, width) in actions.iter().zip(widths).take(count).rev() {
            let at = place(width);
            let button = solidcraft_ui_kit::button_at(ui, action.id, at, action.label, solidcraft_ui_kit::Button::Enabled(action.ready.is_ok()));
            solidcraft_ui_egui::scenario::publish_target(&format!("ribbon:{}", action.id), button.rect);
            if button.clicked() {
                button.surrender_focus();
                run = Some(action.id.to_owned());
            }
            if let Err(reason) = action.ready {
                button.backing_on_disabled_hover_text(reason);
            }
        }
        if let Some(id) = run {
            self.run_row(app, ui.ctx(), &id);
        }
        right.max(row.left())
    }

    pub fn show_ribbon(&mut self, app: &mut SolveApp, ui: &mut Ui, switcher: Rect, rect: Rect) {
        self.ribbon.menu_bounds = None;
        let t = Tokens::get();
        let accent = TabAccent::for_ramp(&t, AccentRamp::Main);
        let floating = Container::for_layout(app.ui.layout, Surface::Panel).floating();
        let ctx = ui.ctx().clone();

        let card = Id::unique("bom-switcher");
        let click = app_bar::switcher(
            ui,
            &app_bar::Switcher {
                name: "装配",
                caption: "打开",
                icon: "open",
                tip: "打开或切换装配",
                open: self.ribbon.open == Some(card),
                floating,
                labels: true,
                folded: false,
                stage: false,
                accent: accent.color,
                handle_rect: "workspace_switcher",
                handle_target: "ribbon:workspace",
            },
            switcher,
        );
        if click.picked {
            self.toggle_menu(card);
        }
        if self.ribbon.open == Some(card) {
            let menu = Menu::popup(&ctx, card, MenuAnchor::Rect(switcher), &self.open_rows(), click.picked);
            self.ribbon.menu_bounds = menu.rect;
            if menu.close {
                self.ribbon.open = None;
            }
            if let Some(row) = menu.picked {
                self.run_row(app, &ctx, &row.id);
            }
        }

        let top = rect.top() + ribbon::TAB_ROW_HEIGHT;
        let tab_right = self.quick_bar(app, ui, Rect::from_min_max(rect.min, pos2(rect.right(), top)));
        let tabs = ribbon::Tabs {
            tabs: TABS.iter().map(|label| ribbon::Tab { id: label, label, accent, contextual: false, aliases: &[] }).collect(),
            active: TABS[self.ribbon.tab],
            add: None,
            menu_open_from: &|_| false,
            search_width: 0.0,
            fold_search: false,
            buttons: Vec::new(),
            floating,
            underline: None,
            handles: TAB_HANDLES,
        };
        for action in ribbon::tabs(ui, &tabs, Rect::from_min_max(rect.min, pos2(tab_right, top))).actions {
            match action {
                ribbon::TabAction::Select { index, .. } => self.ribbon = State { tab: index, ..Default::default() },
                ribbon::TabAction::Run { id } => self.run_row(app, &ctx, &id),
                _ => {}
            }
        }

        let groups = groups(self, app, self.ribbon.tab);
        let row = ribbon::Row {
            groups: groups
                .iter()
                .map(|group| ribbon::Group {
                    key: group.name,
                    name: group.name,
                    label: group.name,
                    tip: group.name,
                    buttons: group
                        .commands
                        .iter()
                        .map(|command| ribbon::Button {
                            id: command.id,
                            run: command.id,
                            label: command.label,
                            name: command.tip,
                            // Painted below, from the picture sheet.
                            icon: "blank",
                            size: {
                                let width = ribbon::button_width(ui.painter(), command.label);
                                ribbon::ButtonSize { width, min_width: width }
                            },
                            enabled: command.enabled,
                            planned: false,
                            pressed: command.pressed,
                            exit: false,
                            split: None,
                            app_paints: false,
                            covers: &[],
                        })
                        .collect(),
                    cells: Vec::new(),
                    commands: group.commands.iter().map(|command| command.id).collect(),
                    icon: group.commands.first().map(|command| command.icon),
                    enabled: true,
                    open: self.ribbon.open == Some(Id::unique(group.name)),
                    running: None,
                    more: rows(group),
                })
                .collect(),
            labels: true,
            small_icons: false,
            accent,
            exit: false,
            reveal: None,
            more_tip: solidcraft_ui_text::tr_label("More toolbar panels"),
            handles: HANDLES,
        };
        let out = ribbon::show(ui, &row, Rect::from_min_max(pos2(rect.left(), top), rect.max), &mut |_| None);
        if let Some(bounds) = out.menu_rows.iter().map(|(_, row)| row.rect).reduce(Rect::union) {
            self.ribbon.menu_bounds = Some(bounds);
        }

        let side = ribbon::button_icon_side(true);
        for button in &out.buttons {
            if let Some(command) = groups.get(button.group).and_then(|group| group.commands.get(button.index)) {
                let at = Rect::from_center_size(pos2(button.rect.center().x, button.whole.top() + 16.0), egui::Vec2::splat(side));
                let strength = if command.enabled { 1.0 } else { 0.4 };
                if let Some(picture) = command.picture {
                    self.art.paint(ui.painter(), at, picture, app.ui.dark, strength);
                } else {
                    solidcraft_ui_kit::icons::paint_icon(ui.painter(), at, command.icon, strength);
                }
                button.response.clone().backing_on_hover_text(command.tip);
            }
        }

        let (mut run, mut opened) = (None, None);
        for action in out.actions {
            match action {
                ribbon::Action::Run { id, .. } => run = Some(id),
                ribbon::Action::Section { group } | ribbon::Action::Open { group } => {
                    if let Some(shown) = groups.get(group) {
                        self.toggle_menu(Id::unique(shown.name));
                        opened = Some(group);
                    }
                }
                ribbon::Action::Menu { .. } | ribbon::Action::Drop { .. } => {}
            }
        }
        for drawn in &out.groups {
            let Some(group) = groups.get(drawn.group).filter(|group| self.ribbon.open == Some(Id::unique(group.name))) else { continue };
            let menu = Menu::popup(&ctx, Id::unique(group.name), MenuAnchor::Rect(drawn.label), &rows(group), opened == Some(drawn.group));
            self.ribbon.menu_bounds = menu.rect;
            if menu.close {
                self.ribbon.open = None;
            }
            run = menu.picked.map(|item| item.id).or(run);
        }
        if let Some(id) = run {
            if matches!(id.as_str(), "view.save" | "view.load" | "view.return" | "view.compare" | "view.end_compare" | "dark" | "viewbook") {
                self.run_row(app, &ctx, &id);
            } else {
                self.run_command(app, &id);
            }
            // The view was drawn before the ribbon.
            ctx.request_repaint();
        }
    }

    fn toggle_menu(&mut self, id: Id) {
        self.ribbon.open = if self.ribbon.open == Some(id) { None } else { Some(id) };
    }

    pub(crate) fn run_command(&mut self, app: &mut SolveApp, id: &str) {
        if app.viewport.picking_part()
            && matches!(id, "note" | "normal" | "occurrence.properties" | "reference" | "hide-part" | "count" | "view.locate")
        {
            return;
        }
        app.viewport.cancel_part_pick();
        let result = match id {
            "view.locate" => return self.locate_group(app),
            "view.fit" => return self.fit_selection(app),
            "focus.work" => return self.focus_work(app),
            "normal" => return self.normal_to_selection(app),
            "inspect.measure" => {
                if measuring(app) {
                    solidcraft_ui_egui::dialogs::cancel(app);
                } else {
                    app.start(id);
                }
                return;
            }
            "quick.measure" => {
                app.preferences.quick_measure = !app.preferences.quick_measure;
                return;
            }
            "explode" => {
                self.explode_open = !self.explode_open;
                return self.apply_explode_factor(app, if self.explode_open { 0.5 } else { 0.0 });
            }
            "label.reset" => return self.reset_annotation_positions(app),
            "orbit.free" | "orbit.level" => {
                if app.preferences.navigation.free_orbit != (id == "orbit.free") {
                    self.toggle_orbit_mode(app);
                }
                return;
            }
            "roll.left" | "roll.right" => {
                self.roll(app, if id == "roll.left" { -15.0 } else { 15.0 });
                return;
            }
            "view.level" => {
                let _ = app.run("view.level", json!({}));
                return;
            }
            "box.select" => {
                self.toggle_box_mode(app);
                return;
            }
            "parallel" | "perspective" => {
                let enabled = id == "perspective";
                if enabled == app.perspective_view() {
                    return;
                }
                app.run("view.perspective", json!({ "enabled": enabled })).and_then(|result| {
                    app.ui.auto_ortho_faces = false;
                    self.fit_projection(app)?;
                    Ok(result)
                })
            }
            "whole" => {
                if whole_enabled(self) {
                    self.show_all(app);
                }
                return;
            }
            "parts" | "assembly" | "detail" | "locator" | "references" | "reference" | "hide-part" | "restore-hidden" => {
                self.context_command(app, id);
                return;
            }
            "count" | "summaries" | "note" | "appearance" | "auto" | "original" => {
                self.material_command(app, id);
                return;
            }
            "picture" => {
                self.save_picture(app);
                return;
            }
            "clean" => {
                app.show_clean(true);
                return;
            }
            "section.x" => section(app, [1.0, 0.0, 0.0]),
            "section.y" => section(app, [0.0, 1.0, 0.0]),
            "section.z" => section(app, [0.0, 0.0, 1.0]),
            "section.clear" => {
                close_display_dialog(app);
                app.run("inspect.section", json!({ "clear": true }))
            }
            "sop_look" => {
                self.toggle_sop_look(app);
                Ok(serde_json::Value::Null)
            }
            _ if STYLES.contains(&id) => app.run("view.visual_style", json!({ "style": id })),
            _ if id.starts_with("view.") || matches!(id, "inspect.measure" | "occurrence.properties") => {
                app.start(id);
                return;
            }
            _ => {
                let Some(show) = id.strip_prefix("others.") else { return };
                if self.focus.mode == Mode::Assembly {
                    return;
                }
                app.run("view.isolate_others", json!({ "show": show }))
            }
        };
        if let Err(error) = result {
            app.set_status(error, true);
        } else if id.starts_with("others.") {
            self.refresh_background(app);
        }
    }
}

/// Cut what is shown now through its middle.
fn section(app: &mut SolveApp, normal: [f64; 3]) -> Result<serde_json::Value, String> {
    let along = app
        .session
        .section
        .iter()
        .any(|plane| [plane.normal.x, plane.normal.y, plane.normal.z].iter().zip(normal).map(|(a, b)| a * b).sum::<f64>().abs() > 0.5);
    if along {
        // Already cut along this axis: keep the plane where the engineer put it.
        solidcraft_ui_egui::dialogs::edit_section(app);
        return Ok(serde_json::Value::Null);
    }
    close_display_dialog(app);
    let bounds = solidcraft_ui_egui::viewport::view_bounds(app);
    if bounds.is_empty() {
        return Err("没有可剖切的零件".into());
    }
    let centre = bounds.center();
    let result = app.run("inspect.section", json!({ "plane": { "origin": [centre.x, centre.y, centre.z], "normal": normal } }))?;
    solidcraft_ui_egui::dialogs::edit_section(app);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::tests::material;
    use solidcraft_engine::Sel;
    use solidcraft_ui_egui::{
        scenario::{Harness, handle_at},
        viewport,
    };
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn viewer_ribbon_assigns_each_command_to_one_tab_and_reaches_it_from_the_group_menu() -> Result<(), String> {
        let h = Harness::new();
        crate::art::install(&h.ctx);
        let v = Viewer::new(crate::art::Pictures::load(&h.ctx)?);
        let mut seen = std::collections::BTreeMap::new();
        for tab in 0..TABS.len() {
            for group in groups(&v, &h.app, tab) {
                let menu = rows(&group);
                for cmd in group.commands {
                    assert_eq!(seen.insert(cmd.id, tab), None, "duplicate {}", cmd.id);
                    assert!(menu.iter().any(|item| item.id == cmd.id && item.enabled == cmd.enabled));
                }
            }
        }
        for (tab, expected) in [
            (0, "view.fit normal whole picture clean viewbook parts assembly detail locator focus.work auto summaries"),
            (1, "inspect.measure box.select view.locate view.return count reference hide-part note label.reset view.save view.load"),
            (
                2,
                "shaded_with_edges shaded wireframe shaded_with_hidden_edges parallel perspective orbit.free orbit.level view.level roll.left roll.right dark view.compare others.transparent explode section.clear",
            ),
        ] {
            for id in expected.split_whitespace() {
                assert_eq!(seen.get(id), Some(&tab), "{id}");
            }
        }
        Ok(())
    }

    #[test]
    fn shrinking_the_ribbon_reserves_the_overflow_button_before_hiding_actions() {
        let buttons = [86., 86., 70., 118., 86.];
        for width in [338., 400., 459., 460., 490., 570., 660., 920.] {
            let n = quick_count(width, 240., &buttons, 58.);
            let more = if n < buttons.len() { 58. } else { 0. };
            assert!(240. + buttons[..n].iter().sum::<f32>() + more <= width);
            if width < 460. {
                assert_eq!(n, 0);
            }
        }
        assert_eq!(quick_count(920., 240., &buttons, 58.), buttons.len());
    }

    #[test]
    fn a_narrow_ribbon_keeps_tabs_clear_and_dispatches_overflow_actions() -> Result<(), String> {
        use solidcraft_ui_egui::scenario::rect_of;
        let mut h = Harness::new();
        crate::art::install(&h.ctx);
        let viewer = Rc::new(RefCell::new(Viewer::new(crate::art::Pictures::load(&h.ctx)?)));
        h.app.set_viewer(viewer.clone());
        h.app.home.open = false;
        viewer.borrow_mut().show(&mut h.app, vec![], json!({}));
        h.call("ui.resize", json!({"width":510, "height":720}));
        h.frames(3);
        let overflow = rect_of("dialog:button::更多").ok_or("missing overflow")?;
        assert!(overflow.right() <= 510.);
        for name in TABS {
            let tab = rect_of(&format!("toolbar_tab:{name}")).ok_or_else(|| format!("tab {name}"))?;
            assert!(!tab.intersects(overflow));
        }
        h.run(&json!([{"click":{"handle":"dialog:button::更多"}},{"frames":2},{"click":{"handle":"menu:viewbook"}}]))?;
        assert!(viewer.borrow().viewbook_open);
        h.call("ui.resize", json!({"width":1340,"height":820}));
        h.frames(3);
        assert!(handle_at("dialog:button::更多").is_none());
        h.run(&json!([{"click":{"handle":"ribbon:viewbook"}}]))?;
        assert!(!viewer.borrow().viewbook_open);
        for (index, name) in TABS.iter().enumerate().cycle().skip(1).take(TABS.len()) {
            h.run(&json!([{"click":{"handle":format!("tab:{name}")}},{"frames":2}]))?;
            assert_eq!(viewer.borrow().ribbon.tab, index);
        }
        Ok(())
    }

    #[test]
    fn assembly_disables_isolation_buttons_menus_and_commands() -> Result<(), String> {
        let mut h = Harness::new();
        crate::art::install(&h.ctx);
        let mut viewer = Viewer::new(crate::art::Pictures::load(&h.ctx)?);
        viewer.focus.mode = Mode::Assembly;
        h.app.preferences.isolate_others = IsolateShow::Transparent;
        let groups = groups(&viewer, &h.app, 2);
        let group = groups.iter().find(|group| group.commands.iter().any(|cmd| cmd.id == "others.hidden")).ok_or("missing isolation group")?;
        let menu = rows(group);
        for id in ["others.hidden", "others.transparent", "others.wireframe"] {
            let button = group.commands.iter().find(|cmd| cmd.id == id).ok_or("missing button")?;
            let item = menu.iter().find(|item| item.id == id).ok_or("missing menu action")?;
            assert!(!button.enabled && !button.pressed);
            assert!(!item.enabled && item.checked != Some(true));
            viewer.run_command(&mut h.app, id);
            assert_eq!(h.app.preferences.isolate_others, IsolateShow::Transparent);
        }
        viewer.focus.mode = Mode::Parts;
        viewer.run_command(&mut h.app, "others.wireframe");
        assert_eq!(h.app.preferences.isolate_others, IsolateShow::Wireframe);
        Ok(())
    }

    #[test]
    fn pending_part_pick_keeps_ribbon_commands_off_the_previous_part() -> Result<(), String> {
        let mut h = Harness::new();
        crate::art::install(&h.ctx);
        h.app.home.open = false;
        let first = h.app.run("component.create", json!({"name":"Part"}))?["occurrence"].as_u64().ok_or("first occurrence")?;
        h.app.run("solid.box", json!({"length":10,"width":10,"height":10,"corner":[0,0,0]}))?;
        let copy = h.app.run("occurrence.copy", json!({"occurrence":first,"translate":[30,0,0]}))?;
        let second = copy["occurrence"].as_u64().ok_or("second occurrence")?;
        h.app.run("component.activate", json!({"component":0}))?;
        let viewer = Rc::new(RefCell::new(Viewer::new(crate::art::Pictures::load(&h.ctx)?)));
        h.app.set_viewer(viewer.clone());
        let materials = || vec![material(1, "AA", "A", &[&first.to_string(), &second.to_string()])];
        viewer.borrow_mut().show(&mut h.app, materials(), json!({}));
        h.app.cam.set_view(solidcraft_viewport::StandardView::Top);
        h.app.fit_view();
        h.frames(3);
        assert!(viewer.borrow_mut().panel.select_exact(&materials(), "AA"));
        h.app.session.selection = vec![Sel::Occurrence { path: vec![first] }];
        let proj = viewport::projection(&h.app, h.app.viewport.rect.ok_or("viewport")?);
        let pos = proj.to_screen(solidcraft_engine::kernel::api::Vec3::new(35., 5., 10.)).ok_or("second projection")?;
        let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        h.frame_with(vec![egui::Event::PointerMoved(pos), button(true)]);
        // Stop at the release pass, before the next viewport poll can consume the worker's answer.
        h.ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        h.frame_with(vec![button(false)]);
        assert!(h.app.viewport.picking_part());
        assert_eq!(h.app.session.selection, [Sel::Occurrence { path: vec![first] }]);
        for (tab, id) in
            [(1, "occurrence.properties"), (0, "normal"), (1, "view.locate"), (1, "note"), (1, "reference"), (1, "hide-part"), (1, "count")]
        {
            let groups = groups(&viewer.borrow(), &h.app, tab);
            let group = groups.iter().find(|g| g.commands.iter().any(|c| c.id == id)).ok_or("missing group")?;
            assert!(!group.commands.iter().find(|c| c.id == id).unwrap().enabled, "{id}");
            assert!(!rows(group).iter().find(|item| item.id == id).unwrap().enabled, "{id}");
            viewer.borrow_mut().run_command(&mut h.app, id);
            assert!(h.app.viewport.picking_part() && !viewer.borrow().editing(), "{id}");
        }
        while h.app.viewport.picking_part() {
            std::thread::yield_now();
            h.frame();
        }
        assert_eq!(h.app.session.selection, [Sel::Occurrence { path: vec![second] }]);
        viewer.borrow_mut().run_command(&mut h.app, "note");
        assert!(viewer.borrow().editing());
        Ok(())
    }

    #[test]
    fn counting_temporarily_reveals_hidden_candidates_and_whole_preserves_both_drafts() -> Result<(), String> {
        let mut h = Harness::new();
        crate::art::install(&h.ctx);
        h.app.home.open = false;
        let mut component = |name: &str, x: i32| -> Result<u64, String> {
            let reply = h.app.run("component.create", json!({"name":name}))?;
            let id = reply["occurrence"].as_u64().ok_or("no occurrence")?;
            h.app.run("solid.box", json!({"length":10,"width":10,"height":10,"center":[x,0,0],"body_name":name}))?;
            h.app.run("component.activate", json!({"component":0}))?;
            Ok(id)
        };
        let first = component("First", 0)?;
        let second = component("Second", 30)?;
        let rows = || vec![material(1, "AA", "A", &[&first.to_string(), &second.to_string()])];
        let bodies = h.app.session.occurrence_bodies_shared(&[second], true).map_err(|e| e.to_string())?;
        let body = bodies.first().ok_or("missing candidate body")?;
        let viewer = Rc::new(RefCell::new(Viewer::new(crate::art::Pictures::load(&h.ctx)?)));
        h.app.set_viewer(viewer.clone());
        viewer.borrow_mut().show(&mut h.app, rows(), json!({}));
        h.app.fit_view();
        h.frames(3);
        let whole = |viewer: &Viewer, app: &SolveApp| {
            groups(viewer, app, 0).into_iter().flat_map(|group| group.commands).find(|cmd| cmd.id == "whole").map(|cmd| cmd.enabled)
        };
        {
            let mut viewer = viewer.borrow_mut();
            viewer.run_command(&mut h.app, "section.z");
            h.app.session.selection = vec![Sel::Occurrence { path: vec![second] }];
            viewer.run_command(&mut h.app, "hide-part");
            assert!(!viewport::section_planes(&h.app).is_empty());
            assert_eq!(h.app.session.display_opacity(body), 0.0);
            assert_eq!(whole(&viewer, &h.app), Some(true));
            h.app.session.selection = vec![Sel::Occurrence { path: vec![first] }];
            viewer.run_command(&mut h.app, "count");
            assert_eq!(whole(&viewer, &h.app), Some(false));
            viewer.run_command(&mut h.app, "whole");
            assert!(viewer.panel.counting() && viewer.focus.has_hidden());
            assert!(h.app.session.body_visible(body) && h.app.session.display_opacity(body) > 0.0);
        }
        h.frames(5);
        h.run(&json!([{"click":{"world":[31,-1,2]}},{"frames":3}]))?;
        assert!(matches!(h.app.session.selection.as_slice(), [Sel::Occurrence { path }] if path.as_slice() == [second]));
        viewer.borrow_mut().follow(&mut h.app, &h.ctx);
        // The desktop host routes Escape through Viewer::follow before the shell's shortcuts.
        let cancel = egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        let _ = h.ctx.run_ui(egui::RawInput { events: vec![cancel.clone()], ..Default::default() }, |ui| {
            viewer.borrow_mut().follow(&mut h.app, ui.ctx());
        });
        h.frames(3);
        let mut viewer = viewer.borrow_mut();
        assert!(!viewer.panel.counting() && viewer.focus.has_hidden());
        assert_eq!(h.app.session.display_opacity(body), 0.0);
        viewer.run_command(&mut h.app, "section.z");
        assert!(!viewport::section_planes(&h.app).is_empty());
        assert!(viewer.panel.select_exact(&rows(), "AA"));
        viewer.run_command(&mut h.app, "references");
        assert!(viewport::section_planes(&h.app).is_empty());
        assert_eq!(whole(&viewer, &h.app), Some(false));
        viewer.run_command(&mut h.app, "whole");
        assert!(viewer.focus.choosing() && viewer.panel.has_selection());
        let _ = h.ctx.run_ui(egui::RawInput { events: vec![cancel], ..Default::default() }, |ui| {
            viewer.follow(&mut h.app, ui.ctx());
        });
        assert!(!viewport::section_planes(&h.app).is_empty() && h.app.dialog.is_some());
        Ok(())
    }

    #[test]
    fn ribbon_section_opens_a_draggable_plane_and_clear_closes_it() -> Result<(), String> {
        let mut h = Harness::new();
        crate::art::install(&h.ctx);
        let viewer = Rc::new(RefCell::new(Viewer::new(crate::art::Pictures::load(&h.ctx)?)));
        h.app.home.open = false;
        h.app.run("solid.box", json!({"length":60,"width":40,"height":20,"center":[30,20,10],"operation":"new"}))?;
        h.app.set_viewer(viewer.clone());
        h.app.fit_view();
        h.frames(5);
        viewer.borrow_mut().run_command(&mut h.app, "section.z");
        h.frames(4);
        let arrow = handle_at("arrow").ok_or("section arrow missing")?;
        let center = viewport::section_planes(&h.app).first().ok_or("no plane")?.origin.z;
        h.run(&json!([
            {"move":[arrow.x,arrow.y]},
            {"drag":[[arrow.x,arrow.y],[arrow.x,arrow.y-48.0]],"steps":12},
            {"frames":3}
        ]))?;
        let moved = viewport::section_planes(&h.app).first().ok_or("lost plane")?.origin.z;
        assert!((center - moved).abs() > 0.01, "section did not move from {center} to {moved}");
        h.app.show_clean(true);
        h.frames(3);
        assert!(h.app.is_clean());
        assert!(handle_at("arrow").is_none());
        assert!(!h.app.origin_visible());
        assert!(h.app.highlighted().is_empty());
        let clean = viewport::section_planes(&h.app).first().ok_or("lost plane in clean view")?.origin.z;
        assert!((clean - moved).abs() < 1e-6);
        h.app.show_clean(false);
        h.frames(3);
        let arrow = handle_at("arrow").ok_or("section arrow did not return")?;
        let restored = viewport::section_planes(&h.app).first().ok_or("lost plane after clean view")?.origin.z;
        assert!((restored - moved).abs() < 1e-6);
        h.run(&json!([
            {"move":[arrow.x,arrow.y]},
            {"drag":[[arrow.x,arrow.y],[arrow.x,arrow.y+24.0]],"steps":8},
            {"frames":3}
        ]))?;
        let edited = viewport::section_planes(&h.app).first().ok_or("lost plane after editing")?.origin.z;
        assert!((edited - moved).abs() > 0.01, "section no longer editable after clean view");
        viewer.borrow_mut().run_command(&mut h.app, "section.clear");
        h.frames(2);
        assert!(h.app.dialog.is_none());
        assert!(viewport::section_planes(&h.app).is_empty());
        Ok(())
    }
}
