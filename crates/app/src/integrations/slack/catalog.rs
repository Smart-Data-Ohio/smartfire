use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use campfire_db::models::slack::{SlackConnection, SlackWorkspace};
use campfire_db::models::slack_catalog::{
    CatalogConversation, CatalogKind, ScanProgress, SlackCatalogScan, SlackTimeWindow,
    SlackWorkspaceProfile, SlackWorkspaceUser,
};
use campfire_db::{CachedStatements, Connection, Result, Timestamp, User};
use futures_util::future::{AbortHandle, Abortable};
use futures_util::stream::{self, StreamExt};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use super::client::{Bounds, Client, Error, ErrorKind};
use super::runner::{array, present, string, truthy};
use super::users::{self, SLACKBOT_ID};
use super::{markdown, writer};
use crate::app::App;

const PAGE_LIMIT: usize = 1000;

pub type ScanCancels = Arc<Mutex<HashMap<i64, AbortHandle>>>;

pub fn grant(conn: &Connection, user: i64) -> Result<Option<SlackConnection>> {
    let Some(workspace) = SlackWorkspace::current(conn)?.filter(|w| {
        w.team_id
            .as_deref()
            .is_some_and(|team| !team.trim().is_empty())
    }) else {
        return Ok(None);
    };
    Ok(SlackConnection::for_user(conn, user)?
        .filter(|connection| connection.slack_workspace_id == workspace.id))
}

pub async fn start(
    app: &App,
    user: i64,
    kind: CatalogKind,
    include_private: bool,
    refresh: bool,
) -> Result<Option<i64>> {
    sweep(app).await?;
    let crypto = app.ar_encryption.clone();
    let include_private = include_private && kind == CatalogKind::Workspace;
    let started = app
        .db
        .write(move |tx| {
            let Some(grant) = grant(tx.conn(), user)? else {
                return Ok(None);
            };
            if !grant.connected(&crypto)? {
                return Ok(None);
            }
            let Some(token) = grant.access_token(&crypto)? else {
                return Ok(None);
            };
            let replaced = SlackCatalogScan::cancel(tx, &grant, kind)?;
            let id = SlackCatalogScan::create(tx, &grant, kind, include_private)?;
            Ok(Some((grant, token, replaced, id)))
        })
        .await?;
    let Some((grant, token, replaced, id)) = started else {
        return Ok(None);
    };
    abort(app, replaced);
    let app = app.clone();
    let (handle, registration) = AbortHandle::new_pair();
    app.slack_scan_cancels.lock().unwrap().insert(id, handle);
    tokio::spawn(async move {
        let client = Client::for_workspace(&app, grant.slack_workspace_id, token, None);
        let scan = Scan {
            app: &app,
            client,
            id,
            grant,
            kind,
            include_private,
        };
        if let Ok(Err(error)) = Abortable::new(scan.run_with_heartbeat(refresh), registration).await
            && let Err(error) = scan.fail(error).await
        {
            tracing::error!(scan_id = id, %error, "Could not mark Slack catalog scan failed");
        }
        app.slack_scan_cancels.lock().unwrap().remove(&id);
    });
    Ok(Some(id))
}

pub async fn sweep(app: &App) -> Result<()> {
    let expired = app.db.write(|tx| SlackCatalogScan::sweep(tx)).await?;
    abort(app, expired);
    Ok(())
}

pub async fn cancel(app: &App, user: i64, kind: CatalogKind) -> Result<()> {
    let ids = app
        .db
        .write(move |tx| match grant(tx.conn(), user)? {
            Some(grant) => SlackCatalogScan::cancel(tx, &grant, kind),
            None => Ok(vec![]),
        })
        .await?;
    abort(app, ids);
    Ok(())
}

fn abort(app: &App, ids: Vec<i64>) {
    let mut running = app.slack_scan_cancels.lock().unwrap();
    for id in ids {
        if let Some(handle) = running.remove(&id) {
            handle.abort();
        }
    }
}

