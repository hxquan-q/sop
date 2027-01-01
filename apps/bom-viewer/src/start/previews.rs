use super::{Pair, RECENT_LIMIT, Recent, settings};
use egui::{Color32, ColorImage, Context, Rect, Ui, pos2, vec2};
use solidcraft_engine::{doc::DesignLink, io};
use solidcraft_theme::Tokens;
use solidcraft_ui_egui::{
    SolveApp,
    starting::{Poll, Worker},
};
use solidcraft_ui_kit as kit;
use solidcraft_viewport::Camera;
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const WIDTH: usize = 160;
const HEIGHT: usize = 120;
const DIGEST: usize = 64;
const FILE_BYTES: usize = 3 * DIGEST + WIDTH * HEIGHT * 4;

pub(super) fn show_last(ui: &mut Ui, column: Rect, room: Rect, art: kit::PreviewArt) {
    let t = Tokens::get();
    let caption = t.control_height + t.space_12;
    let ratio = WIDTH as f32 / HEIGHT as f32;
    let height = (HEIGHT as f32).min(column.top() - room.top() - caption - t.space_12).min(column.width() / ratio);
    if height < t.space_24 * 2.0 {
        return;
    }
    let size = vec2(height * ratio, height);
    let rect = Rect::from_min_size(column.left_top() - vec2(0.0, height + caption), size);
    kit::file_preview(ui, ui.scope_id().with("last-preview"), rect, Some(art), false, 1.0);
    let label = Rect::from_min_size(rect.left_bottom() + vec2(0.0, t.space_4), vec2(size.x, t.control_height));
    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(label).layout(egui::Layout::top_down(egui::Align::Center)));
    kit::FileView::detail(&mut ui, "上次预览");
}

#[derive(Default)]
pub(super) struct Previews {
    images: BTreeMap<PathBuf, Thumbnail>,
    store: OnceCell<Option<Store>>,
    target: Option<Target>,
}

struct Thumbnail {
    digest: String,
    pixels: ColorImage,
    textures: OnceCell<kit::PreviewTextures>,
}

impl Previews {
    pub(super) fn art(&self, ctx: &Context, step: &Path) -> Option<kit::PreviewArt> {
        let image = self.images.get(step)?;
        let textures = image
            .textures
            .get_or_init(|| kit::PreviewTextures::load(ctx, "assembly-preview", kit::PreviewImage { picture: image.pixels.clone(), shadow: None }));
        Some(textures.art())
    }

    pub(super) fn opened(&mut self, step: &Path, digest: String) {
        self.target = Some(Target { step: step.to_owned(), digest, capture: Capture::Idle });
        self.check_digest();
    }

    fn check_digest(&mut self) {
        if let Some(target) = &self.target
            && let Some(image) = self.images.get(&target.step)
        {
            if image.digest == target.digest {
                self.target = None;
            } else {
                self.images.remove(&target.step);
                if let Some(Some(store)) = self.store.get() {
                    store.send(Change::Discard(target.step.clone(), target.digest.clone()));
                }
            }
        }
    }

    pub(super) fn retain(&mut self, pairs: &[Pair]) {
        let kept = |step: &Path| pairs.iter().any(|(path, _)| path == step);
        self.images.retain(|step, _| kept(step));
        if self.target.as_ref().is_some_and(|target| !kept(&target.step)) {
            self.target = None;
        }
        if let Some(Some(store)) = self.store.get() {
            store.send(Change::Keep(pairs.iter().map(|(path, _)| path.clone()).collect()));
        }
    }

    fn poll(&mut self, ctx: &Context, pairs: &[Pair]) -> bool {
        self.store.get_or_init(|| Store::open(ctx, pairs));
        let Some(Some(store)) = self.store.get_mut() else { return true };
        let Some(loading) = &store.loading else { return true };
        match loading.try_recv() {
            Ok(images) => {
                self.images = images;
                self.images.retain(|step, _| pairs.iter().any(|(path, _)| path == step));
            }
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => solidcraft_engine::note!("preview reader stopped"),
        }
        store.loading = None;
        self.check_digest();
        true
    }
}

impl Recent {
    #[cfg(feature = "bench-view")]
    pub(crate) fn preview_ready(&self) -> bool {
        self.pairs.first().is_some_and(|(path, _)| self.previews.images.contains_key(path))
    }

    pub(super) fn prepare_previews(&mut self, ctx: &Context) {
        if let Some(target) = &mut self.previews.target {
            target.capture = Capture::Idle;
        }
        if !self.pairs.is_empty() || self.error.is_some() {
            self.previews.poll(ctx, &self.pairs);
        }
    }

