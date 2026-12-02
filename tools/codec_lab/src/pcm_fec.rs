// SPDX-License-Identifier: AGPL-3.0-or-later
//! `codec-lab pcm-fec`: the protection study behind the `pcm` link mode
//! (`docs/link/pcm_mode.md`).  One stereo mix of 16-bit PCM, 16 samples a channel per 333 µs
//! block, on the provisional 2 Mb/s block (632 payload bits less the descriptor 8, the tag 8,
//! the in-band control bit: 615, of which 512 are PCM and 103 spare).  Each candidate scheme
//! puts the top `k` bits of every sample, with the descriptor and tag, under one or more BCH
//! codewords (`osrf_fec::WideBch`), places them on air (bit-interleaved across codewords or
//! not; protected bits spread among the unprotected ones or not), runs a channel (independent
//! errors, Gilbert–Elliott bursts), and decodes as the transport would: every codeword
//! corrected in turn (shared descriptor/tag bits written back, as `osrf_audio` does for mixes),
//! the keyed tag checked when every codeword decoded (modelled: a wrong protected bit passes
//! it 1 time in 256), the one-block re-arm after a failed check, and either the whole block
//! concealed when any codeword fails, or (`partial`) only the samples whose top bits a failed
//! codeword carries, filled from their neighbours in the block by the transport's own
//! `osrf_audio::conceal_samples`.  Unprotected low bits pass through.
//!
//! Metrics per scheme and BER: segSNR (as `report`), whole blocks concealed, codeword failures
//! and samples interpolated per second, played samples with a wrong protected bit per second
//! (undetected MSB-region errors), the bit-error noise of played samples (dBFS), and host
//! decode time per block.

use super::*;
use osrf_audio::plc::{Plc, Style};
use osrf_fec::{flip_bit, get_bit, set_bit, WideBch, WideTables, WIDE_T_MAX};
use std::time::Instant;

/// Payload bits a block offers the plan (79 bytes less the in-band control bit).
pub const PAYLOAD_BITS: usize = 632 - 1;
/// Descriptor + tag, inside every codeword.
const SHARED: usize = 16;
const SAMPLES: usize = 16;
/// Spare after desc, tag, control and 512 PCM bits.
pub const SPARE: usize = PAYLOAD_BITS - SHARED - 2 * SAMPLES * 16;

#[derive(Clone, Debug)]
pub struct Scheme {
    pub name: String,
    pub k: u32,
    pub codes: Vec<(u8, u8)>,
    /// Codewords bit-interleaved on air (else one after the other).
    pub interleave: bool,
    /// Protected bits spread evenly among the unprotected ones (else all first).
    pub spread: bool,
    /// Play a block some codewords of which failed, concealing only their samples.
    pub partial: bool,
    /// Spend the spare bits the BCH parity leaves on detection parity inside the codewords
    /// (codeword j's check c over its data bits i with i mod p_j = c), checked after the
    /// correction: a miscorrection passes it 1 time in 2^p_j.
    pub det: bool,
    /// How the bits are ordered on air.
    pub order: Order,
}

/// Air order.  `Mixed` is the generic one (`interleave`, `spread`); the others are the
/// concrete two-codeword layouts a transport can build, the descriptor first and the tag last:
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    Mixed,
    /// Codeword j = the samples with index parity j: [even samples, each L then R, all 16 bits]
    /// [det0][parity0][odd samples][det1][parity1].  Each codeword's bits are contiguous.
    HalfSplit,
    /// Samples in time order (each L then R, 16 bits), codewords by index parity, then
    /// [det0][parity0][det1][parity1]: a group's bits whole as early as possible.
    GroupMajor,
    /// Codeword j = samples [8j, 8j + 8): [samples 0-7][det0][parity0][samples 8-15][det1][parity1].
    TimeHalves,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Channel {
    Random,
    /// Gilbert–Elliott: bursts of mean length `L` bits, half the bits in a burst flipped.
    Burst(u32),
}

impl Channel {
    pub fn name(&self) -> String {
        match self {
            Channel::Random => "random".into(),
            Channel::Burst(l) => format!("burst{l}"),
        }
    }
}

