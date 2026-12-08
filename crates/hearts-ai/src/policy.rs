//! The card-scoring policy shared by the Normal bot and the search rollouts.
//!
//! For every legal card it estimates, from the seat's own information only (its hand,
//! the cards still out, public voids and the current trick), the chance of winning the
//! trick and the points that would come with it, and adds the long-term value of getting
//! rid of dangerous cards. Scores are in units of expected penalty points (higher is
//! better). A separate rule set plays a deliberate moon attempt.

use crate::config::PolicyConfig;
use crate::knowledge::Knowledge;
use crate::sim::{
    AS, Bits, HEARTS, KS, QS, SPADES, Sim, above_in_suit, below_in_suit, penalty_of, suit_mask,
    suit_of,
};
use hearts_core::PlayerView;

/// How a seat is playing this round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Avoid points (and stop moons).
    Normal,
    /// Try to take every penalty card.
    Shoot,
}

/// Everything the policy may look at: one seat's information set in compact form.
#[derive(Debug, Clone, Copy)]
pub struct Ctx {
    pub seat: usize,
    pub hand: u64,
    pub legal: u64,
    /// Cards held by the other three seats together.
    pub outstanding: u64,
    pub trick: [u8; 4],
    pub trick_len: u8,
    pub leader: u8,
    pub tricks_done: u8,
    pub hearts_broken: bool,
    pub penalty: [u8; 4],
    pub voids: [u8; 4],
}

impl Ctx {
    /// The context of the seat to move in a simulated world (uses only public
    /// information plus that seat's own hand).
    #[inline]
    pub fn from_sim(sim: &Sim) -> Ctx {
        let seat = sim.to_play();
        let hand = sim.hands[seat];
        Ctx {
            seat,
            hand,
            legal: sim.legal_for(hand),
            outstanding: sim.remaining() & !hand,
            trick: sim.trick,
            trick_len: sim.trick_len,
            leader: sim.leader,
            tricks_done: sim.tricks_done,
            hearts_broken: sim.hearts_broken,
            penalty: sim.penalty,
            voids: sim.voids,
        }
    }

    pub fn from_view(view: &PlayerView, k: &Knowledge) -> Ctx {
        let t = view.current_trick();
        let mut trick = [0u8; 4];
        let mut len = 0u8;
        for (_, c) in t.plays() {
            trick[len as usize] = c.index();
            len += 1;
        }
        let pts = view
            .completed_tricks()
            .iter()
            .fold([0u8; 4], |mut acc, tr| {
                if let Some(w) = tr.winner() {
                    acc[w.index()] += tr.penalty();
                }
                acc
            });
        Ctx {
            seat: view.seat().index(),
            hand: view.hand().bits(),
            legal: view.legal_plays().bits(),
            outstanding: view.unseen().bits(),
            trick,
            trick_len: len,
            leader: t.leader().index() as u8,
            tricks_done: view.completed_tricks().len() as u8,
            hearts_broken: view.hearts_broken(),
            penalty: pts,
            voids: k.voids,
        }
    }

    #[inline]
    fn is_void(&self, seat: usize, suit: usize) -> bool {
        self.voids[seat] & (1 << suit) != 0
    }

    /// The seat holding every point so far with at least `alarm` points (not `self.seat`).
    pub fn moon_threat(&self, alarm: u8) -> Option<usize> {
        let mut who = None;
        for (s, &p) in self.penalty.iter().enumerate() {
            if p > 0 {
                if who.is_some() {
                    return None;
                }
                who = Some(s);
            }
        }
        who.filter(|&s| s != self.seat && self.penalty[s] >= alarm)
    }

    fn others_have_points(&self) -> bool {
        (0..4).any(|s| s != self.seat && self.penalty[s] > 0)
    }
}

/// Rough strength of a hand for a moon attempt: high cards that win tricks, hearts
/// length and control of the queen. Returns 0 when a moon is no longer possible.
pub fn moon_strength(ctx: &Ctx) -> f32 {
    if ctx.others_have_points() {
        return 0.0;
    }
    let mut s = 0.0f32;
    for suit in 0..4 {
        let mine = ctx.hand & suit_mask(suit);
        let out = ctx.outstanding & suit_mask(suit);
        // Walk my cards from the top: a card is a winner if the outstanding cards above
        // it can be drawn by my higher cards.
        let mut mine_above = 0u32;
        let mut rest = mine;
        while rest != 0 {
            let c = crate::sim::high(rest);
            rest &= !(1u64 << c);
            let higher_out = (out & above_in_suit(c)).count_ones();
            if higher_out <= mine_above {
                s += 1.0;
            } else if c % 13 >= 9 {
                s += 0.3;
            }
            mine_above += 1;
        }
        if suit == 3 {
            s += 0.5 * mine.count_ones() as f32;
        }
    }
    if ctx.hand & QS != 0 || ctx.penalty[ctx.seat] >= 13 {
        s += 1.0;
    } else if ctx.hand & (AS | KS) != 0 {
        s += 0.5;
    }
    s + 0.15 * ctx.penalty[ctx.seat] as f32
}

