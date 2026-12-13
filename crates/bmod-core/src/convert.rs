//! End-to-end conversion: model + textures -> self-contained GMod addon folder.
//!
//! Output layout (`<output_root>/bmod_<name>_<timestamp>/`, with `<dir>` the
//! model folder, `bmod` by default):
//! ```text
//! models/<dir>/<name>.mdl (+ .vvd, .phy, .dx80.vtx, .dx90.vtx)
//! materials/models/<dir>/<name>/<slot>.vmt   (one per material slot)
//! materials/models/<dir>/<name>/<slot>.vtf   (one per distinct texture file)
//! src/<name>.qc, <name>_phys.smd, <name>_idle.smd (unless `keep_sources` is off)
//! src/<name>_ref.smd                               (or <name>_ref1.smd, … when split into chunks)
//! src/<name>_part_<part>.smd                       (one per part in a bodygroup)
//! ```
//! An animated prop has one `src/<name>_<sequence>.smd` per sequence instead of
//! `_idle.smd`. A weapon has `models/<dir>/c_<name>.mdl` (viewmodel) and
//! `w_<name>.mdl` (world model) with their sources, and `lua/weapons/<dir>_<name>.lua`.
//!
//! The folder can be dropped straight into `garrysmod/addons/`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, bail};

use crate::compiler::{Studiomdl, ToolPaths};
use crate::mesh::{Links, Mesh};
use crate::rig::{self, RIGHT_HAND};
use crate::skeleton::{Animation, Bone, Skeleton};
use crate::vtf::TextureQuality;
use crate::{Logger, collision, import, qc, sanitize_name, smd, swep, texcache, vmt, vtf};

/// Triangle count above which we warn that the prop is heavy for GMod.
const HIGH_POLY_WARNING: usize = 10_000;
/// studiomdl's limit on materials per model.
const MAX_MATERIALS: usize = 32;
/// studiomdl's limit on body parts (MAXSTUDIOBODYPARTS): bodygroups plus base chunks.
const MAX_BODYPARTS: usize = 32;
/// Bodygroups allowed, leaving one body part for the base `$body`.
const MAX_BODYGROUPS: usize = MAX_BODYPARTS - 1;
/// Most chunks the always-visible geometry can be split into.
pub const MAX_CHUNKS: usize = MAX_BODYPARTS;
/// Chunks used when none are chosen.
pub const DEFAULT_CHUNKS: usize = 8;
/// Smallest chunk worth splitting off. studiomdl's cost grows much faster than
/// linearly with a mesh's size, but below this it is negligible, and every
/// chunk costs a draw call in-game.
const MIN_CHUNK_TRIANGLES: usize = 2_000;
/// Textures encoded at once. Each one in flight holds its decoded image and
/// mips (about 90 MB at 4096x4096), and each encode is already multithreaded.
const MAX_PARALLEL_TEXTURES: usize = 4;
/// Name of the always-visible `$body`; bodygroups can't reuse it.
const BASE_BODY: &str = "body";

pub const DEFAULT_SCALE: f32 = 39.37;
/// Folder under `models/` and `materials/models/` used when none is given.
pub const DEFAULT_MODEL_DIR: &str = "bmod";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlphaMode {
    #[default]
    Opaque,
    /// Hard-edged cut-outs (`$alphatest`): foliage, fences, decals.
    Cutout,
    /// Smooth blending (`$translucent`): glass, smoke.
    Translucent,
}

/// How the physics model is built.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CollisionMode {
    /// One convex hull around everything. Cheap, but fills in holes and hollows.
    #[default]
    Convex,
    /// Several convex pieces (V-HACD) that keep openings such as a cup's mouth.
    Concave,
}

/// UV scrolling via the `TextureScroll` material proxy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scroll {
    /// Texture widths per second.
    pub rate: f32,
    /// Direction in degrees.
    pub angle: f32,
}

/// Whether a bodygroup has an empty option, and where.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Blank {
    /// No empty option: one of the parts is always shown.
    None,
    /// Empty option after the parts: shown by default, can be hidden.
    #[default]
    Last,
    /// Empty option before the parts: hidden by default, can be shown.
    First,
}

/// A `$bodygroup`: a set of parts of which exactly one (or none, with a blank
/// option) is shown at a time, switchable in-game. Parts not in any bodygroup
/// are always shown.
#[derive(Clone, Debug)]
pub struct Bodygroup {
    /// Shown in GMod's bodygroup menu; sanitized.
    pub name: String,
    /// Part names as reported by [`inspect_model`], in option order.
    pub parts: Vec<String>,
    pub blank: Blank,
}

/// Settings for one material slot of the model.
#[derive(Clone, Debug)]
pub struct MaterialOptions {
    /// Slot name as reported by [`inspect_model`].
    pub slot: String,
    pub texture: PathBuf,
    pub alpha: AlphaMode,
    pub double_sided: bool,
    pub scroll: Option<Scroll>,
}

#[derive(Clone, Debug)]
pub struct ConvertOptions {
    pub model: PathBuf,
    /// One entry per material slot in the model.
    pub materials: Vec<MaterialOptions>,
    /// Asset name; sanitized. Empty means "derive from the model file name".
    pub name: String,
    /// Multiplier from model units to Source units (Blender metres -> 39.37).
    pub scale: f32,
    pub surfaceprop: String,
    pub collision: CollisionMode,
    /// Toggleable parts. Empty means the whole model is one always-visible body.
    pub bodygroups: Vec<Bodygroup>,
    /// Directory in which the timestamped output folder is created.
    pub output_root: PathBuf,
    /// Folder under `models/` for the prop; sanitized. Empty means [`DEFAULT_MODEL_DIR`].
    pub model_dir: String,
    /// Keep the generated `src/` (QC and SMD files) after a successful compile.
    pub keep_sources: bool,
    pub tools: ToolPaths,
    pub texture_quality: TextureQuality,
    /// Folder for reusing encoded textures across conversions (see [`texcache`]);
    /// `None` encodes every texture afresh.
    pub texture_cache: Option<PathBuf>,
    /// Skip the DirectX 8 mesh, which Garry's Mod doesn't use (studiomdl's `-fastbuild`).
    pub fast_compile: bool,
    /// Split the always-visible geometry into up to this many body parts
    /// (1 to [`MAX_CHUNKS`]). studiomdl's slowest steps grow much faster than
    /// linearly with mesh size, so several small meshes compile far quicker
    /// than one big one. Small models and bodygroups reduce the actual count.
    pub chunks: usize,
    /// What to build: a prop, or a weapon (viewmodel, world model and Lua).
    pub kind: ModelKind,
    /// Settings for the model's animations. Animations not listed get
    /// defaults guessed from their names (see [`default_animation`]).
    pub animations: Vec<AnimationOptions>,
    /// Frames per second animations are sampled and played at.
    pub fps: f32,
}

/// What [`convert`] builds.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ModelKind {
    /// A prop: static, or animated if the file has an armature or animations.
    #[default]
    Prop,
    /// A melee weapon held in the right hand: a `c_` viewmodel animated with the
    /// player's own hands, a `w_` world model, and a SWEP script that uses them.
    Weapon(WeaponOptions),
}

