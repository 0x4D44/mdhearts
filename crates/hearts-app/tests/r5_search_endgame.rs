use hearts_app::bot::search::last_stats;
use hearts_app::bot::search_deep::{choose_pass_pimc, choose_pass_pimc_scored};
use hearts_app::bot::{
    BotContext, BotDifficulty, DecisionLimit, MoonState, PlayPlannerHard, UnseenTracker,
};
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
fn r5_six_card_gating_rejects_takers_zero_and_low_sole_taker_end_to_end() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvGuard::set("MDH_HARD_DETERMINISTIC", "1");
    let _eg = EnvGuard::remove("MDH_ENDGAME_MAX_CARDS");
    let _bs = EnvGuard::remove("MDH_SEARCH_BELIEF_SAMPLES");

    // 1. 6-card hand with takers == 0 (0 penalty pts taken, all 26 pts live):
    //    SearchLookahead MUST bypass exact 6-card Max^n and route to PIMC (`endgame_dp_hits == 0`).
    let hist_zero = vec![completed_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
        ],
    )];
    let hands_6 = [
        vec![
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
        ],
        vec![
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
        ],
        vec![
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Spades),
            Card::new(Rank::Six, Suit::Hearts),
            Card::new(Rank::Seven, Suit::Hearts),
        ],
        vec![
            Card::new(Rank::Nine, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Eight, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Hearts),
        ],
    ];
    let round_zero = make_round(
        PlayerPosition::North,
        hands_6.clone(),
        hist_zero,
        Trick::new(PlayerPosition::North),
        false,
    );
    let mut tracker_zero = UnseenTracker::new();
    tracker_zero.reset_for_round(&round_zero);
    let legal_zero = round_zero.legal_cards(PlayerPosition::North);
    let ctx_zero = BotContext::new(
        PlayerPosition::North,
        &round_zero,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker_zero,
        BotDifficulty::SearchLookahead,
    );
    let pick_zero = PlayPlannerHard::choose(&legal_zero, &ctx_zero).expect("6-card takers=0 pick");
    assert!(legal_zero.contains(&pick_zero));
    let stats_zero = last_stats().expect("stats populated");
    assert_eq!(
        stats_zero.endgame_dp_hits, 0,
        "6-card hand with takers == 0 must bypass 6-card Max^n and use PIMC"
    );

    // 2. 6-card hand with takers == 1 and sole_pts == 4 (< 13): also bypasses 6-card Max^n!
    let hist_sole4 = vec![completed_trick(
        PlayerPosition::East,
        [
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
        ],
    )];
    let round_sole4 = make_round(
        PlayerPosition::North,
        hands_6,
        hist_sole4,
        Trick::new(PlayerPosition::North),
        true,
    );
    let mut tracker_s4 = UnseenTracker::new();
    tracker_s4.reset_for_round(&round_sole4);
    let legal_s4 = round_sole4.legal_cards(PlayerPosition::North);
    let ctx_s4 = BotContext::new(
        PlayerPosition::North,
        &round_sole4,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker_s4,
        BotDifficulty::SearchLookahead,
    );
    let pick_s4 = PlayPlannerHard::choose(&legal_s4, &ctx_s4).expect("6-card sole4 pick");
    assert!(legal_s4.contains(&pick_s4));
    let stats_s4 = last_stats().expect("stats populated");
    assert_eq!(
        stats_s4.endgame_dp_hits, 0,
        "6-card hand with sole_pts == 4 (< 13) must bypass 6-card Max^n and use PIMC"
    );

    // 3. 6-card genuine moon crisis: East has taken 20 pts (Q♠ + 7 hearts, only 6 hearts left!):
    //    `takers == 1 && sole_pts >= 13` (and low remaining pts) -> enters exact 6-card Max^n!
    let hist_crisis = vec![
        completed_trick(
            PlayerPosition::East,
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
                Card::new(Rank::Eight, Suit::Hearts),
                Card::new(Rank::Four, Suit::Hearts),
                Card::new(Rank::Five, Suit::Hearts),
                Card::new(Rank::Six, Suit::Hearts),
            ],
        ),
        completed_trick(
            PlayerPosition::East,
            [
                Card::new(Rank::Seven, Suit::Hearts),
                Card::new(Rank::Two, Suit::Clubs),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Four, Suit::Clubs),
            ],
        ),
    ];
    let round_crisis = make_round(
        PlayerPosition::North,
        [
            vec![
                Card::new(Rank::Five, Suit::Clubs),
                Card::new(Rank::Six, Suit::Clubs),
                Card::new(Rank::Two, Suit::Diamonds),
                Card::new(Rank::Three, Suit::Diamonds),
                Card::new(Rank::Two, Suit::Spades),
                Card::new(Rank::Nine, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Seven, Suit::Clubs),
                Card::new(Rank::Eight, Suit::Clubs),
                Card::new(Rank::Four, Suit::Diamonds),
                Card::new(Rank::Five, Suit::Diamonds),
                Card::new(Rank::Ace, Suit::Hearts),
                Card::new(Rank::King, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Nine, Suit::Clubs),
                Card::new(Rank::Ten, Suit::Clubs),
                Card::new(Rank::Six, Suit::Diamonds),
                Card::new(Rank::Seven, Suit::Diamonds),
                Card::new(Rank::Queen, Suit::Hearts),
                Card::new(Rank::Jack, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Jack, Suit::Clubs),
                Card::new(Rank::Queen, Suit::Clubs),
                Card::new(Rank::Eight, Suit::Diamonds),
                Card::new(Rank::Nine, Suit::Diamonds),
                Card::new(Rank::Ten, Suit::Hearts),
                Card::new(Rank::Three, Suit::Spades),
            ],
        ],
        hist_crisis,
        Trick::new(PlayerPosition::North),
        true,
    );
    let mut tracker_crisis = UnseenTracker::new();
    tracker_crisis.reset_for_round(&round_crisis);
    let legal_crisis = round_crisis.legal_cards(PlayerPosition::North);
    let ctx_crisis = BotContext::new(
        PlayerPosition::North,
        &round_crisis,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker_crisis,
        BotDifficulty::SearchLookahead,
    );
    let pick_crisis = PlayPlannerHard::choose(&legal_crisis, &ctx_crisis).expect("6-card crisis");
    assert!(legal_crisis.contains(&pick_crisis));
    let stats_crisis = last_stats().expect("stats populated");
    assert!(
        stats_crisis.endgame_dp_hits >= 1,
        "6-card moon crisis (takers == 1 && sole_pts == 20) must enter exact Max^n"
    );
}

