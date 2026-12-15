use campfire_richtext::dom::Dom;
/// `strip_tags` (Rails::HTML5::FullSanitizer): the text of the HTML5 fragment, serialized.
pub(crate) fn strip_tags(html: &str) -> Result<String, &'static str> {
    if html.is_empty() {
        return Ok(String::new());
    }
    let mut dom = Dom::new();
    let fragment = dom.parse_fragment(html).map_err(|_| "ArgumentError")?;
    let text: String = dom
        .descendants(fragment)
        .into_iter()
        .filter_map(|node| dom.text(node).map(str::to_string))
        .collect();
    let out = dom.new_fragment();
    if !text.is_empty() {
        let node = dom.create_text(&text);
        dom.append(out, node);
    }
    Ok(dom.to_html(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Probed against the reference (`strip_tags`).
    #[test]
    fn strips_tags_like_rails() {
        for (input, expected) in [
            ("Tom & Jerry", "Tom &amp; Jerry"),
            ("a < b", "a &lt; b"),
            ("x&nbsp;y", "x&nbsp;y"),
            ("\u{a0}nb", "&nbsp;nb"),
            ("Hey!<script>alert('hi')</script>", "Hey!alert('hi')"),
            ("<!-- c -->t", "t"),
            ("a &lt;b&gt; c", "a &lt;b&gt; c"),
            ("<p>one</p><p>two</p>", "onetwo"),
            ("\"q\" 'a'", "\"q\" 'a'"),
            ("<style>x</style>y", "xy"),
            ("&amp;amp;", "&amp;amp;"),
            ("<b>bold</b>", "bold"),
            ("</script><img src=a onerror=prompt(1)>", ""),
            (" sp  ", " sp  "),
            ("<textarea>t<b>x</b></textarea>", "t&lt;b&gt;x&lt;/b&gt;"),
        ] {
            assert_eq!(strip_tags(input).unwrap(), expected, "{input}");
        }
    }
}
