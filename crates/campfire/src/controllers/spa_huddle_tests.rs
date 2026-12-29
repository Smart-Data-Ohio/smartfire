//! The S5 `/api/v1` huddle and stage endpoints over the seeded app with `SPA_ENABLED` and huddles
//! configured: the classic gates as envelopes, the contract's shapes, the sync twins of the huddle
//! broadcasts, and the classic frames unchanged with the sync engine on.

use std::net::SocketAddr;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use campfire_db::models::huddle_grant::HuddleGrant;
use campfire_db::models::room_delete::HuddleConfig;
use campfire_db::{CachedStatements, Membership, Room, RoomType, StageRole};
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

use crate::controllers::presenters::test_support::{
    BENDER_KEY, Browser, DAVID, HQ, JASON, KEVIN, Reply, Req, TestApp, seed_clock,
};

/// All Pets holds David but not Kevin.
const ALL_PETS: i64 = 104393281;

fn configured() -> crate::huddle::Config {
    crate::huddle::Config {
        public_url: Some("wss://public.example.test".into()),
        internal_url: Some("http://internal.example.test:7880".into()),
        api_key: Some("ws13-fixture-api-key".into()),
        api_secret: Some("ws13-fixture-api-secret".into()),
        gateway_secret: Some("ws13-fixture-gateway-secret".into()),
    }
}

fn domain() -> HuddleConfig {
    HuddleConfig {
        api_secret: Some("ws13-fixture-api-secret".into()),
        admin_configured: true,
    }
}

async fn app(spa: bool) -> Option<TestApp> {
    let env: &[(&str, &str)] = if spa { &[("SPA_ENABLED", "1")] } else { &[] };
    TestApp::boot_with_settings(configured(), seed_clock(), env).await
}

fn get(path: &str) -> Req {
    Req::new(Method::GET, path).header("accept", "application/json")
}

fn send_json(method: Method, path: &str, body: &Value) -> Req {
    Req::new(method, path)
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .body(body.to_string())
}

fn empty(method: Method, path: &str) -> Req {
    Req::new(method, path).header("accept", "application/json")
}

fn parse<T: serde::de::DeserializeOwned>(reply: &Reply) -> T {
    serde_json::from_slice(&reply.body).unwrap_or_else(|error| panic!("{error}: {}", reply.text()))
}

/// The envelope's tag and message.
fn denial(reply: &Reply) -> (StatusCode, String, String) {
    let body = reply.json();
    let error = &body["error"];
    (
        reply.status,
        error["_tag"].as_str().unwrap_or_default().into(),
        error["message"].as_str().unwrap_or_default().into(),
    )
}

fn denied(status: StatusCode, tag: &str, message: &str) -> (StatusCode, String, String) {
    (status, tag.into(), message.into())
}

/// A stage room hosted by David, with Jason (made a non-administrator) listening and Kevin
/// speaking: the room and the three memberships.
async fn stage(a: &TestApp) -> (Room, i64, i64, i64) {
    a.db()
        .write(|tx| {
            tx.conn()
                .execute_cached("UPDATE users SET role=0 WHERE id=?", [JASON])?;
            let room = Room::create_for(
                tx,
                RoomType::Stage,
                Some("Town Hall"),
                DAVID,
                &[DAVID, JASON, KEVIN],
            )?;
            let member = |tx: &campfire_db::Tx<'_>, user| {
                Membership::find_by_room_and_user(tx.conn(), room.id, user).map(|m| m.unwrap().id)
            };
            let (host, listener, speaker) =
                (member(tx, DAVID)?, member(tx, JASON)?, member(tx, KEVIN)?);
            Membership::find(tx.conn(), speaker)?.change_stage_role_with_config(
                tx,
                StageRole::Speaker,
                &domain(),
            )?;
            Ok((room, host, listener, speaker))
        })
        .await
        .unwrap()
}

async fn voice(a: &TestApp) -> Room {
    a.db()
        .write(|tx| {
            Room::create_for(
                tx,
                RoomType::Voice,
                Some("Lounge"),
                DAVID,
                &[DAVID, JASON, KEVIN],
            )
        })
        .await
        .unwrap()
}

/// What the gateway does when the participant connects: the grant is seen, so they're in the
/// call (and the presence and join-notice jobs run).
async fn seen(a: &TestApp, grant_id: i64) {
    a.db()
        .write(move |tx| {
            let mut grant = HuddleGrant::find_by_id(tx.conn(), grant_id)?.unwrap();
            grant.record_seen(tx)?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn join(b: &mut Browser<'_>, room_id: i64) -> api::HuddleCredentials {
    let reply = b
        .write(empty(
            Method::POST,
            &format!("/api/v1/rooms/{room_id}/huddle"),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    parse(&reply)
}

#[tokio::test]
async fn huddle_bootstrap_returns_the_effective_audio_bitrate_target() {
    let a = app(true).await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    assert_eq!(join(&mut david, HQ).await.audio_bitrate_target, 48_000);
    let voice = voice(&a).await;
    let (stage, _, _, _) = stage(&a).await;
    for (room, kind) in [(voice, "voice"), (stage, "stage")] {
        assert_eq!(join(&mut david, room.id).await.audio_bitrate_target, 48_000);
        let path = format!("/api/v1/rooms/{}", room.id);
        for (bitrate, expected) in [
            (json!(384_000), 384_000),
            (json!(96_000), 96_000),
            (json!(null), 48_000),
        ] {
            let body = json!({"type":kind,"userIds":[DAVID, JASON, KEVIN],"voiceBitrate":bitrate});
            let saved = david.write(send_json(Method::PATCH, &path, &body)).await;
            assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
            let credentials = join(&mut david, room.id).await;
            assert_eq!(credentials.audio_bitrate_target, expected);
            assert_grant(&credentials, room.id, true);
        }
    }
}

/// The LiveKit token's claims.
fn claims(credentials: &api::HuddleCredentials) -> Value {
    use base64::Engine as _;
    let payload = credentials.token.split('.').nth(1).expect("a JWT");
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .expect("base64url claims");
    serde_json::from_slice(&bytes).expect("JSON claims")
}

/// The token is the classic `Huddle#token`: this room, this identity, two minutes, and publishing
/// (with the classic sources) only when `publish`.
fn assert_grant(credentials: &api::HuddleCredentials, room_id: i64, publish: bool) {
    let claims = claims(credentials);
    let video = &claims["video"];
    assert_eq!(
        video["room"],
        rails_compat::jwt::livekit::room_name("ws13-fixture-api-secret", room_id)
    );
    assert_eq!(claims["sub"], credentials.identity.as_str());
    assert_eq!(
        claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(),
        120
    );
    assert_eq!(
        (video["canPublish"].as_bool(), credentials.can_publish),
        (Some(publish), publish)
    );
    let sources = if publish {
        json!(["microphone", "screen_share", "screen_share_audio", "camera"])
    } else {
        json!([])
    };
    assert_eq!(video["canPublishSources"], sources);
    assert_eq!(video["roomJoin"], true);
    assert_eq!(video["canSubscribe"], true);
}

async fn serve(a: &TestApp) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = a.booted.router.clone();
    (
        addr,
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() }),
    )
}

/// A sync socket (`spa_api_tests` has the full harness; this is the part these tests need).
struct Sync {
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    pending: std::collections::VecDeque<api::SyncEvent>,
}

impl Sync {
    async fn connect(addr: SocketAddr, cookie: &str, topics: &[String]) -> Self {
        let mut request = format!("ws://{addr}/api/v1/sync")
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        headers.insert("cookie", cookie.parse().unwrap());
        headers.insert("host", "campfire.test".parse().unwrap());
        headers.insert("origin", "http://campfire.test".parse().unwrap());
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let hello = json!({"t": "hello", "v": 1, "resume": null, "topics": topics});
        socket
            .send(WsMessage::Text(hello.to_string().into()))
            .await
            .unwrap();
        let mut sync = Self {
            socket,
            pending: Default::default(),
        };
        assert!(matches!(
            sync.next().await,
            api::ServerFrame::Welcome { resumed: false, .. }
        ));
        sync
    }

    async fn next(&mut self) -> api::ServerFrame {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(10), self.socket.next())
                .await
                .unwrap_or_else(|_| panic!("no sync frame in time; unclaimed {:#?}", self.pending));
            match message {
                Some(Ok(WsMessage::Text(text))) => {
                    return serde_json::from_str(&text)
                        .unwrap_or_else(|error| panic!("{error}: {text}"));
                }
                Some(Ok(_)) => continue,
                other => panic!("the sync socket closed: {other:?}"),
            }
        }
    }

    /// Drops the events received but not claimed: what comes after is newer.
    fn forget(&mut self) {
        self.pending.clear();
    }

    /// The first event `wanted` picks out, in order; the others stay for later calls.
    async fn until<T>(&mut self, wanted: impl Fn(&api::SyncEvent) -> Option<T>) -> T {
        let mut looked = 0;
        loop {
            for index in looked..self.pending.len() {
                if let Some(found) = wanted(&self.pending[index]) {
                    self.pending.remove(index);
                    return found;
                }
            }
            looked = self.pending.len();
            match self.next().await {
                api::ServerFrame::Batch { events } => self.pending.extend(events),
                api::ServerFrame::Ping => {}
                other => panic!("expected a batch, got {other:?}"),
            }
        }
    }
}

