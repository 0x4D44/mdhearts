//! Cross-level tests: legality, determinism and robustness over many games.

use hearts_ai::arena::{BotFactory, play_duplicate, play_game};
use hearts_ai::{AiConfig, Bot, Difficulty, SearchConfig, make_bot, make_bot_with};
use hearts_core::{Action, Game, MoonScoring, Rules};

/// A small search budget so debug-mode tests stay fast.
fn quick_search() -> AiConfig {
    AiConfig::Search(SearchConfig {
        worlds: 6,
        pass_worlds: 4,
        pass_candidates: 4,
        ..SearchConfig::hard()
    })
}

fn configs() -> Vec<AiConfig> {
    vec![
        AiConfig::Random,
        AiConfig::for_difficulty(Difficulty::Easy),
        AiConfig::Heuristic(Default::default()),
        AiConfig::for_difficulty(Difficulty::Medium),
        quick_search(),
    ]
}

/// Every bot only ever returns legal cards and legal passes (checked by the engine),
/// across rule variants, and games always finish.
#[test]
fn mixed_tables_play_legal_games_under_all_rule_variants() {
    let variants = [
        Rules::default(),
        Rules {
            queen_breaks_hearts: true,
            jack_of_diamonds: true,
            ..Rules::default()
        },
        Rules {
            points_on_first_trick: true,
            moon: MoonScoring::SubtractFromShooter,
            ..Rules::default()
        },
        Rules {
            passing: false,
            target_score: 50,
            ..Rules::default()
        },
    ];
    let cfgs = configs();
    for (vi, rules) in variants.into_iter().enumerate() {
        for seed in 0..3u64 {
            let mut bots: [Box<dyn Bot>; 4] = std::array::from_fn(|s| {
                make_bot_with(
                    &cfgs[(s + seed as usize + vi) % cfgs.len()],
                    seed * 10 + s as u64,
                )
            });
            let stats = play_game(rules, seed + 100 * vi as u64, &mut bots, None, 300);
            assert!(!stats.capped, "variant {vi} seed {seed} did not finish");
            let replay = Game::from_record(&stats.record).expect("record replays");
            assert!(replay.is_over());
            assert_eq!(replay.scores(), stats.final_scores);
        }
    }
}

/// Decisions are a pure function of the view and the seed.
#[test]
fn bots_are_deterministic() {
    for cfg in configs() {
        let f: BotFactory = &|s| make_bot_with(&cfg, s);
        let a = play_duplicate(
            Rules::default(),
            42,
            f,
            &|s| make_bot_with(&AiConfig::Heuristic(Default::default()), s),
            None,
            60,
        );
        let b = play_duplicate(
            Rules::default(),
            42,
            f,
            &|s| make_bot_with(&AiConfig::Heuristic(Default::default()), s),
            None,
            60,
        );
        assert_eq!(a, b, "{} is not deterministic", cfg.name());
    }
}

/// The ranked list in a decision contains the chosen card and only legal cards.
#[test]
fn decisions_rank_legal_cards() {
    let mut g = Game::new(Rules::default(), 5);
    let mut bots: Vec<Box<dyn Bot>> = vec![
        make_bot_with(&AiConfig::Heuristic(Default::default()), 1),
        make_bot_with(&quick_search(), 2),
        make_bot(Difficulty::Easy, 3),
        make_bot_with(&quick_search(), 4),
    ];
    let mut plays = 0;
    while !g.is_over() && plays < 200 {
        let seat = g.awaiting()[0];
        let v = g.view(seat);
        let bot = &mut bots[seat.index()];
        let a = if v.is_my_turn() {
            let d = bot.decide_play(&v);
            assert!(v.legal_plays().contains(d.card));
            for (c, _) in &d.ranked {
                assert!(v.legal_plays().contains(*c));
            }
            if !d.ranked.is_empty() {
                assert_eq!(d.ranked[0].0, d.card);
            }
            plays += 1;
            Action::Play { seat, card: d.card }
        } else {
            Action::Pass {
                seat,
                cards: bot.choose_pass(&v),
            }
        };
        g.apply(a).unwrap();
    }
}

/// Many fast games with the cheap bots: no panics, every game ends.
#[test]
fn no_panics_over_many_games() {
    let cfgs = [
        AiConfig::Random,
        AiConfig::for_difficulty(Difficulty::Easy),
        AiConfig::Heuristic(Default::default()),
        AiConfig::for_difficulty(Difficulty::Medium),
    ];
    for seed in 0..60u64 {
        let mut bots: [Box<dyn Bot>; 4] = std::array::from_fn(|s| {
            make_bot_with(&cfgs[(s + seed as usize) % cfgs.len()], seed + s as u64)
        });
        let stats = play_game(Rules::default(), seed, &mut bots, None, 300);
        assert!(!stats.capped);
    }
}

/// With an overwhelming hand the search bot shoots the moon.
#[test]
fn search_bot_shoots_with_a_dominant_hand() {
    use hearts_core::{Card, CardSet, PassDirection, PlayerView, Round, Seat};
    let north: CardSet = [
        "AH", "KH", "QH", "JH", "TH", "9H", "8H", "7H", "AS", "KS", "QS", "AC", "KC",
    ]
    .iter()
    .map(|c| c.parse::<Card>().unwrap())
    .collect();
    let mut rest: Vec<Card> = (CardSet::FULL - north).to_vec();
    let mut rng = hearts_core::Rng64::new(9);
    rng.shuffle(&mut rest);
    let mut hands = [north, CardSet::EMPTY, CardSet::EMPTY, CardSet::EMPTY];
    for (i, c) in rest.into_iter().enumerate() {
        hands[1 + i % 3].insert(c);
    }
    let mut round = Round::from_hands(Rules::default(), PassDirection::Hold, hands).unwrap();
    let hard = AiConfig::Search(SearchConfig {
        worlds: 30,
        ..SearchConfig::hard()
    });
    let mut bots: Vec<Box<dyn Bot>> = vec![
        make_bot_with(&hard, 1),
        make_bot_with(&AiConfig::Heuristic(Default::default()), 2),
        make_bot_with(&AiConfig::Heuristic(Default::default()), 3),
        make_bot_with(&AiConfig::Heuristic(Default::default()), 4),
    ];
    while !round.is_complete() {
        let seat = round.to_play().unwrap();
        let v = PlayerView::of_round(seat, &round);
        let d = bots[seat.index()].decide_play(&v);
        round.play(seat, d.card).unwrap();
    }
    assert_eq!(round.score().moon, Some(Seat::North));
}