#[derive(Clone, Debug, PartialEq)]
pub struct WeaponOptions {
    /// Name in the spawn menu; empty means the asset name.
    pub print_name: String,
    /// Spawn menu category.
    pub category: String,
    /// The player's third-person animation set (see [`swep::HOLD_TYPES`]).
    pub hold_type: String,
    pub damage: f32,
    /// Reach in Source units.
    pub range: f32,
    /// Seconds from the start of a swing to the hit; `None` is 40% of the swing.
    pub hit_delay: Option<f32>,
    /// `SWEP.ViewModelFOV`: match the camera FOV you animated with.
    pub view_fov: f32,
    /// Arms whose rest pose the viewmodel's bones are matched to (`models/weapons/<arms>.mdl`).
    pub arms: String,
}

impl Default for WeaponOptions {
    fn default() -> Self {
        Self {
            print_name: String::new(),
            category: "BMod".into(),
            hold_type: "melee2".into(),
            damage: 25.0,
            range: 75.0,
            hit_delay: None,
            view_fov: rig::DEFAULT_VIEWMODEL_FOV,
            arms: rig::DEFAULT_ARMS.into(),
        }
    }
}

/// Settings for one animation of the model file.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationOptions {
    /// Animation name as reported by [`inspect_model`].
    pub source: String,
    /// Sequence name in the model; empty means the animation's name.
    pub sequence: String,
    /// Activity, such as `ACT_VM_IDLE`, that weapon code plays it for.
    pub activity: Option<String>,
    pub looping: bool,
    /// Leave the animation out.
    pub skip: bool,
}

/// Settings guessed from an animation's name. A prop's animations loop (fans,
/// idles). A weapon's "idle" loops, and "draw", "swing"/"attack", "hit" and
/// "holster" get the matching viewmodel activity.
pub fn default_animation(name: &str, weapon: bool) -> AnimationOptions {
    let n = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    let idle = has(&["idle"]);
    let activity = if !weapon {
        None
    } else if idle {
        Some("ACT_VM_IDLE")
    } else if has(&["draw", "deploy", "equip"]) {
        Some("ACT_VM_DRAW")
    } else if has(&["holster"]) {
        Some("ACT_VM_HOLSTER")
    } else if has(&["hit"]) && !has(&["miss"]) {
        Some("ACT_VM_HITCENTER")
    } else if has(&["swing", "attack", "miss", "primary", "fire", "shoot", "slash", "smash", "strike"]) {
        Some("ACT_VM_MISSCENTER")
    } else {
        None
    };
    AnimationOptions {
        source: name.to_string(),
        sequence: String::new(),
        activity: activity.map(String::from),
        looping: idle || !weapon,
        skip: false,
    }
}

#[derive(Clone, Debug)]
pub struct ConvertOutput {
    pub dir: PathBuf,
    /// The prop, or for a weapon its viewmodel.
    pub mdl: PathBuf,
    pub model_path: String,
    /// A weapon's world model (`models/...`).
    pub world_model: Option<String>,
    /// A weapon's class, for `give` and the spawn menu.
    pub weapon_class: Option<String>,
}

#[derive(Clone, Debug)]
pub struct MaterialSlot {
    pub name: String,
    pub triangles: usize,
}

/// An object from the model file, which can be put in a bodygroup.
#[derive(Clone, Debug)]
pub struct ModelPart {
    pub name: String,
    pub triangles: usize,
}

/// An animation in the model file.
#[derive(Clone, Debug)]
pub struct AnimationInfo {
    pub name: String,
    pub frames: usize,
    pub seconds: f32,
}

#[derive(Clone, Debug)]
pub struct ModelInfo {
    pub materials: Vec<MaterialSlot>,
    pub parts: Vec<ModelPart>,
    pub triangles: usize,
    /// Bone names; empty for a static model.
    pub bones: Vec<String>,
    pub animations: Vec<AnimationInfo>,
    /// Whether the model has the right-hand bone a weapon is held by.
    pub has_right_hand: bool,
}

/// Loads a model just to report its material slots, parts, bones and
/// animations, for building the UI.
pub fn inspect_model(path: &Path, log: Logger) -> Result<ModelInfo> {
    let import::Scene { mesh, skeleton, animations } = import::load_scene(path, import::DEFAULT_FPS, log)?;
    let counts = mesh.material_triangle_counts();
    let part_counts = mesh.part_triangle_counts();
    let bones: Vec<String> = skeleton.map(|s| s.bones.into_iter().map(|b| b.name).collect()).unwrap_or_default();
    Ok(ModelInfo {
        has_right_hand: bones.iter().any(|b| b == RIGHT_HAND),
        bones,
        animations: animations
            .iter()
            .map(|a| AnimationInfo { name: a.name.clone(), frames: a.frames.len(), seconds: a.duration() })
            .collect(),
        triangles: mesh.triangles.len(),
        materials: mesh
            .materials
            .into_iter()
            .zip(counts)
            .map(|(name, triangles)| MaterialSlot { name, triangles })
            .collect(),
        parts: mesh
            .parts
            .into_iter()
            .zip(part_counts)
            .map(|(name, triangles)| ModelPart { name, triangles })
            .collect(),
    })
}

/// Which parts go where, as indices into [`Mesh::parts`].
#[derive(Debug, PartialEq)]
struct BodyLayout {
    /// Always-visible parts.
    base: Vec<u32>,
    /// Bodygroup name and its options; `None` is the blank option.
    groups: Vec<(String, Vec<Option<u32>>)>,
}

impl BodyLayout {
    /// Parts visible when the prop spawns: the base plus option 0 of each group.
    fn default_visible(&self) -> Vec<u32> {
        let first = self.groups.iter().filter_map(|(_, options)| options[0]);
        self.base.iter().copied().chain(first).collect()
    }
}

/// Checks the requested bodygroups against the model's parts.
fn plan_bodies(parts: &[String], requested: &[Bodygroup], log: Logger) -> Result<BodyLayout> {
    let mut owner: Vec<Option<usize>> = vec![None; parts.len()];
    let mut groups: Vec<(String, Vec<Option<u32>>)> = Vec::new();
    for group in requested {
        let name = sanitize_name(&group.name);
        if name.is_empty() {
            bail!("bodygroup name '{}' needs letters or numbers", group.name);
        }
        if name == BASE_BODY {
            bail!("'{BASE_BODY}' is reserved for the always-visible parts; rename that bodygroup");
        }
        if groups.iter().any(|(n, _)| *n == name) {
            bail!("there are two bodygroups named '{name}'");
        }
        let mut options = Vec::new();
        for raw in &group.parts {
            let part = sanitize_name(raw);
            let Some(i) = parts.iter().position(|p| *p == part) else {
                log(&format!("warning: [{name}] ignoring unknown part '{raw}'"));
                continue;
            };
            match owner[i] {
                Some(g) if g == groups.len() => continue, // listed twice in this group
                Some(g) => bail!("part '{part}' is in two bodygroups: '{}' and '{name}'", groups[g].0),
                None => owner[i] = Some(groups.len()),
            }
            options.push(Some(i as u32));
        }
        if options.is_empty() {
            log(&format!("warning: skipping bodygroup '{name}', which has no parts"));
            continue;
        }
        match group.blank {
            Blank::None => {}
            Blank::Last => options.push(None),
            Blank::First => options.insert(0, None),
        }
        groups.push((name, options));
    }
    if groups.len() > MAX_BODYGROUPS {
        bail!("{} bodygroups is too many; Source allows at most {MAX_BODYGROUPS}", groups.len());
    }
    let base = (0..parts.len() as u32).filter(|&i| owner[i as usize].is_none()).collect();
    Ok(BodyLayout { base, groups })
}

