//! Exports Garry's Mod's viewmodel arms as a glTF rig to animate in Blender.
//!
//! The file holds the arms' armature (Valve's bone names and hierarchy), the
//! arms themselves as a skinned reference mesh named `bmod_ref_arms` (BMod
//! skips it when converting), and a camera where the player's eye is. The
//! armature is posed like a frame of an existing viewmodel animation, so the
//! arms start in view, and that pose is also an `idle` action with every bone
//! keyed: Blender's exporter puts bones an action doesn't key back in their
//! rest pose (an A-pose, out of view), so actions are best made by copying it.
//!
//! Axes match BMod's import: Blender's axes are Source's (+X forward, +Z up),
//! and units are Source units divided by the scale (metres by default).

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use glam::{Affine3A, Quat, Vec3, Vec3A};
use serde_json::{Value, json};

use crate::compiler::{ToolPaths, gmod_root};
use crate::skeleton::Skeleton;
use crate::valve::{GameFs, material, mdl::Mdl, vtx, vvd};
use crate::Logger;

/// Hands used when none are chosen: the default citizen arms.
pub const DEFAULT_ARMS: &str = "c_arms_citizen";
/// Default viewmodel field of view, as in `SWEP.ViewModelFOV`.
pub const DEFAULT_VIEWMODEL_FOV: f32 = 54.0;
/// Pose used when none is chosen: GMod's fists idle, with both hands raised in
/// view. (Most weapon idles, such as the crowbar's, keep the hands below the
/// bottom of the screen; that is a good pose for one-handed grips.)
pub const DEFAULT_POSE: (&str, &str) = ("c_arms_animations", "fists_idle_01");

/// The arms' bone the weapon is held by; world models are built on it.
pub const RIGHT_HAND: &str = "ValveBiped.Bip01_R_Hand";

#[derive(Clone, Debug)]
pub struct RigOptions {
    /// Arms model under `models/weapons/`, without `.mdl`.
    pub arms: String,
    /// Viewmodel (under `models/weapons/`, without `.mdl`) and sequence whose
    /// first frame poses the arms; `None` leaves them in their rest pose.
    pub pose: Option<(String, String)>,
    /// Frame of the pose sequence to use (0 is the first).
    pub pose_frame: usize,
    /// Horizontal field of view in degrees at 4:3, like `SWEP.ViewModelFOV`.
    pub fov: f32,
    /// Source units per exported unit (39.37 for metres).
    pub scale: f32,
}

