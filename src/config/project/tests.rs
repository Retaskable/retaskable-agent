use super::*;

#[test]
fn cursor_max_minutes_is_never_read_from_the_file() {
    let p: ProjectConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(p.budget.cursor_max_minutes, 60);
    let p: ProjectConfig = serde_json::from_str(r#"{"budget":{"cursorMaxMinutes":15}}"#).unwrap();
    assert_eq!(
        p.budget.cursor_max_minutes, 60,
        "a file's value is never read: the store's is"
    );
}

#[test]
fn release_testflight_settings_are_on_only_for_the_boolean_true() {
    let read = |v: Value| serde_json::from_value::<ProjectConfig>(serde_json::json!({ "release": v })).unwrap();
    assert_eq!(
        serde_json::from_str::<ProjectConfig>("{}").unwrap().release,
        ReleaseConfig::default()
    );
    let on = read(serde_json::json!({ "testflight": true, "testflightAnyMember": true })).release;
    assert!(on.testflight && on.testflight_any_member);
    let off = read(serde_json::json!({ "testflight": "true", "testflightAnyMember": 1 })).release;
    assert!(!off.testflight && !off.testflight_any_member, "never an error");
    assert!(!read(serde_json::json!({ "testflight": null })).release.testflight);
    assert!(
        read(serde_json::json!({})).release.testflight,
        "on when nothing is saved"
    );
    assert!(
        !read(serde_json::json!({ "testflight": false })).release.testflight,
        "saved off stays off"
    );
    assert!(!read(serde_json::json!({})).release.testflight_any_member);
}

#[test]
fn ci_watch_allow_is_empty_by_default_and_keeps_only_what_the_store_would_save() {
    let read = |v: Value| serde_json::from_value::<ProjectConfig>(serde_json::json!({ "ciWatchAllow": v })).unwrap();
    assert!(
        serde_json::from_str::<ProjectConfig>("{}")
            .unwrap()
            .ci_watch_allow
            .is_empty()
    );
    assert_eq!(read(serde_json::json!(["Ann", "bob"])).ci_watch_allow, ["Ann", "bob"]);
    // Not a list, a non-text entry, a blank one and a 101-character one are dropped, not an error.
    assert!(read(serde_json::json!("ann")).ci_watch_allow.is_empty());
    let long = "x".repeat(101);
    assert_eq!(
        read(serde_json::json!(["a", 3, null, "  ", long, "x".repeat(100)])).ci_watch_allow,
        ["a".to_string(), "x".repeat(100)]
    );
    let many: Vec<String> = (0..60).map(|i| format!("u{i}")).collect();
    let got = read(serde_json::json!(many)).ci_watch_allow;
    assert_eq!((got.len(), got[49].as_str()), (50, "u49"));
}

#[test]
fn lighthouse_is_off_by_default_and_reads_its_fields() {
    let p: ProjectConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(
        p.lighthouse,
        LighthouseConfig {
            enabled: false,
            pages: vec!["/".into()],
            hour: 6,
            min_score: 90
        }
    );
    let p: ProjectConfig =
        serde_json::from_str(r#"{"lighthouse":{"enabled":true,"pages":["/a","/b"],"hour":3,"minScore":80}}"#).unwrap();
    assert_eq!(
        p.lighthouse,
        LighthouseConfig {
            enabled: true,
            pages: vec!["/a".into(), "/b".into()],
            hour: 3,
            min_score: 80
        }
    );
}

#[test]
fn vet_suggestions_is_off_by_default_and_reads_enabled() {
    let p: ProjectConfig = serde_json::from_str("{}").unwrap();
    assert!(!p.vet_suggestions.enabled);
    let p: ProjectConfig = serde_json::from_str(r#"{"vetSuggestions":{"enabled":true}}"#).unwrap();
    assert!(p.vet_suggestions.enabled);
}

#[test]
fn the_stores_numbers_are_never_read_from_the_file_and_the_agent_holds_none_of_its_own() {
    // An old file that still carries the keys the store owns now: ignored, and no default stands in for them.
    let t: TuningConfig =
        serde_json::from_str(r#"{"ciGraceMinutes":3,"ciMaxMinutes":30,"maxMergeRetries":2}"#).unwrap();
    assert_eq!(t.store, None);
    let t: TuningConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(t.store, None);
    assert_eq!(t.no_progress_minutes, crate::telemetry::watchdog::NO_PROGRESS_MINUTES);
}

#[test]
fn a_relative_repo_path_resolves_against_the_current_directory_first() {
    // TypeScript's projectId runs path.basename(path.resolve(repoPath)): a relative repoPath such as
    // "." or ".." gives the resolved folder's name, not the literal segment's. The expected id still
    // goes through the same kebab-casing as project_id itself, since the folder name (e.g. a worktree
    // like "_planner") isn't guaranteed to already be kebab-case.
    let current_dir_name = std::env::current_dir()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_lowercase();
    let expected = kebab_case(&current_dir_name);
    assert_eq!(project_id("."), expected);
}

#[test]
fn resolve_lexically_collapses_a_trailing_parent_dir_component() {
    // std::path::absolute keeps `..` on POSIX instead of resolving it (see its own docs),
    // which is exactly the shape a repoPath of ".." produces. Without this collapsing step,
    // file_name() on a path ending in ".." returns None on every platform.
    assert_eq!(resolve_lexically(Path::new("/foo/bar/..")), Path::new("/foo"));
}

#[test]
fn resolve_lexically_clamps_at_the_root_instead_of_going_above_it() {
    assert_eq!(resolve_lexically(Path::new("/foo/../..")), Path::new("/"));
}

#[test]
fn project_id_of_a_parent_directory_repo_path_names_the_parent_not_project() {
    // Exercises the exact ".." example the doc comment on project_id promises, through a
    // path shape (trailing "..") that std::path::absolute leaves unresolved on POSIX.
    // A temp folder stands in for the current directory's parent, which has no name when the
    // checkout is mounted at the root of a container (`/work`).
    let parent = tempfile::tempdir().unwrap();
    let parent_name = parent.path().file_name().unwrap().to_string_lossy().to_lowercase();
    let up = parent.path().join("child").join("..");
    assert_eq!(project_id(&up.to_string_lossy()), kebab_case(&parent_name));
}

#[test]
fn kebab_case_turns_dots_into_the_dash_the_doc_comment_promises() {
    // The doc comment above project_id spells out this exact example.
    assert_eq!(kebab_case("retaskable.com"), "retaskable-com");
}

#[test]
fn kebab_case_leaves_an_already_kebab_name_alone() {
    assert_eq!(kebab_case("retaskable-agent"), "retaskable-agent");
}

#[test]
fn kebab_case_collapses_runs_of_non_alphanumeric_characters() {
    assert_eq!(kebab_case("my_cool   game!!"), "my-cool-game");
}

#[test]
fn kebab_case_trims_leading_and_trailing_separators() {
    assert_eq!(kebab_case("--retaskable--"), "retaskable");
}

#[test]
fn kebab_case_of_an_empty_string_is_project() {
    assert_eq!(kebab_case(""), "project");
}

#[test]
fn kebab_case_of_only_separators_is_project() {
    assert_eq!(kebab_case("..."), "project");
}

#[test]
fn id_or_derived_keeps_an_explicit_id_without_deriving_one() {
    let config = ProjectConfig {
        id: Some("explicit-id".to_string()),
        ..empty_config()
    };
    assert_eq!(config.id_or_derived(), "explicit-id");
}

#[test]
fn id_or_derived_falls_back_to_project_id_when_none_was_given() {
    let config = ProjectConfig {
        id: None,
        repo_path: ".".to_string(),
        ..empty_config()
    };
    assert_eq!(config.id_or_derived(), project_id("."));
}

fn empty_config() -> ProjectConfig {
    ProjectConfig {
        id: None,
        repo_path: String::new(),
        project_type: ProjectType::default(),
        github_repo: String::new(),
        backlog_path: String::new(),
        base_branch: String::new(),
        github: None,
        code_host: None,
        organisation_id: None,
        organisation_slug: None,
        require_ci: false,
        ci_covers_checks: false,
        ci_when_ready: None,
        agent_ci: false,
        ci_watch_allow: Vec::new(),
        sandbox: SandboxMode::default(),
        worktrees_dir: String::new(),
        checks: Vec::new(),
        checks_unapproved: false,
        play_command: String::new(),
        playtests: Playtests::default(),
        plans: Plans::default(),
        chores: OnOff::default(),
        sync_main: SyncMain::default(),
        triage: OnOff::default(),
        max_review_rounds: default_max_review_rounds(),
        max_conflict_rounds: default_max_conflict_rounds(),
        max_check_rounds: default_max_check_rounds(),
        max_slices_per_item: default_max_slices_per_item(),
        review: ReviewConfig::default(),
        code_gates: CodeGates::default(),
        expert_helpers: default_expert_helpers(),
        budget: ProjectBudget::default(),
        deploy: DeployConfig::default(),
        phone: None,
        engines: None,
        tuning: TuningConfig::default(),
        lighthouse: LighthouseConfig::default(),
        scan: ScanConfig::default(),
        vet_suggestions: VetSuggestionsConfig::default(),
        release: ReleaseConfig::default(),
    }
}

fn deploy_target(branch: &str) -> DeployTarget {
    DeployTarget {
        branch: branch.to_string(),
        ..DeployTarget::empty()
    }
}

#[test]
fn effective_drops_staging_and_names_production_the_default_branch() {
    let deploy = DeployConfig {
        merges_to: Some("production".into()),
        staging: Some(deploy_target("staging")),
        production: Some(deploy_target("old")),
    };
    let out = deploy.effective("main");
    assert_eq!(out.staging, None);
    assert_eq!(out.production.as_ref().map(|p| p.branch.as_str()), Some("main"));
    // The input is untouched: effective returns a copy.
    assert!(deploy.staging.is_some());
}

#[test]
fn effective_creates_production_when_production_only_names_none() {
    let out = DeployConfig {
        merges_to: Some("production".into()),
        staging: None,
        production: None,
    }
    .effective("trunk");
    assert_eq!(out.production.as_ref().map(|p| p.branch.as_str()), Some("trunk"));
}

#[test]
fn effective_keeps_staging_and_production_as_configured_when_not_production_only() {
    for merges_to in [None, Some("staging".to_string()), Some("Production".to_string())] {
        let deploy = DeployConfig {
            merges_to: merges_to.clone(),
            staging: Some(deploy_target("staging")),
            production: Some(deploy_target("prod")),
        };
        assert_eq!(deploy.effective("main"), deploy, "merges_to {merges_to:?}");
    }
    // Production-only with no default branch known also leaves things alone.
    let deploy = DeployConfig {
        merges_to: Some("production".into()),
        staging: Some(deploy_target("staging")),
        production: None,
    };
    assert_eq!(deploy.effective(""), deploy);
}

#[test]
fn with_store_lays_its_branches_urls_and_version_paths_over_the_local_ones() {
    let deploy = DeployConfig {
        merges_to: Some("staging".into()),
        staging: Some(DeployTarget {
            branch: "local-staging".into(),
            url: Some("https://local.example".into()),
            smoke: Some("npm run smoke".into()),
            version_path: None,
            rollout: None,
        }),
        production: Some(deploy_target("local-prod")),
    };
    let store = serde_json::json!({
        "mergesTo": "production",
        "staging": { "branch": "store-staging", "url": "https://store.example", "versionPath": "/v.json", "smoke": "store smoke" },
        "production": { "branch": "store-prod" }
    });
    let out = deploy.with_store(&store);
    assert_eq!(out.merges_to.as_deref(), Some("production"));
    let staging = out.staging.as_ref().unwrap();
    assert_eq!(staging.branch, "store-staging");
    assert_eq!(staging.url.as_deref(), Some("https://store.example"));
    assert_eq!(staging.version_path.as_deref(), Some("/v.json"));
    // Commands are approved locally, never taken from the store.
    assert_eq!(staging.smoke.as_deref(), Some("npm run smoke"));
    // Fields the store does not name keep the local value.
    assert_eq!(out.production.as_ref().unwrap().branch, "store-prod");
}

#[test]
fn with_store_creates_missing_slots_and_ignores_non_string_and_non_object_values() {
    let out = DeployConfig::default().with_store(&serde_json::json!({
        "mergesTo": 42,
        "staging": "not-an-object",
        "production": { "branch": 7, "url": "https://p.example" }
    }));
    assert_eq!(out.merges_to, None);
    assert_eq!(out.staging, None);
    let production = out.production.as_ref().unwrap();
    assert_eq!(production.branch, "");
    assert_eq!(production.url.as_deref(), Some("https://p.example"));
    assert_eq!(
        DeployConfig::default().with_store(&serde_json::json!({})),
        DeployConfig::default()
    );
}

#[test]
fn ci_required_is_the_setting_or_the_agent_ci_runner() {
    assert!(!empty_config().ci_required());
    assert!(
        ProjectConfig {
            require_ci: true,
            ..empty_config()
        }
        .ci_required()
    );
    assert!(
        ProjectConfig {
            agent_ci: true,
            ..empty_config()
        }
        .ci_required()
    );
}

#[test]
fn ci_when_ready_defaults_to_the_agent_ci_runner_once_ci_is_required() {
    assert!(!empty_config().ci_when_ready_active());
    // Required by the setting alone: not when-ready unless the setting says so.
    assert!(
        !ProjectConfig {
            require_ci: true,
            ..empty_config()
        }
        .ci_when_ready_active()
    );
    assert!(
        ProjectConfig {
            require_ci: true,
            ci_when_ready: Some(true),
            ..empty_config()
        }
        .ci_when_ready_active()
    );
    assert!(
        !ProjectConfig {
            require_ci: true,
            ci_when_ready: Some(false),
            agent_ci: true,
            ..empty_config()
        }
        .ci_when_ready_active()
    );
    // The agent-ci runner checks only once ready, so it defaults to when-ready.
    assert!(
        ProjectConfig {
            agent_ci: true,
            ..empty_config()
        }
        .ci_when_ready_active()
    );
}

#[test]
fn host_kind_and_ref_default_to_github_and_fall_back_for_gitlab_without_a_project() {
    let cfg = ProjectConfig {
        github_repo: "owner/repo".into(),
        ..empty_config()
    };
    assert!(cfg.on_github());
    assert_eq!(cfg.host_kind(), "github");
    assert_eq!(cfg.host_ref(), "owner/repo");
    let gitlab = ProjectConfig {
        github_repo: "owner/repo".into(),
        code_host: Some(CodeHostConfig {
            kind: "gitlab".into(),
            project: Some("group/sub".into()),
        }),
        ..empty_config()
    };
    assert!(!gitlab.on_github());
    assert_eq!(gitlab.host_kind(), "gitlab");
    assert_eq!(gitlab.host_ref(), "group/sub");
    let no_project = ProjectConfig {
        code_host: Some(CodeHostConfig {
            kind: "gitlab".into(),
            project: None,
        }),
        github_repo: "owner/repo".into(),
        ..empty_config()
    };
    assert_eq!(no_project.host_ref(), "owner/repo");
    // An empty kind reads as GitHub in the hello's codeHost.
    let blank = ProjectConfig {
        code_host: Some(CodeHostConfig {
            kind: String::new(),
            project: None,
        }),
        ..empty_config()
    };
    assert_eq!(blank.host_kind(), "github");
}

#[test]
fn saved_scan_and_lighthouse_fields_win_over_the_files() {
    let scan = ScanConfig::default().with_store(&serde_json::json!({
        "probes": true, "a11y": true, "pages": ["/a"], "signedInPaths": ["/api/me"]
    }));
    assert_eq!(
        scan,
        ScanConfig {
            probes: true,
            a11y: true,
            pages: vec!["/a".into()],
            signed_in_paths: vec!["/api/me".into()],
        }
    );
    let lighthouse = LighthouseConfig::default().with_store(&serde_json::json!({
        "enabled": true, "pages": ["/b"], "hour": 3, "minScore": 80
    }));
    assert_eq!(
        lighthouse,
        LighthouseConfig {
            enabled: true,
            pages: vec!["/b".into()],
            hour: 3,
            min_score: 80,
        }
    );
}

fn file_scan() -> ScanConfig {
    ScanConfig {
        probes: true,
        a11y: true,
        pages: vec!["/file".into()],
        signed_in_paths: vec!["/api/file".into()],
    }
}

fn file_lighthouse() -> LighthouseConfig {
    LighthouseConfig {
        enabled: true,
        pages: vec!["/file".into()],
        hour: 2,
        min_score: 50,
    }
}

#[test]
fn a_field_the_record_lacks_keeps_the_files_and_no_record_changes_nothing() {
    for none in [Value::Null, serde_json::json!({}), serde_json::json!("on")] {
        assert_eq!(file_scan().with_store(&none), file_scan(), "{none}");
        assert_eq!(file_lighthouse().with_store(&none), file_lighthouse(), "{none}");
    }
    assert_eq!(
        file_scan().with_store(&serde_json::json!({ "a11y": false })),
        ScanConfig {
            a11y: false,
            ..file_scan()
        }
    );
    assert_eq!(
        file_lighthouse().with_store(&serde_json::json!({ "hour": 9 })),
        LighthouseConfig {
            hour: 9,
            ..file_lighthouse()
        }
    );
}

#[test]
fn a_field_of_the_wrong_type_is_ignored_by_itself() {
    let scan = file_scan().with_store(&serde_json::json!({
        "probes": "no", "a11y": false, "pages": ["/a", 1], "signedInPaths": []
    }));
    assert_eq!(
        scan,
        ScanConfig {
            a11y: false,
            signed_in_paths: vec![],
            ..file_scan()
        }
    );
    let lighthouse = file_lighthouse().with_store(&serde_json::json!({
        "enabled": 0, "pages": "/a", "hour": -1, "minScore": 70
    }));
    assert_eq!(
        lighthouse,
        LighthouseConfig {
            min_score: 70,
            ..file_lighthouse()
        }
    );
}

#[test]
fn empty_saved_scan_pages_fall_back_to_the_saved_lighthouse_pages() {
    let cfg = ProjectConfig {
        scan: file_scan().with_store(&serde_json::json!({ "pages": [] })),
        lighthouse: file_lighthouse().with_store(&serde_json::json!({ "pages": ["/saved"] })),
        ..ProjectConfig::default()
    };
    assert_eq!(crate::jobs::inputs::scan_settings(&cfg).listed_pages(), ["/saved"]);
}
