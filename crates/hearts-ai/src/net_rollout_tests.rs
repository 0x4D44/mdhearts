use super::*;
use crate::knowledge::Knowledge;
use crate::sampler::Sampler;
use hearts_core::{Action, Card, Game, Rules};

fn variants() -> [Rules; 4] {
    [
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
    ]
}

fn bits(cards: Option<[Card; 3]>) -> u64 {
    cards.map_or(0, |p| p.iter().fold(0, |m, c| m | 1u64 << c.index()))
}

/// Plays whole random games; at every play decision compares the fast features of the
/// seat to move with `hearts_nn::encode` of its real `PlayerView`. The queen's taker is
/// tracked incrementally with `play_tracked`, as inside a rollout.
#[test]
fn sim_features_match_view_features_on_random_games() {
    let model = Model::shipped();
    let mut player = NetPlayer::shipped();
    let mut fast = vec![0.0; NUM_FEATURES];
    let mut checked = 0;
    for (vi, rules) in variants().into_iter().enumerate() {
        for seed in 0..6u64 {
            let mut g = Game::new(rules, seed * 31 + vi as u64);
            let mut rng = Rng64::new(seed + 100);
            let mut tracked: Option<(Sim, PublicInfo)> = None;
            while !g.is_over() {
                let seat = g.awaiting()[0];
                let view = g.view(seat);
                if !view.is_my_turn() {
                    let h = view.hand().to_vec();
                    let i = rng.index(h.len() - 3);
                    g.apply(Action::Pass {
                        seat,
                        cards: [h[i], h[i + 1], h[i + 2]],
                    })
                    .unwrap();
                    continue;
                }
                let round = g.round();
                let (sim, info) = tracked.get_or_insert_with(|| {
                    let mut info = PublicInfo::from_view(&view);
                    info.pass_cards = Seat::ALL.map(|s| bits(round.pass_of(s)));
                    (Sim::from_round(round), info)
                });
                assert_eq!(*sim, Sim::from_round(round));
                encode_sim(sim, info, &mut fast);
                assert_eq!(fast, hearts_nn::encode(&view), "seed {seed} rules {vi}");
                let want = model.best_play(&view);
                assert_eq!(player.choose(sim, info), want.index());
                checked += 1;
                // Mix network and random moves so positions are varied but realistic.
                let card = if rng.unit_f64() < 0.5 {
                    want
                } else {
                    let legal = view.legal_plays().to_vec();
                    legal[rng.index(legal.len())]
                };
                play_tracked(sim, info, card.index());
                let before = g.round_index();
                g.apply(Action::Play { seat, card }).unwrap();
                if g.round_index() != before || g.is_over() {
                    tracked = None;
                }
            }
        }
    }
    assert!(checked > 2000, "only {checked} positions checked");
}

/// In a world sampled for the searching seat, its own features equal those of its view,
/// and the pass knowledge derived from the view covers exactly its own pass and the
/// pass it received.
#[test]
fn sampled_worlds_keep_the_searching_seat_features() {
    let mut fast = vec![0.0; NUM_FEATURES];
    for seed in 0..40u64 {
        let mut g = Game::new(Rules::default(), seed);
        let mut rng = Rng64::new(seed);
        let stop = rng.index(40);
        let mut plays = 0;
        loop {
            let seat = g.awaiting()[0];
            let view = g.view(seat);
            if !view.is_my_turn() {
                let h = view.hand().to_vec();
                g.apply(Action::Pass {
                    seat,
                    cards: [h[0], h[5], h[12]],
                })
                .unwrap();
                continue;
            }
            if plays == stop {
                let info = PublicInfo::from_view(&view);
                let round = g.round();
                let me = seat.index();
                let from = view.direction().sender(seat).unwrap().index();
                for (s, &got) in info.pass_cards.iter().enumerate() {
                    let want = if s == me || s == from {
                        bits(round.pass_of(Seat::from_index(s)))
                    } else {
                        0
                    };
                    assert_eq!(got, want);
                }
                let k = Knowledge::from_view(&view);
                let sampler = Sampler::new(&k);
                for _ in 0..5 {
                    let world = view.world_with_hands(sampler.sample(&mut rng)).unwrap();
                    let sim = Sim::from_round(&world);
                    encode_sim(&sim, &info, &mut fast);
                    assert_eq!(fast, hearts_nn::encode(&view), "seed {seed}");
                }
                break;
            }
            let card = view.legal_plays().first().unwrap();
            g.apply(Action::Play { seat, card }).unwrap();
            plays += 1;
        }
    }
}

#[test]
fn network_rollouts_finish_and_search_is_deterministic() {
    let mut cfg = SearchConfig::hard();
    cfg.worlds = 6;
    cfg.rollout.policy = RolloutPolicy::Network;
    cfg.rollout.net_tricks = 3;
    let g = Game::new(
        Rules {
            passing: false,
            ..Rules::default()
        },
        8,
    );
    let mut g = g;
    // Advance a few tricks with the first legal card.
    for _ in 0..9 {
        let seat = g.awaiting()[0];
        let card = g.view(seat).legal_plays().first().unwrap();
        g.apply(Action::Play { seat, card }).unwrap();
    }
    let seat = g.awaiting()[0];
    let view = g.view(seat);
    let a = crate::search::search(&view, &cfg, &mut Rng64::new(1));
    let b = crate::search::search(&view, &cfg, &mut Rng64::new(1));
    assert_eq!(a, b);
    assert!(a.iter().all(|(c, _, _)| view.legal_plays().contains(*c)));
    let mut hcfg = SearchConfig::hard();
    hcfg.rollout = RolloutConfig::default();
    let heuristic = crate::search::search(&view, &hcfg, &mut Rng64::new(1));
    assert_eq!(heuristic.len(), a.len());
}

#[test]
fn hard_uses_network_rollouts_and_heuristic_is_selectable() {
    let c: SearchConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(c.rollout.policy, RolloutPolicy::Network);
    assert_eq!(RolloutConfig::default().policy, RolloutPolicy::Heuristic);
    let c: SearchConfig = serde_json::from_str(r#"{"rollout":{"policy":"heuristic"}}"#).unwrap();
    assert_eq!(c.rollout.policy, RolloutPolicy::Heuristic);
    let c: SearchConfig =
        serde_json::from_str(r#"{"rollout":{"policy":"network","net_tricks":2}}"#).unwrap();
    assert_eq!(c.rollout.policy, RolloutPolicy::Network);
    assert_eq!(c.rollout.net_seats, NetSeats::All);
    assert_eq!(c.rollout.net_tricks, 2);
}
