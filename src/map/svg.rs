//! A static picture of a snapshot (`retaskable map --svg`): a box for each part sized by its lines, coloured by health, with a
//! meter for its limit, and an arrow for each pair of parts weighted by how many imports cross it.
use std::collections::HashMap;
use std::fmt::Write;

use super::{Health, Part, Snapshot};

const WIDTH: f64 = 1200.0;
const GAP: f64 = 40.0;
const MIN_W: f64 = 150.0;
const MAX_W: f64 = 380.0;

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn colour(h: Health) -> (&'static str, &'static str, &'static str) {
    // fill, stroke, dash
    match h {
        Health::Ok => ("#e6f2ee", "#2f7d6b", ""),
        Health::Near => ("#fdf0dc", "#c77d1a", ""),
        Health::Over => ("#fbe3e1", "#c0392b", ""),
        Health::Unbudgeted => ("#f1f1f1", "#8a8a8a", "6 4"),
    }
}

struct Placed<'a> {
    part: &'a Part,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

fn size_of(p: &Part, max_lines: u64) -> (f64, f64) {
    let share = if max_lines == 0 {
        0.0
    } else {
        (p.lines as f64 / max_lines as f64).sqrt()
    };
    let w = MIN_W + (MAX_W - MIN_W) * share;
    (w, 70.0 + 90.0 * share)
}

/// The picture as SVG text. Biggest parts first, laid out in rows.
pub fn render(snap: &Snapshot) -> String {
    let max_lines = snap.parts.iter().map(|p| p.lines).max().unwrap_or(0);
    let mut order: Vec<&Part> = snap.parts.iter().collect();
    order.sort_by(|a, b| b.lines.cmp(&a.lines).then(a.id.cmp(&b.id)));
    let (mut x, mut y, mut row_h) = (GAP, 70.0, 0.0f64);
    let mut placed: Vec<Placed> = Vec::new();
    for p in order {
        let (w, h) = size_of(p, max_lines);
        if x + w > WIDTH - GAP && x > GAP {
            x = GAP;
            y += row_h + GAP + 14.0;
            row_h = 0.0;
        }
        placed.push(Placed { part: p, x, y, w, h });
        x += w + GAP;
        row_h = row_h.max(h);
    }
    let height = y + row_h + GAP;
    let mut s = String::new();
    let _ = write!(
        s,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {WIDTH} {height}" width="{WIDTH}" height="{height}" font-family="sans-serif">
<defs><marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M0 0L10 5L0 10z" fill="#555"/></marker></defs>
<rect width="100%" height="100%" fill="#ffffff"/>
<text x="{GAP}" y="30" font-size="18" font-weight="bold" fill="#222">The Map at {commit}</text>
<text x="{GAP}" y="50" font-size="12" fill="#666">{lines} lines, {files} files, {deps} libraries, {n} parts</text>
"##,
        commit = esc(snap.commit.get(..snap.commit.len().min(8)).unwrap_or("")),
        lines = snap.totals.lines,
        files = snap.totals.files,
        deps = snap.totals.deps,
        n = snap.parts.len(),
    );
    let at: HashMap<&str, &Placed> = placed.iter().map(|p| (p.part.id.as_str(), p)).collect();
    let max_count = snap.arrows.iter().map(|a| a.count).max().unwrap_or(1).max(1);
    for a in &snap.arrows {
        let (Some(f), Some(t)) = (at.get(a.from.as_str()), at.get(a.to.as_str())) else {
            continue;
        };
        let (fx, fy) = (f.x + f.w / 2.0, f.y + f.h / 2.0);
        let (tx, ty) = (t.x + t.w / 2.0, t.y + t.h / 2.0);
        let (x1, y1) = edge(f, tx, ty);
        let (x2, y2) = edge(t, fx, fy);
        let width = 1.0 + 5.0 * a.count as f64 / max_count as f64;
        let _ = write!(
            s,
            r##"<line x1="{x1:.1}" y1="{y1:.1}" x2="{x2:.1}" y2="{y2:.1}" stroke="#555" stroke-opacity="0.55" stroke-width="{width:.1}" marker-end="url(#arrow)"/>
<text x="{mx:.1}" y="{my:.1}" font-size="10" fill="#444" text-anchor="middle">{count}</text>
"##,
            mx = (x1 + x2) / 2.0,
            my = (y1 + y2) / 2.0 - 3.0,
            count = a.count,
        );
    }
    for p in &placed {
        let (fill, stroke, dash) = colour(p.part.health);
        let dash = if dash.is_empty() {
            String::new()
        } else {
            format!(r#" stroke-dasharray="{dash}""#)
        };
        let _ = write!(
            s,
            r##"<rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}" rx="8" fill="{fill}" stroke="{stroke}" stroke-width="2"{dash}/>
<text x="{tx:.1}" y="{ty:.1}" font-size="14" font-weight="bold" fill="#222">{name}</text>
<text x="{tx:.1}" y="{ty2:.1}" font-size="11" fill="#555">{lines} lines, {files} files, {deps} libs</text>
"##,
            x = p.x,
            y = p.y,
            w = p.w,
            h = p.h,
            tx = p.x + 10.0,
            ty = p.y + 22.0,
            ty2 = p.y + 40.0,
            name = esc(&clip(&p.part.name, 28)),
            lines = p.part.lines,
            files = p.part.files,
            deps = p.part.deps,
        );
        if let Some(limit) = p.part.budget.as_ref().and_then(|b| b.lines).filter(|l| *l > 0) {
            let fill_w = ((p.part.lines as f64 / limit as f64).min(1.0)) * (p.w - 20.0);
            let _ = writeln!(
                s,
                r##"<rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="5" rx="2" fill="#ddd"/><rect x="{x:.1}" y="{y:.1}" width="{fw:.1}" height="5" rx="2" fill="{stroke}"/>"##,
                x = p.x + 10.0,
                y = p.y + p.h - 12.0,
                w = p.w - 20.0,
                fw = fill_w,
            );
        }
    }
    s.push_str("</svg>\n");
    s
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(n - 3).collect::<String>())
    }
}

