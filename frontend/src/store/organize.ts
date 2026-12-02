/**
 * Sidebar organisation in the store (S3): the viewer's categories, favourites and notification
 * levels. Pure reducers for the category events and membership replies, plus the overlay that
 * shows an organising change at once while the server confirms it.
 */
import type { Involvement } from "../gen/Involvement.ts";
import type { Membership, RoomCategory, SidebarRow } from "./model.ts";
import { notificationRow } from "./notification-preferences.ts";
import { categoryTouchedSince, isStale, touchedSince } from "./row-touches.ts";
import type { SidebarState, State } from "./state.ts";
import { sharedLayout } from "./workspace-layout.ts";

/** The organisation fields a pending change can set on a membership. */
export interface MembershipPatch {
  readonly favoritePosition?: number | null;
  readonly roomCategoryId?: number | null;
  readonly involvement?: Involvement;
  /** Muting marks the room read: shown read at once, like the rest of the change. */
  readonly unreadAt?: null;
}

/**
 * What the viewer asked for and the server hasn't confirmed yet, drawn over the rows and
 * categories the server sent. Sync events keep updating the base underneath; when the change
 * settles its entries are dropped, leaving the server's answer (or, after a refusal, the state
 * from before).
 */
export interface SidebarOverlay {
  /** Pending membership fields by room id. */
  readonly memberships: Readonly<Record<number, MembershipPatch>>;
  /** A category as it will be (a new one under a temporary negative id), or `null` while deleted. */
  readonly categories: Readonly<Record<number, RoomCategory | null>>;
}

export const emptyOverlay: SidebarOverlay = { memberships: {}, categories: {} };

/** Where a drag or a menu puts a room. */
export type RoomSlot =
  /** Among the favourites, at this 0-based index (counted without the room itself). */
  | { readonly kind: "favorite"; readonly index: number }
  /** Out of the favourites, into this category. */
  | { readonly kind: "category"; readonly categoryId: number }
  /** Out of the favourites and out of any personal category: back to its home section or shared category. */
  | { readonly kind: "home" }
  /** Out of the favourites, keeping its category. */
  | { readonly kind: "unfavorite" };

/** The server's category limit (`RoomCategory::NAME_LIMIT`). */
export const CATEGORY_NAME_LIMIT = 50;

/** Any conversation in the sidebar can go in a personal category. */
export function canCategorize(_row: SidebarRow): boolean {
  return true;
}

/** What "Mute" toggles back to: everything for direct messages, mentions for the rest. */
export function defaultInvolvement(row: SidebarRow): Involvement {
  return row.room.kind === "direct" ? "everything" : "mentions";
}

function byPosition(left: RoomCategory, right: RoomCategory): number {
  return left.position === right.position ? left.id - right.id : left.position - right.position;
}

/** Favourites the way the server orders them: `(favoritePosition, membership.id)`. */
export function byFavoritePosition(left: SidebarRow, right: SidebarRow): number {
  const leftPosition = left.membership.favoritePosition ?? 0;
  const rightPosition = right.membership.favoritePosition ?? 0;

  return leftPosition === rightPosition
    ? left.membership.id - right.membership.id
    : leftPosition - rightPosition;
}

function patchedCategories(
  base: readonly RoomCategory[],
  pending: SidebarOverlay["categories"],
): readonly RoomCategory[] {
  const byId = new Map(base.map((category) => [category.id, category]));

  for (const [id, category] of Object.entries(pending)) {
    if (category === null) {
      byId.delete(Number(id));
    } else {
      byId.set(category.id, category);
    }
  }

  return [...byId.values()].sort(byPosition);
}

function patchedRows(
  base: SidebarState["rows"],
  pending: SidebarOverlay["memberships"],
): SidebarState["rows"] {
  const rows = { ...base };

  for (const [id, patch] of Object.entries(pending)) {
    const row = rows[Number(id)];

    if (row !== undefined) {
      rows[Number(id)] = { ...row, membership: { ...row.membership, ...patch } };
    }
  }

  return rows;
}

