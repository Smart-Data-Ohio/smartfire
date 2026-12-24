//! `campfire_runtime`'s keyset cursors, and the `before` parameter that carries one.

use campfire_db::Timestamp;
use campfire_kit::{Ctx, Result};
pub(crate) use campfire_runtime::cursor::*;

use crate::error::{fail, validation};

/// The request's `before` cursor: `None` for the first page, a 422 for one [`encode`] didn't
/// make.
pub(crate) fn before(c: &mut Ctx) -> Result<Option<(Timestamp, i64)>> {
    let Some(raw) = c.param_str("before").filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    match decode(raw) {
        Some(key) => Ok(Some(key)),
        None => Err(fail(c, validation("before", "is invalid"))),
    }
}
