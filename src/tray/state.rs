//! What the tray shows, as plain functions over what the agent knows (tray/04-the-tray-agent.md sections 4.1 and
//! 4.6): the icon's state, the tooltip, the status line and the greyed-out computer line. No I/O.
#[cfg(test)]
pub(crate) mod tests;

use std::time::Duration;

use crate::text::clip;

/// How long "restarted at 14:05" stays in the status line.
const RESTARTED_SHOWN: Duration = Duration::from_secs(10 * 60);

/// One cloud's link, as the tray reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkState {
    /// No refresh token.
    NotLinked,
    /// A link is waiting for its code to be approved.
    Waiting {
        code: Option<String>,
    },
    /// A token, but the cloud can't be reached.
    Offline,
    /// The cloud answered `invalid_grant`: reads Offline until linked again or forgotten.
    UnlinkedOnTheWebsite,
    Connected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudInput {
    /// "Production", "Staging", "Local" or "Custom".
    pub name: String,
    /// The cloud's URL, no trailing slash.
    pub url: String,
    pub host: String,
    /// While waiting: the `/link` page with the code filled in.
    pub link_page: Option<String>,
    pub link: LinkState,
}

/// Where a quit or a restart to load new code has got to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit {
    None,
    QuittingWhenIdle,
    RestartingForNewCode,
    /// Back after a restart: the local time it happened ("14:05") and how long ago.
    Restarted {
        at: String,
        ago: Duration,
    },
}

/// The shared backlog's approval, waiting for the person at the machine (installers.md section 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BacklogWait {
    pub host: String,
    /// While its code waits: the `/link` page with it filled in.
    pub link_page: Option<String>,
    /// Unlinked on the store's agents page: "link again?" instead of "Approve".
    pub unlinked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayInput {
    pub clouds: Vec<CloudInput>,
    pub all_paused: bool,
    pub sessions: usize,
    pub has_project: bool,
    pub exit: Exit,
    /// Set while the shared backlog's approval waits for the person at the machine.
    pub backlog: Option<BacklogWait>,
    /// A release build: Open Retaskable.
    pub is_release: bool,
    /// The install has a window to open (`retaskable-window` beside the executable): Open Retaskable opens it.
    pub has_window: bool,
    pub machine: String,
    /// A sign-in from Getting started is running, by the tool's name ("GitHub", "Claude"): the status line says so.
    pub signing_in: Option<String>,
    /// Something has been failing for a while (the shared backlog unreachable for [`ATTENTION_AFTER`]): what, in a
    /// few words. The icon reads Offline, the tooltip and the status line say it.
    pub attention: Option<String>,
    /// What this computer has spent today and its daily limit (0 = none set); `None` before anything is known.
    pub spend: Option<Spend>,
    /// While a timed pause is on: how long until work resumes by itself.
    pub resumes_in: Option<Duration>,
    /// What this computer is working on now, the ones that need the person first (agent-and-app-apart.md section 3).
    pub work: Vec<WorkRow>,
}

/// One item this computer holds: its title and where it is, in a few plain words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkRow {
    pub title: String,
    pub words: String,
    /// It is the person's move: a question to answer or a decision to make.
    pub needs_you: bool,
}

impl WorkRow {
    /// From the backlog's spelling of an item's state ("needs_human", "building").
    pub fn new(title: &str, state: &str) -> Self {
        let needs_you = matches!(state, "needs_human" | "needs_clarification");
        let words = if needs_you {
            "needs you".to_string()
        } else {
            let plain = state.replace('_', " ");
            let mut chars = plain.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        };
        WorkRow {
            title: title.to_string(),
            words,
            needs_you,
        }
    }
}

/// The rows the menu has room for; the rest are counted in its heading.
pub const WORK_SLOTS: usize = 5;

/// The held items as rows, the ones that need the person first, each group in the order given.
pub fn work_rows<'a>(items: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<WorkRow> {
    let mut rows: Vec<WorkRow> = items.into_iter().map(|(t, s)| WorkRow::new(t, s)).collect();
    rows.sort_by_key(|r| !r.needs_you);
    rows
}

/// Today's spend on this computer, in dollars, and its limit (0 when there is none).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spend {
    pub today_cents: u64,
    pub daily_cents: u64,
}

/// How long the shared backlog has to keep failing before the tray says so: a blip isn't news.
pub const ATTENTION_AFTER: Duration = Duration::from_secs(5 * 60);

/// What the tray says needs attention: the oldest failing streak of `failures` (each project's `since`, ISO 8601, and
/// its plain-words message) that began before `cutoff` (the same format, `ATTENTION_AFTER` ago). ISO 8601 in UTC
/// sorts as time does.
pub fn attention<'a>(failures: impl IntoIterator<Item = (&'a str, &'a str)>, cutoff: &str) -> Option<String> {
    failures
        .into_iter()
        .filter(|(since, _)| *since <= cutoff)
        .min_by_key(|(since, _)| *since)
        .map(|(_, message)| clip(message, ATTENTION_MAX))
}

/// A cut message still reads as a sentence in a menu line.
const ATTENTION_MAX: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconState {
    NotLinked,
    Waiting,
    Offline,
    Connected,
}

/// Section 4.1, following `trayState`: every linked cloud's state, worst first (Offline, Waiting, Connected);
/// Not linked only when none of them is.
pub fn icon_state(input: &TrayInput) -> IconState {
    let any = |f: fn(&LinkState) -> bool| input.clouds.iter().any(|c| f(&c.link));
    if input.attention.is_some() || any(|l| matches!(l, LinkState::Offline | LinkState::UnlinkedOnTheWebsite)) {
        IconState::Offline
    } else if any(|l| matches!(l, LinkState::Waiting { .. })) || input.work.iter().any(|w| w.needs_you) {
        IconState::Waiting
    } else if any(|l| matches!(l, LinkState::Connected)) {
        IconState::Connected
    } else {
        IconState::NotLinked
    }
}

