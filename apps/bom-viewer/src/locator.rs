//! A whole-assembly locator at the main camera's orientation. Its foreground is drawn in a
//! separate pass so an enclosing cover cannot occlude the placement the worker needs to find.
use egui::{Color32, ColorImage, Pos2, Rect, TextureHandle, Ui, pos2, vec2};
use solidcraft_engine::{doc, geom::Aabb3, render::view_bounds};
use solidcraft_theme::Tokens;
use solidcraft_ui_egui::SolveApp;
use solidcraft_viewport::{Camera, Rgb, Scene, SceneMesh, render, render_transparent};
use std::collections::BTreeSet;
use std::sync::{
    Arc,
    mpsc::{self, Receiver, TryRecvError},
};

use super::context::placed_bodies;
use crate::panel::Panel;

const W: usize = 360;
const H: usize = 254;

#[derive(Clone, PartialEq)]
struct Key {
    direction: Camera,
    selection: BTreeSet<String>,
}

impl Key {
    fn new(app: &SolveApp, panel: &Panel) -> Self {
        // Pan and zoom belong to the detail only.
        let direction = Camera { target: Default::default(), distance: 1.0, fov: app.view_fov(), ..app.cam };
        Self { direction, selection: panel.paths() }
    }
}

struct Layers {
    base: Option<ColorImage>,
    focus: ColorImage,
    // An additional ring for a group that covers only a few pixels in the overview.
    ring: Option<Pos2>,
}

struct Ready {
    key: Key,
    base: TextureHandle,
    focus: TextureHandle,
    ring: Option<Pos2>,
}

#[derive(PartialEq)]
struct Framing {
    view: Rect,
    camera: Camera,
    revision: u64,
    top: f32,
    clean: bool,
    notices: Vec<Rect>,
}

// A card can cut through a projected box without containing a single vertex. Test the
// separating axes of its convex outline as well as the two axes of the window.
fn overlaps(card: Rect, points: &[Pos2]) -> bool {
    if !card.intersects(Rect::from_points(points)) {
        return false;
    }
    for (i, &a) in points.iter().enumerate() {
        for &b in points.iter().skip(i + 1) {
            let d = b - a;
            let normal = vec2(-d.y, d.x);
            let distance = (card.center() - a).dot(normal);
            let radius = 0.5 * (card.width() * normal.x.abs() + card.height() * normal.y.abs());
            if distance.abs() > radius && points.iter().all(|&p| (p - a).dot(normal) * distance.signum() < distance.abs() - radius) {
                return false;
            }
        }
    }
    true
}

fn choose_corner(candidates: [Rect; 4], outlines: impl Iterator<Item = Vec<Pos2>>, notices: &[Rect]) -> Rect {
    let covered = candidates.map(|rect| notices.iter().any(|notice| rect.expand(12.0).intersects(*notice)));
    let mut costs = [0.0f32; 4];
    for points in outlines {
        let bounds = Rect::from_points(&points);
        for (cost, card) in costs.iter_mut().zip(&candidates) {
            let area = card.expand(12.0);
            if overlaps(area, &points) {
                *cost += 1.0 + area.intersect(bounds).area();
            }
        }
    }
    let mut best = 0;
    for i in 1..4 {
        if (covered[i], costs[i]) < (covered[best], costs[best]) {
            best = i;
        }
    }
    candidates[best]
}

// Score corners against the same placed outlines that frame the 3D view. In particular, the
// tip of a diagonal part is often behind a permanently bottom-right inset.
fn locate_card(app: &SolveApp, frame: &Framing, size: egui::Vec2) -> Rect {
    let t = Tokens::get();
    let area = frame.view.shrink(t.space_16);
    let left = area.left();
    let right = area.right() - size.x;
    let bottom = area.bottom() - size.y;
    let top = area.top().max(frame.top + t.space_8).min(bottom);
    let compass = if frame.clean { top } else { top.max(area.top() + 4.5 * t.control_height).min(bottom) };
    let corners = [pos2(right, bottom), pos2(left, bottom), pos2(left, top), pos2(right, compass)].map(|at| Rect::from_min_size(at, size));
    let (Some(rect), Ok(world)) = (app.viewport.rect, app.session.world_state()) else {
        return corners[0];
    };
    let projection = solidcraft_ui_egui::viewport::projection(app, rect);
    let shown = app.session.body_visibility();
    let visible = world.bodies.iter().filter(|b| shown(&b.name) && app.session.display_opacity(&b.name) > 0.0);
    let outlines = visible.map(|body| {
        let b = body.outline_bounds();
        let corners = (0..8).map(move |i| {
            solidcraft_engine::kernel::api::Vec3::new(
                if i & 1 == 0 { b.min.x } else { b.max.x },
                if i & 2 == 0 { b.min.y } else { b.max.y },
                if i & 4 == 0 { b.min.z } else { b.max.z },
            )
        });
        corners.filter_map(|p| projection.to_screen(p)).collect()
    });
    choose_corner(corners, outlines, &frame.notices)
}

