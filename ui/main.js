const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { open, save } = window.__TAURI__.dialog;
const { getCurrentWebview } = window.__TAURI__.webview;

const $ = (id) => document.getElementById(id);

const state = {
  env: null,
  /** Global settings as stored by the backend (see `Settings` in src-tauri). */
  settings: null,
  /** Whether the result box currently shows a toolchain problem. */
  setupShown: false,
  model: null,
  /** Material slots of the loaded model, in model order: { name, triangles, el, texture } */
  slots: [],
  /** Per-slot settings remembered by slot name, so re-loading a re-exported model keeps them. */
  remembered: new Map(),
  /** Parts (objects) of the loaded model, in model order: { name, triangles, el } */
  parts: [],
  /** Bodygroup name typed for each part ("" = always shown), remembered by part name. */
  partGroups: new Map(),
  /** "When spawned" choice per bodygroup, by group name: "last" | "first" | "none". */
  groupBlank: new Map(),
  /** Bones and right-hand bone of the loaded model: { bones, hasRightHand } */
  modelInfo: null,
  /** Animations of the loaded model: { name, frames, seconds, prop, weapon, el, edited } */
  anims: [],
  /** Per-animation settings remembered by name, like `remembered` for slots. */
  rememberedAnims: new Map(),
  /** Whether the user picked Prop/Weapon themselves (otherwise it follows the model). */
  kindTouched: false,
  /** Textures dropped before a model was loaded. */
  pendingTextures: [],
  loadingModel: false,
  running: false,
  nameTouched: false,
  lastDir: null,
};

const ext = (path) => (path.split(".").pop() || "").toLowerCase();
const basename = (path) => path.split(/[\\/]/).pop();
const stem = (path) => basename(path).replace(/\.[^.]+$/, "");
const busy = () => state.running || state.loadingModel;
/** Mirrors bmod_core::sanitize_name. */
const sanitize = (s) => s.trim().toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_+|_+$/g, "");

const isWeapon = () => $("kind").value === "weapon";
/** Why the loaded model can't become a weapon, if it can't. */
function weaponProblem() {
  if (!isWeapon() || !state.model || !state.modelInfo) return null;
  if (!state.modelInfo.hasRightHand) {
    return "This model has no ValveBiped.Bip01_R_Hand bone to hold the weapon by. Start from the exported rig and parent the weapon to that bone.";
  }
  return null;
}

function refresh() {
  const problem = weaponProblem();
  const ready =
    state.env && !state.env.problem &&
    state.model && state.slots.length > 0 &&
    state.slots.every((s) => s.texture) && !problem;
  $("convert").disabled = !ready || busy();
  $("convert").textContent = state.running ? "Converting…" : "Convert";
  $("export-rig").disabled = busy();
  const missing = state.slots.filter((s) => !s.texture).length;
  $("output-hint").textContent =
    state.model && missing
      ? `${missing} material${missing > 1 ? "s" : ""} still need${missing > 1 ? "" : "s"} a texture`
      : problem ? "The model can't be a weapon yet (see Weapon)"
      : state.env ? `Output goes to ${state.env.outputRoot}` : "";
  const notes = [problem];
  if (isWeapon() && state.env && !state.env.gmod) {
    notes.push("Garry's Mod wasn't found, so the rig can't be exported and the hands may come out twisted. Set its folder in Settings → Tools.");
  }
  const status = $("weapon-status");
  status.textContent = notes.filter(Boolean).join(" ");
  status.hidden = !status.textContent;
}

function log(line) {
  const el = document.createElement("div");
  if (/^warning|^WARNING/.test(line)) el.className = "warn";
  if (/ERROR|^error/.test(line)) el.className = "err";
  el.textContent = line;
  const pre = $("log");
  pre.appendChild(el);
  pre.scrollTop = pre.scrollHeight;
}

function showResult(ok, title, detail) {
  const box = $("result");
  box.hidden = false;
  box.classList.toggle("error", !ok);
  $("result-title").textContent = title;
  $("result-detail").textContent = detail;
}

// ---------- Material slots ----------

function readSlot(slot) {
  const q = (sel) => slot.el.querySelector(sel);
  return {
    texture: slot.texture,
    alpha: q(".alpha").value,
    doubleSided: q(".double-sided").checked,
    scrollOn: q(".scroll-on").checked,
    rate: q(".scroll-rate").value,
    angle: q(".scroll-angle").value,
  };
}

