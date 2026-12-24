//! Live steps of an expert session (docs/specs/engines/08-live-transcripts.md section 8.2): the hub's `watch`, sent
//! when someone opens the session, is answered with the steps of its newest turn, then with the new ones as the run's
//! file grows, until `unwatch` or the connection ends. Read from this computer's files and clipped as every transcript is; the
//! hub passes the steps on and keeps none.
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinSet;

use crate::expert::detail::{self, Now};
use crate::expert::history::{self, HISTORY_LIMIT, STEPS_BYTES, Turn};
use crate::expert::is_session_id;

/// How often a watched session's file is looked at.
const EVERY: Duration = Duration::from_secs(1);

/// The sessions watched over one connection, each by a task that ends with it.
pub(super) struct Watching {
    runs: PathBuf,
    out: UnboundedSender<Value>,
    tasks: HashMap<String, JoinSet<()>>,
}

impl Watching {
    /// `runs` is the project's folder of runs, one folder an item.
    pub(super) fn new(runs: PathBuf, out: UnboundedSender<Value>) -> Self {
        Self {
            runs,
            out,
            tasks: HashMap::new(),
        }
    }

    /// `watch`: from the start of the newest turn, again when it was watched already (someone else opened it). The id
    /// becomes a folder name, so one that isn't an expert session's is left alone.
    pub(super) fn watch(&mut self, session: &str) {
        if !is_session_id(session) {
            return;
        }
        let (dir, id, out) = (self.runs.join(session), session.to_string(), self.out.clone());
        let mut task = JoinSet::new();
        task.spawn(follow(dir, id, out));
        self.tasks.insert(session.to_string(), task);
    }

    pub(super) fn unwatch(&mut self, session: &str) {
        self.tasks.remove(session); // dropping the set stops its task
    }
}

async fn follow(dir: PathBuf, session: String, out: UnboundedSender<Value>) {
    let mut tail = Tail::new(dir);
    let mut full = true;
    let mut told: Option<Now> = None;
    loop {
        let read = tokio::task::spawn_blocking(move || {
            let events = tail.read();
            (tail, events)
        });
        let Ok((back, events)) = read.await else { return };
        tail = back;
        // Between two steps, what it is doing goes as it changes; a message without it says the last one is over.
        if !events.is_empty() || tail.now != told {
            let mut msg = json!({ "type": "session_events", "sessionId": session, "events": events });
            if let Some(now) = &tail.now {
                msg["now"] = now.to_json();
            }
            told = tail.now.clone();
            if full {
                msg["full"] = json!(true);
            }
            full = false;
            if out.send(msg).is_err() {
                return;
            }
        }
        tokio::time::sleep(EVERY).await;
    }
}

/// Where a session's newest run file has been read to.
struct Tail {
    dir: PathBuf,
    file: Option<PathBuf>,
    /// The bytes read: whole lines only, so one still being written is read once it is complete.
    read: u64,
    /// When the turn began, and how many of its steps were read. The lines have no time of their own, so a step's is the
    /// turn's plus its place: the same on every read, and later than the step before it.
    at: i64,
    steps: i64,
    /// The engine the run's newest turn is on (its meta line), whose lines are read in its shape.
    engine: crate::engines::engine::EngineId,
    /// What it is doing since its last step, when the engine says.
    now: Option<Now>,
}

impl Tail {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            file: None,
            read: 0,
            at: 0,
            steps: 0,
            engine: crate::engines::engine::EngineId::Claude,
            now: None,
        }
    }

    /// The steps since the last read. The first read of a file gives its newest turn's only, at most [`HISTORY_LIMIT`].
    fn read(&mut self) -> Vec<Value> {
        let Some(file) = newest(&self.dir) else {
            return Vec::new();
        };
        let first = self.file.as_ref() != Some(&file);
        if first {
            (self.read, self.at, self.steps, self.now) = (0, 0, 0, None);
            self.file = Some(file.clone());
        }
        let mut new = Vec::new();
        for line in self.lines(&file) {
            let Ok(ev) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if ev.get("type").and_then(Value::as_str) == Some("retaskable_meta") {
                (self.at, self.steps) = (ev.get("at").and_then(Value::as_i64).unwrap_or(0), 0);
                self.engine = history::engine_of_meta(&ev);
                self.now = None;
                if first {
                    new.clear();
                }
                continue;
            }
            if let Some(now) = detail::now(&ev, self.now.as_ref()) {
                self.now = Some(now);
                continue;
            }
            for mut step in history::steps_on(self.engine, &ev, self.at) {
                step.at = self.at + self.steps;
                self.steps += 1;
                self.now = None;
                new.push(Turn::event_json(&step));
            }
        }
        if first && new.len() > HISTORY_LIMIT {
            new.drain(..new.len() - HISTORY_LIMIT);
        }
        detail::fit(&mut new, STEPS_BYTES);
        new
    }

    /// The whole lines after what was read.
    fn lines(&mut self, file: &Path) -> Vec<Vec<u8>> {
        let mut lines = Vec::new();
        let Ok(mut f) = std::fs::File::open(file) else {
            return lines;
        };
        if f.metadata().is_ok_and(|m| m.len() <= self.read) || f.seek(SeekFrom::Start(self.read)).is_err() {
            return lines;
        }
        let mut reader = BufReader::new(f);
        loop {
            let mut line = Vec::new();
            match reader.read_until(b'\n', &mut line) {
                Ok(n) if n > 0 && line.ends_with(b"\n") => {
                    self.read += n as u64;
                    lines.push(line);
                }
                _ => return lines,
            }
        }
    }
}

