//! Review experiment (2026-10-25, slip-fix): on a locked stream with random bit errors, how often does
//! the deframer hand up a block with `sync_ok` and a known period whose payload is not the
//! block sent (a wrong grid: a false slip or a false format swap), per format.
use osrf_stream::{Deframer, Format, Framer, DUAL_994K, DUAL_994K_S8};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn payload_for(p: u32, n: usize, rng: &mut Rng) -> Vec<u8> {
    let _ = p;
    (0..n).map(|_| rng.next() as u8).collect()
}

fn run(fmt: Format, alt: Option<Format>, ber: f64, blocks: u32, seed: u64) -> (u32, u32, u32, u32, u32) {
    let mut rng = Rng(seed);
    let mut sent: std::collections::HashMap<u32, Vec<u8>> = Default::default();
    let mut f = Framer::new(fmt);
    let mut d = match alt {
        Some(a) => Deframer::new(fmt).with_alt(a),
        None => Deframer::new(fmt),
    };
    let (mut wrong, mut small, mut ok, mut swapped, mut delivered) = (0u32, 0u32, 0u32, 0u32, 0u32);
    let mut words: Vec<u32> = Vec::new();
    for p in 1000..1000 + blocks {
        let pl = payload_for(p, fmt.payload_bytes as usize, &mut rng);
        sent.insert(p, pl.clone());
        f.push_block(p, &pl, &mut |w| words.push(w));
        // feed, with errors: one flip per bit with probability ber (geometric skip)
        for mut w in words.drain(..) {
            let mut i = 0usize;
            loop {
                let u = rng.f().max(1e-300);
                let skip = (u.ln() / (1.0 - ber).ln()) as usize;
                i += skip;
                if i >= 32 {
                    break;
                }
                w ^= 1 << (31 - i);
                i += 1;
            }
            d.push_word(w, &mut |b| {
                if let Some(q) = b.period {
                    if !b.sync_ok {
                        return;
                    }
                    delivered += 1;
                    if b.len != fmt.payload_bytes {
                        swapped += 1;
                    }
                    let Some(s) = sent.get(&q) else {
                        wrong += 1;
                        return;
                    };
                    let n = s.len().min(b.len as usize);
                    let ham: u32 = s[..n].iter().zip(&b.payload[..n]).map(|(a, c)| (a ^ c).count_ones()).sum();
                    if ham > 40 || b.len != fmt.payload_bytes {
                        wrong += 1;
                    } else if ham > 0 {
                        small += 1;
                    } else {
                        ok += 1;
                    }
                }
            });
        }
        if p % 64 == 0 {
            sent.retain(|&k, _| p.wrapping_sub(k) < 128);
        }
    }
    println!(
        "{:?} alt {} ber {ber:e}: {blocks} blocks sent, {delivered} delivered sync_ok+period: {ok} exact, {small} bit errors, {wrong} WRONG (>40 bits off or other length; {swapped} other length); slips {} misses {} unlocks {} locks {} relocks {} false_locks {}",
        fmt.sync_word, alt.is_some(), d.stats.slips, d.stats.misses, d.stats.unlocks, d.stats.locks, d.stats.relocks, d.stats.false_locks
    );
    (ok, small, wrong, swapped, d.stats.slips)
}

// ~8 s in release, far longer in debug: run with `--release -- --ignored --nocapture`
#[test]
#[ignore]
fn false_grid_rate_per_format() {
    let n = 3_000_000; // 1000 s of air
    for ber in [3e-3, 1e-3] {
        run(DUAL_994K_S8, Some(DUAL_994K), ber, n, 0x9E3779B97F4A7C15);
        run(DUAL_994K_S8, None, ber, n, 0x9E3779B97F4A7C15);
        run(DUAL_994K, Some(DUAL_994K_S8), ber, n, 0x9E3779B97F4A7C15);
        run(DUAL_994K, None, ber, n, 0x9E3779B97F4A7C15);
    }
}

/// F3: fades of pure noise on a remembered grid (the hunt's relock path).  Cycles of `good`
/// blocks at BER 1e-3 then `fade` blocks of random words; counts sync_ok+period blocks whose
/// payload is wrong, and the blocks delivered good in the first 8 periods after each fade.
fn run_fade(fmt: Format, good: u32, fade: u32, cycles: u32, seed: u64) {
    let mut rng = Rng(seed);
    let mut sent: std::collections::HashMap<u32, Vec<u8>> = Default::default();
    let mut f = Framer::new(fmt);
    let mut d = Deframer::new(fmt);
    let (mut wrong, mut ok, mut early) = (0u32, 0u32, 0u32);
    let (mut wrong_lingering, mut wrong_relocked) = (0u32, 0u32);
    let mut un_at_fade = 0u32;
    let mut words: Vec<u32> = Vec::new();
    let cyc = good + fade;
    let ber: f64 = 1e-3;
    for p in 1000..1000 + cyc * cycles {
        let pl = payload_for(p, fmt.payload_bytes as usize, &mut rng);
        sent.insert(p, pl.clone());
        f.push_block(p, &pl, &mut |w| words.push(w));
        let in_fade = (p - 1000) % cyc >= good;
        if (p - 1000) % cyc == good {
            un_at_fade = d.stats.unlocks;
        }
        for mut w in words.drain(..) {
            let lingering = d.stats.unlocks == un_at_fade;
            if in_fade {
                w = rng.next() as u32;
            } else {
                let mut i = 0usize;
                loop {
                    let u = rng.f().max(1e-300);
                    i += (u.ln() / (1.0 - ber).ln()) as usize;
                    if i >= 32 {
                        break;
                    }
                    w ^= 1 << (31 - i);
                    i += 1;
                }
            }
            d.push_word(w, &mut |b| {
                let (Some(q), true) = (b.period, b.sync_ok) else { return };
                let good_block = sent.get(&q).is_some_and(|s| {
                    s.iter().zip(&b.payload[..s.len()]).map(|(a, c)| (a ^ c).count_ones()).sum::<u32>() <= 40
                });
                if good_block {
                    ok += 1;
                    if q >= 1000 && (q - 1000) % cyc < 8 && q >= 1000 + cyc {
                        early += 1;
                    }
                } else {
                    wrong += 1;
                    if lingering { wrong_lingering += 1 } else { wrong_relocked += 1 }
                }
            });
        }
        if p % 64 == 0 {
            sent.retain(|&k, _| p.wrapping_sub(k) < 128);
        }
    }
    println!(
        "fade {:#x}: {cycles} x ({good} good + {fade} noise): {ok} good, {wrong} WRONG ({wrong_lingering} before the fade's first unlock, {wrong_relocked} after), {early} of {} good in the first 8 after a fade; {:?}",
        fmt.sync_word, 8 * (cycles - 1), d.stats
    );
}

#[test]
#[ignore]
fn false_relock_in_fades() {
    for fade in [300, 2500] {
        run_fade(DUAL_994K_S8, 300, fade, 1000, 0x1234_5678_9ABC_DEF1);
        run_fade(DUAL_994K, 300, fade, 1000, 0x1234_5678_9ABC_DEF1);
    }
}
