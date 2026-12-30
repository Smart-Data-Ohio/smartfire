//! What the preview pane shows of an agent's file: the kind its type and name give, read from
//! its bytes within fixed limits. Bytes that aren't text have no preview.

use std::io::{self, Read};

use campfire_api_types::StoragePreview;
use campfire_db::AgentStorageFile;
use campfire_db::models::room_doc::MAX_BODY_BYTES;
use campfire_richtext::markdown::IconCatalog;
use campfire_runtime::agent_storage::is_inline_image;

use crate::room_doc::render_markdown_with_icons;

/// The most text a preview holds. Markdown takes what a channel doc does (`MAX_BODY_BYTES`).
const TEXT_LIMIT: usize = 512 * 1024;
const TABLE_ROWS: usize = 200;
const TABLE_COLUMNS: usize = 50;
const CELL_BYTES: usize = 1024;
/// Indenting deep JSON can multiply its size.
const PRETTY_LIMIT: usize = 4 * TEXT_LIMIT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Image,
    Markdown,
    Html,
    Table(u8),
    Code(&'static str),
}

pub(crate) fn needs_icons(file: &AgentStorageFile) -> bool {
    kind(&file.path, &file.content_type) == Kind::Markdown
}

pub(crate) fn build(
    file: &AgentStorageFile,
    mut reader: impl Read,
    icons: Option<&IconCatalog>,
) -> io::Result<StoragePreview> {
    Ok(match kind(&file.path, &file.content_type) {
        Kind::Image => StoragePreview::Image { src: file.url() },
        Kind::Table(delimiter) => table(reader, delimiter)?,
        kind => {
            let limit = if kind == Kind::Markdown {
                MAX_BODY_BYTES
            } else {
                TEXT_LIMIT
            };
            let Some((text, truncated)) = read_text(&mut reader, limit)? else {
                return Ok(StoragePreview::Binary);
            };
            match kind {
                Kind::Markdown => {
                    let empty = IconCatalog::default();
                    StoragePreview::Markdown {
                        body_html: render_markdown_with_icons(&text, icons.unwrap_or(&empty)),
                        truncated,
                    }
                }
                Kind::Html => StoragePreview::Html {
                    source: text,
                    truncated,
                },
                Kind::Code("json") if !truncated => StoragePreview::Code {
                    language: "json".into(),
                    text: pretty_json(&text).unwrap_or(text),
                    truncated,
                },
                Kind::Code(language) => StoragePreview::Code {
                    language: language.into(),
                    text,
                    truncated,
                },
                Kind::Image | Kind::Table(_) => unreachable!("handled above"),
            }
        }
    })
}

/// The extension says more than the type: clients send most text as `text/plain`.
fn kind(path: &str, content_type: &str) -> Kind {
    if is_inline_image(content_type) {
        return Kind::Image;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase());
    let named = match extension.as_deref().unwrap_or("") {
        "md" | "markdown" | "mkd" => Kind::Markdown,
        "html" | "htm" => Kind::Html,
        "csv" => Kind::Table(b','),
        "tsv" => Kind::Table(b'\t'),
        "json" | "jsonl" | "ndjson" | "geojson" | "ipynb" => Kind::Code("json"),
        "js" | "mjs" | "cjs" => Kind::Code("javascript"),
        "jsx" => Kind::Code("jsx"),
        "ts" | "mts" | "cts" => Kind::Code("typescript"),
        "tsx" => Kind::Code("tsx"),
        "py" => Kind::Code("python"),
        "rb" => Kind::Code("ruby"),
        "rs" => Kind::Code("rust"),
        "go" => Kind::Code("go"),
        "java" => Kind::Code("java"),
        "c" | "h" => Kind::Code("c"),
        "cc" | "cpp" | "hpp" => Kind::Code("cpp"),
        "sh" | "bash" | "zsh" => Kind::Code("bash"),
        "yml" | "yaml" => Kind::Code("yaml"),
        "toml" => Kind::Code("toml"),
        "sql" => Kind::Code("sql"),
        "css" => Kind::Code("css"),
        "xml" | "svg" | "xhtml" => Kind::Code("xml"),
        "diff" | "patch" => Kind::Code("diff"),
        _ => Kind::Code("text"),
    };
    if named != Kind::Code("text") {
        return named;
    }
    match content_type {
        "text/markdown" | "text/x-web-markdown" => Kind::Markdown,
        "text/html" => Kind::Html,
        "text/csv" => Kind::Table(b','),
        "text/tab-separated-values" => Kind::Table(b'\t'),
        "application/json" => Kind::Code("json"),
        "text/javascript" | "application/javascript" => Kind::Code("javascript"),
        "image/svg+xml" | "application/xhtml+xml" | "application/xml" | "text/xml" => {
            Kind::Code("xml")
        }
        _ => Kind::Code("text"),
    }
}

