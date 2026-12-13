<div align="center">
<img src="./src-tauri/icons/icon.png" width=250 height=250 />
</div>

# BMod

Blender-to-Garry's Mod, or BMod, is a simple app for turning a modern 3D model (`.glb`, `.gltf` or `.obj`) and an unwrapped texture into a Garry's Mod prop: a `.mdl` plus `.vtf`/`.vmt` files. Animated models become animated props, and a model held in the player's hand becomes a melee weapon with its first-person animations (see [Weapons and animation](#weapons-and-animation)). It has a GUI and a command-line version.

<div align="center">
    <img src="./screenshots/top.png" height=400 />
</div>

## Requirements

- **Garry's Mod (Windows build)** installed through Steam. BMod compiles with GMod's `studiomdl.exe`. It uses the 64-bit one (`bin/win64/studiomdl.exe`) by default. It falls back to the 32-bit one (`bin/studiomdl.exe`) if you choose it in Settings or if the 64-bit one isn't installed. On Linux, force the Windows build of GMod with *Properties → Compatibility → Proton*.
- **Wine** (Linux and macOS only), to run `studiomdl.exe`. BMod uses its own Wine prefix in the app data directory, for example `~/.local/share/bmod/wineprefix`.

BMod finds GMod through your Steam library folders. If it can't, set the paths under **Settings** (the gear icon), or use these environment variables:

| Variable         | Purpose                     |
|------------------|-----------------------------|
| `BMOD_STUDIOMDL` | Path to `studiomdl.exe`     |
| `BMOD_WINE`      | Path to the `wine` binary   |
| `BMOD_GMOD`      | Garry's Mod's folder (the one containing `garrysmod/`), for weapons |

Paths set in Settings take precedence over these variables.

## Usage

