use super::match_state::{MAX_ROUND_NUMBER, MatchState};
use crate::model::card::Card;
use crate::model::hand::Hand;
use crate::model::passing::{PassingDirection, PassingState};
use crate::model::player::PlayerPosition;
use crate::model::rank::Rank;
use crate::model::round::{RoundPhase, RoundState};
use crate::model::score::ScoreBoard;
use crate::model::suit::Suit;
use crate::model::trick::Trick;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MatchSnapshot {
    pub seed: u64,
    pub round_number: u32,
    pub passing_direction: String,
    pub scores: [u32; 4],
    #[serde(default)]
    pub round_start_scores: Option<[u32; 4]>,
    pub round_starting_player: PlayerPosition,
    #[serde(default)]
    pub round: Option<RoundSnapshot>,
    #[serde(default)]
    pub passing_index: Option<usize>,
    #[serde(default)]
    pub match_winner: Option<PlayerPosition>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoundSnapshot {
    pub hands: [Vec<String>; 4],
    pub current_trick: TrickSnapshot,
    pub trick_history: Vec<TrickSnapshot>,
    pub phase: RoundPhaseSnapshot,
    pub hearts_broken: bool,
    pub starting_player: PlayerPosition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_passes: Option<[[String; 3]; 4]>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum RoundPhaseSnapshot {
    Passing {
        submissions: Box<[Option<[String; 3]>; 4]>,
    },
    Playing,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TrickSnapshot {
    pub leader: PlayerPosition,
    pub plays: Vec<PlaySnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlaySnapshot {
    pub position: PlayerPosition,
    pub card: String,
}

impl MatchSnapshot {
    pub fn capture(state: &MatchState) -> Self {
        MatchSnapshot {
            seed: state.seed(),
            round_number: state.round_number(),
            passing_direction: state.passing_direction().as_str().to_string(),
            scores: *state.scores().standings(),
            round_start_scores: Some(*state.round_start_scores().standings()),
            round_starting_player: state.round().starting_player(),
            round: None,
            passing_index: None,
            match_winner: state.finished_winner(),
        }
    }

    pub fn capture_full(state: &MatchState) -> Self {
        MatchSnapshot {
            seed: state.seed(),
            round_number: state.round_number(),
            passing_direction: state.passing_direction().as_str().to_string(),
            scores: *state.scores().standings(),
            round_start_scores: Some(*state.round_start_scores().standings()),
            round_starting_player: state.round().starting_player(),
            round: Some(RoundSnapshot::capture(state.round())),
            passing_index: Some(state.passing_index()),
            match_winner: state.finished_winner(),
        }
    }

    pub fn restore(self) -> MatchState {
        let direction = self
            .passing_direction
            .parse::<PassingDirection>()
            .unwrap_or(PassingDirection::Left);
        let mut state = MatchState::with_seed_round_direction(
            self.seed,
            self.round_number,
            direction,
            self.round_starting_player,
        );
        state.scores_mut().set_totals(self.scores);
        let mut start_scores = ScoreBoard::new();
        start_scores.set_totals(self.round_start_scores.unwrap_or(self.scores));
        state.set_round_start_scores(start_scores);
        state.set_finished_winner(self.match_winner);
        state
    }

    pub fn try_restore_full(self) -> Result<MatchState, String> {
        if self.round_number == 0 || self.round_number > MAX_ROUND_NUMBER {
            return Err(format!(
                "invalid round_number {}: expected 1..={MAX_ROUND_NUMBER}",
                self.round_number
            ));
        }

        let direction = self
            .passing_direction
            .parse::<PassingDirection>()
            .map_err(|_| format!("invalid passing direction '{}'", self.passing_direction))?;

        if let Some(idx) = self.passing_index {
            match PassingDirection::CYCLE.get(idx).copied() {
                Some(dir_from_index) if dir_from_index == direction => {}
                Some(dir_from_index) => {
                    return Err(format!(
                        "passing_index {idx} ({}) contradicts passing_direction '{}'",
                        dir_from_index.as_str(),
                        direction.as_str()
                    ));
                }
                None => {
                    return Err(format!(
                        "passing_index {idx} out of range (expected 0..{})",
                        PassingDirection::CYCLE.len()
                    ));
                }
            }
        }

        let mut state = MatchState::with_seed_round_direction(
            self.seed,
            self.round_number,
            direction,
            self.round_starting_player,
        );
        state.scores_mut().set_totals(self.scores);

        let has_round = self.round.is_some();
        if let Some(round_snapshot) = self.round {
            if self.round_starting_player != round_snapshot.starting_player {
                return Err(format!(
                    "round_starting_player {:?} does not match round.starting_player {:?}",
                    self.round_starting_player, round_snapshot.starting_player
                ));
            }
            let restored_round = round_snapshot.restore(direction)?;
            state.set_round(restored_round);
        }

        if let Some(idx) = self.passing_index {
            state.set_passing_index(idx);
        } else if let Some(idx) = PassingDirection::CYCLE
            .iter()
            .position(|d| d.as_str() == direction.as_str())
        {
            state.set_passing_index(idx);
        }

        if let Some(winner) = self.match_winner {
            if !state.scores().standings().iter().any(|&score| score >= 100) {
                return Err(format!(
                    "match_winner {winner:?} is set, but no player has reached 100 points"
                ));
            }
            if state.scores().unique_leader() != Some(winner) {
                return Err(format!(
                    "match_winner {winner:?} does not match unique lowest-score leader {:?}",
                    state.scores().unique_leader()
                ));
            }
            if has_round && state.round().tricks_completed() != 13 {
                return Err(format!(
                    "match_winner {winner:?} is set, but round has {} completed tricks (expected 13)",
                    state.round().tricks_completed()
                ));
            }
        }

        if state.round().tricks_completed() < 13
            && state.scores().standings().iter().any(|&score| score >= 100)
            && state.scores().unique_leader().is_some()
            && self.match_winner.is_none()
        {
            return Err(format!(
                "round has {} completed tricks, but scores {:?} already have a unique winner at >= 100 points",
                state.round().tricks_completed(),
                state.scores().standings()
            ));
        }

        let restored_winner = self.match_winner.or_else(|| {
            if state.round().tricks_completed() == 13
                && state.scores().standings().iter().any(|&score| score >= 100)
            {
                state.scores().unique_leader()
            } else {
                None
            }
        });
        state.set_finished_winner(restored_winner);

        let start_totals = if restored_winner.is_none() {
            if let Some(start) = self.round_start_scores
                && start != self.scores
            {
                return Err(format!(
                    "round_start_scores {start:?} does not match scores {:?} while match is not finished",
                    self.scores
                ));
            }
            *state.scores().standings()
        } else if has_round {
            let penalties = state.round().penalty_totals();
            let mut delta_board = ScoreBoard::new();
            delta_board.apply_hand(penalties);
            let delta = *delta_board.standings();
            let post = *state.scores().standings();

            let start = if let Some(start) = self.round_start_scores {
                let mut check_board = ScoreBoard::new();
                check_board.set_totals(start);
                check_board.apply_hand(penalties);
                if *check_board.standings() != post {
                    return Err(format!(
                        "round_start_scores {start:?} plus round penalties {penalties:?} yields {:?}, expected scores {post:?}",
                        check_board.standings()
                    ));
                }
                start
            } else {
                let mut derived = [0u32; 4];
                for i in 0..4 {
                    if post[i] < delta[i] {
                        return Err(format!(
                            "scores {post:?} cannot be produced by round penalty delta {delta:?} (seat {i} underflow)"
                        ));
                    }
                    derived[i] = post[i] - delta[i];
                }
                derived
            };

            let mut start_board = ScoreBoard::new();
            start_board.set_totals(start);
            if start_board.standings().iter().any(|&score| score >= 100)
                && start_board.unique_leader().is_some()
            {
                return Err(format!(
                    "pre-round scores {start:?} already had a unique winner at >= 100 points"
                ));
            }
            start
        } else {
            let post = *state.scores().standings();
            if let Some(start) = self.round_start_scores {
                let mut delta = [0u32; 4];
                for i in 0..4 {
                    if start[i] > post[i] {
                        return Err(format!(
                            "round_start_scores {start:?} exceeds scores {post:?} for seat {i}"
                        ));
                    }
                    delta[i] = post[i] - start[i];
                }
                let is_normal_hand =
                    delta.iter().map(|&d| u64::from(d)).sum::<u64>() == 26 && !delta.contains(&26);
                let is_moon_hand =
                    delta.iter().filter(|&&d| d == 26).count() == 3 && delta.contains(&0);
                if !is_normal_hand && !is_moon_hand {
                    return Err(format!(
                        "round_start_scores {start:?} to scores {post:?} has invalid round delta {delta:?} (expected sum 26 or moon 3x26 + 0)"
                    ));
                }
                let mut start_board = ScoreBoard::new();
                start_board.set_totals(start);
                if start_board.standings().iter().any(|&score| score >= 100)
                    && start_board.unique_leader().is_some()
                {
                    return Err(format!(
                        "pre-round scores {start:?} already had a unique winner at >= 100 points"
                    ));
                }
                start
            } else {
                post
            }
        };
        let mut round_start_board = ScoreBoard::new();
        round_start_board.set_totals(start_totals);
        state.set_round_start_scores(round_start_board);

        Ok(state)
    }

    pub fn restore_full(self) -> MatchState {
        self.try_restore_full().expect("snapshot must be valid")
    }

    pub fn to_json(state: &MatchState) -> serde_json::Result<String> {
        let snapshot = Self::capture(state);
        serde_json::to_string_pretty(&snapshot)
    }

    pub fn to_json_full(state: &MatchState) -> serde_json::Result<String> {
        let snapshot = Self::capture_full(state);
        serde_json::to_string_pretty(&snapshot)
    }

    pub fn from_json(json: &str) -> serde_json::Result<Self> {
        serde_json::from_str(json)
    }
}

impl RoundSnapshot {
    pub fn capture(round: &RoundState) -> Self {
        let mut hands: [Vec<String>; 4] = std::array::from_fn(|_| Vec::new());
        for seat in PlayerPosition::LOOP.iter().copied() {
            let mut cards: Vec<Card> = round.hand(seat).cards().to_vec();
            sort_cards(&mut cards);
            hands[seat.index()] = cards.iter().copied().map(card_to_string).collect();
        }

        let current_trick = TrickSnapshot::capture(round.current_trick());
        let trick_history = round
            .trick_history()
            .iter()
            .map(TrickSnapshot::capture)
            .collect();

        let phase = match round.phase() {
            RoundPhase::Playing => RoundPhaseSnapshot::Playing,
            RoundPhase::Passing(state) => {
                let mut submissions: [Option<[String; 3]>; 4] = std::array::from_fn(|_| None);
                for seat in PlayerPosition::LOOP.iter().copied() {
                    if let Some(cards) = state.submissions()[seat.index()] {
                        submissions[seat.index()] = Some(cards.map(card_to_string));
                    }
                }
                RoundPhaseSnapshot::Passing {
                    submissions: Box::new(submissions),
                }
            }
        };

        let resolved_passes = round
            .resolved_passes()
            .map(|passes| std::array::from_fn(|seat_idx| passes[seat_idx].map(card_to_string)));

        RoundSnapshot {
            hands,
            current_trick,
            trick_history,
            phase,
            hearts_broken: round.hearts_broken(),
            starting_player: round.starting_player(),
            resolved_passes,
        }
    }

    pub fn restore(self, passing_direction: PassingDirection) -> Result<RoundState, String> {
        let mut seen_cards = HashSet::new();
        let mut hands_cards: [Vec<Card>; 4] = std::array::from_fn(|_| Vec::new());
        for (idx, hand_codes) in self.hands.iter().enumerate() {
            if hand_codes.len() > 13 {
                return Err(format!(
                    "hand {idx} has {} cards, expected at most 13",
                    hand_codes.len()
                ));
            }
            let mut cards = Vec::with_capacity(hand_codes.len());
            for code in hand_codes {
                let card = parse_card(code)
                    .ok_or_else(|| format!("invalid card '{code}' in hand {idx}"))?;
                if !seen_cards.insert(card) {
                    return Err(format!("duplicate card '{card}' in snapshot"));
                }
                cards.push(card);
            }
            sort_cards(&mut cards);
            hands_cards[idx] = cards;
        }

        let hands: [Hand; 4] = hands_cards.map(Hand::with_cards);

        let current_trick = self
            .current_trick
            .restore()
            .map_err(|e| format!("current trick restore failed: {e}"))?;
        if current_trick.is_complete() {
            return Err(
                "current_trick has 4 plays (complete tricks must be in trick_history)".to_string(),
            );
        }
        let mut penalty_played = false;
        for play in current_trick.plays() {
            if !seen_cards.insert(play.card) {
                return Err(format!("duplicate card '{}' in current_trick", play.card));
            }
            if play.card.is_penalty() {
                penalty_played = true;
            }
        }

        if self.trick_history.len() > 13 {
            return Err(format!(
                "trick_history has {} tricks, expected at most 13",
                self.trick_history.len()
            ));
        }
        let trick_history = self
            .trick_history
            .into_iter()
            .enumerate()
            .map(|(idx, t)| {
                let trick = t
                    .restore()
                    .map_err(|e| format!("trick_history[{idx}] restore failed: {e}"))?;
                if !trick.is_complete() {
                    return Err(format!(
                        "trick_history[{idx}] is incomplete ({} plays, expected 4)",
                        trick.plays().len()
                    ));
                }
                Ok(trick)
            })
            .collect::<Result<Vec<_>, String>>()?;
        for (idx, trick) in trick_history.iter().enumerate() {
            for play in trick.plays() {
                if !seen_cards.insert(play.card) {
                    return Err(format!(
                        "duplicate card '{}' in trick_history[{idx}]",
                        play.card
                    ));
                }
                if play.card.is_penalty() {
                    penalty_played = true;
                }
            }
        }

        if self.hearts_broken != penalty_played {
            return Err(format!(
                "hearts_broken is {} but penalty_played is {penalty_played}",
                self.hearts_broken
            ));
        }

        let mut expected_leader = self.starting_player;
        for (idx, trick) in trick_history.iter().enumerate() {
            if trick.leader() != expected_leader {
                return Err(format!(
                    "trick_history[{idx}] leader {:?} does not match expected leader {:?}",
                    trick.leader(),
                    expected_leader
                ));
            }
            expected_leader = trick
                .winner()
                .ok_or_else(|| format!("trick_history[{idx}] has no winner"))?;
        }
        if current_trick.leader() != expected_leader {
            return Err(format!(
                "current_trick leader {:?} does not match expected leader {:?}",
                current_trick.leader(),
                expected_leader
            ));
        }

        match self.phase {
            RoundPhaseSnapshot::Playing => {
                let parsed_resolved_passes = if let Some(raw_passes) = self.resolved_passes {
                    if !passing_direction.requires_selection() {
                        return Err(
                            "resolved_passes cannot be set when passing_direction is Hold"
                                .to_string(),
                        );
                    }
                    let mut seen_passed = HashSet::new();
                    let mut parsed = [[Card::new(Rank::Two, Suit::Clubs); 3]; 4];
                    for (seat_idx, [c0, c1, c2]) in raw_passes.into_iter().enumerate() {
                        let cards = [
                            parse_card(&c0).ok_or_else(|| {
                                format!(
                                    "invalid card '{c0}' in resolved_passes for seat {seat_idx}"
                                )
                            })?,
                            parse_card(&c1).ok_or_else(|| {
                                format!(
                                    "invalid card '{c1}' in resolved_passes for seat {seat_idx}"
                                )
                            })?,
                            parse_card(&c2).ok_or_else(|| {
                                format!(
                                    "invalid card '{c2}' in resolved_passes for seat {seat_idx}"
                                )
                            })?,
                        ];
                        for card in cards {
                            if !seen_passed.insert(card) {
                                return Err(format!(
                                    "duplicate card '{card}' in resolved_passes for seat {seat_idx}"
                                ));
                            }
                        }
                        parsed[seat_idx] = cards;
                    }
                    Some(parsed)
                } else {
                    None
                };

                for seat in PlayerPosition::LOOP.iter().copied() {
                    let in_current = usize::from(
                        current_trick
                            .plays()
                            .iter()
                            .any(|play| play.position == seat),
                    );
                    let total = hands[seat.index()].len() + trick_history.len() + in_current;
                    if total != 13 {
                        return Err(format!(
                            "seat {seat:?} accounts for {total} cards (hand {}, completed tricks {}, current trick {in_current}), expected 13",
                            hands[seat.index()].len(),
                            trick_history.len()
                        ));
                    }
                }
                let two_of_clubs = Card::new(Rank::Two, Suit::Clubs);
                if trick_history.is_empty() && current_trick.plays().is_empty() {
                    if !hands[self.starting_player.index()].contains(two_of_clubs) {
                        return Err(format!(
                            "starting_player {:?} does not hold 2C before trick 1 lead",
                            self.starting_player
                        ));
                    }
                    if let Some(passes) = parsed_resolved_passes {
                        for seat in PlayerPosition::LOOP {
                            let target = passing_direction.target(seat);
                            for card in passes[seat.index()] {
                                if !hands[target.index()].contains(card) {
                                    return Err(format!(
                                        "resolved_passes card '{card}' from {seat:?} is not in recipient {target:?}'s post-pass hand"
                                    ));
                                }
                            }
                        }
                    }
                    let mut round = RoundState::from_hands_with_state(
                        hands,
                        self.starting_player,
                        passing_direction,
                        RoundPhase::Playing,
                        current_trick,
                        trick_history,
                        self.hearts_broken,
                    );
                    round.set_resolved_passes(parsed_resolved_passes);
                    return Ok(round);
                }

                // Reconstruct each seat's 13-card post-pass hand and replay every play
                // through RoundState::play_card to enforce full Hearts play legality.
                let mut initial_cards: [Vec<Card>; 4] =
                    std::array::from_fn(|idx| hands[idx].cards().to_vec());
                for trick in &trick_history {
                    for play in trick.plays() {
                        initial_cards[play.position.index()].push(play.card);
                    }
                }
                for play in current_trick.plays() {
                    initial_cards[play.position.index()].push(play.card);
                }
                for cards in &mut initial_cards {
                    sort_cards(cards);
                }
                let initial_hands: [Hand; 4] = initial_cards.map(Hand::with_cards);
                if let Some(passes) = parsed_resolved_passes {
                    for seat in PlayerPosition::LOOP {
                        let target = passing_direction.target(seat);
                        for card in passes[seat.index()] {
                            if !initial_hands[target.index()].contains(card) {
                                return Err(format!(
                                    "resolved_passes card '{card}' from {seat:?} is not in recipient {target:?}'s post-pass hand"
                                ));
                            }
                        }
                    }
                }
                let mut replayed = RoundState::from_hands_with_state(
                    initial_hands,
                    self.starting_player,
                    passing_direction,
                    RoundPhase::Playing,
                    Trick::new(self.starting_player),
                    Vec::new(),
                    false,
                );
                for (trick_idx, trick) in trick_history.iter().enumerate() {
                    for (play_idx, play) in trick.plays().iter().enumerate() {
                        replayed.play_card(play.position, play.card).map_err(|e| {
                            format!(
                                "illegal play {} by {:?} at trick_history[{trick_idx}][{play_idx}]: {e:?}",
                                play.card, play.position
                            )
                        })?;
                    }
                }
                for (play_idx, play) in current_trick.plays().iter().enumerate() {
                    replayed.play_card(play.position, play.card).map_err(|e| {
                        format!(
                            "illegal play {} by {:?} at current_trick[{play_idx}]: {e:?}",
                            play.card, play.position
                        )
                    })?;
                }
                if replayed.hearts_broken() != self.hearts_broken {
                    return Err(format!(
                        "hearts_broken is {} but replayed round has hearts_broken = {}",
                        self.hearts_broken,
                        replayed.hearts_broken()
                    ));
                }
                replayed.set_resolved_passes(parsed_resolved_passes);
                Ok(replayed)
            }
            RoundPhaseSnapshot::Passing { submissions } => {
                if self.resolved_passes.is_some() {
                    return Err("Passing phase cannot have resolved_passes".to_string());
                }
                if !passing_direction.requires_selection() {
                    return Err(
                        "cannot restore Passing phase with PassingDirection::Hold".to_string()
                    );
                }
                if !trick_history.is_empty() || !current_trick.plays().is_empty() {
                    return Err(
                        "Passing phase cannot have plays in current_trick or trick_history"
                            .to_string(),
                    );
                }
                if self.hearts_broken {
                    return Err("Passing phase cannot have hearts_broken = true".to_string());
                }
                let mut parsed_submissions: [Option<[Card; 3]>; 4] = [None; 4];
                for (seat_idx, sub) in (*submissions).into_iter().enumerate() {
                    if let Some([c0, c1, c2]) = sub {
                        let cards = [
                            parse_card(&c0).ok_or_else(|| {
                                format!(
                                    "invalid card '{c0}' in pass submission for seat {seat_idx}"
                                )
                            })?,
                            parse_card(&c1).ok_or_else(|| {
                                format!(
                                    "invalid card '{c1}' in pass submission for seat {seat_idx}"
                                )
                            })?,
                            parse_card(&c2).ok_or_else(|| {
                                format!(
                                    "invalid card '{c2}' in pass submission for seat {seat_idx}"
                                )
                            })?,
                        ];
                        for card in cards {
                            if !seen_cards.insert(card) {
                                return Err(format!(
                                    "duplicate card '{card}' in pass submission for seat {seat_idx}"
                                ));
                            }
                        }
                        parsed_submissions[seat_idx] = Some(cards);
                    }
                    let submitted_len = if parsed_submissions[seat_idx].is_some() {
                        3
                    } else {
                        0
                    };
                    let total = hands[seat_idx].len() + submitted_len;
                    if total != 13 {
                        return Err(format!(
                            "seat {seat_idx} hand ({}) plus pass submission ({submitted_len}) is {total}, expected 13",
                            hands[seat_idx].len()
                        ));
                    }
                }
                let two_of_clubs = Card::new(Rank::Two, Suit::Clubs);
                let starter_idx = self.starting_player.index();
                let starter_holds_2c = hands[starter_idx].contains(two_of_clubs)
                    || parsed_submissions[starter_idx]
                        .is_some_and(|cards| cards.contains(&two_of_clubs));
                if !starter_holds_2c {
                    return Err(format!(
                        "starting_player {:?} does not hold 2C in hand or pass submission",
                        self.starting_player
                    ));
                }
                let state = PassingState::with_submissions(passing_direction, parsed_submissions);
                let round = RoundState::from_hands_with_state(
                    hands,
                    self.starting_player,
                    passing_direction,
                    RoundPhase::Passing(state),
                    current_trick,
                    trick_history,
                    self.hearts_broken,
                );
                Ok(round)
            }
        }
    }
}

impl TrickSnapshot {
    pub fn capture(trick: &Trick) -> Self {
        TrickSnapshot {
            leader: trick.leader(),
            plays: trick
                .plays()
                .iter()
                .map(|p| PlaySnapshot {
                    position: p.position,
                    card: card_to_string(p.card),
                })
                .collect(),
        }
    }

    pub fn restore(self) -> Result<Trick, String> {
        if self.plays.len() > 4 {
            return Err(format!(
                "trick has {} plays, expected at most 4",
                self.plays.len()
            ));
        }
        let mut trick = Trick::new(self.leader);
        for play in self.plays {
            let card =
                parse_card(&play.card).ok_or_else(|| format!("invalid card '{}'", play.card))?;
            trick
                .play(play.position, card)
                .map_err(|e| format!("trick play invalid: {e}"))?;
        }
        Ok(trick)
    }
}

fn card_to_string(card: Card) -> String {
    card.to_string()
}

fn parse_card(code: &str) -> Option<Card> {
    let mut chars = code.chars();
    let suit_char = chars.next_back()?;
    let rank_str = chars.as_str();
    if rank_str.is_empty() {
        return None;
    }
    let suit = match suit_char {
        'C' | 'c' => Suit::Clubs,
        'D' | 'd' => Suit::Diamonds,
        'S' | 's' => Suit::Spades,
        'H' | 'h' => Suit::Hearts,
        _ => return None,
    };
    let rank = match rank_str {
        "A" | "a" => Rank::Ace,
        "K" | "k" => Rank::King,
        "Q" | "q" => Rank::Queen,
        "J" | "j" => Rank::Jack,
        "10" => Rank::Ten,
        "9" | "09" => Rank::Nine,
        "8" | "08" => Rank::Eight,
        "7" | "07" => Rank::Seven,
        "6" | "06" => Rank::Six,
        "5" | "05" => Rank::Five,
        "4" | "04" => Rank::Four,
        "3" | "03" => Rank::Three,
        "2" | "02" => Rank::Two,
        _ => return None,
    };
    Some(Card::new(rank, suit))
}

fn sort_cards(cards: &mut [Card]) {
    cards.sort_by(|a, b| a.suit.cmp(&b.suit).then(a.rank.cmp(&b.rank)));
}

#[cfg(test)]
mod tests {
    use super::MatchSnapshot;
    use crate::game::match_state::MatchState;
    use crate::model::card::Card;
    use crate::model::passing::PassingDirection;
    use crate::model::player::PlayerPosition;
    use crate::model::rank::Rank;
    use crate::model::round::RoundPhase;
    use crate::model::suit::Suit;
    use crate::model::trick::Trick;

    #[test]
    fn snapshot_serializes_to_json() {
        let state = MatchState::with_seed(PlayerPosition::North, 99);
        let json = MatchSnapshot::to_json(&state).unwrap();
        assert!(json.contains("\"seed\": 99"));
        assert!(json.contains("\"round_number\": 1"));
        assert!(!json.contains("\"penalties\""));
    }

    #[test]
    fn snapshot_roundtrip_restores_seed_and_scores() {
        let mut state = MatchState::with_seed(PlayerPosition::North, 123);
        state.scores_mut().set_totals([10, 20, 30, 40]);
        let snapshot = MatchSnapshot::capture(&state);
        let restored = snapshot.clone().restore();
        assert_eq!(restored.seed(), 123);
        assert_eq!(restored.scores().standings(), &snapshot.scores);
        assert_eq!(
            restored.passing_direction().as_str(),
            snapshot.passing_direction
        );
    }

    #[test]
    fn snapshot_from_json_ignores_legacy_penalties_field() {
        let legacy = r#"{
            "seed": 7,
            "round_number": 2,
            "passing_direction": "Left",
            "scores": [0, 1, 2, 3],
            "penalties": [0, 0, 0, 0],
            "round_starting_player": "North"
        }"#;

        let snapshot = MatchSnapshot::from_json(legacy).unwrap();
        assert_eq!(snapshot.round_number, 2);
        assert_eq!(snapshot.scores, [0, 1, 2, 3]);
        assert_eq!(snapshot.passing_direction, "Left");
    }

    #[test]
    fn full_snapshot_roundtrip_preserves_state() {
        // Real 52-card deal in Passing phase with one valid submission.
        let mut state = MatchState::with_seed_round_direction(
            7,
            2,
            PassingDirection::Left,
            PlayerPosition::North,
        );
        state.set_pre_round_scores([1, 2, 3, 4]);

        let north_cards = state.round().hand(PlayerPosition::North).cards();
        let submitted = [north_cards[0], north_cards[1], north_cards[2]];
        state
            .round_mut()
            .submit_pass(PlayerPosition::North, submitted)
            .expect("valid pass submission");
        let expected_starter = state.round().starting_player();

        let snap = MatchSnapshot::capture_full(&state);
        let json = serde_json::to_string(&snap).unwrap();
        let parsed: MatchSnapshot = serde_json::from_str(&json).unwrap();
        let restored = parsed.try_restore_full().expect("valid snapshot restores");

        assert_eq!(restored.seed(), 7);
        assert_eq!(restored.round_number(), 2);
        assert_eq!(restored.scores().standings(), &[1, 2, 3, 4]);
        assert_eq!(restored.round_start_scores().standings(), &[1, 2, 3, 4]);

        let restored_round = restored.round();
        match restored_round.phase() {
            RoundPhase::Passing(ps) => {
                assert_eq!(
                    ps.submissions()[PlayerPosition::North.index()],
                    Some(submitted)
                );
            }
            other => panic!("expected Passing phase, got {other:?}"),
        }
        assert_eq!(restored_round.hand(PlayerPosition::North).len(), 10);
        assert_eq!(restored_round.starting_player(), expected_starter);
    }

    #[test]
    fn parse_card_handles_multibyte_utf8_safely() {
        assert_eq!(super::parse_card("Q♠"), None);
        assert_eq!(super::parse_card("♠"), None);
        assert_eq!(super::parse_card(""), None);
        assert_eq!(
            super::parse_card("QS"),
            Some(Card::new(Rank::Queen, Suit::Spades))
        );
    }

    #[test]
    fn try_restore_full_rejects_malformed_and_invalid_snapshots() {
        let state = MatchState::with_seed(PlayerPosition::North, 42);

        // 1. UTF-8 / malformed card string in hand
        let mut bad_card = MatchSnapshot::capture_full(&state);
        bad_card.round.as_mut().unwrap().hands[0][0] = "Q♠".to_string();
        assert!(bad_card.try_restore_full().is_err());

        // 2. Malformed card string in pass submission
        let mut bad_sub = MatchSnapshot::capture_full(&state);
        if let super::RoundPhaseSnapshot::Passing {
            ref mut submissions,
        } = bad_sub.round.as_mut().unwrap().phase
        {
            submissions[0] = Some(["ZZ".to_string(), "2C".to_string(), "3C".to_string()]);
        }
        assert!(bad_sub.try_restore_full().is_err());

        // 3. Duplicate cards across hands
        let mut dup_card = MatchSnapshot::capture_full(&state);
        let first = dup_card.round.as_ref().unwrap().hands[0][0].clone();
        dup_card.round.as_mut().unwrap().hands[1][0] = first;
        assert!(dup_card.try_restore_full().is_err());

        // 4. Huge round_number and round_number == 0
        let mut huge_round = MatchSnapshot::capture_full(&state);
        huge_round.round_number = 1_000_000;
        assert!(huge_round.try_restore_full().is_err());

        let mut zero_round = MatchSnapshot::capture_full(&state);
        zero_round.round_number = 0;
        assert!(zero_round.try_restore_full().is_err());

        // 5. Passing phase with Hold direction
        let mut bad_hold = MatchSnapshot::capture_full(&state);
        bad_hold.passing_direction = "Hold".to_string();
        assert!(bad_hold.try_restore_full().is_err());

        // 6. Incomplete trick in trick_history
        let mut incomplete_hist = MatchSnapshot::capture_full(&state);
        incomplete_hist
            .round
            .as_mut()
            .unwrap()
            .trick_history
            .push(super::TrickSnapshot {
                leader: PlayerPosition::North,
                plays: vec![super::PlaySnapshot {
                    position: PlayerPosition::North,
                    card: "2C".to_string(),
                }],
            });
        assert!(incomplete_hist.try_restore_full().is_err());
    }

    #[test]
    fn trick_snapshot_roundtrip() {
        let mut trick = Trick::new(PlayerPosition::North);
        trick
            .play(PlayerPosition::North, Card::new(Rank::Ten, Suit::Clubs))
            .unwrap();
        trick
            .play(PlayerPosition::East, Card::new(Rank::Queen, Suit::Clubs))
            .unwrap();
        let snap = super::TrickSnapshot::capture(&trick);
        let restored = snap.restore().unwrap();
        assert_eq!(restored.plays().len(), 2);
        assert_eq!(restored.leader(), PlayerPosition::North);
    }

    #[test]
    fn finished_match_snapshot_roundtrip_does_not_double_score() {
        let mut state = MatchState::with_seed_round_direction(
            77,
            4,
            PassingDirection::Hold,
            PlayerPosition::North,
        );
        state.set_pre_round_scores([95, 40, 60, 70]);
        // Play out all 13 tricks legally so round is completed with real penalties.
        for _ in 0..52 {
            let round = state.round();
            let seat = round
                .current_trick()
                .plays()
                .last()
                .map(|p| p.position.next())
                .unwrap_or_else(|| round.current_trick().leader());
            let legal = round.legal_cards(seat);
            let card = legal[0];
            let _ = state.round_mut().play_card(seat, card).unwrap();
        }
        assert!(state.is_round_ready_for_scoring());
        let winner = state.finish_round_and_start_next();
        assert!(winner.is_some());
        let final_scores = *state.scores().standings();

        // 1. Roundtrip with explicit match_winner
        let snap = MatchSnapshot::capture_full(&state);
        assert_eq!(snap.match_winner, winner);
        let json = serde_json::to_string(&snap).unwrap();
        let mut restored = MatchSnapshot::from_json(&json)
            .unwrap()
            .try_restore_full()
            .unwrap();
        assert_eq!(restored.finished_winner(), winner);
        assert_eq!(restored.finish_round_and_start_next(), winner);
        assert_eq!(*restored.scores().standings(), final_scores);

        // 2. Legacy snapshot missing match_winner still derives finished_winner
        let mut legacy_snap = snap;
        legacy_snap.match_winner = None;
        let mut legacy_restored = legacy_snap.try_restore_full().unwrap();
        assert_eq!(legacy_restored.finished_winner(), winner);
        assert_eq!(legacy_restored.finish_round_and_start_next(), winner);
        assert_eq!(*legacy_restored.scores().standings(), final_scores);
    }

    #[test]
    fn try_restore_full_rejects_complete_current_trick_and_mismatched_passing_index() {
        let state = MatchState::with_seed_round_direction(
            11,
            4,
            PassingDirection::Hold,
            PlayerPosition::North,
        );

        // 1. Complete 4-play current_trick rejected
        let mut four_play = MatchSnapshot::capture_full(&state);
        {
            let round = four_play.round.as_mut().unwrap();
            let c0 = round.hands[0].pop().unwrap();
            let c1 = round.hands[1].pop().unwrap();
            let c2 = round.hands[2].pop().unwrap();
            let c3 = round.hands[3].pop().unwrap();
            round.current_trick = super::TrickSnapshot {
                leader: PlayerPosition::North,
                plays: vec![
                    super::PlaySnapshot {
                        position: PlayerPosition::North,
                        card: c0,
                    },
                    super::PlaySnapshot {
                        position: PlayerPosition::East,
                        card: c1,
                    },
                    super::PlaySnapshot {
                        position: PlayerPosition::South,
                        card: c2,
                    },
                    super::PlaySnapshot {
                        position: PlayerPosition::West,
                        card: c3,
                    },
                ],
            };
        }
        assert!(four_play.try_restore_full().is_err());

        // 2. Mismatched passing_index vs passing_direction rejected
        let mut bad_index = MatchSnapshot::capture_full(&state);
        bad_index.passing_index = Some(0); // Left != Hold
        assert!(bad_index.try_restore_full().is_err());

        let mut oob_index = MatchSnapshot::capture_full(&state);
        oob_index.passing_index = Some(99);
        assert!(oob_index.try_restore_full().is_err());

        // 3. Passing phase with non-empty current_trick rejected
        let passing_state = MatchState::with_seed(PlayerPosition::North, 12);
        let mut passing_with_play = MatchSnapshot::capture_full(&passing_state);
        {
            let round = passing_with_play.round.as_mut().unwrap();
            let c0 = round.hands[0].pop().unwrap();
            round.current_trick = super::TrickSnapshot {
                leader: PlayerPosition::North,
                plays: vec![super::PlaySnapshot {
                    position: PlayerPosition::North,
                    card: c0,
                }],
            };
        }
        assert!(passing_with_play.try_restore_full().is_err());

        // 4. Hand length > 13 rejected, and Passing hand + submission > 13 rejected
        let mut overfull_hand = MatchSnapshot::capture_full(&state);
        {
            let round = overfull_hand.round.as_mut().unwrap();
            let extra = round.hands[1].pop().unwrap();
            round.hands[0].push(extra);
        }
        assert!(overfull_hand.try_restore_full().is_err());

        let mut overfull_pass = MatchSnapshot::capture_full(&passing_state);
        {
            let round = overfull_pass.round.as_mut().unwrap();
            let s0 = round.hands[1].pop().unwrap();
            let s1 = round.hands[1].pop().unwrap();
            let s2 = round.hands[1].pop().unwrap();
            if let super::RoundPhaseSnapshot::Passing {
                ref mut submissions,
            } = round.phase
            {
                // Seat 0 still has 13 cards + 3 submitted = 16 > 13
                submissions[0] = Some([s0, s1, s2]);
            }
        }
        assert!(overfull_pass.try_restore_full().is_err());

        // 5. hearts_broken == false when a penalty card is already played rejected
        let mut broken_mismatch = MatchSnapshot::capture_full(&state);
        {
            let round = broken_mismatch.round.as_mut().unwrap();
            // Find any heart or QS in hands and move it to current_trick
            let mut moved = None;
            for h in &mut round.hands {
                if let Some(pos) = h.iter().position(|c| c.ends_with('H') || c == "QS") {
                    moved = Some(h.remove(pos));
                    break;
                }
            }
            round.hearts_broken = false;
            round.current_trick = super::TrickSnapshot {
                leader: PlayerPosition::North,
                plays: vec![super::PlaySnapshot {
                    position: PlayerPosition::North,
                    card: moved.unwrap(),
                }],
            };
        }
        assert!(broken_mismatch.try_restore_full().is_err());
    }

    #[test]
    fn round_start_scores_roundtrip_and_legacy_derivation() {
        let mut state = MatchState::with_seed_round_direction(
            77,
            4,
            PassingDirection::Hold,
            PlayerPosition::North,
        );
        let pre_round = [95, 40, 60, 70];
        state.set_pre_round_scores(pre_round);

        for _ in 0..52 {
            let round = state.round();
            let seat = round
                .current_trick()
                .plays()
                .last()
                .map(|p| p.position.next())
                .unwrap_or_else(|| round.current_trick().leader());
            let legal = round.legal_cards(seat);
            let _ = state.round_mut().play_card(seat, legal[0]).unwrap();
        }
        let winner = state.finish_round_and_start_next();
        assert!(winner.is_some());
        let post_round = *state.scores().standings();
        assert_ne!(post_round, pre_round);

        // Explicit round_start_scores roundtrips cleanly.
        let snap = MatchSnapshot::capture_full(&state);
        assert_eq!(snap.round_start_scores, Some(pre_round));
        let restored = snap.clone().try_restore_full().unwrap();
        assert_eq!(restored.round_start_scores().standings(), &pre_round);
        assert_eq!(restored.scores().standings(), &post_round);

        // Legacy snapshot missing round_start_scores derives pre-round scores.
        let mut legacy = snap;
        legacy.round_start_scores = None;
        let legacy_restored = legacy.try_restore_full().unwrap();
        assert_eq!(legacy_restored.round_start_scores().standings(), &pre_round);
        assert_eq!(legacy_restored.scores().standings(), &post_round);
    }

    #[test]
    fn try_restore_full_enforces_conservation_chain_2c_hearts_and_winner() {
        // Play 1 full trick from a Hold round so we have trick_history + Playing state.
        let mut state = MatchState::with_seed_round_direction(
            42,
            4,
            PassingDirection::Hold,
            PlayerPosition::North,
        );
        for _ in 0..4 {
            let round = state.round();
            let seat = round
                .current_trick()
                .plays()
                .last()
                .map(|p| p.position.next())
                .unwrap_or_else(|| round.current_trick().leader());
            let legal = round.legal_cards(seat);
            let _ = state.round_mut().play_card(seat, legal[0]).unwrap();
        }

        // Baseline valid snapshot restores.
        let base = MatchSnapshot::capture_full(&state);
        assert!(base.clone().try_restore_full().is_ok());

        // 1. 52-card conservation rejection (missing card in Playing).
        let mut short_hand = base.clone();
        short_hand.round.as_mut().unwrap().hands[0].pop();
        assert!(short_hand.try_restore_full().is_err());

        // 2. 52-card conservation rejection in Passing.
        let passing_state = MatchState::with_seed(PlayerPosition::North, 42);
        let mut short_passing = MatchSnapshot::capture_full(&passing_state);
        short_passing.round.as_mut().unwrap().hands[0].pop();
        assert!(short_passing.try_restore_full().is_err());

        // 3. Broken leader chain rejection.
        let mut bad_leader = base.clone();
        let next_leader = bad_leader
            .round
            .as_ref()
            .unwrap()
            .current_trick
            .leader
            .next();
        bad_leader.round.as_mut().unwrap().current_trick.leader = next_leader;
        assert!(bad_leader.try_restore_full().is_err());

        // 4. First play of trick 1 not 2C rejection (swap 2C with another card in same seat's hand).
        let mut bad_first_play = base.clone();
        {
            let round = bad_first_play.round.as_mut().unwrap();
            let starter = round.starting_player.index();
            let replacement = round.hands[starter].pop().unwrap();
            let prev = std::mem::replace(&mut round.trick_history[0].plays[0].card, replacement);
            round.hands[starter].push(prev);
        }
        assert!(bad_first_play.try_restore_full().is_err());

        // 5. Missing 2C in starting_player's hand before trick 1 lead.
        let fresh_hold = MatchState::with_seed_round_direction(
            42,
            4,
            PassingDirection::Hold,
            PlayerPosition::North,
        );
        let mut wrong_2c_holder = MatchSnapshot::capture_full(&fresh_hold);
        {
            let starter = wrong_2c_holder.round_starting_player;
            let other = starter.next();
            wrong_2c_holder.round_starting_player = other;
            let round = wrong_2c_holder.round.as_mut().unwrap();
            round.starting_player = other;
            round.current_trick.leader = other;
        }
        assert!(wrong_2c_holder.try_restore_full().is_err());

        // 6. Bogus hearts_broken = true when no penalty card has been played.
        let mut bogus_hearts = MatchSnapshot::capture_full(&fresh_hold);
        bogus_hearts.round.as_mut().unwrap().hearts_broken = true;
        assert!(bogus_hearts.try_restore_full().is_err());

        let mut bogus_passing_hearts = MatchSnapshot::capture_full(&passing_state);
        bogus_passing_hearts.round.as_mut().unwrap().hearts_broken = true;
        assert!(bogus_passing_hearts.try_restore_full().is_err());

        // 7. round_starting_player != round.starting_player rejection.
        let mut starter_mismatch = base.clone();
        starter_mismatch.round_starting_player = starter_mismatch.round_starting_player.next();
        assert!(starter_mismatch.try_restore_full().is_err());

        // 8. Invalid match_winner rejections:
        //    (a) no score >= 100
        let mut winner_low_scores = base.clone();
        winner_low_scores.scores = [10, 20, 30, 40];
        winner_low_scores.match_winner = Some(PlayerPosition::North);
        assert!(winner_low_scores.try_restore_full().is_err());

        //    (b) match_winner is not unique lowest-score leader
        let mut winner_wrong_seat = base.clone();
        winner_wrong_seat.scores = [10, 105, 50, 60];
        winner_wrong_seat.match_winner = Some(PlayerPosition::East);
        assert!(winner_wrong_seat.try_restore_full().is_err());

        //    (c) match_winner set while round has < 13 tricks completed
        let mut winner_incomplete_round = base.clone();
        winner_incomplete_round.scores = [10, 105, 50, 60];
        winner_incomplete_round.match_winner = Some(PlayerPosition::North);
        assert!(winner_incomplete_round.try_restore_full().is_err());

        // 9. Mid-round zombie snapshot with score >= 100 and a unique leader is rejected,
        //    while a valid tiebreaker mid-round snapshot (no unique leader) is accepted.
        let mut zombie_mid_round = base.clone();
        zombie_mid_round.scores = [10, 105, 50, 60];
        zombie_mid_round.match_winner = None;
        assert!(zombie_mid_round.try_restore_full().is_err());

        let mut tiebreaker_mid_round = base.clone();
        tiebreaker_mid_round.scores = [40, 40, 105, 60];
        tiebreaker_mid_round.round_start_scores = Some([40, 40, 105, 60]);
        tiebreaker_mid_round.match_winner = None;
        assert!(tiebreaker_mid_round.try_restore_full().is_ok());
    }

    #[test]
    fn try_restore_full_enforces_round_start_scores_legacy_split_brain_and_passing_2c() {
        // 1. Mid-round contradictory round_start_scores rejected.
        let fresh_hold = MatchState::with_seed_round_direction(
            42,
            4,
            PassingDirection::Hold,
            PlayerPosition::North,
        );
        let mut contradictory_mid = MatchSnapshot::capture_full(&fresh_hold);
        contradictory_mid.scores = [10, 20, 30, 40];
        contradictory_mid.round_start_scores = Some([0, 20, 30, 40]);
        assert!(contradictory_mid.try_restore_full().is_err());

        // Build a finished match snapshot (13 completed tricks, unique winner at >= 100).
        let mut finished = MatchState::with_seed_round_direction(
            77,
            4,
            PassingDirection::Hold,
            PlayerPosition::North,
        );
        finished.set_pre_round_scores([95, 40, 60, 70]);
        for _ in 0..52 {
            let round = finished.round();
            let seat = round
                .current_trick()
                .plays()
                .last()
                .map(|p| p.position.next())
                .unwrap_or_else(|| round.current_trick().leader());
            let legal = round.legal_cards(seat);
            let _ = finished.round_mut().play_card(seat, legal[0]).unwrap();
        }
        let winner = finished
            .finish_round_and_start_next()
            .expect("finished match has winner");
        let finished_snap = MatchSnapshot::capture_full(&finished);
        let mut delta_board = crate::model::score::ScoreBoard::new();
        delta_board.apply_hand(finished.round().penalty_totals());
        let delta = *delta_board.standings();

        // 2. Finished round with mismatched explicit round_start_scores rejected.
        let mut bad_start = finished_snap.clone();
        bad_start.round_start_scores = Some([94, 40, 60, 70]);
        assert!(bad_start.try_restore_full().is_err());

        // 3. Finished round whose explicit round_start_scores already had a unique >= 100 winner rejected.
        let already_won_start = [110, 40, 60, 70];
        let mut already_won_post = crate::model::score::ScoreBoard::new();
        already_won_post.set_totals(already_won_start);
        already_won_post.apply_hand(finished.round().penalty_totals());
        let mut already_won_snap = finished_snap.clone();
        already_won_snap.round_start_scores = Some(already_won_start);
        already_won_snap.scores = *already_won_post.standings();
        already_won_snap.match_winner = already_won_post.unique_leader();
        assert!(already_won_snap.match_winner.is_some());
        assert!(already_won_snap.clone().try_restore_full().is_err());

        // 4. Legacy finished round (round_start_scores: None) with score < delta underflow rejected.
        let nonzero_seat = delta
            .iter()
            .position(|&d| d > 0)
            .expect("at least one seat received penalties");
        let mut underflow_snap = finished_snap.clone();
        underflow_snap.round_start_scores = None;
        let mut underflow_scores = [110, 120, 130, 140];
        underflow_scores[nonzero_seat] = delta[nonzero_seat] - 1;
        underflow_snap.scores = underflow_scores;
        let mut uf_board = crate::model::score::ScoreBoard::new();
        uf_board.set_totals(underflow_scores);
        underflow_snap.match_winner = uf_board.unique_leader();
        assert!(underflow_snap.match_winner.is_some());
        assert!(underflow_snap.try_restore_full().is_err());

        // 5. Legacy finished round (round_start_scores: None) whose derived pre-round scores
        //    already had a unique >= 100 winner rejected.
        let mut legacy_already_won = already_won_snap;
        legacy_already_won.round_start_scores = None;
        assert!(legacy_already_won.try_restore_full().is_err());

        // 6. Legacy round: None split-brain (>= 100 with unique leader and match_winner: None) rejected,
        //    while explicit MatchSnapshot::capture(&finished) (round: None, match_winner: Some) succeeds.
        let mut legacy_split_brain = MatchSnapshot::capture(&finished);
        assert!(legacy_split_brain.round.is_none());
        assert_eq!(legacy_split_brain.match_winner, Some(winner));
        let restored_minimal_finished = legacy_split_brain
            .clone()
            .try_restore_full()
            .expect("explicit capture(&finished) with match_winner restores");
        assert_eq!(restored_minimal_finished.finished_winner(), Some(winner));

        legacy_split_brain.match_winner = None;
        legacy_split_brain.round_start_scores = None;
        assert!(legacy_split_brain.try_restore_full().is_err());

        // 7. Passing phase starting_player must hold 2C in hand or in their pass submission.
        let mut passing = MatchState::with_seed(PlayerPosition::North, 42);
        let starter = passing.round().starting_player();
        let two_c = Card::new(Rank::Two, Suit::Clubs);
        let starter_cards = passing.round().hand(starter).cards().to_vec();
        let mut pass_with_2c = [two_c; 3];
        let mut idx = 1;
        for card in starter_cards {
            if card != two_c && idx < 3 {
                pass_with_2c[idx] = card;
                idx += 1;
            }
        }
        passing
            .round_mut()
            .submit_pass(starter, pass_with_2c)
            .expect("starter submits pass containing 2C");
        let pass_with_2c_snap = MatchSnapshot::capture_full(&passing);
        assert!(
            pass_with_2c_snap.clone().try_restore_full().is_ok(),
            "starter holding 2C in pass submission must restore"
        );

        let mut wrong_passing_starter = pass_with_2c_snap;
        let other = starter.next();
        wrong_passing_starter.round_starting_player = other;
        let round = wrong_passing_starter.round.as_mut().unwrap();
        round.starting_player = other;
        round.current_trick.leader = other;
        assert!(
            wrong_passing_starter.try_restore_full().is_err(),
            "passing starting_player without 2C in hand or submission must be rejected"
        );
    }

    #[test]
    fn try_restore_full_rejects_illegal_plays_via_replay() {
        let mut state = MatchState::with_seed_round_direction(
            42,
            4,
            PassingDirection::Hold,
            PlayerPosition::North,
        );
        // Play 1 full legal trick (2C led) so we have a valid baseline with trick_history[0].
        for _ in 0..4 {
            let round = state.round();
            let seat = round
                .current_trick()
                .plays()
                .last()
                .map(|p| p.position.next())
                .unwrap_or_else(|| round.current_trick().leader());
            let legal = round.legal_cards(seat);
            let _ = state.round_mut().play_card(seat, legal[0]).unwrap();
        }
        let base = MatchSnapshot::capture_full(&state);
        assert!(base.clone().try_restore_full().is_ok());

        // 1. Revoke on trick 1: swap a follower's played club with a non-club still in their hand.
        let mut revoke_snap = base.clone();
        {
            let round = revoke_snap.round.as_mut().unwrap();
            let mut swapped = false;
            for play_idx in 1..4 {
                let seat_idx = round.trick_history[0].plays[play_idx].position.index();
                let played = round.trick_history[0].plays[play_idx].card.clone();
                if played.ends_with('C')
                    && let Some(off_pos) = round.hands[seat_idx]
                        .iter()
                        .position(|c| !c.ends_with('C') && !c.ends_with('H') && c != "QS")
                {
                    let off_card = std::mem::replace(&mut round.hands[seat_idx][off_pos], played);
                    round.trick_history[0].plays[play_idx].card = off_card;
                    // Recompute expected current_trick leader in case trick winner changed.
                    let restored_t0 = round.trick_history[0].clone().restore().unwrap();
                    round.current_trick.leader = restored_t0.winner().unwrap();
                    swapped = true;
                    break;
                }
            }
            assert!(
                swapped,
                "expected a follower who played clubs and holds a safe off-suit card"
            );
        }
        let err = revoke_snap
            .try_restore_full()
            .expect_err("revoke must be rejected");
        assert!(
            err.contains("MustFollowSuit"),
            "expected MustFollowSuit error, got: {err}"
        );

        // 2. Illegal unbroken-heart lead on trick 2 (while holding a non-heart).
        let mut bad_heart_lead = base;
        {
            let round = bad_heart_lead.round.as_mut().unwrap();
            assert!(
                !round.hearts_broken,
                "baseline trick 1 should not break hearts"
            );
            let leader = round.current_trick.leader;
            let leader_idx = leader.index();
            let heart_pos = round.hands[leader_idx]
                .iter()
                .position(|c| c.ends_with('H'))
                .expect("leader holds a heart");
            assert!(
                round.hands[leader_idx].iter().any(|c| !c.ends_with('H')),
                "leader holds a non-heart"
            );
            let heart = round.hands[leader_idx].remove(heart_pos);
            round.current_trick.plays.push(super::PlaySnapshot {
                position: leader,
                card: heart,
            });
            round.hearts_broken = true;
        }
        let err = bad_heart_lead
            .try_restore_full()
            .expect_err("leading heart before hearts broken must be rejected");
        assert!(
            err.contains("HeartsNotBroken"),
            "expected HeartsNotBroken error, got: {err}"
        );
    }

    #[test]
    fn try_restore_full_validates_legacy_round_none_round_start_scores() {
        let mut finished = MatchState::with_seed_round_direction(
            77,
            4,
            PassingDirection::Hold,
            PlayerPosition::North,
        );
        finished.set_pre_round_scores([95, 40, 60, 70]);
        for _ in 0..52 {
            let round = finished.round();
            let seat = round
                .current_trick()
                .plays()
                .last()
                .map(|p| p.position.next())
                .unwrap_or_else(|| round.current_trick().leader());
            let legal = round.legal_cards(seat);
            let _ = finished.round_mut().play_card(seat, legal[0]).unwrap();
        }
        let winner = finished
            .finish_round_and_start_next()
            .expect("finished match has winner");
        let base_legacy = MatchSnapshot::capture(&finished);
        assert!(base_legacy.round.is_none());
        assert_eq!(base_legacy.match_winner, Some(winner));

        // 1. round_start_scores exceeding final scores for any seat must be rejected.
        let mut exceeding = base_legacy.clone();
        let mut bad_start = exceeding.scores;
        bad_start[0] = bad_start[0].saturating_add(1);
        exceeding.round_start_scores = Some(bad_start);
        assert!(
            exceeding.try_restore_full().is_err(),
            "round_start_scores exceeding scores must be rejected for round: None"
        );

        // 2. round_start_scores that already had a unique winner at >= 100 must be rejected.
        let mut already_won = base_legacy.clone();
        already_won.scores = [110, 40, 60, 70];
        already_won.round_start_scores = Some([105, 40, 60, 70]);
        already_won.match_winner = Some(PlayerPosition::East);
        assert!(
            already_won.try_restore_full().is_err(),
            "pre-round scores already having a unique >= 100 winner must be rejected for round: None"
        );

        // 3. Valid tiebreaker pre-round scores (tied lowest at >= 100) must be accepted.
        let mut tiebreaker = base_legacy.clone();
        tiebreaker.round_start_scores = Some([100, 100, 105, 110]);
        tiebreaker.scores = [100, 113, 118, 110];
        tiebreaker.match_winner = Some(PlayerPosition::North);
        let restored = tiebreaker
            .try_restore_full()
            .expect("valid tiebreaker round_start_scores should restore");
        assert_eq!(restored.finished_winner(), Some(PlayerPosition::North));
        assert_eq!(
            restored.round_start_scores().standings(),
            &[100, 100, 105, 110]
        );

        // 4. Valid normal round (+26 total delta) must be accepted.
        let mut normal_delta = base_legacy.clone();
        normal_delta.round_start_scores = Some([80, 40, 60, 70]);
        normal_delta.scores = [100, 42, 64, 70]; // delta = [20, 2, 4, 0], sum = 26
        normal_delta.match_winner = Some(PlayerPosition::East);
        let restored_normal = normal_delta
            .try_restore_full()
            .expect("valid +26 normal round delta should restore");
        assert_eq!(
            restored_normal.round_start_scores().standings(),
            &[80, 40, 60, 70]
        );

        // 5. Valid shoot-the-moon round (3x26 + 0 delta) must be accepted.
        let mut moon_delta = base_legacy.clone();
        moon_delta.round_start_scores = Some([75, 40, 60, 70]);
        moon_delta.scores = [101, 40, 86, 96]; // delta = [26, 0, 26, 26]
        moon_delta.match_winner = Some(PlayerPosition::East);
        let restored_moon = moon_delta
            .try_restore_full()
            .expect("valid moon (3x26 + 0) round delta should restore");
        assert_eq!(
            restored_moon.round_start_scores().standings(),
            &[75, 40, 60, 70]
        );

        // 6. Invalid +1 round delta must be rejected.
        let mut plus_one = base_legacy.clone();
        plus_one.round_start_scores = Some([99, 40, 60, 70]);
        plus_one.scores = [100, 40, 60, 70]; // delta = [1, 0, 0, 0]
        plus_one.match_winner = Some(PlayerPosition::East);
        assert!(
            plus_one.try_restore_full().is_err(),
            "+1 round delta must be rejected for round: None"
        );

        // 7. Invalid +280 round delta must be rejected.
        let mut plus_280 = base_legacy.clone();
        plus_280.round_start_scores = Some([20, 40, 60, 70]);
        plus_280.scores = [100, 120, 120, 130]; // delta = [80, 80, 60, 60], sum = 280
        plus_280.match_winner = Some(PlayerPosition::North);
        assert!(
            plus_280.try_restore_full().is_err(),
            "+280 round delta must be rejected for round: None"
        );

        // 8. Impossible single-seat +26 delta [0, 26, 0, 0] must be rejected (in Hearts, taking
        //    all 26 points shoots the moon and produces [26, 0, 26, 26]).
        let mut single_seat_26 = base_legacy.clone();
        single_seat_26.round_start_scores = Some([10, 74, 50, 50]);
        single_seat_26.scores = [10, 100, 50, 50]; // delta = [0, 26, 0, 0]
        single_seat_26.match_winner = Some(PlayerPosition::North);
        assert!(
            single_seat_26.try_restore_full().is_err(),
            "single-seat +26 delta [0, 26, 0, 0] must be rejected for round: None"
        );

        // 9. Valid split [0, 25, 1, 0] and moon [26, 0, 26, 26] must still be accepted.
        let mut split_25_1 = base_legacy.clone();
        split_25_1.round_start_scores = Some([10, 75, 49, 50]);
        split_25_1.scores = [10, 100, 50, 50]; // delta = [0, 25, 1, 0]
        split_25_1.match_winner = Some(PlayerPosition::North);
        assert!(
            split_25_1.try_restore_full().is_ok(),
            "valid [0, 25, 1, 0] round delta must be accepted"
        );

        let mut moon_east = base_legacy;
        moon_east.round_start_scores = Some([74, 40, 50, 50]);
        moon_east.scores = [100, 40, 76, 76]; // delta = [26, 0, 26, 26]
        moon_east.match_winner = Some(PlayerPosition::East);
        assert!(
            moon_east.try_restore_full().is_ok(),
            "valid moon [26, 0, 26, 26] round delta must be accepted"
        );
    }

    #[test]
    fn resolved_passes_snapshot_roundtrip_and_validation() {
        let mut state = MatchState::with_seed_round_direction(
            901,
            1,
            PassingDirection::Left,
            PlayerPosition::North,
        );
        let mut expected_passes = [[Card::new(Rank::Two, Suit::Clubs); 3]; 4];
        for seat in PlayerPosition::LOOP {
            let cards = [
                state.round().hand(seat).cards()[0],
                state.round().hand(seat).cards()[1],
                state.round().hand(seat).cards()[2],
            ];
            expected_passes[seat.index()] = cards;
            state.round_mut().submit_pass(seat, cards).unwrap();
        }
        state.round_mut().resolve_passes().unwrap();
        assert_eq!(state.round().resolved_passes(), Some(&expected_passes));

        // Play 2 tricks mid-round so some passed cards may already be played.
        for _ in 0..8 {
            let round = state.round();
            let seat = round
                .current_trick()
                .plays()
                .last()
                .map(|p| p.position.next())
                .unwrap_or_else(|| round.current_trick().leader());
            let legal = round.legal_cards(seat);
            state.round_mut().play_card(seat, legal[0]).unwrap();
        }

        let json = MatchSnapshot::to_json_full(&state).unwrap();
        let snap = MatchSnapshot::from_json(&json).unwrap();
        assert!(snap.round.as_ref().unwrap().resolved_passes.is_some());
        let restored = snap.clone().try_restore_full().expect("valid roundtrip");
        assert_eq!(restored.round().resolved_passes(), Some(&expected_passes));

        // Legacy snapshot without resolved_passes remains 100% backward-compatible.
        let mut legacy = snap.clone();
        legacy.round.as_mut().unwrap().resolved_passes = None;
        let legacy_json = serde_json::to_string(&legacy).unwrap();
        assert!(!legacy_json.contains("resolved_passes"));
        let restored_legacy = MatchSnapshot::from_json(&legacy_json)
            .unwrap()
            .try_restore_full()
            .expect("legacy snapshot without resolved_passes must restore");
        assert_eq!(restored_legacy.round().resolved_passes(), None);

        // Duplicate card across resolved_passes must be rejected.
        let mut dup_snap = snap.clone();
        let rp = dup_snap
            .round
            .as_mut()
            .unwrap()
            .resolved_passes
            .as_mut()
            .unwrap();
        rp[1][0] = rp[0][0].clone();
        assert!(
            dup_snap.try_restore_full().is_err(),
            "duplicate card in resolved_passes must be rejected"
        );

        // Invalid card string in resolved_passes must be rejected.
        let mut bad_card_snap = snap.clone();
        bad_card_snap
            .round
            .as_mut()
            .unwrap()
            .resolved_passes
            .as_mut()
            .unwrap()[0][0] = "ZZ".to_string();
        assert!(
            bad_card_snap.try_restore_full().is_err(),
            "invalid card in resolved_passes must be rejected"
        );

        // Card not in recipient's post-pass hand must be rejected (swap North's pass with South's pass).
        let mut wrong_recipient = snap;
        wrong_recipient
            .round
            .as_mut()
            .unwrap()
            .resolved_passes
            .as_mut()
            .unwrap()
            .swap(0, 2);
        assert!(
            wrong_recipient.try_restore_full().is_err(),
            "resolved_passes card not in target's post-pass hand must be rejected"
        );

        // resolved_passes on a Passing-phase snapshot must be rejected.
        let passing_state = MatchState::with_seed_round_direction(
            902,
            1,
            PassingDirection::Left,
            PlayerPosition::North,
        );
        let mut bad_passing = MatchSnapshot::capture_full(&passing_state);
        bad_passing.round.as_mut().unwrap().resolved_passes = Some([
            ["2C".into(), "3C".into(), "4C".into()],
            ["5C".into(), "6C".into(), "7C".into()],
            ["8C".into(), "9C".into(), "10C".into()],
            ["JC".into(), "QC".into(), "KC".into()],
        ]);
        assert!(
            bad_passing.try_restore_full().is_err(),
            "Passing phase with resolved_passes must be rejected"
        );

        // resolved_passes on a Hold-direction snapshot must be rejected.
        let hold_state = MatchState::with_seed_round_direction(
            903,
            4,
            PassingDirection::Hold,
            PlayerPosition::North,
        );
        let mut bad_hold = MatchSnapshot::capture_full(&hold_state);
        bad_hold.round.as_mut().unwrap().resolved_passes = Some([
            ["2C".into(), "3C".into(), "4C".into()],
            ["5C".into(), "6C".into(), "7C".into()],
            ["8C".into(), "9C".into(), "10C".into()],
            ["JC".into(), "QC".into(), "KC".into()],
        ]);
        assert!(
            bad_hold.try_restore_full().is_err(),
            "Hold direction with resolved_passes must be rejected"
        );
    }
}
