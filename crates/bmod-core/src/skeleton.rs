//! Bones and animations, in Source space (Z-up, +X forward) like [`crate::mesh`].
//!
//! Poses are stored as bone-to-world transforms. SMD files want each bone
//! relative to its parent; [`Skeleton::locals`] converts when writing.
//! Every transform is rigid (rotation and translation): Source bones can't scale.

use glam::{Affine3A, EulerRot, Mat4, Quat, Vec3, Vec4};

#[derive(Clone, Debug, PartialEq)]
pub struct Bone {
    /// Name as in the source file. Not sanitized: GMod matches bones by name when
    /// it merges one model's bones onto another's, and Valve's names contain dots
    /// (`ValveBiped.Bip01_R_Hand`).
    pub name: String,
    /// Always an earlier bone, so parents come before their children.
    pub parent: Option<usize>,
    /// Bone-to-world transform in the bind (rest) pose: the pose the mesh is modelled in.
    pub bind: Affine3A,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Skeleton {
    pub bones: Vec<Bone>,
}

/// One animation, sampled at a fixed rate.
#[derive(Clone, Debug, PartialEq)]
pub struct Animation {
    pub name: String,
    pub fps: f32,
    /// Bone-to-world transform of every bone (indexed like [`Skeleton::bones`]) per frame.
    pub frames: Vec<Vec<Affine3A>>,
}

impl Animation {
    /// Length in seconds: the time of the last frame.
    pub fn duration(&self) -> f32 {
        self.frames.len().saturating_sub(1) as f32 / self.fps
    }

    /// Multiplies every translation by `factor`, like [`crate::mesh::Mesh::scale`].
    pub fn scale(&mut self, factor: f32) {
        for t in self.frames.iter_mut().flatten() {
            t.translation *= factor;
        }
    }
}

/// What [`Skeleton::retarget_rest`] did.
#[derive(Clone, Debug, PartialEq)]
pub struct Retarget {
    /// Names of the bones that got the other skeleton's rest pose.
    pub matched: Vec<String>,
    /// How far (in the skeleton's units) the farthest matched bone sat from the
    /// other skeleton's rest pose, once that was moved to fit. Near zero when the
    /// bind pose is the same posture; large when it isn't (say a T-pose against
    /// an A-pose), and then the result is only a best effort.
    pub misfit: f32,
}

impl Skeleton {
    pub fn find(&self, name: &str) -> Option<usize> {
        self.bones.iter().position(|b| b.name == name)
    }

    pub fn bind_pose(&self) -> Vec<Affine3A> {
        self.bones.iter().map(|b| b.bind).collect()
    }

    /// Each bone's transform relative to its parent, from bone-to-world transforms.
    pub fn locals(&self, worlds: &[Affine3A]) -> Vec<Affine3A> {
        self.bones
            .iter()
            .zip(worlds)
            .map(|(bone, &world)| match bone.parent {
                Some(p) => worlds[p].inverse() * world,
                None => world,
            })
            .collect()
    }

    /// Multiplies every translation by `factor`, like [`crate::mesh::Mesh::scale`].
    pub fn scale(&mut self, factor: f32) {
        for b in &mut self.bones {
            b.bind.translation *= factor;
        }
    }

    /// Whether `bone` is `ancestor` or one of its descendants.
    pub fn is_under(&self, mut bone: usize, ancestor: usize) -> bool {
        loop {
            if bone == ancestor {
                return true;
            }
            match self.bones[bone].parent {
                Some(p) => bone = p,
                None => return false,
            }
        }
    }

