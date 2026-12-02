import { useNavigate } from "@tanstack/react-router";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { RoomMuteDuration } from "../../gen/RoomMuteDuration.ts";
import type { WorkspaceCategory } from "../../gen/WorkspaceCategory.ts";
import type { Placement } from "../../lib/anchor.ts";
import { readDurationMs } from "../../motion/durations.ts";
import type { RoomCategory, SidebarRow } from "../../store/model.ts";
import {
  type InheritedCategoryMute,
  inheritedCategoryMute,
  roomDirectlyMuted,
  roomMuteContextFor,
  roomNotificationLevel,
} from "../../store/notification-preferences.ts";
import {
  canCategorize,
  defaultInvolvement,
  favoriteRows,
  organizedSidebar,
} from "../../store/organize.ts";
import type { State } from "../../store/state.ts";
import { useStore } from "../../store/store.ts";
import { sharedLayout } from "../../store/workspace-layout.ts";
import { settings as settingsActions } from "../../sync/settings.ts";
import type { IconName } from "../../ui/icons/icon.tsx";
import {
  Menu,
  MenuGroup,
  MenuItem,
  MenuRadioItem,
  MenuSeparator,
  type MenuTriggerProps,
  SubMenu,
} from "../../ui/menu.tsx";
import { useCloseDirect } from "../directs/direct-commands.ts";
import { directFacts } from "../directs/direct-facts.ts";
import { isNoteToSelf } from "../directs/note-to-self.ts";
import { ROOM_KIND_ICON } from "../room/room-icon.ts";
import { leaveNoun } from "../rooms/room-forms.ts";
import { settingsOverState } from "../rooms/room-settings-host.tsx";
import { toastFailure } from "../settings/settings-parts.tsx";
import { type Destination, useDestination } from "../shell/view-store.ts";
import {
  markRead,
  moveRoom,
  moveSharedRoom,
  setCategoryMute,
  setInvolvement,
  toggleFavorite,
} from "./organize-commands.ts";
import { favoriteSlotMapper, involvementChoice, involvementChoices } from "./organize-model.ts";
import { HOME_TITLES, type HomeSectionKind, homeSection, rowUnread } from "./sections.ts";

/** A row's open menu: where it hangs (a viewport box) and how it was opened. */
export interface RoomMenuRequest {
  /** Bumps per request, so a closing menu can't clear the one that replaced it. */
  readonly id: number;
  readonly roomId: number;
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
  readonly placement: Placement;
  /** Opened from the keyboard: the menu lands on its first item. */
  readonly keyboard: boolean;
}

interface NotificationItemsProps {
  readonly row: Pick<SidebarRow, "room" | "displayName">;
  readonly level: SidebarRow["membership"]["involvement"];
}

/** The notification levels as radio items, the current one checked. */
export function NotificationItems({ row, level }: NotificationItemsProps) {
  const preferences = useStore((state) => state.sidebar.notificationPreferences);
  const effective = roomNotificationLevel(preferences, row.room.id, level);
  const inherited = preferences?.roomNotificationLevels[String(row.room.id)] === null;
  const [busy, setBusy] = useState(false);

  return (
    <>
      <MenuGroup label="Notify me about">
        <MenuRadioItem
          icon="settings"
          checked={inherited}
          description={`Account default: ${involvementChoice(preferences?.defaultNotificationLevel ?? "everything").label}`}
          onSelect={() => {
            if (busy) return;
            setBusy(true);
            void settingsActions
              .updateNotifications({ roomNotification: { roomId: row.room.id, level: null } })
              .catch((error: Error) => toastFailure("Couldn't change notifications", error))
              .finally(() => setBusy(false));
          }}
        >
          Use account default
        </MenuRadioItem>
        {involvementChoices(row).map((choice) => (
          <MenuRadioItem
            key={choice.level}
            icon={choice.icon}
            description={choice.description}
            checked={!inherited && choice.level === effective}
            onSelect={() => {
              if (inherited || choice.level !== effective) {
                setInvolvement(row.room.id, row.displayName, choice.level, effective);
              }
            }}
          >
            {choice.label}
          </MenuRadioItem>
        ))}
      </MenuGroup>
      <MenuSeparator />
      <RoomMuteItems roomId={row.room.id} />
    </>
  );
}

