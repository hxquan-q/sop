//! A host that shows one assembly in the CAD shell without its modelling tools: the title bar,
//! start page, panel dock, view controls and status messages stay the shell's own.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::rc::Rc;
use std::sync::Arc;

use egui::{Painter, Pos2, Rect, Ui};
use solidcraft_engine::{
    Sel, Session,
    doc::{Document, Mat, ModelState, world_body_paths},
};

use crate::{SolveApp, ui_kit::Item};

/// Display feedback for the host. Clicks always use the exact selection ray.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewerHover {
    pub occurrence_path: Option<Vec<u64>>,
    pub body_name: Option<String>,
    pub display_name: String,
    pub screen_pos: Pos2,
}

#[derive(Default)]
pub(crate) struct ViewerInteraction {
    pub(crate) hover: Option<ViewerHover>,
    pub(crate) hover_sample: Option<(Pos2, f64)>,
    pub(crate) double_click: Option<Sel>,
    // Whole-part selection stays intact while the exact face answers Look At.
    pub(crate) picked_face: Option<(Sel, Sel)>,
    slider_down: bool,
    explosion: Option<Explosion>,
}

struct Explosion {
    doc: Arc<Document>,
    model: Arc<ModelState>,
    // An explicit explode.show may have replaced this preview since the last frame.
    shown: BTreeMap<u64, Mat>,
    layout: solidcraft_engine::AutomaticExplode,
    paths: HashMap<String, Vec<u64>>,
    factor: f64,
    // A drag can be interrupted by another display change. Its last committed
    // factor still describes the pending positions until the slider is released.
    dragging: Option<f64>,
    previous_view: Option<u64>,
}

impl Explosion {
    fn prepare(session: &Session) -> Result<Self, String> {
        let layout = session.prepare_automatic_explode().map_err(|e| plain(&e.to_string()))?;
        let model = session.model.state();
        let world = session.world_state().map_err(|e| plain(&e.to_string()))?;
        let paths = world_body_paths(&session.doc, &model);
        if paths.len() != world.bodies.len() {
            return Err("模型与装配位置不一致".into());
        }
        let paths = world.bodies.iter().zip(paths).filter(|(_, path)| !path.is_empty()).map(|(b, path)| (b.name.clone(), path)).collect();
        Ok(Self { doc: session.doc.clone(), model, layout, paths, factor: 0., dragging: None, previous_view: None, shown: BTreeMap::new() })
    }

    fn matches(&self, session: &Session) -> bool {
        Arc::ptr_eq(&self.doc, &session.doc) && Arc::ptr_eq(&self.model, &session.model.state())
    }

    fn owns(&self, session: &Session) -> bool {
        self.matches(session) && self.shown == session.exploded && (self.shown.is_empty() || session.exploded_view.is_none())
    }

    // As in explode.show, preserve all pending moves that are not the display's.
    fn display(&mut self, session: &mut Session, moves: BTreeMap<u64, Mat>) {
        let mut pending = session.uncaptured_moves().into_owned();
        pending.extend(&moves);
        session.pending_moves = pending;
        // explode.show distinguishes named views that happen to place the
        // parts identically. Keep the last named view across this transient one.
        if moves.is_empty() {
            session.exploded_view = self.previous_view.take();
        } else if self.shown.is_empty() {
            self.previous_view = session.exploded_view.take();
        }
        self.shown.clone_from(&moves);
        session.exploded = moves;
        session.revision = session.revision.wrapping_add(1);
    }
}

/// Visible assembly occurrences collected by a viewer marquee drag.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewerBoxPick {
    pub paths: Vec<Vec<u64>>,
    pub crossing: bool,
    pub rect: Rect,
}

/// What the host draws where the CAD application has its own content. It is borrowed while one of
/// these runs, so none of them may start another frame of the same app.
pub trait Viewer {
    fn name(&self) -> &str;
    fn mark(&self, painter: &Painter, at: Pos2);
    /// The start page, in place of the CAD start page.
    fn home(&mut self, app: &mut SolveApp, ui: &mut Ui);
    /// The File menu's rows, and the row picked.
    fn file_rows(&self, app: &SolveApp) -> Vec<Item>;
    fn run_file_row(&mut self, app: &mut SolveApp, ctx: &egui::Context, id: &str);
    /// The ribbon's two cards: the switcher's at its left, then the tabs with their groups.
    fn ribbon(&mut self, app: &mut SolveApp, ui: &mut Ui, switcher: Rect, rect: Rect);
    /// The dock panel's title and body.
    fn panel_title(&self) -> String;
    fn panel(&mut self, app: &mut SolveApp, ui: &mut Ui);
    /// A viewer may expose its selection inspector in the opposite dock.
    fn inspector_title(&self) -> Option<&'static str> {
        None
    }
    fn inspector(&mut self, _app: &mut SolveApp, _ui: &mut Ui) {}
    /// Drawn over the 3D view, in the clean window too. `view` is its part no panel covers.
    fn overlay(&mut self, app: &mut SolveApp, ui: &mut Ui, view: Rect);
}