fn presence_of(room_id: i64) -> impl Fn(&api::SyncEvent) -> Option<api::HuddlePresence> {
    move |event| match &event.payload {
        api::SyncPayload::HuddlePresence(presence) if presence.room_id == room_id => {
            Some(presence.clone())
        }
        _ => None,
    }
}

fn stage_of(room_id: i64) -> impl Fn(&api::SyncEvent) -> Option<api::StageState> {
    move |event| match &event.payload {
        api::SyncPayload::StageUpdated(stage) if stage.room_id == room_id => Some(stage.clone()),
        _ => None,
    }
}

#[tokio::test]
async fn the_huddle_endpoints_keep_the_classic_gates() {
    let Some(unconfigured) =
        TestApp::boot_seed_with_env("default", seed_clock(), &[("SPA_ENABLED", "1")]).await
    else {
        return;
    };
    let mut b = unconfigured.sign_in(DAVID).await;
    for reply in [
        b.send(get("/api/v1/huddles")).await,
        b.send(get(&format!("/api/v1/rooms/{HQ}/huddle"))).await,
        b.write(empty(Method::POST, &format!("/api/v1/rooms/{HQ}/huddle")))
            .await,
    ] {
        assert_eq!(
            denial(&reply),
            denied(
                StatusCode::SERVICE_UNAVAILABLE,
                "Unavailable",
                "Huddles are not configured"
            )
        );
        assert_eq!(reply.header("cache-control"), Some("no-store"));
    }
    drop(b);
    drop(unconfigured);

    let Some(a) = app(true).await else { return };
    let mut anonymous = a.anonymous();
    for path in [
        "/api/v1/huddles".to_string(),
        format!("/api/v1/rooms/{HQ}/huddle"),
    ] {
        let reply = anonymous.send(get(&path)).await;
        assert_eq!(
            (reply.status, denial(&reply).1),
            (StatusCode::UNAUTHORIZED, "Unauthorized".into()),
            "{path}"
        );
        let reply = anonymous
            .send(get(&format!("{path}?bot_key={BENDER_KEY}")))
            .await;
        assert_eq!(
            denial(&reply),
            denied(
                StatusCode::FORBIDDEN,
                "Forbidden",
                "Bots cannot join huddles"
            ),
            "{path}"
        );
    }

    let mut kevin = a.sign_in(KEVIN).await;
    for reply in [
        kevin
            .send(get(&format!("/api/v1/rooms/{ALL_PETS}/huddle")))
            .await,
        kevin
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{ALL_PETS}/huddle"),
            ))
            .await,
        kevin
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{ALL_PETS}/huddle/leave"),
            ))
            .await,
    ] {
        assert_eq!(
            denial(&reply),
            denied(
                StatusCode::NOT_FOUND,
                "NotFound",
                "Room not found or inaccessible"
            )
        );
    }
    let forged = kevin
        .send(empty(Method::POST, &format!("/api/v1/rooms/{HQ}/huddle")))
        .await;
    assert_eq!(denial(&forged).1, "InvalidAuthenticityToken");
    let grants = a
        .db()
        .read(|conn| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM huddle_grants", [], |row| {
                    row.get::<_, i64>(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(grants, 0, "no denied request issued a grant");
}

#[tokio::test]
async fn joining_answers_credentials_and_presence_and_notices_follow() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut kevin_sync = Sync::connect(addr, &kevin.cookie_header(), &[]).await;

    // Kevin is in HQ's call first: join notices go to the people in the call.
    let kevins = join(&mut kevin, HQ).await;
    seen(&a, kevins.grant_id).await;
    let presence = kevin_sync
        .until(|event| presence_of(HQ)(event).filter(|p| !p.participants.is_empty()))
        .await;
    assert_eq!(
        presence
            .participants
            .iter()
            .map(|p| p.user_id)
            .collect::<Vec<_>>(),
        vec![KEVIN]
    );

    let credentials = join(&mut david, HQ).await;
    assert_eq!(credentials.url, "wss://public.example.test");
    assert_eq!(
        (credentials.room_id, credentials.room_name.as_str()),
        (HQ, "HQ")
    );
    assert!(credentials.can_publish);
    assert_eq!(credentials.token.split('.').count(), 3);
    let grant = a
        .db()
        .read(move |conn| Ok(HuddleGrant::find_by_id(conn, credentials.grant_id)?.unwrap()))
        .await
        .unwrap();
    assert_eq!(grant.identity, credentials.identity);
    assert_eq!(grant.user_id, DAVID);

    // Issued but not connected yet: David isn't in the call.
    let list: api::HuddlePresenceList = parse(&david.send(get("/api/v1/huddles")).await);
    assert_eq!(list.rooms, vec![presence]);

    seen(&a, grant.id).await;
    let presence = kevin_sync
        .until(|event| presence_of(HQ)(event).filter(|p| p.participants.len() == 2))
        .await;
    // By name: David, then Kevin.
    assert_eq!(presence.participants[0].user_id, DAVID);
    assert_eq!(
        presence.participants[0].identities,
        vec![grant.identity.clone()]
    );
    assert_eq!(
        presence.participants[1].identities,
        vec![kevins.identity.clone()]
    );
    assert!(!presence.live);
    let notice = kevin_sync
        .until(|event| match &event.payload {
            api::SyncPayload::HuddleNotice(notice) => Some(notice.clone()),
            _ => None,
        })
        .await;
    match notice {
        api::HuddleNotice::Joined {
            room_id,
            user_id,
            in_call,
            rejoin,
            ..
        } => assert_eq!(
            (room_id, user_id, in_call, rejoin),
            (HQ, DAVID, true, false)
        ),
        other => panic!("expected a join notice, got {other:?}"),
    }

    kevin_sync.forget();
    let list: api::HuddlePresenceList = parse(&david.send(get("/api/v1/huddles")).await);
    assert_eq!(list.rooms, vec![presence.clone()]);
    assert_eq!(
        list.users.iter().map(|user| user.id).collect::<Vec<_>>(),
        vec![DAVID, KEVIN]
    );
    let detail: api::HuddleDetail =
        parse(&david.send(get(&format!("/api/v1/rooms/{HQ}/huddle"))).await);
    assert_eq!(
        (detail.room_name.as_str(), &detail.presence),
        ("HQ", &presence)
    );
    assert_eq!(detail.users.len(), 2);

    let left = david
        .write(empty(
            Method::POST,
            &format!("/api/v1/rooms/{HQ}/huddle/leave"),
        ))
        .await;
    assert_eq!(left.status, StatusCode::NO_CONTENT, "{}", left.text());
    let presence = kevin_sync
        .until(|event| presence_of(HQ)(event).filter(|p| p.participants.len() == 1))
        .await;
    assert_eq!(presence.participants[0].user_id, KEVIN);
    let notice = kevin_sync
        .until(|event| match &event.payload {
            api::SyncPayload::HuddleNotice(notice) => Some(notice.clone()),
            _ => None,
        })
        .await;
    assert!(
        matches!(
            notice,
            api::HuddleNotice::Left {
                room_id: HQ,
                user_id: DAVID,
                ..
            }
        ),
        "{notice:?}"
    );
    server.abort();
}

#[tokio::test]
async fn a_direct_call_rings_the_other_person() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let direct = a
        .db()
        .write(|tx| Room::find_or_create_direct_for(tx, &[DAVID, KEVIN], DAVID))
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let kevin = a.sign_in(KEVIN).await;
    let mut kevin_sync = Sync::connect(addr, &kevin.cookie_header(), &[]).await;
    let credentials = join(&mut david, direct.id).await;
    assert_eq!(credentials.room_name, "Kevin");
    let ring = kevin_sync
        .until(|event| match &event.payload {
            api::SyncPayload::HuddleRing(ring) => Some(ring.clone()),
            _ => None,
        })
        .await;
    assert_eq!(
        (
            ring.room_id,
            ring.event,
            ring.state,
            ring.caller_name.as_str()
        ),
        (
            direct.id,
            api::HuddleRingEvent::Started,
            api::HuddleRingState::Unread,
            "David"
        )
    );
    server.abort();
}

