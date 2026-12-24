//! Pure `Slack::MarkdownConverter` from `app/models/slack/markdown_converter.rb`.
use std::collections::HashMap;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const SOURCE_LIMIT: usize = 50_000;
const OMISSION: &str = "… (import truncated)";
/// Stands in for each link while emphasis is converted.
const SHIELD: char = '\u{1a}';
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Converted {
    pub markdown: String,
    pub truncated: bool,
    pub files_linked: usize,
}
struct Patterns {
    code: Regex,
    url: Regex,
    file_permalink: Regex,
    mail_label: Regex,
    mail: Regex,
    link_label: Regex,
    link: Regex,
    user: Regex,
    channel_label: Regex,
    channel: Regex,
    broadcast: Regex,
    subteam_label: Regex,
    subteam: Regex,
    date: Regex,
    shield_link: Regex,
    shield_url: Regex,
    bullet: Regex,
    skin: Regex,
}
static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    let re = |pattern| Regex::new(pattern).expect("constant Slack regexp");
    Patterns {
        code: re(r"(?s)```.*?```|`[^`\n]*`"),
        url: re(r"(?i)<https?://[^\s<>|]+(?:\|[^<>]*)?>|https?://[^\s<>`]+"),
        file_permalink: re(r"(?i)^<?https://(?:[a-z0-9-]+\.)+slack\.com/files/"),
        mail_label: re(r"<mailto:([^>|]+)\|([^>]+)>"),
        mail: re(r"<mailto:([^>]+)>"),
        link_label: re(r"<(https?://[^|>]+)\|([^>]+)>"),
        link: re(r"<(https?://[^>]+)>"),
        user: re(r"<@([A-Z0-9]+)(?:\|([^>]+))?>"),
        channel_label: re(r"<#[A-Z0-9]+\|([^>]+)>"),
        channel: re(r"<#([A-Z0-9]+)>"),
        broadcast: re(r"<!(here|channel|everyone)(?:\|[^>]+)?>"),
        subteam_label: re(r"<!subteam\^[A-Z0-9]+\|@?([^>]+)>"),
        subteam: re(r"<!subteam\^[A-Z0-9]+>"),
        date: re(r"<!date\^[^\s|>]+(?:\|([^>]*))?>"),
        shield_link: re(r"\x1a|\[[^\]\n]*\]\([^)\n]*\)"),
        shield_url: re(r"\x1a|https?://[^\s<>\]]+"),
        bullet: re(r"(?m)^([\t\n\r\x0b\x0c ]*)• "),
        skin: re(r"::skin-tone-[0-9]+"),
    }
});
fn text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => campfire_richtext::ruby::json_value_to_s(other),
    }
}
fn unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}
fn present(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.chars().all(char::is_whitespace),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
        _ => true,
    }
}
// Ruby String#strip removes ASCII space/control characters, rather than Unicode whitespace.
fn strip(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, '\0' | '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' '))
}
fn array(value: &Value) -> Vec<&Value> {
    match value {
        Value::Null => vec![],
        Value::Array(a) => a.iter().collect(),
        _ => vec![value],
    }
}
fn blank(s: &str) -> bool {
    s.chars().all(char::is_whitespace)
}

const SKIPPED: &[&str] = &[
    "channel_join",
    "channel_leave",
    "channel_topic",
    "channel_purpose",
    "channel_name",
    "channel_archive",
    "channel_unarchive",
    "group_join",
    "group_leave",
    "group_topic",
    "group_purpose",
    "group_name",
    "group_archive",
    "group_unarchive",
    "pinned_item",
    "bot_add",
    "bot_remove",
    "tombstone",
    "message_deleted",
    "huddle_thread",
];
pub(super) fn skipped(message: &Value, history: bool) -> bool {
    let subtype = message["subtype"].as_str().unwrap_or_default();
    SKIPPED.contains(&subtype) || (history && subtype == "thread_broadcast")
}

pub(super) fn edited_message(message: &Value) -> Option<&Value> {
    (message["subtype"] == "message_changed" && message["message"].is_object())
        .then(|| &message["message"])
}

/// Whether a history entry has message content the import writer would keep.
pub fn has_importable_content(original: &Value) -> bool {
    has_importable_content_for(original, true)
}

/// Whether an entry has message content the writer would keep in history or replies.
pub fn has_importable_content_for(original: &Value, history: bool) -> bool {
    let message = edited_message(original).unwrap_or(original);
    !skipped(message, history) && has_renderable_content(message)
}

pub(super) fn has_renderable_content(message: &Value) -> bool {
    try_convert(message, &HashMap::new())
        .is_ok_and(|converted| !converted.markdown.trim().is_empty())
}

