use super::*;
use campfire_app::integrations::slack::catalog;
use campfire_db::models::slack::SlackConnection;
use campfire_db::models::slack_catalog::{
    CatalogKind, ScanStatus, SlackCatalogScan, SlackImportCoverage, SlackTimeWindow,
    SlackWorkspaceUser,
};
use std::collections::{HashMap, HashSet};

pub(super) fn window_wire(window: SlackTimeWindow) -> api::SlackTimeWindow {
    match window {
        SlackTimeWindow::OneWeek => api::SlackTimeWindow::OneWeek,
        SlackTimeWindow::OneMonth => api::SlackTimeWindow::OneMonth,
        SlackTimeWindow::TwoMonths => api::SlackTimeWindow::TwoMonths,
        SlackTimeWindow::ThreeMonths => api::SlackTimeWindow::ThreeMonths,
        SlackTimeWindow::SixMonths => api::SlackTimeWindow::SixMonths,
    }
}

fn scan_status(scan: Option<&SlackCatalogScan>) -> api::SlackCatalogStatus {
    use api::SlackCatalogStatus::*;
    match scan.map(|scan| scan.status) {
        None => Idle,
        Some(ScanStatus::Running) => Running,
        Some(ScanStatus::Completed) => Completed,
        Some(ScanStatus::Failed) => Failed,
        Some(ScanStatus::Cancelled) => Cancelled,
    }
}

fn scan_data(
    conn: &campfire_db::Connection,
    user: i64,
    kind: CatalogKind,
) -> campfire_db::Result<(Option<SlackConnection>, Option<SlackCatalogScan>)> {
    let grant = catalog::grant(conn, user)?;
    let scan = match &grant {
        Some(grant) => SlackCatalogScan::latest(conn, grant, kind)?,
        None => None,
    };
    Ok((grant, scan))
}

fn coverage_wire(coverage: SlackImportCoverage, fallback: &str) -> api::SlackConversationCoverage {
    let wire_time =
        |seconds: f64| time(Timestamp::from_microsecond((seconds * 1e6).round() as i64));
    api::SlackConversationCoverage {
        room_id: coverage.room_id,
        room_name: if coverage.room_name.is_empty() {
            fallback.into()
        } else {
            coverage.room_name
        },
        action: coverage.action,
        window_preset: window_wire(coverage.window_preset),
        oldest_at: wire_time(coverage.oldest_ts),
        newest_at: wire_time(coverage.newest_ts),
        imported_by: coverage.imported_by,
        imported_by_self: coverage.imported_by_self,
        imported_at: time(coverage.imported_at),
        run_id: coverage.run_id,
    }
}

