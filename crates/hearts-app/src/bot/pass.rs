use super::{
    BotContext, BotDifficulty, BotStyle, ScoreSnapshot, card_sort_key, determine_style,
    snapshot_scores,
};
use crate::debug::debug_enabled;
use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::rank::Rank;
use hearts_core::model::suit::Suit;
use std::cmp::Ordering;

pub struct PassPlanner;

impl PassPlanner {
    pub fn choose(hand: &Hand, ctx: &BotContext<'_>) -> Option<[Card; 3]> {
        if hand.len() < 3 {
            return None;
        }

        let style = determine_style(ctx);
        let snapshot = snapshot_scores(ctx.scores);
        let passing_target = ctx.passing_direction.target(ctx.seat);
        let non_tied = snapshot.max_score > snapshot.min_score;
        // In Hearts, lowest score is the match leader (winning); highest score is trailing (closest to 100).
        let passing_to_leader = non_tied
            && passing_target == snapshot.min_player
            && snapshot.min_player != ctx.seat
            && (snapshot.has_strict_leader || snapshot.max_score - snapshot.min_score >= 10);
        let passing_to_bust_target =
            style == BotStyle::HuntLeader && passing_target == snapshot.max_player;
        let my_score = ctx.scores.score(ctx.seat);
        let passing_to_kingmaker_target = non_tied
            && passing_target == snapshot.max_player
            && passing_target != ctx.seat
            && my_score > snapshot.min_score
            && snapshot.max_score >= 82;

        let cards: Vec<Card> = hand.iter().copied().collect();
        let orig_counts = suit_tally(&cards);
        let n = cards.len();

        let eval_ctx = PassEvalContext {
            direction: ctx.passing_direction,
            style,
            passing_to_leader,
            passing_to_bust_target,
            passing_to_kingmaker_target,
            my_score,
            snapshot,
            orig_counts,
        };

        let use_pimc_pass = matches!(
            ctx.difficulty,
            BotDifficulty::FutureHard | BotDifficulty::SearchLookahead
        ) && ctx.passing_direction.requires_selection()
            && n == 13
            && style != BotStyle::AggressiveMoon;

        let mut best: Option<(i32, [Card; 3], [Card; 3])> = None;
        let mut all_scored: Vec<(i32, [Card; 3], [Card; 3])> = if use_pimc_pass {
            Vec::with_capacity(286)
        } else {
            Vec::new()
        };

        for i in 0..n - 2 {
            for j in i + 1..n - 1 {
                for k in j + 1..n {
                    let triple = [cards[i], cards[j], cards[k]];
                    let score = score_pass_triple(&cards, [i, j, k], &triple, &eval_ctx);
                    let mut ordered = triple;
                    ordered.sort_by_key(|card| card_sort_key(*card));

                    if use_pimc_pass {
                        all_scored.push((score, triple, ordered));
                    }

                    match &mut best {
                        None => best = Some((score, triple, ordered)),
                        Some((best_score, best_triple, best_ordered)) => {
                            if score > *best_score
                                || (score == *best_score
                                    && compare_sorted_triples(&ordered, best_ordered)
                                        == Ordering::Less)
                            {
                                *best_score = score;
                                *best_triple = triple;
                                *best_ordered = ordered;
                            }
                        }
                    }
                }
            }
        }

        if use_pimc_pass && let Some((best_score, _, _)) = best {
            all_scored.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| compare_sorted_triples(&a.2, &b.2))
            });
            let candidates: Vec<[Card; 3]> = all_scored
                .iter()
                .take(10)
                .enumerate()
                .filter(|(idx, (s, _, _))| *idx < 2 || best_score - *s <= 4_500)
                .map(|(_, (_, t, _))| *t)
                .collect();
            if candidates.len() >= 2
                && let Some(pimc_pick) = super::search_deep::choose_pass_pimc(ctx, &candidates)
            {
                if debug_enabled() {
                    eprintln!(
                        "mdhearts: pass pimc style={:?} dir={:?} cards=[{}, {}, {}]",
                        style, ctx.passing_direction, pimc_pick[0], pimc_pick[1], pimc_pick[2]
                    );
                }
                return Some(pimc_pick);
            }
        }

        if debug_enabled()
            && let Some((score, picks, _)) = &best
        {
            eprintln!(
                "mdhearts: pass best style={:?} dir={:?} score={} cards=[{}, {}, {}]",
                style, ctx.passing_direction, score, picks[0], picks[1], picks[2]
            );
        }

        best.map(|(_, picks, _)| picks)
    }
}

