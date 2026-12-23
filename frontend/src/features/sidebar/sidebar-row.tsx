import { Link, useNavigate } from "@tanstack/react-router";
import {
  createContext,
  type KeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  use,
  useState,
} from "react";
import { afterRelease, useLongPress } from "../../lib/menu-long-press.ts";
import { formatFull, formatListTime } from "../../lib/time.ts";
import type { SidebarRow as Row } from "../../store/model.ts";
import { useStore } from "../../store/store.ts";
import { directs } from "../../sync/directs.ts";
import { AgentThinking } from "../../ui/agent-thinking.tsx";
import { Badge } from "../../ui/badge.tsx";
import { IconButton } from "../../ui/icon-button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { toast } from "../../ui/toast-store.ts";
import { useCloseDirect } from "../directs/direct-commands.ts";
import {
  isNoteToSelf,
  NOTE_TO_SELF_PLACEHOLDER,
  useViewerName,
  withYou,
} from "../directs/note-to-self.ts";
import { YouLabel } from "../directs/you-label.tsx";
import { JoinPill } from "../huddle/call-alerts.tsx";
import { CallMark, VoiceParticipants } from "../huddle/voice-participants.tsx";
import { useViewerId } from "../messages/use-message.ts";
import { isAgent, useIgnored, useUser } from "../people/people.ts";
import { UserAvatar } from "../people/user-avatar.tsx";
import { RoomGlyph } from "../rooms/room-glyph.tsx";
import { GroupAvatars } from "./group-avatars.tsx";
import { notificationLabel, rowPillCount, rowState, rowUnread } from "./sections.ts";

/** What a row can ask of the sidebar: drag it, or open its menu somewhere. */
export interface RowActions {
  /** The id of the hint every row is described by (how to move it, how to open its menu). */
  readonly hintId: string | undefined;
  readonly onPointerDown: (event: ReactPointerEvent<HTMLElement>, row: Row) => void;
  readonly onKeyDown: (event: KeyboardEvent<HTMLElement>, row: Row) => void;
  readonly onBlur: () => void;
  /** Opens the row's menu at a viewport point (a right click, a long press). */
  readonly openMenuAt: (row: Row, x: number, y: number) => void;
  /** Opens it from an element (the "⋯" button, or the row itself for Shift+F10). */
  readonly openMenuFrom: (row: Row, element: HTMLElement, keyboard: boolean) => void;
  /** The room whose menu is open, if any: its "⋯" button reports itself expanded. */
  readonly menuRoomId: number | null;
}

const noop = () => {};

export const RowActionsContext = createContext<RowActions>({
  hintId: undefined,
  onPointerDown: noop,
  onKeyDown: noop,
  onBlur: noop,
  openMenuAt: noop,
  openMenuFrom: noop,
  menuRoomId: null,
});

/** Whether someone (other than the viewer) is typing in the room right now. */
function useSomeoneTyping(roomId: number): number | null {
  return useStore((state) => {
    const typists = state.typing[`room:${roomId}`];

    if (typists === undefined) {
      return null;
    }

    const first = Object.keys(typists)[0];

    return first === undefined ? null : Number(first);
  });
}

function DirectGlyph({ row }: { readonly row: Row }) {
  const otherId = row.directMemberIds[0];
  const typistId = useSomeoneTyping(row.room.id);
  const typist = useUser(typistId ?? undefined);

  if (typistId !== null && isAgent(typist)) {
    return (
      <span className="sidebar-row-glyph">
        <AgentThinking
          size={20}
          state="composing"
          label={`${typist?.name ?? "Agent"} is replying`}
        />
      </span>
    );
  }

  if (row.directMemberIds.length > 1) {
    return (
      <span className="sidebar-row-glyph">
        <GroupAvatars ids={row.directMemberIds} size={20} />
      </span>
    );
  }

  return (
    <span className="sidebar-row-glyph">
      {otherId === undefined ? null : <UserAvatar userId={otherId} size={20} presence decorative />}
    </span>
  );
}

/** The row's leading glyph: a person (or two) for direct messages, the room kind's icon else. */
export function RowGlyph({ row }: { readonly row: Row }) {
  return row.room.kind === "direct" ? (
    <DirectGlyph row={row} />
  ) : (
    <span className="sidebar-row-glyph">
      <RoomGlyph
        kind={row.room.kind}
        iconName={row.room.iconName}
        size={16}
        className="sidebar-row-icon"
      />
    </span>
  );
}

type LastMessage = NonNullable<Row["lastMessage"]>;