#[tokio::test]
async fn moderation_follows_call_moderation() {
    let Some(a) = app(true).await else { return };
    let room = voice(&a).await;
    let room_id = room.id;
    let (david_member, jason_member) = a
        .db()
        .read(move |c| {
            let id =
                |user| Membership::find_by_room_and_user(c, room_id, user).map(|m| m.unwrap().id);
            Ok((id(DAVID)?, id(JASON)?))
        })
        .await
        .unwrap();
    a.db()
        .write(|tx| {
            tx.conn()
                .execute_cached("UPDATE users SET role=0 WHERE id=?", [JASON])?;
            Ok(())
        })
        .await
        .unwrap();
    let path = format!("/api/v1/rooms/{}/huddle/moderation", room.id);
    let mut jason = a.sign_in(JASON).await;
    let reply = jason
        .write(send_json(
            Method::POST,
            &path,
            &json!({"membershipId": david_member, "action": "mute"}),
        ))
        .await;
    assert_eq!(
        denial(&reply),
        denied(
            StatusCode::FORBIDDEN,
            "Forbidden",
            "Only administrators and stage hosts can moderate calls"
        )
    );
    let mut david = a.sign_in(DAVID).await;
    let reply = david
        .write(send_json(
            Method::POST,
            &path,
            &json!({"membershipId": david_member, "action": "mute"}),
        ))
        .await;
    assert_eq!(
        denial(&reply),
        denied(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Validation",
            "You cannot moderate your own call session"
        )
    );
    let reply = david
        .write(send_json(
            Method::POST,
            &path,
            &json!({"membershipId": 1, "action": "mute"}),
        ))
        .await;
    assert_eq!(denial(&reply).1, "NotFound");
    let reply = david
        .write(send_json(
            Method::POST,
            &path,
            &json!({"membershipId": jason_member, "action": "ban"}),
        ))
        .await;
    assert_eq!(denial(&reply).1, "Validation");

    let reply = david
        .write(send_json(
            Method::POST,
            &path,
            &json!({"membershipId": jason_member, "action": "mute"}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    let muted = a
        .db()
        .read(move |c| Ok(Membership::find(c, jason_member)?.server_muted_at.is_some()))
        .await
        .unwrap();
    assert!(muted);
    // The muted member's next token can't publish.
    let credentials = join(&mut jason, room.id).await;
    assert!(!credentials.can_publish);
    // HQ isn't a call room: moderation there is a 404, as in the classic app.
    let reply = david
        .write(send_json(
            Method::POST,
            &format!("/api/v1/rooms/{HQ}/huddle/moderation"),
            &json!({"membershipId": jason_member, "action": "unmute"}),
        ))
        .await;
    assert_eq!(denial(&reply).1, "NotFound");
    // Nor is a direct message, though it has calls: moderation is for voice rooms and stages.
    let direct = a
        .db()
        .write(|tx| Room::find_or_create_direct_for(tx, &[DAVID, JASON], DAVID))
        .await
        .unwrap();
    let direct_jason = a
        .db()
        .read(move |c| {
            Ok(Membership::find_by_room_and_user(c, direct.id, JASON)?
                .unwrap()
                .id)
        })
        .await
        .unwrap();
    let reply = david
        .write(send_json(
            Method::POST,
            &format!("/api/v1/rooms/{}/huddle/moderation", direct.id),
            &json!({"membershipId": direct_jason, "action": "mute"}),
        ))
        .await;
    assert_eq!(
        denial(&reply),
        denied(StatusCode::NOT_FOUND, "NotFound", "Not found")
    );
}

#[tokio::test]
async fn the_livekit_token_is_the_classic_grant() {
    let Some(a) = app(true).await else { return };
    let (room, _, _, speaker) = stage(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let mut kevin = a.sign_in(KEVIN).await;
    // A stage: the host and a speaker publish, a listener only listens.
    assert_grant(&join(&mut david, room.id).await, room.id, true);
    assert_grant(&join(&mut jason, room.id).await, room.id, false);
    let kevins = join(&mut kevin, room.id).await;
    assert_grant(&kevins, room.id, true);
    // A server mute takes publishing away from the next token.
    seen(&a, kevins.grant_id).await;
    let reply = david
        .write(send_json(
            Method::POST,
            &format!("/api/v1/rooms/{}/huddle/moderation", room.id),
            &json!({"membershipId": speaker, "action": "mute"}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    assert_grant(&join(&mut kevin, room.id).await, room.id, false);
    // A voice room: everyone publishes.
    let lounge = voice(&a).await;
    assert_grant(&join(&mut jason, lounge.id).await, lounge.id, true);
}

#[tokio::test]
async fn a_stage_says_nothing_to_people_outside_it() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    // A stage without Kevin, and a voice room with him (the sentinel).
    let (room, jason_member) = a
        .db()
        .write(|tx| {
            let room =
                Room::create_for(tx, RoomType::Stage, Some("Stage"), DAVID, &[DAVID, JASON])?;
            let jason = Membership::find_by_room_and_user(tx.conn(), room.id, JASON)?
                .unwrap()
                .id;
            Ok((room, jason))
        })
        .await
        .unwrap();
    let room_id = room.id;
    let lounge = voice(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut kevin_sync =
        Sync::connect(addr, &kevin.cookie_header(), &[format!("room:{room_id}")]).await;

    // Roster, hand and call changes on the stage.
    let reply = jason
        .write(empty(
            Method::POST,
            &format!("/api/v1/rooms/{room_id}/stage/hand"),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let davids = join(&mut david, room_id).await;
    seen(&a, davids.grant_id).await;
    let reply = david
        .write(send_json(
            Method::PATCH,
            &format!("/api/v1/rooms/{room_id}/stage/members/{jason_member}"),
            &json!({"role": "speaker"}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Then something Kevin does hear: everything before it has been delivered.
    let jasons = join(&mut jason, lounge.id).await;
    seen(&a, jasons.grant_id).await;
    kevin_sync.until(presence_of(lounge.id)).await;
    let leaked: Vec<_> = kevin_sync
        .pending
        .iter()
        .filter(|event| match &event.payload {
            api::SyncPayload::StageUpdated(stage) => stage.room_id == room_id,
            api::SyncPayload::HuddlePresence(presence) => presence.room_id == room_id,
            api::SyncPayload::HuddleNotice(_) | api::SyncPayload::HuddleRing(_) => true,
            _ => false,
        })
        .collect();
    assert!(leaked.is_empty(), "{leaked:#?}");

    // Every stage and moderation write is a 404 to him, as is reading it.
    let base = format!("/api/v1/rooms/{room_id}/stage");
    for reply in [
        kevin.send(get(&base)).await,
        kevin
            .write(empty(Method::POST, &format!("{base}/hand")))
            .await,
        kevin
            .write(empty(
                Method::DELETE,
                &format!("{base}/hand?membershipId={jason_member}"),
            ))
            .await,
        kevin
            .write(send_json(
                Method::PATCH,
                &format!("{base}/members/{jason_member}"),
                &json!({"role": "host"}),
            ))
            .await,
        kevin
            .write(send_json(
                Method::POST,
                &format!("{base}/stream"),
                &json!({"quality": "720p15"}),
            ))
            .await,
        kevin
            .write(empty(Method::DELETE, &format!("{base}/stream?streamId=1")))
            .await,
        kevin
            .write(send_json(
                Method::POST,
                &format!("/api/v1/rooms/{room_id}/huddle/moderation"),
                &json!({"membershipId": jason_member, "action": "disconnect"}),
            ))
            .await,
        kevin
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{room_id}/huddle"),
            ))
            .await,
    ] {
        // The message varies by controller ("Not found" or "Room not found or inaccessible");
        // what matters is the 404, which says nothing about the stage.
        let (status, tag, _) = denial(&reply);
        assert_eq!(
            (status, tag.as_str()),
            (StatusCode::NOT_FOUND, "NotFound"),
            "{}",
            reply.text()
        );
    }
    server.abort();
}

#[tokio::test]
async fn the_stage_answers_its_state_and_follows_roles_hands_and_streams() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let (room, host, listener, speaker) = stage(&a).await;
    let room_id = room.id;
    let base = format!("/api/v1/rooms/{room_id}/stage");
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut jason_sync =
        Sync::connect(addr, &jason.cookie_header(), &[format!("room:{room_id}")]).await;

    let detail: api::StageDetail = parse(&jason.send(get(&base)).await);
    let roles: Vec<_> = detail
        .stage
        .members
        .iter()
        .map(|member| (member.membership_id, member.role))
        .collect();
    assert_eq!(
        roles,
        vec![
            (host, api::StageRole::Host),
            (listener, api::StageRole::Listener),
            (speaker, api::StageRole::Speaker)
        ]
    );
    assert!(detail.stage.live.is_none());
    assert_eq!(detail.users.len(), 3);
    // HQ isn't a stage.
    assert_eq!(
        denial(&david.send(get(&format!("/api/v1/rooms/{HQ}/stage"))).await).1,
        "NotFound"
    );

    // Hands: listeners only; a host lowers anyone's.
    let reply = kevin
        .write(empty(Method::POST, &format!("{base}/hand")))
        .await;
    assert_eq!(
        denial(&reply),
        denied(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Validation",
            "Only listeners can raise a hand"
        )
    );
    let raised: api::StageState = parse(
        &jason
            .write(empty(Method::POST, &format!("{base}/hand")))
            .await,
    );
    let hand = |stage: &api::StageState| {
        stage
            .members
            .iter()
            .find(|member| member.membership_id == listener)
            .and_then(|member| member.hand_raised_at.clone())
    };
    assert!(hand(&raised).is_some());
    let event = jason_sync.until(stage_of(room_id)).await;
    assert!(hand(&event).is_some());
    let reply = kevin
        .write(empty(
            Method::DELETE,
            &format!("{base}/hand?membershipId={listener}"),
        ))
        .await;
    assert_eq!(
        denial(&reply),
        denied(
            StatusCode::FORBIDDEN,
            "Forbidden",
            "Only hosts can lower another member's hand"
        )
    );
    let lowered: api::StageState = parse(
        &david
            .write(empty(
                Method::DELETE,
                &format!("{base}/hand?membershipId={listener}"),
            ))
            .await,
    );
    assert!(hand(&lowered).is_none());

    // Roles: hosts and administrators; the last host stays.
    let reply = kevin
        .write(send_json(
            Method::PATCH,
            &format!("{base}/members/{listener}"),
            &json!({"role": "speaker"}),
        ))
        .await;
    assert_eq!(denial(&reply).0, StatusCode::FORBIDDEN);
    let reply = david
        .write(send_json(
            Method::PATCH,
            &format!("{base}/members/{host}"),
            &json!({"role": "listener"}),
        ))
        .await;
    assert_eq!(
        (denial(&reply).0, denial(&reply).1),
        (StatusCode::UNPROCESSABLE_ENTITY, "Validation".into()),
        "{}",
        reply.text()
    );
    let promoted: api::StageState = parse(
        &david
            .write(send_json(
                Method::PATCH,
                &format!("{base}/members/{listener}"),
                &json!({"role": "speaker"}),
            ))
            .await,
    );
    assert!(
        promoted
            .members
            .iter()
            .any(|m| m.membership_id == listener && m.role == api::StageRole::Speaker)
    );
    let role = jason_sync
        .until(|event| match &event.payload {
            api::SyncPayload::HuddleRole(role) if role.room_id == room_id => Some(*role),
            _ => None,
        })
        .await;
    assert_eq!(
        (role.stage_role, role.server_muted),
        (Some(api::StageRole::Speaker), false)
    );

    // Going live: in the call first; one stream at a time; the host stops someone else's.
    let reply = kevin
        .write(send_json(
            Method::POST,
            &format!("{base}/stream"),
            &json!({"quality": "1080p15"}),
        ))
        .await;
    assert_eq!(
        denial(&reply),
        denied(
            StatusCode::FORBIDDEN,
            "Forbidden",
            "Join the stage before going live"
        )
    );
    let credentials = join(&mut kevin, room_id).await;
    assert!(credentials.can_publish);
    seen(&a, credentials.grant_id).await;
    let reply = kevin
        .write(send_json(
            Method::POST,
            &format!("{base}/stream"),
            &json!({"quality": "1080p15"}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let live: api::StageStream = parse(&reply);
    assert_eq!(
        (live.membership_id, live.quality, live.identity.as_deref()),
        (
            speaker,
            api::StreamQuality::P1080Fps15,
            Some(credentials.identity.as_str())
        )
    );
    let event = jason_sync
        .until(|event| stage_of(room_id)(event).filter(|stage| stage.live.is_some()))
        .await;
    assert_eq!(event.live.as_ref().map(|live| live.id), Some(live.id));
    jason_sync.forget();
    let jason_credentials = join(&mut jason, room_id).await;
    seen(&a, jason_credentials.grant_id).await;
    let reply = jason
        .write(send_json(
            Method::POST,
            &format!("{base}/stream"),
            &json!({"quality": "720p15"}),
        ))
        .await;
    assert_eq!(
        denial(&reply),
        denied(StatusCode::CONFLICT, "Conflict", "Kevin is already live")
    );
    let reply = jason
        .write(empty(
            Method::DELETE,
            &format!("{base}/stream?streamId={}", live.id),
        ))
        .await;
    assert_eq!(
        denial(&reply),
        denied(
            StatusCode::FORBIDDEN,
            "Forbidden",
            "Only the presenter or a host can stop the stream"
        )
    );
    // A stale stop leaves the live stream alone.
    let stale = david
        .write(empty(
            Method::DELETE,
            &format!("{base}/stream?streamId={}", live.id + 1000),
        ))
        .await;
    assert_eq!(stale.status, StatusCode::NO_CONTENT);
    let detail: api::StageDetail = parse(&david.send(get(&base)).await);
    assert_eq!(detail.stage.live.map(|live| live.id), Some(live.id));
    let kevin_sync = Sync::connect(addr, &kevin.cookie_header(), &[]).await;
    let stopped = david
        .write(empty(
            Method::DELETE,
            &format!("{base}/stream?streamId={}", live.id),
        ))
        .await;
    assert_eq!(stopped.status, StatusCode::NO_CONTENT, "{}", stopped.text());
    let mut kevin_sync = kevin_sync;
    let stopped = kevin_sync
        .until(|event| match &event.payload {
            api::SyncPayload::StageStreamStopped(stopped) => Some(stopped.room_id),
            _ => None,
        })
        .await;
    assert_eq!(stopped, room_id);
    jason_sync
        .until(|event| stage_of(room_id)(event).filter(|stage| stage.live.is_none()))
        .await;
    server.abort();
}

#[tokio::test]
async fn a_stage_goes_live_at_1080p60_and_every_viewer_reads_it_back() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let (room, _, _, speaker) = stage(&a).await;
    let room_id = room.id;
    let base = format!("/api/v1/rooms/{room_id}/stage");
    let mut jason = a.sign_in(JASON).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut jason_sync =
        Sync::connect(addr, &jason.cookie_header(), &[format!("room:{room_id}")]).await;
    let credentials = join(&mut kevin, room_id).await;
    seen(&a, credentials.grant_id).await;

    let reply = kevin
        .write(send_json(
            Method::POST,
            &format!("{base}/stream"),
            &json!({"quality": "1080p60"}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let body: Value = parse(&reply);
    assert_eq!(body["quality"], "1080p60");
    let live: api::StageStream = parse(&reply);
    assert_eq!(
        (live.membership_id, live.quality),
        (speaker, api::StreamQuality::P1080Fps60)
    );
    // Stored as the same quality string as the classic three: no migration.
    let stored = a
        .db()
        .read(move |conn| campfire_db::models::stream::Stream::live_for_room(conn, room_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.quality, "1080p60");

    let event = jason_sync
        .until(|event| stage_of(room_id)(event).filter(|stage| stage.live.is_some()))
        .await;
    assert_eq!(
        event.live.map(|live| live.quality),
        Some(api::StreamQuality::P1080Fps60)
    );
    let detail: api::StageDetail = parse(&jason.send(get(&base)).await);
    assert_eq!(
        detail.stage.live.map(|live| (live.id, live.quality)),
        Some((live.id, api::StreamQuality::P1080Fps60))
    );
    server.abort();
}

fn soundboard_played(event: &api::SyncEvent) -> Option<api::HuddleSoundboardPlayed> {
    match &event.payload {
        api::SyncPayload::HuddleSoundboard(played) => Some(played.clone()),
        _ => None,
    }
}

#[tokio::test]
async fn a_soundboard_play_reaches_everyone_in_the_call_once_a_second() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    // Frozen, so both plays of the rate-limited pair land in the same second.
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let (addr, server) = serve(&a).await;
    let room = voice(&a).await;
    let sound = a
        .db()
        .write(|tx| {
            tx.conn().execute(
                "INSERT INTO soundboard_sounds(name,name_key,volume,uploader_id,created_at,updated_at) VALUES('Airhorn','airhorn',1.0,?,?,?)",
                rusqlite::params![DAVID, tx.now(), tx.now()],
            )?;
            Ok(tx.conn().last_insert_rowid())
        })
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut jason = a.sign_in(JASON).await;
    let mut david_sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    let mut kevin_sync = Sync::connect(addr, &kevin.cookie_header(), &[]).await;
    let mut jason_sync = Sync::connect(addr, &jason.cookie_header(), &[]).await;
    let (davids, kevins) = (
        join(&mut david, room.id).await,
        join(&mut kevin, room.id).await,
    );
    seen(&a, kevins.grant_id).await;
    seen(&a, davids.grant_id).await;
    // Jason holds a grant but never connected: he isn't in the call.
    let jasons = join(&mut jason, room.id).await;

    let path = format!("/api/v1/rooms/{}/huddle/soundboard", room.id);
    let play = |identity: &str, sound_id: i64| {
        send_json(
            Method::POST,
            &path,
            &json!({"identity": identity, "soundId": sound_id}),
        )
    };
    let played = david.write(play(&davids.identity, sound)).await;
    assert_eq!(played.status, StatusCode::NO_CONTENT, "{}", played.text());
    let expected = api::HuddleSoundboardPlayed {
        room_id: room.id,
        sound_id: sound,
        user_id: DAVID,
        identity: davids.identity.clone(),
        played_at: "2026-03-02T16:00:00.000Z".into(),
    };
    assert_eq!(david_sync.until(soundboard_played).await, expected);
    assert_eq!(kevin_sync.until(soundboard_played).await, expected);

    let again = david.write(play(&davids.identity, sound)).await;
    assert_eq!(
        denial(&again),
        denied(
            StatusCode::TOO_MANY_REQUESTS,
            "RateLimited",
            "Slow down and try again"
        )
    );
    assert_eq!(again.json()["error"]["retryAfter"], 1);

    // A refused play doesn't spend the second's play.
    let unknown = kevin.write(play(&kevins.identity, sound + 1)).await;
    assert_eq!(unknown.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        unknown.json()["error"]["fields"],
        json!({"soundId": ["isn't in the soundboard"]})
    );
    let played = kevin.write(play(&kevins.identity, sound)).await;
    assert_eq!(played.status, StatusCode::NO_CONTENT, "{}", played.text());
    assert_eq!(kevin_sync.until(soundboard_played).await.user_id, KEVIN);

    for reply in [
        kevin.write(play(&davids.identity, sound)).await,
        jason.write(play(&jasons.identity, sound)).await,
    ] {
        assert_eq!(
            denial(&reply),
            denied(
                StatusCode::FORBIDDEN,
                "Forbidden",
                "Join the call to play sounds"
            )
        );
    }
    a.db()
        .write(move |tx| {
            tx.conn().execute_cached(
                "UPDATE huddle_grants SET server_muted=1 WHERE id=?",
                [kevins.grant_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    clock.advance(jiff::SignedDuration::from_secs(1));
    let muted = kevin.write(play(&kevins.identity, sound)).await;
    assert_eq!(
        denial(&muted),
        denied(
            StatusCode::FORBIDDEN,
            "Forbidden",
            "You can't play sounds while you can't speak"
        )
    );
    let next_second = david.write(play(&davids.identity, sound)).await;
    assert_eq!(next_second.status, StatusCode::NO_CONTENT);
    let anonymous = a.anonymous().write(play(&davids.identity, sound)).await;
    assert_eq!(
        (anonymous.status, denial(&anonymous).1),
        (StatusCode::UNAUTHORIZED, "Unauthorized".into())
    );

    // Jason hears the presence change after the plays, and none of the plays.
    let left = kevin
        .write(empty(
            Method::POST,
            &format!("/api/v1/rooms/{}/huddle/leave", room.id),
        ))
        .await;
    assert_eq!(left.status, StatusCode::NO_CONTENT);
    jason_sync
        .until(|event| {
            presence_of(room.id)(event)
                .filter(|p| p.participants.iter().map(|p| p.user_id).collect::<Vec<_>>() == [DAVID])
        })
        .await;
    assert!(
        !jason_sync
            .pending
            .iter()
            .any(|event| soundboard_played(event).is_some()),
        "{:#?}",
        jason_sync.pending
    );
    server.abort();
}

#[tokio::test]
async fn voice_user_limit_gateway_refuses_a_delayed_token_after_another_member_takes_the_slot() {
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(
        crate::controllers::presenters::test_support::SEED_NOW
            .parse()
            .unwrap(),
    ));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[])
        .await
        .expect("frozen seeds required");
    let room = voice(&a).await;
    a.db()
        .write(move |tx| {
            tx.conn()
                .execute_cached("UPDATE users SET role=0 WHERE id=?", [JASON])?;
            Room::find(tx.conn(), room.id)?.update_voice_user_limit(tx, Some(1))
        })
        .await
        .unwrap();
    let mut kevin = a.sign_in(KEVIN).await;
    let mut jason = a.sign_in(JASON).await;
    let delayed = join(&mut kevin, room.id).await;
    clock.advance(jiff::SignedDuration::from_secs(21));
    let joined = join(&mut jason, room.id).await;
    let authorize = |token: &str| {
        empty(Method::POST, "/internal/huddle/authorize")
            .header("x-huddle-gateway-secret", "ws13-fixture-gateway-secret")
            .header("authorization", &format!("Bearer {token}"))
    };
    assert_eq!(
        jason.send(authorize(&joined.token)).await.status,
        StatusCode::OK
    );
    let refused = kevin.send(authorize(&delayed.token)).await;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert_eq!(
        refused.json(),
        json!({"error":"HuddleRoomFull", "message":"This voice room is full"})
    );
    let heartbeat = kevin
        .send(
            get(&format!("/internal/huddle/grants/{}", delayed.grant_id))
                .header("x-huddle-gateway-secret", "ws13-fixture-gateway-secret"),
        )
        .await;
    assert_eq!(heartbeat.status, StatusCode::CONFLICT);
    // A read-only grace-period check must not acquire a slot or record presence.
    let check = kevin
        .send(
            get(&format!(
                "/internal/huddle/grants/{}?record_seen=0",
                delayed.grant_id
            ))
            .header("x-huddle-gateway-secret", "ws13-fixture-gateway-secret"),
        )
        .await;
    assert_eq!(check.status, StatusCode::OK);
    let path = format!("/api/v1/rooms/{}/huddle", room.id);
    let fresh = kevin.write(empty(Method::POST, &path)).await;
    assert_eq!(
        denial(&fresh),
        denied(
            StatusCode::CONFLICT,
            "HuddleRoomFull",
            "This voice room is full"
        )
    );
    let detail: api::HuddleDetail = parse(&jason.send(get(&path)).await);
    assert_eq!(
        detail
            .presence
            .participants
            .iter()
            .map(|user| user.user_id)
            .collect::<Vec<_>>(),
        [JASON]
    );
    let unchanged = a
        .db()
        .read(move |conn| HuddleGrant::find_by_id(conn, delayed.grant_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.last_seen_at, None);
    assert!(!unchanged.revoked());
}

#[tokio::test]
async fn voice_user_limit_gateway_reacquires_free_slots_and_preserves_reconnects_and_admins() {
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(
        crate::controllers::presenters::test_support::SEED_NOW
            .parse()
            .unwrap(),
    ));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[])
        .await
        .expect("frozen seeds required");
    let room = voice(&a).await;
    a.db()
        .write(move |tx| Room::find(tx.conn(), room.id)?.update_voice_user_limit(tx, Some(1)))
        .await
        .unwrap();
    let mut kevin = a.sign_in(KEVIN).await;
    let mut david = a.sign_in(DAVID).await;
    let member = join(&mut kevin, room.id).await;
    let authorize = |token: &str| {
        empty(Method::POST, "/internal/huddle/authorize")
            .header("x-huddle-gateway-secret", "ws13-fixture-gateway-secret")
            .header("authorization", &format!("Bearer {token}"))
    };
    clock.advance(jiff::SignedDuration::from_secs(21));
    assert_eq!(
        kevin.send(authorize(&member.token)).await.status,
        StatusCode::OK
    );
    clock.advance(jiff::SignedDuration::from_secs(11));
    assert_eq!(
        kevin.send(authorize(&member.token)).await.status,
        StatusCode::OK
    );
    let mut device = a.sign_in(KEVIN).await;
    let second = join(&mut device, room.id).await;
    assert_ne!(second.grant_id, member.grant_id);
    assert_eq!(
        device.send(authorize(&second.token)).await.status,
        StatusCode::OK
    );
    let admin = join(&mut david, room.id).await;
    clock.advance(jiff::SignedDuration::from_secs(21));
    assert_eq!(
        kevin.send(authorize(&member.token)).await.status,
        StatusCode::OK
    );
    assert_eq!(
        david.send(authorize(&admin.token)).await.status,
        StatusCode::OK
    );
    let detail: api::HuddleDetail = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/huddle", room.id)))
            .await,
    );
    assert_eq!(
        detail
            .presence
            .participants
            .iter()
            .map(|user| user.user_id)
            .collect::<Vec<_>>(),
        [DAVID, KEVIN]
    );
}

#[tokio::test]
async fn voice_user_limit_refuses_full_joins_with_a_typed_conflict_and_allows_rejoin_and_admin() {
    let a = app(true).await.expect("frozen seeds required");
    let room = voice(&a).await;
    a.db()
        .write(move |tx| {
            tx.conn()
                .execute_cached("UPDATE users SET role=0 WHERE id=?", [JASON])?;
            Room::find(tx.conn(), room.id)?.update_voice_user_limit(tx, Some(1))
        })
        .await
        .unwrap();
    let mut kevin = a.sign_in(KEVIN).await;
    let mut jason = a.sign_in(JASON).await;
    let mut david = a.sign_in(DAVID).await;
    let path = format!("/api/v1/rooms/{}/huddle", room.id);
    let first = join(&mut kevin, room.id).await;
    // The grant holds the last slot even before the gateway's first sighting.
    let refused = jason.write(empty(Method::POST, &path)).await;
    assert_eq!(
        denial(&refused),
        (
            StatusCode::CONFLICT,
            "HuddleRoomFull".into(),
            "This voice room is full".into()
        )
    );
    seen(&a, first.grant_id).await;
    assert_eq!(join(&mut kevin, room.id).await.grant_id, first.grant_id);
    let mut device = a.sign_in(KEVIN).await;
    assert_ne!(join(&mut device, room.id).await.grant_id, first.grant_id);
    let admin = join(&mut david, room.id).await;
    seen(&a, admin.grant_id).await;
    let detail: api::HuddleDetail = parse(&kevin.send(get(&path)).await);
    assert_eq!(detail.presence.participants.len(), 2);
    let room_detail = kevin
        .send(get(&format!("/api/v1/rooms/{}", room.id)))
        .await
        .json();
    assert_eq!(room_detail["room"]["voiceUserLimit"], json!(1));
    let cleared = david
        .write(send_json(
            Method::PATCH,
            &format!("/api/v1/rooms/{}", room.id),
            &json!({"type":"voice","userIds":[DAVID,JASON,KEVIN],"voiceUserLimit":null}),
        ))
        .await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.text());
    join(&mut jason, room.id).await;
}

#[tokio::test]
async fn afk_workspace_policy_is_admin_only_and_validated() {
    let a = app(true).await.expect("frozen seeds required");
    let destination = voice(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let path = "/api/v1/admin/workspace";
    let policy = json!({"afkPolicy": {"roomId": destination.id, "timeoutMinutes": 1}});
    assert_eq!(
        kevin
            .write(send_json(Method::PATCH, path, &policy))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    for policy in [
        json!({"roomId": destination.id, "timeoutMinutes": 2}),
        json!({"roomId": -1, "timeoutMinutes": 5}),
        json!({"roomId": HQ, "timeoutMinutes": 5}),
    ] {
        let reply = david
            .write(send_json(
                Method::PATCH,
                path,
                &json!({"afkPolicy": policy}),
            ))
            .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text()
        );
        assert!(reply.json()["error"]["fields"]["afkPolicy"].is_array());
    }
    let reply = david
        .write(send_json(
            Method::PATCH,
            path,
            &json!({"afkPolicy": {"roomId": destination.id}}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(
        parse::<api::Workspace>(&reply).afk_policy,
        api::AfkPolicy {
            room_id: Some(destination.id),
            timeout_minutes: 5
        }
    );
    let reply = david
        .write(send_json(
            Method::PATCH,
            path,
            &json!({"name": "Still configured"}),
        ))
        .await;
    assert_eq!(
        parse::<api::Workspace>(&reply).afk_policy.room_id,
        Some(destination.id)
    );
    let reply = david
        .write(send_json(
            Method::PATCH,
            path,
            &json!({"afkPolicy": {"roomId": null, "timeoutMinutes": 5}}),
        ))
        .await;
    assert_eq!(parse::<api::Workspace>(&reply).afk_policy.room_id, None);
}

#[tokio::test]
async fn afk_gateway_moves_the_idle_grant_and_activity_is_scoped_to_its_session() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let source = voice(&a).await;
    let destination = voice(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    a.db()
        .write(move |tx| {
            Room::find(tx.conn(), destination.id)?.update_voice_user_limit(tx, Some(1))
        })
        .await
        .unwrap();
    let occupant = join(&mut david, destination.id).await;
    seen(&a, occupant.grant_id).await;
    let reply = david
        .write(send_json(
            Method::PATCH,
            "/api/v1/admin/workspace",
            &json!({"afkPolicy": {"roomId": destination.id, "timeoutMinutes": 1}}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let refused = kevin
        .write(empty(
            Method::POST,
            &format!("/api/v1/rooms/{}/huddle", destination.id),
        ))
        .await;
    assert_eq!(
        denial(&refused),
        (
            StatusCode::CONFLICT,
            "HuddleRoomFull".into(),
            "This voice room is full".into()
        )
    );
    let grant = join(&mut kevin, source.id).await;
    let (addr, server) = serve(&a).await;
    let mut sync = Sync::connect(addr, &kevin.cookie_header(), &[]).await;
    let gateway = || {
        get(&format!("/internal/huddle/grants/{}", grant.grant_id))
            .header("x-huddle-gateway-secret", "ws13-fixture-gateway-secret")
    };
    assert_eq!(kevin.send(gateway()).await.status, StatusCode::OK);
    let activity = || {
        send_json(
            Method::POST,
            &format!("/api/v1/rooms/{}/huddle/activity", source.id),
            &json!({"identity": grant.identity}),
        )
    };
    assert_eq!(david.write(activity()).await.status, StatusCode::FORBIDDEN);
    let mut another_device = a.sign_in(KEVIN).await;
    assert_eq!(
        another_device.write(activity()).await.status,
        StatusCode::FORBIDDEN
    );
    for _ in 0..6 {
        clock.advance(jiff::SignedDuration::from_secs(10));
        seen(&a, occupant.grant_id).await;
        assert_eq!(kevin.write(activity()).await.status, StatusCode::NO_CONTENT);
        assert_eq!(kevin.send(gateway()).await.status, StatusCode::OK);
    }
    for _ in 0..5 {
        clock.advance(jiff::SignedDuration::from_secs(10));
        seen(&a, occupant.grant_id).await;
        assert_eq!(kevin.send(gateway()).await.status, StatusCode::OK);
    }
    clock.advance(jiff::SignedDuration::from_secs(10));
    seen(&a, occupant.grant_id).await;
    assert_eq!(kevin.send(gateway()).await.status, StatusCode::NOT_FOUND);
    let moved = sync
        .until(|event| match &event.payload {
            api::SyncPayload::HuddleAfkMoved(moved) => Some(moved.clone()),
            _ => None,
        })
        .await;
    assert_eq!(
        moved,
        api::HuddleAfkMoved {
            identity: grant.identity.clone(),
            source_room_id: source.id,
            room_id: destination.id,
            room_name: "Lounge".into(),
            timeout_minutes: 1,
        }
    );
    assert_eq!(kevin.write(activity()).await.status, StatusCode::FORBIDDEN);
    let joined = join(&mut kevin, destination.id).await;
    assert_eq!(joined.room_id, destination.id);
    assert_eq!(
        kevin
            .send(
                get(&format!("/internal/huddle/grants/{}", joined.grant_id))
                    .header("x-huddle-gateway-secret", "ws13-fixture-gateway-secret")
            )
            .await
            .status,
        StatusCode::OK
    );
    server.abort();
}

#[tokio::test]
async fn afk_gateway_keeps_idle_direct_calls_connected() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let source = a
        .db()
        .write(|tx| Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, KEVIN]))
        .await
        .unwrap();
    let destination = voice(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let reply = david
        .write(send_json(
            Method::PATCH,
            "/api/v1/admin/workspace",
            &json!({"afkPolicy": {"roomId": destination.id, "timeoutMinutes": 1}}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let grant = join(&mut kevin, source.id).await;
    let gateway = || {
        get(&format!("/internal/huddle/grants/{}", grant.grant_id))
            .header("x-huddle-gateway-secret", "ws13-fixture-gateway-secret")
    };
    assert_eq!(kevin.send(gateway()).await.status, StatusCode::OK);
    for _ in 0..12 {
        clock.advance(jiff::SignedDuration::from_secs(10));
        assert_eq!(kevin.send(gateway()).await.status, StatusCode::OK);
    }
    let detail: api::HuddleDetail = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/huddle", source.id)))
            .await,
    );
    assert_eq!(detail.presence.participants[0].identities, [grant.identity]);
}

#[tokio::test]
async fn early_hangup_immediately_marks_huddle_missed_and_records_dm_note() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let (addr, server) = serve(&a).await;
    let dm = a
        .db()
        .write(|tx| Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, KEVIN]))
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut kevin_sync = Sync::connect(addr, &kevin.cookie_header(), &[]).await;

    let grant = join(&mut david, dm.id).await;
    seen(&a, grant.grant_id).await;
    clock.advance(jiff::SignedDuration::from_secs(5));

    let leave = david
        .write(empty(
            Method::POST,
            &format!("/api/v1/rooms/{}/huddle/leave", dm.id),
        ))
        .await;
    assert_eq!(leave.status, StatusCode::NO_CONTENT, "{}", leave.text());

    // Immediately (only 5s elapsed, well before the 45s reconciler window), Kevin's activity
    // stream receives the transitioned `huddle_missed` item.
    let changed = kevin_sync
        .until(|event| match &event.payload {
            api::SyncPayload::ActivityItem(changed) => changed
                .item
                .as_ref()
                .filter(|item| item.event_type == api::ActivityEventType::HuddleMissed)
                .cloned(),
            _ => None,
        })
        .await;
    assert_eq!(changed.state, api::ActivityState::Unread);
    assert_eq!(changed.source.body, "You missed a huddle from David");

    // GET /api/v1/activity immediately lists the missed huddle without waiting 45s.
    let list: api::ActivityList = parse(&kevin.send(get("/api/v1/activity")).await);
    let missed = list
        .items
        .iter()
        .find(|item| item.source.room_id == Some(dm.id))
        .expect("missed huddle item in Activity");
    assert_eq!(missed.event_type, api::ActivityEventType::HuddleMissed);
    assert_eq!(missed.source.body, "You missed a huddle from David");

    // The DM timeline contains exactly one quiet system note naming who tried to huddle.
    let page: api::MessagePage = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/messages", dm.id)))
            .await,
    );
    let notes: Vec<_> = page
        .messages
        .iter()
        .filter(|message| message.system_note)
        .collect();
    assert_eq!(notes.len(), 1, "one DM system note for the missed huddle");
    assert!(
        notes[0].body_html.contains("Missed huddle from David"),
        "unexpected note body: {}",
        notes[0].body_html
    );

    // Running overdue resolution later must not duplicate the DM note.
    clock.advance(jiff::SignedDuration::from_secs(60));
    a.db()
        .write(|tx| campfire_db::models::huddle_invitations::resolve_overdue(tx, None))
        .await
        .unwrap();
    let page_after: api::MessagePage = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/messages", dm.id)))
            .await,
    );
    assert_eq!(
        page_after
            .messages
            .iter()
            .filter(|message| message.system_note)
            .count(),
        1
    );
    server.abort();
}

#[tokio::test]
async fn answered_dm_huddle_does_not_record_missed_note() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let dm = a
        .db()
        .write(|tx| Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, KEVIN]))
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;

    let david_grant = join(&mut david, dm.id).await;
    seen(&a, david_grant.grant_id).await;
    clock.advance(jiff::SignedDuration::from_secs(3));
    let kevin_grant = join(&mut kevin, dm.id).await;
    seen(&a, kevin_grant.grant_id).await;
    clock.advance(jiff::SignedDuration::from_secs(5));
    assert_eq!(
        kevin
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{}/huddle/leave", dm.id),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        david
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{}/huddle/leave", dm.id),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );

    let page: api::MessagePage = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/messages", dm.id)))
            .await,
    );
    assert!(
        page.messages.iter().all(|message| !message.system_note),
        "answered huddle must not record a missed-huddle note"
    );
}

#[tokio::test]
async fn repeat_huddle_reusing_grant_shows_fresh_timestamp_in_activity() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    use campfire_kit::Clock as _;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let dm = a
        .db()
        .write(|tx| Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, KEVIN]))
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;

    // First call at T0: grant is NOT revoked (e.g. client dropped without clean leave).
    let first = join(&mut david, dm.id).await;
    let first_at = clock.now();

    // Three days later, David huddles again on the same session, reusing the unrevoked grant.
    clock.advance(jiff::SignedDuration::from_hours(72));
    let second = join(&mut david, dm.id).await;
    assert_eq!(
        second.grant_id, first.grant_id,
        "reuses the unrevoked huddle_grants row"
    );
    let second_at = clock.now();
    clock.advance(jiff::SignedDuration::from_secs(5));
    assert_eq!(
        david
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{}/huddle/leave", dm.id),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );

    let list: api::ActivityList = parse(&kevin.send(get("/api/v1/activity")).await);
    let missed = list
        .items
        .iter()
        .find(|item| item.source.room_id == Some(dm.id))
        .expect("missed huddle item in Activity");
    let occurred: jiff::Timestamp = missed.source.occurred_at.parse().unwrap();
    assert!(
        occurred >= second_at,
        "repeat huddle must report the new call time ({second_at}), not the old grant created_at ({first_at}); got {occurred}"
    );
}

#[tokio::test]
async fn early_leave_before_first_seen_resolves_dm_invitation() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let dm = a
        .db()
        .write(|tx| Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, KEVIN]))
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;

    // Issue grant (which rings Kevin) and explicitly leave WITHOUT any gateway `seen` call.
    let _grant = join(&mut david, dm.id).await;
    clock.advance(jiff::SignedDuration::from_secs(2));
    let leave = david
        .write(empty(
            Method::POST,
            &format!("/api/v1/rooms/{}/huddle/leave", dm.id),
        ))
        .await;
    assert_eq!(leave.status, StatusCode::NO_CONTENT, "{}", leave.text());

    let list: api::ActivityList = parse(&kevin.send(get("/api/v1/activity")).await);
    let missed = list
        .items
        .iter()
        .find(|item| item.source.room_id == Some(dm.id))
        .expect("missed huddle item in Activity");
    assert_eq!(
        missed.event_type,
        api::ActivityEventType::HuddleMissed,
        "explicit leave before first seen must resolve huddle_started to huddle_missed immediately"
    );

    let page: api::MessagePage = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/messages", dm.id)))
            .await,
    );
    let notes: Vec<_> = page
        .messages
        .iter()
        .filter(|message| message.system_note)
        .collect();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].body_html.contains("Missed huddle from David"));
}

#[tokio::test]
async fn banner_only_answered_dm_caller_leaves_first_records_no_missed_note() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let dm = a
        .db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE users SET inbox_preferences=? WHERE id=?",
                rusqlite::params![r#"{"huddle_invitations":false}"#, DAVID],
            )?;
            Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, KEVIN])
        })
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;

    let david_grant = join(&mut david, dm.id).await;
    seen(&a, david_grant.grant_id).await;
    clock.advance(jiff::SignedDuration::from_secs(3));
    let kevin_grant = join(&mut kevin, dm.id).await;
    seen(&a, kevin_grant.grant_id).await;
    clock.advance(jiff::SignedDuration::from_secs(5));

    // Caller (David, with huddle_invitations=false) leaves FIRST, then Kevin leaves LAST.
    assert_eq!(
        david
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{}/huddle/leave", dm.id),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    clock.advance(jiff::SignedDuration::from_secs(2));
    assert_eq!(
        kevin
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{}/huddle/leave", dm.id),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );

    let page: api::MessagePage = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/messages", dm.id)))
            .await,
    );
    assert!(
        page.messages.iter().all(|message| !message.system_note),
        "answered DM where caller leaves first must not write a missed-huddle note: {:?}",
        page.messages
            .iter()
            .filter(|m| m.system_note)
            .map(|m| &m.body_html)
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn muted_dm_recipient_records_no_missed_note() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let dm = a
        .db()
        .write(|tx| {
            let room = Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, KEVIN])?;
            let prefs = json!({
                "huddle_invitations": false,
                "room_mute_until": { room.id.to_string(): Value::Null }
            });
            tx.conn().execute(
                "UPDATE users SET inbox_preferences=? WHERE id=?",
                rusqlite::params![prefs.to_string(), KEVIN],
            )?;
            Ok(room)
        })
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;

    let grant = join(&mut david, dm.id).await;
    seen(&a, grant.grant_id).await;
    clock.advance(jiff::SignedDuration::from_secs(5));
    assert_eq!(
        david
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{}/huddle/leave", dm.id),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );

    let page: api::MessagePage = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/messages", dm.id)))
            .await,
    );
    assert!(
        page.messages.iter().all(|message| !message.system_note),
        "muted DM recipient who was never invited must not get a missed-huddle note"
    );
}