1. Drop or browse a model (`.glb`, `.gltf`, `.obj`). BMod lists its material slots.
2. Give each slot a texture (`.png`, `.jpg`, `.tga`, …) by clicking it or dropping an image onto it. Images dropped elsewhere fill the first empty slot.
3. For each slot, set transparency, double-sided, and **Scroll** (speed in texture-widths per second, and angle) as needed.
4. Optionally, make some **Parts** toggleable (see [Bodygroups](#bodygroups)).
5. Set the name, scale, surface type and collision, then click **Convert**. A folder named `bmod_<name>_<timestamp>/` appears in the export folder (the working directory unless you change it in Settings). It has this layout:

```text
models/bmod/<name>.mdl  (.vvd .phy .dx90.vtx, plus .dx80.vtx with fast compile off)
materials/models/bmod/<name>/<slot>.vmt   one per material slot
materials/models/bmod/<name>/<slot>.vtf   one per distinct texture file
src/            generated .qc and .smd files, kept for reference
```

6. Copy the contents of that folder into a new folder in `garrysmod/addons/`. The prop then spawns as `models/bmod/<name>.mdl`. If you set the export folder to `garrysmod/addons/` in Settings, this step isn't needed.

<div align="center">
    <img src="./screenshots/export.png" height=400 />
</div>

### Preparing the model in Blender

- Join everything that should always be visible into one object (Ctrl+J). Keep parts you want to toggle as separate objects.
- Use one UV map and apply all transforms (Ctrl+A).
- Use one material per texture, up to 32. Material names become the slot names.
- Export as **glTF 2.0 (.glb)**. BMod's default scale of 39.37 converts Blender metres to Source units, which are roughly inches.
- Use power-of-two textures, such as 1024×1024. Other sizes are resized automatically.

### Bodygroups

Each object in the model file (each Blender object) is a **part**. By default every part is always shown. Tick **Toggleable** on a part to put it in a bodygroup. You can then switch it in-game from the context menu (**Bodygroups**) or with `Entity:SetBodygroup`.

- A toggleable part gets a group named after it. Give several parts the same group name to make them alternatives: one shows at a time, in model order. An example is a cap and a top hat in a `hat` group.
- **When spawned** sets the group's starting state:
  - *Shown, can be hidden* adds an empty option after the parts.
  - *Hidden, can be shown* adds the empty option before them.
  - *Shown, can't be hidden* has no empty option. Use it for alternatives where one must always show.
- Collision does not change with bodygroups. It covers the parts that are visible when the prop spawns.

### Scrolling textures

Scrolling applies to a whole material, so give the moving part its own material in Blender, such as the money strip on a money printer. Make its texture tile seamlessly in the scroll direction. BMod writes a `TextureScroll` proxy on `$basetexturetransform`. If it scrolls the wrong way in-game, flip the angle (for example, 90 to -90).

### Collision

- **Convex** (default) wraps the whole model in one hull. It is cheap and stable, but it fills in holes: a cup gets an invisible lid.
- **Concave** splits the model into up to 32 convex pieces (V-HACD) and compiles them with `$concave`. Openings, hollows and gaps stay open, so things can go inside a cup or box. A closed mesh inside the model, such as liquid in a cup, still counts as solid.

### Settings

The gear icon opens global settings, saved in BMod's config directory (for example `~/.config/dev.bmod.app/settings.json`):

- **Export folder:** where output folders are created. Pointing it at `garrysmod/addons/` skips the copy step.
- **Model folder:** replaces `bmod` in `models/bmod/` and `materials/models/bmod/`.
- **Keep source files:** keeps the generated `src/` folder. Turn it off for cleaner addons.
- **Open the export folder after converting.**
- **Fast texture compression:** encodes large textures roughly 10x faster at slightly lower quality (more visible blockiness on smooth gradients). Worth turning on while iterating; turn it off for the final export.
- **Defaults** for scale and collision on new conversions.
- **Compiling:** speed options for studiomdl, which is the slow step on big models.
  - **Fast compile** (on by default) skips the DirectX 8 mesh (`.dx80.vtx`), which Garry's Mod doesn't use. It about halves compile time. With the same studiomdl build, the other files come out identical.
  - **studiomdl build** picks the 64-bit or 32-bit studiomdl from Garry's Mod. BMod detects both and uses 64-bit by default, since it is faster. If only one is installed, that one is used. The 64-bit build's output differs from the 32-bit build's in the last bits of some floating-point values.
  - **Chunks** (1, 4, 8, 16 or 32; default 8) splits the always-visible geometry into up to that many body parts. studiomdl slows down sharply as one mesh grows, so many small meshes compile much faster than one large one. A 100,000-triangle model compiles in about 12 s with the default settings, instead of about 2 minutes.
    - Each chunk keeps at least 2,000 triangles, so small models aren't split.
    - Chunks and bodygroups share Source's limit of 32 body parts, so bodygroups reduce the number of chunks.
    - Chunks come after your bodygroups, so bodygroup numbers don't change. Each chunk has only one option, so chunks don't appear in GMod's bodygroup menu.
    - Each extra chunk adds a draw call in-game.
- **Tools:** paths to `studiomdl.exe` and Wine when auto-detection fails.
- **Texture cache:** shows where cached textures live and how much space they use, with buttons to open the folder or clear it (see below).

<div align="center">
    <img src="./screenshots/settings.png" height=400 />
</div>

### Texture cache

Encoding a large texture takes a few seconds, so BMod keeps a copy of every texture it encodes and reuses it when you convert again with the same image (the log says "reused from cache"). Entries are matched by the image's contents, so editing a texture, even under the same file name, re-encodes it.

The cache lives in your user cache folder:

| OS | Location |
|---|---|
| Linux | `~/.cache/bmod/textures` |
| Windows | `%LOCALAPPDATA%\bmod\cache\textures` |
| macOS | `~/Library/Caches/bmod/textures` |

It is capped at 1 GB, and the least recently used textures are deleted first. To free the space, use **Clear cache** in Settings or delete the folder. Either is safe: textures are just encoded again on the next conversion. The CLI uses the same cache; pass `--no-cache` to skip it.

## Weapons and animation

BMod can make a melee weapon, such as a sledgehammer, that the player holds and swings. You animate the first-person view in Blender. Other players see GMod's built-in third-person animations for the weapon's **hold type** (`melee2` by default: a two-handed swing).

A weapon is three things, all of which BMod makes from one `.glb`:

- the **viewmodel** (`c_<name>.mdl`): your weapon and its animations, onto which GMod puts the player's own hands;
- the **world model** (`w_<name>.mdl`): the weapon alone, held in the player's right hand in third person and lying on the ground when dropped;
- a **SWEP script** (`lua/weapons/<folder>_<name>.lua`) that swings, traces the hit, deals damage and plays the sounds.

### The Blender workflow

1. **Export the rig.** In the GUI, set Type to *Weapon* and click **Export rig…**. With the CLI, run `bmod-cli --export-rig rig.glb`. BMod reads Garry's Mod's citizen arms (`c_arms_citizen`) from your install and writes them as a rig. The file holds the arms' armature with Valve's bone names, the arms mesh as `bmod_ref_arms` (for reference only; BMod skips it), and `viewmodel_camera` at the player's eye with GMod's viewmodel field of view (54°). The arms are posed like GMod's fists idle, so both hands are in view, and that pose is also an action named `idle`.
2. **Import it in Blender:** File › Import › glTF 2.0. Look through `viewmodel_camera` (Numpad 0) to see what the player sees.
3. **Attach the weapon.** Model it, then parent it to the bone `ValveBiped.Bip01_R_Hand`: select the weapon, then the armature, enter Pose Mode, select the hand bone and press Ctrl+P › Bone. Weighting it to that bone, or to a bone of your own under the hand, also works.
4. **Animate.** Make the actions `idle`, `draw` and `swing`. Start each one as a copy of the rig's `idle` action (in the Action editor, duplicate it and rename the copy). Blender's exporter puts every bone an action doesn't key back in the rig's rest pose, an A-pose that is out of view, so each action needs a key on every bone. Then keyframe the arms and the weapon.
5. **Export** as glTF 2.0 (.glb) with *Animation › Mode: Actions*. Leave `bmod_ref_arms` in the file if you like.
6. **Convert.** Load the `.glb` in BMod. A model with the right-hand bone is taken for a weapon. Give the weapon's materials their textures, check the animations' activities, and click **Convert**. With the CLI, run `bmod-cli sledge.glb hammer.png --weapon --name sledgehammer`.
7. **Try it.** Copy the output to `garrysmod/addons/<something>/`, start a game, and type `give bmod_sledgehammer` in the console (the class is `<model folder>_<name>`). It is also in the spawn menu under *Weapons › BMod*.

### Animations and activities

Each glTF animation becomes a sequence. Weapon code picks a sequence by its **activity**, which BMod guesses from the animation's name:

| Animation name | Activity | Played |
|---|---|---|
| `idle` | `ACT_VM_IDLE` (loops) | while the weapon is held |
| `draw`, `deploy`, `equip` | `ACT_VM_DRAW` | when the weapon is taken out |
| `swing`, `attack`, `slash`, … | `ACT_VM_MISSCENTER` | on every swing |
| `hit` | `ACT_VM_HITCENTER` | instead of the swing, when it hits something |
| `holster` | `ACT_VM_HOLSTER` | when the weapon is put away |

Change any of these in the Animations panel, or with `--anim swing=:ACT_VM_HITCENTER` (format `<anim>=[sequence][:ACT_…][:loop|:once]`; `<anim>=-` leaves an animation out). The swing's length sets how often the player can swing. The hit lands 40% of the way into the swing unless you set **Hit after**.

Animations are sampled at 30 frames per second (`--fps` to change it), and their length in seconds is kept.

On a prop, every animation loops by default. A plain prop spawned from the spawn menu is a physics prop, which doesn't play sequences. It needs a `prop_dynamic` or Lua (`ent:ResetSequence("spin")`) to play one.

### How BMod converts the rig

GMod merges the player's hands onto the viewmodel's bones **by name**, so a bone's name and axes must match Valve's for the hands to follow it. Blender keeps the names but turns each bone to its own convention. BMod therefore gives every bone that the GMod arms have the axes of the arms' rest pose, without changing where anything is or how the mesh moves. It also undoes the 90° turn that `studiomdl` gives every sequence by default, so the viewmodel's arms point where the camera looks.

If you rig from scratch instead of from the exported rig, use the same bone names (`ValveBiped.Bip01_R_Hand` and the rest), and keep the arms' rest pose in GMod's A-pose. BMod warns when the rest pose is a different posture, because the hands may then come out bent.

### Gotchas

- **Bone names** must stay exactly as exported (dots included). Renaming the hand bone breaks the weapon.
- Objects whose name starts with `bmod_ref` are skipped.
- **Up to 3 bone weights per vertex** (Source's limit); BMod keeps the 3 strongest. Bones can't **scale**: animated scale is ignored.
- At most 256 bones.
- The world model is everything attached to the right hand, held as it rests in the hand in the bind pose. Parts that hang from other bones appear only in first person.
- Weapons need Garry's Mod's files for the arms. If BMod can't find GMod, set its folder under Settings › Tools (or `--gmod`). Without it, the conversion still runs, but the hands may look twisted.

### Output

A weapon's output folder looks like this (model folder `bmod`, name `sledgehammer`):

```text
models/bmod/c_sledgehammer.mdl    viewmodel (with .vvd .dx90.vtx)
models/bmod/w_sledgehammer.mdl    world model (with .vvd .phy .dx90.vtx)
materials/models/bmod/sledgehammer/<slot>.vmt and .vtf
lua/weapons/bmod_sledgehammer.lua
src/                              .qc and .smd files
```

## Command line

The examples below use `cargo run`. With a release build, run the binary directly instead, for example `bmod-cli model.glb texture.png`.

```sh
cargo run -p bmod-cli -- model.glb --list            # show material slots
cargo run -p bmod-cli -- model.glb texture.png       # one texture for every slot
cargo run -p bmod-cli -- printer.glb --tex body=body.png --tex money=money.png \
    --scroll money=0.5:90 --name money_printer       # per-slot textures + scrolling
cargo run -p bmod-cli -- cup.glb cup.png --concave   # collision that keeps the cup's mouth open
cargo run -p bmod-cli -- printer.glb body.png --group screen=screen      # screen part can be switched off
cargo run -p bmod-cli -- hat.glb hat.png --group hat=cap,tophat:hidden   # spawns bare; pick a cap or top hat
cargo run -p bmod-cli -- model.glb texture.png --fast-textures  # quicker, slightly lower-quality textures
cargo run -p bmod-cli -- model.glb texture.png --chunks 16      # split a big model further for a faster compile
cargo run -p bmod-cli -- model.glb texture.png --no-fast-compile --studiomdl-32bit  # normal compile with the 32-bit studiomdl
cargo run -p bmod-cli -- --export-rig rig.glb        # GMod's viewmodel arms, to animate a weapon in Blender
cargo run -p bmod-cli -- sledge.glb --list --weapon  # bones and animations, with the activities they'd get
cargo run -p bmod-cli -- sledge.glb wood.png --tex head=steel.png --weapon --name sledgehammer \
    --damage 40 --hold-type melee2                   # melee weapon: viewmodel, world model and SWEP
cargo run -p bmod-cli -- fan.glb fan.png --anim spin=:ACT_IDLE:loop   # animated prop
cargo run -p bmod-cli -- --help                      # all options (--out, --model-dir, --no-sources, --no-cache, …)
```

## Building

BMod is a Cargo workspace with three crates: `bmod-core` (the conversion pipeline), `bmod-cli` (the command-line app) and `bmod` in `src-tauri` (the GUI). The frontend in `ui/` is plain HTML/CSS/JS, so there is no npm or bundler step.

### Prerequisites

- **Rust** (stable), installed with [rustup](https://rustup.rs).
- The [Tauri 2 system dependencies](https://v2.tauri.app/start/prerequisites/) for your OS. On Linux these are `webkit2gtk-4.1` and `gtk3`. On Windows, running the GUI needs the WebView2 runtime, which Windows 10 and 11 already include.
- **Tauri CLI**, only for building installers: `cargo install tauri-cli --locked`.

### Run from source

```sh
cargo run -p bmod                       # GUI
cargo run -p bmod-cli -- --help         # CLI (see Command line above)
```

### Release build

Build on the OS you are targeting:

```sh
cargo build --release
```

| Output | Path |
|---|---|
| GUI | `target/release/bmod` (`bmod.exe` on Windows) |
| CLI | `target/release/bmod-cli` (`bmod-cli.exe` on Windows) |

To build only one of them, add `-p bmod` or `-p bmod-cli`.

### Installers

Installers (AppImage/deb/rpm on Linux, NSIS/MSI on Windows, dmg on macOS) need the Tauri CLI. Run this from the repo root:

```sh
cargo tauri build
```

Installers are written to `target/release/bundle/<format>/`. To build a single format, add `--bundles`, for example `--bundles nsis`.

### Cross-compiling for Windows from Linux

[`cargo-xwin`](https://github.com/rust-cross/cargo-xwin) downloads the MSVC CRT and Windows SDK and cross-compiles with clang and lld. Wine isn't needed to build.

1. **One-time setup**

   ```sh
   rustup target add x86_64-pc-windows-msvc
   cargo install cargo-xwin --locked
   sudo pacman -S clang lld llvm          # Arch. On other distros, install the clang, lld and llvm packages
   ```

   The first build downloads about 1 GB of SDK files into `~/.cache/cargo-xwin`.

2. **Build the executables (GUI and CLI)**

   ```sh
   cargo xwin build --release --target x86_64-pc-windows-msvc
   ```

   The output is in `target/x86_64-pc-windows-msvc/release/`: `bmod.exe` (GUI) and `bmod-cli.exe` (CLI). Add `-p bmod` or `-p bmod-cli` to build only one.

3. **Build the installer (optional)**

   Cross-compiled installers use NSIS, because MSI can't be built on Linux. You need `makensis` (`sudo pacman -S nsis` on Arch) and the Tauri CLI (see Prerequisites).

   ```sh
   cargo tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc --bundles nsis
   ```

   The setup file is written to `target/x86_64-pc-windows-msvc/release/bundle/nsis/`. Without `--bundles nsis`, Tauri also tries to build Linux formats.

To test the result, run the CLI under Wine. The GUI doesn't run reliably under Wine, so test it on a real Windows machine or VM.

### Versioning

The version is set in `src-tauri/tauri.conf.json` and in each crate's `Cargo.toml`. It determines the installer's filename and the version the app reports. Update all of them before tagging a release.

### Layout

```text
crates/bmod-core   conversion pipeline (import, skeletons and animation, SMD, QC, VTF/VMT, collision,
                   studiomdl runner, SWEP script, Valve VPK/MDL/VVD/VTX readers for the arms rig)
crates/bmod-cli    command-line app
src-tauri          Tauri app shell
ui                 frontend (plain HTML/CSS/JS, no build step)
tests/fixtures     sample cube, two-part money printer, rigged hammer (hammer_rig, posed_rig) and
                   spinning fan (regenerate with generate.py)
```

Tests that need a Garry's Mod install (reading its arms, compiling a weapon with the real `studiomdl`) are ignored by default. Run them with `cargo test -p bmod-core --test gmod -- --ignored`.

## Limitations

- Weapons are melee only, held in the right hand: one swing, no ammo, reloading, or secondary attack. The third-person animation is the hold type's; it can't be animated in Blender.
- No LODs, flexes (facial animation), attachments or blended (layered) sequences.
- Textures can scroll but not flip through frames. There are no animated VTFs yet.
- Collision is either one convex hull or an automatic convex decomposition. You can't supply a custom collision mesh yet.
- The texture is DXT1, or DXT5 when it has alpha, with full mipmaps. There are no normal maps yet.