function setSlotTexture(slot, path) {
  slot.texture = path;
  slot.el.querySelector(".tex-file").textContent = basename(path);
  slot.el.querySelector(".tex-path").textContent = path;
  slot.el.classList.add("filled");
  refresh();
}

function updateScrollFields(slot) {
  const on = slot.el.querySelector(".scroll-on").checked;
  slot.el.querySelectorAll(".scroll-field").forEach((f) => (f.hidden = !on));
}

function renderSlots(materials) {
  // Remember settings of the outgoing slots.
  for (const s of state.slots) state.remembered.set(s.name, readSlot(s));

  const list = $("materials");
  list.textContent = "";
  state.slots = materials.map((m) => {
    const el = $("slot-template").content.firstElementChild.cloneNode(true);
    const slot = { name: m.name, triangles: m.triangles, el, texture: null };
    el.dataset.slot = m.name;
    el.querySelector(".slot-name").textContent = m.name;
    el.querySelector(".slot-tris").textContent = `${m.triangles} triangle${m.triangles === 1 ? "" : "s"}`;
    el.querySelector(".tex-pick").addEventListener("click", () => browseTexture(slot));
    el.querySelector(".scroll-on").addEventListener("change", () => updateScrollFields(slot));

    const prev = state.remembered.get(m.name);
    if (prev) {
      el.querySelector(".alpha").value = prev.alpha;
      el.querySelector(".double-sided").checked = prev.doubleSided;
      el.querySelector(".scroll-on").checked = prev.scrollOn;
      el.querySelector(".scroll-rate").value = prev.rate;
      el.querySelector(".scroll-angle").value = prev.angle;
    }
    list.appendChild(el);
    if (prev?.texture) setSlotTexture(slot, prev.texture);
    updateScrollFields(slot);
    return slot;
  });
  $("materials-empty").hidden = state.slots.length > 0;

  for (const path of state.pendingTextures.splice(0)) assignTexture(path);
  refresh();
}

/** Puts a texture on `target`, or the first slot without one (or the only slot). */
function assignTexture(path, target) {
  if (state.slots.length === 0) {
    state.pendingTextures.push(path);
    log(`texture ${basename(path)} will be assigned once a model is loaded`);
    return;
  }
  const slot =
    target ||
    state.slots.find((s) => !s.texture) ||
    (state.slots.length === 1 ? state.slots[0] : null);
  if (slot) setSlotTexture(slot, path);
  else log(`warning: every material already has a texture; drop ${basename(path)} onto a specific material`);
}

// ---------- Parts / bodygroups ----------

/** Group key for a part's input: sanitized like the backend, so "Hat" and "hat" match. */
const groupKey = (value) => sanitize(value) || value.trim();

/** Bodygroups in order of their first part: [{ name, parts: [partName] }]. */
function currentGroups() {
  const groups = new Map();
  for (const p of state.parts) {
    const key = groupKey(state.partGroups.get(p.name) || "");
    if (!key) continue;
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(p.name);
  }
  return [...groups].map(([name, parts]) => ({ name, parts }));
}

function renderGroups() {
  const groups = currentGroups();
  const list = $("bodygroups");
  list.textContent = "";
  for (const g of groups) {
    const el = $("group-template").content.firstElementChild.cloneNode(true);
    const blank = el.querySelector(".group-blank");
    el.querySelector(".group-name").textContent = g.name;
    blank.value = state.groupBlank.get(g.name) || "last";
    const describe = () => {
      const options = [...g.parts];
      if (blank.value === "last") options.push("(empty)");
      if (blank.value === "first") options.unshift("(empty)");
      el.querySelector(".group-options").textContent =
        g.parts.length > 1 || blank.value === "none" ? `Options: ${options.join(", ")}` : "";
    };
    blank.addEventListener("change", () => {
      state.groupBlank.set(g.name, blank.value);
      describe();
    });
    describe();
    list.appendChild(el);
  }
  const names = $("group-names");
  names.textContent = "";
  for (const g of groups) names.appendChild(new Option(g.name));
}

function updatePartRow(part) {
  const group = state.partGroups.get(part.name) || "";
  part.el.querySelector(".part-toggle").checked = group !== "";
  part.el.querySelector(".part-group-field").hidden = group === "";
  const input = part.el.querySelector(".part-group");
  if (input.value !== group && document.activeElement !== input) input.value = group;
}