#[tokio::test]
async fn banner_only_unanswered_caller_leaving_after_60s_records_missed_note() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let dm = a
        .db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE users SET inbox_preferences=? WHERE id=?",
                rusqlite::params![r#"{"huddle_invitations":false}"#, KEVIN],
            )?;
            Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, KEVIN])
        })
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;

    let grant = join(&mut david, dm.id).await;
    seen(&a, grant.grant_id).await;
    clock.advance(jiff::SignedDuration::from_secs(75));
    seen(&a, grant.grant_id).await;
    assert_eq!(
        david
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{}/huddle/leave", dm.id),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );

    // Activity opt-out is preserved while the DM still gets one missed note from David.
    let list: api::ActivityList = parse(&kevin.send(get("/api/v1/activity")).await);
    assert!(
        list.items
            .iter()
            .all(|item| item.source.room_id != Some(dm.id)),
        "huddle_invitations=false opt-out must stay respected in Activity"
    );

    let page: api::MessagePage = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/messages", dm.id)))
            .await,
    );
    let notes: Vec<_> = page
        .messages
        .iter()
        .filter(|message| message.system_note)
        .collect();
    assert_eq!(
        notes.len(),
        1,
        "banner-only unanswered call >60s must record one missed note"
    );
    assert!(notes[0].body_html.contains("Missed huddle from David"));
}

