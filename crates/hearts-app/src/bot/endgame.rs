// Bitmask `[u64; 4]` Hearts State & Exact Double-Dummy Endgame Solver (PIMC)
//
// Compact 52-bit bitmask game representation shared by both the exact endgame solver
// and the midgame Whole-Trick Bitmask PIMC search engine:
//   bit = suit_idx * 13 + rank_idx
//   suit_idx: 0 = Clubs, 1 = Diamonds, 2 = Spades, 3 = Hearts (matches `Suit as u8`)
//   rank_idx: 0..13 for Two..Ace (`card.rank.value() - 2`, matches `Rank::ORDERED`)
//
// Features:
// - 100% fair PIMC: samples opponent worlds via `tracker.sample_world` (never peeks)
// - Common Random Numbers: same sampled worlds evaluate every legal root move
// - Exact Hearts legality (`2C` lead on trick 1, no penalties on trick 1 unless forced,
//   `Q♠` and hearts break hearts immediately on play)
// - Exact card-equivalence pruning (never merges across `Q♠` or any live intervening card)
// - Reusable 65,536-bucket × 2-way depth-preferred PV-TT (~2 MB, O(1) gen clear, WASM-safe)
// - Max^n exact solver with Shoot-the-Moon terminal scoring, 4-player Match Equity Table (MET),
//   zero-remaining-penalties instant cutoff, upper-bound pruning, and strict deadline/cancel checks.

use super::{
    BotContext, BotDifficulty, BotStyle, DecisionLimit, PlayPlanner, determine_style,
    opponent_moon_threat, snapshot_scores,
};
use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::RoundState;
use hearts_core::model::suit::Suit;
use rand::SeedableRng;
use rand::rngs::SmallRng;
use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use web_time::Instant;

// ============================================================================
// Bitmask Constants & Card Helpers (shared with search_deep.rs)
// ============================================================================

pub(crate) const SUIT_MASKS: [u64; 4] = [
    0x1FFF,       // Clubs:    bits 0..13
    0x1FFF << 13, // Diamonds: bits 13..26
    0x1FFF << 26, // Spades:   bits 26..39
    0x1FFF << 39, // Hearts:   bits 39..52
];

pub(crate) const TWO_OF_CLUBS_BIT: u8 = 0;
pub(crate) const TWO_OF_CLUBS_MASK: u64 = 1u64 << TWO_OF_CLUBS_BIT;
pub(crate) const QUEEN_OF_SPADES_BIT: u8 = 2 * 13 + 10; // 36
pub(crate) const KING_OF_SPADES_BIT: u8 = 2 * 13 + 11; // 37
pub(crate) const ACE_OF_SPADES_BIT: u8 = 2 * 13 + 12; // 38
pub(crate) const QS_MASK: u64 = 1u64 << QUEEN_OF_SPADES_BIT;
pub(crate) const KS_MASK: u64 = 1u64 << KING_OF_SPADES_BIT;
pub(crate) const AS_MASK: u64 = 1u64 << ACE_OF_SPADES_BIT;
pub(crate) const HEARTS_MASK: u64 = SUIT_MASKS[3];
pub(crate) const NON_HEARTS_MASK: u64 = (1u64 << 39) - 1;
pub(crate) const PENALTY_MASK: u64 = HEARTS_MASK | QS_MASK;

#[inline]
pub(crate) const fn card_to_bit(card: Card) -> u8 {
    (card.suit as u8) * 13 + (card.rank.value() - 2)
}

#[cfg(test)]
#[inline]
pub(crate) fn bit_to_card(bit: u8) -> Card {
    let suit = Suit::from_index((bit / 13) as usize).unwrap_or(Suit::Clubs);
    let rank = Rank::from_value((bit % 13) + 2).unwrap_or(Rank::Two);
    Card::new(rank, suit)
}

#[inline]
pub(crate) const fn card_penalty(bit: u8) -> u8 {
    if bit == QUEEN_OF_SPADES_BIT {
        13
    } else if bit >= 39 {
        1
    } else {
        0
    }
}

#[inline]
pub(crate) const fn is_penalty_bit(bit: u8) -> bool {
    bit == QUEEN_OF_SPADES_BIT || bit >= 39
}

#[inline]
pub(crate) const fn lowest_bit(mask: u64) -> u8 {
    mask.trailing_zeros() as u8
}

#[inline]
pub(crate) const fn highest_bit(mask: u64) -> u8 {
    (63 - mask.leading_zeros()) as u8
}

#[inline]
pub(crate) fn hand_to_mask(hand: &Hand) -> u64 {
    let mut mask = 0u64;
    for &c in hand.iter() {
        mask |= 1u64 << card_to_bit(c);
    }
    mask
}

#[inline]
pub(crate) fn cards_to_mask(cards: &[Card]) -> u64 {
    let mut mask = 0u64;
    for &c in cards {
        mask |= 1u64 << card_to_bit(c);
    }
    mask
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Deterministic 64-bit seed derived strictly from public round state + `our_seat`'s own private
/// knowledge (our hand and cards we passed). Never touches hidden opponent hands or wall-clock time.
pub(crate) fn public_position_seed(ctx: &BotContext<'_>) -> u64 {
    let mut h: u64 = 0x517C_C1B7_2722_0A95;
    let mix = |acc: &mut u64, val: u64| {
        *acc = splitmix64(*acc ^ val);
    };

    mix(&mut h, ctx.seat.index() as u64);
    mix(&mut h, hand_to_mask(ctx.hand()));
    mix(&mut h, ctx.round.hearts_broken() as u64);
    mix(&mut h, ctx.round.is_first_trick() as u64);
    mix(&mut h, ctx.round.current_trick().leader().index() as u64);

    // Public penalty totals and public hand sizes (card counts only, never card identities)
    let pens = ctx.round.penalty_totals();
    let pen_pack = (pens[0] as u64)
        | ((pens[1] as u64) << 8)
        | ((pens[2] as u64) << 16)
        | ((pens[3] as u64) << 24);
    mix(&mut h, pen_pack);

    let mut lens_pack = 0u64;
    for seat in PlayerPosition::LOOP {
        lens_pack |= (ctx.round.hand(seat).len() as u64) << (seat.index() * 8);
    }
    mix(&mut h, lens_pack);

    // Public trick history and current trick
    mix(&mut h, ctx.round.trick_history().len() as u64);
    for trick in ctx.round.trick_history() {
        let mut pack = trick.leader().index() as u64;
        for (i, play) in trick.plays().iter().enumerate() {
            pack |= ((play.position.index() as u64) << 6 | (card_to_bit(play.card) as u64))
                << (8 + i * 10);
        }
        mix(&mut h, pack);
    }
    for play in ctx.round.current_trick().plays() {
        mix(
            &mut h,
            ((play.position.index() as u64) << 8) | (card_to_bit(play.card) as u64),
        );
    }

    // Public voids + private pass knowledge for our_seat
    let mut void_bits = 0u64;
    for seat in PlayerPosition::LOOP {
        for suit in Suit::ALL {
            if ctx.tracker.is_void(seat, suit) {
                void_bits |= 1u64 << (seat.index() * 4 + suit as usize);
            }
        }
        if seat != ctx.seat {
            let passed = ctx.tracker.known_passed_cards_to(ctx.seat, seat);
            if !passed.is_empty() {
                mix(
                    &mut h,
                    ((seat.index() as u64) << 56) | cards_to_mask(passed),
                );
            }
        }
    }
    mix(&mut h, void_bits);

    h
}

// ============================================================================
// Match Evaluation Context
// ============================================================================

#[derive(Clone, Copy, Debug)]
pub(crate) struct MatchEvalContext {
    pub base_scores: [u32; 4],
    pub min_player: u8,
    pub has_strict_leader: bool,
    pub bust_relevant: bool,
    pub moon_threat_opponent: Option<u8>,
    pub self_moon_seat: Option<u8>,
    pub root_seat: u8,
    pub qs_known_holder: Option<u8>,
}

impl MatchEvalContext {
    pub(crate) fn from_ctx(ctx: &BotContext<'_>) -> Self {
        let snap = snapshot_scores(ctx.scores);
        let base_scores = [
            ctx.scores.score(PlayerPosition::North),
            ctx.scores.score(PlayerPosition::East),
            ctx.scores.score(PlayerPosition::South),
            ctx.scores.score(PlayerPosition::West),
        ];
        let bust_relevant = snap.max_score.saturating_add(26) >= 100;
        let moon_threat_opponent = opponent_moon_threat(ctx).map(|p| p.index() as u8);
        let self_moon_seat =
            (determine_style(ctx) == BotStyle::AggressiveMoon).then_some(ctx.seat.index() as u8);
        let qs_known_holder = ctx
            .tracker
            .known_holder(ctx.seat, Card::new(Rank::Queen, Suit::Spades))
            .map(|p| p.index() as u8);
        Self {
            base_scores,
            min_player: snap.min_player.index() as u8,
            has_strict_leader: snap.has_strict_leader,
            bust_relevant,
            moon_threat_opponent,
            self_moon_seat,
            root_seat: ctx.seat.index() as u8,
            qs_known_holder,
        }
    }

    #[inline]
    pub(crate) fn is_match_round(&self) -> bool {
        (self.base_scores[0] | self.base_scores[1] | self.base_scores[2] | self.base_scores[3]) != 0
    }
}

// ============================================================================
// 4-Player Match Equity Table (MET) — Canonical 21^4 (Step 5) + Realistic Overtime
// ============================================================================

const MET_DIM: usize = 21; // 0, 5, 10, ..., 100
const MET_STEP: u32 = 5;
const MET_OPP_TRIPLES: usize = (MET_DIM * (MET_DIM + 1) * (MET_DIM + 2)) / 6; // C(23, 3) = 1,771
const MET_LEN: usize = MET_DIM * MET_OPP_TRIPLES; // 21 * 1,771 = 37,191 floats (~149 KB)

const C3_LUT: [usize; MET_DIM] = [
    0, 1, 4, 10, 20, 35, 56, 84, 120, 165, 220, 286, 364, 455, 560, 680, 816, 969, 1140, 1330, 1540,
];
const C2_LUT: [usize; MET_DIM] = [
    0, 1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 66, 78, 91, 105, 120, 136, 153, 171, 190, 210,
];

// Empirical 4-player Hearts round-penalty outcomes (weights sum to 1.00; ~2% moon rate).
// Every outcome adds >= 26 total points with floor(p0/5)+...+floor(p3/5) >= 3, so every
// interpolated target strictly increases `a + o1 + o2 + o3` -> exact single-pass backward DP!
const MET_OUTCOMES: [([u32; 4], f32); 8] = [
    ([0, 1, 9, 16], 0.18),
    ([0, 3, 7, 16], 0.16),
    ([0, 4, 10, 12], 0.14),
    ([0, 2, 5, 19], 0.14),
    ([1, 5, 7, 13], 0.14),
    ([2, 4, 8, 12], 0.12),
    ([0, 0, 13, 13], 0.10),
    ([0, 26, 26, 26], 0.02),
];

const MET_PERMS24: [[usize; 4]; 24] = [
    [0, 1, 2, 3],
    [0, 1, 3, 2],
    [0, 2, 1, 3],
    [0, 2, 3, 1],
    [0, 3, 1, 2],
    [0, 3, 2, 1],
    [1, 0, 2, 3],
    [1, 0, 3, 2],
    [1, 2, 0, 3],
    [1, 2, 3, 0],
    [1, 3, 0, 2],
    [1, 3, 2, 0],
    [2, 0, 1, 3],
    [2, 0, 3, 1],
    [2, 1, 0, 3],
    [2, 1, 3, 0],
    [2, 3, 0, 1],
    [2, 3, 1, 0],
    [3, 0, 1, 2],
    [3, 0, 2, 1],
    [3, 1, 0, 2],
    [3, 1, 2, 0],
    [3, 2, 0, 1],
    [3, 2, 1, 0],
];

#[inline]
const fn sort3(x: usize, y: usize, z: usize) -> (usize, usize, usize) {
    let (x, y) = if x > y { (y, x) } else { (x, y) };
    let (y, z) = if y > z { (z, y) } else { (y, z) };
    let (x, y) = if x > y { (y, x) } else { (x, y) };
    (x, y, z)
}

#[inline]
const fn opp_triple_idx(b: usize, c: usize, d: usize) -> usize {
    let (x, y, z) = sort3(b, c, d);
    C3_LUT[z] + C2_LUT[y] + x
}

#[inline]
const fn met_canon_idx(a: usize, b: usize, c: usize, d: usize) -> usize {
    a * MET_OPP_TRIPLES + opp_triple_idx(b, c, d)
}

fn build_met_transitions() -> Vec<([u32; 4], f32)> {
    let mut transitions: Vec<([u32; 4], f32)> = Vec::with_capacity(160);
    for &(pts, weight) in &MET_OUTCOMES {
        let pw = weight / 24.0;
        for &perm in &MET_PERMS24 {
            let tup = [pts[perm[0]], pts[perm[1]], pts[perm[2]], pts[perm[3]]];
            if let Some(existing) = transitions.iter_mut().find(|(t, _)| *t == tup) {
                existing.1 += pw;
            } else {
                transitions.push((tup, pw));
            }
        }
    }
    transitions
}

#[inline]
fn met_transitions() -> &'static [([u32; 4], f32)] {
    static TRANS: OnceLock<Vec<([u32; 4], f32)>> = OnceLock::new();
    TRANS.get_or_init(build_met_transitions)
}

/// Realistic terminal / overtime win probability when `max(scores) >= 100`:
/// - Sole minimum (`tied == 1`): match is over (`1.0` for sole min, `0.0` for others).
/// - Tied minimum (`tied >= 2`): under `hearts-core` rules an extra overtime round is played!
///   Computes 1 expected round of `MET_OUTCOMES` on relative gaps `scores[i] - min_s`, breaking
///   recursive ties with `1.0 / next_tied`.
#[inline]
fn exact_terminal_win_prob(scores: [u32; 4], seat: usize) -> f32 {
    let min_s = scores[0].min(scores[1]).min(scores[2]).min(scores[3]);
    let mut tied = 0u32;
    for &s in &scores {
        if s == min_s {
            tied += 1;
        }
    }
    if tied == 1 {
        return if scores[seat] == min_s { 1.0 } else { 0.0 };
    }
    if tied == 4 {
        return 0.25;
    }
    let g0 = scores[seat] - min_s;
    if g0 >= 27 {
        // Max single-round spread in MET_OUTCOMES is 26 (moon), so gap >= 27 can never catch min_s.
        return 0.0;
    }
    let g1 = scores[(seat + 1) & 3] - min_s;
    let g2 = scores[(seat + 2) & 3] - min_s;
    let g3 = scores[(seat + 3) & 3] - min_s;
    let mut ev = 0.0f32;
    for &(dp, w) in met_transitions() {
        let s0 = g0 + dp[0];
        let s1 = g1 + dp[1];
        let s2 = g2 + dp[2];
        let s3 = g3 + dp[3];
        let mn = s0.min(s1).min(s2).min(s3);
        if s0 == mn {
            let t = u32::from(s1 == mn) + u32::from(s2 == mn) + u32::from(s3 == mn) + 1;
            ev += w / (t as f32);
        }
    }
    ev.clamp(0.0, 1.0)
}

#[inline]
fn met_quadrilinear(
    table: &[f32; MET_LEN],
    opp_lut: &[u16; MET_DIM * MET_DIM * MET_DIM],
    s0: u32,
    s1: u32,
    s2: u32,
    s3: u32,
) -> f32 {
    let ia = (s0 / MET_STEP) as usize;
    let ib = (s1 / MET_STEP) as usize;
    let ic = (s2 / MET_STEP) as usize;
    let id = (s3 / MET_STEP) as usize;
    let ra = s0 % MET_STEP;
    let rb = s1 % MET_STEP;
    let rc = s2 % MET_STEP;
    let rd = s3 % MET_STEP;
    let fa = (ra as f32) * 0.2;
    let fb = (rb as f32) * 0.2;
    let fc = (rc as f32) * 0.2;
    let fd = (rd as f32) * 0.2;
    let ma = 1.0 - fa;
    let mb = 1.0 - fb;
    let mc = 1.0 - fc;
    let md = 1.0 - fd;

    let nb = if rb == 0 { 1usize } else { 2usize };
    let nc = if rc == 0 { 1usize } else { 2usize };
    let nd = if rd == 0 { 1usize } else { 2usize };
    let row0 = ia * MET_OPP_TRIPLES;
    let row1 = row0 + MET_OPP_TRIPLES;

    let mut acc = 0.0f32;
    for db in 0..nb {
        let wb = if db == 0 { mb } else { fb };
        let b_off = (ib + db) * MET_DIM * MET_DIM;
        for dc in 0..nc {
            let wbc = wb * if dc == 0 { mc } else { fc };
            let bc_off = b_off + (ic + dc) * MET_DIM + id;
            for dd in 0..nd {
                let wbcd = wbc * if dd == 0 { md } else { fd };
                let tri = opp_lut[bc_off + dd] as usize;
                let val = if ra == 0 {
                    table[row0 + tri]
                } else {
                    ma * table[row0 + tri] + fa * table[row1 + tri]
                };
                acc += wbcd * val;
            }
        }
    }
    acc.clamp(0.0, 1.0)
}

struct MatchEquityData {
    table: Box<[f32; MET_LEN]>,
    /// Flat 21^3 -> canonical opponent-triple index LUT (~18 KB) for branchless O(1) indexing.
    opp_lut: Box<[u16; MET_DIM * MET_DIM * MET_DIM]>,
    /// Sound basis-point upper bound on `exact_terminal_win_prob([0, 0, g, +inf], 2)` for a
    /// non-leading seat `g` points (`1..=26`) behind 2 tied overtime leaders.
    overtime_nonleader_ub: [i32; 27],
}

fn build_match_equity_data() -> MatchEquityData {
    let mut table: Box<[f32; MET_LEN]> = vec![0.0f32; MET_LEN]
        .into_boxed_slice()
        .try_into()
        .expect("exact MET_LEN");

    // 1. Exact terminal/overtime boundary where any seat has reached >= 100 (index == 20)
    for a in 0..MET_DIM {
        for o1 in 0..MET_DIM {
            for o2 in o1..MET_DIM {
                for o3 in o2..MET_DIM {
                    if a == 20 || o3 == 20 {
                        table[met_canon_idx(a, o1, o2, o3)] = exact_terminal_win_prob(
                            [
                                (a as u32) * MET_STEP,
                                (o1 as u32) * MET_STEP,
                                (o2 as u32) * MET_STEP,
                                (o3 as u32) * MET_STEP,
                            ],
                            0,
                        );
                    }
                }
            }
        }
    }

    // 2. Precompute flat 21^3 -> canonical opp_triple_idx LUT (18 KB) and non-zero corner
    //    offsets & weights per transition for zero-branch, zero-call backward DAG DP.
    let mut opp_lut = vec![0u16; MET_DIM * MET_DIM * MET_DIM];
    for b in 0..MET_DIM {
        for c in 0..MET_DIM {
            for d in 0..MET_DIM {
                opp_lut[(b * MET_DIM + c) * MET_DIM + d] = opp_triple_idx(b, c, d) as u16;
            }
        }
    }

    struct PrecompTrans {
        dp: [u32; 4],
        w: f32,
        da: usize,
        ra_nonzero: bool,
        fa: f32,
        ma: f32,
        n_bcd: usize,
        bcd: [(usize, f32); 8],
    }

    let transitions = met_transitions();
    let mut precomp: Vec<PrecompTrans> = Vec::with_capacity(transitions.len());
    for &(dp, w) in transitions {
        let da = (dp[0] / MET_STEP) as usize;
        let ra = dp[0] % MET_STEP;
        let fa = (ra as f32) * 0.2;
        let ma = 1.0 - fa;

        let db0 = (dp[1] / MET_STEP) as usize;
        let rb = dp[1] % MET_STEP;
        let fb = (rb as f32) * 0.2;
        let mb = 1.0 - fb;
        let nb = if rb == 0 { 1usize } else { 2usize };

        let dc0 = (dp[2] / MET_STEP) as usize;
        let rc = dp[2] % MET_STEP;
        let fc = (rc as f32) * 0.2;
        let mc = 1.0 - fc;
        let nc = if rc == 0 { 1usize } else { 2usize };

        let dd0 = (dp[3] / MET_STEP) as usize;
        let rd = dp[3] % MET_STEP;
        let fd = (rd as f32) * 0.2;
        let md = 1.0 - fd;
        let nd = if rd == 0 { 1usize } else { 2usize };

        let mut bcd = [(0usize, 0.0f32); 8];
        let mut n_bcd = 0usize;
        for eb in 0..nb {
            let wb = w * if eb == 0 { mb } else { fb };
            for ec in 0..nc {
                let wbc = wb * if ec == 0 { mc } else { fc };
                for ed in 0..nd {
                    let wbcd = wbc * if ed == 0 { md } else { fd };
                    let flat_off = ((db0 + eb) * MET_DIM + (dc0 + ec)) * MET_DIM + (dd0 + ed);
                    bcd[n_bcd] = (flat_off, wbcd);
                    n_bcd += 1;
                }
            }
        }
        precomp.push(PrecompTrans {
            dp,
            w,
            da,
            ra_nonzero: ra != 0,
            fa,
            ma,
            n_bcd,
            bcd,
        });
    }

    // 3. Exact single-pass backward DP in decreasing order of `sum = a + o1 + o2 + o3` (`76..=0`)
    //    over canonical opponent-sorted non-terminal states `0 <= o1 <= o2 <= o3 < 20`.
    for sum in (0..=76usize).rev() {
        let a_max = sum.min(19);
        for a in 0..=a_max {
            let rem1 = sum - a;
            if rem1 > 57 {
                continue;
            }
            let base0 = (a as u32) * MET_STEP;
            for o1 in 0..=19usize {
                if o1 * 3 > rem1 {
                    break;
                }
                let rem2 = rem1 - o1;
                if rem2 > 38 {
                    continue;
                }
                let base1 = (o1 as u32) * MET_STEP;
                for o2 in o1..=19usize {
                    if o2 * 2 > rem2 {
                        break;
                    }
                    let o3 = rem2 - o2;
                    if o3 < o2 || o3 > 19 {
                        continue;
                    }
                    let base2 = (o2 as u32) * MET_STEP;
                    let base3 = (o3 as u32) * MET_STEP;
                    let base_opp_off = (o1 * MET_DIM + o2) * MET_DIM + o3;

                    let mut ev = 0.0f32;
                    for t in &precomp {
                        let n0 = base0 + t.dp[0];
                        let n1 = base1 + t.dp[1];
                        let n2 = base2 + t.dp[2];
                        let n3 = base3 + t.dp[3];
                        if n0 >= 100 || n1 >= 100 || n2 >= 100 || n3 >= 100 {
                            ev += t.w * exact_terminal_win_prob([n0, n1, n2, n3], 0);
                        } else {
                            let row0 = (a + t.da) * MET_OPP_TRIPLES;
                            if t.ra_nonzero {
                                let row1 = row0 + MET_OPP_TRIPLES;
                                let mut sub = 0.0f32;
                                for &(flat_off, wbcd) in &t.bcd[..t.n_bcd] {
                                    let tri = opp_lut[base_opp_off + flat_off] as usize;
                                    sub += wbcd
                                        * (t.ma * table[row0 + tri] + t.fa * table[row1 + tri]);
                                }
                                ev += sub;
                            } else {
                                let mut sub = 0.0f32;
                                for &(flat_off, wbcd) in &t.bcd[..t.n_bcd] {
                                    let tri = opp_lut[base_opp_off + flat_off] as usize;
                                    sub += wbcd * table[row0 + tri];
                                }
                                ev += sub;
                            }
                        }
                    }

                    table[a * MET_OPP_TRIPLES + (opp_lut[base_opp_off] as usize)] =
                        ev.clamp(0.0, 1.0);
                }
            }
        }
    }

    // 4. Precompute strictly sound overtime non-leader upper bounds for gaps g = 1..=26
    //    (two opponents tied at 0, us at g, 4th opponent at 1000 so 4th opponent never beats us).
    let mut overtime_nonleader_ub = [0i32; 27];
    for (g, slot) in overtime_nonleader_ub.iter_mut().enumerate().skip(1) {
        let p = exact_terminal_win_prob([100, 100, 100 + g as u32, 1100], 2);
        *slot = (((p as f64) * 10_000.0 + 0.5 + 1e-2).floor() as i32).min(10_000);
    }

    let opp_lut: Box<[u16; MET_DIM * MET_DIM * MET_DIM]> = opp_lut
        .into_boxed_slice()
        .try_into()
        .expect("exact MET_DIM^3");

    MatchEquityData {
        table,
        opp_lut,
        overtime_nonleader_ub,
    }
}

#[inline]
fn match_equity_data() -> &'static MatchEquityData {
    static MET: OnceLock<MatchEquityData> = OnceLock::new();
    MET.get_or_init(build_match_equity_data)
}

/// Ensure the process-wide `21^4` Match Equity Table is initialized before starting any per-move
/// wall-clock think deadline so one-time initialization never eats the first move's think cap.
#[inline]
pub(crate) fn warm_up_met(mctx: &MatchEvalContext) {
    if mctx.is_match_round() {
        let _ = match_equity_data();
    }
}

#[cfg(test)]
#[inline]
fn match_equity_table() -> &'static [f32; MET_LEN] {
    &match_equity_data().table
}

/// 4-player Hearts Match Equity Table lookup: probability in `[0.0, 1.0]` that `seat` wins the
/// match from cumulative scoreboard `scores`.
/// - When any seat has `>= 100`: exact terminal win/loss for a sole minimum, or realistic 1-round
///   overtime tie equity when 2+ seats tie for the minimum.
/// - When all seats are `< 100`: quadrilinear interpolation over the canonical `21^4` (step-5) MET,
///   floored by the `s_seat = 100` overtime equity when 2+ opponents tie for min `>= 74` to preserve
///   strict monotonicity across the `99 -> 100` boundary even off the 5-pt grid.
#[inline]
pub fn match_win_prob(scores: [u32; 4], seat: u8) -> f32 {
    let s = (seat & 3) as usize;
    if scores[0] >= 100 || scores[1] >= 100 || scores[2] >= 100 || scores[3] >= 100 {
        return exact_terminal_win_prob(scores, s);
    }
    let data = match_equity_data();
    let s0 = scores[s];
    let s1 = scores[(s + 1) & 3];
    let s2 = scores[(s + 2) & 3];
    let s3 = scores[(s + 3) & 3];
    let p = met_quadrilinear(&data.table, &data.opp_lut, s0, s1, s2, s3);

    // If 2..=3 seats tie for global_min >= 74, floor each non-leader by exact overtime equity at
    // s0 = 100 (preserving strict monotonicity across 99 -> 100 off the 5-pt grid) and subtract
    // the non-leaders' total floor bump equally from the tied leaders so all 4 probs sum to 1.0.
    let global_min = s0.min(s1).min(s2).min(s3);
    if global_min >= 74 {
        let min_ties = u32::from(scores[0] == global_min)
            + u32::from(scores[1] == global_min)
            + u32::from(scores[2] == global_min)
            + u32::from(scores[3] == global_min);
        if (2..=3).contains(&min_ties) {
            if s0 > global_min {
                let ot_floor = exact_terminal_win_prob([100, s1, s2, s3], 0);
                if ot_floor > p {
                    return ot_floor;
                }
            } else {
                let mut total_bump = 0.0f32;
                for k in 0..4usize {
                    if scores[k] > global_min {
                        let k0 = scores[k];
                        let k1 = scores[(k + 1) & 3];
                        let k2 = scores[(k + 2) & 3];
                        let k3 = scores[(k + 3) & 3];
                        let pk = met_quadrilinear(&data.table, &data.opp_lut, k0, k1, k2, k3);
                        let ot_k = exact_terminal_win_prob([100, k1, k2, k3], 0);
                        if ot_k > pk {
                            total_bump += ot_k - pk;
                        }
                    }
                }
                if total_bump > 0.0 {
                    return (p - total_bump / (min_ties as f32)).max(0.0);
                }
            }
        }
    }
    p
}

/// Local Match Equity sensitivity in basis points per penalty point around `mctx.base_scores`.
/// - Returns `100` on Round 1 (`!mctx.is_match_round()`), matching the exact `-100 cp/pt` scale.
/// - On match rounds, computes finite-difference sensitivity across own (`+6`, `+13`) and opponent
///   (`+6`, `+13`) perturbations so Stage-2 gaps and heuristic priors scale faithfully with MET bp/pt.
pub(crate) fn match_leverage_bp_per_pt(mctx: &MatchEvalContext, seat: u8) -> i32 {
    if !mctx.is_match_round() {
        return 100;
    }
    let base = mctx.base_scores;
    let p0 = match_win_prob(base, seat);
    let mut max_rate = 0.0f32;

    for target in 0..4usize {
        for &delta in &[6u32, 13u32] {
            let mut sc = base;
            sc[target] = sc[target].saturating_add(delta);
            let p1 = match_win_prob(sc, seat);
            let rate = (p0 - p1).abs() * 10_000.0 / (delta as f32);
            if rate > max_rate {
                max_rate = rate;
            }
        }
    }

    (max_rate.round() as i32).clamp(15, 900)
}

#[inline]
pub(crate) fn apply_moon_scoring(penalties: [u8; 4]) -> [u8; 4] {
    for (i, &p) in penalties.iter().enumerate() {
        if p == 26 {
            let mut eff = [26u8; 4];
            eff[i] = 0;
            return eff;
        }
    }
    penalties
}

/// Match-aware utility for `seat` given effective round penalties `eff`.
/// - Fast Round-1 path (`base_scores == [0, 0, 0, 0]`): exact `-(eff[s] as i32) * 100`
///   (zero MET overhead, 100% linear exactness on single Round-1 hands).
/// - Match path (`base_scores != [0, 0, 0, 0]`):
///   `round(match_win_prob(base + eff, seat) * 10_000) - 2 * eff[s]` (basis points of match win
///   equity minus a tiny `-2 * eff[s]` tiebreaker so fewer penalty points always breaks exact ties).
#[inline]
pub(crate) fn utility_for_seat(eff: [u8; 4], seat: u8, mctx: &MatchEvalContext) -> i32 {
    let s = seat as usize;
    if !mctx.is_match_round() {
        return -(eff[s] as i32) * 100;
    }
    let final_scores = [
        mctx.base_scores[0].saturating_add(eff[0] as u32),
        mctx.base_scores[1].saturating_add(eff[1] as u32),
        mctx.base_scores[2].saturating_add(eff[2] as u32),
        mctx.base_scores[3].saturating_add(eff[3] as u32),
    ];
    let win_bp = (match_win_prob(final_scores, seat) * 10_000.0).round() as i32;
    let mut u = win_bp - (eff[s] as i32) * 2;
    // In truncated/synthetic positions (< 26 total pts) where a flagged `moon_threat_opponent`
    // remains the SOLE point-taker (unbroken moon), penalize feeding them so we never reward
    // piling points onto an unstopped moon shooter. (Never fires in full 52-card rounds, where
    // sole-taker == 26 is already flipped to `[26, 26, 26, 0]` by `apply_moon_scoring`; strictly
    // non-positive so `compute_upper_bound` stays 100% sound.)
    if let Some(sh) = mctx.moon_threat_opponent
        && sh != seat
        && eff[sh as usize] > 0
        && eff
            .iter()
            .enumerate()
            .all(|(i, &p)| i == sh as usize || p == 0)
    {
        u -= (eff[sh as usize] as i32) * 200;
    }
    u
}

