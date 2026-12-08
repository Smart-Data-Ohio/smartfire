import { useParams } from "@tanstack/react-router";
import {
  type KeyboardEvent,
  type MouseEvent,
  type PointerEvent,
  type ReactNode,
  type RefObject,
  Suspense,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import type { PresenceSetting } from "../../gen/PresenceSetting.ts";
import type { WorkspaceCategory } from "../../gen/WorkspaceCategory.ts";
import { setThemeOverride, useAppearance } from "../../lib/appearance.ts";
import { useLongPress } from "../../lib/menu-long-press.ts";
import { shortcutKeys } from "../../lib/shortcuts.ts";
import { useReducedMotion } from "../../motion/reduced-motion.ts";
import { lazyForUpdate as lazy } from "../../service-worker/lazy.ts";
import type { Presence, RoomCategory, SidebarRow as Row, UserPresence } from "../../store/model.ts";
import { roomCategoryMuted, workspaceCategoryMuted } from "../../store/notification-preferences.ts";
import { favoriteRows, organizedSidebar } from "../../store/organize.ts";
import type { State } from "../../store/state.ts";
import { useStore } from "../../store/store.ts";
import { groupRooms, sharedCategories, sharedLayout } from "../../store/workspace-layout.ts";
import { saveAccountTheme } from "../../sync/settings.ts";
import { Badge } from "../../ui/badge.tsx";
import { Button } from "../../ui/button.tsx";
import { IconButton } from "../../ui/icon-button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { ariaKeyShortcuts, Kbd } from "../../ui/kbd.tsx";
import { Menu, MenuGroup, MenuItem, MenuSeparator, SubMenu } from "../../ui/menu.tsx";
import { Skeleton, SkeletonReveal } from "../../ui/skeleton.tsx";
import { toast } from "../../ui/toast-store.ts";
import { useAnnouncer } from "../destinations/live-region.tsx";
import {
  type MenuSource,
  PointMenu,
  type PointMenuRequest,
  requestMenu,
} from "../destinations/point-menu.tsx";
import { SidebarDestinations } from "../destinations/sidebar-destinations.tsx";
import { offersNoteToSelf } from "../directs/note-to-self.ts";
import { HuddleDock } from "../huddle/huddle-dock.tsx";
import { UNKNOWN_NAME } from "../people/people.ts";
import { UserAvatar } from "../people/user-avatar.tsx";
import { openNewRoom } from "../rooms/new-room-store.ts";
import { SidebarSearchButton } from "../search/sidebar-search-button.tsx";
import { UserMenu } from "../shell/user-menu.tsx";
import { useDestination } from "../shell/view-store.ts";
import { openOverlay } from "../switcher/overlay-store.ts";
import { SidebarWelcome, useShowWelcome } from "../welcome/sidebar-welcome.tsx";
import { CategoryNameField } from "./category-name-field.tsx";
import { DeleteCategoryDialog, type DeleteDestination } from "./delete-category-dialog.tsx";
import { headingTrigger, movedRowFocus } from "./focus-targets.ts";
import * as commands from "./organize-commands.ts";
import {
  acceptsRoom,
  type DragItem,
  type DropContext,
  type DropTarget,
  dragSections,
  reorderedIds,
  sameTarget,
  targetForSection,
} from "./organize-model.ts";
import {
  MUTE_DURATIONS,
  RoomContextMenu,
  type RoomMenuRequest,
  type SharedMenu,
} from "./room-menu.tsx";
import {
  HOME_TITLES,
  homeSection,
  notificationLabel,
  peekingRows,
  type SidebarSection,
  sectionStatus,
  sectionsForDestination,
  sectionUnread,
  sidebarSections,
} from "./sections.ts";
import {
  type DropEdge,
  NoteToSelfOffer,
  type RowActions,
  RowActionsContext,
  RowGlyph,
  SidebarRow,
} from "./sidebar-row.tsx";
import { useBannerFold } from "./use-banner-fold.ts";
import { useFlip } from "./use-flip.ts";
import { type DragState, useSidebarDrag } from "./use-sidebar-drag.ts";
import "./sidebar.css";

const LeaveRoomDialog = lazy(() => import("../rooms/leave-room-dialog.tsx"));

/** The room whose "Leave …" confirmation shows (kept while it plays its exit). */
interface Leaving {
  readonly row: Row;
  readonly open: boolean;
}

const COLLAPSED_KEY = "smartfire.sidebar.collapsed";

function readCollapsed(): ReadonlySet<string> {
  try {
    const saved = localStorage.getItem(COLLAPSED_KEY);

    return new Set(saved === null ? [] : saved.split(","));
  } catch {
    return new Set();
  }
}

function writeCollapsed(keys: ReadonlySet<string>): void {
  try {
    localStorage.setItem(COLLAPSED_KEY, [...keys].join(","));
  } catch {
    // Unavailable storage only means the choice lasts for this page.
  }
}

/** What a section shows while something is dragged over the sidebar. */
interface SectionDrop {
  /** The room being dragged, if a room is. */
  readonly roomId: number | null;
  /** A room would land in this section as a whole (a category, Channels, an empty list). */
  readonly active: boolean;
  /** The dragged room can't go here. */
  readonly disabled: boolean;
  /** The row the Favourites drop line sits against, and on which side. */
  readonly line: { readonly roomId: number; readonly edge: DropEdge } | null;
  /** This section is the category being dragged. */
  readonly dragging: boolean;
  /** The line a category drop would land on: before or after this section. */
  readonly edge: DropEdge | null;
}

const NO_DROP: SectionDrop = {
  roomId: null,
  active: false,
  disabled: false,
  line: null,
  dragging: false,
  edge: null,
};

/** The categories a category drag can reorder among: the viewer's own, or the shared ones. */
interface DragCategories {
  readonly categories: readonly RoomCategory[];
  readonly sharedCategories: readonly WorkspaceCategory[];
}

/** The drop line in a list: against the row `beforeRoomId` names, or after the last of `others`. */
function lineIn(others: readonly Row[], beforeRoomId: number | null): SectionDrop["line"] {
  if (beforeRoomId !== null) {
    return { roomId: beforeRoomId, edge: "before" };
  }

  const last = others.at(-1);

  return last === undefined ? null : { roomId: last.room.id, edge: "after" };
}

/** How `section` looks under the current drag. */
function sectionDrop(
  drag: DragState | null,
  section: SidebarSection,
  held: DragCategories,
  context: DropContext,
): SectionDrop {
  if (drag === null) {
    return NO_DROP;
  }

  const { item, target } = drag;

  if (item.kind !== "room") {
    const own = item.kind === "category" ? section.category : section.sharedCategory;
    const list = item.kind === "category" ? held.categories : held.sharedCategories;
    const others = list.filter((category) => category.id !== item.category.id);
    const dragging = own?.id === item.category.id;

    if (target?.kind !== item.kind || own === null || dragging) {
      return { ...NO_DROP, dragging };
    }

    const before = others[target.index];
    const after = target.index === others.length ? others.at(-1) : undefined;
    const edge = before?.id === own.id ? "before" : after?.id === own.id ? "after" : null;

    return { ...NO_DROP, edge };
  }

  const roomId = item.row.room.id;
  const disabled = !acceptsRoom(section, item.row, context);
  const others = section.rows.filter((row) => row.room.id !== roomId);

  if (target === null || (target.kind !== "room" && target.kind !== "shared")) {
    return { ...NO_DROP, roomId, disabled };
  }

  if (section.kind === "favorites") {
    if (target.kind !== "room" || target.slot.kind !== "favorite") {
      return { ...NO_DROP, roomId, disabled };
    }

    const fullOthers = (context.favorites ?? section.rows).filter(
      (candidate) => candidate.room.id !== roomId,
    );

    const visibleIds = new Set(others.map((candidate) => candidate.room.id));
    const before = fullOthers.slice(target.slot.index).find((row) => visibleIds.has(row.room.id));
    const line = lineIn(others, before?.room.id ?? null);

    return { ...NO_DROP, roomId, disabled, active: others.length === 0, line };
  }

  const here = targetForSection(section, item.row, 0, context);

  if (target.kind === "shared") {
    // An administrator's drop in the shared layout lands between rooms, as among favourites.
    if (here?.kind !== "shared" || here.categoryId !== target.categoryId) {
      return { ...NO_DROP, roomId, disabled };
    }

    const line = lineIn(others, target.beforeRoomId);

    return { ...NO_DROP, roomId, disabled, active: others.length === 0, line };
  }

  return { ...NO_DROP, roomId, disabled, active: here !== null && sameTarget(target, here) };
}

interface SectionProps {
  readonly section: SidebarSection;
  readonly open: boolean;
  readonly muted?: boolean;
  readonly selectedRoomId: number | null;
  readonly onToggle: () => void;
  /** Buttons at the heading's end (Direct messages' "+", a category's menu). */
  readonly action?: ReactNode;
  /** In place of the title (and its buttons): the rename field. */
  readonly heading?: ReactNode;
  /** What an empty open section says, or offers. */
  readonly empty: ReactNode;
  readonly drop: SectionDrop;
  /** Dragging the heading reorders a category. */
  readonly onHeadingPointerDown?: ((event: PointerEvent<HTMLElement>) => void) | undefined;
  /** Right-click, long-press or Shift+F10 on the heading opens its context menu. */
  readonly onHeadingMenu?: ((source: MenuSource) => void) | undefined;
  /** Direct rows show their newest message (the DMs tab). */
  readonly preview?: boolean;
  /** Before the rows: your note-to-self, offered before it exists. */
  readonly lead?: ReactNode;
}

/**
 * A collapsible group (the transitions.dev accordion). Collapsed, it still lists its unread rows
 * and the open conversation, as Slack does, so nothing new hides behind a chevron; its heading
 * brightens with the nub when anything inside is unread, and totals the notifications in red.
 */
function Section({
  section,
  open,
  muted = false,
  selectedRoomId,
  onToggle,
  action,
  heading,
  empty,
  drop,
  onHeadingPointerDown,
  onHeadingMenu,
  preview = false,
  lead = null,
}: SectionProps) {
  const id = useId();
  const longPress = useLongPress((x, y) => onHeadingMenu?.({ x, y }));

  const peeking = open ? [] : peekingRows(section.rows, selectedRoomId);

  const folded = open ? { unread: false, count: 0 } : sectionUnread(section.rows);
  // A folded category says what it hides when its trigger takes focus. The status is `hidden` so
  // reading the page doesn't say it twice beside the badge; a description still reads it.

  const statusParts = [sectionStatus(folded), muted ? "Muted" : null].filter(
    (part): part is string => part !== null,
  );

  const status = statusParts.length === 0 ? null : statusParts.join(", ");

  const edgeFor = (row: Row) => (drop.line?.roomId === row.room.id ? drop.line.edge : undefined);

  const onContextMenu = (event: MouseEvent<HTMLButtonElement>) => {
    if (onHeadingMenu === undefined) {
      return;
    }

    event.preventDefault();

    if (!longPress.claim()) {
      onHeadingMenu(event);
    }
  };

  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (
      onHeadingMenu !== undefined &&
      (event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey))
    ) {
      event.preventDefault();
      onHeadingMenu(event);
    }
  };

  return (
    <div
      className="sidebar-section t-acc"
      data-open={open}
      data-unread={folded.unread || undefined}
      data-muted={muted || undefined}
      data-kind={section.kind}
      data-drop-section={section.key}
      data-flip={`section-${section.key}`}
      data-drop-active={drop.active || undefined}
      data-drop-disabled={drop.disabled || undefined}
      data-drop-edge={drop.edge ?? undefined}
      data-dragging={drop.dragging || undefined}
    >
      <div className="sidebar-section-heading">
        {heading ?? (
          <h2 className="sidebar-section-title">
            <button
              type="button"
              id={`${id}-trigger`}
              className="sidebar-section-trigger"
              aria-expanded={open}
              aria-controls={`${id}-panel`}
              aria-describedby={status === null ? undefined : `${id}-status`}
              onClick={() => {
                if (onHeadingMenu !== undefined && longPress.fired()) {
                  return;
                }

                onToggle();
              }}
              onPointerDown={(event) => {
                if (onHeadingMenu !== undefined) {
                  longPress.start(event);
                }

                onHeadingPointerDown?.(event);
              }}
              onPointerMove={onHeadingMenu === undefined ? undefined : longPress.move}
              onPointerUp={onHeadingMenu === undefined ? undefined : longPress.cancel}
              onPointerCancel={onHeadingMenu === undefined ? undefined : longPress.cancel}
              onContextMenu={onHeadingMenu === undefined ? undefined : onContextMenu}
              onKeyDown={onHeadingMenu === undefined ? undefined : onKeyDown}
            >
              <span className="t-acc-chevron">
                <Icon name="chevron-down" size={12} />
              </span>
              <span className="sidebar-section-name">{section.title}</span>
              {muted ? <Icon name="bell-off" size={12} className="sidebar-section-muted" /> : null}
            </button>
          </h2>
        )}
        {heading === undefined ? action : null}
        {heading === undefined ? (
          <Badge count={folded.count} tone="danger" label={notificationLabel(folded.count)} />
        ) : null}
        {heading === undefined && status !== null ? (
          <span id={`${id}-status`} hidden>
            {status}
          </span>
        ) : null}
      </div>
      <section
        id={`${id}-panel`}
        className="t-acc-panel"
        aria-labelledby={heading === undefined ? `${id}-trigger` : undefined}
        aria-label={heading === undefined ? undefined : section.title}
        inert={!open}
      >
        <div className="t-acc-panel-inner">
          <ul className="sidebar-rows" data-list="main">
            {lead}
            {section.rows.map((row) => (
              <SidebarRow
                key={row.room.id}
                row={row}
                selected={row.room.id === selectedRoomId}
                main
                dropEdge={edgeFor(row)}
                dragging={row.room.id === drop.roomId}
                preview={preview}
              />
            ))}
            {section.rows.length === 0 ? <li className="sidebar-empty">{empty}</li> : null}
          </ul>
        </div>
      </section>
      {peeking.length > 0 ? (
        <ul className="sidebar-rows">
          {peeking.map((row) => (
            <SidebarRow
              key={row.room.id}
              row={row}
              selected={row.room.id === selectedRoomId}
              preview={preview}
            />
          ))}
        </ul>
      ) : null}
    </div>
  );
}

