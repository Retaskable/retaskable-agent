use super::*;

#[test]
fn only_the_person_who_started_a_session_drives_it() {
    assert_eq!(driver_refusal("octo", "octo"), None);
    assert!(driver_refusal("octo", "mona").unwrap().contains("Only octo"));
}

#[test]
fn a_title_is_the_first_line_cut_at_a_word() {
    assert_eq!(title("  Fix the login\nand more"), "Fix the login");
    let long = format!("{} tail", "word ".repeat(30));
    let t = title(&long);
    assert!(t.ends_with('…') && t.chars().count() <= 81, "{t}");
    assert!(!t.contains("tail"));
    let one = "a".repeat(100);
    assert_eq!(title(&one), format!("{}…", "a".repeat(80)));
}

#[test]
fn ids_and_branches_are_named_from_the_title() {
    assert_eq!(id_for("Fix the Login!", 1), "expert-fix-the-login");
    assert_eq!(id_for("Fix the Login!", 3), "expert-fix-the-login-3");
    assert_eq!(branch("expert-x", "Fix it"), "retaskable/expert-x-fix-it");
    assert!(is_expert("expert-a", None));
    assert!(is_expert("a", Some("expert")));
    assert!(!is_expert("a", Some("chore")));
}

#[test]
fn a_fresh_session_is_told_its_branch_and_the_message() {
    let p = first_prompt(Mode::Expert, "retaskable/x", "main", "Do it", None).unwrap();
    assert!(p.contains("retaskable/x") && p.contains("`main`") && p.contains("2–4 suggested"));
    assert!(p.ends_with("Do it"));
}

#[test]
fn a_result_is_a_summary_and_a_question_only_when_it_has_words() {
    let r = parse(&json!({ "summary": " Done. ", "question": { "question": "  ", "options": [] } }));
    assert_eq!(
        r,
        Reply {
            summary: "Done.".into(),
            ask: None,
            helpers: vec![],
            specs: vec![],
            stuck: None,
            verdict: None,
            send_on: false,
        }
    );
    let r = parse(&json!({
        "summary": "Which?",
        "question": { "question": "Pick", "options": [
            { "label": "A", "detail": "first" }, { "label": " " }, { "label": "B" },
            { "label": "C" }, { "label": "D" }, { "label": "E" }
        ] }
    }));
    let q = r.ask.unwrap();
    assert_eq!(q.options.len(), 4);
    assert_eq!(q.options[0], ("A".into(), Some("first".into())));
    assert_eq!(q.options[1].0, "B");
    assert_eq!(
        answer_line(&Reply {
            summary: "Which?".into(),
            ask: Some(q),
            helpers: vec![],
            specs: vec![],
            stuck: None,
            verdict: None,
            send_on: false,
        }),
        "Which?\nAsks: Pick"
    );
    assert_eq!(parse(&json!(null)), Reply::default());
}

#[test]
fn a_handoff_request_names_the_branch_and_keeps_the_talk_oldest_first() {
    let talk = vec!["The person: add charts".to_string(), "Done: charts added".to_string()];
    let r = handoff_request("Charts", "ada", "retaskable/expert-charts-charts", &talk);
    assert!(r.starts_with("Charts\n\nThis comes from an expert session ada drove; plan what's left of it as a change to this item. Its work so far is pushed on `retaskable/expert-charts-charts`: build on that branch rather than start again.\n\nThe conversation, oldest first:\n\n"));
    assert!(r.ends_with("The person: add charts\n\nDone: charts added"));
}

#[test]
fn a_long_conversation_is_cut_from_the_oldest_end_to_fit() {
    let talk = vec!["old ".repeat(6000), "newest words".to_string()];
    let r = handoff_request("T", "ada", "b", &talk);
    assert_eq!(r.chars().count(), DRAFT_REQUEST_MAX);
    assert!(r.contains("\n\n…") && r.ends_with("newest words"));
}

#[test]
fn a_handoff_request_is_cut_in_utf16_units_as_the_store_counts_it() {
    let talk = vec!["😀".repeat(12_000), "newest words".to_string()];
    let r = handoff_request("T", "ada", "b", &talk);
    assert!(
        r.encode_utf16().count() <= DRAFT_REQUEST_MAX,
        "{}",
        r.encode_utf16().count()
    );
    assert!(r.contains("\n\n…") && r.ends_with("newest words"));
}

#[test]
fn a_handed_session_refuses_messages_in_the_ts_words() {
    assert_eq!(
        handed_refusal("draft-1"),
        "It's handed to the backlog: plan draft-1 revises it. Park it from Finish to drive it again."
    );
    assert_eq!(Detail::Handed.as_str(), "expert_handed");
}

#[test]
fn a_fresh_turn_carries_the_conversation_so_far_then_the_message() {
    assert_eq!(with_conversation(&[], THEIR_MESSAGE, "hi"), "hi");
    let talk = vec![format!("{PERSON}fix the login"), "Fixed it.\nAsks: commit?".to_string()];
    let got = with_conversation(&talk, THEIR_MESSAGE, "yes, commit");
    let person = got.find("The person: fix the login").unwrap();
    let answer = got.find("You: Fixed it.\nAsks: commit?").unwrap();
    let now = got.find("The person's message now:\n\nyes, commit").unwrap();
    assert!(person < answer && answer < now, "{got}");
    assert!(got.ends_with("yes, commit"));
}

