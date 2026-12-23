//! app/services/activity_items/recorder.rb. Known sources authorize recipients;
//! the board opener caller may bypass the source check after authorizing its roster.
use crate::sql::CachedStatements;
use crate::{ActivityItem, Error, Message, Result, Tx, User, WorkThreadEvent};
use rusqlite::params;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy)]
pub enum ActivitySource {
    Message(i64),
    WorkThreadEvent(i64),
    BoardSlaNudge(i64),
    SavedItem(i64),
    CalendarEvent(i64),
    HuddleGrant(i64),
    AgentApproval(i64),
    AgentBudgetNotice(i64),
    ScheduledMessage(i64),
    Session(i64),
    TwoFactorCredential(i64),
}

impl ActivityItem {
    /// Board creation has already authorized its roster and persisted this opener in
    /// the same transaction. Reuse those snapshots instead of reloading them per user.
    pub(crate) fn record_authorized_board_opener(
        tx: &mut Tx<'_>,
        user: &User,
        message: &crate::Message,
        ignored: bool,
    ) -> Result<Option<Self>> {
        if !user.is_active() || user.is_bot() || message.creator_id == user.id {
            return Ok(None);
        }
        let item = if ignored {
            None
        } else {
            Self::record_visible_for_recipient(
                tx,
                user.id,
                "Message",
                message.id,
                message.thread_id,
                "thread_activity",
                Some(user),
                false,
            )?
        };
        Self::publish_recording_for_user(
            tx,
            user,
            &super::ActivityItemRecorded {
                id: item.as_ref().map_or(0, |item| item.id),
                user_id: user.id,
                room_id: Some(message.room_id),
                source_type: "Message".into(),
                source_id: message.id,
            },
        );
        Ok(item)
    }

    /// Rails-compatible entry point, including the merged WS11 budget-notice reader.
    pub fn record(
        tx: &mut Tx<'_>,
        user_id: i64,
        source: ActivitySource,
        event_type: &str,
        skip_source_check: bool,
    ) -> Result<Option<Self>> {
        let event_type = super::ActivityEventType::parse(event_type)?;
        let authorization = if skip_source_check {
            super::SourceAuthorization::CallerAuthorized
        } else {
            super::SourceAuthorization::SourceRecipients
        };
        Self::record_typed(tx, user_id, source, event_type, authorization)
    }

    pub fn record_typed(
        tx: &mut Tx<'_>,
        user_id: i64,
        source: ActivitySource,
        event_type: super::ActivityEventType,
        authorization: super::SourceAuthorization,
    ) -> Result<Option<Self>> {
        let Some(facts) = source_facts(
            tx,
            source,
            authorization,
            Some(&PersistedBudgetNoticeReader),
        )?
        else {
            return Ok(None);
        };
        Self::record_for_current_recipient(tx, user_id, &facts, event_type, authorization)
    }

    pub fn record_with_budget_notice_reader(
        tx: &mut Tx<'_>,
        user_id: i64,
        source: ActivitySource,
        event_type: super::ActivityEventType,
        authorization: super::SourceAuthorization,
        reader: &dyn super::AgentBudgetNoticeActivityReader,
    ) -> Result<Option<Self>> {
        let Some(facts) = source_facts(tx, source, authorization, Some(reader))? else {
            return Ok(None);
        };
        Self::record_for_current_recipient(tx, user_id, &facts, event_type, authorization)
    }

    /// An owning domain may expose another persisted polymorphic source. Source policy
    /// is explicit; a room association alone never authorizes an unknown source.
    pub fn record_from_source(
        tx: &mut Tx<'_>,
        user_id: i64,
        source: &dyn super::ActivityRecordingSource,
        event_type: super::ActivityEventType,
        authorization: super::SourceAuthorization,
    ) -> Result<Option<Self>> {
        let Some(facts) = source.recording_facts(tx.conn())? else {
            return Ok(None);
        };
        Self::record_for_current_recipient(tx, user_id, &facts, event_type, authorization)
    }

