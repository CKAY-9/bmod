//! Model loading. Every loader returns a [`Mesh`] in Source space, still in
//! the file's own units (metres for Blender exports); scaling happens later.
//!
//! glTF and Blender's OBJ exporter are both Y-up with -Z forward, which maps
//! onto Source/Blender space as `(x, y, z) -> (x, -z, y)`.

use std::path::Path;

use anyhow::{Context, Result, bail};
use glam::{Affine3A, Mat3, Mat4, Quat, Vec3, Vec3A, Vec4};

use crate::Logger;
use crate::mesh::{Links, MAX_LINKS, Mesh, Vertex, smooth_normals, triangulate_polygon};
use crate::skeleton::{Animation, Bone, Skeleton, has_scale, rigid};

fn y_up_to_source(v: Vec3) -> [f32; 3] {
    [v.x, -v.z, v.y]
}

/// The axis change of [`y_up_to_source`] as a transform.
const Y_UP_TO_SOURCE: Affine3A = Affine3A::from_cols(Vec3A::X, Vec3A::Z, Vec3A::NEG_Y, Vec3A::ZERO);

/// Frame rate animations are sampled at, unless the caller picks another.
pub const DEFAULT_FPS: f32 = 30.0;

/// Mesh objects whose name starts with this are only for reference while
/// animating (such as the arms in BMod's viewmodel rig) and are skipped.
pub const REFERENCE_PREFIX: &str = "bmod_ref";

/// Everything BMod reads from a model file.
#[derive(Clone, Debug, Default)]
pub struct Scene {
    pub mesh: Mesh,
    /// Present when the file has an armature or animated objects.
    pub skeleton: Option<Skeleton>,
    /// Sampled animations; empty without a skeleton. Names are sanitized and unique.
    /// An armature posed without keyframes (such as BMod's viewmodel rig before
    /// animating) gets a one-frame `idle` holding that pose.
    pub animations: Vec<Animation>,
}

pub fn load_model(path: &Path, log: Logger) -> Result<Mesh> {
    Ok(load_scene(path, DEFAULT_FPS, log)?.mesh)
}

/// Loads a model with its skeleton and animations (glTF only; OBJ files have neither).
/// Animations are sampled at `fps`.
pub fn load_scene(path: &Path, fps: f32, log: Logger) -> Result<Scene> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !(fps.is_finite() && fps > 0.0) {
        bail!("frame rate must be a positive number");
    }
    let mut scene = match ext.as_str() {
        "glb" | "gltf" => load_gltf(path, fps, log)?,
        "obj" => Scene { mesh: load_obj(path, log)?, ..Default::default() },
        other => bail!(
            "unsupported model format '.{other}' (supported: {})",
            crate::MODEL_EXTENSIONS.join(", ")
        ),
    };
    let mesh = &mut scene.mesh;
    if mesh.triangles.is_empty() {
        bail!("{} contains no triangles (objects named {REFERENCE_PREFIX}… are skipped)", path.display());
    }
    mesh.prune_unused();
    if !mesh.is_finite() {
        bail!("{} contains invalid (NaN/infinite) vertex data", path.display());
    }
    Ok(scene)
}

/// A node's transform split up, so animation channels can replace one part.
#[derive(Clone, Copy)]
struct Trs {
    t: Vec3,
    r: Quat,
    s: Vec3,
}

impl Trs {
    fn of(node: &gltf::Node) -> Self {
        let (t, r, s) = node.transform().decomposed();
        Self { t: Vec3::from(t), r: Quat::from_array(r).normalize(), s: Vec3::from(s) }
    }

    fn affine(&self) -> Affine3A {
        Affine3A::from_scale_rotation_translation(self.s, self.r, self.t)
    }
}

/// The node hierarchy of a glTF file, and which nodes are bones.
struct Graph {
    parent: Vec<Option<usize>>,
    /// Every node, parents before children: the default scene's nodes in file
    /// order (depth-first), then nodes outside it.
    order: Vec<usize>,
    rest: Vec<Trs>,
    /// Bone index of each node that is a bone.
    bone: Vec<Option<usize>>,
}

impl Graph {
    fn worlds(&self, local: &[Trs]) -> Vec<Affine3A> {
        let mut world = vec![Affine3A::IDENTITY; local.len()];
        for &n in &self.order {
            let l = local[n].affine();
            world[n] = match self.parent[n] {
                Some(p) => world[p] * l,
                None => l,
            };
        }
        world
    }

    /// The bone of `node` itself or of its nearest ancestor that is a bone.
    fn bone_above(&self, mut node: usize) -> Option<usize> {
        loop {
            if let Some(b) = self.bone[node] {
                return Some(b);
            }
            node = self.parent[node]?;
        }
    }
}

fn depth_first(roots: impl Iterator<Item = usize>, children: &[Vec<usize>], seen: &mut [bool], out: &mut Vec<usize>) {
    let mut stack: Vec<usize> = roots.collect();
    stack.reverse();
    while let Some(n) = stack.pop() {
        if std::mem::replace(&mut seen[n], true) {
            continue;
        }
        out.push(n);
        stack.extend(children[n].iter().rev());
    }
}

