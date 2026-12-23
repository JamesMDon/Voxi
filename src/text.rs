mod dictionary;

pub(crate) use dictionary::Pronunciations;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use regex::Regex;
use std::borrow::Cow;
use std::sync::LazyLock;

/// Optional text filters. None disables all of them; whitespace normalization and
/// XML escaping for SAPI always remain, since they keep speech input valid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FilterCategory {
    Cleanup,
    Pronunciation,
    Abbreviations,
    Emoji,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FilterOptions {
    cleanup: bool,
    pronunciation: bool,
    abbreviations: bool,
    emoji: bool,
}

impl FilterOptions {
    const CLEANUP_MASK: u8 = 1 << 0;
    const PRONUNCIATION_MASK: u8 = 1 << 1;
    const ABBREVIATIONS_MASK: u8 = 1 << 2;
    const EMOJI_MASK: u8 = 1 << 3;

    pub(crate) const ALL: Self = Self {
        cleanup: true,
        pronunciation: true,
        abbreviations: true,
        emoji: true,
    };

    pub(crate) const NONE: Self = Self {
        cleanup: false,
        pronunciation: false,
        abbreviations: false,
        emoji: false,
    };

    /// Unknown future bits are ignored, so older builds read newer settings safely.
    pub(crate) fn from_mask(mask: u8) -> Self {
        Self {
            cleanup: mask & Self::CLEANUP_MASK != 0,
            pronunciation: mask & Self::PRONUNCIATION_MASK != 0,
            abbreviations: mask & Self::ABBREVIATIONS_MASK != 0,
            emoji: mask & Self::EMOJI_MASK != 0,
        }
    }

    pub(crate) fn mask(self) -> u8 {
        [
            (self.cleanup, Self::CLEANUP_MASK),
            (self.pronunciation, Self::PRONUNCIATION_MASK),
            (self.abbreviations, Self::ABBREVIATIONS_MASK),
            (self.emoji, Self::EMOJI_MASK),
        ]
        .into_iter()
        .filter(|(enabled, _)| *enabled)
        .fold(0, |mask, (_, bit)| mask | bit)
    }

    pub(crate) fn label(self) -> &'static str {
        if self == Self::ALL {
            "All"
        } else if self == Self::NONE {
            "None"
        } else {
            "Custom"
        }
    }

    pub(crate) fn is_enabled(self, category: FilterCategory) -> bool {
        match category {
            FilterCategory::Cleanup => self.cleanup,
            FilterCategory::Pronunciation => self.pronunciation,
            FilterCategory::Abbreviations => self.abbreviations,
            FilterCategory::Emoji => self.emoji,
        }
    }

    pub(crate) fn toggled(self, category: FilterCategory) -> Self {
        let mut next = self;
        let flag = match category {
            FilterCategory::Cleanup => &mut next.cleanup,
            FilterCategory::Pronunciation => &mut next.pronunciation,
            FilterCategory::Abbreviations => &mut next.abbreviations,
            FilterCategory::Emoji => &mut next.emoji,
        };
        *flag = !*flag;
        next
    }
}

static MULTIPLICATION: LazyLock<Regex> = LazyLock::new(|| {
    // Match the whole chain so shared operands in 2*3*4 are handled together.
    // Horizontal whitespace keeps separate lines from becoming multiplication.
    Regex::new(
        r"(?:[0-9]+(?:\.[0-9]+)?|\.[0-9]+)(?:[\t ]*\*[\t ]*[+-]?(?:[0-9]+(?:\.[0-9]+)?|\.[0-9]+))+",
    )
    .expect("Voxi multiplication pattern must be valid")
});

static WEB_URL: LazyLock<Regex> = LazyLock::new(|| {
    // Keep the host search on the fast ASCII matcher, even in documents
    // containing emoji. Check Unicode word boundaries on actual hits below.
    Regex::new(
        r#"(?i-u:\b(?:(?:https?|ftp)://)?(?:www\.)?((?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+[a-z]{2,63})\b)(?::[0-9]+)?(?:[/?#](?:\\\||[^\s<>"'|])*)?"#,
    )
    .expect("Voxi web URL pattern must be valid")
});

