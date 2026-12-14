//! Suggested file names from a pattern such as `{NAME1}{-:CMNT1}{-:DT}{title:+DFLT}{_t:N2}`.
//!
//! A pattern is plain text with words in curly braces. A word is `{WORD}`, `{before:WORD}` or
//! `{before:WORD:otherwise}`. When the word has a value, `before` and the value are written;
//! `before` is left out while nothing has been written yet, so a name never starts with a
//! separator. When the word has no value, `otherwise` is written if it is given. `+WORD` has an
//! empty value when the word has a value, `-WORD` when it has none. A number word can end in one
//! digit for its width, as in `N2`. `DFLT` has a value only while nothing has been written, and
//! its `before` text is always written.

/// What is known about one title when its name is made.
#[derive(Default, Clone, Copy)]
pub struct NameFacts<'a> {
    /// The title's name; on a disc this is the disc's name.
    pub name: &'a str,
    /// A comment from the disc's own description, when there is one.
    pub comment: &'a str,
    /// When the title was recorded, as 14 digits (year, month, day, hour, minute, second).
    pub date_time: &'a str,
    /// The title's number in this program's list, starting at 0.
    pub index: usize,
    /// The playlist or file it comes from, such as `00800.mpls`.
    pub source: &'a str,
}

/// Longest name the pattern may produce, in bytes, before the ending is added.
pub const MAX_NAME_BYTES: usize = 378;

#[derive(Clone, PartialEq, Debug)]
enum Val {
    Missing,
    Text(String),
    /// The value of `DFLT`: empty, but its `before` text is written even at the start.
    Default,
}

struct Words {
    /// Word and value; `None` is a word that exists but has no value for this title.
    list: Vec<(String, Option<String>)>,
}

impl Words {
    fn get(&self, word: &str) -> Option<&Option<String>> {
        self.list.iter().find(|(k, _)| k == word).map(|(_, v)| v)
    }

    fn text(&mut self, word: &str, value: Option<String>) {
        self.list.push((word.to_string(), value));
    }

    /// A number word. Without a value it also gets a marker so that `WORD2` is quietly empty
    /// instead of a mistake.
    fn number(&mut self, word: &str, value: Option<String>) {
        match value {
            Some(v) => self.list.push((word.to_string(), Some(format!("#{v}")))),
            None => {
                self.list.push((word.to_string(), None));
                self.list.push((format!("{word}:"), None));
            }
        }
    }
}

/// Tidies a name for use in a file name. Level 0 swaps the characters a file name cannot hold,
/// level 1 also swaps `#` and `$` and straightens typographic quotes, level 2 also swaps spaces
/// and full stops. Runs of underscores become one and underscores at the end are dropped.
pub fn cleanse(text: &str, level: u8) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let n = c as u32;
        let refused = n < 0x20 || matches!(c, '*' | '/' | ';' | '?' | '\\');
        let mut c = if refused {
            '_'
        } else {
            match c {
                '|' => 'I',
                ':' => '-',
                '"' => '\'',
                other => other,
            }
        };
        if level >= 1 && (c == '#' || c == '$') {
            c = '_';
        }
        if level >= 2 && (c == ' ' || c == '.') {
            c = '_';
        } else if level >= 1 {
            c = match c {
                '\u{b7}' => '-',
                '\u{2018}' | '\u{2019}' | '\u{201b}' | '\u{2032}' | '\u{2033}' => '\'',
                other => other,
            };
        }
        if c == '_' && out.ends_with('_') {
            continue;
        }
        out.push(c);
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

