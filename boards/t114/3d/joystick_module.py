#!/usr/bin/env python3
"""Wio-style stick knob in a shallow well with a flush flip lid, for the T114
OpenStageRF MIDI case.

Runs on the exported case tops (TXTop.3mf / RXTop.3mf) in the same frame
Fusion exported them in: X along the case length, Y up, Z across.

Parts (all in ./joystick/):
  * <TX|RX>Top_joystick   the top with the old flap slot filled and a well
                          ("tower") over SW1: 5 mm deep, open at the top face,
                          with the hinge holes, snap grooves, a rest ledge
                          for the lid and a lip at the bottom for the panel.
                          Prints face down as one piece, no support.
  * JoystickPanel         flat insert that sits on the lip at the bottom of
                          the well; carries the Ø6.8 knob hole (tilt gate)
  * JoystickKnob          the Wio Tracker L1 Pro cap shape (Ø5 stem, Ø4 R0.5
                          top, flange under the panel) on a hidden Ø7 body
                          that reaches down to the Ø3 switch stem
  * JoystickFlap          flush lid, 1.5 thick, barrel hinge with printed
                          pins that snap into the well's end walls

    python3 joystick_module.py            # build everything into ./joystick/
    python3 joystick_module.py --check    # build, run clearance checks only

Needs: numpy, manifold3d   (pip install numpy manifold3d)

Geometry facts this is based on (see JOYSTICK_CASE_NOTES.md):
  * IoBoard top face at Y = 3.6; SW1 centre at case (X 25.3, Z -2.55).
  * K1-5202UA-01: 5.0 mm tall, sleeve top at 3.0 mm, stem Ø3.0 mm.
  * Top plate Y 20.8..22.3; inner walls X -32.5..39.5, Z -11.5..16.7;
    rib under the plate at X 19..20.5 (T114 end stop); T114 ends at X 18;
    DBG header X 22.7..27.8, Z 6.2..11.3.
  * Wio Tracker L1 Pro joystick cap (Seeed 1-k-cap-D4mm.stp): Ø5 stem,
    Ø4 top with R0.5, 4.7 above a Ø10 x 1.5 flange.
"""
import argparse
import math
import os
import struct
import sys
import zipfile

import numpy as np
from manifold3d import CrossSection, Manifold, Mesh

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "joystick")
SEG = 128  # circle segments