/// Scores one legal card in normal (point-avoiding) mode.
pub fn score_card(ctx: &Ctx, cfg: &PolicyConfig, c: u8) -> f32 {
    let bit = 1u64 << c;
    let leading = ctx.trick_len == 0;
    let lead = if leading {
        suit_of(c)
    } else {
        suit_of(ctx.trick[0])
    };
    let later = 3 - ctx.trick_len as usize;
    let mut trick_bits = bit;
    for &t in &ctx.trick[..ctx.trick_len as usize] {
        trick_bits |= 1 << t;
    }
    let table_pts = penalty_of(trick_bits) as f32;
    let my_pts = penalty_of(bit) as f32;
    let lead_mask = suit_mask(lead);
    let out_lead = ctx.outstanding & lead_mask;

    // Who wins so far (after my card)?
    let (current_seat, current_card) = if leading {
        (ctx.seat, c)
    } else {
        let mut best = 0usize;
        for i in 1..ctx.trick_len as usize {
            let t = ctx.trick[i];
            if suit_of(t) == lead && t > ctx.trick[best] {
                best = i;
            }
        }
        let (bs, bc) = ((ctx.leader as usize + best) & 3, ctx.trick[best]);
        if suit_of(c) == lead && c > bc {
            (ctx.seat, c)
        } else {
            (bs, bc)
        }
    };
    let winning = current_seat == ctx.seat;

    // Later seats: void probabilities.
    let later_seats = (1..=later).map(|i| (ctx.seat + i) & 3);
    let nonvoid_others = (1..4)
        .filter(|&i| !ctx.is_void((ctx.seat + i) & 3, lead))
        .count()
        .max(1) as f32;
    let n_out_lead = out_lead.count_ones() as i32;
    let void_guess = if n_out_lead == 0 {
        1.0
    } else {
        (1.0 - 1.0 / nonvoid_others).powi(n_out_lead)
    };
    let mut nonvoid_later = 0.0f32;
    let mut void_later = 0.0f32;
    for s in later_seats {
        if ctx.is_void(s, lead) {
            void_later += 1.0;
        } else {
            void_later += void_guess;
            nonvoid_later += 1.0 - void_guess;
        }
    }

    let mut score = 0.0f32;
    let first_trick = ctx.tricks_done == 0;
    if winning {
        // Chance that nobody later overtakes.
        let higher = (out_lead & above_in_suit(current_card)).count_ones() as i32;
        let win = if higher == 0 || later == 0 || nonvoid_later <= 0.0 {
            1.0
        } else {
            let q = (nonvoid_later / nonvoid_others) * cfg.overtake;
            (1.0 - q.min(0.95)).powi(higher)
        };
        // Points that would come with the trick.
        let qs_out = ctx.outstanding & QS != 0;
        let hearts_out = (ctx.outstanding & HEARTS).count_ones() as f32;
        let mut extra = 0.0f32;
        if !first_trick {
            let dump = if qs_out { 13.0 / 3.0 + 0.5 } else { 0.0 }
                + if hearts_out > 0.0 { 1.5 } else { 0.0 };
            extra += void_later * dump;
        }
        if lead == 3 {
            extra += nonvoid_later;
        }
        if lead == 2 && qs_out && current_card > QS.trailing_zeros() as u8 && nonvoid_later > 0.0 {
            // The queen's holder can drop it under my king or ace.
            extra += 13.0 * (nonvoid_later / nonvoid_others).min(1.0) * 0.8;
        }
        let pts = table_pts + extra;
        score -= win * (cfg.point_cost * pts + cfg.win_cost);
        if ctx.moon_threat(cfg.moon_alarm_points).is_some() && pts > 0.0 {
            // Taking a point ends the threat.
            score += win * cfg.moon_block_value.min(cfg.point_cost * pts + 2.0);
        }
    } else if let Some(t) = ctx.moon_threat(cfg.moon_alarm_points)
        && my_pts > 0.0
    {
        if current_seat == t {
            score -= cfg.moon_feed_cost * my_pts;
        } else {
            score += cfg.moon_block_value * 0.5;
        }
    }

    // Long-term value of getting rid of this card.
    score += shed_value(ctx, cfg, c);
    // Against a moon threat, keep the highest heart: it can win a heart trick later.
    if bit & HEARTS != 0
        && c == crate::sim::high(ctx.hand & HEARTS)
        && ctx.moon_threat(cfg.moon_alarm_points).is_some()
    {
        score -= cfg.moon_keep_heart;
    }
    // Against a moon threat that is winning this trick, do not throw away the highest
    // heart while lower hearts are still out: it is the stopper that can beat one later.
    if cfg.moon_keep_stopper > 0.0
        && !winning
        && bit & HEARTS != 0
        && c == crate::sim::high(ctx.hand & HEARTS)
        && ctx.outstanding & below_in_suit(c) != 0
        && ctx.moon_threat(cfg.moon_alarm_points) == Some(current_seat)
    {
        score -= cfg.moon_keep_stopper;
    }

    if leading {
        score -= cfg.lead_rank_cost * (c % 13) as f32;
        if lead == 2
            && ctx.hand & (QS | KS | AS) == 0
            && ctx.outstanding & QS != 0
            && c < QS.trailing_zeros() as u8
        {
            score += cfg.flush_queen_bonus;
        }
    }
    score
}

