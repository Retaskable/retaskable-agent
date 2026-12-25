//! The structured result any schema-checked engine (Cursor, pi) reads from its final message,
//! following `jsonResult.ts`'s `extractJson` and `check.ts`'s `checkSchema` in Retaskable.com (the
//! ground truth this is porting) — real shared files there, used by both engines, so they stay
//! shared here too rather than copied into each engine's own module.
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

/// An event's `type`, or "" when it has none: every engine's stream tags its lines this way.
pub(super) fn event_type(event: &Value) -> &str {
    event.get("type").and_then(Value::as_str).unwrap_or("")
}

static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)```json\s*(.*?)```").unwrap());

/// The last ` ```json ` block, or the last top-level `{…}` that parses. `None` when there's
/// neither (`extractJson`).
pub(super) fn extract_json(text: &str) -> Option<Value> {
    let fences: Vec<&str> = FENCE.captures_iter(text).map(|c| c.get(1).unwrap().as_str()).collect();
    for fence in fences.iter().rev() {
        if let Ok(v) = serde_json::from_str(fence) {
            return Some(v);
        }
    }
    let objects = top_level_objects(text);
    for object in objects.iter().rev() {
        if let Ok(v) = serde_json::from_str(object) {
            return Some(v);
        }
    }
    None
}

/// [`extract_json`]'s object and the text around it, with the fenced block (or the object) taken out: how a reply that ends
/// with its result reads as prose plus that result. `None` when the text holds no JSON object.
pub(crate) fn split_json(text: &str) -> Option<(Value, String)> {
    let fences: Vec<regex::Captures> = FENCE.captures_iter(text).collect();
    for c in fences.iter().rev() {
        if let Ok(v @ Value::Object(_)) = serde_json::from_str(c.get(1)?.as_str()) {
            let whole = c.get(0)?;
            return Some((v, format!("{}{}", &text[..whole.start()], &text[whole.end()..])));
        }
    }
    for object in top_level_objects(text).iter().rev() {
        if let (Ok(v @ Value::Object(_)), Some(at)) = (serde_json::from_str(object), text.rfind(object.as_str())) {
            return Some((v, format!("{}{}", &text[..at], &text[at + object.len()..])));
        }
    }
    None
}

/// Balanced `{…}` spans that start outside any other object (`topLevelObjects`).
fn top_level_objects(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0u32;
    let mut start = None;
    let mut quote = false;
    let mut escape = false;
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if quote {
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                quote = false;
            }
            continue;
        }
        if c == '"' {
            quote = true;
        } else if c == '{' {
            if depth == 0 {
                start = Some(i);
            }
            depth += 1;
        } else if c == '}' && depth > 0 {
            depth -= 1;
            if depth == 0
                && let Some(s) = start
            {
                out.push(chars[s..=i].iter().collect());
            }
        }
    }
    out
}

/// The closing instructions an engine with no native `--json-schema` flag (codex, pi, cursor)
/// appends to its prompt: end the final message with exactly one fenced ```json block holding
/// the result, matching `schema`.
pub(super) fn fenced_json_instructions(schema: &Value) -> String {
    format!(
        "When you've finished, end your final message with exactly one fenced ```json block holding your result, \
         matching this schema. Nothing after it.\n\n{schema}",
    )
}

/// Whether `text` holds a fenced ```json block (not just some `{…}`, which a tool call's own JSON can be).
pub(super) fn has_fenced_json(text: &str) -> bool {
    FENCE.is_match(text)
}

/// The result of a session whose structured result is its final message's own fenced block (section 5): `ok`
/// with the block when it matches `schema`, else `invalid_result` naming the schema miss, or, with no block at
/// all, `failure` (why the engine stopped) when it has one, else "No structured output returned".
pub(super) fn final_text_result(
    schema: &Value,
    text: &str,
    failure: Option<String>,
    session_id: &str,
) -> super::engine::SessionResult {
    let structured = extract_json(text);
    let errors = structured
        .as_ref()
        .map(|v| check_schema(schema, v, ""))
        .unwrap_or_default();
    let ok = structured.is_some() && errors.is_empty();
    let error = if !errors.is_empty() {
        Some(errors.join("; "))
    } else if structured.is_none() {
        Some(failure.unwrap_or_else(|| "No structured output returned".to_string()))
    } else {
        None
    };
    super::engine::SessionResult {
        ok,
        subtype: if ok { "ok" } else { "invalid_result" }.to_string(),
        structured: if ok { structured } else { None },
        error,
        cost_usd: None,
        session_id: session_id.to_string(),
        limit_hit: false,
        signed_out: false,
        context_tokens: None,
        usage: None,
        tokens: None,
    }
}