# --------------------------------------------------------------------------
# Parameters (mm).  Fusion export frame: X length, Y up, Z width.
# --------------------------------------------------------------------------
P = dict(
    # --- what is already there -------------------------------------------
    board_top_y=3.6,        # IoBoard top face
    sw_x=25.3, sw_z=-2.55,  # SW1 stem axis
    sw_body_h=5.2,          # sleeve/collar top at 3.0 + the 2.2 tall post (measured)
    sw_sleeve_h=3.0,        # top of the axle sleeve above the board
    stem_d=3.0,             # Ø3.0 collar at the base of the keystroke
    stem_sq=1.8,            # the keystroke: 1.8 x 1.8 square post, sharp corners (measured),
    stem_r=0.0,             # sides parallel to the case X/Z axes (switch is at -45 on the PCB)
    plate_top_y=22.3,       # case top face
    plate_bot_y=20.8,       # top plate underside
    # --- well ("tower") under the top face ----------------------------------
    well_x=(19.7, 35.5),    # opening in the plate (rib side .. +X)
    well_z=(-10.3, 4.6),    # (case wall side .. DBG header side)
    well_r=1.0,             # corner radius of the opening
    wall=1.2,               # tower wall thickness
    tower_bot_y=15.2,       # bottom of the tower walls
    ledge_w=0.6, ledge_t=0.5,   # lid rest ledge under the plate on the free-edge side
    lip_w=0.8, lip_t=1.0,   # panel lip at the bottom of the tower
    # --- panel insert ---------------------------------------------------------
    panel_t=1.0,
    panel_clear=0.15,
    panel_hole_d=7.0,       # tilt gate: (panel_hole_d - neck_d)/2 travel
    panel_chamfer=0.2,      # on the panel's top edges, eases it past the nubs
    nub_h=0.45,             # snap nubs on the X walls above the panel: how far they stick out
    nub_w=1.5,              # nub length along Z
    nub_ramp=0.5,           # ramp height above the nub's flat underside
    nub_play=0.05,          # gap between the panel top and the nub underside
    nub_z=(-5.0, 4.0),      # nub positions along Z, relative to the switch axis
    # --- knob (Wio cap shape) ------------------------------------------------
    bore_clear=0.1,         # square socket = stem_sq + this (1.85 just did not go on, 2.0 was loose)
    bore_test=(1.86, 1.88, 1.9, 1.92, 1.94, 1.96),   # socket sizes on the test coupon
    bore_chamfer=0.0,       # no lead-in: the socket prints facing up, keep the full grip length
    knob_bottom_gap=0.0,    # knob bottom sits on the switch's collar; socket is the full post height
    body_d=7.0,             # hidden body down to the switch
    flange_d=9.0,           # Wio: 10 (limited here by the rib side wall)
    flange_t=1.5,           # Wio: 1.5
    flange_tilt_gap=0.5,    # flange top below the tower bottom
    neck_d=5.0,             # Wio: 5
    top_d=4.0,              # Wio: 4
    top_fillet=0.5,         # Wio: R0.5
    knob_lid_gap=0.5,       # knob top below the closed lid
    # --- flush flap lid --------------------------------------------------------
    flap_clear=0.15,        # flap outline -> opening (0.25 printed loose)
    flap_t=1.5,             # == plate thickness (flush)
    barrel_d=3.0,           # hinge barrel, tangent to the top face
    pin_d=2.0, pin_len=1.0, pin_hole_d=1.9,     # printed pins; holes print true, pins print ~0.15 thin
    groove_w=1.6,           # entry groove for the pins, angled toward the well (0.4 snap as modelled)
    groove_dx=1.3,          # groove reaches the top face this far toward the well from the axis
    hinge_relief=0.8,       # 45 deg chamfer on the rim behind the hinge so the lid opens wider
    scallop_r=3.5,          # finger scallop in the free edge
    nib=0.35, nib_slot=0.25, nib_dimple=0.5,   # closed detent on the flap's X end faces
    # --- old flap: slot through the plate, pin-seat blocks under it -------------
    old_slot=(22.0, 32.05, -10.05, 15.25),        # X0, X1, Z0, Z1 of the through slot
    old_blocks=(28.7, 31.9, 19.2, -11.6, 16.8),    # X0, X1, Ybottom, Z0, Z1 of the pin-seat blocks
    # grooves left under the plate over the full slot length: the pivot bore
    # (X0, X1, Ytop) and the sloped hinge relief (X0, X1, Ytop); Z as old_slot
    old_grooves=((29.4, 31.2, 21.7), (31.9, 33.1, 22.3)),
    old_groove_z=(-10.65, 15.85),
)


# --------------------------------------------------------------------------
# helpers
# --------------------------------------------------------------------------
def ycyl(d, y0, y1, x=0.0, z=0.0):
    """Cylinder along +Y from y0 to y1 centred on (x, z)."""
    return (Manifold.cylinder(y1 - y0, d / 2, d / 2, SEG)
            .rotate((-90, 0, 0)).translate((x, y0, z)))


def xcyl(d, x0, x1, y=0.0, z=0.0):
    """Cylinder along +X from x0 to x1 centred on (y, z)."""
    return (Manifold.cylinder(x1 - x0, d / 2, d / 2, SEG)
            .rotate((0, 90, 0)).translate((x0, y, z)))


def zcyl(d, z0, z1, x=0.0, y=0.0):
    """Cylinder along +Z from z0 to z1 centred on (x, y)."""
    return Manifold.cylinder(z1 - z0, d / 2, d / 2, SEG).translate((x, y, z0))


def box(x0, x1, y0, y1, z0, z1):
    return Manifold.cube((x1 - x0, y1 - y0, z1 - z0)).translate((x0, y0, z0))


def rbox(x0, x1, y0, y1, z0, z1, r):
    """Box with rounded vertical (Y) edges."""
    cs = [ycyl(2 * r, y0, y1, x, z) for x in (x0 + r, x1 - r) for z in (z0 + r, z1 - r)]
    return Manifold.batch_hull(cs)


def ball(r, x, y, z):
    return Manifold.sphere(r, 48).translate((x, y, z))


def yrevolve(profile, x=0.0, z=0.0):
    """Revolve a (radius, height) polygon about a vertical axis at (x, z)."""
    m = Manifold.revolve(CrossSection([profile]), SEG)   # axis = Z
    return m.rotate((-90, 0, 0)).translate((x, 0, z))    # Z -> Y


