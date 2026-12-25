//! A little search language (the app itself has no search box). Words match names; filters narrow by
//! size, type, extension and age. Everything given must match.
//!
//! `cache`, `>1gb`, `<500mb`, `*.mov`, `ext:dmg`, `type:video`, `older:1y`,
//! `newer:30d`, `is:folder`, `is:file`.

use crate::Category;
use crate::tree::{NodeId, NodeKind, Tree};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    /// Lowercase name fragments.
    pub words: Vec<String>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// Lowercase extensions without the dot.
    pub exts: Vec<String>,
    pub category: Option<Category>,
    /// Modified before this time (seconds since the Unix epoch).
    pub modified_before: Option<i64>,
    /// Modified after this time.
    pub modified_after: Option<i64>,
    pub only_dirs: bool,
    pub only_files: bool,
}

impl Query {
    /// Parses `text`; ages count back from `now`. Unknown filters are taken as words.
    pub fn parse(text: &str, now: i64) -> Query {
        let mut q = Query::default();
        for raw in text.split_whitespace() {
            let t = raw.to_lowercase();
            let handled = if let Some(v) = t.strip_prefix(">=").or_else(|| t.strip_prefix('>')) {
                size(v).map(|s| q.min_size = Some(s)).is_some()
            } else if let Some(v) = t.strip_prefix("<=").or_else(|| t.strip_prefix('<')) {
                size(v).map(|s| q.max_size = Some(s)).is_some()
            } else if let Some(v) = t
                .strip_prefix("*.")
                .or_else(|| t.strip_prefix("ext:"))
                .filter(|v| !v.is_empty())
            {
                q.exts.push(v.trim_start_matches('.').to_string());
                true
            } else if let Some(v) = t.strip_prefix("type:").or_else(|| t.strip_prefix("kind:")) {
                category(v).map(|c| q.category = Some(c)).is_some()
            } else if let Some(v) = t.strip_prefix("older:") {
                age(v)
                    .map(|a| q.modified_before = Some(now.saturating_sub(a)))
                    .is_some()
            } else if let Some(v) = t.strip_prefix("newer:") {
                age(v)
                    .map(|a| q.modified_after = Some(now.saturating_sub(a)))
                    .is_some()
            } else if t == "is:folder" || t == "is:dir" {
                q.only_dirs = true;
                true
            } else if t == "is:file" {
                q.only_files = true;
                true
            } else {
                false
            };
            if !handled {
                q.words.push(t);
            }
        }
        q
    }

    pub fn is_empty(&self) -> bool {
        *self == Query::default()
    }

    pub fn matches(&self, tree: &Tree, id: NodeId) -> bool {
        let n = tree.node(id);
        if n.kind == NodeKind::Hidden
            || (self.only_dirs && !n.is_dir())
            || (self.only_files && n.is_dir())
        {
            return false;
        }
        if self.min_size.is_some_and(|m| n.size < m) || self.max_size.is_some_and(|m| n.size > m) {
            return false;
        }
        if let Some(c) = self.category
            && n.kind != NodeKind::File(c)
        {
            return false;
        }
        if !self.exts.is_empty() {
            let ext = n.name.rsplit_once('.').map(|(_, e)| e);
            if n.is_dir()
                || !ext.is_some_and(|e| {
                    self.exts
                        .iter()
                        .any(|x| x.eq_ignore_ascii_case(e) || *x == e.to_lowercase())
                })
            {
                return false;
            }
        }
        if self
            .modified_before
            .is_some_and(|t| n.modified.is_none_or(|m| m >= t))
        {
            return false;
        }
        if self
            .modified_after
            .is_some_and(|t| n.modified.is_none_or(|m| m < t))
        {
            return false;
        }
        if !self.words.is_empty() && !self.words.iter().all(|w| contains_ci(n.name, w)) {
            return false;
        }
        true
    }
}

/// Whether `hay` contains `needle`, ignoring case. Most names are ASCII,
/// which is compared in place; others are folded first.
fn contains_ci(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    if needle.is_ascii() && hay.is_ascii() {
        if h.len() < n.len() {
            return false;
        }
        // Only positions starting with the needle's first letter (either case) are compared.
        let (lo, up) = (n[0].to_ascii_lowercase(), n[0].to_ascii_uppercase());
        let rest = &n[1..];
        return h[..=h.len() - n.len()].iter().enumerate().any(|(i, &c)| {
            (c == lo || c == up) && h[i + 1..i + n.len()].eq_ignore_ascii_case(rest)
        });
    }
    fold(hay).contains(&fold(needle))
}

/// Lowercase, one character at a time. `str::to_lowercase` looks at context
/// (a capital sigma ending a word becomes "ς", elsewhere "σ"), so a part of a
/// name, lowercased on its own, wasn't always found in the lowercased whole:
/// "Σ" missed "ΟΔΟΣ". Folding each character alike (and "ς" as "σ") keeps
/// every part of a name a part of its folded form.
fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| if c == 'ς' { 'σ' } else { c })
        .collect()
}