/// Locally linearized 4×4 Match Equity model for non-bust match-round Max^n
/// (`max_i(base_scores[i] + root_penalties[i]) + root_rem_pts < 100`).
/// Actual Shoot-the-Moon leaves (`eff.contains(&26)`) still evaluate via exact `utility_for_seat`
/// (capturing any `>= 100` moon-bust discontinuity accurately), while all non-moon branches keep
/// `z.moon_dead` TT compression once `takers >= 2` and O(1) exact linear UB — yielding 5–15×
/// faster non-bust match-round solves even when moon is still possible at the root!
#[derive(Clone, Copy, Debug)]
pub(crate) struct LinearMet {
    pub base_bp: [i32; 4],
    /// Signed equity delta in basis points per effective penalty point taken by seat `j`,
    /// from seat `s`'s perspective (`weights[s][s] <= -2`, `weights[s][j] >= 0` for `j != s`).
    pub weights: [[i32; 4]; 4],
    /// Precomputed `max_{j != s} weights[s][j]` for O(1) linear upper bound.
    pub max_opp_weight: [i32; 4],
}

impl LinearMet {
    pub(crate) fn try_build(
        mctx: &MatchEvalContext,
        root_penalties: [u8; 4],
        root_rem_pts: u8,
    ) -> Option<Self> {
        if !mctx.is_match_round() {
            return None;
        }
        let mut cur = [0u32; 4];
        for i in 0..4usize {
            cur[i] = mctx.base_scores[i].saturating_add(root_penalties[i] as u32);
            let raw_max = cur[i].saturating_add(root_rem_pts as u32);
            if raw_max >= 100 {
                return None;
            }
        }

        let mut base_bp = [0i32; 4];
        let mut weights = [[0i32; 4]; 4];
        let mut max_opp_weight = [0i32; 4];
        let target_delta = (root_rem_pts as u32).clamp(4, 10);

        for s in 0..4usize {
            let p0 = match_win_prob(cur, s as u8) as f64;
            let mut max_opp = 0i32;
            let mut pen_offset = 0i32;
            for j in 0..4usize {
                let max_safe_d = 99u32.saturating_sub(cur[j]).max(1);
                let d = target_delta.min(max_safe_d);
                let mut sc = cur;
                sc[j] = sc[j].saturating_add(d);
                let p1 = match_win_prob(sc, s as u8) as f64;
                let diff_bp = ((p1 - p0) * 10_000.0 / (d as f64)).round() as i32;
                let w = if j == s {
                    diff_bp.min(0) - 2
                } else {
                    let pos = diff_bp.max(0);
                    if pos > max_opp {
                        max_opp = pos;
                    }
                    pos
                };
                weights[s][j] = w;
                pen_offset += w * (root_penalties[j] as i32);
            }
            base_bp[s] =
                (p0 * 10_000.0).round() as i32 - 2 * (root_penalties[s] as i32) - pen_offset;
            max_opp_weight[s] = max_opp;
        }

        Some(Self {
            base_bp,
            weights,
            max_opp_weight,
        })
    }

    #[inline]
    pub(crate) fn utility_for_seat(&self, eff: [u8; 4], seat: u8, mctx: &MatchEvalContext) -> i32 {
        if eff.contains(&26) {
            return utility_for_seat(eff, seat, mctx);
        }
        let s = seat as usize;
        let w = &self.weights[s];
        let mut u = (self.base_bp[s]
            + w[0] * (eff[0] as i32)
            + w[1] * (eff[1] as i32)
            + w[2] * (eff[2] as i32)
            + w[3] * (eff[3] as i32))
            .min(10_000 - 2 * (eff[s] as i32));
        if let Some(sh) = mctx.moon_threat_opponent
            && sh != seat
            && eff[sh as usize] > 0
            && eff
                .iter()
                .enumerate()
                .all(|(i, &p)| i == sh as usize || p == 0)
        {
            u -= (eff[sh as usize] as i32) * 200;
        }
        u
    }
}

// ============================================================================
// Compact Zero-Allocation BitState
// ============================================================================

/// Extract public 4-bit suit void masks per seat from `UnseenTracker`.
pub(crate) fn tracker_known_voids(tracker: &super::UnseenTracker) -> [u8; 4] {
    let mut voids = [0u8; 4];
    for seat in PlayerPosition::LOOP {
        let mut mask = 0u8;
        for suit in Suit::ALL {
            if tracker.is_void(seat, suit) {
                mask |= 1u8 << (suit as u8);
            }
        }
        voids[seat.index()] = mask;
    }
    voids
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BitState {
    pub hands: [u64; 4],
    pub trick_cards: [(u8, u8); 4], // (seat_idx, card_bit)
    pub trick_len: u8,
    pub trick_leader: u8,
    pub trick_lead_suit: u8,
    pub trick_winner: u8,
    pub trick_win_rank: u8,
    pub trick_pts: u8,
    pub hearts_broken: bool,
    pub is_first_trick: bool,
    pub penalties: [u8; 4],
    /// Public 4-bit suit void mask per seat (`(known_voids[seat] & (1 << suit)) != 0`).
    /// Excluded from `EndgameTT` Zobrist hash (exact double-dummy Max^n is invariant to it).
    pub known_voids: [u8; 4],
}

impl BitState {
    /// Construct a fair `BitState` from pre-sampled `[u64; 4]` hand masks + public round metadata.
    /// NEVER reads `round.hand(opponent)`.
    #[allow(dead_code)]
    pub(crate) fn from_masks_and_round(hands: [u64; 4], round: &RoundState) -> Self {
        Self::from_masks_round_and_voids(hands, round, [0u8; 4])
    }

    /// Construct a fair `BitState` with pre-populated public `known_voids` from `UnseenTracker`.
    /// NEVER reads `round.hand(opponent)`.
    pub(crate) fn from_masks_round_and_voids(
        hands: [u64; 4],
        round: &RoundState,
        known_voids: [u8; 4],
    ) -> Self {
        Self::with_hands_and_round_meta(hands, round, known_voids)
    }

    /// Construct a double-dummy `BitState` directly from exact hands (for unit tests only).
    #[cfg(test)]
    pub(crate) fn from_round_perfect(round: &RoundState) -> Self {
        let mut hands = [0u64; 4];
        for seat in PlayerPosition::LOOP {
            hands[seat.index()] = hand_to_mask(round.hand(seat));
        }
        Self::with_hands_and_round_meta(hands, round, [0u8; 4])
    }

    fn with_hands_and_round_meta(
        hands: [u64; 4],
        round: &RoundState,
        mut known_voids: [u8; 4],
    ) -> Self {
        let trick = round.current_trick();
        let leader = trick.leader().index() as u8;
        let plays = trick.plays();
        debug_assert!(
            plays.len() < 4,
            "BitState expects an in-progress trick with < 4 plays, got {}",
            plays.len()
        );
        let mut trick_cards = [(0u8, 0u8); 4];
        let mut trick_len = 0u8;
        let mut trick_lead_suit = 0u8;
        let mut trick_winner = leader;
        let mut trick_win_rank = 0u8;
        let mut trick_pts = 0u8;

        for (i, play) in plays.iter().enumerate().take(4) {
            let seat = play.position.index() as u8;
            let bit = card_to_bit(play.card);
            let suit = bit / 13;
            let rank = bit % 13;
            trick_cards[i] = (seat, bit);
            if i == 0 {
                trick_lead_suit = suit;
                trick_winner = seat;
                trick_win_rank = rank;
            } else {
                if suit != trick_lead_suit {
                    known_voids[seat as usize] |= 1u8 << trick_lead_suit;
                } else if rank > trick_win_rank {
                    trick_winner = seat;
                    trick_win_rank = rank;
                }
            }
            trick_pts = trick_pts.saturating_add(card_penalty(bit));
            trick_len += 1;
        }

        let penalties = round.penalty_totals();
        let is_first_trick = round.is_first_trick();

        Self {
            hands,
            trick_cards,
            trick_len,
            trick_leader: leader,
            trick_lead_suit,
            trick_winner,
            trick_win_rank,
            trick_pts,
            hearts_broken: round.hearts_broken(),
            is_first_trick,
            penalties,
            known_voids,
        }
    }

    #[inline]
    pub(crate) fn to_play(self) -> u8 {
        (self.trick_leader + self.trick_len) & 3
    }

    #[inline]
    pub(crate) fn all_hands_mask(&self) -> u64 {
        self.hands[0] | self.hands[1] | self.hands[2] | self.hands[3]
    }

    #[inline]
    pub(crate) fn canonical_trick_win_mask(&self) -> u64 {
        if self.trick_len == 0 {
            0
        } else {
            1u64 << (self.trick_lead_suit * 13 + self.trick_win_rank)
        }
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn trick_mask(&self) -> u64 {
        let mut m = 0u64;
        for &(_, bit) in self.trick_cards.iter().take(self.trick_len as usize) {
            m |= 1u64 << bit;
        }
        m
    }

    #[inline]
    pub(crate) fn remaining_penalty_points(&self) -> u8 {
        let alive = self.all_hands_mask();
        let hearts = (alive & HEARTS_MASK).count_ones() as u8;
        let qs = if (alive & QS_MASK) != 0 { 13 } else { 0 };
        hearts + qs + self.trick_pts
    }

    /// Exact legal move bitmask matching `hearts_core::model::round::RoundState::validate_play`.
    #[inline]
    pub(crate) fn legal_mask(&self, seat: u8) -> u64 {
        let hand = self.hands[seat as usize];
        if hand == 0 {
            return 0;
        }

        if self.trick_len == 0 {
            if self.is_first_trick && (hand & TWO_OF_CLUBS_MASK) != 0 {
                return TWO_OF_CLUBS_MASK;
            }
            if self.hearts_broken {
                return hand;
            }
            let non_hearts = hand & NON_HEARTS_MASK;
            if non_hearts != 0 { non_hearts } else { hand }
        } else {
            let follow = hand & SUIT_MASKS[self.trick_lead_suit as usize];
            if follow != 0 {
                return follow;
            }
            if self.is_first_trick && self.trick_lead_suit == 0 {
                let non_pen = hand & !PENALTY_MASK;
                if non_pen != 0 {
                    return non_pen;
                }
            }
            hand
        }
    }

    /// Play `card_bit` for `seat`. Returns `(next_state, Some((winner, trick_pts)))` if the trick
    /// completed, otherwise `(next_state, None)`.
    #[inline]
    pub(crate) fn play_card(&self, seat: u8, card_bit: u8) -> (Self, Option<(u8, u8)>) {
        let mut next = *self;
        let was_hearts_broken = self.hearts_broken;
        next.hands[seat as usize] &= !(1u64 << card_bit);
        if is_penalty_bit(card_bit) {
            next.hearts_broken = true;
        }

        let suit = card_bit / 13;
        let rank = card_bit % 13;
        let pts = card_penalty(card_bit);

        if next.trick_len == 0 {
            if suit == 3 && !was_hearts_broken {
                // Leading hearts while hearts are unbroken proves this seat is void in all non-hearts.
                next.known_voids[seat as usize] |= 0b0111;
            }
            next.trick_cards[0] = (seat, card_bit);
            next.trick_len = 1;
            next.trick_leader = seat;
            next.trick_lead_suit = suit;
            next.trick_winner = seat;
            next.trick_win_rank = rank;
            next.trick_pts = pts;
            (next, None)
        } else {
            let idx = next.trick_len as usize;
            next.trick_cards[idx] = (seat, card_bit);
            next.trick_len += 1;
            next.trick_pts = next.trick_pts.saturating_add(pts);
            if suit != next.trick_lead_suit {
                next.known_voids[seat as usize] |= 1u8 << next.trick_lead_suit;
            } else if rank > next.trick_win_rank {
                next.trick_winner = seat;
                next.trick_win_rank = rank;
            }
            if next.trick_len == 4 {
                let winner = next.trick_winner;
                let total_pts = next.trick_pts;
                next.penalties[winner as usize] =
                    next.penalties[winner as usize].saturating_add(total_pts);
                next.trick_len = 0;
                next.trick_leader = winner;
                next.trick_pts = 0;
                next.is_first_trick = false;
                (next, Some((winner, total_pts)))
            } else {
                (next, None)
            }
        }
    }
}

// ============================================================================
// Exact Card-Equivalence Pruning
// ============================================================================

/// Collapse tactically equivalent cards in `legal_mask`.
/// Two cards in the same suit in `legal_mask` are equivalent iff:
/// 1. Neither card is `Q♠` (carries 13 penalty points while `J♠`/`K♠` carry 0), AND
/// 2. No card strictly between them is still alive (in any player's hand or on the current trick).
#[inline]
pub(crate) fn prune_equivalent_mask(legal_mask: u64, state: &BitState) -> u64 {
    if legal_mask.count_ones() <= 1 {
        return legal_mask;
    }
    let alive = state.all_hands_mask() | state.canonical_trick_win_mask();
    let mut kept = 0u64;

    for suit in 0..4usize {
        let shift = suit * 13;
        let mut s_legal = (legal_mask >> shift) & 0x1FFF;
        if s_legal == 0 {
            continue;
        }
        if s_legal.count_ones() == 1 {
            kept |= s_legal << shift;
            continue;
        }
        let s_alive = (alive >> shift) & 0x1FFF;
        let mut prev_rank: u32 = 99;
        let mut s_kept = 0u64;
        while s_legal != 0 {
            let r = s_legal.trailing_zeros();
            s_legal &= s_legal - 1;

            let is_qs_boundary = suit == 2 && (r == 10 || prev_rank == 10);
            let keep = if prev_rank == 99 || is_qs_boundary {
                true
            } else {
                let between = ((1u64 << r) - 1) & !((1u64 << (prev_rank + 1)) - 1);
                (between & s_alive) != 0
            };

            if keep {
                s_kept |= 1u64 << r;
            }
            prev_rank = r;
        }
        kept |= s_kept << shift;
    }

    kept
}

/// Maps every card bit in `legal_mask` to its equivalence-class representative bit given the
/// bitmask `alive` of all cards still in hands or on the current trick.
/// Two cards in the same suit are equivalent iff neither is `Q♠` and no card strictly between
/// them is set in `alive`.
pub(crate) fn equivalence_reps_for_alive(legal_mask: u64, alive: u64) -> [u8; 52] {
    let mut reps = [0u8; 52];

    for suit in 0..4usize {
        let shift = suit * 13;
        let mut s_legal = (legal_mask >> shift) & 0x1FFF;
        if s_legal == 0 {
            continue;
        }
        let s_alive = (alive >> shift) & 0x1FFF;
        let mut prev_rank: u32 = 99;
        let mut cur_rep: u8 = 0;
        while s_legal != 0 {
            let r = s_legal.trailing_zeros();
            s_legal &= s_legal - 1;
            let bit = (shift as u8) + (r as u8);

            let is_qs_boundary = suit == 2 && (r == 10 || prev_rank == 10);
            let new_class = if prev_rank == 99 || is_qs_boundary {
                true
            } else {
                let between = ((1u64 << r) - 1) & !((1u64 << (prev_rank + 1)) - 1);
                (between & s_alive) != 0
            };

            if new_class {
                cur_rep = bit;
            }
            reps[bit as usize] = cur_rep;
            prev_rank = r;
        }
    }

    reps
}

/// Maps every card bit in `legal_mask` to its equivalence-class representative bit in `state`.
/// Used at the root of PIMC so we search only one representative per equivalence class in each
/// sampled world while still assigning exact scores to every legal root card.
pub(crate) fn root_equivalence_reps(legal_mask: u64, state: &BitState) -> [u8; 52] {
    let alive = state.all_hands_mask() | state.canonical_trick_win_mask();
    equivalence_reps_for_alive(legal_mask, alive)
}

// ============================================================================
// Canonical Mid-Trick Zobrist Hashing & 2-Way Depth-Preferred PV-TT (~2 MB)
// ============================================================================

struct ZobristKeys {
    hand_card: [[u64; 52]; 4],
    trick_len: [u64; 4],
    trick_lead_suit: [u64; 4],
    trick_winner: [u64; 4],
    trick_win_rank: [u64; 13],
    trick_pts: [u64; 27],
    leader: [u64; 4],
    hearts_broken: u64,
    is_first_trick: u64,
    moon_dead: u64,
    penalty: [[u64; 27]; 4],
    overtime_mode: u64,
    overtime_gap: [[u64; 54]; 4],
}

fn zobrist() -> &'static ZobristKeys {
    static KEYS: OnceLock<ZobristKeys> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut s = 0xD1B5_4A32_D192_ED03u64;
        let mut next = || {
            s = splitmix64(s);
            s
        };

        let mut hand_card = [[0u64; 52]; 4];
        for row in &mut hand_card {
            for slot in row.iter_mut() {
                *slot = next();
            }
        }
        let trick_len = [next(), next(), next(), next()];
        let trick_lead_suit = [next(), next(), next(), next()];
        let trick_winner = [next(), next(), next(), next()];
        let mut trick_win_rank = [0u64; 13];
        for slot in &mut trick_win_rank {
            *slot = next();
        }
        let mut trick_pts = [0u64; 27];
        for slot in &mut trick_pts {
            *slot = next();
        }
        let leader = [next(), next(), next(), next()];
        let hearts_broken = next();
        let is_first_trick = next();
        let moon_dead = next();
        let mut penalty = [[0u64; 27]; 4];
        for row in &mut penalty {
            for slot in row.iter_mut() {
                *slot = next();
            }
        }
        let overtime_mode = next();
        let mut overtime_gap = [[0u64; 54]; 4];
        for row in &mut overtime_gap {
            for slot in row.iter_mut() {
                *slot = next();
            }
        }

        ZobristKeys {
            hand_card,
            trick_len,
            trick_lead_suit,
            trick_winner,
            trick_win_rank,
            trick_pts,
            leader,
            hearts_broken,
            is_first_trick,
            moon_dead,
            penalty,
            overtime_mode,
            overtime_gap,
        }
    })
}

/// Canonical Zobrist hash returning `(struct_key, full_key)`:
/// - `struct_key` hashes exact hands, leader, flags, and canonical mid-trick state
///   `(trick_len, trick_lead_suit, trick_winner, trick_win_rank, trick_pts)` (ignoring dead losing
///   card identities on the current trick!). Used to index the separate 16K PV table so identical
///   card/trick structures with different penalty histories share PV hints without thrashing exact TT buckets.
/// - `full_key` additionally mixes in the exact (or moon-compressed / overtime-gap-compressed) penalty state
///   and indexes the main 2-way exact `EndgameTT`.
#[inline]
fn hash_bit_state_pair(
    state: &BitState,
    exact_penalties: bool,
    base_scores: [u32; 4],
    rem_pts: u8,
) -> (u64, u64) {
    let z = zobrist();
    let mut h = z.leader[state.trick_leader as usize];
    if state.hearts_broken {
        h ^= z.hearts_broken;
    }
    if state.is_first_trick {
        h ^= z.is_first_trick;
    }

    for (seat, &hand) in state.hands.iter().enumerate() {
        let mut m = hand;
        let row = &z.hand_card[seat];
        while m != 0 {
            let b = m.trailing_zeros() as usize;
            m &= m - 1;
            h ^= row[b];
        }
    }

    if state.trick_len > 0 {
        h ^= z.trick_len[state.trick_len as usize];
        h ^= z.trick_lead_suit[state.trick_lead_suit as usize];
        h ^= z.trick_winner[state.trick_winner as usize];
        h ^= z.trick_win_rank[state.trick_win_rank as usize];
        h ^= z.trick_pts[(state.trick_pts as usize).min(26)];
    }

    let struct_key = h;

    // Compressed moon/penalty state:
    // - On Round 1 OR Linearized Non-Bust Match Rounds (`!exact_penalties`): once 2+ seats have
    //   penalties, Shoot-the-Moon is impossible and continuation utility is strictly additive,
    //   so continuation penalties are independent of past totals (`z.moon_dead`).
    // - On Exact Non-Linear Bust/Overtime Match Rounds (`exact_penalties`):
    //   * When `takers >= 2` and any seat is already `>= 100` (overtime/terminal regime),
    //     `exact_terminal_win_prob` depends ONLY on relative gaps `scores[i] - min_score` clamped
    //     at `27 + rem_pts` (any seat >= 27 + rem_pts behind min_score can never catch min_score).
    //   * Otherwise hash exact accumulated penalties.
    let mut takers = 0u8;
    let mut sole_seat = 0usize;
    for (i, &p) in state.penalties.iter().enumerate() {
        if p > 0 {
            takers += 1;
            sole_seat = i;
        }
    }

    if takers >= 2 && !exact_penalties {
        h ^= z.moon_dead;
    } else if takers == 1 && !exact_penalties {
        let p = (state.penalties[sole_seat] as usize).min(26);
        h ^= z.penalty[sole_seat][p];
    } else if exact_penalties {
        let s0 = base_scores[0].saturating_add(state.penalties[0] as u32);
        let s1 = base_scores[1].saturating_add(state.penalties[1] as u32);
        let s2 = base_scores[2].saturating_add(state.penalties[2] as u32);
        let s3 = base_scores[3].saturating_add(state.penalties[3] as u32);
        let max_s = s0.max(s1).max(s2).max(s3);
        if takers >= 2 && max_s >= 100 {
            let min_s = s0.min(s1).min(s2).min(s3);
            let gap_cap = (27u32 + rem_pts as u32).min(53);
            h ^= z.overtime_mode;
            h ^= z.overtime_gap[0][(s0 - min_s).min(gap_cap) as usize];
            h ^= z.overtime_gap[1][(s1 - min_s).min(gap_cap) as usize];
            h ^= z.overtime_gap[2][(s2 - min_s).min(gap_cap) as usize];
            h ^= z.overtime_gap[3][(s3 - min_s).min(gap_cap) as usize];
        } else if takers > 0 {
            for (i, &p) in state.penalties.iter().enumerate() {
                h ^= z.penalty[i][(p as usize).min(26)];
            }
        }
    }

    (struct_key, h)
}

const ENDGAME_TT_BITS: usize = 16;
const ENDGAME_TT_BUCKETS: usize = 1 << ENDGAME_TT_BITS; // 65,536 buckets × 2 ways = 131,072 entries (~2 MB)
const ENDGAME_TT_MASK: usize = ENDGAME_TT_BUCKETS - 1;
const PV_TABLE_BITS: usize = 14;
const PV_TABLE_LEN: usize = 1 << PV_TABLE_BITS; // 16,384 direct-mapped PV entries (~128 KB)
const PV_TABLE_MASK: usize = PV_TABLE_LEN - 1;
const NO_MOVE: u8 = 255;

#[derive(Clone, Copy, Default)]
struct EndgameTTEntry {
    key: u64,
    remaining_penalties: [u8; 4],
    depth_left: u8,
    _pad: u8,
    search_gen: u16,
}

#[derive(Clone, Copy, Default)]
struct PvEntry {
    struct_tag: u32,
    best_move: u8,
    depth_left: u8,
    search_gen: u16,
}

enum TTProbe {
    Exact([u8; 4]),
    PvHint(u8),
    Miss,
}

struct EndgameTT {
    /// 2-way depth-preferred exact table indexed by `full_key` so distinct penalty histories
    /// on bust/exact match rounds never thrash the same 2-slot bucket.
    buckets: Vec<[EndgameTTEntry; 2]>,
    /// Separate 16K direct-mapped PV hint table indexed by `struct_key` (~128 KB).
    pv_table: Vec<PvEntry>,
    search_gen: u16,
}

impl EndgameTT {
    fn new() -> Self {
        Self {
            buckets: vec![[EndgameTTEntry::default(); 2]; ENDGAME_TT_BUCKETS],
            pv_table: vec![PvEntry::default(); PV_TABLE_LEN],
            search_gen: 1,
        }
    }

    /// Start a new independent `solve_pimc` / `solve_exact_state` call so no entries leak across
    /// separate search calls (preserves 100% deterministic node counts and `mctx` isolation).
    /// Within a single `solve_pimc` call, `mctx` (and `lin_met`) is constant and
    /// `hash_bit_state_pair` encodes all 4 exact hands, canonical mid-trick state, leader, flags,
    /// and penalty state, so exact subgames are safely reused across sampled worlds.
    fn begin_search(&mut self) {
        self.search_gen = self.search_gen.wrapping_add(1);
        if self.search_gen == 0 {
            for b in &mut self.buckets {
                b[0].search_gen = 0;
                b[1].search_gen = 0;
            }
            for p in &mut self.pv_table {
                p.search_gen = 0;
            }
            self.search_gen = 1;
        }
    }

    #[inline]
    fn probe(&self, struct_key: u64, full_key: u64) -> TTProbe {
        let bucket = &self.buckets[(full_key as usize) & ENDGAME_TT_MASK];
        let g = self.search_gen;
        if bucket[0].search_gen == g && bucket[0].key == full_key {
            return TTProbe::Exact(bucket[0].remaining_penalties);
        }
        if bucket[1].search_gen == g && bucket[1].key == full_key {
            return TTProbe::Exact(bucket[1].remaining_penalties);
        }
        let pv = &self.pv_table[(struct_key as usize) & PV_TABLE_MASK];
        let tag = (struct_key >> 32) as u32;
        if pv.search_gen == g && pv.struct_tag == tag && pv.best_move != NO_MOVE {
            return TTProbe::PvHint(pv.best_move);
        }
        TTProbe::Miss
    }

    #[inline]
    fn store(
        &mut self,
        struct_key: u64,
        full_key: u64,
        remaining_penalties: [u8; 4],
        best_move: u8,
        depth_left: u8,
    ) {
        // Skip trivial <= 1-card leaves (already O(1) resolved by `try_resolve_last_trick`)
        if depth_left <= 4 {
            return;
        }
        let g = self.search_gen;

        // Update 16K direct-mapped PV hint table indexed by `struct_key` (depth-preferred on same tag)
        if best_move != NO_MOVE {
            let tag = (struct_key >> 32) as u32;
            let pv = &mut self.pv_table[(struct_key as usize) & PV_TABLE_MASK];
            if pv.search_gen != g || pv.struct_tag != tag || depth_left >= pv.depth_left {
                *pv = PvEntry {
                    struct_tag: tag,
                    best_move,
                    depth_left,
                    search_gen: g,
                };
            }
        }

        // Update 2-way exact TT indexed by `full_key`
        let bucket = &mut self.buckets[(full_key as usize) & ENDGAME_TT_MASK];
        let entry = EndgameTTEntry {
            key: full_key,
            remaining_penalties,
            depth_left,
            _pad: 0,
            search_gen: g,
        };
        if bucket[0].search_gen == g && bucket[0].key == full_key {
            bucket[0] = entry;
        } else if bucket[1].search_gen == g && bucket[1].key == full_key {
            bucket[1] = entry;
        } else if bucket[0].search_gen != g {
            bucket[0] = entry;
        } else if bucket[1].search_gen != g {
            bucket[1] = entry;
        } else if depth_left >= bucket[0].depth_left {
            // Depth-preferred way 0; demote displaced entry into always-replace way 1
            bucket[1] = bucket[0];
            bucket[0] = entry;
        } else {
            bucket[1] = entry;
        }
    }
}

thread_local! {
    static ENDGAME_TT: RefCell<EndgameTT> = RefCell::new(EndgameTT::new());
}

// ============================================================================
// Endgame Move Ordering (stack-allocated, zero heap allocations)
// ============================================================================

