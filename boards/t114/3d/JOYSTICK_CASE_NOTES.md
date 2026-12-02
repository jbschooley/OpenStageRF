# Wio-style stick knob in a well, with a flush flip lid, for the T114 case

Design for the 5-way nav switch (SW1, K1-5202UA-01) that sits under the old
top flap. Built by `joystick_module.py` on top of the exported `TXTop.3mf` /
`RXTop.3mf`; outputs are in `joystick/`. All coordinates are in the frame
those 3MF files use (X along the case, Y up, Z across; top face at Y 22.3).

## Concept

```
   case top face Y 22.3      flush flap, 1.5 thick         barrel hinge Ø3 on
 ═══════════╗  ┌───────────────────────────────────────┐  the case-edge (-Z)
   plate    ║  │                                    (O)│  side, pins into the
 ───────────╢  └───────────────────────────────────────┘  well's X end walls
   ledge ──>╢                    ╭──╮  knob top Y 20.3
            ║                    │  │  Ø5 neck, Ø4 R0.5 top (Wio cap)
   well     ║                    │  │
   5.1 deep ║  ╔════════════════╡  ╞═══════════════╗  panel insert Y 16.2..17.2
            ║  ║ lip            ├──┤   Ø7.0 hole   ║      Ø9 flange under it
   tower    ╚══╝                │  │               ╚══  tower bottom Y 15.2
   walls                        │  │  Ø7 hidden body
                               ═╧══╧═  Ø3 stem of SW1, stem top Y 8.6
                              ┌──────┐ K1-5202UA-01 on the IoBoard (top Y 3.6)
```

* **Well ("tower")**: a 15.8 x 14.9 mm opening in the top face with 1.2 mm
  walls hanging 5.6 mm under the plate. It is part of the top and prints
  face down with everything else: walls are vertical, the 0.5 mm lid ledge
  and the 0.8 mm panel lip are tiny overhangs, the hinge holes are
  horizontal. No separate frame, nothing above the top face.
* **Panel** insert, 1.0 thick, drops into the well and sits on the lip at the
  bottom. It carries the Ø7.0 knob hole, which is the tilt gate: 5.3° of free
  tilt in every direction (checked). Four snap nubs on the well's X walls,
  0.45 mm proud with a ramp on top, sit 0.05 mm above the panel and hold it
  down (0.3 mm engagement each side); the panel's top edges are chamfered
  0.2 to ride over them.
* **Knob**: exactly the Wio Tracker L1 Pro cap where you can see it, Ø5 neck,
  Ø4 top with R0.5, standing 3.1 mm proud of the panel, 2.0 mm below the
  case top. Under the panel: a Ø9 flange (Wio: Ø10) that keeps it in, then
  a hidden Ø7 body down to the switch, whose bottom face sits on the
  switch's Ø3 collar. The keystroke measured on the board is a 1.8 x 1.8
  square post with sharp corners, 2.2 tall, so the socket is a sharp
  square, sides parallel to the case axes, the full 2.2 deep, 1.9 mm as
  modelled (a 2.0 socket printed 2.0..2.1 and was loose, 1.8 and 1.85 just
  did not go on; a rounded-corner socket bound on the post's corners). 13.7 mm tall in total. The flange
  has 45° cones top and bottom so the knob prints top-down with the socket
  facing up, exactly like the coupon. `JoystickBoreTest_print` is a strip of six short caps
  with 2.0, 2.1, 2.2, 2.3, 2.4 and 2.5 mm square sockets (one to six
  notches on top) to find the fit on the real switch first.
* **Flap**: flush lid, 1.5 thick, same outline as the opening minus 0.15.
  Ø3 barrel along its −Z edge (the long side nearest the case edge) with
  the top of the barrel flush with the top face, Ø2.0 x 1.0 printed pins
  on the barrel ends in Ø1.9 holes in the well's X end walls (holes print
  true here, horizontal pins print ~0.15 thin; Ø1.6 pins in Ø1.55 holes
  snapped in but pulled out too easily). The entry grooves to those holes
  are angled: they come up to the top face 1.3 mm toward the well (+Z) of
  the axis, 1.6 wide so the pins have to snap through 0.4 mm as modelled,
  about 0.25 as printed. A closed lid therefore cannot lift out (its free edge is
  already against the +Z wall), while a lid standing open snaps in or out
  along the groove. A filament axle was tried in between and the lid
  would not close fully with it. The free edge (+Z, the
  side with the DBG header under the plate) rests on the ledge and has a
  Ø7 finger scallop. It rests on 0.5 mm ledges under the plate along the
  free edge and both end walls. 0.35 mm nibs on its X end faces drop into
  0.5 mm dimples in the well walls to hold it closed. A 0.8 mm chamfer on the rim behind the
  hinge lets it open to 95°, leaning toward the case edge, where it stays.
  The hinge cannot go on the +Z side: the DBG header is under that wall.