pub fn convert(opts: &ConvertOptions, log: Logger) -> Result<ConvertOutput> {
    let name = match sanitize_name(&opts.name) {
        n if !n.is_empty() => n,
        _ => sanitize_name(&opts.model.file_stem().unwrap_or_default().to_string_lossy()),
    };
    if name.is_empty() {
        bail!("please give the model a name using letters or numbers");
    }
    if !(opts.scale.is_finite() && opts.scale > 0.0) {
        bail!("scale must be a positive number");
    }
    if !(1..=MAX_CHUNKS).contains(&opts.chunks) {
        bail!("chunks must be between 1 and {MAX_CHUNKS}");
    }
    if !(opts.fps.is_finite() && opts.fps > 0.0 && opts.fps <= MAX_FPS) {
        bail!("frame rate must be between 0 and {MAX_FPS}");
    }
    let model_dir = match sanitize_name(&opts.model_dir) {
        d if d.is_empty() => DEFAULT_MODEL_DIR.to_string(),
        d => d,
    };
    let surfaceprop = match sanitize_name(&opts.surfaceprop) {
        s if s.is_empty() => "default".to_string(),
        s => s,
    };
    for m in &opts.materials {
        if let Some(s) = m.scroll
            && !(s.rate.is_finite() && s.angle.is_finite())
        {
            bail!("scroll speed and angle for '{}' must be numbers", m.slot);
        }
    }
    let weapon = match &opts.kind {
        ModelKind::Prop => None,
        ModelKind::Weapon(w) => Some(check_weapon(w)?),
    };

    // Fail fast on a missing toolchain before doing any work.
    let studiomdl = Studiomdl::locate_with(&opts.tools)?;
    log(&format!(
        "using studiomdl ({}): {}",
        if studiomdl.is_64bit() { "64-bit" } else { "32-bit" },
        studiomdl.exe.display()
    ));

    // --- Model ---
    log(&format!("loading model {}", opts.model.display()));
    let import::Scene { mut mesh, mut skeleton, mut animations } = import::load_scene(&opts.model, opts.fps, log)?;
    mesh.scale(opts.scale);
    if let Some(skel) = &mut skeleton {
        skel.scale(opts.scale);
    }
    for anim in &mut animations {
        anim.scale(opts.scale);
    }
    let (min, max) = mesh.bounds();
    log(&format!(
        "{} triangles, {} material(s), size {:.1} x {:.1} x {:.1} units",
        mesh.triangles.len(),
        mesh.materials.len(),
        max[0] - min[0],
        max[1] - min[1],
        max[2] - min[2]
    ));
    if let Some(skel) = &skeleton {
        log(&format!("{} bone(s), {} animation(s)", skel.bones.len(), animations.len()));
    }
    if mesh.triangles.len() > HIGH_POLY_WARNING {
        log(&format!(
            "warning: {} triangles is a lot for a GMod prop; consider decimating below {HIGH_POLY_WARNING}",
            mesh.triangles.len()
        ));
    }
    if mesh.materials.len() > MAX_MATERIALS {
        bail!(
            "the model has {} materials; Source allows at most {MAX_MATERIALS}",
            mesh.materials.len()
        );
    }

    // Match every slot in the model to the caller's settings.
    let slot_opts: Vec<&MaterialOptions> = mesh
        .materials
        .iter()
        .map(|slot| opts.materials.iter().find(|m| m.slot == *slot))
        .collect::<Option<_>>()
        .with_context(|| {
            let missing: Vec<&str> = mesh
                .materials
                .iter()
                .filter(|s| !opts.materials.iter().any(|m| m.slot == **s))
                .map(String::as_str)
                .collect();
            format!("no texture chosen for material(s): {}", missing.join(", "))
        })?;
    for m in &opts.materials {
        if !mesh.materials.contains(&m.slot) {
            log(&format!("warning: ignoring settings for unknown material '{}'", m.slot));
        }
    }
    if weapon.is_some() && !opts.bodygroups.is_empty() {
        log("note: bodygroups are ignored for weapons");
    }
    let bodies = plan_bodies(&mesh.parts, if weapon.is_some() { &[] } else { &opts.bodygroups }, log)?;
    let sequences = match &skeleton {
        Some(_) => plan_sequences(&animations, &opts.animations, weapon.is_some(), log)?,
        None => {
            if !opts.animations.is_empty() {
                log("warning: ignoring animation settings: the model has no animations");
            }
            Vec::new()
        }
    };
    let held = match weapon {
        Some(w) => {
            let skel = skeleton.as_mut().context(
                "a weapon needs an armature with the viewmodel arms' bones: start from BMod's rig (Export rig) \
                 and parent the weapon to ValveBiped.Bip01_R_Hand",
            )?;
            Some(prepare_weapon(w, &mesh, skel, &mut animations, &opts.tools, log)?)
        }
        None => None,
    };

    // --- Output folder ---
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let dir = unique_dir(&opts.output_root.join(format!("bmod_{name}_{stamp}")));
    let src_dir = dir.join("src");
    let mat_rel = format!("models/{model_dir}/{name}");
    let mat_dir = dir.join("materials").join(&mat_rel);
    fs::create_dir_all(&src_dir).with_context(|| format!("failed to create {}", src_dir.display()))?;
    fs::create_dir_all(&mat_dir)?;
    log(&format!("writing to {}", dir.display()));

    let texture_settings = TextureSettings { quality: opts.texture_quality, cache: opts.texture_cache.as_deref() };
    if opts.texture_quality == TextureQuality::Fast {
        log("using fast texture compression");
    }

    if let (Some(w), Some(held), Some(skel)) = (weapon, &held, &skeleton) {
        let out = WeaponBuild {
            name: &name,
            model_dir: &model_dir,
            mat_rel: &mat_rel,
            mat_dir: &mat_dir,
            src_dir: &src_dir,
            surfaceprop: &surfaceprop,
            mesh: &mesh,
            skel,
            animations: &animations,
            sequences: &sequences,
            slot_opts: &slot_opts,
            textures: &texture_settings,
        }
        .write(w, held, opts, log)?;
        let models = [(out.view_qc.as_path(), out.view_model.as_str()), (out.world_qc.as_path(), out.world_model.as_str())];
        compile_all(&studiomdl, &dir, &models, opts.fast_compile, log)?;
        finish_sources(opts, &src_dir)?;
        log(&format!("done: models/{} and models/{}, weapon {}", out.view_model, out.world_model, out.class));
        return Ok(ConvertOutput {
            mdl: dir.join("models").join(&out.view_model),
            model_path: format!("models/{}", out.view_model),
            world_model: Some(format!("models/{}", out.world_model)),
            weapon_class: Some(out.class),
            dir,
        });
    }

    // --- Materials, geometry and collision ---
    // These don't depend on each other (only studiomdl needs them all), so the
    // textures and the collision model are built while the SMDs are written.
    let reference = |m: &Mesh| match &skeleton {
        Some(skel) => smd::skinned_reference(m, skel),
        None => smd::reference(m),
    };
    let phys_smd = format!("{name}_phys.smd");
    let idle_smd = format!("{name}_idle.smd");
    let part_smd = |p: u32| format!("{name}_part_{}.smd", mesh.parts[p as usize]);
    let (reference_smds, concave_pieces) = std::thread::scope(|s| -> Result<_> {
        let materials = s.spawn(|| write_materials(&mesh.materials, &slot_opts, &mat_dir, &mat_rel, &texture_settings, log));
        let collision = s.spawn(|| {
            write_collision(&mesh, &bodies, opts.collision, skeleton.as_ref(), &src_dir.join(&phys_smd), log)
        });

        match &skeleton {
            None => fs::write(src_dir.join(&idle_smd), smd::idle())?,
            Some(skel) => write_sequences(&src_dir, &name, skel, &animations, &sequences, log)?,
        }
        let subset;
        let base = if bodies.groups.is_empty() {
            Some(&mesh)
        } else if !bodies.base.is_empty() {
            subset = mesh.subset(&bodies.base);
            Some(&subset)
        } else {
            None
        };
        let mut reference_smds = Vec::new();
        if let Some(base) = base {
            let chunks = chunk_count(base.triangles.len(), opts.chunks, bodies.groups.len());
            if chunks > 1 {
                log(&format!(
                    "compiling in {chunks} chunks of about {} triangles",
                    base.triangles.len().div_ceil(chunks)
                ));
            }
            for (i, chunk) in base.split(chunks).iter().enumerate() {
                let file = if chunks == 1 { format!("{name}_ref.smd") } else { format!("{name}_ref{}.smd", i + 1) };
                fs::write(src_dir.join(&file), reference(chunk))?;
                reference_smds.push(file);
            }
        }
        for (group, options) in &bodies.groups {
            let labels: Vec<&str> = options
                .iter()
                .map(|o| o.map_or("(empty)", |p| mesh.parts[p as usize].as_str()))
                .collect();
            log(&format!("bodygroup {group}: {}", labels.join(", ")));
            for &p in options.iter().flatten() {
                fs::write(src_dir.join(part_smd(p)), reference(&mesh.subset(&[p])))?;
            }
        }

        join(materials)?;
        Ok((reference_smds, join(collision)?))
    })?;
    let reference_smds: Vec<&str> = reference_smds.iter().map(String::as_str).collect();
    let part_smds: Vec<Vec<Option<String>>> =
        bodies.groups.iter().map(|(_, options)| options.iter().map(|o| o.map(part_smd)).collect()).collect();
    let qc_bodygroups: Vec<qc::QcBodygroup> = bodies
        .groups
        .iter()
        .zip(&part_smds)
        .map(|((group, _), smds)| qc::QcBodygroup { name: group, options: smds.iter().map(Option::as_deref).collect() })
        .collect();
    let sequence_smds: Vec<String> = sequences.iter().map(|q| sequence_smd(&name, q)).collect();
    let qc_sequences: Vec<qc::QcSequence> = match &skeleton {
        None => vec![qc::QcSequence { name: "idle", smd: &idle_smd, fps: None, looping: false, activity: None }],
        Some(_) => sequences.iter().zip(&sequence_smds).map(|(q, smd)| q.qc(smd, opts.fps)).collect(),
    };

    let model_path = format!("{model_dir}/{name}.mdl");
    let qc_path = src_dir.join(format!("{name}.qc"));
    fs::write(
        &qc_path,
        qc::generate(&qc::QcParams {
            model_path: &model_path,
            cdmaterials: &format!("{mat_rel}/"),
            reference_smds: &reference_smds,
            bodygroups: &qc_bodygroups,
            physics_smd: Some(&phys_smd),
            sequences: &qc_sequences,
            surfaceprop: &surfaceprop,
            concave_pieces,
            static_prop: skeleton.is_none(),
            bonemerge: &[],
            viewmodel: false,
        }),
    )?;

    // --- Compile ---
    compile_all(&studiomdl, &dir, &[(qc_path.as_path(), model_path.as_str())], opts.fast_compile, log)?;
    finish_sources(opts, &src_dir)?;
    log(&format!("done: models/{model_path}"));
    let mdl = dir.join("models").join(&model_path);
    Ok(ConvertOutput { dir, mdl, model_path: format!("models/{model_path}"), world_model: None, weapon_class: None })
}

