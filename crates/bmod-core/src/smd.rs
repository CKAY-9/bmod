//! Valve SMD writer: single-bone static meshes, and skeletal meshes with animations.

use std::fmt::Write as _;

use glam::Affine3A;

use crate::collision::Triangle;
use crate::mesh::{Links, Mesh};
use crate::skeleton::{Animation, Skeleton, smd_euler};

/// The single `root` bone at rest.
const SKELETON: &str = "version 1\nnodes\n0 \"root\" -1\nend\nskeleton\ntime 0\n0 0 0 0 0 0 0\nend\n";
const HEADER: &str = "version 1\nnodes\n0 \"root\" -1\nend\nskeleton\ntime 0\n0 0 0 0 0 0 0\nend\ntriangles\n";

/// Appends `v` as `{:.6}` would, except that zero is never written as "-0.000000".
///
/// Formats through integers to skip the general float formatter, which is most
/// of the time spent writing a large SMD.
fn push_f(out: &mut String, v: f32) {
    // An f32 has 24 significant bits and 10^6 needs 20, so this product is exact
    // in f64 and rounding it is the same as rounding the decimal expansion.
    let scaled = (v as f64 * 1e6).round_ties_even();
    if scaled.is_nan() || scaled.abs() >= 1e15 {
        let _ = write!(out, "{:.6}", v + 0.0); // + 0.0 turns -0.0 into 0.0
        return;
    }
    let n = scaled as i64;
    if v.is_sign_negative() && v != 0.0 {
        out.push('-'); // also for values that round to zero, like `{:.6}`
    }
    let n = n.unsigned_abs();
    let _ = write!(out, "{}.{:06}", n / 1_000_000, n % 1_000_000);
}

/// Appends one SMD vertex line for the single bone `0`.
fn push_vertex(out: &mut String, pos: [f32; 3], normal: [f32; 3], uv: [f32; 2]) {
    out.push('0');
    for c in pos.into_iter().chain(normal).chain(uv) {
        out.push(' ');
        push_f(out, c);
    }
    out.push('\n');
}

/// Skeleton-only SMD for the `$sequence`. studiomdl parses (and welds) every
/// triangle of a sequence SMD even though it only needs the skeleton, so
/// pointing the sequence at the reference mesh would load it a second time.
pub fn idle() -> &'static str {
    SKELETON
}

/// Reference (visible) mesh; each triangle names its own material slot.
pub fn reference(mesh: &Mesh) -> String {
    let mut out = String::with_capacity(HEADER.len() + mesh.triangles.len() * 250);
    out.push_str(HEADER);
    for (tri, &mat) in mesh.triangles.iter().zip(&mesh.tri_material) {
        out.push_str(&mesh.materials[mat as usize]);
        out.push('\n');
        for v in tri {
            push_vertex(&mut out, v.pos, v.normal, v.uv);
        }
    }
    out.push_str("end\n");
    out
}

/// Appends the `nodes` block and a `skeleton` block opening with `time 0` at `pose`
/// (bone-to-world transforms). More frames can follow before `end`.
fn push_skeleton_start(out: &mut String, skel: &Skeleton, pose: &[Affine3A]) {
    out.push_str("version 1\nnodes\n");
    for (i, bone) in skel.bones.iter().enumerate() {
        // SMD names are quoted and can't contain quotes.
        let name = bone.name.replace('"', "'");
        let parent = bone.parent.map_or(-1, |p| p as i64);
        let _ = writeln!(out, "{i} \"{name}\" {parent}");
    }
    out.push_str("end\nskeleton\n");
    push_frame(out, skel, 0, pose);
}

/// Appends `time <n>` and every bone's parent-relative position and rotation.
fn push_frame(out: &mut String, skel: &Skeleton, n: usize, pose: &[Affine3A]) {
    let _ = writeln!(out, "time {n}");
    for (i, local) in skel.locals(pose).into_iter().enumerate() {
        let (_, rotation, translation) = local.to_scale_rotation_translation();
        let _ = write!(out, "{i}");
        for c in translation.to_array().into_iter().chain(smd_euler(rotation)) {
            out.push(' ');
            push_f(out, c);
        }
        out.push('\n');
    }
}

/// Appends one SMD vertex line with its bone links.
fn push_linked_vertex(out: &mut String, pos: [f32; 3], normal: [f32; 3], uv: [f32; 2], links: &Links) {
    let _ = write!(out, "{}", links.bones[0]);
    for c in pos.into_iter().chain(normal).chain(uv) {
        out.push(' ');
        push_f(out, c);
    }
    let _ = write!(out, " {}", links.count);
    for (bone, weight) in links.iter() {
        let _ = write!(out, " {bone} ");
        push_f(out, weight);
    }
    out.push('\n');
}

