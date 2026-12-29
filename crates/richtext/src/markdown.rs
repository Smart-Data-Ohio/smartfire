//! `app/models/message/markdown.rb`. Rendering is DB-free: callers supply room members,
//! signed user attachment IDs, and the current icon catalog (including digested asset URLs).
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::sync::LazyLock;

use comrak::Options;
use comrak::arena_tree::NodeEdge;
use comrak::nodes::{AstNode, NodeValue};
use regex::Regex;

use crate::attachables::{self, Attachable, MENTION_CONTENT_TYPE, MentionUser, RenderContext};
use crate::content::{Content, attachment_nodes};
use crate::dom::{Dom, MAX_TREE_DEPTH, NodeId, ParseError};
use crate::ruby::{is_blank, strip};
use crate::sanitizer::{self, ATTACHMENT_ATTRIBUTES, SafeList};
use crate::{Error, storage_path, uri};

pub const SOURCE_LIMIT: usize = 50_000;
pub const MARKDOWN_TAGS: &[&str] = &[
    "a",
    "blockquote",
    "br",
    "code",
    "del",
    "em",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "input",
    "li",
    "ol",
    "p",
    "pre",
    "span",
    "strong",
    "table",
    "tbody",
    "td",
    "th",
    "thead",
    "tr",
    "ul",
];
pub const MARKDOWN_ATTRIBUTES: &[&str] = &[
    "align",
    "checked",
    "class",
    "data-spoiler",
    "data-group-mention",
    "disabled",
    "href",
    "loading",
    "rel",
    "start",
    "target",
    "title",
    "type",
];
pub const ALLOWED_CLASSES: &[&str] = &[
    "contains-task-list",
    "markdown-body",
    "spoiler",
    "task-list-item",
];
const BLOCK_TAGS: &[&str] = &[
    "blockquote",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "li",
    "ol",
    "p",
    "pre",
    "table",
    "tr",
    "ul",
];
/// The words that mention a group, in any case (only lowercase ones do).
macro_rules! group_words {
    () => {
        "(?i:channel|here|everyone|agents|humans|myagents)"
    };
}
static MENTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"@\[([^\[\]\r\n]+)\]|<@([1-9][0-9]*)>|@",
        group_words!(),
        r"\b"
    ))
    .unwrap()
});
static PERSON_MENTION_START_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@\[|<@[0-9]").unwrap());
static GROUP_MENTION_LEFT_WORD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\w@]$").unwrap());
/// The start of an email address whose local part ends in punctuation (`support-@here.com`).
static EMAIL_LOCAL_END_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[.!#$%&'*+/=?^`{|}~\-]$").unwrap());
static EMAIL_DOMAIN_REST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_\-]*\.[A-Za-z0-9]").unwrap());
/// The start of a link without its scheme. Its path may go on with an `@` after any `/`
/// (`youtube.com/@here`).
static BARE_LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9\-]\.[A-Za-z]{2,}(?::[0-9]+)?/").unwrap());
static SHORTCODE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":([a-z0-9_]+):").unwrap());
static ICON_ALT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^:([a-z0-9_]+):$").unwrap());
static LANGUAGE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^language-[a-zA-Z0-9_+#.\-]+$").unwrap());
static AVATAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/users/[^/?#]+/avatar(?:[?#]|$)").unwrap());
static EMOJI_ALIASES: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/gemoji-4.1.0.json"))
        .expect("Ruby-generated gemoji alias table")
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Icon {
    Brand {
        name: String,
        title: String,
        url: Option<String>,
    },
    Custom {
        name: String,
        title: String,
        url: String,
    },
    Emoji(String),
}

pub trait IconResolver {
    /// Mirrors `Icons.find`: brand aliases, then workspace icons, then gemoji aliases.
    fn find(&self, name: &str) -> Option<Icon>;
}

/// Brand entries include aliases pointing to the canonical record. URLs come from the asset
/// system; workspace URLs use `/icons/:name`. Unicode aliases are generated from gemoji 4.1.0.
#[derive(Debug, Default)]
pub struct IconCatalog {
    pub brands: HashMap<String, Icon>,
    pub custom: HashMap<String, Icon>,
}
impl IconResolver for IconCatalog {
    fn find(&self, name: &str) -> Option<Icon> {
        let key = name.trim().to_lowercase();
        self.find_normalized(&key)
    }
}
impl IconCatalog {
    /// WS8br model-validation seam: Room has already applied Ruby's ASCII String#strip
    /// and downcase. Resolve that exact storage key without Unicode-trimming it again.
    /// The existing markdown entry point retains its behavior and all owner internals.
    pub fn find_normalized(&self, key: &str) -> Option<Icon> {
        self.brands
            .get(key)
            .or_else(|| self.custom.get(key))
            .cloned()
            .or_else(|| EMOJI_ALIASES.get(key).map(|raw| Icon::Emoji(raw.clone())))
    }
}

pub struct RoomMember {
    pub user: MentionUser,
    pub active: bool,
}

pub trait MentionResolver {
    /// Exactly one active member of the current room with this exact, case-sensitive name.
    fn unique_active_member(&self, name: &str) -> Option<MentionUser>;
    /// An active member of the current room with this stable user id.
    fn active_member(&self, _id: i64) -> Option<MentionUser> {
        None
    }
}
impl MentionResolver for &[RoomMember] {
    fn unique_active_member(&self, name: &str) -> Option<MentionUser> {
        let mut matches = self.iter().filter(|m| m.active && m.user.name == name);
        let first = matches.next()?;
        matches.next().is_none().then(|| first.user.clone())
    }
    fn active_member(&self, id: i64) -> Option<MentionUser> {
        self.iter()
            .find(|m| m.active && m.user.id == id)
            .map(|m| m.user.clone())
    }
}
impl<F: Fn(&str) -> Option<MentionUser>> MentionResolver for F {
    fn unique_active_member(&self, name: &str) -> Option<MentionUser> {
        self(name)
    }
}

pub fn markdown_allowlist() -> SafeList {
    SafeList {
        tags: MARKDOWN_TAGS.to_vec(),
        attributes: MARKDOWN_ATTRIBUTES.to_vec(),
    }
}
pub fn presentation_allowlist() -> SafeList {
    let mut tags = MARKDOWN_TAGS.to_vec();
    tags.extend([
        "action-text-attachment",
        "div",
        "figure",
        "figcaption",
        "img",
        "span",
    ]);
    let mut attributes = MARKDOWN_ATTRIBUTES.to_vec();
    attributes.extend(ATTACHMENT_ATTRIBUTES);
    attributes.extend([
        "alt",
        "aria-hidden",
        "data-user-id",
        "draggable",
        "height",
        "src",
        "width",
    ]);
    SafeList { tags, attributes }
}

/// The validation boundary in `Message#render_markdown_body` counts Unicode characters, not bytes.
/// The source is never truncated. Rails validates blank source separately, considering attachments.
pub fn render(
    source: &str,
    mentions: &dyn MentionResolver,
    icons: &dyn IconResolver,
) -> Result<String, Error> {
    render_with_limit(source, SOURCE_LIMIT, mentions, icons)
}

/// Renders Markdown with a caller-chosen character limit (for example, shared channel docs up to
/// 64 KiB).
pub fn render_with_limit(
    source: &str,
    char_limit: usize,
    mentions: &dyn MentionResolver,
    icons: &dyn IconResolver,
) -> Result<String, Error> {
    if source.chars().count() > char_limit {
        return Err(Error::SourceTooLong);
    }
    let (protected, tokens, pattern) = protect_mentions(source);
    let (mut dom, root) = render_dom(&protected)?;
    if let Some(pattern) = &pattern {
        restore_mentions(&mut dom, root, &tokens, pattern, mentions);
    }
    settle_storage_images(&mut dom, root);
    expand_shortcodes(&mut dom, root, icons);
    Ok(dom.to_html(root))
}

fn render_dom(protected: &str) -> Result<(Dom, NodeId), Error> {
    let mut options = Options::default();
    options.extension.autolink = true;
    options.extension.spoiler = true;
    options.extension.strikethrough = true;
    options.extension.table = true;
    options.extension.tagfilter = true;
    options.extension.tasklist = true;
    // Commonmarker Config::OPTIONS defaults (not comrak's defaults), overridden by our Ruby.
    options.parse.default_info_string = Some(String::new());
    options.render.width = 80;
    options.render.escaped_char_spans = true;
    options.render.r#unsafe = false;
    options.render.hardbreaks = false;
    options.render.github_pre_lang = false;
    let protected = end_autolinks_at_spoilers(protected, &options);
    let arena = comrak::Arena::new();
    let doc = comrak::parse_document(&arena, &protected, &options);
    if deeper_than(doc, 2 * MAX_TREE_DEPTH) {
        return Err(Error::Parse(ParseError::TreeDepthExceeded));
    }
    let softbreak_marker = replace_softbreaks(doc, &protected);
    let storage_images = replace_storage_images(doc, &protected);
    let mut html = String::new();
    comrak::format_html(doc, &options, &mut html).expect("formatting into String cannot fail");
    let safe = sanitizer::sanitize(&html, &markdown_allowlist()).map_err(Error::Parse)?;
    let mut dom = Dom::new();
    let root = dom.parse_fragment(&safe).map_err(Error::Parse)?;
    if let Some(marker) = softbreak_marker {
        restore_softbreaks(&mut dom, root, &marker);
    }
    constrain_generated_markup(&mut dom, root);
    if let Some((marker, images)) = storage_images {
        restore_storage_images(&mut dom, root, &marker, &images);
    }
    Ok((dom, root))
}

/// Whether the document nests nodes more than `limit` deep. Nearly every node that holds others
/// is an element in the HTML, so a document twice as deep as the HTML may be can't render.
fn deeper_than<'a>(root: &'a AstNode<'a>, limit: usize) -> bool {
    let mut depth = 0;
    root.traverse().any(|edge| {
        match edge {
            NodeEdge::Start(_) => depth += 1,
            NodeEdge::End(_) => depth -= 1,
        }
        depth > limit
    })
}

/// A random word starting with `name` that `source` doesn't hold, so a user can't forge it.
fn absent_marker(name: &str, source: &str) -> String {
    loop {
        let bytes: [u8; 12] = rand::random();
        let hex = bytes
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<String>();
        let candidate = format!("{name}{hex}");
        if !source.contains(&candidate) {
            return candidate;
        }
    }
}

/// Replaces Comrak `SoftBreak` nodes (single newlines in paragraphs) with a unique text marker so
/// they become `<br>` without Comrak's trailing formatting `\n`, keeping `plain_text` and
/// `legacy_markdown` exact while leaving explicit `LineBreak` nodes (`  \n` / `\\\n`) untouched.
fn replace_softbreaks<'a>(root: &'a AstNode<'a>, source: &str) -> Option<String> {
    let softbreaks: Vec<_> = root
        .descendants()
        .filter(|node| {
            matches!(node.data().value, NodeValue::SoftBreak)
                && !node
                    .ancestors()
                    .any(|ancestor| matches!(ancestor.data().value, NodeValue::Image(_)))
        })
        .collect();
    if softbreaks.is_empty() {
        return None;
    }
    let marker = absent_marker("SMARTFIRESOFTBREAK", source);
    for node in softbreaks {
        node.data_mut().value = NodeValue::Text(marker.clone().into());
    }
    Some(marker)
}

