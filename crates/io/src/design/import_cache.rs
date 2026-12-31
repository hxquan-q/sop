//! Local copies of untouched imports, using the saved-design model cache and its trust rules.
//! This is disposable application data, not a design-format extension.
use super::*;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

static DEFER_MEASUREMENTS: AtomicBool = AtomicBool::new(false);
static VIEWER_DIRECTORY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

const BINDING: &str = "cache/import.json";
const MAX_BINDING: usize = 1 << 20;
const MAX_ENTRIES: usize = 500;
const IMPORT_CACHE_BYTES: u64 = 512 << 20;
static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
static DISPLAY_WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// A converted STEP import's entry ([`ImportCache::step_store`]).
const STORED_EXT: &str = "step-import";
/// Framing magic prefixed to `.step-import` entries so stale entries from earlier evaluation
/// sources can be identified from their header without decompressing their payloads (#35637).
const STORED_MAGIC: &[u8; 8] = b"SCIMP01\0";
const MAX_STORED_IDENTITY: usize = 4096;
/// Grace period before another build's entries are pruned: keeps caches warm when two versions
/// (e.g. a release and a newer build, or a separate CLI) share one folder, while still dropping
/// entries abandoned after an update (#35637).
const OTHER_BUILD_TTL: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);
/// Writes still waiting for what they store to be complete ([`ImportCache::write_after`]), by
/// entry path. Each stays listed until it is done, so every reader and [`ImportCache::clear`]
/// that comes while it runs waits for it.
type Pending = Vec<(PathBuf, std::sync::Arc<Done>)>;
static PENDING: std::sync::Mutex<Pending> = std::sync::Mutex::new(Vec::new());

/// Whether a pending write has finished (the write returned, or its thread ended), and how many
/// wait for it.
#[derive(Default)]
struct Done {
    state: std::sync::Mutex<(bool, usize)>,
    changed: std::sync::Condvar,
}

impl Done {
    fn lock(&self) -> std::sync::MutexGuard<'_, (bool, usize)> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn is_done(&self) -> bool {
        self.lock().0
    }

    fn wait(&self) {
        let mut state = self.lock();
        state.1 += 1;
        while !state.0 {
            state = self.changed.wait(state).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        state.1 -= 1;
    }
}

/// Marks its write done when dropped: after the write returned, or if it panicked.
struct Finished(std::sync::Arc<Done>);

impl Drop for Finished {
    fn drop(&mut self) {
        self.0.lock().0 = true;
        self.0.changed.notify_all();
    }
}

/// Cached exact mass properties and tight bounds stored in [`BINDING`] alongside an import cache
/// entry's bodies, as raw IEEE-754 bit patterns.
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
struct CachedMeasure {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mass_bits: Option<[u64; 5]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bounds_bits: Option<[u64; 6]>,
}

/// Precompute exact mass properties and tight bounding boxes for non-mesh bodies not yet measured,
/// deduplicated by underlying record identity, in parallel. Individual measurement failures are
/// ignored so an unmeasurable body never prevents caching.
fn warm_model_measures(bodies: &[solidcraft_kernel::Body]) {
    let mut seen = HashSet::with_capacity(bodies.len());
    let to_measure: Vec<&solidcraft_kernel::Body> =
        bodies.iter().filter(|b| !b.is_mesh() && (!b.has_cached_mass() || !b.has_cached_exact_bounds()) && seen.insert(b.solid_id())).collect();
    if to_measure.is_empty() {
        return;
    }
    let results = solidcraft_kernel::measure_mass_many(&to_measure);
    for (body, res) in to_measure.into_iter().zip(results) {
        if res.is_err() && !body.has_cached_exact_bounds() {
            let _ = body.exact_bounds();
        }
    }
}

/// One bounded store across application updates. Entries of other builds whose build identity
/// does not match the running build are dropped once they have gone unused for
/// [`OTHER_BUILD_TTL`] (on write and via [`Self::prune_stale`] at startup), unless
/// [`Self::keep_other_builds`] is set (for cross-build stores such as `opened-designs`, which
/// [`Self::read_design`] still adopts across updates).
#[derive(Clone)]
pub struct ImportCache {
    directory: PathBuf,
    pub(super) budget: u64,
    compression: u32,
    keep_other_builds: bool,
    private: bool,
}

