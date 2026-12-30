//! Lossless transfer of reference meshes for one build of the web worker or desktop viewer.
//! Each request contains immutable native definitions, never editable session state.
//! The cache and worker share the decoder. No count in a reply is trusted for allocation.
use crate::{
    doc::ModelBody,
    geom::Mesh,
    kernel::{self, api::record::Vec3},
};
use sha2::{Digest, Sha256};

pub const LIMIT: usize = 16 * 1024 * 1024;
pub const BATCH: usize = 32;
/// The desktop reads one definition at a time. Browser messages retain the 16 MiB limit.
pub const LOCAL_LIMIT: usize = 128 * 1024 * 1024;

/// Bind a cache entry to this app build and the exact ordered source bytes.
pub fn key(build: &str, input: &[u8]) -> [u8; 32] {
    Sha256::new().chain_update(b"SC-reference-v1").chain_update(build).chain_update(input).finalize().into()
}

pub fn seal(key: &[u8; 32], bytes: &[u8]) -> Vec<u8> {
    let mut entry = Sha256::new().chain_update(key).chain_update(bytes).finalize().to_vec();
    entry.extend(bytes);
    entry
}

pub fn checked<'a>(key: &[u8; 32], entry: &'a [u8]) -> Option<&'a [u8]> {
    let (sum, bytes) = entry.split_at_checked(32)?;
    (bytes.len() <= LIMIT && sum == &Sha256::new().chain_update(key).chain_update(bytes).finalize()[..]).then_some(bytes)
}

pub fn append(request: &mut Vec<u8>, body: &ModelBody) -> bool {
    let Ok(data) = kernel::encode_native_body(body.reference_body()) else { return false };
    if data.len().saturating_add(4) > LIMIT.saturating_sub(request.len()) {
        return false;
    }
    request.extend((data.len() as u32).to_le_bytes());
    request.extend(data);
    true
}

fn points(output: &mut Vec<u8>, data: &[Vec3]) {
    output.extend((data.len() as u32).to_le_bytes());
    for p in data {
        for x in [p.x, p.y, p.z] {
            output.extend(x.to_le_bytes());
        }
    }
}