    pub(crate) fn capture_preview(&mut self, app: &SolveApp, ui: &Ui, view: Rect, busy: bool) {
        let Some(target) = &mut self.previews.target else { return };
        let ctx = ui.ctx();
        let Some(frame) = Frame::ready(app, ui, view, busy, false) else {
            target.capture = Capture::Idle;
            return;
        };
        if !self.previews.poll(ctx, &self.pairs) {
            return;
        }
        let Some(target) = &mut self.previews.target else { return };
        match target.capture.poll(ui, frame, Duration::from_millis(1500)) {
            Poll::Running => return,
            Poll::Done(pixels) => {
                let step = target.step.clone();
                let digest = target.digest.clone();
                if let Some(Some(store)) = self.previews.store.get() {
                    store.send(Change::Save(step.clone(), digest.clone(), pixels.clone()));
                }
                self.previews.images.insert(step, Thumbnail { digest, pixels, textures: OnceCell::new() });
            }
            Poll::Failed => {}
        }
        self.previews.target = None;
    }
}

struct Target {
    step: PathBuf,
    digest: String,
    capture: Capture,
}

#[derive(Clone, Copy, PartialEq)]
struct Frame {
    session: u64,
    camera: Camera,
    viewport: Rect,
    view: Rect,
    window: Rect,
    scale: f32,
    dark: bool,
}

impl Frame {
    fn ready(app: &SolveApp, ui: &Ui, view: Rect, busy: bool, station: bool) -> Option<Self> {
        let ctx = ui.ctx();
        let session = &app.session;
        let vp = &app.viewport;
        if busy
            || app.home.open
            || app.is_loading_parts()
            || vp.gpu.is_none()
            || app.cam_anim.is_some()
            || vp.spin
            || vp.axis_drag.is_some()
            || vp.primary_nav.is_some()
            || vp.boxsel.is_some()
            || vp.picking_part()
            || vp.hover.is_some()
            || !vp.hover_bodies.is_empty()
            || !session.selection.is_empty()
            || !station
                && (session.visibility.before_isolate.is_some()
                    || !session.pending_moves.is_empty()
                    || !session.section.is_empty()
                    || !session.exploded.is_empty())
            || app.dialog.is_some()
            || app.viewer_menu.is_some()
            || vp.context_menu.is_some()
            || ctx.viewport_id() != egui::ViewportId::ROOT
            || ctx.will_discard()
            || !ui.is_visible()
            || ctx.dragged_id().is_some()
            || egui::Popup::is_any_open(ctx)
            || kit::Menu::any_open(ctx)
            || ctx.viewport(|v| v.commands.iter().any(|c| matches!(c, egui::ViewportCommand::Screenshot(_))))
        {
            return None;
        }
        if ctx.input(|i| {
            (!station && !i.focused)
                || i.viewport().visible() == Some(false)
                || i.viewport().close_requested()
                || i.pointer.any_down()
                || i.pointer.any_pressed()
                || i.pointer.any_released()
                || !i.keys_down.is_empty()
                || i.pointer.delta() != egui::Vec2::ZERO
                || i.smooth_scroll_delta() != egui::Vec2::ZERO
        }) {
            return None;
        }
        let viewport = vp.rect?;
        let window = ctx.viewport_rect();
        let scale = ctx.pixels_per_point();
        let view = view.intersect(viewport).intersect(ui.clip_rect()).intersect(window).shrink(Tokens::get().space_8);
        if !view.is_finite()
            || !window.is_finite()
            || !scale.is_finite()
            || scale <= 0.0
            || view.width() < WIDTH as f32
            || view.height() < HEIGHT as f32
        {
            return None;
        }
        if !app.is_clean() {
            let host = app.universal_panel_frame()?;
            if host.menu_bounds.is_some()
                || host.preview.is_some()
                || host.next_layout.is_some()
                || host.layout.occlusion.iter().any(|&r| kit::panel_runtime::egui_rect(r).intersects(view))
            {
                return None;
            }
        }
        Some(Self { session: session.uid, camera: Camera { fov: app.view_fov(), ..app.cam }, viewport, view, window, scale, dark: app.ui.dark })
    }

    fn obstructed(&self, ui: &Ui) -> bool {
        let ctx = ui.ctx();
        kit::Container::modal_input_blocked(ctx)
            || kit::Container::host_window_regions(ctx).is_none_or(|rects| rects.iter().any(|rect| rect.intersects(self.view)))
            || ctx.memory(|m| {
                m.areas()
                    .visible_layer_ids()
                    .into_iter()
                    .any(|layer| layer != ui.layer_id() && m.area_rect(layer.id).is_some_and(|r| r.intersects(self.view)))
            })
    }
}

