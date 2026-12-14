//! Language codes (ISO 639-2) and their English names.

const NAMES: &[(&str, &str)] = &[
    ("ara", "Arabic"),
    ("bul", "Bulgarian"),
    ("cat", "Catalan"),
    ("chi", "Chinese"),
    ("cze", "Czech"),
    ("dan", "Danish"),
    ("dut", "Dutch"),
    ("eng", "English"),
    ("est", "Estonian"),
    ("fin", "Finnish"),
    ("fre", "French"),
    ("ger", "German"),
    ("gre", "Greek"),
    ("heb", "Hebrew"),
    ("hin", "Hindi"),
    ("hrv", "Croatian"),
    ("hun", "Hungarian"),
    ("ice", "Icelandic"),
    ("ind", "Indonesian"),
    ("ita", "Italian"),
    ("jpn", "Japanese"),
    ("kor", "Korean"),
    ("lav", "Latvian"),
    ("lit", "Lithuanian"),
    ("may", "Malay"),
    ("nor", "Norwegian"),
    ("nob", "Norwegian Bokmål"),
    ("nno", "Norwegian Nynorsk"),
    ("per", "Persian"),
    ("pol", "Polish"),
    ("por", "Portuguese"),
    ("rum", "Romanian"),
    ("rus", "Russian"),
    ("slo", "Slovak"),
    ("slv", "Slovenian"),
    ("spa", "Spanish"),
    ("srp", "Serbian"),
    ("swe", "Swedish"),
    ("tam", "Tamil"),
    ("tel", "Telugu"),
    ("tha", "Thai"),
    ("tur", "Turkish"),
    ("ukr", "Ukrainian"),
    ("vie", "Vietnamese"),
    ("wel", "Welsh"),
    ("baq", "Basque"),
    ("glg", "Galician"),
    ("gle", "Irish"),
    ("lat", "Latin"),
    ("mac", "Macedonian"),
    ("alb", "Albanian"),
    ("arm", "Armenian"),
    ("geo", "Georgian"),
    ("ben", "Bengali"),
    ("urd", "Urdu"),
    ("fil", "Filipino"),
    ("yue", "Cantonese"),
    ("cmn", "Mandarin"),
    ("zxx", "No language"),
    ("mul", "Several languages"),
    ("und", "Undetermined"),
    ("qaa", "Original language"),
];

/// The codes that have two forms; discs may use either, MKV files use the second.
const TWO_FORMS: &[(&str, &str)] = &[
    ("deu", "ger"),
    ("fra", "fre"),
    ("zho", "chi"),
    ("nld", "dut"),
    ("ces", "cze"),
    ("ell", "gre"),
    ("isl", "ice"),
    ("mkd", "mac"),
    ("ron", "rum"),
    ("slk", "slo"),
    ("sqi", "alb"),
    ("hye", "arm"),
    ("eus", "baq"),
    ("mya", "bur"),
    ("cym", "wel"),
    ("fas", "per"),
    ("kat", "geo"),
    ("msa", "may"),
    ("mri", "mao"),
    ("bod", "tib"),
];

/// Lower-cases a code from a disc and brings it to the form MKV files use. Returns an empty
/// string when the disc gives no usable code.
pub fn normalize(code: &str) -> String {
    let c = code.trim().to_ascii_lowercase();
    if c.len() != 3 || !c.bytes().all(|b| b.is_ascii_lowercase()) {
        return String::new();
    }
    for (t, b) in TWO_FORMS {
        if c == *t {
            return (*b).to_string();
        }
    }
    c
}

pub fn name(code: &str) -> String {
    let c = normalize(code);
    if c.is_empty() {
        return String::new();
    }
    NAMES
        .iter()
        .find(|(k, _)| *k == c)
        .map(|(_, n)| (*n).to_string())
        .unwrap_or(c)
}

/// Every language the settings window offers, as (code, name), sorted by name.
pub fn all() -> Vec<(&'static str, &'static str)> {
    let mut v: Vec<_> = NAMES
        .iter()
        .copied()
        .filter(|(c, _)| !matches!(*c, "zxx" | "mul" | "und" | "qaa"))
        .collect();
    v.sort_by_key(|(_, n)| *n);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        assert_eq!(normalize("DEU"), "ger");
        assert_eq!(normalize("eng"), "eng");
        assert_eq!(normalize("\0\0\0"), "");
        assert_eq!(name("fra"), "French");
        assert_eq!(name("xyz"), "xyz");
    }
}