struct PassEvalContext {
    direction: PassingDirection,
    style: BotStyle,
    passing_to_leader: bool,
    passing_to_bust_target: bool,
    passing_to_kingmaker_target: bool,
    my_score: u32,
    snapshot: ScoreSnapshot,
    orig_counts: [usize; 4],
}

fn score_pass_triple(
    cards: &[Card],
    pass_idx: [usize; 3],
    triple: &[Card; 3],
    eval: &PassEvalContext,
) -> i32 {
    if eval.style == BotStyle::AggressiveMoon {
        return score_moon_pass(cards, pass_idx, triple, eval);
    }

    // Tally remaining 10-card hand structure without heap allocations.
    let mut rem_counts = [0usize; 4];
    let mut has_qs = false;
    let mut has_as = false;
    let mut has_ks = false;
    let mut spade_guards = 0usize;

    let mut rem_low_hearts = 0usize; // 2♥..=6♥
    let mut rem_high_hearts = 0usize; // 10♥..=A♥
    let mut rem_high_clubs = 0usize; // J♣..=A♣
    let mut rem_low_clubs = 0usize; // 2♣..=7♣
    let mut rem_high_diamonds = 0usize; // J♦..=A♦
    let mut rem_low_diamonds = 0usize; // 2♦..=7♦
    let mut rem_singleton_rank = [0u8; 4];

    for (idx, &card) in cards.iter().enumerate() {
        if idx == pass_idx[0] || idx == pass_idx[1] || idx == pass_idx[2] {
            continue;
        }
        let s_idx = suit_index(card.suit);
        rem_counts[s_idx] += 1;
        rem_singleton_rank[s_idx] = card.rank.value();

        match card.suit {
            Suit::Spades => match card.rank {
                Rank::Queen => has_qs = true,
                Rank::Ace => has_as = true,
                Rank::King => has_ks = true,
                _ => spade_guards += 1,
            },
            Suit::Hearts => {
                if card.rank <= Rank::Six {
                    rem_low_hearts += 1;
                } else if card.rank >= Rank::Ten {
                    rem_high_hearts += 1;
                }
            }
            Suit::Clubs => {
                if card.rank >= Rank::Jack {
                    rem_high_clubs += 1;
                } else if card.rank <= Rank::Seven {
                    rem_low_clubs += 1;
                }
            }
            Suit::Diamonds => {
                if card.rank >= Rank::Jack {
                    rem_high_diamonds += 1;
                } else if card.rank <= Rank::Seven {
                    rem_low_diamonds += 1;
                }
            }
        }
    }

    let created_club_void = rem_counts[0] == 0 && eval.orig_counts[0] > 0;
    let created_diamond_void = rem_counts[1] == 0 && eval.orig_counts[1] > 0;
    let has_minor_void = rem_counts[0] == 0 || rem_counts[1] == 0;
    let passed_qs = triple.iter().any(|c| c.is_queen_of_spades());

    let mut score: i32 = 0;

    // 1. Evaluate remaining 10-card hand card-by-card (higher = healthier remaining hand).
    for (idx, &card) in cards.iter().enumerate() {
        if idx == pass_idx[0] || idx == pass_idx[1] || idx == pass_idx[2] {
            continue;
        }
        let s_idx = suit_index(card.suit);
        let suit_len = rem_counts[s_idx];

        match card.suit {
            Suit::Spades => match card.rank {
                Rank::Queen => {
                    score += match spade_guards {
                        0 => -26_000,
                        1 => -22_000,
                        2 => -16_000,
                        3 => {
                            if has_minor_void {
                                2_500
                            } else if eval.direction == PassingDirection::Right {
                                -1_500
                            } else {
                                -3_500
                            }
                        }
                        _ => 4_500, // 4+ spade guards: keep Q♠ as a weapon
                    };
                }
                Rank::Ace => {
                    if has_qs {
                        score += if spade_guards <= 2 { -1_500 } else { 0 };
                    } else {
                        score += match spade_guards {
                            0 => -15_500,
                            1 => -12_500,
                            2 => -8_500,
                            3 => -2_500,
                            _ => 1_500,
                        };
                        if passed_qs && spade_guards <= 2 {
                            score -= 6_000;
                        }
                        if eval.direction == PassingDirection::Left && spade_guards <= 2 {
                            score -= 2_000;
                        } else if eval.direction == PassingDirection::Right && spade_guards >= 3 {
                            score += 1_000;
                        }
                    }
                }
                Rank::King => {
                    if has_qs {
                        score += if spade_guards <= 2 { -1_200 } else { 0 };
                    } else {
                        score += match spade_guards {
                            0 => -14_500,
                            1 => -11_500,
                            2 => -7_500,
                            3 => -2_000,
                            _ => 1_200,
                        };
                        if passed_qs && spade_guards <= 2 {
                            score -= 6_000;
                        }
                        if eval.direction == PassingDirection::Left && spade_guards <= 2 {
                            score -= 2_000;
                        } else if eval.direction == PassingDirection::Right && spade_guards >= 3 {
                            score += 1_000;
                        }
                    }
                }
                Rank::Jack => {
                    score += 300; // Useful Q♠-flusher and spade guard
                }
                _ => {
                    score += 500; // Low spade guards protect against Q♠
                }
            },
            Suit::Hearts => {
                // Keep low hearts (2♥..=5♥) as vital ducking cards; shed high hearts.
                score += match card.rank {
                    Rank::Two => 3_200,
                    Rank::Three => 2_600,
                    Rank::Four => 1_900,
                    Rank::Five => 1_200,
                    Rank::Six => 400,
                    Rank::Seven => -400,
                    Rank::Eight => -1_400,
                    Rank::Nine => -2_600,
                    Rank::Ten => -4_200,
                    Rank::Jack => -5_800,
                    Rank::Queen => -7_600,
                    Rank::King => -9_500,
                    Rank::Ace => -11_500,
                };
            }
            Suit::Diamonds => {
                // Diamonds are slightly more dangerous than Clubs (Trick 1 is penalty-free Clubs).
                let base = match card.rank {
                    Rank::Ace => -6_200,
                    Rank::King => -4_800,
                    Rank::Queen => -3_400,
                    Rank::Jack => -1_800,
                    Rank::Ten => -900,
                    Rank::Nine => -300,
                    Rank::Eight => -100,
                    Rank::Seven => 0,
                    Rank::Six => 150,
                    Rank::Five => 300,
                    Rank::Four => 450,
                    Rank::Three => 600,
                    Rank::Two => 700,
                };
                score += base;
                if card.rank >= Rank::Queen {
                    if suit_len == 1 {
                        // Bare singleton A♦/K♦/Q♦ is far worse than a doubleton.
                        score -= if card.rank >= Rank::King {
                            3_400
                        } else {
                            2_400
                        };
                    } else if suit_len == 2 {
                        score -= 1_600;
                    } else if suit_len >= 5 {
                        score += 900;
                    }
                }
            }
            Suit::Clubs => {
                let base = match card.rank {
                    Rank::Ace => -5_400,
                    Rank::King => -4_200,
                    Rank::Queen => -3_000,
                    Rank::Jack => -1_500,
                    Rank::Ten => -700,
                    Rank::Nine => -250,
                    Rank::Eight => -50,
                    Rank::Seven => 0,
                    Rank::Six => 100,
                    Rank::Five => 250,
                    Rank::Four => 350,
                    Rank::Three => 450,
                    Rank::Two => 150, // Neutral/mild keep; never blocks a Club void!
                };
                score += base;
                if card.rank >= Rank::Queen {
                    if suit_len == 1 {
                        score -= if card.rank >= Rank::King {
                            2_800
                        } else {
                            2_000
                        };
                    } else if suit_len == 2 {
                        score -= 1_300;
                    } else if suit_len >= 5 {
                        score += 800;
                    }
                }
            }
        }
    }

    // 2. Heart guard danger: strictly non-positive so keeping high hearts (10♥..A♥)
    // can NEVER earn a net positive phantom cushion bonus.
    if rem_high_hearts > 0 {
        let unguarded = rem_high_hearts.saturating_sub(rem_low_hearts);
        score -= (unguarded as i32) * 2_400;
    }

    // 3. Unprotected minor-honor cluster penalty (multiple J..A with zero low escape cards).
    if rem_high_clubs >= 2 && rem_low_clubs == 0 {
        score -= (rem_high_clubs as i32 - 1) * 3_200;
    }
    if rem_high_diamonds >= 2 && rem_low_diamonds == 0 {
        score -= (rem_high_diamonds as i32 - 1) * 3_200;
    }

    // 4. Minor-suit void creation (classic expert play: free sloughs for Q♠ and high hearts!).
    let has_dump_ammo =
        has_qs || rem_high_hearts >= 2 || (has_as && !has_qs) || (has_ks && !has_qs);
    if created_diamond_void {
        score += 6_000;
        if has_dump_ammo {
            score += 1_500;
        }
        if eval.direction == PassingDirection::Left {
            score += 500;
        }
    } else if rem_counts[1] == 1 && eval.orig_counts[1] > 1 && rem_singleton_rank[1] <= 6 {
        score += 1_500;
    }

    if created_club_void {
        score += 5_200;
        if has_dump_ammo {
            // Trick 1 Clubs forbids sloughing penalties, so Club void dump-ammo value is smaller.
            score += 500;
        }
        if eval.direction == PassingDirection::Left {
            score += 500;
        }
    } else if rem_counts[0] == 1 && eval.orig_counts[0] > 1 && rem_singleton_rank[0] <= 6 {
        score += 1_200;
    }

    // Voiding Hearts is only a small bonus if we weren't throwing away low ducking hearts.
    if rem_counts[2] == 0 && eval.orig_counts[2] > 0 {
        score += 1_200;
    }

    // 5. Pass-direction nuance: passing 2♣ Left (`seat.next()`) puts us in 4th seat on Trick 1,
    // and LHO acts after us so well-guarded minor suits are safer when passing Left.
    let two_clubs = Card::new(Rank::Two, Suit::Clubs);
    if eval.direction == PassingDirection::Left && triple.contains(&two_clubs) {
        score += 600;
    }
    if eval.direction == PassingDirection::Left && (rem_counts[1] >= 4 || rem_counts[0] >= 4) {
        score += 400;
    }

    // 6. Scoreboard & leader targeting (ONLY when scores are non-tied; never on Round 1 0-0-0-0!).
    let passed_penalties: i32 = triple.iter().map(|c| c.penalty_value() as i32).sum();
    // Exclude low ducking hearts (2♥..=6♥) and 4+-guarded Q♠ from positive penalty-dumping
    // multipliers so scoreboard urgency doesn't throw away vital defensive assets.
    let targeted_penalties: i32 = triple
        .iter()
        .map(|c| {
            if c.is_queen_of_spades() {
                if spade_guards >= 4 { 0 } else { 13 }
            } else if c.suit == Suit::Hearts && c.rank >= Rank::Seven {
                1
            } else {
                0
            }
        })
        .sum();

    if eval.passing_to_kingmaker_target && passed_penalties > 0 {
        // Don't feed penalties to max_player near 100 when we trail min_player (kingmaking!).
        score -= passed_penalties * 1_400;
        if eval.snapshot.max_score + (passed_penalties as u32) >= 100 {
            score -= 10_000;
        }
    } else if targeted_penalties > 0 {
        if eval.passing_to_leader {
            let lead_gap = eval
                .my_score
                .saturating_sub(eval.snapshot.min_score)
                .min(40) as i32;
            score += targeted_penalties * (350 + (lead_gap / 10) * 100);
        }
        if eval.passing_to_bust_target {
            // We are in 1st place and max_player is >= 85/90: push them over 100 to win!
            score += targeted_penalties * 700;
        }
        if eval.my_score >= 75 {
            // Self-preservation near 100: extra urgency to shed dangerous points.
            score += targeted_penalties * 400;
        }
    }

    score
}

