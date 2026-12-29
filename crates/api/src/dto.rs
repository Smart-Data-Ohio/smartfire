//! The domain rows as `campfire_api_types` puts them on the wire. Everything here reads; nothing
//! writes.

use std::collections::{BTreeSet, HashMap};

use campfire_api_types as api;
use campfire_app::app::AppState;
use campfire_db::models::direct_room_agent;
use campfire_db::{
    CachedStatements, Connection, Involvement, Membership, Message, MessagePin, Result, Role, Room,
    RoomType, Snapshot, StageRole, Status, Timestamp, User, UserStatusSettings,
};
use campfire_runtime::presenters::{self, Presenter, accounts, room_unread};
use rails_compat::Secrets;

pub(crate) use campfire_db::models::room_counts::{RoomCounts, notification_counts};

/// A [`Timestamp`] as the wire carries it: RFC 3339 in UTC with milliseconds.
pub fn time(time: Timestamp) -> String {
    time.to_wire()
}

/// A row version in UTC with exactly six fractional digits and `Z`, so string order is time order.
pub fn row_version(time: Timestamp) -> String {
    time.jiff().strftime("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

fn present(value: Option<&str>) -> Option<String> {
    value
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
}

/// The per-person facts a [`User`] row doesn't hold, read for a batch at once: who uploaded a
/// picture, each profile banner, each agent's badge, and each bot's resolved icon and picked bot
/// avatar.
#[derive(Default)]
pub struct UserExtras {
    avatars: BTreeSet<i64>,
    banners: HashMap<i64, Banner>,
    agents: HashMap<i64, api::AgentBadge>,
    icons: HashMap<i64, api::Icon>,
    bot_avatars: HashMap<i64, api::BotAvatarSpec>,
}

impl UserExtras {
    /// The extras for `users`.
    pub fn load<'a>(conn: &Connection, users: impl IntoIterator<Item = &'a User>) -> Result<Self> {
        let users: Vec<&User> = users.into_iter().collect();
        let ids: Vec<i64> = users.iter().map(|user| user.id).collect();
        let avatars = uploaded_avatars(conn, &ids)?;
        let banners = profile_banners(conn, &ids)?;
        let bots: Vec<i64> = users
            .iter()
            .filter(|user| user.is_bot())
            .map(|user| user.id)
            .collect();
        let agents = agent_badges(conn, &bots)?;
        let bot_avatars = campfire_db::BotAvatar::for_ids(conn, &bots)?
            .into_iter()
            .filter_map(|(id, row)| Some((id, crate::bot_avatars::spec(&row)?)))
            .collect();
        let icon_users: Vec<_> = users
            .iter()
            .filter(|user| user.is_bot() && !avatars.contains(&user.id) && user.icon_name.is_some())
            .collect();
        let custom_titles: HashMap<String, String> = if icon_users.is_empty() {
            HashMap::new()
        } else {
            conn.prepare_cached("SELECT name,title FROM workspace_icons")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut icons = HashMap::new();
        for user in icon_users {
            let name = user.icon_name.as_deref().unwrap();
            if let Some(mut icon) = avatar_icon(name, custom_titles.get(name).map(String::as_str)) {
                if icon.kind == api::IconKind::Custom {
                    icon.animated =
                        campfire_db::models::workspace_icon::WorkspaceIcon::animated_by_name(
                            conn, name,
                        )?;
                    if icon.animated {
                        icon.still_url = Some(format!("/icons/{name}?still=1"));
                    }
                }
                icons.insert(user.id, icon);
            }
        }
        Ok(Self {
            avatars,
            banners,
            agents,
            icons,
            bot_avatars,
        })
    }

    pub fn has_avatar(&self, user_id: i64) -> bool {
        self.avatars.contains(&user_id)
    }

    /// The bot's resolved avatar icon, as [`user`] sends it.
    pub fn avatar_icon(&self, user_id: i64) -> Option<&api::Icon> {
        self.icons.get(&user_id)
    }

    /// The bot's picked bot avatar, as [`user`] sends it.
    pub fn bot_avatar(&self, user_id: i64) -> Option<&api::BotAvatarSpec> {
        self.bot_avatars.get(&user_id)
    }

    /// The profile banner's image and first-frame paths, both `None` without one.
    pub fn banner_paths(
        &self,
        secrets: &Secrets,
        user_id: i64,
    ) -> (Option<String>, Option<String>) {
        banner_paths(secrets, user_id, self.banners.get(&user_id).copied())
    }
}

/// An attached profile banner: its blob, and whether it moves (and so has a still).
#[derive(Debug, Clone, Copy)]
pub struct Banner {
    pub blob_id: i64,
    pub animated: bool,
}

/// The banner's image path and, when it moves, its first frame's.
pub fn banner_paths(
    secrets: &Secrets,
    user_id: i64,
    banner: Option<Banner>,
) -> (Option<String>, Option<String>) {
    let Some(banner) = banner else {
        return (None, None);
    };
    let token = presenters::avatar_token(secrets, user_id);
    let url = campfire_routes::fresh_user_banner(&token, banner.blob_id, false);
    let still = banner
        .animated
        .then(|| campfire_routes::fresh_user_banner(&token, banner.blob_id, true));
    (Some(url), still)
}

/// Each of `ids`' profile banner (`has_one_attached :banner`), read with its blob's metadata.
pub fn profile_banners(conn: &Connection, ids: &[i64]) -> Result<HashMap<i64, Banner>> {
    Ok(ids_query(
        conn,
        r#"SELECT "active_storage_attachments"."record_id", "active_storage_blobs"."id", "active_storage_blobs"."metadata" FROM "active_storage_attachments" INNER JOIN "active_storage_blobs" ON "active_storage_blobs"."id" = "active_storage_attachments"."blob_id" WHERE "active_storage_attachments"."record_type" = 'User' AND "active_storage_attachments"."name" = 'banner' AND "active_storage_attachments"."record_id" IN ({})"#,
        ids,
        |row| {
            let metadata: Option<String> = row.get(2)?;
            let animated = metadata
                .and_then(|text| campfire_storage::Json::parse(&text).ok())
                .is_some_and(|metadata| {
                    matches!(
                        metadata.get(campfire_storage::branding::ANIMATED_KEY),
                        Some(campfire_storage::Json::Bool(true))
                    )
                });
            Ok((row.get(0)?, Banner { blob_id: row.get(1)?, animated }))
        },
    )?
    .into_iter()
    .collect())
}

/// The badge of each agent among the bot users `user_ids`, by user id.
pub fn agent_badges(conn: &Connection, user_ids: &[i64]) -> Result<HashMap<i64, api::AgentBadge>> {
    Ok(ids_query(
        conn,
        r#"SELECT "agents"."user_id", "agents"."id", "agents"."kind", "agents"."status", "agents"."suspended_at" IS NOT NULL, CASE WHEN "agents"."kind" = 'workspace' THEN NULL ELSE COALESCE("owner"."nickname", "owner"."name") END FROM "agents" LEFT JOIN "users" "owner" ON "owner"."id" = "agents"."owner_id" WHERE "agents"."user_id" IN ({})"#,
        user_ids,
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                api::AgentBadge {
                    agent_id: row.get(1)?,
                    kind: agent_kind(&row.get::<_, String>(2)?),
                    status: agent_status(&row.get::<_, String>(3)?),
                    suspended: row.get(4)?,
                    owner_name: row.get(5)?,
                },
            ))
        },
    )?
    .into_iter()
    .collect())
}

/// `agents.kind` on the wire (`AgentKind`: anything but `workspace` is personal).
pub fn agent_kind(kind: &str) -> api::AgentKind {
    match kind {
        "workspace" => api::AgentKind::Workspace,
        _ => api::AgentKind::Personal,
    }
}

/// `agents.status` on the wire. The model only stores `Agent::STATUSES`; anything else reads
/// as idle, as an unset status does.
pub fn agent_status(status: &str) -> api::AgentStatus {
    match status {
        "working" => api::AgentStatus::Working,
        "waiting" => api::AgentStatus::Waiting,
        "failed" => api::AgentStatus::Failed,
        _ => api::AgentStatus::Idle,
    }
}

/// `users.icon_name` resolved as the classic avatar does (`resolve_avatar_icon`): a brand logo,
/// else a workspace icon, else the built-in icon or emoji of that name.
fn avatar_icon(name: &str, custom_title: Option<&str>) -> Option<api::Icon> {
    use campfire_presentation::helpers::AvatarIcon;
    let builtin = campfire_presentation::messages::reactions::static_icon(name);
    let resolved = if matches!(builtin, Some(AvatarIcon::Image { brand: true, .. })) {
        builtin
    } else {
        custom_title
            .map(|title| AvatarIcon::Image {
                title: title.to_string(),
                url: format!("/icons/{name}"),
                brand: false,
            })
            .or(builtin)
    };
    Some(match resolved? {
        AvatarIcon::Emoji { title, character } => api::Icon {
            name: name.to_string(),
            title,
            kind: api::IconKind::Emoji,
            character: Some(character),
            image_url: None,
            animated: false,
            still_url: None,
        },
        AvatarIcon::Image { title, url, brand } => api::Icon {
            name: name.to_string(),
            title,
            kind: if brand {
                api::IconKind::Brand
            } else {
                api::IconKind::Custom
            },
            character: None,
            still_url: Some(url.clone()),
            image_url: Some(url),
            animated: false,
        },
    })
}

/// A person as the wire carries them, with their [`UserExtras`].
pub fn user(
    settings: &UserStatusSettings,
    secrets: &Secrets,
    now: Timestamp,
    extras: &UserExtras,
) -> api::User {
    let user = &settings.user;
    let expired = settings
        .custom_status_expires_at
        .is_some_and(|until| until <= now);
    let (emoji, text) = (
        present(settings.custom_status_emoji.as_deref()),
        present(settings.custom_status_text.as_deref()),
    );
    let custom_status =
        (!expired && (emoji.is_some() || text.is_some())).then(|| api::CustomStatus {
            emoji,
            text,
            expires_at: settings.custom_status_expires_at.map(time),
        });
    let (banner_url, banner_still_url) = extras.banner_paths(secrets, user.id);
    api::User {
        id: user.id,
        name: user.display_name().to_owned(),
        role: match user.role {
            Role::Member => api::UserRole::Member,
            Role::Administrator => api::UserRole::Administrator,
            Role::Bot | Role::WebhookAuthor => api::UserRole::Bot,
        },
        status: match user.status {
            Status::Active => api::UserStatus::Active,
            Status::Deactivated => api::UserStatus::Deactivated,
            Status::Banned => api::UserStatus::Banned,
        },
        bio: user.bio.clone(),
        avatar_url: presenters::avatar_path(secrets, user),
        has_avatar: extras.has_avatar(user.id),
        custom_status,
        avatar_icon: extras.icons.get(&user.id).cloned(),
        agent: extras.agents.get(&user.id).cloned(),
        bot_avatar: extras.bot_avatars.get(&user.id).cloned(),
        created_at: time(user.created_at),
        updated_at: row_version(user.updated_at),
        account_name: user.name.clone(),
        pronouns: user.pronouns.clone(),
        banner_url,
        banner_still_url,
    }
}

