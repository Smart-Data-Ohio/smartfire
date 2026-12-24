//! Bounded, resumable phase runner (`app/models/slack_import/runner.rb`).
//! Fetches happen outside SQLite's writer transaction. The store checks the run again before
//! applying each fetched page, so cancellation during a slow request cannot publish that page.
use std::future::Future;
use std::time::Duration;

use campfire_db::models::slack_import::SlackImport;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::client::{Bounds, Client, Error};

pub const STEP_BUDGET: Duration = Duration::from_secs(180);
pub const CATCHUP_LOOKBACK: i64 = 30 * 24 * 60 * 60;
const CHANNEL_CHANGED: &str =
    "Channel visibility or archive state changed in Slack since the scan; rescan and re-select it";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    Done,
    Stopped,
}

#[derive(Clone)]
pub struct Progress {
    pub run: SlackImport,
    pub state: Value,
    pub stats: Value,
}
impl Progress {
    pub fn new(run: SlackImport) -> Self {
        let mut state = json!({"phase":"users", "users_cursor":null,"users_done":false,
            "conversations_cursor":null,"conversations":[],"conversation_ids":null,
            "convo_index":0,"convo":null});
        merge(&mut state, &run.state);
        let mut stats = json!({"phase":"users","users":{"matched":0,"placeholders":0,
            "deactivated":0,"bots":0,"total":0},"conversations":[],
            "counts":{"rooms_created":0,"rooms_merged":0,"messages":0,"replies":0,
                "threads":0,"reactions":0,"pins":0,"files_linked":0,"skipped":0},
            "current":null,"samples":[],"issues_count":0,"api_calls":0});
        merge(&mut stats, &run.stats);
        Self { run, state, stats }
    }
    pub fn modal(&self) -> bool {
        self.run.options["modal_workflow"] == true
    }
    pub fn personal_modal(&self) -> bool {
        self.modal() && self.run.kind == "personal"
    }
    fn page_limit(&self) -> usize {
        if self.modal() { 1000 } else { 200 }
    }
    pub fn dry_run(&self) -> bool {
        self.run.mode == "dry_run"
    }
    pub fn conversation(&self) -> Value {
        let id = string(&self.state["convo"]["id"]);
        array(&self.state["conversations"])
            .iter()
            .find(|v| string(&v["id"]) == id)
            .cloned()
            .unwrap_or_else(|| json!({"id":id}))
    }
    pub fn entry_mut(&mut self) -> &mut Value {
        let id = string(&self.state["convo"]["id"]);
        self.stats["conversations"]
            .as_array_mut()
            .expect("conversation stats")
            .iter_mut()
            .find(|v| string(&v["id"]) == id)
            .expect("discovered conversation")
    }
    pub fn add_counts(&mut self, delta: &Value) {
        if let Some(delta) = delta.as_object() {
            for (key, count) in delta {
                add(&mut self.stats["counts"][key], integer(count));
            }
        }
    }
}

