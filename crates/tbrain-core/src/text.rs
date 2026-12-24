//! Turning Chinese and English text into search terms.

pub(crate) fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}'
        | '\u{20000}'..='\u{2fa1f}' | '\u{30000}'..='\u{323af}' | '\u{3040}'..='\u{30ff}'
        | '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{ac00}'..='\u{d7af}')
}

fn americanize(word: &str) -> String {
    match word {
        "centre" => return "center".into(),
        "theatre" => return "theater".into(),
        "metre" => return "meter".into(),
        "catalogue" => return "catalog".into(),
        "grey" => return "gray".into(),
        // -our changes in this spelling family, while words like hour and sour retain it.
        "colour" | "favour" | "favourite" | "flavour" | "neighbour" | "behaviour" | "honour"
        | "humour" | "labour" | "odour" | "harbour" | "rumour" | "vapour" | "vigour" | "ardour"
        | "armour" | "clamour" | "glamour" | "parlour" | "saviour" | "splendour" | "valour" => {
            return word.replacen("our", "or", 1);
        }
        _ => {}
    }
    for (suffix, replacement) in [("ised", "ized"), ("ising", "izing"), ("ise", "ize")] {
        if word.len() >= 5 {
            if let Some(base) = word.strip_suffix(suffix) {
                return format!("{base}{replacement}");
            }
        }
    }
    if word.ends_with("lled") || word.ends_with("lling") {
        // British inflection doubles final l after an unstressed vowel in these forms.
        for root in [
            "travel", "cancel", "label", "model", "level", "signal", "channel", "fuel", "dial",
            "panel", "revel", "quarrel",
        ] {
            if let Some(suffix) = word.strip_prefix(root) {
                if matches!(suffix, "led" | "ling") {
                    return format!("{root}{}", &suffix[1..]);
                }
            }
        }
    }
    word.into()
}

fn strip_silent_e(mut word: String) -> String {
    let bytes = word.as_bytes();
    if bytes.len() >= 4
        && bytes.ends_with(b"e")
        && !matches!(bytes[bytes.len() - 2], b'a' | b'e' | b'i' | b'o' | b'u' | b'y')
    {
        word.pop();
    }
    word
}

pub(crate) fn english_stem(word: &str) -> String {
    let word = americanize(word);
    if word.len() < 4 || !word.bytes().all(|b| b.is_ascii_alphabetic()) {
        return word;
    }
    if let Some(base) = word
        .strip_suffix("ies")
        .or_else(|| word.strip_suffix("ied"))
    {
        if base.len() > 1 {
            return americanize(&format!("{base}y"));
        }
    }
    for suffix in ["ing", "ed"] {
        if let Some(base) = word
            .strip_suffix(suffix)
            .filter(|s| s.len() >= 2 && s.bytes().any(|b| b"aeiouy".contains(&b)))
        {
            let bytes = base.as_bytes();
            let stem = if bytes.len() > 2
                && bytes[bytes.len() - 2] == bytes[bytes.len() - 1]
                && b"bdgmnprt".contains(bytes.last().unwrap())
            {
                &base[..base.len() - 1]
            } else {
                base
            };
            return strip_silent_e(americanize(stem));
        }
    }
    let stem = if word.ends_with("ly") {
        &word[..word.len() - 2]
    } else if ["sses", "shes", "ches", "xes", "zes", "oes"]
        .iter()
        .any(|end| word.ends_with(end))
    {
        &word[..word.len() - 2]
    } else if word.ends_with('s') && !["ss", "us", "is"].iter().any(|end| word.ends_with(end)) {
        &word[..word.len() - 1]
    } else {
        &word
    };
    strip_silent_e(americanize(stem))
}

