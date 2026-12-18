//! The desktop window's preferences (docs/specs/window-prefs.md, contract: Retaskable.com's desktop-window.md section 3): the
//! `WindowPrefs` the app reads and changes, their defaults, clamping to the presets, merging a partial update, the
//! `window-prefs.json` file, the off-screen rule for a remembered place, and where the Companion strip sits. Plain code, no
//! window: `src/bin/window.rs` applies it.
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The file in the agent's state folder.
pub const FILE: &str = "window-prefs.json";

pub const ZOOMS: [f64; 7] = [0.75, 0.9, 1.0, 1.15, 1.3, 1.5, 1.75];
pub const HEIGHTS: [u32; 4] = [100, 150, 200, 280];
pub const TEXTS: [f64; 4] = [1.0, 1.25, 1.5, 2.0];

/// A remembered place is kept only while at least this much of it shows on some screen (rule 2).
const MIN_SHOWING: (u32, u32) = (100, 50);
/// The card's width, as a share of the screen, between these logical pixels.
const CARD_SHARE: f64 = 0.6;
const CARD_MIN: f64 = 480.0;
const CARD_MAX: f64 = 1000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Windowed,
    Borderless,
    Fullscreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Size {
    #[serde(rename = "1200x800")]
    S1200x800,
    #[serde(rename = "1440x860")]
    S1440x860,
    #[serde(rename = "1600x960")]
    S1600x960,
    #[serde(rename = "1920x1080")]
    S1920x1080,
    #[serde(rename = "430x900")]
    S430x900,
    #[serde(rename = "custom")]
    Custom,
}