/// Short lines, like "`status`: must be one of pr_opened, needs_clarification, failed"
/// (`checkSchema`): only the keywords a `--json-schema` result schema uses.
pub(super) fn check_schema(schema: &Value, value: &Value, at: &str) -> Vec<String> {
    if !schema.is_object() {
        return Vec::new();
    }
    let where_at = if at.is_empty() { "result" } else { at };
    if let Some(enum_values) = schema.get("enum").and_then(Value::as_array)
        && !enum_values.contains(value)
    {
        let names: Vec<String> = enum_values.iter().map(display_value).collect();
        return vec![format!("{where_at}: must be one of {}", names.join(", "))];
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("object") => {
            let Some(obj) = value.as_object() else {
                return vec![format!("{where_at}: must be an object")];
            };
            let mut errors = Vec::new();
            if let Some(required) = schema.get("required").and_then(Value::as_array) {
                for key in required.iter().filter_map(Value::as_str) {
                    if !obj.contains_key(key) {
                        let key_at = if at.is_empty() {
                            key.to_string()
                        } else {
                            format!("{at}.{key}")
                        };
                        errors.push(format!("{key_at}: is required"));
                    }
                }
            }
            let no_props = json!({});
            let props = schema.get("properties").unwrap_or(&no_props);
            for (key, child) in obj {
                let child_at = if at.is_empty() {
                    key.clone()
                } else {
                    format!("{at}.{key}")
                };
                if let Some(child_schema) = props.get(key) {
                    errors.extend(check_schema(child_schema, child, &child_at));
                } else if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
                    errors.push(format!("{child_at}: is not allowed"));
                }
            }
            errors
        }
        Some("array") => {
            let Some(items) = value.as_array() else {
                return vec![format!("{where_at}: must be an array")];
            };
            match schema.get("items") {
                Some(item_schema) => items
                    .iter()
                    .enumerate()
                    .flat_map(|(i, item)| check_schema(item_schema, item, &format!("{where_at}[{i}]")))
                    .collect(),
                None => Vec::new(),
            }
        }
        Some("string") if !value.is_string() => vec![format!("{where_at}: must be a string")],
        Some("number") if !value.is_number() => vec![format!("{where_at}: must be a number")],
        Some("boolean") if !value.is_boolean() => vec![format!("{where_at}: must be a boolean")],
        _ => Vec::new(),
    }
}

