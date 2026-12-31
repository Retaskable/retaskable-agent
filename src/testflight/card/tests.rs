use super::*;
use crate::config::ProjectConfig;

fn project(id: &str, repo: &std::path::Path) -> ProjectConfig {
    let mut p: ProjectConfig =
        serde_json::from_value(serde_json::json!({ "id": id, "githubRepo": "o/r", "repoPath": repo })).unwrap();
    p.id = Some(id.into());
    p
}

fn with_ios(dir: &std::path::Path) {
    std::fs::create_dir_all(dir.join("app/ios/Retaskable.xcodeproj")).unwrap();
    std::fs::write(dir.join("app/ios/Retaskable.xcodeproj/project.pbxproj"), "").unwrap();
    std::fs::create_dir_all(dir.join("app/scripts")).unwrap();
    std::fs::write(dir.join("app/scripts/testflight-ios.sh"), "").unwrap();
}

fn facts(xcode: bool, identity: bool) -> Facts {
    Facts {
        mac: true,
        xcode: if xcode {
            Ok("Xcode 27.3".into())
        } else {
            Err("no".into())
        },
        signing_identity: identity,
    }
}

#[test]
fn a_mac_with_xcode_and_the_ios_app_is_ready_even_before_the_first_certificate() {
    let dir = tempfile::tempdir().unwrap();
    with_ios(dir.path());
    let c = card(&facts(true, false), &[project("rt", dir.path())]);
    assert!(c.ready, "{c:?}");
    assert!(c.summary.starts_with("Ready"));
    assert!(
        c.lines
            .iter()
            .any(|l| !l.ok && l.fix.as_deref().unwrap().contains("Accounts")),
        "the certificate line says what to do"
    );
}

#[test]
fn without_xcode_it_is_not_ready_and_says_to_install_it() {
    let dir = tempfile::tempdir().unwrap();
    with_ios(dir.path());
    let c = card(&facts(false, true), &[project("rt", dir.path())]);
    assert!(!c.ready);
    assert!(c.summary.contains("Install Xcode"), "{}", c.summary);
}

#[test]
fn a_project_with_no_checkout_is_not_ready_and_the_card_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let c = card(&facts(true, true), &[project("rt", dir.path())]);
    assert!(!c.ready);
    assert_eq!(
        c.projects[0].why.as_deref(),
        Some("This project has no app/ios Xcode project and app/scripts/testflight-ios.sh.")
    );
}

#[test]
fn no_project_added_says_to_add_one() {
    let c = card(&facts(true, true), &[]);
    assert!(!c.ready);
    assert!(c.summary.contains("Add the Retaskable project"), "{}", c.summary);
}

#[test]
fn a_computer_that_is_not_a_mac_has_no_lines() {
    let c = card(
        &Facts {
            mac: false,
            xcode: Err("x".into()),
            signing_identity: false,
        },
        &[],
    );
    assert!(!c.mac && c.lines.is_empty() && !c.ready);
}

#[test]
fn the_hello_carries_the_summary_and_lines_of_a_mac_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    with_ios(dir.path());
    let v = card(&facts(true, true), &[project("p", dir.path())])
        .for_hello()
        .unwrap();
    assert_eq!(v["ready"], true);
    assert!(v["summary"].as_str().unwrap().starts_with("Ready"));
    assert!(v["lines"].as_array().unwrap().iter().all(|l| l["ok"] == true));
    assert!(v.get("projects").is_none());
}

#[test]
fn a_missing_thing_goes_to_the_hello_with_its_fix_and_a_computer_that_is_not_a_mac_sends_none() {
    let v = card(&facts(false, true), &[]).for_hello().unwrap();
    assert_eq!(v["ready"], false);
    assert!(
        v["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["ok"] == false && l["fix"].is_string())
    );
    let mut f = facts(true, true);
    f.mac = false;
    assert!(card(&f, &[]).for_hello().is_none());
}
