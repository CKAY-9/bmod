//! Compiled model headers (`.mdl`, versions 44 to 49): bones, textures and
//! the body part / model / mesh layout that the VVD and VTX files fill in.

use anyhow::{Result, bail};
use glam::{Affine3A, Quat, Vec3};

use super::Bytes;
use crate::skeleton::{Bone, Skeleton};

const BONE_SIZE: usize = 216;
const TEXTURE_SIZE: usize = 64;
const BODYPART_SIZE: usize = 16;
const MODEL_SIZE: usize = 148;
const MESH_SIZE: usize = 116;
/// Size of one vertex in a VVD file; models store their first vertex as a byte offset.
pub const VVD_VERTEX_SIZE: usize = 48;

#[derive(Clone, Debug)]
pub struct MdlBone {
    pub name: String,
    pub parent: Option<usize>,
    /// Relative to the parent bone.
    pub pos: Vec3,
    pub quat: Quat,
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

        Ok(Self { version, checksum, bones, textures, cd_textures, skin, body_parts })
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

    /// Material name of a mesh in the default skin, as listed in [`Mdl::textures`].
    pub fn material(&self, mesh: &MdlMesh) -> Option<&str> {
        let texture = *self.skin.get(mesh.material).unwrap_or(&mesh.material);
        self.textures.get(texture).map(String::as_str)
    }
}