#[inline]
fn order_endgame_moves(
    state: &BitState,
    seat: u8,
    pruned_mask: u64,
    pv_move: u8,
    killer_move: u8,
    mctx: &MatchEvalContext,
    out: &mut [u8; 13],
) -> usize {
    let mut scored = [(0i16, 0u8); 13];
    let mut len = 0usize;
    let mut m = pruned_mask;

    // Match-aware dynamic bust_target / kingmaker detection (zero overhead on Round 1)
    let (bust_target, my_proj, any_already_busted) = if mctx.is_match_round() && state.trick_len > 0
    {
        let my_p =
            mctx.base_scores[seat as usize].saturating_add(state.penalties[seat as usize] as u32);
        let mut any_100 = my_p >= 100;
        let mut sole_leader = my_p < 100;
        let mut best_t: Option<(u32, u8)> = None;
        for o in 0..4u8 {
            if o == seat {
                continue;
            }
            let op =
                mctx.base_scores[o as usize].saturating_add(state.penalties[o as usize] as u32);
            if op >= 100 {
                any_100 = true;
            }
            if op <= my_p {
                sole_leader = false;
            }
            if op >= 85 && best_t.is_none_or(|(bs, _)| op > bs) {
                best_t = Some((op, o));
            }
        }
        let bt = if sole_leader && !any_100 {
            best_t.map(|(_, o)| o)
        } else {
            None
        };
        (bt, my_p, any_100)
    } else {
        (None, 0, false)
    };

    if state.trick_len == 0 {
        let sole_self_moon = state.penalties[seat as usize] >= 10
            && state
                .penalties
                .iter()
                .enumerate()
                .all(|(i, &p)| i == seat as usize || p == 0);
        let other_hands = if sole_self_moon {
            state.all_hands_mask() & !state.hands[seat as usize]
        } else {
            0
        };
        // Leading: try PV/killer first, then bosses first when sole_self_moon is active,
        // otherwise low non-penalty cards, low hearts, high cards.
        while m != 0 {
            let b = m.trailing_zeros() as u8;
            m &= m - 1;
            let key = if b == pv_move {
                -500
            } else if b == killer_move {
                -400
            } else if sole_self_moon {
                let rank = (b % 13) as i16;
                let suit = (b / 13) as usize;
                let other_suit = other_hands & SUIT_MASKS[suit];
                let above_mask = !(((1u64 << b) - 1) | (1u64 << b));
                let is_boss = (other_suit & above_mask) == 0;
                if is_boss {
                    if other_suit != 0 && suit == 3 {
                        -220 - rank
                    } else if other_suit != 0 {
                        -180 - rank
                    } else {
                        -120 - rank
                    }
                } else if suit == 3 {
                    40 - rank
                } else {
                    -rank
                }
            } else {
                let rank = (b % 13) as i16;
                let suit = b / 13;
                let mut k = rank;
                if b == QUEEN_OF_SPADES_BIT {
                    k += 100;
                } else if suit == 3 {
                    k += 20;
                }
                k
            };
            scored[len] = (key, b);
            len += 1;
        }
    } else {
        let lead_suit = state.trick_lead_suit;
        let follow = (pruned_mask & SUIT_MASKS[lead_suit as usize]) != 0;
        let w = state.trick_winner as usize;
        let w_proj = if mctx.is_match_round() {
            mctx.base_scores[w]
                .saturating_add(state.penalties[w] as u32)
                .saturating_add(state.trick_pts as u32)
        } else {
            0
        };
        let is_kingmake = |add_pts: u32| -> bool {
            if !mctx.is_match_round()
                || !mctx.bust_relevant
                || any_already_busted
                || state.trick_winner == seat
            {
                return false;
            }
            let wf = w_proj.saturating_add(add_pts);
            if wf < 100 {
                return false;
            }
            (0..4usize).any(|o| {
                if o == seat as usize {
                    return false;
                }
                let op = if o == w {
                    wf
                } else {
                    mctx.base_scores[o].saturating_add(state.penalties[o] as u32)
                };
                op <= my_proj
            })
        };

        if follow {
            let win_rank = state.trick_win_rank as i16;
            let is_fourth = state.trick_len == 3;
            let sole_self_moon = state.penalties[seat as usize] >= 10
                && state
                    .penalties
                    .iter()
                    .enumerate()
                    .all(|(i, &p)| i == seat as usize || p == 0);
            let fourth_winner_is_bust_target = is_fourth && bust_target == Some(state.trick_winner);
            let fourth_duck_kingmakes = is_fourth && state.trick_pts > 0 && is_kingmake(0);
            while m != 0 {
                let b = m.trailing_zeros() as u8;
                m &= m - 1;
                let key = if b == pv_move {
                    -500
                } else if b == killer_move {
                    -400
                } else {
                    let rank = (b % 13) as i16;
                    if sole_self_moon {
                        if rank > win_rank {
                            // Shooting moon: try overtakes descending before ducks
                            -100 - rank
                        } else {
                            // Cannot overtake: duck lowest first
                            rank
                        }
                    } else if is_fourth && state.trick_pts == 0 {
                        // Clean 4th-seat trick: dumping Q♠ under K♠/A♠ is almost always best
                        // (unless it kingmakes a rival); otherwise dump high!
                        if rank < win_rank && b == QUEEN_OF_SPADES_BIT {
                            if is_kingmake(13) {
                                40 - rank
                            } else if fourth_winner_is_bust_target {
                                -180
                            } else {
                                -100
                            }
                        } else if b == QUEEN_OF_SPADES_BIT {
                            50
                        } else {
                            -rank
                        }
                    } else if rank < win_rank {
                        // Duck with highest card below current winner first (especially Q♠ under K♠/A♠!)
                        let add_p = card_penalty(b) as u32;
                        if is_fourth && (fourth_duck_kingmakes || (add_p > 0 && is_kingmake(add_p)))
                        {
                            // Letting winner take this trick kingmakes a rival -> demote duck
                            40 - rank
                        } else if b == QUEEN_OF_SPADES_BIT {
                            if fourth_winner_is_bust_target {
                                -180
                            } else {
                                -100
                            }
                        } else if fourth_winner_is_bust_target {
                            -45 - rank
                        } else {
                            -20 - rank
                        }
                    } else {
                        // Overtaking: try lowest winning card first (avoid Q♠),
                        // or try overtaking earlier if ducking would kingmake a rival!
                        if b == QUEEN_OF_SPADES_BIT {
                            80
                        } else if fourth_duck_kingmakes {
                            -40 + rank
                        } else {
                            rank
                        }
                    }
                };
                scored[len] = (key, b);
                len += 1;
            }
        } else {
            // Void in lead suit: try PV/killer, then match-aware bust_target/kingmaker sloughs,
            // then dumping Q♠, highest hearts, high off-suit honors
            let sole_self_moon = state.penalties[seat as usize] >= 10
                && state
                    .penalties
                    .iter()
                    .enumerate()
                    .all(|(i, &p)| i == seat as usize || p == 0);
            let winner_is_bust_target = bust_target == Some(state.trick_winner);
            let km_qs = is_kingmake(13);
            let km_h = is_kingmake(1);
            while m != 0 {
                let b = m.trailing_zeros() as u8;
                m &= m - 1;
                let key = if b == pv_move {
                    -500
                } else if b == killer_move {
                    -400
                } else {
                    let rank = (b % 13) as i16;
                    let suit = b / 13;
                    if sole_self_moon {
                        // Shooting moon: discard lowest non-penalty losers first
                        if is_penalty_bit(b) { 50 + rank } else { rank }
                    } else if b == QUEEN_OF_SPADES_BIT {
                        if km_qs {
                            120
                        } else if winner_is_bust_target {
                            -260
                        } else {
                            -200
                        }
                    } else if suit == 3 {
                        if km_h {
                            40 + rank
                        } else if winner_is_bust_target && w_proj < 100 && w_proj + 1 >= 100 {
                            -240 - rank
                        } else if winner_is_bust_target {
                            -140 - rank
                        } else {
                            -100 - rank
                        }
                    } else if b == ACE_OF_SPADES_BIT || b == KING_OF_SPADES_BIT {
                        -80 - rank
                    } else {
                        -rank
                    }
                };
                scored[len] = (key, b);
                len += 1;
            }
        }
    }

    // Insertion sort on <= 13 elements (zero overhead)
    for i in 1..len {
        let item = scored[i];
        let mut j = i;
        while j > 0 && scored[j - 1].0 > item.0 {
            scored[j] = scored[j - 1];
            j -= 1;
        }
        scored[j] = item;
    }

    for i in 0..len {
        out[i] = scored[i].1;
    }
    len
}

// ============================================================================
// Exact Double-Dummy Endgame Solver (Max^n + TT + Equivalence Pruning)
// ============================================================================

#[derive(Clone, Debug)]
pub(crate) struct EndgamePimcResult {
    pub best_move: Card,
    pub candidate_scores: Vec<(Card, i32)>,
    pub nodes_searched: usize,
    pub worlds_solved: usize,
    pub tt_hits: usize,
}

struct WorldSolverCtx<'a> {
    mctx: MatchEvalContext,
    lin_met: Option<LinearMet>,
    deadline: Option<Instant>,
    cancel: Option<&'a AtomicBool>,
    nodes: usize,
    node_cap: usize,
    tt_hits: usize,
    killers: [[u8; 4]; 40],
}

impl<'a> WorldSolverCtx<'a> {
    #[inline]
    fn is_cancelled(&self) -> bool {
        self.cancel.is_some_and(|c| c.load(Ordering::Relaxed))
    }

    #[inline]
    fn check_abort(&mut self) -> bool {
        self.nodes += 1;
        if (self.nodes & 1023) == 0 {
            if self.is_cancelled() {
                return true;
            }
            if let Some(dl) = self.deadline
                && Instant::now() >= dl
            {
                return true;
            }
        }
        self.nodes > self.node_cap
    }
}

#[inline]
fn seat_played_in_current_trick(state: &BitState, target: u8) -> bool {
    ((target.wrapping_add(4).wrapping_sub(state.trick_leader)) & 3) < state.trick_len
}

/// Instant O(1) exact resolution of the final trick when every seat has at most 1 card remaining
/// and every seat that already played in the current trick has 0 cards left.
/// Eliminates recursive Max^n calls and avoids polluting the TT with trivial 1-card leaves.
#[inline]
fn try_resolve_last_trick(state: &BitState) -> Option<[u8; 4]> {
    if (state.hands[0] & state.hands[0].wrapping_sub(1)) != 0
        || (state.hands[1] & state.hands[1].wrapping_sub(1)) != 0
        || (state.hands[2] & state.hands[2].wrapping_sub(1)) != 0
        || (state.hands[3] & state.hands[3].wrapping_sub(1)) != 0
    {
        return None;
    }
    for i in 0..state.trick_len {
        let s = (state.trick_leader + i) & 3;
        if state.hands[s as usize] != 0 {
            return None;
        }
    }

    let mut penalties = state.penalties;
    let mut trick_len = state.trick_len;
    let mut lead_suit = state.trick_lead_suit;
    let mut winner = state.trick_winner;
    let mut win_rank = state.trick_win_rank;
    let mut trick_pts = state.trick_pts;
    let mut seat = state.to_play();

    while trick_len < 4 {
        let h = state.hands[seat as usize];
        if h == 0 {
            return Some(penalties);
        }
        let bit = lowest_bit(h);
        let suit = bit / 13;
        let rank = bit % 13;
        let pts = card_penalty(bit);
        if trick_len == 0 {
            lead_suit = suit;
            winner = seat;
            win_rank = rank;
            trick_pts = pts;
        } else {
            trick_pts = trick_pts.saturating_add(pts);
            if suit == lead_suit && rank > win_rank {
                winner = seat;
                win_rank = rank;
            }
        }
        trick_len += 1;
        seat = (seat + 1) & 3;
    }

    penalties[winner as usize] = penalties[winner as usize].saturating_add(trick_pts);
    Some(penalties)
}

/// Cheap 4th-seat (`trick_len == 3`) forced-capture lower bounds:
/// returns `(forced_self_pts, forced_opp)` where `forced_opp = Some((winner_seat, opp_pts))`
/// whenever `to_play` cannot overtake and `state.trick_winner` is forced to take `opp_pts`.
#[inline]
fn fourth_seat_forced_pts(state: &BitState, legal: u64, rem_pts: u8) -> (u8, Option<(u8, u8)>) {
    if state.trick_len != 3 {
        return (0, None);
    }
    let follow = legal & SUIT_MASKS[state.trick_lead_suit as usize];
    if follow != 0 {
        if (lowest_bit(follow) % 13) > state.trick_win_rank {
            let min_card_pen = if state.trick_lead_suit == 3 {
                1u8
            } else if follow == QS_MASK {
                13u8
            } else {
                0u8
            };
            return (
                state.trick_pts.saturating_add(min_card_pen).min(rem_pts),
                None,
            );
        }
        if (highest_bit(follow) % 13) < state.trick_win_rank {
            let min_card_pen = if state.trick_lead_suit == 3 {
                1u8
            } else if follow == QS_MASK {
                13u8
            } else {
                0u8
            };
            let opp_pts = state.trick_pts.saturating_add(min_card_pen).min(rem_pts);
            return (0, Some((state.trick_winner, opp_pts)));
        }
        (0, None)
    } else {
        let min_slough_pen = if (legal & !PENALTY_MASK) != 0 {
            0u8
        } else if (legal & HEARTS_MASK) != 0 {
            1u8
        } else {
            13u8
        };
        let opp_pts = state.trick_pts.saturating_add(min_slough_pen).min(rem_pts);
        (0, Some((state.trick_winner, opp_pts)))
    }
}

/// O(1) strictly sound upper bound on `LinearMet::utility_for_seat(final_raw, to_play, mctx)`
/// whenever Shoot-the-Moon is no longer achievable (`!moon_possible`).
#[inline]
pub(crate) fn compute_linear_upper_bound(
    state: &BitState,
    to_play: u8,
    legal: u64,
    rem_pts: u8,
    lin: &LinearMet,
) -> i32 {
    let s = to_play as usize;
    let w = &lin.weights[s];
    let (forced_self, forced_opp) = fourth_seat_forced_pts(state, legal, rem_pts);
    let mut u = lin.base_bp[s]
        + w[0] * (state.penalties[0] as i32)
        + w[1] * (state.penalties[1] as i32)
        + w[2] * (state.penalties[2] as i32)
        + w[3] * (state.penalties[3] as i32)
        + w[s] * (forced_self as i32);
    let rem_free = if let Some((opp_w, opp_pts)) = forced_opp {
        u += w[opp_w as usize] * (opp_pts as i32);
        rem_pts.saturating_sub(opp_pts)
    } else {
        rem_pts.saturating_sub(forced_self)
    };
    let my_min_pen = state.penalties[s].saturating_add(forced_self);
    (u + lin.max_opp_weight[s] * (rem_free as i32)).min(10_000 - 2 * (my_min_pen as i32))
}

/// Strictly sound upper bound on `utility_for_seat(final_raw, to_play, mctx)` whenever
/// Shoot-the-Moon is no longer possible (`!moon_possible`).
#[inline]
pub(crate) fn compute_upper_bound(
    state: &BitState,
    to_play: u8,
    legal: u64,
    rem_pts: u8,
    mctx: &MatchEvalContext,
) -> i32 {
    let s = to_play as usize;
    let (forced_pts, forced_opp) = fourth_seat_forced_pts(state, legal, rem_pts);

    let my_min_pen = state.penalties[s].saturating_add(forced_pts);
    if !mctx.is_match_round() {
        // Fast exact Round-1 path: utility is strictly `-100 * eff[s]`
        return -(my_min_pen as i32) * 100;
    }

    let rem_for_others = if let Some((_, opp_pts)) = forced_opp {
        rem_pts.saturating_sub(opp_pts) as u32
    } else {
        rem_pts.saturating_sub(forced_pts) as u32
    };
    let my_min_final = mctx.base_scores[s].saturating_add(my_min_pen as u32);

    let mut opp_min = [0u32; 3];
    let mut opp_max = [0u32; 3];
    let mut oi = 0usize;
    let mut any_already_busted = my_min_final >= 100;
    let mut any_opp_can_bust = false;
    let mut strictly_below = 0usize;
    let mut at_or_below = 0usize;
    let mut forced_ties = 0usize;
    let mut need_tie_all = 0u32;
    let mut need_beat_all = 0u32;

    for i in 0..4usize {
        if i == s {
            continue;
        }
        let opp_forced = match forced_opp {
            Some((ow, pts)) if ow as usize == i => pts as u32,
            _ => 0,
        };
        let cur = mctx.base_scores[i]
            .saturating_add(state.penalties[i] as u32)
            .saturating_add(opp_forced);
        if cur >= 100 {
            any_already_busted = true;
        }
        let max_gain = if forced_opp.is_some() {
            rem_for_others
        } else if (state.trick_len == 3 || seat_played_in_current_trick(state, i as u8))
            && state.trick_winner != i as u8
        {
            rem_for_others.min(rem_pts.saturating_sub(state.trick_pts) as u32)
        } else {
            rem_for_others
        };
        let hi = cur.saturating_add(max_gain);
        opp_min[oi] = cur;
        opp_max[oi] = hi;
        oi += 1;

        if hi >= 100 {
            any_opp_can_bust = true;
        }
        if hi < my_min_final {
            strictly_below += 1;
        } else if hi == my_min_final {
            forced_ties += 1;
        }
        if cur <= my_min_final {
            at_or_below += 1;
            need_tie_all = need_tie_all.saturating_add(my_min_final - cur);
            need_beat_all = need_beat_all.saturating_add(my_min_final + 1 - cur);
        }
    }

    let met_data = match_equity_data();

    // Regime A: Tight, strictly sound bound over all reachable terminal outcomes (`any >= 100`),
    // including Case T1 (`seat` finishes at `min_s`) AND Case T2 (`seat > min_s`, yet 2+ opponents
    // tie for `min_s` triggering a realistic overtime round!).
    let mut term_bp: i32 = if strictly_below > 0
        || need_tie_all > rem_for_others
        || (!any_already_busted && !any_opp_can_bust)
    {
        0
    } else {
        let can_bust_with_tie = if any_already_busted {
            true
        } else {
            (0..3usize).any(|k| {
                opp_max[k] >= 100
                    && need_tie_all
                        .saturating_add(100u32.saturating_sub(opp_min[k].max(my_min_final)))
                        <= rem_for_others
            })
        };
        if !can_bust_with_tie {
            0
        } else {
            let slack = rem_for_others - need_tie_all;
            let pushable = at_or_below - forced_ties;
            let mut min_opp_ties = at_or_below - (slack as usize).min(pushable);
            if min_opp_ties == 0 && !any_already_busted {
                let can_bust_with_strict_win = (0..3usize).any(|k| {
                    opp_max[k] >= 100
                        && need_beat_all
                            .saturating_add(100u32.saturating_sub(opp_min[k].max(my_min_final + 1)))
                            <= rem_for_others
                });
                if !can_bust_with_strict_win {
                    min_opp_ties = 1;
                }
            }
            let prob = 1.0f64 / ((1 + min_opp_ties) as f64);
            ((prob * 10_000.0 + 0.5 + 1e-2).floor() as i32).min(10_000)
        }
    };

    // Case T2 (realistic overtime tie when 2+ opponents tie at M < my_min_final) AND the
    // non-terminal `opp_min >= 74` overtime floor in `match_win_prob`:
    if term_bp < met_data.overtime_nonleader_ub[1] && my_min_final > 0 {
        let mut min_ot_gap = u32::MAX;
        const PAIRS: [(usize, usize, usize); 3] = [(0, 1, 2), (0, 2, 1), (1, 2, 0)];
        for &(j, k, m) in &PAIRS {
            let m_lo = opp_min[j].max(opp_min[k]);
            let m_hi_ot = opp_max[j].min(opp_max[k]);
            if m_lo > m_hi_ot || opp_max[m] < m_lo {
                continue;
            }
            let need_jk = (m_lo - opp_min[j])
                .saturating_add(m_lo - opp_min[k])
                .saturating_add(m_lo.saturating_sub(opp_min[m]));
            if need_jk > rem_for_others {
                continue;
            }
            let slack_jk = rem_for_others - need_jk;
            // (a) Terminal overtime tie at M < my_min_final
            if m_lo < my_min_final {
                let m_hi = m_hi_ot.min(my_min_final - 1);
                if any_already_busted {
                    let m_max = m_hi.min(m_lo.saturating_add(slack_jk / 2));
                    let g = my_min_final - m_max;
                    if g < min_ot_gap {
                        min_ot_gap = g;
                    }
                } else {
                    // Option 1: 3rd opponent `m` reaches >= 100
                    if opp_max[m] >= 100 {
                        let cost_m = 100u32.saturating_sub(opp_min[m].max(m_lo));
                        if cost_m <= slack_jk {
                            let m_max = m_hi.min(m_lo.saturating_add((slack_jk - cost_m) / 2));
                            let g = my_min_final - m_max;
                            if g < min_ot_gap {
                                min_ot_gap = g;
                            }
                        }
                    }
                    // Option 2: `seat` reaches >= 100 (raises seat's gap to `100 - M`)
                    let cost_s = 100u32.saturating_sub(my_min_final);
                    if cost_s <= slack_jk {
                        let m_max = m_hi.min(m_lo.saturating_add((slack_jk - cost_s) / 2));
                        let g = 100u32.saturating_sub(m_max).max(1);
                        if g < min_ot_gap {
                            min_ot_gap = g;
                        }
                    }
                }
            }
            // (b) Non-terminal `match_win_prob` overtime floor (only active when opp_min >= 74, all < 100)
            if !any_already_busted && m_hi_ot >= 74 {
                let m_hi_nt = m_hi_ot.min(99);
                if m_lo <= m_hi_nt {
                    let m_max = m_hi_nt.min(m_lo.saturating_add(slack_jk / 2));
                    if m_max >= 74 {
                        let g = 100 - m_max;
                        if g < min_ot_gap {
                            min_ot_gap = g;
                        }
                    }
                }
            }
        }
        if min_ot_gap >= 1 && (min_ot_gap as usize) < met_data.overtime_nonleader_ub.len() {
            term_bp = term_bp.max(met_data.overtime_nonleader_ub[min_ot_gap as usize]);
        }
    }

    // Regime B: Tight, strictly sound bound over all reachable non-terminal outcomes (`all < 100`).
    // Short-circuit immediately when `any_already_busted` OR `term_bp >= 10_000` (cont_bp <= 10_000).
    let cont_bp: i32 = if any_already_busted || term_bp >= 10_000 {
        0
    } else {
        let total_slack =
            (99 - my_min_final) + (99 - opp_min[0]) + (99 - opp_min[1]) + (99 - opp_min[2]);
        if total_slack < rem_for_others {
            0
        } else {
            let table = &met_data.table;
            let opp_lut = &met_data.opp_lut;
            let hi0 = opp_max[0].min(99);
            let hi1 = opp_max[1].min(99);
            let hi2 = opp_max[2].min(99);

            let max_p = if opp_min[0] / MET_STEP == hi0 / MET_STEP
                && opp_min[1] / MET_STEP == hi1 / MET_STEP
                && opp_min[2] / MET_STEP == hi2 / MET_STEP
            {
                let xs0 = [opp_min[0], hi0];
                let xs1 = [opp_min[1], hi1];
                let xs2 = [opp_min[2], hi2];
                let n0 = if opp_min[0] == hi0 { 1 } else { 2 };
                let n1 = if opp_min[1] == hi1 { 1 } else { 2 };
                let n2 = if opp_min[2] == hi2 { 1 } else { 2 };
                let mut best = 0.0f32;
                for &x0 in &xs0[..n0] {
                    for &x1 in &xs1[..n1] {
                        for &x2 in &xs2[..n2] {
                            let p = met_quadrilinear(table, opp_lut, my_min_final, x0, x1, x2);
                            if p > best {
                                best = p;
                            }
                        }
                    }
                }
                best
            } else {
                let ia = (my_min_final / MET_STEP) as usize;
                let ra = my_min_final % MET_STEP;
                let fa = (ra as f32) * 0.2;
                let ma = 1.0 - fa;
                let row0 = ia * MET_OPP_TRIPLES;
                let row1 = row0 + MET_OPP_TRIPLES;

                let b_lo = (opp_min[0] / MET_STEP) as usize;
                let b_hi = (hi0.div_ceil(MET_STEP) as usize).min(MET_DIM - 1);
                let c_lo = (opp_min[1] / MET_STEP) as usize;
                let c_hi = (hi1.div_ceil(MET_STEP) as usize).min(MET_DIM - 1);
                let d_lo = (opp_min[2] / MET_STEP) as usize;
                let d_hi = (hi2.div_ceil(MET_STEP) as usize).min(MET_DIM - 1);

                // A reachable opponent score `x_k >= opp_min[k]` puts positive weight on grid
                // vertex `v` ONLY if `x_k >= (5*v).saturating_sub(4)` (since `x_k <= 5*(v-1)`
                // has weight 0 on vertex `v`). Skipping `(b, c, d)` whose minimum required point
                // deltas exceed `rem_for_others` is 100% sound and tightly prunes unreachable cells.
                let mut best = 0.0f32;
                for b in b_lo..=b_hi {
                    let db = ((b as u32) * MET_STEP)
                        .saturating_sub(MET_STEP - 1)
                        .saturating_sub(opp_min[0]);
                    if db > rem_for_others {
                        break;
                    }
                    let rem_after_b = rem_for_others - db;
                    let b_off = b * MET_DIM * MET_DIM;
                    for c in c_lo..=c_hi {
                        let dc = ((c as u32) * MET_STEP)
                            .saturating_sub(MET_STEP - 1)
                            .saturating_sub(opp_min[1]);
                        if dc > rem_after_b {
                            break;
                        }
                        let rem_after_bc = rem_after_b - dc;
                        let bc_off = b_off + c * MET_DIM;
                        for d in d_lo..=d_hi {
                            let dd = ((d as u32) * MET_STEP)
                                .saturating_sub(MET_STEP - 1)
                                .saturating_sub(opp_min[2]);
                            if dd > rem_after_bc {
                                break;
                            }
                            let tri = opp_lut[bc_off + d] as usize;
                            let p = if ra == 0 {
                                table[row0 + tri]
                            } else {
                                ma * table[row0 + tri] + fa * table[row1 + tri]
                            };
                            if p > best {
                                best = p;
                            }
                        }
                    }
                }
                best
            };
            if max_p > 0.0 {
                (((max_p as f64) * 10_000.0 + 0.5 + 1e-2).floor() as i32).min(10_000)
            } else {
                0
            }
        }
    };

    let ub_bp = term_bp.max(cont_bp);
    ub_bp - (my_min_pen as i32) * 2
}

/// Strictly sound O(1) upper bound over all reachable Shoot-the-Moon outcomes from `state`
/// for `to_play`. Returns `i32::MIN` if no seat can feasibly reach 26 raw penalty points.
/// Combining `no_moon_ub.max(moon_ub)` yields a 100% sound upper bound even when
/// `moon_possible == true` (both on Round 1 and on linear/non-linear Match rounds).
#[inline]
pub(crate) fn compute_moon_upper_bound(
    state: &BitState,
    to_play: u8,
    legal: u64,
    rem_pts: u8,
    mctx: &MatchEvalContext,
) -> i32 {
    let (forced_self, forced_opp) = fourth_seat_forced_pts(state, legal, rem_pts);
    let mut moon_ub = i32::MIN;
    for j in 0..4u8 {
        let others_zero = state
            .penalties
            .iter()
            .enumerate()
            .all(|(k, &q)| k == j as usize || q == 0);
        if !others_zero {
            continue;
        }
        let j_max_gain = if forced_self > 0 && j != to_play {
            rem_pts.saturating_sub(forced_self)
        } else if let Some((ow, opp_pts)) = forced_opp
            && opp_pts > 0
            && j != ow
        {
            rem_pts.saturating_sub(opp_pts)
        } else if state.trick_len > 0
            && seat_played_in_current_trick(state, j)
            && state.trick_winner != j
        {
            rem_pts.saturating_sub(state.trick_pts)
        } else {
            rem_pts
        };
        if state.penalties[j as usize].saturating_add(j_max_gain) >= 26 {
            let mut moon_eff = [26u8; 4];
            moon_eff[j as usize] = 0;
            let u = utility_for_seat(moon_eff, to_play, mctx);
            if u > moon_ub {
                moon_ub = u;
            }
        }
    }
    moon_ub
}

/// Exact Max^n double-dummy search returning the equilibrium **final raw penalties** `[u8; 4]`
/// from `state` to the end of the round.
fn solve_maxn(
    state: &BitState,
    sctx: &mut WorldSolverCtx<'_>,
    tt: &mut EndgameTT,
    ply: usize,
) -> Option<[u8; 4]> {
    if sctx.check_abort() {
        return None;
    }

    let to_play = state.to_play();
    // Base case: round finished (or unbalanced test position where to_play has no cards)
    if state.hands[to_play as usize] == 0 {
        return Some(state.penalties);
    }

    // Fast exact terminal cutoff: no penalty cards remain anywhere (in hands or current trick)
    let rem_pts = state.remaining_penalty_points();
    if rem_pts == 0 {
        return Some(state.penalties);
    }

    // Fast O(1) exact cutoff for the final trick (every remaining seat has <= 1 forced card)
    if let Some(final_pen) = try_resolve_last_trick(state) {
        return Some(final_pen);
    }

    // Transposition table lookup (stores exact remaining penalties + PV move from this node).
    // Exact penalties are needed ONLY on non-linear bust/overtime match rounds (`is_match && lin_met.is_none()`).
    let exact_penalties = sctx.mctx.is_match_round() && sctx.lin_met.is_none();
    let (struct_key, full_key) =
        hash_bit_state_pair(state, exact_penalties, sctx.mctx.base_scores, rem_pts);
    let pv_move = match tt.probe(struct_key, full_key) {
        TTProbe::Exact(rem) => {
            sctx.tt_hits += 1;
            return Some([
                state.penalties[0].saturating_add(rem[0]),
                state.penalties[1].saturating_add(rem[1]),
                state.penalties[2].saturating_add(rem[2]),
                state.penalties[3].saturating_add(rem[3]),
            ]);
        }
        TTProbe::PvHint(mv) => mv,
        TTProbe::Miss => NO_MOVE,
    };

    let legal = state.legal_mask(to_play);
    if legal == 0 {
        return Some(state.penalties);
    }

    let depth_left = state.all_hands_mask().count_ones() as u8;
    let pruned = prune_equivalent_mask(legal, state);

    // Single legal move (or single equivalence class): skip move ordering and directly descend
    if pruned.count_ones() == 1 {
        let card_bit = lowest_bit(pruned);
        let (next_state, _) = state.play_card(to_play, card_bit);
        let final_raw = solve_maxn(&next_state, sctx, tt, ply + 1)?;
        let rem = [
            final_raw[0].saturating_sub(state.penalties[0]),
            final_raw[1].saturating_sub(state.penalties[1]),
            final_raw[2].saturating_sub(state.penalties[2]),
            final_raw[3].saturating_sub(state.penalties[3]),
        ];
        tt.store(struct_key, full_key, rem, card_bit, depth_left);
        return Some(final_raw);
    }

    // Strictly sound upper bound across BOTH `!moon_possible` and `moon_possible` nodes:
    // - When `moon_possible`, `moon_ub = max_over_feasible_shooters_j(exact utility_for_seat(moon_eff(j)))`
    //   and the combined bound `no_moon_ub.max(moon_ub)` is 100% sound in every regime!
    // - Round 1 (`!is_match`) OR Linearized Non-Bust Match Round (`lin_met.is_some()`): O(1) eager UB!
    // - Non-Linear Bust/Overtime Match Round (`exact_penalties`): compute UB lazily ONLY when a
    //   non-final child achieves `best_util >= moon_ub` and reaches `my_min_pen` (or a moon outcome),
    //   with an instant O(1) cutoff whenever `best_util >= 10_000`.
    let moon_possible = state.penalties.iter().enumerate().any(|(i, &p)| {
        let others_zero = state
            .penalties
            .iter()
            .enumerate()
            .all(|(j, &q)| j == i || q == 0);
        others_zero && p.saturating_add(rem_pts) >= 26
    });

    let moon_ub: i32 = if moon_possible {
        compute_moon_upper_bound(state, to_play, legal, rem_pts, &sctx.mctx)
    } else {
        i32::MIN
    };

    let mut cached_ub: Option<i32> = if let Some(ref lin) = sctx.lin_met {
        Some(compute_linear_upper_bound(state, to_play, legal, rem_pts, lin).max(moon_ub))
    } else if !sctx.mctx.is_match_round() {
        Some(compute_upper_bound(state, to_play, legal, rem_pts, &sctx.mctx).max(moon_ub))
    } else {
        None
    };

    let forced_self_pts: u8 = if cached_ub.is_none() {
        fourth_seat_forced_pts(state, legal, rem_pts).0
    } else {
        0
    };

    let ply_idx = ply.min(sctx.killers.len() - 1);
    let killer_move = sctx.killers[ply_idx][to_play as usize];
    let mut moves = [0u8; 13];
    let n_moves = order_endgame_moves(
        state,
        to_play,
        pruned,
        pv_move,
        killer_move,
        &sctx.mctx,
        &mut moves,
    );

    let mut best_raw = [0u8; 4];
    let mut best_util = i32::MIN;
    let mut best_move = moves[0];

    for (mi, &card_bit) in moves[..n_moves].iter().enumerate() {
        let (next_state, _) = state.play_card(to_play, card_bit);
        let child_raw = solve_maxn(&next_state, sctx, tt, ply + 1)?;
        let eff = apply_moon_scoring(child_raw);
        let u = if let Some(ref lin) = sctx.lin_met {
            lin.utility_for_seat(eff, to_play, &sctx.mctx)
        } else {
            utility_for_seat(eff, to_play, &sctx.mctx)
        };
        if u > best_util {
            best_util = u;
            best_raw = child_raw;
            best_move = card_bit;
            if mi + 1 < n_moves {
                let ub = if let Some(ub) = cached_ub {
                    ub
                } else if best_util < moon_ub {
                    i32::MAX
                } else if best_util >= 10_000 {
                    10_000
                } else if eff[to_play as usize]
                    == state.penalties[to_play as usize].saturating_add(forced_self_pts)
                    || eff.contains(&26)
                {
                    let computed = compute_upper_bound(state, to_play, legal, rem_pts, &sctx.mctx)
                        .max(moon_ub);
                    cached_ub = Some(computed);
                    computed
                } else {
                    i32::MAX
                };
                if best_util >= ub {
                    sctx.killers[ply_idx][to_play as usize] = card_bit;
                    break;
                }
            }
        }
    }

    sctx.killers[ply_idx][to_play as usize] = best_move;
    let rem = [
        best_raw[0].saturating_sub(state.penalties[0]),
        best_raw[1].saturating_sub(state.penalties[1]),
        best_raw[2].saturating_sub(state.penalties[2]),
        best_raw[3].saturating_sub(state.penalties[3]),
    ];
    tt.store(struct_key, full_key, rem, best_move, depth_left);
    Some(best_raw)
}

