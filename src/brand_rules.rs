use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum VariantKind {
    Exact,
    Lower,
    Upper,
    Pascal,
    Camel,
    Kebab,
    Snake,
    ScreamingSnake,
    Dot,
    FlatLower,
    FlatUpper,
}

impl VariantKind {
    pub fn key(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Lower => "lower",
            Self::Upper => "upper",
            Self::Pascal => "pascal",
            Self::Camel => "camel",
            Self::Kebab => "kebab",
            Self::Snake => "snake",
            Self::ScreamingSnake => "screaming_snake",
            Self::Dot => "dot",
            Self::FlatLower => "flat_lower",
            Self::FlatUpper => "flat_upper",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Exact => "Exact",
            Self::Lower => "lower",
            Self::Upper => "UPPER",
            Self::Pascal => "PascalCase",
            Self::Camel => "camelCase",
            Self::Kebab => "kebab-case",
            Self::Snake => "snake_case",
            Self::ScreamingSnake => "SCREAMING_SNAKE",
            Self::Dot => "dot.case",
            Self::FlatLower => "flatlower",
            Self::FlatUpper => "FLATUPPER",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GeneratedVariant {
    pub kind: VariantKind,
    pub find: String,
    pub replace: String,
}

pub fn expand_brand_variants(find: &str, replace: &str) -> Vec<GeneratedVariant> {
    if find.is_empty() {
        return Vec::new();
    }
    let find_words = split_words(find);
    let replace_words = split_words(replace);

    let mut candidates = vec![(VariantKind::Exact, find.to_owned(), replace.to_owned())];
    if !find_words.is_empty() {
        let lower_f = join_lower(&find_words, " ");
        let lower_r = join_lower(&replace_words, " ");
        let upper_f = join_upper(&find_words, " ");
        let upper_r = join_upper(&replace_words, " ");
        candidates.push((VariantKind::Lower, lower_f, lower_r));
        candidates.push((VariantKind::Upper, upper_f, upper_r));
        candidates.push((
            VariantKind::Pascal,
            to_pascal(&find_words),
            to_pascal(&replace_words),
        ));
        candidates.push((
            VariantKind::Camel,
            to_camel(&find_words),
            to_camel(&replace_words),
        ));
        candidates.push((
            VariantKind::Kebab,
            join_lower(&find_words, "-"),
            join_lower(&replace_words, "-"),
        ));
        candidates.push((
            VariantKind::Snake,
            join_lower(&find_words, "_"),
            join_lower(&replace_words, "_"),
        ));
        candidates.push((
            VariantKind::ScreamingSnake,
            join_upper(&find_words, "_"),
            join_upper(&replace_words, "_"),
        ));
        candidates.push((
            VariantKind::Dot,
            join_lower(&find_words, "."),
            join_lower(&replace_words, "."),
        ));
        candidates.push((
            VariantKind::FlatLower,
            join_lower(&find_words, ""),
            join_lower(&replace_words, ""),
        ));
        candidates.push((
            VariantKind::FlatUpper,
            join_upper(&find_words, ""),
            join_upper(&replace_words, ""),
        ));
    }

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (kind, f, r) in candidates {
        if f.is_empty() {
            continue;
        }
        if seen.insert((f.clone(), r.clone())) {
            out.push(GeneratedVariant {
                kind,
                find: f,
                replace: r,
            });
        }
    }
    // Match longer delimited forms before shorter fragments so nested patterns do not get torn.
    out.sort_by_key(|a| std::cmp::Reverse(a.find.len()));
    out
}

pub fn split_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = input.chars().collect();
    for i in 0..chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() || matches!(ch, '-' | '_' | '.' | '/') {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        if !current.is_empty() && ch.is_uppercase() {
            let prev = chars[i - 1];
            let next_is_lower = chars.get(i + 1).is_some_and(|c| c.is_lowercase());
            if prev.is_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_uppercase() && next_is_lower)
            {
                words.push(std::mem::take(&mut current));
            }
        }
        current.push(ch);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn join_lower(words: &[String], sep: &str) -> String {
    words
        .iter()
        .map(|w| w.to_lowercase())
        .collect::<Vec<_>>()
        .join(sep)
}

fn join_upper(words: &[String], sep: &str) -> String {
    words
        .iter()
        .map(|w| w.to_uppercase())
        .collect::<Vec<_>>()
        .join(sep)
}

fn to_pascal(words: &[String]) -> String {
    words.iter().map(|w| capitalize_word(w)).collect()
}

fn to_camel(words: &[String]) -> String {
    let mut out = String::new();
    for (idx, word) in words.iter().enumerate() {
        if idx == 0 {
            out.push_str(&word.to_lowercase());
        } else {
            out.push_str(&capitalize_word(word));
        }
    }
    out
}

fn capitalize_word(word: &str) -> String {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = first.to_uppercase().to_string();
    out.push_str(&chars.as_str().to_lowercase());
    out
}

pub fn apply_case_template(matched: &str, replacement: &str) -> String {
    if replacement.is_empty() {
        return String::new();
    }
    let mut cased = matched.chars().filter(|c| c.is_alphabetic());
    let Some(first_cased) = cased.next() else {
        return replacement.to_owned();
    };
    let rest_cased: Vec<char> = cased.collect();
    let all_upper = first_cased.is_uppercase() && rest_cased.iter().all(|c| c.is_uppercase());
    let all_lower = first_cased.is_lowercase() && rest_cased.iter().all(|c| c.is_lowercase());
    let title_case = first_cased.is_uppercase()
        && !rest_cased.is_empty()
        && rest_cased.iter().all(|c| c.is_lowercase());
    if all_upper {
        replacement.to_uppercase()
    } else if all_lower {
        replacement.to_lowercase()
    } else if title_case {
        capitalize_word(replacement)
    } else {
        replacement.to_owned()
    }
}

pub fn is_word_boundary_match(text: &str, start: usize, end: usize) -> bool {
    let left_ok = text[..start]
        .chars()
        .next_back()
        .is_none_or(|ch| !is_identifier_char(ch));
    let right_ok = text[end..]
        .chars()
        .next()
        .is_none_or(|ch| !is_identifier_char(ch));
    left_ok && right_ok
}

fn is_identifier_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

pub fn find_next_match(
    haystack: &str,
    needle: &str,
    case_sensitive: bool,
) -> Option<(usize, usize)> {
    if needle.is_empty() || haystack.is_empty() {
        return None;
    }
    if case_sensitive {
        let start = haystack.find(needle)?;
        return Some((start, start + needle.len()));
    }
    if needle.is_ascii() {
        let h_bytes = haystack.as_bytes();
        let n_bytes = needle.as_bytes();
        if n_bytes.len() > h_bytes.len() {
            return None;
        }
        let mut search_from = 0usize;
        while search_from + n_bytes.len() <= h_bytes.len() {
            let rel = h_bytes[search_from..]
                .windows(n_bytes.len())
                .position(|cand| cand.eq_ignore_ascii_case(n_bytes))?;
            let start = search_from + rel;
            let end = start + n_bytes.len();
            if haystack.is_char_boundary(start) && haystack.is_char_boundary(end) {
                return Some((start, end));
            }
            search_from = start + 1;
        }
        return None;
    }
    // Full Unicode case-insensitive match returning valid UTF-8 byte offsets in `haystack`.
    let needle_lower: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle_lower.is_empty() {
        return None;
    }
    for (start, _) in haystack.char_indices() {
        let mut matched = 0usize;
        let mut end = start;
        let mut ok = true;
        'outer: for (rel, ch) in haystack[start..].char_indices() {
            let ch_end = start + rel + ch.len_utf8();
            for lc in ch.to_lowercase() {
                if matched >= needle_lower.len() || lc != needle_lower[matched] {
                    ok = false;
                    break 'outer;
                }
                matched += 1;
            }
            end = ch_end;
            if matched == needle_lower.len() {
                break;
            }
        }
        if ok && matched == needle_lower.len() {
            return Some((start, end));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_multi_word_brand_variants() {
        let variants = expand_brand_variants("My Cool App", "Super Scan");
        let pairs: Vec<_> = variants
            .iter()
            .map(|v| (v.find.as_str(), v.replace.as_str()))
            .collect();
        assert!(pairs.contains(&("My Cool App", "Super Scan")));
        assert!(pairs.contains(&("MyCoolApp", "SuperScan")));
        assert!(pairs.contains(&("myCoolApp", "superScan")));
        assert!(pairs.contains(&("my-cool-app", "super-scan")));
        assert!(pairs.contains(&("my_cool_app", "super_scan")));
        assert!(pairs.contains(&("MY_COOL_APP", "SUPER_SCAN")));
        assert!(pairs.contains(&("my.cool.app", "super.scan")));
        assert!(pairs.contains(&("mycoolapp", "superscan")));
    }

    #[test]
    fn preserves_case_template() {
        assert_eq!(apply_case_template("abc", "xyz"), "xyz");
        assert_eq!(apply_case_template("ABC", "xyz"), "XYZ");
        assert_eq!(apply_case_template("Abc", "xyz"), "Xyz");
        assert_eq!(apply_case_template("abc", "SuperScan"), "superscan");
        assert_eq!(apply_case_template("ABC", "SuperScan"), "SUPERSCAN");
    }

    #[test]
    fn unicode_case_insensitive_match_returns_exact_span() {
        let line = "Hello Café world";
        let (start, end) = find_next_match(line, "café", false).unwrap();
        assert_eq!(&line[start..end], "Café");
        let (start2, end2) = find_next_match("Привет мир", "мир", false).unwrap();
        assert_eq!(&"Привет мир"[start2..end2], "мир");
        let (start3, end3) = find_next_match("ÄPFEL", "äpfel", false).unwrap();
        assert_eq!(&"ÄPFEL"[start3..end3], "ÄPFEL");
    }

    #[test]
    fn whole_word_boundary_checks_identifiers() {
        let line = "abc abacus my_abc_app my-abc-app (abc)";
        assert!(is_word_boundary_match(line, 0, 3));
        assert!(!is_word_boundary_match(line, 4, 7));
        assert!(!is_word_boundary_match(line, 14, 17));
        assert!(is_word_boundary_match(line, 25, 28));
        assert!(is_word_boundary_match(line, 34, 37));
    }
}