const views = new WeakMap<SidebarState, SidebarState>();

/**
 * The sidebar as the viewer should see it: the server's rows and categories with every pending
 * change drawn on top. The same object while nothing is pending; cached per sidebar state.
 */
export function organizedSidebar(sidebar: SidebarState): SidebarState {
  const { memberships, categories } = sidebar.overlay;

  if (
    sidebar.notificationPreferences === undefined &&
    Object.keys(memberships).length === 0 &&
    Object.keys(categories).length === 0
  ) {
    return sidebar;
  }

  const cached = views.get(sidebar);

  if (cached !== undefined) {
    return cached;
  }

  const nextCategories = patchedCategories(sidebar.categories, categories);
  const categoryIds = new Set(nextCategories.map((category) => category.id));
  const layout = sharedLayout(sidebar);
  const sharedIds = new Set(layout.categories.map((category) => category.id));
  const places = new Map(layout.rooms.map((place) => [place.roomId, place]));

  const view: SidebarState = {
    ...sidebar,
    rows: Object.fromEntries(
      Object.entries(patchedRows(sidebar.rows, memberships)).map(([id, row]) => {
        const rawSharedId =
          row.room.kind === "direct"
            ? null
            : (places.get(row.room.id)?.workspaceCategoryId ?? null);

        return [
          id,
          notificationRow(row, sidebar.notificationPreferences, sidebar.notificationClock ?? 0, {
            favorited: row.membership.favoritePosition !== null,
            roomCategoryId:
              row.membership.roomCategoryId !== null &&
              categoryIds.has(row.membership.roomCategoryId)
                ? row.membership.roomCategoryId
                : null,
            workspaceCategoryId:
              rawSharedId !== null && sharedIds.has(rawSharedId) ? rawSharedId : null,
          }),
        ];
      }),
    ),
    categories: nextCategories,
  };

  views.set(sidebar, view);

  return view;
}

function withOverlay(state: State, overlay: SidebarOverlay): State {
  return { ...state, sidebar: { ...state.sidebar, overlay } };
}

/** Draws a pending change over the sidebar (a later entry for the same key wins). */
export function addOverlay(state: State, entry: SidebarOverlay): State {
  const { overlay } = state.sidebar;

  return withOverlay(state, {
    memberships: { ...overlay.memberships, ...entry.memberships },
    categories: { ...overlay.categories, ...entry.categories },
  });
}

/** Keeps the keys whose value isn't the one `entry` put there. */
function without<V>(
  current: Readonly<Record<number, V>>,
  entry: Readonly<Record<number, V>>,
): Readonly<Record<number, V>> {
  return Object.fromEntries(
    Object.entries(current).filter(([id, value]) => entry[Number(id)] !== value),
  );
}

/**
 * Drops a settled change's entries. Only the values this entry put there go: a newer change to
 * the same room or category keeps showing.
 */
export function dropOverlay(state: State, entry: SidebarOverlay): State {
  const { overlay } = state.sidebar;

  return withOverlay(state, {
    memberships: without(overlay.memberships, entry.memberships),
    categories: without(overlay.categories, entry.categories),
  });
}

function withCategories(state: State, categories: readonly RoomCategory[]): State {
  return { ...state, sidebar: { ...state.sidebar, categories } };
}

/** A category was created, renamed, folded or moved (`sidebar.category.upserted`, or a reply). */
export function upsertCategory(state: State, category: RoomCategory): State {
  const others = state.sidebar.categories.filter((held) => held.id !== category.id);

  return withCategories(state, [...others, category].sort(byPosition));
}

/**
 * A new category the server has made takes over from its draft in one step, so the sidebar never
 * shows both: the category lands (guarded as `landCategory` is, `since` the create's ticket), the
 * draft's entry goes, and `settled` (the room being moved into it, placed under its real id)
 * shows until that move settles too.
 */
