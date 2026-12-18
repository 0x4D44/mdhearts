use crate::model::deck::Deck;
use crate::model::passing::PassingDirection;
use crate::model::player::PlayerPosition;
use crate::model::round::{RoundPhase, RoundState};
use crate::model::score::ScoreBoard;
use rand::SeedableRng;
use rand::rngs::StdRng;

pub const MAX_ROUND_NUMBER: u32 = 10_000;

#[derive(Debug, Clone)]
pub struct MatchState {
    scores: ScoreBoard,
    round_start_scores: ScoreBoard,
    passing_index: usize,
    round_number: u32,
    current_round: RoundState,
    rng: StdRng,
    seed: u64,
    match_winner: Option<PlayerPosition>,
}

impl MatchState {
    pub fn new(starting_player: PlayerPosition) -> Self {
        let seed: u64 = rand::random();
        Self::with_seed_round_direction(seed, 1, PassingDirection::CYCLE[0], starting_player)
    }

    pub fn with_seed(starting_player: PlayerPosition, seed: u64) -> Self {
        Self::with_seed_round_direction(seed, 1, PassingDirection::CYCLE[0], starting_player)
    }

    pub fn with_seed_round_direction(
        seed: u64,
        round_number: u32,
        direction: PassingDirection,
        starting_player: PlayerPosition,
    ) -> Self {
        let normalized_round = round_number.clamp(1, MAX_ROUND_NUMBER);
        let mut rng = StdRng::seed_from_u64(seed);

        for _ in 1..normalized_round {
            let _ = Deck::shuffled(&mut rng);
        }

        let deck = Deck::shuffled(&mut rng);
        let passing_index = Self::passing_sequence()
            .iter()
            .position(|d| *d == direction)
            .unwrap_or(0);

        let current_round = RoundState::deal(&deck, starting_player, direction);
        let scores = ScoreBoard::new();

        Self {
            scores,
            round_start_scores: scores,
            passing_index,
            round_number: normalized_round,
            current_round,
            rng,
            seed,
            match_winner: None,
        }
    }

    #[deprecated(note = "use MatchSnapshot::try_restore_full instead")]
    pub fn from_snapshot(snapshot: &crate::game::serialization::MatchSnapshot) -> Self {
        if snapshot.round.is_some()
            && let Ok(state) = snapshot.clone().try_restore_full()
        {
            return state;
        }
        snapshot.clone().restore()
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    pub fn scores(&self) -> &ScoreBoard {
        &self.scores
    }

    pub fn scores_mut(&mut self) -> &mut ScoreBoard {
        &mut self.scores
    }

    pub fn round_start_scores(&self) -> &ScoreBoard {
        &self.round_start_scores
    }

    pub fn set_round_start_scores(&mut self, scores: ScoreBoard) {
        self.round_start_scores = scores;
    }

    pub fn set_pre_round_scores(&mut self, totals: [u32; 4]) {
        self.scores.set_totals(totals);
        self.round_start_scores.set_totals(totals);
    }

    pub fn round(&self) -> &RoundState {
        &self.current_round
    }

    pub fn round_mut(&mut self) -> &mut RoundState {
        &mut self.current_round
    }

    pub fn round_number(&self) -> u32 {
        self.round_number
    }

    pub fn passing_direction(&self) -> PassingDirection {
        Self::passing_sequence()[self.passing_index % Self::passing_sequence().len()]
    }

    pub fn passing_index(&self) -> usize {
        self.passing_index
    }

    pub fn round_penalties(&self) -> [u8; 4] {
        self.current_round.penalty_totals()
    }

    pub fn finished_winner(&self) -> Option<PlayerPosition> {
        self.match_winner
    }

    pub fn set_finished_winner(&mut self, winner: Option<PlayerPosition>) {
        self.match_winner = winner;
    }

    pub fn match_winner(&self) -> Option<PlayerPosition> {
        self.match_winner.or_else(|| {
            if self.scores.standings().iter().any(|&score| score >= 100) {
                self.scores.unique_leader()
            } else {
                None
            }
        })
    }

    pub fn finish_round_and_start_next(&mut self) -> Option<PlayerPosition> {
        if let Some(winner) = self.match_winner {
            return Some(winner);
        }

        let penalties = self.current_round.penalty_totals();
        self.scores.apply_hand(penalties);

        if self.scores.standings().iter().any(|&score| score >= 100)
            && let Some(winner) = self.scores.unique_leader()
        {
            self.match_winner = Some(winner);
            return Some(winner);
        }

        self.round_start_scores = self.scores;
        self.round_number = self.round_number.saturating_add(1);
        self.passing_index = (self.passing_index + 1) % Self::passing_sequence().len();

        let next_passing = self.passing_direction();
        let next_starting_player = self.current_round.starting_player().next();

        let deck = Deck::shuffled(&mut self.rng);
        self.current_round = RoundState::deal(&deck, next_starting_player, next_passing);
        None
    }

    pub fn set_round(&mut self, round: RoundState) {
        self.current_round = round;
    }

    pub fn set_passing_index(&mut self, index: usize) {
        self.passing_index = index % Self::passing_sequence().len();
    }

    pub fn is_round_ready_for_scoring(&self) -> bool {
        matches!(self.current_round.phase(), RoundPhase::Playing)
            && self.current_round.tricks_completed() == 13
    }

    const fn passing_sequence() -> &'static [PassingDirection; 4] {
        &PassingDirection::CYCLE
    }
}

