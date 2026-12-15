use hearts_app::bot::search::last_stats;
use hearts_app::bot::search_deep::{choose_pass_pimc, choose_pass_pimc_scored};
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

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct EnvGuard {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, val: &str) -> Self {
        let prev = std::env::var_os(key);
        unsafe {
            std::env::set_var(key, val);
        }
        Self { key, prev }
    }

    fn remove(key: &'static str) -> Self {
        let prev = std::env::var_os(key);
        unsafe {
            std::env::remove_var(key);
        }
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        if let Some(ref prev) = self.prev {
            unsafe {
                std::env::set_var(self.key, prev);
            }
        } else {
            unsafe {
                std::env::remove_var(self.key);
            }
        }
    }
}

fn completed_trick(leader: PlayerPosition, cards: [Card; 4]) -> Trick {
    let mut t = Trick::new(leader);
    let mut seat = leader;
    for c in cards {
        t.play(seat, c).unwrap();
        seat = seat.next();
    }
    t
}

fn make_round(
    leader: PlayerPosition,
    hands_vec: [Vec<Card>; 4],
    trick_history: Vec<Trick>,
    current_trick: Trick,
    hearts_broken: bool,
) -> RoundState {
    let hands = [
        Hand::with_cards(hands_vec[0].clone()),
        Hand::with_cards(hands_vec[1].clone()),
        Hand::with_cards(hands_vec[2].clone()),
        Hand::with_cards(hands_vec[3].clone()),
    ];
    RoundState::from_hands_with_state(
        hands,
        leader,
        PassingDirection::Hold,
        RoundPhase::Playing,
        current_trick,
        trick_history,
        hearts_broken,
    )
}

fn build_twin_rounds(seed: u64, tricks_played: usize) -> (PlayerPosition, RoundState, RoundState) {
    let deck = Deck::shuffled_with_seed(seed);
    let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    for _ in 0..(tricks_played * 4) {
        let to_play = round
            .current_trick()
            .plays()
            .last()
            .map(|p| p.position.next())
            .unwrap_or_else(|| round.current_trick().leader());
        let legal = round.legal_cards(to_play);
        if legal.is_empty() {
            break;
        }
        round.play_card(to_play, legal[0]).unwrap();
    }
    let seat = round.current_trick().leader();

    let opps: Vec<PlayerPosition> = PlayerPosition::LOOP
        .iter()
        .copied()
        .filter(|&s| s != seat)
        .collect();
    let mut opp_cards = Vec::new();
    let mut opp_lens = [0usize; 3];
    for (i, &opp) in opps.iter().enumerate() {
        let cards = round.hand(opp).cards();
        opp_lens[i] = cards.len();
        opp_cards.extend_from_slice(cards);
    }
    let rot = (opp_cards.len() / 2).max(1);
    opp_cards.rotate_left(rot);

    let mut twin_hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    twin_hands[seat.index()] = round.hand(seat).clone();
    let mut cursor = 0usize;
    for (i, &opp) in opps.iter().enumerate() {
        let len = opp_lens[i];
        twin_hands[opp.index()] = Hand::with_cards(opp_cards[cursor..cursor + len].to_vec());
        cursor += len;
    }

    let twin = RoundState::from_hands_with_state(
        twin_hands,
        round.starting_player(),
        round.passing_direction(),
        RoundPhase::Playing,
        round.current_trick().clone(),
        round.trick_history().to_vec(),
        round.hearts_broken(),
    );
    (seat, round, twin)
}

#[test]
fn tactical_arm_stage2_is_deterministic_and_non_cheating_across_midgame_and_six_card() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvGuard::set("MDH_HARD_DETERMINISTIC", "1");
    let _eg = EnvGuard::remove("MDH_ENDGAME_MAX_CARDS");
    let _bs = EnvGuard::remove("MDH_SEARCH_BELIEF_SAMPLES");

    let scores = ScoreBoard::new();
    for (tricks_played, label) in [(3usize, "midgame 10-card"), (7usize, "6-card")] {
        let (seat, round_a, round_b) = build_twin_rounds(5021, tricks_played);
        let mut tracker_a = UnseenTracker::new();
        tracker_a.reset_for_round(&round_a);
        let mut tracker_b = UnseenTracker::new();
        tracker_b.reset_for_round(&round_b);
        let legal = round_a.legal_cards(seat);
        assert!(legal.len() >= 2, "expected >= 2 legal moves in {label}");

        for diff in [BotDifficulty::FutureHard, BotDifficulty::SearchLookahead] {
            let ctx_a = BotContext::new(
                seat,
                &round_a,
                scores,
                PassingDirection::Hold,
                &tracker_a,
                diff,
            );
            let ctx_b = BotContext::new(
                seat,
                &round_b,
                scores,
                PassingDirection::Hold,
                &tracker_b,
                diff,
            );
            let exp_a1 = PlayPlannerHard::explain_candidates(&legal, &ctx_a);
            let exp_a2 = PlayPlannerHard::explain_candidates(&legal, &ctx_a);
            let exp_b = PlayPlannerHard::explain_candidates(&legal, &ctx_b);
            assert_eq!(exp_a1, exp_a2, "{diff:?} in {label} must be deterministic");
            assert_eq!(
                exp_a1, exp_b,
                "{diff:?} in {label} must be invariant to hidden opponent hands"
            );
        }
    }
}