    /// Batch source authorization, active-human facts and ungrouped items in this
    /// writer transaction.
    /// Returned items follow the requested recipient order, including idempotent repeats.
    /// Owning-domain writers keep their own callback/failure boundaries.
    pub fn record_source_for_recipients(
        tx: &mut Tx<'_>,
        recipient_ids: &[i64],
        source: &dyn super::ActivityRecordingSource,
        event_type: super::ActivityEventType,
        authorization: super::SourceAuthorization,
    ) -> Result<Vec<Self>> {
        let Some(facts) = source.recording_facts(tx.conn())? else {
            return Ok(Vec::new());
        };
        let users = User::where_ids(tx.conn(), recipient_ids)?
            .into_iter()
            .map(|user| (user.id, user))
            .collect::<HashMap<_, _>>();
        let recipients = recipient_ids
            .iter()
            .filter_map(|id| users.get(id))
            .filter(|user| Self::can_record_for_recipient(user, &facts, authorization))
            .collect::<Vec<_>>();
        // Personal write policy and grouped thread rows need each recipient's current state.
        if !matches!(
            facts.source_type,
            "Message" | "WorkThreadEvent" | "BoardSlaNudge"
        ) {
            return Self::record_ungrouped_for_recipients(tx, &recipients, &facts, event_type);
        }
        let mut items = Vec::new();
        for user in recipients {
            if let Some(item) =
                Self::record_with_facts(tx, user, &facts, event_type, authorization)?
            {
                items.push(item);
            }
        }
        Ok(items)
    }

    fn record_ungrouped_for_recipients(
        tx: &mut Tx<'_>,
        recipients: &[&User],
        facts: &super::ActivityRecordingFacts,
        event_type: super::ActivityEventType,
    ) -> Result<Vec<Self>> {
        if recipients.is_empty() {
            return Ok(Vec::new());
        }
        let rows = serde_json::json!(
            recipients
                .iter()
                .map(|user| (user.id, tx.now().to_db(), tx.now().to_db()))
                .collect::<Vec<_>>()
        )
        .to_string();
        let mut inserted = crate::sql::query_all(
            tx.conn(),
            "INSERT INTO activity_items(user_id,source_type,source_id,event_type,created_at,updated_at) SELECT json_extract(value,'$[0]'),?2,?3,?4,json_extract(value,'$[1]'),json_extract(value,'$[2]') FROM json_each(?1) WHERE true ORDER BY key ON CONFLICT(user_id,source_type,source_id) DO NOTHING RETURNING user_id",
            params![rows, facts.source_type, facts.source_id, event_type.as_str()],
            |row| row.get::<_, i64>(0),
        )?
        .into_iter()
        .collect::<HashSet<_>>();
        let saved = crate::sql::query_all(
            tx.conn(),
            "SELECT * FROM activity_items WHERE source_type=?2 AND source_id=?3 AND user_id IN (SELECT json_extract(value,'$[0]') FROM json_each(?1))",
            params![rows, facts.source_type, facts.source_id],
            Self::from_row,
        )?
        .into_iter()
        .map(|item| (item.user_id, item))
        .collect::<HashMap<_, _>>();
        let mut items = Vec::with_capacity(recipients.len());
        for user in recipients {
            let item = saved
                .get(&user.id)
                .ok_or(Error::RecordNotFound("ActivityItem"))?;
            if inserted.remove(&user.id) {
                Self::broadcast_item_for_user(tx, user, item)?;
            }
            items.push(item.clone());
        }
        Ok(items)
    }

    fn can_record_for_recipient(
        user: &User,
        facts: &super::ActivityRecordingFacts,
        authorization: super::SourceAuthorization,
    ) -> bool {
        user.is_active()
            && !user.is_bot()
            && facts.creator_id != Some(user.id)
            && (authorization == super::SourceAuthorization::CallerAuthorized
                || facts.recipient_ids.contains(&user.id))
    }

    fn record_for_current_recipient(
        tx: &mut Tx<'_>,
        user_id: i64,
        facts: &super::ActivityRecordingFacts,
        event_type: super::ActivityEventType,
        authorization: super::SourceAuthorization,
    ) -> Result<Option<Self>> {
        let Some(user) = User::find_by_id(tx.conn(), user_id)? else {
            return Ok(None);
        };
        Self::record_with_facts(tx, &user, facts, event_type, authorization)
    }