/// How much better off the seat is without card `c` for the rest of the round.
fn shed_value(ctx: &Ctx, cfg: &PolicyConfig, c: u8) -> f32 {
    let bit = 1u64 << c;
    let suit = suit_of(c);
    let rank = (c % 13) as f32 / 12.0;
    let in_suit = (ctx.hand & suit_mask(suit)).count_ones();
    let tricks_left = (13 - ctx.tricks_done) as f32 / 13.0;
    let mut v = 0.0;
    if bit == QS {
        let guards = (ctx.hand & SPADES & !(QS | KS | AS)).count_ones() as f32;
        v += cfg.queen_danger * (1.0 - guards / 6.0).max(0.2);
    } else if bit & (AS | KS) != 0 && ctx.outstanding & QS != 0 {
        let guards = (ctx.hand & SPADES & !(QS | KS | AS)).count_ones() as f32;
        v += cfg.high_spade_danger * (1.0 - guards / 6.0).max(0.2);
    } else if suit == 3 {
        // Higher hearts are more dangerous, more so when many low hearts are still out.
        let lower_out = (ctx.outstanding & below_in_suit(c)).count_ones() as f32;
        v += cfg.heart_danger * rank * (0.5 + lower_out / 12.0);
    } else {
        let lower_out = (ctx.outstanding & below_in_suit(c)).count_ones() as f32;
        v += cfg.high_card_danger * rank * (0.3 + lower_out / 10.0);
    }
    if in_suit == 1 && suit != 3 {
        v += cfg.void_bonus * tricks_left;
    }
    v
}

/// Chooses a card in moon-shooting mode: win every trick that has (or may get) points.
pub fn choose_shoot(ctx: &Ctx) -> u8 {
    let legal = ctx.legal;
    if ctx.trick_len == 0 {
        // Lead a sure winner, preferring long suits and hearts once broken.
        let mut best = (f32::MIN, crate::sim::high(legal));
        for c in Bits(legal) {
            let suit = suit_of(c);
            let higher_out = (ctx.outstanding & above_in_suit(c)).count_ones();
            let len = (ctx.hand & suit_mask(suit)).count_ones() as f32;
            let mut s = if higher_out == 0 {
                10.0
            } else {
                -(higher_out as f32)
            };
            s += 0.3 * len + (c % 13) as f32 * 0.05;
            if suit == 3 && higher_out == 0 {
                s += 2.0;
            }
            if s > best.0 {
                best = (s, c);
            }
        }
        return best.1;
    }
    let lead = suit_of(ctx.trick[0]);
    let follow = legal & suit_mask(lead);
    if follow != 0 {
        let mut best = 0usize;
        for i in 1..ctx.trick_len as usize {
            if suit_of(ctx.trick[i]) == lead && ctx.trick[i] > ctx.trick[best] {
                best = i;
            }
        }
        let beat = follow & above_in_suit(ctx.trick[best]);
        if beat == 0 {
            return crate::sim::low(follow);
        }
        if ctx.trick_len == 3 {
            return crate::sim::low(beat);
        }
        return crate::sim::high(beat);
    }
    // Void: discard the least useful non-penalty card.
    let safe = legal & !(HEARTS | QS);
    if safe != 0 {
        // Lowest card of the suit where it is least likely to win later.
        let mut best = (u32::MAX, crate::sim::low(safe));
        for c in Bits(safe) {
            let higher = (ctx.outstanding & above_in_suit(c)).count_ones();
            let key = 100 - higher.min(99) + (c % 13) as u32;
            if key < best.0 {
                best = (key, c);
            }
        }
        return best.1;
    }
    crate::sim::low(legal)
}

/// Chooses the best card in normal mode (ties go to the lowest card index).
pub fn choose_normal(ctx: &Ctx, cfg: &PolicyConfig) -> u8 {
    let legal = ctx.legal;
    if legal.count_ones() == 1 {
        return legal.trailing_zeros() as u8;
    }
    let mut best = (f32::MIN, 0u8);
    for c in Bits(legal) {
        let s = score_card(ctx, cfg, c);
        if s > best.0 {
            best = (s, c);
        }
    }
    best.1
}

