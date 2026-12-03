//! Human-readable sizes, counts and ages.

/// Decimal units, matching what macOS Finder and most disk vendors report.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["bytes", "KB", "MB", "GB", "TB", "PB"];
    if n < 1000 {
        return format!("{n} {}", if n == 1 { "byte" } else { UNITS[0] });
    }
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    // Three significant digits. Rounding can carry into the next width
    // (9.996 → "10.00") or the next unit (999.6 MB → "1000 MB"), so the
    // rounded number picks the width, and 1000 moves up a unit.
    let digits = |v: f64| {
        if v >= 100.0 {
            0
        } else if v >= 10.0 {
            1
        } else {
            2
        }
    };
    let rounded = |v: f64| {
        let d = digits(v);
        format!("{v:.d$}").parse::<f64>().unwrap_or(v)
    };
    let mut r = rounded(v);
    if r >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
        r = rounded(v);
    }
    let d = digits(r);
    format!("{v:.d$} {}", UNITS[unit])
}

pub fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A count with its noun: "1 file", "0 files", "1,234 items". `noun` is the singular; the
/// plural adds an "s" (every noun the app counts this way takes one).
pub fn counted(n: u64, noun: &str) -> String {
    format!("{} {noun}{}", count(n), if n == 1 { "" } else { "s" })
}

pub fn percent(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "–".into();
    }
    let p = part as f64 * 100.0 / whole as f64;
    if p >= 10.0 {
        format!("{p:.0}%")
    } else if p >= 0.1 {
        format!("{p:.1}%")
    } else {
        "<0.1%".into()
    }
}

/// "3 days ago", "2 years ago" relative to `now` (both Unix seconds).
pub fn age(modified: i64, now: i64) -> String {
    let secs = (now - modified).max(0);
    let (n, unit) = match secs {
        s if s < 3600 => return "just now".into(),
        s if s < 86_400 => (s / 3600, "hour"),
        s if s < 86_400 * 30 => (s / 86_400, "day"),
        s if s < 86_400 * 365 => (s / (86_400 * 30), "month"),
        s => (s / (86_400 * 365), "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// Elapsed time as a running clock: "0:07", "12:34", "1:02:03".
pub fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(bytes(999), "999 bytes");
        assert_eq!(bytes(1_234_567), "1.23 MB");
        assert_eq!(bytes(212_900_000_000), "213 GB");
        assert_eq!(count(1234567), "1,234,567");
        assert_eq!(percent(1, 3), "33%");
        assert_eq!(age(0, 86_400 * 800), "2 years ago");
        assert_eq!(clock(7.9), "0:07");
        assert_eq!(clock(754.0), "12:34");
        assert_eq!(clock(3723.0), "1:02:03");
    }
}
