//! The words on the Map (docs/specs/app-map.md section 1): a name and one plain sentence for each part, and proposed limits,
//! from one read-only model call; cached per part id until the part's paths change; the folder name and "No description yet"
//! when no model answers. The model never decides structure or numbers: its limits are clamped to a sane range around the
//! counted ones, and its words are cut to the store's UTF-16 limits.
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Part, Proposed, Snapshot};
use crate::engines::engine::{EngineId, LocalTarget, SessionSpec, ephemeral_readonly_spec};
use crate::prompt::render_prompt;
use crate::text::truncate_utf16;

const TEMPLATE: &str = include_str!("../../prompts/map-label.md");

/// The longest name and description, in UTF-16 units as the store counts them.
pub const NAME_MAX: usize = 40;
pub const ABOUT_MAX: usize = 160;
/// Parts asked about in one call.
pub const BATCH: usize = 30;
/// The file the words are kept in, in the project's state folder.
pub const CACHE_FILE: &str = "map-labels.json";

/// What the model said about one part, after it was checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Words {
    pub name: String,
    pub about: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed: Option<Proposed>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    /// What the part's paths were when the words were written: new paths, new words.
    key: String,
    #[serde(flatten)]
    words: Words,
}

/// The state file's words by part id.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Cache {
    #[serde(flatten)]
    kept: BTreeMap<String, Kept>,
}

fn key_of(paths: &[String]) -> String {
    let mut h = Sha256::new();
    for p in paths {
        h.update(p.as_bytes());
        h.update([0]);
    }
    h.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect()
}

impl Cache {
    /// Reads the cache; a missing or damaged file is an empty one.
    pub fn load(dir: &Path) -> Cache {
        std::fs::read_to_string(dir.join(CACHE_FILE))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> anyhow::Result<()> {
        crate::fs_util::write_json_atomic(&dir.join(CACHE_FILE), &serde_json::to_value(self)?, false)
    }

    fn get(&self, part: &Part) -> Option<&Words> {
        self.kept
            .get(&part.id)
            .filter(|k| k.key == key_of(&part.paths))
            .map(|k| &k.words)
    }

    fn put(&mut self, part: &Part, words: Words) {
        self.kept.insert(
            part.id.clone(),
            Kept {
                key: key_of(&part.paths),
                words,
            },
        );
    }
}

fn clean(s: &str, max: usize) -> String {
    let flat: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    truncate_utf16(flat.split_whitespace().collect::<Vec<_>>().join(" ").trim(), max)
        .trim()
        .to_string()
}

fn number(v: Option<&Value>) -> Option<u64> {
    let v = v?;
    v.as_u64().or_else(|| {
        v.as_f64()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .map(|f| f.round() as u64)
    })
}

/// What the model's answer says about `parts`: words for the ones it named and the part ids it was asked about, checked. A part
/// it left out, repeated or made up is left alone.
pub fn read_answer(raw: &Value, parts: &[&Part]) -> HashMap<String, Words> {
    let mut out = HashMap::new();
    let Some(items) = raw.get("parts").and_then(Value::as_array) else {
        return out;
    };
    for item in items {
        let Some(part) = item
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| parts.iter().find(|p| p.id == id))
        else {
            continue;
        };
        if out.contains_key(&part.id) {
            continue;
        }
        let name = clean(item.get("name").and_then(Value::as_str).unwrap_or(""), NAME_MAX);
        let about = clean(item.get("about").and_then(Value::as_str).unwrap_or(""), ABOUT_MAX);
        if name.is_empty() || about.is_empty() {
            continue;
        }
        let proposed = match (number(item.get("proposedLines")), number(item.get("proposedDeps"))) {
            (Some(lines), Some(deps)) => Some(Proposed {
                lines: lines.clamp(part.lines, (part.lines * 3).max(part.lines + 500)),
                deps: deps.clamp(part.deps, part.deps + 10),
            }),
            _ => None,
        };
        out.insert(part.id.clone(), Words { name, about, proposed });
    }
    out
}

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "parts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "name": { "type": "string" },
                        "about": { "type": "string" },
                        "proposedLines": { "type": "integer" },
                        "proposedDeps": { "type": "integer" }
                    },
                    "required": ["id", "name", "about", "proposedLines", "proposedDeps"]
                }
            }
        },
        "required": ["parts"]
    })
}

/// The prompt for these parts: each one's id, folders, sizes and a few of its biggest file names.
pub fn prompt(parts: &[&Part], samples: &BTreeMap<String, Vec<String>>) -> anyhow::Result<String> {
    let shown: Vec<Value> = parts
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "folders": p.paths.iter().take(8).collect::<Vec<_>>(),
                "lines": p.lines,
                "files": p.files,
                "libraries": p.deps,
                "bigFiles": samples.get(&p.id).cloned().unwrap_or_default(),
            })
        })
        .collect();
    render_prompt(TEMPLATE, &[("parts", serde_json::to_string_pretty(&shown)?)])
}