def load_3mf(path):
    import xml.etree.ElementTree as ET
    root = ET.fromstring(zipfile.ZipFile(path).read("3D/3dmodel.model"))
    ns = root.tag.split("}")[0][1:]
    mesh = next(root.iter(f"{{{ns}}}mesh"))
    verts = [(float(v.get("x")), float(v.get("y")), float(v.get("z")))
             for v in mesh.iter(f"{{{ns}}}vertex")]
    tris = [(int(t.get("v1")), int(t.get("v2")), int(t.get("v3")))
            for t in mesh.iter(f"{{{ns}}}triangle")]
    man = Manifold(Mesh(vert_properties=np.asarray(verts, np.float32),
                        tri_verts=np.asarray(tris, np.uint32)))
    if man.is_empty():
        raise SystemExit(f"{path}: not a closed manifold mesh ({man.status()})")
    return man


def mesh_arrays(man):
    m = man.to_mesh()
    return np.asarray(m.vert_properties)[:, :3], np.asarray(m.tri_verts)


def write_stl(path, man):
    v, f = mesh_arrays(man)
    tri = v[f]
    n = np.cross(tri[:, 1] - tri[:, 0], tri[:, 2] - tri[:, 0])
    n /= np.maximum(np.linalg.norm(n, axis=1)[:, None], 1e-12)
    with open(path, "wb") as fh:
        fh.write(b"\0" * 80)
        fh.write(struct.pack("<I", len(f)))
        rec = np.zeros(len(f), dtype=[("n", "<3f4"), ("v", "<9f4"), ("a", "<u2")])
        rec["n"] = n
        rec["v"] = tri.reshape(-1, 9)
        fh.write(rec.tobytes())


def write_3mf(path, man, name):
    v, f = mesh_arrays(man)
    verts = "".join(f'<vertex x="{x:.4f}" y="{y:.4f}" z="{z:.4f}"/>' for x, y, z in v)
    tris = "".join(f'<triangle v1="{a}" v2="{b}" v3="{c}"/>' for a, b, c in f)
    model = ('<?xml version="1.0" encoding="UTF-8"?>'
             '<model unit="millimeter" xml:lang="en-US" '
             'xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">'
             f'<resources><object id="1" name="{name}" type="model"><mesh>'
             f'<vertices>{verts}</vertices><triangles>{tris}</triangles>'
             '</mesh></object></resources><build><item objectid="1"/></build></model>')
    ctypes = ('<?xml version="1.0" encoding="UTF-8"?>'
              '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
              '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
              '<Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/>'
              '</Types>')
    rels = ('<?xml version="1.0" encoding="UTF-8"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Target="/3D/3dmodel.model" Id="rel0" '
            'Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/>'
            '</Relationships>')
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("[Content_Types].xml", ctypes)
        z.writestr("_rels/.rels", rels)
        z.writestr("3D/3dmodel.model", model)


def derived(p):
    d = {}
    sx, sz = p["sw_x"], p["sw_z"]
    wx0, wx1 = p["well_x"]
    wz0, wz1 = p["well_z"]
    d["stem_top_y"] = p["board_top_y"] + p["sw_body_h"]
    d["sleeve_top_y"] = p["board_top_y"] + p["sw_sleeve_h"]
    d["knob_bottom_y"] = d["sleeve_top_y"] + p["knob_bottom_gap"]
    d["lip_top_y"] = p["tower_bot_y"] + p["lip_t"]
    d["panel_y"] = (d["lip_top_y"], d["lip_top_y"] + p["panel_t"])
    d["flange_top_y"] = p["tower_bot_y"] - p["flange_tilt_gap"]
    d["flange_bot_y"] = d["flange_top_y"] - p["flange_t"]
    d["knob_top_y"] = p["plate_bot_y"] - p["knob_lid_gap"]
    d["knob_proud"] = d["knob_top_y"] - d["panel_y"][1]
    d["tower_x"] = (wx0 - p["wall"], wx1 + p["wall"])
    d["tower_z"] = (wz0 - p["wall"], wz1 + p["wall"])
    d["ledge_y"] = (p["plate_bot_y"] - p["ledge_t"], p["plate_bot_y"])
    # flap + hinge: axis along X on the -Z side of the well (case-edge side);
    # the free edge is at +Z and the lid flips toward the case edge
    c = p["flap_clear"]
    br = p["barrel_d"] / 2
    d["axis_y"] = p["plate_top_y"] - br
    d["axis_z"] = wz0 + c + br
    d["flap_x"] = (wx0 + c, wx1 - c)
    d["flap_z"] = (d["axis_z"] - br, wz1 - c)
    d["pin_x"] = ((d["flap_x"][0] - p["pin_len"], d["flap_x"][0]),
                  (d["flap_x"][1], d["flap_x"][1] + p["pin_len"]))
    d["nib_z"] = wz1 - 2.8      # clear of the opening's rounded corner
    d["nib_y"] = (p["plate_bot_y"] + 0.2, p["plate_bot_y"] + 0.7)
    # panel
    pc = p["panel_clear"]
    d["panel_x"] = (wx0 + pc, wx1 - pc)
    d["panel_z"] = (wz0 + pc, wz1 - pc)
    return d