interface CategoryMenuItemsProps {
  readonly kind: "room" | "workspace";
  readonly category: { readonly id: number; readonly name: string };
  readonly rows: readonly Row[];
  readonly muted: boolean;
  readonly canManage: boolean;
  readonly index: number;
  readonly count: number;
  readonly onRename: () => void;
  readonly onMove: (index: number) => void;
  readonly onNew: () => void;
  readonly onDelete: () => void;
}

function CategoryMenuItems({
  kind,
  category,
  rows,
  muted,
  canManage,
  index,
  count,
  onRename,
  onMove,
  onNew,
  onDelete,
}: CategoryMenuItemsProps) {
  const roomIds = rows.map((row) => row.room.id);
  const shared = kind === "workspace";

  const manageItems = (
    <>
      <MenuItem icon="pencil" onSelect={onRename}>
        Rename
      </MenuItem>
      <MenuItem disabled={index === 0} onSelect={() => onMove(index - 1)}>
        Move up
      </MenuItem>
      <MenuItem disabled={index === count - 1} onSelect={() => onMove(index + 1)}>
        Move down
      </MenuItem>
      <MenuItem icon="folder-plus" onSelect={onNew}>
        {shared ? "New shared category" : "New category"}
      </MenuItem>
    </>
  );

  return (
    <>
      {roomIds.length > 0 ? (
        <MenuItem
          icon="check-check"
          onSelect={() => commands.markRoomsRead(roomIds, category.name)}
        >
          Mark category as read
        </MenuItem>
      ) : null}
      {muted ? (
        <>
          <MenuItem
            icon="bell"
            onSelect={() => void commands.setCategoryMute(kind, category.id, category.name, "off")}
          >
            Unmute category
          </MenuItem>
          <SubMenu label="Change mute duration" icon="bell-off">
            {MUTE_DURATIONS.map(({ duration, label }) => (
              <MenuItem
                key={duration}
                onSelect={() =>
                  void commands.setCategoryMute(kind, category.id, category.name, duration)
                }
              >
                {label}
              </MenuItem>
            ))}
          </SubMenu>
        </>
      ) : (
        <SubMenu label="Mute category" icon="bell-off">
          {MUTE_DURATIONS.map(({ duration, label }) => (
            <MenuItem
              key={duration}
              onSelect={() =>
                void commands.setCategoryMute(kind, category.id, category.name, duration)
              }
            >
              {label}
            </MenuItem>
          ))}
        </SubMenu>
      )}
      {canManage ? (
        <>
          <MenuSeparator />
          {shared ? <MenuGroup label="Changes for everyone">{manageItems}</MenuGroup> : manageItems}
          <MenuSeparator />
          <MenuItem icon="trash" tone="danger" onSelect={onDelete}>
            {shared ? "Delete shared category" : "Delete category"}
          </MenuItem>
        </>
      ) : null}
    </>
  );
}

