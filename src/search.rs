//! Case-insensitive subsequence matching used by both the `/` filter and the
//! per-character highlight in the task row renderer.

use std::fmt;
use std::str::FromStr;

/// How the `/` search (and saved filters, `tuxedo ls` terms) match free
/// text. Serialized as `search_mode = fuzzy | substring`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchMode {
    /// Case-insensitive subsequence: chars in order, gaps allowed.
    #[default]
    Fuzzy,
    /// Case-insensitive contiguous substring.
    Substring,
}

impl SearchMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fuzzy => "fuzzy",
            Self::Substring => "substring",
        }
    }
}

impl fmt::Display for SearchMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SearchMode {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "fuzzy" => Ok(Self::Fuzzy),
            "substring" => Ok(Self::Substring),
            _ => Err(()),
        }
    }
}

/// Match `needle` in `haystack` under `mode`, returning the byte offset of
/// every highlighted char. A contiguous case-insensitive occurrence is
/// preferred in both modes, so fuzzy highlights a whole run when one exists;
/// fuzzy then falls back to [`subseq_match_ci`]. `None` for an empty needle
/// or no match.
pub fn match_ci(haystack: &str, needle: &str, mode: SearchMode) -> Option<Vec<usize>> {
    substring_match_ci(haystack, needle).or_else(|| match mode {
        SearchMode::Fuzzy => subseq_match_ci(haystack, needle),
        SearchMode::Substring => None,
    })
}

/// Byte offsets of the first contiguous case-insensitive occurrence of
/// `needle` (one offset per needle char). Compares per char lowercase, like
/// [`subseq_match_ci`], so offsets stay on original-haystack boundaries.
fn substring_match_ci(haystack: &str, needle: &str) -> Option<Vec<usize>> {
    if needle.is_empty() {
        return None;
    }
    let lower = |c: char| c.to_lowercase();
    let n = needle.chars().count();
    let starts = haystack.char_indices().map(|(b, _)| b);
    for start in starts {
        let mut positions = Vec::with_capacity(n);
        let mut hay = haystack[start..].char_indices();
        let mut ok = true;
        for nc in needle.chars() {
            match hay.next() {
                Some((off, hc)) if lower(hc).eq(lower(nc)) => positions.push(start + off),
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            return Some(positions);
        }
    }
    None
}

/// Returns byte offsets in `haystack` where each char of `needle` is matched
/// in order, case-insensitively, with arbitrary gaps allowed. Returns `None`
/// when not every needle char can be matched, or when `needle` is empty.
///
/// Offsets are into the original `haystack` (not a lowercased copy), so they
/// land on `char_indices` boundaries and are safe to slice.
pub fn subseq_match_ci(haystack: &str, needle: &str) -> Option<Vec<usize>> {
    if needle.is_empty() {
        return None;
    }
    let needle_lower: Vec<String> = needle
        .chars()
        .map(|c| c.to_lowercase().collect::<String>())
        .collect();
    let mut positions = Vec::with_capacity(needle_lower.len());
    let mut idx = 0;
    for (byte, ch) in haystack.char_indices() {
        if idx == needle_lower.len() {
            break;
        }
        let ch_lower: String = ch.to_lowercase().collect();
        if ch_lower == needle_lower[idx] {
            positions.push(byte);
            idx += 1;
        }
    }
    (idx == needle_lower.len()).then_some(positions)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn substring_mode_requires_contiguous_run() {
        let m = SearchMode::Substring;
        assert_eq!(match_ci("Write Ledger-CLI Booking Script", "week", m), None);
        assert_eq!(
            match_ci("Weekly Meeting", "week", m),
            Some(vec![0, 1, 2, 3])
        );
        assert_eq!(match_ci("a WEEK b", "Week", m), Some(vec![2, 3, 4, 5]));
    }

    #[test]
    fn fuzzy_mode_keeps_subsequence_matches() {
        let m = SearchMode::Fuzzy;
        assert!(match_ci("Write Ledger-CLI Booking Script", "week", m).is_some());
        assert_eq!(match_ci("hello", "xyz", m), None);
    }

    #[test]
    fn fuzzy_highlight_prefers_contiguous_run() {
        // Subsequence alone would highlight the `d` in "Kids".
        assert_eq!(
            match_ci("Kids to drive", "drive", SearchMode::Fuzzy),
            Some(vec![8, 9, 10, 11, 12])
        );
        assert_eq!(
            subseq_match_ci("Kids to drive", "drive"),
            Some(vec![2, 9, 10, 11, 12])
        );
    }

    #[test]
    fn search_mode_parses_and_displays() {
        for m in [SearchMode::Fuzzy, SearchMode::Substring] {
            assert_eq!(m.to_string().parse::<SearchMode>(), Ok(m));
        }
        assert!("regex".parse::<SearchMode>().is_err());
    }

    #[test]
    fn matches_contiguous_substring() {
        assert_eq!(subseq_match_ci("Hello", "ell"), Some(vec![1, 2, 3]));
    }

    #[test]
    fn matches_subsequence_with_gaps() {
        // The motivating bug: "cade" finds C, a, d, e in "Call dentist".
        let positions = subseq_match_ci("Call dentist", "cade").unwrap();
        assert_eq!(positions, vec![0, 1, 5, 6]);
    }

    #[test]
    fn case_insensitive_both_directions() {
        assert_eq!(subseq_match_ci("HELLO", "ell"), Some(vec![1, 2, 3]));
        assert_eq!(subseq_match_ci("hello", "ELL"), Some(vec![1, 2, 3]));
    }

    #[test]
    fn empty_needle_is_none() {
        assert_eq!(subseq_match_ci("anything", ""), None);
    }

    #[test]
    fn missing_chars_return_none() {
        assert_eq!(subseq_match_ci("hello", "xyz"), None);
        // "cae" is a subsequence of "Call dentist" but "caz" is not.
        assert_eq!(subseq_match_ci("Call dentist", "caz"), None);
    }

    #[test]
    fn order_matters() {
        // Subsequence is in-order: "dc" can't match "Call dentist" because 'd'
        // appears after 'c'.
        assert_eq!(subseq_match_ci("Call dentist", "dc"), None);
    }

    #[test]
    fn offsets_land_on_char_boundaries_for_unicode() {
        // "Café" byte layout: C(0) a(1) f(2) é(3..5). Matching "cé" should
        // return byte offsets that the caller can slice without panicking.
        let positions = subseq_match_ci("Café", "cé").unwrap();
        assert_eq!(positions, vec![0, 3]);
        let haystack = "Café";
        for p in positions {
            // Will panic on a non-boundary slice; assert we're safe.
            let _ = &haystack[p..];
        }
    }
}
