//! "Why no pop-ups?" (1.9): Settings → Notifications lists, green or red, each thing that decides
//! whether a message pops up right now. The same list (in English, app ids only) goes into Report a
//! bug.

/// One app's part.
pub struct AppFacts {
    pub id: &'static str,
    pub name: &'static str,
    pub popups: bool,
    pub asleep: bool,
    pub logged_out: bool,
    /// keyword alerts: only messages with its words pop up
    pub words: bool,
}

/// What the list is made from.
pub struct Facts {
    pub popups: bool,
    pub dnd: bool,
    pub quiet_now: bool,
    pub game_holds: bool,
    /// a panel hotkey is set but another program has it
    pub hotkey_taken: bool,
    pub apps: Vec<AppFacts>,
}

/// A line: fine or not, its text's key, and the app it is about (if any).
#[derive(Debug, PartialEq)]
pub struct Line {
    pub ok: bool,
    pub key: &'static str,
    pub app: Option<(&'static str, &'static str)>,
}

fn line(ok: bool, key: &'static str) -> Line {
    Line { ok, key, app: None }
}

pub fn lines(f: &Facts) -> Vec<Line> {
    let mut out = vec![
        line(f.popups, if f.popups { "health.popupsOn" } else { "health.popupsOff" }),
        line(!f.dnd, if f.dnd { "health.dndOn" } else { "health.dndOff" }),
    ];
    if f.quiet_now {
        out.push(line(false, "health.quietNow"));
    }
    if f.game_holds {
        out.push(line(false, "health.gameNow"));
    }
    if f.hotkey_taken {
        out.push(line(false, "health.hotkeyTaken"));
    }
    for a in &f.apps {
        let key = if !a.popups {
            "health.appOff"
        } else if a.logged_out {
            "health.appOut"
        } else if a.asleep {
            "health.appAsleep"
        } else if a.words {
            "health.appWords"
        } else {
            "health.appOk"
        };
        out.push(Line { ok: key == "health.appOk", key, app: Some((a.id, a.name)) });
    }
    out
}

/// The list for Report a bug: "dnd on, instagram logged out" (only what is not fine).
pub fn report(lines: &[Line]) -> String {
    let bad: Vec<String> = lines
        .iter()
        .filter(|l| !l.ok)
        .map(|l| {
            let what = l.key.trim_start_matches("health.");
            match l.app {
                Some((id, _)) => format!("{id} {what}"),
                None => what.to_string(),
            }
        })
        .collect();
    if bad.is_empty() {
        "all fine".into()
    } else {
        bad.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &'static str) -> AppFacts {
        AppFacts { id, name: id, popups: true, asleep: false, logged_out: false, words: false }
    }

    fn fine() -> Facts {
        Facts {
            popups: true,
            dnd: false,
            quiet_now: false,
            game_holds: false,
            hotkey_taken: false,
            apps: vec![app("instagram"), app("discord")],
        }
    }

    #[test]
    fn all_green_when_nothing_holds_the_pop_ups_back() {
        let l = lines(&fine());
        assert!(l.iter().all(|l| l.ok), "{l:?}");
        assert_eq!(l.len(), 4);
        assert_eq!(report(&l), "all fine");
    }

    #[test]
    fn each_thing_that_holds_them_back_is_a_red_line() {
        let mut f = fine();
        f.dnd = true;
        f.quiet_now = true;
        f.game_holds = true;
        f.apps[0].logged_out = true;
        f.apps[1].asleep = true;
        f.hotkey_taken = true;
        let l = lines(&f);
        let red: Vec<&str> = l.iter().filter(|l| !l.ok).map(|l| l.key).collect();
        assert_eq!(red, ["health.dndOn", "health.quietNow", "health.gameNow", "health.hotkeyTaken", "health.appOut", "health.appAsleep"]);
        assert_eq!(report(&l), "dndOn, quietNow, gameNow, hotkeyTaken, instagram appOut, discord appAsleep");
    }

    #[test]
    fn an_app_with_keyword_alerts_says_so() {
        let mut f = fine();
        f.apps[1].words = true;
        let l = lines(&f);
        assert_eq!(l.iter().find(|l| l.app.map(|a| a.0) == Some("discord")).unwrap().key, "health.appWords");
        f.apps[1].asleep = true; // asleep is said first: nothing comes at all
        assert_eq!(lines(&f).iter().find(|l| l.app.map(|a| a.0) == Some("discord")).unwrap().key, "health.appAsleep");
    }

    #[test]
    fn an_apps_own_switch_is_said_before_its_login_or_sleep() {
        let mut f = fine();
        f.apps[0].popups = false;
        f.apps[0].logged_out = true;
        assert_eq!(lines(&f)[2].key, "health.appOff");
        f.popups = false;
        assert_eq!(lines(&f)[0], Line { ok: false, key: "health.popupsOff", app: None });
    }
}