/// "1gb", "1.5 GB" (one token: "1.5gb"), "500m", "10k", "123" (bytes). Decimal
/// units, like the sizes shown everywhere else.
fn size(v: &str) -> Option<u64> {
    let split = v
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(v.len());
    let (num, unit) = v.split_at(split);
    let n: f64 = num.parse().ok()?;
    let mult = match unit.trim_end_matches('b') {
        "" => 1.0,
        "k" => 1e3,
        "m" => 1e6,
        "g" => 1e9,
        "t" => 1e12,
        _ => return None,
    };
    Some((n * mult) as u64)
}

/// "30d", "6m" (months), "2w", "1y", "12h"; plain numbers are days.
fn age(v: &str) -> Option<i64> {
    let split = v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len());
    let (num, unit) = v.split_at(split);
    let n: i64 = num.parse().ok()?;
    let day = 86_400;
    let secs = match unit {
        "h" => 3600,
        "" | "d" => day,
        "w" => 7 * day,
        "m" | "mo" => 30 * day,
        "y" => 365 * day,
        _ => return None,
    };
    n.checked_mul(secs)
}

fn category(v: &str) -> Option<Category> {
    let c = match v {
        "video" | "videos" | "movie" | "movies" => Category::Video,
        "audio" | "music" | "sound" => Category::Audio,
        "image" | "images" | "photo" | "photos" | "picture" | "pictures" => Category::Image,
        "archive" | "archives" | "disk-image" | "dmg" | "zip" => Category::Archive,
        "document" | "documents" | "doc" | "docs" => Category::Document,
        "code" | "build" => Category::Code,
        "app" | "apps" | "library" | "libraries" => Category::App,
        "data" | "database" | "cache" | "caches" => Category::Data,
        "model" | "models" | "ai" | "dataset" | "datasets" => Category::Model,
        "game" | "games" => Category::Game,
        "other" => Category::Other,
        _ => return None,
    };
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TreeBuilder;

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    fn tree() -> Tree {
        let mut b = TreeBuilder::new("r", "/r", true);
        b.add_path("Movies/trip.MOV", 3_000_000_000, Some(NOW - 400 * DAY));
        b.add_path("Movies/clip.mp4", 200_000_000, Some(NOW - 2 * DAY));
        b.add_path(
            "Downloads/Installer.dmg",
            12_000_000_000,
            Some(NOW - 900 * DAY),
        );
        b.add_path("Downloads/notes.txt", 2_000, Some(NOW - DAY));
        b.add_path("Library/Caches/blob", 700_000_000, Some(NOW - 10 * DAY));
        b.finish()
    }

    fn names(q: &str) -> Vec<String> {
        let t = tree();
        let mut v: Vec<String> = t
            .search_query(t.root(), &Query::parse(q, NOW), 50)
            .iter()
            .map(|&id| t.node(id).name.to_string())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn filters_combine() {
        assert_eq!(names("trip"), ["trip.MOV"]);
        assert_eq!(
            names(">1gb"),
            ["Downloads", "Installer.dmg", "Movies", "trip.MOV"]
        );
        assert_eq!(names(">1gb is:file"), ["Installer.dmg", "trip.MOV"]);
        assert_eq!(names("*.mov"), ["trip.MOV"]);
        assert_eq!(names("ext:mp4 ext:dmg"), ["Installer.dmg", "clip.mp4"]);
        assert_eq!(names("type:video"), ["clip.mp4", "trip.MOV"]);
        assert_eq!(names("type:video older:1y"), ["trip.MOV"]);
        assert_eq!(names("is:file newer:1w"), ["clip.mp4", "notes.txt"]);
        assert_eq!(names("<1mb"), ["notes.txt"]);
        assert_eq!(names("is:folder cach"), ["Caches"]);
        assert_eq!(names(">500mb <1gb"), ["Caches", "Library", "blob"]);
        // Not a filter after all: searched as a name.
        assert_eq!(names("type:spaceship"), Vec::<String>::new());
        assert_eq!(Query::parse("  ", NOW), Query::default());
        assert!(Query::parse("  ", NOW).is_empty());
    }

    #[test]
    fn case_insensitive_matching() {
        assert!(contains_ci("Trip.MOV", "trip.mov"));
        assert!(contains_ci("ÜBER-Datei.txt", "über"));
        assert!(!contains_ci("abc", "abcd"));
        assert!(contains_ci("x", ""));
    }

    #[test]
    fn every_type_keyword_parses_back() {
        for c in Category::ALL {
            assert_eq!(
                Query::parse(&format!("type:{}", c.keyword()), NOW).category,
                Some(c),
                "{c:?}"
            );
        }
    }

    #[test]
    fn sizes_and_ages() {
        assert_eq!(size("1gb"), Some(1_000_000_000));
        assert_eq!(size("1.5g"), Some(1_500_000_000));
        assert_eq!(size("10k"), Some(10_000));
        assert_eq!(size("123"), Some(123));
        assert_eq!(size("12zb"), None);
        assert_eq!(age("2w"), Some(14 * DAY));
        assert_eq!(age("6m"), Some(180 * DAY));
        assert_eq!(age("30"), Some(30 * DAY));
        assert_eq!(age("x"), None);
        assert_eq!(age("99999999999999999y"), None, "too big: not a filter");
        assert_eq!(size("1e400"), None);
        let _ = Query::parse(
            "older:9223372036854775807h >99999999999999999999tb <-1",
            NOW,
        );
    }
}