interface CategoryActionsProps extends CategoryMenuItemsProps {
  /** Its move handle's key: "category-3" for yours, "shared-4" for a shared one. */
  readonly handle: string;
  readonly onPickUp: KeyHandler;
  readonly onBlur: () => void;
}

type KeyHandler = (event: KeyboardEvent<HTMLElement>) => void;

/**
 * A category heading's end: its move handle (Space to pick up, when manageable) and its menu.
 * Every viewer can mute or mark a category read; shared management stays administrator-only.
 */
function CategoryActions({ handle, onPickUp, onBlur, ...menuProps }: CategoryActionsProps) {
  return (
    <>
      {menuProps.canManage ? (
        <IconButton
          icon="grip-vertical"
          label={`Move ${menuProps.category.name}`}
          size="sm"
          className="sidebar-section-action sidebar-category-grip"
          data-drag-handle={handle}
          aria-roledescription="draggable category"
          onKeyDown={onPickUp}
          onBlur={onBlur}
        />
      ) : null}
      <Menu
        label={`${menuProps.category.name} options`}
        placement="bottom-end"
        trigger={(props) => (
          <IconButton
            {...props}
            icon="more"
            label={`${menuProps.category.name} options`}
            size="sm"
            className="sidebar-section-action"
          />
        )}
      >
        <CategoryMenuItems {...menuProps} />
      </Menu>
    </>
  );
}

/** The first-load placeholder: two sections' worth of rows, shaped like the real ones. */
function SidebarSkeleton() {
  const group = (key: string, widths: readonly number[], avatar: boolean) => (
    <div key={key} className="sidebar-skeleton-group">
      <Skeleton width={72} height={8} />
      {widths.map((width) => (
        // The widths are distinct within a group, so each one names its row.
        <span key={width} className="sidebar-skeleton-row">
          <Skeleton
            width={avatar ? 20 : 14}
            height={avatar ? 20 : 14}
            radius={avatar ? "md" : "sm"}
          />
          <Skeleton width={`${width}%`} height={9} />
        </span>
      ))}
    </div>
  );

  return (
    <div className="sidebar-skeleton">
      {group("channels", [62, 48, 70, 54, 40], false)}
      {group("direct", [58, 44, 66], true)}
    </div>
  );
}

/** The workspace logo at rest: an animated one's first frame. */
function workspaceLogo(state: State): string | null {
  const account = state.boot?.account;

  return account?.logoStillUrl ?? account?.logoUrl ?? null;
}

/** A banner as the header shows it: the image, and an animated one's first frame. */
interface Banner {
  readonly url: string;
  readonly stillUrl: string | null;
}

/**
 * The workspace banner behind the header: animated only while it shows and motion isn't reduced.
 * Folded away, an animated banner rests on its first frame. A load failure is reported, so the
 * header goes back to the plain one.
 */
function SidebarBanner({
  banner,
  folded,
  onBroken,
}: {
  readonly banner: Banner;
  readonly folded: boolean;
  readonly onBroken: (src: string) => void;
}) {
  const reduced = useReducedMotion();
  const src = (reduced || folded) && banner.stillUrl !== null ? banner.stillUrl : banner.url;

  return (
    <div className="sidebar-banner" aria-hidden="true">
      <img
        className="sidebar-banner-image"
        src={src}
        alt=""
        draggable={false}
        onError={() => onBroken(src)}
      />
    </div>
  );
}

