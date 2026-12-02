# Front-panel display options for the half-rack (sunlight-readable, SPI)

Date: 2026-09-19. Research only; nothing in the hardware tree was changed.

Tags used below: **[V]** = verified on the cited page/datasheet during this research;
**[V-snip]** = the value came from a search-engine snippet of the cited page (the page
itself returned 403 to our fetcher, so the number was not seen on the page); **[U]** =
unverified (vendor claim not fetched, or my own arithmetic/inference). Prices are what
the page showed on 2026-09-19 and will drift.

## 1. The constraint that decides everything: 40 mm inside height

From `hardware/chassis/half_rack.py` [V]:

- `height=43.0` ("1U is 44.45; leave a hair"), `sheet=1.5` aluminium for base, lid, sides
  **and front panel** (`front_panel()` uses `p["sheet"]`; only the rear panel is
  `rear_sheet=3.0`). The task brief said the front sheet is 3 mm; the script says 1.5 mm.
  Either way the inside height between base and lid is `43 - 2 x 1.5 = 40 mm`.
- Display window `disp_w=41.5, disp_h=31.5`, sized for a 2.0" 240x320 IPS module in
  landscape (active area 40.8 x 30.6). The comment already records the glass heights:
  2.0" = 34.6 mm, 2.2" = 38.5 mm, 2.4" = 42.7 mm, and that 2.0" is "the largest standard
  size that fits the 40 mm inside height".

So the fit rule for everything below is: **the module's short outline dimension (the one
that stands vertical in landscape) must be <= ~38 mm** to leave ~1 mm each side inside the
40 mm cavity, and ideally its active area should be close to the existing 40.8 x 30.6
window so the panel cut does not need to change.

Consequences, before looking at any vendor:

- Every 2.4" 240x320 module in the industry shares a 42.72 mm glass width (Newhaven,
  Focus, Displaytech all list 42.72 -- see section 2). **2.4" and 2.8" are out** unless the
  base/lid flanges are relieved locally. That removes most of the "sunlight readable"
  catalogue, which is concentrated at 2.4" and up.
- The Sharp 2.7" MIP (LS027B7DH01) is 42.82 mm tall [V]. It is the best sunlight display
  in this size class and it **also does not fit** the 40 mm cavity as drawn.
- What does fit: 2.0" TFTs (34.6-35.8 mm), 2.2" (38.5-38.6 mm, marginal), the 1.8" and
  2.16" Sharp MIPs (31.0 and 35.4 mm), 1.5"/1.8" Newhaven high-bright TFTs.

## 2. Candidate table

Outline is W x H x T of the module in its native (portrait) orientation; "vertical in
landscape" is the number that must clear 40 mm.

### (a) High-brightness transmissive TFT

