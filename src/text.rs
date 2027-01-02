//! Small text helpers shared across the codebase, following `shared/text.ts` in Retaskable.com.
//! Previously duplicated verbatim across `summarize.rs`, `claude.rs`, `pi.rs`, `cursor::result`
//! and `release_notes::group`.

/// `s`, cut to at most `n` chars, with a trailing `…` when it was longer (`clip`).
pub fn clip(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        return s.to_string();
    }
    if n == 0 {
        return String::new();
    }
    let mut out: String = chars[..n - 1].iter().collect();
    out.push('…');
    out
}

/// The first (up to) `max` characters of `s`, with no ellipsis (see [`clip`] for one).
pub fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// The first characters of `s` that fit in `max` UTF-16 units, as the store counts a text (JavaScript's `length`): an
/// emoji is two units, and one the limit falls inside is dropped.
pub fn truncate_utf16(s: &str, max: usize) -> String {
    let mut used = 0;
    s.chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= max
        })
        .collect()
}

/// The last characters of `s` that fit in `max` UTF-16 units, counted as [`truncate_utf16`] does: one the limit falls
/// inside is dropped.
pub fn tail_utf16(s: &str, max: usize) -> String {
    let mut used = 0;
    let mut kept: Vec<char> = s
        .chars()
        .rev()
        .take_while(|c| {
            used += c.len_utf16();
            used <= max
        })
        .collect();
    kept.reverse();
    kept.into_iter().collect()
}

/// The last (up to) `max_chars` characters of `s`, on a char boundary (`tail`).
pub fn tail(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else {
        chars[chars.len() - max_chars..].iter().collect()
    }
}

/// `s` with runs of whitespace (including newlines) collapsed to single spaces, then [`clip`]ped
/// to at most `n` chars. Every engine's reader uses this to fit a tool call's argument onto one
/// transcript line.
pub fn collapse_and_clip(s: &str, n: usize) -> String {
    clip(&squish(s), n)
}

/// `s` with leading and trailing whitespace dropped and every inner run of whitespace (including
/// newlines) replaced by a single space.
pub fn squish(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `s` with every run of whitespace (including newlines) replaced by a single space.
pub fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_was_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !last_was_space {
                out.push(' ');
            }
            last_was_space = true;
        } else {
            out.push(c);
            last_was_space = false;
        }
    }
    out
}

/// The string in a JSON value, or an empty one when it's missing or isn't a string.
pub fn str_or_empty(v: Option<&serde_json::Value>) -> String {
    v.and_then(serde_json::Value::as_str).unwrap_or("").to_string()
}

/// Whether `s` is empty or only whitespace.
pub fn is_blank(s: &str) -> bool {
    s.trim().is_empty()
}

/// `s` trimmed, or `None` when nothing but whitespace is left.
pub fn non_blank(s: &str) -> Option<&str> {
    Some(s.trim()).filter(|t| !is_blank(t))
}

/// The first line of `s` with anything in it, trimmed; `None` when `s` is blank.
pub fn first_line(s: &str) -> Option<&str> {
    s.lines().map(str::trim).find(|l| !l.is_empty())
}

/// The last line of `s` with anything in it, trimmed; `None` when `s` is blank.
pub fn last_line(s: &str) -> Option<&str> {
    s.lines().rev().map(str::trim).find(|l| !l.is_empty())
}

/// `s` trimmed, then without any trailing `/`: a URL ready to have a path appended.
pub fn trim_url(s: &str) -> &str {
    s.trim().trim_end_matches('/')
}

/// `s` with its first character upper-cased.
pub fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Now, as ISO 8601 (UTC).
pub fn now_iso8601() -> String {
    iso8601_in(std::time::Duration::ZERO)
}