/// Reference mesh for a skeletal model: the skeleton in its bind pose, then
/// triangles whose vertices name the bones they follow.
pub fn skinned_reference(mesh: &Mesh, skel: &Skeleton) -> String {
    let mut out = String::with_capacity(4096 + mesh.triangles.len() * 300);
    push_skeleton_start(&mut out, skel, &skel.bind_pose());
    out.push_str("end\ntriangles\n");
    for (tri, &mat) in mesh.triangles.iter().zip(&mesh.tri_material) {
        out.push_str(&mesh.materials[mat as usize]);
        out.push('\n');
        for v in tri {
            push_linked_vertex(&mut out, v.pos, v.normal, v.uv, &v.links);
        }
    }
    out.push_str("end\n");
    out
}

/// Skeleton-only SMD holding the bind pose, for a skeletal model's default
/// sequence when the file has no animations.
pub fn bind_pose(skel: &Skeleton) -> String {
    let mut out = String::new();
    push_skeleton_start(&mut out, skel, &skel.bind_pose());
    out.push_str("end\n");
    out
}

/// Animation SMD: one skeleton frame per sampled frame.
pub fn animation(skel: &Skeleton, anim: &Animation) -> String {
    let mut out = String::with_capacity(64 + anim.frames.len() * skel.bones.len() * 80);
    let mut frames = anim.frames.iter();
    let first = frames.next().map_or_else(|| skel.bind_pose(), Clone::clone);
    push_skeleton_start(&mut out, skel, &first);
    for (n, pose) in frames.enumerate() {
        push_frame(&mut out, skel, n + 1, pose);
    }
    out.push_str("end\n");
    out
}

/// Physics mesh for a skeletal model: [`physics`] with the model's skeleton,
/// every vertex on `bone`.
pub fn skinned_physics(pieces: &[Vec<Triangle>], skel: &Skeleton, bone: u16) -> String {
    let mut out = String::new();
    push_skeleton_start(&mut out, skel, &skel.bind_pose());
    out.push_str("end\ntriangles\n");
    push_physics_triangles(&mut out, pieces, &bone.to_string());
    out.push_str("end\n");
    out
}

/// Physics mesh from closed convex pieces; UVs unused.
///
/// studiomdl finds the pieces of a `$concave` model by welding identical
/// vertices (position *and* normal), so every corner gets one normal per piece,
/// pointing away from the piece's centre. Flat face normals would split each
/// face off into its own "piece".
pub fn physics(pieces: &[Vec<Triangle>]) -> String {
    let tris: usize = pieces.iter().map(Vec::len).sum();
    let mut out = String::with_capacity(HEADER.len() + tris * 180);
    out.push_str(HEADER);
    push_physics_triangles(&mut out, pieces, "0");
    out.push_str("end\n");
    out
}

