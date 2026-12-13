//! VPK archives (versions 1 and 2), and a game file system that looks in loose
//! files first and then in a game's VPKs, like the engine does.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::Bytes;

const SIGNATURE: u32 = 0x55AA_1234;
/// Archive index meaning "stored in the _dir file itself, after the tree".
const IN_DIR: u16 = 0x7FFF;

#[derive(Clone, Debug)]
struct Entry {
    preload: Vec<u8>,
    archive: u16,
    offset: u32,
    length: u32,
}

/// The directory of one VPK (`<name>_dir.vpk`), with its files read on demand.
#[derive(Debug)]
pub struct Vpk {
    dir: PathBuf,
    /// Where file data stored in the _dir file starts.
    data_start: u64,
    entries: HashMap<String, Entry>,
}

/// Lower case with forward slashes, as VPKs store paths.
pub fn normalize(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches('/').to_ascii_lowercase()
}

impl Vpk {
    pub fn open(dir: &Path) -> Result<Self> {
        let mut f = File::open(dir).with_context(|| format!("failed to open {}", dir.display()))?;
        let mut head = [0u8; 28];
        f.read_exact(&mut head[..12])?;
        let (signature, version, tree_len) = {
            let h = Bytes(&head);
            (h.u32(0)?, h.u32(4)?, h.u32(8)? as usize)
        };
        if signature != SIGNATURE {
            bail!("{} is not a VPK directory", dir.display());
        }
        let header_len = match version {
            1 => 12,
            2 => {
                f.read_exact(&mut head[12..28])?;
                28
            }
            v => bail!("unsupported VPK version {v}"),
        };
        let mut tree = vec![0u8; tree_len];
        f.read_exact(&mut tree).context("VPK directory is truncated")?;
        Ok(Self { dir: dir.to_path_buf(), data_start: (header_len + tree_len) as u64, entries: parse_tree(&tree)? })
    }

    pub fn contains(&self, path: &str) -> bool {
        self.entries.contains_key(&normalize(path))
    }

    /// Every file path in the archive (normalized).
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    pub fn read(&self, path: &str) -> Result<Option<Vec<u8>>> {
        let Some(e) = self.entries.get(&normalize(path)) else { return Ok(None) };
        let mut out = e.preload.clone();
        if e.length > 0 {
            let (file, offset) = if e.archive == IN_DIR {
                (self.dir.clone(), self.data_start + e.offset as u64)
            } else {
                let name = self.dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                let base = name.strip_suffix("_dir.vpk").context("VPK directory name must end in _dir.vpk")?;
                (self.dir.with_file_name(format!("{base}_{:03}.vpk", e.archive)), e.offset as u64)
            };
            let mut f = File::open(&file).with_context(|| format!("failed to open {}", file.display()))?;
            f.seek(SeekFrom::Start(offset))?;
            let start = out.len();
            out.resize(start + e.length as usize, 0);
            f.read_exact(&mut out[start..]).with_context(|| format!("{} is truncated", file.display()))?;
        }
        Ok(Some(out))
    }
}

/// Reads the extension / directory / file-name tree of a VPK directory.
fn parse_tree(tree: &[u8]) -> Result<HashMap<String, Entry>> {
    let b = Bytes(tree);
    let mut at = 0usize;
    let next_str = |at: &mut usize| -> Result<String> {
        let s = b.cstr(*at)?.to_string();
        *at += s.len() + 1;
        Ok(s)
    };
    let mut entries = HashMap::new();
    loop {
        let ext = next_str(&mut at)?;
        if ext.is_empty() {
            break;
        }
        loop {
            let dir = next_str(&mut at)?;
            if dir.is_empty() {
                break;
            }
            loop {
                let name = next_str(&mut at)?;
                if name.is_empty() {
                    break;
                }
                // crc (4), preload size (2), archive (2), offset (4), length (4), terminator (2)
                let preload_len = b.u16(at + 4)? as usize;
                let archive = b.u16(at + 6)?;
                let offset = b.u32(at + 8)?;
                let length = b.u32(at + 12)?;
                if b.u16(at + 16)? != 0xFFFF {
                    bail!("corrupt VPK directory entry for {dir}/{name}.{ext}");
                }
                at += 18;
                let preload = b.slice(at, preload_len)?.to_vec();
                at += preload_len;
                let mut path = String::new();
                if dir != " " {
                    path.push_str(&dir);
                    path.push('/');
                }
                path.push_str(&name);
                if ext != " " {
                    path.push('.');
                    path.push_str(&ext);
                }
                entries.insert(normalize(&path), Entry { preload, archive, offset, length });
            }
        }
    }
    Ok(entries)
}

