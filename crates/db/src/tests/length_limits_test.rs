//! The lengths names, descriptions and lists may have, on create and on update. Rows stored before
//! a limit existed stay usable.
use super::*;
use crate::models::agent::PROVIDER_LIMIT;
use crate::models::agent_credential;
use crate::models::boost::SHORTCODE_LIMIT;
use crate::models::calendar_event::changes::EventChanges;
use crate::models::calendar_event::{DESCRIPTION_LIMIT, TITLE_LIMIT, recurrence};
use crate::models::channel_thread::{checked_tag_names, normalize_tag_names};
use crate::models::personal_agents::{ACCESS_ROOM_LIMIT, Access};
use crate::models::poll::ballot;
use crate::models::search_query::SearchQuery;
use crate::models::user::{BIO_LIMIT, EMAIL_ADDRESS_LIMIT, NAME_LIMIT};
use crate::models::work_handoff::normalize_list;
use crate::models::{room, room::Room};
use crate::{
    Agent, AgentChanges, AgentCredential, Boost, CalendarEvent, Error, HandoffPackage,
    MessageChanges, NewCalendarEvent, NewUser, NewWorkHandoff, RoomType, Search, Timestamp, User,
    UserChanges, WorkHandoff,
};
use rusqlite::params;
use serde_json::json;

fn invalid<T: std::fmt::Debug>(result: Result<T>) -> crate::Errors {
    match result {
        Err(Error::RecordInvalid(errors)) => errors,
        other => panic!("expected a validation error, got {other:?}"),
    }
}

#[test]
fn a_new_user_has_a_bounded_name_bio_and_email_address() {
    let t = TestDb::new();
    let user = |name: usize, bio: usize, email: usize| NewUser {
        name: "é".repeat(name),
        bio: Some("b".repeat(bio)),
        email_address: Some(format!("{}@a.test", "e".repeat(email - 7))),
        ..Default::default()
    };
    t.write(move |tx| {
        User::create(tx, user(NAME_LIMIT, BIO_LIMIT, EMAIL_ADDRESS_LIMIT))?;
        for (attributes, field) in [
            (user(NAME_LIMIT + 1, 1, 20), "name"),
            (user(1, BIO_LIMIT + 1, 20), "bio"),
            (user(1, 1, EMAIL_ADDRESS_LIMIT + 1), "email_address"),
        ] {
            let errors = invalid(User::create(tx, attributes.clone()));
            assert_eq!(errors.0.len(), 1, "{errors:?}");
            assert!(errors.on(field)[0].starts_with("is too long"), "{field}");
            invalid(User::create_bot_with_attributes(tx, attributes, None));
        }
        Ok(())
    });
}

#[test]
fn a_user_update_refuses_longer_texts_but_keeps_ones_already_stored() {
    let t = TestDb::new();
    let long = "n".repeat(NAME_LIMIT + 50);
    let name = |name: &str| UserChanges {
        name: Some(name.into()),
        ..Default::default()
    };
    t.write(move |tx| {
        let mut david = User::find(tx.conn(), id("david"))?;
        assert_eq!(
            invalid(david.update(tx, name(&long))).on("name"),
            ["is too long (maximum is 100 characters)"]
        );
        invalid(david.update(
            tx,
            UserChanges {
                bio: Some(Some("b".repeat(BIO_LIMIT + 1))),
                ..Default::default()
            },
        ));

        tx.conn().execute(
            "UPDATE users SET name=?, email_address=? WHERE id=?",
            params![long, format!("{}@a.test", "e".repeat(300)), david.id],
        )?;
        // Unchanged, other fields, and shorter all save; longer doesn't.
        david.update(tx, name(&long))?;
        david.update(
            tx,
            UserChanges {
                bio: Some(Some("Short".into())),
                ..Default::default()
            },
        )?;
        invalid(david.update(tx, name(&format!("{long}n"))));
        david.update(tx, name(&long[1..]))?;
        david.deactivate(tx)?;
        assert_eq!(User::find(tx.conn(), david.id)?.name, long[1..]);
        Ok(())
    });
}

