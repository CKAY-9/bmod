//! Checks against a real Garry's Mod install. Ignored by default; run with
//! `cargo test -p bmod-core --test gmod -- --ignored --nocapture`.

use bmod_core::ToolPaths;
use bmod_core::compiler::gmod_root;
use bmod_core::valve::{GameFs, mdl::Mdl, vtx, vvd};
use glam::Vec3;

fn fs() -> GameFs {
    GameFs::gmod(&gmod_root(&ToolPaths::default()).expect("Garry's Mod not found")).unwrap()
}

#[test]
#[ignore]
fn reads_viewmodel_arms() {
    let fs = fs();
    let base = "models/weapons/c_arms_citizen";
    let mdl = Mdl::parse(&fs.require(&format!("{base}.mdl")).unwrap()).unwrap();
    let verts = vvd::parse(&fs.require(&format!("{base}.vvd")).unwrap()).unwrap();
    let meshes = vtx::parse(&fs.require(&format!("{base}.dx90.vtx")).unwrap()).unwrap();
    println!("version {} bones {} textures {:?} cd {:?}", mdl.version, mdl.bones.len(), mdl.textures, mdl.cd_textures);
    println!("bones: {:?}", mdl.bones.iter().map(|b| &b.name).collect::<Vec<_>>());
    assert!(mdl.bones.iter().any(|b| b.name == "ValveBiped.Bip01_R_Hand"));

    let total: usize = mdl.body_parts.iter().flat_map(|p| &p.models).map(|m| m.num_vertices).sum();
    assert_eq!(verts.len(), total);
    let mut agree = 0usize;
    let mut tris = 0usize;
    for m in &meshes {
        let model = &mdl.body_parts[m.body_part].models[m.model];
        let mesh = &model.meshes[m.mesh];
        for t in &m.triangles {
            let [a, b, c] = t.map(|i| {
                assert!((i as usize) < mesh.num_vertices);
                verts[model.vertex_start + mesh.vertex_offset + i as usize]
            });
            let face = (b.pos - a.pos).cross(c.pos - a.pos);
            agree += (face.dot(a.normal + b.normal + c.normal) > 0.0) as usize;
            tris += 1;
        }
    }
    println!("{tris} triangles; {agree} wind counter-clockwise around their normals");
    assert!(tris > 100);
    // Source winds front faces clockwise, the opposite of glTF and SMD.
    assert!(agree * 100 < tris, "expected clockwise triangles");
    for b in verts.iter().flat_map(|v| v.links.iter()) {
        assert!((b.0 as usize) < mdl.bones.len());
    }
}

/// The hand bone's axes, measured by where the index finger sits in the hand's
/// frame, must agree between the viewmodel arms and a player model. Otherwise a
/// world model built on the arms' hand would sit wrong in players' hands.
#[test]
#[ignore]
fn hand_frames_match_player_models() {
    let fs = fs();
    let finger_in_hand = |path: &str| -> Vec3 {
        let skel = Mdl::parse(&fs.require(path).unwrap()).unwrap().skeleton();
        let hand = skel.find("ValveBiped.Bip01_R_Hand").unwrap();
        let finger = skel.find("ValveBiped.Bip01_R_Finger1").unwrap();
        let p = skel.bones[hand].bind.inverse().transform_point3(skel.bones[finger].bind.translation.into());
        println!("{path}: index finger at {p} in the hand's frame");
        p.normalize()
    };
    let arms = finger_in_hand("models/weapons/c_arms_citizen.mdl");
    for player in ["models/player/group01/male_07.mdl", "models/player/kleiner.mdl", "models/player/combine_soldier.mdl"] {
        let p = finger_in_hand(player);
        assert!(p.dot(arms) > 0.95, "{player}: {p} vs arms {arms}");
    }
}

#[test]
#[ignore]
fn print_arm_rest_pose() {
    let fs = fs();
    for model in ["models/weapons/c_arms_citizen.mdl", "models/weapons/c_crowbar.mdl", "models/weapons/c_stunstick.mdl", "models/weapons/c_pistol.mdl", "models/weapons/c_physcannon.mdl", "models/weapons/c_arms_animations.mdl"] {
    let Some(bytes) = fs.read(model).unwrap() else { println!("{model}: missing"); continue };
    let mdl = Mdl::parse(&bytes).unwrap();
    println!("{model}: {} bones, version {}", mdl.bones.len(), mdl.version);
    let skel = mdl.skeleton();
    for name in ["ValveBiped.Bip01_Spine4", "ValveBiped.Bip01_R_UpperArm", "ValveBiped.Bip01_R_Forearm", "ValveBiped.Bip01_R_Hand", "ValveBiped.Bip01_L_Hand"] {
        let Some(i) = skel.find(name) else { continue };
        let b = &skel.bones[i];
        println!("  {name}: {} parent {:?}", b.bind.translation, b.parent.map(|p| &skel.bones[p].name));
    }
    }
}

