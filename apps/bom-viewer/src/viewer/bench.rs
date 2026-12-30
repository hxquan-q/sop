//! Opt-in instrumented desktop runs. Timings stop before image encoding and geometry checks.
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

use egui::{ColorImage, Context, ScreenshotCallback, ViewportCommand};
use serde_json::{Value, json};
use solidcraft_engine::profile;
use solidcraft_ui_egui::SolveApp;

use super::{Viewer, snapshot};

static START: OnceLock<Instant> = OnceLock::new();
static OPEN: OnceLock<Duration> = OnceLock::new();

pub fn begin() {
    START.get_or_init(Instant::now);
    if std::env::var_os("BOM_BENCH_PROFILE").is_some() {
        profile::set_enabled(true);
    }
}

pub fn opened(duration: Duration) {
    let _ = OPEN.set(duration);
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1e3
}

fn now() -> f64 {
    ms(START.get_or_init(Instant::now).elapsed())
}

pub(crate) fn shutdown(stage: &str) {
    use std::io::Write;
    let Some(dir) = std::env::var_os("BOM_BENCH_DIR") else { return };
    let path = PathBuf::from(dir).join("shutdown.tsv");
    let append = || {
        let mut file = fs::OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(format!("{:.3}\t{stage}\n", now()).as_bytes())
    };
    if let Err(error) = append() {
        solidcraft_engine::note!("could not write shutdown timings: {error}");
    }
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(crate) fn close_profile() {
    if profile::enabled()
        && std::env::var("BOM_BENCH_MODE").as_deref() == Ok("profile-close")
        && let Some(dir) = std::env::var_os("BOM_BENCH_DIR")
        && let Err(error) = write_profile(&PathBuf::from(dir))
    {
        solidcraft_engine::note!("could not write closing profile: {error}");
    }
}

fn write_profile(dir: &std::path::Path) -> Result<()> {
    profile::set_enabled(false);
    fs::write(dir.join("profile.txt"), profile::report().table(0))?;
    profile::write_chrome_trace(&mut fs::File::create(dir.join("trace.json"))?)?;
    Ok(())
}

enum Stage {
    Load,
    Drawing,
    Settle(&'static str, u8),
    Capture(&'static str, mpsc::Receiver<Arc<ColorImage>>),
    Orbit(usize, Instant),
    Toggle(usize, Instant, u8),
    Catalog(&'static str, Instant),
    Picture,
    Preview(Instant),
    Checking,
    Finish,
    Closed,
}

pub struct Probe {
    dir: PathBuf,
    mode: String,
    stage: Stage,
    data: Value,
    orbit: Vec<f64>,
    toggles: Vec<f64>,
    chosen: Option<(u32, String)>,
    events: Vec<egui::Event>,
    resize: Option<egui::Vec2>,
}

impl Drop for Probe {
    fn drop(&mut self) {
        shutdown("host-released");
    }
}

impl Probe {
    pub fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("BOM_BENCH_DIR")?);
        let mode = std::env::var("BOM_BENCH_MODE").unwrap_or_else(|_| "full".into());
        let stage = if mode == "home" { Stage::Settle("home", 4) } else { Stage::Load };
        let resize = std::env::var("BOM_BENCH_SIZE").ok().and_then(|size| {
            let (w, h) = size.split_once('x')?;
            Some(egui::vec2(w.parse().ok()?, h.parse().ok()?))
        });
        Some(Self {
            dir,
            mode,
            stage,
            data: json!({"start_ms":now(), "errors":0}),
            orbit: Vec::new(),
            toggles: Vec::new(),
            chosen: None,
            events: Vec::new(),
            resize,
        })
    }

    pub fn input(&mut self, raw: &mut egui::RawInput) {
        if matches!(self.mode.as_str(), "flow" | "pick" | "scene" | "recent" | "views") {
            raw.focused = true;
        }
        if self.events.is_empty() && self.mode != "pick" {
            raw.events.push(egui::Event::PointerGone);
        }
        raw.events.append(&mut self.events);
    }

    pub fn device(&mut self, gpu: &eframe::egui_wgpu::RenderState) {
        let info = gpu.adapter.get_info();
        self.data["adapter"] = json!(info.name);
        self.data["backend"] = json!(format!("{:?}", info.backend));
        self.data["indirect"] = json!(gpu.device.features().contains(solidcraft_viewport_gpu::INDIRECT_DRAWS));
    }

    pub fn observe(&mut self, gpu: Option<&eframe::egui_wgpu::RenderState>) {
        if !matches!(self.stage, Stage::Orbit(13.., _)) && !matches!(self.stage, Stage::Capture(..)) {
            return;
        }
        let Some(gpu) = gpu else { return };
        let renderer = gpu.renderer.read();
        let Some(view) = renderer.callback_resources.get::<solidcraft_viewport_gpu::view::Renderer>() else { return };
        if let Stage::Capture(label, _) = self.stage {
            let u = view.uploads();
            self.data[format!("{label}_upload")] = json!([u.geometry, u.placements, u.palette, u.planned, u.evaluated]);
        } else if let Ok(s) = view.stats().lock() {
            if !self.data["draws"].is_array() {
                self.data["draws"] = json!([]);
            }
            if let Some(draws) = self.data["draws"].as_array_mut() {
                draws.push(json!([s.draw_calls, s.triangles, s.line_segments, s.lowered]));
            }
        }
    }

    pub fn loaded(&mut self, reply: &Value, restored: usize) {
        self.data["display_hits"] = json!(restored);
        if self.data["switching"] == true {
            self.data["next_source"] = reply["content_sha256"].clone();
            return;
        }
        self.data["loaded_ms"] = json!(now());
        self.data["doc_open_ms"] = json!(OPEN.get().copied().map(ms));
        self.data["reused"] = reply["import_reused"].clone();
        self.data["source"] = reply["content_sha256"].clone();
        self.data["warnings"] = json!(reply["warnings"].as_array().map(Vec::len));
    }

    pub fn adopted(&mut self) {
        self.data["adopted_ms"] = json!(now());
        self.stage = Stage::Drawing;
    }

    pub fn frame(&mut self, viewer: &mut Viewer, app: &mut SolveApp, ctx: &Context) {
        if let Some(size) = self.resize.take() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
        }
        if matches!(self.stage, Stage::Closed) {
            return;
        }
        if let Err(error) = self.next(viewer, app, ctx) {
            self.data["errors"] = json!(1);
            self.data["error"] = json!(error.to_string());
            self.stage = Stage::Closed;
        }
        if matches!(self.stage, Stage::Closed) {
            self.data["close_ms"] = json!(now());
            if let Err(error) = fs::write(self.dir.join("metrics.json"), self.data.to_string()) {
                solidcraft_engine::note!("could not write viewer measurements: {error}");
            }
            if self.mode != "native-close" || self.data["errors"] != 0 {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        } else if !matches!(self.stage, Stage::Load | Stage::Checking) {
            ctx.request_repaint();
        }
    }

    fn next(&mut self, viewer: &mut Viewer, app: &mut SolveApp, ctx: &Context) -> Result<()> {
        if !viewer.error.is_empty() {
            return Err(viewer.error.clone().into());
        }
        match &mut self.stage {
            Stage::Checking => {
                if app.session.model.checking_imports() {
                    ctx.request_repaint_after(Duration::from_millis(100));
                } else {
                    self.data["checked_ms"] = json!(now());
                    self.data["issues"] =
                        json!(app.session.model.results.iter().filter_map(|r| r.import_report.as_deref()).map(|r| r.issues.len()).sum::<usize>());
                    self.stage = Stage::Finish;
                }
            }
            Stage::Load if self.mode == "flow" && !self.data["dropped"].is_boolean() => {
                self.data["dropped"] = json!(true);
                viewer.drop_files(app, ctx, [PathBuf::from(std::env::var_os("BOM_BENCH_STEP").ok_or("missing STEP")?)]);
                if viewer.loading.is_none() {
                    return Err("drop failed".into());
                }
            }
            Stage::Load if self.mode == "progress" && self.data["read_meter"].is_null() => {
                if let Some(job) = &viewer.loading
                    && let Some(("converting", done, total)) = job.progress.work()
                    && done < total
                    && let Some(parts) = job.progress.prepared_parts()
                {
                    self.data["read_meter"] = json!([done, total]);
                    self.data["prepared"] = json!(parts);
                    self.stage = Stage::Settle("reading", 1);
                }
            }
            Stage::Load | Stage::Closed => {}
            Stage::Preview(started) => {
                if viewer.recent.preview_ready() {
                    self.data["preview_ms"] = json!(ms(started.elapsed()));
                    viewer.run_row(app, ctx, "open");
                    self.stage = Stage::Settle("recent", 6);
                } else if started.elapsed().as_secs() > 45 {
                    return Err("no recent model preview".into());
                }
            }
            Stage::Picture => {
                if !viewer.saving_picture() {
                    let png = fs::read(self.dir.join("export.png"))?;
                    if app.is_clean()
                        || png.len() < 4096
                        || !png.starts_with(b"\x89PNG\r\n\x1a\n")
                        || self.data["image_dark"] != app.ui.dark
                        || (self.mode == "colours" && !viewer.panel.automatic())
                    {
                        return Err("export lost display settings".into());
                    }
                    self.data["png_bytes"] = json!(png.len());
                    self.stage = Stage::Settle(if self.mode == "scene" { "saved_scene" } else { "after_png" }, 7);
                }
            }
            Stage::Catalog(label, started) => {
                if viewer.loading.is_none() {
                    if app.home.open
                        || !viewer.shown.is_empty()
                        || !viewer.panel.selected().is_empty()
                        || viewer.locating()
                        || self.data["document"] != json!(Arc::as_ptr(&app.session.doc) as usize)
                    {
                        return Err("material change lost model or kept selections".into());
                    }
                    let attached = viewer.source.as_ref().ok_or("missing source")?.bom_sha256.is_some();
                    if attached != (*label == "attached") {
                        return Err("BOM status did not change".into());
                    }
                    if attached && self.data["initial_camera"] != json!(app.cam) {
                        return Err("attaching the BOM moved the camera".into());
                    }
                    self.data[format!("{label}_ready_ms")] = json!(ms(started.elapsed()));
                    self.data[format!("{label}_rows")] = json!(viewer.rows.len());
                    self.stage = Stage::Settle(label, 5);
                }
            }
            Stage::Drawing => {
                if !app.is_loading_parts() {
                    if self.data["switching"] == true {
                        self.data["next_ready_ms"] = json!(now());
                        self.stage = Stage::Settle("switched", 5);
                    } else {
                        self.data["ready_ms"] = json!(now());
                        self.stage = Stage::Settle("first", 2);
                    }
                }
            }
            Stage::Settle("picked", _) if app.viewport.picking_part() => {
                self.data["ray_active"] = json!(true);
            }
            Stage::Settle("detail" | "back_detail" | "rotated" | "saved_scene", _)
                if !viewer.panel.label_progress()? || (viewer.focus.local_inset(&viewer.panel) && !viewer.locator.ready(app, &viewer.panel)) =>
            {
                if let Some(error) = &viewer.locator.error {
                    return Err(error.clone().into());
                }
            }
            Stage::Settle(label, frames) if *frames == 0 => {
                let (tx, rx) = mpsc::channel();
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(ScreenshotCallback::new(move |image| {
                    let _ = tx.send(image);
                })));
                self.stage = Stage::Capture(label, rx);
            }
            Stage::Settle(_, frames) => *frames -= 1,
            Stage::Capture(label, rx) => {
                let image = match rx.try_recv() {
                    Ok(image) => image,
                    Err(mpsc::TryRecvError::Empty) => return Ok(()),
                    Err(error) => return Err(error.into()),
                };
                self.data[format!("{label}_ms")] = json!(now());
                self.data["size"] = json!(image.resolution());
                if let Some(gpu) = app.viewport.gpu {
                    self.data["gpu"] = json!({"depth":format!("{:?}",gpu.depth), "reversed":gpu.reversed_depth(),
                        "samples":gpu.samples,"tess":gpu.tess,"edges":gpu.edges,"oit":gpu.oit});
                }
                let [w, h] = image.resolution();
                if *label == "first" {
                    self.data["checking_at_first"] = json!(app.session.model.checking_imports());
                    self.data["first_camera"] = json!(app.cam);
                    self.data["first_fitted"] = json!(app.fitted(app.cam));
                }
                let png = solidcraft_viewport::png(w, h, image.as_raw().to_vec()).ok_or("PNG encoding failed")?;
                fs::write(self.dir.join(format!("{label}.png")), png)?;
                self.stage = match *label {
                    "home" => Stage::Closed,
                    "reading" => Stage::Load,
                    "frame-0" => Stage::Toggle(1, Instant::now(), 0),
                    "frame-1" => Stage::Toggle(2, Instant::now(), 0),
                    "frame-20" => Stage::Finish,
                    "first" if self.mode == "checked" => {
                        ctx.request_repaint();
                        Stage::Checking
                    }
                    "first" if self.mode == "picture-close" => {
                        let output = self.dir.join("export.png");
                        if output.try_exists()? {
                            return Err("capture destination must be fresh".into());
                        }
                        viewer.start_picture(app, output);
                        if !viewer.saving_picture() {
                            return Err("picture was not queued".into());
                        }
                        Stage::Closed
                    }
                    "first" if self.mode == "catalog" => {
                        snapshot::write(&self.dir.join("assembly.view.json"), &viewer.snapshot(app)?)?;
                        Stage::Finish
                    }
                    "first" if self.mode == "shortcut" => {
                        let view = viewer.snapshot(app)?;
                        if viewer.shown.is_empty() || view.focus.len() != 1 || app.session.visibility.before_isolate.is_none() {
                            return Err("shortcut did not isolate one material".into());
                        }
                        self.data["locations"] = json!(viewer.shown.len());
                        snapshot::write(&self.dir.join("selected.view.json"), &view)?;
                        viewer.run_command(app, "section.z");
                        Stage::Settle("section", 8)
                    }
                    "section" => {
                        if app.session.section.is_empty() {
                            return Err("section was not applied".into());
                        }
                        let output = self.dir.join("export.png");
                        if output.try_exists()? {
                            return Err("capture destination must be fresh".into());
                        }
                        self.data["image_dark"] = json!(app.ui.dark);
                        viewer.start_picture(app, output);
                        Stage::Picture
                    }
                    "first" if self.mode == "recent" => Stage::Preview(Instant::now()),
                    "recent" => Stage::Closed,
                    "first" if self.mode == "scene" => {
                        let path = PathBuf::from(std::env::var_os("BOM_BENCH_VIEW").ok_or("no scene")?);
                        let wanted = snapshot::read(&path)?;
                        viewer.drop_files(app, ctx, [path]);
                        let view = viewer.snapshot(app)?;
                        if view.focus != wanted.focus || view.display != wanted.display {
                            return Err("dropped view changed its display or positions".into());
                        }
                        if std::env::var_os("BOM_BENCH_FIT").is_some() {
                            app.fit_view();
                        }
                        Stage::Settle("detail", 8)
                    }
                    "detail" => {
                        let view = viewer.snapshot(app)?;
                        let display = view.display.as_ref().ok_or("no display")?;
                        if display.references.is_empty() || display.notes.is_empty() || !display.locator || display.rows.is_empty() {
                            return Err("scene requires context, a label, the locator and a colour".into());
                        }
                        snapshot::write(&self.dir.join("detail.view.json"), &view)?;
                        let mut bad = view.clone();
                        bad.display.as_mut().ok_or("no appearance")?.rows[0].title = Some("x".repeat(1025));
                        if viewer.restore_view(app, &bad).is_ok() || viewer.snapshot(app)? != view {
                            return Err("invalid label changed the view".into());
                        }
                        viewer.run_row(app, ctx, "view.compare");
                        app.session.selection =
                            vec![solidcraft_engine::Sel::Occurrence { path: crate::import::path_ids(&display.references[0].id)? }];
                        viewer.context_command(app, "hide-part");
                        let hidden = viewer.snapshot(app)?;
                        if hidden.display.as_ref().is_none_or(|d| d.hidden.is_empty()) {
                            return Err("reference still visible".into());
                        }
                        viewer.restore_view(app, &hidden)?;
                        Stage::Settle("hidden", 7)
                    }
                    "hidden" => {
                        viewer.context_command(app, "restore-hidden");
                        viewer.show_all(app);
                        Stage::Settle("comparison_b", 8)
                    }
                    "comparison_b" => {
                        if !viewer.shown.is_empty() {
                            return Err("whole assembly was not restored".into());
                        }
                        for pressed in [true, false] {
                            self.events.push(egui::Event::Key {
                                key: egui::Key::V,
                                physical_key: None,
                                pressed,
                                repeat: false,
                                modifiers: egui::Modifiers::ALT,
                            });
                        }
                        Stage::Settle("back_detail", 9)
                    }
                    "back_detail" => {
                        let expected = snapshot::read(&self.dir.join("detail.view.json"))?;
                        let shown = viewer.snapshot(app)?;
                        if expected.focus != shown.focus
                            || expected.display != shown.display
                            || expected.camera.target != shown.camera.target
                            || expected.camera.eye.iter().zip(shown.camera.eye).any(|(a, b)| (a - b).abs() > 1e-7)
                        {
                            return Err("view comparison changed the saved detail".into());
                        }
                        viewer.run_row(app, ctx, "view.compare");
                        if !viewer.shown.is_empty() {
                            return Err("second comparison did not restore whole".into());
                        }
                        viewer.run_row(app, ctx, "view.compare");
                        viewer.run_row(app, ctx, "view.end_compare");
                        app.cam.orbit(16., -5.);
                        Stage::Settle("rotated", 9)
                    }
                    "rotated" => {
                        let output = self.dir.join("export.png");
                        if output.try_exists()? {
                            return Err("existing image".into());
                        }
                        self.data["image_dark"] = json!(app.ui.dark);
                        viewer.start_picture(app, output);
                        Stage::Picture
                    }
                    "saved_scene" => {
                        self.data["scene_verified"] = json!(true);
                        Stage::Finish
                    }
                    "first" if self.mode == "colours" => {
                        if let Some(file) = std::env::var_os("BOM_BENCH_VIEW") {
                            viewer.restore_view(app, &snapshot::read(&PathBuf::from(file))?)?;
                        } else {
                            let mut paths = Vec::<String>::new();
                            for row in viewer.rows.iter().filter(|r| r.state.is_settled()) {
                                let Some(path) = row.candidates.iter().find_map(|g| g.occurrences.first()) else { continue };
                                let overlap =
                                    paths.iter().any(|p| p == path || path.starts_with(&format!("{p}/")) || p.starts_with(&format!("{path}/")));
                                if !overlap && viewer.panel.run_part_menu(&viewer.rows, path, &format!("toggle:{}", row.bom_row)).0 {
                                    paths.push(path.clone());
                                    if paths.len() == 3 {
                                        break;
                                    }
                                }
                            }
                            viewer.isolate(app);
                        }
                        Stage::Settle("natural", 12)
                    }
                    "natural" => {
                        if viewer.panel.selected().len() < 2 {
                            return Err("missing combined selection".into());
                        }
                        let saved = viewer.snapshot(app)?;
                        snapshot::write(&self.dir.join("colours.view.json"), &saved)?;
                        viewer.run_command(app, "auto");
                        Stage::Settle("colours", 15)
                    }
                    "colours" => {
                        let saved = snapshot::read(&self.dir.join("colours.view.json"))?;
                        if viewer.panel.coloured_rows() != saved.focus.len() || viewer.snapshot(app)?.focus != saved.focus {
                            return Err("row tint changed selection".into());
                        }
                        self.data["colour_rows"] = json!(viewer.panel.coloured_rows());
                        self.data["image_dark"] = json!(app.ui.dark);
                        let output = self.dir.join("export.png");
                        if output.try_exists()? {
                            return Err("capture destination must be fresh".into());
                        }
                        viewer.start_picture(app, output);
                        Stage::Picture
                    }
                    "after_png" => {
                        viewer.run_command(app, "original");
                        viewer.show_all(app);
                        Stage::Settle("uncoloured", 10)
                    }
                    "uncoloured" => {
                        if viewer.panel.automatic() || !viewer.shown.is_empty() {
                            return Err("stale colours".into());
                        }
                        Stage::Finish
                    }
                    "first" if self.mode == "flow" => {
                        self.data["initial_camera"] = json!(app.cam);
                        self.data["document"] = json!(Arc::as_ptr(&app.session.doc) as usize);
                        self.data["initial_rows"] = json!(viewer.rows.len());
                        let started = Instant::now();
                        viewer.drop_files(app, ctx, [PathBuf::from(std::env::var_os("BOM_BENCH_ATTACH").ok_or("missing BOM")?)]);
                        Stage::Catalog("attached", started)
                    }
                    "attached" => {
                        viewer.run_row(app, ctx, "find");
                        Stage::Settle("focus", 3)
                    }
                    "focus" => {
                        let row = viewer
                            .rows
                            .iter()
                            .filter(|r| r.state.is_settled())
                            .find(|r| !r.part_no.is_empty() && super::Panel::new(true).select_exact(&viewer.rows, &r.part_no))
                            .ok_or("missing exact search")?;
                        self.data["query_row"] = json!(row.bom_row);
                        self.events.push(egui::Event::Text(row.part_no.clone()));
                        Stage::Settle("searched", 3)
                    }
                    "searched" => {
                        for pressed in [true, false] {
                            self.events.push(egui::Event::Key {
                                key: egui::Key::Enter,
                                physical_key: None,
                                pressed,
                                repeat: false,
                                modifiers: egui::Modifiers::NONE,
                            });
                        }
                        Stage::Settle("entered", 6)
                    }
                    "entered" => {
                        let row = viewer.panel.selected().keys().next().ok_or("Enter did not select")?;
                        if viewer.panel.selected().len() != 1 || self.data["query_row"] != json!(row) || viewer.shown.is_empty() {
                            return Err("Enter selected an unexpected row".into());
                        }
                        let started = Instant::now();
                        viewer.run_row(app, ctx, "bom.detach");
                        Stage::Catalog("detached", started)
                    }
                    "detached" => {
                        if self.data["detached_rows"] != self.data["initial_rows"] {
                            return Err("part list mismatch".into());
                        }
                        if let Some(next) = std::env::var_os("BOM_BENCH_NEXT") {
                            self.data["switching"] = json!(true);
                            viewer.drop_files(app, ctx, [PathBuf::from(next)]);
                            Stage::Load
                        } else {
                            Stage::Finish
                        }
                    }
                    "switched" => {
                        if viewer.source.as_ref().ok_or("no source")?.bom_sha256.is_some()
                            || !viewer.shown.is_empty()
                            || self.data["source"] == self.data["next_source"]
                            || self.data["document"] == json!(Arc::as_ptr(&app.session.doc) as usize)
                        {
                            return Err("second assembly reused stale state".into());
                        }
                        Stage::Finish
                    }
                    "first" if self.mode == "pick" => {
                        let rect = app.viewport.rect.ok_or("no viewport")?;
                        let pos = egui::pos2(rect.center().x + rect.width() * 0.08, rect.center().y);
                        self.data["target"] = json!([pos.x, pos.y]);
                        self.events.push(egui::Event::PointerMoved(pos));
                        Stage::Settle("hover", 4)
                    }
                    "hover" => {
                        self.data["pick_start_ms"] = json!(now());
                        let pos = egui::pos2(self.data["target"][0].as_f64().unwrap() as f32, self.data["target"][1].as_f64().unwrap() as f32);
                        for pressed in [true, false] {
                            self.events.push(egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: egui::Modifiers::NONE,
                            });
                        }
                        Stage::Settle("picked", 6)
                    }
                    "picked" => {
                        self.data["pick_complete_ms"] = json!(now());
                        let picked = super::picked(app).ok_or("no placement clicked")?;
                        self.data["picked"] = json!(picked.path);
                        viewer.run_row(app, ctx, "view.locate");
                        Stage::Settle("located", 6)
                    }
                    "located" => {
                        if !viewer.locating() {
                            return Err("picked placement not located".into());
                        }
                        viewer.run_row(app, ctx, "view.return");
                        Stage::Settle("back", 5)
                    }
                    "first" if self.mode == "views" => {
                        let row = viewer
                            .rows
                            .iter()
                            .filter(|r| r.state.is_settled())
                            .find(|r| r.candidates.iter().map(|g| g.occurrences.len()).sum::<usize>() == 4)
                            .ok_or("no matched row with four placements")?;
                        let path = row.candidates.iter().find_map(|g| g.occurrences.first()).ok_or("no placement")?.clone();
                        self.chosen = Some((row.bom_row, path.clone()));
                        if !viewer.panel.run_part_menu(&viewer.rows, &path, &format!("kind:{}", row.bom_row)).0 {
                            return Err("could not select group".into());
                        }
                        viewer.isolate(app);
                        Stage::Settle("group", 6)
                    }
                    "group" => {
                        let view = viewer.snapshot(app)?;
                        if viewer.shown.len() != 4 {
                            return Err("incomplete group".into());
                        }
                        snapshot::write(&self.dir.join("group.view.json"), &view)?;
                        viewer.run_row(app, ctx, "view.locate");
                        Stage::Settle("position1", 5)
                    }
                    "position1" => {
                        if !viewer.locating() || viewer.shown.len() != 4 {
                            return Err("location changed selection".into());
                        }
                        self.data["located"] = json!(app.cam);
                        viewer.step_position(app, true);
                        Stage::Settle("position2", 5)
                    }
                    "position2" => {
                        if self.data["located"] == json!(app.cam) || viewer.shown.len() != 4 {
                            return Err("next position did not move".into());
                        }
                        viewer.run_row(app, ctx, "view.return");
                        if viewer.snapshot(app)? != snapshot::read(&self.dir.join("group.view.json"))? {
                            return Err("return lost the previous camera or group".into());
                        }
                        viewer.run_row(app, ctx, "view.locate");
                        viewer.only_position(app);
                        Stage::Settle("partial", 5)
                    }
                    "partial" => {
                        if viewer.shown.len() != 1 {
                            return Err("partial view widened".into());
                        }
                        let view = viewer.snapshot(app)?;
                        snapshot::write(&self.dir.join("one.view.json"), &view)?;
                        let group = snapshot::read(&self.dir.join("group.view.json"))?;
                        for (i, placement) in group.focus[0].occurrences.iter().enumerate() {
                            let mut single = view.clone();
                            single.focus[0].occurrences = vec![placement.clone()];
                            viewer.restore_view(app, &single)?;
                            app.fit_view();
                            snapshot::write(&self.dir.join(format!("part-{i}.view.json")), &viewer.snapshot(app)?)?;
                        }
                        viewer.restore_view(app, &view)?;
                        viewer.show_all(app);
                        app.cam.orbit(80., 10.);
                        Stage::Settle("whole", 6)
                    }
                    "whole" => {
                        let mut bad = snapshot::read(&self.dir.join("one.view.json"))?;
                        bad.step_sha256.clear();
                        let whole = app.cam;
                        if viewer.restore_view(app, &bad).is_ok() || !viewer.shown.is_empty() || app.cam != whole {
                            return Err("mismatched source changed view".into());
                        }
                        viewer.restore_view(app, &snapshot::read(&self.dir.join("one.view.json"))?)?;
                        Stage::Settle("restored", 6)
                    }
                    "restored" => {
                        let saved = snapshot::read(&self.dir.join("one.view.json"))?;
                        let current = viewer.snapshot(app)?;
                        if saved.focus != current.focus
                            || saved.display != current.display
                            || saved.viewport != current.viewport
                            || saved.camera.eye.iter().zip(current.camera.eye).any(|(a, b)| (a - b).abs() > 1e-7)
                            || saved.camera.up.iter().zip(current.camera.up).any(|(a, b)| (a - b).abs() > 1e-7)
                        {
                            return Err("restore mismatch".into());
                        }
                        self.data["restored_count"] = json!(viewer.shown.len());
                        viewer.run_command(app, "perspective");
                        Stage::Settle("perspective", 25)
                    }
                    "perspective" => {
                        if !app.perspective_view() {
                            return Err("perspective command failed".into());
                        }
                        viewer.run_command(app, "parallel");
                        if app.perspective_view() {
                            return Err("orthographic command failed".into());
                        }
                        let row = viewer
                            .rows
                            .iter()
                            .find(|r| r.state == sop_model::BomMatchState::NeedsReview && !r.candidates.is_empty())
                            .ok_or("no review row")?;
                        let path = row.candidates.iter().find_map(|g| g.occurrences.first()).ok_or("missing review path")?;
                        if !viewer.panel.run_part_menu(&viewer.rows, path, &format!("only:{}", row.bom_row)).0 {
                            return Err("review selection failed".into());
                        }
                        viewer.isolate(app);
                        viewer.run_command(app, "clean");
                        Stage::Settle("review", 6)
                    }
                    "review" => {
                        if !app.is_clean() || viewer.panel.warnings(&viewer.rows).is_empty() {
                            return Err("missing review notice".into());
                        }
                        snapshot::write(&self.dir.join("review.view.json"), &viewer.snapshot(app)?)?;
                        self.data["views_verified"] = json!(true);
                        Stage::Finish
                    }
                    "first" if matches!(self.mode.as_str(), "full" | "close" | "native-close") => {
                        self.data["camera_start"] = json!(app.cam);
                        Stage::Orbit(0, Instant::now())
                    }
                    "orbit" if !viewer.rows.is_empty() => {
                        self.data["camera_end"] = json!(app.cam);
                        let row = viewer
                            .rows
                            .iter()
                            .filter(|row| row.candidates.iter().any(|c| !c.occurrences.is_empty()))
                            .min_by_key(|row| {
                                (
                                    row.state != sop_model::BomMatchState::Matched,
                                    row.candidates.iter().map(|c| c.occurrences.len()).sum::<usize>().abs_diff(4),
                                )
                            })
                            .ok_or("no selectable placement")?;
                        let path = row.candidates.iter().find_map(|c| c.occurrences.first()).ok_or("missing path")?;
                        self.chosen = Some((row.bom_row, path.clone()));
                        Stage::Toggle(0, Instant::now(), 0)
                    }
                    _ => Stage::Finish,
                };
            }
            Stage::Orbit(index, time) => {
                if *index > 12 {
                    self.orbit.push(ms(time.elapsed()));
                }
                *time = Instant::now();
                if *index == 108 {
                    self.stage = Stage::Settle("orbit", 2);
                } else {
                    app.cam.orbit(2.0, 0.25);
                    *index += 1;
                }
            }
            Stage::Toggle(index, time, frames) => {
                if *frames > 0 {
                    *frames -= 1;
                    return Ok(());
                }
                if self.toggles.len() < *index {
                    self.toggles.push(ms(time.elapsed()));
                    let step = *index - 1;
                    if self.mode == "close" {
                        let visible = app.session.world_state()?.bodies.iter().filter(|b| app.session.body_visible(&b.name)).count();
                        self.data[format!("places_{step}")] = json!(viewer.shown.len());
                        self.data[format!("visible_{step}")] = json!(visible);
                        if matches!(step, 0 | 1 | 20) {
                            if step == 20 {
                                self.data["shown"] = json!(viewer.shown);
                                self.data["visible"] = json!(visible);
                            }
                            let label = match step {
                                0 => "frame-0",
                                1 => "frame-1",
                                _ => "frame-20",
                            };
                            self.stage = Stage::Settle(label, 1);
                            return Ok(());
                        }
                    }
                }
                if *index == 21 {
                    self.data["shown"] = json!(viewer.shown);
                    self.data["visible"] = json!(app.session.world_state()?.bodies.iter().filter(|b| app.session.body_visible(&b.name)).count());
                    self.stage = Stage::Settle("selected", 3);
                    return Ok(());
                }
                *time = Instant::now();
                if index.is_multiple_of(2) {
                    let (key, path) = self.chosen.as_ref().ok_or("no row")?;
                    if !viewer.panel.run_part_menu(&viewer.rows, path, &format!("kind:{key}")).0 {
                        return Err("selection did not change".into());
                    }
                    viewer.isolate(app);
                } else {
                    viewer.show_all(app);
                }
                if viewer.shown.is_empty() == index.is_multiple_of(2) {
                    return Err("isolation did not change".into());
                }
                *index += 1;
                if *index == 21 && self.mode == "native-close" {
                    // The host probe posts WM_CLOSE at the final action. No screenshot or mesh walk first.
                    self.data["orbit_intervals_ms"] = json!(self.orbit);
                    self.data["toggle_intervals_ms"] = json!(self.toggles);
                    self.data["rows"] = json!(viewer.rows.len());
                    self.data["places_20"] = json!(viewer.shown.len());
                    self.data["isolation_actions"] = json!(*index);
                    self.stage = Stage::Closed;
                    return Ok(());
                }
                *frames = 1;
            }
            Stage::Finish => {
                self.data["orbit_intervals_ms"] = json!(self.orbit);
                self.data["toggle_intervals_ms"] = json!(self.toggles);
                self.data["occurrences"] = json!(app.session.doc.occurrences.len());
                self.data["rows"] = json!(viewer.rows.len());
                if profile::enabled() && self.mode != "profile-close" {
                    write_profile(&self.dir)?;
                }
                let state = app.session.world_state()?;
                if matches!(self.mode.as_str(), "views" | "catalog") {
                    let source = viewer.source.as_ref().ok_or("no assembly")?;
                    fs::write(self.dir.join("placements.json"), serde_json::to_vec(source.assembly.placements())?)?;
                }
                if std::env::var_os("BOM_BENCH_BUFFERS").is_some() {
                    self.data["reference_buffers"] = json!(mesh_digest(&state)?);
                }
                let mut total = 0;
                let mut bodies = Vec::new();
                for body in &state.bodies {
                    let (mesh, transform) = body.try_mesh_in_place().map_err(|e| e.to_string())?;
                    total += mesh.triangles.len();
                    let mut geometry = json!([body.name, transform, mesh.triangles.len(), mesh.positions.len()]);
                    if std::env::var_os("BOM_BENCH_EXACT").is_some() {
                        geometry = json!([geometry, body.measure().map_err(|e| e.to_string())?]);
                    }
                    bodies.push(geometry);
                }
                if total == 0 || bodies.is_empty() {
                    return Err("no geometry".into());
                }
                self.data["triangles"] = json!(total);
                self.data["bodies"] = json!(bodies.len());
                if let Some(object) = self.data.as_object_mut() {
                    object.remove("document");
                }
                fs::write(self.dir.join("work.json"), serde_json::to_vec(&(bodies, &viewer.rows))?)?;
                self.stage = Stage::Closed;
            }
        }
        Ok(())
    }
}

fn mesh_digest(state: &solidcraft_engine::doc::ModelState) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut seen = std::collections::HashSet::new();
    for body in &state.bodies {
        if !seen.insert(body.definition_solid_id()) {
            continue;
        }
        let mesh = body.try_mesh_in_place().map_err(|e| e.to_string())?.0;
        for points in [&mesh.positions, &mesh.normals] {
            hash.update((points.len() as u64).to_le_bytes());
            for p in points {
                for val in [p.x, p.y, p.z] {
                    hash.update(val.to_le_bytes());
                }
            }
        }
        hash.update((mesh.triangles.len() as u64).to_le_bytes());
        for (t, id) in mesh.triangle_indices().iter().zip(&mesh.tri_face) {
            for j in t {
                hash.update(j.to_le_bytes());
            }
            hash.update(id.to_le_bytes());
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}
