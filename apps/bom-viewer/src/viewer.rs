//! What the shell shows for a BOM and its assembly: the start page, the BOM panel, the File menu
//! and the review notices over the 3D view.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

use egui::{Align, Id, Key, Layout, Modifiers, Pos2, Rect, Ui, UiBuilder};
use solidcraft_engine::Sel;
use solidcraft_engine::doc::progress::{Progress, watch};
use solidcraft_theme::Tokens;
use solidcraft_ui_egui::starting::{Poll, Worker};
use solidcraft_ui_egui::{SolveApp, dialogs, timeline, viewer};
use solidcraft_ui_kit::{self as kit, BackingTooltipExt as _, Container, Item, Menu, MenuAnchor};
use sop_model::ViewerMaterial;

use crate::panel::{BoxHit, Panel, Picked, ViewRequest, rows_of};
use crate::{TITLE, art, import, ribbon, start};
use solidcraft_engine::schema::view_navigation::IsolateShow;

#[cfg(feature = "bench-view")]
pub(crate) mod bench;
mod compare;
mod positions;
mod snapshot;

#[path = "context.rs"]
mod context;
#[path = "locator.rs"]
mod locator;
pub(crate) use context::Mode;

const NOTICE_WIDTH: f32 = 520.0;
const STATUS_HEIGHT: f32 = 44.0;

/// Keep room for a legible count of the rows omitted from a clean picture.
fn review_lines(ui: &mut Ui, warnings: &[String], height: f32) {
    let t = Tokens::get();
    let width = ui.available_width().max(1.0);
    let font = egui::FontId::proportional(t.font_small);
    let gap = t.space_4;
    ui.spacing_mut().item_spacing.y = gap;
    let count_height = ui.painter().layout_no_wrap("另有 1 项待复核".into(), font.clone(), t.text).size().y;
    let mut left = height;
    for (i, warning) in warnings.iter().enumerate() {
        let reserve = if i + 1 < warnings.len() { count_height + gap } else { 0.0 };
        let line = ui.painter().layout(warning.clone(), font.clone(), t.text, width);
        if line.size().y + reserve > left {
            if i == 0 && left >= count_height + reserve {
                ui.add(egui::Label::new(egui::RichText::new(warning).font(font.clone()).color(t.text)).truncate());
            }
            let omitted = warnings.len() - i - usize::from(i == 0 && left >= count_height + reserve);
            if omitted > 0 {
                let summary = if omitted == warnings.len() { format!("{omitted} 项待复核") } else { format!("另有 {omitted} 项待复核") };
                ui.add(egui::Label::new(egui::RichText::new(summary).font(font).color(t.text)).truncate());
            }
            break;
        }
        left -= line.size().y + gap;
        ui.add(egui::Label::new(line));
    }
}

pub struct Loading {
    result: Receiver<Result<import::Loaded, String>>,
    pub progress: Arc<Progress>,
    pub start: Instant,
}

// A counting or background preview can replace the viewport for several frames. Roll back
// to the last completed display instead of treating that draft as a successfully shown BOM.
struct Display {
    visibility: solidcraft_engine::Visibility,
    focus: context::Focus,
    others: IsolateShow,
}
/// Apply 360-degree free arcball orbit (with Alt dial-roll) or level turntable orbit.
pub fn apply_orbit_style(app: &mut SolveApp, free: bool) {
    app.preferences.navigation.free_orbit = free;
    app.preferences.navigation.arcball_orbit = free;
    app.preferences.navigation.roll_key = if free { "alt" } else { "none" }.into();
    app.preferences.navigation.mark_orbit_point = false;
}

struct PendingBox {
    hits: Vec<BoxHit>,
    crossing: bool,
}

pub struct Viewer {
    pub step: Option<PathBuf>,
    pub bom: Option<PathBuf>,
    pub loading: Option<Loading>,
    pub error: String,
    pub recent: start::Recent,
    /// Whether an assembly is open behind the start page.
    pub opened: bool,
    query: Option<String>,
    rows: Vec<ViewerMaterial>,
    source: Option<import::Source>,
    viewport: [u32; 2],
    comparison: Option<compare::Comparison>,
    import_warning: Option<String>,
    positions: Option<positions::Positions>,
    pub(crate) panel: Panel,
    pub(crate) focus: context::Focus,
    locator: locator::Locator,
    title: String,
    /// The placements the view was last asked to show alone.
    shown: BTreeSet<String>,
    display_error: Option<String>,
    committed: Option<Display>,
    /// A deferred pick must not redirect a visible menu to another placement.
    menu: Option<(Pos2, bool, Sel)>,
    box_pending: Option<PendingBox>,
    picture: Option<Picture>,
    writing: Option<Worker<Result<PathBuf, String>>>,
    pub art: art::Pictures,
    pub ribbon: ribbon::State,
}

/// A picture being saved: the window shows the view alone, is drawn, and is captured.
struct Picture {
    path: PathBuf,
    replace: bool,
    selection: Vec<Sel>,
    clean: bool,
    /// The window's dark look and the view's background, put back afterwards.
    look: (bool, Option<[u8; 3]>),
    /// Frames drawn since the view stands alone.
    frames: u8,
    framing: Option<Framing>,
    shot: Option<Receiver<Arc<egui::ColorImage>>>,
}

#[derive(PartialEq)]
struct Framing {
    camera: solidcraft_viewport::Camera,
    section: Vec<solidcraft_engine::SectionPlane>,
    pixels_per_point: f32,
    rect: Option<Rect>,
    revision: u64,
}

impl Picture {
    fn restart(&mut self) {
        self.frames = 0;
        self.shot = None;
    }
}

impl Viewer {
    pub fn new(art: art::Pictures) -> Self {
        Self {
            step: None,
            bom: None,
            loading: None,
            error: String::new(),
            recent: start::Recent::read(),
            opened: false,
            query: None,
            rows: Vec::new(),
            source: None,
            viewport: [0; 2],
            comparison: None,
            import_warning: None,
            positions: None,
            panel: Panel::default(),
            focus: context::Focus::default(),
            locator: locator::Locator::default(),
            title: String::new(),
            shown: BTreeSet::new(),
            display_error: None,
            committed: None,
            menu: None,
            box_pending: None,
            picture: None,
            writing: None,
            art,
            ribbon: ribbon::State::default(),
        }
    }

    /// Take one STEP file, one BOM, or both.
    pub fn choose(&mut self, files: impl IntoIterator<Item = PathBuf>) {
        let (mut step, mut bom) = (None, None);
        for path in files {
            let extension = path.extension().and_then(|text| text.to_str()).unwrap_or_default().to_ascii_lowercase();
            match extension.as_str() {
                "step" | "stp" if step.is_none() => step = Some(path),
                "xls" | "xlsx" if bom.is_none() => bom = Some(path),
                _ => {
                    self.error = "每次只能放入一份 STEP 和一份生产物料清单".into();
                    return;
                }
            }
        }
        self.error.clear();
        self.step = step.or(self.step.take());
        self.bom = bom.or(self.bom.take());
    }

    pub fn drop_files(&mut self, app: &mut SolveApp, ctx: &egui::Context, files: impl IntoIterator<Item = PathBuf>) {
        self.cancel_picture(app);
        if self.loading.is_some() {
            return;
        }
        if self.editing() {
            app.set_status("请先完成点选或标注".to_owned(), true);
            return;
        }
        let files: Vec<PathBuf> = files.into_iter().collect();
        if let [file] = files.as_slice() {
            let ext = file.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
            if self.opened && !app.home.open {
                match ext.as_str() {
                    "xls" | "xlsx" => return self.change_bom(app, ctx, Some(file.clone())),
                    "json" => return self.read_view(app, file),
                    _ => {}
                }
            }
        }
        if !app.home.open {
            self.step = None;
            self.bom = None;
        }
        app.home.open = true;
        self.choose(files);
        if self.step.is_some() && self.error.is_empty() {
            self.load(ctx);
        }
    }

    pub fn open_pair(&mut self, (step, bom): start::Pair, query: Option<String>, ctx: &egui::Context) {
        (self.step, self.bom) = (None, None);
        self.choose(std::iter::once(step).chain(bom));
        if self.error.is_empty() {
            self.load(ctx);
            if self.loading.is_some() {
                self.query = query;
            }
        }
    }

