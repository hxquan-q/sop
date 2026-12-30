//! A host that shows one assembly in the CAD shell without its modelling tools: the title bar,
//! start page, panel dock, view controls and status messages stay the shell's own.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::rc::Rc;

use egui::{Painter, Pos2, Rect, Ui};

use crate::{SolveApp, ui_kit::Item};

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

    pub fn viewer_box_mode(&self) -> bool {
        self.viewport.viewer_box_mode
    }

    pub fn set_viewer_box_mode(&mut self, on: bool) {
        self.viewport.viewer_box_mode = on;
        if on {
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
