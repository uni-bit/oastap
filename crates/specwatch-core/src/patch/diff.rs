//! Unified Diff rendering of an edited specification (`similar`).

use similar::TextDiff;

/// Number of unchanged context lines around each hunk.
pub const CONTEXT_LINES: usize = 3;

/// Renders a Unified Diff from `old` to `new` with `a/<name>` / `b/<name>` headers.
///
/// Returns an empty string when the texts are identical.
#[must_use]
pub fn unified_diff(old: &str, new: &str, name: &str) -> String {
    if old == new {
        return String::new();
    }
    TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(CONTEXT_LINES)
        .header(&format!("a/{name}"), &format!("b/{name}"))
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_hunks_with_headers() {
        let out = unified_diff("a: 1\nb: 2\n", "a: 1\nb: 3\n", "spec.yaml");
        assert_eq!(
            out,
            "--- a/spec.yaml\n+++ b/spec.yaml\n@@ -1,2 +1,2 @@\n a: 1\n-b: 2\n+b: 3\n"
        );
        assert!(unified_diff("x\n", "x\n", "s").is_empty());
    }
}