fn words_for(f: &NameFacts) -> Words {
    let mut w = Words { list: Vec::new() };
    let levels = |text: &str| -> [Option<String>; 3] {
        if text.is_empty() {
            [None, None, None]
        } else {
            [
                Some(cleanse(text, 0)),
                Some(cleanse(text, 1)),
                Some(cleanse(text, 2)),
            ]
        }
    };
    let [n0, n1, n2] = levels(f.name);
    w.text("NAME", n0.clone());
    w.text("NAME0", n0);
    w.text("NAME1", n1);
    w.text("NAME2", n2);
    let [c0, c1, c2] = levels(f.comment);
    w.text("CMNT", c0.clone());
    w.text("CMNT0", c0);
    w.text("CMNT1", c1);
    w.text("CMNT2", c2);

    let dated = f.date_time.len() >= 14
        && f.date_time.is_char_boundary(14)
        && f.date_time[..14].bytes().all(|b| b.is_ascii_digit());
    let part = |from: usize, to: usize| {
        if dated {
            Some(f.date_time[from..to].to_string())
        } else {
            None
        }
    };
    w.text("DY", part(0, 4));
    w.text("DM", part(4, 6));
    w.text("DD", part(6, 8));
    w.text("TH", part(8, 10));
    w.text("TM", part(10, 12));
    w.text("TS", part(12, 14));
    w.text("DT", part(0, 14));

    let zero_based = format!("{:02}", f.index);
    let one_based = format!("{:02}", f.index + 1);
    w.number("AN", Some(zero_based.clone()));
    w.number(
        "N",
        if dated {
            None
        } else {
            Some(zero_based.clone())
        },
    );
    w.number("AM", Some(one_based.clone()));
    w.number("M", if dated { None } else { Some(one_based) });
    w.number(
        "AT",
        if f.index == 0 {
            None
        } else {
            Some(zero_based.clone())
        },
    );
    w.number(
        "T",
        if f.index == 0 || dated {
            None
        } else {
            Some(zero_based)
        },
    );

    let source = f.source.trim_start_matches('#');
    let source = source.split('.').next().unwrap_or("");
    let numeric = !source.is_empty() && source.bytes().all(|b| b.is_ascii_digit());
    w.number(
        "SN",
        if numeric {
            Some(source.to_string())
        } else {
            None
        },
    );
    w
}

fn lookup(words: &Words, word: &str, nothing_written: bool) -> Result<Val, ()> {
    let bytes = word.as_bytes();
    if bytes.is_empty() {
        return Err(());
    }
    if bytes[0] == b'+' || bytes[0] == b'-' {
        if bytes.len() < 2 || bytes[1] == b'+' || bytes[1] == b'-' {
            return Err(());
        }
        let inner = lookup(words, &word[1..], nothing_written)?;
        let yes = if inner == Val::Default {
            Val::Default
        } else {
            Val::Text(String::new())
        };
        let has_value = inner != Val::Missing;
        return Ok(if (bytes[0] == b'+') == has_value {
            if has_value {
                yes
            } else {
                Val::Text(String::new())
            }
        } else {
            Val::Missing
        });
    }
    if word == "DFLT" {
        return Ok(if nothing_written {
            Val::Default
        } else {
            Val::Missing
        });
    }
    if let Some(v) = words.get(word) {
        return Ok(match v {
            None => Val::Missing,
            Some(t) => Val::Text(t.strip_prefix('#').unwrap_or(t).to_string()),
        });
    }
    // Not a word as written: the last character may be a width for a number word.
    let last = bytes[bytes.len() - 1];
    if !(b'1'..=b'9').contains(&last)
        || bytes.len() < 2
        || bytes[bytes.len() - 2].is_ascii_digit()
        || !word.is_char_boundary(word.len() - 1)
    {
        return Err(());
    }
    let base = &word[..word.len() - 1];
    if words.get(&format!("{base}:")).is_some() {
        return Ok(Val::Missing);
    }
    let Some(Some(stored)) = words.get(base) else {
        return Err(());
    };
    let Some(digits) = stored.strip_prefix('#') else {
        return Err(());
    };
    let width = (last - b'0') as usize;
    let mut short = digits.trim_start_matches('0');
    if short.is_empty() && !digits.is_empty() {
        short = &digits[digits.len() - 1..];
    }
    Ok(Val::Text(if short.len() < width {
        format!("{short:0>width$}")
    } else {
        digits.to_string()
    }))
}

fn push_limited(out: &mut String, text: &str) {
    for c in text.chars() {
        if out.len() + c.len_utf8() > MAX_NAME_BYTES {
            return;
        }
        out.push(c);
    }
}

