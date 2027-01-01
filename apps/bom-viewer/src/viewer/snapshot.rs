//! Local, source-bound views. Studio resolves the names against its own occurrence tree.
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use solidcraft_engine::kernel::api::Vec3;
use solidcraft_engine::schema::view_navigation::IsolateShow;
use solidcraft_ui_egui::SolveApp;
use solidcraft_viewport::{Camera, vec::Vec3Ops as _};
use sop_model::{Projection, ViewerDisplay, ViewerFocus, ViewerMaterial, ViewerOthers, ViewerScope, ViewerSectionPlane, ViewerSnapshot};

use super::{Panel, Viewer, context::Focus, import};

const MAX_VIEW: u64 = ViewerSnapshot::MAX_BYTES;
const REVISION: &str = env!("SOLIDCRAFT_COMMIT");

fn view_camera(camera: Camera) -> sop_model::Camera {
    let perspective = camera.fov > 0.0;
    sop_model::Camera {
        eye: camera.eye().into(),
        target: camera.target.into(),
        up: camera.basis().1.into(),
        projection: if perspective { Projection::Perspective } else { Projection::Orthographic },
        scale: if perspective { camera.fov.to_degrees() } else { camera.half_height() * 2.0 },
    }
}

pub(super) fn camera_from(view: &sop_model::Camera, mut camera: Camera) -> Result<Camera, String> {
    let invalid = "视图的相机参数无效";
    camera.target = view.target.into();
    let offset = Vec3::from(view.eye) - camera.target;
    let back = offset.normalized().ok_or(invalid)?;
    let up = Vec3::from(view.up).normalized().ok_or(invalid)?;
    if up.dot(back).abs() > 1e-6 || view.scale <= 0.0 {
        return Err(invalid.into());
    }
    camera.distance = offset.len();
    camera.fov = match view.projection {
        Projection::Orthographic => {
            if (camera.distance * 0.8 - view.scale).abs() > view.scale * 1e-6 {
                return Err(invalid.into());
            }
            0.0
        }
        Projection::Perspective => view.scale.to_radians(),
    };
    camera.with_frame(up.cross(back), back).filter(Camera::is_valid).ok_or_else(|| invalid.into())
}

/// A fixed vertical span loses the left and right sides of a saved view in a narrower window.
fn restore_span(
    mut camera: Camera,
    saved: [u32; 2],
    current: [u32; 2],
    bounds: impl FnOnce() -> solidcraft_engine::geom::Aabb3,
) -> Result<Camera, String> {
    if saved.contains(&0) || current.contains(&0) {
        return Err("装配或视图尺寸尚未就绪".into());
    }
    let aspect = |[w, h]: [u32; 2]| f64::from(w) / f64::from(h);
    let ratio = aspect(saved) / aspect(current);
    if ratio > 1.0 {
        // The farthest visible point, not just the target plane, must retain its
        // horizontal span at the same vertical field of view.
        let mut depth = camera.distance;
        if camera.fov > 0.0 {
            let b = bounds();
            if !b.is_empty() {
                let back = camera.basis().2;
                let far = Vec3::new(
                    if back.x >= 0.0 { b.min.x } else { b.max.x },
                    if back.y >= 0.0 { b.min.y } else { b.max.y },
                    if back.z >= 0.0 { b.min.z } else { b.max.z },
                );
                depth += (camera.target - far).dot(back).max(0.0);
            }
        }
        camera.distance += depth * (ratio - 1.0);
    }
    camera.is_valid().then_some(camera).ok_or_else(|| "视图的相机参数无效".to_owned())
}

pub(super) struct Prepared {
    panel: Panel,
    focus: Focus,
    camera: Camera,
    others: IsolateShow,
    saved_explode: f64,
}

/// 视图解析结果：选中项按当前行号存放，`rows` 记下保存时行号到当前行号的对应。
struct Resolved {
    selection: BTreeMap<u32, Vec<String>>,
    rows: BTreeMap<u32, u32>,
}