function renderParts(parts) {
  const list = $("parts");
  list.textContent = "";
  state.parts = parts.map((p) => {
    const el = $("part-template").content.firstElementChild.cloneNode(true);
    const part = { name: p.name, triangles: p.triangles, el };
    el.querySelector(".part-name").textContent = p.name;
    el.querySelector(".part-tris").textContent = `${p.triangles} triangle${p.triangles === 1 ? "" : "s"}`;
    el.querySelector(".part-toggle").addEventListener("change", (e) => {
      // A fresh toggleable part gets a group of its own, named after it.
      state.partGroups.set(p.name, e.target.checked ? p.name : "");
      updatePartRow(part);
      renderGroups();
      if (e.target.checked) el.querySelector(".part-group").select();
    });
    el.querySelector(".part-group").addEventListener("input", (e) => {
      state.partGroups.set(p.name, e.target.value);
      renderGroups();
    });
    // Clearing the name makes the part always shown again.
    el.querySelector(".part-group").addEventListener("change", () => updatePartRow(part));
    list.appendChild(el);
    updatePartRow(part);
    return part;
  });
  $("parts-panel").hidden = state.parts.length === 0;
  $("parts-hint").textContent =
    state.parts.length === 1
      ? `The model is a single object, so there is nothing to toggle. To make pieces toggleable, keep them as separate objects in Blender instead of joining them.`
      : "Each object in the model file is a part. Make a part toggleable to switch it on and off in-game (context menu → Bodygroups). Parts given the same group name are alternatives: one of them shows at a time.";
  $("parts").hidden = state.parts.length === 1;
  renderGroups();
}

// ---------- Animations ----------

function readAnim(anim) {
  const q = (sel) => anim.el.querySelector(sel);
  return {
    include: q(".anim-include").checked,
    sequence: q(".anim-seq").value,
    activity: q(".anim-act").value,
    looping: q(".anim-loop").checked,
    edited: { ...anim.edited },
  };
}

/** Puts the guessed activity and looping (for the current type) on rows the user hasn't changed. */
function applyAnimDefaults() {
  for (const anim of state.anims) {
    const guess = isWeapon() ? anim.weapon : anim.prop;
    if (!anim.edited.activity) anim.el.querySelector(".anim-act").value = guess.activity;
    if (!anim.edited.looping) anim.el.querySelector(".anim-loop").checked = guess.looping;
  }
}

function renderAnims(animations) {
  for (const a of state.anims) state.rememberedAnims.set(a.name, readAnim(a));
  const list = $("anims");
  list.textContent = "";
  state.anims = animations.map((a) => {
    const el = $("anim-template").content.firstElementChild.cloneNode(true);
    const anim = { ...a, el, edited: { activity: false, looping: false } };
    const q = (sel) => el.querySelector(sel);
    q(".anim-name").textContent = a.name;
    q(".anim-length").textContent = a.frames === 1 ? "held pose" : `${a.seconds.toFixed(2)} s · ${a.frames} frames`;
    q(".anim-seq").placeholder = a.name;
    q(".anim-include").addEventListener("change", (e) => el.classList.toggle("skipped", !e.target.checked));
    q(".anim-act").addEventListener("input", () => (anim.edited.activity = true));
    q(".anim-loop").addEventListener("change", () => (anim.edited.looping = true));
    const prev = state.rememberedAnims.get(a.name);
    if (prev) {
      q(".anim-include").checked = prev.include;
      q(".anim-seq").value = prev.sequence;
      anim.edited = prev.edited;
      if (prev.edited.activity) q(".anim-act").value = prev.activity;
      if (prev.edited.looping) q(".anim-loop").checked = prev.looping;
    }
    el.classList.toggle("skipped", !q(".anim-include").checked);
    list.appendChild(el);
    return anim;
  });
  applyAnimDefaults();
  $("anims-panel").hidden = state.anims.length === 0;
  $("anims-hint").textContent =
    "Each animation becomes a sequence. Weapons play them by activity: ACT_VM_IDLE while held, ACT_VM_DRAW when taken out, " +
    "ACT_VM_MISSCENTER on every swing (ACT_VM_HITCENTER instead when it hits, if there is one).";
}

