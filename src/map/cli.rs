//! `retaskable map [--json] [--svg <file>] [--repo <dir>]` (docs/specs/app-map.md section 1): the same builder by hand, so the
//! map is part of a repository's own development flow. Reads the checkout, never writes to it, never calls the model.
use std::path::PathBuf;

use super::{BuildOptions, Snapshot};

const USAGE: &str = "Usage: retaskable map [--json] [--svg <file>] [--repo <dir>]";

struct Args {
    json: bool,
    svg: Option<PathBuf>,
    repo: PathBuf,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut out = Args {
        json: false,
        svg: None,
        repo: PathBuf::from("."),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => out.json = true,
            "--svg" => out.svg = Some(it.next().ok_or("--svg needs a file")?.into()),
            "--repo" => out.repo = it.next().ok_or("--repo needs a folder")?.into(),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(out)
}

/// The snapshot as a readable table: parts by size, then the arrows.
pub fn table(snap: &Snapshot) -> String {
    let mut parts: Vec<_> = snap.parts.iter().collect();
    parts.sort_by(|a, b| b.lines.cmp(&a.lines).then(a.id.cmp(&b.id)));
    let mut s = format!(
        "{} parts, {} lines, {} files, {} libraries (commit {})\n\n",
        snap.parts.len(),
        snap.totals.lines,
        snap.totals.files,
        snap.totals.deps,
        snap.commit.get(..8).unwrap_or(&snap.commit)
    );
    s.push_str(&format!(
        "{:<28} {:>8} {:>6} {:>5} {:>8} {:>7}  {}\n",
        "part", "lines", "files", "libs", "tests", "unused", "folders"
    ));
    for p in parts {
        s.push_str(&format!(
            "{:<28} {:>8} {:>6} {:>5} {:>8} {:>7}  {}\n",
            p.id,
            p.lines,
            p.files,
            p.deps,
            p.test_lines,
            p.unused.len(),
            p.paths.join(", ")
        ));
    }
    if !snap.arrows.is_empty() {
        s.push_str("\narrows\n");
        let mut arrows: Vec<_> = snap.arrows.iter().collect();
        arrows.sort_by(|a, b| b.count.cmp(&a.count).then((&a.from, &a.to).cmp(&(&b.from, &b.to))));
        for a in arrows {
            s.push_str(&format!("  {} -> {} ({})\n", a.from, a.to, a.count));
        }
    }
    s
}

/// Runs the command; the process exit code.
pub fn run(args: &[String]) -> i32 {
    let args = match parse(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return 2;
        }
    };
    let snap = match super::build(&BuildOptions::new(&args.repo)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("retaskable map: {e}");
            return 1;
        }
    };
    if let Some(file) = &args.svg
        && let Err(e) = std::fs::write(file, super::svg::render(&snap))
    {
        eprintln!("retaskable map: could not write {}: {e}", file.display());
        return 1;
    }
    if args.json {
        match serde_json::to_string_pretty(&snap) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("retaskable map: {e}");
                return 1;
            }
        }
    } else {
        print!("{}", table(&snap));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_flags_are_read_and_an_unknown_one_is_refused() {
        let p = parse(&a(&["--json", "--svg", "m.svg", "--repo", "/x"])).unwrap();
        assert!(p.json);
        assert_eq!(p.svg, Some("m.svg".into()));
        assert_eq!(p.repo, PathBuf::from("/x"));
        assert!(parse(&a(&["--nope"])).is_err());
        assert!(parse(&a(&["--svg"])).is_err());
        assert_eq!(run(&a(&["--nope"])), 2);
    }

    #[test]
    fn a_missing_repo_is_an_exit_code_not_a_panic() {
        assert_eq!(run(&a(&["--repo", "/definitely/not/here"])), 1);
    }
}