/// Where everything sits: for each codeword its bit positions on air (data then parity), and
/// for each (channel, sample) the air position of each of its 16 bits (MSB first) and the
/// codeword carrying its top bits.
struct Layout {
    codes: Vec<WideBch>,
    cw_pos: Vec<Vec<u16>>,
    /// [ch][sample][bit 0 = MSB] → air position.
    sample_pos: [[[u16; 16]; SAMPLES]; 2],
    /// [sample] → codeword (both channels of a sample share it).
    sample_cw: [usize; SAMPLES],
    k: usize,
    /// Detection parity bits of each codeword (at the end of its data).
    det: Vec<usize>,
}

/// Detection parity of a codeword's first `len` data bits into `p` checks.
fn det_parity(scratch: &[u8], len: usize, p: usize) -> u32 {
    let mut v = 0u32;
    for i in 0..len {
        if get_bit(scratch, i) {
            v ^= 1 << (i % p);
        }
    }
    v
}

fn layout(s: &Scheme) -> Option<Layout> {
    let c = s.codes.len();
    let k = s.k as usize;
    let sample_cw: [usize; SAMPLES] = match s.order {
        Order::TimeHalves => core::array::from_fn(|i| i * c / SAMPLES),
        _ => core::array::from_fn(|i| i % c),
    };
    // codeword j's own data: desc/tag shared, then its samples' top bits (sample-major, L then R)
    let mut own: Vec<Vec<(usize, usize, usize)>> = vec![Vec::new(); c]; // (ch, sample, bit)
    for smp in 0..SAMPLES {
        for ch in 0..2 {
            for b in 0..k {
                own[sample_cw[smp]].push((ch, smp, b));
            }
        }
    }
    let bch_parity: usize = s.codes.iter().map(|&(m, t)| m as usize * t as usize).sum();
    let extra = if s.det {
        SPARE.checked_sub(bch_parity)?
    } else {
        0
    };
    let det: Vec<usize> = (0..c)
        .map(|j| extra / c + (j < extra % c) as usize)
        .collect();
    let mut codes = Vec::new();
    for (j, &(m, t)) in s.codes.iter().enumerate() {
        let code = WideBch::new(m, t, (SHARED + own[j].len() + det[j]) as u16)?;
        let tables: &'static WideTables<WIDE_T_MAX> = Box::leak(Box::new(code.tables()));
        codes.push(code.with_tables(tables));
    }
    let parity: usize = codes.iter().map(|c| c.parity_bits()).sum();
    if SHARED + 512 + parity > PAYLOAD_BITS {
        return None;
    }
    // protected stream: desc/tag, then the codewords' own data and parity, interleaved or not
    #[derive(Clone, Copy)]
    enum Item {
        Shared(usize),
        Prot(usize, usize, usize),
        Par(usize, usize),
        Det(usize, usize),
        Low(usize, usize, usize),
    }
    let mut prot: Vec<Item> = (0..SHARED).map(Item::Shared).collect();
    let per_cw: Vec<Vec<Item>> = (0..c)
        .map(|j| {
            let mut v: Vec<Item> = own[j]
                .iter()
                .map(|&(ch, smp, b)| Item::Prot(ch, smp, b))
                .collect();
            v.extend((0..det[j]).map(|i| Item::Det(j, i)));
            v.extend((0..codes[j].parity_bits()).map(|i| Item::Par(j, i)));
            v
        })
        .collect();
    if s.interleave {
        let longest = per_cw.iter().map(|v| v.len()).max().unwrap_or(0);
        for i in 0..longest {
            for v in &per_cw {
                if let Some(x) = v.get(i) {
                    prot.push(*x);
                }
            }
        }
    } else {
        for v in &per_cw {
            prot.extend(v.iter().copied());
        }
    }
    let low: Vec<Item> = (0..SAMPLES)
        .flat_map(|smp| (0..2).flat_map(move |ch| (k..16).map(move |b| Item::Low(ch, smp, b))))
        .collect();
    let mut air: Vec<Item> = Vec::with_capacity(PAYLOAD_BITS);
    let whole = |smp: usize| {
        (0..2).flat_map(move |ch| {
            (0..16).map(move |b| {
                if b < k {
                    Item::Prot(ch, smp, b)
                } else {
                    Item::Low(ch, smp, b)
                }
            })
        })
    };
    let tail = |j: usize| {
        (0..det[j])
            .map(move |i| Item::Det(j, i))
            .chain((0..codes[j].parity_bits()).map(move |i| Item::Par(j, i)))
    };
    if s.order != Order::Mixed {
        air.extend((0..8).map(Item::Shared));
        match s.order {
            Order::GroupMajor => {
                for smp in 0..SAMPLES {
                    air.extend(whole(smp));
                }
                for j in 0..c {
                    air.extend(tail(j));
                }
            }
            _ => {
                for j in 0..c {
                    for smp in (0..SAMPLES).filter(|&i| sample_cw[i] == j) {
                        air.extend(whole(smp));
                    }
                    air.extend(tail(j));
                }
            }
        }
        air.extend((8..SHARED).map(Item::Shared));
    } else if s.spread && !low.is_empty() {
        // Bresenham merge of the two streams
        let (np, nl) = (prot.len(), low.len());
        let (mut ip, mut il) = (0, 0);
        while ip < np || il < nl {
            if il >= nl || (ip < np && ip * nl <= il * np) {
                air.push(prot[ip]);
                ip += 1;
            } else {
                air.push(low[il]);
                il += 1;
            }
        }
    } else {
        air.extend(prot);
        air.extend(low);
    }
    let mut sample_pos = [[[0u16; 16]; SAMPLES]; 2];
    let mut cw_pos: Vec<Vec<u16>> = codes
        .iter()
        .map(|cd| vec![0u16; cd.codeword_bits()])
        .collect();
    let mut own_idx = vec![0usize; c];
    let mut shared_pos = [0u16; SHARED];
    for (p, it) in air.iter().enumerate() {
        match *it {
            Item::Shared(i) => shared_pos[i] = p as u16,
            Item::Prot(ch, smp, b) | Item::Low(ch, smp, b) => sample_pos[ch][smp][b] = p as u16,
            Item::Par(j, i) => {
                let k = codes[j].data_bits();
                cw_pos[j][k + i] = p as u16;
            }
            Item::Det(j, i) => {
                let k = codes[j].data_bits() - det[j];
                cw_pos[j][k + i] = p as u16;
            }
        }
    }
    for j in 0..c {
        for i in 0..SHARED {
            cw_pos[j][i] = shared_pos[i];
        }
        for &(ch, smp, b) in &own[j] {
            cw_pos[j][SHARED + own_idx[j]] = sample_pos[ch][smp][b];
            own_idx[j] += 1;
        }
    }
    Some(Layout {
        codes,
        cw_pos,
        sample_pos,
        sample_cw,
        k,
        det,
    })
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    pub blocks: u64,
    pub whole_concealed: u64,
    pub cw_failed: u64,
    pub samples_interp: u64,
    /// Played (not concealed) samples with a wrong protected bit.
    pub bad_msb_played: u64,
    pub low_bit_errors: u64,
    pub bit_noise: f64,
    pub decode_ns: u128,
    pub decode_ns_max: u128,
}