function updateKind() {
  $("weapon-panel").hidden = !isWeapon();
  applyAnimDefaults();
  refresh();
}

// ---------- Model ----------

async function loadModel(path) {
  if (path !== state.model) {
    // Different model: start from fresh slots rather than carrying settings across.
    state.slots = [];
    state.remembered.clear();
    state.partGroups.clear();
    state.groupBlank.clear();
    state.rememberedAnims.clear();
    state.anims = [];
  }
  state.model = path;
  state.loadingModel = true;
  $("model-file").textContent = basename(path);
  $("model-hint").textContent = "Reading materials…";
  $("model-card").classList.add("filled");
  if (!state.nameTouched) {
    $("name").value = sanitize(stem(path));
  }
  refresh();
  try {
    const info = await invoke("inspect_model", { path });
    const bones = info.bones ? ` · ${info.bones} bone${info.bones === 1 ? "" : "s"}` : "";
    $("model-hint").textContent = `${path} · ${info.triangles} triangles${bones}`;
    state.modelInfo = { bones: info.bones, hasRightHand: info.hasRightHand };
    // A model held by the right hand is most likely a weapon.
    if (!state.kindTouched) $("kind").value = info.hasRightHand ? "weapon" : "prop";
    $("weapon-panel").hidden = !isWeapon();
    renderSlots(info.materials);
    renderParts(info.parts);
    renderAnims(info.animations);
  } catch (err) {
    state.model = null;
    state.modelInfo = null;
    $("model-hint").textContent = path;
    $("model-card").classList.remove("filled");
    renderSlots([]);
    renderParts([]);
    renderAnims([]);
    log(`error: ${err}`);
    showResult(false, "Could not read model", String(err));
  } finally {
    state.loadingModel = false;
    refresh();
  }
}

// ---------- Dialogs / actions ----------

async function browseModel() {
  if (busy() || !state.env) return;
  const path = await open({
    multiple: false,
    filters: [{ name: "Models", extensions: state.env.modelExtensions }],
  });
  if (typeof path === "string") loadModel(path);
}

async function browseTexture(slot) {
  if (busy() || !state.env) return;
  const path = await open({
    multiple: false,
    filters: [{ name: "Images", extensions: state.env.textureExtensions }],
  });
  if (typeof path === "string") setSlotTexture(slot, path);
}

async function convert() {
  if ($("convert").disabled) return;
  state.running = true;
  refresh();
  $("result").hidden = true;
  $("log").textContent = "";
  $("log-box").open = true;
  try {
    const materials = state.slots.map((s) => {
      const v = readSlot(s);
      return {
        slot: s.name,
        texture: v.texture,
        alpha: v.alpha,
        doubleSided: v.doubleSided,
        scroll: v.scrollOn ? { rate: parseFloat(v.rate) || 0, angle: parseFloat(v.angle) || 0 } : null,
      };
    });
    const animations = state.anims.map((a) => {
      const v = readAnim(a);
      return { source: a.name, sequence: v.sequence, activity: v.activity, looping: v.looping, skip: !v.include };
    });
    const number = (id) => parseFloat($(id).value);
    const hitDelay = $("w-hit-delay").value.trim();
    const weapon = isWeapon()
      ? {
          printName: $("w-print-name").value,
          category: $("w-category").value,
          holdType: $("w-hold-type").value,
          damage: number("w-damage"),
          range: number("w-range"),
          hitDelay: hitDelay === "" ? null : parseFloat(hitDelay),
          viewFov: number("w-fov"),
        }
      : null;
    if (weapon && ![weapon.damage, weapon.range, weapon.viewFov, weapon.hitDelay ?? 0].every(Number.isFinite)) {
      throw "damage, reach, hit time and FOV must be numbers";
    }
    const res = await invoke("convert", {
      req: {
        model: state.model,
        materials,
        name: $("name").value,
        scale: parseFloat($("scale").value),
        surfaceprop: $("surfaceprop").value,
        concave: $("collision").value === "concave",
        bodygroups: currentGroups().map((g) => ({
          name: g.name,
          parts: g.parts,
          blank: state.groupBlank.get(g.name) || "last",
        })),
        animations,
        weapon,
      },
    });
    state.lastDir = res.dir;
    state.setupShown = false;
    if (res.weaponClass) {
      showResult(true, `Created weapon ${res.weaponClass}`, `${res.dir}\nIn Garry's Mod: give ${res.weaponClass} (or Weapons tab → ${$("w-category").value.trim() || "BMod"})`);
    } else {
      showResult(true, `Created ${res.modelPath}`, res.dir);
    }
    if (state.settings?.openAfterConvert) {
      invoke("open_folder", { path: res.dir }).catch((e) => log(`error: ${e}`));
    }
  } catch (err) {
    log(`error: ${err}`);
    showResult(false, "Conversion failed", String(err));
  } finally {
    state.running = false;
    refresh();
  }
}