    /// Gives every bone that `rest` also has (matched by name) the axes of its
    /// rest pose in `rest`, without changing how the model moves.
    ///
    /// GMod copies bones between models by name (bone merging), so a bone's axes
    /// must point the same way as in the model it merges with, or whatever is
    /// skinned to it comes out twisted. Blender rolls bones to its own convention,
    /// so a rig that went through Blender keeps the names but not the axes. Its
    /// glTF importer can also leave the whole rest pose moved: it binds the root
    /// bone where its node is posed.
    ///
    /// So the bind pose here is taken to be `rest`'s, moved as a whole by a rigid
    /// `T` (fitted to the matched bones' positions) and with each bone's axes
    /// turned. With `R` a bone's bind pose here and `V` the one in `rest`, the
    /// turn is `O`, the rotation of `R⁻¹ · T · V`, and every pose `W` becomes
    /// `W · O`: the same position, `rest`'s axes. The bind pose becomes `R · O`,
    /// and a vertex skinned to the bone ends up where it did before, because
    /// `W' · (R · O)⁻¹ = W · R⁻¹`. Bones not in `rest` (a weapon's own bones)
    /// keep their world motion; only their parent-relative transforms change.
    pub fn retarget_rest(&mut self, animations: &mut [Animation], rest: &Skeleton) -> Retarget {
        let pairs: Vec<(usize, Affine3A)> = self
            .bones
            .iter()
            .enumerate()
            .filter_map(|(i, bone)| Some((i, rest.bones[rest.find(&bone.name)?].bind)))
            .collect();
        let from: Vec<Vec3> = pairs.iter().map(|(_, v)| Vec3::from(v.translation)).collect();
        let to: Vec<Vec3> = pairs.iter().map(|&(i, _)| Vec3::from(self.bones[i].bind.translation)).collect();
        let fit = fit_rigid(&from, &to);
        let misfit = from.iter().zip(&to).map(|(&a, &b)| fit.transform_point3(a).distance(b)).fold(0.0, f32::max);
        let mut offsets: Vec<Option<Affine3A>> = vec![None; self.bones.len()];
        for &(i, v) in &pairs {
            let (_, turn, _) = (self.bones[i].bind.inverse() * fit * v).to_scale_rotation_translation();
            offsets[i] = Some(Affine3A::from_quat(turn.normalize()));
        }
        for (bone, offset) in self.bones.iter_mut().zip(&offsets) {
            if let Some(offset) = offset {
                bone.bind = rigid(bone.bind * *offset);
            }
        }
        for frame in animations.iter_mut().flat_map(|a| a.frames.iter_mut()) {
            for (world, offset) in frame.iter_mut().zip(&offsets) {
                if let Some(offset) = offset {
                    *world = rigid(*world * *offset);
                }
            }
        }
        Retarget { matched: pairs.iter().map(|&(i, _)| self.bones[i].name.clone()).collect(), misfit }
    }
}

/// The rigid transform that best moves the points `from` onto `to` (least
/// squares, Horn's quaternion method). With fewer than three points, or all of
/// them on a line, the rotation can't be told and only the centroid moves.
pub fn fit_rigid(from: &[Vec3], to: &[Vec3]) -> Affine3A {
    let n = from.len().min(to.len());
    if n == 0 {
        return Affine3A::IDENTITY;
    }
    let centroid = |p: &[Vec3]| p[..n].iter().copied().sum::<Vec3>() / n as f32;
    let (ca, cb) = (centroid(from), centroid(to));
    let a: Vec<Vec3> = from[..n].iter().map(|&p| p - ca).collect();
    let b: Vec<Vec3> = to[..n].iter().map(|&p| p - cb).collect();
    let shift = Affine3A::from_translation(cb - ca);

    // Collinear (or coincident) points leave a rotation about the line free.
    let far = a.iter().copied().max_by(|x, y| x.length_squared().total_cmp(&y.length_squared())).unwrap();
    let extent = far.length();
    let dir = far.normalize_or_zero();
    let width = a.iter().map(|p| p.cross(dir).length()).fold(0.0, f32::max);
    if n < 3 || extent < 1e-6 || width < 1e-3 * extent {
        return shift;
    }

    // Cross-covariance, then the 4x4 matrix whose top eigenvector is the rotation.
    let mut s = [[0.0f32; 3]; 3];
    for (p, q) in a.iter().zip(&b) {
        for (r, pr) in p.to_array().into_iter().enumerate() {
            for (c, qc) in q.to_array().into_iter().enumerate() {
                s[r][c] += pr * qc;
            }
        }
    }
    let [[xx, xy, xz], [yx, yy, yz], [zx, zy, zz]] = s;
    let rows = [
        [xx + yy + zz, yz - zy, zx - xz, xy - yx],
        [yz - zy, xx - yy - zz, xy + yx, zx + xz],
        [zx - xz, xy + yx, -xx + yy - zz, yz + zy],
        [xy - yx, zx + xz, yz + zy, -xx - yy + zz],
    ];
    // Shifted so every eigenvalue is positive, power iteration finds the largest.
    let bound: f32 = a.iter().zip(&b).map(|(p, q)| p.length() * q.length()).sum::<f32>() + 1e-6;
    let m = Mat4::from_cols_array_2d(&rows) + Mat4::from_diagonal(Vec4::splat(bound));
    let mut q = Vec4::new(1.0, 0.3, 0.2, 0.1).normalize();
    for _ in 0..500 {
        q = (m * q).normalize();
    }
    let rotation = Quat::from_xyzw(q.y, q.z, q.w, q.x).normalize();
    Affine3A::from_translation(cb) * Affine3A::from_quat(rotation) * Affine3A::from_translation(-ca)
}

/// `t` with any scale removed. Returns it unchanged if it is already rigid.
pub fn rigid(t: Affine3A) -> Affine3A {
    let (_, rotation, translation) = t.to_scale_rotation_translation();
    Affine3A::from_rotation_translation(rotation.normalize(), translation)
}

/// Whether `t` scales anything by more than a rounding error.
pub fn has_scale(t: &Affine3A) -> bool {
    let (scale, _, _) = t.to_scale_rotation_translation();
    (scale - Vec3::ONE).abs().max_element() > 1e-3
}

/// SMD rotation angles (x, y, z) in radians. studiomdl builds the rotation as
/// `Rz(z) · Ry(y) · Rx(x)`.
pub fn smd_euler(q: Quat) -> [f32; 3] {
    let (z, y, x) = q.normalize().to_euler(EulerRot::ZYX);
    [x, y, z]
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Mat3;

    fn affine(axis: Vec3, angle: f32, t: [f32; 3]) -> Affine3A {
        Affine3A::from_rotation_translation(Quat::from_axis_angle(axis.normalize(), angle), Vec3::from(t))
    }

    fn close(a: Affine3A, b: Affine3A) -> bool {
        a.abs_diff_eq(b, 1e-4)
    }

    /// A three-bone chain: arm -> hand -> tool.
    fn chain() -> Skeleton {
        let arm = affine(Vec3::Z, 0.3, [0.0, 0.0, 10.0]);
        let hand = arm * affine(Vec3::X, 0.5, [8.0, 0.0, 0.0]);
        let tool = hand * affine(Vec3::Y, -0.2, [2.0, 1.0, 0.0]);
        Skeleton {
            bones: vec![
                Bone { name: "arm".into(), parent: None, bind: arm },
                Bone { name: "hand".into(), parent: Some(0), bind: hand },
                Bone { name: "tool".into(), parent: Some(1), bind: tool },
            ],
        }
    }

    #[test]
    fn smd_euler_matches_studiomdl_order() {
        for q in [
            Quat::IDENTITY,
            Quat::from_rotation_x(0.7),
            Quat::from_rotation_z(-2.0),
            Quat::from_axis_angle(Vec3::new(1.0, -2.0, 0.5).normalize(), 1.3),
            Quat::from_axis_angle(Vec3::new(0.2, 1.0, 0.1).normalize(), 3.0),
        ] {
            let [x, y, z] = smd_euler(q);
            let m = Mat3::from_rotation_z(z) * Mat3::from_rotation_y(y) * Mat3::from_rotation_x(x);
            assert!(m.abs_diff_eq(Mat3::from_quat(q), 1e-5), "{q:?} -> {:?}", [x, y, z]);
        }
    }

    #[test]
    fn locals_rebuild_worlds() {
        let skel = chain();
        let worlds = skel.bind_pose();
        let locals = skel.locals(&worlds);
        assert!(close(locals[0], worlds[0]));
        assert!(close(worlds[0] * locals[1] * locals[2], worlds[2]));
        assert!(close(locals[2], affine(Vec3::Y, -0.2, [2.0, 1.0, 0.0])));
    }

    #[test]
    fn retarget_rest_keeps_skinned_vertices_in_place() {
        let mut skel = chain();
        // The "Valve" rest pose: same names, different axes (and a slightly moved hand).
        let rest = Skeleton {
            bones: vec![
                Bone { name: "arm".into(), parent: None, bind: affine(Vec3::X, 1.0, [0.0, 0.0, 10.0]) },
                Bone { name: "hand".into(), parent: Some(0), bind: affine(Vec3::new(1.0, 1.0, 0.0), 2.0, [7.5, 0.5, 9.0]) },
            ],
        };
        // Two frames: the bind pose, then everything swung around.
        let swing = affine(Vec3::new(0.0, 1.0, 1.0), 0.8, [1.0, 2.0, 3.0]);
        let posed: Vec<Affine3A> = skel.bind_pose().iter().map(|&w| swing * w * affine(Vec3::Z, 0.1, [0.0; 3])).collect();
        let mut anims = vec![Animation { name: "a".into(), fps: 30.0, frames: vec![skel.bind_pose(), posed] }];
        let before = anims.clone();
        let old = skel.clone();

        let result = skel.retarget_rest(&mut anims, &rest);
        assert_eq!(result.matched, ["arm", "hand"]);
        // Two points fix no rotation: the rest pose is only moved to fit, so each
        // bone gets the rest's axes where it is.
        for b in 0..2 {
            let expected = Affine3A { translation: old.bones[b].bind.translation, ..rest.bones[b].bind };
            assert!(close(skel.bones[b].bind, expected), "bone {b}");
        }
        assert!(result.misfit > 0.1, "the hand was moved: {}", result.misfit);
        assert!(close(skel.bones[2].bind, old.bones[2].bind), "unmatched bones keep their pose");

        // A vertex (in bind-pose world space) skinned to each bone lands in the same place.
        let v = Vec3::new(3.0, -1.0, 12.0);
        for (f, frame) in anims[0].frames.iter().enumerate() {
            for b in 0..3 {
                let was = before[0].frames[f][b] * old.bones[b].bind.inverse();
                let now = frame[b] * skel.bones[b].bind.inverse();
                assert!(was.transform_point3(v).abs_diff_eq(now.transform_point3(v), 1e-3), "frame {f} bone {b}");
            }
        }
    }

    #[test]
    fn retarget_rest_fits_a_moved_rest_pose() {
        // The bind pose is the rest pose moved as a whole, with every bone's axes rolled.
        let rest = Skeleton {
            bones: vec![
                Bone { name: "spine".into(), parent: None, bind: affine(Vec3::X, 0.4, [0.0, 0.0, 0.0]) },
                Bone { name: "arm".into(), parent: Some(0), bind: affine(Vec3::Y, 1.0, [3.0, -8.0, 1.0]) },
                Bone { name: "hand".into(), parent: Some(1), bind: affine(Vec3::Z, -0.5, [10.0, -9.0, -6.0]) },
            ],
        };
        let moved = affine(Vec3::new(0.3, -1.0, 0.2), 0.9, [2.0, -11.0, 0.5]);
        let roll = [affine(Vec3::Y, 1.2, [0.0; 3]), affine(Vec3::X, -0.7, [0.0; 3]), affine(Vec3::Z, 2.0, [0.0; 3])];
        let mut skel = rest.clone();
        for (b, r) in skel.bones.iter_mut().zip(roll) {
            b.bind = moved * b.bind * r;
        }
        let posed: Vec<Affine3A> = skel.bind_pose().iter().map(|&w| affine(Vec3::Z, 0.3, [4.0, 0.0, 0.0]) * w).collect();
        let mut anims = vec![Animation { name: "a".into(), fps: 30.0, frames: vec![skel.bind_pose(), posed.clone()] }];

        let result = skel.retarget_rest(&mut anims, &rest);
        assert!(result.misfit < 1e-3, "{}", result.misfit);
        for (b, bone) in skel.bones.iter().enumerate() {
            assert!(close(bone.bind, moved * rest.bones[b].bind), "bone {b} has the rest axes");
            // Positions stay; orientations are the rest axes carried along.
            let now = anims[0].frames[1][b];
            assert!(close(now, posed[b] * roll[b].inverse()), "bone {b}");
        }
    }

    #[test]
    fn fit_rigid_recovers_a_transform() {
        let t = affine(Vec3::new(1.0, 2.0, -0.5), 2.5, [3.0, -4.0, 7.0]);
        let from = [Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 5.0, 1.0), Vec3::new(-2.0, 1.0, 3.0), Vec3::new(4.0, 4.0, -1.0)];
        let to: Vec<Vec3> = from.iter().map(|&p| t.transform_point3(p)).collect();
        assert!(close(fit_rigid(&from, &to), t));
        // Collinear points: translation only.
        let line = [Vec3::ZERO, Vec3::X, Vec3::X * 2.0];
        let shifted: Vec<Vec3> = line.iter().map(|&p| p + Vec3::Y).collect();
        assert!(close(fit_rigid(&line, &shifted), Affine3A::from_translation(Vec3::Y)));
    }

    #[test]
    fn rigid_drops_scale() {
        let t = Affine3A::from_scale_rotation_translation(Vec3::splat(2.0), Quat::from_rotation_y(0.4), Vec3::X);
        assert!(has_scale(&t));
        let r = rigid(t);
        assert!(!has_scale(&r));
        assert!(close(r, affine(Vec3::Y, 0.4, [1.0, 0.0, 0.0])));
    }

    #[test]
    fn under() {
        let skel = chain();
        assert!(skel.is_under(2, 1) && skel.is_under(1, 1) && !skel.is_under(0, 1));
    }
}
