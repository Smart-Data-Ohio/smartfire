import { useNavigate, useSearch } from "@tanstack/react-router";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import type { SharedSummary } from "../../gen/SharedSummary.ts";
import type { SpinOffItem } from "../../gen/SpinOffItem.ts";
import type { ThreadPermissions } from "../../store/model.ts";
import { useStore } from "../../store/store.ts";
import { THREAD_ACCESS_LOST } from "../../store/threads.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { IconButton } from "../../ui/icon-button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { Menu, MenuItem, MenuSeparator } from "../../ui/menu.tsx";
import { TextField } from "../../ui/text-field.tsx";
import { toast } from "../../ui/toast-store.ts";
import { Composer } from "../composer/composer.tsx";
import { PaneFrame, RoomName } from "../panes/pane-frame.tsx";
import { PaneEmpty, PaneError } from "../panes/pane-states.tsx";
import { PrivateTag, usePrivateThread } from "./private-thread.tsx";
import {
  accessRights,
  LeaveThreadDialog,
  ThreadMembersButton,
  ThreadMembersDialog,
  useThreadAccess,
} from "./thread-access.tsx";
import { THREAD_STATUS_LABEL, threadTitle } from "./thread-format.ts";
import { ThreadSpinOffsStrip } from "./thread-spin-offs-strip.tsx";
import { newSummaryKey, ThreadSummaryPanel } from "./thread-summary-panel.tsx";
import { foreignThreadHref } from "./thread-target.ts";
import { ThreadTimeline } from "./thread-timeline.tsx";
import "./threads.css";

const DELETED = "This thread was deleted.";

/** `ChannelThread::AUTO_ARCHIVE_OPTIONS`, in minutes, as the picker offers them. */
const AUTO_ARCHIVE_OPTIONS = [
  { minutes: 60, label: "1 hour" },
  { minutes: 1440, label: "1 day" },
  { minutes: 4320, label: "3 days" },
  { minutes: 10080, label: "1 week" },
] as const;

const DEFAULT_AUTO_ARCHIVE_MINUTES = 4320;

/** "1 week", for a duration the picker knows. */
function autoArchiveLabel(minutes: number): string {
  return (
    AUTO_ARCHIVE_OPTIONS.find((option) => option.minutes === minutes)?.label ?? `${minutes} minutes`
  );
}

/** The absolute URL of a thread, for "Copy link". */
export function threadLink(roomId: number, threadId: number): string {
  return new URL(`${import.meta.env.BASE_URL}r/${roomId}/t/${threadId}`, window.location.origin)
    .href;
}

function copyLink(roomId: number, threadId: number): void {
  void navigator.clipboard.writeText(threadLink(roomId, threadId)).then(
    () => toast({ title: "Link copied", tone: "success" }),
    () => toast({ title: "Couldn't copy the link", tone: "danger" }),
  );
}

/** Runs a thread write and says so when it fails. */
function attempt(write: Promise<void>, failure: string): Promise<boolean> {
  return write.then(
    () => true,
    (error: Error) => {
      toast({ title: failure, description: error.message, tone: "danger" });

      return false;
    },
  );
}

/** "# general" in the header, with "Private" and the thread's status when it isn't active. */
function ThreadSubtitle({
  roomId,
  threadId,
}: {
  readonly roomId: number;
  readonly threadId: number;
}) {
  const status = useStore((state) => state.threads[threadId]?.status ?? "active");
  const secret = usePrivateThread(threadId);

  return (
    <>
      <RoomName roomId={roomId} />
      {secret ? <PrivateTag /> : null}
      {status === "active" ? null : (
        <span className="thread-status" data-status={status}>
          <Icon name={status === "locked" ? "lock" : "archive"} size={12} />
          {THREAD_STATUS_LABEL[status]}
        </span>
      )}
    </>
  );
}

/**
 * Follow (every reply notifies) or unfollow (mentions only). Hidden while the viewer's membership
 * is unknown (a `thread.read` kept the pane's detail from placing it, and it's being asked for
 * again): "Follow" could be offered for a thread the viewer already follows.
 */
