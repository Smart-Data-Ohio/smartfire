import { useEffect, useState } from "react";
import type { RoomFormStageRole } from "../../gen/RoomFormStageRole.ts";
import type { RoomKind } from "../../gen/RoomKind.ts";
import type { State } from "../../store/state.ts";
import { store, useStore } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { toast } from "../../ui/toast-store.ts";
import { useLeaveRoom } from "../directs/direct-commands.ts";
import { directFacts } from "../directs/direct-facts.ts";
import { leaveNoun, roomLabel } from "./room-forms.ts";

interface LeaveRoomDialogProps {
  readonly roomId: number;
  readonly kind: RoomKind;
  readonly displayName: string;
  /**
   * How many people are in the room, the viewer included; read from the store when left out.
   * A public channel's copy doesn't use it.
   */
  readonly memberCount?: number | null;
  /** A stage's roles as its settings loaded them; read from the store's roster when left out. */
  readonly stageRoles?: readonly RoomFormStageRole[];
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  /** The dialog has finished closing: the host can stop rendering it. */
  readonly onExited?: () => void;
}

/** What the confirmation says and does, by kind of room. */
interface LeaveCopy {
  readonly title: string;
  readonly description: string;
  readonly confirm: string;
  /** The room as the toasts name it. */
  readonly label: string;
}

/**
 * Whether the viewer is a stage's only host, whose leaving ends any live stage and makes someone
 * else the host (`stage::host_departed`). `null` when the client can't tell.
 */
type Hosting = "sole" | "not-sole" | null;

function viewerIdOf(state: State): number | null {
  return state.me?.user.id ?? state.boot?.user.id ?? null;
}

/**
 * The room's size as the client knows it: the header's member count, else, for a DM, the sidebar
 * row's other members plus the viewer (a group everyone else left lists only the viewer). Other
 * rows don't list their members.
 */
function knownMemberCount(state: State, roomId: number, kind: RoomKind): number | null {
  const detail = state.rooms[roomId]?.detail;

  if (detail !== undefined && detail !== null) {
    return detail.memberCount;
  }

  if (kind === "stage") {
    const stageMembers = state.stages[roomId]?.members;

    if (stageMembers !== undefined) {
      return stageMembers.length;
    }
  }

  const row = state.sidebar.rows[roomId];

  if (kind !== "direct" || row === undefined) {
    return null;
  }

  const viewerId = viewerIdOf(state);

  return row.directMemberIds.filter((id) => id !== viewerId).length + 1;
}

function hostingOf(roles: readonly RoomFormStageRole[], viewerId: number | null): Hosting {
  const hosts = roles.filter((entry) => entry.role === "host");

  return hosts.length === 1 && hosts[0]?.userId === viewerId ? "sole" : "not-sole";
}

/** The stage's roster when it's loaded, else the viewer's own role (only a host can be the last). */
function knownHosting(state: State, roomId: number): Hosting {
  const roster = state.stages[roomId]?.members;

  if (roster !== undefined) {
    return hostingOf(roster, viewerIdOf(state));
  }

  const role = state.rooms[roomId]?.detail?.membership.stageRole;

  return role === undefined || role === "host" ? null : "not-sole";
}

/**
 * Whether the DM is still a group as the store knows it (`null` once the store has neither its
 * detail nor its row, as after leaving it).
 */
function groupCapable(state: State, roomId: number): boolean | null {
  const source = state.rooms[roomId]?.detail ?? state.sidebar.rows[roomId] ?? null;

  return directFacts(source)?.groupCapable ?? null;
}

function groupConsequence(memberCount: number | null): string {
  return memberCount !== null && memberCount <= 1
    ? "You're the last person in this group. Leaving permanently deletes the conversation and its messages."
    : "You'll stop receiving messages here, and the group will see that you left. Someone in the group can add you back later; if everyone leaves, the conversation is permanently deleted.";
}

interface RoomFacts {
  readonly kind: Exclude<RoomKind, "direct">;
  readonly memberCount: number | null;
  readonly hosting: Hosting;
}

function stageNote(hosting: Hosting): string | null {
  if (hosting === "sole") {
    return "You're its only host, so leaving ends any live stage and makes another member the host.";
  }

  return hosting === null
    ? "If you're its only host, leaving ends any live stage and makes another member the host."
    : null;
}

/**
 * What leaving a room that isn't a DM does: only a public channel can be joined again unasked,
 * and only another member can add someone back to the others.
 */