export function landCreatedCategory(
  state: State,
  category: RoomCategory,
  draft: SidebarOverlay,
  settled: SidebarOverlay,
  since: number,
): State {
  return addOverlay(dropOverlay(landCategory(state, category, since), draft), settled);
}

/** Every category, after a reorder. */
export function setCategories(state: State, categories: readonly RoomCategory[]): State {
  return withCategories(state, categories.toSorted(byPosition));
}

/**
 * A whole category list from an HTTP reply, `since` its request's ticket: a category the sync path
 * changed (or removed) after that keeps the store's copy (or stays gone), and one sync added
 * stays.
 */
export function replyCategories(
  state: State,
  categories: readonly RoomCategory[],
  since: number,
): readonly RoomCategory[] {
  const fresh = categories.filter((category) => !categoryTouchedSince(state, category.id, since));

  const synced = state.sidebar.categories.filter((category) =>
    categoryTouchedSince(state, category.id, since),
  );

  return [...fresh, ...synced].sort(byPosition);
}

/** Whether a category reply (the request holding `since`) is older than the store's word on it. */
function categoryReplyIsStale(state: State, categoryId: number, since: number): boolean {
  return isStale(state, since) || categoryTouchedSince(state, categoryId, since);
}

/**
 * A rename or fold reply, `since` its request's ticket: dropped when a resync landed after the
 * request began, or the sync path changed or removed the category meanwhile (the server publishes
 * whatever the reply knew that sync didn't).
 */
export function landCategory(state: State, category: RoomCategory, since: number): State {
  return categoryReplyIsStale(state, category.id, since) ? state : upsertCategory(state, category);
}

/** A reorder reply's list, `since` its request's ticket; nothing once a resync made it stale. */
export function landCategories(
  state: State,
  categories: readonly RoomCategory[],
  since: number,
): State {
  return isStale(state, since)
    ? state
    : withCategories(state, replyCategories(state, categories, since));
}

/** A delete reply, `since` its request's ticket, guarded as `landCategory` is. */
export function landCategoryRemoval(state: State, categoryId: number, since: number): State {
  return categoryReplyIsStale(state, categoryId, since) ? state : removeCategory(state, categoryId);
}

/**
 * A category was deleted (`sidebar.category.removed`): it leaves, and any row still pointing at
 * it goes back to Channels (the server sends those rows first, so usually none do).
 */
export function removeCategory(state: State, categoryId: number): State {
  const categories = state.sidebar.categories.filter((category) => category.id !== categoryId);
  const rows = { ...state.sidebar.rows };

  for (const row of Object.values(state.sidebar.rows)) {
    if (row.membership.roomCategoryId === categoryId) {
      rows[row.room.id] = { ...row, membership: { ...row.membership, roomCategoryId: null } };
    }
  }

  return { ...state, sidebar: { ...state.sidebar, categories, rows } };
}

/**
 * Lands an organising reply's rows the sidebar already has, taking only what organising changes:
 * the category, the favourite position and the involvement (the room header's copy follows). The
 * reply may be older than a sync event that has since brought newer read state or counts, which
 * stay. The fields it takes are the ones the viewer's own change set, so the reply owns them,
 * unless a sync resync landed after the request began (`since`, its ticket): then the whole reply
 * is stale, and the resync (or the events after it) has the viewer's change.
 */
export function mergeOrganization(
  state: State,
  replies: readonly SidebarRow[],
  since: number,
): State {
  if (isStale(state, since)) {
    return state;
  }

  const rows = { ...state.sidebar.rows };
  const merged: Membership[] = [];

  for (const reply of replies) {
    const row = rows[reply.room.id];

    if (row !== undefined) {
      const { favoritePosition, roomCategoryId, involvement } = reply.membership;
      const membership = { ...row.membership, favoritePosition, roomCategoryId, involvement };

      rows[reply.room.id] = { ...row, membership };
      merged.push(membership);
    }
  }

  let next: State = { ...state, sidebar: { ...state.sidebar, rows } };

  for (const membership of merged) {
    next = setDetailMembership(next, membership);
  }

  return next;
}

