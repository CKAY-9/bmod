//! Materials: the base texture of a `.vmt`, and decoding `.vtf` images.

use anyhow::{Context, Result, bail};
use image::RgbaImage;
use texpresso::Format;

use super::{Bytes, GameFs};

/// The `$basetexture` of a material (relative to `materials/`, without `.vtf`),
/// following `patch` materials to the one they include.
pub fn base_texture(fs: &GameFs, material: &str) -> Result<Option<String>> {
    let mut path = format!("materials/{}.vmt", material.trim_end_matches(".vmt"));
    for _ in 0..4 {
        let Some(bytes) = fs.read(&path)? else { return Ok(None) };
        let text = String::from_utf8_lossy(&bytes);
        if let Some(tex) = key_value(&text, "$basetexture") {
            return Ok(Some(tex.replace('\\', "/")));
        }
        match key_value(&text, "include") {
            Some(include) => path = include.replace('\\', "/"),
            None => return Ok(None),
        }
    }
    Ok(None)
}

/// First value of `key` (case-insensitive) in KeyValues text, quoted or not.
fn key_value(text: &str, key: &str) -> Option<String> {
    let mut tokens = tokenize(text);
    while let Some(t) = tokens.next() {
        if t.eq_ignore_ascii_case(key) {
            return tokens.next().filter(|v| !matches!(v.as_str(), "{" | "}"));
        }
    }
    None
}

fn tokenize(text: &str) -> impl Iterator<Item = String> + '_ {
    let mut chars = text.chars().peekable();
    std::iter::from_fn(move || {
        loop {
            match chars.peek()? {
                c if c.is_whitespace() => {
                    chars.next();
                }
                '/' => {
                    chars.next();
                    if chars.peek() == Some(&'/') {
                        for c in chars.by_ref() {
                            if c == '\n' {
                                break;
                            }
                        }
                    } else {
                        return Some("/".to_string());
                    }
                }
                '"' => {
                    chars.next();
                    return Some(chars.by_ref().take_while(|&c| c != '"').collect());
                }
                '{' | '}' => return chars.next().map(String::from),
                _ => {
                    let mut s = String::new();
                    while let Some(&c) = chars.peek() {
                        if c.is_whitespace() || c == '"' || c == '{' || c == '}' {
                            break;
                        }
                        s.push(c);
                        chars.next();
                    }
                    return Some(s);
                }
            }
        }
    })
}

/// Pixel formats BMod can decode, with bytes per pixel or the block format.
enum Pixels {
    Raw { bytes: usize, order: [usize; 4] },
    Block(Format),
}

fn pixel_format(code: u32) -> Option<Pixels> {
    // `order` gives the byte index of R, G, B and A (4 = opaque).
    Some(match code {
        0 => Pixels::Raw { bytes: 4, order: [0, 1, 2, 3] },  // RGBA8888
        1 => Pixels::Raw { bytes: 4, order: [3, 2, 1, 0] },  // ABGR8888
        2 => Pixels::Raw { bytes: 3, order: [0, 1, 2, 4] },  // RGB888
        3 => Pixels::Raw { bytes: 3, order: [2, 1, 0, 4] },  // BGR888
        11 => Pixels::Raw { bytes: 4, order: [1, 2, 3, 0] }, // ARGB8888
        12 => Pixels::Raw { bytes: 4, order: [2, 1, 0, 3] }, // BGRA8888
        16 => Pixels::Raw { bytes: 4, order: [2, 1, 0, 4] }, // BGRX8888
        13 | 20 => Pixels::Block(Format::Bc1),                // DXT1, DXT1 with 1-bit alpha
        14 => Pixels::Block(Format::Bc2),                     // DXT3
        15 => Pixels::Block(Format::Bc3),                     // DXT5
        _ => return None,
    })
}

impl Pixels {
    fn size(&self, w: usize, h: usize) -> usize {
        match self {
            Pixels::Raw { bytes, .. } => w * h * bytes,
            Pixels::Block(f) => f.compressed_size(w, h),
        }
    }
}

