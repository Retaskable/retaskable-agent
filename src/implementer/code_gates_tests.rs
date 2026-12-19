use super::*;
use crate::test_support::{git, repo_with_origin, run as run_git};

fn distinct(tag: &str, n: usize, from: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            format!(
                "  total_{tag} += weigh({tag}Items[{}], \"{tag} step {}\");",
                from + i,
                from + i
            )
        })
        .collect()
}

fn fn_lines(name: &str, body: &[String]) -> Vec<String> {
    let mut out = vec![format!("export function {name}() {{")];
    out.extend(body.iter().cloned());
    out.push("}".to_string());
    out
}

fn text_of(lines: &[String]) -> String {
    format!("{}\n", lines.join("\n"))
}

fn write_lines(repo: &Path, file: &str, lines: &[String]) {
    let path = repo.join(file);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, text_of(lines)).unwrap();
}

fn commit_all(repo: &Path, msg: &str) {
    run_git(git(repo).args(["add", "-A"]));
    run_git(git(repo).args(["commit", "--quiet", "--allow-empty", "-m", msg]));
}

fn passes(dir: &Path, gates: CodeGates) -> bool {
    run(dir, "main", &gates).unwrap().is_none()
}

/// Every gate at 0, which turns the whole check off.
fn gates_off() -> CodeGates {
    CodeGates {
        max_file_lines: 0,
        dup_lines: 0,
        max_spec_chars: 0,
    }
}

/// A repo with `base` committed on `main` and pushed to `origin`, then `change` committed on
/// top locally (not pushed): the lane as a session leaves it. `None` in `change` deletes.
fn lane(root: &Path, base: &[(&str, Vec<String>)], change: &[(&str, Option<Vec<String>>)]) -> std::path::PathBuf {
    let repo = repo_with_origin(root);
    for (f, lines) in base {
        write_lines(&repo, f, lines);
    }
    commit_all(&repo, "base");
    run_git(git(&repo).args(["push", "--quiet", "origin", "main"]));
    for (f, lines) in change {
        match lines {
            Some(lines) => write_lines(&repo, f, lines),
            None => std::fs::remove_file(repo.join(f)).unwrap(),
        }
    }
    commit_all(&repo, "change");
    repo
}

#[test]
fn a_touched_source_file_over_the_limit_is_sent_back_with_where_it_could_split() {
    let big: Vec<String> = fn_lines("first", &distinct("a", 600, 0))
        .into_iter()
        .chain(fn_lines("second", &distinct("b", 600, 0)))
        .collect();
    let root = tempfile::tempdir().unwrap();
    let mut changed_big = big.clone();
    changed_big.push("// one more".to_string());
    let dir = lane(
        root.path(),
        &[
            ("src/big.ts", big),
            ("src/old.ts", distinct("c", 1200, 0)),
            ("docs/long.md", distinct("d", 1500, 0)),
        ],
        &[
            ("src/big.ts", Some(changed_big)),
            ("docs/long.md", Some(distinct("d", 1600, 0))),
        ],
    );
    let gates = CodeGates {
        max_file_lines: 1000,
        dup_lines: 0,
        max_spec_chars: 0,
    };
    let out = run(&dir, "main", &gates).unwrap().unwrap();
    assert!(out.message.contains("### Files over 1000 lines\n- `src/big.ts`: 1205 lines\n  - could split at line 603: `export function second() {`"));
    assert!(!out.message.contains("old.ts"));
    assert!(!out.message.contains("long.md"));
    assert!(!out.message.contains("Duplicated"));
    assert!(out.message.ends_with("Fix them, commit, and return the result again."));
    assert_eq!(out.note, "Code gates: 1 file over 1000 lines (src/big.ts)");

    // 0 turns it off, and every gate at 0 turns the check off entirely.
    assert!(passes(&dir, gates_off()));
    assert!(passes(
        &dir,
        CodeGates {
            max_file_lines: 2000,
            dup_lines: 0,
            max_spec_chars: 0
        }
    ));
}

