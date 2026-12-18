use super::*;
use serde_json::json;

const SCREEN: Rect = Rect {
    x: 0,
    y: 0,
    w: 1920,
    h: 1080,
};

#[test]
fn the_defaults_are_the_contracts() {
    let v = WindowPrefs::default().answer(&Can::ALL);
    assert_eq!(
        v,
        json!({
            "mode": "windowed", "size": "1200x800", "zoom": 1.0, "onTop": false, "rememberPlace": true,
            "launchAtLogin": false, "backgroundSaver": true, "closeKeepsRunning": true,
            "companion": {"on": false, "height": 200, "text": 1.0, "edge": "bottom", "width": "full",
                          "startWithApp": false, "hideWhenIdle": false, "only": false},
            "can": {"onTop": true, "launchAtLogin": true, "borderless": true, "fullscreen": true, "companion": true}
        })
    );
}

#[test]
fn numbers_clamp_to_the_nearest_preset() {
    let p = WindowPrefs::default()
        .merged(&json!({"zoom": 1.2, "companion": {"height": 999, "text": 1.4}}))
        .unwrap();
    assert_eq!(p.zoom, 1.15);
    assert_eq!(p.companion.height, 280);
    assert_eq!(p.companion.text, 1.5);
    let p = p
        .merged(&json!({"zoom": -5, "companion": {"height": 0, "text": 99}}))
        .unwrap();
    assert_eq!((p.zoom, p.companion.height, p.companion.text), (0.75, 100, 2.0));
}

#[test]
fn a_partial_update_changes_only_what_it_names_and_drops_unknown_keys_and_place() {
    let base = WindowPrefs {
        place: Some(Rect { x: 1, y: 2, w: 3, h: 4 }),
        ..WindowPrefs::default()
    };
    let p = base
        .merged(&json!({"mode": "borderless", "companion": {"edge": "top"}, "bogus": 1, "place": {"x": 9, "y": 9, "w": 9, "h": 9}}))
        .unwrap();
    assert_eq!(p.mode, Mode::Borderless);
    assert_eq!(p.companion.edge, Edge::Top);
    assert_eq!(p.companion.height, 200);
    assert_eq!(p.place, base.place);
    assert_eq!(p.merged(&json!({})).unwrap(), p);
}

#[test]
fn a_bad_value_is_an_error_and_the_old_prefs_stay() {
    let base = WindowPrefs::default();
    for bad in [
        json!([]),
        json!("x"),
        json!({"mode": "huge"}),
        json!({"mode": 3}),
        json!({"size": "1x1"}),
        json!({"zoom": "big"}),
        json!({"onTop": "yes"}),
        json!({"companion": 4}),
        json!({"companion": {"edge": "left"}}),
        json!({"companion": {"width": true}}),
        // a good key before a bad one still changes nothing
        json!({"onTop": true, "closeKeepsRunning": 1}),
    ] {
        assert!(base.merged(&bad).is_err(), "{bad}");
    }
    assert_eq!(base, WindowPrefs::default());
}

#[test]
fn what_the_computer_cannot_do_is_left_off() {
    let can = Can {
        on_top: false,
        launch_at_login: false,
        borderless: false,
        fullscreen: false,
        companion: false,
    };
    let p = WindowPrefs::default()
        .merged(&json!({"mode": "fullscreen", "onTop": true, "launchAtLogin": true, "companion": {"on": true, "startWithApp": true}}))
        .unwrap()
        .limited(&can);
    assert_eq!(p.mode, Mode::Windowed);
    assert!(!p.on_top && !p.launch_at_login && !p.companion.on && !p.companion.start_with_app);
    let kept = WindowPrefs::default()
        .merged(&json!({"onTop": true}))
        .unwrap()
        .limited(&Can::ALL);
    assert!(kept.on_top);
}

#[test]
fn a_place_off_every_screen_is_not_used() {
    let two = [
        SCREEN,
        Rect {
            x: 1920,
            y: 0,
            w: 1280,
            h: 800,
        },
    ];
    let on = |x, y, w, h| place_shows(&Rect { x, y, w, h }, &two);
    assert!(on(100, 100, 1200, 800));
    assert!(on(2000, 50, 1000, 700), "on the second screen");
    assert!(on(-1100, 100, 1200, 800), "only 100 pixels wide still show");
    assert!(!on(-1190, 100, 1200, 800), "10 pixels is not enough");
    assert!(!on(5000, 0, 1200, 800), "a screen was unplugged");
    assert!(!on(100, 1070, 1200, 800), "its title bar is below the screen");
    assert!(
        !place_shows(
            &Rect {
                x: 100,
                y: 100,
                w: 1200,
                h: 800
            },
            &[]
        ),
        "no screens"
    );
}

#[test]
fn the_window_opens_where_it_was_only_when_asked_and_still_visible() {
    let mut p = WindowPrefs {
        place: Some(Rect {
            x: 50,
            y: 60,
            w: 1200,
            h: 800,
        }),
        ..WindowPrefs::default()
    };
    assert_eq!(start_place(&p, &[SCREEN]), p.place);
    assert_eq!(start_place(&p, &[]), None);
    p.remember_place = false;
    assert_eq!(start_place(&p, &[SCREEN]), None);
}

