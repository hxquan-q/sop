//! In a native assembly viewer only a placed B-rep can answer a click. Hover is display feedback.
use std::collections::{HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use egui::{Context, Pos2};
use solidcraft_engine::doc::{Document, ModelState, progress, world_body_paths};
use solidcraft_engine::geom::prelude::*;
use solidcraft_engine::{SectionPlane, Sel};

use super::{Proj, SolveApp, Vec3, ViewportState};
use crate::starting::{Poll, Worker};

#[derive(Clone, Copy)]
pub(super) enum Action {
    Select { add: bool, toggle: bool, pen: bool },
    Menu,
}

struct Click {
    at: Pos2,
    action: Action,
    ray: (Vec3, Vec3),
}

impl Click {
    fn cycles(&self, app: &SolveApp) -> bool {
        matches!(self.action, Action::Select { add: false, pen: false, .. }) && crate::select_other::repeats_click(app, self.at)
    }
}

#[derive(Clone, PartialEq)]
struct View {
    key: u64,
    section: Vec<SectionPlane>,
}

impl View {
    fn of(app: &SolveApp, ctx: &Context, proj: &Proj) -> Self {
        let mut h = DefaultHasher::new();
        // A selection redraws the view and advances revision, including our own preceding click.
        app.session.uid.hash(&mut h);
        app.session.model_revision().hash(&mut h);
        ctx.viewport_id().hash(&mut h);
        app.viewport.tile.hash(&mut h);
        app.viewport.compass_view.unwrap_or_else(|| app.docs.views.active().id).hash(&mut h);
        crate::sketch_display::projection_key(proj, app.viewport.pixels_per_point()).hash(&mut h);
        let v = &app.session.visibility;
        v.hidden_bodies.hash(&mut h);
        v.hidden_occurrences.hash(&mut h);
        v.hidden_folders.hash(&mut h);
        v.disabled_occurrences.hash(&mut h);
        super::display_opacity_key(app).hash(&mut h);
        v.before_isolate.as_ref().map(|b| &b.shown_bodies).hash(&mut h);
        app.preferences.isolate_others.hash(&mut h);
        app.preferences.isolate_others_pick.hash(&mut h);
        app.dialog.as_ref().map(|d| &d.edit_source_bodies).hash(&mut h);
        Self { key: h.finish(), section: super::section_planes(app) }
    }
}

#[derive(Default)]
struct Answer {
    parts: Vec<Sel>,
    warnings: Vec<String>,
}

pub(super) struct Pending {
    worker: Worker<Option<Answer>>,
    pub(super) progress: Arc<progress::Progress>,
    view: View,
    click: Click,
    queue: VecDeque<Click>,
}

impl Pending {
    fn cancel(&mut self) {
        self.progress.cancel();
        self.queue.clear();
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.progress.cancel();
    }
}

impl ViewportState {
    pub fn picking_part(&self) -> bool {
        self.part_pick.as_ref().is_some_and(|job| !job.progress.is_cancelled() || !job.queue.is_empty())
    }

    pub fn cancel_part_pick(&mut self) {
        if let Some(job) = &mut self.part_pick {
            job.cancel();
        }
    }
}

pub(super) fn request(app: &mut SolveApp, ctx: &Context, proj: &Proj, at: Pos2, action: Action) {
    app.viewer_menu = None;
    crate::ui_kit::Menu::dismiss(ctx, egui::Id::unique("part-menu"));
    if app.is_loading_parts() {
        app.set_status(app.tr_by_id("operations.meshing").to_owned(), false);
        return;
    }
    let click = Click { at, action, ray: proj.ray(at) };
    let view = View::of(app, ctx, proj);
    app.viewport.select_other.part_view_key = view.key;
    if let Some(job) = &mut app.viewport.part_pick {
        // A stopped kernel call may still be winding down. Keep one worker per viewport.
        if job.view != view {
            job.cancel();
            job.view = view;
        }
        job.queue.push_back(click);
        ctx.request_repaint();
        return;
    }
    start(app, ctx, view, click, VecDeque::new());
}

fn start(app: &mut SolveApp, ctx: &Context, view: View, click: Click, queue: VecDeque<Click>) {
    // The displayed list can be in meshing order. Placement paths follow the session world's order,
    // including when an exploded view moves the bodies and the Browser has no cached paths.
    let world = match app.session.world_state() {
        Ok(world) => world,
        Err(error) => return app.set_status(error.to_string(), true),
    };
    let shown: Vec<_> = {
        let disabled = app.session.disabled_bodies();
        let visible = app.session.body_visibility();
        world
            .bodies
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                if b.body.is_mesh() || super::frame_ghosted(app, b) || super::weld_ghost(app, &b.name) {
                    return false;
                }
                let shown = visible(&b.name);
                let drawn = (shown || app.edits_source(&b.name)) && app.display_opacity(&b.name) > 0.0;
                let ghost = super::isolate_ghost_when(app, &b.name, || !shown);
                (drawn || (app.preferences.isolate_others_pick && ghost.is_some()))
                    && (ghost != Some(solidcraft_engine::schema::view_navigation::IsolateShow::Wireframe) || b.mesh_in_place().0.edges.is_empty())
            })
            .map(|(i, b)| (i, disabled.contains(&b.name)))
            .collect()
    };
    let doc = app.session.doc.clone();
    let model = app.session.model.state();
    let section = view.section.clone();
    let ray = click.ray;
    let cycle = click.cycles(app);
    let progress = Arc::new(progress::Progress::default());
    let watching = progress.clone();
    let work = move || progress::watch(watching, || cast(&world, &doc, &model, &shown, &section, ray, cycle));
    match Worker::spawn("viewer ray", ctx.clone(), work) {
        Ok(worker) => app.viewport.part_pick = Some(Box::new(Pending { worker, progress, view, click, queue })),
        Err(error) => app.set_status(error.to_string(), true),
    }
    ctx.request_repaint();
}

