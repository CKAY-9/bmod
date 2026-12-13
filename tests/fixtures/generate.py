"""Generate BMod test fixtures (needs Pillow). Run: python3 tests/fixtures/generate.py

cube.obj / cube.glb + cube.png
    1 m cube with a numbered 3x2 UV atlas, one material. The texture is 600x400
    on purpose, to exercise power-of-two resizing.
printer.glb + printer_body.png + printer_money.png
    "Money printer": a box (material "Body") with a screen strip on the front
    (material "Money") whose texture tiles vertically, for testing scrolling.
    The box and strip are separate objects ("Printer", "Screen"), for testing bodygroups.
hammer_rig.glb
    A rigged "arm" holding a hammer, laid out like a Blender export: an "Armature"
    node (moved and turned, so its transform has to be folded into the bones) with
    the bones ValveBiped.Bip01_R_Forearm -> ValveBiped.Bip01_R_Hand -> hammer, and
    ValveBiped.Bip01_R_Finger0 under the hand. "Sleeve" is skinned (some vertices to
    four bones), "Head" is parented straight to the hammer bone, and "bmod_ref_arms"
    is a reference mesh BMod must skip. Animations: "idle" (step), "draw" (linear
    translation) and "swing" (linear rotation and cubic-spline translation).
fan.glb
    Object animation without an armature: a static "Base" and "Blades" spinning
    once a second about the vertical axis ("spin").

Everything is Y-up in metres, like a Blender export. glTF UVs use a top-left origin.
"""
import json
import struct
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw

OUT = Path(__file__).resolve().parent


def box_faces(sx, sy, sz, y0=0.0):
    """Six outward-facing CCW quads of an axis-aligned box centred on x/z, sitting at y0."""
    x, z = sx / 2, sz / 2
    y1 = y0 + sy
    return [
        ((1, 0, 0), [(x, y0, z), (x, y0, -z), (x, y1, -z), (x, y1, z)]),
        ((-1, 0, 0), [(-x, y0, -z), (-x, y0, z), (-x, y1, z), (-x, y1, -z)]),
        ((0, 1, 0), [(-x, y1, z), (x, y1, z), (x, y1, -z), (-x, y1, -z)]),
        ((0, -1, 0), [(-x, y0, -z), (x, y0, -z), (x, y0, z), (-x, y0, z)]),
        ((0, 0, 1), [(-x, y0, z), (x, y0, z), (x, y1, z), (-x, y1, z)]),
        ((0, 0, -1), [(x, y0, -z), (-x, y0, -z), (-x, y1, -z), (x, y1, -z)]),
    ]


class Prim:
    """Indexed triangle list. UVs given with a bottom-left origin."""

    def __init__(self):
        self.pos, self.nrm, self.uv, self.idx = [], [], [], []

    def quad(self, normal, corners, uvs):
        base = len(self.pos)
        for p, t in zip(corners, uvs):
            self.pos.append(p)
            self.nrm.append(normal)
            self.uv.append(t)
        self.idx += [base, base + 1, base + 2, base, base + 2, base + 3]


FULL_UV = [(0, 0), (1, 0), (1, 1), (0, 1)]