fn strip_file_permalinks(text: &str) -> std::borrow::Cow<'_, str> {
    let mut code_spans = PATTERNS.code.find_iter(text).peekable();
    if code_spans.peek().is_some() {
        let mut stripped = String::new();
        let mut end = 0;
        for code in code_spans {
            stripped.push_str(&strip_prose_file_permalinks(&text[end..code.start()]));
            stripped.push_str(code.as_str());
            end = code.end();
        }
        stripped.push_str(&strip_prose_file_permalinks(&text[end..]));
        return stripped.into();
    }
    strip_prose_file_permalinks(text)
}

fn strip_prose_file_permalinks(text: &str) -> std::borrow::Cow<'_, str> {
    PATTERNS.url.replace_all(text, |capture: &Captures<'_>| {
        let link = capture.get(0).expect("matched URL").as_str();
        if PATTERNS.file_permalink.is_match(link) {
            if link.starts_with('<') {
                return String::new();
            }
            let end = link
                .trim_end_matches(['.', ',', ';', '!', '?', ')', ']', '}'])
                .len();
            return link[end..].to_owned();
        }
        link.to_owned()
    })
}

pub fn convert(message: &Value, users: &HashMap<String, String>) -> Converted {
    convert_with_display_names(message, users, &HashMap::new())
}

