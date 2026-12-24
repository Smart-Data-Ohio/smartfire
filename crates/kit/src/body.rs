//! Reading request bodies into params the way `Rack::Request#form_pairs` and
//! `ActionDispatch::Request#POST` do: JSON by content type, urlencoded forms (also for a POST
//! with no content type), and multipart with file parts spooled to temp files.

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, StatusCode, header};
use futures_util::StreamExt;
use http_body_util::BodyExt;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::format;
use crate::params::{self, ParamError, ParamMap, RawPair, UploadedFile};
use crate::request::media_type;

mod bounded;
mod spooled;
pub(crate) use spooled::parse_spooled;

/// The largest request body read, whatever its type, unless the app installed a
/// [`RequestBodyLimit`] for the request. It covers every JSON endpoint (they read at most 1 MiB)
/// and form without files; more is a 413.
pub const DEFAULT_BODY_LIMIT: usize = 2 * 1024 * 1024;
/// `Rack::Utils.multipart_total_part_limit` / `multipart_file_limit`.
pub const MULTIPART_PART_LIMIT: usize = 4096;
/// The most of a non-multipart body read into memory, however far its request's limit was raised
/// (forms are limited to 4 MB after that, as in Rack); more is a 413. Rails reads any size.
pub const MAX_BUFFERED_BODY: usize = 16 * 1024 * 1024;
pub const MULTIPART_FILE_LIMIT: usize = 128;
/// The most a multipart body's text fields and part headers may hold together, since they're kept
/// in memory. More is a 413. Files aren't counted.
pub const MULTIPART_TEXT_LIMIT: usize = DEFAULT_BODY_LIMIT;
/// The same for a direct upload whose file is itself multipart (Rack's
/// `BUFFERED_UPLOAD_BYTESIZE_LIMIT`).
const DISK_MULTIPART_TEXT_LIMIT: usize = 16 * 1024 * 1024;
/// The largest multipart body, files included, when no smaller limit is configured (Rack's
/// `PARSER_BYTESIZE_LIMIT`).
pub const MULTIPART_BYTESIZE_LIMIT: u64 = 10 * 1024 * 1024 * 1024;
/// The longest boundary RFC 2046 allows; Rack refuses more too.
const MULTIPART_BOUNDARY_LIMIT: usize = 70;
/// How much of an unfinished body waits in memory. The rest waits in a temporary file, so a body
/// that arrives slowly holds little memory for as long as it takes.
const RECEIVE_BUFFER: usize = 64 * 1024;

/// The most of this request's body to read, instead of [`DEFAULT_BODY_LIMIT`]. The app installs
/// it before pre-routing form parsing, for a route that takes more (or less) and a request that
/// may use it. `KitConfig::max_body_bytes` still applies.
#[derive(Clone, Copy, Debug)]
pub struct RequestBodyLimit(pub usize);

/// Leaves a form's body for the action, like any other body, instead of parsing it before routing.
/// The form can't carry `_method`, and an [`crate::unparsed_action`] gets it unread.
#[derive(Clone, Copy, Debug)]
pub struct UnparsedForm;

/// Per-file limits supplied before form parsing, including pre-routing method overrides.
#[derive(Clone, Debug, Default)]
pub struct MultipartFileLimits {
    /// The largest file in any field.
    pub default: Option<u64>,
    /// A simple field name also matches nested params ending in that field.
    pub fields: Vec<(String, u64)>,
}

impl MultipartFileLimits {
    fn for_field(&self, name: &str) -> Option<u64> {
        self.fields
            .iter()
            .filter(|(field, _)| name == field || name.ends_with(&format!("[{field}]")))
            .map(|(_, limit)| *limit)
            .chain(self.default)
            .min()
    }
}

/// The body as read: raw bytes (empty for multipart) and the params parsed from it.
#[derive(Debug, Clone)]
pub struct ParsedBody {
    pub raw: Bytes,
    pub params: Result<ParamMap, ParamError>,
}

