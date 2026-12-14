//! The monitors' Platform Safe Zones' model: what `view.safeZones` asks for ([`parse`]: the
//! engine command's parameters, or a menu pick `view.safeZones.<platform|off>`), what it answers
//! ([`answer`]), copying an agent's change of the engine's zones to the Program monitor
//! ([`changed`]), and what a monitor draws for a platform ([`overlay`]): the parts of a vertical
//! picture the platform's interface covers and the safe area inside them, as shares of the
//! picture, with the platform's name ([`platform_label`]). The zones themselves are the engine's
//! (`filmcraft_engine::safe_zones`).
//!
//! Which platform a monitor shows is its view state (`MonitorView::safe_zones`, serde name
//! `safe_zones`); the Program monitor's is the engine's too (`EditorState::safe_zones`).

use filmcraft_engine::safe_zones::{Area, Platform, platform_p, zones_json};
use serde_json::{Value, json};

/// The frame `view.safeZones` measures the zones in when the monitor shows none (a 9:16 one).
pub const DEFAULT_FRAME: (u32, u32) = (1080, 1920);

/// A monitor `view.safeZones` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Monitor {
    Program,
    Source,
}

impl Monitor {
    /// Its name in commands and automation ids.
    pub fn name(self) -> &'static str {
        match self {
            Monitor::Program => "program",
            Monitor::Source => "source",
        }
    }
}

/// What a `view.safeZones` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pick {
    /// The monitor it names; None for a menu pick, which is on the monitor whose menu it is.
    pub monitor: Option<Monitor>,
    /// The platform to show (`Some(None)`: off); None only reads what is shown.
    pub platform: Option<Option<Platform>>,
}

/// `view.safeZones {platform, monitor}` (`rest` is `safeZones`; the Program monitor unless
/// `monitor` says otherwise) or a menu pick (`rest` is `safeZones.<platform|off>`).
pub fn parse(rest: &str, params: &Value) -> Result<Pick, String> {
    match rest.strip_prefix("safeZones.") {
        Some("off") => Ok(Pick { monitor: None, platform: Some(None) }),
        Some(name) => {
            let p = Platform::from_name(name).ok_or_else(|| format!("unknown platform `{name}`"))?;
            Ok(Pick { monitor: None, platform: Some(Some(p)) })
        }
        None => {
            let monitor = match params.get("monitor").filter(|v| !v.is_null()) {
                None => Monitor::Program,
                Some(Value::String(m)) if m == "program" => Monitor::Program,
                Some(Value::String(m)) if m == "source" => Monitor::Source,
                Some(_) => return Err("view.safeZones: `monitor` is \"program\" or \"source\"".into()),
            };
            let platform = platform_p("view.safeZones", params, "platform").map_err(|e| e.to_string())?;
            Ok(Pick { monitor: Some(monitor), platform })
        }
    }
}

/// What `view.safeZones` answers: the platform `now` shown on `monitor`, and its zones and safe
/// area in the pixels of the monitor's `frame` (else [`DEFAULT_FRAME`]).
pub fn answer(now: Option<Platform>, frame: Option<(u32, u32)>, monitor: &str) -> Value {
    let mut v = zones_json(now, frame.unwrap_or(DEFAULT_FRAME));
    if let Some(o) = v.as_object_mut() {
        o.insert("monitor".into(), json!(monitor));
    }
    v
}

/// The engine's Platform Safe Zones `engine` when they changed since they were `seen` (an
/// agent's or a recipe's `view.safeZones` run straight on the session): what the Program monitor
/// shows from now on. `seen` follows.
pub fn changed(engine: Option<Platform>, seen: &mut Option<Platform>) -> Option<Option<Platform>> {
    if engine == *seen {
        return None;
    }
    *seen = engine;
    Some(engine)
}

/// A platform's name in the menus and on the monitor: its own name, or "All Vertical Platforms".
pub fn platform_label(p: Platform) -> &'static str {
    match p {
        Platform::Vertical => tl!("All Vertical Platforms"),
        _ => p.label(),
    }
}

/// What a monitor draws for a platform: plain shapes and text only (no logos, no mock-up of the
/// interface).
#[derive(Clone, Debug, PartialEq)]
pub struct Overlay {
    /// The parts the platform's interface covers, shares of the picture (translucent).
    pub covered: Vec<Area>,
    /// The safe area, outlined.
    pub safe: Area,
    /// The platform's name, in small text at the top of the safe area.
    pub label: &'static str,
}

