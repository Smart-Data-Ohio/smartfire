//! `accounts/slack_import_runs_controller.rb` and `slack/imports_controller.rb`.
use super::*;
use campfire_db::{
    audit_log::{AuditLog, NewAuditLog, Target},
    models::{
        slack::SlackConnection,
        slack_import::{Kind, Mode, NewImport, SlackImport},
    },
};
use campfire_kit::StatusCode;
use rusqlite::params;
use serde_json::Value;

async fn before(c: &mut Ctx, admin: bool) -> Result<User> {
    concerns::before_actions(c, Before::default()).await?;
    if admin {
        concerns::ensure_can_administer(c)?;
    }
    Ok(concerns::require_current_user(c)?.clone())
}
fn base(admin: bool) -> &'static str {
    if admin {
        "/account/slack_import/runs"
    } else {
        "/slack/imports"
    }
}
fn path(admin: bool, id: i64) -> String {
    format!("{}/{id}", base(admin))
}
/// `set_run`: the run in the `:id` path parameter, an administrator's any run and anyone else's
/// only their own personal runs; anything else is `head :not_found`.
pub async fn find(c: &mut Ctx, user: &User, admin: bool) -> Result<SlackImport> {
    let id = concerns::ruby_to_i(&param(c, "id"));
    let uid = user.id;
    c.app()
        .db
        .read(move |conn| {
            Ok(SlackImport::find(conn, id)?
                .filter(|r| admin || (r.user_id == uid && r.kind == "personal")))
        })
        .await
        .map_err(Error::internal)?
        .ok_or_else(|| {
            // Both Rails controllers render `head :not_found` in set_run.
            Error::Halt(Box::new(c.head(StatusCode::NOT_FOUND)))
        })
}
async fn log(c: &Ctx, user: &User, id: i64, action: &str, changes: Option<Value>) -> Result<()> {
    let context = audit(c, user)?;
    let action = action.to_owned();
    c.app()
        .db
        .write(move |tx| {
            AuditLog::record(
                tx,
                NewAuditLog {
                    action,
                    target: Some(Target {
                        record_type: "SlackImport".into(),
                        id,
                        label: Some(format!("SlackImport #{id}")),
                    }),
                    changes,
                    ..Default::default()
                },
                &context,
            )?;
            Ok(())
        })
        .await
        .map_err(Error::internal)
}
/// Whether a run is queued, running or undoing: anyone's (`None`), or the person's own.
fn any_active(conn: &rusqlite::Connection, uid: Option<i64>) -> campfire_db::Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM slack_imports WHERE status IN ('queued','running','undoing') AND (? IS NULL OR user_id=?))",params![uid,uid],|r|r.get(0))?)
}
/// The outcome of starting a modal import.
#[derive(Debug)]
pub enum Started {
    Run {
        run: Box<SlackImport>,
        notice: &'static str,
    },
    Refused {
        alert: String,
    },
}

pub const LEGACY_START_ALERT: &str = "Start Slack imports from the Slack import modal.";

pub async fn admin_create(c: &mut Ctx) -> Result {
    before(c, true).await?;
    redirect(c, "/account/slack_import", None, Some(LEGACY_START_ALERT))
}

pub async fn personal_create(c: &mut Ctx) -> Result {
    before(c, false).await?;
    redirect(c, base(false), None, Some(LEGACY_START_ALERT))
}

pub async fn start_import(c: &mut Ctx) -> Result {
    admin_create(c).await
}

pub async fn catch_up(c: &mut Ctx) -> Result {
    admin_create(c).await
}

async fn mutate(c: &mut Ctx, admin: bool, undo: bool) -> Result {
    let user = before(c, admin).await?;
    let run = find(c, &user, admin).await?;
    let id = run.id;
    match change(c, &user, id, undo).await? {
        Ok(notice) => redirect(c, &path(admin, id), Some(notice), None),
        Err(reason) => redirect(c, &path(admin, id), None, Some(&reason)),
    }
}