fn restore_softbreaks(dom: &mut Dom, root: NodeId, marker: &str) {
    for node in dom.descendants(root) {
        let Some(text) = dom.text(node) else {
            continue;
        };
        if !text.contains(marker) {
            continue;
        }
        let text = text.to_owned();
        let mut replacements = Vec::new();
        for (index, part) in text.split(marker).enumerate() {
            if index > 0 {
                replacements.push(dom.create_element("br", &[]));
            }
            if !part.is_empty() {
                replacements.push(dom.create_text(part));
            }
        }
        dom.replace_with_nodes(node, &replacements);
    }
}

struct StorageImage {
    url: String,
    alt: String,
}

/// Replaces images of files in an agent's storage with a unique text marker, as
/// `replace_softbreaks` does. Every other image stays for the sanitizer, which drops them all.
fn replace_storage_images<'a>(
    root: &'a AstNode<'a>,
    source: &str,
) -> Option<(String, Vec<StorageImage>)> {
    let nodes: Vec<_> = root
        .descendants()
        .filter(|node| {
            matches!(&node.data().value, NodeValue::Image(link)
                if storage_path::parse_url(&link.url).is_some())
                && !node
                    .ancestors()
                    .skip(1)
                    .any(|ancestor| matches!(ancestor.data().value, NodeValue::Image(_)))
        })
        .collect();
    if nodes.is_empty() {
        return None;
    }
    let marker = absent_marker("SMARTFIRESTORAGEIMAGE", source);
    let mut images = Vec::with_capacity(nodes.len());
    for node in nodes {
        let url = match &node.data().value {
            NodeValue::Image(link) => link.url.clone(),
            _ => unreachable!("only images were collected"),
        };
        let alt = image_alt(node);
        for child in node.children().collect::<Vec<_>>() {
            child.detach();
        }
        node.data_mut().value = NodeValue::Text(format!("{marker}{}END", images.len()).into());
        images.push(StorageImage { url, alt });
    }
    Some((marker, images))
}

/// An image's description, read as plain text. As in `plain_node`, a spoiler shows as the word.
fn image_alt<'a>(node: &'a AstNode<'a>) -> String {
    node.children()
        .map(|child| match &child.data().value {
            NodeValue::Text(text) => text.to_string(),
            NodeValue::Code(code) => code.literal.clone(),
            NodeValue::SoftBreak | NodeValue::LineBreak => " ".to_owned(),
            NodeValue::SpoileredText => "spoiler".to_owned(),
            _ => image_alt(child),
        })
        .collect()
}

fn restore_storage_images(dom: &mut Dom, root: NodeId, marker: &str, images: &[StorageImage]) {
    let pattern = Regex::new(&format!("{marker}([0-9]+)END")).unwrap();
    for node in dom.descendants(root) {
        let Some(text) = dom.text(node).filter(|text| text.contains(marker)) else {
            continue;
        };
        let text = text.to_owned();
        let mut replacements = Vec::new();
        let mut cursor = 0;
        for capture in pattern.captures_iter(&text) {
            let found = capture.get(0).unwrap();
            if cursor < found.start() {
                replacements.push(dom.create_text(&text[cursor..found.start()]));
            }
            let image = &images[capture[1].parse::<usize>().unwrap()];
            replacements.push(dom.create_element(
                "img",
                &[
                    ("class", STORAGE_IMAGE_CLASS),
                    ("src", &image.url),
                    ("alt", &image.alt),
                    ("loading", "lazy"),
                ],
            ));
            cursor = found.end();
        }
        if cursor < text.len() {
            replacements.push(dom.create_text(&text[cursor..]));
        }
        dom.replace_with_nodes(node, &replacements);
    }
}

/// Writes each storage image's URL the one way `storage_path::file_url` does. It is checked again
/// because `restore_mentions` puts a mention back into the attribute as typed (`@[/../../..]`).
fn settle_storage_images(dom: &mut Dom, root: NodeId) {
    for node in dom.descendants(root) {
        if dom.local_name(node) != Some("img") {
            continue;
        }
        match storage_path::parse_url(dom.attr(node, "src").unwrap_or("")) {
            Some((agent_id, path)) => {
                dom.set_attr(node, "src", &storage_path::file_url(agent_id, &path));
            }
            None => dom.detach(node),
        }
    }
}