impl ParsedBody {
    pub fn empty() -> Self {
        Self {
            raw: Bytes::new(),
            params: Ok(ParamMap::new()),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BodyError {
    #[error("Error occurred while parsing request parameters")]
    Parse,
    #[error("request body too large")]
    TooLarge,
    #[error("error reading request body: {0}")]
    Read(String),
    #[error("error spooling request body: {0}")]
    Storage(#[from] std::io::Error),
}

impl BodyError {
    pub fn status(&self) -> StatusCode {
        match self {
            BodyError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            BodyError::Read(_) | BodyError::Parse => StatusCode::BAD_REQUEST,
            BodyError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

/// Read and parse `body`. `original_method` is the method on the wire (Rack's `form_data?`
/// treats a content-type-less POST as a form).
pub async fn parse(
    original_method: &Method,
    headers: &HeaderMap,
    body: Body,
    limit: Option<usize>,
) -> Result<ParsedBody, BodyError> {
    parse_with_file_limits(
        original_method,
        headers,
        body,
        limit,
        &MultipartFileLimits::default(),
    )
    .await
}

pub(crate) async fn parse_with_file_limits(
    original_method: &Method,
    headers: &HeaderMap,
    body: Body,
    limit: Option<usize>,
    file_limits: &MultipartFileLimits,
) -> Result<ParsedBody, BodyError> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|ct| !ct.is_empty());
    let media = media_type(content_type);

    if matches!(
        media.as_deref(),
        Some("multipart/form-data" | "multipart/related" | "multipart/mixed")
    ) && let Some(boundary) = content_type.and_then(|ct| multer::parse_boundary(ct).ok())
    {
        if boundary.len() > MULTIPART_BOUNDARY_LIMIT {
            return Err(BodyError::Parse);
        }
        // Text fields are kept in memory, so a body no larger than any other request's is
        // received whole first. Only a raised limit's files go straight to disk.
        let body = match limit {
            Some(limit) if limit <= DEFAULT_BODY_LIMIT => {
                in_chunks(receive_into_memory(body, limit).await?)
            }
            _ => body,
        };
        return parse_multipart(
            body,
            boundary,
            limit,
            MultipartPolicy::Buffered,
            file_limits,
        )
        .await;
    }

    // Everything but multipart (whose files spool to disk) is read into memory, so it's bounded
    // while it's read, whatever the configured limit.
    let limit = limit.unwrap_or(usize::MAX).min(MAX_BUFFERED_BODY);
    let raw = receive_into_memory(body, limit).await?;

    let is_json = format::content_mime_type(content_type).ok().flatten() == Some(&format::JSON);
    let params = if is_json && !raw.is_empty() {
        params::from_json_body(&raw)
    } else if media.as_deref() == Some("application/x-www-form-urlencoded")
        || (content_type.is_none() && *original_method == Method::POST)
        || matches!(
            media.as_deref(),
            Some("multipart/form-data" | "multipart/related" | "multipart/mixed")
        )
    {
        params::form_pairs(&raw).and_then(params::from_pairs)
    } else {
        Ok(ParamMap::new())
    };
    Ok(ParsedBody { raw, params })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MultipartPolicy {
    Buffered,
    Disk,
}

impl MultipartPolicy {
    fn exceeds(self, count: usize, limit: usize) -> bool {
        match self {
            Self::Buffered => count > limit,
            Self::Disk => count >= limit,
        }
    }

    fn text_limit(self) -> usize {
        match self {
            Self::Buffered => MULTIPART_TEXT_LIMIT,
            Self::Disk => DISK_MULTIPART_TEXT_LIMIT,
        }
    }
}

async fn parse_multipart(
    body: Body,
    boundary: String,
    limit: Option<usize>,
    policy: MultipartPolicy,
    file_limits: &MultipartFileLimits,
) -> Result<ParsedBody, BodyError> {
    let limit = limit
        .unwrap_or(usize::MAX)
        .min(usize::try_from(MULTIPART_BYTESIZE_LIMIT).unwrap_or(usize::MAX));
    // Multer stops at the MIME boundary, which may precede the HTTP body's end. Keep the
    // limited stream here so even bytes multer buffers or leaves unread count toward the cap.
    let mut stream = Body::new(http_body_util::Limited::new(body, limit)).into_data_stream();
    let input = match policy {
        MultipartPolicy::Buffered => bounded::bounded(&mut stream, &boundary).boxed(),
        // `validate_multipart_buffers` has already bounded these, as Rack does.
        MultipartPolicy::Disk => (&mut stream)
            .map(|chunk| chunk.map_err(bounded::StreamError::from))
            .boxed(),
    };
    let mut multipart = multer::Multipart::new(one_chunk_per_poll(input), boundary);
    let mut pairs = Vec::new();
    let mut parts = 0;
    let mut files = 0;
    let mut text = 0;

    let result: Result<(), Stop> = async {
        loop {
            let mut field = match multipart.next_field().await {
                Ok(Some(field)) => field,
                Ok(None) => break,
                Err(error) => return Err(Stop::from(error)),
            };
            parts += 1;
            if policy.exceeds(parts, MULTIPART_PART_LIMIT) {
                return Err(ParamError::Limit("too many multipart parts".into()).into());
            }
            let part = Part::from_headers(field.headers());
            text += part.head.len();
            if text > policy.text_limit() {
                return Err(Stop::TooLarge);
            }
            let file_limit = file_limits.for_field(&part.name());
            // Rack's Collector counts a filename="" TempfilePart before get_data drops it.
            // Preserve the ordinary parser's pre-existing limits outside disk PUTs.
            if part.filename.is_some()
                && (policy == MultipartPolicy::Disk || part.filename.as_deref() != Some(""))
            {
                files += 1;
                if policy.exceeds(files, MULTIPART_FILE_LIMIT) {
                    return Err(ParamError::Limit("too many files".into()).into());
                }
            }

            match part.filename.as_deref() {
                // A blank filename means no file was selected: Rack drops the part.
                Some("") => {
                    let mut size = 0;
                    while let Some(chunk) = field.chunk().await? {
                        size += chunk.len() as u64;
                        if file_limit.is_some_and(|limit| size > limit) {
                            return Err(Stop::TooLarge);
                        }
                    }
                }
                Some(filename) => {
                    let (size, path) = spool(&mut field, file_limit).await?;
                    let upload = UploadedFile::new(
                        filename.to_string(),
                        part.content_type.clone(),
                        part.head.clone(),
                        size,
                        path,
                    );
                    pairs.push(RawPair::file(&part.name(), upload));
                }
                None => {
                    let mut value = Vec::new();
                    while let Some(chunk) = field.chunk().await? {
                        text += chunk.len();
                        if text > policy.text_limit() {
                            return Err(Stop::TooLarge);
                        }
                        value.extend_from_slice(&chunk);
                    }
                    pairs.push(RawPair {
                        key: part.name().into_bytes(),
                        value: Some(params::PairValue::Bytes(value)),
                    });
                }
            }
        }
        Ok(())
    }
    .await;

    let params = match result {
        Err(Stop::TooLarge) => return Err(BodyError::TooLarge),
        Err(Stop::Read(error)) => return Err(error),
        Err(Stop::Params(error)) => Err(error),
        Ok(()) => params::from_pairs_with_depth_limit(
            pairs,
            if policy == MultipartPolicy::Disk {
                32
            } else {
                params::DEPTH_LIMIT
            },
        ),
    };
    drop(multipart);
    // Validate the epilogue before exposing params to an action. Discard each chunk instead of
    // collecting it, and stop immediately on a size/read failure (including a stalled upload).
    if policy == MultipartPolicy::Buffered {
        while let Some(chunk) = stream.next().await {
            chunk.map_err(|error| read_error(&error))?;
        }
    }
    Ok(ParsedBody {
        raw: Bytes::new(),
        params,
    })
}

/// Multer 3.1 looks for the first boundary, polls the stream again if it isn't buffered yet, and
/// calls the stream incomplete if that poll reached its end, without searching the bytes the same
/// poll appended. Whether a body's last bytes and its end land in one poll depends on timing (a
/// spooled file's blocking reads, a client's packets), so the same body could parse or be a 400.
/// Pausing after each chunk keeps a chunk and the end of the stream out of a single poll.
fn one_chunk_per_poll<S: futures_util::Stream + Unpin>(
    mut stream: S,
) -> impl futures_util::Stream<Item = S::Item> {
    let mut paused = false;
    futures_util::stream::poll_fn(move |cx| {
        if std::mem::take(&mut paused) {
            cx.waker().wake_by_ref();
            return std::task::Poll::Pending;
        }
        let item = std::task::ready!(stream.poll_next_unpin(cx));
        paused = item.is_some();
        std::task::Poll::Ready(item)
    })
}

/// Read an unparsed body's entire stream before entering the action, as Puma does. Spool it
/// to an anonymous temporary file so raw uploads need only one chunk in memory. A handler that
/// never reads its body must not bypass its size limit.
pub(crate) async fn validate_unparsed(
    body: Body,
    limit: usize,
) -> Result<Option<tokio::fs::File>, BodyError> {
    let Received { buffer, file } = receive(body, limit).await?;
    if buffer.is_empty() && file.is_none() {
        return Ok(None);
    }
    let mut file = match file {
        Some(file) => file,
        None => temporary_file().await?,
    };
    file.write_all(&buffer).await?;
    file.rewind().await?;
    Ok(Some(file))
}

/// Read a body to its end without keeping it, for an action that never reads its own.
pub(crate) async fn drain(body: Body, limit: usize) -> Result<(), BodyError> {
    let mut body = Body::new(http_body_util::Limited::new(body, limit));
    while let Some(frame) = body.frame().await {
        frame.map_err(|error| read_error(&error))?;
    }
    Ok(())
}

/// A complete body: its last bytes, and everything before them if they outgrew
/// [`RECEIVE_BUFFER`].
struct Received {
    buffer: Vec<u8>,
    file: Option<tokio::fs::File>,
}

async fn receive(body: Body, limit: usize) -> Result<Received, BodyError> {
    let mut body = Body::new(http_body_util::Limited::new(body, limit));
    let mut buffer = Vec::new();
    let mut file = None;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|error| read_error(&error))?;
        let Ok(mut data) = frame.into_data() else {
            continue;
        };
        while !data.is_empty() {
            let taken = data.split_to(data.len().min(RECEIVE_BUFFER - buffer.len()));
            buffer.extend_from_slice(&taken);
            if buffer.len() == RECEIVE_BUFFER {
                if file.is_none() {
                    file = Some(temporary_file().await?);
                }
                file.as_mut().unwrap().write_all(&buffer).await?;
                buffer.clear();
            }
        }
    }
    Ok(Received { buffer, file })
}

/// A whole body of at most `limit` bytes, loaded once the client has finished sending it.
async fn receive_into_memory(body: Body, limit: usize) -> Result<Bytes, BodyError> {
    let Received { buffer, file } = receive(body, limit).await?;
    let Some(mut file) = file else {
        return Ok(buffer.into());
    };
    file.write_all(&buffer).await?;
    file.flush().await?;
    let length = usize::try_from(file.metadata().await?.len()).unwrap_or(limit);
    file.rewind().await?;
    let mut bytes = Vec::with_capacity(length);
    file.read_to_end(&mut bytes).await?;
    Ok(bytes.into())
}

async fn temporary_file() -> std::io::Result<tokio::fs::File> {
    let file = tokio::task::spawn_blocking(tempfile::tempfile)
        .await
        .map_err(std::io::Error::other)??;
    Ok(tokio::fs::File::from_std(file))
}

/// A body read back in pieces, so the multipart parser copies one at a time.
fn in_chunks(mut bytes: Bytes) -> Body {
    Body::from_stream(futures_util::stream::iter(std::iter::from_fn(move || {
        let chunk = bytes.split_to(bytes.len().min(RECEIVE_BUFFER));
        (!chunk.is_empty()).then_some(Ok::<_, std::convert::Infallible>(chunk))
    })))
}

fn read_error(mut error: &(dyn std::error::Error + 'static)) -> BodyError {
    loop {
        if error.is::<http_body_util::LengthLimitError>() {
            return BodyError::TooLarge;
        }
        if error.is::<bounded::Unbounded>() {
            return BodyError::Parse;
        }
        match error.source() {
            Some(source) => error = source,
            None => return BodyError::Read("unreadable body".into()),
        }
    }
}

/// Why reading a multipart body stopped early.
enum Stop {
    TooLarge,
    Read(BodyError),
    Params(ParamError),
}

impl From<ParamError> for Stop {
    fn from(error: ParamError) -> Self {
        Stop::Params(error)
    }
}

impl From<multer::Error> for Stop {
    fn from(error: multer::Error) -> Self {
        match error {
            multer::Error::StreamSizeExceeded { .. } => Stop::TooLarge,
            multer::Error::StreamReadFailed(error) => Stop::Read(read_error(error.as_ref())),
            _ => Stop::Params(ParamError::Parse),
        }
    }
}

/// Writes a file part to a temp file (`RackMultipart...`, as Rack names them) without blocking
/// the runtime on a slow disk, and returns its size and path.
async fn spool(
    field: &mut multer::Field<'_>,
    limit: Option<u64>,
) -> Result<(u64, tempfile::TempPath), Stop> {
    let io_error = |e: std::io::Error| Stop::Params(ParamError::Invalid(e.to_string()));
    let temp =
        tokio::task::spawn_blocking(|| tempfile::Builder::new().prefix("RackMultipart").tempfile())
            .await
            .map_err(|e| io_error(std::io::Error::other(e)))?
            .map_err(io_error)?;
    let (file, path) = temp.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    let mut size = 0u64;
    while let Some(chunk) = field.chunk().await? {
        size += chunk.len() as u64;
        if limit.is_some_and(|limit| size > limit) {
            return Err(Stop::TooLarge);
        }
        file.write_all(&chunk).await.map_err(io_error)?;
    }
    file.flush().await.map_err(io_error)?;
    Ok((size, path))
}

/// A multipart part's `Content-Disposition` and `Content-Type`, parsed like
/// `Rack::Multipart::Parser#consume_boundary`.
#[derive(Debug, Default, PartialEq)]
struct Part {
    name: Option<String>,
    filename: Option<String>,
    content_type: Option<String>,
    head: String,
}

impl Part {
    fn from_headers(headers: &HeaderMap) -> Self {
        let head: String = headers
            .iter()
            .map(|(k, v)| {
                format!(
                    "{}: {}\r\n",
                    k.as_str(),
                    String::from_utf8_lossy(v.as_bytes())
                )
            })
            .collect();
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
        let mut part = match headers.get(header::CONTENT_DISPOSITION) {
            Some(disposition) => {
                parse_disposition(&String::from_utf8_lossy(disposition.as_bytes()))
            }
            None => Part {
                name: headers
                    .get("content-id")
                    .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()),
                ..Part::default()
            },
        };
        part.content_type = content_type;
        part.head = head;
        part
    }

    /// Rack names nameless parts after the file, or `"<content type>[]"`.
    fn name(&self) -> String {
        match self.name.as_deref() {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => self.filename.clone().unwrap_or_else(|| {
                format!("{}[]", self.content_type.as_deref().unwrap_or("text/plain"))
            }),
        }
    }
}

fn parse_disposition(value: &str) -> Part {
    let mut part = Part::default();
    let mut filename_star = None;
    let mut rest = value.split_once(';').map(|(_, r)| r).unwrap_or("");
    while let Some(eq) = rest.find('=') {
        let param = rest[..eq].trim().to_ascii_lowercase();
        rest = &rest[eq + 1..];
        let value;
        if let Some(quoted) = rest.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = quoted.char_indices();
            let mut end = quoted.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '"' => {
                        end = i + 1;
                        break;
                    }
                    '\\' => match chars.next() {
                        Some((_, '"')) => out.push('"'),
                        // IE sends unescaped Windows paths in filenames; keep the backslash.
                        Some((_, escaped)) if param == "filename" => {
                            out.push('\\');
                            out.push(escaped);
                        }
                        Some((_, escaped)) => out.push(escaped),
                        None => {}
                    },
                    c => out.push(c),
                }
            }
            value = out;
            rest = &quoted[end.min(quoted.len())..];
            rest = rest.split_once(';').map(|(_, r)| r).unwrap_or("");
        } else {
            let (v, r) = rest.split_once(';').unwrap_or((rest, ""));
            value = v.trim().to_string();
            rest = r;
        }
        match param.as_str() {
            "name" => part.name = Some(value),
            "filename" => part.filename = Some(value),
            "filename*" => filename_star = Some(value),
            _ => {}
        }
    }
    if let Some(star) = filename_star {
        let encoded = star.splitn(3, '\'').nth(2).unwrap_or("");
        part.filename = Some(normalize_filename(encoded));
    } else if let Some(filename) = part.filename.take() {
        part.filename = Some(normalize_filename(&filename));
    }
    part
}

/// `Rack::Multipart::Parser#normalize_filename`: unescape when every `%` is a valid escape, then
/// keep only the basename (browsers on Windows send full paths).
fn normalize_filename(filename: &str) -> String {
    let bytes = filename.as_bytes();
    let all_valid = bytes
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'%')
        .all(|(i, _)| {
            bytes
                .get(i + 1..i + 3)
                .is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit))
        });
    let unescaped = if all_valid {
        String::from_utf8_lossy(&percent_encoding::percent_decode(bytes).collect::<Vec<u8>>())
            .into_owned()
    } else {
        filename.to_string()
    };
    if unescaped.is_empty() {
        return unescaped;
    }
    // Ruby String#split drops trailing empty fields before Rack takes .last.
    unescaped
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fields_own_file_limit_only_lowers_the_default() {
        let limits = |default| MultipartFileLimits {
            default,
            fields: vec![("icon[image]".into(), 256)],
        };
        for (default, icon) in [(None, 256), (Some(1000), 256), (Some(100), 100)] {
            assert_eq!(limits(default).for_field("icon[image]"), Some(icon));
            assert_eq!(limits(default).for_field("other"), default);
        }
    }

    #[test]
    fn dispositions() {
        let part = parse_disposition(
            r#"form-data; name="message[attachment]"; filename="C:\Users\me\cat.png""#,
        );
        assert_eq!(part.name.as_deref(), Some("message[attachment]"));
        assert_eq!(part.filename.as_deref(), Some("cat.png"));

        let part = parse_disposition(r#"form-data; name="a"; filename="with \"quotes\".txt""#);
        assert_eq!(part.filename.as_deref(), Some("with \"quotes\".txt"));

        let part = parse_disposition("form-data; name=file; filename*=UTF-8''r%C3%A9sum%C3%A9.pdf");
        assert_eq!(part.name.as_deref(), Some("file"));
        assert_eq!(part.filename.as_deref(), Some("résumé.pdf"));

        let part = parse_disposition(r#"form-data; name="a"; filename="100%.txt""#);
        assert_eq!(part.filename.as_deref(), Some("100%.txt"));
    }

    fn multipart_body(boundary: &str, parts: &[(&str, &str)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (disposition_and_headers, content) in parts {
            body.extend_from_slice(
                format!("--{boundary}\r\n{disposition_and_headers}\r\n\r\n{content}\r\n")
                    .as_bytes(),
            );
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        body
    }

    #[tokio::test]
    async fn multipart_fields_and_files() {
        let boundary = "XyZ";
        let body = multipart_body(
            boundary,
            &[
                (r#"Content-Disposition: form-data; name="_method""#, "patch"),
                (r#"Content-Disposition: form-data; name="user[name]""#, "Jo"),
                (
                    "Content-Disposition: form-data; name=\"user[avatar]\"; filename=\"me.png\"\r\nContent-Type: image/png",
                    "PNGDATA",
                ),
                (
                    r#"Content-Disposition: form-data; name="user[empty]"; filename="""#,
                    "",
                ),
                (r#"Content-Disposition: form-data; name="tags[]""#, "a"),
                (r#"Content-Disposition: form-data; name="tags[]""#, "b"),
            ],
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}")
                .parse()
                .unwrap(),
        );
        let parsed = parse(&Method::POST, &headers, Body::from(body), None)
            .await
            .unwrap();
        let params = parsed.params.unwrap();
        assert_eq!(params.str("_method"), Some("patch"));
        let user = params.get("user").unwrap();
        assert_eq!(user.get("name").and_then(|p| p.as_str()), Some("Jo"));
        assert!(user.get("empty").is_none());
        let avatar = user.get("avatar").and_then(|p| p.as_file()).unwrap();
        assert_eq!(avatar.original_filename, "me.png");
        assert_eq!(avatar.content_type.as_deref(), Some("image/png"));
        assert_eq!(avatar.size, 7);
        assert_eq!(avatar.read().unwrap(), b"PNGDATA");
        assert_eq!(params.to_json()["tags"], serde_json::json!(["a", "b"]));
    }

    /// A body whose first poll is pending, then delivers every byte and its end together, as a
    /// spooled file's blocking reads (or a fast client) can between two polls.
    fn late_body(bytes: Vec<u8>) -> Body {
        let mut chunk = Some(Bytes::from(bytes));
        let mut waited = false;
        Body::from_stream(futures_util::stream::poll_fn(move |cx| {
            if !std::mem::replace(&mut waited, true) {
                cx.waker().wake_by_ref();
                return std::task::Poll::Pending;
            }
            std::task::Poll::Ready(chunk.take().map(Ok::<_, std::io::Error>))
        }))
    }

    #[tokio::test]
    async fn multipart_parses_a_body_that_arrives_whole_after_a_pending_poll() {
        let body = multipart_body("B", &[(r#"Content-Disposition: form-data; name="a""#, "x")]);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=B".parse().unwrap(),
        );
        let parsed = parse(&Method::POST, &headers, late_body(body), None)
            .await
            .unwrap();
        assert_eq!(parsed.params.unwrap().str("a"), Some("x"));

        // DiskController's file-count limit stays a limit, not a parse error.
        let part =
            "--B\r\nContent-Disposition: form-data; name=\"a[]\"; filename=\"\"\r\n\r\nx\r\n";
        let body = format!("{}--B--\r\n", part.repeat(MULTIPART_FILE_LIMIT + 1)).into_bytes();
        let parsed = parse_multipart(
            late_body(body),
            "B".into(),
            None,
            MultipartPolicy::Disk,
            &MultipartFileLimits::default(),
        )
        .await
        .unwrap();
        assert!(
            matches!(parsed.params, Err(ParamError::Limit(_))),
            "{:?}",
            parsed.params
        );
    }

    #[tokio::test]
    async fn multipart_size_limit() {
        let body = multipart_body(
            "B",
            &[(
                r#"Content-Disposition: form-data; name="f"; filename="x""#,
                &"x".repeat(1000),
            )],
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=B".parse().unwrap(),
        );
        let result = parse(&Method::POST, &headers, Body::from(body), Some(100)).await;
        assert!(matches!(result, Err(BodyError::TooLarge)));
    }

    #[tokio::test]
    async fn multipart_text_fields_are_capped_together() {
        let half = "x".repeat((MULTIPART_TEXT_LIMIT - 1024) / 2);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=B".parse().unwrap(),
        );
        let field = r#"Content-Disposition: form-data; name="a[]""#;
        let file = r#"Content-Disposition: form-data; name="f"; filename="x""#;

        let fits = multipart_body("B", &[(field, &half), (field, &half), (file, &half)]);
        assert!(
            parse(&Method::POST, &headers, Body::from(fits), None)
                .await
                .unwrap()
                .params
                .is_ok()
        );
        let over = multipart_body(
            "B",
            &[(field, &half), (field, &half), (field, &"x".repeat(1024))],
        );
        let result = parse(&Method::POST, &headers, Body::from(over), None).await;
        assert!(matches!(result, Err(BodyError::TooLarge)));

        // So are the parts' headers, which each part keeps.
        let long = format!("{field}\r\nX-Note: {}", "x".repeat(60 * 1024));
        let parts = vec![(long.as_str(), "x"); MULTIPART_TEXT_LIMIT / (60 * 1024) + 1];
        let over = Body::from(multipart_body("B", &parts));
        let result = parse(&Method::POST, &headers, over, None).await;
        assert!(matches!(result, Err(BodyError::TooLarge)));
    }

    fn multipart_headers() -> HeaderMap {
        let content_type = "multipart/form-data; boundary=B".parse().unwrap();
        HeaderMap::from_iter([(header::CONTENT_TYPE, content_type)])
    }

    #[tokio::test]
    async fn multipart_preambles_and_part_headers_are_bounded_while_they_arrive() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        const CHUNK: usize = 1024;
        for start in [
            "",
            "--B\r\nX-Note: ",
            "--B\r\nX: y\r\n\r\nx\r\n--B\r\nX-Note: ",
        ] {
            let read = std::sync::Arc::new(AtomicUsize::new(0));
            let counted = read.clone();
            let filler =
                std::iter::repeat_n(Bytes::from(vec![b'x'; CHUNK]), 1024).inspect(move |chunk| {
                    counted.fetch_add(chunk.len(), Ordering::SeqCst);
                });
            let chunks = std::iter::once(Bytes::from(start)).chain(filler);
            let body = Body::from_stream(futures_util::stream::iter(
                chunks.map(Ok::<_, std::io::Error>),
            ));
            let result = parse(&Method::POST, &multipart_headers(), body, None).await;
            assert!(matches!(result, Err(BodyError::Parse)), "{start:?}");
            let read = read.load(Ordering::SeqCst);
            assert!(read <= 64 * 1024 + 2 * CHUNK, "{start:?}: read {read}");
        }

        let long = "x".repeat(65 * 1024);
        for body in [
            format!("{long}--B\r\n\r\n\r\n--B--\r\n"),
            format!("--B\r\nX-Note: {long}\r\n\r\nx\r\n--B--\r\n"),
        ] {
            let limit = Some(DEFAULT_BODY_LIMIT);
            let result = parse(&Method::POST, &multipart_headers(), body.into(), limit).await;
            assert!(matches!(result, Err(BodyError::Parse)));
        }
    }

    #[tokio::test]
    async fn multipart_parses_the_same_however_its_bytes_are_split() {
        let named = |name| format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n");
        let value = "\r\n--\r\n-B \r\r\n\n--b--";
        let body = format!(
            "preamble\r\n-- --B \t\r\n{}{value}\r\n--B\r\n{}\r\n--B  \r\n{}z\r\n--B--\r\nepilogue --B",
            named("a"),
            named("b"),
            named("c"),
        );
        for size in 1..=body.len() {
            let chunks: Vec<_> = body
                .as_bytes()
                .chunks(size)
                .map(Bytes::copy_from_slice)
                .collect();
            let stream =
                futures_util::stream::iter(chunks.into_iter().map(Ok::<_, std::io::Error>));
            let body = Body::from_stream(stream);
            let parsed = parse(&Method::POST, &multipart_headers(), body, None)
                .await
                .unwrap();
            assert_eq!(
                parsed.params.unwrap().to_json(),
                serde_json::json!({"a": value, "b": "", "c": "z"}),
                "chunks of {size}"
            );
        }
    }

    #[tokio::test]
    async fn multipart_boundaries_are_at_most_70_characters() {
        for (length, accepted) in [(70, true), (71, false)] {
            let boundary = "b".repeat(length);
            let content_type = format!("multipart/form-data; boundary={boundary}");
            let headers =
                HeaderMap::from_iter([(header::CONTENT_TYPE, content_type.parse().unwrap())]);
            let field = r#"Content-Disposition: form-data; name="a""#;
            let body = multipart_body(&boundary, &[(field, "x")]);
            let parsed = parse(&Method::POST, &headers, body.into(), None).await;
            assert_eq!(parsed.is_ok_and(|p| p.params.is_ok()), accepted, "{length}");
        }
    }

    #[tokio::test]
    async fn files_get_the_smaller_of_the_default_and_their_own_limit() {
        let limits = MultipartFileLimits {
            default: Some(4),
            fields: vec![("wide".into(), 8), ("narrow".into(), 2)],
        };
        for (name, size, accepted) in [
            ("any", 4, true),
            ("any", 5, false),
            ("wide", 4, true),
            ("wide", 5, false),
            ("a[wide]", 5, false),
            ("narrow", 2, true),
            ("narrow", 3, false),
            ("a[narrow]", 3, false),
        ] {
            let part = format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"f\"");
            let body = multipart_body("B", &[(&part, &"x".repeat(size))]);
            let headers = multipart_headers();
            let parsed =
                parse_with_file_limits(&Method::POST, &headers, body.into(), None, &limits).await;
            assert_eq!(parsed.is_ok(), accepted, "{name}, {size} bytes");
        }
    }

    #[tokio::test]
    async fn unfinished_bodies_wait_on_disk() {
        let sent: Vec<u8> = (0..300_000_u32).map(|n| (n % 251) as u8).collect();
        for frame in [1000, 300_000] {
            let chunks: Vec<_> = sent.chunks(frame).map(Bytes::copy_from_slice).collect();
            let body = move || {
                let chunks = chunks.clone().into_iter().map(Ok::<_, std::io::Error>);
                Body::from_stream(futures_util::stream::iter(chunks))
            };
            let received = receive(body(), sent.len()).await.unwrap();
            assert!(received.buffer.capacity() <= 2 * RECEIVE_BUFFER);
            let mut file = received.file.unwrap();
            file.flush().await.unwrap();
            let on_disk = file.metadata().await.unwrap().len() as usize;
            assert_eq!(on_disk + received.buffer.len(), sent.len());

            let whole = receive_into_memory(body(), sent.len()).await.unwrap();
            assert!(whole == sent, "frames of {frame}");
            let over = receive_into_memory(body(), sent.len() - 1).await;
            assert!(matches!(over, Err(BodyError::TooLarge)));
        }
    }

    #[tokio::test]
    async fn forms_json_and_raw_bodies() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "application/x-www-form-urlencoded".parse().unwrap(),
        );
        let parsed = parse(&Method::POST, &headers, Body::from("a[b]=1&c=2"), None)
            .await
            .unwrap();
        assert_eq!(
            parsed.params.unwrap().to_json(),
            serde_json::json!({"a": {"b": "1"}, "c": "2"})
        );
        assert_eq!(parsed.raw.as_ref(), b"a[b]=1&c=2");

        headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        let parsed = parse(&Method::POST, &headers, Body::from(r#"{"url":"x"}"#), None)
            .await
            .unwrap();
        assert_eq!(
            parsed.params.unwrap().to_json(),
            serde_json::json!({"url": "x"})
        );

        headers.insert(header::CONTENT_TYPE, "text/plain".parse().unwrap());
        let parsed = parse(&Method::POST, &headers, Body::from("Hello!"), None)
            .await
            .unwrap();
        assert!(parsed.params.unwrap().is_empty());
        assert_eq!(parsed.raw.as_ref(), b"Hello!");

        // A POST without a content type is parsed as a form (Rack's form_data?).
        let parsed = parse(&Method::POST, &HeaderMap::new(), Body::from("Hello!"), None)
            .await
            .unwrap();
        assert_eq!(
            parsed.params.unwrap().to_json(),
            serde_json::json!({"Hello!": null})
        );
        let parsed = parse(&Method::PUT, &HeaderMap::new(), Body::from("Hello!"), None)
            .await
            .unwrap();
        assert!(parsed.params.unwrap().is_empty());

        let result = parse(
            &Method::POST,
            &HeaderMap::new(),
            Body::from("x".repeat(20)),
            Some(10),
        )
        .await;
        assert!(matches!(result, Err(BodyError::TooLarge)));
    }
}
