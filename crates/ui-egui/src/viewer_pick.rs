//! In a native assembly viewer only a placed B-rep can answer a click. Hover is display feedback.
use std::collections::{HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use egui::{Context, Pos2};
use solidcraft_engine::doc::{Document, ModelBody, ModelState, apply_point, is_identity, progress, world_body_paths};
use solidcraft_engine::geom::prelude::*;
use solidcraft_engine::{SectionPlane, Sel};

use super::{Proj, SolveApp, Vec3, ViewportState};
use crate::selection::BoxSel;
use crate::starting::{Poll, Worker};

#[derive(Clone, Copy)]
pub(super) enum Action {
    Select { add: bool, toggle: bool, pen: bool, switch: bool },
    Double,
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
        app.viewer_explode_factor().to_bits().hash(&mut h);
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
    faces: Vec<Option<Sel>>,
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
        self.viewer_interaction.double_click = None;
        if let Some(job) = &mut self.part_pick {
            job.cancel();
        }
    }
}

/// Reuse the display pick (which already waits for the spatial index). Tiny cursor
/// movements share one sample for 60 ms. Clicks never use this screen-space sample.
pub(super) fn hover_sample(app: &mut SolveApp, ctx: &Context, pointer: Option<Pos2>) -> Option<Pos2> {
    let blocked = app.home.open
        || app.viewer_menu.is_some()
        || app.viewport.context_menu.is_some()
        || app.viewport.viewer_box_mode
        || app.viewport.boxsel.is_some()
        || app.viewport.picking_part()
        || app.is_loading_parts()
        || crate::ui_kit::Menu::any_open(ctx)
        || ctx.dragged_id().is_some()
        || ctx.input(|i| !i.focused || i.pointer.any_down() || i.pointer.any_released() || i.pointer.hover_pos().is_none());
    let large = app.session.doc.occurrences.len() >= 512 || app.session.model.state().bodies.len() >= 512;
    let feedback = &mut app.viewport.viewer_interaction;
    let Some(at) = pointer.filter(|_| !blocked) else {
        feedback.hover = None;
        feedback.hover_sample = None;
        return None;
    };
    let now = ctx.input(|i| i.time);
    if let Some((last, when)) = feedback.hover_sample {
        let since = now - when;
        if at == last {
            return Some(last);
        }
        let nearby = at.distance_sq(last) <= 9.0;
        if (large || nearby) && (0.0..0.060).contains(&since) {
            ctx.request_repaint_after(Duration::from_secs_f64(0.060 - since));
            // Don't carry the name of a distant part across the model.
            return nearby.then_some(last);
        }
    }
    feedback.hover_sample = Some((at, now));
    Some(at)
}

pub(super) fn hovered(app: &mut SolveApp, at: Option<Pos2>, hit: Option<&super::Hit>) {
    let Some((screen_pos, body)) = at.zip(hit.and_then(crate::select_other::body_of)) else {
        app.viewport.viewer_interaction.hover = None;
        return;
    };
    let occurrence_path = app.viewer_body_path(body);
    if let Some(old) = &mut app.viewport.viewer_interaction.hover
        && old.body_name.as_deref() == Some(body)
        && old.occurrence_path == occurrence_path
    {
        old.screen_pos = screen_pos;
        return;
    }
    let display_name = occurrence_path
        .as_deref()
        .and_then(|p| p.last())
        .and_then(|leaf| app.session.doc.occurrences.iter().find(|o| o.id == *leaf))
        .map(|o| o.name.as_str())
        .filter(|n| !n.is_empty())
        .unwrap_or(body)
        .to_owned();
    app.viewport.viewer_interaction.hover =
        Some(crate::viewer::ViewerHover { occurrence_path, body_name: Some(body.to_owned()), display_name, screen_pos });
}

