//! The animation timeline and the table "scene" it drives.
//!
//! The engine applies an action instantly; the UI then plays it back as a queue of timed
//! steps (deal, card flight, trick hold, collection, pass exchange, round summary). The
//! [`Scene`] is what the table currently shows. Steps change the scene when they start or
//! finish, and when the queue is empty the scene is re-synchronized with the session, so
//! the display can never drift from the real game state. Time only advances in
//! `App::logic`, never while drawing.

use hearts_core::{Card, CardSet, PassDirection, Phase, PlayerView, RoundResult, Seat};
use std::collections::VecDeque;

use crate::sound::Sfx;

/// What the table shows right now (from the human's point of view).
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    /// The human's hand in display order.
    pub hand: Vec<Card>,
    pub counts: [usize; 4],
    /// Cards on the table, in play order.
    pub trick: Vec<(Seat, Card)>,
    /// Points taken this round so far.
    pub taken: [i32; 4],
    pub totals: [i32; 4],
    pub round_index: u32,
    pub direction: PassDirection,
    pub phase: Phase,
    pub hearts_broken: bool,
    pub jack_rule: bool,
}

impl Default for Scene {
    fn default() -> Self {
        Scene {
            hand: Vec::new(),
            counts: [0; 4],
            trick: Vec::new(),
            taken: [0; 4],
            totals: [0; 4],
            round_index: 0,
            direction: PassDirection::Hold,
            phase: Phase::Passing,
            hearts_broken: false,
            jack_rule: false,
        }
    }
}

impl Scene {
    pub fn from_view(view: &PlayerView) -> Scene {
        Scene {
            hand: view.hand().to_vec(),
            counts: view.hand_sizes(),
            trick: view.current_trick().plays().collect(),
            taken: view.points_taken(),
            totals: view.scores(),
            round_index: view.round_index(),
            direction: view.direction(),
            phase: view.phase(),
            hearts_broken: view.hearts_broken(),
            jack_rule: view.rules().jack_of_diamonds,
        }
    }

    fn trick_points(&self) -> i32 {
        let cards: CardSet = self.trick.iter().map(|(_, c)| *c).collect();
        let mut p = cards.penalty() as i32;
        if self.jack_rule && cards.contains(Card::JACK_OF_DIAMONDS) {
            p -= 10;
        }
        p
    }
}

/// One step of the timeline.
#[derive(Debug, Clone, PartialEq)]
pub enum StepKind {
    /// Cards fly from the centre to every hand.
    Deal,
    /// A short beat (lets the human follow bot moves).
    Pause,
    /// A card flies from a hand to the trick. `from` is the screen point of a human card.
    Fly {
        seat: Seat,
        card: Card,
        from: Option<[f32; 2]>,
    },
    /// The completed trick stays visible for a moment.
    Hold { winner: Seat },
    /// The trick slides to the winner.
    Collect { winner: Seat },
    /// Passed cards leave, received cards arrive.
    Exchange {
        passed: [Card; 3],
        received: [Card; 3],
        to: Seat,
        from: Seat,
    },
    /// Round summary (and moon celebration). Blocks until dismissed.
    RoundOver { result: Box<RoundResult> },
}

impl StepKind {
    fn base_duration(&self) -> f64 {
        match self {
            StepKind::Deal => 1.1,
            StepKind::Pause => 0.25,
            StepKind::Fly { .. } => 0.32,
            StepKind::Hold { .. } => 0.75,
            StepKind::Collect { .. } => 0.45,
            StepKind::Exchange { .. } => 1.0,
            StepKind::RoundOver { .. } => 0.0,
        }
    }

    fn is_blocking(&self) -> bool {
        matches!(self, StepKind::RoundOver { .. })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub kind: StepKind,
    pub duration: f64,
    pub start: Option<f64>,
}

impl Step {
    /// Progress in 0..=1 at time `now`.
    pub fn progress(&self, now: f64) -> f32 {
        match self.start {
            None => 0.0,
            Some(_) if self.duration <= 0.0 => 1.0,
            Some(s) => ((now - s) / self.duration).clamp(0.0, 1.0) as f32,
        }
    }

