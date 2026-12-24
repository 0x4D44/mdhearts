use hearts_app::bot::search::last_stats;
use hearts_app::bot::search_deep::{choose_pass_pimc_scored, match_win_prob};
use hearts_app::bot::{BotContext, BotDifficulty, PlayPlannerHard, UnseenTracker};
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
use std::sync::{Mutex, OnceLock};

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[test]
fn r7_met_step5_resolution_realistic_overtime_and_offgrid_monotonicity() {
    // 1. Realistic overtime tie equity: `[90, 90, 92, 105]` — seat 2 (only 2 pts behind the two
    //    tied leaders at 90) MUST receive substantial positive overtime equity (not 0.0!).
    let ot = [90, 90, 92, 105];
    let p0 = match_win_prob(ot, 0);
    let p1 = match_win_prob(ot, 1);
    let p2 = match_win_prob(ot, 2);
    let p3 = match_win_prob(ot, 3);
    assert!((p0 - p1).abs() < 1e-6, "tied leaders must be symmetric");
    assert!(
        p2 > 0.14 && p2 < 0.30,
        "2-pt trailing 3rd seat in overtime expected ~0.20, got {p2}"
    );
    assert!(
        p0 > p2 && p2 > p3 && p3 >= 0.004,
        "expected p0 ({p0}) > p2 ({p2}) > p3 ({p3}) >= 0.004"
    );
    assert!(
        (p0 + p1 + p2 + p3 - 1.0).abs() < 1e-5,
        "overtime win probs must sum to 1.0, got {}",
        p0 + p1 + p2 + p3
    );

    // 2. Step-5 sharpness near bust cliffs (85..99): non-linear curvature between 90, 95, 99
    //    (old 11^4 step-10 table was strictly linear across 90..=99!).
    let q90 = match_win_prob([60, 80, 90, 75], 0);
    let q95 = match_win_prob([60, 80, 95, 75], 0);
    let q99 = match_win_prob([60, 80, 99, 75], 0);
    assert!(q90 < q95 && q95 < q99, "expected q90 < q95 < q99");
    let linear_mid = q90 + (q99 - q90) * (5.0 / 9.0);
    assert!(
        (q95 - linear_mid).abs() > 0.002,
        "step-5 MET must resolve real non-linear curvature at 95 (q95={q95}, lin={linear_mid})"
    );

    // 3. Exhaustive strict monotonicity across `0..=105` including adversarial off-grid
    //    opponent-tie scoreboards (e.g., [v, 96, 96, 98], [v, 87, 87, 99], [v, 76, 76, 85]).
    let adversarial_boards: [[u32; 4]; 10] = [
        [90, 96, 96, 98],
        [80, 87, 87, 99],
        [70, 76, 76, 85],
        [92, 90, 90, 105],
        [85, 97, 97, 97],
        [50, 74, 74, 98],
        [95, 95, 98, 99],
        [91, 91, 93, 99],
        [102, 102, 108, 110],
        [60, 88, 92, 75],
    ];
    for &base in &adversarial_boards {
        for seat in 0..4u8 {
            let mut prev = 1.0f32;
            for v in 0..=105u32 {
                let mut sc = base;
                sc[seat as usize] = v;
                let p = match_win_prob(sc, seat);
                assert!(
                    p <= prev + 1e-5,
                    "MET monotonicity violation! base={base:?} seat={seat} v={v} p={p} > prev={prev}"
                );
                prev = p;
            }
        }
    }
}

#[test]
fn r7_pass_pimc_safe_pass_beats_broken_moon_pass_even_when_trailing() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let prev_det = std::env::var_os("MDH_HARD_DETERMINISTIC");
    unsafe {
        std::env::set_var("MDH_HARD_DETERMINISTIC", "1");
    }

    // Construct a trap hand while trailing (`[55, 30, 35, 40]`) with Q♠ (1 guard 4♠) + A♥, K♥,
    // Q♥, 2♥, 3♥ and low minors (0 side-suit aces/kings -> impossible to shoot!).
    // Passing `Q♠, A♥, K♥` (Safe pass) sheds the unguarded Q♠ and top hearts cleanly, whereas
    // passing 3 low cards (`2♣, 3♦, 4♠`) strands bare Q♠ + A♥/K♥/Q♥ with zero side control.
    // Under the old fixed pre-pass `mctx.self_moon_seat` bug, `safe_pass` was forced into
    // `we_shooting = true` suicide; now `safe_pass` rolls out as Safe and wins decisively!
    let north_cards = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Two, Suit::Hearts),
        Card::new(Rank::Three, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Four, Suit::Spades),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
        Card::new(Rank::Eight, Suit::Clubs),
        Card::new(Rank::Three, Suit::Diamonds),
        Card::new(Rank::Six, Suit::Diamonds),
        Card::new(Rank::Nine, Suit::Diamonds),
    ];
    let deck = Deck::shuffled_with_seed(777_001);
    let mut rest: Vec<Card> = deck
        .cards()
        .iter()
        .copied()
        .filter(|c| !north_cards.contains(c))
        .collect();
    assert_eq!(rest.len(), 39);
    let hands = [
        Hand::with_cards(north_cards.clone()),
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
    let mut scores = ScoreBoard::new();
    scores.set_totals([55, 30, 35, 40]);

    let ctx = BotContext::new(
        PlayerPosition::North,
        &round,
        scores,
        PassingDirection::Left,
        &tracker,
        BotDifficulty::SearchLookahead,
    );

    let safe_pass = [
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
    ];
    let broken_moon_pass = [
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Diamonds),
        Card::new(Rank::Four, Suit::Spades),
    ];
    // Give equal planner scores so PIMC rollout utility decides cleanly!
    let cands = [(broken_moon_pass, 0), (safe_pass, 0)];
    let picked = choose_pass_pimc_scored(&ctx, &cands, None).expect("pass pimc");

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
        picked, safe_pass,
        "Pass PIMC must roll out safe_pass as Safe (not forced into we_shooting suicide!) and prefer it over broken_moon_pass"
    );
}

