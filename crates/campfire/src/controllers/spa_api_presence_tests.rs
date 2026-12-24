use super::*;
use crate::controllers::presenters::test_support::DIRECT_DAVID_JASON;

struct Observer<'a> {
    sync: Sync,
    browser: Browser<'a>,
}

impl<'a> Observer<'a> {
    async fn open(a: &'a TestApp, addr: SocketAddr) -> Self {
        let browser = a.sign_in(JASON).await;
        let mut sync = Sync::connect(addr, &browser.cookie_header(), &[]).await;
        sync.welcome().await;
        Self { sync, browser }
    }

    async fn sequence(&mut self, a: &TestApp) -> Vec<api::UserPresence> {
        let payload = serde_json::to_string(&api::SyncPayload::Typing(api::Typing {
            user_id: -1,
            on: false,
        }))
        .unwrap();
        let marker = a
            .booted
            .app
            .cable
            .sync_publish(campfire_cable::sync::SyncPublication::new(
                campfire_cable::sync::Audience::User(JASON),
                payload,
            ))
            .unwrap() as i64;
        let mut rows = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                while let Some(event) = self.sync.pending.pop_front() {
                    if event.seq == marker {
                        return;
                    }
                    if let api::SyncPayload::Presence(row) = event.payload
                        && row.user_id == DAVID
                    {
                        rows.push(row);
                    }
                }
                match self.sync.next().await {
                    Some(api::ServerFrame::Batch { events }) => self.sync.pending.extend(events),
                    Some(api::ServerFrame::Ping) => {}
                    other => panic!("expected a batch, got {other:?}"),
                }
            }
        })
        .await
        .expect("observer reached the publication marker");
        rows
    }

    async fn sees(&mut self, a: &TestApp, wanted: api::Presence, after: &str) {
        let rows = self.sequence(a).await;
        assert_eq!(
            rows.iter().map(|row| row.presence).collect::<Vec<_>>(),
            [wanted],
            "exact observer sequence after {after}"
        );
        let rest: api::PresenceList = parse(
            &self
                .browser
                .send(get(&format!("/api/v1/presence?ids={DAVID}")))
                .await,
        );
        assert_eq!(
            rest.presences
                .iter()
                .map(|row| row.presence)
                .collect::<Vec<_>>(),
            [wanted],
            "GET /api/v1/presence after {after}"
        );
    }
}

async fn device(a: &TestApp, addr: SocketAddr) -> Sync {
    let mut sync = Sync::connect(addr, &a.sign_in(DAVID).await.cookie_header(), &[]).await;
    sync.welcome().await;
    processed(&mut sync).await;
    sync
}

async fn processed(sync: &mut Sync) {
    sync.socket
        .send(WsMessage::Ping(vec![1].into()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match sync.socket.next().await {
                Some(Ok(WsMessage::Pong(_))) => return,
                Some(Ok(WsMessage::Text(text))) => {
                    if let api::ServerFrame::Batch { events } = serde_json::from_str(&text).unwrap()
                    {
                        sync.pending.extend(events);
                    }
                }
                Some(Ok(_)) => {}
                other => panic!("expected a pong, got {other:?}"),
            }
        }
    })
    .await
    .expect("server processed all preceding device frames");
}

async fn heartbeat(sync: &mut Sync, active: bool) {
    sync.send(json!({"t": "hb", "active": active})).await;
    processed(sync).await;
}

async fn close_device(a: &TestApp, sync: Sync, remaining: i64) {
    drop(sync);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let count: i64 = a
                .db()
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT COUNT(*) FROM workspace_presence_leases WHERE user_id=?",
                        [DAVID],
                        |row| row.get(0),
                    )?)
                })
                .await
                .unwrap();
            if count == remaining {
                break;
            }
            tokio::task::yield_now().await;
        }
        a.db().write(|_| Ok(())).await.unwrap();
    })
    .await
    .expect("closed device lease removed and after-commit publications completed");
}

fn head(a: &TestApp) -> u64 {
    a.booted.app.cable.sync_position().unwrap().1
}

async fn age_davids_leases(a: &TestApp) {
    let aged = a
        .db()
        .write(|tx| {
            Ok(tx.conn().execute(
                "UPDATE workspace_presence_leases SET last_active_at = ? WHERE user_id = ?",
                rusqlite::params![tx.now().ago(jiff::SignedDuration::from_mins(11)), DAVID],
            )?)
        })
        .await
        .unwrap();
    assert_eq!(aged, 2, "a lease for each of David's devices");
}

async fn one_device_idle_and_the_other_active(active_opened_first: bool) {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut jason = Observer::open(&a, addr).await;
    let first = device(&a, addr).await;
    let second = device(&a, addr).await;
    jason
        .sees(&a, api::Presence::Online, "both devices connected")
        .await;
    let (mut quiet, mut active) = if active_opened_first {
        (second, first)
    } else {
        (first, second)
    };

    for swapped in [false, true] {
        if swapped {
            std::mem::swap(&mut quiet, &mut active);
        }
        age_davids_leases(&a).await;
        heartbeat(&mut quiet, false).await;
        jason
            .sees(
                &a,
                api::Presence::Idle,
                "a quiet heartbeat with both devices past the idle cutoff",
            )
            .await;
        heartbeat(&mut active, true).await;
        jason
            .sees(
                &a,
                api::Presence::Online,
                "an active heartbeat from the other device",
            )
            .await;
    }

    close_device(&a, active, 1).await;
    jason
        .sees(
            &a,
            api::Presence::Idle,
            "the active device closed, leaving the idle one",
        )
        .await;
    close_device(&a, quiet, 0).await;
    jason
        .sees(&a, api::Presence::Offline, "the last device closed")
        .await;
    server.abort();
}

#[tokio::test]
async fn activity_on_a_second_device_brings_the_person_back_online() {
    one_device_idle_and_the_other_active(false).await;
}

#[tokio::test]
async fn activity_on_the_first_device_brings_the_person_back_online() {
    one_device_idle_and_the_other_active(true).await;
}