pub type Handle = Rc<RefCell<dyn Viewer>>;

/// The colours a viewer gives single placements ([`SolveApp::set_viewer_colours`]).
#[derive(Default)]
pub(crate) struct Colours {
    /// By the world name of each body placed there.
    bodies: HashMap<String, [u8; 3]>,
    /// A hash of them for the scene's key; 0 where there are none.
    pub(crate) key: u64,
}

impl Colours {
    pub(crate) fn of(&self, body: &str) -> Option<[u8; 3]> {
        self.bodies.get(body).copied()
    }
}

/// Pick kinds a viewer leaves out: a click takes a whole part.
const PICKS: [&str; 6] = ["bodies", "faces", "edges", "vertices", "components", "sketch"];

/// An engine message in a viewer's window, without the names of the software it is built on.
pub fn plain(text: &str) -> String {
    ["SMLib", "SolidCore", "SolidCraft"].iter().fold(text.to_owned(), |text, name| text.replace(name, "几何内核"))
}

impl SolveApp {
    /// Show `viewer` in this window. Before the first frame.
    pub fn set_viewer(&mut self, viewer: Handle) {
        self.viewer = Some(viewer);
        self.ui.show_timeline = false;
        self.ui.show_browser = false;
        self.ui.show_grid = false;
        self.ui.pick_mode = solidcraft_engine::PickMode::Parts;
        self.ui.pick_off = PICKS.map(str::to_owned).to_vec();
        self.preferences.library_open = false;
        // A double-click activates a component for editing.
        self.preferences.double_click_components = false;
        self.preferences.heal_tolerance_defects = false;
        self.preferences.ai_features = false;
        crate::prefs::apply_tolerance_heal(&self.preferences);
        self.preferences.status_bar = false;
        self.toolbar_custom.quick_access.clear();
        for item in &mut self.toolbar_custom.app_bar.items {
            item.shown = item.id == "file";
        }
    }

    /// Replace the viewer's one design, keeping the window and its renderer. On success the
    /// host sets its opening angle and calls [`Self::open_in_steps`] before the next frame.
    pub fn take_viewer_session(&mut self, mut session: solidcraft_engine::Session) -> bool {
        session.model_focus = true;
        self.open_meshing_next = true;
        if !crate::documents::take_in_active(self, session, true) {
            self.open_meshing_next = false;
            return false;
        }
        self.home.open = false;
        self.viewer_colours = Colours::default();
        self.viewer_toggle = None;
        self.viewport.viewer_interaction = Default::default();
        self.viewer_menu = None;
        self.quick_measure = Default::default();
        self.viewport.boxsel = None;
        self.viewport.boxsel_origin = None;
        self.viewport.viewer_box_mode = false;
        self.viewport.viewer_box_pick = None;
        self.viewport.hover_bodies.clear();
        self.viewport.build_ms = 0.0;
        self.frame_ms = 0.0;
        self.frame_rate = Default::default();
        self.frame_watch.slowest = Default::default();
        self.operations = Default::default();
        self.notice_frame = Default::default();
        self.status = None;
        self.status_sticky_at = None;
        true
    }

    /// Show the design just opened as its parts are meshed off the window's thread, framed by
    /// their outlines until then.
    pub fn open_in_steps(&mut self) {
        crate::open_meshing::start(self, None);
    }

    /// A finished mesh cannot be shown until the window has its rendering pipelines.
    pub fn is_loading_parts(&self) -> bool {
        self.viewport.gpu_preparing || crate::open_meshing::framing(self)
    }

    pub fn take_viewer_upload_error(&self) -> Option<String> {
        self.viewport.viewer_upload_error.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    }

    /// Last display hit; absent over another control or while navigating.
    pub fn viewer_hovered_part(&self) -> Option<&ViewerHover> {
        if self.viewer.is_none() || self.home.open || self.viewer_menu.is_some() || self.is_clean() {
            return None;
        }
        self.viewport.viewer_interaction.hover.as_ref()
    }

    /// Take the exact primary double-click once the pick worker has finished.
    pub fn take_viewer_double_click(&mut self) -> Option<solidcraft_engine::Sel> {
        self.viewport.viewer_interaction.double_click.take()
    }