export const MUTE_DURATIONS = [
  { duration: "minutes15", label: "15 minutes" },
  { duration: "hour1", label: "1 hour" },
  { duration: "hours8", label: "8 hours" },
  { duration: "hours24", label: "24 hours" },
  { duration: "forever", label: "Until I turn it back on" },
] as const satisfies readonly { readonly duration: RoomMuteDuration; readonly label: string }[];

function categoryNameOf(
  sidebar: State["sidebar"],
  inherited: InheritedCategoryMute | null,
): string | null {
  if (inherited === null) {
    return null;
  }

  if (inherited.kind === "room") {
    const overlaid = sidebar.overlay.categories[inherited.categoryId];

    if (overlaid !== undefined) {
      return overlaid?.name ?? null;
    }

    return (
      sidebar.categories.find((category) => category.id === inherited.categoryId)?.name ?? null
    );
  }

  return (
    sharedLayout(sidebar).categories.find((category) => category.id === inherited.categoryId)
      ?.name ?? null
  );
}

function useRoomMuteInfo(roomId: number, fallbackRow?: SidebarRow) {
  const sidebar = useStore((state) => state.sidebar);
  const preferences = sidebar.notificationPreferences;
  const now = sidebar.notificationClock ?? 0;
  const rawRow = sidebar.rows[roomId];
  const patch = sidebar.overlay.memberships[roomId];
  const rawInvolvement = patch?.involvement ?? rawRow?.membership.involvement;

  const effectiveInvolvement =
    rawInvolvement === undefined
      ? undefined
      : roomNotificationLevel(preferences, roomId, rawInvolvement);

  const fallbackInvolvement =
    fallbackRow === undefined
      ? undefined
      : roomNotificationLevel(preferences, roomId, fallbackRow.membership.involvement);

  const contextRow = rawRow ?? fallbackRow;
  const context = contextRow === undefined ? undefined : roomMuteContextFor(sidebar, contextRow);
  const directMute = roomDirectlyMuted(preferences, roomId, now);
  const inherited = inheritedCategoryMute(preferences, context, now);
  const inheritedName = categoryNameOf(sidebar, inherited) ?? "category";

  return {
    directMute,
    inherited,
    inheritedName,
    rawInvolvement,
    effectiveInvolvement,
    fallbackInvolvement,
  };
}

export function RoomMuteItems({ roomId }: { readonly roomId: number }) {
  const { directMute, inherited, inheritedName } = useRoomMuteInfo(roomId);
  const [busy, setBusy] = useState(false);

  const save = (duration: RoomMuteDuration) => {
    setBusy(true);
    void settingsActions
      .updateNotifications({ roomMute: { roomId, duration } })
      .catch((error: Error) => toastFailure("Couldn't change room mute", error))
      .finally(() => setBusy(false));
  };

  const unmuteCategory = () => {
    if (inherited === null || busy) {
      return;
    }

    setBusy(true);
    void setCategoryMute(inherited.kind, inherited.categoryId, inheritedName, "off").finally(() =>
      setBusy(false),
    );
  };

  return (
    <>
      {directMute ? (
        <MenuItem icon="bell" disabled={busy} onSelect={() => save("off")}>
          Unmute room
        </MenuItem>
      ) : null}
      {inherited === null ? null : (
        <MenuItem icon="bell" detail="Muted by category" disabled={busy} onSelect={unmuteCategory}>
          Unmute {inheritedName}
        </MenuItem>
      )}
      <SubMenu label={directMute ? "Change mute duration" : "Mute for"} icon="bell-off">
        {MUTE_DURATIONS.map(({ duration, label }) => (
          <MenuItem key={duration} disabled={busy} onSelect={() => save(duration)}>
            {label}
          </MenuItem>
        ))}
      </SubMenu>
    </>
  );
}