#[test]
fn six_card_maxn_gating_routes_general_hands_to_pimc_and_decisive_hands_to_endgame() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvGuard::set("MDH_HARD_DETERMINISTIC", "1");
    let _eg = EnvGuard::remove("MDH_ENDGAME_MAX_CARDS");
    let _bs = EnvGuard::remove("MDH_SEARCH_BELIEF_SAMPLES");

    // 1. General 6-card hand: 2 seats already took penalties (moon dead) and > 8 pts remain
    //    -> SearchLookahead routes to PIMC (`endgame_dp_hits == 0`).
    let hist_general = vec![
        completed_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Two, Suit::Hearts),
                Card::new(Rank::Two, Suit::Clubs),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Four, Suit::Clubs),
            ],
        ),
        completed_trick(
            PlayerPosition::East,
            [
                Card::new(Rank::Three, Suit::Hearts),
                Card::new(Rank::Five, Suit::Clubs),
                Card::new(Rank::Six, Suit::Clubs),
                Card::new(Rank::Seven, Suit::Clubs),
            ],
        ),
    ];
    let round_general = make_round(
        PlayerPosition::North,
        [
            vec![
                Card::new(Rank::Eight, Suit::Clubs),
                Card::new(Rank::Two, Suit::Diamonds),
                Card::new(Rank::Three, Suit::Diamonds),
                Card::new(Rank::Two, Suit::Spades),
                Card::new(Rank::Four, Suit::Hearts),
                Card::new(Rank::Five, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Nine, Suit::Clubs),
                Card::new(Rank::Four, Suit::Diamonds),
                Card::new(Rank::Five, Suit::Diamonds),
                Card::new(Rank::Queen, Suit::Spades),
                Card::new(Rank::Six, Suit::Hearts),
                Card::new(Rank::Seven, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Ten, Suit::Clubs),
                Card::new(Rank::Six, Suit::Diamonds),
                Card::new(Rank::Seven, Suit::Diamonds),
                Card::new(Rank::Three, Suit::Spades),
                Card::new(Rank::Eight, Suit::Hearts),
                Card::new(Rank::Nine, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Jack, Suit::Clubs),
                Card::new(Rank::Eight, Suit::Diamonds),
                Card::new(Rank::Nine, Suit::Diamonds),
                Card::new(Rank::Four, Suit::Spades),
                Card::new(Rank::Ten, Suit::Hearts),
                Card::new(Rank::Jack, Suit::Hearts),
            ],
        ],
        hist_general,
        Trick::new(PlayerPosition::North),
        true,
    );
    let mut tracker_gen = UnseenTracker::new();
    tracker_gen.reset_for_round(&round_general);
    let legal_gen = round_general.legal_cards(PlayerPosition::North);
    let ctx_gen = BotContext::new(
        PlayerPosition::North,
        &round_general,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker_gen,
        BotDifficulty::SearchLookahead,
    );
    let pick_gen = PlayPlannerHard::choose(&legal_gen, &ctx_gen).expect("general 6-card pick");
    assert!(legal_gen.contains(&pick_gen));
    let stats_gen = last_stats().expect("stats populated for general 6-card");
    assert_eq!(
        stats_gen.endgame_dp_hits, 0,
        "general 6-card hand (takers >= 2 && rem_pts > 8) must route to PIMC, not Max^n"
    );

    // 2. Decisive 6-card hand: <= 8 remaining penalty points (only Q♥, K♥, A♥ left = 3 pts)
    //    -> SearchLookahead enters exact Max^n (`endgame_dp_hits >= 1`).
    let hist_low = vec![
        completed_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Ace, Suit::Spades),
                Card::new(Rank::Queen, Suit::Spades),
                Card::new(Rank::Two, Suit::Hearts),
                Card::new(Rank::Three, Suit::Hearts),
            ],
        ),
        completed_trick(
            PlayerPosition::East,
            [
                Card::new(Rank::Seven, Suit::Hearts),
                Card::new(Rank::Four, Suit::Hearts),
                Card::new(Rank::Five, Suit::Hearts),
                Card::new(Rank::Six, Suit::Hearts),
            ],
        ),
        completed_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::Jack, Suit::Hearts),
                Card::new(Rank::Eight, Suit::Hearts),
                Card::new(Rank::Nine, Suit::Hearts),
                Card::new(Rank::Ten, Suit::Hearts),
            ],
        ),
    ];
    let round_low = make_round(
        PlayerPosition::North,
        [
            vec![
                Card::new(Rank::Two, Suit::Clubs),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Two, Suit::Diamonds),
                Card::new(Rank::Three, Suit::Diamonds),
                Card::new(Rank::Two, Suit::Spades),
                Card::new(Rank::Queen, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Four, Suit::Clubs),
                Card::new(Rank::Five, Suit::Clubs),
                Card::new(Rank::Four, Suit::Diamonds),
                Card::new(Rank::Five, Suit::Diamonds),
                Card::new(Rank::Three, Suit::Spades),
                Card::new(Rank::King, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Six, Suit::Clubs),
                Card::new(Rank::Seven, Suit::Clubs),
                Card::new(Rank::Six, Suit::Diamonds),
                Card::new(Rank::Seven, Suit::Diamonds),
                Card::new(Rank::Four, Suit::Spades),
                Card::new(Rank::Ace, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Eight, Suit::Clubs),
                Card::new(Rank::Nine, Suit::Clubs),
                Card::new(Rank::Eight, Suit::Diamonds),
                Card::new(Rank::Nine, Suit::Diamonds),
                Card::new(Rank::Five, Suit::Spades),
                Card::new(Rank::Six, Suit::Spades),
            ],
        ],
        hist_low,
        Trick::new(PlayerPosition::North),
        true,
    );
    let mut tracker_low = UnseenTracker::new();
    tracker_low.reset_for_round(&round_low);
    let legal_low = round_low.legal_cards(PlayerPosition::North);
    let ctx_low = BotContext::new(
        PlayerPosition::North,
        &round_low,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker_low,
        BotDifficulty::SearchLookahead,
    );
    let pick_low = PlayPlannerHard::choose(&legal_low, &ctx_low).expect("decisive 6-card pick");
    assert!(legal_low.contains(&pick_low));
    let stats_low = last_stats().expect("stats populated for decisive 6-card");
    assert!(
        stats_low.endgame_dp_hits >= 1,
        "decisive 6-card hand (rem_pts <= 8) must enter exact Max^n solver"
    );
}