function FollowButton({ threadId }: { readonly threadId: number }) {
  const membership = useStore((state) => state.threadMemberships[threadId]);
  const [busy, setBusy] = useState(false);

  if (membership === undefined) {
    return null;
  }

  const following = membership?.involvement === "everything";

  const toggle = () => {
    setBusy(true);
    void attempt(
      actions.threads.follow(threadId, following ? "mentions" : "everything"),
      following ? "Couldn't unfollow the thread" : "Couldn't follow the thread",
    ).then(() => setBusy(false));
  };

  return (
    <Button
      variant="ghost"
      size="sm"
      icon={following ? "bell" : "bell-off"}
      className="thread-follow"
      data-following={following || undefined}
      aria-pressed={following}
      loading={busy}
      onClick={toggle}
    >
      {following ? "Following" : "Follow"}
    </Button>
  );
}

interface ThreadMenuProps {
  readonly roomId: number;
  readonly threadId: number;
  readonly permissions: ThreadPermissions | null;
  readonly onRename: () => void;
  readonly onAutoArchive: () => void;
  readonly onDelete: () => void;
  /** A private thread's member list; `null` on a public one. */
  readonly onMembers: (() => void) | null;
  /** Leaving a private thread the viewer was added to; `null` when they can't. */
  readonly onLeave: (() => void) | null;
}

/**
 * Copy link and, in a private thread, its members and leaving it; then what the viewer's
 * permissions allow: rename, set how long an idle thread stays open, close or reopen, lock or
 * unlock and delete.
 */
function ThreadMenu({
  roomId,
  threadId,
  permissions,
  onRename,
  onAutoArchive,
  onDelete,
  onMembers,
  onLeave,
}: ThreadMenuProps) {
  const status = useStore((state) => state.threads[threadId]?.status ?? "active");

  const autoArchive = useStore(
    (state) => state.threads[threadId]?.autoArchiveAfterMinutes ?? DEFAULT_AUTO_ARCHIVE_MINUTES,
  );

  const update = (body: Parameters<typeof actions.threads.update>[1], failure: string) =>
    void attempt(actions.threads.update(threadId, body), failure);

  const canClose = permissions?.canClose === true && status === "active";
  const canReopen = permissions?.canReopen === true && status === "closed";
  const canLock = permissions?.canLock === true && status !== "locked";
  const canUnlock = permissions?.canUnlock === true && status === "locked";

  const canDelete = permissions?.canDelete === true;

  const moderates =
    permissions?.canRename === true || canClose || canReopen || canLock || canUnlock || canDelete;

  return (
    <Menu
      placement="bottom-end"
      label={`Thread actions`}
      trigger={(props) => (
        <IconButton {...props} icon="more" label={`Thread actions`} tooltipPlacement="bottom" />
      )}
    >
      <MenuItem icon="link" onSelect={() => copyLink(roomId, threadId)}>
        Copy link
      </MenuItem>
      {onMembers === null ? null : (
        <MenuItem icon="users" onSelect={onMembers}>
          Members…
        </MenuItem>
      )}
      {onLeave === null ? null : (
        <MenuItem icon="user-x" tone="danger" onSelect={onLeave}>
          Leave thread…
        </MenuItem>
      )}
      {moderates ? <MenuSeparator /> : null}
      {permissions?.canRename === true ? (
        <MenuItem icon="pencil" onSelect={onRename}>
          Rename thread…
        </MenuItem>
      ) : null}
      {permissions?.canRename === true ? (
        <MenuItem icon="timer" detail={autoArchiveLabel(autoArchive)} onSelect={onAutoArchive}>
          Auto-archive after…
        </MenuItem>
      ) : null}
      {canClose ? (
        <MenuItem
          icon="archive"
          onSelect={() =>
            update(
              { name: null, autoArchiveAfterMinutes: null, status: "closed" },
              `Couldn't close the thread`,
            )
          }
        >
          Close thread
        </MenuItem>
      ) : null}
      {canReopen ? (
        <MenuItem
          icon="rotate-ccw"
          onSelect={() =>
            update(
              { name: null, autoArchiveAfterMinutes: null, status: "active" },
              `Couldn't reopen the thread`,
            )
          }
        >
          Reopen thread
        </MenuItem>
      ) : null}
      {canLock ? (
        <MenuItem
          icon="lock"
          onSelect={() =>
            update(
              { name: null, autoArchiveAfterMinutes: null, status: "locked" },
              `Couldn't lock the thread`,
            )
          }
        >
          Lock thread
        </MenuItem>
      ) : null}
      {canUnlock ? (
        <MenuItem
          icon="lock-open"
          onSelect={() =>
            update(
              { name: null, autoArchiveAfterMinutes: null, status: "active" },
              `Couldn't unlock the thread`,
            )
          }
        >
          Unlock thread
        </MenuItem>
      ) : null}
      {canDelete ? <MenuSeparator /> : null}
      {canDelete ? (
        <MenuItem icon="trash" tone="danger" onSelect={onDelete}>
          Delete thread…
        </MenuItem>
      ) : null}
    </Menu>
  );
}