/** The favourites the sidebar shows, in order (one being hidden has left). */
function shownFavorites(state: State): readonly SidebarRow[] {
  return favoriteRows(organizedSidebar(state.sidebar));
}

/** The favourites visible in the current destination (all on Home, direct only on DMs). */
function visibleFavorites(state: State, destination: Destination): readonly SidebarRow[] {
  const all = shownFavorites(state);

  return destination === "dms" ? all.filter((row) => row.room.kind === "direct") : all;
}

/** Target index in the full favourites order for moving `roomId` up or down one visible row. */
function favoriteMoveIndex(
  state: State,
  roomId: number,
  destination: Destination,
  delta: -1 | 1,
): number | null {
  const all = shownFavorites(state);
  const visible = destination === "dms" ? all.filter((row) => row.room.kind === "direct") : all;
  const index = visible.findIndex((row) => row.room.id === roomId);
  const next = index + delta;

  if (index === -1 || next < 0 || next >= visible.length) {
    return null;
  }

  const others = visible.filter((row) => row.room.id !== roomId);

  return favoriteSlotMapper(all, others, roomId)(next);
}

/** Where a room sits among the visible favourites, and its full-order Move up/down targets. */
interface FavoritePlace {
  /** -1 when the room isn't a favourite. */
  readonly index: number;
  readonly count: number;
  readonly upIndex: number | null;
  readonly downIndex: number | null;
}

function useFavoritePlace(roomId: number, destination: Destination): FavoritePlace {
  const index = useStore((state) =>
    visibleFavorites(state, destination).findIndex((row) => row.room.id === roomId),
  );

  const count = useStore((state) => visibleFavorites(state, destination).length);

  const upIndex = useStore((state) => favoriteMoveIndex(state, roomId, destination, -1));

  const downIndex = useStore((state) => favoriteMoveIndex(state, roomId, destination, 1));

  return { index, count, upIndex, downIndex };
}

/** The workspace's shared layout as a room's menu offers it. */
export interface SharedMenu {
  /** Administrators move the room for everyone. */
  readonly admin: boolean;
  /** The shared categories, in order. */
  readonly categories: readonly WorkspaceCategory[];
  /** The room's shared category (`null`: none). */
  readonly home: number | null;
  /** The room ids shown with it in its shared section, in order; `null` while it shows elsewhere. */
  readonly siblings: readonly number[] | null;
}

const NO_SHARED: SharedMenu = { admin: false, categories: [], home: null, siblings: null };

/** The home section a room shows in when uncategorized, with its icon. */
const UNGROUPED = {
  channels: { label: HOME_TITLES.channels, icon: "hash" },
  boards: { label: HOME_TITLES.boards, icon: ROOM_KIND_ICON.board },
  voice: { label: HOME_TITLES.voice, icon: "volume" },
  direct: { label: HOME_TITLES.direct, icon: ROOM_KIND_ICON.direct },
} as const satisfies Record<HomeSectionKind, { label: string; icon: IconName }>;

interface SharedItemsProps {
  readonly row: SidebarRow;
  readonly shared: SharedMenu;
}

/**
 * An administrator's "Move for everyone": the room's shared category, and its place among its
 * neighbours there (touch has no drag, so the menu does the moving).
 */