/** The workspace header: the account's menu (shortcuts live there) and a new-message button. */
function WorkspaceHeader({
  title,
  logo,
  banner,
  folded,
  onBannerBroken,
  onNewCategory,
  onNewSharedCategory,
}: {
  readonly title: string;
  /** The workspace logo's still, beside the name where the rail is a tab bar (phones). */
  readonly logo: string | null;
  /** The workspace banner (Discord's server banner), when one is uploaded and shown here. */
  readonly banner: Banner | null;
  /** The list has scrolled: the banner folds into the plain header. */
  readonly folded: boolean;
  /** The banner image didn't load: show the plain header instead. */
  readonly onBannerBroken: (src: string) => void;
  readonly onNewCategory?: (() => void) | undefined;
  /** Administrators add categories to the workspace's shared layout here. */
  readonly onNewSharedCategory?: (() => void) | undefined;
}) {
  const canCreateRooms = useStore((state) => state.sidebar.canCreateRooms);
  const showWelcome = useShowWelcome();

  return (
    <header
      className="sidebar-header"
      data-banner={banner === null ? undefined : ""}
      data-folded={banner !== null && folded ? "" : undefined}
    >
      {banner === null ? null : (
        <SidebarBanner banner={banner} folded={folded} onBroken={onBannerBroken} />
      )}
      <Menu
        label={`${title} menu`}
        trigger={(props) => (
          <Button
            {...props}
            variant="ghost"
            size="sm"
            trailingIcon="chevron-down"
            className="sidebar-workspace"
          >
            {logo === null ? null : (
              <img className="sidebar-workspace-logo" src={logo} alt="" width={20} height={20} />
            )}
            <span className="sidebar-workspace-name">{title}</span>
          </Button>
        )}
      >
        <MenuItem
          icon="square-pen"
          shortcut={shortcutKeys("new-direct")}
          onSelect={() => openOverlay("new-direct")}
        >
          New message
        </MenuItem>
        {canCreateRooms ? (
          <MenuItem icon="plus" onSelect={() => openNewRoom()}>
            Create a channel…
          </MenuItem>
        ) : null}
        <MenuItem icon="hash" onSelect={() => openOverlay("browse-channels")}>
          Browse channels
        </MenuItem>
        <MenuItem
          icon="search"
          shortcut={shortcutKeys("switcher")}
          onSelect={() => openOverlay("switcher")}
        >
          Jump to…
        </MenuItem>
        {onNewCategory === undefined ? null : (
          <MenuItem icon="folder-plus" onSelect={onNewCategory}>
            New category
          </MenuItem>
        )}
        {onNewSharedCategory === undefined ? null : (
          <MenuItem icon="users" onSelect={onNewSharedCategory}>
            New shared category
          </MenuItem>
        )}
        {showWelcome === null ? null : (
          <MenuItem icon="home" onSelect={showWelcome}>
            Show welcome
          </MenuItem>
        )}
        <MenuSeparator />
        <MenuItem
          icon="keyboard"
          shortcut={shortcutKeys("shortcuts")}
          onSelect={() => openOverlay("shortcuts")}
        >
          Keyboard shortcuts
        </MenuItem>
      </Menu>
      <IconButton
        icon="square-pen"
        label="New message"
        shortcut={shortcutKeys("new-direct")}
        tooltipPlacement="bottom"
        className="sidebar-compose"
        onClick={() => openOverlay("new-direct")}
      />
      <SidebarSearchButton />
    </header>
  );
}

/** The search bar that opens the quick switcher, with its shortcut, as Slack's top bar does. */
function JumpButton() {
  return (
    <div className="sidebar-jump-wrap">
      <Button
        variant="secondary"
        size="sm"
        icon="search"
        className="sidebar-jump"
        aria-keyshortcuts={ariaKeyShortcuts(shortcutKeys("switcher"))}
        onClick={() => openOverlay("switcher")}
      >
        <span className="sidebar-jump-label">Jump to…</span>
        <Kbd keys={shortcutKeys("switcher")} className="sidebar-jump-kbd" />
      </Button>
    </div>
  );
}

const THEME_NEXT = { system: "light", light: "dark", dark: "system" } as const;

const THEME_ICON = { system: "monitor", light: "sun", dark: "moon" } as const;

const YOU_PRESENCE_LABEL: Readonly<Record<Presence, string>> = {
  online: "Active",
  idle: "Away",
  dnd: "Do not disturb",
  offline: "Offline",
};

/**
 * The subtitle shown under your name in the sidebar footer, matching your avatar dot:
 * custom status when set, "Invisible" when appearing offline, else the live presence word.
 */
export function youStatusLabel(
  status: UserPresence | null,
  presenceSetting: PresenceSetting | null,
): string | null {
  if (status?.statusText != null) {
    return status.statusText;
  }

  if (presenceSetting === "invisible" && (status === null || status.presence === "offline")) {
    return "Invisible";
  }

  if (status !== null) {
    return YOU_PRESENCE_LABEL[status.presence];
  }

  if (presenceSetting === "dnd") {
    return YOU_PRESENCE_LABEL.dnd;
  }

  return null;
}

/**
 * Discord's user panel: who you are (it opens your menu), your presence, and the appearance
 * switch. Phones have the tab bar's You tab instead.
 */
export function YouPanel() {
  const me = useStore((state) => state.me);
  const bootUser = useStore((state) => state.boot?.user ?? null);
  const userId = me?.user.id ?? bootUser?.id;

  const status = useStore((state) =>
    userId === undefined ? null : (state.presence[userId] ?? null),
  );

  const { theme, themeOverride } = useAppearance();

  // The next theme: pinned on this device when one is pinned, else saved to the account.
  const cycleTheme = () => {
    const next = THEME_NEXT[theme];

    if (themeOverride !== null) {
      setThemeOverride(next);

      return;
    }

    saveAccountTheme(next).catch((error: Error) =>
      toast({ title: "Couldn't save your theme", description: error.message, tone: "danger" }),
    );
  };

  if (userId === undefined) {
    return null;
  }

  const statusLabel = youStatusLabel(status, me?.presenceSetting ?? null);

  return (
    <footer className="sidebar-you">
      <UserMenu
        trigger={(props) => (
          <button {...props} type="button" className="sidebar-you-button" aria-label="Your account">
            <UserAvatar userId={userId} size={32} presence decorative />
            <span className="sidebar-you-text">
              <span className="sidebar-you-name">
                {me?.user.name ?? bootUser?.name ?? UNKNOWN_NAME}
              </span>
              {statusLabel === null ? null : (
                <span className="sidebar-you-status">{statusLabel}</span>
              )}
            </span>
          </button>
        )}
      />
      <IconButton
        icon={THEME_ICON[theme]}
        label={`Theme: ${theme}`}
        size="sm"
        onClick={cycleTheme}
      />
    </footer>
  );
}

/**
 * The floating copy of what is being dragged, following the pointer. Over a place in the shared
 * layout (an administrator's drop, or a shared category) it says the move is for everyone.
 */
