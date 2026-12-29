//! Agents' storage folders across Agent REST, MCP and the app: who may do what, the workspace's
//! limits, and the headers that keep an untrusted file from running.

use super::agent_http_tests::setup;
use super::presenters::test_support::{Browser, DAVID, KEVIN, Reply, Req, TestApp};
use campfire_db::{
    Agent, AgentCredential, AgentKind, AgentStorageFile, NewAgent, NewCredential, User,
};
use campfire_kit::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot really";

fn jz_id() -> i64 {
    campfire_db::fixtures::identify("jz")
}

#[derive(Clone, Copy)]
struct Bot {
    agent: i64,
    secret: &'static str,
}

impl Bot {
    fn rest(self, path: &str) -> String {
        format!("/agents/storage/{}/{path}", self.agent)
    }
    fn spa(self, path: &str) -> String {
        format!("/api/v1/storage/{}/{path}", self.agent)
    }
    fn preview(self, path: &str) -> String {
        format!("/api/v1/storage_preview/{}/{path}", self.agent)
    }
}

async fn app() -> TestApp {
    setup().await.without_job_runner().await
}

async fn make_bot(a: &TestApp, secret: &'static str, kind: AgentKind, owner: i64) -> Bot {
    let agent = a
        .db()
        .write(move |tx| {
            let bot = User::create_bot(tx, secret, None)?;
            let agent = Agent::create(
                tx,
                NewAgent {
                    user_id: bot.id,
                    owner_id: Some(owner),
                    kind,
                    ..Default::default()
                },
            )?;
            let digest = format!("{:x}", Sha256::digest(secret));
            AgentCredential::create(
                tx,
                NewCredential {
                    agent_id: agent.id,
                    created_by_id: owner,
                    name: "storage-test".into(),
                    token_last_four: digest[..4].into(),
                    token_digest: digest,
                    ..Default::default()
                },
            )?;
            Ok(agent.id)
        })
        .await
        .unwrap();
    Bot { agent, secret }
}

fn bearer(bot: Bot, method: Method, path: &str) -> Req {
    Req::new(method, path).header("authorization", &format!("Bearer {}", bot.secret))
}

async fn send(a: &TestApp, req: Req) -> Reply {
    a.anonymous().send(req).await
}

async fn put(a: &TestApp, bot: Bot, path: &str, body: &[u8]) -> Reply {
    send(a, bearer(bot, Method::PUT, &bot.rest(path)).body(body)).await
}

async fn mcp(a: &TestApp, bot: Bot, name: &str, arguments: Value) -> Result<Value, Value> {
    let call = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    let reply = send(a, bearer(bot, Method::POST, "/agents/mcp").json_body(&call)).await;
    assert_eq!(reply.status.as_u16(), 200, "{}", reply.text());
    let result = &reply.json()["result"];
    let content = result["structuredContent"].clone();
    match result["isError"].as_bool() {
        Some(false) => Ok(content),
        _ => Err(content),
    }
}

async fn get(browser: &mut Browser<'_>, path: &str) -> Reply {
    browser.send(Req::new(Method::GET, path)).await
}

async fn upload(browser: &mut Browser<'_>, path: &str, body: &[u8]) -> Reply {
    browser.write(Req::new(Method::PUT, path).body(body)).await
}

async fn delete(browser: &mut Browser<'_>, path: &str) -> Reply {
    browser.write(Req::new(Method::DELETE, path)).await
}

async fn execute(a: &TestApp, sql: &'static str, params: impl rusqlite::Params + Send + 'static) {
    a.db()
        .write(move |tx| Ok(tx.conn().execute(sql, params)?))
        .await
        .unwrap();
}

async fn limits(a: &TestApp, limits: Value) -> Reply {
    let mut david = a.sign_in(DAVID).await;
    david
        .write(Req::new(Method::PATCH, "/api/v1/admin/workspace").json_body(&limits))
        .await
}

fn header(reply: &Reply, name: &str) -> String {
    reply.header(name).unwrap_or_default().to_owned()
}

fn status(reply: &Reply) -> u16 {
    reply.status.as_u16()
}

/// Whether each of the folder's files has its blob on disk.
async fn blobs(a: &TestApp, bot: Bot) -> Vec<bool> {
    let files = a
        .db()
        .read(move |conn| AgentStorageFile::list(conn, bot.agent, ""))
        .await
        .unwrap();
    files
        .iter()
        .map(|file| a.booted.app.storage.service.exist(&file.storage_key))
        .collect()
}