    /// Read the chosen pair on a worker; the open assembly stays until it is ready.
    pub fn load(&mut self, ctx: &egui::Context) {
        self.start_load(ctx, None);
    }

    fn change_bom(&mut self, app: &mut SolveApp, ctx: &egui::Context, bom: Option<PathBuf>) {
        if self.editing() || self.picture.is_some() || self.loading.is_some() {
            app.set_status("请先完成点选、标注或存图".to_owned(), true);
            return;
        }
        let Some(source) = &self.source else { return };
        if app.is_loading_parts() {
            app.set_status("装配仍在加载".to_owned(), false);
            return;
        }
        let assembly = source.assembly.clone();
        self.step = Some(assembly.step.clone());
        self.bom = bom;
        app.home.open = true;
        self.start_load(ctx, Some(assembly));
    }

    fn start_load(&mut self, ctx: &egui::Context, current: Option<Arc<import::Assembly>>) {
        let bom = self.bom.clone();
        let Some(step) = self.step.clone() else {
            self.error = "缺少 STEP 装配图".into();
            return;
        };
        for path in std::iter::once(&step).chain(&bom) {
            if !path.is_file() {
                self.load_failed(format!("找不到文件：{}", path.display()));
                return;
            }
        }
        self.cancel();
        self.error.clear();
        self.query = None;
        let (send, receive) = mpsc::channel();
        let progress = Arc::new(Progress::default());
        let (paint, worker) = (ctx.clone(), progress.clone());
        let spawned = std::thread::Builder::new().name("assembly-import".into()).stack_size(32 * 1024 * 1024).spawn(move || {
            // The window may have stopped waiting: a cancelled load has no receiver.
            let _ = send.send(watch(worker, || import::load(&step, bom.as_deref(), current)));
            paint.request_repaint();
        });
        match spawned {
            Ok(_) => self.loading = Some(Loading { result: receive, progress, start: Instant::now() }),
            Err(error) => self.load_failed(error.to_string()),
        }
    }

    pub fn cancel(&mut self) {
        if let Some(job) = self.loading.take() {
            job.progress.cancel();
            self.clear_request();
        }
    }

    fn clear_request(&mut self) {
        self.step = None;
        self.bom = None;
        self.query = None;
    }

    pub fn load_failed(&mut self, error: String) {
        self.clear_request();
        self.error = error;
    }

