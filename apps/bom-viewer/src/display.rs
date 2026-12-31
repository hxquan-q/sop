//! Display records are disposable. The checked model stays authoritative for every query.
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use solidcraft_engine::{Session, doc::ModelState, io::ImportCache, kernel, mesh_wire};
use solidcraft_ui_egui::{SolveApp, starting::Worker};

const BUILD: &str = concat!("v2:", env!("SOLIDCRAFT_EVALUATION_SOURCE"));
// Leave room for at least one other assembly in the 500-entry store.
const DEFINITIONS: usize = 250;
const DISPLAY_CACHE_BYTES: u64 = 256 << 20;
const DISPLAY_COMPRESSION: u32 = 4;
type Store = Arc<dyn kernel::ImportStore>;

#[derive(Default)]
pub(crate) struct DisplayCache {
    pending: Option<(Store, Vec<usize>)>,
    saving: Option<Worker<()>>,
    lifetime: Arc<()>,
    pub(crate) restored: usize,
}

fn read_threads() -> usize {
    std::thread::available_parallelism().map_or(4, |count| count.get().clamp(3, 8))
}

fn write_threads() -> usize {
    std::thread::available_parallelism().map_or(2, |count| (count.get() / 2).clamp(1, 4))
}

fn location() -> Option<Store> {
    if solidcraft_engine::geom::env::var_os("NO_MODEL_CACHE").is_some() {
        return None;
    }
    #[cfg(feature = "bench-view")]
    if std::env::var_os("BOM_BENCH_NO_DISPLAY_CACHE").is_some() {
        return None;
    }
    ImportCache::viewer()?
        .within("display")
        .with_budget(DISPLAY_CACHE_BYTES)
        .with_compression(DISPLAY_COMPRESSION)
        .bounded_store(mesh_wire::LOCAL_LIMIT)
}

pub(crate) fn clear_caches() -> Result<(usize, u64), String> {
    let Some(root) = ImportCache::viewer() else {
        return Ok((0, 0));
    };
    let display = root.within("display");
    let (removed_display, bytes_display) = display.clear_with_bytes().map_err(|err| err.to_string())?;
    let (removed_root, bytes_root) = root.clear_with_bytes().map_err(|err| err.to_string())?;
    Ok((removed_display + removed_root, bytes_display.saturating_add(bytes_root)))
}

fn definitions(world: &ModelState) -> Vec<usize> {
    let mut seen = HashSet::new();
    let mut indices = world
        .bodies
        .iter()
        .enumerate()
        .filter(|(_, b)| seen.insert(b.definition_solid_id()) && !b.reference_body().is_mesh())
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    indices.sort_by_cached_key(|&i| std::cmp::Reverse(world.bodies[i].reference_body().face_count()));
    indices.truncate(DEFINITIONS);
    indices
}

impl DisplayCache {
    /// Called on the import worker. A miss or invalid entry follows the normal meshing path.
    pub(crate) fn open(session: &Session, reused: bool) -> Result<Self, String> {
        let Some(store) = location() else { return Ok(Self::default()) };
        let world = session.world_state().map_err(|e| e.to_string())?;
        let mut missing = definitions(&world);
        let mut restored = 0;
        if reused {
            let _span = solidcraft_engine::profile::span("desktop", "viewer.reference_read");
            let hits = Mutex::new(HashSet::new());
            kernel::for_each_on_threads(&missing, read_threads(), |&index| {
                if kernel::watch::cancelled() {
                    return;
                }
                if mesh_wire::LocalReference::new(BUILD, &world.bodies[index]).is_some_and(|reference| reference.read(store.as_ref())) {
                    hits.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(index);
                }
            });
            if kernel::watch::cancelled() {
                return Err("已取消".into());
            }
            let hits = hits.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
            restored = hits.len();
            missing.retain(|i| !hits.contains(i));
        }
        let pending = (!missing.is_empty()).then_some((store, missing));
        Ok(Self { pending, saving: None, lifetime: Arc::default(), restored })
    }

    /// Begin only after the full view has been drawn. Never retain the previous assembly
    /// across a switch or ask the kernel to tessellate just to populate a disk cache.
    pub(crate) fn after_frame(&mut self, app: &SolveApp) {
        if self.pending.is_none() || app.is_loading_parts() || app.home.open {
            return;
        }
        let Some(world) = app.session.cached_world_state() else { return };
        let Some((store, missing)) = self.pending.take() else { return };
        let world = Arc::downgrade(&world);
        let life = Arc::downgrade(&self.lifetime);
        match Worker::spawn_with_wake(
            "display-cache",
            || {},
            move || {
                let _span = solidcraft_engine::profile::span("desktop", "viewer.reference_write");
                kernel::for_each_on_threads(&missing, write_threads(), |&index| {
                    if life.strong_count() == 0 {
                        return;
                    }
                    let Some(body) = world.upgrade().and_then(|state| state.bodies.get(index).cloned()) else { return };
                    if body.reference_ready()
                        && let Some(reference) = mesh_wire::LocalReference::new(BUILD, &body)
                    {
                        reference.write(store.as_ref());
                    }
                });
            },
        ) {
            Ok(worker) => self.saving = Some(worker),
            Err(error) => solidcraft_engine::note!("display cache worker: {error}"),
        }
    }

    pub(crate) fn finish(self) {
        // The checked assembly is durable. Finish any record already being written but
        // leave further display-only records for the next open.
        drop(self.lifetime);
        if let Some(worker) = self.saving {
            let limit = Duration::from_secs(120);
            if !worker.wait(limit) {
                solidcraft_engine::note!("viewer closed with pending display records");
            }
        }
    }
}
