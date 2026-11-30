import { useEffect, useState } from "react";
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
   * How many people are in a group DM, the viewer included; read from the store when left out.
   * Only a group DM's copy uses it.
   */
  readonly memberCount?: number | null;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  /** The dialog has finished closing: the host can stop rendering it. */
  readonly onExited?: () => void;
  readonly onLeft?: () => void;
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
 * The group's size as the client knows it: the header's member count, else the sidebar row's
 * other members plus the viewer (a group everyone else left lists only the viewer).
 */
function knownMemberCount(state: State, roomId: number): number | null {
  const detail = state.rooms[roomId]?.detail;

  if (detail !== undefined && detail !== null) {
    return detail.memberCount;
  }

  const row = state.sidebar.rows[roomId];
  const viewerId = state.me?.user.id ?? state.boot?.user.id ?? null;

  return row === undefined ? null : row.directMemberIds.filter((id) => id !== viewerId).length + 1;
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

/** What leaving a room that isn't a DM does: only a public channel can be joined again unasked. */
function roomConsequence(kind: Exclude<RoomKind, "direct">, noun: string): string {
  if (kind === "open") {
    return "You'll stop receiving messages here. Because this is a public channel, you can rejoin anytime from Browse channels.";
  }

  if (kind === "closed") {
    return "You'll lose access to this private channel until someone adds you back.";
  }

  return `You'll lose access to this ${noun} until someone adds you back.`;
}

function leaveCopy(kind: RoomKind, displayName: string, memberCount: number | null): LeaveCopy {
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
    description: roomConsequence(kind, noun),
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
  open,
  onOpenChange,
  onExited,
  onLeft,
}: LeaveRoomDialogProps) {
  const known = useStore((state) => knownMemberCount(state, roomId));
  const stillGroup = useStore((state) => (kind === "direct" ? groupCapable(state, roomId) : null));
  const leaveRoom = useLeaveRoom();
  const [busy, setBusy] = useState(false);
  const count = memberCount === undefined ? known : memberCount;
  // Leaving clears the room from the store before the reply lands and as the dialog fades: keep
  // the copy it showed.
  const [latchedCount, setLatchedCount] = useState(count);

  if (open && !busy && latchedCount !== count) {
    setLatchedCount(count);
  }

  const lostGroup = stillGroup === false;

  useEffect(() => {
    if (open && lostGroup && !busy) {
      onOpenChange(false);
    }
  }, [open, lostGroup, busy, onOpenChange]);

  const copy = leaveCopy(kind, displayName, latchedCount);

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
        onLeft?.();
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