impl Default for RigOptions {
    fn default() -> Self {
        Self {
            arms: DEFAULT_ARMS.into(),
            pose: Some((DEFAULT_POSE.0.into(), DEFAULT_POSE.1.into())),
            pose_frame: 0,
            fov: DEFAULT_VIEWMODEL_FOV,
            scale: crate::convert::DEFAULT_SCALE,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RigSummary {
    pub bones: usize,
    pub triangles: usize,
    pub textures: usize,
}

fn open_fs(tools: &ToolPaths) -> Result<GameFs> {
    GameFs::gmod(&gmod_root(tools)?)
}

fn read_mdl(fs: &GameFs, name: &str) -> Result<Mdl> {
    let path = format!("models/weapons/{name}.mdl");
    Mdl::parse(&fs.require(&path)?).with_context(|| format!("failed to read {path}"))
}

/// Valve's rest pose for the arms' bones, in Source units: what a viewmodel's
/// bones must match for the player's hands to merge onto them cleanly.
pub fn arms_rest(tools: &ToolPaths, arms: &str) -> Result<Skeleton> {
    Ok(read_mdl(&open_fs(tools)?, arms)?.skeleton())
}

/// Writes the rig to `out` (a `.glb` file).
pub fn export_rig(tools: &ToolPaths, opts: &RigOptions, out: &Path, log: Logger) -> Result<RigSummary> {
    export_rig_from(&open_fs(tools)?, opts, out, log)
}

/// Like [`export_rig`], reading models from `fs`.
pub fn export_rig_from(fs: &GameFs, opts: &RigOptions, out: &Path, log: Logger) -> Result<RigSummary> {
    if !(opts.scale.is_finite() && opts.scale > 0.0) {
        bail!("scale must be a positive number");
    }
    if !(opts.fov > 1.0 && opts.fov < 179.0) {
        bail!("field of view must be between 1 and 179 degrees");
    }
    let base = format!("models/weapons/{}", opts.arms);
    log(&format!("reading {base}.mdl"));
    let arms = read_mdl(fs, &opts.arms)?;
    let verts = vvd::parse(&fs.require(&format!("{base}.vvd"))?).context("failed to read the arms' .vvd")?;
    let meshes = vtx::parse(&fs.require(&format!("{base}.dx90.vtx"))?).context("failed to read the arms' .dx90.vtx")?;

    // --- Pose: the arms' rest, with bones moved as in the chosen animation's first frame ---
    let mut locals: Vec<Affine3A> = arms.bones.iter().map(|b| Affine3A::from_rotation_translation(b.quat, b.pos)).collect();
    if let Some((model, sequence)) = &opts.pose {
        let source = read_mdl(fs, model)?;
        let seq = source
            .sequences
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(sequence))
            .with_context(|| format!("{model} has no sequence '{sequence}'"))?;
        let frame = source.frame(&source.animations[seq.animation], opts.pose_frame)?;
        let mut moved = 0;
        for (i, bone) in arms.bones.iter().enumerate() {
            if let Some(j) = source.bones.iter().position(|b| b.name == bone.name) {
                locals[i] = frame[j];
                moved += 1;
            }
        }
        log(&format!("posed {moved} bones like frame {} of {model} '{}'", opts.pose_frame, seq.name));
    }
    let pose = arms.posed(&locals);
    let bind = arms.reference_pose()?;

    // --- Geometry, one primitive per material (default skin, first model of each body part) ---
    let mut prims: Vec<(String, Vec<u32>)> = Vec::new();
    for m in &meshes {
        if m.model != 0 {
            continue;
        }
        let model = &arms.body_parts[m.body_part].models[m.model];
        let mesh = model.meshes.get(m.mesh).context("VTX mesh missing from the MDL")?;
        let name = arms.material(mesh).unwrap_or("arms").to_string();
        let start = (model.vertex_start + mesh.vertex_offset) as u32;
        let indices = match prims.iter_mut().find(|(n, _)| *n == name) {
            Some((_, idx)) => idx,
            None => {
                prims.push((name, Vec::new()));
                &mut prims.last_mut().unwrap().1
            }
        };
        // Source winds clockwise; glTF counter-clockwise.
        for t in &m.triangles {
            indices.extend([t[0], t[2], t[1]].map(|i| start + i as u32));
        }
    }
    let triangles = prims.iter().map(|(_, i)| i.len() / 3).sum();
    if triangles == 0 {
        bail!("{base} has no triangles");
    }

    // --- Write ---
    let to_gltf = |t: Affine3A| -> Affine3A {
        let t = Affine3A::from_mat3_translation(t.matrix3.into(), Vec3::from(t.translation) / opts.scale);
        SOURCE_TO_Y_UP * t * SOURCE_TO_Y_UP.inverse()
    };
    let mut glb = Glb::default();
    let n = arms.bones.len();
    let mut nodes: Vec<Value> = vec![json!({"name": "Armature"})];
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
    let mut idle = json!({"name": "idle", "samplers": [], "channels": []});
    let time = opts.pose.is_some().then(|| glb.accessor(bytemuck(&[0.0f32]), 1, "SCALAR", FLOAT, Some((vec![0.0], vec![0.0]))));
    for (i, bone) in arms.bones.iter().enumerate() {
        let local = to_gltf(match bone.parent {
            Some(p) => pose[p].inverse() * pose[i],
            None => pose[i],
        });
        let (_, r, t) = local.to_scale_rotation_translation();
        let (t, r) = (t.to_array(), r.normalize().to_array());
        nodes.push(json!({"name": bone.name, "translation": t, "rotation": r}));
        children[bone.parent.map_or(0, |p| p + 1)].push(i + 1);
        if let Some(time) = time {
            for (path, value, kind) in [("translation", &t[..], "VEC3"), ("rotation", &r[..], "VEC4")] {
                let output = glb.accessor(bytemuck(value), 1, kind, FLOAT, None);
                let samplers = idle["samplers"].as_array_mut().unwrap();
                samplers.push(json!({"input": time, "output": output, "interpolation": "LINEAR"}));
                let sampler = samplers.len() - 1;
                idle["channels"].as_array_mut().unwrap().push(json!({"sampler": sampler, "target": {"node": i + 1, "path": path}}));
            }
        }
    }
    let mesh_node = nodes.len();
    children[0].push(mesh_node);
    nodes.push(json!({"name": "bmod_ref_arms", "mesh": 0, "skin": 0}));
    let camera_node = nodes.len();
    // glTF cameras look down -Z with +Y up; turn that to +X (Source's forward).
    let look = Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2);
    nodes.push(json!({"name": "viewmodel_camera", "camera": 0, "rotation": look.to_array()}));
    for (node, kids) in nodes.iter_mut().zip(&children) {
        if !kids.is_empty() {
            node["children"] = json!(kids);
        }
    }

    let ibms: Vec<f32> = bind.iter().flat_map(|&t| glam::Mat4::from(to_gltf(t).inverse()).to_cols_array()).collect();
    let ibm = glb.accessor(bytemuck(&ibms), n, "MAT4", FLOAT, None);

    let mut primitives = Vec::new();
    let mut materials = Vec::new();
    let mut textures = 0;
    for (name, indices) in &prims {
        // Vertices used by this primitive, renumbered from 0.
        let mut remap: HashMap<u32, u32> = HashMap::new();
        let mut used = Vec::new();
        let local: Vec<u32> = indices
            .iter()
            .map(|&i| {
                *remap.entry(i).or_insert_with(|| {
                    used.push(i as usize);
                    used.len() as u32 - 1
                })
            })
            .collect();
        let get = |i: usize| verts.get(i).context("triangle uses a vertex the .vvd doesn't have");
        let mut pos = Vec::with_capacity(used.len() * 3);
        let mut nrm = Vec::with_capacity(used.len() * 3);
        let mut uv = Vec::with_capacity(used.len() * 2);
        let mut joints: Vec<u16> = Vec::with_capacity(used.len() * 4);
        let mut weights = Vec::with_capacity(used.len() * 4);
        for &i in &used {
            let v = get(i)?;
            pos.extend(SOURCE_TO_Y_UP.transform_point3(v.pos / opts.scale).to_array());
            nrm.extend(SOURCE_TO_Y_UP.transform_vector3(v.normal).normalize_or_zero().to_array());
            uv.extend(v.uv);
            let mut j = [0u16; 4];
            let mut w = [0f32; 4];
            for (k, (bone, weight)) in v.links.iter().enumerate() {
                j[k] = bone;
                w[k] = weight;
            }
            joints.extend(j);
            weights.extend(w);
        }
        let (min, max) = bounds(&pos);
        let attributes = json!({
            "POSITION": glb.accessor(bytemuck(&pos), used.len(), "VEC3", FLOAT, Some((min, max))),
            "NORMAL": glb.accessor(bytemuck(&nrm), used.len(), "VEC3", FLOAT, None),
            "TEXCOORD_0": glb.accessor(bytemuck(&uv), used.len(), "VEC2", FLOAT, None),
            "JOINTS_0": glb.accessor(bytemuck(&joints), used.len(), "VEC4", UNSIGNED_SHORT, None),
            "WEIGHTS_0": glb.accessor(bytemuck(&weights), used.len(), "VEC4", FLOAT, None),
        });
        let indices = glb.accessor(bytemuck(&local), local.len(), "SCALAR", UNSIGNED_INT, None);
        primitives.push(json!({"attributes": attributes, "indices": indices, "material": materials.len()}));

        let mut mat = json!({"name": name, "pbrMetallicRoughness": {"metallicFactor": 0.0, "roughnessFactor": 1.0}});
        match texture_png(fs, &arms, name) {
            Ok(png) => {
                let image = glb.image(&png);
                mat["pbrMetallicRoughness"]["baseColorTexture"] = json!({"index": image});
                textures += 1;
            }
            Err(e) => log(&format!("note: no texture for {name}: {e:#}")),
        }
        materials.push(mat);
    }

    let yfov = 2.0 * ((opts.fov.to_radians() / 2.0).tan() * 0.75).atan();
    let mut doc = json!({
        "asset": {"version": "2.0", "generator": "BMod"},
        "scene": 0,
        "scenes": [{"name": "viewmodel", "nodes": [0, camera_node]}],
        "nodes": nodes,
        "meshes": [{"name": "bmod_ref_arms", "primitives": primitives}],
        "skins": [{"joints": (1..=n).collect::<Vec<_>>(), "inverseBindMatrices": ibm}],
        "cameras": [{"name": "viewmodel_camera", "type": "perspective",
                     "perspective": {"yfov": yfov, "znear": 0.01, "zfar": 100.0, "aspectRatio": 16.0 / 9.0}}],
        "materials": materials,
    });
    if time.is_some() {
        doc["animations"] = json!([idle]);
    }
    std::fs::write(out, glb.finish(doc)?).with_context(|| format!("failed to write {}", out.display()))?;
    log(&format!("wrote {}: {n} bones, {triangles} triangles, {textures} texture(s)", out.display()));
    Ok(RigSummary { bones: n, triangles, textures })
}

/// Source (Z-up) to glTF (Y-up): the inverse of the import's axis change.
const SOURCE_TO_Y_UP: Affine3A = Affine3A::from_cols(Vec3A::X, Vec3A::NEG_Z, Vec3A::Y, Vec3A::ZERO);

/// The material's base texture as PNG.
fn texture_png(fs: &GameFs, mdl: &Mdl, name: &str) -> Result<Vec<u8>> {
    let texture = mdl
        .cd_textures
        .iter()
        .map(|dir| format!("{}{name}", dir.replace('\\', "/")))
        .find_map(|path| material::base_texture(fs, &path).transpose())
        .transpose()?
        .context("material or its $basetexture not found")?;
    let image = material::decode_vtf(&fs.require(&format!("materials/{texture}.vtf"))?)?;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(image).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
    Ok(png)
}

fn bounds(pos: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    for p in pos.chunks_exact(3) {
        for k in 0..3 {
            min[k] = min[k].min(p[k]);
            max[k] = max[k].max(p[k]);
        }
    }
    (min.to_vec(), max.to_vec())
}

const UNSIGNED_SHORT: u32 = 5123;
const UNSIGNED_INT: u32 = 5125;
const FLOAT: u32 = 5126;

fn bytemuck<T: Copy + ToLe>(values: &[T]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le()).collect()
}

