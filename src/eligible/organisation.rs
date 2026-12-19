//! A missing organisation, filled in from the site's list (agent-settings.md section 4.9): a project in config.json that
//! names no organisation (`organisationSlug` and `organisationId` both missing, as projects added before organisations
//! were) says hello with none, and the site attaches it to its owner's oldest organisation, which refuses a repo that is
//! already in another one: its hub is left on no project. The site's list says which organisation the repo is in, so the
//! slug is written into config.json, and the agent restarts once to say it.
use std::path::Path;

use serde_json::{Value, json};

use crate::settings_server::wizard::projects::CloudProject;
use crate::view::ProjectView;

/// Each project with no organisation whose GitHub repo the list has in exactly one organisation: its repo and that slug.
pub fn missing(projects: &[ProjectView], listed: &[CloudProject]) -> Vec<(String, String)> {
    projects
        .iter()
        .filter(|p| p.organisation_slug.is_none() && p.organisation_id.is_none() && !p.github_repo.is_empty())
        .filter_map(|p| {
            let mut slugs: Vec<&str> = listed
                .iter()
                .filter(|l| l.code_host == "github")
                .filter(|l| {
                    l.repo
                        .as_deref()
                        .is_some_and(|r| r.eq_ignore_ascii_case(&p.github_repo))
                })
                .map(|l| l.organisation_slug.as_str())
                .collect();
            slugs.sort_unstable();
            slugs.dedup();
            match slugs[..] {
                [slug] => Some((p.github_repo.clone(), slug.to_string())),
                _ => None, // not listed, or in more than one: nothing to go on
            }
        })
        .collect()
}

/// Writes each slug into `<dir>/config.json`, on the entries for its repo that still name no organisation. How many
/// entries changed.
pub fn write(dir: &Path, fills: &[(String, String)]) -> anyhow::Result<usize> {
    let mut changed = 0;
    crate::config::save_machine_settings(dir, |obj| {
        let Some(Value::Array(projects)) = obj.get_mut("projects") else {
            return;
        };
        for entry in projects.iter_mut().filter_map(Value::as_object_mut) {
            if entry.contains_key("organisationSlug") || entry.contains_key("organisationId") {
                continue;
            }
            let repo = entry.get("githubRepo").and_then(Value::as_str).unwrap_or_default();
            if let Some((_, slug)) = fills.iter().find(|(r, _)| r.eq_ignore_ascii_case(repo)) {
                entry.insert("organisationSlug".into(), json!(slug));
                changed += 1;
            }
        }
    })?;
    Ok(changed)
}