pub struct Run {
    pub out: Audio,
    pub stats: Stats,
}

struct Rng(u64);
impl Rng {
    fn f(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 11) as f64) / ((1u64 << 53) as f64)
    }
}

/// Block concealment for a whole block: the shipping output concealment (`plc::Style::Mute`)
/// or silence (what `report --ber` does for the sub-band presets: the codec's conceal, no PLC).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum BlockConceal {
    Mute,
    Silence,
}

pub fn run(
    s: &Scheme,
    input: &Audio,
    ber: f64,
    ch: Channel,
    seed: u64,
    bc: BlockConceal,
) -> Option<Run> {
    let lay = layout(s)?;
    let n = input.l.len();
    let blocks = n.div_ceil(SAMPLES);
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut st = Stats::default();
    let (mut out_l, mut out_r) = (Vec::with_capacity(n), Vec::with_capacity(n));
    let mut plc = Plc::new();
    plc.set_style(Style::Mute);
    let mut armed = false;
    let mut bad_state = false;
    // Gilbert–Elliott: in a burst half the bits flip; mean burst L; burst starts at rate q so
    // that the mean BER is `ber`: q·L·0.5 / (1 + q·L) ≈ ber
    let (q, leave) = match ch {
        Channel::Random => (0.0, 1.0),
        Channel::Burst(l) => {
            let l = l as f64;
            ((ber / (0.5 * l - ber * l)).max(0.0), 1.0 / l)
        }
    };
    for blk in 0..blocks {
        // 16-bit samples, as Pcm16 makes them
        let mut smp = [[0i16; SAMPLES]; 2];
        for i in 0..SAMPLES {
            let idx = blk * SAMPLES + i;
            if idx < n {
                smp[0][i] = (input.l[idx].clamp(-FULL_SCALE, FULL_SCALE - 1) >> 8) as i16;
                smp[1][i] = (input.r[idx].clamp(-FULL_SCALE, FULL_SCALE - 1) >> 8) as i16;
            }
        }
        let mut air = [0u8; 80];
        // descriptor/tag: arbitrary but fixed per block (their value does not matter)
        let shared = (blk as u32).wrapping_mul(2654435761);
        for i in 0..SHARED {
            set_bit(&mut air, lay.cw_pos[0][i] as usize, (shared >> i) & 1 == 1);
        }
        for c in 0..2 {
            for i in 0..SAMPLES {
                let v = smp[c][i] as u16;
                for b in 0..16 {
                    set_bit(
                        &mut air,
                        lay.sample_pos[c][i][b] as usize,
                        (v >> (15 - b)) & 1 == 1,
                    );
                }
            }
        }
        // parity per codeword (gather data, encode, place parity)
        for (j, code) in lay.codes.iter().enumerate() {
            let mut scratch = [0u8; 80];
            let kk = code.data_bits();
            let pd = lay.det[j];
            for i in 0..kk - pd {
                set_bit(&mut scratch, i, get_bit(&air, lay.cw_pos[j][i] as usize));
            }
            if pd > 0 {
                let v = det_parity(&scratch, kk - pd, pd);
                for c in 0..pd {
                    set_bit(&mut scratch, kk - pd + c, (v >> c) & 1 == 1);
                    set_bit(
                        &mut air,
                        lay.cw_pos[j][kk - pd + c] as usize,
                        (v >> c) & 1 == 1,
                    );
                }
            }
            code.encode(&mut scratch, 0);
            for i in 0..code.parity_bits() {
                set_bit(
                    &mut air,
                    lay.cw_pos[j][kk + i] as usize,
                    get_bit(&scratch, kk + i),
                );
            }
        }
        let sent = air;
        // the channel
        for p in 0..PAYLOAD_BITS {
            let flip = match ch {
                Channel::Random => rng.f() < ber,
                Channel::Burst(_) => {
                    if bad_state {
                        if rng.f() < leave {
                            bad_state = false;
                        }
                    } else if rng.f() < q {
                        bad_state = true;
                    }
                    bad_state && rng.f() < 0.5
                }
            };
            if flip {
                flip_bit(&mut air, p);
            }
        }
        // decode every codeword in order, writing corrected data back (shared bits included)
        let t0 = Instant::now();
        let mut ok = vec![true; lay.codes.len()];
        for (j, code) in lay.codes.iter().enumerate() {
            let mut scratch = [0u8; 80];
            let nb = code.codeword_bits();
            for i in 0..nb {
                set_bit(&mut scratch, i, get_bit(&air, lay.cw_pos[j][i] as usize));
            }
            let pd = lay.det[j];
            let kk = code.data_bits();
            let decoded = code.decode(&mut scratch, 0).filter(|_| {
                pd == 0
                    || (0..pd).fold(0u32, |v, c| {
                        v | (get_bit(&scratch, kk - pd + c) as u32) << c
                    }) == det_parity(&scratch, kk - pd, pd)
            });
            match decoded {
                Some(_) => {
                    for i in 0..code.data_bits() {
                        set_bit(&mut air, lay.cw_pos[j][i] as usize, get_bit(&scratch, i));
                    }
                }
                None => ok[j] = false,
            }
        }
        let dt = t0.elapsed().as_nanos();
        st.decode_ns += dt;
        st.decode_ns_max = st.decode_ns_max.max(dt);
        st.blocks += 1;
        let failed = ok.iter().filter(|x| !**x).count();
        st.cw_failed += failed as u64;
        // protected bits as decoded vs sent
        let prot_wrong = |c: usize, i: usize, air: &[u8]| {
            (0..lay.k).any(|b| {
                get_bit(air, lay.sample_pos[c][i][b] as usize)
                    != get_bit(&sent, lay.sample_pos[c][i][b] as usize)
            })
        };
        let shared_wrong = (0..SHARED).any(|i| {
            get_bit(&air, lay.cw_pos[0][i] as usize) != get_bit(&sent, lay.cw_pos[0][i] as usize)
        });
        let any_prot_wrong =
            shared_wrong || (0..2).any(|c| (0..SAMPLES).any(|i| prot_wrong(c, i, &air)));
        // the receiver's verdict (osrf_audio rules): every codeword decoded → tag; a wrong
        // protected bit passes the 8-bit keyed tag 1 time in 256
        let whole = if failed == lay.codes.len() || (failed > 0 && !s.partial) {
            armed = true;
            true
        } else if failed == 0 {
            let tag_ok = !any_prot_wrong || rng.f() < 1.0 / 256.0;
            if !tag_ok {
                armed = true;
                true
            } else if armed {
                armed = false;
                true
            } else {
                false
            }
        } else {
            // partial: the tag cannot be checked; plays only while not re-arming
            armed
        };
        let mut blockout = MixBlock::SILENCE;
        if whole {
            st.whole_concealed += 1;
            if bc == BlockConceal::Mute {
                plc.conceal(&mut blockout);
            }
        } else {
            let mut vals = [[0i32; SAMPLES]; 2];
            let mut bad = [false; SAMPLES];
            for i in 0..SAMPLES {
                bad[i] = !ok[lay.sample_cw[i]];
            }
            for c in 0..2 {
                for i in 0..SAMPLES {
                    let mut v = 0u16;
                    for b in 0..16 {
                        v |= (get_bit(&air, lay.sample_pos[c][i][b] as usize) as u16) << (15 - b);
                    }
                    vals[c][i] = (v as i16 as i32) << 8;
                    if !bad[i] {
                        if prot_wrong(c, i, &air) {
                            st.bad_msb_played += 1;
                        }
                        let d = (v ^ smp[c][i] as u16) as u32;
                        st.low_bit_errors += (d & ((1u32 << (16 - lay.k)) - 1)).count_ones() as u64;
                        let e = ((v as i16 as f64) - smp[c][i] as f64) / 32768.0;
                        st.bit_noise += e * e;
                    }
                }
            }
            st.samples_interp += 2 * bad.iter().filter(|x| **x).count() as u64;
            for g in 0..GROUPS_PER_BLOCK {
                for i in 0..GROUP {
                    blockout.left[g][i] = vals[0][g * GROUP + i];
                    blockout.right[g][i] = vals[1][g * GROUP + i];
                }
            }
            // the transport's per-sample concealment, as the pack runs it
            let mask = (0..SAMPLES)
                .filter(|&i| bad[i])
                .fold(0u16, |m, i| m | 1 << i);
            osrf_audio::conceal_samples(&mut blockout, mask);
            if bc == BlockConceal::Mute {
                plc.play(&mut blockout);
            }
        }
        for g in 0..GROUPS_PER_BLOCK {
            out_l.extend_from_slice(&blockout.left[g]);
            out_r.extend_from_slice(&blockout.right[g]);
        }
    }
    out_l.truncate(n);
    out_r.truncate(n);
    Some(Run {
        out: Audio { l: out_l, r: out_r },
        stats: st,
    })
}

