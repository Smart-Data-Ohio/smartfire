//! A small arena DOM that behaves like the Nokogiri HTML5 (Gumbo) trees Action Text works on.
//!
//! Parsing goes through html5ever, which implements the same WHATWG tree construction
//! algorithm as Gumbo. Serialization reproduces Nokogiri's `html_standard_serialize`
//! (`Nokogiri::HTML5::Node#write_to`), which is what `ActionText::HtmlConversion.node_to_html`
//! and Loofah's `to_html` produce for HTML5 documents.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};

use html5ever::interface::{
    ElemName, ElementFlags, NodeOrText, QuirksMode, Tracer, TreeSink, create_element,
};
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::{
    BufferQueue, Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use html5ever::tree_builder::{TreeBuilder, TreeBuilderOpts};
use html5ever::{Attribute, LocalName, Namespace, QualName, TokenizerResult, local_name, ns};

mod attribute_scan;

pub type NodeId = usize;

/// Gumbo's defaults, which Nokogiri raises `ArgumentError` for exceeding
/// (`Nokogiri::Gumbo::DEFAULT_MAX_TREE_DEPTH`, `DEFAULT_MAX_ATTRIBUTES`).
pub const MAX_TREE_DEPTH: usize = 400;
pub const MAX_ATTRIBUTES: usize = 400;

/// How many elements the parser may hold open, or hold ready to reopen, while it parses. The
/// finished tree is still held to `MAX_TREE_DEPTH` exactly; this bounds what one tag can cost.
const MAX_HELD_ELEMENTS: usize = 4 * MAX_TREE_DEPTH;

/// The work a parse may do: a fixed allowance and a share for each byte of markup. Ordinary
/// documents use a few percent of it. Misnested formatting can make one short tag cost as much as
/// everything still open before it.
const BASE_WORK: usize = 1 << 20;
const WORK_PER_BYTE: usize = 128;
/// What a node counts for, about its size in memory.
const NODE_WORK: usize = 128;
/// What an attribute counts for, besides the length of its value.
const ATTR_WORK: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("Document tree depth limit exceeded")]
    TreeDepthExceeded,
    #[error("Attributes per element limit exceeded")]
    TooManyAttributes,
    #[error("Document complexity limit exceeded")]
    TooComplex,
}

#[derive(Debug, Clone)]
pub struct Attr {
    pub name: QualName,
    pub value: String,
}

impl Attr {
    /// The attribute's name as Nokogiri reports and serializes it ("xlink:href", "href").
    pub fn qualified_name(&self) -> String {
        match &self.name.prefix {
            Some(prefix) => format!("{}:{}", prefix, self.name.local),
            None => self.name.local.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ElementData {
    pub name: QualName,
    pub attrs: Vec<Attr>,
}

#[derive(Debug, Clone)]
pub enum NodeData {
    Document,
    Fragment,
    Element(ElementData),
    Text(String),
    Comment(String),
    Doctype(String),
}

#[derive(Debug, Clone)]
pub struct Node {
    pub data: NodeData,
    parent: Option<NodeId>,
    previous: Option<NodeId>,
    next: Option<NodeId>,
    first_child: Option<NodeId>,
    last_child: Option<NodeId>,
}

impl Node {
    fn new(data: NodeData) -> Self {
        Node {
            data,
            parent: None,
            previous: None,
            next: None,
            first_child: None,
            last_child: None,
        }
    }

    /// The same node in an arena where every id is `offset` higher.
    fn shifted(self, offset: usize) -> Self {
        let shift = |id: Option<NodeId>| id.map(|id| id + offset);
        Node {
            data: self.data,
            parent: shift(self.parent),
            previous: shift(self.previous),
            next: shift(self.next),
            first_child: shift(self.first_child),
            last_child: shift(self.last_child),
        }
    }
}

/// A node's children in order.
#[derive(Clone)]
pub struct Children<'a> {
    dom: &'a Dom,
    next: Option<NodeId>,
}

impl Iterator for Children<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        let current = self.next?;
        #[cfg(test)]
        steps::add(1);
        self.next = self.dom.nodes[current].next;
        Some(current)
    }
}

#[derive(Debug, Default, Clone)]
pub struct Dom {
    nodes: Vec<Node>,
}

/// The context a fragment is parsed in: Nokogiri parses `Document#fragment` in a `body`
/// context and `Node#fragment` (used by `replace`, `inner_html=`) in the node's own context.
#[derive(Debug, Clone)]
pub struct Context {
    pub name: QualName,
}

impl Context {
    pub fn body() -> Self {
        Self::html("body")
    }

    pub fn html(local: &str) -> Self {
        Context {
            name: QualName::new(None, ns!(html), LocalName::from(local)),
        }
    }
}

impl Dom {
    pub fn new() -> Self {
        Dom { nodes: Vec::new() }
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }

    fn push(&mut self, data: NodeData) -> NodeId {
        self.nodes.push(Node::new(data));
        self.nodes.len() - 1
    }