impl Size {
    /// The preset's inner size in logical pixels; `None` for custom.
    pub fn dims(self) -> Option<(u32, u32)> {
        match self {
            Size::S1200x800 => Some((1200, 800)),
            Size::S1440x860 => Some((1440, 860)),
            Size::S1600x960 => Some((1600, 960)),
            Size::S1920x1080 => Some((1920, 1080)),
            Size::S430x900 => Some((430, 900)),
            Size::Custom => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Bottom,
    Top,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Width {
    Full,
    Card,
}

/// A rectangle in physical pixels: a screen, or a window's place (outer position, inner size).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionPrefs {
    pub on: bool,
    pub height: u32,
    pub text: f64,
    pub edge: Edge,
    pub width: Width,
    pub start_with_app: bool,
    pub hide_when_idle: bool,
    /// The Companion is the only window shown: the main window is hidden until the person switches back (the buttons at
    /// the top right of either, or the tray's Open Retaskable).
    #[serde(default)]
    pub only: bool,
}

impl Default for CompanionPrefs {
    fn default() -> Self {
        Self {
            on: false,
            height: 150,
            text: 1.0,
            edge: Edge::Bottom,
            width: Width::Full,
            start_with_app: false,
            hide_when_idle: false,
            only: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowPrefs {
    pub mode: Mode,
    pub size: Size,
    pub zoom: f64,
    pub on_top: bool,
    pub remember_place: bool,
    pub launch_at_login: bool,
    pub background_saver: bool,
    pub close_keeps_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<Rect>,
    pub companion: CompanionPrefs,
}

impl Default for WindowPrefs {
    fn default() -> Self {
        Self {
            mode: Mode::Windowed,
            size: Size::S1200x800,
            zoom: 1.0,
            on_top: false,
            remember_place: true,
            launch_at_login: false,
            background_saver: true,
            close_keeps_running: true,
            place: None,
            companion: CompanionPrefs::default(),
        }
    }
}

/// What this computer can do (`can` in the contract).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Can {
    pub on_top: bool,
    pub launch_at_login: bool,
    pub borderless: bool,
    pub fullscreen: bool,
    pub companion: bool,
}

impl Can {
    /// Everything, for tests and for the systems that do it all.
    pub const ALL: Can = Can {
        on_top: true,
        launch_at_login: true,
        borderless: true,
        fullscreen: true,
        companion: true,
    };
}

/// The preset nearest to `v`.
fn nearest(v: f64, presets: &[f64]) -> f64 {
    presets
        .iter()
        .copied()
        .min_by(|a, b| (a - v).abs().total_cmp(&(b - v).abs()))
        .unwrap_or(1.0)
}

fn nearest_u32(v: f64, presets: &[u32]) -> u32 {
    presets
        .iter()
        .copied()
        .min_by(|a, b| (f64::from(*a) - v).abs().total_cmp(&(f64::from(*b) - v).abs()))
        .unwrap_or(presets[0])
}

fn boolean(key: &str, v: &Value) -> Result<bool, String> {
    v.as_bool().ok_or_else(|| format!("{key} must be true or false"))
}

fn number(key: &str, v: &Value) -> Result<f64, String> {
    v.as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| format!("{key} must be a number"))
}

fn word<T: for<'de> Deserialize<'de>>(key: &str, v: &Value) -> Result<T, String> {
    serde_json::from_value(v.clone()).map_err(|_| format!("{key} is not one of the choices"))
}

impl CompanionPrefs {
    fn merge(&mut self, update: &Map<String, Value>) -> Result<(), String> {
        for (k, v) in update {
            match k.as_str() {
                "on" => {
                    self.on = boolean(k, v)?;
                    if !self.on {
                        self.only = false;
                    }
                }
                "only" => {
                    self.only = boolean(k, v)?;
                    if self.only {
                        self.on = true;
                    }
                }
                "height" => self.height = nearest_u32(number(k, v)?, &HEIGHTS),
                "text" => self.text = nearest(number(k, v)?, &TEXTS),
                "edge" => self.edge = word(k, v)?,
                "width" => self.width = word(k, v)?,
                "startWithApp" => self.start_with_app = boolean(k, v)?,
                "hideWhenIdle" => self.hide_when_idle = boolean(k, v)?,
                _ => {}
            }
        }
        Ok(())
    }
}

impl WindowPrefs {
    /// These prefs with a partial update merged in. Unknown keys and `place` (the window's own) are dropped, numbers are
    /// clamped to the presets, and a body or a value that is not what the contract says is an `Err` with the prefs untouched.
    pub fn merged(&self, body: &Value) -> Result<WindowPrefs, String> {
        let update = body.as_object().ok_or("The body must be a JSON object.")?;
        let mut next = self.clone();
        for (k, v) in update {
            match k.as_str() {
                "mode" => next.mode = word(k, v)?,
                "size" => next.size = word(k, v)?,
                "zoom" => next.zoom = nearest(number(k, v)?, &ZOOMS),
                "onTop" => next.on_top = boolean(k, v)?,
                "rememberPlace" => next.remember_place = boolean(k, v)?,
                "launchAtLogin" => next.launch_at_login = boolean(k, v)?,
                "backgroundSaver" => next.background_saver = boolean(k, v)?,
                "closeKeepsRunning" => next.close_keeps_running = boolean(k, v)?,
                "companion" => next
                    .companion
                    .merge(v.as_object().ok_or("companion must be an object")?)?,
                _ => {}
            }
        }
        Ok(next)
    }

    /// Leaves off what this computer cannot do.
    pub fn limited(mut self, can: &Can) -> WindowPrefs {
        if !can.on_top {
            self.on_top = false;
        }
        if !can.launch_at_login {
            self.launch_at_login = false;
        }
        if !can.companion {
            self.companion.on = false;
            self.companion.only = false;
            self.companion.start_with_app = false;
        }
        match self.mode {
            Mode::Borderless if !can.borderless => self.mode = Mode::Windowed,
            Mode::Fullscreen if !can.fullscreen => self.mode = Mode::Windowed,
            _ => {}
        }
        self
    }

    /// The prefs and what the computer can do, as the routes answer.
    pub fn answer(&self, can: &Can) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(o) = v.as_object_mut() {
            o.insert("can".into(), serde_json::to_value(can).unwrap_or(Value::Null));
        }
        v
    }

    /// The preset's logical size, or `None` for a custom size.
    pub fn preset_dims(&self) -> Option<(u32, u32)> {
        self.size.dims()
    }
}

/// Reads the prefs file in `dir`. No file is the defaults. A file that cannot be read as prefs is moved to `.bad` and the
/// defaults are used, so a broken file never stops the window and is still there to look at.
pub fn load(dir: &Path) -> WindowPrefs {
    let file = dir.join(FILE);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return WindowPrefs::default(),
        Err(_) => return keep_bad(&file),
    };
    let parsed = serde_json::from_str::<Value>(&text)
        .map_err(|e| e.to_string())
        .and_then(|v| {
            let mut prefs = WindowPrefs::default().merged(&v)?;
            prefs.place = v
                .get("place")
                .and_then(|p| serde_json::from_value::<Rect>(p.clone()).ok())
                .filter(|r| r.w > 0 && r.h > 0);
            Ok(prefs)
        });
    parsed.unwrap_or_else(|_| keep_bad(&file))
}

fn keep_bad(file: &Path) -> WindowPrefs {
    let mut bad = file.as_os_str().to_owned();
    bad.push(".bad");
    let _ = std::fs::rename(file, PathBuf::from(bad));
    WindowPrefs::default()
}

/// [`load`] for a reader that must not move a bad file aside (the tray's look at `companion.on`).
pub fn load_quiet(dir: &Path) -> WindowPrefs {
    std::fs::read_to_string(dir.join(FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| WindowPrefs::default().merged(&v).ok())
        .unwrap_or_default()
}

/// Writes the prefs file in `dir`, atomically.
pub fn save(dir: &Path, prefs: &WindowPrefs) -> anyhow::Result<()> {
    let value = serde_json::to_value(prefs)?;
    crate::fs_util::write_json_atomic(&dir.join(FILE), &value, false)
}

/// Whether a remembered place still shows on some screen (rule 2): at least [`MIN_SHOWING`] of it, or all of it if smaller.
pub fn place_shows(place: &Rect, screens: &[Rect]) -> bool {
    let overlap = |a_start: i64, a_len: u32, b_start: i64, b_len: u32| {
        let end = (a_start + i64::from(a_len)).min(b_start + i64::from(b_len));
        (end - a_start.max(b_start)).max(0)
    };
    screens.iter().any(|s| {
        let w = overlap(i64::from(place.x), place.w, i64::from(s.x), s.w);
        let h = overlap(i64::from(place.y), place.h, i64::from(s.y), s.h);
        w > 0 && h > 0 && w >= i64::from(MIN_SHOWING.0.min(place.w)) && h >= i64::from(MIN_SHOWING.1.min(place.h))
    })
}

/// The place to open at: the remembered one when asked for and still on a screen, else `None` (centred).
pub fn start_place(prefs: &WindowPrefs, screens: &[Rect]) -> Option<Rect> {
    prefs.place.filter(|p| prefs.remember_place && place_shows(p, screens))
}

/// Where the Companion sits on `screen` (physical pixels), at the monitor's `scale`: its height and card width are logical
/// pixels, the strip hugs the bottom or the top edge, a card is centred.
pub fn companion_rect(screen: &Rect, scale: f64, c: &CompanionPrefs) -> Rect {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let h = ((f64::from(c.height) * scale).round() as u32).clamp(1, screen.h.max(1));
    let w = match c.width {
        Width::Full => screen.w,
        Width::Card => {
            let want = f64::from(screen.w) * CARD_SHARE;
            (want.clamp(CARD_MIN * scale, CARD_MAX * scale).round() as u32).min(screen.w)
        }
    };
    let x = screen.x + (screen.w.saturating_sub(w) / 2) as i32;
    let y = match c.edge {
        Edge::Top => screen.y,
        Edge::Bottom => screen.y + screen.h.saturating_sub(h) as i32,
    };
    Rect { x, y, w, h }
}

/// Whether a request's `Origin` may use the window routes: none (the page's own same-origin request) or the window's own.
pub fn origin_allowed(origin: Option<&str>, app_origin: &str) -> bool {
    origin.is_none_or(|o| o == app_origin)
}

/// The page the Companion shows when the app has no `/companion` page (or has not drawn it): never a blank frame.
pub const COMPANION_MISSING: &str = "<!doctype html><meta charset=utf-8><title>Retaskable Companion</title><body style=\"font:14px system-ui;margin:0;padding:1rem;display:flex;align-items:center;height:100vh;box-sizing:border-box;background:#1c1c1e;color:#e5e5e7\"><p style=\"margin:0\">Companion is not available in this version of the app.</p>";

/// A script for the Companion's page: when the app's `/companion` page has not put an element with `data-companion` on the
/// page after six seconds, it is replaced by [`COMPANION_MISSING`]'s note.
pub fn companion_fallback_script() -> String {
    let note = COMPANION_MISSING
        .replace('\\', "\\\\")
        .replace('`', "\\`")
        .replace("${", "\\${");
    format!(
        "(function(){{var t=Date.now();var i=setInterval(function(){{if(document.querySelector('[data-companion]')){{clearInterval(i);return;}}if(Date.now()-t>6000){{clearInterval(i);document.open();document.write(`{note}`);document.close();}}}},500);}})();"
    )
}

/// The script that tells the page it is in the background (`data-background` on its root element, its animation and
/// transitions paused), or that it is back.
pub fn background_script(on: bool) -> &'static str {
    if on {
        "(function(){var d=document.documentElement;d.setAttribute('data-background','1');if(!document.getElementById('rt-background-style')){var s=document.createElement('style');s.id='rt-background-style';s.textContent='html[data-background] *,html[data-background] *::before,html[data-background] *::after{animation-play-state:paused!important;transition:none!important}';(document.head||d).appendChild(s);}})();"
    } else {
        "(function(){document.documentElement.removeAttribute('data-background');var s=document.getElementById('rt-background-style');if(s)s.remove();})();"
    }
}
