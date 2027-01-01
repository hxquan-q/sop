//! What the shell shows for a BOM and its assembly: the start page, the BOM panel, the File menu
//! and the review notices over the 3D view.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

use egui::{Align, Id, Key, Layout, Modifiers, Pos2, Rect, Ui, UiBuilder};
use solidcraft_engine::Sel;
use solidcraft_engine::doc::progress::{Progress, watch};
use solidcraft_engine::kernel::api::Vec3;
use solidcraft_engine::schema::view_pick::PickRay;
use solidcraft_theme::Tokens;
use solidcraft_ui_egui::starting::{Poll, Worker};
use solidcraft_ui_egui::{SolveApp, dialogs, timeline, viewer};
use solidcraft_ui_kit::{self as kit, BackingTooltipExt as _, Container, Item, Menu, MenuAnchor};
use sop_model::{BomCandidateGroup, BomMatchState, ViewerMaterial, ViewerSnapshot};

use crate::blocks::{self, BlockBook};
use crate::panel::{BlockAction, BoxHit, Panel, Picked, ReviewAction, ViewRequest, position_roots, rows_of};
use crate::{TITLE, art, import, review, ribbon, start, viewbook};
use solidcraft_engine::schema::view_navigation::IsolateShow;

#[cfg(feature = "bench-view")]
pub(crate) mod bench;
mod compare;
#[path = "handover.rs"]
mod handover;
mod positions;
mod snapshot;
#[path = "station.rs"]
mod station;

#[path = "context.rs"]
mod context;
#[path = "locator.rs"]
mod locator;
pub(crate) use context::Mode;

const NOTICE_WIDTH: f32 = 520.0;
const STATUS_HEIGHT: f32 = 44.0;

/// The axis navigator and its roll controls share the upper right of the work area.
pub(crate) fn below_compass(view: Rect) -> f32 {
    let t = Tokens::get();
    view.top() + 4.5 * t.control_height + (t.control_height + t.space_4).max(26.) + t.space_6
}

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

enum PickAction {
    Box { crossing: bool },
    Toggle,
    Add,
    Show,
    Step(usize),
}

struct PendingBox {
    hits: Vec<BoxHit>,
    action: PickAction,
}

impl PendingBox {
    fn assign(&mut self, path: &str, row: u32) {
        for hit in self.hits.iter_mut().filter(|h| h.path == path && h.rows.contains(&row)) {
            hit.rows = vec![row]
        }
    }
}

struct Claim {
    row: u32,
    paths: BTreeSet<Vec<u64>>,
    visibility: solidcraft_engine::Visibility,
    selection: Vec<Sel>,
    camera: solidcraft_viewport::Camera,
    box_mode: bool,
    section: solidcraft_engine::SectionState,
    dialog: Option<dialogs::Dialog>,
}

impl Claim {
    fn preview(&self, app: &mut SolveApp) {
        app.set_viewer_box_preview(&self.paths.iter().cloned().collect::<Vec<_>>());
    }