#[test]
fn the_companion_hugs_the_bottom_or_top_edge_at_the_screens_width() {
    let c = CompanionPrefs::default();
    assert_eq!(
        companion_rect(&SCREEN, 1.0, &c),
        Rect {
            x: 0,
            y: 880,
            w: 1920,
            h: 200
        }
    );
    let top = CompanionPrefs {
        edge: Edge::Top,
        height: 280,
        ..c.clone()
    };
    assert_eq!(
        companion_rect(&SCREEN, 1.0, &top),
        Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 280
        }
    );
    let offset = Rect {
        x: 1920,
        y: -200,
        w: 2560,
        h: 1440,
    };
    assert_eq!(
        companion_rect(&offset, 2.0, &c),
        Rect {
            x: 1920,
            y: -200 + 1440 - 400,
            w: 2560,
            h: 400
        }
    );
}

#[test]
fn a_card_is_centred_and_never_wider_than_the_screen() {
    let card = CompanionPrefs {
        width: Width::Card,
        ..CompanionPrefs::default()
    };
    // 60% of 1920 is 1152, held to 1000.
    assert_eq!(
        companion_rect(&SCREEN, 1.0, &card),
        Rect {
            x: 460,
            y: 880,
            w: 1000,
            h: 200
        }
    );
    let small = Rect {
        x: 0,
        y: 0,
        w: 600,
        h: 400,
    };
    let r = companion_rect(&small, 1.0, &card);
    assert_eq!((r.x, r.w), (60, 480));
    let tiny = Rect {
        x: 0,
        y: 0,
        w: 300,
        h: 90,
    };
    let r = companion_rect(&tiny, 1.0, &card);
    assert_eq!((r.x, r.w, r.h, r.y), (0, 300, 90, 0), "it fits the screen");
}

#[test]
fn only_the_windows_own_origin_may_use_the_routes() {
    assert!(origin_allowed(None, "app://localhost"));
    assert!(origin_allowed(Some("app://localhost"), "app://localhost"));
    assert!(!origin_allowed(Some("https://evil.example"), "app://localhost"));
    assert!(!origin_allowed(Some("null"), "app://localhost"));
}

#[test]
fn prefs_are_saved_and_read_back_with_the_place() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load(dir.path()), WindowPrefs::default());
    let mut p = WindowPrefs::default()
        .merged(&json!({"zoom": 1.3, "mode": "borderless"}))
        .unwrap();
    p.place = Some(Rect {
        x: -5,
        y: 7,
        w: 1300,
        h: 900,
    });
    save(dir.path(), &p).unwrap();
    assert_eq!(load(dir.path()), p);
    assert!(!dir.path().join("window-prefs.json.tmp").exists());
}

#[test]
fn a_corrupt_file_gives_the_defaults_and_is_kept_as_bad() {
    for text in ["{not json", "[]", r#"{"mode":"huge"}"#, r#"{"zoom":"x"}"#] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), text).unwrap();
        assert_eq!(load(dir.path()), WindowPrefs::default(), "{text}");
        assert!(!dir.path().join(FILE).exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("window-prefs.json.bad")).unwrap(),
            text
        );
    }
}

#[test]
fn a_hand_edited_file_is_clamped_and_a_nonsense_place_dropped() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(FILE),
        r#"{"zoom": 1.6, "extra": true, "place": {"x":1,"y":1,"w":0,"h":5}}"#,
    )
    .unwrap();
    let p = load(dir.path());
    assert_eq!(p.zoom, 1.5);
    assert_eq!(p.place, None);
}

#[test]
fn the_page_is_told_when_it_is_in_the_background_and_when_it_is_back() {
    assert!(background_script(true).contains("setAttribute('data-background','1')"));
    assert!(background_script(false).contains("removeAttribute('data-background')"));
}

#[test]
fn the_companion_never_shows_a_blank_frame() {
    assert!(COMPANION_MISSING.contains("Companion is not available in this version of the app."));
    let script = companion_fallback_script();
    assert!(script.contains("data-companion"));
    assert!(script.contains("Companion is not available in this version of the app."));
    assert!(!script.contains("${"));
}

#[test]
fn the_companion_on_a_screen_that_reports_no_size_does_not_panic() {
    let empty = Rect {
        x: 10,
        y: 20,
        w: 0,
        h: 0,
    };
    for edge in [Edge::Bottom, Edge::Top] {
        for width in [Width::Full, Width::Card] {
            let c = CompanionPrefs {
                edge,
                width,
                ..CompanionPrefs::default()
            };
            let r = companion_rect(&empty, 1.0, &c);
            assert_eq!((r.x, r.y), (10, 20));
        }
    }
}

#[test]
fn companion_only_turns_the_companion_on_and_off_with_it() {
    let base = WindowPrefs::default();
    let only = base.merged(&serde_json::json!({"companion": {"only": true}})).unwrap();
    assert!(only.companion.only && only.companion.on);
    let off = only.merged(&serde_json::json!({"companion": {"on": false}})).unwrap();
    assert!(!off.companion.only && !off.companion.on);
    let back = only.merged(&serde_json::json!({"companion": {"only": false}})).unwrap();
    assert!(!back.companion.only && back.companion.on);
    assert!(base.merged(&serde_json::json!({"companion": {"only": "yes"}})).is_err());
}

#[test]
fn companion_only_is_dropped_where_the_computer_has_no_companion() {
    let only = WindowPrefs::default()
        .merged(&serde_json::json!({"companion": {"only": true}}))
        .unwrap();
    let limited = only.limited(&Can {
        companion: false,
        ..Can::ALL
    });
    assert!(!limited.companion.only && !limited.companion.on);
}