async fn admin_catalog_for(c: &mut Ctx, user: i64) -> Result {
    catalog::sweep(c.app()).await.map_err(Error::internal)?;
    let dto = c
        .app()
        .db
        .read(move |conn| {
            let (grant, scan) = scan_data(conn, user, CatalogKind::Workspace)?;
            let status = scan_status(scan.as_ref());
            let mut answer = api::SlackAdminCatalog {
                scan_id: None,
                status,
                include_private: true,
                active_count: 0,
                checked_count: 0,
                total_count: 0,
                skipped_empty: 0,
                skipped_stale: 0,
                error: None,
                started_at: None,
                finished_at: None,
                channels: vec![],
                rooms: vec![],
            };
            if let (Some(grant), Some(scan)) = (grant, scan) {
                answer.scan_id = Some(scan.id);
                answer.include_private = scan.include_private;
                answer.active_count = scan.active_count;
                answer.checked_count = scan.progress.checked_count;
                answer.total_count = scan.progress.total_count;
                answer.skipped_empty = scan.progress.skipped_empty;
                answer.skipped_stale = scan.progress.skipped_stale;
                answer.error = scan.error;
                answer.started_at = Some(time(scan.started_at));
                answer.finished_at = scan.finished_at.map(time);
                if scan.status != ScanStatus::Completed {
                    return Ok(answer);
                }
                answer.rooms = reads::channel_targets(conn)?
                    .into_iter()
                    .map(|room| api::SlackRoomTarget {
                        id: room.id,
                        name: room.name,
                        kind: room.kind,
                    })
                    .collect();
                let keys = scan
                    .progress
                    .items
                    .iter()
                    .map(|item| item.key(user))
                    .collect::<Vec<_>>();
                let mut coverage = SlackImportCoverage::summary_for_keys(
                    conn,
                    grant.slack_workspace_id,
                    user,
                    &keys,
                )?;
                let keys_json = serde_json::to_string(&keys).expect("string keys serialize");
                let mut mapped = conn.prepare_cached(
                    "SELECT slack_key, record_id FROM slack_import_records
                     WHERE slack_workspace_id=? AND slack_kind='conversation' AND record_type='Room'
                       AND slack_key IN (SELECT value FROM json_each(?))",
                )?;
                let mappings = mapped
                    .query_map(
                        rusqlite::params![grant.slack_workspace_id, keys_json],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                    )?
                    .collect::<rusqlite::Result<HashMap<_, _>>>()?;
                let rooms_by_id: HashMap<_, _> =
                    answer.rooms.iter().map(|room| (room.id, room)).collect();
                answer.channels = scan
                    .progress
                    .items
                    .into_iter()
                    .map(|item| {
                        let coverage = coverage
                            .remove(&item.id)
                            .map(|row| coverage_wire(row, &item.name));
                        let locked = mappings.get(&item.id).and_then(|id| rooms_by_id.get(id));
                        let default_merge_room_id = locked
                            .map(|room| room.id)
                            .or_else(|| {
                                coverage
                                    .as_ref()
                                    .map(|row| row.room_id)
                                    .filter(|id| rooms_by_id.contains_key(id))
                            })
                            .or_else(|| {
                                if item.is_private {
                                    return None;
                                }
                                answer
                                    .rooms
                                    .iter()
                                    .find(|room| {
                                        room.kind == "open"
                                            && room.name.eq_ignore_ascii_case(&item.name)
                                    })
                                    .map(|room| room.id)
                            });
                        Ok(api::SlackCatalogChannel {
                            id: item.id,
                            name: item.name,
                            is_private: item.is_private,
                            num_members: item.num_members,
                            last_message_at: time(slack_time(&item.last_message_at)?),
                            default_action: if default_merge_room_id.is_some() {
                                "merge"
                            } else {
                                "create"
                            }
                            .into(),
                            default_merge_room_id,
                            locked_room_id: locked.map(|room| room.id),
                            locked_room_name: locked.map(|room| room.name.clone()),
                            coverage,
                        })
                    })
                    .collect::<campfire_db::Result<_>>()?;
            }
            Ok(answer)
        })
        .await
        .map_err(Error::internal)?;
    c.json(StatusCode::OK, &dto)
}

