use super::match_state::{MAX_ROUND_NUMBER, MatchState};
use crate::model::card::Card;
use crate::model::hand::Hand;
use crate::model::passing::{PassingDirection, PassingState};
use crate::model::player::PlayerPosition;
use crate::model::rank::Rank;
use crate::model::round::{RoundPhase, RoundState};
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
        state.set_round_start_scores(*state.scores());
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
        state.set_round_start_scores(*state.scores());

        if let Some(round_snapshot) = self.round {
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

        RoundSnapshot {
            hands,
            current_trick,
            trick_history,
            phase,
            hearts_broken: round.hearts_broken(),
            starting_player: round.starting_player(),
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

        if !self.hearts_broken && penalty_played {
            return Err(
                "hearts_broken is false despite a penalty card already played in trick history or current trick"
                    .to_string(),
            );
        }

        let phase = match self.phase {
            RoundPhaseSnapshot::Playing => RoundPhase::Playing,
            RoundPhaseSnapshot::Passing { submissions } => {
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
                let mut parsed_submissions: [Option<[Card; 3]>; 4] = [None; 4];
                for (seat_idx, sub) in (*submissions).into_iter().enumerate() {
                    if let Some([c0, c1, c2]) = sub {
                        if hands[seat_idx].len() + 3 > 13 {
                            return Err(format!(
                                "seat {seat_idx} hand ({}) plus pass submission (3) exceeds 13 cards",
                                hands[seat_idx].len()
                            ));
                        }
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
                }
                let state = PassingState::with_submissions(passing_direction, parsed_submissions);
                RoundPhase::Passing(state)
            }
        };

        let round = RoundState::from_hands_with_state(
            hands,
            self.starting_player,
            passing_direction,
            phase,
            current_trick,
            trick_history,
            self.hearts_broken,
        );

        Ok(round)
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
    use crate::model::hand::Hand;
    use crate::model::passing::{PassingDirection, PassingState};
    use crate::model::player::PlayerPosition;
    use crate::model::rank::Rank;
    use crate::model::round::{RoundPhase, RoundState};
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
        // Build a small custom round: passing phase with one valid submission.
        let hands = [
            Hand::with_cards(vec![
                Card::new(Rank::Two, Suit::Clubs),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Four, Suit::Clubs),
                Card::new(Rank::Five, Suit::Clubs),
            ]),
            Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades)]),
            Hand::with_cards(vec![Card::new(Rank::Two, Suit::Diamonds)]),
            Hand::with_cards(vec![Card::new(Rank::Two, Suit::Hearts)]),
        ];
        let mut round = RoundState::from_hands(
            hands,
            PlayerPosition::North,
            PassingDirection::Left,
            RoundPhase::Passing(PassingState::new(PassingDirection::Left)),
        );
        // Submit one pass to ensure submissions are captured and restored.
        let submitted = [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
        ];
        round
            .submit_pass(PlayerPosition::North, submitted)
            .expect("valid pass submission");

        let mut state = MatchState::with_seed_round_direction(
            7,
            2,
            PassingDirection::Left,
            PlayerPosition::North,
        );
        state.scores_mut().set_totals([1, 2, 3, 4]);
        state.set_round(round.clone());

        let snap = MatchSnapshot::capture_full(&state);
        let json = serde_json::to_string(&snap).unwrap();
        let parsed: MatchSnapshot = serde_json::from_str(&json).unwrap();
        let restored = parsed.try_restore_full().expect("valid snapshot restores");

        assert_eq!(restored.seed(), 7);
        assert_eq!(restored.round_number(), 2);
        assert_eq!(restored.scores().standings(), &[1, 2, 3, 4]);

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
        assert_eq!(restored_round.hand(PlayerPosition::North).len(), 1);
        assert_eq!(restored_round.starting_player(), PlayerPosition::North);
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
        state.scores_mut().set_totals([95, 40, 60, 70]);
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
}