/// Each operation and its progress commit share the same transaction. The implementation
/// owns user/room/message writes, while this module owns paging and the persisted state machine.
#[derive(Debug)]
pub enum Operation {
    Save,
    Users(Value),
    Resolve,
    SkipConversation(&'static str),
    Bounds,
    History(Value),
    Replies(Value),
    FinishThread,
    FinishConversation,
    FinishRooms,
}
pub trait Store: Send + Sync {
    fn load(&self, id: i64) -> impl Future<Output = anyhow::Result<Option<SlackImport>>> + Send;
    /// Whether earlier imports left members out of this conversation's room.
    fn has_left_out(
        &self,
        _workspace: i64,
        _conversation: String,
    ) -> impl Future<Output = anyhow::Result<bool>> + Send {
        async { Ok(false) }
    }
    fn commit(
        &self,
        progress: Progress,
        operation: Operation,
    ) -> impl Future<Output = anyhow::Result<Option<Progress>>> + Send;
}

pub struct Runner<S> {
    store: S,
    client: Client,
    progress: Progress,
    budget: Duration,
    deadline: Instant,
    base_api_calls: i64,
}
impl<S: Store> Runner<S> {
    pub fn new(store: S, client: Client, run: SlackImport) -> Self {
        let progress = Progress::new(run);
        let base_api_calls = integer(&progress.stats["api_calls"]);
        Self {
            store,
            client: client.with_runner_queue_limit(),
            progress,
            budget: STEP_BUDGET,
            deadline: Instant::now(),
            base_api_calls,
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    pub async fn step(mut self) -> anyhow::Result<Outcome> {
        self.deadline = Instant::now() + self.budget;
        let before = without_lease(self.progress.state.clone());
        if !self.running().await? {
            return Ok(Outcome::Stopped);
        }
        let result = self.dispatch().await;
        // Rails tolerates a uniqueness loser only when another execution actually committed
        // progress; a competing lease alone cannot hide a real validation/identity conflict.
        if let Err(error) = &result
            && error.chain().any(|e| {
                e.downcast_ref::<campfire_db::Error>()
                    .is_some_and(campfire_db::Error::is_record_not_unique)
            })
            && let Some(run) = self.store.load(self.progress.run.id).await?
            && without_lease(run.state) != before
        {
            return Ok(Outcome::Continue);
        }
        result
    }
    async fn dispatch(&mut self) -> anyhow::Result<Outcome> {
        match string(&self.progress.state["phase"]).as_str() {
            "users" => self.users().await,
            "conversations" => self.conversations().await,
            "messages" => self.messages().await,
            _ => {
                if !self.commit(Operation::FinishRooms).await? {
                    return Ok(Outcome::Stopped);
                }
                Ok(Outcome::Done)
            }
        }
    }
    async fn running(&self) -> anyhow::Result<bool> {
        Ok(self
            .store
            .load(self.progress.run.id)
            .await?
            .is_some_and(|r| r.status == "running"))
    }
    async fn commit(&mut self, operation: Operation) -> anyhow::Result<bool> {
        self.progress.stats["api_calls"] =
            json!(self.base_api_calls + self.client.request_count() as i64);
        match self.store.commit(self.progress.clone(), operation).await? {
            Some(progress) => {
                self.progress = progress;
                Ok(true)
            }
            None => Ok(false),
        }
    }
    fn over_budget(&self) -> bool {
        Instant::now() >= self.deadline
    }
    async fn transition(&mut self, phase: &str) -> anyhow::Result<Outcome> {
        self.progress.state["phase"] = json!(phase);
        self.progress.stats["phase"] = json!(phase);
        Ok(if self.commit(Operation::Save).await? {
            Outcome::Continue
        } else {
            Outcome::Stopped
        })
    }
    async fn users(&mut self) -> anyhow::Result<Outcome> {
        if self.progress.personal_modal() || truthy(&self.progress.state["users_done"]) {
            return self.transition("conversations").await;
        }
        let cursor = present(&self.progress.state["users_cursor"]);
        let page = self
            .client
            .users_list(cursor.as_deref(), self.progress.page_limit())
            .await?;
        self.progress.state["users_cursor"] = next_cursor(&page);
        self.progress.state["users_done"] = json!(self.progress.state["users_cursor"].is_null());
        Ok(
            if self
                .commit(Operation::Users(page["members"].clone()))
                .await?
            {
                Outcome::Continue
            } else {
                Outcome::Stopped
            },
        )
    }
    async fn conversations(&mut self) -> anyhow::Result<Outcome> {
        if self.progress.modal() {
            let personal = self.progress.personal_modal();
            let entries: Vec<_> = array(&self.progress.run.options["catalog_conversations"])
                .iter()
                .filter(|entry| {
                    let dm = matches!(conversation_type(entry), "im" | "mpim");
                    dm == personal
                        && !truthy(&entry["is_archived"])
                        && (dm || entry["num_members"].as_i64().is_none_or(|n| n > 0))
                })
                .cloned()
                .collect();
            self.progress.state["conversations"] = json!(entries);
            return self.finish_discovery().await;
        }

        let types = if self.progress.run.kind == "personal" {
            "im,mpim,private_channel"
        } else if self.progress.run.options["include_private"] == false {
            "public_channel"
        } else {
            "public_channel,private_channel"
        };
        let cursor = present(&self.progress.state["conversations_cursor"]);
        let page = self
            .client
            .conversations_list(types, false, cursor.as_deref(), 200)
            .await?;
        for channel in array(&page["channels"]) {
            let only = array(&self.progress.run.options["conversation_ids"]);
            if !only.is_empty() && !only.contains(&channel["id"]) {
                continue;
            }
            let name =
                present(&channel["name"]).map_or_else(|| channel["id"].clone(), |s| json!(s));
            let entry = json!({"id":channel["id"],"name":name,"type":conversation_type(channel),
                "archived":truthy(&channel["is_archived"]),"is_private":truthy(&channel["is_private"]),
                "is_archived":truthy(&channel["is_archived"]),"is_im":truthy(&channel["is_im"]),
                "is_mpim":truthy(&channel["is_mpim"]),"is_channel":truthy(&channel["is_channel"]),
                "user":channel["user"],"num_members":channel["num_members"]});
            self.progress.state["conversations"]
                .as_array_mut()
                .expect("conversations")
                .push(entry);
        }
        self.progress.state["conversations_cursor"] = next_cursor(&page);
        if !self.progress.state["conversations_cursor"].is_null() {
            return Ok(if self.commit(Operation::Save).await? {
                Outcome::Continue
            } else {
                Outcome::Stopped
            });
        }
        self.finish_discovery().await
    }

    async fn finish_discovery(&mut self) -> anyhow::Result<Outcome> {
        let conversations = self.progress.state["conversations"]
            .as_array_mut()
            .expect("conversations");
        conversations.sort_by_key(|v| string(&v["id"]));
        let ids: Vec<_> = conversations.iter().map(|v| v["id"].clone()).collect();
        self.progress.stats["conversations"] =
            json!(conversations.iter().map(|v| json!({
            "id":v["id"],"name":v["name"],"type":conversation_type(v),"archived":truthy(&v["is_archived"]),
            "members":v["num_members"].as_i64().unwrap_or(0),"messages":0,"threads":0,
            "target":{"action":"pending","room_id":null,"room_name":v["name"]},"done":false
        })).collect::<Vec<_>>());
        self.progress.state["conversation_ids"] = json!(ids);
        self.progress.state["convo_index"] = json!(0);
        self.transition("messages").await
    }
    async fn messages(&mut self) -> anyhow::Result<Outcome> {
        let workspace_modal = self.progress.modal() && self.progress.run.kind == "workspace";
        'conversations: loop {
            let index = integer(&self.progress.state["convo_index"]) as usize;
            let ids = array(&self.progress.state["conversation_ids"]);
            let Some(id) = ids.get(index).cloned() else {
                return self.transition("finishing").await;
            };
            if self.progress.state["convo"]["id"] != id {
                self.progress.state["convo"] = json!({"id":id,"member_ids":[],"members_cursor":null,
                    "members_done":false,"resolved":false,"room_id":null,"skipped":false,
                    "direct":false,"history_cursor":null,"history_done":false,"thread_queue":[],
                    "thread_ts":null,"thread_message_id":null,"thread_cursor":null,"thread_state":{}});
                if self.progress.modal() {
                    let item = self.progress.conversation();
                    let kind = conversation_type(&item);
                    let merge = self.progress.run.options["room_targets"][string(&id)].is_i64();
                    // Adding someone now depends on who is in the channel now.
                    let merge = merge
                        && !self
                            .store
                            .has_left_out(self.progress.run.slack_workspace_id, string(&id))
                            .await?;
                    if merge || kind == "im" || (kind == "mpim" && item["member_ids"].is_array()) {
                        self.progress.state["convo"]["member_ids"] = item["member_ids"].clone();
                        self.progress.state["convo"]["members_done"] = json!(true);
                    }
                }
            }
            let name = self.progress.entry_mut()["name"].clone();
            self.progress.stats["current"] = name;
            let id = string(&id);
            let skip_target = self.progress.run.options["room_targets"][&id] == "skip";
            if skip_target || truthy(&self.progress.state["convo"]["skipped"]) {
                if skip_target && !truthy(&self.progress.state["convo"]["resolved"]) {
                    self.progress.entry_mut()["target"] = json!({"action":"skip","room_id":null,
                        "room_name":self.progress.entry_mut()["name"]});
                }
                if !self.advance().await? {
                    return Ok(Outcome::Stopped);
                }
            } else {
                while !truthy(&self.progress.state["convo"]["members_done"]) {
                    if !self.running().await? {
                        return Ok(Outcome::Stopped);
                    }
                    let cursor = present(&self.progress.state["convo"]["members_cursor"]);
                    let page = match self
                        .client
                        .conversations_members(&id, cursor.as_deref(), 1000)
                        .await
                    {
                        Ok(page) => page,
                        Err(error) if workspace_modal && error.is_conversation_inaccessible() => {
                            if !self.skip_changed_channel().await? {
                                return Ok(Outcome::Stopped);
                            }
                            if self.over_budget() {
                                break 'conversations;
                            }
                            continue 'conversations;
                        }
                        Err(error) => return Err(error.into()),
                    };
                    let members = self.progress.state["convo"]["member_ids"]
                        .as_array_mut()
                        .expect("members");
                    for member in array(&page["members"]) {
                        if !members.contains(member) {
                            members.push(member.clone());
                        }
                    }
                    self.progress.state["convo"]["members_cursor"] = next_cursor(&page);
                    let done = self.progress.state["convo"]["members_cursor"].is_null();
                    self.progress.state["convo"]["members_done"] = json!(done);
                    if done {
                        self.progress.entry_mut()["members"] =
                            json!(array(&self.progress.state["convo"]["member_ids"]).len());
                    }
                    if !self.commit(Operation::Save).await? {
                        return Ok(Outcome::Stopped);
                    }
                    if done || self.over_budget() {
                        break;
                    }
                }
                if truthy(&self.progress.state["convo"]["members_done"]) {
                    if workspace_modal && !self.channel_unchanged(&id).await? {
                        if !self.skip_changed_channel().await? {
                            return Ok(Outcome::Stopped);
                        }
                        if self.over_budget() {
                            break;
                        }
                        continue;
                    }
                    if (!self.progress.modal()
                        || !truthy(&self.progress.state["convo"]["resolved"]))
                        && !self.commit(Operation::Resolve).await?
                    {
                        return Ok(Outcome::Stopped);
                    }
                    if truthy(&self.progress.state["convo"]["skipped"]) {
                        if !self.advance().await? {
                            return Ok(Outcome::Stopped);
                        }
                    } else {
                        if self.progress.state["convo"].get("bounds").is_none()
                            && !self.commit(Operation::Bounds).await?
                        {
                            return Ok(Outcome::Stopped);
                        }
                        loop {
                            let result = if thread_pending(&self.progress.state["convo"]) {
                                if self.progress.modal() && !self.progress.dry_run() {
                                    self.thread_batch(&id).await
                                } else {
                                    self.replies(&id).await
                                }
                            } else if !truthy(&self.progress.state["convo"]["history_done"]) {
                                if self.progress.modal() {
                                    self.history_pipeline(&id).await
                                } else {
                                    self.history(&id).await
                                }
                            } else {
                                break;
                            };
                            let alive = match result {
                                Err(error)
                                    if self.progress.modal()
                                        && error
                                            .downcast_ref::<Error>()
                                            .is_some_and(Error::is_conversation_inaccessible) =>
                                {
                                    self.commit(Operation::SkipConversation(
                                        "This conversation is no longer accessible in Slack",
                                    ))
                                    .await?
                                }
                                result => result?,
                            };
                            if !alive {
                                return Ok(Outcome::Stopped);
                            }
                            if self.over_budget()
                                || truthy(&self.progress.state["convo"]["skipped"])
                            {
                                break;
                            }
                        }
                        if (truthy(&self.progress.state["convo"]["skipped"])
                            || (truthy(&self.progress.state["convo"]["history_done"])
                                && !thread_pending(&self.progress.state["convo"])))
                            && !self.advance().await?
                        {
                            return Ok(Outcome::Stopped);
                        }
                    }
                }
            }
            if !self.running().await? {
                return Ok(Outcome::Stopped);
            }
            if self.over_budget() {
                break;
            }
        }
        Ok(if self.commit(Operation::Save).await? {
            Outcome::Continue
        } else {
            Outcome::Stopped
        })
    }
    async fn skip_changed_channel(&mut self) -> anyhow::Result<bool> {
        Ok(self
            .commit(Operation::SkipConversation(CHANNEL_CHANGED))
            .await?
            && self.advance().await?)
    }

    async fn channel_unchanged(&self, id: &str) -> anyhow::Result<bool> {
        match self.client.conversations_info(id).await {
            Ok(info) => {
                let channel = &info["channel"];
                Ok(channel["id"] == id
                    && channel["is_archived"] == false
                    && channel["is_private"] == self.progress.conversation()["is_private"])
            }
            Err(error) if error.is_conversation_inaccessible() => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    async fn advance(&mut self) -> anyhow::Result<bool> {
        self.progress.entry_mut()["done"] = json!(true);
        if self.progress.modal() {
            return self.commit(Operation::FinishConversation).await;
        }
        self.progress.state["convo_index"] =
            json!(integer(&self.progress.state["convo_index"]) + 1);
        self.progress.state["convo"] = Value::Null;
        self.progress.stats["current"] = Value::Null;
        self.commit(Operation::Save).await
    }
    async fn history(&mut self, id: &str) -> anyhow::Result<bool> {
        let convo = &self.progress.state["convo"];
        let oldest = slack_ts(&convo["bounds"]["oldest"]);
        let latest = slack_ts(&convo["bounds"]["latest"]);
        let cursor = present(&convo["history_cursor"]);
        let page = self
            .client
            .conversations_history(
                id,
                Bounds {
                    oldest: oldest.as_deref(),
                    latest: latest.as_deref(),
                },
                cursor.as_deref(),
                200,
            )
            .await?;
        self.progress.state["convo"]["history_cursor"] = next_cursor(&page);
        self.progress.state["convo"]["history_done"] =
            json!(self.progress.state["convo"]["history_cursor"].is_null());
        self.commit(Operation::History(page["messages"].clone()))
            .await
    }
    async fn history_pipeline(&mut self, id: &str) -> anyhow::Result<bool> {
        let client = self.client.clone();
        let convo = &self.progress.state["convo"];
        let oldest = slack_ts(&convo["bounds"]["oldest"]);
        let latest = slack_ts(&convo["bounds"]["latest"]);
        let bounds = Bounds {
            oldest: oldest.as_deref(),
            latest: latest.as_deref(),
        };
        let cursor = present(&convo["history_cursor"]);
        let mut page = client
            .conversations_history(id, bounds, cursor.as_deref(), 1000)
            .await?;
        loop {
            let cursor = next_cursor(&page);
            self.progress.state["convo"]["history_cursor"] = cursor.clone();
            self.progress.state["convo"]["history_done"] = json!(cursor.is_null());
            let messages = std::mem::take(&mut page["messages"]);
            let Some(cursor) = present(&cursor).filter(|_| !self.over_budget()) else {
                return self.commit(Operation::History(messages)).await;
            };
            let prefetch = client.conversations_history(id, bounds, Some(&cursor), 1000);
            let deadline = self.deadline;
            let publish = async {
                if !self.commit(Operation::History(messages)).await? {
                    return Ok::<_, anyhow::Error>((false, false));
                }
                while !truthy(&self.progress.state["convo"]["skipped"])
                    && thread_pending(&self.progress.state["convo"])
                    && !self.over_budget()
                {
                    if !self.thread_batch(id).await? {
                        return Ok((false, false));
                    }
                }
                Ok((true, truthy(&self.progress.state["convo"]["skipped"])))
            };
            let prefetched = {
                tokio::pin!(prefetch, publish);
                tokio::select! {
                    committed = &mut publish => {
                        let (alive, skipped) = committed?;
                        if !alive { return Ok(false) }
                        if Instant::now() >= deadline || skipped {
                            return Ok(true)
                        }
                        prefetch.await
                    }
                    next = &mut prefetch => {
                        if !publish.await?.0 { return Ok(false) }
                        next
                    }
                }
            };
            if self.over_budget() || truthy(&self.progress.state["convo"]["skipped"]) {
                return Ok(true);
            }
            page = prefetched?;
        }
    }

    async fn thread_batch(&mut self, id: &str) -> anyhow::Result<bool> {
        if self.progress.state["convo"]["thread_pages_done"] == true
            && !self.commit(Operation::FinishThread).await?
        {
            return Ok(false);
        }
        let convo = &self.progress.state["convo"];
        let oldest = slack_ts(&convo["bounds"]["oldest"]);
        let latest = slack_ts(&convo["bounds"]["latest"]);
        let mut threads = Vec::new();
        if let Some(ts) = present(&convo["thread_ts"]) {
            threads.push((ts, present(&convo["thread_cursor"])));
        }
        threads.extend(
            array(&convo["thread_queue"])
                .iter()
                .take(4 - threads.len())
                .filter_map(|thread| Some((present(&thread["ts"])?, None))),
        );
        let mut workers = tokio::task::JoinSet::new();
        let mut streams = Vec::new();
        for (ts, mut cursor) in threads {
            let (sender, receiver) = tokio::sync::mpsc::channel(1);
            streams.push((ts.clone(), receiver));
            let (client, id, oldest, latest) = (
                self.client.clone(),
                id.to_owned(),
                oldest.clone(),
                latest.clone(),
            );
            workers.spawn(async move {
                let bounds = Bounds {
                    oldest: oldest.as_deref(),
                    latest: latest.as_deref(),
                };
                loop {
                    let page = match client
                        .conversations_replies(&id, &ts, bounds, cursor.as_deref(), 1000)
                        .await
                    {
                        Err(error) if error.is_reply_target_missing() => {
                            Ok(json!({"messages": []}))
                        }
                        other => other,
                    };
                    cursor = page
                        .as_ref()
                        .ok()
                        .and_then(|page| present(&next_cursor(page)));
                    if sender.send(page).await.is_err() || cursor.is_none() {
                        break;
                    }
                }
            });
        }
        for (ts, mut pages) in streams {
            if self.progress.state["convo"]["thread_ts"].is_null() {
                self.begin_thread();
            }
            anyhow::ensure!(
                self.progress.state["convo"]["thread_ts"] == ts,
                "Slack thread queue changed"
            );
            loop {
                let page = pages
                    .recv()
                    .await
                    .ok_or_else(|| anyhow::anyhow!("Slack thread fetch stopped"))??;
                self.progress.state["convo"]["thread_cursor"] = next_cursor(&page);
                let done = self.progress.state["convo"]["thread_cursor"].is_null();
                self.progress.state["convo"]["thread_pages_done"] = json!(done);
                if !self
                    .commit(Operation::Replies(page["messages"].clone()))
                    .await?
                {
                    return Ok(false);
                }
                if truthy(&self.progress.state["convo"]["skipped"]) {
                    return Ok(true);
                }
                if done {
                    if !self.commit(Operation::FinishThread).await? {
                        return Ok(false);
                    }
                    break;
                }
                if self.over_budget() {
                    return Ok(true);
                }
            }
            if self.over_budget() {
                break;
            }
        }
        Ok(true)
    }

    fn begin_thread(&mut self) {
        let convo = &mut self.progress.state["convo"];
        let parent = convo["thread_queue"]
            .as_array_mut()
            .expect("thread queue")
            .remove(0);
        convo["thread_ts"] = parent["ts"].clone();
        convo["thread_message_id"] = parent["message_id"].clone();
        convo["thread_cursor"] = Value::Null;
        convo["thread_state"] = if parent["anchor"].is_null() {
            json!({})
        } else {
            json!({"anchor": parent["anchor"]})
        };
    }

    async fn replies(&mut self, id: &str) -> anyhow::Result<bool> {
        if self.progress.state["convo"]["thread_ts"].is_null() {
            self.begin_thread();
        }
        let convo = &self.progress.state["convo"];
        let ts = string(&convo["thread_ts"]);
        let oldest = slack_ts(&convo["bounds"]["oldest"]);
        let latest = slack_ts(&convo["bounds"]["latest"]);
        let cursor = present(&convo["thread_cursor"]);
        let page = match self
            .client
            .conversations_replies(
                id,
                &ts,
                Bounds {
                    oldest: oldest.as_deref(),
                    latest: latest.as_deref(),
                },
                cursor.as_deref(),
                200,
            )
            .await
        {
            Err(error) if error.is_reply_target_missing() => json!({"messages": []}),
            other => other?,
        };
        self.progress.state["convo"]["thread_cursor"] = next_cursor(&page);
        if !self
            .commit(Operation::Replies(page["messages"].clone()))
            .await?
        {
            return Ok(false);
        }
        if self.progress.state["convo"]["thread_cursor"].is_null() {
            if !self.commit(Operation::FinishThread).await? {
                return Ok(false);
            }
            for key in ["thread_ts", "thread_message_id", "thread_cursor"] {
                self.progress.state["convo"][key] = Value::Null;
            }
            self.progress.state["convo"]["thread_state"] = json!({});
            return self.commit(Operation::Save).await;
        }
        Ok(true)
    }
}

pub fn string(value: &Value) -> String {
    value.as_str().map(str::to_owned).unwrap_or_default()
}
pub fn present(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}
pub fn integer(value: &Value) -> i64 {
    value.as_i64().unwrap_or(0)
}
pub fn truthy(value: &Value) -> bool {
    !value.is_null() && *value != false
}
pub fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or(&[])
}
pub fn add(value: &mut Value, delta: i64) {
    *value = json!(integer(value) + delta);
}
pub fn conversation_type(v: &Value) -> &'static str {
    if truthy(&v["is_im"]) {
        "im"
    } else if truthy(&v["is_mpim"]) {
        "mpim"
    } else if truthy(&v["is_private"]) {
        "private_channel"
    } else {
        "public_channel"
    }
}
fn thread_pending(convo: &Value) -> bool {
    present(&convo["thread_ts"]).is_some() || !array(&convo["thread_queue"]).is_empty()
}
fn next_cursor(page: &Value) -> Value {
    present(&page["response_metadata"]["next_cursor"]).map_or(Value::Null, |s| json!(s))
}
fn slack_ts(value: &Value) -> Option<String> {
    value.as_f64().map(|v| format!("{v:.6}"))
}
fn merge(target: &mut Value, source: &Value) {
    if let (Some(target), Some(source)) = (target.as_object_mut(), source.as_object()) {
        for (key, value) in source {
            if let Some(old) = target.get_mut(key)
                && old.is_object()
                && value.is_object()
            {
                merge(old, value);
            } else {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}
fn without_lease(mut state: Value) -> Value {
    if let Some(state) = state.as_object_mut() {
        state.remove("step_lease_token");
        state.remove("step_started_at");
    }
    state
}