* With the lid open the knob has 3.1 mm to the −X wall (the T114 sits right
  behind it), 7.7 mm to the +X wall, 4.6 mm to the free-edge wall and
  2.1 mm to the standing lid on the case-edge side. The three sides away
  from the hinge are clear for a fingertip; the well is 5 mm deep, so it
  works like the Wio's knob.
* The old flap is gone entirely: the slot through the plate is filled, the
  two pin-seat blocks that hung under the plate at X 28.8..31.8 are cut
  away, and the two grooves that ran the full slot length under the plate
  (the Ø1.7 pivot bore at X 30.3 and the sloped hinge relief at X 32..33)
  are filled. Same feature on both tops; `isRx`
  does not touch it.

## Where things are

| item | case frame | how it was found |
|---|---|---|
| IoBoard (70 x 23) | X -32.5..37.5, Z -8.9..14.1, top face Y 3.6 | rests on the 1.8 mm pads (`UnderIoBoard - 0.2`), 1.6 thick; TRS end against the -X wall |
| SW1 centre | X 25.3, Z -2.55 | EasyEDA: 57.8 mm from the TRS edge, 6.35 mm from the MIDI_I edge (the edge with the TRS hole) |
| SW1 stem top / collar top | Y 8.8 / 6.6 | measured on the board: sleeve + Ø3.0 collar to 3.0, then a 1.8 x 1.8 square post, sharp corners, 2.2 tall (datasheet says 1.9 R0.5 x 1.9) |
| SW1 tilt directions | along case X and Z | datasheet: directions are the body diagonals; PCB has it at -45° |
| DBG header | X 22.7..27.8, Z 6.2..11.3, top <= Y 14.6 | 2x3 at board (57.7, 17.65); tower stops at Z 5.8 |
| T114 | X <= 18.0 | tower stops at X 18.5 |
| top plate | Y 20.8..22.3 | mesh |
| rib under the plate | X 19..20.5, down to Y 15.8 | T114 end stop; the well cuts through it for Z < 5.8 |
| well opening | X 19.7..35.5, Z -10.3..4.6, corner R1 | chosen |
| tower outer | X 18.5..36.7, Z -11.5..5.8, Y 15.2..20.8 | -Z face merges with the case wall |
| lid ledges | 0.6 wide, Y 20.3..20.8, along the +Z edge and both X walls (Z > -6.85) | lid rests on three sides |
| panel lip | 0.8 in from the walls, Y 15.2..16.2 | |
| panel nubs | on the X walls at Z -7.55 and 1.45, underside Y 17.25, 1.5 long | ramp to Y 18.0 |
| panel | X 19.85..35.35, Z -10.15..4.45, Y 16.2..17.2 | |
| knob | bottom Y 6.6 (on the collar), flange edge Y 13.2..13.5, neck from 15.5, top Y 20.3 | |
| hinge axis | along X at Z -8.35, Y 20.8 | barrel Ø3 tangent to the top face |
| pin holes | X 18.7..19.75 and 35.45..36.5, Ø1.9 | angled grooves 1.6 wide above them |
| flap | X 19.85..35.35, Z -10.15..4.45 | nibs at Z 1.8, dimples at Y 21.0..21.5 |
| Wio cap (reference) | Ø10 x 1.5 flange, Ø5 stem 4.7 tall, Ø4 top R0.5 | Seeed `L1pro 3D Enclosure.zip`, `1-k-cap-D4mm.stp` |

Board-top height is the one number with real uncertainty: the pads are at
Y 1.8 and Fusion's nominal is 2.0 (`UnderIoBoard`), so the board top is
3.4..3.6. The knob has 0.5 mm to the closed lid and 0.5 mm flange-to-tower
room, plus 1.7 mm of stem engagement, so ±0.2 is absorbed. `board_top_y`
in the script if needed.

## Reproducing it in Fusion

Suggested user parameters (mm):

