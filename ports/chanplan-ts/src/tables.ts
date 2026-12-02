// SPDX-License-Identifier: AGPL-3.0-or-later
// Lookups on the host-generated firmware tables (core/chanplan_tables): pair advice for a rack's
// two radios, display labels, the stored-pick words and the 470 MHz floor.
//
// Lookups only.  Nothing here chooses a channel: the operator picks each radio's group and
// channel, the same channel on both radios is a warning, and an incompatible pair is a warning
// to show, never a reason to retune or refuse.  A label
// names a frequency for display only.

/** Nothing transmits below 470.000 MHz, edges included (Jacob, 2026-10-14). */
export const FLOOR_KHZ = 470_000;

/** The lower edge of a carrier of `occupiedKhz` centred on `centerKhz` (u32, saturating). */
export function lowEdgeKhz(centerKhz: number, occupiedKhz: number): number {
  return Math.max(centerKhz - Math.ceil(occupiedKhz / 2), 0);
}

/** Whether the whole carrier sits at or above `FLOOR_KHZ`. */
export function aboveFloor(centerKhz: number, occupiedKhz: number): boolean {
  return lowEdgeKhz(centerKhz, occupiedKhz) >= FLOOR_KHZ;
}

/** `band`: spread over the whole planning span; `compact`: packed into a few TV channels. */
export type TableGroupKind = "band" | "compact";

/** One group of a firmware table: channels that can all run at once. */
export interface TableGroup {
  /** `G1`, `G2`, ... (spread), then `C1`, `C2`, ... (compact). */
  readonly name: string;
  readonly kind: TableGroupKind;
  /** TV channels the group's carriers sit in (empty for a non-channelised segment). */
  readonly tvChannels: readonly number[];
  /** Channel centres, ascending, kHz. */
  readonly channelsKhz: readonly number[];
}

/** Two channels two radios of one rack should not run together. */
export interface Conflict {
  /** Indices into `channelsKhz`, `a < b`. */
  readonly a: number;
  readonly b: number;
  /** The pair's worst margin in kHz (negative). */
  readonly marginKhz: number;
}

/** Advice for two radios of one rack on two channels of the same profile. */
export type PairAdvice =
  | { readonly kind: "SameChannel" }
  | { readonly kind: "Compatible" }
  | { readonly kind: "Incompatible"; readonly marginKhz: number }
  | { readonly kind: "NotInTable" };

/** One radio profile's tables in one region (`channel_plans/<set>/<region>/<profile>.toml`). */
export interface ProfileTable {
  readonly region: string;
  readonly profile: string;
  readonly radioProfile: string;
  readonly occupiedKhz: number;
  readonly provisional: boolean;
  /** Every channel the groups use, ascending, kHz. */
  readonly channelsKhz: readonly number[];
  readonly groups: readonly TableGroup[];
  /** Sorted by `(a, b)`. */
  readonly incompatible: readonly Conflict[];
}

function bsearch(v: readonly number[], x: number): number | null {
  let lo = 0;
  let hi = v.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    const m = v[mid]!;
    if (m === x) return mid;
    if (m < x) lo = mid + 1;
    else hi = mid;
  }
  return null;
}

/** Index of a channel in `t.channelsKhz`. */
export function channelIndex(t: ProfileTable, khz: number): number | null {
  return bsearch(t.channelsKhz, khz);
}

/** The group named `name`. */
export function groupByName(t: ProfileTable, name: string): TableGroup | undefined {
  return t.groups.find((g) => g.name === name);
}

/** Advice for one radio on `aKhz` and the other on `bKhz` (order does not matter). */
export function pairAdvice(t: ProfileTable, aKhz: number, bKhz: number): PairAdvice {
  if (aKhz === bKhz) return { kind: "SameChannel" };
  const a = channelIndex(t, aKhz);
  const b = channelIndex(t, bKhz);
  if (a === null || b === null) return { kind: "NotInTable" };
  const ka = Math.min(a, b);
  const kb = Math.max(a, b);
  let lo = 0;
  let hi = t.incompatible.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    const c = t.incompatible[mid]!;
    if (c.a === ka && c.b === kb) return { kind: "Incompatible", marginKhz: c.marginKhz };
    if (c.a < ka || (c.a === ka && c.b < kb)) lo = mid + 1;
    else hi = mid;
  }
  return { kind: "Compatible" };
}

/** A channel's name on a screen: group and 1-based channel number. */
export interface Label {
  readonly group: string;
  readonly number: number;
}

/** `G1 ch1`. */
export function labelText(l: Label): string {
  return `${l.group} ch${l.number}`;
}

/**
 * The name of `khz` in `t`, for display only: the first group (table order: TV-channel groups
 * first) that has the frequency.  `null` for a frequency the table does not have.
 */
export function labelOf(t: ProfileTable, khz: number): Label | null {
  for (const g of t.groups) {
    const i = g.channelsKhz.indexOf(khz);
    if (i >= 0) return { group: g.name, number: i + 1 };
  }
  return null;
}

/** FNV-1a (32-bit) over `region/profile/group`: the first stored word of a pick. */
export function keyHash(region: string, profile: string, group: string): number {
  let h = 0x811c9dc5;
  for (const x of new TextEncoder().encode(`${region}/${profile}/${group}`)) {
    h ^= x;
    h = Math.imul(h, 0x0100_0193) >>> 0;
  }
  return h >>> 0;
}

/**
 * What the firmware stores for an operator's pick: `[keyHash, channel kHz]` (core/chanplan_tables
 * `Selection::to_words`).  `null` when the group or channel index does not exist.
 */
export function selectionWords(
  t: ProfileTable,
  group: string,
  channel: number,
): [number, number] | null {
  const g = groupByName(t, group);
  const khz = g?.channelsKhz[channel];
  if (g === undefined || khz === undefined) return null;
  return [keyHash(t.region, t.profile, g.name), khz];
}

/**
 * The pick stored as `words`, if `tables` still have it: `[table, group, channel]` indices.
 * Never a neighbour: a frequency the group no longer has does not resolve.
 */
export function selectionFromWords(
  tables: readonly ProfileTable[],
  words: readonly [number, number],
): [number, number, number] | null {
  for (let ti = 0; ti < tables.length; ti++) {
    const t = tables[ti]!;
    for (let gi = 0; gi < t.groups.length; gi++) {
      const g = t.groups[gi]!;
      if (keyHash(t.region, t.profile, g.name) !== words[0]) continue;
      const ci = g.channelsKhz.indexOf(words[1]);
      return ci < 0 ? null : [ti, gi, ci];
    }
  }
  return null;
}