static FILE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\bfile:///[a-z]:/(?:\\\||[^\s<>"'|])*"#)
        .expect("Voxi file URL pattern must be valid")
});

static AUTOLINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)<((?:https?|ftp|file)://[^<>\r\n]+)>")
        .expect("Voxi autolink pattern must be valid")
});

pub(crate) fn initialize() {
    LazyLock::force(&MULTIPLICATION);
    LazyLock::force(&WEB_URL);
    LazyLock::force(&FILE_URL);
    LazyLock::force(&AUTOLINK);
    dictionary::initialize();
}

fn url_suffix(url: &str) -> &str {
    // A Markdown delimiter may be followed immediately by emphasis or more
    // words. Preserve everything from the first unmatched closer onward.
    let mut depth = [0usize; 3];
    let mut end = url.len();
    for (offset, byte) in url.bytes().enumerate() {
        let index = match byte {
            b'(' | b')' => 0,
            b'[' | b']' => 1,
            b'{' | b'}' => 2,
            _ => continue,
        };
        if matches!(byte, b'(' | b'[' | b'{') {
            depth[index] += 1;
        } else if depth[index] == 0 {
            end = offset;
            break;
        } else {
            depth[index] -= 1;
        }
    }
    let body = url[..end].trim_end_matches(['.', ',', '!', '?', ';', ':', '。', '！', '？']);
    &url[body.len()..]
}

fn expand_multiplication(text: &str) -> Cow<'_, str> {
    MULTIPLICATION.replace_all(text, |captures: &regex::Captures<'_>| {
        captures[0]
            .split('*')
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" times ")
    })
}

// Markdown normally discards cells beyond the header width. For speech, keep
// the whole row, including unescaped pipes inside code such as `x || y`.
fn append_wide_row(result: &mut String, row: &str) {
    let mut cell = String::new();
    let mut finish_cell = |cell: &mut String| {
        if !cell.trim().is_empty() {
            result.push_str(cell.trim());
            result.push_str(", ");
        }
        cell.clear();
    };
    for (event, range) in Parser::new(row).into_offset_iter() {
        match event {
            Event::Text(value) if !row[range.clone()].contains('|') => cell.push_str(&value),
            Event::Text(value) => {
                // An escaped pipe can start a text event which also contains
                // the rest of the row. Only that first pipe is literal.
                let mut value = value.as_ref();
                if row[..range.start].ends_with('\\') && value.starts_with('|') {
                    cell.push('|');
                    value = &value[1..];
                }
                for (i, part) in value.split('|').enumerate() {
                    if i != 0 {
                        finish_cell(&mut cell);
                    }
                    cell.push_str(part);
                }
            }
            Event::Code(value) | Event::Html(value) | Event::InlineHtml(value) => {
                cell.push_str(&html_escape::decode_html_entities(&value));
            }
            _ => {}
        }
    }
    finish_cell(&mut cell);
}