# --------------------------------------------------------------------------
# parts
# --------------------------------------------------------------------------
def modify_top(top, p, d):
    top_y, bot_y = p["plate_top_y"], p["plate_bot_y"]
    wx0, wx1 = p["well_x"]
    wz0, wz1 = p["well_z"]
    tx0, tx1 = d["tower_x"]
    tz0, tz1 = d["tower_z"]
    r = p["well_r"]

    # 1. remove the old flap: cut away its pin-seat blocks under the plate, fill the
    #    slot through the plate and the two pin-seat notches
    bx0, bx1, by, bz0, bz1 = p["old_blocks"]
    top -= box(bx0, bx1, by, bot_y - 0.01, bz0, bz1)
    sx0, sx1, sz0, sz1 = p["old_slot"]
    top += box(sx0, sx1, bot_y - 0.01, top_y, sz0, sz1)
    gz0, gz1 = p["old_groove_z"]
    for gx0, gx1, gy in p["old_grooves"]:
        top += box(gx0, gx1, bot_y - 0.01, gy, gz0, gz1)
    # 2. tower walls hanging under the plate
    top += rbox(tx0, tx1, p["tower_bot_y"], bot_y + 0.01, tz0, tz1, r + p["wall"])
    # 3. the well: opening through the plate, cavity below with a ledge, lip at the bottom
    ly0 = d["ledge_y"][0]
    az = d["axis_z"]
    lz = wz1 - p["ledge_w"]
    # opening through the plate (square corners at the hinge end for the barrel)
    top -= rbox(wx0, wx1, ly0, top_y + 1, wz0, wz1, r) + box(wx0, wx1, ly0, top_y + 1, wz0, az + 1)
    # cavity below, down to the lip (same outline as the opening)
    top -= rbox(wx0, wx1, d["lip_top_y"], ly0 + 0.01, wz0, wz1, r) + \
        box(wx0, wx1, d["lip_top_y"], ly0 + 0.01, wz0, az + 1)
    top += box(wx0, wx1, ly0, bot_y, lz, wz1)                                 # lid rest ledge, free edge
    zl = az + p["barrel_d"] / 2 + 0.2                                         # and along both X walls,
    top += box(wx0, wx0 + p["ledge_w"], ly0, bot_y, zl, wz1)                  # stopping clear of the barrel
    top += box(wx1 - p["ledge_w"], wx1, ly0, bot_y, zl, wz1)
    lw = p["lip_w"]
    top -= rbox(wx0 + lw, wx1 - lw, p["tower_bot_y"] - 1, d["lip_top_y"] + 0.01, wz0 + lw, wz1 - lw, r)
    # 3b. snap nubs on the X walls just above the panel: flat underside holds the
    #     panel down, ramp on top lets it be pushed past (prints as a small overhang)
    ny = d["panel_y"][1] + p["nub_play"]
    for z in p["nub_z"]:
        zc = p["sw_z"] + z
        for x, s in ((wx0, 1), (wx1, -1)):
            tip = box(min(x, x + s * p["nub_h"]), max(x, x + s * p["nub_h"]), ny, ny + 0.25,
                      zc - p["nub_w"] / 2, zc + p["nub_w"] / 2)
            root = box(min(x, x + s * 0.02), max(x, x + s * 0.02), ny, ny + 0.25 + p["nub_ramp"],
                       zc - p["nub_w"] / 2, zc + p["nub_w"] / 2)
            top += (tip + root).hull()
    # 4. hinge: pin holes in the X end walls, angled entry grooves above them
    ay = d["axis_y"]
    for (hx0, hx1) in ((tx0 + 0.2, wx0 + 0.05), (wx1 - 0.05, tx1 - 0.2)):
        top -= xcyl(p["pin_hole_d"], hx0, hx1, ay, az)
        # groove runs from the hole up and toward the well (+Z): a closed lid cannot
        # lift out because its free edge is already against the +Z wall
        top -= (xcyl(p["groove_w"], hx0, hx1, ay, az) +
                xcyl(p["groove_w"], hx0, hx1, top_y + 0.8, az + p["groove_dx"])).hull()
    # 4b. relief chamfer on the rim behind the hinge so the lid opens past vertical
    hr = p["hinge_relief"]
    if hr > 0:
        top -= (box(wx0, wx1, top_y - 0.01, top_y + 1, wz0 - hr, wz0 + 0.01) +
                box(wx0, wx1, top_y - hr, top_y + 1, wz0 - 0.01, wz0 + 0.01)).hull()
    # 5. closed detent: a shallow slot the nib travels in, a deeper dimple it rests in
    ny0, ny1 = d["nib_y"]
    nz = d["nib_z"]
    for x, s in ((wx0, -1), (wx1, 1)):
        top -= box(min(x, x + s * p["nib_slot"]) - 0.05, max(x, x + s * p["nib_slot"]) + 0.05,
                   ny0 - 0.1, top_y + 1, nz - 1.5, nz + 1.5)
        top -= box(min(x, x + s * p["nib_dimple"]) - 0.05, max(x, x + s * p["nib_dimple"]) + 0.05,
                   ny0 - 0.1, ny1 + 0.1, nz - 1.5, nz + 1.5)
    return top