def write_glb(path, objects):
    """objects: list of (object name, [(material name, Prim)]). One node and mesh per
    object, one primitive per material; objects can share materials."""
    blob = b""
    views, accessors, materials, meshes = [], [], [], []

    def add(data, count, kind, comp, extra=None):
        nonlocal blob
        blob += b"\0" * (-len(blob) % 4)
        views.append({"buffer": 0, "byteOffset": len(blob), "byteLength": len(data)})
        blob += data
        acc = {"bufferView": len(views) - 1, "componentType": comp, "count": count, "type": kind}
        acc.update(extra or {})
        accessors.append(acc)
        return len(accessors) - 1

    def prim(mat, p):
        if mat not in materials:
            materials.append(mat)
        xs = list(zip(*p.pos))
        a_pos = add(b"".join(struct.pack("<3f", *v) for v in p.pos), len(p.pos), "VEC3", 5126,
                    {"min": [min(c) for c in xs], "max": [max(c) for c in xs]})
        a_nrm = add(b"".join(struct.pack("<3f", *v) for v in p.nrm), len(p.nrm), "VEC3", 5126)
        a_uv = add(b"".join(struct.pack("<2f", u, 1 - v) for u, v in p.uv), len(p.uv), "VEC2", 5126)
        a_idx = add(b"".join(struct.pack("<H", i) for i in p.idx), len(p.idx), "SCALAR", 5123)
        return {"attributes": {"POSITION": a_pos, "NORMAL": a_nrm, "TEXCOORD_0": a_uv},
                "indices": a_idx, "material": materials.index(mat)}

    for _, prims in objects:
        meshes.append({"primitives": [prim(mat, p) for mat, p in prims]})
    blob += b"\0" * (-len(blob) % 4)

    doc = {
        "asset": {"version": "2.0"}, "scene": 0, "scenes": [{"nodes": list(range(len(objects)))}],
        "nodes": [{"mesh": i, "name": name} for i, (name, _) in enumerate(objects)],
        "meshes": meshes,
        "materials": [{"name": name} for name in materials],
        "buffers": [{"byteLength": len(blob)}],
        "bufferViews": views, "accessors": accessors,
    }
    js = json.dumps(doc).encode()
    js += b" " * (-len(js) % 4)
    glb = struct.pack("<III", 0x46546C67, 2, 12 + 8 + len(js) + 8 + len(blob))
    glb += struct.pack("<II", len(js), 0x4E4F534A) + js + struct.pack("<II", len(blob), 0x004E4942) + blob
    path.write_bytes(glb)


