//! The rule text that decides which audio and subtitle tracks start ticked and in which order
//! they are saved. A rule is a list of steps separated by commas:
//!
//! * `+sel:COND` ticks the tracks that match, `-sel:COND` unticks them;
//! * `=N:COND` sets a track's sort weight to N, `+N:COND` and `-N:COND` add to or take from it
//!   (lighter tracks come first).
//!
//! `COND` is built from words joined with `|` (or), `&` (and), `!` (not) and brackets.

use crate::codecs::{Codec, Kind};

/// The facts about one track that a rule can ask about.
#[derive(Clone, Debug)]
pub struct Facts {
    pub kind: Kind,
    pub codec: Codec,
    pub lang: String,
    pub channels: u32,
    pub forced: bool,
    /// Commentary, descriptions for the blind and similar.
    pub special: bool,
    /// The only track of its kind in its language.
    pub single: bool,
    /// A mono or stereo track whose language also has a surround track.
    pub have_multi: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub selected: bool,
    pub weight: i64,
}

fn word(w: &str, f: &Facts, preferred: &str) -> Result<bool, String> {
    let audio = f.kind == Kind::Audio;
    let text = audio || f.kind == Kind::Subtitle;
    Ok(match w {
        "all" | "true" => true,
        "none" | "false" => false,
        "video" => f.kind == Kind::Video,
        "audio" => audio,
        "subtitle" => f.kind == Kind::Subtitle,
        "nolang" => text && f.lang.is_empty(),
        "favlang" => text && (preferred.is_empty() || crate::lang::normalize(preferred) == f.lang),
        "forced" => text && f.forced,
        "special" => text && f.special,
        "mono" => audio && f.channels == 1,
        "stereo" => audio && f.channels == 2,
        "multi" => audio && f.channels > 2,
        "lossy" => audio && !f.codec.is_lossless(),
        "lossless" => audio && f.codec.is_lossless(),
        // This version saves a layered stream whole and does not split its plain core out.
        "core" => false,
        "havecore" => audio && matches!(f.codec, Codec::DtsHdMa | Codec::DtsHdHr | Codec::TrueHd),
        "mvcvideo" => f.codec == Codec::Mvc,
        "single" => text && f.single,
        "havemulti" => audio && f.have_multi,
        other => {
            let code = crate::lang::normalize(other);
            if other.len() == 3 && !code.is_empty() {
                text && code == f.lang
            } else {
                return Err(format!("unknown word \"{other}\" in the selection rule"));
            }
        }
    })
}

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
    facts: &'a Facts,
    preferred: &'a str,
}

impl Parser<'_> {
    fn or(&mut self) -> Result<bool, String> {
        let mut v = self.and()?;
        while self.peek() == Some(b'|') {
            self.at += 1;
            let r = self.and()?;
            v = v || r;
        }
        Ok(v)
    }

    fn and(&mut self) -> Result<bool, String> {
        let mut v = self.not()?;
        while matches!(self.peek(), Some(b'&') | Some(b'*')) {
            self.at += 1;
            let r = self.not()?;
            v = v && r;
        }
        Ok(v)
    }

    fn not(&mut self) -> Result<bool, String> {
        match self.peek() {
            Some(b'!') | Some(b'~') => {
                self.at += 1;
                Ok(!self.not()?)
            }
            Some(b'(') => {
                self.at += 1;
                let v = self.or()?;
                if self.peek() != Some(b')') {
                    return Err("missing \")\" in the selection rule".into());
                }
                self.at += 1;
                Ok(v)
            }
            _ => {
                let start = self.at;
                while self.at < self.s.len()
                    && (self.s[self.at].is_ascii_alphanumeric() || self.s[self.at] == b'_')
                {
                    self.at += 1;
                }
                if start == self.at {
                    return Err("a word is missing in the selection rule".into());
                }
                let w = std::str::from_utf8(&self.s[start..self.at]).unwrap_or("");
                word(w, self.facts, self.preferred)
            }
        }
    }

    fn peek(&mut self) -> Option<u8> {
        while self.at < self.s.len() && self.s[self.at] == b' ' {
            self.at += 1;
        }
        self.s.get(self.at).copied()
    }
}