function SharedItems({ row, shared }: SharedItemsProps) {
  const { categories, home, siblings } = shared;
  const index = siblings?.indexOf(row.room.id) ?? -1;
  const uncategorized = UNGROUPED[homeSection(row)];

  return (
    <SubMenu label="Move for everyone" icon="users">
      <MenuGroup label="Shared category">
        {categories.map((category) => (
          <MenuRadioItem
            key={category.id}
            icon="folder"
            checked={home === category.id}
            onSelect={() => {
              if (home !== category.id) {
                void moveSharedRoom(row, category.id, null, false);
              }
            }}
          >
            {category.name}
          </MenuRadioItem>
        ))}
        <MenuRadioItem
          icon={uncategorized.icon}
          checked={home === null}
          onSelect={() => {
            if (home !== null) {
              void moveSharedRoom(row, null, null, false);
            }
          }}
        >
          {uncategorized.label}
        </MenuRadioItem>
      </MenuGroup>
      {siblings !== null && index !== -1 && siblings.length > 1 ? (
        <>
          <MenuSeparator />
          <MenuItem
            disabled={index === 0}
            onSelect={() => void moveSharedRoom(row, home, siblings[index - 1] ?? null, false)}
          >
            Move up
          </MenuItem>
          <MenuItem
            disabled={index === siblings.length - 1}
            onSelect={() => void moveSharedRoom(row, home, siblings[index + 2] ?? null, false)}
          >
            Move down
          </MenuItem>
        </>
      ) : null}
    </SubMenu>
  );
}

interface RoomMenuItemsProps {
  readonly row: SidebarRow;
  readonly categories: readonly RoomCategory[];
  /** The shared layout (none by default): its category for the room, and for administrators the moves. */
  readonly shared?: SharedMenu;
  /** "Move to → New category…": opens the name field, the room to move in once it exists. */
  readonly onNewCategory: (row: SidebarRow) => void;
  /**
   * "Leave group" or "Leave channel": opens the confirmation, which the sidebar keeps open after
   * the menu goes.
   */
  readonly onLeaveRoom?: (row: SidebarRow) => void;
}

/**
 * A conversation's menu: favourite (and, for a favourite, move up or down among them), move to a
 * category (any conversation; leaving yours puts it back in its shared category or home section), for
 * an administrator its place in the shared layout, notification level, mute, mark as read when
 * there is something unread, the room's settings and leaving it (not a direct message's
 * settings: its header has rename and add people; a DM closes instead, and a group DM can be left).
 */