pub(super) fn request(app: &mut SolveApp, ctx: &Context, proj: &Proj, at: Pos2, action: Action) {
    app.viewer_menu = None;
    app.viewport.viewer_interaction.hover = None;
    if matches!(action, Action::Double) {
        app.viewport.viewer_interaction.double_click = None;
    }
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
            // A cap keeps the first face index and changes the depth. A
            // different index identifies a real face beyond the removed layer.
            let mut face = None;
            let depth = match answer.hit {
                Ok(hit) => solidcraft_engine::cmd::placement_hit(body, o, d, &hit, section).map(|kept| {
                    kept.map(|(index, t)| {
                        if index != hit.face {
                            face = Some((index, o + d * t));
                        } else if t == hit.depth {
                            face = Some((index, hit.point));
                        }
                        t
                    })
                }),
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
                Ok(Some(t)) => hits.push((disabled, t, i, face)),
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
    for (disabled, _, i, face) in hits {
        if disabled && unresolved_disabled {
            break;
        }
        let path = &paths[i];
        if !path.is_empty() && !seen.insert(path) {
            continue;
        }
        result.parts.push(if path.is_empty() { Sel::Body { name: world.bodies[i].name.clone() } } else { Sel::Occurrence { path: path.clone() } });
        result.faces.push(face.map(|(index, point)| Sel::Face { body: world.bodies[i].name.clone(), index, point }));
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
                commit(app, &job.click, answer.parts, answer.faces, open_menu);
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

fn commit(app: &mut SolveApp, click: &Click, parts: Vec<Sel>, faces: Vec<Option<Sel>>, open_menu: bool) {
    if click.cycles(app) && crate::select_other::cycle_parts(app, &parts) {
        app.viewport.viewer_interaction.picked_face = parts
            .into_iter()
            .zip(faces)
            .find_map(|(part, face)| (app.session.selection.as_slice() == std::slice::from_ref(&part)).then_some(part).zip(face));
        return;
    }
    let sel = parts.into_iter().next();
    app.viewport.viewer_interaction.picked_face = sel.clone().zip(faces.into_iter().next().flatten());
    match click.action {
        Action::Double => {
            super::select(app, sel.clone(), false, false);
            crate::select_other::note_click(app, click.at, None);
            app.viewport.viewer_interaction.double_click = sel;
        }
        Action::Menu => {
            if let Some(part) = sel {
                super::select(app, Some(part), false, false);
                if open_menu {
                    app.viewer_menu = Some(click.at);
                }
            }
            crate::select_other::note_click(app, click.at, None);
        }
        Action::Select { add, toggle, pen, switch } => {
            let (add, toggle) = if pen { (sel.is_some(), true) } else { (add, toggle) };
            super::select(app, sel.clone(), add, toggle);
            // Only the toggle binding (Ctrl by default) adds or removes a part in the viewer's combo.
            if app.viewer.is_some() && switch && !pen {
                app.viewer_toggle = sel.clone();
            }
            crate::select_other::note_click(app, click.at, if add || pen { None } else { sel });
        }
    }
}

fn body_matches_box(body: &ModelBody, proj: &Proj, bx: &BoxSel, section: &[SectionPlane]) -> bool {
    let (mesh, place) = body.mesh_in_place();
    let moved = !is_identity(&place);
    let world_of = |point: Vec3| if moved { apply_point(&place, point) } else { point };
    let kept = |point: Vec3| section.is_empty() || solidcraft_engine::point_cloud_pick::section_keeps(section, point);
    if !mesh.edges.is_empty() {
        let mut any_kept = false;
        let mut screen = Vec::new();
        for edge in &mesh.edges {
            screen.clear();
            for &vertex in edge {
                let point = world_of(vertex);
                if !kept(point) {
                    if bx.crossing && !screen.is_empty() && bx.takes(&screen) {
                        return true;
                    }
                    screen.clear();
                    continue;
                }
                any_kept = true;
                match proj.to_screen(point) {
                    Some(at) => screen.push(at),
                    None if !bx.crossing => return false,
                    None => {
                        if !screen.is_empty() && bx.takes(&screen) {
                            return true;
                        }
                        screen.clear();
                    }
                }
            }
            if !screen.is_empty() {
                if bx.crossing {
                    if bx.takes(&screen) {
                        return true;
                    }
                } else if !bx.takes(&screen) {
                    return false;
                }
            }
        }
        return !bx.crossing && any_kept;
    }
    let mut any_kept = false;
    for &vertex in &mesh.positions {
        let point = world_of(vertex);
        if !kept(point) {
            continue;
        }
        any_kept = true;
        match proj.to_screen(point) {
            Some(at) if bx.crossing && bx.rect.contains(at) => return true,
            Some(at) if !bx.crossing && !bx.rect.contains(at) => return false,
            None if !bx.crossing => return false,
            _ => {}
        }
    }
    !bx.crossing && any_kept
}

pub(super) fn box_pick(app: &mut SolveApp, proj: &Proj, bx: BoxSel) {
    app.viewport.cancel_part_pick();
    if bx.rect.width() < 4.0 && bx.rect.height() < 4.0 {
        return;
    }
    let world = crate::open_meshing::session_world(&app.session);
    let section = super::section_planes(app);
    let boxes = super::body_bounds(app, &world);
    let paths = world_body_paths(&app.session.doc, &app.session.model.state());
    let mut seen = HashSet::new();
    let mut rejected = HashSet::new();
    let mut picked = Vec::new();
    for (index, body) in world.bodies.iter().enumerate() {
        let Some(path) = paths.get(index) else { continue };
        if path.is_empty() || (bx.crossing && seen.contains(path)) || (!bx.crossing && rejected.contains(path)) {
            continue;
        }
        if !super::body_shown(app, &body.name) || cut_away(body, &section) {
            continue;
        }
        let screen_aabb = boxes
            .get(index)
            .filter(|(name, _)| *name == body.name)
            .and_then(|(_, aabb)| super::screen_box(proj, aabb, 1.0))
            .filter(|rect| rect.is_finite());
        if let Some(screen_rect) = screen_aabb {
            if !screen_rect.intersects(bx.rect) {
                if !bx.crossing {
                    rejected.insert(path.clone());
                }
                continue;
            }
            if !bx.crossing && section.is_empty() && bx.rect.contains_rect(screen_rect) {
                if seen.insert(path.clone()) {
                    picked.push(path.clone());
                }
                continue;
            }
        }
        if body_matches_box(body, proj, &bx, &section) {
            if seen.insert(path.clone()) {
                picked.push(path.clone());
            }
        } else if !bx.crossing {
            rejected.insert(path.clone());
        }
    }
    if !rejected.is_empty() {
        picked.retain(|path| !rejected.contains(path));
    }
    if !picked.is_empty() {
        app.set_viewer_box_preview(&picked);
    }
    app.viewport.viewer_box_pick = Some(crate::viewer::ViewerBoxPick { paths: picked, crossing: bx.crossing, rect: bx.rect });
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
    assert_eq!(first.parts, std::slice::from_ref(&tip));
    assert_eq!(pick(true, false).parts, [tip, back.clone()]);
    assert_eq!(pick(false, true).parts, std::slice::from_ref(&back));
    let section = [SectionPlane { id: 1, normal: Vec3::Z, origin: -Vec3::Z }];
    let shown: Vec<_> = (0..world.bodies.len()).map(|i| (i, false)).collect();
    let clipped = cast(&world, &s.doc, &s.model.state(), &shown, &section, ray, false).unwrap();
    assert!(clipped.warnings.is_empty(), "{:?}", clipped.warnings);
    assert_eq!(clipped.parts, [back]);
    assert!(matches!(&clipped.faces[..],[Some(Sel::Face{body,..})] if body=="Back"));
    let through = [SectionPlane { id: 1, normal: Vec3::Z, origin: Vec3::new(0., 0., -7.) }];
    let cap = cast(&world, &s.doc, &s.model.state(), &shown, &through, ray, false).unwrap();
    assert_eq!(cap.faces, [None], "a cut face is not the face the plane removed");
}

#[cfg(all(test, feature = "solidcore"))]
#[test]
fn viewer_box_pick_distinguishes_window_crossing_and_section_clips() {
    use serde_json::json;

    let mut app = SolveApp::from_session(solidcraft_engine_app::session(), Default::default());
    let comp_a =
        app.session.execute("component.create", &json!({"name": "PartA", "parent": 0, "activate": false})).unwrap()["component"].as_u64().unwrap();
    let comp_b =
        app.session.execute("component.create", &json!({"name": "PartB", "parent": 0, "activate": false})).unwrap()["component"].as_u64().unwrap();
    app.session.execute("component.activate", &json!({"component": comp_a})).unwrap();
    app.session.execute("solid.box", &json!({"corner": [-25, -5, -5], "length": 10, "width": 10, "height": 10})).unwrap();
    app.session.execute("component.activate", &json!({"component": comp_b})).unwrap();
    app.session.execute("solid.box", &json!({"corner": [15, -5, -5], "length": 10, "width": 10, "height": 10})).unwrap();
    app.session.execute("component.activate", &json!({"component": 0})).unwrap();

    let placements = app.session.doc.placements();
    let path_a = placements.iter().find(|(c, _, _)| *c == comp_a).unwrap().1.clone();
    let path_b = placements.iter().find(|(c, _, _)| *c == comp_b).unwrap().1.clone();
    app.cam = solidcraft_viewport::Camera { target: Vec3::ZERO, yaw: 0.0, pitch: 0.0, roll: 0.0, distance: 120.0, fov: 0.0, ..Default::default() };
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
    let proj = super::projection(&app, rect);
    let screen_a = proj.to_screen(Vec3::new(-20.0, 0.0, 0.0)).unwrap();
    let screen_b = proj.to_screen(Vec3::new(20.0, 0.0, 0.0)).unwrap();

    let window = BoxSel::from_drag(egui::pos2(screen_a.x - 80.0, screen_a.y - 80.0), egui::pos2(screen_b.x, screen_b.y + 80.0));
    box_pick(&mut app, &proj, window);
    let got = app.take_viewer_box_pick().unwrap();
    assert!(!got.crossing);
    assert_eq!(got.paths, vec![path_a.clone()]);

    let crossing = BoxSel::from_drag(egui::pos2(screen_b.x, screen_b.y + 80.0), egui::pos2(screen_a.x - 80.0, screen_a.y - 80.0));
    box_pick(&mut app, &proj, crossing);
    let got = app.take_viewer_box_pick().unwrap();
    assert!(got.crossing);
    assert_eq!(got.paths, vec![path_a.clone(), path_b.clone()]);

    app.session.execute("inspect.section", &json!({"plane": {"origin": [0, 0, 0], "normal": [-1, 0, 0]}})).unwrap();
    let wide = BoxSel::from_drag(egui::pos2(screen_a.x - 100.0, screen_a.y - 100.0), egui::pos2(screen_b.x + 100.0, screen_b.y + 100.0));
    box_pick(&mut app, &proj, wide);
    let got = app.take_viewer_box_pick().unwrap();
    assert_eq!(got.paths, vec![path_b]);
}