trait ToLe {
    fn to_le(&self) -> Vec<u8>;
}
impl ToLe for f32 {
    fn to_le(&self) -> Vec<u8> {
        self.to_le_bytes().to_vec()
    }
}
impl ToLe for u16 {
    fn to_le(&self) -> Vec<u8> {
        self.to_le_bytes().to_vec()
    }
}
impl ToLe for u32 {
    fn to_le(&self) -> Vec<u8> {
        self.to_le_bytes().to_vec()
    }
}

/// Minimal binary glTF writer: one buffer, appended to as accessors are added.
#[derive(Default)]
struct Glb {
    bin: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
    images: Vec<Value>,
}

impl Glb {
    fn view(&mut self, data: &[u8]) -> usize {
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        self.views.push(json!({"buffer": 0, "byteOffset": self.bin.len(), "byteLength": data.len()}));
        self.bin.extend_from_slice(data);
        self.views.len() - 1
    }

    fn accessor(&mut self, data: Vec<u8>, count: usize, kind: &str, component: u32, minmax: Option<(Vec<f32>, Vec<f32>)>) -> usize {
        let view = self.view(&data);
        let mut acc = json!({"bufferView": view, "componentType": component, "count": count, "type": kind});
        if let Some((min, max)) = minmax {
            acc["min"] = json!(min);
            acc["max"] = json!(max);
        }
        self.accessors.push(acc);
        self.accessors.len() - 1
    }