#[test]
fn added_code_that_repeats_8_meaningful_lines_from_elsewhere_is_sent_back_with_both_ranges() {
    let shared = distinct("s", 10, 0);
    let root = tempfile::tempdir().unwrap();
    let mut copy = vec!["import { x } from './x';".to_string(), String::new()];
    copy.extend(fn_lines("copy", &shared));
    let dir = lane(
        root.path(),
        &[("src/a.ts", fn_lines("original", &shared))],
        &[("src/b.ts", Some(copy))],
    );
    let gates = CodeGates {
        max_file_lines: 1000,
        dup_lines: 8,
        max_spec_chars: 0,
    };
    let out = run(&dir, "main", &gates).unwrap().unwrap();
    // The ten copied lines are one range, not three overlapping windows.
    assert!(
        out.message
            .contains("### Duplicated code\n- `src/b.ts:4-13` repeats `src/a.ts:2-11`\n")
    );
    assert!(out.message.contains("Reuse the existing code instead of copying it"));
    assert_eq!(out.note, "Code gates: 1 copied block");
}

#[test]
fn seven_copied_lines_pass() {
    let root = tempfile::tempdir().unwrap();
    let dir = lane(
        root.path(),
        &[("src/a.ts", fn_lines("original", &distinct("s", 7, 0)))],
        &[("src/b.ts", Some(fn_lines("copy", &distinct("s", 7, 0))))],
    );
    assert!(run(&dir, "main", &CodeGates::default()).unwrap().is_none());
}

#[test]
fn code_moved_rather_than_copied_passes() {
    let root = tempfile::tempdir().unwrap();
    let dir = lane(
        root.path(),
        &[("src/a.ts", fn_lines("original", &distinct("s", 12, 0)))],
        &[
            ("src/a.ts", Some(vec!["export const a = 1;".to_string()])),
            ("src/b.ts", Some(fn_lines("moved", &distinct("s", 12, 0)))),
        ],
    );
    assert!(run(&dir, "main", &CodeGates::default()).unwrap().is_none());
}

#[test]
fn copies_in_tests_pass() {
    let root = tempfile::tempdir().unwrap();
    let dir = lane(
        root.path(),
        &[("src/a.test.ts", fn_lines("setup", &distinct("s", 12, 0)))],
        &[("src/b.test.ts", Some(fn_lines("setup", &distinct("s", 12, 0))))],
    );
    assert!(run(&dir, "main", &CodeGates::default()).unwrap().is_none());
}

#[test]
fn a_touched_spec_over_max_spec_chars_is_sent_back_with_the_headings_to_split_at() {
    let section = |n: usize| -> Vec<String> {
        let mut out = vec![format!("## {n}. Part {n}"), String::new()];
        out.extend(distinct(&format!("p{n}"), 40, 0));
        out
    };
    let mut big = vec![
        "# Big".to_string(),
        String::new(),
        "Status line.".to_string(),
        String::new(),
    ];
    for n in 1..=4 {
        big.extend(section(n));
    }
    let mut split_part = vec!["## 3. Part".to_string(), String::new()];
    for n in 1..=2 {
        split_part.push(format!("### 3.{n} Sub"));
        split_part.push(String::new());
        split_part.extend(distinct(&format!("s{n}"), 60, 0));
    }
    let root = tempfile::tempdir().unwrap();
    let dir = lane(
        root.path(),
        &[
            ("docs/specs/big.md", vec!["# Big".to_string()]),
            ("docs/specs/old.md", big.clone()),
        ],
        &[
            ("docs/specs/big.md", Some(big)),
            ("docs/specs/small.md", Some(vec!["# Small".to_string()])),
            ("docs/specs/split/03-part.md", Some(split_part)),
        ],
    );
    let gates = CodeGates {
        max_file_lines: 0,
        dup_lines: 0,
        max_spec_chars: 5000,
    };
    let out = run(&dir, "main", &gates).unwrap().unwrap();
    assert!(
        Regex::new(r"### Specs over 5000 characters\n- `docs/specs/big\.md`: \d+ characters\n  - could split at line \d+: `## \d\. Part \d`")
            .unwrap()
            .is_match(&out.message)
    );
    assert!(out.message.contains("- `docs/specs/split/03-part.md`: "));
    assert!(out.message.contains("could split at line 65: `### 3.2 Sub`"));
    assert!(out.message.contains("keep `<name>.md` as a short index"));
    assert!(!out.message.contains("old.md"));
    assert!(!out.message.contains("small.md"));
    assert!(
        Regex::new(
            r"^Code gates: 2 specs over 5000 characters \(docs/specs/big\.md, docs/specs/split/03-part\.md; split one"
        )
        .unwrap()
        .is_match(&out.note)
    );
    assert!(passes(&dir, gates_off()));
    assert!(passes(
        &dir,
        CodeGates {
            max_file_lines: 0,
            dup_lines: 0,
            max_spec_chars: 1_000_000
        }
    ));
}

