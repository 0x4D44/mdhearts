//! Rule options. The defaults match classic Microsoft Hearts.

use serde::{Deserialize, Serialize};

/// How a successful "shoot the moon" is scored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum MoonScoring {
    /// Every other player takes 26 points; the shooter takes none (classic Windows rule).
    #[default]
    AddToOthers,
    /// The shooter subtracts 26 from their own score instead.
    SubtractFromShooter,
}

/// Configurable rules for a game. All fields have sensible defaults; unknown or missing
/// fields in saved games fall back to the defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    /// The game ends once any player reaches this score.
    pub target_score: i32,
    /// Moon scoring variant.
    pub moon: MoonScoring,
    /// When true, playing the queen of spades also breaks hearts.
    pub queen_breaks_hearts: bool,
    /// When true, the jack of diamonds is worth −10 to whoever takes it.
    pub jack_of_diamonds: bool,
    /// When true, penalty cards may be discarded on the first trick.
    pub points_on_first_trick: bool,
    /// When false, every round is a hold round (no passing).
    pub passing: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            target_score: 100,
            moon: MoonScoring::AddToOthers,
            queen_breaks_hearts: false,
            jack_of_diamonds: false,
            points_on_first_trick: false,
            passing: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_default() {
        let r: Rules = serde_json::from_str("{\"target_score\": 50}").unwrap();
        assert_eq!(r.target_score, 50);
        assert!(r.passing);
        assert_eq!(r.moon, MoonScoring::AddToOthers);
    }
}