#[tokio::test]
async fn dedup_window_reissue_keeps_stable_activity_timestamp_and_single_dm_note() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    use campfire_kit::Clock as _;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let dm = a
        .db()
        .write(|tx| Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, JASON, KEVIN]))
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;

    let first = join(&mut david, dm.id).await;
    let invited_at = clock.now();
    seen(&a, first.grant_id).await;

    // Resolve Jason's invitation at T+46s before David reissues inside the 120s dedup window.
    clock.advance(jiff::SignedDuration::from_secs(46));
    a.db()
        .write(|tx| campfire_db::models::huddle_invitations::resolve_overdue(tx, Some(JASON)))
        .await
        .unwrap();

    // David reissues at T+50s (within 120s dedup window: updates last_issued_at, no new invitation).
    clock.advance(jiff::SignedDuration::from_secs(4));
    let reissued = join(&mut david, dm.id).await;
    assert_eq!(reissued.grant_id, first.grant_id);
    seen(&a, reissued.grant_id).await;

    // David leaves at T+55s: resolves Kevin's remaining huddle_started item.
    clock.advance(jiff::SignedDuration::from_secs(5));
    assert_eq!(
        david
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{}/huddle/leave", dm.id),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );

    let list: api::ActivityList = parse(&kevin.send(get("/api/v1/activity")).await);
    let missed = list
        .items
        .iter()
        .find(|item| item.source.room_id == Some(dm.id))
        .expect("missed huddle item for Kevin");
    let occurred: jiff::Timestamp = missed.source.occurred_at.parse().unwrap();
    assert_eq!(
        occurred, invited_at,
        "dedup-window reissue must not move the invitation's Activity occurred_at timestamp"
    );

    let page: api::MessagePage = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/messages", dm.id)))
            .await,
    );
    let notes: Vec<_> = page
        .messages
        .iter()
        .filter(|message| message.system_note)
        .collect();
    assert_eq!(
        notes.len(),
        1,
        "resolving one invitee before deduped reissue and another after must still write only one DM note"
    );
}

