//! Compiled model headers (`.mdl`, versions 44 to 49): bones, textures and
//! the body part / model / mesh layout that the VVD and VTX files fill in.

use anyhow::{Context, Result, bail};
use glam::{Affine3A, EulerRot, Quat, Vec3};

use super::Bytes;
use crate::skeleton::{Bone, Skeleton};

const BONE_SIZE: usize = 216;
const TEXTURE_SIZE: usize = 64;
const BODYPART_SIZE: usize = 16;
const MODEL_SIZE: usize = 148;
const MESH_SIZE: usize = 116;
const ANIMDESC_SIZE: usize = 100;
const SEQDESC_SIZE: usize = 212;

// mstudioanim_t flags
const ANIM_RAWPOS: u8 = 0x01;
const ANIM_RAWROT: u8 = 0x02;
const ANIM_ANIMPOS: u8 = 0x04;
const ANIM_ANIMROT: u8 = 0x08;
const ANIM_DELTA: u8 = 0x10;
const ANIM_RAWROT2: u8 = 0x20;
/// Size of one vertex in a VVD file; models store their first vertex as a byte offset.
pub const VVD_VERTEX_SIZE: usize = 48;

#[derive(Clone, Debug)]
pub struct MdlBone {
    pub name: String,
    pub parent: Option<usize>,
    /// Relative to the parent bone.
    pub pos: Vec3,
    pub quat: Quat,
    /// The rotation as Euler angles; animations store rotations relative to it.
    pub rot: Vec3,
    pub pos_scale: Vec3,
    pub rot_scale: Vec3,
}

/// An animation stored in the model (`mstudioanimdesc_t`), not yet decoded.
#[derive(Clone, Debug)]
pub struct MdlAnimation {
    pub name: String,
    pub frames: usize,
    /// Offset of this animation's description in the file.
    desc: usize,
}

/// A sequence and the activity it plays for, such as `ACT_VM_IDLE`.
#[derive(Clone, Debug)]
pub struct MdlSequence {
    pub name: String,
    pub activity: String,
    /// Index into [`Mdl::animations`] of its first animation.
    pub animation: usize,
}

#[derive(Clone, Debug)]
pub struct MdlMesh {
    /// Index into the skin table (see [`Mdl::material`]).
    pub material: usize,
    /// First vertex, relative to the model's first vertex.
    pub vertex_offset: usize,
    pub num_vertices: usize,
}

#[derive(Clone, Debug)]
pub struct MdlModel {
    pub name: String,
    /// First vertex in the VVD vertex list.
    pub vertex_start: usize,
    pub num_vertices: usize,
    pub meshes: Vec<MdlMesh>,
}

#[derive(Clone, Debug)]
pub struct BodyPart {
    pub name: String,
    pub models: Vec<MdlModel>,
}

#[derive(Clone, Debug)]
pub struct Mdl {
    pub version: i32,
    pub checksum: i32,
    pub bones: Vec<MdlBone>,
    /// Material names, relative to one of `cd_textures`.
    pub textures: Vec<String>,
    /// Folders under `materials/` to look for `textures` in.
    pub cd_textures: Vec<String>,
    /// Default skin: texture index for each skin reference.
    pub skin: Vec<usize>,
    pub body_parts: Vec<BodyPart>,
    pub animations: Vec<MdlAnimation>,
    pub sequences: Vec<MdlSequence>,
    bytes: Vec<u8>,
}

impl Mdl {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let b = Bytes(bytes);
        if b.slice(0, 4)? != b"IDST" {
            bail!("not a compiled model (no IDST header)");
        }
        let version = b.i32(4)?;
        if !(44..=49).contains(&version) {
            bail!("unsupported model version {version}");
        }
        let checksum = b.i32(8)?;