/// The session's own run file written to last. Its helpers' runs are in the same folder: only the session's say who spoke (`by`).
/// With none that does (runs from before it was kept), the newest of them all.
fn newest(dir: &Path) -> Option<PathBuf> {
    let mut files: Vec<(bool, SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .map(|p| {
            let at = std::fs::metadata(&p).and_then(|m| m.modified());
            (is_own(&p), at.unwrap_or(SystemTime::UNIX_EPOCH), p)
        })
        .collect();
    files.sort();
    files.pop().map(|(_, _, p)| p)
}

fn is_own(file: &Path) -> bool {
    // A meta line can carry a whole message (20,000 characters), never more than this.
    const META_MAX: u64 = 256 * 1024;
    let mut line = Vec::new();
    std::fs::File::open(file)
        .and_then(|f| BufReader::new(f.take(META_MAX)).read_until(b'\n', &mut line))
        .is_ok_and(|_| serde_json::from_slice::<Value>(&line).is_ok_and(|m| m.get("by").is_some_and(Value::is_string)))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn meta(at: i64, by: Option<&str>) -> String {
        let mut m = json!({ "type": "retaskable_meta", "engine": "claude", "at": at });
        if let Some(by) = by {
            m["by"] = json!(by);
        }
        format!("{m}\n")
    }
    fn said(text: &str) -> String {
        format!(
            "{}\n",
            json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": text }] } })
        )
    }
    fn add(file: &Path, text: &str) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }
    fn shown(events: &[Value]) -> Vec<(i64, &str)> {
        (events.iter())
            .map(|e| (e["at"].as_i64().unwrap(), e["text"].as_str().unwrap()))
            .collect()
    }

    #[test]
    fn the_newest_turn_comes_first_then_only_what_is_new_in_whole_lines() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        let mut tail = Tail::new(dir.path().to_path_buf());
        assert!(tail.read().is_empty(), "no run yet");
        add(
            &file,
            &[meta(100, Some("ada")), said("old"), meta(5000, Some("ada")), said("a")].concat(),
        );
        assert_eq!(shown(&tail.read()), [(5000, "a")]);
        assert!(tail.read().is_empty(), "nothing new");
        let (b, c) = (said("b"), said("c"));
        let (half, rest) = c.split_at(20);
        add(&file, &format!("{b}{half}"));
        assert_eq!(shown(&tail.read()), [(5001, "b")], "a line still being written waits");
        add(&file, rest);
        assert_eq!(shown(&tail.read()), [(5002, "c")]);
        // The next turn goes on in the same file, and a fresh watch gives the same times again.
        add(&file, &[meta(9000, Some("ada")), said("d"), said("e")].concat());
        assert_eq!(shown(&tail.read()), [(9000, "d"), (9001, "e")]);
        let again = Tail::new(dir.path().to_path_buf()).read();
        assert_eq!(shown(&again), [(9000, "d"), (9001, "e")]);
    }

    #[test]
    fn a_turns_answer_is_its_last_step_but_the_result() {
        let dir = tempfile::tempdir().unwrap();
        let result = json!({ "type": "result", "subtype": "success", "structured_output": { "summary": "Did it." } });
        add(
            &dir.path().join("s.jsonl"),
            &format!("{}{result}\n", meta(10, Some("ada"))),
        );
        let read = Tail::new(dir.path().to_path_buf()).read();
        assert_eq!(shown(&read), [(10, "Did it."), (11, "Finished: done")]);
    }

    #[test]
    fn a_long_turn_gives_its_last_steps_and_a_helpers_run_is_not_the_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let lines: String = (0..HISTORY_LIMIT + 5).map(|i| said(&i.to_string())).collect();
        add(
            &dir.path().join("own.jsonl"),
            &format!("{}{lines}", meta(0, Some("ada"))),
        );
        std::thread::sleep(Duration::from_millis(20));
        add(
            &dir.path().join("helper.jsonl"),
            &format!("{}{}", meta(50, None), said("helping")),
        );
        let mut tail = Tail::new(dir.path().to_path_buf());
        let read = tail.read();
        assert_eq!(read.len(), HISTORY_LIMIT);
        assert_eq!(shown(&read)[0], (5, "5"));
        add(&dir.path().join("helper.jsonl"), &said("still helping"));
        assert!(tail.read().is_empty());
    }

    #[test]
    fn between_steps_it_says_what_the_model_is_doing_and_a_step_ends_that() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        let tick = |n: u64| {
            let ev = json!({ "type": "system", "subtype": "thinking_tokens", "estimated_tokens": n });
            format!("{ev}\n")
        };
        add(&file, &[meta(1, Some("ada")), tick(5), tick(90)].concat());
        let mut tail = Tail::new(dir.path().to_path_buf());
        assert!(tail.read().is_empty());
        let now = tail.now.clone().unwrap();
        assert_eq!((now.doing, now.tokens), ("thinking", 90));
        let msg = json!({ "type": "session_events", "sessionId": "s", "events": [], "now": now.to_json() });
        crate::connector::hub_contract::check(&msg).unwrap();
        add(&file, &said("Here."));
        assert_eq!(shown(&tail.read()), [(1, "Here.")]);
        assert_eq!(tail.now, None);
    }
}
