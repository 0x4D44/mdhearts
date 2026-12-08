//! Moon modelling inside search rollouts: who is assumed to shoot, and how the other
//! seats defend.
//!
//! The rollout policy is also the Normal bot, which blocks late (only once a seat holds
//! `moon_alarm_points`) and never keeps a heart back. Good opponents block earlier, so
//! rollouts that model them with the Normal policy make this seat's moon plans look too
//! promising. [`SearchConfig::opponent_policy`] lets the other seats use a separate,
//! more alert policy, and [`SearchConfig::moon_threat_points`] makes a seat that
//! publicly holds every point so far play the shooting rules in the rollouts, so that
//! this seat's own blocking is judged against an actual attempt.

use crate::config::{PolicyConfig, SearchConfig};
use crate::policy::{Ctx, Mode, moon_strength};
use crate::sim::Sim;

/// The policy context for an arbitrary seat of a world (its own hand plus public info).
pub fn ctx_for_seat(sim: &Sim, seat: usize) -> Ctx {
    let hand = sim.hands[seat];
    Ctx {
        seat,
        hand,
        legal: hand,
        outstanding: sim.remaining() & !hand,
        trick: sim.trick,
        trick_len: sim.trick_len,
        leader: sim.leader,
        tricks_done: sim.tricks_done,
        hearts_broken: sim.hearts_broken,
        penalty: sim.penalty,
        voids: sim.voids,
    }
}

/// The seat other than `me` holding every point taken so far, if it holds at least
/// `min_points` (`min_points == 0` disables the check).
pub fn public_threat(penalty: &[u8; 4], me: usize, min_points: u8) -> Option<usize> {
    if min_points == 0 {
        return None;
    }
    let mut who = None;
    for (s, &p) in penalty.iter().enumerate() {
        if p > 0 {
            if who.is_some() {
                return None;
            }
            who = Some(s);
        }
    }
    who.filter(|&s| s != me && penalty[s] >= min_points)
}

/// Rollout modes of the other seats in a sampled world: a seat whose sampled hand is
/// moon-strong, or that publicly holds every point (see `moon_threat_points`), shoots.
pub fn opponent_modes(base: &Sim, me: usize, cfg: &SearchConfig) -> [Mode; 4] {
    let mut modes = [Mode::Normal; 4];
    let threat = public_threat(&base.penalty, me, cfg.moon_threat_points);
    for (s, m) in modes.iter_mut().enumerate() {
        if s == me {
            continue;
        }
        if threat == Some(s)
            || moon_strength(&ctx_for_seat(base, s)) >= cfg.policy.moon_attempt_strength
        {
            *m = Mode::Shoot;
        }
    }
    modes
}

/// The policy a seat plays in this seat's rollouts (and is modelled with in inference).
#[inline]
pub fn seat_policy(cfg: &SearchConfig, seat: usize, me: usize) -> &PolicyConfig {
    match &cfg.opponent_policy {
        Some(p) if seat != me => p,
        _ => &cfg.policy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threat_needs_every_point_and_the_minimum() {
        assert_eq!(public_threat(&[0, 9, 0, 0], 0, 6), Some(1));
        assert_eq!(public_threat(&[0, 5, 0, 0], 0, 6), None);
        assert_eq!(public_threat(&[0, 9, 1, 0], 0, 6), None);
        assert_eq!(public_threat(&[9, 0, 0, 0], 0, 6), None);
        assert_eq!(public_threat(&[0, 9, 0, 0], 0, 0), None);
    }

    #[test]
    fn a_public_threat_shoots_in_rollouts() {
        let mut hands = [0u64; 4];
        for c in 0..32u8 {
            hands[(c % 4) as usize] |= 1 << c;
        }
        let sim = Sim {
            hands,
            trick: [0; 4],
            trick_len: 0,
            leader: 0,
            tricks_done: 5,
            penalty: [0, 9, 0, 0],
            jd_taker: 4,
            hearts_broken: true,
            voids: [0; 4],
            rules: crate::sim::SimRules::from(&hearts_core::Rules::default()),
        };
        let mut cfg = SearchConfig::hard();
        assert_eq!(opponent_modes(&sim, 0, &cfg), [Mode::Normal; 4]);
        cfg.moon_threat_points = 6;
        let m = opponent_modes(&sim, 0, &cfg);
        assert_eq!(m, [Mode::Normal, Mode::Shoot, Mode::Normal, Mode::Normal]);
        // The threat seat's own search never assumes itself.
        assert_eq!(opponent_modes(&sim, 1, &cfg), [Mode::Normal; 4]);
    }

    #[test]
    fn opponents_use_their_own_policy() {
        let mut cfg = SearchConfig::hard();
        assert_eq!(seat_policy(&cfg, 2, 0), &cfg.policy);
        let alert = PolicyConfig {
            moon_alarm_points: 4,
            ..PolicyConfig::default()
        };
        cfg.opponent_policy = Some(alert.clone());
        assert_eq!(seat_policy(&cfg, 2, 0), &alert);
        assert_eq!(seat_policy(&cfg, 0, 0), &cfg.policy);
    }
}
