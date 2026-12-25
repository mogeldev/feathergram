//! Bold and the like: typed as signs around the text, sent and received as ranges.

use std::ops::Range;

use grammers_client::tl::enums::MessageEntity as Entity;
use grammers_client::tl::types;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Style {
    Bold,
    Italic,
    Strike,
    Underline,
    Code,
}

const PRE: &str = "```";
/// Longer signs first, "`" is also the start of "```".
const MARKS: [&str; 5] = [PRE, "`", "**", "__", "~~"];

/// Turns the signs into ranges. Signs that don't surround anything stay as they were typed.
pub fn parse(source: &str) -> (String, Vec<Entity>) {
    let (mut text, mut entities) = (String::new(), Vec::new());
    parse_into(source, &mut text, &mut entities);
    (text, entities)
}

fn parse_into(source: &str, text: &mut String, entities: &mut Vec<Entity>) {
    let mut rest = source;
    let mut before = None;
    while let Some(c) = rest.chars().next() {
        // Not inside words and addresses, such as 2**3 or a.b/__c__.
        let may_open = before.is_none_or(|c: char| c.is_whitespace() || "([{\"'*_~`".contains(c));
        let marked = MARKS.iter().filter(|_| may_open).find_map(|mark| {
            let inner = rest.strip_prefix(mark)?;
            let end = closing(inner, mark)?;
            Some((*mark, &inner[..end], &inner[end + mark.len()..]))
        });
        let Some((mark, inner, after)) = marked else {
            text.push(c);
            before = Some(c);
            rest = &rest[c.len_utf8()..];
            continue;
        };
        let (offset, index) = (utf16(text), entities.len());
        let mut language = "";
        match mark {
            PRE => {
                let code;
                (language, code) = block(inner);
                text.push_str(code);
            }
            "`" => text.push_str(inner),
            _ => parse_into(inner, text, entities),
        }
        let length = utf16(text) - offset;
        let entity = match mark {
            PRE => {
                let language = language.into();
                types::MessageEntityPre {
                    offset,
                    length,
                    language,
                }
                .into()
            }
            "`" => types::MessageEntityCode { offset, length }.into(),
            "**" => types::MessageEntityBold { offset, length }.into(),
            "__" => types::MessageEntityItalic { offset, length }.into(),
            _ => types::MessageEntityStrike { offset, length }.into(),
        };
        entities.insert(index, entity);
        before = mark.chars().last();
        rest = after;
    }
}

/// The language and the code between two "```".
fn block(content: &str) -> (&str, &str) {
    let named = |first: &str| {
        first
            .chars()
            .all(|c| c.is_alphanumeric() || "+-#".contains(c))
    };
    let (language, code) = match content.split_once('\n') {
        Some((first, code)) if named(first) => (first, code),
        _ => ("", content),
    };
    (language, code.strip_suffix('\n').unwrap_or(code))
}

/// Where the sign that ends `inner` is, if it is one and there is something to mark.
fn closing(inner: &str, mark: &str) -> Option<usize> {
    inner.match_indices(mark).map(|(i, _)| i).find(|&i| {
        let content = &inner[..i];
        if mark == PRE {
            return !block(content).1.trim().is_empty();
        }
        let touches = content.trim() == content && !content.is_empty();
        let ends = inner[i + mark.len()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric() && c != '/' && !mark.starts_with(c));
        touches && ends && !(mark == "`" && content.contains(['\n', '`']))
    })
}

/// The opposite of [`parse`], for editing. `None` if signs can't express the formatting.
pub fn unparse(text: &str, entities: &[Entity]) -> Option<String> {
    let mut spans: Vec<(Range<usize>, String, &str)> = Vec::new();
    let mut expected = Vec::new();
    for entity in entities {
        let (offset, length, open, close) = match entity {
            Entity::Bold(e) => (e.offset, e.length, "**".into(), "**"),
            Entity::Italic(e) => (e.offset, e.length, "__".into(), "__"),
            Entity::Strike(e) => (e.offset, e.length, "~~".into(), "~~"),
            Entity::Code(e) => (e.offset, e.length, "`".into(), "`"),
            Entity::Pre(e) => (
                e.offset,
                e.length,
                format!("{PRE}{}\n", e.language),
                "\n```",
            ),
            // Telegram finds these in the text by itself.
            Entity::Unknown(_)
            | Entity::Url(_)
            | Entity::Mention(_)
            | Entity::Hashtag(_)
            | Entity::BotCommand(_)
            | Entity::Email(_)
            | Entity::Phone(_)
            | Entity::Cashtag(_)
            | Entity::BankCard(_) => continue,
            _ => return None,
        };
        spans.push((range(text, offset, length), open, close));
        expected.push(entity);
    }
    spans.sort_by_key(|(range, ..)| (range.start, std::cmp::Reverse(range.end)));
    let mut source = String::new();
    let ends = text.char_indices().map(|(i, c)| (i, Some(c)));
    for (i, c) in ends.chain([(text.len(), None)]) {
        for (_, _, close) in spans.iter().rev().filter(|(range, ..)| range.end == i) {
            source += close;
        }
        for (_, open, _) in spans.iter().filter(|(range, ..)| range.start == i) {
            source += open;
        }
        source.extend(c);
    }
    // Anything that would not come back the same is left alone.
    let (back, found) = parse(&source);
    let same = found.len() == expected.len() && expected.iter().all(|e| found.contains(e));
    (back == text && same).then_some(source)
}