fn files_on_disk(a: &TestApp) -> usize {
    fn count(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |entries| {
            entries
                .map(|entry| entry.unwrap().path())
                .map(|path| if path.is_dir() { count(&path) } else { 1 })
                .sum()
        })
    }
    count(a.booted.app.storage.service.root())
}

#[tokio::test]
async fn an_agent_keeps_files_over_rest() {
    let a = app().await;
    let seeded = files_on_disk(&a);
    let bot = make_bot(&a, "storage-one", AgentKind::Personal, KEVIN).await;

    let saved = put(&a, bot, "reports/q4%20chart.png", PNG).await;
    assert_eq!(status(&saved), 201, "{}", saved.text());
    let saved = saved.json();
    let url = format!("/api/v1/storage/{}/reports/q4%20chart.png", bot.agent);
    let sha256 = format!("{:x}", Sha256::digest(PNG));
    assert_eq!(saved["file"]["path"], "reports/q4 chart.png");
    assert_eq!(saved["file"]["url"], url);
    assert_eq!(saved["file"]["content_type"], "image/png");
    assert_eq!(saved["file"]["size_bytes"], PNG.len());
    assert_eq!(saved["file"]["sha256"], sha256);
    assert_eq!(saved["used_bytes"], PNG.len());
    assert_eq!(saved["quota_bytes"], 104_857_600);

    // `self` names the caller's own folder.
    let own = "/agents/storage/self/notes.md";
    let request = bearer(bot, Method::PUT, own).body(&b"# Notes"[..]);
    assert_eq!(status(&send(&a, request).await), 201);
    let request = bearer(bot, Method::PUT, own)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(&b"a=1&b=2"[..]);
    let replaced = send(&a, request).await;
    assert_eq!(status(&replaced), 200);
    assert_eq!(replaced.json()["file"]["content_type"], "text/markdown");
    assert_eq!(replaced.json()["file"]["size_bytes"], 7);
    assert_eq!(blobs(&a, bot).await, [true, true]);
    assert_eq!(files_on_disk(&a), seeded + 2);

    let listed = send(&a, bearer(bot, Method::GET, "/agents/storage/self")).await;
    let listed = listed.json();
    assert_eq!(listed["agent_id"], bot.agent);
    assert_eq!(listed["max_file_bytes"], 10_485_760);
    assert_eq!(listed["files"].as_array().unwrap().len(), 2);
    let listed = send(
        &a,
        bearer(bot, Method::GET, "/agents/storage/self?prefix=reports"),
    )
    .await;
    assert_eq!(listed.json()["prefix"], "reports");
    assert_eq!(listed.json()["files"][0]["url"], url);

    let read = send(&a, bearer(bot, Method::GET, own)).await;
    assert_eq!(read.text(), "a=1&b=2");
    assert!(header(&read, "content-disposition").starts_with("attachment; filename=\"notes.md\""));
    assert_eq!(header(&read, "cache-control"), "private, no-cache");

    let gone = send(
        &a,
        bearer(bot, Method::DELETE, "/agents/storage/self/reports"),
    )
    .await;
    assert_eq!(
        gone.json(),
        json!({"deleted_count": 1, "freed_bytes": PNG.len(), "used_bytes": 7})
    );
    let again = bearer(bot, Method::DELETE, "/agents/storage/self/reports");
    assert_eq!(status(&send(&a, again).await), 404);
    assert_eq!(files_on_disk(&a), seeded + 1);
}

