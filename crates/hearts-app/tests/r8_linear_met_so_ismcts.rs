use hearts_app::bot::search_deep::{choose_pass_pimc_scored, match_win_prob};
use hearts_app::bot::{BotContext, BotDifficulty, DecisionLimit, PlayPlannerHard, UnseenTracker};
use hearts_core::model::card::Card;
use hearts_core::model::deck::Deck;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::{RoundPhase, RoundState};
use hearts_core::model::score::ScoreBoard;
use hearts_core::model::suit::Suit;
use hearts_core::model::trick::Trick;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};
use web_time::{Duration, Instant};

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[test]
fn r8_met_opp_min_74_sum_to_one_and_monotonicity() {
    let tie_boards: [[u32; 4]; 8] = [
        [99, 77, 77, 99],
        [77, 77, 77, 99],
        [98, 98, 99, 99],
        [95, 74, 74, 99],
        [99, 76, 76, 85],
        [92, 87, 87, 99],
        [80, 96, 96, 98],
        [74, 74, 99, 99],
    ];
    for &board in &tie_boards {
        let sum: f32 = (0..4u8).map(|s| match_win_prob(board, s)).sum();
        assert!(
            (sum - 1.0).abs() < 1e-4,
            "match_win_prob sum-to-1 violated on {board:?}: sum={sum}"
        );
        for seat in 0..4u8 {
            let mut prev = 1.0f32;
            for v in 0..=105u32 {
                let mut sc = board;
                sc[seat as usize] = v;
                let p = match_win_prob(sc, seat);
                assert!(
                    p <= prev + 1e-5,
                    "MET monotonicity violated on {board:?} seat={seat} v={v}: p={p} > prev={prev}"
                );
                prev = p;
            }
        }
    }
}

#[test]
fn r8_so_ismcts_search_non_cheating_determinism_and_cancel() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let prev_det = std::env::var_os("MDH_HARD_DETERMINISTIC");
    unsafe {
        std::env::set_var("MDH_HARD_DETERMINISTIC", "1");
    }

    // Play 3 tricks forward on a real deal so North has 10 cards (midgame SO-ISMCTS territory).
    let deck = Deck::shuffled_with_seed(19_050);
    let mut round_a = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    for _ in 0..12 {
        let to_play = round_a
            .current_trick()
            .plays()
            .last()
            .map(|p| p.position.next())
            .unwrap_or_else(|| round_a.current_trick().leader());
        let legal = round_a.legal_cards(to_play);
        round_a.play_card(to_play, legal[0]).unwrap();
    }
    let seat = round_a.current_trick().leader();
    let legal = round_a.legal_cards(seat);
    assert!(legal.len() >= 2);

    // Build twin round with completely rotated hidden opponent cards but identical public state
    let opps: Vec<PlayerPosition> = PlayerPosition::LOOP
        .iter()
        .copied()
        .filter(|&s| s != seat)
        .collect();
    let mut opp_cards = Vec::new();
    let mut opp_lens = [0usize; 3];
    for (i, &opp) in opps.iter().enumerate() {
        let c = round_a.hand(opp).cards();
        opp_lens[i] = c.len();
        opp_cards.extend_from_slice(c);
    }
    let rot = opp_cards.len() / 2;
    opp_cards.rotate_left(rot);
    let mut twin_hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    twin_hands[seat.index()] = round_a.hand(seat).clone();
    let mut cursor = 0;
    for (i, &opp) in opps.iter().enumerate() {
        twin_hands[opp.index()] =
            Hand::with_cards(opp_cards[cursor..cursor + opp_lens[i]].to_vec());
        cursor += opp_lens[i];
    }
    let round_b = RoundState::from_hands_with_state(
        twin_hands,
        round_a.starting_player(),
        round_a.passing_direction(),
        RoundPhase::Playing,
        round_a.current_trick().clone(),
        round_a.trick_history().to_vec(),
        round_a.hearts_broken(),
    );

    let mut tracker_a = UnseenTracker::new();
    tracker_a.reset_for_round(&round_a);
    let mut tracker_b = UnseenTracker::new();
    tracker_b.reset_for_round(&round_b);
    let mut scores = ScoreBoard::new();
    scores.set_totals([25, 35, 45, 55]);

    let ctx_a = BotContext::new(
        seat,
        &round_a,
        scores,
        PassingDirection::Hold,
        &tracker_a,
        BotDifficulty::SearchLookahead,
    );
    let ctx_b = BotContext::new(
        seat,
        &round_b,
        scores,
        PassingDirection::Hold,
        &tracker_b,
        BotDifficulty::SearchLookahead,
    );

    let cand_a = PlayPlannerHard::explain_candidates(&legal, &ctx_a);
    let cand_b = PlayPlannerHard::explain_candidates(&legal, &ctx_b);
    assert_eq!(
        cand_a, cand_b,
        "SO-ISMCTS Search must be 100% deterministic and invariant to hidden opponent cards"
    );

    // Cancel flag must stop immediately
    let cancel = AtomicBool::new(true);
    let limit = DecisionLimit {
        deadline: None,
        cancel: Some(&cancel),
    };
    assert!(PlayPlannerHard::choose_with_limit(&legal, &ctx_a, Some(&limit)).is_none());

    if let Some(prev) = prev_det {
        unsafe {
            std::env::set_var("MDH_HARD_DETERMINISTIC", prev);
        }
    } else {
        unsafe {
            std::env::remove_var("MDH_HARD_DETERMINISTIC");
        }
    }
}