def build_panel(p, d):
    px0, px1 = d["panel_x"]
    pz0, pz1 = d["panel_z"]
    y0, y1 = d["panel_y"]
    pan = rbox(px0, px1, y0, y1, pz0, pz1, p["well_r"])
    c = p["panel_chamfer"]
    if c > 0:   # chamfer the top edges
        pan = (rbox(px0, px1, y0, y1 - c, pz0, pz1, p["well_r"]) +
               rbox(px0 + c, px1 - c, y1 - 0.01, y1, pz0 + c, pz1 - c, max(p["well_r"] - c, 0.2))).hull()
    pan -= ycyl(p["panel_hole_d"], y0 - 1, y1 + 1, p["sw_x"], p["sw_z"])
    return pan


def build_knob(p, d):
    r_bore = (p["stem_d"] + p["bore_clear"]) / 2
    r_body, r_fl, r_neck = p["body_d"] / 2, p["flange_d"] / 2, p["neck_d"] / 2
    y0, yft, yfb, yt = d["knob_bottom_y"], d["flange_top_y"], d["flange_bot_y"], d["knob_top_y"]
    ch, f = p["bore_chamfer"], p["top_fillet"]
    prof = [(0.0, y0), (r_body, y0), (r_body, yfb - (r_fl - r_body)), (r_fl, yfb),
            (r_fl, yfb + 0.3), (r_neck, yfb + 0.3 + (r_fl - r_neck)), (r_neck, yt - f)]
    cx, cy = r_neck - f, yt - f
    for i in range(1, 9):
        a = math.radians(90 * i / 8)
        prof.append((cx + f * math.cos(a), cy + f * math.sin(a)))
    prof += [(0.0, yt)]
    knob = yrevolve(prof, p["sw_x"], p["sw_z"])
    knob -= square_socket(p["stem_sq"] + p["bore_clear"], p["stem_r"], y0 - 1, d["stem_top_y"] + 0.1,
                          p["sw_x"], p["sw_z"])
    if ch > 0:   # optional lead-in chamfer at the mouth of the socket
        sq = p["stem_sq"] + p["bore_clear"]
        knob -= (Manifold.cube((sq + 2 * ch, ch, sq + 2 * ch), True).translate((p["sw_x"], y0 + ch / 2 - 0.001, p["sw_z"]))
                 .hull() + square_socket(sq, p["stem_r"], y0 + ch - 0.01, y0 + ch + 0.01, p["sw_x"], p["sw_z"])).hull()
    return knob


def square_socket(side, r, y0, y1, x, z):
    """Rounded-square prism along Y, sides parallel to X and Z."""
    h = side / 2
    if r <= 0:
        return box(x - h, x + h, y0, y1, z - h, z + h)
    return rbox(x - h, x + h, y0, y1, z - h, z + h, r)