#[test]
fn duplicates_ignores_noise_and_merges_a_block_repeated_twice() {
    let noise: Vec<String> = [
        "import a from 'a';",
        "import b from 'b';",
        "// a comment here",
        "}",
        "});",
        "",
        "  ]",
        "# heading",
        "/* block */",
        "* more",
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    let mut boiler = noise.clone();
    boiler.extend(noise);
    let added = |file: &str, n: u32| vec![(file.to_string(), (1..=n).collect::<BTreeSet<u32>>())];
    let files = vec![
        ("a.ts".to_string(), text_of(&boiler)),
        ("b.ts".to_string(), text_of(&boiler)),
    ];
    assert_eq!(duplicates(&files, &added("b.ts", 20), 8), Vec::new());

    let block = distinct("t", 8, 0);
    let mut twice = block.clone();
    twice.push("const gap = 1;".to_string());
    twice.extend(block);
    let files = vec![("n.ts".to_string(), text_of(&twice))];
    assert_eq!(
        duplicates(&files, &added("n.ts", 17), 8),
        vec![Copy {
            file: "n.ts".to_string(),
            from: 1,
            to: 8,
            other: OtherRange {
                file: "n.ts".to_string(),
                from: 10,
                to: 17
            },
        }]
    );
}

#[test]
fn added_lines_lists_each_files_added_line_numbers_a_deleted_file_isnt_there() {
    let diff = [
        "diff --git a/src/a.ts b/src/a.ts",
        "--- a/src/a.ts",
        "+++ b/src/a.ts",
        "@@ -3,0 +4,2 @@ x",
        "+one",
        "+two",
        "@@ -9 +11 @@",
        "-old",
        "+new",
        "@@ -20,2 +22,0 @@",
        "-gone",
        "-gone",
        "diff --git a/old.ts b/old.ts",
        "--- a/old.ts",
        "+++ /dev/null",
        "@@ -1,2 +0,0 @@",
        "diff --git a/my file.ts b/my file.ts",
        "+++ b/my file.ts",
        "@@ -0,0 +1 @@",
    ]
    .join("\n");
    let got: Vec<(String, Vec<u32>)> = added_lines(&diff)
        .into_iter()
        .map(|(f, s)| (f, s.into_iter().collect()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("src/a.ts".to_string(), vec![4, 5, 11]),
            ("my file.ts".to_string(), vec![1])
        ]
    );
}

#[test]
fn added_lines_unescapes_a_c_quoted_path_with_an_embedded_quote() {
    // git -c core.quotepath=false still quotes and backslash-escapes a path that itself
    // contains a quote or backslash; only non-ASCII text is left unquoted by that setting.
    let diff = [
        "diff --git \"a/foo\\\"bar.ts\" \"b/foo\\\"bar.ts\"",
        "--- \"a/foo\\\"bar.ts\"",
        "+++ \"b/foo\\\"bar.ts\"",
        "@@ -0,0 +1 @@",
        "+x",
    ]
    .join("\n");
    let got: Vec<String> = added_lines(&diff).into_iter().map(|(f, _)| f).collect();
    assert_eq!(got, vec!["foo\"bar.ts".to_string()]);
}

#[test]
fn added_lines_drops_the_tab_git_adds_after_a_path_with_a_space() {
    // git ends the `+++` line of a path containing a space with a tab: `+++ b/a b.rs<TAB>`.
    let diff = ["--- a/a b.rs\t", "+++ b/a b.rs\t", "@@ -1,0 +2 @@", "+x"].join("\n");
    let got: Vec<String> = added_lines(&diff).into_iter().map(|(f, _)| f).collect();
    assert_eq!(got, vec!["a b.rs".to_string()]);
}

#[test]
fn added_lines_does_not_read_an_added_line_starting_with_plus_plus_as_a_file_header() {
    // An added line `++ b/x` shows in the diff as `+++ b/x`.
    let diff = [
        "+++ b/a.rs",
        "@@ -0,0 +1,2 @@",
        "+one",
        "+++ b/x",
        "@@ -5 +9 @@",
        "-old",
        "+new",
    ]
    .join("\n");
    let got = added_lines(&diff);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, "a.rs");
    assert_eq!(got[0].1.iter().copied().collect::<Vec<_>>(), vec![1, 2, 9]);
}