/// Whether an element is an image of a file in an agent's storage.
fn storage_image(dom: &Dom, node: NodeId) -> bool {
    dom.local_name(node) == Some("img")
        && dom
            .attr(node, "src")
            .is_some_and(|src| storage_path::parse_url(src).is_some())
}

/// What ends a bare URL before a `||` (`AUTOLINK_BREAK`): comrak's autolinks stop at `<`, and
/// raw HTML renders as nothing here (`unsafe` is off and the sanitizer drops the comment).
const AUTOLINK_BREAK: &str = "<!-- -->";

/// GFM autolinks run to the next space, so `||https://example.com/x||` makes the closing `||`
/// part of the URL and the spoiler never closes: the URL would show, and unfurl. Each bare URL
/// (or `www.` link) holding a `||` is ended just before that `||`, and the break is kept only if
/// the parser then puts the link inside a spoiler. A URL whose `||` closes no spoiler
/// (`https://example.com/a||b`) renders as before. Positions come from the parser's own source
/// positions, so code spans and link destinations are never touched. Every candidate is tried at
/// once and the ones that make no spoiler are dropped, so a message takes a few parses, not one
/// per URL.
fn end_autolinks_at_spoilers<'s>(source: &'s str, options: &Options) -> Cow<'s, str> {
    if !source.contains("||") || !(source.contains("://") || source.contains("www.")) {
        return source.into();
    }
    // Break offsets in `source` (just before a `||`), each with the start of the URL it ends.
    let mut breaks = BTreeMap::<usize, usize>::new();
    let mut rejected = BTreeSet::<usize>::new();
    for _ in 0..8 {
        let attempt = with_breaks(source, &breaks);
        let arena = comrak::Arena::new();
        let root = comrak::parse_document(&arena, &attempt, options);
        let lines = line_starts(&attempt);
        let positions: Vec<usize> = breaks.keys().copied().collect();
        let mut spoilered = BTreeSet::new();
        let mut candidates = Vec::new();
        for node in root.descendants() {
            let Some((at, text)) = autolink_at(node, &attempt, &lines) else {
                continue;
            };
            // A link's text never holds a break: the `<` in it ends the URL.
            let start = source_offset(at, &positions);
            if node
                .ancestors()
                .any(|ancestor| matches!(ancestor.data().value, NodeValue::SpoileredText))
            {
                spoilered.insert(start);
            }
            if let Some(bar) = text.find("||") {
                candidates.push((start + bar, start));
            }
        }
        let mut changed = false;
        breaks.retain(|_, start| {
            let keep = spoilered.contains(start);
            if !keep {
                rejected.insert(*start);
                changed = true;
            }
            keep
        });
        for (bar, start) in candidates {
            if !rejected.contains(&start) && breaks.insert(bar, start).is_none() {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    if breaks.is_empty() {
        source.into()
    } else {
        with_breaks(source, &breaks).into()
    }
}

/// `source` with `AUTOLINK_BREAK` inserted at each break offset.
fn with_breaks(source: &str, breaks: &BTreeMap<usize, usize>) -> String {
    let mut out = String::with_capacity(source.len() + breaks.len() * AUTOLINK_BREAK.len());
    let mut cursor = 0;
    for &at in breaks.keys() {
        out.push_str(&source[cursor..at]);
        out.push_str(AUTOLINK_BREAK);
        cursor = at;
    }
    out.push_str(&source[cursor..]);
    out
}

/// An offset in `with_breaks(source, breaks)`, outside any break, mapped back to `source`.
fn source_offset(at: usize, breaks: &[usize]) -> usize {
    // Bisects over how many breaks come before `at`, which grows with their positions
    let (mut before, mut after) = (0, breaks.len());
    while before < after {
        let middle = (before + after) / 2;
        if breaks[middle] + middle * AUTOLINK_BREAK.len() < at {
            before = middle + 1;
        } else {
            after = middle;
        }
    }
    at - before * AUTOLINK_BREAK.len()
}

/// A link the autolink extension made: its label is its own source text (`https://…`, or
/// `www.…` for `http://www.…`), found at its source position. Returns that byte offset and text.
fn autolink_at<'n>(
    node: &'n AstNode<'n>,
    source: &str,
    lines: &[usize],
) -> Option<(usize, String)> {
    let data = node.data();
    let NodeValue::Link(link) = &data.value else {
        return None;
    };
    let child = node.first_child()?;
    if child.next_sibling().is_some() {
        return None;
    }
    let NodeValue::Text(text) = &child.data().value else {
        return None;
    };
    if link.url != text.as_ref() && link.url.strip_prefix("http://") != Some(text.as_ref()) {
        return None;
    }
    let position = data.sourcepos.start;
    let start = lines.get(position.line.checked_sub(1)?)? + position.column.checked_sub(1)?;
    source
        .get(start..)?
        .starts_with(text.as_ref())
        .then(|| (start, text.to_string()))
}

fn line_starts(source: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(source.match_indices('\n').map(|(at, _)| at + 1))
        .collect()
}

pub fn mention_token(name: &str) -> Option<String> {
    (!is_blank(name) && !name.contains(['[', ']', '\r', '\n'])).then(|| format!("@[{name}]"))
}

pub fn user_mention_token(id: i64) -> String {
    format!("<@{id}>")
}

const NON_MENTION_TAGS: &[&str] = &["a", "code", "pre"];

/// Rewrite a user's mention tokens while retaining the original Markdown around them.
/// `html_mentions` counts the stored attachments that reference this user.
pub fn retarget_user_mentions(
    source: &str,
    from: i64,
    display_name: &str,
    to: i64,
    html_mentions: usize,
) -> Result<Option<String>, Error> {
    let old_id = user_mention_token(from);
    let old_name = mention_token(display_name);
    let matches_user = |token: &str| token == old_id || old_name.as_deref() == Some(token);
    if html_mentions == 0
        || !MENTION_RE
            .find_iter(source)
            .any(|m| matches_user(m.as_str()))
    {
        return Ok(None);
    }
    let (protected, tokens, pattern) = protect_mentions(source);
    let Some(pattern) = pattern else {
        return Ok(None);
    };
    let (dom, root) = render_dom(&protected)?;
    let mut rendered = vec![false; tokens.len()];
    for node in dom.descendants(root) {
        if let Some(text) = dom.text(node)
            && !skipped(&dom, node, NON_MENTION_TAGS)
        {
            for capture in pattern.captures_iter(text) {
                if let Placeholder::Person(index) = placeholder(&capture) {
                    rendered[index] = true;
                }
            }
        }
    }
    let mut rendered_ids = 0;
    let mut rendered_names = 0;
    for (token, rendered) in tokens.iter().zip(&rendered) {
        if *rendered {
            rendered_ids += usize::from(token.as_str() == old_id);
            rendered_names += usize::from(old_name.as_deref() == Some(token.as_str()));
        }
    }
    // An exact name resolved to the same user everywhere in the original render, if at all.
    // This assumes the placeholder kept the same display name since rendering.
    let retarget_name = rendered_names > 0 && html_mentions >= rendered_ids + rendered_names;
    let replacement = user_mention_token(to);
    let mut rewritten = String::with_capacity(source.len());
    let mut cursor = 0;
    for (token, rendered) in tokens.into_iter().zip(rendered) {
        let token_text = token.as_str();
        if rendered
            && (token_text == old_id || (retarget_name && old_name.as_deref() == Some(token_text)))
        {
            rewritten.push_str(&source[cursor..token.start()]);
            rewritten.push_str(&replacement);
            cursor = token.end();
        }
    }
    if cursor == 0 {
        return Ok(None);
    }
    rewritten.push_str(&source[cursor..]);
    Ok(Some(rewritten))
}

/// Group mentions are detected in rendered text positions, never HTML supplied by a caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GroupMention {
    Channel,
    Here,
    Everyone,
    Agents,
    Humans,
    MyAgents,
}