fn markdown_text(text: &str) -> String {
    let protected = protect_markdown(text);
    let mut result = String::with_capacity(text.len());
    let mut row_start = 0;
    let mut cell_start = 0;
    let mut cell_end = 0;
    for (event, range) in Parser::new_ext(&protected, Options::ENABLE_TABLES).into_offset_iter() {
        match event {
            Event::Start(Tag::TableHead | Tag::TableRow) => {
                row_start = result.len();
                cell_end = range.start;
            }
            Event::Start(Tag::TableCell) => cell_start = result.len(),
            Event::End(TagEnd::TableCell) => {
                cell_end = range.end;
                if result.len() > cell_start {
                    result.push_str(", ");
                }
            }
            Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                if !protected[cell_end..range.end]
                    .trim_matches([' ', '|', '\r', '\n'])
                    .is_empty()
                {
                    result.truncate(row_start);
                    append_wide_row(&mut result, &protected[range]);
                }
                if result.ends_with(", ") {
                    result.truncate(result.len() - 2);
                }
                result.push('\n');
            }
            Event::Text(value) => result.push_str(&value),
            Event::Code(value) | Event::Html(value) | Event::InlineHtml(value) => {
                result.push_str(&html_escape::decode_html_entities(&value));
            }
            Event::SoftBreak | Event::HardBreak | Event::Rule | Event::End(TagEnd::Table) => {
                result.push('\n')
            }
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::CodeBlock) => {
                result.push_str("\n\n");
            }
            Event::End(TagEnd::Item) if !result.ends_with('\n') => {
                result.push('\n');
            }
            _ => {}
        }
    }
    result.truncate(result.trim_end_matches('\n').len());
    result
}

fn is_alignment_row(line: &str) -> bool {
    // Partial selections & fenced examples may contain a row without a header.
    if !line.contains('|') || line == ":-|" {
        return false;
    }
    let line = line.strip_prefix('|').unwrap_or(line);
    let line = line.strip_suffix('|').unwrap_or(line);
    line.split('|').all(|cell| {
        let cell = cell.trim();
        let cell = cell.strip_prefix(':').unwrap_or(cell);
        let dashes = cell.strip_suffix(':').unwrap_or(cell);
        !dashes.is_empty() && dashes.bytes().all(|b| b == b'-')
    })
}

// The Markdown parser decodes entities once more. Protect existing ampersands
// and encode the pipe in a standalone face so it can't become a cell boundary.
fn protect_markdown(text: &str) -> Cow<'_, str> {
    if !text.contains('&') && !text.contains(":|") {
        return Cow::Borrowed(text);
    }
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    for (pos, c) in text.char_indices() {
        match c {
            '&' => {
                result.push_str(&text[copied..pos]);
                result.push_str("&amp;");
                copied = pos + 1;
            }
            ':' if text[pos..].starts_with(":|") => {
                let before = text[..pos].chars().next_back();
                let after = text[pos + 2..].chars().next();
                result.push_str(&text[copied..pos]);
                if before.is_some_and(|c| !c.is_whitespace())
                    || after.is_some_and(|c| !c.is_whitespace())
                {
                    // Spaces before cell boundaries are valid in alignment rows.
                    result.push_str(": |");
                } else {
                    result.push_str(":&#124;");
                }
                copied = pos + 2;
            }
            _ => {}
        }
    }
    result.push_str(&text[copied..]);
    Cow::Owned(result)
}

// A regex that finds nothing borrows the input. Keep the existing allocation
// in that case, especially for long clipboard readings.
fn replace_if_changed(text: &mut String, transform: impl FnOnce(&str) -> Cow<'_, str>) {
    if let Cow::Owned(changed) = transform(text) {
        *text = changed;
    }
}

fn simplify_urls(text: &mut String) {
    if text.contains("://") {
        if text.contains('<') {
            replace_if_changed(text, |s| AUTOLINK.replace_all(s, "$1"));
        }
        if text.contains(":///") {
            replace_if_changed(text, |s| {
                FILE_URL.replace_all(s, |captures: &regex::Captures<'_>| {
                    format!("file{}", url_suffix(&captures[0]))
                })
            });
        }
    }
    // Skip the URL regex for ordinary sentence punctuation.
    if text.match_indices('.').any(|(i, _)| {
        text.as_bytes()
            .get(i + 1)
            .is_some_and(u8::is_ascii_alphabetic)
    }) {
        replace_if_changed(text, |s| {
            WEB_URL.replace_all(s, |captures: &regex::Captures<'_>| {
                let start = captures.get(0).unwrap().start();
                let end = captures.get(1).unwrap().end();
                if s[..start]
                    .chars()
                    .next_back()
                    .is_some_and(regex_syntax::is_word_character)
                    || s[end..]
                        .chars()
                        .next()
                        .is_some_and(regex_syntax::is_word_character)
                {
                    return captures[0].to_owned();
                }
                format!("{}{}", &captures[1], url_suffix(&captures[0]))
            })
        });
    }
}

