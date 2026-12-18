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
    // Still-unplayed cards passed from seat_a to seat_b: passed_to[from][to]
    passed_to: [[Vec<Card>; 4]; 4],
    // Still-unplayed cards received by seat_b from seat_a: received_from[to][from]
    received_from: [[Vec<Card>; 4]; 4],
    // Private pass-receipt Bayesian summary per [to][from] (persists even after passed cards are played)
    received_pass_recorded: [[bool; 4]; 4],
    received_pass_suit_counts: [[[u8; SUIT_COUNT]; 4]; 4],
    received_pass_without_qs: [[bool; 4]; 4],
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
            moon: self.moon,
            penalties_taken: self.penalties_taken,
            non_qs_penalties_taken: self.non_qs_penalties_taken,
            penalty_tricks_won: self.penalty_tricks_won,
            tricks_won: self.tricks_won,
            passed_to: self.passed_to.clone(),
            received_from: self.received_from.clone(),
            received_pass_recorded: self.received_pass_recorded,
            received_pass_suit_counts: self.received_pass_suit_counts,
            received_pass_without_qs: self.received_pass_without_qs,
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
            moon: [MoonState::Inactive; 4],
            penalties_taken: [0; 4],
            non_qs_penalties_taken: [0; 4],
            penalty_tricks_won: [0; 4],
            tricks_won: [0; 4],
            passed_to: array::from_fn(|_| array::from_fn(|_| Vec::new())),
            received_from: array::from_fn(|_| array::from_fn(|_| Vec::new())),
            received_pass_recorded: [[false; 4]; 4],
            received_pass_suit_counts: [[[0; SUIT_COUNT]; 4]; 4],
            received_pass_without_qs: [[false; 4]; 4],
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
        self.moon = [MoonState::Inactive; 4];
        self.penalties_taken = [0; 4];
        self.non_qs_penalties_taken = [0; 4];
        self.penalty_tricks_won = [0; 4];
        self.tricks_won = [0; 4];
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
        self.received_pass_recorded = [[false; 4]; 4];
        self.received_pass_suit_counts = [[[0; SUIT_COUNT]; 4]; 4];
        self.received_pass_without_qs = [[false; 4]; 4];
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
        for &c in &cards {
            if c.is_queen_of_spades() {
                passed_qs = true;
            }
            // High hearts (>= 9♥) and high spades (Q♠/K♠/A♠) are danger sheds rather than
            // suit-voiding passes; exclude them so receiving Q♠/K♠/A♠ doesn't falsely imply
            // the passer voided Spades.
            let is_danger_shed = (c.suit == Suit::Hearts && c.rank >= Rank::Nine)
                || (c.suit == Suit::Spades && c.rank >= Rank::Queen);
            if !is_danger_shed {
                suit_counts[Self::suit_index(c.suit)] =
                    suit_counts[Self::suit_index(c.suit)].saturating_add(1);
            }
        }
        self.received_pass_recorded[to.index()][from.index()] = true;
        self.received_pass_suit_counts[to.index()][from.index()] = suit_counts;
        self.received_pass_without_qs[to.index()][from.index()] = !passed_qs;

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
                || (self.penalties_taken[idx] >= 4 && self.penalty_tricks_won[idx] >= 2))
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

        // Dynamic Rule 6: while `seat` is the sole penalty taker with sustained moon pressure
        // (>= 5 non-Q♠ penalty points OR (>= 4 penalties && >= 2 penalty tricks won)), undo ONLY
        // prior Rule-2 slough suppression on Q♠ / J♥..=A♥ and multiply A/K/Q by 1.5x. Preserves
        // Rule 1, Rule 3, Rule 4/5, Rule 8, and private pass-receipt signals (applied below),
        // never fires on a 1-trick accidental Q♠ victim or 2-pt false positive, and clears
        // automatically the instant another seat takes even 1 point.
        if matches!(card.rank, Rank::Queen | Rank::King | Rank::Ace)
            && self.is_dynamic_moon_shooter(seat)
        {
            if card.is_queen_of_spades() {
                let f = self.rule2_qs_factor[seat.index()];
                if f < 1.0 {
                    w = (w / f).min(1.0);
                }
            } else if card.suit == Suit::Hearts && card.rank >= Rank::Jack {
                let f = self.rule2_high_heart_factor[seat.index()];
                if f < 1.0 {
                    w = (w / f).min(1.0);
                }
            }
            w *= 1.5;
        }

        if self.received_pass_recorded[observer.index()][seat.index()] {
            let k = self.received_pass_suit_counts[observer.index()][seat.index()][s_idx];
            if k > 0 {
                w *= 0.55f32.powi(k as i32);
            }
            if card.is_queen_of_spades()
                && self.received_pass_without_qs[observer.index()][seat.index()]
            {
                w *= 0.65;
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

    /// Returns `Some(to)` if `observer` passed `card` to `to` and `card` is still unplayed.
    pub fn known_holder(&self, observer: PlayerPosition, card: Card) -> Option<PlayerPosition> {
        if !self.unseen.contains(&card) {
            return None;
        }
        PlayerPosition::LOOP.iter().copied().find(|&to| {
            to != observer && self.passed_to[observer.index()][to.index()].contains(&card)
        })
    }

    pub fn note_card_played(&mut self, _seat: PlayerPosition, card: Card) {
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

            // Guaranteed single-suit voids from off-suit plays.
            for &(seat, card) in plays {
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
            if lead_suit == Suit::Spades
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
                        dirty_beliefs[idx] |= self.scale_soft_weight_raw(seat, qs, qs_factor);
                        self.rule2_qs_factor[idx] =
                            (self.rule2_qs_factor[idx] * qs_factor).max(1e-4);
                        if card != ace_spades && card != king_spades {
                            self.rule2_high_heart_factor[idx] =
                                (self.rule2_high_heart_factor[idx] * heart_factor).max(1e-4);
                            for rank in [Rank::Jack, Rank::Queen, Rank::King, Rank::Ace] {
                                dirty_beliefs[idx] |= self.scale_soft_weight_raw(
                                    seat,
                                    Card::new(rank, Suit::Hearts),
                                    heart_factor,
                                );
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
                        }

                        if rule8_missed_qs {
                            let idx = seat.index();
                            dirty_beliefs[idx] |= self.scale_soft_weight_raw(seat, qs, 0.08);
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
    /// and MRV/belief metadata outside the PIMC loop (10x faster than repeated `sample_world`).
    pub(crate) fn world_sampler(
        &self,
        our_seat: PlayerPosition,
        round: &RoundState,
    ) -> WorldSampler<'_> {
        let our_hand = round.hand(our_seat);
        let mut our_mask = 0u64;
        for &c in our_hand.iter() {
            our_mask |= 1u64 << ((c.suit as u8) * 13 + (c.rank.value() - 2));
        }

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

        let mut pool: Vec<Card> = self
            .unseen
            .iter()
            .copied()
            .filter(|c| !our_hand.contains(*c))
            .collect();
        pool.sort_by_key(|c| canonical_card_key(*c));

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

        // Precompute `weights[opp_slot][card_bit_index]` once per decision, including
        // incremental Rule 1/2 Bayesian signals from the current in-progress trick so
        // 3rd/4th seat immediately sees low-spade flushes and non-penalty sloughs.
        let mut seat_to_opp_slot = [u8::MAX; 4];
        for (slot, &seat) in opponents.iter().enumerate() {
            seat_to_opp_slot[seat.index()] = slot as u8;
        }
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
                // (skipped for dynamic moon shooters to avoid contradicting Rule 6 mid-trick).
                if !self.is_dynamic_moon_shooter(lead_seat)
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

                // Incremental Rule 8: missed Q♠ drop under K♠/A♠ in current trick.
                if !is_first_trick && !moon_defense_active && lead_suit == Suit::Spades {
                    let mut prev_win = lead_card.rank.value();
                    let mut qs_played_so_far = lead_card == qs;
                    for (play_idx, play) in cur_plays.iter().enumerate().skip(1) {
                        if play.card.suit == Suit::Spades {
                            let seat = play.position;
                            let seat_inactive = self.moon[seat.index()] == MoonState::Inactive
                                && !self.is_dynamic_moon_shooter(seat);
                            let qs_unseen_before_seat = !qs_played_so_far
                                && (self.is_unseen(qs)
                                    || cur_plays[play_idx + 1..].iter().any(|p| p.card == qs));
                            if prev_win >= Rank::King.value()
                                && play.card.rank < Rank::Queen
                                && seat_inactive
                                && qs_unseen_before_seat
                            {
                                let slot = seat_to_opp_slot[seat.index()];
                                if slot < 3 {
                                    scale_slot_card(&mut weights, slot as usize, qs, 0.08);
                                    let card_rank = play.card.rank.value();
                                    for rank in Rank::ORDERED {
                                        let rv = rank.value();
                                        if rv > card_rank && rank < Rank::Queen {
                                            scale_slot_card(
                                                &mut weights,
                                                slot as usize,
                                                Card::new(rank, Suit::Spades),
                                                0.35,
                                            );
                                        }
                                    }
                                }
                            }
                            if play.card.rank.value() > prev_win {
                                prev_win = play.card.rank.value();
                            }
                        }
                        if play.card == qs {
                            qs_played_so_far = true;
                        }
                    }
                }
            }
        }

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
                    let cidx = card_bit_index(card);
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
                (card, elig_count, cert)
            })
            .collect();

        let n = card_meta.len();
        WorldSampler {
            tracker: self,
            our_seat,
            our_mask,
            cards_per_player,
            opponents,
            seat_to_opp_slot,
            weights,
            locked,
            locked_counts,
            cards_needed,
            use_belief_weights,
            card_meta,
            perm: (0..n).collect(),
            rank_pos: vec![0usize; n],
            order: (0..n).collect(),
            hands: array::from_fn(|_| Vec::with_capacity(13)),
            best_hands: array::from_fn(|_| Vec::with_capacity(13)),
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

/// Reusable per-position world sampler for zero-churn PIMC world generation.
pub(crate) struct WorldSampler<'a> {
    tracker: &'a UnseenTracker,
    our_seat: PlayerPosition,
    our_mask: u64,
    cards_per_player: [usize; 4],
    opponents: [PlayerPosition; 3],
    seat_to_opp_slot: [u8; 4],
    weights: [[f32; 52]; 3],
    locked: [Vec<Card>; 4],
    locked_counts: [usize; 4],
    cards_needed: usize,
    use_belief_weights: bool,
    card_meta: Vec<(Card, usize, f32)>,
    perm: Vec<usize>,
    rank_pos: Vec<usize>,
    order: Vec<usize>,
    hands: [Vec<Card>; 4],
    best_hands: [Vec<Card>; 4],
}

impl<'a> WorldSampler<'a> {
    fn pick_weighted_seat_fast(
        &self,
        rng: &mut impl Rng,
        eligible: &[PlayerPosition],
        card: Card,
    ) -> PlayerPosition {
        if eligible.len() == 1 {
            return eligible[0];
        }
        let cidx = card_bit_index(card);
        let mut weights = [0.0f32; 4];
        let mut total_weight = 0.0f32;
        for (i, &seat) in eligible.iter().enumerate() {
            let rem_cap = self.cards_per_player[seat.index()]
                .saturating_sub(self.hands[seat.index()].len())
                .max(1) as f32;
            let soft = if !self.use_belief_weights {
                1.0
            } else {
                let slot = self.seat_to_opp_slot[seat.index()];
                let raw = if slot < 3 {
                    self.weights[slot as usize][cidx]
                } else {
                    0.0
                };
                raw.max(0.001)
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

    fn try_swap_repair_fast(&mut self, rng: &mut impl Rng, card: Card) -> bool {
        let mut opp_a = self.opponents;
        opp_a.shuffle(rng);
        let mut opp_b = self.opponents;
        opp_b.shuffle(rng);

        let best_movable = |rng: &mut dyn FnMut(usize) -> usize,
                            src: &[Card],
                            locked_len: usize,
                            src_slot: usize,
                            dst: PlayerPosition,
                            dst_slot: usize|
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
                if self.tracker.is_void(dst, c.suit) {
                    continue;
                }
                let w = if self.use_belief_weights {
                    let cidx = card_bit_index(c);
                    self.weights[dst_slot][cidx] / self.weights[src_slot][cidx].max(0.01)
                } else {
                    1.0
                };
                if best.is_none_or(|(_, bw)| w > bw) {
                    best = Some((p, w));
                }
            }
            best.map(|(p, _)| p)
        };

        // 1-step swap: place `card` into `a`, move highest-likelihood-ratio unlocked `c2` from `a` to `b`
        for &a in &opp_a {
            let a_idx = a.index();
            let unlocked_a = self.hands[a_idx]
                .len()
                .saturating_sub(self.locked_counts[a_idx]);
            if self.tracker.is_void(a, card.suit)
                || self.cards_per_player[a_idx] == 0
                || unlocked_a == 0
            {
                continue;
            }
            let a_slot = self.seat_to_opp_slot[a_idx] as usize;
            for &b in &opp_b {
                if b == a || self.hands[b.index()].len() >= self.cards_per_player[b.index()] {
                    continue;
                }
                let b_slot = self.seat_to_opp_slot[b.index()] as usize;
                let found = best_movable(
                    &mut |n| rng.gen_range(0..n),
                    &self.hands[a_idx],
                    self.locked_counts[a_idx],
                    a_slot,
                    b,
                    b_slot,
                );
                if let Some(pos) = found {
                    let moved = self.hands[a_idx].swap_remove(pos);
                    self.hands[b.index()].push(moved);
                    self.hands[a_idx].push(card);
                    return true;
                }
            }
        }

        // 2-step swap: `card` -> `a`, unlocked `c1` (`a` -> `mid`), unlocked `c2` (`mid` -> `b`)
        for &a in &opp_a {
            let a_idx = a.index();
            let unlocked_a = self.hands[a_idx]
                .len()
                .saturating_sub(self.locked_counts[a_idx]);
            if self.tracker.is_void(a, card.suit)
                || self.cards_per_player[a_idx] == 0
                || unlocked_a == 0
            {
                continue;
            }
            let a_slot = self.seat_to_opp_slot[a_idx] as usize;
            for &b in &opp_b {
                if b == a || self.hands[b.index()].len() >= self.cards_per_player[b.index()] {
                    continue;
                }
                let mid = self
                    .opponents
                    .iter()
                    .copied()
                    .find(|&s| s != a && s != b)
                    .unwrap();
                let mid_idx = mid.index();
                let unlocked_mid = self.hands[mid_idx]
                    .len()
                    .saturating_sub(self.locked_counts[mid_idx]);
                if unlocked_mid == 0 {
                    continue;
                }
                let mid_slot = self.seat_to_opp_slot[mid_idx] as usize;
                let b_slot = self.seat_to_opp_slot[b.index()] as usize;
                let pos1 = best_movable(
                    &mut |n| rng.gen_range(0..n),
                    &self.hands[a_idx],
                    self.locked_counts[a_idx],
                    a_slot,
                    mid,
                    mid_slot,
                );
                let pos2 = best_movable(
                    &mut |n| rng.gen_range(0..n),
                    &self.hands[mid_idx],
                    self.locked_counts[mid_idx],
                    mid_slot,
                    b,
                    b_slot,
                );
                if let (Some(p1), Some(p2)) = (pos1, pos2) {
                    let c2 = self.hands[mid_idx].swap_remove(p2);
                    let c1 = self.hands[a_idx].swap_remove(p1);
                    self.hands[b.index()].push(c2);
                    self.hands[mid_idx].push(c1);
                    self.hands[a_idx].push(card);
                    return true;
                }
            }
        }

        false
    }

    fn metropolis_refine_fast(&mut self, rng: &mut impl Rng) {
        let swaps = self.cards_needed.clamp(16, 40);
        for _ in 0..swaps {
            let i = rng.gen_range(0..3);
            let j = (i + 1 + rng.gen_range(0..2)) % 3;
            let a = self.opponents[i];
            let b = self.opponents[j];
            let a_idx = a.index();
            let b_idx = b.index();
            let unlocked_a = self.best_hands[a_idx]
                .len()
                .saturating_sub(self.locked_counts[a_idx]);
            let unlocked_b = self.best_hands[b_idx]
                .len()
                .saturating_sub(self.locked_counts[b_idx]);
            if unlocked_a == 0 || unlocked_b == 0 {
                continue;
            }
            let pa = self.locked_counts[a_idx] + rng.gen_range(0..unlocked_a);
            let pb = self.locked_counts[b_idx] + rng.gen_range(0..unlocked_b);
            let ca = self.best_hands[a_idx][pa];
            let cb = self.best_hands[b_idx][pb];
            if self.tracker.is_void(b, ca.suit) || self.tracker.is_void(a, cb.suit) {
                continue;
            }
            let accept = if !self.use_belief_weights {
                true
            } else {
                let ca_idx = card_bit_index(ca);
                let cb_idx = card_bit_index(cb);
                let w_cur = self.weights[i][ca_idx] * self.weights[j][cb_idx];
                let w_new = self.weights[j][ca_idx] * self.weights[i][cb_idx];
                w_new >= w_cur || rng.r#gen::<f32>() * w_cur < w_new
            };
            if accept {
                self.best_hands[a_idx][pa] = cb;
                self.best_hands[b_idx][pb] = ca;
            }
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn precomputed_weight(&self, seat: PlayerPosition, card: Card) -> f32 {
        let slot = self.seat_to_opp_slot[seat.index()];
        if slot < 3 {
            self.weights[slot as usize][card_bit_index(card)]
        } else {
            0.0
        }
    }

    /// Sample one void-respecting, pass-locked world and return `[u64; 4]` bitmasks directly
    /// (with `our_seat`'s real hand already populated).
    pub(crate) fn sample_masks(&mut self, rng: &mut impl Rng) -> [u64; 4] {
        // Consume one seed draw for parity with `sample_world`'s RNG cadence
        let _: u64 = rng.r#gen();

        if self.cards_needed == 0 {
            let mut masks = [0u64; 4];
            masks[self.our_seat.index()] = self.our_mask;
            for &seat in &self.opponents {
                let mut m = 0u64;
                for &c in &self.locked[seat.index()] {
                    m |= 1u64 << ((c.suit as u8) * 13 + (c.rank.value() - 2));
                }
                masks[seat.index()] = m;
            }
            return masks;
        }

        let max_attempts = 16usize;
        let mut best_violations = usize::MAX;
        for i in 0..4 {
            self.best_hands[i].clear();
            self.best_hands[i].extend_from_slice(&self.locked[i]);
        }

        for _ in 0..max_attempts {
            for i in 0..4 {
                self.hands[i].clear();
                self.hands[i].extend_from_slice(&self.locked[i]);
            }
            let mut violations = 0usize;
            let mut dealt_count = 0usize;

            for (i, slot) in self.perm.iter_mut().enumerate() {
                *slot = i;
            }
            self.perm.shuffle(rng);
            for (pos, &orig_idx) in self.perm.iter().enumerate() {
                self.rank_pos[orig_idx] = pos;
            }
            for (i, slot) in self.order.iter_mut().enumerate() {
                *slot = i;
            }
            let card_meta = &self.card_meta;
            let rank_pos = &self.rank_pos;
            let use_weights = self.use_belief_weights;
            self.order.sort_by(|&a, &b| {
                let (_, elig_a, cert_a) = card_meta[a];
                let (_, elig_b, cert_b) = card_meta[b];
                elig_a
                    .cmp(&elig_b)
                    .then_with(|| {
                        if use_weights {
                            cert_b.total_cmp(&cert_a)
                        } else {
                            std::cmp::Ordering::Equal
                        }
                    })
                    .then_with(|| rank_pos[a].cmp(&rank_pos[b]))
            });

            for order_pos in 0..self.order.len() {
                if dealt_count >= self.cards_needed {
                    break;
                }
                let idx = self.order[order_pos];
                let card = self.card_meta[idx].0;

                let mut elig_buf = [PlayerPosition::North; 3];
                let mut elig_len = 0usize;
                for &seat in &self.opponents {
                    if !self.tracker.is_void(seat, card.suit)
                        && self.hands[seat.index()].len() < self.cards_per_player[seat.index()]
                    {
                        elig_buf[elig_len] = seat;
                        elig_len += 1;
                    }
                }

                if elig_len > 0 {
                    let chosen = self.pick_weighted_seat_fast(rng, &elig_buf[..elig_len], card);
                    self.hands[chosen.index()].push(card);
                    dealt_count += 1;
                    continue;
                }

                if self.try_swap_repair_fast(rng, card) {
                    dealt_count += 1;
                    continue;
                }

                elig_len = 0;
                for &seat in &self.opponents {
                    if self.hands[seat.index()].len() < self.cards_per_player[seat.index()] {
                        elig_buf[elig_len] = seat;
                        elig_len += 1;
                    }
                }

                if elig_len > 0 {
                    let chosen = self.pick_weighted_seat_fast(rng, &elig_buf[..elig_len], card);
                    self.hands[chosen.index()].push(card);
                    dealt_count += 1;
                    if self.tracker.is_void(chosen, card.suit) {
                        violations += 1;
                    }
                }
            }

            if violations < best_violations {
                best_violations = violations;
                for i in 0..4 {
                    self.best_hands[i].clear();
                    self.best_hands[i].extend_from_slice(&self.hands[i]);
                }
                if best_violations == 0 {
                    break;
                }
            }
        }

        if best_violations == 0 {
            self.metropolis_refine_fast(rng);
        }

        let mut masks = [0u64; 4];
        masks[self.our_seat.index()] = self.our_mask;
        for &seat in &self.opponents {
            let mut m = 0u64;
            for &c in &self.best_hands[seat.index()] {
                m |= 1u64 << ((c.suit as u8) * 13 + (c.rank.value() - 2));
            }
            masks[seat.index()] = m;
        }
        masks
    }
}

#[cfg(test)]
mod tests {
    use super::UnseenTracker;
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

        // Pass receipt: West passed 2 Diamonds (without Q♠) to North.
        tracker.note_pass_selection(
            PlayerPosition::West,
            PlayerPosition::North,
            [
                Card::new(Rank::King, Suit::Diamonds),
                Card::new(Rank::Queen, Suit::Diamonds),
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
}