| Part | Size / res | Tech | Brightness | Interface / controller | Outline (mm) | Backlight | Touch | Price / source | Fit (vertical in landscape) |
|---|---|---|---|---|---|---|---|---|---|
| Newhaven **NHD-1.5-240240AF-CSXP** | 1.5" 240x240 | IPS, transmissive, normally black, anti-glare, EMI shield | **1200 cd/m2 typ** (840 min, 1800 max) at ILED=100 mA [V ds] | 3/4-wire SPI or 8-bit 8080 parallel; **ST7789VI** [V ds] | 32.52 x 35.32 x 2.25 [V product page; a search snippet said 35.52 -- drawing text not extractable, treat width as [U]]; AA 28.32 x 28.22 [V] | 3.0 V typ (2.7-3.3) at 100 mA typ, 120 mA max [V ds] | none; `-T` resistive variant exists [V] | **$10.25** Newhaven direct, "low in stock" [V] | **Fits** (32.5 or 35.5 mm). Needs a new, smaller window (28 x 28 AA). |
| Newhaven **NHD-1.8-128160EF-SSXN-F** | 1.8" 128x160 | TN, transmissive, normally white, anti-glare | **1100 cd/m2 typ** (880 min) at 100 mA [V ds] | 3/4-wire SPI only; **ILI9163V** [V ds]; 24-pin 0.5 mm FFC | 34.7 x 46.75 x 2.25; AA 29.03 x 36.04 [V product page + ds] | 3.2 V (2.8-3.4) at 100 mA, 125 mA max [V ds] | `-FT` resistive [V] | **$10.40** Newhaven direct, "low in stock" [V] | **Fits** (34.7 mm). Low resolution (128x160) and TN viewing angles. ILI9163 is *not* in `mipidsi`. |
| Newhaven **NHD-2.4-240320AF-CSXP** | 2.4" 240x320 | IPS, transmissive, normally black, EMI shield | **1200 cd/m2 typ** (1000 min) at 160 mA [V ds] | 3/4-wire SPI or 8/16-bit 8080; **ST7789VI** [V ds] | not extractable from ds drawing [U]; every other 2.4" 240x320 (rows below) is 42.72 wide, so assume ~42.7 | 3.0 V (2.7-3.4) at 160 mA, 200 mA max [V ds] | `-T` resistive, `-CTP` capacitive ($27.46 [V-snip Digi-Key]) | $13.94 Digi-Key [V-snip] | **Does not fit** (42.7 > 40). Best-value sunlight color panel if the chassis is relieved. |
| Newhaven NHD-2.4-240320CF-CSXN#-F | 2.4" 240x320 | TN, transmissive, normally white | 1000 cd/m2 typ (850 min) at 100 mA [V ds] | 8/16-bit parallel **only** [V ds] | 42.72 x 60.26 x 3.15 [V-snip TME] | 3.1 V at 100 mA [V ds] | `-FT` resistive | -- | Out (size, and no SPI). |
| Newhaven NHD-2.8-240320AF-CSXP-F | 2.8" 240x320 | IPS | 1000 cd/m2 typ (800 min) at 160 mA [V ds] | SPI or parallel; ST7789VI [V ds] | ~50 mm wide [U] | 3.1 V at 160 mA [V ds] | -FT / -FCTP | -- | Out (size). |
| Focus LCDs **E24GA-I-CW1000-N** | 2.4" 240x320 | IPS, transmissive | 1000 nits [V] | 3/4 SPI, 8-18-bit MCU, 16/18-bit RGB; **ST7789V2** [V] | 42.72 x 60.06; AA 36.72 x 48.96 [V] | n/a on page | none | **$26.92**, 6 in stock, Focus direct [V] | Out (42.72). |
| Orient Display 2.4" "sunlight readable IPS 900 nits" + CTP | 2.4" 240x320 | IPS | 900 nits [V-snip] | RGB/MCU/SPI [V-snip] | -- | -- | capacitive | orientdisplay.com returns **403** to both curl and WebFetch; nothing else verified | Out (2.4"). |
| Displaytech DT024DTFT / DT024CTFT | 2.4" 240x320 | IPS (D) / TN (C) | **220 cd/m2 typ** [V ds] -- not a high-bright part | RGB/MCU; ILI9341V [V ds] | 42.72 x 59.46 x 2.20 [V ds] | 15 mA at ~12 V (4-series LED) [V ds] | -TS resistive | Mouser/Digi-Key/SEACOMP | Out, and too dim. Listed to kill the "Displaytech high-bright 2.4" idea: none found. |
| CDTech **S020BQ01HN** | 2.0" 240x320 | IPS, transmissive | **580 nits** [V vendor page] | SPI; **ST7789P3** [V] | 34.60 x 47.80 x 2.10; AA 30.60 x 40.80 [V] | IF=80 mA, VF 2.7-3.4 V, 4 LED strings [V] | none | no price/MOQ on page [U]; Chinese ODM | **Fits** (34.6) and matches the existing window exactly. Mid-bright. |
| Kingtech "1000 nits 2.0" 240x320 IPS" | 2.0" 240x320 | IPS | 1000 nits claimed in page title only [U] | -- | -- | -- | -- | page has no spec table; "small MOQ accepted", custom house | Fits by size class [U]; treat as an RFQ, not a part. |
| Adafruit **4311** (2.0" IPS ST7789 EYESPI) | 2.0" 320x240 | IPS | not stated [U]; commodity 2.0" panels are 250-580 nits per vendor pages above | 4-wire SPI; ST7789; 3.3/5 V level-shifted breakout, microSD [V] | board 59.2 x 35.5 x 3.7 [V] | on-board | none | **$19.95** Adafruit [V] | **Fits** (35.5). Good bench/dev unit for the current window; not a sun display. |
| Riverdi SPI/QSPI range | 1.54" RVT15MDTNWC00-B 240x240 CTP $17.69; 3.5" $18.60-$28.49 [V] | IPS | not on listing [U] | SPI/QSPI | -- | -- | CTP | riverdi.com [V] | Nothing between 1.54" and 3.5" in the SPI listing; their high-brightness (500-1400 cd/m2 [V-snip]) line is RGB/LVDS/MIPI, 4.3"+. Not a fit. |
| Winstar | -- | -- | -- | -- | -- | -- | -- | winstar.com.tw returns **403** to curl and WebFetch | Not evaluated. |

### (b) Transflective TFT (backlight indoors, reflective in sun)

| Part | Size / res | Tech | Brightness / contrast | Interface / controller | Outline (mm) | Backlight | Touch | Price / source | Fit |
|---|---|---|---|---|---|---|---|---|---|
| displaymodule.com **DM-TFT20-435** | 2.0" 240x320 | **Transflective** TFT | 260 cd/m2 typ transmissive [V]; reflective contrast not stated [U] | 3/4-wire SPI, 8/9/16/18-bit MCU, 16/18-bit RGB; **ST7789** [V] | 35.8 x 52.10 x 2.65; AA 30.6 x 40.8 [V] | **6 mA typ at 3.3 V (2.5-3.6)** [V] | DM-TFT20-436 resistive, $29.90 [V] | **$24.90**, "order samples, immediate delivery", bulk 3 wk [V] | **Fits** (35.8). Same AA as the current window. |
| Ortustech **COM20T2P31ILC** | 2.0" 240x320, 199 ppi | Transflective "Blanview", normally black | **450 cd/m2 typ**, CR 800:1 [V reseller page] | CPU / RGB / **SPI**, 45-pin FPC [V]; controller not named [U] | 35.5 x 50.6 x 2.53; AA 30.6 x 40.8 [V] | 1S3P WLED, 3.0 V typ, no driver; 46 mW total typ [V] | custom option | no price; via ifan-display / Youritech resellers, not Digi-Key/Mouser [U] | **Fits** (35.5). Same AA as the window. Brightest transflective that fits. |
| Ortustech COM22H2P84ULC | 2.2" 240x320 | VA transflective, normally black | 400 cd/m2; CR 800:1 (TM), **3.5:1 (RF)** [V reseller page] | CPU 40-pin [V]; controller [U] | 38.64 x 53.72 x 4.55; AA 33.84 x 45.12 [V] | WLED 3S1P, 2.8 V, ~104 mW [V] | -- | resellers only [U] | **Marginal** (38.64 in 40; 4.55 thick). |
| Ortustech COM24H2N62XLC | 2.4" 240x320 | Transflective | 300 cd/m2; CR 400:1 TM / 8.5:1 RF [V] | parallel RGB 6-bit [V] | 42.5 x 58.5 [V] | WLED | -- | resellers | Out (size, RGB-only). |
| Newhaven, Sharp, Kyocera 2-2.7" transflective | -- | -- | -- | -- | -- | -- | -- | Newhaven's sunlight-readable list (15 parts, [V]) is all transmissive high-bright; no Kyocera/Sharp transflective part in this size was found | -- |

Note: a transflective panel's "sunlight" mode is its reflective contrast (3.5:1 to 8.5:1
above), far below a MIP's 14-25:1 -- colour is muted and the backlight still helps.

### (c) Memory-in-pixel / reflective (Sharp, JDI)

All from the Sharp/DisplayLogic line-up sheet [V] unless noted. All are 3 V SPI-style
serial (SCLK/SI/SCS + DISP + EXTCOMIN), write-only, no controller RAM needed on the host
beyond a frame buffer.

| Part | Size / res | Colour | Reflectance / CR | Outline (mm) | AA (mm) | Supply | Power | Price / source | Fit |
|---|---|---|---|---|---|---|---|---|---|
| Sharp **LS027B7DH01 / LS027B7DH01A** | 2.7" 400x240, 0.147 mm pitch | mono | **17.5 % reflective**, 0.25 % transmissive, CR 14:1 [V] | **62.8 x 42.82 x 1.64** (datasheet [V]; "A" flyer says 1.4 thick [V]) | 58.8 x 35.28 [V] | VDD/VDDA **5.0 V (4.8-5.5)**, 3 V logic; SCLK 1 MHz typ, **2 MHz max** [V ds] | 50 uW static, 175 uW at 1 Hz update [V ds] | Digi-Key $29.29 @1, 3,575 in stock [V-snip]; Octopart shows DigiKey $18.70/18.46, Avnet 18.46/17.30, Future 17.30/17.25, Arrow 17.25 (break qtys not captured) [V]; **LCSC C17247735 $16.83 @1, $15.99 @10, 793 in stock** [V]; Adafruit 4694 breakout $44.95 [V] | **Does not fit as drawn**: 42.82 > 40. Needs ~3 mm relieved from the base/lid flanges behind the panel, or a pocketed thicker front plate. |
| Azumo front-lit LS027B7DH01 (11103-06 / 12655-06 / 13290-03 families) | same glass + laminated light guide | mono | as above | 62.8 x 42.82 x 1.64 module; display stack 1.91 thick [V Azumo 2.7 V2 sheet] | 58.8 x 35.28 [V] | single LED | **front light 21 nits typ at 60 mW** [V] | Azumo direct / Digi-Key [V-snip] | Same fit problem. Solves the "no backlight at night" issue for a MIP. |
| Sharp **LS018B7DH02** | 1.8" **230x303**, 0.120 mm pitch (211 ppi) | mono, normally white | **15.5 % reflective**, 0.3 % transmissive, CR 25:1 [V] | **31.00 x 41.46 x 0.745** [V Sharp ds via Azumo] | 27.60 x 36.36 [V] | VDD/VDDA 5.0 V (4.8-5.5), 3 V serial [V ds] | 15 uW / 100 uW [V] | Digi-Key 425-LS018B7DH02-ND: **not stocked, 28-week lead** [V-snip]; Arrow lists it [V-snip]; price not seen [U]; Azumo front-lit 12616-03/-06 on Digi-Key (12616-06_A1) [V-snip] | **Fits well** in landscape (41.46 wide x 31.00 tall). Window would shrink to ~36.4 x 27.6. |
| Sharp **LS021B7DD02** | 2.16" 240x320, 0.135 mm | **64-colour** MIP, normally black | 9.0 % reflective, 1.2 % transmissive, CR 25:1, 18 % NTSC [V] | **35.4 x 48.6 x 0.91** [V] | 32.4 x 43.2 [V] | 5 V / 3.2 V, "6-bit" serial [V] | 32 uW / 45 uW at 1 Hz [V] | Digi-Key **$32.72** [V-snip] | **Fits** (35.4). Colour in sun, but half the reflectance of the mono parts. 6-bit-per-pixel format -- Rust support [U]. |
| Sharp LS013B7DH05 / LS013B7DH03 | 1.26" 144x168 / 1.28" 128x128 | mono | 14.5 % / 18 % [V] | 24.68 x 30.00 / 26.6 x 30.3 [V] | 20.88 x 24.36 / 23.04 x 23.04 [V] | 3 V | 25/35 uW, 12/50 uW [V] | Adafruit 3502 (1.3" 168x144) $24.95 [V] | Fits, but too small for a rack UI. |
| JDI **LPM027M128C** | 2.7" 400x240 | **8-colour** (RGB111) reflective MIP | "clear under direct sunlight" [U] | outline not found (data-modul spec PDF did not download) [U]; AA 58.8 x 35.28 [V Switch Science] | 58.8 x 35.28 | 3.0 V; optional backlight 2.67 V / 16 mA on a 5-pin FPC [V] | 5 uW static [V] | Switch Science module 5395, price not shown [V]; not at Digi-Key/Mouser [U] | Almost certainly the same ~42.8 mm height as the Sharp 2.7" [U] -- same fit problem. |
| Sharp LS032B7DD02 | 3.16" 336x536 | mono | 14 % [V] | 47.02 x 76.0 x 0.705 [V] | 42.67 x 68.07 [V] | 5 V | 40/250 uW | ~$24.78 @640 [V-snip] | Out (47 mm). |

### (d) OLED -- numbers, and why it loses outdoors

| Part | Size / res | Brightness | Interface | Outline | Supply | Price | Fit |
|---|---|---|---|---|---|---|---|
| Newhaven NHD-1.69-160128UGC3 | 1.69" 160x128 colour PMOLED, SEPS525 | **90 cd/m2 typ, 70 min** (50 % checkerboard); 10,000 h to half-brightness at 90 cd/m2 [V ds] | 3/4-wire SPI, 8-bit 6800/8080 [V] | not extracted [U] | 2.8 V, 180 mA typ display current [V] | -- | fits by class [U] |
| Newhaven NHD-2.7-12864WDY3 | 2.7" 128x64 yellow PMOLED, SSD1322 | **80 cd/m2 typ, 60 min** [V ds] | 3/4-wire SPI, parallel [V] | not extracted [U] | 3.3 V, 330 mA at 100 % on [V] | -- | -- |
| CMEL C0240QGLA | 2.4" 240x320 AMOLED, S6E63D6 | **200 cd/m2 typ** [V reseller] | SPI / parallel / RGB [V] | 42 x 58.6 x 2.1 [V] | 260-300 mW [V] | samples via AliExpress [V] | Out (42 mm), and 200 nits |

Why OLED washes out: direct sun is on the order of 100,000 lux and bright overcast
~10,000 lux [U, general figures]. A glossy front surface that reflects only 1 % of
100,000 lux back at the viewer is a Lambertian glare of 0.01 x 100,000 / pi ~ 320 nits
[U, computed], already 1.5-4x brighter than the 80-200 nit emitters above, so black
becomes grey and contrast collapses. Vendors' own guidance is >= 1,000 nits to be usable
in sun and 2,500-3,000 nits for direct sun [V-snip, multiple signage vendors]. A reflective
MIP inverts the problem: 17.5 % x 100,000 / pi ~ 5,600 nits of apparent white in direct
sun [U, computed from the verified reflectance], with CR 14-25:1 that does not change
with ambient. That is why the Sharp parts read better the brighter it gets, and why
nothing emissive in a 2" package competes.

## 3. Host-side notes (i.MX RT1176)

- LPSPI: "Absolute maximum frequency of operation (fop) is 30 MHz" [V, IMXRT1170CEC
  datasheet]. A 240x320 RGB565 frame is 1.23 Mbit, so ~24 full frames/s at 30 MHz with
  no overhead [U, computed] -- fine for a menu UI with partial updates.
- eLCDIF: 8/16/18/24-bit parallel RGB up to WXGA 60 Hz; LCDIFv2 adds 8-layer alpha
  blending; MIPI DSI controller with command and video modes [V, same datasheet]; 2 data
  lanes [V-snip]. None of the panels that *fit* need it -- every candidate that fits is
  SPI (ST7789/ILI9163 or Sharp serial). RGB/MIPI would only buy a 2.4"+ high-bright IPS
  which the chassis excludes anyway. Not worth the pins.
- Sharp MIP electrical: VDD/VDDA 4.8-5.5 V (the harness's 5 V rail), 3 V logic on
  SCLK/SI/SCS/DISP/EXTCOMIN, SCLK <= 2 MHz, **SCS is active-high**, EXTCOMIN needs a
  low-rate toggle (or software COM inversion) to avoid DC on the liquid crystal [V ds].
  The 16-pin harness's DC and RST lines can carry DISP and EXTCOMIN; BL becomes the
  front-light PWM if an Azumo part is used. A 400x240 frame is ~104 kbit incl. line
  headers -> ~19 full refreshes/s at 2 MHz; LS018 (303 lines x ~264 bits) ~ 25/s [U,
  computed]. Both are line-addressed, so partial updates are cheap.
- Backlights on the high-bright TFTs are 100-160 mA at ~3 V (0.3-0.5 W). From 5 V that is
  a constant-current LED driver with PWM dimming (a series resistor would burn 0.2-0.3 W).
  The transflective 2.0" parts need 6 mA (DM-TFT20-435) to ~15 mA (Ortustech, 46 mW
  total) and could be run from 3.3 V through a resistor.

## 4. Rust driver availability (crates.io API, 2026-09-19, all [V])

| Crate | Version / date | Covers |
|---|---|---|
| `mipidsi` | 0.10.0, 2026-02-17, 602k downloads | GC9107, GC9A01, ILI9225, **ILI9341**, ILI9342C, ILI9486, ILI9488, NV3007, RM67162, **ST7735**, **ST7789**, ST7796; SPI and parallel-GPIO interfaces; embedded-graphics. **ILI9163 is not in the list** (so the NHD-1.8 needs `ili9163_driver` 3.0.1, 2026-01-25, unvetted). |
| `memory-lcd-spi` | 0.0.7, 2024-01-30 | Sharp/JDI MIP, embedded-graphics; README lists as tested: **LS027B7DH01**, LS013B7DH03, LS006B7DH01, JDI **LPM027M128C** (RGB111), LPM013M126A/C, LPM009M360A. Rotation support. DISP and EXTCOMIN left to the application. LS018B7DH02 and the 64-colour LS021B7DD02 are not listed [U whether the generic path works; the LS018's 9-bit line address is the known difference]. |
| `ls013b7dh03` | 0.4.2, 2024-07-08 | single Sharp 1.28" part |
| `sharp-memory-display` | 0.3.0, 2022-11-14 | generic Sharp MIP, embedded-graphics, no_std; older |

`embedded-graphics` works with all of the above. The project already uses embedded
Rust on nRF/RP2350; the RT1176 side would use `imxrt-hal` LPSPI with `embedded-hal`
`SpiDevice`, which is what `mipidsi` and `memory-lcd-spi` take.

## 5. Ranked shortlist

1. **Ortustech COM20T2P31ILC or displaymodule.com DM-TFT20-435 (2.0" transflective,
   ST7789, SPI)** -- the only class that keeps the existing 41.5 x 31.5 window (both have
   the same 30.6 x 40.8 AA the window was cut for), fits the 40 mm cavity (35.5-35.8 mm),
   is colour, reads in sun by reflection and indoors by a 6-15 mA backlight, and drives
   with `mipidsi` today. DM-TFT20-435 is $24.90 with immediate samples; the Ortustech
   part is brighter (450 vs 260 nits) but reseller-sourced with no published price.
   Risk: neither page states reflective contrast; expect the muted 3.5-8.5:1 typical of
   transflective (the 2.2"/2.4" Ortustech siblings publish 3.5:1 and 8.5:1). Order one
   and look at it in sun before committing.
2. **Sharp LS027B7DH01A (2.7" 400x240 mono MIP)** -- the best sunlight display here by a
   wide margin (17.5 % reflectance, CR 14:1, unchanged in any light), 50-175 uW, ~$16-19
   at LCSC/Octopart distributors, in stock everywhere, tested Rust driver. It needs the
   chassis changed: 42.82 mm glass in a 40 mm cavity means relieving the base and lid
   flanges by ~1.5 mm each behind the panel (or a pocket in a 3 mm front plate). Mono
   only; at night it needs an Azumo front light (21 nits at 60 mW) or ambient light.
3. **Newhaven NHD-1.5-240240AF-CSXP (1.5" 240x240 IPS, 1200 nits)** -- the brightest
   colour panel that fits, $10.25, ST7789 (`mipidsi`), 100 mA backlight. Cost is a
   smaller UI (28 x 28 mm active) and a new square window. The 1.8" NHD-1.8-128160EF-SSXN-F
   (1100 nits, $10.40) fits too but is 128x160 TN and needs the unvetted ILI9163 crate.
4. **Sharp LS018B7DH02 (1.8" 230x303 mono MIP)** -- fits with room to spare (31.0 mm
   tall in landscape), 211 ppi, 15.5 % reflectance, CR 25:1, `memory-lcd-spi`-style
   driving. Availability is the blocker: Digi-Key shows no stock and a 28-week lead; the
   Azumo front-lit variant is the stocked form.
5. **Sharp LS021B7DD02 (2.16" 240x320 64-colour MIP)** -- colour that survives sun, fits
   (35.4 mm), $32.72 at Digi-Key, but 9 % reflectance (dimmer than mono), 6-bit pixel
   format with no known Rust support, and it is a wearable part with wearable
   longevity risk.

Not shortlisted: every 2.4"/2.8" high-bright IPS (Newhaven AF/CF, Focus E24GA, Orient
900-nit) -- excellent panels, all 42.7 mm and excluded by the cavity; all OLEDs (80-200
nits, wash out); Displaytech (no high-bright 2.4" exists, 220 nits); Riverdi/Winstar
(nothing in size, or blocked).

## 6. Recommendation per use-case

| Use-case | Pick | Why |
|---|---|---|
| Best sunlight readability | LS027B7DH01A, **if** the chassis flanges can be relieved; otherwise LS018B7DH02 | Reflective MIP is the only technology here that gets *better* in sun; 1000-nit transmissive TFTs are merely usable. |
| Best colour UI | 2.0" transflective (COM20T2P31ILC / DM-TFT20-435) | Full 240x320 colour, existing window, `mipidsi`; sun mode is reflective (muted) but readable. If colour in the sun matters more than size, NHD-1.5 at 1200 nits. |
| Cheapest acceptable | NHD-1.5-240240AF-CSXP ($10.25) for high-bright; LS027B7DH01A (~$16-19) for MIP; DM-TFT20-435 ($24.90) if the window must stay 2.0" | -- |

## 7. Trade-offs in one place

- **Mono MIP vs colour high-bright**: MIP wins on readability (any light), power
  (uW vs 0.3-0.5 W of backlight), thickness (0.75-1.6 mm) and glare (matte, no
  backlight bleed); loses on colour, night use (needs a front light: +60 mW, +cost,
  +lamination) and refresh (2 MHz serial, ~19-25 full frames/s, fine for menus, no
  video). Metering bars and level meters are perfectly readable in mono.
- **Transflective colour** is the compromise: colour indoors, readable-but-muted in sun,
  cheap backlight, and it is the only option that needs no chassis or window change.
- **Cost**: $10-33 per display for everything on the shortlist; the chassis relief for
  the 2.7" MIP is the real cost of that option.
- **Drivers**: ST7789 parts are a solved problem (`mipidsi`); Sharp 2.7" is covered by
  `memory-lcd-spi`; the 1.8" Sharp and the 64-colour Sharp would need driver work.
- **Availability**: Newhaven direct and LCSC/Digi-Key for Sharp 2.7" are strong; the
  Ortustech parts are reseller-only; Sharp 1.8" is on long lead.

## 8. Sources

Verified pages/datasheets fetched 2026-09-19:

- `hardware/chassis/half_rack.py` (panel geometry)
- Newhaven sunlight-readable list: https://newhavendisplay.com/tft-displays/sunlight-readable-displays/
- NHD-1.5 product page: https://newhavendisplay.com/1-5-inch-square-ips-tft/ ; datasheet https://newhavendisplay.com/content/specs/NHD-1.5-240240AF-CSXP.pdf
- NHD-1.8 product page: https://newhavendisplay.com/1-8-inch-sunlight-readable-spi-tft-without-touchscreen/ ; datasheet https://newhavendisplay.com/content/specs/NHD-1.8-128160EF-SSXN-F.pdf
- NHD-2.4 AF datasheet: https://newhavendisplay.com/content/specs/NHD-2.4-240320AF-CSXP.pdf ; CF: https://newhavendisplay.com/content/specs/NHD-2.4-240320CF-CSXN-F.pdf ; 2.8: https://newhavendisplay.com/content/specs/NHD-2.8-240320AF-CSXP-F.pdf
- Focus E24GA-I-CW1000-N: https://focuslcds.com/product/e24ga-i-cw1000-n/
- Displaytech DT024DTFT spec: https://www.seacomp.com/sites/default/files/datasheets/DT024DTFT-Displaytech-Spec.pdf
- CDTech S020BQ01HN: https://www.cdtech-display.com/products/2-0-st7789-ips-lcd-display-240x320-580-nits-4-wire-spi/
- Kingtech 2.0" 1000-nit page (no specs): https://www.kingtechdisplay.com/products/1000nits-high-brightness-2.0-inch-240-320-ips-tft-lcd-display.html
- Adafruit 4311: https://www.adafruit.com/product/4311 ; 4694: https://www.adafruit.com/product/4694 ; 3502: https://www.adafruit.com/product/3502
- Riverdi SPI/QSPI: https://riverdi.com/product-category/spi-qspi-displays
- DM-TFT20-435: https://www.displaymodule.com/products/2-0-inch-240x320-tft-st7789-spi-mcu-rgb-dm-tft20-435
- Ortustech COM20T2P31ILC: https://ifan-display.com/product/2-inch-transflective-tft-lcd-240x320/ ; COM22H2P84ULC: https://ifan-display.com/product/2-2-inch-transflective-lcd-240x320/ ; COM24H2N62XLC: https://www.youritech.com/products/com24h2n62xlc-ortustech-2-4-inch-tft-lcd-display-240x320-transflective-lcd-screen-for-handheld-pda.html
- Sharp LS027B7DH01 datasheet (Jun 2010): https://cdn-learn.adafruit.com/assets/assets/000/094/215/original/LS027B7DH01_Rev_Jun_2010.pdf ; LS027B7DH01A flyer: https://media.digikey.com/pdf/Data%20Sheets/Sharp%20PDFs/LS027B7DH01A_Web.pdf ; Data Modul: https://www.data-modul.com/en/products/product-finder/find-your-mip-display/ls027b7dh01a
- Sharp MIP line-up sheet (DisplayLogic): https://displaylogic.com/wp-content/uploads/2021/02/Products-Sharp.pdf
- Sharp LS018B7DH02 datasheet (Azumo mirror): https://www.azumotech.com/uploads/2020/02/LS018B7DH02.pdf ; Azumo 1.8": https://www.azumotech.com/products/1-8-monochrome-display-12616-03/
- Azumo 2.7" V2 data sheet: https://pages.azumotech.com/hubfs/Data%20Sheets/2.7%20V2%20Data%20Sheet.pdf
- JDI LPM027M128C module: https://international.switch-science.com/catalog/5395/
- LCSC LS027B7DH01A: https://www.lcsc.com/product-detail/C17247735.html ; Octopart: https://octopart.com/ls027b7dh01a-sharp-78634324
- OLED: https://newhavendisplay.com/content/specs/NHD-1.69-160128UGC3.pdf ; https://newhavendisplay.com/content/specs/NHD-2.7-12864WDY3.pdf ; https://www.panoxdisplay.com/amoled/2-4-cmel-amoled-240x320.html
- i.MX RT1170 datasheet: https://www.nxp.com/docs/en/data-sheet/IMXRT1170CEC.pdf
- crates.io API: mipidsi, memory-lcd-spi, ls013b7dh03, sharp-memory-display, ili9163_driver; mipidsi README https://raw.githubusercontent.com/almindor/mipidsi/master/README.md ; memory-lcd-spi README https://raw.githubusercontent.com/andelf/memory-lcd-spi/master/README.md

Snippet-only (page blocked, value seen in search results): Digi-Key LS027B7DH01A
(https://www.digikey.com/en/products/detail/sharp-microelectronics/LS027B7DH01A/5054067),
Digi-Key LS018B7DH02 (.../LS018B7DH02/25953409), Digi-Key LS021B7DD02, Digi-Key
NHD-2.4-240320AF-CSXP (.../22204988), TME NHD-2.4-240320CF-CSXN#-F, Orient Display 2.4"
900-nit, Riverdi 500-1400 cd/m2 line, NXP MIPI DSI 2-lane, LS032B7DD02 price.

Blocked (403) to both curl and WebFetch: orientdisplay.com, focuslcds.com category
pages (the product page above did load), winstar.com.tw, digikey.com, mouser.com
(returns a bot-check page), buydisplay.com, tme.com. sharpsde.com model pages 404.