#[tokio::test]
async fn call_ended_rolls_back_missed_transition_when_dm_note_fails() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let dm = a
        .db()
        .write(|tx| Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, KEVIN]))
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;

    let grant = join(&mut david, dm.id).await;
    seen(&a, grant.grant_id).await;
    clock.advance(jiff::SignedDuration::from_secs(5));

    // Inject a failure when inserting the DM missed-huddle note during call_ended.
    a.db()
        .write(|tx| {
            tx.conn().execute_batch(
                "CREATE TRIGGER fail_missed_note BEFORE INSERT ON messages \
                 BEGIN SELECT RAISE(ABORT, 'injected note failure'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let grant_id = grant.grant_id;
    let leave_err = a
        .db()
        .write(move |tx| {
            let mut row = HuddleGrant::find_by_id(tx.conn(), grant_id)?.unwrap();
            row.mark_out_of_call(tx, None)?;
            Ok(())
        })
        .await;
    assert!(
        leave_err.is_err(),
        "injected message insert failure must fail call_ended"
    );

    // Activity item must have rolled back to huddle_started so overdue resolution can retry it.
    let event_type: String = a
        .db()
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT event_type FROM activity_items WHERE source_type='HuddleGrant' AND user_id=?",
                [KEVIN],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        event_type, "huddle_started",
        "failed DM note insert must roll back the huddle_missed Activity transition atomically"
    );
}

#[tokio::test]
async fn joining_occupied_group_huddle_does_not_record_missed_note_for_banner_only_absent_member() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let dm = a
        .db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE users SET inbox_preferences=? WHERE id=?",
                rusqlite::params![r#"{"huddle_invitations":false}"#, KEVIN],
            )?;
            Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, JASON, KEVIN])
        })
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let mut kevin = a.sign_in(KEVIN).await;

    // David starts the group huddle and is seen; Jason joins the already-occupied huddle.
    let david_grant = join(&mut david, dm.id).await;
    seen(&a, david_grant.grant_id).await;
    clock.advance(jiff::SignedDuration::from_secs(3));
    let jason_grant = join(&mut jason, dm.id).await;
    seen(&a, jason_grant.grant_id).await;

    // David leaves first (clearing David's last_seen_at), then Jason leaves last.
    clock.advance(jiff::SignedDuration::from_secs(5));
    assert_eq!(
        david
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{}/huddle/leave", dm.id),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    clock.advance(jiff::SignedDuration::from_secs(2));
    assert_eq!(
        jason
            .write(empty(
                Method::POST,
                &format!("/api/v1/rooms/{}/huddle/leave", dm.id),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );

    let page: api::MessagePage = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/messages", dm.id)))
            .await,
    );
    assert!(
        page.messages.iter().all(|message| !message.system_note),
        "occupied group huddle must not post a missed note when second joiner leaves last: {:?}",
        page.messages
            .iter()
            .filter(|m| m.system_note)
            .map(|m| &m.body_html)
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn banner_only_unanswered_invitation_resolves_on_overdue_timeout_without_leave() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let dm = a
        .db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE users SET inbox_preferences=? WHERE id=?",
                rusqlite::params![r#"{"huddle_invitations":false}"#, KEVIN],
            )?;
            Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, KEVIN])
        })
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;

    let grant = join(&mut david, dm.id).await;
    seen(&a, grant.grant_id).await;

    // Caller disappears without calling leave; overdue resolution runs after 45s.
    clock.advance(jiff::SignedDuration::from_secs(50));
    a.db()
        .write(|tx| campfire_db::models::huddle_invitations::resolve_overdue(tx, None))
        .await
        .unwrap();

    let page: api::MessagePage = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/messages", dm.id)))
            .await,
    );
    let notes: Vec<_> = page
        .messages
        .iter()
        .filter(|message| message.system_note)
        .collect();
    assert_eq!(
        notes.len(),
        1,
        "overdue resolution must record a missed-huddle DM note for unanswered banner-only invitations"
    );
    assert!(notes[0].body_html.contains("Missed huddle from David"));
}