def make_cube():
    p = Prim()
    for f, (n, quad) in enumerate(box_faces(1, 1, 1)):
        u0, v0 = (f % 3) / 3, (f // 3) / 2
        p.quad(n, quad, [(u0, v0), (u0 + 1 / 3, v0), (u0 + 1 / 3, v0 + .5), (u0, v0 + .5)])

    lines = [f"v {x} {y} {z}" for x, y, z in p.pos] + [f"vt {u} {v}" for u, v in p.uv]
    lines += [f"vn {x} {y} {z}" for x, y, z in p.nrm]
    lines += ["f " + " ".join(f"{i + 1}/{i + 1}/{i + 1}" for i in p.idx[k:k + 3]) for k in range(0, len(p.idx), 3)]
    (OUT / "cube.obj").write_text("\n".join(lines) + "\n")
    write_glb(OUT / "cube.glb", [("cube", [("Cube", p)])])

    img = Image.new("RGB", (600, 400))
    d = ImageDraw.Draw(img)
    colors = ["#e74c3c", "#2ecc71", "#3498db", "#f1c40f", "#9b59b6", "#e67e22"]
    for f in range(6):
        x0, y0 = (f % 3) * 200, (1 - f // 3) * 200
        d.rectangle([x0, y0, x0 + 199, y0 + 199], fill=colors[f], outline="black", width=6)
        d.text((x0 + 90, y0 + 90), str(f + 1), fill="white", font_size=48)
    img.save(OUT / "cube.png")


def make_printer():
    # 0.6 wide, 0.35 tall, 0.4 deep. Front is +Z in glTF (-Y in Blender).
    body = Prim()
    for n, quad in box_faces(0.6, 0.35, 0.4):
        body.quad(n, quad, FULL_UV)

    # Screen strip just proud of the front face.
    z = 0.2 + 0.002
    money = Prim()
    money.quad((0, 0, 1), [(-0.2, 0.08, z), (0.2, 0.08, z), (0.2, 0.28, z), (-0.2, 0.28, z)], FULL_UV)
    write_glb(OUT / "printer.glb", [("Printer", [("Body", body)]), ("Screen", [("Money", money)])])

    img = Image.new("RGB", (512, 512), "#3b3f45")
    d = ImageDraw.Draw(img)
    d.rectangle([0, 0, 511, 511], outline="#1d1f22", width=16)
    for y in (128, 256, 384):
        d.line([(16, y), (495, y)], fill="#2a2d31", width=6)
    for x, y in ((40, 40), (472, 40), (40, 472), (472, 472)):
        d.ellipse([x - 10, y - 10, x + 10, y + 10], fill="#8a9099")
    d.text((180, 230), "BMOD", fill="#c8a43b", font_size=48)
    img.save(OUT / "printer_body.png")

    # Tiles vertically: two bills per 256 px, so the scroll loops seamlessly.
    img = Image.new("RGB", (256, 256), "#0b3d1a")
    d = ImageDraw.Draw(img)
    for y in (16, 144):
        d.rectangle([24, y, 231, y + 96], fill="#85bb65", outline="#2e5e1e", width=6)
        d.ellipse([100, y + 20, 156, y + 76], fill="#4f7a3a")
        d.text((112, y + 30), "$", fill="#e8f5d8", font_size=36)
        d.text((36, y + 10), "100", fill="#2e5e1e", font_size=18)
    img.save(OUT / "printer_money.png")


class Builder:
    """Accumulates buffer views and accessors for a hand-built glTF document."""

    def __init__(self):
        self.blob, self.views, self.accessors = b"", [], []

    def add(self, values, kind, comp=5126, minmax=False):
        fmt = {5126: "f", 5123: "H", 5121: "B"}[comp]
        width = {"SCALAR": 1, "VEC2": 2, "VEC3": 3, "VEC4": 4, "MAT4": 16}[kind]
        flat = [x for v in values for x in (v if isinstance(v, (list, tuple)) else [v])]
        data = struct.pack(f"<{len(flat)}{fmt}", *flat)
        self.blob += b"\0" * (-len(self.blob) % 4)
        self.views.append({"buffer": 0, "byteOffset": len(self.blob), "byteLength": len(data)})
        self.blob += data
        acc = {"bufferView": len(self.views) - 1, "componentType": comp, "count": len(flat) // width, "type": kind}
        if minmax:
            cols = [flat[i::width] for i in range(width)]
            acc["min"], acc["max"] = [min(c) for c in cols], [max(c) for c in cols]
        self.accessors.append(acc)
        return len(self.accessors) - 1

    def prim(self, p, material, joints=None, weights=None):
        attrs = {
            "POSITION": self.add(p.pos, "VEC3", minmax=True),
            "NORMAL": self.add(p.nrm, "VEC3"),
            "TEXCOORD_0": self.add([(u, 1 - v) for u, v in p.uv], "VEC2"),
        }
        if joints is not None:
            attrs["JOINTS_0"] = self.add(joints, "VEC4", 5121)
            attrs["WEIGHTS_0"] = self.add(weights, "VEC4")
        return {"attributes": attrs, "indices": self.add(p.idx, "SCALAR", 5123), "material": material}

    def write(self, path, doc):
        self.blob += b"\0" * (-len(self.blob) % 4)
        doc.update({"asset": {"version": "2.0"}, "buffers": [{"byteLength": len(self.blob)}],
                    "bufferViews": self.views, "accessors": self.accessors})
        js = json.dumps(doc).encode()
        js += b" " * (-len(js) % 4)
        glb = struct.pack("<III", 0x46546C67, 2, 12 + 8 + len(js) + 8 + len(self.blob))
        glb += struct.pack("<II", len(js), 0x4E4F534A) + js + struct.pack("<II", len(self.blob), 0x004E4942) + self.blob
        path.write_bytes(glb)


def quat(axis, degrees):
    """Unit quaternion as glTF's (x, y, z, w)."""
    a = np.asarray(axis, float)
    a = a / np.linalg.norm(a)
    h = np.radians(degrees) / 2
    return [*(a * np.sin(h)), np.cos(h)]


def trs(t=(0, 0, 0), r=(0, 0, 0, 1)):
    x, y, z, w = r
    rot = np.array([
        [1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w)],
        [2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w)],
        [2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)],
    ])
    m = np.eye(4)
    m[:3, :3], m[:3, 3] = rot, t
    return m


