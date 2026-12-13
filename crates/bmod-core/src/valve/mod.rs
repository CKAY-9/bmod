//! Reading Valve's formats from a Garry's Mod install: VPK archives, compiled
//! models (MDL, VVD, VTX) and materials (VMT, VTF).
//!
//! BMod uses these to export GMod's viewmodel arms as a rig to animate in
//! Blender, and to read the exact rest pose of Valve's bones so a rig that went
//! through Blender can be put back on them (see
//! [`crate::skeleton::Skeleton::retarget_rest`]).

pub mod material;
pub mod mdl;
pub mod vpk;
pub mod vtx;
pub mod vvd;

pub use vpk::{GameFs, Vpk};

use anyhow::{Context, Result, bail};

/// Little-endian reads with bounds checks, for parsing untrusted files.
#[derive(Clone, Copy)]
pub(crate) struct Bytes<'a>(pub &'a [u8]);

impl<'a> Bytes<'a> {
    pub fn slice(&self, offset: usize, len: usize) -> Result<&'a [u8]> {
        offset
            .checked_add(len)
            .and_then(|end| self.0.get(offset..end))
            .with_context(|| format!("file is truncated (wanted {len} bytes at {offset})"))
    }

    pub fn array<const N: usize>(&self, offset: usize) -> Result<[u8; N]> {
        Ok(self.slice(offset, N)?.try_into().unwrap())
    }

    pub fn u8(&self, offset: usize) -> Result<u8> {
        Ok(self.array::<1>(offset)?[0])
    }

    pub fn u16(&self, offset: usize) -> Result<u16> {
        self.array(offset).map(u16::from_le_bytes)
    }

    pub fn i32(&self, offset: usize) -> Result<i32> {
        self.array(offset).map(i32::from_le_bytes)
    }

    pub fn u32(&self, offset: usize) -> Result<u32> {
        self.array(offset).map(u32::from_le_bytes)
    }

    pub fn f32(&self, offset: usize) -> Result<f32> {
        self.array(offset).map(f32::from_le_bytes)
    }

    pub fn vec3(&self, offset: usize) -> Result<glam::Vec3> {
        Ok(glam::Vec3::new(self.f32(offset)?, self.f32(offset + 4)?, self.f32(offset + 8)?))
    }

    /// A count that must be non-negative and not absurd for this file's size.
    pub fn count(&self, offset: usize, item_size: usize) -> Result<usize> {
        let n = self.i32(offset)?;
        if n < 0 || n as usize * item_size.max(1) > self.0.len() {
            bail!("bad count {n} at {offset}");
        }
        Ok(n as usize)
    }

    /// An `i32` that must not be negative, such as an index into another file.
    pub fn index(&self, offset: usize) -> Result<usize> {
        let n = self.i32(offset)?;
        if n < 0 {
            bail!("negative value {n} at {offset}");
        }
        Ok(n as usize)
    }

    /// `base + relative`, for the many offsets Valve stores relative to a struct.
    pub fn rel(&self, base: usize, offset_field: usize) -> Result<usize> {
        let rel = self.i32(offset_field)?;
        let at = base as i64 + rel as i64;
        if at < 0 || at as usize > self.0.len() {
            bail!("offset out of range at {offset_field}");
        }
        Ok(at as usize)
    }

    /// NUL-terminated string at `offset`.
    pub fn cstr(&self, offset: usize) -> Result<&'a str> {
        let rest = self.0.get(offset..).context("string offset out of range")?;
        let end = rest.iter().position(|&b| b == 0).context("unterminated string")?;
        std::str::from_utf8(&rest[..end]).context("string is not UTF-8")
    }
}
