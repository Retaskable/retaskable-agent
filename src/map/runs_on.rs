//! Where each part runs (docs/specs/app-map.md section 3, "Runs on"): the phone, the cloud or the person's computer. Plain code
//! reads each part's folder name, its files and its kind; a part with no sign of its own (a library) takes the machine of
//! the parts it is used by or uses, the heaviest arrows winning. A part it cannot place has none, and the Map says so.
use std::collections::BTreeMap;

use super::{Arrow, Kind, Machine, Part};

/// Files that say what a part is built for, whatever the folder is called.
fn by_file(name: &str) -> Option<Machine> {
    match name {
        "wrangler.toml" | "wrangler.json" | "wrangler.jsonc" | "dockerfile" | "serverless.yml" | "vercel.json"
        | "fly.toml" | "procfile" => Some(Machine::Cloud),
        "tauri.conf.json" | "electron-builder.yml" | "forge.config.js" | "cargo.toml" => Some(Machine::Computer),
        "info.plist" | "androidmanifest.xml" | "app.json" | "app.config.js" | "app.config.ts" | "eas.json" => {
            Some(Machine::Phone)
        }
        _ => None,
    }
}

/// A folder's name, for the machines it usually runs on.
fn by_name(name: &str) -> Option<Machine> {
    match name {
        "api" | "server" | "backend" | "worker" | "workers" | "service" | "services" | "functions" | "cloud" | "db"
        | "data" | "migrations" => Some(Machine::Cloud),
        "mobile" | "ios" | "android" | "screens" | "frontend" | "client" | "web" => Some(Machine::Phone),
        "agent" | "cli" | "desktop" | "daemon" | "tray" | "helper" | "runner" | "tools" | "scripts" => {
            Some(Machine::Computer)
        }
        _ => None,
    }
}

/// What a part's own folder and files say, or `None`.
pub fn guess(name: &str, kind: Kind, files: &[&str]) -> Option<Machine> {
    if kind == Kind::Outside {
        return None;
    }
    // A phone app's own files win over a deploy file beside them: an Expo app is deployed with a Worker config too, and is still a client.
    let signs: Vec<Machine> = files
        .iter()
        .filter_map(|f| by_file(&f.rsplit('/').next().unwrap_or(f).to_lowercase()))
        .collect();
    if signs.contains(&Machine::Phone) {
        return Some(Machine::Phone);
    }
    if let Some(m) = signs.first() {
        return Some(*m);
    }
    by_name(&name.to_lowercase()).or(if kind == Kind::Data { Some(Machine::Cloud) } else { None })
}