impl GroupMention {
    pub fn name(self) -> &'static str {
        match self {
            Self::Channel => "channel",
            Self::Here => "here",
            Self::Everyone => "everyone",
            Self::Agents => "agents",
            Self::Humans => "humans",
            Self::MyAgents => "myagents",
        }
    }
    fn from_word(word: &str) -> Option<Self> {
        match word {
            "channel" => Some(Self::Channel),
            "here" => Some(Self::Here),
            "everyone" => Some(Self::Everyone),
            "agents" => Some(Self::Agents),
            "humans" => Some(Self::Humans),
            "myagents" => Some(Self::MyAgents),
            _ => None,
        }
    }
}

pub fn group_mentions(source: &str) -> Result<Vec<GroupMention>, Error> {
    if source.chars().count() > SOURCE_LIMIT {
        return Err(Error::SourceTooLong);
    }
    if !MENTION_RE
        .find_iter(source)
        .any(|token| GroupMention::from_word(&token.as_str()[1..]).is_some())
    {
        return Ok(Vec::new());
    }
    let (protected, _, pattern) = protect_mentions(source);
    let Some(pattern) = pattern else {
        return Ok(Vec::new());
    };
    let (dom, root) = render_dom(&protected)?;
    let mut kinds = std::collections::BTreeSet::new();
    for node in dom.descendants(root) {
        if let Some(text) = dom.text(node)
            && !skipped(&dom, node, NON_MENTION_TAGS)
        {
            for capture in pattern.captures_iter(text) {
                if let Placeholder::Group(word) = placeholder(&capture)
                    && let Some(kind) = GroupMention::from_word(word)
                {
                    kinds.insert(kind);
                }
            }
        }
    }
    Ok(kinds.into_iter().collect())
}

/// Whether `node` is the chip `render` makes for a group word.
pub fn is_group_mention(dom: &Dom, node: NodeId) -> bool {
    let mut children = dom.children(node);
    let (Some("span"), Some(kind), Some(word), None) = (
        dom.local_name(node),
        dom.attr(node, "data-group-mention"),
        children.next(),
        children.next(),
    ) else {
        return false;
    };
    GroupMention::from_word(kind).is_some()
        && dom.text(word).and_then(|text| text.strip_prefix('@')) == Some(kind)
}

/// Text from another service, with an invisible space inside each person mention so that it stays
/// words here and wherever the source is rendered again (an edit, a forward or a copy).
pub fn literal_person_mentions(source: &str) -> String {
    PERSON_MENTION_START_RE
        .replace_all(source, |start: &regex::Captures<'_>| {
            start[0].replace('@', "@\u{200b}")
        })
        .into_owned()
}

/// Non-person and imported messages retain literal words through render and later edits.
pub fn literal_group_mentions(html: &str) -> String {
    literal_group_mentions_except(html, &[])
}

/// [`literal_group_mentions`] for an author who may still mention the `kept` groups.
pub fn literal_group_mentions_except(html: &str, kept: &[GroupMention]) -> String {
    if !html.to_ascii_lowercase().contains("data-group-mention") {
        return html.to_owned();
    }
    let mut dom = Dom::new();
    let Ok(root) = dom.parse_fragment(html) else {
        return html.to_owned();
    };
    for node in dom.descendants(root) {
        if let Some(kind) = dom.attr(node, "data-group-mention")
            && !kept.iter().any(|group| group.name() == kind)
        {
            let literal = dom.text_content(node);
            let text = dom.create_text(&literal);
            dom.replace_with_nodes(node, &[text]);
        }
    }
    dom.to_html(root)
}

enum Placeholder<'t> {
    /// An index into the tokens `protect_mentions` set aside.
    Person(usize),
    /// The word as written: only the exact lowercase one is a group mention.
    Group(&'t str),
}

fn placeholder<'t>(capture: &regex::Captures<'t>) -> Placeholder<'t> {
    match (capture.get(1), capture.get(2)) {
        (Some(index), _) => Placeholder::Person(index.as_str().parse().unwrap()),
        (None, word) => Placeholder::Group(word.unwrap().as_str()),
    }
}

/// The word around a token, kept for the word's other tokens: one word can hold thousands.
struct Word<'s> {
    source: &'s str,
    range: Range<usize>,
    /// Where the host of the word's first bare link ends, after its `/`.
    link: Option<usize>,
}

impl<'s> Word<'s> {
    fn before(source: &'s str) -> Self {
        Word {
            source,
            range: 0..0,
            link: None,
        }
    }

    /// Whether the group word at `token` goes on from the text right before it, as part of an
    /// address or a link. Tokens are given in order.
    fn continues_into(&mut self, token: Range<usize>) -> bool {
        if token.start > self.range.end {
            let between = &self.source[self.range.end..token.start];
            let start = token.start - between.rsplit(char::is_whitespace).next().unwrap().len();
            let rest = &self.source[token.start..];
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            #[cfg(test)]
            crate::dom::steps::add(between.len() + end);
            self.range = start..token.start + end;
            self.link = BARE_LINK_RE
                .find(&self.source[self.range.clone()])
                .map(|link| start + link.end());
        }
        let before = &self.source[self.range.start..token.start];
        let last = &before[before.char_indices().next_back().map_or(0, |(at, _)| at)..];
        GROUP_MENTION_LEFT_WORD_RE.is_match(last)
            || (last == "/" && self.link.is_some_and(|end| end <= token.start))
            || (EMAIL_LOCAL_END_RE.is_match(last)
                && EMAIL_DOMAIN_REST_RE.is_match(&self.source[token.end..]))
    }
}

/// Sets mention tokens aside while the Markdown is parsed, so nothing in them is read as markup.
fn protect_mentions(source: &str) -> (String, Vec<regex::Match<'_>>, Option<Regex>) {
    // Unpredictable and absent from the input, so a user cannot forge an attachment placeholder.
    let prefix = loop {
        let bytes: [u8; 12] = rand::random();
        let hex = bytes
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<String>();
        // It starts with a digit so `<@here>` isn't read as an HTML tag.
        let prefix = format!("0SMARTFIREMENTION{hex}");
        if !source.contains(&prefix) {
            break prefix;
        }
    };
    let mut protected = String::with_capacity(source.len());
    let mut tokens = Vec::new();
    let mut word = Word::before(source);
    let mut cursor = 0;
    for m in MENTION_RE.find_iter(source) {
        if m.start() > 0 && source.as_bytes()[m.start() - 1] == b'\\' {
            continue;
        }
        let group = m.as_str().strip_prefix('@').filter(|m| !m.starts_with('['));
        if group.is_some() && word.continues_into(m.range()) {
            continue;
        }
        protected.push_str(&source[cursor..m.start()]);
        match group {
            // Carries its own letters: a reference link's label matches its definition in any case.
            Some(word) => protected.push_str(&format!("{prefix}{word}END")),
            None => {
                protected.push_str(&format!("{prefix}{}TOKEN", tokens.len()));
                tokens.push(m);
            }
        }
        cursor = m.end();
    }
    protected.push_str(&source[cursor..]);
    // Compiling it costs more than rendering a short message, and most messages name no one.
    let pattern = (cursor > 0).then(|| {
        Regex::new(&format!(
            concat!("{}(?:([0-9]+)TOKEN|(", group_words!(), ")END)"),
            prefix
        ))
        .unwrap()
    });
    (protected, tokens, pattern)
}