#[test]
fn a_long_conversation_keeps_its_newest_end() {
    let talk = vec![
        format!("{PERSON}{}", "old ".repeat(20_000)),
        "newest answer".to_string(),
    ];
    let got = with_conversation(&talk, THEIR_MESSAGE, "go");
    assert!(got.contains("…") && got.contains("You: newest answer") && !got.contains("The person: old"));
    assert!(got.chars().count() < CONVERSATION_MAX + 500);
}

#[test]
fn a_direct_drive_turn_may_be_stuck_and_its_review_has_a_verdict() {
    let drive = schema(Mode::Drive);
    assert!(drive["properties"]["stuck"].is_object() && drive["properties"].get("helpers").is_none());
    assert_eq!(schema(Mode::Review)["required"], json!(["summary", "verdict"]));
    assert!(schema(Mode::Expert)["properties"].get("stuck").is_none());
    let r = parse(&json!({ "summary": "s", "stuck": " no database " }));
    assert_eq!((r.stuck.as_deref(), r.verdict), (Some("no database"), None));
    assert_eq!(
        parse(&json!({ "summary": "s", "verdict": "approve" })).verdict,
        Some(Verdict::Approve)
    );
    let fix = json!({ "summary": "s", "verdict": "fix", "problems": [{ "file": "a.rs", "line": 3, "problem": "off by one" }, { "problem": "no test" }] });
    assert_eq!(
        parse(&fix).verdict,
        Some(Verdict::Fix("- `a.rs:3`: off by one\n- no test".into()))
    );
    let unlisted = json!({ "summary": "the summary says why", "verdict": "fix" });
    assert_eq!(
        parse(&unlisted).verdict,
        Some(Verdict::Fix("the summary says why".into()))
    );
    assert_eq!(parse(&json!({ "summary": "s", "verdict": "question" })).verdict, None);
}

#[test]
fn a_childs_session_is_told_who_its_for_before_anything_else() {
    let ten = first_prompt(
        Mode::Drive,
        "retaskable/drive-x",
        "main",
        "Make the lobby pink",
        Some(10),
    )
    .unwrap();
    assert!(
        ten.starts_with("The person driving this session is 10 years old"),
        "{ten}"
    );
    assert!(
        ten.contains("fully clothed")
            && ten.contains("`age: 10`")
            && ten.contains("`retaskable/drive-x`")
            && ten.ends_with("Make the lobby pink")
            && !ten.contains("{{"),
        "{ten}"
    );
    let teen = first_prompt(Mode::SourceRoot, "", "main", "Do it", Some(15)).unwrap();
    assert!(
        teen.contains("15 years old") && teen.contains("swimwear is fine") && !teen.contains("fully clothed"),
        "{teen}"
    );
    let adult = first_prompt(Mode::Drive, "retaskable/drive-x", "main", "Fix it", None).unwrap();
    assert!(!adult.contains("years old"));
    assert_eq!(super::viewer::viewer_age_of(Some(&json!(17))), Ok(Some(17)));
    assert_eq!(super::viewer::viewer_age_of(Some(&json!(0))), Ok(Some(0)));
    assert_eq!(super::viewer::viewer_age_of(None), Ok(None));
    assert_eq!(super::viewer::viewer_age_of(Some(&Value::Null)), Ok(None));
    for bad in [json!(18), json!(-1), json!(9.5), json!("10"), json!(true)] {
        assert_eq!(
            super::viewer::viewer_age_of(Some(&bad)),
            Err("viewerAge must be 0 to 17".into()),
            "{bad}"
        );
    }
    assert_eq!(
        super::viewer::env(Some(10)),
        [("MEMOSY_VIEWER_AGE".to_string(), "10".to_string())]
    );
    assert!(super::viewer::env(None).is_empty());
}

#[test]
fn the_direct_drive_prompts_fill_in() {
    let first = first_prompt(Mode::Drive, "retaskable/drive-x", "main", "Fix it", None).unwrap();
    assert!(
        first.contains("`retaskable/drive-x`") && first.ends_with("Fix it") && !first.contains("{{"),
        "{first}"
    );
    let review = review_prompt("Fix the header", "origin/main", "", "+new line", "tests: passed").unwrap();
    assert!(
        review.contains("git diff origin/main...HEAD")
            && review.contains("**correctness**")
            && review.contains("Fix the header")
            && !review.contains("{{"),
        "{review}"
    );
    assert!(review.contains("+new line"));
    let long = review_prompt("r", "origin/main", "", &"x".repeat(REVIEW_DIFF_MAX + 1), "").unwrap();
    assert!(long.contains("too long to show") && !long.contains("xxx"));
    assert_eq!(
        (drive_id_for("Fix it", 1), drive_id_for("Fix it", 2)),
        ("drive-fix-it".into(), "drive-fix-it-2".into())
    );
    assert!(is_session_id("drive-fix-it") && !is_session_id("drive-../x"));
}