/// Sets `runs_on` on every part: its own signs first, then (twice, so a library used by a library settles) the machine most of
/// its arrows lead to or come from.
pub fn assign(parts: &mut [Part], arrows: &[Arrow], files: &[Vec<&str>]) {
    for (p, f) in parts.iter_mut().zip(files) {
        p.runs_on = guess(&p.name, p.kind, f);
    }
    // A part inside another part's folder, with no sign of its own, runs where that one does (the screens and look-and-feel folders of a
    // phone app are the phone app); the nearest enclosing part with a place wins. Folders are walked shallowest first so it settles in one pass.
    let mut order: Vec<usize> = (0..parts.len()).collect();
    order.sort_by_key(|i| parts[*i].paths.first().map_or(0, |p| p.matches('/').count()));
    for i in order {
        if parts[i].runs_on.is_some() || parts[i].kind == Kind::Outside {
            continue;
        }
        let Some(mine) = parts[i].paths.first().cloned() else {
            continue;
        };
        let home = (0..parts.len())
            .filter(|j| *j != i && parts[*j].runs_on.is_some())
            .filter_map(|j| {
                let theirs = parts[j].paths.first()?;
                let inside = theirs != "."
                    && mine.len() > theirs.len()
                    && mine.starts_with(theirs.as_str())
                    && mine.as_bytes()[theirs.len()] == b'/';
                inside.then_some((theirs.len(), parts[j].runs_on?))
            })
            .max_by_key(|(len, _)| *len);
        if let Some((_, m)) = home {
            parts[i].runs_on = Some(m);
        }
    }
    for _ in 0..2 {
        let at: BTreeMap<String, Option<Machine>> = parts.iter().map(|p| (p.id.clone(), p.runs_on)).collect();
        for p in parts
            .iter_mut()
            .filter(|p| p.runs_on.is_none() && p.kind != Kind::Outside)
        {
            let mut weight: BTreeMap<u8, (Machine, u64)> = BTreeMap::new();
            for a in arrows {
                let other = if a.to == p.id {
                    &a.from
                } else if a.from == p.id {
                    &a.to
                } else {
                    continue;
                };
                if let Some(Some(m)) = at.get(other) {
                    weight.entry(*m as u8).or_insert((*m, 0)).1 += a.count;
                }
            }
            p.runs_on = weight
                .values()
                .max_by_key(|(m, n)| (*n, std::cmp::Reverse(*m as u8)))
                .map(|(m, _)| *m);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::Health;

    fn part(id: &str, kind: Kind) -> Part {
        Part {
            id: id.into(),
            name: id.into(),
            about: String::new(),
            kind,
            runs_on: None,
            paths: vec![],
            lines: 1,
            files: 1,
            deps: 0,
            test_lines: 0,
            budget: None,
            measured: None,
            unused: vec![],
            health: Health::Unbudgeted,
            proposed: None,
        }
    }
    fn arrow(from: &str, to: &str, count: u64) -> Arrow {
        Arrow {
            from: from.into(),
            to: to.into(),
            label: String::new(),
            count,
        }
    }

    #[test]
    fn a_folders_own_signs_place_it() {
        assert_eq!(guess("server", Kind::Service, &[]), Some(Machine::Cloud));
        assert_eq!(
            guess("core", Kind::Service, &["core/wrangler.toml"]),
            Some(Machine::Cloud)
        );
        assert_eq!(guess("app", Kind::App, &["app/app.json"]), Some(Machine::Phone));
        assert_eq!(guess("helper", Kind::Service, &[]), Some(Machine::Computer));
        assert_eq!(
            guess("core", Kind::App, &["core/tauri.conf.json"]),
            Some(Machine::Computer)
        );
        assert_eq!(guess("src", Kind::App, &["src/Cargo.toml"]), Some(Machine::Computer));
        assert_eq!(guess("schema", Kind::Data, &[]), Some(Machine::Cloud));
        assert_eq!(guess("core", Kind::Library, &[]), None);
        assert_eq!(guess("github", Kind::Outside, &[]), None);
    }

    #[test]
    fn a_phone_apps_own_files_beat_a_deploy_file_and_its_folders_follow_it() {
        assert_eq!(
            guess("app", Kind::App, &["app/wrangler.jsonc", "app/eas.json"]),
            Some(Machine::Phone)
        );
        assert_eq!(guess("app", Kind::App, &["app/app.config.js"]), Some(Machine::Phone));
        let mut parts = vec![
            part("app", Kind::App),
            part("app-src-ui", Kind::Library),
            part("app-src-cloud", Kind::Library),
            part("shared", Kind::Library),
        ];
        parts[0].paths = vec!["app".into()];
        parts[1].paths = vec!["app/src/ui".into()];
        parts[2].paths = vec!["app/src/cloud".into()];
        parts[2].name = "cloud".into();
        parts[3].paths = vec!["shared".into()];
        assign(&mut parts, &[], &[vec!["app/eas.json"], vec![], vec![], vec![]]);
        assert_eq!(parts[1].runs_on, Some(Machine::Phone), "inside the app's folder");
        assert_eq!(parts[2].runs_on, Some(Machine::Cloud), "its own folder name says cloud");
        assert_eq!(parts[3].runs_on, None, "outside every part's folder, with no arrows");
    }

    #[test]
    fn a_library_runs_where_its_heaviest_arrows_lead() {
        let mut parts = vec![
            part("screens", Kind::App),
            part("server", Kind::Service),
            part("shared", Kind::Library),
            part("ui", Kind::Library),
            part("loose", Kind::Library),
        ];
        parts[0].name = "mobile".into();
        let arrows = vec![
            arrow("screens", "shared", 10),
            arrow("server", "shared", 60),
            arrow("screens", "ui", 142),
            arrow("ui", "shared", 3),
        ];
        assign(&mut parts, &arrows, &vec![vec![]; 5]);
        let at = |id: &str| parts.iter().find(|p| p.id == id).unwrap().runs_on;
        assert_eq!(at("screens"), Some(Machine::Phone));
        assert_eq!(at("shared"), Some(Machine::Cloud));
        assert_eq!(at("ui"), Some(Machine::Phone));
        assert_eq!(at("loose"), None);
    }
}
