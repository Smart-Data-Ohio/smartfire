//! `PresenceChannel` (reference/app/channels/presence_channel.rb): a `RoomChannel` that marks the
//! membership connected while subscribed (`Membership::Connectable`) and tells the user's other
//! windows the room has been read.
//!
//! Each subscription counts in the membership's connections through the database's
//! [`RoomCounts`], which the SPA's sync connections share: it takes back only a count it still
//! holds, so a count another connection reset after it lapsed is left alone.
use std::sync::Arc;

use campfire_cable::{Channel, ChannelError, ChannelResult, Params, Subscription};
use campfire_db::{Database, Membership, Room, RoomCounts};

use super::broadcasts::read_room;
use super::{CableUser, room};

pub struct PresenceChannel {
    db: Database,
    room: Option<Room>,
    /// The database's, shared with the sync connections.
    room_counts: Arc<RoomCounts>,
    /// This subscription's number in `room_counts`.
    connection: u64,
}

impl PresenceChannel {
    pub fn new(db: Database) -> Self {
        let room_counts = db.room_counts().clone();
        let connection = room_counts.next_connection();
        Self {
            db,
            room: None,
            room_counts,
            connection,
        }
    }

    /// `present`: `membership.present`, then `broadcast_read_room`. Raises (NoMethodError on nil)
    /// once the membership is gone. A subscription that already holds a count only reads the
    /// room again.
    async fn present(&self, sub: &Subscription<CableUser>) -> ChannelResult {
        let (counts, connection) = (self.room_counts.clone(), self.connection);
        let present = move |membership: &mut Membership, tx: &mut campfire_db::Tx<'_>| {
            counts.count(tx, membership, connection, true)?;
            // Single-page app only: an authoritative row after the read.
            campfire_db::models::membership::PresentRead {
                user_id: membership.user_id,
                room_id: membership.room_id,
            }
            .emit(tx);
            Ok(())
        };
        if !self.with_membership(sub, present).await? {
            return Err(nil_membership());
        }
        // `membership.room_id` finds the membership again.
        let room_id = self.membership(sub).await?.room_id;
        read_room(sub.server(), sub.current_user().id, room_id);
        Ok(())
    }

    /// `absent`: `membership&.disconnected`, so a membership removed with its room is skipped,
    /// for a count this subscription still holds.
    async fn absent(&self, sub: &Subscription<CableUser>) -> ChannelResult {
        let (counts, connection) = (self.room_counts.clone(), self.connection);
        let found = self
            .with_membership(sub, move |membership, tx| {
                counts.release(tx, membership, connection)
            })
            .await?;
        if !found {
            self.forget_room(sub)?;
        }
        Ok(())
    }

    /// `refresh`: `membership&.refresh_connection`, for this subscription's own count. One that
    /// another connection reset after it lapsed is counted again, so that connection closing
    /// doesn't take the room away while this window still shows it.
    async fn refresh(&self, sub: &Subscription<CableUser>) -> ChannelResult {
        let (counts, connection) = (self.room_counts.clone(), self.connection);
        let found = self
            .with_membership(sub, move |membership, tx| {
                counts.count(tx, membership, connection, false)
            })
            .await?;
        if !found {
            self.forget_room(sub)?;
        }
        Ok(())
    }

    /// Drops this subscription's count in a membership that's gone, as `absent` does.
    fn forget_room(&self, sub: &Subscription<CableUser>) -> ChannelResult {
        let (room_id, _) = self.ids(sub)?;
        self.room_counts.forget(self.connection, Some(room_id));
        Ok(())
    }

    /// `@room.memberships.find_by(user: current_user)`, which is nil (and so raises
    /// NoMethodError) once the membership is gone.
    async fn membership(&self, sub: &Subscription<CableUser>) -> ChannelResult<Membership> {
        let (room_id, user_id) = self.ids(sub)?;
        self.db
            .read(move |conn| Membership::find_by_room_and_user(conn, room_id, user_id))
            .await?
            .ok_or_else(nil_membership)
    }

    /// Applies `change` to the membership; false when there's none.
    async fn with_membership(
        &self,
        sub: &Subscription<CableUser>,
        change: impl FnOnce(&mut Membership, &mut campfire_db::Tx<'_>) -> campfire_db::Result<()>
        + Send
        + 'static,
    ) -> ChannelResult<bool> {
        let (room_id, user_id) = self.ids(sub)?;
        let found = self
            .db
            .write(move |tx| {
                match Membership::find_by_room_and_user(tx.conn(), room_id, user_id)? {
                    Some(mut membership) => change(&mut membership, tx).map(|()| true),
                    None => Ok(false),
                }
            })
            .await?;
        Ok(found)
    }

    fn ids(&self, sub: &Subscription<CableUser>) -> ChannelResult<(i64, i64)> {
        // `@room` is only nil after a rejection, when these callbacks don't run.
        let room = self
            .room
            .as_ref()
            .ok_or_else(|| ChannelError("undefined method 'memberships' for nil".into()))?;
        Ok((room.id, sub.current_user().id))
    }
}

impl Drop for PresenceChannel {
    /// A subscription that ended holds no counts, even one whose `absent` didn't go through.
    fn drop(&mut self) {
        self.room_counts.forget(self.connection, None);
    }
}

fn nil_membership() -> ChannelError {
    ChannelError("undefined method for nil (membership)".into())
}

#[async_trait::async_trait]
impl Channel<CableUser> for PresenceChannel {
    /// `subscribed`, then `on_subscribe :present, unless: :subscription_rejected?`.
    async fn subscribed(&mut self, sub: &mut Subscription<CableUser>) -> ChannelResult {
        self.room = room::subscribe(&self.db, sub).await?;
        if !sub.rejected() {
            self.present(sub).await?;
        }
        Ok(())
    }

    /// `on_unsubscribe :absent, unless: :subscription_rejected?`.
    async fn unsubscribed(&mut self, sub: &mut Subscription<CableUser>) -> ChannelResult {
        if !sub.rejected() {
            self.absent(sub).await?;
        }
        Ok(())
    }

    async fn perform(
        &mut self,
        action: &str,
        _data: &Params,
        sub: &mut Subscription<CableUser>,
    ) -> ChannelResult<bool> {
        if sub.rejected() {
            return Ok(false);
        }
        match action {
            "present" => self.present(sub).await?,
            "absent" => self.absent(sub).await?,
            "refresh" => self.refresh(sub).await?,
            "subscribed" => self.room = room::subscribe(&self.db, sub).await?,
            _ => return Ok(false),
        }
        Ok(true)
    }
}