/// The directory entries for `ids` that exist, in id order, once each.
pub fn users(
    conn: &Connection,
    secrets: &Secrets,
    ids: impl IntoIterator<Item = i64>,
    now: Timestamp,
) -> Result<Vec<api::User>> {
    let ids: Vec<i64> = ids
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let settings = UserStatusSettings::for_ids(conn, &ids)?;
    let found: Vec<&UserStatusSettings> = ids.iter().filter_map(|id| settings.get(id)).collect();
    let extras = UserExtras::load(conn, found.iter().map(|settings| &settings.user))?;
    Ok(found
        .into_iter()
        .map(|settings| user(settings, secrets, now, &extras))
        .collect())
}

/// Who among `ids` uploaded a picture (`has_one_attached :avatar`).
pub fn uploaded_avatars(conn: &Connection, ids: &[i64]) -> Result<BTreeSet<i64>> {
    Ok(ids_query(
        conn,
        r#"SELECT "active_storage_attachments"."record_id" FROM "active_storage_attachments" WHERE "active_storage_attachments"."record_type" = 'User' AND "active_storage_attachments"."name" = 'avatar' AND "active_storage_attachments"."record_id" IN ({})"#,
        ids,
        |row| row.get(0),
    )?
    .into_iter()
    .collect())
}

pub fn room_kind(kind: RoomType) -> api::RoomKind {
    match kind {
        RoomType::Open => api::RoomKind::Open,
        RoomType::Closed => api::RoomKind::Closed,
        RoomType::Direct => api::RoomKind::Direct,
        RoomType::Voice => api::RoomKind::Voice,
        RoomType::Stage => api::RoomKind::Stage,
    }
}

/// The names a cross-room list's rows refer to, one per distinct `(room, thread)` pair, as the
/// classic pages name them: `Room::display_names_for` for the room and the thread's name. A
/// room or thread that no longer exists is left out.
pub fn conversation_names(
    conn: &Connection,
    viewer: &User,
    pairs: impl IntoIterator<Item = (i64, Option<i64>)>,
) -> Result<Vec<api::ConversationName>> {
    let pairs = pairs.into_iter().collect::<BTreeSet<_>>();
    let mut rooms = Vec::new();
    for room_id in pairs
        .iter()
        .map(|(room_id, _)| *room_id)
        .collect::<BTreeSet<_>>()
    {
        rooms.extend(Room::find_by_id(conn, room_id)?);
    }
    let names = Room::display_names_for(conn, &rooms, Some(viewer))?;
    let rooms = rooms
        .into_iter()
        .map(|room| (room.id, room))
        .collect::<HashMap<_, _>>();
    let mut out = Vec::with_capacity(pairs.len());
    for (room_id, thread_id) in pairs {
        let Some(room) = rooms.get(&room_id) else {
            continue;
        };
        let thread_name = match thread_id {
            Some(id) => match campfire_db::ChannelThread::find_by_id(conn, id)? {
                Some(thread)
                    if thread.room_id == room_id && thread.readable_by(conn, viewer.id)? =>
                {
                    Some(thread.name)
                }
                _ => continue,
            },
            None => None,
        };
        out.push(api::ConversationName {
            room_id,
            thread_id,
            room_kind: room_kind(room.room_type),
            room_name: names.get(&room_id).cloned().unwrap_or_default(),
            room_icon_name: room.icon_name.clone(),
            thread_name,
        });
    }
    Ok(out)
}

pub fn room(room: &Room) -> api::Room {
    api::Room {
        id: room.id,
        kind: room_kind(room.room_type),
        name: if room.direct() {
            None
        } else {
            room.name.clone()
        },
        icon_name: room.icon_name.clone(),
        creator_id: room.creator_id,
        created_at: time(room.created_at),
        updated_at: time(room.updated_at),
        topic: room.topic.clone(),
        voice_bitrate: room.voice_bitrate,
        voice_user_limit: room.voice_user_limit,
        announcement: room.announcement,
        posting_mode: posting_mode(room.posting_mode),
    }
}

pub fn posting_mode(mode: campfire_db::PostingMode) -> api::PostingMode {
    match mode {
        campfire_db::PostingMode::Normal => api::PostingMode::Normal,
        campfire_db::PostingMode::HumanOnly => api::PostingMode::HumanOnly,
        campfire_db::PostingMode::AgentOnly => api::PostingMode::AgentOnly,
        campfire_db::PostingMode::AdminOnly => api::PostingMode::AdminOnly,
    }
}

pub fn room_posting_mode(mode: api::PostingMode) -> campfire_db::PostingMode {
    match mode {
        api::PostingMode::Normal => campfire_db::PostingMode::Normal,
        api::PostingMode::HumanOnly => campfire_db::PostingMode::HumanOnly,
        api::PostingMode::AgentOnly => campfire_db::PostingMode::AgentOnly,
        api::PostingMode::AdminOnly => campfire_db::PostingMode::AdminOnly,
    }
}

pub fn membership(membership: &Membership) -> api::Membership {
    api::Membership {
        id: membership.id,
        room_id: membership.room_id,
        user_id: membership.user_id,
        involvement: match membership.involvement.unwrap_or(Involvement::Mentions) {
            Involvement::Invisible => api::Involvement::Invisible,
            Involvement::Nothing => api::Involvement::Nothing,
            Involvement::Muted => api::Involvement::Muted,
            Involvement::Mentions => api::Involvement::Mentions,
            Involvement::Everything => api::Involvement::Everything,
        },
        unread_at: membership.unread_at.map(time),
        last_read_message_id: membership.last_read_message_id,
        room_category_id: membership.room_category_id,
        favorite_position: membership.favorite_position,
        stage_role: membership.stage_role.map(|role| match role {
            StageRole::Listener => api::StageRole::Listener,
            StageRole::Speaker => api::StageRole::Speaker,
            StageRole::Host => api::StageRole::Host,
        }),
    }
}

/// Messages with their bodies rendered by one presenter, and what the timeline shows with them:
/// the attachment (`Presenter#attachment` and its blob row), reactions and boosts
/// (`message.boosts.ordered`, grouped as `MessageView#reaction_groups` does), the pin, the
/// forward, the thread indicator, the poll and the cards.
pub fn messages(
    conn: &Connection,
    app: &AppState,
    messages: &[Message],
) -> Result<Vec<api::MessageDTO>> {
    Ok(messages_and_fetches(conn, app, messages)?.0)
}

/// [`messages`], with the card fetches the read asks for: a page of messages requests them, as
/// the classic timeline does.
pub(crate) fn messages_and_fetches(
    conn: &Connection,
    app: &AppState,
    messages: &[Message],
) -> Result<(Vec<api::MessageDTO>, crate::cards::Fetches)> {
    messages_and_fetches_inner(conn, app, messages, false)
}

pub(crate) fn digest_messages(
    conn: &Connection,
    app: &AppState,
    messages: &[Message],
) -> Result<Vec<api::MessageDTO>> {
    Ok(messages_and_fetches_inner(conn, app, messages, true)?.0)
}

fn messages_and_fetches_inner(
    conn: &Connection,
    app: &AppState,
    messages: &[Message],
    digest: bool,
) -> Result<(Vec<api::MessageDTO>, crate::cards::Fetches)> {
    // When the read began: orders the polls and cards against `poll.updated` and
    // `message.cards` (`Poll::as_of`, `MessageDTO::cards_as_of`).
    let now = app.db.env().now();
    let as_of = time(now);
    let presenter = Presenter::new(conn, app, None);
    let page = if digest {
        presenter.preload_payload(messages)?
    } else {
        presenter.preload_plain_text(messages)?
    };
    let ids: Vec<i64> = messages.iter().map(|message| message.id).collect();
    let mut polls = crate::cards::polls(conn, &ids, now, &*app.storage.verifier)?;
    let mut fetches = crate::cards::Fetches::default();
    // A quoted source may be outside this page.
    let mut cards = crate::cards::cards(&presenter, conn, messages, now, &mut fetches)?;
    let presenter = page;
    let mut page_boosts = HashMap::<_, Vec<_>>::new();
    for boost in campfire_db::Boost::for_messages_ordered(conn, &ids)? {
        page_boosts.entry(boost.message_id).or_default().push(boost);
    }
    // Publication and delivery state share the pin batch; ordinary dispatches add no read
    // statements. Each join is on a unique key, so a message stays one row.
    let flags: Vec<(i64, bool, bool, bool)> = ids_query(
        conn,
        r#"SELECT m.id, pin.message_id IS NOT NULL, publication.id IS NOT NULL, delivery.message_id IS NOT NULL FROM messages m
           LEFT JOIN message_pins pin ON pin.message_id=m.id
           LEFT JOIN announcement_publications publication ON publication.source_message_id=m.id
           LEFT JOIN announcement_deliveries delivery ON delivery.message_id=m.id
           WHERE m.id IN ({})"#,
        &ids,
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let pinned: BTreeSet<i64> = flags
        .iter()
        .filter(|flag| flag.1)
        .map(|flag| flag.0)
        .collect();
    let published: BTreeSet<i64> = flags
        .iter()
        .filter(|flag| flag.2)
        .map(|flag| flag.0)
        .collect();
    let copies: BTreeSet<i64> = flags
        .iter()
        .filter(|flag| flag.3)
        .map(|flag| flag.0)
        .collect();
    struct FileRow {
        id: i64,
        name: String,
        blob_id: i64,
        spoiler: bool,
    }
    let file_rows = ids_query(
        conn,
        r#"SELECT record_id, id, name, blob_id, spoiler FROM active_storage_attachments WHERE record_type='Message' AND name IN ('attachment','attachments') AND record_id IN ({}) ORDER BY id"#,
        &ids,
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                FileRow {
                    id: row.get(1)?,
                    name: row.get(2)?,
                    blob_id: row.get(3)?,
                    spoiler: row.get(4)?,
                },
            ))
        },
    )?;
    let blobs: HashMap<_, _> = presenter
        .search_preloads
        .as_ref()
        .expect("both page presenters preload message files")
        .attachments
        .values()
        .flat_map(|files| &files.files)
        .map(|file| (file.blob.id, &file.blob))
        .collect();
    let mut files = HashMap::<i64, Vec<_>>::new();
    for (message_id, row) in file_rows {
        files.entry(message_id).or_default().push(row);
    }
    let threads = thread_indicators(conn, messages)?;
    let mut steps = message_steps(conn, &ids)?;
    let mut webhook_payloads = crate::webhooks::message_payloads(conn, app, &ids)?;
    messages
        .iter()
        .map(|message| {
            let rows = files.get(&message.id).map_or(&[][..], Vec::as_slice);
            let mut attachments = Vec::with_capacity(rows.len());
            for row in rows {
                if let Some(blob) = blobs.get(&row.blob_id) {
                    attachments.push(attachment(
                        row.id,
                        presenter.attachment_blob(message, blob, row.spoiler)?,
                        blob.content_type.as_deref(),
                        blob.byte_size,
                    ));
                }
            }
            let attachment = attachments.first().cloned();
            let attachments = rows
                .iter()
                .any(|row| row.name == "attachments")
                .then_some(attachments);
            let (reactions, boosts) = reactions_and_boosts(
                &presenter,
                page_boosts.get(&message.id).map_or(&[], Vec::as_slice),
            );
            let sound = if attachment.is_none() {
                presenter.message_sound(message)?.map(message_sound)
            } else {
                None
            };
            let (embeds, webhook) = webhook_payloads
                .remove(&message.id)
                .map_or((None, None), |payload| {
                    (Some(payload.embeds), Some(payload.attribution))
                });
            Ok(api::MessageDTO {
                id: message.id,
                room_id: message.room_id,
                thread_id: message.thread_id,
                creator_id: message.creator_id,
                ignored: None,
                client_message_id: message.client_message_id.clone(),
                body_html: inline_mentions(&presenter.rendered_body_html(message)?),
                sound,
                sticker: crate::stickers::message_sticker(conn, message)?,
                markdown_source: message.markdown_source.clone(),
                system_note: message.system_note,
                action: message.action,
                streaming: message.streaming,
                embeds_suppressed: message.embeds_suppressed,
                reply_to_message_id: message.reply_to_message_id,
                reply_target_deleted_at: message.reply_target_deleted_at.map(time),
                forwarded_from_message_id: message.forwarded_from_message_id,
                forwarded_at: message.forwarded_at.map(time),
                forward_note: present(message.forward_note.as_deref()),
                edited_at: message.edited_at.map(time),
                attachment,
                attachments,
                reactions,
                boosts,
                pinned: pinned.contains(&message.id),
                thread: threads.get(&message.id).cloned(),
                poll: polls.remove(&message.id),
                cards: cards.remove(&message.id).unwrap_or_default(),
                cards_as_of: as_of.clone(),
                steps: steps.remove(&message.id).unwrap_or_default(),
                created_at: time(message.created_at),
                updated_at: time(message.updated_at),
                published: published.contains(&message.id),
                announcement_copy: copies.contains(&message.id),
                announcement_source: None,
                spun_off_from: None,
                embeds,
                webhook,
            })
        })
        .collect::<Result<Vec<_>>>()
        .map(|dtos| {
            fetches.render_refreshes = presenter.take_render_refreshes();
            (dtos, fetches)
        })
}