#[tokio::test]
async fn an_agent_reads_others_and_writes_only_its_own() {
    let a = app().await;
    let bot = make_bot(&a, "storage-one", AgentKind::Personal, KEVIN).await;
    let other = make_bot(&a, "storage-two", AgentKind::Workspace, DAVID).await;
    put(&a, bot, "a.txt", b"mine").await;

    let read = send(&a, bearer(other, Method::GET, &bot.rest("a.txt"))).await;
    assert_eq!((status(&read), read.text().as_str()), (200, "mine"));
    let folder = format!("/agents/storage/{}", bot.agent);
    assert_eq!(
        status(&send(&a, bearer(other, Method::GET, &folder)).await),
        200
    );
    for (method, path) in [
        (Method::PUT, bot.rest("a.txt")),
        (Method::PUT, bot.rest("new.txt")),
        (Method::DELETE, bot.rest("a.txt")),
    ] {
        let refused = send(&a, bearer(other, method, &path).body(&b"theirs"[..])).await;
        assert_eq!(status(&refused), 403, "{path}");
    }
    let read = send(&a, bearer(bot, Method::GET, &bot.rest("a.txt"))).await;
    assert_eq!(read.text(), "mine");

    for path in [
        "/agents/storage/0/a.txt",
        "/agents/storage/999999/a.txt",
        "/agents/storage/me/a.txt",
        "/agents/storage/self/missing",
        "/agents/storage/999999",
    ] {
        let missing = send(&a, bearer(bot, Method::GET, path)).await;
        assert_eq!(status(&missing), 404, "{path}");
    }
    let unsigned = send(&a, Req::new(Method::GET, &bot.rest("a.txt"))).await;
    assert_ne!(status(&unsigned), 200);

    // A folder closes to other agents while its agent is paused, and the agent can't use it.
    execute(
        &a,
        "UPDATE agents SET paused_at='2026-01-01 00:00:00' WHERE id=?",
        [bot.agent],
    )
    .await;
    let read = send(&a, bearer(other, Method::GET, &bot.rest("a.txt"))).await;
    assert_eq!(status(&read), 404);
    assert_eq!(status(&put(&a, bot, "a.txt", b"x").await), 403);
}

#[tokio::test]
async fn paths_that_climb_or_collide_are_refused() {
    let a = app().await;
    let bot = make_bot(&a, "storage-one", AgentKind::Personal, KEVIN).await;
    let mut david = a.sign_in(DAVID).await;
    put(&a, bot, "dir/file.txt", b"x").await;
    let disk = files_on_disk(&a);
    for path in [
        "../a",
        "..%2fa",
        "%2e%2e/a",
        "a/%2e%2e/%2e%2e/b",
        "a%2f..%2fb",
        "a//b",
        "%2fetc%2fpasswd",
        "a%5cb",
        "a%00b",
        "a%0ab",
        "a%23b",
        "a%3fb",
        "a/",
    ] {
        for reply in [
            put(&a, bot, path, b"x").await,
            send(&a, bearer(bot, Method::GET, &bot.rest(path))).await,
            send(&a, bearer(bot, Method::DELETE, &bot.rest(path))).await,
            upload(&mut david, &bot.spa(path), b"x").await,
            get(&mut david, &bot.spa(path)).await,
            get(&mut david, &bot.preview(path)).await,
            delete(&mut david, &bot.spa(path)).await,
        ] {
            assert_eq!(status(&reply), 422, "{path}: {}", reply.text());
        }
    }
    for path in ["dir", "dir/file.txt/x"] {
        assert_eq!(status(&put(&a, bot, path, b"x").await), 409, "{path}");
        let refused = upload(&mut david, &bot.spa(path), b"x").await;
        assert_eq!(status(&refused), 409);
        assert_eq!(refused.json()["error"]["_tag"], "Conflict");
    }
    for prefix in ["dir/", "..", "a//b"] {
        let listed = get(
            &mut david,
            &format!("/api/v1/storage/{}?prefix={prefix}", bot.agent),
        )
        .await;
        assert_eq!(status(&listed), 422, "{prefix}");
    }
    assert_eq!(files_on_disk(&a), disk);
}

