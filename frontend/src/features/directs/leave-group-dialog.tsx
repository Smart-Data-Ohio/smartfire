import { useState } from "react";
import type { State } from "../../store/state.ts";
import { useStore } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { toast } from "../../ui/toast-store.ts";
import { useLeaveRoom } from "./direct-commands.ts";

interface LeaveGroupDialogProps {
  readonly roomId: number;
  readonly displayName: string;
  /** How many people are in the group, the viewer included; read from the store when left out. */
  readonly memberCount?: number | null;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly onLeft?: () => void;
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

function consequence(memberCount: number | null): string {
  return memberCount !== null && memberCount <= 1
    ? "You're the last person in this group. Leaving permanently deletes the conversation and its messages."
    : "You'll stop receiving messages here, and the group will see that you left. Someone in the group can add you back later.";
}

/** "Leave Launch crew?": what leaving does, Cancel focused first. */
export default function LeaveGroupDialog({
  roomId,
  displayName,
  memberCount,
  open,
  onOpenChange,
  onLeft,
}: LeaveGroupDialogProps) {
  const known = useStore((state) => knownMemberCount(state, roomId));
  const leaveRoom = useLeaveRoom();
  const [busy, setBusy] = useState(false);

  const leave = () => {
    if (busy) {
      return;
    }

    setBusy(true);
    actions.rooms.leaveDirect(roomId).then(
      (result) => {
        setBusy(false);
        onOpenChange(false);
        leaveRoom(roomId);
        onLeft?.();
        toast({
          title: result.deleted ? `Left and deleted ${displayName}` : `Left ${displayName}`,
        });
      },
      (error: Error) => {
        setBusy(false);
        toast({
          title: `Couldn't leave ${displayName}`,
          description: error.message,
          tone: "danger",
        });
      },
    );
  };

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      role="alertdialog"
      size="sm"
      title={`Leave ${displayName}?`}
      description={consequence(memberCount === undefined ? known : memberCount)}
      footer={
        <>
          <Button variant="secondary" onClick={() => onOpenChange(false)} data-autofocus>
            Cancel
          </Button>
          <Button
            variant="danger"
            icon="log-out"
            loading={busy}
            loadingLabel="Leaving"
            onClick={leave}
          >
            Leave group
          </Button>
        </>
      }
    />
  );
}