/// Highest frame rate accepted for sampling animations.
const MAX_FPS: f32 = 120.0;

/// Runs studiomdl on each QC and checks that its model (relative to `models/`) appeared.
fn compile_all(studiomdl: &Studiomdl, dir: &Path, models: &[(&Path, &str)], fast_compile: bool, log: Logger) -> Result<()> {
    // A stub gameinfo.txt makes the output folder itself the "game" directory,
    // so studiomdl writes models/ here instead of into the GMod install.
    let gameinfo = dir.join("gameinfo.txt");
    fs::write(&gameinfo, GAMEINFO)?;
    if fast_compile {
        log("fast compile: skipping the DirectX 8 mesh");
    }
    let result = models.iter().try_for_each(|(qc, _)| studiomdl.compile(dir, qc, fast_compile, log));
    let _ = fs::remove_file(&gameinfo);
    result?;
    for (_, model_path) in models {
        let mdl = dir.join("models").join(model_path);
        if !mdl.is_file() {
            bail!("studiomdl finished but {} was not created; see the log above", mdl.display());
        }
    }
    Ok(())
}

fn finish_sources(opts: &ConvertOptions, src_dir: &Path) -> Result<()> {
    if !opts.keep_sources {
        fs::remove_dir_all(src_dir).with_context(|| format!("failed to remove {}", src_dir.display()))?;
    }
    Ok(())
}

/// One `$sequence` to write: which animation (or the bind pose), and how it plays.
#[derive(Clone, Debug, PartialEq)]
struct PlannedSequence {
    name: String,
    /// Index into the scene's animations; `None` holds the bind pose.
    animation: Option<usize>,
    activity: Option<String>,
    looping: bool,
    /// Length in seconds.
    seconds: f32,
}

impl PlannedSequence {
    fn qc<'a>(&'a self, smd: &'a str, fps: f32) -> qc::QcSequence<'a> {
        qc::QcSequence { name: &self.name, smd, fps: Some(fps), looping: self.looping, activity: self.activity.as_deref() }
    }
}

fn sequence_smd(prefix: &str, seq: &PlannedSequence) -> String {
    format!("{prefix}_{}.smd", seq.name)
}

/// Writes one SMD per planned sequence, named by [`sequence_smd`].
fn write_sequences(
    src_dir: &Path,
    prefix: &str,
    skel: &Skeleton,
    animations: &[Animation],
    sequences: &[PlannedSequence],
    log: Logger,
) -> Result<()> {
    for seq in sequences {
        let text = match seq.animation {
            Some(a) => smd::animation(skel, &animations[a]),
            None => smd::bind_pose(skel),
        };
        let what = seq.activity.as_deref().map(|a| format!(" as {a}")).unwrap_or_default();
        log(&format!(
            "sequence {}{what}: {:.2} s{}",
            seq.name,
            seq.seconds,
            if seq.looping { ", looping" } else { "" }
        ));
        fs::write(src_dir.join(sequence_smd(prefix, seq)), text)?;
    }
    Ok(())
}

