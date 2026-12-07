use super::*;
use crate::rng::Rng64;

fn cs(cards: &str) -> CardSet {
    cards
        .split_whitespace()
        .map(|c| c.parse::<Card>().unwrap())
        .collect()
}

/// Builds hands: seat N/E/S/W get the given cards, padded to 13 from the remaining deck
/// in index order (deterministic).
fn hands(spec: [&str; 4]) -> [CardSet; 4] {
    let mut h = spec.map(cs);
    let used = h.iter().fold(CardSet::EMPTY, |a, &b| a | b);
    let mut rest = CardSet::FULL - used;
    for hand in h.iter_mut() {
        while hand.len() < 13 {
            let c = rest.first().unwrap();
            rest.remove(c);
            hand.insert(c);
        }
    }
    h
}

fn playing(spec: [&str; 4]) -> Round {
    Round::from_hands(Rules::default(), PassDirection::Hold, hands(spec)).unwrap()
}

#[test]
fn deal_is_valid_and_two_of_clubs_leads() {
    let mut rng = Rng64::new(9);
    let r = Round::deal(Rules::default(), PassDirection::Hold, &mut rng);
    assert_eq!(r.phase(), Phase::Playing);
    let leader = r.to_play().unwrap();
    assert!(r.hand(leader).contains(Card::TWO_OF_CLUBS));
    assert_eq!(r.legal_plays(leader), CardSet::single(Card::TWO_OF_CLUBS));
}

#[test]
fn rejected_pass_changes_nothing() {
    let mut rng = Rng64::new(3);
    let mut r = Round::deal(Rules::default(), PassDirection::Left, &mut rng);
    let before = r.clone();
    let c = r.hand(Seat::North).first().unwrap();
    assert_eq!(
        r.submit_pass(Seat::North, [c, c, c]),
        Err(RuleError::DuplicatePassCard)
    );
    let foreign = r.hand(Seat::East).first().unwrap();
    let mine = r.hand(Seat::North).to_vec();
    assert!(matches!(
        r.submit_pass(Seat::North, [mine[0], mine[1], foreign]),
        Err(RuleError::CardNotInHand { .. })
    ));
    assert_eq!(r, before);
}

#[test]
fn passes_resolve_in_each_direction() {
    for dir in [
        PassDirection::Left,
        PassDirection::Right,
        PassDirection::Across,
    ] {
        let mut rng = Rng64::new(11);
        let mut r = Round::deal(Rules::default(), dir, &mut rng);
        let picks: Vec<[Card; 3]> = Seat::ALL
            .iter()
            .map(|&s| {
                let v = r.hand(s).to_vec();
                [v[0], v[5], v[12]]
            })
            .collect();
        for s in Seat::ALL {
            r.submit_pass(s, picks[s.index()]).unwrap();
            if s != Seat::West {
                assert_eq!(r.phase(), Phase::Passing);
            }
        }
        assert_eq!(r.phase(), Phase::Playing);
        for s in Seat::ALL {
            let to = dir.receiver(s).unwrap();
            for c in picks[s.index()] {
                assert!(r.hand(to).contains(c));
                assert!(!r.hand(s).contains(c));
            }
            assert_eq!(r.hand(s).len(), 13);
        }
    }
}

#[test]
fn hold_round_skips_passing() {
    let r = playing(["", "", "", ""]);
    assert_eq!(r.phase(), Phase::Playing);
    let mut r2 = r.clone();
    assert_eq!(
        r2.submit_pass(Seat::North, [Card::TWO_OF_CLUBS; 3]),
        Err(RuleError::NotPassing)
    );
}

#[test]
fn must_follow_suit_and_rejected_play_is_atomic() {
    // North holds 2C; East has clubs.
    let mut r = playing(["2C", "3C AH", "", ""]);
    r.play(Seat::North, Card::TWO_OF_CLUBS).unwrap();
    let before = r.clone();
    let err = r.play(Seat::East, "AH".parse().unwrap()).unwrap_err();
    assert!(matches!(err, RuleError::IllegalPlay { .. }));
    assert_eq!(r, before);
    assert!(matches!(
        r.play(Seat::South, "3C".parse().unwrap()),
        Err(RuleError::NotYourTurn { .. })
    ));
}