function DragGhost({
  item,
  shared,
  ghostRef,
}: {
  readonly item: DragItem;
  readonly shared: boolean;
  readonly ghostRef: RefObject<HTMLDivElement | null>;
}) {
  return (
    <div ref={ghostRef} className="sidebar-drag-ghost" data-kind={item.kind} aria-hidden="true">
      {item.kind === "room" ? (
        <>
          <RowGlyph row={item.row} />
          <span className="sidebar-row-name">{item.row.sidebarDisplayName}</span>
        </>
      ) : (
        <>
          <Icon name="chevron-down" size={12} />
          <span className="sidebar-row-name">{item.category.name}</span>
        </>
      )}
      {shared ? (
        <span className="sidebar-drag-ghost-shared">
          <Icon name="users" size={12} />
          Everyone
        </span>
      ) : null}
    </div>
  );
}

/**
 * The name field being shown: a new category (maybe for a room), or a rename. A new one keeps
 * what opened it, for focus to go back to when it's cancelled.
 */
type Editing =
  | { readonly kind: "create"; readonly row: Row | null; readonly opener: HTMLElement | null }
  | { readonly kind: "rename"; readonly categoryId: number }
  | { readonly kind: "create-shared"; readonly opener: HTMLElement | null }
  | { readonly kind: "rename-shared"; readonly categoryId: number }
  | null;

/** The new category field's name: for a room, or a shared one. */
function newCategoryLabel(
  editing: Extract<Editing, { readonly kind: "create" | "create-shared" }>,
): string {
  if (editing.kind === "create-shared") {
    return "New shared category name";
  }

  return editing.row === null
    ? "New category name"
    : `New category for ${editing.row.sidebarDisplayName}`;
}

/** Where focus should go once the sidebar has rendered the change that calls for it. */
interface FocusRequest {
  /** The element, once it's there (`null` keeps the request for the next render). */
  readonly find: () => HTMLElement | null;
  /** Only when focus has fallen to the page meanwhile (nobody put it anywhere else). */
  readonly ifLost: boolean;
}

function focusIsLost(): boolean {
  const active = document.activeElement;

  return active === null || active === document.body;
}

/**
 * Hands focus over after the next render that has the element: a category's heading back from
 * its name field, a moved category's heading, a new category's heading once the server named it.
 */
function useFocusAfterRender(): (request: FocusRequest) => void {
  const pending = useRef<FocusRequest | null>(null);
  const [, rerender] = useState(0);

  useLayoutEffect(() => {
    const request = pending.current;
    const element = request?.find() ?? null;

    if (request === null || element === null) {
      return;
    }

    pending.current = null;

    if (!request.ifLost || focusIsLost()) {
      element.focus({ preventScroll: true });
    }
  });

  return (request) => {
    pending.current = request;
    rerender((count) => count + 1);
  };
}

function isHandle(element: Element | null, key: string): boolean {
  return element instanceof HTMLElement && element.dataset.dragHandle === key;
}

/** What opened a new category's field, when focus can go back to it (not a closing menu's item). */
function openerOf(active: Element | null): HTMLElement | null {
  return active instanceof HTMLElement && active.closest('[role="menu"]') === null ? active : null;
}

/**
 * The conversation list: the workspace header, then Favourites, your categories, the workspace's
 * shared categories, Channels, Boards, Voice and Direct messages, then your own panel. Rows and
 * categories can be dragged into place (or moved from their menus), categories created, renamed,
 * folded and deleted, and each row's menu sets its notification level. Your own organisation
 * wins over the shared layout (sections.ts); administrators also arrange the shared layout, for
 * everyone, with the same drags and menus.
 */
