//! `Embeds::ImageProxy`: signed URLs, raster-only content, bounded bodies, and pinned fetches.
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

use bytes::Bytes;
use campfire_richtext::uri;
use hyper::Method;
use rails_compat::{Secrets, verifiers::embed_image};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::net::{Network, guard, http::Body};
use super::opengraph::fetch::{self, FetchOptions};

pub const MAX_BODY_SIZE: usize = 5 * 1024 * 1024;
const MAX_REQUESTS: usize = 10;

/// How long one image may take, from the name lookup to the end of the body.
const FETCH_DEADLINE: Duration = Duration::from_secs(10);

/// How long an image waits for a slot. With [`FETCH_DEADLINE`], that's within the front server's
/// 30 s for a response.
const SLOT_DEADLINE: Duration = Duration::from_secs(15);

/// The most images in memory at once, for everyone and for one member. More wait their turn.
const MAX_IMAGES: usize = 32;
const MAX_IMAGES_PER_MEMBER: usize = 8;
const ALLOWED_CONTENT_TYPES: &[&str] = &[
    "image/jpeg",
    "image/png",
    "image/gif",
    "image/webp",
    "image/avif",
    "image/bmp",
    "image/x-icon",
    "image/vnd.microsoft.icon",
];

#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("Embeds::ImageProxy::Denied")]
    Denied,
    #[error("Embeds::ImageProxy::UnusableResponse")]
    UnusableResponse,
    #[error("too many images at once")]
    Busy,
    #[error("{0}")]
    Fetch(#[from] fetch::FetchError),
    #[error("{0}")]
    Guard(#[from] guard::GuardError),
    #[error("{0}")]
    Http(#[from] super::net::http::HttpError),
}

impl ProxyError {
    pub fn denied(&self) -> bool {
        matches!(
            self,
            Self::Denied | Self::Guard(_) | Self::Fetch(fetch::FetchError::Guard(_))
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Image {
    pub body: Vec<u8>,
    pub content_type: String,
}

pub fn signed_path(secrets: &Secrets, url: &str) -> String {
    campfire_routes::embed_image(embed_image::sign(secrets, url))
}

pub fn verified_url(secrets: &Secrets, signed: &str, now: jiff::Timestamp) -> Option<String> {
    embed_image::verified_url(secrets, signed, now)
}

struct Slots {
    all: Arc<Semaphore>,
    /// Only the members with images under way or waiting.
    members: Mutex<HashMap<i64, Weak<Semaphore>>>,
}

static SLOTS: LazyLock<Slots> = LazyLock::new(|| Slots {
    all: Arc::new(Semaphore::new(MAX_IMAGES)),
    members: Mutex::default(),
});

impl Slots {
    /// A slot of the member's, then one of everyone's, so that a member's queue is their own.
    async fn acquire(&self, member_id: i64) -> Result<[OwnedSemaphorePermit; 2], ProxyError> {
        let member = self.member(member_id);
        let acquired = tokio::time::timeout(SLOT_DEADLINE, async {
            let member = member.acquire_owned().await?;
            Ok::<_, tokio::sync::AcquireError>([member, self.all.clone().acquire_owned().await?])
        });
        acquired
            .await
            .map_err(|_| ProxyError::Busy)?
            .map_err(|_| ProxyError::Busy)
    }

    fn member(&self, id: i64) -> Arc<Semaphore> {
        let mut members = self.members.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(slots) = members.get(&id).and_then(Weak::upgrade) {
            return slots;
        }
        members.retain(|_, slots| slots.strong_count() > 0);
        let slots = Arc::new(Semaphore::new(MAX_IMAGES_PER_MEMBER));
        members.insert(id, Arc::downgrade(&slots));
        slots
    }
}

/// An image's bytes with the slots they take up until the response has sent them.
struct HeldImage {
    body: Vec<u8>,
    _slots: [OwnedSemaphorePermit; 2],
}

impl AsRef<[u8]> for HeldImage {
    fn as_ref(&self) -> &[u8] {
        &self.body
    }
}

/// [`fetch`] for a member's request: the bytes and their content type.
pub async fn fetch_for(
    member_id: i64,
    net: &Network,
    url: &str,
) -> Result<(Bytes, String), ProxyError> {
    let slots = SLOTS.acquire(member_id).await?;
    let image = fetch(net, url).await?;
    let held = HeldImage {
        body: image.body,
        _slots: slots,
    };
    Ok((Bytes::from_owner(held), image.content_type))
}

pub async fn fetch(net: &Network, url: &str) -> Result<Image, ProxyError> {
    tokio::time::timeout(FETCH_DEADLINE, fetch_image(net, url))
        .await
        .map_err(|_| ProxyError::Fetch(fetch::FetchError::Deadline))?
}

async fn fetch_image(net: &Network, url: &str) -> Result<Image, ProxyError> {
    let url = uri::parse(url).map_err(|_| ProxyError::Denied)?;
    if !url.is_http() {
        return Err(ProxyError::Denied);
    }
    let ip = guard::resolve(net.resolver.as_ref(), url.host.as_deref().unwrap_or("")).await?;
    // ImageProxy's MAX_REDIRECTS.times is ten requests, unlike OpenGraph's
    // (max_redirects + 1).times. Share only the transport and redirect guard. `fetch` keeps the
    // deadline.
    let options = FetchOptions {
        max_redirects: MAX_REQUESTS - 1,
        deadline: None,
    };
    let response = fetch::request(net, url, ip, Method::GET, options).await?;
    let content_type = response
        .content_type()
        .ok_or(ProxyError::UnusableResponse)?;
    if response.status != 200
        || !ALLOWED_CONTENT_TYPES.contains(&content_type.as_str())
        || response.content_length()?.unwrap_or(0) > MAX_BODY_SIZE as u64
    {
        return Err(ProxyError::UnusableResponse);
    }
    match response.read_body(MAX_BODY_SIZE).await? {
        Body::Complete(body) => Ok(Image { body, content_type }),
        Body::TooLarge => Err(ProxyError::UnusableResponse),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::test_support::{
        FakeServer, Route, on_stepped_clock, stalling_network, trickling_server_with_ready,
    };

    #[tokio::test(start_paused = true)]
    async fn an_image_has_a_deadline_for_its_lookup_and_its_body() {
        let (server, _) =
            trickling_server_with_ready("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n\r\n").await;
        let net = stalling_network(["images.example"], server);
        for url in [
            "http://images.example/a.png",
            "http://stalled.example/a.png",
        ] {
            let started = tokio::time::Instant::now();
            let fetched = on_stepped_clock(fetch(&net, url)).await;
            assert!(matches!(
                fetched,
                Err(ProxyError::Fetch(fetch::FetchError::Deadline))
            ));
            assert_eq!(started.elapsed().as_secs(), FETCH_DEADLINE.as_secs());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_image_keeps_its_slot_until_its_bytes_are_sent() {
        let server = FakeServer::start(vec![
            Route::new("GET", "images.example", "/a.png", 200)
                .header("Content-Type", "image/png")
                .body("image"),
        ])
        .await;
        let net = stalling_network(["images.example"], server.addr);
        let get = || on_stepped_clock(fetch_for(9_001, &net, "http://images.example/a.png"));
        let mut sending = Vec::new();
        for _ in 0..MAX_IMAGES_PER_MEMBER {
            let (body, content_type) = get().await.unwrap();
            assert_eq!(
                (&body[..], content_type.as_str()),
                (&b"image"[..], "image/png")
            );
            sending.push(body);
        }
        assert!(matches!(get().await, Err(ProxyError::Busy)));
        sending.pop();
        get().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_member_waits_for_their_own_slots() {
        let slots = Slots {
            all: Arc::new(Semaphore::new(MAX_IMAGES)),
            members: Mutex::default(),
        };
        let mut held = Vec::new();
        for _ in 0..MAX_IMAGES_PER_MEMBER {
            held.push(slots.acquire(1).await.unwrap());
        }
        assert!(matches!(slots.acquire(1).await, Err(ProxyError::Busy)));
        let other = slots.acquire(2).await.unwrap();
        held.pop();
        held.push(slots.acquire(1).await.unwrap());

        drop((held, other));
        let _third = slots.acquire(3).await.unwrap();
        assert_eq!(slots.members.lock().unwrap().len(), 1);
        assert_eq!(slots.all.available_permits(), MAX_IMAGES - 1);
    }
}
