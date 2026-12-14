use hearts_app::bot::{BotContext, BotDifficulty, PlayPlanner, UnseenTracker};
use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::{RoundPhase, RoundState};
use hearts_core::model::score::ScoreBoard;
use hearts_core::model::suit::Suit;

fn build_round(
    starting: PlayerPosition,
    hands_vec: [Vec<Card>; 4],
    plays: &[(PlayerPosition, Card)],
    hearts_broken: bool,
) -> RoundState {
    let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    for (idx, cards) in hands_vec.into_iter().enumerate() {
        hands[idx] = Hand::with_cards(cards);
    }
    // seed with a complete trick to avoid first-trick constraints
    let mut seed_trick = hearts_core::model::trick::Trick::new(starting);
    let mut seat_iter = starting;
    let seed_cards = [
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
    ];
    for card in seed_cards {
        seed_trick.play(seat_iter, card).unwrap();
        seat_iter = seat_iter.next();
    }
    let mut current_trick = hearts_core::model::trick::Trick::new(starting);
    for &(seat, card) in plays {
        current_trick.play(seat, card).unwrap();
    }
    RoundState::from_hands_with_state(
        hands,
        starting,
        PassingDirection::Hold,
        RoundPhase::Playing,
        current_trick,
        vec![seed_trick],
        hearts_broken,
    )
}

fn build_scores(values: [u32; 4]) -> ScoreBoard {
    let mut scores = ScoreBoard::new();
    for (idx, value) in values.iter().enumerate() {
        if let Some(pos) = PlayerPosition::from_index(idx) {
            scores.set_score(pos, *value);
        }
    }
    scores
}

#[test]
fn avoid_feeding_nonleader_when_penalties_on_table() {
    // Updated: previously asserted holding Q♠ on a 2-card hand instead of sloughing it
    // off-suit onto East (and inverted leader semantics calling West=80 "leader").
    // Correct Hearts strategy:
    // 1. In normal play (no moon threat), sloughing Q♠ off-suit beats holding Q♠.
    // 2. When East IS an active moon threat (sole holder of >= 8 penalty points),
    //    we MUST refuse to feed Q♠ to East and play 5♣ instead!
    let starting = PlayerPosition::East;
    let our_seat = PlayerPosition::South;
    let hands = [
        vec![Card::new(Rank::Two, Suit::Clubs)],
        vec![Card::new(Rank::Ten, Suit::Hearts)],
        vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Five, Suit::Clubs),
        ],
        vec![Card::new(Rank::Ace, Suit::Clubs)],
    ];
    let round = build_round(
        starting,
        hands.clone(),
        &[(PlayerPosition::East, Card::new(Rank::Ten, Suit::Hearts))],
        true,
    );
    let scores = build_scores([40, 60, 45, 80]);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let ctx = BotContext::new(
        our_seat,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    let legal = round.legal_cards(our_seat);
    assert!(legal.contains(&Card::new(Rank::Queen, Suit::Spades)));
    assert!(legal.contains(&Card::new(Rank::Five, Suit::Clubs)));

    // Case 1: Normal play -> slough Q♠ off-suit!
    assert_eq!(
        PlayPlanner::choose(&legal, &ctx),
        Some(Card::new(Rank::Queen, Suit::Spades))
    );

    // Case 2: East is actively shooting the moon (Committed / sole penalty taker) -> do NOT feed Q♠!
    tracker.set_moon_state(PlayerPosition::East, hearts_app::bot::MoonState::Committed);
    let ctx_moon = BotContext::new(
        our_seat,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        PlayPlanner::choose(&legal, &ctx_moon),
        Some(Card::new(Rank::Five, Suit::Clubs)),
        "Must NOT feed Q♠ to a moon-threatening opponent"
    );
}