fn resolve(view: &ViewerSnapshot, source: &import::Source, rows: &[ViewerMaterial]) -> Result<Resolved, String> {
    if view.version != ViewerSnapshot::VERSION {
        return Err("不支持的视图版本".into());
    }
    if view.step_sha256 != source.assembly.sha256 {
        return Err("视图与当前图纸不一致".into());
    }
    if view.placement_index_sha256.as_ref().is_some_and(|hash| hash != &source.assembly.placement_index_sha256) {
        return Err("视图与当前装配的安装位置不一致".into());
    }
    if view.transform_sha256.is_some() && view.transform_sha256 != source.assembly.transform_sha256 {
        return Err("视图与当前装配的安装变换不一致".into());
    }
    let mut selection = BTreeMap::new();
    let mut moved = BTreeMap::new();
    for item in &view.focus {
        // A re-saved list can move rows; the part number still finds the row.
        let row = match rows.iter().find(|r| r.bom_row == item.row && r.part_no == item.part_no) {
            Some(row) => row,
            None => {
                let mut same = rows.iter().filter(|r| r.part_no == item.part_no);
                match (same.next(), same.next()) {
                    (Some(row), None) => row,
                    _ => return Err("视图中的物料已变更".into()),
                }
            }
        };
        // A confirmed or withdrawn row keeps the same part; only where it sits can move.
        if item.occurrences.is_empty() {
            return Err("视图中的物料已变更".into());
        }
        let wanted: BTreeSet<_> = item.occurrences.iter().map(|o| &o.id).collect();
        let actual: BTreeSet<_> = row.candidates.iter().flat_map(|g| &g.occurrences).collect();
        if wanted.len() != item.occurrences.len()
            || !wanted.is_subset(&actual)
            || item.occurrences.iter().any(|o| source.assembly.names(&o.id) != Some(&o.path))
        {
            return Err("视图中的安装位置与当前装配不一致".into());
        }
        if selection.insert(row.bom_row, item.occurrences.iter().map(|o| o.id.clone()).collect()).is_some() {
            return Err("视图中的物料行重复".into());
        }
        moved.insert(item.row, row.bom_row);
    }
    Ok(Resolved { selection, rows: moved })
}

pub(super) fn check_source(view: &ViewerSnapshot, source: &import::Source, rows: &[ViewerMaterial]) -> Result<(), String> {
    resolve(view, source, rows)?;
    if let Some(display) = &view.display {
        Focus::restore(&source.assembly, display)?;
    }
    Ok(())
}

/// The working state kept for each drawing, so closing or changing the list loses nothing.
pub(super) fn workspace_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join(crate::app_id()).join(crate::obf::obf_str!(0x89, "workspace"))
}

/// The batch temporarily owns the canvas. Keep search, undo and the uncommitted work alongside its camera.
pub(super) struct Workbench {
    snapshot: ViewerSnapshot,
    panel: Panel,
    selection: Vec<solidcraft_engine::Sel>,
    camera: Camera,
    auto_ortho: bool,
    positions: Option<super::positions::Positions>,
    block_step: bool,
    step_auto: Option<bool>,
    saved_style: Option<u8>,
}

impl Viewer {
    pub(super) fn keep_batch_workbench(&mut self, app: &SolveApp) -> Result<(), String> {
        let snapshot = self.snapshot(app)?;
        self.prepare_view(app, &snapshot)?;
        self.batch_workbench = Some(Box::new(Workbench {
            snapshot,
            panel: std::mem::take(&mut self.panel),
            selection: app.session.selection.clone(),
            camera: app.cam,
            auto_ortho: app.ui.auto_ortho_faces,
            positions: self.positions.take(),
            block_step: self.block_step,
            step_auto: self.step_auto,
            saved_style: self.saved_style,
        }));
        Ok(())
    }

    pub(super) fn restore_batch_workbench(&mut self, app: &mut SolveApp) {
        let Some(saved) = self.batch_workbench.take() else { return };
        let result = self.restore_view(app, &saved.snapshot);
        self.panel = saved.panel;
        self.positions = saved.positions;
        self.block_step = saved.block_step;
        self.step_auto = saved.step_auto;
        self.saved_style = saved.saved_style;
        app.session.selection = saved.selection;
        app.ui.auto_ortho_faces = saved.auto_ortho;
        if self.viewport == saved.snapshot.viewport {
            app.cam = saved.camera
        }
        if let Err(error) = result {
            app.set_status_sticky(error.clone());
            self.display_error = Some(error);
        }
    }

