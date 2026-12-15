//! app/controllers/activity_items_controller.rb; state and accessibility belong to WS12.
use crate::{
    app::AppCtx,
    concerns::{self, Before},
    controllers::presenters::activity,
};
use campfire_db::{ActivityItem, models::activity_item::ActivityQuery};
use campfire_kit::{Ctx, Error, Result, StatusCode, format};
fn filters(c: &Ctx) -> (String, String) {
    let status = c
        .param_str("status")
        .filter(|s| ["unread", "read", "handled"].contains(s))
        .unwrap_or("unread")
        .into();
    let kind = c
        .param_str("type")
        .filter(|s| {
            campfire_presentation::activity::TYPES
                .iter()
                .any(|(key, _)| key == s)
        })
        .unwrap_or("all")
        .into();
    (status, kind)
}
pub async fn index(c: &mut Ctx) -> Result {
    concerns::before_actions(c, Before::default()).await?;
    if *c.respond_to(&[&format::HTML, &format::JSON])? == format::HTML {
        return campfire_runtime::navigation::redirect(c).await;
    }
    let viewer = concerns::require_current_user(c)?.clone();
    let viewer_id = viewer.id;
    c.app()
        .db
        .write(move |tx| {
            campfire_db::models::huddle_invitations::resolve_overdue(tx, Some(viewer_id))?;
            campfire_db::AgentApproval::resolve_overdue(tx, Some(viewer_id))
        })
        .await
        .map_err(Error::internal)?;
    let (filter, kind) = filters(c);
    let app = c.app().clone();
    let f = filter.clone();
    let k = kind.clone();
    let raw_before = c.param_str("before").map(str::to_owned);
    let (payloads, unread, next) = c
        .app()
        .db
        .read(move |conn| {
            let rows = ActivityItem::query_accessible(
                conn,
                &viewer,
                ActivityQuery {
                    state: Some(&f),
                    type_filter: Some(&k),
                    before: raw_before.as_deref(),
                    limit: Some(100),
                },
            )?;
            let unread = ActivityItem::unread_count(conn, &viewer, app.db.env().now())? as usize;
            let next = (rows.len() == 100).then(|| rows.last().unwrap().id);
            let sources = activity::Sources::load_json(conn, &rows)?;
            let payloads = rows
                .iter()
                .map(|item| activity::payload_with_sources(conn, &app, item, &sources))
                .collect::<campfire_db::Result<Vec<_>>>()?;
            Ok((payloads, unread, next))
        })
        .await
        .map_err(Error::internal)?;
    no_store(c);
    #[derive(serde::Serialize)]
    struct Index<'a> {
        activity_items: Vec<activity::Payload>,
        filter: &'a str,
        type_filter: &'a str,
        unread_count: usize,
        next_cursor: Option<i64>,
    }
    c.json(
        StatusCode::OK,
        &Index {
            activity_items: payloads,
            filter: &filter,
            type_filter: &kind,
            unread_count: unread,
            next_cursor: next,
        },
    )
}

fn no_store(c: &mut Ctx) {
    c.no_store();
    c.set_header("cache-control", "no-store");
    c.set_header("pragma", "no-cache");
}