async function exportRig() {
  if (busy()) return;
  const path = await save({
    defaultPath: "bmod_viewmodel_rig.glb",
    filters: [{ name: "glTF binary", extensions: ["glb"] }],
  });
  if (typeof path !== "string") return;
  state.running = true;
  refresh();
  $("result").hidden = true;
  $("log").textContent = "";
  $("log-box").open = true;
  try {
    const res = await invoke("export_rig", { path });
    state.lastDir = res.path.replace(/[\\/][^\\/]*$/, "") || res.path;
    showResult(
      true,
      "Exported the viewmodel rig",
      `${res.path}\n${res.bones} bones. In Blender: File › Import › glTF, look through viewmodel_camera, and keep bmod_ref_arms for reference (BMod skips it).`,
    );
  } catch (err) {
    log(`error: ${err}`);
    showResult(false, "Could not export the rig", String(err));
  } finally {
    state.running = false;
    refresh();
  }
}

// ---------- Environment / settings ----------

async function loadEnvironment() {
  const env = await invoke("environment");
  state.env = env;
  $("model-hint").textContent = state.model ? $("model-hint").textContent : env.modelExtensions.map((e) => "." + e).join(" · ");
  const pill = $("env");
  pill.classList.remove("pending", "ok", "bad");
  if (env.problem) {
    pill.classList.add("bad");
    pill.textContent = "studiomdl not available";
    pill.title = env.problem;
    state.setupShown = true;
    showResult(false, "Setup needed", `${env.problem}\n\nYou can set the path under Settings (gear icon).`);
  } else {
    pill.classList.add("ok");
    const details = [env.studiomdl64bit ? "64-bit" : "32-bit", env.wine && "Wine"].filter(Boolean).join(", ");
    pill.textContent = `studiomdl ready (${details})`;
    pill.title = env.studiomdl;
    if (state.setupShown) {
      $("result").hidden = true;
      state.setupShown = false;
    }
  }
  initWeaponFields(env);
  refresh();
}

/** Fills the hold types and weapon defaults (once; later calls keep what was typed). */
function initWeaponFields(env) {
  const holdType = $("w-hold-type");
  if (holdType.options.length > 0) return;
  for (const t of env.holdTypes) holdType.appendChild(new Option(t, t));
  holdType.value = env.weapon.holdType;
  $("w-category").value = env.weapon.category;
  $("w-damage").value = env.weapon.damage;
  $("w-range").value = env.weapon.range;
  $("w-fov").value = env.weapon.viewFov;
}

/** Puts the default scale and collision onto the main form. */
function applyDefaults(settings) {
  $("scale").value = settings.defaultScale;
  $("collision").value = settings.defaultCollision;
}

function defaultSettings() {
  return {
    outputDir: "",
    modelDir: "bmod",
    keepSources: true,
    openAfterConvert: false,
    fastTextures: false,
    defaultScale: state.env?.defaultScale ?? 39.37,
    defaultCollision: "convex",
    fastCompile: true,
    studiomdlBuild: "64",
    compileChunks: 8,
    studiomdlPath: "",
    winePath: "",
    gmodPath: "",
  };
}

function fillSettingsForm(s) {
  $("set-output-dir").value = s.outputDir;
  $("set-model-dir").value = s.modelDir;
  $("set-keep-sources").checked = s.keepSources;
  $("set-open-after").checked = s.openAfterConvert;
  $("set-fast-textures").checked = s.fastTextures;
  $("set-default-scale").value = s.defaultScale;
  $("set-default-collision").value = s.defaultCollision;
  $("set-fast-compile").checked = s.fastCompile;
  $("set-studiomdl-build").value = s.studiomdlBuild;
  $("set-compile-chunks").value = String(s.compileChunks);
  $("set-studiomdl").value = s.studiomdlPath;
  $("set-wine").value = s.winePath;
  $("set-gmod").value = s.gmodPath;
  $("set-gmod-status").textContent = state.env?.gmod
    ? `In use: ${state.env.gmod}`
    : "Not found. Weapons need it for the arms; set the folder that contains garrysmod/.";
  updateModelPreview();
  updateBuildStatus();
}

