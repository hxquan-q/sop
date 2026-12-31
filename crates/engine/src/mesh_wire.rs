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

fn mesh_origin(mesh: &Mesh) -> Vec3 {
    let Some(first) = mesh.positions.first().copied() else {
        return Vec3::ZERO;
    };
    let (mut min_pt, mut max_pt) = (first, first);
    for point in &mesh.positions[1..] {
        min_pt = Vec3::new(min_pt.x.min(point.x), min_pt.y.min(point.y), min_pt.z.min(point.z));
        max_pt = Vec3::new(max_pt.x.max(point.x), max_pt.y.max(point.y), max_pt.z.max(point.z));
    }
    Vec3::new((min_pt.x + max_pt.x) * 0.5, (min_pt.y + max_pt.y) * 0.5, (min_pt.z + max_pt.z) * 0.5)
}

fn relative_points(output: &mut Vec<u8>, data: &[Vec3], origin: Vec3) {
    output.extend((data.len() as u32).to_le_bytes());
    for point in data {
        for coord in [(point.x - origin.x) as f32, (point.y - origin.y) as f32, (point.z - origin.z) as f32] {
            output.extend(coord.to_le_bytes());
        }
    }
}

fn compact_normals(output: &mut Vec<u8>, data: &[Vec3]) {
    output.extend((data.len() as u32).to_le_bytes());
    for normal in data {
        for comp in [normal.x, normal.y, normal.z] {
            let scaled = (comp.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            output.extend(scaled.to_le_bytes());
        }
    }
}

/// Compact local display encoding: local-origin `f32` vertices/edges, `i16` quantized normals,
/// and structure-of-arrays delta-coded triangle/face indices for high deflate density.
fn encode_compact(out: &mut Vec<u8>, mesh: &Mesh) {
    let origin = mesh_origin(mesh);
    for coord in [origin.x, origin.y, origin.z] {
        out.extend(coord.to_le_bytes());
    }
    relative_points(out, &mesh.positions, origin);
    compact_normals(out, &mesh.normals);
    let tri_count = mesh.triangle_count();
    out.extend((tri_count as u32).to_le_bytes());
    let indices = mesh.triangle_indices();
    let mut prev_v0 = 0u32;
    for tri in indices {
        out.extend(tri[0].wrapping_sub(prev_v0).to_le_bytes());
        prev_v0 = tri[0];
    }
    for tri in indices {
        out.extend(tri[1].wrapping_sub(tri[0]).to_le_bytes());
    }
    for tri in indices {
        out.extend(tri[2].wrapping_sub(tri[0]).to_le_bytes());
    }
    let mut prev_face = 0u32;
    for &face in &mesh.tri_face {
        out.extend(face.wrapping_sub(prev_face).to_le_bytes());
        prev_face = face;
    }
    out.extend((mesh.edges.len() as u32).to_le_bytes());
    for edge in &mesh.edges {
        relative_points(out, edge, origin);
    }
    for flags in [&mesh.seams, &mesh.smooth_edges, &mesh.sharp_edges] {
        out.extend((flags.len() as u32).to_le_bytes());
        out.extend(flags.iter().copied().map(u8::from));
    }
    out.extend((mesh.edge_faces.len() as u32).to_le_bytes());
    for faces in &mesh.edge_faces {
        out.extend((faces.len() as u32).to_le_bytes());
        for face in faces {
            out.extend(face.to_le_bytes());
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
    fn float32(&mut self) -> Option<f32> {
        let value = f32::from_le_bytes(self.take(4)?.try_into().ok()?);
        value.is_finite().then_some(value)
    }
    fn signed16(&mut self) -> Option<i16> {
        Some(i16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn count(&mut self, width: usize, limit: usize) -> Option<usize> {
        let n = self.word()? as usize;
        (n <= limit && n.checked_mul(width)? <= self.0.len()).then_some(n)
    }
    fn points(&mut self, limit: usize) -> Option<Vec<Vec3>> {
        (0..self.count(24, limit)?).map(|_| Some(Vec3::new(self.number()?, self.number()?, self.number()?))).collect()
    }
    fn relative_points(&mut self, limit: usize, origin: Vec3) -> Option<Vec<Vec3>> {
        let count = self.count(12, limit)?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let dx = self.float32()? as f64;
            let dy = self.float32()? as f64;
            let dz = self.float32()? as f64;
            out.push(Vec3::new(origin.x + dx, origin.y + dy, origin.z + dz));
        }
        Some(out)
    }
    fn compact_normals(&mut self, limit: usize) -> Option<Vec<Vec3>> {
        let count = self.count(6, limit)?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let nx = self.signed16()? as f64 / 32767.0;
            let ny = self.signed16()? as f64 / 32767.0;
            let nz = self.signed16()? as f64 / 32767.0;
            let norm = (nx * nx + ny * ny + nz * nz).sqrt();
            if norm > 0.0 {
                out.push(Vec3::new(nx / norm, ny / norm, nz / norm));
            } else {
                out.push(Vec3::ZERO);
            }
        }
        Some(out)
    }
    fn mesh_compact(&mut self, limit: usize) -> Option<Mesh> {
        let ox = self.number()?;
        let oy = self.number()?;
        let oz = self.number()?;
        if !(ox.is_finite() && oy.is_finite() && oz.is_finite()) {
            return None;
        }
        let origin = Vec3::new(ox, oy, oz);
        let positions = self.relative_points(limit, origin)?;
        let normals = self.compact_normals(limit)?;
        let mut mesh = Mesh { positions, normals, ..Mesh::default() };
        let count = self.count(16, limit)?;
        let mut v0_list = Vec::with_capacity(count);
        let mut prev_v0 = 0u32;
        for _ in 0..count {
            prev_v0 = prev_v0.wrapping_add(self.word()?);
            v0_list.push(prev_v0);
        }
        let mut v1_list = Vec::with_capacity(count);
        for &v0 in &v0_list {
            v1_list.push(v0.wrapping_add(self.word()?));
        }
        let mut v2_list = Vec::with_capacity(count);
        for &v0 in &v0_list {
            v2_list.push(v0.wrapping_add(self.word()?));
        }
        mesh.triangles.reserve_exact(count);
        mesh.tri_face.reserve_exact(count);
        let mut prev_face = 0u32;
        for idx in 0..count {
            prev_face = prev_face.wrapping_add(self.word()?);
            mesh.push_triangle([v0_list[idx], v1_list[idx], v2_list[idx]], prev_face);
        }
        for _ in 0..self.count(4, 100_000)? {
            mesh.edges.push(self.relative_points(limit, origin)?);
        }
        for flags in [&mut mesh.seams, &mut mesh.smooth_edges, &mut mesh.sharp_edges] {
            let len = self.count(1, mesh.edges.len())?;
            for &flag in self.take(len)? {
                if flag > 1 {
                    return None;
                }
                flags.push(flag != 0);
            }
        }
        for _ in 0..self.count(4, mesh.edges.len())? {
            mesh.edge_faces.push((0..self.count(4, 2)?).map(|_| self.word()).collect::<Option<_>>()?);
        }
        Some(mesh)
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
            .chain_update(b"SC-local-reference-v2")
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
        let mut entry = Vec::with_capacity(size / 2 + 64);
        entry.resize(32, 0);
        encode_compact(&mut entry, &mesh);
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
        let Some(mesh) = reader.mesh_compact(ModelBody::LOCAL_MESH_LIMIT) else { return false };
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
        let restored = reopened.mesh_in_place().0;
        assert_eq!(restored.triangles, original.triangles);
        assert_eq!(restored.tri_face, original.tri_face);
        assert_eq!(restored.seams, original.seams);
        assert_eq!(restored.smooth_edges, original.smooth_edges);
        assert_eq!(restored.sharp_edges, original.sharp_edges);
        assert_eq!(restored.edge_faces, original.edge_faces);
        assert_eq!(restored.edges.len(), original.edges.len());
        assert_eq!(restored.positions.len(), original.positions.len());
        for (left, right) in restored.positions.iter().zip(&original.positions) {
            assert!((left.x - right.x).abs() <= 1e-6 && (left.y - right.y).abs() <= 1e-6 && (left.z - right.z).abs() <= 1e-6);
        }
        for (left, right) in restored.normals.iter().zip(&original.normals) {
            assert!((left.x - right.x).abs() <= 1e-4 && (left.y - right.y).abs() <= 1e-4 && (left.z - right.z).abs() <= 1e-4);
        }
    }

    #[test]
    fn desktop_cache_compact_encoding_shrinks_and_preserves_curved_geometry() {
        let body = kernel::cylinder(Vec3::new(1000.0, 2000.0, 3000.0), Vec3::new(0.0, 0.0, 1.0), 12.5, 40.0).unwrap();
        let source = ModelBody::new("cyl".into(), body.clone(), 1);
        let original = source.mesh_in_place().0;
        let mut raw_v1 = Vec::new();
        encode(&mut raw_v1, &original);
        let mut compact_v2 = Vec::new();
        encode_compact(&mut compact_v2, &original);
        assert!(
            compact_v2.len() * 100 < raw_v1.len() * 65,
            "expected compact payload ({}) to be significantly smaller than v1 ({})",
            compact_v2.len(),
            raw_v1.len()
        );
        let dir = tempfile::tempdir().unwrap();
        let store = crate::io::ImportCache::new(dir.path().to_owned()).with_compression(4).bounded_store(LOCAL_LIMIT).unwrap();
        LocalReference::new("build", &source).unwrap().write(store.as_ref());
        let reopened = ModelBody::new("cyl".into(), body, 1);
        assert!(LocalReference::new("build", &reopened).unwrap().read(store.as_ref()));
        let restored = reopened.mesh_in_place().0;
        assert_eq!(restored.triangles, original.triangles);
        assert_eq!(restored.tri_face, original.tri_face);
        assert_eq!(restored.edges.len(), original.edges.len());
        for (left, right) in restored.positions.iter().zip(&original.positions) {
            assert!((left.x - right.x).abs() <= 1e-4 && (left.y - right.y).abs() <= 1e-4 && (left.z - right.z).abs() <= 1e-4);
        }
        for (left, right) in restored.normals.iter().zip(&original.normals) {
            let dot = left.x * right.x + left.y * right.y + left.z * right.z;
            assert!(dot >= 0.999_99, "normal drift too large: dot={dot}");
        }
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
        encode_compact(&mut payload, &source.mesh_in_place().0);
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
        let saved_origin = payload[0..8].to_vec();
        payload[0..8].copy_from_slice(&f64::NAN.to_le_bytes());
        assert!(!target.accept(&seal(&id, &payload)));
        payload[0..8].copy_from_slice(&saved_origin);
        payload[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(!target.accept(&seal(&id, &payload)));
        let mut mesh = (*source.mesh_in_place().0).clone();
        mesh.tri_face[0] = u32::MAX;
        payload.clear();
        encode_compact(&mut payload, &mesh);
        assert!(!target.accept(&seal(&id, &payload)));
        mesh.tri_face[0] = 0;
        mesh.triangles[0][0] = u32::MAX;
        payload.clear();
        encode_compact(&mut payload, &mesh);
        assert!(!target.accept(&seal(&id, &payload)));
        assert!(!fresh.reference_ready());
        assert_eq!(fresh.mesh_in_place().0.positions, source.mesh_in_place().0.positions);
    }
}
