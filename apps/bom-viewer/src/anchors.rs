//! Anchor leader lines on actual STEP faces, using the same crossings as view.pick.
use std::collections::{BTreeMap, HashMap};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};

use egui::{Pos2, Rect, pos2};
use solidcraft_engine::{
    SectionPlane, Visibility,
    doc::{Document, ModelState},
    geom::{Aabb3, Bvh},
    kept_body_depth,
    kernel::api::Vec3,
};
use solidcraft_ui_egui::{
    SolveApp,
    viewport::{OpaqueFaces, Proj, viewer_appearance_key},
};

use super::{Target, kept_bounds};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Anchor {
    Visible(Vec3),
    Covered(Vec3),
    Offscreen,
    Unresolved(Option<Vec3>),
    Hidden,
}

struct Blockers {
    tree: Bvh,
    unbounded: Vec<usize>,
}

struct Scene {
    world: Arc<ModelState>,
    doc: Arc<Document>,
    appearance: u64,
    visibility: Visibility,
    index: HashMap<String, usize>,
    opaque: HashMap<usize, OpaqueFaces>,
    blockers: OnceLock<Blockers>,
    wireframe: bool,
}

impl Scene {
    fn new(app: &SolveApp, world: Arc<ModelState>) -> Self {
        let mut index = HashMap::new();
        let mut opaque = HashMap::new();
        let wireframe = app.ui.visual_style == 2;
        let shown = app.session.body_visibility();
        for (i, b) in world.bodies.iter().enumerate() {
            if !shown(&b.name) || app.session.display_opacity(&b.name) <= 0.0 {
                continue;
            }
            if !b.body.is_mesh() {
                index.insert(b.name.clone(), i);
            }
            if !wireframe {
                opaque.insert(i, OpaqueFaces::of(app, b));
            }
        }
        Self {
            world,
            doc: app.session.doc.clone(),
            appearance: viewer_appearance_key(app),
            visibility: app.session.visibility.clone(),
            index,
            opaque,
            blockers: OnceLock::new(),
            wireframe,
        }
    }

    fn bodies(&self, app: &SolveApp, target: &Target) -> Result<Vec<usize>, String> {
        Ok(match target {
            Target::Body(name) => self.index.get(name).copied().into_iter().collect(),
            Target::Occurrence(path) => app
                .session
                .occurrence_bodies_shared(path, true)
                .map_err(|e| e.to_string())?
                .iter()
                .filter_map(|name| self.index.get(name).copied())
                .collect(),
        })
    }

    // Only the worker requests these conservative bounds. A failed bound leaves the body
    // in the ray test, it cannot justify discarding a possible occluder.
    fn blockers(&self) -> &Blockers {
        self.blockers.get_or_init(|| {
            let mut boxes = vec![Aabb3::EMPTY; self.world.bodies.len()];
            let mut unbounded = Vec::new();
            for &i in self.opaque.keys() {
                match self.world.bodies[i].body.conservative_bounds() {
                    Ok((b, _)) if !b.is_empty() => boxes[i] = b,
                    _ => unbounded.push(i),
                }
            }
            Blockers { tree: Bvh::new(&boxes), unbounded }
        })
    }

