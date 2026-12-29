//! Live owner-specific PR access, resolved without holding a database connection.
//! Boot installs WS15g Accounts::can_read_repository (refresh/cache/401 policy).
use super::net::BoxFuture;
use campfire_db::models::agent_payloads::{RepositoryAccess, RepositoryEntry};
use campfire_db::{Agent, Connection, Database, Result};
use rusqlite::{OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

/// The account belongs to the Agent's owner, never to its bot or the triggering actor.
#[derive(Clone, Debug)]
pub struct RepositoryRequest {
    pub account_id: i64,
    pub user_id: i64,
    pub owner: String,
    pub repo: String,
}
pub trait RepositoryReader: Send + Sync {
    fn readable(&self, request: RepositoryRequest) -> BoxFuture<'_, Result<bool>>;
}
impl RepositoryReader for super::github::accounts::Accounts {
    fn readable(&self, request: RepositoryRequest) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            self.can_read_repository(request.account_id, &request.owner, &request.repo)
                .await
        })
    }
}
#[derive(Default)]
pub struct State {
    reader: RwLock<Option<Arc<dyn RepositoryReader>>>,
}
impl State {
    #[cfg(any(test, feature = "test-support"))]
    pub fn fixture_snapshot(&self) -> Self {
        Self {
            reader: RwLock::new(
                self.reader
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone(),
            ),
        }
    }

