//! The shipped neural network as the rollout policy inside search.
//!
//! Rollouts run on the bitmask simulator [`Sim`], not on a [`PlayerView`], so the
//! network's features ([`hearts_nn::features`]) are encoded here directly from the
//! simulator plus the few pieces of public information it does not carry ([`PublicInfo`]:
//! game scores, pass direction, who took the queen, and the pass knowledge of each seat).
//! A unit test checks the result equals [`hearts_nn::encode`] of the real
//! `PlayerView` of the seat to move on random positions.
//!
//! **Fairness.** Inside a sampled world each simulated seat is given only what that seat
//! would know there: its own (sampled) hand, the public plays, voids and points, the game
//! scores, and the cards *it* passed that the receiver still holds. Which cards the two
//! seats not involved in the searching seat's pass exchanged is not part of a sampled
//! world, so those seats encode an empty pass block (as if all their passed cards had
//! been played). The searching bot itself only ever uses its own `PlayerView`.

use crate::config::SearchConfig;
use crate::policy::{Ctx, Mode, choose};
use crate::sim::{Bits, QS, Sim, penalty_of, suit_mask};
use hearts_core::{MoonScoring, PassDirection, Phase, PlayerView, Rng64, Seat};
use hearts_nn::features::{NUM_FEATURES, layout};
use hearts_nn::{Dense, Model};
use serde::{Deserialize, Serialize};

/// Which policy plays the simulated seats in search rollouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RolloutPolicy {
    /// The rule-based scoring policy (`policy.rs`, the Normal bot).
    #[default]
    Heuristic,
    /// The shipped `hearts-nn` network (the Medium bot), see [`RolloutConfig`].
    Network,
}

/// Which seats the network plays when `policy = network`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetSeats {
    /// Every seat (the searching seat too, except while it follows a moon plan).
    #[default]
    All,
    /// Only the three opponents; the searching seat keeps the heuristic.
    Opponents,
}

/// Rollout policy settings of [`SearchConfig`]. The defaults keep heuristic rollouts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RolloutConfig {
    pub policy: RolloutPolicy,
    pub net_seats: NetSeats,
    /// Use the network only for this many tricks after the root position (counting the
    /// trick in progress), then the heuristic. 13 = the whole round.
    pub net_tricks: u8,
    /// Fraction of sampled worlds the network plays out; the rest use the heuristic.
    /// A mix models opponents more robustly than either policy alone.
    pub net_share: f32,
}

impl Default for RolloutConfig {
    fn default() -> Self {
        RolloutConfig {
            policy: RolloutPolicy::Heuristic,
            net_seats: NetSeats::All,
            net_tricks: 13,
            net_share: 1.0,
        }
    }
}

/// Public information (from the root view) that [`Sim`] does not carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicInfo {
    /// Game scores before this round, by seat index.
    pub scores: [i32; 4],
    pub direction: PassDirection,
    /// Whether the seats have passed (playing phase of a passing round).
    pub passed: bool,
    /// Cards each seat is known *to itself* to have passed (0 when not part of the world).
    pub pass_cards: [u64; 4],
    /// Seat that took the queen of spades (4 = nobody yet).
    pub qs_taker: u8,
}

impl PublicInfo {
    /// The information available in every world sampled for `view`: the searching seat
    /// knows its own pass, and the seat that passed to it knows what it passed (the
    /// cards it received).
    pub fn from_view(view: &PlayerView) -> PublicInfo {
        let me = view.seat();
        let mut pass_cards = [0u64; 4];
        if let Some(p) = view.passed() {
            pass_cards[me.index()] = p.iter().fold(0, |m, c| m | 1u64 << c.index());
        }
        if let (Some(r), Some(from)) = (view.received(), view.direction().sender(me)) {
            pass_cards[from.index()] = r.iter().fold(0, |m, c| m | 1u64 << c.index());
        }
        let qs_taker = Seat::ALL
            .iter()
            .find(|s| view.taken(**s).contains(hearts_core::Card::QUEEN_OF_SPADES))
            .map_or(4, |s| s.index() as u8);
        PublicInfo {
            scores: view.scores(),
            direction: view.direction(),
            passed: view.phase() == Phase::Playing && view.passed().is_some(),
            pass_cards,
            qs_taker,
        }
    }
}