def build_flap(p, d, pins=True):
    fx0, fx1 = d["flap_x"]
    fz0, fz1 = d["flap_z"]
    ay, az = d["axis_y"], d["axis_z"]
    top_y, bot_y = p["plate_top_y"], p["plate_bot_y"]
    flap = rbox(fx0, fx1, bot_y, top_y, az, fz1, p["well_r"] - p["flap_clear"] + 0.01)
    flap += box(fx0 + p["well_r"], fx1 - p["well_r"], bot_y, top_y, az - 0.01, az + 0.01)
    flap += xcyl(p["barrel_d"], fx0, fx1, ay, az)                       # hinge barrel
    if pins:
        for (px0, px1) in d["pin_x"]:
            flap += xcyl(p["pin_d"], px0, px1, ay, az)                   # printed pins
    cx = (fx0 + fx1) / 2
    flap -= ycyl(2 * p["scallop_r"], bot_y - 1, top_y + 1, cx, fz1 + p["scallop_r"] - 1.2)
    ny0, ny1 = d["nib_y"]
    nz = d["nib_z"]
    for x, s in ((fx0, -1), (fx1, 1)):
        flap += box(min(x, x + s * p["nib"]), max(x, x + s * p["nib"]), ny0, ny1, nz - 1.2, nz + 1.2)
    return flap


def flap_at(flap, p, d, deg):
    """Flap rotated open by deg about the hinge axis (positive lifts the free edge)."""
    ay, az = d["axis_y"], d["axis_z"]
    return flap.translate((0, -ay, -az)).rotate((-deg, 0, 0)).translate((0, ay, az))


def build_bore_test(p, d):
    """Row of short Ø7 caps with increasing square sockets, 2.5 deep. Smallest at -X."""
    parts = []
    for i, bd in enumerate(p["bore_test"]):
        x = 10.0 * i
        cap = ycyl(p["body_d"], 0, 5.0, x, 0) - square_socket(bd, p["stem_r"], -1, p["sw_body_h"] - p["sw_sleeve_h"] + 0.1, x, 0)
        for k in range(i + 1):                     # notches on the top = index
            cap -= box(x - 4, x + 4, 4.5, 5.1, -3.6 + 1.2 * k - 0.2, -3.6 + 1.2 * k + 0.2)
        parts.append(cap)
    return Manifold.batch_boolean(parts, 0)   # union


def build_switch_and_board(p, d):
    """Stand-ins for clearance checks / pictures only."""
    sx, sz = p["sw_x"], p["sw_z"]
    body = (Manifold.cube((7.5, p["sw_sleeve_h"], 7.5), True).rotate((0, 45, 0))
            .translate((sx, p["board_top_y"] + p["sw_sleeve_h"] / 2, sz)))
    stem = square_socket(p["stem_sq"], p["stem_r"], d["sleeve_top_y"], d["stem_top_y"], sx, sz)
    board = box(-32.5, 37.5, p["board_top_y"] - 1.6, p["board_top_y"], -8.9, 14.1)
    dbg = box(22.7, 27.8, p["board_top_y"], p["board_top_y"] + 8.5, 6.2, 11.3)
    t114 = box(-32.5, 18.0, p["board_top_y"], 20.0, -8.9, 14.1)          # generous T114 envelope
    return body + stem, board + dbg + t114


# --------------------------------------------------------------------------
# checks
# --------------------------------------------------------------------------
def tilt_knob(knob, p, d, deg, axis):
    sx, sz = p["sw_x"], p["sw_z"]
    py = d["sleeve_top_y"]
    rot = (deg, 0, 0) if axis == "x" else (0, 0, deg)
    return knob.translate((-sx, -py, -sz)).rotate(rot).translate((sx, py, sz))


def max_tilt(knob, obstacle, p, d, axis, sign=1):
    lo, hi = 0.0, 20.0
    for _ in range(14):
        mid = (lo + hi) / 2
        if (tilt_knob(knob, p, d, sign * mid, axis) ^ obstacle).volume() > 1e-6:
            hi = mid
        else:
            lo = mid
    return lo


def max_open(flap, obstacle, p, d):
    deg = 0.0
    while deg < 180:
        if (flap_at(flap, p, d, deg + 5) ^ obstacle).volume() > 1e-6:
            break
        deg += 5
    return deg