export function RoomMenuItems({
  row,
  categories,
  shared = NO_SHARED,
  onNewCategory,
  onLeaveRoom,
}: RoomMenuItemsProps) {
  const navigate = useNavigate();
  const closeDirect = useCloseDirect();
  const destination = useDestination();

  const {
    directMute,
    inherited,
    inheritedName,
    rawInvolvement,
    effectiveInvolvement,
    fallbackInvolvement,
  } = useRoomMuteInfo(row.room.id, row);

  const { favoritePosition, roomCategoryId, involvement } = row.membership;
  const resolvedInvolvement = effectiveInvolvement ?? fallbackInvolvement ?? involvement;

  const individuallyMuted =
    directMute ||
    effectiveInvolvement === "muted" ||
    (inherited === null && fallbackInvolvement === "muted");

  const starred = favoritePosition !== null;
  const favorite = useFavoritePlace(row.room.id, destination);
  const { kind } = row.room;
  // Nothing in your note-to-self notifies you, so it has no levels to choose.
  const self = isNoteToSelf(row);

  const sharedHome =
    kind === "direct"
      ? null
      : (shared.categories.find((category) => category.id === shared.home) ?? null);

  const uncategorized = UNGROUPED[homeSection(row)];

  const saveRoomMute = (duration: RoomMuteDuration) => {
    void settingsActions
      .updateNotifications({ roomMute: { roomId: row.room.id, duration } })
      .catch((error: Error) =>
        toastFailure(duration === "off" ? "Couldn't unmute room" : "Couldn't mute room", error),
      );
  };

  const openSettings = () => {
    // Closing settings steps back to whatever page this menu was opened on.
    void navigate({
      to: "/r/$roomId/settings",
      params: { roomId: row.room.id },
      state: settingsOverState(row.room.id),
    });
  };

  return (
    <>
      <MenuItem icon={starred ? "star-off" : "star"} onSelect={() => toggleFavorite(row)}>
        {starred ? "Remove from Favourites" : "Add to Favourites"}
      </MenuItem>
      {starred && favorite.index !== -1 && favorite.count > 1 ? (
        // Reordering without a drag (touch has none): the same move a drop makes.
        <>
          <MenuItem
            disabled={favorite.upIndex === null}
            onSelect={() => {
              if (favorite.upIndex !== null) {
                moveRoom(row, { kind: "favorite", index: favorite.upIndex });
              }
            }}
          >
            Move up
          </MenuItem>
          <MenuItem
            disabled={favorite.downIndex === null}
            onSelect={() => {
              if (favorite.downIndex !== null) {
                moveRoom(row, { kind: "favorite", index: favorite.downIndex });
              }
            }}
          >
            Move down
          </MenuItem>
        </>
      ) : null}
      {canCategorize(row) ? (
        <SubMenu label="Move to" icon="folder-input">
          <MenuRadioItem
            icon="star"
            checked={starred}
            onSelect={() => {
              if (!starred) {
                toggleFavorite(row);
              }
            }}
          >
            Favourites
          </MenuRadioItem>
          {categories.map((category) => (
            <MenuRadioItem
              key={category.id}
              icon="folder"
              checked={!starred && roomCategoryId === category.id}
              onSelect={() => moveRoom(row, { kind: "category", categoryId: category.id })}
            >
              {category.name}
            </MenuRadioItem>
          ))}
          <MenuRadioItem
            icon={sharedHome === null ? uncategorized.icon : "users"}
            {...(sharedHome === null ? {} : { description: "Shared category" })}
            checked={!starred && roomCategoryId === null}
            onSelect={() => moveRoom(row, { kind: "home" })}
          >
            {sharedHome?.name ?? uncategorized.label}
          </MenuRadioItem>
          <MenuSeparator />
          <MenuItem icon="folder-plus" onSelect={() => onNewCategory(row)}>
            New category…
          </MenuItem>
        </SubMenu>
      ) : null}
      {shared.admin && kind !== "direct" ? <SharedItems row={row} shared={shared} /> : null}
      {self ? null : (
        <SubMenu label="Notifications" icon={involvementChoice(resolvedInvolvement).icon}>
          <NotificationItems row={row} level={rawInvolvement ?? involvement} />
        </SubMenu>
      )}
      {self ? null : individuallyMuted ? (
        <MenuItem
          icon="bell"
          onSelect={() => {
            if (directMute) {
              saveRoomMute("off");
            } else {
              setInvolvement(
                row.room.id,
                row.sidebarDisplayName,
                defaultInvolvement(row),
                involvement,
              );
            }
          }}
        >
          Unmute
        </MenuItem>
      ) : (
        <SubMenu label="Mute" icon="bell-off">
          {MUTE_DURATIONS.map(({ duration, label }) => (
            <MenuItem key={duration} onSelect={() => saveRoomMute(duration)}>
              {label}
            </MenuItem>
          ))}
        </SubMenu>
      )}
      {self || inherited === null ? null : (
        <MenuItem
          icon="bell"
          detail="Muted by category"
          onSelect={() =>
            void setCategoryMute(inherited.kind, inherited.categoryId, inheritedName, "off")
          }
        >
          Unmute {inheritedName}
        </MenuItem>
      )}
      {rowUnread(row) ? (
        <>
          <MenuSeparator />
          <MenuItem icon="check-check" onSelect={() => markRead(row)}>
            Mark as read
          </MenuItem>
        </>
      ) : null}
      {kind === "direct" && !self ? (
        <>
          <MenuSeparator />
          <MenuItem icon="x" onSelect={() => closeDirect(row.room.id, row.sidebarDisplayName)}>
            Close conversation
          </MenuItem>
          {directFacts(row)?.groupCapable === true && onLeaveRoom !== undefined ? (
            <MenuItem icon="log-out" tone="danger" onSelect={() => onLeaveRoom(row)}>
              Leave group
            </MenuItem>
          ) : null}
        </>
      ) : null}
      {kind === "direct" ? null : (
        <>
          <MenuSeparator />
          <MenuItem icon="settings" onSelect={openSettings}>
            {kind === "open" || kind === "closed" ? "Channel settings" : "Settings"}
          </MenuItem>
          {onLeaveRoom === undefined ? null : (
            <MenuItem icon="log-out" tone="danger" onSelect={() => onLeaveRoom(row)}>
              Leave {leaveNoun(kind)}
            </MenuItem>
          )}
        </>
      )}
    </>
  );
}

