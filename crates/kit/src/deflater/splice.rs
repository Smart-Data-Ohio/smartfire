//! Bounded whole-page gzip cache, keyed by the same digest as the weak ETag.
use bytes::Bytes;
use flate2::{Compress, Compression, FlushCompress};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard};
const MIN_WHOLE_PAGE: usize = 1024;
const MAX_TEXT_PIECE_BYTES: usize = 16 << 20;
/// Larger pieces aren't stored: one would take a good part of a generation, and rotating
/// generations to fit it would push out the pieces pages keep using.
const MAX_STORED_TEXT_PIECE: usize = MAX_TEXT_PIECE_BYTES / 64;
/// What each stored piece costs beyond its bytes: the map entry, its key and the `Bytes`.
const TEXT_PIECE_OVERHEAD: usize = 128;

type Sha = [u8; 32];

#[derive(Debug)]
pub struct PageParts {
    len: usize,
    sha: Sha,
}

impl PageParts {
    pub fn whole(body: &[u8]) -> Option<Self> {
        (body.len() >= MIN_WHOLE_PAGE).then(|| Self {
            len: body.len(),
            sha: Sha256::digest(body).into(),
        })
    }

    pub fn fits(&self, body: &[u8]) -> bool {
        self.len == body.len()
    }

    // Keep the validator that a single text part produced.
    pub fn etag(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"T");
        hasher.update((self.len as u64).to_le_bytes());
        hasher.update(self.sha);
        hex::encode(&hasher.finalize()[..16])
    }

    pub fn gzip(&self, body: &[u8], mtime: u32) -> Vec<u8> {
        let cached = lock(&TEXT_PIECES).get(&self.sha);
        let piece = cached.unwrap_or_else(|| {
            let piece = compress(body);
            lock(&TEXT_PIECES).insert(self.sha, piece.clone());
            piece
        });
        let mut out = Vec::with_capacity(piece.len() + 20);
        out.extend_from_slice(&[0x1f, 0x8b, 8, 0]);
        out.extend_from_slice(&mtime.to_le_bytes());
        out.extend_from_slice(&[0, 3]);
        out.extend_from_slice(&piece);
        // A final empty block follows the sync flush.
        out.extend_from_slice(&[0x03, 0x00]);
        out.extend_from_slice(&crc32fast::hash(body).to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out
    }
}

fn compress(text: &[u8]) -> Bytes {
    let mut deflate = Compress::new(Compression::default(), false);
    let mut out = Vec::with_capacity(text.len() / 4 + 64);
    loop {
        let consumed = deflate.total_in() as usize;
        if out.capacity() - out.len() < 1024 {
            out.reserve(out.capacity().max(4096));
        }
        deflate
            .compress_vec(&text[consumed..], &mut out, FlushCompress::Sync)
            .expect("deflate doesn't fail on valid input");
        // Done once all input is in and the flush left spare room in the output.
        if deflate.total_in() as usize == text.len() && out.len() < out.capacity() {
            break;
        }
    }
    // Stored pieces live on, so they keep only what they use (`Bytes` keeps a `Vec`'s capacity).
    out.shrink_to_fit();
    out.into()
}
/// Text pieces in two generations: a read promotes an old piece, and when the young generation
/// fills half the budget it becomes the old one (dropping the previous old one). Bounded, and what
/// pages keep using stays.
#[derive(Default)]
struct TextPieces {
    young: HashMap<Sha, Bytes>,
    old: HashMap<Sha, Bytes>,
    young_bytes: usize,
}

impl TextPieces {
    fn get(&mut self, key: &Sha) -> Option<Bytes> {
        if let Some(piece) = self.young.get(key) {
            return Some(piece.clone());
        }
        let piece = self.old.remove(key)?;
        let deflated = piece.clone();
        self.insert(*key, piece);
        Some(deflated)
    }

    fn insert(&mut self, key: Sha, piece: Bytes) {
        if piece.len() > MAX_STORED_TEXT_PIECE {
            return;
        }
        self.young_bytes += piece.len() + TEXT_PIECE_OVERHEAD;
        self.young.insert(key, piece);
        if self.young_bytes > MAX_TEXT_PIECE_BYTES / 2 {
            self.old = std::mem::take(&mut self.young);
            self.young_bytes = 0;
        }
    }
}

static TEXT_PIECES: LazyLock<Mutex<TextPieces>> = LazyLock::new(Mutex::default);

fn lock<T>(mutex: &'static Mutex<T>) -> MutexGuard<'static, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn gunzip(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(bytes)
            .read_to_end(&mut out)
            .unwrap();
        out
    }

    #[test]
    fn a_page_without_fragments_is_one_stored_piece() {
        let body = format!(
            "<html><body>{}</body></html>",
            "<li>sidebar room</li>".repeat(200)
        );
        let parts = PageParts::whole(body.as_bytes()).unwrap();
        let gz = parts.gzip(body.as_bytes(), 0);
        assert_eq!(gunzip(&gz), body.as_bytes());
        let sha: Sha = Sha256::digest(body.as_bytes()).into();
        assert!(
            lock(&TEXT_PIECES).get(&sha).is_some(),
            "stored under the body's SHA-256"
        );
        assert_eq!(
            PageParts::whole(body.as_bytes())
                .unwrap()
                .gzip(body.as_bytes(), 0),
            gz
        );
        assert!(PageParts::whole(b"<p>small</p>").is_none());
    }

    #[test]
    fn text_pieces_stay_within_their_budget() {
        let mut texts = TextPieces::default();
        let size = MAX_STORED_TEXT_PIECE;
        let piece = || Bytes::from(vec![0; size]);
        for n in 0..=255u8 {
            texts.insert([n; 32], piece());
            let held = (texts.young.len() + texts.old.len()) * size;
            // Each generation may overshoot half the budget by the piece that filled it.
            assert!(held <= MAX_TEXT_PIECE_BYTES + 2 * size, "{held} bytes held");
        }
        assert!(texts.get(&[255; 32]).is_some(), "the latest is kept");
    }

    #[test]
    fn oversized_pieces_are_served_but_not_stored() {
        let mut texts = TextPieces::default();
        texts.insert([1; 32], Bytes::from(vec![0; 1024]));
        texts.insert([2; 32], Bytes::from(vec![0; MAX_STORED_TEXT_PIECE + 1]));
        assert!(texts.get(&[2; 32]).is_none());
        assert!(
            texts.get(&[1; 32]).is_some(),
            "an oversized piece pushes nothing out"
        );
    }

    #[test]
    fn stored_pieces_keep_only_what_they_use() {
        let text = "<p>repeated</p>".repeat(100_000);
        let piece = compress(text.as_bytes());
        let vec: Vec<u8> = piece.into();
        assert!(
            vec.capacity() < 64 * 1024,
            "{} bytes of capacity for {}",
            vec.capacity(),
            vec.len()
        );
    }
}
