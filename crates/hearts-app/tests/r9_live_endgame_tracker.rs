use hearts_app::bot::{
    BotContext, BotDifficulty, DecisionLimit, PlayPlanner, PlayPlannerHard, UnseenTracker,
};
use hearts_app::controller::GameController;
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
use rand::SeedableRng;
use rand::rngs::SmallRng;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};
use web_time::{Duration, Instant};

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct EnvGuard {
    key: &'static str,
    prev: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, val: &str) -> Self {
        let prev = std::env::var(key).ok();
        // SAFETY: all tests in this binary serialize env access via `env_lock()`.
        unsafe {
            std::env::set_var(key, val);
        }
        Self { key, prev }
    }

    fn remove(key: &'static str) -> Self {
        let prev = std::env::var(key).ok();
        // SAFETY: all tests in this binary serialize env access via `env_lock()`.
        unsafe {
            std::env::remove_var(key);
        }
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: serialized via `env_lock()` for the lifetime of the guard.
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

fn play_n_tricks(seed: u64, dir: PassingDirection, tricks: usize) -> GameController {
    let mut ctrl =
        GameController::new_with_seed_and_direction(Some(seed), PlayerPosition::North, dir);
    ctrl.set_bot_difficulty(BotDifficulty::NormalHeuristic);
    if dir.requires_selection() {
        for seat in PlayerPosition::LOOP {
            let ctx = ctrl.bot_context(seat);
            let pick = hearts_app::bot::PassPlanner::choose(ctx.hand(), &ctx).unwrap();
            ctrl.submit_pass(seat, pick).unwrap();
        }
        ctrl.resolve_passes().unwrap();
    }
    for _ in 0..(tricks * 4) {
        let seat = ctrl.expected_to_play();
        let legal = ctrl.legal_moves(seat);
        let ctx = ctrl.bot_context(seat);
        let chosen = PlayPlanner::choose(&legal, &ctx).unwrap_or(legal[0]);
        ctrl.play(seat, chosen).unwrap();
    }
    ctrl
}

#[test]
fn r9_live_endgame_respects_budget_and_non_peeking_on_match_round() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _det_off = EnvGuard::remove("MDH_HARD_DETERMINISTIC");

    // Advance a real deal to 5 cards remaining (endgame solver active for both Hard and Search).
    let ctrl = play_n_tricks(19_421, PassingDirection::Left, 8);
    let seat = ctrl.expected_to_play();
    let legal = ctrl.legal_moves(seat);
    assert!(!legal.is_empty());

    let mut scores = ScoreBoard::new();
    // Match round where max(base) + 26 >= 100 while non-moon max(base + pen) + rem < 100.
    scores.set_totals([60, 76, 80, 68]);

    // Warm up the lazy Match Equity Table (OnceLock) before starting wall-clock timers
    // so unoptimized debug builds never expire the outer DecisionLimit during one-time table init.
    let _ = hearts_app::bot::search_deep::match_win_prob([60, 76, 80, 68], 0);

    let base_ctx = ctrl.bot_context(seat);
    for diff in [BotDifficulty::FutureHard, BotDifficulty::SearchLookahead] {
        let ctx = BotContext::new(
            seat,
            base_ctx.round,
            scores,
            base_ctx.passing_direction,
            base_ctx.tracker,
            diff,
        );
        let start = Instant::now();
        let limit = DecisionLimit {
            deadline: Some(start + Duration::from_secs(5)),
            cancel: None,
        };
        let chosen = PlayPlannerHard::choose_with_limit(&legal, &ctx, Some(&limit));
        let elapsed = start.elapsed();
        assert!(
            chosen.is_some_and(|c| legal.contains(&c)),
            "LIVE {diff:?} endgame must return a legal move (elapsed={elapsed:?})"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "LIVE {diff:?} endgame exceeded generous bound: {elapsed:?}"
        );
    }

    // Non-peeking invariance in deterministic mode: shuffling opponent hands while keeping
    // our hand, trick history, voids, and tracker identical must yield the exact same choice.
    let _det_on = EnvGuard::set("MDH_HARD_DETERMINISTIC", "1");
    let round_a = base_ctx.round;
    let opps: Vec<PlayerPosition> = PlayerPosition::LOOP
        .iter()
        .copied()
        .filter(|&p| p != seat)
        .collect();
    let mut opp_cards = Vec::new();
    let mut opp_lens = [0usize; 3];
    for (i, &opp) in opps.iter().enumerate() {
        let cs = round_a.hand(opp).cards();
        opp_lens[i] = cs.len();
        opp_cards.extend_from_slice(cs);
    }
    let rot = 3.min(opp_cards.len());
    opp_cards.rotate_left(rot);
    let mut hands_b: [Vec<Card>; 4] = Default::default();
    hands_b[seat.index()] = round_a.hand(seat).cards().to_vec();
    let mut off = 0usize;
    for (i, &opp) in opps.iter().enumerate() {
        hands_b[opp.index()] = opp_cards[off..off + opp_lens[i]].to_vec();
        off += opp_lens[i];
    }
    let round_b = RoundState::from_hands_with_state(
        [
            Hand::with_cards(hands_b[0].clone()),
            Hand::with_cards(hands_b[1].clone()),
            Hand::with_cards(hands_b[2].clone()),
            Hand::with_cards(hands_b[3].clone()),
        ],
        round_a.current_trick().leader(),
        round_a.passing_direction(),
        RoundPhase::Playing,
        round_a.current_trick().clone(),
        round_a.trick_history().to_vec(),
        round_a.hearts_broken(),
    );

    let ctx_a = BotContext::new(
        seat,
        round_a,
        scores,
        base_ctx.passing_direction,
        base_ctx.tracker,
        BotDifficulty::SearchLookahead,
    );
    let ctx_b = BotContext::new(
        seat,
        &round_b,
        scores,
        base_ctx.passing_direction,
        base_ctx.tracker,
        BotDifficulty::SearchLookahead,
    );
    let move_a = PlayPlannerHard::choose(&legal, &ctx_a);
    let move_b = PlayPlannerHard::choose(&legal, &ctx_b);
    assert_eq!(
        move_a, move_b,
        "endgame solver must be strictly non-peeking across hidden opponent rotations"
    );
}