async fn personal_catalog_for(c: &mut Ctx, viewer: User) -> Result {
    let user = viewer.id;
    let secrets = c.app().secrets.clone();
    catalog::sweep(c.app()).await.map_err(Error::internal)?;
    let dto = c
        .app()
        .db
        .read(move |conn| {
            let (grant, scan) = scan_data(conn, user, CatalogKind::Personal)?;
            let status = scan_status(scan.as_ref());
            let mut answer = api::SlackPersonalCatalog {
                scan_id: None,
                status,
                active_count: 0,
                checked_count: 0,
                total_count: 0,
                skipped_empty: 0,
                skipped_stale: 0,
                error: None,
                started_at: None,
                finished_at: None,
                conversations: vec![],
                users: vec![],
            };
            if let (Some(grant), Some(scan)) = (grant, scan) {
                answer.scan_id = Some(scan.id);
                answer.active_count = scan.active_count;
                answer.checked_count = scan.progress.checked_count;
                answer.total_count = scan.progress.total_count;
                answer.skipped_empty = scan.progress.skipped_empty;
                answer.skipped_stale = scan.progress.skipped_stale;
                answer.error = scan.error;
                answer.started_at = Some(time(scan.started_at));
                answer.finished_at = scan.finished_at.map(time);
                if scan.status != ScanStatus::Completed {
                    return Ok(answer);
                }
                let eligible: Vec<_> = catalog::human_users(conn)?
                    .into_iter()
                    .filter(|u| u.id != user)
                    .collect();
                answer.users = eligible
                    .iter()
                    .map(|user| api::SlackSmartfireUser {
                        id: user.id,
                        name: user.name.clone(),
                        email: user
                            .email_address
                            .clone()
                            .filter(|_| viewer.can_administer(None, false)),
                        avatar_url: campfire_runtime::presenters::avatar_path(&secrets, user),
                    })
                    .collect();
                let keys = scan
                    .progress
                    .items
                    .iter()
                    .map(|item| item.key(user))
                    .collect::<Vec<_>>();
                let mut coverage = SlackImportCoverage::summary_for_member_keys(
                    conn,
                    grant.slack_workspace_id,
                    user,
                    &keys,
                )?;
                let participants: HashSet<_> = scan
                    .progress
                    .items
                    .iter()
                    .flat_map(|item| &item.member_ids)
                    .map(String::as_str)
                    .filter(|id| *id != grant.slack_user_id)
                    .collect();
                let ids: Vec<_> = participants.iter().copied().collect();
                let directory =
                    SlackWorkspaceUser::list_for_ids(conn, grant.slack_workspace_id, &ids)?;
                let peers = catalog::peers(conn, &grant, &participants, &directory, &eligible)?;
                answer.conversations = scan
                    .progress
                    .items
                    .into_iter()
                    .map(|item| {
                        let coverage = coverage.remove(&item.key(user));
                        let members: Vec<_> = item
                            .member_ids
                            .iter()
                            .filter_map(|id| peers.get(id))
                            .cloned()
                            .collect();
                        let name = if item.self_dm {
                            "your notes".into()
                        } else if members.is_empty() {
                            item.name
                        } else {
                            members
                                .iter()
                                .map(|peer| peer.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        };
                        Ok(api::SlackCatalogDm {
                            id: item.id,
                            kind: if item.is_mpim { "mpim" } else { "im" }.into(),
                            self_dm: item.self_dm,
                            last_message_at: time(slack_time(&item.last_message_at)?),
                            coverage: coverage.map(|row| coverage_wire(row, &name)),
                            name,
                            peers: members,
                        })
                    })
                    .collect::<campfire_db::Result<_>>()?;
            }
            Ok(answer)
        })
        .await
        .map_err(Error::internal)?;
    c.json(StatusCode::OK, &dto)
}

pub(super) async fn show_admin(c: &mut Ctx) -> Result {
    let user = administrator(c).await?;
    admin_catalog_for(c, user.id).await
}

pub(super) async fn scan_admin(c: &mut Ctx) -> Result {
    let user = administrator(c).await?;
    let form: api::StartSlackCatalogScan = body(c).await?;
    if catalog::start(
        c.app(),
        user.id,
        CatalogKind::Workspace,
        form.include_private,
        form.refresh,
    )
    .await
    .map_err(Error::internal)?
    .is_none()
    {
        return Err(refusal(c, "Connect your Slack account first."));
    }
    admin_catalog_for(c, user.id).await
}

pub(super) async fn cancel_admin(c: &mut Ctx) -> Result {
    let user = administrator(c).await?;
    catalog::cancel(c.app(), user.id, CatalogKind::Workspace)
        .await
        .map_err(Error::internal)?;
    admin_catalog_for(c, user.id).await
}

pub(super) async fn import_admin(c: &mut Ctx) -> Result {
    let user = administrator(c).await?;
    let form: api::StartAdminSlackImport = body(c).await?;
    let started = runs::start_modal(c, &user, runs::ModalImport::Workspace(form)).await?;
    reply_started(c, true, started).await
}

pub(super) async fn show_personal(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    personal_catalog_for(c, user).await
}

pub(super) async fn scan_personal(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let form: api::StartPersonalCatalogScan = body(c).await?;
    if catalog::start(c.app(), user.id, CatalogKind::Personal, false, form.refresh)
        .await
        .map_err(Error::internal)?
        .is_none()
    {
        return Err(refusal(c, "Connect your Slack account first."));
    }
    personal_catalog_for(c, user).await
}

pub(super) async fn cancel_personal(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    catalog::cancel(c.app(), user.id, CatalogKind::Personal)
        .await
        .map_err(Error::internal)?;
    personal_catalog_for(c, user).await
}

pub(super) async fn import_personal(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let form: api::StartPersonalDmImport = body(c).await?;
    let started = runs::start_modal(c, &user, runs::ModalImport::Personal(form)).await?;
    reply_started(c, false, started).await
}
