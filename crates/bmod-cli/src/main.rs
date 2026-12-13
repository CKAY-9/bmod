//! Headless front-end for the BMod pipeline (handy for testing and scripting).

use std::path::PathBuf;
use std::process::ExitCode;

use bmod_core::convert::{DEFAULT_CHUNKS, DEFAULT_SCALE, MAX_CHUNKS};
use bmod_core::rig::{RigOptions, export_rig};
use bmod_core::{
    AlphaMode, AnimationOptions, Blank, Bodygroup, CollisionMode, ConvertOptions, MaterialOptions, ModelKind, Scroll,
    StudiomdlBuild, TextureQuality, ToolPaths, WeaponOptions, convert, default_animation, import, inspect_model, swep,
    texcache,
};

const USAGE: &str = "\
usage: bmod-cli <model> [texture] [options]
       bmod-cli --export-rig <out.glb> [--arms <name>] [--pose <model>:<sequence>|rest] [--fov <deg>]

  texture                 default texture for every material slot
  --tex <slot>=<path>     texture for one slot (overrides the default)
  --scroll <slot>=<rate>[:<angle>]
                          scroll a slot's texture (rate in widths/sec, angle in degrees)
  --name <name>           asset name (default: model file name)
  --scale <n>             units per model unit (default: 39.37)
  --concave               concave collision that keeps holes open (cups, boxes)
  --group <name>=<part>[,<part>…][:shown|hidden|always]
                          bodygroup switching between the listed parts (objects in
                          the model file); with an empty option that is last
                          (shown, the default), first (hidden), or absent (always)
  --model-dir <dir>       folder under models/ (default: bmod)
  --out <dir>             where to create the output folder (default: current directory)
  --no-sources            delete the generated src/ (.qc, .smd) after compiling
  --fast-textures         much faster texture compression at somewhat lower quality
  --no-cache              always encode textures, without reusing earlier results
  --chunks <n>            split the model into up to n pieces (1-32, default 8) so
                          studiomdl compiles it much faster; 1 keeps it whole
  --no-fast-compile       also build the DirectX 8 mesh (.dx80.vtx), which GMod doesn't use
  --studiomdl-32bit       prefer GMod's 32-bit studiomdl over the faster 64-bit one
  --gmod <dir>            Garry's Mod folder (default: found through Steam)
  --list                  print the model's material slots, parts, bones and animations, and exit

animation:
  --anim <anim>=[<sequence>][:<ACT_…>][:loop|:once]
                          sequence name, activity and looping for one animation;
                          <anim>=- leaves it out. Unlisted animations get defaults
                          guessed from their names (idle, draw, swing, hit, holster)
  --fps <n>               frame rate to sample and play animations at (default: 30)

weapon (melee, held in the right hand; start from --export-rig):
  --weapon                build a viewmodel, a world model and a SWEP script
  --print-name <name>     name in the spawn menu (default: from --name)
  --category <name>       spawn menu category (default: BMod)
  --hold-type <type>      third-person animations (default: melee2): HOLD_TYPES
  --damage <n>            damage per hit (default: 25)
  --range <n>             reach in units (default: 75)
  --hit-delay <s>         seconds from the start of a swing to the hit (default: 40% of the swing)
  --fov <deg>             viewmodel FOV; match the rig camera (default: 54)
  --arms <name>           GMod arms the bones are matched to (default: c_arms_citizen)

rig:
  --export-rig <out.glb>  write GMod's viewmodel arms, posed and with a camera, to animate in Blender
  --pose <model>:<seq>    pose the arms like the first frame of models/weapons/<model>.mdl's
                          sequence (default: c_arms_animations:fists_idle_01), or 'rest'";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn split_kv(v: &str) -> anyhow::Result<(&str, &str)> {
    v.split_once('=').ok_or_else(|| anyhow::anyhow!("expected <slot>=<value>, got '{v}'"))
}

/// Parses `--anim` values once it is known whether the model is a weapon.
fn parse_anim(spec: &str, weapon: bool) -> anyhow::Result<AnimationOptions> {
    let (source, rest) = spec.split_once('=').ok_or_else(|| anyhow::anyhow!("expected <anim>=<settings>, got '{spec}'"))?;
    let mut opt = default_animation(source.trim(), weapon);
    if rest.trim() == "-" {
        opt.skip = true;
        return Ok(opt);
    }
    let mut parts = rest.split(':');
    opt.sequence = parts.next().unwrap_or_default().trim().to_string();
    for part in parts.map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "loop" => opt.looping = true,
            "once" => opt.looping = false,
            p if p.starts_with("act_") => opt.activity = Some(part.to_ascii_uppercase()),
            _ => anyhow::bail!("unknown --anim setting '{part}' (use an ACT_… activity, loop or once)"),
        }
    }
    Ok(opt)
}

