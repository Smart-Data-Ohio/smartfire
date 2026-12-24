//! `app/models/search_query.rb` and the bounded window in `SearchesController#set_messages`.
//! Owns read-only side-section queries; event/thread mutations stay with their owners.
use crate::sql::query_all;
use crate::{Connection, Message, Result, Timestamp};
use jiff::{
    civil::{Date, Time},
    tz::TimeZone,
};
use rails_compat::unicode;
use regex::Regex;
use rusqlite::types::Value;
use serde::Serialize;
use std::sync::LazyLock;
static OPERATORS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[ \t\n\x0b\x0c\r])((from_id|in_id|mentions|sort|from|in|has|before|after|on|is):([^ \t\n\x0b\x0c\r]+))")
        .unwrap()
});
mod word_ranges;
use word_ranges::WORD_RANGES;
fn word_character(character: char) -> bool {
    let point = character as u32;
    WORD_RANGES
        .binary_search_by(|&(start, end)| {
            if end < point {
                std::cmp::Ordering::Less
            } else if start > point {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}
static SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{White_Space}+").unwrap());
static DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$").unwrap());
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Chip {
    pub token: String,
    pub label: String,
    pub remove_query: String,
}
#[derive(Debug, Clone, Default)]
pub struct SearchQuery {
    pub raw: String,
    pub text: String,
    pub from_names: Vec<String>,
    pub in_rooms: Vec<String>,
    pub author_ids: Vec<i64>,
    pub channel_ids: Vec<i64>,
    pub mentions_me: bool,
    pub sort: SearchSort,
    pub has_values: Vec<String>,
    pub before_date: Option<Date>,
    pub after_date: Option<Date>,
    pub on_date: Option<Date>,
    pub thread_only: bool,
    pub chips: Vec<Chip>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchSort {
    #[default]
    Newest,
    Oldest,
    Relevance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchCursor {
    Message {
        created_at: Timestamp,
        id: i64,
    },
    Relevance {
        score: u32,
        created_at: Timestamp,
        id: i64,
    },
}

#[derive(Debug)]
pub struct SortedSearchPage {
    pub page: SearchPage,
    pub next: Option<SearchCursor>,
}

#[derive(Debug)]
pub struct SearchPage {
    pub messages: Vec<Message>,
    pub has_more: bool,
}
fn squish(s: &str) -> String {
    SPACE.replace_all(s, " ").trim().into()
}
fn like(s: &str) -> String {
    format!(
        "%{}%",
        unicode::downcase(s)
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}
/// The start of `date` in `zone`, or `None` past the last representable instant (a date
/// operator accepts any four-digit year, and `9999-12-31` can't be held in every zone). Such a
/// bound lies after every message, as Ruby's unbounded dates do.
fn midnight(date: Date, zone: &TimeZone) -> Option<Timestamp> {
    crate::slash_commands::time_parser::local_datetime(date.to_datetime(Time::MIN), zone)
}

/// The start of the day after `date` in `zone`, or `None` past the last representable instant.
fn next_midnight(date: Date, zone: &TimeZone) -> Option<Timestamp> {
    midnight(date.checked_add(jiff::Span::new().days(1)).ok()?, zone)
}
impl SearchQuery {
    /// The longest query, in characters, which also keeps its SQL (one term per word and name
    /// filter) well inside SQLite's limits. The parser reads no further; callers that can refuse one
    /// check [`Self::too_long`] first.
    pub const MAX_CHARS: usize = 500;

    pub fn too_long(raw: &str) -> bool {
        raw.chars().nth(Self::MAX_CHARS).is_some()
    }

    /// The pinned Rails grammar, with unrecognized operators left as literal text.
    pub fn parse(raw: &str) -> Self {
        Self::parse_with_operators(raw, false)
    }

    /// The SPA grammar adds stable IDs, mentions, audio/video filters and sorting.
    pub fn parse_extended(raw: &str) -> Self {
        Self::parse_with_operators(raw, true)
    }

    fn parse_with_operators(raw: &str, extended: bool) -> Self {
        let mut q = Self {
            raw: raw.into(),
            ..Default::default()
        };
        // Each operator copies the query for its chip.
        let raw = raw
            .char_indices()
            .nth(Self::MAX_CHARS)
            .map_or(raw, |(end, _)| &raw[..end]);
        let mut remaining = raw.to_string();
        for captures in OPERATORS.captures_iter(raw) {
            let token = &captures[1];
            let name = &captures[2];
            let value = &captures[3];
            if !extended && ["from_id", "in_id", "mentions", "sort"].contains(&name) {
                continue;
            }
            let cleaned = match name {
                "from" | "in" => {
                    let value = value
                        .strip_prefix(if name == "from" { '@' } else { '#' })
                        .unwrap_or(value)
                        .trim_end_matches([',', '.', '!', '?', ';', ':', ')']);
                    if campfire_richtext::ruby::is_blank(value) {
                        None
                    } else {
                        Some(value.to_string())
                    }
                }
                "from_id" | "in_id" => value
                    .parse::<i64>()
                    .ok()
                    .filter(|id| (1..=9_007_199_254_740_991).contains(id))
                    .map(|id| id.to_string()),
                "mentions" => value.eq_ignore_ascii_case("me").then(|| "me".into()),
                "sort" => {
                    let value = value.to_lowercase();
                    ["newest", "oldest", "relevance"]
                        .contains(&value.as_str())
                        .then_some(value)
                }
                "has" => {
                    let value = value.to_lowercase();
                    (["link", "file", "image", "pin"].contains(&value.as_str())
                        || (extended && ["mention", "audio", "video"].contains(&value.as_str())))
                    .then_some(value)
                }
                "is" => value.eq_ignore_ascii_case("thread").then(|| "true".into()),
                _ => {
                    if DATE.is_match(value) && value.parse::<Date>().is_ok() {
                        Some(value.into())
                    } else {
                        None
                    }
                }
            };
            let Some(cleaned) = cleaned else { continue };
            match name {
                "from" => q.from_names.push(cleaned.clone()),
                "in" => q.in_rooms.push(cleaned.clone()),
                "from_id" => q.author_ids.push(cleaned.parse().unwrap()),
                "in_id" => q.channel_ids.push(cleaned.parse().unwrap()),
                "mentions" => q.mentions_me = true,
                "sort" => {
                    q.sort = match cleaned.as_str() {
                        "oldest" => SearchSort::Oldest,
                        "relevance" => SearchSort::Relevance,
                        _ => SearchSort::Newest,
                    }
                }
                "has" => {
                    if !q.has_values.contains(&cleaned) {
                        q.has_values.push(cleaned.clone())
                    }
                }
                "before" => q.before_date = cleaned.parse().ok(),
                "after" => q.after_date = cleaned.parse().ok(),
                "on" => q.on_date = cleaned.parse().ok(),
                "is" => q.thread_only = true,
                _ => unreachable!(),
            }
            q.chips.push(Chip {
                token: token.into(),
                label: format!("{name}: {cleaned}"),
                remove_query: squish(&raw.replacen(token, "", 1)),
            });
            remaining = remaining.replacen(token, "", 1);
        }
        q.text = squish(&remaining);
        q
    }
    pub fn text_tokens(&self) -> Vec<String> {
        self.text
            .split(|character| !word_character(character))
            .filter(|token| !token.is_empty())
            .map(str::to_owned)
            .collect()
    }
    pub fn filters(&self) -> bool {
        !self.from_names.is_empty()
            || !self.in_rooms.is_empty()
            || !self.author_ids.is_empty()
            || !self.channel_ids.is_empty()
            || self.mentions_me
            || !self.has_values.is_empty()
            || self.before_date.is_some()
            || self.after_date.is_some()
            || self.on_date.is_some()
            || self.thread_only
    }
    pub fn blank_query(&self) -> bool {
        self.text_tokens().is_empty() && !self.filters()
    }
    pub fn match_expression(&self) -> Option<String> {
        let tokens = self.text_tokens();
        (!tokens.is_empty()).then(|| {
            tokens
                .iter()
                .map(|w| format!("\"{w}\""))
                .collect::<Vec<_>>()
                .join(" ")
        })
    }
    fn sql(&self, zone: &TimeZone) -> Result<(String, Vec<Value>)> {
        let mut sql = String::from(
            "SELECT messages.* FROM messages INNER JOIN rooms ON rooms.id=messages.room_id",
        );
        let mut values = vec![];
        let expression = self.match_expression();
        if expression.is_some() {
            sql.push_str(" INNER JOIN message_search_index idx ON idx.rowid=messages.id");
        }
        sql.push_str(" WHERE rooms.deleted_at IS NULL AND messages.system_note=0");
        for (names, table, column) in [
            (&self.from_names, "users", "creator_id"),
            (&self.in_rooms, "rooms", "room_id"),
        ] {
            if !names.is_empty() {
                sql.push_str(&format!(
                    " AND messages.{column} IN (SELECT id FROM {table} WHERE "
                ));
                sql.push_str(
                    &vec![format!("LOWER({table}.name) LIKE ? ESCAPE '\\'"); names.len()]
                        .join(" OR "),
                );
                sql.push(')');
                values.extend(names.iter().map(|s| Value::from(like(s))));
            }
        }
        for (ids, column) in [
            (&self.author_ids, "creator_id"),
            (&self.channel_ids, "room_id"),
        ] {
            if !ids.is_empty() {
                sql.push_str(&format!(
                    " AND messages.{column} IN ({})",
                    crate::sql::placeholders(ids.len())
                ));
                values.extend(ids.iter().copied().map(Value::from));
            }
        }
        for has in &self.has_values {
            sql.push_str(match has.as_str(){
   "link"=>" AND EXISTS (SELECT 1 FROM action_text_rich_texts rt WHERE rt.record_type='Message' AND rt.record_id=messages.id AND rt.name='body' AND (rt.body LIKE '%href=%' OR rt.body LIKE '%http://%' OR rt.body LIKE '%https://%'))",
   "file"=>" AND (EXISTS (SELECT 1 FROM active_storage_attachments a WHERE a.record_type='Message' AND a.record_id=messages.id AND a.name IN ('attachment','attachments')) OR EXISTS (SELECT 1 FROM drive_attachments d WHERE d.message_id=messages.id))",
   "image"=>" AND EXISTS (SELECT 1 FROM active_storage_attachments a JOIN active_storage_blobs b ON b.id=a.blob_id WHERE a.record_type='Message' AND a.record_id=messages.id AND a.name IN ('attachment','attachments') AND b.content_type LIKE 'image/%')",
   "mention"=>" AND EXISTS (SELECT 1 FROM action_text_rich_texts rt WHERE rt.record_type='Message' AND rt.record_id=messages.id AND rt.name='body' AND search_mentions(rt.body,0))",
   "audio"=>" AND EXISTS (SELECT 1 FROM active_storage_attachments a JOIN active_storage_blobs b ON b.id=a.blob_id WHERE a.record_type='Message' AND a.record_id=messages.id AND a.name IN ('attachment','attachments') AND b.content_type LIKE 'audio/%')",
   "video"=>" AND EXISTS (SELECT 1 FROM active_storage_attachments a JOIN active_storage_blobs b ON b.id=a.blob_id WHERE a.record_type='Message' AND a.record_id=messages.id AND a.name IN ('attachment','attachments') AND b.content_type LIKE 'video/%')",
   "pin"=>" AND EXISTS (SELECT 1 FROM message_pins p WHERE p.message_id=messages.id)",_=>unreachable!(),
  });
        }
        // A bound past the last representable instant comes after every message: `before:`
        // then holds for all of them, and `after:`/`on:` for none.
        if let Some(date) = self.before_date
            && let Some(end) = midnight(date, zone)
        {
            sql.push_str(" AND messages.created_at < ?");
            values.push(end.to_db().into());
        }
        if let Some(date) = self.after_date {
            match next_midnight(date, zone) {
                Some(start) => {
                    sql.push_str(" AND messages.created_at >= ?");
                    values.push(start.to_db().into());
                }
                None => sql.push_str(" AND 0"),
            }
        }
        if let Some(date) = self.on_date {
            match midnight(date, zone) {
                Some(start) => {
                    sql.push_str(" AND messages.created_at >= ?");
                    values.push(start.to_db().into());
                    let resolved_date = start.jiff().to_zoned(zone.clone()).date();
                    if let Some(end) = next_midnight(resolved_date, zone) {
                        sql.push_str(" AND messages.created_at < ?");
                        values.push(end.to_db().into());
                    }
                }
                None => sql.push_str(" AND 0"),
            }
        }
        if self.thread_only {
            sql.push_str(" AND messages.thread_id IS NOT NULL");
        }
        if let Some(expression) = expression {
            sql.push_str(" AND idx.body MATCH ?");
            values.push(expression.into());
        }
        Ok((sql, values))
    }
    pub fn messages_for_user(
        &self,
        conn: &Connection,
        user: i64,
        zone: TimeZone,
        before: Option<i64>,
    ) -> Result<SearchPage> {
        if self.blank_query() {
            return Ok(SearchPage {
                messages: vec![],
                has_more: false,
            });
        }
        let key = match before {
            Some(before) => {
                let cursor = Message::find_reachable(conn, user, before)?;
                Some((cursor.created_at, cursor.id))
            }
            None => None,
        };
        self.messages_for_user_after(conn, user, zone, key)
    }
    /// ID-keyed paging, whether or not the cursor message still exists or is reachable.
    /// Relevance falls back to newest throughout this adapter because an ID can't encode
    /// its score. The SPA uses [`Self::messages_for_user_sorted`] for relevance.
    pub fn messages_for_user_after(
        &self,
        conn: &Connection,
        user: i64,
        zone: TimeZone,
        after: Option<(Timestamp, i64)>,
    ) -> Result<SearchPage> {
        let mut query = self.clone();
        if query.sort == SearchSort::Relevance {
            query.sort = SearchSort::Newest;
        }
        Ok(query
            .messages_for_user_sorted(
                conn,
                user,
                zone,
                after.map(|(created_at, id)| SearchCursor::Message { created_at, id }),
            )?
            .page)
    }

    /// Relevance counts FTS match spans in each message, independent of corpus statistics.
    /// Pages use descending (score, created_at, id) keys, stable while matches stay unchanged.
    /// The wire page is reversed; the SPA reverses it into display order.
    pub fn messages_for_user_sorted(
        &self,
        conn: &Connection,
        user: i64,
        zone: TimeZone,
        after: Option<SearchCursor>,
    ) -> Result<SortedSearchPage> {
        if self.blank_query() {
            return Ok(SortedSearchPage {
                page: SearchPage {
                    messages: vec![],
                    has_more: false,
                },
                next: None,
            });
        }
        if self.mentions_me || self.has_values.iter().any(|has| has == "mention") {
            register_mentions(conn)?;
        }
        let (mut sql, mut values) = self.sql(&zone)?;
        sql.push_str(" AND EXISTS (SELECT 1 FROM memberships mem WHERE mem.room_id=rooms.id AND mem.user_id=?)");
        values.push(user.into());
        sql.push_str(&format!(
            " AND (messages.thread_id IS NULL OR {})",
            super::channel_thread::readable_by_sql(
                "messages.thread_id",
                &format!("?{}", values.len())
            )
        ));
        if self.author_ids.is_empty() && self.from_names.is_empty() {
            sql.push_str(" AND ");
            sql.push_str(&super::ignore_policy::visible_sql(
                "?",
                "messages.creator_id",
            ));
            values.push(user.into());
        }
        if self.mentions_me {
            sql.push_str(" AND (EXISTS (SELECT 1 FROM action_text_rich_texts rt WHERE rt.record_type='Message' AND rt.record_id=messages.id AND rt.name='body' AND search_mentions(rt.body,?)) OR EXISTS (SELECT 1 FROM message_group_mentions gm WHERE gm.message_id=messages.id AND gm.user_id=?))");
            values.push(user.into());
            values.push(user.into());
        }
        let ranked = self.sort == SearchSort::Relevance && self.match_expression().is_some();
        if ranked {
            // Each highlighted span adds one character. Materialize it while the FTS cursor
            // is active, before filtering by the score in the keyset cursor.
            sql = sql.replacen("SELECT messages.*", "SELECT messages.id,messages.created_at,length(highlight(message_search_index,0,char(1),''))-length(idx.body) AS score", 1);
            sql = format!("WITH hits AS MATERIALIZED ({sql}) SELECT id,created_at,score FROM hits");
            if let Some(SearchCursor::Relevance {
                score,
                created_at,
                id,
            }) = after
            {
                sql.push_str(" WHERE (score,created_at,id)<(?,?,?)");
                values.extend([score.into(), created_at.to_db().into(), id.into()]);
            }
            sql.push_str(" ORDER BY score DESC,created_at DESC,id DESC LIMIT ?");
        } else {
            sql = sql.replacen(
                "SELECT messages.*",
                "SELECT messages.id,messages.created_at,0 AS score",
                1,
            );
            if let Some(SearchCursor::Message { created_at, id }) = after {
                sql.push_str(if self.sort == SearchSort::Oldest {
                    " AND (messages.created_at,messages.id)>(?,?)"
                } else {
                    " AND (messages.created_at,messages.id)<(?,?)"
                });
                values.extend([created_at.to_db().into(), id.into()]);
            }
            sql.push_str(if self.sort == SearchSort::Oldest {
                " ORDER BY messages.created_at ASC,messages.id ASC LIMIT ?"
            } else {
                " ORDER BY messages.created_at DESC,messages.id DESC LIMIT ?"
            });
        }
        values.push((super::message::PAGE_SIZE + 1).into());
        let page = |sql: &str| -> Result<Vec<(Timestamp, i64, u32)>> {
            query_all(conn, sql, rusqlite::params_from_iter(&values), |row| {
                Ok((row.get(1)?, row.get(0)?, row.get(2)?))
            })
        };
        let full = super::message::PAGE_SIZE as usize + 1;
        let mut keys = Vec::new();
        if !ranked
            && let Some(expression) = self.match_expression()
            && matches_many(conn, &expression)?
        {
            for window in NEARBY_WINDOWS {
                keys = page(&nearby(&sql, window, self.sort, after))?;
                if keys.len() == full {
                    break;
                }
            }
        }
        if keys.len() < full {
            keys = page(&sql)?;
        }
        let has_more = keys.len() > super::message::PAGE_SIZE as usize;
        keys.truncate(super::message::PAGE_SIZE as usize);
        let next = if !has_more {
            None
        } else {
            keys.last().map(|&(created_at, id, score)| {
                if ranked {
                    SearchCursor::Relevance {
                        score,
                        created_at,
                        id,
                    }
                } else {
                    SearchCursor::Message { created_at, id }
                }
            })
        };
        let messages = if keys.is_empty() {
            vec![]
        } else {
            let mut by_id = query_all(
                conn,
                &format!(
                    "SELECT * FROM messages WHERE id IN ({})",
                    crate::sql::placeholders(keys.len())
                ),
                rusqlite::params_from_iter(keys.iter().map(|&(_, id, _)| id)),
                Message::from_row,
            )?
            .into_iter()
            .map(|message| (message.id, message))
            .collect::<std::collections::HashMap<_, _>>();
            keys.iter()
                .rev()
                .filter_map(|(_, id, _)| by_id.remove(id))
                .collect()
        };
        Ok(SortedSearchPage {
            page: SearchPage { messages, has_more },
            next,
        })
    }
    pub fn messages_in_room(&self, conn: &Connection, room: i64) -> Result<Vec<Message>> {
        if self.blank_query() {
            return Ok(vec![]);
        }
        if self.mentions_me {
            return Ok(vec![]);
        }
        if self.has_values.iter().any(|has| has == "mention") {
            register_mentions(conn)?;
        }
        let (mut sql, mut values) = self.sql(&TimeZone::UTC)?;
        sql.push_str(" AND messages.room_id=? ORDER BY messages.created_at ASC,messages.id ASC");
        values.push(room.into());
        query_all(
            conn,
            &sql,
            rusqlite::params_from_iter(values),
            Message::from_row,
        )
    }
}

/// Preloaded scalar side-section rows; rendering never reads a room association.
#[derive(Debug)]
pub struct SearchSection {
    pub kind: &'static str,
    pub records: Vec<SearchSectionRecord>,
}
#[derive(Debug)]
pub struct SearchSectionRecord {
    pub id: i64,
    pub room_id: i64,
    pub room_type: String,
    pub room_name: Option<String>,
    pub title: String,
    pub time: Timestamp,
    pub status: Option<String>,
    pub cancelled: bool,
}
impl SearchQuery {
    pub fn sections_for_user(&self, conn: &Connection, user: i64) -> Result<Vec<SearchSection>> {
        if self.text_tokens().is_empty()
            || !self.author_ids.is_empty()
            || !self.from_names.is_empty()
            || self.mentions_me
            || self
                .has_values
                .iter()
                .any(|has| ["mention", "audio", "video"].contains(&has.as_str()))
        {
            return Ok(vec![]);
        }
        let mut sections = vec![];
        for kind in ["board-posts", "work-threads", "events"] {
            let events = kind == "events";
            let table = if events { "events" } else { "channel_threads" };
            let title = if events { "title" } else { "name" };
            let time = if events {
                "starts_at"
            } else {
                "last_activity_at"
            };
            let status = if events { "NULL" } else { "rec.work_status" };
            let cancelled = if events {
                "rec.cancelled_at IS NOT NULL"
            } else {
                "0"
            };
            let mut sql = format!(
                "SELECT rec.id,rec.room_id,rooms.type,rooms.name,rec.{title},rec.{time},{status},{cancelled} FROM {table} rec JOIN rooms ON rooms.id=rec.room_id WHERE rooms.deleted_at IS NULL AND EXISTS (SELECT 1 FROM memberships mem WHERE mem.room_id=rooms.id AND mem.user_id=?)"
            );
            if !events {
                sql.push_str(&format!(
                    " AND {}",
                    super::channel_thread::readable_by_sql("rec.id", "?1")
                ));
            }
            let mut values: Vec<Value> = vec![user.into()];
            let author = if events {
                "rec.organizer_id"
            } else {
                "rec.creator_id"
            };
            sql.push_str(" AND ");
            sql.push_str(&super::ignore_policy::visible_sql("?", author));
            values.push(user.into());
            if !events {
                sql.push_str(if kind == "board-posts" {
                    " AND rooms.type='Rooms::Board'"
                } else {
                    " AND rooms.type!='Rooms::Board' AND rec.work_status IS NOT NULL"
                });
            }
            if !self.in_rooms.is_empty() {
                sql.push_str(" AND (");
                sql.push_str(
                    &vec!["LOWER(rooms.name) LIKE ? ESCAPE '\\'"; self.in_rooms.len()].join(" OR "),
                );
                sql.push(')');
                values.extend(self.in_rooms.iter().map(|name| Value::from(like(name))));
            }
            if !self.channel_ids.is_empty() {
                sql.push_str(&format!(
                    " AND rooms.id IN ({})",
                    crate::sql::placeholders(self.channel_ids.len())
                ));
                values.extend(self.channel_ids.iter().copied().map(Value::from));
            }
            for token in self.text_tokens() {
                if events {
                    sql.push_str(" AND (LOWER(rec.title) LIKE ? ESCAPE '\\' OR LOWER(rec.description) LIKE ? ESCAPE '\\')");
                    values.push(like(&token).into());
                    values.push(like(&token).into());
                } else {
                    sql.push_str(" AND LOWER(rec.name) LIKE ? ESCAPE '\\'");
                    values.push(like(&token).into());
                }
            }
            sql.push_str(&format!(" ORDER BY rec.{time} DESC,rec.id DESC LIMIT 10"));
            let records = query_all(conn, &sql, rusqlite::params_from_iter(values), |r| {
                Ok(SearchSectionRecord {
                    id: r.get(0)?,
                    room_id: r.get(1)?,
                    room_type: r.get(2)?,
                    room_name: r.get(3)?,
                    title: r.get(4)?,
                    time: r.get(5)?,
                    status: r.get(6)?,
                    cancelled: r.get(7)?,
                })
            })?;
            if !records.is_empty() {
                sections.push(SearchSection { kind, records });
            }
        }
        Ok(sections)
    }
}

/// A word this many messages hold is searched near the page first ([`nearby`]).
const MANY_MATCHES: i64 = 2_000;

/// How many messages past the cursor [`nearby`] looks through, in turn.
const NEARBY_WINDOWS: [u32; 2] = [2_000, 10_000];

fn matches_many(conn: &Connection, expression: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT COUNT(*) FROM (SELECT 1 FROM message_search_index WHERE body MATCH ? LIMIT ?)",
        )?
        .query_row(rusqlite::params![expression, MANY_MATCHES], |row| {
            row.get::<_, i64>(0)
        })?
        == MANY_MATCHES)
}

/// `sql` (a search in date order) over only the `window` messages that come next in its order.
/// They precede every other message, so a page they fill is the page the whole search has. The
/// search alone checks and sorts every message with the word to show the first few.
fn nearby(sql: &str, window: u32, sort: SearchSort, after: Option<SearchCursor>) -> String {
    let (order, comparison, bound, edge) = if sort == SearchSort::Oldest {
        ("ASC", ">", "<=", "MAX")
    } else {
        ("DESC", "<", ">=", "MIN")
    };
    let start = match after {
        Some(SearchCursor::Message { created_at, id }) => format!(
            "WHERE (created_at,id){comparison}('{}',{id})",
            created_at.to_db()
        ),
        _ => String::new(),
    };
    let sql = sql.replacen(
        " AND idx.body MATCH ?",
        &format!(" AND idx.body MATCH ? AND idx.rowid{bound}(SELECT {edge}(id) FROM nearby) AND messages.id IN (SELECT id FROM nearby)"),
        1,
    );
    format!(
        "WITH nearby AS MATERIALIZED (SELECT id FROM messages {start} ORDER BY created_at {order},id {order} LIMIT {window}) {sql}"
    )
}

/// Persisted mention attachments contain their user identity, independent of display names.
/// For anyone (user 0), a group mention counts whether or not it reached somebody: the author
/// mustn't learn who opted out.
fn register_mentions(conn: &Connection) -> Result<()> {
    use campfire_richtext::{attachables::MENTION_CONTENT_TYPE, dom::Dom};
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function(
        "search_mentions",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let html = ctx.get::<String>(0)?;
            // HTML tag names are case insensitive, including in imported messages.
            static ATTACHMENT: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
                regex::bytes::Regex::new("(?i-u:<action-text-attachment|data-group-mention)")
                    .unwrap()
            });
            if !ATTACHMENT.is_match(html.as_bytes()) {
                return Ok(false);
            }
            let user = ctx.get::<i64>(1)?;
            let mut dom = Dom::new();
            // One stored body that can't be parsed doesn't fail the search
            let Ok(root) = dom.parse_fragment(&html) else {
                return Ok(false);
            };
            Ok(dom.descendants(root).into_iter().any(|node| {
                (user == 0 && campfire_richtext::markdown::is_group_mention(&dom, node))
                    || (dom.local_name(node) == Some("action-text-attachment")
                        && dom.attr(node, "content-type") == Some(MENTION_CONTENT_TYPE)
                        && dom
                            .attr(node, "sgid")
                            .and_then(crate::rich_text::user_id_from_sgid)
                            .is_some_and(|id| user == 0 || id == user))
            }))
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_search_and_boosts_use_indexes_without_sorting() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::prepare(&mut conn, "production", &crate::SystemClock).unwrap();
        let (search, _) = SearchQuery::parse("has:pin").sql(&TimeZone::UTC).unwrap();
        for (sql, index) in [
            (format!("{search} ORDER BY messages.created_at DESC,messages.id DESC LIMIT 40"), "index_messages_on_created_at_and_id"),
            ("SELECT * FROM boosts WHERE message_id=1 ORDER BY created_at".into(), "index_boosts_on_message_id_and_created_at"),
            ("SELECT * FROM boosts WHERE message_id IN (SELECT value FROM json_each('[1,2]')) ORDER BY message_id,created_at,id".into(), "index_boosts_on_message_id_and_created_at"),
        ] {
            let plan = query_all(&conn, &format!("EXPLAIN QUERY PLAN {sql}"), [], |row| row.get::<_, String>(3)).unwrap().join("\n");
            assert!(plan.contains(index) && !plan.contains("TEMP B-TREE"), "{plan}");
        }
    }

    #[test]
    fn legacy_has_operators_preserve_filters_and_literal_text() {
        let query = SearchQuery::parse("has:LINK has:FILE has:IMAGE has:PIN has:pin hello");
        assert_eq!(query.text, "hello");
        assert_eq!(query.has_values, ["link", "file", "image", "pin"]);
        assert_eq!(
            query
                .chips
                .iter()
                .map(|chip| chip.label.as_str())
                .collect::<Vec<_>>(),
            [
                "has: link",
                "has: file",
                "has: image",
                "has: pin",
                "has: pin"
            ]
        );

        let raw = "from:@ in:# has:video has:AUDIO has:mention has:bogus is:board hello";
        let query = SearchQuery::parse(raw);
        assert_eq!(query.text, raw);
        assert!(query.has_values.is_empty());
        assert!(query.chips.is_empty());
        assert!(!query.filters());
    }

    #[test]
    fn extended_operators_are_literal_in_the_legacy_grammar() {
        let raw = "from_id:1 in_id:2 mentions:me sort:oldest hello";
        let query = SearchQuery::parse(raw);
        assert_eq!(query.text, raw);
        assert!(query.author_ids.is_empty());
        assert!(query.channel_ids.is_empty());
        assert!(!query.mentions_me);
        assert_eq!(query.sort, SearchSort::Newest);
        assert!(query.chips.is_empty());
    }

    #[test]
    fn extended_grammar_keeps_legacy_and_new_operators() {
        let query = SearchQuery::parse_extended(
            "from:@ada in:#designers from_id:1 in_id:2 mentions:me sort:oldest \
             has:LINK has:FILE has:IMAGE has:PIN has:MENTION has:AUDIO has:VIDEO \
             before:2026-03-11 after:2026-03-09 on:2026-03-10 is:thread has:bogus hello",
        );
        assert_eq!(query.text, "has:bogus hello");
        assert_eq!(query.from_names, ["ada"]);
        assert_eq!(query.in_rooms, ["designers"]);
        assert_eq!(query.author_ids, [1]);
        assert_eq!(query.channel_ids, [2]);
        assert!(query.mentions_me);
        assert_eq!(query.sort, SearchSort::Oldest);
        assert_eq!(
            query.has_values,
            ["link", "file", "image", "pin", "mention", "audio", "video"]
        );
        assert_eq!(query.before_date, Some("2026-03-11".parse().unwrap()));
        assert_eq!(query.after_date, Some("2026-03-09".parse().unwrap()));
        assert_eq!(query.on_date, Some("2026-03-10".parse().unwrap()));
        assert!(query.thread_only);
        assert_eq!(query.chips.len(), 17);
    }

    #[test]
    fn word_ranges_match_the_pinned_ruby_runtime() {
        let oracle: serde_json::Value =
            serde_json::from_str(include_str!("../../../../vectors/messaging/search.json"))
                .unwrap();
        assert_eq!(
            serde_json::to_value(WORD_RANGES).unwrap(),
            oracle["word_ranges"]
        );
    }

    /// Ruby's dates run past year 9999, so a bound there just lies after every message.
    #[test]
    fn dates_past_the_last_instant_bound_after_every_message() {
        let kiritimati = TimeZone::get("Pacific/Kiritimati").unwrap();
        for zone in [TimeZone::UTC, kiritimati] {
            let sql = |raw: &str| SearchQuery::parse(raw).sql(&zone).unwrap();
            let (after, values) = sql("after:9999-12-31");
            assert!(after.ends_with(" AND 0"), "{after}");
            assert!(values.is_empty());
            let (on, _) = sql("on:9999-12-31");
            assert!(on.contains(" AND 0") || !on.contains("< ?"), "{on}");
            let (before, _) = sql("before:9999-12-31 hello");
            assert!(before.contains("MATCH ?"), "{before}");
            let (ordinary, values) = sql("after:2026-01-01 before:2026-02-01");
            assert!(ordinary.contains("created_at >= ?") && ordinary.contains("created_at < ?"));
            assert_eq!(values.len(), 2);
        }
    }
}

#[cfg(test)]
#[path = "../tests/private_thread_readers_test.rs"]
mod private_thread_readers_test;