/// A Markdown source with no stored HTML (a scheduled message) as preview text: the Scheduled
/// page and the inbox notice when one isn't sent. With no `||` it is the source as written, as
/// the classic page shows it. Otherwise it is rendered as a message is (`render`, spoilers
/// included) and read back as `plain_text`, so it agrees with the message exactly: a spoiler is
/// the word "spoiler", a link or image around one shows no URL or title, and reference definitions
/// are resolved, never shown. A source that can't be rendered (too long) is all hidden.
pub fn redacted_excerpt(source: &str) -> String {
    if !source.contains("||") {
        return source.to_owned();
    }
    let icons = IconCatalog::default();
    let ctx = RenderContext {
        resolver: &NoAttachables,
        request_host: None,
    };
    render(source, &(|_: &str| None), &icons)
        .and_then(|html| plain_text(&html, &ctx, &icons))
        .unwrap_or_else(|_| "spoiler".to_owned())
}

/// No mentions or attachments resolve in an excerpt: names stay as written.
struct NoAttachables;
impl crate::AttachableResolver for NoAttachables {
    fn locate_signed(&self, _: &str) -> crate::SignedLookup {
        crate::SignedLookup::Invalid
    }
    fn find_gid(&self, _: &str) -> crate::GidLookup {
        crate::GidLookup::NotFound
    }
}

/// A spoiler span, as stored HTML may mark one (`sanitizer::is_spoiler_span`).
pub fn is_spoiler(dom: &Dom, node: NodeId) -> bool {
    sanitizer::is_spoiler_span(dom, node)
}

/// Whether `node` hides a spoiler's words: the spoiler itself, or a link whose label holds one
/// (`[||ending||](url "title")`). The link's URL and title would tell what the spoiler hides, so
/// unfurls, cards and references skip both.
pub fn conceals_spoiler(dom: &Dom, node: NodeId) -> bool {
    is_spoiler(dom, node)
        || (dom.local_name(node) == Some("a")
            && dom
                .descendants(node)
                .into_iter()
                .any(|inner| is_spoiler(dom, inner)))
}

fn constrain_generated_markup(dom: &mut Dom, root: NodeId) {
    for node in dom.descendants(root) {
        if let Some(classes) = dom.attr(node, "class") {
            let classes = classes
                .split_whitespace()
                .filter(|class| allowed_class(class))
                .collect::<Vec<_>>()
                .join(" ");
            if classes.is_empty() {
                dom.remove_attr(node, "class");
            } else {
                dom.set_attr(node, "class", &classes);
            }
        }
        // Comrak's spoiler extension emits `<span class="spoiler">`. `data-spoiler` is the only
        // new attribute, and the SPA and plain-text previews key off it. Escaped-character spans
        // are not spoilers: unwrap them so they don't appear in stored HTML. Spoilers nest one
        // level only: a spoiler inside another is unwrapped, so `||a ||b|| c||` hides all three.
        if dom.local_name(node) == Some("span") {
            let spoiler = dom
                .attr(node, "class")
                .is_some_and(|classes| classes.split_whitespace().any(|class| class == "spoiler"));
            let nested = spoiler
                && dom
                    .ancestors(node)
                    .iter()
                    .any(|&ancestor| dom.has_attr(ancestor, "data-spoiler"));
            if spoiler && !nested {
                dom.set_attr(node, "data-spoiler", "");
            } else if dom.parent(node).is_some() {
                for child in dom.children(node).collect::<Vec<_>>() {
                    dom.insert_before(node, child);
                }
                dom.detach(node);
            }
        }
        if dom.local_name(node) == Some("input") {
            if dom.attr(node, "type") == Some("checkbox") {
                dom.set_attr(node, "disabled", "disabled");
                dom.remove_attr(node, "value");
            } else {
                dom.detach(node);
            }
        }
        if dom.local_name(node) == Some("a") {
            let href = dom.attr(node, "href").map(str::to_owned);
            if let Some(href) = href {
                if is_blank(&href) {
                    dom.remove_attr(node, "href");
                } else if !in_app_href(&href) {
                    dom.set_attr(node, "target", "_blank");
                    dom.set_attr(node, "rel", NEW_TAB_REL);
                }
            }
        }
    }
}

/// The safe `rel` of a link that opens in a new tab.
const NEW_TAB_REL: &str = "nofollow noopener noreferrer";

/// A class `render` keeps: its own (`ALLOWED_CLASSES`) and a code block's `language-*`.
fn allowed_class(class: &str) -> bool {
    ALLOWED_CLASSES.contains(&class) || LANGUAGE_RE.is_match(class)
}

/// The classes of a workspace icon's image, which `render` adds after it filters classes (`icon_node`).
const ICON_CLASSES: &[&str] = &["icon", "icon--brand", "icon--custom"];

/// The class of an image of a file in an agent's storage.
const STORAGE_IMAGE_CLASS: &str = "storage-image";

/// A table's elements. Action Text allows none of them, so `render` is their only source, and it
/// writes no attribute on them but a cell's `align`.
const TABLE_TAGS: &[&str] = &[
    "table", "thead", "tbody", "tfoot", "tr", "th", "td", "col", "colgroup",
];

/// A Markdown body's own markup as the SPA shows it (`Content::to_rendered_markdown_html_with_layout`),
/// held to the values `render` emits for what `SafeList::markdown_body` adds to Action Text's
/// allowlist, since a body (a forwarded snapshot, say) may not have come from `render`:
/// - `class`: only `allowed_class`es, as `render` keeps, an icon image's `ICON_CLASSES` and a
///   storage image's `STORAGE_IMAGE_CLASS`;
/// - `loading`: `lazy`, on a storage image;
/// - a table's elements (`TABLE_TAGS`): no attribute but `align`, which is `left`, `center` or
///   `right`, on a cell. Action Text's own attributes (`width`, `height`, `title`, `lang`,
///   `data-spoiler` and the rest) go too: they are allowed on its tags, not on these;
/// - `input`: a task item's checkbox, with `type`, `checked` (as comrak writes it) and `disabled`
///   and nothing else; any other input goes;
/// - `start`: a number, on an ordered list;
/// - `type`, `checked` and `disabled`: on that checkbox only;
/// - `target`: `_blank` on a link to another site, with the safe `rel`; an in-app link opens in
///   place (`sanitize_presentation`), and no other element keeps either.
///
/// It runs before attachments render, so their partials keep their own classes. On Action Text's
/// own tags, the attributes its allowlist has (`href`, `title`, `width`, `data-spoiler` and the
/// rest) are left to the sanitizer, as in any rich text body. Scripts and styles never reach the page: the sanitizer
/// drops every `on*` handler, `style` and unknown attribute afterwards.
pub fn constrain_body_markup(dom: &mut Dom, root: NodeId) {
    for node in dom.descendants(root) {
        let Some(name) = dom.local_name(node).map(str::to_owned) else {
            continue;
        };
        let group = is_group_mention(dom, node);
        if !group {
            dom.remove_attr(node, "data-group-mention");
        }
        let stored = storage_image(dom, node);
        if stored && dom.has_attr(node, "loading") {
            dom.set_attr(node, "loading", "lazy");
        } else {
            dom.remove_attr(node, "loading");
        }
        if let Some(classes) = dom.attr(node, "class") {
            let icon = name == "img";
            let classes = classes
                .split_whitespace()
                .filter(|class| {
                    allowed_class(class)
                        || (icon && ICON_CLASSES.contains(class))
                        || (stored && *class == STORAGE_IMAGE_CLASS)
                        || (group && matches!(*class, "mention" | "mention--group"))
                })
                .collect::<Vec<_>>()
                .join(" ");
            if classes.is_empty() {
                dom.remove_attr(node, "class");
            } else {
                dom.set_attr(node, "class", &classes);
            }
        }
        let aligned = matches!(name.as_str(), "th" | "td")
            && matches!(dom.attr(node, "align"), Some("left" | "center" | "right"));
        if !aligned {
            dom.remove_attr(node, "align");
        }
        if TABLE_TAGS.contains(&name.as_str()) {
            for (attribute, _) in dom.attrs(node) {
                if attribute != "align" {
                    dom.remove_attr(node, &attribute);
                }
            }
        }
        if name == "input" {
            if dom.attr(node, "type") != Some("checkbox") {
                dom.detach(node);
                continue;
            }
            let checked = dom.has_attr(node, "checked");
            for (attribute, _) in dom.attrs(node) {
                dom.remove_attr(node, &attribute);
            }
            dom.set_attr(node, "type", "checkbox");
            if checked {
                dom.set_attr(node, "checked", "");
            }
            dom.set_attr(node, "disabled", "disabled");
        } else {
            for attribute in ["type", "checked", "disabled"] {
                dom.remove_attr(node, attribute);
            }
        }
        let numeric = dom.attr(node, "start").is_some_and(|start| {
            !start.is_empty() && start.len() <= 9 && start.bytes().all(|b| b.is_ascii_digit())
        });
        if name != "ol" || !numeric {
            dom.remove_attr(node, "start");
        }
        let off_site = name == "a"
            && dom.attr(node, "href").is_some_and(|href| {
                !is_blank(href) && sanitizer::allowed_uri(href) && !in_app_href(href)
            });
        if off_site && dom.has_attr(node, "target") {
            dom.set_attr(node, "target", "_blank");
            dom.set_attr(node, "rel", NEW_TAB_REL);
        } else {
            dom.remove_attr(node, "target");
            dom.remove_attr(node, "rel");
        }
    }
}

