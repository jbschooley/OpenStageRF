# SPDX-License-Identifier: AGPL-3.0-or-later
"""Lookups on the host-generated firmware tables (core/chanplan_tables): pair advice for a
rack's two radios, display labels, the stored-pick words and the 470 MHz floor.

Lookups only.  Nothing here chooses a channel: the operator picks each radio's group and
channel, the same channel on both radios is a warning, and an incompatible pair is a warning to
show, never a reason to retune or refuse.  A label names a
frequency for display only.
"""

from __future__ import annotations

import bisect
from dataclasses import dataclass
from typing import Optional, Sequence

FLOOR_KHZ = 470_000
"""Nothing transmits below 470.000 MHz, edges included (Jacob, 2026-10-14)."""


def low_edge_khz(center_khz: int, occupied_khz: int) -> int:
    """The lower edge of a carrier of ``occupied_khz`` centred on ``center_khz`` (u32,
    saturating)."""
    return max(center_khz - (occupied_khz + 1) // 2, 0)


def above_floor(center_khz: int, occupied_khz: int) -> bool:
    """Whether the whole carrier sits at or above ``FLOOR_KHZ``."""
    return low_edge_khz(center_khz, occupied_khz) >= FLOOR_KHZ


@dataclass(frozen=True, slots=True)
class TableGroup:
    name: str
    """``G1``, ``G2``, ... (spread), then ``C1``, ``C2``, ... (compact)."""
    kind: str
    """``band``: spread over the whole planning span; ``compact``: packed into a few TV
    channels."""
    tv_channels: tuple[int, ...]
    channels_khz: tuple[int, ...]
    """Channel centres, ascending, kHz."""


@dataclass(frozen=True, slots=True)
class Conflict:
    a: int
    """Indices into ``channels_khz``, ``a < b``."""
    b: int
    margin_khz: int
    """The pair's worst margin in kHz (negative)."""


@dataclass(frozen=True, slots=True)
class PairAdvice:
    """``SameChannel`` (allowed, with a warning), ``Compatible``, ``Incompatible`` (warn, with
    ``margin_khz``) or ``NotInTable`` (a hand-entered frequency: not checked)."""

    kind: str
    margin_khz: Optional[int] = None


@dataclass(frozen=True, slots=True)
class Label:
    """A channel's name on a screen: group and 1-based channel number."""

    group: str
    number: int

    def __str__(self) -> str:
        return f"{self.group} ch{self.number}"


@dataclass(frozen=True, slots=True)
class ProfileTable:
    """One radio profile's tables in one region (``channel_plans/<set>/<region>/<profile>.toml``)."""

    region: str
    profile: str
    radio_profile: str
    occupied_khz: int
    provisional: bool
    channels_khz: tuple[int, ...]
    """Every channel the groups use, ascending, kHz."""
    groups: tuple[TableGroup, ...]
    incompatible: tuple[Conflict, ...]
    """Sorted by ``(a, b)``."""

    def channel_index(self, khz: int) -> Optional[int]:
        i = bisect.bisect_left(self.channels_khz, khz)
        return i if i < len(self.channels_khz) and self.channels_khz[i] == khz else None

    def group(self, name: str) -> Optional[TableGroup]:
        return next((g for g in self.groups if g.name == name), None)

    def pair(self, a_khz: int, b_khz: int) -> PairAdvice:
        """Advice for one radio on ``a_khz`` and the other on ``b_khz`` (order does not
        matter)."""
        if a_khz == b_khz:
            return PairAdvice("SameChannel")
        a, b = self.channel_index(a_khz), self.channel_index(b_khz)
        if a is None or b is None:
            return PairAdvice("NotInTable")
        key = (min(a, b), max(a, b))
        keys = [(c.a, c.b) for c in self.incompatible]
        i = bisect.bisect_left(keys, key)
        if i < len(keys) and keys[i] == key:
            return PairAdvice("Incompatible", self.incompatible[i].margin_khz)
        return PairAdvice("Compatible")


def label_of(table: ProfileTable, khz: int) -> Optional[Label]:
    """The name of ``khz`` in ``table``, for display only: the first group (table order:
    TV-channel groups first) that has the frequency."""
    for g in table.groups:
        if khz in g.channels_khz:
            return Label(g.name, g.channels_khz.index(khz) + 1)
    return None


def key_hash(region: str, profile: str, group: str) -> int:
    """FNV-1a (32-bit) over ``region/profile/group``: the first stored word of a pick."""
    h = 0x811C9DC5
    for x in f"{region}/{profile}/{group}".encode():
        h ^= x
        h = (h * 0x01000193) & 0xFFFFFFFF
    return h


def selection_words(table: ProfileTable, group: str, channel: int) -> Optional[tuple[int, int]]:
    """What the firmware stores for an operator's pick: ``(key_hash, channel kHz)``
    (core/chanplan_tables ``Selection::to_words``)."""
    g = table.group(group)
    if g is None or not 0 <= channel < len(g.channels_khz):
        return None
    return key_hash(table.region, table.profile, g.name), g.channels_khz[channel]


def selection_from_words(
    tables: Sequence[ProfileTable], words: tuple[int, int]
) -> Optional[tuple[int, int, int]]:
    """The pick stored as ``words``, if ``tables`` still have it: ``(table, group, channel)``
    indices.  Never a neighbour: a frequency the group no longer has does not resolve."""
    for ti, t in enumerate(tables):
        for gi, g in enumerate(t.groups):
            if key_hash(t.region, t.profile, g.name) != words[0]:
                continue
            if words[1] not in g.channels_khz:
                return None
            return ti, gi, g.channels_khz.index(words[1])
    return None