def run_checks(top, panel, flap, knob, switch, board, p, d):
    ok = True

    def report(name, cond, detail):
        nonlocal ok
        ok &= bool(cond)
        print(f"  [{'ok' if cond else 'FAIL'}] {name}: {detail}")

    print("checks:")
    v = (top ^ (switch + board)).volume()
    report("top clears switch/board/DBG header/T114 envelope", v < 1e-6, f"intersection {v:.4f} mm^3")
    v = (panel ^ top).volume()
    report("panel sits in the well", v < 1e-6, f"intersection {v:.4f} mm^3")
    gap = panel.min_gap(top, 2.0)
    report("panel rests on the lip", gap < 0.02, f"gap {gap:.3f} mm")
    v = (panel.translate((0, 0.3, 0)) ^ top).volume()
    eng = p["nub_h"] - p["panel_clear"]
    report("panel is held down by the nubs", v > 0.05 and eng >= 0.25,
           f"lifting 0.3 mm hits the nubs ({v:.3f} mm^3); nub engagement {eng:.2f} mm each side")
    v = (panel.translate((0, p["nub_play"] - 0.001, 0)) ^ top).volume()
    report("panel has only nub_play of vertical play", v < 1e-6, f"intersection at +{p['nub_play']:.2f} mm: {v:.4f}")
    v = (knob ^ (top + panel)).volume()
    report("knob clears top + panel at rest", v < 1e-6, f"intersection {v:.4f} mm^3")
    v = (knob ^ switch).volume()
    report("knob only meets the stem (bore)", v < 1e-6, f"intersection {v:.4f} mm^3")
    body = build_flap(p, d, pins=False)
    v = (body ^ (top + panel + knob)).volume()
    report("flap closed clears everything (pins aside)", v < 1e-6, f"intersection {v:.4f} mm^3")
    fit = p["pin_d"] - p["pin_hole_d"]
    v = (flap ^ top).volume() - v
    report("pins press-fit in the holes", -1e-6 <= fit <= 0.1001,
           f"{fit:.2f} mm interference on diameter (intersection {v:.3f} mm^3)")
    gap = flap.min_gap(knob, 5.0)
    report("flap-to-knob gap", gap >= 0.4, f"{gap:.2f} mm (want >= 0.4)")
    bb = flap.bounding_box()
    report("flap flush with the top face", abs(bb[4] - p["plate_top_y"]) < 1e-3, f"flap top Y {bb[4]:.2f}")
    for axis, name, sign in (("x", "toward +Z (free edge)", 1), ("x", "toward -Z (hinge)", -1),
                             ("z", "toward -X (rib)", 1), ("z", "toward +X", -1)):
        t = max_tilt(knob, top + panel + flap, p, d, axis, sign)
        report(f"knob free tilt {name}, lid closed", t >= 5.0, f"{t:.1f} deg (want >= 5)")
    gz, gy = p["groove_dx"], p["plate_top_y"] + 0.8 - d["axis_y"]
    gl = math.hypot(gz, gy)
    v = (flap.translate((0, 0.5, 0)) ^ top).volume()
    report("closed lid cannot lift straight out", v > 1e-3, f"lifting 0.5 mm hits the top ({v:.2f} mm^3)")
    v = (flap.translate((0, 0.5 * gy / gl, 0.5 * gz / gl)) ^ top).volume()
    report("closed lid cannot slide out along the groove", v > 1e-3, f"hits the top ({v:.2f} mm^3)")
    v = (flap_at(flap, p, d, 95).translate((0, gy / gl, gz / gl)) ^ (top + panel)).volume()
    report("open lid slides out along the groove (only the pin snap resists)", v < 2.0,
           f"intersection {v:.3f} mm^3 = pin/groove interference ({p['pin_d'] - p['groove_w']:.2f} mm)")
    op = max_open(body, top + panel + knob, p, d)
    report("flap opens", op >= 90, f"to {op:.0f} deg before it touches something (want >= 90)")
    sx, sz = p["sw_x"], p["sw_z"]
    finger = ycyl(10.0, d["panel_y"][1] + 0.01, p["plate_top_y"] + 5, sx, sz) ^ \
        box(0, 41, 0, 30, sz - 1.0, 18.2)          # the three sides away from the hinge
    v = (finger ^ (top + panel + flap_at(body, p, d, op))).volume()
    report("Ø10 finger room over the knob on the three open sides, lid open", v < 1e-6,
           f"intersects by {v:.2f} mm^3")
    gap = flap_at(body, p, d, op).min_gap(knob, 10.0)
    print(f"  info: open lid ({op:.0f} deg) to knob: {gap:.1f} mm on the hinge side")
    wx0, wx1 = p["well_x"]
    wz0, wz1 = p["well_z"]
    print(f"  info: knob neck to: -X wall {sx - wx0 - p['neck_d']/2:.1f}, +X wall {wx1 - sx - p['neck_d']/2:.1f}, "
          f"+Z wall (free edge) {wz1 - sz - p['neck_d']/2:.1f}, hinge barrel {sz - d['axis_z'] - p['barrel_d']/2 - p['neck_d']/2:.1f} mm")
    wx0, wx1 = p["well_x"]
    wz0, wz1 = p["well_z"]
    print(f"  info: well opening {wx1 - wx0:.1f} x {wz1 - wz0:.1f} mm, {p['plate_top_y'] - d['panel_y'][1]:.1f} deep "
          f"to the panel; knob {d['knob_proud']:.1f} proud of the panel, {p['plate_top_y'] - d['knob_top_y']:.1f} below the top face")
    print("  all checks passed" if ok else "  SOME CHECKS FAILED")
    return ok, op


