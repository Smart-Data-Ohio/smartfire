import { useNavigate } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { messagePlainText } from "../../lib/spoiler-text.ts";
import { uuid7 } from "../../lib/uuid7.ts";
import { useStore } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { Icon } from "../../ui/icons/icon.tsx";
import { TextField } from "../../ui/text-field.tsx";
import { toast } from "../../ui/toast-store.ts";
import { Toggle } from "../../ui/toggle.tsx";
import { Composer, type ComposerDraft } from "../composer/composer.tsx";
import { newThreadDraftKey } from "../composer/draft.ts";
import { mentionsViewer } from "../messages/message-mentions.ts";
import { PaneFrame } from "../panes/pane-frame.tsx";
import { PaneEmpty } from "../panes/pane-states.tsx";
import { MessageRow } from "../room/message-row.tsx";
import { ThreadSkeleton } from "./thread-timeline.tsx";
import "./threads.css";

/** A thread's default name, as the server makes it: the parent's first line, up to 100 characters. */
export function defaultThreadName(markdown: string | null, bodyHtml: string): string {
  const source = messagePlainText(markdown, bodyHtml);

  const line = source
    .split("\n")
    .map((part) => part.trim())
    .find((part) => part !== "");

  return line === undefined ? "New thread" : line.slice(0, 100);
}

/**
 * `/r/$roomId/t/new?parent=`: the root message on top, an optional name, whether it's private,
 * and the composer whose first reply starts the thread; the pane then moves to the new thread
 * (replacing the draft in history). If the message already has a thread (someone beat us to
 * it), that one opens instead. A private thread stays private: only the people added to it (and
 * those its replies mention) and admins can see it. A direct message is already private to its
 * members, so its threads are always public and the toggle isn't offered.
 */
export function NewThreadPane({
  roomId,
  parentId,
}: {
  readonly roomId: number;
  readonly parentId: number;
}) {
  const navigate = useNavigate();
  const parent = useStore((state) => state.messages[parentId]);
  const timelineReady = useStore((state) => state.timelines[roomId]?.status === "ready");
  const viewerId = useStore((state) => state.me?.user.id ?? state.boot?.user.id ?? null);
  const [name, setName] = useState("");
  const [choseSecret, setSecret] = useState(false);
  // While its first reply is being checked or sent, the thread is what it was submitted as.
  const [held, setHeld] = useState(false);

  const roomKind = useStore(
    (state) =>
      state.rooms[roomId]?.detail?.room.kind ?? state.sidebar.rows[roomId]?.room.kind ?? null,
  );

  // Offered once the room is known not to be a direct message, so it never flashes up in one.
  const offersPrivate = roomKind !== null && roomKind !== "direct";
  const secret = choseSecret && offersPrivate;
  // One id for every attempt from this pane, so a retry after a lost reply can't start a second
  // thread: the server answers the one the first attempt made.
  const [clientMessageId] = useState(() => uuid7(Date.now()));
  // A link can name a message outside the loaded window: look it up once before giving up.
  const [lookedUp, setLookedUp] = useState(false);
  const missing = timelineReady && parent === undefined;
  const existing = parent?.thread?.threadId ?? null;

  useEffect(() => {
    if (!missing || lookedUp) return;

    let live = true;

    void actions.loadAround(roomId, parentId).finally(() => {
      if (live) setLookedUp(true);
    });

    return () => {
      live = false;
    };
  }, [missing, lookedUp, roomId, parentId]);

  useEffect(() => {
    if (existing !== null) {
      void navigate({
        to: "/r/$roomId/t/$threadId",
        params: { roomId, threadId: existing },
        replace: true,
      });
    }
  }, [existing, navigate, roomId]);

  const submit = (draft: ComposerDraft): Promise<void> =>
    actions.threads
      .create(roomId, parentId, draft.markdown, {
        name: name.trim() === "" ? null : name.trim(),
        attachmentSignedId: draft.attachmentSignedId,
        attachmentSignedIds: draft.attachmentSignedIds,
        attachmentSpoilers: draft.attachmentSpoilers,
        driveFileIds: draft.driveFileIds,
        gifSlug: draft.gifSlug,
        stickerId: draft.stickerId,
        clientMessageId,
        visibility: secret ? "private" : "public",
      })
      .then(
        (threadId) => {
          void navigate({
            to: "/r/$roomId/t/$threadId",
            params: { roomId, threadId },
            replace: true,
          });
        },
        (error: Error) => {
          toast({ title: "Couldn't start the thread", description: error.message, tone: "danger" });

          throw error;
        },
      );

  const placeholder =
    parent === undefined
      ? "Thread name"
      : defaultThreadName(parent.markdownSource, parent.bodyHtml);

  return (
    <PaneFrame
      title={secret ? "New private thread" : "New thread"}
      footer={
        parent === undefined ? undefined : (
          <Composer
            roomId={roomId}
            onSubmit={submit}
            onHeldChange={setHeld}
            newThread={{ parentMessageId: parent.id, visibility: secret ? "private" : "public" }}
            placeholder="Reply…"
            draftKey={newThreadDraftKey(roomId, parent.id)}
          />
        )
      }
    >
      {parent === undefined ? (
        missing && lookedUp ? (
          <PaneEmpty
            icon="thread"
            title="Message not found"
            text="It may have been deleted, or it's further back than what's loaded."
          />
        ) : (
          <ThreadSkeleton />
        )
      ) : (
        <div className="new-thread">
          <MessageRow
            message={parent}
            groupStart
            mentionsMe={mentionsViewer(parent, viewerId)}
            focused={false}
            live={false}
            inThread
          />
          <div className="thread-replies-rule">
            <span className="thread-replies-label">Start a thread</span>
          </div>
          <div className="new-thread-name">
            <TextField
              label="Thread name (optional)"
              value={name}
              maxLength={100}
              placeholder={placeholder}
              readOnly={held}
              onChange={(event) => setName(event.target.value)}
            />
          </div>
          {offersPrivate ? (
            <div className="new-thread-private">
              <Toggle
                checked={secret}
                onCheckedChange={setSecret}
                disabled={held}
                label={
                  <span className="new-thread-private-label">
                    <Icon name="lock" size={14} />
                    Private thread
                  </span>
                }
                description={
                  secret
                    ? "Only you, admins, and people you add or mention can see it. You can't make it public later."
                    : "Everyone in the room can see it."
                }
              />
            </div>
          ) : null}
        </div>
      )}
    </PaneFrame>
  );
}