/// `after` from now, as ISO 8601 (UTC).
pub fn iso8601_in(after: std::time::Duration) -> String {
    (time::OffsetDateTime::now_utc() + after)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// `before` ago, as ISO 8601 (UTC).
pub fn iso8601_ago(before: std::time::Duration) -> String {
    (time::OffsetDateTime::now_utc() - before)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// `text` without ANSI escape sequences: CSI (`ESC [ ... final`) and OSC (`ESC ] ... BEL` or `ESC ] ... ESC \`, as in a
/// terminal hyperlink).
pub fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&']') {
            chars.next();
            while let Some(n) = chars.next() {
                if n == '\x07' {
                    break;
                }
                if n == '\x1b' && chars.peek() == Some(&'\\') {
                    chars.next();
                    break;
                }
            }
        } else if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            while let Some(&n) = chars.peek() {
                chars.next();
                if ('\x40'..='\x7e').contains(&n) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_ends_a_sequence_at_any_final_byte_not_only_a_letter() {
        assert_eq!(plain("a\x1b[31mred\x1b[0m b"), "ared b");
        assert_eq!(plain("a\x1b[3~b c"), "ab c");
        assert_eq!(plain("a\x1b[2@b c"), "ab c");
        assert_eq!(plain("a\x1b[1`b c"), "ab c");
    }

    #[test]
    fn plain_strips_an_osc_sequence_ended_by_bel_or_st() {
        assert_eq!(plain("a\x1b]0;title\x07b"), "ab");
        assert_eq!(
            plain("\x1b]8;;https://claude.ai/x\x1b\\open\x1b]8;;\x1b\\ now"),
            "open now"
        );
    }

    #[test]
    fn truncate_utf16_counts_an_emoji_as_two_units_and_drops_one_the_limit_splits() {
        assert_eq!(truncate_utf16("hello", 10), "hello");
        assert_eq!(truncate_utf16("a😀b", 3), "a😀");
        assert_eq!(truncate_utf16("a😀b", 2), "a");
    }

    #[test]
    fn trim_url_drops_whitespace_and_trailing_slashes() {
        assert_eq!(trim_url(" https://a.b// \n"), "https://a.b");
        assert_eq!(trim_url("https://a.b/c"), "https://a.b/c");
    }

    #[test]
    fn non_blank_trims_and_drops_whitespace_only_text() {
        assert_eq!(non_blank("  hi \n"), Some("hi"));
        assert_eq!(non_blank(" \t\n"), None);
        assert_eq!(non_blank(""), None);
    }

    #[test]
    fn clip_passes_short_text_through_and_truncates_with_an_ellipsis_otherwise() {
        assert_eq!(clip("hello", 10), "hello");
        assert_eq!(clip("hello world", 5), "hell…");
    }

    #[test]
    fn collapse_whitespace_squeezes_runs_to_one_space() {
        assert_eq!(collapse_whitespace("a \n\t b  c"), "a b c");
    }

    #[test]
    fn capitalize_upper_cases_only_the_first_char() {
        assert_eq!(capitalize("élan vital"), "Élan vital");
        assert_eq!(capitalize(""), "");
    }

    #[test]
    fn tail_utf16_counts_an_emoji_as_two_units_and_drops_one_the_limit_splits() {
        assert_eq!(tail_utf16("abc", 5), "abc");
        assert_eq!(tail_utf16("abcdef", 3), "def");
        assert_eq!(tail_utf16("a😀b", 3), "😀b");
        assert_eq!(tail_utf16("a😀b", 2), "b");
        assert_eq!(tail_utf16("\u{FFFD}ab", 3), "\u{FFFD}ab");
    }

    #[test]
    fn truncate_keeps_the_first_chars_without_an_ellipsis() {
        assert_eq!(truncate("héllo", 3), "hél");
        assert_eq!(truncate("hi", 5), "hi");
    }

    #[test]
    fn first_line_skips_blank_lines_and_trims() {
        assert_eq!(first_line("\n  \n  boom \nmore"), Some("boom"));
        assert_eq!(first_line(" \n\t"), None);
    }

    #[test]
    fn last_line_skips_trailing_blank_lines_and_trims() {
        assert_eq!(last_line("more\n  boom \n\n  \n"), Some("boom"));
        assert_eq!(last_line(" \n\t"), None);
    }

    #[test]
    fn first_and_last_line_agree_on_a_single_line() {
        assert_eq!(first_line("  Just a test \n"), Some("Just a test"));
        assert_eq!(last_line("  Just a test \n"), Some("Just a test"));
    }

    #[test]
    fn clip_to_nothing_is_empty_not_an_ellipsis() {
        assert_eq!(clip("hello", 0), "");
        assert_eq!(clip("", 0), "");
        assert_eq!(clip("hello", 1), "…");
    }

    #[test]
    fn tail_keeps_only_the_last_n_characters() {
        assert_eq!(tail("hello world", 5), "world");
        assert_eq!(tail("hi", 10), "hi");
    }

    #[test]
    fn squish_trims_and_collapses_whitespace_runs() {
        assert_eq!(squish("  a \n\t b  c "), "a b c");
        assert_eq!(squish(" \n "), "");
    }

    #[test]
    fn collapse_and_clip_joins_whitespace_runs_before_clipping() {
        assert_eq!(collapse_and_clip("hello\n  world", 20), "hello world");
        assert_eq!(collapse_and_clip("hello   world", 7), "hello …");
    }

    #[test]
    fn str_or_empty_is_the_string_or_nothing() {
        let v = serde_json::json!({"a": "hi", "n": 3});
        assert_eq!(str_or_empty(v.get("a")), "hi");
        assert_eq!(str_or_empty(v.get("n")), "");
        assert_eq!(str_or_empty(v.get("missing")), "");
    }

    #[test]
    fn is_blank_is_true_for_empty_and_whitespace_only_text_of_any_kind() {
        assert!(is_blank(""));
        assert!(is_blank(" \t\r\n"));
        assert!(is_blank("\u{a0}\u{2003}"));
        assert!(!is_blank(" a "));
    }

    #[test]
    fn iso8601_in_and_ago_move_the_clock_the_right_way_and_read_back_as_utc() {
        use std::time::Duration;
        use time::{format_description::well_known::Rfc3339, OffsetDateTime};
        let parse = |s: String| {
            assert!(s.ends_with('Z'), "{s} is UTC");
            OffsetDateTime::parse(&s, &Rfc3339).unwrap()
        };
        let hour = Duration::from_secs(3600);
        let before = OffsetDateTime::now_utc();
        let now = parse(now_iso8601());
        let later = parse(iso8601_in(hour));
        let earlier = parse(iso8601_ago(hour));
        let after = OffsetDateTime::now_utc();
        // Whole seconds only is not promised; allow the sub-second slack of the calls themselves.
        let slack = time::Duration::seconds(5);
        assert!(now >= before - slack && now <= after + slack);
        assert!((later - now - time::Duration::hours(1)).abs() < slack);
        assert!((now - earlier - time::Duration::hours(1)).abs() < slack);
    }

    #[test]
    fn plain_strips_color_and_cursor_sequences_and_keeps_the_text() {
        assert_eq!(plain("\x1b[31mred\x1b[0m and \x1b[1;32mgreen\x1b[0m"), "red and green");
        assert_eq!(plain("\x1b[2K\x1b[1Gdone"), "done");
        assert_eq!(plain("no escapes, é 😀\n"), "no escapes, é 😀\n");
        assert_eq!(plain(""), "");
    }

    #[test]
    fn plain_leaves_an_escape_not_followed_by_a_bracket_alone() {
        assert_eq!(plain("a\x1bb"), "a\x1bb");
        assert_eq!(plain("tail\x1b"), "tail\x1b");
    }

    #[test]
    fn plain_drops_an_unterminated_sequence_to_the_end() {
        assert_eq!(plain("ok\x1b[31;1"), "ok");
    }

    #[test]
    fn plain_drops_an_unterminated_osc_to_the_end() {
        assert_eq!(plain("ok\x1b]0;title"), "ok");
        assert_eq!(plain("ok\x1b]8;;https://x"), "ok");
    }

    #[test]
    fn plain_keeps_intermediate_bytes_inside_a_csi_sequence() {
        // Space (0x20) is an intermediate byte, not a final one: the sequence runs on to `q`.
        assert_eq!(plain("a\x1b[1;2 q b"), "a b");
        assert_eq!(plain("a\x1b[?25l b"), "a b");
    }

    #[test]
    fn plain_keeps_text_between_two_sequences_and_a_stray_bel() {
        assert_eq!(plain("\x1b[31mred\x1b[0m\x07plain"), "red\x07plain");
    }
}