#[test]
fn agent_labels_and_credential_names_are_bounded() {
    let t = TestDb::new();
    let long = "x".repeat(PROVIDER_LIMIT + 1);
    t.write(move |tx| {
        let mut agent = Agent::find(tx.conn(), id("bender_agent"))?.unwrap();
        for (field, changes) in [
            (
                "provider",
                AgentChanges {
                    provider: Some(Some(long.clone())),
                    ..Default::default()
                },
            ),
            (
                "runtime",
                AgentChanges {
                    runtime: Some(Some(long.clone())),
                    ..Default::default()
                },
            ),
        ] {
            let errors = invalid(agent.update(tx, changes));
            assert_eq!(
                errors.on(field),
                ["is too long (maximum is 100 characters)"]
            );
        }
        tx.conn().execute(
            "UPDATE agents SET provider=? WHERE id=?",
            params![long, agent.id],
        )?;
        agent.update(
            tx,
            AgentChanges {
                description: Some(Some("Still editable".into())),
                ..Default::default()
            },
        )?;

        let name = "t".repeat(agent_credential::NAME_LIMIT + 1);
        let errors = invalid(AgentCredential::create_with_secret(
            tx,
            agent.id,
            &name,
            id("david"),
            None,
        ));
        assert!(errors.on("name")[0].starts_with("is too long"));
        let (mut stored, _) =
            AgentCredential::create_with_secret(tx, agent.id, "CI", id("david"), None)?;
        tx.conn().execute(
            "UPDATE agent_credentials SET name=? WHERE id=?",
            params![name, stored.id],
        )?;
        stored = AgentCredential::find(tx.conn(), stored.id)?.unwrap();
        stored.revoke(tx)
    });
}

#[test]
fn a_query_past_the_limit_is_read_only_up_to_it() {
    let raw = "has:pin ".repeat(10_000);
    let query = SearchQuery::parse_extended(&raw);
    assert!(SearchQuery::too_long(&query.raw));
    assert!(query.chips.len() <= SearchQuery::MAX_CHARS / "has:pin ".len() + 1);

    let raw = "é".repeat(SearchQuery::MAX_CHARS);
    assert!(!SearchQuery::too_long(&raw));
    assert_eq!(SearchQuery::parse(&raw).text, raw);
    assert!(SearchQuery::too_long(&format!("{raw}é")));

    let t = TestDb::new();
    t.write(move |tx| {
        Search::record(tx, id("david"), &raw)?;
        let errors = invalid(Search::record(tx, id("david"), &format!("{raw}é")));
        assert_eq!(
            errors.on("query"),
            ["is too long (maximum is 500 characters)"]
        );
        Ok(())
    });
}

#[test]
fn an_agent_access_choice_lists_each_room_and_capability_once() {
    let access = Access::new(
        [3, 1, 3, 2, 1].repeat(1000),
        vec!["react".to_string(), "read_messages".into(), "react".into()],
    )
    .unwrap();
    assert_eq!(
        access.audit_details(),
        serde_json::json!({"room_ids": [1, 2, 3], "capabilities": ["react", "read_messages"]})
    );

    Access::new((0..ACCESS_ROOM_LIMIT as i64).collect(), vec![]).unwrap();
    let errors = invalid(Access::new(
        (0..=ACCESS_ROOM_LIMIT as i64).collect(),
        vec!["fizzy".into()],
    ));
    assert_eq!(
        errors.on("room_ids"),
        ["has too many rooms (maximum is 1000)"]
    );
    assert_eq!(
        errors.on("capabilities"),
        ["is not available to personal agents"]
    );
}

#[test]
fn a_tag_list_is_read_only_as_far_as_its_limit_needs() {
    let names: Vec<String> = (0..10_000).map(|n| format!("tag-{n}")).collect();
    assert_eq!(normalize_tag_names(&names), names[..50]);
    assert_eq!(
        invalid(checked_tag_names(&names)).on("tags"),
        ["are limited to 5 per post"]
    );
    assert_eq!(
        invalid(checked_tag_names(&["t".repeat(31)])).on("tags"),
        ["must be at most 30 characters"]
    );
    let repeated: Vec<String> = (0..10_000).map(|n| format!(" Tag-{} ", n % 5)).collect();
    assert_eq!(
        checked_tag_names(&repeated).unwrap(),
        ["tag-0", "tag-1", "tag-2", "tag-3", "tag-4"]
    );
}

