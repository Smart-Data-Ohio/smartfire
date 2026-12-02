import { Link, useMatchRoute, useNavigate } from "@tanstack/react-router";
import { type KeyboardEvent, type MouseEvent, type ReactNode, useRef, useState } from "react";
import { useLongPress } from "../../lib/menu-long-press.ts";
import { useReducedMotion } from "../../motion/reduced-motion.ts";
import { useActivityUnread, useCanMarkAllActivityRead } from "../../store/inbox-hooks.ts";
import { organizedSidebar } from "../../store/organize.ts";
import { useStore } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { Badge } from "../../ui/badge.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { MenuItem } from "../../ui/menu.tsx";
import { toast } from "../../ui/toast-store.ts";
import { Tooltip } from "../../ui/tooltip.tsx";
import {
  type MenuSource,
  PointMenu,
  type PointMenuRequest,
  requestMenu,
} from "../destinations/point-menu.tsx";
import { UserAvatar } from "../people/user-avatar.tsx";
import { rowPillCount, sidebarTotals } from "../sidebar/sections.ts";
import { UserMenu } from "./user-menu.tsx";
import { type Destination, setDestination, useDestination } from "./view-store.ts";

interface RailItemProps {
  readonly label: string;
  readonly active: boolean;
  readonly unread?: boolean;
  readonly count?: number;
  readonly onSelect: () => void;
  readonly onMenu?: (source: MenuSource) => void;
  readonly children: ReactNode;
}

function RailItem({
  label,
  active,
  unread = false,
  count = 0,
  onSelect,
  onMenu,
  children,
}: RailItemProps) {
  const longPress = useLongPress((x, y) => onMenu?.({ x, y }));

  const onContextMenu = (event: MouseEvent<HTMLButtonElement>) => {
    if (onMenu === undefined) {
      return;
    }

    event.preventDefault();

    if (!longPress.claim()) {
      onMenu(event);
    }
  };

  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (
      onMenu !== undefined &&
      (event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey))
    ) {
      event.preventDefault();
      onMenu(event);
    }
  };

  return (
    <div className="rail-item" data-active={active || undefined} data-unread={unread || undefined}>
      <span className="rail-pill" aria-hidden="true" />
      <Tooltip content={label} placement="right" describe={false}>
        <button
          type="button"
          className="rail-button"
          aria-label={label}
          aria-pressed={active}
          onClick={() => {
            if (onMenu !== undefined && longPress.fired()) {
              return;
            }

            onSelect();
          }}
          onContextMenu={onMenu === undefined ? undefined : onContextMenu}
          onKeyDown={onMenu === undefined ? undefined : onKeyDown}
          onPointerDown={onMenu === undefined ? undefined : longPress.start}
          onPointerMove={onMenu === undefined ? undefined : longPress.move}
          onPointerUp={onMenu === undefined ? undefined : longPress.cancel}
          onPointerCancel={onMenu === undefined ? undefined : longPress.cancel}
        >
          <span className="rail-icon">
            {children}
            <Badge count={count} floating label={`${count} unread`} />
          </span>
          {/* Inside the button, so on a phone's tab bar the caption is part of the tap. */}
          <span className="rail-caption" aria-hidden="true">
            {label}
          </span>
        </button>
      </Tooltip>
    </div>
  );
}

function initialsOf(name: string): string {
  const words = name.trim().split(/\s+/);

  return words
    .slice(0, 2)
    .map((word) => [...word][0] ?? "")
    .join("")
    .toUpperCase();
}

interface WorkspaceTileProps {
  readonly name: string;
  readonly logoUrl: string | null;
  /** An animated logo's first frame, shown at rest; `null` for a still logo. */
  readonly stillUrl: string | null;
}

/**
 * The workspace's tile at the top of the rail: its logo when one is uploaded (and loads), else
 * its initials. Initials are round at rest and square off under the pointer, as a Discord server
 * does; a logo sits whole in a rounded square, never cropped to a circle. An
 * animated logo rests on its first frame and plays only while pointed at or focused (never under
 * reduced motion), starting from the top each time.
 */
function WorkspaceTile({ name, logoUrl, stillUrl }: WorkspaceTileProps) {
  const [broken, setBroken] = useState<string | null>(null);
  const [live, setLive] = useState(false);
  const reduced = useReducedMotion();

  const rest = stillUrl ?? logoUrl;
  const logo = rest !== null && rest !== broken ? rest : null;
  const playing = live && !reduced && stillUrl !== null && logoUrl !== null && logoUrl !== broken;

  return (
    <Tooltip content={name} placement="right" describe={false}>
      <Link
        to="/"
        className="rail-workspace"
        aria-label={name}
        data-logo={logo !== null || undefined}
        onPointerEnter={() => setLive(true)}
        onPointerLeave={() => setLive(false)}
        onFocus={() => setLive(true)}
        onBlur={() => setLive(false)}
      >
        {logo === null ? (
          initialsOf(name)
        ) : (
          <img
            className="rail-workspace-logo"
            src={logo}
            alt=""
            width={40}
            height={40}
            draggable={false}
            onError={() => setBroken(logo)}
          />
        )}
        {playing ? (
          <img
            className="rail-workspace-logo"
            data-animated=""
            src={logoUrl}
            alt=""
            width={40}
            height={40}
            draggable={false}
            onError={() => setBroken(logoUrl)}
          />
        ) : null}
      </Link>
    </Tooltip>
  );
}

