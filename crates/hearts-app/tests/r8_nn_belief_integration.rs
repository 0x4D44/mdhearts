use hearts_app::bot::nn_eval::card_to_bit;
use hearts_app::bot::{BotDifficulty, PassPlanner, PlayPlanner, UnseenTracker};
use hearts_app::controller::GameController;
use hearts_core::game::match_state::MatchState;
use hearts_core::model::card::Card;
use hearts_core::model::deck::Deck;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::{RoundPhase, RoundState};
use hearts_core::model::suit::Suit;
use hearts_core::model::trick::Trick;
use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    key: &'static str,
    prev: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, val: &str) -> Self {
        let prev = std::env::var(key).ok();
        // SAFETY: tests in this integration test binary serialize all env mutations via ENV_LOCK.
        unsafe {
            std::env::set_var(key, val);
        }
        Self { key, prev }
    }

    fn remove(key: &'static str) -> Self {
        let prev = std::env::var(key).ok();
        // SAFETY: tests in this integration test binary serialize all env mutations via ENV_LOCK.
        unsafe {
            std::env::remove_var(key);
        }
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: serialized via ENV_LOCK for the lifetime of the guard.
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

#[test]
fn r8_nn_belief_non_peeking_invariance_across_all_directions() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = EnvGuard::remove("MDH_NN_BELIEF_WEIGHT");

    for (idx, dir) in PassingDirection::CYCLE.iter().copied().enumerate() {
        let seed = 912_100 + idx as u64;
        let mut ctrl =
            GameController::new_with_seed_and_direction(Some(seed), PlayerPosition::North, dir);
        ctrl.set_bot_difficulty(BotDifficulty::NormalHeuristic);

        let mut passes = [[Card::new(Rank::Two, Suit::Clubs); 3]; 4];
        if dir.requires_selection() {
            for seat in PlayerPosition::LOOP {
                let ctx = ctrl.bot_context(seat);
                let pick = PassPlanner::choose(ctx.hand(), &ctx).unwrap();
                passes[seat.index()] = pick;
                ctrl.submit_pass(seat, pick).unwrap();
            }
            ctrl.resolve_passes().unwrap();
        }

        // Play 2 full tricks + 2 cards of Trick 3 so mid-trick signals, voids, and played masks are active.
        for _ in 0..10 {
            let seat = ctrl.expected_to_play();
            let legal = ctrl.legal_moves(seat);
            let ctx = ctrl.bot_context(seat);
            let chosen = PlayPlanner::choose(&legal, &ctx).unwrap_or(legal[0]);
            ctrl.play(seat, chosen).unwrap();
        }

        for observer in PlayerPosition::LOOP {
            let ctx = ctrl.bot_context(observer);
            let round_a = ctx.round;
            let tracker = ctx.tracker;

            // Swap two opponents who have equal remaining hand sizes (preserving public hand sizes).
            let opps = [observer.next(), observer.opposite(), observer.previous()];
            let mut swap_pair = None;
            'outer: for i in 0..3 {
                for j in (i + 1)..3 {
                    if round_a.hand(opps[i]).len() == round_a.hand(opps[j]).len() {
                        swap_pair = Some((opps[i], opps[j]));
                        break 'outer;
                    }
                }
            }
            let (opp_a, opp_b) = swap_pair.expect("at least two opponents share hand size");

            let mut hands_b = [
                round_a.hand(PlayerPosition::North).clone(),
                round_a.hand(PlayerPosition::East).clone(),
                round_a.hand(PlayerPosition::South).clone(),
                round_a.hand(PlayerPosition::West).clone(),
            ];
            hands_b.swap(opp_a.index(), opp_b.index());

            let mut round_b = RoundState::from_hands_with_state(
                hands_b,
                round_a.starting_player(),
                dir,
                RoundPhase::Playing,
                round_a.current_trick().clone(),
                round_a.trick_history().to_vec(),
                round_a.hearts_broken(),
            );
            if dir.requires_selection() {
                let pass_source = PlayerPosition::LOOP
                    .iter()
                    .copied()
                    .find(|&s| dir.target(s) == observer)
                    .unwrap();
                let mut mutated = passes;
                for seat in PlayerPosition::LOOP {
                    if seat != observer && seat != pass_source {
                        mutated[seat.index()] = [
                            Card::new(Rank::Ace, Suit::Hearts),
                            Card::new(Rank::King, Suit::Hearts),
                            Card::new(Rank::Queen, Suit::Hearts),
                        ];
                    }
                }
                round_b.set_resolved_passes(Some(mutated));
            }

            let lw_a = tracker.world_sampler_log_weights(observer, round_a);
            let lw_b = tracker.world_sampler_log_weights(observer, &round_b);
            for s in 0..4 {
                for b in 0..52 {
                    assert_eq!(
                        lw_a[s][b].to_bits(),
                        lw_b[s][b].to_bits(),
                        "WorldSampler log_weights leaked hidden opponent cards/passes dir={dir:?} obs={observer:?} seat={s} bit={b}"
                    );
                }
            }

            let samples_a =
                tracker.sample_world_masks_batch(observer, round_a, 0x5EED_0001 ^ seed, 24);
            let samples_b =
                tracker.sample_world_masks_batch(observer, &round_b, 0x5EED_0001 ^ seed, 24);
            assert_eq!(
                samples_a, samples_b,
                "WorldSampler sampled worlds must be bit-identical under hidden opponent hand permutation (dir={dir:?} obs={observer:?})"
            );
        }
    }
}

