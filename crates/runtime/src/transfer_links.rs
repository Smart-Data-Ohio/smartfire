//! `User::Transferable`: the links that sign a member in on another device. Nothing stores a link,
//! so each names the last change that signed its member's and its issuer's devices out, and stops
//! working at the next one.
use campfire_db::models::audit_log::{AuditLog, Context, NewAuditLog, Target};
use campfire_db::{CachedStatements, Connection, Result, Timestamp, Tx, User};
use rails_compat::Secrets;
use rails_compat::signed_id::{TRANSFER_EXPIRES_IN, combine_purposes, verifier};
use serde_json::json;

/// The audited actions that end a member's sessions, and with them the open links: each writes its
/// row in the transaction that ends the sessions (two-step setup, right after it).
pub const REVOKING_ACTIONS: &[&str] = &[
    "session.revoke",
    "session.revoke_others",
    "two_factor.enable",
    "two_factor.reset",
    "user.ban",
    "user.deactivate",
    "user.password.change",
    "user.password.reset",
];

/// A link for signing in as `user`, good for four hours. `issuer` is the member themself or an
/// administrator.
pub fn generate(
    conn: &Connection,
    secrets: &Secrets,
    issuer: &User,
    user: &User,
    now: Timestamp,
) -> Result<String> {
    Ok(verifier(secrets).generate(
        &json!([
            user.id,
            last_revocation(conn, user.id)?,
            issuer.id,
            last_revocation(conn, issuer.id)?
        ]),
        Some(&purpose()),
        Some(now.jiff() + TRANSFER_EXPIRES_IN),
    ))
}

/// The member `transfer_id` signs in, while the link is good: unexpired, neither its member nor
/// its issuer signed out since, and its issuer still allowed to make it.
pub fn verify(
    conn: &Connection,
    secrets: &Secrets,
    transfer_id: &str,
    now: Timestamp,
) -> Result<Option<i64>> {
    let Ok(value) = verifier(secrets).verify(transfer_id, Some(&purpose()), now.jiff()) else {
        return Ok(None);
    };
    let Ok([user_id, user_revocation, issuer_id, issuer_revocation]) =
        serde_json::from_value::<[i64; 4]>(value)
    else {
        return Ok(None);
    };
    let allowed = User::find_by_id(conn, issuer_id)?.is_some_and(|issuer| {
        issuer.is_active() && (issuer.id == user_id || issuer.is_administrator())
    });
    Ok((allowed
        && last_revocation(conn, user_id)? == user_revocation
        && last_revocation(conn, issuer_id)? == issuer_revocation)
        .then_some(user_id))
}

/// Record that an administrator made a link for `user`.
pub fn record_created(tx: &Tx<'_>, user: &User, context: &Context) -> Result<()> {
    AuditLog::record(
        tx,
        NewAuditLog {
            action: "user.sign_in_link.create".into(),
            target: Some(Target::from(user)),
            ..Default::default()
        },
        context,
    )?;
    Ok(())
}

fn purpose() -> String {
    combine_purposes("User", Some("transfer"))
}

fn last_revocation(conn: &Connection, user_id: i64) -> Result<i64> {
    Ok(conn.query_row_cached(
        "SELECT COALESCE(MAX(id), 0) FROM audit_logs WHERE target_type = 'User' AND target_id = ?1 \
         AND action IN (SELECT value FROM json_each(?2))",
        rusqlite::params![user_id, json!(REVOKING_ACTIONS).to_string()],
        |row| row.get(0),
    )?)
}