| parameter | value | note |
|---|---|---|
| `SwFromTrsEdge` / `SwFromMidiInEdge` | 57.8 / 6.35 | switch position on the IoBoard |
| `SwStemTop` | UnderIoBoard + IoBoardHeight + 5.2 | keystroke is a 1.8 sharp square, 2.2 tall; socket 1.9 square, 2.2 deep |
| `WellX0` / `WellX1` / `WellZ0` / `WellZ1` | 19.7 / 35.5 / -10.3 / 4.6 | opening, R1 corners |
| `TowerWall` / `TowerDepth` | 1.2 / 5.6 | below the plate underside |
| `LidLedgeW` / `LidLedgeT` | 0.6 / 0.5 | free edge and both end walls, clear of the barrel |
| `PanelLipW` / `PanelLipT` / `PanelT` | 0.8 / 1.0 / 1.0 | |
| `PanelNubH` / `PanelNubW` / `PanelNubRamp` | 0.45 / 1.5 / 0.5 | four, on the X walls, underside at panel top + 0.05 |
| `PanelHoleDmtr` | 7.0 | tilt gate |
| `KnobBodyDmtr` / `KnobFlangeDmtr` / `KnobFlangeT` | 7 / 9 / 1.5 | |
| `KnobNeckDmtr` / `KnobTopDmtr` / `KnobTopR` | 5 / 4 / 0.5 | Wio cap |
| `KnobTop` | CaseHeight - WallWidth - 0.5 | 0.5 under the closed lid |
| `FlangeTop` | TowerBottom - 0.5 | |
| `FlapClear` / `FlapT` | 0.15 / 1.5 | flush |
| `BarrelDmtr` | 3.0 | axis = top face - 1.5, at WellZ0 + 0.15 + 1.5 |
| `HingeRelief` | 0.8 | 45° chamfer on the rim behind the hinge |
| `PinDmtr` / `PinLen` / `PinHoleDmtr` / `GrooveW` | 2.0 / 1.0 / 1.9 / 1.6 | |
| `ScallopR` | 3.5 | free edge |
| `Nib` / `NibSlot` / `NibDimple` | 0.35 / 0.25 / 0.5 | |

Top body: delete the flap features; sketch the opening on the top face and
cut through; extrude the tower outline (opening offset 1.2) down 5.6 from
the underside; cut the cavity (opening outline) from the underside down to
the lip, leaving the ledge strip on the −X side; cut the lip opening
(offset 0.8) through the bottom; two Ø1.8 holes along Z at the hinge axis
with 1.5 wide grooves up to the top face; nib slots and dimples in the Z
walls. Panel, knob and flap are separate components; the knob is a single
revolve.

## Printing and assembly

* Tops: as before, top face down. Nothing needs support.
* `JoystickKnob_print`: top-down, Ø4 tip on the bed, socket facing up.
  Brim (the tip is small). Printing it the other way up puts the socket
  mouth in the first layer, which prints tighter than the coupon did.
* `JoystickPanel_print`: flat.
* `JoystickFlap_print`: top face down; the barrel lies on the bed, pins and
  nibs are horizontal. Check the pins are round after printing.
* Assembly: push the knob onto the switch stem until it bottoms. Fit the top
  (the flange passes inside the tower). Drop the panel into the well and
  press it onto the lip: put one long edge under the two nubs on that
  side first, then press the other edge down past its nubs until it clicks
  onto the lip. To get it out again, lift one edge with a pin through the
  knob hole. Hold the flap standing up (about 90°, free edge in the air),
  set its pins into the two angled grooves just inboard of the case-edge
  side of the well, and push it down and toward the case edge until the
  pins snap into the holes. Close it. To remove: open fully, pull up and
  toward the middle of the case.

## Things to test-fit (not verified here)

1. **Tilt gate**: 5.3° free tilt before the neck touches the Ø7 panel hole.
   If the switch does not click before that, open `panel_hole_d` by 0.5 and
   reprint the panel only. If it clicks much earlier and you want the Wio's
   tight look, close it toward 6.0 (about 2.7°).
2. **Stem fit**: `bore_clear` = 0.1 (socket 1.9 on the 1.8 post; 2.0
   printed 2.0..2.1 and was loose, 1.85 just did not go on). The coupon
   `JoystickBoreTest_print` has sharp-square sockets 1.86, 1.88, 1.90,
   1.92, 1.94, 1.96 (one to six notches), 2.2 deep: the answer is in
   there. Re-run it if the printer or filament changes.
3. **Pin fit**: Ø1.9 holes on Ø2.0 pins, 0.4 mm snap in the grooves. If
   the pins will not snap in, open `groove_w` to 1.7; if the lid still
   pulls out too easily, close it to 1.5.
4. **Board top height** (see above).
5. The 3MF tops are the 14 June exports. If the Fusion design changed since
   then in that area, rebuild the top features in Fusion from the tables
   above rather than printing `joystick/*Top_joystick.3mf`.

## Files

* `joystick_module.py` — parametric build + checks (`--check` runs only the
  checks). Needs `numpy` and `manifold3d`.
* `joystick/TXTop_joystick.*`, `joystick/RXTop_joystick.*` — modified tops.
* `joystick/JoystickKnob.*`, `JoystickPanel.*`, `JoystickFlap.*` — parts in
  the case frame (Y up, in place).
* `joystick/*_print.*` — the same parts laid on the bed (Z up). Slice these.
* `joystick/JoystickBoreTest_print.*` — bore-size coupon for the switch stem.
* `joystick/_assembly_closed.stl`, `_assembly_open.stl` — everything together
  for viewing, with stand-in switch, board, DBG header and T114 envelope.
* `joystick/check_*.png` — renders used to eyeball the result.