#[tokio::test]
async fn the_workspace_limits_apply_everywhere() {
    let a = app().await;
    let seeded = files_on_disk(&a);
    let bot = make_bot(&a, "storage-one", AgentKind::Personal, KEVIN).await;
    let set = limits(
        &a,
        json!({"storageMaxFileBytes": 1024, "storageQuotaBytes": 1500}),
    )
    .await;
    assert_eq!(status(&set), 200, "{}", set.text());
    assert_eq!(set.json()["storageMaxFileBytes"], 1024);
    assert_eq!(set.json()["storageQuotaBytes"], 1500);
    let details: String = a
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT details FROM audit_logs WHERE action='account.settings.change' ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&details).unwrap(),
        json!({
            "storage_max_file_bytes": {"before": 10_485_760, "after": 1024},
            "storage_quota_bytes": {"before": 104_857_600, "after": 1500},
        })
    );
    for (field, value) in [
        ("storageMaxFileBytes", 1023_i64),
        ("storageMaxFileBytes", 52_428_801),
        ("storageQuotaBytes", -1),
        ("storageQuotaBytes", 10_737_418_241),
    ] {
        let refused = limits(&a, json!({ field: value })).await;
        assert_eq!(status(&refused), 422, "{field}={value}");
        assert!(refused.json()["error"]["fields"][field].is_array());
    }

    let mut kevin = a.sign_in(KEVIN).await;
    let big = [b'x'; 1025];
    assert_eq!(status(&put(&a, bot, "big", &big).await), 413);
    let refused = upload(&mut kevin, &bot.spa("big"), &big).await;
    assert_eq!(status(&refused), 413);
    assert_eq!(refused.json()["error"]["_tag"], "PayloadTooLarge");
    // A body longer than its declared length allows is stopped as it arrives.
    let lied = bearer(bot, Method::PUT, &bot.rest("big"))
        .header("content-length", "1")
        .body(&big[..]);
    assert_eq!(status(&send(&a, lied).await), 413);
    let error = mcp(
        &a,
        bot,
        "storage_write",
        json!({"path": "big", "content": "x".repeat(1025)}),
    )
    .await
    .unwrap_err();
    assert_eq!(error["status"], "payload_too_large");

    assert_eq!(status(&put(&a, bot, "a", &big[..1024]).await), 201);
    let over = put(&a, bot, "b", &big[..477]).await;
    assert_eq!(status(&over), 422);
    assert!(over.text().contains("quota"), "{}", over.text());
    let refused = upload(&mut kevin, &bot.spa("b"), &big[..477]).await;
    assert!(refused.json()["error"]["fields"]["file"].is_array());
    assert_eq!(status(&put(&a, bot, "b", &big[..476]).await), 201);
    assert_eq!(files_on_disk(&a), seeded + 2);

    limits(&a, json!({"storageQuotaBytes": 0})).await;
    let off = put(&a, bot, "a", b"").await;
    assert_eq!(status(&off), 422);
    assert!(off.text().contains("turned off"), "{}", off.text());
    assert_eq!(status(&delete(&mut kevin, &bot.spa("a")).await), 200);
}

#[tokio::test]
async fn people_read_and_only_owners_and_admins_write() {
    let a = app().await;
    let seeded = files_on_disk(&a);
    let bot = make_bot(&a, "storage-one", AgentKind::Personal, KEVIN).await;
    let folder = format!("/api/v1/storage/{}", bot.agent);
    let mut kevin = a.sign_in(KEVIN).await;
    let mut david = a.sign_in(DAVID).await;
    let mut jz = a.sign_in(jz_id()).await;

    let saved = upload(&mut kevin, &bot.spa("r/a.txt"), b"one").await;
    assert_eq!(status(&saved), 201, "{}", saved.text());
    assert_eq!(saved.json()["file"]["contentType"], "text/plain");
    assert_eq!(saved.json()["usedBytes"], 3);
    assert_eq!(
        status(&upload(&mut david, &bot.spa("r/a.txt"), b"three").await),
        200
    );

    for (browser, writes) in [(&mut kevin, true), (&mut david, true), (&mut jz, false)] {
        let listed = get(browser, &format!("{folder}?prefix=r")).await;
        assert_eq!(status(&listed), 200, "{}", listed.text());
        let listed = listed.json();
        assert_eq!(listed["canWrite"], writes);
        assert_eq!(listed["agent"]["id"], bot.agent);
        assert_eq!(listed["agent"]["name"], "storage-one");
        assert!(listed["agent"]["avatarUrl"].is_string());
        assert_eq!(listed["files"][0]["path"], "r/a.txt");
        assert_eq!(listed["files"][0]["url"], bot.spa("r/a.txt"));
        assert_eq!(listed["usedBytes"], 5);
        let shown = get(browser, &bot.preview("r/a.txt")).await.json();
        assert_eq!(shown["canWrite"], writes);
        assert_eq!(
            shown["preview"],
            json!({"kind": "code", "language": "text", "text": "three", "truncated": false})
        );
    }
    assert_eq!(status(&upload(&mut jz, &bot.spa("b"), b"x").await), 403);
    let refused = delete(&mut jz, &bot.spa("r")).await;
    assert_eq!(status(&refused), 403);
    assert_eq!(refused.json()["error"]["_tag"], "Forbidden");

    // A write needs the page's token.
    let forged = kevin
        .send(Req::new(Method::PUT, &bot.spa("b")).body(&b"x"[..]))
        .await;
    assert_eq!(status(&forged), 422);
    assert_eq!(forged.json()["error"]["_tag"], "InvalidAuthenticityToken");
    for path in [folder.clone(), bot.spa("r/a.txt"), bot.preview("r/a.txt")] {
        assert_eq!(status(&get(&mut a.anonymous(), &path).await), 401, "{path}");
    }

    execute(
        &a,
        "UPDATE agents SET suspended_at='2026-01-01 00:00:00' WHERE id=?",
        [bot.agent],
    )
    .await;
    for path in [folder.clone(), bot.spa("r/a.txt"), bot.preview("r/a.txt")] {
        assert_eq!(status(&get(&mut jz, &path).await), 404, "{path}");
        assert_eq!(status(&get(&mut kevin, &path).await), 200, "{path}");
    }
    let deleted = delete(&mut david, &bot.spa("r")).await;
    assert_eq!(
        deleted.json(),
        json!({"deletedCount": 1, "freedBytes": 5, "usedBytes": 0})
    );
    assert_eq!(files_on_disk(&a), seeded);

    execute(&a, "UPDATE users SET status=1 WHERE id=?", [KEVIN]).await;
    assert_ne!(status(&get(&mut kevin, &folder).await), 200);
}

