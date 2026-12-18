use super::*;
use serde_json::json;

fn call(method: &str, path: &str, body: &str, prefs: &mut WindowPrefs) -> (u16, Value, Effect) {
    handle_window_route(method, path, body.as_bytes(), prefs, &Can::ALL)
}

#[test]
fn get_prefs_answers_the_prefs_and_what_the_computer_can_do() {
    let mut p = WindowPrefs::default();
    let (status, v, effect) = call("GET", "/this-computer/window/prefs", "", &mut p);
    assert_eq!((status, effect), (200, Effect::Nothing));
    assert_eq!(v["mode"], "windowed");
    assert_eq!(v["can"]["companion"], true);
    assert_eq!(p, WindowPrefs::default());
}

#[test]
fn put_prefs_merges_clamps_drops_unknown_keys_and_asks_to_apply() {
    let mut p = WindowPrefs::default();
    let (status, v, effect) = call(
        "PUT",
        "/this-computer/window/prefs",
        r#"{"zoom":1.2,"mode":"borderless","nope":1,"companion":{"edge":"top"}}"#,
        &mut p,
    );
    assert_eq!((status, effect), (200, Effect::Apply));
    assert_eq!(v["zoom"], 1.15);
    assert_eq!(v["mode"], "borderless");
    assert_eq!(v["companion"]["edge"], "top");
    assert!(v.get("nope").is_none());
    assert_eq!(p.zoom, 1.15);
}

#[test]
fn a_put_the_computer_cannot_do_is_left_off() {
    let mut p = WindowPrefs::default();
    let can = Can {
        on_top: false,
        ..Can::ALL
    };
    let (status, v, _) = handle_window_route("PUT", "/this-computer/window/prefs", br#"{"onTop":true}"#, &mut p, &can);
    assert_eq!(status, 200);
    assert_eq!(v["onTop"], false);
    assert_eq!(v["can"]["onTop"], false);
}

#[test]
fn a_bad_body_is_400_and_nothing_changes() {
    for bad in [
        "",
        "not json",
        "[]",
        "3",
        r#"{"mode":"huge"}"#,
        r#"{"onTop":"yes"}"#,
        r#"{"zoom":"a"}"#,
    ] {
        let mut p = WindowPrefs::default();
        let (status, v, effect) = call("PUT", "/this-computer/window/prefs", bad, &mut p);
        assert_eq!((status, effect), (400, Effect::Nothing), "{bad}");
        assert!(v["error"].is_string());
        assert_eq!(p, WindowPrefs::default(), "{bad}");
    }
}

#[test]
fn the_companion_is_shown_and_hidden_by_post() {
    let mut p = WindowPrefs::default();
    let (status, v, effect) = call("POST", "/this-computer/window/companion", r#"{"show":true}"#, &mut p);
    assert_eq!((status, effect), (200, Effect::Apply));
    assert_eq!(v["companion"]["on"], true);
    assert!(p.companion.on);
    let (status, _, _) = call("POST", "/this-computer/window/companion", r#"{"show":false}"#, &mut p);
    assert_eq!(status, 200);
    assert!(!p.companion.on);
}

#[test]
fn a_bad_companion_body_is_400_and_changes_nothing() {
    for bad in ["", "{}", r#"{"show":"yes"}"#, "true", "nope"] {
        let mut p = WindowPrefs::default();
        let (status, _, effect) = call("POST", "/this-computer/window/companion", bad, &mut p);
        assert_eq!((status, effect), (400, Effect::Nothing), "{bad}");
        assert!(!p.companion.on);
    }
    let mut p = WindowPrefs::default();
    let no = Can {
        companion: false,
        ..Can::ALL
    };
    let (status, _, _) = handle_window_route(
        "POST",
        "/this-computer/window/companion",
        br#"{"show":true}"#,
        &mut p,
        &no,
    );
    assert_eq!(status, 400);
    assert!(!p.companion.on);
}

#[test]
fn focus_brings_the_main_window_forward() {
    let mut p = WindowPrefs::default();
    let (status, v, effect) = call("POST", "/this-computer/window/focus", "", &mut p);
    assert_eq!((status, effect), (200, Effect::Focus));
    assert_eq!(v, json!({"ok": true}));
}

#[test]
fn other_methods_and_paths_are_refused() {
    let mut p = WindowPrefs::default();
    for (m, path, want) in [
        ("DELETE", "/this-computer/window/prefs", 405),
        ("GET", "/this-computer/window/focus", 405),
        ("PUT", "/this-computer/window/companion", 405),
        ("GET", "/this-computer/window/other", 404),
        ("GET", "/this-computer/window", 404),
        ("GET", "/this-computer/windows/prefs", 404),
        ("GET", "/api/prefs", 404),
    ] {
        let (status, _, effect) = call(m, path, "", &mut p);
        assert_eq!((status, effect), (want, Effect::Nothing), "{m} {path}");
    }
    assert_eq!(call("GET", "/this-computer/window/prefs?x=1", "", &mut p).0, 200);
}

#[test]
fn window_paths_are_told_apart_from_the_agents() {
    assert!(is_window_path("/this-computer/window/prefs"));
    assert!(is_window_path("/this-computer/window"));
    assert!(!is_window_path("/this-computer/windows"));
    assert!(!is_window_path("/this-computer/api/link"));
}