/// `cancel` and `undo` once the run is found: the notice when it changed, else the reason it
/// couldn't.
pub async fn change(
    c: &Ctx,
    user: &User,
    id: i64,
    undo: bool,
) -> Result<std::result::Result<&'static str, String>> {
    let changed = c
        .app()
        .db
        .write(move |tx| {
            if undo {
                SlackImport::undo(tx, id)
            } else {
                SlackImport::cancel(tx, id)
            }
        })
        .await
        .map_err(Error::internal)?;
    if changed {
        log(
            c,
            user,
            id,
            if undo {
                "slack.import.undo"
            } else {
                "slack.import.cancel"
            },
            None,
        )
        .await?;
        Ok(Ok(if undo {
            "Undo started."
        } else {
            "Import cancelled."
        }))
    } else {
        let reason = if undo {
            let now = campfire_db::Timestamp::from_jiff(c.now());
            c.app()
                .db
                .read(move |conn| {
                    SlackImport::find(conn, id)?
                        .unwrap()
                        .undo_blocked_reason(conn, now)
                })
                .await
                .map_err(Error::internal)?
                .unwrap_or_else(|| "That run cannot be undone.".into())
        } else {
            "That run already finished.".into()
        };
        Ok(Err(reason))
    }
}
pub async fn admin_cancel(c: &mut Ctx) -> Result {
    mutate(c, true, false).await
}
pub async fn admin_undo(c: &mut Ctx) -> Result {
    mutate(c, true, true).await
}
pub async fn personal_cancel(c: &mut Ctx) -> Result {
    mutate(c, false, false).await
}
pub async fn personal_undo(c: &mut Ctx) -> Result {
    mutate(c, false, true).await
}

pub enum ModalImport {
    Workspace(campfire_api_types::StartAdminSlackImport),
    Personal(campfire_api_types::StartPersonalDmImport),
}

pub async fn start_modal(c: &Ctx, user: &User, form: ModalImport) -> Result<Started> {
    use crate::integrations::slack::{catalog, options};
    use campfire_db::models::slack_catalog::{CatalogKind, ScanStatus, SlackCatalogScan};

    let admin = matches!(form, ModalImport::Workspace(_));
    let (catalog_kind, kind) = if admin {
        (CatalogKind::Workspace, Kind::Workspace)
    } else {
        (CatalogKind::Personal, Kind::Personal)
    };
    let crypto = c.app().ar_encryption.clone();
    let user_id = user.id;
    let now = campfire_db::Timestamp::from_jiff(c.now());
    let stamp = now.jiff().strftime("%Y-%m-%dT%H:%M:%S.%6fZ").to_string();
    let result = c
        .app()
        .db
        .write(move |tx| {
            let scope = (!admin).then_some(user_id);
            let conn = tx.conn();
            let Some(grant) = catalog::grant(conn, user_id)? else {
                return Ok(Err("Connect your Slack account first.".into()));
            };
            if !grant.connected(&crypto)? {
                return Ok(Err("Connect your Slack account first.".into()));
            }
            if any_active(conn, scope)? {
                return Ok(Err(if admin {
                    "Another import is already running. Wait for it to finish."
                } else {
                    "You already have an import running. Wait for it to finish."
                }
                .into()));
            }
            let Some(scan) = SlackCatalogScan::latest(conn, &grant, catalog_kind)?
                .filter(|scan| scan.status == ScanStatus::Completed)
            else {
                return Ok(Err("Complete a Slack catalog scan first.".into()));
            };
            let options = match modal_options(conn, &grant, scan, form, now)? {
                Ok(value) => options::normalize(&value).map_err(campfire_db::Error::Other)?,
                Err(alert) => return Ok(Err(alert)),
            };
            let run = SlackImport::create_with_enqueued_at(
                tx,
                NewImport {
                    workspace_id: grant.slack_workspace_id,
                    connection_id: Some(grant.id),
                    user_id,
                    kind,
                    mode: Mode::Import,
                    options,
                },
                Some(&stamp),
            )?;
            Ok(Ok(run))
        })
        .await
        .map_err(Error::internal)?;
    let run = match result {
        Ok(run) => run,
        Err(alert) => return Ok(Started::Refused { alert }),
    };
    log(
        c,
        user,
        run.id,
        "slack.import.start",
        Some(json!({
            "kind": run.kind,
            "mode": "import",
            "window_preset": run.options["window_preset"],
        })),
    )
    .await?;
    Ok(Started::Run {
        run: Box::new(run),
        notice: "Import started.",
    })
}

