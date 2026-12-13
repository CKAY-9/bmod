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
