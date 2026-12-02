# SPDX-License-Identifier: AGPL-3.0-or-later
"""Channel-plan engine, Python port of core/chanplan.

The Rust crate is the reference; the shared vectors in ``core/chanplan/vectors/`` are the
contract.  Standard library only.
"""

from .device import (
    BUILTIN,
    FG23_2G1M,
    FG23_2G2M,
    FG23_4G1M,
    FG23_4G1N,
    FG23_4G2M,
    OSRF_EDGE_MARGIN,
    OSRF_GUARDS,
    OSRF_MIN_EDGE,
    OSRF_RASTER,
    SI4463_DUAL_GAPLESS,
    SI4463_NARROW,
    WIRELESS_MIC,
    WMAS,
    Device,
    Guards,
    Spectrum,
    builtin_by_name,
)
from .imd import (
    DEFAULT_OPTIONS,
    KIND_LABEL,
    KINDS,
    OCCUPIED,
    POINT,
    SKIRT,
    Carrier,
    Options,
    Term,
    View,
    Worst,
    assess,
    guard_for,
    margin_floor,
    walk,
)
from .region import (
    CONDUCTED,
    EIRP,
    REGIONS,
    US_PART15,
    US_PART15_HAWAII,
    US_PART74,
    US_PART74_PART15,
    Env,
    MicRule,
    Placement,
    Refusal,
    Region,
    Segment,
    WmasRule,
    place,
    region_by_name,
)
from .search import (
    MAX_SET,
    Found,
    Limits,
    Problem,
    Window,
    assess_set,
    best_set,
    candidates,
    spacing_bound,
    tv_windows,
)
from .plan import (
    SETTINGS,
    FwTable,
    Group,
    PerN,
    ProfilePlan,
    Settings,
    firmware_table,
    plan_firmware_table,
    plan_profile,
)
from .span import HZ_MAX, HZ_MIN, KHZ, MHZ, Hz, Span
from .spur import (
    COMPUTED,
    EXCLUDE,
    FLAG,
    MEASURED,
    OFF,
    Clock,
    HwSet,
    Line,
    Platform,
    Spur,
    flagged,
    parse_lines,
    spurs,
)
from .spur import margin as spur_margin
from .hardware import (
    FG23_CARD,
    PICO2_BENCH,
    PICO2_PACK,
    PICO2_RACK,
    PLATFORMS,
    PRODUCT,
    RT1176_RACK,
    SETS,
    SI4463_MODULE,
    TEENSY41_PACK,
    TEENSY41_RACK,
    TEENSY_BENCH,
    VISIONCB_BENCH,
    VISIONCB_RACK,
    platform_by_name,
    set_by_name,
)
from .tables import (
    FLOOR_KHZ,
    Conflict,
    Label,
    PairAdvice,
    ProfileTable,
    TableGroup,
    above_floor,
    key_hash,
    label_of,
    low_edge_khz,
    selection_from_words,
    selection_words,
)

__all__ = [name for name in dir() if not name.startswith("_")]