enum Capture {
    Idle,
    Settling { frame: Frame, since: Instant },
    Requested { frame: Frame, next: u64, crop: Arc<OnceLock<Crop>>, result: Receiver<ColorImage>, since: Instant },
}

impl Capture {
    fn poll(&mut self, ui: &Ui, frame: Frame, idle: Duration) -> Poll<ColorImage> {
        let ctx = ui.ctx();
        let number = ctx.cumulative_frame_nr();
        match self {
            Self::Settling { frame: last, since } if *last == frame => {
                if let Some(delay) = idle.checked_sub(since.elapsed()) {
                    ctx.request_repaint_after(delay);
                    return Poll::Running;
                }
                if frame.obstructed(ui) {
                    *self = Self::Idle;
                    return Poll::Running;
                }
                let crop = Arc::new(OnceLock::<Crop>::new());
                let allowed = Arc::downgrade(&crop);
                let (send, result) = mpsc::channel();
                let wake = ctx.clone();
                ctx.request_screenshot(move |image| {
                    let Some(allowed) = allowed.upgrade() else { return };
                    let pixels = allowed.get().and_then(|crop| crop.sample(&image));
                    drop(image);
                    if let Some(pixels) = pixels
                        && send.send(pixels).is_ok()
                    {
                        wake.request_repaint();
                    }
                });
                *self = Self::Requested { frame, next: number.saturating_add(1), crop, result, since: Instant::now() };
            }
            Self::Requested { frame: last, next, crop, result, since } if *last == frame => {
                // Native eframe processes the command after painting. Only the following
                // pass can authorize a crop, and leaving this view drops the permission.
                if frame.obstructed(ui) {
                    *self = Self::Idle;
                    return Poll::Running;
                }
                if number == *next && crop.get().is_none() {
                    let Some(area) = Crop::new(ui, frame) else {
                        *self = Self::Idle;
                        return Poll::Running;
                    };
                    let _ = crop.set(area);
                }
                match result.try_recv() {
                    Ok(pixels) => return Poll::Done(pixels),
                    Err(TryRecvError::Empty) if since.elapsed() < Duration::from_secs(3) => ctx.request_repaint_after(Duration::from_millis(100)),
                    _ => return Poll::Failed,
                }
            }
            _ => {
                *self = Self::Settling { frame, since: Instant::now() };
                ctx.request_repaint_after(idle);
            }
        }
        Poll::Running
    }
}

struct Crop {
    window: [usize; 2],
    source: Rect,
    target: Rect,
    covered: Vec<bool>,
}

impl Crop {
    fn new(ui: &Ui, frame: Frame) -> Option<Self> {
        let ctx = ui.ctx();
        let view = frame.view;
        let window = [frame.window.width(), frame.window.height()].map(|size| (size * frame.scale).round() as usize);
        let source = Rect::from_min_size((view.min - frame.window.min).to_pos2() * frame.scale, view.size() * frame.scale);
        let size = vec2(WIDTH as f32, HEIGHT as f32);
        let scale = (size.x / view.width()).min(size.y / view.height());
        let target = Rect::from_center_size((size * 0.5).to_pos2(), view.size() * scale);
        let mut covered = vec![false; WIDTH * HEIGHT];
        // The panel-free view still contains the compass, view bar and readouts.
        // Exclude their actual paint after the GPU scene, including clipped strokes.
        ctx.graphics(|graphics| {
            let mut paint = graphics.get(ui.layer_id())?.all_entries();
            let model = paint.find(|entry| matches!(&entry.shape, egui::Shape::Callback(cb) if cb.rect == frame.viewport))?;
            if !model.clip_rect.contains_rect(view) {
                return None;
            }
            for entry in paint {
                let bounds = (entry.transform_after_tessellation * entry.shape.visual_bounding_rect()).intersect(entry.clip_rect);
                let rect = bounds.expand(2.0).intersect(view);
                if !rect.is_positive() {
                    continue;
                }
                if rect.contains(view.center()) {
                    return None;
                }
                let start = target.min + (rect.min - view.min) * scale;
                let end = target.min + (rect.max - view.min) * scale;
                for row in covered.as_chunks_mut::<WIDTH>().0.iter_mut().take(end.y.ceil() as usize).skip(start.y as usize) {
                    if let Some(cells) = row.get_mut(start.x as usize..(end.x.ceil() as usize).min(WIDTH)) {
                        cells.fill(true);
                    }
                }
            }
            Some(())
        })?;
        Some(Self { window, source, target, covered })
    }

