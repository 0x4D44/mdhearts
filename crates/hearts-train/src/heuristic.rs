//! A self-contained rule-based Hearts player, used as the initial teacher, as the
//! opponent field before the `hearts-ai` bots are available, and as the rollout policy of
//! the PIMC teacher. Its play function works on a light [`Ctx`] that can be built from a
//! [`PlayerView`] or straight from a determinized [`Round`] (no cloning in rollouts).

use hearts_ai::{Bot, Decision};
use hearts_core::{Card, CardSet, PlayerView, Rank, Round, Seat, Suit, Trick};

/// What the rule-based policy needs to choose a play.
#[derive(Debug, Clone, Copy)]
pub struct Ctx<'a> {
    pub hand: CardSet,
    pub legal: CardSet,
    pub trick: &'a Trick,
    /// Cards held by others or not yet played, from this seat's point of view.
    pub unseen: CardSet,
}

impl<'a> Ctx<'a> {
    pub fn from_view(view: &'a PlayerView) -> Ctx<'a> {
        Ctx {
            hand: view.hand(),
            legal: view.legal_plays(),
            trick: view.current_trick(),
            unseen: view.unseen(),
        }
    }

    /// Context for `seat` in a full-information round (used inside rollouts; it only
    /// uses the seat's own hand and public information).
    pub fn from_round(round: &'a Round, seat: Seat) -> Ctx<'a> {
        let hand = round.hand(seat);
        Ctx {
            hand,
            legal: round.legal_plays(seat),
            trick: round.current_trick(),
            unseen: (CardSet::FULL - hand) - round.played(),
        }
    }
}

fn is_spade_high(c: Card) -> bool {
    c.suit == Suit::Spades && c.rank > Rank::Queen
}

/// Chooses three cards to pass.
pub fn choose_pass(hand: CardSet) -> [Card; 3] {
    let spades = hand.of_suit(Suit::Spades);
    let low_spades = spades.iter().filter(|c| c.rank < Rank::Queen).count();
    let has_queen = hand.contains(Card::QUEEN_OF_SPADES);
    let mut scored: Vec<(f32, Card)> = hand
        .iter()
        .map(|c| {
            let r = c.rank.value() as f32;
            let len = hand.count_suit(c.suit) as f32;
            let s = match c.suit {
                Suit::Spades if c.rank == Rank::Queen => {
                    if low_spades >= 4 {
                        5.0
                    } else {
                        100.0
                    }
                }
                Suit::Spades if c.rank > Rank::Queen => {
                    if low_spades >= 4 && !has_queen {
                        8.0 + r * 0.1
                    } else {
                        80.0 + r
                    }
                }
                Suit::Spades => r * 0.3,
                Suit::Hearts => {
                    if c.rank >= Rank::Ten {
                        40.0 + r
                    } else {
                        r * 0.5
                    }
                }
                _ => r + if len <= 3.0 { 12.0 - 2.0 * len } else { 0.0 },
            };
            (s, c)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)));
    [scored[0].1, scored[1].1, scored[2].1]
}

/// Chooses a card to play.
pub fn choose_play(ctx: &Ctx) -> Card {
    let legal = ctx.legal;
    assert!(!legal.is_empty(), "no legal plays");
    if legal.len() == 1 {
        return legal.first().expect("one card");
    }
    let queen_out = ctx.unseen.contains(Card::QUEEN_OF_SPADES);
    match ctx.trick.lead_suit() {
        None => lead(ctx, queen_out),
        Some(suit) if ctx.hand.has_suit(suit) => follow(ctx, suit, queen_out),
        Some(_) => discard(ctx, queen_out),
    }
}

fn lead(ctx: &Ctx, queen_out: bool) -> Card {
    let mut best = (f32::INFINITY, Card::TWO_OF_CLUBS);
    for c in ctx.legal {
        let suit_unseen = ctx.unseen.of_suit(c.suit);
        let n = suit_unseen.len() as f32;
        let higher = suit_unseen.iter().filter(|u| u.rank > c.rank).count() as f32;
        // Rough chance this card ends up winning the trick.
        let risk = if n == 0.0 { 1.0 } else { 1.0 - higher / n };
        let mut cost = risk * 2.0;
        match c.suit {
            Suit::Hearts => cost += 0.5 + risk * 3.0,
            Suit::Spades => {
                if c == Card::QUEEN_OF_SPADES {
                    cost += 13.0 * risk + 2.0;
                } else if queen_out && c.rank > Rank::Queen {
                    cost += 13.0 * risk + 3.0;
                } else if queen_out && !ctx.hand.contains(Card::QUEEN_OF_SPADES) {
                    cost -= 0.6; // fish for the queen
                }
            }
            _ => {}
        }
        if n == 0.0 {
            cost += 3.0; // everyone else is void: they will dump points on us
        }
        cost += ctx.hand.count_suit(c.suit) as f32 * 0.03;
        if cost < best.0 {
            best = (cost, c);
        }
    }
    best.1
}

fn follow(ctx: &Ctx, suit: Suit, queen_out: bool) -> Card {
    let legal = ctx.legal;
    let (_, win) = ctx.trick.current_winner().expect("trick has a lead");
    let ducks: CardSet = legal.iter().filter(|c| c.rank < win.rank).collect();
    if let Some(c) = ducks.last() {
        return c; // highest card that still loses
    }
    let last = ctx.trick.len() == 3;
    let points = ctx.trick.penalty();
    let non_queen = legal - CardSet::single(Card::QUEEN_OF_SPADES);
    if last {
        // We win regardless: shed the highest card, but never hand ourselves the queen.
        return non_queen.last().or(legal.last()).expect("legal");
    }
    let left_to_play = 3 - ctx.trick.len();
    let plentiful = ctx.unseen.count_suit(suit) > 2 * left_to_play;
    let spade_danger = suit == Suit::Spades && queen_out;
    if suit != Suit::Hearts && points == 0 && plentiful && !spade_danger {
        non_queen.last().or(legal.last()).expect("legal")
    } else {
        non_queen.first().or(legal.first()).expect("legal")
    }
}

fn discard(ctx: &Ctx, queen_out: bool) -> Card {
    let mut best = (f32::NEG_INFINITY, Card::TWO_OF_CLUBS);
    for c in ctx.legal {
        let r = c.rank.value() as f32;
        let s = if c == Card::QUEEN_OF_SPADES {
            100.0
        } else if is_spade_high(c) && queen_out {
            50.0 + r
        } else if c.suit == Suit::Hearts {
            20.0 + r
        } else {
            r + (13.0 - ctx.hand.count_suit(c.suit) as f32) * 0.5
        };
        if s > best.0 {
            best = (s, c);
        }
    }
    best.1
}

/// The rule-based player as a [`Bot`].
#[derive(Debug, Clone, Default)]
pub struct HeuristicBot;

impl Bot for HeuristicBot {
    fn name(&self) -> &str {
        "Heuristic"
    }

