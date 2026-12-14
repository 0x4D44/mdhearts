use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::RoundState;
use hearts_core::model::suit::Suit;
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
}

#[allow(dead_code)]
impl BeliefCacheKey {
    pub fn from_round(round: &RoundState) -> Self {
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
    // Moon attempt state per seat for Stage 2 heuristics
    moon: [MoonState; 4],
    // Penalty points taken per seat this round (public information)
    penalties_taken: [u8; 4],
    // Still-unplayed cards passed from seat_a to seat_b: passed_to[from][to]
    passed_to: [[Vec<Card>; 4]; 4],
    // Still-unplayed cards received by seat_b from seat_a: received_from[to][from]
    received_from: [[Vec<Card>; 4]; 4],
    beliefs: [BeliefState; 4],
    belief_cache: Arc<RwLock<BeliefCache>>,
    belief_cache_hits: AtomicUsize,
    belief_cache_misses: AtomicUsize,
}

impl Clone for UnseenTracker {
    fn clone(&self) -> Self {
        Self {
            unseen: self.unseen.clone(),
            voids: self.voids,
            moon: self.moon,
            penalties_taken: self.penalties_taken,
            passed_to: self.passed_to.clone(),
            received_from: self.received_from.clone(),
            beliefs: self.beliefs.clone(),
            belief_cache: Arc::clone(&self.belief_cache),
            belief_cache_hits: AtomicUsize::new(self.belief_cache_hits.load(Ordering::Relaxed)),
            belief_cache_misses: AtomicUsize::new(self.belief_cache_misses.load(Ordering::Relaxed)),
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
            moon: [MoonState::Inactive; 4],
            penalties_taken: [0; 4],
            passed_to: array::from_fn(|_| array::from_fn(|_| Vec::new())),
            received_from: array::from_fn(|_| array::from_fn(|_| Vec::new())),
            beliefs,
            belief_cache: Arc::new(RwLock::new(BeliefCache::new(cache_capacity))),
            belief_cache_hits: AtomicUsize::new(0),
            belief_cache_misses: AtomicUsize::new(0),
        };
        tracker.rebuild_beliefs_uniform();
        tracker
    }

    #[allow(dead_code)]
    pub fn clone_with_fresh_cache(&self) -> Self {
        let mut cloned = self.clone();
        let capacity = belief_cache_capacity_from_env();
        cloned.belief_cache = Arc::new(RwLock::new(BeliefCache::new(capacity)));
        cloned.belief_cache_hits.store(0, Ordering::Relaxed);
        cloned.belief_cache_misses.store(0, Ordering::Relaxed);
        cloned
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
        self.unseen = full_deck_cards().collect();
        self.voids = [[false; 4]; 4];
        self.moon = [MoonState::Inactive; 4];
        self.penalties_taken = [0; 4];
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
        self.belief_cache_hits.store(0, Ordering::Relaxed);
        self.belief_cache_misses.store(0, Ordering::Relaxed);
        self.rebuild_beliefs_uniform();
        self.belief_cache.write().clear();

        for trick in round.trick_history() {
            let lead_suit = trick.lead_suit();
            for play in trick.plays() {
                self.note_card_revealed(play.card);
                if let Some(lead) = lead_suit
                    && play.card.suit != lead
                {
                    self.note_void(play.position, lead);
                }
            }
            if let Some(winner) = trick.winner() {
                let pts = trick.penalty_total();
                self.penalties_taken[winner.index()] =
                    self.penalties_taken[winner.index()].saturating_add(pts);
            }
        }
        self.recompute_moon_likelihood();

        let current_lead = round.current_trick().lead_suit();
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
        let mut tracked: Vec<Card> = cards
            .into_iter()
            .filter(|c| self.unseen.contains(c))
            .collect();
        tracked.sort_by_key(|c| canonical_card_key(*c));
        tracked.dedup();
        self.passed_to[from.index()][to.index()] = tracked.clone();
        self.received_from[to.index()][from.index()] = tracked;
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
    }

    pub fn is_void(&self, seat: PlayerPosition, suit: Suit) -> bool {
        self.voids[seat.index()][Self::suit_index(suit)]
    }

    pub fn moon_state(&self, seat: PlayerPosition) -> MoonState {
        self.moon[seat.index()]
    }

    pub fn note_trick_completion(
        &mut self,
        plays: &[(PlayerPosition, Card)],
        winner: PlayerPosition,
        penalties: u8,
        _hearts_broken: bool,
    ) {
        if let Some((_, lead_card)) = plays.first() {
            let lead_suit = lead_card.suit;
            for &(seat, card) in plays {
                if card.suit != lead_suit {
                    self.note_void(seat, lead_suit);
                }
            }
        }
        self.penalties_taken[winner.index()] =
            self.penalties_taken[winner.index()].saturating_add(penalties);
        self.recompute_moon_likelihood();
    }
    pub fn set_moon_state(&mut self, seat: PlayerPosition, state: MoonState) {
        self.moon[seat.index()] = state;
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
        let key = BeliefCacheKey::from_round(round);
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
                    .filter(|&&s| cards_per_player[s.index()] > 0 && !self.is_void(s, card.suit))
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
                        &elig_buf[..elig_len],
                        card,
                        use_belief_weights,
                    );
                    hands[chosen.index()].push(card);
                    dealt_count += 1;
                    continue;
                }

