use super::*;

fn with_port(port: u16) -> ConfigFile {
    ConfigFile {
        machine: MachineConfig {
            port: Some(port),
            ..MachineConfig::default()
        },
        ..ConfigFile::default()
    }
}

#[test]
fn lane_scaling_and_the_chore_lane_are_read_and_a_bad_one_is_dropped_not_fatal() {
    let read = |v: Value| serde_json::from_value::<MachineConfig>(v).unwrap();
    let cfg = read(serde_json::json!({ "lanes": 3, "choreLane": 3, "laneScaling": { "base": 1, "belowUsedPct": 80 } }));
    assert_eq!(cfg.chore_lane, Some(3));
    assert_eq!(
        cfg.lane_scaling,
        Some(LaneScaling {
            base: 1,
            below_used_pct: 80.0
        })
    );
    let bad = read(serde_json::json!({ "lanes": 3, "choreLane": 0, "laneScaling": { "base": "one" } }));
    assert_eq!((bad.chore_lane, bad.lane_scaling, bad.lanes), (None, None, 3));
    let missing = read(serde_json::json!({}));
    assert_eq!((missing.chore_lane, missing.lane_scaling), (None, None));
}

#[test]
fn the_expert_idle_time_is_the_files_minutes_and_a_bad_or_missing_one_is_thirty() {
    let read = |v: Value| serde_json::from_value::<MachineConfig>(v).unwrap();
    let secs = |v: Value| read(v).expert_idle().as_secs();
    assert_eq!(secs(serde_json::json!({ "expertIdleMinutes": 5 })), 5 * 60);
    assert_eq!(secs(serde_json::json!({})), 30 * 60);
    assert_eq!(
        MachineConfig::default().expert_idle(),
        crate::expert::IDLE,
        "the default session's own idle"
    );
    assert_eq!(secs(serde_json::json!({ "expertIdleMinutes": 0 })), 30 * 60);
    assert_eq!(secs(serde_json::json!({ "expertIdleMinutes": -3 })), 30 * 60);
    assert_eq!(secs(serde_json::json!({ "expertIdleMinutes": "soon" })), 30 * 60);
}

#[test]
fn port_prefers_the_env_then_the_file_then_the_callers_default() {
    let env = Env::from_pairs([("RETASKABLE_PORT", "4800")]);
    assert_eq!(port(&with_port(4900), &env, DEFAULT_PORT), 4800);
    assert_eq!(port(&with_port(4900), &Env::empty(), DEFAULT_PORT), 4900);
    assert_eq!(port(&ConfigFile::default(), &Env::empty(), DEFAULT_PORT), DEFAULT_PORT);
    let bad = Env::from_pairs([("RETASKABLE_PORT", "nope")]);
    assert_eq!(port(&ConfigFile::default(), &bad, DEFAULT_PORT), DEFAULT_PORT);
    // An unparseable env value falls through to the file, not straight to the default.
    assert_eq!(port(&with_port(4900), &bad, DEFAULT_PORT), 4900);
}

#[test]
fn with_no_port_in_the_file_either_it_falls_back_to_the_callers_default() {
    // installers/03-the-bundle-agent-bundle.md section 3.13: the final fallback is this
    // build's own default (a Staging release build's 4701), not a hardcoded 4700.
    assert_eq!(port(&ConfigFile::default(), &Env::empty(), 4701), 4701);
}

#[test]
fn a_zero_env_port_is_not_used_either() {
    let zero = Env::from_pairs([("RETASKABLE_PORT", "0")]);
    assert_eq!(port(&with_port(4900), &zero, DEFAULT_PORT), 4900);
    assert_eq!(port(&ConfigFile::default(), &zero, DEFAULT_PORT), DEFAULT_PORT);
}

#[test]
fn a_zero_port_in_the_file_is_not_used_either() {
    // Binding port 0 asks the OS for a random ephemeral port, not the documented
    // fallback, so a zero in config.json is as invalid as a zero env value.
    assert_eq!(port(&with_port(0), &Env::empty(), DEFAULT_PORT), DEFAULT_PORT);
}