#[cfg(test)]
mod tests {
    use super::MatchState;
    use crate::model::card::Card;
    use crate::model::passing::PassingDirection;
    use crate::model::player::PlayerPosition;
    use crate::model::rank::Rank;
    use crate::model::suit::Suit;

    #[test]
    fn new_match_starts_with_left_pass() {
        let match_state = MatchState::with_seed(PlayerPosition::North, 0);
        assert_eq!(match_state.round_number(), 1);
        assert_eq!(match_state.passing_direction(), PassingDirection::Left);
    }

    #[test]
    fn finish_round_rotates_passing_direction() {
        let mut match_state = MatchState::with_seed(PlayerPosition::North, 0);

        assert!(match_state.finish_round_and_start_next().is_none());
        assert_eq!(match_state.round_number(), 2);
        assert_eq!(match_state.passing_direction(), PassingDirection::Right);

        assert!(match_state.finish_round_and_start_next().is_none());
        assert_eq!(match_state.round_number(), 3);
        assert_eq!(match_state.passing_direction(), PassingDirection::Across);
    }

    #[test]
    fn finishing_round_keeps_scores_when_no_penalties() {
        let mut match_state = MatchState::with_seed(PlayerPosition::North, 0);
        let before = *match_state.scores().standings();

        assert!(match_state.finish_round_and_start_next().is_none());

        assert_eq!(before, *match_state.scores().standings());
    }

    #[test]
    fn match_seed_is_exposed() {
        let match_state = MatchState::with_seed(PlayerPosition::North, 1234);
        assert_eq!(match_state.seed(), 1234);
    }

    #[test]
    fn next_round_leader_follows_two_of_clubs() {
        let mut match_state = MatchState::with_seed(PlayerPosition::North, 42);

        assert!(match_state.finish_round_and_start_next().is_none());

        let round = match_state.round();
        let two_of_clubs = Card::new(Rank::Two, Suit::Clubs);
        let expected = PlayerPosition::LOOP
            .iter()
            .copied()
            .find(|seat| round.hand(*seat).contains(two_of_clubs))
            .expect("two of clubs is dealt");

        assert_eq!(round.starting_player(), expected);
        assert_eq!(round.current_trick().leader(), expected);
    }

    #[test]
    fn finish_round_detects_match_over() {
        let mut match_state = MatchState::with_seed(PlayerPosition::North, 0);
        match_state.scores_mut().set_totals([75, 82, 100, 60]);
        let outcome = match_state.finish_round_and_start_next();
        assert_eq!(outcome, Some(PlayerPosition::West));
        // When a match ends we keep the existing round state so players can review it.
        assert_eq!(match_state.round_number(), 1);
    }

    #[test]
    fn finish_round_is_idempotent_at_match_end() {
        let mut match_state = MatchState::with_seed(PlayerPosition::North, 0);
        let leader = match_state.round().current_trick().leader();
        let loser = leader.previous();
        let expected_winner = leader;
        let mut initial_scores = [75, 82, 78, 80];
        initial_scores[loser.index()] = 90;
        initial_scores[expected_winner.index()] = 60;
        match_state.scores_mut().set_totals(initial_scores);
        // Give `loser` the Queen of Spades (13 penalty points) in a completed trick -> 103 >= 100.
        {
            let round = match_state.round_mut();
            round
                .current_trick_mut()
                .play(leader, Card::new(Rank::Two, Suit::Spades))
                .unwrap();
            round
                .current_trick_mut()
                .play(leader.next(), Card::new(Rank::Three, Suit::Spades))
                .unwrap();
            round
                .current_trick_mut()
                .play(leader.opposite(), Card::new(Rank::Four, Suit::Spades))
                .unwrap();
            round
                .current_trick_mut()
                .play(loser, Card::new(Rank::Queen, Suit::Spades))
                .unwrap();
            round.complete_trick(leader);
        }

        let first = match_state.finish_round_and_start_next();
        assert_eq!(first, Some(expected_winner));
        let scores_after_first = *match_state.scores().standings();
        assert_eq!(scores_after_first[loser.index()], 103);

        let second = match_state.finish_round_and_start_next();
        assert_eq!(second, Some(expected_winner));
        assert_eq!(
            *match_state.scores().standings(),
            scores_after_first,
            "repeated finish_round_and_start_next must not double-score"
        );
    }

    #[test]
    fn finish_round_continues_when_lowest_score_is_tied_at_100() {
        let mut match_state = MatchState::with_seed(PlayerPosition::North, 0);
        match_state.scores_mut().set_totals([60, 60, 105, 80]);
        let outcome = match_state.finish_round_and_start_next();
        assert_eq!(
            outcome, None,
            "tied lowest score at >= 100 should continue to a tiebreaker round"
        );
        assert_eq!(match_state.round_number(), 2);
    }

    #[test]
    fn set_passing_index_normalizes_modulo_four() {
        let mut match_state = MatchState::with_seed(PlayerPosition::North, 0);
        match_state.set_passing_index(usize::MAX);
        assert!(match_state.passing_index() < 4);
        assert!(match_state.finish_round_and_start_next().is_none());
    }
}