#[test]
fn r7_moon_defense_7card_prior_guard_and_stats_effective_cap_ms() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let prev_det = std::env::var_os("MDH_HARD_DETERMINISTIC");
    let prev_cap = std::env::var_os("MDH_SEARCH_TIME_MS");
    unsafe {
        std::env::set_var("MDH_HARD_DETERMINISTIC", "1");
        std::env::set_var("MDH_SEARCH_TIME_MS", "200");
    }

    // 7-card midgame position where East is an active moon threat (sole taker at 14 pts from
    // Q♠ + 1♥) and currently winning a Club trick with A♣. North is void in Clubs and holds
    // {A♥, K♥, 2♦, 3♦, 4♦, 5♦, 6♦}. North MUST NOT dump A♥/K♥ onto East!
    let prev_t1 = {
        let mut t = Trick::new(PlayerPosition::East);
        t.play(PlayerPosition::East, Card::new(Rank::Ace, Suit::Spades))
            .unwrap();
        t.play(PlayerPosition::South, Card::new(Rank::Queen, Suit::Spades))
            .unwrap();
        t.play(PlayerPosition::West, Card::new(Rank::Two, Suit::Spades))
            .unwrap();
        t.play(PlayerPosition::North, Card::new(Rank::Three, Suit::Spades))
            .unwrap();
        t
    };
    let prev_t2 = {
        let mut t = Trick::new(PlayerPosition::East);
        t.play(PlayerPosition::East, Card::new(Rank::Queen, Suit::Hearts))
            .unwrap();
        t.play(PlayerPosition::South, Card::new(Rank::Two, Suit::Clubs))
            .unwrap();
        t.play(PlayerPosition::West, Card::new(Rank::Three, Suit::Clubs))
            .unwrap();
        t.play(PlayerPosition::North, Card::new(Rank::Four, Suit::Clubs))
            .unwrap();
        t
    };
    let mut curr = Trick::new(PlayerPosition::East);
    curr.play(PlayerPosition::East, Card::new(Rank::Ace, Suit::Clubs))
        .unwrap();
    curr.play(PlayerPosition::South, Card::new(Rank::Five, Suit::Clubs))
        .unwrap();
    curr.play(PlayerPosition::West, Card::new(Rank::Six, Suit::Clubs))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Queen, Suit::Clubs),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Nine, Suit::Clubs),
            Card::new(Rank::Ten, Suit::Clubs),
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Ten, Suit::Diamonds),
        ]),
    ];

    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::East,
        PassingDirection::Hold,
        RoundPhase::Playing,
        curr,
        vec![prev_t1, prev_t2],
        true,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let mut scores = ScoreBoard::new();
    scores.set_totals([35, 40, 50, 55]);

    let ctx = BotContext::new(
        PlayerPosition::North,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let legal = round.legal_cards(PlayerPosition::North);
    let picked = PlayPlannerHard::choose(&legal, &ctx).expect("choose succeeds");
    let st = last_stats().expect("stats recorded");

    if let Some(prev) = prev_det {
        unsafe {
            std::env::set_var("MDH_HARD_DETERMINISTIC", prev);
        }
    } else {
        unsafe {
            std::env::remove_var("MDH_HARD_DETERMINISTIC");
        }
    }
    if let Some(prev) = prev_cap {
        unsafe {
            std::env::set_var("MDH_SEARCH_TIME_MS", prev);
        }
    } else {
        unsafe {
            std::env::remove_var("MDH_SEARCH_TIME_MS");
        }
    }

    assert_ne!(
        picked.suit,
        Suit::Hearts,
        "at 7 cards with active moon threat East winning A♣, Search must NOT feed hearts (picked {picked})"
    );
    assert!(st.utilization <= 100);
}