/// Turns the file's animations and the caller's settings into sequences. An
/// idle comes first, since a model starts on its first sequence.
fn plan_sequences(
    animations: &[Animation],
    requested: &[AnimationOptions],
    weapon: bool,
    log: Logger,
) -> Result<Vec<PlannedSequence>> {
    for r in requested {
        if !animations.iter().any(|a| a.name == sanitize_name(&r.source)) {
            log(&format!("warning: ignoring settings for unknown animation '{}'", r.source));
        }
    }
    let mut out: Vec<PlannedSequence> = Vec::new();
    for (i, anim) in animations.iter().enumerate() {
        let opt = requested
            .iter()
            .find(|r| sanitize_name(&r.source) == anim.name)
            .cloned()
            .unwrap_or_else(|| default_animation(&anim.name, weapon));
        if opt.skip {
            continue;
        }
        let name = match sanitize_name(&opt.sequence) {
            n if n.is_empty() => anim.name.clone(),
            n => n,
        };
        if out.iter().any(|q| q.name == name) {
            bail!("there are two sequences named '{name}'");
        }
        let activity = match opt.activity.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
            None => None,
            Some(a) => {
                let a = a.to_ascii_uppercase();
                if !(a.starts_with("ACT_") && a.len() > 4 && a.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
                    bail!("'{a}' is not an activity name (they look like ACT_VM_IDLE)");
                }
                Some(a)
            }
        };
        out.push(PlannedSequence { name, animation: Some(i), activity, looping: opt.looping, seconds: anim.duration() });
    }
    let is_idle = |q: &PlannedSequence| {
        q.activity.as_deref().is_some_and(|a| a == "ACT_VM_IDLE" || a == "ACT_IDLE") || q.name.contains("idle")
    };
    if let Some(i) = out.iter().position(is_idle) {
        let idle = out.remove(i);
        out.insert(0, idle);
    }
    if out.is_empty() {
        out.push(PlannedSequence {
            name: "idle".into(),
            animation: None,
            activity: weapon.then(|| "ACT_VM_IDLE".to_string()),
            looping: false,
            seconds: 0.0,
        });
    }
    Ok(out)
}

fn check_weapon(w: &WeaponOptions) -> Result<&WeaponOptions> {
    if !swep::HOLD_TYPES.contains(&w.hold_type.as_str()) {
        bail!("unknown hold type '{}' (choose one of: {})", w.hold_type, swep::HOLD_TYPES.join(", "));
    }
    if !(w.damage.is_finite() && w.damage >= 0.0) {
        bail!("damage must be zero or more");
    }
    if !(w.range.is_finite() && w.range > 0.0) {
        bail!("range must be a positive number");
    }
    if !(w.view_fov > 1.0 && w.view_fov < 179.0) {
        bail!("viewmodel field of view must be between 1 and 179 degrees");
    }
    if w.hit_delay.is_some_and(|d| !(d.is_finite() && d >= 0.0)) {
        bail!("hit delay must be zero or more seconds");
    }
    Ok(w)
}

/// What a weapon's models are built from, once its skeleton matches GMod's arms.
struct HeldWeapon {
    /// Bones the player's hands merge onto.
    bonemerge: Vec<String>,
    /// The parts held by the right hand, all on the hand bone.
    world_mesh: Mesh,
    world_skel: Skeleton,
}

