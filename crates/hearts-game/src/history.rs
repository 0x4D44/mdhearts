//! Read-only summaries for history and score panels.

use hearts_core::{Card, Game, PassDirection, Rules, Seat, Trick};
use serde::{Deserialize, Serialize};

/// One completed trick, ready for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrickRecord {
    pub round_index: u32,
    /// 1-based trick number within the round.
    pub number: usize,
    pub leader: Seat,
    /// Plays in order, starting with the leader.
    pub plays: Vec<(Seat, Card)>,
    pub winner: Seat,
    /// Points in the trick under the game's rules (the jack of diamonds counts −10).
    pub points: i32,
}

impl TrickRecord {
    pub fn from_trick(
        round_index: u32,
        number: usize,
        trick: &Trick,
        rules: &Rules,
    ) -> Option<TrickRecord> {
        let winner = trick.winner()?;
        Some(TrickRecord {
            round_index,
            number,
            leader: trick.leader(),
            plays: trick.plays().collect(),
            winner,
            points: trick_points(trick, rules),
        })
    }

    pub fn card_of(&self, seat: Seat) -> Option<Card> {
        self.plays.iter().find(|(s, _)| *s == seat).map(|(_, c)| *c)
    }
}

/// Points in a trick under `rules`.
pub fn trick_points(trick: &Trick, rules: &Rules) -> i32 {
    let mut p = trick.penalty() as i32;
    if rules.jack_of_diamonds && trick.cards().contains(Card::JACK_OF_DIAMONDS) {
        p -= 10;
    }
    p
}

/// Completed tricks of round `round_index` (finished rounds or the current one).
pub fn tricks_of_round(game: &Game, round_index: u32) -> Vec<TrickRecord> {
    let rules = game.rules();
    let tricks: &[Trick] = if round_index == game.round_index() && !game.is_over() {
        game.round().completed_tricks()
    } else {
        match game.results().get(round_index as usize) {
            Some(r) => &r.tricks,
            None => return Vec::new(),
        }
    };
    tricks
        .iter()
        .enumerate()
        .filter_map(|(i, t)| TrickRecord::from_trick(round_index, i + 1, t, rules))
        .collect()
}

/// The most recently completed trick in the game, if any.
pub fn last_trick(game: &Game) -> Option<TrickRecord> {
    if !game.is_over()
        && let Some(t) = game.round().completed_tricks().last()
    {
        let n = game.round().completed_tricks().len();
        return TrickRecord::from_trick(game.round_index(), n, t, game.rules());
    }
    let result = game.results().last()?;
    let t = result.tricks.last()?;
    TrickRecord::from_trick(result.round_index, result.tricks.len(), t, game.rules())
}

/// One line of the score sheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoreRow {
    /// 1-based round number.
    pub round: u32,
    pub direction: PassDirection,
    /// Penalty points taken in tricks.
    pub taken: [i32; 4],
    /// Points added to the game score (after moon rules).
    pub awarded: [i32; 4],
    /// Running totals after this round.
    pub totals: [i32; 4],
    pub moon: Option<Seat>,
}

/// The running score sheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoreSheet {
    pub rows: Vec<ScoreRow>,
    /// Game totals (finished rounds only).
    pub totals: [i32; 4],
    /// Points taken so far in the round in progress (`None` once the game is over).
    pub in_progress: Option<[i32; 4]>,
    pub target: i32,
}

impl ScoreSheet {
    pub fn of(game: &Game) -> ScoreSheet {
        let rows = game
            .results()
            .iter()
            .map(|r| ScoreRow {
                round: r.round_index + 1,
                direction: r.direction,
                taken: r.score.taken,
                awarded: r.score.awarded,
                totals: r.totals,
                moon: r.score.moon,
            })
            .collect();
        ScoreSheet {
            rows,
            totals: game.scores(),
            in_progress: (!game.is_over()).then(|| game.round().points_taken()),
            target: game.rules().target_score,
        }
    }

    /// Seats currently on the lowest total (the leaders).
    pub fn leaders(&self) -> Vec<Seat> {
        let low = *self.totals.iter().min().expect("four totals");
        Seat::ALL
            .into_iter()
            .filter(|s| self.totals[s.index()] == low)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{Action, Phase};

    fn play_actions(g: &mut Game, n: usize) {
        for _ in 0..n {
            let Some(&seat) = g.awaiting().first() else {
                return;
            };
            let v = g.view(seat);
            let a = if v.phase() == Phase::Passing {
                let h = v.hand().to_vec();
                Action::Pass {
                    seat,
                    cards: [h[0], h[1], h[2]],
                }
            } else {
                Action::Play {
                    seat,
                    card: v.legal_plays().first().unwrap(),
                }
            };
            g.apply(a).unwrap();
        }
    }

    #[test]
    fn trick_history_and_last_trick() {
        let mut g = Game::new(Rules::default(), 8);
        assert!(last_trick(&g).is_none());
        play_actions(&mut g, 4 + 9);
        let tricks = tricks_of_round(&g, 0);
        assert_eq!(tricks.len(), 2);
        assert_eq!(tricks[0].number, 1);
        assert_eq!(tricks[0].plays.len(), 4);
        assert_eq!(tricks[0].plays[0].1, Card::TWO_OF_CLUBS);
        assert_eq!(tricks[1].leader, tricks[0].winner);
        assert_eq!(last_trick(&g).unwrap(), tricks[1]);
        assert!(tricks_of_round(&g, 5).is_empty());
    }

    #[test]
    fn last_trick_carries_over_into_next_round() {
        let mut g = Game::new(Rules::default(), 8);
        play_actions(&mut g, 56 + 4);
        assert_eq!(g.round_index(), 1);
        let last = last_trick(&g).unwrap();
        assert_eq!(last.round_index, 0);
        assert_eq!(last.number, 13);
        assert_eq!(tricks_of_round(&g, 0).len(), 13);
    }

    #[test]
    fn score_sheet_rows_match_results() {
        let mut g = Game::new(Rules::default(), 21);
        play_actions(&mut g, 56 * 2 + 10);
        let sheet = ScoreSheet::of(&g);
        assert_eq!(sheet.rows.len(), 2);
        assert_eq!(sheet.rows[0].round, 1);
        assert_eq!(sheet.rows[1].direction, PassDirection::Right);
        assert_eq!(sheet.rows[1].totals, g.scores());
        let sum: i32 = sheet.rows[0].taken.iter().sum();
        assert_eq!(sum, 26);
        assert!(sheet.in_progress.is_some());
        assert!(!sheet.leaders().is_empty());
    }

    #[test]
    fn trick_points_sum_to_round_points_with_jack_of_diamonds() {
        let rules = Rules {
            jack_of_diamonds: true,
            ..Rules::default()
        };
        let mut g = Game::new(rules, 31);
        play_actions(&mut g, 56);
        let tricks = tricks_of_round(&g, 0);
        let total: i32 = tricks.iter().map(|t| t.points).sum();
        let taken: i32 = g.results()[0].score.taken.iter().sum();
        assert_eq!(total, taken);
        assert_eq!(total, 16);
        assert_eq!(trick_points(&Trick::new(Seat::North), &rules), 0);
    }
}