/** Says which studiomdl builds were found, and marks missing ones in the build list. */
function updateBuildStatus() {
  const env = state.env;
  if (!env) return;
  const found = { 64: env.studiomdl64, 32: env.studiomdl32 };
  for (const option of $("set-studiomdl-build").options) {
    option.textContent = `${option.value}-bit${found[option.value] ? "" : " (not found)"}`;
  }
  let text;
  if ($("set-studiomdl").value.trim()) {
    text = "The build choice is ignored while a studiomdl.exe path is set under Tools.";
  } else if (found[64] && found[32]) {
    text = "Both builds were found in Garry's Mod.";
  } else if (found[64] || found[32]) {
    text = `Only the ${found[64] ? 64 : 32}-bit build was found, so it is used either way.`;
  } else {
    text = "Neither build was found in Garry's Mod. Set a studiomdl.exe path under Tools.";
  }
  $("set-build-status").textContent = text;
}

function readSettingsForm() {
  return {
    outputDir: $("set-output-dir").value,
    modelDir: $("set-model-dir").value,
    keepSources: $("set-keep-sources").checked,
    openAfterConvert: $("set-open-after").checked,
    fastTextures: $("set-fast-textures").checked,
    defaultScale: parseFloat($("set-default-scale").value),
    defaultCollision: $("set-default-collision").value,
    fastCompile: $("set-fast-compile").checked,
    studiomdlBuild: $("set-studiomdl-build").value,
    compileChunks: parseInt($("set-compile-chunks").value, 10),
    studiomdlPath: $("set-studiomdl").value,
    winePath: $("set-wine").value,
    gmodPath: $("set-gmod").value,
  };
}

function updateModelPreview() {
  const dir = sanitize($("set-model-dir").value) || "bmod";
  const name = sanitize($("name").value) || "name";
  $("set-model-preview").textContent = `Spawns as models/${dir}/${name}.mdl`;
}

function formatBytes(bytes) {
  if (bytes < 1e6) return `${Math.round(bytes / 1e3)} KB`;
  if (bytes < 1e9) return `${(bytes / 1e6).toFixed(1)} MB`;
  return `${(bytes / 1e9).toFixed(2)} GB`;
}

function showCacheInfo(info) {
  const available = info.path != null;
  $("cache-path").textContent = available ? info.path : "Unavailable: no per-user cache folder on this system";
  $("cache-limit").textContent = formatBytes(info.limitBytes);
  $("cache-usage").textContent = !available
    ? "Textures are encoded on every conversion."
    : info.entries === 0
      ? "Empty"
      : `${info.entries} texture${info.entries === 1 ? "" : "s"}, ${formatBytes(info.bytes)}`;
  $("cache-open").disabled = !available;
  // Clearing mid-conversion is harmless but would throw away what it is about to save.
  $("cache-clear").disabled = !available || info.entries === 0 || busy();
}

async function refreshCacheInfo() {
  try {
    showCacheInfo(await invoke("texture_cache_info"));
  } catch (err) {
    $("cache-usage").textContent = String(err);
  }
}

async function clearCache() {
  $("cache-clear").disabled = true;
  try {
    showCacheInfo(await invoke("clear_texture_cache"));
  } catch (err) {
    $("cache-usage").textContent = String(err);
    $("cache-clear").disabled = false;
  }
}

function openSettings() {
  if (!state.settings) return;
  refreshCacheInfo();
  fillSettingsForm(state.settings);
  $("set-output-dir").placeholder = state.env?.defaultOutputRoot || "";
  $("set-wine-field").hidden = !!state.env?.isWindows;
  $("settings-error").hidden = true;
  $("settings").showModal();
}