fn score_moon_pass(
    cards: &[Card],
    pass_idx: [usize; 3],
    _triple: &[Card; 3],
    eval: &PassEvalContext,
) -> i32 {
    let mut rem_counts = [0usize; 4];
    let mut rem_masks = [0u16; 4];
    for (idx, &card) in cards.iter().enumerate() {
        if idx == pass_idx[0] || idx == pass_idx[1] || idx == pass_idx[2] {
            continue;
        }
        let s_idx = suit_index(card.suit);
        rem_counts[s_idx] += 1;
        rem_masks[s_idx] |= 1u16 << card.rank.value();
    }

    let mut score: i32 = 0;

    // Sequence-aware moon evaluation of the remaining 10-card hand:
    // Keep genuine running winners in top-anchored suits (e.g. A-K-Q-J-10-9-8♦)
    // over isolated mid/high losers (e.g. J♣, 7♥).
    for (s_idx, suit) in [Suit::Clubs, Suit::Diamonds, Suit::Hearts, Suit::Spades]
        .into_iter()
        .enumerate()
    {
        let rem_len = rem_counts[s_idx];
        if rem_len == 0 {
            // Creating a void in a non-heart side suit eliminates losers cleanly.
            if suit != Suit::Hearts && eval.orig_counts[s_idx] > 0 {
                score += 4_000;
            }
            continue;
        }

        let mask = rem_masks[s_idx];
        let has_rank = |r: Rank| (mask & (1u16 << r.value())) != 0;
        let top3_gaps = [Rank::Ace, Rank::King, Rank::Queen]
            .iter()
            .filter(|&&r| !has_rank(r))
            .count();
        let top4_gaps = [Rank::Ace, Rank::King, Rank::Queen, Rank::Jack]
            .iter()
            .filter(|&&r| !has_rank(r))
            .count();
        let top5_gaps = [Rank::Ace, Rank::King, Rank::Queen, Rank::Jack, Rank::Ten]
            .iter()
            .filter(|&&r| !has_rank(r))
            .count();
        let long_running = rem_len >= 6
            && (top3_gaps == 0 || (top4_gaps <= 1 && (top5_gaps <= 1 || rem_len >= 7)));

        for rank in Rank::ORDERED {
            if !has_rank(rank) {
                continue;
            }
            let rank_val = rank.value() as i32;
            let higher_missing = Rank::ORDERED
                .iter()
                .filter(|&&r| r.value() > rank.value() && !has_rank(r))
                .count();
            let is_winner =
                higher_missing == 0 || (higher_missing == 1 && rem_len >= 4) || long_running;

            if is_winner {
                score += 6_500 + rank_val * 260;
                if suit == Suit::Hearts {
                    score += 1_500;
                }
            } else {
                // Loser card in remaining hand: strongly prefer passing losers away!
                // Slight preference to shed lower/non-heart losers over heart losers when tied.
                score -= 5_500 + (15 - rank_val) * 220;
                if suit == Suit::Hearts {
                    score += 1_200;
                }
            }

            if suit == Suit::Spades && rank == Rank::Queen {
                // Retain Q♠ for moon runs (especially alongside A♠/K♠ or spade length).
                score += 4_500;
            }
        }
    }

    score
}