#[tokio::test]
async fn a_served_file_can_not_run_in_the_app() {
    let a = app().await;
    let bot = make_bot(&a, "storage-one", AgentKind::Personal, KEVIN).await;
    let mut jz = a.sign_in(jz_id()).await;
    for (path, declared, body, inline) in [
        ("a.png", "image/png", PNG, true),
        ("a.jpg", "image/jpeg", PNG, true),
        ("a.gif", "image/gif", PNG, true),
        ("a.webp", "image/webp", PNG, true),
        ("a.avif", "image/avif", PNG, true),
        (
            "a.html",
            "text/html",
            b"<script>alert(1)</script>".as_slice(),
            false,
        ),
        ("a.svg", "image/svg+xml", b"<svg onload=\"x()\"/>", false),
        ("a.js", "application/javascript", b"alert(1)", false),
        ("b.js", "text/javascript", b"alert(1)", false),
        ("a.xhtml", "application/xhtml+xml", b"<html/>", false),
        ("a.xml", "text/xml", b"<a/>", false),
        ("a.pdf", "application/pdf", b"%PDF-1.4", false),
        ("a.txt", "text/plain", b"hi", false),
        // A malformed type is ignored for the one the name gives.
        ("bad.png", "image/png, text/html", b"<script>", true),
        ("worse.png", "text/html\u{e9}", b"<script>", true),
    ] {
        let request = bearer(bot, Method::PUT, &bot.rest(path))
            .header("content-type", declared)
            .body(body);
        let saved = send(&a, request).await;
        assert_eq!(status(&saved), 201, "{path}: {}", saved.text());
        let from_app = get(&mut jz, &bot.spa(path)).await;
        let from_rest = send(&a, bearer(bot, Method::GET, &bot.rest(path))).await;
        let download = get(&mut jz, &format!("{}?download=1", bot.spa(path))).await;
        for (reply, inline) in [(from_app, inline), (from_rest, inline), (download, false)] {
            assert_eq!(status(&reply), 200, "{path}: {}", reply.text());
            assert_eq!(reply.body, body, "{path}");
            assert_eq!(header(&reply, "x-content-type-options"), "nosniff");
            if inline {
                assert!(header(&reply, "content-type").starts_with("image/"));
                assert!(!header(&reply, "content-type").contains(','));
            }
            assert_eq!(header(&reply, "cache-control"), "private, no-cache");
            assert_eq!(
                header(&reply, "content-security-policy"),
                "default-src 'none'; sandbox"
            );
            let disposition = if inline { "inline;" } else { "attachment;" };
            assert!(
                header(&reply, "content-disposition").starts_with(disposition),
                "{path}: {}",
                header(&reply, "content-disposition")
            );
            assert_eq!(
                header(&reply, "etag"),
                format!("\"{:x}\"", Sha256::digest(body))
            );
        }
    }

    let etag = format!("\"{:x}\"", Sha256::digest(PNG));
    let fresh = jz
        .send(Req::new(Method::GET, &bot.spa("a.png")).header("if-none-match", &etag))
        .await;
    assert_eq!(status(&fresh), 304);
    assert!(fresh.body.is_empty());
    let head = jz.send(Req::new(Method::HEAD, &bot.spa("a.png"))).await;
    assert_eq!(status(&head), 200);
    assert_eq!(header(&head, "content-length"), PNG.len().to_string());
    assert!(head.body.is_empty());

    // The name in the header is only ever a name.
    put(&a, bot, "x%22%3b%20evil=1%3b%20%F0%9F%8E%89.html", b"x").await;
    let named = get(&mut jz, &bot.spa("x%22%3b%20evil=1%3b%20%F0%9F%8E%89.html")).await;
    let disposition = header(&named, "content-disposition");
    assert_eq!(disposition.matches('"').count(), 2, "{disposition}");
}

