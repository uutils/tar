// This file is part of the uutils tar package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use std::path::Path;

/// The shell patterns of the files to leave out.
#[derive(Clone, Debug, Default)]
pub struct Excludes(Vec<Vec<char>>);

impl Excludes {
    /// Adds a pattern, unless it is empty: that would match every absolute name.
    pub fn add(&mut self, pattern: &[u8]) {
        if !pattern.is_empty() {
            self.0.push(to_chars(pattern));
        }
    }

    /// Whether a pattern matches `path` or a directory above it, from the start
    /// of the path or of any of its components.
    pub fn matches(&self, path: &Path) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let mut name = to_chars(path.as_os_str().as_encoded_bytes());
        if cfg!(windows) {
            for c in name.iter_mut().filter(|c| **c == '\\') {
                *c = '/';
            }
        }
        // Neither the slash after a directory nor the second one in `d//a` counts.
        name.dedup_by(|a, b| *a == '/' && *b == '/');
        if name.len() > 1 && name.ends_with(&['/']) {
            name.pop();
        }
        (0..name.len())
            .filter(|&start| start == 0 || name[start - 1] == '/')
            .any(|start| {
                self.0
                    .iter()
                    .any(|pattern| glob_matches(pattern, &name[start..]))
            })
    }
}

/// Decodes UTF-8. Any other byte becomes a private use character, so that only
/// wildcards and the same byte match it.
fn to_chars(bytes: &[u8]) -> Vec<char> {
    let mut chars = Vec::new();
    for chunk in bytes.utf8_chunks() {
        chars.extend(chunk.valid().chars());
        let invalid = chunk.invalid().iter();
        chars.extend(invalid.filter_map(|&byte| char::from_u32(0xF_0000 + u32::from(byte))));
    }
    chars
}

/// Whether `pattern` matches `name` up to its end or to a `/`. Unlike in the
/// shell, wildcards match `/` too.
fn glob_matches(mut pattern: &[char], mut name: &[char]) -> bool {
    // What follows the last `*`, and the name from where that was tried.
    let mut retry = None;
    loop {
        if pattern.is_empty() && matches!(name, [] | ['/', ..]) {
            return true;
        }
        if let ['*', after @ ..] = pattern {
            pattern = after;
            retry = Some((pattern, name));
        } else if let Some(after) = name.first().and_then(|&c| match_one(pattern, c)) {
            pattern = after;
            name = &name[1..];
        } else if let Some((after_star, [_, later @ ..])) = retry {
            (pattern, name) = (after_star, later);
            retry = Some((pattern, name));
        } else {
            return false;
        }
    }
}

/// Matches `c` with the start of `pattern`, and returns the rest of the pattern.
fn match_one(pattern: &[char], c: char) -> Option<&[char]> {
    let (&first, after) = pattern.split_first()?;
    let (found, after) = match (first, after) {
        ('?', _) => (true, after),
        ('\\', [quoted, after @ ..]) => (*quoted == c, after),
        // Without its closing bracket, `[` stands for itself.
        ('[', _) => match_set(after, c).unwrap_or((c == '[', after)),
        _ => (first == c, after),
    };
    found.then_some(after)
}

/// Whether `c` is in the bracket expression that `set` starts with, its `[` left
/// out, and what follows its `]`.
fn match_set(mut set: &[char], c: char) -> Option<(bool, &[char])> {
    let negated = matches!(set, ['!' | '^', ..]);
    if negated {
        set = &set[1..];
    }
    let mut found = false;
    let mut is_first = true;
    loop {
        match set {
            [']', after @ ..] if !is_first => return Some((found != negated, after)),
            ['[', ':', class @ ..] => {
                let end = class.windows(2).position(|w| w == [':', ']'])?;
                let Some(in_class) = is_in_class(c, &class[..end]) else {
                    // An unknown class matches nothing, not even with `!`.
                    return Some((false, set));
                };
                found |= in_class;
                set = &class[end + 2..];
            }
            _ => {
                let (low, mut after) = set_char(set)?;
                let mut high = low;
                if let ['-', end @ ..] = after {
                    if !end.starts_with(&[']']) {
                        (high, after) = set_char(end)?;
                    }
                }
                found |= (low..=high).contains(&c);
                set = after;
            }
        }
        is_first = false;
    }
}