/**
 * A direct row's name over its newest message, with that message's time: the phone list's two
 * lines. On wider screens the wrappers dissolve and only the name shows, as on every other row.
 */
function PreviewedName({ row, last }: { readonly row: Row; readonly last: LastMessage }) {
  const viewerId = useViewerId();
  const creator = useUser(last.creatorId);
  const ignored = useIgnored(last.creatorId, last.ignored);
  const group = row.directMemberIds.length > 1;

  // In your note-to-self every message of yours goes unnamed: no "You:" before each. An agent
  // can write in a DM it isn't a member of, and is always named.
  const mine = last.creatorId === viewerId;
  const outsider = !mine && !row.directMemberIds.includes(last.creatorId);

  const who = mine
    ? isNoteToSelf(row)
      ? undefined
      : "You"
    : outsider
      ? creator?.name
      : group
        ? creator?.name.split(" ")[0]
        : undefined;

  return (
    <span className="sidebar-row-text">
      <span className="sidebar-row-line">
        <RowName row={row} />
        <time
          className="sidebar-row-time"
          dateTime={last.createdAt}
          title={formatFull(last.createdAt)}
        >
          {formatListTime(last.createdAt, Date.now())}
        </time>
      </span>
      <span className="sidebar-row-preview">
        {ignored ? (
          "Message from someone you ignore"
        ) : (
          <>
            {who === undefined ? null : `${who}: `}
            {last.excerpt}
          </>
        )}
      </span>
    </span>
  );
}

/** Your name with a muted "(you)": your note-to-self's label. */
function YouName({ name }: { readonly name: string | null }) {
  return (
    <span className="sidebar-row-name" title={withYou(name)}>
      <YouLabel name={name} tagClassName="sidebar-row-tag" />
    </span>
  );
}

/** The row's name: its label, or your own name with "(you)" for your note-to-self. */
function RowName({ row }: { readonly row: Row }) {
  const viewerName = useViewerName();

  return isNoteToSelf(row) ? (
    <YouName name={viewerName ?? row.sidebarDisplayName} />
  ) : (
    <span className="sidebar-row-name" title={row.sidebarDisplayName}>
      {row.sidebarDisplayName}
    </span>
  );
}

/** What a row's accessible names call it: "Your Name (you)" for your note-to-self. */
function useRowLabel(row: Row): string {
  const viewerName = useViewerName();

  return isNoteToSelf(row) ? withYou(viewerName ?? row.sidebarDisplayName) : row.sidebarDisplayName;
}

/**
 * Your note-to-self before it exists, first in Direct messages: it looks like its row will, and
 * opening it creates the room (the server keeps no empty one for people who never use it).
 */
export function NoteToSelfOffer({ preview = false }: { readonly preview?: boolean }) {
  const navigate = useNavigate();
  const viewerId = useViewerId();
  const viewerName = useViewerName();
  const [busy, setBusy] = useState(false);

  if (viewerId === null) {
    return null;
  }

  const open = () => {
    if (busy) {
      return;
    }

    setBusy(true);
    directs.create([]).then(
      (row) => {
        setBusy(false);
        void navigate({ to: "/r/$roomId", params: { roomId: row.room.id } });
      },
      (error: Error) => {
        setBusy(false);
        toast({
          title: "Couldn't open your notes",
          description: error.message,
          tone: "danger",
        });
      },
    );
  };

  return (
    <li className="sidebar-row-item" data-note-to-self-offer>
      <button
        type="button"
        className="sidebar-row"
        data-preview={preview || undefined}
        aria-busy={busy || undefined}
        onClick={open}
      >
        <span className="sidebar-row-glyph">
          <UserAvatar userId={viewerId} size={20} presence decorative />
        </span>
        {preview ? (
          <span className="sidebar-row-text">
            <span className="sidebar-row-line">
              <YouName name={viewerName} />
            </span>
            <span className="sidebar-row-preview">{NOTE_TO_SELF_PLACEHOLDER}</span>
          </span>
        ) : (
          <YouName name={viewerName} />
        )}
      </button>
    </li>
  );
}

/** Where a drop line shows on this row while something is dragged over its list. */
export type DropEdge = "before" | "after";

interface SidebarRowProps {
  readonly row: Row;
  readonly selected: boolean;
  /** In its section's own list (not the peek under a folded heading): it moves with FLIP. */
  readonly main?: boolean;
  readonly dropEdge?: DropEdge | undefined;
  /** This is the row being dragged. */
  readonly dragging?: boolean;
  /** Show a direct row's newest message under its name (the phone's DMs tab). */
  readonly preview?: boolean;
}

