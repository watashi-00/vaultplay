//! Split from the former single-file core; see `lib.rs`.

use super::{entry_status, fold, stem_tokens, Entry, Library, Path};

pub(crate) fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Search and sort
// ---------------------------------------------------------------------------

/// Tokenized, accent/case-folded search over the entry name, the source
/// file stem and the category. Every query token must prefix-match a
/// haystack token; an empty query matches everything.
pub fn entry_matches(entry: &Entry, query: &str) -> bool {
    entry_matches_extra(entry, query, &[])
}

pub(crate) fn entry_matches_extra(entry: &Entry, query: &str, extra_haystack: &[String]) -> bool {
    let query_tokens = stem_tokens(query);
    if query_tokens.is_empty() {
        // A non-empty query with no alphanumeric tokens (punctuation
        // only) matches nothing, not everything.
        return query.trim().is_empty();
    }
    let mut haystack = stem_tokens(&entry.name);
    if let Some(stem) = Path::new(&entry.source_exe).file_stem() {
        haystack.extend(stem_tokens(&stem.to_string_lossy()));
    }
    if let Some(installed) = &entry.installed_exe {
        if let Some(stem) = Path::new(installed).file_stem() {
            haystack.extend(stem_tokens(&stem.to_string_lossy()));
        }
    }
    haystack.extend(stem_tokens(&entry.category));
    haystack.extend(extra_haystack.iter().cloned());
    query_tokens
        .iter()
        .all(|q| haystack.iter().any(|h| h.starts_with(q.as_str())))
}

impl Library {
    /// Search including the grouping profile's display name, which the
    /// library-free `entry_matches` cannot know.
    pub fn entry_matches(&self, entry: &Entry, query: &str) -> bool {
        let profile_tokens = self
            .profile(&entry.sandbox_profile)
            .map(|p| stem_tokens(&p.name))
            .unwrap_or_default();
        entry_matches_extra(entry, query, &profile_tokens)
    }
}

/// Natural title order: folded text, digit runs compared numerically.
pub(crate) fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let a = fold(a);
    let b = fold(b);
    let (mut ai, mut bi) = (0usize, 0usize);
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    while ai < ab.len() && bi < bb.len() {
        if ab[ai].is_ascii_digit() && bb[bi].is_ascii_digit() {
            let a_start = ai;
            while ai < ab.len() && ab[ai].is_ascii_digit() {
                ai += 1;
            }
            let b_start = bi;
            while bi < bb.len() && bb[bi].is_ascii_digit() {
                bi += 1;
            }
            let a_num = a[a_start..ai].trim_start_matches('0');
            let b_num = b[b_start..bi].trim_start_matches('0');
            let ord = a_num.len().cmp(&b_num.len()).then_with(|| a_num.cmp(b_num));
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        } else {
            // Compare whole chars so multi-byte text stays ordered sanely.
            let a_char_len = a[ai..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            let b_char_len = b[bi..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            let ord = a[ai..ai + a_char_len].cmp(&b[bi..bi + b_char_len]);
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
            ai += a_char_len;
            bi += b_char_len;
        }
    }
    (ab.len() - ai).cmp(&(bb.len() - bi))
}

/// Sort entries by `"recent"` (last run, then created, newest first),
/// `"title"` (natural A-Z) or `"status"` (Installed, then Ready, then
/// Setup pending; natural title inside each). Unknown modes sort by title.
pub fn sort_entries(entries: &mut Vec<&Entry>, mode: &str) {
    match mode {
        "recent" => entries.sort_by(|a, b| {
            b.last_run
                .cmp(&a.last_run)
                .then_with(|| b.created.cmp(&a.created))
                .then_with(|| natural_cmp(&a.name, &b.name))
        }),
        "status" => {
            let rank = |e: &Entry| match entry_status(e) {
                "Installed" => 0,
                "Ready" => 1,
                "Setup pending" => 2,
                _ => 3,
            };
            entries.sort_by(|a, b| {
                rank(a)
                    .cmp(&rank(b))
                    .then_with(|| natural_cmp(&a.name, &b.name))
            });
        }
        _ => entries.sort_by(|a, b| natural_cmp(&a.name, &b.name)),
    }
}
