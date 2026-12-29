//! Images and links of files in an agent's storage folder, from Markdown to the page. Every
//! other image is dropped, as it always was.
use campfire_richtext::markdown::{self, IconCatalog};
use campfire_richtext::{AttachableResolver, Content, GidLookup, RenderContext, SignedLookup};

struct NoRecords;
impl AttachableResolver for NoRecords {
    fn locate_signed(&self, _: &str) -> SignedLookup {
        SignedLookup::Invalid
    }
    fn find_gid(&self, _: &str) -> GidLookup {
        GidLookup::NotFound
    }
}

const CTX: RenderContext = RenderContext {
    resolver: &NoRecords,
    request_host: None,
};

fn rendered(source: &str) -> String {
    markdown::render(source, &(|_: &str| None), &IconCatalog::default()).unwrap()
}

/// `html` as a message shows it and as a channel doc does.
fn shown(html: &str) -> [String; 2] {
    let stored = Content::load(html, &CTX).unwrap().to_html();
    [
        Content::load(&stored, &CTX)
            .unwrap()
            .to_rendered_message_html_with_layout(&CTX, true)
            .unwrap(),
        markdown::sanitize_presentation(html, &IconCatalog::default(), None).unwrap(),
    ]
}

fn excerpt(source: &str) -> String {
    markdown::plain_text(&rendered(source), &CTX, &IconCatalog::default()).unwrap()
}

const IMAGE: &str = "<img class=\"storage-image\" src=\"/api/v1/storage/12/reports/q4.png\" alt=\"Q4 chart\" loading=\"lazy\">";

#[test]
fn a_storage_image_renders_and_stays_on_the_page() {
    let html = rendered("![Q4 chart](/api/v1/storage/12/reports/q4.png)");
    assert_eq!(html.trim(), format!("<p>{IMAGE}</p>"));
    for page in shown(&html) {
        assert!(page.contains(IMAGE), "{page}");
    }
}

#[test]
fn a_storage_image_sits_among_other_markdown() {
    let html = rendered(
        "# Report\n\nBefore ![Q4 chart](/api/v1/storage/12/reports/q4.png \"title\") after\nnext :smile:\n\n\
         | a |\n|---|\n| ![Q4 chart](/api/v1/storage/12/reports/q4.png) |\n\n\
         [![Q4 chart](/api/v1/storage/12/reports/q4.png)](https://example.com)\n\n\
         ![Q4 chart][chart]\n\n[chart]: /api/v1/storage/12/reports/q4.png",
    );
    assert!(
        html.contains(&format!("Before {IMAGE} after<br>next 😄")),
        "{html}"
    );
    assert!(html.contains(&format!("<td>{IMAGE}</td>")), "{html}");
    assert!(
        html.contains(&format!("rel=\"nofollow noopener noreferrer\">{IMAGE}</a>")),
        "{html}"
    );
    assert_eq!(html.matches(IMAGE).count(), 4, "{html}");
}

#[test]
fn a_storage_url_is_written_one_way() {
    let html = rendered("![x](</api/v1/storage/3/a%20b/%C3%A9\"t.png>)");
    assert!(
        html.contains("src=\"/api/v1/storage/3/a%20b/%C3%A9%22t.png\""),
        "{html}"
    );
}

#[test]
fn a_description_is_only_ever_text() {
    let html =
        rendered("![\"><script>alert(1)</script> **b** `c` ||secret||](/api/v1/storage/1/a.png)");
    assert!(
        !html.contains("<script") && !html.contains("secret"),
        "{html}"
    );
    assert_eq!(html.matches('<').count(), 3, "{html}");
}

#[test]
fn every_other_image_is_still_dropped() {
    for url in [
        "https://example.com/a.png",
        "http://example.com/a.png",
        "//example.com/a.png",
        "data:image/png;base64,AAAA",
        "javascript:alert(1)",
        "/a.png",
        "/users/1/avatar",
        "/rails/active_storage/blobs/1/a.png",
        "a.png",
        "https://example.com/api/v1/storage/1/a.png",
        "//example.com/api/v1/storage/1/a.png",
        "/api/v1/storage/1/../../../session.png",
        "/api/v1/storage/1/%2e%2e/%2E%2E/a.png",
        "/api/v1/storage/1/a%2f..%2f..%2fb.png",
        "/api/v1/storage/1/a%5c..%5cb.png",
        "/api/v1/storage/1/a.png?download=1",
        "/api/v1/storage/1/a.png#x",
        "/api/v1/storage/0/a.png",
        "/api/v1/storage/1/",
        "/api/v1/storage/1/a%00.png",
        "/api/v1/storage/1/a&#10;b.png",
        "</api/v1/storage/1/a b.png>",
        "/api/v1/storage/1/@[/../../../x]",
        "/api/v1/storage/1/<@1>/..",
    ] {
        let html = rendered(&format!("before ![alt text]({url}) after"));
        assert!(!html.contains("<img"), "{url}: {html}");
        for page in shown(&html) {
            assert!(!page.contains("<img"), "{url}: {page}");
        }
    }
}

#[test]
fn a_storage_image_in_another_images_description_is_not_shown() {
    let html = rendered("![x ![y](/api/v1/storage/1/a.png)](https://example.com/a.png)");
    assert!(!html.contains("<img"), "{html}");
}

#[test]
fn stored_markup_cant_borrow_the_storage_image_class() {
    let hostile = "<img class=\"storage-image icon other\" src=\"https://example.com/a.png\" loading=\"eager\">\
                   <p class=\"storage-image\" loading=\"lazy\">x</p>\
                   <img class=\"storage-image other\" src=\"/api/v1/storage/1/a.png\" loading=\"eager\" onerror=\"x()\">";
    let [message, doc] = shown(hostile);
    assert!(
        message.contains("<img class=\"icon\" src=\"https://example.com/a.png\">"),
        "{message}"
    );
    assert!(message.contains("<p>x</p>"), "{message}");
    let image = "<img class=\"storage-image\" src=\"/api/v1/storage/1/a.png\" loading=\"lazy\">";
    assert!(message.contains(image), "{message}");
    assert!(
        !doc.contains("example.com") && !doc.contains("onerror"),
        "{doc}"
    );
}

#[test]
fn links_to_storage_open_in_the_app() {
    let html = rendered("[report](/api/v1/storage/12/reports/q4.md)");
    let link = "<a href=\"/api/v1/storage/12/reports/q4.md\">report</a>";
    assert!(html.contains(link), "{html}");
    for page in shown(&html) {
        assert!(page.contains(link), "{page}");
    }
}

#[test]
fn an_excerpt_names_the_image() {
    assert_eq!(
        excerpt("See ![Q4 chart](/api/v1/storage/12/reports/q4.png)"),
        "See Q4 chart"
    );
    assert_eq!(
        excerpt("![](/api/v1/storage/12/reports/q4%20final.png)"),
        "q4 final.png"
    );
    assert_eq!(
        excerpt("||![Q4 chart](/api/v1/storage/12/reports/q4.png)||"),
        "spoiler"
    );
    assert_eq!(excerpt("![gone](https://example.com/a.png)"), "");
}

#[test]
fn a_marker_shown_as_text_is_not_an_image() {
    let html = rendered("SMARTFIRESTORAGEIMAGE0END ![Q4 chart](/api/v1/storage/12/reports/q4.png)");
    assert!(html.contains("<p>SMARTFIRESTORAGEIMAGE0END <img"), "{html}");
}