    /// Seconds since the step started.
    pub fn elapsed(&self, now: f64) -> f64 {
        self.start.map_or(0.0, |s| (now - s).max(0.0))
    }
}

/// A queue of steps played one after another.
#[derive(Debug, Default)]
pub struct Timeline {
    steps: VecDeque<Step>,
    /// Duration multiplier from the animation-speed setting (0 = instant).
    pub speed: f32,
}

impl Timeline {
    pub fn new(speed: f32) -> Timeline {
        Timeline {
            steps: VecDeque::new(),
            speed,
        }
    }

    pub fn push(&mut self, kind: StepKind) {
        let factor = self.speed as f64;
        let mut duration = kind.base_duration() * factor;
        if let StepKind::Hold { .. } = kind {
            // Always show a completed trick briefly, even with animation off.
            duration = duration.max(0.4);
        }
        if duration <= 0.0 && matches!(kind, StepKind::Pause) {
            return;
        }
        self.steps.push_back(Step {
            kind,
            duration,
            start: None,
        });
    }

    pub fn is_idle(&self) -> bool {
        self.steps.is_empty()
    }

    pub fn clear(&mut self) {
        self.steps.clear();
    }

    pub fn current(&self) -> Option<&Step> {
        self.steps.front().filter(|s| s.start.is_some())
    }

    /// True when the head step waits for the player (round summary).
    pub fn is_blocked(&self) -> bool {
        self.current().is_some_and(|s| s.kind.is_blocking())
    }

    /// Advances to `now`, updating `scene` and collecting sound cues.
    pub fn update(&mut self, now: f64, scene: &mut Scene, cues: &mut Vec<Sfx>) {
        while let Some(head) = self.steps.front_mut() {
            if head.start.is_none() {
                head.start = Some(now);
                on_start(&head.kind, scene, cues);
            }
            if head.kind.is_blocking() {
                break;
            }
            if let StepKind::Deal = head.kind {
                // A soft card sound every few cards while dealing.
                let p = head.progress(now);
                if p < 1.0 && ((p * 52.0) as usize).is_multiple_of(4) {
                    cues.push(Sfx::Deal);
                }
            }
            if head.progress(now) >= 1.0 {
                let step = self.steps.pop_front().expect("head exists");
                on_end(&step.kind, scene, cues);
            } else {
                break;
            }
        }
    }

    /// Ends a blocking step (the player pressed Continue).
    pub fn dismiss(&mut self) -> Option<Step> {
        if self.steps.front().is_some_and(|s| s.kind.is_blocking()) {
            self.steps.pop_front()
        } else {
            None
        }
    }
}

fn on_start(kind: &StepKind, scene: &mut Scene, cues: &mut Vec<Sfx>) {
    match kind {
        StepKind::Fly { seat, card, .. } => {
            if *seat == Seat::South {
                scene.hand.retain(|c| c != card);
            }
            let n = &mut scene.counts[seat.index()];
            *n = n.saturating_sub(1);
            cues.push(if card.is_queen_of_spades() {
                Sfx::Queen
            } else if card.is_heart() && !scene.hearts_broken {
                Sfx::HeartsBroken
            } else {
                Sfx::Play
            });
        }
        StepKind::Collect { .. } => cues.push(Sfx::Collect),
        StepKind::Exchange { passed, .. } => {
            scene.hand.retain(|c| !passed.contains(c));
            cues.push(Sfx::Pass);
        }
        StepKind::RoundOver { result } => {
            if result.score.moon.is_some() {
                cues.push(Sfx::Moon);
            }
        }
        StepKind::Deal | StepKind::Pause | StepKind::Hold { .. } => {}
    }
}

fn on_end(kind: &StepKind, scene: &mut Scene, _cues: &mut Vec<Sfx>) {
    match kind {
        StepKind::Fly { seat, card, .. } => {
            scene.trick.push((*seat, *card));
            if card.is_heart() {
                scene.hearts_broken = true;
            }
        }
        StepKind::Collect { winner } => {
            scene.taken[winner.index()] += scene.trick_points();
            scene.trick.clear();
        }
        StepKind::Exchange { received, .. } => {
            scene.hand.extend_from_slice(received);
            scene.hand.sort();
        }
        StepKind::Deal | StepKind::Pause | StepKind::Hold { .. } | StepKind::RoundOver { .. } => {}
    }
}

/// Smooth ease-out (cubic).
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// Smooth ease-in-out (cubic).
pub fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{Game, Rules};