    fn sample(&self, image: &ColorImage) -> Option<ColorImage> {
        if image.resolution() != self.window {
            return None;
        }
        let [width, height] = image.resolution();
        let step = self.source.width() / self.target.width();
        let inside = self.target.shrink(0.25);
        let mut pixels = ColorImage::filled([WIDTH, HEIGHT], Color32::TRANSPARENT);
        for (index, (pixel, covered)) in pixels.pixels_mut().iter_mut().zip(&self.covered).enumerate() {
            let at = pos2((index % WIDTH) as f32 + 0.5, (index / WIDTH) as f32 + 0.5);
            if *covered || !inside.contains(at) {
                continue;
            }
            let mut sum = [0u16; 4];
            for offset in [vec2(-0.25, -0.25), vec2(0.25, -0.25), vec2(-0.25, 0.25), vec2(0.25, 0.25)] {
                let point = self.source.min + (at - self.target.min + offset) * step;
                let (x, y) = (point.x as usize, point.y as usize);
                if x >= width || y >= height {
                    return None;
                }
                let sample = image.pixels().get(y.checked_mul(width)?.checked_add(x)?)?;
                for (channel, value) in sum.iter_mut().zip(sample.to_array()) {
                    *channel += u16::from(value);
                }
            }
            let [r, g, b, a] = sum.map(|n| ((n + 2) / 4) as u8);
            *pixel = Color32::from_rgba_premultiplied(r, g, b, a);
        }
        // The native backdrop is a vertical gradient. Leave it to file_preview
        // where both edges of a scanline agree, including in the other theme.
        for row in pixels.pixels_mut().as_chunks_mut::<WIDTH>().0 {
            let mut visible = row.iter().copied().filter(|p| p.a() != 0);
            if let Some(background) = visible.next()
                && visible.next_back() == Some(background)
            {
                for pixel in row.iter_mut().filter(|p| **p == background) {
                    *pixel = Color32::TRANSPARENT;
                }
            }
        }
        pixels.pixels().iter().any(|pixel| pixel.a() != 0).then_some(pixels)
    }
}

struct Store {
    loading: Option<Receiver<BTreeMap<PathBuf, Thumbnail>>>,
    changes: Sender<Change>,
    worker: Worker<()>,
}

enum Change {
    Keep(Vec<PathBuf>),
    Discard(PathBuf, String),
    Save(PathBuf, String, ColorImage),
    Stop,
}

impl Store {
    fn open(ctx: &Context, pairs: &[Pair]) -> Option<Self> {
        let dir = settings("")?;
        if !dir.is_absolute() {
            return None;
        }
        let steps: Vec<_> = pairs.iter().map(|(step, _)| step.clone()).collect();
        let (send, loading) = mpsc::channel();
        let (changes, receive) = mpsc::channel();
        let wake = ctx.clone();
        let worker = Worker::spawn("recent-previews", ctx.clone(), move || {
            let files: [_; RECENT_LIMIT] = std::array::from_fn(|slot| dir.join(format!("preview-v1-{slot}.rgba")));
            let mut slots = BTreeMap::new();
            let mut images = BTreeMap::new();
            if local_directory(&dir) {
                let keys: BTreeMap<_, _> = steps.into_iter().map(|step| (key(&step), step)).collect();
                for file in &files {
                    if let Some((id, image)) = read(file)
                        && let Some(step) = keys.get(&id)
                    {
                        slots.insert(step.clone(), file);
                        images.insert(step.clone(), image);
                    }
                }
            }
            let _ = send.send(images);
            drop(send);
            wake.request_repaint();
            for change in receive {
                match change {
                    Change::Stop => break,
                    _ if !local_directory(&dir) => continue,
                    Change::Discard(step, digest) => {
                        if let Some(file) = slots.remove(&step)
                            && let Some((id, previous)) = read(file)
                            && id == key(&step)
                            && previous.digest != digest
                            && let Err(error) = fs::remove_file(file)
                            && error.kind() != std::io::ErrorKind::NotFound
                        {
                            solidcraft_engine::note!("stale preview removal: {}", error.kind());
                        }
                    }
                    Change::Keep(keep) => {
                        slots.retain(|path, _| keep.contains(path));
                        for file in &files {
                            if !slots.values().any(|used| *used == file)
                                && let Err(error) = fs::remove_file(file)
                                && error.kind() != std::io::ErrorKind::NotFound
                            {
                                solidcraft_engine::note!("preview removal: {}", error.kind());
                            }
                        }
                    }
                    Change::Save(step, digest, image) => {
                        let Some(file) = slots.get(&step).copied().or_else(|| files.iter().find(|file| !slots.values().any(|used| used == file)))
                        else {
                            continue;
                        };
                        let bytes = encode(&step, &digest, &image);
                        match io::safe_write::write_atomic_no_follow(file, &bytes) {
                            Ok(()) => {
                                slots.insert(step, file);
                            }
                            Err(error) => solidcraft_engine::note!("preview save: {}", error.kind()),
                        }
                    }
                }
            }
        })
        .map_err(|error| solidcraft_engine::note!("preview worker: {}", error.kind()))
        .ok()?;
        Some(Self { loading: Some(loading), changes, worker })
    }