#[tokio::test]
async fn unchanged_heartbeats_do_not_publish_or_consume_replay_entries() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut observer = Observer::open(&a, addr).await;
    let mut first = device(&a, addr).await;
    observer
        .sees(&a, api::Presence::Online, "first device connected")
        .await;
    let before = head(&a);
    let mut second = device(&a, addr).await;
    let connected = head(&a);
    for _ in 0..4 {
        heartbeat(&mut first, false).await;
        heartbeat(&mut second, true).await;
    }
    assert_eq!(
        head(&a) - connected,
        0,
        "eight unchanged heartbeats must consume zero replay entries"
    );
    assert_eq!(
        connected - before,
        0,
        "second connection leaves the aggregate unchanged"
    );
    assert_eq!(observer.sequence(&a).await, []);
    close_device(&a, first, 1).await;
    assert_eq!(observer.sequence(&a).await, []);
    close_device(&a, second, 0).await;
    observer
        .sees(&a, api::Presence::Offline, "final device closed")
        .await;
    let stale_badge = || campfire_db::models::user_status_settings::updates::StatusBadgeBroadcast {
        user_id: DAVID,
        presence: "online".into(),
        status_text: Some("outdated badge snapshot".into()),
    };
    let before = head(&a);
    a.db()
        .write(move |tx| {
            tx.emit_after_commit(campfire_db::Event::broadcast(&stale_badge()));
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        head(&a) - before,
        0,
        "a badge trigger rereads the unchanged offline aggregate"
    );
    assert_eq!(observer.sequence(&a).await, []);
    drop(observer);
    tokio::time::timeout(Duration::from_secs(5), async {
        while a.booted.app.cable.sync_wanted() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all sync observers disconnected");
    let mut observer = Observer::open(&a, addr).await;
    let before = head(&a);
    a.db()
        .write(|tx| {
            tx.broadcast_after_commit_once(&campfire_db::broadcasts::Broadcast::UserStatus {
                user_id: DAVID,
            });
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        head(&a) - before,
        1,
        "the first value after an observer gap is published"
    );
    observer
        .sees(
            &a,
            api::Presence::Offline,
            "a new observer after the global connection gap",
        )
        .await;
    let before = head(&a);
    a.db()
        .write(|tx| {
            tx.broadcast_after_commit_once(&campfire_db::broadcasts::Broadcast::UserStatus {
                user_id: DAVID,
            });
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        head(&a) - before,
        0,
        "the new observer lifetime dedupes repeated offline values"
    );
    assert_eq!(observer.sequence(&a).await, []);
    server.abort();
}

#[tokio::test]
async fn concurrent_device_heartbeats_publish_one_change_without_a_stale_final_event() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut observer = Observer::open(&a, addr).await;
    let mut first = device(&a, addr).await;
    let second = device(&a, addr).await;
    observer
        .sees(&a, api::Presence::Online, "both connected")
        .await;
    age_davids_leases(&a).await;
    heartbeat(&mut first, false).await;
    observer
        .sees(&a, api::Presence::Idle, "all devices idle")
        .await;
    let before = head(&a);
    let start = std::sync::Arc::new(tokio::sync::Barrier::new(3));
    let send = |mut sync: Sync, active, start: std::sync::Arc<tokio::sync::Barrier>| {
        tokio::spawn(async move {
            start.wait().await;
            heartbeat(&mut sync, active).await;
            sync
        })
    };
    let quiet = send(first, false, start.clone());
    let active = send(second, true, start.clone());
    start.wait().await;
    let (quiet, active) = tokio::join!(quiet, active);
    let (quiet, active) = (quiet.unwrap(), active.unwrap());
    assert_eq!(
        head(&a) - before,
        1,
        "concurrent heartbeats publish exactly one aggregate change"
    );
    observer
        .sees(
            &a,
            api::Presence::Online,
            "concurrent active and quiet heartbeats completed",
        )
        .await;
    close_device(&a, quiet, 1).await;
    assert_eq!(observer.sequence(&a).await, []);
    close_device(&a, active, 0).await;
    observer
        .sees(&a, api::Presence::Offline, "last active device closed")
        .await;
    server.abort();
}

#[tokio::test]
async fn status_changes_and_heartbeats_share_the_effective_presence_value() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut observer = Observer::open(&a, addr).await;
    let mut first = device(&a, addr).await;
    let mut second = device(&a, addr).await;
    observer
        .sees(&a, api::Presence::Online, "both connected")
        .await;
    let mut browser = a.sign_in(DAVID).await;
    for (setting, text, expected) in [
        ("dnd", "Writing", api::Presence::Dnd),
        ("invisible", "Writing", api::Presence::Offline),
        ("invisible", "Reading", api::Presence::Offline),
        ("auto", "Reading", api::Presence::Online),
    ] {
        let reply = browser
            .write(json_body(
                Method::PATCH,
                "/api/v1/settings/status",
                &json!({
                    "presenceSetting": setting, "customStatusText": text, "customStatusEmoji": "",
                }),
            ))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let rows = observer.sequence(&a).await;
        assert_eq!(
            rows,
            [api::UserPresence {
                user_id: DAVID,
                presence: expected,
                status_text: Some(text.into())
            }]
        );
        let before = head(&a);
        heartbeat(&mut first, true).await;
        heartbeat(&mut second, false).await;
        assert_eq!(
            head(&a) - before,
            0,
            "heartbeats after {setting} must not republish the same effective value"
        );
        assert_eq!(observer.sequence(&a).await, []);
    }
    close_device(&a, first, 1).await;
    close_device(&a, second, 0).await;
    observer
        .sees(&a, api::Presence::Offline, "both devices closed")
        .await;
    server.abort();
}

#[tokio::test]
async fn expired_leases_publish_offline_once_and_a_live_device_can_reestablish() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut observer = Observer::open(&a, addr).await;
    let mut first = device(&a, addr).await;
    let _second = device(&a, addr).await;
    observer
        .sees(&a, api::Presence::Online, "both connected")
        .await;
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE workspace_presence_leases SET expires_at=? WHERE user_id=?",
                rusqlite::params![tx.now().ago(jiff::SignedDuration::from_secs(1)), DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let before = head(&a);
    assert_eq!(
        a.db()
            .write(|tx| campfire_db::WorkspacePresenceLease::prune(tx, 100))
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        head(&a) - before,
        1,
        "expiry sweep publishes one offline change for two expired leases"
    );
    observer
        .sees(&a, api::Presence::Offline, "expiry sweep")
        .await;
    let before = head(&a);
    assert_eq!(
        a.db()
            .write(|tx| campfire_db::WorkspacePresenceLease::prune(tx, 100))
            .await
            .unwrap(),
        0
    );
    assert_eq!(head(&a) - before, 0);
    heartbeat(&mut first, true).await;
    observer
        .sees(
            &a,
            api::Presence::Online,
            "a pruned device reestablished its lease",
        )
        .await;
    server.abort();
}

#[tokio::test]
async fn revoking_sessions_publishes_only_the_final_device_going_offline() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut observer = Observer::open(&a, addr).await;
    let _first = device(&a, addr).await;
    let _second = device(&a, addr).await;
    observer
        .sees(&a, api::Presence::Online, "both connected")
        .await;
    let sessions = a
        .db()
        .read(|conn| {
            Ok(conn
                .prepare(
                    "SELECT session_id FROM workspace_presence_leases WHERE user_id=? ORDER BY id",
                )?
                .query_map([DAVID], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap();
    assert_eq!(sessions.len(), 2);
    for (index, session_id) in sessions.into_iter().enumerate() {
        let before = head(&a);
        a.db()
            .write(move |tx| campfire_db::Session::find(tx.conn(), session_id)?.destroy(tx))
            .await
            .unwrap();
        if index == 0 {
            assert_eq!(
                head(&a) - before,
                0,
                "revoking one of two active sessions does not change presence"
            );
            assert_eq!(observer.sequence(&a).await, []);
        } else {
            assert_eq!(
                head(&a) - before,
                1,
                "session revocation publishes one final offline change"
            );
            observer
                .sees(&a, api::Presence::Offline, "the final session was revoked")
                .await;
        }
    }
    server.abort();
}

#[tokio::test]
async fn push_device_class_from_hello_survives_lease_reestablishment() {
    for class in [
        api::DeviceClass::Mobile,
        api::DeviceClass::Desktop,
        api::DeviceClass::Unknown,
    ] {
        let Some(a) = app(true).await else {
            return;
        };
        let (addr, server) = serve(&a).await;
        let browser = a.sign_in(DAVID).await;
        let mut sync = Sync::open_for_device(
            addr,
            &browser.cookie_header(),
            &[],
            Value::Null,
            Some(class),
        )
        .await;
        sync.welcome().await;
        processed(&mut sync).await;
        // `None`: as opened; then a heartbeat after the lease was pruned, idle and active.
        for recreated_by in [None, Some(false), Some(true)] {
            if let Some(active) = recreated_by {
                a.db()
                    .write(|tx| {
                        tx.conn().execute(
                            "DELETE FROM workspace_presence_leases WHERE user_id=?",
                            [DAVID],
                        )?;
                        Ok(())
                    })
                    .await
                    .unwrap();
                heartbeat(&mut sync, active).await;
            }
            let now = a.booted.app.db.env().now();
            let (saved, activity) = a
                .db()
                .read(move |conn| {
                    let saved = conn.query_row(
                        "SELECT device_class FROM workspace_presence_leases WHERE user_id=?",
                        [DAVID],
                        |row| row.get::<_, Option<String>>(0),
                    )?;
                    let activity = campfire_db::WorkspacePresenceLease::activity_by_user_id(
                        conn,
                        &[DAVID],
                        now,
                    )?;
                    Ok((saved, activity[&DAVID]))
                })
                .await
                .unwrap();
            assert_eq!(
                saved.as_deref(),
                Some(match class {
                    api::DeviceClass::Mobile => "mobile",
                    api::DeviceClass::Desktop => "desktop",
                    api::DeviceClass::Unknown => "unknown",
                })
            );
            // The tab was used moments ago, so even an idle heartbeat keeps it online.
            assert_eq!(
                activity.overall,
                campfire_db::models::workspace_presence_lease::Presence::Online,
                "{class:?} after {recreated_by:?}"
            );
            assert_eq!(
                activity.active_desktop,
                class == api::DeviceClass::Desktop,
                "{class:?} after {recreated_by:?}"
            );
        }
        sync.socket.close(None).await.unwrap();
        server.abort();
    }
}

/// A phone David can be pushed to.
async fn add_davids_phone(a: &TestApp) -> i64 {
    a.db()
        .write(|tx| {
            Ok(tx.conn().query_row(
                "INSERT INTO push_subscriptions (auth_key, created_at, endpoint, p256dh_key, updated_at, user_agent, user_id, device_class) VALUES ('auth', ?1, 'https://push.example.test/davids-phone', 'p256dh', ?1, 'iPhone', ?2, 'mobile') RETURNING id",
                rusqlite::params![tx.now(), DAVID],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

/// Whether `message` pushes to the `phone` subscription now.
async fn pushes_to(a: &TestApp, message_id: i64, phone: i64) -> bool {
    let rich_text = a.booted.app.db.env().rich_text.clone();
    let now = a.booted.app.db.env().now();
    a.db()
        .read(move |conn| {
            let message = campfire_db::Message::find(conn, message_id)?;
            let (_, pushes) =
                campfire_db::PushSubscription::pushes_for(conn, &*rich_text, &message, now)?;
            Ok(pushes.iter().any(|subscription| subscription.id == phone))
        })
        .await
        .unwrap()
}

/// Jason's latest message to David.
async fn jasons_direct_message(a: &TestApp) -> i64 {
    a.db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT id FROM messages WHERE room_id=? AND creator_id=? ORDER BY id DESC LIMIT 1",
                [DIRECT_DAVID_JASON, JASON],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_desktop_tab_that_says_hello_inactive_does_not_hold_back_mobile_pushes() {
    for (active, holds_back) in [(Some(false), false), (None, true), (Some(true), true)] {
        let Some(a) = app(true).await else { return };
        let (addr, server) = serve(&a).await;
        let phone = add_davids_phone(&a).await;
        let message = jasons_direct_message(&a).await;
        assert!(pushes_to(&a, message, phone).await, "no desktop open yet");
        let browser = a.sign_in(DAVID).await;
        let mut sync = Sync::open_with_activity(
            addr,
            &browser.cookie_header(),
            &[],
            Value::Null,
            Some(api::DeviceClass::Desktop),
            active,
        )
        .await;
        sync.welcome().await;
        processed(&mut sync).await;
        assert_eq!(
            pushes_to(&a, message, phone).await,
            !holds_back,
            "desktop hello with active {active:?}"
        );
        sync.socket.close(None).await.unwrap();
        server.abort();
    }
}

/// The seed clock, moved forward on demand.
#[derive(Debug)]
struct ShiftedClock {
    seed: campfire_kit::SharedClock,
    shift: std::sync::Mutex<jiff::SignedDuration>,
}

impl campfire_kit::Clock for ShiftedClock {
    fn now(&self) -> jiff::Timestamp {
        self.seed
            .now()
            .checked_add(*self.shift.lock().unwrap())
            .unwrap()
    }
}

#[tokio::test]
async fn an_unattended_desktop_window_stops_holding_back_its_rooms_pushes() {
    let clock = std::sync::Arc::new(ShiftedClock {
        seed: seed_clock(),
        shift: Default::default(),
    });
    let Some(a) =
        TestApp::boot_seed_with_env("default", clock.clone(), &[("SPA_ENABLED", "1")]).await
    else {
        return;
    };
    let (addr, server) = serve(&a).await;
    let phone = add_davids_phone(&a).await;
    let message = jasons_direct_message(&a).await;
    assert!(pushes_to(&a, message, phone).await, "away from the room");

    let browser = a.sign_in(DAVID).await;
    let mut sync = Sync::open_for_device(
        addr,
        &browser.cookie_header(),
        &[],
        Value::Null,
        Some(api::DeviceClass::Desktop),
    )
    .await;
    sync.welcome().await;
    sync.send(json!({"t": "present", "room": DIRECT_DAVID_JASON}))
        .await;
    processed(&mut sync).await;
    assert!(!pushes_to(&a, message, phone).await, "looking at the room");
    let connected_at = || async {
        a.db()
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT connected_at FROM memberships WHERE room_id=? AND user_id=?",
                    [DIRECT_DAVID_JASON, DAVID],
                    |row| row.get::<_, Option<String>>(0),
                )?)
            })
            .await
            .unwrap()
    };
    let opened = connected_at().await;
    assert!(opened.is_some());

    *clock.shift.lock().unwrap() += campfire_db::models::workspace_presence_lease::IDLE_AFTER
        + jiff::SignedDuration::from_secs(1);
    heartbeat(&mut sync, false).await;
    assert_eq!(
        connected_at().await,
        None,
        "an idle window lets go of its open room"
    );
    assert!(
        pushes_to(&a, message, phone).await,
        "the window went unattended past IDLE_AFTER"
    );

    heartbeat(&mut sync, true).await;
    assert_ne!(connected_at().await, opened);
    assert!(!pushes_to(&a, message, phone).await, "back at the window");
    sync.socket.close(None).await.unwrap();
    server.abort();
}

/// An app on the seed clock that the test moves forward.
async fn app_with_shifted_clock() -> Option<(TestApp, std::sync::Arc<ShiftedClock>)> {
    let clock = std::sync::Arc::new(ShiftedClock {
        seed: seed_clock(),
        shift: Default::default(),
    });
    let a = TestApp::boot_seed_with_env("default", clock.clone(), &[("SPA_ENABLED", "1")]).await?;
    Some((a, clock))
}

fn shift(clock: &ShiftedClock, by: jiff::SignedDuration) {
    *clock.shift.lock().unwrap() += by;
}

/// David's direct room with Jason: `(unread_at, connected_at, connections)`.
async fn davids_direct_membership(a: &TestApp) -> (Option<String>, Option<String>, i64) {
    a.db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT unread_at, connected_at, connections FROM memberships WHERE room_id=? AND user_id=?",
                [DIRECT_DAVID_JASON, DAVID],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        })
        .await
        .unwrap()
}

/// David hasn't read his direct room with Jason and has no tab on it.
async fn mark_davids_direct_room_unread(a: &TestApp) {
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE memberships SET unread_at=?, connected_at=NULL, connections=0 WHERE room_id=? AND user_id=?",
                rusqlite::params![tx.now(), DIRECT_DAVID_JASON, DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn davids_lease_last_active_at(a: &TestApp) -> Option<String> {
    a.db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT last_active_at FROM workspace_presence_leases WHERE user_id=?",
                [DAVID],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

async fn prune_davids_leases(a: &TestApp) {
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "DELETE FROM workspace_presence_leases WHERE user_id=?",
                [DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn an_idle_tab_looking_at_a_room_neither_reads_it_nor_holds_back_pushes() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let phone = add_davids_phone(&a).await;
    let message = jasons_direct_message(&a).await;
    mark_davids_direct_room_unread(&a).await;
    let unread = davids_direct_membership(&a).await;
    assert!(unread.0.is_some());

    let browser = a.sign_in(DAVID).await;
    let mut sync = Sync::open_with_activity(
        addr,
        &browser.cookie_header(),
        &[],
        Value::Null,
        Some(api::DeviceClass::Desktop),
        Some(false),
    )
    .await;
    sync.welcome().await;
    sync.send(json!({"t": "present", "room": DIRECT_DAVID_JASON}))
        .await;
    processed(&mut sync).await;
    assert_eq!(
        davids_direct_membership(&a).await,
        unread,
        "a reconnecting idle tab leaves the room unread and unconnected"
    );
    assert!(pushes_to(&a, message, phone).await, "nobody is looking");
    heartbeat(&mut sync, false).await;
    assert_eq!(davids_direct_membership(&a).await, unread, "still idle");

    heartbeat(&mut sync, true).await;
    let (unread_at, connected_at, connections) = davids_direct_membership(&a).await;
    assert_eq!(
        unread_at, unread.0,
        "the app, not the connection, reads the room once David is back"
    );
    assert!(connected_at.is_some());
    assert_eq!(connections, 1);
    assert!(!pushes_to(&a, message, phone).await, "back at the window");

    close_device(&a, sync, 0).await;
    assert_eq!(davids_direct_membership(&a).await.2, 0);
    server.abort();
}

#[tokio::test]
async fn a_tab_that_went_idle_does_not_disconnect_another_tab_on_close() {
    let Some((a, clock)) = app_with_shifted_clock().await else {
        return;
    };
    let (addr, server) = serve(&a).await;
    let cookie = a.sign_in(DAVID).await.cookie_header();
    let present = json!({"t": "present", "room": DIRECT_DAVID_JASON});

    let mut first = Sync::open_for_device(
        addr,
        &cookie,
        &[],
        Value::Null,
        Some(api::DeviceClass::Desktop),
    )
    .await;
    first.welcome().await;
    first.send(present.clone()).await;
    processed(&mut first).await;
    assert_eq!(davids_direct_membership(&a).await.2, 1);

    shift(
        &clock,
        campfire_db::models::workspace_presence_lease::IDLE_AFTER
            + jiff::SignedDuration::from_secs(1),
    );
    heartbeat(&mut first, false).await;
    let (_, connected_at, connections) = davids_direct_membership(&a).await;
    assert_eq!(
        (connected_at, connections),
        (None, 0),
        "the idle tab let go of the room"
    );

    let mut second = Sync::open_for_device(
        addr,
        &cookie,
        &[],
        Value::Null,
        Some(api::DeviceClass::Desktop),
    )
    .await;
    second.welcome().await;
    second.send(present).await;
    processed(&mut second).await;
    assert_eq!(davids_direct_membership(&a).await.2, 1);

    close_device(&a, first, 1).await;
    let (_, connected_at, connections) = davids_direct_membership(&a).await;
    assert!(connected_at.is_some(), "the active tab is still looking");
    assert_eq!(connections, 1);

    close_device(&a, second, 0).await;
    let (_, connected_at, connections) = davids_direct_membership(&a).await;
    assert_eq!((connected_at, connections), (None, 0));
    server.abort();
}

/// How a tab lets go of a room it stopped heartbeating for.
#[derive(Debug, Clone, Copy)]
enum Release {
    IdleHeartbeat,
    Absent,
    Close,
}

#[tokio::test]
async fn a_tab_whose_room_count_lapsed_does_not_disconnect_a_fresher_tab() {
    for release in [Release::IdleHeartbeat, Release::Absent, Release::Close] {
        let Some((a, clock)) = app_with_shifted_clock().await else {
            return;
        };
        let (addr, server) = serve(&a).await;
        let cookie = a.sign_in(DAVID).await.cookie_header();
        let present = json!({"t": "present", "room": DIRECT_DAVID_JASON});

        let mut first = Sync::open_for_device(
            addr,
            &cookie,
            &[],
            Value::Null,
            Some(api::DeviceClass::Desktop),
        )
        .await;
        first.welcome().await;
        first.send(present.clone()).await;
        processed(&mut first).await;
        // Still within IDLE_AFTER of the last input: the heartbeat renews the room's count.
        shift(
            &clock,
            campfire_db::models::workspace_presence_lease::IDLE_AFTER
                - jiff::SignedDuration::from_secs(10),
        );
        heartbeat(&mut first, false).await;
        assert_eq!(davids_direct_membership(&a).await.2, 1);

        // The first tab misses its heartbeats long enough for its count to lapse (and to go idle).
        shift(&clock, jiff::SignedDuration::from_secs(70));
        let mut second = Sync::open_for_device(
            addr,
            &cookie,
            &[],
            Value::Null,
            Some(api::DeviceClass::Desktop),
        )
        .await;
        second.welcome().await;
        second.send(present.clone()).await;
        processed(&mut second).await;
        let (_, connected_at, connections) = davids_direct_membership(&a).await;
        assert!(connected_at.is_some());
        assert_eq!(connections, 1, "the lapsed count was reset");

        match release {
            Release::IdleHeartbeat => heartbeat(&mut first, false).await,
            Release::Absent => {
                first
                    .send(json!({"t": "absent", "room": DIRECT_DAVID_JASON}))
                    .await;
                processed(&mut first).await;
            }
            Release::Close => close_device(&a, first, 1).await,
        }
        let (_, connected_at, connections) = davids_direct_membership(&a).await;
        assert!(
            connected_at.is_some(),
            "{release:?}: the second tab is still looking"
        );
        assert_eq!(connections, 1, "{release:?}");
        second.socket.close(None).await.unwrap();
        server.abort();
    }
}

/// A desktop tab of David's, looking at his direct room with Jason.
async fn davids_tab_on_the_direct_room(addr: SocketAddr, cookie: &str) -> Sync {
    let mut sync = Sync::open_for_device(
        addr,
        cookie,
        &[],
        Value::Null,
        Some(api::DeviceClass::Desktop),
    )
    .await;
    sync.welcome().await;
    sync.send(json!({"t": "present", "room": DIRECT_DAVID_JASON}))
        .await;
    processed(&mut sync).await;
    sync
}

#[tokio::test]
async fn a_tab_whose_lapsed_count_was_reset_counts_again_when_it_is_back() {
    let Some((a, clock)) = app_with_shifted_clock().await else {
        return;
    };
    let (addr, server) = serve(&a).await;
    let cookie = a.sign_in(DAVID).await.cookie_header();

    let mut first = davids_tab_on_the_direct_room(addr, &cookie).await;
    assert_eq!(davids_direct_membership(&a).await.2, 1);

    // The first tab misses its heartbeats long enough for the room's count to lapse.
    shift(&clock, jiff::SignedDuration::from_secs(65));
    let second = davids_tab_on_the_direct_room(addr, &cookie).await;
    assert_eq!(
        davids_direct_membership(&a).await.2,
        1,
        "the lapsed count was reset"
    );

    // Back within IDLE_AFTER: the first tab counts itself again rather than renewing.
    heartbeat(&mut first, true).await;
    assert_eq!(davids_direct_membership(&a).await.2, 2);

    close_device(&a, first, 1).await;
    let (_, connected_at, connections) = davids_direct_membership(&a).await;
    assert!(connected_at.is_some(), "the second tab is still looking");
    assert_eq!(connections, 1);

    close_device(&a, second, 0).await;
    let (_, connected_at, connections) = davids_direct_membership(&a).await;
    assert_eq!((connected_at, connections), (None, 0));
    server.abort();
}

#[tokio::test]
async fn a_quiet_tab_releases_its_count_while_another_kept_the_room_fresh() {
    let Some((a, clock)) = app_with_shifted_clock().await else {
        return;
    };
    let (addr, server) = serve(&a).await;
    let cookie = a.sign_in(DAVID).await.cookie_header();

    let first = davids_tab_on_the_direct_room(addr, &cookie).await;
    let mut second = davids_tab_on_the_direct_room(addr, &cookie).await;
    assert_eq!(davids_direct_membership(&a).await.2, 2);

    // Only the second tab heartbeats, past the first one's CONNECTION_TTL.
    for _ in 0..3 {
        shift(&clock, jiff::SignedDuration::from_secs(25));
        heartbeat(&mut second, true).await;
    }
    assert_eq!(davids_direct_membership(&a).await.2, 2);

    close_device(&a, first, 1).await;
    let (_, connected_at, connections) = davids_direct_membership(&a).await;
    assert!(connected_at.is_some(), "the second tab is still looking");
    assert_eq!(connections, 1, "the quiet tab's count went with it");

    close_device(&a, second, 0).await;
    let (_, connected_at, connections) = davids_direct_membership(&a).await;
    assert_eq!((connected_at, connections), (None, 0));
    server.abort();
}

/// A room David isn't a member of.
async fn a_room_david_is_not_in(a: &TestApp) -> i64 {
    a.db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT id FROM rooms WHERE deleted_at IS NULL AND id NOT IN (SELECT room_id FROM memberships WHERE user_id=?) ORDER BY id LIMIT 1",
                [DAVID],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

/// David joins `room_id` with it unread.
async fn join_unread(a: &TestApp, room_id: i64) {
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "INSERT INTO memberships (room_id, user_id, created_at, updated_at, unread_at, involvement) VALUES (?1, ?2, ?3, ?3, ?3, 'everything')",
                rusqlite::params![room_id, DAVID, tx.now()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn leave(a: &TestApp, room_id: i64) {
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "DELETE FROM memberships WHERE room_id=? AND user_id=?",
                [room_id, DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

/// David's membership in `room_id`: `(unread_at, connections)`.
async fn davids_membership(a: &TestApp, room_id: i64) -> Option<(Option<String>, i64)> {
    use rusqlite::OptionalExtension as _;
    a.db()
        .read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT unread_at, connections FROM memberships WHERE room_id=? AND user_id=?",
                    [room_id, DAVID],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn an_idle_tab_remembers_only_rooms_the_person_is_a_member_of() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let room = a_room_david_is_not_in(&a).await;
    let browser = a.sign_in(DAVID).await;
    let mut sync = Sync::open_with_activity(
        addr,
        &browser.cookie_header(),
        &[],
        Value::Null,
        Some(api::DeviceClass::Desktop),
        Some(false),
    )
    .await;
    sync.welcome().await;

    // Previewed while idle, then joined: once the person is back, looking at it reads it.
    sync.send(json!({"t": "present", "room": room})).await;
    processed(&mut sync).await;
    join_unread(&a, room).await;
    heartbeat(&mut sync, true).await;
    assert_eq!(
        davids_membership(&a, room)
            .await
            .map(|(_, connections)| connections),
        Some(0),
        "the preview wasn't remembered"
    );
    sync.send(json!({"t": "present", "room": room})).await;
    processed(&mut sync).await;
    assert_eq!(davids_membership(&a, room).await, Some((None, 1)));

    // Left while open, then rejoined: the renewal forgets it, so looking again reads it.
    leave(&a, room).await;
    heartbeat(&mut sync, true).await;
    join_unread(&a, room).await;
    sync.send(json!({"t": "present", "room": room})).await;
    processed(&mut sync).await;
    assert_eq!(davids_membership(&a, room).await, Some((None, 1)));
    sync.socket.close(None).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn an_idle_tab_forgets_a_room_the_person_left_without_waiting_to_be_used() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let room = a_room_david_is_not_in(&a).await;
    join_unread(&a, room).await;
    let browser = a.sign_in(DAVID).await;
    let mut sync = Sync::open_with_activity(
        addr,
        &browser.cookie_header(),
        &[],
        Value::Null,
        Some(api::DeviceClass::Desktop),
        Some(false),
    )
    .await;
    sync.welcome().await;
    sync.send(json!({"t": "present", "room": room})).await;
    processed(&mut sync).await;

    // Left while the tab sat idle: the idle heartbeat forgets the room.
    leave(&a, room).await;
    heartbeat(&mut sync, false).await;
    join_unread(&a, room).await;
    heartbeat(&mut sync, true).await;
    assert_eq!(
        davids_membership(&a, room)
            .await
            .map(|(_, connections)| connections),
        Some(0),
        "the departed room wasn't remembered"
    );
    sync.socket.close(None).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn a_connection_remembers_a_bounded_number_of_rooms() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let rooms: Vec<i64> = a
        .db()
        .write(|tx| {
            let now = tx.now();
            let mut rooms = Vec::new();
            for index in 0..70 {
                let room: i64 = tx.conn().query_row(
                    "INSERT INTO rooms (created_at, creator_id, name, type, updated_at) VALUES (?1, ?2, ?3, 'Rooms::Closed', ?1) RETURNING id",
                    rusqlite::params![now, DAVID, format!("cap {index}")],
                    |row| row.get(0),
                )?;
                tx.conn().execute(
                    "INSERT INTO memberships (room_id, user_id, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
                    rusqlite::params![room, DAVID, now],
                )?;
                rooms.push(room);
            }
            Ok(rooms)
        })
        .await
        .unwrap();
    let browser = a.sign_in(DAVID).await;
    let mut sync = Sync::open_with_activity(
        addr,
        &browser.cookie_header(),
        &[],
        Value::Null,
        Some(api::DeviceClass::Desktop),
        Some(false),
    )
    .await;
    sync.welcome().await;
    for room in &rooms {
        sync.send(json!({"t": "present", "room": room})).await;
    }
    processed(&mut sync).await;
    heartbeat(&mut sync, true).await;
    let mut connected = 0;
    for room in &rooms {
        if davids_membership(&a, *room)
            .await
            .is_some_and(|(_, connections)| connections == 1)
        {
            connected += 1;
        }
    }
    assert_eq!(connected, 64);
    sync.socket.close(None).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn a_reconnect_near_the_idle_cutoff_keeps_the_last_input_time() {
    let Some((a, clock)) = app_with_shifted_clock().await else {
        return;
    };
    let (addr, server) = serve(&a).await;
    let phone = add_davids_phone(&a).await;
    let cookie = a.sign_in(DAVID).await.cookie_header();
    let present = json!({"t": "present", "room": DIRECT_DAVID_JASON});

    // Last input at 12:00; the network drops and the unattended tab reconnects at 12:09:59.
    let mut first = Sync::open_for_device(
        addr,
        &cookie,
        &[],
        Value::Null,
        Some(api::DeviceClass::Desktop),
    )
    .await;
    first.welcome().await;
    first.send(present.clone()).await;
    processed(&mut first).await;
    close_device(&a, first, 0).await;
    shift(&clock, jiff::SignedDuration::from_secs(599));
    let mut sync =
        Sync::open_with_hello_fields(addr, &cookie, json!({"active": true, "activeAgeSecs": 599}))
            .await;
    sync.welcome().await;
    sync.send(present).await;
    processed(&mut sync).await;

    // 12:10:05: ten minutes since the input, so the tab is idle and lets go of the room.
    shift(&clock, jiff::SignedDuration::from_secs(6));
    heartbeat(&mut sync, false).await;
    let now = a.booted.app.db.env().now();
    let activity = a
        .db()
        .read(move |conn| {
            Ok(
                campfire_db::WorkspacePresenceLease::activity_by_user_id(conn, &[DAVID], now)?
                    [&DAVID],
            )
        })
        .await
        .unwrap();
    assert_eq!(
        activity.overall,
        campfire_db::models::workspace_presence_lease::Presence::Idle
    );
    assert!(!activity.active_desktop);

    let mut jason = a.sign_in(JASON).await;
    let reply = post(&mut jason, DIRECT_DAVID_JASON, "after-idle", "still there?").await;
    assert!(reply.status.is_success(), "{}", reply.text());
    let message = jasons_direct_message(&a).await;
    assert!(
        davids_direct_membership(&a).await.0.is_some(),
        "the message stays unread"
    );
    assert!(pushes_to(&a, message, phone).await, "it reaches the phone");
    sync.socket.close(None).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn a_pruned_lease_recreated_by_an_idle_heartbeat_keeps_recent_activity() {
    let Some((a, clock)) = app_with_shifted_clock().await else {
        return;
    };
    let (addr, server) = serve(&a).await;
    let browser = a.sign_in(DAVID).await;
    let mut sync = Sync::open_for_device(
        addr,
        &browser.cookie_header(),
        &[],
        Value::Null,
        Some(api::DeviceClass::Desktop),
    )
    .await;
    sync.welcome().await;
    processed(&mut sync).await;
    let used_at = davids_lease_last_active_at(&a).await;
    assert!(used_at.is_some());
    let presence = || async {
        let now = a.booted.app.db.env().now();
        a.db()
            .read(move |conn| {
                Ok(
                    campfire_db::WorkspacePresenceLease::activity_by_user_id(conn, &[DAVID], now)?
                        [&DAVID],
                )
            })
            .await
            .unwrap()
    };

    let half = jiff::SignedDuration::from_secs(
        campfire_db::models::workspace_presence_lease::IDLE_AFTER.as_secs() / 2,
    );
    shift(&clock, half);
    prune_davids_leases(&a).await;
    heartbeat(&mut sync, false).await;
    assert_eq!(
        davids_lease_last_active_at(&a).await,
        used_at,
        "the recreated lease keeps the input from moments ago"
    );
    let activity = presence().await;
    assert_eq!(
        activity.overall,
        campfire_db::models::workspace_presence_lease::Presence::Online
    );
    assert!(activity.active_desktop);

    shift(&clock, half + jiff::SignedDuration::from_secs(2));
    prune_davids_leases(&a).await;
    heartbeat(&mut sync, false).await;
    assert_ne!(davids_lease_last_active_at(&a).await, used_at);
    let activity = presence().await;
    assert_eq!(
        activity.overall,
        campfire_db::models::workspace_presence_lease::Presence::Idle,
        "no input within IDLE_AFTER"
    );
    assert!(!activity.active_desktop);
    sync.socket.close(None).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn fresh_sync_connection_delivers_own_online_presence_after_welcome() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut browser = a.sign_in(DAVID).await;

    let before: api::PresenceList = parse(
        &browser
            .send(get(&format!("/api/v1/presence?ids={DAVID}")))
            .await,
    );
    assert_eq!(
        before
            .presences
            .iter()
            .map(|row| row.presence)
            .collect::<Vec<_>>(),
        [api::Presence::Offline],
        "before /api/v1/sync establishes a lease, REST reports offline"
    );

    let mut sync = Sync::connect(addr, &browser.cookie_header(), &[]).await;
    sync.welcome().await;

    let event = tokio::time::timeout(
        Duration::from_secs(2),
        sync.until(
            |event| {
                matches!(
                    &event.payload,
                    api::SyncPayload::Presence(row)
                        if row.user_id == DAVID && row.presence == api::Presence::Online
                )
            },
            |_| false,
        ),
    )
    .await
    .expect("fresh sync connection must receive its own online presence transition");
    assert_eq!(event.topic, "user");

    let after: api::PresenceList = parse(
        &browser
            .send(get(&format!("/api/v1/presence?ids={DAVID}")))
            .await,
    );
    assert_eq!(
        after
            .presences
            .iter()
            .map(|row| row.presence)
            .collect::<Vec<_>>(),
        [api::Presence::Online],
        "after welcome, REST reflects the established lease"
    );

    close_device(&a, sync, 0).await;
    server.abort();
}

#[tokio::test]
async fn sync_heartbeat_and_close_each_use_one_transaction_for_three_rooms() {
    let Some(a) = app(true).await else { return };
    let a = a.without_job_runner().await;
    let (addr, server) = serve(&a).await;
    let mut sync = device(&a, addr).await;
    let rooms = [HQ, ALL_TALK, DIRECT_DAVID_JASON];
    for room in rooms {
        sync.send(json!({"t":"present","room":room})).await;
    }
    processed(&mut sync).await;
    a.booted.app.broadcasts.settle_sync().await;
    let transactions = |log: &std::sync::Mutex<Vec<String>>| {
        log.lock()
            .unwrap()
            .iter()
            .filter(|sql| sql.starts_with("BEGIN IMMEDIATE"))
            .count()
    };
    let hb = a.db().capture_queries();
    heartbeat(&mut sync, true).await;
    a.db().stop_capturing_queries();
    for room in rooms {
        assert_eq!(davids_membership(&a, room).await, Some((None, 1)));
    }
    let close = a.db().capture_queries();
    close_device(&a, sync, 0).await;
    a.db().stop_capturing_queries();
    for room in rooms {
        assert_eq!(davids_membership(&a, room).await, Some((None, 0)));
    }
    server.abort();
    // close_device also submits one empty writer transaction as a completion barrier.
    assert_eq!([transactions(&hb), transactions(&close) - 1], [1, 1]);
}

#[tokio::test]
async fn sync_sidebar_fanout_matches_rest_with_bounded_queries() {
    let Some(a) = TestApp::boot_frozen().await else {
        return;
    };
    let a = a.without_job_runner().await;
    let (addr, server) = serve(&a).await;
    let mut viewers = Vec::new();
    for user in [DAVID, JASON, KEVIN] {
        let browser = a.sign_in(user).await;
        let mut sync = Sync::connect(addr, &browser.cookie_header(), &[]).await;
        sync.welcome().await;
        viewers.push((browser, sync));
    }
    a.db()
        .write(|tx| {
            tx.conn().execute(
            "UPDATE memberships SET unread_at='2026-02-28 08:07:00' WHERE room_id=? AND user_id=?",
            [ALL_TALK, DAVID],
        )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut counts = Vec::new();
    for (room, members) in [(HQ, 3), (DIRECT_DAVID_JASON, 2), (ALL_TALK, 2)] {
        a.booted.app.broadcasts.settle_sync().await;
        let queries = a.db().capture_read_queries();
        a.booted.app.broadcasts.sync_management_sidebar_rows(room);
        a.booted.app.broadcasts.settle_sync().await;
        a.db().stop_capturing_read_queries();
        counts.push(
            queries
                .lock()
                .unwrap()
                .iter()
                .filter(|sql| sql.starts_with("SELECT") || sql.starts_with("WITH"))
                .count(),
        );
        for (browser, sync) in &mut viewers[..members] {
            let sidebar: api::Sidebar = parse(&browser.send(get("/api/v1/sidebar")).await);
            let mut expected = sidebar
                .rows
                .into_iter()
                .find(|row| row.room.id == room)
                .unwrap();
            if room == ALL_TALK {
                assert_eq!(
                    expected.unread_count > 0,
                    expected.membership.user_id == DAVID
                );
            }
            expected.refresh_room = Some(true);
            let event = sync
                .until(
                    |event| {
                        matches!(&event.payload, api::SyncPayload::SidebarRowUpserted(row)
                    if row.room.id == room && row.refresh_room == Some(true))
                    },
                    |_| false,
                )
                .await;
            assert_eq!(
                event.payload,
                api::SyncPayload::SidebarRowUpserted(expected)
            );
        }
    }
    server.abort();
    // However many viewers there are: the counts read members, blocks, pings and, when someone has
    // unread messages, the room's newest ones, each once for everybody.
    assert_eq!(counts, [6, 8, 7], "HQ, direct and All Talk queries");
}

#[tokio::test]
async fn an_invisible_person_connecting_or_leaving_publishes_nothing() {
    let Some(a) = app(true).await else { return };
    let mut browser = a.sign_in(DAVID).await;
    let reply = browser
        .write(json_body(
            Method::PATCH,
            "/api/v1/settings/status",
            &json!({
                "presenceSetting": "invisible", "customStatusText": "", "customStatusEmoji": "",
            }),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let (addr, server) = serve(&a).await;
    let mut observer = Observer::open(&a, addr).await;
    let mut only = device(&a, addr).await;
    heartbeat(&mut only, true).await;
    assert_eq!(observer.sequence(&a).await, [], "connected");
    heartbeat(&mut only, false).await;
    assert_eq!(observer.sequence(&a).await, [], "away");
    close_device(&a, only, 0).await;
    assert_eq!(observer.sequence(&a).await, [], "closed");

    let mut lost = device(&a, addr).await;
    heartbeat(&mut lost, true).await;
    let pruned = a
        .db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE workspace_presence_leases SET expires_at=? WHERE user_id=?",
                rusqlite::params![tx.now().ago(jiff::SignedDuration::from_secs(1)), DAVID],
            )?;
            campfire_db::WorkspacePresenceLease::prune(tx, 100)
        })
        .await
        .unwrap();
    assert_eq!(pruned, 1);
    assert_eq!(observer.sequence(&a).await, [], "lost");
    heartbeat(&mut lost, true).await;
    a.db()
        .write(|tx| {
            for session in campfire_db::Session::for_user(tx.conn(), DAVID)? {
                session.destroy(tx)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(observer.sequence(&a).await, [], "signed out");
    server.abort();
}