def box(sx, sy, sz, x0=0.0):
    """Box from x0 to x0 + sx along X, centred on Y and Z."""
    p = Prim()
    for n, quad in box_faces(sz, sx, sy):  # box_faces stands on Y; turn it to lie along X
        p.quad((n[1], n[2], n[0]), [(y + x0, z, x) for x, y, z in quad], FULL_UV)
    return p


def make_hammer_rig(posed=False):
    """hammer_rig.glb; with `posed`, posed_rig.glb: the same skin with the forearm
    node turned 40 degrees away from its bind pose and no animations."""
    b = Builder()
    # Nodes: 0 Armature, 1 forearm, 2 hand, 3 hammer, 4 finger, 5 Sleeve, 6 Head, 7 bmod_ref_arms
    arm_t, arm_r = (0.0, 0.05, -0.02), quat((0, 1, 0), 30)
    bones = [  # (name, parent node, translation, rotation)
        ("ValveBiped.Bip01_R_Forearm", 0, (0.0, 0.0, 0.0), quat((0, 0, 1), 10)),
        ("ValveBiped.Bip01_R_Hand", 1, (0.25, 0.0, 0.0), quat((1, 0, 0), 20)),
        ("hammer", 2, (0.05, 0.0, 0.0), (0, 0, 0, 1)),
        ("ValveBiped.Bip01_R_Finger0", 2, (0.04, 0.01, 0.02), quat((0, 1, 0), -15)),
    ]
    world = {0: trs(arm_t, arm_r)}
    for i, (_, parent, t, r) in enumerate(bones, start=1):
        world[i] = world[parent] @ trs(t, r)
    joints = [1, 2, 3, 4]
    ibm = [list(np.linalg.inv(world[j]).T.flatten()) for j in joints]  # glTF matrices are column-major

    # Sleeve: modelled in world space (inverse bind matrices undo the bind pose).
    sleeve = box(0.3, 0.06, 0.06)
    sw = world[0]
    sleeve.pos = [tuple((sw @ [*p, 1])[:3]) for p in sleeve.pos]
    sleeve.nrm = [tuple(sw[:3, :3] @ n) for n in sleeve.nrm]
    jw, ww = [], []
    for k, _ in enumerate(sleeve.pos):
        local_x = box(0.3, 0.06, 0.06).pos[k][0]
        if local_x < 0.15:
            jw.append((0, 0, 0, 0)); ww.append((1, 0, 0, 0))
        elif k % 2:
            jw.append((0, 1, 2, 3)); ww.append((0.1, 0.4, 0.3, 0.2))  # four bones: the lightest is dropped
        else:
            jw.append((1, 0, 1, 0)); ww.append((0.5, 0.3, 0.2, 0))  # hand listed twice
    ref = box(0.1, 0.02, 0.02)
    if posed:  # after the inverse bind matrices, so only the nodes move
        bones[0] = (*bones[0][:3], quat((0, 0, 1), 50))

    meshes = [
        {"name": "Sleeve", "primitives": [b.prim(sleeve, 0, jw, ww)]},
        {"name": "Head", "primitives": [b.prim(box(0.08, 0.05, 0.05, -0.04), 1)]},
        {"name": "Arms", "primitives": [b.prim(ref, 2, [(1, 0, 0, 0)] * len(ref.pos), [(1, 0, 0, 0)] * len(ref.pos))]},
    ]
    nodes = [{"name": "Armature", "translation": list(arm_t), "rotation": arm_r, "children": [1, 5, 7]}]
    children = {1: [2], 2: [3, 4], 3: [6]}
    for i, (name, _, t, r) in enumerate(bones, start=1):
        node = {"name": name, "translation": list(t), "rotation": list(r)}
        if i in children:
            node["children"] = children[i]
        nodes.append(node)
    nodes += [
        {"name": "Sleeve", "mesh": 0, "skin": 0},
        {"name": "Head", "mesh": 1, "translation": [0.1, 0.0, 0.0]},
        {"name": "bmod_ref_arms", "mesh": 2, "skin": 0},
    ]

    def channel(anim, node, path, times, values, interp="LINEAR"):
        kind = "VEC4" if path == "rotation" else "VEC3"
        anim["samplers"].append({"input": b.add(times, "SCALAR", minmax=True), "output": b.add(values, kind),
                                 "interpolation": interp})
        anim["channels"].append({"sampler": len(anim["samplers"]) - 1, "target": {"node": node, "path": path}})

    idle = {"name": "idle", "samplers": [], "channels": []}
    channel(idle, 2, "rotation", [0.0, 0.5, 1.0], [quat((1, 0, 0), 20), quat((1, 0, 0), 25), quat((1, 0, 0), 20)], "STEP")
    draw = {"name": "draw", "samplers": [], "channels": []}
    channel(draw, 1, "translation", [0.0, 0.5], [(0.0, -0.2, 0.0), (0.0, 0.0, 0.0)])
    swing = {"name": "Swing", "samplers": [], "channels": []}
    channel(swing, 1, "rotation", [0.0, 0.4], [quat((0, 0, 1), 10), quat((0, 0, 1), -80)])
    # Cubic spline: (in-tangent, value, out-tangent) per key.
    channel(swing, 2, "translation", [0.0, 0.4],
            [(0, 0, 0), (0.25, 0, 0), (0, 0.5, 0), (0, -0.5, 0), (0.25, 0.1, 0), (0, 0, 0)], "CUBICSPLINE")

    b.write(OUT / ("posed_rig.glb" if posed else "hammer_rig.glb"), {
        "scene": 0, "scenes": [{"nodes": [0]}], "nodes": nodes, "meshes": meshes,
        "materials": [{"name": "Handle"}, {"name": "Metal"}, {"name": "Skin"}],
        "skins": [{"joints": joints, "inverseBindMatrices": b.add(ibm, "MAT4")}],
        **({} if posed else {"animations": [idle, draw, swing]}),
    })