    /// Share the booted owner service, including its configured network.
    pub fn live(accounts: super::github::accounts::Accounts) -> Self {
        let state = Self::default();
        state.install(Arc::new(accounts));
        state
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn installed(&self) -> bool {
        self.reader.read().unwrap().is_some()
    }
    pub fn install(&self, reader: Arc<dyn RepositoryReader>) {
        *self.reader.write().unwrap_or_else(|p| p.into_inner()) = Some(reader);
    }
    pub async fn resolve_messages(
        &self,
        db: &Database,
        agent: i64,
        threads: Vec<i64>,
    ) -> Result<RepositoryAccess> {
        let requests = db
            .read(move |conn| requests(conn, agent, &threads))
            .await?
            .into_iter()
            .map(|(entry, request)| (0, entry, request))
            .collect();
        self.resolve_requests(db, agent, requests, false).await
    }
    pub async fn resolve_events(
        &self,
        db: &Database,
        agent: i64,
        mut events: Vec<i64>,
    ) -> Result<RepositoryAccess> {
        events.sort_unstable();
        events.dedup();
        let requests = db
            .read(move |conn| {
                if events.is_empty() {
                    return Ok(vec![]);
                }
                let mut query = conn.prepare("SELECT e.id,m.thread_id FROM agent_events e LEFT JOIN messages m ON m.id=e.message_id WHERE e.agent_id=? AND e.id IN (SELECT value FROM json_each(?)) ORDER BY e.id")?;
                let rows = query.query_map(params![agent,serde_json::json!(events).to_string()],|row| {
Ok((row.get::<_,i64>(0)?,row.get::<_,Option<i64>>(1)?))
                })?.collect::<std::result::Result<Vec<_>,_>>()?;
let message_threads=rows.iter().filter_map(|r|r.1).collect::<Vec<_>>();
                let mut messages:HashMap<i64,Vec<_>>=HashMap::new();
                for (thread,entry,request) in requests_by_thread(conn,agent,&message_threads)? {messages.entry(thread).or_default().push((entry,request));}
                let mut result=Vec::new();
for (event,thread) in rows {
if let Some(requests)=thread.and_then(|thread|messages.get(&thread)) {
                        result.extend(requests.iter().cloned().map(|(entry,request)|(event,entry,request)));
                    }
                }
                Ok(result)
            })
            .await?;
        self.resolve_requests(db, agent, requests, true).await
    }
    async fn resolve_requests(
        &self,
        db: &Database,
        agent: i64,
        requests: Vec<(i64, RepositoryEntry, RepositoryRequest)>,
        scoped: bool,
    ) -> Result<RepositoryAccess> {
        let reader = self
            .reader
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let Some(reader) = reader else {
            // Explicitly detached test states remain fail-closed. Production boot
            // installs the owner service before handling requests or jobs.
            return Ok(RepositoryAccess::default());
        };
        let mut access = RepositoryAccess::batch();
        if scoped {
            access.scope_events();
        }
        let identity = requests
            .first()
            .map(|(_, _, request)| (request.user_id, request.account_id));
        let mut guard = IdentityGuard::default();
        for (scope, entry, request) in requests {
            let (account, user) = (request.account_id, request.user_id);
            // Check before using even a cached allowance: a later occurrence of
            // the same repo must be redacted after this batch disconnects it.
            if !guard.current(db, agent, user, account).await? {
                break;
            }
            // Accounts owns the versioned cache. A batch-local cache would
            // reuse a denial after a transient error or an allowance after relink.
            let readable = reader.readable(request.clone()).await?;
            if readable && guard.current(db, agent, user, account).await? {
                let mut scoped_access = access.in_event(scope);
                scoped_access.allow_entry(entry, user, request.owner, request.repo);
                access = scoped_access;
            }
        }
        if let Some((user, account)) = identity {
            access = db
                .read(move |conn| {
                    access.seal(conn, agent, user, account)?;
                    Ok(access)
                })
                .await?;
        }
        Ok(access)
    }
}
// Cache only the current identity snapshot, never a repository permission result.
// A refresh/disconnect/relink or owner/grant write invalidates it even if an account
// changes and changes back during a network call. Never hold a reader across await.
#[derive(Default)]
struct IdentityGuard {
    cached: Option<(u64, i64, i64, i64, bool)>,
}
impl IdentityGuard {
    async fn current(
        &mut self,
        db: &Database,
        agent: i64,
        user: i64,
        account: i64,
    ) -> Result<bool> {
        let generation = db.write_generation();
        if generation.is_multiple_of(2)
            && let Some((version, a, u, c, allowed)) = self.cached
            && (version, a, u, c) == (generation, agent, user, account)
        {
            return Ok(allowed);
        }
        let snapshot = db.clone();
        let (before, allowed, after) = db
            .read(move |conn| {
                let before = snapshot.write_generation();
                let allowed = current(conn, agent, user, account)?;
                Ok((before, allowed, snapshot.write_generation()))
            })
            .await?;
        self.cached = if before == after && after.is_multiple_of(2) {
            Some((after, agent, user, account, allowed))
        } else {
            None
        };
        Ok(allowed)
    }
}
fn current(conn: &Connection, agent: i64, user: i64, account: i64) -> Result<bool> {
    let reason=conn.query_row(
        "SELECT c.disconnected_reason FROM agents a JOIN github_connected_accounts c ON c.user_id=a.owner_id WHERE a.id=? AND a.owner_id=? AND c.id=?",
        params![agent,user,account],|r|r.get::<_,Option<String>>(0)).optional()?;
    Ok(reason.is_some_and(|reason| {
        reason
            .as_deref()
            .is_none_or(campfire_richtext::ruby::is_blank)
    }))
}
fn requests(
    conn: &Connection,
    agent: i64,
    threads: &[i64],
) -> Result<Vec<(RepositoryEntry, RepositoryRequest)>> {
    Ok(requests_by_thread(conn, agent, threads)?
        .into_iter()
        .map(|(_, entry, request)| (entry, request))
        .collect())
}
fn requests_by_thread(
    conn: &Connection,
    agent: i64,
    threads: &[i64],
) -> Result<Vec<(i64, RepositoryEntry, RepositoryRequest)>> {
    if threads.is_empty() {
        return Ok(vec![]);
    }
    let slots = std::iter::repeat_n("?", threads.len())
        .collect::<Vec<_>>()
        .join(",");
    let mut messages: HashMap<i64, (String, String)> = HashMap::new();
    let mut query=conn.prepare(&format!("SELECT t.channel_thread_id,p.owner,p.repo FROM github_pull_request_threads t JOIN github_pull_requests p ON p.id=t.github_pull_request_id WHERE t.channel_thread_id IN ({slots}) AND (p.private IS NULL OR p.private!=0) ORDER BY t.id"))?;
    for row in query.query_map(rusqlite::params_from_iter(threads), |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (thread, owner, repo) = row?;
        messages.entry(thread).or_insert((owner, repo));
    }
    if messages.is_empty() {
        return Ok(vec![]);
    }
    let Some(user) = Agent::find(conn, agent)?.and_then(|a| a.owner_id) else {
        return Ok(vec![]);
    };
    let account = conn
        .query_row(
            "SELECT id FROM github_connected_accounts WHERE user_id=?",
            [user],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    let Some(account) = account else {
        return Ok(vec![]);
    };
    if !current(conn, agent, user, account)? {
        return Ok(vec![]);
    }
    let mut result = vec![];
    let mut seen = HashSet::new();
    for &thread in threads {
        if !seen.insert(thread) {
            continue;
        }
        if let Some((owner, repo)) = messages.remove(&thread) {
            result.push((
                thread,
                RepositoryEntry::Thread(thread),
                RepositoryRequest {
                    account_id: account,
                    user_id: user,
                    owner: owner.to_lowercase(),
                    repo: repo.to_lowercase(),
                },
            ));
        }
    }
    Ok(result)
}