fn load_gltf(path: &Path, fps: f32, log: Logger) -> Result<Scene> {
    let (doc, buffers, _) =
        gltf::import(path).with_context(|| format!("failed to read glTF {}", path.display()))?;
    let scene = doc
        .default_scene()
        .or_else(|| doc.scenes().next())
        .context("glTF file has no scenes")?;
    let buffer = |b: gltf::Buffer| Some(&buffers[b.index()].0[..]);

    // --- Node graph ---
    let count = doc.nodes().len();
    let children: Vec<Vec<usize>> = doc.nodes().map(|n| n.children().map(|c| c.index()).collect()).collect();
    let mut parent = vec![None; count];
    for (n, kids) in children.iter().enumerate() {
        for &c in kids {
            parent[c] = Some(n);
        }
    }
    let mut seen = vec![false; count];
    let mut order = Vec::with_capacity(count);
    depth_first(scene.nodes().map(|n| n.index()), &children, &mut seen, &mut order);
    let in_scene = order.len();
    depth_first((0..count).filter(|&n| parent[n].is_none()), &children, &mut seen, &mut order);
    let rest: Vec<Trs> = doc.nodes().map(|n| Trs::of(&n)).collect();

    // --- Bones: skin joints and animated nodes, in node order ---
    let mut is_bone = vec![false; count];
    for skin in doc.skins() {
        for j in skin.joints() {
            is_bone[j.index()] = true;
        }
    }
    for channel in doc.animations().flat_map(|a| a.channels()) {
        if channel.target().property() != gltf::animation::Property::MorphTargetWeights {
            is_bone[channel.target().node().index()] = true;
        }
    }
    let mut graph = Graph { parent, order, rest, bone: vec![None; count] };
    let bone_nodes: Vec<usize> = graph.order.iter().copied().filter(|&n| is_bone[n]).collect();
    let animated = !bone_nodes.is_empty();
    for (i, &n) in bone_nodes.iter().enumerate() {
        graph.bone[n] = Some(i);
    }
    // Geometry that hangs from no bone needs a static bone of its own, first.
    let needs_root = graph.order[..in_scene].iter().any(|&n| {
        let node = doc.nodes().nth(n).unwrap();
        animated && node.mesh().is_some() && !is_reference(&node) && node.skin().is_none() && graph.bone_above(n).is_none()
    });
    let first = needs_root as usize;
    for b in graph.bone.iter_mut().flatten() {
        *b += first;
    }

    // Rest pose, composed exactly as for static models so their output doesn't change.
    let mut rest_world = vec![Mat4::IDENTITY; count];
    for &n in &graph.order {
        let local = Mat4::from_cols_array_2d(&doc.nodes().nth(n).unwrap().transform().matrix());
        rest_world[n] = graph.parent[n].map_or(Mat4::IDENTITY, |p| rest_world[p]) * local;
    }
    // Bind pose: where the geometry sits relative to its bones. Skin joints are
    // bound where their inverse bind matrices say, which can differ from the pose
    // the nodes are in; everything else is bound where it rests.
    let mut joint_bind: Vec<Option<Mat4>> = vec![None; count];
    for skin in doc.skins() {
        let ibms: Vec<[[f32; 4]; 4]> =
            skin.reader(buffer).read_inverse_bind_matrices().map(Iterator::collect).unwrap_or_default();
        for (k, j) in skin.joints().enumerate() {
            let slot = &mut joint_bind[j.index()];
            if slot.is_none() {
                let ibm = ibms.get(k).map_or(Mat4::IDENTITY, Mat4::from_cols_array_2d);
                *slot = Some(ibm.inverse()).filter(|m| m.is_finite() && ibm.determinant().abs() > 1e-12);
            }
        }
    }
    let mut bind_world = vec![Mat4::IDENTITY; count];
    for &n in &graph.order {
        bind_world[n] = match joint_bind[n] {
            Some(m) => m,
            None => {
                let local = Mat4::from_cols_array_2d(&doc.nodes().nth(n).unwrap().transform().matrix());
                graph.parent[n].map_or(Mat4::IDENTITY, |p| bind_world[p]) * local
            }
        };
    }
    let scaled_bones = bone_nodes.iter().any(|&n| has_scale(&Affine3A::from_mat4(bind_world[n])));

    let skeleton = animated.then(|| {
        let mut bones = Vec::with_capacity(bone_nodes.len() + first);
        if needs_root {
            bones.push(Bone { name: "root".into(), parent: None, bind: Affine3A::IDENTITY });
        }
        for &n in &bone_nodes {
            let node = doc.nodes().nth(n).unwrap();
            let base = node.name().map(str::to_string).unwrap_or_else(|| format!("bone_{n}"));
            let mut name = base.clone();
            for k in 2.. {
                if !bones.iter().any(|b: &Bone| b.name == name) {
                    break;
                }
                name = format!("{base}_{k}");
            }
            let bind = to_source(Affine3A::from_mat4(bind_world[n]));
            bones.push(Bone { name, parent: graph.parent[n].and_then(|p| graph.bone_above(p)), bind });
        }
        Skeleton { bones }
    });
    if skeleton.as_ref().is_some_and(|s| s.bones.len() > MAX_BONES) {
        bail!("the model has {} bones; Source allows at most {MAX_BONES}", skeleton.unwrap().bones.len());
    }

    // --- Geometry ---
    let mut mesh = Mesh::default();
    let mut missing_uvs = false;
    let mut too_many_links = 0usize;
    for &n in &graph.order[..in_scene] {
        let node = doc.nodes().nth(n).unwrap();
        let Some(gmesh) = node.mesh() else { continue };
        if is_reference(&node) {
            log(&format!("skipping reference object '{}'", node.name().unwrap_or("?")));
            continue;
        }
        // Blender names the node after the object and the mesh after its data block.
        let part = match (node.name(), gmesh.name()) {
            (Some(name), _) | (None, Some(name)) => mesh.part_slot(name),
            (None, None) => mesh.part_slot(&format!("part_{}", node.index())),
        };
        let world = bind_world[n];
        let rigid = (world, Mat3::from_mat4(world).inverse().transpose(), world.determinant() < 0.0);
        let rigid_links = Links::single(graph.bone_above(n).unwrap_or(0) as u16);
        // Joint matrices for a skinned mesh: joint pose times inverse bind matrix.
        let skin: Option<Vec<(Mat4, u16)>> = node.skin().map(|skin| {
            let ibms: Vec<Mat4> = skin
                .reader(buffer)
                .read_inverse_bind_matrices()
                .map(|m| m.map(|m| Mat4::from_cols_array_2d(&m)).collect())
                .unwrap_or_default();
            skin.joints()
                .enumerate()
                .map(|(k, j)| {
                    let ibm = ibms.get(k).copied().unwrap_or(Mat4::IDENTITY);
                    (bind_world[j.index()] * ibm, graph.bone[j.index()].unwrap_or(0) as u16)
                })
                .collect()
        });

        for prim in gmesh.primitives() {
            if prim.mode() != gltf::mesh::Mode::Triangles {
                log(&format!(
                    "warning: skipping non-triangle primitive in mesh '{}'",
                    gmesh.name().unwrap_or("?")
                ));
                continue;
            }
            let gmat = prim.material();
            let material = match (gmat.name(), gmat.index()) {
                (Some(name), _) => mesh.material_slot(name),
                (None, Some(i)) => mesh.material_slot(&format!("material_{i}")),
                (None, None) => mesh.material_slot("default"),
            };
            let reader = prim.reader(buffer);
            let Some(positions) = reader.read_positions() else { continue };
            let positions: Vec<[f32; 3]> = positions.collect();
            let indices: Vec<u32> = match reader.read_indices() {
                Some(i) => i.into_u32().collect(),
                None => (0..positions.len() as u32).collect(),
            };
            let normals: Vec<[f32; 3]> = match reader.read_normals() {
                Some(n) => n.collect(),
                None => smooth_normals(&positions, &indices),
            };
            let uvs: Option<Vec<[f32; 2]>> =
                reader.read_tex_coords(0).map(|t| t.into_f32().collect());
            missing_uvs |= uvs.is_none();
            // Per vertex: up to four (joint, weight) pairs.
            let weights: Option<Vec<[(u16, f32); 4]>> = match (&skin, reader.read_joints(0), reader.read_weights(0)) {
                (Some(_), Some(j), Some(w)) => Some(
                    j.into_u16()
                        .zip(w.into_f32())
                        .map(|(j, w)| std::array::from_fn(|k| (j[k], w[k])))
                        .collect(),
                ),
                _ => None,
            };

            // Each vertex's transform to world space (with its normal matrix and
            // whether it mirrors), and the bones it follows.
            let mut placement = |i: usize| -> Result<((Mat4, Mat3, bool), Links)> {
                let (Some(skin), Some(weights)) = (&skin, &weights) else { return Ok((rigid, rigid_links)) };
                let pairs = weights.get(i).context("glTF joint data shorter than positions")?;
                let mut m = Mat4::ZERO;
                let mut links = Vec::with_capacity(4);
                for &(j, w) in pairs.iter().filter(|(_, w)| *w > 0.0) {
                    let (joint, bone) = *skin.get(j as usize).context("glTF joint index out of range")?;
                    m += joint * w;
                    links.push((bone, w));
                }
                let total: f32 = links.iter().map(|(_, w)| w).sum();
                match Links::from_weights(links) {
                    Some((links, dropped)) => {
                        too_many_links += dropped as usize;
                        let m = m * (1.0 / total);
                        Ok(((m, Mat3::from_mat4(m).inverse().transpose(), m.determinant() < 0.0), links))
                    }
                    None => Ok((rigid, rigid_links)), // no weights: treat as rigid
                }
            };

            let mut vertex = |i: u32| -> Result<(Vertex, bool)> {
                let i = i as usize;
                let p = *positions.get(i).context("glTF index out of range")?;
                let ((m, normal_mat, mirrored), links) = placement(i)?;
                let pos = m.transform_point3(Vec3::from(p));
                let n = normal_mat * Vec3::from(normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]));
                // glTF UVs have a top-left origin; SMD expects bottom-left.
                let uv = uvs.as_ref().and_then(|u| u.get(i)).copied().unwrap_or([0.0, 0.0]);
                Ok((
                    Vertex {
                        pos: y_up_to_source(pos),
                        normal: y_up_to_source(n.try_normalize().unwrap_or(Vec3::Y)),
                        uv: [uv[0], 1.0 - uv[1]],
                        links,
                    },
                    mirrored,
                ))
            };
            for tri in indices.as_chunks::<3>().0 {
                let [(a, mirrored), (b, _), (c, _)] = [vertex(tri[0])?, vertex(tri[1])?, vertex(tri[2])?];
                mesh.push(if mirrored { [a, c, b] } else { [a, b, c] }, material, part);
            }
        }
    }
    if missing_uvs {
        log("warning: some meshes have no UV map; they will show a single texel of the texture");
    }
    if too_many_links > 0 {
        log(&format!(
            "note: {too_many_links} vertices had more than {MAX_LINKS} bone weights; kept the {MAX_LINKS} strongest (Source's limit)"
        ));
    }

    // --- Animations ---
    let mut animations: Vec<Animation> = Vec::new();
    if let Some(skeleton) = &skeleton {
        let mut scaled = false;
        for (a, anim) in doc.animations().enumerate() {
            let channels = read_channels(&anim, buffer);
            scaled |= channels.iter().any(|c| c.is_scale && c.values.iter().any(|v| (Vec3::from_slice(&v[..3]) - Vec3::ONE).abs().max_element() > 1e-3));
            let duration = channels.iter().filter_map(|c| c.times.last()).fold(0.0f32, |a, &b| a.max(b));
            let frames = (duration * fps).round() as usize + 1;
            let raw = anim.name().map(str::to_string).unwrap_or_else(|| format!("anim_{a}"));
            let name = unique(crate::sanitize_name(&raw), &animations, a);
            let mut local = graph.rest.clone();
            let frames = (0..frames)
                .map(|f| {
                    let t = (f as f32 / fps).min(duration);
                    local.clone_from(&graph.rest);
                    for c in &channels {
                        c.apply(t, &mut local[c.node]);
                    }
                    let world = graph.worlds(&local);
                    let mut pose = vec![Affine3A::IDENTITY; skeleton.bones.len()];
                    for &n in &bone_nodes {
                        pose[graph.bone[n].unwrap()] = to_source(world[n]);
                    }
                    pose
                })
                .collect();
            animations.push(Animation { name, fps, frames });
        }
        if scaled {
            log("warning: Source bones can't scale; animated scale is ignored");
        }
        if scaled_bones {
            log("note: the armature is scaled; its bones were made unscaled (the mesh keeps its shape)");
        }
    }

    // Without animations, keep the pose the nodes are in if it isn't the bind pose.
    if let (Some(skeleton), true) = (&skeleton, animations.is_empty()) {
        let mut frame: Vec<Affine3A> = skeleton.bones.iter().map(|b| b.bind).collect();
        for &n in &bone_nodes {
            frame[graph.bone[n].unwrap()] = to_source(Affine3A::from_mat4(rest_world[n]));
        }
        let scale = frame.iter().map(|f| f.translation.abs().max_element()).fold(1.0f32, f32::max);
        if frame.iter().zip(&skeleton.bones).any(|(f, b)| !f.abs_diff_eq(b.bind, 1e-5 * scale)) {
            log("the armature is posed but has no animations; holding that pose as 'idle'");
            animations.push(Animation { name: "idle".into(), fps, frames: vec![frame] });
        }
    }

    Ok(Scene { mesh, skeleton, animations })
}