async function saveSettings(e) {
  e.preventDefault();
  const draft = readSettingsForm();
  // NaN would serialize as null; send 0 so the backend reports "must be positive".
  if (!Number.isFinite(draft.defaultScale)) draft.defaultScale = 0;
  $("settings-save").disabled = true;
  try {
    const prev = state.settings;
    const saved = await invoke("save_settings", { settings: draft });
    state.settings = saved;
    if (saved.defaultScale !== prev.defaultScale || saved.defaultCollision !== prev.defaultCollision) {
      applyDefaults(saved);
    }
    $("settings").close();
    await loadEnvironment();
  } catch (err) {
    const box = $("settings-error");
    box.textContent = String(err);
    box.hidden = false;
  } finally {
    $("settings-save").disabled = false;
  }
}

async function browseSetting(button) {
  const input = $(button.dataset.browse);
  const kind = button.dataset.kind;
  const current = input.value.trim() || undefined;
  const path = await open({
    multiple: false,
    directory: kind === "folder",
    defaultPath: current,
    filters: kind === "exe" ? [{ name: "studiomdl.exe", extensions: ["exe"] }] : undefined,
  });
  if (typeof path === "string") {
    input.value = path;
    input.dispatchEvent(new Event("input"));
  }
}

function initSettings() {
  const dialog = $("settings");
  $("settings-open").addEventListener("click", openSettings);
  $("settings-form").addEventListener("submit", saveSettings);
  $("settings-cancel").addEventListener("click", () => dialog.close());
  $("settings-reset").addEventListener("click", () => fillSettingsForm(defaultSettings()));
  $("set-model-dir").addEventListener("input", updateModelPreview);
  $("set-studiomdl").addEventListener("input", updateBuildStatus);
  $("cache-clear").addEventListener("click", clearCache);
  $("cache-open").addEventListener("click", () =>
    invoke("open_texture_cache").catch((err) => ($("cache-usage").textContent = String(err))),
  );
  // Clicking the backdrop (the dialog element itself, outside the form) closes it.
  dialog.addEventListener("click", (e) => {
    if (e.target === dialog) dialog.close();
  });
  dialog.querySelectorAll("[data-browse]").forEach((b) =>
    b.addEventListener("click", () => browseSetting(b).catch((err) => log(`error: ${err}`))),
  );
}

/** The material slot under a drop position (physical pixels), if any. */
function slotAt(position) {
  const dpr = window.devicePixelRatio || 1;
  const el = document.elementFromPoint(position.x / dpr, position.y / dpr)?.closest(".slot");
  return el ? state.slots.find((s) => s.el === el) : null;
}

async function init() {
  $("model-card").addEventListener("click", browseModel);
  $("name").addEventListener("input", () => (state.nameTouched = $("name").value.trim() !== ""));
  $("convert").addEventListener("click", convert);
  $("kind").addEventListener("change", () => {
    state.kindTouched = true;
    updateKind();
  });
  $("export-rig").addEventListener("click", () => exportRig().catch((e) => log(`error: ${e}`)));
  $("open-folder").addEventListener("click", () => {
    if (state.lastDir) invoke("open_folder", { path: state.lastDir }).catch((e) => log(`error: ${e}`));
  });

  await listen("bmod-log", (e) => log(e.payload));

  // Drag & drop: models load; images go to the slot under the cursor, else the first empty slot.
  let hovered = null;
  await getCurrentWebview().onDragDropEvent((e) => {
    const { type, position, paths } = e.payload;
    document.body.classList.toggle("dragging", type === "enter" || type === "over");
    hovered?.el.classList.remove("drop-target");
    hovered = type === "over" ? slotAt(position) : null;
    hovered?.el.classList.add("drop-target");
    if (type !== "drop" || busy() || !state.env) return;

    const target = slotAt(position);
    const model = paths.find((p) => state.env.modelExtensions.includes(ext(p)));
    const textures = paths.filter((p) => state.env.textureExtensions.includes(ext(p)));
    for (const p of paths) {
      if (p !== model && !textures.includes(p)) log(`warning: ignored unsupported file ${basename(p)}`);
    }
    // Queue textures first so they land on the new model's slots.
    if (model) {
      state.pendingTextures.push(...textures);
      loadModel(model);
    } else {
      textures.forEach((p, i) => assignTexture(p, i === 0 ? target : null));
    }
  });

  initSettings();
  state.settings = await invoke("get_settings");
  applyDefaults(state.settings);
  await loadEnvironment();
}

init().catch((e) => log(`error: ${e}`));