fn is_noise_line(line: &str) -> bool {
    let line = line.trim();
    line.eq_ignore_ascii_case("Next Reply")
        || line.eq_ignore_ascii_case("View keyboard shortcuts")
        || line.eq_ignore_ascii_case("To view keyboard shortcuts, press question mark")
        || is_alignment_row(line)
}

fn normalize(text: &str) -> Cow<'_, str> {
    let mut result = String::new();
    let mut copied = 0;
    for (index, c) in text.char_indices() {
        let replacement = match c {
            '\r' | '\n' => continue,
            // NUL truncates SAPI input. Other XML 1.0 exclusions can make
            // Eva reject an entire reading, even when filters are disabled.
            '\0'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => ' ',
            c if c.is_ascii() => continue,
            '−' => '-',
            '\u{0085}' | '\u{2028}' | '\u{2029}' => '\n',
            c if c.is_whitespace() => ' ',
            _ => continue,
        };
        if copied == 0 {
            result.reserve(text.len());
        }
        result.push_str(&text[copied..index]);
        result.push(replacement);
        copied = index + c.len_utf8();
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    result.push_str(&text[copied..]);
    Cow::Owned(result)
}

pub(crate) fn to_plain_text(input: impl Into<String>, options: FilterOptions) -> String {
    with_pronunciations(input.into(), options, None)
}

pub(crate) fn with_pronunciations(
    mut text: String,
    options: FilterOptions,
    words: Option<&Pronunciations>,
) -> String {
    if options.cleanup && text.contains('&') {
        replace_if_changed(&mut text, html_escape::decode_html_entities);
    }
    replace_if_changed(&mut text, normalize);
    if options.cleanup {
        simplify_urls(&mut text);
    }
    // Before Markdown, so chains such as 2*3*4 aren't read as emphasis.
    if options.pronunciation && text.contains('*') {
        replace_if_changed(&mut text, expand_multiplication);
    }
    if options.cleanup {
        text = markdown_text(&text);
        if text.lines().any(is_noise_line) {
            text = text
                .split_inclusive('\n')
                .filter(|line| !is_noise_line(line))
                .collect();
        }
        if text.contains('*') {
            // Formatting or escaped stars can hide operands until Markdown is removed.
            if options.pronunciation {
                replace_if_changed(&mut text, expand_multiplication);
            }
            text.retain(|c| c != '*');
        }
    }
    dictionary::apply(&mut text, options, words);
    text
}

// Encode directly into SAPI's null-terminated UTF-16 buffer. Natural voices
// take plain text, while Eva requires XML with all user markup escaped.
pub(crate) fn speech_input(processed: &str, natural: bool) -> Vec<u16> {
    const OPEN: &str = "<speak version='1.0'>";
    const CLOSE: &str = "</speak>";
    let mut wide = Vec::with_capacity(processed.len() + OPEN.len() + CLOSE.len() + 1);
    if natural {
        wide.extend(processed.encode_utf16());
    } else {
        wide.extend(OPEN.encode_utf16());
        for unit in processed.encode_utf16() {
            match unit {
                0x26 => wide.extend("&amp;".encode_utf16()),
                0x3C => wide.extend("&lt;".encode_utf16()),
                0x3E => wide.extend("&gt;".encode_utf16()),
                0x22 => wide.extend("&quot;".encode_utf16()),
                0x27 => wide.extend("&apos;".encode_utf16()),
                _ => wide.push(unit),
            }
        }
        wide.extend(CLOSE.encode_utf16());
    }
    wide.push(0);
    wide
}

#[cfg(test)]
mod tests {
    use super::{FilterCategory, FilterOptions};