/// Host time of one decode, by errors in the codeword, best of `reps` batches (ns).
pub fn time_decode(m: u8, t: u8, k: u16, errors: usize, reps: usize) -> f64 {
    let code = WideBch::new(m, t, k).unwrap();
    let tables: &'static WideTables<WIDE_T_MAX> = Box::leak(Box::new(code.tables()));
    let code = code.with_tables(tables);
    let n = code.codeword_bits();
    let mut rng = Rng(99);
    let mut words = Vec::new();
    for _ in 0..64 {
        let mut buf = [0u8; 80];
        for i in 0..code.data_bits() {
            set_bit(&mut buf, i, rng.f() < 0.5);
        }
        code.encode(&mut buf, 0);
        let mut placed = Vec::new();
        while placed.len() < errors {
            let p = (rng.f() * n as f64) as usize % n;
            if !placed.contains(&p) {
                placed.push(p);
                flip_bit(&mut buf, p);
            }
        }
        words.push(buf);
    }
    let mut best = f64::MAX;
    for _ in 0..reps {
        let t0 = Instant::now();
        let mut acc = 0usize;
        for w in &words {
            let mut b = *w;
            acc += code.decode(std::hint::black_box(&mut b), 0).unwrap_or(99);
        }
        std::hint::black_box(acc);
        best = best.min(t0.elapsed().as_nanos() as f64 / words.len() as f64);
    }
    best
}

