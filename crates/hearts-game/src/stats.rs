//! Lifetime statistics for the human player.

use hearts_ai::Difficulty;
use hearts_core::{GameOutcome, RoundResult, Seat};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The facts about one finished game that statistics need.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameSummary {
    pub human: Seat,
    pub difficulty: Difficulty,
    pub scores: [i32; 4],
    pub winners: Vec<Seat>,
    pub rounds: u32,
    /// Rounds in which the human shot the moon.
    pub moons: u32,
    /// Rounds in which an opponent shot the moon.
    pub moons_against: u32,
}

impl GameSummary {
    pub fn new(
        human: Seat,
        difficulty: Difficulty,
        outcome: &GameOutcome,
        results: &[RoundResult],
    ) -> GameSummary {
        let moons = results
            .iter()
            .filter(|r| r.score.moon == Some(human))
            .count() as u32;
        let moons_against = results
            .iter()
            .filter(|r| r.score.moon.is_some_and(|s| s != human))
            .count() as u32;
        GameSummary {
            human,
            difficulty,
            scores: outcome.scores,
            winners: outcome.winners.clone(),
            rounds: results.len() as u32,
            moons,
            moons_against,
        }
    }

    pub fn human_score(&self) -> i32 {
        self.scores[self.human.index()]
    }

    /// True when the human has (or shares) the lowest score.
    pub fn human_won(&self) -> bool {
        self.winners.contains(&self.human)
    }
}

/// Played/won counts for one difficulty level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LevelStats {
    pub games: u32,
    pub wins: u32,
}

/// Totals across every finished game.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LifetimeStats {
    pub games_played: u32,
    /// Games won outright or shared on a tie for the lowest score.
    pub games_won: u32,
    pub rounds_played: u32,
    /// Sum of the human's final scores, for the average.
    pub total_score: i64,
    pub moons_shot: u32,
    pub moons_against: u32,
    /// Lowest (best) final score.
    pub best_score: Option<i32>,
    /// Highest (worst) final score.
    pub worst_score: Option<i32>,
    pub current_streak: u32,
    pub longest_streak: u32,
    /// Per difficulty, keyed by [`Difficulty::name`].
    pub by_difficulty: BTreeMap<String, LevelStats>,
}

impl LifetimeStats {
    pub fn record(&mut self, game: &GameSummary) {
        let score = game.human_score();
        let won = game.human_won();
        self.games_played += 1;
        self.rounds_played += game.rounds;
        self.total_score += score as i64;
        self.moons_shot += game.moons;
        self.moons_against += game.moons_against;
        self.best_score = Some(self.best_score.map_or(score, |b| b.min(score)));
        self.worst_score = Some(self.worst_score.map_or(score, |w| w.max(score)));
        if won {
            self.games_won += 1;
            self.current_streak += 1;
            self.longest_streak = self.longest_streak.max(self.current_streak);
        } else {
            self.current_streak = 0;
        }
        let level = self
            .by_difficulty
            .entry(game.difficulty.name().to_string())
            .or_default();
        level.games += 1;
        if won {
            level.wins += 1;
        }
    }

    pub fn average_score(&self) -> Option<f64> {
        (self.games_played > 0).then(|| self.total_score as f64 / self.games_played as f64)
    }

    /// Win rate in 0.0 ..= 1.0.
    pub fn win_rate(&self) -> Option<f64> {
        (self.games_played > 0).then(|| self.games_won as f64 / self.games_played as f64)
    }

    pub fn level(&self, difficulty: Difficulty) -> LevelStats {
        self.by_difficulty
            .get(difficulty.name())
            .copied()
            .unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("stats always serialize")
    }

    pub fn from_json(s: &str) -> Option<LifetimeStats> {
        let mut stats: LifetimeStats = serde_json::from_str(s).ok()?;
        stats.merge_old_level_names();
        Some(stats)
    }

    /// Folds the four-level names used before 2.0 ships into the three levels:
    /// Normal games count as Medium and Expert games as Hard.
    fn merge_old_level_names(&mut self) {
        for (old, new) in [("Normal", Difficulty::Medium), ("Expert", Difficulty::Hard)] {
            if let Some(l) = self.by_difficulty.remove(old) {
                let e = self
                    .by_difficulty
                    .entry(new.name().to_string())
                    .or_default();
                e.games += l.games;
                e.wins += l.wins;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(scores: [i32; 4], moons: u32) -> GameSummary {
        let low = *scores.iter().min().unwrap();
        GameSummary {
            human: Seat::South,
            difficulty: Difficulty::Hard,
            scores,
            winners: Seat::ALL
                .into_iter()
                .filter(|s| scores[s.index()] == low)
                .collect(),
            rounds: 7,
            moons,
            moons_against: 1,
        }
    }

    #[test]
    fn records_wins_losses_and_extremes() {
        let mut st = LifetimeStats::default();
        assert_eq!(st.average_score(), None);
        st.record(&summary([101, 60, 40, 77], 1));
        st.record(&summary([100, 60, 80, 90], 0));
        st.record(&summary([100, 60, 60, 90], 0)); // shared win
        assert_eq!(st.games_played, 3);
        assert_eq!(st.games_won, 2);
        assert_eq!(st.best_score, Some(40));
        assert_eq!(st.worst_score, Some(80));
        assert_eq!(st.average_score(), Some(60.0));
        assert_eq!(st.moons_shot, 1);
        assert_eq!(st.moons_against, 3);
        assert_eq!(st.rounds_played, 21);
        assert_eq!(st.current_streak, 1);
        assert_eq!(st.longest_streak, 1);
        assert_eq!(st.level(Difficulty::Hard), LevelStats { games: 3, wins: 2 });
        assert_eq!(st.level(Difficulty::Easy), LevelStats::default());
        assert!((st.win_rate().unwrap() - 2.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn json_round_trip_and_tolerance() {
        let mut st = LifetimeStats::default();
        st.record(&summary([101, 60, 40, 77], 1));
        assert_eq!(LifetimeStats::from_json(&st.to_json()), Some(st));
        let old = LifetimeStats::from_json(r#"{"games_played": 4}"#).unwrap();
        assert_eq!(old.games_played, 4);
        assert_eq!(old.best_score, None);
    }

    #[test]
    fn old_level_names_are_merged_on_load() {
        let json = r#"{"games_played": 6, "games_won": 3,
            "by_difficulty": {"Normal": {"games": 2, "wins": 1},
                              "Hard": {"games": 3, "wins": 1},
                              "Expert": {"games": 1, "wins": 1}}}"#;
        let st = LifetimeStats::from_json(json).unwrap();
        assert_eq!(
            st.level(Difficulty::Medium),
            LevelStats { games: 2, wins: 1 }
        );
        assert_eq!(st.level(Difficulty::Hard), LevelStats { games: 4, wins: 2 });
        assert_eq!(st.by_difficulty.len(), 2);
    }
}