    fn to_sapi_xml(processed: &str) -> String {
        let mut wide = super::speech_input(processed, false);
        assert_eq!(wide.pop(), Some(0));
        String::from_utf16(&wide).unwrap()
    }

    #[test]
    fn both_inputs_preserve_unicode_with_one_terminator() {
        let text = "漢字 & 🦀 café";
        assert_eq!(
            super::speech_input(text, true),
            text.encode_utf16().chain(Some(0)).collect::<Vec<_>>()
        );
        assert_eq!(
            to_sapi_xml(text),
            "<speak version='1.0'>漢字 &amp; 🦀 café</speak>"
        );
    }

    fn preprocess_text(text: &str) -> String {
        super::to_plain_text(text, FilterOptions::ALL)
    }

    fn to_plain_text(text: &str) -> String {
        super::to_plain_text(text, FilterOptions::ALL)
    }

    #[test]
    fn no_filters_read_text_as_is_but_stays_xml_safe() {
        let raw = |text| super::to_plain_text(text, FilterOptions::NONE);
        assert_eq!(
            raw("AFAIK <ready> **2*3** https://example.com/a 😂"),
            "AFAIK <ready> **2*3** https://example.com/a 😂"
        );
        assert_eq!(raw("Tom &amp; Jerry"), "Tom &amp; Jerry");
        assert_eq!(raw("before\0after"), "before after");
        assert_eq!(raw("A\u{1}B\u{1f}C\u{fffe}D\u{ffff}E"), "A B C D E");
        assert_eq!(raw("|---|---:|---:|"), "|---|---:|---:|");
        assert_eq!(
            to_sapi_xml(&raw("AFAIK <ready> &")),
            "<speak version='1.0'>AFAIK &lt;ready&gt; &amp;</speak>"
        );
    }

    #[test]
    fn tables_keep_cell_content_without_spoken_alignment_markers() {
        for (input, expected) in [
            ("|---|---:|---:|---:|---:|---:|", ""),
            (
                "Before\r\n | :--- | :---: | ---: |\r\nAfter",
                "Before\nAfter",
            ),
            ("~~~\n|---|---:|---:|\n~~~", ""),
            ("Item | Price\n--- | ---:\nPen | $2", "Item, Price\nPen, $2"),
            (
                "| A | B | C |\n|---|:---:|---:|\n| 1 || 3 |",
                "A, B, C\n1, 3",
            ),
            (
                "|Voice|Speed|\r\n|---|---:|\r\n|**Guy**|2*3|\r\n|Eva|5|",
                "Voice, Speed\nGuy, 2 times 3\nEva, 5",
            ),
            (
                "|Link|Count|\n|---|---:|\n|https://example.org/a|42|",
                "Link, Count\nexample.org, 42",
            ),
            (
                "|Link|Count|\n|---|---:|\n|https://example.org/a\\|b|42|\n|file:///C:/a\\|b|6|",
                "Link, Count\nexample.org, 42\nfile, 6",
            ),
            (
                "|A|B|\n|---|---:|\n|[Guide](https://example.org/a)|6|\n\nEnd.",
                "A, B\nGuide, 6\n\nEnd.",
            ),
        ] {
            assert_eq!(to_plain_text(input), expected, "input: {input}");
        }
    }

    #[test]
    fn wider_table_rows_never_lose_the_last_cells_or_inline_code() {
        for (row, expected) in [
            ("| one | two | **three** |", "one, two, three"),
            ("| `x || y` | fallback |", "x || y, fallback"),
            ("| a \\| b | 2 | 3 |", "a | b, 2, 3"),
            ("| A | :| | B |", "A, :|, B"),
            ("one | two | three | four", "one, two, three, four"),
        ] {
            let markdown = format!("Before\n\n| A | B |\n|---|---:|\n{row}\n| 4 | 5 |\n\nAfter");
            assert_eq!(
                to_plain_text(&markdown),
                format!("Before\n\nA, B\n{expected}\n4, 5\n\nAfter")
            );
        }
    }

