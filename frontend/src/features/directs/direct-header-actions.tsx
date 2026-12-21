import { type ReactNode, Suspense, useState } from "react";
import { lazyForUpdate as lazy } from "../../service-worker/lazy.ts";
import { useStore } from "../../store/store.ts";
import { IconButton } from "../../ui/icon-button.tsx";
import type { IconName } from "../../ui/icons/icon.tsx";
import { Menu, MenuItem } from "../../ui/menu.tsx";
import { reopenDirectConversation, useCloseDirect } from "./direct-commands.ts";
import { useDirectFacts } from "./direct-facts.ts";
import { useNoteToSelf, viewerIdOf } from "./note-to-self.ts";

const AddPeopleDialog = lazy(() => import("./add-people-dialog.tsx"));

const AgentAccessDialog = lazy(() => import("./agent-access-dialog.tsx"));

const RenameDirectDialog = lazy(() => import("./rename-direct-dialog.tsx"));

const LeaveRoomDialog = lazy(() => import("../rooms/leave-room-dialog.tsx"));

type HeaderDialog = "add" | "rename" | "access" | "leave";

export interface DirectAction {
  readonly key: HeaderDialog | "close" | "reopen";
  readonly icon: IconName;
  readonly label: string;
  /**
   * "people" changes who is in it or what it's called (header buttons on wide screens);
   * "conversation" closes, reopens or leaves it (the header's ⋯ menu).
   */
  readonly group: "people" | "conversation";
  readonly danger?: boolean;
  readonly onSelect: () => void;
}

interface DirectActions {
  /** What the DM offers: header buttons on wide screens, menu items or rows on phones. */
  readonly actions: readonly DirectAction[];
  /** The dialogs the actions open; render them where they outlive a closing menu. */
  readonly dialogs: ReactNode;
}

/**
 * A DM's actions: "Add people" (a one-to-one becomes a new group DM, a group grows in place),
 * for a group DM "Rename", then "Agent access" in human DMs, "Close conversation" while it
 * is in the sidebar ("Show in sidebar" once closed) and, for a group DM, "Leave group".
 * Dialogs load on first use. A note-to-self has none of them.
 */