    fn scene() -> Scene {
        let g = Game::new(
            Rules {
                passing: false,
                ..Rules::default()
            },
            3,
        );
        Scene::from_view(&g.view(Seat::South))
    }

    #[test]
    fn steps_run_in_order_and_update_the_scene() {
        let mut s = scene();
        let card = s.hand[0];
        let mut tl = Timeline::new(1.0);
        let mut cues = Vec::new();
        tl.push(StepKind::Fly {
            seat: Seat::South,
            card,
            from: None,
        });
        tl.push(StepKind::Hold {
            winner: Seat::South,
        });
        tl.push(StepKind::Collect {
            winner: Seat::South,
        });
        tl.update(0.0, &mut s, &mut cues);
        assert!(
            !s.hand.contains(&card),
            "card leaves the hand when it starts flying"
        );
        assert!(s.trick.is_empty());
        assert_eq!(cues, vec![Sfx::Play]);
        tl.update(0.33, &mut s, &mut cues);
        assert_eq!(s.trick, vec![(Seat::South, card)]);
        tl.update(5.0, &mut s, &mut cues);
        tl.update(10.0, &mut s, &mut cues);
        assert!(tl.is_idle());
        assert!(s.trick.is_empty());
        assert_eq!(s.counts[Seat::South.index()], 12);
    }

    #[test]
    fn animation_off_still_shows_completed_tricks_briefly() {
        let mut tl = Timeline::new(0.0);
        tl.push(StepKind::Pause);
        assert!(tl.is_idle(), "pauses are skipped when animation is off");
        tl.push(StepKind::Fly {
            seat: Seat::North,
            card: Card::TWO_OF_CLUBS,
            from: None,
        });
        tl.push(StepKind::Hold {
            winner: Seat::North,
        });
        let mut s = scene();
        let mut cues = Vec::new();
        tl.update(1.0, &mut s, &mut cues);
        assert!(!tl.is_idle());
        tl.update(1.5, &mut s, &mut cues);
        assert!(tl.is_idle());
    }

    #[test]
    fn round_over_blocks_until_dismissed() {
        let mut g = Game::new(Rules::default(), 4);
        let mut s = scene();
        let mut tl = Timeline::new(1.0);
        while g.results().is_empty() {
            let seat = g.awaiting()[0];
            let v = g.view(seat);
            let a = if v.phase() == Phase::Passing {
                let h = v.hand().to_vec();
                hearts_core::Action::Pass {
                    seat,
                    cards: [h[0], h[1], h[2]],
                }
            } else {
                hearts_core::Action::Play {
                    seat,
                    card: v.legal_plays().first().unwrap(),
                }
            };
            g.apply(a).unwrap();
        }
        tl.push(StepKind::RoundOver {
            result: Box::new(g.results()[0].clone()),
        });
        tl.push(StepKind::Deal);
        let mut cues = Vec::new();
        tl.update(0.0, &mut s, &mut cues);
        tl.update(100.0, &mut s, &mut cues);
        assert!(tl.is_blocked());
        assert!(tl.dismiss().is_some());
        assert!(!tl.is_blocked());
        assert!(tl.dismiss().is_none());
        tl.clear();
        assert!(tl.is_idle());
    }

    #[test]
    fn easing_is_bounded() {
        for f in [ease_out, ease_in_out] {
            assert_eq!(f(0.0), 0.0);
            assert!((f(1.0) - 1.0).abs() < 1e-6);
            assert!(f(2.0) <= 1.0 && f(-1.0) >= 0.0);
        }
    }
}