/// Adaptive per-world Max^n node cap in LIVE mode (`!deterministic`) so a single pathological
/// 40k–60k-node world never consumes the entire `solve_dl` and starves the remaining worlds
/// below `min_accepted_endgame_worlds`. Never called in deterministic mode.
#[inline]
fn live_world_node_cap(
    base_cap: usize,
    world_count: usize,
    worlds_solved: usize,
    solve_budget_us: u64,
    elapsed_us: u64,
    total_nodes: usize,
) -> usize {
    let min_needed = min_accepted_endgame_worlds(world_count);
    if solve_budget_us == 0 || worlds_solved >= min_needed {
        return base_cap;
    }
    // Conservative initial cap on World 0 so one pathological World 0 cannot burn most of
    // `solve_dl` before adaptive capping activates on World 1+.
    let mut cap = if worlds_solved == 0 {
        base_cap.min((base_cap / 2).max(15_000))
    } else {
        base_cap
    };
    if elapsed_us * 2 >= solve_budget_us {
        let late_cap = if worlds_solved < 8 || elapsed_us * 4 >= solve_budget_us * 3 {
            8_000
        } else {
            15_000
        };
        cap = cap.min(late_cap);
    }
    let rem_min = min_needed.saturating_sub(worlds_solved);
    if total_nodes >= 4_000 && elapsed_us >= 2_000 && rem_min > 1 {
        let rem_us = solve_budget_us.saturating_sub(elapsed_us);
        let est_nodes_left =
            ((total_nodes as u128) * (rem_us as u128) / (elapsed_us as u128)) as usize;
        let fair_share = ((est_nodes_left / rem_min) * 5 / 2).clamp(8_000, base_cap);
        cap = cap.min(fair_share);
    }
    cap
}

/// Per-world wall-clock slice in LIVE mode while `worlds_solved < min_accepted_endgame_worlds`
/// so a single pathological early world (especially World 0) cannot burn most of `solve_dl`
/// before remaining worlds even start. Never called in deterministic mode.
#[inline]
fn live_world_deadline_slice_us(
    world_count: usize,
    worlds_solved: usize,
    rem_us: u64,
) -> Option<u64> {
    let min_needed = min_accepted_endgame_worlds(world_count);
    if rem_us == 0 || worlds_solved >= min_needed {
        return None;
    }
    let rem_min = min_needed - worlds_solved;
    if rem_min <= 1 {
        return None;
    }
    let fair_share = rem_us / (rem_min as u64);
    Some(fair_share.saturating_mul(2).max(3_000).min(rem_us))
}

/// Maximum number of LIVE salvage rollout worlds allowed after hitting `solve_dl`.
/// Requires `exact_worlds_solved >= 4` and caps extra rollouts so salvage only fills up to
/// `min_accepted_endgame_worlds(world_count)`, adds at most `exact_worlds_solved` rollout worlds,
/// and preserves a `>= 50%` post-salvage exact-world ratio (`exact_worlds_solved * 2 >= post_worlds`).
#[inline]
fn live_salvage_extra_target(
    hand_len: usize,
    world_count: usize,
    worlds_solved: usize,
    exact_worlds_solved: usize,
) -> usize {
    if exact_worlds_solved < 4
        || accept_endgame_solve(hand_len, world_count, worlds_solved, exact_worlds_solved)
    {
        return 0;
    }
    let min_needed = min_accepted_endgame_worlds(world_count);
    let needed = min_needed.saturating_sub(worlds_solved);
    let ratio_budget = (exact_worlds_solved * 2).saturating_sub(worlds_solved);
    needed.min(exact_worlds_solved).min(ratio_budget)
}

/// Post-salvage acceptance guard: exact Max^n worlds must remain `>= 4` and `>= 50%` of solved
/// worlds, and real salvage rollouts must have lifted `worlds_solved` to the acceptance threshold.
#[inline]
fn accept_live_salvage(
    world_count: usize,
    worlds_solved: usize,
    exact_worlds_solved: usize,
    salvaged_worlds: usize,
) -> bool {
    exact_worlds_solved >= 4
        && exact_worlds_solved * 2 >= worlds_solved
        && salvaged_worlds > 0
        && (worlds_solved >= min_accepted_endgame_worlds(world_count)
            || (salvaged_worlds >= 4 && worlds_solved >= 8))
}

pub struct EndgameSolver;

/// Solve a batch of perfect-information `BitState` worlds sharing the same `mctx` to exact Max^n
/// equilibrium final raw penalties `[u8; 4]` (bounded by `node_cap` per world), reusing the
/// thread-local `EndgameTT` across worlds. Used by the offline `nn_trainer` for exact endgame
/// bootstrapping at `<= 5` cards.
pub(crate) fn solve_worlds_raw(
    worlds: &[BitState],
    mctx: &MatchEvalContext,
    node_cap: usize,
) -> Vec<Option<[u8; 4]>> {
    if worlds.is_empty() {
        return Vec::new();
    }
    warm_up_met(mctx);
    let rem_pts = worlds[0].remaining_penalty_points();
    let lin_met = LinearMet::try_build(mctx, worlds[0].penalties, rem_pts);
    let mut out = Vec::with_capacity(worlds.len());
    ENDGAME_TT.with(|cell| {
        let mut tt = cell.borrow_mut();
        tt.begin_search();
        for w in worlds {
            let mut sctx = WorldSolverCtx {
                mctx: *mctx,
                lin_met,
                deadline: None,
                cancel: None,
                nodes: 0,
                node_cap,
                tt_hits: 0,
                killers: [[NO_MOVE; 4]; 40],
            };
            out.push(solve_maxn(w, &mut sctx, &mut tt, 0));
        }
    });
    out
}

impl EndgameSolver {
    /// Solve the endgame via fair PIMC across `K` sampled worlds (Common Random Numbers).
    /// Returns `None` if not in endgame, disabled, timed out before solving any world, or empty legal.
    #[cfg(test)]
    pub(crate) fn solve_pimc(
        legal: &[Card],
        ctx: &BotContext<'_>,
        limit: Option<&DecisionLimit<'_>>,
    ) -> Option<EndgamePimcResult> {
        Self::solve_pimc_with_budget(legal, ctx, None, limit)
    }

    /// Solve the endgame via fair PIMC with separate soft Max^n deadline (`soft_deadline`) and
    /// outer hard limit (`hard_limit`).
    ///
    /// Max^n world solving stops at `solve_dl = min(soft_deadline, cap_dl, hard_limit.deadline)`.
    /// When LIVE solving expires at `solve_dl` with `exact_worlds_solved >= 4` (short of
    /// `accept_endgame_solve`), salvage rollouts fill up to `min_accepted_endgame_worlds(world_count)`
    /// (at most `exact_worlds_solved` extra rollout worlds, preserving `>= 50%` exact worlds and
    /// `2x` exact-world voting weight) within `salvage_dl = (now + 6ms).min(cap_dl).min(hard_limit.deadline)`.
    pub(crate) fn solve_pimc_with_budget(
        legal: &[Card],
        ctx: &BotContext<'_>,
        soft_deadline: Option<Instant>,
        hard_limit: Option<&DecisionLimit<'_>>,
    ) -> Option<EndgamePimcResult> {
        if legal.is_empty() || !endgame_enabled() {
            return None;
        }
        if legal.len() == 1 {
            return Some(EndgamePimcResult {
                best_move: legal[0],
                candidate_scores: vec![(legal[0], 0)],
                nodes_searched: 1,
                worlds_solved: 0,
                tt_hits: 0,
            });
        }

        if !should_use_exact_endgame(ctx) {
            return None;
        }

        if let Some(l) = hard_limit
            && l.expired()
        {
            return None;
        }
        if let Some(s) = soft_deadline
            && Instant::now() >= s
        {
            return None;
        }

        let mctx = MatchEvalContext::from_ctx(ctx);
        warm_up_met(&mctx);
        // Warm up BeliefNet once before capturing `solve_start` so the first LIVE
        // endgame call does not burn its 40ms/150ms cap dequantizing NN weights.
        let _ = super::nn_eval::belief_net();

        let deterministic = is_deterministic_mode();
        let default_cap_ms = match ctx.difficulty {
            BotDifficulty::SearchLookahead => 150u32,
            _ => 40u32,
        };
        let cap_ms = if let Ok(raw) = std::env::var("MDH_SEARCH_TIME_MS")
            && let Ok(v) = raw.trim().parse::<u32>()
        {
            v
        } else if matches!(ctx.difficulty, BotDifficulty::FutureHard)
            && let Ok(raw) = std::env::var("MDH_HARD_TIME_CAP_MS")
            && let Ok(v) = raw.trim().parse::<u32>()
        {
            v
        } else {
            default_cap_ms
        }
        .clamp(5, 10_000);

        let solve_start = Instant::now();
        let cap_dl = solve_start + std::time::Duration::from_millis(cap_ms as u64);
        let hard_dl = if deterministic {
            // In deterministic mode, honor only an explicit external cancel/deadline if provided
            hard_limit.and_then(|l| l.deadline)
        } else {
            match hard_limit.and_then(|l| l.deadline) {
                Some(ext) => Some(ext.min(cap_dl)),
                None => Some(cap_dl),
            }
        };
        let solve_dl = match (soft_deadline, hard_dl) {
            (Some(s), Some(h)) => Some(s.min(h)),
            (Some(s), None) => Some(s),
            (None, h) => h,
        };
        let solve_budget_us = solve_dl
            .map(|dl| dl.saturating_duration_since(solve_start).as_micros() as u64)
            .unwrap_or(0);
        let cancel = hard_limit.and_then(|l| l.cancel);

        // Number of PIMC worlds to solve
        let world_count = endgame_world_count(ctx.difficulty, ctx.hand().len());
        let node_cap_per_world = match ctx.difficulty {
            BotDifficulty::SearchLookahead => {
                if ctx.hand().len() >= 6 {
                    60_000usize
                } else {
                    40_000usize
                }
            }
            _ => 25_000usize,
        };

        let root_seat = ctx.seat.index() as u8;
        let known_voids = tracker_known_voids(ctx.tracker);
        let seed = public_position_seed(ctx) ^ 0xE1D6_A3E5_0000_0001;
        let mut rng = SmallRng::seed_from_u64(seed);

        let mut score_sums = vec![0i64; legal.len()];
        let mut score_weight_sum = 0i64;
        let mut worlds_solved = 0usize;
        let mut exact_worlds_solved = 0usize;
        let mut total_nodes = 0usize;
        let mut total_tt_hits = 0usize;

        let hand_len = ctx.hand().len();
        let legal_bits: Vec<u8> = legal.iter().map(|&c| card_to_bit(c)).collect();
        let legal_mask = cards_to_mask(legal);
        let mut sampler = ctx.tracker.world_sampler(ctx.seat, ctx.round);
        let mut root_pv_move = NO_MOVE;

        // Precompute locally linearized MET once for non-bust match rounds (`max(base+pen)+rem < 100`).
        // Constant across all sampled worlds of this `solve_pimc` call so cross-world TT reuse stays exact!
        let root_rem_pts = public_remaining_penalty_points(ctx);
        let lin_met = LinearMet::try_build(&mctx, ctx.round.penalty_totals(), root_rem_pts);
        let mut hit_deadline = false;

        ENDGAME_TT.with(|cell| {
            let mut tt = cell.borrow_mut();
            tt.begin_search();

            for _ in 0..world_count {
                if let Some(c) = cancel
                    && c.load(Ordering::Relaxed)
                {
                    break;
                }
                let now = Instant::now();
                if let Some(dl) = solve_dl
                    && now >= dl
                {
                    hit_deadline = true;
                    break;
                }

                let world_node_cap = if !deterministic && solve_budget_us > 0 {
                    let elapsed_us = now.saturating_duration_since(solve_start).as_micros() as u64;
                    live_world_node_cap(
                        node_cap_per_world,
                        world_count,
                        worlds_solved,
                        solve_budget_us,
                        elapsed_us,
                        total_nodes,
                    )
                } else {
                    node_cap_per_world
                };
                let world_dl = if !deterministic
                    && let Some(dl) = solve_dl
                    && let Some(slice_us) = live_world_deadline_slice_us(
                        world_count,
                        worlds_solved,
                        dl.saturating_duration_since(now).as_micros() as u64,
                    ) {
                    Some((now + std::time::Duration::from_micros(slice_us)).min(dl))
                } else {
                    solve_dl
                };

                let hands = sampler.sample_masks(&mut rng);
                let root_state =
                    BitState::from_masks_round_and_voids(hands, ctx.round, known_voids);

                // Reuse exact TT entries across worlds within this single `solve_pimc` call:
                // `mctx` & `lin_met` are constant and `hash_bit_state_pair` hashes all 4 exact hands + trick + flags.
                let mut sctx = WorldSolverCtx {
                    mctx,
                    lin_met,
                    deadline: world_dl,
                    cancel,
                    nodes: 0,
                    node_cap: world_node_cap,
                    tt_hits: 0,
                    killers: [[NO_MOVE; 4]; 40],
                };

                // Equivalence-class representatives for this sampled world, ordered sharply before
                // spending `world_node_cap` so strong lines populate the TT first.
                let reps = root_equivalence_reps(legal_mask, &root_state);
                let pruned_root = prune_equivalent_mask(legal_mask, &root_state);
                let pv_rep = if root_pv_move != NO_MOVE {
                    reps[root_pv_move as usize]
                } else {
                    NO_MOVE
                };
                let mut ordered_reps = [0u8; 13];
                let n_reps = order_endgame_moves(
                    &root_state,
                    root_seat,
                    pruned_root,
                    pv_rep,
                    NO_MOVE,
                    &mctx,
                    &mut ordered_reps,
                );
                let mut rep_scores = [None::<i32>; 52];
                let mut timed_out = false;
                let mut hit_node_cap = false;

                for &rep in &ordered_reps[..n_reps] {
                    if rep_scores[rep as usize].is_some() {
                        continue;
                    }
                    let (next_state, _) = root_state.play_card(root_seat, rep);
                    match solve_maxn(&next_state, &mut sctx, &mut tt, 0) {
                        Some(final_raw) => {
                            let eff = apply_moon_scoring(final_raw);
                            let u = utility_for_seat(eff, root_seat, &mctx);
                            rep_scores[rep as usize] = Some(u);
                        }
                        None => {
                            let cancelled = cancel.is_some_and(|c| c.load(Ordering::Relaxed));
                            let dl_hit = solve_dl.is_some_and(|dl| Instant::now() >= dl);
                            let world_slice_hit = world_dl.is_some_and(|wdl| Instant::now() >= wdl);
                            if !cancelled
                                && !dl_hit
                                && (sctx.nodes > sctx.node_cap || world_slice_hit)
                            {
                                hit_node_cap = true;
                            } else {
                                if dl_hit && !cancelled {
                                    hit_deadline = true;
                                }
                                timed_out = true;
                            }
                            break;
                        }
                    }
                }

                total_nodes += sctx.nodes;
                total_tt_hits += sctx.tt_hits;

                if hit_node_cap {
                    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        timed_out = true;
                    } else if solve_dl.is_some_and(|dl| Instant::now() >= dl) {
                        hit_deadline = true;
                        timed_out = true;
                    } else {
                        // Fallback to full-round bitmask rollout for this high-branching world so
                        // we NEVER drop complex void worlds (eliminates survivorship bias!).
                        rep_scores = [None::<i32>; 52];
                        for &rep in &ordered_reps[..n_reps] {
                            let (next_state, _) = root_state.play_card(root_seat, rep);
                            let u = super::search_deep::rollout_to_round_end(
                                &next_state,
                                root_seat,
                                &mctx,
                                &mut total_nodes,
                            );
                            rep_scores[rep as usize] = Some(u);
                        }
                    }
                }

                if !timed_out {
                    // Weight exact Max^n worlds 2x vs non-exact rollout worlds (1x) so greedy
                    // rollouts can never outvote exact solutions while all-exact averages stay bit-exact.
                    let world_w: i64 = if hit_node_cap { 1 } else { 2 };
                    let mut best_sum = i64::MIN;
                    for (idx, &bit) in legal_bits.iter().enumerate() {
                        let rep = reps[bit as usize];
                        score_sums[idx] += world_w * (rep_scores[rep as usize].unwrap_or(0) as i64);
                        if score_sums[idx] > best_sum {
                            best_sum = score_sums[idx];
                            root_pv_move = bit;
                        }
                    }
                    score_weight_sum += world_w;
                    worlds_solved += 1;
                    if !hit_node_cap {
                        exact_worlds_solved += 1;
                    }
                    // Early-abort doomed 6+-card solves instead of burning the full time cap
                    // before guaranteed `accept_endgame_solve` rejection.
                    let non_exact = worlds_solved - exact_worlds_solved;
                    if hand_len >= 6
                        && (non_exact * 2 > world_count
                            || (worlds_solved >= 8 && exact_worlds_solved * 3 < worlds_solved))
                    {
                        break;
                    }
                    if hand_len == 5
                        && (non_exact * 3 > world_count * 2
                            || (worlds_solved >= 8 && exact_worlds_solved * 4 < worlds_solved))
                    {
                        break;
                    }
                } else {
                    break;
                }
            }
        });

        // LIVE cap salvage: preserve >= 4 exact Max^n worlds when hitting `solve_dl` (not
        // cancelled) without letting greedy rollouts dilute or outvote exact solutions.
        // Only fill up to `min_accepted_endgame_worlds(world_count)` (at most `exact_worlds_solved`
        // extra rollout worlds, preserving `>= 50%` exact worlds and `>= 2/3` exact voting weight);
        // otherwise return `None` to fall back cleanly to PlayNet SO-ISMCTS!
        let cancelled = cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        let extra_target = if !deterministic && !cancelled && hit_deadline {
            live_salvage_extra_target(hand_len, world_count, worlds_solved, exact_worlds_solved)
        } else {
            0
        };
        let salvaged_live = if extra_target > 0 {
            let base_salvage_dl = Instant::now() + std::time::Duration::from_millis(6);
            let salvage_dl = match hard_dl {
                Some(h) => base_salvage_dl.min(h),
                None => base_salvage_dl,
            };
            let mut salvaged_worlds = 0usize;
            for _ in 0..extra_target {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    break;
                }
                if Instant::now() >= salvage_dl {
                    break;
                }
                let hands = sampler.sample_masks(&mut rng);
                let root_state =
                    BitState::from_masks_round_and_voids(hands, ctx.round, known_voids);
                let reps = root_equivalence_reps(legal_mask, &root_state);
                let mut rep_scores = [None::<i32>; 52];
                for &bit in &legal_bits {
                    let rep = reps[bit as usize];
                    if rep_scores[rep as usize].is_some() {
                        continue;
                    }
                    let (next_state, _) = root_state.play_card(root_seat, rep);
                    let u = super::search_deep::rollout_to_round_end(
                        &next_state,
                        root_seat,
                        &mctx,
                        &mut total_nodes,
                    );
                    rep_scores[rep as usize] = Some(u);
                }
                for (idx, &bit) in legal_bits.iter().enumerate() {
                    let rep = reps[bit as usize];
                    score_sums[idx] += rep_scores[rep as usize].unwrap_or(0) as i64;
                }
                score_weight_sum += 1;
                worlds_solved += 1;
                salvaged_worlds += 1;
            }
            accept_live_salvage(
                world_count,
                worlds_solved,
                exact_worlds_solved,
                salvaged_worlds,
            )
        } else {
            false
        };

        if !salvaged_live
            && !accept_endgame_solve(
                ctx.hand().len(),
                world_count,
                worlds_solved,
                exact_worlds_solved,
            )
        {
            return None;
        }

        // Keep exact double-dummy `avg` untouched as primary sort key; use PlayPlanner `base`
        // strictly as secondary tie-breaker so heuristic noise can NEVER flip a real score gap.
        let base_map: Vec<(Card, i32)> = PlayPlanner::explain_candidates(legal, ctx);
        let mut ranked: Vec<(Card, i32, i32)> = Vec::with_capacity(legal.len());
        let denom = score_weight_sum.max(1);
        for (idx, &card) in legal.iter().enumerate() {
            let avg = (score_sums[idx] / denom) as i32;
            let base = base_map
                .iter()
                .find(|(c, _)| *c == card)
                .map(|(_, s)| *s)
                .unwrap_or(0);
            ranked.push((card, avg, base));
        }

        ranked.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| super::card_sort_key(a.0).cmp(&super::card_sort_key(b.0)))
        });

        let candidates: Vec<(Card, i32)> = ranked.into_iter().map(|(c, avg, _)| (c, avg)).collect();
        let best_move = candidates[0].0;
        Some(EndgamePimcResult {
            best_move,
            candidate_scores: candidates,
            nodes_searched: total_nodes,
            worlds_solved,
            tt_hits: total_tt_hits,
        })
    }

    /// Exact double-dummy solver on a single concrete `BitState` (used in unit tests to verify
    /// exact Shoot-the-Moon completion, defense, throw-in avoidance, and Hearts rules).
    #[cfg(test)]
    pub(crate) fn solve_exact_state(
        state: &BitState,
        mctx: MatchEvalContext,
        deadline: Option<Instant>,
        cancel: Option<&AtomicBool>,
    ) -> Option<(Card, [u8; 4], usize)> {
        let to_play = state.to_play();
        let legal = state.legal_mask(to_play);
        if legal == 0 {
            return None;
        }
        let pruned = prune_equivalent_mask(legal, state);
        let mut moves = [0u8; 13];
        let n_moves =
            order_endgame_moves(state, to_play, pruned, NO_MOVE, NO_MOVE, &mctx, &mut moves);
        let lin_met =
            LinearMet::try_build(&mctx, state.penalties, state.remaining_penalty_points());

        let mut best_card = bit_to_card(moves[0]);
        let mut best_raw = [0u8; 4];
        let mut best_util = i32::MIN;
        let mut nodes_out = 0usize;

        let ok = ENDGAME_TT.with(|cell| {
            let mut tt = cell.borrow_mut();
            tt.begin_search();
            let mut sctx = WorldSolverCtx {
                mctx,
                lin_met,
                deadline,
                cancel,
                nodes: 0,
                node_cap: 500_000,
                tt_hits: 0,
                killers: [[NO_MOVE; 4]; 40],
            };

            for &bit in &moves[..n_moves] {
                let (next_state, _) = state.play_card(to_play, bit);
                let Some(final_raw) = solve_maxn(&next_state, &mut sctx, &mut tt, 0) else {
                    return false;
                };
                let eff = apply_moon_scoring(final_raw);
                let u = if let Some(ref lin) = sctx.lin_met {
                    lin.utility_for_seat(eff, to_play, &mctx)
                } else {
                    utility_for_seat(eff, to_play, &mctx)
                };
                if u > best_util {
                    best_util = u;
                    best_raw = final_raw;
                    best_card = bit_to_card(bit);
                }
            }
            nodes_out = sctx.nodes;
            true
        });

        if ok {
            Some((best_card, best_raw, nodes_out))
        } else {
            None
        }
    }
}

// ============================================================================
// Configuration
// ============================================================================

pub(crate) fn endgame_enabled() -> bool {
    std::env::var("MDH_ENDGAME_SOLVER_ENABLED")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on"))
        .unwrap_or(true)
}