                // Attempt swap-repair (1-step and 2-step augmenting paths across the 3 opponents)
                if self.try_swap_repair(
                    &mut hands,
                    &locked_counts,
                    &cards_per_player,
                    &opponents,
                    card,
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
                        &elig_buf[..elig_len],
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
        let card_meta: Vec<(Card, usize, f32)> = remaining_pool
            .iter()
            .copied()
            .map(|card| {
                let elig_count = opponents
                    .iter()
                    .filter(|&&s| cards_per_player[s.index()] > 0 && !self.is_void(s, card.suit))
                    .count();
                let cert = if use_belief_weights {
                    self.card_certainty(card, our_seat)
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

    fn pick_weighted_seat(
        &self,
        rng: &mut impl Rng,
        eligible: &[PlayerPosition],
        card: Card,
        use_belief_weights: bool,
    ) -> PlayerPosition {
        if eligible.len() == 1 {
            return eligible[0];
        }
        if !use_belief_weights {
            let idx = rng.gen_range(0..eligible.len());
            return eligible[idx];
        }
        let mut weights = [0.0f32; 4];
        let mut total_weight = 0.0f32;
        for (i, &seat) in eligible.iter().enumerate() {
            let w = if self.is_void(seat, card.suit) {
                0.001
            } else {
                self.beliefs[seat.index()].card_probability(card).max(0.001)
            };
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
    fn try_swap_repair(
        &self,
        hands: &mut [Vec<Card>; 4],
        locked_counts: &[usize; 4],
        caps: &[usize; 4],
        opponents: &[PlayerPosition; 3],
        card: Card,
    ) -> bool {
        // 1-step swap: place `card` into `a`, move unlocked `c2` from `a` to `b` (with capacity)
        for &a in opponents {
            if self.is_void(a, card.suit) || caps[a.index()] == 0 {
                continue;
            }
            let a_idx = a.index();
            for &b in opponents {
                if b == a || hands[b.index()].len() >= caps[b.index()] {
                    continue;
                }
                if let Some(pos) = (locked_counts[a_idx]..hands[a_idx].len())
                    .find(|&p| !self.is_void(b, hands[a_idx][p].suit))
                {
                    let moved = hands[a_idx].swap_remove(pos);
                    hands[b.index()].push(moved);
                    hands[a_idx].push(card);
                    return true;
                }
            }
        }

        // 2-step swap: `card` -> `a`, unlocked `c1` (`a` -> `mid`), unlocked `c2` (`mid` -> `b`)
        for &a in opponents {
            if self.is_void(a, card.suit) || caps[a.index()] == 0 {
                continue;
            }
            for &b in opponents {
                if b == a || hands[b.index()].len() >= caps[b.index()] {
                    continue;
                }
                let mid = opponents
                    .iter()
                    .copied()
                    .find(|&s| s != a && s != b)
                    .unwrap();
                let a_idx = a.index();
                let mid_idx = mid.index();
                let pos1 = (locked_counts[a_idx]..hands[a_idx].len())
                    .find(|&p| !self.is_void(mid, hands[a_idx][p].suit));
                let pos2 = (locked_counts[mid_idx]..hands[mid_idx].len())
                    .find(|&p| !self.is_void(b, hands[mid_idx][p].suit));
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

    /// Calculate the "certainty" of a card's ownership - higher means more certain
    /// which player has it (used for sorting in belief-weighted sampling)
    fn card_certainty(&self, card: Card, our_seat: PlayerPosition) -> f32 {
        let mut probs = [0.0f32; 3];
        let mut len = 0usize;
        for seat in PlayerPosition::LOOP.iter().copied() {
            if seat == our_seat {
                continue;
            }
            probs[len] = if self.is_void(seat, card.suit) {
                0.0
            } else {
                self.beliefs[seat.index()].card_probability(card)
            };
            len += 1;
        }

        if len == 0 {
            return 0.0;
        }

        let mut max_prob = 0.0f32;
        let mut sum = 0.0f32;
        let mut void_count = 0usize;
        for &p in &probs[..len] {
            if p > max_prob {
                max_prob = p;
            }
            sum += p;
            if p == 0.0 {
                void_count += 1;
            }
        }
        let avg = sum / len as f32;
        let void_bonus = void_count as f32 * 0.5;

        (max_prob - avg) + void_bonus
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

            for &idx in &self.order {
                if dealt_count >= self.cards_needed {
                    break;
                }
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
                    let chosen = self.tracker.pick_weighted_seat(
                        rng,
                        &elig_buf[..elig_len],
                        card,
                        self.use_belief_weights,
                    );
                    self.hands[chosen.index()].push(card);
                    dealt_count += 1;
                    continue;
                }

                if self.tracker.try_swap_repair(
                    &mut self.hands,
                    &self.locked_counts,
                    &self.cards_per_player,
                    &self.opponents,
                    card,
                ) {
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
                    let chosen = self.tracker.pick_weighted_seat(
                        rng,
                        &elig_buf[..elig_len],
                        card,
                        self.use_belief_weights,
                    );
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
}