fn display_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // extract_json

    #[test]
    fn extract_json_takes_the_last_fenced_block_then_the_last_top_level_object_then_none() {
        assert_eq!(
            extract_json("notes\n```json\n{\"ok\":false}\n```\nthen\n```json\n{\"ok\":true}\n```\nthanks"),
            Some(json!({"ok": true}))
        );
        assert_eq!(
            extract_json("no fence, just {\"ok\":true} at the end"),
            Some(json!({"ok": true}))
        );
        assert_eq!(extract_json("nothing here"), None);
    }

    #[test]
    fn split_json_takes_the_result_out_of_the_text_around_it() {
        assert_eq!(
            split_json("Done.\n```json\n{\"summary\":\"s\"}\n```\n"),
            Some((json!({"summary": "s"}), "Done.\n\n".to_string()))
        );
        assert_eq!(
            split_json("so {\"a\":1} and {\"b\":2} end"),
            Some((json!({"b": 2}), "so {\"a\":1} and  end".to_string()))
        );
        assert_eq!(split_json("```json\n[1]\n```"), None, "only an object is a result");
        assert_eq!(split_json("nothing"), None);
    }

    // check_schema

    #[test]
    fn check_schema_names_an_enum_miss_and_a_required_miss() {
        let schema = json!({
            "type": "object",
            "properties": {"status": {"enum": ["pr_opened", "failed"]}},
            "required": ["status"],
        });
        assert_eq!(
            check_schema(&schema, &json!({"status": "pr_opened"}), ""),
            Vec::<String>::new()
        );
        assert_eq!(
            check_schema(&schema, &json!({"status": "nope"}), ""),
            vec!["status: must be one of pr_opened, failed".to_string()]
        );
        assert_eq!(
            check_schema(&schema, &json!({}), ""),
            vec!["status: is required".to_string()]
        );
    }

    #[test]
    fn check_schema_names_a_type_mismatch_and_disallows_extras_when_asked() {
        let schema = json!({
            "type": "object",
            "properties": {"ok": {"type": "boolean"}},
            "required": ["ok"],
            "additionalProperties": false,
        });
        let errors = check_schema(&schema, &json!({"ok": "yes"}), "");
        assert!(errors[0].contains("ok: must be a boolean"), "{errors:?}");
        let errors = check_schema(&schema, &json!({"ok": true, "extra": 1}), "");
        assert!(errors.contains(&"extra: is not allowed".to_string()));
    }

    #[test]
    fn check_schema_names_a_non_array_against_an_array_schema() {
        let schema = json!({"type": "array", "items": {"type": "string"}});
        assert_eq!(
            check_schema(&schema, &json!("not an array"), "steps"),
            vec!["steps: must be an array".to_string()]
        );
    }

    #[test]
    fn check_schema_checks_each_array_item_against_its_items_schema() {
        let schema = json!({"type": "array", "items": {"type": "string"}});
        assert_eq!(check_schema(&schema, &json!(["a", "b"]), "steps"), Vec::<String>::new());
        assert_eq!(
            check_schema(&schema, &json!(["a", 2]), "steps"),
            vec!["steps[1]: must be a string".to_string()]
        );
    }

    #[test]
    fn check_schema_allows_any_item_when_an_array_schema_has_no_items() {
        let schema = json!({"type": "array"});
        assert_eq!(
            check_schema(&schema, &json!([1, "two", true]), "steps"),
            Vec::<String>::new()
        );
    }

    // extract_json: braces inside strings and invalid fences

    #[test]
    fn extract_json_ignores_braces_inside_strings_and_skips_a_fence_that_does_not_parse() {
        assert_eq!(
            extract_json(r#"say {"text":"a } and { b \" }","n":1} done"#),
            Some(json!({"text": "a } and { b \" }", "n": 1}))
        );
        assert_eq!(
            extract_json("```json\n{\"ok\":false}\n```\n```json\nnot json\n```"),
            Some(json!({"ok": false})),
            "falls back to an earlier fence that parses"
        );
        assert_eq!(extract_json("unbalanced {\"a\":1"), None);
    }

    #[test]
    fn has_fenced_json_wants_a_fence_not_just_an_object() {
        assert!(has_fenced_json("x\n```JSON\n{}\n```"));
        assert!(!has_fenced_json("{\"tool\":1}"));
        assert!(!has_fenced_json("```json\nnever closed"));
    }

    #[test]
    fn event_type_is_empty_when_missing_or_not_a_string() {
        assert_eq!(event_type(&json!({"type": "result"})), "result");
        assert_eq!(event_type(&json!({})), "");
        assert_eq!(event_type(&json!({"type": 3})), "");
    }

    // check_schema: nesting and scalars

    #[test]
    fn check_schema_names_nested_paths_and_number_mismatches() {
        let schema = json!({
            "type": "object",
            "properties": {
                "playtest": {
                    "type": "object",
                    "properties": {"steps": {"type": "array", "items": {"type": "string"}}, "n": {"type": "number"}},
                    "required": ["steps"],
                },
            },
        });
        assert_eq!(
            check_schema(&schema, &json!({"playtest": {}}), ""),
            vec!["playtest.steps: is required".to_string()]
        );
        let errors = check_schema(&schema, &json!({"playtest": {"steps": [1], "n": "x"}}), "");
        assert!(
            errors.contains(&"playtest.steps[0]: must be a string".to_string()),
            "{errors:?}"
        );
        assert!(
            errors.contains(&"playtest.n: must be a number".to_string()),
            "{errors:?}"
        );
        assert_eq!(errors.len(), 2);
        assert_eq!(
            check_schema(&schema, &json!([]), ""),
            vec!["result: must be an object".to_string()]
        );
        assert_eq!(
            check_schema(&json!("not a schema"), &json!(1), ""),
            Vec::<String>::new()
        );
    }

    // final_text_result

    fn result_schema() -> Value {
        json!({"type": "object", "properties": {"status": {"type": "string"}}, "required": ["status"]})
    }

    #[test]
    fn final_text_result_is_ok_with_a_matching_block() {
        let r = final_text_result(&result_schema(), "done\n```json\n{\"status\":\"x\"}\n```", None, "s1");
        assert!(r.ok);
        assert_eq!(r.subtype, "ok");
        assert_eq!(r.structured, Some(json!({"status": "x"})));
        assert_eq!(r.error, None);
        assert_eq!(r.session_id, "s1");
    }

    #[test]
    fn final_text_result_names_the_schema_miss_and_drops_the_value() {
        let r = final_text_result(
            &result_schema(),
            "```json\n{\"other\":1}\n```",
            Some("ignored".into()),
            "s",
        );
        assert!(!r.ok);
        assert_eq!(r.subtype, "invalid_result");
        assert_eq!(r.structured, None);
        assert_eq!(r.error.as_deref(), Some("status: is required"));
    }

    #[test]
    fn final_text_result_with_no_block_says_why_the_engine_stopped_or_a_default() {
        let r = final_text_result(&result_schema(), "just prose", Some("out of tokens".into()), "s");
        assert!(!r.ok);
        assert_eq!(r.subtype, "invalid_result");
        assert_eq!(r.error.as_deref(), Some("out of tokens"));
        let r = final_text_result(&result_schema(), "just prose", None, "s");
        assert_eq!(r.error.as_deref(), Some("No structured output returned"));
    }
}