/// The first `limit` bytes as text, cut between characters, and whether more follow. `None` when
/// they aren't UTF-8 text.
fn read_text(reader: &mut impl Read, limit: usize) -> io::Result<Option<(String, bool)>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    if bytes.contains(&0) {
        return Ok(None);
    }
    if let Err(error) = std::str::from_utf8(&bytes) {
        if !truncated || error.error_len().is_some() {
            return Ok(None);
        }
        bytes.truncate(error.valid_up_to());
    }
    let text = String::from_utf8(bytes).expect("checked above");
    let text = match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_owned(),
        None => text,
    };
    Ok(Some((text, truncated)))
}

/// Valid JSON indented by two spaces. It moves only whitespace, so numbers, key order and
/// repeated keys stay as the file has them.
fn pretty_json(source: &str) -> Option<String> {
    serde_json::from_str::<serde::de::IgnoredAny>(source).ok()?;
    let mut out = String::with_capacity(source.len());
    let mut depth = 0;
    let mut in_string = false;
    let mut escaped = false;
    // An opened bracket waits for what follows it: `{}` and `[]` stay on one line.
    let mut opened = false;
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth));
    };
    for c in source.chars() {
        if out.len() > PRETTY_LIMIT {
            return None;
        }
        if in_string {
            out.push(c);
            in_string = escaped || c != '"';
            escaped = c == '\\' && !escaped;
            continue;
        }
        if c.is_ascii_whitespace() {
            continue;
        }
        if matches!(c, '}' | ']') {
            depth -= 1;
            if !opened {
                newline(&mut out, depth);
            }
            opened = false;
            out.push(c);
            continue;
        }
        if opened {
            newline(&mut out, depth);
            opened = false;
        }
        out.push(c);
        match c {
            '{' | '[' => {
                depth += 1;
                opened = true;
            }
            ',' => newline(&mut out, depth),
            ':' => out.push(' '),
            '"' => in_string = true,
            _ => {}
        }
    }
    Some(out)
}

/// The first rows of a delimited file, reading all of it to count the rest. Quoting is RFC 4180's,
/// taken as leniently as spreadsheets do; blank lines are skipped.
fn table(mut reader: impl Read, delimiter: u8) -> io::Result<StoragePreview> {
    let mut rows = Rows::default();
    let mut quoted = false;
    let mut quote_seen = false;
    let mut last = b'\n';
    let mut start = true;
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        let mut bytes = &buffer[..read];
        if std::mem::take(&mut start) {
            bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        }
        if bytes.contains(&0) {
            return Ok(StoragePreview::Binary);
        }
        for &byte in bytes {
            let previous = std::mem::replace(&mut last, byte);
            if quoted {
                if quote_seen {
                    quote_seen = false;
                    if byte == b'"' {
                        rows.push(b'"');
                        continue;
                    }
                    quoted = false;
                } else {
                    match byte {
                        b'"' => quote_seen = true,
                        _ => rows.push(byte),
                    }
                    continue;
                }
            }
            match byte {
                b'"' if rows.at_cell_start() => {
                    quoted = true;
                    rows.cell_started = true;
                }
                b'\n' if previous == b'\r' => {}
                b'\r' | b'\n' => rows.end_row(),
                _ if byte == delimiter => rows.end_cell(),
                _ => rows.push(byte),
            }
        }
    }
    rows.end_row();
    let mut kept = rows.kept.into_iter();
    let headers = kept.next().unwrap_or_default();
    Ok(StoragePreview::Table {
        headers,
        rows: kept.collect(),
        total_rows: rows.count.saturating_sub(1),
        truncated: rows.truncated,
    })
}

#[derive(Default)]
struct Rows {
    kept: Vec<Vec<String>>,
    kept_bytes: usize,
    count: u32,
    row: Vec<String>,
    cells: usize,
    cell: Vec<u8>,
    cell_started: bool,
    truncated: bool,
}

impl Rows {
    /// Whether this row will be shown; the others are only counted. The header is one more.
    fn keeping(&self) -> bool {
        self.kept.len() <= TABLE_ROWS && self.kept_bytes < TEXT_LIMIT
    }

    fn at_cell_start(&self) -> bool {
        !self.cell_started
    }

    fn push(&mut self, byte: u8) {
        self.cell_started = true;
        if self.keeping() && self.cells < TABLE_COLUMNS {
            if self.cell.len() < CELL_BYTES {
                self.cell.push(byte);
            } else {
                self.truncated = true;
            }
        }
    }

    fn end_cell(&mut self) {
        if self.keeping() {
            if self.cells < TABLE_COLUMNS {
                self.row.push(cell_text(&self.cell));
            } else {
                self.truncated = true;
            }
        }
        self.cell.clear();
        self.cell_started = false;
        self.cells += 1;
    }

