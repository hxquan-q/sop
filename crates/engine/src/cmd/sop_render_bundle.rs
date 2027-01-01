//! An immutable scene shared by colour and unlit identification passes.

use std::collections::BTreeMap;

use cad_values::Vec3;
use serde_json::Value;
use solidcraft_viewport::{Camera, Rgb, Scene, SceneLine, SceneMesh};

use super::CommandSpec;
use super::sop_export_preview::{output_directory, publish};
use crate::params::bad;
use crate::schema::sop_render_bundle::{RenderBundleParams, RenderBundleResult};
use crate::schema::{TypedContract, output_schema_for};
use crate::sop_manifest::{Leaf, Manifest};
use crate::{EngineError, Result, Session};

const CONTRACT: TypedContract<RenderBundleParams> = TypedContract::new();
const COMMAND: &str = "sop.render_bundle";

pub static COMMANDS: &[CommandSpec] = &[CommandSpec::new(COMMAND, "Identified Picture Bundle", crate::checked!("sop.render_bundle", run))
    .icon("render_image")
    .noundo()
    .enabled(|_| {
        if crate::capture::has_identified_renderer() {
            Ok(())
        } else {
            Err("sop.render_bundle requires a host with a hardware GPU identification renderer".into())
        }
    })
    .contract(&CONTRACT)
    .output(output_schema_for::<RenderBundleResult>)
    .params("{camera,width,height,visible:[{occurrence_path,rgb_srgb}],out_dir} → RGB color.png, RGB24 id.png and instances.json; hardware GPU only, one scene/camera, no section or transparency; out_dir must not exist")];

#[derive(serde::Serialize)]
struct Instance<'a> {
    instance_id: u32,
    #[serde(flatten)]
    leaf: &'a Leaf,
    rgb_srgb: [u8; 3],
}

fn run(s: &mut Session, value: &Value) -> Result<Value> {
    let p: RenderBundleParams = serde_json::from_value(value.clone()).map_err(|e| bad(COMMAND, e.to_string()))?;
    let cam = camera(&p)?;
    if !(16..=8192).contains(&p.width) || !(16..=8192).contains(&p.height) {
        return Err(bad(COMMAND, "width and height must be 16 to 8192 pixels"));
    }
    if p.visible.is_empty() || p.visible.len() > 0x00ff_fffe {
        return Err(bad(COMMAND, "visible must contain 1 to 16777214 leaf occurrences"));
    }
    let out = output_directory(COMMAND, &p.out_dir)?;
    let mut styles = BTreeMap::new();
    for style in &p.visible {
        if styles.insert(style.occurrence_path.as_str(), style.rgb_srgb).is_some() {
            return Err(bad(COMMAND, format!("duplicate occurrence_path `{}`", style.occurrence_path)));
        }
    }
    crate::sop_manifest::with_snapshot(s, |_, _, world, manifest| {
        let (scene, instances) = identified_scene(world, &manifest, &styles, &cam, f64::from(p.width) / f64::from(p.height))?;
        let ids: Vec<_> = instances.iter().map(|instance| instance.instance_id).collect();
        let picture = crate::capture::identified(&scene, &ids, &cam, p.width, p.height).map_err(EngineError::Other)?;
        let color = out.join("color.png");
        let id = out.join("id.png");
        let map = out.join("instances.json");
        let rgb = rgb_png(p.width, p.height, picture.color_rgba)?;
        let mask = rgb_png(p.width, p.height, picture.id_rgba)?;
        let bytes = serde_json::to_vec_pretty(&instances).map_err(|e| EngineError::Other(e.to_string()))?;
        publish(COMMAND, out, &[(&color, &rgb), (&id, &mask), (&map, &bytes)])?;
        let result = RenderBundleResult {
            out_dir: p.out_dir.clone(),
            color: color.to_string_lossy().into_owned(),
            id: id.to_string_lossy().into_owned(),
            instances: map.to_string_lossy().into_owned(),
            width: p.width,
            height: p.height,
            renderer: picture.renderer.into(),
            adapter: picture.adapter,
            samples: picture.samples,
            warnings: manifest.warnings,
        };
        serde_json::to_value(result).map_err(|e| EngineError::Other(e.to_string()))
    })
}