fn message_sound(sound: &campfire_db::Sound) -> api::MessageSound {
    api::MessageSound {
        name: sound.name.into(),
        url: campfire_static_assets::asset_path(&sound.asset_path()),
        presentation: match sound.image {
            Some(image) => api::SoundPresentation::Image {
                url: campfire_static_assets::image_path(&image.asset_path()),
                width: image.width,
                height: image.height,
            },
            None => api::SoundPresentation::Text {
                text: sound.text.unwrap_or_default().into(),
            },
        },
    }
}

/// `agent_steps`' columns as [`agent_step`] reads them.
const STEP_COLUMNS: &str = r#""agent_steps"."id", "agent_steps"."message_id", "agent_steps"."name", "agent_steps"."status", "agent_steps"."input_summary", "agent_steps"."output_summary", "agent_steps"."duration_ms", "agent_steps"."position", "agent_steps"."created_at", "agent_steps"."updated_at""#;

/// One `agent_steps` row (selected as [`STEP_COLUMNS`]) as the wire carries it (`AgentStep#payload`).
fn agent_step(row: &rusqlite::Row<'_>) -> rusqlite::Result<api::AgentStep> {
    Ok(api::AgentStep {
        id: row.get(0)?,
        message_id: row.get(1)?,
        name: row.get(2)?,
        status: match row.get::<_, String>(3)?.as_str() {
            "running" => api::AgentStepStatus::Running,
            "done" => api::AgentStepStatus::Done,
            "failed" => api::AgentStepStatus::Failed,
            _ => api::AgentStepStatus::Pending,
        },
        input_summary: row.get(4)?,
        output_summary: row.get(5)?,
        duration_ms: row.get(6)?,
        position: row.get(7)?,
        created_at: time(row.get(8)?),
        updated_at: row_version(row.get(9)?),
    })
}

/// Each message's agent steps, in `(position, id)` order (`agent_steps/_steps.html`).
pub fn message_steps(conn: &Connection, ids: &[i64]) -> Result<HashMap<i64, Vec<api::AgentStep>>> {
    let mut steps: HashMap<i64, Vec<api::AgentStep>> = HashMap::new();
    for step in ids_query(
        conn,
        &format!(
            r#"SELECT {STEP_COLUMNS} FROM "agent_steps" WHERE "agent_steps"."message_id" IN ({{}}) ORDER BY "agent_steps"."position", "agent_steps"."id""#
        ),
        ids,
        agent_step,
    )? {
        steps.entry(step.message_id).or_default().push(step);
    }
    Ok(steps)
}