#[test]
#[ignore]
fn print_viewmodel_animations() {
    let fs = fs();
    for model in ["models/weapons/c_crowbar.mdl", "models/weapons/c_arms_animations.mdl", "models/weapons/c_stunstick.mdl"] {
        let mdl = Mdl::parse(&fs.require(model).unwrap()).unwrap();
        let seqs: Vec<String> = mdl.sequences.iter().map(|s| format!("{} ({}) -> {}", s.name, s.activity, mdl.animations[s.animation].name)).collect();
        println!("{model}: {seqs:#?}");
        let anim = &mdl.animations[mdl.sequences[0].animation];
        let pose = mdl.posed(&mdl.first_frame(anim).unwrap());
        for name in ["ValveBiped.Bip01_R_Hand", "ValveBiped.Bip01_L_Hand"] {
            let i = mdl.bones.iter().position(|b| b.name == name).unwrap();
            println!("  {name} in '{}': {}", anim.name, pose[i].translation);
        }
        let rest = mdl.reference_pose().unwrap();
        let skel = mdl.skeleton();
        let worst = rest.iter().zip(&skel.bones).map(|(r, b)| (r.translation - b.bind.translation).length()).fold(0.0f32, f32::max);
        println!("  rest pose vs poseToBone: worst {worst}");
    }
}