#[tokio::test]
async fn previews_come_in_kinds() {
    let a = app().await;
    let bot = make_bot(&a, "storage-one", AgentKind::Personal, KEVIN).await;
    let mut jz = a.sign_in(jz_id()).await;
    let report = format!("# Q4\n\n![Chart]({}) @here\n", bot.spa("chart.png"));
    for (path, body) in [
        ("chart.png", PNG),
        ("report.md", report.as_bytes()),
        ("page.html", b"<h1>Hi</h1>"),
        ("data.csv", b"a,b\n1,2\n"),
        ("data.json", b"{\"a\":1}"),
        ("blob", b"\x00\x01"),
    ] {
        assert_eq!(status(&put(&a, bot, path, body).await), 201, "{path}");
    }
    let mut previews = Vec::new();
    for path in [
        "chart.png",
        "report.md",
        "page.html",
        "data.csv",
        "data.json",
        "blob",
    ] {
        let shown = get(&mut jz, &bot.preview(path)).await;
        assert_eq!(status(&shown), 200, "{path}: {}", shown.text());
        let shown = shown.json();
        assert_eq!(shown["file"]["path"], path);
        assert_eq!(shown["agent"]["name"], "storage-one");
        previews.push(shown["preview"].clone());
    }
    assert_eq!(
        previews[0],
        json!({"kind": "image", "src": bot.spa("chart.png")})
    );
    let html = previews[1]["bodyHtml"].as_str().unwrap();
    assert!(html.contains(&format!(
        "<img class=\"storage-image\" src=\"{}\" alt=\"Chart\" loading=\"lazy\">",
        bot.spa("chart.png")
    )));
    assert!(html.contains("@here") && !html.contains("data-group-mention"));
    assert_eq!(
        previews[2],
        json!({"kind": "html", "source": "<h1>Hi</h1>", "truncated": false})
    );
    assert_eq!(
        previews[3],
        json!({"kind": "table", "headers": ["a", "b"], "rows": [["1", "2"]], "totalRows": 1, "truncated": false})
    );
    assert_eq!(previews[4]["text"], "{\n  \"a\": 1\n}");
    assert_eq!(previews[5], json!({"kind": "binary"}));
    assert_eq!(status(&get(&mut jz, &bot.preview("missing")).await), 404);
}

#[tokio::test]
async fn a_storage_image_shows_in_a_message() {
    let a = app().await;
    let bot = make_bot(&a, "storage-one", AgentKind::Personal, KEVIN).await;
    let mut david = a.sign_in(DAVID).await;
    let room = super::presenters::test_support::ALL_TALK;
    let source = format!(
        "![Chart]({}) ![no](https://example.com/a.png) [data]({})",
        bot.spa("chart.png"),
        bot.spa("data.csv")
    );
    let posted = david
        .write(
            Req::new(Method::POST, &format!("/api/v1/rooms/{room}/messages"))
                .json_body(&json!({"markdownSource": source, "clientMessageId": "storage-1"})),
        )
        .await;
    assert!(posted.status.is_success(), "{}", posted.text());
    let listed = get(&mut david, &format!("/api/v1/rooms/{room}/messages")).await;
    let text = listed.json().to_string();
    assert!(
        text.contains(&format!(
            "<img class=\\\"storage-image\\\" src=\\\"{}\\\" alt=\\\"Chart\\\" loading=\\\"lazy\\\">",
            bot.spa("chart.png")
        )),
        "{text}"
    );
    assert!(text.contains(&format!("<a href=\\\"{}\\\">data</a>", bot.spa("data.csv"))));
    assert!(!text.contains("src=\\\"https://example.com"));
}