/// Runs `sql`, whose one `IN ({})` takes `ids`; nothing for no ids.
pub(crate) fn ids_query<T>(
    conn: &Connection,
    sql: &str,
    ids: &[i64],
    row: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = sql.replace("{}", "SELECT value FROM json_each(?1)");
    let mut statement = conn.prepare_cached(&sql)?;
    let rows = statement.query_map([serde_json::to_string(ids).expect("ids serialize")], row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// `AttachmentView` with its blob's type and size.
pub(crate) fn attachment(
    id: i64,
    view: campfire_presentation::messages::AttachmentView,
    content_type: Option<&str>,
    byte_size: i64,
) -> api::Attachment {
    use campfire_presentation::messages::AttachmentPreview;
    use campfire_presentation::messages::support::RubyNumber;
    let pixels = |number: Option<RubyNumber>| {
        number.map(|number| match number {
            RubyNumber::Int(value) => value,
            RubyNumber::Float(value) => value.round() as i64,
        })
    };
    let (preview, thumbnail_url) = match view.preview {
        AttachmentPreview::Image { thumb_url } => (api::AttachmentPreview::Image, Some(thumb_url)),
        AttachmentPreview::Video { poster_url } => (api::AttachmentPreview::Video, poster_url),
        AttachmentPreview::File => (api::AttachmentPreview::File, None),
    };
    api::Attachment {
        id: Some(id),
        spoiler: view.spoiler,
        filename: view.filename,
        content_type: present(content_type)
            .unwrap_or_else(|| "application/octet-stream".to_string()),
        byte_size,
        width: pixels(view.width),
        height: pixels(view.height),
        preview,
        url: view.blob_path,
        download_url: view.download_path,
        thumbnail_url,
    }
}

/// `message.boosts.ordered`: the reactions grouped by content, in order of first reaction, with
/// each group's distinct reactors (`MessageView#reaction_groups`), and the free-text boosts.
fn reactions_and_boosts(
    presenter: &Presenter<'_>,
    rows: &[campfire_db::Boost],
) -> (Vec<api::Reaction>, Vec<api::Boost>) {
    use campfire_presentation::helpers::AvatarIcon;
    let (mut reactions, mut boosts) = (Vec::<api::Reaction>::new(), Vec::new());
    for boost in rows {
        let Some(reaction) =
            campfire_presentation::messages::reactions::resolve(&boost.content, presenter)
        else {
            boosts.push(api::Boost {
                id: boost.id,
                booster_id: boost.booster_id,
                content: boost.content.clone(),
                created_at: time(boost.created_at),
            });
            continue;
        };
        match reactions
            .iter_mut()
            .find(|group| group.content == boost.content)
        {
            Some(group) => {
                if !group.reactor_ids.contains(&boost.booster_id) {
                    group.reactor_ids.push(boost.booster_id);
                }
            }
            None => reactions.push(api::Reaction {
                content: boost.content.clone(),
                title: sentence_case(&reaction.title),
                image_url: match reaction.icon {
                    Some(AvatarIcon::Image { url, .. }) => Some(url),
                    _ => None,
                },
                reactor_ids: vec![boost.booster_id],
            }),
        }
    }
    (reactions, boosts)
}

/// A reaction's tooltip name read alike for every kind: a quick reaction's label ("Thumbs up"),
/// an emoji's stored name ("thumbs_up") or an icon's title all start with a capital, with
/// spaces for underscores.
fn sentence_case(title: &str) -> String {
    let spaced = title.replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => spaced,
    }
}

/// The body with each mention's `<div class="mention …">` wrapper as a `<span>`: inside a `<p>`,
/// an HTML parser closes the paragraph at a `<div>`, splitting the sentence. Only the JSON copy
/// changes; the classic pages render the body as before.
pub(crate) fn inline_mentions(html: &str) -> String {
    const OPEN: &str = r#"<div class="mention"#;
    if !html.contains(OPEN) {
        return html.to_owned();
    }
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let wrapper = &rest[start..];
        match matching_close(wrapper) {
            Some(close) => {
                // `<div` → `<span`, and its own `</div>` → `</span>`; anything nested stays.
                out.push_str("<span");
                out.push_str(&wrapper["<div".len()..close]);
                out.push_str("</span>");
                rest = &wrapper[close + "</div>".len()..];
            }
            None => {
                // Unbalanced: leave the rest as it is.
                out.push_str(wrapper);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// The offset of the `</div>` that closes the `<div` at the start of `html`, counting the
/// `<div>`s nested inside it.
fn matching_close(html: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut at = 0;
    while at < html.len() {
        let tail = &html[at..];
        if tail.starts_with("</div>") {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(at);
            }
            at += "</div>".len();
        } else if tail.starts_with("<div")
            && tail[4..].starts_with(|c: char| c == '>' || c.is_whitespace())
        {
            depth += 1;
            at += "<div".len();
        } else {
            at += tail.chars().next().map_or(1, char::len_utf8);
        }
    }
    None
}

/// The message's reactions and boosts after a change (`MessageReactions`).
pub fn message_reactions(
    conn: &Connection,
    app: &AppState,
    message: &Message,
) -> Result<api::MessageReactions> {
    let presenter = Presenter::new(conn, app, None);
    let (reactions, boosts) = reactions_and_boosts(
        &presenter,
        &campfire_db::Boost::for_message_ordered(conn, message.id)?,
    );
    Ok(api::MessageReactions {
        message_id: message.id,
        room_id: message.room_id,
        thread_id: message.thread_id,
        reactions,
        boosts,
        updated_at: time(message.updated_at),
    })
}

/// The pin state after a pin or unpin (`PinState`).
pub fn pin_state(conn: &Connection, message: &Message, viewer: i64) -> Result<api::PinState> {
    Ok(api::PinState {
        message_id: message.id,
        room_id: message.room_id,
        pinned: MessagePin::pinned(conn, message.id)?,
        pin_count: MessagePin::count_for_viewer(conn, message.room_id, viewer)?,
    })
}

/// `GET /api/v1/rooms/:id/pins`: newest first, at most `MessagePin::MAX_PER_ROOM`, with the
/// messages and the people.
pub fn pin_list(
    conn: &Connection,
    app: &AppState,
    room_id: i64,
    viewer_id: i64,
    now: Timestamp,
) -> Result<api::PinList> {
    let mut statement = conn.prepare_cached(
        &format!(r#"SELECT message_pins.message_id,message_pins.pinner_id,message_pins.created_at FROM message_pins JOIN messages m ON m.id=message_pins.message_id WHERE message_pins.room_id=? AND (m.thread_id IS NULL OR {}) ORDER BY message_pins.created_at DESC,message_pins.id DESC LIMIT ?"#, campfire_db::channel_thread::readable_by_sql("m.thread_id", "?2")),
    )?;
    let pins: Vec<(i64, i64, Timestamp)> = statement
        .query_map(
            rusqlite::params![room_id, viewer_id, campfire_db::message_pin::MAX_PER_ROOM],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?
        .collect::<rusqlite::Result<_>>()?;
    let ids: Vec<_> = pins.iter().map(|pin| pin.0).collect();
    let mut by_id: HashMap<_, _> = Message::for_ids(conn, &ids)?
        .into_iter()
        .map(|m| (m.id, m))
        .collect();
    let pinned: Vec<_> = ids.iter().filter_map(|id| by_id.remove(id)).collect();
    let messages = messages_for_viewer(conn, app, &pinned, viewer_id)?;
    // A pin whose message is gone (or doesn't render) is left out, so every pin has its message.
    let listed: BTreeSet<i64> = messages.iter().map(|message| message.id).collect();
    let pins: Vec<_> = pins
        .into_iter()
        .filter(|(message_id, _, _)| listed.contains(message_id))
        .collect();
    let people: Vec<i64> = pins
        .iter()
        .map(|(_, pinner, _)| *pinner)
        .chain(pinned.iter().map(|message| message.creator_id))
        .collect();
    Ok(api::PinList {
        pins: pins
            .into_iter()
            .map(|(message_id, pinner_id, pinned_at)| api::Pin {
                message_id,
                pinner_id,
                pinned_at: time(pinned_at),
            })
            .collect(),
        messages,
        users: users(conn, &app.secrets, people, now)?,
    })
}

/// One of the viewer's `saved_items`.
pub fn saved_item(item: &campfire_db::SavedItem) -> api::SavedItem {
    api::SavedItem {
        id: item.id,
        message_id: item.message_id,
        status: if item.status == "done" {
            api::SavedStatus::Done
        } else {
            api::SavedStatus::InProgress
        },
        remind_at: item.remind_at.map(time),
        reminded_at: item.reminded_at.map(time),
        created_at: time(item.created_at),
    }
}

/// The reply indicators of the root messages that started a thread: `channel_threads`'
/// `messages_count` and `last_activity_at`, and the latest three distinct repliers (replies as
/// `messages_count` counts them: no system notes, nothing still streaming).
fn thread_indicators(
    conn: &Connection,
    messages: &[Message],
) -> Result<HashMap<i64, api::ThreadIndicator>> {
    let roots: Vec<i64> = messages
        .iter()
        .filter(|message| message.thread_id.is_none())
        .map(|message| message.id)
        .collect();
    let threads: Vec<(
        i64,
        i64,
        i64,
        Timestamp,
        campfire_db::channel_thread::ThreadVisibility,
    )> = ids_query(
        conn,
        r#"SELECT "channel_threads"."parent_message_id", "channel_threads"."id", "channel_threads"."messages_count", "channel_threads"."last_activity_at", "channel_threads"."visibility" FROM "channel_threads" WHERE "channel_threads"."parent_message_id" IN ({})"#,
        &roots,
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    let mut repliers = conn.prepare_cached(
        r#"SELECT "messages"."creator_id" FROM "messages" WHERE "messages"."thread_id" = ? AND "messages"."system_note" = 0 AND "messages"."streaming" = 0 GROUP BY "messages"."creator_id" ORDER BY MAX("messages"."created_at") DESC, MAX("messages"."id") DESC LIMIT 3"#,
    )?;
    let mut indicators = HashMap::new();
    for (parent_id, thread_id, reply_count, last_activity_at, visibility) in threads {
        let replier_ids = repliers
            .query_map([thread_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        indicators.insert(
            parent_id,
            api::ThreadIndicator {
                thread_id,
                visibility: thread_visibility(visibility),
                reply_count,
                last_reply_at: time(last_activity_at),
                replier_ids,
            },
        );
    }
    Ok(indicators)
}

/// The viewer's `saved_items` among `messages`, in page order.
pub fn saved(
    conn: &Connection,
    viewer_id: i64,
    messages: &[Message],
) -> Result<Vec<api::SavedMark>> {
    if messages.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        r#"SELECT "saved_items"."message_id", "saved_items"."id" FROM "saved_items" WHERE "saved_items"."user_id" = ? AND "saved_items"."message_id" IN ({})"#,
        vec!["?"; messages.len()].join(", ")
    );
    let values: Vec<i64> = std::iter::once(viewer_id)
        .chain(messages.iter().map(|message| message.id))
        .collect();
    let mut statement = conn.prepare(&sql)?;
    let mut marks: HashMap<i64, i64> = statement
        .query_map(rusqlite::params_from_iter(&values), |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(messages
        .iter()
        .filter_map(|message| {
            marks
                .remove(&message.id)
                .map(|saved_item_id| api::SavedMark {
                    message_id: message.id,
                    saved_item_id,
                })
        })
        .collect())
}

tokio::task_local! {
    static CREATED: (i64, std::cell::Cell<Option<api::MessageDTO>>);
}

// The sync renderer calls message() synchronously on this connection. Retain its neutral
// projection only for this publication, before any per-recipient changes.
pub(crate) fn publish_created(
    conn: &Connection,
    app: &AppState,
    room: &Room,
    message: &Message,
) -> Result<(presenters::RenderRefreshes, api::MessageDTO)> {
    CREATED.sync_scope((message.id, Default::default()), || {
        let refreshes =
            campfire_messages::controllers::messages::publish_create(conn, app, room, message)?;
        let dto = match CREATED.with(|(_, cell)| cell.take()) {
            Some(dto) => dto,
            None => self::message(conn, app, message)?,
        };
        Ok((refreshes, dto))
    })
}

pub fn message(conn: &Connection, app: &AppState, message: &Message) -> Result<api::MessageDTO> {
    let dto = messages(conn, app, std::slice::from_ref(message))?.remove(0);
    let _ = CREATED.try_with(|(id, cell)| {
        if *id == message.id {
            cell.set(Some(dto.clone()));
        }
    });
    Ok(dto)
}

pub(crate) fn mark_ignored(
    conn: &Connection,
    viewer: i64,
    messages: &mut [api::MessageDTO],
) -> Result<()> {
    let ignored = campfire_db::models::ignore_policy::ignored_authors(conn, viewer)?;
    for message in messages {
        message.ignored = ignored.contains(&message.creator_id).then_some(true);
        if let Some(indicator) = &message.thread
            && !campfire_db::ChannelThread::find(conn, indicator.thread_id)?
                .readable_by(conn, viewer)?
        {
            message.thread = None;
        }
        for card in &mut message.cards {
            if let api::MessageCard::Quote(quote) = card
                && let Some(preview) = &quote.preview
                && let Some(source) = Message::find_by_id(conn, preview.message_id)?
                && !campfire_db::message_quote::visible(conn, &source, viewer)?
            {
                quote.preview = None;
            }
        }
    }
    Ok(())
}

pub(crate) fn messages_for_viewer(
    conn: &Connection,
    app: &AppState,
    messages: &[Message],
    viewer: i64,
) -> Result<Vec<api::MessageDTO>> {
    let messages = readable_messages(conn, messages, viewer)?;
    let mut dtos = self::messages(conn, app, &messages)?;
    mark_ignored(conn, viewer, &mut dtos)?;
    announcement_sources(conn, &mut dtos, viewer)?;
    spin_off_origins(conn, &mut dtos, viewer)?;
    Ok(dtos)
}

pub(crate) fn messages_and_fetches_for_viewer(
    conn: &Connection,
    app: &AppState,
    messages: &[Message],
    viewer: i64,
) -> Result<(Vec<api::MessageDTO>, crate::cards::Fetches)> {
    let messages = readable_messages(conn, messages, viewer)?;
    let (mut dtos, fetches) = messages_and_fetches(conn, app, &messages)?;
    mark_ignored(conn, viewer, &mut dtos)?;
    announcement_sources(conn, &mut dtos, viewer)?;
    spin_off_origins(conn, &mut dtos, viewer)?;
    Ok((dtos, fetches))
}

fn readable_message(conn: &Connection, message: &Message, viewer: i64) -> Result<bool> {
    let Some(thread_id) = message.thread_id else {
        return Ok(true);
    };
    let Some(thread) = campfire_db::ChannelThread::find_by_id(conn, thread_id)? else {
        return Ok(false);
    };
    Ok(thread.room_id == message.room_id && thread.readable_by(conn, viewer)?)
}

fn readable_messages(conn: &Connection, messages: &[Message], viewer: i64) -> Result<Vec<Message>> {
    let mut visible = Vec::with_capacity(messages.len());
    let mut access = HashMap::new();
    for message in messages {
        let readable = match message.thread_id {
            None => true,
            Some(id) => match access.entry((id, message.room_id)) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    *entry.insert(readable_message(conn, message, viewer)?)
                }
            },
        };
        if readable {
            visible.push(message.clone());
        }
    }
    Ok(visible)
}

pub(crate) fn message_for_viewer(
    conn: &Connection,
    app: &AppState,
    message: &Message,
    viewer: i64,
) -> Result<api::MessageDTO> {
    if !readable_message(conn, message, viewer)? {
        return Err(campfire_db::Error::RecordNotFound("Message"));
    }
    let mut dto = self::message(conn, app, message)?;
    mark_ignored(conn, viewer, std::slice::from_mut(&mut dto))?;
    announcement_sources(conn, std::slice::from_mut(&mut dto), viewer)?;
    spin_off_origins(conn, std::slice::from_mut(&mut dto), viewer)?;
    Ok(dto)
}

/// The room's members as `(user id, name)`, oldest membership first (people whose row is gone
/// are skipped).
fn members(conn: &Connection, room_id: i64) -> Result<Vec<(i64, String)>> {
    let mut statement = conn.prepare_cached(
        r#"SELECT "users"."id", COALESCE("users"."nickname", "users"."name") FROM "memberships" INNER JOIN "users" ON "users"."id" = "memberships"."user_id" WHERE "memberships"."room_id" = ? ORDER BY "memberships"."id""#,
    )?;
    let rows = statement.query_map([room_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A direct room's other members, or just the viewer for a note-to-self.
fn direct_members(
    members: &[(i64, String)],
    viewer_id: i64,
    viewer_name: &str,
) -> Vec<(i64, String)> {
    let others: Vec<(i64, String)> = members
        .iter()
        .filter(|(id, _)| *id != viewer_id)
        .cloned()
        .collect();
    if others.is_empty() {
        vec![(viewer_id, viewer_name.to_string())]
    } else {
        others
    }
}

/// Each direct room's newest root message that isn't a system note, by room: one statement,
/// whose per-room subquery walks `index_messages_on_room_thread_created` back from the newest
/// (SQLite's lateral join). The excerpt is the search index's body (the plain text
/// `create_in_index` stores) with whitespace collapsed.
fn last_direct_messages(
    conn: &Connection,
    viewer_id: i64,
    room_ids: &[i64],
) -> Result<HashMap<i64, api::SidebarLastMessage>> {
    let ignored = campfire_db::models::ignore_policy::ignored_authors(conn, viewer_id)?;
    let rows = ids_query(
        conn,
        r#"SELECT "messages"."room_id", "messages"."creator_id", COALESCE("message_search_index"."body", ''), "messages"."created_at" FROM "messages" LEFT JOIN "message_search_index" ON "message_search_index"."rowid" = "messages"."id" WHERE "messages"."id" IN (SELECT (SELECT "newest"."id" FROM "messages" AS "newest" WHERE "newest"."room_id" = "rooms"."id" AND "newest"."thread_id" IS NULL AND NOT "newest"."system_note" ORDER BY "newest"."created_at" DESC, "newest"."id" DESC LIMIT 1) FROM "rooms" WHERE "rooms"."id" IN ({}))"#,
        room_ids,
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Timestamp>(3)?,
            ))
        },
    )?;
    Ok(rows
        .into_iter()
        .map(|(room_id, creator_id, body, created_at)| {
            let text = body.split_whitespace().collect::<Vec<_>>().join(" ");
            let last = api::SidebarLastMessage {
                creator_id,
                excerpt: campfire_presentation::helpers::truncate(&text, 140, "…"),
                created_at: time(created_at),
                ignored: ignored.contains(&creator_id).then_some(true),
            };
            (room_id, last)
        })
        .collect())
}

/// Whether the membership has a sidebar row (`memberships.visible`, of an alive room).
fn visible(room: &Room, membership: &Membership) -> bool {
    !room.deleted()
        && !membership.closed()
        && membership
            .involvement
            .is_some_and(|involvement| involvement != Involvement::Invisible)
}

fn group_capable(room: &Room, direct_member_ids: &[i64]) -> Option<bool> {
    (room.direct()
        && (direct_member_ids.len() > 1
            || room
                .name
                .as_deref()
                .is_some_and(|name| !campfire_richtext::ruby::is_blank(name))
            || room
                .direct_member_key
                .as_deref()
                .is_some_and(|key| key.starts_with("group:"))))
    .then_some(true)
}

fn sidebar_row_with(
    room: &Room,
    membership: &Membership,
    viewer_name: &str,
    members: Option<&[(i64, String)]>,
    counts: RoomCounts,
    last_message: Option<api::SidebarLastMessage>,
    (revision, now): (i64, Timestamp),
) -> api::SidebarRow {
    let (sidebar_display_name, display_name, direct_member_ids) = match members {
        Some(members) => {
            let direct = direct_members(members, membership.user_id, viewer_name);
            let names: Vec<&str> = direct.iter().map(|(_, name)| name.as_str()).collect();
            (
                accounts::sidebar_direct_label_for_names(room.name.as_deref(), &names),
                accounts::direct_room_label_for_names(room.name.as_deref(), &names),
                direct.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            )
        }
        None => {
            let name = room.name.clone().unwrap_or_default();
            (name.clone(), name, Vec::new())
        }
    };
    api::SidebarRow {
        revision,
        evaluated_at: now.to_evaluation_time(),
        room: self::room(room),
        membership: self::membership(membership),
        display_name,
        sidebar_display_name,
        group_capable: group_capable(room, &direct_member_ids),
        direct_member_ids,
        unread_count: counts.unread,
        mention_count: counts.mentions,
        notification_count: counts.notifications,
        thread_notification_count: counts.thread_notifications,
        last_message,
        refresh_room: None,
        note_to_self: None,
    }
}

/// The membership's sidebar row, or `None` when the room isn't in the person's sidebar. Read
/// from one snapshot, as the membership must be: its direct preview is only what it could see.
pub fn sidebar_row(
    conn: &Snapshot<'_>,
    room: &Room,
    membership: &Membership,
    now: Timestamp,
) -> Result<Option<api::SidebarRow>> {
    if !visible(room, membership) {
        return Ok(None);
    }
    membership_row(conn, room, membership, now).map(Some)
}

/// The membership's row as the sidebar would show it, even when it's hidden (`invisible`): the
/// answer to an organising call on a hidden room. From one snapshot, as [`sidebar_row`] is.
pub fn membership_row(
    conn: &Snapshot<'_>,
    room: &Room,
    membership: &Membership,
    now: Timestamp,
) -> Result<api::SidebarRow> {
    let membership = Membership::find(conn, membership.id)?;
    let viewer = User::find(conn, membership.user_id)?;
    let members = if room.direct() {
        Some(members(conn, room.id)?)
    } else {
        None
    };
    let counts = notification_counts(conn, membership.user_id, Some(room.id), now)?
        .remove(&room.id)
        .unwrap_or_default();
    let last_message = if room.direct() {
        last_direct_messages(conn, membership.user_id, &[room.id])?.remove(&room.id)
    } else {
        None
    };
    let mut row = sidebar_row_with(
        room,
        &membership,
        viewer.display_name(),
        members.as_deref(),
        counts,
        last_message,
        (
            campfire_db::models::notification_policy::NotificationPreferences::load(
                conn,
                membership.user_id,
            )?
            .settings_revision,
            now,
        ),
    );
    row.note_to_self = (room.direct()
        && Room::is_note_to_self_of(conn, room.id, membership.user_id)?)
    .then_some(true);
    Ok(row)
}

/// The person's whole sidebar, from one snapshot: the memberships it lists, their counts (one
/// statement for every room) and the direct previews it shows are read together, so neither a
/// count nor a preview is newer than the membership.
pub fn sidebar(
    conn: &Snapshot<'_>,
    secrets: &Secrets,
    viewer: &User,
    can_create_rooms: bool,
    now: Timestamp,
) -> Result<api::Sidebar> {
    let all = Membership::visible_with_ordered_room(conn, viewer.id)?;
    #[cfg(feature = "test-support")]
    crate::test_hooks::after_sidebar_memberships(conn, viewer.id);
    let counts = notification_counts(conn, viewer.id, None, now)?;
    let revision =
        campfire_db::models::notification_policy::NotificationPreferences::load(conn, viewer.id)?
            .settings_revision;
    let direct_ids: Vec<i64> = all
        .iter()
        .filter(|(_, room)| room.direct())
        .map(|(_, room)| room.id)
        .collect();
    let mut direct = HashMap::<i64, Vec<_>>::new();
    for (id, member) in ids_query(
        conn,
        "SELECT memberships.room_id, users.id, COALESCE(users.nickname, users.name) FROM memberships JOIN users ON users.id=memberships.user_id WHERE memberships.room_id IN ({}) ORDER BY memberships.id",
        &direct_ids,
        |row| Ok((row.get(0)?, (row.get(1)?, row.get::<_, String>(2)?))),
    )? {
        direct.entry(id).or_default().push(member);
    }
    let mut last_messages = last_direct_messages(conn, viewer.id, &direct_ids)?;
    let note_to_self = Room::note_to_self_for(conn, viewer.id)?.map(|room| room.id);
    let mut user_ids = BTreeSet::new();
    let mut rows = Vec::with_capacity(all.len());
    for (membership, room) in &all {
        let members = if room.direct() {
            Some(direct.remove(&room.id).unwrap_or_default())
        } else {
            None
        };
        let mut row = sidebar_row_with(
            room,
            membership,
            viewer.display_name(),
            members.as_deref(),
            counts.get(&room.id).copied().unwrap_or_default(),
            last_messages.remove(&room.id),
            (revision, now),
        );
        row.note_to_self = (note_to_self == Some(room.id)).then_some(true);
        user_ids.extend(row.direct_member_ids.iter().copied());
        // An agent can write in a DM it isn't a member of.
        user_ids.extend(row.last_message.as_ref().map(|last| last.creator_id));
        rows.push(row);
    }
    let mut placeholders: Vec<i64> = accounts::direct_placeholder_user_rows(conn, viewer)?
        .iter()
        .map(|user| user.id)
        .collect();
    if !rows.iter().any(|row| row.note_to_self == Some(true)) {
        placeholders.insert(0, viewer.id);
    }
    user_ids.extend(placeholders.iter().copied());
    let categories = campfire_db::RoomCategory::ordered_for_user(conn, viewer.id)?
        .into_iter()
        .map(room_category)
        .collect();
    Ok(api::Sidebar {
        rows,
        categories,
        users: users(conn, secrets, user_ids, now)?,
        direct_placeholder_user_ids: placeholders,
        note_to_self_room_id: note_to_self,
        can_create_rooms,
        workspace_layout: crate::sync::workspace_layout(conn, viewer.id)?,
    })
}

pub fn room_category(category: campfire_db::RoomCategory) -> api::RoomCategory {
    api::RoomCategory {
        id: category.id,
        name: category.name,
        collapsed: category.collapsed,
        position: category.position,
    }
}

fn direct_agents(agents: Vec<campfire_db::Agent>) -> Vec<api::DirectAgent> {
    agents
        .into_iter()
        .filter_map(|agent| {
            Some(api::DirectAgent {
                agent_id: agent.id,
                user_id: agent.user_id,
                owner_id: agent.owner_id?,
            })
        })
        .collect()
}

pub fn room_detail(
    conn: &Connection,
    secrets: &Secrets,
    viewer: &User,
    room: &Room,
    membership: &Membership,
    now: Timestamp,
) -> Result<api::RoomDetail> {
    let membership = Membership::find(conn, membership.id)?;
    let members = if room.direct() {
        members(conn, room.id)?
    } else {
        Vec::new()
    };
    let member_count: i64 = conn.query_row_cached(
        r#"SELECT COUNT(*) FROM "memberships" WHERE "memberships"."room_id" = ?"#,
        [room.id],
        |row| row.get(0),
    )?;
    let direct = if room.direct() {
        direct_members(&members, viewer.id, viewer.display_name())
    } else {
        Vec::new()
    };
    let direct_member_ids: Vec<i64> = direct.iter().map(|(id, _)| *id).collect();
    let sidebar_display_name = if room.direct() {
        let names: Vec<&str> = direct.iter().map(|(_, name)| name.as_str()).collect();
        accounts::sidebar_direct_label_for_names(room.name.as_deref(), &names)
    } else {
        room.name.clone().unwrap_or_default()
    };
    let member_preview_ids: Vec<i64> = if room.direct() {
        members.iter().take(5).map(|(id, _)| *id).collect()
    } else {
        conn.prepare_cached("SELECT users.id FROM memberships JOIN users ON users.id=memberships.user_id WHERE memberships.room_id=? ORDER BY memberships.id LIMIT 5")?
            .query_map([room.id], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    let unread =
        room_unread::first_unread(conn, &membership)?.map(|(first_unread_message_id, count)| {
            api::UnreadDivider {
                first_unread_message_id,
                count,
            }
        });
    let dm_agents = if room.direct() && direct_room_agent::is_person_pair(conn, room.id)? {
        Some(api::DirectAgents {
            participating: direct_agents(direct_room_agent::participants(conn, room.id)?),
            addable: direct_agents(direct_room_agent::addable(conn, room.id, viewer.id)?),
        })
    } else {
        None
    };
    let agent_user_ids: Vec<i64> = dm_agents
        .iter()
        .flat_map(|agents| agents.participating.iter().chain(&agents.addable))
        .map(|agent| agent.user_id)
        .collect();
    Ok(api::RoomDetail {
        room: self::room(room),
        membership: self::membership(&membership),
        display_name: accounts::room_display_name(conn, room, viewer)?,
        sidebar_display_name,
        member_count,
        pins_count: MessagePin::count_for_viewer(conn, room.id, viewer.id)?,
        users: users(
            conn,
            secrets,
            direct_member_ids
                .iter()
                .chain(&member_preview_ids)
                .chain(&agent_user_ids)
                .copied(),
            now,
        )?,
        group_capable: group_capable(room, &direct_member_ids),
        dm_agents,
        direct_member_ids,
        member_preview_ids,
        unread,
        note_to_self: (room.direct() && Room::is_note_to_self_of(conn, room.id, viewer.id)?)
            .then_some(true),
    })
}

pub fn me(
    conn: &Connection,
    secrets: &Secrets,
    viewer: &User,
    last_room_id: Option<i64>,
    now: Timestamp,
) -> Result<api::Me> {
    let settings = UserStatusSettings::for_ids(conn, &[viewer.id])?
        .remove(&viewer.id)
        .ok_or_else(|| campfire_db::Error::RecordNotFound("User"))?;
    let (tour_completed, voice_mode, push_to_talk_key): (bool, Option<String>, Option<String>) = conn.query_row_cached(
        r#"SELECT COALESCE("tour_completed_at", '') != '', "voice_mode", "push_to_talk_key" FROM "users" WHERE "users"."id" = ?"#,
        [viewer.id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let dnd = settings.manual_dnd_active(now);
    let preferences =
        campfire_runtime::presenters::current::user_preferences(conn, viewer.id, now.jiff())?;
    let sounds = preferences.notification_sounds;
    let chat_sounds = api::ChatSounds {
        muted: sounds.muted,
        quiet_hours: sounds.quiet_hours.map(|(start, end)| api::QuietHours {
            start_minute: minute(start),
            end_minute: minute(end),
        }),
        time_zone: present(preferences.time_zone.as_deref()).unwrap_or_else(|| "UTC".into()),
        quiet_windows: sounds
            .meeting_quiet
            .into_iter()
            .chain(sounds.ooo_quiet)
            .collect(),
    };
    let quiet_hours = match (
        settings.quiet_hours_enabled,
        settings.quiet_hours_start_minute,
        settings.quiet_hours_end_minute,
    ) {
        (true, Some(start), Some(end)) => Some(api::QuietHours {
            start_minute: minute(start),
            end_minute: minute(end),
        }),
        _ => None,
    };
    Ok(api::Me {
        user: user(
            &settings,
            secrets,
            now,
            &UserExtras::load(conn, [&settings.user])?,
        ),
        email_address: viewer.email_address.clone(),
        preferences: api::Preferences {
            settings_revision: settings.notification_preferences.settings_revision,
            theme: match settings.theme.as_str() {
                "light" => api::Theme::Light,
                "dark" => api::Theme::Dark,
                _ => api::Theme::System,
            },
            text_size: api::TextSize::from_stored(&settings.text_size),
            time_zone: present(settings.time_zone.as_deref()),
            time_zone_explicit: settings.time_zone_explicit,
            tour_completed,
            voice_mode: match voice_mode.as_deref() {
                Some("push_to_talk") => api::VoiceMode::PushToTalk,
                _ => api::VoiceMode::VoiceActivity,
            },
            push_to_talk_key: present(push_to_talk_key.as_deref())
                .unwrap_or_else(|| "`".to_string()),
            appearance_preferences: campfire_db::models::user::profile_settings::appearance(
                conn, viewer.id,
            )?
            .appearance_preferences
            .map(api::AppearancePreferences),
        },
        presence_setting: match settings.presence_setting.as_str() {
            "dnd" => api::PresenceSetting::Dnd,
            "invisible" => api::PresenceSetting::Invisible,
            _ => api::PresenceSetting::Auto,
        },
        do_not_disturb: api::DoNotDisturb {
            enabled: dnd,
            until: if dnd {
                settings.dnd_until.map(time)
            } else {
                None
            },
        },
        quiet_hours,
        chat_sounds,
        out_of_office: settings
            .ooo_until_effective(now)
            .map(|until| api::OutOfOffice {
                until: time(until),
                note: present(settings.ooo_note.as_deref()),
                keep_notifications: settings.ooo_notify_enabled,
            }),
        last_room_id,
    })
}

fn minute(value: i64) -> u16 {
    u16::try_from(value.clamp(0, 24 * 60 - 1)).unwrap_or_default()
}

/// Presence for the active humans among `ids`, in id order (`users/presences#show`).
pub use campfire_runtime::presenters::status_settings::presences;

/// A thread's status as the wire names it.
pub fn thread_status(
    status: campfire_db::models::channel_thread::ThreadStatus,
) -> api::ThreadStatus {
    use campfire_db::models::channel_thread::ThreadStatus as Db;
    match status {
        Db::Active => api::ThreadStatus::Active,
        Db::Closed => api::ThreadStatus::Closed,
        Db::Locked => api::ThreadStatus::Locked,
    }
}

/// Threads the forward picker's first page offers for each room, and for all of them together:
/// someone in many rooms gets fewer of each, down to `FORWARD_THREADS_MIN`.
const FORWARD_THREADS: i64 = 50;
const FORWARD_THREADS_TOTAL: i64 = 2_000;
const FORWARD_THREADS_MIN: i64 = 5;

/// What the forward picker asks for: names that contain `query`, and one room's next threads.
#[derive(Default)]
pub struct ForwardSearch {
    pub query: String,
    pub room_id: Option<i64>,
    pub before: Option<campfire_db::channel_thread::ThreadCursor>,
}

/// `message_forwards#destinations`: the viewer's rooms, sorted by lowercased name,
/// with a page of each room's unlocked threads. A direct room is named by its other members. In
/// a search, a room whose name matches has all its threads, and any other only the matching ones.
pub fn forward_destinations(
    conn: &Connection,
    viewer: &User,
    search: &ForwardSearch,
    now: Timestamp,
) -> Result<api::ForwardDestinationList> {
    let mut rooms = Vec::new();
    for room in Room::for_user(conn, viewer.id)? {
        if search.room_id.is_none_or(|id| id == room.id) && room.allows_poster(conn, viewer.id)? {
            rooms.push(room);
        }
    }
    rooms.sort_by_cached_key(|room| room.name.as_ref().map(|name| name.to_ascii_lowercase()));
    let mut direct_names = HashMap::<i64, Vec<String>>::new();
    let mut statement = conn.prepare_cached(
        "SELECT memberships.room_id AS member_room_id, users.* FROM memberships \
         INNER JOIN users ON users.id = memberships.user_id \
         INNER JOIN rooms ON rooms.id = memberships.room_id \
         WHERE rooms.type = 'Rooms::Direct' \
         AND rooms.id IN (SELECT room_id FROM memberships WHERE user_id = ?) \
         ORDER BY memberships.id",
    )?;
    let rows = statement.query_map([viewer.id], |row| {
        let user = User::from_row(row)?;
        Ok((
            row.get::<_, i64>("member_room_id")?,
            user.id,
            user.display_name().to_owned(),
        ))
    })?;
    for row in rows {
        let (room, user, name) = row?;
        if user != viewer.id {
            direct_names.entry(room).or_default().push(name);
        }
    }
    let named: Vec<(Room, String)> = rooms
        .into_iter()
        .map(|room| {
            let name = if room.direct() {
                let names = direct_names.get(&room.id).map_or(&[][..], Vec::as_slice);
                let name = campfire_presentation::helpers::to_sentence(names, " and ");
                if name.is_empty() {
                    viewer.display_name().to_owned()
                } else {
                    name
                }
            } else {
                room.name.clone().unwrap_or_default()
            };
            (room, name)
        })
        .collect();
    let query = search.query.trim().to_lowercase();
    let (whole, partial): (Vec<_>, Vec<_>) = named
        .iter()
        .partition(|(_, name)| name.to_lowercase().contains(&query));
    let ids = |rooms: Vec<&(Room, String)>| rooms.iter().map(|(room, _)| room.id).collect();
    let (whole, partial): (Vec<i64>, Vec<i64>) = (ids(whole), ids(partial));
    let limit = (FORWARD_THREADS_TOTAL / (named.len() as i64).max(1))
        .clamp(FORWARD_THREADS_MIN, FORWARD_THREADS);
    let threads = |rooms: &[i64], query| {
        campfire_db::ChannelThread::forwardable_for_rooms(
            conn,
            rooms,
            viewer.id,
            query,
            search.before,
            limit,
        )
    };
    let mut pages = threads(&whole, None)?;
    pages.extend(threads(&partial, Some(&query))?);
    let destinations = named
        .into_iter()
        .filter_map(|(room, name)| {
            let page = pages.remove(&room.id);
            if page.is_none() && partial.contains(&room.id) {
                return None;
            }
            let (threads, next) = page.map_or((Vec::new(), None), |page| (page.threads, page.next));
            Some(api::ForwardDestination {
                room_id: room.id,
                name,
                direct: room.direct(),
                threads: threads
                    .into_iter()
                    .map(|thread| api::ForwardThread {
                        id: thread.id,
                        status: thread_status(thread.status(now)),
                        name: thread.name,
                    })
                    .collect(),
                next_cursor: next.map(|(at, id)| crate::cursor::encode(at, id)),
            })
        })
        .collect();
    Ok(api::ForwardDestinationList { destinations })
}

fn thread_visibility(
    visibility: campfire_db::channel_thread::ThreadVisibility,
) -> api::ThreadVisibility {
    use campfire_db::channel_thread::ThreadVisibility as Db;
    match visibility {
        Db::Public => api::ThreadVisibility::Public,
        Db::Private => api::ThreadVisibility::Private,
    }
}

pub fn thread(thread: &campfire_db::ChannelThread, now: Timestamp) -> api::Thread {
    api::Thread {
        id: thread.id,
        room_id: thread.room_id,
        parent_message_id: thread.parent_message_id,
        creator_id: thread.creator_id,
        name: thread.name.clone(),
        status: thread_status(thread.status(now)),
        visibility: thread_visibility(thread.visibility),
        reply_count: thread.messages_count,
        last_activity_at: time(thread.last_activity_at),
        auto_archive_after_minutes: thread.auto_archive_after_minutes,
        created_at: time(thread.created_at),
    }
}

/// A person's `thread_memberships` row.
pub fn thread_membership(membership: &campfire_db::ThreadMembership) -> api::ThreadMembership {
    use campfire_db::ThreadInvolvement as Db;
    api::ThreadMembership {
        thread_id: membership.thread_id,
        involvement: match membership.involvement {
            Db::Nothing => api::ThreadInvolvement::Nothing,
            Db::Mentions => api::ThreadInvolvement::Mentions,
            Db::Everything => api::ThreadInvolvement::Everything,
        },
        unread_at: membership.unread_at.map(time),
        joined_at: time(membership.joined_at),
    }
}

/// The reply indicator of the thread started from `parent`, if one was.
pub fn thread_indicator(
    conn: &Connection,
    parent: &Message,
) -> Result<Option<api::ThreadIndicator>> {
    Ok(thread_indicators(conn, std::slice::from_ref(parent))?.remove(&parent.id))
}

/// What `viewer` may do to `thread`, as `channel_threads#update` and `#destroy` decide it.
pub fn thread_permissions(
    thread: &campfire_db::ChannelThread,
    room: &Room,
    viewer: &User,
    member: bool,
    now: Timestamp,
) -> api::ThreadPermissions {
    use campfire_db::models::channel_thread::ThreadStatus as Db;
    let settings = thread.settings_manageable_in_room(room, viewer);
    let moderator = thread.manageable_in_room(room, viewer);
    let status = thread.status(now);
    let locked = thread.locked_at.is_some();
    api::ThreadPermissions {
        can_rename: settings,
        can_close: status == Db::Active && settings,
        can_reopen: status == Db::Closed && member,
        can_lock: moderator && !locked,
        can_unlock: moderator && locked,
        can_delete: moderator,
    }
}

/// `GET /api/v1/threads/:id`.
pub(crate) fn thread_detail(
    conn: &Connection,
    app: &AppState,
    viewer: &User,
    thread: &campfire_db::ChannelThread,
    room: &Room,
    now: Timestamp,
) -> Result<(api::ThreadDetail, crate::cards::Fetches)> {
    let membership = thread.membership_for(conn, viewer.id)?;
    let parent = match thread.parent_message_id {
        Some(id) => Message::find_by_id(conn, id)?,
        None => None,
    };
    let (mut parents, mut fetches) =
        messages_and_fetches_for_viewer(conn, app, parent.as_slice(), viewer.id)?;
    let parent_message = parents.pop();
    fetches.thread_header(conn, thread, now)?;
    let permissions = thread_permissions(thread, room, viewer, membership.is_some(), now);
    let people =
        std::iter::once(thread.creator_id).chain(parent.as_ref().map(|parent| parent.creator_id));
    let detail = api::ThreadDetail {
        thread: self::thread(thread, now),
        permissions,
        membership: membership.as_ref().map(thread_membership),
        parent_message,
        users: users(conn, &app.secrets, people, now)?,
    };
    Ok((detail, fetches))
}

/// `GET /api/v1/rooms/:id/threads`: a page of `channel_threads#index`'s filters, most recently
/// active first, with the viewer's memberships and the creators.
pub fn thread_list(
    conn: &Connection,
    secrets: &Secrets,
    viewer_id: i64,
    room: &Room,
    filter: api::ThreadFilter,
    before: Option<campfire_db::channel_thread::ThreadCursor>,
    now: Timestamp,
) -> Result<api::ThreadList> {
    use campfire_db::channel_thread::RoomThreads;
    let shown = match filter {
        api::ThreadFilter::Active => RoomThreads::Active,
        api::ThreadFilter::Closed => RoomThreads::Closed,
        api::ThreadFilter::Locked => RoomThreads::Locked,
        api::ThreadFilter::All => RoomThreads::All,
        api::ThreadFilter::Following => RoomThreads::Following,
    };
    let page =
        campfire_db::ChannelThread::page_for_room(conn, room.id, viewer_id, shown, now, before)?;
    Ok(api::ThreadList {
        users: users(
            conn,
            secrets,
            page.threads.iter().map(|thread| thread.creator_id),
            now,
        )?,
        threads: thread_summaries(conn, viewer_id, &page.threads, now)?,
        next_cursor: page.next.map(|(at, id)| crate::cursor::encode(at, id)),
    })
}

pub(crate) fn thread_summaries(
    conn: &Connection,
    viewer_id: i64,
    threads: &[campfire_db::ChannelThread],
    now: Timestamp,
) -> Result<Vec<api::ThreadSummary>> {
    let ids: Vec<i64> = threads.iter().map(|thread| thread.id).collect();
    let memberships: HashMap<i64, campfire_db::ThreadMembership> =
        campfire_db::ThreadMembership::for_user_threads(conn, viewer_id, &ids)?
            .into_iter()
            .map(|membership| (membership.thread_id, membership))
            .collect();
    Ok(threads
        .iter()
        .map(|thread| api::ThreadSummary {
            thread: self::thread(thread, now),
            membership: memberships.get(&thread.id).map(thread_membership),
        })
        .collect())
}

/// Files a page of `GET /api/v1/rooms/:id/files` holds.
const FILES_PAGE: i64 = 30;
/// The last page `rooms/files#index` serves.
const FILES_LAST_PAGE: i64 = 20;

/// `rooms/files#index`'s uploads, the `page`th 30 (from 1, at most 20), with their messages'
/// creators.
pub fn room_files(
    conn: &Connection,
    app: &AppState,
    room_id: i64,
    viewer_id: i64,
    file_type: &str,
    filename: &str,
    page: i64,
) -> Result<api::FileList> {
    use campfire_db::models::room_files;
    let now = app.db.env().now();
    let presenter = Presenter::new(conn, app, None);
    let size = page * FILES_PAGE;
    let rows = room_files::uploads_for_viewer(conn, room_id, viewer_id, file_type, filename, size)?;
    let start = (((page - 1) * FILES_PAGE) as usize).min(rows.len());
    let end = (size as usize).min(rows.len());
    let files = room_file_rows(conn, &presenter, &rows[start..end])?;
    // Another page only if a row past this one would show: rows whose message or file is
    // gone are left out, so look on until one shows or none are left.
    let mut more = false;
    if page < FILES_LAST_PAGE && rows.len() > end {
        let (mut seen, mut window) = (end, size);
        loop {
            window += FILES_PAGE;
            let rows = room_files::uploads_for_viewer(
                conn, room_id, viewer_id, file_type, filename, window,
            )?;
            let upto = rows.len().min(window as usize);
            if seen < upto && !room_file_rows(conn, &presenter, &rows[seen..upto])?.is_empty() {
                more = true;
                break;
            }
            if rows.len() <= window as usize {
                break;
            }
            seen = upto;
        }
    }
    let creators: Vec<i64> = files.iter().map(|file| file.creator_id).collect();
    Ok(api::FileList {
        users: users(conn, &app.secrets, creators, now)?,
        files,
        next_page: more.then_some(page + 1),
    })
}

/// The rows that still show: a message and a file that both exist.
fn room_file_rows(
    conn: &Connection,
    presenter: &Presenter<'_>,
    rows: &[campfire_db::models::room_files::Upload],
) -> Result<Vec<api::RoomFile>> {
    let messages: HashMap<i64, Message> = Message::for_ids(
        conn,
        &rows.iter().map(|row| row.message_id).collect::<Vec<_>>(),
    )?
    .into_iter()
    .map(|message| (message.id, message))
    .collect();
    let blobs = campfire_storage::Blob::find_many(
        conn,
        &rows.iter().map(|row| row.blob_id).collect::<Vec<_>>(),
    )
    .map_err(|error| campfire_db::Error::Other(error.to_string()))?;
    let mut files = Vec::with_capacity(rows.len());
    for row in rows {
        let (Some(message), Some(blob)) = (messages.get(&row.message_id), blobs.get(&row.blob_id))
        else {
            continue;
        };
        let view = presenter.attachment_blob(message, blob, row.spoiler)?;
        files.push(api::RoomFile {
            message_id: message.id,
            thread_id: row.thread_id,
            creator_id: message.creator_id,
            attachment: attachment(row.id, view, blob.content_type.as_deref(), blob.byte_size),
            created_at: time(row.created_at),
        });
    }
    Ok(files)
}

pub(crate) fn announcement_sources(
    conn: &Connection,
    messages: &mut [api::MessageDTO],
    viewer: i64,
) -> Result<()> {
    for message in messages {
        if !message.announcement_copy {
            continue;
        }
        message.announcement_source = campfire_db::models::announcement::source_for_viewer(
            conn, message.id, viewer,
        )?
        .map(|source| api::AnnouncementSource {
            room_id: source.room_id,
            message_id: source.message_id,
            room_name: source.room_name,
        });
    }
    Ok(())
}

pub(crate) fn spin_off_origins(
    conn: &Connection,
    messages: &mut [api::MessageDTO],
    viewer: i64,
) -> Result<()> {
    let root_ids: Vec<i64> = messages
        .iter()
        .filter(|message| message.thread_id.is_none())
        .map(|message| message.id)
        .collect();
    if root_ids.is_empty() {
        return Ok(());
    }
    let mut origins = spin_off_origins_by_message(conn, &root_ids, viewer)?;
    for message in messages {
        if let Some(origin) = origins.remove(&message.id) {
            message.spun_off_from = Some(origin);
        }
    }
    Ok(())
}

/// Where each of these root messages was spun off from, for those whose source the viewer reads.
pub(crate) fn spin_off_origins_by_message(
    conn: &Connection,
    message_ids: &[i64],
    viewer: i64,
) -> Result<HashMap<i64, api::SpinOffOrigin>> {
    let origins = campfire_db::ThreadSpinOff::origins_for_viewer(conn, message_ids, viewer)?;
    if origins.is_empty() {
        return Ok(HashMap::new());
    }
    let is_admin = User::find_by_id(conn, viewer)?.is_some_and(|user| user.is_administrator());
    Ok(origins
        .into_iter()
        .map(|(message_id, origin)| {
            let origin = api::SpinOffOrigin {
                id: origin.id,
                source_message_id: origin.source_message_id,
                source_room_id: origin.source_room_id,
                source_thread_id: origin.source_thread_id,
                title: origin.title,
                spin_off_title: origin.spin_off_title,
                can_rename: is_admin || origin.creator_id == viewer,
            };
            (message_id, origin)
        })
        .collect())
}

pub(crate) fn device_class(class: api::DeviceClass) -> campfire_db::DeviceClass {
    match class {
        api::DeviceClass::Desktop => campfire_db::DeviceClass::Desktop,
        api::DeviceClass::Mobile => campfire_db::DeviceClass::Mobile,
        api::DeviceClass::Unknown => campfire_db::DeviceClass::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::{Timestamp, api, avatar_icon, inline_mentions, row_version, time};

    #[test]
    fn app_badge_matches_unread_sidebar_rows_in_mixed_rooms() {
        use campfire_db::{
            Membership, Snapshot, User, models::notification_policy::NotificationPreferences,
        };
        let mut conn = campfire_db::Connection::open_in_memory().unwrap();
        campfire_db::schema::prepare(&mut conn, "production", &campfire_db::SystemClock).unwrap();
        let now = Timestamp::parse_db("2035-01-01T12:00:00Z").unwrap();
        conn.execute_batch(
            "INSERT INTO users(id,name,created_at,updated_at) VALUES(1,'Viewer','2035-01-01 00:00:00','2035-01-01 00:00:00'),(2,'Sender','2035-01-01 00:00:00','2035-01-01 00:00:00');
             INSERT INTO rooms(id,name,type,creator_id,created_at,updated_at) VALUES
               (1,'Unread','Rooms::Open',2,'2035-01-01 00:00:00','2035-01-01 00:00:00'),
               (2,'Thread only','Rooms::Open',2,'2035-01-01 00:00:00','2035-01-01 00:00:00'),
               (3,'Muted','Rooms::Open',2,'2035-01-01 00:00:00','2035-01-01 00:00:00'),
               (4,'Invisible','Rooms::Open',2,'2035-01-01 00:00:00','2035-01-01 00:00:00'),
               (5,'Deleted','Rooms::Open',2,'2035-01-01 00:00:00','2035-01-01 00:00:00'),
               (6,'Timed mute','Rooms::Open',2,'2035-01-01 00:00:00','2035-01-01 00:00:00');
             UPDATE rooms SET deleted_at='2035-01-01 00:00:00' WHERE id=5;
             UPDATE users SET inbox_preferences='{\"room_mute_until\":{\"6\":\"2035-01-01T13:00:00Z\"}}' WHERE id=1;
             INSERT INTO memberships(room_id,user_id,involvement,unread_at,created_at,updated_at) VALUES
               (1,1,'everything','2035-01-01 00:00:00','2035-01-01 00:00:00','2035-01-01 00:00:00'),
               (2,1,'mentions',NULL,'2035-01-01 00:00:00','2035-01-01 00:00:00'),
               (3,1,'muted','2035-01-01 00:00:00','2035-01-01 00:00:00','2035-01-01 00:00:00'),
               (4,1,'invisible','2035-01-01 00:00:00','2035-01-01 00:00:00','2035-01-01 00:00:00'),
               (5,1,'everything','2035-01-01 00:00:00','2035-01-01 00:00:00','2035-01-01 00:00:00'),
               (6,1,'everything','2035-01-01 00:00:00','2035-01-01 00:00:00','2035-01-01 00:00:00');
             INSERT INTO channel_threads(id,room_id,creator_id,name,last_activity_at,created_at,updated_at) VALUES(1,2,2,'Thread','2035-01-01 00:00:00','2035-01-01 00:00:00','2035-01-01 00:00:00');
             INSERT INTO thread_memberships(thread_id,user_id,involvement,unread_at,joined_at,created_at,updated_at) VALUES(1,1,'everything','2035-01-01 00:00:00','2035-01-01 00:00:00','2035-01-01 00:00:00','2035-01-01 00:00:00');
             INSERT INTO messages(id,room_id,thread_id,creator_id,client_message_id,created_at,updated_at) VALUES(1,2,1,2,'badge-thread','2035-01-01 00:00:00','2035-01-01 00:00:00');
             INSERT INTO activity_items(user_id,source_id,source_type,event_type,created_at,updated_at) VALUES(1,1,'Message','thread_activity','2035-01-01 00:00:00','2035-01-01 00:00:00');"
        ).unwrap();
        let snapshot = Snapshot::begin(&conn).unwrap();
        let sidebar = super::sidebar(
            &snapshot,
            &rails_compat::Secrets::new("test"),
            &User::find(&snapshot, 1).unwrap(),
            false,
            now,
        )
        .unwrap();
        let preferences = NotificationPreferences::load(&snapshot, 1).unwrap();
        let unread: Vec<_> = sidebar
            .rows
            .iter()
            // The window's notificationRow clears unread state and counts during a timed mute.
            .filter(|row| !preferences.muted(row.room.id, now))
            .filter(|row| row.membership.unread_at.is_some() || row.notification_count > 0)
            .map(|row| row.room.id)
            .collect();
        assert!(unread.contains(&1));
        assert!(unread.contains(&2));
        assert!(unread.contains(&3));
        assert!(!unread.contains(&6));
        assert_eq!(sidebar.rows.len(), 4);
        assert_eq!(
            Membership::unread_count(&snapshot, 1, now).unwrap(),
            unread.len() as i64
        );
    }

    #[test]
    fn play_sounds_carry_the_classic_catalog_and_asset_urls() {
        let bell = super::message_sound(campfire_db::Sound::find_by_name("bell").unwrap());
        assert_eq!(bell.name, "bell");
        assert_eq!(bell.url, campfire_static_assets::asset_path("bell.mp3"));
        assert_eq!(
            bell.presentation,
            api::SoundPresentation::Text {
                text: "🔔".into()
            }
        );
        let modem = super::message_sound(campfire_db::Sound::find_by_name("56k").unwrap());
        assert_eq!(modem.url, campfire_static_assets::asset_path("56k.mp3"));
        assert_eq!(
            modem.presentation,
            api::SoundPresentation::Image {
                url: campfire_static_assets::image_path("sounds/56k.webp"),
                width: 79,
                height: 33,
            }
        );
    }

    #[test]
    fn preloaded_avatar_icons_preserve_brand_custom_and_emoji_precedence() {
        assert_eq!(
            avatar_icon("github", Some("Custom GitHub")),
            Some(api::Icon {
                name: "github".into(),
                title: "GitHub".into(),
                kind: api::IconKind::Brand,
                character: None,
                image_url: Some("icons/brands/github.svg".into()),
                animated: false,
                still_url: Some("icons/brands/github.svg".into()),
            }),
        );
        assert_eq!(
            avatar_icon("robot", Some("Workspace robot")),
            Some(api::Icon {
                name: "robot".into(),
                title: "Workspace robot".into(),
                kind: api::IconKind::Custom,
                character: None,
                image_url: Some("/icons/robot".into()),
                animated: false,
                still_url: Some("/icons/robot".into()),
            }),
        );
        assert_eq!(
            avatar_icon("robot", None),
            Some(api::Icon {
                name: "robot".into(),
                title: "Robot".into(),
                kind: api::IconKind::Emoji,
                character: Some("🤖".into()),
                image_url: None,
                animated: false,
                still_url: None,
            }),
        );
        assert_eq!(avatar_icon("missing-icon", None), None);
    }

    #[test]
    fn row_versions_pad_seconds_and_preserve_microseconds() {
        for (input, version, milliseconds) in [
            (
                "2026-10-07T10:15:00Z",
                "2026-10-07T10:15:00.000000Z",
                "2026-10-07T10:15:00.000Z",
            ),
            (
                "2026-10-07T10:15:00.123Z",
                "2026-10-07T10:15:00.123000Z",
                "2026-10-07T10:15:00.123Z",
            ),
            (
                "2026-10-07T10:15:00.123456Z",
                "2026-10-07T10:15:00.123456Z",
                "2026-10-07T10:15:00.123Z",
            ),
        ] {
            let stamp = Timestamp::from_jiff(input.parse().unwrap());
            assert_eq!(row_version(stamp), version);
            assert_eq!(time(stamp), milliseconds);
        }
    }

    #[test]
    fn agent_step_revisions_pad_seconds_and_preserve_microseconds() {
        let conn = campfire_db::Connection::open_in_memory().unwrap();
        for (input, expected) in [
            ("2026-10-07 10:15:00", "2026-10-07T10:15:00.000000Z"),
            ("2026-10-07 10:15:00.123456", "2026-10-07T10:15:00.123456Z"),
        ] {
            let step = conn
                .query_row(
                    "SELECT 1,2,'Check','done',NULL,NULL,NULL,0,?1,?1",
                    [input],
                    super::agent_step,
                )
                .unwrap();
            assert_eq!(step.updated_at, expected);
        }
    }

    #[test]
    fn a_mention_wrapper_becomes_a_span_with_its_own_close() {
        let html = concat!(
            r#"<p>Hi <div class="mention mention--user-1" data-user-id="1">"#,
            r#"<a href="/users/1">D</a><div class="inner"><b>x</b></div>"#,
            r#"<button>David</button></div>, and <div class="mention">"#,
            r#"<span>Kevin</span></div>!</p><div class="after"></div>"#,
        );
        assert_eq!(
            inline_mentions(html),
            concat!(
                r#"<p>Hi <span class="mention mention--user-1" data-user-id="1">"#,
                r#"<a href="/users/1">D</a><div class="inner"><b>x</b></div>"#,
                r#"<button>David</button></span>, and <span class="mention">"#,
                r#"<span>Kevin</span></span>!</p><div class="after"></div>"#,
            )
        );
    }

    #[test]
    fn an_unbalanced_mention_is_left_alone() {
        let html = r#"<p><div class="mention"><div>open</p>"#;
        assert_eq!(inline_mentions(html), html);
        assert_eq!(inline_mentions("<p>plain</p>"), "<p>plain</p>");
    }
}