    /// Records a message for its authorized candidates, optionally already marked read for one who
    /// is live-connected and caught up on the root message. A group mention can bring a whole
    /// room, so what they share is read once.
    pub(crate) fn record_message_for_recipients(
        tx: &mut Tx<'_>,
        message: &Message,
        candidates: &[super::message_recorder::MessageCandidate],
    ) -> Result<Vec<Self>> {
        let mut items = Vec::new();
        if candidates.is_empty() {
            return Ok(items);
        }
        let authorization = super::SourceAuthorization::CallerAuthorized;
        let Some(facts) = source_facts(
            tx,
            ActivitySource::Message(message.id),
            authorization,
            Some(&PersistedBudgetNoticeReader),
        )?
        else {
            return Ok(items);
        };
        let ids: Vec<i64> = candidates
            .iter()
            .map(|candidate| candidate.user_id)
            .collect();
        let users: HashMap<i64, User> = User::where_ids(tx.conn(), &ids)?
            .into_iter()
            .map(|user| (user.id, user))
            .collect();
        let ignoring: HashSet<i64> =
            super::super::ignore_policy::blockers_of(tx.conn(), message.creator_id)?
                .into_iter()
                .collect();
        for candidate in candidates {
            let event_type = super::ActivityEventType::parse(candidate.event_type)?;
            let Some(user) = users
                .get(&candidate.user_id)
                .filter(|user| Self::can_record_for_recipient(user, &facts, authorization))
            else {
                continue;
            };
            let item = if ignoring.contains(&user.id) {
                None
            } else {
                Self::record_visible_for_recipient(
                    tx,
                    user.id,
                    facts.source_type,
                    facts.source_id,
                    facts.thread_id,
                    event_type.as_str(),
                    Some(user),
                    candidate.already_read,
                )?
            };
            Self::publish_recording_for_user(
                tx,
                user,
                &super::ActivityItemRecorded {
                    id: item.as_ref().map_or(0, |item| item.id),
                    user_id: user.id,
                    room_id: Some(message.room_id),
                    source_type: facts.source_type.into(),
                    source_id: facts.source_id,
                },
            );
            items.extend(item);
        }
        Ok(items)
    }

    fn record_with_facts(
        tx: &mut Tx<'_>,
        user: &User,
        facts: &super::ActivityRecordingFacts,
        event_type: super::ActivityEventType,
        authorization: super::SourceAuthorization,
    ) -> Result<Option<Self>> {
        if !Self::can_record_for_recipient(user, facts, authorization) {
            return Ok(None);
        }
        // Only these two Rails classes participate in grouping, even for custom readers.
        let thread = facts
            .thread_id
            .filter(|_| matches!(facts.source_type, "Message" | "WorkThreadEvent"));
        Self::record_authorized_with_recipient(
            tx,
            user.id,
            facts.source_type,
            facts.source_id,
            thread,
            event_type.as_str(),
            Some(user),
            false,
        )
    }

    /// WorkThreadEvent fanout keeps its authorized recipient snapshot for recording.
    /// Its recipients commit separately: broadcast eligibility must read current status.
    pub(crate) fn record_authorized_work_event(
        tx: &mut Tx<'_>,
        user: &User,
        event: &WorkThreadEvent,
        event_type: &str,
    ) -> Result<Option<Self>> {
        if !super::EVENT_TYPES.contains(&event_type) {
            return Err(Error::Other(format!(
                "Unknown activity event type: {event_type}"
            )));
        }
        if !user.is_active() || user.is_bot() {
            return Ok(None);
        }
        Self::record_authorized_with_recipient(
            tx,
            user.id,
            "WorkThreadEvent",
            event.id,
            Some(event.channel_thread_id),
            event_type,
            None,
            false,
        )
    }

    /// The newly claimed nudge authorizes its sole recipient; reuse the reviewed recorder.
    pub(crate) fn record_board_sla_nudge(
        tx: &mut Tx<'_>,
        nudge: &crate::BoardSlaNudge,
    ) -> Result<Option<Self>> {
        let Some(user) = User::find_by_id(tx.conn(), nudge.recipient_id)? else {
            return Ok(None);
        };
        Self::record_board_sla_nudge_for_recipient(tx, nudge, &user)
    }