pub(crate) fn tokenize(text: &str, emit_joined_hyphens: bool, mut emit: impl FnMut(String, usize)) {
    let mut word_start = None;
    let mut prev_hyphen_word: Option<(usize, String)> = None;
    let mut previous_cjk = None;
    for (index, c) in text
        .char_indices()
        .chain(std::iter::once((text.len(), '\0')))
    {
        if c.is_ascii_alphanumeric() {
            word_start.get_or_insert(index);
            previous_cjk = None;
            continue;
        }
        if let Some(start) = word_start.take() {
            let word = text[start..index].to_ascii_lowercase();
            let stem = if stop_word(&word) {
                word.clone()
            } else {
                english_stem(&word)
            };
            emit(stem, start);
            if emit_joined_hyphens {
                if let Some((prev_start, prev_word)) = prev_hyphen_word.take() {
                    let joined = format!("{prev_word}{word}");
                    if joined.len() <= 24 && joined.bytes().all(|b| b.is_ascii_alphanumeric()) {
                        emit(english_stem(&joined), prev_start);
                    }
                }
                if c == '-' {
                    prev_hyphen_word = Some((start, word));
                }
            }
        } else if c != '-' {
            prev_hyphen_word = None;
        }
        if is_cjk(c) {
            emit(c.to_string(), index);
            if let Some(start) = previous_cjk {
                emit(text[start..index + c.len_utf8()].to_string(), start);
            }
            previous_cjk = Some(index);
        } else {
            previous_cjk = None;
        }
    }
}

pub(crate) fn stop_word(word: &str) -> bool {
    matches!(
        word,
        "a" | "an"
            | "the"
            | "and"
            | "or"
            | "but"
            | "if"
            | "to"
            | "of"
            | "in"
            | "on"
            | "for"
            | "as"
            | "at"
            | "by"
            | "from"
            | "with"
            | "about"
            | "into"
            | "it"
            | "is"
            | "be"
            | "am"
            | "are"
            | "was"
            | "were"
            | "been"
            | "being"
            | "that"
            | "this"
            | "these"
            | "those"
            | "he"
            | "she"
            | "they"
            | "we"
            | "you"
            | "i"
            | "me"
            | "my"
            | "your"
            | "our"
            | "them"
            | "their"
            | "his"
            | "her"
            | "do"
            | "did"
            | "does"
            | "have"
            | "has"
            | "had"
            | "can"
            | "could"
            | "will"
            | "would"
            | "should"
            | "what"
            | "which"
            | "when"
            | "where"
            | "who"
            | "how"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spelling_inflections_numbers_and_cjk_boundaries() {
        for (left, right) in [
            ("favourite", "favorite"),
            ("colours", "color"),
            ("neighbours", "neighbor"),
            ("flavour", "flavor"),
            ("organise", "organized"),
            ("organising", "organize"),
            ("centres", "center"),
            ("theatre", "theater"),
            ("metre", "meter"),
            ("catalogue", "catalog"),
            ("grey", "gray"),
            ("travelled", "travelling"),
            ("cancelled", "cancelling"),
            ("running", "run"),
            ("jogging", "jog"),
            ("shopping", "shop"),
            ("swimming", "swim"),
            ("planning", "planned"),
            ("getting", "get"),
            ("stopped", "stop"),
            ("dropped", "drop"),
            ("studies", "studied"),
            ("boxes", "box"),
            ("quickly", "quick"),
            ("baking", "bake"),
            ("baked", "bake"),
            ("rearranging", "rearrange"),
            ("purchased", "purchase"),
            ("purchasing", "purchase"),
            ("replaced", "replace"),
            ("upgraded", "upgrade"),
            ("updated", "update"),
            ("serviced", "service"),
            ("biking", "bikes"),
            ("living", "live"),
            ("moving", "move"),
        ] {
            assert_eq!(english_stem(left), english_stem(right), "{left} vs {right}");
        }
        for word in ["hour", "virus", "class", "axis", "32", "500", "2019"] {
            assert_eq!(english_stem(word), word);
        }
        let mut tokens = Vec::new();
        tokenize("图书 馆32用户", true, |term, position| {
            tokens.push((term, position))
        });
        assert_eq!(
            tokens
                .iter()
                .map(|(term, _)| term.as_str())
                .collect::<Vec<_>>(),
            ["图", "书", "图书", "馆", "32", "用", "户", "用户"]
        );
        assert_eq!(tokens[4].1, "图书 馆".len());
    }
}