    /// The same formatted and localized rows as the Quick Measure readout.
    pub fn viewer_quick_measure_summary(&self) -> Option<String> {
        self.viewer.as_ref()?;
        self.quick_measure
            .current_lines(self)
            .map(|rows| rows.into_iter().map(|(key, value)| format!("{key} {value}")).collect::<Vec<_>>().join(" · "))
    }

    /// Use the last exact face pick when the viewer kept the whole part selected.
    pub fn viewer_normal_to_selection(&mut self) -> bool {
        if self.viewer.is_none() || self.session.selection.is_empty() {
            return false;
        }
        let face = self
            .viewport
            .viewer_interaction
            .picked_face
            .as_ref()
            .and_then(|(part, face)| (self.session.selection.as_slice() == std::slice::from_ref(part)).then(|| face.clone()));
        let original = face.map(|face| std::mem::replace(&mut self.session.selection, vec![face]));
        let turned = self.run("view.normal_to", serde_json::json!({"camera":self.cam})).is_ok();
        if let Some(original) = original {
            self.session.selection = original;
        }
        if turned {
            self.show_normal_view(crate::viewport::selection_bounds(self));
        }
        turned
    }

    /// Fraction of the automatic assembly separation currently on display.
    pub fn viewer_explode_factor(&self) -> f64 {
        let Some(shown) = &self.viewport.viewer_interaction.explosion else { return 0. };
        if self.viewer.is_none() || !shown.owns(&self.session) {
            return 0.;
        }
        shown.dragging.filter(|_| crate::viewport::joint_motions::playing_preview(self)).unwrap_or(shown.factor)
    }

    /// Both the host and the motion renderer can end a display between
    /// slider events. Only the renderer knows whether its base still applies.
    fn follow_viewer_explosion(&mut self) {
        let Some(preview) = self.viewport.viewer_interaction.explosion.as_ref() else { return };
        let interrupted = preview.dragging.is_some() && !crate::viewport::joint_motions::playing_preview(self);
        let restored = !preview.shown.is_empty() && self.session.exploded.is_empty();
        if !interrupted && !restored {
            return;
        }
        if interrupted {
            crate::viewport::joint_motions::follow(self);
        }
        if let Some(preview) = &mut self.viewport.viewer_interaction.explosion {
            preview.dragging = None;
            if restored {
                if preview.matches(&self.session) && self.session.exploded_view.is_none() {
                    self.session.exploded_view = preview.previous_view.take();
                }
                preview.shown.clear();
                preview.factor = 0.;
            }
        }
        self.viewer_placement_changed();
    }

    /// The layout comes from the engine's scratch design. No feature, saved
    /// exploded view, or undo step is added to the open document.
    pub fn set_viewer_explode_factor(&mut self, factor: f64) -> Result<(), String> {
        if self.viewer.is_none() {
            return Err("拆解预览仅用于装配查看器".into());
        }
        if !factor.is_finite() {
            return Err("拆解比例无效".into());
        }
        self.follow_viewer_explosion();
        let factor = factor.clamp(0., 1.);
        if factor <= 1e-6 {
            if let Some(preview) = self.viewport.viewer_interaction.explosion.as_mut().filter(|p| p.factor > 0. || p.dragging.is_some()) {
                if preview.dragging.take().is_some() {
                    self.session.drag_preview = None;
                    self.session.play_preview = None;
                }
                if !preview.shown.is_empty() && preview.owns(&self.session) {
                    preview.display(&mut self.session, BTreeMap::new());
                }
                preview.shown.clear();
                preview.factor = 0.;
                self.viewer_placement_changed();
            }
            return Ok(());
        }
        if self.is_loading_parts() {
            return Err("零件加载中".into());
        }
        if self.viewer_explode_factor() == factor {
            return Ok(());
        }
        let preview = &mut self.viewport.viewer_interaction.explosion;
        let session = &mut self.session;
        if (session.drag_preview.is_some() || session.play_preview.is_some()) && !preview.as_ref().is_some_and(|p| p.dragging.is_some()) {
            return Err("请先结束当前移动".into());
        }
        if !session.exploded.is_empty() && preview.as_ref().is_none_or(|p| !p.owns(session)) {
            return Err("请先还原现有拆解视图".into());
        }
        if preview.as_ref().is_none_or(|p| !p.matches(session)) {
            *preview = Some(Explosion::prepare(session)?);
        }
        let preview = preview.as_mut().ok_or("拆解预览不可用")?;
        let moves = preview.layout.placements(factor).map_err(|e| plain(&e.to_string()))?;
        if moves.is_empty() {
            return Err("没有可拆解的组件".into());
        }
        if session.uncaptured_moves().keys().any(|id| moves.contains_key(id)) {
            return Err("所选组件已有未完成的移动".into());
        }
        // Let the viewport's motion slots update an existing GPU scene while
        // the slider is held. The same DragPreview places exact bodies for queries.
        if self.viewport.viewer_interaction.slider_down && self.viewport.gpu.is_some() {
            if preview.dragging.is_none() {
                let world = session.world_state().map_err(|error| plain(&error.to_string()))?;
                session.play_preview = Some(solidcraft_engine::PlayPreview {
                    design: session.doc.clone(),
                    world,
                    pending: session.pending_moves.clone(),
                    poses: false,
                    warm: None,
                });
            }
            session.drag_preview = Some(solidcraft_engine::DragPreview { design: session.doc.clone(), moves });
            preview.dragging = Some(factor);
        } else {
            preview.display(session, moves);
            preview.factor = factor;
        }
        self.viewer_placement_changed();
        Ok(())
    }

