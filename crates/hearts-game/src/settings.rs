//! User settings: difficulty, rule options, presentation and sound.
//!
//! Settings are plain data with serde defaults, so a settings file written by an older or
//! newer version still loads (unknown fields are ignored, missing ones take defaults).

use hearts_ai::Difficulty;
use hearts_core::Rules;
use serde::{Deserialize, Serialize};

/// How fast cards move on the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AnimationSpeed {
    /// No animation: every move is shown immediately.
    Off,
    Fast,
    #[default]
    Normal,
    Slow,
}

impl AnimationSpeed {
    pub const ALL: [AnimationSpeed; 4] = [
        AnimationSpeed::Off,
        AnimationSpeed::Fast,
        AnimationSpeed::Normal,
        AnimationSpeed::Slow,
    ];

    /// Multiplier applied to every animation duration (0 disables animation).
    pub fn factor(self) -> f32 {
        match self {
            AnimationSpeed::Off => 0.0,
            AnimationSpeed::Fast => 0.5,
            AnimationSpeed::Normal => 1.0,
            AnimationSpeed::Slow => 1.6,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            AnimationSpeed::Off => "Off",
            AnimationSpeed::Fast => "Fast",
            AnimationSpeed::Normal => "Normal",
            AnimationSpeed::Slow => "Slow",
        }
    }
}

/// The card-back artwork. Unknown names (for example from a newer version) load as the
/// default instead of failing the whole settings file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum CardBack {
    #[default]
    Classic,
    Blue,
    Red,
    Grey,
    Circuit,
    Neon,
    Sailboat,
    Sunset,
    Castle,
    Fish,
}

impl CardBack {
    pub const ALL: [CardBack; 10] = [
        CardBack::Classic,
        CardBack::Blue,
        CardBack::Red,
        CardBack::Grey,
        CardBack::Circuit,
        CardBack::Neon,
        CardBack::Sailboat,
        CardBack::Sunset,
        CardBack::Castle,
        CardBack::Fish,
    ];

    /// Stable identifier used in settings files and asset names.
    pub fn id(self) -> &'static str {
        match self {
            CardBack::Classic => "classic",
            CardBack::Blue => "blue",
            CardBack::Red => "red",
            CardBack::Grey => "grey",
            CardBack::Circuit => "circuit",
            CardBack::Neon => "neon",
            CardBack::Sailboat => "sailboat",
            CardBack::Sunset => "sunset",
            CardBack::Castle => "castle",
            CardBack::Fish => "fish",
        }
    }

    /// Display name.
    pub fn name(self) -> &'static str {
        match self {
            CardBack::Classic => "Classic",
            CardBack::Blue => "Blue lattice",
            CardBack::Red => "Red lattice",
            CardBack::Grey => "Grey lattice",
            CardBack::Circuit => "Circuit",
            CardBack::Neon => "Neon",
            CardBack::Sailboat => "Sailboat",
            CardBack::Sunset => "Sunset",
            CardBack::Castle => "Castle",
            CardBack::Fish => "Fish",
        }
    }

    pub fn from_id(id: &str) -> Option<CardBack> {
        CardBack::ALL.into_iter().find(|b| b.id() == id)
    }
}

impl From<String> for CardBack {
    fn from(s: String) -> CardBack {
        CardBack::from_id(&s).unwrap_or_default()
    }
}

impl From<CardBack> for String {
    fn from(b: CardBack) -> String {
        b.id().to_string()
    }
}

/// Everything the player can configure.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Strength of the three computer opponents. Applies immediately and to new games.
    pub difficulty: Difficulty,
    /// Strength of the bot that answers "Hint".
    pub hint_difficulty: Difficulty,
    /// Rule options for the next new game (a game in progress keeps its own rules).
    pub rules: Rules,
    pub animation_speed: AnimationSpeed,
    pub sound: bool,
    /// Master volume, 0.0 ..= 1.0.
    pub volume: f32,
    pub card_back: CardBack,
    /// Dim cards that cannot legally be played.
    pub highlight_legal: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            difficulty: Difficulty::Medium,
            hint_difficulty: Difficulty::Hard,
            rules: Rules::default(),
            animation_speed: AnimationSpeed::Normal,
            sound: true,
            volume: 0.7,
            card_back: CardBack::Classic,
            highlight_legal: true,
        }
    }
}

impl Settings {
    /// Clamps out-of-range values (e.g. from a hand-edited file).
    pub fn sanitized(mut self) -> Settings {
        if !self.volume.is_finite() {
            self.volume = Settings::default().volume;
        }
        self.volume = self.volume.clamp(0.0, 1.0);
        if self.rules.target_score < 1 {
            self.rules.target_score = Rules::default().target_score;
        }
        self
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("settings always serialize")
    }

    /// Parses settings, falling back to defaults for anything missing or invalid.
    pub fn from_json(s: &str) -> Option<Settings> {
        serde_json::from_str::<Settings>(s)
            .ok()
            .map(Settings::sanitized)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_json() {
        let s = Settings {
            difficulty: Difficulty::Hard,
            animation_speed: AnimationSpeed::Fast,
            card_back: CardBack::Neon,
            sound: false,
            ..Settings::default()
        };
        assert_eq!(Settings::from_json(&s.to_json()), Some(s));
    }

    #[test]
    fn missing_and_unknown_fields_default() {
        let s = Settings::from_json(r#"{"difficulty":"Hard","card_back":"from-the-future","x":1}"#)
            .unwrap();
        assert_eq!(s.difficulty, Difficulty::Hard);
        assert_eq!(s.card_back, CardBack::Classic);
        assert_eq!(s.rules, Rules::default());
        assert!(s.sound);
    }

    #[test]
    fn old_four_level_names_still_load() {
        let s =
            Settings::from_json(r#"{"difficulty":"Normal","hint_difficulty":"Expert"}"#).unwrap();
        assert_eq!(s.difficulty, Difficulty::Medium);
        assert_eq!(s.hint_difficulty, Difficulty::Hard);
    }

    #[test]
    fn sanitizes_out_of_range_values() {
        let s = Settings::from_json(r#"{"volume": 7.5, "rules": {"target_score": -3}}"#).unwrap();
        assert_eq!(s.volume, 1.0);
        assert_eq!(s.rules.target_score, 100);
        assert!(Settings::from_json("not json").is_none());
    }

    #[test]
    fn card_back_ids_are_unique_and_parse() {
        for b in CardBack::ALL {
            assert_eq!(CardBack::from_id(b.id()), Some(b));
        }
        let mut ids: Vec<_> = CardBack::ALL.iter().map(|b| b.id()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), CardBack::ALL.len());
    }

    #[test]
    fn animation_factors_are_ordered() {
        assert_eq!(AnimationSpeed::Off.factor(), 0.0);
        assert!(AnimationSpeed::Fast.factor() < AnimationSpeed::Normal.factor());
        assert!(AnimationSpeed::Normal.factor() < AnimationSpeed::Slow.factor());
    }
}