    fn exposed(&self, frame: &Frame, ids: &[usize], id: usize, point: Pos2) -> Result<Option<Anchor>, String> {
        let (o, d) = frame.proj.ray(point);
        let Some(depth) = kept_body_depth(&self.world.bodies[id], o, d, &frame.planes)? else { return Ok(None) };
        let meet = |i: usize| {
            let b = &self.world.bodies[i];
            let faces = &self.opaque[&i];
            // A tessellated-only placement has no B-rep to certify a clear line of sight.
            if b.body.is_mesh() {
                if matches!(faces, OpaqueFaces::None) && frame.planes.is_empty() {
                    return Ok(None);
                }
                if b.body.ray_bounds_entry(o, d).is_some_and(|t| t <= depth + 1e-6) {
                    return Err("网格零件可能遮挡标注".to_owned());
                }
                return Ok(None);
            }
            faces.depth(b, o, d, &frame.planes)
        };
        let at = o + d * depth;
        if self.opaque.is_empty() {
            return Ok(Some(Anchor::Visible(at)));
        }
        let opaque = self.blockers();
        let mut failure = None;
        let front = opaque.tree.nearest(o, d, |index| {
            let other = index as usize;
            if other == id {
                return Some(depth);
            }
            match meet(other) {
                Ok(hit) => hit,
                Err(e) => {
                    failure = Some(e);
                    None
                }
            }
        });
        if let Some(error) = failure {
            return Err(error);
        }
        if front.is_some_and(|(t, i)| t <= depth + 1e-6 && !ids.contains(&(i as usize))) {
            return Ok(Some(Anchor::Covered(at)));
        }
        for &other in &opaque.unbounded {
            if !ids.contains(&other) && meet(other)?.is_some_and(|t| t <= depth + 1e-6) {
                return Ok(Some(Anchor::Covered(at)));
            }
        }
        Ok(Some(Anchor::Visible(at)))
    }

    fn project(&self, frame: &Frame, ids: &[usize], stop: &AtomicBool) -> Anchor {
        let mut fallback = Anchor::Hidden;
        for &id in ids {
            if stop.load(Ordering::Relaxed) {
                return Anchor::Hidden;
            }
            let Ok((bounds, _)) = self.world.bodies[id].body.conservative_bounds() else {
                if !matches!(fallback, Anchor::Covered(_)) {
                    fallback = Anchor::Unresolved(None);
                }
                continue;
            };
            let Some(b) = kept_bounds(bounds, &frame.planes) else { continue };
            let rect = projected(&frame.proj, b).intersect(frame.view);
            if !rect.is_positive() {
                if fallback == Anchor::Hidden {
                    fallback = Anchor::Offscreen
                }
                continue;
            }
            if !matches!(fallback, Anchor::Covered(_)) {
                fallback = Anchor::Unresolved(Some(b.center()));
            }
            // A projected box can miss a whole thin ring. Seed a bounded second pass on
            // trimmed B-rep faces and confirm every seed against the same scene ray.
            let body = &self.world.bodies[id].body;
            let faces = std::iter::once_with(|| body.face_count())
                .flat_map(|count| {
                    let n = count.min(24);
                    (0..n).map(move |i| i * count / n)
                })
                .take_while(|_| !stop.load(Ordering::Relaxed))
                .filter_map(|face| body.point_inside_face(face).ok())
                .filter_map(|point| frame.proj.to_screen(point))
                // A face seen exactly edge-on can project onto another body's outline.
                .filter(|p| rect.shrink(0.5).contains(*p));
            for point in samples(rect).chain(faces) {
                if stop.load(Ordering::Relaxed) {
                    return Anchor::Hidden;
                }
                if frame.excluded.is_some_and(|card| card.contains(point)) {
                    continue;
                }
                // A degenerate crossing affects this sample alone. Never claim visibility on an error.
                match self.exposed(frame, ids, id, point) {
                    Ok(Some(hit @ Anchor::Visible(_))) => return hit,
                    Ok(Some(hit @ Anchor::Covered(_))) if !matches!(fallback, Anchor::Covered(_)) => fallback = hit,
                    Ok(_) | Err(_) => {}
                }
            }
        }
        fallback
    }

    fn solve(&self, frame: &Frame, bodies: &BTreeMap<Target, Vec<usize>>, stop: &AtomicBool) -> Vec<Anchor> {
        let mut seen = BTreeMap::new();
        let mut answers = Vec::with_capacity(frame.groups.len());
        for group in &frame.groups {
            let mut best = Anchor::Hidden;
            for target in group {
                if stop.load(Ordering::Relaxed) {
                    return Vec::new();
                }
                let hit = if let Some(hit) = seen.get(target) {
                    *hit
                } else {
                    let hit = self.project(frame, &bodies[target], stop);
                    seen.insert(target, hit);
                    hit
                };
                match hit {
                    Anchor::Visible(_) => {
                        best = hit;
                        break;
                    }
                    Anchor::Covered(_) if !matches!(best, Anchor::Covered(_)) => best = hit,
                    Anchor::Unresolved(_) if !matches!(best, Anchor::Covered(_)) => best = hit,
                    Anchor::Offscreen if best == Anchor::Hidden => best = hit,
                    _ => {}
                }
            }
            answers.push(best);
        }
        answers
    }
}