/**
 * One conversation in the sidebar. Unread rows are bold with a nub, muted rows faint, and what
 * would have notified you under classic's rules carries a red count that pops in
 * (`rowPillCount`); the selected row is tinted. A right
 * click, a long press, the "⋯" button or Shift+F10 opens its menu; a DM's hover "×" closes it. It
 * can be dragged, by pointer or with Space and the arrows.
 */
export function SidebarRow({
  row,
  selected,
  main = false,
  dropEdge,
  dragging = false,
  preview = false,
}: SidebarRowProps) {
  const actions = use(RowActionsContext);
  // A long press on touch screens opens the menu (and the tap it ends in doesn't navigate).
  const longPress = useLongPress((x, y) => actions.openMenuAt(row, x, y));
  const { room, membership } = row;
  const muted = membership.involvement === "muted";
  const pill = rowPillCount(row);
  const state = rowState(row, selected);
  const last = preview && room.kind === "direct" ? row.lastMessage : undefined;
  const label = useRowLabel(row);
  const closeDirect = useCloseDirect();
  // A DM closes from its row; your note-to-self is always there.
  const closable = room.kind === "direct" && !isNoteToSelf(row);

  return (
    <li
      className="sidebar-row-item"
      data-closable={closable || undefined}
      data-room-id={room.id}
      data-flip={main ? `room-${room.id}` : undefined}
      data-drop-edge={dropEdge}
      data-dragging={dragging || undefined}
    >
      <Link
        to="/r/$roomId"
        params={{ roomId: room.id }}
        className="sidebar-row"
        data-state={state ?? undefined}
        data-muted={(muted && state === "unread") || undefined}
        data-preview={last === undefined ? undefined : true}
        data-drag-handle={`room-${room.id}`}
        aria-current={selected ? "page" : undefined}
        aria-describedby={actions.hintId}
        draggable={false}
        preload={false}
        onPointerDown={(event) => {
          longPress.start(event);
          actions.onPointerDown(event, row);
        }}
        onDragStart={(event) => event.preventDefault()}
        onPointerMove={longPress.move}
        onPointerUp={longPress.cancel}
        onPointerCancel={longPress.cancel}
        onClick={(event) => {
          if (longPress.fired()) {
            event.preventDefault();
          }
        }}
        onContextMenu={(event) => {
          event.preventDefault();

          if (longPress.claim() || longPress.fired()) {
            return;
          }

          const element = event.currentTarget;
          const { clientX, clientY } = event;

          // A keyboard's menu key fires contextmenu at (0, 0): hang the menu from the row.
          if (clientX === 0 && clientY === 0) {
            actions.openMenuFrom(row, element, true);

            return;
          }

          afterRelease(event.buttons !== 0, () => actions.openMenuAt(row, clientX, clientY));
        }}
        onKeyDown={(event) => {
          if ((event.key === "F10" && event.shiftKey) || event.key === "ContextMenu") {
            event.preventDefault();
            actions.openMenuFrom(row, event.currentTarget, true);

            return;
          }

          actions.onKeyDown(event, row);
        }}
        onBlur={actions.onBlur}
      >
        <RowGlyph row={row} />
        {last === undefined ? <RowName row={row} /> : <PreviewedName row={row} last={last} />}
        {state === "unread" || (selected && rowUnread(row)) ? (
          <span className="visually-hidden">, unread</span>
        ) : null}
        {muted ? <Icon name="bell-off" size={14} className="sidebar-row-muted" /> : null}
        <CallMark roomId={room.id} />
        <Badge count={pill} tone="danger" label={`, ${notificationLabel(pill)}`} />
      </Link>
      <span className="sidebar-row-actions">
        {closable ? (
          <IconButton
            icon="x"
            label={`Close ${label}`}
            size="sm"
            tabIndex={-1}
            tooltipPlacement="right"
            className="sidebar-row-close"
            onClick={() => closeDirect(room.id, label)}
          />
        ) : null}
        <IconButton
          icon="more"
          label={`${label} options`}
          size="sm"
          tabIndex={-1}
          aria-haspopup="menu"
          aria-expanded={actions.menuRoomId === room.id}
          tooltipPlacement="right"
          className="sidebar-row-more"
          onClick={(event) => actions.openMenuFrom(row, event.currentTarget, event.detail === 0)}
        />
      </span>
      {room.kind === "voice" || room.kind === "stage" ? (
        <VoiceParticipants roomId={room.id} />
      ) : null}
      <JoinPill roomId={room.id} />
    </li>
  );
}