fn push_physics_triangles(out: &mut String, pieces: &[Vec<Triangle>], bone: &str) {
    for piece in pieces {
        let pts = || piece.iter().flatten().map(|&p| glam::Vec3::from(p));
        let centre = pts().sum::<glam::Vec3>() / pts().count().max(1) as f32;
        for tri in piece {
            out.push_str("phys\n");
            for &p in tri {
                let n = (glam::Vec3::from(p) - centre).try_normalize().unwrap_or(glam::Vec3::Z);
                out.push_str(bone);
                for c in p.into_iter().chain(n.to_array()) {
                    out.push(' ');
                    push_f(out, c);
                }
                out.push_str(" 0 0\n");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::Vertex;

    fn check_f(v: f32) {
        let mut s = String::new();
        push_f(&mut s, v);
        let expected = format!("{:.6}", if v == 0.0 { 0.0 } else { v });
        assert_eq!(s, expected, "for {v:e} ({:#x})", v.to_bits());
    }

    #[test]
    fn float_formatting_matches_std() {
        let special = [
            0.0, -0.0, 1.0, -1.0, 0.5, 1e-7, -1e-7, 4e-7, 5e-7, 6e-7, -5e-7, 0.0078125, -0.0078125,
            1.5e-6, 2.5e-6, 0.123_456_5, 39.37, -1234.5678, 99_999.99, 1e8, -3e9, 1e20, f32::MAX, f32::MIN_POSITIVE,
        ];
        special.into_iter().for_each(check_f);
        // Exact ties at the 7th decimal: odd multiples of 2^-7 (= 0.0078125 = 15625e-6 / 2).
        for k in (1..2000).step_by(2) {
            check_f(k as f32 / 128.0);
            check_f(-(k as f32) / 128.0);
        }
        // A broad sweep of bit patterns across the useful range.
        let mut x: u32 = 0x9E37_79B9;
        for _ in 0..2_000_000 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let v = f32::from_bits(x);
            if v.is_finite() && v.abs() < 1e12 {
                check_f(v);
            }
            // And values typical of models, normals and UVs.
            for range in [1.0, 100.0, 10_000.0] {
                check_f((x as f32 / u32::MAX as f32 - 0.5) * range);
            }
        }
    }

    #[test]
    fn physics_corners_share_one_normal_per_piece() {
        let hull = crate::collision::convex_hull(&Mesh {
            triangles: vec![[[0.0; 3], [4.0, 0.0, 0.0], [0.0, 4.0, 0.0]].map(|pos| Vertex {
                pos,
                normal: [0.0, 0.0, 1.0],
                uv: [0.0; 2],
                links: Default::default(),
            })],
            ..Default::default()
        });
        let smd = physics(&[hull]);
        let mut seen = std::collections::HashMap::new();
        for line in smd.lines().filter(|l| l.starts_with("0 ") && l.split(' ').count() == 9) {
            let v: Vec<&str> = line.split(' ').collect();
            let normal = seen.entry(v[1..4].join(" ")).or_insert_with(|| v[4..7].join(" "));
            assert_eq!(*normal, v[4..7].join(" "), "corner {:?} has differing normals", &v[1..4]);
        }
        assert_eq!(seen.len(), 8);
    }

    #[test]
    fn idle_is_the_header_without_triangles() {
        assert_eq!(format!("{}triangles\n", idle()), HEADER);
    }

    fn arm() -> Skeleton {
        use crate::skeleton::Bone;
        use glam::{Quat, Vec3};
        let upper = Affine3A::from_translation(Vec3::new(0.0, 0.0, 10.0));
        let hand = upper * Affine3A::from_rotation_translation(Quat::from_rotation_z(std::f32::consts::FRAC_PI_2), Vec3::X * 5.0);
        Skeleton {
            bones: vec![
                Bone { name: "arm".into(), parent: None, bind: upper },
                Bone { name: "Valve\"Hand".into(), parent: Some(0), bind: hand },
            ],
        }
    }

    #[test]
    fn writes_skinned_reference() {
        let skel = arm();
        let mut mesh = Mesh::default();
        let m = mesh.material_slot("skin");
        let links = Links::from_weights([(1, 0.25), (0, 0.75)]).unwrap().0;
        let v = Vertex { pos: [1.0, 2.0, 3.0], normal: [0.0, 0.0, 1.0], uv: [0.5, 0.5], links };
        mesh.push([v, Vertex { links: Links::single(1), ..v }, v], m, 0);
        let smd = skinned_reference(&mesh, &skel);
        assert!(smd.starts_with(
            "version 1\nnodes\n0 \"arm\" -1\n1 \"Valve'Hand\" 0\nend\nskeleton\ntime 0\n\
             0 0.000000 0.000000 10.000000 0.000000 0.000000 0.000000\n\
             1 5.000000 0.000000 0.000000 0.000000 0.000000 1.570796\nend\ntriangles\nskin\n"
        ), "{smd}");
        assert!(smd.contains("\n0 1.000000 2.000000 3.000000 0.000000 0.000000 1.000000 0.500000 0.500000 2 0 0.750000 1 0.250000\n"));
        assert!(smd.contains("\n1 1.000000 2.000000 3.000000 0.000000 0.000000 1.000000 0.500000 0.500000 1 1 1.000000\n"));
        assert!(smd.ends_with("end\n"));
    }

    #[test]
    fn writes_animation_frames() {
        let skel = arm();
        let raised = skel.bind_pose().iter().map(|t| Affine3A::from_translation(glam::Vec3::Z) * *t).collect();
        let anim = Animation { name: "lift".into(), fps: 30.0, frames: vec![skel.bind_pose(), raised] };
        let smd = animation(&skel, &anim);
        assert!(smd.contains("time 0\n0 0.000000 0.000000 10.000000 "));
        // Only the root moves; the hand stays put relative to it.
        assert!(smd.contains("time 1\n0 0.000000 0.000000 11.000000 0.000000 0.000000 0.000000\n1 5.000000 0.000000 0.000000 "));
        assert!(!smd.contains("triangles"));
        assert!(smd.ends_with("end\n"));
        assert_eq!(bind_pose(&skel), animation(&skel, &Animation { frames: vec![], ..anim }));
    }

    #[test]
    fn writes_reference_smd() {
        let v = |x: f32| Vertex { pos: [x, 0.0, -0.0], normal: [0.0, 0.0, 1.0], uv: [0.5, 1.0], links: Default::default() };
        let mut mesh = Mesh::default();
        let body = mesh.material_slot("Body");
        let money = mesh.material_slot("Money.001");
        mesh.push([v(0.0), v(1.0), v(2.0)], body, 0);
        mesh.push([v(3.0), v(4.0), v(5.0)], money, 0);
        let smd = reference(&mesh);
        assert!(smd.starts_with("version 1\nnodes\n"));
        assert!(smd.contains("triangles\nbody\n0 0.000000 0.000000 0.000000 0.000000 0.000000 1.000000 0.500000 1.000000\n"));
        assert!(smd.contains("\nmoney_001\n0 3.000000 "));
        assert!(smd.ends_with("end\n"));
        assert_eq!(smd.lines().filter(|l| l.starts_with("0 ") && l.contains('.')).count(), 6);
    }
}