fn set_char(set: &[char]) -> Option<(char, &[char])> {
    match set {
        ['\\', quoted, after @ ..] => Some((*quoted, after)),
        [c, after @ ..] => Some((*c, after)),
        [] => None,
    }
}

fn is_in_class(c: char, class: &[char]) -> Option<bool> {
    Some(match class.iter().collect::<String>().as_str() {
        "alnum" => c.is_alphanumeric(),
        "alpha" => c.is_alphabetic(),
        "blank" => c == ' ' || c == '\t',
        "cntrl" => c.is_control(),
        "digit" => c.is_ascii_digit(),
        "graph" => !c.is_whitespace() && !c.is_control(),
        "lower" => c.is_lowercase(),
        "print" => !c.is_control(),
        "punct" => c.is_ascii_punctuation(),
        "space" => c.is_whitespace(),
        "upper" => c.is_uppercase(),
        "xdigit" => c.is_ascii_hexdigit(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn excluded(pattern: &str, name: &str) -> bool {
        let mut excludes = Excludes::default();
        excludes.add(pattern.as_bytes());
        excludes.matches(Path::new(name))
    }

    #[test]
    fn test_matches() {
        for (pattern, name) in [
            ("a", "a"),
            ("a", "d/a/b"),
            ("a", "./a"),
            ("d/a", "x/d//a/b"),
            ("*", ".a"),
            ("*.o", "d/.o"),
            ("d*b", "d/a/b"),
            ("d?a", "d/a"),
            ("?", "é"),
            ("[a-c]", "b"),
            ("[!a-c]", "d"),
            ("[^a]", "b"),
            ("[]a]", "]"),
            ("[a-]", "-"),
            ("[\\]a]", "]"),
            ("[[:digit:]_]", "7"),
            ("[a", "[a"),
            ("\\*", "*"),
        ] {
            assert!(excluded(pattern, name), "{pattern} {name}");
        }
    }

    #[test]
    fn test_does_not_match() {
        for (pattern, name) in [
            ("a", "ab"),
            ("a", "d/ba"),
            ("a", "A"),
            ("d/a", "d/x/a"),
            ("/a", "a"),
            ("./a", "a"),
            ("a/", "a/b"),
            ("**/a", "a"),
            ("*.o", "a.c"),
            ("", "/a"),
            ("[!a-c]", "b"),
            ("[[:upper:]]", "a"),
            ("[a", "a"),
            ("\\*", "a"),
        ] {
            assert!(!excluded(pattern, name), "{pattern} {name}");
        }
    }

    #[test]
    fn test_character_classes() {
        for (class, inside, outside) in [
            ("alnum", "aZ5é", "-_ "),
            ("alpha", "aZé", "5- "),
            ("blank", " \t", "\na"),
            ("cntrl", "\n\u{7f}", " a"),
            ("digit", "09", "a-"),
            ("graph", "a5!é", " \n"),
            ("lower", "azé", "A5"),
            ("print", "a5! ", "\n\u{7f}"),
            ("punct", "!-_~", "a5 "),
            ("space", " \t\n", "a_"),
            ("upper", "AZÉ", "a5"),
            ("xdigit", "09afAF", "gG-"),
        ] {
            let pattern = format!("x[[:{class}:]]");
            for (chars, expected) in [(inside, true), (outside, false)] {
                for c in chars.chars() {
                    assert_eq!(
                        excluded(&pattern, &format!("x{c}")),
                        expected,
                        "{class} {c:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_unknown_character_class() {
        for pattern in ["[[:word:]]", "[![:word:]]", "[[:word:]w]", "*[[:word:]]"] {
            for name in ["w", ":", "[w]", "[[:word:]]"] {
                assert!(!excluded(pattern, name), "{pattern} {name}");
            }
        }
    }

    #[test]
    fn test_invalid_utf8() {
        let name = to_chars(b"a\xff");
        for (pattern, expected) in [(&b"a\xff"[..], true), (b"a?", true), (b"a\xfe", false)] {
            let matched = glob_matches(&to_chars(pattern), &name);
            assert_eq!(matched, expected, "{pattern:?}");
        }
    }
}
