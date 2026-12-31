//! What the settings page's TestFlight part says (docs/specs/testflight-setup-card.md): the facts about this computer and its
//! projects, turned into ticked lines with a fix for each missing one. The turning is pure; [`probe`] gathers the facts.
use serde::Serialize;

use super::setup_refusal;
use crate::config::ProjectConfig;

/// One line of the card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Line {
    pub ok: bool,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

/// One project's part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectLine {
    pub id: String,
    pub ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Card {
    pub mac: bool,
    pub ready: bool,
    pub summary: String,
    pub lines: Vec<Line>,
    pub projects: Vec<ProjectLine>,
}

impl Card {
    /// What the hello's `computer.testflight` says (`ComputerTestflight`, testflight-setup-in-app.md): the summary and the
    /// lines, nothing about the projects. None on a computer that isn't a Mac, which the site draws no panel for.
    pub fn for_hello(&self) -> Option<serde_json::Value> {
        self.mac
            .then(|| serde_json::json!({ "ready": self.ready, "summary": self.summary, "lines": self.lines }))
    }
}

/// What was found out about this computer.
#[derive(Debug, Clone)]
pub struct Facts {
    pub mac: bool,
    /// `xcodebuild -version`'s first line, or why it did not answer.
    pub xcode: Result<String, String>,
    /// An "Apple Distribution" signing identity is in the keychain.
    pub signing_identity: bool,
}

fn line(ok: bool, text: impl Into<String>, fix: Option<&str>) -> Line {
    Line {
        ok,
        text: text.into(),
        fix: if ok { None } else { fix.map(str::to_string) },
    }
}

/// The card for `projects` given `facts`.
pub fn card(facts: &Facts, projects: &[ProjectConfig]) -> Card {
    if !facts.mac {
        return Card {
            mac: false,
            ready: false,
            summary: "TestFlight builds need a Mac.".into(),
            lines: vec![],
            projects: vec![],
        };
    }
    let xcode_ok = facts.xcode.is_ok();
    let rows: Vec<ProjectLine> = projects
        .iter()
        .map(|p| {
            let refusal = setup_refusal(p, true);
            let off = !p.release.testflight;
            ProjectLine {
                id: p.id.clone().unwrap_or_else(|| p.github_repo.clone()),
                ready: refusal.is_none() && !off,
                why: refusal.map(str::to_string).or_else(|| {
                    off.then(|| "TestFlight is turned off for it in config.json (release.testflight).".to_string())
                }),
            }
        })
        .collect();
    let mut lines = vec![
        line(true, "This is a Mac", None),
        line(
            xcode_ok,
            match &facts.xcode {
                Ok(v) => format!("Xcode is installed ({v})"),
                Err(_) => "Xcode is not installed".into(),
            },
            Some("Install Xcode from the App Store, open it once and accept the licence."),
        ),
        line(
            facts.signing_identity,
            if facts.signing_identity {
                "Signed in to Apple for signing"
            } else {
                "No Apple signing certificate yet (the first build makes one)"
            },
            Some("Open Xcode > Settings > Accounts, add your Apple ID, and choose your team."),
        ),
    ];
    if rows.is_empty() {
        lines.push(line(
            false,
            "No project is added on this computer",
            Some("Add the Retaskable project above, in Projects."),
        ));
    }
    for r in &rows {
        lines.push(line(
            r.ready,
            format!("{}: the iOS app is here", r.id),
            r.why.as_deref(),
        ));
    }
    let ready = xcode_ok && rows.iter().any(|r| r.ready);
    // The signing certificate is not blocking: the first build creates it.
    let first_missing = lines
        .iter()
        .find(|l| !l.ok && l.text != "No Apple signing certificate yet (the first build makes one)");
    let summary = if ready {
        "Ready: a build starts by itself once the website is live.".to_string()
    } else {
        format!(
            "Not ready yet: {}.",
            first_missing
                .map_or("nothing to build", |l| l.fix.as_deref().unwrap_or(&l.text))
                .trim_end_matches('.')
        )
    };
    Card {
        mac: true,
        ready,
        summary,
        lines,
        projects: rows,
    }
}

/// Gathers the facts: runs `xcodebuild -version` and `security find-identity`, each limited to 10 seconds.
pub fn probe() -> Facts {
    fn run(program: &str, args: &[&str]) -> Result<String, String> {
        let mut child = crate::spawn::command(program)
            .args(args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let start = std::time::Instant::now();
        loop {
            match child.try_wait().map_err(|e| e.to_string())? {
                Some(status) => {
                    let mut out = String::new();
                    if let Some(mut s) = child.stdout.take() {
                        std::io::Read::read_to_string(&mut s, &mut out).ok();
                    }
                    return if status.success() { Ok(out) } else { Err(out) };
                }
                None if start.elapsed() > std::time::Duration::from_secs(10) => {
                    child.kill().ok();
                    return Err("timed out".into());
                }
                None => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
    }
    let mac = cfg!(target_os = "macos");
    if !mac {
        return Facts {
            mac,
            xcode: Err("not a Mac".into()),
            signing_identity: false,
        };
    }
    Facts {
        mac,
        xcode: run("xcodebuild", &["-version"])
            .map(|o| o.lines().next().unwrap_or("").trim().to_string())
            .and_then(|v| if v.is_empty() { Err("no answer".into()) } else { Ok(v) }),
        signing_identity: run("security", &["find-identity", "-v", "-p", "codesigning"])
            .map(|o| o.contains("Apple Distribution"))
            .unwrap_or(false),
    }
}

#[cfg(test)]
mod tests;
