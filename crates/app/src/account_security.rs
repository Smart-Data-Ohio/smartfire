//! Successful account mutations audited by app/controllers/accounts{,/*}_controller.rb.
use campfire_db::models::audit_log::{AuditLog, Context, NewAuditLog, Target};
use campfire_db::{Account, Result, Tx};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

fn record(
    tx: &Tx<'_>,
    account: &Account,
    action: &str,
    changes: Value,
    context: &Context,
) -> Result<()> {
    AuditLog::record(
        tx,
        NewAuditLog {
            action: action.into(),
            target: Some(Target::from(account)),
            changes: Some(changes),
            ..Default::default()
        },
        context,
    )?;
    Ok(())
}

pub fn settings_changed(
    tx: &Tx<'_>,
    before: &Account,
    after: &Account,
    before_logo: bool,
    after_logo: bool,
    banner: Option<(Option<i64>, Option<i64>)>,
    context: &Context,
) -> Result<()> {
    let mut changes = Map::new();
    if before.name != after.name {
        changes.insert(
            "name".into(),
            json!({"before":before.name,"after":after.name}),
        );
    }
    let previous = before.settings().restrict_room_creation_to_administrators();
    let current = after.settings().restrict_room_creation_to_administrators();
    if previous != current {
        changes.insert(
            "restrict_room_creation_to_administrators".into(),
            json!({"before":previous,"after":current}),
        );
    }
    let previous = before.settings().stage_audience_budget();
    let current = after.settings().stage_audience_budget();
    if previous != current {
        changes.insert(
            "stage_audience_budget".into(),
            json!({"before":previous,"after":current}),
        );
    }
    let previous = before.settings().upload_limit_bytes();
    let current = after.settings().upload_limit_bytes();
    if previous != current {
        changes.insert(
            "upload_limit_bytes".into(),
            json!({"before":previous,"after":current}),
        );
    }
    let before_settings = before.settings();
    let after_settings = after.settings();
    for (key, previous, current) in [
        (
            "storage_max_file_bytes",
            before_settings.storage_max_file_bytes(),
            after_settings.storage_max_file_bytes(),
        ),
        (
            "storage_quota_bytes",
            before_settings.storage_quota_bytes(),
            after_settings.storage_quota_bytes(),
        ),
    ] {
        if previous != current {
            changes.insert(key.into(), json!({"before":previous,"after":current}));
        }
    }
    let previous = before_settings.agent_guidelines();
    let current = after_settings.agent_guidelines();
    if previous != current {
        changes.insert(
            "agent_guidelines".into(),
            json!({"before":style_summary(Some(previous)),"after":style_summary(Some(current))}),
        );
    }
    if before_logo != after_logo {
        changes.insert(
            "logo".into(),
            json!({"before":before_logo,"after":after_logo}),
        );
    }
    if let Some((before, after)) = banner.filter(|(before, after)| before != after) {
        changes.insert("banner".into(), json!({"before": before, "after": after}));
    }
    if !changes.is_empty() {
        record(
            tx,
            after,
            "account.settings.change",
            Value::Object(changes),
            context,
        )?;
    }
    Ok(())
}

pub fn join_code_reset(tx: &Tx<'_>, account: &Account, context: &Context) -> Result<()> {
    record(tx, account, "account.join_code.reset", json!({}), context)
}

/// The workspace got `count` wrong join codes in one window, and takes no more for now.
pub fn join_codes_limited(
    tx: &Tx<'_>,
    account: &Account,
    count: u64,
    context: &Context,
) -> Result<()> {
    let changes = json!({"wrong_codes": count});
    record(tx, account, "account.join_code.limit", changes, context)
}

/// Rails AuditLog::DIGEST_PREFIX_LENGTH is 12; sizes count UTF-8 bytes, not characters.
fn style_summary(styles: Option<&str>) -> Value {
    let styles = styles.unwrap_or_default();
    let digest = format!("{:x}", Sha256::digest(styles.as_bytes()));
    json!({"size":styles.len(),"digest":&digest[..12]})
}
pub fn styles_changed(
    tx: &Tx<'_>,
    before: &Account,
    account: &Account,
    context: &Context,
) -> Result<()> {
    if before.custom_styles != account.custom_styles {
        record(
            tx,
            account,
            "account.custom_styles.change",
            json!({"custom_styles":{
                "before":style_summary(before.custom_styles.as_deref()),"after":style_summary(account.custom_styles.as_deref())
            }}),
            context,
        )?;
    }
    Ok(())
}

pub fn logo_removed(tx: &Tx<'_>, account: &Account, context: &Context) -> Result<()> {
    // Accounts::LogosController records this pair even when no attachment existed.
    record(
        tx,
        account,
        "account.settings.change",
        json!({"logo":{"before":true,"after":false}}),
        context,
    )
}

pub fn banner_removed(tx: &Tx<'_>, account: &Account, context: &Context) -> Result<()> {
    record(
        tx,
        account,
        "account.settings.change",
        json!({"banner":{"before":true,"after":false}}),
        context,
    )
}