fn projected(proj: &Proj, b: Aabb3) -> Rect {
    let mut rect = Rect::NOTHING;
    for i in 0..8 {
        let point = solidcraft_engine::kernel::api::Vec3::new(
            if i & 1 == 0 { b.min.x } else { b.max.x },
            if i & 2 == 0 { b.min.y } else { b.max.y },
            if i & 4 == 0 { b.min.z } else { b.max.z },
        );
        if let Some(p) = proj.to_screen(point) {
            rect.extend_with(p);
        }
    }
    rect
}

// Search inside the visible span, including the ends of a clipped part and the rim of a washer.
fn samples(rect: Rect) -> impl Iterator<Item = Pos2> {
    const OFFSETS: [(f32, f32); 9] = [(0., 0.), (0., 1.), (0., -1.), (1., 0.), (-1., 0.), (1., 1.), (-1., 1.), (1., -1.), (-1., -1.)];
    [0.26, 0.40, 0.47, 0.12, 0.49].into_iter().enumerate().flat_map(move |(i, r)| {
        OFFSETS
            .into_iter()
            .skip(usize::from(i > 0))
            .map(move |(x, y)| pos2(rect.center().x + rect.width() * r * x, rect.center().y + rect.height() * r * y))
    })
}

struct Frame {
    excluded: Option<Rect>,
    proj: Proj,
    view: Rect,
    planes: Vec<SectionPlane>,
    groups: Vec<Vec<Target>>,
}

impl PartialEq for Frame {
    fn eq(&self, other: &Self) -> bool {
        self.excluded == other.excluded
            && self.proj.vp == other.proj.vp
            && self.proj.rect == other.proj.rect
            && self.view == other.view
            && self.proj.cam == other.proj.cam
            && self.planes == other.planes
            && self.groups == other.groups
    }
}

type Answer = Vec<Anchor>;

struct Job {
    frame: Arc<Frame>,
    stop: Arc<AtomicBool>,
    result: Receiver<Answer>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Cache {
    scene: Option<Arc<Scene>>,
    pending: Option<Job>,
    ready: Option<(Arc<Frame>, Answer)>,
    pub(super) waiting: bool,
    pub(super) error: Option<String>,
}

impl Cache {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn anchors(
        &mut self,
        app: &SolveApp,
        ctx: &egui::Context,
        proj: Proj,
        view: Rect,
        groups: Vec<Vec<Target>>,
        excluded: Option<Rect>,
    ) -> Result<Option<Vec<Anchor>>, String> {
        self.waiting = false;
        let frame = Frame { proj, view, excluded, planes: solidcraft_ui_egui::viewport::section_planes(app), groups };
        let world = app.session.world_state().map_err(|e| e.to_string())?;
        if self.scene.as_ref().is_none_or(|s| {
            !Arc::ptr_eq(&world, &s.world)
                || !Arc::ptr_eq(&app.session.doc, &s.doc)
                || s.appearance != viewer_appearance_key(app)
                || s.wireframe != (app.ui.visual_style == 2)
                || s.visibility != app.session.visibility
        }) {
            self.pending = None;
            self.ready = None;
            self.scene = Some(Arc::new(Scene::new(app, world)));
        }
        if let Some((key, answer)) = &self.ready
            && **key == frame
        {
            return Ok(Some(answer.clone()));
        }
        // Reproject the preceding world-space hits while moving. The clean PNG path
        // waits for the worker to confirm occlusion at the new angle.
        self.waiting = true;
        let preview = self.ready.as_ref().filter(|(key, _)| key.planes == frame.planes && key.groups == frame.groups).map(|(_, hits)| hits.clone());
        if let Some(job) = &self.pending {
            if *job.frame != frame {
                job.stop.store(true, Ordering::Relaxed);
            }
            match job.result.try_recv() {
                Err(TryRecvError::Empty) => return Ok(preview),
                Err(TryRecvError::Disconnected) => {
                    self.pending = None;
                    return Err("标注计算已中断".into());
                }
                Ok(answer) => {
                    if !job.stop.load(Ordering::Relaxed) && *job.frame == frame {
                        self.waiting = false;
                        self.ready = Some((job.frame.clone(), answer.clone()));
                        self.pending = None;
                        return Ok(Some(answer));
                    }
                    self.pending = None;
                }
            }
        }
        if app.is_loading_parts() {
            ctx.request_repaint();
            return Ok(None);
        }
        let scene = self.scene.clone().ok_or("无法定位标注")?;
        let mut bodies = BTreeMap::new();
        for target in frame.groups.iter().flatten() {
            if !bodies.contains_key(target) {
                bodies.insert(target.clone(), scene.bodies(app, target)?);
            }
        }
        let frame = Arc::new(frame);
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, result) = mpsc::channel();
        let job = Job { frame: frame.clone(), stop: stop.clone(), result };
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("label-visibility".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let _ = tx.send(scene.solve(&frame, &bodies, &stop));
                repaint.request_repaint();
            })
            .map_err(|e| e.to_string())?;
        self.pending = Some(job);
        Ok(preview)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use solidcraft_ui_egui::{scenario::Harness, viewport};
    use solidcraft_viewport::StandardView;

