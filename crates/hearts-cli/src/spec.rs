//! Bot specifications on the command line.
//!
//! A spec is a bot name (`random`, `easy`, `medium`, `hard`, plus `normal` for the
//! card-counting heuristic and `expert` for the larger search budget), a path to a
//! JSON `AiConfig` file, or inline JSON, optionally followed by comma-separated
//! `key=value` overrides with dotted paths, e.g. `hard,worlds=120,policy.point_cost=1.2`.

use hearts_ai::{AiConfig, Difficulty};
use serde_json::Value;

pub fn parse_spec(spec: &str) -> Result<AiConfig, String> {
    let (base, overrides) = split_spec(spec);
    let config = match base.to_ascii_lowercase().as_str() {
        "random" => AiConfig::Random,
        "easy" => AiConfig::for_difficulty(Difficulty::Easy),
        "medium" | "network" => AiConfig::for_difficulty(Difficulty::Medium),
        "normal" => AiConfig::Heuristic(hearts_ai::HeuristicConfig::default()),
        "hard" => AiConfig::for_difficulty(Difficulty::Hard),
        "expert" => AiConfig::Search(hearts_ai::SearchConfig::expert()),
        _ => {
            let text = if base.trim_start().starts_with('{') {
                base.to_string()
            } else {
                std::fs::read_to_string(base)
                    .map_err(|e| format!("cannot read bot config {base}: {e}"))?
            };
            serde_json::from_str(&text).map_err(|e| format!("bad bot config {base}: {e}"))?
        }
    };
    if overrides.is_empty() {
        return Ok(config);
    }
    let mut v = serde_json::to_value(&config).map_err(|e| e.to_string())?;
    for kv in overrides {
        let (key, raw) = kv
            .split_once('=')
            .ok_or_else(|| format!("override {kv:?} is not key=value"))?;
        let value: Value =
            serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_string()));
        set_path(&mut v, key, value)?;
    }
    serde_json::from_value(v).map_err(|e| format!("bad override in {spec:?}: {e}"))
}

/// Splits `base,k=v,k=v`; inline JSON bases may themselves contain commas.
fn split_spec(spec: &str) -> (&str, Vec<&str>) {
    if spec.trim_start().starts_with('{')
        && let Some(end) = spec.rfind('}')
    {
        let rest = spec[end + 1..].trim_start_matches(',');
        let ov = rest.split(',').filter(|s| !s.is_empty()).collect();
        return (&spec[..=end], ov);
    }
    let mut parts = spec.split(',');
    let base = parts.next().unwrap_or("");
    (base, parts.filter(|s| !s.is_empty()).collect())
}

fn set_path(v: &mut Value, path: &str, value: Value) -> Result<(), String> {
    let mut cur = v;
    let keys: Vec<&str> = path.split('.').collect();
    for (i, k) in keys.iter().enumerate() {
        let obj = cur
            .as_object_mut()
            .ok_or_else(|| format!("{path}: not an object at {k}"))?;
        if i + 1 == keys.len() {
            if !obj.contains_key(*k) {
                return Err(format!("unknown config key {path:?}"));
            }
            obj.insert(k.to_string(), value);
            return Ok(());
        }
        cur = obj
            .get_mut(*k)
            .ok_or_else(|| format!("unknown config key {path:?}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_names_and_overrides() {
        assert_eq!(
            parse_spec("medium").unwrap(),
            AiConfig::for_difficulty(Difficulty::Medium)
        );
        let AiConfig::Search(s) = parse_spec("hard,worlds=7,policy.point_cost=2.5").unwrap() else {
            panic!("expected search")
        };
        assert_eq!(s.worlds, 7);
        assert_eq!(s.policy.point_cost, 2.5);
        assert!(parse_spec("hard,nope=1").is_err());
        assert!(matches!(
            parse_spec(r#"{"kind":"random"}"#).unwrap(),
            AiConfig::Random
        ));
    }
}