# --------------------------------------------------------------------------
def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--check", action="store_true", help="checks only, no export")
    args = ap.parse_args()

    p = P
    d = derived(p)
    print("derived:")
    for k in ("stem_top_y", "knob_bottom_y", "flange_bot_y", "flange_top_y", "lip_top_y", "knob_top_y",
              "knob_proud", "axis_y", "axis_z"):
        print(f"  {k:15s} = {d[k]:.3f}")
    for k in ("tower_x", "tower_z", "flap_x", "flap_z", "panel_x", "panel_z", "panel_y"):
        print(f"  {k:15s} = {d[k][0]:.2f} .. {d[k][1]:.2f}")

    panel = build_panel(p, d)
    flap = build_flap(p, d)
    knob = build_knob(p, d)
    switch, board = build_switch_and_board(p, d)

    tops = {}
    for name in ("TXTop", "RXTop"):
        print(f"building {name} ...")
        tops[name] = modify_top(load_3mf(os.path.join(HERE, name + ".3mf")), p, d)

    ok, open_deg = run_checks(tops["TXTop"], panel, flap, knob, switch, board, p, d)
    if args.check:
        sys.exit(0 if ok else 1)

    os.makedirs(OUT, exist_ok=True)
    for f in os.listdir(OUT):
        if f.endswith((".stl", ".3mf")):
            os.remove(os.path.join(OUT, f))
    parts = {"TXTop_joystick": tops["TXTop"], "RXTop_joystick": tops["RXTop"],
             "JoystickPanel": panel, "JoystickFlap": flap, "JoystickKnob": knob}
    for name, man in parts.items():
        write_3mf(os.path.join(OUT, name + ".3mf"), man, name)
        write_stl(os.path.join(OUT, name + ".stl"), man)
        print(f"  wrote {name}.3mf/.stl  ({man.num_tri()} tris, {man.volume():.0f} mm^3)")

    # print-oriented copies (Z up, print face on Z = 0)
    def on_bed(man, flip):
        m = man.rotate((90, 0, 0))            # Y -> Z
        if flip:
            m = m.rotate((180, 0, 0))
        return m.translate((0, 0, -m.bounding_box()[2]))
    coupon = build_bore_test(p, d)
    prints = {"JoystickBoreTest_print": on_bed(coupon, False),   # bores up, notches = size index
              "JoystickKnob_print": on_bed(knob, True),      # top down, socket up (like the coupon)
              "JoystickPanel_print": on_bed(panel, False),   # flat
              "JoystickFlap_print": on_bed(flap, True)}      # top face down, barrel on the bed
    for name, man in prints.items():
        write_3mf(os.path.join(OUT, name + ".3mf"), man, name)
        write_stl(os.path.join(OUT, name + ".stl"), man)
        bb = man.bounding_box()
        print(f"  wrote {name}.3mf/.stl  Z {bb[2]:.2f}..{bb[5]:.2f} (bed at Z 0)")
    write_stl(os.path.join(OUT, "_assembly_closed.stl"), tops["TXTop"] + panel + flap + knob + switch + board)
    write_stl(os.path.join(OUT, "_assembly_open.stl"),
              tops["TXTop"] + panel + flap_at(flap, p, d, min(open_deg, 100)) + knob + switch + board)
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