fn cut_away(body: &solidcraft_engine::doc::ModelBody, planes: &[SectionPlane]) -> bool {
    if planes.is_empty() {
        return false;
    }
    let Ok((bounds, _)) = body.body.conservative_bounds() else { return false };
    // If even the corner furthest into the kept half-space is out, the whole body is out.
    !bounds.is_empty()
        && planes.iter().any(|plane| {
            let n = plane.normal;
            let (a, b) = (bounds.min, bounds.max);
            let p = Vec3::new(if n.x >= 0.0 { a.x } else { b.x }, if n.y >= 0.0 { a.y } else { b.y }, if n.z >= 0.0 { a.z } else { b.z });
            n.dot(p - plane.origin).is_finite() && !solidcraft_engine::point_cloud_pick::section_keeps(std::slice::from_ref(plane), p)
        })
}

fn cast(
    world: &ModelState,
    doc: &Document,
    model: &ModelState,
    shown: &[(usize, bool)],
    section: &[SectionPlane],
    (o, d): (Vec3, Vec3),
    cycle: bool,
) -> Option<Answer> {
    let _span = solidcraft_engine::profile::span("desktop", "viewer.exact_pick");
    let nearest = !cycle && section.is_empty() && !shown.iter().any(|&(_, disabled)| disabled);
    let mut hits = Vec::new();
    let mut unresolved_disabled = false;
    let mut result = Answer::default();
    // One distance order lets a near hit cull the rest of the assembly. When cycling or
    // cutting we need all crossings, so keep those intermediate lists bounded.
    let batch_size = if nearest { shown.len().max(1) } else { 1024 };
    for batch in shown.chunks(batch_size) {
        if progress::cancelled() {
            return None;
        }
        let bodies: Vec<_> = batch.iter().map(|&(i, _)| &world.bodies[i].body).collect();
        let fire = || {
            #[cfg(feature = "solidcore")]
            if nearest {
                return solidcraft_engine::kernel::fire_selection_ray(&bodies, (o, d));
            }
            solidcraft_engine::kernel::fire_rays_at(&bodies, &[(o, d)], nearest).pop().unwrap_or_default()
        };
        for answer in fire() {
            if progress::cancelled() {
                return None;
            }
            let (i, disabled) = batch[answer.body];
            let body = &world.bodies[i];
            let depth = match answer.hit {
                Ok(hit) => solidcraft_engine::cmd::placement_hit(body, o, d, &hit, section).map(|kept| kept.map(|(_, t)| t)),
                Err(_) if cut_away(body, section) => continue,
                Err(error) if !body.body.takes_exact_queries() => {
                    result.warnings.push(format!("{}: {error}", body.name));
                    continue;
                }
                // A pole or apex can have an exact crossing but no outward normal. A raw
                // crossing alone cannot tell us what a section kept.
                Err(error) if section.is_empty() => match solidcraft_engine::kept_body_depth(body, o, d, section) {
                    Ok(None) => Err(error.to_string()),
                    depth => depth,
                },
                Err(error) => Err(error.to_string()),
            };
            match depth {
                Ok(Some(t)) => hits.push((disabled, t, i)),
                Ok(None) => {}
                Err(error) => {
                    result.warnings.push(format!("{}: {error}", body.name));
                    if !disabled {
                        return Some(result);
                    }
                    unresolved_disabled = true;
                }
            }
        }
    }
    if progress::cancelled() {
        return None;
    }
    if hits.is_empty() {
        return Some(result);
    }
    hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let paths = world_body_paths(doc, model);
    let mut seen = HashSet::new();
    for (disabled, _, i) in hits {
        if disabled && unresolved_disabled {
            break;
        }
        let path = &paths[i];
        if path.is_empty() {
            result.parts.push(Sel::Body { name: world.bodies[i].name.clone() });
        } else if seen.insert(path) {
            result.parts.push(Sel::Occurrence { path: path.clone() });
        }
        if !cycle {
            break;
        }
    }
    Some(result)
}