fn identified_scene<'a>(
    world: &solidcraft_doc::ModelState,
    manifest: &'a Manifest,
    styles: &BTreeMap<&str, [u8; 3]>,
    cam: &Camera,
    aspect: f64,
) -> Result<(Scene, Vec<Instance<'a>>)> {
    if manifest.leaves.len() > 0x00ff_fffe {
        return Err(bad(COMMAND, "manifest exceeds the RGB24 instance ID range"));
    }
    // The sorted full manifest sets the IDs, even in a picture of a single occurrence.
    let mut instances = Vec::with_capacity(styles.len());
    for (&path, &rgb_srgb) in styles {
        let index = manifest
            .leaves
            .binary_search_by(|leaf| leaf.occurrence_path.as_str().cmp(path))
            .map_err(|_| bad(COMMAND, format!("unknown occurrence_path `{path}`")))?;
        instances.push(Instance { instance_id: index as u32 + 1, leaf: &manifest.leaves[index], rgb_srgb });
    }
    let bodies = world.bodies_by_name();
    let white = Rgb(255, 255, 255);
    let mut scene = Scene { background: Some((white, white)), supersample: Some(1), radius: 1.0, ..Default::default() };
    // Orthographic clipping only needs depth. A distant part to the side must not
    // use up the depth precision between nearly touching front and back parts.
    let (right, up, back) = cam.basis();
    let h = cam.half_height();
    let w = h * aspect;
    // The separating directions of a projected box and a rectangle are the two
    // screen axes and normals to the three projected box edges, even with roll.
    let normal = |x: f64, y: f64| (up * x - right * y, w * y.abs() + h * x.abs());
    let axes = [(right, w), (up, h), normal(right.x, up.x), normal(right.y, up.y), normal(right.z, up.z)];
    for instance in &instances {
        let leaf = instance.leaf;
        let body = bodies.get(leaf.world_name.as_str()).ok_or_else(|| EngineError::Other(format!("missing world body `{}`", leaf.world_name)))?;
        let mesh = crate::view::picture_mesh(body)?;
        if mesh.positions.is_empty() || mesh.triangle_count() == 0 {
            return Err(EngineError::Other(format!("no display triangles for `{}`", leaf.occurrence_path)));
        }
        let bounds = leaf.bbox.as_ref().ok_or_else(|| EngineError::Other(format!("missing bounds for `{}`", leaf.occurrence_path)))?;
        let span = |axis| cad_geom::vec_geom::span_along(bounds.min.into(), bounds.max.into(), cam.target, axis);
        let [near, far] = span(back);
        if !near.is_finite() || !far.is_finite() {
            return Err(EngineError::Other(format!("nonfinite camera bounds for `{}`", leaf.occurrence_path)));
        }
        let reach = near.abs().max(far.abs());
        if reach > scene.radius
            && axes.iter().all(|&(axis, half)| {
                let [lo, hi] = span(axis);
                lo <= half && hi >= -half
            })
        {
            // A world box can straddle the image edge while its entire curved
            // surface is outside. Tighten only distant, partially clipped bounds.
            let straddles = |axis, half: f64| {
                let [lo, hi] = span(axis);
                lo < -half || hi > half
            };
            let in_frame = if reach > cam.distance && (straddles(right, w) || straddles(up, h)) {
                let b = solidcraft_kernel::transform_matrix(&body.body, cam.view().0)?.exact_bounds()?;
                b.min.x <= w && b.max.x >= -w && b.min.y <= h && b.max.y >= -h
            } else {
                true
            };
            if in_frame {
                scene.radius = reach;
            }
        }
        let [r, g, b] = instance.rgb_srgb;
        let closed = body.is_closed();
        let sides = if closed { cad_geom::edge_sides::edge_sides(&mesh) } else { Vec::new() };
        for (index, edge) in mesh.edges.iter().enumerate() {
            if mesh.shaded_edge_visible(index) {
                scene.lines.push(SceneLine {
                    points: edge.clone(),
                    color: Rgb(45, 45, 45),
                    alpha: 1.0,
                    width: 1.2,
                    on_top: false,
                    motion_slot: 0,
                    sides: sides.get(index).copied().flatten(),
                });
            }
        }
        scene.meshes.push(SceneMesh { closed, ..SceneMesh::solid(mesh, Rgb(r, g, b)) });
    }
    Ok((scene, instances))
}

fn camera(p: &RenderBundleParams) -> Result<Camera> {
    let c = &p.camera;
    let cam = Camera {
        target: Vec3::new(c.target[0], c.target[1], c.target[2]),
        yaw: c.yaw,
        pitch: c.pitch,
        roll: c.roll,
        distance: c.distance,
        fov: c.fov,
        up: solidcraft_viewport::UpAxis::Z,
        frame: None,
    };
    if !cam.is_valid() || c.fov != 0.0 || c.pitch.abs() > std::f64::consts::FRAC_PI_2 {
        return Err(bad(COMMAND, "camera requires finite values, positive distance, pitch within ±pi/2 and fov 0"));
    }
    Ok(cam)
}