fn linked(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

impl ImportCache {
    /// A read-only viewer needs no eager mass integration. Already computed measures are still
    /// saved and missing ones are evaluated by the kernel on demand.
    pub fn defer_measurements() {
        DEFER_MEASUREMENTS.store(true, Ordering::Relaxed);
    }

    /// The viewer and doc.open create their caches separately from the same process-local path.
    pub fn set_viewer_directory(directory: &Path) {
        VIEWER_DIRECTORY.get_or_init(|| directory.to_owned());
    }

    pub fn viewer() -> Option<Self> {
        VIEWER_DIRECTORY.get().cloned().map(Self::new)
    }

    pub fn new(directory: PathBuf) -> Self {
        let private = VIEWER_DIRECTORY.get().is_some_and(|root| directory.starts_with(root));
        Self { directory, budget: IMPORT_CACHE_BYTES, compression: 1, keep_other_builds: false, private }
    }

    /// Override the maximum byte budget for this cache directory.
    #[must_use]
    pub fn with_budget(mut self, budget: u64) -> Self {
        self.budget = budget;
        self
    }

    /// Override the deflate compression level (1..=9) for stored `.step-import` entries.
    #[must_use]
    pub fn with_compression(mut self, level: u32) -> Self {
        self.compression = level.clamp(1, 9);
        self
    }

    /// Check parents first: even inspecting a child of a junction follows the junction.
    fn check_directory(&self) -> Result<()> {
        if !self.private {
            return Ok(());
        }
        if !self.directory.is_absolute() || self.directory.components().any(|c| c == std::path::Component::ParentDir) {
            return Err(invalid("invalid viewer cache directory"));
        }
        let mut path = PathBuf::new();
        for component in self.directory.components() {
            path.push(component);
            if !matches!(component, std::path::Component::Normal(_)) {
                continue;
            }
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() && !linked(&meta) => {}
                Ok(_) => return Err(invalid("viewer cache directory is linked or not a directory")),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) => return Err(invalid(e)),
            }
        }
        Ok(())
    }

    fn regular_file(&self, meta: &std::fs::Metadata) -> bool {
        meta.is_file() && (!self.private || !linked(meta))
    }

    fn open_entry(&self, path: &Path) -> Option<(std::fs::File, u64)> {
        self.check_directory().ok()?;
        if !self.regular_file(&std::fs::symlink_metadata(path).ok()?) {
            return None;
        }
        let mut options = std::fs::File::options();
        options.read(true);
        #[cfg(windows)]
        if self.private {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            // Keep the right to refresh the timestamp on this handle, without reopening the name.
            options.append(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options.open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !self.regular_file(&meta) {
            return None;
        }
        if self.private {
            #[cfg(unix)]
            if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
                return None;
            }
            #[cfg(windows)]
            if winapi_util::file::information(&file).ok()?.number_of_links() != 1 {
                return None;
            }
        }
        Some((file, meta.len()))
    }

    fn touch(&self, path: &Path, file: &std::fs::File) {
        let now = std::time::SystemTime::now();
        if self.private {
            let _ = file.set_modified(now);
        } else {
            let _ = std::fs::File::options().append(true).open(path).and_then(|f| f.set_modified(now));
        }
    }

    // A private display store has its own directory and budget. Its per-part pruning
    // must not block the model writer when the viewer is closing.
    fn writer(&self) -> &'static std::sync::Mutex<()> {
        if self.private && self.directory.file_name().is_some_and(|name| name == "display") { &DISPLAY_WRITER } else { &WRITER }
    }

    fn write_entry(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.check_directory()?;
        std::fs::create_dir_all(&self.directory).map_err(invalid)?;
        let _writer = self.writer().lock().map_err(|_| invalid("import cache lock"))?;
        self.check_directory()?;
        match std::fs::symlink_metadata(path) {
            Ok(meta) if !self.regular_file(&meta) => return Err(invalid("import cache entry is not a regular file")),
            Err(e) if self.private && e.kind() != std::io::ErrorKind::NotFound => return Err(invalid(e)),
            _ => {}
        }
        self.prune(bytes.len() as u64, MAX_ENTRIES - 1)?;
        if self.private {
            self.check_directory()?;
            crate::safe_write::write_atomic_no_follow_private(path, bytes).map_err(invalid)?;
        } else {
            crate::write_atomic(path, bytes, false).map_err(invalid)?;
        }
        self.prune(0, MAX_ENTRIES)
    }

    /// Keep entries written by other builds (only evicting them under the size/count budget):
    /// for cross-build stores such as `opened-designs`, whose keys exclude the build identity
    /// ([`Self::design_key`]) and whose entries are still read across updates ([`Self::read_design`]).
    #[must_use]
    pub fn keep_other_builds(mut self) -> Self {
        self.keep_other_builds = true;
        self
    }

    /// Exact source bytes, file name (which affects component names and format detection),
    /// and import options, plus the saved-design cache's producer and kernel identity.
    /// The bytes are hashed with the header's volatile timestamp pinned (see
    /// [`solidcraft_geom::step_text`]), so re-exporting unchanged geometry with only the
    /// FILE_NAME timestamp different hits the same entry.
    pub fn key(bytes: &[u8], file: &str, options: &Value) -> String {
        digest(
            json!([
                digest(solidcraft_geom::step_text::normalize_header_timestamps(bytes).as_ref()),
                Path::new(file).file_name().map(|f| f.to_string_lossy()),
                options,
                native_cache::identity()
            ])
            .to_string()
            .as_bytes(),
        )
    }

    /// A cache of its own in the folder `name` inside this one, with the same budget: entries
    /// there never evict this cache's, nor these theirs.
    pub fn within(&self, name: &str) -> Self {
        Self {
            directory: self.directory.join(name),
            budget: self.budget,
            compression: self.compression,
            keep_other_builds: self.keep_other_builds,
            private: self.private,
        }
    }

    /// The key of the model this build evaluated for the design read from `content`
    /// ([`crate::DesignFile::content`]: what its file holds and the format this build read it as)
    /// opened from `file`: what an open that had to rebuild the design keeps, so the next
    /// open of the same design in this build takes it instead of rebuilding again. The file's path
    /// is part of it (a design may read files beside it, a font), as are the cache's format and
    /// the kernel by name ([`native_cache::kept_identity`]): never the build's version, commit or
    /// source, so a later build takes it as it takes a design's own saved model.
    pub fn design_key(content: &str, file: &str) -> String {
        digest(json!(["opened-design", content, file, native_cache::kept_identity()]).to_string().as_bytes())
    }

    /// The model kept for a design as `key` ([`Self::design_key`], [`Self::write`]), and whether
    /// this build computed it (else another build did: [`CacheStanding::Stale`]). Any absent,
    /// incompatible or damaged entry is a miss; a write of it still pending is waited for first.
    /// Its document is read once, as an open reads a design's own model and document.
    pub fn read_design(&self, key: &str) -> Option<(solidcraft_doc::SavedModel, bool)> {
        self.read_design_with_model(key).map(|(saved, current, _)| (saved, current))
    }

    /// Like [`Self::read_design`], also giving the caller the model used to check the entry.
    /// An older design can use its states to resolve picks before matching the saved fingerprints.
    pub fn read_design_with_model(&self, key: &str) -> Option<(solidcraft_doc::SavedModel, bool, solidcraft_doc::Model)> {
        let path = self.path(key)?;
        self.join_pending(Some(&path));
        let (file, len) = self.open_entry(&path)?;
        if len > self.budget.min(max_design() as u64) {
            return None;
        }
        let mut reader = DesignContainerReader::new(file).ok()?;
        let binding: Value = serde_json::from_slice(&reader.reader.limited_part(BINDING, MAX_BINDING).ok()?).ok()?;
        if binding.get("key").and_then(Value::as_str) != Some(key) {
            return None;
        }
        // `read_document` reads, migrates and validates the document next, under the design file
        // limit the entry was written under: the model leaves that to it, so the document is
        // neither parsed twice nor refused past the 16 MiB a standalone preview allows.
        let (model, standing) = reader.cache_before_document()?;
        let doc = reader.read_document().ok()?;
        // No partial acceptance: feature fingerprints and every saved state must match too.
        let checked = solidcraft_doc::Model::adopt(&doc, &model).ok()?;
        Some((model, standing == native_cache::CacheStanding::Current, checked))
    }

    fn path(&self, key: &str) -> Option<PathBuf> {
        self.entry(key, "sc")
    }

    /// The entry `key` with extension `ext`, when `key` is one this cache makes (64 hex digits).
    fn entry(&self, key: &str, ext: &str) -> Option<PathBuf> {
        (key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())).then(|| self.directory.join(format!("{key}.{ext}")))
    }

    /// The converted STEP imports of designs this build opens, kept in this cache beside the
    /// opened files and under its budget ([`solidcraft_kernel::ImportStore`]): `None` when this
    /// build trusts no cache.
    pub fn step_store(&self) -> Option<std::sync::Arc<dyn solidcraft_kernel::ImportStore>> {
        self.bounded_store(max_expanded().saturating_mul(4))
    }

    /// The same expiry, build identity and atomic replacement rules, with a smaller bound
    /// for callers storing individual display definitions rather than a whole import.
    pub fn bounded_store(&self, limit: usize) -> Option<std::sync::Arc<dyn solidcraft_kernel::ImportStore>> {
        let identity = native_cache::import_store_identity()?;
        Some(std::sync::Arc::new(StepStore { cache: self.clone(), identity, limit }))
    }

    /// The kept import `key` ([`STORED_EXT`]), decompressed when its framed identity matches
    /// `identity`; any absent, mismatched, oversized or damaged entry is a miss.
    fn read_stored(&self, key: &str, identity: &str, limit: usize) -> Option<Vec<u8>> {
        let path = self.entry(key, STORED_EXT)?;
        let (mut file, len) = self.open_entry(&path)?;
        if len > self.budget {
            return None;
        }
        if read_stored_identity(&mut file).ok().flatten()? != identity.as_bytes() {
            return None;
        }
        let limit = limit as u64;
        let mut bytes = Vec::new();
        flate2::read::DeflateDecoder::new(std::io::BufReader::new(&file)).take(limit.saturating_add(1)).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > limit {
            return None;
        }
        // Read: it is the newest entry to keep when the cache is pruned.
        self.touch(&path, &file);
        Some(bytes)
    }

    /// Keep `bytes` as import `key`, framed with `identity` and compressed, replacing the file
    /// atomically.
    fn write_stored(&self, key: &str, identity: &str, bytes: &[u8]) -> Result<()> {
        let path = self.entry(key, STORED_EXT).ok_or_else(|| invalid("import cache key"))?;
        let id_bytes = identity.as_bytes();
        if id_bytes.len() > MAX_STORED_IDENTITY {
            return Err(invalid("import store identity size"));
        }
        let id_len = u32::try_from(id_bytes.len()).map_err(invalid)?;
        let mut framed = Vec::new();
        framed.extend_from_slice(STORED_MAGIC);
        framed.extend_from_slice(&id_len.to_le_bytes());
        framed.extend_from_slice(id_bytes);
        let mut encoder = flate2::write::DeflateEncoder::new(framed, flate2::Compression::new(self.compression));
        encoder.write_all(bytes).map_err(invalid)?;
        let packed = encoder.finish().map_err(invalid)?;
        if packed.len() as u64 > self.budget {
            return Err(invalid("import cache size"));
        }
        self.write_entry(&path, &packed)
    }

    /// Any absent, incompatible or damaged entry is a miss, before the caller changes a design.
    /// A write of the entry still pending ([`Self::write_after`]) is waited for first.
    pub fn read(&self, key: &str) -> Option<(Document, solidcraft_doc::SavedModel, Value)> {
        let path = self.path(key)?;
        self.join_pending(Some(&path));
        let (file, len) = self.open_entry(&path)?;
        if len > self.budget.min(max_design() as u64) {
            return None;
        }
        let mut reader = DesignContainerReader::new(&file).ok()?;
        let binding: Value = serde_json::from_slice(&reader.reader.limited_part(BINDING, MAX_BINDING).ok()?).ok()?;
        if binding.get("key").and_then(Value::as_str) != Some(key) {
            return None;
        }
        let model = reader.geometry()?;
        if let Some(raw_measures) = binding.get("measures") {
            let measures: Vec<CachedMeasure> = serde_json::from_value(raw_measures.clone()).ok()?;
            if measures.len() != model.bodies.len() {
                return None;
            }
            for (body, m) in model.bodies.iter().zip(measures) {
                if !body.seed_cached_measure_bits(m.mass_bits, m.bounds_bits) {
                    return None;
                }
            }
        }
        let doc = reader.read_document().ok()?;
        // No partial acceptance: feature fingerprints and every saved state must match too.
        solidcraft_doc::Model::adopt(&doc, &model).ok()?;
        let reply = binding.get("reply")?.as_object()?.clone();
        // Read: it is the newest entry to keep when the cache is pruned, and stays fresh if
        // another installed version shares this cache folder.
        self.touch(&path, &file);
        Some((doc, model, Value::Object(reply)))
    }

    /// Called only immediately after import, before any stand-up answer or subsequent edit.
    /// If the normal writer cannot keep a model, leave no entry that would re-import on a hit.
    pub fn write(&self, key: &str, doc: &Document, model: &solidcraft_doc::SavedModel, reply: &Value) -> Result<()> {
        let path = self.path(key).ok_or_else(|| invalid("import cache key"))?;
        let bytes = write_design_container_with_cache(doc, DesignCompression::Fast, None, Some(model))?;
        let mut reader = DesignContainerReader::new(Cursor::new(&bytes))?;
        if reader.reader.limited_part(native_cache::ENTRIES[0], native_cache::max_manifest()).is_err() {
            return Err(invalid("import model was not stored"));
        }
        let measures: Vec<CachedMeasure> = model
            .bodies
            .iter()
            .map(|b| {
                let (mass_bits, bounds_bits) = b.cached_measure_bits();
                CachedMeasure { mass_bits, bounds_bits }
            })
            .collect();
        let has_measures = measures.iter().any(|m| m.mass_bits.is_some() || m.bounds_bits.is_some());
        let make_binding = |with_measures: bool| -> Result<Vec<u8>> {
            let mut binding_json = json!({"key": key, "reply": reply});
            if !self.keep_other_builds {
                binding_json["identity"] = native_cache::identity();
                binding_json["evaluation"] = json!(native_cache::evaluation());
            }
            if with_measures {
                binding_json["measures"] = serde_json::to_value(&measures).map_err(invalid)?;
            }
            serde_json::to_vec(&binding_json).map_err(invalid)
        };
        let mut binding = make_binding(has_measures)?;
        if binding.len() > MAX_BINDING && has_measures {
            binding = make_binding(false)?;
        }
        if binding.len() > MAX_BINDING {
            return Err(invalid("import reply size"));
        }
        let mut zip = zip::ZipWriter::new_append(Cursor::new(bytes)).map_err(invalid)?;
        zip.start_file(BINDING, zip::write::SimpleFileOptions::default()).map_err(invalid)?;
        zip.write_all(&binding).map_err(invalid)?;
        let bytes = zip.finish().map_err(invalid)?.into_inner();
        if bytes.len() as u64 > self.budget.min(max_design() as u64) {
            return Err(invalid("import cache size"));
        }
        self.write_entry(&path, &bytes)
    }

    /// [`Self::write`], once `finish` has completed the model (SMLib's check of an import's parts,
    /// which runs on after the import shows): on a thread of its own, so the caller does not
    /// wait. Nothing is written when `finish` says the model no longer stands. A later [`Self::read`] of the entry or [`Self::clear`] waits for it.
    pub fn write_after(
        &self,
        key: String,
        doc: Document,
        mut model: solidcraft_doc::SavedModel,
        reply: Value,
        finish: impl FnOnce(&mut solidcraft_doc::SavedModel) -> bool + Send + 'static,
    ) {
        let Some(path) = self.path(&key) else { return };
        let cache = self.clone();
        let done = std::sync::Arc::new(Done::default());
        let finished = Finished(done.clone());
        let write = move || {
            // Marks the write done when this closure ends, written or not.
            let _finished = finished;
            // `finish` may say the model no longer stands (an import's check healed a part).
            if !solidcraft_profile::scope("import", "cache.check_parts", || finish(&mut model)) {
                return;
            }
            if !DEFER_MEASUREMENTS.load(Ordering::Relaxed) {
                warm_model_measures(&model.bodies);
            }
            if let Err(e) = solidcraft_profile::scope("import", "cache.write_model", || cache.write(&key, &doc, &model, &reply)) {
                log::info!("import was not cached: {e}");
            }
        };
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (path, done);
            write();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            // Listed before the thread starts, so no reader can come between them; a write
            // that cannot start drops its closure, which marks it done.
            {
                let mut pending = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                pending.retain(|(_, d)| !d.is_done());
                pending.push((path, done));
            }
            if let Err(e) = std::thread::Builder::new().name("import-cache".into()).spawn(write) {
                log::info!("import was not cached: {e}");
            }
        }
    }

    /// Wait for the pending writes of the entry at `path`, or of every entry of this cache. They
    /// stay listed while waited for, so a reader or clear that comes meanwhile waits too.
    fn join_pending(&self, path: Option<&Path>) {
        let mine: Vec<std::sync::Arc<Done>> = {
            let mut pending = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            pending.retain(|(_, d)| !d.is_done());
            pending.iter().filter(|(p, _)| path.map_or(p.starts_with(&self.directory), |path| p == path)).map(|(_, d)| d.clone()).collect()
        };
        for done in mine {
            done.wait();
        }
    }

    /// Wait for every write of this cache still pending ([`Self::write_after`]).
    pub fn wait_for_writes(&self) {
        self.join_pending(None);
    }

    /// How many wait for the pending writes of the entry at `path`.
    #[cfg(test)]
    pub(super) fn waiting_for(path: &Path) -> usize {
        let pending = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.iter().filter(|(p, _)| p == path).map(|(_, d)| d.lock().1).sum()
    }

    fn entries(&self) -> Result<Vec<(std::time::SystemTime, PathBuf, u64)>> {
        self.check_directory()?;
        let mut entries = Vec::new();
        let dir = match std::fs::read_dir(&self.directory) {
            Ok(dir) => dir,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(entries),
            Err(e) => return Err(invalid(e)),
        };
        for entry in dir {
            let entry = entry.map_err(invalid)?;
            let path = entry.path();
            let managed = path.file_stem().and_then(|name| name.to_str()).and_then(|key| self.path(key)).is_some();
            if managed && entry.file_type().map_err(invalid)?.is_file() && path.extension().is_some_and(|e| e == "sc" || e == STORED_EXT) {
                let meta = entry.metadata().map_err(invalid)?;
                if self.regular_file(&meta) {
                    entries.push((meta.modified().map_err(invalid)?, path, meta.len()));
                }
            }
        }
        entries.sort();
        Ok(entries)
    }

    /// Whether a managed `.sc` or `.step-import` entry at `path` can still match this running
    /// build. Returns `None` when [`Self::keep_other_builds`] is set, when persistent kernel
    /// caching is disabled, for unknown extensions, or on transient I/O errors (so nothing is
    /// deleted uncertainly). Returns `Some(false)` for entries of earlier builds/evaluation
    /// sources or corrupt files that can never match again.
    fn entry_matches_current_build(&self, path: &Path) -> Option<bool> {
        if self.keep_other_builds {
            return None;
        }
        let ext = path.extension().and_then(std::ffi::OsStr::to_str)?;
        if ext == STORED_EXT {
            let current_id = native_cache::import_store_identity()?;
            let (mut file, len) = self.open_entry(path)?;
            if len > self.budget {
                return Some(false);
            }
            return match read_stored_identity(&mut file) {
                Ok(Some(id)) => Some(id == current_id.as_bytes()),
                Ok(None) => Some(false),
                Err(_) => None,
            };
        }
        if ext != "sc" {
            return None;
        }
        solidcraft_kernel::persistent_cache_kernel()?;
        let (file, len) = self.open_entry(path)?;
        if len > self.budget.min(max_design() as u64) {
            return Some(false);
        }
        let mut archive = match zip::ZipArchive::new(file) {
            Ok(archive) => archive,
            Err(zip::result::ZipError::Io(_)) => return None,
            Err(_) => return Some(false),
        };
        let binding_bytes = {
            let entry = match archive.by_name(BINDING) {
                Ok(entry) => entry,
                Err(zip::result::ZipError::Io(_)) => return None,
                Err(_) => return Some(false),
            };
            let mut buf = Vec::new();
            match entry.take((MAX_BINDING as u64).saturating_add(1)).read_to_end(&mut buf) {
                Ok(_) if buf.len() <= MAX_BINDING => buf,
                Ok(_) => return Some(false),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::InvalidData | std::io::ErrorKind::UnexpectedEof) => return Some(false),
                Err(_) => return None,
            }
        };
        let Ok(binding) = serde_json::from_slice::<Value>(&binding_bytes) else {
            return Some(false);
        };
        if let Some(id) = binding.get("identity") {
            let eval_matches = binding.get("evaluation").and_then(Value::as_str) == Some(native_cache::evaluation().as_str());
            return Some(*id == native_cache::identity() && eval_matches);
        }
        // Entries written by earlier versions without `"identity"` in `cache/import.json`: check
        // the identity fields of `cache/model.json` directly by streaming.
        let manifest_entry = match archive.by_name(native_cache::ENTRIES[0]) {
            Ok(entry) => entry,
            Err(zip::result::ZipError::Io(_)) => return None,
            Err(_) => return Some(false),
        };
        let limit = (native_cache::max_manifest() as u64).saturating_add(1);
        native_cache::manifest_matches_import_build(manifest_entry.take(limit))
    }

    fn remove_entry(&self, path: &Path) -> Result<bool> {
        self.check_directory()?;
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(invalid(e)),
        }
    }

    fn is_expired_other_build(modified: std::time::SystemTime, now: std::time::SystemTime) -> bool {
        now.duration_since(modified).is_ok_and(|age| age >= OTHER_BUILD_TTL)
    }

    fn prune(&self, incoming: u64, count: usize) -> Result<()> {
        let now = std::time::SystemTime::now();
        let entries = self.entries()?;
        let mut kept = Vec::new();
        for (modified, path, len) in entries {
            if !self.keep_other_builds && Self::is_expired_other_build(modified, now) && self.entry_matches_current_build(&path) == Some(false) {
                let _ = self.remove_entry(&path)?;
                continue;
            }
            kept.push((modified, path, len));
        }
        let mut size = kept.iter().fold(incoming, |n, (_, _, len)| n.saturating_add(*len));
        let mut left = kept.len();
        for (_, path, len) in kept {
            if size <= self.budget && left <= count {
                break;
            }
            let _ = self.remove_entry(&path)?;
            size = size.saturating_sub(len);
            left = left.saturating_sub(1);
        }
        Ok(())
    }

    /// Drop any managed `.sc` or `.step-import` entries in this store whose build identity does
    /// not match the running build and that have gone unused for at least [`OTHER_BUILD_TTL`],
    /// returning how many entries were removed. No-op when [`Self::keep_other_builds`] is set or
    /// persistent kernel caching is disabled.
    pub fn prune_stale(&self) -> Result<usize> {
        if self.keep_other_builds || solidcraft_kernel::persistent_cache_kernel().is_none() {
            return Ok(0);
        }
        let _writer = self.writer().lock().map_err(|_| invalid("import cache lock"))?;
        let now = std::time::SystemTime::now();
        let entries = self.entries()?;
        let mut removed = 0usize;
        for (modified, path, _) in entries {
            if Self::is_expired_other_build(modified, now) && self.entry_matches_current_build(&path) == Some(false) && self.remove_entry(&path)? {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Drop managed entries belonging to other builds or unreadable legacy formats immediately,
    /// for single-app private caches not shared with another installed binary.
    pub fn prune_other_builds_now(&self) -> Result<usize> {
        if self.keep_other_builds || solidcraft_kernel::persistent_cache_kernel().is_none() {
            return Ok(0);
        }
        let _writer = self.writer().lock().map_err(|_| invalid("import cache lock"))?;
        let entries = self.entries()?;
        let mut removed = 0usize;
        for (_, path, _) in entries {
            if self.entry_matches_current_build(&path) == Some(false) && self.remove_entry(&path)? {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Total bytes occupied by managed `.sc` and `.step-import` entries in this store.
    pub fn total_bytes(&self) -> u64 {
        self.entries().map(|entries| entries.into_iter().fold(0u64, |sum, (_, _, len)| sum.saturating_add(len))).unwrap_or(0)
    }

    pub fn clear(&self) -> Result<usize> {
        self.clear_with_bytes().map(|(count, _)| count)
    }

    /// Remove every managed entry under the writer lock and return `(removed_count, freed_bytes)`.
    pub fn clear_with_bytes(&self) -> Result<(usize, u64)> {
        self.join_pending(None);
        let _writer = self.writer().lock().map_err(|_| invalid("import cache lock"))?;
        let entries = self.entries()?;
        let mut removed = 0usize;
        let mut bytes = 0u64;
        for (_, path, len) in &entries {
            self.check_directory()?;
            match std::fs::remove_file(path) {
                Ok(()) => {
                    removed += 1;
                    bytes = bytes.saturating_add(*len);
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(invalid(err)),
            }
        }
        Ok((removed, bytes))
    }
}

/// Read the identity header prefixed to a framed `.step-import` file (`STORED_MAGIC` + u32 LE
/// length + UTF-8 identity bytes), advancing `file` to the start of the Deflate payload.
/// Returns `Ok(None)` for unframed/legacy/truncated headers and `Err(_)` for transient I/O errors.
fn read_stored_identity(file: &mut std::fs::File) -> std::io::Result<Option<Vec<u8>>> {
    let mut prefix = [0u8; 12];
    match file.read_exact(&mut prefix) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    if prefix.get(..8) != Some(STORED_MAGIC.as_slice()) {
        return Ok(None);
    }
    let Some(len_bytes) = prefix.get(8..12).and_then(|s| <[u8; 4]>::try_from(s).ok()) else {
        return Ok(None);
    };
    let Ok(id_len) = usize::try_from(u32::from_le_bytes(len_bytes)) else {
        return Ok(None);
    };
    if id_len > MAX_STORED_IDENTITY {
        return Ok(None);
    }
    let mut id = vec![0u8; id_len];
    match file.read_exact(&mut id) {
        Ok(()) => Ok(Some(id)),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(e),
    }
}

/// [`ImportCache::step_store`]: the kernel's converted imports, in the cache's folder.
struct StepStore {
    cache: ImportCache,
    identity: String,
    limit: usize,
}

impl solidcraft_kernel::ImportStore for StepStore {
    fn identity(&self) -> &str {
        &self.identity
    }

    fn read(&self, key: &str) -> Option<Vec<u8>> {
        self.cache.read_stored(key, &self.identity, self.limit)
    }

    fn write(&self, key: &str, bytes: &[u8]) {
        if let Err(e) = self.cache.write_stored(key, &self.identity, bytes) {
            log::info!("a STEP import was not kept: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREFIX: &[u8] = b"ISO-10303-21;\nHEADER;\nFILE_DESCRIPTION(('demo'),'2;1');\nFILE_NAME('part.step','";
    const SUFFIX: &[u8] = b"',('author'),('org'),'pre','sys','none');\nFILE_SCHEMA(('AUTOMOTIVE_DESIGN { 1 0 10303 214 1 1 1 1 }'));\nENDSEC;\nDATA;\n#1=CARTESIAN_POINT('P',(0.,0.,0.));\nENDSEC;\nEND-ISO-10303-21;\n";

    fn step_with_timestamp(ts: &str) -> Vec<u8> {
        [PREFIX, ts.as_bytes(), SUFFIX].concat()
    }

    #[cfg(unix)]
    #[test]
    fn viewer_cache_never_reads_writes_or_prunes_through_links() {
        use std::fs;
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let viewer = root.join("cache");
        ImportCache::set_viewer_directory(&viewer);
        let cache = ImportCache::viewer().unwrap().within("display");
        assert!(ImportCache::new(viewer.clone()).private);
        assert!(!ImportCache::new(root.join("shared")).private);
        let key = "a".repeat(64);
        let path = cache.entry(&key, STORED_EXT).unwrap();
        cache.write_stored(&key, "build", b"mesh").unwrap();
        assert_eq!(cache.read_stored(&key, "build", 4).unwrap(), b"mesh");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);

        let outside = root.join("outside");
        fs::rename(&path, &outside).unwrap();
        let original = fs::read(&outside).unwrap();
        symlink(&outside, &path).unwrap();
        assert!(cache.read_stored(&key, "build", 4).is_none());
        assert!(cache.write_stored(&key, "build", b"new").is_err());
        assert_eq!(cache.clear().unwrap(), 0);
        assert_eq!(fs::read(&outside).unwrap(), original);
        fs::remove_file(&path).unwrap();
        fs::hard_link(&outside, &path).unwrap();
        assert!(cache.read_stored(&key, "build", 4).is_none());
        fs::remove_file(&outside).unwrap();

        let moved = root.join("moved");
        fs::rename(&viewer, &moved).unwrap();
        symlink(&moved, &viewer).unwrap();
        assert!(cache.read_stored(&key, "build", 4).is_none());
        assert!(cache.write_stored(&key, "build", b"new").is_err());
        assert!(cache.prune(0, 0).is_err());
        assert!(cache.clear().is_err());
        assert_eq!(fs::read(moved.join("display").join(path.file_name().unwrap())).unwrap(), original);
    }

    #[test]
    fn key_ignores_the_file_name_timestamp() {
        let a = ImportCache::key(&step_with_timestamp("2026-12-06T14:12:52"), "part.step", &json!({}));
        let b = ImportCache::key(&step_with_timestamp("1999-01-02T03:04:05"), "part.step", &json!({}));
        assert_eq!(a, b, "a rebuild with only the FILE_NAME timestamp changed must hit the same import cache entry");
    }

    #[test]
    fn key_reacts_to_geometry_bytes() {
        let mut other = step_with_timestamp("2026-12-06T14:12:52");
        let i = other.iter().position(|b| *b == b'(').unwrap();
        other[i + 1] = b'#';
        let a = ImportCache::key(&step_with_timestamp("2026-12-06T14:12:52"), "part.step", &json!({}));
        let b = ImportCache::key(&other, "part.step", &json!({}));
        assert_ne!(a, b);
    }

    #[test]
    fn key_still_reacts_to_file_name_and_options() {
        let a = ImportCache::key(&step_with_timestamp("2026-12-06T14:12:52"), "part.step", &json!({}));
        let renamed = ImportCache::key(&step_with_timestamp("2026-12-06T14:12:52"), "other.step", &json!({}));
        assert_ne!(a, renamed);
        let with_option = ImportCache::key(&step_with_timestamp("2026-12-06T14:12:52"), "part.step", &json!({"y_up": true}));
        assert_ne!(a, with_option);
    }
}