    pub(super) fn workspace_file(&self, step: &str) -> PathBuf {
        self.workspace_dir.join(format!("{step}.json"))
    }

    /// Write the working state now, as closing the window does.
    pub fn flush_workspace(&mut self, app: &mut SolveApp) {
        if let Some((step, view, bytes)) = self.workspace_state(app) {
            self.store_workspace(&step, &view, &bytes);
        }
    }

    pub(super) fn workspace_state(&mut self, app: &mut SolveApp) -> Option<(String, ViewerSnapshot, Vec<u8>)> {
        if app.home.open
            || app.is_loading_parts()
            || self.editing()
            || self.picture.is_some()
            || self.batch_export.is_some()
            || app.viewport.picking_part()
            || self.display_error.is_some()
        {
            return None;
        }
        let step = self.source.as_ref()?.assembly.sha256.clone();
        let view = self.snapshot(app).ok()?;
        let bytes = serde_json::to_vec(&view).ok()?;
        Some((step, view, bytes))
    }

    fn store_workspace(&mut self, step: &str, view: &ViewerSnapshot, bytes: &[u8]) {
        let path = self.workspace_file(step);
        let written = std::fs::create_dir_all(&self.workspace_dir).map_err(|e| e.to_string()).and_then(|()| write(&path, view));
        match written {
            Ok(()) => self.workspace_saved = Some((step.to_owned(), bytes.to_vec())),
            Err(error) => solidcraft_engine::note!("workspace not saved: {error}"),
        }
    }

    /// Keep the working state as it changes; a change just made waits for the quiet that follows it.
    pub(super) fn autosave_workspace(&mut self, app: &mut SolveApp, ctx: &egui::Context) {
        let Some((step, view, bytes)) = self.workspace_state(app) else { return };
        // A failed restore keeps the archive on disk until the engineer changes the working state.
        if let Some((held_step, held_bytes)) = &self.workspace_hold {
            if held_step == &step && held_bytes == &bytes {
                return;
            }
            self.workspace_hold = None;
        }
        if self.workspace_saved.as_ref().is_some_and(|(saved, old)| saved == &step && old == &bytes) {
            return;
        }
        let now = ctx.input(|input| input.time);
        if now - self.workspace_at < 0.8 {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
            return;
        }
        self.workspace_at = now;
        self.store_workspace(&step, &view, &bytes);
    }

    pub(super) fn check_destination(&self, path: &Path) -> Result<(), String> {
        let source = self.source.as_ref().ok_or("请先打开装配")?;
        protect_sources(
            path,
            [source.assembly.step.as_path(), source.assembly.step_target.as_path()]
                .into_iter()
                .chain(source.bom.as_deref())
                .chain(source.bom_target.as_deref()),
        )
    }