    fn end_row(&mut self) {
        if self.cells == 0 && !self.cell_started {
            return;
        }
        self.end_cell();
        self.count = self.count.saturating_add(1);
        if self.keeping() {
            self.kept_bytes += self.row.iter().map(String::len).sum::<usize>();
            self.kept.push(std::mem::take(&mut self.row));
        } else {
            self.truncated = true;
        }
        self.row.clear();
        self.cells = 0;
    }
}

/// A cell's text. A character the limit cut in two is dropped.
fn cell_text(bytes: &[u8]) -> String {
    let whole = match std::str::from_utf8(bytes) {
        Err(error) if error.error_len().is_none() => &bytes[..error.valid_up_to()],
        _ => bytes,
    };
    String::from_utf8_lossy(whole).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(path: &str, content_type: &str, bytes: &[u8]) -> StoragePreview {
        let file = AgentStorageFile {
            id: 1,
            agent_id: 7,
            path: path.into(),
            storage_key: "key".into(),
            content_type: content_type.into(),
            byte_size: bytes.len() as i64,
            sha256: String::new(),
            created_at: campfire_db::Timestamp::parse_db("2026-01-01 00:00:00").unwrap(),
            updated_at: campfire_db::Timestamp::parse_db("2026-01-01 00:00:00").unwrap(),
        };
        let icons = IconCatalog::default();
        build(&file, bytes, needs_icons(&file).then_some(&icons)).unwrap()
    }

    fn code(path: &str, bytes: &[u8]) -> (String, String, bool) {
        match preview(path, "text/plain", bytes) {
            StoragePreview::Code {
                language,
                text,
                truncated,
            } => (language, text, truncated),
            other => panic!("{other:?}"),
        }
    }

    fn cells(path: &str, bytes: &[u8]) -> (Vec<String>, Vec<Vec<String>>, u32, bool) {
        match preview(path, "text/plain", bytes) {
            StoragePreview::Table {
                headers,
                rows,
                total_rows,
                truncated,
            } => (headers, rows, total_rows, truncated),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_kind_comes_from_the_name_then_the_type() {
        for (path, content_type, expected) in [
            ("a.png", "image/png", Kind::Image),
            ("chart", "image/webp", Kind::Image),
            // Only the types the browser may show in place are images.
            ("a.png", "application/octet-stream", Kind::Code("text")),
            ("a.svg", "image/svg+xml", Kind::Code("xml")),
            ("a", "image/svg+xml", Kind::Code("xml")),
            ("r/Report.MD", "text/plain", Kind::Markdown),
            ("a", "text/markdown", Kind::Markdown),
            ("a.html", "text/plain", Kind::Html),
            ("a", "text/html", Kind::Html),
            ("a.csv", "text/plain", Kind::Table(b',')),
            ("a.tsv", "text/plain", Kind::Table(b'\t')),
            ("a.json", "application/json", Kind::Code("json")),
            ("a.v2/notes", "text/plain", Kind::Code("text")),
            ("a.rs", "application/rls-services+xml", Kind::Code("rust")),
        ] {
            assert_eq!(kind(path, content_type), expected, "{path} {content_type}");
        }
    }

    #[test]
    fn an_image_shows_from_its_own_url() {
        assert_eq!(
            preview("r/a b.png", "image/png", b""),
            StoragePreview::Image {
                src: "/api/v1/storage/7/r/a%20b.png".into()
            }
        );
    }

    #[test]
    fn markdown_renders_as_a_channel_doc_does() {
        let StoragePreview::Markdown {
            body_html,
            truncated,
        } = preview(
            "a.md",
            "text/markdown",
            b"# Hi @here\n\n![x](/api/v1/storage/7/a.png) ![y](https://example.com/y.png)\n\n<script>alert(1)</script>",
        )
        else {
            panic!("not Markdown")
        };
        assert!(!truncated);
        assert!(body_html.contains("<h1>Hi @here</h1>"), "{body_html}");
        assert!(body_html.contains("src=\"/api/v1/storage/7/a.png\""));
        assert!(!body_html.contains("example.com") && !body_html.contains("<script"));

        let long = "é".repeat(MAX_BODY_BYTES);
        let StoragePreview::Markdown { truncated, .. } =
            preview("a.md", "text/markdown", long.as_bytes())
        else {
            panic!("not Markdown")
        };
        assert!(truncated);
    }

    #[test]
    fn html_is_handed_over_as_source() {
        let source = "<script>alert(1)</script>";
        assert_eq!(
            preview("a.html", "text/html", source.as_bytes()),
            StoragePreview::Html {
                source: source.into(),
                truncated: false
            }
        );
    }

    #[test]
    fn text_is_cut_between_characters() {
        let (_, text, truncated) = code("a.txt", "é".repeat(TEXT_LIMIT).as_bytes());
        assert!(truncated && text.len() <= TEXT_LIMIT && text.ends_with('é'));
        let exact = "x".repeat(TEXT_LIMIT);
        assert_eq!(
            code("a.txt", exact.as_bytes()),
            ("text".into(), exact, false)
        );
        let odd = format!("x{}", "é".repeat(TEXT_LIMIT));
        let (_, text, _) = code("a.txt", odd.as_bytes());
        assert_eq!(text.len(), TEXT_LIMIT - 1);
        assert_eq!(code("a.txt", b"\xef\xbb\xbfhi").1, "hi");
        assert_eq!(code("empty", b"").1, "");
    }

    #[test]
    fn bytes_that_arent_text_have_no_preview() {
        for (path, bytes) in [
            ("a.bin", b"\x00\x01".as_slice()),
            ("a.txt", b"caf\xe9"),
            ("a.md", b"\xff\xfeh\x00i\x00"),
            ("a.html", b"\xff"),
            ("a.csv", b"a\x00,b\x00"),
            ("a.json", b"\x80"),
        ] {
            assert_eq!(
                preview(path, "text/plain", bytes),
                StoragePreview::Binary,
                "{path}"
            );
        }
    }

    #[test]
    fn json_is_indented_and_nothing_else() {
        let source = r#"{"b":1.10,"a":[1,{"x":"a,b:{\"}\\"},[],{}],"b":12345678901234567890123}"#;
        let expected = "{\n  \"b\": 1.10,\n  \"a\": [\n    1,\n    {\n      \"x\": \"a,b:{\\\"}\\\\\"\n    },\n    [],\n    {}\n  ],\n  \"b\": 12345678901234567890123\n}";
        assert_eq!(code("a.json", source.as_bytes()).1, expected);
        assert_eq!(code("a.json", expected.as_bytes()).1, expected);
        for raw in ["{\"a\":", "{\"a\":1}\n{\"a\":2}", "not json"] {
            assert_eq!(code("a.json", raw.as_bytes()).1, raw);
        }
        // Deep nesting would be mostly indentation.
        let deep = format!(
            "{}{}{}",
            "[".repeat(100),
            vec!["1"; 50_000].join(","),
            "]".repeat(100)
        );
        assert_eq!(code("a.json", deep.as_bytes()).1, deep);
    }

    #[test]
    fn a_table_reads_quotes_line_ends_and_blank_lines() {
        let source = b"\xef\xbb\xbfname,note\r\n\"Doe, Jo\",\"said \"\"hi\"\"\nthen left\"\r\n\r\nx\"y,\"\"\r\nlast,";
        let (headers, rows, total, truncated) = cells("a.csv", source);
        assert_eq!(headers, ["name", "note"]);
        assert_eq!(
            rows,
            [
                vec!["Doe, Jo", "said \"hi\"\nthen left"],
                vec!["x\"y", ""],
                vec!["last", ""],
            ]
        );
        assert_eq!((total, truncated), (3, false));
        assert_eq!(cells("a.tsv", b"a,b\tc\n1\t2").0, ["a,b", "c"]);
        assert_eq!(cells("a.csv", b""), (vec![], vec![], 0, false));
        assert_eq!(cells("a.csv", b"only,header\n").2, 0);
    }

    #[test]
    fn a_table_is_capped_and_counted() {
        let mut source = String::from("n,text\n");
        for n in 0..1000 {
            source.push_str(&format!("{n},x\n"));
        }
        let (_, rows, total, truncated) = cells("a.csv", source.as_bytes());
        assert_eq!((rows.len(), total, truncated), (TABLE_ROWS, 1000, true));

        let exact = "h\n".to_owned() + &"v\n".repeat(TABLE_ROWS);
        let (_, rows, total, truncated) = cells("a.csv", exact.as_bytes());
        assert_eq!((rows.len(), total, truncated), (TABLE_ROWS, 200, false));

        let wide = vec!["c"; 80].join(",");
        let (headers, _, _, truncated) = cells("a.csv", wide.as_bytes());
        assert_eq!((headers.len(), truncated), (TABLE_COLUMNS, true));

        let (headers, _, _, truncated) = cells("a.csv", "x".repeat(5000).as_bytes());
        assert_eq!((headers[0].len(), truncated), (CELL_BYTES, true));

        let (headers, ..) = cells("a.csv", format!("x{}", "é".repeat(5000)).as_bytes());
        assert_eq!(headers[0].len(), CELL_BYTES - 1);

        let heavy = format!("{}\n", vec!["y".repeat(1000); 50].join(",")).repeat(100);
        let (_, rows, total, truncated) = cells("a.csv", heavy.as_bytes());
        assert!(rows.len() < 15 && total == 99 && truncated);
    }
}