/// Most bones in one Source model (MAXSTUDIOBONES).
pub const MAX_BONES: usize = 256;

fn is_reference(node: &gltf::Node) -> bool {
    node.name().is_some_and(|n| n.to_ascii_lowercase().starts_with(REFERENCE_PREFIX))
}

/// A glTF world transform as a rigid transform in Source space.
fn to_source(t: Affine3A) -> Affine3A {
    rigid(Y_UP_TO_SOURCE * t * Y_UP_TO_SOURCE.inverse())
}

/// `name`, or `name_2`, `name_3`, … if an earlier animation already has it.
fn unique(name: String, taken: &[Animation], index: usize) -> String {
    let base = if name.is_empty() { format!("anim_{index}") } else { name };
    let mut name = base.clone();
    for k in 2.. {
        if !taken.iter().any(|a| a.name == name) {
            break;
        }
        name = format!("{base}_{k}");
    }
    name
}

/// One animation channel, read into plain arrays.
struct Channel {
    node: usize,
    is_scale: bool,
    is_rotation: bool,
    interpolation: gltf::animation::Interpolation,
    times: Vec<f32>,
    /// One value per key (three per key for cubic splines: in-tangent, value, out-tangent).
    /// Vectors use the first three components.
    values: Vec<[f32; 4]>,
}

