/**
 * Closing a DM and putting it back, as the sidebar, the header and the details pane call them:
 * each runs the action, animates the sidebar, and turns a refusal into a toast.
 */
import { useNavigate, useRouter } from "@tanstack/react-router";
import { directs } from "../../sync/directs.ts";
import { toast } from "../../ui/toast-store.ts";
import { beforeOrganizeChange } from "../sidebar/organize-commands.ts";

/** Whether `pathname` is the room or any page under it (a thread, its settings). */
export function onRoomPath(pathname: string, roomId: number): boolean {
  return new RegExp(`/r/${roomId}(/|$)`).test(pathname);
}

/**
 * Closes a DM for the viewer: its row leaves the sidebar, `leave` runs (the caller takes the
 * viewer off the conversation), and a toast offers Undo. A new message brings it back anyway.
 */
export function closeDirectConversation(
  roomId: number,
  displayName: string,
  leave: () => void = () => {},
): void {
  beforeOrganizeChange();

  directs.close(roomId).then(
    (closed) => {
      if (!closed) {
        return;
      }

      leave();
      toast({
        title: `Closed ${displayName}`,
        description: "New messages will bring it back.",
        action: { label: "Undo", onClick: () => reopenDirectConversation(roomId, displayName) },
      });
    },
    (error: Error) => {
      toast({ title: `Couldn't close ${displayName}`, description: error.message, tone: "danger" });
    },
  );
}

/** Puts a closed DM back in the sidebar. */
export function reopenDirectConversation(roomId: number, displayName: string): void {
  beforeOrganizeChange();

  directs.reopen(roomId).catch((error: Error) => {
    toast({ title: `Couldn't reopen ${displayName}`, description: error.message, tone: "danger" });
  });
}

/**
 * A function that takes the viewer home when they are on `roomId` (or a page under it) right
 * then; replacing the entry keeps Back from stepping into the conversation they put away.
 */
export function useLeaveRoom(): (roomId: number) => void {
  const router = useRouter();
  const navigate = useNavigate();

  return (roomId) => {
    if (onRoomPath(currentPath(router), roomId)) {
      void navigate({ to: "/", replace: true });
    }
  };
}

/**
 * Where the router is at the moment of asking. A function of its own, so the React Compiler
 * memoizes on the router rather than reading its location while rendering.
 */
function currentPath(router: ReturnType<typeof useRouter>): string {
  return router.state.location.pathname;
}

/** `closeDirectConversation`, taking the viewer home when they are on the conversation. */
export function useCloseDirect(): (roomId: number, displayName: string) => void {
  const leaveRoom = useLeaveRoom();

  return (roomId, displayName) =>
    closeDirectConversation(roomId, displayName, () => leaveRoom(roomId));
}
