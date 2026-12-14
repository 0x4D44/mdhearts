use crate::model::player::PlayerPosition;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScoreBoard {
    totals: [u32; 4],
}

impl ScoreBoard {
    pub const fn new() -> Self {
        Self { totals: [0; 4] }
    }

    pub fn add_penalty(&mut self, seat: PlayerPosition, points: u32) {
        // Use saturating_add to prevent overflow in very long matches
        self.totals[seat.index()] = self.totals[seat.index()].saturating_add(points);
    }

    pub fn set_score(&mut self, seat: PlayerPosition, points: u32) {
        self.totals[seat.index()] = points;
    }

    pub fn set_totals(&mut self, totals: [u32; 4]) {
        self.totals = totals;
    }

    pub fn score(&self, seat: PlayerPosition) -> u32 {
        self.totals[seat.index()]
    }

    pub fn with_bias(&self, seat: PlayerPosition, delta: i32) -> Self {
        let mut totals = self.totals;
        let idx = seat.index();
        let adjusted = (totals[idx] as i64 + delta as i64).clamp(0, u32::MAX as i64);
        totals[idx] = adjusted as u32;
        Self { totals }
    }

    pub fn standings(&self) -> &[u32; 4] {
        &self.totals
    }

    pub fn leading_player(&self) -> PlayerPosition {
        PlayerPosition::LOOP
            .iter()
            .copied()
            .min_by_key(|seat| self.score(*seat))
            .unwrap_or(PlayerPosition::North)
    }

    pub fn unique_leader(&self) -> Option<PlayerPosition> {
        let min_score = self.totals.iter().copied().min()?;
        let mut leaders = PlayerPosition::LOOP
            .iter()
            .copied()
            .filter(|seat| self.score(*seat) == min_score);
        let first = leaders.next()?;
        if leaders.next().is_some() {
            None
        } else {
            Some(first)
        }
    }

    pub fn apply_hand(&mut self, penalties: [u8; 4]) {
        let total: u32 = penalties.iter().map(|&p| p as u32).sum();
        if total == 26
            && let Some(shooter) = PlayerPosition::LOOP
                .iter()
                .copied()
                .find(|seat| penalties[seat.index()] == 26)
        {
            for seat in PlayerPosition::LOOP.iter().copied() {
                if seat != shooter {
                    self.add_penalty(seat, 26);
                }
            }
            return;
        }

        for seat in PlayerPosition::LOOP.iter().copied() {
            self.add_penalty(seat, penalties[seat.index()] as u32);
        }
    }
}

impl Default for ScoreBoard {
    fn default() -> Self {
        Self::new()
    }
}

impl From<&ScoreBoard> for ScoreBoard {
    fn from(value: &ScoreBoard) -> Self {
        *value
    }
}

#[cfg(test)]
mod tests {
    use super::ScoreBoard;
    use crate::model::player::PlayerPosition;

    #[test]
    fn scoreboard_tracks_penalty_points() {
        let mut board = ScoreBoard::new();
        board.add_penalty(PlayerPosition::East, 13);
        assert_eq!(board.score(PlayerPosition::East), 13);
        assert_eq!(board.score(PlayerPosition::North), 0);
    }

    #[test]
    fn leading_player_is_lowest_score() {
        let mut board = ScoreBoard::new();
        board.add_penalty(PlayerPosition::North, 26);
        board.add_penalty(PlayerPosition::West, 1);
        assert_eq!(board.leading_player(), PlayerPosition::East);
    }

    #[test]
    fn apply_hand_adds_penalties_normally() {
        let mut board = ScoreBoard::new();
        board.apply_hand([1, 5, 0, 20]);
        assert_eq!(board.score(PlayerPosition::North), 1);
        assert_eq!(board.score(PlayerPosition::East), 5);
        assert_eq!(board.score(PlayerPosition::West), 20);
    }

    #[test]
    fn shoot_the_moon_awards_opponents() {
        let mut board = ScoreBoard::new();
        board.apply_hand([26, 0, 0, 0]);
        assert_eq!(board.score(PlayerPosition::North), 0);
        assert_eq!(board.score(PlayerPosition::East), 26);
        assert_eq!(board.score(PlayerPosition::South), 26);
        assert_eq!(board.score(PlayerPosition::West), 26);
    }

    #[test]
    fn set_totals_overwrites_scores() {
        let mut board = ScoreBoard::new();
        board.set_totals([10, 20, 30, 40]);
        assert_eq!(board.score(PlayerPosition::North), 10);
        assert_eq!(board.score(PlayerPosition::West), 40);
    }

    #[test]
    fn with_bias_offsets_scores_without_mutating_source() {
        let mut board = ScoreBoard::new();
        board.set_totals([10, 20, 30, 40]);
        let biased = board.with_bias(PlayerPosition::East, 5);

        assert_eq!(board.score(PlayerPosition::East), 20);
        assert_eq!(biased.score(PlayerPosition::East), 25);
        assert_eq!(biased.score(PlayerPosition::South), 30);
    }

    #[test]
    fn with_bias_clamps_negative_results_to_zero() {
        let mut board = ScoreBoard::new();
        board.set_totals([3, 0, 0, 0]);

        let biased = board.with_bias(PlayerPosition::North, -10);
        assert_eq!(biased.score(PlayerPosition::North), 0);
    }

    #[test]
    fn with_bias_handles_large_u32_without_negative_wrap() {
        let mut board = ScoreBoard::new();
        board.set_totals([u32::MAX - 5, 0, 0, 0]);

        let plus = board.with_bias(PlayerPosition::North, 10);
        assert_eq!(plus.score(PlayerPosition::North), u32::MAX);

        let minus = board.with_bias(PlayerPosition::North, -10);
        assert_eq!(minus.score(PlayerPosition::North), u32::MAX - 15);
    }

    #[test]
    fn unique_leader_returns_none_on_tie() {
        let mut board = ScoreBoard::new();
        board.set_totals([50, 50, 105, 80]);
        assert_eq!(board.unique_leader(), None);

        board.set_totals([49, 50, 105, 80]);
        assert_eq!(board.unique_leader(), Some(PlayerPosition::North));
    }
}