/// How near a corner a released card must be to snap into it, in logical pixels.
const SNAP: f32 = 28.0;

#[derive(Default)]
pub(super) struct Locator {
    placement: Option<(Framing, Rect)>,
    original: Option<Arc<doc::ModelState>>,
    cached: Option<Ready>,
    pending: Option<(Key, Receiver<Result<Layers, String>>)>,
    /// Where the user dragged the card, in logical pixels from the corner its framing chose.
    offset: Option<[f32; 2]>,
    pub error: Option<String>,
}

/// A dragged card stays wholly inside `view`.
fn keep_inside(mut card: Rect, view: Rect) -> Rect {
    if card.left() < view.left() {
        card = card.translate(vec2(view.left() - card.left(), 0.0));
    }
    if card.right() > view.right() {
        card = card.translate(vec2(view.right() - card.right(), 0.0));
    }
    if card.top() < view.top() {
        card = card.translate(vec2(0.0, view.top() - card.top()));
    }
    if card.bottom() > view.bottom() {
        card = card.translate(vec2(0.0, view.bottom() - card.bottom()));
    }
    card
}

/// The offset relative to `auto.min` that puts a released card into the nearest corner of `view`.
fn snapped(card: Rect, auto: Rect, view: Rect) -> Option<[f32; 2]> {
    let area = view.shrink(Tokens::get().space_16);
    let (right, bottom) = (area.right() - card.width(), area.bottom() - card.height());
    let corners = [pos2(area.left(), area.top()), pos2(right, area.top()), pos2(area.left(), bottom), pos2(right, bottom)];
    corners
        .into_iter()
        .map(|at| (at, (at - card.min).length()))
        .filter(|(_, distance)| *distance <= SNAP)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(at, _)| [at.x - auto.min.x, at.y - auto.min.y])
}

fn render_layers(world: &doc::ModelState, mut camera: Camera, names: &BTreeSet<String>, redraw_base: bool) -> Result<Layers, String> {
    let mut base = Scene { background: Some((Rgb(255, 255, 255), Rgb(255, 255, 255))), ..Default::default() };
    let mut focus = Scene::default();
    let mut all = Aabb3::EMPTY;
    let mut selected = Aabb3::EMPTY;
    for b in &world.bodies {
        let bounds = b.outline_bounds();
        all = all.union(&bounds);
        let target = names.contains(&b.name);
        if !redraw_base && !target {
            continue;
        }
        let mesh = b.mesh_uncached().map_err(|e| format!("{}：{e}", b.name))?;
        if redraw_base {
            base.meshes.push(SceneMesh::solid(mesh.clone(), Rgb(196, 205, 216)));
        }
        if target {
            focus.meshes.push(SceneMesh::solid(mesh, Rgb(247, 86, 34)));
            selected = selected.union(&bounds);
        }
    }
    if !camera.fit_aspect(&view_bounds(&all), W as f64 / H as f64) || selected.is_empty() {
        return Err("没有可定位的实体".to_owned());
    }
    let radius = (all.diagonal() * 0.5).max(camera.half_height()).max(10.0);
    // The standard fit uses a sphere. Allow a flat assembly to fill the wide locator card.
    if camera.fov == 0.0 {
        let mut occupied = 0.0f64;
        for x in [all.min.x, all.max.x] {
            for y in [all.min.y, all.max.y] {
                for z in [all.min.z, all.max.z] {
                    let point = solidcraft_engine::kernel::api::Vec3::new(x, y, z);
                    if let Some((u, v, _)) = camera.to_screen(point, W as f64, H as f64, radius) {
                        occupied = occupied.max((2.0 * u / W as f64 - 1.0).abs()).max((2.0 * v / H as f64 - 1.0).abs());
                    }
                }
            }
        }
        camera.distance *= (occupied / 0.9).clamp(0.48, 1.0);
    }
    base.radius = radius;
    focus.radius = radius;
    let base = redraw_base.then(|| ColorImage::from_rgba_unmultiplied([W, H], &render(&base, &camera, W, H).rgba));
    let focus = ColorImage::from_rgba_unmultiplied([W, H], &render_transparent(&focus, &camera, W, H).rgba);
    let ring = if selected.diagonal() < 0.15 * all.diagonal() {
        camera.to_screen(selected.center(), W as f64, H as f64, radius).map(|(x, y, _)| pos2(x as f32 / W as f32, y as f32 / H as f32))
    } else {
        None
    };
    Ok(Layers { base, focus, ring })
}

