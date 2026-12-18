//! What the store reads of the items a plan adds, from the `Kind:` and Items lines of the specs the plan changed
//! (TS `shared/planFacts.ts`): each item's kind and the files it lists. The tier and the table are the store's to decide
//! (pools-on-server.md section 18.2); nothing here decides them.
use crate::drafts::files::DraftFile;
use crate::spec_items::read_spec_items;

/// The items a plan adds (`ids`) as its changed specs name them: each id with its spec's `Kind:` (when it is a tweak or a feature) and the
/// files it lists (`specRefs`), in `ids` order; an id no changed spec names is left out.
pub fn plan_items(files: &[DraftFile], ids: &[String]) -> Vec<(String, Option<String>, Vec<String>)> {
    let mut found = Vec::new();
    for f in files.iter().filter(|f| !f.deleted && f.path.ends_with(".md")) {
        for item in read_spec_items(&f.path, &f.content).0 {
            found.push(item);
        }
    }
    ids.iter()
        .filter_map(|id| {
            let item = found.iter().find(|i| &i.id == id)?;
            let kind = item.kind.clone().filter(|k| matches!(k.as_str(), "tweak" | "feature"));
            Some((id.clone(), kind, item.spec_refs.clone()))
        })
        .collect()
}

/// The kinds of the items a plan adds (`ids`), read from the `Kind:` line of the specs it changed: one for each, each a
/// tweak or a feature, or none when any is a write-up, has no line or isn't found (`entryIds`' `kindsOk`).
pub fn item_kinds(files: &[DraftFile], ids: &[String]) -> Option<Vec<String>> {
    if ids.is_empty() {
        return None;
    }
    let mut found: Vec<(String, Option<String>)> = Vec::new();
    for f in files.iter().filter(|f| !f.deleted && f.path.ends_with(".md")) {
        for item in read_spec_items(&f.path, &f.content).0 {
            found.push((item.id, item.kind));
        }
    }
    ids.iter()
        .map(|id| {
            let kind = found.iter().find(|(i, _)| i == id)?.1.clone()?;
            matches!(kind.as_str(), "tweak" | "feature").then_some(kind)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, content: &str) -> DraftFile {
        DraftFile {
            path: path.into(),
            old_path: None,
            is_new: false,
            content: content.into(),
            patch: None,
            deleted: false,
            note: None,
        }
    }

    fn kinds(k: &[&str]) -> Option<Vec<String>> {
        Some(k.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn item_kinds_come_from_the_kind_line_of_the_changed_specs_for_the_items_the_plan_adds() {
        let spec = "# Snooze\n\nKind: new\n\nItems:\n- **snooze**: Snooze an alert. Depends on: none.\n";
        let files = [file("docs/specs/snooze.md", spec)];
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(item_kinds(&files, &ids(&["snooze"])), kinds(&["feature"]));
        assert_eq!(item_kinds(&files, &ids(&["snooze", "other"])), None, "one for each");
        assert_eq!(item_kinds(&files, &[]), None);
        assert_eq!(
            item_kinds(&[file("docs/specs/snooze.md", "# no header\n")], &ids(&["snooze"])),
            None
        );
    }
}