    fn choose_pass(&mut self, view: &PlayerView) -> [Card; 3] {
        choose_pass(view.hand())
    }

    fn decide_play(&mut self, view: &PlayerView) -> Decision {
        Decision::simple(choose_play(&Ctx::from_view(view)))
    }
}

/// Plays the lowest legal card (v1's "first legal" reference bot).
#[derive(Debug, Clone, Default)]
pub struct FirstLegalBot;

impl Bot for FirstLegalBot {
    fn name(&self) -> &str {
        "FirstLegal"
    }

    fn choose_pass(&mut self, view: &PlayerView) -> [Card; 3] {
        let v = view.hand().to_vec();
        [v[0], v[1], v[2]]
    }

    fn decide_play(&mut self, view: &PlayerView) -> Decision {
        Decision::simple(view.legal_plays().first().expect("legal play"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cs(s: &str) -> CardSet {
        s.split_whitespace()
            .map(|c| c.parse::<Card>().unwrap())
            .collect()
    }

    #[test]
    fn passes_unprotected_queen_and_high_spades() {
        let hand = cs("QS AS 3S 2C 3C 4C 5C 6C 7D 8D 9D 2H 3H");
        let p = choose_pass(hand);
        assert!(p.contains(&Card::QUEEN_OF_SPADES));
        assert!(p.contains(&"AS".parse().unwrap()));
    }

    #[test]
    fn dumps_queen_when_void() {
        // North holds every club; East holds the queen and twelve diamonds.
        let north = CardSet::suit(Suit::Clubs);
        let east =
            (CardSet::suit(Suit::Diamonds) - cs("AD")) | CardSet::single(Card::QUEEN_OF_SPADES);
        let mut rest = (CardSet::FULL - north) - east;
        let south: CardSet = rest.iter().take(13).collect();
        rest = rest - south;
        let rules = hearts_core::Rules {
            passing: false,
            ..Default::default()
        };
        let mut r = Round::from_hands(
            rules,
            hearts_core::PassDirection::Hold,
            [north, east, south, rest],
        )
        .unwrap();
        for _ in 0..5 {
            let seat = r.to_play().unwrap();
            if seat == Seat::East && !r.is_first_trick() {
                break;
            }
            let c = r.legal_plays(seat).first().unwrap();
            r.play(seat, c).unwrap();
        }
        assert_eq!(r.to_play(), Some(Seat::East));
        assert_eq!(
            choose_play(&Ctx::from_round(&r, Seat::East)),
            Card::QUEEN_OF_SPADES
        );
    }

    #[test]
    fn ducks_under_the_winner() {
        let mut r = Round::from_hands(
            hearts_core::Rules {
                passing: false,
                ..Default::default()
            },
            hearts_core::PassDirection::Hold,
            [
                cs("2C 3C 4C 5C 6C 7C 8C 9C TC JC QC KC AC"),
                cs("2D 3D 4D 5D 6D 7D 8D 9D TD JD QD KD AD"),
                cs("2S 3S 4S 5S 6S 7S 8S 9S TS JS QS KS AS"),
                CardSet::suit(Suit::Hearts),
            ],
        )
        .unwrap();
        assert_eq!(
            choose_play(&Ctx::from_round(&r, Seat::North)),
            Card::TWO_OF_CLUBS
        );
        r.play(Seat::North, Card::TWO_OF_CLUBS).unwrap();
        // East is void in clubs on the first trick: no points allowed, sheds a high diamond.
        let c = choose_play(&Ctx::from_round(&r, Seat::East));
        assert_eq!(c.suit, Suit::Diamonds);
    }
}