/** Renames the thread: 1 to 100 characters. */
function RenameDialog({
  threadId,
  open,
  onOpenChange,
}: {
  readonly threadId: number;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  const current = useStore((state) => state.threads[threadId]?.name ?? "");
  const [name, setName] = useState(current);
  // The name as this opening found it: someone renaming it meanwhile doesn't make the field dirty.
  const [opening, setOpening] = useState(current);
  const [error, setError] = useState<string | undefined>(undefined);
  const [attempts, setAttempts] = useState(0);
  const [saving, setSaving] = useState(false);
  const [wasOpen, setWasOpen] = useState(open);

  if (open !== wasOpen) {
    setWasOpen(open);

    if (open) {
      setName(current);
      setOpening(current);
      setError(undefined);
    }
  }

  const save = () => {
    const trimmed = name.trim();

    if (trimmed === "" || trimmed.length > 100) {
      setError(trimmed === "" ? `Give the thread a name.` : "Keep it to 100 characters.");
      setAttempts((count) => count + 1);

      return;
    }

    setSaving(true);
    actions.threads
      .update(threadId, {
        name: trimmed,
        autoArchiveAfterMinutes: null,
        status: null,
      })
      .then(
        () => {
          setSaving(false);
          onOpenChange(false);
        },
        (failure: Error) => {
          setSaving(false);
          setError(failure.message);
          setAttempts((count) => count + 1);
        },
      );
  };

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={`Rename thread`}
      size="sm"
      dirty={name !== opening}
      footer={
        <>
          <Button variant="secondary" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button variant="primary" loading={saving} onClick={save}>
            Save
          </Button>
        </>
      }
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          save();
        }}
      >
        <TextField
          label="Name"
          value={name}
          maxLength={100}
          error={error}
          attempt={attempts}
          data-autofocus
          onChange={(event) => setName(event.target.value)}
        />
      </form>
    </Dialog>
  );
}

/** Sets how long an idle thread stays open before it reads as closed. */
function AutoArchiveDialog({
  threadId,
  open,
  onOpenChange,
}: {
  readonly threadId: number;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  const fieldId = useId();

  const current = useStore(
    (state) => state.threads[threadId]?.autoArchiveAfterMinutes ?? DEFAULT_AUTO_ARCHIVE_MINUTES,
  );

  const [minutes, setMinutes] = useState(current);
  // The duration as this opening found it: someone changing it meanwhile doesn't make it dirty.
  const [opening, setOpening] = useState(current);
  const [error, setError] = useState<string | undefined>(undefined);
  const [saving, setSaving] = useState(false);
  const [wasOpen, setWasOpen] = useState(open);

  if (open !== wasOpen) {
    setWasOpen(open);

    if (open) {
      setMinutes(current);
      setOpening(current);
      setError(undefined);
    }
  }

  const save = () => {
    setSaving(true);
    actions.threads
      .update(threadId, {
        name: null,
        autoArchiveAfterMinutes: minutes,
        status: null,
      })
      .then(
        () => {
          setSaving(false);
          onOpenChange(false);
        },
        (failure: Error) => {
          setSaving(false);
          setError(failure.message);
        },
      );
  };

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="Auto-archive"
      size="sm"
      dirty={minutes !== opening}
      footer={
        <>
          <Button variant="secondary" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button variant="primary" loading={saving} onClick={save}>
            Save
          </Button>
        </>
      }
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          save();
        }}
      >
        <div className={`field t-input-wrap${error === undefined ? "" : " is-error"}`}>
          <label className="field-label" htmlFor={fieldId}>
            Auto-archive after
          </label>
          <select
            id={fieldId}
            className={`input t-input${error === undefined ? "" : " is-error"}`}
            value={minutes}
            aria-invalid={error === undefined ? undefined : true}
            aria-describedby={error === undefined ? undefined : `${fieldId}-error`}
            data-autofocus
            onChange={(event) => setMinutes(Number(event.target.value))}
          >
            {AUTO_ARCHIVE_OPTIONS.map((option) => (
              <option key={option.minutes} value={option.minutes}>
                {option.label}
              </option>
            ))}
          </select>
          <p id={`${fieldId}-error`} className="field-error t-error-msg" aria-live="polite">
            {error ?? ""}
          </p>
        </div>
      </form>
    </Dialog>
  );
}