fn encode(out: &mut Vec<u8>, mesh: &Mesh) {
    points(out, &mesh.positions);
    points(out, &mesh.normals);
    out.extend((mesh.triangle_count() as u32).to_le_bytes());
    for (t, f) in mesh.triangle_indices().iter().zip(&mesh.tri_face) {
        for v in t {
            out.extend(v.to_le_bytes());
        }
        out.extend(f.to_le_bytes());
    }
    out.extend((mesh.edges.len() as u32).to_le_bytes());
    for edge in &mesh.edges {
        points(out, edge);
    }
    for flags in [&mesh.seams, &mesh.smooth_edges, &mesh.sharp_edges] {
        out.extend((flags.len() as u32).to_le_bytes());
        out.extend(flags.iter().copied().map(u8::from));
    }
    out.extend((mesh.edge_faces.len() as u32).to_le_bytes());
    for faces in &mesh.edge_faces {
        out.extend((faces.len() as u32).to_le_bytes());
        for f in faces {
            out.extend(f.to_le_bytes());
        }
    }
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn word(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn number(&mut self) -> Option<f64> {
        Some(f64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn count(&mut self, width: usize, limit: usize) -> Option<usize> {
        let n = self.word()? as usize;
        (n <= limit && n.checked_mul(width)? <= self.0.len()).then_some(n)
    }
    fn points(&mut self, limit: usize) -> Option<Vec<Vec3>> {
        (0..self.count(24, limit)?).map(|_| Some(Vec3::new(self.number()?, self.number()?, self.number()?))).collect()
    }
    fn mesh(&mut self, limit: usize) -> Option<Mesh> {
        let mut mesh = Mesh { positions: self.points(limit)?, normals: self.points(limit)?, ..Mesh::default() };
        let count = self.count(16, limit)?;
        mesh.triangles.reserve_exact(count);
        mesh.tri_face.reserve_exact(count);
        for _ in 0..count {
            mesh.push_triangle([self.word()?, self.word()?, self.word()?], self.word()?);
        }
        for _ in 0..self.count(4, 100_000)? {
            mesh.edges.push(self.points(limit)?);
        }
        for flags in [&mut mesh.seams, &mut mesh.smooth_edges, &mut mesh.sharp_edges] {
            let len = self.count(1, mesh.edges.len())?;
            for &v in self.take(len)? {
                if v > 1 {
                    return None;
                }
                flags.push(v != 0);
            }
        }
        for _ in 0..self.count(4, mesh.edges.len())? {
            mesh.edge_faces.push((0..self.count(4, 2)?).map(|_| self.word()).collect::<Option<_>>()?);
        }
        Some(mesh)
    }
}

pub fn generate(input: &[u8]) -> Option<Vec<u8>> {
    if input.is_empty() || input.len() > LIMIT {
        return None;
    }
    let mut reader = Reader(input);
    let mut out = Vec::new();
    for _ in 0..BATCH {
        let len = reader.count(1, LIMIT)?;
        let body = kernel::decode_native_body(reader.take(len)?).ok()?;
        let model = ModelBody::new(String::new(), body, 0);
        let mesh = model.try_mesh_in_place().ok()?.0;
        if mesh.triangle_count() > LIMIT / 16
            || mesh.positions.len() > LIMIT / 48
            || mesh.triangle_count() != mesh.tri_face.len()
            || mesh.display_only_edges
        {
            return None;
        }
        encode(&mut out, &mesh);
        if out.len() > LIMIT {
            return None;
        }
        if reader.0.is_empty() {
            return Some(out);
        }
    }
    None
}

pub fn decode(bytes: &[u8], n: usize) -> Option<Vec<Mesh>> {
    if bytes.len() > LIMIT || !(1..=BATCH).contains(&n) {
        return None;
    }
    let mut reader = Reader(bytes);
    let meshes = (0..n).map(|_| reader.mesh(1_000_000)).collect::<Option<Vec<_>>>()?;
    reader.0.is_empty().then_some(meshes)
}

/// Only the definition that supplied the key can publish or restore its reference mesh.
pub struct LocalReference<'a> {
    key: sha2::digest::Output<Sha256>,
    model: &'a ModelBody,
}

impl<'a> LocalReference<'a> {
    /// Include the exact unplaced native record, not the placement's name or ordinal.
    pub fn new(build: &str, model: &'a ModelBody) -> Option<Self> {
        let body = model.reference_body();
        if body.is_mesh() {
            return None;
        }
        let native = kernel::encode_native_body(body).ok()?;
        let key = Sha256::new()
            .chain_update(b"SC-local-reference-v1")
            .chain_update(build)
            .chain_update(model.display_tol().to_le_bytes())
            .chain_update(native)
            .finalize();
        Some(Self { key, model })
    }

    pub fn read(&self, store: &dyn kernel::ImportStore) -> bool {
        !kernel::watch::cancelled() && store.read(&format!("{:x}", self.key)).is_some_and(|entry| self.accept(&entry))
    }

    pub fn write(&self, store: &dyn kernel::ImportStore) {
        if let Some(entry) = self.entry() {
            store.write(&format!("{:x}", self.key), &entry);
        }
    }

    /// Only retain completed triangles at the original reference tolerance.
    fn entry(&self) -> Option<Vec<u8>> {
        if !self.model.reference_ready() {
            return None;
        }
        let mesh = self.model.try_mesh_in_place().ok()?.0;
        let size = mesh.heap_bytes();
        if mesh.triangles.is_empty()
            || size > LOCAL_LIMIT
            || mesh.triangles.len() > ModelBody::LOCAL_MESH_LIMIT
            || mesh.positions.len() > ModelBody::LOCAL_MESH_LIMIT
            || mesh.triangles.len() != mesh.tri_face.len()
            || mesh.edges.len() > 100_000
            || mesh.display_only_edges
        {
            return None;
        }
        let mut entry = Vec::with_capacity(size + 32);
        entry.resize(32, 0);
        encode(&mut entry, &mesh);
        if entry.len() > LOCAL_LIMIT {
            return None;
        }
        let (sum, data) = entry.split_at_mut_checked(32)?;
        sum.copy_from_slice(&Sha256::new().chain_update(self.key).chain_update(data).finalize());
        Some(entry)
    }

    /// The checksum detects corruption and misplaced records. It does not authenticate the writer.
    fn accept(&self, entry: &[u8]) -> bool {
        let Some((sum, data)) = entry.split_at_checked(32) else { return false };
        if entry.len() > LOCAL_LIMIT || kernel::watch::cancelled() {
            return false;
        }
        if sum != &Sha256::new().chain_update(self.key).chain_update(data).finalize()[..] {
            return false;
        }
        let mut reader = Reader(data);
        let Some(mesh) = reader.mesh(ModelBody::LOCAL_MESH_LIMIT) else { return false };
        reader.0.is_empty() && !kernel::watch::cancelled() && self.model.accept_local_reference(mesh)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(width: f64) -> ModelBody {
        ModelBody::new("part".into(), kernel::box_solid(Vec3::ZERO, Vec3::new(width, 2., 3.)).unwrap(), 1)
    }

    #[test]
    fn desktop_cache_preserves_the_reference_and_rejects_other_definitions() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::io::ImportCache::new(dir.path().to_owned()).bounded_store(LOCAL_LIMIT).unwrap();
        let store = store.as_ref();
        let source = part(1.);
        let reference = LocalReference::new("build", &source).unwrap();
        reference.write(store);
        assert!(!source.reference_ready());
        let original = source.mesh_in_place().0;
        reference.write(store);
        let other = part(1.5);
        let different = LocalReference::new("build", &other).unwrap();
        assert!(!different.read(store));
        assert!(!other.reference_ready());
        assert_ne!(other.mesh_in_place().0.positions, original.positions);
        different.write(store);
        let fresh = part(1.);
        let target = LocalReference::new("build", &fresh).unwrap();
        assert!(!LocalReference::new("next", &fresh).unwrap().read(store));
        // Even a complete record moved under another definition's name must be a miss.
        let misplaced = store.read(&format!("{:x}", different.key)).unwrap();
        store.write(&format!("{:x}", target.key), &misplaced);
        assert!(!target.read(store));
        assert!(!fresh.reference_ready());
        assert_eq!(fresh.mesh_in_place().0.positions, original.positions);
        reference.write(store);
        let reopened = part(1.);
        assert!(LocalReference::new("build", &reopened).unwrap().read(store));
        assert_eq!(format!("{original:?}"), format!("{:?}", reopened.mesh_in_place().0));
    }

    #[test]
    fn desktop_cache_workers_observe_the_import_watch() {
        use crate::doc::progress;
        let source = part(1.);
        let _ = source.mesh_in_place();
        let entry = LocalReference::new("build", &source).unwrap().entry().unwrap();
        let targets = [part(1.), part(1.), part(1.)];
        let references = targets.each_ref().map(|body| LocalReference::new("build", body).unwrap());
        let stop = std::sync::Arc::new(progress::Progress::default());
        stop.cancel();
        let results = progress::watch(stop, || kernel::map_on_threads(&references, 3, |reference| reference.accept(&entry)));
        assert_eq!(results, vec![Some(false); targets.len()]);
        assert!(targets.iter().all(|body| !body.reference_ready()));
    }

    #[test]
    fn desktop_cache_corruption_never_publishes_a_partial_mesh() {
        let source = part(1.);
        let mut payload = Vec::new();
        encode(&mut payload, &source.mesh_in_place().0);
        let fresh = part(1.);
        let target = LocalReference::new("build", &fresh).unwrap();
        let id = target.key.into();
        let mut broken = seal(&id, &payload);
        broken[32] ^= 1;
        assert!(!target.accept(&broken));
        assert!(!target.accept(&broken[..31]));
        assert!(!target.accept(&seal(&id, &payload[..payload.len() - 1])));
        payload.push(0);
        assert!(!target.accept(&seal(&id, &payload)));
        payload.pop();
        payload[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(!target.accept(&seal(&id, &payload)));
        let mut mesh = (*source.mesh_in_place().0).clone();
        mesh.tri_face[0] = u32::MAX;
        payload.clear();
        encode(&mut payload, &mesh);
        assert!(!target.accept(&seal(&id, &payload)));
        mesh.tri_face[0] = 0;
        mesh.triangles[0][0] = u32::MAX;
        payload.clear();
        encode(&mut payload, &mesh);
        assert!(!target.accept(&seal(&id, &payload)));
        assert!(!fresh.reference_ready());
        assert_eq!(fresh.mesh_in_place().0.positions, source.mesh_in_place().0.positions);
    }
}
