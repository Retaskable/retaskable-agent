//! The routes under `/this-computer/window` (docs/specs/window-prefs.md section 3), as plain code over the prefs: the window
//! process's protocol handler calls [`handle_window_route`] before anything goes to the agent and does what the answer's
//! [`Effect`] says. Nothing here touches a window or a file.
#[cfg(test)]
mod tests;

use serde_json::{Value, json};

use crate::window_prefs::{Can, WindowPrefs};

/// The prefix of the routes.
pub const WINDOW_PREFIX: &str = "/this-computer/window";

/// What the window does after answering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Nothing,
    /// The prefs changed: apply them and save them.
    Apply,
    /// Bring the main window forward.
    Focus,
}

/// Whether `path` is one of the window's own: `/this-computer/window` or below it.
pub fn is_window_path(path: &str) -> bool {
    path.strip_prefix(WINDOW_PREFIX)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn error(status: u16, message: &str) -> (u16, Value, Effect) {
    (status, json!({ "error": message }), Effect::Nothing)
}

/// The answer to one request: status, JSON body, and what to do. `prefs` is changed only by an answer of 200 with
/// [`Effect::Apply`]; a bad body changes nothing. The query string is ignored.
pub fn handle_window_route(
    method: &str,
    path: &str,
    body: &[u8],
    prefs: &mut WindowPrefs,
    can: &Can,
) -> (u16, Value, Effect) {
    let path = path.split('?').next().unwrap_or("");
    let Some(route) = path.strip_prefix(WINDOW_PREFIX) else {
        return error(404, "Not found");
    };
    let parse = || serde_json::from_slice::<Value>(body).map_err(|_| "The body must be JSON.");
    match (route, method) {
        ("/prefs", "GET") => (200, prefs.answer(can), Effect::Nothing),
        ("/prefs", "PUT") => {
            match parse().and_then(|v| prefs.merged(&v).map_err(|_| "That is not a setting I can use.")) {
                Ok(next) => {
                    *prefs = next.limited(can);
                    (200, prefs.answer(can), Effect::Apply)
                }
                Err(message) => error(400, message),
            }
        }
        ("/companion", "POST") => {
            let show = parse().ok().and_then(|v| v.get("show").and_then(Value::as_bool));
            let Some(show) = show else {
                return error(400, "Say {\"show\": true} or {\"show\": false}.");
            };
            if show && !can.companion {
                return error(400, "This computer can't show the Companion.");
            }
            prefs.companion.on = show;
            (200, prefs.answer(can), Effect::Apply)
        }
        ("/focus", "POST") => (200, json!({ "ok": true }), Effect::Focus),
        ("/prefs" | "/companion" | "/focus", _) => error(405, "Method not allowed"),
        _ => error(404, "Not found"),
    }
}