/// The candidate schemes: each spends at most the 103 spare bits on parity.
pub fn schemes() -> Vec<Scheme> {
    let mut v = Vec::new();
    for k in [4u32, 5, 6, 7, 8, 9, 10, 11, 12] {
        let mut add =
            |name: &str, codes: Vec<(u8, u8)>, interleave: bool, spread: bool, partial: bool| {
                v.push(Scheme {
                    name: format!("{name}_k{k}"),
                    k,
                    codes: codes.clone(),
                    interleave,
                    spread,
                    partial,
                    det: false,
                    order: Order::Mixed,
                });
                v.push(Scheme {
                    name: format!("{name}d_k{k}"),
                    k,
                    codes,
                    interleave,
                    spread,
                    partial,
                    det: true,
                    order: Order::Mixed,
                });
            };
        add("1x9t11", vec![(9, 11)], false, true, false);
        add("1x9t11c", vec![(9, 11)], false, false, false);
        add("1x10t10", vec![(10, 10)], false, true, false);
        add("2x8t6p", vec![(8, 6); 2], true, true, true);
        add("2x8t6w", vec![(8, 6); 2], true, true, false);
        add("2x8t6cp", vec![(8, 6); 2], false, false, true);
        for (n, o) in [
            ("2x8t6half", Order::HalfSplit),
            ("2x8t6grp", Order::GroupMajor),
            ("2x8t6time", Order::TimeHalves),
        ] {
            v.push(Scheme {
                name: format!("{n}_k{k}"),
                k,
                codes: vec![(8, 6); 2],
                interleave: false,
                spread: false,
                partial: true,
                det: true,
                order: o,
            });
        }
        let mut add =
            |name: &str, codes: Vec<(u8, u8)>, interleave: bool, spread: bool, partial: bool| {
                v.push(Scheme {
                    name: format!("{name}_k{k}"),
                    k,
                    codes: codes.clone(),
                    interleave,
                    spread,
                    partial,
                    det: false,
                    order: Order::Mixed,
                });
                v.push(Scheme {
                    name: format!("{name}d_k{k}"),
                    k,
                    codes,
                    interleave,
                    spread,
                    partial,
                    det: true,
                    order: Order::Mixed,
                });
            };
        add("2x8t6sp", vec![(8, 6); 2], false, true, true);
        add("3x8t4sp", vec![(8, 4); 3], false, true, true);
        add("4x8t3sp", vec![(8, 3); 4], false, true, true);
        add("3x8t4p", vec![(8, 4); 3], true, true, true);
        add("4x8t3p", vec![(8, 3); 4], true, true, true);
        add("4x8t3cp", vec![(8, 3); 4], false, false, true);
        add("7x7t2p", vec![(7, 2); 7], true, true, true);
    }
    // every bit protected: one m = 10 code over all 512
    v.push(Scheme {
        name: "1x10t10_k16".into(),
        k: 16,
        codes: vec![(10, 10)],
        interleave: false,
        spread: true,
        partial: false,
        det: false,
        order: Order::Mixed,
    });
    v
}