/// What a monitor draws for platform `p`.
pub fn overlay(p: Platform) -> Overlay {
    Overlay { covered: p.zones().into_iter().map(|z| z.area).collect(), safe: p.safe_area(), label: platform_label(p) }
}

/// The size of the platform's name on a picture `height` points tall.
pub fn label_size(height: f32) -> f32 {
    if height.is_finite() { (height * 0.022).clamp(9.0, 14.0) } else { 9.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_picks_and_the_command_are_read() {
        let none = Value::Null;
        assert_eq!(parse("safeZones.off", &none), Ok(Pick { monitor: None, platform: Some(None) }));
        assert_eq!(parse("safeZones.tiktok", &none), Ok(Pick { monitor: None, platform: Some(Some(Platform::TikTok)) }));
        assert_eq!(
            parse("safeZones.reels", &json!({"monitor": "source"})),
            Ok(Pick { monitor: None, platform: Some(Some(Platform::Reels)) }),
            "a menu pick is on its own monitor"
        );
        assert!(parse("safeZones.snapchat", &none).unwrap_err().contains("snapchat"));
        assert_eq!(parse("safeZones", &json!({})), Ok(Pick { monitor: Some(Monitor::Program), platform: None }), "only reads");
        assert_eq!(parse("safeZones", &json!({"platform": "youtube"})), Ok(Pick { monitor: Some(Monitor::Program), platform: Some(Some(Platform::Youtube)) }));
        assert_eq!(parse("safeZones", &json!({"platform": null, "monitor": "source"})), Ok(Pick { monitor: Some(Monitor::Source), platform: Some(None) }));
        assert_eq!(parse("safeZones", &json!({"platform": "off", "monitor": null})), Ok(Pick { monitor: Some(Monitor::Program), platform: Some(None) }));
        // hostile values are refused
        for p in [json!({"platform": 7}), json!({"platform": "snapchat"}), json!({"monitor": "left", "platform": "reels"}), json!({"monitor": 1})] {
            assert!(parse("safeZones", &p).is_err(), "{p}");
        }
        assert!(parse("safeZones", &json!({"platform": "x".repeat(10_000)})).is_err());
    }

    #[test]
    fn the_answer_measures_the_zones_in_the_monitors_frame() {
        let v = answer(Some(Platform::Youtube), Some((540, 960)), Monitor::Program.name());
        assert_eq!((v["platform"].as_str(), v["monitor"].as_str(), v["frame"].clone()), (Some("youtube"), Some("program"), json!([540, 960])), "{v}");
        assert!(v["zones"].as_array().is_some_and(|z| z.len() >= 4), "{v}");
        let v = answer(Some(Platform::TikTok), None, Monitor::Source.name());
        assert_eq!((v["frame"].clone(), v["monitor"].as_str()), (json!([1080, 1920]), Some("source")));
        assert_eq!(answer(None, None, "program"), json!({"platform": null, "monitor": "program"}));
    }

    #[test]
    fn an_agents_change_reaches_the_program_monitor_once() {
        let mut seen = None;
        assert_eq!(changed(None, &mut seen), None);
        assert_eq!(changed(Some(Platform::Reels), &mut seen), Some(Some(Platform::Reels)));
        assert_eq!(seen, Some(Platform::Reels));
        assert_eq!(changed(Some(Platform::Reels), &mut seen), None, "once");
        assert_eq!(changed(None, &mut seen), Some(None), "turned off");
        assert_eq!(seen, None);
    }

    #[test]
    fn every_platform_draws_its_zones_around_its_safe_area() {
        for p in Platform::ALL {
            let o = overlay(p);
            assert!(o.covered.len() >= 4, "{p:?}");
            let s = o.safe;
            assert!(0.0 <= s.x0 && s.x0 < s.x1 && s.x1 <= 1.0 && 0.0 <= s.y0 && s.y0 < s.y1 && s.y1 <= 1.0, "{p:?}: {s:?}");
            for a in &o.covered {
                assert!((0.0..=1.0).contains(&a.x0) && (0.0..=1.0).contains(&a.y1), "{p:?}: {a:?}");
            }
            assert!(!o.label.is_empty());
        }
        assert_eq!(platform_label(Platform::Vertical), "All Vertical Platforms");
        assert_eq!(platform_label(Platform::Youtube), "YouTube Shorts");
        assert_eq!((label_size(100.0), label_size(2000.0), label_size(f32::NAN)), (9.0, 14.0, 9.0));
        assert!((label_size(500.0) - 11.0).abs() < 1e-3);
    }
}