export function Sidebar() {
  const sidebar = useStore((state) => state.sidebar);
  const accountName = useStore((state) => state.boot?.account.name ?? null);
  const bannerUrl = useStore((state) => state.boot?.account.bannerUrl ?? null);
  const bannerStillUrl = useStore((state) => state.boot?.account.bannerStillUrl ?? null);
  const logo = useStore(workspaceLogo);
  const params = useParams({ strict: false });
  const [collapsed, setCollapsedKeys] = useState(readCollapsed);
  const [menu, setMenu] = useState<RoomMenuRequest | null>(null);

  const [sectionMenu, setSectionMenu] = useState<{
    readonly request: PointMenuRequest;
    readonly sectionKey: string;
  } | null>(null);

  const [editing, setEditing] = useState<Editing>(null);
  const [deleting, setDeleting] = useState<RoomCategory | null>(null);
  const [deletingShared, setDeletingShared] = useState<WorkspaceCategory | null>(null);
  const [leaving, setLeaving] = useState<Leaving | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const menuIds = useRef(0);
  const hintId = useId();
  const selectedRoomId = params.roomId ?? null;
  const destination = useDestination();
  const view = organizedSidebar(sidebar);
  const { canCreateRooms } = sidebar;
  const categories = view.categories;
  const admin = useStore((state) => state.me?.user.role === "administrator");
  const layout = sharedLayout(sidebar);
  const shared = sharedCategories(layout);
  const homes = new Map(layout.rooms.map((place) => [place.roomId, place.workspaceCategoryId]));

  const shownFavorites = destination === "dms" ? favoriteRows(view) : undefined;

  const baseContext = {
    admin,
    sharedHome: (roomId: number) => homes.get(roomId) ?? null,
    sharedCategories: shared,
  };

  const context: DropContext =
    shownFavorites === undefined ? baseContext : { ...baseContext, favorites: shownFavorites };

  const offerNoteToSelf = useStore(offersNoteToSelf);
  const all = sidebarSections(sidebar, { admin });
  const shown = sectionsForDestination(all, destination);
  const flip = useFlip(scrollRef);
  const focusAfterRender = useFocusAfterRender();
  // A keyboard drag's steps interrupt: each one answers the key just pressed.
  const announcer = useAnnouncer("assertive");

  // An image that failed to load: its banner gives way to the plain header.
  const [brokenBanner, setBrokenBanner] = useState<string | null>(null);

  // The banner shows over the workspace's conversations, not the direct-message list.
  const banner: Banner | null =
    destination === "dms" ||
    bannerUrl === null ||
    brokenBanner === bannerUrl ||
    (brokenBanner !== null && brokenBanner === bannerStillUrl)
      ? null
      : { url: bannerUrl, stillUrl: bannerStillUrl };

  const folded = useBannerFold(scrollRef, banner !== null);

  useEffect(() => commands.onBeforeOrganize(flip));

  const onDrop = (item: DragItem, target: DropTarget) => {
    if (item.kind === "room" && target.kind === "room") {
      commands.moveRoom(item.row, target.slot);
    } else if (item.kind === "room" && target.kind === "shared") {
      const key = `room-${item.row.room.id}`;

      const section = target.categoryId === null ? null : `shared-${target.categoryId}`;

      // Taking the row out of its personal place afterwards remounts it in its new section: focus
      // on it follows (to the heading, when that section is folded), unless it has gone somewhere
      // else meanwhile.
      void commands.moveSharedRoom(item.row, target.categoryId, target.beforeRoomId, true, () => {
        if (isHandle(document.activeElement, key)) {
          focusAfterRender({
            find: () => movedRowFocus(scrollRef.current, key, section),
            ifLost: true,
          });
        }
      });
    } else if (item.kind === "category" && target.kind === "category") {
      commands.reorderCategories(reorderedIds(categories, item.category.id, target.index));
    } else if (item.kind === "shared-category" && target.kind === "shared-category") {
      commands.reorderSharedCategories(reorderedIds(shared, item.category.id, target.index));
    }
  };

  // The drag reads the sections as shown, which depend on the drag itself (an empty Favourites
  // appears to take a drop while a room is dragged and nothing is starred yet).
  const shownRef = useRef<readonly SidebarSection[]>(shown);

  const dnd = useSidebarDrag({
    containerRef: scrollRef,
    sectionsRef: shownRef,
    categories,
    sharedCategories: shared,
    context,
    onDrop,
    announce: announcer.announce,
  });

  const { drag } = dnd;

  const sections = drag?.item.kind === "room" ? dragSections(shown, drag.item.row, context) : shown;

  useLayoutEffect(() => {
    shownRef.current = sections;
  });

  const isOpen = (section: SidebarSection) =>
    section.category === null ? !collapsed.has(section.key) : !section.collapsed;

  const toggle = (section: SidebarSection) => {
    if (section.category !== null) {
      commands.setCollapsed(section.category, !section.collapsed);

      return;
    }

    const next = new Set(collapsed);

    if (next.has(section.key)) {
      next.delete(section.key);
    } else {
      next.add(section.key);
    }

    setCollapsedKeys(next);
    writeCollapsed(next);
  };

  const openMenu = (request: Omit<RoomMenuRequest, "id">) => {
    menuIds.current += 1;
    setMenu({ ...request, id: menuIds.current });
  };

  const openSectionMenu = (sectionKey: string, source: MenuSource) => {
    menuIds.current += 1;
    requestMenu(menuIds.current, source, (request) => setSectionMenu({ request, sectionKey }));
  };

  const notificationPreferences = sidebar.notificationPreferences;
  const notificationNow = sidebar.notificationClock ?? 0;

  const isSectionMuted = (section: SidebarSection): boolean => {
    if (section.category !== null) {
      return roomCategoryMuted(notificationPreferences, section.category.id, notificationNow);
    }

    if (section.sharedCategory !== null) {
      return workspaceCategoryMuted(
        notificationPreferences,
        section.sharedCategory.id,
        notificationNow,
      );
    }

    return false;
  };

  const rowActions: RowActions = {
    hintId,
    onPointerDown: (event, row) => dnd.onPointerDown(event, { kind: "room", row }),
    onKeyDown: (event, row) => dnd.onKeyDown(event, { kind: "room", row }),
    onBlur: dnd.onBlur,
    openMenuAt: (row, x, y) => {
      if (menu?.roomId !== row.room.id) {
        openMenu({
          roomId: row.room.id,
          x,
          y,
          width: 1,
          height: 1,
          placement: "bottom-start",
          keyboard: false,
        });
      }
    },
    openMenuFrom: (row, element, keyboard) => {
      const box = element.getBoundingClientRect();
      const fromRow = element.classList.contains("sidebar-row");

      openMenu({
        roomId: row.room.id,
        x: fromRow ? box.right - 32 : box.left,
        y: box.top,
        width: fromRow ? 28 : box.width,
        height: box.height,
        placement: "bottom-end",
        keyboard,
      });
    },
    menuRoomId: menu?.roomId ?? null,
  };

  const menuRow = menu === null ? undefined : view.rows[menu.roomId];

  const newCategory = (row: Row | null = null) =>
    setEditing({ kind: "create", row, opener: openerOf(document.activeElement) });

  const newSharedCategory = () =>
    setEditing({ kind: "create-shared", opener: openerOf(document.activeElement) });

  const focusHeading = (key: string, ifLost = false) =>
    focusAfterRender({ find: () => headingTrigger(scrollRef.current, key), ifLost });

  /** The shared layout as `row`'s menu offers it: where it is, and its neighbours there. */
  const sharedMenuFor = (row: Row): SharedMenu => {
    const home = homes.get(row.room.id) ?? null;

    const holder = sections.find(
      (section) =>
        (section.kind === "shared" ||
          section.kind === "channels" ||
          section.kind === "boards" ||
          section.kind === "voice") &&
        section.rows.some((candidate) => candidate.room.id === row.room.id),
    );

    return {
      admin,
      categories: shared,
      home: shared.some((category) => category.id === home) ? home : null,
      siblings: holder?.rows.map((candidate) => candidate.room.id) ?? null,
    };
  };

  /** A cancelled new category: back to what opened it, else the room it was for, else Channels. */
  const focusAfterCancel = (opener: HTMLElement | null, row: Row | null) =>
    focusAfterRender({
      find: () => {
        if (opener?.isConnected === true) {
          return opener;
        }

        const roomRow =
          row === null
            ? null
            : scrollRef.current?.querySelector<HTMLElement>(
                `[data-room-id="${row.room.id}"] .sidebar-row`,
              );

        return (
          roomRow ??
          headingTrigger(scrollRef.current, "channels") ??
          headingTrigger(scrollRef.current, "direct")
        );
      },
      ifLost: false,
    });

  /**
   * Lands focus on a new category's heading: the draft's at once, the real one's once the server
   * has named it (the draft's heading goes with it, so only if focus is still nowhere else).
   */
  const create = (name: string, row: Row | null, refocus: boolean) => {
    landFocus("category-", commands.createCategory(name, row), refocus);
  };

  const createShared = (name: string, refocus: boolean) => {
    landFocus("shared-", commands.createSharedCategory(name), refocus);
  };

  /** Focus follows a new category of the kind `prefix` keys: its draft's heading, then its own. */
  const landFocus = (
    prefix: "category-" | "shared-",
    created: Promise<{ readonly id: number } | null>,
    refocus: boolean,
  ) => {
    if (!refocus) {
      return;
    }

    focusAfterRender({
      find: () =>
        [
          ...(scrollRef.current?.querySelectorAll<HTMLElement>(
            `[data-drop-section^="${prefix}"] .sidebar-section-trigger`,
          ) ?? []),
        ].at(-1) ?? null,
      ifLost: false,
    });

    void created.then((category) => {
      if (category !== null) {
        focusHeading(`${prefix}${category.id}`, true);
      }
    });
  };

  const newMessage = (
    <IconButton
      icon="plus"
      label="New message"
      shortcut={shortcutKeys("new-direct")}
      size="sm"
      className="sidebar-section-action"
      onClick={() => openOverlay("new-direct")}
    />
  );

  const newCategoryButton = (
    <IconButton
      icon="folder-plus"
      label="New category"
      size="sm"
      className="sidebar-section-action"
      onClick={() => newCategory()}
    />
  );

  /** The "+" on a section of rooms (Discord's): creates one of that section's kind. */
  const createButton = (kind: "open" | "board" | "voice", label: string) =>
    canCreateRooms ? (
      <IconButton
        icon="plus"
        label={label}
        size="sm"
        className="sidebar-section-action"
        onClick={() => openNewRoom(kind)}
      />
    ) : null;

  const emptyFor = (section: SidebarSection) => {
    switch (section.kind) {
      case "direct":
        return (
          <Button
            variant="ghost"
            size="sm"
            icon="plus"
            className="sidebar-empty-action"
            onClick={() => openOverlay("new-direct")}
          >
            Start a conversation
          </Button>
        );
      case "favorites":
        return <span className="text-faint">Drop here to add a favourite</span>;
      case "category":
        return <span className="text-faint">Drag conversations here</span>;
      case "shared":
        return <span className="text-faint">Drag channels here</span>;
      default:
        return <span className="text-faint">No channels yet</span>;
    }
  };

  const categoryMenuPropsFor = (section: SidebarSection): CategoryMenuItemsProps | null => {
    const { category, sharedCategory } = section;

    if (sharedCategory !== null) {
      return {
        kind: "workspace",
        category: sharedCategory,
        rows: section.rows,
        muted: isSectionMuted(section),
        canManage: admin,
        index: shared.findIndex((candidate) => candidate.id === sharedCategory.id),
        count: shared.length,
        onRename: () => setEditing({ kind: "rename-shared", categoryId: sharedCategory.id }),
        onMove: (to) => {
          commands.reorderSharedCategories(reorderedIds(shared, sharedCategory.id, to));
          focusHeading(section.key);
        },
        onNew: newSharedCategory,
        onDelete: () => setDeletingShared(sharedCategory),
      };
    }

    if (category !== null) {
      return {
        kind: "room",
        category,
        rows: section.rows,
        muted: isSectionMuted(section),
        canManage: destination !== "dms",
        index: categories.findIndex((candidate) => candidate.id === category.id),
        count: categories.length,
        onRename: () => setEditing({ kind: "rename", categoryId: category.id }),
        onMove: (to) => {
          commands.reorderCategories(reorderedIds(categories, category.id, to));
          // The menu hands focus to its button, which moves with the section: the heading.
          focusHeading(section.key);
        },
        onNew: () => newCategory(),
        onDelete: () => setDeleting(category),
      };
    }

    return null;
  };

  const actionFor = (section: SidebarSection) => {
    const { category, sharedCategory } = section;
    const categoryProps = categoryMenuPropsFor(section);

    if (sharedCategory !== null && categoryProps !== null) {
      return (
        <CategoryActions
          {...categoryProps}
          handle={section.key}
          onPickUp={(event) =>
            dnd.onKeyDown(event, { kind: "shared-category", category: sharedCategory })
          }
          onBlur={dnd.onBlur}
        />
      );
    }

    if (category !== null && categoryProps !== null) {
      if (destination === "dms") {
        return undefined;
      }

      return (
        <CategoryActions
          {...categoryProps}
          handle={section.key}
          onPickUp={(event) => dnd.onKeyDown(event, { kind: "category", category })}
          onBlur={dnd.onBlur}
        />
      );
    }

    switch (section.kind) {
      case "channels":
        return (
          <>
            <Menu
              label="Add channels"
              placement="bottom-end"
              trigger={(props) => (
                <IconButton
                  {...props}
                  icon="plus"
                  label="Add channels"
                  size="sm"
                  className="sidebar-section-action"
                />
              )}
            >
              {canCreateRooms ? (
                <MenuItem icon="plus" onSelect={() => openNewRoom("open")}>
                  Create a channel…
                </MenuItem>
              ) : null}
              <MenuItem icon="hash" onSelect={() => openOverlay("browse-channels")}>
                Browse channels
              </MenuItem>
            </Menu>
            {newCategoryButton}
          </>
        );
      case "boards":
        return createButton("board", "Create a board") ?? undefined;
      case "voice":
        return createButton("voice", "Create a voice channel") ?? undefined;
      case "direct":
        return newMessage;
      default:
        return undefined;
    }
  };

  const headingFor = (section: SidebarSection) => {
    const { category, sharedCategory } = section;

    if (
      sharedCategory !== null &&
      editing?.kind === "rename-shared" &&
      editing.categoryId === sharedCategory.id
    ) {
      return (
        <CategoryNameField
          label={`Rename ${sharedCategory.name}`}
          initial={sharedCategory.name}
          onSubmit={(name, refocus) => {
            commands.renameSharedCategory(sharedCategory, name);
            setEditing(null);

            if (refocus) {
              focusHeading(section.key);
            }
          }}
          onCancel={(refocus) => {
            setEditing(null);

            if (refocus) {
              focusHeading(section.key);
            }
          }}
        />
      );
    }

    if (category === null || editing?.kind !== "rename" || editing.categoryId !== category.id) {
      return undefined;
    }

    return (
      <CategoryNameField
        label={`Rename ${category.name}`}
        initial={category.name}
        onSubmit={(name, refocus) => {
          commands.renameCategory(category, name);
          setEditing(null);

          if (refocus) {
            focusHeading(section.key);
          }
        }}
        onCancel={(refocus) => {
          setEditing(null);

          if (refocus) {
            focusHeading(section.key);
          }
        }}
      />
    );
  };

  const createField =
    editing?.kind === "create" || editing?.kind === "create-shared" ? (
      <div className="sidebar-section sidebar-new-category">
        <CategoryNameField
          label={newCategoryLabel(editing)}
          placeholder={editing.kind === "create" ? "New category" : "New shared category"}
          onSubmit={(name, refocus) => {
            if (editing.kind === "create") {
              create(name, editing.row, refocus);
            } else {
              createShared(name, refocus);
            }

            setEditing(null);
          }}
          onCancel={(refocus) => {
            setEditing(null);

            if (refocus) {
              focusAfterCancel(editing.opener, editing.kind === "create" ? editing.row : null);
            }
          }}
        />
      </div>
    ) : null;

  /** Dragging a heading reorders its category: yours, or a shared one for an administrator. */
  const headingDrag = (section: SidebarSection) => {
    if (destination === "dms") {
      return undefined;
    }

    const { category, sharedCategory } = section;

    if (category !== null) {
      return (event: PointerEvent<HTMLElement>) =>
        dnd.onPointerDown(event, { kind: "category", category });
    }

    if (sharedCategory !== null && admin) {
      return (event: PointerEvent<HTMLElement>) =>
        dnd.onPointerDown(event, { kind: "shared-category", category: sharedCategory });
    }

    return undefined;
  };

  // The new-category field goes after the last category of its kind: yours before the shared
  // ones, the shared ones before Channels.
  const lastOf = (kind: SidebarSection["kind"]) =>
    sections.findLastIndex((section) => section.kind === kind);

  const firstOf = (...kinds: readonly SidebarSection["kind"][]) =>
    sections.findIndex((section) => kinds.includes(section.kind));

  const createAfter =
    editing?.kind === "create-shared"
      ? lastOf("shared") === -1
        ? Math.max(-1, firstOf("channels") - 1)
        : lastOf("shared")
      : lastOf("category") === -1
        ? Math.max(-1, firstOf("shared", "channels", "direct") - 1)
        : lastOf("category");

  const deletingRooms =
    deleting === null
      ? []
      : Object.values(view.rows).filter(
          (row) =>
            row.membership.roomCategoryId === deleting.id &&
            row.membership.favoritePosition === null &&
            row.membership.involvement !== "invisible",
        );

  const sharedById = new Map(shared.map((category) => [category.id, category.name]));

  const deletingDestinations: readonly DeleteDestination[] = deletingRooms.map((row) => {
    const home = homeSection(row);
    const sharedId = row.room.kind === "direct" ? null : (homes.get(row.room.id) ?? null);
    const sharedLabel = sharedId === null ? undefined : sharedById.get(sharedId);

    return sharedId !== null && sharedLabel !== undefined
      ? { key: `shared-${sharedId}`, home, label: sharedLabel }
      : { key: home, home, label: HOME_TITLES[home] };
  });

  return (
    <aside className="sidebar" aria-label="Conversations">
      <WorkspaceHeader
        title={destination === "dms" ? "Direct messages" : (accountName ?? "Smartfire")}
        logo={destination === "dms" ? null : logo}
        banner={banner}
        folded={folded}
        onBannerBroken={setBrokenBanner}
        onNewCategory={destination === "dms" ? undefined : () => newCategory()}
        onNewSharedCategory={destination === "dms" || !admin ? undefined : newSharedCategory}
      />
      <JumpButton />
      <div
        className="sidebar-scroll"
        tabIndex={-1}
        ref={scrollRef}
        data-dragging={drag === null ? undefined : drag.item.kind}
      >
        {destination === "dms" ? null : <SidebarWelcome />}
        <SidebarDestinations />
        {sidebar.status === "error" ? (
          <p className="sidebar-error text-meta">Couldn't load your conversations.</p>
        ) : (
          <SkeletonReveal loading={sidebar.status !== "ready"} skeleton={<SidebarSkeleton />}>
            <RowActionsContext value={rowActions}>
              {createAfter === -1 ? createField : null}
              {sections.map((section, index) => (
                <SectionWithField
                  key={section.key}
                  field={index === createAfter ? createField : null}
                >
                  <Section
                    section={section}
                    open={isOpen(section)}
                    muted={isSectionMuted(section)}
                    selectedRoomId={selectedRoomId}
                    onToggle={() => toggle(section)}
                    action={actionFor(section)}
                    heading={headingFor(section)}
                    empty={emptyFor(section)}
                    drop={sectionDrop(
                      drag,
                      section,
                      { categories, sharedCategories: shared },
                      context,
                    )}
                    preview={destination === "dms"}
                    lead={
                      section.kind === "direct" && offerNoteToSelf ? (
                        <NoteToSelfOffer preview={destination === "dms"} />
                      ) : null
                    }
                    onHeadingPointerDown={headingDrag(section)}
                    onHeadingMenu={
                      section.category !== null ||
                      section.sharedCategory !== null ||
                      section.rows.length > 0
                        ? (source) => openSectionMenu(section.key, source)
                        : undefined
                    }
                  />
                </SectionWithField>
              ))}
            </RowActionsContext>
          </SkeletonReveal>
        )}
      </div>
      <p id={hintId} className="visually-hidden">
        Space picks it up to move it; Shift F10 opens its menu.
      </p>
      {announcer.region}
      {drag?.mode === "pointer" ? (
        <DragGhost
          item={drag.item}
          shared={drag.target?.kind === "shared" || drag.target?.kind === "shared-category"}
          ghostRef={dnd.ghostRef}
        />
      ) : null}
      {menu !== null && menuRow !== undefined ? (
        <RoomContextMenu
          key={menu.id}
          request={menu}
          row={menuRow}
          categories={categories}
          shared={sharedMenuFor(menuRow)}
          onNewCategory={(row) => newCategory(row)}
          onLeaveRoom={(row) => setLeaving({ row, open: true })}
          onClosed={(id) => setMenu((current) => (current?.id === id ? null : current))}
        />
      ) : null}
      {(() => {
        if (sectionMenu === null) {
          return null;
        }

        const activeSection = sections.find((section) => section.key === sectionMenu.sectionKey);

        if (activeSection === undefined) {
          return null;
        }

        const categoryProps = categoryMenuPropsFor(activeSection);
        const roomIds = activeSection.rows.map((row) => row.room.id);

        return (
          <PointMenu
            key={sectionMenu.request.id}
            request={sectionMenu.request}
            label={`${activeSection.title} options`}
            onClosed={(id) =>
              setSectionMenu((current) => (current?.request.id === id ? null : current))
            }
          >
            {categoryProps !== null ? (
              <CategoryMenuItems {...categoryProps} />
            ) : (
              <MenuItem
                icon="check-check"
                disabled={roomIds.length === 0}
                onSelect={() => commands.markRoomsRead(roomIds, activeSection.title)}
              >
                Mark all as read
              </MenuItem>
            )}
          </PointMenu>
        );
      })()}
      <DeleteCategoryDialog
        category={deleting}
        roomCount={deletingRooms.length}
        destinations={deletingDestinations}
        onOpenChange={(open) => {
          if (!open) {
            setDeleting(null);
          }
        }}
        onConfirm={commands.deleteCategory}
      />
      <DeleteCategoryDialog
        category={deletingShared}
        shared
        roomCount={deletingShared === null ? 0 : groupRooms(layout, deletingShared.id).length}
        onOpenChange={(open) => {
          if (!open) {
            setDeletingShared(null);
          }
        }}
        onConfirm={commands.deleteSharedCategory}
      />
      {leaving === null ? null : (
        <Suspense fallback={null}>
          <LeaveRoomDialog
            key={leaving.row.room.id}
            roomId={leaving.row.room.id}
            kind={leaving.row.room.kind}
            displayName={leaving.row.sidebarDisplayName}
            open={leaving.open}
            onOpenChange={(open) =>
              setLeaving((current) => (current === null ? null : { ...current, open }))
            }
            // Gone once it has faded out, so it stops following the room in the store.
            onExited={() => setLeaving((current) => (current?.open === false ? null : current))}
          />
        </Suspense>
      )}
      <HuddleDock />
      <YouPanel />
    </aside>
  );
}

/** A section, with the new-category field after it when that's where the field goes. */
function SectionWithField({
  field,
  children,
}: {
  readonly field: ReactNode;
  readonly children: ReactNode;
}) {
  return (
    <>
      {children}
      {field}
    </>
  );
}