    #[test]
    fn only_standalone_straight_faces_reach_the_voice_with_cleanup() {
        for input in [
            ":|",
            ":-|",
            "I feel :| today",
            ":| okay",
            "yes :|",
            "a | b",
            "x || y",
            "a|---|b",
        ] {
            assert_eq!(to_plain_text(input), input);
        }
        assert_eq!(to_plain_text("Name:|value"), "Name: |value");
        assert_eq!(
            to_plain_text(
                "| Who | Face | Cost |\n|---|---:|---:|\n| Me | :| | 5 |\n| You | :\\| | 2 |"
            ),
            "Who, Face, Cost\nMe, :|, 5\nYou, :|, 2"
        );
        assert_eq!(to_plain_text("a :| :| b &amp; c"), "a :| :| b & c");
        assert_eq!(to_plain_text("x:| :|y"), "x: | : |y");
        assert_eq!(super::to_plain_text("x:|y", FilterOptions::NONE), "x:|y");
    }

    #[test]
    fn each_category_can_be_isolated() {
        let only = |category| FilterOptions::NONE.toggled(category);
        let text = "AFAIK Ghibli 😂 at https://example.com/a";
        assert_eq!(
            super::to_plain_text(text, only(FilterCategory::Cleanup)),
            "AFAIK Ghibli 😂 at example.com"
        );
        assert_eq!(
            super::to_plain_text(text, only(FilterCategory::Pronunciation)),
            "AFAIK Jiblee 😂 at https://example.com/a"
        );
        assert_eq!(
            super::to_plain_text(text, only(FilterCategory::Abbreviations)),
            "As far as I know Ghibli 😂 at https://example.com/a"
        );
        assert_eq!(
            super::to_plain_text(text, only(FilterCategory::Emoji)),
            "AFAIK Ghibli  Joy  at https://example.com/a"
        );
    }

    #[test]
    fn filter_options_label_presets_and_survive_the_settings_mask() {
        assert_eq!(FilterOptions::ALL.label(), "All");
        assert_eq!(FilterOptions::NONE.label(), "None");
        let custom = FilterOptions::ALL.toggled(FilterCategory::Emoji);
        assert_eq!(custom.label(), "Custom");
        assert!(!custom.is_enabled(FilterCategory::Emoji));
        assert_eq!(FilterOptions::from_mask(custom.mask()), custom);
        assert_eq!(FilterOptions::from_mask(0xFF), FilterOptions::ALL);
    }

    #[test]
    fn fr_expands_only_as_a_standalone_uppercase_word() {
        assert_eq!(preprocess_text("FR that works"), "For Real that works");
        assert_eq!(
            preprocess_text("Visit example.fr today"),
            "Visit example.fr today"
        );
        assert_eq!(preprocess_text("fr is lowercase"), "fr is lowercase");
    }

    #[test]
    fn ui_prompts_are_removed_only_from_their_own_line() {
        assert_eq!(preprocess_text("Hello\nNext Reply\nWorld"), "Hello\nWorld");
        assert_eq!(
            preprocess_text("Click Next Reply to continue"),
            "Click Next Reply to continue"
        );
    }

    #[test]
    fn removes_long_keyboard_shortcut_prompt_before_shorter_rule() {
        assert_eq!(
            preprocess_text("To view keyboard shortcuts, press question mark"),
            ""
        );
    }

    #[test]
    fn simplifies_modern_and_uppercase_urls() {
        assert_eq!(
            preprocess_text("See HTTPS://WWW.EXAMPLE.TECHNOLOGY/a?b=1 now"),
            "See EXAMPLE.TECHNOLOGY now"
        );
    }

    #[test]
    fn simplifies_windows_file_urls() {
        assert_eq!(
            preprocess_text("Open file:///C:/Users/James/note.txt"),
            "Open file"
        );
    }

