//! Table geometry: where hands, trick cards and name plates go for a given table size.

use crate::assets::CARD_ASPECT;
use eframe::egui::{Pos2, Rect, Vec2, pos2, vec2};
use hearts_core::Seat;

/// Placement of one card: centre, size and rotation (radians).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    pub center: Pos2,
    pub size: Vec2,
    pub angle: f32,
}

impl Placed {
    /// Axis-aligned bounds (ignores the small fan rotation), for hit testing.
    pub fn rect(&self) -> Rect {
        Rect::from_center_size(self.center, self.size)
    }

    pub fn lerp(&self, to: &Placed, t: f32) -> Placed {
        Placed {
            center: self.center.lerp(to.center, t),
            size: self.size + (to.size - self.size) * t,
            angle: self.angle + (to.angle - self.angle) * t,
        }
    }
}

/// Geometry of the table for one frame.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub rect: Rect,
    /// The human's card size.
    pub card: Vec2,
    /// Opponents' card size.
    pub small: Vec2,
    /// Size of cards in the trick.
    pub trick_card: Vec2,
    /// Centre of the trick area.
    pub center: Pos2,
    /// How far a selected or hovered card rises.
    pub raise: f32,
}

impl Layout {
    pub fn new(rect: Rect) -> Layout {
        let h = (rect.height().min(rect.width() * 0.95) / 4.5).clamp(56.0, 210.0);
        let card = vec2(h * CARD_ASPECT, h);
        let small = card * 0.62;
        let trick_card = card * 0.86;
        let north_bottom = rect.top() + 10.0 + small.y + 26.0;
        let south_top = rect.bottom() - 16.0 - card.y - 0.16 * card.y - 30.0;
        let center = pos2(rect.center().x, (north_bottom + south_top) * 0.5);
        Layout {
            rect,
            card,
            small,
            trick_card,
            center,
            raise: card.y * 0.16,
        }
    }

    /// Positions for the human's `n` cards (fanned along a gentle arc).
    pub fn south_hand(&self, n: usize) -> Vec<Placed> {
        let base_y = self.rect.bottom() - 16.0 - self.card.y * 0.5;
        let avail = self.rect.width() * 0.92 - self.card.x;
        let spacing = if n > 1 {
            (avail / (n - 1) as f32).min(self.card.x * 0.6)
        } else {
            0.0
        };
        let total = spacing * n.saturating_sub(1) as f32;
        let x0 = self.rect.center().x - total * 0.5;
        let half = (n.saturating_sub(1)) as f32 * 0.5;
        (0..n)
            .map(|i| {
                let t = if half > 0.0 {
                    (i as f32 - half) / half
                } else {
                    0.0
                };
                let spread = (n as f32 / 13.0).min(1.0);
                Placed {
                    center: pos2(
                        x0 + spacing * i as f32,
                        base_y + t * t * self.card.y * 0.03 * spread,
                    ),
                    size: self.card,
                    angle: t * 0.06 * spread,
                }
            })
            .collect()
    }

    /// Positions for an opponent's `n` face-down cards.
    pub fn opponent_hand(&self, seat: Seat, n: usize) -> Vec<Placed> {
        let spacing = self.small.x * 0.26;
        let half = n.saturating_sub(1) as f32 * 0.5;
        let anchor = self.hand_anchor(seat);
        (0..n)
            .map(|i| {
                let off = (i as f32 - half) * spacing;
                let (center, angle) = match seat {
                    Seat::North => (anchor + vec2(-off, 0.0), std::f32::consts::PI),
                    Seat::West => (anchor + vec2(0.0, off), std::f32::consts::FRAC_PI_2),
                    Seat::East => (anchor + vec2(0.0, -off), -std::f32::consts::FRAC_PI_2),
                    Seat::South => (anchor + vec2(off, 0.0), 0.0),
                };
                Placed {
                    center,
                    size: self.small,
                    angle,
                }
            })
            .collect()
    }

    /// Centre of a seat's hand (where its cards come from and tricks go to).
    pub fn hand_anchor(&self, seat: Seat) -> Pos2 {
        let r = self.rect;
        match seat {
            Seat::South => pos2(r.center().x, r.bottom() - 16.0 - self.card.y * 0.5),
            Seat::North => pos2(r.center().x, r.top() + 10.0 + self.small.y * 0.5),
            Seat::West => pos2(r.left() + 14.0 + self.small.y * 0.5, self.center.y),
            Seat::East => pos2(r.right() - 14.0 - self.small.y * 0.5, self.center.y),
        }
    }

    /// Where `seat`'s card sits in the trick.
    pub fn trick_slot(&self, seat: Seat) -> Placed {
        let c = self.center;
        let (dx, dy, angle) = match seat {
            Seat::South => (0.0, 0.36, 0.03),
            Seat::North => (0.0, -0.36, -0.04),
            Seat::West => (-0.62, 0.0, -0.10),
            Seat::East => (0.62, 0.0, 0.08),
        };
        Placed {
            center: c + vec2(dx * self.trick_card.x * 1.25, dy * self.trick_card.y * 1.05),
            size: self.trick_card,
            angle,
        }
    }

    /// Where a seat's name plate goes.
    pub fn plate(&self, seat: Seat) -> Pos2 {
        let r = self.rect;
        match seat {
            Seat::South => pos2(
                r.center().x,
                r.bottom() - 16.0 - self.card.y - self.raise - 16.0,
            ),
            Seat::North => pos2(r.center().x, r.top() + 10.0 + self.small.y + 16.0),
            Seat::West => {
                let x = r.left() + 14.0 + self.small.y + 12.0;
                pos2(x + 52.0, self.center.y - self.small.x * 2.2)
            }
            Seat::East => {
                let x = r.right() - 14.0 - self.small.y - 12.0;
                pos2(x - 52.0, self.center.y - self.small.x * 2.2)
            }
        }
    }

    /// A card placed at a seat's hand (for flights and collection).
    pub fn at_hand(&self, seat: Seat) -> Placed {
        let size = if seat == Seat::South {
            self.card
        } else {
            self.small
        };
        let angle = match seat {
            Seat::South => 0.0,
            Seat::North => std::f32::consts::PI,
            Seat::West => std::f32::consts::FRAC_PI_2,
            Seat::East => -std::f32::consts::FRAC_PI_2,
        };
        Placed {
            center: self.hand_anchor(seat),
            size,
            angle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hands_and_trick_fit_on_common_window_sizes() {
        for (w, h) in [
            (800.0, 560.0),
            (1280.0, 760.0),
            (1920.0, 1000.0),
            (390.0, 700.0),
        ] {
            let l = Layout::new(Rect::from_min_size(Pos2::ZERO, vec2(w, h)));
            let hand = l.south_hand(13);
            for p in &hand {
                assert!(
                    p.rect().left() >= -1.0 && p.rect().right() <= w + 1.0,
                    "{w}x{h}"
                );
                assert!(p.rect().bottom() <= h + 1.0);
            }
            // Cards go left to right.
            assert!(hand.windows(2).all(|p| p[0].center.x < p[1].center.x));
            let north = l.trick_slot(Seat::North).rect();
            let south = l.trick_slot(Seat::South).rect();
            assert!(north.top() > l.hand_anchor(Seat::North).y, "{w}x{h}");
            assert!(
                south.bottom() < hand[0].rect().top() + 10.0,
                "{w}x{h}: trick overlaps hand"
            );
        }
    }
}