    fn send(&self, change: Change) {
        if self.changes.send(change).is_err() {
            solidcraft_engine::note!("preview worker stopped");
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.send(Change::Stop);
        self.worker.wait(Duration::from_secs(1));
    }
}

fn local_directory(dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir) else { return false };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_dir()
}

fn key(step: &Path) -> String {
    DesignLink::file_digest(step.as_os_str().as_encoded_bytes())
}

fn encode(step: &Path, digest: &str, image: &ColorImage) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(FILE_BYTES);
    bytes.extend_from_slice(key(step).as_bytes());
    bytes.extend_from_slice(digest.as_bytes());
    bytes.extend_from_slice(image.as_raw());
    bytes.extend_from_slice(DesignLink::file_digest(&bytes).as_bytes());
    bytes
}

fn read(file: &Path) -> Option<(String, Thumbnail)> {
    if !fs::symlink_metadata(file).ok()?.is_file() {
        return None;
    }
    let bytes = io::vfs::read(file.to_str()?, FILE_BYTES).ok()?;
    decode(&bytes)
}

fn decode(bytes: &[u8]) -> Option<(String, Thumbnail)> {
    if bytes.len() != FILE_BYTES {
        return None;
    }
    let (payload, checksum) = bytes.split_at(FILE_BYTES - DIGEST);
    if DesignLink::file_digest(payload).as_bytes() != checksum {
        return None;
    }
    let (id, data) = payload.split_at(DIGEST);
    let (digest, pixels) = data.split_at(DIGEST);
    let digest = std::str::from_utf8(digest).ok()?.to_owned();
    let pixels = ColorImage::from_rgba_premultiplied([WIDTH, HEIGHT], pixels);
    Some((std::str::from_utf8(id).ok()?.to_owned(), Thumbnail { digest, pixels, textures: OnceCell::new() }))
}

/// Session-local thumbnails. A late screenshot must never become a preview of another step.
#[derive(Default)]
pub(crate) struct Stations {
    images: BTreeMap<String, kit::PreviewTextures>,
    pending: Option<(String, sop_model::ViewerSnapshot, Capture, Instant)>,
}
impl Stations {
    pub(crate) fn art(&self, id: &str) -> Option<kit::PreviewArt> {
        self.images.get(id).map(kit::PreviewTextures::art)
    }
    pub(crate) fn request(&mut self, id: &str, expected: sop_model::ViewerSnapshot, update: bool) {
        self.pending = None;
        if update {
            self.images.remove(id);
        }
        if !self.images.contains_key(id) {
            self.pending = Some((id.to_owned(), expected, Capture::Idle, Instant::now()));
        }
    }
    pub(crate) fn forget(&mut self, id: &str) {
        self.images.remove(id);
        if self.pending.as_ref().is_some_and(|p| p.0 == id) {
            self.pending = None
        }
    }
    pub(crate) fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub(crate) fn poll(&mut self, app: &SolveApp, ui: &Ui, view: Rect, current: Option<&sop_model::ViewerSnapshot>) {
        let Some((id, snap, capture, started)) = &mut self.pending else { return };
        if started.elapsed() > Duration::from_secs(6) || current != Some(snap) || app.is_clean() {
            self.pending = None;
            return;
        }
        let Some(frame) = Frame::ready(app, ui, view, false, true) else {
            *capture = Capture::Idle;
            ui.ctx().request_repaint_after(Duration::from_millis(160));
            return;
        };
        match capture.poll(ui, frame, Duration::from_millis(280)) {
            Poll::Running => return,
            Poll::Done(picture) => {
                let image = kit::PreviewImage { picture, shadow: None };
                self.images.insert(id.clone(), kit::PreviewTextures::load(ui.ctx(), "station-view", image));
                ui.ctx().request_repaint();
            }
            Poll::Failed => {}
        }
        self.pending = None;
    }
}
