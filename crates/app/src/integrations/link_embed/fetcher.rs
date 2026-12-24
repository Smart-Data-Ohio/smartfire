//! One-attempt durable `LinkEmbed::FetchJob` and its negative-cache fetcher.
use super::{
    Embed,
    metadata_parser::{self, Metadata},
};
use crate::{
    app::App,
    integrations::{
        net::Network,
        opengraph::{fetch::FetchOptions, location::Location},
    },
};
use campfire_db::{Job, Timestamp};
use campfire_jobs::{Execution, JobKind, JobResult, Outcome, RetryPolicy};
use campfire_richtext::uri;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchJob {
    pub embed_id: i64,
    /// Asked for by the fetch of another link in the same message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sibling: bool,
}
impl Job for FetchJob {
    const CLASS: &'static str = "LinkEmbed::FetchJob";
}
impl JobKind for FetchJob {
    const QUEUE: &'static str = crate::queue::LINKS_QUEUE;
    fn retry_policy() -> RetryPolicy {
        RetryPolicy::no_retries()
    }
}

pub async fn perform(app: App, job: FetchJob, _: Execution) -> JobResult {
    fetch_due(&app, &Network::for_links(), job)
        .await
        .map_err(crate::queue::discard_missing)?;
    Ok(Outcome::Done)
}

/// The job's fetch, unless another one refreshed the link while it waited.
pub async fn fetch_due(app: &App, net: &Network, job: FetchJob) -> campfire_db::Result<()> {
    let embed = find(app, job.embed_id).await?;
    if !embed.needs_fetch(Timestamp::from_jiff(app.clock.now())) {
        return Ok(());
    }
    refresh(app, net, embed, !job.sibling).await
}

const OPTIONS: FetchOptions = FetchOptions {
    max_redirects: 3,
    deadline: Some(PAGE_DEADLINE),
};

/// How long the page may take, from its name lookup to the end of its body, and how long the page
/// and the check of its image may take together.
const PAGE_DEADLINE: Duration = Duration::from_secs(10);
const PREVIEW_DEADLINE: Duration = Duration::from_secs(15);

pub async fn fetch(app: &App, net: &Network, id: i64) -> campfire_db::Result<()> {
    let embed = find(app, id).await?;
    refresh(app, net, embed, true).await
}

async fn find(app: &App, id: i64) -> campfire_db::Result<Embed> {
    app.db.read(move |conn| Embed::find(conn, id)).await
}

async fn refresh(
    app: &App,
    net: &Network,
    embed: Embed,
    siblings: bool,
) -> campfire_db::Result<()> {
    let result = fetch_metadata(net, &embed.normalized_url).await;
    app.db
        .write(move |tx| {
            Embed::find(tx.conn(), embed.id)?.save_fetch(
                tx,
                result.as_ref().map_err(|e| *e),
                siblings,
            )
        })
        .await
}

async fn fetch_metadata(net: &Network, url: &str) -> Result<Metadata, &'static str> {
    let started = Instant::now();
    let html = timeout_at(started + PAGE_DEADLINE, fetch_page(net, url))
        .await
        .map_err(|_| "Could not load this link")??;
    let base = url.to_string();
    let mut metadata = tokio::task::spawn_blocking(move || metadata_parser::parse(&html, &base))
        .await
        .map_err(|_| "Could not load this link")?
        .map_err(|_| "Could not load this link")?;
    if metadata.title.is_none() && metadata.description.is_none() {
        return Err("No preview available for this link");
    }
    if let Some(image) = metadata.image_url.take() {
        // A page keeps its text when its image takes too long.
        metadata.image_url = timeout_at(started + PREVIEW_DEADLINE, usable_image(net, image))
            .await
            .unwrap_or(None);
    }
    Ok(metadata)
}

async fn fetch_page(net: &Network, url: &str) -> Result<Vec<u8>, &'static str> {
    let mut location = Location::new_with_options(net, Some(url), OPTIONS);
    if !location.is_valid().await {
        return Err(if uri::parse(url).ok().is_some_and(|url| url.is_http()) {
            "is not public"
        } else {
            "is invalid"
        });
    }
    location
        .read_html()
        .await
        .filter(|html| {
            !String::from_utf8_lossy(html)
                .chars()
                .all(char::is_whitespace)
        })
        .ok_or("Could not load this link")
}

/// The image, when it's an `https:` one that answers with an image content type.
async fn usable_image(net: &Network, image: String) -> Option<String> {
    uri::parse(&image).ok().filter(|url| {
        url.scheme
            .as_deref()
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https"))
            && url.host.is_some()
    })?;
    let mut location = Location::new_with_options(net, Some(&image), OPTIONS);
    let content_type = location.fetch_content_type().await?.to_lowercase();
    [
        "image/jpeg",
        "image/png",
        "image/gif",
        "image/webp",
        "image/avif",
    ]
    .contains(&content_type.as_str())
    .then_some(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::test_support::{
        FakeServer, Route, on_stepped_clock, stalling_network, trickling_server_with_ready,
    };

    /// The preview, and the seconds of virtual time it took.
    async fn preview(net: &Network, url: &str) -> (Result<Metadata, &'static str>, u64) {
        let started = Instant::now();
        let fetched = on_stepped_clock(fetch_metadata(net, url)).await;
        (fetched, started.elapsed().as_secs())
    }

    #[tokio::test(start_paused = true)]
    async fn a_page_has_a_deadline_for_its_lookup_and_its_body() {
        let (server, _) =
            trickling_server_with_ready("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n").await;
        let net = stalling_network(["example.com"], server);
        for url in ["http://example.com/", "http://stalled.example/"] {
            let (fetched, seconds) = preview(&net, url).await;
            assert_eq!(fetched, Err("Could not load this link"), "{url}");
            assert_eq!(seconds, PAGE_DEADLINE.as_secs(), "{url}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_page_keeps_its_text_when_its_image_takes_too_long() {
        let page = |path: &str, title: &str| {
            let image = r#"<meta property="og:image" content="https://stalled.example/a.png">"#;
            Route::new("GET", "example.com", path, 200)
                .header("Content-Type", "text/html")
                .body(format!("{title}{image}"))
        };
        let server = FakeServer::start(vec![
            page("/titled", "<title>Title</title>"),
            page("/untitled", ""),
        ])
        .await;
        let net = stalling_network(["example.com"], server.addr);
        let (fetched, seconds) = preview(&net, "http://example.com/titled").await;
        let metadata = fetched.unwrap();
        assert_eq!(metadata.title.as_deref(), Some("Title"));
        assert_eq!(metadata.image_url, None);
        assert_eq!(seconds, PREVIEW_DEADLINE.as_secs());

        // Without text there's no card to put an image on.
        let (fetched, seconds) = preview(&net, "http://example.com/untitled").await;
        assert_eq!(fetched, Err("No preview available for this link"));
        assert!(seconds < PREVIEW_DEADLINE.as_secs());
    }
}