/// Encodes the features of the seat to move in `sim` into `out` (length
/// [`NUM_FEATURES`]), exactly as [`hearts_nn::encode`] would for that seat's view.
pub fn encode_sim(sim: &Sim, info: &PublicInfo, out: &mut [f32]) {
    assert_eq!(
        out.len(),
        NUM_FEATURES,
        "feature buffer has the wrong length"
    );
    out.fill(0.0);
    let me = sim.to_play();
    let rel = |s: usize| (s + 4 - me) & 3;
    let hand = sim.hands[me];
    let remaining = sim.remaining();
    let unseen = remaining & !hand;
    let played = !remaining & ((1u64 << 52) - 1);
    let set = |out: &mut [f32], base: usize, bits: u64| {
        for c in Bits(bits) {
            out[base + c as usize] = 1.0;
        }
    };
    set(out, layout::HAND, hand);
    set(out, layout::LEGAL, sim.legal_for(hand));
    set(out, layout::UNSEEN, unseen);
    for i in 0..sim.trick_len as usize {
        let r = rel((sim.leader as usize + i) & 3);
        if r > 0 {
            out[layout::TRICK + (r - 1) * 52 + sim.trick[i] as usize] = 1.0;
        }
    }
    if let Some(to) = info.direction.receiver(Seat::from_index(me)) {
        set(out, layout::KNOWN, info.pass_cards[me] & remaining);
        let r = rel(to.index());
        if r > 0 && info.passed {
            out[layout::KNOWN_SEAT + r - 1] = 1.0;
        }
    }
    let gone = played | hand;
    let mut gone_suits = 0u8;
    for s in 0..4 {
        if suit_mask(s) & !gone == 0 {
            gone_suits |= 1 << s;
        }
    }
    for r in 1..4 {
        let v = sim.voids[(me + r) & 3] | gone_suits;
        for s in 0..4 {
            if v & (1 << s) != 0 {
                out[layout::VOIDS + (r - 1) * 4 + s] = 1.0;
            }
        }
    }
    let pts = sim.taken_points();
    for r in 0..4 {
        let s = (me + r) & 3;
        out[layout::TAKEN + r * 3] = (pts[s].max(0) as f32 / 26.0).min(1.0);
        out[layout::TAKEN + r * 3 + 1] = if sim.penalty[s] > 0 { 1.0 } else { 0.0 };
        out[layout::TAKEN + r * 3 + 2] = if info.qs_taker as usize == s {
            1.0
        } else {
            0.0
        };
    }
    let st = layout::STATE;
    let d = match info.direction {
        PassDirection::Left => 0,
        PassDirection::Right => 1,
        PassDirection::Across => 2,
        PassDirection::Hold => 3,
    };
    out[st + 1 + d] = 1.0;
    out[st + 5 + (sim.trick_len as usize).min(3)] = 1.0;
    if let Some(lead) = sim.lead_suit() {
        out[st + 9 + lead] = 1.0;
    }
    out[st + 13] = if sim.hearts_broken { 1.0 } else { 0.0 };
    out[st + 14] = if sim.tricks_done == 0 { 1.0 } else { 0.0 };
    out[st + 15] = sim.tricks_done as f32 / 13.0;
    for r in 0..4 {
        let s = (me + r) & 3;
        out[layout::SCORES + r] = (info.scores[s].max(0) as f32 / 128.0).min(1.0);
    }
    let c = layout::COUNTS;
    for s in 0..4 {
        out[c + s] = (hand & suit_mask(s)).count_ones() as f32 / 13.0;
        out[c + 4 + s] = (unseen & suit_mask(s)).count_ones() as f32 / 13.0;
    }
    out[c + 8] = penalty_of(unseen) as f32 / 26.0;
    out[c + 9] = sim.trick_penalty() as f32 / 26.0;
    if sim.trick_len > 0 {
        out[c + 10 + rel(sim.current_winner().0)] = 1.0;
    }
    let rules = &sim.rules;
    let flag = |b: bool| if b { 1.0 } else { 0.0 };
    out[layout::RULES] = flag(rules.jack_of_diamonds);
    out[layout::RULES + 1] = flag(rules.moon == MoonScoring::SubtractFromShooter);
    out[layout::RULES + 2] = flag(rules.queen_breaks_hearts);
    out[layout::RULES + 3] = flag(rules.points_on_first_trick);
}

/// The network's move for the seat to move, with reusable buffers (no allocation per
/// call). Gives the same card as [`Model::best_play`] on that seat's view.
#[derive(Debug, Clone)]
pub struct NetPlayer {
    model: &'static Model,
    x: Vec<f32>,
    bufs: Vec<Vec<f32>>,
    logits: [f32; 52],
}

impl NetPlayer {
    pub fn new(model: &'static Model) -> NetPlayer {
        let net = model.network();
        NetPlayer {
            model,
            x: vec![0.0; NUM_FEATURES],
            bufs: net.trunk.iter().map(|l| vec![0.0; l.outputs]).collect(),
            logits: [0.0; 52],
        }
    }

    pub fn shipped() -> NetPlayer {
        NetPlayer::new(Model::shipped())
    }

