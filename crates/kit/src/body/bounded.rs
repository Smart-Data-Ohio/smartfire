//! Multer keeps everything before the first boundary, and each part's headers, until it has found
//! where they end, searching them again for every chunk. This follows the same grammar ahead of
//! it: both are limited, and reach multer only once they're complete.
use axum::body::Bytes;
use futures_util::{Stream, StreamExt};

/// Rack's limits (`Rack::Multipart::Parser`).
const PREAMBLE_LIMIT: usize = 16 * 1024;
const HEADERS_LIMIT: usize = 64 * 1024;

pub(super) type StreamError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, thiserror::Error)]
#[error("multipart preamble or part headers too long")]
pub(super) struct Unbounded;

pub(super) fn bounded<S>(
    stream: S,
    boundary: &str,
) -> impl Stream<Item = Result<Bytes, StreamError>> + Send + use<S>
where
    S: Stream<Item = Result<Bytes, axum::Error>> + Send + Unpin,
{
    let sections = Some(Sections::new(boundary));
    futures_util::stream::try_unfold((stream, sections), |(mut stream, sections)| async move {
        let Some(mut sections) = sections else {
            return Ok(None);
        };
        while let Some(chunk) = stream.next().await {
            let ready = sections.push(&chunk?)?;
            if !ready.is_empty() {
                return Ok(Some((ready, (stream, Some(sections)))));
            }
        }
        // Whatever is unfinished is multer's to refuse.
        let rest = Bytes::from(sections.held);
        Ok((!rest.is_empty()).then_some((rest, (stream, None))))
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Section {
    Preamble,
    /// Right after a boundary: `--` closes the body, anything else belongs to a part.
    Delimiter,
    /// The blanks allowed between a boundary and its line's end.
    Padding,
    Headers,
    Data,
    /// The closing boundary, or a syntax error: multer reads no further than this.
    End,
}

struct Sections {
    /// `--boundary`, and the same on a new line, where every one but the first must be.
    first: Vec<u8>,
    next: Vec<u8>,
    section: Section,
    /// Bytes multer hasn't been given yet.
    held: Vec<u8>,
    /// Where the current section starts in `held`, for one that's held until it's complete.
    start: usize,
    /// The part of `held` already searched.
    cursor: usize,
}

impl Sections {
    fn new(boundary: &str) -> Self {
        Self {
            first: format!("--{boundary}").into_bytes(),
            next: format!("\r\n--{boundary}").into_bytes(),
            section: Section::Preamble,
            held: Vec::new(),
            start: 0,
            cursor: 0,
        }
    }

    /// Adds a chunk, and returns what multer can have.
    fn push(&mut self, chunk: &[u8]) -> Result<Bytes, Unbounded> {
        self.held.extend_from_slice(chunk);
        while self.advance()? {}
        let ready = match self.section {
            Section::Preamble | Section::Headers => self.start,
            Section::End => self.held.len(),
            Section::Delimiter | Section::Padding | Section::Data => self.cursor,
        };
        let rest = self.held.split_off(ready);
        self.start = 0;
        self.cursor = self.cursor.saturating_sub(ready);
        Ok(std::mem::replace(&mut self.held, rest).into())
    }

    /// Moves to the next section, or returns false when `held` doesn't reach it.
    fn advance(&mut self) -> Result<bool, Unbounded> {
        let unread = self.held.len() - self.cursor;
        match self.section {
            Section::Preamble => {
                let found = search(&self.held, &mut self.cursor, &self.first);
                self.end_held_section(found, PREAMBLE_LIMIT, Section::Delimiter)
            }
            Section::Headers => {
                let found = search(&self.held, &mut self.cursor, b"\r\n\r\n");
                self.end_held_section(found, HEADERS_LIMIT, Section::Data)
            }
            Section::Data => {
                let found = search(&self.held, &mut self.cursor, &self.next);
                if found {
                    self.section = Section::Delimiter;
                }
                Ok(found)
            }
            Section::Delimiter if unread < 2 => Ok(false),
            Section::Delimiter => {
                self.section = if self.held[self.cursor..].starts_with(b"--") {
                    Section::End
                } else {
                    Section::Padding
                };
                Ok(true)
            }
            Section::Padding => {
                let blanks = self.held[self.cursor..]
                    .iter()
                    .take_while(|byte| matches!(byte, b' ' | b'\t'))
                    .count();
                self.cursor += blanks;
                if unread - blanks < 2 {
                    return Ok(false);
                }
                if self.held[self.cursor..].starts_with(b"\r\n") {
                    self.cursor += 2;
                    self.start = self.cursor;
                    self.section = Section::Headers;
                } else {
                    self.section = Section::End;
                }
                Ok(true)
            }
            Section::End => Ok(false),
        }
    }

    fn end_held_section(
        &mut self,
        found: bool,
        limit: usize,
        next: Section,
    ) -> Result<bool, Unbounded> {
        let end = if found { self.cursor } else { self.held.len() };
        if end - self.start > limit {
            return Err(Unbounded);
        }
        if found {
            self.section = next;
        }
        Ok(found)
    }
}

/// Moves `cursor` past `marker`, or up to where one could still begin.
fn search(held: &[u8], cursor: &mut usize, marker: &[u8]) -> bool {
    let index = memchr::memmem::find(&held[*cursor..], marker);
    *cursor = match index {
        Some(index) => *cursor + index + marker.len(),
        None => (*cursor).max((held.len() + 1).saturating_sub(marker.len())),
    };
    index.is_some()
}
