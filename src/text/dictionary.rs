use super::{FilterCategory, FilterOptions};
use aho_corasick::{AhoCorasick, MatchKind};
use std::sync::LazyLock;

// Prefer the longest literal at a given position, e.g. ToDos before ToDo.
// All built-in matches use the original input, never a previous replacement.
enum Scope {
    Word,
    Literal,
    Operator,
    UppercaseFr,
}

struct Rule(FilterCategory, &'static str, &'static str, Scope);

const RULES: &[Rule] = {
    use FilterCategory::*;
    use Scope::*;
    &[
        Rule(Pronunciation, "!==", " is not strictly equal to ", Operator),
        Rule(Pronunciation, "!=", " is not equal to ", Operator),
        Rule(Pronunciation, "<=", " is less than or equal to ", Operator),
        Rule(Pronunciation, "≤", " is less than or equal to ", Operator),
        Rule(
            Pronunciation,
            ">=",
            " is greater than or equal to ",
            Operator,
        ),
        Rule(
            Pronunciation,
            "≥",
            " is greater than or equal to ",
            Operator,
        ),
        Rule(Pronunciation, "≠", " is not equal to ", Operator),
        Rule(Pronunciation, "≈", " approximately ", Operator),
        Rule(Pronunciation, "×", " times ", Operator),
        Rule(Pronunciation, "÷", " divided by ", Operator),
        Rule(Pronunciation, "±", " plus or minus ", Operator),
        Rule(Emoji, "😭", " Sob ", Literal),
        Rule(Emoji, "😂", " Joy ", Literal),
        Rule(Emoji, "🔥", " Fire ", Literal),
        Rule(Emoji, "❤️", " Heart ", Literal),
        Rule(Emoji, "👍", " Thumbs up ", Literal),
        Rule(Emoji, "🎉", " Party ", Literal),
        Rule(Pronunciation, "Ableton", "Abelten", Word),
        Rule(Pronunciation, "AOC", "A.O.C.", Word),
        Rule(Pronunciation, "Aesop", "Ace-op", Word),
        Rule(Pronunciation, "Aes", "Ace", Word),
        Rule(Pronunciation, "Bastiat", "Bah-stee-aught", Word),
        Rule(Pronunciation, "Calendly", "Cal-endly", Word),
        Rule(Pronunciation, "Camus", "Camu", Word),
        Rule(Pronunciation, "Carrd", "Card", Word),
        Rule(Pronunciation, "Cerave", "CeraVee", Word),
        Rule(Pronunciation, "Conversion", "Convursion", Word),
        Rule(Pronunciation, "CopyQ", "CopyCue", Word),
        Rule(Pronunciation, "Cuck", "Cuhck", Word),
        Rule(Pronunciation, "Culinary", "Cullinary", Word),
        Rule(Pronunciation, "Chapo", "Chap-o", Word),
        Rule(Pronunciation, "Chatgpt", "ChatGPT", Word),
        Rule(Pronunciation, "DeSantis", "De-Santis", Word),
        Rule(Pronunciation, "DMing", "D-M-ing", Word),
        Rule(Pronunciation, "Doja", "Doeja", Word),
        Rule(Pronunciation, "Elgato", "El-got-o", Word),
        Rule(Pronunciation, "Fage", "Fa-yay", Word),
        Rule(Pronunciation, "Ghibli", "Jiblee", Word),
        Rule(Pronunciation, "Giga", "Gigga", Word),
        Rule(Pronunciation, "Github", "GitHub", Word),
        Rule(Pronunciation, "Glutes", "Glootes", Word),
        Rule(Pronunciation, "Goku", "Go-ku", Word),
        Rule(Pronunciation, "Hormozi", "Hormoezee", Word),
        Rule(Pronunciation, "Huberman", "Hewberman", Word),
        Rule(Pronunciation, "JavaScript", "Java-Script", Word),
        Rule(Pronunciation, "Joji", "Joegee", Word),
        Rule(Pronunciation, "Kasa", "Casa", Word),
        Rule(Pronunciation, "Kayfabe", "Kay-fabe", Word),
        Rule(Pronunciation, "Kimya", "Kim-ya", Word),
        Rule(Pronunciation, "Kobe", "Co-be", Word),
        Rule(Pronunciation, "LeadSynth.com", "LeadSynth dot com", Literal),
        Rule(Pronunciation, "Leevi", "Levy", Word),
        Rule(Pronunciation, "Leila", "Layla", Word),
        Rule(Pronunciation, "Livestream", "Lyevstream", Word),
        Rule(Pronunciation, "Monetiz", "Mahnetiz", Literal),
        Rule(Pronunciation, "Mozi", "Moezee", Word),
        Rule(Pronunciation, "Munger", "Mun-gir", Word),
        Rule(Pronunciation, "Pantone", "Pan-tone", Word),
        Rule(Pronunciation, "Paracord", "Parahcord", Word),
        Rule(Pronunciation, "PreCheck", "Pre-Check", Word),
        Rule(Pronunciation, "Rapport", "Rapore", Word),
        Rule(Pronunciation, "Rangeman", "Range-Man", Word),
        Rule(Pronunciation, "RevShare", "Rev-Share", Word),
        Rule(Pronunciation, "Schopenhauer", "Showpenhower", Word),
        Rule(Pronunciation, "Sneako", "Sneak-o", Word),
        Rule(Pronunciation, "Tiktok", "TikTok", Word),
        Rule(Pronunciation, "ToDos", "To Dos", Word),
        Rule(Pronunciation, "ToDo", "To Do", Word),
        Rule(Pronunciation, "Toup", "Tooop", Word),
        Rule(Pronunciation, "Upsell", "Up-sell", Word),
        Rule(Pronunciation, "Vegeta", "Veg-eatuh", Word),
        Rule(Pronunciation, "Webhook", "Web-hook", Word),
        Rule(Pronunciation, "Whitespace", "White-space", Word),
        Rule(Pronunciation, "Wordcel", "Wordcell", Word),
        Rule(Pronunciation, "Xmas", "Christmas", Word),
        Rule(Pronunciation, "Zherka", "Zerka", Word),
        Rule(Abbreviations, "AFAICT", "As far as I can tell", Word),
        Rule(Abbreviations, "AFAIK", "As far as I know", Word),
        Rule(Abbreviations, "IIRC", "If I recall correctly", Word),
        Rule(Abbreviations, "IMO", "In my opinion", Word),
        Rule(Abbreviations, "SEO", "S-E-O", Word),
        Rule(Abbreviations, "TBQH", "To be quite honest", Word),
        Rule(Abbreviations, "TBH", "To be honest", Word),
        Rule(Abbreviations, "YC", "Y-C", Word),
        Rule(Abbreviations, "FR", "For Real", UppercaseFr),
    ]
};