impl Locator {
    /// Where the user dragged the card, when they did.
    pub(crate) fn saved_offset(&self) -> Option<[f32; 2]> {
        self.offset
    }

    pub(crate) fn restore_offset(&mut self, offset: Option<[f32; 2]>) {
        self.offset = offset.filter(|offset| offset.iter().all(|value| value.is_finite()));
    }

    pub fn reset_offset(&mut self) {
        self.offset = None;
    }

    pub fn ready(&self, app: &SolveApp, panel: &Panel) -> bool {
        self.cached.as_ref().is_some_and(|image| image.key == Key::new(app, panel))
    }

    fn start(&mut self, app: &SolveApp, ctx: &egui::Context, key: Key) -> Result<(), String> {
        let names = placed_bodies(app, &key.selection)?;
        let world = if let Some(world) = self.original.clone() {
            world
        } else {
            let assembly = if app.session.pending_moves.is_empty() && app.session.exploded.is_empty() {
                app.session.world_state().map_err(|e| e.to_string())?
            } else {
                let design = app.session.design_document();
                Arc::new(doc::world_state(&design, &app.session.model.state()).map_err(|e| e.to_string())?)
            };
            self.original = Some(assembly.clone());
            assembly
        };
        let direction = key.direction;
        let redraw_base = self.cached.as_ref().is_none_or(|c| c.key.direction != direction);
        let (send, receive) = mpsc::channel();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("assembly-locator".to_owned())
            .spawn(move || {
                let _ = send.send(render_layers(&world, direction, &names, redraw_base));
                repaint.request_repaint();
            })
            .map_err(|e| e.to_string())?;
        self.pending = Some((key, receive));
        Ok(())
    }

    fn update(&mut self, app: &SolveApp, ctx: &egui::Context, key: &Key) -> Result<(), String> {
        if let Some((pending, receiver)) = &self.pending {
            let layers = match receiver.try_recv() {
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => return Err("定位图渲染已中断".into()),
                Ok(result) => result?,
            };
            let texture = |id, image| ctx.load_texture(id, image, egui::TextureOptions::LINEAR);
            let base = layers
                .base
                .map(|image| texture("locator-assembly", image))
                .or_else(|| self.cached.as_ref().map(|c| c.base.clone()))
                .ok_or("缺少整机定位图")?;
            self.cached = Some(Ready { key: pending.clone(), base, focus: texture("locator-selection", layers.focus), ring: layers.ring });
            self.pending = None;
            ctx.request_repaint();
        }
        if self.cached.as_ref().is_none_or(|c| c.key != *key) && !app.is_loading_parts() && !ctx.input(|input| input.pointer.any_down()) {
            self.start(app, ctx, key.clone())?;
        }
        Ok(())
    }

