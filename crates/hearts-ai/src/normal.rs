//! Normal: the card-scoring policy with card counting, void inference, moon attempts and
//! moon blocking, plus the passing heuristic and a little game-score awareness.

use crate::config::HeuristicConfig;
use crate::knowledge::Knowledge;
use crate::pass::choose_pass;
use crate::policy::{Ctx, choose_shoot, moon_strength, score_card};
use crate::sim::Bits;
use crate::{Bot, Decision};
use hearts_core::{Card, PlayerView};

/// The Normal-level heuristic bot.
#[derive(Debug, Clone)]
pub struct HeuristicBot {
    cfg: HeuristicConfig,
}

impl HeuristicBot {
    pub fn new(cfg: HeuristicConfig) -> HeuristicBot {
        HeuristicBot { cfg }
    }
}

/// Ranks the legal cards for a view (best first).
pub fn heuristic_decision(view: &PlayerView, cfg: &HeuristicConfig) -> Decision {
    let k = Knowledge::from_view(view);
    let ctx = Ctx::from_view(view, &k);
    let legal = ctx.legal;
    assert!(legal != 0, "bot asked to play with no legal cards");
    if cfg.attempt_moons && moon_strength(&ctx) >= cfg.policy.moon_attempt_strength {
        let c = Card::from_index(choose_shoot(&ctx));
        return Decision {
            card: c,
            ranked: Vec::new(),
            reason: Some("shooting the moon".into()),
        };
    }
    let mut policy = cfg.policy.clone();
    let me = view.seat().index();
    if view.scores()[me] + 15 >= view.rules().target_score {
        policy.point_cost *= 1.0 + cfg.near_target_caution;
    }
    let mut ranked: Vec<(Card, f32)> = Bits(legal)
        .map(|c| (Card::from_index(c), score_card(&ctx, &policy, c)))
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    Decision {
        card: ranked[0].0,
        ranked,
        reason: None,
    }
}

impl Bot for HeuristicBot {
    fn name(&self) -> &str {
        "Normal"
    }

    fn choose_pass(&mut self, view: &PlayerView) -> [Card; 3] {
        choose_pass(
            view,
            &self.cfg.pass,
            &self.cfg.policy,
            self.cfg.attempt_moons,
        )
    }

    fn decide_play(&mut self, view: &PlayerView) -> Decision {
        heuristic_decision(view, &self.cfg)
    }
}