#[test]
fn r8_pass_pimc_moon_gift_hazard_avoids_handing_three_high_hearts() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let prev_det = std::env::var_os("MDH_HARD_DETERMINISTIC");
    unsafe {
        std::env::set_var("MDH_HARD_DETERMINISTIC", "1");
    }

    // North holds A♥, K♥, Q♥ + 3 low hearts + K♣, Q♣, 4♣ + K♦, 5♦, 2♠, 3♠.
    // Compare passing the moon-gift triple {A♥, K♥, Q♥} vs the safer mixed triple {A♥, K♣, K♦}
    // at equal PassPlanner score: Pass PIMC's explicit moon-gift hazard adjustment must avoid
    // handing 3 top hearts to one opponent on Round 1!
    let north_cards = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Two, Suit::Hearts),
        Card::new(Rank::Three, Suit::Hearts),
        Card::new(Rank::Four, Suit::Hearts),
        Card::new(Rank::King, Suit::Clubs),
        Card::new(Rank::Queen, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Five, Suit::Diamonds),
        Card::new(Rank::Two, Suit::Spades),
        Card::new(Rank::Three, Suit::Spades),
    ];
    let deck = Deck::shuffled_with_seed(19_050);
    let mut rest: Vec<Card> = deck
        .cards()
        .iter()
        .copied()
        .filter(|c| !north_cards.contains(c))
        .collect();
    let hands = [
        Hand::with_cards(north_cards),
        Hand::with_cards(rest.drain(0..13).collect()),
        Hand::with_cards(rest.drain(0..13).collect()),
        Hand::with_cards(rest),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::North,
        PassingDirection::Left,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::North),
        vec![],
        false,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let ctx = BotContext::new(
        PlayerPosition::North,
        &round,
        ScoreBoard::new(),
        PassingDirection::Left,
        &tracker,
        BotDifficulty::SearchLookahead,
    );

    let moon_gift = [
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
    ];
    let safer_pass = [
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Clubs),
        Card::new(Rank::King, Suit::Diamonds),
    ];
    let picked =
        choose_pass_pimc_scored(&ctx, &[(moon_gift, 0), (safer_pass, 0)], None).expect("pass pimc");

    if let Some(prev) = prev_det {
        unsafe {
            std::env::set_var("MDH_HARD_DETERMINISTIC", prev);
        }
    } else {
        unsafe {
            std::env::remove_var("MDH_HARD_DETERMINISTIC");
        }
    }

    assert_eq!(
        picked, safer_pass,
        "Pass PIMC moon-gift hazard must avoid handing A♥+K♥+Q♥ to one opponent"
    );
}

#[test]
fn r8_linearized_match_endgame_solves_within_live_cap() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let prev_det = std::env::var_os("MDH_HARD_DETERMINISTIC");
    unsafe {
        std::env::remove_var("MDH_HARD_DETERMINISTIC");
    }

    // Play 8 tricks forward on a real deal -> 5-card endgame on a non-bust match round.
    let deck = Deck::shuffled_with_seed(20_002);
    let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    for _ in 0..32 {
        let to_play = round
            .current_trick()
            .plays()
            .last()
            .map(|p| p.position.next())
            .unwrap_or_else(|| round.current_trick().leader());
        let legal = round.legal_cards(to_play);
        round.play_card(to_play, legal[0]).unwrap();
    }
    let seat = round.current_trick().leader();
    let legal = round.legal_cards(seat);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let mut scores = ScoreBoard::new();
    scores.set_totals([20, 35, 50, 40]); // non-bust match round!

    // Warm up the one-time MET OnceLock before starting the debug-mode wall-clock timer
    let _ = match_win_prob([20, 35, 50, 40], 0);

    let ctx = BotContext::new(
        seat,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::FutureHard,
    );
    let limit = DecisionLimit {
        deadline: Some(Instant::now() + Duration::from_millis(1_000)),
        cancel: None,
    };
    let chosen = PlayPlannerHard::choose_with_limit(&legal, &ctx, Some(&limit));

    if let Some(prev) = prev_det {
        unsafe {
            std::env::set_var("MDH_HARD_DETERMINISTIC", prev);
        }
    } else {
        unsafe {
            std::env::remove_var("MDH_HARD_DETERMINISTIC");
        }
    }

    assert!(
        chosen.is_some_and(|c| legal.contains(&c)),
        "5-card non-bust match-round endgame must choose a legal card cleanly under LIVE cap"
    );
}