#[test]
fn r9_moon_possible_match_round_stops_opponent_bust_moon() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _det_on = EnvGuard::set("MDH_HARD_DETERMINISTIC", "1");

    // East has already won 21 penalty points (Q♠ + 8 hearts) across earlier tricks; 5 hearts remain.
    // Match scores: [65, 80, 82, 74] -> max(base) + 26 = 108 >= 100 (moon busts everyone else!),
    // while non-moon max(base + pen) + rem = max(65+0+5, 80+21+5? wait -> keep East <= 73 so 73+21+5 = 99 < 100!)
    let mut scores = ScoreBoard::new();
    scores.set_totals([65, 72, 82, 74]); // 72 + 21 + 5 = 98 < 100 (LinearMet active!), while 82 + 26 = 108 >= 100!

    // Construct trick history giving East 21 penalty points (Q♠ + 2♥..9♥ = 8 hearts).
    let mut history = Vec::new();
    // Trick 1: East wins Q♠ + 2♣ 3♣ 4♣ -> 13 pts
    let mut t1 = Trick::new(PlayerPosition::North);
    t1.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
        .unwrap();
    t1.play(PlayerPosition::East, Card::new(Rank::Ace, Suit::Clubs))
        .unwrap();
    t1.play(PlayerPosition::South, Card::new(Rank::Queen, Suit::Spades))
        .unwrap();
    t1.play(PlayerPosition::West, Card::new(Rank::Three, Suit::Clubs))
        .unwrap();
    history.push(t1);
    // Tricks 2-3: East wins 4 hearts each = 8 hearts (2♥..9♥) -> total 21 pts for East.
    let mut t2 = Trick::new(PlayerPosition::East);
    t2.play(PlayerPosition::East, Card::new(Rank::Five, Suit::Hearts))
        .unwrap();
    t2.play(PlayerPosition::South, Card::new(Rank::Four, Suit::Hearts))
        .unwrap();
    t2.play(PlayerPosition::West, Card::new(Rank::Three, Suit::Hearts))
        .unwrap();
    t2.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Hearts))
        .unwrap();
    history.push(t2);
    let mut t3 = Trick::new(PlayerPosition::East);
    t3.play(PlayerPosition::East, Card::new(Rank::Nine, Suit::Hearts))
        .unwrap();
    t3.play(PlayerPosition::South, Card::new(Rank::Eight, Suit::Hearts))
        .unwrap();
    t3.play(PlayerPosition::West, Card::new(Rank::Seven, Suit::Hearts))
        .unwrap();
    t3.play(PlayerPosition::North, Card::new(Rank::Six, Suit::Hearts))
        .unwrap();
    history.push(t3);

    // Current trick: East leads 10♥ (on a moon run!). South & West follow low or can't beat A♥.
    // North (4th seat) holds {A♥, 4♣} with only hearts/clubs? Wait: give North {A♥, J♥} so North
    // MUST follow hearts and can EITHER overtake East's Q♥ with A♥ (stopping the moon!) OR duck
    // with 10♥ (letting East sweep the last 5 hearts for 26 pts and winning the match!).
    let mut cur = Trick::new(PlayerPosition::East);
    cur.play(PlayerPosition::East, Card::new(Rank::King, Suit::Hearts))
        .unwrap();
    cur.play(PlayerPosition::South, Card::new(Rank::Five, Suit::Clubs))
        .unwrap();
    cur.play(PlayerPosition::West, Card::new(Rank::Six, Suit::Clubs))
        .unwrap();

    // Remaining 2-card hands: North holds {A♥, 10♥}; East holds {Q♥, A♠}; South {7♣, 8♣}; West {9♣, 10♣}.
    // Wait: East already played K♥ on current trick, so East has 1 card left (Q♥), North has 2 cards ({A♥, 10♥}).
    // Let's keep all 4 hands exact 2 cards before current trick (1 card left for E/S/W, 2 for N):
    let round = RoundState::from_hands_with_state(
        [
            Hand::with_cards(vec![
                Card::new(Rank::Ace, Suit::Hearts),
                Card::new(Rank::Ten, Suit::Hearts),
                Card::new(Rank::Seven, Suit::Clubs),
            ]),
            Hand::with_cards(vec![
                Card::new(Rank::Queen, Suit::Hearts),
                Card::new(Rank::Jack, Suit::Hearts),
            ]),
            Hand::with_cards(vec![
                Card::new(Rank::Eight, Suit::Clubs),
                Card::new(Rank::Nine, Suit::Clubs),
            ]),
            Hand::with_cards(vec![
                Card::new(Rank::Ten, Suit::Clubs),
                Card::new(Rank::Jack, Suit::Clubs),
            ]),
        ],
        PlayerPosition::East,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur,
        history,
        true,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let legal = round.legal_cards(PlayerPosition::North);
    assert_eq!(legal.len(), 2);

    let ctx = BotContext::new(
        PlayerPosition::North,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let chosen = PlayPlannerHard::choose(&legal, &ctx).expect("must choose a legal heart");
    assert_eq!(
        chosen,
        Card::new(Rank::Ace, Suit::Hearts),
        "North must overtake K♥ with A♥ to break East's match-busting moon run (LinearMet + moon UB)"
    );
}

#[test]
fn r9_world_sampler_valid_deals_and_non_peeking_under_current_trick_rules() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _alpha_default = EnvGuard::remove("MDH_NN_BELIEF_WEIGHT");

    for (idx, dir) in PassingDirection::CYCLE.iter().copied().enumerate() {
        let mut ctrl = play_n_tricks(17_500 + idx as u64, dir, 2);
        // Play 2 more cards into Trick 3 so mid-trick signals are active.
        for _ in 0..2 {
            let seat = ctrl.expected_to_play();
            let legal = ctrl.legal_moves(seat);
            let ctx = ctrl.bot_context(seat);
            let chosen = PlayPlanner::choose(&legal, &ctx).unwrap_or(legal[0]);
            ctrl.play(seat, chosen).unwrap();
        }

        let observer = ctrl.expected_to_play();
        let ctx = ctrl.bot_context(observer);
        let mut rng = SmallRng::seed_from_u64(0x9A9A_0000 + idx as u64);
        for _ in 0..16 {
            let world = ctx.tracker.sample_world(&mut rng, observer, ctx.round);
            assert!(world.hands[observer.index()].is_empty());
            for opp in PlayerPosition::LOOP {
                if opp == observer {
                    continue;
                }
                assert_eq!(
                    world.hands[opp.index()].len(),
                    ctx.round.hand(opp).len(),
                    "sampled hand size mismatch for {opp:?} in {dir:?}"
                );
                for &c in &world.hands[opp.index()] {
                    assert!(
                        !ctx.tracker.is_void(opp, c.suit),
                        "sampled card {c:?} violates hard void for {opp:?}"
                    );
                }
                for &locked in ctx.tracker.known_passed_cards_to(observer, opp) {
                    assert!(
                        world.hands[opp.index()].contains(&locked),
                        "locked passed card {locked:?} missing from {opp:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn r9_live_endgame_honors_cancel_flag() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _det_off = EnvGuard::remove("MDH_HARD_DETERMINISTIC");

    let deck = Deck::shuffled_with_seed(19_888);
    let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    for _ in 0..(8 * 4) {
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
    let ctx = BotContext::new(
        seat,
        &round,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let cancel = AtomicBool::new(true);
    let limit = DecisionLimit {
        deadline: None,
        cancel: Some(&cancel),
    };
    let start = Instant::now();
    let res = PlayPlannerHard::choose_with_limit(&legal, &ctx, Some(&limit));
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "pre-cancelled LIVE endgame must abort immediately"
    );
    if let Some(card) = res {
        assert!(legal.contains(&card));
    }
}