static DICTIONARY: LazyLock<AhoCorasick> = LazyLock::new(|| {
    AhoCorasick::builder()
        .ascii_case_insensitive(true)
        .match_kind(MatchKind::LeftmostLongest)
        .build(RULES.iter().map(|rule| rule.1))
        .expect("Voxi dictionary must be valid")
});

pub(super) fn initialize() {
    LazyLock::force(&DICTIONARY);
}

pub(super) fn apply(text: &mut String, options: FilterOptions) {
    if !options.pronunciation && !options.abbreviations && !options.emoji {
        return;
    }
    let mut result = String::new();
    let mut copied = 0;
    for found in DICTIONARY.find_iter(text.as_bytes()) {
        let Rule(category, phrase, replacement, scope) = &RULES[found.pattern().as_usize()];
        if !options.is_enabled(*category) {
            continue;
        }
        let (start, end) = (found.start(), found.end());
        if matches!(scope, Scope::Word | Scope::UppercaseFr) {
            // A replaced emoji can end in a Unicode word character (the
            // variation selector in ❤️). Its spoken form ends in a space.
            let before = if start == copied {
                result.chars().next_back()
            } else {
                text[..start].chars().next_back()
            };
            let after = text[end..].chars().next();
            if before.is_some_and(regex_syntax::is_word_character)
                || after.is_some_and(regex_syntax::is_word_character)
            {
                continue;
            }
            if matches!(scope, Scope::UppercaseFr)
                && (&text[start..end] != *phrase || before == Some('.') || after == Some('.'))
            {
                continue;
            }
        }
        if &text[start..end] == *replacement {
            continue;
        }
        if result.is_empty() {
            result.reserve(text.len());
        }
        let prefix = &text[copied..start];
        if matches!(scope, Scope::Operator) {
            result.push_str(prefix.trim_end_matches(' '));
            copied = text.len() - text[end..].trim_start_matches(' ').len();
        } else {
            result.push_str(prefix);
            copied = end;
        }
        result.push_str(replacement);
    }
    if copied != 0 {
        result.push_str(&text[copied..]);
        *text = result;
    }
}