pub fn styles(text: &str, entities: &[Entity]) -> Vec<(Range<usize>, Style)> {
    let style = |entity: &Entity| {
        let (offset, length, style) = match entity {
            Entity::Bold(e) => (e.offset, e.length, Style::Bold),
            Entity::Italic(e) => (e.offset, e.length, Style::Italic),
            Entity::Strike(e) => (e.offset, e.length, Style::Strike),
            Entity::Underline(e) => (e.offset, e.length, Style::Underline),
            Entity::Code(e) => (e.offset, e.length, Style::Code),
            Entity::Pre(e) => (e.offset, e.length, Style::Code),
            _ => return None,
        };
        Some((range(text, offset, length), style))
    };
    entities.iter().filter_map(style).collect()
}

/// Puts the sign around the selected characters or takes it away. Returns the new selection.
pub fn toggle(text: &mut String, selected: Range<usize>, mark: &str) -> Range<usize> {
    let byte = |index| {
        text.char_indices()
            .nth(index)
            .map_or(text.len(), |(b, _)| b)
    };
    let (start, end) = (byte(selected.start), byte(selected.end));
    let marks = mark.chars().count();
    if text[..start].ends_with(mark) && text[end..].starts_with(mark) {
        text.replace_range(end..end + mark.len(), "");
        text.replace_range(start - mark.len()..start, "");
        return selected.start - marks..selected.end - marks;
    }
    text.insert_str(end, mark);
    text.insert_str(start, mark);
    selected.start + marks..selected.end + marks
}

fn utf16(text: &str) -> i32 {
    text.encode_utf16().count() as i32
}

/// Telegram counts text in UTF-16 units.
pub fn range(text: &str, offset: i32, length: i32) -> Range<usize> {
    let index = |utf16: i32| {
        let mut units = 0;
        for (index, c) in text.char_indices() {
            if units >= utf16 {
                return index;
            }
            units += c.len_utf16() as i32;
        }
        text.len()
    };
    let start = index(offset);
    start..index(offset.saturating_add(length)).max(start)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(source: &str) -> (String, Vec<(Range<usize>, Style)>) {
        let (text, entities) = parse(source);
        let styles = styles(&text, &entities);
        (text, styles)
    }

    #[test]
    fn signs_become_formatting() {
        use Style::*;
        assert_eq!(found("a **b** c"), ("a b c".into(), vec![(2..3, Bold)]));
        assert_eq!(
            found("🎄 **x __y__** ~~z~~"),
            (
                "🎄 x y z".into(),
                vec![(5..8, Bold), (7..8, Italic), (9..10, Strike)]
            )
        );
        // Nothing inside code is a sign.
        assert_eq!(found("`**a**`"), ("**a**".into(), vec![(0..5, Code)]));
        let (text, entities) = parse("```rust\nlet a = 1;\nlet b;\n```");
        assert_eq!(text, "let a = 1;\nlet b;");
        assert!(matches!(&entities[..], [Entity::Pre(e)] if e.language == "rust"));
        assert_eq!(
            found("```one line```"),
            ("one line".into(), vec![(0..8, Code)])
        );
    }

    #[test]
    fn ordinary_text_stays_as_typed() {
        for text in [
            "2**3**4",
            "a ** b ** c",
            "**",
            "****",
            "** a**",
            "**open",
            "snake__case__name",
            "`",
            "``",
            "```",
            "``````",
            "https://a.b/__c__/d",
            "https://a.b/__c__",
            "5 * 3 * 2",
            "~~",
            "a_b_c",
            "",
            "🎄",
            "`a\nb`",
        ] {
            assert_eq!(parse(text), (text.to_string(), vec![]), "{text}");
            assert_eq!(unparse(text, &[]).as_deref(), Some(text));
        }
    }

    #[test]
    fn editing_brings_the_signs_back() {
        for source in [
            "a **b** c",
            "🎄 **x __y__** ~~z~~",
            "**__both__**",
            "`**a**`",
            "```rust\nlet a;\n\nb\n```",
            "**a** **b**",
        ] {
            let (text, entities) = parse(source);
            let again = unparse(&text, &entities).unwrap_or_else(|| panic!("{source}"));
            assert_eq!(parse(&again), (text, entities), "{source}");
        }
        let spoiler = types::MessageEntitySpoiler {
            offset: 0,
            length: 1,
        }
        .into();
        assert_eq!(unparse("ab", &[spoiler]), None, "there is no sign for it");
        // These were sent as they are, editing would turn them into bold.
        assert_eq!(unparse("**a**", &[]), None);
        let middle = types::MessageEntityBold {
            offset: 1,
            length: 1,
        }
        .into();
        assert_eq!(unparse("abc", &[middle]), None);
    }

    #[test]
    fn toggling_twice_changes_nothing() {
        let mut text = String::from("äb cd");
        let selection = toggle(&mut text, 0..2, "**");
        assert_eq!((text.as_str(), selection.clone()), ("**äb** cd", 2..4));
        assert_eq!(toggle(&mut text, selection, "**"), 0..2);
        assert_eq!(text, "äb cd");
    }
}