    fn collect(&mut self, app: &mut SolveApp) {
        if app.viewer_menu.take().is_some() {
            // A context click also replaces the shell selection. Only primary clicks claim a part.
            self.preview(app);
            return;
        }
        if let Some(pick) = app.take_viewer_box_pick() {
            self.paths.extend(pick.paths.into_iter().filter(|p| !p.is_empty()));
        } else {
            if app.session.selection.len() == self.paths.len()
                && app.session.selection.iter().zip(&self.paths).all(|(s, id)| matches!(s, Sel::Occurrence { path } if path == id))
            {
                return;
            }
            self.paths.extend(app.session.selection.iter().filter_map(|s| match s {
                Sel::Occurrence { path } if !path.is_empty() => Some(path.clone()),
                _ => None,
            }));
        }
        self.preview(app);
    }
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
    launch_book: Option<PathBuf>,
    rows: Vec<ViewerMaterial>,
    baseline_rows: Vec<ViewerMaterial>,
    review_store: Option<review::ReviewStore>,
    review_error: Option<String>,
    reviews_dir: Option<PathBuf>,
    claim: Option<Claim>,
    claimed_rows: BTreeSet<u32>,
    hidden_open: bool,
    pub(crate) explode_open: bool,
    pub(crate) explode_factor: f64,
    /// The style the white model replaced, put back when it is switched off.
    saved_style: Option<u8>,
    pub(crate) viewbook_open: bool,
    viewbook: viewbook::ViewBook,
    book_report: Option<handover::Report>,
    confirm_shared: Option<Vec<String>>,
    captured: Option<ViewerSnapshot>,
    station_previews: start::previews::Stations,
    viewbook_active: Option<usize>,
    viewbook_error: Option<String>,
    viewbooks_dir: PathBuf,
    batch_export: Option<viewbook::BatchExport>,
    batch_workbench: Option<Box<snapshot::Workbench>>,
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
    face_ray: Option<PickRay>,
    quick_pending: bool,
    editor_focus: Option<Id>,
    box_pending: Option<PendingBox>,
    queued_toggles: Vec<String>,
    picture: Option<Picture>,
    writing: Option<Worker<Result<PathBuf, String>>>,
    clear_cache_requested: bool,
    clearing_cache: bool,
    pub art: art::Pictures,
    pub ribbon: ribbon::State,
    /// The working state last stored for this drawing; an open one is restored first.
    pending_workspace: Option<ViewerSnapshot>,
    workspace_dir: PathBuf,
    workspace_saved: Option<(String, Vec<u8>)>,
    workspace_at: f64,
    /// 上次工作区没能恢复时的现场摘要；现场没变就不写盘，保住磁盘上的原存档。
    workspace_hold: Option<(String, Vec<u8>)>,
    blocks: BlockBook,
    blocks_dir: PathBuf,
    /// 搭积木「看到这一步」：前序模块白模、当前模块上色、后续隐藏。
    block_step: bool,
    /// 进入逐步显示前的自动配色开关。
    step_auto: Option<bool>,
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
            launch_book: None,
            rows: Vec::new(),
            baseline_rows: Vec::new(),
            review_store: None,
            review_error: None,
            reviews_dir: review::default_dir(),
            claim: None,
            claimed_rows: BTreeSet::new(),
            hidden_open: false,
            explode_open: false,
            explode_factor: 0.0,
            saved_style: None,
            viewbook_open: false,
            viewbook: viewbook::ViewBook::default(),
            book_report: None,
            confirm_shared: None,
            captured: None,
            station_previews: Default::default(),
            viewbook_active: None,
            viewbook_error: None,
            viewbooks_dir: viewbook::books_dir(),
            batch_export: None,
            batch_workbench: None,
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
            face_ray: None,
            quick_pending: false,
            editor_focus: None,
            box_pending: None,
            queued_toggles: Vec::new(),
            picture: None,
            writing: None,
            clear_cache_requested: false,
            clearing_cache: false,
            art,
            ribbon: ribbon::State::default(),
            pending_workspace: None,
            workspace_dir: snapshot::workspace_dir(),
            workspace_saved: None,
            workspace_at: f64::NEG_INFINITY,
            workspace_hold: None,
            blocks: BlockBook::default(),
            blocks_dir: blocks::dir(),
            block_step: false,
            step_auto: None,
        }
    }

    /// Take one STEP file, one BOM, or both.
    pub fn choose(&mut self, files: impl IntoIterator<Item = PathBuf>) {
        let (mut step, mut bom) = (None, None);
        for path in files {
            match start::Input::of(&path) {
                Ok(start::Input::Step) if step.is_none() => step = Some(path),
                Ok(start::Input::Bom) if bom.is_none() => bom = Some(path),
                Ok(start::Input::View | start::Input::Book) => {
                    self.error = "请先打开对应的 STEP 图纸，再载入视图".into();
                    return;
                }
                Err(error) => {
                    self.error = error.into();
                    return;
                }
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
        if self.loading.is_some() || self.batch_export.is_some() {
            return;
        }
        if self.editing() {
            app.set_status("请先完成点选或标注".to_owned(), true);
            return;
        }
        let files: Vec<PathBuf> = files.into_iter().collect();
        if files.is_empty() {
            return;
        }
        if let Some(message) = files.iter().find_map(|file| start::Input::of(file).err()) {
            if app.home.open {
                self.error = message.into();
            } else {
                app.set_status(message, true);
            }
            return;
        }
        if let [file] = files.as_slice()
            && self.opened
            && !app.home.open
        {
            match start::Input::of(file) {
                Ok(start::Input::Bom) => return self.change_bom(app, ctx, Some(file.clone())),
                Ok(start::Input::View) => return self.read_view(app, file),
                Ok(start::Input::Book) => return self.open_stations(app, file),
                _ => {}
            }
        }
        if !app.home.open {
            self.flush_workspace(app);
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

    pub(crate) fn queue_book(&mut self, path: PathBuf) {
        if self.loading.is_some() {
            self.launch_book = Some(path)
        }
    }

    /// Read the chosen pair on a worker; the open assembly stays until it is ready.
    pub fn load(&mut self, ctx: &egui::Context) {
        self.start_load(ctx, None);
    }

    fn change_bom(&mut self, app: &mut SolveApp, ctx: &egui::Context, bom: Option<PathBuf>) {
        if self.editing() || self.saving_picture() || self.loading.is_some() {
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
        self.flush_workspace(app);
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
        self.launch_book = None;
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
        self.launch_book = None;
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
        let source = materials.source;
        let baseline = materials.rows;
        let query_started = self.query.is_some();
        let (loaded_store, load_err, carried) = match self.reviews_dir.as_deref() {
            Some(dir) => {
                let step = source.assembly.sha256.as_str();
                let bom = source.bom_sha256.as_deref();
                let loaded =
                    review::ReviewStore::load_from_dir(dir, step, bom).and_then(|store| store.validate_for(&source, &baseline).map(|()| store));
                match loaded {
                    Ok(store) if store.decisions().is_empty() && !review::ReviewStore::exists_in_dir(dir, step, bom) => {
                        // The list was edited: decisions follow the rows that did not change.
                        if bom.is_none() {
                            (Some(store), None, None)
                        } else {
                            match review::ReviewStore::carry_from_dir(dir, step, bom, &baseline, |path| source.assembly.names(path).is_some()) {
                                Ok((store, carried)) => match store.validate_for(&source, &baseline) {
                                    Ok(()) => (Some(store), None, Some(carried)),
                                    Err(error) => (None, Some(error), None),
                                },
                                Err(error) => (None, Some(error), None),
                            }
                        }
                    }
                    Ok(store) => (Some(store), None, None),
                    Err(error) => (None, Some(error), None),
                }
            }
            None => (Some(review::ReviewStore::empty(&source.assembly.sha256, source.bom_sha256.as_deref())), None, None),
        };
        let display_rows = match &loaded_store {
            Some(store) => store.projected_rows(&baseline),
            None => review::ReviewStore::empty(&source.assembly.sha256, source.bom_sha256.as_deref()).projected_rows(&baseline),
        };
        let claimed: BTreeSet<u32> = loaded_store
            .as_ref()
            .map(|store| {
                store
                    .decisions()
                    .iter()
                    .filter_map(|(&row, decision)| matches!(decision.verdict, review::ReviewVerdict::Claimed { .. }).then_some(row))
                    .collect()
            })
            .unwrap_or_default();
        let (loaded_book, book_err) =
            match viewbook::ViewBook::load_from_dir(&self.viewbooks_dir, &source.assembly.sha256, source.bom_sha256.as_deref()) {
                Ok(book) => (book, None),
                Err(error) => (viewbook::ViewBook::default(), Some(error)),
            };
        self.source = Some(source);
        self.show(app, display_rows, report.unwrap_or_default());
        self.baseline_rows = baseline;
        self.review_store = loaded_store;
        self.review_error = load_err;
        self.claimed_rows = claimed;
        self.viewbook = loaded_book;
        self.viewbook_error = book_err;
        // A drawing reopened comes back as it was left: selection, colours, notes, view.
        let step = self.source.as_ref().map(|source| source.assembly.sha256.clone()).unwrap_or_default();
        // A part asked for on the command line starts in its own selection, not the old working state.
        let pending = if query_started { None } else { snapshot::read(&self.workspace_file(&step)).ok().filter(|view| view.step_sha256 == step) };
        self.pending_workspace = pending;
        self.blocks = BlockBook::load(&self.blocks_dir, &step);
        if let Some(error) = &self.review_error {
            app.set_status(format!("历史核对记录未加载：{error}"), true);
        } else if let Some(error) = &self.viewbook_error {
            app.set_status(format!("视图册未加载：{error}"), true);
        } else if let Some(carried) = carried.filter(|carried| carried.kept > 0 || carried.dropped > 0) {
            let left =
                if carried.dropped > 0 { format!("，另有 {} 条所在行已改动，需要重新核对", carried.dropped) } else { String::new() };
            app.set_status(format!("物料清单已变更：沿用 {} 条核对记录{left}", carried.kept), carried.dropped > 0);
        }
    }

    /// Take over an assembly the shell has just opened.
    pub fn show(&mut self, app: &mut SolveApp, rows: Vec<ViewerMaterial>, report: serde_json::Value) {
        if !self.opened {
            app.preferences.quick_measure = true;
        }
        self.baseline_rows.clear();
        self.review_store = None;
        self.review_error = None;
        self.viewbook = viewbook::ViewBook::default();
        self.viewbook_active = None;
        self.viewbook_error = None;
        self.batch_export = None;
        self.batch_workbench = None;
        self.pending_workspace = None;
        self.workspace_saved = None;
        self.workspace_hold = None;
        self.block_step = false;
        self.step_auto = None;
        self.blocks = BlockBook::default();
        self.claim = None;
        self.claimed_rows.clear();
        self.face_ray = None;
        self.quick_pending = false;
        self.editor_focus = None;
        self.hidden_open = false;
        self.viewbook_open = false;
        self.book_report = None;
        self.station_previews = Default::default();
        self.confirm_shared = None;
        self.captured = None;
        self.queued_toggles.clear();
        self.explode_open = false;
        self.saved_style = None;
        self.apply_explode_factor(app, 0.0);
        app.set_viewer_box_mode(false);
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

    /// Restore the working state kept for this drawing once the shell is ready for it. A failed
    /// restore holds the archive on disk until the engineer changes the working state.
    fn restore_pending_workspace(&mut self, app: &mut SolveApp) {
        match self.pending_workspace.take() {
            Some(view) if app.is_loading_parts() || app.home.open || self.editing() || self.picture.is_some() => {
                self.pending_workspace = Some(view);
            }
            Some(view) => {
                if let Err(error) = self.restore_view(app, &view) {
                    app.set_status(format!("上次的选区未能恢复：{error}"), false);
                    self.workspace_hold = self.workspace_state(app).map(|(step, _, bytes)| (step, bytes));
                }
            }
            None => {}
        }
    }

    /// Before each frame: the viewer's keys, and what the shell changed in the last one.
    pub fn follow(&mut self, app: &mut SolveApp, ctx: &egui::Context) {
        if !self.viewbook_open {
            self.confirm_shared = None;
        }
        let width = ctx.input(|i| i.viewport_rect().width());
        self.panel.split = !self.rows.is_empty() && width >= if self.panel.split { 1088.0 } else { 1136.0 };
        // egui clears the editor's focus at the start of an Escape pass, before
        // either the viewer or the shell runs its shortcuts.
        let left_editor = self.editor_focus.is_some_and(|id| ctx.memory(|m| m.had_focus_last_frame(id)));
        self.editor_focus = ctx.memory(|m| m.focused()).filter(|_| ctx.text_edit_focused());
        if (left_editor || self.editor_focus.is_some()) && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if let Some(id) = self.editor_focus.take() {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
            if self.viewbook.is_renaming() {
                self.viewbook.cancel_rename();
            }
            self.panel.cancel_summary_editor();
            return;
        }
        self.restore_pending_workspace(app);
        if self.opened
            && !app.home.open
            && self.loading.is_none()
            && !app.is_loading_parts()
            && let Some(path) = self.launch_book.take()
        {
            self.open_stations(app, &path);
        }
        self.autosave_workspace(app, ctx);
        let no_text_focus = self.editor_focus.is_none();
        let escape = no_text_focus && ctx.input(|input| input.key_pressed(Key::Escape));
        let toggle = app.viewer_toggle.take();
        if escape || self.editing() || app.home.open || app.is_loading_parts() || self.saving_picture() || self.box_pending.is_some() {
            self.queued_toggles.clear();
        } else {
            match toggle {
                Some(Sel::Occurrence { path }) if !path.is_empty() => self.queued_toggles.push(path_text(&path)),
                Some(Sel::Body { name }) => self.queued_toggles.push(format!("body:{name}")),
                _ => {}
            }
            // Isolating an early hit would cancel the rest of the picker queue.
            if !app.viewport.picking_part() && !self.queued_toggles.is_empty() {
                let paths = std::mem::take(&mut self.queued_toggles);
                self.resolve_paths(app, &paths, PickAction::Toggle);
                ctx.request_repaint();
            }
        }
        if app.home.open || self.picture.is_some() || escape {
            app.viewport.cancel_part_pick();
        }
        let box_ready = !app.home.open
            && !app.is_clean()
            && !app.is_loading_parts()
            && app.dialog.is_none()
            && (!self.editing() || self.claim.is_some())
            && self.picture.is_none();
        app.set_viewer_box_enabled(box_ready);
        if self.claim.is_some() || self.panel.counting() || self.focus.choosing() {
            // Shield only the context click before the viewport queues it. Cancelling
            // the picker here would also discard earlier primary clicks in flight.
            if ctx.input(|i| i.pointer.secondary_clicked())
                && let Some(rect) = app.viewport.rect
            {
                app.register_viewer_overlay(rect);
            }
        }
        if self.claim.is_some() {
            if escape && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
                self.finish_claim(app, false);
            } else {
                if no_text_focus && box_ready && shortcut(ctx, Modifiers::NONE, Key::B) {
                    self.toggle_box_mode(app);
                }
                if let Some(draft) = &mut self.claim {
                    draft.collect(app);
                }
            }
            return;
        }
        if !box_ready {
            self.clear_box_pending(app);
        }
        if self.quick_pending && !app.viewport.picking_part() {
            self.quick_pending = false;
            if !escape && box_ready && one_part(app) && app.preferences.quick_measure {
                // A second ordinary pick cycles through the stack. A double click
                // measures the face in front, even if the shell has cycled behind it.
                self.measure_face(app, None);
            }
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
        if escape && !app.home.open && !app.is_clean() && self.escape(app, ctx) {
            ctx.request_repaint();
            return;
        }
        let repeated = app.take_viewer_double_click().is_some();
        if app.viewer.is_some() {
            let live_explode = app.viewer_explode_factor();
            if (live_explode - self.explode_factor).abs() > 1e-6 {
                self.explode_factor = live_explode;
            }
        }
        if self.batch_export.is_some() && self.picture.is_none() && self.writing.is_none() {
            self.advance_batch_export(app, ctx);
        }
        if self.focus.choosing() {
            self.follow_references(app, ctx);
        } else if self.panel.counting() {
            if escape && !app.home.open && !app.is_clean() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.panel.finish_count(false);
                self.isolate(app);
                ctx.request_repaint();
            } else if let Some(part) = picked(app) {
                if !repeated {
                    self.panel.count_pick(&part.path);
                }
                app.session.selection.clear();
                ctx.request_repaint();
            }
        } else if self.panel.has_selection() && self.focus.transparent() != (app.preferences.isolate_others == IsolateShow::Transparent) {
            self.refresh_background(app);
        } else if !self.focus.transparent() && app.session.visibility.before_isolate.is_none() && !self.shown.is_empty() {
            self.end_block_step(app);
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
        if !no_text_focus || Menu::any_open(ctx) || egui::Popup::is_any_open(ctx) {
            return;
        }
        if !app.home.open && !self.editing() && shortcut(ctx, Modifiers::COMMAND, Key::F) {
            self.cancel_picture(app);
            app.show_clean(false);
            self.viewbook_open = false;
            self.book_report = None;
            self.viewbook.end_edit();
            self.panel.find();
        }
        if !app.home.open && !self.saving_picture() && !app.is_loading_parts() && !self.editing() {
            self.position_keys(app, ctx);
            if self.panel.has_selection() && shortcut(ctx, Modifiers::NONE, Key::G) {
                self.focus_work(app)
            }
            if self.panel.can_undo_selection() && shortcut(ctx, Modifiers::COMMAND, Key::Z) && self.panel.undo_selection() {
                self.box_pending = None;
                self.isolate(app);
                ctx.request_repaint();
            }
            if box_ready && shortcut(ctx, Modifiers::NONE, Key::B) {
                self.toggle_box_mode(app);
                ctx.request_repaint();
            }
            for (key, command) in [(Key::F, "view.fit"), (Key::H, "hide-part"), (Key::N, "normal"), (Key::M, "inspect.measure")] {
                if shortcut(ctx, Modifiers::NONE, key) {
                    self.run_command(app, command);
                    ctx.request_repaint();
                    return;
                }
            }
            if shortcut(ctx, Modifiers::ALT, Key::V) {
                self.compare_view(app);
                ctx.request_repaint();
            }
            if shortcut(ctx, Modifiers::COMMAND, Key::B) {
                self.run_row(app, ctx, "bom.change");
            }
            if shortcut(ctx, Modifiers::COMMAND | Modifiers::SHIFT, Key::S) {
                self.save_picture(app);
            } else if shortcut(ctx, Modifiers::COMMAND, Key::S) {
                self.save_view(app);
            }
            if shortcut(ctx, Modifiers::COMMAND, Key::L) {
                self.load_view(app);
            }
        }
        if self.loading.is_none() && shortcut(ctx, Modifiers::COMMAND, Key::O) {
            self.cancel_picture(app);
            if app.home.open {
                self.pick_direct(ctx);
            } else {
                self.run_row(app, ctx, "open");
            }
        }
    }

    fn escape(&mut self, app: &mut SolveApp, ctx: &egui::Context) -> bool {
        if self.menu.is_some() || self.hidden_open || self.ribbon.menu_open() {
            self.menu = None;
            self.hidden_open = false;
            app.viewer_menu = None;
            Menu::dismiss(ctx, Id::unique("part-menu"));
            Menu::dismiss(ctx, Id::unique("hidden-parts"));
            self.ribbon.dismiss(ctx);
        } else if Menu::any_open(ctx) || egui::Popup::is_any_open(ctx) {
            return false;
        } else if self.box_pending.is_some() || app.viewer_box_mode() {
            self.clear_box_pending(app);
            app.set_viewer_box_mode(false);
        } else if self.viewbook_open {
            self.viewbook.end_edit();
            self.book_report = None;
            self.viewbook_open = false;
        } else if !self.editing()
            && self.positions.is_none()
            && (!app.session.section.is_empty() || app.dialog.as_ref().is_some_and(|d| matches!(d.kind, dialogs::Kind::Section { .. })))
        {
            self.run_command(app, "section.clear");
        } else {
            return false;
        }
        ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
        true
    }

    pub(crate) fn fit_selection(&self, app: &mut SolveApp) {
        if let Some(bounds) = solidcraft_ui_egui::viewport::selection_bounds(app) {
            app.fit_bounds(bounds);
        } else if self.panel.has_selection() {
            let names = match context::placed_bodies(app, &self.panel.paths()) {
                Ok(names) => names,
                Err(error) => return app.set_status(error, true),
            };
            let original = std::mem::replace(&mut app.session.selection, names.into_iter().map(|name| Sel::Body { name }).collect());
            let bounds = solidcraft_ui_egui::viewport::selection_bounds(app);
            app.session.selection = original;
            if let Some(bounds) = bounds {
                app.fit_bounds(bounds);
            } else {
                app.fit_view();
            }
        } else {
            app.fit_view();
        }
    }

    pub(crate) fn locate_group(&mut self, app: &mut SolveApp) {
        if self.panel.extra_selection().iter().any(|path| path.starts_with("body:")) {
            self.fit_selection(app);
        } else {
            self.locate_selected(app);
        }
    }

    fn locate_part(&mut self, app: &mut SolveApp, path: String) {
        if let Some(name) = path.strip_prefix("body:") {
            self.return_to_group(app);
            let original = std::mem::replace(&mut app.session.selection, vec![Sel::Body { name: name.to_owned() }]);
            self.fit_selection(app);
            app.session.selection = original;
        } else {
            self.locate(app, path);
        }
    }

    pub(crate) fn editing(&self) -> bool {
        self.claim.is_some() || self.panel.counting() || self.panel.editing() || self.focus.choosing() || self.viewbook.is_renaming()
    }

    // Whole-part picking is asynchronous. Retain the actual ray, not the pointer
    // position after opening a menu or moving over the ribbon.
    fn remember_pick(&mut self, app: &SolveApp, ui: &Ui) {
        if self.editing() || app.dialog.is_some() || (app.viewer_box_mode() && app.viewer_menu.is_none()) {
            self.quick_pending = false;
            return;
        }
        let Some(rect) = app.viewport.rect else { return };
        let at = app.viewer_menu.or_else(|| {
            if !app.viewport.picking_part() {
                return None;
            }
            ui.input(|i| i.pointer.primary_clicked().then(|| i.pointer.interact_pos()).flatten())
        });
        if let Some(at) = at.filter(|p| rect.contains(*p)) {
            let (o, d) = solidcraft_ui_egui::viewport::projection(app, rect).ray(at);
            self.face_ray = Some(PickRay { origin: [o.x, o.y, o.z], dir: [d.x, d.y, d.z] });
            self.quick_pending = app.viewer_menu.is_none() && ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));
        } else if !app.viewport.picking_part() && app.session.selection.is_empty() {
            self.face_ray = None;
            self.quick_pending = false;
        }
    }

    fn picked_face(&self, app: &mut SolveApp, target: Option<Picked>) -> Result<Sel, String> {
        let ray = self.face_ray.as_ref().ok_or("请先在图中点选零件表面")?;
        let bodies = target.map(|part| context::placed_bodies(app, [&part.path])).transpose()?;
        let result = app.session.execute("view.pick", &serde_json::json!({"rays":[ray], "bodies":bodies})).map_err(|e| e.to_string())?;
        let hit = &result["hits"][0];
        let body = hit["body"].as_str().ok_or("请在选中零件上重新点选表面")?.to_owned();
        let [x, y, z] = serde_json::from_value::<[f64; 3]>(hit["point"].clone()).map_err(|e| e.to_string())?;
        let point = Vec3::new(x, y, z);
        if let Some(plane) = hit["section_plane"].as_u64() {
            Ok(Sel::CutFace { body, plane, point })
        } else {
            let index = hit["face"].as_u64().ok_or("此位置没有可用的面")? as usize;
            Ok(Sel::Face { body, index, point })
        }
    }

    fn measure_face(&self, app: &mut SolveApp, target: Option<Picked>) {
        match self.picked_face(app, target) {
            Ok(face) => {
                app.preferences.quick_measure = true;
                app.session.selection = vec![face];
            }
            Err(error) => app.set_status(error, true),
        }
    }

    pub(crate) fn normal_to_selection(&self, app: &mut SolveApp) {
        if app.viewer_normal_to_selection() {
            return;
        }
        let Some(part) = picked(app) else {
            solidcraft_ui_egui::viewport::look_at_selection(app);
            return;
        };
        let face = match self.picked_face(app, Some(part)) {
            Ok(face) => face,
            Err(error) => return app.set_status(error, true),
        };
        let whole = std::mem::replace(&mut app.session.selection, vec![face]);
        if solidcraft_engine::find_command("view.normal_to").is_some_and(|c| c.info(&app.session).disabled_reason.is_none()) {
            solidcraft_ui_egui::viewport::look_at_selection(app);
        } else {
            app.set_status("正视此面需要选择平面", true);
        }
        app.session.selection = whole;
    }

    pub(crate) fn try_apply_explode_factor(&mut self, app: &mut SolveApp, factor: f64) -> Result<(), String> {
        if !factor.is_finite() {
            return Err("拆解比例无效".into());
        }
        let clamped = factor.clamp(0.0, 1.0);
        if app.viewer.is_some() {
            let result = app.set_viewer_explode_factor(clamped);
            self.explode_factor = app.viewer_explode_factor();
            if result.is_err() && clamped > 0.0 && self.explode_factor <= 1e-6 {
                self.explode_open = false;
            }
            app.viewport.cancel_part_pick();
            result
        } else {
            self.explode_factor = clamped;
            app.viewport.cancel_part_pick();
            Ok(())
        }
    }

    pub(crate) fn apply_explode_factor(&mut self, app: &mut SolveApp, factor: f64) {
        if let Err(error) = self.try_apply_explode_factor(app, factor) {
            app.set_status(error, true);
        }
    }

    pub(crate) fn has_locator_offset(&self) -> bool {
        self.locator.saved_offset().is_some()
    }

    pub(crate) fn reset_annotation_positions(&mut self, app: &mut SolveApp) {
        self.panel.reset_label_offsets();
        self.locator.reset_offset();
        app.set_status("标注与定位小窗位置已复位", false);
    }

    fn begin_claim(&mut self, app: &mut SolveApp, row: u32) {
        if self.editing()
            || self.saving_picture()
            || app.is_loading_parts()
            || !self.panel.has_bom()
            || !self.rows.iter().any(|r| r.bom_row == row && r.state == BomMatchState::NotFound)
        {
            return;
        }
        app.viewport.cancel_part_pick();
        self.clear_box_pending(app);
        self.menu = None;
        app.viewer_menu = None;
        self.hidden_open = false;
        let visibility = app.session.visibility.clone();
        self.quick_pending = false;
        if let Err(error) = self.focus.reveal_for_claim(app) {
            app.session.visibility = visibility;
            app.set_status(error, true);
            return;
        }
        self.claim = Some(Claim {
            row,
            paths: BTreeSet::new(),
            visibility,
            selection: std::mem::take(&mut app.session.selection),
            camera: app.cam,
            box_mode: app.viewer_box_mode(),
            section: app.session.section_state(),
            dialog: app.dialog.take(),
        });
        app.session.set_section_state(Default::default());
        app.cancel_view_animation();
        app.set_viewer_box_mode(false);
        app.fit_view();
    }

    fn finish_claim(&mut self, app: &mut SolveApp, apply: bool) {
        if apply {
            let Some(draft) = &self.claim else { return };
            if draft.paths.is_empty() || app.viewport.picking_part() {
                return;
            }
            let occurrences = draft.paths.iter().map(|ids| path_text(ids)).collect();
            let action = ReviewAction::ClaimRow { bom_row: draft.row, occurrences };
            if let Err(error) = self.review_action(app, action) {
                app.set_status(error, true);
                return;
            }
        }
        let Some(draft) = self.claim.take() else { return };
        app.viewport.cancel_part_pick();
        app.set_viewer_box_mode(draft.box_mode);
        app.viewer_menu = None;
        if !apply {
            app.session.visibility = draft.visibility;
            app.session.selection = draft.selection;
            app.session.set_section_state(draft.section);
            app.dialog = draft.dialog;
            app.cancel_view_animation();
            app.cam = draft.camera;
        }
    }

    // Validate the display before replacing a row or discarding its claim draft.
    fn preview_mapping(&mut self, app: &mut SolveApp, key: u32, claimed: &BTreeSet<String>) -> Result<(), String> {
        let primary = self
            .panel
            .selected()
            .iter()
            .filter(|(row, _)| **row != key)
            .flat_map(|(_, paths)| paths)
            .chain(self.panel.extra_selection())
            .chain(claimed)
            .cloned()
            .collect();
        let mut next = self.focus.clone();
        let visibility = app.session.visibility.clone();
        if let Some(draft) = &self.claim {
            app.session.visibility.clone_from(&draft.visibility);
        }
        if let Err(error) = next.preview_mapping(app, &primary, claimed).and_then(|()| self.clear_display_tools(app)) {
            app.session.visibility = visibility;
            return Err(error);
        }
        self.focus = next;
        self.panel.mapping_changed(key, claimed);
        Ok(())
    }

    pub(crate) fn export_review_csv_to(&self, path: &Path) -> Result<review::ReviewSummary, String> {
        if !self.panel.has_bom() {
            return Err("请先关联物料清单".into());
        }
        if let Some(error) = &self.review_error {
            return Err(format!("核对记录存在错误，请先核查：{error}"));
        }
        let store = self.review_store.as_ref().ok_or("当前装配尚未建立核对记录")?;
        self.check_destination(path)?;
        review::export_review_csv(path, &self.baseline_rows, store)?;
        Ok(store.summary(&self.baseline_rows))
    }

    pub(crate) fn review_action(&mut self, app: &mut SolveApp, action: ReviewAction) -> Result<(), String> {
        if !self.panel.has_bom() {
            return Err("请先关联物料清单".into());
        }
        let key = match action {
            ReviewAction::ConfirmRow(k) | ReviewAction::WithdrawRow(k) | ReviewAction::ClaimRow { bom_row: k, .. } => k,
            ReviewAction::ExportCsv => {
                if let Some(error) = &self.review_error {
                    return Err(format!("核对记录存在错误，请先核查：{error}"));
                }
                let stem = self
                    .source
                    .as_ref()
                    .and_then(|s| s.bom.as_deref())
                    .and_then(Path::file_stem)
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "物料清单".to_owned());
                let Some(path) = rfd::FileDialog::new().add_filter("CSV 核对表", &["csv"]).set_file_name(format!("{stem}-核对表.csv")).save_file()
                else {
                    return Ok(());
                };
                let summary = self.export_review_csv_to(&path)?;
                app.set_status(
                    format!(
                        "核对表已导出 · 已匹配 {} / 已确认 {} / 待复核 {} / 未找到 {}",
                        summary.matched, summary.confirmed, summary.needs_review, summary.not_found
                    ),
                    false,
                );
                return Ok(());
            }
        };
        let index = self.rows.iter().position(|r| r.bom_row == key).ok_or("找不到待核对的物料行")?;
        let row = &self.rows[index];
        if let Some(error) = &self.review_error {
            return Err(format!("核对记录存在错误，为防覆盖已拒绝修改：{error}"));
        }
        let mut mapping = false;
        let message = if self.source.is_some() && self.review_store.is_some() {
            let baseline_index = self.baseline_rows.iter().position(|r| r.bom_row == key).ok_or("找不到原始物料行")?;
            let mut next_store = self.review_store.as_ref().ok_or("核对记录不可用")?.clone();
            let mut claimed_now = None;
            let mut pending_mapping: Option<BTreeSet<String>> = None;
            let mut affected: Vec<u32> = vec![key];
            let message = match action {
                ReviewAction::ConfirmRow(_)
                    if row.state == BomMatchState::NeedsReview && row.candidates.iter().any(|c| !c.occurrences.is_empty()) =>
                {
                    // One confirmation covers the whole part: its top-level row and process rows.
                    let chain = crate::panel::chain_rows(&self.baseline_rows, key);
                    let mut confirmed = 0;
                    for k in &chain {
                        let Some(other) = self.baseline_rows.iter().find(|r| r.bom_row == *k) else { continue };
                        if other.state == BomMatchState::NeedsReview && other.candidates.iter().any(|c| !c.occurrences.is_empty()) {
                            next_store.confirm_row(other)?;
                            confirmed += 1;
                        }
                    }
                    affected = chain;
                    if confirmed > 1 {
                        format!("已确认匹配 · 同一零件的 {confirmed} 行一起确认")
                    } else {
                        "已确认匹配".to_owned()
                    }
                }
                ReviewAction::WithdrawRow(_) if row.state == BomMatchState::Confirmed => {
                    let chain = crate::panel::chain_rows(&self.baseline_rows, key);
                    let was_claimed = chain.iter().any(|k| self.claimed_rows.contains(k));
                    if was_claimed {
                        pending_mapping = Some(BTreeSet::new());
                    }
                    for k in &chain {
                        next_store.withdraw_row(*k)?;
                    }
                    affected = chain;
                    claimed_now = Some(false);
                    "已退回复核".to_owned()
                }
                ReviewAction::ClaimRow { occurrences, .. } if row.state == BomMatchState::NotFound && !occurrences.is_empty() => {
                    let paths: BTreeSet<_> = position_roots(occurrences.iter().map(String::as_str)).into_iter().map(str::to_owned).collect();
                    for path in &paths {
                        let ids = import::path_ids(path)?;
                        let _ = app.session.occurrence_placement(&ids).map_err(|e| e.to_string())?;
                        if path_text(&ids) != *path || app.session.occurrence_bodies_shared(&ids, true).map_err(|e| e.to_string())?.is_empty() {
                            return Err("指定位置没有可显示的零件".into());
                        }
                    }
                    let ordered: Vec<String> = paths.iter().cloned().collect();
                    next_store.claim_row(&self.baseline_rows[baseline_index], ordered, None)?;
                    pending_mapping = Some(paths.clone());
                    claimed_now = Some(true);
                    format!("已认领 {} 件", paths.len())
                }
                _ => return Err("当前行的核对状态已变更".into()),
            };
            let source = self.source.as_ref().ok_or("请先打开装配")?;
            next_store.validate_for(source, &self.baseline_rows)?;
            let staged_focus = if let Some(claimed_paths) = &pending_mapping {
                let primary = self
                    .panel
                    .selected()
                    .iter()
                    .filter(|(r, _)| !affected.contains(r))
                    .flat_map(|(_, paths)| paths)
                    .chain(self.panel.extra_selection())
                    .chain(claimed_paths)
                    .cloned()
                    .collect();
                let prev_visibility = app.session.visibility.clone();
                if let Some(draft) = &self.claim {
                    app.session.visibility.clone_from(&draft.visibility);
                }
                let mut next_focus = self.focus.clone();
                if let Err(error) = next_focus.preview_mapping(app, &primary, claimed_paths) {
                    app.session.visibility = prev_visibility;
                    return Err(error);
                }
                Some((next_focus, prev_visibility))
            } else {
                None
            };
            if let Some(dir) = self.reviews_dir.as_deref()
                && let Err(error) = next_store.save_to_dir(dir)
            {
                if let Some((_, prev_visibility)) = staged_focus {
                    app.session.visibility = prev_visibility;
                }
                return Err(error);
            }
            if let Some((next_focus, prev_visibility)) = staged_focus {
                if let Err(error) = self.clear_display_tools(app) {
                    app.session.visibility = prev_visibility;
                    return Err(error);
                }
                if let Some(claimed_paths) = pending_mapping.as_ref() {
                    self.focus = next_focus;
                    for k in &affected {
                        self.panel.mapping_changed(*k, claimed_paths);
                    }
                    mapping = true;
                }
            }
            next_store.apply_to_rows(&self.baseline_rows, &mut self.rows);
            if let Some(claimed) = claimed_now {
                if claimed {
                    self.claimed_rows.insert(key);
                    self.panel.select_all_row(&self.rows[index]);
                } else {
                    for k in &affected {
                        self.claimed_rows.remove(k);
                    }
                }
            }
            self.review_store = Some(next_store);
            (message, affected)
        } else {
            let mut affected: Vec<u32> = vec![key];
            let message = match action {
                ReviewAction::ConfirmRow(_)
                    if row.state == BomMatchState::NeedsReview && row.candidates.iter().any(|c| !c.occurrences.is_empty()) =>
                {
                    let chain = crate::panel::chain_rows(&self.rows, key);
                    let mut confirmed = 0;
                    for k in &chain {
                        if let Some(other) = self.rows.iter_mut().find(|r| r.bom_row == *k)
                            && other.state == BomMatchState::NeedsReview
                            && other.candidates.iter().any(|c| !c.occurrences.is_empty())
                        {
                            other.state = BomMatchState::Confirmed;
                            confirmed += 1;
                        }
                    }
                    affected = chain;
                    if confirmed > 1 {
                        format!("已确认匹配 · 同一零件的 {confirmed} 行一起确认")
                    } else {
                        "已确认匹配".to_owned()
                    }
                }
                ReviewAction::WithdrawRow(_) if row.state == BomMatchState::Confirmed => {
                    let chain = crate::panel::chain_rows(&self.rows, key);
                    for k in &chain {
                        let Some(index) = self.rows.iter().position(|r| r.bom_row == *k) else { continue };
                        if self.claimed_rows.contains(k) {
                            self.preview_mapping(app, *k, &BTreeSet::new())?;
                            mapping = true;
                            self.claimed_rows.remove(k);
                            self.rows[index].candidates.clear();
                            self.rows[index].state = BomMatchState::NotFound;
                        } else if self.rows[index].state == BomMatchState::Confirmed {
                            self.rows[index].state = BomMatchState::NeedsReview;
                        }
                    }
                    affected = chain;
                    "已退回复核".to_owned()
                }
                ReviewAction::ClaimRow { occurrences, .. } if row.state == BomMatchState::NotFound && !occurrences.is_empty() => {
                    let mut by_name = BTreeMap::<String, Vec<String>>::new();
                    let paths: BTreeSet<_> = position_roots(occurrences.iter().map(String::as_str)).into_iter().map(str::to_owned).collect();
                    for path in &paths {
                        let ids = import::path_ids(path)?;
                        let placed = app.session.occurrence_placement(&ids).map_err(|e| e.to_string())?;
                        if path_text(&ids) != *path || app.session.occurrence_bodies_shared(&ids, true).map_err(|e| e.to_string())?.is_empty() {
                            return Err("指定位置没有可显示的零件".into());
                        }
                        by_name.entry(placed.name).or_default().push(path.clone());
                    }
                    self.preview_mapping(app, key, &paths)?;
                    let row = &mut self.rows[index];
                    row.candidates = by_name
                        .into_iter()
                        .map(|(component, occurrences)| BomCandidateGroup {
                            component,
                            count: occurrences.len() as u32,
                            occurrences,
                            reason: "3D 指定零件".into(),
                        })
                        .collect();
                    row.state = BomMatchState::Confirmed;
                    mapping = true;
                    self.claimed_rows.insert(key);
                    self.panel.select_all_row(row);
                    format!("已认领 {} 件", paths.len())
                }
                _ => return Err("当前行的核对状态已变更".into()),
            };
            (message, affected)
        };
        let (message, affected) = message;
        for k in &affected {
            self.panel.review_changed(&self.rows, *k);
        }
        if mapping {
            self.box_pending = None;
            app.session.selection.clear();
            self.focus.sync_panel(&mut self.panel);
            self.finish_display(app, self.focus.paths(&self.panel), true);
        }
        app.set_status(format!("第 {key} 行 · {message}"), false);
        Ok(())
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

    pub(crate) fn roll(&mut self, app: &mut SolveApp, degrees: f64) {
        if !app.preferences.navigation.free_orbit {
            self.toggle_orbit_mode(app);
        }
        app.roll_viewer_view(degrees);
    }

    pub(crate) fn toggle_box_mode(&mut self, app: &mut SolveApp) {
        if (self.editing() && self.claim.is_none()) || app.is_loading_parts() {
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
        PendingBox { hits, action: PickAction::Box { crossing } }
    }

    fn controls_rect(app: &SolveApp, view: Rect) -> Rect {
        let t = Tokens::get();
        let bar_w = 254.0_f32.min((view.width() - t.space_16).max(1.0));
        let bar_h = (t.control_height + t.space_8).max(32.0);
        if let Some(nav) = app.viewer_navigation_rect().filter(|r| r.intersects(view)) {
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
        }
    }

    fn viewport_controls_bar(&mut self, app: &mut SolveApp, ui: &mut Ui, view: Rect) {
        let t = Tokens::get();
        let rect = Self::controls_rect(app, view);
        let bar_w = rect.width();
        let mut bar = ui.new_child(UiBuilder::new().id_salt("viewer-quick-bar").max_rect(rect).layout(Layout::left_to_right(Align::Center)));
        let shown = Container::completion_notice_frame(ui.ctx()).inner_margin(egui::Margin::symmetric(t.space_6 as i8, t.space_2 as i8)).show(
            &mut bar,
            |ui| {
                ui.spacing_mut().item_spacing.x = t.space_4;
                let free = app.preferences.navigation.free_orbit;
                let box_on = app.viewer_box_mode();
                let box_enabled = (!self.editing() || self.claim.is_some()) && !app.is_loading_parts() && app.dialog.is_none();
                if bar_w < 220.0 {
                    let tools = kit::button(ui, "视口工具", kit::Button::Small);
                    let items = [
                        Item::action("box.select", "框选", "square").key("B").checked(box_on).on_if(box_enabled),
                        Item::action("view.level", "摆正", "rotate-ccw"),
                        Item::action("orbit.free", "360° 自由", "orbit").checked(free),
                        Item::action("orbit.level", "水平转台", "orbit").checked(!free),
                        Item::action("explode", "拆解", "explode").checked(self.explode_open).on_if(!self.editing() && !app.is_loading_parts()),
                    ];
                    let out = Menu::button_items_output(&tools, &items);
                    if let Some(rect) = out.rect {
                        app.register_viewer_overlay(rect);
                    }
                    if let Some(item) = out.picked {
                        self.run_command(app, &item.id);
                    }
                    return;
                }
                let orbit_style = if free { kit::Button::SmallSelected } else { kit::Button::Small };
                let orbit_label = if free { "360°自由" } else { "水平转台" };
                if kit::button(ui, orbit_label, orbit_style).backing_on_hover_text("切换 360° 自由旋转与水平转台（Alt+左键可滚转）").clicked()
                {
                    self.toggle_orbit_mode(app);
                }
                if kit::button(ui, "摆正", kit::Button::Small).backing_on_hover_text("保持观察方向，将画面滚转角归零").clicked() {
                    let _ = app.run("view.level", serde_json::json!({}));
                }
                let box_style = if box_on { kit::Button::SmallSelected } else { kit::Button::Small };
                if ui
                    .add_enabled_ui(box_enabled, |ui| kit::button(ui, "框选", box_style))
                    .inner
                    .backing_on_hover_text("框选组合 (B)：左→右窗口全包，右→左交叉框选；也可随时 Shift+左键拖拽")
                    .clicked()
                {
                    self.toggle_box_mode(app);
                }
                if bar_w >= 242.0 && self.claim.is_none() {
                    let style = if self.explode_open { kit::Button::SmallSelected } else { kit::Button::Small };
                    if ui.add_enabled_ui(!self.editing() && !app.is_loading_parts(), |ui| kit::button(ui, "拆解", style)).inner.clicked() {
                        self.run_command(app, "explode");
                    }
                }
            },
        );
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
        let shown = Container::completion_notice_frame(ui.ctx()).inner_margin(egui::Margin::symmetric(t.space_4 as i8, t.space_2 as i8)).show(
            &mut chip,
            |ui| {
                ui.spacing_mut().item_spacing.x = t.space_4;
                if kit::button(ui, "↺15°", kit::Button::Small).backing_on_hover_text("逆时针平面滚转 15°").clicked() {
                    self.roll(app, -15.0);
                }
                if kit::button(ui, "↻15°", kit::Button::Small).backing_on_hover_text("顺时针平面滚转 15°").clicked() {
                    self.roll(app, 15.0);
                }
            },
        );
        app.register_viewer_overlay(shown.response.rect);
    }

    fn claim_panel(&mut self, app: &mut SolveApp, ui: &mut Ui) {
        let Some(draft) = &mut self.claim else { return };
        let t = Tokens::get();
        let mut remove = None;
        ui.add_space(t.space_6);
        if let Some(row) = self.rows.iter().find(|r| r.bom_row == draft.row) {
            kit::text(ui, &format!("{} · {}", row.part_no, row.name), kit::Text::Inline);
        }
        ui.separator();
        egui::ScrollArea::vertical().id_salt("claim-list").show_rows(ui, kit::TREE_ROW_HEIGHT, draft.paths.len(), |ui, range| {
            for path in draft.paths.iter().skip(range.start).take(range.len()) {
                let key = path_text(path);
                let name = path.last().and_then(|id| self.panel.name_of(*id)).unwrap_or(&key);
                let target = format!("claim-remove:{key}");
                let action = kit::TreeAction { icon: "close", hover_only: false, label: "移出认领", reason: None, target: &target };
                let entry = kit::Row { label: name, count: &key, actions: &[action], selected: true, ..Default::default() };
                let response = kit::tree_row(ui, ui.make_persistent_id(("claim", path)), &entry);
                if response.actions.first().is_some_and(egui::Response::clicked) {
                    remove = Some(path.clone());
                }
            }
        });
        if let Some(path) = remove {
            draft.paths.remove(&path);
            draft.preview(app);
        }
    }

    fn claim_bar(&mut self, app: &mut SolveApp, ui: &mut Ui, view: Rect) {
        let Some(draft) = &self.claim else { return };
        let t = Tokens::get();
        let width = (view.width() - t.space_24).clamp(1.0, 550.0);
        let mut top = view.top() + t.space_12 + if app.session.section.is_empty() { 0.0 } else { STATUS_HEIGHT };
        if let Some(compass) = app.viewer_compass_rect().filter(|r| r.left() - view.left() < 330.0) {
            top = top.max(compass.bottom() + t.space_8);
        }
        let rect = Rect::from_min_size(egui::pos2(view.left() + t.space_12, top), egui::vec2(width, t.control_height));
        let mut bar = ui.new_child(UiBuilder::new().id_salt("claim-actions").max_rect(rect).layout(Layout::top_down(Align::Min)));
        let mut action = None;
        let frame = Container::completion_notice_frame(ui.ctx()).inner_margin(egui::Margin::symmetric(t.space_8 as i8, t.space_4 as i8));
        let shown = frame.show(&mut bar, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = t.space_6;
                kit::text(ui, &format!("认领第 {} 行", draft.row), kit::Text::Inline);
                kit::settings_state_badge(ui, &format!("已选 {} 件", draft.paths.len()), kit::SettingsBadgeTone::Accent);
                if ui
                    .add_enabled_ui(!draft.paths.is_empty() && !app.viewport.picking_part(), |ui| kit::primary_button(ui, "完成认领"))
                    .inner
                    .clicked()
                {
                    action = Some(true);
                }
                if kit::button(ui, "取消", kit::Button::Small).backing_on_hover_text("取消认领 (Esc)").clicked() {
                    action = Some(false);
                }
            });
        });
        app.register_viewer_overlay(shown.response.rect);
        if let Some(apply) = action {
            self.finish_claim(app, apply);
            ui.ctx().request_repaint();
        }
    }

    fn hidden_menu(&mut self, app: &mut SolveApp, ui: &mut Ui, rect: Rect) {
        let count = self.focus.hidden().len();
        let label = format!("已隐藏 {count} 件");
        let button = kit::button_at(ui, "viewer.hidden", rect, label, kit::Button::Small);
        app.register_viewer_overlay(button.rect);
        let clicked = button.clicked();
        if clicked {
            button.surrender_focus();
            self.hidden_open = !self.hidden_open;
        }
        if !self.hidden_open {
            return;
        }
        let mut items = vec![Item::action("restore-hidden", "全部恢复", "eye"), Item::sep()];
        items.extend(self.focus.hidden().iter().map(|(id, name)| {
            let label = if id.starts_with("body:") { name.clone() } else { format!("{name} · {id}") };
            Item::action(&format!("restore:{id}"), &label, "eye")
        }));
        let out = Menu::popup(ui.ctx(), Id::unique("hidden-parts"), MenuAnchor::Rect(rect), &items, clicked);
        if let Some(rect) = out.rect {
            app.register_viewer_overlay(rect);
        }
        if let Some(item) = out.picked {
            if item.id == "restore-hidden" {
                self.restore_hidden(app, None);
            } else if let Some(path) = item.id.strip_prefix("restore:") {
                self.restore_hidden(app, Some(path));
            }
        }
        if out.close {
            self.hidden_open = false;
        }
    }

    fn viewport_options(&mut self, app: &mut SolveApp, ui: &mut Ui, view: Rect) -> f32 {
        let t = Tokens::get();
        let mut top = view.top()
            + t.space_12
            + if app.session.section.is_empty() { 0.0 } else { STATUS_HEIGHT }
            + if self.locating() { STATUS_HEIGHT } else { 0.0 };
        let left = view.left() + t.space_12;
        let mut right = view.right() - t.space_12;
        if let Some(compass) = app.viewer_compass_rect().filter(|r| r.intersects(view)) {
            let available = compass.left() - t.space_12;
            if available - left >= 215.0 {
                right = right.min(available);
            } else {
                top = top.max(compass.bottom() + t.control_height + t.space_16);
            }
        }
        let mut cursor = egui::pos2(left, top);
        let mut bottom = view.top();
        let mut area = |width: f32| {
            if cursor.x > left && cursor.x + width > right {
                cursor = egui::pos2(left, bottom + t.space_6);
            }
            let rect = Rect::from_min_size(cursor, egui::vec2(width.min((right - left).max(1.0)), t.control_height + t.space_8));
            cursor.x = rect.right() + t.space_8;
            bottom = rect.bottom();
            rect
        };
        if self.focus.shows_opacity() && self.panel.has_selection() {
            let mut opacity = self.focus.opacity();
            let rect = area(247.0);
            if percent_control(app, ui, rect, "不透明度", &mut opacity, 10) {
                self.set_opacity(app, opacity);
            }
        }
        if self.explode_open {
            let mut percent = (self.explode_factor * 100.0).round() as u8;
            let rect = area(221.0);
            if percent_control(app, ui, rect, "拆解", &mut percent, 0) {
                self.apply_explode_factor(app, f64::from(percent) / 100.0);
            }
        }
        if self.focus.has_hidden() {
            let mut rect = area(126.0);
            rect = rect.translate(egui::vec2(right - rect.right(), 0.0));
            self.hidden_menu(app, ui, rect);
        }
        bottom
    }

    fn box_pick_bar(&mut self, app: &mut SolveApp, ui: &mut Ui, view: Rect) {
        let Some(pending) = self.box_pending.as_ref() else { return };
        let t = Tokens::get();
        if let Some(hit) = pending.hits.iter().find(|h| h.rows.len() > 1) {
            let candidates = hit.rows.clone();
            let first = hit.path.clone();
            let count = pending.hits.iter().filter(|h| h.rows.len() > 1).count();
            let mut picked = None;
            let close =
                kit::Window::new(Id::unique("viewer-box-row"), "list", solidcraft_ui_egui::tr!("viewer.place.resolve")).show_body(ui.ctx(), |ui| {
                    let label = solidcraft_ui_egui::tr!("viewer.place.resolve_count", path = &first, count = &count.to_string());
                    kit::text(ui, &label, kit::Text::Inline);
                    egui::ScrollArea::vertical().max_height(320.).show(ui, |ui| {
                        for key in &candidates {
                            if let Some(row) = self.rows.iter().find(|r| r.bom_row == *key) {
                                let number = solidcraft_ui_egui::tr!("viewer.place.rows_title", row = &key.to_string());
                                let entry = kit::Row {
                                    label: &format!("{number} · {}", row.name),
                                    subtitle: &row.part_no,
                                    count: &row.sequence,
                                    ..Default::default()
                                };
                                if kit::tree_row(ui, ui.make_persistent_id(key), &entry).clicked {
                                    picked = Some(*key)
                                }
                            }
                        }
                    });
                });
            if close {
                self.clear_box_pending(app);
            } else if let Some(key) = picked
                && let Some(pending) = &mut self.box_pending
            {
                pending.assign(&first, key);
                ui.ctx().request_repaint();
            }
            return;
        }
        let PickAction::Box { crossing } = pending.action else {
            if let Some(resolved) = self.box_pending.take() {
                self.commit_hits(app, resolved);
            }
            ui.ctx().request_repaint();
            return;
        };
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

        let nav_top = app.viewer_navigation_rect().filter(|r| r.intersects(view)).map_or(view.bottom() - t.space_12, |nav| nav.top());
        let width = 470.0_f32.min((view.width() - t.space_24).max(1.0));
        let height = if width < 240.0 {
            240.0
        } else if width < 420.0 {
            132.0
        } else {
            91.0
        };
        let left = (view.center().x - width * 0.5).max(view.left() + t.space_12);
        let top = (nav_top - height - t.space_12).max(view.top() + STATUS_HEIGHT + t.space_8);
        let area = Rect::from_min_size(egui::pos2(left, top), egui::vec2(width, height));
        let mut action = None;
        let mut card = ui.new_child(UiBuilder::new().id_salt("viewer-box-actions").max_rect(area).layout(Layout::top_down(Align::Min)));
        let shown = Container::completion_notice_frame(ui.ctx()).inner_margin(egui::Margin::symmetric(t.space_10 as i8, t.space_6 as i8)).show(
            &mut card,
            |ui| {
                ui.horizontal_wrapped(|ui| {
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
            },
        );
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

    fn resolve_paths(&mut self, app: &mut SolveApp, paths: &[String], action: PickAction) {
        let hits = self.panel.path_hits(&self.rows, paths);
        let request = PendingBox { hits, action };
        if request.hits.iter().any(|h| h.rows.len() > 1) {
            app.show_clean(false);
            self.box_pending = Some(request);
        } else {
            self.commit_hits(app, request)
        }
    }

    fn commit_hits(&mut self, app: &mut SolveApp, pending: PendingBox) {
        let hits = &pending.hits;
        let changed = match pending.action {
            PickAction::Toggle => {
                let mut changed = false;
                for hit in hits {
                    changed |= self.panel.combo_toggle(&self.rows, hit);
                }
                changed
            }
            PickAction::Add => self.panel.apply_box_local(&self.rows, hits, false, false),
            PickAction::Show => self.panel.apply_box_local(&self.rows, hits, true, false),
            PickAction::Step(index) => return self.show_block_step(app, index, hits),
            PickAction::Box { .. } => return,
        };
        if changed || matches!(pending.action, PickAction::Show) {
            self.update_selection(app, true);
        }
    }

    /// White model for SOP pictures: the uncoloured parts go white and the edges are left out.
    pub(crate) fn toggle_sop_look(&mut self, app: &mut SolveApp) {
        if self.editing() {
            return;
        }
        if self.block_step {
            self.leave_step_colours(app);
        }
        let on = !self.panel.white_model();
        self.panel.set_white_model(on);
        if on {
            self.saved_style = Some(app.ui.visual_style);
            if let Err(error) = app.run("view.visual_style", serde_json::json!({ "style": "shaded" })) {
                app.set_status(error, true);
            }
        } else if let Some(style) = self.saved_style.take() {
            self.set_visual_style(app, style);
        }
        app.session.selection.clear();
        self.panel.refresh_colours(app, false);
    }

    fn set_visual_style(&mut self, app: &mut SolveApp, style: u8) {
        if let Some(name) = ribbon::style_name(style)
            && let Err(error) = app.run("view.visual_style", serde_json::json!({ "style": name }))
        {
            app.set_status(error, true);
        }
    }

    /// 结束搭积木逐步显示：自动配色和视觉样式回到进入前的设置，白模关闭。
    fn end_block_step(&mut self, app: &mut SolveApp) {
        if !self.block_step {
            return;
        }
        if !self.focus.choosing() {
            self.focus.use_references(BTreeMap::new());
        }
        self.leave_step_colours(app);
    }

    fn leave_step_colours(&mut self, app: &mut SolveApp) {
        self.block_step = false;
        if let Some(auto) = self.step_auto.take() {
            self.panel.auto_colours(auto);
        }
        if self.panel.white_model() {
            self.panel.set_white_model(false);
            if let Some(style) = self.saved_style.take() {
                self.set_visual_style(app, style);
            }
        }
        app.session.selection.clear();
        self.panel.refresh_colours(app, false);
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
                    if self.block_step {
                        self.leave_step_colours(app)
                    }
                    if self.panel.white_model() {
                        self.toggle_sop_look(app)
                    }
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
        let inset = if self.focus.local_inset(&self.panel) {
            let mut room = view;
            if !app.is_clean() {
                room.max.y = Self::controls_rect(app, view).top().max(view.top());
            }
            self.locator.draw(app, &self.panel, ui, room, top)
        } else {
            None
        };
        self.panel.draw_labels(app, ui, view, top, &self.rows, inset);
    }

    pub fn show_all(&mut self, app: &mut SolveApp) {
        if self.editing() {
            return;
        }
        self.hidden_open = false;
        self.box_pending = None;
        if let Err(error) = self.focus.reset(app) {
            app.set_status(error, true);
            return;
        }
        self.panel.clear();
        self.isolate(app);
    }

    pub fn saving_picture(&self) -> bool {
        self.picture.is_some() || self.writing.is_some() || self.batch_export.is_some()
    }

    pub fn take_clear_cache_request(&mut self) -> bool {
        std::mem::take(&mut self.clear_cache_requested)
    }

    pub fn set_clearing_cache(&mut self, clearing: bool) {
        self.clearing_cache = clearing;
    }

    pub fn save_picture(&mut self, app: &mut SolveApp) {
        if self.saving_picture() || self.loading.is_some() || app.home.open {
            return;
        }
        if let Some(error) = &self.display_error {
            app.set_status(format!("显示未更新，无法存图：{error}"), true);
            return;
        }
        if self.editing() {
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
        if let Err(error) = self.begin_picture(app, path, true) {
            app.set_status(error, true);
        }
    }

    fn begin_picture(&mut self, app: &mut SolveApp, path: PathBuf, allow_replace: bool) -> Result<(), String> {
        let exists = path.try_exists().map_err(|error| format!("无法核对保存位置：{error}"))?;
        if exists && !allow_replace {
            return Err(format!("同名文件已存在：{}", path.display()));
        }
        let replace = exists && allow_replace;
        app.viewport.cancel_part_pick();
        self.box_pending = None;
        // A picked part is drawn in the selection colour.
        let selection = std::mem::take(&mut app.session.selection);
        let clean = app.is_clean();
        let look = (app.ui.dark, app.preferences.viewport_background);
        (app.ui.dark, app.preferences.viewport_background) = (false, Some([255; 3]));
        self.picture = Some(Picture { path, replace, selection, clean, look, frames: 0, framing: None, shot: None });
        app.show_clean(true);
        Ok(())
    }

    pub fn upload_failed(&mut self, app: &mut SolveApp, error: String) {
        if let Some(mut batch) = self.batch_export.take() {
            batch.cancel();
            let _ = batch.finish_manifest();
        }
        self.end_picture(app);
        self.restore_batch_workbench(app);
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
            if let Some(mut batch) = self.batch_export.take() {
                batch.cancel();
                let (saved, failed) = batch.counts();
                match batch.finish_manifest() {
                    Ok(_) => app.set_status(format!("已取消批量出图（已存 {saved} 张，失败 {failed} 张）"), false),
                    Err(error) => app.set_status(format!("已取消批量出图（已存 {saved} 张，失败 {failed} 张），但索引保存失败：{error}"), true),
                }
                self.restore_batch_workbench(app);
            } else {
                app.set_status("已取消保存图片", false);
            }
        }
    }

    fn persist_viewbook(&self) -> Result<(), String> {
        let Some(source) = self.source.as_ref() else { return Ok(()) };
        self.viewbook.save_to_dir(&self.viewbooks_dir, &source.assembly.sha256, source.bom_sha256.as_deref()).map(|_| ())
    }

    fn advance_batch_export(&mut self, app: &mut SolveApp, ctx: &egui::Context) {
        if self.batch_export.is_some()
            && self.batch_workbench.is_none()
            && let Err(e) = self.keep_batch_workbench(app)
        {
            self.batch_export = None;
            return app.set_status(e, true);
        }
        while self.picture.is_none() && self.writing.is_none() {
            let done = self.batch_export.as_ref().is_some_and(|batch| batch.cancelled() || batch.finished());
            if done {
                if let Some(batch) = self.batch_export.take() {
                    let (saved, failed) = batch.counts();
                    match batch.finish_manifest() {
                        Ok(manifest) => app.set_status(
                            format!(
                                "视图册导出完成 · 成功 {saved} 张{}（清单：{}）",
                                if failed > 0 { format!(" / 失败 {failed} 张") } else { String::new() },
                                manifest.display()
                            ),
                            failed > 0,
                        ),
                        Err(error) => app.set_status(error, true),
                    }
                    self.restore_batch_workbench(app);
                    ctx.request_repaint();
                }
                return;
            }
            let Some((path, snap)) = self.batch_export.as_ref().and_then(|batch| {
                let path = batch.next_output_path()?;
                let (_, snap) = batch.current_entry()?;
                Some((path, snap.clone()))
            }) else {
                return;
            };
            if let Err(error) = self.check_destination(&path).and_then(|()| self.restore_view(app, &snap)) {
                if let Some(batch) = &mut self.batch_export {
                    batch.mark_failed(&error);
                }
                continue;
            }
            if let Err(error) = self.begin_picture(app, path, false) {
                if let Some(batch) = &mut self.batch_export {
                    batch.mark_failed(&error);
                }
                continue;
            }
            ctx.request_repaint();
            return;
        }
    }

    fn handle_viewbook_action(&mut self, app: &mut SolveApp, ctx: &egui::Context, action: viewbook::ViewBookAction) {
        if self.saving_picture() && !matches!(action, viewbook::ViewBookAction::CancelExport | viewbook::ViewBookAction::Close) {
            return;
        }
        if self.viewbook.is_renaming() && !matches!(action, viewbook::ViewBookAction::Edit { .. }) {
            return app.set_status(solidcraft_ui_egui::tr!("viewer.book.locked").to_owned(), true);
        }
        let mutating = matches!(
            action,
            viewbook::ViewBookAction::CaptureCurrent
                | viewbook::ViewBookAction::Replace(_)
                | viewbook::ViewBookAction::Edit { .. }
                | viewbook::ViewBookAction::Move { .. }
                | viewbook::ViewBookAction::Delete(_)
        );
        if mutating && let Some(error) = &self.viewbook_error {
            app.set_status(format!("视图册原文件存在错误，为防覆盖已拒绝写入：{error}"), true);
            return;
        }
        self.confirm_shared = None;
        let mut preview = None;
        let mut forget = None;
        let rollback = mutating.then(|| (self.viewbook.clone(), self.viewbook_active));
        match action {
            viewbook::ViewBookAction::Check => self.inspect_book(),
            viewbook::ViewBookAction::ImportBook => {
                if let Some(path) = rfd::FileDialog::new().add_filter(solidcraft_ui_egui::tr!("viewer.book.title"), &["json"]).pick_file() {
                    self.open_stations(app, &path);
                }
            }
            viewbook::ViewBookAction::ExportBook => self.export_book(app),
            viewbook::ViewBookAction::CaptureCurrent => match self.snapshot(app) {
                Ok(snap) => {
                    let title = (!snap.title.trim().is_empty()).then(|| snap.title.clone());
                    let index = self.viewbook.add_entry(title.as_deref(), "", snap);
                    self.viewbook_active = Some(index);
                    preview = Some((index, true));
                    app.set_status("已收入视图册", false);
                }
                Err(error) => return app.set_status(error, true),
            },
            viewbook::ViewBookAction::Activate(index) if self.has_station_edits(app) => {
                self.ask_transition(viewbook::ViewBookAction::Switch(index));
            }
            viewbook::ViewBookAction::LoadExternal(path) => self.load_external(app, &path),
            viewbook::ViewBookAction::ShowStep(index) => {
                if let Some(block) = self.blocks.blocks.get(index) {
                    let paths = block.paths.clone();
                    self.resolve_paths(app, &paths, PickAction::Step(index));
                }
            }
            viewbook::ViewBookAction::Activate(index) | viewbook::ViewBookAction::Switch(index) => {
                if let Some(snap) = self.viewbook.entries().get(index).map(|entry| entry.snapshot.clone()) {
                    match self.restore_view(app, &snap) {
                        Ok(()) => {
                            self.book_report = None;
                            self.viewbook_active = Some(index);
                            preview = Some((index, false));
                            app.set_status("已切换视图", false);
                        }
                        Err(error) => return app.set_status(error, true),
                    }
                }
            }
            viewbook::ViewBookAction::Replace(index) => match self.snapshot(app) {
                Ok(snap) => {
                    if !self.viewbook.replace_entry(index, snap) {
                        return;
                    }
                    {
                        self.viewbook_active = Some(index);
                        preview = Some((index, true));
                        app.set_status("已更新视图条目", false);
                    }
                }
                Err(error) => return app.set_status(error, true),
            },
            viewbook::ViewBookAction::Edit { index, name, note } => {
                if self.viewbook.entries().get(index).is_some_and(|old| old.name == name && old.note == note) {
                    return self.viewbook.end_edit();
                }
                if !self.viewbook.edit_entry(index, &name, note) {
                    return app.set_status(solidcraft_ui_egui::tr!("viewer.book.name").to_owned(), true);
                }
                self.viewbook.end_edit();
            }
            viewbook::ViewBookAction::Move { from, to } => {
                if !self.viewbook.move_entry(from, to) {
                    return;
                }
                {
                    self.viewbook_active = self.viewbook_active.map(|active| {
                        if active == from {
                            to
                        } else if from < to && active > from && active <= to {
                            active - 1
                        } else if to < from && active >= to && active < from {
                            active + 1
                        } else {
                            active
                        }
                    });
                }
            }
            viewbook::ViewBookAction::Delete(index) => {
                forget = self.viewbook.entries().get(index).map(|v| v.id.clone());
                if !self.viewbook.delete_entry(index) {
                    return;
                }
                {
                    self.viewbook_active = self.viewbook_active.and_then(|active| {
                        if active == index {
                            None
                        } else if active > index {
                            Some(active - 1)
                        } else {
                            Some(active)
                        }
                    });
                }
            }
            viewbook::ViewBookAction::ExportAllPng => {
                if self.saving_picture() || self.viewbook.entries().is_empty() {
                    return;
                }
                let Some(dir) = rfd::FileDialog::new().pick_folder() else { return };
                let batch = viewbook::BatchExport::start(dir, self.viewbook.entries());
                if let Err(error) = batch.check_targets() {
                    app.set_status(error, true);
                    return;
                }
                self.batch_export = Some(batch);
                self.advance_batch_export(app, ctx);
            }
            viewbook::ViewBookAction::CancelExport => {
                if let Some(batch) = &mut self.batch_export {
                    batch.cancel();
                }
                if self.picture.is_some() {
                    self.cancel_picture(app);
                } else {
                    self.advance_batch_export(app, ctx);
                }
            }
            viewbook::ViewBookAction::Close => {
                self.viewbook.end_edit();
                if self.book_report.take().is_none() {
                    self.viewbook_open = false
                }
            }
        }
        if let Some((book, active)) = rollback {
            self.book_report = None;
            if let Err(error) = self.persist_viewbook() {
                self.viewbook = book;
                self.viewbook_active = active;
                app.set_status(format!("{} · {error}", solidcraft_ui_egui::tr!("viewer.book.store_error")), true);
                return;
            }
        }
        if let Some(id) = forget {
            self.station_previews.forget(&id)
        }
        if preview.is_some() || self.viewbook_active.is_none() {
            self.captured = None
        }
        if let Some((index, replace)) = preview
            && let Some(entry) = self.viewbook.entries().get(index)
            && let Ok(snap) = self.snapshot(app)
        {
            self.captured = Some(snap.clone());
            self.station_previews.request(&entry.id, snap, replace);
        }
        ctx.request_repaint();
    }

    fn viewport_readout(&self, app: &mut SolveApp, ui: &mut Ui, view: Rect) {
        let whole_part_only =
            !app.session.selection.is_empty() && app.session.selection.iter().all(|sel| matches!(sel, Sel::Occurrence { .. } | Sel::Body { .. }));
        let text = if app.preferences.quick_measure
            && whole_part_only
            && let Some(summary) = app.viewer_quick_measure_summary()
        {
            format!("快测 · {summary}")
        } else if self.menu.is_none()
            && self.box_pending.is_none()
            && let Some(hover) = app.viewer_hovered_part()
        {
            let row_tag = hover
                .occurrence_path
                .as_deref()
                .map(path_text)
                .and_then(|path| rows_of(&self.rows, &path).into_iter().next())
                .and_then(|key| self.rows.iter().find(|r| r.bom_row == key))
                .map(|row| format!(" · {}", row.part_no))
                .unwrap_or_default();
            format!("{}{row_tag}", hover.display_name)
        } else {
            return;
        };
        let t = Tokens::get();
        let width = (view.width() * 0.48).clamp(160.0, 420.0);
        let height = (t.control_height + t.space_4).max(28.0);
        let at = egui::pos2(view.left() + t.space_12, (view.bottom() - height - t.space_12).max(view.top() + t.space_8));
        let area = Rect::from_min_size(at, egui::vec2(width, height));
        let mut chip = ui.new_child(UiBuilder::new().id_salt("viewer-live-readout").max_rect(area).layout(Layout::left_to_right(Align::Center)));
        let shown = Container::completion_notice_frame(ui.ctx()).inner_margin(egui::Margin::symmetric(t.space_8 as i8, t.space_4 as i8)).show(
            &mut chip,
            |ui| {
                ui.add(egui::Label::new(egui::RichText::new(text).size(t.font_small).color(t.text)).truncate());
            },
        );
        app.register_viewer_overlay(shown.response.rect);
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
                if let Some(batch) = &mut self.batch_export {
                    batch.mark_saved();
                    self.advance_batch_export(app, ctx);
                    self.batch_export.is_none()
                } else {
                    app.set_status(format!("已保存 {}", path.display()), false);
                    true
                }
            }
            Err(error) => {
                solidcraft_engine::note!("picture write failed: {error}");
                if let Some(batch) = &mut self.batch_export {
                    batch.mark_failed(&error);
                    self.advance_batch_export(app, ctx);
                } else {
                    app.set_status_sticky(format!("图片保存失败：{error}"));
                }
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
                let full = format!("图片未保存，标注定位失败：{message}");
                app.set_status_sticky(full.clone());
                self.end_picture(app);
                if let Some(batch) = &mut self.batch_export {
                    batch.mark_failed(&full);
                    self.advance_batch_export(app, ctx);
                }
                return;
            }
            Ok(true) => {}
        }
        if self.focus.local_inset(&self.panel) {
            if let Some(error) = &self.locator.error {
                let full = format!("图片未保存，整机定位失败：{error}");
                app.set_status_sticky(full.clone());
                self.end_picture(app);
                if let Some(batch) = &mut self.batch_export {
                    batch.mark_failed(&full);
                    self.advance_batch_export(app, ctx);
                }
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
                let full = format!("图片未保存，模型显示不完整：{error}");
                app.set_status_sticky(full.clone());
                self.end_picture(app);
                if let Some(batch) = &mut self.batch_export {
                    batch.mark_failed(&full);
                    self.advance_batch_export(app, ctx);
                }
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
            Err(error) => {
                app.set_status_sticky(format!("图片保存失败：{error}"));
                if let Some(batch) = &mut self.batch_export {
                    batch.mark_failed(&error);
                }
            }
        }
        self.end_picture(app);
        if self.writing.is_none() && self.batch_export.is_some() {
            self.advance_batch_export(app, ctx);
        }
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

    /// 写盘成功返回 true；失败时错误留在状态栏，调用方不能再报成功。
    fn save_blocks(&mut self, app: &mut SolveApp) -> bool {
        let Some(source) = self.source.as_ref() else { return false };
        let step = source.assembly.sha256.clone();
        match self.blocks.save(&self.blocks_dir, &step) {
            Ok(()) => true,
            Err(error) => {
                app.set_status(error, true);
                false
            }
        }
    }

    fn apply_block(&mut self, app: &mut SolveApp, action: BlockAction) {
        if self.editing() || app.is_loading_parts() || app.home.open {
            return;
        }
        match action {
            BlockAction::Save => {
                let paths: Vec<String> = self.panel.paths().into_iter().collect();
                if paths.is_empty() {
                    return;
                }
                let index = self.blocks.add(paths);
                let (name, positions) = {
                    let block = &self.blocks.blocks[index];
                    (block.name.clone(), position_roots(block.paths.iter().map(String::as_str)).len())
                };
                if self.save_blocks(app) {
                    app.set_status(format!("已把 {positions} 处存为{name}"), false);
                }
            }
            BlockAction::Show(index) | BlockAction::Add(index) | BlockAction::Step(index) => {
                let Some(block) = self.blocks.blocks.get(index) else { return };
                let paths = block.paths.clone();
                let intent = match action {
                    BlockAction::Add(_) => PickAction::Add,
                    BlockAction::Step(_) if self.has_station_edits(app) => return self.ask_transition(viewbook::ViewBookAction::ShowStep(index)),
                    BlockAction::Step(_) => PickAction::Step(index),
                    _ => PickAction::Show,
                };
                self.resolve_paths(app, &paths, intent);
            }
            BlockAction::Move(index, delta) => {
                self.panel.clear_block_rename();
                if self.blocks.shift(index, delta) {
                    self.save_blocks(app);
                }
            }
            BlockAction::Remove(index) => {
                self.panel.clear_block_rename();
                if self.blocks.remove(index) {
                    self.save_blocks(app);
                }
            }
            BlockAction::Rename(index, name) => {
                let Some(previous) = self.blocks.blocks.get(index).map(|block| block.name.clone()) else { return };
                if self.blocks.rename(index, &name) && !self.save_blocks(app) {
                    // 盘上还是旧名字：界面也保留旧名，避免两边不一致。
                    if let Some(block) = self.blocks.blocks.get_mut(index) {
                        block.name = previous;
                    }
                }
            }
        }
    }

    /// 搭积木逐步显示：前面模块白模，当前模块上色选中，后面的模块和整机其余零件隐藏。
    fn show_block_step(&mut self, app: &mut SolveApp, index: usize, hits: &[BoxHit]) {
        let Some(block) = self.blocks.blocks.get(index) else { return };
        if !block.paths.iter().eq(hits.iter().map(|hit| &hit.path)) {
            return;
        }
        let mut visible: BTreeSet<String> = BTreeSet::new();
        for block in self.blocks.blocks.iter().take(index + 1) {
            visible.extend(block.paths.iter().cloned());
        }
        if let Some(source) = &self.source
            && visible.iter().any(|id| source.assembly.names(id).is_none())
        {
            return app.set_status(solidcraft_ui_egui::tr!("viewer.book.unsupported").to_owned(), true);
        }
        self.detach_station();
        if !self.panel.white_model() {
            self.toggle_sop_look(app);
        }
        self.block_step = true;
        if self.step_auto.is_none() {
            self.step_auto = Some(self.panel.automatic());
            if !self.panel.automatic() {
                self.panel.auto_colours(true);
            }
        }
        self.panel.apply_box_local(&self.rows, hits, true, false);
        app.viewport.cancel_part_pick();
        close_display_dialog(app);
        self.box_pending = None;
        app.session.selection.clear();
        // Clear translucent isolation, whole-assembly references and hidden lists so earlier modules
        // stay in the view as white instead of being re-isolated or muted by the next frame.
        if let Err(error) = self.focus.reset(app) {
            self.display_failed(app, error);
            return;
        }
        let primary = self.panel.paths();
        let refs = position_roots(
            visible.iter().map(String::as_str).filter(|id| !primary.iter().any(|p| crate::panel::within(id, p) || crate::panel::within(p, id))),
        )
        .into_iter()
        .map(|id| {
            let name = self.source.as_ref().and_then(|s| s.assembly.names(id)).and_then(|names| names.last()).map_or(id, String::as_str);
            (id.to_owned(), name.to_owned())
        })
        .collect();
        self.focus.use_references(refs);
        self.focus.sync_panel(&mut self.panel);
        app.preferences.isolate_others = IsolateShow::Hidden;
        if let Err(error) = context::isolate(app, &visible) {
            self.display_failed(app, error);
            return;
        }
        self.finish_display(app, visible, false);
    }

    fn update_selection(&mut self, app: &mut SolveApp, changed: bool) -> bool {
        if let Some(action) = self.panel.take_review() {
            if let Err(error) = self.review_action(app, action) {
                app.set_status(error, true);
            }
            return true;
        }
        match self.panel.request() {
            Some(ViewRequest::Claim(row)) => self.begin_claim(app, row),
            Some(ViewRequest::Locate(path)) => self.locate_part(app, path),
            Some(ViewRequest::Whole) => self.show_all(app),
            Some(ViewRequest::SwitchGroup) => {
                self.isolate(app);
                if self.focus.mode == Mode::Detail && self.display_error.is_none() {
                    self.fit_selection(app);
                }
            }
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
        if self.explode_factor > 0.0 || app.viewer_explode_factor() > 0.0 {
            self.explode_open = false;
            self.apply_explode_factor(app, 0.0);
        }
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
        // 普通选件、显示整机和 3D 指定都会把搭积木逐步显示复位。
        self.end_block_step(app);
        // A section and an exploded preview describe the assembly, not the selection: ticking
        // another row keeps them where the engineer put them. Only the floating editor closes.
        app.viewport.cancel_part_pick();
        close_display_dialog(app);
        self.box_pending = None;
        app.session.selection.clear();
        if !self.panel.counting() && !self.panel.has_selection() {
            self.focus.reset_scope();
        }
        self.focus.retain_background(&self.panel);
        let paths = self.focus.paths(&self.panel);
        if let Err(error) = context::isolate(app, &paths).and_then(|()| self.focus.refresh(app, &mut self.panel)) {
            self.display_failed(app, error);
            return;
        }
        self.finish_display(app, paths, false);
    }

    fn finish_display(&mut self, app: &mut SolveApp, paths: BTreeSet<String>, force_fit: bool) {
        self.return_to_group(app);
        self.display_error = None;
        self.remember_display(app);
        if force_fit || paths.is_empty() || !paths.is_subset(&self.shown) || self.shown.is_empty() {
            // Taking a part away leaves the view where the user put it.
            if self.focus.transparent() && !paths.is_empty() && !self.panel.counting() {
                self.fit_selection(app);
            } else {
                app.fit_view();
            }
        }
        self.shown = paths;
        self.panel.refresh_colours(app, true);
    }

    /// The menu of the part right-clicked in the view.
    fn part_menu(&mut self, app: &mut SolveApp, ctx: &egui::Context) {
        if self.editing() || self.box_pending.is_some() {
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
        self.reference_actions(&path, &mut items);
        items.push(Item::action("normal", "正视此面", "square").key("N"));
        items.push(Item::action("quick.face", "快测此面", "measure"));
        let note = if self.panel.note_exists(app) { "编辑标注" } else { "添加标注" };
        items.push(Item::action("note", note, "pin"));
        items.push(Item::action("occurrence.properties", "属性", "info"));
        items.push(
            Item::action("whole", solidcraft_ui_egui::tr!("viewer.place.clear"), "isolate_off")
                .on_if(self.panel.has_selection() || self.focus.has_hidden()),
        );
        let menu = Menu::popup(ctx, Id::unique("part-menu"), MenuAnchor::Point(at), &items, fresh);
        if let Some(rect) = menu.rect {
            app.register_viewer_overlay(rect);
        }
        self.menu = (!menu.close).then_some((at, false, target));
        let Some(row) = menu.picked else { return };
        match row.id.as_str() {
            "whole" => self.show_all(app),
            "note" => {
                if app.is_clean() {
                    app.show_clean(false);
                }
                self.panel.edit_note(app);
            }
            "normal" => self.run_command(app, "normal"),
            "quick.face" => {
                let part = picked(app);
                self.measure_face(app, part);
            }
            "reference" | "hide-part" => self.context_command(app, &row.id),
            "occurrence.properties" => app.start(&row.id),
            id if id.starts_with("appearance:") => {
                if let Ok(key) = id["appearance:".len()..].parse::<u32>() {
                    let (changed, _) = self.panel.run_part_menu(&self.rows, &path, id);
                    self.update_selection(app, changed);
                    if self.panel.selected().contains_key(&key) {
                        self.panel.edit_color(key)
                    }
                }
            }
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
        if self.viewbook.is_renaming() && (matches!(id, "open" | "viewbook" | "bom.change" | "view.load" | "find") || id.starts_with("recent:")) {
            return app.set_status(solidcraft_ui_egui::tr!("viewer.book.locked").to_owned(), true);
        }
        if (id == "open" || id.starts_with("recent:")) && self.editing() {
            app.set_status("请先完成点选或标注".to_owned(), true);
            return;
        }
        match id {
            "picture" => self.save_picture(app),
            "review.export" => {
                if let Err(error) = self.review_action(app, ReviewAction::ExportCsv) {
                    app.set_status(error, true);
                }
            }
            "viewbook" => {
                self.viewbook.end_edit();
                self.book_report = None;
                self.viewbook_open = !self.viewbook_open;
            }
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
            "view.locate" => self.locate_group(app),
            "view.return" => self.return_to_group(app),
            "open" => {
                self.flush_workspace(app);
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
            "cache.clear" => {
                if !self.clearing_cache {
                    self.clear_cache_requested = true;
                }
            }
            "quit" => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {
                if let Some(pair) = id.strip_prefix("recent:").and_then(|index| index.parse().ok()).and_then(|index: usize| self.recent.pair(index)) {
                    self.flush_workspace(app);
                    app.home.open = true;
                    self.open_pair(pair, None, ctx);
                }
            }
        }
    }
}

fn percent_control(app: &mut SolveApp, ui: &mut Ui, rect: Rect, label: &str, value: &mut u8, min: u8) -> bool {
    let t = Tokens::get();
    let mut control = ui.new_child(UiBuilder::new().id_salt(("viewer-percent", label)).max_rect(rect).layout(Layout::left_to_right(Align::Center)));
    let shown = Container::completion_notice_frame(ui.ctx()).inner_margin(egui::Margin::symmetric(t.space_8 as i8, t.space_4 as i8)).show(
        &mut control,
        |ui| {
            ui.spacing_mut().item_spacing.x = t.space_4;
            let compact = ui.available_width() < 174.0;
            if !compact {
                kit::text(ui, label, kit::Text::Inline);
            }
            let options = kit::Slider { integer: true, format: |v| format!("{v:.0}%"), ..Default::default() };
            kit::slider(ui, value, min..=100, options).backing_on_hover_text(label.to_owned()).changed()
        },
    );
    app.register_viewer_overlay(shown.response.rect);
    shown.inner
}

fn shortcut(ctx: &egui::Context, modifiers: Modifiers, key: Key) -> bool {
    ctx.input_mut(|input| {
        let pressed = input.events.iter().any(|event| {
            matches!(event, egui::Event::Key { key: k, pressed: true, repeat: false, modifiers: m, .. } if *k == key && m.matches_exact(modifiers))
        });
        pressed && input.consume_key(modifiers, key)
    })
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
    let [item] = app.session.selection.as_slice() else { return None };
    selected_part(app, item)
}

fn path_text(path: &[u64]) -> String {
    path.iter().map(u64::to_string).collect::<Vec<_>>().join("/")
}

fn selected_part(app: &SolveApp, item: &Sel) -> Option<Picked> {
    match item {
        Sel::Occurrence { path } => Some(Picked { path: path_text(path), name: app.session.occurrence_placement(path).ok()?.name }),
        Sel::Body { name } => Some(Picked { path: format!("body:{name}"), name: name.clone() }),
        _ => None,
    }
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
            start::drop_highlight(app, ui, ui.max_rect());
        }
    }

    fn file_rows(&self, app: &SolveApp) -> Vec<Item> {
        let idle = self.loading.is_none() && !self.clearing_cache;
        let ready = idle && !app.home.open && !app.is_loading_parts() && !self.editing() && !self.saving_picture();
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
        ]);
        if self.comparison.is_some() {
            rows.push(Item::action("view.end_compare", "结束对比", "close"));
        }
        rows.extend([
            Item::action("view.save", "保存视图…", "pin").key("Ctrl+S").on_if(ready),
            Item::action("view.load", "载入视图…", "folder-open").key("Ctrl+L").on_if(ready),
            Item::action("viewbook", "视图册", "layers").checked(self.viewbook_open).on_if(ready),
            Item::action("picture", "保存图片…", "image").key("Ctrl+Shift+S").on_if(ready),
            Item::action("review.export", "导出核对表…", "sheet").on_if(ready && self.panel.has_bom()),
            Item::action("clean", "只看图形", "maximize").key("F11").on_if(!app.home.open),
            Item::action("dark", if app.ui.dark { "浅色界面" } else { "深色界面" }, "contrast"),
            Item::action("cache.clear", "清空本地缓存", "trash").on_if(idle && !self.saving_picture()),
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

    fn inspector_title(&self) -> Option<&'static str> {
        self.panel
            .split
            .then(|| if self.viewbook_open { solidcraft_ui_egui::tr!("viewer.place.step") } else { solidcraft_ui_egui::tr!("viewer.place.title") })
    }

    fn inspector(&mut self, app: &mut SolveApp, ui: &mut Ui) {
        self.inspector_body(app, ui);
    }

    fn panel_title(&self) -> String {
        if let Some(draft) = &self.claim {
            return format!("第 {} 行 · 已选 {} 件", draft.row, draft.paths.len());
        }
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
        if self.claim.is_some() {
            self.claim_panel(app, ui);
            return;
        }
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
        if !self.panel.counting() && self.station_page(app, ui) {
            return;
        }
        let counting = self.panel.counting();
        let picked_part = if self.box_pending.is_some() { None } else { picked(app) };
        let changed = self.panel.show(ui, &self.rows, picked_part.as_ref(), app.viewport.picking_part(), &self.blocks);
        if let Some(action) = self.panel.take_block() {
            self.apply_block(app, action);
            ui.ctx().request_repaint();
        }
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
        if let Some(rect) = self.ribbon.menu_bounds.take() {
            app.register_viewer_overlay(rect);
        }
        self.editor_focus = ui.memory(|m| m.focused()).filter(|_| ui.ctx().text_edit_focused());
        self.remember_pick(app, ui);
        if let Some(rect) = app.viewport.rect {
            self.viewport = [rect.width(), rect.height()].map(|n| (n * ui.ctx().pixels_per_point()).round() as u32);
        }
        if ui.input(|i| !i.raw.hovered_files.is_empty()) {
            start::drop_highlight(app, ui, view);
            return;
        }
        let mut notice_top = view.top();
        if app.viewport.picking_part() && !app.is_clean() {
            let at = view.left_bottom() + egui::vec2(12.0, -48.0);
            let area = Rect::from_min_size(at, egui::vec2(156.0, 32.0));
            let mut notice = ui.new_child(UiBuilder::new().max_rect(area).layout(Layout::left_to_right(Align::Center)));
            let shown = Container::completion_notice_frame(ui.ctx()).show(&mut notice, |ui| {
                ui.spinner();
                kit::text(ui, "精确拾取中", kit::Text::Inline);
            });
            app.register_viewer_overlay(shown.response.rect);
        }
        if self.claim.is_some() {
            self.claim_bar(app, ui, view);
            self.viewport_controls_bar(app, ui, view);
            return;
        }
        if self.positions.is_some() && !app.is_clean() {
            self.position_bar(app, ui, view);
        }
        if !app.is_clean() && !app.home.open {
            if self.box_pending.is_none() {
                self.viewport_controls_bar(app, ui, view);
            }
            self.compass_roll_bar(app, ui, view);
            if !self.editing() {
                notice_top = self.viewport_options(app, ui, view);
            }
            if self.box_pending.is_some() {
                self.box_pick_bar(app, ui, view);
            }
            if !app.viewport.picking_part() && !self.editing() {
                self.viewport_readout(app, ui, view);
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
        if self.station_previews.pending() {
            let current = self.snapshot(app).ok();
            self.station_previews.poll(app, ui, view, current.as_ref());
        } else {
            self.recent.capture_preview(app, ui, view, busy || !self.shown.is_empty() || self.panel.has_selection());
        }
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
            self.picture_overlays(app, ui, view, notice_top);
            return;
        }
        let t = Tokens::get();
        let mut area = view.shrink(t.space_12);
        if !app.is_clean() {
            if !app.session.section.is_empty() {
                // The section's status stands at the top.
                area.min.y += STATUS_HEIGHT;
            }
            area.min.y = area.min.y.max(notice_top + t.space_6);
            let mut corner = ui.new_child(UiBuilder::new().max_rect(area).layout(Layout::top_down(Align::Min)));
            let badge = kit::settings_state_badge(&mut corner, &format!("待复核 {}", warnings.len()), kit::SettingsBadgeTone::Warning);
            app.register_viewer_overlay(badge.rect);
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

    fn review_assembly() -> Result<(Harness, Viewer, [u64; 2]), String> {
        let mut h = Harness::new();
        art::install(&h.ctx);
        h.app.home.open = false;
        let first = h.app.run("component.create", json!({"name":"Collar"}))?["occurrence"].as_u64().ok_or("collar")?;
        h.app.run("solid.box", json!({"length":10,"width":10,"height":10,"corner":[0,0,0]}))?;
        let second = h.app.run("occurrence.copy", json!({"occurrence":first,"translate":[50,0,0]}))?["occurrence"].as_u64().ok_or("copy")?;
        h.app.run("component.activate", json!({"component":0}))?;
        let mut v = Viewer::new(art::Pictures::load(&h.ctx)?);
        let mut missing = material(8, "B", "销", &[]);
        missing.state = BomMatchState::NotFound;
        missing.candidates.clear();
        v.bom = Some(PathBuf::from("example.xlsx"));
        v.show(&mut h.app, vec![material(3, "A", "盖板", &[&first.to_string()]), missing], json!({}));
        h.app.fit_view();
        Ok((h, v, [first, second]))
    }

    fn key_event(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key { key, modifiers, physical_key: None, pressed: true, repeat: false }
    }

    fn press(v: &mut Viewer, h: &mut Harness, key: Key) {
        let mut released = key_event(key, Modifiers::NONE);
        if let egui::Event::Key { pressed, .. } = &mut released {
            *pressed = false;
        }
        let raw = egui::RawInput { events: vec![released.clone(), key_event(key, Modifiers::NONE), released], ..Default::default() };
        h.ctx.run_ui(raw, |ui| v.follow(&mut h.app, ui.ctx())).textures_delta.clear();
    }

    #[test]
    fn confirming_and_withdrawing_change_review_warnings_without_changing_the_group() -> Result<(), String> {
        let (mut h, mut v, [a, _]) = review_assembly()?;
        assert!(v.panel.select_exact(&v.rows, "A"));
        assert_eq!(v.panel.warnings(&v.rows).len(), 1);
        v.review_action(&mut h.app, ReviewAction::ConfirmRow(3))?;
        assert_eq!(v.rows[0].state, BomMatchState::Confirmed);
        assert!(v.panel.warnings(&v.rows).is_empty());
        assert!(v.review_action(&mut h.app, ReviewAction::ConfirmRow(8)).is_err());
        v.review_action(&mut h.app, ReviewAction::WithdrawRow(3))?;
        assert_eq!(v.rows[0].state, BomMatchState::NeedsReview);
        assert_eq!(v.panel.warnings(&v.rows).len(), 1);
        assert_eq!(v.panel.paths(), BTreeSet::from([a.to_string()]));
        assert!(v.review_action(&mut h.app, ReviewAction::ClaimRow { bom_row: 8, occurrences: vec![a.to_string(), "9999".into()] }).is_err());
        assert_eq!(v.rows[1].state, BomMatchState::NotFound);
        assert!(v.rows[1].candidates.is_empty());
        Ok(())
    }

    #[test]
    fn claim_accumulates_distinct_placements_and_cancel_restores_the_previous_camera_and_isolation() -> Result<(), String> {
        let (mut h, mut v, [a, b]) = review_assembly()?;
        let b_names = h.app.session.occurrence_bodies_shared(&[b], true).map_err(|e| e.to_string())?;
        let body = b_names.first().ok_or("copy body")?;
        assert!(v.panel.select_exact(&v.rows, "A"));
        v.isolate(&mut h.app);
        let before = h.app.cam;
        assert!(!h.app.session.body_visible(body));
        v.begin_claim(&mut h.app, 8);
        assert!(h.app.session.body_visible(body));
        h.app.session.selection = vec![Sel::Occurrence { path: vec![b] }];
        v.follow(&mut h.app, &h.ctx);
        press(&mut v, &mut h, Key::Escape);
        assert!(!v.editing());
        assert_eq!(h.app.cam, before);
        assert!(!h.app.session.body_visible(body));
        assert_eq!(v.rows[1].state, BomMatchState::NotFound);
        v.show_all(&mut h.app);
        v.begin_claim(&mut h.app, 8);
        v.finish_claim(&mut h.app, true);
        assert!(v.editing(), "an empty claim cannot commit");
        for id in [a, b, a] {
            h.app.session.selection = vec![Sel::Occurrence { path: vec![id] }];
            v.follow(&mut h.app, &h.ctx);
        }
        assert_eq!(v.claim.as_ref().unwrap().paths.len(), 2);
        v.finish_claim(&mut h.app, true);
        assert!(!v.editing());
        assert_eq!(v.rows[1].state, BomMatchState::Confirmed);
        assert_eq!(v.rows[1].candidates.iter().map(|g| g.count).sum::<u32>(), 2);
        assert_eq!(v.panel.paths(), BTreeSet::from([a.to_string(), b.to_string()]));
        v.review_action(&mut h.app, ReviewAction::WithdrawRow(8))?;
        assert_eq!(v.rows[1].state, BomMatchState::NotFound);
        assert!(v.panel.paths().is_empty());
        v.panel.restore_shown();
        assert!(!v.panel.selected().contains_key(&8));
        Ok(())
    }

    #[test]
    fn rejected_display_keeps_the_claim_draft_and_the_bom_unchanged() -> Result<(), String> {
        let (mut h, mut v, [_, b]) = review_assembly()?;
        // A combination at the browser's placement limit cannot take another path.
        let group = (0..10_000).map(|i| format!("99/{i}")).collect::<Vec<_>>();
        v.panel.restore_selection(BTreeMap::from([(3, group.clone())]));
        v.begin_claim(&mut h.app, 8);
        let preview = h.app.session.visibility.clone();
        h.app.session.selection = vec![Sel::Occurrence { path: vec![b] }];
        v.follow(&mut h.app, &h.ctx);
        v.finish_claim(&mut h.app, true);
        assert_eq!(v.claim.as_ref().ok_or("lost claim")?.paths, BTreeSet::from([vec![b]]));
        assert_eq!(v.rows[1].state, BomMatchState::NotFound);
        assert!(v.rows[1].candidates.is_empty() && v.claimed_rows.is_empty());
        assert_eq!(v.panel.selected().get(&3), Some(&group));
        assert_eq!(h.app.session.visibility, preview);
        assert!(h.app.status.is_some());
        v.finish_claim(&mut h.app, false);
        assert!(!v.editing());
        Ok(())
    }

    #[test]
    fn claiming_suspends_tools_and_ignores_a_context_click() -> Result<(), String> {
        let (mut h, mut v, [a, b]) = review_assembly()?;
        v.run_command(&mut h.app, "inspect.measure");
        assert!(h.app.dialog.is_some());
        v.begin_claim(&mut h.app, 8);
        assert!(h.app.dialog.is_none());
        press(&mut v, &mut h, Key::B);
        assert!(h.app.viewer_box_mode());
        press(&mut v, &mut h, Key::B);
        h.app.session.selection = vec![Sel::Occurrence { path: vec![a] }];
        v.follow(&mut h.app, &h.ctx);
        h.app.viewer_menu = Some(egui::pos2(200., 100.));
        h.app.session.selection = vec![Sel::Occurrence { path: vec![b] }];
        v.follow(&mut h.app, &h.ctx);
        assert_eq!(v.claim.as_ref().ok_or("claim")?.paths, BTreeSet::from([vec![a]]));
        assert_eq!(h.app.session.selection, [Sel::Occurrence { path: vec![a] }]);
        v.finish_claim(&mut h.app, false);
        assert!(matches!(h.app.dialog.as_ref().map(|d| &d.kind), Some(dialogs::Kind::Measure { .. })));
        v.run_command(&mut h.app, "inspect.measure");
        v.run_command(&mut h.app, "section.y");
        let before = h.app.session.section_state();
        assert!(!before.planes.is_empty());
        v.begin_claim(&mut h.app, 8);
        assert!(h.app.session.section.is_empty() && h.app.dialog.is_none());
        press(&mut v, &mut h, Key::Escape);
        assert_eq!(h.app.session.section_state(), before);
        assert!(matches!(h.app.dialog.as_ref().map(|d| &d.kind), Some(dialogs::Kind::Section { .. })));
        Ok(())
    }

    #[test]
    fn a_placed_part_uses_the_picked_brep_face_for_normal_and_quick_measure() -> Result<(), String> {
        let (mut h, v, [_, b]) = review_assembly()?;
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(v));
        h.app.set_viewer(viewer.clone());
        h.app.cam.set_view(solidcraft_viewport::StandardView::Top);
        h.app.fit_view();
        h.frames(3);
        h.run(&json!([{"click":{"world":[55,5,10]}},{"frames":3}]))?;
        while h.app.viewport.picking_part() {
            std::thread::yield_now();
            h.frame();
        }
        let mut v = viewer.borrow_mut();
        let whole = [Sel::Occurrence { path: vec![b] }];
        assert_eq!(h.app.session.selection, whole);
        assert!(v.face_ray.is_some());
        let expected = h.app.session.occurrence_bodies_shared(&[b], true).map_err(|e| e.to_string())?;
        let target = picked(&h.app);
        let face = v.picked_face(&mut h.app, target.clone())?;
        assert!(matches!(&face, Sel::Face { body, point, .. } if expected.contains(body) && (point.z - 10.).abs() < 1e-7));
        h.app.cam.set_view(solidcraft_viewport::StandardView::Front);
        let previous = h.app.cam;
        press(&mut v, &mut h, Key::N);
        assert!(h.app.cam_anim.is_some() || h.app.cam != previous);
        assert_eq!(h.app.session.selection, whole);
        v.measure_face(&mut h.app, target);
        assert_eq!(h.app.session.selection, [face]);
        assert!(h.app.preferences.quick_measure && h.app.dialog.is_none());
        press(&mut v, &mut h, Key::H);
        assert!(v.focus.hidden().contains_key(&b.to_string()));
        assert_eq!(h.app.session.display_opacity(&expected[0]), 0.0);
        Ok(())
    }

    #[test]
    fn secondary_click_on_an_unlisted_copy_opens_the_real_part_menu_and_adds_it_once() -> Result<(), String> {
        let (mut h, v, [_, b]) = review_assembly()?;
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(v));
        h.app.set_viewer(viewer.clone());
        h.app.cam.set_view(solidcraft_viewport::StandardView::Top);
        h.app.fit_view();
        h.frames(3);
        let point = Vec3::new(55., 5., 10.);
        let click = |h: &mut Harness| -> Result<(), String> {
            let proj = solidcraft_ui_egui::viewport::projection(&h.app, h.app.viewport.rect.ok_or("viewport")?);
            let pos = proj.to_screen(point).ok_or("part off screen")?;
            let event = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
            h.frame_with(vec![egui::Event::PointerMoved(pos), event(true)]);
            h.frame_with(vec![event(false)]);
            while h.app.viewport.picking_part() {
                std::thread::yield_now();
                h.frame();
            }
            h.frames(3);
            Ok(())
        };
        viewer.borrow_mut().follow(&mut h.app, &h.ctx);
        h.app.set_viewer_box_mode(true);
        click(&mut h)?;
        let target = picked(&h.app);
        assert!(matches!(viewer.borrow().picked_face(&mut h.app, target)?, Sel::Face { .. }));
        h.app.set_viewer_box_mode(false);
        for id in ["extra.only", "extra.toggle", "reference", "hide-part", "normal", "note", "quick.face"] {
            assert!(solidcraft_ui_egui::scenario::handle_at(&format!("menu:{id}")).is_some(), "{id}");
        }
        h.run(&json!([{"click":{"handle":"menu:extra.toggle"}},{"frames":3}]))?;
        assert_eq!(viewer.borrow().panel.extra_selection(), &BTreeSet::from([b.to_string()]));
        assert!(viewer.borrow().panel.selected().is_empty());
        click(&mut h)?;
        h.run(&json!([{"click":{"handle":"menu:extra.toggle"}},{"frames":3}]))?;
        assert!(!viewer.borrow().panel.has_selection());
        assert!(!h.app.viewport.picking_part() && h.app.session.selection.is_empty());
        Ok(())
    }

    #[test]
    fn double_click_quick_measures_without_changing_the_group_or_opening_a_dialog() -> Result<(), String> {
        let (mut h, v, [a, _]) = review_assembly()?;
        let front = h.app.run("occurrence.copy", json!({"occurrence":a,"translate":[0,0,20]}))?["occurrence"].as_u64().ok_or("front")?;
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(v));
        h.app.set_viewer(viewer.clone());
        h.app.cam.set_view(solidcraft_viewport::StandardView::Top);
        h.app.fit_view();
        h.frames(3);
        let proj = solidcraft_ui_egui::viewport::projection(&h.app, h.app.viewport.rect.ok_or("viewport")?);
        let pos = proj.to_screen(Vec3::new(5., 5., 30.)).ok_or("part off screen")?;
        let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        for _ in 0..2 {
            h.frame_with(vec![egui::Event::PointerMoved(pos), button(true)]);
            h.frame_with(vec![button(false)]);
        }
        while h.app.viewport.picking_part() {
            std::thread::yield_now();
            h.frame();
        }
        viewer.borrow_mut().follow(&mut h.app, &h.ctx);
        let names = h.app.session.occurrence_bodies_shared(&[front], true).map_err(|e| e.to_string())?;
        assert!(matches!(h.app.session.selection.as_slice(), [Sel::Face { body, .. }] if names.contains(body)));
        assert!(!viewer.borrow().panel.has_selection());
        assert!(h.app.dialog.is_none());
        Ok(())
    }

    #[test]
    fn claim_rejects_context_clicks_without_cancelling_a_pending_primary_pick() -> Result<(), String> {
        let (mut h, v, [_, b]) = review_assembly()?;
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(v));
        h.app.set_viewer(viewer.clone());
        h.app.cam.set_view(solidcraft_viewport::StandardView::Top);
        viewer.borrow_mut().begin_claim(&mut h.app, 8);
        h.frames(3);
        let proj = solidcraft_ui_egui::viewport::projection(&h.app, h.app.viewport.rect.ok_or("viewport")?);
        h.ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let screen_rect = Some(h.ctx.input(|i| i.viewport_rect()));
        // Mirror the host: the viewer sees input before the shell handles the viewport.
        let mut frame = |events| {
            let mut out = h.ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| {
                viewer.borrow_mut().follow(&mut h.app, ui.ctx());
                h.app.logic(ui.ctx());
                h.app.ui(ui);
            });
            out.textures_delta.clear();
            h.app.viewport.picking_part()
        };
        let left = proj.to_screen(Vec3::new(5., 5., 10.)).ok_or("left part")?;
        let right = proj.to_screen(Vec3::new(55., 5., 10.)).ok_or("right part")?;
        let mut click = |pos, button| {
            let event = |pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
            frame(vec![egui::Event::PointerMoved(pos), event(true)]);
            frame(vec![event(false)])
        };
        assert!(!click(left, egui::PointerButton::Secondary));
        assert!(click(right, egui::PointerButton::Primary));
        click(left, egui::PointerButton::Secondary);
        click(left, egui::PointerButton::Secondary);
        for _ in 0..120 {
            if !frame(Vec::new()) {
                break;
            }
        }
        frame(Vec::new());
        assert!(!h.app.viewport.picking_part());
        assert_eq!(viewer.borrow().claim.as_ref().ok_or("claim")?.paths, BTreeSet::from([vec![b]]));
        Ok(())
    }

    #[test]
    fn hidden_primary_and_unlisted_copy_restore_separately_at_the_current_opacity() -> Result<(), String> {
        let (mut h, mut v, [a, b]) = review_assembly()?;
        let first = h.app.session.occurrence_bodies_shared(&[a], true).map_err(|e| e.to_string())?;
        let other = h.app.session.occurrence_bodies_shared(&[b], true).map_err(|e| e.to_string())?;
        let (one, two) = (&first[0], &other[0]);
        assert!(v.panel.select_exact(&v.rows, "A"));
        v.isolate(&mut h.app);
        v.run_command(&mut h.app, "others.transparent");
        v.set_opacity(&mut h.app, 45);
        assert!(h.app.session.body_visible(two), "real transparency must bypass the fixed ghost fade");
        v.follow(&mut h.app, &h.ctx);
        assert!(v.panel.has_selection());
        assert_eq!(h.app.session.display_opacity(two), 0.45);
        assert_eq!(h.app.session.display_opacity(one), 1.0);
        press(&mut v, &mut h, Key::H);
        assert_eq!(h.app.session.display_opacity(one), 0.0);
        assert!(v.panel.selected().contains_key(&3));
        h.app.session.selection = vec![Sel::Occurrence { path: vec![b] }];
        v.context_command(&mut h.app, "hide-part");
        assert_eq!(v.focus.counts().1, 2);
        assert_eq!(h.app.session.display_opacity(two), 0.0);
        v.restore_hidden(&mut h.app, Some(&a.to_string()));
        assert_eq!(h.app.session.display_opacity(one), 1.0);
        assert_eq!(h.app.session.display_opacity(two), 0.0);
        v.set_opacity(&mut h.app, 20);
        v.restore_hidden(&mut h.app, None);
        assert_eq!(h.app.session.display_opacity(two), 0.2);
        v.run_command(&mut h.app, "others.hidden");
        assert!(!h.app.session.body_visible(two));
        assert_eq!(h.app.session.display_opacity(two), 1.0);
        h.app.session.selection = vec![Sel::Occurrence { path: vec![b] }];
        v.context_command(&mut h.app, "reference");
        assert!(v.focus.mode == Mode::Detail);
        v.set_opacity(&mut h.app, 65);
        assert_eq!(h.app.session.display_opacity(two), 0.65);
        v.show_all(&mut h.app);
        assert_eq!(h.app.session.display_opacity(two), 1.0);
        Ok(())
    }

    #[test]
    fn escape_in_a_search_finishes_the_edit_without_dropping_the_reference_draft() -> Result<(), String> {
        let (mut h, mut v, _) = review_assembly()?;
        assert!(v.panel.select_exact(&v.rows, "A"));
        v.context_command(&mut h.app, "references");
        assert!(v.focus.choosing());
        let mut query = "盖板".to_owned();
        let mut output = h.ctx.run_ui(egui::RawInput::default(), |ui| {
            kit::search_field(ui, ui.make_persistent_id("fixture-search"), &mut query, "搜索").request_focus();
            assert!(ui.ctx().text_edit_focused());
            v.follow(&mut h.app, ui.ctx());
        });
        output.textures_delta.clear();
        press(&mut v, &mut h, Key::Escape);
        assert!(v.focus.choosing());
        press(&mut v, &mut h, Key::Escape);
        assert!(!v.focus.choosing());
        Ok(())
    }

    #[test]
    fn viewer_keys_preserve_input_focus_and_the_users_quick_measure_choice() -> Result<(), String> {
        let (mut h, mut v, [a, _]) = review_assembly()?;
        assert!(h.app.preferences.quick_measure);
        v.run_command(&mut h.app, "quick.measure");
        v.show(&mut h.app, Vec::new(), json!({}));
        assert!(!h.app.preferences.quick_measure);
        h.app.session.selection = vec![Sel::Occurrence { path: vec![a] }];
        let camera = h.app.cam;
        let mut search = String::new();
        let raw = egui::RawInput {
            events: [Key::H, Key::F, Key::M, Key::N, Key::B].into_iter().map(|k| key_event(k, Modifiers::NONE)).collect(),
            ..Default::default()
        };
        let mut output = h.ctx.run_ui(raw, |ui| {
            let id = ui.make_persistent_id("test-search");
            kit::search_field(ui, id, &mut search, "查找").request_focus();
            v.follow(&mut h.app, ui.ctx());
            assert!([Key::H, Key::F, Key::M, Key::N, Key::B].iter().all(|k| ui.input(|i| i.key_pressed(*k))));
            ui.memory_mut(|m| m.surrender_focus(id));
        });
        output.textures_delta.clear();
        assert_eq!(h.app.cam, camera);
        assert!(!v.focus.has_hidden() && !h.app.viewer_box_mode() && h.app.dialog.is_none());
        let shift_save = Modifiers::COMMAND | Modifiers::SHIFT;
        let raw = egui::RawInput { events: vec![key_event(Key::S, shift_save)], ..Default::default() };
        let mut output = h.ctx.run_ui(raw, |ui| {
            assert!(!shortcut(ui.ctx(), Modifiers::COMMAND, Key::S));
            assert!(shortcut(ui.ctx(), shift_save, Key::S));
        });
        output.textures_delta.clear();
        press(&mut v, &mut h, Key::F);
        assert!(h.app.cam.distance < camera.distance);
        press(&mut v, &mut h, Key::B);
        assert!(h.app.viewer_box_mode());
        press(&mut v, &mut h, Key::Escape);
        assert!(!h.app.viewer_box_mode());
        press(&mut v, &mut h, Key::M);
        assert!(matches!(h.app.dialog.as_ref().map(|d| &d.kind), Some(dialogs::Kind::Measure { .. })));
        press(&mut v, &mut h, Key::M);
        assert!(h.app.dialog.is_none());
        v.run_command(&mut h.app, "section.z");
        press(&mut v, &mut h, Key::Escape);
        assert!(h.app.session.section.is_empty() && h.app.dialog.is_none());
        Ok(())
    }

    #[test]
    fn a_loose_body_has_a_menu_and_can_be_hidden_without_inventing_an_occurrence() -> Result<(), String> {
        let mut h = Harness::new();
        art::install(&h.ctx);
        h.app.home.open = false;
        h.app.run("solid.box", json!({"length":10,"width":10,"height":10,"body_name":"Housing"}))?;
        let mut viewer = Viewer::new(art::Pictures::load(&h.ctx)?);
        viewer.show(&mut h.app, Vec::new(), json!({}));
        h.app.session.selection = vec![Sel::Body { name: "Housing".into() }];
        let part = picked(&h.app).ok_or("loose body")?;
        assert!(viewer.panel.run_part_menu(&[], &part.path, "extra.only").0);
        viewer.update_selection(&mut h.app, true);
        assert!(h.app.session.visibility.before_isolate.is_some());
        assert!(viewer.display_error.is_none());
        viewer.panel.try_refresh_colours(&mut h.app, true)?;
        viewer.run_command(&mut h.app, "hide-part");
        assert_eq!(h.app.session.display_opacity("Housing"), 0.0);
        viewer.run_command(&mut h.app, "restore-hidden");
        assert_eq!(h.app.session.display_opacity("Housing"), 1.0);
        Ok(())
    }

    #[test]
    fn the_drop_target_shows_the_action_for_the_current_file_and_page() {
        let mut h = Harness::new();
        art::install(&h.ctx);
        for (home, file, expected) in [
            (true, "fixture.stp", "松开以打开图纸"),
            (false, "parts.XLSX", "松开以关联物料清单"),
            (false, "left.view.json", "松开以载入视图"),
            (true, "left.view.json", "请先打开对应的 STEP 图纸"),
            (false, "parts.csv", "当前物料清单仅支持 .xlsx/.xls"),
        ] {
            h.app.home.open = home;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(360., 240.))),
                hovered_files: vec![egui::HoveredFile { path: Some(file.into()), ..Default::default() }],
                ..Default::default()
            };
            let mut out = h.ctx.run_ui(input, |ui| start::drop_highlight(&mut h.app, ui, ui.max_rect()));
            out.textures_delta.clear();
            let labels: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text()),
                    _ => None,
                })
                .collect();
            assert_eq!(labels, [expected]);
        }
    }

    #[test]
    fn explode_controls_stay_available_at_zero_and_clear_when_changing_assemblies() -> Result<(), String> {
        let (mut h, mut v, _) = review_assembly()?;
        v.run_command(&mut h.app, "explode");
        assert!(v.explode_open && v.explode_factor > 0.);
        v.apply_explode_factor(&mut h.app, 1.2);
        assert_eq!(v.explode_factor, 1.);
        v.apply_explode_factor(&mut h.app, 0.);
        assert!(v.explode_open && v.explode_factor == 0.);
        v.apply_explode_factor(&mut h.app, 0.24);
        v.run_row(&mut h.app, &h.ctx, "viewbook");
        assert!(v.viewbook_open);
        v.show(&mut h.app, Vec::new(), json!({}));
        assert!(!v.viewbook_open && !v.explode_open);
        assert_eq!(v.explode_factor, 0.);
        Ok(())
    }

    #[test]
    fn dropped_views_and_csv_do_not_replace_a_valid_pair_or_start_an_import() -> Result<(), String> {
        let (mut h, mut v, _) = review_assembly()?;
        let original = (PathBuf::from("assembly.STP"), PathBuf::from("parts.XlSx"));
        h.app.home.open = true;
        v.choose([original.1.clone(), original.0.clone()]);
        let view = PathBuf::from("detail.VIEW.JSON");
        assert_eq!(start::Input::of(&view), Ok(start::Input::View));
        assert_eq!(start::Input::of(std::path::Path::new("fixture.VIEWBOOK.JSON")), Ok(start::Input::Book));
        assert_eq!(start::Input::of(std::path::Path::new("model.step")), Ok(start::Input::Step));
        assert_eq!(start::Input::of(std::path::Path::new("parts.xls")), Ok(start::Input::Bom));
        assert!(start::Input::of(std::path::Path::new("other.json")).is_err());
        v.drop_files(&mut h.app, &h.ctx, [view.clone()]);
        assert!(v.error.contains("STEP") && v.loading.is_none());
        v.drop_files(&mut h.app, &h.ctx, [PathBuf::from("bom.CSV")]);
        assert_eq!(v.error, "当前物料清单仅支持 .xlsx/.xls");
        assert_eq!((v.step.clone(), v.bom.clone()), (Some(original.0), Some(original.1)));
        h.app.home.open = false;
        v.drop_files(&mut h.app, &h.ctx, [view]);
        assert!(!h.app.home.open && h.app.status.is_some() && v.loading.is_none());
        Ok(())
    }

    #[test]
    fn a_saved_view_drop_restores_the_imported_steps_camera_and_rejects_a_different_source() -> Result<(), String> {
        use solidcraft_ui_egui::viewer::Viewer as _;
        let (mut h, mut v, _) = review_assembly()?;
        let step = h.dir.join("copies.step");
        h.app.session.execute("file.export", &json!({"path": step})).map_err(|e| e.to_string())?;
        let import::Loaded::Assembly { session, materials, .. } = import::load(&step, None, None)? else { return Err("expected STEP".into()) };
        h.app.session = *session;
        v.adopt(&mut h.app, materials, None);
        v.viewport = [800, 600];
        h.app.cam.set_view(solidcraft_viewport::StandardView::Top);
        h.app.fit_view();
        let mut saved = v.snapshot(&h.app)?;
        let view = h.dir.join("assembly.view.json");
        snapshot::write(&view, &saved)?;
        h.app.cam.set_view(solidcraft_viewport::StandardView::Front);
        let front = h.app.cam;
        v.drop_files(&mut h.app, &h.ctx, [view.clone()]);
        assert!(!h.app.home.open && v.loading.is_none());
        assert!(h.app.status.as_ref().is_some_and(|(label, _, error)| label == "已载入视图" && !*error));
        assert_ne!(h.app.cam, front);
        assert_eq!(v.snapshot(&h.app)?.camera.up, saved.camera.up);
        v.compare_view(&mut h.app);
        let rows = v.file_rows(&h.app);
        for id in ["picture", "review.export", "view.end_compare"] {
            assert!(rows.iter().any(|r| r.id == id), "{id}");
        }
        v.run_row(&mut h.app, &h.ctx, "view.end_compare");
        assert!(!v.comparing());
        saved.step_sha256 = "0".repeat(64);
        snapshot::write(&view, &saved)?;
        h.app.cam = front;
        v.drop_files(&mut h.app, &h.ctx, [view]);
        assert_eq!(h.app.cam, front);
        assert!(h.app.status.as_ref().is_some_and(|(label, _, error)| *error && label.contains("不一致")));
        Ok(())
    }

    #[test]
    fn restoring_a_transparent_view_reveals_its_background_before_framing() -> Result<(), String> {
        let mut h = Harness::new();
        art::install(&h.ctx);
        h.app.home.open = false;
        let step = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/step-conformance/cylinder_twice.step");
        let import::Loaded::Assembly { session, materials, .. } = import::load(&step, None, None)? else { return Err("expected STEP".into()) };
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(Viewer::new(art::Pictures::load(&h.ctx)?)));
        h.app.set_viewer(viewer.clone());
        assert!(h.app.take_viewer_session(*session));
        h.app.open_in_steps();
        viewer.borrow_mut().adopt(&mut h.app, materials, None);
        for _ in 0..120 {
            h.frame();
            if !h.app.is_loading_parts() {
                break;
            }
        }
        assert!(!h.app.is_loading_parts());
        let v = &mut *viewer.borrow_mut();
        v.viewport = [1440, 800];
        let first = &v.rows[0];
        let placed: Vec<_> = first.candidates[0].occurrences.iter().filter(|id| id.contains('/')).collect();
        let [selected, other] = placed.as_slice() else { return Err("expected two placed cylinders".into()) };
        let second = h.app.session.occurrence_bodies_shared(&import::path_ids(other)?, true).map_err(|e| e.to_string())?;
        assert!(v.panel.only(first, selected));
        v.update_selection(&mut h.app, true);
        assert!(!h.app.session.body_visible(&second[0]));
        v.run_command(&mut h.app, "perspective");
        v.run_command(&mut h.app, "others.transparent");
        v.set_opacity(&mut h.app, 60);
        assert!(v.focus.transparent() && h.app.session.body_visible(&second[0]));
        let saved = v.snapshot(&h.app)?;
        v.run_command(&mut h.app, "others.hidden");
        assert!(!h.app.session.body_visible(&second[0]));
        v.viewport = [720, 800];
        v.restore_view(&mut h.app, &saved)?;
        assert!(h.app.session.body_visible(&second[0]));
        assert_eq!(h.app.session.display_opacity(&second[0]), 0.6);
        assert!(v.focus.transparent());
        Ok(())
    }

    #[test]
    fn viewport_tools_stay_inside_a_narrow_strip_beside_the_bom() -> Result<(), String> {
        use solidcraft_ui_egui::scenario::{clear_handles, rect_of};
        let (mut h, mut v, _) = review_assembly()?;
        for width in [120., 146., 201., 322.] {
            clear_handles();
            let view = Rect::from_min_size(egui::pos2(374., 158.), egui::vec2(width, 530.));
            let mut output = h.ctx.run_ui(Default::default(), |ui| v.viewport_controls_bar(&mut h.app, ui, view));
            output.textures_delta.clear();
            let labels: &[&str] = if width < 220. { &["视口工具"] } else { &["摆正", "框选", "拆解"] };
            for label in labels {
                let rect = rect_of(&format!("dialog:button::{label}")).ok_or_else(|| format!("missing {label} at {width}"))?;
                assert!(view.contains_rect(rect), "{label} {rect:?} {view:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn the_viewport_hidden_menu_restores_only_the_clicked_copy_then_all() -> Result<(), String> {
        use solidcraft_ui_egui::scenario::rect_of;
        let (mut h, v, [a, b]) = review_assembly()?;
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(v));
        h.app.set_viewer(viewer.clone());
        h.frames(3);
        h.app.session.selection = vec![Sel::Occurrence { path: vec![a] }, Sel::Occurrence { path: vec![b] }];
        press(&mut viewer.borrow_mut(), &mut h, Key::H);
        h.frames(3);
        let badge = "dialog:button::已隐藏 2 件";
        let chip = rect_of(badge).ok_or("hidden menu")?;
        assert!(h.app.viewport.rect.is_some_and(|r| r.contains_rect(chip)));
        h.run(&json!([{"click":{"handle":badge}},{"frames":2},{"click":{"handle":format!("menu:restore:{b}")}},{"frames":2}]))?;
        assert_eq!(viewer.borrow().focus.hidden().keys().cloned().collect::<Vec<_>>(), [a.to_string()]);
        h.run(&json!([{"click":{"handle":"dialog:button::已隐藏 1 件"}},{"frames":2},{"click":{"handle":"menu:restore-hidden"}}]))?;
        assert!(!viewer.borrow().focus.has_hidden());
        assert!(h.app.session.selection.is_empty() && !h.app.viewport.picking_part());
        Ok(())
    }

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
            v.begin_picture(&mut h.app, PathBuf::new(), true)?;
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
        v.begin_picture(&mut h.app, PathBuf::new(), true)?;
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
        v.begin_picture(&mut h.app, PathBuf::new(), true)?;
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
        let rows = vec![material(1, "AA", "A", &[&first.to_string()]), material(2, "BB", "B", &[&second.to_string()])];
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
            tick(
                h,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() },
                ],
            );
            tick(h, vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() }]);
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
        tick(
            &mut h,
            vec![
                egui::Event::PointerMoved(start),
                egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() },
            ],
        );
        tick(&mut h, vec![egui::Event::PointerMoved(end)]);
        assert!(h.app.viewport.boxsel.is_some(), "mid-drag must paint boxsel marquee");
        tick(
            &mut h,
            vec![
                egui::Event::PointerMoved(end),
                egui::Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() },
            ],
        );
        tick(&mut h, Vec::new());
        tick(&mut h, Vec::new());
        let pending = viewer.borrow().box_pending.as_ref().map(|p| p.hits.iter().map(|hit| hit.path.clone()).collect::<Vec<_>>());
        assert_eq!(pending, Some(vec![first.to_string()]));

        // 3. Clicking "仅看这 1 处" on the floating box-pick bar isolates only `first`.
        let only_btn = solidcraft_ui_egui::scenario::handle_at("dialog:button::仅看这 1 处").ok_or("missing 仅看这 1 处")?;
        click(&mut h, only_btn);
        assert_eq!(viewer.borrow().panel.paths(), BTreeSet::from([first.to_string()]));
        assert!(viewer.borrow().box_pending.is_none());

        // Reuse the same marquee while claiming. It must feed the draft, not the group toolbar.
        {
            let mut v = viewer.borrow_mut();
            v.show_all(&mut h.app);
            v.bom = Some(PathBuf::from("parts.xlsx"));
            let mut row = material(7, "C", "销", &[]);
            row.state = BomMatchState::NotFound;
            row.candidates.clear();
            v.show(&mut h.app, vec![row], json!({}));
            v.begin_claim(&mut h.app, 7);
        }
        h.frames(3);
        let select = solidcraft_ui_egui::scenario::handle_at("dialog:button::框选").ok_or("claim box tool")?;
        click(&mut h, select);
        assert!(h.app.viewer_box_mode());
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        tick(&mut h, vec![egui::Event::PointerMoved(start), button(start, true)]);
        tick(&mut h, vec![egui::Event::PointerMoved(end)]);
        tick(&mut h, vec![button(end, false)]);
        tick(&mut h, Vec::new());
        assert_eq!(viewer.borrow().claim.as_ref().ok_or("claim lost")?.paths, BTreeSet::from([vec![first]]));
        assert!(viewer.borrow().box_pending.is_none());
        let done = solidcraft_ui_egui::scenario::handle_at("dialog:button::完成认领").ok_or("finish claim")?;
        click(&mut h, done);
        assert!(viewer.borrow().claim.is_none());
        assert_eq!(viewer.borrow().rows[0].state, BomMatchState::Confirmed);
        assert_eq!(viewer.borrow().panel.paths(), BTreeSet::from([first.to_string()]));
        Ok(())
    }

    #[test]
    fn v040_review_persistence_viewbook_and_full_snapshot_roundtrip() -> Result<(), String> {
        let mut h = Harness::new();
        art::install(&h.ctx);
        h.app.home.open = false;
        let step = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/step-conformance/cylinder_twice.step");
        let import::Loaded::Assembly { session, materials, .. } = import::load(&step, None, None)? else {
            return Err("expected STEP".into());
        };
        let assembly = Arc::clone(&materials.source.assembly);
        let placed: Vec<_> = materials.rows[0].candidates[0].occurrences.iter().filter(|id| id.contains('/')).cloned().collect();
        let [first, second] = placed.as_slice() else { return Err("expected two placed cylinders".into()) };
        let mut bom_rows = vec![material(1, "P-01", "圆柱", &[first]), material(2, "P-02", "补认件", &[])];
        bom_rows[0].state = BomMatchState::NeedsReview;
        bom_rows[1].state = BomMatchState::NotFound;
        bom_rows[1].candidates.clear();
        let review_dir = h.dir.join("reviews");
        let book_dir = h.dir.join("viewbooks");
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(Viewer::new(art::Pictures::load(&h.ctx)?)));
        {
            let mut v = viewer.borrow_mut();
            v.reviews_dir = Some(review_dir.clone());
            v.viewbooks_dir = book_dir.clone();
        }
        h.app.set_viewer(viewer.clone());
        assert!(h.app.take_viewer_session(*session));
        h.app.open_in_steps();
        {
            let mut v = viewer.borrow_mut();
            v.bom = Some(h.dir.join("bom.xlsx"));
            v.adopt(
                &mut h.app,
                import::Materials {
                    source: import::Source { assembly: Arc::clone(&assembly), bom_sha256: Some("bb".repeat(32)), bom: None, bom_target: None },
                    rows: bom_rows,
                },
                None,
            );
        }
        for _ in 0..120 {
            h.frame();
            if !h.app.is_loading_parts() {
                break;
            }
        }
        assert!(!h.app.is_loading_parts());
        {
            let mut v = viewer.borrow_mut();
            v.viewport = [1280, 720];
            v.review_action(&mut h.app, ReviewAction::ConfirmRow(1))?;
            v.review_action(&mut h.app, ReviewAction::ClaimRow { bom_row: 2, occurrences: vec![second.clone()] })?;
            assert_eq!(v.rows[0].state, BomMatchState::Confirmed);
            assert_eq!(v.rows[1].state, BomMatchState::Confirmed);
            let csv_path = h.dir.join("out-review.csv");
            let summary = v.export_review_csv_to(&csv_path)?;
            assert_eq!(summary.confirmed, 2);
            assert_eq!(summary.claimed_count, 1);
            let csv_bytes = std::fs::read(&csv_path).map_err(|e| e.to_string())?;
            assert!(csv_bytes.starts_with(b"\xef\xbb\xbf"));
            let csv_text = String::from_utf8(csv_bytes).map_err(|e| e.to_string())?;
            assert!(csv_text.contains("P-01") && csv_text.contains("人工确认") && csv_text.contains("人工指定"));

            // Test explode + extra_selection + locator offset snapshot & viewbook capture
            v.panel.set_extra_selection(BTreeSet::from([second.clone()]));
            v.apply_explode_factor(&mut h.app, 0.4);
            assert!(v.explode_factor > 0.35);
            v.locator.restore_offset(Some([24.0, -16.0]));
            let snap = v.snapshot(&h.app)?;
            let display = snap.display.as_ref().ok_or("missing display")?;
            assert_eq!(display.extra_selection.len(), 1);
            assert!(display.explode_factor.is_some_and(|f| (f - 0.4).abs() < 1e-3));
            assert_eq!(display.inset_offset, Some([24.0, -16.0]));
            v.handle_viewbook_action(&mut h.app, &h.ctx, viewbook::ViewBookAction::CaptureCurrent);
            assert_eq!(v.viewbook.entries().len(), 1);
            v.handle_viewbook_action(&mut h.app, &h.ctx, viewbook::ViewBookAction::Edit { index: 0, name: "工位01".into(), note: "复核朝向".into() });
            assert_eq!(v.viewbook.entries()[0].name, "工位01");
            v.reset_annotation_positions(&mut h.app);
            assert!(!v.has_locator_offset());
            v.apply_explode_factor(&mut h.app, 0.0);
            assert_eq!(v.explode_factor, 0.0);
            v.restore_view(&mut h.app, &snap)?;
            assert_eq!(v.panel.extra_selection(), &BTreeSet::from([second.clone()]));
            assert!(v.explode_factor > 0.35);
            assert_eq!(v.locator.saved_offset(), Some([24.0, -16.0]));

            // Withdraw restores original state on disk and in live rows
            v.review_action(&mut h.app, ReviewAction::WithdrawRow(2))?;
            assert_eq!(v.rows[1].state, BomMatchState::NotFound);
            assert!(v.rows[1].candidates.is_empty());
        }

        // Reload into a fresh Viewer instance: persisted review & viewbook must survive
        let mut fresh_rows = vec![material(1, "P-01", "圆柱", &[first]), material(2, "P-02", "补认件", &[])];
        fresh_rows[0].state = BomMatchState::NeedsReview;
        fresh_rows[1].state = BomMatchState::NotFound;
        fresh_rows[1].candidates.clear();
        let mut reloaded = Viewer::new(art::Pictures::load(&h.ctx)?);
        reloaded.reviews_dir = Some(review_dir);
        reloaded.viewbooks_dir = book_dir;
        reloaded.bom = Some(h.dir.join("bom.xlsx"));
        reloaded.adopt(
            &mut h.app,
            import::Materials {
                source: import::Source { assembly, bom_sha256: Some("bb".repeat(32)), bom: None, bom_target: None },
                rows: fresh_rows,
            },
            None,
        );
        assert_eq!(reloaded.rows[0].state, BomMatchState::Confirmed);
        assert_eq!(reloaded.rows[1].state, BomMatchState::NotFound);
        assert_eq!(reloaded.viewbook.entries().len(), 1);
        assert_eq!(reloaded.viewbook.entries()[0].name, "工位01");
        assert_eq!(reloaded.viewbook.entries()[0].note, "复核朝向");
        Ok(())
    }

    #[test]
    fn v040_multi_section_corrupt_store_and_save_rollback_guarantees() -> Result<(), String> {
        let mut h = Harness::new();
        art::install(&h.ctx);
        h.app.home.open = false;
        let step = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/step-conformance/cylinder_twice.step");
        let import::Loaded::Assembly { session, materials, .. } = import::load(&step, None, None)? else {
            return Err("expected STEP".into());
        };
        let assembly = Arc::clone(&materials.source.assembly);
        let placed: Vec<_> = materials.rows[0].candidates[0].occurrences.iter().filter(|id| id.contains('/')).cloned().collect();
        let [first, second] = placed.as_slice() else { return Err("expected two placed cylinders".into()) };
        let bom_sha = "cc".repeat(32);
        let review_dir = h.dir.join("reviews");
        let book_dir = h.dir.join("viewbooks");
        let viewer = std::rc::Rc::new(std::cell::RefCell::new(Viewer::new(art::Pictures::load(&h.ctx)?)));
        h.app.set_viewer(viewer.clone());
        assert!(h.app.take_viewer_session(*session));
        h.app.open_in_steps();
        {
            let mut v = viewer.borrow_mut();
            v.reviews_dir = Some(review_dir.clone());
            v.viewbooks_dir = book_dir.clone();
            v.bom = Some(h.dir.join("bom.xlsx"));
            let mut r1 = material(1, "P-01", "圆柱", &[first]);
            r1.state = BomMatchState::NeedsReview;
            let mut r2 = material(2, "P-02", "补认件", &[]);
            r2.state = BomMatchState::NotFound;
            r2.candidates.clear();
            v.adopt(
                &mut h.app,
                import::Materials {
                    source: import::Source { assembly: Arc::clone(&assembly), bom_sha256: Some(bom_sha.clone()), bom: None, bom_target: None },
                    rows: vec![r1, r2],
                },
                None,
            );
        }
        for _ in 0..120 {
            h.frame();
            if !h.app.is_loading_parts() {
                break;
            }
        }
        assert!(!h.app.is_loading_parts());
        {
            let mut v = viewer.borrow_mut();
            v.viewport = [1280, 720];
            // 1. Multi-section roundtrip must keep both planes
            h.app.run("inspect.section", json!({"plane":{"origin":[0.0,0.0,0.0],"normal":[1.0,0.0,0.0]}}))?;
            h.app.run("inspect.section", json!({"plane":{"origin":[0.0,0.0,0.0],"normal":[0.0,1.0,0.0]},"add":true}))?;
            assert_eq!(h.app.session.section.len(), 2);
            let snap = v.snapshot(&h.app)?;
            assert_eq!(snap.display.as_ref().ok_or("display")?.sections.len(), 2);
            h.app.run("inspect.section", json!({"clear":true}))?;
            assert!(h.app.session.section.is_empty());
            v.restore_view(&mut h.app, &snap)?;
            assert_eq!(h.app.session.section.len(), 2);

            // 2. Viewbook Move must not mark an unselected entry active
            v.handle_viewbook_action(&mut h.app, &h.ctx, viewbook::ViewBookAction::CaptureCurrent);
            v.handle_viewbook_action(&mut h.app, &h.ctx, viewbook::ViewBookAction::CaptureCurrent);
            assert_eq!(v.viewbook_active, Some(1));
            v.handle_viewbook_action(&mut h.app, &h.ctx, viewbook::ViewBookAction::Move { from: 0, to: 1 });
            assert_eq!(v.viewbook_active, Some(0));

            // 3. Save failure rolls back visibility/focus/panel cleanly
            let bad_dir = h.dir.join("not-a-dir");
            std::fs::write(&bad_dir, b"blocker").map_err(|e| e.to_string())?;
            v.reviews_dir = Some(bad_dir);
            let vis_before = h.app.session.visibility.clone();
            assert!(v.review_action(&mut h.app, ReviewAction::ClaimRow { bom_row: 2, occurrences: vec![second.clone()] }).is_err());
            assert_eq!(h.app.session.visibility, vis_before);
            assert_eq!(v.rows[1].state, BomMatchState::NotFound);
            assert!(v.panel.selected().is_empty());

            // 4. Batch export failure/cancel settles cleanly without looping
            let bad_export_dir = h.dir.join("bad-export");
            std::fs::write(&bad_export_dir, b"file").map_err(|e| e.to_string())?;
            let entries = vec![
                viewbook::ViewEntry { id: "e1".into(), name: "ok1".into(), note: String::new(), snapshot: snap.clone(), updated_at_ms: 0 },
                viewbook::ViewEntry { id: "e2".into(), name: "ok2".into(), note: String::new(), snapshot: snap.clone(), updated_at_ms: 0 },
            ];
            // Valid snapshot + invalid parent path exercises begin_picture returning Err without looping
            v.batch_export = Some(viewbook::BatchExport::start(bad_export_dir.clone(), &entries));
            v.advance_batch_export(&mut h.app, &h.ctx);
            assert!(v.batch_export.is_none());
            assert!(!v.saving_picture());

            // Multi-entry batch: CancelExport stops cleanly, and non-final write completion returns false
            let ok_export_dir = h.dir.join("ok-export");
            std::fs::create_dir_all(&ok_export_dir).map_err(|e| e.to_string())?;
            v.batch_export = Some(viewbook::BatchExport::start(ok_export_dir.clone(), &entries));
            v.advance_batch_export(&mut h.app, &h.ctx);
            assert!(v.picture.is_some());
            v.end_picture(&mut h.app);
            let done_worker = Worker::spawn("test-batch-ok", h.ctx.clone(), {
                let out = ok_export_dir.join("01_ok1.png");
                move || Ok(out)
            })
            .map_err(|e| e.to_string())?;
            v.writing = Some(done_worker);
            let mut finished_first = false;
            for _ in 0..50 {
                if v.writing.is_none() {
                    break;
                }
                finished_first = v.poll_picture_write(&mut h.app, &h.ctx);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(!finished_first, "non-final batch image must not signal close-ready");
            assert!(v.batch_export.is_some() && v.picture.is_some());
            v.handle_viewbook_action(&mut h.app, &h.ctx, viewbook::ViewBookAction::CancelExport);
            assert!(v.batch_export.is_none() && v.picture.is_none());

            // ViewBook save error surfaces error status instead of overwriting with success
            v.viewbooks_dir = bad_export_dir;
            v.handle_viewbook_action(&mut h.app, &h.ctx, viewbook::ViewBookAction::CaptureCurrent);
            assert!(h.app.status.as_ref().is_some_and(|(_, _, is_err)| *is_err));
        }

        // 5. Corrupt review file must be preserved untouched and reject writes
        std::fs::create_dir_all(&review_dir).map_err(|e| e.to_string())?;
        let store = review::ReviewStore::empty(&assembly.sha256, Some(&bom_sha));
        let saved_path = store.save_to_dir(&review_dir)?;
        let corrupt = b"{corrupt json";
        std::fs::write(&saved_path, corrupt).map_err(|e| e.to_string())?;
        let mut fresh = Viewer::new(art::Pictures::load(&h.ctx)?);
        fresh.reviews_dir = Some(review_dir);
        fresh.viewbooks_dir = book_dir;
        fresh.bom = Some(h.dir.join("bom.xlsx"));
        let mut r1 = material(1, "P-01", "圆柱", &[first]);
        r1.state = BomMatchState::NeedsReview;
        fresh.adopt(
            &mut h.app,
            import::Materials { source: import::Source { assembly, bom_sha256: Some(bom_sha), bom: None, bom_target: None }, rows: vec![r1] },
            None,
        );
        assert!(fresh.review_error.is_some());
        assert!(fresh.review_action(&mut h.app, ReviewAction::ConfirmRow(1)).is_err());
        assert_eq!(std::fs::read(&saved_path).map_err(|e| e.to_string())?, corrupt);
        Ok(())
    }

    struct Lab {
        h: Harness,
        viewer: std::rc::Rc<std::cell::RefCell<Viewer>>,
        assembly: Arc<import::Assembly>,
        first: String,
        second: String,
    }

    impl Lab {
        fn open() -> Result<Self, String> {
            let mut h = Harness::new();
            art::install(&h.ctx);
            h.app.home.open = false;
            let step = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/step-conformance/cylinder_twice.step");
            let import::Loaded::Assembly { session, materials, .. } = import::load(&step, None, None)? else {
                return Err("expected STEP".into());
            };
            let assembly = Arc::clone(&materials.source.assembly);
            let placed: Vec<_> = materials.rows[0].candidates[0].occurrences.iter().filter(|id| id.contains('/')).cloned().collect();
            let [first, second] = placed.as_slice() else { return Err("expected two placed cylinders".into()) };
            let viewer = std::rc::Rc::new(std::cell::RefCell::new(Viewer::new(art::Pictures::load(&h.ctx)?)));
            {
                let mut v = viewer.borrow_mut();
                v.reviews_dir = Some(h.dir.join("reviews"));
                v.viewbooks_dir = h.dir.join("viewbooks");
                v.workspace_dir = h.dir.join("workspace");
                v.blocks_dir = h.dir.join("modules");
            }
            h.app.set_viewer(viewer.clone());
            assert!(h.app.take_viewer_session(*session));
            h.app.open_in_steps();
            Ok(Self { h, viewer, assembly, first: first.clone(), second: second.clone() })
        }

        fn adopt(&mut self, rows: Vec<ViewerMaterial>, bom_sha: Option<&str>) {
            {
                let mut v = self.viewer.borrow_mut();
                v.bom = bom_sha.map(|_| self.h.dir.join("bom.xlsx"));
                v.adopt(
                    &mut self.h.app,
                    import::Materials {
                        source: import::Source {
                            assembly: Arc::clone(&self.assembly),
                            bom_sha256: bom_sha.map(str::to_owned),
                            bom: None,
                            bom_target: None,
                        },
                        rows,
                    },
                    None,
                );
            }
            for _ in 0..120 {
                self.h.frame();
                if !self.h.app.is_loading_parts() {
                    break;
                }
            }
            assert!(!self.h.app.is_loading_parts());
        }
    }

    fn select_part(v: &mut Viewer, index: usize) -> bool {
        v.panel.select_all_row(&v.rows[index])
    }

    fn toggle_part(v: &mut Viewer, index: usize) -> bool {
        v.panel.toggle_row(&v.rows[index])
    }

    fn fresh_viewer(lab: &Lab) -> Result<Viewer, String> {
        let mut v = Viewer::new(art::Pictures::load(&lab.h.ctx)?);
        v.reviews_dir = Some(lab.h.dir.join("reviews"));
        v.viewbooks_dir = lab.h.dir.join("viewbooks");
        v.workspace_dir = lab.h.dir.join("workspace");
        v.blocks_dir = lab.h.dir.join("modules");
        Ok(v)
    }

    #[test]
    fn restoring_a_view_after_rows_move_in_a_re_saved_list_keeps_selection_and_styles() -> Result<(), String> {
        let mut lab = Lab::open()?;
        let first = lab.first.clone();
        let second = lab.second.clone();
        lab.adopt(vec![material(1, "D-01", "圆柱", &[&first]), material(2, "D-02", "圆柱", &[&second])], Some(&"dd".repeat(32)));
        let snap = {
            let mut v = lab.viewer.borrow_mut();
            v.viewport = [1280, 720];
            assert!(select_part(&mut v, 0));
            v.panel.auto_colours(true);
            v.panel.refresh_colours(&mut lab.h.app, true);
            v.snapshot(&lab.h.app)?
        };
        // The list was re-saved with a row inserted above the part: both rows move down by ten.
        let shifted = || {
            let mut inserted = material(1, "D-99", "垫片", &[]);
            inserted.part_no = "P-NEW".into();
            inserted.state = BomMatchState::NotFound;
            inserted.candidates.clear();
            let mut moved = material(11, "D-01", "圆柱", &[&first]);
            moved.part_no = "P-1".into();
            let mut other = material(12, "D-02", "圆柱", &[&second]);
            other.part_no = "P-2".into();
            vec![inserted, moved, other]
        };
        let mut v = lab.viewer.borrow_mut();
        v.rows = shifted();
        v.baseline_rows = shifted();
        v.restore_view(&mut lab.h.app, &snap)?;
        assert_eq!(v.panel.selected().keys().copied().collect::<Vec<_>>(), vec![11]);
        assert_eq!(v.panel.selected()[&11], vec![first]);
        assert!(v.panel.selected().get(&1).is_none());
        assert!(v.panel.save_styles(&v.rows).iter().any(|style| style.row == 11 && style.color.is_some()), "the colour follows the moved row");
        Ok(())
    }

    #[test]
    fn a_command_line_query_wins_over_the_old_workspace_and_a_failed_restore_keeps_the_archive() -> Result<(), String> {
        let mut lab = Lab::open()?;
        let first = lab.first.clone();
        let second = lab.second.clone();
        let bom_sha = "ee".repeat(32);
        let rows = || vec![material(1, "D-01", "圆柱", &[&first]), material(2, "D-02", "圆柱", &[&second])];
        lab.adopt(rows(), Some(&bom_sha));
        let step = lab.assembly.sha256.clone();
        let file = {
            let mut v = lab.viewer.borrow_mut();
            v.viewport = [1280, 720];
            assert!(select_part(&mut v, 1));
            let view = v.snapshot(&lab.h.app)?;
            let path = v.workspace_file(&step);
            std::fs::create_dir_all(path.parent().ok_or("workspace parent")?).map_err(|e| e.to_string())?;
            snapshot::write(&path, &view)?;
            path
        };
        // A query on the command line starts in its own selection, not the old working state.
        let mut queried = fresh_viewer(&lab)?;
        queried.bom = Some(lab.h.dir.join("bom.xlsx"));
        queried.query = Some("D-01".to_owned());
        queried.adopt(
            &mut lab.h.app,
            import::Materials {
                source: import::Source { assembly: Arc::clone(&lab.assembly), bom_sha256: Some(bom_sha.clone()), bom: None, bom_target: None },
                rows: rows(),
            },
            None,
        );
        assert!(queried.pending_workspace.is_none(), "the query selection must not be replaced by the old workspace");
        assert_eq!(queried.panel.selected().get(&1), Some(&vec![first.clone()]));
        assert!(!queried.panel.selected().contains_key(&2));
        // Without a query the workspace is read. A view that no longer matches the list must not overwrite it.
        let mut doomed = snapshot::read(&file)?;
        doomed.focus[0].part_no = "GONE".into();
        std::fs::write(&file, serde_json::to_vec(&doomed).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let archive = std::fs::read(&file).map_err(|e| e.to_string())?;
        let mut reopened = fresh_viewer(&lab)?;
        reopened.bom = Some(lab.h.dir.join("bom.xlsx"));
        reopened.adopt(
            &mut lab.h.app,
            import::Materials {
                source: import::Source { assembly: Arc::clone(&lab.assembly), bom_sha256: Some(bom_sha.clone()), bom: None, bom_target: None },
                rows: rows(),
            },
            None,
        );
        assert!(reopened.pending_workspace.is_some());
        reopened.viewport = [1280, 720];
        reopened.restore_pending_workspace(&mut lab.h.app);
        assert!(reopened.pending_workspace.is_none());
        reopened.autosave_workspace(&mut lab.h.app, &lab.h.ctx);
        assert_eq!(std::fs::read(&file).map_err(|e| e.to_string())?, archive, "a failed restore keeps the archive on disk");
        // Once the engineer changes the working state the archive is written again.
        assert!(select_part(&mut reopened, 0));
        reopened.autosave_workspace(&mut lab.h.app, &lab.h.ctx);
        assert_ne!(std::fs::read(&file).map_err(|e| e.to_string())?, archive);
        Ok(())
    }

    #[test]
    fn reviewing_a_process_chain_clears_claims_and_selection_for_every_row() -> Result<(), String> {
        let mut lab = Lab::open()?;
        let first = lab.first.clone();
        let second = lab.second.clone();
        let rows = || {
            let mut lost = material(3, "D-01", "圆柱", &[]);
            lost.state = BomMatchState::NotFound;
            lost.candidates.clear();
            let mut chain = vec![material(1, "D-01", "圆柱", &[&first]), material(2, "D-01", "圆柱", &[&first]), lost];
            chain[0].sequence = "1.0".into();
            chain[1].sequence = "1.1".into();
            chain[1].parent_sequence = Some("1.0".into());
            chain[2].sequence = "1.2".into();
            chain[2].parent_sequence = Some("1.0".into());
            chain
        };
        lab.adopt(rows(), Some(&"cc".repeat(32)));
        let mut v = lab.viewer.borrow_mut();
        v.viewport = [1280, 720];
        v.review_action(&mut lab.h.app, ReviewAction::ConfirmRow(1))?;
        assert_eq!(v.rows[0].state, BomMatchState::Confirmed);
        assert_eq!(v.rows[1].state, BomMatchState::Confirmed);
        assert_eq!(v.rows[2].state, BomMatchState::NotFound);
        v.review_action(&mut lab.h.app, ReviewAction::ClaimRow { bom_row: 3, occurrences: vec![second.clone()] })?;
        assert!(v.claimed_rows.contains(&3));
        assert!(select_part(&mut v, 0));
        assert!(select_part(&mut v, 1));
        assert_eq!(v.panel.selected().len(), 3);
        v.review_action(&mut lab.h.app, ReviewAction::WithdrawRow(1))?;
        assert!(v.review_store.as_ref().is_some_and(|store| store.decisions().is_empty()), "every chain row is withdrawn");
        assert!(v.claimed_rows.is_empty(), "claims are dropped for the whole chain");
        assert_eq!(v.rows[0].state, BomMatchState::NeedsReview);
        assert_eq!(v.rows[1].state, BomMatchState::NeedsReview);
        assert_eq!(v.rows[2].state, BomMatchState::NotFound);
        assert!(v.rows[2].candidates.is_empty());
        assert!(v.panel.selected().is_empty(), "the selection of every chain row is released");
        assert!(lab.h.app.session.visibility.before_isolate.is_none(), "the view is no longer isolated to the withdrawn parts");
        Ok(())
    }

    #[test]
    fn withdrawing_in_memory_keeps_matched_rows_matched() -> Result<(), String> {
        let mut h = Harness::new();
        art::install(&h.ctx);
        h.app.home.open = false;
        let first = h.app.run("component.create", json!({"name":"Collar"}))?["occurrence"].as_u64().ok_or("collar")?.to_string();
        h.app.run("solid.box", json!({"length":10,"width":10,"height":10,"corner":[0,0,0]}))?;
        let mut v = Viewer::new(art::Pictures::load(&h.ctx)?);
        v.bom = Some(PathBuf::from("example.xlsx"));
        let mut lost = material(8, "B", "销", &[]);
        lost.state = BomMatchState::NotFound;
        lost.candidates.clear();
        lost.sequence = "2.0".into();
        lost.part_no = "P-B".into();
        let mut matched = material(9, "B", "销", &[&first]);
        matched.state = BomMatchState::Matched;
        matched.sequence = "2.1".into();
        matched.parent_sequence = Some("2.0".into());
        matched.part_no = "P-B".into();
        v.show(&mut h.app, vec![lost, matched], json!({}));
        h.app.fit_view();
        v.review_action(&mut h.app, ReviewAction::ClaimRow { bom_row: 8, occurrences: vec![first.clone()] })?;
        assert_eq!(v.rows[0].state, BomMatchState::Confirmed);
        assert_eq!(v.rows[1].state, BomMatchState::Matched);
        v.review_action(&mut h.app, ReviewAction::WithdrawRow(8))?;
        assert_eq!(v.rows[0].state, BomMatchState::NotFound);
        assert_eq!(v.rows[1].state, BomMatchState::Matched, "a matched sibling row keeps its state");
        Ok(())
    }

    #[test]
    fn block_steps_from_transparent_or_assembly_modes_keep_earlier_modules_visible_as_white() -> Result<(), String> {
        for prior in ["transparent", "assembly"] {
            let mut lab = Lab::open()?;
            let first = lab.first.clone();
            let second = lab.second.clone();
            lab.adopt(vec![material(1, "D-01", "圆柱", &[&first]), material(2, "D-02", "圆柱", &[&second])], Some(&"ab".repeat(32)));
            {
                let mut v = lab.viewer.borrow_mut();
                v.viewport = [1280, 720];
                assert!(select_part(&mut v, 0));
                if prior == "transparent" {
                    lab.h.app.preferences.isolate_others = IsolateShow::Transparent;
                    v.update_selection(&mut lab.h.app, true);
                    assert!(v.focus.transparent(), "a translucent isolate is the starting point");
                } else {
                    v.update_selection(&mut lab.h.app, true);
                    v.context_command(&mut lab.h.app, "assembly");
                    assert!(v.focus.mode == Mode::Assembly, "whole-assembly reference is the starting point");
                }
                let mut book = BlockBook::default();
                book.add(vec![first.clone()]);
                book.add(vec![second.clone()]);
                v.blocks = book;
                v.apply_block(&mut lab.h.app, BlockAction::Step(1));
            }
            // One follow frame must not re-isolate or mute the earlier module.
            let viewer = lab.viewer.clone();
            let raw = egui::RawInput { events: Vec::new(), ..Default::default() };
            lab.h.ctx.run_ui(raw, |ui| viewer.borrow_mut().follow(&mut lab.h.app, ui.ctx())).textures_delta.clear();
            let mut v = lab.viewer.borrow_mut();
            assert!(v.block_step, "{prior}");
            assert!(v.panel.white_model(), "{prior}");
            assert_eq!(v.shown, BTreeSet::from([first.clone(), second.clone()]), "{prior}: earlier and current modules stay visible");
            assert_eq!(v.panel.test_colour(&first), Some([245, 246, 248]), "{prior}: an earlier module is white");
            let coloured = v.panel.test_colour(&second);
            assert!(coloured.is_some_and(|rgb| rgb != [245, 246, 248]), "{prior}: the current module is coloured");
            assert!(lab.h.app.session.visibility.before_isolate.is_some(), "{prior}: the step stays isolated");
            let visible = lab.h.app.session.body_visibility();
            let world = lab.h.app.session.world_state().map_err(|e| e.to_string())?;
            let shown = world.bodies.iter().filter(|body| visible(&body.name)).count();
            assert!(shown >= 2, "{prior}: earlier and current modules stay visible in the viewport");
        }
        Ok(())
    }

    #[test]
    fn block_steps_show_earlier_modules_white_the_current_coloured_and_hide_the_rest() -> Result<(), String> {
        let mut lab = Lab::open()?;
        let first = lab.first.clone();
        let second = lab.second.clone();
        lab.adopt(vec![material(1, "D-01", "圆柱", &[&first]), material(2, "D-02", "圆柱", &[&second])], Some(&"ff".repeat(32)));
        {
            let mut v = lab.viewer.borrow_mut();
            v.viewport = [1280, 720];
            let mut book = BlockBook::default();
            book.add(vec![first.clone()]);
            book.add(vec![second.clone()]);
            v.blocks = book;
            v.apply_block(&mut lab.h.app, BlockAction::Step(1));
            assert!(v.block_step);
            assert!(v.panel.white_model());
            assert!(v.panel.automatic());
            assert_eq!(v.panel.selected().len(), 1);
            assert_eq!(v.panel.selected().get(&2), Some(&vec![second.clone()]), "only the current module is selected");
            assert_eq!(v.shown, BTreeSet::from([first.clone(), second.clone()]), "earlier modules stay visible as white");
            let saved = v.snapshot(&lab.h.app)?;
            let display = saved.display.ok_or("missing step display")?;
            assert_eq!(display.scope, sop_model::ViewerScope::Detail);
            assert_eq!(display.references.iter().map(|r| &r.id).collect::<Vec<_>>(), vec![&first]);
            assert_eq!(saved.focus.len(), 1);
            assert_eq!(lab.h.app.preferences.isolate_others, IsolateShow::Hidden);
        }
        {
            let mut v = lab.viewer.borrow_mut();
            // A normal selection change leaves the step: white model and auto colour return to how they were.
            assert!(toggle_part(&mut v, 0));
            v.update_selection(&mut lab.h.app, true);
            assert!(!v.block_step);
            assert!(!v.panel.white_model());
            assert!(!v.panel.automatic());
            assert_eq!(v.shown, BTreeSet::from([first.clone(), second.clone()]), "the normal selection shows only what is selected");
            assert_eq!(v.panel.selected().len(), 2);
            // Stepping again and pressing the white model button leaves the step as a plain white model.
            v.apply_block(&mut lab.h.app, BlockAction::Step(1));
            assert!(v.block_step);
            v.toggle_sop_look(&mut lab.h.app);
            assert!(!v.block_step);
            assert!(v.panel.white_model());
            assert!(!v.panel.automatic());
            v.apply_block(&mut lab.h.app, BlockAction::Step(1));
            v.material_command(&mut lab.h.app, "original");
            assert!(!v.panel.white_model());
            assert!(!v.panel.automatic());
            assert_eq!(v.focus.counts().0, 1);
        }
        Ok(())
    }

    #[test]
    fn a_failed_module_save_never_reports_success() -> Result<(), String> {
        let mut lab = Lab::open()?;
        let first = lab.first.clone();
        lab.adopt(vec![material(1, "D-01", "圆柱", &[&first])], Some(&"aa".repeat(32)));
        let blocker = lab.h.dir.join("blocked");
        std::fs::write(&blocker, b"x").map_err(|e| e.to_string())?;
        let mut v = lab.viewer.borrow_mut();
        v.blocks_dir = blocker.join("modules");
        assert!(select_part(&mut v, 0));
        v.apply_block(&mut lab.h.app, BlockAction::Save);
        let (text, _, error) = lab.h.app.status.clone().ok_or("missing status")?;
        assert!(error, "a failed module save reports an error");
        assert!(text.contains("模块"), "{text}");
        Ok(())
    }

    #[test]
    fn opening_a_plain_step_does_not_carry_bom_review_decisions() -> Result<(), String> {
        let mut lab = Lab::open()?;
        let first = lab.first.clone();
        let step = lab.assembly.sha256.clone();
        let mut old = review::ReviewStore::empty(&step, Some(&"12".repeat(32)));
        old.confirm_row(&material(1, "D-01", "圆柱", &[&first])).map_err(|e| e.to_string())?;
        let dir = lab.h.dir.join("reviews");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        old.save_to_dir(&dir).map_err(|e| e.to_string())?;
        lab.adopt(vec![material(1, "D-01", "圆柱", &[&first])], None);
        let v = lab.viewer.borrow();
        assert!(v.review_store.as_ref().is_some_and(|store| store.decisions().is_empty()));
        assert!(
            lab.h.app.status.as_ref().is_none_or(|(text, _, _)| !text.contains("物料清单已变更")),
            "a drawing without a list must not claim its list changed"
        );
        Ok(())
    }

    #[test]
    fn inspection_dock_changes_an_instance_without_moving_the_catalogue() -> Result<(), String> {
        let mut lab = Lab::open()?;
        let mut row = material(4, "A", "紧固件", &[&lab.first, &lab.second]);
        row.state = BomMatchState::Matched;
        lab.adopt(vec![row], Some(&"ba".repeat(32)));
        // Harness starts with a live CAD workspace. Production sets the viewer before mounting the first panel.
        lab.h.app.disable_panel_runtime().map_err(|e| e.to_string())?;
        solidcraft_ui_egui::panel_runtime::restore_preferences(&mut lab.h.app, None).map_err(|e| e.to_string())?;
        let mut at = |width: f64| -> Result<_, String> {
            let _ = lab.h.call("ui.resize", json!({"width":width,"height":720.}));
            for _ in 0..6 {
                solidcraft_ui_egui::scenario::clear_handles();
                lab.viewer.borrow_mut().follow(&mut lab.h.app, &lab.h.ctx);
                lab.h.frame();
            }
            let get = |name: &str| {
                solidcraft_ui_egui::scenario::handle_at(name).ok_or_else(|| {
                    format!(
                        "missing {name} at {width}, status {:?}, split {}, host {}, home {}, areas {:?}",
                        lab.h.app.status,
                        lab.viewer.borrow().panel.split,
                        lab.h.app.universal_panel_frame().is_some(),
                        lab.h.app.home.open,
                        lab.h.app.universal_panel_frame().map(|frame| frame.layout.occlusion.clone())
                    )
                })
            };
            let check = get("bom-check:4")?;
            let spot = solidcraft_ui_egui::scenario::handle_at(&format!("install-spot:{}", lab.second));
            Ok((check, spot))
        };
        let (line, slot) = at(1280.)?;
        assert!(!solidcraft_ui_egui::tr!("viewer.place.title").starts_with("viewer."));
        assert!(!solidcraft_ui_egui::tr!("viewer.book.check").starts_with("viewer."));
        let slot = slot.ok_or("missing installation inspector")?;
        assert!(line.x < 400. && slot.x > 800. && slot.x < 1280.);
        let (_, narrow) = at(920.)?;
        assert!(narrow.is_none());
        let (wide, again) = at(1440.)?;
        let pos = again.ok_or("inspector did not return")?;
        assert!((wide.x - line.x).abs() < 3.);
        for pressed in [true, false] {
            let event = egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            lab.h.frame_with(vec![egui::Event::PointerMoved(pos), event]);
        }
        lab.h.frames(3);
        assert_eq!(lab.viewer.borrow().panel.paths(), BTreeSet::from([lab.second.clone()]));
        assert!(lab.h.app.session.selection.is_empty(), "dock clicks must not pick geometry");
        let after = solidcraft_ui_egui::scenario::handle_at("bom-check:4").ok_or("row moved out of the panel")?;
        assert!((after.y - wide.y).abs() < 1.0);
        let mut viewer = lab.viewer.borrow_mut();
        viewer.context_command(&mut lab.h.app, "assembly");
        viewer.context_command(&mut lab.h.app, "parts");
        assert_eq!(viewer.panel.paths(), BTreeSet::from([lab.second.clone()]));
        viewer.focus_work(&mut lab.h.app);
        assert!(viewer.focus.local_inset(&viewer.panel));
        Ok(())
    }

    #[test]
    fn queued_picks_are_resolved_together_and_a_shared_position_needs_one_owner() -> Result<(), String> {
        let mut lab = Lab::open()?;
        let mut a = material(1, "A", "左", &[&lab.first]);
        let mut b = material(2, "B", "右", &[&lab.second]);
        a.state = BomMatchState::Matched;
        b.state = BomMatchState::Matched;
        lab.adopt(vec![a, b], Some(&"ac".repeat(32)));
        let mut v = lab.viewer.borrow_mut();
        let v = &mut *v;
        v.queued_toggles.push(lab.first.clone());
        lab.h.app.viewer_toggle = Some(Sel::Occurrence { path: import::path_ids(&lab.second)? });
        v.follow(&mut lab.h.app, &lab.h.ctx);
        assert_eq!(v.panel.paths(), BTreeSet::from([lab.first.clone(), lab.second.clone()]));
        v.show_all(&mut lab.h.app);
        v.rows.push(material(3, "C", "左", &[&lab.first]));
        v.resolve_paths(&mut lab.h.app, std::slice::from_ref(&lab.first), PickAction::Add);
        assert!(v.panel.paths().is_empty());
        let mut pending = v.box_pending.take().ok_or("owner question")?;
        assert_eq!(pending.hits[0].rows, [1, 3]);
        pending.assign(&lab.first, 3);
        v.commit_hits(&mut lab.h.app, pending);
        v.resolve_paths(&mut lab.h.app, std::slice::from_ref(&lab.second), PickAction::Add);
        assert_eq!(v.panel.selected().keys().copied().collect::<Vec<_>>(), [2, 3]);
        v.show_all(&mut lab.h.app);
        v.rows = vec![material(1, "A", "柱", &[&lab.first, &lab.second]), material(2, "B", "柱", &[&lab.first, &lab.second])];
        v.resolve_paths(&mut lab.h.app, &[lab.first.clone(), lab.second.clone()], PickAction::Show);
        let mut pending = v.box_pending.take().ok_or("two ownership decisions")?;
        pending.assign(&lab.first, 1);
        assert_eq!(pending.hits[1].rows, [1, 2]);
        pending.assign(&lab.second, 2);
        v.commit_hits(&mut lab.h.app, pending);
        assert_eq!(v.panel.selected().get(&1), Some(&vec![lab.first.clone()]));
        assert_eq!(v.panel.selected().get(&2), Some(&vec![lab.second.clone()]));
        Ok(())
    }

    #[test]
    fn batch_returns_to_the_unsaved_selection_camera_and_history_on_finish_cancel_or_failure() -> Result<(), String> {
        let mut lab = Lab::open()?;
        let mut row = material(7, "A", "紧固件", &[&lab.first, &lab.second]);
        row.state = BomMatchState::Matched;
        lab.adopt(vec![row], Some(&"ad".repeat(32)));
        let mut v = lab.viewer.borrow_mut();
        let v = &mut *v;
        v.viewport = [1280, 720];
        v.panel.toggle_row(&v.rows[0]);
        v.isolate(&mut lab.h.app);
        let mut shot = v.snapshot(&lab.h.app)?;
        shot.focus[0].occurrences.truncate(1);
        v.viewbook.add_entry(Some("安装"), "", shot.clone());
        v.handle_viewbook_action(&mut lab.h.app, &lab.h.ctx, viewbook::ViewBookAction::Activate(0));
        assert_eq!(v.panel.paths().len(), 1);
        v.viewport = [1440, 900];
        assert!(!v.has_station_edits(&lab.h.app));
        v.viewport = [1280, 720];
        v.panel.select_all_row(&v.rows[0]);
        v.isolate(&mut lab.h.app);
        lab.h.app.cam.distance *= 1.23;
        assert!(v.has_station_edits(&lab.h.app));
        let before = v.snapshot(&lab.h.app)?;
        for action in ["cancel", "fail", "success"] {
            let dir = lab.h.dir.join(action);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let batch = viewbook::BatchExport::start(dir, v.viewbook.entries());
            v.batch_export = Some(batch);
            v.advance_batch_export(&mut lab.h.app, &lab.h.ctx);
            assert!(v.picture.is_some());
            assert_eq!(v.panel.paths().len(), 1);
            assert!(v.workspace_state(&mut lab.h.app).is_none());
            if action == "cancel" {
                v.cancel_picture(&mut lab.h.app);
            } else {
                v.end_picture(&mut lab.h.app);
                let batch = v.batch_export.as_mut().ok_or("batch")?;
                if action == "fail" {
                    batch.mark_failed("test")
                } else {
                    batch.mark_saved()
                }
                v.advance_batch_export(&mut lab.h.app, &lab.h.ctx);
            }
            assert!(v.batch_workbench.is_none() && !v.saving_picture());
            assert_eq!(v.viewbook_active, Some(0));
            assert_eq!(v.snapshot(&lab.h.app)?, before);
            assert!(v.panel.can_undo_selection());
            assert!(v.has_station_edits(&lab.h.app));
            v.flush_workspace(&mut lab.h.app);
            let reopened = snapshot::read(&v.workspace_file(&lab.assembly.sha256))?;
            assert_eq!(reopened.focus, before.focus);
            assert_eq!(reopened.display, before.display);
        }
        let external = lab.h.dir.join("external.view.json");
        std::fs::write(&external, serde_json::to_vec(&shot).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        v.read_view(&mut lab.h.app, &external);
        assert_eq!(v.snapshot(&lab.h.app)?, before);
        v.handle_viewbook_action(&mut lab.h.app, &lab.h.ctx, viewbook::ViewBookAction::LoadExternal(external));
        assert!(v.viewbook_active.is_none() && v.captured.is_none());
        assert_eq!(v.panel.paths().len(), 1);
        Ok(())
    }

    #[test]
    fn station_edit_survives_find_after_blur_and_a_failed_save() -> Result<(), String> {
        let mut lab = Lab::open()?;
        lab.adopt(vec![material(2, "A", "底座", &[&lab.first])], Some(&"ba".repeat(32)));
        let mut view = lab.viewer.borrow_mut();
        let v = &mut *view;
        v.viewport = [1280, 720];
        v.panel.toggle_row(&v.rows[0]);
        v.isolate(&mut lab.h.app);
        let snap = v.snapshot(&lab.h.app)?;
        v.viewbook.add_entry(Some("底座"), "保留", snap);
        v.viewbook_open = true;
        v.viewbook.edit_station_details(0);
        let key = key_event(Key::F, Modifiers::COMMAND);
        let _ = lab.h.ctx.run_ui(egui::RawInput { events: vec![key], ..Default::default() }, |ui| v.follow(&mut lab.h.app, ui.ctx()));
        assert!(v.viewbook_open && v.viewbook.is_renaming());
        let dir = v.viewbooks_dir.clone();
        v.viewbooks_dir = lab.h.dir.join("blocked");
        std::fs::write(&v.viewbooks_dir, b"not a directory").map_err(|e| e.to_string())?;
        let edit = viewbook::ViewBookAction::Edit { index: 0, name: "安装底座".into(), note: "对齐\n再锁紧".into() };
        v.handle_viewbook_action(&mut lab.h.app, &lab.h.ctx, edit.clone());
        assert!(v.viewbook.is_renaming());
        assert_eq!(v.viewbook.entries()[0].note, "保留");
        v.viewbooks_dir = dir;
        v.handle_viewbook_action(&mut lab.h.app, &lab.h.ctx, edit);
        assert!(!v.viewbook.is_renaming());
        assert_eq!(v.viewbook.entries()[0].note, "对齐\n再锁紧");
        Ok(())
    }

    #[test]
    fn station_book_publishes_a_bound_plan_and_refuses_unsettled_or_stale_entries() -> Result<(), String> {
        let mut lab = Lab::open()?;
        let mut row = material(7, "A", "固定件", &[&lab.first, &lab.second]);
        row.state = BomMatchState::Matched;
        lab.adopt(vec![row], Some(&"ed".repeat(32)));
        let mut v = lab.viewer.borrow_mut();
        let v = &mut *v;
        v.viewport = [1280, 720];
        v.panel.toggle_row(&v.rows[0]);
        v.isolate(&mut lab.h.app);
        let mut shot = v.snapshot(&lab.h.app)?;
        shot.camera = sop_model::Camera {
            eye: [0., -100., 0.],
            target: [0.; 3],
            up: [0., 0., 1.],
            projection: sop_model::Projection::Orthographic,
            scale: 80.,
        };
        shot.focus[0].occurrences.truncate(1);
        let display = shot.display.as_mut().ok_or("display")?;
        display.scope = sop_model::ViewerScope::Detail;
        display.references = vec![lab.assembly.placement(&lab.second)?];
        assert_eq!(display.others, sop_model::ViewerOthers::Hidden);
        v.viewbook.add_entry(Some("安装"), "", shot.clone());
        let path = lab.h.dir.join("fixture.viewbook.json");
        v.publish_book(&path, false)?;
        let data = std::fs::read(&path).map_err(|e| e.to_string())?;
        let original = std::mem::take(&mut v.viewbook);
        assert!(v.import_stations(&lab.h.app, &path)? == 1);
        assert_eq!(v.import_stations(&lab.h.app, &path)?, 0);
        assert_eq!(original.entries()[0].snapshot, v.viewbook.entries()[0].snapshot);
        let root: serde_json::Value = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        assert_eq!(root["entries"][0]["snapshot"]["focus"][0]["row"], 7);
        assert_eq!(root["entries"][0]["snapshot"]["display"]["references"][0]["id"], lab.second);
        assert!(v.publish_book(&path, false).is_err());
        assert!(v.publish_book(&lab.h.dir.join(viewbook::MANIFEST), false).is_err());
        v.rows[0].state = BomMatchState::NeedsReview;
        assert!(v.publish_book(&path, true).is_err());
        v.rows[0].state = BomMatchState::Matched;
        let saved_path = viewbook::book_path(&v.viewbooks_dir, &lab.assembly.sha256, Some(&"ed".repeat(32)));
        let saved = std::fs::read(&saved_path).map_err(|e| e.to_string())?;
        let broken = lab.h.dir.join("invalid.viewbook.json");
        let mut invalid = root.clone();
        invalid["entries"][0]["snapshot"]["display"]["sections"] = json!([{"origin":[0,0,0],"normal":[0,0,0]}]);
        std::fs::write(&broken, invalid.to_string()).map_err(|e| e.to_string())?;
        assert!(v.import_stations(&lab.h.app, &broken).is_err());
        assert_eq!(std::fs::read(&saved_path).map_err(|e| e.to_string())?, saved);
        let legacy = lab.h.dir.join(viewbook::LEGACY_INDEX);
        std::fs::write(&legacy, b"legacy index").map_err(|e| e.to_string())?;
        assert!(v.publish_book(&legacy, true).is_err());
        v.viewport = [0; 2];
        v.handle_viewbook_action(&mut lab.h.app, &lab.h.ctx, viewbook::ViewBookAction::CaptureCurrent);
        assert_eq!(v.viewbook.entries().len(), 1);
        assert_eq!(std::fs::read(&saved_path).map_err(|e| e.to_string())?, saved);
        v.viewport = [1280, 720];
        let mut old = shot.clone();
        old.bom_sha256 = Some("12".repeat(32));
        v.viewbook.replace_entry(0, old);
        assert!(v.import_stations(&lab.h.app, &path).is_err());
        assert_eq!(std::fs::read(&saved_path).map_err(|e| e.to_string())?, saved);
        assert!(v.publish_book(&path, true).is_err());
        let mut rolled = shot.clone();
        rolled.camera.up = [1., 0., 0.];
        v.viewbook.replace_entry(0, rolled);
        assert!(v.publish_book(&path, true).is_err());
        shot.display.as_mut().ok_or("display")?.scope = sop_model::ViewerScope::Assembly;
        v.viewbook.replace_entry(0, shot);
        assert!(v.publish_book(&path, true).is_err());
        assert_eq!(std::fs::read(&path).map_err(|e| e.to_string())?, data);
        Ok(())
    }
}