#[test]
fn a_handoff_list_is_read_only_as_far_as_its_limit_needs() {
    let links: Vec<String> = (0..10_000)
        .map(|n| format!("https://example.test/{n}"))
        .collect();
    assert_eq!(normalize_list(&json!(links)), links[..11]);
    assert_eq!(normalize_list(&json!(links.join("\n"))), links[..11]);

    let package = |summary: &str, links: serde_json::Value| HandoffPackage {
        summary: summary.into(),
        links,
        open_questions: json!(["Who signs off?", " Who signs off? "]),
    };
    let checked = package("Done", json!(links[..10])).checked().unwrap();
    assert_eq!(checked.links, json!(links[..10]));
    assert_eq!(checked.open_questions, json!(["Who signs off?"]));
    let errors = invalid(package(&"s".repeat(2_001), json!(links)).checked());
    assert_eq!(
        errors.on("summary"),
        ["is too long (maximum is 2000 characters)"]
    );
    assert_eq!(errors.on("links"), ["are limited to 10 per handoff"]);
    let long = json!([format!("https://example.test/{}", "p".repeat(500))]);
    assert_eq!(
        invalid(package("Done", long.clone()).checked()).on("links"),
        ["must be at most 500 characters each"]
    );

    let t = TestDb::new();
    t.write(move |tx| {
        let errors = invalid(WorkHandoff::create(
            tx,
            NewWorkHandoff {
                channel_thread_id: 0,
                sender_id: id("david"),
                receiver_agent_id: id("bender_agent"),
                summary: "Done".into(),
                links: long,
                open_questions: json!(vec!["q".repeat(501)]),
            },
        ));
        for field in ["links", "open_questions"] {
            assert_eq!(errors.on(field), ["must be at most 500 characters each"]);
        }
        Ok(())
    });
}

#[test]
fn a_ballot_names_no_more_options_than_a_poll_can_have() {
    assert_eq!(ballot(&[3, 1, 3, 2, 1].repeat(1_000)).unwrap(), [3, 1, 2]);
    assert!(ballot(&(0..10).collect::<Vec<_>>()).is_some());
    assert!(ballot(&(0..11).collect::<Vec<_>>()).is_none());
}

#[test]
fn a_boost_is_a_few_characters_or_a_shortcode() {
    let t = TestDb::new();
    t.write(move |tx| {
        let shortcode = format!(":{}:", "a".repeat(SHORTCODE_LIMIT));
        for content in ["👩‍❤️‍💋‍👨", "sixteen letters!", ":+1:", shortcode.as_str()]
        {
            Boost::create(tx, id("first"), id("jason"), content)?;
        }
        for content in [
            "seventeen letters",
            ":not a shortcode, long:",
            &format!(":{}:", "a".repeat(SHORTCODE_LIMIT + 1)),
        ] {
            let errors = invalid(Boost::create(tx, id("first"), id("jason"), content));
            assert_eq!(
                errors.on("content"),
                ["is too long (maximum is 16 characters)"]
            );
        }
        Ok(())
    });
}

#[test]
fn every_kind_of_room_has_a_bounded_name() {
    let t = TestDb::new();
    let name = "é".repeat(room::NAME_LIMIT);
    t.write(move |tx| {
        let long = format!("{name}é");
        for kind in [
            RoomType::Open,
            RoomType::Closed,
            RoomType::Board,
            RoomType::Voice,
        ] {
            let members = [id("david")];
            Room::create_for(tx, kind, Some(&name), id("david"), &members)?;
            let errors = invalid(Room::create_for(
                tx,
                kind,
                Some(&long),
                id("david"),
                &members,
            ));
            assert_eq!(
                errors.on("name"),
                ["is too long (maximum is 100 characters)"]
            );
        }

        let mut room = Room::find(tx.conn(), id("designers"))?;
        invalid(room.update(tx, Some(Some(&long)), None));
        let stored = format!("{long}é");
        tx.conn().execute(
            "UPDATE rooms SET name=? WHERE id=?",
            params![stored, room.id],
        )?;
        room.reload(tx.conn())?;
        // The stored name stays while other things change, and may get shorter but not longer.
        room.update(tx, Some(Some(&stored)), Some(RoomType::Open))?;
        invalid(room.update(tx, Some(Some(&format!("{stored}é"))), None));
        room.update(tx, Some(Some(&long)), None)?;
        assert_eq!(room.name, Some(long));
        Ok(())
    });
}

fn event(title: usize, description: usize) -> NewCalendarEvent {
    NewCalendarEvent {
        room_id: id("designers"),
        organizer_id: id("david"),
        title: "é".repeat(title),
        description: Some("d".repeat(description)),
        starts_at: Timestamp::parse_db("2026-09-22 12:00:00"),
        time_zone: "UTC".into(),
        ..Default::default()
    }
}