/// Garry's Mod's content: loose files in `garrysmod/`, then its VPKs, then the
/// shared Source engine (Half-Life 2) VPKs.
pub struct GameFs {
    loose: Vec<PathBuf>,
    vpks: Vec<Vpk>,
}

impl GameFs {
    /// `root` is the GarrysMod folder (the one holding `garrysmod/` and `bin/`).
    pub fn gmod(root: &Path) -> Result<Self> {
        let game = root.join("garrysmod");
        if !game.join("garrysmod_dir.vpk").is_file() {
            bail!("{} doesn't look like a Garry's Mod install (no garrysmod/garrysmod_dir.vpk)", root.display());
        }
        let mut dirs = vec![game.join("garrysmod_dir.vpk")];
        let mut engine: Vec<PathBuf> = std::fs::read_dir(root.join("sourceengine"))
            .map(|d| d.filter_map(|e| e.ok().map(|e| e.path())).collect())
            .unwrap_or_default();
        engine.retain(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with("_dir.vpk")));
        engine.sort();
        dirs.extend(engine);
        dirs.push(game.join("fallbacks_dir.vpk"));
        let vpks = dirs.iter().filter(|p| p.is_file()).map(|p| Vpk::open(p)).collect::<Result<_>>()?;
        Ok(Self { loose: vec![game], vpks })
    }

    /// Also looks for loose files in `dir` (such as an addon's folder), before anything else.
    pub fn prepend_dir(&mut self, dir: PathBuf) {
        self.loose.insert(0, dir);
    }

    /// Reads a game file such as `models/weapons/c_arms_citizen.mdl`.
    pub fn read(&self, path: &str) -> Result<Option<Vec<u8>>> {
        let rel = normalize(path);
        for dir in &self.loose {
            let p = dir.join(&rel);
            if p.is_file() {
                return Ok(Some(std::fs::read(&p).with_context(|| format!("failed to read {}", p.display()))?));
            }
        }
        for vpk in &self.vpks {
            if let Some(bytes) = vpk.read(&rel)? {
                return Ok(Some(bytes));
            }
        }
        Ok(None)
    }

    pub fn require(&self, path: &str) -> Result<Vec<u8>> {
        self.read(path)?.with_context(|| format!("{path} not found in Garry's Mod's files"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a v1 VPK directory with the given (path, preload, in-dir data) files.
    fn build(files: &[(&str, &[u8], &[u8])]) -> Vec<u8> {
        let mut tree = Vec::new();
        let mut data = Vec::new();
        for (path, preload, body) in files {
            let (dir, file) = path.rsplit_once('/').unwrap_or((" ", path));
            let (name, ext) = file.rsplit_once('.').unwrap_or((file, " "));
            for s in [ext, dir, name] {
                tree.extend_from_slice(s.as_bytes());
                tree.push(0);
            }
            tree.extend_from_slice(&0u32.to_le_bytes());
            tree.extend_from_slice(&(preload.len() as u16).to_le_bytes());
            tree.extend_from_slice(&IN_DIR.to_le_bytes());
            tree.extend_from_slice(&(data.len() as u32).to_le_bytes());
            tree.extend_from_slice(&(body.len() as u32).to_le_bytes());
            tree.extend_from_slice(&0xFFFFu16.to_le_bytes());
            tree.extend_from_slice(preload);
            data.extend_from_slice(body);
            tree.extend_from_slice(&[0, 0]); // end of names, end of dirs
        }
        tree.push(0);
        let mut out = Vec::new();
        out.extend_from_slice(&SIGNATURE.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&(tree.len() as u32).to_le_bytes());
        out.extend(tree);
        out.extend(data);
        out
    }

    #[test]
    fn reads_files_from_directory() {
        let dir = std::env::temp_dir().join(format!("bmod-vpk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test_dir.vpk");
        std::fs::write(&path, build(&[("models/a.mdl", b"pre", b"body"), ("readme", b"", b"hi"), ("x/y/Z.TXT", b"zz", b"")])).unwrap();
        let vpk = Vpk::open(&path).unwrap();
        assert_eq!(vpk.read("models/a.mdl").unwrap().unwrap(), b"prebody");
        assert_eq!(vpk.read("README").unwrap().unwrap(), b"hi");
        assert_eq!(vpk.read("x\\y\\z.txt").unwrap().unwrap(), b"zz");
        assert!(vpk.read("models/b.mdl").unwrap().is_none());
        std::fs::remove_dir_all(dir).ok();
    }
}
