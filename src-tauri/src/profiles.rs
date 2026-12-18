//! Focus profiles (1.9): Normal, Gaming, Working, Sleeping — on the tray and in Settings →
//! Notifications. Each profile remembers the pop-up settings the user had while it was on (game
//! mode, do not disturb, the RAM saver, pop-ups on/off and which apps pop up); switching saves the
//! current ones into the profile left and puts back the ones of the profile picked. A profile never
//! used starts from its own defaults (Gaming: game mode and the RAM saver; Sleeping: do not
//! disturb until turned off; Working and Normal: as things are).

use serde_json::{json, Map, Value};

pub const PROFILES: [&str; 4] = ["normal", "gaming", "working", "sleeping"];

/// The settings a profile keeps (besides each app's "popups" switch, kept as `appPopups`).
pub const KEYS: [&str; 4] = ["popupQuietFullscreen", "dndUntil", "ramSaver", "popups"];

/// What a profile keeps, from the settings now. `app_popups`: each app's own pop-up switch.
pub fn snapshot(get: impl Fn(&str) -> Value, app_popups: Map<String, Value>) -> Value {
    let mut m: Map<String, Value> = KEYS.iter().map(|k| (k.to_string(), get(k))).collect();
    // a do-not-disturb that runs out is not kept (it would come back already over, or come back
    // later than meant): only "until I turn it off" is
    if m.get("dndUntil").and_then(Value::as_i64) != Some(-1) {
        m.insert("dndUntil".into(), json!(0));
    }
    m.insert("appPopups".into(), Value::Object(app_popups));
    Value::Object(m)
}

/// A profile used for the first time: `now` (the settings as they are) with that profile's own
/// changes on top.
pub fn first_time(id: &str, now: &Value) -> Value {
    let mut v = now.clone();
    match id {
        "gaming" => {
            v["popupQuietFullscreen"] = json!(true);
            v["ramSaver"] = json!("saver");
            v["dndUntil"] = json!(0);
        }
        "sleeping" => v["dndUntil"] = json!(-1),
        "working" => {
            v["popupQuietFullscreen"] = json!(false);
            v["dndUntil"] = json!(0);
        }
        _ => {}
    }
    v
}

/// Checks in a row without the game before it counts as gone (one check every 4 s).
pub const GAME_GONE_TICKS: u32 = 3;

/// Whether the game still counts as there, and the new count of checks without it: ChatDock's own
/// window in front (the panel, the mini chat) is part of playing, and an alt-tab of a few seconds
/// doesn't end the game. (game in front, ChatDock in front, checks without it so far)
pub fn game_seen(in_front: bool, ours_in_front: bool, gone: u32) -> (bool, u32) {
    if in_front || ours_in_front {
        return (true, 0);
    }
    let gone = gone + 1;
    (gone < GAME_GONE_TICKS, gone)
}

/// The profile to switch to when a full-screen game comes or goes, with "Gaming during full-screen
/// games" on: (new profile, the one to come back to).
pub fn auto_switch(game: bool, current: &str, came_from: Option<&str>) -> Option<(String, Option<String>)> {
    match (game, came_from) {
        (true, None) if current != "gaming" => Some(("gaming".into(), Some(current.to_string()))),
        (false, Some(back)) if current == "gaming" => Some((back.to_string(), None)),
        // the user picked another profile during the game: nothing to come back to
        (_, Some(_)) if current != "gaming" => Some((current.to_string(), None)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_game_counts_as_gone_only_after_a_while_and_not_for_our_own_windows() {
        // in front: there
        assert_eq!(game_seen(true, false, 2), (true, 0));
        // ChatDock in front (the panel, the mini chat) during the game: still there
        assert_eq!(game_seen(false, true, 0), (true, 0));
        // something else in front: still counted as there for the first ticks
        assert_eq!(game_seen(false, false, 0), (true, 1));
        assert_eq!(game_seen(false, false, 1), (true, 2));
        assert_eq!(game_seen(false, false, 2), (false, 3));
        assert_eq!(game_seen(false, false, 3), (false, 4));
    }

    fn settings(dnd: i64) -> impl Fn(&str) -> Value {
        move |k: &str| match k {
            "popupQuietFullscreen" => json!(false),
            "dndUntil" => json!(dnd),
            "ramSaver" => json!("off"),
            "popups" => json!(true),
            _ => Value::Null,
        }
    }

    #[test]
    fn a_profile_keeps_the_pop_up_settings_and_only_an_endless_do_not_disturb() {
        let apps = json!({ "discord": false }).as_object().cloned().unwrap();
        let s = snapshot(settings(-1), apps.clone());
        assert_eq!(s["dndUntil"], -1);
        assert_eq!(s["appPopups"]["discord"], false);
        assert_eq!(s["ramSaver"], "off");
        // "for 1 hour" is not kept
        assert_eq!(snapshot(settings(1_900_000_000_000), apps)["dndUntil"], 0);
    }

    #[test]
    fn each_profile_starts_from_its_own_defaults() {
        let now = snapshot(settings(0), Map::new());
        let g = first_time("gaming", &now);
        assert_eq!((g["popupQuietFullscreen"].clone(), g["ramSaver"].clone()), (json!(true), json!("saver")));
        assert_eq!(first_time("sleeping", &now)["dndUntil"], -1);
        assert_eq!(first_time("working", &now)["popupQuietFullscreen"], false);
        assert_eq!(first_time("normal", &now), now);
    }

    #[test]
    fn gaming_comes_with_a_full_screen_game_and_goes_back_after_it() {
        assert_eq!(auto_switch(true, "working", None), Some(("gaming".into(), Some("working".into()))));
        assert_eq!(auto_switch(true, "gaming", Some("working")), None); // still playing
        assert_eq!(auto_switch(false, "gaming", Some("working")), Some(("working".into(), None)));
        assert_eq!(auto_switch(true, "gaming", None), None); // the user had picked Gaming: stays
        assert_eq!(auto_switch(false, "gaming", None), None);
        // picked Sleeping during the game: stays Sleeping, nothing to come back to
        assert_eq!(auto_switch(false, "sleeping", Some("working")), Some(("sleeping".into(), None)));
    }
}