/**
 * Focuses a room's row: its main entry when it shows twice, any entry otherwise, and the
 * sidebar's list when the row is out of sight (moved into a folded category).
 */
function focusRoomRow(roomId: number): void {
  const row =
    document.querySelector<HTMLElement>(`[data-flip="room-${roomId}"] .sidebar-row`) ??
    document.querySelector<HTMLElement>(`[data-room-id="${roomId}"] .sidebar-row`);

  if (row !== null) {
    row.focus({ preventScroll: true });

    return;
  }

  const list = document.querySelector<HTMLElement>(".sidebar-scroll");

  list?.focus({ preventScroll: true });
}

interface AnchorProps {
  readonly trigger: MenuTriggerProps;
  readonly request: RoomMenuRequest;
  readonly onClosed: () => void;
}

/**
 * An invisible trigger where the menu should hang (the pointer, the row's "⋯" button or the row
 * itself). The design-system Menu opens from a trigger; this one clicks itself on mount, and
 * reports when the menu has finished closing.
 */
function Anchor({ trigger, request, onClosed }: AnchorProps) {
  const clicked = useRef(false);
  const seenOpen = useRef(false);
  const onClosedRef = useRef(onClosed);
  const expanded = trigger["aria-expanded"];
  const { ref, ...rest } = trigger;

  useLayoutEffect(() => {
    onClosedRef.current = onClosed;
  });

  // Opens once, at mount (the guard keeps a later render from clicking again).
  useLayoutEffect(() => {
    if (!clicked.current) {
      clicked.current = true;
      // A key-opened menu lands on its first item (`detail` 0); a pointer-opened one doesn't.
      ref.current?.dispatchEvent(
        new MouseEvent("click", {
          bubbles: true,
          cancelable: true,
          detail: request.keyboard ? 0 : 1,
        }),
      );
    }
  }, [ref, request.keyboard]);

  useEffect(() => {
    if (expanded) {
      seenOpen.current = true;

      return;
    }

    if (!seenOpen.current) {
      return;
    }

    // The menu hands focus back to this invisible anchor, which is about to go: put it on the
    // room's row instead, found again now in case the action moved it to another section.
    if (document.activeElement === ref.current) {
      focusRoomRow(request.roomId);
    }

    const timer = window.setTimeout(
      () => onClosedRef.current(),
      readDurationMs("--duration-small-exit"),
    );

    return () => window.clearTimeout(timer);
  }, [expanded, ref, request.roomId]);

  return (
    <button
      {...rest}
      ref={ref}
      type="button"
      tabIndex={-1}
      aria-hidden="true"
      className="sidebar-menu-anchor"
      style={{ left: request.x, top: request.y, width: request.width, height: request.height }}
    />
  );
}

interface RoomContextMenuProps extends Omit<RoomMenuItemsProps, "row"> {
  readonly request: RoomMenuRequest;
  readonly row: SidebarRow;
  readonly onClosed: (id: number) => void;
}

/** A row's menu, opened by a right click, a long press, its "⋯" button or Shift+F10. */
export function RoomContextMenu({
  request,
  row,
  categories,
  shared,
  onNewCategory,
  onLeaveRoom,
  onClosed,
}: RoomContextMenuProps) {
  return (
    <Menu
      label={`${row.sidebarDisplayName} options`}
      placement={request.placement}
      trigger={(trigger) => (
        <Anchor trigger={trigger} request={request} onClosed={() => onClosed(request.id)} />
      )}
    >
      <RoomMenuItems
        row={row}
        categories={categories}
        {...(shared === undefined ? {} : { shared })}
        onNewCategory={onNewCategory}
        {...(onLeaveRoom === undefined ? {} : { onLeaveRoom })}
      />
    </Menu>
  );
}
