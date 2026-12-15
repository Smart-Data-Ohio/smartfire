//! `AccountsController` (reference/app/controllers/accounts_controller.rb): account settings.

pub mod audit_logs;
pub mod banners;
pub mod bots;

pub mod icons;

pub mod logos;
pub mod users;

use campfire_db::Account;
use campfire_kit::{Ctx, Error, Result};

use crate::app::AppCtx;

/// `Current.account` where the reference dereferences it (a nil account raises NoMethodError).
pub async fn current_account(c: &Ctx) -> Result<Account> {
    c.app()
        .db
        .read(Account::first)
        .await
        .map_err(Error::internal)?
        .ok_or_else(|| Error::internal(anyhow::anyhow!("no account")))
}