/** Unread direct messages across the sidebar, for the DMs destination. */
function useDirectUnread(): number {
  return useStore((state) => {
    // Through pending changes, like the other totals: a DM being muted or hidden stops counting.
    const view = organizedSidebar(state.sidebar);
    let total = 0;

    for (const roomId of view.order) {
      const row = view.rows[roomId];

      if (
        row !== undefined &&
        row.room.kind === "direct" &&
        row.membership.involvement !== "invisible"
      ) {
        total += rowPillCount(row);
      }
    }

    return total;
  });
}

/**
 * The phone tab bar's last tab (Slack's "You"): your avatar, opening your menu (profile and
 * settings, people, the workspace), in place of the sidebar's own panel. Selected while one of
 * those pages shows. The rail beside a wider screen has no use for it: the sidebar has the panel.
 */
function YouTab() {
  const userId = useStore((state) => state.me?.user.id ?? state.boot?.user.id);
  const matchRoute = useMatchRoute();

  const active = ["/settings", "/people", "/admin"].some(
    (to) => matchRoute({ to, fuzzy: true }) !== false,
  );

  if (userId === undefined) {
    return null;
  }

  return (
    <div className="rail-item rail-you" data-active={active || undefined}>
      <UserMenu
        placement="top-end"
        trigger={(props) => (
          <button {...props} type="button" className="rail-button" aria-label="You">
            <span className="rail-icon">
              <UserAvatar userId={userId} size={24} presence decorative />
            </span>
            <span className="rail-caption" aria-hidden="true">
              You
            </span>
          </button>
        )}
      />
    </div>
  );
}

/**
 * The workspace rail: Discord's spatial model. The workspace tile, then the destinations, each
 * with Discord's pill (a nub when unread, taller on hover, full when selected). On phones the
 * same items become the bottom tab bar, with You at its end.
 */
export function Rail() {
  const destination = useDestination();
  const accountName = useStore((state) => state.boot?.account.name ?? "Smartfire");
  const logoUrl = useStore((state) => state.boot?.account.logoUrl ?? null);
  const logoStillUrl = useStore((state) => state.boot?.account.logoStillUrl ?? null);
  const unreadRooms = useStore((state) => sidebarTotals(state.sidebar).unreadRooms);
  const mentions = useStore((state) => sidebarTotals(state.sidebar).mentions);
  const directUnread = useDirectUnread();
  const activityUnread = useActivityUnread() ?? 0;
  const canMarkAllRead = useCanMarkAllActivityRead();
  const [activityMenu, setActivityMenu] = useState<PointMenuRequest | null>(null);
  const [markingAllRead, setMarkingAllRead] = useState(false);
  const menuIds = useRef(0);
  const navigate = useNavigate();
  const matchRoute = useMatchRoute();
  const onActivity = matchRoute({ to: "/activity" }) !== false;

  const openActivityMenu = (source: MenuSource) => {
    menuIds.current += 1;
    requestMenu(menuIds.current, source, setActivityMenu);
  };

  const markAllActivityRead = () => {
    if (markingAllRead) {
      return;
    }

    setMarkingAllRead(true);
    void actions.activity
      .markAllRead()
      .catch((error: Error) => {
        toast({
          title: "Couldn't mark all activity as read",
          description: error.message,
          tone: "danger",
        });
      })
      .finally(() => setMarkingAllRead(false));
  };

  // From the inbox, Home and DMs lead back to the conversations.
  const select = (next: Destination) => () => {
    setDestination(next);

    if (onActivity) {
      void navigate({ to: "/" });
    }
  };

  return (
    <nav className="rail" aria-label="Destinations">
      <WorkspaceTile name={accountName} logoUrl={logoUrl} stillUrl={logoStillUrl} />
      <span className="rail-divider" aria-hidden="true" />
      <RailItem
        label="Home"
        active={!onActivity && destination === "home"}
        unread={unreadRooms > 0}
        count={mentions - directUnread}
        onSelect={select("home")}
      >
        <Icon name="home" size={20} />
      </RailItem>
      <RailItem
        label="DMs"
        active={!onActivity && destination === "dms"}
        unread={directUnread > 0}
        count={directUnread}
        onSelect={select("dms")}
      >
        <Icon name="dms" size={20} />
      </RailItem>
      <RailItem
        label="Activity"
        active={onActivity}
        unread={activityUnread > 0}
        count={activityUnread}
        onSelect={() => void navigate({ to: "/activity" })}
        onMenu={openActivityMenu}
      >
        <Icon name="inbox" size={20} />
      </RailItem>
      <YouTab />
      {activityMenu === null ? null : (
        <PointMenu
          key={activityMenu.id}
          request={activityMenu}
          label="Activity options"
          onClosed={(id) => setActivityMenu((current) => (current?.id === id ? null : current))}
        >
          <MenuItem
            icon="check-check"
            disabled={!canMarkAllRead || markingAllRead}
            {...(canMarkAllRead ? {} : { detail: "All caught up" })}
            onSelect={markAllActivityRead}
          >
            Mark all as read
          </MenuItem>
        </PointMenu>
      )}
    </nav>
  );
}