def make_fan():
    b = Builder()
    base = Prim()
    for n, quad in box_faces(0.2, 0.3, 0.2):
        base.quad(n, quad, FULL_UV)
    blades = Prim()
    for n, quad in box_faces(0.5, 0.01, 0.05):
        blades.quad(n, quad, FULL_UV)
    times = [0.0, 0.25, 0.5, 0.75, 1.0]
    turns = [quat((0, 1, 0), a) for a in (0, 90, 180, 270, 360)]
    spin = {"name": "spin", "samplers": [
        {"input": b.add(times, "SCALAR", minmax=True), "output": b.add(turns, "VEC4"), "interpolation": "LINEAR"}],
        "channels": [{"sampler": 0, "target": {"node": 1, "path": "rotation"}}]}
    b.write(OUT / "fan.glb", {
        "scene": 0, "scenes": [{"nodes": [0, 1]}],
        "nodes": [{"name": "Base", "mesh": 0}, {"name": "Blades", "mesh": 1, "translation": [0, 0.32, 0]}],
        "meshes": [{"primitives": [b.prim(base, 0)]}, {"primitives": [b.prim(blades, 0)]}],
        "materials": [{"name": "Fan"}], "animations": [spin],
    })


if __name__ == "__main__":
    make_cube()
    make_printer()
    make_hammer_rig()
    make_hammer_rig(posed=True)
    make_fan()
    print("fixtures written to", OUT)