fn modal_options(
    conn: &rusqlite::Connection,
    grant: &SlackConnection,
    scan: campfire_db::models::slack_catalog::SlackCatalogScan,
    form: ModalImport,
    now: campfire_db::Timestamp,
) -> campfire_db::Result<std::result::Result<Value, String>> {
    use crate::integrations::slack::{catalog, users};
    use campfire_api_types::{AdminSlackChannelAction, SlackTimeWindow as WireWindow};
    use campfire_db::models::slack_catalog::SlackTimeWindow;
    use std::collections::{HashMap, HashSet};

    let mut by_id: HashMap<_, _> = scan
        .progress
        .items
        .into_iter()
        .map(|item| (item.id.clone(), item))
        .collect();
    let mut catalog = Vec::new();
    let mut targets = serde_json::Map::new();
    let mut names = serde_json::Map::new();
    let mut mappings = serde_json::Map::new();
    let mut allow_open_rooms = Vec::new();

    let (window, include_private) = match form {
        ModalImport::Workspace(form) => {
            if form.scan_id != scan.id || form.include_private != scan.include_private {
                return Ok(Err(
                    "The catalog scan has changed. Refresh your channel selection.".into(),
                ));
            }
            for channel in form.channels {
                let id = channel.conversation_id;
                let Some(item) = by_id.remove(&id).filter(|item| {
                    !item.is_im && !item.is_mpim && (form.include_private || !item.is_private)
                }) else {
                    return Ok(Err(
                        "Select each channel once from the completed scan.".into()
                    ));
                };
                let mapped = users::mapped_id(conn, grant.slack_workspace_id, "conversation", &id)?;
                let mapped = match mapped {
                    Some(id) => campfire_db::Room::find_by_id(conn, id)?
                        .filter(|room| !room.deleted() && (room.open() || room.closed()))
                        .map(|room| room.id),
                    None => None,
                };
                let mapping_conflict = || {
                    format!(
                        "#{}: already mapped to an existing room. Select that room to catch up.",
                        item.name
                    )
                };
                match channel.target {
                    AdminSlackChannelAction::Create { name } => {
                        if mapped.is_some() {
                            return Ok(Err(mapping_conflict()));
                        }
                        let name = name.trim();
                        if campfire_db::Room::validate_name(Some(name), None).is_err() {
                            return Ok(Err(format!(
                                "#{}: the room name is too long (maximum is {} characters).",
                                item.name,
                                campfire_db::room::NAME_LIMIT
                            )));
                        }
                        names.insert(
                            id.clone(),
                            json!(if name.is_empty() { &item.name } else { name }),
                        );
                        targets.insert(id, json!("new"));
                    }
                    AdminSlackChannelAction::Merge {
                        room_id,
                        allow_open_room,
                    } => {
                        let Some(room) = campfire_db::Room::find_by_id(conn, room_id)?
                            .filter(|room| !room.deleted() && (room.open() || room.closed()))
                        else {
                            return Ok(Err(
                                "Select an active Open or Closed room to merge into.".into()
                            ));
                        };
                        if item.is_private {
                            if room.open() && !allow_open_room {
                                return Ok(Err(format!(
                                    "#{}: confirm merging a private channel into an Open room.",
                                    item.name
                                )));
                            }
                            if allow_open_room {
                                allow_open_rooms.push(id.clone());
                            }
                        }
                        if mapped.is_some_and(|mapped| mapped != room_id) {
                            return Ok(Err(mapping_conflict()));
                        }
                        targets.insert(id, json!(room_id));
                    }
                }
                catalog.push(item);
            }
            (SlackTimeWindow::SixMonths, form.include_private)
        }
        ModalImport::Personal(form) => {
            let humans: HashSet<_> = catalog::human_users(conn)?
                .into_iter()
                .map(|user| user.id)
                .collect();
            for selection in form.conversations {
                let id = selection.conversation_id;
                let Some(item) = by_id.remove(&id).filter(|item| item.is_im || item.is_mpim) else {
                    return Ok(Err(
                        "Select each direct message once from the completed scan.".into(),
                    ));
                };
                let mut selected_ids = vec![grant.user_id];
                for (slack_id, &user_id) in &selection.user_mappings {
                    if slack_id == &grant.slack_user_id
                        || !item.member_ids.contains(slack_id)
                        || !humans.contains(&user_id)
                        || user_id == grant.user_id
                    {
                        return Ok(Err(
                            "Map each Slack participant to an active Smartfire member.".into(),
                        ));
                    }
                    if selected_ids.contains(&user_id) {
                        return Ok(Err(format!(
                            "{}: map each Slack participant to a different Smartfire member.",
                            item.name
                        )));
                    }
                    if catalog::identity_conflicts(
                        conn,
                        grant.slack_workspace_id,
                        slack_id,
                        user_id,
                    )? {
                        return Ok(Err(format!(
                            "{}: this mapping conflicts with a verified Slack identity.",
                            item.name
                        )));
                    }
                    selected_ids.push(user_id);
                }
                if campfire_db::models::agent_access::check_direct_members(conn, &selected_ids)
                    .is_err()
                {
                    return Ok(Err("These people cannot share a direct message.".into()));
                }
                match campfire_db::models::ignore_policy::require_contact(
                    conn,
                    grant.user_id,
                    &selected_ids[1..],
                ) {
                    Ok(()) => {}
                    Err(campfire_db::Error::RecordNotFound("User")) => {
                        return Ok(Err(
                            "One of these people has blocked direct messages from you.".into(),
                        ));
                    }
                    Err(error) => return Err(error),
                }
                mappings.insert(id, json!(selection.user_mappings));
                catalog.push(item);
            }
            let window = match form.window {
                WireWindow::OneWeek => SlackTimeWindow::OneWeek,
                WireWindow::OneMonth => SlackTimeWindow::OneMonth,
                WireWindow::TwoMonths => SlackTimeWindow::TwoMonths,
                WireWindow::ThreeMonths => SlackTimeWindow::ThreeMonths,
                WireWindow::SixMonths => SlackTimeWindow::SixMonths,
            };
            (window, false)
        }
    };
    if catalog.is_empty() {
        return Ok(Err("Check at least one conversation to import.".into()));
    }
    let oldest = window
        .oldest_timestamp(now)
        .jiff()
        .strftime("%Y-%m-%dT%H:%M:%S.%6fZ")
        .to_string();
    let mut options = json!({
        "oldest": oldest,
        "latest": now.jiff().strftime("%Y-%m-%dT%H:%M:%S.%6fZ").to_string(),
        "window_preset": window.as_str(),
        "include_private": include_private,
        "conversation_ids": catalog.iter().map(|item| &item.id).collect::<Vec<_>>(),
        "catalog_conversations": catalog,
        "room_targets": targets,
        "channel_names": names,
        "user_mappings": mappings,
        "modal_workflow": true,
        "slack_owner_id": grant.slack_user_id,
    });
    if !allow_open_rooms.is_empty() {
        options["allow_open_rooms"] = json!(allow_open_rooms);
    }
    Ok(Ok(options))
}