#[test]
fn r5_future_hard_fast_1arm_stage2_is_deterministic_and_non_cheating() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvGuard::set("MDH_HARD_DETERMINISTIC", "1");
    let _eg = EnvGuard::remove("MDH_ENDGAME_MAX_CARDS");
    let _bs = EnvGuard::remove("MDH_SEARCH_BELIEF_SAMPLES");

    let scores = ScoreBoard::new();
    for &seed in &[9005u64, 9012, 11003] {
        let (seat, round_a, round_b) = build_twin_rounds(seed, 4);
        let mut tracker_a = UnseenTracker::new();
        tracker_a.reset_for_round(&round_a);
        let mut tracker_b = UnseenTracker::new();
        tracker_b.reset_for_round(&round_b);
        let legal = round_a.legal_cards(seat);
        assert!(legal.len() >= 2);

        let ctx_a = BotContext::new(
            seat,
            &round_a,
            scores,
            PassingDirection::Hold,
            &tracker_a,
            BotDifficulty::FutureHard,
        );
        let ctx_b = BotContext::new(
            seat,
            &round_b,
            scores,
            PassingDirection::Hold,
            &tracker_b,
            BotDifficulty::FutureHard,
        );
        let exp_a1 = PlayPlannerHard::explain_candidates(&legal, &ctx_a);
        let exp_a2 = PlayPlannerHard::explain_candidates(&legal, &ctx_a);
        let exp_b = PlayPlannerHard::explain_candidates(&legal, &ctx_b);
        assert_eq!(
            exp_a1, exp_a2,
            "FutureHard 1-arm Stage 2 must be deterministic"
        );
        assert_eq!(
            exp_a1, exp_b,
            "FutureHard 1-arm Stage 2 must never depend on hidden opponent hands"
        );
    }
}

