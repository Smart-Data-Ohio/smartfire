//! The facts the classic thread lists' rows show, preloaded for a page and independent of HTTP rendering.
use super::*;

/// Read-only page snapshot for the classic lists' JSON rows. These facts are not write
/// authority: mutations continue to check the live model policies in their transaction.
pub struct WorkReadFacts {
    rooms: HashMap<i64, Room>,
    users: HashMap<i64, User>,
    owners: WorkOwners,
    memberships: HashMap<i64, ThreadMembership>,
    message_counts: HashMap<i64, i64>,
    member_counts: HashMap<i64, i64>,
    viewer_rooms: HashSet<i64>,
    viewer: User,
    custom_icons: HashSet<String>,
}

pub struct WorkReadPermissions {
    pub settings: bool,
    pub lifecycle: bool,
    pub assignment: bool,
    pub manageable: bool,
}

impl WorkReadFacts {
    pub fn custom_icon(&self, name: &str) -> bool {
        self.custom_icons.contains(name)
    }

    pub fn room(&self, thread: &ChannelThread) -> Result<&Room> {
        self.rooms.get(&thread.room_id).or_not_found("Room")
    }

    pub fn user(&self, id: i64) -> Result<&User> {
        self.users.get(&id).or_not_found("User")
    }

    pub fn owner_active(&self, thread: &ChannelThread) -> bool {
        self.owners.available(thread)
    }

    pub fn membership(&self, thread: &ChannelThread) -> Option<&ThreadMembership> {
        self.memberships.get(&thread.id)
    }

    pub fn message_count(&self, thread: &ChannelThread) -> i64 {
        self.message_counts.get(&thread.id).copied().unwrap_or(0)
    }

    pub fn member_count(&self, thread: &ChannelThread) -> i64 {
        self.member_counts.get(&thread.id).copied().unwrap_or(0)
    }

    pub fn permissions(&self, thread: &ChannelThread) -> Result<WorkReadPermissions> {
        let (room, viewer) = (self.room(thread)?, &self.viewer);
        let member = self.viewer_rooms.contains(&thread.room_id);
        Ok(WorkReadPermissions {
            settings: thread.settings_manageable_in_room(room, viewer),
            lifecycle: thread.manageable_in_room(room, viewer),
            assignment: thread.work_assignment_manageable_in_room(room, viewer, member),
            manageable: thread.work_manageable_in_room(room, viewer, member),
        })
    }
}

impl ChannelThread {
    /// Preload every per-row fact once, including distinct rooms, owners and agent grants.
    pub fn work_read_facts(
        conn: &Connection,
        threads: &[Self],
        viewer: &User,
    ) -> Result<WorkReadFacts> {
        let ids = threads.iter().map(|thread| thread.id).collect::<Vec<_>>();
        let room_ids = threads
            .iter()
            .map(|thread| thread.room_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let user_ids = threads
            .iter()
            .flat_map(|thread| std::iter::once(thread.creator_id).chain(thread.work_owner_id))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let rooms = Room::for_ids(conn, &room_ids)?
            .into_iter()
            .map(|room| (room.id, room))
            .collect();
        let users: HashMap<i64, User> = if user_ids.is_empty() {
            HashMap::new()
        } else {
            User::where_ids(conn, &user_ids)?
                .into_iter()
                .map(|user| (user.id, user))
                .collect()
        };
        let icon_names = users
            .values()
            .filter_map(|user| user.icon_name.as_ref())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let custom_icons = if icon_names.is_empty() {
            HashSet::new()
        } else {
            query_all(
                conn,
                "SELECT name FROM workspace_icons WHERE name IN (SELECT value FROM json_each(?))",
                [serde_json::json!(icon_names).to_string()],
                |row| row.get(0),
            )?
            .into_iter()
            .collect()
        };
        let owners = Self::work_owners(conn, threads)?;
        let (memberships, member_counts, viewer_rooms) = if ids.is_empty() {
            (HashMap::new(), HashMap::new(), HashSet::new())
        } else {
            let ids_json = serde_json::json!(ids).to_string();
            let memberships = query_all(conn,
                "SELECT * FROM thread_memberships WHERE user_id=? AND thread_id IN (SELECT value FROM json_each(?))",
                params![viewer.id, ids_json], ThreadMembership::from_row)?
                .into_iter().map(|member| (member.thread_id, member)).collect();
            let member_counts = query_all(conn,
                "SELECT thread_id,COUNT(*) FROM thread_memberships WHERE thread_id IN (SELECT value FROM json_each(?)) GROUP BY thread_id",
                [&ids_json], |row| Ok((row.get(0)?, row.get(1)?)))?.into_iter().collect();
            let viewer_rooms = Membership::for_user(conn, viewer.id)?
                .into_iter()
                .map(|member| member.room_id)
                .collect();
            (memberships, member_counts, viewer_rooms)
        };
        Ok(WorkReadFacts {
            rooms,
            users,
            owners,
            memberships,
            member_counts,
            viewer_rooms,
            message_counts: Self::board_reply_counts(conn, &ids)?,
            viewer: viewer.clone(),
            custom_icons,
        })
    }
}
