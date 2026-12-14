use hearts_app::bot::search::last_stats;
use hearts_app::bot::search_deep::{choose_pass_pimc, choose_pass_pimc_scored};
use hearts_app::bot::{BotContext, BotDifficulty, DecisionLimit, PlayPlannerHard, UnseenTracker};
use hearts_core::model::card::Card;
use hearts_core::model::deck::Deck;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::round::RoundState;
use hearts_core::model::score::ScoreBoard;
use std::sync::atomic::AtomicBool;
use web_time::{Duration, Instant};

fn build_midgame_round(seed: u64, tricks_played: usize) -> (PlayerPosition, RoundState) {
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
    (seat, round)
}

#[test]
fn expired_limit_clears_last_stats_and_never_falls_through_to_legacy() {
    let (seat, round) = build_midgame_round(20261214, 3);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let scores = ScoreBoard::new();
    let legal = round.legal_cards(seat);
    assert!(legal.len() >= 2);

    let ctx = BotContext::new(
        seat,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::FutureHard,
    );

    // First populate LAST_STATS with a normal search
    let picked = PlayPlannerHard::choose(&legal, &ctx).expect("normal choose succeeds");
    assert!(legal.contains(&picked));
    assert!(
        last_stats().is_some(),
        "normal choose must populate LAST_STATS"
    );

    // Now call choose_with_limit with an already-expired deadline:
    // MUST return None AND clear LAST_STATS (never leak stale stats or run legacy fallback!).
    let expired_dl = Instant::now()
        .checked_sub(Duration::from_millis(5))
        .unwrap_or_else(Instant::now);
    let expired_limit = DecisionLimit {
        deadline: Some(expired_dl),
        cancel: None,
    };
    assert!(
        PlayPlannerHard::choose_with_limit(&legal, &ctx, Some(&expired_limit)).is_none(),
        "expired deadline must return None"
    );
    assert!(
        last_stats().is_none(),
        "expired choose_with_limit must clear stale LAST_STATS"
    );

    // Re-populate LAST_STATS, then test explain_candidates_with_limit with cancelled flag
    let _ = PlayPlannerHard::choose(&legal, &ctx).expect("re-populate stats");
    assert!(last_stats().is_some());
    let cancel = AtomicBool::new(true);
    let cancel_limit = DecisionLimit {
        deadline: None,
        cancel: Some(&cancel),
    };
    assert!(
        PlayPlannerHard::explain_candidates_with_limit(&legal, &ctx, Some(&cancel_limit))
            .is_empty(),
        "cancelled explain_candidates_with_limit must return empty Vec"
    );
    assert!(
        last_stats().is_none(),
        "cancelled explain_candidates_with_limit must clear stale LAST_STATS"
    );

    // Re-populate LAST_STATS, then test explain_candidates_verbose_parts_with_limit
    let _ = PlayPlannerHard::choose(&legal, &ctx).expect("re-populate stats");
    assert!(last_stats().is_some());
    assert!(
        PlayPlannerHard::explain_candidates_verbose_parts_with_limit(
            &legal,
            &ctx,
            Some(&cancel_limit)
        )
        .is_empty(),
        "cancelled explain_candidates_verbose_parts_with_limit must return empty Vec"
    );
    assert!(
        last_stats().is_none(),
        "cancelled explain_candidates_verbose_parts_with_limit must clear stale LAST_STATS"
    );
}

#[test]
fn leverage_score_tracks_min_player_leader_not_max_player() {
    let (seat, round) = build_midgame_round(7777, 4);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let legal = round.legal_cards(seat);
    assert!(legal.len() >= 2);

    // Case A: We ARE the scoreboard leader (lowest score = 10), others at [50, 55, 60].
    // Trailing gap behind `min_player` is 0 -> lower leverage!
    let mut totals_leading = [50u32, 55, 60, 52];
    totals_leading[seat.index()] = 10;
    let mut scores_leading = ScoreBoard::new();
    scores_leading.set_totals(totals_leading);

    // Case B: We are TRAILING `min_player` (we are at 50, leader at 10, others at 55, 60).
    // Same `max_score` (60), but now we trail `min_player` by 40 pts -> MUST have strictly higher leverage!
    let mut totals_trailing = [55u32, 60, 52, 50];
    totals_trailing[seat.index()] = 50;
    totals_trailing[seat.next().index()] = 10;
    let mut scores_trailing = ScoreBoard::new();
    scores_trailing.set_totals(totals_trailing);

    let ctx_lead = BotContext::new(
        seat,
        &round,
        scores_leading,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::FutureHard,
    );
    let _ = PlayPlannerHard::choose(&legal, &ctx_lead).expect("choose leading");
    let stats_lead = last_stats().expect("stats leading");

    let ctx_trail = BotContext::new(
        seat,
        &round,
        scores_trailing,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::FutureHard,
    );
    let _ = PlayPlannerHard::choose(&legal, &ctx_trail).expect("choose trailing");
    let stats_trail = last_stats().expect("stats trailing");

    assert!(
        stats_trail.leverage_score > stats_lead.leverage_score,
        "trailing min_player must produce higher leverage than leading min_player (trailing={} vs leading={})",
        stats_trail.leverage_score,
        stats_lead.leverage_score
    );
}

#[test]
fn choose_pass_pimc_and_scored_public_api_smoke() {
    let deck = Deck::shuffled_with_seed(314159);
    let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Left);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let scores = ScoreBoard::new();
    let ctx = BotContext::new(
        PlayerPosition::North,
        &round,
        scores,
        PassingDirection::Left,
        &tracker,
        BotDifficulty::FutureHard,
    );
    let hand = round.hand(PlayerPosition::North).cards();
    let cands: Vec<[Card; 3]> = vec![
        [hand[0], hand[1], hand[2]],
        [hand[3], hand[4], hand[5]],
        [hand[6], hand[7], hand[8]],
    ];
    let scored: Vec<([Card; 3], i32)> = vec![(cands[0], 3000), (cands[1], 2800), (cands[2], 1200)];

    let pick_unscored = choose_pass_pimc(&ctx, &cands).expect("unscored pass pick");
    let pick_scored = choose_pass_pimc_scored(&ctx, &scored, None).expect("scored pass pick");
    assert!(cands.contains(&pick_unscored));
    assert!(cands.contains(&pick_scored));

    let cancel = AtomicBool::new(true);
    let limit = DecisionLimit {
        deadline: None,
        cancel: Some(&cancel),
    };
    assert!(choose_pass_pimc_scored(&ctx, &scored, Some(&limit)).is_none());
}