fn run() -> anyhow::Result<()> {
    let mut positional = Vec::new();
    let mut textures: Vec<(String, PathBuf)> = Vec::new();
    let mut scrolls: Vec<(String, Scroll)> = Vec::new();
    let mut name = String::new();
    let mut scale = DEFAULT_SCALE;
    let mut list = false;
    let mut collision = CollisionMode::Convex;
    let mut model_dir = String::new();
    let mut output_root = std::env::current_dir()?;
    let mut keep_sources = true;
    let mut texture_quality = TextureQuality::High;
    let mut use_cache = true;
    let mut bodygroups = Vec::new();
    let mut chunks = DEFAULT_CHUNKS;
    let mut fast_compile = true;
    let mut build = StudiomdlBuild::X64;
    let mut gmod = None;
    let mut anims: Vec<String> = Vec::new();
    let mut fps = import::DEFAULT_FPS;
    let mut weapon: Option<WeaponOptions> = None;
    let mut weapon_opts = WeaponOptions::default();
    let mut rig_out: Option<PathBuf> = None;
    let mut rig = RigOptions::default();
    let mut scale_set = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| anyhow::anyhow!("{arg} needs a value\n\n{USAGE}"));
        match arg.as_str() {
            "--tex" => {
                let v = value()?;
                let (slot, path) = split_kv(&v)?;
                textures.push((slot.to_string(), path.into()));
            }
            "--scroll" => {
                let v = value()?;
                let (slot, spec) = split_kv(&v)?;
                let (rate, angle) = spec.split_once(':').unwrap_or((spec, "0"));
                scrolls.push((slot.to_string(), Scroll { rate: rate.parse()?, angle: angle.parse()? }));
            }
            "--group" => {
                let v = value()?;
                let (group, spec) = v.split_once('=').ok_or_else(|| anyhow::anyhow!("expected <name>=<parts>, got '{v}'"))?;
                let (parts, blank) = spec.rsplit_once(':').unwrap_or((spec, "shown"));
                let blank = match blank {
                    "shown" => Blank::Last,
                    "hidden" => Blank::First,
                    "always" => Blank::None,
                    other => anyhow::bail!("unknown --group mode '{other}' (use shown, hidden or always)"),
                };
                let parts = parts.split(',').map(str::trim).filter(|p| !p.is_empty()).map(String::from).collect();
                bodygroups.push(Bodygroup { name: group.to_string(), parts, blank });
            }
            "--name" => name = value()?,
            "--scale" => {
                scale = value()?.parse()?;
                scale_set = true;
            }
            "--gmod" => gmod = Some(PathBuf::from(value()?)),
            "--anim" => anims.push(value()?),
            "--fps" => fps = value()?.parse()?,
            "--weapon" => weapon = Some(WeaponOptions::default()),
            "--print-name" => weapon_opts.print_name = value()?,
            "--category" => weapon_opts.category = value()?,
            "--hold-type" => weapon_opts.hold_type = value()?.to_ascii_lowercase(),
            "--damage" => weapon_opts.damage = value()?.parse()?,
            "--range" => weapon_opts.range = value()?.parse()?,
            "--hit-delay" => weapon_opts.hit_delay = Some(value()?.parse()?),
            "--fov" => {
                let fov: f32 = value()?.parse()?;
                weapon_opts.view_fov = fov;
                rig.fov = fov;
            }
            "--arms" => {
                let arms = value()?;
                weapon_opts.arms = arms.clone();
                rig.arms = arms;
            }
            "--export-rig" => rig_out = Some(value()?.into()),
            "--pose" => {
                let v = value()?;
                rig.pose = match v.as_str() {
                    "rest" => None,
                    _ => {
                        let (model, seq) = v.split_once(':').ok_or_else(|| anyhow::anyhow!("expected --pose <model>:<sequence> or rest"))?;
                        Some((model.to_string(), seq.to_string()))
                    }
                };
            }
            "--list" => list = true,
            "--concave" => collision = CollisionMode::Concave,
            "--model-dir" => model_dir = value()?,
            "--out" => output_root = value()?.into(),
            "--no-sources" => keep_sources = false,
            "--fast-textures" => texture_quality = TextureQuality::Fast,
            "--no-cache" => use_cache = false,
            "--chunks" => {
                chunks = value()?.parse()?;
                if !(1..=MAX_CHUNKS).contains(&chunks) {
                    anyhow::bail!("--chunks must be between 1 and {MAX_CHUNKS}");
                }
            }
            "--no-fast-compile" => fast_compile = false,
            "--studiomdl-32bit" => build = StudiomdlBuild::X86,
            "-h" | "--help" => {
                println!("{}", USAGE.replace("HOLD_TYPES", &swep::HOLD_TYPES.join(", ")));
                return Ok(());
            }
            _ => positional.push(arg),
        }
    }
    let tools = ToolPaths { build, gmod, ..Default::default() };

    if let Some(out) = rig_out {
        if scale_set {
            rig.scale = scale;
        }
        export_rig(&tools, &rig, &out, &|line| println!("{line}"))?;
        println!("import it in Blender (File > Import > glTF), parent your weapon to ValveBiped.Bip01_R_Hand and animate");
        return Ok(());
    }
    let weapon = weapon.map(|_| weapon_opts);
    let [model, rest @ ..] = positional.as_slice() else { anyhow::bail!("{USAGE}") };
    let model = PathBuf::from(model);
    let default_texture = rest.first().map(PathBuf::from);

    let info = inspect_model(&model, &|line| println!("{line}"))?;
    if list {
        println!("materials:");
        for m in &info.materials {
            println!("  {}\t{} triangles", m.name, m.triangles);
        }
        println!("parts:");
        for p in &info.parts {
            println!("  {}\t{} triangles", p.name, p.triangles);
        }
        if !info.bones.is_empty() {
            println!("bones: {}{}", info.bones.len(), if info.has_right_hand { " (has the right hand a weapon is held by)" } else { "" });
            for b in &info.bones {
                println!("  {b}");
            }
        }
        if !info.animations.is_empty() {
            match (weapon.is_some(), info.has_right_hand) {
                (false, true) => println!("animations (as a prop; add --weapon to see them as a weapon's):"),
                _ => println!("animations:"),
            }
            for a in &info.animations {
                let guess = default_animation(&a.name, weapon.is_some());
                let act = guess.activity.map(|a| format!(", {a}")).unwrap_or_default();
                println!("  {}\t{} frames, {:.2} s{act}{}", a.name, a.frames, a.seconds, if guess.looping { ", loops" } else { "" });
            }
        }
        return Ok(());
    }

    let materials = info
        .materials
        .iter()
        .map(|slot| {
            let texture = textures
                .iter()
                .find(|(s, _)| *s == slot.name)
                .map(|(_, p)| p.clone())
                .or_else(|| default_texture.clone())
                .ok_or_else(|| anyhow::anyhow!("no texture for material '{}' (use --tex)", slot.name))?;
            Ok(MaterialOptions {
                slot: slot.name.clone(),
                texture,
                alpha: AlphaMode::Opaque,
                double_sided: false,
                scroll: scrolls.iter().find(|(s, _)| *s == slot.name).map(|(_, sc)| *sc),
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    let opts = ConvertOptions {
        model,
        materials,
        name,
        scale,
        surfaceprop: "default".into(),
        collision,
        bodygroups,
        model_dir,
        keep_sources,
        tools,
        output_root,
        texture_quality,
        texture_cache: use_cache.then(texcache::default_dir).flatten(),
        fast_compile,
        chunks,
        kind: weapon.clone().map_or(ModelKind::Prop, ModelKind::Weapon),
        animations: anims.iter().map(|a| parse_anim(a, weapon.is_some())).collect::<anyhow::Result<_>>()?,
        fps,
    };
    let out = convert(&opts, &|line| println!("{line}"))?;
    println!("output: {}", out.dir.display());
    if let Some(class) = &out.weapon_class {
        println!("in Garry's Mod: give {class}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_anim_settings() {
        let a = parse_anim("Swing=big_swing:act_vm_hitcenter:loop", true).unwrap();
        assert_eq!((a.source.as_str(), a.sequence.as_str(), a.activity.as_deref(), a.looping), ("Swing", "big_swing", Some("ACT_VM_HITCENTER"), true));
        let a = parse_anim("idle=", true).unwrap();
        assert_eq!((a.sequence.as_str(), a.activity.as_deref(), a.looping), ("", Some("ACT_VM_IDLE"), true));
        let a = parse_anim("idle=:once", true).unwrap();
        assert!(!a.looping);
        assert!(parse_anim("wave=-", false).unwrap().skip);
        assert!(parse_anim("wave", false).is_err());
        assert!(parse_anim("wave=x:sometimes", false).is_err());
    }
}