#[test]
#[ignore]
fn exported_rig_reimports() {
    use bmod_core::import::load_scene;
    use bmod_core::rig::{RigOptions, export_rig};
    let dir = std::env::temp_dir().join(format!("bmod-rig-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("rig.glb");
    let opts = RigOptions::default();
    let summary = export_rig(&ToolPaths::default(), &opts, &out, &|l| println!("{l}")).unwrap();
    assert!(summary.bones == 43 && summary.triangles > 1000 && summary.textures > 0, "{summary:?}");

    // The arms are a reference mesh, so on their own there is nothing to convert…
    let err = load_scene(&out, 30.0, &|_| {}).unwrap_err().to_string();
    assert!(err.contains("no triangles"), "{err}");

    // …but the skeleton comes back with Valve's names, in the pose it was written in.
    let fs = fs();
    let arms = Mdl::parse(&fs.require("models/weapons/c_arms_citizen.mdl").unwrap()).unwrap();
    let (pose_model, pose_seq) = bmod_core::rig::DEFAULT_POSE;
    let source = Mdl::parse(&fs.require(&format!("models/weapons/{pose_model}.mdl")).unwrap()).unwrap();
    let seq = source.sequences.iter().find(|s| s.name == pose_seq).unwrap();
    let source_pose = source.posed(&source.first_frame(&source.animations[seq.animation]).unwrap());

    let doc = gltf::Gltf::open(&out).unwrap();
    let names: Vec<&str> = doc.nodes().filter_map(|n| n.name()).collect();
    assert!(names.contains(&"viewmodel_camera") && names.contains(&"bmod_ref_arms"));
    // Re-import with a stand-in weapon so load_scene has something to keep.
    let skel = {
        let (doc, buffers, images) = gltf::import(&out).unwrap();
        let mut json = doc.into_json();
        // Rename the reference mesh's node so it is imported.
        for node in &mut json.nodes {
            if node.name.as_deref() == Some("bmod_ref_arms") {
                node.name = Some("arms".into());
            }
        }
        let _ = (buffers, images);
        let path = dir.join("rig_named.gltf");
        let bin_path = dir.join("rig_named.bin");
        let bin = std::fs::read(&out).unwrap();
        // Copy the GLB's binary chunk next to a .gltf that points at it.
        let json_len = u32::from_le_bytes(bin[12..16].try_into().unwrap()) as usize;
        let bin_start = 20 + json_len + 8;
        std::fs::write(&bin_path, &bin[bin_start..]).unwrap();
        json.buffers[0].uri = Some("rig_named.bin".into());
        std::fs::write(&path, json.to_string_pretty().unwrap()).unwrap();
        let scene = load_scene(&path, 30.0, &|l| println!("{l}")).unwrap();
        assert_eq!(scene.mesh.triangles.len(), summary.triangles);
        (scene.skeleton.unwrap(), scene.animations)
    };
    let (skel, animations) = skel;
    assert_eq!(skel.bones.len(), arms.bones.len());
    let hand = skel.find("ValveBiped.Bip01_R_Hand").unwrap();
    // Bound at the arms' rest pose (the skin), posed as the chosen animation (the nodes).
    let arms = arms.skeleton();
    let rest = arms.bones[arms.find("ValveBiped.Bip01_R_Hand").unwrap()].bind.translation;
    assert!((skel.bones[hand].bind.translation * 39.37).abs_diff_eq(rest, 1e-2));
    let [idle] = &animations[..] else { panic!("the pose should be held as one idle") };
    let expected = source_pose[source.bones.iter().position(|b| b.name == "ValveBiped.Bip01_R_Hand").unwrap()];
    let got = idle.frames[0][hand].translation * 39.37;
    println!("right hand {got} vs {pose_seq} {}", expected.translation);
    assert!(got.abs_diff_eq(expected.translation, 1e-2));
    std::fs::remove_dir_all(dir).ok();
}

/// Converts the rigged fixture as a weapon with the real studiomdl and reads
/// the compiled models back.
#[test]
#[ignore]
fn converts_weapon() {
    use bmod_core::{ConvertOptions, MaterialOptions, ModelKind, WeaponOptions, convert, inspect_model};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let out_root = std::env::temp_dir().join(format!("bmod-weapon-{}", std::process::id()));
    std::fs::create_dir_all(&out_root).unwrap();
    let model = root.join("hammer_rig.glb");
    let info = inspect_model(&model, &|_| {}).unwrap();
    assert!(info.has_right_hand);
    let materials = info
        .materials
        .iter()
        .map(|m| MaterialOptions { slot: m.name.clone(), texture: root.join("cube.png"), alpha: Default::default(), double_sided: false, scroll: None })
        .collect();
    let opts = ConvertOptions {
        model: model.clone(),
        materials,
        name: "hammer".into(),
        scale: 39.37,
        surfaceprop: "metal".into(),
        collision: Default::default(),
        bodygroups: Vec::new(),
        output_root: out_root.clone(),
        model_dir: String::new(),
        keep_sources: true,
        tools: ToolPaths::default(),
        texture_quality: bmod_core::TextureQuality::Fast,
        texture_cache: None,
        fast_compile: true,
        chunks: 8,
        kind: ModelKind::Weapon(WeaponOptions::default()),
        animations: Vec::new(),
        fps: 30.0,
    };
    let out = convert(&opts, &|l| println!("{l}")).unwrap();
    assert_eq!(out.weapon_class.as_deref(), Some("bmod_hammer"));
    assert_eq!(out.world_model.as_deref(), Some("models/bmod/w_hammer.mdl"));

    let view = Mdl::parse(&std::fs::read(&out.mdl).unwrap()).unwrap();
    let bones: Vec<&str> = view.bones.iter().map(|b| b.name.as_str()).collect();
    println!("viewmodel bones {bones:?}");
    assert_eq!(bones.len(), 4, "arm bones survive without vertices");
    let seqs: Vec<(&str, &str)> = view.sequences.iter().map(|s| (s.name.as_str(), s.activity.as_str())).collect();
    assert_eq!(seqs, [("idle", "ACT_VM_IDLE"), ("draw", "ACT_VM_DRAW"), ("swing", "ACT_VM_MISSCENTER")]);
    // The hand was given c_arms' rest axes: relative to the forearm it is turned
    // exactly as there (its position is the file's).
    let arms = Mdl::parse(&fs().require("models/weapons/c_arms_citizen.mdl").unwrap()).unwrap().skeleton();
    let rest = |s: &bmod_core::skeleton::Skeleton, name: &str| s.bones[s.find(name).unwrap()].bind;
    let view_skel = view.skeleton();
    let relative = |s| rest(s, "ValveBiped.Bip01_R_Forearm").inverse() * rest(s, "ValveBiped.Bip01_R_Hand");
    let (here, there) = (relative(&view_skel), relative(&arms));
    assert!(here.matrix3.abs_diff_eq(there.matrix3, 1e-3), "{here:?} vs {there:?}");

    // In game the animation puts the hand where the file does (studiomdl's default
    // rotation of sequences is undone for viewmodels).
    let scene = bmod_core::import::load_scene(&model, 30.0, &|_| {}).unwrap();
    let file_skel = scene.skeleton.unwrap();
    let file_hand = scene.animations[0].frames[0][file_skel.find("ValveBiped.Bip01_R_Hand").unwrap()].translation
        * bmod_core::convert::DEFAULT_SCALE;
    let idle = view.animations.iter().find(|a| a.name.trim_start_matches('@') == "idle").unwrap();
    let posed = view.posed(&view.frame(idle, 0).unwrap());
    let game_hand = posed[view_skel.find("ValveBiped.Bip01_R_Hand").unwrap()].translation;
    assert!(game_hand.abs_diff_eq(file_hand, 0.05), "{game_hand} vs {file_hand}");

    let world = Mdl::parse(&std::fs::read(out.dir.join(out.world_model.unwrap())).unwrap()).unwrap();
    assert_eq!(world.bones.len(), 1);
    assert_eq!(world.bones[0].name, "ValveBiped.Bip01_R_Hand");
    assert!(out.dir.join("models/bmod/w_hammer.phy").is_file());
    let lua = std::fs::read_to_string(out.dir.join("lua/weapons/bmod_hammer.lua")).unwrap();
    assert!(lua.contains("SWEP.ViewModel = \"models/bmod/c_hammer.mdl\""));
    assert!(lua.contains("SWEP.SwingDelay = 0.4 "));
    std::fs::remove_dir_all(out_root).ok();
}