fn read_channels<'a, 's>(anim: &gltf::Animation<'a>, buffer: impl Clone + Fn(gltf::Buffer<'a>) -> Option<&'s [u8]>) -> Vec<Channel> {
    use gltf::animation::util::ReadOutputs;
    anim.channels()
        .filter_map(|channel| {
            let reader = channel.reader(buffer.clone());
            let times: Vec<f32> = reader.read_inputs()?.collect();
            let vec3 = |v: [f32; 3]| [v[0], v[1], v[2], 0.0];
            let (values, is_scale, is_rotation): (Vec<[f32; 4]>, _, _) = match reader.read_outputs()? {
                ReadOutputs::Translations(t) => (t.map(vec3).collect(), false, false),
                ReadOutputs::Scales(s) => (s.map(vec3).collect(), true, false),
                ReadOutputs::Rotations(r) => (r.into_f32().collect(), false, true),
                ReadOutputs::MorphTargetWeights(_) => return None,
            };
            let interpolation = channel.sampler().interpolation();
            let per_key = if interpolation == gltf::animation::Interpolation::CubicSpline { 3 } else { 1 };
            if times.is_empty() || values.len() < times.len() * per_key {
                return None;
            }
            Some(Channel { node: channel.target().node().index(), is_scale, is_rotation, interpolation, times, values })
        })
        .collect()
}