#[test]
fn an_event_has_a_bounded_title_and_description() {
    let t = TestDb::new();
    t.write(move |tx| {
        let created = CalendarEvent::create(tx, event(TITLE_LIMIT, DESCRIPTION_LIMIT))?;
        for (attributes, field) in [
            (event(TITLE_LIMIT + 1, 1), "title"),
            (event(1, DESCRIPTION_LIMIT + 1), "description"),
        ] {
            let edit = EventChanges {
                title: Some(attributes.title.clone()),
                description: Some(attributes.description.clone()),
                ..Default::default()
            };
            for errors in [
                invalid(CalendarEvent::create(tx, attributes)),
                invalid(CalendarEvent::update(tx, created.id, edit.clone())),
                invalid(CalendarEvent::update_with_scope(
                    tx,
                    created.id,
                    edit,
                    "this_event",
                    None,
                )),
            ] {
                assert_eq!(errors.0.len(), 1, "{errors:?}");
                assert!(errors.on(field)[0].starts_with("is too long"), "{field}");
            }
        }

        // An event stored before the limits can still move, get a Meet link and be cancelled.
        let long = event(TITLE_LIMIT + 9, DESCRIPTION_LIMIT + 9);
        tx.conn().execute(
            "UPDATE events SET title=?, description=? WHERE id=?",
            params![long.title, long.description, created.id],
        )?;
        let edit = EventChanges {
            title: Some(long.title),
            description: Some(long.description),
            starts_at: Some(Timestamp::parse_db("2026-09-23 12:00:00")),
            ..Default::default()
        };
        assert!(CalendarEvent::update_with_scope(
            tx,
            created.id,
            edit,
            "this_event",
            None
        )?);
        CalendarEvent::save_meet_link(tx, created.id, Some("https://meet.test/a".into()))?;
        CalendarEvent::cancel_with_scope(tx, created.id, "this_event", None)?;
        Ok(())
    });
}

#[test]
fn a_repeating_event_is_expanded_only_within_its_year() {
    let start = Timestamp::parse_db("2026-09-22 12:00:00");
    let far = Some("9999-12-31".parse().unwrap());
    assert_eq!(
        recurrence::slots(start, None, "UTC", "daily", far).len(),
        400
    );

    let t = TestDb::new();
    let errors = |until: &str| {
        let attributes = NewCalendarEvent {
            recurrence_rule: Some("daily".into()),
            recurrence_until: Some(until.parse().unwrap()),
            ..event(5, 5)
        };
        t.read(move |conn| CalendarEvent::validate(conn, &attributes))
            .on("recurrence_until")
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    // The count is only worked out for a range that is allowed.
    assert_eq!(
        errors("9999-12-31"),
        ["must be at most one year after the start date"]
    );
    assert_eq!(errors("2026-09-22"), ["must be after the start date"]);
    assert_eq!(
        errors("2027-09-22"),
        ["would create 366 occurrences (maximum 52); pick an earlier end date"]
    );
}

#[test]
fn a_message_edit_adds_no_more_drive_files_than_a_message_can_have() {
    let mut ids = vec!["kept".to_string()];
    let added = (0..1_000).map(|n| format!("file-{}", n % 500)).collect();
    crate::models::message::add_drive_file_ids(&mut ids, added);
    assert_eq!(ids.len(), 11);
    assert_eq!(ids[..3], ["kept", "file-0", "file-1"]);

    let t = TestDb::new();
    t.write(move |tx| {
        let mut message = crate::Message::find(tx.conn(), id("first"))?;
        let errors = invalid(message.update(
            tx,
            MessageChanges {
                add_drive_file_ids: (0..1_000).map(|n| format!("drive-file-{n}")).collect(),
                ..Default::default()
            },
        ));
        assert_eq!(
            errors.on("drive_attachments"),
            ["are limited to 10 per message"]
        );
        Ok(())
    });
}

#[test]
fn a_workspace_name_is_limited_and_a_stored_longer_one_can_stay() {
    let t = TestDb::new();
    let long = "w".repeat(101);
    t.write(move |tx| {
        let mut account = crate::Account::first_in(tx)?;
        let refused = invalid(account.update(tx, Some(&long), None, None));
        assert_eq!(
            refused.on("name"),
            ["is too long (maximum is 100 characters)"]
        );
        tx.conn()
            .execute("UPDATE accounts SET name=?", [long.clone()])?;
        account.reload(tx.conn())?;
        account.update(tx, Some(&long), Some(Some("a {}")), None)?;
        account.update(tx, Some(&"w".repeat(100)), None, None)
    });
}
