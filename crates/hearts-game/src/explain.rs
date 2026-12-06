//! Plain-language explanations for hint moves, used when a bot gives no reason itself.

use hearts_core::{Card, CardSet, PlayerView, Rank, Suit};

/// A short label such as `"Q♠"` or `"10♥"`.
pub fn card_label(card: Card) -> String {
    let rank = match card.rank {
        Rank::Ten => "10".to_string(),
        r => r.letter().to_string(),
    };
    format!("{rank}{}", card.suit.symbol())
}

/// Labels for several cards, e.g. `"Q♠, A♥ and 2♣"`.
pub fn cards_label(cards: &[Card]) -> String {
    let labels: Vec<String> = cards.iter().map(|&c| card_label(c)).collect();
    match labels.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

pub fn suit_name(suit: Suit) -> &'static str {
    match suit {
        Suit::Clubs => "clubs",
        Suit::Diamonds => "diamonds",
        Suit::Spades => "spades",
        Suit::Hearts => "hearts",
    }
}

fn singular(suit: Suit) -> &'static str {
    match suit {
        Suit::Clubs => "club",
        Suit::Diamonds => "diamond",
        Suit::Spades => "spade",
        Suit::Hearts => "heart",
    }
}

/// Why playing `card` is reasonable in `view`.
pub fn explain_play(view: &PlayerView, card: Card) -> String {
    let trick = view.current_trick();
    let label = card_label(card);
    let legal = view.legal_plays();
    if legal.len() == 1 {
        return format!("{label} is your only legal card.");
    }
    let Some(lead) = trick.lead_suit() else {
        return explain_lead(view, card);
    };
    let points: i32 = trick.cards().penalty() as i32;
    let Some((winner, winning)) = trick.current_winner() else {
        return format!("Play {label}.");
    };
    if card.suit == lead {
        if card.rank < winning.rank {
            if points > 0 {
                format!(
                    "Play under the {} so you don't take the {points} points in this trick.",
                    card_label(winning)
                )
            } else {
                format!(
                    "Duck under the {} and let someone else take the trick.",
                    card_label(winning)
                )
            }
        } else if trick.len() == 3 && points == 0 {
            format!(
                "You play last and the trick is clean, so win it with {label} and shed a high {}.",
                singular(lead)
            )
        } else if legal.iter().all(|c| c.rank > winning.rank) {
            let follow = legal.of_suit(lead);
            let w = card_label(winning);
            if follow.last() == Some(card) {
                format!(
                    "You can't duck the {w}, so win with your highest {} and keep low cards for later.",
                    singular(lead)
                )
            } else if follow.first() == Some(card) {
                format!("You can't duck the {w}; {label} wins it as cheaply as possible.")
            } else {
                format!("You can't duck the {w}; win the trick with {label}.")
            }
        } else {
            format!("Take control with {label}.")
        }
    } else if card.is_queen_of_spades() {
        format!(
            "You're out of {}: dump the Q♠ on {winner}!",
            suit_name(lead)
        )
    } else if card.is_heart() {
        format!(
            "You're out of {}, so unload the {label} — a heart someone else must take.",
            suit_name(lead)
        )
    } else if card.rank >= Rank::Queen {
        format!(
            "You're out of {}: discard the dangerous {label} while it's safe.",
            suit_name(lead)
        )
    } else {
        let left = view.hand().count_suit(card.suit);
        if left == 1 {
            format!(
                "You're out of {}: discard {label} to void {} too.",
                suit_name(lead),
                suit_name(card.suit)
            )
        } else {
            format!("You're out of {}: discard {label}.", suit_name(lead))
        }
    }
}

fn explain_lead(view: &PlayerView, card: Card) -> String {
    let label = card_label(card);
    if card == Card::TWO_OF_CLUBS {
        return "The 2♣ opens the first trick.".to_string();
    }
    let queen_out = view.unseen().contains(Card::QUEEN_OF_SPADES);
    if card.suit == Suit::Spades && card.rank < Rank::Queen && queen_out {
        return format!("Lead the {label} to flush out the Q♠ safely.");
    }
    if card.rank <= Rank::Six {
        return format!(
            "Lead a low {} — someone else will most likely win the trick.",
            singular(card.suit)
        );
    }
    let count = view.hand().count_suit(card.suit);
    if count <= 2 {
        return format!(
            "Lead {label} to run your short {} and create a void.",
            suit_name(card.suit)
        );
    }
    format!("Lead {label}: it is the safest lead in your hand.")
}

/// Why passing `cards` is reasonable.
pub fn explain_pass(view: &PlayerView, cards: &[Card]) -> String {
    let set: CardSet = cards.iter().collect();
    let mut reasons: Vec<String> = Vec::new();
    if set.contains(Card::QUEEN_OF_SPADES) {
        reasons.push("get rid of the Q♠".to_string());
    }
    let high_spades: Vec<Card> = set
        .of_suit(Suit::Spades)
        .iter()
        .filter(|c| c.rank > Rank::Queen)
        .collect();
    if !high_spades.is_empty() {
        reasons.push(format!(
            "shed {} that could catch the queen",
            cards_label(&high_spades)
        ));
    }
    let high_hearts = set
        .of_suit(Suit::Hearts)
        .iter()
        .filter(|c| c.rank >= Rank::Ten)
        .count();
    if high_hearts > 0 {
        reasons.push(if high_hearts == 1 {
            "lose a high heart".to_string()
        } else {
            "lose high hearts".to_string()
        });
    }
    let remaining = view.hand() - set;
    for suit in [Suit::Clubs, Suit::Diamonds] {
        if view.hand().has_suit(suit) && !remaining.has_suit(suit) {
            reasons.push(format!("void yourself in {}", suit_name(suit)));
        }
    }
    if reasons.is_empty() {
        reasons.push("pass your most dangerous high cards".to_string());
    }
    format!("Pass {}: {}.", cards_label(cards), reasons.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{PassDirection, Round, Rules, Seat};

    fn c(s: &str) -> Card {
        s.parse().unwrap()
    }

    #[test]
    fn labels() {
        assert_eq!(card_label(c("QS")), "Q♠");
        assert_eq!(card_label(c("TH")), "10♥");
        assert_eq!(cards_label(&[c("QS"), c("AH"), c("2C")]), "Q♠, A♥ and 2♣");
        assert_eq!(cards_label(&[c("QS")]), "Q♠");
    }

    #[test]
    fn explains_pass_and_first_lead() {
        let mut rng = hearts_core::Rng64::new(4);
        let round = Round::deal(Rules::default(), PassDirection::Left, &mut rng);
        let view = PlayerView::of_round(Seat::South, &round);
        let hand = view.hand().to_vec();
        let text = explain_pass(&view, &hand[10..13]);
        assert!(text.starts_with("Pass "), "{text}");
        let hold = Round::deal(Rules::default(), PassDirection::Hold, &mut rng);
        let leader = Seat::ALL
            .into_iter()
            .find(|&s| hold.hand(s).contains(Card::TWO_OF_CLUBS))
            .unwrap();
        let v = PlayerView::of_round(leader, &hold);
        assert!(explain_play(&v, Card::TWO_OF_CLUBS).contains("2♣"));
    }
}
