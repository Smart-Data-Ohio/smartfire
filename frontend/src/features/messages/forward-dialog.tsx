import { type ReactNode, useEffect, useRef, useState } from "react";
import { SuccessCheck } from "../../motion/success-check.tsx";
import type { MessageDTO } from "../../store/model.ts";
import { store } from "../../store/store.ts";
import type { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { Button, Spinner } from "../../ui/button.tsx";
import { Checkbox } from "../../ui/checkbox.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { toast } from "../../ui/toast-store.ts";
import { useNoteToSelfRoomId } from "../directs/note-to-self.ts";
import { YouLabel } from "../directs/you-label.tsx";
import { plainText } from "./commands.ts";
import {
  choiceTarget,
  type ForwardChoice,
  MAX_FORWARDS,
  targetKey,
  withChosenThreads,
} from "./forward-targets.ts";
import { fileSummary, messageFiles, wordlessSummary } from "./message-files.ts";
import { useForwardDestinations } from "./use-forward-destinations.ts";
import { displayedAuthor } from "./webhook-attribution.ts";

interface ForwardDialogProps {
  readonly message: MessageDTO;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}

/** How long the "Forwarded" check shows before the dialog closes. */
const DONE_DWELL_MS = 900;

function Preview({ message }: { readonly message: MessageDTO }) {
  const shown = displayedAuthor(message);

  const author =
    shown.kind === "webhook"
      ? shown.name
      : (store.getState().users[shown.userId]?.name ?? "Someone");

  const text = plainText(message);

  return (
    <figure className="forward-preview">
      <figcaption className="forward-preview-author">{author}</figcaption>
      <p className="forward-preview-text">
        {text === "" ? wordlessSummary(message) : text}
        {text !== "" && messageFiles(message).length > 1 ? ` · ${fileSummary(message)}` : null}
      </p>
    </figure>
  );
}

/**
 * Forward a message: search the rooms (and their open threads) the viewer may post to, tick up to
 * five, add an optional note, send. The button turns into a drawn check before the dialog closes.
 */
export default function ForwardDialog({ message, open, onOpenChange }: ForwardDialogProps) {
  const [query, setQuery] = useState("");

  const { shown, loading, error, retry, loadThreads, loadingThreads } =
    useForwardDestinations(query);

  const selfRoomId = useNoteToSelfRoomId();
  const [selected, setSelected] = useState<readonly ForwardChoice[]>([]);
  const [note, setNote] = useState("");
  const [sending, setSending] = useState(false);
  const [done, setDone] = useState(false);
  const closeTimer = useRef(0);

  useEffect(() => () => window.clearTimeout(closeTimer.current), []);

  const same = (one: ForwardChoice, other: ForwardChoice) =>
    targetKey(choiceTarget(one)) === targetKey(choiceTarget(other));

  const isSelected = (choice: ForwardChoice) => selected.some((entry) => same(entry, choice));

  const toggle = (choice: ForwardChoice, on: boolean) => {
    setSelected((current) =>
      on
        ? [...current, choice].slice(0, MAX_FORWARDS)
        : current.filter((entry) => !same(entry, choice)),
    );
  };

  const send = () => {
    if (selected.length === 0 || sending || done) {
      return;
    }

    setSending(true);

    const targets = selected.map(choiceTarget);

    actions.messages.forward(message.id, note.trim() === "" ? null : note.trim(), targets).then(
      () => {
        setSending(false);
        setDone(true);
        closeTimer.current = window.setTimeout(() => onOpenChange(false), DONE_DWELL_MS);
      },
      (error: ActionError) => {
        setSending(false);
        toast({
          title: "Couldn't forward the message",
          description: error.message,
          tone: "danger",
        });
      },
    );
  };

  const full = selected.length >= MAX_FORWARDS;

  let list: ReactNode;

  if (shown.length === 0 && loading) {
    list = (
      <div className="forward-status" role="status">
        <Spinner label="Loading conversations" />
      </div>
    );
  } else if (shown.length === 0 && error !== null) {
    list = (
      <div className="forward-status" role="alert">
        <span>Couldn't load conversations: {error}</span>
        <Button variant="ghost" size="sm" icon="rotate-ccw" onClick={retry}>
          Try again
        </Button>
      </div>
    );
  } else if (shown.length === 0) {
    list = <p className="forward-status">No conversations match “{query.trim()}”.</p>;
  } else {
    list = (
      <ul className="forward-list" aria-label="Conversations">
        {withChosenThreads(shown, selected).map((destination) => {
          const room = { roomId: destination.roomId, thread: null };

          return (
            <li key={destination.roomId} className="forward-room">
              <div className="forward-option">
                <Checkbox
                  checked={isSelected(room)}
                  disabled={full && !isSelected(room)}
                  onCheckedChange={(on) => toggle(room, on)}
                  label={
                    <span className="forward-option-label">
                      <Icon
                        name={destination.direct ? "dms" : "hash"}
                        size={14}
                        className="forward-option-icon"
                      />
                      <span className="forward-option-name">
                        {destination.roomId === selfRoomId ? (
                          <YouLabel name={destination.name} tagClassName="text-faint" />
                        ) : (
                          destination.name
                        )}
                      </span>
                    </span>
                  }
                />
              </div>
              {destination.threads.length > 0 ? (
                <ul className="forward-threads" aria-label={`Threads in ${destination.name}`}>
                  {destination.threads.map((thread) => {
                    const choice = { roomId: destination.roomId, thread };

                    return (
                      <li key={thread.id} className="forward-option forward-option-thread">
                        <Checkbox
                          checked={isSelected(choice)}
                          disabled={full && !isSelected(choice)}
                          onCheckedChange={(on) => toggle(choice, on)}
                          label={
                            <span className="forward-option-label">
                              <Icon name="thread" size={14} className="forward-option-icon" />
                              <span className="forward-option-name">{thread.name}</span>
                            </span>
                          }
                        />
                      </li>
                    );
                  })}
                  {destination.nextCursor === null || loadThreads === null ? null : (
                    <li className="forward-option">
                      <Button
                        variant="ghost"
                        size="sm"
                        loading={loadingThreads.has(destination.roomId)}
                        aria-label={`Show more threads in ${destination.name}`}
                        onClick={() => loadThreads(destination)}
                      >
                        Show more threads
                      </Button>
                    </li>
                  )}
                </ul>
              ) : null}
            </li>
          );
        })}
        {loading ? (
          <li className="forward-more" role="status">
            <Spinner label="Searching all conversations" />
          </li>
        ) : null}
        {error === null ? null : (
          <li className="forward-more" role="alert">
            <span>Couldn't load more: {error}</span>
            <Button variant="ghost" size="sm" icon="rotate-ccw" onClick={retry}>
              Try again
            </Button>
          </li>
        )}
      </ul>
    );
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="Forward message"
      dirty={selected.length > 0 || note.trim() !== ""}
      footer={
        <>
          <span className="forward-count" aria-live="polite">
            {selected.length === 0
              ? `Choose up to ${MAX_FORWARDS}`
              : `${selected.length} of ${MAX_FORWARDS} chosen`}
          </span>
          <Button variant="secondary" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          {done ? (
            <Button variant="primary" aria-live="polite">
              <SuccessCheck size={16} /> Forwarded
            </Button>
          ) : (
            <Button
              variant="primary"
              icon="forward"
              disabled={selected.length === 0}
              loading={sending}
              loadingLabel="Forwarding"
              onClick={send}
            >
              Forward
            </Button>
          )}
        </>
      }
    >
      <div className="forward">
        <Preview message={message} />
        <div className="forward-search">
          <Icon name="search" size={14} className="forward-search-icon" />
          <input
            className="input forward-search-input"
            type="search"
            placeholder="Search conversations"
            aria-label="Search conversations"
            value={query}
            data-autofocus
            onChange={(event) => setQuery(event.target.value)}
          />
        </div>
        <div className="forward-scroll">{list}</div>
        <label className="forward-note">
          <span className="forward-note-label">Add a note (optional)</span>
          <textarea
            className="input forward-note-input"
            rows={2}
            maxLength={50_000}
            value={note}
            placeholder="Say something about it"
            onChange={(event) => setNote(event.target.value)}
          />
        </label>
      </div>
    </Dialog>
  );
}