/// The `pcm-fec` command.
#[allow(clippy::too_many_arguments)]
pub fn cmd(
    inputs: Vec<PathBuf>,
    bers: &str,
    channels: &str,
    names: Option<String>,
    list: bool,
    conceal: &str,
    timing: bool,
    seed: u64,
) {
    let all = schemes();
    if list {
        for s in &all {
            println!(
                "{:<14} k={:<2} codes={:?} interleave={} spread={} partial={} det={}",
                s.name, s.k, s.codes, s.interleave, s.spread, s.partial, s.det
            );
        }
        println!("payload {PAYLOAD_BITS} bits (less control), spare {SPARE} bits after desc 8 + tag 8 + PCM 512");
        return;
    }
    if timing {
        println!("host ns per decode by errors in the codeword (best of 200 x 64 words; t+1.. = refused)");
        for (m, t, k) in [
            (9u8, 11u8, 272u16),
            (9, 11, 336),
            (9, 11, 400),
            (10, 10, 272),
            (10, 10, 528),
            (8, 6, 180),
            (8, 4, 101),
            (8, 3, 80),
            (7, 2, 53),
        ] {
            let code = WideBch::new(m, t, k).unwrap();
            let mut e: Vec<usize> = vec![0, 1, 2, 3, 5, 8, t as usize];
            e.retain(|&x| x <= t as usize);
            e.dedup();
            e.extend([t as usize + 1, t as usize + 4]);
            print!("({m},{t}) k {k:>3} n {:>3}:", code.codeword_bits());
            for x in e {
                print!("  {x}:{:.0}", time_decode(m, t, k, x, 200));
            }
            println!();
        }
        // the shipping decoder, for scale: standard's (7,2) over 77 data bits
        let s = osrf_fec::Bch::new(7, 2, 77).unwrap();
        for errors in [0usize, 2] {
            let mut buf = [0u8; 32];
            s.encode(&mut buf, 0);
            for e in 0..errors {
                flip_bit(&mut buf, 3 + 37 * e);
            }
            let mut best = f64::MAX;
            for _ in 0..200 {
                let t0 = Instant::now();
                for _ in 0..64 {
                    let mut b = buf;
                    std::hint::black_box(s.decode(std::hint::black_box(&mut b), 0));
                }
                best = best.min(t0.elapsed().as_nanos() as f64 / 64.0);
            }
            println!("Bch(7,2,77) (standard's code), {errors} errors: {best:.0} ns");
        }
        // calibration: standard's fixed-point encoder, one mix-block (4 groups), whose M7 cost
        // was measured (19.2k cycles a mix-block mean, m7-bench c9afe5c3)
        if let Some(input) = inputs.first() {
            let a = read_wav(input);
            let mut e = make("sb372rs_m168_fx", None).unwrap_or_else(|| die("no sb372rs_m168_fx"));
            let blocks = (a.l.len() / 16).min(30_000);
            let mut best = f64::MAX;
            for _ in 0..3 {
                Encoder::reset(e.as_mut());
                let t0 = Instant::now();
                for b in 0..blocks {
                    for g in 0..GROUPS_PER_BLOCK {
                        let i = b * 16 + g * GROUP;
                        let l: Group = core::array::from_fn(|x| a.l[i + x]);
                        let r: Group = core::array::from_fn(|x| a.r[i + x]);
                        std::hint::black_box(e.encode(&l, &r));
                    }
                }
                best = best.min(t0.elapsed().as_nanos() as f64 / blocks as f64);
            }
            println!("sb372rs_m168_fx encoder, one mix-block: {best:.0} ns host = 19.2k M7 cycles measured -> {:.1} M7 cycles per host ns", 19_200.0 / best);
        }
        return;
    }
    let bers: Vec<f64> = bers
        .split(',')
        .map(|x| x.trim().parse().unwrap_or_else(|_| die("--bers")))
        .collect();
    let chans: Vec<Channel> = channels
        .split(',')
        .map(|c| match c.trim() {
            "random" => Channel::Random,
            b if b.starts_with("burst") => {
                Channel::Burst(b[5..].parse().unwrap_or_else(|_| die("burst<L>")))
            }
            _ => die("--channels"),
        })
        .collect();
    let bc = match conceal {
        "mute" => BlockConceal::Mute,
        "silence" => BlockConceal::Silence,
        _ => die("--conceal mute|silence"),
    };
    let chosen: Vec<Scheme> = match &names {
        Some(list) => list
            .split(',')
            .map(|n| {
                all.iter()
                    .find(|s| s.name == n.trim())
                    .cloned()
                    .unwrap_or_else(|| die(&format!("unknown scheme {n}")))
            })
            .collect(),
        None => all.clone(),
    };
    let use_inputs = if names.is_none() {
        &inputs[..inputs.len().min(1)]
    } else {
        &inputs[..]
    };
    let tracks: Vec<(String, Audio)> = use_inputs
        .iter()
        .map(|p| {
            (
                p.file_stem().unwrap().to_string_lossy().into_owned(),
                read_wav(p),
            )
        })
        .collect();
    if tracks.is_empty() {
        die("give at least one input");
    }
    let mut jobs = Vec::new();
    for ti in 0..tracks.len() {
        for s in &chosen {
            for &c in &chans {
                for &b in &bers {
                    jobs.push((ti, s.clone(), c, b));
                }
            }
        }
    }
    type Res = Option<(Stats, Metrics, f64)>;
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out: std::sync::Mutex<Vec<Res>> =
        std::sync::Mutex::new((0..jobs.len()).map(|_| None).collect());
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= jobs.len() {
                    break;
                }
                let (ti, s, c, b) = &jobs[i];
                let a = &tracks[*ti].1;
                let r = run(s, a, *b, *c, seed, bc).map(|r| {
                    (
                        r.stats,
                        metrics(a, &r.out),
                        a.l.len() as f64 / SAMPLE_RATE as f64,
                    )
                });
                out.lock().unwrap()[i] = r;
            });
        }
    });
    let results = out.into_inner().unwrap();
    println!(
        "{:<12} {:<14} {:<8} {:>7} {:>7} {:>8} {:>8} {:>9} {:>9} {:>9} {:>8} {:>7} {:>7}",
        "track",
        "scheme",
        "channel",
        "ber",
        "segSNR",
        "blk/s",
        "cwfail/s",
        "interp/s",
        "badMSB/s",
        "lowerr/s",
        "bitnoise",
        "dec_us",
        "max_us"
    );
    for (i, (ti, s, c, b)) in jobs.iter().enumerate() {
        match &results[i] {
            None => println!("{:<12} {:<14} does not fit", tracks[*ti].0, s.name),
            Some((st, m, secs)) => {
                let noise = if st.bit_noise > 0.0 {
                    10.0 * (st.bit_noise / (st.blocks as f64 * 32.0)).log10()
                } else {
                    -200.0
                };
                println!(
                    "{:<12} {:<14} {:<8} {:>7.0e} {:>7.1} {:>8.2} {:>8.2} {:>9.1} {:>9.2} {:>9.0} {:>8.1} {:>7.2} {:>7.1}",
                    tracks[*ti].0,
                    s.name,
                    c.name(),
                    b,
                    m.seg_snr_db,
                    st.whole_concealed as f64 / secs,
                    st.cw_failed as f64 / secs,
                    st.samples_interp as f64 / secs,
                    st.bad_msb_played as f64 / secs,
                    st.low_bit_errors as f64 / secs,
                    noise,
                    st.decode_ns as f64 / st.blocks as f64 / 1000.0,
                    st.decode_ns_max as f64 / 1000.0
                );
            }
        }
    }
}