export function useDirectActions(roomId: number): DirectActions {
  const facts = useDirectFacts(roomId);
  const self = useNoteToSelf(roomId);
  const viewerId = useStore(viewerIdOf);

  const hasBot = useStore((state) =>
    facts?.memberIds.some((id) => state.users[id]?.role === "bot"),
  );

  const inSidebar = useStore((state) => state.sidebar.rows[roomId] !== undefined);
  const sidebarReady = useStore((state) => state.sidebar.status === "ready");
  const closeDirect = useCloseDirect();
  const [open, setOpen] = useState<HeaderDialog | null>(null);
  const [seen, setSeen] = useState<ReadonlySet<HeaderDialog>>(new Set());
  const [openFor, setOpenFor] = useState(roomId);

  // Another conversation: whatever was open here closes rather than carrying over.
  if (openFor !== roomId) {
    setOpenFor(roomId);
    setOpen(null);
  }

  if (open !== null && !seen.has(open)) {
    setSeen(new Set([...seen, open]));
  }

  if (facts === null || self) {
    return { actions: [], dialogs: null };
  }

  const { groupCapable, displayName } = facts;
  const humanConversation = !hasBot && facts.memberIds.some((id) => id !== viewerId);

  const close = (dialog: HeaderDialog) => (next: boolean) => {
    if (!next) {
      setOpen((current) => (current === dialog ? null : current));
    }
  };

  const add: DirectAction = {
    key: "add",
    icon: "user-plus",
    label: "Add people",
    group: "people",
    onSelect: () => setOpen("add"),
  };

  const rename: DirectAction = {
    key: "rename",
    icon: "pencil",
    label: "Rename conversation",
    group: "people",
    onSelect: () => setOpen("rename"),
  };

  const closeConversation: DirectAction = {
    key: "close",
    icon: "x",
    label: "Close conversation",
    group: "conversation",
    onSelect: () => closeDirect(roomId, displayName),
  };

  const access: DirectAction = {
    key: "access",
    icon: "bot",
    label: "Agent access",
    group: "conversation",
    onSelect: () => setOpen("access"),
  };

  const showInSidebar: DirectAction = {
    key: "reopen",
    icon: "eye",
    label: "Show in sidebar",
    group: "conversation",
    onSelect: () => reopenDirectConversation(roomId, displayName),
  };

  const leave: DirectAction = {
    key: "leave",
    icon: "log-out",
    label: "Leave group",
    group: "conversation",
    danger: true,
    onSelect: () => setOpen("leave"),
  };

  // Until the sidebar has loaded, a missing row says nothing about whether it's closed.
  const visibility = inSidebar ? [closeConversation] : sidebarReady ? [showInSidebar] : [];

  return {
    actions: [
      add,
      ...(groupCapable ? [rename] : []),
      ...(humanConversation ? [access] : []),
      ...visibility,
      ...(groupCapable ? [leave] : []),
    ],
    dialogs: (
      <>
        <Suspense fallback={null}>
          {seen.has("add") ? (
            <AddPeopleDialog
              key={roomId}
              roomId={roomId}
              open={open === "add"}
              onOpenChange={close("add")}
            />
          ) : null}
        </Suspense>
        <Suspense fallback={null}>
          {seen.has("access") && humanConversation ? (
            <AgentAccessDialog
              key={`${roomId}:${viewerId}:${facts.memberIds.join(",")}`}
              roomId={roomId}
              open={open === "access"}
              onOpenChange={close("access")}
            />
          ) : null}
        </Suspense>
        <Suspense fallback={null}>
          {seen.has("rename") && groupCapable ? (
            <RenameDirectDialog
              key={roomId}
              roomId={roomId}
              open={open === "rename"}
              onOpenChange={close("rename")}
            />
          ) : null}
        </Suspense>
        <Suspense fallback={null}>
          {/* It closes itself if the group stops being one, so it isn't gated on that. */}
          {seen.has("leave") ? (
            <LeaveRoomDialog
              key={roomId}
              roomId={roomId}
              kind="direct"
              displayName={displayName}
              open={open === "leave"}
              onOpenChange={close("leave")}
            />
          ) : null}
        </Suspense>
      </>
    ),
  };
}

/** A DM's actions as a menu's items, the destructive ones in the danger tone. */
export function DirectActionItems({ actions }: { readonly actions: readonly DirectAction[] }) {
  return actions.map((action) => (
    <MenuItem
      key={action.key}
      icon={action.icon}
      tone={action.danger === true ? "danger" : undefined}
      onSelect={action.onSelect}
    >
      {action.label}
    </MenuItem>
  ));
}

/**
 * A DM's header actions on wide screens: an icon button per people action, and a ⋯ menu for
 * closing or leaving it, so neither is a stray click on a bare toolbar icon.
 */
export function DirectHeaderActions({ roomId }: { readonly roomId: number }) {
  const { actions, dialogs } = useDirectActions(roomId);
  const conversation = actions.filter((action) => action.group === "conversation");

  return (
    <>
      {actions
        .filter((action) => action.group === "people")
        .map((action) => (
          <IconButton
            key={action.key}
            icon={action.icon}
            label={action.label}
            tooltipPlacement="bottom"
            onClick={action.onSelect}
          />
        ))}
      {conversation.length === 0 ? null : (
        <Menu
          label="Conversation options"
          placement="bottom-end"
          trigger={(props) => (
            <IconButton
              {...props}
              icon="more"
              label="Conversation options"
              tooltipPlacement="bottom"
            />
          )}
        >
          <DirectActionItems actions={conversation} />
        </Menu>
      )}
      {dialogs}
    </>
  );
}