    #[test]
    fn applies_dictionary_at_word_boundaries() {
        assert_eq!(
            preprocess_text("SEO and AFAIK"),
            "S-E-O and As far as I know"
        );
        assert_eq!(preprocess_text("freshness"), "freshness");
        assert_eq!(preprocess_text("❤️Ghibli"), " Heart Jiblee");
        assert_eq!(
            preprocess_text("àSEO SEO中 SEO\u{301} _SEO SEO4"),
            "àSEO SEO中 SEO\u{301} _SEO SEO4"
        );
        assert_eq!(
            preprocess_text("AeSop aes TODOS ToDo monetize"),
            "Ace-op Ace To Dos To Do Mahnetize"
        );
    }

    #[test]
    fn reads_not_equal_operator_as_a_complete_operator() {
        assert_eq!(
            preprocess_text("status != ready"),
            "status is not equal to ready"
        );
        assert_eq!(to_plain_text("a!=b"), "a is not equal to b");
        assert_eq!(
            to_sapi_xml(&to_plain_text("a != b")),
            "<speak version='1.0'>a is not equal to b</speak>"
        );
        assert_eq!(to_plain_text("a!==b"), "a is not strictly equal to b");
    }

    #[test]
    fn reads_numeric_multiplication_before_muting_asterisks() {
        for (input, expected) in [
            ("2*3", "2 times 3"),
            ("2 * 3", "2 times 3"),
            ("12\t*\t34", "12 times 34"),
            ("2*3*4*5", "2 times 3 times 4 times 5"),
            ("12.5 * 3.25", "12.5 times 3.25"),
            ("-2 * -3 * +4", "-2 times -3 times +4"),
            (".5*.25", ".5 times .25"),
            ("2\u{a0}*\u{202f}3", "2 times 3"),
            ("2 * −3", "2 times -3"),
            ("2&nbsp;*&nbsp;3", "2 times 3"),
            ("2&#x20;*&#32;3*4", "2 times 3 times 4"),
            ("**2** * **3**", "2 times 3"),
            (r"2\*3\*4", "2 times 3 times 4"),
            ("**2 * 3** & *4*", "2 times 3 & 4"),
        ] {
            assert_eq!(to_plain_text(input), expected, "input: {input}");
        }
        assert_eq!(
            to_sapi_xml(&to_plain_text("**2*3*4** & *ready*")),
            "<speak version='1.0'>2 times 3 times 4 &amp; ready</speak>"
        );
    }

    #[test]
    fn mutes_non_multiplication_asterisks_without_crossing_lines() {
        for (input, expected) in [
            ("*", ""),
            ("***", ""),
            ("*hello* **world**", "hello world"),
            ("* bullet\n* next", "bullet\nnext"),
            ("Note 2*", "Note 2"),
            ("a*b", "ab"),
            ("2**3", "23"),
            ("2\n* 3", "2\n\n3"),
            ("2 *\r\n3", "2 \n3"),
        ] {
            assert_eq!(to_plain_text(input), expected, "input: {input}");
        }
    }

    #[test]
    fn escapes_xml_before_wrapping_for_sapi() {
        assert_eq!(
            to_sapi_xml("A < B & C's \"quote\""),
            "<speak version='1.0'>A &lt; B &amp; C&apos;s &quot;quote&quot;</speak>"
        );
    }

    #[test]
    fn leaves_silence_to_the_shared_audio_queue() {
        assert_eq!(to_sapi_xml("Ready"), "<speak version='1.0'>Ready</speak>");
    }

    #[test]
    fn natural_voice_plain_text_keeps_dictionary_without_xml() {
        assert_eq!(to_plain_text("AFAIK <ready>"), "As far as I know <ready>");
    }