#[test]
fn two_stage_pass_pimc_search_is_deterministic_non_cheating_and_respects_cancel() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvGuard::set("MDH_HARD_DETERMINISTIC", "1");

    let deck = Deck::shuffled_with_seed(9042);
    let round_a = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Left);

    // Build a twin deal with identical North hand and rotated hidden opponent hands
    let mut opp_cards = Vec::with_capacity(39);
    for opp in [
        PlayerPosition::East,
        PlayerPosition::South,
        PlayerPosition::West,
    ] {
        opp_cards.extend_from_slice(round_a.hand(opp).cards());
    }
    opp_cards.rotate_left(13);
    let twin_hands = [
        round_a.hand(PlayerPosition::North).clone(),
        Hand::with_cards(opp_cards[0..13].to_vec()),
        Hand::with_cards(opp_cards[13..26].to_vec()),
        Hand::with_cards(opp_cards[26..39].to_vec()),
    ];
    let round_b = RoundState::from_hands_with_state(
        twin_hands,
        round_a.starting_player(),
        PassingDirection::Left,
        RoundPhase::Playing,
        Trick::new(round_a.starting_player()),
        vec![],
        false,
    );

    let hand = round_a.hand(PlayerPosition::North).cards();
    // Give close PassPlanner scores to encourage Stage 2 (+256 CRN worlds) on top-2 finalists
    let scored = vec![
        ([hand[0], hand[1], hand[2]], 3000),
        ([hand[0], hand[1], hand[3]], 2980),
        ([hand[3], hand[4], hand[5]], 2950),
        ([hand[6], hand[7], hand[8]], 2900),
        ([hand[10], hand[11], hand[12]], 2850),
    ];
    let unscored: Vec<[Card; 3]> = scored.iter().map(|&(t, _)| t).collect();

    let mut tracker_a = UnseenTracker::new();
    tracker_a.reset_for_round(&round_a);
    let mut tracker_b = UnseenTracker::new();
    tracker_b.reset_for_round(&round_b);
    let scores = ScoreBoard::new();

    let ctx_a = BotContext::new(
        PlayerPosition::North,
        &round_a,
        scores,
        PassingDirection::Left,
        &tracker_a,
        BotDifficulty::SearchLookahead,
    );
    let ctx_b = BotContext::new(
        PlayerPosition::North,
        &round_b,
        scores,
        PassingDirection::Left,
        &tracker_b,
        BotDifficulty::SearchLookahead,
    );

    let p_a1 = choose_pass_pimc_scored(&ctx_a, &scored, None).expect("search pass A1");
    let p_a2 = choose_pass_pimc_scored(&ctx_a, &scored, None).expect("search pass A2");
    let p_b = choose_pass_pimc_scored(&ctx_b, &scored, None).expect("search pass B");
    assert_eq!(p_a1, p_a2, "2-stage Pass PIMC must be deterministic");
    assert_eq!(
        p_a1, p_b,
        "2-stage Pass PIMC must not peek at hidden opponent hands"
    );
    assert!(unscored.contains(&p_a1));

    let u_a = choose_pass_pimc(&ctx_a, &unscored).expect("unscored search pass A");
    let u_b = choose_pass_pimc(&ctx_b, &unscored).expect("unscored search pass B");
    assert_eq!(u_a, u_b);

    let cancel = AtomicBool::new(true);
    let limit = DecisionLimit {
        deadline: None,
        cancel: Some(&cancel),
    };
    assert!(choose_pass_pimc_scored(&ctx_a, &scored, Some(&limit)).is_none());
}