/// Chooses a card for the given mode, falling back to normal play once a moon is
/// impossible.
#[inline]
pub fn choose(ctx: &Ctx, mode: Mode, cfg: &PolicyConfig) -> u8 {
    match mode {
        Mode::Shoot if !ctx.others_have_points() => choose_shoot(ctx),
        _ => choose_normal(ctx, cfg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{Card, Rules};

    fn cs(s: &str) -> u64 {
        s.split_whitespace()
            .map(|c| 1u64 << c.parse::<Card>().unwrap().index())
            .fold(0, |a, b| a | b)
    }

    fn ctx(hand: &str, trick: &[&str], leader: u8) -> Ctx {
        let hand = cs(hand);
        let mut t = [0u8; 4];
        let mut played = 0u64;
        for (i, c) in trick.iter().enumerate() {
            t[i] = c.parse::<Card>().unwrap().index();
            played |= 1 << t[i];
        }
        let seat = ((leader as usize) + trick.len()) & 3;
        let mut c = Ctx {
            seat,
            hand,
            legal: 0,
            outstanding: ((1u64 << 52) - 1) & !hand & !played,
            trick: t,
            trick_len: trick.len() as u8,
            leader,
            tricks_done: 3,
            hearts_broken: true,
            penalty: [0; 4],
            voids: [0; 4],
        };
        let sim = Sim {
            hands: [hand, 0, 0, 0],
            trick: t,
            trick_len: trick.len() as u8,
            leader,
            tricks_done: 3,
            penalty: [0; 4],
            jd_taker: 4,
            hearts_broken: true,
            voids: [0; 4],
            rules: crate::sim::SimRules::from(&Rules::default()),
        };
        c.legal = sim.legal_for(hand);
        c
    }

    fn name(c: u8) -> String {
        Card::from_index(c).to_string()
    }

    #[test]
    fn dumps_queen_when_void() {
        let c = ctx("QS 3H 9D 2C", &["5S", "KS"], 3);
        // Seat 1 to play... follow suit forced: must play QS (only spade) and it ducks under the king.
        assert_eq!(name(choose_normal(&c, &PolicyConfig::default())), "QS");
        let c = ctx("QS 3H 9D", &["5C", "KC"], 3);
        assert_eq!(name(choose_normal(&c, &PolicyConfig::default())), "QS");
    }

    #[test]
    fn ducks_under_the_winner() {
        let c = ctx("2H 9H KH 3C", &["TH", "4H"], 0);
        assert_eq!(name(choose_normal(&c, &PolicyConfig::default())), "9H");
    }

    #[test]
    fn shooter_takes_the_trick() {
        let mut c = ctx("2H 9H KH 3C", &["TH", "4H"], 0);
        c.penalty = [0, 0, 5, 0];
        assert_eq!(name(choose_shoot(&c)), "KH");
    }

    #[test]
    fn does_not_feed_a_moon_threat() {
        let cfg = PolicyConfig::default();
        let mut c = ctx("KH 2D", &["KC"], 1);
        assert_eq!(name(choose_normal(&c, &cfg)), "KH");
        c.penalty = [0, 20, 0, 0];
        assert_eq!(name(choose_normal(&c, &cfg)), "2D");
    }

    #[test]
    fn keeps_the_heart_stopper_against_a_shooter() {
        // Seat 1 holds every point and leads a club; seat 2 is void in clubs.
        let mut c = ctx("QH 5H", &["KC"], 1);
        c.penalty = [0, 20, 0, 0];
        let mut cfg = PolicyConfig::default();
        assert_eq!(name(choose_normal(&c, &cfg)), "QH");
        cfg.moon_keep_stopper = 3.0;
        assert_eq!(name(choose_normal(&c, &cfg)), "5H");
        // Without a threat the knob changes nothing.
        c.penalty = [0, 20, 1, 0];
        assert_eq!(name(choose_normal(&c, &cfg)), "QH");
    }

    #[test]
    fn moon_strength_rates_dominant_hands() {
        let strong = ctx("AH KH QH JH TH 9H 8H AS KS QS AC KC AD", &[], 0);
        let weak = ctx("2H 3H 4C 5C 6D 7D 8S 9S 2S 3S 4D 5D 6C", &[], 0);
        let cfg = PolicyConfig::default();
        assert!(moon_strength(&strong) >= cfg.moon_attempt_strength);
        assert!(moon_strength(&weak) < 5.0);
        let mut blocked = strong;
        blocked.penalty = [0, 1, 0, 0];
        assert_eq!(moon_strength(&blocked), 0.0);
    }
}