pub(crate) fn endgame_max_cards(difficulty: BotDifficulty) -> usize {
    let default_max = match difficulty {
        BotDifficulty::SearchLookahead => 6,
        _ => 5,
    };
    std::env::var("MDH_ENDGAME_MAX_CARDS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(default_max)
        .clamp(2, 9)
}

/// Publicly observable remaining penalty points (cards in our hand, on the current trick, or
/// unseen in `ctx.tracker`). 100% fair: never inspects hidden opponent hands.
pub(crate) fn public_remaining_penalty_points(ctx: &BotContext<'_>) -> u8 {
    let mut alive = hand_to_mask(ctx.hand());
    for play in ctx.round.current_trick().plays() {
        alive |= 1u64 << card_to_bit(play.card);
    }
    for rank in Rank::ORDERED {
        let h = Card::new(rank, Suit::Hearts);
        if ctx.tracker.is_unseen(h) {
            alive |= 1u64 << card_to_bit(h);
        }
    }
    let qs = Card::new(Rank::Queen, Suit::Spades);
    if ctx.tracker.is_unseen(qs) {
        alive |= QS_MASK;
    }
    let hearts = (alive & HEARTS_MASK).count_ones() as u8;
    let qs_pts = if (alive & QS_MASK) != 0 { 13 } else { 0 };
    hearts + qs_pts
}

/// Gate exact 4-player Max^n double-dummy search:
/// - `<= 5` cards: always enabled (for both `Hard` and `Search`)
/// - `6+` cards (`SearchLookahead` default `6`): only when decisive & low-branching
///   (`remaining_penalty_points <= 8 || (takers == 1 && sole_pts >= 13)`), unless
///   `MDH_ENDGAME_MAX_CARDS` is explicitly overridden.
pub(crate) fn should_use_exact_endgame(ctx: &BotContext<'_>) -> bool {
    if !endgame_enabled() {
        return false;
    }
    let hand_len = ctx.hand().len();
    let max_cards = endgame_max_cards(ctx.difficulty);
    if hand_len > max_cards {
        return false;
    }
    if hand_len <= 5 {
        return true;
    }
    if std::env::var_os("MDH_ENDGAME_MAX_CARDS").is_some() {
        return true;
    }
    let rem_pts = public_remaining_penalty_points(ctx);
    let base_scores = [
        ctx.scores.score(PlayerPosition::North),
        ctx.scores.score(PlayerPosition::East),
        ctx.scores.score(PlayerPosition::South),
        ctx.scores.score(PlayerPosition::West),
    ];
    let is_match_round = (base_scores[0] | base_scores[1] | base_scores[2] | base_scores[3]) != 0;
    if is_match_round {
        let max_score = base_scores.into_iter().max().unwrap_or(0);
        let bust_relevant = max_score.saturating_add(26) >= 100;
        return rem_pts <= 6 || (bust_relevant && rem_pts <= 10);
    }
    let pen_totals = ctx.round.penalty_totals();
    let mut takers = 0usize;
    let mut sole_pts = 0u8;
    for &p in &pen_totals {
        if p > 0 {
            takers += 1;
            sole_pts = p;
        }
    }
    rem_pts <= 4 || (takers == 1 && sole_pts >= 16)
}

#[inline]
pub(crate) fn min_accepted_endgame_worlds(world_count: usize) -> usize {
    (world_count / 4).max(8).min(world_count)
}

/// Accept a PIMC endgame solve iff enough total worlds completed AND:
/// - `hand_len >= 6`: at least half of solved worlds finished exact Max^n.
/// - `hand_len == 5`: at least one-third of solved worlds finished exact Max^n.
#[inline]
pub(crate) fn accept_endgame_solve(
    hand_len: usize,
    world_count: usize,
    worlds_solved: usize,
    exact_worlds_solved: usize,
) -> bool {
    if worlds_solved < min_accepted_endgame_worlds(world_count) {
        return false;
    }
    if hand_len >= 6 && exact_worlds_solved * 2 < worlds_solved {
        return false;
    }
    if hand_len == 5 && exact_worlds_solved * 3 < worlds_solved {
        return false;
    }
    true
}

fn endgame_world_count(difficulty: BotDifficulty, hand_len: usize) -> usize {
    if let Ok(raw) = std::env::var("MDH_SEARCH_BELIEF_SAMPLES")
        && let Ok(k) = raw.trim().parse::<usize>()
    {
        return k.clamp(1, 128);
    }
    match difficulty {
        BotDifficulty::SearchLookahead => {
            if hand_len >= 6 {
                32
            } else {
                64
            }
        }
        _ => {
            if hand_len >= 5 {
                24
            } else {
                32
            }
        }
    }
}

pub(crate) fn is_deterministic_mode() -> bool {
    std::env::var("MDH_HARD_DETERMINISTIC")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on"))
        .unwrap_or(false)
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::model::passing::PassingDirection;
    use hearts_core::model::round::RoundPhase;
    use hearts_core::model::score::ScoreBoard;
    use hearts_core::model::trick::Trick;

    fn make_round(
        leader: PlayerPosition,
        hands_vec: [Vec<Card>; 4],
        trick_history: Vec<Trick>,
        current_trick: Trick,
        hearts_broken: bool,
    ) -> RoundState {
        let hands = [
            Hand::with_cards(hands_vec[0].clone()),
            Hand::with_cards(hands_vec[1].clone()),
            Hand::with_cards(hands_vec[2].clone()),
            Hand::with_cards(hands_vec[3].clone()),
        ];
        RoundState::from_hands_with_state(
            hands,
            leader,
            PassingDirection::Hold,
            RoundPhase::Playing,
            current_trick,
            trick_history,
            hearts_broken,
        )
    }

    fn completed_trick(leader: PlayerPosition, cards: [Card; 4]) -> Trick {
        let mut t = Trick::new(leader);
        let mut seat = leader;
        for c in cards {
            t.play(seat, c).unwrap();
            seat = seat.next();
        }
        t
    }

    #[test]
    fn bit_conversion_roundtrip_all_52_cards() {
        let mut seen = 0u64;
        for suit in Suit::ALL {
            for rank in Rank::ORDERED {
                let c = Card::new(rank, suit);
                let b = card_to_bit(c);
                assert!(b < 52);
                assert_eq!(bit_to_card(b), c);
                assert_eq!(card_penalty(b), c.penalty_value());
                assert_eq!(is_penalty_bit(b), c.is_penalty());
                seen |= 1u64 << b;
            }
        }
        assert_eq!(seen, (1u64 << 52) - 1);
    }

    #[test]
    fn bitstate_breaks_hearts_immediately_on_qs_and_fourth_card_heart() {
        // Test 1: Q♠ breaks hearts immediately on play (even as 2nd card of a trick)
        let round = make_round(
            PlayerPosition::North,
            [
                vec![Card::new(Rank::Two, Suit::Clubs)],
                vec![Card::new(Rank::Queen, Suit::Spades)],
                vec![Card::new(Rank::Three, Suit::Clubs)],
                vec![Card::new(Rank::Four, Suit::Clubs)],
            ],
            vec![],
            Trick::new(PlayerPosition::North),
            false,
        );
        let s0 = BitState::from_round_perfect(&round);
        assert!(!s0.hearts_broken);
        let (s1, out1) = s0.play_card(0, card_to_bit(Card::new(Rank::Two, Suit::Clubs)));
        assert!(out1.is_none());
        assert!(!s1.hearts_broken);
        let (s2, out2) = s1.play_card(1, QUEEN_OF_SPADES_BIT);
        assert!(out2.is_none());
        assert!(s2.hearts_broken, "Q♠ must break hearts immediately on play");

        // Test 2: 4th-card heart slough breaks hearts (old endgame.rs missed the 4th card!)
        let prev = completed_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Two, Suit::Clubs),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Four, Suit::Clubs),
                Card::new(Rank::Five, Suit::Clubs),
            ],
        );
        let round2 = make_round(
            PlayerPosition::North,
            [
                vec![Card::new(Rank::Two, Suit::Diamonds)],
                vec![Card::new(Rank::Three, Suit::Diamonds)],
                vec![Card::new(Rank::Four, Suit::Diamonds)],
                vec![Card::new(Rank::Five, Suit::Hearts)],
            ],
            vec![prev],
            Trick::new(PlayerPosition::North),
            false,
        );
        let st = BitState::from_round_perfect(&round2);
        let (st, _) = st.play_card(0, card_to_bit(Card::new(Rank::Two, Suit::Diamonds)));
        let (st, _) = st.play_card(1, card_to_bit(Card::new(Rank::Three, Suit::Diamonds)));
        let (st, _) = st.play_card(2, card_to_bit(Card::new(Rank::Four, Suit::Diamonds)));
        assert!(!st.hearts_broken);
        let (st, out) = st.play_card(3, card_to_bit(Card::new(Rank::Five, Suit::Hearts)));
        assert!(st.hearts_broken, "4th-card heart must break hearts");
        assert_eq!(out, Some((2, 1)));
    }

    #[test]
    fn endgame_solver_completes_shoot_the_moon() {
        // North already holds 24 penalty points (Q♠ + 11 hearts) from earlier tricks;
        // 2 tricks left with 2 hearts remaining (A♥, K♥). North leads and has A♥ + 2♣;
        // East has K♥ + 3♣, South has 4♣ + 5♣, West has 6♣ + 7♣.
        // If North leads 2♣, West wins 7♣ and East dumps K♥ to West -> moon broken (North gets 24 pts!).
        // If North leads A♥, North wins both A♥ and K♥ -> reaches 26 -> shoots the moon (North gets 0, others 26)!
        let hist = vec![
            // Trick 1: North wins Q♠ + 2 hearts = 15 pts
            completed_trick(
                PlayerPosition::North,
                [
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                ],
            ),
            // Trick 2: North wins 4 hearts = 4 pts (total 19)
            completed_trick(
                PlayerPosition::North,
                [
                    Card::new(Rank::Seven, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Six, Suit::Hearts),
                ],
            ),
            // Trick 3: North wins 4 hearts = 4 pts (total 23)
            completed_trick(
                PlayerPosition::North,
                [
                    Card::new(Rank::Jack, Suit::Hearts),
                    Card::new(Rank::Eight, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Hearts),
                ],
            ),
        ];
        // Remaining 3 hearts: A♥ (North), Q♥ (East), K♥ (South) -> 23 + 3 = 26!
        let round = make_round(
            PlayerPosition::North,
            [
                vec![
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Clubs),
                ],
                vec![
                    Card::new(Rank::Queen, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Clubs),
                ],
                vec![
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Clubs),
                ],
                vec![
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Clubs),
                ],
            ],
            hist,
            Trick::new(PlayerPosition::North),
            true,
        );
        assert_eq!(round.penalty_totals()[0], 23);

        let state = BitState::from_round_perfect(&round);
        let mctx = MatchEvalContext {
            base_scores: [20, 20, 20, 20],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let (best, final_raw, _) =
            EndgameSolver::solve_exact_state(&state, mctx, None, None).expect("solves");
        assert_eq!(
            best,
            Card::new(Rank::Ace, Suit::Hearts),
            "North must lead A♥ to complete Shoot the Moon"
        );
        assert_eq!(final_raw[0], 26);
        assert_eq!(apply_moon_scoring(final_raw), [0, 26, 26, 26]);
    }

    #[test]
    fn endgame_solver_defends_against_opponent_moon() {
        // West has 23 pts (Q♠ + 10 hearts). Remaining 3 hearts: K♥ (West led), A♥ (North), 2♥ (North).
        // If North ducks with 2♥, West wins K♥+2♥=25 and then wins A♦ on last trick as North must dump A♥ -> 26!
        // If North overtakes with A♥ now, North takes K♥+A♥=2 pts, breaking West's Shoot the Moon!
        let hist = vec![
            completed_trick(
                PlayerPosition::West,
                [
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Three, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Hearts),
                ],
            ),
            completed_trick(
                PlayerPosition::West,
                [
                    Card::new(Rank::Eight, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                ],
            ),
            completed_trick(
                PlayerPosition::West,
                [
                    Card::new(Rank::Jack, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Clubs),
                ],
            ),
            completed_trick(
                PlayerPosition::West,
                [
                    Card::new(Rank::Queen, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Clubs),
                ],
            ),
        ];
        // West has 15 + 4 + 3 + 1 = 23 pts! Remaining hearts: K♥ (West led), A♥ (North), 2♥ (North)!
        // If North ducks with 2♥, West wins K♥ + 2♥ = 25, and on the last trick West leads A♦ (high) and North MUST dump A♥ -> West gets 26!
        // If North overtakes with A♥ now, North takes K♥ + A♥ = 2 pts, stopping West's moon!
        let mut curr = Trick::new(PlayerPosition::West);
        curr.play(PlayerPosition::West, Card::new(Rank::King, Suit::Hearts))
            .unwrap();
        let round = make_round(
            PlayerPosition::West,
            [
                vec![
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Diamonds),
                ],
                vec![Card::new(Rank::Ace, Suit::Diamonds)],
            ],
            hist,
            curr,
            true,
        );
        assert_eq!(round.penalty_totals()[PlayerPosition::West.index()], 23);

        let state = BitState::from_round_perfect(&round);
        let mctx = MatchEvalContext {
            base_scores: [20, 20, 20, 20],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let (best, final_raw, _) =
            EndgameSolver::solve_exact_state(&state, mctx, None, None).expect("solves");
        assert_eq!(
            best,
            Card::new(Rank::Ace, Suit::Hearts),
            "North must overtake with A♥ to break West's Shoot the Moon"
        );
        assert!(final_raw[PlayerPosition::West.index()] < 26);
    }

    #[test]
    fn endgame_solver_avoids_throw_in_endplay() {
        // 2 tricks left, North leads. North has 2♣, A♥.
        // East has A♣, K♥. South has 3♣, 2♦. West has 4♣, 3♦.
        // If North leads A♥, North wins A♥ + K♥ = 2 pts (and loses next trick 2♣ to A♣ -> 2 pts).
        // If North leads 2♣, East wins A♣ and MUST lead K♥ into North's A♥ -> North gets 2 pts either way?
        // Make it a real throw-in avoidance:
        // North has 6♣, 2♣ (clubs) and A♥ (heart). East has 7♣, 3♣, 2♥. South has 4♣, 5♣, 3♦. West has 8♣, 9♣, 4♦.
        // Wait: simpler 2-trick endplay:
        // North leads with 2♣, K♥.
        // East has A♣, 2♥. South has 3♣, 3♦. West has 4♣, 4♦.
        // If North leads K♥: North wins K♥ + 2♥ = 2 pts!
        // If North leads 2♣: East wins A♣ and leads 2♥ -> North MUST play K♥ -> North STILL wins 2 pts!
        // Now give North 2♣ and 5♥, and East A♣ and A♥, South 3♣ and 3♦, West 4♣ and 4♦!
        // Still East takes both if North leads 2♣ -> 0 pts for North!
        // Make it: North has A♣ (high!) and 5♥; East has 2♣ and A♥; South has 3♣ and 3♦; West has 4♣ and 4♦.
        // If North leads A♣: North wins A♣ (0 pts), then MUST lead 5♥ -> East wins A♥ (2 pts to East -> 0 pts to North!).
        // Wait: if North leads 5♥: East wins A♥ (2 pts to East) and leads 2♣ -> North wins A♣ (0 pts). Both 0!
        // Now swap East's heart to 2♥ (lower than North's 5♥!):
        // North has A♣, 5♥; East has 2♣, 2♥; South has 3♣, 3♦; West has 4♣, 4♦.
        // Still North takes 2 pts either way.
        // Classic Hearts throw-in (2 tricks left):
        // North has K♣, 2♥. East has A♣, A♥. South has 3♣, 3♦. West has 4♣, 4♦.
        // Wait: if North leads K♣ -> East wins A♣ (0 pts), then East MUST lead A♥ -> East wins A♥+2♥ = 2 pts! North gets 0!
        // If North leads 2♥ -> East wins A♥ (2 pts), leads A♣ -> East wins A♣! Both 0!
        // Make North have Q♣, 8♥; East has K♣, 2♥; South has A♣, 3♦; West has 2♣, A♥ (West has A♥!).
        // If North leads Q♣: South wins A♣ (0 pts) and leads 3♦ -> West dumps A♥ to South (or East dumps 2♥), North dumps 8♥ safely! -> North gets 0 pts!
        // If North leads 8♥: West wins A♥ (North gets 0) -> wait.
        // Give North A♣, 2♣, 10♥ vs East K♣, Q♣, 2♥ vs South 3♣, 4♣, 3♥ vs West 5♣, 6♣, 4♥:
        // If North leads A♣ -> wins trick 1, then if North leads 2♣ -> East wins K♣ and leads 2♥ -> North forced to win 10♥ (4 pts!).
        // If North leads 2♣ FIRST -> East wins K♣, leads Q♣ -> North wins A♣, leads 10♥ -> North wins 4 pts?
        // Even cleaner: 2 tricks left, North leads:
        // North: A♦, 2♦. East: 3♦, Q♠. South: 4♦, 5♦. West: 6♦, 7♦.
        // If North leads A♦: East follows 3♦, North wins A♦ (0 pts), then North MUST lead 2♦ -> West wins 7♦ and East dumps Q♠ on West (North gets 0)!
        // Wait: flip West to 2♣, 3♣ (void in diamonds!) and give East 3♦, 4♦, South 5♦, Q♠:
        // North: A♦, 2♦. East: 3♦, 4♦. South: 5♦, Q♠. West: 6♦, 7♣.
        // If North leads A♦: North wins trick 1 (0 pts), leads 2♦ -> East wins 4♦, South dumps Q♠ to East -> North gets 0!
        // If North leads 2♦: West wins 6♦ (0 pts), leads 7♣ -> everyone dumps? No, West leads 7♣, North dumps A♦, East dumps 4♦, South dumps Q♠ to West -> 0!
        // Now give North: A♦, 9♦; East: 2♦, Q♠; South: 3♦, 4♦; West: 5♦, 6♦!
        // Check:
        // - If North leads A♦: North wins trick 1 (0 pts). Trick 2: North leads 9♦ -> East is NOW VOID IN DIAMONDS and DUMPS Q♠ onto North's 9♦! North gets 13 pts!
        // - If North leads 9♦: North wins trick 1 (0 pts). Trick 2: North leads A♦ -> East dumps Q♠ onto North! Still 13!
        // Now give South K♦ instead of 4♦!
        // North: A♦, 9♦. East: 2♦, Q♠. South: 3♦, K♦. West: 5♦, 6♦.
        // - If North leads A♦: East plays 2♦, South plays 3♦, West plays 5♦ -> North wins! Trick 2: North leads 9♦, East is VOID and dumps Q♠, South plays K♦ (wins 13 pts!) -> wait South gets 13!
        // Make East have K♦, Q♠ (2 cards), South 2♦, 3♦, West 4♦, 5♦, North A♦, 9♦:
        // - Lead A♦: East plays K♦ (now void!), North wins -> trick 2 North leads 9♦, East dumps Q♠ onto North's 9♦! North takes 13 pts!!
        // - Lead 9♦: East MUST play K♦ and WINS trick 1! Trick 2: East MUST lead Q♠ -> East wins Q♠! North takes 0 pts!!
        let prev = completed_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Two, Suit::Clubs),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Four, Suit::Clubs),
                Card::new(Rank::Five, Suit::Clubs),
            ],
        );
        let round = make_round(
            PlayerPosition::North,
            [
                vec![
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Queen, Suit::Spades),
                ],
                vec![
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                ],
            ],
            vec![prev],
            Trick::new(PlayerPosition::North),
            true,
        );
        let state = BitState::from_round_perfect(&round);
        let mctx = MatchEvalContext {
            base_scores: [10, 10, 10, 10],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let (best, final_raw, _) =
            EndgameSolver::solve_exact_state(&state, mctx, None, None).expect("solves");
        assert_eq!(
            best,
            Card::new(Rank::Nine, Suit::Diamonds),
            "North must duck 9♦ to throw East in and avoid eating Q♠ on trick 2"
        );
        assert_eq!(final_raw[0], 0);
        assert_eq!(final_raw[1], 13);
    }

    #[test]
    fn endgame_solver_respects_cancel_flag() {
        let prev = completed_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Two, Suit::Clubs),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Four, Suit::Clubs),
                Card::new(Rank::Five, Suit::Clubs),
            ],
        );
        let round = make_round(
            PlayerPosition::North,
            [
                vec![
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Queen, Suit::Spades),
                ],
                vec![
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                ],
            ],
            vec![prev],
            Trick::new(PlayerPosition::North),
            true,
        );
        let mut tracker = super::super::UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            PlayerPosition::North,
            &round,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::FutureHard,
        );
        let legal = round.legal_cards(PlayerPosition::North);
        let cancel = AtomicBool::new(true);
        let limit = DecisionLimit {
            deadline: None,
            cancel: Some(&cancel),
        };
        assert!(EndgameSolver::solve_pimc(&legal, &ctx, Some(&limit)).is_none());
    }

    /// Brute-force unpruned Max^n reference solver (no upper-bound pruning, no TT) for verifying
    /// that `solve_maxn` + TT + upper-bound pruning + 4th-seat forced-capture bound are 100% sound.
    fn solve_maxn_unpruned(state: &BitState, mctx: &MatchEvalContext) -> [u8; 4] {
        let to_play = state.to_play();
        if state.hands[to_play as usize] == 0 || state.remaining_penalty_points() == 0 {
            return state.penalties;
        }
        let legal = state.legal_mask(to_play);
        if legal == 0 {
            return state.penalties;
        }
        let pruned = prune_equivalent_mask(legal, state);
        let mut moves = [0u8; 13];
        let n_moves =
            order_endgame_moves(state, to_play, pruned, NO_MOVE, NO_MOVE, mctx, &mut moves);

        let mut best_raw = [0u8; 4];
        let mut best_util = i32::MIN;
        for &bit in &moves[..n_moves] {
            let (next_state, _) = state.play_card(to_play, bit);
            let child_raw = solve_maxn_unpruned(&next_state, mctx);
            let eff = apply_moon_scoring(child_raw);
            let u = utility_for_seat(eff, to_play, mctx);
            if u > best_util {
                best_util = u;
                best_raw = child_raw;
            }
        }
        best_raw
    }

    #[test]
    fn upper_bound_bust_counterexample_never_prunes_better_child_or_poisons_tt() {
        // Exact counterexample from P0.2:
        // base_scores = [20, 21, 95, 50], penalties = [3, 0, 0, 1], rem_pts = 10.
        // North (seat 0) is min_player (20), South (seat 2) is max_player (95).
        // Under the old unsound upper_bound, giving all 10 remaining points to South left East
        // at 21 <= 23 (`we_win == false`), so old ub = -300. Any child achieving `we_win == true`
        // (e.g. final [3, 4, 6, 1] -> u = -150 >= -300) immediately pruned Child 2 even when
        // Child 2 achieved a strictly higher bust bonus (e.g. [3, 3, 7, 1] -> u = -125)!
        let mctx = MatchEvalContext {
            base_scores: [20, 21, 95, 50],
            min_player: 0,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };

        // Construct a 4-trick state with penalties = [3, 0, 0, 1] and exactly 10 hearts remaining.
        // North leads with two distinct lines:
        // - 2♣ (ordered first): East wins A♣, forced split yields bust bonus with smaller South pts
        // - 3♦ (ordered second): South wins A♦, forced split yields larger South bust bonus
        let hands = [
            cards_to_mask(&[
                Card::new(Rank::Two, Suit::Clubs),
                Card::new(Rank::Three, Suit::Diamonds),
                Card::new(Rank::Two, Suit::Hearts),
                Card::new(Rank::Three, Suit::Hearts),
            ]),
            cards_to_mask(&[
                Card::new(Rank::Ace, Suit::Clubs),
                Card::new(Rank::Four, Suit::Diamonds),
                Card::new(Rank::Ace, Suit::Hearts),
                Card::new(Rank::Six, Suit::Hearts),
            ]),
            cards_to_mask(&[
                Card::new(Rank::Ace, Suit::Diamonds),
                Card::new(Rank::King, Suit::Hearts),
                Card::new(Rank::Queen, Suit::Hearts),
                Card::new(Rank::Jack, Suit::Hearts),
            ]),
            cards_to_mask(&[
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Five, Suit::Hearts),
                Card::new(Rank::Seven, Suit::Hearts),
                Card::new(Rank::Eight, Suit::Hearts),
            ]),
        ];
        let state = BitState {
            hands,
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [3, 0, 0, 1],
            known_voids: [0; 4],
        };
        assert_eq!(state.remaining_penalty_points(), 10);

        // Verify exact equivalence with unpruned reference on root AND on both children,
        // and verify TT lookup after solving matches unpruned result (no TT poisoning!).
        let ref_raw = solve_maxn_unpruned(&state, &mctx);
        let ref_u = utility_for_seat(apply_moon_scoring(ref_raw), 0, &mctx);

        let (_best_card, solved_raw, _) =
            EndgameSolver::solve_exact_state(&state, mctx, None, None).expect("solves");
        let solved_u = utility_for_seat(apply_moon_scoring(solved_raw), 0, &mctx);
        assert_eq!(
            solved_u, ref_u,
            "solve_maxn must match unpruned utility exactly (got {solved_raw:?} vs ref {ref_raw:?})"
        );
        assert_eq!(solved_raw, ref_raw);

        // Also test a direct internal solve_maxn call (where upper_bound pruning runs AT the root)
        // and verify a second call hitting the TT returns the identical exact result.
        ENDGAME_TT.with(|cell| {
            let mut tt = cell.borrow_mut();
            tt.begin_search();
            let mut sctx = WorldSolverCtx {
                mctx,
                lin_met: None,
                deadline: None,
                cancel: None,
                nodes: 0,
                node_cap: 500_000,
                tt_hits: 0,
                killers: [[NO_MOVE; 4]; 40],
            };
            let first = solve_maxn(&state, &mut sctx, &mut tt, 0).expect("first solve");
            let second = solve_maxn(&state, &mut sctx, &mut tt, 0).expect("TT hit solve");
            assert_eq!(first, ref_raw, "direct solve_maxn must match unpruned");
            assert_eq!(second, ref_raw, "TT entry must not be poisoned");
            assert!(sctx.tt_hits >= 1, "second call must hit TT");
        });

        // Verify MET win-lock invariant on the counterexample splits:
        // Both [3, 5, 5, 1] -> [23, 26, 100, 51] and [3, 3, 7, 1] -> [23, 24, 102, 51] lock a 100%
        // North match win (10_000 - 6 = 9_994), strictly beating non-busting [3, 6, 4, 1] ([23, 27, 99, 51]).
        let u_child1 = utility_for_seat([3, 5, 5, 1], 0, &mctx);
        let u_child2 = utility_for_seat([3, 3, 7, 1], 0, &mctx);
        let u_no_bust = utility_for_seat([3, 6, 4, 1], 0, &mctx);
        assert_eq!(u_child1, 10_000 - 6);
        assert_eq!(u_child2, 10_000 - 6);
        assert!(u_child1 > u_no_bust);
    }

    #[test]
    fn utility_for_seat_multi_opp_bust_and_kingmaker_penalty() {
        // Base scores: North=20 (min_player), East=40, South=95 (max_player), West=92.
        let mctx = MatchEvalContext {
            base_scores: [20, 40, 95, 92],
            min_player: 0,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };

        // West (not max_player!) busts with 8 pts (92 + 8 = 100); North (0 pts) strictly wins (10_000 bp)!
        let u_north_west_bust = utility_for_seat([0, 0, 0, 8], 0, &mctx);
        let u_north_no_bust = utility_for_seat([0, 0, 0, 7], 0, &mctx);
        assert_eq!(
            u_north_west_bust, 10_000,
            "North must lock 100% match win equity when ANY opponent (even non-max_player West) busts"
        );
        assert!(u_north_west_bust > u_north_no_bust);

        // Same bust from East's perspective (seat 1 != min_player): West busts -> North wins match!
        // East drops to 0% win equity (0) vs positive continuation equity when match continues.
        let u_east_kingmaker = utility_for_seat([0, 0, 0, 8], 1, &mctx);
        let u_east_no_bust = utility_for_seat([0, 0, 0, 7], 1, &mctx);
        assert_eq!(
            u_east_kingmaker, 0,
            "East must get 0% match win equity when opponent bust ends match with North winning"
        );
        assert!(
            u_east_no_bust > u_east_kingmaker,
            "avoiding kingmaker bust must preserve positive continuation equity ({u_east_no_bust} > {u_east_kingmaker})"
        );
    }

    #[test]
    fn bitstate_tracks_known_voids_on_slough() {
        let prev = completed_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Two, Suit::Clubs),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Four, Suit::Clubs),
                Card::new(Rank::Five, Suit::Clubs),
            ],
        );
        let round = make_round(
            PlayerPosition::North,
            [
                vec![Card::new(Rank::Six, Suit::Clubs)],
                vec![Card::new(Rank::Queen, Suit::Spades)],
                vec![Card::new(Rank::Seven, Suit::Clubs)],
                vec![Card::new(Rank::Eight, Suit::Clubs)],
            ],
            vec![prev],
            Trick::new(PlayerPosition::North),
            false,
        );
        let s0 = BitState::from_round_perfect(&round);
        assert_eq!(s0.known_voids, [0, 0, 0, 0]);
        let (s1, _) = s0.play_card(0, card_to_bit(Card::new(Rank::Six, Suit::Clubs)));
        assert_eq!(s1.known_voids, [0, 0, 0, 0]);
        let (s2, _) = s1.play_card(1, QUEEN_OF_SPADES_BIT);
        assert_eq!(
            s2.known_voids[1],
            1u8 << 0,
            "East sloughing Q♠ on clubs must mark East void in clubs"
        );
        assert_eq!(s2.known_voids[0], 0);
    }

    #[test]
    fn bitstate_unbroken_heart_lead_marks_non_heart_voids() {
        let prev = completed_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Two, Suit::Clubs),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Four, Suit::Clubs),
                Card::new(Rank::Five, Suit::Clubs),
            ],
        );
        let round = make_round(
            PlayerPosition::North,
            [
                vec![Card::new(Rank::Two, Suit::Hearts)],
                vec![Card::new(Rank::Three, Suit::Hearts)],
                vec![Card::new(Rank::Four, Suit::Hearts)],
                vec![Card::new(Rank::Five, Suit::Hearts)],
            ],
            vec![prev],
            Trick::new(PlayerPosition::North),
            false,
        );
        let s0 = BitState::from_round_perfect(&round);
        assert!(!s0.hearts_broken);
        let (s1, _) = s0.play_card(0, card_to_bit(Card::new(Rank::Two, Suit::Hearts)));
        assert!(s1.hearts_broken);
        assert_eq!(
            s1.known_voids[0] & 0b0111,
            0b0111,
            "leading a heart before hearts are broken must mark Clubs/Diamonds/Spades void"
        );
    }

    #[test]
    fn utility_for_seat_self_bust_and_min_player_match_loss() {
        // 1. Self-bust: North is at 95, opponents far behind.
        // Taking 4 pts (99) must strictly beat taking 5 pts (100 -> 0% match loss!).
        let mctx_self_bust = MatchEvalContext {
            base_scores: [95, 20, 40, 50],
            min_player: 1,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let u_stay_99 = utility_for_seat([4, 0, 0, 0], 0, &mctx_self_bust);
        let u_bust_100 = utility_for_seat([5, 0, 0, 0], 0, &mctx_self_bust);
        assert_eq!(u_bust_100, -10); // 0 bp - 5 * 2 tiebreaker
        assert!(
            u_stay_99 > u_bust_100,
            "staying alive at 99 ({u_stay_99}) must beat self-busting at 100 ({u_bust_100})"
        );

        // 2. min_player loses on opponent bust:
        // Base = [80, 82, 95, 90] -> North (seat 0) starts as min_player (80).
        // If North takes 5 pts and South busts with 6 pts -> totals [85, 82, 101, 90]:
        // East (82) wins the match, so North gets 0% win equity (-10 with tiebreaker).
        let mctx_min_loss = MatchEvalContext {
            base_scores: [80, 82, 95, 90],
            min_player: 0,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let u_min_loses_match = utility_for_seat([5, 0, 6, 0], 0, &mctx_min_loss);
        assert_eq!(
            u_min_loses_match, -10,
            "min_player losing on an opponent bust must receive 0% match win equity"
        );
        // Contrast: if North takes 5 pts and South does NOT bust (4 pts -> 99), North retains strong equity
        let u_min_survives = utility_for_seat([5, 0, 4, 0], 0, &mctx_min_loss);
        assert!(
            u_min_survives > 1000 && u_min_survives > u_min_loses_match,
            "surviving with match continuing ({u_min_survives}) must beat losing on bust ({u_min_loses_match})"
        );

        // 3. Overtime tiebreaker: tied minimum [82, 82, 101, 90] gets realistic 1-round overtime
        // equity (~47% each for North & East, ~6% for close West at 90), strictly between outright
        // loss (-10) and outright win (9_998).
        let u_tied_min = utility_for_seat([2, 0, 6, 0], 0, &mctx_min_loss);
        let u_tied_east = utility_for_seat([2, 0, 6, 0], 1, &mctx_min_loss);
        let u_tied_west = utility_for_seat([2, 0, 6, 0], 3, &mctx_min_loss);
        let u_strict_win = utility_for_seat([1, 0, 6, 0], 0, &mctx_min_loss);
        assert!(
            (4_000..5_000).contains(&u_tied_min),
            "tied overtime leader expected ~4692 bp, got {u_tied_min}"
        );
        assert_eq!(u_tied_min + 4, u_tied_east); // exact symmetric overtime win prob (North took 2 pts -> -4 tiebreaker)
        assert!(
            u_tied_west > 400,
            "close 3rd seat (8 pts behind) must have positive overtime equity, got {u_tied_west}"
        );
        assert_eq!(u_strict_win, 10_000 - 2);
        assert!(u_strict_win > u_tied_min && u_tied_min > u_min_loses_match);
    }

    #[test]
    fn upper_bound_is_strictly_sound_across_adversarial_scoreboards() {
        // Fuzz-verify `compute_upper_bound >= utility_for_seat(final_raw, seat, &mctx)` across
        // adversarial scoreboards: self-bust, multi-bust, tied-min, base >= 100, leader chasing,
        // and 4th-seat forced capture!
        let scoreboards: [[u32; 4]; 10] = [
            [0, 0, 0, 0],
            [20, 21, 95, 50],
            [95, 20, 40, 50],
            [80, 82, 95, 90],
            [99, 99, 99, 99],
            [100, 95, 98, 102],
            [105, 110, 101, 108],
            [74, 74, 74, 74],
            [92, 93, 94, 95],
            [50, 99, 99, 99],
        ];
        let base_penalties: [[u8; 4]; 6] = [
            [1, 1, 0, 0],
            [3, 0, 0, 1],
            [0, 2, 3, 0],
            [13, 1, 0, 0],
            [5, 5, 5, 1],
            [1, 1, 1, 1],
        ];

        let mut checked = 0usize;
        for &base_scores in &scoreboards {
            let max_s = base_scores.iter().copied().max().unwrap();
            let min_s = base_scores.iter().copied().min().unwrap();
            let min_idx = base_scores.iter().position(|&v| v == min_s).unwrap() as u8;
            let min_cnt = base_scores.iter().filter(|&&v| v == min_s).count();
            let mctx = MatchEvalContext {
                base_scores,
                min_player: min_idx,
                has_strict_leader: min_cnt == 1,
                bust_relevant: max_s.saturating_add(26) >= 100,
                moon_threat_opponent: None,
                self_moon_seat: None,
                root_seat: 0,
                qs_known_holder: None,
            };

            for &cur_pen in &base_penalties {
                let taken: u8 = cur_pen.iter().sum();
                let max_rem = 26u8.saturating_sub(taken).min(10);
                // Test both normal (trick_len=0) and 4th-seat forced capture states
                for &(trick_len, trick_pts, forced_min) in
                    &[(0u8, 0u8, 0u8), (3u8, 2u8, 2u8), (3u8, 13u8, 13u8)]
                {
                    if forced_min > max_rem {
                        continue;
                    }
                    let rem_pts = max_rem;
                    for seat in 0..4u8 {
                        // Construct a BitState where seat is forced to win trick_pts if trick_len==3
                        let legal = if trick_len == 3 {
                            1u64 << card_to_bit(Card::new(Rank::Ace, Suit::Clubs))
                        } else {
                            1u64 << card_to_bit(Card::new(Rank::Two, Suit::Clubs))
                        };
                        let state = BitState {
                            hands: [legal, legal, legal, legal],
                            trick_cards: [(0, 0); 4],
                            trick_len,
                            trick_leader: (seat + 1) & 3,
                            trick_lead_suit: 0,
                            trick_winner: (seat + 1) & 3,
                            trick_win_rank: 5,
                            trick_pts,
                            hearts_broken: true,
                            is_first_trick: false,
                            penalties: cur_pen,
                            known_voids: [0; 4],
                        };
                        let ub = compute_upper_bound(&state, seat, legal, rem_pts, &mctx);

                        // Enumerate all reachable terminal penalty allocations `delta` with
                        // `sum(delta) == rem_pts` and `delta[seat] >= forced_min`.
                        let rem_after_forced = rem_pts - forced_min;
                        for d0 in 0..=rem_after_forced {
                            for d1 in 0..=(rem_after_forced - d0) {
                                for d2 in 0..=(rem_after_forced - d0 - d1) {
                                    let d3 = rem_after_forced - d0 - d1 - d2;
                                    let mut delta = [d0, d1, d2, d3];
                                    delta[seat as usize] += forced_min;
                                    let final_raw = [
                                        cur_pen[0] + delta[0],
                                        cur_pen[1] + delta[1],
                                        cur_pen[2] + delta[2],
                                        cur_pen[3] + delta[3],
                                    ];
                                    // Since cur_pen has >= 2 takers, moon is impossible so eff == final_raw
                                    let u = utility_for_seat(final_raw, seat, &mctx);
                                    assert!(
                                        ub >= u,
                                        "UNSOUND upper_bound! base={base_scores:?} cur_pen={cur_pen:?} \
                                         seat={seat} rem={rem_pts} forced={forced_min} final={final_raw:?} \
                                         ub={ub} < u={u}"
                                    );
                                    checked += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(
            checked > 10_000,
            "expected thorough fuzz coverage, checked {checked}"
        );
    }

    #[test]
    fn cross_world_tt_reuse_hits_exact_subgame_and_matches_unpruned() {
        // Two worlds share the exact same 3-trick subgame after Trick 1 completes (East and South
        // hold swapped cards on Trick 1 that both get played on Trick 1, leaving identical remaining
        // hands for Tricks 2..4!). Cross-world TT reuse without `reset_generation()` must produce
        // exact TT hits on World 2 AND match `solve_maxn_unpruned` bit-for-bit on both worlds.
        let mctx = MatchEvalContext {
            base_scores: [20, 30, 40, 50],
            min_player: 0,
            has_strict_leader: true,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };

        // Shared 3-card subgame after Trick 1 (Clubs):
        let n_sub = cards_to_mask(&[
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Three, Suit::Spades),
        ]);
        let e_sub = cards_to_mask(&[
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::Four, Suit::Spades),
        ]);
        let s_sub = cards_to_mask(&[
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Spades),
        ]);
        let w_sub = cards_to_mask(&[
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Spades),
        ]);

        // World 1: Trick 1 clubs are N=2♣, E=7♣, S=8♣, W=A♣ (W wins Trick 1 -> leads Trick 2).
        // World 2: Swap E=8♣ and S=7♣ -> after Trick 1 completes, remaining hands & leader (W)
        // are 100% IDENTICAL to World 1!
        let make_world = |e_club: Rank, s_club: Rank| BitState {
            hands: [
                n_sub | (1u64 << card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
                e_sub | (1u64 << card_to_bit(Card::new(e_club, Suit::Clubs))),
                s_sub | (1u64 << card_to_bit(Card::new(s_club, Suit::Clubs))),
                w_sub | (1u64 << card_to_bit(Card::new(Rank::Ace, Suit::Clubs))),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [1, 1, 0, 0],
            known_voids: [0; 4],
        };

        let w1 = make_world(Rank::Seven, Rank::Eight);
        let w2 = make_world(Rank::Eight, Rank::Seven);
        let ref1 = solve_maxn_unpruned(&w1, &mctx);
        let ref2 = solve_maxn_unpruned(&w2, &mctx);

        ENDGAME_TT.with(|cell| {
            let mut tt = cell.borrow_mut();
            tt.begin_search();

            let mut sctx1 = WorldSolverCtx {
                mctx,
                lin_met: None,
                deadline: None,
                cancel: None,
                nodes: 0,
                node_cap: 500_000,
                tt_hits: 0,
                killers: [[NO_MOVE; 4]; 40],
            };
            let res1 = solve_maxn(&w1, &mut sctx1, &mut tt, 0).expect("world 1 solves");
            assert_eq!(res1, ref1);

            // Solve World 2 in the SAME search_gen (cross-world exact TT reuse!)
            let mut sctx2 = WorldSolverCtx {
                mctx,
                lin_met: None,
                deadline: None,
                cancel: None,
                nodes: 0,
                node_cap: 500_000,
                tt_hits: 0,
                killers: [[NO_MOVE; 4]; 40],
            };
            let res2 = solve_maxn(&w2, &mut sctx2, &mut tt, 0).expect("world 2 solves");
            assert_eq!(res2, ref2);
            assert!(
                sctx2.tt_hits >= 1,
                "World 2 must reuse exact TT entries from World 1"
            );
            assert!(
                sctx2.nodes < sctx1.nodes,
                "cross-world TT reuse must cut World 2 node count ({} < {})",
                sctx2.nodes,
                sctx1.nodes
            );
        });
    }

    #[test]
    fn r4_six_card_endgame_gating_and_sole_moon_lead_ordering() {
        // 1. General 6-card hand: 2 seats already took penalties (moon dead!) AND > 8 pts remain
        //    (Q♠ + hearts still out) -> `SearchLookahead` MUST NOT enter exact 4-player Max^n!
        let hist_dead_moon = vec![
            completed_trick(
                PlayerPosition::North,
                [
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Clubs),
                ],
            ),
            completed_trick(
                PlayerPosition::East,
                [
                    Card::new(Rank::Three, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Clubs),
                ],
            ),
        ];
        // 6 cards per seat, including Q♠ + 11 hearts remaining (24 pts > 8!)
        let round_general_6 = make_round(
            PlayerPosition::North,
            [
                vec![
                    Card::new(Rank::Eight, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Nine, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Ten, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Eight, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Jack, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Spades),
                    Card::new(Rank::Ten, Suit::Hearts),
                    Card::new(Rank::Jack, Suit::Hearts),
                ],
            ],
            hist_dead_moon.clone(),
            Trick::new(PlayerPosition::North),
            true,
        );
        let mut tracker_gen = super::super::UnseenTracker::new();
        tracker_gen.reset_for_round(&round_general_6);
        let ctx_gen_search = BotContext::new(
            PlayerPosition::North,
            &round_general_6,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker_gen,
            BotDifficulty::SearchLookahead,
        );
        assert!(
            !should_use_exact_endgame(&ctx_gen_search),
            "general 6-card hand (takers >= 2 && rem_pts > 8) must bypass exact Max^n"
        );
        let ctx_gen_hard = BotContext::new(
            PlayerPosition::North,
            &round_general_6,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker_gen,
            BotDifficulty::FutureHard,
        );
        assert!(!should_use_exact_endgame(&ctx_gen_hard));

        // 2. Decisive 6-card hand with <= 8 remaining penalty points (even with 2 takers):
        //    only 4 hearts remain across the 24 cards (Q♠ already played in history!).
        let hist_low_rem = vec![
            completed_trick(
                PlayerPosition::North,
                [
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                ],
            ),
            completed_trick(
                PlayerPosition::East,
                [
                    Card::new(Rank::Seven, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Six, Suit::Hearts),
                ],
            ),
            completed_trick(
                PlayerPosition::South,
                [
                    Card::new(Rank::Jack, Suit::Hearts),
                    Card::new(Rank::Eight, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Hearts),
                ],
            ),
        ];
        // Remaining penalties: only Q♥, K♥, A♥ = 3 pts <= 8!
        let round_low_rem_6 = make_round(
            PlayerPosition::North,
            [
                vec![
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::King, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Eight, Suit::Clubs),
                    Card::new(Rank::Nine, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Spades),
                    Card::new(Rank::Six, Suit::Spades),
                ],
            ],
            hist_low_rem,
            Trick::new(PlayerPosition::North),
            true,
        );
        let mut tracker_low = super::super::UnseenTracker::new();
        tracker_low.reset_for_round(&round_low_rem_6);
        let ctx_low_search = BotContext::new(
            PlayerPosition::North,
            &round_low_rem_6,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker_low,
            BotDifficulty::SearchLookahead,
        );
        assert!(
            public_remaining_penalty_points(&ctx_low_search) <= 8,
            "expected <= 8 remaining penalty points"
        );
        assert!(
            should_use_exact_endgame(&ctx_low_search),
            "SearchLookahead must gate IN 6-card Max^n when remaining_penalty_points <= 8"
        );
        let ctx_low_hard = BotContext::new(
            PlayerPosition::North,
            &round_low_rem_6,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker_low,
            BotDifficulty::FutureHard,
        );
        assert!(
            !should_use_exact_endgame(&ctx_low_hard),
            "FutureHard remains <= 5 cards"
        );

        // 3. 6-card hand with moon_possible (only 1 taker with >= 16 sole pts, even with > 4 pts remaining):
        let hist_moon = vec![
            completed_trick(
                PlayerPosition::East,
                [
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                ],
            ),
            completed_trick(
                PlayerPosition::East,
                [
                    Card::new(Rank::King, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Clubs),
                ],
            ),
        ];
        let round_moon_6 = make_round(
            PlayerPosition::North,
            [
                round_general_6.hand(PlayerPosition::North).cards().to_vec(),
                round_general_6.hand(PlayerPosition::East).cards().to_vec(),
                round_general_6.hand(PlayerPosition::South).cards().to_vec(),
                round_general_6.hand(PlayerPosition::West).cards().to_vec(),
            ],
            hist_moon,
            Trick::new(PlayerPosition::North),
            true,
        );
        let mut tracker_moon = super::super::UnseenTracker::new();
        tracker_moon.reset_for_round(&round_moon_6);
        let ctx_moon_search = BotContext::new(
            PlayerPosition::North,
            &round_moon_6,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker_moon,
            BotDifficulty::SearchLookahead,
        );
        assert!(
            should_use_exact_endgame(&ctx_moon_search),
            "SearchLookahead must gate IN 6-card Max^n when moon_possible (<= 1 taker)"
        );

        // 4. `order_endgame_moves` on lead with `sole_self_moon` puts guaranteed bosses first!
        let st_moon_lead = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::King, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Spades),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Spades),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [16, 0, 0, 0], // North sole taker >= 10 -> sole_self_moon!
            known_voids: [0; 4],
        };
        let mut ordered = [0u8; 13];
        let mctx_zero = MatchEvalContext {
            base_scores: [0; 4],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let n = order_endgame_moves(
            &st_moon_lead,
            0,
            st_moon_lead.legal_mask(0),
            NO_MOVE,
            NO_MOVE,
            &mctx_zero,
            &mut ordered,
        );
        assert_eq!(n, 3);
        assert_eq!(
            ordered[0],
            card_to_bit(Card::new(Rank::Ace, Suit::Hearts)),
            "sole_self_moon lead ordering must try live boss heart A♥ first"
        );
        assert_eq!(
            ordered[1],
            card_to_bit(Card::new(Rank::Ace, Suit::Diamonds)),
            "sole_self_moon lead ordering must try live boss A♦ before non-boss 2♣"
        );

        // 5. Minimum accepted worlds floor: `(world_count / 4).max(8).min(world_count)`
        assert_eq!(min_accepted_endgame_worlds(4), 4);
        assert_eq!(min_accepted_endgame_worlds(8), 8);
        assert_eq!(min_accepted_endgame_worlds(24), 8);
        assert_eq!(min_accepted_endgame_worlds(32), 8);
        assert_eq!(min_accepted_endgame_worlds(64), 16);
        assert_eq!(min_accepted_endgame_worlds(128), 32);
    }

    #[test]
    fn r5_six_card_gating_sole_pts_and_follow_suit_moon_ordering() {
        // 1. 6-card hand with takers == 0 (all 26 pts live!) MUST NOT enter exact 6-card Max^n!
        let hist_zero = vec![completed_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Two, Suit::Clubs),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Four, Suit::Clubs),
                Card::new(Rank::Five, Suit::Clubs),
            ],
        )];
        let round_zero_6 = make_round(
            PlayerPosition::North,
            [
                vec![
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Eight, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Nine, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Spades),
                    Card::new(Rank::Eight, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Hearts),
                ],
            ],
            hist_zero,
            Trick::new(PlayerPosition::North),
            false,
        );
        let mut tracker_zero = super::super::UnseenTracker::new();
        tracker_zero.reset_for_round(&round_zero_6);
        let ctx_zero = BotContext::new(
            PlayerPosition::North,
            &round_zero_6,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker_zero,
            BotDifficulty::SearchLookahead,
        );
        assert!(
            !should_use_exact_endgame(&ctx_zero),
            "6-card hand with takers == 0 (all 26 pts live) must bypass 6-card Max^n"
        );

        // 2. 6-card hand with takers == 1 but sole_pts == 4 (< 13) and rem_pts > 8 -> bypass Max^n!
        let hist_low_sole = vec![completed_trick(
            PlayerPosition::East,
            [
                Card::new(Rank::Ten, Suit::Hearts),
                Card::new(Rank::Jack, Suit::Hearts),
                Card::new(Rank::Queen, Suit::Hearts),
                Card::new(Rank::King, Suit::Hearts),
            ],
        )];
        let round_low_sole_6 = make_round(
            PlayerPosition::North,
            [
                round_zero_6.hand(PlayerPosition::North).cards().to_vec(),
                round_zero_6.hand(PlayerPosition::East).cards().to_vec(),
                round_zero_6.hand(PlayerPosition::South).cards().to_vec(),
                round_zero_6.hand(PlayerPosition::West).cards().to_vec(),
            ],
            hist_low_sole,
            Trick::new(PlayerPosition::North),
            true,
        );
        let mut tracker_ls = super::super::UnseenTracker::new();
        tracker_ls.reset_for_round(&round_low_sole_6);
        let ctx_ls = BotContext::new(
            PlayerPosition::North,
            &round_low_sole_6,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker_ls,
            BotDifficulty::SearchLookahead,
        );
        assert!(
            !should_use_exact_endgame(&ctx_ls),
            "6-card hand with takers == 1 and sole_pts == 4 (< 13) must bypass 6-card Max^n"
        );

        // 3. 6-card hand with takers == 1 and sole_pts == 13 (exact Q♠ crisis) -> enters Max^n!
        let hist_qs_sole = vec![completed_trick(
            PlayerPosition::East,
            [
                Card::new(Rank::Ace, Suit::Spades),
                Card::new(Rank::Queen, Suit::Spades),
                Card::new(Rank::Five, Suit::Spades),
                Card::new(Rank::Six, Suit::Spades),
            ],
        )];
        let round_qs_sole_6 = make_round(
            PlayerPosition::North,
            [
                round_zero_6.hand(PlayerPosition::North).cards().to_vec(),
                vec![
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Spades),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ],
                round_zero_6.hand(PlayerPosition::South).cards().to_vec(),
                round_zero_6.hand(PlayerPosition::West).cards().to_vec(),
            ],
            hist_qs_sole,
            Trick::new(PlayerPosition::North),
            true,
        );
        let mut tracker_qs = super::super::UnseenTracker::new();
        tracker_qs.reset_for_round(&round_qs_sole_6);
        let ctx_qs = BotContext::new(
            PlayerPosition::North,
            &round_qs_sole_6,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker_qs,
            BotDifficulty::SearchLookahead,
        );
        assert!(
            !should_use_exact_endgame(&ctx_qs),
            "Round-1 6-card hand with sole_pts == 13 (< 16) must bypass 6-card Max^n"
        );

        let hist_qs_16 = vec![
            completed_trick(
                PlayerPosition::East,
                [
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Five, Suit::Spades),
                    Card::new(Rank::Six, Suit::Spades),
                ],
            ),
            completed_trick(
                PlayerPosition::East,
                [
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                    Card::new(Rank::Eight, Suit::Clubs),
                ],
            ),
        ];
        let round_qs_16 = make_round(
            PlayerPosition::North,
            [
                round_zero_6.hand(PlayerPosition::North).cards().to_vec(),
                vec![
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Spades),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ],
                round_zero_6.hand(PlayerPosition::South).cards().to_vec(),
                round_zero_6.hand(PlayerPosition::West).cards().to_vec(),
            ],
            hist_qs_16,
            Trick::new(PlayerPosition::North),
            true,
        );
        let mut tracker_qs16 = super::super::UnseenTracker::new();
        tracker_qs16.reset_for_round(&round_qs_16);
        let ctx_qs16 = BotContext::new(
            PlayerPosition::North,
            &round_qs_16,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker_qs16,
            BotDifficulty::SearchLookahead,
        );
        assert!(
            should_use_exact_endgame(&ctx_qs16),
            "Round-1 6-card hand with takers == 1 and sole_pts == 16 must gate IN 6-card Max^n"
        );

        // 4. `order_endgame_moves` follow-suit branch under `sole_self_moon`:
        //    overtakes (rank > win_rank) ordered descending before ducks!
        let st_follow_moon = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::King, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Ten, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Clubs),
                    Card::new(Rank::Nine, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Jack, Suit::Clubs),
                    Card::new(Rank::Queen, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                ]),
            ],
            trick_cards: [
                (3, card_to_bit(Card::new(Rank::Seven, Suit::Clubs))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 3,
            trick_lead_suit: 0,
            trick_winner: 3,
            trick_win_rank: 5, // Seven
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [15, 0, 0, 0], // North sole_self_moon!
            known_voids: [0; 4],
        };
        let mut ordered = [0u8; 13];
        let mctx_zero = MatchEvalContext {
            base_scores: [0; 4],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let n = order_endgame_moves(
            &st_follow_moon,
            0,
            st_follow_moon.legal_mask(0),
            NO_MOVE,
            NO_MOVE,
            &mctx_zero,
            &mut ordered,
        );
        assert_eq!(n, 4);
        assert_eq!(ordered[0], card_to_bit(Card::new(Rank::Ace, Suit::Clubs)));
        assert_eq!(ordered[1], card_to_bit(Card::new(Rank::King, Suit::Clubs)));
        assert_eq!(ordered[2], card_to_bit(Card::new(Rank::Two, Suit::Clubs)));
        assert_eq!(ordered[3], card_to_bit(Card::new(Rank::Four, Suit::Clubs)));

        // 5. `accept_endgame_solve` enforces >= 1/2 exact at 6+ cards and >= 1/3 exact at 5 cards
        assert!(!accept_endgame_solve(6, 32, 32, 15));
        assert!(!accept_endgame_solve(6, 32, 32, 0));
        assert!(accept_endgame_solve(6, 32, 32, 16));
        assert!(accept_endgame_solve(6, 32, 32, 32));
        assert!(!accept_endgame_solve(5, 64, 64, 21)); // < 1/3 exact floor at 5 cards
        assert!(accept_endgame_solve(5, 64, 64, 22)); // >= 1/3 exact floor at 5 cards
        assert!(!accept_endgame_solve(5, 64, 15, 15)); // below min_accepted (16)
    }

    #[test]
    fn r5_last_trick_o1_and_tightened_upper_bound_match_unpruned_maxn() {
        use rand::Rng;

        // 1. Direct unit check of tightened `compute_upper_bound`:
        //    (a) min_player already played and lost a 13-pt Q♠ trick -> cannot win trick_pts!
        let mctx_leader = MatchEvalContext {
            base_scores: [50, 10, 40, 45],
            min_player: 1, // East
            has_strict_leader: true,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let st_mp_lost = BitState {
            hands: [
                cards_to_mask(&[Card::new(Rank::Two, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Two, Suit::Hearts)]),
                cards_to_mask(&[Card::new(Rank::Three, Suit::Hearts)]),
                cards_to_mask(&[Card::new(Rank::Four, Suit::Hearts)]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Two, Suit::Clubs))), // East (min_player) led 2♣
                (2, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))), // South won A♣
                (3, QUEEN_OF_SPADES_BIT),                            // West dumped Q♠!
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 2, // South winning, NOT East!
            trick_win_rank: 12,
            trick_pts: 13,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [1, 1, 0, 0],
            known_voids: [0; 4],
        };
        let rem_pts = st_mp_lost.remaining_penalty_points();
        assert_eq!(rem_pts, 16); // 13 on trick + 3 hearts in hands
        let ub_mp_lost = compute_upper_bound(
            &st_mp_lost,
            0,
            st_mp_lost.legal_mask(0),
            rem_pts,
            &mctx_leader,
        );
        // North has 1 pt, East (leader at 10) already played and lost the 13-pt Q♠ trick so East
        // can gain at most 3 more pts (not 16!). Verify MET upper bound is strictly tighter than
        // allowing East to take all 16 pts AND strictly >= every reachable outcome!
        let mut st_mp_winning = st_mp_lost;
        st_mp_winning.trick_winner = 1; // If East WERE winning the 13-pt Q♠ trick
        let ub_mp_winning = compute_upper_bound(
            &st_mp_winning,
            0,
            st_mp_winning.legal_mask(0),
            rem_pts,
            &mctx_leader,
        );
        assert!(
            ub_mp_lost < ub_mp_winning,
            "tightened MET upper bound must exclude trick_pts when East already lost the trick ({ub_mp_lost} < {ub_mp_winning})"
        );
        assert!(ub_mp_lost >= utility_for_seat([1, 4, 13, 0], 0, &mctx_leader));

        //    (b) Guaranteed bust + provably cannot win -> MET term_bp == 0, cont_bp == 0, ub == -10
        let mctx_busted = MatchEvalContext {
            base_scores: [95, 20, 40, 50],
            min_player: 1,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let st_busted = BitState {
            hands: [
                cards_to_mask(&[Card::new(Rank::Two, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Three, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Four, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Two, Suit::Hearts)]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [5, 1, 0, 0], // North already at 95+5 = 100! East max is 20+1+1 = 22 <= 100!
            known_voids: [0; 4],
        };
        let ub_busted = compute_upper_bound(
            &st_busted,
            0,
            st_busted.legal_mask(0),
            st_busted.remaining_penalty_points(),
            &mctx_busted,
        );
        // 0 bp (provable match loss) - 5 * 2 (tiebreaker) = -10!
        assert_eq!(ub_busted, -10);

        // 2. Fuzz-verify `try_resolve_last_trick` + `solve_maxn` vs `solve_maxn_unpruned` across
        //    random 1-card, 2-card, and 3-card endgames with adversarial scoreboards!
        let mut rng = SmallRng::seed_from_u64(0x5EED_F00D_CAFE_BABE);
        let mut deck: [u8; 52] = std::array::from_fn(|i| i as u8);
        let scoreboards: [[u32; 4]; 5] = [
            [0, 0, 0, 0],
            [20, 21, 95, 50],
            [95, 20, 40, 50],
            [80, 82, 95, 90],
            [35, 10, 60, 45],
        ];

        for trial in 0..80usize {
            for i in (1..52).rev() {
                let j = rng.gen_range(0..=i);
                deck.swap(i, j);
            }
            let cards_per_seat = match trial % 3 {
                0 => 1usize,
                1 => 2usize,
                _ => 3usize,
            };
            let mut hands = [0u64; 4];
            for s in 0..4 {
                for &b in &deck[s * cards_per_seat..(s + 1) * cards_per_seat] {
                    hands[s] |= 1u64 << b;
                }
            }
            let leader = (trial % 4) as u8;
            let pen_mode = trial % 4;
            let penalties = match pen_mode {
                0 => [0, 0, 0, 0],
                1 => [1, 1, 0, 0],
                2 => [20, 0, 0, 0],
                _ => [5, 2, 1, 0],
            };
            let mut state = BitState {
                hands,
                trick_cards: [(0, 0); 4],
                trick_len: 0,
                trick_leader: leader,
                trick_lead_suit: 0,
                trick_winner: leader,
                trick_win_rank: 0,
                trick_pts: 0,
                hearts_broken: true,
                is_first_trick: false,
                penalties,
                known_voids: [0; 4],
            };
            // Advance 0..=3 plays on the first trick to test mid-trick states too
            let advance = trial % 4;
            for _ in 0..advance {
                let tp = state.to_play();
                let leg = state.legal_mask(tp);
                if leg == 0 {
                    break;
                }
                let (next, _) = state.play_card(tp, lowest_bit(leg));
                state = next;
            }

            let base_scores = scoreboards[trial % scoreboards.len()];
            let max_s = base_scores.iter().copied().max().unwrap();
            let min_s = base_scores.iter().copied().min().unwrap();
            let min_idx = base_scores.iter().position(|&v| v == min_s).unwrap() as u8;
            let min_cnt = base_scores.iter().filter(|&&v| v == min_s).count();
            let mctx = MatchEvalContext {
                base_scores,
                min_player: min_idx,
                has_strict_leader: min_cnt == 1,
                bust_relevant: max_s.saturating_add(26) >= 100,
                moon_threat_opponent: None,
                self_moon_seat: None,
                root_seat: 0,
                qs_known_holder: None,
            };

            let ref_raw = solve_maxn_unpruned(&state, &mctx);
            let ref_u = utility_for_seat(apply_moon_scoring(ref_raw), state.to_play(), &mctx);

            ENDGAME_TT.with(|cell| {
                let mut tt = cell.borrow_mut();
                tt.begin_search();
                let mut sctx = WorldSolverCtx {
                    mctx,
                    lin_met: None,
                    deadline: None,
                    cancel: None,
                    nodes: 0,
                    node_cap: 500_000,
                    tt_hits: 0,
                    killers: [[NO_MOVE; 4]; 40],
                };
                let got_raw = solve_maxn(&state, &mut sctx, &mut tt, 0).expect("solves");
                let got_u = utility_for_seat(apply_moon_scoring(got_raw), state.to_play(), &mctx);
                assert_eq!(
                    got_u, ref_u,
                    "trial {trial}: solve_maxn utility mismatch ({got_raw:?} vs {ref_raw:?})"
                );
                if cards_per_seat == 1 && state.hands[state.to_play() as usize] != 0 {
                    assert_eq!(
                        try_resolve_last_trick(&state),
                        Some(ref_raw),
                        "trial {trial}: try_resolve_last_trick must match exact unpruned result"
                    );
                }
            });
        }
    }

    #[test]
    fn r6_met_grid_monotonicity_and_10k_upper_bound_fuzz() {
        // 1. Exhaustive monotonicity of the precomputed canonical 21^4 MET table in seat 0's own score
        let table = match_equity_table();
        for o1 in 0..MET_DIM {
            for o2 in o1..MET_DIM {
                for o3 in o2..MET_DIM {
                    for a in 0..(MET_DIM - 1) {
                        let p_lo = table[met_canon_idx(a, o1, o2, o3)];
                        let p_hi = table[met_canon_idx(a + 1, o1, o2, o3)];
                        assert!(
                            p_hi <= p_lo + 1e-6,
                            "MET table not monotone in own score at ({a}->{}, {o1}, {o2}, {o3}): {p_hi} > {p_lo}",
                            a + 1
                        );
                    }
                }
            }
        }

        // 2. 10,000+ case fuzz of `compute_upper_bound >= utility_for_seat` including mid-trick
        //    `trick_len = 1, 2, 3`, `seat_played_in_current_trick`, overtime, ties, and multi-busts
        let scoreboards: [[u32; 4]; 12] = [
            [0, 0, 0, 0],
            [60, 88, 92, 75],
            [70, 75, 95, 80],
            [95, 40, 60, 70],
            [20, 40, 92, 60],
            [80, 82, 95, 90],
            [99, 99, 99, 99],
            [100, 95, 98, 102],
            [105, 110, 101, 108],
            [50, 99, 99, 99],
            [89, 89, 89, 89],
            [35, 10, 60, 45],
        ];
        let mut checked = 0usize;
        for &base_scores in &scoreboards {
            let max_s = base_scores.iter().copied().max().unwrap();
            let min_s = base_scores.iter().copied().min().unwrap();
            let min_idx = base_scores.iter().position(|&v| v == min_s).unwrap() as u8;
            let min_cnt = base_scores.iter().filter(|&&v| v == min_s).count();
            let mctx = MatchEvalContext {
                base_scores,
                min_player: min_idx,
                has_strict_leader: min_cnt == 1,
                bust_relevant: max_s.saturating_add(26) >= 100,
                moon_threat_opponent: None,
                self_moon_seat: None,
                root_seat: 0,
                qs_known_holder: None,
            };
            let cur_pen = [2u8, 1, 0, 0];
            for &(trick_len, trick_pts) in &[(0u8, 0u8), (2u8, 4u8), (3u8, 6u8)] {
                let rem_pts = 9u8;
                for seat in 0..4u8 {
                    let leader = (seat + 4 - trick_len) & 3;
                    let winner = leader; // leader is winning current trick
                    let legal = 1u64 << card_to_bit(Card::new(Rank::Two, Suit::Clubs));
                    let state = BitState {
                        hands: [legal, legal, legal, legal],
                        trick_cards: [
                            (leader, 0),
                            ((leader + 1) & 3, 1),
                            ((leader + 2) & 3, 2),
                            (0, 0),
                        ],
                        trick_len,
                        trick_leader: leader,
                        trick_lead_suit: 0,
                        trick_winner: winner,
                        trick_win_rank: 10,
                        trick_pts,
                        hearts_broken: true,
                        is_first_trick: false,
                        penalties: cur_pen,
                        known_voids: [0; 4],
                    };
                    let ub = compute_upper_bound(&state, seat, legal, rem_pts, &mctx);

                    // Distribute `trick_pts` ONLY to seats that have NOT played (or are `winner`)
                    let rem_after_trick = rem_pts - trick_pts;
                    for trick_taker in 0..4usize {
                        if trick_pts > 0
                            && trick_taker != winner as usize
                            && (trick_len == 3
                                || seat_played_in_current_trick(&state, trick_taker as u8))
                        {
                            continue;
                        }
                        for d0 in 0..=rem_after_trick {
                            for d1 in 0..=(rem_after_trick - d0) {
                                for d2 in 0..=(rem_after_trick - d0 - d1) {
                                    let d3 = rem_after_trick - d0 - d1 - d2;
                                    let mut final_raw = [
                                        cur_pen[0] + d0,
                                        cur_pen[1] + d1,
                                        cur_pen[2] + d2,
                                        cur_pen[3] + d3,
                                    ];
                                    final_raw[trick_taker] += trick_pts;
                                    let u = utility_for_seat(final_raw, seat, &mctx);
                                    assert!(
                                        ub >= u,
                                        "MET upper_bound UNSOUND! base={base_scores:?} seat={seat} \
                                         trick_len={trick_len} trick_pts={trick_pts} final={final_raw:?} ub={ub} < u={u}"
                                    );
                                    checked += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(checked > 20_000, "expected >20k fuzz checks, ran {checked}");
    }

    #[test]
    fn r6_canonical_mid_trick_tt_hash_and_two_way_pv_tt() {
        // 1. Two mid-trick states differing ONLY in dead losing card identity on the current trick
        //    (East played 2♣ vs 3♣ under North's winning K♣) MUST produce IDENTICAL canonical hash!
        let hands = [
            cards_to_mask(&[
                Card::new(Rank::Ace, Suit::Hearts),
                Card::new(Rank::Four, Suit::Diamonds),
            ]),
            cards_to_mask(&[
                Card::new(Rank::King, Suit::Hearts),
                Card::new(Rank::Five, Suit::Diamonds),
            ]),
            cards_to_mask(&[
                Card::new(Rank::Six, Suit::Clubs),
                Card::new(Rank::Six, Suit::Diamonds),
                Card::new(Rank::Queen, Suit::Hearts),
            ]),
            cards_to_mask(&[
                Card::new(Rank::Seven, Suit::Clubs),
                Card::new(Rank::Seven, Suit::Diamonds),
                Card::new(Rank::Jack, Suit::Hearts),
            ]),
        ];
        let st_a = BitState {
            hands,
            trick_cards: [
                (0, card_to_bit(Card::new(Rank::King, Suit::Clubs))),
                (1, card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
                (0, 0),
                (0, 0),
            ],
            trick_len: 2,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 11, // King
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [1, 2, 0, 0],
            known_voids: [0; 4],
        };
        let mut st_b = st_a;
        st_b.trick_cards[1] = (1, card_to_bit(Card::new(Rank::Three, Suit::Clubs)));

        assert_eq!(
            hash_bit_state_pair(&st_a, false, [0; 4], 4),
            hash_bit_state_pair(&st_b, false, [0; 4], 4),
            "canonical mid-trick hash must ignore losing played card identity"
        );
        assert_eq!(
            hash_bit_state_pair(&st_a, true, [20; 4], 4),
            hash_bit_state_pair(&st_b, true, [20; 4], 4),
            "canonical mid-trick hash (match mode) must ignore losing played card identity"
        );

        // Changing trick_pts or trick_win_rank MUST change the canonical hash
        let mut st_pts = st_a;
        st_pts.trick_pts = 1;
        assert_ne!(
            hash_bit_state_pair(&st_a, false, [0; 4], 4),
            hash_bit_state_pair(&st_pts, false, [0; 4], 4)
        );

        // 2. Split `full_key` 2-way exact TT + 16K `struct_key` PV table:
        //    - Multiple distinct penalty histories with same `struct_key` coexist WITHOUT thrashing!
        //    - An unseen penalty history with the same `struct_key` receives `TTProbe::PvHint(best_move)`.
        let mut tt = EndgameTT::new();
        tt.begin_search();
        let (sk, fk1) = hash_bit_state_pair(&st_a, true, [20; 4], 4);
        let mut st_pen2 = st_a;
        st_pen2.penalties = [2, 1, 0, 0];
        let (sk2, fk2) = hash_bit_state_pair(&st_pen2, true, [20; 4], 4);
        assert_eq!(sk, sk2);
        assert_ne!(fk1, fk2);

        let mut st_pen3 = st_a;
        st_pen3.penalties = [3, 0, 0, 0];
        let (sk3, fk3) = hash_bit_state_pair(&st_pen3, true, [20; 4], 4);
        assert_eq!(sk, sk3);

        tt.store(sk, fk1, [1, 2, 3, 4], 17, 12); // deep entry
        tt.store(sk, fk2, [4, 3, 2, 1], 19, 8); // 2nd penalty history

        // Both exact entries coexist!
        assert!(matches!(tt.probe(sk, fk1), TTProbe::Exact([1, 2, 3, 4])));
        assert!(matches!(tt.probe(sk, fk2), TTProbe::Exact([4, 3, 2, 1])));
        // 3rd unseen penalty history gets PV hint from deeper entry in separate PV table!
        assert!(matches!(tt.probe(sk, fk3), TTProbe::PvHint(17)));

        // Storing 3rd penalty history does NOT evict fk1 or fk2!
        tt.store(sk, fk3, [0, 0, 1, 2], 21, 6);
        assert!(matches!(tt.probe(sk, fk1), TTProbe::Exact([1, 2, 3, 4])));
        assert!(matches!(tt.probe(sk, fk2), TTProbe::Exact([4, 3, 2, 1])));
        assert!(matches!(tt.probe(sk, fk3), TTProbe::Exact([0, 0, 1, 2])));

        // Depth <= 4 (<= 1-card leaf) skips TT writes cleanly
        tt.store(sk ^ 0x1234, fk1 ^ 0x1234, [0, 0, 0, 0], 5, 4);
        assert!(matches!(tt.probe(sk ^ 0x1234, fk1 ^ 0x1234), TTProbe::Miss));
    }

    #[test]
    fn r7_ub_exact_pruning_5k_random_soundness_and_maxn_parity() {
        use rand::Rng;

        // 1. Exact `compute_upper_bound` without `+ 1` bug: when `rem_pts == 0`, `ub` must equal
        //    exact `utility_for_seat` so `best_util >= ub` fires immediately!
        let mctx_exact = MatchEvalContext {
            base_scores: [42, 57, 63, 71],
            min_player: 0,
            has_strict_leader: true,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let st_zero_rem = BitState {
            hands: [
                cards_to_mask(&[Card::new(Rank::Two, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Three, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Four, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Five, Suit::Clubs)]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [4, 2, 10, 10],
            known_voids: [0; 4],
        };
        for seat in 0..4u8 {
            let ub = compute_upper_bound(
                &st_zero_rem,
                seat,
                st_zero_rem.hands[seat as usize],
                0,
                &mctx_exact,
            );
            let actual = utility_for_seat(st_zero_rem.penalties, seat, &mctx_exact);
            assert_eq!(
                ub, actual,
                "zero-remaining-pts UB must match exact utility with zero +1 inflation (seat {seat})"
            );
        }

        // 2. 5,000+ randomized match-round `BitState` soundness checks including 2-opponent overtime
        //    ties (`my_min_final > opp_min`), near-100 cliffs, mid-trick states, and forced 4th-seat captures.
        let mut rng = SmallRng::seed_from_u64(0x2026_1224_C0DE_7777);
        let mut checked = 0usize;
        for trial in 0..6_000usize {
            // Mix general match scoreboards + explicit opponent-tie overtime & near-cliff boards
            let base_scores = match trial % 5 {
                0 => {
                    let t = rng.gen_range(70..=99);
                    let me = rng.gen_range(t..=105);
                    let buster = rng.gen_range(85..=112);
                    [me, t, t, buster]
                }
                1 => [
                    rng.gen_range(80..=105),
                    rng.gen_range(80..=105),
                    rng.gen_range(80..=105),
                    rng.gen_range(80..=105),
                ],
                2 => {
                    let t = rng.gen_range(74..=99);
                    [rng.gen_range(74..=99), t, t, rng.gen_range(74..=99)]
                }
                3 => [
                    rng.gen_range(0..=99),
                    rng.gen_range(0..=99),
                    rng.gen_range(0..=99),
                    rng.gen_range(0..=99),
                ],
                _ => [
                    rng.gen_range(90..=115),
                    rng.gen_range(90..=115),
                    rng.gen_range(90..=115),
                    rng.gen_range(90..=115),
                ],
            };
            let max_s = base_scores.iter().copied().max().unwrap();
            let min_s = base_scores.iter().copied().min().unwrap();
            let min_idx = base_scores.iter().position(|&v| v == min_s).unwrap() as u8;
            let min_cnt = base_scores.iter().filter(|&&v| v == min_s).count();
            let mctx = MatchEvalContext {
                base_scores,
                min_player: min_idx,
                has_strict_leader: min_cnt == 1,
                bust_relevant: max_s.saturating_add(26) >= 100,
                moon_threat_opponent: None,
                self_moon_seat: None,
                root_seat: 0,
                qs_known_holder: None,
            };

            let cur_pen = [
                rng.gen_range(1..=6u8),
                rng.gen_range(1..=6u8),
                rng.gen_range(0..=5u8),
                rng.gen_range(0..=5u8),
            ];
            let rem_pts = rng.gen_range(0..=16u8);
            let trick_len = rng.gen_range(0..=3u8);
            let trick_pts = if trick_len == 0 {
                0
            } else {
                rng.gen_range(0..=rem_pts.min(14))
            };
            let seat = rng.gen_range(0..4u8);
            let leader = (seat + 4 - trick_len) & 3;
            let winner = (leader + rng.gen_range(0..=trick_len.saturating_sub(1))) & 3;
            let legal = 1u64 << card_to_bit(Card::new(Rank::Two, Suit::Clubs));
            let state = BitState {
                hands: [legal, legal, legal, legal],
                trick_cards: [
                    (leader, 0),
                    ((leader + 1) & 3, 1),
                    ((leader + 2) & 3, 2),
                    (0, 0),
                ],
                trick_len,
                trick_leader: leader,
                trick_lead_suit: 0,
                trick_winner: winner,
                trick_win_rank: 10,
                trick_pts,
                hearts_broken: true,
                is_first_trick: false,
                penalties: cur_pen,
                known_voids: [0; 4],
            };

            let ub = compute_upper_bound(&state, seat, legal, rem_pts, &mctx);

            // Sample a valid reachable outcome respecting `trick_pts` winner constraints
            let rem_after_trick = rem_pts - trick_pts;
            let mut eligible = Vec::with_capacity(4);
            for t in 0..4usize {
                if trick_pts == 0
                    || t == winner as usize
                    || (trick_len < 3 && !seat_played_in_current_trick(&state, t as u8))
                {
                    eligible.push(t);
                }
            }
            let trick_taker = eligible[rng.gen_range(0..eligible.len())];
            let mut final_raw = cur_pen;
            final_raw[trick_taker] = final_raw[trick_taker].saturating_add(trick_pts);
            let mut left = rem_after_trick;
            for _ in 0..3 {
                let d = rng.gen_range(0..=left);
                let who = rng.gen_range(0..4usize);
                final_raw[who] = final_raw[who].saturating_add(d);
                left -= d;
            }
            let last_who = rng.gen_range(0..4usize);
            final_raw[last_who] = final_raw[last_who].saturating_add(left);

            let eff = apply_moon_scoring(final_raw);
            let actual = utility_for_seat(eff, seat, &mctx);
            assert!(
                ub >= actual,
                "UNSOUND UB on trial {trial}: base={base_scores:?} cur_pen={cur_pen:?} seat={seat} \
                 trick_len={trick_len} trick_pts={trick_pts} rem_pts={rem_pts} final={final_raw:?} \
                 ub={ub} < actual={actual}"
            );
            checked += 1;
        }
        assert_eq!(checked, 6_000);

        // 3. Exact Max^n parity (`solve_maxn` with UB vs `solve_maxn_unpruned`) across 120 random
        //    2- and 3-card match-round games including overtime-tie scoreboards!
        let mut deck: [u8; 52] = std::array::from_fn(|i| i as u8);
        let ot_scoreboards: [[u32; 4]; 6] = [
            [90, 90, 92, 98],
            [88, 88, 91, 102],
            [76, 76, 80, 95],
            [60, 88, 92, 75],
            [96, 96, 98, 99],
            [45, 52, 67, 81],
        ];
        for trial in 0..120usize {
            for i in (1..52).rev() {
                let j = rng.gen_range(0..=i);
                deck.swap(i, j);
            }
            let cards_per_seat = if trial % 2 == 0 { 2usize } else { 3usize };
            let mut hands = [0u64; 4];
            for s in 0..4 {
                for &b in &deck[s * cards_per_seat..(s + 1) * cards_per_seat] {
                    hands[s] |= 1u64 << b;
                }
            }
            let leader = (trial % 4) as u8;
            let penalties = match trial % 3 {
                0 => [1, 1, 0, 0],
                1 => [3, 2, 1, 0],
                _ => [0, 0, 0, 0],
            };
            let state = BitState {
                hands,
                trick_cards: [(0, 0); 4],
                trick_len: 0,
                trick_leader: leader,
                trick_lead_suit: 0,
                trick_winner: leader,
                trick_win_rank: 0,
                trick_pts: 0,
                hearts_broken: true,
                is_first_trick: false,
                penalties,
                known_voids: [0; 4],
            };
            let base_scores = ot_scoreboards[trial % ot_scoreboards.len()];
            let max_s = base_scores.iter().copied().max().unwrap();
            let min_s = base_scores.iter().copied().min().unwrap();
            let min_idx = base_scores.iter().position(|&v| v == min_s).unwrap() as u8;
            let min_cnt = base_scores.iter().filter(|&&v| v == min_s).count();
            let mctx = MatchEvalContext {
                base_scores,
                min_player: min_idx,
                has_strict_leader: min_cnt == 1,
                bust_relevant: max_s.saturating_add(26) >= 100,
                moon_threat_opponent: None,
                self_moon_seat: None,
                root_seat: 0,
                qs_known_holder: None,
            };

            let ref_raw = solve_maxn_unpruned(&state, &mctx);
            let ref_u = utility_for_seat(apply_moon_scoring(ref_raw), state.to_play(), &mctx);
            ENDGAME_TT.with(|cell| {
                let mut tt = cell.borrow_mut();
                tt.begin_search();
                let mut sctx = WorldSolverCtx {
                    mctx,
                    lin_met: None,
                    deadline: None,
                    cancel: None,
                    nodes: 0,
                    node_cap: 500_000,
                    tt_hits: 0,
                    killers: [[NO_MOVE; 4]; 40],
                };
                let got_raw = solve_maxn(&state, &mut sctx, &mut tt, 0).expect("solves");
                let got_u = utility_for_seat(apply_moon_scoring(got_raw), state.to_play(), &mctx);
                assert_eq!(
                    got_u, ref_u,
                    "Max^n parity mismatch on trial {trial} base={base_scores:?}: got={got_raw:?} ({got_u}) vs ref={ref_raw:?} ({ref_u})"
                );
            });
        }
    }

    #[test]
    fn r7_endgame_tt_struct_tag_gating_and_leverage_bp_per_pt() {
        // 1. EndgameTT `struct_tag` prevents cross-position PV pollution on 16-bit bucket collision
        let mut tt = EndgameTT::new();
        tt.begin_search();
        let sk1: u64 = 0x1111_2222_0000_0042;
        let fk1: u64 = 0xAAAA_BBBB_CCCC_0042;
        let sk_same_bucket_diff_tag: u64 = 0x9999_8888_0000_0042;
        let fk_other: u64 = 0xDEAD_BEEF_1234_0042;
        let fk_same_struct_diff_pen: u64 = 0x1234_5678_9ABC_0042;

        tt.store(sk1, fk1, [1, 2, 3, 4], 27, 12);
        assert!(matches!(tt.probe(sk1, fk1), TTProbe::Exact([1, 2, 3, 4])));
        assert!(
            matches!(tt.probe(sk1, fk_same_struct_diff_pen), TTProbe::PvHint(27)),
            "same struct_tag must return PvHint"
        );
        assert!(
            matches!(tt.probe(sk_same_bucket_diff_tag, fk_other), TTProbe::Miss),
            "different struct_tag colliding in the same 16-bit bucket must NOT pollute PV"
        );

        // 2. `match_leverage_bp_per_pt` calibration
        let mk = |base: [u32; 4]| MatchEvalContext {
            base_scores: base,
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: base.into_iter().max().unwrap() + 26 >= 100,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        assert_eq!(match_leverage_bp_per_pt(&mk([0, 0, 0, 0]), 0), 100);
        let trailing_bp = match_leverage_bp_per_pt(&mk([85, 20, 25, 30]), 0);
        assert!(
            trailing_bp <= 30,
            "deeply trailing seat should have compressed leverage, got {trailing_bp}"
        );
        let cliff_bp = match_leverage_bp_per_pt(&mk([70, 75, 95, 80]), 0);
        assert!(
            cliff_bp >= 250,
            "near-bust cliff should have high leverage, got {cliff_bp}"
        );

        // 3. 6-card Max^n gating on match rounds: rem_pts <= 6 (or bust_relevant && rem_pts <= 10)
        // Build a 6-card round with rem_pts == 8 (8 hearts alive, Q♠ already played).
        let hist_qs_played = vec![
            completed_trick(
                PlayerPosition::East,
                [
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Five, Suit::Spades),
                    Card::new(Rank::Six, Suit::Spades),
                ],
            ),
            completed_trick(
                PlayerPosition::South,
                [
                    Card::new(Rank::Ten, Suit::Hearts),
                    Card::new(Rank::Jack, Suit::Hearts),
                    Card::new(Rank::Queen, Suit::Hearts),
                    Card::new(Rank::King, Suit::Hearts),
                ],
            ),
            completed_trick(
                PlayerPosition::West,
                [
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Clubs),
                ],
            ),
        ];
        let round_rem8 = make_round(
            PlayerPosition::North,
            [
                vec![
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Spades),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Eight, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Nine, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Spades),
                    Card::new(Rank::Eight, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Hearts),
                ],
            ],
            hist_qs_played,
            Trick::new(PlayerPosition::North),
            true,
        );
        let mut tracker = super::super::UnseenTracker::new();
        tracker.reset_for_round(&round_rem8);
        let mut mid_scores = ScoreBoard::new();
        mid_scores.set_totals([20, 30, 40, 50]); // match round, NOT bust_relevant
        let ctx_mid = BotContext::new(
            PlayerPosition::North,
            &round_rem8,
            mid_scores,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::SearchLookahead,
        );
        assert_eq!(public_remaining_penalty_points(&ctx_mid), 8);
        assert!(
            !should_use_exact_endgame(&ctx_mid),
            "non-bust match round with rem_pts=8 (> 6) must bypass 6-card Max^n"
        );
        let mut bust_scores = ScoreBoard::new();
        bust_scores.set_totals([60, 88, 92, 75]); // match round, bust_relevant!
        let ctx_bust = BotContext::new(
            PlayerPosition::North,
            &round_rem8,
            bust_scores,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::SearchLookahead,
        );
        assert!(
            should_use_exact_endgame(&ctx_bust),
            "bust-relevant match round with rem_pts=8 (<= 10) must enter 6-card Max^n"
        );
    }

    #[test]
    fn r8_linear_met_ub_parity_speedup_overtime_tt_and_sum_to_one() {
        use rand::Rng;

        // 1. `match_win_prob` sum-to-1 fix on opp_min >= 74 tie boards + 0 monotonicity violations!
        for board in [
            [99u32, 77, 77, 99],
            [77, 77, 77, 99],
            [98, 98, 99, 99],
            [95, 74, 74, 99],
            [88, 88, 97, 99],
            [75, 75, 75, 96],
        ] {
            let sum: f32 = (0..4u8).map(|s| match_win_prob(board, s)).sum();
            assert!(
                (sum - 1.0).abs() < 1e-4,
                "match_win_prob sum-to-1 violation on {board:?}: sum={sum}"
            );
            for seat in 0..4u8 {
                let mut prev = 1.0f32;
                for v in 0..=105u32 {
                    let mut sc = board;
                    sc[seat as usize] = v;
                    let p = match_win_prob(sc, seat);
                    assert!(
                        p <= prev + 1e-5,
                        "monotonicity violation on {board:?} seat={seat} v={v}: p={p} > prev={prev}"
                    );
                    prev = p;
                }
            }
        }

        // 2. Overtime relative-gap TT compression: shifted >=100 scoreboards with takers >= 2
        //    must hash to the EXACT same `full_key`!
        let st_ot1 = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Hearts),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [2, 4, 7, 12], // takers >= 2 -> moon dead!
            known_voids: [0; 4],
        };
        let mut st_ot2 = st_ot1;
        st_ot2.penalties = [5, 7, 10, 15]; // every seat shifted +3!
        let rem_ot = st_ot1.remaining_penalty_points();
        let (sk1, fk1) = hash_bit_state_pair(&st_ot1, true, [98, 98, 98, 98], rem_ot);
        let (sk2, fk2) = hash_bit_state_pair(&st_ot2, true, [98, 98, 98, 98], rem_ot);
        assert_eq!(sk1, sk2);
        assert_eq!(
            fk1, fk2,
            "overtime relative-gap TT compression must coalesce shifted >=100 scoreboards"
        );

        // 3. 4th-seat forced-opponent-capture tightening: North (seat 0) is void on 4th seat
        //    holding only {2♥} with East winning a 13-pt Q♠ trick -> East is forced to take 14 pts!
        let mctx_4th = MatchEvalContext {
            base_scores: [50, 90, 40, 60],
            min_player: 2,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let st_4th_void = BitState {
            hands: [
                cards_to_mask(&[Card::new(Rank::Two, Suit::Hearts)]),
                cards_to_mask(&[Card::new(Rank::Two, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Three, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Four, Suit::Diamonds)]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Ace, Suit::Spades))),
                (2, QUEEN_OF_SPADES_BIT),
                (3, card_to_bit(Card::new(Rank::Two, Suit::Spades))),
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 2,
            trick_winner: 1, // East (base 90) forced to take 13 + 1 = 14 -> 104 >= 100!
            trick_win_rank: 12,
            trick_pts: 13,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [1, 1, 0, 0],
            known_voids: [0; 4],
        };
        let (f_self, f_opp) = fourth_seat_forced_pts(&st_4th_void, st_4th_void.legal_mask(0), 14);
        assert_eq!(f_self, 0);
        assert_eq!(f_opp, Some((1, 14)));
        // Since East busts to 105 and South is at 40 < North's 51, North MUST lose the match (0 bp)!
        let ub_4th = compute_upper_bound(&st_4th_void, 0, st_4th_void.legal_mask(0), 14, &mctx_4th);
        assert_eq!(
            ub_4th, -2,
            "forced opponent bust handing South the match must tighten North's UB to 0 bp - 2"
        );

        // 4. Unpruned reference solver under LinearMet for exact UB parity verification
        fn solve_maxn_unpruned_lin(
            state: &BitState,
            mctx: &MatchEvalContext,
            lin: &LinearMet,
        ) -> [u8; 4] {
            let to_play = state.to_play();
            if state.hands[to_play as usize] == 0 || state.remaining_penalty_points() == 0 {
                return state.penalties;
            }
            let legal = state.legal_mask(to_play);
            let pruned = prune_equivalent_mask(legal, state);
            let mut moves = [0u8; 13];
            let n = order_endgame_moves(state, to_play, pruned, NO_MOVE, NO_MOVE, mctx, &mut moves);
            let mut best_raw = [0u8; 4];
            let mut best_u = i32::MIN;
            for &b in &moves[..n] {
                let (next, _) = state.play_card(to_play, b);
                let raw = solve_maxn_unpruned_lin(&next, mctx, lin);
                let u = lin.utility_for_seat(apply_moon_scoring(raw), to_play, mctx);
                if u > best_u {
                    best_u = u;
                    best_raw = raw;
                }
            }
            best_raw
        }

        // Verify `solve_maxn(with_ub) == solve_maxn(without_ub)` across 120 randomized non-bust
        // AND bust match-round 2- and 3-card games!
        let mut rng = SmallRng::seed_from_u64(0x5238_C0DE_2026_0001);
        let mut deck: [u8; 52] = std::array::from_fn(|i| i as u8);
        let boards: [[u32; 4]; 8] = [
            [15, 25, 35, 45], // non-bust
            [20, 40, 55, 65], // non-bust
            [10, 10, 60, 70], // non-bust
            [30, 32, 35, 38], // non-bust tight
            [60, 88, 98, 75], // bust
            [90, 90, 98, 99], // bust + overtime tie
            [80, 82, 99, 90], // bust
            [50, 99, 99, 99], // bust multi-tie
        ];
        let mut lin_checked = 0usize;
        let mut exact_checked = 0usize;
        for trial in 0..120usize {
            for i in (1..52).rev() {
                let j = rng.gen_range(0..=i);
                deck.swap(i, j);
            }
            let cards_per_seat = if trial % 2 == 0 { 2usize } else { 3usize };
            let mut hands = [0u64; 4];
            for s in 0..4 {
                for &b in &deck[s * cards_per_seat..(s + 1) * cards_per_seat] {
                    hands[s] |= 1u64 << b;
                }
            }
            let leader = (trial % 4) as u8;
            let penalties = match trial % 3 {
                0 => [2, 1, 0, 0],
                1 => [4, 0, 3, 1],
                _ => [0, 0, 0, 0],
            };
            let state = BitState {
                hands,
                trick_cards: [(0, 0); 4],
                trick_len: 0,
                trick_leader: leader,
                trick_lead_suit: 0,
                trick_winner: leader,
                trick_win_rank: 0,
                trick_pts: 0,
                hearts_broken: true,
                is_first_trick: false,
                penalties,
                known_voids: [0; 4],
            };
            let base_scores = boards[trial % boards.len()];
            let max_s = base_scores.iter().copied().max().unwrap();
            let min_s = base_scores.iter().copied().min().unwrap();
            let min_idx = base_scores.iter().position(|&v| v == min_s).unwrap() as u8;
            let min_cnt = base_scores.iter().filter(|&&v| v == min_s).count();
            let mctx = MatchEvalContext {
                base_scores,
                min_player: min_idx,
                has_strict_leader: min_cnt == 1,
                bust_relevant: max_s.saturating_add(26) >= 100,
                moon_threat_opponent: None,
                self_moon_seat: None,
                root_seat: leader,
                qs_known_holder: None,
            };
            let rem_pts = state.remaining_penalty_points();
            let lin_met = LinearMet::try_build(&mctx, state.penalties, rem_pts);
            ENDGAME_TT.with(|cell| {
                let mut tt = cell.borrow_mut();
                tt.begin_search();
                let mut sctx = WorldSolverCtx {
                    mctx,
                    lin_met,
                    deadline: None,
                    cancel: None,
                    nodes: 0,
                    node_cap: 500_000,
                    tt_hits: 0,
                    killers: [[NO_MOVE; 4]; 40],
                };
                let got_raw = solve_maxn(&state, &mut sctx, &mut tt, 0).expect("solves");
                if let Some(ref lin) = lin_met {
                    let ref_raw = solve_maxn_unpruned_lin(&state, &mctx, lin);
                    let got_u = lin.utility_for_seat(apply_moon_scoring(got_raw), leader, &mctx);
                    let ref_u = lin.utility_for_seat(apply_moon_scoring(ref_raw), leader, &mctx);
                    assert_eq!(
                        got_u, ref_u,
                        "LinearMet UB parity mismatch on trial {trial}: got={got_raw:?} ({got_u}) vs ref={ref_raw:?} ({ref_u})"
                    );
                    lin_checked += 1;
                } else {
                    let ref_raw = solve_maxn_unpruned(&state, &mctx);
                    let got_u = utility_for_seat(apply_moon_scoring(got_raw), leader, &mctx);
                    let ref_u = utility_for_seat(apply_moon_scoring(ref_raw), leader, &mctx);
                    assert_eq!(
                        got_u, ref_u,
                        "Non-linear exact UB parity mismatch on trial {trial}: got={got_raw:?} ({got_u}) vs ref={ref_raw:?} ({ref_u})"
                    );
                    exact_checked += 1;
                }
            });
        }
        assert!(lin_checked >= 40 && exact_checked >= 40);

        // 5. Verify LinearMet node reduction + close agreement with full non-linear Max^n
        //    on 5-card non-bust match-round states!
        let mut nodes_lin = 0usize;
        let mut nodes_exact = 0usize;
        let mctx_nb = MatchEvalContext {
            base_scores: [20, 35, 50, 40],
            min_player: 0,
            has_strict_leader: true,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        for trial in 0..8usize {
            for i in (1..52).rev() {
                let j = rng.gen_range(0..=i);
                deck.swap(i, j);
            }
            let mut hands = [0u64; 4];
            for s in 0..4 {
                for &b in &deck[s * 5..(s + 1) * 5] {
                    hands[s] |= 1u64 << b;
                }
            }
            let state = BitState {
                hands,
                trick_cards: [(0, 0); 4],
                trick_len: 0,
                trick_leader: 0,
                trick_lead_suit: 0,
                trick_winner: 0,
                trick_win_rank: 0,
                trick_pts: 0,
                hearts_broken: true,
                is_first_trick: false,
                penalties: [2, 1, 0, 0],
                known_voids: [0; 4],
            };
            let lin =
                LinearMet::try_build(&mctx_nb, state.penalties, state.remaining_penalty_points())
                    .expect("non-bust must build LinearMet");
            ENDGAME_TT.with(|cell| {
                let mut tt = cell.borrow_mut();
                tt.begin_search();
                let mut sctx_l = WorldSolverCtx {
                    mctx: mctx_nb,
                    lin_met: Some(lin),
                    deadline: None,
                    cancel: None,
                    nodes: 0,
                    node_cap: 500_000,
                    tt_hits: 0,
                    killers: [[NO_MOVE; 4]; 40],
                };
                let _ = solve_maxn(&state, &mut sctx_l, &mut tt, 0).expect("lin solves");
                nodes_lin += sctx_l.nodes;

                tt.begin_search();
                let mut sctx_e = WorldSolverCtx {
                    mctx: mctx_nb,
                    lin_met: None,
                    deadline: None,
                    cancel: None,
                    nodes: 0,
                    node_cap: 500_000,
                    tt_hits: 0,
                    killers: [[NO_MOVE; 4]; 40],
                };
                let _ = solve_maxn(&state, &mut sctx_e, &mut tt, 0).expect("exact solves");
                nodes_exact += sctx_e.nodes;
            });
            let _ = trial;
        }
        assert!(
            nodes_lin * 2 <= nodes_exact,
            "LinearMet with moon_dead TT + O(1) UB must slash 5-card match-round node count ({nodes_lin} vs {nodes_exact})"
        );
    }

    #[test]
    fn r9_linear_met_moon_possible_2k_soundness_and_speedup() {
        use rand::Rng;

        fn solve_maxn_unpruned_lin_r9(
            state: &BitState,
            mctx: &MatchEvalContext,
            lin: &LinearMet,
        ) -> [u8; 4] {
            let to_play = state.to_play();
            if state.hands[to_play as usize] == 0 || state.remaining_penalty_points() == 0 {
                return state.penalties;
            }
            let legal = state.legal_mask(to_play);
            let pruned = prune_equivalent_mask(legal, state);
            let mut moves = [0u8; 13];
            let n = order_endgame_moves(state, to_play, pruned, NO_MOVE, NO_MOVE, mctx, &mut moves);
            let mut best_raw = [0u8; 4];
            let mut best_u = i32::MIN;
            for &b in &moves[..n] {
                let (next, _) = state.play_card(to_play, b);
                let raw = solve_maxn_unpruned_lin_r9(&next, mctx, lin);
                let u = lin.utility_for_seat(apply_moon_scoring(raw), to_play, mctx);
                if u > best_u {
                    best_u = u;
                    best_raw = raw;
                }
            }
            best_raw
        }

        // 1. Verify LinearMet stays active when max(base+pen)+rem < 100 even when
        //    root_moon_possible == true AND max(base)+26 >= 100, and evaluates exact MET on moons!
        let mctx_moon_bust = MatchEvalContext {
            base_scores: [65, 78, 82, 74], // max(base) + 26 = 108 >= 100
            min_player: 0,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let lin_mb = LinearMet::try_build(&mctx_moon_bust, [15, 0, 0, 0], 11)
            .expect("non-bust LinearMet must stay active when max(base+pen)+rem=93 < 100");
        for shooter in 0..4usize {
            let mut moon_eff = [26u8; 4];
            moon_eff[shooter] = 0;
            for seat in 0..4u8 {
                assert_eq!(
                    lin_mb.utility_for_seat(moon_eff, seat, &mctx_moon_bust),
                    utility_for_seat(moon_eff, seat, &mctx_moon_bust),
                    "LinearMet must match exact MET on moon outcome (shooter={shooter}, seat={seat})"
                );
            }
        }

        // 2. 2,000-trial randomized soundness test: `solve_maxn(with_ub) == solve_maxn(without_ub)`
        //    under LinearMet on BOTH `takers <= 1` (moon-possible with `max(base)+26 >= 100`!)
        //    AND `takers >= 2` (moon-dead `z.moon_dead` TT compression + O(1) linear UB).
        let mut rng = SmallRng::seed_from_u64(0x9001_BEEF_CAFE_2026);
        let mut deck: [u8; 52] = std::array::from_fn(|i| i as u8);
        let boards: [[u32; 4]; 6] = [
            [65, 78, 82, 74], // max+26 = 108 >= 100 (moon bust!)
            [70, 75, 80, 72], // max+26 = 106 >= 100 (moon bust!)
            [60, 74, 76, 77], // max+26 = 103 >= 100 (moon bust!)
            [40, 55, 65, 70], // non-bust
            [20, 35, 45, 50], // non-bust
            [50, 74, 74, 60], // tied 74 + 26 = 100 (moon overtime!)
        ];
        let mut moon_possible_trials = 0usize;
        let mut moon_dead_trials = 0usize;
        let mut moon_outcomes_seen = 0usize;

        for trial in 0..2_000usize {
            for i in (1..52).rev() {
                let j = rng.gen_range(0..=i);
                deck.swap(i, j);
            }
            let cards_per_seat = if trial % 4 == 0 { 3usize } else { 2usize };
            let mut hands = [0u64; 4];
            for s in 0..4 {
                for &b in &deck[s * cards_per_seat..(s + 1) * cards_per_seat] {
                    hands[s] |= 1u64 << b;
                }
            }
            let leader = (trial % 4) as u8;
            let mut state = BitState {
                hands,
                trick_cards: [(0, 0); 4],
                trick_len: 0,
                trick_leader: leader,
                trick_lead_suit: 0,
                trick_winner: leader,
                trick_win_rank: 0,
                trick_pts: 0,
                hearts_broken: true,
                is_first_trick: false,
                penalties: [0; 4],
                known_voids: [0; 4],
            };
            let rem_pts = state.remaining_penalty_points();
            if rem_pts == 0 {
                continue;
            }
            let make_moon_possible = trial % 2 == 0;
            if make_moon_possible {
                let sole = (trial / 2) % 4;
                let need = 26u8.saturating_sub(rem_pts);
                state.penalties[sole] = need;
            } else {
                let p0 = rng.gen_range(1..=4u8);
                let p1 = rng.gen_range(1..=4u8);
                state.penalties[0] = p0;
                state.penalties[1] = p1;
            }
            // Optionally advance 0..=3 plays mid-trick so forced 4th-seat bounds are also fuzzed!
            let advance = (trial / 6) % 4;
            for _ in 0..advance {
                let tp = state.to_play();
                let l = state.legal_mask(tp);
                if l == 0 {
                    break;
                }
                let bit = lowest_bit(l);
                state = state.play_card(tp, bit).0;
            }
            let rem_now = state.remaining_penalty_points();
            if rem_now == 0 || state.hands[state.to_play() as usize] == 0 {
                continue;
            }

            let mut base_scores = boards[trial % boards.len()];
            // Clamp base_scores so max(base + pen) + rem < 100 (LinearMet guaranteed active!)
            for i in 0..4 {
                let ceiling = 99u32.saturating_sub(state.penalties[i] as u32 + rem_now as u32);
                if base_scores[i] > ceiling {
                    base_scores[i] = ceiling;
                }
            }
            let max_s = base_scores.iter().copied().max().unwrap();
            let min_s = base_scores.iter().copied().min().unwrap();
            let min_idx = base_scores.iter().position(|&v| v == min_s).unwrap() as u8;
            let min_cnt = base_scores.iter().filter(|&&v| v == min_s).count();
            let mctx = MatchEvalContext {
                base_scores,
                min_player: min_idx,
                has_strict_leader: min_cnt == 1,
                bust_relevant: max_s.saturating_add(26) >= 100,
                moon_threat_opponent: None,
                self_moon_seat: None,
                root_seat: state.to_play(),
                qs_known_holder: None,
            };
            let lin = LinearMet::try_build(&mctx, state.penalties, rem_now)
                .expect("clamped non-bust state must build LinearMet");

            let is_mp = state.penalties.iter().enumerate().any(|(i, &p)| {
                state
                    .penalties
                    .iter()
                    .enumerate()
                    .all(|(j, &q)| j == i || q == 0)
                    && p.saturating_add(rem_now) >= 26
            });
            if is_mp {
                moon_possible_trials += 1;
            } else {
                moon_dead_trials += 1;
            }

            let tp = state.to_play();
            ENDGAME_TT.with(|cell| {
                let mut tt = cell.borrow_mut();
                tt.begin_search();
                let mut sctx = WorldSolverCtx {
                    mctx,
                    lin_met: Some(lin),
                    deadline: None,
                    cancel: None,
                    nodes: 0,
                    node_cap: 500_000,
                    tt_hits: 0,
                    killers: [[NO_MOVE; 4]; 40],
                };
                let got_raw = solve_maxn(&state, &mut sctx, &mut tt, 0).expect("solves");
                let ref_raw = solve_maxn_unpruned_lin_r9(&state, &mctx, &lin);
                let got_eff = apply_moon_scoring(got_raw);
                let ref_eff = apply_moon_scoring(ref_raw);
                if got_eff.contains(&26) || ref_eff.contains(&26) {
                    moon_outcomes_seen += 1;
                }
                let got_u = lin.utility_for_seat(got_eff, tp, &mctx);
                let ref_u = lin.utility_for_seat(ref_eff, tp, &mctx);
                assert_eq!(
                    got_u, ref_u,
                    "LinearMet R9 parity mismatch on trial {trial} (mp={is_mp}, pen={:?}, rem={rem_now}, base={base_scores:?}): got={got_raw:?} ({got_u}) vs ref={ref_raw:?} ({ref_u})",
                    state.penalties
                );
            });
        }
        assert!(
            moon_possible_trials >= 500 && moon_dead_trials >= 500,
            "expected >=500 moon-possible ({moon_possible_trials}) and >=500 moon-dead ({moon_dead_trials}) trials"
        );
        assert!(
            moon_outcomes_seen >= 20,
            "expected actual moon leaves to be exercised (saw {moon_outcomes_seen})"
        );
    }

    #[test]
    fn r9_sound_moon_aware_ub_600_random_round1_and_match_parity() {
        use rand::Rng;

        // Exact UB + TT soundness verifier matching `solve_maxn`'s exact UB & TT logic
        // (including `compute_moon_upper_bound`, `compute_linear_upper_bound`, `compute_upper_bound`,
        // `hash_bit_state_pair`, and `EndgameTT` exact hits), while holding move order fixed to
        // `order_endgame_moves(..., NO_MOVE, NO_MOVE)` so 4-player Max^n tie-breaking between
        // indifferent opponent moves cannot mask or false-alarm any UB/TT discrepancy.
        fn solve_maxn_ub_tt_verified(
            state: &BitState,
            mctx: &MatchEvalContext,
            lin_met: Option<&LinearMet>,
            tt: &mut EndgameTT,
        ) -> [u8; 4] {
            let to_play = state.to_play();
            if state.hands[to_play as usize] == 0 {
                return state.penalties;
            }
            let rem_pts = state.remaining_penalty_points();
            if rem_pts == 0 {
                return state.penalties;
            }
            if let Some(final_pen) = try_resolve_last_trick(state) {
                return final_pen;
            }
            let exact_penalties = mctx.is_match_round() && lin_met.is_none();
            let (struct_key, full_key) =
                hash_bit_state_pair(state, exact_penalties, mctx.base_scores, rem_pts);
            if let TTProbe::Exact(rem) = tt.probe(struct_key, full_key) {
                return [
                    state.penalties[0].saturating_add(rem[0]),
                    state.penalties[1].saturating_add(rem[1]),
                    state.penalties[2].saturating_add(rem[2]),
                    state.penalties[3].saturating_add(rem[3]),
                ];
            }
            let legal = state.legal_mask(to_play);
            if legal == 0 {
                return state.penalties;
            }
            let depth_left = state.all_hands_mask().count_ones() as u8;
            let pruned = prune_equivalent_mask(legal, state);
            if pruned.count_ones() == 1 {
                let b = lowest_bit(pruned);
                let raw =
                    solve_maxn_ub_tt_verified(&state.play_card(to_play, b).0, mctx, lin_met, tt);
                let rem = [
                    raw[0].saturating_sub(state.penalties[0]),
                    raw[1].saturating_sub(state.penalties[1]),
                    raw[2].saturating_sub(state.penalties[2]),
                    raw[3].saturating_sub(state.penalties[3]),
                ];
                tt.store(struct_key, full_key, rem, b, depth_left);
                return raw;
            }
            let moon_possible = state.penalties.iter().enumerate().any(|(i, &p)| {
                state
                    .penalties
                    .iter()
                    .enumerate()
                    .all(|(j, &q)| j == i || q == 0)
                    && p.saturating_add(rem_pts) >= 26
            });
            let moon_ub = if moon_possible {
                compute_moon_upper_bound(state, to_play, legal, rem_pts, mctx)
            } else {
                i32::MIN
            };
            let full_ub = if let Some(lin) = lin_met {
                compute_linear_upper_bound(state, to_play, legal, rem_pts, lin).max(moon_ub)
            } else {
                compute_upper_bound(state, to_play, legal, rem_pts, mctx).max(moon_ub)
            };
            let mut moves = [0u8; 13];
            let n = order_endgame_moves(state, to_play, pruned, NO_MOVE, NO_MOVE, mctx, &mut moves);
            let mut best_raw = [0u8; 4];
            let mut best_u = i32::MIN;
            let mut best_move = moves[0];
            for (mi, &b) in moves[..n].iter().enumerate() {
                let raw =
                    solve_maxn_ub_tt_verified(&state.play_card(to_play, b).0, mctx, lin_met, tt);
                let eff = apply_moon_scoring(raw);
                let u = if let Some(lin) = lin_met {
                    lin.utility_for_seat(eff, to_play, mctx)
                } else {
                    utility_for_seat(eff, to_play, mctx)
                };
                assert!(
                    u <= full_ub,
                    "UNSOUND moon-aware UB! u={u} > full_ub={full_ub} (moon_possible={moon_possible}, moon_ub={moon_ub}, pen={:?}, rem={rem_pts}, raw={raw:?})",
                    state.penalties
                );
                if u > best_u {
                    best_u = u;
                    best_raw = raw;
                    best_move = b;
                    if mi + 1 < n && best_u >= full_ub {
                        break;
                    }
                }
            }
            let rem = [
                best_raw[0].saturating_sub(state.penalties[0]),
                best_raw[1].saturating_sub(state.penalties[1]),
                best_raw[2].saturating_sub(state.penalties[2]),
                best_raw[3].saturating_sub(state.penalties[3]),
            ];
            tt.store(struct_key, full_key, rem, best_move, depth_left);
            best_raw
        }

        fn ref_lin_unpruned(s: &BitState, m: &MatchEvalContext, l: &LinearMet) -> [u8; 4] {
            let tp = s.to_play();
            if s.hands[tp as usize] == 0 || s.remaining_penalty_points() == 0 {
                return s.penalties;
            }
            let legal = prune_equivalent_mask(s.legal_mask(tp), s);
            let mut moves = [0u8; 13];
            let n = order_endgame_moves(s, tp, legal, NO_MOVE, NO_MOVE, m, &mut moves);
            let mut best_r = [0u8; 4];
            let mut best_u = i32::MIN;
            for &b in &moves[..n] {
                let r = ref_lin_unpruned(&s.play_card(tp, b).0, m, l);
                let u = l.utility_for_seat(apply_moon_scoring(r), tp, m);
                if u > best_u {
                    best_u = u;
                    best_r = r;
                }
            }
            best_r
        }

        let mut rng = SmallRng::seed_from_u64(0xD00D_F00D_2026_0909);
        let mut deck: [u8; 52] = std::array::from_fn(|i| i as u8);
        let match_boards: [[u32; 4]; 6] = [
            [0, 0, 0, 0],     // Round 1
            [0, 0, 0, 0],     // Round 1
            [0, 0, 0, 0],     // Round 1
            [65, 78, 82, 74], // LinearMet + moon-bust
            [80, 92, 95, 88], // Exact non-linear bust match round
            [90, 90, 98, 99], // Exact non-linear overtime tie match round
        ];

        let mut r1_checked = 0usize;
        let mut lin_checked = 0usize;
        let mut exact_checked = 0usize;
        let mut moons_reached = 0usize;

        for trial in 0..800usize {
            for i in (1..52).rev() {
                let j = rng.gen_range(0..=i);
                deck.swap(i, j);
            }
            let cards_per_seat = if trial % 5 == 0 { 3usize } else { 2usize };
            let mut hands = [0u64; 4];
            for s in 0..4 {
                for &b in &deck[s * cards_per_seat..(s + 1) * cards_per_seat] {
                    hands[s] |= 1u64 << b;
                }
            }
            let leader = (trial % 4) as u8;
            let mut state = BitState {
                hands,
                trick_cards: [(0, 0); 4],
                trick_len: 0,
                trick_leader: leader,
                trick_lead_suit: 0,
                trick_winner: leader,
                trick_win_rank: 0,
                trick_pts: 0,
                hearts_broken: true,
                is_first_trick: false,
                penalties: [0; 4],
                known_voids: [0; 4],
            };
            let rem0 = state.remaining_penalty_points();
            if rem0 == 0 {
                continue;
            }
            // Force moon_possible at root (sole taker has 26 - rem0, so taking all remaining pts shoots!)
            let sole = (trial / 3) % 4;
            state.penalties[sole] = 26u8.saturating_sub(rem0);

            // Advance 0..=3 plays mid-trick to test forced 4th-seat captures and mid-trick pruning
            let advance = trial % 4;
            for _ in 0..advance {
                let tp = state.to_play();
                let l = state.legal_mask(tp);
                if l == 0 {
                    break;
                }
                state = state.play_card(tp, lowest_bit(l)).0;
            }
            let rem_now = state.remaining_penalty_points();
            if rem_now == 0 || state.hands[state.to_play() as usize] == 0 {
                continue;
            }
            let base_scores = match_boards[trial % match_boards.len()];
            let max_s = base_scores.iter().copied().max().unwrap();
            let min_s = base_scores.iter().copied().min().unwrap();
            let min_idx = base_scores.iter().position(|&v| v == min_s).unwrap() as u8;
            let min_cnt = base_scores.iter().filter(|&&v| v == min_s).count();
            let mctx = MatchEvalContext {
                base_scores,
                min_player: min_idx,
                has_strict_leader: min_cnt == 1,
                bust_relevant: max_s.saturating_add(26) >= 100,
                moon_threat_opponent: None,
                self_moon_seat: None,
                root_seat: state.to_play(),
                qs_known_holder: None,
            };
            let lin_met = LinearMet::try_build(&mctx, state.penalties, rem_now);

            ENDGAME_TT.with(|cell| {
                let mut tt = cell.borrow_mut();
                tt.begin_search();
                // 1. Exact bit-for-bit UB + TT parity with fixed move order
                let got_raw = solve_maxn_ub_tt_verified(&state, &mctx, lin_met.as_ref(), &mut tt);
                let got_eff = apply_moon_scoring(got_raw);
                if got_eff.contains(&26) {
                    moons_reached += 1;
                }
                if let Some(ref lin) = lin_met {
                    let ref_raw = ref_lin_unpruned(&state, &mctx, lin);
                    assert_eq!(
                        got_raw, ref_raw,
                        "moon-UB LinearMet bit-for-bit mismatch on trial {trial}"
                    );
                    lin_checked += 1;
                } else {
                    let ref_raw = solve_maxn_unpruned(&state, &mctx);
                    assert_eq!(
                        got_raw, ref_raw,
                        "moon-UB exact bit-for-bit mismatch on trial {trial}"
                    );
                    if mctx.is_match_round() {
                        exact_checked += 1;
                    } else {
                        r1_checked += 1;
                    }
                }

                // 2. Also exercise full production `solve_maxn` (with killers + PV hints + lazy UB)
                tt.begin_search();
                let mut sctx = WorldSolverCtx {
                    mctx,
                    lin_met,
                    deadline: None,
                    cancel: None,
                    nodes: 0,
                    node_cap: 500_000,
                    tt_hits: 0,
                    killers: [[NO_MOVE; 4]; 40],
                };
                let prod_raw = solve_maxn(&state, &mut sctx, &mut tt, 0).expect("prod solves");
                let prod_sum: u32 = prod_raw.iter().map(|&p| p as u32).sum();
                let exp_sum: u32 =
                    state.penalties.iter().map(|&p| p as u32).sum::<u32>() + rem_now as u32;
                assert!(
                    prod_sum <= exp_sum,
                    "prod solve_maxn returned impossible penalty sum on trial {trial}"
                );
            });
        }
        assert!(
            r1_checked >= 250 && (lin_checked + exact_checked) >= 250,
            "expected >=250 Round-1 ({r1_checked}) and >=250 Match ({lin_checked}+{exact_checked}) moon-UB trials"
        );
        assert!(
            moons_reached >= 10,
            "expected real moon leaves ({moons_reached})"
        );
    }

    #[test]
    fn r9_live_salvage_with_budget_adaptive_node_cap_and_4th_seat_qs_ordering() {
        // 1. P3: 4th-seat clean trick Q♠ under K♠/A♠ must be ordered FIRST!
        let mctx_r1 = MatchEvalContext {
            base_scores: [0, 0, 0, 0],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 3,
            qs_known_holder: None,
        };
        let st_qs_under_ks = BitState {
            hands: [
                cards_to_mask(&[Card::new(Rank::Two, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Three, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Four, Suit::Clubs)]),
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Jack, Suit::Spades),
                    Card::new(Rank::Two, Suit::Spades),
                ]),
            ],
            trick_cards: [
                (0, card_to_bit(Card::new(Rank::King, Suit::Spades))),
                (1, card_to_bit(Card::new(Rank::Four, Suit::Spades))),
                (2, card_to_bit(Card::new(Rank::Five, Suit::Spades))),
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 0,
            trick_lead_suit: 2, // Spades
            trick_winner: 0,
            trick_win_rank: 11, // K♠
            trick_pts: 0,       // clean trick!
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 0, 0, 0],
            known_voids: [0; 4],
        };
        let mut moves = [0u8; 13];
        let n = order_endgame_moves(
            &st_qs_under_ks,
            3,
            st_qs_under_ks.legal_mask(3),
            NO_MOVE,
            NO_MOVE,
            &mctx_r1,
            &mut moves,
        );
        assert_eq!(n, 3);
        assert_eq!(
            moves[0],
            QUEEN_OF_SPADES_BIT,
            "4th-seat clean trick Q♠ under K♠ must be ordered FIRST, got {:?}",
            &moves[..n]
        );

        // When Q♠ would WIN the clean 4th-seat trick (win_rank == 9 = J♠), Q♠ must NOT be first!
        let mut st_qs_wins = st_qs_under_ks;
        st_qs_wins.trick_win_rank = 9; // J♠
        let n2 = order_endgame_moves(
            &st_qs_wins,
            3,
            st_qs_wins.legal_mask(3),
            NO_MOVE,
            NO_MOVE,
            &mctx_r1,
            &mut moves,
        );
        assert_eq!(n2, 3);
        assert_eq!(
            moves[n2 - 1],
            QUEEN_OF_SPADES_BIT,
            "4th-seat clean trick Q♠ overtaking J♠ must stay demoted to last, got {:?}",
            &moves[..n2]
        );

        // 2. Adaptive LIVE `live_world_node_cap` behavior:
        // Ahead of schedule -> full base_cap
        assert_eq!(
            live_world_node_cap(60_000, 32, 2, 100_000, 10_000, 1_000),
            60_000
        );
        // Past 50% with worlds_solved < 8 -> tightens to 8_000
        assert_eq!(
            live_world_node_cap(60_000, 32, 3, 100_000, 55_000, 30_000),
            8_000
        );
        // Past 50% with worlds_solved == 10 (< min_needed=16 on 64-world) -> tightens to <= 15_000
        assert!(live_world_node_cap(40_000, 64, 10, 100_000, 55_000, 20_000) <= 15_000);
        // Once min_needed reached -> restores full base_cap
        assert_eq!(
            live_world_node_cap(60_000, 32, 8, 100_000, 80_000, 80_000),
            60_000
        );

        // 3. `solve_pimc_with_budget` honors expired soft_deadline and runs cleanly when given budget
        let _env_lock = crate::cli::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        struct LiveBudgetEnvGuard {
            det: Option<std::ffi::OsString>,
            search_ms: Option<std::ffi::OsString>,
            hard_cap_ms: Option<std::ffi::OsString>,
        }
        impl LiveBudgetEnvGuard {
            fn new() -> Self {
                let guard = Self {
                    det: std::env::var_os("MDH_HARD_DETERMINISTIC"),
                    search_ms: std::env::var_os("MDH_SEARCH_TIME_MS"),
                    hard_cap_ms: std::env::var_os("MDH_HARD_TIME_CAP_MS"),
                };
                unsafe {
                    std::env::remove_var("MDH_HARD_DETERMINISTIC");
                    std::env::remove_var("MDH_SEARCH_TIME_MS");
                    // Avoid FutureHard's 40ms default cap starving unoptimized debug CI builds.
                    std::env::set_var("MDH_HARD_TIME_CAP_MS", "5000");
                }
                guard
            }
        }
        impl Drop for LiveBudgetEnvGuard {
            fn drop(&mut self) {
                let restore = |k: &str, v: &Option<std::ffi::OsString>| unsafe {
                    if let Some(val) = v {
                        std::env::set_var(k, val);
                    } else {
                        std::env::remove_var(k);
                    }
                };
                restore("MDH_HARD_DETERMINISTIC", &self.det);
                restore("MDH_SEARCH_TIME_MS", &self.search_ms);
                restore("MDH_HARD_TIME_CAP_MS", &self.hard_cap_ms);
            }
        }
        let _live_env = LiveBudgetEnvGuard::new();

        let deck = hearts_core::model::deck::Deck::shuffled_with_seed(19_911);
        let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        for _ in 0..(8 * 4) {
            let tp = round
                .current_trick()
                .plays()
                .last()
                .map(|p| p.position.next())
                .unwrap_or_else(|| round.current_trick().leader());
            let legal = round.legal_cards(tp);
            round.play_card(tp, legal[0]).unwrap();
        }
        let seat = round.current_trick().leader();
        let legal = round.legal_cards(seat);
        let mut tracker = super::super::UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::FutureHard,
        );
        // Already-expired soft_deadline -> immediate None (never accepts 0-world solve)
        let expired_soft = Instant::now() - std::time::Duration::from_millis(1);
        let generous_hard = DecisionLimit {
            deadline: Some(Instant::now() + std::time::Duration::from_millis(3_000)),
            cancel: None,
        };
        assert!(
            EndgameSolver::solve_pimc_with_budget(
                &legal,
                &ctx,
                Some(expired_soft),
                Some(&generous_hard)
            )
            .is_none()
        );
        // Generous soft & hard budget -> succeeds and solves >= min_accepted_endgame_worlds
        let ok_soft = Instant::now() + std::time::Duration::from_millis(2_000);
        let res = EndgameSolver::solve_pimc_with_budget(
            &legal,
            &ctx,
            Some(ok_soft),
            Some(&generous_hard),
        )
        .expect("endgame with generous soft/hard budget must solve");
        assert!(legal.contains(&res.best_move));
        assert!(
            res.worlds_solved >= 8,
            "accepted endgame solve must have >= 8 worlds, got {}",
            res.worlds_solved
        );
    }

    #[test]
    fn r10_live_salvage_exactness_floor_world0_cap_and_linear_met_clamp_soundness() {
        use rand::Rng;

        // 1. LIVE salvage exactness floor (P1-2):
        // Fewer than 4 exact worlds -> NEVER enter salvage (0 extra target, fall back to SO-ISMCTS).
        assert_eq!(live_salvage_extra_target(5, 24, 4, 2), 0);
        assert_eq!(live_salvage_extra_target(5, 32, 4, 3), 0);
        assert_eq!(live_salvage_extra_target(6, 32, 6, 3), 0);
        assert!(!accept_live_salvage(24, 8, 2, 4));
        assert!(!accept_live_salvage(24, 16, 2, 12)); // 12.5% exact must NEVER pass!
        assert!(!accept_live_salvage(24, 16, 4, 12)); // 3:1 rollout dilution must NEVER pass!

        // 4 exact worlds out of 4 solved (world_count=24/32, min_needed=8):
        // salvage caps at 4 extra rollouts -> 8 total, 4 exact (50% exact, 2:1 exact vote weight).
        assert_eq!(live_salvage_extra_target(5, 24, 4, 4), 4);
        assert_eq!(live_salvage_extra_target(6, 32, 4, 4), 4);
        assert!(accept_live_salvage(24, 8, 4, 4));
        assert!(!accept_live_salvage(24, 8, 4, 0)); // 0 salvage worlds never accepted

        // 5 solved (4 exact + 1 node-cap rollout), min_needed=8:
        // ratio_budget = 2*4 - 5 = 3, needed = 8 - 5 = 3 -> 3 extra -> 8 total, 4 exact (50%).
        assert_eq!(live_salvage_extra_target(5, 24, 5, 4), 3);
        assert!(accept_live_salvage(24, 8, 4, 3));

        // 6 solved (4 exact + 2 rollouts), world_count=64 (min_needed=16):
        // ratio_budget = 2*4 - 6 = 2 -> cannot even reach 8 with 4 salvage, or 16 -> rejected!
        assert_eq!(live_salvage_extra_target(5, 64, 6, 4), 2);
        assert!(!accept_live_salvage(64, 8, 4, 2)); // 8 < min_needed(16) and salvaged(2) < 4

        // 6 exact out of 6 solved on world_count=64 (min_needed=16):
        // capped at exact_worlds_solved (6) -> 12 total (50% exact), accepted since salvaged>=4 && worlds>=8.
        assert_eq!(live_salvage_extra_target(5, 64, 6, 6), 6);
        assert!(accept_live_salvage(64, 12, 6, 6));

        // 2. World-0 starvation protection (P2 Perf):
        // World 0 gets a conservative initial node cap (<= base_cap/2, floor 15k)
        assert_eq!(live_world_node_cap(60_000, 32, 0, 100_000, 0, 0), 30_000);
        assert_eq!(live_world_node_cap(40_000, 64, 0, 100_000, 0, 0), 20_000);
        assert_eq!(live_world_node_cap(25_000, 24, 0, 40_000, 0, 0), 15_000);
        // World 0 also gets a bounded wall-clock slice (2 / min_needed of remaining budget):
        // On 40ms with min_needed=8 -> 10ms (25% of budget), so World 0 cannot starve Worlds 1..7!
        assert_eq!(live_world_deadline_slice_us(24, 0, 40_000), Some(10_000));
        assert_eq!(live_world_deadline_slice_us(64, 0, 150_000), Some(18_750));
        // Once min_needed reached -> no per-world slice cap (None)
        assert_eq!(live_world_deadline_slice_us(24, 8, 40_000), None);
        assert_eq!(live_world_deadline_slice_us(24, 7, 40_000), None);

        // 3. LinearMet non-moon clamp (<= 10_000 - 2 * eff[s]) + exhaustive UB soundness:
        let lopsided_boards: [[u32; 4]; 5] = [
            [0, 50, 70, 70],
            [0, 60, 70, 70],
            [5, 65, 70, 72],
            [10, 68, 70, 72],
            [20, 45, 60, 70],
        ];
        let mut clamp_triggered = 0usize;
        let mut rng = SmallRng::seed_from_u64(0x1010_5AFE_C1A4_0001);
        for &base_scores in &lopsided_boards {
            let mctx = MatchEvalContext {
                base_scores,
                min_player: 0,
                has_strict_leader: true,
                bust_relevant: false,
                moon_threat_opponent: None,
                self_moon_seat: None,
                root_seat: 0,
                qs_known_holder: None,
            };
            let root_pen = [0u8; 4];
            let root_rem = 26u8;
            let Some(lin) = LinearMet::try_build(&mctx, root_pen, root_rem) else {
                continue;
            };
            // Check every non-moon distribution of `root_rem` points across 4 seats!
            for p0 in 0..=25u8 {
                for p1 in 0..=(26 - p0).min(25) {
                    for p2 in 0..=(26 - p0 - p1).min(25) {
                        let p3 = 26 - p0 - p1 - p2;
                        if p3 == 26 {
                            continue;
                        }
                        let eff = [p0, p1, p2, p3];
                        for seat in 0..4u8 {
                            let u = lin.utility_for_seat(eff, seat, &mctx);
                            let ceiling = 10_000 - 2 * (eff[seat as usize] as i32);
                            assert!(
                                u <= ceiling,
                                "LinearMet non-moon utility {u} exceeded clamp {ceiling} for board={base_scores:?} eff={eff:?} seat={seat}"
                            );
                            let raw = lin.base_bp[seat as usize]
                                + lin.weights[seat as usize][0] * (p0 as i32)
                                + lin.weights[seat as usize][1] * (p1 as i32)
                                + lin.weights[seat as usize][2] * (p2 as i32)
                                + lin.weights[seat as usize][3] * (p3 as i32);
                            if raw > ceiling {
                                clamp_triggered += 1;
                            }
                        }
                    }
                }
            }

            // Randomized mid-round UB soundness checks across 200 states per board:
            for _ in 0..200 {
                let mut cur_pen = [0u8; 4];
                let taken = rng.gen_range(0..=20u8);
                for _ in 0..taken {
                    cur_pen[rng.gen_range(0..4)] += 1;
                }
                let rem = 26 - taken;
                let st = BitState {
                    hands: [
                        cards_to_mask(&[Card::new(Rank::Two, Suit::Clubs)]),
                        cards_to_mask(&[Card::new(Rank::Three, Suit::Clubs)]),
                        cards_to_mask(&[Card::new(Rank::Four, Suit::Clubs)]),
                        cards_to_mask(&[Card::new(Rank::Five, Suit::Clubs)]),
                    ],
                    trick_cards: [(0, 0); 4],
                    trick_len: 0,
                    trick_leader: 0,
                    trick_lead_suit: 0,
                    trick_winner: 0,
                    trick_win_rank: 0,
                    trick_pts: 0,
                    hearts_broken: true,
                    is_first_trick: false,
                    penalties: cur_pen,
                    known_voids: [0; 4],
                };
                for seat in 0..4u8 {
                    let ub =
                        compute_linear_upper_bound(&st, seat, st.hands[seat as usize], rem, &lin);
                    for _ in 0..25 {
                        let mut fin = cur_pen;
                        for _ in 0..rem {
                            fin[rng.gen_range(0..4)] += 1;
                        }
                        if fin.contains(&26) {
                            continue;
                        }
                        let u = lin.utility_for_seat(fin, seat, &mctx);
                        assert!(
                            u <= ub,
                            "compute_linear_upper_bound unsound after clamp: u={u} > ub={ub} (board={base_scores:?} cur={cur_pen:?} fin={fin:?} seat={seat})"
                        );
                    }
                }
            }
        }
        assert!(
            clamp_triggered > 0,
            "expected lopsided boards to exercise the LinearMet non-moon clamp"
        );
    }
}