#[test]
fn a_privileged_port_below_1024_is_not_used_either() {
    // agent-settings.md section 3.1: the documented valid range is 1024 to 65535,
    // so a sub-1024 port (env or file) is as invalid as zero and falls through too.
    let low_env = Env::from_pairs([("RETASKABLE_PORT", "80")]);
    assert_eq!(port(&with_port(4900), &low_env, DEFAULT_PORT), 4900);
    assert_eq!(port(&ConfigFile::default(), &low_env, DEFAULT_PORT), DEFAULT_PORT);
    assert_eq!(port(&with_port(80), &Env::empty(), DEFAULT_PORT), DEFAULT_PORT);
    assert_eq!(port(&with_port(1024), &Env::empty(), DEFAULT_PORT), 1024);
}

#[test]
fn a_port_at_the_top_of_the_documented_range_is_used() {
    // agent-settings.md section 3.1: the documented valid range runs up to 65535,
    // so the top of the range is as valid as the bottom (already covered at 1024).
    let top_env = Env::from_pairs([("RETASKABLE_PORT", "65535")]);
    assert_eq!(port(&ConfigFile::default(), &top_env, DEFAULT_PORT), 65535);
    assert_eq!(port(&with_port(65535), &Env::empty(), DEFAULT_PORT), 65535);
}

#[test]
fn poll_interval_sec_prefers_the_env_then_the_file_then_the_default() {
    let env = Env::from_pairs([("RETASKABLE_POLL_SEC", "30")]);
    let mut cfg = ConfigFile::default();
    cfg.machine.poll_interval_sec = 20;
    assert_eq!(poll_interval_sec(&cfg, &env), 30);
    assert_eq!(poll_interval_sec(&cfg, &Env::empty()), 20);
    assert_eq!(poll_interval_sec(&ConfigFile::default(), &Env::empty()), 10);
}

#[test]
fn poll_interval_sec_outside_2_to_3600_falls_through_to_the_file() {
    let mut cfg = ConfigFile::default();
    cfg.machine.poll_interval_sec = 20;
    let too_low = Env::from_pairs([("RETASKABLE_POLL_SEC", "1")]);
    let too_high = Env::from_pairs([("RETASKABLE_POLL_SEC", "3601")]);
    let not_a_number = Env::from_pairs([("RETASKABLE_POLL_SEC", "soon")]);
    assert_eq!(poll_interval_sec(&cfg, &too_low), 20);
    assert_eq!(poll_interval_sec(&cfg, &too_high), 20);
    assert_eq!(poll_interval_sec(&cfg, &not_a_number), 20);
    // The documented range's ends are both valid.
    let low_end = Env::from_pairs([("RETASKABLE_POLL_SEC", "2")]);
    let high_end = Env::from_pairs([("RETASKABLE_POLL_SEC", "3600")]);
    assert_eq!(poll_interval_sec(&cfg, &low_end), 2);
    assert_eq!(poll_interval_sec(&cfg, &high_end), 3600);
}

#[test]
fn ci_slots_prefers_the_env_then_the_file_then_the_default_of_1() {
    let mut cfg = ConfigFile::default();
    cfg.machine.ci_slots = 3;
    assert_eq!(ci_slots(&cfg, &Env::from_pairs([("RETASKABLE_CI_SLOTS", "5")])), 5);
    assert_eq!(ci_slots(&cfg, &Env::empty()), 3);
    assert_eq!(ci_slots(&ConfigFile::default(), &Env::empty()), 1);
}

#[test]
fn expert_only_prefers_the_env_then_the_file_and_is_off_by_default() {
    let mut cfg = ConfigFile::default();
    assert!(!expert_only(&cfg, &Env::empty()));
    cfg.machine.expert_only = Some(true);
    assert!(expert_only(&cfg, &Env::empty()));
    for (v, want) in [
        ("1", true),
        ("TRUE", true),
        ("yes", true),
        ("on", true),
        ("0", false),
        ("False", false),
        ("no", false),
        ("off", false),
    ] {
        assert_eq!(
            expert_only(&cfg, &Env::from_pairs([("RETASKABLE_EXPERT_ONLY", v)])),
            want,
            "{v}"
        );
    }
    // Anything else falls through to the file.
    assert!(expert_only(
        &cfg,
        &Env::from_pairs([("RETASKABLE_EXPERT_ONLY", "maybe")])
    ));
    cfg.machine.expert_only = None;
    assert!(!expert_only(
        &cfg,
        &Env::from_pairs([("RETASKABLE_EXPERT_ONLY", "maybe")])
    ));
}