#[test]
fn no_points_on_first_trick_unless_forced() {
    // East has no clubs but holds a safe diamond: hearts and queen are illegal.
    let east = "2D 3D AH KH QH JH TH 9H 8H 7H 6H 5H QS";
    let r0 = playing(["2C", east, "", ""]);
    let mut r = r0.clone();
    r.play(Seat::North, Card::TWO_OF_CLUBS).unwrap();
    assert_eq!(r.legal_plays(Seat::East), cs("2D 3D"));

    // East holds only hearts and the queen: hearts are allowed, the queen is not.
    let east = "AH KH QH JH TH 9H 8H 7H 6H 5H 4H 3H QS";
    let mut r = playing(["2C", east, "", ""]);
    r.play(Seat::North, Card::TWO_OF_CLUBS).unwrap();
    assert_eq!(
        r.legal_plays(Seat::East),
        r.hand(Seat::East).of_suit(Suit::Hearts)
    );

    // With the rule relaxed, anything goes.
    let rules = Rules {
        points_on_first_trick: true,
        ..Rules::default()
    };
    let east = "2D 3D AH KH QH JH TH 9H 8H 7H 6H 5H QS";
    let mut r = Round::from_hands(rules, PassDirection::Hold, hands(["2C", east, "", ""])).unwrap();
    r.play(Seat::North, Card::TWO_OF_CLUBS).unwrap();
    assert_eq!(r.legal_plays(Seat::East).len(), 13);
}

#[test]
fn hearts_cannot_lead_until_broken_unless_only_hearts() {
    let mut rng = Rng64::new(21);
    let mut r = Round::deal(Rules::default(), PassDirection::Hold, &mut rng);
    // Play the first trick by lowest legal cards (a dealt hand never has to break hearts
    // on the first trick unless it holds only penalty cards).
    for _ in 0..4 {
        let s = r.to_play().unwrap();
        let c = r.legal_plays(s).first().unwrap();
        r.play(s, c).unwrap();
    }
    let leader = r.to_play().unwrap();
    let legal = r.legal_plays(leader);
    if !r.hearts_broken() && r.hand(leader).iter().any(|c| !c.is_heart()) {
        assert!(legal.of_suit(Suit::Hearts).is_empty());
    }

    // A hand of only hearts may lead hearts before they are broken.
    let only_hearts = Round::from_parts(
        Rules::default(),
        PassDirection::Hold,
        Phase::Playing,
        [cs("AH KH"), cs("2C 3C"), cs("2D 3D"), cs("2S 3S")],
        [None; 4],
        Trick::new(Seat::North),
        vec![Trick::new(Seat::North); 11],
        [CardSet::EMPTY; 4],
        CardSet::EMPTY,
        false,
    );
    assert_eq!(only_hearts.legal_plays(Seat::North), cs("AH KH"));
}

#[test]
fn queen_breaks_hearts_only_when_enabled() {
    let make = |qbh: bool| {
        let rules = Rules {
            queen_breaks_hearts: qbh,
            ..Rules::default()
        };
        let mut r = Round::from_parts(
            rules,
            PassDirection::Hold,
            Phase::Playing,
            [cs("2D"), cs("QS"), cs("3D"), cs("4D")],
            [None; 4],
            Trick::new(Seat::North),
            vec![Trick::new(Seat::North); 12],
            [CardSet::EMPTY; 4],
            CardSet::EMPTY,
            false,
        );
        r.play(Seat::North, "2D".parse().unwrap()).unwrap();
        r.play(Seat::East, Card::QUEEN_OF_SPADES).unwrap();
        r.hearts_broken()
    };
    assert!(!make(false));
    assert!(make(true));
}

fn play_out(r: &mut Round) {
    while let Some(s) = r.to_play() {
        let c = r.legal_plays(s).first().unwrap();
        r.play(s, c).unwrap();
    }
}

#[test]
fn full_round_scores_26() {
    let mut rng = Rng64::new(5);
    let mut r = Round::deal(Rules::default(), PassDirection::Hold, &mut rng);
    play_out(&mut r);
    assert!(r.is_complete());
    let s = r.score();
    let total: i32 = s.taken.iter().sum();
    assert_eq!(total, 26);
    if s.moon.is_none() {
        assert_eq!(s.awarded, s.taken);
    }
    assert_eq!(r.completed_tricks().len(), 13);
}

fn moon_round(rules: Rules) -> Round {
    let mut taken = [CardSet::EMPTY; 4];
    taken[1] = CardSet::suit(Suit::Hearts) | CardSet::single(Card::QUEEN_OF_SPADES);
    taken[2] = CardSet::single(Card::JACK_OF_DIAMONDS);
    Round::from_parts(
        rules,
        PassDirection::Hold,
        Phase::Complete,
        [CardSet::EMPTY; 4],
        [None; 4],
        Trick::new(Seat::North),
        vec![],
        taken,
        CardSet::FULL,
        true,
    )
}

#[test]
fn moon_scoring_variants() {
    let s = moon_round(Rules::default()).score();
    assert_eq!(s.moon, Some(Seat::East));
    assert_eq!(s.awarded, [26, 0, 26, 26]);
    let s = moon_round(Rules {
        moon: MoonScoring::SubtractFromShooter,
        ..Rules::default()
    })
    .score();
    assert_eq!(s.awarded, [0, -26, 0, 0]);
    let s = moon_round(Rules {
        jack_of_diamonds: true,
        ..Rules::default()
    })
    .score();
    assert_eq!(s.awarded, [26, 0, 16, 26]);
    assert_eq!(s.taken, [0, 26, -10, 0]);
}
