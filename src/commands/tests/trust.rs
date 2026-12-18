//! `set_trust`: the owner sets the computer's trust level; saved to config.json unless the environment pins it.
use super::*;
use crate::allowed_commands::allowed_commands_file;
use crate::backlog::settings::StoreSettings;
use crate::config::ProjectConfig;
use crate::env::Env;
use crate::hello_settings::HelloSettings;
use crate::trust::Trust;

fn store(version: u64, command: &str) -> StoreSettings {
    serde_json::from_value(json!({
        "version": version,
        "commandsVersion": version,
        "values": { "checks": [{ "name": "t", "command": command }] },
    }))
    .unwrap()
}

/// A view whose config is in `dir`, the owner "jc", and a version of "one"'s commands waiting.
fn computer(dir: &Path, env: Env) -> AgentView {
    let mut v = view();
    v.item_commands = Default::default();
    v.owner.set("jc".into()).unwrap();
    v.settings = HelloSettings::new(dir.to_path_buf(), env.clone());
    let gates = v.item_commands.gates();
    gates.trust().set(Trust::Ask);
    gates.open(dir, "one");
    gates
        .consider("one", Some(&store(1, "npm test")), &ProjectConfig::default())
        .unwrap();
    v
}

fn set(v: &AgentView, by: &str, args: Value) -> Value {
    let mut c = cmd("set_trust", args);
    c.issued_by = by.into();
    run(&c, "one", &mut Seen::default(), v, &|_| {}, &data_dir())
}

#[test]
fn the_owner_sets_the_level_which_is_saved_acked_and_sent_again_in_the_hello() {
    let dir = tempfile::tempdir().unwrap();
    let v = computer(dir.path(), Env::empty());
    let hello = v.settings.subscribe();
    assert_eq!(
        set(&v, "jc", json!({ "trust": "ask" })),
        json!({ "type": "ack", "id": "c1", "result": { "trust": "ask" } })
    );
    assert_eq!(
        crate::config::load(dir.path()).unwrap().machine.trust.as_deref(),
        Some("ask")
    );
    assert!(hello.has_changed().unwrap(), "every connection sends its hello again");
    assert_eq!(v.item_commands.gates().trust().get(), Trust::Ask);
}

#[test]
fn raising_the_level_to_full_approves_the_versions_already_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let v = computer(dir.path(), Env::empty());
    assert!(v.item_commands.gates().waiting("one").is_some());
    assert_eq!(set(&v, "jc", json!({ "trust": "full" }))["type"], "ack");
    assert!(v.item_commands.gates().waiting("one").is_none());
    assert!(
        allowed_commands_file(dir.path(), "one").exists(),
        "the approval was saved"
    );
}

#[test]
fn a_level_the_environment_sets_is_a_nack_and_nothing_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let v = computer(dir.path(), Env::from_pairs([("RETASKABLE_TRUST", "ask")]));
    let answer = set(&v, "jc", json!({ "trust": "full" }));
    assert_eq!(answer["type"], "nack");
    assert_eq!(
        answer["reason"],
        "This computer's trust level is set on the computer (RETASKABLE_TRUST)."
    );
    assert_eq!(crate::config::load(dir.path()).unwrap().machine.trust, None);
    assert!(v.item_commands.gates().waiting("one").is_some());
}

#[test]
fn only_the_owner_and_only_a_known_level_are_taken() {
    let dir = tempfile::tempdir().unwrap();
    let v = computer(dir.path(), Env::empty());
    for answer in [
        set(&v, "someone-else", json!({ "trust": "full" })),
        set(&v, "jc", json!({ "trust": "yolo" })),
        set(&v, "jc", json!({})),
    ] {
        assert_eq!(answer["type"], "nack", "{answer}");
    }
    assert_eq!(crate::config::load(dir.path()).unwrap().machine.trust, None);
    assert!(v.item_commands.gates().waiting("one").is_some());
}