impl Channel {
    /// Sets the animated part of `trs` to this channel's value at time `t`.
    fn apply(&self, t: f32, trs: &mut Trs) {
        let v = self.sample(t);
        if self.is_rotation {
            trs.r = Quat::from_vec4(v).normalize();
        } else if self.is_scale {
            trs.s = v.truncate();
        } else {
            trs.t = v.truncate();
        }
    }

    fn sample(&self, t: f32) -> Vec4 {
        use gltf::animation::Interpolation;
        let cubic = self.interpolation == Interpolation::CubicSpline;
        let value = |k: usize| Vec4::from(if cubic { self.values[k * 3 + 1] } else { self.values[k] });
        let last = self.times.len() - 1;
        // Key at or before t.
        let k = self.times.partition_point(|&x| x <= t).saturating_sub(1);
        if t <= self.times[0] {
            return value(0);
        }
        if k >= last {
            return value(last);
        }
        let (t0, t1) = (self.times[k], self.times[k + 1]);
        let dt = t1 - t0;
        let s = if dt > 0.0 { (t - t0) / dt } else { 0.0 };
        match self.interpolation {
            Interpolation::Step => value(k),
            Interpolation::Linear if self.is_rotation => {
                let a = Quat::from_vec4(value(k)).normalize();
                let mut b = Quat::from_vec4(value(k + 1)).normalize();
                if a.dot(b) < 0.0 {
                    b = -b; // the short way round
                }
                Vec4::from(a.slerp(b, s))
            }
            Interpolation::Linear => value(k).lerp(value(k + 1), s),
            Interpolation::CubicSpline => {
                let out_tangent = Vec4::from(self.values[k * 3 + 2]) * dt;
                let in_tangent = Vec4::from(self.values[(k + 1) * 3]) * dt;
                let (s2, s3) = (s * s, s * s * s);
                value(k) * (2.0 * s3 - 3.0 * s2 + 1.0)
                    + out_tangent * (s3 - 2.0 * s2 + s)
                    + value(k + 1) * (-2.0 * s3 + 3.0 * s2)
                    + in_tangent * (s3 - s2)
            }
        }
    }
}