    fn boxes(lid_width: f64) -> Result<(Harness, Frame), String> {
        let mut h = Harness::new();
        h.app.home.open = false;
        h.app.run("solid.box", json!({"corner":[-10,-10,0],"length":20,"width":20,"height":5,"operation":"new","body_name":"Base"}))?;
        h.app.run("solid.box", json!({"corner":[-10,-10,10],"length":lid_width,"width":20,"height":2,"operation":"new","body_name":"Lid"}))?;
        h.app.cam.set_view(StandardView::Top);
        h.app.fit_view();
        h.frames(3);
        let rect = Rect::from_min_max(pos2(0., 0.), pos2(800., 600.));
        let proj = viewport::projection(&h.app, rect);
        Ok((h, Frame { proj, view: rect, excluded: None, planes: Vec::new(), groups: Vec::new() }))
    }

    fn scene(h: &Harness) -> Result<Scene, String> {
        Ok(Scene::new(&h.app, h.app.session.world_state().map_err(|e| e.to_string())?))
    }

    #[test]
    fn a_leader_targets_the_exposed_rim_even_when_its_centre_is_outside_the_view() -> Result<(), String> {
        let (h, mut frame) = boxes(19.)?;
        let scene = scene(&h)?;
        let base = scene.index["Base"];
        let lid = scene.index["Lid"];
        let visible = |frame: &Frame| -> Result<Pos2, String> {
            let Anchor::Visible(p) = scene.project(frame, &[base], &AtomicBool::new(false)) else { return Err("base must be visible".into()) };
            let p = frame.proj.to_screen(p).ok_or("base projection")?;
            let (o, d) = frame.proj.ray(p);
            assert!(kept_body_depth(&scene.world.bodies[base], o, d, &[])?.is_some());
            assert!(kept_body_depth(&scene.world.bodies[lid], o, d, &[])?.is_none());
            Ok(p)
        };
        let p = visible(&frame)?;
        let center = frame.proj.to_screen(Vec3::new(0., 0., 2.5)).ok_or("no projected origin")?;
        assert!(p.x > center.x);
        frame.view.min.x = (center.x + p.x) * 0.5;
        assert!(frame.view.contains(visible(&frame)?));
        Ok(())
    }