#[test]
fn no_experts_prefers_the_env_then_the_file_is_off_by_default_and_expert_only_wins() {
    let mut cfg = ConfigFile::default();
    assert!(!no_experts(&cfg, &Env::empty()));
    cfg.machine.no_experts = Some(true);
    assert!(no_experts(&cfg, &Env::empty()));
    for (v, want) in [("1", true), ("ON", true), ("0", false), ("off", false), ("maybe", true)] {
        assert_eq!(
            no_experts(&cfg, &Env::from_pairs([("RETASKABLE_NO_EXPERTS", v)])),
            want,
            "{v}"
        );
    }
    let both = Env::from_pairs([("RETASKABLE_EXPERT_ONLY", "1")]);
    assert!(!no_experts(&cfg, &both), "expert only wins");
    assert!(no_experts_set(&cfg, &both));
    let cfg = crate::config::parse(r#"{"version":2,"projects":[],"noExperts":"yes"}"#).unwrap();
    assert_eq!(cfg.machine.no_experts, None);
}

#[test]
fn a_file_expert_only_that_is_not_a_boolean_is_dropped_and_ci_slots_is_0_while_it_is_on() {
    let cfg = crate::config::parse(r#"{"version":2,"projects":[],"expertOnly":"yes","ciSlots":3}"#).unwrap();
    assert_eq!(cfg.machine.expert_only, None);
    assert_eq!(ci_slots(&cfg, &Env::empty()), 3);
    let cfg = crate::config::parse(r#"{"version":2,"projects":[],"expertOnly":true,"ciSlots":3}"#).unwrap();
    assert_eq!(ci_slots(&cfg, &Env::empty()), 0);
    assert_eq!(ci_slots(&cfg, &Env::from_pairs([("RETASKABLE_CI_SLOTS", "5")])), 0);
    assert_eq!(
        ci_slots(
            &cfg,
            &Env::from_pairs([("RETASKABLE_EXPERT_ONLY", "off"), ("RETASKABLE_CI_SLOTS", "5")])
        ),
        5
    );
}

#[test]
fn ci_slots_accepts_0_to_8_and_anything_else_falls_through() {
    let mut cfg = ConfigFile::default();
    cfg.machine.ci_slots = 2;
    for (v, want) in [("0", 0), ("8", 8), ("-1", 2), ("9", 2), ("two", 2), ("1.5", 2), ("", 2)] {
        assert_eq!(
            ci_slots(&cfg, &Env::from_pairs([("RETASKABLE_CI_SLOTS", v)])),
            want,
            "{v}"
        );
    }
    cfg.machine.ci_slots = 9;
    assert_eq!(ci_slots(&cfg, &Env::empty()), 1);
}

#[test]
fn lanes_prefers_the_env_then_the_file_then_the_default() {
    let env = Env::from_pairs([("RETASKABLE_LANES", "8")]);
    let mut cfg = ConfigFile::default();
    cfg.machine.lanes = 4;
    assert_eq!(lanes(&cfg, &env), 8);
    assert_eq!(lanes(&cfg, &Env::empty()), 4);
    assert_eq!(lanes(&ConfigFile::default(), &Env::empty()), 2);
}

#[test]
fn lanes_outside_1_to_64_falls_through_to_the_file() {
    let mut cfg = ConfigFile::default();
    cfg.machine.lanes = 4;
    let too_low = Env::from_pairs([("RETASKABLE_LANES", "0")]);
    let too_high = Env::from_pairs([("RETASKABLE_LANES", "65")]);
    assert_eq!(lanes(&cfg, &too_low), 4);
    assert_eq!(lanes(&cfg, &too_high), 4);
    let low_end = Env::from_pairs([("RETASKABLE_LANES", "1")]);
    let high_end = Env::from_pairs([("RETASKABLE_LANES", "64")]);
    assert_eq!(lanes(&cfg, &low_end), 1);
    assert_eq!(lanes(&cfg, &high_end), 64);
}

#[test]
fn local_model_env_turns_it_on_with_that_models_name() {
    let env = Env::from_pairs([("RETASKABLE_LOCAL_MODEL", "llama3.1")]);
    let result = local_model(&ConfigFile::default(), &env);
    assert!(result.enabled);
    assert_eq!(result.model, "llama3.1");
    // The file's own address is kept; RETASKABLE_LOCAL_URL wasn't set.
    assert_eq!(result.base_url, default_local_base_url());
}

#[test]
fn local_model_env_off_values_turn_it_off() {
    let mut cfg = ConfigFile::default();
    cfg.machine.local.enabled = true;
    cfg.machine.local.model = "llama3.1".to_string();
    for off in ["off", "false", "0", "no", "OFF"] {
        let env = Env::from_pairs([("RETASKABLE_LOCAL_MODEL", off)]);
        assert!(!local_model(&cfg, &env).enabled, "{off} should turn it off");
    }
}

#[test]
fn local_model_env_falls_through_to_the_file_when_invalid() {
    let mut cfg = ConfigFile::default();
    cfg.machine.local.enabled = true;
    cfg.machine.local.model = "llama3.1".to_string();
    // Over 100 characters, and a character outside the documented set.
    let too_long = "a".repeat(101);
    let env = Env::from_pairs([("RETASKABLE_LOCAL_MODEL", too_long)]);
    let result = local_model(&cfg, &env);
    assert!(result.enabled);
    assert_eq!(result.model, "llama3.1");
    let bad_char = Env::from_pairs([("RETASKABLE_LOCAL_MODEL", "model name")]);
    assert_eq!(local_model(&cfg, &bad_char).model, "llama3.1");
}

#[test]
fn local_model_url_env_sets_its_address() {
    let env = Env::from_pairs([("RETASKABLE_LOCAL_URL", "http://10.0.0.5:11436")]);
    assert_eq!(
        local_model(&ConfigFile::default(), &env).base_url,
        "http://10.0.0.5:11436"
    );
}

#[test]
fn local_model_url_env_with_no_scheme_or_a_user_falls_through_to_the_file() {
    let cfg = ConfigFile::default();
    let no_scheme = Env::from_pairs([("RETASKABLE_LOCAL_URL", "10.0.0.5:11436")]);
    let with_user = Env::from_pairs([("RETASKABLE_LOCAL_URL", "http://me:pw@10.0.0.5:11436")]);
    assert_eq!(local_model(&cfg, &no_scheme).base_url, default_local_base_url());
    assert_eq!(local_model(&cfg, &with_user).base_url, default_local_base_url());
}

fn file_with(json: &str) -> ConfigFile {
    ConfigFile {
        machine: serde_json::from_str(json).unwrap(),
        ..ConfigFile::default()
    }
}

#[test]
fn engine_choice_missing_is_empty() {
    let result = engine_choice(&ConfigFile::default(), &Env::empty());
    assert_eq!(result, EngineChoiceConfig::default());
}

#[test]
fn the_files_engine_is_the_one_company_with_no_role_or_lane_left() {
    let cfg = file_with(r#"{ "engine": "codex" }"#);
    let result = engine_choice(&cfg, &Env::empty());
    assert_eq!(result.default, Some(Engine::Codex));
    assert_eq!(result.roles, RoleEngines::default());
    assert!(result.lanes.is_empty());
}

#[test]
fn the_new_engine_wins_over_an_older_engine_choice_beside_it() {
    let cfg = file_with(r#"{ "engine": "pi", "engineChoice": { "default": "cursor" } }"#);
    assert_eq!(engine_choice(&cfg, &Env::empty()).default, Some(Engine::Pi));
}

// The migration of an older config (setup-wizard.md section 3.8): the engine the building work ran on, else the default,
// else the first lane's own. Roles and lanes are gone afterwards.
#[test]
fn an_older_engine_choice_migrates_to_the_building_works_engine() {
    let cfg = file_with(
        r#"{ "engineChoice": { "default": "claude", "roles": { "implementer": "cursor", "review": "codex" },
             "lanes": ["codex", "claude"] } }"#,
    );
    let result = engine_choice(&cfg, &Env::empty());
    assert_eq!(result.default, Some(Engine::Cursor));
    assert_eq!(result.roles, RoleEngines::default());
    assert!(result.lanes.is_empty());
}

#[test]
fn an_older_default_alone_migrates_to_it() {
    let cfg = file_with(r#"{ "engineChoice": { "default": "codex", "roles": { "planner": "claude" } } }"#);
    assert_eq!(engine_choice(&cfg, &Env::empty()).default, Some(Engine::Codex));
}

#[test]
fn an_older_lane_list_alone_migrates_to_its_first_named_engine() {
    let cfg = file_with(r#"{ "engineChoice": { "lanes": ["default", "cursor", "claude"] } }"#);
    assert_eq!(engine_choice(&cfg, &Env::empty()).default, Some(Engine::Cursor));
    let none = file_with(r#"{ "engineChoice": { "lanes": ["default"] } }"#);
    assert_eq!(engine_choice(&none, &Env::empty()).default, None);
}

#[test]
fn an_older_cursor_models_block_migrates_to_the_three_tiers_and_the_new_names_win() {
    let cfg = file_with(
        r#"{ "cursor": { "models": { "top": "gpt-5", "implementer": "sonnet-4.5", "scout": "fast" } },
             "models": { "fast": "gpt-5-mini" } }"#,
    );
    let got = tier_models(&cfg, &Env::empty());
    assert_eq!(got.top.as_deref(), Some("gpt-5"));
    assert_eq!(got.implementer.as_deref(), Some("gpt-5-mini"));
    assert_eq!(got.scout.as_deref(), Some("fast"));
}

#[test]
fn the_tier_models_read_from_models_and_a_bad_name_is_left_out() {
    let cfg =
        file_with(r#"{ "models": { "opusAbovePct": 60, "smart": "claude-opus-4-1", "fast": "--force", "cheap": 3 } }"#);
    let got = tier_models(&cfg, &Env::empty());
    assert_eq!(got.top.as_deref(), Some("claude-opus-4-1"));
    assert_eq!((got.implementer, got.scout), (None, None));
    assert_eq!(cfg.machine.models.opus_above_pct, 60);
}

#[test]
fn the_engine_variable_wins_and_an_unknown_one_falls_through() {
    let cfg = file_with(r#"{ "engine": "pi" }"#);
    assert_eq!(
        engine_choice(&cfg, &Env::from_pairs([("RETASKABLE_ENGINE", "codex")])).default,
        Some(Engine::Codex)
    );
    assert_eq!(
        engine_choice(&cfg, &Env::from_pairs([("RETASKABLE_ENGINE", "steam")])).default,
        Some(Engine::Pi)
    );
}

#[test]
fn the_older_engines_variable_replaces_the_file_and_is_migrated_the_same_way() {
    let cfg = file_with(r#"{ "engine": "pi" }"#);
    let env = Env::from_pairs([(
        "RETASKABLE_ENGINES",
        "default=cursor,implementer=local,lanes=claude+codex",
    )]);
    let result = engine_choice(&cfg, &env);
    assert_eq!(result.default, Some(Engine::Local));
    assert_eq!(result.roles, RoleEngines::default());
    assert!(result.lanes.is_empty());
    // A bare engine, and one that is unknown (which leaves nothing named).
    let bare = engine_choice(&cfg, &Env::from_pairs([("RETASKABLE_ENGINES", "codex")]));
    assert_eq!(bare.default, Some(Engine::Codex));
    let steam = engine_choice(&cfg, &Env::from_pairs([("RETASKABLE_ENGINES", "steam")]));
    assert_eq!(steam, EngineChoiceConfig::default());
}

#[test]
fn engine_choice_and_cursor_models_read_from_json_the_way_the_file_spells_them() {
    let json = r#"{
        "engineChoice": {
            "default": "cursor",
            "roles": { "implementer": "local" },
            "lanes": ["claude", "claude", "cursor", "default"]
        },
        "cursor": { "models": { "top": "gpt-5", "implementer": "auto", "scout": "" } }
    }"#;
    let cfg: MachineConfig = serde_json::from_str(json).unwrap();
    assert_eq!(cfg.engine_choice.default, Some(Engine::Cursor));
    assert_eq!(cfg.engine_choice.roles.implementer, Some(Engine::Local));
    assert_eq!(cfg.engine_choice.roles.planner, None);
    // The file's lanes go through the same lenient reading as the environment's: a trailing
    // "default" entry is dropped (lanesOf).
    assert_eq!(
        cfg.engine_choice.lanes,
        vec![LaneEngine::Claude, LaneEngine::Claude, LaneEngine::Cursor]
    );
    let resolved = cursor_models(
        &ConfigFile {
            machine: cfg,
            ..ConfigFile::default()
        },
        &Env::empty(),
    );
    assert_eq!(resolved.top, Some("gpt-5".to_string()));
    assert_eq!(resolved.implementer, Some("auto".to_string()));
    // An empty string is no name at all, so it reads as auto (None).
    assert_eq!(resolved.scout, None);
}

#[test]
fn an_unknown_engine_in_the_file_reads_as_none_instead_of_failing() {
    // "pi" is a real engine (engines.md section 13): it must parse, case and all. "steam" is
    // not an engine at all, and a lane holding one must not fail the whole config load either.
    let json = r#"{
        "engineChoice": {
            "default": "PI",
            "roles": { "implementer": "steam" },
            "lanes": ["claude", "steam"]
        }
    }"#;
    let cfg: MachineConfig = serde_json::from_str(json).unwrap();
    assert_eq!(cfg.engine_choice.default, Some(Engine::Pi));
    assert_eq!(cfg.engine_choice.roles.implementer, None);
    // One bad lane entry drops the whole list rather than just that entry.
    assert!(cfg.engine_choice.lanes.is_empty());
}

#[test]
fn codex_is_an_engine_and_a_lane_pick() {
    let json = r#"{
        "engineChoice": {
            "default": "codex",
            "roles": { "review": "Codex" },
            "lanes": ["claude", "codex", "default"]
        }
    }"#;
    let cfg: MachineConfig = serde_json::from_str(json).unwrap();
    assert_eq!(cfg.engine_choice.default, Some(Engine::Codex));
    assert_eq!(cfg.engine_choice.roles.review, Some(Engine::Codex));
    assert_eq!(cfg.engine_choice.lanes, vec![LaneEngine::Claude, LaneEngine::Codex]);
    let env_lanes = lanes_of(&["codex".to_string(), "cursor".to_string()]);
    assert_eq!(env_lanes, Some(vec![LaneEngine::Codex, LaneEngine::Cursor]));
    assert_eq!(Engine::Codex.to_string(), "codex");
    assert_eq!(lanes_of(&["claude".to_string(), "gemini".to_string()]), None);
}

#[test]
fn cursor_models_missing_is_auto() {
    let result = cursor_models(&ConfigFile::default(), &Env::empty());
    assert_eq!(result.top, None);
    assert_eq!(result.implementer, None);
    assert_eq!(result.scout, None);
}

#[test]
fn cursor_models_a_bad_name_in_the_file_reads_as_auto() {
    let mut cfg = ConfigFile::default();
    cfg.machine.cursor.models.top = Some("--force".to_string());
    assert_eq!(cursor_models(&cfg, &Env::empty()).top, None);
}

#[test]
fn cursor_models_env_a_bare_name_sets_every_tier() {
    let env = Env::from_pairs([("RETASKABLE_CURSOR_MODELS", "gpt-5")]);
    let result = cursor_models(&ConfigFile::default(), &env);
    assert_eq!(result.top, Some("gpt-5".to_string()));
    assert_eq!(result.implementer, Some("gpt-5".to_string()));
    assert_eq!(result.scout, Some("gpt-5".to_string()));
}

#[test]
fn cursor_models_env_pairs_set_each_tier_by_name() {
    let env = Env::from_pairs([(
        "RETASKABLE_CURSOR_MODELS",
        "top=gpt-5,implementer=sonnet,scout=gpt-5-mini",
    )]);
    let result = cursor_models(&ConfigFile::default(), &env);
    assert_eq!(result.top, Some("gpt-5".to_string()));
    assert_eq!(result.implementer, Some("sonnet".to_string()));
    assert_eq!(result.scout, Some("gpt-5-mini".to_string()));
}

#[test]
fn cursor_models_env_an_invalid_name_falls_through_to_the_file() {
    let mut cfg = ConfigFile::default();
    cfg.machine.cursor.models.top = Some("sonnet".to_string());
    let bare = Env::from_pairs([("RETASKABLE_CURSOR_MODELS", "a b")]);
    assert_eq!(cursor_models(&cfg, &bare).top, Some("sonnet".to_string()));
    let pair = Env::from_pairs([("RETASKABLE_CURSOR_MODELS", "top=--force")]);
    assert_eq!(cursor_models(&cfg, &pair).top, Some("sonnet".to_string()));
}

#[test]
fn the_release_switch_is_the_environments_over_the_files_and_a_bad_word_falls_through() {
    let read = |v: Value| {
        serde_json::from_value::<MachineConfig>(v).map(|machine| ConfigFile {
            machine,
            ..ConfigFile::default()
        })
    };
    let off = read(serde_json::json!({ "releases": false })).unwrap();
    let default = read(serde_json::json!({})).unwrap();
    let bad = read(serde_json::json!({ "releases": "maybe" })).unwrap();
    let env = |v: &str| Env::from_pairs([("RETASKABLE_RELEASES", v)]);
    assert_eq!(releases_switch(&off, &Env::empty()), Some(false));
    assert_eq!(releases_switch(&default, &Env::empty()), None);
    assert_eq!(releases_switch(&bad, &Env::empty()), None);
    assert_eq!(releases_switch(&off, &env("YES")), Some(true));
    assert_eq!(releases_switch(&default, &env("0")), Some(false));
    assert_eq!(releases_switch(&off, &env("sometimes")), Some(false));
}

#[test]
fn cursor_model_names_are_letters_digits_and_a_few_marks_never_a_leading_dash() {
    for ok in ["auto", "gpt-5", "sonnet-4.5", "claude:opus", "org/model_v2", "a-b", "0"] {
        assert!(valid_cursor_model_name(ok), "{ok} should be valid");
    }
    for bad in [
        "",
        "-",
        "--force",
        "-m",
        "two words",
        "a;b",
        "a$b",
        "a\nb",
        "model\u{e9}",
        "a=b",
        " gpt",
    ] {
        assert!(!valid_cursor_model_name(bad), "{bad:?} should be invalid");
    }
}

#[test]
fn engine_names_parse_trimmed_and_in_any_case_and_an_unknown_one_is_none() {
    assert_eq!(parse_engine("claude"), Some(Engine::Claude));
    assert_eq!(parse_engine("  Cursor\n"), Some(Engine::Cursor));
    assert_eq!(parse_engine("PI"), Some(Engine::Pi));
    assert_eq!(parse_engine("Codex"), Some(Engine::Codex));
    assert_eq!(parse_engine("OpenCode"), Some(Engine::OpenCode));
    assert_eq!(parse_engine(" smart-coder "), Some(Engine::SmartCoder));
    assert_eq!(parse_engine("SmartCoder"), Some(Engine::SmartCoder));
    assert_eq!(parse_engine("local"), Some(Engine::Local));
    assert_eq!(parse_engine("smart coder"), None);
    assert_eq!(parse_engine(""), None);
    assert_eq!(parse_engine("default"), None);
    assert_eq!(parse_engine("claude code"), None);
    // A name that is shown can be typed back.
    for e in [
        Engine::Claude,
        Engine::Cursor,
        Engine::Pi,
        Engine::Codex,
        Engine::OpenCode,
        Engine::SmartCoder,
        Engine::Local,
    ] {
        assert_eq!(parse_engine(&e.to_string()), Some(e));
        // And the config file's own spelling is the shown name.
        let read: Engine = serde_json::from_value(serde_json::json!(e.to_string())).unwrap();
        assert_eq!(read, e);
    }
}

#[test]
fn lane_engine_names_parse_trimmed_and_in_any_case_and_pi_or_local_are_not_lane_picks() {
    assert_eq!(parse_lane_engine(" DEFAULT "), Some(LaneEngine::Default));
    assert_eq!(parse_lane_engine("Claude"), Some(LaneEngine::Claude));
    assert_eq!(parse_lane_engine("cursor"), Some(LaneEngine::Cursor));
    assert_eq!(parse_lane_engine("codex"), Some(LaneEngine::Codex));
    assert_eq!(parse_lane_engine("pi"), None);
    assert_eq!(parse_lane_engine("local"), None);
    assert_eq!(parse_lane_engine("opencode"), None);
    assert_eq!(parse_lane_engine("smart-coder"), None);
    assert_eq!(parse_lane_engine(""), None);
    for l in [
        LaneEngine::Claude,
        LaneEngine::Cursor,
        LaneEngine::Codex,
        LaneEngine::Default,
    ] {
        assert_eq!(parse_lane_engine(&l.to_string()), Some(l));
    }
}

#[test]
fn the_port_range_starts_at_1024() {
    assert!(!port_in_range(0));
    assert!(!port_in_range(1023));
    assert!(port_in_range(1024));
    assert!(port_in_range(u16::MAX));
}

#[test]
fn one_unknown_entry_drops_the_whole_lane_list_in_the_file() {
    let ok = file_with(r#"{ "engineChoice": { "lanes": ["claude", "Cursor"] } }"#);
    assert_eq!(
        ok.machine.engine_choice.lanes,
        vec![LaneEngine::Claude, LaneEngine::Cursor]
    );
    for json in [
        r#"{ "engineChoice": { "lanes": ["claude", "pi"] } }"#,
        r#"{ "engineChoice": { "lanes": ["claude", 3] } }"#,
        r#"{ "engineChoice": { "lanes": "claude" } }"#,
    ] {
        assert!(file_with(json).machine.engine_choice.lanes.is_empty(), "{json}");
    }
}

#[test]
fn poll_interval_and_ci_slots_ranges_have_exact_edges() {
    assert!(!poll_interval_in_range(1) && poll_interval_in_range(2));
    assert!(poll_interval_in_range(3600) && !poll_interval_in_range(3601));
    assert!(ci_slots_in_range(0) && ci_slots_in_range(8) && !ci_slots_in_range(9));
}

#[test]
fn poll_interval_env_out_of_range_or_unparseable_falls_to_the_file() {
    let mut cfg = ConfigFile::default();
    cfg.machine.poll_interval_sec = 45;
    for bad in ["1", "3601", "soon", "-5", ""] {
        let env = Env::from_pairs([("RETASKABLE_POLL_SEC", bad)]);
        assert_eq!(poll_interval_sec(&cfg, &env), 45, "{bad:?}");
    }
    let env = Env::from_pairs([("RETASKABLE_POLL_SEC", "120")]);
    assert_eq!(poll_interval_sec(&cfg, &env), 120);
}

#[test]
fn ci_slots_env_wins_and_a_file_value_out_of_range_is_the_default() {
    let mut cfg = ConfigFile::default();
    cfg.machine.ci_slots = 99;
    assert_eq!(ci_slots(&cfg, &Env::empty()), 1);
    let zero = Env::from_pairs([("RETASKABLE_CI_SLOTS", "0")]);
    assert_eq!(ci_slots(&cfg, &zero), 0);
    let big = Env::from_pairs([("RETASKABLE_CI_SLOTS", "9")]);
    assert_eq!(ci_slots(&cfg, &big), 1);
    cfg.machine.ci_slots = 4;
    assert_eq!(ci_slots(&cfg, &big), 4);
}

#[test]
fn model_names_allow_only_the_documented_characters_and_length() {
    assert!(valid_model_name("llama3.1:8b-instruct_q4/x"));
    assert!(!valid_model_name(""));
    assert!(!valid_model_name("has space"));
    assert!(!valid_model_name("semi;colon"));
    assert!(valid_model_name(&"a".repeat(100)));
    assert!(!valid_model_name(&"a".repeat(101)));
}

#[test]
fn local_urls_must_be_http_with_a_host_and_no_userinfo() {
    assert!(valid_local_url("http://localhost:11434"));
    assert!(valid_local_url("https://example.com/v1"));
    assert!(valid_local_url("http://host/path@with-at"));
    assert!(!valid_local_url("ftp://localhost"));
    assert!(!valid_local_url("localhost:11434"));
    assert!(!valid_local_url("http://"));
    assert!(!valid_local_url("http:///path"));
    assert!(!valid_local_url("http://user:pw@host/"));
}

#[test]
fn local_model_env_turns_it_on_or_off_and_ignores_invalid_values() {
    let mut cfg = ConfigFile::default();
    cfg.machine.local.enabled = true;
    cfg.machine.local.model = "file-model".into();
    let on = Env::from_pairs([("RETASKABLE_LOCAL_MODEL", "qwen:7b")]);
    let r = local_model(&cfg, &on);
    assert!(r.enabled);
    assert_eq!(r.model, "qwen:7b");
    for off in ["off", "FALSE", "0", "No"] {
        let env = Env::from_pairs([("RETASKABLE_LOCAL_MODEL", off)]);
        let r = local_model(&cfg, &env);
        assert!(!r.enabled, "{off}");
        assert_eq!(r.model, "file-model");
    }
    let bad = Env::from_pairs([
        ("RETASKABLE_LOCAL_MODEL", "bad name"),
        ("RETASKABLE_LOCAL_URL", "http://u:p@h"),
    ]);
    assert_eq!(local_model(&cfg, &bad), cfg.machine.local);
    let url = Env::from_pairs([("RETASKABLE_LOCAL_URL", "http://127.0.0.1:9999")]);
    assert_eq!(local_model(&cfg, &url).base_url, "http://127.0.0.1:9999");
}

#[test]
fn collapsing_the_older_engine_choice_prefers_implementer_then_default_then_first_lane() {
    let mut old = EngineChoiceConfig::default();
    assert_eq!(collapse_engine_choice(&old), None);
    old.lanes = vec![LaneEngine::Default, LaneEngine::Codex, LaneEngine::Cursor];
    assert_eq!(collapse_engine_choice(&old), Some(Engine::Codex));
    old.default = Some(Engine::Claude);
    assert_eq!(collapse_engine_choice(&old), Some(Engine::Claude));
    old.roles.implementer = Some(Engine::Cursor);
    assert_eq!(collapse_engine_choice(&old), Some(Engine::Cursor));
}