fn load_obj(path: &Path, log: Logger) -> Result<Mesh> {
    // tobj's own triangulation is a plain fan, which covers openings in concave
    // n-gons, so faces are loaded as-is and ear-clipped below.
    let opts = tobj::LoadOptions {
        triangulate: false,
        single_index: true,
        ..Default::default()
    };
    // Only material *names* are used from the .mtl; textures come from the user.
    // A missing .mtl is fine: slots are then named by index.
    let (models, mtl) =
        tobj::load_obj(path, &opts).with_context(|| format!("failed to read OBJ {}", path.display()))?;
    let mtl = mtl.unwrap_or_default();

    let mut mesh = Mesh::default();
    let mut missing_uvs = false;
    for model in models {
        let m = &model.mesh;
        let material = match m.material_id {
            Some(id) => match mtl.get(id) {
                Some(mat) => mesh.material_slot(&mat.name),
                None => mesh.material_slot(&format!("material_{id}")),
            },
            None => mesh.material_slot("default"),
        };
        // tobj splits an object at every material change, keeping its name.
        let part = mesh.part_slot(&model.name);
        let positions: Vec<[f32; 3]> = m.positions.as_chunks::<3>().0.iter().map(|p| [p[0], p[1], p[2]]).collect();
        if m.indices.iter().any(|&i| i as usize >= positions.len()) {
            bail!("OBJ index out of range in object '{}'", model.name);
        }
        let indices = triangulate_faces(m, &positions);
        let normals: Vec<[f32; 3]> = if m.normals.len() == m.positions.len() {
            m.normals.as_chunks::<3>().0.iter().map(|n| [n[0], n[1], n[2]]).collect()
        } else {
            smooth_normals(&positions, &indices)
        };
        let has_uvs = m.texcoords.len() / 2 == positions.len();
        missing_uvs |= !has_uvs;

        let vertex = |i: u32| -> Vertex {
            let i = i as usize;
            let n = Vec3::from(normals[i]).try_normalize().unwrap_or(Vec3::Y);
            Vertex {
                pos: y_up_to_source(Vec3::from(positions[i])),
                normal: y_up_to_source(n),
                // OBJ UVs already have a bottom-left origin.
                uv: if has_uvs { [m.texcoords[i * 2], m.texcoords[i * 2 + 1]] } else { [0.0, 0.0] },
                links: Default::default(),
            }
        };
        for tri in indices.as_chunks::<3>().0 {
            mesh.push([vertex(tri[0]), vertex(tri[1]), vertex(tri[2])], material, part);
        }
    }
    if missing_uvs {
        log("warning: some objects have no UV map; they will show a single texel of the texture");
    }
    Ok(mesh)
}