fn skipped(dom: &Dom, node: NodeId, tags: &[&str]) -> bool {
    dom.ancestors(node)
        .iter()
        .any(|&a| dom.local_name(a).is_some_and(|name| tags.contains(&name)))
}
fn restore_mentions(
    dom: &mut Dom,
    root: NodeId,
    tokens: &[regex::Match<'_>],
    pattern: &Regex,
    mentions: &dyn MentionResolver,
) {
    let mut users = HashMap::new();
    for token in tokens.iter().map(regex::Match::as_str) {
        users.entry(token).or_insert_with(|| {
            if token.starts_with("@[") {
                mentions.unique_active_member(&token[2..token.len() - 1])
            } else {
                token[2..token.len() - 1]
                    .parse()
                    .ok()
                    .and_then(|id| mentions.active_member(id))
            }
        });
    }
    for node in dom.descendants(root) {
        for (key, value) in dom.attrs(node) {
            let restored =
                pattern.replace_all(&value, |c: &regex::Captures| match placeholder(c) {
                    Placeholder::Person(index) => tokens[index].as_str().to_owned(),
                    Placeholder::Group(word) => format!("@{word}"),
                });
            dom.set_attr(node, &key, &restored);
        }
        let Some(text) = dom.text(node).map(str::to_owned) else {
            continue;
        };
        if !pattern.is_match(&text) {
            continue;
        }
        let skip = skipped(dom, node, NON_MENTION_TAGS);
        let mut replacements = Vec::new();
        // Nokogiri coalesces adjacent inserted text nodes. Keep unresolved mentions in the
        // same text run: shortcode expansion must not see its preceding space as a blank tail.
        let mut pending_text = String::new();
        let mut cursor = 0;
        // Rails drops a blank tail after a personal mention; a group word keeps its space from
        // the link or bold text that follows.
        let mut keeps_blank_tail = false;
        for c in pattern.captures_iter(&text) {
            let m = c.get(0).unwrap();
            keeps_blank_tail = matches!(placeholder(&c), Placeholder::Group(_));
            if cursor < m.start() {
                pending_text.push_str(&text[cursor..m.start()]);
            }
            let token = match placeholder(&c) {
                Placeholder::Person(index) => tokens[index].as_str(),
                Placeholder::Group(word) => {
                    if let Some(kind) = GroupMention::from_word(word).filter(|_| !skip) {
                        if !pending_text.is_empty() {
                            replacements.push(dom.create_text(&pending_text));
                            pending_text.clear();
                        }
                        let chip = dom.create_element(
                            "span",
                            &[
                                ("class", "mention mention--group"),
                                ("data-group-mention", kind.name()),
                            ],
                        );
                        let text = dom.create_text(&format!("@{word}"));
                        dom.append(chip, text);
                        replacements.push(chip);
                    } else {
                        pending_text.push('@');
                        pending_text.push_str(word);
                    }
                    cursor = m.end();
                    continue;
                }
            };
            let user = if skip {
                None
            } else {
                users.get(token).and_then(Option::as_ref)
            };
            match user {
                Some(user) => {
                    if !pending_text.is_empty() {
                        replacements.push(dom.create_text(&pending_text));
                        pending_text.clear();
                    }
                    replacements.push(dom.create_element(
                        "action-text-attachment",
                        &[
                            ("sgid", &user.attachable_sgid),
                            ("content-type", MENTION_CONTENT_TYPE),
                        ],
                    ));
                }
                None => pending_text.push_str(token),
            }
            cursor = m.end();
        }
        if keeps_blank_tail || !is_blank(&text[cursor..]) {
            pending_text.push_str(&text[cursor..]);
        }
        if !pending_text.is_empty() {
            replacements.push(dom.create_text(&pending_text));
        }
        dom.replace_with_nodes(node, &replacements);
    }
}

fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}
fn shortcode(text: &str) -> Option<(usize, usize, &str)> {
    for c in SHORTCODE_RE.captures_iter(text) {
        let m = c.get(0).unwrap();
        let left = text[..m.start()].chars().next_back();
        let right = text[m.end()..].chars().next();
        if left.is_none_or(|c| !word(c) && c != ':') && right.is_none_or(|c| !word(c)) {
            return Some((m.start(), m.end(), c.get(1).unwrap().as_str()));
        }
    }
    None
}
fn icon_node(dom: &mut Dom, name: &str, icons: &dyn IconResolver) -> NodeId {
    let icon = icons.find(name);
    let (canonical, title, url, class) = match icon {
        Some(Icon::Emoji(raw)) => return dom.create_text(&raw),
        Some(Icon::Brand {
            name,
            title,
            url: Some(url),
        }) => (name, title, url, "icon icon--brand"),
        Some(Icon::Custom { name, title, url }) => (name, title, url, "icon icon--custom"),
        _ => return dom.create_text(&format!(":{name}:")),
    };
    dom.create_element(
        "img",
        &[
            ("class", class),
            ("src", &url),
            ("alt", &format!(":{canonical}:")),
            ("title", &title),
            ("draggable", "false"),
        ],
    )
}
fn expand_shortcodes(dom: &mut Dom, root: NodeId, icons: &dyn IconResolver) {
    for node in dom.descendants(root) {
        if skipped(dom, node, &["a", "action-text-attachment", "code", "pre"]) {
            continue;
        }
        let Some(text) = dom.text(node).map(str::to_owned) else {
            continue;
        };
        let mut remaining = text.as_str();
        let mut replacements = Vec::new();
        while let Some((start, end, name)) = shortcode(remaining) {
            if start > 0 {
                replacements.push(dom.create_text(&remaining[..start]));
            }
            replacements.push(icon_node(dom, name, icons));
            remaining = &remaining[end..];
        }
        if !replacements.is_empty() {
            if !is_blank(remaining) {
                replacements.push(dom.create_text(remaining));
            }
            dom.replace_with_nodes(node, &replacements);
        }
    }
}

pub fn in_app_href(href: &str) -> bool {
    href.starts_with('/')
        && !href.starts_with("//")
        && !href.starts_with("/\\")
        && !href.starts_with("/rails/")
        && !href.contains(['\t', '\n', '\r'])
}