    pub(crate) fn viewer_slider_frame(&mut self, down: bool) {
        self.follow_viewer_explosion();
        let input = &mut self.viewport.viewer_interaction;
        if input.picked_face.as_ref().is_some_and(|(part, _)| self.session.selection.as_slice() != std::slice::from_ref(part)) {
            input.picked_face = None;
        }
        input.slider_down = down;
        if down {
            return;
        }
        let Some(preview) = input.explosion.as_mut() else { return };
        let Some(factor) = preview.dragging.take() else { return };
        let session = &mut self.session;
        let start = session.play_preview.take();
        let pose = session.drag_preview.take();
        if let (Some(start), Some(pose)) = (start, pose)
            && Arc::ptr_eq(&start.design, &session.doc)
            && Arc::ptr_eq(&pose.design, &session.doc)
            && session.pending_moves == start.pending
            && preview.owns(session)
        {
            preview.display(session, pose.moves);
            preview.factor = factor;
        }
        self.viewer_placement_changed();
    }

    pub(crate) fn viewer_body_path(&self, body: &str) -> Option<Vec<u64>> {
        // The browser deliberately does not walk paths during pending moves.
        self.viewport
            .viewer_interaction
            .explosion
            .as_ref()
            .filter(|p| p.matches(&self.session))
            .and_then(|p| p.paths.get(body))
            .cloned()
            .or_else(|| crate::browser::placed_body_path(self, body))
    }

    fn viewer_placement_changed(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.viewport.cancel_part_pick();
        let input = &mut self.viewport.viewer_interaction;
        input.hover = None;
        input.hover_sample = None;
        input.double_click = None;
        input.picked_face = None;
        self.viewport.last_pick = None;
        self.viewport.hover = None;
        self.viewport.viewer_box_pick = None;
        self.viewer_menu = None;
        self.quick_measure = Default::default();
        crate::navigation::viewer_placement_changed(self);
    }

    pub fn viewer_box_mode(&self) -> bool {
        self.viewport.viewer_box_mode
    }

    pub fn set_viewer_box_mode(&mut self, on: bool) {
        self.viewport.viewer_box_mode = on;
        if on {
            self.viewport.viewer_interaction.hover = None;
            self.viewport.viewer_interaction.hover_sample = None;
            self.viewport.nav = None;
            self.viewport.primary_nav = None;
            #[cfg(not(target_arch = "wasm32"))]
            self.viewport.cancel_part_pick();
        } else {
            self.viewport.boxsel = None;
            self.viewport.boxsel_origin = None;
        }
    }

    pub fn set_viewer_box_enabled(&mut self, enabled: bool) {
        self.viewport.viewer_box_enabled = enabled;
        if !enabled {
            self.viewport.viewer_box_mode = false;
            self.viewport.boxsel = None;
            self.viewport.boxsel_origin = None;
        }
    }

    pub fn take_viewer_box_pick(&mut self) -> Option<ViewerBoxPick> {
        self.viewport.viewer_box_pick.take()
    }

    pub fn set_viewer_box_preview(&mut self, paths: &[Vec<u64>]) {
        self.viewport.viewer_interaction.picked_face = None;
        self.viewport.viewer_interaction.double_click = None;
        self.session.selection = paths.iter().map(|path| solidcraft_engine::Sel::Occurrence { path: path.clone() }).collect();
    }

    pub fn roll_viewer_view(&mut self, degrees: f64) {
        if !degrees.is_finite() || degrees == 0.0 {
            return;
        }
        let from = self.cam_anim.map_or(self.cam, |anim| anim.end());
        let action = if degrees > 0.0 { "clockwise" } else { "counterclockwise" };
        let _ = self.run("view.navigate", serde_json::json!({ "camera": from, "action": action, "degrees": degrees.abs().min(180.0) }));
    }