#[test]
fn search_lookahead_reports_real_leverage_and_legacy_verbose_parts_populates_stats() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvGuard::set("MDH_HARD_DETERMINISTIC", "1");

    let (seat, round, _) = build_twin_rounds(8888, 4);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let legal = round.legal_cards(seat);
    assert!(legal.len() >= 2);

    // 1. SearchLookahead reports real leverage_score (higher when trailing min_player than leading)
    let mut totals_lead = [55u32, 60, 65, 58];
    totals_lead[seat.index()] = 10;
    let mut scores_lead = ScoreBoard::new();
    scores_lead.set_totals(totals_lead);

    let mut totals_trail = [60u32, 65, 58, 55];
    totals_trail[seat.index()] = 55;
    totals_trail[seat.next().index()] = 10;
    let mut scores_trail = ScoreBoard::new();
    scores_trail.set_totals(totals_trail);

    let ctx_lead = BotContext::new(
        seat,
        &round,
        scores_lead,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let _ = PlayPlannerHard::choose(&legal, &ctx_lead).expect("search lead choose");
    let st_lead = last_stats().expect("stats for search lead");
    assert!(
        st_lead.leverage_score > 0,
        "SearchLookahead must report non-zero leverage_score"
    );

    let ctx_trail = BotContext::new(
        seat,
        &round,
        scores_trail,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let _ = PlayPlannerHard::choose(&legal, &ctx_trail).expect("search trail choose");
    let st_trail = last_stats().expect("stats for search trail");
    assert!(
        st_trail.leverage_score > st_lead.leverage_score,
        "SearchLookahead trailing min_player must have higher leverage ({} > {})",
        st_trail.leverage_score,
        st_lead.leverage_score
    );

    // 2. Legacy path (`MDH_SEARCH_DEEPER_ENABLED=0`) in explain_candidates_verbose_parts_with_limit
    //    must populate LAST_STATS rather than leaving it empty.
    let _legacy = EnvGuard::set("MDH_SEARCH_DEEPER_ENABLED", "0");
    let ctx_legacy = BotContext::new(
        seat,
        &round,
        scores_trail,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::FutureHard,
    );
    let parts =
        PlayPlannerHard::explain_candidates_verbose_parts_with_limit(&legal, &ctx_legacy, None);
    assert!(!parts.is_empty());
    let st_legacy =
        last_stats().expect("legacy explain_candidates_verbose_parts must set LAST_STATS");
    assert!(st_legacy.scanned >= 1);
}
