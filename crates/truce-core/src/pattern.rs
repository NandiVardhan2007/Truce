//! File patterns used in claims: paths relative to the repo root, where `*` and
//! `?` match within one segment and `**` matches any number of segments.
//! Brackets are literal, because names like `app/[id]/page.tsx` are common.

use crate::{RoomError, error::invalid};

const MAX_PATTERN_CHARS: usize = 256;

/// Checks a pattern and returns its normal form: `/` separators, no `./` or
/// trailing slash.
pub fn normalize(raw: &str) -> Result<String, RoomError> {
    let path = raw.trim().replace('\\', "/");
    let path = path.strip_prefix("./").unwrap_or(&path);
    let path = path.strip_suffix('/').unwrap_or(path);
    if path.is_empty() || path.chars().count() > MAX_PATTERN_CHARS {
        return invalid(format!(
            "a path pattern must have 1 to {MAX_PATTERN_CHARS} characters"
        ));
    }
    if path.starts_with('/') || path.chars().nth(1) == Some(':') {
        return invalid(format!("`{path}` must be relative to the repo root"));
    }
    if path.starts_with('!') || path.contains(['{', '}']) || path.chars().any(char::is_control) {
        return invalid(format!(
            "`{path}`: only `*`, `?` and `**` are supported; list alternatives separately"
        ));
    }
    if path.split('/').any(|s| matches!(s, "" | "." | "..")) {
        return invalid(format!(
            "`{path}` has an empty, `.` or `..` segment; use `**` for the whole repo"
        ));
    }
    Ok(path.to_owned())
}

/// Whether some path could fall under both patterns. A plain path also covers
/// everything below it, so `src/api` covers `src/api/login.rs`.
/// Case is ignored, because Windows and macOS file systems usually ignore it.
pub fn overlaps(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    intersects(
        &segments(&a, &b),
        &segments(&b, &a),
        |s| s.as_slice() == ['*', '*'],
        |x, y| intersects(x, y, |c| *c == '*', |x, y| x == y || *x == '?' || *y == '?'),
    )
}

/// Splits `pattern`, adding `**` when it may name a directory.
fn segments(pattern: &str, other: &str) -> Vec<Vec<char>> {
    let wild = |s: &str| s.contains(['*', '?']);
    let last = pattern.rsplit('/').next().unwrap_or(pattern);
    let looks_like_file = last.rfind('.').is_some_and(|dot| dot > 0);
    // shortcut: a dotted directory (`v1.0`) misses clashes with wildcard claims,
    // or `app.ts` would clash with `**/*.rs`. `truce check` still catches the edit.
    let covers_children = !wild(last) && !(looks_like_file && wild(other));
    pattern
        .split('/')
        .chain(covers_children.then_some("**"))
        .map(|s| s.chars().collect())
        .collect()
}

/// Whether two sequences with wildcards can match the same input. `is_star`
/// marks items matching any run; `same` compares two ordinary items.
fn intersects<T>(
    a: &[T],
    b: &[T],
    is_star: impl Fn(&T) -> bool,
    same: impl Fn(&T, &T) -> bool,
) -> bool {
    // table[i][j]: whether a[i..] and b[j..] intersect. Filling a table keeps
    // hostile patterns like `*a*a*a*` from taking exponential time.
    let mut table = vec![vec![false; b.len() + 1]; a.len() + 1];
    for i in (0..=a.len()).rev() {
        for j in (0..=b.len()).rev() {
            table[i][j] = match (a.get(i), b.get(j)) {
                (None, None) => true,
                (Some(x), y) if is_star(x) => table[i + 1][j] || (y.is_some() && table[i][j + 1]),
                (x, Some(y)) if is_star(y) => table[i][j + 1] || (x.is_some() && table[i + 1][j]),
                (Some(x), Some(y)) => table[i + 1][j + 1] && same(x, y),
                _ => false,
            };
        }
    }
    table[0][0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_overlaps_in_both_directions() {
        for (a, b, expected) in [
            ("src/api.rs", "src/api.rs", true),
            ("src/api.rs", "src/app.rs", false),
            ("src", "src/api/login.rs", true),
            ("src", "src2/api.rs", false),
            ("src/*.rs", "src/api.rs", true),
            ("src/*.rs", "src/api.ts", false),
            ("src/a*", "src/*b", true),
            ("src/a*.rs", "src/b*.rs", false),
            ("src/**/test.rs", "src/test.rs", true),
            ("src/**/test.rs", "src/a/b/test.rs", true),
            ("**/*.ts", "backend/**", true),
            ("**/*.rs", "web/app.ts", false),
            ("**/*.rs", "backend", true),
            ("src/v1.0", "src/v1.0/api.rs", true),
            (".github", ".github/*.yml", true),
            ("web/**", "backend/**", false),
            ("**", "anything/at/all", true),
            ("src/?.rs", "src/a.rs", true),
            ("src/?.rs", "src/ab.rs", false),
            ("Src/API.rs", "src/api.rs", true),
            ("app/[id]/page.tsx", "app/i/page.tsx", false),
        ] {
            assert_eq!(overlaps(a, b), expected, "{a} vs {b}");
            assert_eq!(overlaps(b, a), expected, "{b} vs {a}");
        }
    }

    #[test]
    fn hostile_patterns_finish_quickly() {
        let a = "*a".repeat(128);
        let b = format!("{}b", "*a".repeat(127));
        assert!(!overlaps(&a, &b));
    }

    #[test]
    fn normalizes_and_rejects() {
        assert_eq!(normalize(" .\\src\\api\\ ").unwrap(), "src/api");
        assert_eq!(normalize("app/[id]/page.tsx").unwrap(), "app/[id]/page.tsx");
        let long = "a".repeat(MAX_PATTERN_CHARS + 1);
        for bad in [
            "", "/", ".", "/etc", "C:\\x", "../x", "a/../b", "a//b", "!a", "a/{b,c}", "a\nb", &long,
        ] {
            assert!(normalize(bad).is_err(), "{bad:?} should be refused");
        }
    }
}