pub(super) fn link_text(link: &LinkState) -> String {
    match link {
        LinkState::NotLinked => "not linked".into(),
        LinkState::Waiting { code } => match code {
            Some(code) => format!("waiting: {code}"),
            None => "waiting for approval".into(),
        },
        LinkState::Offline => "offline".into(),
        LinkState::UnlinkedOnTheWebsite => "unlinked on the website".into(),
        LinkState::Connected => "connected".into(),
    }
}

fn paused(input: &TrayInput) -> bool {
    input.has_project && input.all_paused
}

/// Section 4.6, following `trayTooltip`: "Retaskable · Production: connected · Local: offline", clouds not linked
/// left out (the first one shown when none is linked), " · Paused" while every project is, " · 1 waiting for you"
/// while the backlog waits.
pub fn tooltip(input: &TrayInput) -> String {
    let linked: Vec<&CloudInput> = input.clouds.iter().filter(|c| c.link != LinkState::NotLinked).collect();
    let shown = if linked.is_empty() {
        input.clouds.iter().take(1).collect()
    } else {
        linked
    };
    let mut parts = vec!["Retaskable".to_string()];
    parts.extend(shown.iter().map(|c| format!("{}: {}", c.name, link_text(&c.link))));
    if paused(input) {
        parts.push("Paused".into());
    }
    if input.backlog.is_some() {
        parts.push("1 waiting for you".into());
    }
    let needs = input.work.iter().filter(|w| w.needs_you).count();
    if needs > 0 {
        parts.push(format!("{needs} need{} you", if needs == 1 { "s" } else { "" }));
    }
    if input.attention.is_some() {
        parts.push("Needs attention".into());
    }
    parts.join(" · ")
}

/// The menu's first line (disabled), following `statusLine`; "restarted at 14:05" ends the running, paused and
/// idle lines for 10 minutes after a restart.
fn status_what(input: &TrayInput) -> String {
    let s = input.sessions;
    let sessions = format!("{s} thing{}", if s == 1 { "" } else { "s" });
    let restarted = match &input.exit {
        Exit::Restarted { at, ago } if *ago < RESTARTED_SHOWN => format!(" · restarted at {at}"),
        _ => String::new(),
    };
    if input.exit == Exit::QuittingWhenIdle {
        let n = if s > 0 { format!(" ({sessions})") } else { String::new() };
        format!("quitting when idle{n}")
    } else if input.exit == Exit::RestartingForNewCode {
        "restarting for new code".into()
    } else if let Some(tool) = &input.signing_in {
        format!("signing in to {tool}")
    } else if let Some(why) = &input.attention {
        format!("needs attention: {why}")
    } else if !input.has_project {
        "no project set up yet".into()
    } else if s > 0 {
        format!("working on {s} thing{}{restarted}", if s == 1 { "" } else { "s" })
    } else if paused(input) {
        match input.resumes_in {
            Some(left) => format!("paused · back in {}{restarted}", duration_words(left)),
            None => format!("paused{restarted}"),
        }
    } else {
        format!("idle{restarted}")
    }
}

/// The tooltip's line: "Retaskable · working on 2 things".
pub fn status_line(input: &TrayInput) -> String {
    format!("Retaskable · {}", status_what(input))
}

/// The menu's one grey line on top (2026-12-14): what the agent is doing and today's spend, "Working on 2 things · $3.70 of $10
/// today"; while this install is signed out it says that alone ("Not signed in"), since nothing is working.
pub fn header_line(input: &TrayInput) -> String {
    if let Some(out) = signed_out_line(input) {
        return out.into();
    }
    let what = status_what(input);
    let mut chars = what.chars();
    let what = chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default();
    match spend_words(input) {
        Some(spend) => format!("{what} · {spend}"),
        None => what,
    }
}

/// "42 min" or "1 h 5 min": how long, rounded up to a minute.
pub fn duration_words(d: Duration) -> String {
    let mins = d.as_secs().div_ceil(60).max(1);
    if mins < 60 {
        format!("{mins} min")
    } else if mins.is_multiple_of(60) {
        format!("{} h", mins / 60)
    } else {
        format!("{} h {} min", mins / 60, mins % 60)
    }
}

/// "$3.70 of $10 today" ("$3.70 today" with no limit): this computer's spend today and its `budget.dailyUsd`; none before any spend.
pub fn spend_words(input: &TrayInput) -> Option<String> {
    let s = input.spend?;
    if s.today_cents == 0 && s.daily_cents == 0 {
        return None;
    }
    let today = format!("${}.{:02}", s.today_cents / 100, s.today_cents % 100);
    Some(if s.daily_cents > 0 {
        format!("{today} of {} today", dollars(s.daily_cents))
    } else {
        format!("{today} today")
    })
}

/// 10 not 10.00, 7.5 not 7.50.
fn dollars(cents: u64) -> String {
    let t = format!("{}.{:02}", cents / 100, cents % 100);
    format!("${}", t.trim_end_matches('0').trim_end_matches('.'))
}

/// Why this install isn't signed in, when it isn't: its own cloud decides it; a checkout (not a release build) has none.
pub fn signed_out_line(input: &TrayInput) -> Option<&'static str> {
    if !input.is_release {
        return None;
    }
    match input.clouds.first()?.link {
        LinkState::NotLinked => Some("Not signed in"),
        LinkState::Waiting { .. } => Some("Waiting for you to approve the sign-in"),
        LinkState::UnlinkedOnTheWebsite => Some("Sign-in expired"),
        LinkState::Offline | LinkState::Connected => None,
    }
}