/// Asset-host input is the string after evaluating Rails' optional Proc on `/users/x/avatar`.
/// Plain, URL, protocol-relative, trailing slash and `%d` wildcard host forms match Rails.
pub fn avatar_src(src: &str, asset_host: Option<&str>) -> bool {
    let Ok(parsed) = uri::parse(src) else {
        return false;
    };
    if !AVATAR_RE.is_match(parsed.path.as_deref().unwrap_or("")) {
        return false;
    }
    if parsed.scheme.is_none() && parsed.host.is_none() {
        return true;
    }
    if !parsed.is_http() {
        return false;
    }
    let Some(configured) = asset_host.filter(|h| !is_blank(h)) else {
        return false;
    };
    let configured = configured.trim_start_matches("//");
    let configured = if configured.to_ascii_lowercase().starts_with("http://") {
        &configured[7..]
    } else if configured.to_ascii_lowercase().starts_with("https://") {
        &configured[8..]
    } else {
        configured
    };
    let host = configured.split(['/', '?', '#']).next().unwrap_or("");
    let pattern = format!("(?i)^{}$", regex::escape(host).replace("%d", r"\d+"));
    Regex::new(&pattern).is_ok_and(|re| re.is_match(parsed.host.as_deref().unwrap_or("")))
}

pub fn sanitize_presentation(
    html: &str,
    icons: &dyn IconResolver,
    asset_host: Option<&str>,
) -> Result<String, Error> {
    let safe = sanitizer::sanitize(html, &presentation_allowlist()).map_err(Error::Parse)?;
    if !safe.contains("<img") && !safe.contains("href=\"/") {
        return Ok(safe);
    }
    let mut dom = Dom::new();
    let root = dom.parse_fragment(&safe).map_err(Error::Parse)?;
    for node in dom.descendants(root) {
        if dom.local_name(node) == Some("a") && dom.attr(node, "href").is_some_and(in_app_href) {
            dom.remove_attr(node, "target");
        }
        if dom.local_name(node) != Some("img") || storage_image(&dom, node) {
            continue;
        }
        let alt = dom.attr(node, "alt").unwrap_or("").to_owned();
        let icon = ICON_ALT_RE.captures(&alt).and_then(|c| icons.find(&c[1]));
        let url = match icon {
            Some(Icon::Brand { url, .. }) => url,
            Some(Icon::Custom { url, .. }) => Some(url),
            _ => None,
        };
        if let Some(url) = url {
            dom.set_attr(node, "src", &url);
        } else if ICON_ALT_RE.is_match(&alt) {
            let text = dom.create_text(&alt);
            dom.replace_with_nodes(node, &[text]);
        } else if !avatar_src(dom.attr(node, "src").unwrap_or(""), asset_host) {
            dom.detach(node);
        }
    }
    Ok(dom.to_html(root))
}

/// `MessagesHelper#markdown_message_presentation`: only User attachments receive a partial;
/// others keep their canonical empty attachment node, followed by the presentation sanitizer.
pub fn presentation(
    body: &str,
    ctx: &RenderContext,
    icons: &dyn IconResolver,
    asset_host: Option<&str>,
) -> Result<String, Error> {
    let Content { mut dom, root } = Content::load(body, ctx)?;
    for node in attachment_nodes(&dom, root) {
        let attachment = attachables::attachment_from_node(&dom, node, ctx)?;
        if let Attachable::User(user) = attachment.attachable {
            dom.set_inner_html(node, &attachables::render_mention(&user))
                .map_err(Error::Parse)?;
        }
    }
    crate::content::contain_spoiler_blocks(&mut dom, root);
    let html = sanitize_presentation(&dom.to_html(root), icons, asset_host)?;
    Ok(format!("<div class=\"markdown-body\">{html}</div>"))
}

/// `Message::Markdown.plain_text`: HTML-shaped attachment expansion followed by block/cell rules.
pub fn plain_text(
    body: &str,
    ctx: &RenderContext,
    icons: &dyn IconResolver,
) -> Result<String, Error> {
    let Content { mut dom, root } = Content::load(body, ctx)?;
    for node in attachment_nodes(&dom, root) {
        let attachment = attachables::attachment_from_node(&dom, node, ctx)?;
        match attachables::attachment_plain_text(&attachment) {
            attachables::PlainTextRepresentation::Html(text) => {
                dom.replace_with_html(node, &text).map_err(Error::Parse)?
            }
            attachables::PlainTextRepresentation::Content(html) => {
                dom.replace_with_html(node, &html).map_err(Error::Parse)?
            }
        }
    }
    let text = dom
        .children(root)
        .map(|n| plain_node(&dom, n, icons))
        .collect::<String>();
    let text = text
        .split_inclusive('\n')
        .map(|line| line.trim_end_matches(['\n', '\r', ' ', '\t', '\u{b}', '\u{c}']))
        .collect::<Vec<_>>()
        .join("\n");
    static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());
    Ok(strip(&BLANK_LINES.replace_all(&text, "\n\n")).to_owned())
}
/// A storage image as text: its description, or its file name.
fn storage_image_text(dom: &Dom, node: NodeId) -> String {
    match dom.attr(node, "alt").filter(|alt| !is_blank(alt)) {
        Some(alt) => alt.to_owned(),
        None => storage_path::parse_url(dom.attr(node, "src").unwrap_or(""))
            .map(|(_, path)| storage_path::file_name(&path).to_owned())
            .unwrap_or_default(),
    }
}
fn plain_node(dom: &Dom, node: NodeId, icons: &dyn IconResolver) -> String {
    if let Some(text) = dom.text(node) {
        return text.to_owned();
    }
    let name = dom.local_name(node).unwrap_or("");
    if name == "br" {
        return "\n".to_owned();
    }
    // Push, email, activity and sidebar excerpts are this plain text. The hidden words stay in
    // the HTML for the reader who reveals them, and are replaced here so a preview can't leak them.
    if sanitizer::is_spoiler_span(dom, node) {
        return "spoiler".to_owned();
    }
    if storage_image(dom, node) {
        return storage_image_text(dom, node);
    }
    if name == "img" {
        let alt = dom.attr(node, "alt").unwrap_or("");
        let icon = ICON_ALT_RE.captures(alt).and_then(|c| icons.find(&c[1]));
        let icon_class = dom
            .attr(node, "class")
            .unwrap_or("")
            .split_whitespace()
            .any(|c| matches!(c, "icon--brand" | "icon--custom"));
        if matches!(icon, Some(Icon::Brand { .. } | Icon::Custom { .. })) || icon_class {
            return alt.to_owned();
        }
    }
    let text = dom
        .children(node)
        .map(|n| plain_node(dom, n, icons))
        .collect::<String>();
    if matches!(name, "td" | "th") {
        format!("{text}\t")
    } else if BLOCK_TAGS.contains(&name) {
        format!("{text}\n\n")
    } else {
        text
    }
}

#[cfg(test)]
mod scaling_tests {
    use super::*;
    use crate::dom::steps;

    #[test]
    fn a_long_word_is_read_once_for_all_its_mentions() {
        for token in ["<@1>", "@here/", "@[Jane Doe]", "a.example/@here"] {
            steps::assert_linear(100, |times| {
                protect_mentions(&format!("{}@here", token.repeat(times)));
            });
        }
    }

    #[test]
    fn each_mentioned_member_is_looked_up_once() {
        let lookups = std::cell::Cell::new(0);
        let member = |_: &str| {
            lookups.set(lookups.get() + 1);
            None
        };
        render(
            &"@[Jane] @[Joe] ".repeat(100),
            &member,
            &IconCatalog::default(),
        )
        .unwrap();
        assert_eq!(lookups.get(), 2);
    }

    /// The left context as one expression over the text before the token.
    fn continues_from(before: &str, after: &str) -> bool {
        let link = Regex::new(r"[A-Za-z0-9\-]\.[A-Za-z]{2,}(?::[0-9]+)?/(?:.*/)?$").unwrap();
        let word = before.rsplit(char::is_whitespace).next().unwrap();
        GROUP_MENTION_LEFT_WORD_RE.is_match(word)
            || link.is_match(word)
            || (EMAIL_LOCAL_END_RE.is_match(word) && EMAIL_DOMAIN_REST_RE.is_match(after))
    }