fn condition(text: &str, facts: &Facts, preferred: &str) -> Result<bool, String> {
    let mut p = Parser {
        s: text.as_bytes(),
        at: 0,
        facts,
        preferred,
    };
    let v = p.or()?;
    if p.peek().is_some() {
        return Err(format!(
            "unexpected text after \"{}\" in the selection rule",
            &text[..p.at]
        ));
    }
    Ok(v)
}

/// Splits on commas that are not inside brackets.
fn steps(rule: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0usize);
    for (i, c) in rule.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth <= 0 => {
                out.push(rule[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(rule[start..].trim());
    out
}

/// Runs a rule for one track that starts ticked or unticked, with weight 0.
pub fn apply_from(
    rule: &str,
    facts: &Facts,
    preferred: &str,
    start_ticked: bool,
) -> Result<Outcome, String> {
    let mut o = Outcome {
        selected: start_ticked,
        weight: 0,
    };
    for step in steps(rule) {
        if step.is_empty() {
            continue;
        }
        let (head, cond) = match step.find(':') {
            Some(i) => (&step[..i], &step[i + 1..]),
            // Without a colon, "+word" ticks and "-word" unticks.
            None => match step.as_bytes()[0] {
                b'+' => ("+sel", &step[1..]),
                b'-' => ("-sel", &step[1..]),
                _ => {
                    return Err(format!(
                        "cannot read the step \"{step}\" of the selection rule"
                    ))
                }
            },
        };
        let matched = condition(cond, facts, preferred)?;
        match head {
            "+sel" => {
                if matched {
                    o.selected = true;
                }
            }
            "-sel" => {
                if matched {
                    o.selected = false;
                }
            }
            _ => {
                let op = head.as_bytes().first().copied().unwrap_or(0);
                let n: i64 = head.get(1..).and_then(|x| x.parse().ok()).ok_or_else(|| {
                    format!("cannot read the step \"{step}\" of the selection rule")
                })?;
                if !matches!(op, b'+' | b'-' | b'=') {
                    return Err(format!(
                        "cannot read the step \"{step}\" of the selection rule"
                    ));
                }
                if matched {
                    match op {
                        b'=' => o.weight = n,
                        b'+' => o.weight += n,
                        _ => o.weight -= n,
                    }
                }
            }
        }
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const DEFAULT_RULE: &str =
        "-sel:all,+sel:(favlang|nolang),-sel:mvcvideo,=100:all,-10:favlang";

    /// Runs a rule for one track that starts ticked, with weight 0.
    fn apply(rule: &str, facts: &Facts, preferred: &str) -> Result<Outcome, String> {
        apply_from(rule, facts, preferred, true)
    }

    fn audio(lang: &str) -> Facts {
        Facts {
            kind: Kind::Audio,
            codec: Codec::Ac3,
            lang: lang.into(),
            channels: 6,
            forced: false,
            special: false,
            single: false,
            have_multi: false,
        }
    }

    #[test]
    fn default_rule_with_a_preferred_language() {
        assert_eq!(
            apply(DEFAULT_RULE, &audio("eng"), "eng").unwrap(),
            Outcome {
                selected: true,
                weight: 90
            }
        );
        assert_eq!(
            apply(DEFAULT_RULE, &audio("fre"), "eng").unwrap(),
            Outcome {
                selected: false,
                weight: 100
            }
        );
        assert_eq!(
            apply(DEFAULT_RULE, &audio(""), "eng").unwrap(),
            Outcome {
                selected: true,
                weight: 100
            }
        );
    }

    #[test]
    fn default_rule_without_a_preferred_language_keeps_everything() {
        assert_eq!(
            apply(DEFAULT_RULE, &audio("fre"), "").unwrap(),
            Outcome {
                selected: true,
                weight: 90
            }
        );
    }

    #[test]
    fn words_and_brackets() {
        let mut f = audio("ger");
        f.channels = 2;
        assert!(
            apply("-sel:all,+sel:(deu&stereo)", &f, "")
                .unwrap()
                .selected
        );
        assert!(
            !apply("-sel:all,+sel:(ger&!stereo)", &f, "")
                .unwrap()
                .selected
        );
        assert!(apply("-sel:all,+sel:lossy", &f, "").unwrap().selected);
        assert!(apply("+sel:bogusword", &f, "").is_err());
        assert!(apply("-sel:all,+sel:(eng|ger", &f, "").is_err());
    }
}