function roomConsequence({ kind, memberCount, hosting }: RoomFacts): string {
  if (kind === "open") {
    return "You'll stop receiving messages here. Because this is a public channel, you can rejoin anytime from Browse channels.";
  }

  const noun = kind === "closed" ? "private channel" : leaveNoun(kind);

  if (memberCount !== null && memberCount <= 1) {
    return `You're the last member of this ${noun}. If you leave, it stays empty and nobody can open its settings to add anyone back.`;
  }

  const lines = [`You'll lose access to this ${noun} until someone adds you back.`];

  if (memberCount === null) {
    lines.push("If you're the last member, nobody will be able to add anyone back.");
  }

  const note = kind === "stage" ? stageNote(hosting) : null;

  if (note !== null) {
    lines.push(note);
  }

  return lines.join(" ");
}

function leaveCopy(
  kind: RoomKind,
  displayName: string,
  memberCount: number | null,
  hosting: Hosting,
): LeaveCopy {
  if (kind === "direct") {
    return {
      title: `Leave ${displayName}?`,
      description: groupConsequence(memberCount),
      confirm: "Leave group",
      label: displayName,
    };
  }

  const noun = leaveNoun(kind);
  const label = roomLabel(kind, displayName);

  return {
    title: `Leave ${label}?`,
    description: roomConsequence({ kind, memberCount, hosting }),
    confirm: `Leave ${noun}`,
    label,
  };
}

/**
 * "Leave #general?": what leaving the room does, Cancel focused first. Leaving a group DM can
 * delete it (the last person out); any other room stays for everyone else. A group DM that stops
 * being one while this is open (a three-person group down to a pair) closes it instead.
 */
export default function LeaveRoomDialog({
  roomId,
  kind,
  displayName,
  memberCount,
  stageRoles,
  open,
  onOpenChange,
  onExited,
}: LeaveRoomDialogProps) {
  const known = useStore((state) => knownMemberCount(state, roomId, kind));
  const viewerId = useStore(viewerIdOf);

  const knownHost = useStore((state) =>
    kind === "stage" && stageRoles === undefined ? knownHosting(state, roomId) : null,
  );

  const stillGroup = useStore((state) => (kind === "direct" ? groupCapable(state, roomId) : null));
  const leaveRoom = useLeaveRoom();
  const [busy, setBusy] = useState(false);
  const count = memberCount === undefined ? known : memberCount;
  const hosting = stageRoles === undefined ? knownHost : hostingOf(stageRoles, viewerId);
  // Leaving clears the room from the store before the reply lands and as the dialog fades: keep
  // the copy it showed.
  const [latched, setLatched] = useState({ count, hosting });

  if (open && !busy && (latched.count !== count || latched.hosting !== hosting)) {
    setLatched({ count, hosting });
  }

  const lostGroup = stillGroup === false;

  useEffect(() => {
    if (open && lostGroup && !busy) {
      onOpenChange(false);
    }
  }, [open, lostGroup, busy, onOpenChange]);

  const copy = leaveCopy(kind, displayName, latched.count, latched.hosting);

  const changeOpen = (next: boolean) => {
    if (!next && busy) {
      return;
    }

    onOpenChange(next);
  };

  const leave = () => {
    if (busy) {
      return;
    }

    if (kind === "direct" && groupCapable(store.getState(), roomId) === false) {
      onOpenChange(false);

      return;
    }

    setBusy(true);
    actions.rooms.leave(roomId).then(
      (result) => {
        setBusy(false);
        onOpenChange(false);
        leaveRoom(roomId);
        toast({
          title: result.deleted ? `Left and deleted ${copy.label}` : `Left ${copy.label}`,
        });
      },
      (error: Error) => {
        setBusy(false);
        toast({
          title: `Couldn't leave ${copy.label}`,
          description: error.message,
          tone: "danger",
        });
      },
    );
  };

  return (
    <Dialog
      open={open}
      onOpenChange={changeOpen}
      {...(onExited === undefined ? {} : { onExited })}
      role="alertdialog"
      size="sm"
      title={copy.title}
      description={copy.description}
      footer={
        <>
          <Button
            variant="secondary"
            disabled={busy}
            onClick={() => changeOpen(false)}
            data-autofocus
          >
            Cancel
          </Button>
          <Button
            variant="danger"
            icon="log-out"
            loading={busy}
            loadingLabel="Leaving"
            onClick={leave}
          >
            {copy.confirm}
          </Button>
        </>
      }
    />
  );
}
