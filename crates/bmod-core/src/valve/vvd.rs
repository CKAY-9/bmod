//! Compiled model vertices (`.vvd`): position, normal, UV and bone weights.

use anyhow::{Result, bail};
use glam::Vec3;

use super::Bytes;
use super::mdl::VVD_VERTEX_SIZE;
use crate::mesh::Links;

const HEADER_SIZE: usize = 64;
const FIXUP_SIZE: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VvdVertex {
    pub pos: Vec3,
    pub normal: Vec3,
    /// Top-left origin, as Source stores it.
    pub uv: [f32; 2],
    /// Indices into the model's bones.
    pub links: Links,
}

/// The vertices of the highest level of detail, in the order the MDL's
/// models and meshes index them.
pub fn parse(bytes: &[u8]) -> Result<Vec<VvdVertex>> {
    let b = Bytes(bytes);
    if b.slice(0, 4)? != b"IDSV" {
        bail!("not a vertex file (no IDSV header)");
    }
    let version = b.i32(4)?;
    if version != 4 {
        bail!("unsupported vertex file version {version}");
    }
    let lod0_count = b.count(16, VVD_VERTEX_SIZE)?;
    let fixup_count = b.count(48, FIXUP_SIZE)?;
    let fixup_start = b.index(52)?;
    let data_start = b.index(56)?;
    if data_start < HEADER_SIZE {
        bail!("bad vertex data offset");
    }
    let read = |i: usize| -> Result<VvdVertex> {
        let at = data_start + i * VVD_VERTEX_SIZE;
        let count = b.u8(at + 15)?.clamp(1, 3) as usize;
        let pairs = (0..count).map(|k| Ok((b.u8(at + 12 + k)? as u16, b.f32(at + 4 * k)?))).collect::<Result<Vec<_>>>()?;
        Ok(VvdVertex {
            links: Links::from_weights(pairs).map_or_else(Links::default, |(l, _)| l),
            pos: b.vec3(at + 16)?,
            normal: b.vec3(at + 28)?,
            uv: [b.f32(at + 40)?, b.f32(at + 44)?],
        })
    };
    // Without fixups the file holds LOD 0's vertices in order. With them, LOD 0
    // is pieced together from runs listed in the fixup table (every run is
    // used by LOD 0, since each run's LOD is the lowest detail using it).
    let order: Vec<usize> = if fixup_count == 0 {
        (0..lod0_count).collect()
    } else {
        let mut order = Vec::with_capacity(lod0_count);
        for f in 0..fixup_count {
            let at = fixup_start + f * FIXUP_SIZE;
            let (source, count) = (b.index(at + 4)?, b.count(at + 8, VVD_VERTEX_SIZE)?);
            order.extend(source..source + count);
        }
        order
    };
    if order.len() != lod0_count {
        bail!("vertex fixups give {} vertices, expected {lod0_count}", order.len());
    }
    order.into_iter().map(read).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vertex(out: &mut Vec<u8>, x: f32, bones: [(u8, f32); 2]) {
        out.extend(bones[0].1.to_le_bytes());
        out.extend(bones[1].1.to_le_bytes());
        out.extend(0f32.to_le_bytes());
        out.extend([bones[0].0, bones[1].0, 0, 2]);
        for f in [x, 0.0, 0.0, 0.0, 0.0, 1.0, 0.25, 0.75] {
            out.extend(f32::to_le_bytes(f));
        }
    }

    fn file(xs: &[f32], lod0: i32, fixups: &[(i32, i32, i32)]) -> Vec<u8> {
        let mut out = b"IDSV".to_vec();
        for v in [4, 0, 1, lod0, 0, 0, 0, 0, 0, 0, 0] {
            out.extend(i32::to_le_bytes(v));
        }
        let fixup_start = HEADER_SIZE as i32;
        let data_start = fixup_start + 12 * fixups.len() as i32;
        for v in [fixups.len() as i32, fixup_start, data_start, 0] {
            out.extend(i32::to_le_bytes(v));
        }
        for &(lod, src, n) in fixups {
            out.extend([lod, src, n].iter().flat_map(|v| v.to_le_bytes()));
        }
        for &x in xs {
            vertex(&mut out, x, [(3, 0.75), (5, 0.25)]);
        }
        out
    }

    #[test]
    fn reads_vertices() {
        let v = parse(&file(&[1.0, 2.0], 2, &[])).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[1].pos, Vec3::new(2.0, 0.0, 0.0));
        assert_eq!(v[0].normal, Vec3::Z);
        assert_eq!(v[0].uv, [0.25, 0.75]);
        assert_eq!(v[0].links.iter().collect::<Vec<_>>(), [(3, 0.75), (5, 0.25)]);
    }

    #[test]
    fn applies_fixups() {
        let v = parse(&file(&[1.0, 2.0, 3.0, 4.0], 3, &[(1, 0, 1), (0, 2, 2)])).unwrap();
        let xs: Vec<f32> = v.iter().map(|v| v.pos.x).collect();
        assert_eq!(xs, [1.0, 3.0, 4.0]);
    }
}