/// Fills in the pattern. On a mistake in the pattern, gives back what was written up to it.
pub fn expand(pattern: &str, facts: &NameFacts) -> Result<String, String> {
    let words = words_for(facts);
    let mut out = String::new();
    let mut rest = pattern;
    while !rest.is_empty() && out.len() < MAX_NAME_BYTES {
        let Some(open) = rest.find('{') else {
            push_limited(&mut out, rest);
            break;
        };
        push_limited(&mut out, &rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            return Err(out);
        };
        let inside = &after[..close];
        rest = &after[close + 1..];
        if inside.contains('{') {
            return Err(out);
        }
        let (before, word, otherwise) = match inside.find(':') {
            None => (None, inside, None),
            Some(first) => {
                let tail = &inside[first + 1..];
                match tail.find(':') {
                    None => (Some(&inside[..first]), tail, None),
                    Some(second) => (
                        Some(&inside[..first]),
                        &tail[..second],
                        Some(&tail[second + 1..]),
                    ),
                }
            }
        };
        let nothing_written = out.is_empty();
        let value = match lookup(&words, word, nothing_written) {
            Ok(v) => v,
            Err(()) => return Err(out),
        };
        let (text, is_default) = match value {
            Val::Text(t) => (t, false),
            Val::Default => (String::new(), true),
            Val::Missing => match otherwise {
                Some(o) => (o.to_string(), false),
                None => continue,
            },
        };
        if let Some(b) = before {
            if !nothing_written || is_default {
                push_limited(&mut out, b);
            }
        }
        push_limited(&mut out, &text);
    }
    if out.is_empty() {
        out.push_str("title");
    }
    Ok(out)
}

/// The suggested name for one title, without the `.mkv` ending. A pattern with a mistake in it
/// still gives a usable name that says so.
pub fn suggest(pattern: &str, facts: &NameFacts) -> String {
    match expand(pattern, facts) {
        Ok(name) => name,
        Err(mut so_far) => {
            while so_far.len() > MAX_NAME_BYTES - 20 {
                so_far.pop();
            }
            format!("{so_far}!pattern-mistake_t{:02}", facts.index)
        }
    }
}

