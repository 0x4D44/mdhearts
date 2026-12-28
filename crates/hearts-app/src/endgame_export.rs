use crate::bot::{MoonState, UnseenTracker};
use crate::controller::GameController;
use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::{PassingDirection, PassingState};
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::{RoundPhase, RoundState};
use hearts_core::model::score::ScoreBoard;
use hearts_core::model::suit::Suit;
use hearts_core::model::trick::{Play, Trick};
use serde::{Deserialize, Serialize};
use std::array;
use std::collections::{BTreeMap, HashSet};
use std::fmt;

const fn legacy_version() -> u32 {
    1
}

#[derive(Debug, Serialize, Deserialize)]
pub struct EndgameExport {
    #[serde(default = "legacy_version")]
    pub version: u32,
    #[serde(default)]
    pub seed: Option<u64>,
    pub seat: String,
    #[serde(default)]
    pub round_number: Option<u32>,
    #[serde(default)]
    pub starting_player: Option<String>,
    #[serde(default)]
    pub passing_direction: Option<String>,
    #[serde(default)]
    pub phase: Option<String>,
    pub hearts_broken: bool,
    pub leader: String,
    #[serde(default)]
    pub hands: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub current_trick: Option<TrickExport>,
    #[serde(default)]
    pub completed_tricks: Vec<TrickExport>,
    #[serde(default)]
    pub scores: Option<[u32; 4]>,
    #[serde(default)]
    pub penalties: Option<[u8; 4]>,
    #[serde(default)]
    pub next_to_play: Option<String>,
    #[serde(default)]
    pub moon_states: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub voids: Option<BTreeMap<String, [bool; 4]>>,
    #[serde(default)]
    pub pass_submissions: Option<[Option<[String; 3]>; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_passes: Option<[[String; 3]; 4]>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TrickExport {
    pub leader: String,
    #[serde(default)]
    pub plays: Vec<PlayExport>,
    #[serde(default)]
    pub penalties: Option<u8>,
    #[serde(default)]
    pub is_complete: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PlayExport {
    pub seat: String,
    pub card: String,
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug)]
pub struct EndgameRehydrate {
    pub round: RoundState,
    #[allow(dead_code)]
    pub scores: ScoreBoard,
    #[allow(dead_code)]
    pub passing_direction: PassingDirection,
    #[allow(dead_code)]
    pub tracker: UnseenTracker,
    pub next_to_play: PlayerPosition,
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug)]
pub enum EndgameLoadError {
    UnknownSeat(String),
    UnknownCard(String),
    UnknownSuit(String),
    UnknownRank(String),
    UnknownPassingDirection(String),
    UnknownPhase(String),
    UnknownMoonState(String),
    MissingField(&'static str),
    TrickOutOfOrder,
    DuplicateCard(String),
    InvalidTrick(&'static str),
    InvalidPassingState(&'static str),
}

impl fmt::Display for EndgameLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EndgameLoadError::UnknownSeat(s) => write!(f, "unknown seat '{s}'"),
            EndgameLoadError::UnknownCard(c) => write!(f, "unknown card '{c}'"),
            EndgameLoadError::UnknownSuit(s) => write!(f, "unknown suit '{s}'"),
            EndgameLoadError::UnknownRank(r) => write!(f, "unknown rank '{r}'"),
            EndgameLoadError::UnknownPassingDirection(p) => {
                write!(f, "unknown passing direction '{p}'")
            }
            EndgameLoadError::UnknownPhase(p) => write!(f, "unknown phase '{p}'"),
            EndgameLoadError::UnknownMoonState(m) => write!(f, "unknown moon state '{m}'"),
            EndgameLoadError::MissingField(name) => write!(f, "missing field {name}"),
            EndgameLoadError::TrickOutOfOrder => write!(f, "invalid trick order in export"),
            EndgameLoadError::DuplicateCard(c) => write!(f, "duplicate card '{c}' in export"),
            EndgameLoadError::InvalidTrick(msg) => write!(f, "invalid trick in export: {msg}"),
            EndgameLoadError::InvalidPassingState(msg) => {
                write!(f, "invalid passing state in export: {msg}")
            }
        }
    }
}

impl std::error::Error for EndgameLoadError {}

impl EndgameExport {
    pub fn capture(controller: &GameController, focus: PlayerPosition, seed: Option<u64>) -> Self {
        let ctx = controller.bot_context(focus);
        let round = ctx.round;
        let tracker = ctx.tracker;
        let passing = controller.passing_direction();
        let next_to_play = controller.expected_to_play();
        let mut hands = BTreeMap::new();
        for seat in PlayerPosition::LOOP.iter().copied() {
            let cards: Vec<String> = round
                .hand(seat)
                .iter()
                .map(|card| card.to_string())
                .collect();
            hands.insert(seat_key(seat).to_string(), cards);
        }

        let current_trick = trick_to_export(round.current_trick());
        let completed_tricks = round.trick_history().iter().map(trick_to_export).collect();

        let mut moon_states = BTreeMap::new();
        let mut voids = BTreeMap::new();
        for seat in PlayerPosition::LOOP.iter().copied() {
            moon_states.insert(
                seat_key(seat).to_string(),
                format!("{:?}", tracker.moon_state(seat)),
            );
            let mut suit_voids = [false; 4];
            for (idx, suit) in Suit::ALL.iter().enumerate() {
                suit_voids[idx] = tracker.is_void(seat, *suit);
            }
            voids.insert(seat_key(seat).to_string(), suit_voids);
        }

        let pass_submissions = match round.phase() {
            RoundPhase::Passing(ps) => {
                let mut subs: [Option<[String; 3]>; 4] = array::from_fn(|_| None);
                for seat in PlayerPosition::LOOP.iter().copied() {
                    if let Some(cards) = ps.submissions()[seat.index()] {
                        subs[seat.index()] = Some(cards.map(|c| c.to_string()));
                    }
                }
                Some(subs)
            }
            RoundPhase::Playing => None,
        };

        let resolved_passes = round
            .resolved_passes()
            .map(|passes| array::from_fn(|seat_idx| passes[seat_idx].map(|c| c.to_string())));

        Self {
            version: 2,
            seed,
            seat: format!("{:?}", focus),
            round_number: Some(controller.round_number()),
            starting_player: Some(format!("{:?}", round.starting_player())),
            passing_direction: Some(passing.as_str().to_string()),
            phase: Some(match round.phase() {
                RoundPhase::Playing => "Playing".to_string(),
                RoundPhase::Passing(_) => "Passing".to_string(),
            }),
            hearts_broken: round.hearts_broken(),
            leader: format!("{:?}", round.current_trick().leader()),
            hands,
            current_trick: Some(current_trick),
            completed_tricks,
            scores: Some(controller.standings()),
            penalties: Some(controller.penalties_this_round()),
            next_to_play: Some(format!("{:?}", next_to_play)),
            moon_states: Some(moon_states),
            voids: Some(voids),
            pass_submissions,
            resolved_passes,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn rehydrate(&self) -> Result<EndgameRehydrate, EndgameLoadError> {
        let passing_direction = if let Some(direction) = &self.passing_direction {
            direction
                .parse::<PassingDirection>()
                .map_err(|_| EndgameLoadError::UnknownPassingDirection(direction.clone()))?
        } else {
            PassingDirection::Hold
        };

        let starting_player = if let Some(starting) = &self.starting_player {
            parse_seat(starting)?
        } else {
            parse_seat(&self.leader)?
        };

        if self.hands.is_empty() {
            return Err(EndgameLoadError::MissingField("hands"));
        }

        let mut seen_cards = HashSet::new();
        let mut parsed_cards: [Vec<Card>; 4] = array::from_fn(|_| Vec::new());
        for seat in PlayerPosition::LOOP.iter().copied() {
            let key = seat_key(seat);
            let texts = self
                .hands
                .get(key)
                .ok_or(EndgameLoadError::MissingField("hands"))?;
            if texts.len() > 13 {
                return Err(EndgameLoadError::InvalidTrick("hand exceeds 13 cards"));
            }
            let mut cards = Vec::with_capacity(texts.len());
            for text in texts {
                let card = parse_card(text)?;
                if !seen_cards.insert(card) {
                    return Err(EndgameLoadError::DuplicateCard(card.to_string()));
                }
                cards.push(card);
            }
            parsed_cards[seat.index()] = cards;
        }
        let hands_array: [Hand; 4] = parsed_cards.map(Hand::with_cards);

        let current_trick = if let Some(trick) = &self.current_trick {
            trick_from_export(trick)?
        } else {
            Trick::new(parse_seat(&self.leader)?)
        };
        if self.starting_player.is_some()
            && self.current_trick.is_some()
            && !self.leader.trim().is_empty()
        {
            let top_leader = parse_seat(&self.leader)?;
            if top_leader != current_trick.leader() {
                return Err(EndgameLoadError::InvalidTrick(
                    "top-level leader does not match current_trick.leader",
                ));
            }
        }
        if current_trick.is_complete() {
            return Err(EndgameLoadError::InvalidTrick(
                "current_trick must not have 4 plays",
            ));
        }
        let mut penalty_played = false;
        for play in current_trick.plays() {
            if !seen_cards.insert(play.card) {
                return Err(EndgameLoadError::DuplicateCard(play.card.to_string()));
            }
            if play.card.is_penalty() {
                penalty_played = true;
            }
        }

        let completed_tricks: Vec<Trick> = self
            .completed_tricks
            .iter()
            .map(trick_from_export)
            .collect::<Result<_, _>>()?;
        for trick in &completed_tricks {
            if !trick.is_complete() {
                return Err(EndgameLoadError::InvalidTrick(
                    "completed_tricks entry must have 4 plays",
                ));
            }
            for play in trick.plays() {
                if !seen_cards.insert(play.card) {
                    return Err(EndgameLoadError::DuplicateCard(play.card.to_string()));
                }
                if play.card.is_penalty() {
                    penalty_played = true;
                }
            }
        }

        if !self.hearts_broken && penalty_played {
            return Err(EndgameLoadError::InvalidTrick(
                "hearts_broken is false despite a penalty card already played",
            ));
        }

        let (phase, parsed_resolved_passes) = match self
            .phase
            .as_deref()
            .map(|p| p.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("playing") => {
                let two_clubs = Card::new(Rank::Two, Suit::Clubs);
                if let Some(first_trick) = completed_tricks.first() {
                    let first_play =
                        first_trick
                            .plays()
                            .first()
                            .ok_or(EndgameLoadError::InvalidTrick(
                                "completed_tricks[0] has no plays",
                            ))?;
                    if first_trick.leader() != first_play.position {
                        return Err(EndgameLoadError::InvalidTrick(
                            "completed_tricks[0].leader does not match its first play",
                        ));
                    }
                    if seen_cards.contains(&two_clubs)
                        && (first_play.card != two_clubs
                            || first_play.position != first_trick.leader())
                    {
                        return Err(EndgameLoadError::InvalidTrick(
                            "completed_tricks[0] must be led with 2C by completed_tricks[0].leader",
                        ));
                    }
                    for window in completed_tricks.windows(2) {
                        let prev_winner = window[0].winner().ok_or(
                            EndgameLoadError::InvalidTrick("completed_tricks entry has no winner"),
                        )?;
                        if window[1].leader() != prev_winner {
                            return Err(EndgameLoadError::InvalidTrick(
                                "completed_tricks leader does not match previous trick winner",
                            ));
                        }
                    }
                    let last_winner = completed_tricks.last().and_then(Trick::winner).ok_or(
                        EndgameLoadError::InvalidTrick("completed_tricks entry has no winner"),
                    )?;
                    if current_trick.leader() != last_winner {
                        return Err(EndgameLoadError::InvalidTrick(
                            "current_trick leader does not match last completed trick winner",
                        ));
                    }
                } else if seen_cards.contains(&two_clubs) {
                    let two_clubs_seat = current_trick
                        .plays()
                        .iter()
                        .find(|p| p.card == two_clubs)
                        .map(|p| p.position)
                        .or_else(|| {
                            PlayerPosition::LOOP
                                .iter()
                                .copied()
                                .find(|seat| hands_array[seat.index()].contains(two_clubs))
                        });
                    if let Some(two_seat) = two_clubs_seat {
                        if current_trick.leader() != two_seat {
                            return Err(EndgameLoadError::InvalidTrick(
                                "current_trick leader must match 2C seat when no tricks are completed",
                            ));
                        }
                        if let Some(first_play) = current_trick.plays().first()
                            && first_play.card != two_clubs
                        {
                            return Err(EndgameLoadError::InvalidTrick(
                                "first play of trick 1 must be 2C",
                            ));
                        }
                    }
                }

                let parsed_resolved_passes = if let Some(raw_passes) = &self.resolved_passes {
                    if !passing_direction.requires_selection() {
                        return Err(EndgameLoadError::InvalidPassingState(
                            "resolved_passes cannot be set when passing_direction is Hold",
                        ));
                    }
                    let mut seen_passed = HashSet::new();
                    let mut parsed = [[Card::new(Rank::Two, Suit::Clubs); 3]; 4];
                    for (seat_idx, [c0, c1, c2]) in raw_passes.iter().enumerate() {
                        let cards = [parse_card(c0)?, parse_card(c1)?, parse_card(c2)?];
                        for card in cards {
                            if !seen_passed.insert(card) {
                                return Err(EndgameLoadError::DuplicateCard(card.to_string()));
                            }
                        }
                        parsed[seat_idx] = cards;
                    }
                    let mut post_pass_hands: [HashSet<Card>; 4] =
                        array::from_fn(|idx| hands_array[idx].iter().copied().collect());
                    for trick in &completed_tricks {
                        for play in trick.plays() {
                            post_pass_hands[play.position.index()].insert(play.card);
                        }
                    }
                    for play in current_trick.plays() {
                        post_pass_hands[play.position.index()].insert(play.card);
                    }
                    for seat in PlayerPosition::LOOP {
                        if post_pass_hands[seat.index()].len() != 13 {
                            return Err(EndgameLoadError::InvalidPassingState(
                                "resolved_passes requires complete 13-card post-pass hands for all seats",
                            ));
                        }
                    }
                    for seat in PlayerPosition::LOOP {
                        let target = passing_direction.target(seat);
                        for card in parsed[seat.index()] {
                            if !post_pass_hands[target.index()].contains(&card) {
                                return Err(EndgameLoadError::InvalidPassingState(
                                    "resolved_passes card is not in recipient's post-pass hand",
                                ));
                            }
                        }
                    }
                    Some(parsed)
                } else {
                    None
                };
                (RoundPhase::Playing, parsed_resolved_passes)
            }
            Some("passing") => {
                if self.resolved_passes.is_some() {
                    return Err(EndgameLoadError::InvalidPassingState(
                        "passing phase cannot have resolved_passes",
                    ));
                }
                if !passing_direction.requires_selection() {
                    return Err(EndgameLoadError::UnknownPassingDirection(
                        passing_direction.as_str().to_string(),
                    ));
                }
                if self.hearts_broken {
                    return Err(EndgameLoadError::InvalidPassingState(
                        "passing phase cannot have hearts_broken = true",
                    ));
                }
                if !completed_tricks.is_empty() || !current_trick.plays().is_empty() {
                    return Err(EndgameLoadError::InvalidPassingState(
                        "passing phase cannot contain trick plays",
                    ));
                }
                let mut parsed_subs: [Option<[Card; 3]>; 4] = [None; 4];
                if let Some(subs) = &self.pass_submissions {
                    for (seat_idx, sub) in subs.iter().enumerate() {
                        let submitted_len = if let Some([c0, c1, c2]) = sub {
                            let cards = [parse_card(c0)?, parse_card(c1)?, parse_card(c2)?];
                            for card in cards {
                                if !seen_cards.insert(card) {
                                    return Err(EndgameLoadError::DuplicateCard(card.to_string()));
                                }
                            }
                            parsed_subs[seat_idx] = Some(cards);
                            3
                        } else {
                            0
                        };
                        if hands_array[seat_idx].len() + submitted_len != 13 {
                            return Err(EndgameLoadError::InvalidPassingState(
                                "each seat must have exactly 13 cards across hand and pass_submissions",
                            ));
                        }
                    }
                    (
                        RoundPhase::Passing(PassingState::with_submissions(
                            passing_direction,
                            parsed_subs,
                        )),
                        None,
                    )
                } else {
                    if hands_array.iter().any(|h| h.len() != 13) {
                        return Err(EndgameLoadError::InvalidPassingState(
                            "mid-passing export missing pass_submissions",
                        ));
                    }
                    (
                        RoundPhase::Passing(PassingState::new(passing_direction)),
                        None,
                    )
                }
            }
            Some(_) => {
                return Err(EndgameLoadError::UnknownPhase(
                    self.phase.clone().unwrap_or_default(),
                ));
            }
        };

        let mut round = RoundState::from_hands_with_state(
            hands_array,
            starting_player,
            passing_direction,
            phase,
            current_trick,
            completed_tricks,
            self.hearts_broken,
        );
        round.set_resolved_passes(parsed_resolved_passes);

        let mut scores = ScoreBoard::new();
        if let Some(totals) = self.scores {
            scores.set_totals(totals);
        }

        let mut tracker = UnseenTracker::new();
        GameController::replay_tracker_for_round(&mut tracker, &round, &scores);
        match round.phase() {
            RoundPhase::Passing(ps) => {
                for seat in PlayerPosition::LOOP.iter().copied() {
                    if let Some(cards) = ps.submissions()[seat.index()] {
                        tracker.note_pass_selection(seat, passing_direction.target(seat), cards);
                    }
                }
            }
            RoundPhase::Playing => {
                if let Some(passes) = round.resolved_passes() {
                    for seat in PlayerPosition::LOOP.iter().copied() {
                        tracker.note_pass_selection(
                            seat,
                            passing_direction.target(seat),
                            passes[seat.index()],
                        );
                    }
                }
            }
        }

        if let Some(voids) = &self.voids {
            for seat in PlayerPosition::LOOP.iter().copied() {
                if let Some(flags) = voids.get(seat_key(seat)) {
                    for (idx, flag) in flags.iter().copied().enumerate() {
                        if flag && let Some(suit) = Suit::from_index(idx) {
                            tracker.note_void(seat, suit);
                        }
                    }
                }
            }
        }

        if let Some(moon_states) = &self.moon_states {
            for seat in PlayerPosition::LOOP.iter().copied() {
                if let Some(label) = moon_states.get(seat_key(seat)) {
                    let state = parse_moon_state(label)?;
                    tracker.set_moon_state(seat, state);
                }
            }
        }

        let expected = expected_player(round.current_trick());
        let next_to_play = if let Some(next_seat) = &self.next_to_play {
            let parsed = parse_seat(next_seat)?;
            if matches!(round.phase(), RoundPhase::Playing)
                && round.tricks_completed() < 13
                && parsed != expected
            {
                return Err(EndgameLoadError::TrickOutOfOrder);
            }
            parsed
        } else {
            expected
        };

        Ok(EndgameRehydrate {
            round,
            scores,
            passing_direction,
            tracker,
            next_to_play,
        })
    }
}

fn trick_to_export(trick: &Trick) -> TrickExport {
    TrickExport {
        leader: format!("{:?}", trick.leader()),
        plays: trick
            .plays()
            .iter()
            .map(|Play { position, card }| PlayExport {
                seat: format!("{:?}", position),
                card: card.to_string(),
            })
            .collect(),
        penalties: Some(trick.penalty_total()),
        is_complete: Some(trick.is_complete()),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn trick_from_export(export: &TrickExport) -> Result<Trick, EndgameLoadError> {
    let leader = parse_seat(&export.leader)?;
    let mut trick = Trick::new(leader);
    for play in &export.plays {
        let seat = parse_seat(&play.seat)?;
        let card = parse_card(&play.card)?;
        trick
            .play(seat, card)
            .map_err(|_| EndgameLoadError::TrickOutOfOrder)?;
    }
    Ok(trick)
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_card(text: &str) -> Result<Card, EndgameLoadError> {
    let mut chars = text.chars();
    let Some(suit_char) = chars.next_back() else {
        return Err(EndgameLoadError::UnknownCard(text.to_string()));
    };
    let rank_part = chars.as_str();
    if rank_part.is_empty() {
        return Err(EndgameLoadError::UnknownCard(text.to_string()));
    }
    let suit = match suit_char {
        'C' => Suit::Clubs,
        'D' => Suit::Diamonds,
        'S' => Suit::Spades,
        'H' => Suit::Hearts,
        other => return Err(EndgameLoadError::UnknownSuit(other.to_string())),
    };
    let rank = match rank_part {
        "A" => Rank::Ace,
        "K" => Rank::King,
        "Q" => Rank::Queen,
        "J" => Rank::Jack,
        "10" => Rank::Ten,
        "9" => Rank::Nine,
        "8" => Rank::Eight,
        "7" => Rank::Seven,
        "6" => Rank::Six,
        "5" => Rank::Five,
        "4" => Rank::Four,
        "3" => Rank::Three,
        "2" => Rank::Two,
        other => return Err(EndgameLoadError::UnknownRank(other.to_string())),
    };
    Ok(Card::new(rank, suit))
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_seat(text: &str) -> Result<PlayerPosition, EndgameLoadError> {
    match text.trim().to_ascii_lowercase().as_str() {
        "n" | "north" => Ok(PlayerPosition::North),
        "e" | "east" => Ok(PlayerPosition::East),
        "s" | "south" => Ok(PlayerPosition::South),
        "w" | "west" => Ok(PlayerPosition::West),
        other => Err(EndgameLoadError::UnknownSeat(other.to_string())),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_moon_state(text: &str) -> Result<MoonState, EndgameLoadError> {
    match text.trim().to_ascii_lowercase().as_str() {
        "inactive" => Ok(MoonState::Inactive),
        "considering" => Ok(MoonState::Considering),
        "committed" => Ok(MoonState::Committed),
        other => Err(EndgameLoadError::UnknownMoonState(other.to_string())),
    }
}

fn seat_key(seat: PlayerPosition) -> &'static str {
    match seat {
        PlayerPosition::North => "N",
        PlayerPosition::East => "E",
        PlayerPosition::South => "S",
        PlayerPosition::West => "W",
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn expected_player(trick: &Trick) -> PlayerPosition {
    trick
        .plays()
        .last()
        .map(|Play { position, .. }| position.next())
        .unwrap_or_else(|| trick.leader())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::model::rank::Rank;
    use hearts_core::model::suit::Suit;

    #[test]
    fn test_parsing_helpers() {
        assert!(matches!(parse_card("AS"), Ok(c) if c.rank == Rank::Ace && c.suit == Suit::Spades));
        assert!(
            matches!(parse_card("10H"), Ok(c) if c.rank == Rank::Ten && c.suit == Suit::Hearts)
        );
        assert!(matches!(parse_card("2C"), Ok(c) if c.rank == Rank::Two && c.suit == Suit::Clubs));
        assert!(
            matches!(parse_card("KD"), Ok(c) if c.rank == Rank::King && c.suit == Suit::Diamonds)
        );

        assert!(parse_card("XX").is_err());
        assert!(parse_card("A").is_err());
        assert!(parse_card("11H").is_err());
        assert!(parse_card("Q♠").is_err());
        assert!(parse_card("♠").is_err());
        assert!(parse_card("").is_err());

        assert!(matches!(parse_seat("North"), Ok(PlayerPosition::North)));
        assert!(matches!(parse_seat("w"), Ok(PlayerPosition::West)));
        assert!(parse_seat("invalid").is_err());

        assert!(matches!(
            parse_moon_state("considering"),
            Ok(MoonState::Considering)
        ));
        assert!(parse_moon_state("invalid").is_err());
    }

    #[test]
    fn test_endgame_roundtrip() {
        // Setup a simple game state
        let mut controller = GameController::new_with_seed(Some(12345), PlayerPosition::North);
        // Play one trick to have history
        if controller.in_passing_phase() {
            let pass = controller.simple_pass_for(PlayerPosition::South).unwrap();
            controller.submit_pass(PlayerPosition::South, pass).unwrap();
            controller
                .submit_auto_passes_for_others(PlayerPosition::South)
                .unwrap();
            controller.resolve_passes().unwrap();
        }

        // Capture
        let export = EndgameExport::capture(&controller, PlayerPosition::South, Some(12345));

        // Verify fields
        assert_eq!(export.seat, "South");
        assert!(export.seed == Some(12345));
        assert!(export.hands.contains_key("S"));
        assert!(export.hands.get("S").unwrap().len() >= 13);

        // Roundtrip via JSON
        let json = serde_json::to_string(&export).unwrap();
        let loaded: EndgameExport = serde_json::from_str(&json).unwrap();

        assert_eq!(loaded.seat, export.seat);
        assert_eq!(loaded.hands.len(), 4);

        // Rehydrate
        let rehydrated = loaded.rehydrate().expect("rehydrate success");
        assert_eq!(rehydrated.next_to_play, controller.expected_to_play());
        assert_eq!(
            rehydrated.round.current_trick().leader(),
            controller.trick_leader()
        );
    }

    #[test]
    fn test_endgame_rehydrate_honors_passing_phase() {
        let controller = GameController::new_with_seed(Some(12345), PlayerPosition::North);
        assert!(controller.in_passing_phase());
        let export = EndgameExport::capture(&controller, PlayerPosition::South, Some(12345));
        assert_eq!(export.phase.as_deref(), Some("Passing"));

        let rehydrated = export.rehydrate().expect("rehydrate passing phase");
        assert!(matches!(rehydrated.round.phase(), RoundPhase::Passing(_)));
    }

    #[test]
    fn test_endgame_rehydrate_validation_and_pass_tracker_replay() {
        let mut controller = GameController::new_with_seed(Some(12345), PlayerPosition::North);
        let north_pass = controller.simple_pass_for(PlayerPosition::North).unwrap();
        controller
            .submit_pass(PlayerPosition::North, north_pass)
            .unwrap();
        let passing_export =
            EndgameExport::capture(&controller, PlayerPosition::South, Some(12345));
        let rehydrated_pass = passing_export.rehydrate().expect("rehydrate partial pass");
        let target = rehydrated_pass
            .passing_direction
            .target(PlayerPosition::North);
        assert_eq!(
            rehydrated_pass
                .tracker
                .known_passed_cards_to(PlayerPosition::North, target)
                .len(),
            3
        );

        // Advance to Playing and check validation rejections.
        let south_pass = controller.simple_pass_for(PlayerPosition::South).unwrap();
        controller
            .submit_pass(PlayerPosition::South, south_pass)
            .unwrap();
        controller
            .submit_auto_passes_for_others(PlayerPosition::South)
            .unwrap();
        controller.resolve_passes().unwrap();

        let base = EndgameExport::capture(&controller, PlayerPosition::South, Some(12345));

        // 1. Wrong next_to_play rejected.
        let mut bad_next: EndgameExport =
            serde_json::from_str(&serde_json::to_string(&base).unwrap()).unwrap();
        let wrong_seat = controller.expected_to_play().next();
        bad_next.next_to_play = Some(format!("{wrong_seat:?}"));
        assert!(bad_next.rehydrate().is_err());

        // 2. Hand with >13 cards rejected.
        let mut overfull: EndgameExport =
            serde_json::from_str(&serde_json::to_string(&base).unwrap()).unwrap();
        let extra = overfull.hands.get_mut("E").unwrap().pop().unwrap();
        overfull.hands.get_mut("N").unwrap().push(extra);
        assert!(overfull.rehydrate().is_err());

        // 3. Passing export with hearts_broken = true rejected.
        let mut broken_passing: EndgameExport =
            serde_json::from_str(&serde_json::to_string(&passing_export).unwrap()).unwrap();
        broken_passing.hearts_broken = true;
        assert!(broken_passing.rehydrate().is_err());

        // 4. Passing export where hand + pass_submissions != 13 rejected.
        let mut short_passing: EndgameExport =
            serde_json::from_str(&serde_json::to_string(&passing_export).unwrap()).unwrap();
        short_passing.hands.get_mut("E").unwrap().pop();
        assert!(short_passing.rehydrate().is_err());

        // 5. Top-level leader mismatch or invalid seat rejected when both starting_player
        //    and current_trick are present, while empty leader is permitted.
        let mut bad_top_leader: EndgameExport =
            serde_json::from_str(&serde_json::to_string(&base).unwrap()).unwrap();
        let mismatched = controller.trick_leader().next();
        bad_top_leader.leader = format!("{mismatched:?}");
        assert!(bad_top_leader.rehydrate().is_err());

        let mut garbage_top_leader: EndgameExport =
            serde_json::from_str(&serde_json::to_string(&base).unwrap()).unwrap();
        garbage_top_leader.leader = "not-a-seat".to_string();
        assert!(garbage_top_leader.rehydrate().is_err());

        let mut empty_top_leader: EndgameExport =
            serde_json::from_str(&serde_json::to_string(&base).unwrap()).unwrap();
        empty_top_leader.leader = String::new();
        assert!(empty_top_leader.rehydrate().is_ok());
    }

    #[test]
    fn test_endgame_rehydrate_rejects_bad_leader_chaining() {
        let mut controller = GameController::new_with_seed_and_direction(
            Some(24680),
            PlayerPosition::North,
            PassingDirection::Hold,
        );

        // Case 1: Before any completed tricks, current_trick.leader must match the 2C seat.
        let trick0_export = EndgameExport::capture(&controller, PlayerPosition::North, Some(24680));
        assert!(trick0_export.rehydrate().is_ok());
        let mut bad_trick0_leader: EndgameExport =
            serde_json::from_str(&serde_json::to_string(&trick0_export).unwrap()).unwrap();
        let wrong_initial_leader = controller.trick_leader().next();
        bad_trick0_leader.leader = format!("{wrong_initial_leader:?}");
        bad_trick0_leader.current_trick.as_mut().unwrap().leader =
            format!("{wrong_initial_leader:?}");
        bad_trick0_leader.next_to_play = Some(format!("{wrong_initial_leader:?}"));
        assert!(
            matches!(
                bad_trick0_leader.rehydrate(),
                Err(EndgameLoadError::InvalidTrick(_))
            ),
            "current_trick.leader != 2C seat must be rejected when no tricks are completed"
        );

        // Play 2 full tricks + 0 plays into trick 3 so we have completed_tricks[0], completed_tricks[1],
        // and an empty current_trick.
        for _ in 0..8 {
            let seat = controller.expected_to_play();
            let card = controller.legal_moves(seat)[0];
            controller.play(seat, card).unwrap();
        }
        let mid_export = EndgameExport::capture(&controller, PlayerPosition::North, Some(24680));
        assert_eq!(mid_export.completed_tricks.len(), 2);
        assert!(mid_export.rehydrate().is_ok());

        // Case 2: current_trick.leader != last_completed.winner rejected.
        let mut bad_current_leader: EndgameExport =
            serde_json::from_str(&serde_json::to_string(&mid_export).unwrap()).unwrap();
        let wrong_cur = controller.trick_leader().next();
        bad_current_leader.leader = format!("{wrong_cur:?}");
        bad_current_leader.current_trick.as_mut().unwrap().leader = format!("{wrong_cur:?}");
        bad_current_leader.next_to_play = Some(format!("{wrong_cur:?}"));
        assert!(
            matches!(
                bad_current_leader.rehydrate(),
                Err(EndgameLoadError::InvalidTrick(_))
            ),
            "current_trick.leader != completed_tricks.last().winner() must be rejected"
        );

        // Case 3: completed_tricks[1].leader != completed_tricks[0].winner rejected.
        let mut bad_chain: EndgameExport =
            serde_json::from_str(&serde_json::to_string(&mid_export).unwrap()).unwrap();
        let trick1 = &mut bad_chain.completed_tricks[1];
        trick1.plays.rotate_left(1);
        trick1.leader = trick1.plays[0].seat.clone();
        // Update current_trick leader to match the rotated trick1 winner so only trick0->trick1 fails.
        let rotated_t1 = trick_from_export(trick1).unwrap();
        let rotated_winner = rotated_t1.winner().unwrap();
        bad_chain.leader = format!("{rotated_winner:?}");
        bad_chain.current_trick.as_mut().unwrap().leader = format!("{rotated_winner:?}");
        bad_chain.next_to_play = Some(format!("{rotated_winner:?}"));
        assert!(
            matches!(
                bad_chain.rehydrate(),
                Err(EndgameLoadError::InvalidTrick(_))
            ),
            "completed_tricks[1].leader != completed_tricks[0].winner() must be rejected"
        );

        // Case 4: completed_tricks[0] not led by 2C seat rejected.
        let mut bad_first_trick: EndgameExport =
            serde_json::from_str(&serde_json::to_string(&mid_export).unwrap()).unwrap();
        let trick0 = &mut bad_first_trick.completed_tricks[0];
        trick0.plays.rotate_left(1);
        trick0.leader = trick0.plays[0].seat.clone();
        assert!(
            matches!(
                bad_first_trick.rehydrate(),
                Err(EndgameLoadError::InvalidTrick(_))
            ),
            "completed_tricks[0] with 2C played out of lead seat must be rejected"
        );
    }

    #[test]
    fn test_endgame_rehydrate_world_sampler_post_pass_parity() {
        use rand::SeedableRng;
        use rand::rngs::SmallRng;

        for (dir, seed) in [
            (PassingDirection::Left, 8801_u64),
            (PassingDirection::Right, 8802_u64),
            (PassingDirection::Across, 8803_u64),
        ] {
            let mut controller =
                GameController::new_with_seed_and_direction(Some(seed), PlayerPosition::North, dir);
            for seat in PlayerPosition::LOOP {
                let pass = controller.simple_pass_for(seat).unwrap();
                controller.submit_pass(seat, pass).unwrap();
            }
            controller.resolve_passes().unwrap();
            // Play 3 full tricks + 1 play mid-trick so some passed cards are already played.
            for _ in 0..13 {
                let seat = controller.expected_to_play();
                let card = controller.legal_moves(seat)[0];
                controller.play(seat, card).unwrap();
            }

            let export = EndgameExport::capture(&controller, PlayerPosition::North, Some(seed));
            assert!(export.resolved_passes.is_some());
            let json = serde_json::to_string(&export).unwrap();
            let loaded: EndgameExport = serde_json::from_str(&json).unwrap();
            let rehydrated = loaded.rehydrate().expect("rehydrate with resolved_passes");

            for observer in PlayerPosition::LOOP {
                let live_ctx = controller.bot_context(observer);
                let mut live_sampler = live_ctx.tracker.world_sampler(observer, live_ctx.round);
                let mut reh_sampler = rehydrated
                    .tracker
                    .world_sampler(observer, &rehydrated.round);
                for seat in PlayerPosition::LOOP {
                    for suit in Suit::ALL {
                        for rank in Rank::ORDERED {
                            let card = Card::new(rank, suit);
                            assert_eq!(
                                live_sampler.precomputed_weight(seat, card).to_bits(),
                                reh_sampler.precomputed_weight(seat, card).to_bits(),
                                "WorldSampler precomputed_weight mismatch dir={dir:?} obs={observer:?} seat={seat:?} card={card}"
                            );
                        }
                    }
                }
                let mut rng_live = SmallRng::seed_from_u64(0xCAFE_BABE ^ seed);
                let mut rng_reh = SmallRng::seed_from_u64(0xCAFE_BABE ^ seed);
                for sample_idx in 0..8 {
                    assert_eq!(
                        live_sampler.sample_masks(&mut rng_live),
                        reh_sampler.sample_masks(&mut rng_reh),
                        "WorldSampler sample_masks mismatch dir={dir:?} obs={observer:?} sample={sample_idx}"
                    );
                }
            }
        }
    }
}