/// Where the line from the box's centre towards (`tx`, `ty`) leaves the box.
fn edge(b: &Placed, tx: f64, ty: f64) -> (f64, f64) {
    let (cx, cy) = (b.x + b.w / 2.0, b.y + b.h / 2.0);
    let (dx, dy) = (tx - cx, ty - cy);
    if dx == 0.0 && dy == 0.0 {
        return (cx, cy);
    }
    let sx = if dx == 0.0 { f64::MAX } else { (b.w / 2.0) / dx.abs() };
    let sy = if dy == 0.0 { f64::MAX } else { (b.h / 2.0) / dy.abs() };
    let k = sx.min(sy);
    (cx + dx * k, cy + dy * k)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::{Arrow, Kind, Totals};

    fn part(id: &str, name: &str, lines: u64, health: Health) -> Part {
        Part {
            id: id.into(),
            name: name.into(),
            about: String::new(),
            kind: Kind::Library,
            runs_on: None,
            paths: vec![id.into()],
            lines,
            files: 2,
            deps: 1,
            test_lines: 0,
            budget: None,
            measured: None,
            unused: vec![],
            health,
            proposed: None,
        }
    }

    #[test]
    fn the_picture_has_a_box_per_part_an_arrow_per_pair_and_escapes_names() {
        let snap = Snapshot {
            v: 1,
            commit: "abcdef0123456789".into(),
            at: 0,
            parts: vec![
                part("a", "A & <B>", 900, Health::Over),
                part("b", "b", 10, Health::Unbudgeted),
            ],
            arrows: vec![Arrow {
                from: "a".into(),
                to: "b".into(),
                label: "imports".into(),
                count: 4,
            }],
            totals: Totals {
                lines: 910,
                files: 4,
                deps: 2,
            },
        };
        let svg = render(&snap);
        assert!(svg.starts_with("<svg"));
        assert_eq!(svg.matches("<rect x=").count(), 2);
        assert_eq!(svg.matches("marker-end").count(), 1);
        assert!(svg.contains("A &amp; &lt;B&gt;"));
        assert!(svg.contains("stroke-dasharray"));
        assert!(svg.contains("abcdef01"));
        assert_eq!(svg, render(&snap));
    }

    #[test]
    fn an_empty_snapshot_still_draws() {
        let snap = Snapshot {
            v: 1,
            commit: "x".into(),
            at: 0,
            parts: vec![],
            arrows: vec![],
            totals: Totals::default(),
        };
        assert!(render(&snap).contains("</svg>"));
    }
}