#[test]
fn r5_accidental_qs_capture_tracker_committed_does_not_force_endgame_moon_prior() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvGuard::set("MDH_HARD_DETERMINISTIC", "1");
    let _eg = EnvGuard::remove("MDH_ENDGAME_MAX_CARDS");
    let _bs = EnvGuard::remove("MDH_SEARCH_BELIEF_SAMPLES");

    // North accidentally caught Q♠ on an earlier trick, and tracker is marked MoonState::Committed,
    // yet North holds a weak 6-card hand (so `determine_style != AggressiveMoon`, `self_moon_seat == None`).
    // Running SearchLookahead with vs without `tracker.set_moon_state(North, Committed)` must
    // produce identical PIMC evaluation because `run_pimc_search` checks `mctx.self_moon_seat.is_some()`!
    let hist = vec![completed_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Three, Suit::Spades),
        ],
    )];
    // Give East 1 heart too so takers == 2 (and rem_pts == 12 > 8 -> routes to PIMC, not Max^n)
    let mut hist_2 = hist;
    hist_2.push(completed_trick(
        PlayerPosition::East,
        [
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
        ],
    ));
    let round = make_round(
        PlayerPosition::North,
        [
            vec![
                Card::new(Rank::Five, Suit::Clubs),
                Card::new(Rank::Six, Suit::Clubs),
                Card::new(Rank::Two, Suit::Diamonds),
                Card::new(Rank::Three, Suit::Diamonds),
                Card::new(Rank::Four, Suit::Spades),
                Card::new(Rank::Three, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Seven, Suit::Clubs),
                Card::new(Rank::Eight, Suit::Clubs),
                Card::new(Rank::Four, Suit::Diamonds),
                Card::new(Rank::Five, Suit::Diamonds),
                Card::new(Rank::Four, Suit::Hearts),
                Card::new(Rank::Five, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Nine, Suit::Clubs),
                Card::new(Rank::Ten, Suit::Clubs),
                Card::new(Rank::Six, Suit::Diamonds),
                Card::new(Rank::Seven, Suit::Diamonds),
                Card::new(Rank::Six, Suit::Hearts),
                Card::new(Rank::Seven, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Jack, Suit::Clubs),
                Card::new(Rank::Queen, Suit::Clubs),
                Card::new(Rank::Eight, Suit::Diamonds),
                Card::new(Rank::Nine, Suit::Diamonds),
                Card::new(Rank::Eight, Suit::Hearts),
                Card::new(Rank::Nine, Suit::Hearts),
            ],
        ],
        hist_2,
        Trick::new(PlayerPosition::North),
        true,
    );

    let mut tracker_plain = UnseenTracker::new();
    tracker_plain.reset_for_round(&round);
    let mut tracker_committed = UnseenTracker::new();
    tracker_committed.reset_for_round(&round);
    tracker_committed.set_moon_state(PlayerPosition::North, MoonState::Committed);

    let legal = round.legal_cards(PlayerPosition::North);
    let ctx_plain = BotContext::new(
        PlayerPosition::North,
        &round,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker_plain,
        BotDifficulty::SearchLookahead,
    );
    let ctx_committed = BotContext::new(
        PlayerPosition::North,
        &round,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker_committed,
        BotDifficulty::SearchLookahead,
    );

    let exp_plain = PlayPlannerHard::explain_candidates(&legal, &ctx_plain);
    let exp_committed = PlayPlannerHard::explain_candidates(&legal, &ctx_committed);
    assert_eq!(
        exp_plain, exp_committed,
        "stale tracker MoonState::Committed on non-moon hand must not re-enable -50 cp prior override"
    );
}

#[test]
fn r5_pass_pimc_scored_three_finalists_determinism_and_non_cheating() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvGuard::set("MDH_HARD_DETERMINISTIC", "1");

    let deck = Deck::shuffled_with_seed(11017);
    let round_a = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Right);

    let mut opp_cards = Vec::with_capacity(39);
    for opp in [
        PlayerPosition::East,
        PlayerPosition::South,
        PlayerPosition::West,
    ] {
        opp_cards.extend_from_slice(round_a.hand(opp).cards());
    }
    opp_cards.rotate_left(19);
    let twin_hands = [
        round_a.hand(PlayerPosition::North).clone(),
        Hand::with_cards(opp_cards[0..13].to_vec()),
        Hand::with_cards(opp_cards[13..26].to_vec()),
        Hand::with_cards(opp_cards[26..39].to_vec()),
    ];
    let round_b = RoundState::from_hands_with_state(
        twin_hands,
        round_a.starting_player(),
        PassingDirection::Right,
        RoundPhase::Playing,
        Trick::new(round_a.starting_player()),
        vec![],
        false,
    );

    let hand = round_a.hand(PlayerPosition::North).cards();
    // Provide 4 very closely scored candidates (including 3 sharing 2 of 3 cards) so top-3
    // finalists easily land within 80 cp and exercise the 3-finalist 192-world S2 path.
    let scored = vec![
        ([hand[0], hand[1], hand[2]], 4000),
        ([hand[0], hand[1], hand[3]], 3995),
        ([hand[0], hand[1], hand[4]], 3990),
        ([hand[10], hand[11], hand[12]], 3500),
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
        PassingDirection::Right,
        &tracker_a,
        BotDifficulty::SearchLookahead,
    );
    let ctx_b = BotContext::new(
        PlayerPosition::North,
        &round_b,
        scores,
        PassingDirection::Right,
        &tracker_b,
        BotDifficulty::SearchLookahead,
    );

    let p_a1 = choose_pass_pimc_scored(&ctx_a, &scored, None).expect("3-finalist pass A1");
    let p_a2 = choose_pass_pimc_scored(&ctx_a, &scored, None).expect("3-finalist pass A2");
    let p_b = choose_pass_pimc_scored(&ctx_b, &scored, None).expect("3-finalist pass B");
    assert_eq!(p_a1, p_a2);
    assert_eq!(p_a1, p_b);
    assert!(unscored.contains(&p_a1));

    let u_a = choose_pass_pimc(&ctx_a, &unscored).expect("unscored pass A");
    let u_b = choose_pass_pimc(&ctx_b, &unscored).expect("unscored pass B");
    assert_eq!(u_a, u_b);

    let cancel = AtomicBool::new(true);
    let limit = DecisionLimit {
        deadline: None,
        cancel: Some(&cancel),
    };
    assert!(choose_pass_pimc_scored(&ctx_a, &scored, Some(&limit)).is_none());
}
