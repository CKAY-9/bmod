//! Bones and animations, in Source space (Z-up, +X forward) like [`crate::mesh`].
//!
//! Poses are stored as bone-to-world transforms. SMD files want each bone
//! relative to its parent; [`Skeleton::locals`] converts when writing.
//! Every transform is rigid (rotation and translation): Source bones can't scale.

use glam::{Affine3A, EulerRot, Quat, Vec3};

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

    /// Gives every bone that `rest` also has (matched by name) the rest pose from
    /// `rest`, without changing how the model moves. Returns the matched bone names.
    ///
    /// GMod copies bones between models by name (bone merging), so a bone's axes
    /// must point the same way as in the model it merges with, or whatever is
    /// skinned to it comes out twisted. Blender rolls bones to its own convention,
    /// so a rig that went through Blender keeps the names but not the axes.
    ///
    /// With `R` the bone's bind pose here and `V` the one in `rest`, every pose
    /// `W` becomes `W · R⁻¹ · V`. In the bind pose that is exactly `V`, and a
    /// vertex skinned to the bone ends up where it did before, because
    /// `W' · V⁻¹ = W · R⁻¹`. Bones not in `rest` (a weapon's own bones) keep their
    /// world motion; only their parent-relative transforms change.
    pub fn retarget_rest(&mut self, animations: &mut [Animation], rest: &Skeleton) -> Vec<String> {
        let mut matched = Vec::new();
        let offsets: Vec<Option<Affine3A>> = self
            .bones
            .iter()
            .map(|bone| {
                let v = rest.find(&bone.name)?;
                matched.push(bone.name.clone());
                Some(bone.bind.inverse() * rest.bones[v].bind)
            })
            .collect();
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
        matched
    }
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

        let matched = skel.retarget_rest(&mut anims, &rest);
        assert_eq!(matched, ["arm", "hand"]);
        assert!(close(skel.bones[0].bind, rest.bones[0].bind));
        assert!(close(skel.bones[1].bind, rest.bones[1].bind));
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