/// Triangle indices for an OBJ mesh loaded with `triangulate: false`.
/// Faces with fewer than three corners (points, lines) are dropped.
fn triangulate_faces(m: &tobj::Mesh, positions: &[[f32; 3]]) -> Vec<u32> {
    if m.face_arities.is_empty() {
        return m.indices.clone(); // all triangles already
    }
    let mut out = Vec::with_capacity(m.indices.len() * 2);
    let mut start = 0;
    for &arity in &m.face_arities {
        let face = &m.indices[start..start + arity as usize];
        start += arity as usize;
        if face.len() == 3 {
            out.extend_from_slice(face);
            continue;
        }
        let corners: Vec<[f32; 3]> = face.iter().map(|&i| positions[i as usize]).collect();
        for t in triangulate_polygon(&corners) {
            out.extend(t.map(|k| face[k]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obj_axis_and_uv_conversion() {
        let dir = std::env::temp_dir().join(format!("bmod-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tri.obj");
        std::fs::write(
            &path,
            "v 0 0 0\nv 1 0 0\nv 0 1 -1\nvt 0 0\nvt 1 0\nvt 0 1\nvn 0 0 1\nf 1/1/1 2/2/1 3/3/1\n",
        )
        .unwrap();
        let mesh = load_model(&path, &|_| {}).unwrap();
        assert_eq!(mesh.triangles.len(), 1);
        let v = mesh.triangles[0][2];
        // OBJ (0, 1, -1) Y-up -> Source (0, 1, 1) Z-up.
        assert_eq!(v.pos, [0.0, 1.0, 1.0]);
        assert_eq!(v.uv, [0.0, 1.0]);
        // OBJ normal +Z (towards viewer) -> Source -Y.
        assert_eq!(mesh.triangles[0][0].normal, [0.0, -1.0, 0.0]);
        assert_eq!(mesh.materials, ["default"]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn obj_concave_ngon_is_ear_clipped() {
        let dir = std::env::temp_dir().join(format!("bmod-test-ngon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("u.obj");
        // A U-shaped 8-gon in the XY plane; a fan from corner 1 would cover the notch.
        std::fs::write(
            &path,
            "v 0 0 0\nv 4 0 0\nv 4 4 0\nv 3 4 0\nv 3 1 0\nv 1 1 0\nv 1 4 0\nv 0 4 0\nf 1 2 3 4 5 6 7 8\nf 1 2 3\n",
        )
        .unwrap();
        let mesh = load_model(&path, &|_| {}).unwrap();
        assert_eq!(mesh.triangles.len(), 6 + 1);
        // OBJ (x, y, 0) -> Source (x, 0, y): the notch centre is (2, _, 3).
        for t in &mesh.triangles[..6] {
            let [a, b, c] = t.map(|v| glam::Vec2::new(v.pos[0], v.pos[2]));
            let p = glam::Vec2::new(2.0, 3.0);
            let s = [(b - a).perp_dot(p - a), (c - b).perp_dot(p - b), (a - c).perp_dot(p - c)];
            assert!(!(s.iter().all(|&x| x > 0.0) || s.iter().all(|&x| x < 0.0)), "notch covered by {t:?}");
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn gltf_objects_become_parts_in_file_order() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/printer.glb");
        let mesh = load_model(&path, &|_| {}).unwrap();
        assert_eq!(mesh.parts, ["printer", "screen"]);
        assert_eq!(mesh.materials, ["body", "money"]);
        assert_eq!(mesh.part_triangle_counts(), [12, 2]);
    }

    fn fixture(name: &str) -> Scene {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(name);
        load_scene(&path, DEFAULT_FPS, &|_| {}).unwrap()
    }

    /// Rotation angle in degrees between two transforms' orientations.
    fn angle(a: Affine3A, b: Affine3A) -> f32 {
        let (_, qa, _) = a.to_scale_rotation_translation();
        let (_, qb, _) = b.to_scale_rotation_translation();
        qa.angle_between(qb).to_degrees()
    }

    #[test]
    fn static_files_have_no_skeleton() {
        let scene = fixture("printer.glb");
        assert!(scene.skeleton.is_none() && scene.animations.is_empty());
        assert!(scene.mesh.triangles.iter().flatten().all(|v| v.links.is_default()));
    }

    #[test]
    fn gltf_skin_and_bone_parented_objects() {
        let scene = fixture("hammer_rig.glb");
        let skel = scene.skeleton.as_ref().unwrap();
        let names: Vec<&str> = skel.bones.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["ValveBiped.Bip01_R_Forearm", "ValveBiped.Bip01_R_Hand", "hammer", "ValveBiped.Bip01_R_Finger0"]);
        let parents: Vec<Option<usize>> = skel.bones.iter().map(|b| b.parent).collect();
        assert_eq!(parents, [None, Some(0), Some(1), Some(1)], "the Armature node is folded away");
        // The reference mesh and its material are gone.
        // Depth first: "Head" hangs under the hammer bone, which comes before "Sleeve".
        assert_eq!(scene.mesh.parts, ["head", "sleeve"]);
        assert_eq!(scene.mesh.materials, ["metal", "handle"]);

        // "Head" is parented to the hammer bone: 0.06..0.14 along it, 5 cm thick.
        let hammer = skel.bones[2].bind.inverse();
        let head = scene.mesh.subset(&[0]);
        assert_eq!(head.triangles.len(), 12);
        for v in head.triangles.iter().flatten() {
            assert_eq!(v.links, Links::single(2));
            let p = hammer.transform_point3(Vec3::from(v.pos));
            assert!((0.059..0.141).contains(&p.x) && p.y.abs() < 0.026 && p.z.abs() < 0.026, "{p}");
        }

        // Skinned sleeve: one bone, two (hand listed twice), or four cut down to three.
        let mut kinds = std::collections::BTreeSet::new();
        for v in scene.mesh.subset(&[1]).triangles.iter().flatten() {
            let l: Vec<(u16, f32)> = v.links.iter().map(|(b, w)| (b, (w * 1000.0).round() / 1000.0)).collect();
            kinds.insert(format!("{l:?}"));
        }
        let expected = [
            vec![(0, 1.0)],
            vec![(1, 0.7), (0, 0.3)],
            vec![(1, 0.444), (2, 0.333), (3, 0.222)],
        ];
        let expected: std::collections::BTreeSet<String> = expected.iter().map(|l| format!("{l:?}")).collect();
        assert_eq!(kinds, expected);
    }

    #[test]
    fn posed_armature_binds_at_its_skin_and_holds_the_pose() {
        // The same skin as hammer_rig.glb, with the forearm node turned 40 degrees
        // further and no animations (like BMod's viewmodel rig).
        let rig = fixture("hammer_rig.glb");
        let posed = fixture("posed_rig.glb");
        let (a, b) = (rig.skeleton.as_ref().unwrap(), posed.skeleton.as_ref().unwrap());
        for (x, y) in a.bones.iter().zip(&b.bones) {
            assert!(x.bind.abs_diff_eq(y.bind, 1e-5), "{} binds where its inverse bind matrix says", x.name);
        }
        // Geometry, rigid and skinned alike, is placed at the bind pose.
        for (x, y) in rig.mesh.triangles.iter().flatten().zip(posed.mesh.triangles.iter().flatten()) {
            assert!(Vec3::from(x.pos).abs_diff_eq(Vec3::from(y.pos), 1e-5));
        }
        // The nodes' pose becomes a one-frame idle: the forearm turned, the rest following.
        let [idle] = &posed.animations[..] else { panic!("{:?}", posed.animations) };
        assert_eq!((idle.name.as_str(), idle.frames.len()), ("idle", 1));
        let pose = &idle.frames[0];
        assert!((angle(pose[0], b.bones[0].bind) - 40.0).abs() < 1e-2);
        let locals = b.locals(pose);
        let bind = b.locals(&b.bind_pose());
        for k in 1..4 {
            assert!(locals[k].abs_diff_eq(bind[k], 1e-5));
        }
    }

    #[test]
    fn gltf_animations_are_sampled() {
        let scene = fixture("hammer_rig.glb");
        let skel = scene.skeleton.as_ref().unwrap();
        let names: Vec<&str> = scene.animations.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["idle", "draw", "swing"]);
        let frames: Vec<usize> = scene.animations.iter().map(|a| a.frames.len()).collect();
        assert_eq!(frames, [31, 16, 13]);
        let [idle, draw, swing] = &scene.animations[..] else { panic!() };
        assert!((swing.duration() - 0.4).abs() < 1e-6);
        let bind = skel.locals(&skel.bind_pose());

        // Step: the hand jumps from 20 to 25 degrees exactly at 0.5 s.
        assert!(angle(skel.locals(&idle.frames[14])[1], bind[1]) < 1e-2);
        assert!((angle(skel.locals(&idle.frames[15])[1], bind[1]) - 5.0).abs() < 1e-2);

        // Linear translation: the forearm starts 20 cm lower (glTF -Y is Source -Z).
        let drop = draw.frames[0][0].translation - skel.bones[0].bind.translation;
        assert!(drop.abs_diff_eq(Vec3A::new(0.0, 0.0, -0.2), 1e-5), "{drop}");

        // Slerp: halfway through the swing the forearm has turned 45 of 90 degrees.
        assert!((angle(swing.frames[6][0], skel.bones[0].bind) - 45.0).abs() < 1e-2);
        assert!((angle(swing.frames[12][0], skel.bones[0].bind) - 90.0).abs() < 1e-2);

        // Cubic spline: the hand's offset from the forearm at 0.2 s is (0.25, 0.1, 0) in
        // glTF axes, which is (0.25, 0, 0.1) in Source's.
        let hand = skel.locals(&swing.frames[6])[1].translation;
        assert!(hand.abs_diff_eq(Vec3A::new(0.25, 0.0, 0.1), 1e-5), "{hand}");
        // The hammer is carried along without its own channel.
        let carried = skel.locals(&swing.frames[6])[2];
        assert!(carried.abs_diff_eq(bind[2], 1e-5));
    }

    #[test]
    fn gltf_object_animation_gets_a_static_root() {
        let scene = fixture("fan.glb");
        let skel = scene.skeleton.as_ref().unwrap();
        let names: Vec<&str> = skel.bones.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["root", "Blades"]);
        assert_eq!(scene.mesh.parts, ["base", "blades"]);
        assert!(scene.mesh.subset(&[0]).triangles.iter().flatten().all(|v| v.links == Links::single(0)));
        assert!(scene.mesh.subset(&[1]).triangles.iter().flatten().all(|v| v.links == Links::single(1)));
        let spin = &scene.animations[0];
        assert_eq!((spin.name.as_str(), spin.frames.len()), ("spin", 31));
        // Half a turn about Source's vertical axis at 0.5 s, and none at the end.
        let half = spin.frames[15][1];
        assert!((angle(half, skel.bones[1].bind) - 180.0).abs() < 1e-2);
        assert!(half.matrix3.z_axis.abs_diff_eq(Vec3A::Z, 1e-5));
        assert!(angle(spin.frames[30][1], skel.bones[1].bind) < 1e-2);
        // The blades sit 32 cm up (glTF +Y is Source +Z).
        assert!(skel.bones[1].bind.translation.abs_diff_eq(Vec3A::new(0.0, 0.0, 0.32), 1e-6));
    }

    #[test]
    fn obj_material_slots() {
        let dir = std::env::temp_dir().join(format!("bmod-test-mtl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("m.mtl"), "newmtl Body\nKd 1 1 1\nnewmtl Money.001\nKd 0 1 0\nnewmtl Unused\n").unwrap();
        let path = dir.join("m.obj");
        std::fs::write(
            &path,
            "mtllib m.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nv 1 1 0\n\
             o a\nusemtl Body\nf 1 2 3\nf 2 4 3\n\
             o b\nusemtl Money.001\nf 1 3 4\n",
        )
        .unwrap();
        let mesh = load_model(&path, &|_| {}).unwrap();
        assert_eq!(mesh.materials, ["body", "money_001"]);
        assert_eq!(mesh.material_triangle_counts(), [2, 1]);
        assert_eq!(mesh.parts, ["a", "b"]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn obj_object_with_several_materials_is_one_part() {
        let dir = std::env::temp_dir().join(format!("bmod-test-parts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("p.mtl"), "newmtl Wood\nnewmtl Metal\n").unwrap();
        let path = dir.join("p.obj");
        std::fs::write(
            &path,
            "mtllib p.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nv 1 1 0\n\
             o Crate\nusemtl Wood\nf 1 2 3\nusemtl Metal\nf 2 4 3\n\
             o Lid.001\nusemtl Wood\nf 1 3 4\n",
        )
        .unwrap();
        let mesh = load_model(&path, &|_| {}).unwrap();
        assert_eq!(mesh.parts, ["crate", "lid_001"]);
        assert_eq!(mesh.part_triangle_counts(), [2, 1]);
        assert_eq!(mesh.subset(&[1]).triangles.len(), 1);
        assert_eq!(mesh.subset(&[1]).materials, ["wood", "metal"]);
        std::fs::remove_dir_all(dir).ok();
    }
}