    #[test]
    fn a_washer_gets_a_surface_anchor_outside_the_hole_and_the_locator() -> Result<(), String> {
        let mut h = Harness::new();
        h.app.home.open = false;
        h.app.run("solid.cylinder", json!({"radius":10,"height":2,"operation":"new","body_name":"Washer"}))?;
        h.app.run("solid.cylinder", json!({"radius":9,"height":4,"base":[0,0,-1],"operation":"cut","targets":["Washer"]}))?;
        h.app.cam.set_view(StandardView::Top);
        h.app.fit_view();
        h.frames(3);
        let view = Rect::from_min_max(pos2(0., 0.), pos2(800., 600.));
        let proj = viewport::projection(&h.app, view);
        let mut frame = Frame { proj, view, planes: Vec::new(), groups: Vec::new(), excluded: None };
        let scene = scene(&h)?;
        let stop = AtomicBool::new(false);
        let ids = scene.bodies(&h.app, &Target::Body("Washer".into()))?;
        let Anchor::Visible(p) = scene.project(&frame, &ids, &stop) else { return Err("missing rim".into()) };
        let p = proj.to_screen(p).ok_or("rim projection")?;
        let (o, d) = proj.ray(p);
        let (hit, _) = scene.world.bodies[ids[0]].body.ray_meeting(o, d).map_err(|e| e.to_string())?.ok_or("hit the hole")?;
        assert!((81.0..=100.0).contains(&(hit.x * hit.x + hit.y * hit.y)));
        let cover = Rect::from_center_size(p, egui::vec2(36., 36.));
        frame.excluded = Some(cover);
        let Anchor::Visible(next) = scene.project(&frame, &ids, &stop) else { return Err("no second rim anchor".into()) };
        assert!(!cover.contains(proj.to_screen(next).ok_or("second rim projection")?));
        frame.excluded = None;
        h.app.cam.set_view(StandardView::Iso);
        frame.proj = viewport::projection(&h.app, view);
        let Anchor::Visible(p) = scene.project(&frame, &ids, &stop) else { return Err("washer not located in isometric view".into()) };
        assert!((80.999..=100.001).contains(&(p.x * p.x + p.y * p.y)));
        Ok(())
    }

    #[test]
    fn thin_rings_in_isometric_view_use_the_trimmed_faces() -> Result<(), String> {
        for (outer, inner, thickness) in [(10., 9., 1.), (50., 48., 2.)] {
            let mut h = Harness::new();
            h.app.home.open = false;
            h.app.run("solid.cylinder", json!({"radius":outer,"height":thickness,"operation":"new","body_name":"Ring"}))?;
            h.app.run("solid.cylinder", json!({"radius":inner,"height":thickness+2.0,"base":[0,0,-1],"operation":"cut","targets":["Ring"]}))?;
            h.app.cam.set_view(StandardView::Iso);
            h.app.fit_view();
            h.frames(3);
            let view = Rect::from_min_max(pos2(0., 0.), pos2(800., 600.));
            let proj = viewport::projection(&h.app, view);
            let frame = Frame { proj, view, planes: Vec::new(), groups: Vec::new(), excluded: None };
            let scene = scene(&h)?;
            let ids = scene.bodies(&h.app, &Target::Body("Ring".into()))?;
            let Anchor::Visible(p) = scene.project(&frame, &ids, &AtomicBool::new(false)) else { return Err(format!("missing rim {outer}")) };
            assert!((inner * inner - 0.001..=outer * outer + 0.001).contains(&(p.x * p.x + p.y * p.y)));
        }
        Ok(())
    }

    #[test]
    fn imported_glass_at_full_display_opacity_only_blocks_at_its_section_cap() -> Result<(), String> {
        let (h, mut frame) = boxes(20.)?;
        let mut world = h.app.session.world_state().map_err(|e| e.to_string())?;
        let lid = Arc::make_mut(&mut world).bodies.iter_mut().find(|b| b.name == "Lid").ok_or("missing lid")?;
        let paint = solidcraft_engine::kernel::Paint { opacity: 0.4, faces: Vec::new(), name: None, layer: None };
        lid.body = lid.body.clone().with_color(Some([0.2, 0.4, 0.6])).with_paint(Some(paint));
        assert_eq!(h.app.session.display_opacity("Lid"), 1.0);
        let scene = Scene::new(&h.app, world);
        let ids = [scene.index["Base"]];
        let stop = AtomicBool::new(false);
        assert!(matches!(scene.project(&frame, &ids, &stop), Anchor::Visible(_)));
        frame.planes.push(SectionPlane { id: 1, origin: Vec3::new(0., 0., 11.), normal: Vec3::Z });
        assert!(matches!(scene.project(&frame, &ids, &stop), Anchor::Covered(_)));
        Ok(())
    }