/**
 * A locked thread refuses every reply, moderators' too, so the composer gives way to a disabled
 * bar that says why; whoever may unlock it gets the button right there.
 */
function LockedComposer({ threadId }: { readonly threadId: number }) {
  const canUnlock = useStore(
    (state) => state.threadPanes[threadId]?.permissions?.canUnlock === true,
  );

  const [busy, setBusy] = useState(false);

  const unlock = () => {
    setBusy(true);
    void attempt(
      actions.threads.update(threadId, {
        name: null,
        autoArchiveAfterMinutes: null,
        status: "active",
      }),
      `Couldn't unlock the thread`,
    ).then(() => setBusy(false));
  };

  return (
    <div className="thread-locked" role="note">
      <Icon name="lock" size={16} />
      <span className="thread-locked-text">
        <strong>This thread is locked.</strong>{" "}
        {canUnlock ? "Unlock it to allow replies." : "No one can reply."}
      </span>
      {canUnlock ? (
        <Button variant="secondary" size="sm" icon="lock-open" loading={busy} onClick={unlock}>
          Unlock
        </Button>
      ) : null}
    </div>
  );
}

/** Where the composer goes: the composer, or the locked bar. */
function ThreadFooter({
  roomId,
  threadId,
}: {
  readonly roomId: number;
  readonly threadId: number;
}) {
  const status = useStore((state) => state.threads[threadId]?.status ?? "active");

  if (status === "locked") {
    return <LockedComposer threadId={threadId} />;
  }

  return (
    <>
      {status === "closed" ? (
        <p className="thread-composer-note">
          <Icon name="archive" size={12} />
          This thread is closed. Replying reopens it.
        </p>
      ) : null}
      <Composer roomId={roomId} threadId={threadId} placeholder="Reply…" />
    </>
  );
}

function DeleteDialog({
  roomId,
  threadId,
  open,
  onOpenChange,
}: {
  readonly roomId: number;
  readonly threadId: number;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  const navigate = useNavigate();
  const [busy, setBusy] = useState(false);

  const remove = () => {
    setBusy(true);
    void attempt(actions.threads.remove(threadId), `Couldn't delete the thread`).then((done) => {
      setBusy(false);

      if (done) {
        onOpenChange(false);
        toast({ title: `Thread deleted`, tone: "success" });
        void navigate({ to: "/r/$roomId", params: { roomId } });
      }
    });
  };

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      role="alertdialog"
      size="sm"
      title={`Delete thread`}
      description={"Delete this thread and its replies? This can't be undone."}
      footer={
        <>
          <Button variant="secondary" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button variant="danger" loading={busy} onClick={remove}>
            Delete thread
          </Button>
        </>
      }
    />
  );
}

/**
 * `/r/$roomId/t/$threadId` in the right pane: subscribes while open, shows the header (name,
 * room, status, follow, actions), the parent and its replies, and the reply composer. Viewing it
 * marks it read; a deleted thread says so.
 */