/** The room header's copy of the viewer's membership follows the sidebar's. */
export function setDetailMembership(state: State, membership: Membership): State {
  const room = state.rooms[membership.roomId];

  if (room?.detail === null || room?.detail === undefined) {
    return state;
  }

  return {
    ...state,
    rooms: {
      ...state.rooms,
      [membership.roomId]: { ...room, detail: { ...room.detail, membership } },
    },
  };
}

/**
 * The viewer's membership changed (an involvement reply): the sidebar row, when the room has
 * one, and the room header take it. The reply owns the involvement it set; the rest of the
 * membership (read state above all) is taken only if the sync path hasn't changed the row since
 * the request began (`since`, its ticket), as a newer row's copy is newer than the reply's. Once
 * a sync resync has landed after the request began, the whole reply is stale.
 */
export function setMembership(state: State, reply: Membership, since: number): State {
  if (isStale(state, since)) {
    return state;
  }

  const row = state.sidebar.rows[reply.roomId];
  const current = row?.membership ?? state.rooms[reply.roomId]?.detail?.membership;

  const membership =
    current !== undefined && touchedSince(state, reply.roomId, since)
      ? { ...current, involvement: reply.involvement }
      : reply;

  const next =
    row === undefined
      ? state
      : {
          ...state,
          sidebar: {
            ...state.sidebar,
            rows: { ...state.sidebar.rows, [membership.roomId]: { ...row, membership } },
          },
        };

  return setDetailMembership(next, membership);
}

/** The shown favourites in order, as `view` draws them (hidden `invisible` rooms excluded). */
export function favoriteRows(view: SidebarState): readonly SidebarRow[] {
  return Object.values(view.rows)
    .filter(
      (row) =>
        row.membership.favoritePosition !== null && row.membership.involvement !== "invisible",
    )
    .sort(byFavoritePosition);
}

/**
 * The membership fields that put `roomId` in `slot`, as the server will leave them. A favourite
 * move renumbers every favourite 0, 1, … (`Membership#move_favorite_to`), so it touches them all.
 */
export function placementPatches(
  view: SidebarState,
  roomId: number,
  slot: RoomSlot,
): SidebarOverlay["memberships"] {
  switch (slot.kind) {
    case "favorite": {
      const others = favoriteRows(view)
        .map((row) => row.room.id)
        .filter((id) => id !== roomId);

      const index = Math.min(Math.max(slot.index, 0), others.length);
      const order = [...others.slice(0, index), roomId, ...others.slice(index)];

      return Object.fromEntries(order.map((id, position) => [id, { favoritePosition: position }]));
    }

    case "category":
      return patchFor(roomId, { favoritePosition: null, roomCategoryId: slot.categoryId });
    case "home":
      return patchFor(roomId, { favoritePosition: null, roomCategoryId: null });
    case "unfavorite":
      return patchFor(roomId, { favoritePosition: null });
  }
}

/** A single room's patch, as the overlay keys it. */
function patchFor(roomId: number, patch: MembershipPatch): SidebarOverlay["memberships"] {
  return Object.fromEntries([[roomId, patch]]);
}

/** Whether `row` already sits in `slot` (a drop there changes nothing). */
export function isInSlot(view: SidebarState, row: SidebarRow, slot: RoomSlot): boolean {
  const { favoritePosition, roomCategoryId } = row.membership;

  switch (slot.kind) {
    case "favorite":
      return (
        favoritePosition !== null &&
        favoriteRows(view).findIndex((favorite) => favorite.room.id === row.room.id) === slot.index
      );
    case "category":
      return favoritePosition === null && roomCategoryId === slot.categoryId;
    case "home":
      return favoritePosition === null && (roomCategoryId === null || !canCategorize(row));
    case "unfavorite":
      return favoritePosition === null;
  }
}
