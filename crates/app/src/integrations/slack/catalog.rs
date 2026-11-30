use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};

use campfire_db::models::slack::{SlackConnection, SlackWorkspace};
use campfire_db::models::slack_catalog::{
    CatalogConversation, CatalogKind, ScanProgress, SlackCatalogScan, SlackTimeWindow,
    SlackWorkspaceUser,
};
use campfire_db::{Connection, Result, Timestamp, User};
use futures_util::future::{AbortHandle, Abortable};
use futures_util::stream::{self, StreamExt};
use rusqlite::params;
use serde_json::Value;

use super::client::{Bounds, Client, Error, ErrorKind};
use super::runner::{array, present, string, truthy};
use super::users::{self, SLACKBOT_ID};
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
        if let Ok(Err(error)) = Abortable::new(scan.run(refresh), registration).await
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
            match result? {
                Some(item) => progress.items.push(item),
                None => progress.skipped_stale += 1,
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
            let page = retry(|| self.client.users_list(cursor.as_deref(), PAGE_LIMIT)).await?;
            users.extend(array(&page["members"]).iter().filter_map(workspace_user));
            cursor = next_cursor(&page);
            if cursor.is_none() {
                break;
            }
        }
        let grant = self.grant.clone();
        let id = self.id;
        Ok(self
            .app
            .db
            .write(move |tx| {
                if SlackCatalogScan::running(tx, id, &grant)? {
                    SlackWorkspaceUser::replace(tx, workspace, &users)?;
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
            let page = retry(|| {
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
        let history = retry(|| {
            self.client.conversations_history(
                &item.id,
                Bounds {
                    oldest: Some(oldest_ts),
                    latest: None,
                },
                None,
                10,
            )
        })
        .await?;
        let latest = array(&history["messages"])
            .iter()
            .filter(|message| super::markdown::has_importable_content(message))
            .filter_map(|message| {
                let raw = super::markdown::edited_message(message)
                    .and_then(|edited| edited["ts"].as_str())
                    .or_else(|| message["ts"].as_str())?;
                let time = slack_timestamp(raw)?;
                (time >= oldest).then_some((time, raw))
            })
            .max_by_key(|(time, _)| *time);
        let Some((_, latest)) = latest else {
            return Ok(None);
        };
        item.last_message_at = latest.into();
        if item.is_mpim {
            let mut cursor = None;
            let mut members = indexmap::IndexSet::new();
            loop {
                let page = retry(|| {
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

async fn retry<F>(mut request: impl FnMut() -> F) -> std::result::Result<Value, Error>
where
    F: Future<Output = std::result::Result<Value, Error>>,
{
    for _ in 0..2 {
        match request().await {
            Err(error)
                if error.kind == ErrorKind::RateLimited
                    && error.retry_after.is_some_and(|delay| delay <= 15) => {}
            result => return result,
        }
    }
    request().await
}

fn next_cursor(page: &Value) -> Option<String> {
    present(&page["response_metadata"]["next_cursor"])
}

fn slack_timestamp(text: &str) -> Option<Timestamp> {
    if text.is_empty() {
        return None;
    }
    super::writer::slack_time(text).ok()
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
        "SELECT u.* FROM users u WHERE u.status=0 AND u.role!=2
         AND NOT EXISTS(SELECT 1 FROM agents a WHERE a.user_id=u.id AND a.kind='personal')
         ORDER BY LOWER(u.name),u.id",
    )?;
    Ok(statement
        .query_map([], User::from_row)?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn peers(
    conn: &Connection,
    grant: &SlackConnection,
    participants: &HashSet<&str>,
    directory: &[SlackWorkspaceUser],
    eligible: &[User],
) -> Result<HashMap<String, campfire_api_types::SlackCatalogPeer>> {
    use campfire_db::user::email_addresses::{ExternalEmailMatch, match_external_addresses};
    use campfire_db::user::slack_placeholder::is_unclaimed_slack_placeholder;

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
    let mut verified_query = conn.prepare_cached(
        "SELECT user_id FROM slack_connections WHERE slack_workspace_id=? AND slack_user_id=?
         AND access_token IS NOT NULL AND disconnected_reason IS NULL ORDER BY id",
    )?;
    participants
        .iter()
        .map(|&id| {
            let cached = directory.get(id);
            let name = cached.map_or_else(|| "Slack user".into(), |user| user.display_name.clone());
            let email = cached.and_then(|user| user.email.clone());
            let verified = verified_query
                .query_map(params![grant.slack_workspace_id, id], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?
                .into_iter()
                .find(|uid| users_by_id.contains_key(uid));
            let mapped = if verified.is_none()
                && let Some(uid) = users::mapped_id(conn, grant.slack_workspace_id, "user", id)?
                && users_by_id.contains_key(&uid)
                && !is_unclaimed_slack_placeholder(conn, uid)?
            {
                Some(uid)
            } else {
                None
            };
            let matched_email = || match emails.get(email.as_deref()?)? {
                ExternalEmailMatch::Existing(users) => {
                    let mut ids = users
                        .iter()
                        .filter(|user| users_by_id.contains_key(&user.id))
                        .map(|user| user.id);
                    let first = ids.next()?;
                    ids.all(|other| other == first).then_some(first)
                }
                ExternalEmailMatch::Taken => None,
            };
            let suggested_user_id = verified.or(mapped).or_else(matched_email).or_else(|| {
                names
                    .get(&super::payload::downcase(&cached?.display_name))
                    .copied()
                    .flatten()
            });
            Ok((
                id.into(),
                campfire_api_types::SlackCatalogPeer {
                    slack_user_id: id.into(),
                    name,
                    email,
                    suggested_user_id,
                    verified: verified.is_some(),
                },
            ))
        })
        .collect()
}