/// Two titles must not share a name: a title whose name was already taken by an earlier one
/// gets `_t` and its two-digit number added.
pub fn make_unique(names: &mut [(usize, String)]) {
    let mut used = std::collections::HashSet::new();
    for (index, name) in names {
        if used.insert(name.to_lowercase()) {
            continue;
        }
        let base = format!("{name}_t{index:02}");
        *name = base.clone();
        let mut n = 2;
        while !used.insert(name.to_lowercase()) {
            *name = format!("{base}_{n}");
            n += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: &str = "{NAME1}{-:CMNT1}{-:DT}{title:+DFLT}{_t:N2}";

    fn facts<'a>(name: &'a str, index: usize) -> NameFacts<'a> {
        NameFacts {
            name,
            index,
            source: "00800.mpls",
            ..Default::default()
        }
    }

    #[test]
    fn default_pattern() {
        assert_eq!(suggest(DEFAULT, &facts("MY_DISC", 3)), "MY_DISC_t03");
        assert_eq!(suggest(DEFAULT, &facts("", 0)), "title_t00");
        assert_eq!(
            suggest(DEFAULT, &facts("A Film: Part 2", 12)),
            "A Film- Part 2_t12"
        );
        // A comment follows the name after a dash; alone it starts the name without one.
        let with_comment = NameFacts {
            name: "Film",
            comment: "Extras",
            index: 1,
            ..Default::default()
        };
        assert_eq!(suggest(DEFAULT, &with_comment), "Film-Extras_t01");
        let only_comment = NameFacts {
            comment: "Extras",
            index: 1,
            ..Default::default()
        };
        assert_eq!(suggest(DEFAULT, &only_comment), "Extras_t01");
        // With a recording time the running number has no value, so `_t` is left out too.
        let dated = NameFacts {
            name: "Cam",
            date_time: "20240131235958",
            index: 4,
            ..Default::default()
        };
        assert_eq!(suggest(DEFAULT, &dated), "Cam-20240131235958");
        assert_eq!(
            suggest("{DY}.{DM}.{DD} {TH}h{TM}m{TS}s{ #:AN}", &dated),
            "2024.01.31 23h59m58s #04"
        );
    }

    #[test]
    fn number_words() {
        let f = facts("X", 7);
        assert_eq!(suggest("{N}", &f), "07");
        // A width never shortens a number: the stored two digits stay.
        assert_eq!(suggest("{N1}", &f), "07");
        assert_eq!(suggest("{N3}", &f), "007");
        assert_eq!(suggest("{M2}", &f), "08");
        assert_eq!(suggest("{AN4}-{AM}", &f), "0007-08");
        assert_eq!(suggest("{NAME}{_t:T2}", &f), "X_t07");
        assert_eq!(suggest("{NAME}{_t:T2}", &facts("X", 0)), "X");
        assert_eq!(suggest("{NAME}{_:AT3}", &facts("X", 0)), "X");
        assert_eq!(suggest("{SN}", &f), "00800");
        assert_eq!(suggest("{SN2}", &f), "00800");
        assert_eq!(suggest("{SN7}", &f), "0000800");
        let zero = NameFacts {
            source: "00000.mpls",
            ..Default::default()
        };
        assert_eq!(suggest("{SN2}", &zero), "00");
        let file = NameFacts {
            source: "holiday.m2ts",
            ..Default::default()
        };
        assert_eq!(suggest("{clip:+DFLT}{-:SN}", &file), "clip");
        assert_eq!(suggest("{N12}", &f), "!pattern-mistake_t07");
    }

    #[test]
    fn tests_and_otherwise() {
        let named = facts("Disc", 2);
        let bare = facts("", 2);
        assert_eq!(suggest("{NAME1}{ extra:-CMNT}", &named), "Disc extra");
        assert_eq!(
            suggest("{NAME1}{ (:CMNT:no comment}", &named),
            "Disc (no comment"
        );
        assert_eq!(suggest("{NAME1:untitled}", &bare), "!pattern-mistake_t02");
        assert_eq!(suggest("{:NAME1:untitled}{_:M}", &bare), "untitled_03");
        // A separator is never written first.
        assert_eq!(suggest("{-:SN}", &bare), "00800");
        assert_eq!(suggest("{Show:+DFLT}{ s01e:M2}", &bare), "Show s01e03");
        assert_eq!(suggest("plain", &bare), "plain");
        assert_eq!(suggest("{+NAME}", &bare), "title");
    }

    #[test]
    fn mistakes_are_reported_in_the_name() {
        let f = facts("Disc", 5);
        assert_eq!(suggest("{NAME1}{WHAT}", &f), "Disc!pattern-mistake_t05");
        assert_eq!(suggest("{NAME1}{N2", &f), "Disc!pattern-mistake_t05");
        assert_eq!(suggest("{NAME3}", &f), "!pattern-mistake_t05");
        assert_eq!(suggest("{DY2}", &f), "!pattern-mistake_t05");
        assert_eq!(suggest("{++N}", &f), "!pattern-mistake_t05");
        assert_eq!(suggest("{}", &f), "!pattern-mistake_t05");
        assert_eq!(suggest("{a{b}}", &f), "!pattern-mistake_t05");
    }

    #[test]
    fn cleansing_levels() {
        assert_eq!(cleanse("a/b\\c*d?e;f", 0), "a_b_c_d_e_f");
        assert_eq!(cleanse("Who: \"Me\" | You", 0), "Who- 'Me' I You");
        assert_eq!(cleanse("A #1 $ale", 0), "A #1 $ale");
        assert_eq!(cleanse("A #1 $ale", 1), "A _1 _ale");
        assert_eq!(
            cleanse("It\u{2019}s 5\u{2032} \u{b7} ok", 0),
            "It\u{2019}s 5\u{2032} \u{b7} ok"
        );
        assert_eq!(
            cleanse("It\u{2019}s 5\u{2032} \u{b7} ok", 1),
            "It's 5' - ok"
        );
        assert_eq!(cleanse("Mr. Smith v1.0", 2), "Mr_Smith_v1_0");
        assert_eq!(cleanse("a//b__", 0), "a_b");
        assert_eq!(cleanse("_a\tb", 0), "_a_b");
        assert_eq!(cleanse("???", 1), "");
    }

    #[test]
    fn long_names_are_cut() {
        let long = "x".repeat(600);
        let name = suggest(DEFAULT, &facts(&long, 1));
        assert_eq!(name.len(), MAX_NAME_BYTES);
        let wide = "é".repeat(400);
        assert!(suggest("{NAME}", &facts(&wide, 1)).len() <= MAX_NAME_BYTES);
    }

    #[test]
    fn a_numbered_name_may_already_be_taken() {
        let mut names = [
            (0, "Film".into()),
            (1, "FILM_t02".into()),
            (2, "film".into()),
        ];
        make_unique(&mut names);
        assert_eq!(names[2].1, "film_t02_2");
    }

    #[test]
    fn shared_names_get_a_number() {
        let mut names = vec![
            (0, "Film".to_string()),
            (1, "film".to_string()),
            (2, "Other".to_string()),
        ];
        make_unique(&mut names);
        assert_eq!(names[0].1, "Film");
        assert_eq!(names[1].1, "film_t01");
        assert_eq!(names[2].1, "Other");
    }
}