#[tokio::test]
async fn an_agent_keeps_files_over_mcp() {
    let a = app().await;
    let bot = make_bot(&a, "storage-one", AgentKind::Personal, KEVIN).await;
    let other = make_bot(&a, "storage-two", AgentKind::Workspace, DAVID).await;

    let saved = mcp(
        &a,
        bot,
        "storage_write",
        json!({"path": "r/notes.md", "content": "# Été"}),
    )
    .await
    .unwrap();
    assert_eq!(saved["file"]["content_type"], "text/markdown");
    assert_eq!(saved["file"]["url"], bot.spa("r/notes.md"));
    let saved = mcp(
        &a,
        bot,
        "storage_write",
        json!({"path": "chart.png", "content": "iVBORw0KGgo=", "encoding": "base64"}),
    )
    .await
    .unwrap();
    assert_eq!(saved["file"]["content_type"], "image/png");
    assert_eq!(saved["file"]["size_bytes"], 8);

    let read = mcp(&a, bot, "storage_read", json!({"path": "r/notes.md"}))
        .await
        .unwrap();
    assert_eq!(read["encoding"], "utf8");
    assert_eq!(read["content"], "# Été");
    assert_eq!(read["size_bytes"], 7);
    let read = mcp(
        &a,
        other,
        "storage_read",
        json!({"path": "chart.png", "agent_id": bot.agent}),
    )
    .await
    .unwrap();
    assert_eq!(read["encoding"], "base64");
    assert_eq!(read["content"], "iVBORw0KGgo=");

    let listed = mcp(&a, bot, "storage_list", json!({})).await.unwrap();
    assert_eq!(listed["agent_id"], bot.agent);
    assert_eq!(listed["files"].as_array().unwrap().len(), 2);
    let listed = mcp(
        &a,
        other,
        "storage_list",
        json!({"agent_id": bot.agent, "prefix": "r"}),
    )
    .await
    .unwrap();
    assert_eq!(listed["files"][0]["path"], "r/notes.md");

    for (arguments, status) in [
        (
            json!({"path": "../x", "content": ""}),
            "unprocessable_entity",
        ),
        (json!({"path": "r", "content": ""}), "conflict"),
        (
            json!({"path": "x", "content": "!", "encoding": "base64"}),
            "unprocessable_entity",
        ),
        (
            json!({"path": "x", "content": "", "encoding": "hex"}),
            "unprocessable_entity",
        ),
    ] {
        let error = mcp(&a, bot, "storage_write", arguments.clone())
            .await
            .unwrap_err();
        assert_eq!(error["status"], status, "{arguments}");
    }
    // Writes have no agent_id: naming one can't reach another folder.
    let own = mcp(
        &a,
        other,
        "storage_write",
        json!({"path": "chart.png", "content": "x", "agent_id": bot.agent}),
    )
    .await
    .unwrap();
    assert_eq!(own["file"]["url"], other.spa("chart.png"));
    mcp(
        &a,
        other,
        "storage_delete",
        json!({"path": "chart.png", "agent_id": bot.agent}),
    )
    .await
    .unwrap();
    assert_eq!(blobs(&a, bot).await, [true, true]);

    let large = "x".repeat(512 * 1024);
    put(&a, bot, "large.txt", large.as_bytes()).await;
    let read = mcp(&a, bot, "storage_read", json!({"path": "large.txt"}))
        .await
        .unwrap();
    assert_eq!(read["content"].as_str().unwrap().len(), large.len());
    put(&a, bot, "larger.txt", format!("{large}x").as_bytes()).await;
    let error = mcp(&a, bot, "storage_read", json!({"path": "larger.txt"}))
        .await
        .unwrap_err();
    assert_eq!(error["status"], "payload_too_large");
    assert!(error["error"].as_str().unwrap().contains("524289 bytes"));

    let gone = mcp(&a, bot, "storage_delete", json!({"path": "r"}))
        .await
        .unwrap();
    assert_eq!(gone["deleted_count"], 1);
    let error = mcp(&a, bot, "storage_read", json!({"path": "r/notes.md"}))
        .await
        .unwrap_err();
    assert_eq!(error["status"], "not_found");
}