/// Puts the skeleton on Valve's rest pose and builds the world model's mesh.
fn prepare_weapon(
    w: &WeaponOptions,
    mesh: &Mesh,
    skel: &mut Skeleton,
    animations: &mut [Animation],
    tools: &ToolPaths,
    log: Logger,
) -> Result<HeldWeapon> {
    let hand = skel.find(RIGHT_HAND).with_context(|| {
        format!("a weapon is held by the bone {RIGHT_HAND}, which the model doesn't have; start from BMod's rig (Export rig)")
    })?;
    let bonemerge = match rig::arms_rest(tools, &w.arms) {
        Ok(rest) => {
            let fit = skel.retarget_rest(animations, &rest);
            log(&format!("matched {} bone(s) to the rest pose of Garry's Mod's {}", fit.matched.len(), w.arms));
            // Source units by now; a hand's width is about 3.
            if fit.misfit > 1.0 {
                log(&format!(
                    "warning: the armature's rest pose is not {}'s (a bone is {:.1} units off); \
                     keep the rig's bones as exported, or the hands may come out bent",
                    w.arms, fit.misfit
                ));
            }
            fit.matched
        }
        Err(e) => {
            log(&format!(
                "warning: could not read Garry's Mod's {} ({e:#}); using the bones as exported, so the hands may look twisted",
                w.arms
            ));
            skel.bones.iter().map(|b| b.name.clone()).filter(|n| n.starts_with("ValveBiped.")).collect()
        }
    };

    // World model: everything that moves with the right hand, held rigidly by it.
    let mut world_mesh = Mesh { materials: mesh.materials.clone(), parts: mesh.parts.clone(), ..Default::default() };
    let mut left_out = std::collections::BTreeSet::new();
    for ((tri, &m), &p) in mesh.triangles.iter().zip(&mesh.tri_material).zip(&mesh.tri_part) {
        let held = tri.iter().all(|v| v.links.iter().all(|(b, _)| skel.is_under(b as usize, hand)));
        if held {
            world_mesh.push(tri.map(|v| crate::mesh::Vertex { links: Links::single(0), ..v }), m, p);
        } else {
            left_out.insert(mesh.parts[p as usize].as_str());
        }
    }
    if world_mesh.triangles.is_empty() {
        bail!("nothing in the model is attached to {RIGHT_HAND}; parent the weapon to that bone (or weight it to it)");
    }
    if !left_out.is_empty() {
        log(&format!(
            "note: the world model leaves out what isn't held by the right hand: {}",
            left_out.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    let world_skel = Skeleton { bones: vec![Bone { name: RIGHT_HAND.into(), parent: None, bind: skel.bones[hand].bind }] };
    Ok(HeldWeapon { bonemerge, world_mesh, world_skel })
}

/// Everything shared by a weapon's two models.
struct WeaponBuild<'a> {
    name: &'a str,
    model_dir: &'a str,
    mat_rel: &'a str,
    mat_dir: &'a Path,
    src_dir: &'a Path,
    surfaceprop: &'a str,
    mesh: &'a Mesh,
    skel: &'a Skeleton,
    animations: &'a [Animation],
    sequences: &'a [PlannedSequence],
    slot_opts: &'a [&'a MaterialOptions],
    textures: &'a TextureSettings<'a>,
}

struct WeaponFiles {
    view_qc: PathBuf,
    world_qc: PathBuf,
    /// Relative to `models/`.
    view_model: String,
    world_model: String,
    class: String,
}

impl WeaponBuild<'_> {
    /// Writes materials, SMDs, QCs and the SWEP script.
    fn write(&self, w: &WeaponOptions, held: &HeldWeapon, opts: &ConvertOptions, log: Logger) -> Result<WeaponFiles> {
        let (name, src) = (self.name, self.src_dir);
        let view = format!("c_{name}");
        let world = format!("w_{name}");
        let world_phys = format!("{world}_phys.smd");
        let no_groups = BodyLayout { base: (0..self.mesh.parts.len() as u32).collect(), groups: Vec::new() };

        let concave_pieces = std::thread::scope(|s| -> Result<_> {
            let materials = s.spawn(|| write_materials(&self.mesh.materials, self.slot_opts, self.mat_dir, self.mat_rel, self.textures, log));
            let collision = s.spawn(|| {
                write_collision(&held.world_mesh, &no_groups, opts.collision, Some(&held.world_skel), &src.join(&world_phys), log)
            });
            fs::write(src.join(format!("{view}_ref.smd")), smd::skinned_reference(self.mesh, self.skel))?;
            write_sequences(src, &view, self.skel, self.animations, self.sequences, log)?;
            fs::write(src.join(format!("{world}_ref.smd")), smd::skinned_reference(&held.world_mesh, &held.world_skel))?;
            fs::write(src.join(format!("{world}_idle.smd")), smd::bind_pose(&held.world_skel))?;
            join(materials)?;
            join(collision)
        })?;

        let cdmaterials = format!("{}/", self.mat_rel);
        let view_model = format!("{}/{view}.mdl", self.model_dir);
        let world_model = format!("{}/{world}.mdl", self.model_dir);
        let smds: Vec<String> = self.sequences.iter().map(|q| sequence_smd(&view, q)).collect();
        let qc_sequences: Vec<qc::QcSequence> = self.sequences.iter().zip(&smds).map(|(q, smd)| q.qc(smd, opts.fps)).collect();
        let bonemerge: Vec<&str> = held.bonemerge.iter().map(String::as_str).collect();
        let view_qc = src.join(format!("{view}.qc"));
        fs::write(
            &view_qc,
            qc::generate(&qc::QcParams {
                model_path: &view_model,
                cdmaterials: &cdmaterials,
                reference_smds: &[&format!("{view}_ref.smd")],
                bodygroups: &[],
                physics_smd: None,
                sequences: &qc_sequences,
                surfaceprop: self.surfaceprop,
                concave_pieces: None,
                static_prop: false,
                bonemerge: &bonemerge,
                viewmodel: true,
            }),
        )?;
        let world_idle = format!("{world}_idle.smd");
        let world_qc = src.join(format!("{world}.qc"));
        fs::write(
            &world_qc,
            qc::generate(&qc::QcParams {
                model_path: &world_model,
                cdmaterials: &cdmaterials,
                reference_smds: &[&format!("{world}_ref.smd")],
                bodygroups: &[],
                physics_smd: Some(&world_phys),
                sequences: &[qc::QcSequence { name: "idle", smd: &world_idle, fps: None, looping: false, activity: None }],
                surfaceprop: self.surfaceprop,
                concave_pieces,
                static_prop: false,
                bonemerge: &[],
                viewmodel: false,
            }),
        )?;

        // --- SWEP ---
        let act = |a: &str| self.sequences.iter().find(|q| q.activity.as_deref() == Some(a));
        let swing = act("ACT_VM_MISSCENTER");
        if swing.is_none() {
            log("warning: no swing animation (name one \"swing\" or \"attack\", or give one the activity ACT_VM_MISSCENTER)");
        }
        let swing_delay = swing.map_or(DEFAULT_SWING_SECONDS, |q| q.seconds.max(MIN_SWING_SECONDS));
        let hit_delay = w.hit_delay.unwrap_or(swing_delay * 0.4).min(swing_delay);
        let class = format!("{}_{name}", self.model_dir);
        let print_name = match w.print_name.trim() {
            "" => title_case(name),
            n => n.to_string(),
        };
        let lua_dir = src.parent().unwrap().join("lua/weapons");
        fs::create_dir_all(&lua_dir)?;
        fs::write(
            lua_dir.join(format!("{class}.lua")),
            swep::generate(&swep::SwepParams {
                class: &class,
                print_name: &print_name,
                category: &w.category,
                view_model: &format!("models/{view_model}"),
                world_model: &format!("models/{world_model}"),
                hold_type: &w.hold_type,
                view_fov: w.view_fov,
                damage: w.damage,
                range: w.range,
                swing_delay,
                hit_delay,
                has_draw: act("ACT_VM_DRAW").is_some(),
                has_idle: act("ACT_VM_IDLE").is_some(),
                has_hit: act("ACT_VM_HITCENTER").is_some(),
            }),
        )?;
        log(&format!(
            "weapon {class} (\"{print_name}\"): hold type {}, swing every {swing_delay:.2} s, hit after {hit_delay:.2} s",
            w.hold_type
        ));
        Ok(WeaponFiles { view_qc, world_qc, view_model, world_model, class })
    }
}

/// Swing length used when the weapon has no swing animation.
const DEFAULT_SWING_SECONDS: f32 = 0.8;
/// Shortest time between swings, whatever the animation's length.
const MIN_SWING_SECONDS: f32 = 0.1;