fn convert_with_display_names(
    message: &Value,
    users: &HashMap<String, String>,
    display_names: &HashMap<String, String>,
) -> Converted {
    let mut source = strip_file_permalinks(&unescape(&text(&message["text"]))).into_owned();
    let attachments: Vec<_> = array(&message["attachments"])
        .into_iter()
        .filter_map(|attachment| {
            let mut parts = Vec::new();
            for key in ["pretext", "text", "fallback"] {
                let unescaped = unescape(&text(&attachment[key]));
                let stripped = strip_file_permalinks(&unescaped);
                let part = strip(&stripped).to_owned();
                if !blank(&part) && !parts.contains(&part) {
                    parts.push(part);
                }
            }
            (!parts.is_empty()).then(|| parts.join("\n"))
        })
        .collect();
    if !attachments.is_empty()
        && (blank(strip(&source))
            || message["subtype"] == "bot_message"
            || present(&message["bot_id"]))
    {
        let mut parts = Vec::new();
        if !blank(strip(&source)) {
            parts.push(strip(&source).to_owned());
        }
        for quoted in attachments {
            parts.push(
                quoted
                    .split_inclusive('\n')
                    .map(|line| {
                        let line = strip(line);
                        if blank(line) {
                            ">".to_owned()
                        } else {
                            format!("> {line}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        source = parts.join("\n\n");
    }
    let mut markdown = String::new();
    let mut end = 0;
    for segment in PATTERNS.code.find_iter(&source) {
        markdown.push_str(&prose(&source[end..segment.start()], users, display_names));
        let code = segment.as_str();
        if let Some(body) = code.strip_prefix("```") {
            let body = body.strip_suffix("```").expect("matched closing fence");
            markdown.push_str("```");
            if !body.starts_with('\n') {
                markdown.push('\n');
            }
            markdown.push_str(body);
            if !body.is_empty() && !body.ends_with('\n') {
                markdown.push('\n');
            }
            markdown.push_str("```");
        } else {
            markdown.push_str(code);
        }
        end = segment.end();
    }
    markdown.push_str(&prose(&source[end..], users, display_names));
    if message["subtype"] == "me_message" && !blank(strip(&markdown)) {
        markdown = markdown
            .split_inclusive('\n')
            .map(|line| {
                if blank(strip(line)) {
                    line.to_owned()
                } else {
                    format!("*{}*", strip(line))
                }
            })
            .collect();
    }
    let truncated = markdown.chars().count() > SOURCE_LIMIT;
    if truncated {
        markdown = markdown
            .chars()
            .take(SOURCE_LIMIT - OMISSION.chars().count())
            .chain(OMISSION.chars())
            .collect();
    }
    Converted {
        markdown,
        truncated,
        files_linked: 0,
    }
}

/// The importer propagates Ruby access errors rather than dropping malformed fields.
pub fn try_convert(
    message: &Value,
    users: &HashMap<String, String>,
) -> Result<Converted, super::payload::Error> {
    try_convert_with_display_names(message, users, &HashMap::new())
}

pub(super) fn try_convert_with_display_names(
    message: &Value,
    users: &HashMap<String, String>,
    display_names: &HashMap<String, String>,
) -> Result<Converted, super::payload::Error> {
    let mut normalized = super::payload::fields(
        message,
        &["text", "attachments", "files", "subtype", "bot_id"],
    )?;
    for (field, keys) in [
        ("attachments", &["pretext", "text", "fallback"][..]),
        (
            "files",
            &[
                "name",
                "title",
                "permalink",
                "permalink_public",
                "url_private",
            ][..],
        ),
    ] {
        normalized[field] = Value::Array(
            super::payload::array(&normalized[field])
                .iter()
                .map(|v| super::payload::fields(v, keys))
                .collect::<Result<Vec<_>, _>>()?,
        );
    }
    Ok(convert_with_display_names(
        &normalized,
        users,
        display_names,
    ))
}
fn prose(
    s: &str,
    users: &HashMap<String, String>,
    display_names: &HashMap<String, String>,
) -> String {
    let p = &*PATTERNS;
    let s = p.mail_label.replace_all(s, "[$2](mailto:$1)");
    let s = p.mail.replace_all(&s, "$1");
    let s = p.link_label.replace_all(&s, "[$2]($1)");
    let s = p.link.replace_all(&s, "$1");
    let s = p.user.replace_all(&s, |c: &Captures<'_>| {
        if let Some(name) = users
            .get(&c[1])
            .filter(|name| !blank(name) && !name.contains(['[', ']', '\r', '\n']))
        {
            format!("@[{name}]")
        } else {
            let label = display_names
                .get(&c[1])
                .filter(|name| !blank(name) && !name.contains(['[', ']', '\r', '\n']))
                .map_or_else(|| c.get(2).map_or(&c[1], |m| m.as_str()), String::as_str);
            format!("@{label}")
        }
    });
    let s = p.channel_label.replace_all(&s, "#$1");
    let s = p.channel.replace_all(&s, "#$1");
    let s = p.broadcast.replace_all(&s, "@$1");
    let s = p.subteam_label.replace_all(&s, "@$1");
    let s = p.subteam.replace_all(&s, "@group");
    let s = p.date.replace_all(&s, "$1");
    let (s, links) = shield(&p.shield_link, &s);
    let (s, urls) = shield(&p.shield_url, &s);
    let s = emphasis(&s, b'*');
    let s = emphasis(&s, b'_');
    let s = emphasis(&s, b'~');
    let s = unshield(&unshield(&s, urls), links);
    let s = p.bullet.replace_all(&s, "$1- ");
    p.skin.replace_all(&s, "").into_owned()
}
/// Replaces every match with `SHIELD`, returning the matches in order. The patterns also match
/// `SHIELD` itself, so the nth one in the result always stands for the nth match, whatever the
/// text contained. `emphasis` neither drops, repeats nor reorders them.
fn shield(pattern: &Regex, s: &str) -> (String, Vec<String>) {
    let mut shielded = Vec::new();
    let s = pattern.replace_all(s, |c: &Captures<'_>| {
        shielded.push(c[0].to_owned());
        SHIELD.to_string()
    });
    (s.into_owned(), shielded)
}
fn unshield(s: &str, shielded: Vec<String>) -> String {
    let mut parts = s.split(SHIELD);
    let mut out = parts.next().unwrap_or_default().to_owned();
    for (link, part) in shielded.iter().zip(parts) {
        out.push_str(link);
        out.push_str(part);
    }
    out
}
// Linear scan with Ruby's lookaround boundaries. A rejected candidate resumes after its
// opening delimiter, so a later candidate sharing that closing delimiter is still considered.
fn emphasis(s: &str, delimiter: u8) -> String {
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut emitted = 0;
    let mut i = 0;
    // A shielded link counts as a word, so an underscore against it stays literal.
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == SHIELD as u8;
    while i < bytes.len() {
        if bytes[i] != delimiter
            || (i > 0
                && match delimiter {
                    b'*' => bytes[i - 1] == delimiter,
                    b'_' => word(bytes[i - 1]),
                    _ => false,
                })
        {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < bytes.len() && bytes[j] != delimiter && bytes[j] != b'\n' {
            j += 1;
        }
        if j > i + 1
            && j < bytes.len()
            && bytes[j] == delimiter
            && !(j + 1 < bytes.len()
                && match delimiter {
                    b'*' => bytes[j + 1] == delimiter,
                    b'_' => word(bytes[j + 1]),
                    _ => false,
                })
        {
            out.push_str(&s[emitted..i]);
            let marker = match delimiter {
                b'*' => "**",
                b'_' => "*",
                _ => "~~",
            };
            out.push_str(marker);
            out.push_str(&s[i + 1..j]);
            out.push_str(marker);
            i = j + 1;
            emitted = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&s[emitted..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slack_markdown_matches_rails_corpus_and_generated_vectors() {
        let corpus: Value =
            serde_json::from_str(include_str!("../../../../../vectors/slack/markdown.json"))
                .unwrap();
        let users = serde_json::from_value(corpus["users"].clone()).unwrap();
        for (index, entry) in corpus["cases"].as_array().unwrap().iter().enumerate() {
            let mut message = entry["message"].clone();
            if let Some(repeat) = entry.get("repeat") {
                message["text"] = Value::String(
                    repeat["unit"]
                        .as_str()
                        .unwrap()
                        .repeat(repeat["count"].as_u64().unwrap() as usize),
                );
            }
            let expected: Converted = serde_json::from_value(entry["expected"].clone()).unwrap();
            assert_eq!(
                convert(&message, &users),
                expected,
                "Rails vector {index}, message {message}"
            );
        }
    }
    #[test]
    fn slack_markdown_omits_file_links_and_filters_history_content() {
        let mut message = serde_json::json!({"subtype":"file_share", "files":[{"name":"spec.pdf","permalink":"https://example.slack.com/files/U/F/spec.pdf"}]});
        for text in ["", "see the plan"] {
            message["text"] = text.into();
            let converted = convert(&message, &HashMap::new());
            assert_eq!(converted.markdown, text);
            assert_eq!(converted.files_linked, 0);
            assert_eq!(has_importable_content(&message), !text.is_empty());
        }
        let edit = serde_json::json!({"subtype":"message_changed", "message":message});
        assert!(has_importable_content(&edit));
        message["subtype"] = "channel_join".into();
        assert!(!has_importable_content(&message));
        assert!(has_importable_content(
            &serde_json::json!({"attachments":[{"text":"quoted content"}]})
        ));
    }

    #[test]
    fn slack_markdown_strips_text_and_attachment_file_permalinks() {
        use serde_json::json;
        for file in [
            "<https://team.slack.com/files/U/F/spec.pdf|the spec>",
            "<https://team.slack.com/files/U/F/spec.pdf>",
            "https://team.slack.com/files/U/F/spec.pdf",
        ] {
            for message in [
                json!({"text":file}),
                json!({"attachments":[{"fallback":file}]}),
            ] {
                assert!(!has_importable_content(&message), "{message}");
            }
            let message = json!({"text": format!("Read {file} and <https://team.slack.com/archives/C|the thread>.")});
            assert_eq!(
                convert(&message, &HashMap::new()).markdown,
                "Read  and [the thread](https://team.slack.com/archives/C)."
            );
        }
        let message =
            json!({"text": "https://example.test/info?file=https://team.slack.com/files/U/F"});
        assert_eq!(convert(&message, &HashMap::new()).markdown, message["text"]);
    }

    #[test]
    fn slack_markdown_preserves_file_permalinks_inside_code() {
        let url = "https://team.slack.com/files/U/F/spec.pdf";
        let message = serde_json::json!({
            "text": format!("<{url}|File> Keep `{url}` and ```{url}```.")
        });
        assert_eq!(
            convert(&message, &HashMap::new()).markdown,
            format!(" Keep `{url}` and ```\n{url}\n```.")
        );
    }

    #[test]
    fn slack_markdown_keeps_text_that_resembles_a_link_placeholder() {
        // Links whose labels name each other's position, which must not expand into one another.
        let text: String = (0..8)
            .map(|index| {
                let label = format!("SMARTFIRESLACKLINK{}END\u{1a}", index + 1).repeat(4);
                format!("<https://example.com/{index}|{label}> ")
            })
            .collect();
        let expected: String = (0..8)
            .map(|index| {
                let label = format!("SMARTFIRESLACKLINK{}END\u{1a}", index + 1).repeat(4);
                format!("[{label}](https://example.com/{index}) ")
            })
            .collect();
        let converted = convert(&serde_json::json!({"text": text}), &HashMap::new());
        assert_eq!(converted.markdown, expected);

        for (text, expected) in [
            (
                "\u{1a} *a* <https://b.example|b> \u{1a}",
                "\u{1a} **a** [b](https://b.example) \u{1a}",
            ),
            (
                "https://a.example/<https://b.example|b_c_> _d_",
                "https://a.example/[b_c_](https://b.example) *d*",
            ),
            (
                "https://a.example/\u{1a}<https://b.example|b> <https://c.example|c>",
                "https://a.example/\u{1a}[b](https://b.example) [c](https://c.example)",
            ),
        ] {
            let converted = convert(&serde_json::json!({"text": text}), &HashMap::new());
            assert_eq!(converted.markdown, expected);
        }
    }

    #[test]
    fn slack_markdown_crafted_date_has_linear_runtime() {
        let start = std::time::Instant::now();
        let converted = convert(
            &serde_json::json!({"text": format!("<!date^{}", "!^".repeat(50_000))}),
            &HashMap::new(),
        );
        assert!(start.elapsed().as_secs_f64() < 0.5);
        assert!(converted.markdown.starts_with("<!date^!^"));
    }
}