fn suit_tally(cards: &[Card]) -> [usize; 4] {
    let mut counts = [0usize; 4];
    for card in cards {
        counts[suit_index(card.suit)] += 1;
    }
    counts
}

#[inline]
fn suit_index(suit: Suit) -> usize {
    match suit {
        Suit::Clubs => 0,
        Suit::Diamonds => 1,
        Suit::Hearts => 2,
        Suit::Spades => 3,
    }
}

fn compare_sorted_triples(a: &[Card; 3], b: &[Card; 3]) -> Ordering {
    for idx in 0..3 {
        let key_a = card_sort_key(a[idx]);
        let key_b = card_sort_key(b[idx]);
        match key_a.cmp(&key_b) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::tracker::UnseenTracker;
    use crate::bot::{BotContext, BotDifficulty};
    use hearts_core::model::card::Card;
    use hearts_core::model::hand::Hand;
    use hearts_core::model::passing::{PassingDirection, PassingState};
    use hearts_core::model::player::PlayerPosition;
    use hearts_core::model::rank::Rank;
    use hearts_core::model::round::{RoundPhase, RoundState};
    use hearts_core::model::score::ScoreBoard;
    use hearts_core::model::suit::Suit;

    fn build_round(
        seat: PlayerPosition,
        hand_cards: &[Card],
        passing_direction: PassingDirection,
    ) -> RoundState {
        let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
        hands[seat.index()] = Hand::with_cards(hand_cards.to_vec());
        let phase = RoundPhase::Passing(PassingState::new(passing_direction));
        RoundState::from_hands(hands, seat, passing_direction, phase)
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
    fn cautious_pass_drops_queen_of_spades() {
        let seat = PlayerPosition::North;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Five, Suit::Spades),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Nine, Suit::Clubs),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([20, 25, 30, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(picks.contains(&Card::new(Rank::Queen, Suit::Spades)));
    }

    #[test]
    fn round1_tied_zero_passes_bare_qs_to_north() {
        // West passing Left -> North on Round 1 (0-0-0-0 tie): MUST pass bare Q♠!
        let seat = PlayerPosition::West;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([0, 0, 0, 0]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            picks.contains(&Card::new(Rank::Queen, Suit::Spades)),
            "Round 1 must pass bare Q♠ to North, got {:?}",
            picks
        );
    }

    #[test]
    fn keeps_low_hearts_while_passing_minor_honors() {
        let seat = PlayerPosition::South;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Three, Suit::Spades),
            Card::new(Rank::Six, Suit::Spades),
            Card::new(Rank::Eight, Suit::Spades),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([0, 0, 0, 0]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(!picks.contains(&Card::new(Rank::Two, Suit::Hearts)));
        assert!(!picks.contains(&Card::new(Rank::Three, Suit::Hearts)));
        assert!(picks.contains(&Card::new(Rank::Ace, Suit::Diamonds)));
        assert!(picks.contains(&Card::new(Rank::King, Suit::Diamonds)));
        assert!(picks.contains(&Card::new(Rank::Queen, Suit::Diamonds)));
    }

    #[test]
    fn voids_three_card_diamond_suit_when_holding_qs() {
        let seat = PlayerPosition::North;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Five, Suit::Spades),
            Card::new(Rank::Eight, Suit::Spades),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([0, 0, 0, 0]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            picks.iter().all(|c| c.suit == Suit::Diamonds),
            "expected to void 3-card Diamonds while keeping guarded Q♠, got {:?}",
            picks
        );
    }

    #[test]
    fn keeps_qs_when_holding_four_low_spade_guards() {
        let seat = PlayerPosition::East;
        let passing = PassingDirection::Across;
        let hand = vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Six, Suit::Spades),
            Card::new(Rank::Nine, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Clubs),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([10, 12, 15, 18]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            !picks.contains(&Card::new(Rank::Queen, Suit::Spades)),
            "expected to keep Q♠ with 4 low spade guards, got {:?}",
            picks
        );
    }

    #[test]
    fn aggressive_pass_keeps_control_cards() {
        let seat = PlayerPosition::South;
        let passing = PassingDirection::Right;
        let hand = vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Eight, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([35, 36, 40, 38]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        for card in picks.iter() {
            assert_ne!(
                card.suit,
                Suit::Hearts,
                "should keep hearts when attempting moon"
            );
            assert!(
                !(card.suit == Suit::Spades
                    && (*card == Card::new(Rank::Ace, Suit::Spades)
                        || *card == Card::new(Rank::King, Suit::Spades))),
                "should retain spade control cards"
            );
        }
    }

    #[test]
    fn moon_hand_keeps_qs_ah_ad_and_passes_low_losers() {
        let seat = PlayerPosition::North;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Three, Suit::Diamonds),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([40, 10, 25, 30]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(!picks.contains(&Card::new(Rank::Queen, Suit::Spades)));
        assert!(!picks.contains(&Card::new(Rank::Ace, Suit::Hearts)));
        assert!(!picks.contains(&Card::new(Rank::Ace, Suit::Diamonds)));
        assert!(picks.contains(&Card::new(Rank::Two, Suit::Clubs)));
        assert!(picks.contains(&Card::new(Rank::Four, Suit::Clubs)));
        assert!(picks.contains(&Card::new(Rank::Three, Suit::Diamonds)));
    }

    #[test]
    fn pass_prefers_shedding_multiple_high_clubs() {
        // Updated: previously relied on the buggy -50,000 Q♠ refusal to North (min_player)
        // to avoid passing bare Q♠ and A♥. With bare Q♠/A♥ replaced by safe low cards,
        // verify PassPlanner breaks up an unguarded high-club cluster (A♣/K♣/Q♣/J♣).
        let seat = PlayerPosition::West;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Queen, Suit::Clubs),
            Card::new(Rank::Jack, Suit::Clubs),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Six, Suit::Spades),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([18, 24, 19, 26]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        let high_clubs = [
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Queen, Suit::Clubs),
        ];
        let shed_high_clubs = picks
            .iter()
            .filter(|card| high_clubs.contains(card))
            .count();
        assert!(
            shed_high_clubs >= 2,
            "expected at least two high clubs to be passed, got {:?}",
            picks
        );
    }

    #[test]
    fn pass_prefers_void_creation_for_short_suit() {
        let seat = PlayerPosition::East;
        let passing = PassingDirection::Across;
        let hand = vec![
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Ten, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Five, Suit::Spades),
            Card::new(Rank::Seven, Suit::Spades),
            Card::new(Rank::Nine, Suit::Spades),
            Card::new(Rank::Jack, Suit::Spades),
            Card::new(Rank::Three, Suit::Hearts),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([15, 22, 18, 20]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        let club_passes = picks.iter().filter(|card| card.suit == Suit::Clubs).count();
        assert_eq!(
            club_passes, 2,
            "expected full Club void (including 2♣), got {:?}",
            picks
        );
    }

    #[test]
    fn passes_ten_hearts_with_three_low_hearts_no_phantom_cushion() {
        // Previously, keeping 10♥ alongside 2♥,3♥,4♥ earned +5,700 cushion > -4,200 penalty!
        let seat = PlayerPosition::South;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([0, 0, 0, 0]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            picks.contains(&Card::new(Rank::Ten, Suit::Hearts)),
            "10♥ must be passed rather than kept for a phantom heart-cushion bonus, got {:?}",
            picks
        );
    }

    #[test]
    fn prefers_passing_two_clubs_left_not_right() {
        // 5 Clubs + 5 Diamonds + 3 low Hearts: no void/singleton distortion.
        // Keeping 2♣ is +150; 8♣ (-50), 7♣ (0), 7♦ (0) are the top 3 passes on Right,
        // whereas passing Left adds +600 for 2♣ (+450 net) so Left passes 2♣ and Right keeps it.
        let seat = PlayerPosition::North;
        let hand = vec![
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
        ];
        let scores = build_scores([0, 0, 0, 0]);
        let eval_dir = |dir| {
            let round = build_round(seat, &hand, dir);
            let mut tracker = UnseenTracker::new();
            tracker.reset_for_round(&round);
            let ctx = BotContext::new(
                seat,
                &round,
                scores,
                dir,
                &tracker,
                BotDifficulty::NormalHeuristic,
            );
            PassPlanner::choose(round.hand(seat), &ctx).unwrap()
        };
        let left_picks = eval_dir(PassingDirection::Left);
        let right_picks = eval_dir(PassingDirection::Right);
        assert!(
            left_picks.contains(&Card::new(Rank::Two, Suit::Clubs)),
            "passing Left should favor passing 2♣ to sit 4th on Trick 1, got {:?}",
            left_picks
        );
        assert!(
            !right_picks.contains(&Card::new(Rank::Two, Suit::Clubs)),
            "passing Right should NOT give 2♣ a Left-pass bonus, got {:?}",
            right_picks
        );
    }

    #[test]
    fn avoids_kingmaker_pass_to_max_player_near_100_when_trailing() {
        // North leads at 10, East is at 94 (max_player), South is 2nd at 40, West at 50.
        // South passing Right -> target is East (94)! Passing Q♠ busts East and hands win to North!
        let seat = PlayerPosition::South;
        let passing = PassingDirection::Right; // South.previous() == East (94)
        let hand = vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Seven, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([10, 94, 40, 50]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            !picks.contains(&Card::new(Rank::Queen, Suit::Spades)),
            "South (40) must NOT pass Q♠ to East (94) and kingmake North (10), got {:?}",
            picks
        );
    }

    #[test]
    fn sequence_aware_moon_pass_keeps_running_diamonds_over_isolated_losers() {
        let seat = PlayerPosition::South;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Jack, Suit::Diamonds),
            Card::new(Rank::Ten, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Seven, Suit::Hearts), // isolated heart loser
            Card::new(Rank::Jack, Suit::Clubs),   // isolated club loser
            Card::new(Rank::Four, Suit::Spades),  // isolated spade loser
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([10, 30, 50, 25]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            picks.contains(&Card::new(Rank::Jack, Suit::Clubs)),
            "should pass isolated J♣ loser, got {:?}",
            picks
        );
        assert!(
            picks.contains(&Card::new(Rank::Seven, Suit::Hearts)),
            "should pass isolated 7♥ loser over running 8♦/9♦ winners, got {:?}",
            picks
        );
        assert!(
            picks.contains(&Card::new(Rank::Four, Suit::Spades)),
            "should pass isolated 4♠ loser, got {:?}",
            picks
        );
    }
}