#[test]
fn r8_nn_belief_respects_hard_voids_and_pass_locks() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    for weight_str in ["0.75", "1.0"] {
        let _guard = EnvGuard::set("MDH_NN_BELIEF_WEIGHT", weight_str);

        for (idx, dir) in [
            PassingDirection::Left,
            PassingDirection::Right,
            PassingDirection::Across,
        ]
        .iter()
        .copied()
        .enumerate()
        {
            let seed = 912_200 + idx as u64;
            let mut ctrl =
                GameController::new_with_seed_and_direction(Some(seed), PlayerPosition::North, dir);
            ctrl.set_bot_difficulty(BotDifficulty::NormalHeuristic);

            let mut passes = [[Card::new(Rank::Two, Suit::Clubs); 3]; 4];
            for seat in PlayerPosition::LOOP {
                let ctx = ctrl.bot_context(seat);
                let pick = PassPlanner::choose(ctx.hand(), &ctx).unwrap();
                passes[seat.index()] = pick;
                ctrl.submit_pass(seat, pick).unwrap();
            }
            ctrl.resolve_passes().unwrap();

            // Play 4 full tricks so real voids emerge while some passed cards remain unplayed.
            for _ in 0..16 {
                let seat = ctrl.expected_to_play();
                let legal = ctrl.legal_moves(seat);
                let ctx = ctrl.bot_context(seat);
                let chosen = PlayPlanner::choose(&legal, &ctx).unwrap_or(legal[0]);
                ctrl.play(seat, chosen).unwrap();
            }

            for observer in PlayerPosition::LOOP {
                let ctx = ctrl.bot_context(observer);
                let lw = ctx.tracker.world_sampler_log_weights(observer, ctx.round);

                // Every known void opponent MUST have -1e9 log-weight for all 13 cards of that suit.
                for opp in PlayerPosition::LOOP {
                    if opp == observer {
                        for &val in &lw[opp.index()] {
                            assert!(val <= -1e8);
                        }
                        continue;
                    }
                    for suit in Suit::ALL {
                        if ctx.tracker.is_void(opp, suit) {
                            for rank in Rank::ORDERED {
                                let bit = card_to_bit(Card::new(rank, suit)) as usize;
                                assert!(
                                    lw[opp.index()][bit] <= -1e8,
                                    "void opponent {opp:?} in {suit:?} received finite log_weight {} (alpha={weight_str})",
                                    lw[opp.index()][bit]
                                );
                            }
                        }
                    }
                }

                // Sample 80 worlds and verify 0% void violations, 100% locked pass card placement,
                // and exact hand sizes / disjoint partition of remaining cards.
                let target = dir.target(observer);
                let locked_cards: Vec<Card> =
                    ctx.tracker.known_passed_cards_to(observer, target).to_vec();
                let expected_union: u64 = PlayerPosition::LOOP
                    .iter()
                    .flat_map(|&s| ctx.round.hand(s).iter().copied())
                    .fold(0u64, |acc, c| acc | (1u64 << card_to_bit(c)));

                let samples = ctx.tracker.sample_world_masks_batch(
                    observer,
                    ctx.round,
                    0xABCD_0000 ^ seed,
                    80,
                );
                for masks in samples {
                    let mut union = 0u64;
                    for s in PlayerPosition::LOOP {
                        let m = masks[s.index()];
                        assert_eq!(union & m, 0, "duplicate card across sampled hands");
                        union |= m;
                        assert_eq!(
                            m.count_ones() as usize,
                            ctx.round.hand(s).len(),
                            "sampled hand size mismatch for {s:?}"
                        );
                        if s != observer {
                            for suit in Suit::ALL {
                                if ctx.tracker.is_void(s, suit) {
                                    let smask = 0x1FFFu64 << ((suit as usize) * 13);
                                    assert_eq!(
                                        m & smask,
                                        0,
                                        "void violation for {s:?} in {suit:?} (alpha={weight_str})"
                                    );
                                }
                            }
                        }
                    }
                    assert_eq!(
                        union, expected_union,
                        "sampled union must cover all unplayed cards"
                    );
                    for &c in &locked_cards {
                        if !ctx.tracker.is_void(target, c.suit) {
                            let bit = 1u64 << card_to_bit(c);
                            assert_ne!(
                                masks[target.index()] & bit,
                                0,
                                "locked passed card {c:?} missing from pass target {target:?} (alpha={weight_str})"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn r8_nn_belief_weight_zero_matches_tracker_only_and_preserves_incremental_rule8() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Part A: alpha=0.0 matches tracker.card_weight.ln() exactly on Hold Trick 1 & passing mid-round.
    let deck = Deck::shuffled_with_seed(912_301);
    let hold_round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&hold_round);

    let (lw_zero, lw_default) = {
        let _g0 = EnvGuard::set("MDH_NN_BELIEF_WEIGHT", "0.0");
        let z = tracker.world_sampler_log_weights(PlayerPosition::South, &hold_round);
        drop(_g0);
        let _gd = EnvGuard::remove("MDH_NN_BELIEF_WEIGHT");
        let d = tracker.world_sampler_log_weights(PlayerPosition::South, &hold_round);
        (z, d)
    };

    for opp in [
        PlayerPosition::North,
        PlayerPosition::East,
        PlayerPosition::West,
    ] {
        for &val in &lw_zero[opp.index()] {
            assert!(
                val.abs() < 1e-6,
                "alpha=0.0 on neutral Hold Trick 1 must give log_weight 0.0, got {val}"
            );
        }
    }
    let mut diff_count = 0usize;
    for opp in [
        PlayerPosition::North,
        PlayerPosition::East,
        PlayerPosition::West,
    ] {
        for b in 0..52 {
            if (lw_default[opp.index()][b] - lw_zero[opp.index()][b]).abs() > 1e-3 {
                diff_count += 1;
            }
        }
    }
    assert!(
        diff_count > 30,
        "default BeliefNet blend must actively shift WorldSampler log_weights away from 0.0 baseline (diff_count={diff_count})"
    );

    // Part B: Current-trick incremental Rule 8 (South plays 4♠ under K♠ with Q♠ unseen) stays strongly
    // suppressed under default alpha=0.75 on a full 52-card deal where BeliefNet IS active.
    let qs = Card::new(Rank::Queen, Suit::Spades);
    let qs_bit = card_to_bit(qs) as usize;
    let played_cards = [
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::Four, Suit::Spades),
    ];
    let mut prev = Trick::new(PlayerPosition::North);
    prev.play(PlayerPosition::North, played_cards[0]).unwrap();
    prev.play(PlayerPosition::East, played_cards[1]).unwrap();
    prev.play(PlayerPosition::South, played_cards[2]).unwrap();
    prev.play(PlayerPosition::West, played_cards[3]).unwrap();

    let mut cur = Trick::new(PlayerPosition::North);
    cur.play(PlayerPosition::North, played_cards[4]).unwrap();
    cur.play(PlayerPosition::East, played_cards[5]).unwrap();
    cur.play(PlayerPosition::South, played_cards[6]).unwrap();

    // Distribute all remaining 45 cards (11 N, 11 E, 11 S, 12 W) with Q♠ in West's unseen pool
    // (put Q♠ in North so it is unseen to observer West).
    let mut rem: Vec<Card> = Vec::new();
    for suit in Suit::ALL {
        for rank in Rank::ORDERED {
            let c = Card::new(rank, suit);
            if !played_cards.contains(&c) && c != qs {
                rem.push(c);
            }
        }
    }
    let mut h_n = vec![qs];
    h_n.extend_from_slice(&rem[0..10]);
    let h_e = rem[10..21].to_vec();
    let h_s = rem[21..32].to_vec();
    let h_w = rem[32..44].to_vec();
    let hands = [
        Hand::with_cards(h_n),
        Hand::with_cards(h_e),
        Hand::with_cards(h_s),
        Hand::with_cards(h_w),
    ];
    let round_r8 = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur,
        vec![prev],
        true,
    );
    let mut tr_r8 = UnseenTracker::new();
    tr_r8.reset_for_round(&round_r8);

    let _gd = EnvGuard::remove("MDH_NN_BELIEF_WEIGHT");
    let lw_r8 = tr_r8.world_sampler_log_weights(PlayerPosition::West, &round_r8);
    // East is void in Spades -> -1e9. South missed Q♠ under K♠ -> strongly below North
    // (> 4x suppression even though North led K♠ and BeliefNet tilts Q♠ away from a K♠ leader).
    assert!(lw_r8[PlayerPosition::East.index()][qs_bit] <= -1e8);
    let south_vs_north_log_ratio =
        lw_r8[PlayerPosition::South.index()][qs_bit] - lw_r8[PlayerPosition::North.index()][qs_bit];
    assert!(
        south_vs_north_log_ratio < -1.4,
        "incremental Rule 8 must keep South Q♠ strongly suppressed vs North even with BeliefNet active (log_ratio={south_vs_north_log_ratio:.3})"
    );
}

#[test]
fn r8_nn_belief_improves_sampled_world_log_likelihood_and_qs_accuracy() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let qs_bit = card_to_bit(Card::new(Rank::Queen, Suit::Spades)) as usize;

    let mut lw_nll_base = 0.0f64;
    let mut lw_nll_nn = 0.0f64;
    let mut qs_nll_base = 0.0f64;
    let mut qs_nll_nn = 0.0f64;

    let mut samp_nll_base = 0.0f64;
    let mut samp_nll_nn = 0.0f64;
    let mut samp_top1_base = 0usize;
    let mut samp_top1_nn = 0usize;
    let mut qs_samp_hit_base = 0.0f64;
    let mut qs_samp_hit_nn = 0.0f64;

    let mut total_cards = 0usize;
    let mut total_qs = 0usize;

    let n_worlds = 40usize;

    for r in 0..40usize {
        let seed = 912_500 + r as u64;
        let dir = PassingDirection::CYCLE[r & 3];
        let ms = MatchState::with_seed_round_direction(seed, 1, dir, PlayerPosition::North);
        let mut ctrl = GameController::new_from_match_state(ms);
        ctrl.set_bot_difficulty(BotDifficulty::NormalHeuristic);

        if dir.requires_selection() {
            for seat in PlayerPosition::LOOP {
                let ctx = ctrl.bot_context(seat);
                let pick = PassPlanner::choose(ctx.hand(), &ctx).unwrap();
                ctrl.submit_pass(seat, pick).unwrap();
            }
            ctrl.resolve_passes().unwrap();
        }

        for step in 0..40usize {
            let seat = ctrl.expected_to_play();
            let legal = ctrl.legal_moves(seat);
            if legal.is_empty() {
                break;
            }
            let ctx = ctrl.bot_context(seat);
            let chosen = PlayPlanner::choose(&legal, &ctx).unwrap_or(legal[0]);

            if matches!(step, 8 | 16 | 24 | 32) {
                let opps = [seat.next(), seat.opposite(), seat.previous()];

                let (lw0, w0) = {
                    let _g = EnvGuard::set("MDH_NN_BELIEF_WEIGHT", "0.0");
                    (
                        ctx.tracker.world_sampler_log_weights(seat, ctx.round),
                        ctx.tracker.sample_world_masks_batch(
                            seat,
                            ctx.round,
                            seed * 100 + step as u64,
                            n_worlds,
                        ),
                    )
                };
                let (lw1, w1) = {
                    let _g = EnvGuard::remove("MDH_NN_BELIEF_WEIGHT");
                    (
                        ctx.tracker.world_sampler_log_weights(seat, ctx.round),
                        ctx.tracker.sample_world_masks_batch(
                            seat,
                            ctx.round,
                            seed * 100 + step as u64,
                            n_worlds,
                        ),
                    )
                };

                for (oi, &true_opp) in opps.iter().enumerate() {
                    for &card in ctx.round.hand(true_opp).iter() {
                        if ctx.tracker.known_holder(seat, card).is_some() {
                            continue;
                        }
                        let bit = card_to_bit(card) as usize;
                        let valid_cnt = opps
                            .iter()
                            .filter(|&&o| !ctx.tracker.is_void(o, card.suit))
                            .count();
                        if valid_cnt < 2 {
                            continue;
                        }

                        // Softmax over log_weights across non-void opponents
                        let eval_lw_nll = |lw: &[[f32; 52]; 4]| -> f64 {
                            let mut max_l = f32::NEG_INFINITY;
                            for &o in &opps {
                                if !ctx.tracker.is_void(o, card.suit) {
                                    max_l = max_l.max(lw[o.index()][bit]);
                                }
                            }
                            let mut sum = 0.0f32;
                            for &o in &opps {
                                if !ctx.tracker.is_void(o, card.suit) {
                                    sum += (lw[o.index()][bit] - max_l).exp();
                                }
                            }
                            let p = ((lw[true_opp.index()][bit] - max_l).exp() / sum.max(1e-12))
                                .max(1e-7);
                            -(p.ln()) as f64
                        };

                        let nll0 = eval_lw_nll(&lw0);
                        let nll1 = eval_lw_nll(&lw1);
                        lw_nll_base += nll0;
                        lw_nll_nn += nll1;

                        // Empirical sampled-world placement distribution (with Laplace smoothing 0.5)
                        let eval_samp = |worlds: &[[u64; 4]]| -> (f64, bool, f64) {
                            let mask = 1u64 << bit;
                            let mut cnts = [0usize; 3];
                            for w in worlds {
                                for (k, &o) in opps.iter().enumerate() {
                                    if (w[o.index()] & mask) != 0 {
                                        cnts[k] += 1;
                                    }
                                }
                            }
                            let best_k = (0..3).max_by_key(|&k| cnts[k]).unwrap_or(0);
                            let p_true = (cnts[oi] as f64 + 0.5) / (worlds.len() as f64 + 1.5);
                            let raw_hit = cnts[oi] as f64 / worlds.len() as f64;
                            (-p_true.ln(), best_k == oi, raw_hit)
                        };

                        let (sn0, hit0, raw0) = eval_samp(&w0);
                        let (sn1, hit1, raw1) = eval_samp(&w1);
                        samp_nll_base += sn0;
                        samp_nll_nn += sn1;
                        if hit0 {
                            samp_top1_base += 1;
                        }
                        if hit1 {
                            samp_top1_nn += 1;
                        }
                        total_cards += 1;

                        if bit == qs_bit {
                            qs_nll_base += nll0;
                            qs_nll_nn += nll1;
                            qs_samp_hit_base += raw0;
                            qs_samp_hit_nn += raw1;
                            total_qs += 1;
                        }
                    }
                }
            }

            ctrl.play(seat, chosen).unwrap();
        }
    }

    let n = total_cards.max(1) as f64;
    let qn = total_qs.max(1) as f64;
    let mean_lw_base = lw_nll_base / n;
    let mean_lw_nn = lw_nll_nn / n;
    let mean_qs_base = qs_nll_base / qn;
    let mean_qs_nn = qs_nll_nn / qn;
    let mean_samp_base = samp_nll_base / n;
    let mean_samp_nn = samp_nll_nn / n;
    let acc_base = 100.0 * samp_top1_base as f64 / n;
    let acc_nn = 100.0 * samp_top1_nn as f64 / n;
    let qs_hit_base = 100.0 * qs_samp_hit_base / qn;
    let qs_hit_nn = 100.0 * qs_samp_hit_nn / qn;

    eprintln!(
        "WorldSampler BeliefNet eval ({total_cards} cards, {total_qs} Q♠): \
         lw_NLL {mean_lw_base:.4} -> {mean_lw_nn:.4} | \
         Q♠_NLL {mean_qs_base:.4} -> {mean_qs_nn:.4} | \
         sampled_NLL {mean_samp_base:.4} -> {mean_samp_nn:.4} | \
         sampled_top1 {acc_base:.2}% -> {acc_nn:.2}% | \
         Q♠_hit {qs_hit_base:.2}% -> {qs_hit_nn:.2}%"
    );

    assert!(
        mean_lw_nn < mean_lw_base - 0.015,
        "BeliefNet-blended WorldSampler log_weights NLL ({mean_lw_nn:.4}) must strictly beat tracker-only ({mean_lw_base:.4})"
    );
    assert!(
        mean_samp_nn < mean_samp_base - 0.008,
        "BeliefNet-blended WorldSampler sampled-world NLL ({mean_samp_nn:.4}) must strictly beat tracker-only ({mean_samp_base:.4})"
    );
    assert!(
        acc_nn > acc_base + 1.5,
        "BeliefNet-blended WorldSampler sampled top-1 accuracy ({acc_nn:.2}%) must beat tracker-only ({acc_base:.2}%)"
    );
    assert!(
        mean_qs_nn < mean_qs_base - 0.015,
        "BeliefNet-blended WorldSampler Q♠ NLL ({mean_qs_nn:.4}) must strictly beat tracker-only ({mean_qs_base:.4})"
    );
}