    pub fn viewer_navigation_rect(&self) -> Option<Rect> {
        self.viewport.layout.as_ref().map(|layout| layout.navigation).filter(|rect| rect.is_positive())
    }

    pub fn viewer_compass_rect(&self) -> Option<Rect> {
        self.viewport.layout.as_ref().map(|layout| layout.axis_view).filter(|rect| rect.is_positive())
    }

    pub fn register_viewer_overlay(&mut self, rect: Rect) {
        if rect.is_finite() && rect.is_positive() {
            self.viewport.viewer_overlay_rects.push(rect);
        }
    }

    /// Draw the bodies placed at each of these occurrence paths (exactly there, not below it) in
    /// one colour over their own looks, in a viewer's window only; an empty table gives every
    /// body its own look back. The design keeps its colours: nothing here is written to it, and
    /// another design opened in the window starts without any.
    pub fn set_viewer_colours(&mut self, colours: BTreeMap<Vec<u64>, [u8; 3]>) {
        if self.viewer.is_none() {
            return;
        }
        self.viewer_colours = Colours::default();
        if colours.is_empty() {
            return;
        }
        let doc = &self.session.doc;
        let model = self.session.model.state();
        let names = solidcraft_engine::doc::WorldNames::new(doc, &model);
        let mut placed: HashMap<u64, Vec<(&Vec<u64>, [u8; 3])>> = HashMap::new();
        let placements = doc.placements();
        for (component, path, _) in &placements {
            if let Some(colour) = colours.get(path) {
                placed.entry(*component).or_default().push((path, *colour));
            }
        }
        let mut bodies = HashMap::new();
        for b in &model.bodies {
            let component = doc.model_body_component(b);
            for (path, colour) in placed.get(&component).into_iter().flatten() {
                bodies.insert(names.name(&b.name, component, path), *colour);
            }
        }
        let mut hash = DefaultHasher::new();
        colours.hash(&mut hash);
        self.viewer_colours = Colours { bodies, key: hash.finish().max(1) };
    }

    pub(crate) fn with_viewer<R>(&mut self, run: impl FnOnce(&mut dyn Viewer, &mut Self) -> R) -> Option<R> {
        let viewer = self.viewer.clone()?;
        let mut viewer = viewer.try_borrow_mut().ok()?;
        Some(run(&mut *viewer, self))
    }

    pub(crate) fn viewer_overlay(&mut self, ui: &mut Ui, rect: Rect) {
        if self.viewer.is_none() {
            return;
        }
        self.viewport.viewer_overlay_rects.clear();
        // The largest part of the view that no panel covers.
        let free = crate::viewport::control_region(self, rect)
            .ok()
            .and_then(|region| region.free.into_iter().map(crate::panel_runtime::egui_rect).max_by(|a, b| a.area().total_cmp(&b.area())));
        self.with_viewer(|viewer, app| viewer.overlay(app, ui, free.unwrap_or(rect)));
    }

    /// The keys a viewer has: F11 shows the view alone, Escape or F11 brings the window back;
    /// Escape also drops the picked part.
    pub(crate) fn viewer_shortcuts(&mut self, ctx: &egui::Context) {
        if self.home.open {
            return;
        }
        let clean = crate::view_windows::is_clean(self);
        let (toggle, escape) = ctx.input(|input| (input.key_pressed(egui::Key::F11), input.key_pressed(egui::Key::Escape)));
        if toggle || (clean && escape) {
            // (that Escape does not also cancel the dialog behind)
            self.esc_handled |= escape;
            self.show_clean(!clean);
        } else if escape && std::mem::take(&mut self.viewport.viewer_box_mode) {
            self.viewport.boxsel = None;
        } else if escape && self.viewport.nav.take().is_some() {
        } else if escape && self.dialog.is_none() && !crate::ui_kit::Menu::any_open(ctx) && !self.session.selection.is_empty() {
            self.viewport.viewer_interaction.picked_face = None;
            self.viewport.viewer_interaction.double_click = None;
            self.session.selection.clear();
        }
    }

    pub fn is_clean(&self) -> bool {
        crate::view_windows::is_clean(self)
    }

    /// Show the view alone, or the whole window again.
    pub fn show_clean(&mut self, on: bool) {
        if let Err(error) = self.run("tab.window.clean", serde_json::json!({ "on": on })) {
            self.set_status(error.to_string(), true);
        }
    }
}