    #[test]
    fn simplifies_urls_without_swallowing_punctuation_or_following_words() {
        for (input, expected) in [
            (
                "See https://example.com/article. Next sentence.",
                "See example.com. Next sentence.",
            ),
            (
                "Open file:///C:/notes.txt then continue reading.",
                "Open file then continue reading.",
            ),
            ("Open file:///C:/My%20Notes.txt. Next.", "Open file. Next."),
            ("See (https://example.com/a).", "See (example.com)."),
            (
                "Visit https://example.com/a, then https://other.org/b!",
                "Visit example.com, then other.org!",
            ),
            (
                "https://example.com/?x=2*3. Continue.",
                "example.com. Continue.",
            ),
            ("Email james@example.com.", "Email james@example.com."),
            ("caféstore.com/path", "caféstore.com/path"),
            ("example.comé/path", "example.comé/path"),
            ("🔥https://example.com/記事 ok", " Fire example.com ok"),
            (
                "See https://example.com/a_(b). Next.",
                "See example.com. Next.",
            ),
            ("See (https://example.com/a_(b)).", "See (example.com)."),
            ("**[Guide](https://example.com/a)**", "Guide"),
            ("[Link](https://example.com/a_(b))today.", "Linktoday."),
            ("[Link](file:///C:/foo.txt)now", "Linknow"),
        ] {
            assert_eq!(to_plain_text(input), expected, "input: {input}");
        }
    }

    #[test]
    fn reads_markdown_content_and_link_labels_without_formatting() {
        for (input, expected) in [
            ("# Heading", "Heading"),
            ("#### Heading", "Heading"),
            ("__important__ & _clear_", "important & clear"),
            ("Read `hello_world` now.", "Read hello_world now."),
            ("[Read this](https://example.com/article)", "Read this"),
            ("[Read this](https://example.com/a_(b))", "Read this"),
            ("<https://example.com/a>", "example.com"),
            (
                "[**Useful** guide](https://example.com/a \"Title\")",
                "Useful guide",
            ),
            (
                "Read [guide][g].\n\n[g]: https://example.com/a",
                "Read guide.",
            ),
            (
                "## Heading\n\nFirst paragraph.\n\nSecond paragraph.",
                "Heading\n\nFirst paragraph.\n\nSecond paragraph.",
            ),
            (
                "```rust\nlet hello_world = 2*3;\n```",
                "let hello_world = 2 times 3;",
            ),
            ("snake_case C# F# #1", "snake_case C# F# #1"),
        ] {
            assert_eq!(to_plain_text(input), expected, "input: {input}");
        }
    }

    #[test]
    fn decodes_entities_once_without_turning_them_into_speech_commands() {
        for (input, expected) in [
            ("Tom &amp; Jerry &#x20; next", "Tom & Jerry   next"),
            ("A&nbsp;B &#169; &copy;", "A B © ©"),
            ("&amp;lt;ready&amp;gt;", "&lt;ready&gt;"),
            ("`Tom &amp; Jerry`", "Tom & Jerry"),
            ("&unknown; &#x110000;", "&unknown; &#x110000;"),
            ("before\0after", "before after"),
        ] {
            assert_eq!(to_plain_text(input), expected, "input: {input}");
        }
        assert_eq!(
            to_sapi_xml(&to_plain_text("&lt;silence msec='99999'/&gt;")),
            "<speak version='1.0'>&lt;silence msec=&apos;99999&apos;/&gt;</speak>"
        );
    }

    #[test]
    fn expands_complete_math_symbols_and_comparisons() {
        for (input, expected) in [
            ("2≤3", "2 is less than or equal to 3"),
            ("2 <= 3", "2 is less than or equal to 3"),
            ("4≥3", "4 is greater than or equal to 3"),
            ("4 >= 3", "4 is greater than or equal to 3"),
            ("2≠3", "2 is not equal to 3"),
            ("2≈3", "2 approximately 3"),
            ("2×3", "2 times 3"),
            ("6 ÷ 2", "6 divided by 2"),
            ("10 ± 5", "10 plus or minus 5"),
            ("2 &le; 3", "2 is less than or equal to 3"),
        ] {
            assert_eq!(to_plain_text(input), expected, "input: {input}");
        }
    }
}