/// The full-size first frame of a VTF texture.
pub fn decode_vtf(bytes: &[u8]) -> Result<RgbaImage> {
    let b = Bytes(bytes);
    if b.slice(0, 4)? != b"VTF\0" {
        bail!("not a VTF texture");
    }
    let (major, minor) = (b.u32(4)?, b.u32(8)?);
    if major != 7 || minor > 5 {
        bail!("unsupported VTF version {major}.{minor}");
    }
    let header_size = b.u32(12)? as usize;
    let (w, h) = (b.u16(16)? as usize, b.u16(18)? as usize);
    let flags = b.u32(20)?;
    let frames = b.u16(24)?.max(1) as usize;
    let code = b.u32(52)?;
    let mips = b.u8(56)?.max(1) as usize;
    let low_code = b.u32(57)?;
    let (low_w, low_h) = (b.u8(61)? as usize, b.u8(62)? as usize);
    let depth = if minor >= 2 { b.u16(63)?.max(1) as usize } else { 1 };
    let faces = if flags & 0x4000 != 0 { if minor < 5 { 7 } else { 6 } } else { 1 };
    let format = pixel_format(code).with_context(|| format!("unsupported VTF pixel format {code}"))?;
    if w == 0 || h == 0 {
        bail!("empty texture");
    }

    // Image data: mip levels from smallest to largest; the full size comes last.
    let data_start = if minor >= 3 {
        let resources = b.u32(68)? as usize;
        (0..resources.min(32))
            .map(|i| 80 + i * 8)
            .find(|&at| b.slice(at, 3).is_ok_and(|tag| tag == [0x30, 0, 0]))
            .map(|at| b.u32(at + 4).map(|v| v as usize))
            .transpose()?
            .context("VTF has no image data")?
    } else {
        let low = match pixel_format(low_code) {
            Some(f) if low_w > 0 && low_h > 0 => f.size(low_w, low_h),
            _ => 0,
        };
        header_size + low
    };
    let smaller: usize = (1..mips).map(|m| format.size((w >> m).max(1), (h >> m).max(1)) * frames * faces * depth).sum();
    let data = b.slice(data_start + smaller, format.size(w, h))?;

    let mut rgba = vec![0u8; w * h * 4];
    match format {
        Pixels::Block(f) => f.decompress(data, w, h, &mut rgba),
        Pixels::Raw { bytes, order } => {
            for (px, out) in data.chunks_exact(bytes).zip(rgba.chunks_exact_mut(4)) {
                for (c, &i) in order.iter().enumerate() {
                    out[c] = if i < bytes { px[i] } else { 255 };
                }
            }
        }
    }
    Ok(RgbaImage::from_raw(w as u32, h as u32, rgba).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_keys_in_keyvalues() {
        let vmt = "\"VertexLitGeneric\"\n{\n  // comment \"$basetexture\" \"nope\"\n  \"$BaseTexture\" \"models\\weapons\\c_arms\"\n  $phong 1\n}\n";
        assert_eq!(key_value(vmt, "$basetexture").as_deref(), Some("models\\weapons\\c_arms"));
        assert_eq!(key_value(vmt, "$phong").as_deref(), Some("1"));
        assert_eq!(key_value("patch { include \"materials/a.vmt\" }", "include").as_deref(), Some("materials/a.vmt"));
        assert_eq!(key_value("x { }", "$basetexture"), None);
    }

    #[test]
    fn decodes_bmods_own_vtf() {
        let mut img = image::RgbaImage::new(8, 4);
        for (x, _, p) in img.enumerate_pixels_mut() {
            *p = if x < 4 { image::Rgba([255, 0, 0, 255]) } else { image::Rgba([0, 0, 255, 255]) };
        }
        let vtf = crate::vtf::encode(&image::DynamicImage::ImageRgba8(img), crate::vtf::TextureQuality::Fast);
        let out = decode_vtf(&vtf.bytes).unwrap();
        assert_eq!(out.dimensions(), (8, 4));
        assert_eq!(out.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(out.get_pixel(7, 3).0, [0, 0, 255, 255]);
    }
}