    pub fn poll(&mut self) -> Option<import::Loaded> {
        let result = match self.loading.as_ref()?.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("装配读取线程已退出".to_owned()),
        };
        self.loading = None;
        result.map_err(|error| self.load_failed(error)).ok()
    }

    pub fn replace_materials(&mut self, app: &mut SolveApp, materials: import::Materials) {
        if !self.prepare_display(app) {
            return;
        }
        let refit = app.session.visibility.before_isolate.is_some();
        if refit && let Err(error) = import::isolate(&mut app.session, &BTreeSet::new()) {
            self.error = error;
            return;
        }
        if let Err(error) = self.focus.reset(app) {
            self.display_failed(app, error);
            return;
        }
        self.panel.original_colours();
        self.panel.clear();
        self.panel.refresh_colours(app, true);
        app.set_viewer_colours(BTreeMap::new());
        app.cancel_view_animation();
        app.session.clear_selection();
        app.show_clean(false);
        app.home.open = false;
        if refit {
            app.fit_view();
        }
        self.adopt(app, materials, None);
    }

    pub fn adopt(&mut self, app: &mut SolveApp, materials: import::Materials, report: Option<serde_json::Value>) {
        self.source = Some(materials.source);
        self.show(app, materials.rows, report.unwrap_or_default());
    }

    /// Take over an assembly the shell has just opened.
    pub fn show(&mut self, app: &mut SolveApp, rows: Vec<ViewerMaterial>, report: serde_json::Value) {
        // The next assembly is chosen afresh: the last BOM is not its own.
        let (step, bom) = (self.step.take(), self.bom.take());
        self.title = match bom.as_deref().and_then(|path| path.file_stem()) {
            Some(name) => format!("{} · {} 行", name.to_string_lossy(), rows.len()),
            None if rows.is_empty() => "单零件".into(),
            None => format!("零件清单 · {} 种", rows.len()),
        };
        self.positions = None;
        self.comparison = None;
        self.viewport = [0; 2];
        self.rows = rows;
        self.panel = Panel::new(bom.is_some());
        self.panel.assembly(app);
        self.display_error = None;
        self.focus = context::Focus::default();
        self.locator = locator::Locator::default();
        (self.shown, self.menu) = Default::default();
        self.committed = None;
        self.box_pending = None;
        self.remember_display(app);
        self.opened = true;
        if !report.is_null() {
            self.import_warning = timeline::import_warning_status(app, &report);
        }
        if let Some(query) = self.query.take()
            && self.panel.select_exact(&self.rows, &query)
        {
            self.isolate(app);
        }
        if let (Some(step), Some(source)) = (step, &self.source) {
            self.recent.remember((step, bom), source.assembly.sha256.clone());
        }
    }

    /// Before each frame: the viewer's keys, and what the shell changed in the last one.
    pub fn follow(&mut self, app: &mut SolveApp, ctx: &egui::Context) {
        if app.home.open || self.picture.is_some() || ctx.input(|i| i.key_pressed(Key::Escape)) {
            app.viewport.cancel_part_pick();
        }
        let box_ready = !app.home.open && !app.is_clean() && !app.is_loading_parts() && app.dialog.is_none() && !self.editing() && self.picture.is_none();
        app.set_viewer_box_enabled(box_ready);
        if !box_ready {
            self.clear_box_pending(app);
        }
        if let Some(pick) = app.take_viewer_box_pick() {
            if pick.paths.is_empty() {
                self.clear_box_pending(app);
                app.set_status("框内没有可见零件（从右向左拖可交叉框选）".to_owned(), false);
            } else {
                self.box_pending = Some(self.build_pending_box(app, pick.paths, pick.crossing));
            }
            ctx.request_repaint();
        }
        if self.box_pending.is_some() && !app.home.open && !app.is_clean() && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            self.clear_box_pending(app);
            ctx.request_repaint();
        }
        if self.focus.choosing() {
            self.follow_references(app, ctx);
        } else if self.panel.counting() {
            if !app.home.open && !app.is_clean() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.panel.finish_count(false);
                self.isolate(app);
                ctx.request_repaint();
            } else if let Some(part) = picked(app) {
                self.panel.count_pick(&part.path);
                app.session.selection.clear();
                ctx.request_repaint();
            }
        } else if app.session.visibility.before_isolate.is_none() && !self.shown.is_empty() {
            self.return_to_group(app);
            self.panel.clear();
            if let Err(error) = self.focus.reset(app) {
                app.set_status(error, true);
            }
            self.shown.clear();
            self.panel.mute_background(false);
            self.panel.locate_in_assembly(false);
            self.remember_display(app);
            self.panel.refresh_colours(app, true);
        }
        if self.panel.refresh_colours(app, false) {
            ctx.request_repaint();
        }
        if !app.home.open && ctx.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::F)) {
            app.show_clean(false);
            self.panel.find();
        }
        if !app.home.open && self.picture.is_none() && !app.is_loading_parts() && !self.editing() {
            self.position_keys(app, ctx);
            let no_text_focus = ctx.memory(|memory| memory.focused().is_none());
            if no_text_focus
                && self.panel.can_undo_selection()
                && ctx.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Z))
                && self.panel.undo_selection()
            {
                self.box_pending = None;
                self.isolate(app);
                ctx.request_repaint();
            }
            if !app.is_clean()
                && app.dialog.is_none()
                && no_text_focus
                && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::B))
            {
                self.toggle_box_mode(app);
                ctx.request_repaint();
            }
            if ctx.input_mut(|input| input.consume_key(Modifiers::ALT, Key::V)) {
                self.compare_view(app);
                ctx.request_repaint();
            }
            if ctx.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::B)) {
                self.run_row(app, ctx, "bom.change");
            }
            if ctx.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::S)) {
                self.save_view(app);
            }
            if ctx.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::L)) {
                self.load_view(app);
            }
        }
        if self.loading.is_none() && ctx.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::O)) {
            self.cancel_picture(app);
            if app.home.open {
                self.pick_direct(ctx);
            } else {
                self.run_row(app, ctx, "open");
            }
        }
    }

    pub(crate) fn editing(&self) -> bool {
        self.panel.counting() || self.panel.editing() || self.focus.choosing()
    }

    pub(crate) fn toggle_orbit_mode(&mut self, app: &mut SolveApp) {
        let free = !app.preferences.navigation.free_orbit;
        apply_orbit_style(app, free);
        if !free {
            let _ = app.run("view.level", serde_json::json!({}));
        }
        if let Err(error) = start::set_free_orbit(free) {
            app.set_status(format!("旋转偏好保存失败：{error}"), true);
        }
    }

    pub(crate) fn toggle_box_mode(&mut self, app: &mut SolveApp) {
        if self.editing() || app.is_loading_parts() {
            return;
        }
        let next = !app.viewer_box_mode();
        app.set_viewer_box_mode(next);
        if !next {
            self.clear_box_pending(app);
        }
    }

    fn clear_box_pending(&mut self, app: &mut SolveApp) {
        if self.box_pending.take().is_some() {
            app.session.selection.clear();
        }
    }

    fn build_pending_box(&self, app: &SolveApp, paths: Vec<Vec<u64>>, crossing: bool) -> PendingBox {
        let mut hits = Vec::with_capacity(paths.len());
        for raw in paths {
            let path = raw.iter().map(u64::to_string).collect::<Vec<_>>().join("/");
            let name = app
                .session
                .occurrence_placement(&raw)
                .map(|placement| placement.name)
                .unwrap_or_else(|_| raw.last().and_then(|&id| self.panel.name_of(id)).unwrap_or("零件").to_owned());
            let matched_rows = rows_of(&self.rows, &path);
            hits.push(BoxHit { path, rows: matched_rows, name });
        }
        PendingBox { hits, crossing }
    }

    fn viewport_controls_bar(&mut self, app: &mut SolveApp, ui: &mut Ui, view: Rect) {
        let t = Tokens::get();
        let bar_w = 198.0_f32.min((view.width() - t.space_16).max(120.0));
        let bar_h = (t.control_height + t.space_8).max(32.0);
        let rect = if let Some(nav) = app.viewer_navigation_rect() {
            if nav.right() + t.space_8 + bar_w <= view.right() - t.space_8 {
                let top = (nav.center().y - bar_h * 0.5).clamp(view.top() + t.space_4, (view.bottom() - bar_h - t.space_4).max(view.top()));
                Rect::from_min_size(egui::pos2(nav.right() + t.space_8, top), egui::vec2(bar_w, bar_h))
            } else {
                let left = (view.center().x - bar_w * 0.5).max(view.left() + t.space_8);
                let top = (nav.top() - bar_h - t.space_6).max(view.top() + t.space_8);
                Rect::from_min_size(egui::pos2(left, top), egui::vec2(bar_w, bar_h))
            }
        } else {
            let left = (view.center().x - bar_w * 0.5).max(view.left() + t.space_8);
            let top = (view.bottom() - bar_h - t.space_12).max(view.top() + t.space_8);
            Rect::from_min_size(egui::pos2(left, top), egui::vec2(bar_w, bar_h))
        };
        let mut bar = ui.new_child(UiBuilder::new().id_salt("viewer-quick-bar").max_rect(rect).layout(Layout::left_to_right(Align::Center)));
        let shown = Container::completion_notice_frame(ui.ctx())
            .inner_margin(egui::Margin::symmetric(t.space_6 as i8, t.space_2 as i8))
            .show(&mut bar, |ui| {
                ui.spacing_mut().item_spacing.x = t.space_4;
                let free = app.preferences.navigation.free_orbit;
                let orbit_style = if free { kit::Button::SmallSelected } else { kit::Button::Small };
                let orbit_label = if free { "360°自由" } else { "水平转台" };
                if kit::button(ui, orbit_label, orbit_style).backing_on_hover_text("切换 360° 自由旋转与水平转台（Alt+左键可滚转）").clicked() {
                    self.toggle_orbit_mode(app);
                }
                if kit::button(ui, "摆正", kit::Button::Small).backing_on_hover_text("保持观察方向，将画面滚转角归零").clicked() {
                    let _ = app.run("view.level", serde_json::json!({}));
                }
                let box_on = app.viewer_box_mode();
                let box_style = if box_on { kit::Button::SmallSelected } else { kit::Button::Small };
                let box_enabled = !self.editing() && !app.is_loading_parts();
                if ui
                    .add_enabled_ui(box_enabled, |ui| kit::button(ui, "框选", box_style))
                    .inner
                    .backing_on_hover_text("框选组合 (B)：左→右窗口全包，右→左交叉框选；也可随时 Shift+左键拖拽")
                    .clicked()
                {
                    self.toggle_box_mode(app);
                }
            });
        app.register_viewer_overlay(shown.response.rect);
    }

    fn compass_roll_bar(&mut self, app: &mut SolveApp, ui: &mut Ui, view: Rect) {
        let t = Tokens::get();
        let width = 104.0;
        let height = (t.control_height + t.space_4).max(26.0);
        let rect = if let Some(compass) = app.viewer_compass_rect() {
            let left = (compass.center().x - width * 0.5).clamp(view.left() + t.space_4, (view.right() - width - t.space_4).max(view.left()));
            let top = (compass.bottom() + t.space_4).min((view.bottom() - height - t.space_8).max(view.top()));
            Rect::from_min_size(egui::pos2(left, top), egui::vec2(width, height))
        } else {
            Rect::from_min_size(egui::pos2((view.right() - width - t.space_12).max(view.left()), view.top() + 88.0), egui::vec2(width, height))
        };
        let mut chip = ui.new_child(UiBuilder::new().id_salt("viewer-compass-roll").max_rect(rect).layout(Layout::left_to_right(Align::Center)));
        let shown = Container::completion_notice_frame(ui.ctx())
            .inner_margin(egui::Margin::symmetric(t.space_4 as i8, t.space_2 as i8))
            .show(&mut chip, |ui| {
                ui.spacing_mut().item_spacing.x = t.space_4;
                if kit::button(ui, "↺15°", kit::Button::Small).backing_on_hover_text("逆时针平面滚转 15°").clicked() {
                    if !app.preferences.navigation.free_orbit {
                        apply_orbit_style(app, true);
                        let _ = start::set_free_orbit(true);
                    }
                    app.roll_viewer_view(-15.0);
                }
                if kit::button(ui, "↻15°", kit::Button::Small).backing_on_hover_text("顺时针平面滚转 15°").clicked() {
                    if !app.preferences.navigation.free_orbit {
                        apply_orbit_style(app, true);
                        let _ = start::set_free_orbit(true);
                    }
                    app.roll_viewer_view(15.0);
                }
            });
        app.register_viewer_overlay(shown.response.rect);
    }

    fn box_pick_bar(&mut self, app: &mut SolveApp, ui: &mut Ui, view: Rect) {
        let Some(pending) = self.box_pending.as_ref() else { return };
        let t = Tokens::get();
        let total = pending.hits.len();
        let extra_count = pending.hits.iter().filter(|hit| hit.rows.is_empty()).count();
        let bom_hit_count = total - extra_count;
        let affected_rows: BTreeSet<u32> = pending.hits.iter().flat_map(|hit| hit.rows.iter().copied()).collect();
        let full_row_positions: usize = self
            .rows
            .iter()
            .filter(|row| affected_rows.contains(&row.bom_row))
            .map(|row| row.candidates.iter().flat_map(|group| &group.occurrences).collect::<BTreeSet<_>>().len())
            .sum();
        let any_selected = pending.hits.iter().any(|hit| self.panel.box_hit_selected(&self.rows, hit));
        let crossing = pending.crossing;

        let nav_top = app.viewer_navigation_rect().map_or(view.bottom() - t.space_12, |nav| nav.top());
        let width = 470.0_f32.min((view.width() - t.space_24).max(260.0));
        let height = 74.0;
        let left = (view.center().x - width * 0.5).max(view.left() + t.space_12);
        let top = (nav_top - height - t.space_12).max(view.top() + STATUS_HEIGHT + t.space_8);
        let area = Rect::from_min_size(egui::pos2(left, top), egui::vec2(width, height));
        let mut action = None;
        let mut card = ui.new_child(UiBuilder::new().id_salt("viewer-box-actions").max_rect(area).layout(Layout::top_down(Align::Min)));
        let shown = Container::completion_notice_frame(ui.ctx())
            .inner_margin(egui::Margin::symmetric(t.space_10 as i8, t.space_6 as i8))
            .show(&mut card, |ui| {
                ui.horizontal(|ui| {
                    let summary = if extra_count > 0 {
                        format!("框选命中 {total} 处（含 {extra_count} 件清单外）")
                    } else {
                        format!("框选命中 {total} 处")
                    };
                    kit::text(ui, &summary, kit::Text::Inline);
                    kit::settings_state_badge(
                        ui,
                        if crossing { "交叉框选" } else { "窗口全包" },
                        if crossing { kit::SettingsBadgeTone::Success } else { kit::SettingsBadgeTone::Accent },
                    );
                });
                ui.add_space(t.space_4);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = t.space_6;
                    if kit::primary_button(ui, &format!("仅看这 {total} 处")).clicked() {
                        action = Some("only");
                    }
                    if kit::button(ui, "加入组合", kit::Button::Small).clicked() {
                        action = Some("add");
                    }
                    if !affected_rows.is_empty()
                        && full_row_positions > bom_hit_count
                        && kit::button(ui, format!("按整行 BOM 选 ({full_row_positions} 处)"), kit::Button::Small).clicked()
                    {
                        action = Some("rows");
                    }
                    if any_selected && kit::button(ui, "移出组合", kit::Button::Small).clicked() {
                        action = Some("remove");
                    }
                    if kit::button(ui, "取消", kit::Button::Small).clicked() {
                        action = Some("cancel");
                    }
                });
            });
        app.register_viewer_overlay(shown.response.rect);
        let Some(chosen) = action else { return };
        let Some(pending) = self.box_pending.take() else { return };
        let changed = match chosen {
            "only" => self.panel.apply_box_local(&self.rows, &pending.hits, true, true),
            "add" => self.panel.apply_box_local(&self.rows, &pending.hits, false, false),
            "rows" => self.panel.apply_box_rows(&self.rows, &pending.hits),
            "remove" => self.panel.remove_box_hits(&self.rows, &pending.hits),
            _ => false,
        };
        if changed {
            self.update_selection(app, true);
        } else {
            app.session.selection.clear();
        }
        ui.ctx().request_repaint();
    }

    pub(crate) fn material_command(&mut self, app: &mut SolveApp, id: &str) {
        if self.panel.editing() || self.panel.counting() {
            return;
        }
        app.viewport.cancel_part_pick();
        match id {
            "count" => {
                if self.panel.begin_count(&self.rows, picked(app).as_ref()) {
                    self.isolate(app);
                }
            }
            "note" => self.panel.edit_note(app),
            "summaries" => self.panel.toggle_summaries(),
            "appearance" => self.panel.edit_appearance(),
            "auto" | "original" => {
                if id == "original" {
                    self.panel.original_colours();
                } else {
                    self.panel.auto_colours(!self.panel.automatic());
                }
                app.session.selection.clear();
                self.panel.refresh_colours(app, false);
            }
            _ => {}
        }
    }

    fn picture_overlays(&mut self, app: &mut SolveApp, ui: &Ui, view: Rect, top: f32) {
        let inset = if self.focus.local_inset(&self.panel) { self.locator.draw(app, &self.panel, ui, view, top) } else { None };
        self.panel.draw_labels(app, ui, view, top, &self.rows, inset);
    }

    pub fn show_all(&mut self, app: &mut SolveApp) {
        if self.panel.counting() || self.panel.editing() || self.focus.choosing() {
            return;
        }
        self.box_pending = None;
        if let Err(error) = self.focus.reset(app) {
            app.set_status(error, true);
            return;
        }
        self.panel.clear();
        self.isolate(app);
    }

    pub fn saving_picture(&self) -> bool {
        self.picture.is_some() || self.writing.is_some()
    }

    pub fn save_picture(&mut self, app: &mut SolveApp) {
        if self.saving_picture() || self.loading.is_some() || app.home.open {
            return;
        }
        if let Some(error) = &self.display_error {
            app.set_status(format!("显示未更新，无法存图：{error}"), true);
            return;
        }
        if self.panel.counting() || self.panel.editing() || self.focus.choosing() {
            app.set_status("请先完成点选或标注", true);
            return;
        }
        let name = format!("{}.png", self.panel.picture_name(&self.rows, &app.session.doc.name));
        let Some(path) = rfd::FileDialog::new().add_filter("PNG 图片", &["png"]).set_file_name(name).save_file() else { return };
        self.start_picture(app, path);
    }

    fn start_picture(&mut self, app: &mut SolveApp, path: PathBuf) {
        if !path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("png")) {
            app.set_status("请使用 .png 文件保存图片".to_owned(), true);
            return;
        }
        if let Err(error) = self.check_destination(&path) {
            app.set_status(error, true);
            return;
        }
        self.begin_picture(app, path);
    }

    fn begin_picture(&mut self, app: &mut SolveApp, path: PathBuf) {
        let replace = match path.try_exists() {
            Ok(exists) => exists,
            Err(error) => return app.set_status(format!("无法核对保存位置：{error}"), true),
        };
        app.viewport.cancel_part_pick();
        self.box_pending = None;
        // A picked part is drawn in the selection colour.
        let selection = std::mem::take(&mut app.session.selection);
        let clean = app.is_clean();
        let look = (app.ui.dark, app.preferences.viewport_background);
        (app.ui.dark, app.preferences.viewport_background) = (false, Some([255; 3]));
        self.picture = Some(Picture { path, replace, selection, clean, look, frames: 0, framing: None, shot: None });
        app.show_clean(true);
    }

    pub fn upload_failed(&mut self, app: &mut SolveApp, error: String) {
        self.end_picture(app);
        app.viewport.cancel_part_pick();
        self.error = format!("模型显示失败：{}", viewer::plain(&error));
        app.home.open = true;
    }

    fn end_picture(&mut self, app: &mut SolveApp) {
        if let Some(picture) = self.picture.take() {
            (app.ui.dark, app.preferences.viewport_background) = picture.look;
            app.session.selection = picture.selection;
            app.show_clean(picture.clean);
        }
    }

    fn cancel_picture(&mut self, app: &mut SolveApp) {
        if self.picture.is_some() {
            self.end_picture(app);
            app.set_status("已取消保存图片", false);
        }
    }

    /// While a picture is taken the pointer is away: no part is drawn as pointed at.
    pub fn hold_pointer(&self, raw: &mut egui::RawInput) {
        if self.picture.is_some() {
            raw.events.retain(|event| !matches!(event, egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. }));
            raw.events.push(egui::Event::PointerGone);
        }
    }

    /// True only on the frame the new image reached its destination.
    pub fn poll_picture_write(&mut self, app: &mut SolveApp, ctx: &egui::Context) -> bool {
        let Some(worker) = &self.writing else { return false };
        let result = match worker.poll() {
            Poll::Running => {
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
                return false;
            }
            Poll::Done(result) => result,
            Poll::Failed => Err("图片写入线程已退出".to_owned()),
        };
        self.writing = None;
        match result {
            Ok(path) => {
                app.set_status(format!("已保存 {}", path.display()), false);
                true
            }
            Err(error) => {
                solidcraft_engine::note!("picture write failed: {error}");
                app.set_status(format!("图片保存失败：{error}"), true);
                false
            }
        }
    }

    pub fn take_picture(&mut self, app: &mut SolveApp, ctx: &egui::Context) {
        /// The view is laid out in the first frame alone and drawn at its size in the next.
        const SETTLE: u8 = 3;
        let Some(picture) = &mut self.picture else { return };
        // Even if the GPU has already returned the old frame, leaving clean view cancels its write.
        if app.home.open
            || !app.is_clean()
            || ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape) || input.consume_key(Modifiers::NONE, Key::F11))
        {
            self.cancel_picture(app);
            return;
        }
        ctx.request_repaint();
        if app.is_loading_parts() {
            picture.restart();
            return;
        }
        let framing = Framing {
            camera: solidcraft_viewport::Camera { fov: app.view_fov(), ..app.cam },
            section: solidcraft_ui_egui::viewport::section_planes(app),
            pixels_per_point: ctx.pixels_per_point(),
            rect: app.viewport.rect,
            revision: app.session.revision,
        };
        if picture.framing.as_ref() != Some(&framing) {
            picture.restart();
            picture.framing = Some(framing);
        }
        match self.panel.label_progress() {
            Ok(false) => {
                picture.restart();
                return;
            }
            Err(message) => {
                app.set_status(format!("图片未保存，标注定位失败：{message}"), true);
                self.end_picture(app);
                return;
            }
            Ok(true) => {}
        }
        if self.focus.local_inset(&self.panel) {
            if let Some(error) = &self.locator.error {
                app.set_status(format!("图片未保存，整机定位失败：{error}"), true);
                self.end_picture(app);
                return;
            }
            if !self.locator.ready(app, &self.panel) {
                picture.restart();
                return;
            }
        }
        match app.viewer_picture_ready(ctx) {
            Ok(false) => {
                picture.restart();
                return;
            }
            Err(error) => {
                app.set_status(format!("图片未保存，模型显示不完整：{error}"), true);
                self.end_picture(app);
                return;
            }
            Ok(true) => {}
        }
        let Some(shot) = &picture.shot else {
            picture.frames += 1;
            if picture.frames == SETTLE {
                let (send, shot) = mpsc::channel();
                picture.shot = Some(shot);
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
                    // Nobody waits once the picture is dropped.
                    let _ = send.send(image);
                })));
            }
            return;
        };
        let image = match shot.try_recv() {
            Ok(image) => Ok(image),
            Err(TryRecvError::Empty) => return,
            // A window drawn at no size, as a minimized one, drops the request.
            Err(TryRecvError::Disconnected) => Err("窗口没有显示".to_owned()),
        };
        let path = picture.path.clone();
        let replace = picture.replace;
        let writer = image.and_then(|image| {
            Worker::spawn("viewer-png", ctx.clone(), move || {
                let [width, height] = image.resolution();
                let png = solidcraft_viewport::png(width, height, image.as_raw().to_vec()).ok_or("图片编码失败")?;
                snapshot::publish(&path, &png, replace)?;
                Ok(path)
            })
            .map_err(|e| e.to_string())
        });
        match writer {
            Ok(worker) => {
                self.writing = Some(worker);
                app.set_status("正在保存图片", false);
            }
            Err(error) => app.set_status(format!("图片保存失败：{error}"), true),
        }
        self.end_picture(app);
    }

    /// The rows that open an assembly: another pair of files, or a recent one.
    pub fn open_rows(&self) -> Vec<Item> {
        let idle = self.loading.is_none();
        let mut rows = vec![Item::action("open", "打开装配…", "open").on_if(idle)];
        rows.extend(self.material_actions(idle));
        if self.recent.pair(0).is_some() {
            rows.push(Item::sep());
            rows.push(Item::heading("最近打开"));
            rows.extend(self.recent.names().enumerate().map(|(index, name)| Item::action(&format!("recent:{index}"), &name, "sheet").on_if(idle)));
        }
        rows
    }

    fn material_actions(&self, idle: bool) -> Vec<Item> {
        let Some(source) = self.source.as_ref() else { return Vec::new() };
        let loaded = source.bom_sha256.is_some();
        let label = if loaded { "更换物料清单…" } else { "加载物料清单…" };
        let mut actions = vec![Item::action("bom.change", label, "sheet").key("Ctrl+B").on_if(idle)];
        if loaded {
            actions.push(Item::action("bom.detach", "使用图纸零件清单", "design").on_if(idle));
        }
        actions
    }

    pub(crate) fn remember_display(&mut self, app: &SolveApp) {
        if !self.panel.counting() && !self.focus.choosing() {
            self.committed =
                Some(Display { visibility: app.session.visibility.clone(), focus: self.focus.clone(), others: app.preferences.isolate_others });
            self.panel.selection_shown();
        }
    }

    fn display_failed(&mut self, app: &mut SolveApp, error: String) {
        self.panel.restore_shown();
        if let Some(saved) = &self.committed {
            app.session.visibility.clone_from(&saved.visibility);
            app.preferences.isolate_others = saved.others;
            self.focus.clone_from(&saved.focus);
            self.shown = self.focus.paths(&self.panel);
            self.panel.mute_background(self.focus.mode != Mode::Parts);
            self.panel.locate_in_assembly(self.focus.mode == Mode::Assembly);
            self.panel.refresh_colours(app, true);
            app.fit_view();
        }
        self.display_error = Some(error.clone());
        app.set_status(error, true);
    }

    fn update_selection(&mut self, app: &mut SolveApp, changed: bool) -> bool {
        match self.panel.request() {
            Some(ViewRequest::Locate(path)) => self.locate(app, path),
            Some(ViewRequest::Whole) => self.show_all(app),
            Some(ViewRequest::Only) => {
                self.focus.mode = Mode::Parts;
                app.preferences.isolate_others = IsolateShow::Hidden;
                self.isolate(app);
                if self.display_error.is_none() {
                    app.fit_view();
                }
            }
            None if changed => self.isolate(app),
            None => return false,
        }
        true
    }

    /// Return to assembly coordinates before computing visibility, fitting or locating a new scope.
    fn prepare_display(&mut self, app: &mut SolveApp) -> bool {
        if let Err(error) = self.clear_display_tools(app) {
            self.display_failed(app, error);
            return false;
        }
        true
    }

    fn clear_display_tools(&mut self, app: &mut SolveApp) -> Result<(), String> {
        app.viewport.cancel_part_pick();
        close_display_dialog(app);
        for (made, command, clear) in [
            (!app.session.section.is_empty(), "inspect.section", serde_json::json!({ "clear": true })),
            (!app.session.exploded.is_empty(), "explode.show", serde_json::json!({})),
        ] {
            if made {
                app.run(command, clear).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    fn isolate(&mut self, app: &mut SolveApp) {
        #[cfg(feature = "bench-view")]
        let _isolate = solidcraft_engine::profile::span("desktop", "viewer.isolate");
        if !self.prepare_display(app) {
            return;
        }
        self.box_pending = None;
        app.session.selection.clear();
        if !self.panel.counting() && !self.panel.has_selection() {
            self.focus.reset_scope();
        }
        let paths = self.focus.paths(&self.panel);
        if let Err(error) = import::isolate(&mut app.session, &paths).and_then(|()| self.focus.refresh(app, &mut self.panel)) {
            self.display_failed(app, error);
            return;
        }
        self.return_to_group(app);
        self.display_error = None;
        self.remember_display(app);
        if paths.is_empty() || !paths.is_subset(&self.shown) || self.shown.is_empty() {
            // Taking a part away leaves the view where the user put it.
            app.fit_view();
        }
        self.shown = paths;
        self.panel.refresh_colours(app, true);
    }

    /// The menu of the part right-clicked in the view.
    fn part_menu(&mut self, app: &mut SolveApp, ctx: &egui::Context) {
        if self.panel.counting() || self.panel.editing() || self.focus.choosing() || self.box_pending.is_some() {
            self.menu = None;
            app.viewer_menu = None;
            return;
        }
        if app.viewport.picking_part() || !one_part(app) {
            app.viewer_menu = None;
            self.menu = None;
            return;
        }
        let [selected] = app.session.selection.as_slice() else { return };
        if let Some(at) = app.viewer_menu.take() {
            self.menu = Some((at, true, selected.clone()));
        }
        let Some((at, fresh, target)) = self.menu.take() else { return };
        if &target != selected {
            return;
        }
        // (the only part of a file without an assembly has no placement)
        let path = picked(app).map(|part| part.path).unwrap_or_default();
        let mut items = self.panel.part_menu(&self.rows, &path);
        if !app.is_clean() {
            self.reference_actions(&path, &mut items);
            let note = if self.panel.note_exists(app) { "编辑单件标注" } else { "单件标注" };
            items.push(Item::action("note", note, "pin"));
            items.push(Item::action("occurrence.properties", "属性", "info"));
        }
        items.push(Item::action("whole", "显示整机", "isolate_off").on_if(self.panel.has_selection() || self.focus.has_hidden()));
        let menu = Menu::popup(ctx, Id::unique("part-menu"), MenuAnchor::Point(at), &items, fresh);
        self.menu = (!menu.close).then_some((at, false, target));
        let Some(row) = menu.picked else { return };
        match row.id.as_str() {
            "whole" => self.show_all(app),
            "note" => self.panel.edit_note(app),
            "reference" | "hide-part" => self.context_command(app, &row.id),
            "occurrence.properties" => app.start(&row.id),
            id => {
                let (changed, text) = self.panel.run_part_menu(&self.rows, &path, id);
                if let Some(text) = text {
                    ctx.copy_text(text);
                }
                self.update_selection(app, changed);
            }
        }
        ctx.request_repaint();
    }

    pub fn run_row(&mut self, app: &mut SolveApp, ctx: &egui::Context, id: &str) {
        if (id == "open" || id.starts_with("recent:")) && self.editing() {
            app.set_status("请先完成点选或标注".to_owned(), true);
            return;
        }
        match id {
            "bom.change" => {
                if let Some(bom) = rfd::FileDialog::new().add_filter("生产物料清单", &["xls", "xlsx"]).pick_file() {
                    self.change_bom(app, ctx, Some(bom));
                }
            }
            "bom.detach" => self.change_bom(app, ctx, None),
            "view.save" => self.save_view(app),
            "view.compare" => self.compare_view(app),
            "view.end_compare" => self.comparison = None,
            "view.load" => self.load_view(app),
            "view.locate" => self.locate_selected(app),
            "view.return" => self.return_to_group(app),
            "open" => {
                app.home.open = true;
            }
            "find" => self.panel.find(),
            "clean" => app.show_clean(true),
            "dark" => {
                app.ui.dark = !app.ui.dark;
                app.preferences.theme = if app.ui.dark { "dark" } else { "light" }.into();
                if let Err(error) = start::set_dark(app.ui.dark) {
                    app.set_status(format!("界面设置保存失败：{error}"), true);
                }
            }
            "quit" => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {
                if let Some(pair) = id.strip_prefix("recent:").and_then(|index| index.parse().ok()).and_then(|index: usize| self.recent.pair(index)) {
                    app.home.open = true;
                    self.open_pair(pair, None, ctx);
                }
            }
        }
    }
}

/// Close the exploded view's or the section's window as Cancel does: what it previews was made
/// for the parts and the places shown before.
pub fn close_display_dialog(app: &mut SolveApp) {
    if app.dialog.as_ref().is_some_and(|dialog| !matches!(dialog.kind, dialogs::Kind::Measure { .. })) {
        dialogs::cancel(app);
    }
}

/// Whether one part is picked in the view.
pub fn one_part(app: &SolveApp) -> bool {
    matches!(app.session.selection.as_slice(), [Sel::Occurrence { .. } | Sel::Body { .. }])
}

/// The part picked in the view, its placement named as the BOM rows name placements.
fn picked(app: &SolveApp) -> Option<Picked> {
    let [Sel::Occurrence { path }] = app.session.selection.as_slice() else { return None };
    let name = app.session.occurrence_placement(path).ok()?.name;
    Some(Picked { path: path.iter().map(u64::to_string).collect::<Vec<_>>().join("/"), name })
}

impl viewer::Viewer for Viewer {
    fn name(&self) -> &str {
        TITLE
    }

    fn mark(&self, painter: &egui::Painter, at: Pos2) {
        self.art.paint_mark(painter, at);
    }

    fn home(&mut self, app: &mut SolveApp, ui: &mut Ui) {
        if self.loading.is_some() {
            self.progress(ui);
        } else {
            self.start(app, ui);
        }
    }

    fn file_rows(&self, app: &SolveApp) -> Vec<Item> {
        let idle = self.loading.is_none();
        let mut rows = vec![Item::action("open", "打开装配…", "open").key("Ctrl+O").on_if(idle)];
        rows.extend(self.material_actions(idle && !app.home.open && !app.is_loading_parts() && !self.editing()));
        let recent =
            self.recent.names().enumerate().map(|(index, name)| Item::action(&format!("recent:{index}"), &name, "sheet")).collect::<Vec<_>>();
        if !recent.is_empty() {
            rows.push(Item::submenu("recent", "最近打开", "open_recent", recent).on_if(idle));
        }
        rows.extend([
            Item::sep(),
            Item::action("find", "查找物料", "search").key("Ctrl+F").on_if(!app.home.open),
            Item::action("view.compare", self.comparison_label(), "layers").key("Alt+V").on_if(self.can_compare(app)),
            Item::action("view.save", "保存视图…", "pin").key("Ctrl+S").on_if(!app.home.open && !app.is_loading_parts()),
            Item::action("view.load", "载入视图…", "folder-open").key("Ctrl+L").on_if(!app.home.open && !app.is_loading_parts()),
            Item::action("clean", "只看图形", "maximize").key("F11").on_if(!app.home.open),
            Item::action("dark", "深色界面", "contrast").checked(app.ui.dark),
            Item::sep(),
            Item::action("quit", "退出", "quit"),
        ]);
        rows
    }

    fn run_file_row(&mut self, app: &mut SolveApp, ctx: &egui::Context, id: &str) {
        self.run_row(app, ctx, id);
    }

    fn ribbon(&mut self, app: &mut SolveApp, ui: &mut Ui, switcher: Rect, rect: Rect) {
        self.show_ribbon(app, ui, switcher, rect);
    }

    fn panel_title(&self) -> String {
        if self.focus.choosing() {
            return "选择背景零件".into();
        }
        let (refs, hidden) = self.focus.counts();
        let mut title = self.title.clone();
        if refs > 0 && self.focus.mode == Mode::Detail {
            title = format!("局部关系 · 背景 {refs} 处");
        } else if self.focus.mode == Mode::Assembly {
            title = "整机定位".into();
        }
        if hidden > 0 {
            title = format!("已隐藏 {hidden} 处 · {title}");
        }
        title
    }

    fn panel(&mut self, app: &mut SolveApp, ui: &mut Ui) {
        #[cfg(feature = "bench-view")]
        let _panel = solidcraft_engine::profile::span("desktop", "viewer.panel");
        if let Some(message) = &self.import_warning {
            let t = Tokens::get();
            ui.horizontal(|ui| {
                ui.add_space(t.space_10);
                kit::settings_state_badge(ui, message, kit::SettingsBadgeTone::Warning);
            });
        }
        if self.focus.choosing() {
            self.reference_panel(app, ui);
            return;
        }
        let counting = self.panel.counting();
        let picked_part = if self.box_pending.is_some() { None } else { picked(app) };
        let changed = self.panel.show(ui, &self.rows, picked_part.as_ref(), app.viewport.picking_part());
        if self.update_selection(app, changed) {
            if counting && !self.panel.counting() && self.display_error.is_none() {
                app.fit_view();
            }
            ui.ctx().request_repaint();
        }
    }

    /// How many of the parts shown are still to be reviewed; a view alone, as in a picture, says
    /// which and why.
    fn overlay(&mut self, app: &mut SolveApp, ui: &mut Ui, view: Rect) {
        if let Some(rect) = app.viewport.rect {
            self.viewport = [rect.width(), rect.height()].map(|n| (n * ui.ctx().pixels_per_point()).round() as u32);
        }
        if app.viewport.picking_part() && !app.is_clean() {
            let at = view.left_bottom() + egui::vec2(12.0, -48.0);
            let area = Rect::from_min_size(at, egui::vec2(156.0, 32.0));
            let mut notice = ui.new_child(UiBuilder::new().max_rect(area).layout(Layout::left_to_right(Align::Center)));
            Container::completion_notice_frame(ui.ctx()).show(&mut notice, |ui| {
                ui.spinner();
                kit::text(ui, "精确拾取中", kit::Text::Inline);
            });
        }
        if self.positions.is_some() && !app.is_clean() {
            self.position_bar(app, ui, view);
        }
        if !app.is_clean() && !app.home.open {
            self.viewport_controls_bar(app, ui, view);
            self.compass_roll_bar(app, ui, view);
            if self.box_pending.is_some() {
                self.box_pick_bar(app, ui, view);
            }
        }
        self.part_menu(app, ui.ctx());
        let busy = self.loading.is_some()
            || self.picture.is_some()
            || self.menu.is_some()
            || self.positions.is_some()
            || self.box_pending.is_some()
            || app.viewer_box_mode()
            || self.editing()
            || self.panel.has_notes()
            || self.focus.has_hidden();
        self.recent.capture_preview(app, ui, view, busy || !self.shown.is_empty() || self.panel.has_selection());
        if !app.is_clean() && !self.panel.counting() {
            if self.panel.count_window(ui.ctx(), &self.rows) {
                self.isolate(app);
                ui.ctx().request_repaint();
            }
            self.panel.appearance_window(ui.ctx(), &self.rows);
            self.panel.note_window(app, ui.ctx());
        }
        let warnings = self.panel.warnings(&self.rows);
        if warnings.is_empty() {
            self.picture_overlays(app, ui, view, view.top());
            return;
        }
        let t = Tokens::get();
        let mut area = view.shrink(t.space_12);
        if !app.is_clean() {
            if !app.session.section.is_empty() {
                // The section's status stands at the top.
                area.min.y += STATUS_HEIGHT;
            }
            let mut corner = ui.new_child(UiBuilder::new().max_rect(area).layout(Layout::top_down(Align::Min)));
            let badge = kit::settings_state_badge(&mut corner, &format!("待复核 {}", warnings.len()), kit::SettingsBadgeTone::Warning);
            if badge.interact(egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.panel.show_selected();
            }
            self.picture_overlays(app, ui, view, corner.min_rect().bottom());
            return;
        }
        let frame = Container::completion_notice_frame(ui.ctx()).inner_margin(egui::Margin::symmetric(t.space_10 as i8, t.space_6 as i8));
        let mut card = ui.new_child(UiBuilder::new().max_rect(area).layout(Layout::top_down(Align::Min)));
        card.set_max_width(NOTICE_WIDTH.min(area.width()));
        let notice = frame.show(&mut card, |ui| {
            ui.horizontal_top(|ui| {
                kit::settings_state_badge(ui, "待复核", kit::SettingsBadgeTone::Warning);
                ui.vertical(|ui| review_lines(ui, &warnings, view.height() / 3.0 - 2.0 * t.space_6 - t.space_4));
            });
        });
        self.picture_overlays(app, ui, view, notice.response.rect.bottom());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::tests::material;
    use serde_json::json;
    use solidcraft_ui_egui::scenario::Harness;

    #[test]
    fn pending_images_are_cancelled_before_the_window_or_document_changes() -> Result<(), String> {
        let mut h = Harness::new();
        art::install(&h.ctx);
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(Viewer::new(art::Pictures::load(&h.ctx)?)));
        h.app.set_viewer(viewer.clone());
        h.app.home.open = false;
        h.frames(2);
        let mut v = viewer.borrow_mut();
        let look = (true, Some([42, 86, 129]));
        (h.app.ui.dark, h.app.preferences.viewport_background) = look;
        for key in [Key::Escape, Key::F11, Key::F, Key::O] {
            h.app.home.open = false;
            v.begin_picture(&mut h.app, PathBuf::new());
            assert!(h.app.is_clean());
            let modifiers = if matches!(key, Key::F | Key::O) { Modifiers::COMMAND } else { Modifiers::NONE };
            let event = egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
            let _ = h.ctx.run_ui(egui::RawInput { events: vec![event], ..Default::default() }, |ui| {
                v.follow(&mut h.app, ui.ctx());
                v.take_picture(&mut h.app, ui.ctx());
            });
            assert!(v.picture.is_none(), "{key:?} must discard the pending capture");
            assert_eq!((h.app.ui.dark, h.app.preferences.viewport_background), look);
            assert!(!h.app.is_clean());
        }
        h.app.home.open = false;
        v.begin_picture(&mut h.app, PathBuf::new());
        v.drop_files(&mut h.app, &h.ctx, [PathBuf::from("Replacement.step")]);
        assert!(h.app.home.open && v.picture.is_none());
        assert_eq!((h.app.ui.dark, h.app.preferences.viewport_background), look);
        Ok(())
    }

    #[test]
    fn moving_the_camera_discards_an_in_flight_picture() -> Result<(), String> {
        let mut h = Harness::new();
        art::install(&h.ctx);
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(Viewer::new(art::Pictures::load(&h.ctx)?)));
        h.app.set_viewer(viewer.clone());
        h.app.home.open = false;
        h.frames(2);
        let mut v = viewer.borrow_mut();
        v.begin_picture(&mut h.app, PathBuf::new());
        let _ = h.ctx.run_ui(Default::default(), |ui| {
            v.take_picture(&mut h.app, ui.ctx());
            let (tx, rx) = mpsc::channel();
            v.picture.as_mut().expect("save should be in progress").shot = Some(rx);
            h.app.cam.orbit(14., 2.);
            v.take_picture(&mut h.app, ui.ctx());
            assert!(v.picture.as_ref().is_some_and(|p| p.shot.is_none() && p.frames <= 1));
            assert!(tx.send(Arc::new(egui::ColorImage::filled([1, 1], egui::Color32::WHITE))).is_err());
        });
        v.cancel_picture(&mut h.app);
        Ok(())
    }

    #[test]
    fn locating_a_part_clears_any_previous_display_offsets() -> Result<(), String> {
        let mut h = Harness::new();
        art::install(&h.ctx);
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(Viewer::new(art::Pictures::load(&h.ctx)?)));
        let app = &mut h.app;
        let id = app.run("component.create", json!({"name":"Support"}))?["occurrence"].as_u64().ok_or("no occurrence")?;
        app.run("solid.box", json!({"length":10,"width":10,"height":10}))?;
        app.run("component.activate", json!({"component":0}))?;
        app.run("component.create", json!({"name":"Frame"}))?;
        app.run("solid.box", json!({"length":10,"width":10,"height":10,"corner":[30,0,0]}))?;
        app.run("component.activate", json!({"component":0}))?;
        let saved = app.run("explode.create", json!({"moves":[{"occurrence":id,"translate":[36,0,0]}]}))?;
        app.set_viewer(viewer.clone());
        let mut v = viewer.borrow_mut();
        let rows = || vec![material(1, "AA", "A", &[&id.to_string()])];
        v.show(app, rows(), json!({}));
        assert!(v.panel.select_exact(&rows(), "AA"));
        v.isolate(app);
        for scope in ["assembly", "parts"] {
            app.run("explode.show", json!({"view":saved["view"]}))?;
            assert!(!app.session.exploded.is_empty());
            v.context_command(app, scope);
            assert!(app.session.exploded.is_empty() && app.session.pending_moves.is_empty());
        }
        Ok(())
    }

    #[test]
    fn review_details_leave_room_for_the_picture() {
        let h = Harness::new();
        art::install(&h.ctx);
        let warnings = vec!["试件 · 已选 1 处 · 数量和版次待复核".repeat(5); 30];
        let mut output = h.ctx.run_ui(Default::default(), |ui| {
            ui.set_max_width(300.);
            for height in [48., 130., 255.] {
                let rect = ui.vertical(|ui| review_lines(ui, &warnings, height)).response.rect;
                assert!(rect.height() <= height + 1.0, "height {} exceeds {height}", rect.height());
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn clean_view_omits_the_last_loading_row_while_it_fades() -> Result<(), String> {
        let mut h = Harness::new();
        art::install(&h.ctx);
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(Viewer::new(art::Pictures::load(&h.ctx)?)));
        h.app.home.open = false;
        h.app.preferences.operations_panel = true;
        h.app.run("solid.box", json!({"length":10,"width":10,"height":10,"operation":"new"}))?;
        h.app.set_viewer(viewer);
        h.app.open_in_steps();
        h.frames(1);
        assert!(!h.app.operations.is_empty(), "the normal view shows loading progress");
        h.app.show_clean(true);
        h.frames(3);
        assert!(h.app.is_clean());
        assert!(h.app.operations.is_empty(), "no progress bar in the picture");
        Ok(())
    }

    #[test]
    fn failed_isolation_restores_the_last_real_view_instead_of_the_counter_preview() -> Result<(), String> {
        let mut h = Harness::new();
        art::install(&h.ctx);
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(Viewer::new(art::Pictures::load(&h.ctx)?)));
        let app = &mut h.app;
        let mut component = |name: &str| -> Result<String, String> {
            let reply = app.run("component.create", json!({"name":name}))?;
            let id = reply["occurrence"].as_u64().ok_or("no occurrence")?;
            app.run("solid.box", json!({"length":10,"width":10,"height":10,"body_name":name}))?;
            app.run("component.activate", json!({"component":0}))?;
            Ok(id.to_string())
        };
        let first = component("First")?;
        let second = component("Second")?;
        app.set_viewer(viewer.clone());
        let mut viewer = viewer.borrow_mut();
        let rows = vec![material(1, "AA", "A", &[&first]), material(2, "BB", "B", &[&second])];
        viewer.show(app, rows, json!({}));
        let viewer = &mut *viewer;
        assert!(viewer.panel.select_exact(&viewer.rows, "AA"));
        viewer.isolate(app);
        viewer.context_command(app, "locator");
        viewer.run_command(app, "others.transparent");
        let expected = app.session.visibility.clone();
        let pick = Picked { path: second, name: "B".into() };
        assert!(viewer.panel.begin_count(&viewer.rows, Some(&pick)));
        viewer.isolate(app);
        assert_ne!(app.session.visibility, expected);
        viewer.panel.finish_count(true);
        // More than the engine accepts in one visibility request.
        let paths: Vec<_> = (0..10_001).map(|i| format!("99/{i}")).collect();
        let too_many = material(3, "CC", "C", &paths.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(viewer.panel.select_exact(&[too_many], "CC"));
        viewer.isolate(app);
        assert!(viewer.display_error.is_some());
        assert!(viewer.focus.inset);
        assert!(app.preferences.isolate_others == IsolateShow::Transparent);
        assert_eq!(app.session.visibility, expected);
        assert_eq!(viewer.panel.paths(), BTreeSet::from([first]));
        viewer.present_context(app, false);
        assert!(viewer.display_error.is_some());
        Ok(())
    }

    #[test]
    fn orbit_style_toggles_between_360_free_arcball_and_level_turntable() {
        let mut h = Harness::new();
        apply_orbit_style(&mut h.app, true);
        assert!(h.app.preferences.navigation.free_orbit);
        assert!(h.app.preferences.navigation.arcball_orbit);
        assert_eq!(h.app.preferences.navigation.roll_key, "alt");
        apply_orbit_style(&mut h.app, false);
        assert!(!h.app.preferences.navigation.free_orbit);
        assert!(!h.app.preferences.navigation.arcball_orbit);
        assert_eq!(h.app.preferences.navigation.roll_key, "none");
    }

    #[test]
    fn viewport_box_drag_and_overlay_buttons_work_end_to_end() -> Result<(), String> {
        let mut h = Harness::new();
        crate::art::install(&h.ctx);
        h.app.home.open = false;
        h.app.preferences.navigation.choose_preset(solidcraft_ui_egui::prefs::nav_preset(solidcraft_ui_egui::prefs::OPENSCAD_NAV));
        apply_orbit_style(&mut h.app, true);
        let first = h.app.run("component.create", json!({"name":"PartA"}))?["occurrence"].as_u64().ok_or("first")?;
        h.app.run("solid.box", json!({"length":10,"width":10,"height":10,"corner":[0,0,0]}))?;
        let copy = h.app.run("occurrence.copy", json!({"occurrence":first,"translate":[40,0,0]}))?;
        let second = copy["occurrence"].as_u64().ok_or("second")?;
        h.app.run("component.activate", json!({"component":0}))?;
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(Viewer::new(crate::art::Pictures::load(&h.ctx)?)));
        h.app.set_viewer(viewer.clone());
        let rows = vec![
            material(1, "AA", "A", &[&first.to_string()]),
            material(2, "BB", "B", &[&second.to_string()]),
        ];
        viewer.borrow_mut().show(&mut h.app, rows, json!({}));
        h.app.cam.set_view(solidcraft_viewport::StandardView::Top);
        h.app.fit_view();
        let tick = |h: &mut Harness, events: Vec<egui::Event>| {
            h.frame_with(events);
            viewer.borrow_mut().follow(&mut h.app, &h.ctx);
        };
        for _ in 0..3 {
            tick(&mut h, Vec::new());
        }

        let click = |h: &mut Harness, pos: egui::Pos2| {
            tick(h, vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() },
            ]);
            tick(h, vec![
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() },
            ]);
            tick(h, Vec::new());
        };

        // 1. Clicking compass roll chip rolls camera, and clicking 摆正 levels it back.
        let up_before = h.app.cam.up;
        let roll_cw = solidcraft_ui_egui::scenario::handle_at("dialog:button::↻15°").ok_or("missing ↻15°")?;
        click(&mut h, roll_cw);
        assert!(h.app.cam_anim.is_some() || h.app.cam.up != up_before, "↻15° must start roll");
        let level_btn = solidcraft_ui_egui::scenario::handle_at("dialog:button::摆正").ok_or("missing 摆正")?;
        click(&mut h, level_btn);
        h.app.cam.set_view(solidcraft_viewport::StandardView::Top);
        h.app.fit_view();
        tick(&mut h, Vec::new());

        // 2. Clicking bottom quick bar "框选" enters box-select mode and marquee drag picks only `first`.
        let box_btn = solidcraft_ui_egui::scenario::handle_at("dialog:button::框选").ok_or("missing 框选")?;
        click(&mut h, box_btn);
        assert!(h.app.viewer_box_mode());
        let view_rect = h.app.viewport.rect.ok_or("viewport rect")?;
        let proj = solidcraft_ui_egui::viewport::projection(&h.app, view_rect);
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for x in [0.0, 10.0] {
            for y in [0.0, 10.0] {
                for z in [0.0, 10.0] {
                    let p = proj.to_screen(solidcraft_engine::kernel::api::Vec3::new(x, y, z)).ok_or("project corner")?;
                    min_x = min_x.min(p.x);
                    min_y = min_y.min(p.y);
                    max_x = max_x.max(p.x);
                    max_y = max_y.max(p.y);
                }
            }
        }
        let start = egui::pos2(min_x - 8.0, min_y - 8.0);
        let end = egui::pos2(max_x + 8.0, max_y + 8.0);
        tick(&mut h, vec![
            egui::Event::PointerMoved(start),
            egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() },
        ]);
        tick(&mut h, vec![egui::Event::PointerMoved(end)]);
        assert!(h.app.viewport.boxsel.is_some(), "mid-drag must paint boxsel marquee");
        tick(&mut h, vec![
            egui::Event::PointerMoved(end),
            egui::Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() },
        ]);
        tick(&mut h, Vec::new());
        tick(&mut h, Vec::new());
        let pending = viewer.borrow().box_pending.as_ref().map(|p| p.hits.iter().map(|hit| hit.path.clone()).collect::<Vec<_>>());
        assert_eq!(pending, Some(vec![first.to_string()]));

        // 3. Clicking "仅看这 1 处" on the floating box-pick bar isolates only `first`.
        let only_btn = solidcraft_ui_egui::scenario::handle_at("dialog:button::仅看这 1 处").ok_or("missing 仅看这 1 处")?;
        click(&mut h, only_btn);
        assert_eq!(viewer.borrow().panel.paths(), BTreeSet::from([first.to_string()]));
        assert!(viewer.borrow().box_pending.is_none());
        Ok(())
    }
}