struct Scan<'a> {
    app: &'a App,
    client: Client,
    id: i64,
    grant: SlackConnection,
    kind: CatalogKind,
    include_private: bool,
}

impl Scan<'_> {
    async fn run_with_heartbeat(&self, refresh: bool) -> anyhow::Result<()> {
        let heartbeat = async {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                self.touch_heartbeat().await?;
            }
        };
        tokio::select! {
            result = self.run(refresh) => result,
            result = heartbeat => result,
        }
    }

    async fn run(&self, refresh: bool) -> anyhow::Result<()> {
        let mut progress = ScanProgress::default();
        if !self.persist(&progress, false).await? {
            return Ok(());
        }
        let now = Timestamp::from_jiff(self.app.clock.now());
        let users = self.workspace_users(now, refresh).await?;
        let bots = users
            .iter()
            .filter(|user| user.is_bot)
            .map(|user| user.slack_user_id.as_str())
            .collect();
        let candidates = self.candidates(&bots, &mut progress).await?;
        progress.total_count = candidates.len() as i64;
        if !self.persist(&progress, false).await? {
            return Ok(());
        }
        let oldest = SlackTimeWindow::SixMonths.oldest_timestamp(now);
        let oldest_ts = format!("{}.{:06}", oldest.as_second(), oldest.subsec_microsecond());
        let mut probes = stream::iter(candidates)
            .map(|item| self.probe(item, &oldest_ts, oldest))
            .buffer_unordered(6);
        while let Some(result) = probes.next().await {
            progress.checked_count += 1;
            match result {
                Ok(Some(item)) => progress.items.push(item),
                Ok(None) => progress.skipped_stale += 1,
                Err(error)
                    if error
                        .downcast_ref::<Error>()
                        .is_some_and(Error::is_conversation_inaccessible) =>
                {
                    progress.skipped_empty += 1;
                }
                Err(error) => return Err(error),
            }
            if progress.checked_count % 5 == 0 && !self.persist(&progress, false).await? {
                return Ok(());
            }
        }
        progress.items.sort_by(|a, b| {
            slack_timestamp(&b.last_message_at)
                .cmp(&slack_timestamp(&a.last_message_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        self.persist(&progress, true).await?;
        Ok(())
    }

    async fn workspace_users(
        &self,
        now: Timestamp,
        refresh: bool,
    ) -> anyhow::Result<Vec<SlackWorkspaceUser>> {
        let workspace = self.grant.slack_workspace_id;
        if !refresh {
            let since = now.ago(jiff::SignedDuration::from_secs(15 * 60));
            let cached = self
                .app
                .db
                .read(move |conn| SlackWorkspaceUser::list(conn, workspace, Some(since)))
                .await?;
            if !cached.is_empty() {
                return Ok(cached);
            }
        }
        let mut cursor = None;
        let mut users = Vec::new();
        loop {
            self.touch_heartbeat().await?;
            let page = self
                .retry(|| self.client.users_list(cursor.as_deref(), PAGE_LIMIT))
                .await?;
            users.extend(array(&page["members"]).iter().filter_map(workspace_user));
            cursor = next_cursor(&page);
            if cursor.is_none() {
                break;
            }
        }
        let grant = self.grant.clone();
        let id = self.id;
        let kind = self.kind;
        Ok(self
            .app
            .db
            .write(move |tx| {
                if SlackCatalogScan::running(tx, id, &grant)? {
                    match kind {
                        CatalogKind::Workspace => {
                            SlackWorkspaceUser::replace(tx, workspace, &users)?
                        }
                        CatalogKind::Personal => SlackWorkspaceUser::upsert(tx, workspace, &users)?,
                    }
                }
                Ok(users)
            })
            .await?)
    }

    async fn candidates(
        &self,
        bots: &HashSet<&str>,
        progress: &mut ScanProgress,
    ) -> anyhow::Result<Vec<CatalogConversation>> {
        let types = match self.kind {
            CatalogKind::Personal => "im,mpim",
            CatalogKind::Workspace if self.include_private => "public_channel,private_channel",
            CatalogKind::Workspace => "public_channel",
        };
        let mut cursor = None;
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        loop {
            self.touch_heartbeat().await?;
            let page = self
                .retry(|| {
                    self.client
                        .conversations_list(types, true, cursor.as_deref(), PAGE_LIMIT)
                })
                .await?;
            for channel in array(&page["channels"]) {
                if let Some(item) = candidate(
                    channel,
                    self.kind,
                    self.include_private,
                    &self.grant.slack_user_id,
                    bots,
                    progress,
                ) && seen.insert(item.id.clone())
                {
                    items.push(item);
                }
            }
            cursor = next_cursor(&page);
            if cursor.is_none() {
                return Ok(items);
            }
        }
    }

    async fn probe(
        &self,
        mut item: CatalogConversation,
        oldest_ts: &str,
        oldest: Timestamp,
    ) -> anyhow::Result<Option<CatalogConversation>> {
        let mut cursor = None;
        let bounds = Bounds {
            oldest: Some(oldest_ts),
            latest: None,
        };
        loop {
            self.touch_heartbeat().await?;
            let history = self
                .retry(|| {
                    self.client.conversations_history(
                        &item.id,
                        bounds,
                        cursor.as_deref(),
                        if cursor.is_none() { 10 } else { 100 },
                    )
                })
                .await?;
            let messages = array(&history["messages"]);
            let latest = match latest_importable(messages.iter(), oldest, true) {
                Some(ts) if self.kind != CatalogKind::Personal => Some(ts.to_owned()),
                floor => {
                    self.probe_replies(&item.id, messages, bounds, oldest, floor.map(str::to_owned))
                        .await?
                }
            };
            if let Some(latest) = latest {
                item.last_message_at = latest;
                break;
            }
            cursor = next_cursor(&history);
            if cursor.is_none() {
                return Ok(None);
            }
        }
        if item.is_mpim {
            let mut cursor = None;
            let mut members = indexmap::IndexSet::new();
            loop {
                let page = self
                    .retry(|| {
                        self.client
                            .conversations_members(&item.id, cursor.as_deref(), PAGE_LIMIT)
                    })
                    .await?;
                members.extend(array(&page["members"]).iter().filter_map(present));
                cursor = next_cursor(&page);
                if cursor.is_none() {
                    break;
                }
            }
            item.member_ids = members.into_iter().collect();
        }
        Ok(Some(item))
    }

    async fn probe_replies(
        &self,
        channel: &str,
        parents: &[Value],
        bounds: Bounds<'_>,
        oldest: Timestamp,
        mut latest: Option<String>,
    ) -> anyhow::Result<Option<String>> {
        for parent in parents {
            let source = markdown::edited_message(parent).unwrap_or(parent);
            if !writer::reply_anchor_eligible(source) {
                continue;
            }
            let Some((parent_time, parent_ts)) = in_window(parent, oldest) else {
                continue;
            };
            if self.kind == CatalogKind::Personal
                && latest
                    .as_deref()
                    .and_then(slack_timestamp)
                    .is_some_and(|best| parent_time <= best)
            {
                continue;
            }
            let latest_reply = source["latest_reply"]
                .as_str()
                .or_else(|| parent["latest_reply"].as_str())
                .and_then(slack_timestamp);
            if latest_reply.is_some_and(|reply| {
                reply < oldest
                    || latest
                        .as_deref()
                        .and_then(slack_timestamp)
                        .is_some_and(|best| reply <= best)
            }) {
                continue;
            }
            let mut cursor = None;
            loop {
                self.touch_heartbeat().await?;
                let limit = if cursor.is_none() { 10 } else { 100 };
                let replies = match self
                    .retry(|| {
                        self.client.conversations_replies(
                            channel,
                            parent_ts,
                            bounds,
                            cursor.as_deref(),
                            limit,
                        )
                    })
                    .await
                {
                    Ok(replies) => replies,
                    Err(error)
                        if error
                            .downcast_ref::<Error>()
                            .is_some_and(Error::is_reply_target_missing) =>
                    {
                        break;
                    }
                    Err(error) => return Err(error),
                };
                let messages = array(&replies["messages"])
                    .iter()
                    .filter(|message| message_ts(message) != Some(parent_ts));
                if let Some(ts) = latest_importable(messages, oldest, false) {
                    if self.kind == CatalogKind::Personal {
                        writer::keep_newer(&mut latest, parent_ts);
                        break;
                    }
                    writer::keep_newer(&mut latest, ts);
                }
                cursor = next_cursor(&replies);
                if cursor.is_none() {
                    break;
                }
            }
        }
        Ok(latest)
    }

    async fn touch_heartbeat(&self) -> Result<()> {
        let id = self.id;
        self.app
            .db
            .write(move |tx| SlackCatalogScan::touch_heartbeat(tx, id))
            .await
    }

    async fn retry<F>(&self, mut request: impl FnMut() -> F) -> anyhow::Result<Value>
    where
        F: Future<Output = std::result::Result<Value, Error>>,
    {
        for _ in 0..2 {
            match request().await {
                Err(error) if error.kind == ErrorKind::RateLimited => {
                    let delay = error.retry_after.unwrap_or(60);
                    if delay > 60 {
                        return Err(error.into());
                    }
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                }
                result => return Ok(result?),
            }
        }
        Ok(request().await?)
    }

    async fn persist(&self, progress: &ScanProgress, complete: bool) -> Result<bool> {
        let progress = progress.clone();
        let grant = self.grant.clone();
        let id = self.id;
        self.app
            .db
            .write(move |tx| {
                if !SlackCatalogScan::running(tx, id, &grant)? {
                    return Ok(false);
                }
                SlackCatalogScan::persist(tx, id, &progress, complete)?;
                Ok(true)
            })
            .await
    }

    async fn fail(&self, error: anyhow::Error) -> Result<()> {
        let slack = error.downcast_ref::<Error>();
        let auth = slack.is_some_and(|error| error.kind == ErrorKind::Auth);
        let message = match slack {
            Some(error) if error.kind == ErrorKind::RateLimited => format!(
                "Slack rate limit reached. Try again in {} seconds.",
                error.retry_after.unwrap_or(60)
            ),
            _ => error.to_string(),
        };
        let grant = self.grant.clone();
        let id = self.id;
        self.app.db.write(move |tx| {
            if SlackCatalogScan::running(tx, id, &grant)? {
                tx.conn().execute(
                    "UPDATE slack_catalog_scans SET status='failed',error=?,finished_at=?,updated_at=? WHERE id=?",
                    params![message, tx.now(), tx.now(), id],
                )?;
                if auth {
                    tx.conn().execute(
                        "UPDATE slack_connections SET disconnected_reason=?,updated_at=? WHERE id=?",
                        params![message, tx.now(), grant.id],
                    )?;
                }
            }
            Ok(())
        }).await
    }
}

fn next_cursor(page: &Value) -> Option<String> {
    present(&page["response_metadata"]["next_cursor"])
}

fn slack_timestamp(text: &str) -> Option<Timestamp> {
    if text.is_empty() {
        return None;
    }
    writer::slack_time(text).ok()
}

fn message_ts(message: &Value) -> Option<&str> {
    markdown::edited_message(message)
        .and_then(|edited| edited["ts"].as_str())
        .or_else(|| message["ts"].as_str())
}

fn in_window(message: &Value, oldest: Timestamp) -> Option<(Timestamp, &str)> {
    let raw = message_ts(message)?;
    let time = slack_timestamp(raw)?;
    (time >= oldest).then_some((time, raw))
}

fn latest_importable<'a>(
    messages: impl Iterator<Item = &'a Value>,
    oldest: Timestamp,
    history: bool,
) -> Option<&'a str> {
    messages
        .filter(|message| markdown::has_importable_content_for(message, history))
        .filter_map(|message| in_window(message, oldest))
        .max_by_key(|(time, _)| *time)
        .map(|(_, ts)| ts)
}

fn workspace_user(member: &Value) -> Option<SlackWorkspaceUser> {
    Some(SlackWorkspaceUser {
        slack_user_id: present(&member["id"])?,
        display_name: users::display_name(member).unwrap_or_else(|| "Slack user".into()),
        email: present(&member["profile"]["email"]),
        is_bot: truthy(&member["is_bot"]) || truthy(&member["is_app_user"]),
        is_deleted: truthy(&member["deleted"]),
        is_restricted: truthy(&member["is_restricted"]) || truthy(&member["is_ultra_restricted"]),
        raw_json: member.to_string(),
    })
}

fn candidate(
    channel: &Value,
    kind: CatalogKind,
    include_private: bool,
    owner: &str,
    bots: &HashSet<&str>,
    progress: &mut ScanProgress,
) -> Option<CatalogConversation> {
    let id = present(&channel["id"])?;
    let is_im = truthy(&channel["is_im"]);
    let is_mpim = truthy(&channel["is_mpim"]);
    let is_private = truthy(&channel["is_private"]);
    let num_members = channel["num_members"].as_i64();
    let user = present(&channel["user"]);
    let archived = truthy(&channel["is_archived"]);
    let in_scope = match kind {
        CatalogKind::Workspace => {
            !is_im
                && !is_mpim
                && (!is_private || include_private)
                && num_members.is_none_or(|n| n > 0)
        }
        CatalogKind::Personal => {
            is_mpim
                || (is_im
                    && user
                        .as_deref()
                        .is_some_and(|id| id != SLACKBOT_ID && !bots.contains(id)))
        }
    };
    if archived || !in_scope {
        progress.skipped_empty += 1;
        return None;
    }
    let self_dm = is_im && user.as_deref() == Some(owner);
    let member_ids = if is_im {
        let mut members = vec![owner.to_owned()];
        members.extend(user.iter().filter(|id| id.as_str() != owner).cloned());
        members
    } else {
        vec![]
    };
    Some(CatalogConversation {
        name: present(&channel["name"]).unwrap_or_else(|| {
            if is_mpim {
                "Group DM".into()
            } else if is_im {
                "Direct message".into()
            } else {
                string(&channel["id"])
            }
        }),
        id,
        is_im,
        is_mpim,
        is_private,
        num_members,
        user,
        member_ids,
        self_dm,
        last_message_at: String::new(),
    })
}

pub fn human_users(conn: &Connection) -> Result<Vec<User>> {
    let mut statement = conn.prepare(
        "SELECT u.* FROM users u WHERE u.status=0 AND u.role IN (0, 1)
         AND NOT EXISTS(SELECT 1 FROM agents a WHERE a.user_id=u.id AND a.kind='personal')
         ORDER BY LOWER(u.name),u.id",
    )?;
    let mut humans = Vec::new();
    for user in statement.query_map([], User::from_row)? {
        let user = user?;
        if !campfire_db::user::slack_placeholder::is_unclaimed_slack_placeholder(conn, user.id)? {
            humans.push(user);
        }
    }
    Ok(humans)
}

/// A verified Slack identity is reserved in both directions within its workspace, until its
/// holder's account is deactivated.
pub fn identity_conflicts(
    conn: &Connection,
    workspace: i64,
    slack_id: &str,
    user_id: i64,
) -> Result<bool> {
    Ok(conn.query_row_cached(
        "SELECT EXISTS(SELECT 1 FROM slack_connections c JOIN users u ON u.id=c.user_id
         WHERE slack_workspace_id=?1 AND access_token IS NOT NULL AND disconnected_reason IS NULL
           AND ((slack_user_id=?2 AND user_id!=?3) OR (user_id=?3 AND slack_user_id!=?2))
           AND u.status!=?4)",
        params![
            workspace,
            slack_id,
            user_id,
            campfire_db::user::Status::Deactivated
        ],
        |row| row.get(0),
    )?)
}