    pub fn draw(&mut self, app: &mut SolveApp, panel: &Panel, ui: &Ui, view: Rect, notice_bottom: f32) -> Option<Rect> {
        let key = Key::new(app, panel);
        if self.error.is_none()
            && let Err(error) = self.update(app, ui.ctx(), &key)
        {
            app.set_status(format!("整机定位图失败：{error}"), true);
            self.error = Some(error);
            self.pending = None;
        }
        let t = Tokens::get();
        let width = (view.width() * 0.24).min(320.0).min(view.height() * 0.43);
        if width < 1.0 || self.error.is_some() {
            return None;
        }
        let h = width * (H as f32 / W as f32);
        let frame = Framing {
            view,
            camera: Camera { fov: app.view_fov(), ..app.cam },
            revision: app.session.revision,
            top: notice_bottom,
            clean: app.is_clean(),
            notices: if app.is_clean() { Vec::new() } else { app.viewport.viewer_notices().to_vec() },
        };
        let auto = match self.placement.as_ref() {
            Some((previous, rect)) if *previous == frame => *rect,
            _ => {
                let rect = locate_card(app, &frame, vec2(width, h));
                self.placement = Some((frame, rect));
                rect
            }
        };
        let rect = self.offset.map_or(auto, |offset| keep_inside(auto.translate(vec2(offset[0], offset[1])), view));
        if !app.is_clean() {
            app.register_viewer_overlay(rect.expand(3.0));
            let response = ui.interact(rect.expand(3.0), egui::Id::unique("bom-locator-card"), egui::Sense::click_and_drag());
            if response.hovered() {
                app.register_viewer_overlay(rect.expand(3.0));
            }
            if response.dragged() {
                let delta = ui.ctx().input(|input| input.pointer.delta());
                if delta != vec2(0.0, 0.0) {
                    let moved = keep_inside(rect.translate(delta), view);
                    self.offset = Some([moved.min.x - auto.min.x, moved.min.y - auto.min.y]);
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    ui.ctx().request_repaint();
                }
            }
            if response.drag_stopped() {
                self.offset = snapped(rect, auto, view).or(self.offset);
            }
            if response.double_clicked() {
                self.offset = None;
            }
        }
        let painter = ui.painter().with_clip_rect(view);
        painter.rect(rect.expand(3.0), t.radius_sm, Color32::WHITE, (1.0, t.border), egui::StrokeKind::Inside);
        // The last direction is still useful while orbiting. Saving waits for the exact key.
        if let Some(image) = self.cached.as_ref().filter(|image| image.key.selection == key.selection) {
            let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
            painter.image(image.base.id(), rect, uv, Color32::WHITE);
            painter.image(image.focus.id(), rect, uv, Color32::WHITE);
            if let Some(p) = image.ring {
                let center = rect.min + rect.size() * p.to_vec2();
                for (width, ink) in [(3.5, Color32::WHITE), (1.8, Color32::from_rgb(213, 60, 20))] {
                    painter.circle_stroke(center, rect.height() * 0.08, (width, ink));
                }
            }
        } else {
            painter.text(rect.center(), egui::Align2::CENTER_CENTER, "整机定位中…", egui::FontId::proportional(t.font_body), Color32::DARK_GRAY);
        }
        Some(rect.expand(t.space_10))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inset_leaves_the_end_of_a_diagonal_part_uncovered() {
        let corners = [pos2(800., 550.), pos2(10., 550.), pos2(10., 10.), pos2(800., 10.)].map(|p| Rect::from_min_size(p, vec2(190., 140.)));
        let points = [pos2(230., 120.), pos2(520., 340.), pos2(824., 600.)];
        let chosen = choose_corner(corners, std::iter::once(points.to_vec()), &[]);
        assert_eq!(chosen, corners[1]);
        assert!(points.iter().all(|&p| !chosen.contains(p)));
        let diamond = vec![pos2(750., 345.), pos2(910., 505.), pos2(750., 665.), pos2(590., 505.)];
        assert!(diamond.iter().all(|&p| !corners[0].contains(p)));
        assert_eq!(choose_corner(corners, std::iter::once(diamond), &[]), corners[1]);
        let mirrored = points.map(|p| pos2(1000. - p.x, p.y));
        assert_eq!(choose_corner(corners, std::iter::once(mirrored.to_vec()), &[]), corners[0]);
        let notice = Rect::from_min_size(pos2(630., 660.), vec2(360., 30.));
        let clear = choose_corner(corners, std::iter::once(mirrored.to_vec()), &[notice]);
        assert!(!clear.intersects(notice));
        assert!(mirrored.iter().all(|&p| !clear.contains(p)));
    }

    #[test]
    fn releasing_near_another_corner_snaps_relative_to_auto_corner() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 700.0));
        let margin = Tokens::get().space_16;
        let size = vec2(180.0, 127.0);
        let auto = Rect::from_min_size(pos2(view.right() - margin - size.x, view.bottom() - margin - size.y), size);
        let top_left_corner = pos2(view.left() + margin, view.top() + margin);
        let dropped = Rect::from_min_size(top_left_corner + vec2(10.0, 12.0), size);
        let offset = snapped(dropped, auto, view).expect("should snap to top-left");
        let landed = keep_inside(auto.translate(vec2(offset[0], offset[1])), view);
        assert!((landed.min.x - top_left_corner.x).abs() < 1e-3);
        assert!((landed.min.y - top_left_corner.y).abs() < 1e-3);
    }
}
