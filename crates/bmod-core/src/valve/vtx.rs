//! Compiled model triangles (`.dx90.vtx`, "optimized model" version 7).
//!
//! The file mirrors the MDL's body parts, models and meshes, adding levels of
//! detail and strip groups. Only LOD 0 is read. Triangles come out as vertex
//! indices relative to their MDL mesh (`origMeshVertID`).

use anyhow::{Context, Result, bail};

use super::Bytes;

const HEADER_SIZE: usize = 36;
const VERTEX_SIZE: usize = 9;
const STRIP_TRILIST: u8 = 1;
const STRIP_TRISTRIP: u8 = 2;

/// Strip group and strip header sizes. Newer studiomdl builds (MDL version 49
/// from later engine branches) add topology fields to both.
const LAYOUTS: [(usize, usize); 2] = [(25, 27), (33, 35)];

/// LOD 0 triangles of one MDL mesh.
#[derive(Clone, Debug, PartialEq)]
pub struct VtxMesh {
    pub body_part: usize,
    pub model: usize,
    pub mesh: usize,
    /// Mesh-relative vertex indices, in the file's winding: clockwise seen from
    /// the front, the opposite of glTF and SMD.
    pub triangles: Vec<[u16; 3]>,
}

pub fn parse(bytes: &[u8]) -> Result<Vec<VtxMesh>> {
    let mut last_err = None;
    for layout in LAYOUTS {
        match parse_with(bytes, layout) {
            Ok(meshes) => return Ok(meshes),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap())
}

fn parse_with(bytes: &[u8], (group_size, strip_size): (usize, usize)) -> Result<Vec<VtxMesh>> {
    let b = Bytes(bytes);
    if b.i32(0)? != 7 {
        bail!("unsupported VTX version {}", b.i32(0)?);
    }
    if bytes.len() < HEADER_SIZE {
        bail!("VTX file is truncated");
    }
    let mut out = Vec::new();
    let parts = b.count(28, 8)?;
    let parts_at = b.rel(0, 32)?;
    for bp in 0..parts {
        let bp_at = parts_at + bp * 8;
        let models = b.count(bp_at, 8)?;
        let models_at = b.rel(bp_at, bp_at + 4)?;
        for m in 0..models {
            let m_at = models_at + m * 8;
            if b.count(m_at, 12)? == 0 {
                continue;
            }
            let lod_at = b.rel(m_at, m_at + 4)?; // LOD 0
            let meshes = b.count(lod_at, 9)?;
            let meshes_at = b.rel(lod_at, lod_at + 4)?;
            for k in 0..meshes {
                let mesh_at = meshes_at + k * 9;
                let groups = b.count(mesh_at, group_size)?;
                let groups_at = b.rel(mesh_at, mesh_at + 4)?;
                let mut triangles = Vec::new();
                for g in 0..groups {
                    let g_at = groups_at + g * group_size;
                    read_group(b, g_at, strip_size, &mut triangles)
                        .with_context(|| format!("body part {bp}, model {m}, mesh {k}, strip group {g}"))?;
                }
                out.push(VtxMesh { body_part: bp, model: m, mesh: k, triangles });
            }
        }
    }
    Ok(out)
}

fn read_group(b: Bytes, at: usize, strip_size: usize, out: &mut Vec<[u16; 3]>) -> Result<()> {
    let num_verts = b.count(at, VERTEX_SIZE)?;
    let verts_at = b.rel(at, at + 4)?;
    let num_indices = b.count(at + 8, 2)?;
    let indices_at = b.rel(at, at + 12)?;
    let strips = b.count(at + 16, strip_size)?;
    let strips_at = b.rel(at, at + 20)?;
    let vertex = |i: usize| -> Result<u16> {
        let index = b.u16(indices_at + i * 2)? as usize;
        if index >= num_verts {
            bail!("index {index} out of range ({num_verts} vertices)");
        }
        b.u16(verts_at + index * VERTEX_SIZE + 4) // origMeshVertID
    };
    for s in 0..strips {
        let s_at = strips_at + s * strip_size;
        let count = b.count(s_at, 2)?;
        let first = b.count(s_at + 4, 2)?;
        if first + count > num_indices {
            bail!("strip indices out of range");
        }
        let flags = b.u8(s_at + 18)?;
        if flags & STRIP_TRISTRIP != 0 {
            for i in 0..count.saturating_sub(2) {
                let [x, y, z] = [vertex(first + i)?, vertex(first + i + 1)?, vertex(first + i + 2)?];
                if x != y && y != z && x != z {
                    out.push(if i % 2 == 0 { [x, y, z] } else { [y, x, z] });
                }
            }
        } else if flags & STRIP_TRILIST != 0 || flags == 0 {
            for i in (0..count - count % 3).step_by(3) {
                out.push([vertex(first + i)?, vertex(first + i + 1)?, vertex(first + i + 2)?]);
            }
        } else {
            bail!("unknown strip flags {flags:#x}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One body part, model, LOD and mesh with one strip group of `strips`.
    fn file(group_size: usize, strip_size: usize, verts: &[u16], indices: &[u16], strips: &[(i32, i32, u8)]) -> Vec<u8> {
        let i = |v: i32| v.to_le_bytes();
        let mut out = Vec::new();
        out.extend(i(7));
        out.extend([0u8; 24]);
        out.extend(i(1)); // body parts
        out.extend(i(HEADER_SIZE as i32));
        // body part @36: 1 model at +8
        out.extend(i(1));
        out.extend(i(8));
        // model @44: 1 LOD at +8
        out.extend(i(1));
        out.extend(i(8));
        // LOD @52: 1 mesh at +12
        out.extend(i(1));
        out.extend(i(12));
        out.extend(0f32.to_le_bytes());
        // mesh @64: 1 strip group at +9
        out.extend(i(1));
        out.extend(i(9));
        out.push(0);
        // strip group @73
        let g = out.len();
        let verts_at = group_size;
        let indices_at = verts_at + verts.len() * VERTEX_SIZE;
        let strips_at = indices_at + indices.len() * 2;
        for v in [verts.len(), verts_at, indices.len(), indices_at, strips.len(), strips_at] {
            out.extend(i(v as i32));
        }
        out.resize(g + group_size, 0);
        for &v in verts {
            out.extend([0, 0, 0, 1]);
            out.extend(v.to_le_bytes());
            out.extend([0, 0, 0]);
        }
        for &x in indices {
            out.extend(x.to_le_bytes());
        }
        for &(count, first, flags) in strips {
            let s = out.len();
            out.extend(i(count));
            out.extend(i(first));
            out.resize(s + 18, 0);
            out.push(flags);
            out.resize(s + strip_size, 0);
        }
        out
    }

    #[test]
    fn reads_triangle_lists_in_both_layouts() {
        for (g, s) in LAYOUTS {
            let bytes = file(g, s, &[10, 11, 12, 13], &[0, 1, 2, 2, 1, 3], &[(6, 0, STRIP_TRILIST)]);
            let meshes = parse(&bytes).unwrap();
            assert_eq!(meshes.len(), 1);
            assert_eq!(meshes[0].triangles, [[10, 11, 12], [12, 11, 13]], "layout {g}/{s}");
        }
    }

    #[test]
    fn reads_triangle_strips() {
        let bytes = file(25, 27, &[0, 1, 2, 3, 4], &[0, 1, 2, 3, 3, 4], &[(6, 0, STRIP_TRISTRIP)]);
        // 012, 213 (flipped), 233 and 334 are degenerate and skipped.
        assert_eq!(parse(&bytes).unwrap()[0].triangles, [[0, 1, 2], [2, 1, 3]]);
    }
}