        let bone_count = b.count(156, BONE_SIZE)?;
        let bone_index = b.rel(0, 160)?;
        let bones = (0..bone_count)
            .map(|i| {
                let at = bone_index + i * BONE_SIZE;
                let parent = b.i32(at + 4)?;
                Ok(MdlBone {
                    name: b.cstr(b.rel(at, at)?)?.to_string(),
                    parent: (parent >= 0 && (parent as usize) < i).then_some(parent as usize),
                    pos: b.vec3(at + 32)?,
                    quat: Quat::from_xyzw(b.f32(at + 44)?, b.f32(at + 48)?, b.f32(at + 52)?, b.f32(at + 56)?).normalize(),
                    rot: b.vec3(at + 60)?,
                    pos_scale: b.vec3(at + 72)?,
                    rot_scale: b.vec3(at + 84)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let texture_count = b.count(204, TEXTURE_SIZE)?;
        let texture_index = b.rel(0, 208)?;
        let textures = (0..texture_count)
            .map(|i| {
                let at = texture_index + i * TEXTURE_SIZE;
                Ok(b.cstr(b.rel(at, at)?)?.to_string())
            })
            .collect::<Result<Vec<_>>>()?;
        let cd_count = b.count(212, 4)?;
        let cd_index = b.rel(0, 216)?;
        let cd_textures = (0..cd_count)
            .map(|i| Ok(b.cstr(b.rel(0, cd_index + i * 4)?)?.to_string()))
            .collect::<Result<Vec<_>>>()?;
        let skin_refs = b.count(220, 2)?;
        let skin_index = b.rel(0, 228)?;
        let skin = (0..skin_refs).map(|i| Ok(b.u16(skin_index + i * 2)? as usize)).collect::<Result<Vec<_>>>()?;

        let part_count = b.count(232, BODYPART_SIZE)?;
        let part_index = b.rel(0, 236)?;
        let body_parts = (0..part_count)
            .map(|i| {
                let at = part_index + i * BODYPART_SIZE;
                let model_count = b.count(at + 4, MODEL_SIZE)?;
                let model_index = b.rel(at, at + 12)?;
                let models = (0..model_count)
                    .map(|m| {
                        let at = model_index + m * MODEL_SIZE;
                        let mesh_count = b.count(at + 72, MESH_SIZE)?;
                        let mesh_index = b.rel(at, at + 76)?;
                        let meshes = (0..mesh_count)
                            .map(|k| {
                                let at = mesh_index + k * MESH_SIZE;
                                Ok(MdlMesh {
                                    material: b.index(at)?,
                                    num_vertices: b.index(at + 8)?,
                                    vertex_offset: b.index(at + 12)?,
                                })
                            })
                            .collect::<Result<Vec<_>>>()?;
                        let name = String::from_utf8_lossy(b.slice(at, 64)?).trim_end_matches('\0').to_string();
                        let name = name.split('\0').next().unwrap_or_default().to_string();
                        Ok(MdlModel {
                            name,
                            num_vertices: b.index(at + 80)?,
                            vertex_start: b.index(at + 84)? / VVD_VERTEX_SIZE,
                            meshes,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(BodyPart { name: b.cstr(b.rel(at, at)?)?.to_string(), models })
            })
            .collect::<Result<Vec<_>>>()?;

        let anim_count = b.count(180, ANIMDESC_SIZE)?;
        let anim_index = b.rel(0, 184)?;
        let animations = (0..anim_count)
            .map(|i| {
                let desc = anim_index + i * ANIMDESC_SIZE;
                Ok(MdlAnimation { name: b.cstr(b.rel(desc, desc + 4)?)?.to_string(), frames: b.index(desc + 16)?, desc })
            })
            .collect::<Result<Vec<_>>>()?;
        let seq_count = b.count(188, SEQDESC_SIZE)?;
        let seq_index = b.rel(0, 192)?;
        let sequences = (0..seq_count)
            .map(|i| {
                let at = seq_index + i * SEQDESC_SIZE;
                // The first entry of the blend table (animindexindex, relative) is its animation.
                let blend = b.rel(at, at + 60)?;
                Ok(MdlSequence {
                    name: b.cstr(b.rel(at, at + 4)?)?.to_string(),
                    activity: b.cstr(b.rel(at, at + 8)?)?.to_string(),
                    animation: b.u16(blend)? as usize,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(Self { version, checksum, bones, textures, cd_textures, skin, body_parts, animations, sequences, bytes: bytes.to_vec() })
    }

    /// Each bone's transform relative to its parent in the first frame of an
    /// animation. Bones the animation doesn't move keep their rest transform.
    pub fn first_frame(&self, animation: &MdlAnimation) -> Result<Vec<Affine3A>> {
        self.frame(animation, 0)
    }

    /// Like [`Mdl::first_frame`], for any frame (clamped to the last).
    pub fn frame(&self, animation: &MdlAnimation, frame: usize) -> Result<Vec<Affine3A>> {
        let b = Bytes(&self.bytes);
        let desc = animation.desc;
        if b.i32(desc + 52)? != 0 {
            bail!("animation '{}' is stored in a separate .ani file", animation.name);
        }
        let frame = frame.min(animation.frames.saturating_sub(1));
        // Long animations are split into sections of `section_frames` frames.
        let section_frames = b.index(desc + 84)?;
        let (anim, frame) = if section_frames != 0 {
            let section = frame / section_frames;
            let sections = b.rel(desc, desc + 80)?;
            (b.rel(desc, sections + section * 8 + 4)?, frame - section * section_frames)
        } else {
            (b.rel(desc, desc + 56)?, frame)
        };
        let mut pose: Vec<(Vec3, Quat)> = self.bones.iter().map(|bone| (bone.pos, bone.quat)).collect();
        let mut at = anim;
        for _ in 0..self.bones.len() {
            let bone_index = b.u8(at)? as usize;
            let flags = b.u8(at + 1)?;
            let next = b.u16(at + 2)? as i16;
            let bone = self.bones.get(bone_index).context("animation names a missing bone")?;
            let delta = flags & ANIM_DELTA != 0;
            let mut data = at + 4;
            let rotation = if flags & ANIM_RAWROT != 0 {
                data += 6;
                quaternion48(b.array(at + 4)?)
            } else if flags & ANIM_RAWROT2 != 0 {
                data += 8;
                quaternion64(u64::from_le_bytes(b.array(at + 4)?))
            } else if flags & ANIM_ANIMROT != 0 {
                let ptr = data;
                data += 6;
                let mut angles = [0.0f32; 3];
                for (j, angle) in angles.iter_mut().enumerate() {
                    *angle = anim_value(b, ptr, j, frame)? * bone.rot_scale[j] + if delta { 0.0 } else { bone.rot[j] };
                }
                Quat::from_euler(EulerRot::ZYX, angles[2], angles[1], angles[0])
            } else if delta {
                Quat::IDENTITY
            } else {
                bone.quat
            };
            let position = if flags & ANIM_RAWPOS != 0 {
                let h: [u8; 6] = b.array(data)?;
                Vec3::from_array(std::array::from_fn(|j| f16_to_f32(u16::from_le_bytes([h[j * 2], h[j * 2 + 1]]))))
            } else if flags & ANIM_ANIMPOS != 0 {
                let mut p = [0.0f32; 3];
                for (j, v) in p.iter_mut().enumerate() {
                    *v = anim_value(b, data, j, frame)? * bone.pos_scale[j] + if delta { 0.0 } else { bone.pos[j] };
                }
                Vec3::from_array(p)
            } else if delta {
                Vec3::ZERO
            } else {
                bone.pos
            };
            pose[bone_index] = (position, rotation.normalize());
            if next == 0 {
                break;
            }
            at = (at as i64 + next as i64) as usize;
        }
        Ok(pose.into_iter().map(|(p, q)| Affine3A::from_rotation_translation(q, p)).collect())
    }

    /// The skeleton posed by parent-relative `locals` (as from [`Mdl::first_frame`]).
    pub fn posed(&self, locals: &[Affine3A]) -> Vec<Affine3A> {
        let mut worlds: Vec<Affine3A> = Vec::with_capacity(locals.len());
        for (bone, &local) in self.bones.iter().zip(locals) {
            worlds.push(match bone.parent {
                Some(p) => worlds[p] * local,
                None => local,
            });
        }
        worlds
    }

    /// Rest pose as bone-to-world transforms, from each bone's `poseToBone`
    /// matrix: the pose the mesh's vertices are in.
    pub fn reference_pose(&self) -> Result<Vec<Affine3A>> {
        let b = Bytes(&self.bytes);
        let bone_index = b.rel(0, 160)?;
        (0..self.bones.len())
            .map(|i| {
                let at = bone_index + i * BONE_SIZE + 96;
                let m = |r: usize, c: usize| b.f32(at + (r * 4 + c) * 4);
                let matrix = glam::Mat3::from_cols(
                    Vec3::new(m(0, 0)?, m(1, 0)?, m(2, 0)?),
                    Vec3::new(m(0, 1)?, m(1, 1)?, m(2, 1)?),
                    Vec3::new(m(0, 2)?, m(1, 2)?, m(2, 2)?),
                );
                let pose_to_bone = Affine3A::from_mat3_translation(matrix, Vec3::new(m(0, 3)?, m(1, 3)?, m(2, 3)?));
                Ok(crate::skeleton::rigid(pose_to_bone.inverse()))
            })
            .collect()
    }

    /// The bones as a [`Skeleton`] in their rest pose.
    pub fn skeleton(&self) -> Skeleton {
        let mut bones: Vec<Bone> = Vec::with_capacity(self.bones.len());
        for b in &self.bones {
            let local = Affine3A::from_rotation_translation(b.quat, b.pos);
            let bind = match b.parent {
                Some(p) => bones[p].bind * local,
                None => local,
            };
            bones.push(Bone { name: b.name.clone(), parent: b.parent, bind });
        }
        Skeleton { bones }
    }

    pub fn animation(&self, name: &str) -> Option<&MdlAnimation> {
        self.animations.iter().find(|a| a.name.eq_ignore_ascii_case(name))
    }

    /// Material name of a mesh in the default skin, as listed in [`Mdl::textures`].
    pub fn material(&self, mesh: &MdlMesh) -> Option<&str> {
        let texture = *self.skin.get(mesh.material).unwrap_or(&mesh.material);
        self.textures.get(texture).map(String::as_str)
    }
}

/// Value of channel `j` at `frame` from an `mstudioanim_valueptr_t` at `ptr`
/// (three offsets, relative to `ptr`, to run-length encoded values; 0 = all zero).
fn anim_value(b: Bytes, ptr: usize, j: usize, frame: usize) -> Result<f32> {
    let offset = b.u16(ptr + j * 2)? as i16;
    if offset == 0 {
        return Ok(0.0);
    }
    // Runs of {valid: u8, total: u8} followed by `valid` values: the run covers
    // `total` frames, and frames past the valid ones repeat the last value.
    let mut run = (ptr as i64 + offset as i64) as usize;
    let mut k = frame;
    loop {
        let (valid, total) = (b.u8(run)? as usize, b.u8(run + 1)? as usize);
        if valid == 0 || total == 0 {
            bail!("corrupt animation value run");
        }
        if k < total {
            let i = k.min(valid - 1) + 1;
            return Ok(b.u16(run + i * 2)? as i16 as f32);
        }
        k -= total;
        run += (valid + 1) * 2;
    }
}

fn quaternion48(b: [u8; 6]) -> Quat {
    let x = (u16::from_le_bytes([b[0], b[1]]) as f32 - 32768.0) / 32768.0;
    let y = (u16::from_le_bytes([b[2], b[3]]) as f32 - 32768.0) / 32768.0;
    let zw = u16::from_le_bytes([b[4], b[5]]);
    let z = ((zw & 0x7FFF) as f32 - 16384.0) / 16384.0;
    let w = (1.0 - x * x - y * y - z * z).max(0.0).sqrt();
    Quat::from_xyzw(x, y, z, if zw & 0x8000 != 0 { -w } else { w })
}

fn quaternion64(v: u64) -> Quat {
    let c = |shift: u32| ((v >> shift) & 0x1F_FFFF) as f64;
    let x = ((c(0) - 1_048_576.0) / 1_048_576.5) as f32;
    let y = ((c(21) - 1_048_576.0) / 1_048_576.5) as f32;
    let z = ((c(42) - 1_048_576.0) / 1_048_576.5) as f32;
    let w = (1.0 - x * x - y * y - z * z).max(0.0).sqrt();
    Quat::from_xyzw(x, y, z, if v >> 63 != 0 { -w } else { w })
}

fn f16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1F) as i32;
    let frac = (h & 0x3FF) as f32;
    sign * match exp {
        0 => frac * 2f32.powi(-24),
        31 => f32::INFINITY,
        _ => (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_length_values() {
        // valueptr at 0 with channel 0 at offset 6: runs {valid 2, total 3}: 10, 20; {1, 2}: -5
        let mut bytes = vec![6, 0, 0, 0, 0, 0];
        for v in [[2u8, 3], 10i16.to_le_bytes(), 20i16.to_le_bytes(), [1, 2], (-5i16).to_le_bytes()] {
            bytes.extend(v);
        }
        let b = Bytes(&bytes);
        let at = |f| anim_value(b, 0, 0, f).unwrap();
        assert_eq!([at(0), at(1), at(2), at(3), at(4)], [10.0, 20.0, 20.0, -5.0, -5.0]);
        assert_eq!(anim_value(b, 0, 1, 3).unwrap(), 0.0, "offset 0 means zero");
    }

    #[test]
    fn packed_values() {
        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0xC000), -2.0);
        assert_eq!(f16_to_f32(0x3555), 0.333_251_95);
        // Identity: x = y = z = 0 (biased), w positive.
        let q = quaternion48([0x00, 0x80, 0x00, 0x80, 0x00, 0x40]);
        assert!(q.abs_diff_eq(Quat::IDENTITY, 1e-6));
        let q = quaternion64(1_048_576 | (1_048_576 << 21) | (1_048_576 << 42));
        assert!(q.abs_diff_eq(Quat::IDENTITY, 1e-6));
    }
}