    pub(super) fn snapshot(&self, app: &SolveApp) -> Result<ViewerSnapshot, String> {
        let source = self.source.as_ref().ok_or("请先打开装配")?;
        if REVISION.len() != 40 || !REVISION.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("此版本缺少可核对的内核标识，无法保存视图".into());
        }
        self.panel.validate_labels()?;
        if self.editing() || self.display_error.is_some() || app.viewport.picking_part() {
            return Err("请先完成选择和标注，确认模型显示正常".into());
        }
        let explode = if app.viewer.is_some() { app.viewer_explode_factor() } else { self.explode_factor };
        let foreign_explode = (!app.session.pending_moves.is_empty() || !app.session.exploded.is_empty()) && explode <= 1e-6;
        if foreign_explode {
            return Err("请先退出爆炸视图".into());
        }
        if app.is_loading_parts() || self.viewport.contains(&0) {
            return Err("装配仍在加载".into());
        }
        let mut extra_selection = Vec::new();
        for id in self.panel.extra_selection() {
            if id.starts_with("body:") {
                return Err("单实体模型暂不支持清单外选件保存，请先取消选中".into());
            }
            extra_selection.push(source.assembly.placement(id)?);
        }
        let mut focus = Vec::new();
        for (&key, ids) in self.panel.selected() {
            let row = self.rows.iter().find(|r| r.bom_row == key).ok_or("找不到已选行")?;
            let mut occurrences = Vec::new();
            for id in ids {
                occurrences.push(source.assembly.placement(id)?);
            }
            focus.push(ViewerFocus { row: key, part_no: row.part_no.clone(), state: row.state, occurrences });
        }
        let sections: Vec<ViewerSectionPlane> = app
            .session
            .section
            .iter()
            .map(|plane| ViewerSectionPlane {
                origin: [plane.origin.x, plane.origin.y, plane.origin.z],
                normal: [plane.normal.x, plane.normal.y, plane.normal.z],
            })
            .collect();
        let mut display = ViewerDisplay {
            scope: ViewerScope::Parts,
            references: Vec::new(),
            hidden: Vec::new(),
            opacity: 100,
            locator: false,
            others: match app.preferences.isolate_others {
                IsolateShow::Hidden => ViewerOthers::Hidden,
                IsolateShow::Transparent => ViewerOthers::Transparent,
                IsolateShow::Wireframe => ViewerOthers::Wireframe,
            },
            style: app.ui.visual_style,
            auto_colors: self.panel.automatic(),
            summaries: self.panel.summary_default(),
            rows: self.panel.save_styles(&self.rows),
            notes: self.panel.save_notes(&source.assembly)?,
            sections,
            extra_selection,
            explode_factor: (explode > 1e-6).then_some(explode),
            label_offsets: self.panel.save_label_offsets(&source.assembly)?,
            inset_offset: self.locator.saved_offset(),
            white_model: self.panel.white_model(),
        };
        self.focus.save_context(&source.assembly, &mut display)?;
        Ok(ViewerSnapshot {
            version: ViewerSnapshot::VERSION,
            title: self.panel.picture_name(&self.rows, &app.session.doc.name).chars().take(120).collect(),
            step_sha256: source.assembly.sha256.clone(),
            bom_sha256: source.bom_sha256.clone(),
            engine_revision: REVISION.into(),
            placement_index_sha256: Some(source.assembly.placement_index_sha256.clone()),
            transform_sha256: source.assembly.transform_sha256.clone(),
            camera: view_camera(Camera { fov: app.view_fov(), ..app.cam }),
            viewport: self.viewport,
            focus,
            display: Some(display),
        })
    }

    /// Read the same placement, section, annotation and camera data for an import and a live switch.
    pub(super) fn prepare_view(&self, app: &SolveApp, view: &ViewerSnapshot) -> Result<Prepared, String> {
        let source = self.source.as_ref().ok_or("请先打开装配")?;
        let resolved = resolve(view, source, &self.rows)?;
        let selection = resolved.selection;
        self.check_extras(view, &source.assembly)?;
        if let Some(display) = &view.display {
            validate_sections(&display.sections)?;
        }
        let camera = camera_from(&view.camera, app.cam)?;
        if camera.fov > 0.0 && (camera.fov - solidcraft_ui_egui::prefs::perspective_fov(&app.preferences)).abs() > 1e-8 {
            return Err("透视视场角与当前设置不一致".into());
        }
        if view.viewport.contains(&0) {
            return Err("装配或视图尺寸尚未就绪".into());
        }
        let mut panel = Panel::new(source.bom_sha256.is_some());
        panel.split = self.panel.split;
        panel.restore_selection(selection);
        let mut focus = Focus::default();
        let mut others = IsolateShow::Hidden;
        let mut saved_explode = 0.0;
        if let Some(display) = &view.display {
            saved_explode = display.explode_factor.unwrap_or(0.0);
            focus = Focus::restore(&source.assembly, display)?;
            panel.restore_styles(&self.rows, display, &resolved.rows)?;
            panel.restore_notes(&display.notes, &source.assembly, app)?;
            panel.restore_label_offsets(&display.label_offsets, &source.assembly, &self.rows, &resolved.rows)?;
            others = match display.others {
                ViewerOthers::Hidden => IsolateShow::Hidden,
                ViewerOthers::Transparent => IsolateShow::Transparent,
                ViewerOthers::Wireframe => IsolateShow::Wireframe,
            };
        }
        // The white model must be on before the colours are refreshed so the restored view starts right.
        panel.set_white_model(view.display.as_ref().is_some_and(|display| display.white_model));
        Ok(Prepared { panel, focus, camera, others, saved_explode })
    }

    pub(super) fn restore_view(&mut self, app: &mut SolveApp, view: &ViewerSnapshot) -> Result<(), String> {
        if self.editing() || self.picture.is_some() {
            return Err("请先完成点选、标注或存图".into());
        }
        if app.is_loading_parts() {
            return Err("装配或视图尺寸尚未就绪".into());
        }
        let Prepared { mut panel, mut focus, mut camera, others, saved_explode } = self.prepare_view(app, view)?;
        panel.assembly(app);
        if let Some(display) = &view.display
            && !display.extra_selection.is_empty()
        {
            panel.set_extra_selection(display.extra_selection.iter().map(|p| p.id.clone()).collect());
        }
        // Keep the current panel and visibility until all names and kernel updates succeed.
        let paths = focus.paths(&panel);
        let visibility = app.session.visibility.clone();
        let prev_section = app.session.section_state();
        let prev_explode_open = self.explode_open;
        let prev_explode_factor = self.explode_factor;
        let mut previous = self.focus.clone();
        if let Err(error) = previous
            .reset(app)
            .and_then(|()| import::isolate(&mut app.session, &paths))
            .and_then(|()| focus.refresh(app, &mut panel))
            .and_then(|()| {
                camera = restore_span(camera, view.viewport, self.viewport, || solidcraft_ui_egui::viewport::view_bounds(app))?;
                Ok(())
            })
            .and_then(|()| self.clear_display_tools(app))
            .and_then(|()| panel.try_refresh_colours(app, true).map(|_| ()))
        {
            app.session.visibility = visibility;
            app.session.set_section_state(prev_section);
            self.explode_open = prev_explode_open;
            let _ = self.try_apply_explode_factor(app, prev_explode_factor);
            return Err(error);
        }
        if panel.no_placement_colours() {
            app.set_viewer_colours(BTreeMap::new());
        }
        if let Some(display) = &view.display
            && let Err(error) = self.apply_sections(app, &display.sections)
        {
            app.session.visibility = visibility;
            app.session.set_section_state(prev_section);
            self.explode_open = prev_explode_open;
            let _ = self.try_apply_explode_factor(app, prev_explode_factor);
            return Err(error);
        }
        if saved_explode > 1e-6 {
            if let Err(error) = self.try_apply_explode_factor(app, saved_explode) {
                app.session.visibility = visibility;
                app.session.set_section_state(prev_section);
                self.explode_open = prev_explode_open;
                let _ = self.try_apply_explode_factor(app, prev_explode_factor);
                return Err(error);
            }
            self.explode_open = true;
        } else {
            self.explode_open = false;
            let _ = self.try_apply_explode_factor(app, 0.0);
        }
        self.focus = focus;
        self.panel = panel;
        self.locator = Default::default();
        self.locator.restore_offset(view.display.as_ref().and_then(|display| display.inset_offset));
        app.preferences.isolate_others = others;
        if let Some(display) = &view.display {
            app.ui.visual_style = display.style;
        }
        self.saved_style = None;
        self.block_step = false;
        self.step_auto = None;
        self.positions = None;
        self.box_pending = None;
        self.shown = paths;
        self.display_error = None;
        self.remember_display(app);
        app.session.clear_selection();
        app.cancel_view_animation();
        app.ui.auto_ortho_faces = false;
        app.ui.perspective = camera.fov > 0.0;
        app.cam = camera;
        Ok(())
    }

    /// Apply the saved cut planes, refusing any that would leave the model undefined.
    fn apply_sections(&self, app: &mut SolveApp, sections: &[ViewerSectionPlane]) -> Result<(), String> {
        validate_sections(sections)?;
        for (index, plane) in sections.iter().enumerate() {
            let length = plane.normal.iter().map(|value| value * value).sum::<f64>().sqrt();
            let normal: Vec<f64> = plane.normal.iter().map(|value| value / length).collect();
            let mut params = serde_json::json!({ "plane": { "origin": plane.origin, "normal": normal } });
            if index > 0 {
                params["add"] = serde_json::json!(true);
            }
            app.run("inspect.section", params).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Check what a view saved outside the list would restore, before any window applies it.
    pub(super) fn check_extras(&self, view: &ViewerSnapshot, source: &crate::import::Assembly) -> Result<(), String> {
        let Some(display) = &view.display else { return Ok(()) };
        for placement in &display.extra_selection {
            source.check_placement(placement)?;
        }
        if let Some(factor) = display.explode_factor
            && !(0.0..=1.0).contains(&factor)
        {
            return Err("视图中的拆解进度无效".into());
        }
        Ok(())
    }

    pub(crate) fn save_view(&self, app: &mut SolveApp) {
        let view = match self.snapshot(app) {
            Ok(view) => view,
            Err(error) => return app.set_status(error, true),
        };
        let Some(path) = dialog().set_file_name(format!("{}.view.json", view.title)).save_file() else { return };
        match self.check_destination(&path).and_then(|()| write(&path, &view)) {
            Ok(()) => app.set_status(format!("视图已保存 · {}", view.title), false),
            Err(error) => app.set_status(error, true),
        }
    }

    pub(crate) fn load_view(&mut self, app: &mut SolveApp) {
        let Some(path) = dialog().pick_file() else { return };
        self.read_view(app, &path);
    }

    pub(super) fn read_view(&mut self, app: &mut SolveApp, path: &Path) {
        if self.has_station_edits(app) {
            self.ask_transition(crate::viewbook::ViewBookAction::LoadExternal(path.to_owned()));
            return;
        }
        self.load_external(app, path);
    }

    pub(super) fn load_external(&mut self, app: &mut SolveApp, path: &Path) {
        match read(path).and_then(|view| self.restore_view(app, &view)) {
            Ok(()) => {
                self.pending_workspace = None;
                self.detach_station();
                app.set_status("已载入视图".to_owned(), false);
            }
            Err(error) => app.set_status(error, true),
        }
    }
}

fn validate_sections(sections: &[ViewerSectionPlane]) -> Result<(), String> {
    for plane in sections {
        if !plane.origin.iter().chain(plane.normal.iter()).all(|value| value.is_finite()) {
            return Err("视图中的剖切平面无效".into());
        }
        let length = plane.normal.iter().map(|value| value * value).sum::<f64>().sqrt();
        if !length.is_finite() || length <= 1e-9 {
            return Err("视图中的剖切平面无效".into());
        }
    }
    Ok(())
}

fn protect_sources<'a>(path: &Path, sources: impl Iterator<Item = &'a Path>) -> Result<(), String> {
    let dest = match path.canonicalize() {
        Ok(dest) => dest,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("无法核对保存位置：{error}")),
    };
    for source in sources {
        let input = source.canonicalize().map_err(|e| format!("无法核对原件：{e}"))?;
        if input == dest {
            return Err("不能覆盖装配图或物料清单原件".into());
        }
    }
    Ok(())
}