fn rgb_png(width: u32, height: u32, rgba: Vec<u8>) -> Result<Vec<u8>> {
    let image = image::RgbaImage::from_raw(width, height, rgba).ok_or_else(|| EngineError::Other("incorrect RGBA pixel count".into()))?;
    let rgb = image::DynamicImage::ImageRgba8(image).to_rgb8();
    let mut bytes = std::io::Cursor::new(Vec::new());
    rgb.write_to(&mut bytes, image::ImageFormat::Png).map_err(|e| EngineError::Other(e.to_string()))?;
    Ok(bytes.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request(path: &str, directory: &str) -> Value {
        json!({
            "camera": {"target":[0.,0.,0.],"yaw":0.,"pitch":0.,"distance":20.,"fov":0.},
            "width":161,"height":97,"visible":[{"occurrence_path":path,"rgb_srgb":[64,104,200]}],"out_dir":directory
        })
    }

    #[test]
    fn sop_bundle_ids_stay_in_full_manifest_order_for_a_filtered_view() {
        let mut s = Session::default();
        for x in [0, 10] {
            s.execute("solid.box", &json!({"corner":[x,0,0],"length":2,"width":3,"height":4,"operation":"new"})).unwrap();
        }
        let m = crate::sop_manifest::snapshot(&mut s).unwrap();
        assert_eq!(m.leaves.len(), 2);
        let path = m.leaves[1].occurrence_path.as_str();
        let p: RenderBundleParams = serde_json::from_value(request(path, "out")).unwrap();
        let cam = camera(&p).unwrap();
        assert_eq!(cam.roll, 0.0);
        let world = s.world_state().unwrap();
        let styles = BTreeMap::from([(path, [64, 104, 200])]);
        let (scene, shown) = identified_scene(&world, &m, &styles, &cam, 1.).unwrap();
        assert_eq!(scene.meshes.len(), 1);
        assert_eq!(scene.supersample, Some(1));
        assert_eq!(shown[0].instance_id, 2);
        assert_eq!(shown[0].leaf.occurrence_path, path);
        let data = serde_json::to_value(shown).unwrap();
        assert_eq!(data[0]["rgb_srgb"], json!([64, 104, 200]));
        assert_eq!(data[0]["body_key"], m.leaves[1].body_key);
    }

    #[test]
    fn sop_bundle_a_distant_part_to_the_side_does_not_reduce_depth_precision() {
        let mut s = Session::default();
        for (x, y) in [(0, 0), (131072, 0), (131072, 131072)] {
            s.execute("solid.box", &json!({"corner":[x,y,0],"length":2,"width":3,"height":4,"operation":"new"})).unwrap();
        }
        let m = crate::sop_manifest::snapshot(&mut s).unwrap();
        let cam = Camera { yaw: 0., pitch: 0., distance: 5., fov: 0., ..Default::default() };
        let world = s.world_state().unwrap();
        let mut styles = BTreeMap::new();
        let mut radii = Vec::new();
        for leaf in &m.leaves {
            styles.insert(leaf.occurrence_path.as_str(), [64, 104, 200]);
            radii.push(identified_scene(&world, &m, &styles, &cam, 1.).unwrap().0.radius);
        }
        assert_eq!(radii.len(), 3);
        assert!(radii.iter().all(|r| (*r - radii[0]).abs() < 1e-6 && *r < 4.));
    }

    #[test]
    fn sop_bundle_uses_all_projected_axes_for_a_rolled_camera() {
        let mut s = Session::default();
        s.execute("solid.box", &json!({"corner":[-1,0,-1],"length":2,"width":0.003,"height":2,"operation":"new"})).unwrap();
        s.execute("solid.box", &json!({"corner":[4,131072,-6],"length":2,"width":3,"height":12,"operation":"new"})).unwrap();
        s.execute("solid.sphere", &json!({"center":[3,131072,3],"radius":2,"operation":"new"})).unwrap();
        let m = crate::sop_manifest::snapshot(&mut s).unwrap();
        let cam = Camera { yaw: 0., pitch: 0., roll: std::f64::consts::FRAC_PI_4, distance: 5., fov: 0., ..Default::default() };
        let world = s.world_state().unwrap();
        let styles = m.leaves.iter().map(|l| (l.occurrence_path.as_str(), [121, 122, 124])).collect();
        let (scene, ids) = identified_scene(&world, &m, &styles, &cam, 1.).unwrap();
        assert_eq!(ids.len(), 3);
        assert!(scene.radius < 2.);
        // A wide enough view must keep the distant parts' depth.
        assert!(identified_scene(&world, &m, &styles, &cam, 6.).unwrap().0.radius > 131072.);
    }

    #[test]
    fn sop_bundle_bad_camera_or_ambiguous_input_leaves_no_attempt_and_no_keys() {
        let temp = crate::tests::Folder::new("sop-bad-bundle");
        let mut s = Session::default();
        s.execute("solid.box", &json!({"length":2,"width":3,"height":4})).unwrap();
        let output = temp.path("attempt");
        let base = request("unknown", &output);
        let mut duplicate = base.clone();
        duplicate["visible"] = json!([base["visible"][0], base["visible"][0]]);
        let info = crate::find_command(COMMAND).unwrap().info(&s);
        assert_eq!(info.enabled, crate::capture::has_identified_renderer());
        if !info.enabled {
            assert!(s.execute(COMMAND, &base).unwrap_err().to_string().contains("hardware GPU"));
        }
        assert!(run(&mut s, &duplicate).unwrap_err().to_string().contains("duplicate occurrence_path"));
        assert!(run(&mut s, &base).unwrap_err().to_string().contains("unknown occurrence_path"));
        for (key, value) in [("pitch", json!(2.)), ("distance", json!(0.)), ("fov", json!(0.1)), ("up", json!("x"))] {
            let mut v = base.clone();
            v["camera"][key] = value;
            assert!(run(&mut s, &v).is_err());
        }
        assert!(!std::path::Path::new(&output).exists());
        assert_eq!(s.doc.metadata.next_body_key(), None);
    }
}