    #[test]
    fn an_opaque_mesh_lid_cannot_certify_a_visible_brep_anchor() -> Result<(), String> {
        let (h, frame) = boxes(20.)?;
        let mut world = h.app.session.world_state().map_err(|e| e.to_string())?;
        let lid = Arc::make_mut(&mut world).bodies.iter_mut().find(|b| b.name == "Lid").ok_or("missing lid")?;
        let points = [(-12., -12.), (12., -12.), (12., 12.), (-12., 12.)].map(|(x, y)| Vec3::new(x, y, 10.));
        lid.body = solidcraft_engine::kernel::mesh_body(&points, &[[0, 1, 2], [0, 2, 3]]).map_err(|e| e.to_string())?;
        let scene = Scene::new(&h.app, world);
        let ids = [scene.index["Base"]];
        assert!(!scene.index.contains_key("Lid"));
        assert!(matches!(scene.project(&frame, &ids, &AtomicBool::new(false)), Anchor::Unresolved(_)));
        Ok(())
    }

    #[test]
    fn a_transparent_lid_face_does_not_hide_an_opaque_exit_face() -> Result<(), String> {
        let (mut h, frame) = boxes(20.)?;
        let point = frame.proj.to_screen(Vec3::ZERO).ok_or("missing centre")?;
        for z in [12, 10] {
            h.app.run("appearance.assign", json!({"body":"Lid","faces":[[0,0,z]],"color":"#4488cc","opacity":0.4}))?;
            let scene = scene(&h)?;
            let base = scene.index["Base"];
            let hit = scene.exposed(&frame, &[base], base, point)?;
            if z == 12 {
                assert!(matches!(hit, Some(Anchor::Covered(_))));
            } else {
                assert!(matches!(hit, Some(Anchor::Visible(_))));
            }
        }
        Ok(())
    }

    #[test]
    fn an_opaque_lid_marks_the_base_as_covered_and_a_translucent_reference_lets_it_show() -> Result<(), String> {
        let (mut h, mut frame) = boxes(20.)?;
        let opaque = scene(&h)?;
        let base = Target::Body("Base".into());
        let lid = Target::Body("Lid".into());
        let ids = opaque.bodies(&h.app, &base)?;
        let stop = AtomicBool::new(false);
        assert!(matches!(opaque.project(&frame, &ids, &stop), Anchor::Covered(_)));
        h.app.ui.visual_style = 2;
        assert!(matches!(scene(&h)?.project(&frame, &ids, &stop), Anchor::Visible(_)));
        h.app.ui.visual_style = 0;
        frame.groups = vec![vec![base.clone(), lid.clone()]];
        let mapped = BTreeMap::from([(base, ids.clone()), (lid.clone(), opaque.bodies(&h.app, &lid)?)]);
        assert!(matches!(opaque.solve(&frame, &mapped, &stop).as_slice(), [Anchor::Visible(_)]));
        frame.planes = vec![SectionPlane { id: 1, origin: Vec3::new(0., 0., 3.), normal: Vec3::new(0., 0., 1.) }];
        let Anchor::Visible(p) = opaque.project(&frame, &ids, &stop) else { return Err("cut face is visible".into()) };
        let (o, d) = frame.proj.ray(frame.proj.to_screen(p).ok_or("cap projection")?);
        let depth = kept_body_depth(&opaque.world.bodies[ids[0]], o, d, &frame.planes)?.ok_or("no cap")?;
        assert!((o.z + d.z * depth - 3.).abs() < 1e-5);
        frame.planes.clear();
        h.app.run("browser.opacity", json!({"bodies":["Lid"],"percent":35}))?;
        let translucent = scene(&h)?;
        assert!(matches!(translucent.project(&frame, &ids, &stop), Anchor::Visible(_)));
        Ok(())
    }
}
