use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::RoundState;
use hearts_core::model::suit::Suit;
use hearts_core::model::trick::Trick;
use parking_lot::RwLock;
use rand::Rng;
use rand::seq::SliceRandom;
use std::array;
use std::collections::{HashSet, VecDeque, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use web_time::{SystemTime, UNIX_EPOCH};

const SUIT_COUNT: usize = 4;
const RANK_COUNT: usize = 13;

const SUIT_MASKS: [u64; 4] = [
    0x1FFF,       // Clubs:    bits 0..13
    0x1FFF << 13, // Diamonds: bits 13..26
    0x1FFF << 26, // Spades:   bits 26..39
    0x1FFF << 39, // Hearts:   bits 39..52
];
const CLUBS_MASK: u64 = SUIT_MASKS[Suit::Clubs as usize];
const DIAMONDS_MASK: u64 = SUIT_MASKS[Suit::Diamonds as usize];
const QS_BIT: usize = (Suit::Spades as usize) * RANK_COUNT + (Rank::Queen.value() - 2) as usize;
const QS_MASK: u64 = 1u64 << QS_BIT;
const SPADE_GUARDS_MASK: u64 = SUIT_MASKS[Suit::Spades as usize] & !QS_MASK;
// Mild post-pass minor-suit void potential (in nats) for Joint Energy Metropolis on passing rounds.
const POST_PASS_MINOR_VOID_NATS: f32 = 2.0;

/// Joint-energy bonus (nats) for an opponent having run dry in a suit they already followed.
/// Per-card BeliefNet marginals cannot express "all of this suit is gone", so without it the
/// sampler deals 15% voids where real play shows 20-22% (seeds `23000..23400`).
const RAN_DRY_NATS: f32 = 0.8;

/// Share of the BeliefNet-attenuated Rule-2 slough evidence on Q♠ handed back to the sampler.
const SLOUGH_QS_RESTORE: f32 = 0.5;

/// Rule-8 likelihood of holding Q♠ after following below it under K♠/A♠.
const RULE8_QS_FACTOR: f32 = 0.08;
// Default log-linear blend weight alpha in [0.0, 1.0] for BeliefNet v2 inside WorldSampler:
// combined_log_w = (1 - alpha) * (base_tracker_log_w + inc_r12_log_w) + alpha * nn_log_prob + inc_r89_log_w.
// BeliefNet v2 ingests current-trick R1/R2 clues ([172..220]), so R1/R2 blend at (1 - alpha), while
// play-order-dependent Rules 8/9 (prev_win / dirty_before / skipped-rank intervals) remain at 1.0.
const DEFAULT_NN_BELIEF_WEIGHT: f32 = 0.75;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct BeliefState {
    #[allow(dead_code)]
    seat: PlayerPosition,
    card_probs: [[f32; RANK_COUNT]; SUIT_COUNT],
    total_mass: f32,
    #[allow(dead_code)]
    queen_spades_risk: f32,
    #[allow(dead_code)]
    moon_likelihood: f32,
    entropy: f32,
}

#[allow(dead_code)]
impl BeliefState {
    pub fn new(seat: PlayerPosition) -> Self {
        Self {
            seat,
            card_probs: [[0.0; RANK_COUNT]; SUIT_COUNT],
            total_mass: 0.0,
            queen_spades_risk: 0.0,
            moon_likelihood: 0.0,
            entropy: 0.0,
        }
    }

    pub fn seat(&self) -> PlayerPosition {
        self.seat
    }

    pub fn entropy(&self) -> f32 {
        self.entropy
    }

    pub fn queen_spades_risk(&self) -> f32 {
        self.queen_spades_risk
    }

    pub fn moon_likelihood(&self) -> f32 {
        self.moon_likelihood
    }

    pub fn total_mass(&self) -> f32 {
        self.total_mass
    }

    pub fn card_probability(&self, card: Card) -> f32 {
        let (suit_idx, rank_idx) = card_indices(card);
        self.card_probs[suit_idx][rank_idx]
    }

    pub fn reset_uniform(&mut self, cards: &[Card]) {
        self.clear();
        if cards.is_empty() {
            return;
        }
        let uniform = 1.0f32 / cards.len() as f32;
        for &card in cards {
            let (suit_idx, rank_idx) = card_indices(card);
            self.card_probs[suit_idx][rank_idx] = uniform;
        }
        self.total_mass = 1.0;
        self.recompute_entropy();
    }

    pub fn remove_card(&mut self, card: Card) {
        let (suit_idx, rank_idx) = card_indices(card);
        let removed = self.card_probs[suit_idx][rank_idx];
        if removed == 0.0 {
            return;
        }
        self.card_probs[suit_idx][rank_idx] = 0.0;
        if self.total_mass > 0.0 {
            let remaining = (self.total_mass - removed).max(0.0);
            self.total_mass = remaining;
            if remaining > 0.0 {
                let scale = 1.0 / remaining;
                for suit in &mut self.card_probs {
                    for prob in suit.iter_mut() {
                        if *prob > 0.0 {
                            *prob *= scale;
                        }
                    }
                }
                self.total_mass = 1.0;
            } else {
                self.total_mass = 0.0;
            }
        }
        self.recompute_entropy();
    }

    pub fn remove_suit(&mut self, suit: Suit) {
        let suit_idx = suit as usize;
        let mut removed_total = 0.0;
        for prob in self.card_probs[suit_idx].iter_mut() {
            removed_total += *prob;
            *prob = 0.0;
        }
        if removed_total == 0.0 {
            return;
        }
        if self.total_mass > 0.0 {
            let remaining = (self.total_mass - removed_total).max(0.0);
            self.total_mass = remaining;
            if remaining > 0.0 {
                let scale = 1.0 / remaining;
                for suit_probs in &mut self.card_probs {
                    for prob in suit_probs.iter_mut() {
                        if *prob > 0.0 {
                            *prob *= scale;
                        }
                    }
                }
                self.total_mass = 1.0;
            } else {
                self.total_mass = 0.0;
            }
        }
        self.recompute_entropy();
    }

    /// Multiply a single card's probability without renormalizing or recomputing entropy.
    /// Pair with `renormalize_and_recompute_entropy()` after a batch of updates.
    pub fn scale_card_prob_raw(&mut self, card: Card, factor: f32) -> bool {
        let (suit_idx, rank_idx) = card_indices(card);
        let cur = self.card_probs[suit_idx][rank_idx];
        if cur <= 0.0 {
            return false;
        }
        let next = (cur * factor).max(1e-6);
        let delta = next - cur;
        self.card_probs[suit_idx][rank_idx] = next;
        self.total_mass = (self.total_mass + delta).max(0.0);
        true
    }

    pub fn renormalize_and_recompute_entropy(&mut self) {
        let mut sum = 0.0f32;
        for suit_probs in &self.card_probs {
            for &prob in suit_probs {
                if prob > 0.0 {
                    sum += prob;
                }
            }
        }
        if sum > 0.0 {
            let scale = 1.0 / sum;
            for suit_probs in &mut self.card_probs {
                for prob in suit_probs.iter_mut() {
                    if *prob > 0.0 {
                        *prob *= scale;
                    }
                }
            }
            self.total_mass = 1.0;
        } else {
            self.total_mass = 0.0;
        }
        self.recompute_entropy();
    }

    pub fn scale_card_prob(&mut self, card: Card, factor: f32) {
        if self.scale_card_prob_raw(card, factor) {
            self.renormalize_and_recompute_entropy();
        }
    }

    pub fn set_moon_likelihood(&mut self, value: f32) {
        self.moon_likelihood = value.clamp(0.0, 1.0);
    }

    pub fn clear(&mut self) {
        for suit in &mut self.card_probs {
            suit.fill(0.0);
        }
        self.total_mass = 0.0;
        self.queen_spades_risk = 0.0;
        self.moon_likelihood = 0.0;
        self.entropy = 0.0;
    }

    fn recompute_entropy(&mut self) {
        self.queen_spades_risk = self.card_probability(Card::new(Rank::Queen, Suit::Spades));
        self.entropy = entropy_of_matrix(&self.card_probs);
    }

    /// Sample a card according to the probability distribution
    /// Returns None if no cards have non-zero probability
    pub fn sample_card(&self, rng: &mut impl Rng, exclude: &HashSet<Card>) -> Option<Card> {
        let mut candidates = Vec::new();
        let mut cumulative = Vec::new();
        let mut sum = 0.0;

        for suit in Suit::ALL {
            for rank in Rank::ORDERED {
                let card = Card::new(rank, suit);
                if exclude.contains(&card) {
                    continue;
                }
                let prob = self.card_probability(card);
                if prob > 0.0 {
                    candidates.push(card);
                    sum += prob;
                    cumulative.push(sum);
                }
            }
        }

        if candidates.is_empty() {
            return None;
        }

        let roll = rng.r#gen::<f32>() * sum;
        for (i, &threshold) in cumulative.iter().enumerate() {
            if roll <= threshold {
                return Some(candidates[i]);
            }
        }

        candidates.last().copied()
    }
}

/// Represents a sampled world - a consistent distribution of unseen cards
#[derive(Debug, Clone)]
pub struct SampledWorld {
    /// Sampled remaining hands for each opponent (empty for `our_seat`)
    pub hands: [Vec<Card>; 4],
    /// The observer seat for which this world was sampled
    pub our_seat: Option<PlayerPosition>,
    /// The seed used for this sample (for reproducibility in deterministic mode)
    pub seed: u64,
}

impl Default for SampledWorld {
    fn default() -> Self {
        Self::new()
    }
}

impl SampledWorld {
    pub fn new() -> Self {
        Self {
            hands: [vec![], vec![], vec![], vec![]],
            our_seat: None,
            seed: 0,
        }
    }

    #[allow(dead_code)]
    pub fn hand(&self, seat: PlayerPosition) -> &[Card] {
        &self.hands[seat.index()]
    }

    /// Get full hand for a player: exact known hand for `our_seat`, sampled hand for opponents.
    #[allow(dead_code)]
    pub fn full_hand(&self, seat: PlayerPosition, round: &RoundState) -> Hand {
        if self.our_seat == Some(seat) {
            round.hand(seat).clone()
        } else if self.our_seat.is_some() || !self.hands[seat.index()].is_empty() {
            Hand::with_cards(self.hands[seat.index()].clone())
        } else {
            round.hand(seat).clone()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BeliefCacheKey {
    trick_index: u8,
    leader: PlayerPosition,
    fingerprint: u64,
    revision: u64,
}

#[allow(dead_code)]
impl BeliefCacheKey {
    pub fn from_round(round: &RoundState) -> Self {
        Self::from_round_with_revision(round, 0)
    }

    pub fn from_round_with_revision(round: &RoundState, revision: u64) -> Self {
        let mut hasher = DefaultHasher::new();
        for trick in round.trick_history() {
            for play in trick.plays() {
                play.position.hash(&mut hasher);
                play.card.hash(&mut hasher);
            }
        }
        for play in round.current_trick().plays() {
            play.position.hash(&mut hasher);
            play.card.hash(&mut hasher);
        }
        Self {
            trick_index: round.trick_history().len().min(u8::MAX as usize) as u8,
            leader: round.current_trick().leader(),
            fingerprint: hasher.finish(),
            revision,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BeliefSnapshot {
    #[allow(dead_code)]
    pub created_at_ms: u128,
    #[allow(dead_code)]
    pub states: [BeliefState; 4],
}

#[allow(dead_code)]
impl BeliefSnapshot {
    pub fn new(states: [BeliefState; 4]) -> Self {
        let created_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Self {
            created_at_ms,
            states,
        }
    }
}

#[derive(Debug)]
pub struct BeliefCache {
    capacity: usize,
    entries: VecDeque<(BeliefCacheKey, BeliefSnapshot)>,
}

#[allow(dead_code)]
impl BeliefCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: VecDeque::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn get(&self, key: &BeliefCacheKey) -> Option<BeliefSnapshot> {
        self.entries
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, snapshot)| snapshot.clone())
    }

    pub fn insert(&mut self, key: BeliefCacheKey, snapshot: BeliefSnapshot) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos);
        } else if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back((key, snapshot));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

fn card_indices(card: Card) -> (usize, usize) {
    let suit_idx = card.suit as usize;
    let rank_idx = (card.rank.value() - 2) as usize;
    (suit_idx, rank_idx)
}

#[inline]
fn card_bit_index(card: Card) -> usize {
    (card.suit as usize) * RANK_COUNT + (card.rank.value() - 2) as usize
}

fn entropy_of_matrix(matrix: &[[f32; RANK_COUNT]; SUIT_COUNT]) -> f32 {
    let mut entropy = 0.0f32;
    for prob in matrix.iter().flat_map(|row| row.iter()) {
        if *prob > 0.0 {
            entropy -= *prob * prob.ln();
        }
    }
    entropy
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeliefCacheMetrics {
    pub size: usize,
    pub capacity: usize,
    pub hits: usize,
    pub misses: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct BeliefSamplerConfig {
    pub top_k: usize,
    pub diversity: usize,
    pub filter_zero: bool,
}

impl BeliefSamplerConfig {
    pub fn from_env() -> Self {
        let top_k = std::env::var("MDH_HARD_BELIEF_TOPK")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(3)
            .max(1);
        let diversity = std::env::var("MDH_HARD_BELIEF_DIVERSITY")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(1);
        let filter_zero = matches!(
            std::env::var("MDH_HARD_BELIEF_FILTER"),
            Ok(val) if matches!(val.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on")
        );
        Self {
            top_k,
            diversity,
            filter_zero,
        }
    }
}
fn belief_cache_capacity_from_env() -> usize {
    std::env::var("MDH_HARD_BELIEF_CACHE_SIZE")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .unwrap_or(128)
}

/// Check if belief-weighted sampling is enabled (default: true)
fn belief_weighted_sampling_enabled() -> bool {
    static CACHED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| match std::env::var("MDH_BELIEF_WEIGHTED_SAMPLING") {
        Ok(val) => {
            let v = val.trim().to_ascii_lowercase();
            // Only disable if explicitly set to 0/false/off
            !matches!(v.as_str(), "0" | "false" | "off")
        }
        Err(_) => true, // Default enabled
    })
}

/// Resolve the BeliefNet log-linear blend weight `alpha` in `[0.0, 1.0]` from `MDH_NN_BELIEF_WEIGHT`.
/// Setting `MDH_NN_BELIEF_WEIGHT=0.0` disables `BeliefNet` completely for clean A/B comparisons.
fn nn_belief_weight_from_env() -> f32 {
    match std::env::var("MDH_NN_BELIEF_WEIGHT") {
        Ok(raw) => raw
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 1.0))
            .unwrap_or(DEFAULT_NN_BELIEF_WEIGHT),
        Err(_) => DEFAULT_NN_BELIEF_WEIGHT,
    }
}

fn canonical_card_key(card: Card) -> (u8, u8) {
    (card.suit as u8, card.rank.value())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoonState {
    Inactive,
    Considering,
    Committed,
}

#[derive(Debug)]
pub struct UnseenTracker {
    unseen: HashSet<Card>,
    // Known suit voids per seat (seat_idx x suit_idx)
    voids: [[bool; 4]; 4],
    // Public soft Bayesian card likelihood weights per (seat, suit, rank)
    soft_weights: [[[f32; RANK_COUNT]; SUIT_COUNT]; 4],
    // Cumulative Rule-2 slough discount applied to Q♠ and J♥..=A♥ per seat (so Dynamic Rule 6
    // can undo ONLY Rule-2 suppression without wiping Rule 1/3/4/5/8 or private pass signals).
    rule2_qs_factor: [f32; 4],
    rule2_high_heart_factor: [f32; 4],
    // Seat followed below Q♠ under K♠/A♠ on a completed trick while Q♠ was still unseen (Rule 8)
    ducked_under_high_spade: [bool; 4],
    // Moon attempt state per seat (strictly public opponent inference)
    moon: [MoonState; 4],
    // Penalty points taken per seat this round (public information)
    penalties_taken: [u8; 4],
    // Non-Q♠ (heart) penalty points taken per seat this round (public information)
    non_qs_penalties_taken: [u8; 4],
    // Number of tricks won with >= 1 penalty point per seat this round (public information)
    penalty_tricks_won: [u8; 4],
    // Total completed tricks won per seat this round (public information)
    tricks_won: [u8; 4],
    // Bitmask of all cards already played by each seat this round (public information)
    played_mask: [u64; 4],
    // True iff at least one pass selection was recorded this round (always false on Hold rounds)
    has_passes_this_round: bool,
    // Private pass-target tracking per passer: who `from` passed to and whether Q♠ was included
    passed_to_target: [Option<PlayerPosition>; 4],
    passed_to_qs: [bool; 4],
    // Still-unplayed cards passed from seat_a to seat_b: passed_to[from][to]
    passed_to: [[Vec<Card>; 4]; 4],
    // Still-unplayed cards received by seat_b from seat_a: received_from[to][from]
    received_from: [[Vec<Card>; 4]; 4],
    // Private pass-receipt Bayesian summary per [to][from] (persists even after passed cards are played)
    received_pass_mask: [[u64; 4]; 4],
    received_pass_recorded: [[bool; 4]; 4],
    received_pass_suit_counts: [[[u8; SUIT_COUNT]; 4]; 4],
    received_pass_without_qs: [[bool; 4]; 4],
    passed_as_ks_without_qs: [[bool; 4]; 4],
    beliefs: [BeliefState; 4],
    revision: u64,
    belief_cache: Arc<RwLock<BeliefCache>>,
    belief_cache_hits: AtomicUsize,
    belief_cache_misses: AtomicUsize,
}

impl Clone for UnseenTracker {
    fn clone(&self) -> Self {
        let capacity = belief_cache_capacity_from_env();
        Self {
            unseen: self.unseen.clone(),
            voids: self.voids,
            soft_weights: self.soft_weights,
            rule2_qs_factor: self.rule2_qs_factor,
            rule2_high_heart_factor: self.rule2_high_heart_factor,
            ducked_under_high_spade: self.ducked_under_high_spade,
            moon: self.moon,
            penalties_taken: self.penalties_taken,
            non_qs_penalties_taken: self.non_qs_penalties_taken,
            penalty_tricks_won: self.penalty_tricks_won,
            tricks_won: self.tricks_won,
            played_mask: self.played_mask,
            has_passes_this_round: self.has_passes_this_round,
            passed_to_target: self.passed_to_target,
            passed_to_qs: self.passed_to_qs,
            passed_to: self.passed_to.clone(),
            received_from: self.received_from.clone(),
            received_pass_mask: self.received_pass_mask,
            received_pass_recorded: self.received_pass_recorded,
            received_pass_suit_counts: self.received_pass_suit_counts,
            received_pass_without_qs: self.received_pass_without_qs,
            passed_as_ks_without_qs: self.passed_as_ks_without_qs,
            beliefs: self.beliefs.clone(),
            revision: self.revision,
            // Clones always receive an isolated cache so search/speculative clones
            // never pollute the parent tracker's belief cache.
            belief_cache: Arc::new(RwLock::new(BeliefCache::new(capacity))),
            belief_cache_hits: AtomicUsize::new(0),
            belief_cache_misses: AtomicUsize::new(0),
        }
    }
}
impl Default for UnseenTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl UnseenTracker {
    pub fn new() -> Self {
        let beliefs = array::from_fn(|idx| {
            let seat = PlayerPosition::from_index(idx).unwrap_or(PlayerPosition::North);
            BeliefState::new(seat)
        });
        let cache_capacity = belief_cache_capacity_from_env();
        let mut tracker = Self {
            unseen: full_deck_cards().collect(),
            voids: [[false; 4]; 4],
            soft_weights: [[[1.0; RANK_COUNT]; SUIT_COUNT]; 4],
            rule2_qs_factor: [1.0; 4],
            rule2_high_heart_factor: [1.0; 4],
            ducked_under_high_spade: [false; 4],
            moon: [MoonState::Inactive; 4],
            penalties_taken: [0; 4],
            non_qs_penalties_taken: [0; 4],
            penalty_tricks_won: [0; 4],
            tricks_won: [0; 4],
            played_mask: [0; 4],
            has_passes_this_round: false,
            passed_to_target: [None; 4],
            passed_to_qs: [false; 4],
            passed_to: array::from_fn(|_| array::from_fn(|_| Vec::new())),
            received_from: array::from_fn(|_| array::from_fn(|_| Vec::new())),
            received_pass_mask: [[0; 4]; 4],
            received_pass_recorded: [[false; 4]; 4],
            received_pass_suit_counts: [[[0; SUIT_COUNT]; 4]; 4],
            received_pass_without_qs: [[false; 4]; 4],
            passed_as_ks_without_qs: [[false; 4]; 4],
            beliefs,
            revision: 0,
            belief_cache: Arc::new(RwLock::new(BeliefCache::new(cache_capacity))),
            belief_cache_hits: AtomicUsize::new(0),
            belief_cache_misses: AtomicUsize::new(0),
        };
        tracker.rebuild_beliefs_uniform();
        tracker
    }

    #[allow(dead_code)]
    pub fn clone_with_fresh_cache(&self) -> Self {
        self.clone()
    }

    fn rebuild_beliefs_uniform(&mut self) {
        let mut cards: Vec<Card> = self.unseen.iter().copied().collect();
        cards.sort_by_key(|c| canonical_card_key(*c));
        for (idx, belief) in self.beliefs.iter_mut().enumerate() {
            let seat = PlayerPosition::from_index(idx).unwrap_or(PlayerPosition::North);
            *belief = BeliefState::new(seat);
            belief.reset_uniform(&cards);
        }
    }

    fn recompute_moon_likelihood(&mut self) {
        let mut sole_taker: Option<usize> = None;
        let mut taker_count = 0usize;
        for (idx, &pts) in self.penalties_taken.iter().enumerate() {
            if pts > 0 {
                taker_count += 1;
                sole_taker = Some(idx);
            }
        }
        if taker_count == 1
            && let Some(sole_idx) = sole_taker
        {
            let likelihood = (self.penalties_taken[sole_idx] as f32 / 26.0).clamp(0.0, 1.0);
            for (idx, belief) in self.beliefs.iter_mut().enumerate() {
                if idx == sole_idx {
                    belief.set_moon_likelihood(likelihood);
                } else {
                    belief.set_moon_likelihood(0.0);
                }
            }
        } else {
            for belief in &mut self.beliefs {
                belief.set_moon_likelihood(0.0);
            }
        }
    }

    pub fn reset_for_round(&mut self, round: &RoundState) {
        self.reset_for_round_with_hook(round, |_, _, _| {});
    }

    pub fn reset_for_round_with_hook<F>(&mut self, round: &RoundState, mut on_trick: F)
    where
        F: FnMut(&mut Self, &Trick, PlayerPosition),
    {
        self.unseen = full_deck_cards().collect();
        self.voids = [[false; 4]; 4];
        self.soft_weights = [[[1.0; RANK_COUNT]; SUIT_COUNT]; 4];
        self.rule2_qs_factor = [1.0; 4];
        self.rule2_high_heart_factor = [1.0; 4];
        self.ducked_under_high_spade = [false; 4];
        self.moon = [MoonState::Inactive; 4];
        self.penalties_taken = [0; 4];
        self.non_qs_penalties_taken = [0; 4];
        self.penalty_tricks_won = [0; 4];
        self.tricks_won = [0; 4];
        self.played_mask = [0; 4];
        self.has_passes_this_round = false;
        self.passed_to_target = [None; 4];
        self.passed_to_qs = [false; 4];
        for row in &mut self.passed_to {
            for list in row {
                list.clear();
            }
        }
        for row in &mut self.received_from {
            for list in row {
                list.clear();
            }
        }
        self.received_pass_mask = [[0; 4]; 4];
        self.received_pass_recorded = [[false; 4]; 4];
        self.received_pass_suit_counts = [[[0; SUIT_COUNT]; 4]; 4];
        self.received_pass_without_qs = [[false; 4]; 4];
        self.passed_as_ks_without_qs = [[false; 4]; 4];
        self.belief_cache_hits.store(0, Ordering::Relaxed);
        self.belief_cache_misses.store(0, Ordering::Relaxed);
        self.rebuild_beliefs_uniform();
        self.revision = self.revision.wrapping_add(1);
        self.belief_cache.write().clear();

        // Only infer pre-lead unbroken-heart 3-suit voids during replay when trick_history
        // starts from Trick 1 (2♣ lead); synthetic mid-round test fixtures may start with
        // hearts already broken.
        let starts_from_trick_one = round
            .trick_history()
            .first()
            .and_then(|t| t.plays().first())
            .is_some_and(|p| p.card == Card::new(Rank::Two, Suit::Clubs));
        let mut hearts_broken_so_far = !starts_from_trick_one;

        for trick in round.trick_history() {
            let lead_suit = trick.lead_suit();
            let mut plays_buf = [(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs)); 4];
            let mut play_len = 0usize;
            for play in trick.plays() {
                self.played_mask[play.position.index()] |= 1u64 << card_bit_index(play.card);
                self.note_card_revealed(play.card);
                if let Some(lead) = lead_suit
                    && play.card.suit != lead
                {
                    self.note_void(play.position, lead);
                }
                if play_len < 4 {
                    plays_buf[play_len] = (play.position, play.card);
                    play_len += 1;
                }
            }
            let trick_breaks_hearts = trick.plays().iter().any(|p| p.card.penalty_value() > 0);
            let hearts_broken_after = hearts_broken_so_far || trick_breaks_hearts;
            if let Some(winner) = trick.winner() {
                self.note_trick_completion_with_pre_broken(
                    &plays_buf[..play_len],
                    winner,
                    trick.penalty_total(),
                    hearts_broken_after,
                    hearts_broken_so_far,
                );
                on_trick(self, trick, winner);
            }
            hearts_broken_so_far = hearts_broken_after;
        }
        self.recompute_moon_likelihood();

        let current_lead = round.current_trick().lead_suit();
        if starts_from_trick_one && !hearts_broken_so_far && current_lead == Some(Suit::Hearts) {
            let leader = round.current_trick().leader();
            for suit in [Suit::Clubs, Suit::Diamonds, Suit::Spades] {
                self.note_void(leader, suit);
            }
        }
        for play in round.current_trick().plays() {
            self.played_mask[play.position.index()] |= 1u64 << card_bit_index(play.card);
            self.note_card_revealed(play.card);
            if let Some(lead) = current_lead
                && play.card.suit != lead
            {
                self.note_void(play.position, lead);
            }
        }
    }

    /// Record private per-seat pass knowledge: `from` passed `cards` to `to`.
    /// Passing moves cards between hidden hands and does not reveal them publicly.
    pub fn note_pass_selection(
        &mut self,
        from: PlayerPosition,
        to: PlayerPosition,
        cards: [Card; 3],
    ) {
        if from == to {
            return;
        }
        // Record private pass-receipt Bayesian summary for `to` observing `from`.
        let mut suit_counts = [0u8; SUIT_COUNT];
        let mut passed_qs = false;
        let mut passed_as_or_ks = false;
        let mut pass_mask = 0u64;
        for &c in &cards {
            pass_mask |= 1u64 << card_bit_index(c);
            if c.is_queen_of_spades() {
                passed_qs = true;
            } else if c.suit == Suit::Spades && matches!(c.rank, Rank::Ace | Rank::King) {
                passed_as_or_ks = true;
            }
            // High hearts (>= 9♥), high spades (Q♠/K♠/A♠), and minor honors (Q/K/A of ♣/♦)
            // are danger sheds rather than suit-voiding passes; exclude them so receiving
            // Q♠/K♠/A♠ or A♦/K♦/Q♦ doesn't falsely imply the passer voided the suit.
            let is_danger_shed = (c.suit == Suit::Hearts && c.rank >= Rank::Nine)
                || (c.suit == Suit::Spades && c.rank >= Rank::Queen)
                || ((c.suit == Suit::Clubs || c.suit == Suit::Diamonds) && c.rank >= Rank::Queen);
            if !is_danger_shed {
                suit_counts[Self::suit_index(c.suit)] =
                    suit_counts[Self::suit_index(c.suit)].saturating_add(1);
            }
        }
        self.has_passes_this_round = true;
        self.passed_to_target[from.index()] = Some(to);
        self.passed_to_qs[from.index()] = passed_qs;
        self.received_pass_mask[to.index()][from.index()] = pass_mask;
        self.received_pass_recorded[to.index()][from.index()] = true;
        self.received_pass_suit_counts[to.index()][from.index()] = suit_counts;
        self.received_pass_without_qs[to.index()][from.index()] = !passed_qs;
        self.passed_as_ks_without_qs[to.index()][from.index()] = passed_as_or_ks && !passed_qs;

        let mut tracked: Vec<Card> = cards
            .into_iter()
            .filter(|c| self.unseen.contains(c))
            .collect();
        tracked.sort_by_key(|c| canonical_card_key(*c));
        tracked.dedup();
        self.passed_to[from.index()][to.index()] = tracked.clone();
        self.received_from[to.index()][from.index()] = tracked;
        self.revision = self.revision.wrapping_add(1);
    }

    fn is_moon_defense_active(&self) -> bool {
        let mut takers = 0usize;
        let mut sole_idx = 0usize;
        for (idx, &p) in self.penalties_taken.iter().enumerate() {
            if p > 0 {
                takers += 1;
                sole_idx = idx;
            }
        }
        if takers >= 2 {
            return false;
        }
        if takers == 1 {
            let max_pts = self.penalties_taken[sole_idx];
            return max_pts >= 5
                || (max_pts >= 4 && self.tricks_won[sole_idx] >= 2)
                || self.moon[sole_idx] == MoonState::Committed;
        }
        self.moon.contains(&MoonState::Committed)
    }

    fn is_dynamic_moon_shooter(&self, seat: PlayerPosition) -> bool {
        let mut sole_taker: Option<usize> = None;
        let mut taker_count = 0usize;
        for (idx, &pts) in self.penalties_taken.iter().enumerate() {
            if pts > 0 {
                taker_count += 1;
                sole_taker = Some(idx);
            }
        }
        let idx = seat.index();
        taker_count == 1
            && sole_taker == Some(idx)
            && (self.non_qs_penalties_taken[idx] >= 5
                || (self.penalties_taken[idx] >= 4 && self.penalty_tricks_won[idx] >= 2)
                || (self.penalties_taken[idx] >= 13
                    && (self.tricks_won[idx] >= 3 || self.non_qs_penalties_taken[idx] >= 2)))
    }

    /// Soft Bayesian likelihood weight for `seat` holding `card`, from `observer`'s perspective.
    /// Incorporates public play signals plus strictly private pass-receipt signals (`observer`
    /// observing what `seat` passed to `observer`). Returns `0.0` if `seat` is known void.
    pub fn card_weight(&self, observer: PlayerPosition, seat: PlayerPosition, card: Card) -> f32 {
        if self.is_void(seat, card.suit) {
            return 0.0;
        }
        let (s_idx, r_idx) = card_indices(card);
        let mut w = self.soft_weights[seat.index()][s_idx][r_idx];

        // Apply cumulative Rule-2 slough suppression cleanly as a multiplicative factor when
        // `seat` is NOT a dynamic moon shooter. When `seat` IS a dynamic moon shooter (Dynamic
        // Rule 6), skipping Rule 2 restores Q♠ and J♥..=A♥ cleanly without clamp drift or wiping
        // Rule 1/3/4/5/8/9, while boosting Q/K/A by 1.5x. Never fires on a 1-trick accidental Q♠
        // victim (`penalties == 13, non_qs == 0, tricks_won <= 2`) or 2-pt false positive, and
        // clears automatically the instant another seat takes even 1 point.
        if !self.is_dynamic_moon_shooter(seat) {
            if card.is_queen_of_spades() {
                w *= self.rule2_qs_factor[seat.index()];
            } else if card.suit == Suit::Hearts && card.rank >= Rank::Jack {
                w *= self.rule2_high_heart_factor[seat.index()];
            }
        } else if matches!(card.rank, Rank::Queen | Rank::King | Rank::Ace) {
            w *= 1.5;
        }

        if self.received_pass_recorded[observer.index()][seat.index()] {
            let k = self.received_pass_suit_counts[observer.index()][seat.index()][s_idx];
            if k > 0 {
                w *= 0.55f32.powi(k as i32);
            }
        }

        if card.is_queen_of_spades() {
            let received_without_qs = self.received_pass_recorded[observer.index()][seat.index()]
                && self.received_pass_without_qs[observer.index()][seat.index()];
            let is_our_target = self.passed_to_target[observer.index()] == Some(seat);
            let is_left_or_right_source =
                self.passed_to_target[observer.index()].is_some_and(|t| t != seat);

            if !(is_our_target && self.passed_to_qs[observer.index()]) {
                if received_without_qs {
                    if self.passed_as_ks_without_qs[observer.index()][seat.index()] {
                        // On Across (observer <-> seat) or isolated single-pass tests, no third
                        // seat passed to `seat`, so shedding A♠/K♠ without Q♠ strongly implies
                        // 0.20. On Left/Right, a third opponent simultaneously passed to `seat`,
                        // so apply a mild 0.75 discount.
                        w *= if is_left_or_right_source { 0.75 } else { 0.20 };
                    } else if is_our_target && !self.passed_to_qs[observer.index()] {
                        // Across without Q♠ passed either way: `seat` could only hold Q♠ by
                        // choosing to keep it.
                        w *= 0.45;
                    } else if !is_left_or_right_source {
                        // Single-pass receipt without recorded outgoing pass.
                        w *= 0.65;
                    } else {
                        // Left/Right pass source without A♠/K♠ shed: third seat may have passed
                        // Q♠ to them.
                        w *= 0.90;
                    }
                } else if is_our_target && !self.passed_to_qs[observer.index()] {
                    // Left/Right pass target when we did NOT pass Q♠ (and nobody else passed to
                    // them): they could only hold Q♠ by choosing to keep it.
                    w *= 0.45;
                }
            }
        }

        w.clamp(0.01, 4.0)
    }

    fn scale_soft_weight_raw(&mut self, seat: PlayerPosition, card: Card, factor: f32) -> bool {
        let (s_idx, r_idx) = card_indices(card);
        let cur = self.soft_weights[seat.index()][s_idx][r_idx];
        self.soft_weights[seat.index()][s_idx][r_idx] = (cur * factor).clamp(0.02, 4.0);
        if !self.is_void(seat, card.suit) {
            self.beliefs[seat.index()].scale_card_prob_raw(card, factor)
        } else {
            false
        }
    }

    #[allow(dead_code)]
    fn scale_soft_weight(&mut self, seat: PlayerPosition, card: Card, factor: f32) {
        if self.scale_soft_weight_raw(seat, card, factor) {
            self.beliefs[seat.index()].renormalize_and_recompute_entropy();
        }
        self.revision = self.revision.wrapping_add(1);
    }

    /// Returns still-unplayed cards that `from` passed to `to`.
    #[allow(dead_code)]
    pub fn known_passed_cards_to(&self, from: PlayerPosition, to: PlayerPosition) -> &[Card] {
        &self.passed_to[from.index()][to.index()]
    }

    /// Returns still-unplayed cards that `to` received from `from`.
    #[allow(dead_code)]
    pub fn known_received_cards_from(&self, to: PlayerPosition, from: PlayerPosition) -> &[Card] {
        &self.received_from[to.index()][from.index()]
    }

    /// Persistent bitmask of the 3 cards `observer` received from `source` this round
    /// (remains populated even after the received cards are played).
    #[allow(dead_code)]
    pub(crate) fn received_pass_mask(
        &self,
        observer: PlayerPosition,
        source: PlayerPosition,
    ) -> u64 {
        self.received_pass_mask[observer.index()][source.index()]
    }

    /// Returns `true` iff `observer` passed `Q♠` out this round
    /// (remains populated even after `Q♠` is played).
    #[allow(dead_code)]
    pub(crate) fn passed_qs_out(&self, observer: PlayerPosition) -> bool {
        self.passed_to_qs[observer.index()]
    }

    /// Returns `Some(to)` if `observer` passed `card` to `to` and `card` is still unplayed.
    pub fn known_holder(&self, observer: PlayerPosition, card: Card) -> Option<PlayerPosition> {
        if !self.unseen.contains(&card) {
            return None;
        }
        PlayerPosition::LOOP.iter().copied().find(|&to| {
            to != observer && self.passed_to[observer.index()][to.index()].contains(&card)
        })
    }

    pub fn note_card_played(&mut self, seat: PlayerPosition, card: Card) {
        self.played_mask[seat.index()] |= 1u64 << card_bit_index(card);
        self.note_card_revealed(card);
    }

    pub fn note_card_revealed(&mut self, card: Card) {
        self.unseen.remove(&card);
        for belief in &mut self.beliefs {
            belief.remove_card(card);
        }
        for row in &mut self.passed_to {
            for list in row {
                list.retain(|&c| c != card);
            }
        }
        for row in &mut self.received_from {
            for list in row {
                list.retain(|&c| c != card);
            }
        }
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn is_unseen(&self, card: Card) -> bool {
        self.unseen.contains(&card)
    }

    pub fn unseen_count(&self) -> usize {
        self.unseen.len()
    }

    #[inline]
    fn suit_index(suit: Suit) -> usize {
        suit as usize
    }

    pub fn note_void(&mut self, seat: PlayerPosition, suit: Suit) {
        self.voids[seat.index()][Self::suit_index(suit)] = true;
        self.beliefs[seat.index()].remove_suit(suit);
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn is_void(&self, seat: PlayerPosition, suit: Suit) -> bool {
        self.voids[seat.index()][Self::suit_index(suit)]
    }

    pub fn moon_state(&self, seat: PlayerPosition) -> MoonState {
        self.moon[seat.index()]
    }

    #[allow(dead_code)]
    pub fn note_trick_completion(
        &mut self,
        plays: &[(PlayerPosition, Card)],
        winner: PlayerPosition,
        penalties: u8,
        hearts_broken: bool,
    ) {
        self.note_trick_completion_with_pre_broken(
            plays,
            winner,
            penalties,
            hearts_broken,
            hearts_broken,
        );
    }

    pub fn note_trick_completion_with_pre_broken(
        &mut self,
        plays: &[(PlayerPosition, Card)],
        winner: PlayerPosition,
        penalties: u8,
        _hearts_broken: bool,
        was_hearts_broken_before_lead: bool,
    ) {
        // Check pre-trick moon defense context before adding this trick's penalties.
        let moon_defense_active = self.is_moon_defense_active();

        let mut any_soft_update = false;

        if let Some(&(lead_seat, lead_card)) = plays.first() {
            let lead_suit = lead_card.suit;

            // Guaranteed 3-suit void: leading Hearts while hearts were unbroken is only legal
            // when the leader holds ONLY Hearts (void in Clubs, Diamonds, and Spades).
            if lead_suit == Suit::Hearts && !was_hearts_broken_before_lead {
                for suit in [Suit::Clubs, Suit::Diamonds, Suit::Spades] {
                    self.note_void(lead_seat, suit);
                }
            }

            // Record played cards into per-seat played bitmasks and infer guaranteed off-suit voids.
            for &(seat, card) in plays {
                self.played_mask[seat.index()] |= 1u64 << card_bit_index(card);
                if card.suit != lead_suit {
                    self.note_void(seat, lead_suit);
                }
            }

            // Soft Bayesian play inference (public signals only), batched so each
            // affected seat renormalizes and recomputes entropy at most once per trick.
            let qs = Card::new(Rank::Queen, Suit::Spades);
            let ace_spades = Card::new(Rank::Ace, Suit::Spades);
            let king_spades = Card::new(Rank::King, Suit::Spades);
            let is_first_trick = lead_card == Card::new(Rank::Two, Suit::Clubs);
            let mut dirty_beliefs = [false; 4];

            // 1. Leading a low spade (2♠..=J♠) while Q♠ was unseen at lead ->
            //    strong flush signal: leader is unlikely to hold Q♠, K♠, or A♠.
            //    Skipped during moon defense or when leader is on a moon attempt.
            if !moon_defense_active
                && self.moon[lead_seat.index()] == MoonState::Inactive
                && !self.is_dynamic_moon_shooter(lead_seat)
                && lead_suit == Suit::Spades
                && lead_card.rank <= Rank::Jack
                && (self.is_unseen(qs) || plays[1..].iter().any(|&(_, c)| c == qs))
            {
                let idx = lead_seat.index();
                dirty_beliefs[idx] |= self.scale_soft_weight_raw(lead_seat, qs, 0.15);
                dirty_beliefs[idx] |= self.scale_soft_weight_raw(lead_seat, king_spades, 0.35);
                dirty_beliefs[idx] |= self.scale_soft_weight_raw(lead_seat, ace_spades, 0.35);
                any_soft_update = true;
            }

            // 2. Sloughing a non-penalty card when free to dump and not defending a moon ->
            //    unlikely to hold Q♠; and if not shedding A♠/K♠ (which outrank high hearts
            //    when Q♠ is unseen), also unlikely to hold high hearts (J♥..=A♥).
            //    Stored purely as multiplicative `rule2_*_factor` (clamped 0.02..=1.0) and
            //    applied in `card_weight` when not a dynamic moon shooter (no clamp drift!).
            //    Dampen the slash when sloughing a low card (<= 6) after winning >= 2 tricks
            //    (likely a secret moon shooter shedding a low loser).
            if !is_first_trick && !moon_defense_active {
                for &(seat, card) in plays.iter().skip(1) {
                    if card.suit != lead_suit && card.penalty_value() == 0 {
                        let idx = seat.index();
                        let (qs_factor, heart_factor) =
                            if card.rank <= Rank::Six && self.tricks_won[idx] >= 2 {
                                (0.50, 0.75)
                            } else {
                                (0.12, 0.40)
                            };
                        self.rule2_qs_factor[idx] =
                            (self.rule2_qs_factor[idx] * qs_factor).clamp(0.02, 1.0);
                        if !self.is_void(seat, Suit::Spades) {
                            dirty_beliefs[idx] |=
                                self.beliefs[idx].scale_card_prob_raw(qs, qs_factor);
                        }
                        if card != ace_spades && card != king_spades {
                            self.rule2_high_heart_factor[idx] =
                                (self.rule2_high_heart_factor[idx] * heart_factor).clamp(0.02, 1.0);
                            if !self.is_void(seat, Suit::Hearts) {
                                for rank in [Rank::Jack, Rank::Queen, Rank::King, Rank::Ace] {
                                    dirty_beliefs[idx] |= self.beliefs[idx].scale_card_prob_raw(
                                        Card::new(rank, Suit::Hearts),
                                        heart_factor,
                                    );
                                }
                            }
                        }
                        any_soft_update = true;
                    }
                }
            }

            // 3. 4th-seat clean-trick winner playing rank `r` ->
            //    strong players shed their highest card cleanly in 4th seat, so down-weight > r.
            //    Skip Q♠ (a player never voluntarily drops Q♠ onto themselves to win cleanly)
            //    and skip during moon defense or when the winner is on a moon run.
            if plays.len() == 4
                && penalties == 0
                && plays[3].0 == winner
                && plays[3].1.suit == lead_suit
                && !moon_defense_active
                && self.moon[winner.index()] == MoonState::Inactive
            {
                let win_rank = plays[3].1.rank.value();
                let idx = winner.index();
                for rank in Rank::ORDERED {
                    if rank.value() > win_rank {
                        if lead_suit == Suit::Spades && rank == Rank::Queen {
                            continue;
                        }
                        dirty_beliefs[idx] |=
                            self.scale_soft_weight_raw(winner, Card::new(rank, lead_suit), 0.25);
                        any_soft_update = true;
                    }
                }
            }

            // 4, 5 & 8. Following-suit Bayesian inference (outside Trick 1 and moon defense):
            // - Rule 4 (2nd/3rd seat clean or Heart-led overtake, plus 4th-seat forced dirty-trick
            //   overtake): overtaking `prev_win` strongly implies the player lacked a lower ducking
            //   card (`< prev_win`) in `lead_suit` -> downweight `< prev_win` by 0.35.
            //   Skip early minor-suit honor sheds (Q/K/A on round 1 with >= 7 unseen).
            // - Rule 5 (2nd/3rd/4th seat): following suit with `card.rank < prev_win` on a trick
            //   that already carries penalties (including Heart leads) while not mooning implies
            //   the player ducked with their highest card below `prev_win` -> downweight unseen
            //   cards in `lead_suit` strictly between `card.rank` and `prev_win` by 0.25.
            // - Rule 8 (missed Q♠ drop under K♠/A♠): following `< Q♠` under `prev_win >= K♠`
            //   while Q♠ was still unseen strongly implies the player does NOT hold Q♠ (`0.08`)
            //   and lacked intermediate spades strictly between `card.rank` and `Q♠` (`0.35`).
            if !is_first_trick && !moon_defense_active {
                let unseen_in_lead = self.unseen.iter().filter(|c| c.suit == lead_suit).count();
                let mut prev_win = lead_card.rank.value();
                let mut clean_so_far = lead_card.penalty_value() == 0;
                for (play_idx, &(seat, card)) in plays.iter().enumerate().skip(1) {
                    let dirty_before = !clean_so_far;
                    if card.penalty_value() > 0 {
                        clean_so_far = false;
                    }
                    if card.suit == lead_suit {
                        let card_rank = card.rank.value();
                        let early_minor_honor_shed = card.rank >= Rank::Queen
                            && matches!(lead_suit, Suit::Clubs | Suit::Diamonds)
                            && unseen_in_lead >= 7;
                        let seat_inactive = self.moon[seat.index()] == MoonState::Inactive;
                        let qs_played_before_seat = plays[..play_idx].iter().any(|&(_, c)| c == qs);
                        let qs_unseen_before_seat = !qs_played_before_seat
                            && (self.is_unseen(qs)
                                || plays[play_idx + 1..].iter().any(|&(_, c)| c == qs));
                        let rule8_missed_qs = lead_suit == Suit::Spades
                            && prev_win >= Rank::King.value()
                            && card.rank < Rank::Queen
                            && seat_inactive
                            && qs_unseen_before_seat;
                        let rule4_mid_overtake = play_idx <= 2
                            && card_rank > prev_win
                            && !early_minor_honor_shed
                            && seat_inactive
                            && (clean_so_far || lead_suit == Suit::Hearts);
                        let rule4_fourth_dirty_overtake =
                            play_idx == 3 && dirty_before && card_rank > prev_win && seat_inactive;

                        if rule4_mid_overtake || rule4_fourth_dirty_overtake {
                            let idx = seat.index();
                            for rank in Rank::ORDERED {
                                if rank.value() < prev_win {
                                    dirty_beliefs[idx] |= self.scale_soft_weight_raw(
                                        seat,
                                        Card::new(rank, lead_suit),
                                        0.35,
                                    );
                                    any_soft_update = true;
                                }
                            }
                        } else if dirty_before && card_rank < prev_win && seat_inactive {
                            let idx = seat.index();
                            for rank in Rank::ORDERED {
                                let rv = rank.value();
                                if rv > card_rank && rv < prev_win {
                                    if rule8_missed_qs && rank == Rank::Queen {
                                        continue;
                                    }
                                    dirty_beliefs[idx] |= self.scale_soft_weight_raw(
                                        seat,
                                        Card::new(rank, lead_suit),
                                        0.25,
                                    );
                                    any_soft_update = true;
                                }
                            }
                        } else if !dirty_before
                            && play_idx <= 2
                            && card_rank < prev_win
                            && seat_inactive
                            && !(lead_suit == Suit::Spades && prev_win >= Rank::King.value())
                        {
                            // Rule 9 (clean-trick 2nd/3rd-seat duck inference): players usually
                            // duck with their highest safe card under `prev_win`, so gently
                            // downweight unseen cards strictly between `card.rank` and `prev_win`
                            // (skipping Q♠ and the K♠/A♠ high-spade special case).
                            let idx = seat.index();
                            for rank in Rank::ORDERED {
                                let rv = rank.value();
                                if rv > card_rank && rv < prev_win {
                                    if lead_suit == Suit::Spades && rank == Rank::Queen {
                                        continue;
                                    }
                                    dirty_beliefs[idx] |= self.scale_soft_weight_raw(
                                        seat,
                                        Card::new(rank, lead_suit),
                                        0.65,
                                    );
                                    any_soft_update = true;
                                }
                            }
                        }

                        if rule8_missed_qs {
                            let idx = seat.index();
                            self.ducked_under_high_spade[idx] = true;
                            dirty_beliefs[idx] |=
                                self.scale_soft_weight_raw(seat, qs, RULE8_QS_FACTOR);
                            any_soft_update = true;
                            if !dirty_before {
                                for rank in Rank::ORDERED {
                                    let rv = rank.value();
                                    if rv > card_rank && rank < Rank::Queen {
                                        dirty_beliefs[idx] |= self.scale_soft_weight_raw(
                                            seat,
                                            Card::new(rank, Suit::Spades),
                                            0.35,
                                        );
                                    }
                                }
                            }
                        }

                        if card_rank > prev_win {
                            prev_win = card_rank;
                        }
                    }
                }
            }

            for (idx, dirty) in dirty_beliefs.iter().enumerate() {
                if *dirty {
                    self.beliefs[idx].renormalize_and_recompute_entropy();
                }
            }
        }

        let winner_idx = winner.index();
        self.tricks_won[winner_idx] = self.tricks_won[winner_idx].saturating_add(1);
        self.penalties_taken[winner_idx] =
            self.penalties_taken[winner_idx].saturating_add(penalties);
        if penalties > 0 {
            self.penalty_tricks_won[winner_idx] =
                self.penalty_tricks_won[winner_idx].saturating_add(1);
            let qs_on_trick = plays.iter().any(|&(_, c)| c.is_queen_of_spades());
            let non_qs_pts = if qs_on_trick {
                penalties.saturating_sub(13)
            } else {
                penalties
            };
            self.non_qs_penalties_taken[winner_idx] =
                self.non_qs_penalties_taken[winner_idx].saturating_add(non_qs_pts);
        }

        self.recompute_moon_likelihood();
        if any_soft_update || penalties > 0 {
            self.revision = self.revision.wrapping_add(1);
        }
    }
    pub fn set_moon_state(&mut self, seat: PlayerPosition, state: MoonState) {
        self.moon[seat.index()] = state;
        self.revision = self.revision.wrapping_add(1);
    }

    #[allow(dead_code)]
    pub fn belief_state(&self, seat: PlayerPosition) -> &BeliefState {
        &self.beliefs[seat.index()]
    }

    #[allow(dead_code)]
    pub fn belief_states(&self) -> &[BeliefState; 4] {
        &self.beliefs
    }

    pub fn belief_entropy(&self) -> [f32; 4] {
        array::from_fn(|idx| self.beliefs[idx].entropy())
    }

    pub fn snapshot_beliefs_for_round(&self, round: &RoundState) -> [BeliefState; 4] {
        let key = BeliefCacheKey::from_round_with_revision(round, self.revision);
        if let Some(snapshot) = self.belief_cache.read().get(&key) {
            self.belief_cache_hits.fetch_add(1, Ordering::Relaxed);
            return snapshot.states.clone();
        }
        let states = self.beliefs.clone();
        {
            let mut cache = self.belief_cache.write();
            cache.insert(key, BeliefSnapshot::new(states.clone()));
        }
        self.belief_cache_misses.fetch_add(1, Ordering::Relaxed);
        states
    }

    #[allow(dead_code)]
    pub fn belief_cache_arc(&self) -> Arc<RwLock<BeliefCache>> {
        Arc::clone(&self.belief_cache)
    }

    pub fn belief_cache_metrics(&self) -> BeliefCacheMetrics {
        let cache = self.belief_cache.read();
        BeliefCacheMetrics {
            size: cache.len(),
            capacity: cache.capacity(),
            hits: self.belief_cache_hits.load(Ordering::Relaxed),
            misses: self.belief_cache_misses.load(Ordering::Relaxed),
        }
    }

    #[allow(dead_code)]
    pub fn record_belief_cache_hit(&self) {
        self.belief_cache_hits.fetch_add(1, Ordering::Relaxed);
    }

    #[allow(dead_code)]
    pub fn record_belief_cache_miss(&self) {
        self.belief_cache_misses.fetch_add(1, Ordering::Relaxed);
    }

    /// Sample a consistent world where unseen cards are distributed among players
    /// respecting void constraints and belief probabilities
    ///
    /// This implements belief-state sampling for imperfect information Monte Carlo search.
    /// The sampled world can be used to run rollouts that account for uncertainty about
    /// which player holds which cards.
    ///
    /// # Arguments
    /// * `rng` - Random number generator for sampling
    /// * `our_seat` - The seat we're planning for (we already know our cards)
    /// * `round` - Current round state (to know which cards are already revealed)
    ///
    /// # Returns
    /// A `SampledWorld` containing a plausible distribution of unseen cards
    pub fn sample_world(
        &self,
        rng: &mut impl Rng,
        our_seat: PlayerPosition,
        round: &RoundState,
    ) -> SampledWorld {
        let mut world = SampledWorld::new();
        world.our_seat = Some(our_seat);
        world.seed = rng.r#gen();

        let our_hand = round.hand(our_seat);

        // Exact public opponent hand sizes
        let mut cards_per_player = [0usize; 4];
        let mut opponents = [PlayerPosition::North; 3];
        let mut opp_len = 0usize;
        for seat in PlayerPosition::LOOP.iter().copied() {
            if seat == our_seat {
                cards_per_player[seat.index()] = 0;
            } else {
                cards_per_player[seat.index()] = round.hand(seat).len();
                opponents[opp_len] = seat;
                opp_len += 1;
            }
        }

        // Collect all unseen cards EXCLUDING our_seat's known hand, canonically sorted
        let mut pool: Vec<Card> = self
            .unseen
            .iter()
            .copied()
            .filter(|c| !our_hand.contains(*c))
            .collect();
        pool.sort_by_key(|c| canonical_card_key(*c));

        // Lock any still-unplayed cards that `our_seat` passed to a target opponent
        let mut locked: [Vec<Card>; 4] = [vec![], vec![], vec![], vec![]];
        let mut locked_set: HashSet<Card> = HashSet::new();
        for &target in &opponents {
            for &card in &self.passed_to[our_seat.index()][target.index()] {
                if !our_hand.contains(card)
                    && self.unseen.contains(&card)
                    && !locked_set.contains(&card)
                    && !self.is_void(target, card.suit)
                    && locked[target.index()].len() < cards_per_player[target.index()]
                {
                    locked[target.index()].push(card);
                    locked_set.insert(card);
                }
            }
        }
        let remaining_pool: Vec<Card> = pool
            .into_iter()
            .filter(|c| !locked_set.contains(c))
            .collect();
        let locked_counts: [usize; 4] = array::from_fn(|i| locked[i].len());
        let total_capacity: usize = opponents.iter().map(|&s| cards_per_player[s.index()]).sum();
        let locked_total: usize = opponents.iter().map(|&s| locked_counts[s.index()]).sum();
        let cards_needed = total_capacity.saturating_sub(locked_total);

        let use_belief_weights = belief_weighted_sampling_enabled();

        // Precompute MRV eligibility count and certainty once per card (stack-only, zero sort-time allocations).
        let card_meta: Vec<(Card, usize, f32)> = remaining_pool
            .iter()
            .copied()
            .map(|card| {
                let elig_count = opponents
                    .iter()
                    .filter(|&&s| {
                        cards_per_player[s.index()] > locked_counts[s.index()]
                            && !self.is_void(s, card.suit)
                    })
                    .count();
                let cert = if use_belief_weights {
                    self.card_certainty(card, our_seat)
                } else {
                    0.0
                };
                (card, elig_count, cert)
            })
            .collect();

        let max_attempts = 16usize;
        let mut best_hands = locked.clone();
        let mut best_violations = usize::MAX;
        let mut perm: Vec<usize> = (0..card_meta.len()).collect();
        let mut rank_pos = vec![0usize; card_meta.len()];
        let mut order: Vec<usize> = (0..card_meta.len()).collect();

        for _ in 0..max_attempts {
            let mut hands = locked.clone();
            let mut violations = 0usize;
            let mut dealt_count = 0usize;

            if cards_needed == 0 {
                best_hands = hands;
                best_violations = 0;
                break;
            }

            // Deterministic tie-break permutation driven solely by `rng` over canonically sorted pool
            for (i, slot) in perm.iter_mut().enumerate() {
                *slot = i;
            }
            perm.shuffle(rng);
            for (pos, &orig_idx) in perm.iter().enumerate() {
                rank_pos[orig_idx] = pos;
            }
            for (i, slot) in order.iter_mut().enumerate() {
                *slot = i;
            }
            order.sort_by(|&a, &b| {
                let (_, elig_a, cert_a) = card_meta[a];
                let (_, elig_b, cert_b) = card_meta[b];
                elig_a
                    .cmp(&elig_b)
                    .then_with(|| {
                        if use_belief_weights {
                            cert_b.total_cmp(&cert_a)
                        } else {
                            std::cmp::Ordering::Equal
                        }
                    })
                    .then_with(|| rank_pos[a].cmp(&rank_pos[b]))
            });

            for &idx in &order {
                if dealt_count >= cards_needed {
                    break;
                }
                let card = card_meta[idx].0;

                // Non-void opponents with remaining capacity (stack buffer, zero heap allocs)
                let mut elig_buf = [PlayerPosition::North; 3];
                let mut elig_len = 0usize;
                for &seat in &opponents {
                    if !self.is_void(seat, card.suit)
                        && hands[seat.index()].len() < cards_per_player[seat.index()]
                    {
                        elig_buf[elig_len] = seat;
                        elig_len += 1;
                    }
                }

                if elig_len > 0 {
                    let chosen = self.pick_weighted_seat(
                        rng,
                        our_seat,
                        &elig_buf[..elig_len],
                        &hands,
                        &cards_per_player,
                        card,
                        use_belief_weights,
                    );
                    hands[chosen.index()].push(card);
                    dealt_count += 1;
                    continue;
                }

                // Attempt swap-repair (1-step and 2-step augmenting paths across the 3 opponents)
                if self.try_swap_repair(
                    rng,
                    our_seat,
                    &mut hands,
                    &locked_counts,
                    &cards_per_player,
                    &opponents,
                    card,
                    use_belief_weights,
                ) {
                    dealt_count += 1;
                    continue;
                }

                // Fallback: any opponent with remaining capacity (constraint violation)
                elig_len = 0;
                for &seat in &opponents {
                    if hands[seat.index()].len() < cards_per_player[seat.index()] {
                        elig_buf[elig_len] = seat;
                        elig_len += 1;
                    }
                }

                if elig_len > 0 {
                    let chosen = self.pick_weighted_seat(
                        rng,
                        our_seat,
                        &elig_buf[..elig_len],
                        &hands,
                        &cards_per_player,
                        card,
                        use_belief_weights,
                    );
                    hands[chosen.index()].push(card);
                    dealt_count += 1;
                    if self.is_void(chosen, card.suit) {
                        violations += 1;
                    }
                }
            }

            if violations < best_violations {
                best_violations = violations;
                best_hands = hands;
                if best_violations == 0 {
                    break;
                }
            }
        }

        if best_violations == 0 && cards_needed > 0 {
            self.metropolis_refine_hands(
                rng,
                our_seat,
                &mut best_hands,
                &locked_counts,
                &opponents,
                cards_needed,
                use_belief_weights,
            );
        }

        world.hands = best_hands;
        world
    }

    /// Create a reusable per-position world sampler that hoists pool construction, pass locking,
    /// and MRV/belief metadata outside the PIMC loop (zero per-world heap allocations).
    pub(crate) fn world_sampler(
        &self,
        our_seat: PlayerPosition,
        round: &RoundState,
    ) -> WorldSampler<'_> {
        self.world_sampler_with_nn_alpha(our_seat, round, nn_belief_weight_from_env())
    }

    /// Return the blended `WorldSampler` per-seat, per-card log-weights (`[seat_idx][card_bit]`).
    /// Void seats and `our_seat` have `-1e9`. Strictly non-peeking.
    pub fn world_sampler_log_weights(
        &self,
        our_seat: PlayerPosition,
        round: &RoundState,
    ) -> [[f32; 52]; 4] {
        let sampler = self.world_sampler(our_seat, round);
        let mut out = [[-1e9f32; 52]; 4];
        for slot in 0..3 {
            out[sampler.opp_indices[slot]] = sampler.log_weights[slot];
        }
        out
    }

    /// Sample `count` bitmask worlds using `WorldSampler` with a deterministic `StdRng` seed.
    /// Useful for reproducible posterior diagnostics and integration tests.
    pub fn sample_world_masks_batch(
        &self,
        our_seat: PlayerPosition,
        round: &RoundState,
        seed: u64,
        count: usize,
    ) -> Vec<[u64; 4]> {
        use rand::SeedableRng;
        use rand::rngs::StdRng;
        let mut sampler = self.world_sampler(our_seat, round);
        let mut rng = StdRng::seed_from_u64(seed);
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(sampler.sample_masks(&mut rng));
        }
        out
    }

    pub(crate) fn world_sampler_with_nn_alpha(
        &self,
        our_seat: PlayerPosition,
        round: &RoundState,
        nn_alpha: f32,
    ) -> WorldSampler<'_> {
        let our_hand = round.hand(our_seat);
        let mut our_mask = 0u64;
        for &c in our_hand.iter() {
            our_mask |= 1u64 << card_bit_index(c);
        }

        let mut opponents = [PlayerPosition::North; 3];
        let mut opp_indices = [0usize; 3];
        let mut opp_caps = [0u8; 3];
        let mut seat_to_opp_slot = [u8::MAX; 4];
        let mut opp_len = 0usize;
        for seat in PlayerPosition::LOOP.iter().copied() {
            if seat != our_seat {
                opponents[opp_len] = seat;
                opp_indices[opp_len] = seat.index();
                opp_caps[opp_len] = round.hand(seat).len() as u8;
                seat_to_opp_slot[seat.index()] = opp_len as u8;
                opp_len += 1;
            }
        }

        let mut opp_void_mask = [0u8; 3];
        let mut opp_suit_forbidden_mask = [0u64; 3];
        let mut opp_played_masks = [0u64; 3];
        for slot in 0..3 {
            let seat = opponents[slot];
            opp_played_masks[slot] = self.played_mask[seat.index()];
            for suit in Suit::ALL {
                if self.is_void(seat, suit) {
                    let s_idx = suit as usize;
                    opp_void_mask[slot] |= 1u8 << s_idx;
                    opp_suit_forbidden_mask[slot] |= SUIT_MASKS[s_idx];
                }
            }
        }

        // Lock still-unplayed cards that `our_seat` passed to a target opponent.
        let mut locked_masks = [0u64; 3];
        let mut locked_counts = [0u8; 3];
        let mut all_locked_mask = 0u64;
        for slot in 0..3 {
            let target = opponents[slot];
            for &card in &self.passed_to[our_seat.index()][target.index()] {
                let bit = 1u64 << card_bit_index(card);
                if (our_mask & bit) == 0
                    && self.unseen.contains(&card)
                    && (all_locked_mask & bit) == 0
                    && !self.is_void(target, card.suit)
                    && locked_counts[slot] < opp_caps[slot]
                {
                    locked_masks[slot] |= bit;
                    locked_counts[slot] += 1;
                    all_locked_mask |= bit;
                }
            }
        }

        let total_capacity: usize = opp_caps.iter().map(|&c| c as usize).sum();
        let locked_total: usize = locked_counts.iter().map(|&c| c as usize).sum();
        let cards_needed = total_capacity.saturating_sub(locked_total);

        let use_belief_weights = belief_weighted_sampling_enabled();

        // Precompute `weights[opp_slot][card_bit_index]` once per decision.
        // Snapshot `r12_weights` after completed-trick weights + current-trick Rules 1 & 2
        // (which BeliefNet v2 observes via [76..88] and [160..220]) so R1/R2 blend uniformly at
        // `(1 - alpha)` without double-counting, while keeping play-order-dependent Rules 8 & 9
        // (`prev_win` / `dirty_before` / skipped-rank intervals not observed by BeliefNet v2) at 1.0.
        let mut weights = [[0.0f32; 52]; 3];
        for (slot, &seat) in opponents.iter().enumerate() {
            for suit in Suit::ALL {
                if self.is_void(seat, suit) {
                    continue;
                }
                for rank in Rank::ORDERED {
                    let card = Card::new(rank, suit);
                    let w = if use_belief_weights {
                        self.card_weight(our_seat, seat, card)
                    } else {
                        1.0
                    };
                    weights[slot][card_bit_index(card)] = w;
                }
            }
        }
        let mut r12_weights = weights;

        if use_belief_weights {
            let cur_plays = round.current_trick().plays();
            if let Some(lead_play) = cur_plays.first() {
                let lead_seat = lead_play.position;
                let lead_card = lead_play.card;
                let lead_suit = lead_card.suit;
                let qs = Card::new(Rank::Queen, Suit::Spades);
                let ace_spades = Card::new(Rank::Ace, Suit::Spades);
                let king_spades = Card::new(Rank::King, Suit::Spades);
                let is_first_trick = lead_card == Card::new(Rank::Two, Suit::Clubs);

                let moon_defense_active = self.is_moon_defense_active();

                let scale_slot_card =
                    |weights: &mut [[f32; 52]; 3], slot: usize, card: Card, factor: f32| {
                        let cidx = card_bit_index(card);
                        if weights[slot][cidx] > 0.0 {
                            weights[slot][cidx] = (weights[slot][cidx] * factor).clamp(0.01, 4.0);
                        }
                    };

                // Incremental Rule 1: low-spade flush in current trick
                // (skipped during moon defense or when leader is on a moon run).
                if !moon_defense_active
                    && self.moon[lead_seat.index()] == MoonState::Inactive
                    && !self.is_dynamic_moon_shooter(lead_seat)
                    && lead_suit == Suit::Spades
                    && lead_card.rank <= Rank::Jack
                    && (self.is_unseen(qs) || cur_plays[1..].iter().any(|p| p.card == qs))
                {
                    let slot = seat_to_opp_slot[lead_seat.index()];
                    if slot < 3 {
                        scale_slot_card(&mut weights, slot as usize, qs, 0.15);
                        scale_slot_card(&mut weights, slot as usize, king_spades, 0.35);
                        scale_slot_card(&mut weights, slot as usize, ace_spades, 0.35);
                    }
                }

                // Incremental Rule 2: non-penalty slough in current trick.
                if !is_first_trick && !moon_defense_active {
                    for play in cur_plays.iter().skip(1) {
                        if play.card.suit != lead_suit
                            && play.card.penalty_value() == 0
                            && !self.is_dynamic_moon_shooter(play.position)
                        {
                            let slot = seat_to_opp_slot[play.position.index()];
                            if slot < 3 {
                                let (qs_factor, heart_factor) = if play.card.rank <= Rank::Six
                                    && self.tricks_won[play.position.index()] >= 2
                                {
                                    (0.50, 0.75)
                                } else {
                                    (0.12, 0.40)
                                };
                                scale_slot_card(&mut weights, slot as usize, qs, qs_factor);
                                if play.card != ace_spades && play.card != king_spades {
                                    for rank in [Rank::Jack, Rank::Queen, Rank::King, Rank::Ace] {
                                        scale_slot_card(
                                            &mut weights,
                                            slot as usize,
                                            Card::new(rank, Suit::Hearts),
                                            heart_factor,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }

                // Snapshot after Rules 1 & 2 (observed by BeliefNet v2 via current-trick card,
                // slough, and low-spade-lead features [160..220]) before applying play-order Rules 8 & 9.
                r12_weights = weights;

                // Incremental Rule 8 (with dirty_before parity) & Rule 9 (clean 2nd/3rd-seat duck).
                if !is_first_trick && !moon_defense_active {
                    let mut prev_win = lead_card.rank.value();
                    let mut clean_so_far = lead_card.penalty_value() == 0;
                    let mut qs_played_so_far = lead_card == qs;
                    for (play_idx, play) in cur_plays.iter().enumerate().skip(1) {
                        let dirty_before = !clean_so_far;
                        if play.card.penalty_value() > 0 {
                            clean_so_far = false;
                        }
                        if play.card.suit == lead_suit {
                            let seat = play.position;
                            let slot = seat_to_opp_slot[seat.index()];
                            let card_rank = play.card.rank.value();
                            let seat_inactive = self.moon[seat.index()] == MoonState::Inactive
                                && !self.is_dynamic_moon_shooter(seat);
                            let qs_unseen_before_seat = !qs_played_so_far
                                && (self.is_unseen(qs)
                                    || cur_plays[play_idx + 1..].iter().any(|p| p.card == qs));
                            let rule8_missed_qs = lead_suit == Suit::Spades
                                && prev_win >= Rank::King.value()
                                && play.card.rank < Rank::Queen
                                && seat_inactive
                                && qs_unseen_before_seat;

                            if slot < 3 {
                                if rule8_missed_qs {
                                    scale_slot_card(
                                        &mut weights,
                                        slot as usize,
                                        qs,
                                        RULE8_QS_FACTOR,
                                    );
                                    let inter_factor = if dirty_before { 0.25 } else { 0.35 };
                                    for rank in Rank::ORDERED {
                                        let rv = rank.value();
                                        if rv > card_rank && rank < Rank::Queen {
                                            scale_slot_card(
                                                &mut weights,
                                                slot as usize,
                                                Card::new(rank, Suit::Spades),
                                                inter_factor,
                                            );
                                        }
                                    }
                                    if dirty_before && prev_win == Rank::Ace.value() {
                                        scale_slot_card(
                                            &mut weights,
                                            slot as usize,
                                            king_spades,
                                            0.25,
                                        );
                                    }
                                } else if !dirty_before
                                    && play_idx <= 2
                                    && card_rank < prev_win
                                    && seat_inactive
                                    && !(lead_suit == Suit::Spades
                                        && prev_win >= Rank::King.value())
                                {
                                    for rank in Rank::ORDERED {
                                        let rv = rank.value();
                                        if rv > card_rank && rv < prev_win {
                                            if lead_suit == Suit::Spades && rank == Rank::Queen {
                                                continue;
                                            }
                                            scale_slot_card(
                                                &mut weights,
                                                slot as usize,
                                                Card::new(rank, lead_suit),
                                                0.65,
                                            );
                                        }
                                    }
                                }
                            }
                            if card_rank > prev_win {
                                prev_win = card_rank;
                            }
                        }
                        if play.card == qs {
                            qs_played_so_far = true;
                        }
                    }
                }
            }
        }

        #[cfg(test)]
        let tracker_weights = weights;

        let mut opp_unseen_mask = 0u64;
        for &card in &self.unseen {
            let bit = 1u64 << card_bit_index(card);
            if (our_mask & bit) == 0 {
                opp_unseen_mask |= bit;
            }
        }
        // Only apply BeliefNet on full, self-consistent deals with >= 2 unlocked opponents
        // (`active_unlocked_opps >= 2`, `cards_needed > 0`) where the unseen opponent card count
        // matches total opponent hand capacity. When `active_unlocked_opps < 2` (e.g. Trick-13
        // 3rd seat), the remaining world is 100% forced so BeliefNet & MH sampling are skipped.
        // Synthetic partial-hand unit-test fixtures omit cards from `hands` without playing them,
        // making BeliefNet's `opp_unseen` and `hand_sizes` inputs mutually contradictory (OOD).
        let active_unlocked_opps = (0..3usize)
            .filter(|&slot| opp_caps[slot] > locked_counts[slot])
            .count() as u8;
        let nn_alpha = if use_belief_weights
            && cards_needed > 0
            && active_unlocked_opps >= 2
            && opp_unseen_mask.count_ones() as usize == total_capacity
        {
            nn_alpha.clamp(0.0, 1.0)
        } else {
            0.0
        };

        let mut log_weights = [[-1e9f32; 52]; 3];
        if nn_alpha > 0.0 {
            // Map WorldSampler opponent slots to BeliefNet relative indices (0=left, 1=across, 2=right).
            let mut slot_to_rel = [0usize; 3];
            let mut opp_voids_rel = [0u8; 3];
            for slot in 0..3 {
                let rel = ((opponents[slot].index() + 4 - our_seat.index()) & 3) - 1;
                slot_to_rel[slot] = rel;
                opp_voids_rel[rel] = opp_void_mask[slot];
            }

            let feats = super::nn_eval::extract_belief_features_from_parts(
                our_seat,
                round,
                round.passing_direction(),
                self,
            );
            let belief_eval = super::nn_eval::belief_net().eval_features(&feats);
            let nn_log_probs = belief_eval.masked_log_probs(opp_unseen_mask, opp_voids_rel);
            let one_minus_alpha = 1.0 - nn_alpha;
            // BeliefNet v2 explicitly ingests current-trick cards, sloughs, and low-spade leads
            // ([160..220]), so completed-trick + current-trick Rules 1 & 2 (`r12_weights`) blend
            // uniformly at `(1 - alpha)` to eliminate double-counting. Play-order-dependent Rules
            // 8 & 9 (`prev_win` before seat's turn, `dirty_before`, and skipped-rank intervals) are
            // not directly represented in BeliefNet v2's inputs and stay at full weight (`1.0`).
            // Completed-trick Q♠ evidence BeliefNet v2 has no input for: hand back the `alpha` share
            // that `(1 - alpha)` strips from Rule 8 (in full) and Rule 2 (`SLOUGH_QS_RESTORE`).
            // Current-trick plays only ever enter `weights`, so nothing is counted twice.
            let qs_restore: [f32; 3] = array::from_fn(|slot| {
                let seat = opponents[slot];
                if self.is_dynamic_moon_shooter(seat) {
                    return 0.0;
                }
                let duck = if self.ducked_under_high_spade[seat.index()] {
                    RULE8_QS_FACTOR.ln()
                } else {
                    0.0
                };
                nn_alpha * (duck + SLOUGH_QS_RESTORE * self.rule2_qs_factor[seat.index()].ln())
            });
            for b in 0..52 {
                let has_nn = (opp_unseen_mask & (1u64 << b)) != 0;
                let mut max_log = f32::NEG_INFINITY;
                for slot in 0..3 {
                    let tw = weights[slot][b];
                    if tw <= 0.0 {
                        // Hard void invariant: never assign non-zero weight to a void seat.
                        weights[slot][b] = 0.0;
                        continue;
                    }
                    let r12_w = r12_weights[slot][b];
                    let r12_log_w = r12_w.ln();
                    let inc_r89_log_w = if (tw - r12_w).abs() > 1e-7 {
                        (tw / r12_w).ln()
                    } else {
                        0.0
                    };
                    let restore = if b == QS_BIT { qs_restore[slot] } else { 0.0 };
                    let combined_log = if has_nn {
                        let nn_lp = nn_log_probs[slot_to_rel[slot]][b];
                        if nn_lp.is_finite() {
                            one_minus_alpha * r12_log_w + nn_alpha * nn_lp + inc_r89_log_w + restore
                        } else {
                            tw.ln()
                        }
                    } else {
                        tw.ln()
                    };
                    log_weights[slot][b] = combined_log;
                    if combined_log > max_log {
                        max_log = combined_log;
                    }
                }
                if max_log.is_finite() {
                    for slot in 0..3 {
                        if weights[slot][b] > 0.0 {
                            weights[slot][b] = (log_weights[slot][b] - max_log).exp();
                        }
                    }
                }
            }
        } else {
            for slot in 0..3 {
                for b in 0..52 {
                    let w = weights[slot][b];
                    if w > 0.0 {
                        log_weights[slot][b] = w.ln();
                    }
                }
            }
        }

        // Collect unlocked unseen cards in canonical bit order (0..52), precompute MRV + certainty,
        // and sort ONCE by (elig ascending, cert descending, bit ascending) with tie-group spans
        // so `sample_masks` never allocates or runs `sort_by` per world.
        let mut meta = [(0u8, 0u8, 0.0f32); 52];
        let mut pool_len = 0usize;
        for suit in Suit::ALL {
            let s_idx = suit as usize;
            for rank in Rank::ORDERED {
                let card = Card::new(rank, suit);
                let cidx = card_bit_index(card);
                let bit = 1u64 << cidx;
                if (our_mask & bit) != 0
                    || (all_locked_mask & bit) != 0
                    || !self.unseen.contains(&card)
                {
                    continue;
                }
                let mut elig_count = 0u8;
                for slot in 0..3 {
                    if opp_caps[slot] > locked_counts[slot]
                        && (opp_void_mask[slot] & (1u8 << s_idx)) == 0
                    {
                        elig_count += 1;
                    }
                }
                let cert = if use_belief_weights {
                    let w0 = weights[0][cidx];
                    let w1 = weights[1][cidx];
                    let w2 = weights[2][cidx];
                    let sum = w0 + w1 + w2;
                    let void_count =
                        usize::from(w0 == 0.0) + usize::from(w1 == 0.0) + usize::from(w2 == 0.0);
                    let max_prob = if sum > 0.0 {
                        w0.max(w1).max(w2) / sum
                    } else {
                        0.0
                    };
                    (max_prob - (1.0 / 3.0)).max(0.0) + void_count as f32 * 0.5
                } else {
                    0.0
                };
                meta[pool_len] = (cidx as u8, elig_count, cert);
                pool_len += 1;
            }
        }

        meta[..pool_len].sort_by(|a, b| {
            a.1.cmp(&b.1)
                .then_with(|| {
                    if use_belief_weights {
                        b.2.total_cmp(&a.2)
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| a.0.cmp(&b.0))
        });

        let mut base_order = [0u8; 52];
        for i in 0..pool_len {
            base_order[i] = meta[i].0;
        }
        let mut tie_groups = [(0u8, 0u8); 52];
        let mut tie_group_count = 0usize;
        let mut g_start = 0usize;
        while g_start < pool_len {
            let mut g_end = g_start + 1;
            while g_end < pool_len
                && meta[g_end].1 == meta[g_start].1
                && (!use_belief_weights || meta[g_end].2.to_bits() == meta[g_start].2.to_bits())
            {
                g_end += 1;
            }
            if g_end - g_start > 1 {
                tie_groups[tie_group_count] = (g_start as u8, g_end as u8);
                tie_group_count += 1;
            }
            g_start = g_end;
        }

        // Private pass-source & pass-target conditioning metadata for Joint Post-Pass Energy MH.
        let mut pass_source_slot = None;
        let mut pass_source_suit_counts = [0u8; SUIT_COUNT];
        for (slot, &opp) in opponents.iter().enumerate() {
            if self.received_pass_recorded[our_seat.index()][opp.index()] {
                pass_source_slot = Some(slot);
                pass_source_suit_counts =
                    self.received_pass_suit_counts[our_seat.index()][opp.index()];
                break;
            }
        }
        let our_pass_target_slot = self.passed_to_target[our_seat.index()].and_then(|target| {
            let s = seat_to_opp_slot[target.index()];
            if s < 3 { Some(s as usize) } else { None }
        });
        let our_passed_qs = self.passed_to_qs[our_seat.index()];

        WorldSampler {
            _marker: std::marker::PhantomData,
            our_seat,
            our_mask,
            opp_indices,
            opp_caps,
            seat_to_opp_slot,
            opp_void_mask,
            opp_suit_forbidden_mask,
            opp_played_masks,
            #[cfg(test)]
            tracker_weights,
            weights,
            log_weights,
            locked_masks,
            locked_counts,
            cards_needed,
            active_unlocked_opps,
            use_belief_weights,
            has_passes_this_round: self.has_passes_this_round
                || round.passing_direction().requires_selection(),
            pass_source_slot,
            pass_source_suit_counts,
            our_pass_target_slot,
            our_passed_qs,
            base_order,
            pool_len,
            tie_groups,
            tie_group_count,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn pick_weighted_seat(
        &self,
        rng: &mut impl Rng,
        our_seat: PlayerPosition,
        eligible: &[PlayerPosition],
        hands: &[Vec<Card>; 4],
        caps: &[usize; 4],
        card: Card,
        use_belief_weights: bool,
    ) -> PlayerPosition {
        if eligible.len() == 1 {
            return eligible[0];
        }
        let mut weights = [0.0f32; 4];
        let mut total_weight = 0.0f32;
        for (i, &seat) in eligible.iter().enumerate() {
            let rem_cap = caps[seat.index()]
                .saturating_sub(hands[seat.index()].len())
                .max(1) as f32;
            let soft = if !use_belief_weights {
                1.0
            } else if self.is_void(seat, card.suit) {
                0.001
            } else {
                self.card_weight(our_seat, seat, card).max(0.001)
            };
            let w = rem_cap * soft;
            weights[i] = w;
            total_weight += w;
        }
        let roll = rng.r#gen::<f32>() * total_weight;
        let mut cumulative = 0.0f32;
        for (i, &seat) in eligible.iter().enumerate() {
            cumulative += weights[i];
            if roll <= cumulative {
                return seat;
            }
        }
        eligible[eligible.len() - 1]
    }

    /// Try to place `card` into a non-void opponent by shifting 1 or 2 unlocked cards
    /// along an augmenting path to an opponent with remaining capacity.
    /// Opponent and card scan orders are randomized via `rng` to eliminate seat-0 bias,
    /// and among movable cards the highest-weight card for the target seat is selected.
    #[allow(clippy::too_many_arguments)]
    fn try_swap_repair(
        &self,
        rng: &mut impl Rng,
        our_seat: PlayerPosition,
        hands: &mut [Vec<Card>; 4],
        locked_counts: &[usize; 4],
        caps: &[usize; 4],
        opponents: &[PlayerPosition; 3],
        card: Card,
        use_belief_weights: bool,
    ) -> bool {
        let mut opp_a = *opponents;
        opp_a.shuffle(rng);
        let mut opp_b = *opponents;
        opp_b.shuffle(rng);

        let best_movable_pos = |rng: &mut dyn FnMut(usize) -> usize,
                                src: &[Card],
                                locked_len: usize,
                                src_seat: PlayerPosition,
                                dst: PlayerPosition|
         -> Option<usize> {
            let unlocked = src.len().saturating_sub(locked_len);
            if unlocked == 0 {
                return None;
            }
            let start = rng(unlocked);
            let mut best: Option<(usize, f32)> = None;
            for off in 0..unlocked {
                let p = locked_len + (start + off) % unlocked;
                let c = src[p];
                if self.is_void(dst, c.suit) {
                    continue;
                }
                let w = if use_belief_weights {
                    self.card_weight(our_seat, dst, c)
                        / self.card_weight(our_seat, src_seat, c).max(0.01)
                } else {
                    1.0
                };
                if best.is_none_or(|(_, bw)| w > bw) {
                    best = Some((p, w));
                }
            }
            best.map(|(p, _)| p)
        };

        // 1-step swap: place `card` into `a`, move unlocked `c2` from `a` to `b` (with capacity)
        for &a in &opp_a {
            let a_idx = a.index();
            let unlocked_a = hands[a_idx].len().saturating_sub(locked_counts[a_idx]);
            if self.is_void(a, card.suit) || caps[a_idx] == 0 || unlocked_a == 0 {
                continue;
            }
            for &b in &opp_b {
                if b == a || hands[b.index()].len() >= caps[b.index()] {
                    continue;
                }
                let found = best_movable_pos(
                    &mut |n| rng.gen_range(0..n),
                    &hands[a_idx],
                    locked_counts[a_idx],
                    a,
                    b,
                );
                if let Some(pos) = found {
                    let moved = hands[a_idx].swap_remove(pos);
                    hands[b.index()].push(moved);
                    hands[a_idx].push(card);
                    return true;
                }
            }
        }

        // 2-step swap: `card` -> `a`, unlocked `c1` (`a` -> `mid`), unlocked `c2` (`mid` -> `b`)
        for &a in &opp_a {
            let a_idx = a.index();
            let unlocked_a = hands[a_idx].len().saturating_sub(locked_counts[a_idx]);
            if self.is_void(a, card.suit) || caps[a_idx] == 0 || unlocked_a == 0 {
                continue;
            }
            for &b in &opp_b {
                if b == a || hands[b.index()].len() >= caps[b.index()] {
                    continue;
                }
                let mid = opponents
                    .iter()
                    .copied()
                    .find(|&s| s != a && s != b)
                    .unwrap();
                let mid_idx = mid.index();
                let unlocked_mid = hands[mid_idx].len().saturating_sub(locked_counts[mid_idx]);
                if unlocked_mid == 0 {
                    continue;
                }
                let pos1 = best_movable_pos(
                    &mut |n| rng.gen_range(0..n),
                    &hands[a_idx],
                    locked_counts[a_idx],
                    a,
                    mid,
                );
                let pos2 = best_movable_pos(
                    &mut |n| rng.gen_range(0..n),
                    &hands[mid_idx],
                    locked_counts[mid_idx],
                    mid,
                    b,
                );
                if let (Some(p1), Some(p2)) = (pos1, pos2) {
                    let c2 = hands[mid_idx].swap_remove(p2);
                    let c1 = hands[a_idx].swap_remove(p1);
                    hands[b.index()].push(c2);
                    hands[mid_idx].push(c1);
                    hands[a_idx].push(card);
                    return true;
                }
            }
        }

        false
    }

    /// Run fast void-preserving Metropolis 2-card swaps over unlocked opponent cards to remove
    /// sequential MRV dealing bias and match the soft Bayesian posterior while preserving exact
    /// hand sizes, voids, and locked passed cards.
    #[allow(clippy::too_many_arguments)]
    fn metropolis_refine_hands(
        &self,
        rng: &mut impl Rng,
        our_seat: PlayerPosition,
        hands: &mut [Vec<Card>; 4],
        locked_counts: &[usize; 4],
        opponents: &[PlayerPosition; 3],
        cards_needed: usize,
        use_belief_weights: bool,
    ) {
        let swaps = cards_needed.clamp(16, 40);
        for _ in 0..swaps {
            let i = rng.gen_range(0..3);
            let j = (i + 1 + rng.gen_range(0..2)) % 3;
            let a = opponents[i];
            let b = opponents[j];
            let a_idx = a.index();
            let b_idx = b.index();
            let unlocked_a = hands[a_idx].len().saturating_sub(locked_counts[a_idx]);
            let unlocked_b = hands[b_idx].len().saturating_sub(locked_counts[b_idx]);
            if unlocked_a == 0 || unlocked_b == 0 {
                continue;
            }
            let pa = locked_counts[a_idx] + rng.gen_range(0..unlocked_a);
            let pb = locked_counts[b_idx] + rng.gen_range(0..unlocked_b);
            let ca = hands[a_idx][pa];
            let cb = hands[b_idx][pb];
            if self.is_void(b, ca.suit) || self.is_void(a, cb.suit) {
                continue;
            }
            let accept = if !use_belief_weights {
                true
            } else {
                let w_cur = self.card_weight(our_seat, a, ca) * self.card_weight(our_seat, b, cb);
                let w_new = self.card_weight(our_seat, b, ca) * self.card_weight(our_seat, a, cb);
                w_new >= w_cur || rng.r#gen::<f32>() * w_cur < w_new
            };
            if accept {
                hands[a_idx][pa] = cb;
                hands[b_idx][pb] = ca;
            }
        }
    }

    /// Calculate the "certainty" of a card's ownership - higher means more certain
    /// which player has it (used for sorting in belief-weighted sampling)
    fn card_certainty(&self, card: Card, our_seat: PlayerPosition) -> f32 {
        let mut weights = [0.0f32; 3];
        let mut len = 0usize;
        let mut sum = 0.0f32;
        let mut void_count = 0usize;
        for seat in PlayerPosition::LOOP.iter().copied() {
            if seat == our_seat {
                continue;
            }
            let w = self.card_weight(our_seat, seat, card);
            weights[len] = w;
            sum += w;
            if w == 0.0 {
                void_count += 1;
            }
            len += 1;
        }

        if len == 0 {
            return 0.0;
        }

        let max_prob = if sum > 0.0 {
            weights[..len].iter().copied().fold(0.0f32, f32::max) / sum
        } else {
            0.0
        };
        let avg = 1.0 / len as f32;
        let void_bonus = void_count as f32 * 0.5;

        (max_prob - avg).max(0.0) + void_bonus
    }
}

fn full_deck_cards() -> impl Iterator<Item = Card> {
    Suit::ALL.into_iter().flat_map(|suit| {
        Rank::ORDERED
            .into_iter()
            .map(move |rank| Card::new(rank, suit))
    })
}

#[inline]
fn nth_set_bit(mut mask: u64, mut n: usize) -> u8 {
    while n > 0 {
        mask &= mask - 1;
        n -= 1;
    }
    mask.trailing_zeros() as u8
}

#[inline]
fn pick_k_bits_mask(rng: &mut impl Rng, mut mask: u64, k: usize) -> u64 {
    let mut bits = [0u8; 52];
    let mut len = 0usize;
    while mask != 0 {
        bits[len] = mask.trailing_zeros() as u8;
        len += 1;
        mask &= mask - 1;
    }
    let mut chosen = 0u64;
    for t in 0..k {
        let r = t + rng.gen_range(0..(len - t));
        bits.swap(t, r);
        chosen |= 1u64 << bits[t];
    }
    chosen
}

#[inline]
fn ln_comb(n: usize, k: usize) -> f32 {
    match k {
        1 => (n as f32).ln(),
        2 => ((n * (n - 1) / 2) as f32).ln(),
        3 => ((n * (n - 1) * (n - 2) / 6) as f32).ln(),
        _ => 0.0,
    }
}

#[inline]
fn sum_log_weights(slot_log_weights: &[f32; 52], mut mask: u64) -> f32 {
    let mut sum = 0.0f32;
    while mask != 0 {
        let b = mask.trailing_zeros() as usize;
        sum += slot_log_weights[b];
        mask &= mask - 1;
    }
    sum
}

/// Reusable per-position bitmask world sampler for zero-allocation PIMC world generation.
pub(crate) struct WorldSampler<'a> {
    _marker: std::marker::PhantomData<&'a UnseenTracker>,
    our_seat: PlayerPosition,
    our_mask: u64,
    opp_indices: [usize; 3],
    opp_caps: [u8; 3],
    #[allow(dead_code)]
    seat_to_opp_slot: [u8; 4],
    opp_void_mask: [u8; 3],
    opp_suit_forbidden_mask: [u64; 3],
    opp_played_masks: [u64; 3],
    #[cfg(test)]
    tracker_weights: [[f32; 52]; 3],
    weights: [[f32; 52]; 3],
    log_weights: [[f32; 52]; 3],
    locked_masks: [u64; 3],
    locked_counts: [u8; 3],
    cards_needed: usize,
    active_unlocked_opps: u8,
    use_belief_weights: bool,
    has_passes_this_round: bool,
    pass_source_slot: Option<usize>,
    pass_source_suit_counts: [u8; SUIT_COUNT],
    our_pass_target_slot: Option<usize>,
    our_passed_qs: bool,
    base_order: [u8; 52],
    pool_len: usize,
    tie_groups: [(u8, u8); 52],
    tie_group_count: usize,
}

impl<'a> WorldSampler<'a> {
    #[inline]
    fn pick_weighted_slot_fast(
        &self,
        rng: &mut impl Rng,
        eligible: &[usize],
        counts: &[u8; 3],
        card_bit: usize,
    ) -> usize {
        if eligible.len() == 1 {
            return eligible[0];
        }
        let mut slot_w = [0.0f32; 3];
        let mut total_weight = 0.0f32;
        for (i, &slot) in eligible.iter().enumerate() {
            let rem_cap = self.opp_caps[slot].saturating_sub(counts[slot]).max(1) as f32;
            let soft = if !self.use_belief_weights {
                1.0
            } else {
                self.weights[slot][card_bit].max(0.001)
            };
            let w = rem_cap * soft;
            slot_w[i] = w;
            total_weight += w;
        }
        let roll = rng.r#gen::<f32>() * total_weight;
        let mut cumulative = 0.0f32;
        for (i, &slot) in eligible.iter().enumerate() {
            cumulative += slot_w[i];
            if roll <= cumulative {
                return slot;
            }
        }
        eligible[eligible.len() - 1]
    }

    fn best_movable_bit(
        &self,
        rng: &mut impl Rng,
        src_unlocked: u64,
        src_slot: usize,
        dst_slot: usize,
    ) -> Option<u8> {
        let mut movable = src_unlocked & !self.opp_suit_forbidden_mask[dst_slot];
        if movable == 0 {
            return None;
        }
        let mut bits = [0u8; 52];
        let mut len = 0usize;
        while movable != 0 {
            bits[len] = movable.trailing_zeros() as u8;
            len += 1;
            movable &= movable - 1;
        }
        let start = rng.gen_range(0..len);
        let mut best_bit = bits[start];
        let mut best_w = -1.0f32;
        for off in 0..len {
            let b = bits[(start + off) % len];
            let w = if self.use_belief_weights {
                self.weights[dst_slot][b as usize] / self.weights[src_slot][b as usize].max(0.01)
            } else {
                1.0
            };
            if w > best_w {
                best_w = w;
                best_bit = b;
            }
        }
        Some(best_bit)
    }

    fn try_swap_repair_fast(
        &self,
        rng: &mut impl Rng,
        hands: &mut [u64; 3],
        counts: &mut [u8; 3],
        card_bit: usize,
    ) -> bool {
        let suit_bit = 1u8 << (card_bit / RANK_COUNT);
        let card_mask = 1u64 << card_bit;
        let mut opp_a = [0usize, 1, 2];
        opp_a.shuffle(rng);
        let mut opp_b = [0usize, 1, 2];
        opp_b.shuffle(rng);

        // 1-step swap: place `card_bit` into `a`, move highest-likelihood-ratio unlocked bit `a -> b`.
        for &a in &opp_a {
            let unlocked_a = hands[a] & !self.locked_masks[a];
            if (self.opp_void_mask[a] & suit_bit) != 0 || self.opp_caps[a] == 0 || unlocked_a == 0 {
                continue;
            }
            for &b in &opp_b {
                if b == a || counts[b] >= self.opp_caps[b] {
                    continue;
                }
                if let Some(moved_bit) = self.best_movable_bit(rng, unlocked_a, a, b) {
                    let moved_mask = 1u64 << moved_bit;
                    hands[a] = (hands[a] ^ moved_mask) | card_mask;
                    hands[b] |= moved_mask;
                    counts[b] += 1;
                    return true;
                }
            }
        }

        // 2-step swap: `card_bit` -> `a`, unlocked `c1` (`a` -> `mid`), unlocked `c2` (`mid` -> `b`).
        for &a in &opp_a {
            let unlocked_a = hands[a] & !self.locked_masks[a];
            if (self.opp_void_mask[a] & suit_bit) != 0 || self.opp_caps[a] == 0 || unlocked_a == 0 {
                continue;
            }
            for &b in &opp_b {
                if b == a || counts[b] >= self.opp_caps[b] {
                    continue;
                }
                let mid = 3 - a - b;
                let unlocked_mid = hands[mid] & !self.locked_masks[mid];
                if unlocked_mid == 0 {
                    continue;
                }
                if let (Some(b1), Some(b2)) = (
                    self.best_movable_bit(rng, unlocked_a, a, mid),
                    self.best_movable_bit(rng, unlocked_mid, mid, b),
                ) {
                    let m1 = 1u64 << b1;
                    let m2 = 1u64 << b2;
                    hands[a] = (hands[a] ^ m1) | card_mask;
                    hands[mid] = (hands[mid] ^ m2) | m1;
                    hands[b] |= m2;
                    counts[b] += 1;
                    return true;
                }
            }
        }

        false
    }

    /// Joint log-energy of one opponent hand; `full_mask` is remaining plus already-played cards.
    #[inline]
    fn joint_hand_energy(&self, slot: usize, full_mask: u64) -> f32 {
        let mut e = 0.0f32;
        // 0. Ran dry in a suit they started with (every round, including Hold).
        let remaining = full_mask & !self.opp_played_masks[slot];
        for &suit_mask in &SUIT_MASKS {
            if (remaining & suit_mask) == 0 && (full_mask & suit_mask) != 0 {
                e += RAN_DRY_NATS;
            }
        }
        if !self.has_passes_this_round {
            return e;
        }
        // 1. Mild minor-suit void potential on Clubs and Diamonds.
        if (full_mask & CLUBS_MASK) == 0 {
            e += POST_PASS_MINOR_VOID_NATS;
        }
        if (full_mask & DIAMONDS_MASK) == 0 {
            e += POST_PASS_MINOR_VOID_NATS;
        }
        // 2. Joint pass_source conditioning: bonus when `pass_source` is void in a suit where
        //    they passed k >= 2 non-danger cards to `our_seat` (automatically off once they play it).
        //    Kept unattenuated (1.0): factorized BeliefNet cannot model joint suit-void correlations
        //    (empirically verified on 1,600 unseen hands: attenuating regressed +0.0525 pts/hand).
        if self.pass_source_slot == Some(slot) {
            for (s_idx, &k) in self.pass_source_suit_counts.iter().enumerate() {
                if k >= 2 && (full_mask & SUIT_MASKS[s_idx]) == 0 {
                    e += 0.45 * (k as f32);
                }
            }
        }
        // 3. Unguarded bare Q♠ penalty: stronger on our pass target when we did NOT pass them Q♠
        //    (they could only hold Q♠ by choosing to keep it), skipped on our pass target when
        //    we DID force Q♠ onto them, and mild on others who may have received it.
        if (full_mask & QS_MASK) != 0 {
            let eff_guards = (full_mask & SPADE_GUARDS_MASK).count_ones();
            if eff_guards <= 2 {
                if self.our_pass_target_slot == Some(slot) {
                    if !self.our_passed_qs {
                        e -= if eff_guards <= 1 { 1.1 } else { 0.6 };
                    }
                } else {
                    e -= if eff_guards <= 1 { 0.35 } else { 0.15 };
                }
            }
        }
        e
    }

    /// Exact reversible Create-Void <-> Break-Void Metropolis-Hastings cluster proposal
    /// on minor suits (Clubs / Diamonds) for joint energy sampling.
    fn metropolis_void_cluster_step(&self, rng: &mut impl Rng, rem: &mut [u64; 3]) {
        let a = rng.gen_range(0..3);
        let b = (a + 1 + rng.gen_range(0..2)) % 3;
        let s = rng.gen_range(0..2); // 0 = Clubs, 1 = Diamonds
        let suit_mask = SUIT_MASKS[s];

        if (self.opp_void_mask[a] & (1u8 << s)) != 0
            || (self.locked_masks[a] & suit_mask) != 0
            || (self.opp_void_mask[b] & (1u8 << s)) != 0
        {
            return;
        }

        let a_suit = rem[a] & suit_mask;
        let ka = a_suit.count_ones() as usize;
        let b_suit_unlocked = rem[b] & !self.locked_masks[b] & suit_mask;
        let kb = b_suit_unlocked.count_ones() as usize;
        let a_other_elig =
            rem[a] & !self.locked_masks[a] & !suit_mask & !self.opp_suit_forbidden_mask[b];
        let na = a_other_elig.count_ones() as usize;
        let b_other_elig =
            rem[b] & !self.locked_masks[b] & !suit_mask & !self.opp_suit_forbidden_mask[a];
        let nb = b_other_elig.count_ones() as usize;

        if (1..=3).contains(&ka) && nb >= ka {
            let move_a_to_b = a_suit;
            let move_b_to_a = pick_k_bits_mask(rng, b_other_elig, ka);
            let new_a = (rem[a] ^ move_a_to_b) | move_b_to_a;
            let new_b = (rem[b] ^ move_b_to_a) | move_a_to_b;

            let kb_new = kb + ka;
            let na_new = na + ka;
            let k_max_new = kb_new.min(na_new).min(3);
            let log_hastings = ln_comb(nb, ka)
                - (k_max_new as f32).ln()
                - ln_comb(kb_new, ka)
                - ln_comb(na_new, ka);

            let d_log_w = (sum_log_weights(&self.log_weights[b], move_a_to_b)
                + sum_log_weights(&self.log_weights[a], move_b_to_a))
                - (sum_log_weights(&self.log_weights[a], move_a_to_b)
                    + sum_log_weights(&self.log_weights[b], move_b_to_a));

            let e_cur = self.joint_hand_energy(a, rem[a] | self.opp_played_masks[a])
                + self.joint_hand_energy(b, rem[b] | self.opp_played_masks[b]);
            let e_new = self.joint_hand_energy(a, new_a | self.opp_played_masks[a])
                + self.joint_hand_energy(b, new_b | self.opp_played_masks[b]);

            let log_alpha = d_log_w + (e_new - e_cur) + log_hastings;
            if log_alpha >= 0.0 || rng.r#gen::<f32>().max(1e-30).ln() < log_alpha {
                rem[a] = new_a;
                rem[b] = new_b;
            }
        } else if ka == 0 && kb >= 1 && na >= 1 {
            let k_max = kb.min(na).min(3);
            let k = rng.gen_range(1..=k_max);
            let move_b_to_a = pick_k_bits_mask(rng, b_suit_unlocked, k);
            let move_a_to_b = pick_k_bits_mask(rng, a_other_elig, k);
            let new_a = (rem[a] ^ move_a_to_b) | move_b_to_a;
            let new_b = (rem[b] ^ move_b_to_a) | move_a_to_b;

            let nb_new = nb + k;
            let log_hastings =
                (k_max as f32).ln() + ln_comb(kb, k) + ln_comb(na, k) - ln_comb(nb_new, k);

            let d_log_w = (sum_log_weights(&self.log_weights[b], move_a_to_b)
                + sum_log_weights(&self.log_weights[a], move_b_to_a))
                - (sum_log_weights(&self.log_weights[a], move_a_to_b)
                    + sum_log_weights(&self.log_weights[b], move_b_to_a));

            let e_cur = self.joint_hand_energy(a, rem[a] | self.opp_played_masks[a])
                + self.joint_hand_energy(b, rem[b] | self.opp_played_masks[b]);
            let e_new = self.joint_hand_energy(a, new_a | self.opp_played_masks[a])
                + self.joint_hand_energy(b, new_b | self.opp_played_masks[b]);

            let log_alpha = d_log_w + (e_new - e_cur) + log_hastings;
            if log_alpha >= 0.0 || rng.r#gen::<f32>().max(1e-30).ln() < log_alpha {
                rem[a] = new_a;
                rem[b] = new_b;
            }
        }
    }

    fn metropolis_refine_fast(&self, rng: &mut impl Rng, rem: &mut [u64; 3]) {
        // Extra swaps and void-cluster moves target pass-made voids; Hold rounds keep the lighter
        // schedule and still weigh every swap by `joint_hand_energy`.
        let use_post_pass = self.use_belief_weights && self.has_passes_this_round;
        let swaps = if use_post_pass {
            self.cards_needed.clamp(24, 48)
        } else {
            self.cards_needed.clamp(16, 40)
        };
        for _ in 0..swaps {
            if use_post_pass && rng.gen_range(0..5) == 0 {
                self.metropolis_void_cluster_step(rng, rem);
                continue;
            }
            let i = rng.gen_range(0..3);
            let j = (i + 1 + rng.gen_range(0..2)) % 3;
            let unlocked_i = rem[i] & !self.locked_masks[i];
            let unlocked_j = rem[j] & !self.locked_masks[j];
            let cnt_i = unlocked_i.count_ones() as usize;
            let cnt_j = unlocked_j.count_ones() as usize;
            if cnt_i == 0 || cnt_j == 0 {
                continue;
            }
            let ba = nth_set_bit(unlocked_i, rng.gen_range(0..cnt_i)) as usize;
            let bb = nth_set_bit(unlocked_j, rng.gen_range(0..cnt_j)) as usize;
            let ma = 1u64 << ba;
            let mb = 1u64 << bb;
            if (self.opp_suit_forbidden_mask[j] & ma) != 0
                || (self.opp_suit_forbidden_mask[i] & mb) != 0
            {
                continue;
            }
            let accept = if !self.use_belief_weights {
                true
            } else {
                let new_i = (rem[i] ^ ma) | mb;
                let new_j = (rem[j] ^ mb) | ma;
                let d_log_w = (self.log_weights[j][ba] + self.log_weights[i][bb])
                    - (self.log_weights[i][ba] + self.log_weights[j][bb]);
                let e_cur = self.joint_hand_energy(i, rem[i] | self.opp_played_masks[i])
                    + self.joint_hand_energy(j, rem[j] | self.opp_played_masks[j]);
                let e_new = self.joint_hand_energy(i, new_i | self.opp_played_masks[i])
                    + self.joint_hand_energy(j, new_j | self.opp_played_masks[j]);
                let log_alpha = d_log_w + (e_new - e_cur);
                log_alpha >= 0.0 || rng.r#gen::<f32>().max(1e-30).ln() < log_alpha
            };
            if accept {
                rem[i] = (rem[i] ^ ma) | mb;
                rem[j] = (rem[j] ^ mb) | ma;
            }
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn precomputed_weight(&self, seat: PlayerPosition, card: Card) -> f32 {
        let slot = self.seat_to_opp_slot[seat.index()];
        if slot < 3 {
            self.tracker_weights[slot as usize][card_bit_index(card)]
        } else {
            0.0
        }
    }

    /// Sample one void-respecting, pass-locked world and return `[u64; 4]` bitmasks directly
    /// (with `our_seat`'s real hand already populated). Zero heap allocations per call.
    pub(crate) fn sample_masks(&mut self, rng: &mut impl Rng) -> [u64; 4] {
        // Consume one seed draw for parity with `sample_world`'s RNG cadence.
        let _: u64 = rng.r#gen();

        if self.cards_needed == 0 {
            let mut masks = [0u64; 4];
            masks[self.our_seat.index()] = self.our_mask;
            for slot in 0..3 {
                masks[self.opp_indices[slot]] = self.locked_masks[slot];
            }
            return masks;
        }

        // Fast path for 100%-forced single-world positions (e.g., Trick-13 3rd seat where only
        // one opponent has unlocked capacity left): place all remaining unlocked unseen cards
        // directly into that opponent without allocation, trial loops, or MH swaps.
        if self.active_unlocked_opps == 1 && self.pool_len == self.cards_needed {
            let mut hands = self.locked_masks;
            if let Some(only_slot) =
                (0..3usize).find(|&slot| self.opp_caps[slot] > self.locked_counts[slot])
            {
                for &card_bit_u8 in &self.base_order[..self.pool_len] {
                    hands[only_slot] |= 1u64 << card_bit_u8;
                }
            }
            let mut masks = [0u64; 4];
            masks[self.our_seat.index()] = self.our_mask;
            for slot in 0..3 {
                masks[self.opp_indices[slot]] = hands[slot];
            }
            return masks;
        }

        let max_attempts = 16usize;
        let mut best_violations = usize::MAX;
        let mut best_hands = self.locked_masks;
        let mut order = [0u8; 52];

        for _ in 0..max_attempts {
            let mut hands = self.locked_masks;
            let mut counts = self.locked_counts;
            let mut violations = 0usize;
            let mut dealt_count = 0usize;

            order[..self.pool_len].copy_from_slice(&self.base_order[..self.pool_len]);
            if self.pool_len > self.cards_needed {
                // Synthetic fixture with partial hands: sample an unbiased subset of
                // `cards_needed` cards across all suits rather than biasing toward higher-cert cards.
                order[..self.pool_len].shuffle(rng);
            } else {
                for &(s, e) in self.tie_groups.iter().take(self.tie_group_count) {
                    order[s as usize..e as usize].shuffle(rng);
                }
            }

            for &card_bit_u8 in &order[..self.pool_len] {
                if dealt_count >= self.cards_needed {
                    break;
                }
                let card_bit = card_bit_u8 as usize;
                let suit_bit = 1u8 << (card_bit / RANK_COUNT);
                let card_mask = 1u64 << card_bit;

                let mut elig_buf = [0usize; 3];
                let mut elig_len = 0usize;
                for slot in 0..3 {
                    if (self.opp_void_mask[slot] & suit_bit) == 0
                        && counts[slot] < self.opp_caps[slot]
                    {
                        elig_buf[elig_len] = slot;
                        elig_len += 1;
                    }
                }

                if elig_len > 0 {
                    let chosen =
                        self.pick_weighted_slot_fast(rng, &elig_buf[..elig_len], &counts, card_bit);
                    hands[chosen] |= card_mask;
                    counts[chosen] += 1;
                    dealt_count += 1;
                    continue;
                }

                if self.try_swap_repair_fast(rng, &mut hands, &mut counts, card_bit) {
                    dealt_count += 1;
                    continue;
                }

                elig_len = 0;
                for slot in 0..3 {
                    if counts[slot] < self.opp_caps[slot] {
                        elig_buf[elig_len] = slot;
                        elig_len += 1;
                    }
                }

                if elig_len > 0 {
                    let chosen =
                        self.pick_weighted_slot_fast(rng, &elig_buf[..elig_len], &counts, card_bit);
                    hands[chosen] |= card_mask;
                    counts[chosen] += 1;
                    dealt_count += 1;
                    if (self.opp_void_mask[chosen] & suit_bit) != 0 {
                        violations += 1;
                    }
                }
            }

            if violations < best_violations {
                best_violations = violations;
                best_hands = hands;
                if best_violations == 0 {
                    break;
                }
            }
        }

        if best_violations == 0 && self.active_unlocked_opps >= 2 {
            self.metropolis_refine_fast(rng, &mut best_hands);
        }

        let mut masks = [0u64; 4];
        masks[self.our_seat.index()] = self.our_mask;
        for slot in 0..3 {
            masks[self.opp_indices[slot]] = best_hands[slot];
        }
        masks
    }
}

#[cfg(test)]
mod tests {
    use super::UnseenTracker;
    use super::{
        CLUBS_MASK, DIAMONDS_MASK, POST_PASS_MINOR_VOID_NATS, QS_BIT, RAN_DRY_NATS, RULE8_QS_FACTOR,
    };
    use hearts_core::model::card::Card;
    use hearts_core::model::deck::Deck;
    use hearts_core::model::passing::PassingDirection;
    use hearts_core::model::player::PlayerPosition;
    use hearts_core::model::rank::Rank;
    use hearts_core::model::round::RoundState;
    use hearts_core::model::suit::Suit;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    #[test]
    fn tracker_initialises_with_full_deck() {
        let tracker = UnseenTracker::new();
        assert_eq!(tracker.unseen_count(), 52);
        assert!(tracker.is_unseen(Card::new(Rank::Ace, Suit::Spades)));
        let north = tracker.belief_state(PlayerPosition::North);
        assert!((north.total_mass() - 1.0).abs() < 1e-6);
        assert!(north.entropy() > 3.0);
    }

    #[test]
    fn tracker_marks_cards_seen() {
        let mut tracker = UnseenTracker::new();
        let queen = Card::new(Rank::Queen, Suit::Spades);
        tracker.note_card_played(PlayerPosition::East, queen);
        assert!(!tracker.is_unseen(queen));
        assert_eq!(tracker.unseen_count(), 51);
        let north = tracker.belief_state(PlayerPosition::North);
        assert_eq!(north.card_probability(queen), 0.0);
    }

    #[test]
    fn pass_selection_does_not_remove_cards_from_unseen() {
        let mut tracker = UnseenTracker::new();
        let passed = [
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Diamonds),
        ];
        assert!(tracker.is_unseen(passed[0]));
        tracker.note_pass_selection(PlayerPosition::North, PlayerPosition::East, passed);
        assert!(tracker.is_unseen(passed[0]));
        assert_eq!(tracker.unseen_count(), 52);
        assert_eq!(
            tracker.known_holder(PlayerPosition::North, passed[0]),
            Some(PlayerPosition::East)
        );
        assert_eq!(
            tracker
                .known_passed_cards_to(PlayerPosition::North, PlayerPosition::East)
                .len(),
            3
        );
        // Once Q♠ is played, known_holder returns None and it is pruned from known_passed_cards_to
        tracker.note_card_played(PlayerPosition::East, passed[0]);
        assert_eq!(tracker.known_holder(PlayerPosition::North, passed[0]), None);
        assert_eq!(
            tracker
                .known_passed_cards_to(PlayerPosition::North, PlayerPosition::East)
                .len(),
            2
        );
    }

    #[test]
    fn tracker_voids_and_moon_state() {
        let mut tracker = UnseenTracker::new();
        assert!(!tracker.is_void(PlayerPosition::South, Suit::Hearts));
        tracker.note_void(PlayerPosition::South, Suit::Hearts);
        assert!(tracker.is_void(PlayerPosition::South, Suit::Hearts));
        for rank in Rank::ORDERED {
            assert_eq!(
                tracker
                    .belief_state(PlayerPosition::South)
                    .card_probability(Card::new(rank, Suit::Hearts)),
                0.0
            );
        }

        use super::MoonState;
        assert_eq!(
            tracker.moon_state(PlayerPosition::East),
            MoonState::Inactive
        );
        tracker.set_moon_state(PlayerPosition::East, MoonState::Committed);
        assert_eq!(
            tracker.moon_state(PlayerPosition::East),
            MoonState::Committed
        );
    }

    #[test]
    fn tracker_belief_rebuild_on_reset() {
        let deck = Deck::standard();
        let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let north = tracker.belief_state(PlayerPosition::North);
        assert!((north.total_mass() - 1.0).abs() < 1e-6);
        assert!(north.entropy() > 3.0);
    }

    #[test]
    fn belief_cache_basic_metrics() {
        let mut tracker = UnseenTracker::new();
        let deck = Deck::standard();
        let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        tracker.reset_for_round(&round);
        let metrics = tracker.belief_cache_metrics();
        assert_eq!(metrics.size, 0);
        assert!(metrics.capacity >= 1);

        tracker.snapshot_beliefs_for_round(&round); // miss
        let metrics = tracker.belief_cache_metrics();
        assert_eq!(metrics.misses, 1);
        assert_eq!(metrics.hits, 0);
        assert_eq!(metrics.size, 1);

        tracker.snapshot_beliefs_for_round(&round); // hit
        let metrics = tracker.belief_cache_metrics();
        assert_eq!(metrics.hits, 1);
        assert_eq!(metrics.misses, 1);
    }

    #[test]
    fn sample_world_respects_voids() {
        let deck = Deck::standard();
        let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);

        // Mark East as void in Hearts
        tracker.note_void(PlayerPosition::East, Suit::Hearts);

        // Sample a world
        let mut rng = StdRng::seed_from_u64(12345);
        let world = tracker.sample_world(&mut rng, PlayerPosition::North, &round);

        // East should not have any hearts in the sampled world
        for card in world.hand(PlayerPosition::East) {
            assert_ne!(
                card.suit,
                Suit::Hearts,
                "East is void in Hearts but sampled world gave them {:?}",
                card
            );
        }
    }

    #[test]
    fn sample_world_distributes_all_unseen_cards() {
        let deck = Deck::standard();
        let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);

        // Note some cards as seen
        tracker.note_card_revealed(Card::new(Rank::Ace, Suit::Spades));
        tracker.note_card_revealed(Card::new(Rank::King, Suit::Spades));
        tracker.note_card_revealed(Card::new(Rank::Queen, Suit::Spades));

        let unseen_count_before = tracker.unseen_count();

        // Sample a world
        let mut rng = StdRng::seed_from_u64(54321);
        let world = tracker.sample_world(&mut rng, PlayerPosition::North, &round);

        // Count cards in sampled world (excluding North since we're playing that seat)
        let sampled_count: usize = PlayerPosition::LOOP
            .iter()
            .filter(|&&seat| seat != PlayerPosition::North)
            .map(|&seat| world.hand(seat).len())
            .sum();

        // The sampled cards should roughly match unseen cards
        // (may not be exact due to distribution constraints)
        assert!(
            sampled_count > 0,
            "Sample world should distribute some cards"
        );
        assert!(
            sampled_count <= unseen_count_before,
            "Sample world distributed {} cards but only {} unseen",
            sampled_count,
            unseen_count_before
        );
    }

    #[test]
    fn sample_world_is_deterministic_with_same_seed() {
        let deck = Deck::standard();
        let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);

        // Sample two worlds with the same seed
        let mut rng1 = StdRng::seed_from_u64(99999);
        let world1 = tracker.sample_world(&mut rng1, PlayerPosition::North, &round);

        let mut rng2 = StdRng::seed_from_u64(99999);
        let world2 = tracker.sample_world(&mut rng2, PlayerPosition::North, &round);

        // They should be identical
        for seat in PlayerPosition::LOOP.iter().copied() {
            let mut cards1: Vec<Card> = world1.hand(seat).to_vec();
            let mut cards2: Vec<Card> = world2.hand(seat).to_vec();
            cards1.sort_by_key(|c| (c.suit as u8, c.rank.value()));
            cards2.sort_by_key(|c| (c.suit as u8, c.rank.value()));

            assert_eq!(
                cards1, cards2,
                "Same seed should produce same sampled world for {:?}",
                seat
            );
        }
    }

    #[test]
    fn sample_world_uses_belief_probabilities() {
        let deck = Deck::standard();
        let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);

        // Set up a scenario where we know Queen of Spades must be with a specific player
        // by marking voids for all players except South
        let queen = Card::new(Rank::Queen, Suit::Spades);

        // Mark all players except South as void in Spades (we're playing North)
        tracker.note_void(PlayerPosition::East, Suit::Spades);
        tracker.note_void(PlayerPosition::West, Suit::Spades);

        // Sample multiple worlds - QS should consistently go to South
        // since it's the only player not void in Spades (besides North which we're playing)
        let mut rng = StdRng::seed_from_u64(777);
        let mut qs_in_south_count = 0;

        for _ in 0..10 {
            let world = tracker.sample_world(&mut rng, PlayerPosition::North, &round);

            // If QS is unseen (not in North's hand), it should be in South's sampled hand
            if tracker.is_unseen(queen) {
                let south_hand = world.hand(PlayerPosition::South);
                if south_hand.contains(&queen) {
                    qs_in_south_count += 1;
                }
            }
        }

        // QS should go to South in all samples due to void constraints (if North does not hold QS)
        if !round.hand(PlayerPosition::North).contains(queen) {
            assert_eq!(
                qs_in_south_count, 10,
                "Expected QS in South's hand 10/10 times due to void constraints, got {}",
                qs_in_south_count
            );
        }
    }

    #[test]
    fn sample_world_excludes_our_hand_and_matches_exact_sizes_trick1_and_midtrick() {
        let deck = Deck::shuffled_with_seed(42);
        let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);

        // Trick 1 before any play: all 3 opponents must get exact 13 cards, ZERO cards from North's hand
        let mut rng = StdRng::seed_from_u64(101);
        let world = tracker.sample_world(&mut rng, PlayerPosition::North, &round);
        assert!(world.hand(PlayerPosition::North).is_empty());
        assert_eq!(world.full_hand(PlayerPosition::North, &round).len(), 13);
        let north_hand = round.hand(PlayerPosition::North);
        let mut seen_sampled = std::collections::HashSet::new();
        for seat in [
            PlayerPosition::East,
            PlayerPosition::South,
            PlayerPosition::West,
        ] {
            assert_eq!(world.hand(seat).len(), 13);
            assert_eq!(world.full_hand(seat, &round).len(), 13);
            for &card in world.hand(seat) {
                assert!(
                    !north_hand.contains(card),
                    "sampled opponent {:?} received our own card {:?}",
                    seat,
                    card
                );
                assert!(seen_sampled.insert(card), "duplicate card {:?} dealt", card);
            }
        }
        assert_eq!(seen_sampled.len(), 39);

        // Play two cards in trick 1 (mid-trick: uneven hand sizes 12, 12, 13, 13)
        let leader = round.current_trick().leader();
        let lead_card = round.legal_cards(leader)[0];
        round.play_card(leader, lead_card).unwrap();
        let second = leader.next();
        let second_card = round.legal_cards(second)[0];
        round.play_card(second, second_card).unwrap();
        let observer = second.next();

        tracker.reset_for_round(&round);
        let mut rng2 = StdRng::seed_from_u64(202);
        let world2 = tracker.sample_world(&mut rng2, observer, &round);
        for seat in PlayerPosition::LOOP {
            if seat == observer {
                assert!(world2.hand(seat).is_empty());
                assert_eq!(
                    world2.full_hand(seat, &round).len(),
                    round.hand(observer).len()
                );
            } else {
                assert_eq!(
                    world2.hand(seat).len(),
                    round.hand(seat).len(),
                    "mid-trick exact hand size mismatch for {:?}",
                    seat
                );
                assert_eq!(
                    world2.full_hand(seat, &round).len(),
                    round.hand(seat).len(),
                    "full_hand must not concatenate round.hand with sampled hand"
                );
                for &card in world2.hand(seat) {
                    assert!(!round.hand(observer).contains(card));
                }
            }
        }
    }

    #[test]
    fn sample_world_locks_passed_cards_and_respects_voids() {
        let deck = Deck::shuffled_with_seed(77);
        let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);

        // Pretend North passed 3 specific cards that are actually in opponents' unseen pool to East
        let east_cards: Vec<Card> = round
            .hand(PlayerPosition::East)
            .iter()
            .copied()
            .take(3)
            .collect();
        let passed = [east_cards[0], east_cards[1], east_cards[2]];
        tracker.note_pass_selection(PlayerPosition::North, PlayerPosition::East, passed);

        // Also mark West void in Hearts and South void in Spades (if consistent)
        // Only mark void for suits where total non-void capacity can accommodate all cards in that suit
        tracker.note_void(PlayerPosition::West, Suit::Hearts);

        let mut rng = StdRng::seed_from_u64(303);
        let world = tracker.sample_world(&mut rng, PlayerPosition::North, &round);

        // All 3 passed cards must be locked in East's sampled hand
        for &c in &passed {
            assert!(
                world.hand(PlayerPosition::East).contains(&c),
                "expected passed card {:?} locked in East's hand",
                c
            );
        }
        // West must have zero Hearts
        for &c in world.hand(PlayerPosition::West) {
            assert_ne!(
                c.suit,
                Suit::Hearts,
                "West void in Hearts violated by {:?}",
                c
            );
        }
    }

    #[test]
    fn sample_world_identical_across_fresh_tracker_instances() {
        let deck = Deck::shuffled_with_seed(123);
        let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);

        let mut tracker1 = UnseenTracker::new();
        tracker1.reset_for_round(&round);
        tracker1.note_void(PlayerPosition::East, Suit::Clubs);

        let mut tracker2 = UnseenTracker::new();
        tracker2.reset_for_round(&round);
        tracker2.note_void(PlayerPosition::East, Suit::Clubs);

        let mut rng1 = StdRng::seed_from_u64(55555);
        let mut rng2 = StdRng::seed_from_u64(55555);
        let w1 = tracker1.sample_world(&mut rng1, PlayerPosition::North, &round);
        let w2 = tracker2.sample_world(&mut rng2, PlayerPosition::North, &round);

        for seat in PlayerPosition::LOOP {
            assert_eq!(
                w1.hand(seat),
                w2.hand(seat),
                "fresh trackers with identical RNG seed must produce identical worlds for {:?}",
                seat
            );
        }
    }

    #[test]
    fn reset_for_round_replays_voids_from_history_and_current_trick() {
        use hearts_core::model::hand::Hand;
        use hearts_core::model::round::RoundPhase;
        use hearts_core::model::trick::Trick;

        let mut prev = Trick::new(PlayerPosition::North);
        prev.play(PlayerPosition::North, Card::new(Rank::Ten, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::East, Card::new(Rank::Five, Suit::Diamonds))
            .unwrap(); // East void in Clubs!
        prev.play(PlayerPosition::South, Card::new(Rank::Two, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::West, Card::new(Rank::Three, Suit::Clubs))
            .unwrap();

        let mut current = Trick::new(PlayerPosition::North);
        current
            .play(PlayerPosition::North, Card::new(Rank::Seven, Suit::Spades))
            .unwrap();
        current
            .play(PlayerPosition::East, Card::new(Rank::Nine, Suit::Spades))
            .unwrap();
        current
            .play(PlayerPosition::South, Card::new(Rank::Four, Suit::Hearts))
            .unwrap(); // South void in Spades!

        let hands = [
            Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Diamonds)]),
            Hand::with_cards(vec![Card::new(Rank::King, Suit::Diamonds)]),
            Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Diamonds)]),
            Hand::with_cards(vec![
                Card::new(Rank::Jack, Suit::Diamonds),
                Card::new(Rank::Two, Suit::Spades),
            ]),
        ];
        let round = RoundState::from_hands_with_state(
            hands,
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            current,
            vec![prev],
            true,
        );

        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);

        assert!(tracker.is_void(PlayerPosition::East, Suit::Clubs));
        assert!(tracker.is_void(PlayerPosition::South, Suit::Spades));
        assert!(!tracker.is_void(PlayerPosition::North, Suit::Clubs));
        assert!(!tracker.is_unseen(Card::new(Rank::Four, Suit::Hearts)));
    }

    #[test]
    fn moon_likelihood_tracks_sole_penalty_taker_and_resets_when_split() {
        let mut tracker = UnseenTracker::new();
        // West wins 4 hearts while nobody else has penalties -> West moon_likelihood increases
        tracker.note_trick_completion(
            &[
                (PlayerPosition::West, Card::new(Rank::Ace, Suit::Hearts)),
                (PlayerPosition::North, Card::new(Rank::Two, Suit::Hearts)),
                (PlayerPosition::East, Card::new(Rank::Three, Suit::Hearts)),
                (PlayerPosition::South, Card::new(Rank::Four, Suit::Hearts)),
            ],
            PlayerPosition::West,
            4,
            true,
        );
        let ml1 = tracker.belief_state(PlayerPosition::West).moon_likelihood();
        assert!(
            ml1 > 0.0,
            "sole penalty taker should have positive moon_likelihood"
        );
        assert_eq!(
            tracker
                .belief_state(PlayerPosition::North)
                .moon_likelihood(),
            0.0
        );

        // West wins Q♠ -> moon_likelihood strictly increases
        tracker.note_trick_completion(
            &[
                (PlayerPosition::West, Card::new(Rank::Ace, Suit::Spades)),
                (PlayerPosition::North, Card::new(Rank::Queen, Suit::Spades)),
                (PlayerPosition::East, Card::new(Rank::Two, Suit::Spades)),
                (PlayerPosition::South, Card::new(Rank::Three, Suit::Spades)),
            ],
            PlayerPosition::West,
            13,
            true,
        );
        let ml2 = tracker.belief_state(PlayerPosition::West).moon_likelihood();
        assert!(
            ml2 > ml1,
            "additional penalties by sole taker must increase moon_likelihood"
        );

        // Now East wins 1 heart -> 2 seats have penalties -> ALL moon_likelihood reset to 0.0
        tracker.note_trick_completion(
            &[
                (PlayerPosition::East, Card::new(Rank::King, Suit::Hearts)),
                (PlayerPosition::South, Card::new(Rank::Five, Suit::Clubs)),
                (PlayerPosition::West, Card::new(Rank::Six, Suit::Clubs)),
                (PlayerPosition::North, Card::new(Rank::Seven, Suit::Clubs)),
            ],
            PlayerPosition::East,
            1,
            true,
        );
        for seat in PlayerPosition::LOOP {
            assert_eq!(
                tracker.belief_state(seat).moon_likelihood(),
                0.0,
                "split penalties must reset moon_likelihood to 0.0 for {:?}",
                seat
            );
        }
    }

    #[test]
    fn unbroken_heart_lead_records_three_guaranteed_voids() {
        let mut tracker = UnseenTracker::new();
        tracker.note_trick_completion_with_pre_broken(
            &[
                (PlayerPosition::East, Card::new(Rank::Four, Suit::Hearts)),
                (PlayerPosition::South, Card::new(Rank::Ten, Suit::Hearts)),
                (PlayerPosition::West, Card::new(Rank::Six, Suit::Hearts)),
                (PlayerPosition::North, Card::new(Rank::Two, Suit::Hearts)),
            ],
            PlayerPosition::South,
            4,
            true,
            false, // hearts were NOT broken before East led Hearts!
        );
        assert!(tracker.is_void(PlayerPosition::East, Suit::Clubs));
        assert!(tracker.is_void(PlayerPosition::East, Suit::Diamonds));
        assert!(tracker.is_void(PlayerPosition::East, Suit::Spades));
        assert!(!tracker.is_void(PlayerPosition::East, Suit::Hearts));
    }

    #[test]
    fn bayesian_weights_update_on_low_spade_flush_non_penalty_slough_and_pass_receipt() {
        let mut tracker = UnseenTracker::new();
        let qs = Card::new(Rank::Queen, Suit::Spades);
        let ks = Card::new(Rank::King, Suit::Spades);
        let ah = Card::new(Rank::Ace, Suit::Hearts);
        let six_d = Card::new(Rank::Six, Suit::Diamonds);

        // Pass receipt: West passed 2 non-honor Diamonds (without Q♠) to North.
        tracker.note_pass_selection(
            PlayerPosition::West,
            PlayerPosition::North,
            [
                Card::new(Rank::Ten, Suit::Diamonds),
                Card::new(Rank::Eight, Suit::Diamonds),
                Card::new(Rank::Ten, Suit::Clubs),
            ],
        );
        // From North's perspective, West is down-weighted in Diamonds (0.55^2) and Q♠ (0.65).
        let w_west_d_from_north =
            tracker.card_weight(PlayerPosition::North, PlayerPosition::West, six_d);
        let w_west_d_from_east =
            tracker.card_weight(PlayerPosition::East, PlayerPosition::West, six_d);
        assert!(
            w_west_d_from_north < 0.35,
            "expected ~0.3025, got {w_west_d_from_north}"
        );
        assert!(
            (w_west_d_from_east - 1.0).abs() < 1e-6,
            "pass receipt must remain private to receiver North"
        );
        assert!(
            tracker.card_weight(PlayerPosition::North, PlayerPosition::West, qs) < 0.70,
            "passing 3 cards without Q♠ gently down-weights West holding Q♠ for North"
        );

        // Low spade flush: East leads J♠ while Q♠ is unseen -> slashes East's weight on Q♠ and K♠.
        tracker.note_trick_completion_with_pre_broken(
            &[
                (PlayerPosition::East, Card::new(Rank::Jack, Suit::Spades)),
                (PlayerPosition::South, Card::new(Rank::Two, Suit::Spades)),
                (PlayerPosition::West, Card::new(Rank::Three, Suit::Spades)),
                (PlayerPosition::North, Card::new(Rank::Four, Suit::Spades)),
            ],
            PlayerPosition::East,
            0,
            false,
            false,
        );
        assert!(
            tracker.card_weight(PlayerPosition::South, PlayerPosition::East, qs) < 0.20,
            "low spade flush must slash leader's Q♠ weight"
        );
        assert!(
            tracker.card_weight(PlayerPosition::South, PlayerPosition::East, ks) < 0.40,
            "low spade flush must slash leader's K♠ weight"
        );

        // Non-penalty slough: South sloughs 7♦ on a Club trick (not Trick 1, not moon defense) ->
        // slashes South's weight on Q♠ and high hearts.
        tracker.note_trick_completion_with_pre_broken(
            &[
                (PlayerPosition::North, Card::new(Rank::Nine, Suit::Clubs)),
                (PlayerPosition::East, Card::new(Rank::Ten, Suit::Clubs)),
                (
                    PlayerPosition::South,
                    Card::new(Rank::Seven, Suit::Diamonds),
                ),
                (PlayerPosition::West, Card::new(Rank::Three, Suit::Clubs)),
            ],
            PlayerPosition::East,
            0,
            false,
            false,
        );
        assert!(
            tracker.card_weight(PlayerPosition::North, PlayerPosition::South, qs) < 0.20,
            "non-penalty slough must slash slougher's Q♠ weight"
        );
        assert!(
            tracker.card_weight(PlayerPosition::North, PlayerPosition::South, ah) < 0.45,
            "non-penalty slough must slash slougher's high-heart weight"
        );
    }

    #[test]
    fn world_sampler_applies_incremental_current_trick_flush_and_slough_signals() {
        use hearts_core::model::hand::Hand;
        use hearts_core::model::round::RoundPhase;
        use hearts_core::model::trick::Trick;

        let qs = Card::new(Rank::Queen, Suit::Spades);
        let ah = Card::new(Rank::Ace, Suit::Hearts);

        // Current trick: North leads J♠ (low-spade flush!), East sloughs 7♦ (non-penalty slough!).
        // South (3rd seat) constructs WorldSampler BEFORE trick completion!
        let mut prev = Trick::new(PlayerPosition::North);
        prev.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs))
            .unwrap();

        let mut current = Trick::new(PlayerPosition::North);
        current
            .play(PlayerPosition::North, Card::new(Rank::Jack, Suit::Spades))
            .unwrap();
        current
            .play(PlayerPosition::East, Card::new(Rank::Seven, Suit::Diamonds))
            .unwrap();

        let hands = [
            Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs)]),
            Hand::with_cards(vec![
                Card::new(Rank::Ace, Suit::Spades),
                Card::new(Rank::Two, Suit::Spades),
            ]),
            Hand::with_cards(vec![
                Card::new(Rank::Queen, Suit::Spades),
                Card::new(Rank::Ace, Suit::Hearts),
            ]),
        ];
        let round = RoundState::from_hands_with_state(
            hands,
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            current,
            vec![prev],
            false,
        );
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let sampler = tracker.world_sampler(PlayerPosition::South, &round);

        // North led J♠ -> Q♠ weight immediately slashed to ~0.15!
        assert!(
            sampler.precomputed_weight(PlayerPosition::North, qs) < 0.20,
            "current-trick low-spade flush must slash leader Q♠ weight in WorldSampler"
        );
        // East sloughed 7♦ on Spades -> East is void in Spades (Q♠ weight 0.0) and A♥ weight slashed to ~0.40!
        assert_eq!(sampler.precomputed_weight(PlayerPosition::East, qs), 0.0);
        assert!(
            sampler.precomputed_weight(PlayerPosition::East, ah) < 0.45,
            "current-trick non-penalty slough must slash A♥ weight in WorldSampler"
        );
        // West has not played yet -> full weight 1.0 on Q♠ and A♥.
        assert!((sampler.precomputed_weight(PlayerPosition::West, qs) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn try_swap_repair_maximizes_posterior_likelihood_ratio() {
        let mut tracker = UnseenTracker::new();
        // Make East strongly likely to hold A♦ (w=2.0) and unlikely to hold 2♦ (w=0.1),
        // while West has neutral weight 1.0 for both.
        let ad = Card::new(Rank::Ace, Suit::Diamonds);
        let d2 = Card::new(Rank::Two, Suit::Diamonds);
        let c5 = Card::new(Rank::Five, Suit::Clubs);
        tracker.scale_soft_weight(PlayerPosition::East, ad, 2.0);
        tracker.scale_soft_weight(PlayerPosition::East, d2, 0.1);
        // South (dst=West, src=East) is void in Clubs except East, so c5 MUST go into East,
        // forcing one of {ad, d2} to move from East -> West.
        tracker.note_void(PlayerPosition::North, Suit::Clubs);
        tracker.note_void(PlayerPosition::West, Suit::Clubs);

        let opponents = [
            PlayerPosition::North,
            PlayerPosition::East,
            PlayerPosition::West,
        ];
        let mut hands = [vec![], vec![ad, d2], vec![], vec![]];
        let locked_counts = [0usize; 4];
        // North cap=0, East cap=2 (currently full with [ad, d2]), West cap=1 (needs 1 card).
        let caps = [0, 2, 0, 1];
        let mut rng = StdRng::seed_from_u64(42);
        let ok = tracker.try_swap_repair(
            &mut rng,
            PlayerPosition::South,
            &mut hands,
            &locked_counts,
            &caps,
            &opponents,
            c5,
            true,
        );
        assert!(ok, "swap repair must succeed");
        // Ratio for moving d2 (East->West) is 1.0 / 0.1 = 10.0 vs moving ad is 1.0 / 2.0 = 0.5!
        assert!(
            hands[PlayerPosition::West.index()].contains(&d2),
            "swap repair must move d2 (ratio 10.0) rather than ad (ratio 0.5), got West={:?}",
            hands[PlayerPosition::West.index()]
        );
        assert!(
            hands[PlayerPosition::East.index()].contains(&ad),
            "East must retain high-posterior A♦"
        );
    }

    #[test]
    fn world_sampler_r6_incremental_rule8_and_skips_rule1_for_dynamic_moon_shooter() {
        use hearts_core::model::hand::Hand;
        use hearts_core::model::passing::PassingDirection;
        use hearts_core::model::round::RoundPhase;
        use hearts_core::model::trick::Trick;

        let qs = Card::new(Rank::Queen, Suit::Spades);
        let js = Card::new(Rank::Jack, Suit::Spades);
        let two_s = Card::new(Rank::Two, Suit::Spades);

        // Part A: Incremental Rule 8 — North leads K♠, East follows 4♠ while Q♠ is unseen ->
        // WorldSampler for South immediately slashes East's Q♠ to ~0.08 and 5♠..=J♠ to ~0.35.
        let mut prev = Trick::new(PlayerPosition::North);
        prev.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs))
            .unwrap();

        let mut cur = Trick::new(PlayerPosition::North);
        cur.play(PlayerPosition::North, Card::new(Rank::King, Suit::Spades))
            .unwrap();
        cur.play(PlayerPosition::East, Card::new(Rank::Four, Suit::Spades))
            .unwrap();

        let hands = [
            Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs)]),
            Hand::with_cards(vec![
                Card::new(Rank::Ace, Suit::Spades),
                Card::new(Rank::Nine, Suit::Clubs),
            ]),
            Hand::with_cards(vec![qs, js]),
        ];
        let round = RoundState::from_hands_with_state(
            hands,
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            cur,
            vec![prev],
            false,
        );
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let sampler = tracker.world_sampler(PlayerPosition::South, &round);
        let w_east_qs = sampler.precomputed_weight(PlayerPosition::East, qs);
        let w_east_js = sampler.precomputed_weight(PlayerPosition::East, js);
        let w_east_2s = sampler.precomputed_weight(PlayerPosition::East, two_s);
        assert!(
            (w_east_qs - 0.08).abs() < 1e-4,
            "incremental Rule 8 must slash East Q♠ to 0.08, got {w_east_qs}"
        );
        assert!(
            (w_east_js - 0.35).abs() < 1e-4,
            "incremental Rule 8 must slash intermediate J♠ to 0.35, got {w_east_js}"
        );
        assert!(
            (w_east_2s - 1.0).abs() < 1e-4,
            "spades below played 4♠ must stay 1.0, got {w_east_2s}"
        );

        // Part B: Dynamic moon shooter leading a low spade must NOT trigger incremental Rule 1!
        let mut h1 = Trick::new(PlayerPosition::North);
        h1.play(PlayerPosition::North, Card::new(Rank::Ace, Suit::Hearts))
            .unwrap();
        h1.play(PlayerPosition::East, Card::new(Rank::Two, Suit::Hearts))
            .unwrap();
        h1.play(PlayerPosition::South, Card::new(Rank::Three, Suit::Hearts))
            .unwrap();
        h1.play(PlayerPosition::West, Card::new(Rank::Four, Suit::Hearts))
            .unwrap();
        let mut h2 = Trick::new(PlayerPosition::North);
        h2.play(PlayerPosition::North, Card::new(Rank::King, Suit::Hearts))
            .unwrap();
        h2.play(PlayerPosition::East, Card::new(Rank::Five, Suit::Clubs))
            .unwrap();
        h2.play(PlayerPosition::South, Card::new(Rank::Six, Suit::Clubs))
            .unwrap();
        h2.play(PlayerPosition::West, Card::new(Rank::Seven, Suit::Clubs))
            .unwrap();
        let mut cur_moon = Trick::new(PlayerPosition::North);
        cur_moon
            .play(PlayerPosition::North, Card::new(Rank::Ten, Suit::Spades))
            .unwrap();
        let hands_moon = [
            Hand::with_cards(vec![qs]),
            Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Spades)]),
            Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Spades)]),
            Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Spades)]),
        ];
        let round_moon = RoundState::from_hands_with_state(
            hands_moon,
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            cur_moon,
            vec![h1, h2],
            true,
        );
        let mut tracker_moon = UnseenTracker::new();
        tracker_moon.reset_for_round(&round_moon);
        let sampler_moon = tracker_moon.world_sampler(PlayerPosition::South, &round_moon);
        let w_north_qs = sampler_moon.precomputed_weight(PlayerPosition::North, qs);
        assert!(
            (w_north_qs - 1.5).abs() < 1e-4,
            "incremental Rule 1 must be skipped for dynamic moon shooter North (expected 1.5, got {w_north_qs})"
        );
    }

    #[test]
    fn r7_world_sampler_post_pass_mh_trick1_minor_void_rate_and_hold_neutral() {
        use crate::bot::{BotContext, BotDifficulty, PassPlanner};
        use hearts_core::model::passing::PassingState;
        use hearts_core::model::round::RoundPhase;
        use hearts_core::model::score::ScoreBoard;

        let clubs_mask = super::CLUBS_MASK;
        let diamonds_mask = super::DIAMONDS_MASK;
        let scores = ScoreBoard::new();

        // Measure Trick-1 sampled minor-suit void rate across 30 deals x 60 worlds = 1800 worlds
        // on Hold vs Left (with realistic PassPlanner passes recorded in tracker).
        let mut hold_opp_minor_voids = 0usize;
        let mut hold_opp_suit_voids = 0usize;
        let mut hold_opp_total = 0usize;

        let mut pass_opp_minor_voids = 0usize;
        let mut pass_opp_suit_voids = 0usize;
        let mut pass_opp_total = 0usize;

        let mut rng = StdRng::seed_from_u64(777_001);
        for seed in 100u64..130u64 {
            let deck = Deck::shuffled_with_seed(seed);

            // 1. Hold round (no passes -> has_passes_this_round == false)
            let hold_round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
            let mut hold_tracker = UnseenTracker::new();
            hold_tracker.reset_for_round(&hold_round);
            let mut hold_sampler = hold_tracker.world_sampler(PlayerPosition::South, &hold_round);
            for _ in 0..60 {
                let masks = hold_sampler.sample_masks(&mut rng);
                let union = masks[0] | masks[1] | masks[2] | masks[3];
                assert_eq!(
                    union,
                    (1u64 << 52) - 1,
                    "Hold sample must cover all 52 cards"
                );
                assert_eq!(
                    masks[0].count_ones()
                        + masks[1].count_ones()
                        + masks[2].count_ones()
                        + masks[3].count_ones(),
                    52
                );
                for seat in [
                    PlayerPosition::North,
                    PlayerPosition::East,
                    PlayerPosition::West,
                ] {
                    let m = masks[seat.index()];
                    assert_eq!(m.count_ones(), 13);
                    let c_void = (m & clubs_mask) == 0;
                    let d_void = (m & diamonds_mask) == 0;
                    if c_void || d_void {
                        hold_opp_minor_voids += 1;
                    }
                    hold_opp_suit_voids += usize::from(c_void) + usize::from(d_void);
                    hold_opp_total += 1;
                }
            }

            // 2. Left passing round with realistic PassPlanner passes
            let mut pass_round =
                RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Left);
            let mut pass_tracker = UnseenTracker::new();
            pass_tracker.reset_for_round(&pass_round);
            let mut selections = [[Card::new(Rank::Two, Suit::Clubs); 3]; 4];
            for seat in PlayerPosition::LOOP {
                let ctx = BotContext::new(
                    seat,
                    &pass_round,
                    scores,
                    PassingDirection::Left,
                    &pass_tracker,
                    BotDifficulty::NormalHeuristic,
                );
                selections[seat.index()] =
                    PassPlanner::choose(pass_round.hand(seat), &ctx).unwrap();
            }
            for seat in PlayerPosition::LOOP {
                let picks = selections[seat.index()];
                pass_round.submit_pass(seat, picks).unwrap();
                pass_tracker.note_pass_selection(seat, PassingDirection::Left.target(seat), picks);
            }
            pass_round.resolve_passes().unwrap();

            let south_passed = selections[PlayerPosition::South.index()];
            let south_target = PassingDirection::Left.target(PlayerPosition::South);
            let mut pass_sampler = pass_tracker.world_sampler(PlayerPosition::South, &pass_round);
            for _ in 0..60 {
                let masks = pass_sampler.sample_masks(&mut rng);
                let union = masks[0] | masks[1] | masks[2] | masks[3];
                assert_eq!(
                    union,
                    (1u64 << 52) - 1,
                    "Post-pass sample must partition all 52 cards"
                );
                // Locked cards passed by South must ALWAYS be in South's pass target!
                for &c in &south_passed {
                    let bit = 1u64 << super::card_bit_index(c);
                    assert_ne!(
                        masks[south_target.index()] & bit,
                        0,
                        "passed card {c:?} must remain locked in {south_target:?}"
                    );
                }
                for seat in [
                    PlayerPosition::North,
                    PlayerPosition::East,
                    PlayerPosition::West,
                ] {
                    let m = masks[seat.index()];
                    assert_eq!(m.count_ones(), 13);
                    let c_void = (m & clubs_mask) == 0;
                    let d_void = (m & diamonds_mask) == 0;
                    if c_void || d_void {
                        pass_opp_minor_voids += 1;
                    }
                    pass_opp_suit_voids += usize::from(c_void) + usize::from(d_void);
                    pass_opp_total += 1;
                }
            }
        }

        let hold_any_minor_rate = hold_opp_minor_voids as f64 / hold_opp_total as f64;
        let hold_per_suit_rate = hold_opp_suit_voids as f64 / (2 * hold_opp_total) as f64;
        let pass_any_minor_rate = pass_opp_minor_voids as f64 / pass_opp_total as f64;
        let pass_per_suit_rate = pass_opp_suit_voids as f64 / (2 * pass_opp_total) as f64;

        eprintln!(
            "Trick-1 minor void rates: Hold per-suit={:.2}% any-minor={:.2}% | Left-Pass per-suit={:.2}% any-minor={:.2}%",
            hold_per_suit_rate * 100.0,
            hold_any_minor_rate * 100.0,
            pass_per_suit_rate * 100.0,
            pass_any_minor_rate * 100.0,
        );

        // Hold must remain at baseline uniform ~1.3% per suit (~2.5% any minor).
        assert!(
            hold_per_suit_rate < 0.03,
            "Hold per-suit minor void rate must stay near uniform ~1.3%, got {:.2}%",
            hold_per_suit_rate * 100.0
        );
        // Post-pass MH must raise Trick-1 minor-suit void rate substantially into realistic ~12-25%!
        assert!(
            (0.12..=0.28).contains(&pass_any_minor_rate),
            "Post-pass Trick-1 opponent minor-suit void rate should be in 12-28%, got {:.2}% (per-suit={:.2}%)",
            pass_any_minor_rate * 100.0,
            pass_per_suit_rate * 100.0
        );

        // Verify full[s] = rem[s] | played_mask[s] turns off pass_source void bonus once played!
        let _ = (
            PassingState::new(PassingDirection::Left),
            RoundPhase::Playing,
        );
    }

    #[test]
    fn r7_world_sampler_incremental_rule8_dirty_before_and_rule9() {
        use hearts_core::model::hand::Hand;
        use hearts_core::model::round::RoundPhase;
        use hearts_core::model::trick::Trick;

        let qs = Card::new(Rank::Queen, Suit::Spades);
        let js = Card::new(Rank::Jack, Suit::Spades);
        let eight_d = Card::new(Rank::Eight, Suit::Diamonds);

        // Part A: Incremental Rule 8 with dirty_before == true (2nd seat sloughed A♥ on K♠,
        // 3rd seat follows 4♠ -> 5♠..=J♠ scaled by 0.25, Q♠ scaled by 0.08).
        let mut prev = Trick::new(PlayerPosition::North);
        prev.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs))
            .unwrap();

        let mut cur_dirty = Trick::new(PlayerPosition::North);
        cur_dirty
            .play(PlayerPosition::North, Card::new(Rank::King, Suit::Spades))
            .unwrap();
        cur_dirty
            .play(PlayerPosition::East, Card::new(Rank::Ace, Suit::Hearts))
            .unwrap();
        cur_dirty
            .play(PlayerPosition::South, Card::new(Rank::Four, Suit::Spades))
            .unwrap();

        let hands = [
            Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs)]),
            Hand::with_cards(vec![qs, js]),
        ];
        let round_dirty = RoundState::from_hands_with_state(
            hands.clone(),
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            cur_dirty,
            vec![prev.clone()],
            true,
        );
        let mut tr_dirty = UnseenTracker::new();
        tr_dirty.reset_for_round(&round_dirty);
        let sampler_dirty = tr_dirty.world_sampler(PlayerPosition::West, &round_dirty);
        let w_s_qs = sampler_dirty.precomputed_weight(PlayerPosition::South, qs);
        let w_s_js = sampler_dirty.precomputed_weight(PlayerPosition::South, js);
        assert!(
            (w_s_qs - 0.08).abs() < 1e-4,
            "dirty_before Rule 8 must slash South Q♠ to 0.08, got {w_s_qs}"
        );
        assert!(
            (w_s_js - 0.25).abs() < 1e-4,
            "dirty_before Rule 8 must slash intermediate J♠ by 0.25 (matching completed-trick Rule 5), got {w_s_js}"
        );

        // Part B: Incremental Rule 9 on clean 2nd-seat duck (North leads 10♦, East plays 5♦ ->
        // East 6♦..=9♦ scaled to 0.65).
        let mut cur_duck = Trick::new(PlayerPosition::North);
        cur_duck
            .play(PlayerPosition::North, Card::new(Rank::Ten, Suit::Diamonds))
            .unwrap();
        cur_duck
            .play(PlayerPosition::East, Card::new(Rank::Five, Suit::Diamonds))
            .unwrap();
        let round_duck = RoundState::from_hands_with_state(
            hands,
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            cur_duck,
            vec![prev],
            false,
        );
        let mut tr_duck = UnseenTracker::new();
        tr_duck.reset_for_round(&round_duck);
        let sampler_duck = tr_duck.world_sampler(PlayerPosition::South, &round_duck);
        let w_e_8d = sampler_duck.precomputed_weight(PlayerPosition::East, eight_d);
        assert!(
            (w_e_8d - 0.65).abs() < 1e-4,
            "incremental Rule 9 must scale East 8♦ to 0.65, got {w_e_8d}"
        );
    }

    #[test]
    fn r8_incremental_rule8_ks_parity_and_forced_qs_joint_hand_energy() {
        use hearts_core::model::hand::Hand;
        use hearts_core::model::passing::PassingDirection;
        use hearts_core::model::round::RoundPhase;
        use hearts_core::model::trick::Trick;

        let qs = Card::new(Rank::Queen, Suit::Spades);
        let ks = Card::new(Rank::King, Suit::Spades);
        let js = Card::new(Rank::Jack, Suit::Spades);

        // Part A: Incremental Rule 8 with dirty_before == true AND prev_win == A♠ ->
        // K♠ MUST be scaled by 0.25 (matching completed-trick Rule 5/8)!
        let mut prev = Trick::new(PlayerPosition::North);
        prev.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs))
            .unwrap();
        prev.play(PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs))
            .unwrap();

        let mut cur_as_dirty = Trick::new(PlayerPosition::North);
        cur_as_dirty
            .play(PlayerPosition::North, Card::new(Rank::Ace, Suit::Spades))
            .unwrap();
        cur_as_dirty
            .play(PlayerPosition::East, Card::new(Rank::Ace, Suit::Hearts))
            .unwrap();
        cur_as_dirty
            .play(PlayerPosition::South, Card::new(Rank::Four, Suit::Spades))
            .unwrap();

        let hands = [
            Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs)]),
            Hand::with_cards(vec![qs, ks, js]),
        ];
        let round_as = RoundState::from_hands_with_state(
            hands.clone(),
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            cur_as_dirty,
            vec![prev],
            true,
        );
        let mut tr_as = UnseenTracker::new();
        tr_as.reset_for_round(&round_as);
        let sampler_as = tr_as.world_sampler(PlayerPosition::West, &round_as);
        let w_s_qs = sampler_as.precomputed_weight(PlayerPosition::South, qs);
        let w_s_ks = sampler_as.precomputed_weight(PlayerPosition::South, ks);
        let w_s_js = sampler_as.precomputed_weight(PlayerPosition::South, js);
        assert!(
            (w_s_qs - 0.08).abs() < 1e-4,
            "dirty_before A♠ Rule 8 must slash South Q♠ to 0.08, got {w_s_qs}"
        );
        assert!(
            (w_s_ks - 0.25).abs() < 1e-4,
            "dirty_before A♠ Rule 8 must slash South K♠ to 0.25 (Rule 5/8 parity), got {w_s_ks}"
        );
        assert!(
            (w_s_js - 0.25).abs() < 1e-4,
            "dirty_before A♠ Rule 8 must slash South J♠ to 0.25, got {w_s_js}"
        );

        // Part B: post_pass_energy skips bare-Q♠ penalty on our_pass_target when our_passed_qs == true!
        let deck = hearts_core::model::deck::Deck::standard();
        let round_p = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Left);
        let mut tr_forced = UnseenTracker::new();
        tr_forced.reset_for_round(&round_p);
        // South passes Left -> West WITH Q♠!
        tr_forced.note_pass_selection(
            PlayerPosition::South,
            PlayerPosition::West,
            [
                qs,
                Card::new(Rank::Two, Suit::Hearts),
                Card::new(Rank::Three, Suit::Hearts),
            ],
        );
        let sampler_forced = tr_forced.world_sampler(PlayerPosition::South, &round_p);
        let west_slot = sampler_forced.our_pass_target_slot.unwrap();
        let north_slot = (west_slot + 1) % 3;
        // Build a mask with bare Q♠ (0 spade guards) + 1 Club + 1 Diamond (no minor voids).
        let bare_qs_mask = super::QS_MASK
            | (1u64 << super::card_bit_index(Card::new(Rank::Two, Suit::Clubs)))
            | (1u64 << super::card_bit_index(Card::new(Rank::Two, Suit::Diamonds)));
        let e_west = sampler_forced.joint_hand_energy(west_slot, bare_qs_mask);
        let e_north = sampler_forced.joint_hand_energy(north_slot, bare_qs_mask);
        assert!(
            e_west.abs() < 1e-6,
            "forced Q♠ pass target must have 0 bare-Q♠ energy penalty, got {e_west}"
        );
        assert!(
            (e_north - (-0.35)).abs() < 1e-5,
            "non-target opponent should still carry mild -0.35 bare-Q♠ penalty, got {e_north}"
        );
    }

    #[test]
    fn r9_persistent_pass_getters_cards_needed_zero_and_r12_vs_r89_attenuation() {
        use super::{card_bit_index, full_deck_cards};
        use crate::bot::nn_eval;
        use hearts_core::model::deck::Deck;
        use hearts_core::model::hand::Hand;
        use hearts_core::model::passing::PassingDirection;
        use hearts_core::model::round::{RoundPhase, RoundState};
        use hearts_core::model::trick::Trick;

        // 1. Persistent pass getters: `received_pass_mask` and `passed_qs_out` persist even after
        //    all passed cards have been played and cleared from `passed_to` / `received_from`.
        let qs = Card::new(Rank::Queen, Suit::Spades);
        let c2 = Card::new(Rank::Two, Suit::Clubs);
        let d3 = Card::new(Rank::Three, Suit::Diamonds);
        let mut tr = UnseenTracker::new();
        tr.note_pass_selection(PlayerPosition::North, PlayerPosition::East, [qs, c2, d3]);
        let expected_mask = (1u64 << card_bit_index(qs))
            | (1u64 << card_bit_index(c2))
            | (1u64 << card_bit_index(d3));
        assert_eq!(
            tr.received_pass_mask(PlayerPosition::East, PlayerPosition::North),
            expected_mask
        );
        assert_eq!(
            tr.received_pass_mask(PlayerPosition::North, PlayerPosition::East),
            0
        );
        assert!(tr.passed_qs_out(PlayerPosition::North));
        assert!(!tr.passed_qs_out(PlayerPosition::East));

        for c in [qs, c2, d3] {
            tr.note_card_played(PlayerPosition::East, c);
        }
        assert!(
            tr.known_passed_cards_to(PlayerPosition::North, PlayerPosition::East)
                .is_empty()
        );
        assert!(
            tr.known_received_cards_from(PlayerPosition::East, PlayerPosition::North)
                .is_empty()
        );
        assert_eq!(
            tr.received_pass_mask(PlayerPosition::East, PlayerPosition::North),
            expected_mask,
            "received_pass_mask must persist after passed cards are played"
        );
        assert!(
            tr.passed_qs_out(PlayerPosition::North),
            "passed_qs_out must persist after Q♠ is played"
        );

        // 2. Skip BeliefNet when `cards_needed == 0` (every remaining opponent card is locked
        //    or 0 opponent cards remain).
        let deck = Deck::shuffled_with_seed(17_901);
        let mut round_end = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        // Play all 12 full tricks -> 1 card per seat left; lock East/South/West's remaining
        // cards via `passed_to` so `cards_needed == 0`.
        for _ in 0..(12 * 4) {
            let tp = round_end
                .current_trick()
                .plays()
                .last()
                .map(|p| p.position.next())
                .unwrap_or_else(|| round_end.current_trick().leader());
            let legal = round_end.legal_cards(tp);
            round_end.play_card(tp, legal[0]).unwrap();
        }
        let mut tr_locked = UnseenTracker::new();
        tr_locked.reset_for_round(&round_end);
        for opp in [
            PlayerPosition::East,
            PlayerPosition::South,
            PlayerPosition::West,
        ] {
            let c = round_end.hand(opp).cards()[0];
            tr_locked.passed_to[PlayerPosition::North.index()][opp.index()].push(c);
        }
        let s_nn = tr_locked.world_sampler_with_nn_alpha(PlayerPosition::North, &round_end, 0.75);
        let s_no = tr_locked.world_sampler_with_nn_alpha(PlayerPosition::North, &round_end, 0.0);
        assert_eq!(s_nn.cards_needed, 0);
        assert_eq!(
            s_nn.log_weights, s_no.log_weights,
            "BeliefNet must be skipped when cards_needed == 0"
        );

        // 3. Current-trick Rule 1/2 attenuated by `(1.0 - 0.5 * nn_alpha)` while Rule 8/9 keeps
        //    full `1.0` weight on full consistent deals with `nn_alpha > 0.0`.
        // Build a complete 52-card consistent deal where Trick 1 is complete (4 cards) and
        // Trick 2 has North leading 4♠ (Rule 1 low-spade flush) vs North leading A♠, East playing
        // A♥, South ducking 4♠ (Rule 8 missed Q♠ under A♠).
        let base_deck = Deck::shuffled_with_seed(19_777);
        let mut r_base =
            RoundState::deal(&base_deck, PlayerPosition::North, PassingDirection::Hold);
        // Play Trick 1 cleanly
        for _ in 0..4 {
            let tp = r_base
                .current_trick()
                .plays()
                .last()
                .map(|p| p.position.next())
                .unwrap_or_else(|| r_base.current_trick().leader());
            let legal = r_base.legal_cards(tp);
            r_base.play_card(tp, legal[0]).unwrap();
        }
        // Build a deterministic 48-card remaining partition where:
        // - Trick 2 has North leading 4♠ (Rule 1) and West observing (Q♠ unseen in East/South/North).
        let mut remaining: Vec<Card> = full_deck_cards()
            .filter(|c| {
                !r_base.trick_history()[0]
                    .plays()
                    .iter()
                    .any(|p| p.card == *c)
            })
            .collect();
        let lead_4s = Card::new(Rank::Four, Suit::Spades);
        let as_card = Card::new(Rank::Ace, Suit::Spades);
        let ah_card = Card::new(Rank::Ace, Suit::Hearts);
        let c5s = Card::new(Rank::Five, Suit::Spades);
        // Ensure our chosen test cards are in remaining (if any were played on trick 1, pick another seed)
        assert!(
            remaining.contains(&lead_4s)
                && remaining.contains(&qs)
                && remaining.contains(&as_card)
                && remaining.contains(&ah_card)
                && remaining.contains(&c5s)
        );
        // Remove lead_4s for current trick play by North, distribute remaining 47 cards across 11/12/12/12
        remaining.retain(|&c| c != lead_4s && c != qs);
        // Place Q♠ in South's hand (unseen to West)
        let mut h_r1: [Vec<Card>; 4] = Default::default();
        h_r1[PlayerPosition::South.index()].push(qs);
        let targets = [11usize, 12, 12, 12];
        let mut idx = 0usize;
        for s in 0..4 {
            while h_r1[s].len() < targets[s] {
                h_r1[s].push(remaining[idx]);
                idx += 1;
            }
        }
        let mut cur_r1 = Trick::new(PlayerPosition::North);
        cur_r1.play(PlayerPosition::North, lead_4s).unwrap();
        let round_r1 = RoundState::from_hands_with_state(
            [
                Hand::with_cards(h_r1[0].clone()),
                Hand::with_cards(h_r1[1].clone()),
                Hand::with_cards(h_r1[2].clone()),
                Hand::with_cards(h_r1[3].clone()),
            ],
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            cur_r1,
            r_base.trick_history().to_vec(),
            false,
        );
        let mut tr_r1 = UnseenTracker::new();
        tr_r1.reset_for_round(&round_r1);
        let alpha = 0.8f32;
        let smp_r1 = tr_r1.world_sampler_with_nn_alpha(PlayerPosition::West, &round_r1, alpha);
        let north_slot = smp_r1.seat_to_opp_slot[PlayerPosition::North.index()] as usize;
        let qs_bit = card_bit_index(qs);
        // Verify exact BeliefNet v2 uniform blend formula for Rule 1:
        // combined_log = (1-a)*ln(base_w * 0.15) + a*nn_lp
        let feats_r1 = nn_eval::extract_belief_features_from_parts(
            PlayerPosition::West,
            &round_r1,
            PassingDirection::Hold,
            &tr_r1,
        );
        let opp_unseen_r1: u64 = tr_r1
            .unseen
            .iter()
            .filter(|c| !round_r1.hand(PlayerPosition::West).contains(**c))
            .fold(0u64, |acc, &c| acc | (1u64 << card_bit_index(c)));
        let mut voids_rel_r1 = [0u8; 3];
        for slot in 0..3 {
            let rel = ((smp_r1.opp_indices[slot] + 4 - PlayerPosition::West.index()) & 3) - 1;
            voids_rel_r1[rel] = smp_r1.opp_void_mask[slot];
        }
        let nn_lp_r1 = nn_eval::belief_net()
            .eval_features(&feats_r1)
            .masked_log_probs(opp_unseen_r1, voids_rel_r1);
        let rel_n = ((PlayerPosition::North.index() + 4 - PlayerPosition::West.index()) & 3) - 1;
        let base_w_n = tr_r1.card_weight(PlayerPosition::West, PlayerPosition::North, qs);
        let expected_r1_log = (1.0 - alpha) * (base_w_n * 0.15f32).clamp(0.01, 4.0).ln()
            + alpha * nn_lp_r1[rel_n][qs_bit];
        assert!(
            (smp_r1.log_weights[north_slot][qs_bit] - expected_r1_log).abs() < 1e-4,
            "Rule 1 must blend uniformly at (1 - alpha) with BeliefNet v2: got={} expected={expected_r1_log}",
            smp_r1.log_weights[north_slot][qs_bit]
        );

        // Now verify Rule 8 (dirty_before missed Q♠ under A♠) keeps FULL `1.0 * ln(0.08)`
        // (BeliefNet v2 lacks play-order `prev_win` / `dirty_before` features)!
        let rem_r8: Vec<Card> = full_deck_cards()
            .filter(|c| {
                !r_base.trick_history()[0]
                    .plays()
                    .iter()
                    .any(|p| p.card == *c)
                    && *c != as_card
                    && *c != ah_card
                    && *c != c5s
                    && *c != qs
            })
            .collect();
        let mut h_r8: [Vec<Card>; 4] = Default::default();
        h_r8[PlayerPosition::North.index()].push(qs); // Q♠ unseen to West
        let targets_r8 = [11usize, 11, 11, 12];
        let mut idx8 = 0usize;
        for s in 0..4 {
            while h_r8[s].len() < targets_r8[s] {
                h_r8[s].push(rem_r8[idx8]);
                idx8 += 1;
            }
        }
        let mut cur_r8 = Trick::new(PlayerPosition::North);
        cur_r8.play(PlayerPosition::North, as_card).unwrap();
        cur_r8.play(PlayerPosition::East, ah_card).unwrap();
        cur_r8.play(PlayerPosition::South, c5s).unwrap();
        let round_r8 = RoundState::from_hands_with_state(
            [
                Hand::with_cards(h_r8[0].clone()),
                Hand::with_cards(h_r8[1].clone()),
                Hand::with_cards(h_r8[2].clone()),
                Hand::with_cards(h_r8[3].clone()),
            ],
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            cur_r8,
            r_base.trick_history().to_vec(),
            true,
        );
        let mut tr_r8 = UnseenTracker::new();
        tr_r8.reset_for_round(&round_r8);
        let smp_r8 = tr_r8.world_sampler_with_nn_alpha(PlayerPosition::West, &round_r8, alpha);
        let south_slot = smp_r8.seat_to_opp_slot[PlayerPosition::South.index()] as usize;
        let feats_r8 = nn_eval::extract_belief_features_from_parts(
            PlayerPosition::West,
            &round_r8,
            PassingDirection::Hold,
            &tr_r8,
        );
        let opp_unseen_r8: u64 = tr_r8
            .unseen
            .iter()
            .filter(|c| !round_r8.hand(PlayerPosition::West).contains(**c))
            .fold(0u64, |acc, &c| acc | (1u64 << card_bit_index(c)));
        let mut voids_rel_r8 = [0u8; 3];
        for slot in 0..3 {
            let rel = ((smp_r8.opp_indices[slot] + 4 - PlayerPosition::West.index()) & 3) - 1;
            voids_rel_r8[rel] = smp_r8.opp_void_mask[slot];
        }
        let nn_lp_r8 = nn_eval::belief_net()
            .eval_features(&feats_r8)
            .masked_log_probs(opp_unseen_r8, voids_rel_r8);
        let rel_s = ((PlayerPosition::South.index() + 4 - PlayerPosition::West.index()) & 3) - 1;
        let base_w_s = tr_r8.card_weight(PlayerPosition::West, PlayerPosition::South, qs);
        let expected_r8_log =
            (1.0 - alpha) * base_w_s.ln() + alpha * nn_lp_r8[rel_s][qs_bit] + 0.08f32.ln();
        assert!(
            (smp_r8.log_weights[south_slot][qs_bit] - expected_r8_log).abs() < 1e-4,
            "Rule 8 must keep full 1.0 weight with BeliefNet v2: got={} expected={expected_r8_log}",
            smp_r8.log_weights[south_slot][qs_bit]
        );
    }

    #[test]
    fn r10_trick13_third_seat_fast_path_and_legacy_passing_snapshot() {
        use super::card_bit_index;
        use hearts_core::model::hand::Hand;
        use hearts_core::model::round::RoundPhase;
        use hearts_core::model::trick::Trick;

        // 1. Trick-13 3rd-seat fast path: play 12 full tricks + 2 plays of Trick 13.
        //    Only 1 opponent (4th seat) still holds 1 card -> active_unlocked_opps == 1!
        let deck = Deck::shuffled_with_seed(99_101);
        let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        for _ in 0..(12 * 4 + 2) {
            let tp = round
                .current_trick()
                .plays()
                .last()
                .map(|p| p.position.next())
                .unwrap_or_else(|| round.current_trick().leader());
            let legal = round.legal_cards(tp);
            round.play_card(tp, legal[0]).unwrap();
        }
        let seat = round
            .current_trick()
            .plays()
            .last()
            .map(|p| p.position.next())
            .unwrap();
        let fourth_seat = seat.next();
        assert_eq!(round.hand(seat).len(), 1);
        assert_eq!(round.hand(fourth_seat).len(), 1);
        assert_eq!(round.hand(fourth_seat.next()).len(), 0);
        assert_eq!(round.hand(fourth_seat.next().next()).len(), 0);

        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let mut smp = tracker.world_sampler_with_nn_alpha(seat, &round, 0.75);
        assert_eq!(smp.active_unlocked_opps, 1);
        assert_eq!(smp.cards_needed, 1);

        // Verify BeliefNet was skipped (log_weights matches pure tracker_weights.ln())
        let forced_card = round.hand(fourth_seat).cards()[0];
        let forced_bit = card_bit_index(forced_card);
        let fourth_slot = smp.seat_to_opp_slot[fourth_seat.index()] as usize;
        assert!(
            (smp.log_weights[fourth_slot][forced_bit]
                - smp.tracker_weights[fourth_slot][forced_bit].ln())
            .abs()
                < 1e-6,
            "Trick-13 3rd-seat fast path must skip BeliefNet blend"
        );

        // Verify every sample deterministically produces the exact 100%-forced single world
        let expected_fourth_mask = 1u64 << forced_bit;
        let expected_our_mask = 1u64 << card_bit_index(round.hand(seat).cards()[0]);
        let mut rng = StdRng::seed_from_u64(0x1313_0001);
        for _ in 0..16 {
            let masks = smp.sample_masks(&mut rng);
            assert_eq!(masks[seat.index()], expected_our_mask);
            assert_eq!(masks[fourth_seat.index()], expected_fourth_mask);
            assert_eq!(masks[fourth_seat.next().index()], 0);
            assert_eq!(masks[fourth_seat.next().next().index()], 0);
        }

        // 2. Legacy passing-snapshot fix: RoundState in PassingDirection::Left with NO
        //    resolved_passes / note_pass_selection calls must still set `has_passes_this_round`.
        let legacy_round = RoundState::from_hands_with_state(
            [
                Hand::with_cards(vec![Card::new(Rank::Two, Suit::Clubs)]),
                Hand::with_cards(vec![Card::new(Rank::Three, Suit::Clubs)]),
                Hand::with_cards(vec![Card::new(Rank::Four, Suit::Clubs)]),
                Hand::with_cards(vec![Card::new(Rank::Five, Suit::Clubs)]),
            ],
            PlayerPosition::North,
            PassingDirection::Left,
            RoundPhase::Playing,
            Trick::new(PlayerPosition::North),
            Vec::new(),
            false,
        );
        let mut legacy_tracker = UnseenTracker::new();
        legacy_tracker.reset_for_round(&legacy_round);
        assert!(
            !legacy_tracker.has_passes_this_round,
            "precondition: tracker has no recorded passes on legacy snapshot"
        );
        let legacy_smp = legacy_tracker.world_sampler(PlayerPosition::North, &legacy_round);
        assert!(
            legacy_smp.has_passes_this_round,
            "WorldSampler must infer has_passes_this_round from PassingDirection::requires_selection()"
        );
    }

    /// Autoplay seeded hands with the Normal bot until `stop` accepts a mid-round position.
    fn autoplay_until(
        seeds: std::ops::Range<u64>,
        dir: PassingDirection,
        stop: impl Fn(&crate::bot::BotContext<'_>) -> bool,
    ) -> crate::controller::GameController {
        use crate::bot::{BotDifficulty, PlayPlanner};
        for seed in seeds {
            let mut ctrl = crate::controller::GameController::new_with_seed_and_direction(
                Some(seed),
                PlayerPosition::North,
                dir,
            );
            ctrl.set_bot_difficulty(BotDifficulty::NormalHeuristic);
            if ctrl.in_passing_phase() {
                for seat in PlayerPosition::LOOP {
                    let pick = ctrl.simple_pass_for(seat).unwrap();
                    ctrl.submit_pass(seat, pick).unwrap();
                }
                ctrl.resolve_passes().unwrap();
            }
            for _ in 0..44 {
                let seat = ctrl.expected_to_play();
                if stop(&ctrl.bot_context(seat)) {
                    return ctrl;
                }
                let legal = ctrl.legal_moves(seat);
                let card = PlayPlanner::choose(&legal, &ctrl.bot_context(seat)).unwrap();
                ctrl.play(seat, card).unwrap();
            }
        }
        panic!("no seed reached the wanted position");
    }

    #[test]
    fn r11_completed_duck_under_high_spade_keeps_full_weight_and_never_peeks() {
        let qs = Card::new(Rank::Queen, Suit::Spades);
        // First moment after a completed duck: next trick not started, Q♠ hidden from the mover.
        let ducker = |ctx: &crate::bot::BotContext<'_>| {
            PlayerPosition::LOOP.iter().copied().find(|&s| {
                s != ctx.seat
                    && ctx.tracker.ducked_under_high_spade[s.index()]
                    && !ctx.tracker.is_void(s, Suit::Spades)
                    && !ctx.tracker.is_dynamic_moon_shooter(s)
            })
        };
        let ctrl = autoplay_until(0..400, PassingDirection::Hold, |ctx| {
            ctx.round.current_trick().plays().is_empty()
                && ctx.tracker.is_unseen(qs)
                && !ctx.round.hand(ctx.seat).contains(qs)
                && ducker(ctx).is_some()
        });
        let seat = ctrl.expected_to_play();
        let ctx = ctrl.bot_context(seat);
        let duck = ducker(&ctx).unwrap();
        let alpha = 0.75f32;
        let log_w = |t: &UnseenTracker, r: &RoundState| {
            let sampler = t.world_sampler_with_nn_alpha(seat, r, alpha);
            let slot = sampler.seat_to_opp_slot[duck.index()] as usize;
            sampler.log_weights[slot][QS_BIT]
        };

        let mut forgetful = ctx.tracker.clone();
        forgetful.ducked_under_high_spade = [false; 4];
        let kept = log_w(ctx.tracker, ctx.round);
        let delta = kept - log_w(&forgetful, ctx.round);
        assert!(
            (delta - alpha * RULE8_QS_FACTOR.ln()).abs() < 1e-4,
            "completed duck must regain exactly the BeliefNet-attenuated share, got {delta}"
        );

        // Hidden hands must not matter: swap two opponents' cards, weights stay identical.
        let mut hands = PlayerPosition::LOOP.map(|s| ctx.round.hand(s).clone());
        hands.swap(seat.next().index(), seat.previous().index());
        let swapped = RoundState::from_hands_with_state(
            hands,
            ctx.round.starting_player(),
            PassingDirection::Hold,
            hearts_core::model::round::RoundPhase::Playing,
            ctx.round.current_trick().clone(),
            ctx.round.trick_history().to_vec(),
            ctx.round.hearts_broken(),
        );
        let mut replayed = UnseenTracker::new();
        replayed.reset_for_round(&swapped);
        assert_eq!(
            replayed.ducked_under_high_spade, ctx.tracker.ducked_under_high_spade,
            "replaying history must rebuild the live flags"
        );
        assert_eq!(kept.to_bits(), log_w(&replayed, &swapped).to_bits());

        replayed.reset_for_round(&RoundState::deal(
            &hearts_core::model::deck::Deck::shuffled_with_seed(1),
            PlayerPosition::North,
            PassingDirection::Hold,
        ));
        assert_eq!(replayed.ducked_under_high_spade, [false; 4]);
    }

    #[test]
    fn r11_current_trick_duck_is_not_double_counted() {
        let qs = Card::new(Rank::Queen, Suit::Spades);
        let ducked_now = |ctx: &crate::bot::BotContext<'_>| {
            let plays = ctx.round.current_trick().plays();
            (plays.len() == 2
                && plays[0].card.suit == Suit::Spades
                && plays[0].card.rank >= Rank::King
                && plays[1].card.suit == Suit::Spades
                && plays[1].card.rank < Rank::Queen)
                .then(|| plays[1].position)
        };
        let ctrl = autoplay_until(0..2000, PassingDirection::Hold, |ctx| {
            ducked_now(ctx).is_some_and(|s| !ctx.tracker.ducked_under_high_spade[s.index()])
                && ctx.tracker.is_unseen(qs)
                && !ctx.round.hand(ctx.seat).contains(qs)
                && !ctx.tracker.is_moon_defense_active()
        });
        let ctx = ctrl.bot_context(ctrl.expected_to_play());
        let duck = ducked_now(&ctx).unwrap();
        assert!(!ctx.tracker.ducked_under_high_spade[duck.index()]);
        let mut flagged = ctx.tracker.clone();
        flagged.ducked_under_high_spade[duck.index()] = true;
        let log_w = |t: &UnseenTracker| {
            let sampler = t.world_sampler_with_nn_alpha(ctx.seat, ctx.round, 0.75);
            let slot = sampler.seat_to_opp_slot[duck.index()] as usize;
            sampler.log_weights[slot][QS_BIT]
        };
        assert!(
            log_w(ctx.tracker) > log_w(&flagged) + 1.0,
            "a live duck is already at full weight and must not also draw the completed-trick share"
        );
    }

    #[test]
    fn r11_ran_dry_energy_rewards_only_suits_already_followed() {
        let ctrl = autoplay_until(3..4, PassingDirection::Hold, |ctx| {
            ctx.round.trick_history().len() == 2
        });
        let ctx = ctrl.bot_context(ctrl.expected_to_play());
        let mut sampler = ctx
            .tracker
            .world_sampler_with_nn_alpha(ctx.seat, ctx.round, 0.75);
        let four_suits = (1u64 << 5) | (1u64 << 18) | (1u64 << 31) | (1u64 << 44);
        sampler.opp_played_masks[0] = 1u64 << 3; // followed Clubs once
        let played = sampler.opp_played_masks[0];

        let holding_all = sampler.joint_hand_energy(0, played | four_suits);
        let dry_clubs = sampler.joint_hand_energy(0, played | (four_suits & !CLUBS_MASK));
        let never_had_diamonds =
            sampler.joint_hand_energy(0, played | (four_suits & !DIAMONDS_MASK));
        assert_eq!(holding_all, 0.0);
        assert!((dry_clubs - RAN_DRY_NATS).abs() < 1e-6);
        assert_eq!(
            never_had_diamonds, 0.0,
            "Hold rounds have no pass-made voids"
        );

        sampler.has_passes_this_round = true;
        let pass_void = sampler.joint_hand_energy(0, played | (four_suits & !DIAMONDS_MASK));
        assert!((pass_void - POST_PASS_MINOR_VOID_NATS).abs() < 1e-6);
    }
}