    /// Policy logits for the seat to move (all 52 cards; mask with the legal set).
    pub fn logits(&mut self, sim: &Sim, info: &PublicInfo) -> &[f32; 52] {
        encode_sim(sim, info, &mut self.x);
        let net = self.model.network();
        let mut input: &[f32] = &self.x;
        for (layer, buf) in net.trunk.iter().zip(self.bufs.iter_mut()) {
            forward_relu(layer, input, buf);
            input = buf;
        }
        net.policy.forward(input, &mut self.logits);
        &self.logits
    }

    /// The highest-rated legal card (ties to the lowest index, as `Model::best_play`).
    pub fn choose(&mut self, sim: &Sim, info: &PublicInfo) -> u8 {
        let legal = sim.legal();
        let logits = *self.logits(sim, info);
        let mut best = (u8::MAX, f32::NEG_INFINITY);
        for c in Bits(legal) {
            if best.0 == u8::MAX || logits[c as usize] > best.1 {
                best = (c, logits[c as usize]);
            }
        }
        best.0
    }
}

fn forward_relu(layer: &Dense, x: &[f32], y: &mut [f32]) {
    layer.forward(x, y);
    for v in y.iter_mut() {
        *v = v.max(0.0);
    }
}

/// Rollout state for one search: the network, the root's public information and the
/// settings. Built only when `cfg.rollout.policy` is `Network`.
#[derive(Debug, Clone)]
pub struct NetRollout {
    player: NetPlayer,
    info: PublicInfo,
    me: usize,
    /// The network plays tricks with `tricks_done` below this.
    until_trick: u8,
    seats: NetSeats,
}

impl NetRollout {
    pub fn for_search(view: &PlayerView, cfg: &SearchConfig) -> Option<NetRollout> {
        if cfg.rollout.policy != RolloutPolicy::Network {
            return None;
        }
        let done = view.completed_tricks().len() as u8;
        Some(NetRollout {
            player: NetPlayer::shipped(),
            info: PublicInfo::from_view(view),
            me: view.seat().index(),
            until_trick: done.saturating_add(cfg.rollout.net_tricks),
            seats: cfg.rollout.net_seats,
        })
    }

    /// Plays `sim` to the end: the network for its seats and tricks, the heuristic
    /// policy (with `modes`) otherwise. Same noise rule as the heuristic rollout.
    pub fn rollout(
        &mut self,
        sim: &mut Sim,
        modes: &[Mode; 4],
        cfg: &SearchConfig,
        rng: &mut Rng64,
    ) {
        let mut info = self.info;
        // The root card may already have completed a trick; recover the queen's taker.
        if info.qs_taker == 4 && sim.remaining() & QS == 0 {
            info.qs_taker = qs_taker_from_trick(sim).unwrap_or(info.qs_taker);
        }
        while !sim.is_over() {
            let seat = sim.to_play();
            let legal = sim.legal();
            let c = if legal & (legal - 1) == 0 {
                legal.trailing_zeros() as u8
            } else if cfg.rollout_noise > 0.0 && rng.unit_f64() < cfg.rollout_noise {
                Bits(legal)
                    .nth(rng.index(legal.count_ones() as usize))
                    .expect("non-empty legal set")
            } else if self.uses_net(sim, seat, modes) {
                self.player.choose(sim, &info)
            } else {
                choose(
                    &Ctx::from_sim(sim),
                    modes[seat],
                    crate::moon::seat_policy(cfg, seat, self.me),
                )
            };
            play_tracked(sim, &mut info, c);
        }
    }

    fn uses_net(&self, sim: &Sim, seat: usize, modes: &[Mode; 4]) -> bool {
        if sim.tricks_done >= self.until_trick {
            return false;
        }
        if seat == self.me {
            self.seats == NetSeats::All && modes[seat] == Mode::Normal
        } else {
            true
        }
    }
}

/// Plays card `c` and records who takes the queen of spades in `info`.
pub fn play_tracked(sim: &mut Sim, info: &mut PublicInfo, c: u8) {
    let qs_in_trick = 1u64 << c == QS
        || sim.trick[..sim.trick_len as usize]
            .iter()
            .any(|&t| 1u64 << t == QS);
    if let Some(w) = sim.play(c)
        && qs_in_trick
    {
        info.qs_taker = w as u8;
    }
}

/// When the queen left the hands but nobody is recorded as its taker, it was in the
/// trick just completed by the root card: its winner is the current leader.
fn qs_taker_from_trick(sim: &Sim) -> Option<u8> {
    let in_trick = sim.trick[..sim.trick_len as usize]
        .iter()
        .any(|&t| 1u64 << t == QS);
    (!in_trick).then_some(sim.leader)
}

#[cfg(test)]
#[path = "net_rollout_tests.rs"]
mod tests;