#[tokio::test]
async fn old_never_seen_grant_leave_does_not_cancel_another_members_active_dial() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let a = TestApp::boot_with_settings(configured(), clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("frozen seeds required");
    let dm = a
        .db()
        .write(|tx| Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, JASON, KEVIN]))
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let mut kevin = a.sign_in(KEVIN).await;

    // David had an old grant from 10 minutes ago (never seen) whose invitations already timed out.
    let old_david_grant = join(&mut david, dm.id).await;
    clock.advance(jiff::SignedDuration::from_secs(600));
    a.db()
        .write(|tx| campfire_db::models::huddle_invitations::resolve_overdue(tx, None))
        .await
        .unwrap();

    // Now Jason starts dialing Kevin in the same group DM (not yet seen by gateway).
    let _jason_grant = join(&mut jason, dm.id).await;
    clock.advance(jiff::SignedDuration::from_secs(2));

    // A stale client sends leave for David's old never-seen grant.
    let old_id = old_david_grant.grant_id;
    a.db()
        .write(move |tx| {
            let mut row = HuddleGrant::find_by_id(tx.conn(), old_id)?.unwrap();
            row.mark_out_of_call(tx, None)?;
            Ok(())
        })
        .await
        .unwrap();

    // Jason's active dial to Kevin must still be huddle_started, not cancelled to huddle_missed!
    let list: api::ActivityList = parse(&kevin.send(get("/api/v1/activity")).await);
    let active = list
        .items
        .iter()
        .find(|item| item.source.room_id == Some(dm.id))
        .expect("Jason's active huddle invitation for Kevin");
    assert_eq!(
        active.event_type,
        api::ActivityEventType::HuddleStarted,
        "leaving an old never-seen grant must not mark another member's active dial missed"
    );
}

#[path = "spa_stage_audience_budget_tests.rs"]
mod stage_audience_budget_tests;