/// `sledge_hammer` -> `Sledge Hammer`, for the spawn menu.
fn title_case(name: &str) -> String {
    name.split('_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_ascii_uppercase().to_string() + c.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// How many chunks to split `triangles` of always-visible geometry into: at most
/// `requested`, at most what the body-part limit leaves after `bodygroups`, and
/// no chunk smaller than [`MIN_CHUNK_TRIANGLES`].
fn chunk_count(triangles: usize, requested: usize, bodygroups: usize) -> usize {
    requested
        .min(MAX_BODYPARTS.saturating_sub(bodygroups))
        .min(triangles / MIN_CHUNK_TRIANGLES)
        .max(1)
}

/// Waits for a scoped thread, re-raising its panic if it had one.
fn join<T>(handle: std::thread::ScopedJoinHandle<'_, T>) -> T {
    handle.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
}

/// Writes a VMT per material slot and a VTF per distinct texture file.
/// Slots sharing a texture file share one VTF, named after the first slot using it.
fn write_materials(
    slots: &[String],
    slot_opts: &[&MaterialOptions],
    mat_dir: &Path,
    mat_rel: &str,
    textures: &TextureSettings,
    log: Logger,
) -> Result<()> {
    let mut vtf_for_texture: HashMap<PathBuf, &str> = HashMap::new();
    let mut vtf_names: Vec<&str> = Vec::with_capacity(slots.len());
    let mut to_encode: Vec<usize> = Vec::new();
    for (i, (slot, m)) in slots.iter().zip(slot_opts).enumerate() {
        let key = fs::canonicalize(&m.texture).unwrap_or_else(|_| m.texture.clone());
        match vtf_for_texture.get(&key) {
            Some(&existing) => {
                log(&format!("[{slot}] reusing texture {existing}.vtf"));
                vtf_names.push(existing);
            }
            None => {
                vtf_for_texture.insert(key, slot);
                vtf_names.push(slot);
                to_encode.push(i);
            }
        }
    }

    // Encode several textures at once; each encode is itself multithreaded, but
    // decoding and building mips are not.
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(to_encode.len()));
    std::thread::scope(|s| {
        for _ in 0..to_encode.len().min(MAX_PARALLEL_TEXTURES) {
            s.spawn(|| {
                while let Some(&i) = to_encode.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let slot = &slots[i];
                    let r = write_vtf(&slot_opts[i].texture, &mat_dir.join(format!("{slot}.vtf")), slot, textures, log);
                    results.lock().unwrap().push((i, r));
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by_key(|&(i, _)| i);
    for (i, has_alpha) in results {
        if has_alpha? && slot_opts[i].alpha == AlphaMode::Opaque {
            log(&format!(
                "note: [{}] the texture has transparency; pick Cutout or Translucent to use it",
                slots[i]
            ));
        }
    }

    for ((slot, m), vtf_name) in slots.iter().zip(slot_opts).zip(vtf_names) {
        if let Some(s) = m.scroll.filter(|s| s.rate != 0.0) {
            log(&format!("[{slot}] scrolling at {} per second, angle {}°", s.rate, s.angle));
        }
        fs::write(
            mat_dir.join(format!("{slot}.vmt")),
            vmt::generate(&vmt::VmtParams {
                basetexture: &format!("{mat_rel}/{vtf_name}"),
                alpha: m.alpha,
                double_sided: m.double_sided,
                scroll: m.scroll,
            }),
        )?;
    }
    Ok(())
}

/// Writes the physics SMD. Returns the number of convex pieces for a concave model.
/// With a skeleton, the collision model follows its first bone.
fn write_collision(
    mesh: &Mesh,
    bodies: &BodyLayout,
    mode: CollisionMode,
    skeleton: Option<&Skeleton>,
    path: &Path,
    log: Logger,
) -> Result<Option<usize>> {
    let physics = |pieces: &[Vec<collision::Triangle>]| match skeleton {
        Some(skel) => smd::skinned_physics(pieces, skel, 0),
        None => smd::physics(pieces),
    };
    // Collision can't change with bodygroups; it follows what the prop spawns with.
    let solid = match bodies.default_visible() {
        _ if bodies.groups.is_empty() => None,
        visible if visible.is_empty() => {
            log("note: every part starts hidden, so the collision model covers all of them");
            None
        }
        visible => Some(mesh.subset(&visible)),
    };
    let solid = solid.as_ref().unwrap_or(mesh);
    Ok(match mode {
        CollisionMode::Convex => {
            let hull = collision::convex_hull(solid);
            log(&format!("collision: convex hull with {} faces", hull.len()));
            fs::write(path, physics(&[hull]))?;
            None
        }
        CollisionMode::Concave => {
            log("collision: decomposing into convex pieces…");
            let pieces = collision::convex_decomposition(solid);
            let faces: usize = pieces.iter().map(Vec::len).sum();
            log(&format!("collision: {} convex piece(s), {faces} faces", pieces.len()));
            fs::write(path, physics(&pieces))?;
            Some(pieces.len())
        }
    })
}

struct TextureSettings<'a> {
    quality: TextureQuality,
    cache: Option<&'a Path>,
}

/// Encodes `texture` to `out`, or copies a cached encoding of the same image.
/// Returns whether the texture has transparency.
fn write_vtf(texture: &Path, out: &Path, slot: &str, settings: &TextureSettings, log: Logger) -> Result<bool> {
    log(&format!("[{slot}] loading texture {}", texture.display()));
    let read_err = || format!("failed to read texture {}", texture.display());
    let source = fs::read(texture).with_context(read_err)?;
    // Decode by extension like `image::open`, sniffing the contents only when it is unknown.
    let reader = || -> Result<image::ImageReader<std::io::Cursor<&[u8]>>> {
        let reader = image::ImageReader::new(std::io::Cursor::new(source.as_slice()));
        Ok(match image::ImageFormat::from_path(texture) {
            Ok(format) => image::ImageReader::with_format(reader.into_inner(), format),
            Err(_) => reader.with_guessed_format()?,
        })
    };
    let cache = settings.cache.map(|dir| (dir, texcache::key(&source, settings.quality)));

    let cached = cache
        .as_ref()
        .and_then(|(dir, key)| texcache::get(dir, key))
        .and_then(|bytes| vtf::read_info(&bytes).map(|info| (bytes, info)));
    let (bytes, info, resized_from, from_cache) = match cached {
        Some((bytes, info)) => {
            let source_size = reader().ok().and_then(|r| r.into_dimensions().ok());
            let resized_from = source_size.filter(|&size| size != (info.width, info.height));
            (bytes, info, resized_from, true)
        }
        None => {
            let img = reader().and_then(|r| Ok(r.decode()?)).with_context(read_err)?;
            let encoded = vtf::encode(&img, settings.quality);
            let info = vtf::VtfInfo {
                width: encoded.width,
                height: encoded.height,
                format: encoded.format,
                mip_count: encoded.mip_count,
            };
            if let Some((dir, key)) = &cache
                && let Err(e) = texcache::put(dir, key, &encoded.bytes)
            {
                log(&format!("warning: [{slot}] could not save the texture to the cache: {e}"));
            }
            (encoded.bytes, info, encoded.resized_from, false)
        }
    };
    if let Some((w, h)) = resized_from {
        log(&format!(
            "warning: [{slot}] texture resized from {w}x{h} to {}x{} (Source needs power-of-two sizes)",
            info.width, info.height
        ));
    }
    log(&format!(
        "[{slot}] texture: {}x{} {:?}, {} mip levels{}",
        info.width,
        info.height,
        info.format,
        info.mip_count,
        if from_cache { " (reused from cache)" } else { "" }
    ));
    fs::write(out, &bytes).with_context(|| format!("failed to write {}", out.display()))?;
    Ok(info.format == vtf::VtfFormat::Dxt5)
}

const GAMEINFO: &str = "\"GameInfo\"\n{\n\tgame \"BMod\"\n\tFileSystem\n\t{\n\t\tSteamAppId 4000\n\t\tSearchPaths\n\t\t{\n\t\t\tGame |gameinfo_path|.\n\t\t}\n\t}\n}\n";

/// Appends `_2`, `_3`, ... if a conversion already ran in the same second.
fn unique_dir(base: &Path) -> PathBuf {
    if !base.exists() {
        return base.to_path_buf();
    }
    (2..)
        .map(|i| PathBuf::from(format!("{}_{i}", base.display())))
        .find(|p| !p.exists())
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts() -> Vec<String> {
        ["body", "lid", "hat_a", "hat_b"].map(String::from).to_vec()
    }

    fn group(name: &str, parts: &[&str], blank: Blank) -> Bodygroup {
        Bodygroup { name: name.into(), parts: parts.iter().map(|p| p.to_string()).collect(), blank }
    }

    #[test]
    fn plans_bodygroups() {
        let req = [group("Lid", &["lid"], Blank::Last), group("hat", &["hat_a", "Hat A", "hat_b"], Blank::First)];
        let layout = plan_bodies(&parts(), &req, &|_| {}).unwrap();
        assert_eq!(
            layout,
            BodyLayout {
                base: vec![0],
                groups: vec![("lid".into(), vec![Some(1), None]), ("hat".into(), vec![None, Some(2), Some(3)])],
            }
        );
        assert_eq!(layout.default_visible(), [0, 1]);
    }

    fn anim(name: &str, frames: usize) -> Animation {
        Animation { name: name.into(), fps: 30.0, frames: vec![Vec::new(); frames] }
    }

    #[test]
    fn guesses_activities_from_names() {
        let act = |n: &str| default_animation(n, true).activity;
        assert_eq!(act("idle").as_deref(), Some("ACT_VM_IDLE"));
        assert_eq!(act("draw").as_deref(), Some("ACT_VM_DRAW"));
        assert_eq!(act("swing_01").as_deref(), Some("ACT_VM_MISSCENTER"));
        assert_eq!(act("hit").as_deref(), Some("ACT_VM_HITCENTER"));
        assert_eq!(act("miss_hit").as_deref(), Some("ACT_VM_MISSCENTER"));
        assert_eq!(act("holster").as_deref(), Some("ACT_VM_HOLSTER"));
        assert_eq!(act("wave"), None);
        assert!(default_animation("idle", true).looping && !default_animation("swing", true).looping);
        assert_eq!(default_animation("idle", false).activity, None, "props have no activities");
        assert!(default_animation("spin", false).looping, "props loop");
    }

    #[test]
    fn plans_sequences_idle_first() {
        let anims = [anim("draw", 16), anim("swing", 13), anim("idle", 31), anim("pose", 1)];
        let req = [
            AnimationOptions { source: "Swing".into(), sequence: "Big Swing".into(), activity: Some("act_vm_hitcenter".into()), looping: false, skip: false },
            AnimationOptions { skip: true, ..default_animation("pose", true) },
        ];
        let plan = plan_sequences(&anims, &req, true, &|_| {}).unwrap();
        let summary: Vec<(&str, Option<&str>, bool)> = plan.iter().map(|q| (q.name.as_str(), q.activity.as_deref(), q.looping)).collect();
        assert_eq!(
            summary,
            [("idle", Some("ACT_VM_IDLE"), true), ("draw", Some("ACT_VM_DRAW"), false), ("big_swing", Some("ACT_VM_HITCENTER"), false)]
        );
        assert_eq!(plan[0].animation, Some(2));
        assert!((plan[2].seconds - 0.4).abs() < 1e-6);
    }

    #[test]
    fn plans_bind_pose_without_animations() {
        let plan = plan_sequences(&[], &[], true, &|_| {}).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!((plan[0].name.as_str(), plan[0].animation, plan[0].activity.as_deref()), ("idle", None, Some("ACT_VM_IDLE")));
    }

    #[test]
    fn rejects_bad_sequences() {
        let anims = [anim("a", 2), anim("b", 2)];
        let opt = |src: &str, seq: &str, act: Option<&str>| AnimationOptions {
            source: src.into(),
            sequence: seq.into(),
            activity: act.map(String::from),
            looping: false,
            skip: false,
        };
        let err = |req: &[AnimationOptions]| plan_sequences(&anims, req, false, &|_| {}).unwrap_err().to_string();
        assert!(err(&[opt("b", "a", None)]).contains("two sequences"));
        assert!(err(&[opt("a", "", Some("idle"))]).contains("not an activity"));
        assert!(err(&[opt("a", "", Some("ACT_VM IDLE"))]).contains("not an activity"));
    }

    #[test]
    fn weapon_from_fixture_without_gmod() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/hammer_rig.glb");
        let import::Scene { mesh, skeleton, mut animations } = import::load_scene(&path, 30.0, &|_| {}).unwrap();
        let mut skel = skeleton.unwrap();
        let before = skel.clone();
        let tools = ToolPaths { gmod: Some("/nonexistent".into()), ..Default::default() };
        let logged = std::sync::Mutex::new(Vec::new());
        let log = |l: &str| logged.lock().unwrap().push(l.to_string());
        let held = prepare_weapon(&WeaponOptions::default(), &mesh, &mut skel, &mut animations, &tools, &log).unwrap();
        assert!(logged.lock().unwrap().iter().any(|l| l.contains("may look twisted")));
        assert_eq!(skel, before, "no retargeting without GMod");
        assert_eq!(held.bonemerge, ["ValveBiped.Bip01_R_Forearm", "ValveBiped.Bip01_R_Hand", "ValveBiped.Bip01_R_Finger0"]);
        // Only the hammer head hangs entirely from the hand; the sleeve also follows the forearm.
        assert_eq!(held.world_mesh.triangles.len(), 12);
        assert!(held.world_mesh.triangles.iter().flatten().all(|v| v.links == Links::single(0)));
        assert!(logged.lock().unwrap().iter().any(|l| l.contains("leaves out") && l.contains("sleeve")));
        assert_eq!(held.world_skel.bones[0].name, RIGHT_HAND);
        assert_eq!(held.world_skel.bones[0].bind, skel.bones[1].bind);
    }

    #[test]
    fn weapon_needs_right_hand() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/fan.glb");
        let import::Scene { mesh, skeleton, mut animations } = import::load_scene(&path, 30.0, &|_| {}).unwrap();
        let tools = ToolPaths { gmod: Some("/nonexistent".into()), ..Default::default() };
        let err = prepare_weapon(&WeaponOptions::default(), &mesh, &mut skeleton.unwrap(), &mut animations, &tools, &|_| {});
        assert!(err.err().unwrap().to_string().contains(RIGHT_HAND));
    }

    #[test]
    fn titles() {
        assert_eq!(title_case("sledge_hammer_2"), "Sledge Hammer 2");
    }

    #[test]
    fn chunk_counts() {
        assert_eq!(chunk_count(100_000, 8, 0), 8);
        assert_eq!(chunk_count(100_000, 32, 0), 32);
        assert_eq!(chunk_count(100_000, 32, 30), 2, "bodygroups use up body parts");
        assert_eq!(chunk_count(100_000, 32, 31), 1);
        assert_eq!(chunk_count(10_000, 8, 0), 5, "chunks stay above the minimum size");
        assert_eq!(chunk_count(1_500, 8, 0), 1);
        assert_eq!(chunk_count(100_000, 1, 0), 1);
    }

    #[test]
    fn no_bodygroups_keeps_everything_in_the_base() {
        let layout = plan_bodies(&parts(), &[], &|_| {}).unwrap();
        assert_eq!(layout.base, [0, 1, 2, 3]);
        assert!(layout.groups.is_empty());
    }

    #[test]
    fn skips_unknown_parts_and_empty_groups() {
        let logged = std::sync::Mutex::new(Vec::new());
        let log = |l: &str| logged.lock().unwrap().push(l.to_string());
        let req = [group("ghost", &["nope"], Blank::Last), group("lid", &["lid", "nope"], Blank::None)];
        let layout = plan_bodies(&parts(), &req, &log).unwrap();
        assert_eq!(layout.groups, [("lid".into(), vec![Some(1)])]);
        assert_eq!(logged.lock().unwrap().len(), 3);
    }

    #[test]
    fn rejects_bad_bodygroups() {
        let err = |req: &[Bodygroup]| plan_bodies(&parts(), req, &|_| {}).unwrap_err().to_string();
        assert!(err(&[group("a", &["lid"], Blank::Last), group("b", &["lid"], Blank::Last)]).contains("two bodygroups"));
        assert!(err(&[group("x", &["lid"], Blank::Last), group("X", &["hat_a"], Blank::Last)]).contains("named 'x'"));
        assert!(err(&[group("Body", &["lid"], Blank::Last)]).contains("reserved"));
        assert!(err(&[group("!!", &["lid"], Blank::Last)]).contains("letters"));
    }
}