fn dialog() -> rfd::FileDialog {
    rfd::FileDialog::new().add_filter("装配视图", &["json"])
}

pub(super) fn write(path: &Path, view: &ViewerSnapshot) -> Result<(), String> {
    if !path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("json")) {
        return Err("请使用 .json 文件保存视图".into());
    }
    let replace = path.try_exists().map_err(|e| format!("无法核对保存位置：{e}"))?;
    let bytes = serde_json::to_vec_pretty(view).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_VIEW {
        return Err("视图超过 16 MB，请减少选件".into());
    }
    publish(path, &bytes, replace).map_err(|e| format!("视图保存失败：{e}"))
}

pub(super) fn publish(path: &Path, bytes: &[u8], replace: bool) -> Result<(), String> {
    use solidcraft_engine::io::safe_write;
    // Only replace a file for which the native dialog could have confirmed an overwrite.
    let result = if replace { safe_write::write_atomic_no_follow(path, bytes) } else { safe_write::create_atomic(path, bytes) };
    result.map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => "同名文件已创建，请另选文件名".into(),
        _ => error.to_string(),
    })
}

pub(super) fn read(path: &Path) -> Result<ViewerSnapshot, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path).and_then(|file| file.take(MAX_VIEW + 1).read_to_end(&mut bytes)).map_err(|e| format!("视图读取失败：{e}"))?;
    if bytes.len() as u64 > MAX_VIEW {
        return Err("视图超过 16 MB".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("视图格式无效：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use solidcraft_viewport::StandardView;

    #[cfg(unix)]
    #[test]
    fn saving_a_view_or_picture_cannot_replace_an_input_through_a_link() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::symlink;
        let folder = std::env::temp_dir().join(format!("bom-save-check-{}", std::process::id()));
        std::fs::create_dir(&folder)?;
        let original = folder.join("source.json");
        std::fs::write(&original, b"source")?;
        let step = folder.join("assembly.step");
        symlink(&original, &step)?;
        assert!(protect_sources(&original, [step.as_path()].into_iter()).is_err());
        for name in ["detail.view.json", "figure.png"] {
            let alias = folder.join(name);
            symlink(&step, &alias)?;
            assert!(protect_sources(&alias, [step.as_path()].into_iter()).is_err());
            assert!(solidcraft_engine::io::safe_write::write_atomic_no_follow(&alias, b"output").is_err());
        }
        let input = step.canonicalize()?;
        std::fs::remove_file(&step)?;
        let next = folder.join("other.step");
        std::fs::write(&next, b"next")?;
        symlink(&next, &step)?;
        assert!(protect_sources(&original, [step.as_path(), input.as_path()].into_iter()).is_err());
        assert!(publish(&original, b"late capture", false).is_err());
        assert_eq!(std::fs::read(&original)?, b"source");
        std::fs::remove_dir_all(folder)?;
        Ok(())
    }

    #[test]
    fn restoring_a_wide_view_keeps_its_target_plane_visible() {
        for fov in [0.0, std::f64::consts::FRAC_PI_4] {
            let camera = Camera { fov, ..Camera::default() };
            let wide = [1600, 800];
            let narrow = [600, 800];
            let empty = || solidcraft_engine::geom::Aabb3::EMPTY;
            let fitted = restore_span(camera, wide, narrow, empty).unwrap();
            assert!((fitted.half_height() * 0.75 - camera.half_height() * 2.0).abs() < 1e-9);
            assert_eq!(fitted.target, camera.target);
            assert_eq!(restore_span(camera, narrow, wide, empty).unwrap(), camera);
            assert!(restore_span(camera, wide, [0, 500], empty).is_err());
        }
    }

    #[test]
    fn narrowing_a_perspective_view_preserves_the_back_of_the_assembly() {
        let original = Camera { distance: 100.0, fov: std::f64::consts::FRAC_PI_4, ..Camera::default() };
        let far = original.target - original.basis().2 * 50.0;
        let fitted = restore_span(original, [1600, 800], [800, 800], || solidcraft_engine::geom::Aabb3 { min: far, max: far }).unwrap();
        assert!((fitted.distance - 250.0).abs() < 1e-9);
        assert_eq!(fitted.fov, original.fov);
    }

    #[test]
    fn views_keep_the_eye_and_screen_up_at_the_poles_and_after_roll() {
        for view in [StandardView::Top, StandardView::Bottom, StandardView::Iso] {
            let mut camera = Camera::default();
            camera.set_view(view);
            camera.roll_by(0.7);
            camera.pan(12.0, 17.0, 650.0);
            let saved = view_camera(camera);
            let next = camera_from(&saved, Camera::default()).unwrap();
            assert!(next.eye().dist(camera.eye()) < 1e-8);
            assert!(next.basis().1.dist(camera.basis().1) < 1e-8);
            assert_eq!(next.target, camera.target);
            let mut invalid = saved;
            invalid.eye = invalid.target;
            assert!(camera_from(&invalid, camera).is_err());
        }
    }
}