/// The session's `SessionSpec`: read-only, fresh, no shell, a scratch directory, answering [`schema`].
pub fn spec(prompt: String, model: &str, budget_usd: f64, cwd: PathBuf, local: Option<LocalTarget>) -> SessionSpec {
    ephemeral_readonly_spec(
        Some(EngineId::Claude),
        model.to_string(),
        prompt,
        schema(),
        cwd,
        budget_usd,
        None,
        local,
        false,
        false,
    )
}

/// Puts words on the snapshot's parts: from the cache where the part's paths are unchanged, else from `ask` (its prompt in, its
/// structured answer out) in batches of [`BATCH`], else the folder name and "No description yet" that the builder left. New
/// words are kept in the cache (saved in `dir`); a part the model gave nothing for is asked about again next time. Proposed
/// limits go only on a part with no limit set. Never fails: a model that cannot answer is the fallback.
pub async fn add_words<F, Fut, E>(
    snap: &mut Snapshot,
    samples: &BTreeMap<String, Vec<String>>,
    dir: Option<&Path>,
    mut ask: F,
) where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Value, E>>,
    E: std::fmt::Display,
{
    let mut cache = dir.map(Cache::load).unwrap_or_default();
    let missing: Vec<&Part> = snap.parts.iter().filter(|p| cache.get(p).is_none()).collect();
    let mut fresh: HashMap<String, Words> = HashMap::new();
    for batch in missing.chunks(BATCH) {
        let Ok(prompt) = prompt(batch, samples) else { continue };
        match ask(prompt).await {
            Ok(raw) => fresh.extend(read_answer(&raw, batch)),
            Err(e) => {
                tracing::debug!("the map's words: no answer ({e})");
                break;
            }
        }
    }
    for part in &snap.parts {
        if let Some(w) = fresh.get(&part.id) {
            cache.put(part, w.clone());
        }
    }
    if !fresh.is_empty()
        && let Some(dir) = dir
        && let Err(e) = cache.save(dir)
    {
        tracing::warn!("the map's words could not be kept: {e:#}");
    }
    for part in &mut snap.parts {
        if let Some(w) = cache.get(part).cloned() {
            part.name = w.name;
            part.about = w.about;
            if part.budget.is_none() {
                part.proposed = w.proposed;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::{Health, Kind, Totals};

    fn part(id: &str, lines: u64, deps: u64) -> Part {
        Part {
            id: id.into(),
            name: id.into(),
            about: "No description yet".into(),
            kind: Kind::Library,
            runs_on: None,
            paths: vec![id.into()],
            lines,
            files: 3,
            deps,
            test_lines: 0,
            budget: None,
            measured: None,
            unused: vec![],
            health: Health::Unbudgeted,
            proposed: None,
        }
    }

    fn snap(parts: Vec<Part>) -> Snapshot {
        Snapshot {
            v: 1,
            commit: "c".into(),
            at: 0,
            parts,
            arrows: vec![],
            totals: Totals::default(),
        }
    }

    fn units(s: &str) -> usize {
        s.encode_utf16().count()
    }

    #[test]
    fn answers_are_checked_cut_to_utf16_limits_and_clamped() {
        let a = part("a", 1000, 4);
        let b = part("b", 10, 0);
        let raw = json!({ "parts": [
            { "id": "a", "name": "  The\n  app\u{7} ", "about": "\u{1F600}".repeat(200), "proposedLines": 1200, "proposedDeps": 5 },
            { "id": "b", "name": "B", "about": "ok", "proposedLines": 5, "proposedDeps": 400 },
            { "id": "ghost", "name": "G", "about": "x", "proposedLines": 1, "proposedDeps": 1 },
            { "id": "a", "name": "Again", "about": "dup", "proposedLines": 1, "proposedDeps": 1 }
        ]});
        let got = read_answer(&raw, &[&a, &b]);
        assert_eq!(got.len(), 2);
        let wa = &got["a"];
        assert_eq!(wa.name, "The app");
        assert!(units(&wa.about) <= ABOUT_MAX && !wa.about.is_empty());
        assert_eq!(wa.proposed, Some(Proposed { lines: 1200, deps: 5 }));
        let wb = &got["b"];
        assert_eq!(wb.proposed, Some(Proposed { lines: 10, deps: 10 }));
    }

    #[test]
    fn a_name_of_emoji_never_passes_forty_units_and_an_empty_one_is_dropped() {
        let a = part("a", 10, 0);
        let raw = json!({ "parts": [
            { "id": "a", "name": "\u{1F680}".repeat(40), "about": "x", "proposedLines": 12, "proposedDeps": 0 }
        ]});
        assert!(units(&read_answer(&raw, &[&a])["a"].name) <= NAME_MAX);
        let blank = json!({ "parts": [{ "id": "a", "name": "  ", "about": "x" }] });
        assert!(read_answer(&blank, &[&a]).is_empty());
        assert!(read_answer(&json!({}), &[&a]).is_empty());
        let no_numbers = json!({ "parts": [{ "id": "a", "name": "N", "about": "x" }] });
        assert_eq!(read_answer(&no_numbers, &[&a])["a"].proposed, None);
    }

    #[test]
    fn the_prompt_names_every_part_with_its_folders_and_files() {
        let a = part("src-a", 10, 0);
        let mut samples = BTreeMap::new();
        samples.insert("src-a".to_string(), vec!["src/a/big.ts".to_string()]);
        let p = prompt(&[&a], &samples).unwrap();
        assert!(p.contains("\"id\": \"src-a\"") && p.contains("src/a/big.ts") && !p.contains("{{"));
    }

    #[tokio::test]
    async fn words_come_from_the_model_once_then_from_the_cache_until_the_paths_change() {
        let dir = tempfile::tempdir().unwrap();
        let ask_count = std::cell::Cell::new(0);
        let answer = |prompt: String| {
            ask_count.set(ask_count.get() + 1);
            assert!(prompt.contains("\"id\": \"a\""));
            async {
                Ok::<_, String>(json!({ "parts": [
                    { "id": "a", "name": "Alpha", "about": "Does alpha.", "proposedLines": 120, "proposedDeps": 1 }
                ]}))
            }
        };
        let mut s = snap(vec![part("a", 100, 0)]);
        add_words(&mut s, &BTreeMap::new(), Some(dir.path()), answer).await;
        assert_eq!(
            (s.parts[0].name.as_str(), s.parts[0].about.as_str()),
            ("Alpha", "Does alpha.")
        );
        assert_eq!(s.parts[0].proposed, Some(Proposed { lines: 120, deps: 1 }));
        assert_eq!(ask_count.get(), 1);

        // Same paths: from the cache, the model is not asked.
        let mut again = snap(vec![part("a", 105, 0)]);
        add_words(&mut again, &BTreeMap::new(), Some(dir.path()), |_p: String| async {
            panic!("asked again");
            #[allow(unreachable_code)]
            Ok::<Value, String>(json!({}))
        })
        .await;
        assert_eq!(again.parts[0].name, "Alpha");

        // New paths: asked again.
        let mut moved = snap(vec![part("a", 100, 0)]);
        moved.parts[0].paths = vec!["a".into(), "extra".into()];
        add_words(&mut moved, &BTreeMap::new(), Some(dir.path()), |_p: String| async {
            Ok::<_, String>(json!({ "parts": [
                { "id": "a", "name": "Beta", "about": "Does beta.", "proposedLines": 100, "proposedDeps": 0 }
            ]}))
        })
        .await;
        assert_eq!(moved.parts[0].name, "Beta");
    }

    #[tokio::test]
    async fn no_model_leaves_folder_names_and_no_description_and_caches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = snap(vec![part("a", 100, 0)]);
        add_words(&mut s, &BTreeMap::new(), Some(dir.path()), |_p: String| async {
            Err::<Value, _>("no model".to_string())
        })
        .await;
        assert_eq!(
            (s.parts[0].name.as_str(), s.parts[0].about.as_str()),
            ("a", "No description yet")
        );
        assert_eq!(s.parts[0].proposed, None);
        assert!(!dir.path().join(CACHE_FILE).exists());
    }

    #[tokio::test]
    async fn a_part_with_a_limit_gets_no_proposal() {
        let mut s = snap(vec![part("a", 100, 0)]);
        s.parts[0].budget = Some(crate::map::Limits {
            lines: Some(500),
            ..Default::default()
        });
        add_words(&mut s, &BTreeMap::new(), None, |_p: String| async {
            Ok::<_, String>(json!({ "parts": [
                { "id": "a", "name": "Alpha", "about": "x", "proposedLines": 120, "proposedDeps": 0 }
            ]}))
        })
        .await;
        assert_eq!(s.parts[0].name, "Alpha");
        assert_eq!(s.parts[0].proposed, None);
    }

    #[tokio::test]
    async fn a_damaged_cache_file_is_an_empty_cache() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CACHE_FILE), "{ not json").unwrap();
        assert!(Cache::load(dir.path()).kept.is_empty());
    }
}