    pub fn new_fragment(&mut self) -> NodeId {
        self.push(NodeData::Fragment)
    }

    pub fn create_element(&mut self, local: &str, attrs: &[(&str, &str)]) -> NodeId {
        let attrs = attrs
            .iter()
            .map(|(k, v)| Attr {
                name: QualName::new(None, ns!(), LocalName::from(*k)),
                value: v.to_string(),
            })
            .collect();
        self.push(NodeData::Element(ElementData {
            name: QualName::new(None, ns!(html), LocalName::from(local)),
            attrs,
        }))
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        self.push(NodeData::Text(text.to_string()))
    }

    pub fn children(&self, id: NodeId) -> Children<'_> {
        Children {
            dom: self,
            next: self.nodes[id].first_child,
        }
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].parent
    }

    pub fn element(&self, id: NodeId) -> Option<&ElementData> {
        match &self.nodes[id].data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn element_mut(&mut self, id: NodeId) -> Option<&mut ElementData> {
        match &mut self.nodes[id].data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn is_element(&self, id: NodeId) -> bool {
        matches!(self.nodes[id].data, NodeData::Element(_))
    }

    pub fn is_text(&self, id: NodeId) -> bool {
        matches!(self.nodes[id].data, NodeData::Text(_))
    }

    /// Nokogiri's `Node#name`: the local name for elements, "text", "comment" and so on otherwise.
    pub fn name(&self, id: NodeId) -> Cow<'_, str> {
        match &self.nodes[id].data {
            NodeData::Element(e) => Cow::Borrowed(&*e.name.local),
            NodeData::Text(_) => Cow::Borrowed("text"),
            NodeData::Comment(_) => Cow::Borrowed("comment"),
            NodeData::Fragment => Cow::Borrowed("#document-fragment"),
            NodeData::Document => Cow::Borrowed("document"),
            NodeData::Doctype(n) => Cow::Owned(n.clone()),
        }
    }

    /// The element's local name, if `id` is an element.
    pub fn local_name(&self, id: NodeId) -> Option<&str> {
        self.element(id).map(|e| &*e.name.local)
    }

    /// Keeps the element's attributes and children, and changes its tag.
    pub fn set_local_name(&mut self, id: NodeId, local: &str) {
        if let Some(element) = self.element_mut(id) {
            element.name.local = LocalName::from(local);
        }
    }

    pub fn is_html_element(&self, id: NodeId) -> bool {
        self.element(id).is_some_and(|e| e.name.ns == ns!(html))
    }

    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.element(id)?
            .attrs
            .iter()
            .find(|a| a.qualified_name() == name)
            .map(|a| a.value.as_str())
    }

    pub fn has_attr(&self, id: NodeId, name: &str) -> bool {
        self.attr(id, name).is_some()
    }

    /// Nokogiri's `node[name] = value`: updates in place, or appends a new attribute.
    pub fn set_attr(&mut self, id: NodeId, name: &str, value: &str) {
        if let Some(element) = self.element_mut(id) {
            if let Some(attr) = element
                .attrs
                .iter_mut()
                .find(|a| a.qualified_name() == name)
            {
                attr.value = value.to_string();
            } else {
                element.attrs.push(Attr {
                    name: QualName::new(None, ns!(), LocalName::from(name)),
                    value: value.to_string(),
                });
            }
        }
    }

    pub fn remove_attr(&mut self, id: NodeId, name: &str) -> Option<String> {
        let element = self.element_mut(id)?;
        let index = element
            .attrs
            .iter()
            .position(|a| a.qualified_name() == name)?;
        Some(element.attrs.remove(index).value)
    }

    pub fn attrs(&self, id: NodeId) -> Vec<(String, String)> {
        self.element(id)
            .map(|e| {
                e.attrs
                    .iter()
                    .map(|a| (a.qualified_name(), a.value.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Element children only (Nokogiri's `Node#elements`).
    pub fn element_children(&self, id: NodeId) -> Vec<NodeId> {
        self.children(id).filter(|&c| self.is_element(c)).collect()
    }

    /// The element siblings before `id`, nearest first.
    pub fn previous_elements(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.nodes[id].previous, |&n| self.nodes[n].previous)
            .inspect(|_| {
                #[cfg(test)]
                steps::add(1);
            })
            .filter(|&n| self.is_element(n))
    }

    /// All descendants in document order, excluding `id` itself.
    pub fn descendants(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut current = self.nodes[id].first_child;
        while let Some(node) = current {
            #[cfg(test)]
            steps::add(1);
            out.push(node);
            current = self.nodes[node]
                .first_child
                .or_else(|| self.following(node, id));
        }
        out
    }

    /// The node after `node`'s subtree in document order, within `root`.
    fn following(&self, mut node: NodeId, root: NodeId) -> Option<NodeId> {
        while node != root {
            if let Some(next) = self.nodes[node].next {
                return Some(next);
            }
            node = self.nodes[node].parent?;
        }
        None
    }

    pub fn ancestors(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut current = self.parent(id);
        while let Some(p) = current {
            #[cfg(test)]
            steps::add(1);
            out.push(p);
            current = self.parent(p);
        }
        out
    }

    pub fn detach(&mut self, id: NodeId) {
        let Some(parent) = self.nodes[id].parent.take() else {
            return;
        };
        let previous = self.nodes[id].previous.take();
        let next = self.nodes[id].next.take();
        match previous {
            Some(previous) => self.nodes[previous].next = next,
            None => self.nodes[parent].first_child = next,
        }
        match next {
            Some(next) => self.nodes[next].previous = previous,
            None => self.nodes[parent].last_child = previous,
        }
    }

    pub fn append(&mut self, parent: NodeId, child: NodeId) {
        self.detach(child);
        let previous = self.nodes[parent].last_child.replace(child);
        match previous {
            Some(previous) => self.nodes[previous].next = Some(child),
            None => self.nodes[parent].first_child = Some(child),
        }
        self.nodes[child].parent = Some(parent);
        self.nodes[child].previous = previous;
    }

    pub fn insert_before(&mut self, reference: NodeId, new: NodeId) {
        self.detach(new);
        let parent = self.nodes[reference]
            .parent
            .expect("reference node has a parent");
        let previous = self.nodes[reference].previous.replace(new);
        match previous {
            Some(previous) => self.nodes[previous].next = Some(new),
            None => self.nodes[parent].first_child = Some(new),
        }
        self.nodes[new].parent = Some(parent);
        self.nodes[new].previous = previous;
        self.nodes[new].next = Some(reference);
    }

    /// The text content of a node, as libxml2's `xmlNodeGetContent` computes it.
    pub fn text_content(&self, id: NodeId) -> String {
        match &self.nodes[id].data {
            NodeData::Text(t) | NodeData::Comment(t) => t.clone(),
            _ => {
                let mut out = String::new();
                for d in self.descendants(id) {
                    if let NodeData::Text(t) = &self.nodes[d].data {
                        out.push_str(t);
                    }
                }
                out
            }
        }
    }

    pub fn text(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].data {
            NodeData::Text(t) => Some(t),
            _ => None,
        }
    }

    pub fn deep_clone(&mut self, id: NodeId) -> NodeId {
        let data = self.nodes[id].data.clone();
        let copy = self.push(data);
        let mut child = self.nodes[id].first_child;
        while let Some(original) = child {
            let child_copy = self.deep_clone(original);
            self.append(copy, child_copy);
            child = self.nodes[original].next;
        }
        copy
    }

    // --- Parsing -----------------------------------------------------------------------------

    /// `Nokogiri::HTML5::Document#fragment(html)`: a new fragment parsed in a `body` context.
    pub fn parse_fragment(&mut self, html: &str) -> Result<NodeId, ParseError> {
        let fragment = self.new_fragment();
        for node in self.parse_nodes(html, &Context::body())? {
            self.append(fragment, node);
        }
        Ok(fragment)
    }

    /// The context Nokogiri uses when parsing markup for a node (`Node#fragment`).
    pub fn context_for(&self, id: NodeId) -> Context {
        match &self.nodes[id].data {
            NodeData::Element(e) => Context {
                name: e.name.clone(),
            },
            // Gumbo falls back to a body context for anything that isn't an element
            _ => Context::body(),
        }
    }

    /// Parses `html` in the given context and returns the resulting top-level nodes, detached.
    pub fn parse_nodes(
        &mut self,
        html: &str,
        context: &Context,
    ) -> Result<Vec<NodeId>, ParseError> {
        let parsed = parse_with_html5ever(html, context)?;
        check_limits(&parsed)?;
        let offset = self.nodes.len();
        let top: Vec<NodeId> = parsed
            .children(fragment_root(&parsed))
            .map(|c| c + offset)
            .collect();
        self.nodes
            .extend(parsed.nodes.into_iter().map(|node| node.shifted(offset)));
        for &n in &top {
            self.detach(n);
        }
        Ok(top)
    }

    /// Nokogiri's `node.inner_html = html` (via `children=`), parsed in the node's context.
    pub fn set_inner_html(&mut self, id: NodeId, html: &str) -> Result<(), ParseError> {
        let context = self.context_for(id);
        let new_children = self.parse_nodes(html, &context)?;
        while let Some(child) = self.nodes[id].first_child {
            self.detach(child);
        }
        for child in new_children {
            self.append(id, child);
        }
        Ok(())
    }

    /// Nokogiri's `node.replace(html)`: the markup is parsed in the context of the node's parent.
    pub fn replace_with_html(&mut self, id: NodeId, html: &str) -> Result<(), ParseError> {
        let Some(parent) = self.parent(id) else {
            return Ok(());
        };
        let context = self.context_for(parent);
        let replacements = self.parse_nodes(html, &context)?;
        for n in replacements {
            self.insert_before(id, n);
        }
        self.detach(id);
        Ok(())
    }

    /// Replaces a node with other (detached) nodes.
    pub fn replace_with_nodes(&mut self, id: NodeId, replacements: &[NodeId]) {
        if self.parent(id).is_none() {
            return;
        }
        for &n in replacements {
            self.insert_before(id, n);
        }
        self.detach(id);
    }

    // --- Serialization -----------------------------------------------------------------------

    /// `node.to_html` for an HTML5 document: the node itself (children only for a fragment).
    pub fn to_html(&self, id: NodeId) -> String {
        self.serialize(id, AttributeEscaping::Nokogiri)
    }

    /// `to_html`, but with `<` and `>` escaped in attribute values as well, as the current HTML
    /// serialization algorithm does. Nokogiri leaves them raw, which lets auto_link's regular
    /// expressions mistake an attribute value for text.
    pub fn to_html_with_escaped_attribute_brackets(&self, id: NodeId) -> String {
        self.serialize(id, AttributeEscaping::Brackets)
    }

    fn serialize(&self, id: NodeId, escaping: AttributeEscaping) -> String {
        let mut out = String::new();
        match self.nodes[id].data {
            NodeData::Fragment | NodeData::Document => {
                self.serialize_children(id, escaping, &mut out)
            }
            _ => self.serialize_node(id, escaping, &mut out),
        }
        out
    }

    pub fn inner_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.serialize_children(id, AttributeEscaping::Nokogiri, &mut out);
        out
    }

    fn serialize_children(&self, id: NodeId, escaping: AttributeEscaping, out: &mut String) {
        for child in self.children(id) {
            self.serialize_node(child, escaping, out);
        }
    }

    fn serialize_node(&self, id: NodeId, escaping: AttributeEscaping, out: &mut String) {
        match &self.nodes[id].data {
            NodeData::Element(e) => {
                let tag = serialized_tag_name(&e.name);
                out.push('<');
                out.push_str(&tag);
                for attr in &e.attrs {
                    out.push(' ');
                    out.push_str(&attr.qualified_name());
                    out.push_str("=\"");
                    escape_attribute(&attr.value, escaping, out);
                    out.push('"');
                }
                out.push('>');
                if e.name.ns == ns!(html) && is_void_element(&e.name.local) {
                    return;
                }
                self.serialize_children(id, escaping, out);
                out.push_str("</");
                out.push_str(&tag);
                out.push('>');
            }
            NodeData::Text(text) => {
                let raw = self.parent(id).is_some_and(|p| {
                    self.element(p).is_some_and(|e| {
                        e.name.ns == ns!(html) && is_raw_text_element(&e.name.local)
                    })
                });
                if raw {
                    out.push_str(text);
                } else {
                    escape_text(text, out);
                }
            }
            NodeData::Comment(text) => {
                out.push_str("<!--");
                out.push_str(text);
                out.push_str("-->");
            }
            NodeData::Doctype(name) => {
                out.push_str("<!DOCTYPE ");
                out.push_str(name);
                out.push('>');
            }
            NodeData::Fragment | NodeData::Document => self.serialize_children(id, escaping, out),
        }
    }
}

fn serialized_tag_name(name: &QualName) -> String {
    if name.ns == ns!(html) || name.ns == ns!(svg) || name.ns == ns!(mathml) {
        name.local.to_string()
    } else {
        match &name.prefix {
            Some(p) => format!("{}:{}", p, name.local),
            None => name.local.to_string(),
        }
    }
}

pub fn is_void_element(local: &str) -> bool {
    matches!(
        local,
        "area"
            | "base"
            | "basefont"
            | "bgsound"
            | "br"
            | "col"
            | "embed"
            | "frame"
            | "hr"
            | "img"
            | "input"
            | "keygen"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn is_raw_text_element(local: &str) -> bool {
    matches!(
        local,
        "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext" | "noscript"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttributeEscaping {
    Nokogiri,
    Brackets,
}

fn escape_attribute(value: &str, escaping: AttributeEscaping, out: &mut String) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '"' => out.push_str("&quot;"),
            '<' if escaping == AttributeEscaping::Brackets => out.push_str("&lt;"),
            '>' if escaping == AttributeEscaping::Brackets => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

fn escape_text(value: &str, out: &mut String) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

// --- html5ever glue ------------------------------------------------------------------------------

fn check_limits(parsed: &Dom) -> Result<(), ParseError> {
    let root = fragment_root(parsed);
    let mut stack: Vec<(NodeId, usize)> = parsed.children(root).map(|c| (c, 1)).collect();
    while let Some((n, depth)) = stack.pop() {
        if let NodeData::Element(e) = &parsed.nodes[n].data {
            if depth > MAX_TREE_DEPTH {
                return Err(ParseError::TreeDepthExceeded);
            }
            if e.attrs.len() > MAX_ATTRIBUTES {
                return Err(ParseError::TooManyAttributes);
            }
            stack.extend(parsed.children(n).map(|c| (c, depth + 1)));
        }
    }
    Ok(())
}

/// html5ever puts the fragment's nodes under an `html` element beneath the document.
fn fragment_root(parsed: &Dom) -> NodeId {
    parsed
        .children(0)
        .find(|&c| {
            parsed
                .element(c)
                .is_some_and(|e| e.name.local == local_name!("html"))
        })
        .unwrap_or(0)
}

/// `html5ever::driver::parse_fragment`, with its tree builder behind a `LimitedBuilder`.
fn parse_with_html5ever(html: &str, context: &Context) -> Result<Dom, ParseError> {
    if attribute_scan::exceeds(html, 4 * MAX_ATTRIBUTES) {
        return Err(ParseError::TooManyAttributes);
    }
    let opts = TreeBuilderOpts {
        // Gumbo parses without scripting, so <noscript> content is markup rather than raw text
        scripting_enabled: false,
        quirks_mode: QuirksMode::NoQuirks,
        ..Default::default()
    };
    let sink = Sink {
        dom: RefCell::new(Dom {
            nodes: vec![Node::new(NodeData::Document)],
        }),
        work: Cell::new(0),
    };
    let context_element = create_element(&sink, context.name.clone(), Vec::new());
    let builder = TreeBuilder::new_for_fragment(sink, context_element, None, opts);
    let tokenizer_opts = TokenizerOpts {
        initial_state: Some(builder.tokenizer_state_for_context_elem(false)),
        ..Default::default()
    };
    let limited = LimitedBuilder {
        builder,
        max_work: BASE_WORK + WORK_PER_BYTE * html.len(),
        stale_markers: Cell::new(0),
        exceeded: Cell::new(None),
    };
    let tokenizer = Tokenizer::new(limited, tokenizer_opts);
    let input = BufferQueue::default();
    input.push_back(StrTendril::from(html));
    while let TokenizerResult::Script(_) = tokenizer.feed(&input) {}
    tokenizer.end();
    match tokenizer.sink.exceeded.get() {
        Some(limit) => Err(limit.into()),
        None => Ok(tokenizer.sink.builder.sink.dom.into_inner()),
    }
}

#[derive(Debug, Clone, Copy)]
enum Limit {
    Depth,
    Attributes,
    Work,
}

impl From<Limit> for ParseError {
    fn from(limit: Limit) -> Self {
        match limit {
            Limit::Depth => ParseError::TreeDepthExceeded,
            Limit::Attributes => ParseError::TooManyAttributes,
            Limit::Work => ParseError::TooComplex,
        }
    }
}

/// Hands tokens to the tree builder until a limit is exceeded, and drops the rest.
struct LimitedBuilder {
    builder: TreeBuilder<NodeId, Sink>,
    max_work: usize,
    /// At most how many markers the tree builder's list of formatting elements holds for elements
    /// that are no longer open.
    stale_markers: Cell<usize>,
    exceeded: Cell<Option<Limit>>,
}

impl LimitedBuilder {
    /// The limit that handling one more tag would exceed.
    fn limit_for_tag(&self, tag: &Tag) -> Option<Limit> {
        if tag.attrs.len() > MAX_ATTRIBUTES {
            return Some(Limit::Attributes);
        }
        let sink = &self.builder.sink;
        let held = HeldElements {
            sink,
            count: Cell::new(0),
            attributes: Cell::new(0),
            cells: Cell::new(0),
            templates: Cell::new(0),
        };
        self.builder.trace_handles(&held);
        if held.count.get() > MAX_HELD_ELEMENTS {
            return Some(Limit::Depth);
        }
        self.count_stale_markers(tag, &held);
        // The tree builder may compare the tag with every element and marker it holds
        sink.add_work(held.count.get() + held.attributes.get() + self.stale_markers.get());
        self.limit_for_work()
    }

    /// Opening an object, a cell, a caption or a template adds a marker, and closing one removes
    /// the last. An object can also be closed by the end of what it's in, which leaves a marker,
    /// and a template closes every cell and caption opened in it but removes only one.
    fn count_stale_markers(&self, tag: &Tag, held: &HeldElements) {
        let added = match (tag.kind, &tag.name) {
            (
                TagKind::StartTag,
                &local_name!("applet") | &local_name!("marquee") | &local_name!("object"),
            ) => 1,
            (TagKind::EndTag, &local_name!("template")) if held.templates.get() > 0 => {
                held.cells.get()
            }
            _ => 0,
        };
        self.stale_markers.set(self.stale_markers.get() + added);
    }

    fn limit_for_work(&self) -> Option<Limit> {
        (self.builder.sink.work.get() > self.max_work).then_some(Limit::Work)
    }
}

impl TokenSink for LimitedBuilder {
    type Handle = NodeId;

    fn process_token(&self, token: Token, line_number: u64) -> TokenSinkResult<NodeId> {
        if self.exceeded.get().is_none() {
            self.exceeded.set(match &token {
                Token::TagToken(tag) => self.limit_for_tag(tag),
                _ => self.limit_for_work(),
            });
        }
        if self.exceeded.get().is_some() {
            return TokenSinkResult::Continue;
        }
        self.builder.process_token(token, line_number)
    }

    fn end(&self) {
        self.builder.end();
    }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        self.builder
            .adjusted_current_node_present_but_not_in_html_namespace()
    }
}

/// Counts the elements the tree builder holds, open or waiting to be reopened, and their
/// attributes, and which are table cells, captions and templates.
struct HeldElements<'a> {
    sink: &'a Sink,
    count: Cell<usize>,
    attributes: Cell<usize>,
    cells: Cell<usize>,
    templates: Cell<usize>,
}

impl Tracer for HeldElements<'_> {
    type Handle = NodeId;

    fn trace_handle(&self, node: &NodeId) {
        self.count.set(self.count.get() + 1);
        if let Some(element) = self.sink.dom.borrow().element(*node) {
            self.attributes
                .set(self.attributes.get() + element.attrs.len());
            let kind = match element.name.local {
                local_name!("td") | local_name!("th") | local_name!("caption") => &self.cells,
                local_name!("template") => &self.templates,
                _ => return,
            };
            kind.set(kind.get() + 1);
        }
    }
}

struct Sink {
    dom: RefCell<Dom>,
    /// What building the tree has cost so far, in the unit of `BASE_WORK`.
    work: Cell<usize>,
}

#[derive(Debug)]
struct OwnedName(QualName);

impl ElemName for OwnedName {
    fn ns(&self) -> &Namespace {
        &self.0.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.0.local
    }
}

impl Sink {
    fn add_work(&self, work: usize) {
        self.work.set(self.work.get().saturating_add(work));
    }

    fn new_node(&self, data: NodeData) -> NodeId {
        self.add_work(NODE_WORK);
        self.dom.borrow_mut().push(data)
    }

    /// Inserts before `reference`, or as the last child of `parent` when there is none.
    fn insert(&self, parent: NodeId, reference: Option<NodeId>, child: NodeOrText<NodeId>) {
        let node = match child {
            NodeOrText::AppendNode(node) => node,
            NodeOrText::AppendText(text) => {
                // Adjacent text merges into the preceding text node, as in the DOM
                let mut dom = self.dom.borrow_mut();
                let previous = match reference {
                    Some(reference) => dom.nodes[reference].previous,
                    None => dom.nodes[parent].last_child,
                };
                if let Some(previous) = previous
                    && let NodeData::Text(existing) = &mut dom.nodes[previous].data
                {
                    existing.push_str(&text);
                    return;
                }
                drop(dom);
                self.new_node(NodeData::Text(text.to_string()))
            }
        };
        let mut dom = self.dom.borrow_mut();
        match reference {
            Some(reference) => dom.insert_before(reference, node),
            None => dom.append(parent, node),
        }
    }
}

impl TreeSink for Sink {
    type Handle = NodeId;
    type Output = Dom;
    type ElemName<'a> = OwnedName;

    fn finish(self) -> Dom {
        self.dom.into_inner()
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> NodeId {
        0
    }

    fn elem_name<'a>(&'a self, target: &'a NodeId) -> OwnedName {
        #[cfg(test)]
        steps::add(1);
        match self.dom.borrow().element(*target) {
            Some(e) => OwnedName(e.name.clone()),
            None => panic!("not an element"),
        }
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        _flags: ElementFlags,
    ) -> NodeId {
        let mut seen: Vec<Attr> = Vec::with_capacity(attrs.len());
        for a in attrs {
            if !seen.iter().any(|s| s.name == a.name) {
                seen.push(Attr {
                    name: a.name,
                    value: a.value.to_string(),
                });
            }
        }
        self.add_work(seen.iter().map(|a| ATTR_WORK + a.value.len()).sum());
        self.new_node(NodeData::Element(ElementData { name, attrs: seen }))
    }

    fn create_comment(&self, text: StrTendril) -> NodeId {
        self.new_node(NodeData::Comment(text.to_string()))
    }

    fn create_pi(&self, _target: StrTendril, data: StrTendril) -> NodeId {
        self.new_node(NodeData::Comment(data.to_string()))
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        self.insert(*parent, None, child);
    }

    fn append_based_on_parent_node(
        &self,
        element: &NodeId,
        prev_element: &NodeId,
        child: NodeOrText<NodeId>,
    ) {
        if self.dom.borrow().parent(*element).is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
        let node = self.new_node(NodeData::Doctype(name.to_string()));
        self.append(&0, NodeOrText::AppendNode(node));
    }

    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        // libxml2 has no template contents: Nokogiri keeps them as ordinary children
        *target
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        let parent = self
            .dom
            .borrow()
            .parent(*sibling)
            .expect("sibling has a parent");
        self.insert(parent, Some(*sibling), new_node);
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        if let Some(e) = self.dom.borrow_mut().element_mut(*target) {
            // The root takes the attributes of every <html> tag, however many it already has
            self.add_work(e.attrs.len() * attrs.len());
            for a in attrs {
                if !e.attrs.iter().any(|existing| existing.name == a.name) {
                    e.attrs.push(Attr {
                        name: a.name,
                        value: a.value.to_string(),
                    });
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &NodeId) {
        self.dom.borrow_mut().detach(*target);
    }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        let mut dom = self.dom.borrow_mut();
        while let Some(child) = dom.nodes[*node].first_child {
            dom.append(*new_parent, child);
        }
    }
}

/// Counts what a test's thread reads (nodes, or bytes of a source), to show that work grows with
/// the input's length.
#[cfg(test)]
pub(crate) mod steps {
    use std::cell::Cell;

    thread_local!(static STEPS: Cell<usize> = const { Cell::new(0) });

    pub(crate) fn add(steps: usize) {
        STEPS.set(STEPS.get() + steps);
    }

    pub(crate) fn during(work: impl FnOnce()) -> usize {
        let before = STEPS.get();
        work();
        STEPS.get() - before
    }

    /// Asserts that `work` on eight times the input takes at most about eight times the steps.
    #[track_caller]
    pub(crate) fn assert_linear(size: usize, mut work: impl FnMut(usize)) {
        let small = during(|| work(size));
        let large = during(|| work(8 * size));
        assert!(small > 0, "nothing was counted");
        assert!(large <= 10 * small, "{small} steps became {large}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(html: &str) -> String {
        let mut dom = Dom::new();
        let f = dom.parse_fragment(html).unwrap();
        dom.to_html(f)
    }

    #[test]
    fn gumbo_adoption_agency_keeps_the_fourth_formatting_element_on_the_stack() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../tests/markdown/parser.json")).unwrap();
        for case in cases.as_array().unwrap() {
            assert_eq!(
                roundtrip(case["input"].as_str().unwrap()),
                case["output"].as_str().unwrap()
            );
        }
    }

    #[test]
    fn serializes_like_nokogiri() {
        assert_eq!(roundtrip("<td>x</td>"), "x");
        assert_eq!(
            roundtrip("<p><table><tr><td>a</td></tr></table>"),
            "<p></p><table><tbody><tr><td>a</td></tr></tbody></table>"
        );
        assert_eq!(
            roundtrip("<a title='a<b>c' href=\"x&y\u{a0}z\">t&lt;\u{a0}>\"'</a>"),
            "<a title=\"a<b>c\" href=\"x&amp;y&nbsp;z\">t&lt;&nbsp;&gt;\"'</a>"
        );
        let mut dom = Dom::new();
        let f = dom.parse_fragment("<a title='a<b>c'>d>e</a>").unwrap();
        assert_eq!(
            dom.to_html_with_escaped_attribute_brackets(f),
            "<a title=\"a&lt;b&gt;c\">d&gt;e</a>"
        );
        assert_eq!(roundtrip("<pre>\n\nx</pre>"), "<pre>\nx</pre>");
        assert_eq!(
            roundtrip("<noscript><b>x</b></noscript>"),
            "<noscript><b>x</b></noscript>"
        );
        assert_eq!(roundtrip("<?php x ?>"), "<!--?php x ?-->");
        assert_eq!(
            roundtrip("<SVG viewBox='0 0 1 1'><CLIPPATH/></SVG>"),
            "<svg viewBox=\"0 0 1 1\"><clipPath></clipPath></svg>"
        );
    }

    #[test]
    fn enforces_gumbo_limits() {
        let mut dom = Dom::new();
        assert!(dom.parse_fragment(&"<b>".repeat(400)).is_ok());
        assert_eq!(
            dom.parse_fragment(&"<b>".repeat(401)),
            Err(ParseError::TreeDepthExceeded)
        );
    }

    fn parse_error(html: &str) -> Option<ParseError> {
        Dom::new().parse_fragment(html).err()
    }

    #[test]
    fn stops_building_a_tree_that_is_far_too_deep() {
        for tag in ["<div>", "<b>", "<ul><li>", "<table><tr><td>", "<svg><g>"] {
            let html = tag.repeat(100_000);
            let steps = steps::during(|| {
                assert_eq!(parse_error(&html), Some(ParseError::TreeDepthExceeded));
            });
            // One step for each element held open, for each tag up to the limit, a few times over
            assert!(steps < 10 * MAX_HELD_ELEMENTS.pow(2), "{tag}: {steps}");
        }
    }

    #[test]
    fn stops_at_elements_left_open_outside_the_tree_depth() {
        // Each closed <a> moves the <div> back up but leaves the elements around it open
        let html = format!("<a>{}<div></a>", "<b><i><u><s><em>".repeat(70)).repeat(200);
        assert_eq!(parse_error(&html), Some(ParseError::TreeDepthExceeded));
    }

    #[test]
    fn stops_when_formatting_is_reopened_too_often() {
        let formatting: String = (0..390).map(|n| format!("<b id={n}>")).collect();
        let reopened = format!("<p>{formatting}</p>{}", "<p>x</p>".repeat(20_000));
        assert_eq!(parse_error(&reopened), Some(ParseError::TooComplex));

        let long_value = format!("<p><b title={}>", "x".repeat(50_000));
        let copied = format!("{long_value}</p>{}", "<p>x</p>".repeat(2_000));
        assert_eq!(parse_error(&copied), Some(ParseError::TooComplex));
    }

    #[test]
    fn stops_when_the_root_collects_too_many_attributes() {
        let html = |tags: usize| -> String {
            (0..tags)
                .map(|tag| {
                    let names: String = (0..300).map(|n| format!(" a{tag}-{n}")).collect();
                    format!("<html{names}>")
                })
                .collect()
        };
        assert_eq!(parse_error(&html(2)), None);
        assert_eq!(parse_error(&html(100)), Some(ParseError::TooComplex));
    }

    #[test]
    fn stops_when_closed_elements_leave_too_many_markers() {
        let nested = format!("<template>{}</template>", "<table><td>".repeat(50));
        for html in [
            format!("<table>{}", "<td><object>".repeat(20_000)),
            "<table><object></table>".repeat(10_000),
            nested.repeat(300),
        ] {
            assert_eq!(parse_error(&html), Some(ParseError::TooComplex));
        }
        let closed = "<table><td><object data=a>b</object><td>c</table>";
        assert_eq!(parse_error(&closed.repeat(1_000)), None);
        let template = "<template><table><td>a</table></template>";
        assert_eq!(parse_error(&template.repeat(2_000)), None);
    }

    #[test]
    fn reopens_the_formatting_real_documents_leave_open() {
        let paragraph =
            "<p><font color=red face=Arial><b>Some words, as mail clients write them.</p>";
        assert_eq!(parse_error(&paragraph.repeat(190)), None);
        let line = "<p><b style=\"font-family: Arial; color: black\">A line of text</p>";
        assert_eq!(parse_error(&line.repeat(350)), None);
        let deep = format!(
            "{}{}",
            "<div>".repeat(398),
            "<p>One <b>line</b></p>".repeat(2_000)
        );
        assert_eq!(parse_error(&deep), None);
    }

    #[test]
    fn limits_attributes_before_the_tag_is_read() {
        let tag = |count: usize| {
            let names: String = (0..count).map(|n| format!(" a{n}")).collect();
            format!("<b{names}>")
        };
        assert_eq!(parse_error(&tag(MAX_ATTRIBUTES)), None);
        assert_eq!(
            parse_error(&tag(MAX_ATTRIBUTES + 1)),
            Some(ParseError::TooManyAttributes)
        );
        // Far over the limit, the parse never starts
        let html = tag(10_000);
        let steps = steps::during(|| {
            assert_eq!(parse_error(&html), Some(ParseError::TooManyAttributes));
        });
        assert_eq!(steps, 0);
    }

    #[test]
    fn edits_keep_siblings_in_order() {
        let mut dom = Dom::new();
        let root = dom.parse_fragment("<i>1</i><i>2</i><i>3</i>").unwrap();
        let [first, second, third] = dom.children(root).collect::<Vec<_>>()[..] else {
            panic!("three children");
        };
        dom.detach(second);
        assert_eq!(dom.to_html(root), "<i>1</i><i>3</i>");
        dom.insert_before(first, second);
        assert_eq!(dom.to_html(root), "<i>2</i><i>1</i><i>3</i>");
        dom.append(root, second);
        assert_eq!(dom.to_html(root), "<i>1</i><i>3</i><i>2</i>");
        let copy = dom.deep_clone(third);
        dom.insert_before(third, copy);
        assert_eq!(dom.to_html(root), "<i>1</i><i>3</i><i>3</i><i>2</i>");
        dom.replace_with_nodes(first, &[]);
        dom.detach(second);
        assert_eq!(dom.children(root).last(), Some(third));
        assert_eq!(dom.previous_elements(third).count(), 1);
        dom.set_inner_html(root, "<u>4</u>5").unwrap();
        assert_eq!(dom.to_html(root), "<u>4</u>5");
        assert_eq!(dom.parent(third), None);
    }
    #[test]
    fn parsing_takes_steps_in_proportion_to_the_markup() {
        for part in [
            "<p>One <b>two</b><br>three</p>",
            "<ul><li>One<li>Two</ul>",
            "<table><tr><td>a<td>b</table>",
            "<table>text<tr><td>a</table>",
            "<b><p>misnested</b></p>",
        ] {
            steps::assert_linear(500, |times| {
                Dom::new().parse_fragment(&part.repeat(times)).unwrap();
            });
        }
    }
}