    /// Adds a PNG image and a texture using it; returns the texture index.
    fn image(&mut self, png: &[u8]) -> usize {
        let view = self.view(png);
        self.images.push(json!({"bufferView": view, "mimeType": "image/png"}));
        self.images.len() - 1
    }

    fn finish(mut self, mut doc: Value) -> Result<Vec<u8>> {
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        doc["buffers"] = json!([{"byteLength": self.bin.len()}]);
        doc["bufferViews"] = json!(self.views);
        doc["accessors"] = json!(self.accessors);
        if !self.images.is_empty() {
            let count = self.images.len();
            doc["images"] = json!(self.images);
            doc["samplers"] = json!([{}]);
            doc["textures"] = json!((0..count).map(|i| json!({"source": i, "sampler": 0})).collect::<Vec<_>>());
        }
        let mut js = serde_json::to_vec(&doc)?;
        js.resize(js.len().next_multiple_of(4), b' ');
        let mut out = Vec::with_capacity(28 + js.len() + self.bin.len());
        out.extend(0x4654_6C67u32.to_le_bytes()); // "glTF"
        out.extend(2u32.to_le_bytes());
        out.extend(((12 + 8 + js.len() + 8 + self.bin.len()) as u32).to_le_bytes());
        out.extend((js.len() as u32).to_le_bytes());
        out.extend(0x4E4F_534Au32.to_le_bytes()); // "JSON"
        out.extend(js);
        out.extend((self.bin.len() as u32).to_le_bytes());
        out.extend(0x004E_4942u32.to_le_bytes()); // "BIN\0"
        out.extend(self.bin);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_change_inverts_import() {
        let p = Vec3::new(1.0, 2.0, 3.0);
        let there = SOURCE_TO_Y_UP.transform_point3(p);
        assert_eq!(there, Vec3::new(1.0, 3.0, -2.0));
        // import maps glTF (x, y, z) to Source (x, -z, y)
        assert_eq!(Vec3::new(there.x, -there.z, there.y), p);
    }

    #[test]
    fn glb_container_is_valid() {
        let mut glb = Glb::default();
        let acc = glb.accessor(bytemuck(&[0.0f32, 1.0, 2.0]), 1, "VEC3", FLOAT, Some((vec![0.0; 3], vec![2.0; 3])));
        let bytes = glb.finish(json!({"asset": {"version": "2.0"}, "meshes": [], "x": acc})).unwrap();
        assert_eq!(&bytes[0..4], b"glTF");
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize, bytes.len());
        let doc = gltf::Gltf::from_slice(&bytes).unwrap();
        assert_eq!(doc.accessors().count(), 1);
    }
}