export function ThreadPane({
  roomId,
  threadId,
}: {
  readonly roomId: number;
  readonly threadId: number;
}) {
  const thread = useStore((state) => state.threads[threadId]);
  const pane = useStore((state) => state.threadPanes[threadId]);

  useEffect(() => actions.messageChimes.view(roomId, threadId), [roomId, threadId]);

  const unread = useStore(
    (state) => (state.threadMemberships[threadId]?.unreadAt ?? null) !== null,
  );

  const parentId = thread?.parentMessageId ?? null;

  const parent = useStore((state) =>
    parentId === null ? null : (state.messages[parentId] ?? null),
  );

  const viewerId = useStore((state) => state.me?.user.id ?? state.boot?.user.id ?? null);
  const administrator = useStore((state) => state.me?.user.role === "administrator");
  const [renaming, setRenaming] = useState(false);
  const [archiving, setArchiving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [showingMembers, setShowingMembers] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const [summaries, setSummaries] = useState<readonly SharedSummary[]>([]);
  const [hasSummaryAgent, setHasSummaryAgent] = useState(false);
  const [summaryBusy, setSummaryBusy] = useState<string | null>(null);
  const [spinOffs, setSpinOffs] = useState<readonly SpinOffItem[]>([]);
  const navigate = useNavigate();
  const status = pane?.status ?? "loading";
  const secret = usePrivateThread(threadId);
  const access = useThreadAccess(threadId, secret && status === "ready");

  const loadSummaries = useCallback(() => {
    void actions.summaries.list(threadId).then(
      (list) => {
        setSummaries(list.summaries);
        setHasSummaryAgent(list.hasEligibleAgent);
      },
      () => undefined,
    );
  }, [threadId]);

  const loadSpinOffs = useCallback(() => {
    void actions.spinOffs.forThread(threadId).then(
      (list) => setSpinOffs(list.spinOffs),
      () => undefined,
    );
  }, [threadId]);

  useEffect(() => {
    if (status !== "ready") {
      return;
    }

    loadSummaries();
    loadSpinOffs();

    return actions.summaries.watch(threadId, loadSummaries);
  }, [status, threadId, loadSummaries, loadSpinOffs]);

  const requestThreadSummary = () => {
    setSummaryBusy("req:thread");

    void actions.summaries
      .request(threadId, { scope: "thread" }, newSummaryKey())
      .then(loadSummaries, (error: Error) =>
        toast({ title: "Couldn't summarize", description: error.message, tone: "danger" }),
      )
      .finally(() => setSummaryBusy(null));
  };

  const requestBlockSummary = (messageIds: readonly number[]) => {
    if (messageIds.length === 0) {
      return;
    }

    setSummaryBusy(`req:block:${messageIds[0]}`);

    void actions.summaries
      .request(threadId, { scope: "block", messageIds: [...messageIds] }, newSummaryKey())
      .then(loadSummaries, (error: Error) =>
        toast({ title: "Couldn't summarize", description: error.message, tone: "danger" }),
      )
      .finally(() => setSummaryBusy(null));
  };

  const rights = accessRights(viewerId, administrator, thread?.creatorId ?? null, access.members);
  // A reply's permalink: the pane opens around it and highlights it.
  const focusMessageId = useSearch({ strict: false }).m ?? null;
  const focusRef = useRef(focusMessageId);

  focusRef.current = focusMessageId;

  useEffect(() => {
    void actions.threads.open(threadId, focusRef.current).catch(() => undefined);

    return () => actions.threads.close(threadId);
  }, [threadId]);

  // The thread API only checks membership in the thread's own room, so a link that names a
  // different room would open this thread under that room. Send it to the room it belongs to.
  const elsewhere = thread === undefined ? null : foreignThreadHref(roomId, thread, focusMessageId);

  useEffect(() => {
    if (elsewhere === null) {
      return;
    }

    void navigate({ href: `/app${elsewhere}`, replace: true });
  }, [elsewhere, navigate]);

  // Viewing it reads it: now, and whenever a reply makes it unread while it's on screen. A window
  // left unattended doesn't count as viewing: the reply stays unread until the person is back.
  useEffect(() => {
    if (status !== "ready" || !unread) {
      return;
    }

    const markIfVisible = () => {
      if (document.visibilityState === "visible" && actions.isRecentlyActive()) {
        void actions.threads.markRead(threadId).catch(() => undefined);
      }
    };

    markIfVisible();
    document.addEventListener("visibilitychange", markIfVisible);

    const stopWatching = actions.onActive(markIfVisible);

    return () => {
      document.removeEventListener("visibilitychange", markIfVisible);
      stopWatching();
    };
  }, [status, unread, threadId]);

  if (elsewhere !== null) {
    return null;
  }

  if (status === "error") {
    const message = pane?.error ?? "This thread couldn't be loaded.";
    const deleted = message === DELETED;

    if (message === THREAD_ACCESS_LOST) {
      return (
        <PaneFrame title={"Thread"} subtitle={<RoomName roomId={roomId} />}>
          <PaneEmpty
            icon="lock"
            title={message}
            text="Someone who can still see it can add you back."
          />
        </PaneFrame>
      );
    }

    return (
      <PaneFrame title={"Thread"} subtitle={<ThreadSubtitle roomId={roomId} threadId={threadId} />}>
        <PaneError
          message={message}
          onRetry={
            deleted
              ? undefined
              : () => void actions.threads.reload(threadId, focusMessageId).catch(() => undefined)
          }
        />
      </PaneFrame>
    );
  }

  return (
    <PaneFrame
      title={thread === undefined ? "Thread" : threadTitle(thread)}
      subtitle={<ThreadSubtitle roomId={roomId} threadId={threadId} />}
      tools={
        status === "ready" ? (
          <>
            {secret ? (
              <ThreadMembersButton
                count={access.members?.length ?? null}
                onOpen={() => setShowingMembers(true)}
              />
            ) : null}
            <FollowButton threadId={threadId} />
            {hasSummaryAgent ? (
              <IconButton
                icon="file-text"
                label="Summarize"
                disabled={summaryBusy !== null}
                onClick={requestThreadSummary}
              />
            ) : null}
            <ThreadMenu
              roomId={roomId}
              threadId={threadId}
              permissions={pane?.permissions ?? null}
              onRename={() => setRenaming(true)}
              onAutoArchive={() => setArchiving(true)}
              onDelete={() => setDeleting(true)}
              onMembers={secret ? () => setShowingMembers(true) : null}
              onLeave={secret && rights.canLeave ? () => setLeaving(true) : null}
            />
          </>
        ) : null
      }
      footer={<ThreadFooter roomId={roomId} threadId={threadId} />}
    >
      <ThreadSummaryPanel
        threadId={threadId}
        summaries={summaries}
        busyKey={summaryBusy}
        onBusyChange={setSummaryBusy}
        onRefresh={loadSummaries}
      />
      <ThreadSpinOffsStrip spinOffs={spinOffs} />
      <ThreadTimeline
        threadId={threadId}
        parent={parent}
        replyCount={thread?.replyCount ?? 0}
        ready={status === "ready"}
        focusMessageId={focusMessageId}
        onSummarizeBlock={hasSummaryAgent ? requestBlockSummary : undefined}
      />
      <RenameDialog threadId={threadId} open={renaming} onOpenChange={setRenaming} />
      <AutoArchiveDialog threadId={threadId} open={archiving} onOpenChange={setArchiving} />
      <DeleteDialog
        roomId={roomId}
        threadId={threadId}
        open={deleting}
        onOpenChange={setDeleting}
      />
      {secret ? (
        <>
          <ThreadMembersDialog
            roomId={roomId}
            threadId={threadId}
            access={access}
            open={showingMembers}
            onOpenChange={setShowingMembers}
            onLeave={() => {
              setShowingMembers(false);
              setLeaving(true);
            }}
          />
          <LeaveThreadDialog
            threadId={threadId}
            open={leaving}
            onOpenChange={setLeaving}
            onLeft={() => void navigate({ to: "/r/$roomId", params: { roomId } })}
          />
        </>
      ) : null}
    </PaneFrame>
  );
}