pub fn peers(
    conn: &Connection,
    grant: &SlackConnection,
    participants: &HashSet<&str>,
    directory: &[SlackWorkspaceProfile],
    eligible: &[User],
) -> Result<HashMap<String, campfire_api_types::SlackCatalogPeer>> {
    use campfire_db::user::email_addresses::{
        EmailAddress, ExternalEmailMatch, match_external_addresses,
    };

    let users_by_id: HashMap<_, _> = eligible.iter().map(|user| (user.id, user)).collect();
    let directory: HashMap<_, _> = directory
        .iter()
        .map(|user| (user.slack_user_id.as_str(), user))
        .collect();
    let addresses: Vec<_> = participants
        .iter()
        .filter_map(|id| directory.get(id)?.email.as_deref())
        .collect();
    let emails = match_external_addresses(conn, &addresses, super::payload::downcase)?;
    let mut names = HashMap::new();
    for user in eligible {
        let name = super::payload::downcase(&user.name);
        names
            .entry(name)
            .and_modify(|id| *id = None)
            .or_insert(Some(user.id));
    }
    let mut connected_query = conn.prepare_cached(
        "SELECT user_id, access_token IS NOT NULL AND disconnected_reason IS NULL
         FROM slack_connections WHERE slack_workspace_id=? AND slack_user_id=?",
    )?;
    participants
        .iter()
        .map(|&id| {
            let cached = directory.get(id);
            let name = cached.map_or_else(|| "Slack user".into(), |user| user.display_name.clone());
            let email = cached.and_then(|user| user.email.clone());
            if cached.is_some_and(|user| user.is_bot || user.is_deleted) {
                return Ok((
                    id.into(),
                    campfire_api_types::SlackCatalogPeer {
                        slack_user_id: id.into(),
                        name,
                        email,
                        suggested_user_id: None,
                        match_source: None,
                        verified: false,
                    },
                ));
            }
            let connected = connected_query
                .query_row(params![grant.slack_workspace_id, id], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?))
                })
                .optional()?
                .filter(|(uid, _)| users_by_id.contains_key(uid));
            let verified = connected.and_then(|(uid, live)| live.then_some(uid));
            let mapped = if verified.is_none()
                && let Some(uid) = users::mapped_id(conn, grant.slack_workspace_id, "user", id)?
                && users_by_id.contains_key(&uid)
                && users::identity_proven(conn, grant.slack_workspace_id, id, uid)?
            {
                Some(uid)
            } else {
                None
            };
            let matched_email = match email
                .as_deref()
                .and_then(|email| emails.get_key_value(email))
            {
                Some((address, ExternalEmailMatch::Existing(users))) => {
                    let mut ids = users
                        .iter()
                        .filter(|user| users_by_id.contains_key(&user.id))
                        .map(|user| user.id);
                    match ids.next() {
                        Some(first)
                            if ids.all(|other| other == first)
                                && EmailAddress::ownership_proven(conn, first, address)? =>
                        {
                            Some(first)
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            let suggestion = verified
                .or(mapped)
                .map(|id| (id, "verified"))
                .or(matched_email.map(|id| (id, "email")))
                // A sign-in that Slack has since revoked still proves the match.
                .or(connected.map(|(uid, _)| (uid, "verified")))
                .or_else(|| {
                    names
                        .get(&super::payload::downcase(&cached?.display_name))
                        .copied()
                        .flatten()
                        .map(|id| (id, "name"))
                });
            let suggestion = match suggestion {
                Some((uid, _)) if identity_conflicts(conn, grant.slack_workspace_id, id, uid)? => {
                    None
                }
                other => other,
            };
            Ok((
                id.into(),
                campfire_api_types::SlackCatalogPeer {
                    slack_user_id: id.into(),
                    name,
                    email,
                    suggested_user_id: suggestion.map(|(id, _)| id),
                    match_source: suggestion.map(|(_, source)| source.into()),
                    verified: verified.is_some(),
                },
            ))
        })
        .collect()
}
