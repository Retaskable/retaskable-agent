use super::*;

#[test]
fn a_project_set_to_the_old_local_engine_is_held_until_an_engine_is_picked() {
    let held = old_local_holds(&[("a".into(), true), ("b".into(), true), ("c".into(), false)]);
    assert!(held.contains("a"));
    assert!(held.contains("b"));
    assert!(!held.contains("c"));
    // An engine picked for "a": the next start no longer holds it, freshly computed, nothing to clear.
    let held = old_local_holds(&[("a".into(), false), ("b".into(), true), ("c".into(), false)]);
    assert!(!held.contains("a"));
    assert!(held.contains("b"));
}