#[test]
fn oversized_split_points_are_top_level_declarations_near_equal_parts_at_most_3_across_files() {
    let file = |name: &str, n: usize| {
        let text: String = (0..n)
            .map(|i| {
                if i % 100 == 0 {
                    format!("export function f{i}() {{")
                } else {
                    "  x();".to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        (name.to_string(), text)
    };
    let out = oversized(&[file("a.ts", 2000), file("b.ts", 1100), file("c.ts", 500)], 1000);
    let simplified: Vec<(String, usize, Vec<u32>)> = out
        .iter()
        .map(|b| (b.file.clone(), b.lines, b.splits.iter().map(|s| s.line).collect()))
        .collect();
    assert_eq!(
        simplified,
        vec![
            ("a.ts".to_string(), 2000, vec![701, 1301]),
            ("b.ts".to_string(), 1100, vec![501])
        ]
    );
    assert_eq!(oversized(&[file("a.ts", 9000)], 1000)[0].splits.len(), 3);
}

#[test]
fn is_source_and_is_test_tell_code_generated_vendored_code_and_tests_apart() {
    for f in ["src/a.ts", "app/x.tsx", "lib/m.rs", "pkg/a.go", "a.py", "s.sh"] {
        assert!(is_source(f), "{f}");
    }
    for f in [
        "README.md",
        "package.json",
        "Cargo.lock",
        "node_modules/x/a.js",
        "dist/a.js",
        "a.min.js",
        "types.d.ts",
        "api.generated.ts",
        "vendor/x.go",
    ] {
        assert!(!is_source(f), "{f}");
    }
    for f in [
        "src/a.test.ts",
        "src/a.spec.tsx",
        "test/x.ts",
        "pkg/a_test.go",
        "tests/test_x.py",
        "x/__tests__/y.js",
    ] {
        assert!(is_test(f), "{f}");
    }
    for f in ["src/attest.ts", "src/contest.ts", "latest/x.ts"] {
        assert!(!is_test(f), "{f}");
    }
}

#[test]
fn fences_nest_by_character_and_length() {
    let mut f = Fences::default();
    let lines = ["````md", "```", "## not a heading", "```", "````", "## real"];
    let seen: Vec<(bool, bool)> = lines.iter().map(|l| (f.is_fence(l), f.inside())).collect();
    assert_eq!(
        seen,
        [
            (true, true),
            (false, true),
            (false, true),
            (false, true),
            (true, false),
            (false, false)
        ]
    );
    let mut f = Fences::default();
    assert!(f.is_fence("~~~"));
    assert!(!f.is_fence("```"));
    assert!(f.inside());
    assert!(f.is_fence("~~~~\n"));
    assert!(!f.inside());
}

#[test]
fn a_heading_inside_a_longer_fence_is_not_a_split_point() {
    let mut text = vec![
        "# Big".to_string(),
        "````md".to_string(),
        "```".to_string(),
        "```".to_string(),
    ];
    text.push("## fake".to_string());
    text.push("````".to_string());
    text.extend(distinct("a", 40, 0));
    text.push("## real".to_string());
    text.extend(distinct("b", 40, 0));
    let big = oversized_specs(&[("docs/specs/x.md".to_string(), text.join("\n"))], 500);
    assert!(!big.is_empty());
    assert!(big[0].splits.iter().all(|s| s.at != "## fake"));
}

#[test]
fn is_spec_takes_a_spec_or_a_split_specs_section_file_but_not_other_markdown() {
    for f in [
        "docs/specs/agent.md",
        "specs/a.md",
        "docs/specs/agent/06.2-implementer.md",
        "docs/Specs/A.MD",
    ] {
        assert!(is_spec(f), "{f}");
    }
    for f in [
        "README.md",
        "docs/notes/agent.md",
        "docs/specs/a/b/c.md",
        "docs/specs/agent.txt",
        "myspecs/a.md",
        "vendor/specs/a.md",
        "node_modules/x/specs/a.md",
    ] {
        assert!(!is_spec(f), "{f}");
    }
}

#[test]
fn line_count_ignores_a_closing_newline_and_counts_crlf_as_one_break() {
    assert_eq!(line_count(""), 0);
    assert_eq!(line_count("a"), 1);
    assert_eq!(line_count("a\n"), 1);
    assert_eq!(line_count("a\nb"), 2);
    assert_eq!(line_count("a\r\nb\r\n"), 2);
    assert_eq!(line_count("\n"), 1);
    assert_eq!(line_count("a\n\nb\n"), 3);
}

#[test]
fn spec_chars_counts_characters_not_bytes_and_a_crlf_as_one() {
    assert_eq!(spec_chars(""), 0);
    assert_eq!(spec_chars("a\r\nb"), spec_chars("a\nb"));
    assert_eq!(spec_chars("a\r\nb"), 3);
    assert_eq!(spec_chars("é—✓"), 3);
}

#[test]
fn a_c_quoted_path_is_unescaped_for_each_escape_git_writes() {
    assert_eq!(unquote_git_path(r#""a\\b""#), "a\\b");
    assert_eq!(unquote_git_path(r#""a\"b""#), "a\"b");
    assert_eq!(unquote_git_path(r#""\n\t\r\a\b\f\v""#), "\n\t\r\u{7}\u{8}\u{c}\u{b}");
    // Octal escapes are bytes: the two bytes of `é` come back as one character.
    assert_eq!(unquote_git_path(r#""caf\303\251.rs""#), "café.rs");
    assert_eq!(unquote_git_path(r#""\001""#), "\u{1}");
    // An unknown or short escape is left as written, and so is a trailing backslash.
    assert_eq!(unquote_git_path(r#""a\q""#), "a\\q");
    assert_eq!(unquote_git_path(r#""a\12""#), "a\\12");
    assert_eq!(unquote_git_path(r#""a\""#), "a\\");
}

#[test]
fn a_path_that_isnt_valid_utf8_once_unescaped_is_kept_lossily() {
    assert_eq!(unquote_git_path(r#""a\377b""#), "a\u{FFFD}b");
}

fn anchor(line: u32, pos: u32) -> (u32, String, u32) {
    (line, format!("fn at_{line}"), pos)
}

#[test]
fn nearest_picks_the_anchor_closest_to_each_equal_cut_in_line_order() {
    let anchors = [anchor(2, 10), anchor(40, 40), anchor(55, 55), anchor(90, 90)];
    let got = nearest(&anchors, 100, 3, 5);
    let lines: Vec<u32> = got.iter().map(|s| s.line).collect();
    // Cuts at 33.3 and 66.6: 40 is nearest the first, 55 the second.
    assert_eq!(lines, vec![40, 55]);
    assert_eq!(got[0].at, "fn at_40");
}

#[test]
fn nearest_skips_line_one_never_repeats_a_line_and_stops_at_the_maximum() {
    // Only line 1 and one other anchor: the first cut takes it, the second has nothing left.
    let got = nearest(&[anchor(1, 0), anchor(30, 30)], 100, 4, 5);
    assert_eq!(got.iter().map(|s| s.line).collect::<Vec<_>>(), vec![30]);
    let many = [anchor(25, 25), anchor(50, 50), anchor(75, 75)];
    assert_eq!(nearest(&many, 100, 4, 2).len(), 2);
    assert!(nearest(&many, 100, 4, 0).is_empty());
    assert!(nearest(&[], 100, 4, 5).is_empty());
}

#[test]
fn meaningful_leaves_out_blank_lines_braces_comments_and_imports_and_keeps_line_numbers() {
    let text = [
        "import { a } from \"b\";",
        "// a comment line",
        "",
        "}",
        "  let   total  =  1;  ",
        "use std::fmt;",
        "export * from \"./x\";",
        "# note",
        "ab",
        "    return total;",
    ]
    .join("\r\n");
    let got: Vec<(u32, String)> = meaningful(&text).into_iter().map(|m| (m.line, m.key)).collect();
    assert_eq!(
        got,
        vec![(5, "let total = 1;".to_string()), (10, "return total;".to_string())]
    );
}

#[test]
fn meaningful_counts_only_ascii_word_characters() {
    assert!(meaningful("éé€€é").is_empty());
    assert_eq!(meaningful("é_a_é").len(), 1);
}

fn big_file(file: &str, lines: usize) -> BigFile {
    BigFile {
        file: file.to_string(),
        lines,
        splits: Vec::new(),
    }
}

fn copy_at(from: u32) -> Copy {
    Copy {
        file: "src/a.rs".to_string(),
        from,
        to: from + 7,
        other: OtherRange {
            file: "src/b.rs".to_string(),
            from,
            to: from + 7,
        },
    }
}

fn found(big: Vec<BigFile>, copies: Vec<Copy>, big_specs: Vec<BigSpec>) -> Found {
    Found {
        big,
        copies,
        big_specs,
        limit: 1000,
        spec_limit: 40000,
    }
}

#[test]
fn the_note_joins_every_kind_of_problem_and_pluralises() {
    let f = found(
        vec![big_file("a.rs", 1500), big_file("b.rs", 1200)],
        vec![copy_at(1), copy_at(20)],
        vec![BigSpec {
            file: "docs/specs/x.md".to_string(),
            chars: 50000,
            splits: Vec::new(),
        }],
    );
    assert_eq!(
        gate_note(&f),
        "Code gates: 2 files over 1000 lines (a.rs, b.rs), 2 copied blocks and 1 spec over 40000 characters \
(docs/specs/x.md; split one that's over into a section folder with an index)"
    );
    assert_eq!(
        gate_note(&found(Vec::new(), vec![copy_at(1), copy_at(20)], Vec::new())),
        "Code gates: 2 copied blocks"
    );
}

#[test]
fn the_message_lists_at_most_five_copies_and_counts_the_rest() {
    let copies: Vec<Copy> = (0..8).map(|i| copy_at(i * 100 + 1)).collect();
    let msg = gate_message(&found(Vec::new(), copies, Vec::new()));
    assert_eq!(msg.matches("repeats").count(), MAX_COPIES);
    assert!(msg.contains("- `src/a.rs:1-8` repeats `src/b.rs:1-8`"));
    assert!(msg.contains("\n- and 3 more\n"));
    assert!(!msg.contains("src/a.rs:601-608"));
    assert!(!msg.contains("### Files over"));
    assert!(!msg.contains("### Specs over"));

    let exactly = gate_message(&found(
        Vec::new(),
        (0..5).map(|i| copy_at(i * 100 + 1)).collect(),
        Vec::new(),
    ));
    assert!(!exactly.contains("more"));
}

#[test]
fn the_message_has_a_section_per_problem_in_order_and_ends_asking_for_a_fix() {
    let mut big = big_file("src/big.rs", 1500);
    big.splits.push(Split {
        line: 700,
        at: "fn second() {".to_string(),
    });
    let msg = gate_message(&found(
        vec![big],
        vec![copy_at(1)],
        vec![BigSpec {
            file: "docs/specs/x.md".to_string(),
            chars: 50000,
            splits: vec![Split {
                line: 90,
                at: "## 2 Two".to_string(),
            }],
        }],
    ));
    let at = |s: &str| msg.find(s).unwrap_or_else(|| panic!("missing {s}"));
    assert!(at("### Files over 1000 lines") < at("### Duplicated code"));
    assert!(at("### Duplicated code") < at("### Specs over 40000 characters"));
    assert!(msg.contains("- `src/big.rs`: 1500 lines\n  - could split at line 700: `fn second() {`"));
    assert!(msg.contains("each 1000 lines or fewer"));
    assert!(msg.contains("- `docs/specs/x.md`: 50000 characters\n  - could split at line 90: `## 2 Two`"));
    assert!(msg.contains("A section file still over 40000 characters"));
    assert!(msg.ends_with("\nFix them, commit, and return the result again."));
}