    pub(crate) fn record_board_sla_nudge_for_recipient(
        tx: &mut Tx<'_>,
        nudge: &crate::BoardSlaNudge,
        user: &User,
    ) -> Result<Option<Self>> {
        if !user.is_active() || user.is_bot() {
            return Ok(None);
        }
        Self::record_authorized_with_recipient(
            tx,
            user.id,
            "BoardSlaNudge",
            nudge.id,
            None,
            "work_sla",
            Some(user),
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record_authorized_with_recipient(
        tx: &mut Tx<'_>,
        user_id: i64,
        source_type: &str,
        source_id: i64,
        thread_id: Option<i64>,
        event_type: &str,
        recipient: Option<&User>,
        already_read: bool,
    ) -> Result<Option<Self>> {
        let facts = match source_type {
            "Message" => crate::sql::query_one(
                tx.conn(),
                "SELECT creator_id,room_id FROM messages WHERE id=?",
                [source_id],
                |row| Ok((row.get::<_, Option<i64>>(0)?, Some(row.get::<_, i64>(1)?))),
            )?,
            "WorkThreadEvent" => crate::sql::query_one(
                tx.conn(),
                "SELECT actor_id FROM work_thread_events WHERE id=?",
                [source_id],
                |row| Ok((row.get::<_, Option<i64>>(0)?, None)),
            )?,
            "BoardSlaNudge" => crate::sql::query_one(
                tx.conn(),
                "SELECT t.creator_id FROM board_sla_nudges n JOIN channel_threads t ON t.id=n.channel_thread_id WHERE n.id=?",
                [source_id],
                |row| Ok((row.get::<_, Option<i64>>(0)?, None)),
            )?,
            _ => {
                return Self::record_visible_for_recipient(
                    tx,
                    user_id,
                    source_type,
                    source_id,
                    thread_id,
                    event_type,
                    recipient,
                    already_read,
                );
            }
        };
        let Some((author, room_id)) = facts else {
            return Ok(None);
        };
        let ignored = author
            .map(|author| super::super::ignore_policy::ignored(tx.conn(), user_id, author))
            .transpose()?
            .unwrap_or(false);
        let item = if ignored {
            None
        } else {
            Self::record_visible_for_recipient(
                tx,
                user_id,
                source_type,
                source_id,
                thread_id,
                event_type,
                recipient,
                already_read,
            )?
        };
        Self::publish_recording(
            tx,
            &super::ActivityItemRecorded {
                id: item.as_ref().map_or(0, |item| item.id),
                user_id,
                room_id,
                source_type: source_type.into(),
                source_id,
            },
        )?;
        Ok(item)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_visible_for_recipient(
        tx: &mut Tx<'_>,
        user_id: i64,
        source_type: &str,
        source_id: i64,
        thread_id: Option<i64>,
        event_type: &str,
        recipient: Option<&User>,
        already_read: bool,
    ) -> Result<Option<Self>> {
        if let Some(thread_id) =
            thread_id.filter(|_| matches!(event_type, "thread_activity" | "work_update"))
        {
            let grouped = crate::sql::query_one(
                tx.conn(),
                "SELECT * FROM activity_items WHERE user_id=? AND handled_at IS NULL AND event_type=? AND ((source_type='Message' AND source_id IN (SELECT id FROM messages WHERE thread_id=?)) OR (source_type='WorkThreadEvent' AND source_id IN (SELECT id FROM work_thread_events WHERE channel_thread_id=?))) ORDER BY updated_at DESC,id DESC LIMIT 1",
                params![user_id, event_type, thread_id, thread_id],
                Self::from_row,
            )?;
            if let Some(before) = grouped {
                if before.source_type != source_type
                    || before.source_id != source_id
                    || before.read_at.is_some()
                    || before.updated_at != tx.now()
                {
                    tx.conn().execute("UPDATE activity_items SET source_type=?,source_id=?,read_at=NULL,updated_at=? WHERE id=?",params![source_type,source_id,tx.now(),before.id])?;
                }
                let item = Self::find(tx.conn(), before.id)?;
                // app/models/activity_item.rb: source/updated_at changes alone do not broadcast.
                // Policy-controlled sources publish their attempt separately, per I1.
                if before.read_at.is_some() {
                    Self::broadcast_recorded(tx, user_id, &item, recipient)?;
                }
                return Ok(Some(item));
            }
        }
        let read_at = already_read.then(|| tx.now());
        let inserted = tx.conn().execute_cached(
            "INSERT INTO activity_items(user_id,source_type,source_id,event_type,read_at,created_at,updated_at) VALUES (?,?,?,?,?,?,?) ON CONFLICT(user_id,source_type,source_id) DO NOTHING",
            params![user_id, source_type, source_id, event_type, read_at, tx.now(), tx.now()],
        )?;
        let item = Self::find_by_user_and_source(tx.conn(), user_id, source_type, source_id)?
            .ok_or(Error::RecordNotFound("ActivityItem"))?;
        if inserted == 1 {
            Self::broadcast_recorded(tx, user_id, &item, recipient)?;
        }
        Ok(Some(item))
    }

    pub(super) fn publish_recording(
        tx: &mut Tx<'_>,
        recorded: &super::ActivityItemRecorded,
    ) -> Result<()> {
        let Some(user) = User::find_by_id(tx.conn(), recorded.user_id)? else {
            return Ok(());
        };
        Self::publish_recording_for_user(tx, &user, recorded);
        Ok(())
    }

    fn publish_recording_for_user(
        tx: &mut Tx<'_>,
        user: &User,
        recorded: &super::ActivityItemRecorded,
    ) {
        if !user.is_active() || user.is_bot() {
            return;
        }
        // Classic cable broadcasts share the global sequence too. Both slots come from the
        // unfiltered recording attempt, including ignored actors and unchanged grouped rows.
        tx.broadcast_after_commit_once(&crate::broadcasts::Broadcast::Cable {
            stream: format!("user_{}_activity", recorded.user_id),
            payload: serde_json::json!({"activityItemId":recorded.id, "syncRecorded":true,
                "recordingSource":[recorded.source_type,recorded.source_id]}),
        });
        tx.broadcast_after_commit_once(recorded);
    }

    pub(super) fn broadcast_recorded(
        tx: &mut Tx<'_>,
        user_id: i64,
        item: &Self,
        recipient: Option<&User>,
    ) -> Result<()> {
        if matches!(
            item.source_type.as_str(),
            "Message" | "WorkThreadEvent" | "BoardSlaNudge"
        ) {
            return Ok(());
        }
        match recipient {
            Some(user) => Self::broadcast_item_for_user(tx, user, item),
            None => Self::broadcast_item(tx, user_id, item),
        }
    }
}

fn source_facts(
    tx: &Tx<'_>,
    source: ActivitySource,
    authorization: super::SourceAuthorization,
    budget_reader: Option<&dyn super::AgentBudgetNoticeActivityReader>,
) -> Result<Option<super::ActivityRecordingFacts>> {
    use super::{ActivityRecordingFacts as Facts, SourceAuthorization};
    let check = authorization == SourceAuthorization::SourceRecipients;
    let basic = |source_type, source_id, recipient_ids| Facts {
        source_type,
        source_id,
        creator_id: None,
        thread_id: None,
        recipient_ids,
    };
    let facts = match source {
        ActivitySource::Message(id) => {
            let Some(message) = crate::Message::find_by_id(tx.conn(), id)? else {
                return Ok(None);
            };
            let recipient_ids = if check {
                super::message_recorder::candidates(tx.conn(), tx.rich_text(), &message, tx.now())?
                    .recipients
                    .into_iter()
                    .map(|candidate| candidate.user_id)
                    .collect()
            } else {
                Vec::new()
            };
            Facts {
                source_type: "Message",
                source_id: id,
                creator_id: Some(message.creator_id),
                thread_id: message.thread_id,
                recipient_ids,
            }
        }
        ActivitySource::WorkThreadEvent(id) => {
            let Some(event) = WorkThreadEvent::find_by_id(tx.conn(), id)? else {
                return Ok(None);
            };
            Facts {
                source_type: "WorkThreadEvent",
                source_id: id,
                creator_id: event.actor_id,
                thread_id: Some(event.channel_thread_id),
                recipient_ids: if check {
                    event.recipient_user_ids(tx.conn())?
                } else {
                    Vec::new()
                },
            }
        }
        ActivitySource::BoardSlaNudge(id) => {
            let Some(nudge) = crate::BoardSlaNudge::find_by_id(tx.conn(), id)? else {
                return Ok(None);
            };
            basic("BoardSlaNudge", id, nudge.activity_recipient_ids().to_vec())
        }
        ActivitySource::HuddleGrant(id) => {
            let Some(grant) = crate::models::huddle_grant::HuddleGrant::find_by_id(tx.conn(), id)?
            else {
                return Ok(None);
            };
            basic(
                "HuddleGrant",
                id,
                if check {
                    grant.activity_recipient_ids(tx.conn())?
                } else {
                    Vec::new()
                },
            )
        }
        ActivitySource::AgentApproval(id) => {
            let Some(approval) = crate::AgentApproval::find(tx.conn(), id)? else {
                return Ok(None);
            };
            basic(
                "AgentApproval",
                id,
                if check {
                    approval.decider_ids(tx.conn())?
                } else {
                    Vec::new()
                },
            )
        }
        ActivitySource::AgentBudgetNotice(id) => {
            let reader = budget_reader.ok_or_else(|| {
                Error::Other("AgentBudgetNotice requires its owning-domain activity reader".into())
            })?;
            let Some(recipients) = reader.recording_recipient_ids(tx.conn(), id)? else {
                return Ok(None);
            };
            basic("AgentBudgetNotice", id, recipients)
        }
        // These Rails sources do not implement activity_recipient_ids. The generic
        // recorder needs CallerAuthorized; their owning writers retain their policy.
        source => {
            let (kind, id, sql) = match source {
                ActivitySource::SavedItem(id) => {
                    ("SavedItem", id, "SELECT 1 FROM saved_items WHERE id=?")
                }
                ActivitySource::CalendarEvent(id) => {
                    ("Event", id, "SELECT 1 FROM events WHERE id=?")
                }
                ActivitySource::ScheduledMessage(id) => (
                    "ScheduledMessage",
                    id,
                    "SELECT 1 FROM scheduled_messages WHERE id=?",
                ),
                ActivitySource::Session(id) => ("Session", id, "SELECT 1 FROM sessions WHERE id=?"),
                ActivitySource::TwoFactorCredential(id) => (
                    "TwoFactorCredential",
                    id,
                    "SELECT 1 FROM two_factor_credentials WHERE id=?",
                ),
                _ => unreachable!(),
            };
            if !crate::sql::exists(tx.conn(), sql, [id])? {
                return Ok(None);
            }
            basic(kind, id, Vec::new())
        }
    };
    Ok(Some(facts))
}

/// Default consumer of WS11's typed reader. The owning budget writer and its
/// uniqueness/fanout callbacks remain in agent_posting; this adapter only reads.
struct PersistedBudgetNoticeReader;
impl super::AgentBudgetNoticeActivityReader for PersistedBudgetNoticeReader {
    fn recording_recipient_ids(
        &self,
        conn: &crate::Connection,
        id: i64,
    ) -> Result<Option<Vec<i64>>> {
        crate::AgentBudgetNotice::find_by_id(conn, id)?
            .map(|notice| notice.activity_recipient_ids(conn))
            .transpose()
    }
}

impl super::ActivityRecordingSource for crate::AgentBudgetNotice {
    fn recording_facts(
        &self,
        conn: &crate::Connection,
    ) -> Result<Option<super::ActivityRecordingFacts>> {
        let Some(notice) = crate::AgentBudgetNotice::find_by_id(conn, self.id)? else {
            return Ok(None);
        };
        Ok(Some(super::ActivityRecordingFacts {
            source_type: "AgentBudgetNotice",
            source_id: notice.id,
            creator_id: None,
            thread_id: None,
            recipient_ids: notice.activity_recipient_ids(conn)?,
        }))
    }
}