pub(super) fn poll(app: &mut SolveApp, ctx: &Context, proj: &Proj, pick_part: bool) {
    let Some(mut job) = app.viewport.part_pick.take() else { return };
    if !pick_part || app.is_loading_parts() || ctx.input(|i| i.key_pressed(egui::Key::Escape)) || job.view != View::of(app, ctx, proj) {
        job.cancel();
    }
    match job.worker.poll() {
        Poll::Running => {
            ctx.request_repaint_after(Duration::from_millis(60));
            app.viewport.part_pick = Some(job);
            return;
        }
        _ if job.progress.is_cancelled() => {}
        Poll::Failed => app.set_status(app.tr_by_id("forms.face_pick.worker_stopped").to_owned(), true),
        Poll::Done(Some(answer)) => {
            if !answer.parts.is_empty() || answer.warnings.is_empty() {
                let open_menu = job.queue.is_empty() && !ctx.input(|i| i.pointer.any_down());
                commit(app, &job.click, answer.parts, open_menu);
            }
            if !answer.warnings.is_empty() {
                app.set_status(answer.warnings.join("\n"), true);
            }
        }
        Poll::Done(None) => {}
    }
    // Decide whether this is a repeat only after its predecessor has changed the selection.
    if let Some(next) = job.queue.pop_front() {
        start(app, ctx, job.view.clone(), next, std::mem::take(&mut job.queue));
    }
    ctx.request_repaint();
}

fn commit(app: &mut SolveApp, click: &Click, parts: Vec<Sel>, open_menu: bool) {
    if click.cycles(app) && crate::select_other::cycle_parts(app, &parts) {
        return;
    }
    let sel = parts.into_iter().next();
    match click.action {
        Action::Menu => {
            if let Some(part) = sel {
                super::select(app, Some(part), false, false);
                if open_menu {
                    app.viewer_menu = Some(click.at);
                }
            }
            crate::select_other::note_click(app, click.at, None);
        }
        Action::Select { add, toggle, pen } => {
            let (add, toggle) = if pen { (sel.is_some(), true) } else { (add, toggle) };
            super::select(app, sel.clone(), add, toggle);
            crate::select_other::note_click(app, click.at, if add || pen { None } else { sel });
        }
    }
}

#[cfg(all(test, feature = "solidcore"))]
#[test]
fn viewer_picks_a_cone_apex_before_the_box_behind_it() {
    use serde_json::json;

    let mut s = solidcraft_engine_app::session();
    s.execute("solid.box", &json!({"corner": [-5, -5, -10], "length": 10, "width": 10, "height": 5, "body_name": "Back"})).unwrap();
    s.execute("solid.cone", &json!({"radius": 5, "height": 10, "operation": "new", "body_name": "Tip"})).unwrap();
    let world = s.world_state().unwrap();
    let ray = (Vec3::new(0.0, 0.0, 20.0), -Vec3::Z);
    let pick = |cycle, disabled| {
        let shown: Vec<_> = world.bodies.iter().enumerate().map(|(i, b)| (i, disabled && b.name == "Tip")).collect();
        cast(&world, &s.doc, &s.model.state(), &shown, &[], ray, cycle).unwrap()
    };
    let tip = Sel::Body { name: "Tip".into() };
    let back = Sel::Body { name: "Back".into() };
    let first = pick(false, false);
    assert!(first.warnings.is_empty(), "{:?}", first.warnings);
    assert_eq!(first.parts, [tip.clone()]);
    assert_eq!(pick(true, false).parts, [tip, back.clone()]);
    assert_eq!(pick(false, true).parts, [back.clone()]);
    let section = [SectionPlane { id: 1, normal: Vec3::Z, origin: -Vec3::Z }];
    let shown: Vec<_> = (0..world.bodies.len()).map(|i| (i, false)).collect();
    let clipped = cast(&world, &s.doc, &s.model.state(), &shown, &section, ray, false).unwrap();
    assert!(clipped.warnings.is_empty(), "{:?}", clipped.warnings);
    assert_eq!(clipped.parts, [back]);
}