    #[test]
    fn a_group_word_is_told_from_an_address_or_a_link() {
        const PARTS: &[&str] = &[
            "@here",
            "@here",
            "@channel",
            "a.example",
            "/",
            "/",
            ".",
            ".com",
            ":80",
            "-",
            "é",
            " ",
            "\n",
            "\u{a0}",
            "x",
            "(",
            "@[Jo Do]",
        ];
        for _ in 0..5_000 {
            let source: String = (0..12)
                .map(|_| PARTS[rand::random_range(0..PARTS.len())])
                .collect();
            let mut word = Word::before(&source);
            for m in MENTION_RE.find_iter(&source) {
                assert_eq!(
                    word.continues_into(m.range()),
                    continues_from(&source[..m.start()], &source[m.end()..]),
                    "{:?} in {source:?}",
                    m.range()
                );
            }
        }
    }

    #[test]
    fn breaks_before_an_offset_are_subtracted_from_it() {
        let source = "0123456789";
        let breaks = BTreeMap::from([(2, 0), (3, 0), (7, 0)]);
        let positions: Vec<usize> = breaks.keys().copied().collect();
        let broken = with_breaks(source, &breaks);
        for (at, digit) in source.char_indices() {
            assert_eq!(source_offset(broken.find(digit).unwrap(), &positions), at);
        }
    }

    #[test]
    fn nesting_far_past_the_html_limit_is_refused_before_rendering() {
        let quotes = format!("{}a\n{}", ">".repeat(20_000), "a\n".repeat(10_000));
        let mut error = None;
        let steps = steps::during(|| {
            error = render(&quotes, &(|_: &str| None), &IconCatalog::default()).err();
        });
        assert!(matches!(
            error,
            Some(Error::Parse(ParseError::TreeDepthExceeded))
        ));
        assert_eq!(steps, 0);
        let fine = format!("{}a", ">".repeat(390));
        render(&fine, &(|_: &str| None), &IconCatalog::default()).unwrap();
    }
}

#[cfg(test)]
mod group_mention_tests {
    use super::*;

    #[test]
    fn literal_person_mentions_leave_no_mention_token() {
        for (source, literal) in [
            (
                "Hi @[Kevin] and <@17>",
                "Hi @\u{200b}[Kevin] and <@\u{200b}17>",
            ),
            ("@@[Kevin] <<@17>", "@@\u{200b}[Kevin] <<@\u{200b}17>"),
            ("me@example.com @kevin @", "me@example.com @kevin @"),
        ] {
            assert_eq!(literal_person_mentions(source), literal);
            assert_eq!(literal_person_mentions(literal), literal);
            assert!(!MENTION_RE.is_match(literal), "{literal}");
        }
    }

    #[test]
    fn agent_and_human_group_words_follow_the_same_rules() {
        assert_eq!(
            group_mentions("@agents, @humans and (@myagents)").unwrap(),
            [
                GroupMention::Agents,
                GroupMention::Humans,
                GroupMention::MyAgents
            ]
        );
        for source in [
            r"\@agents",
            "`@humans`",
            "```\n@myagents\n```",
            "ops@agents.dev",
            "https://example.com/@humans",
            "[@myagents](https://example.com)",
            "@agentsmith",
            "@Agents",
        ] {
            assert!(group_mentions(source).unwrap().is_empty(), "{source}");
        }
    }

    #[test]
    fn group_mentions_only_in_markdown_text_and_chips_survive_presentation() {
        assert_eq!(
            group_mentions("(@channel) @here! @everyone").unwrap(),
            [
                GroupMention::Channel,
                GroupMention::Here,
                GroupMention::Everyone
            ]
        );
        for source in [
            "Ready -@here.",
            "Ready...@here. Go",
            "Now!@here.",
            "@here.com",
            "**@here**",
            "a.b @here",
            "ops/@here",
            "(e.g./@here)",
            "<@here>",
            "</@here>",
            "<@here please>",
        ] {
            assert_eq!(
                group_mentions(source).unwrap(),
                [GroupMention::Here],
                "{source}"
            );
        }
        for source in [
            r"\@here",
            "a@here.com",
            "support-@here.com",
            "mail a.b+@here.co.uk today",
            "ops!@here.org",
            "youtube.com/@here",
            "see youtube.com:443/c/@here now",
            "@hereafter",
            "x_@here",
            "a\u{0301}@here",
            "`@here`",
            "```\n@here\n```",
            "[@here](https://example.com)",
            "https://example.com/@here",
            "<https://example.com/@here>",
            "![alt @here](https://example.com)",
            "@Here",
            "[@here]\n\n[@here]: https://example.com",
            "[@here]\n\n[@HERE]: https://example.com",
            "[@Here]\n\n[@here]: https://example.com",
        ] {
            assert!(group_mentions(source).unwrap().is_empty(), "{source}");
        }
        let context = RenderContext {
            resolver: &NoAttachables,
            request_host: None,
        };
        for (source, plain) in [
            ("@here **deploy** now", "@here deploy now"),
            (
                "@channel https://a.example/x",
                "@channel https://a.example/x",
            ),
            ("@everyone `v2`", "@everyone v2"),
            ("@Here **deploy**", "@Here deploy"),
            ("@here\n**deploy**", "@here\ndeploy"),
            ("<@here> **deploy**", "<@here> deploy"),
            ("<@Here>", "<@Here>"),
        ] {
            let html = render(source, &(|_: &str| None), &IconCatalog::default()).unwrap();
            for html in [html.clone(), literal_group_mentions(&html)] {
                assert_eq!(
                    plain_text(&html, &context, &IconCatalog::default()).unwrap(),
                    plain,
                    "{html}"
                );
            }
        }
        let html = render("Hi @here", &(|_: &str| None), &IconCatalog::default()).unwrap();
        assert!(
            html.contains(
                "<span class=\"mention mention--group\" data-group-mention=\"here\">@here</span>"
            ),
            "{html}"
        );
        assert_eq!(
            plain_text(&html, &context, &IconCatalog::default()).unwrap(),
            "Hi @here"
        );
        assert!(
            presentation(&html, &context, &IconCatalog::default(), None)
                .unwrap()
                .contains("data-group-mention=\"here\"")
        );
        let sanitized = sanitizer::sanitize(&html, &SafeList::markdown_body()).unwrap();
        let mut dom = Dom::new();
        let root = dom.parse_fragment(&sanitized).unwrap();
        constrain_body_markup(&mut dom, root);
        assert!(dom.to_html(root).contains("data-group-mention=\"here\""));
        assert_eq!(literal_group_mentions(&html), "<p>Hi @here</p>\n");
        assert_eq!(
            literal_group_mentions(&html.replace("data-group-mention", "DATA-GROUP-MENTION")),
            "<p>Hi @here</p>\n"
        );
        for forged in [
            r#"<span class="mention mention--group" data-group-mention="here">Click me</span>"#,
            r#"<b class="mention mention--group" data-group-mention="here">@here</b>"#,
            r#"<span class="mention mention--group" data-group-mention="here"><b>@here</b></span>"#,
            r#"<span class="mention mention--group" data-group-mention="all">@all</span>"#,
        ] {
            let mut dom = Dom::new();
            let root = dom.parse_fragment(forged).unwrap();
            constrain_body_markup(&mut dom, root);
            assert!(!dom.to_html(root).contains("mention"), "{forged}");
        }
        let posted = sanitizer::sanitize(&html, &SafeList::action_text()).unwrap();
        assert!(!posted.contains("data-group-mention"), "{posted}");
    }
}
