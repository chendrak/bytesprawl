//! Guards for fixed bugs that a property over inputs can't reach because the bug lived in
//! UI code.

use std::path::Path;

/// Fix "Collector says '1 item', not '1 items'". Labels that pasted a count before a
/// plural noun said "1 items" (and, until this guard, "1 files" and "1 folders" in the chart,
/// sidebar, scan screen and recent list). Counts go through `format::counted`, or through a
/// branch that handles one separately (`if n == 1`, `1 =>`) a few lines above. Run on the
/// code before that fix, it lists the collector's three labels.
#[test]
fn ui_code_never_pastes_a_count_before_a_plural_noun() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut bad = Vec::new();
    for dir in ["bytesprawl/src", "bytesprawl-rune/src"] {
        visit(&root.join(dir), &mut |path, text| {
            let lines: Vec<&str> = text.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                if line.trim_start().starts_with("//") || !pastes_plural(line) {
                    continue;
                }
                // Only numbers: "the largest {} files" with a type's name is fine.
                let args = lines[i..(i + 4).min(lines.len())].join(" ");
                if !(line.contains("{n}") || args.contains("count(") || args.contains(".len()")) {
                    continue;
                }
                let above = &lines[i.saturating_sub(6)..=i];
                if !above
                    .iter()
                    .any(|l| l.contains("== 1") || l.contains("1 =>"))
                {
                    bad.push(format!("{}:{}: {}", path.display(), i + 1, line.trim()));
                }
            }
        });
    }
    assert!(
        bad.is_empty(),
        "counts with a hand-made plural (use format::counted):\n{}",
        bad.join("\n")
    );
}

/// `"{} files"`, `"{n} items"`, `"· {} folders"`: a format placeholder right before a plural noun.
fn pastes_plural(line: &str) -> bool {
    ["files", "folders", "items"].iter().any(|noun| {
        line.match_indices(&format!("}} {noun}")).any(|(at, _)| {
            let open = line[..at].rfind('{');
            let after = line[at + 2 + noun.len()..].chars().next();
            open.is_some_and(|o| {
                line[o + 1..at]
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_')
            }) && !after.is_some_and(|c| c.is_alphanumeric())
        })
    })
}

fn visit(dir: &Path, f: &mut impl FnMut(&Path, &str)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            visit(&p, f);
        } else if p.extension().is_some_and(|x| x == "rs") {
            f(&p, &std::fs::read_to_string(&p).unwrap());
        }
    }
}

#[test]
fn the_guard_spots_hand_made_plurals() {
    assert!(pastes_plural(r#"format!("{} files", format::count(n))"#));
    assert!(pastes_plural(r#"format!("{n} items couldn't")"#));
    assert!(pastes_plural(r#""· {} folders""#));
    assert!(!pastes_plural(r#"format!("{} · {}", a, b)"#));
}
