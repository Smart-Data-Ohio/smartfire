import { type FormEvent, useEffect, useId, useRef, useState } from "react";
import type { ScheduledMessage } from "../../gen/ScheduledMessage.ts";
import type { UpdateScheduledMessage } from "../../gen/UpdateScheduledMessage.ts";
import { messageSendMode } from "../../lib/shortcuts.ts";
import { useStore } from "../../store/store.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { TextField } from "../../ui/text-field.tsx";
import { toast } from "../../ui/toast-store.ts";
import { AttachmentTray } from "../composer/attachments/attachment-tray.tsx";
import { MAX_FILES, useAttachments } from "../composer/attachments/use-attachments.ts";
import { EditMentionTextarea } from "../composer/edit-mention-textarea.tsx";
import { hydrateMentions, type MentionText, mentionMarkdown } from "../composer/mentions.ts";
import {
  customTimeProblem,
  fromLocalInput,
  schedulePresets,
  sendAtLabel,
  toLocalInput,
} from "../composer/schedule/presets.ts";
import { useMentionEdit } from "../composer/use-mention-edit.ts";
import { useNow } from "../threads/use-now.ts";
import { ReplyTargetPicker } from "./reply-target-picker.tsx";
import { ScheduledFiles } from "./scheduled-files.tsx";

/** What the dialog saves: only the fields that changed (a missing one keeps its value). */
export type ScheduledEdit = UpdateScheduledMessage;

interface EditScheduledDialogProps {
  /** The message being edited; `null` closes the dialog. */
  readonly item: ScheduledMessage | null;
  readonly onClose: () => void;
  /** Resolves when it saved (the dialog closes); a rejection's message shows in the form. */
  readonly onSave: (item: ScheduledMessage, edit: ScheduledEdit) => Promise<void>;
}

/**
 * Edits a pending scheduled message's text and send time together: the Markdown in a text area,
 * the time as the composer's custom picker has it, with its presets as quick picks.
 */
export function EditScheduledDialog({ item, onClose, onSave }: EditScheduledDialogProps) {
  const [shown, setShown] = useState<ScheduledMessage | null>(item);
  const [dirty, setDirty] = useState(false);

  // Keep the last message while the dialog plays its exit.
  if (item !== null && item !== shown) {
    setShown(item);
  }

  return (
    <Dialog
      open={item !== null}
      onOpenChange={(open) => {
        if (!open) {
          onClose();
        }
      }}
      title="Edit scheduled message"
      size="md"
      dirty={dirty}
    >
      {shown === null ? null : (
        <EditForm
          key={shown.id}
          item={shown}
          onClose={onClose}
          onSave={onSave}
          onDirty={setDirty}
        />
      )}
    </Dialog>
  );
}

interface EditFormProps {
  readonly item: ScheduledMessage;
  readonly onClose: () => void;
  readonly onSave: (item: ScheduledMessage, edit: ScheduledEdit) => Promise<void>;
  /** Whether the text or the time differs from the saved message. */
  readonly onDirty: (dirty: boolean) => void;
}

function EditForm({ item, onClose, onSave, onDirty }: EditFormProps) {
  const textId = useId();
  const filesId = useId();
  const [kept, setKept] = useState(item.attachments);
  const uploads = useAttachments(MAX_FILES - kept.length);

  const users = useStore((state) => state.users);
  const [source] = useState(item.markdownSource);
  const [editedDraft, setDraft] = useState<MentionText | null>(null);
  const draft = editedDraft ?? hydrateMentions(source, (id) => users[id]?.name);

  const text = draft.text;
  const markdown = mentionMarkdown(draft);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const editInputMentions = useMentionEdit(textareaRef, draft);
  const [when, setWhen] = useState(() => toLocalInput(new Date(item.sendAt)));
  const [replyTo, setReplyTo] = useState(item.replyToMessageId);
  const [choosingReply, setChoosingReply] = useState(false);
  // The message as this opening found it: a refresh of it meanwhile doesn't make the form dirty.
  const [start] = useState(() => ({ text: item.markdownSource, when, replyTo }));
  const [error, setError] = useState<string | undefined>(undefined);
  const [timeError, setTimeError] = useState<string | undefined>(undefined);
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  // The earliest time and the presets follow the clock while the form is open: from when it
  // opened, then the shared 30 s tick (a bare `new Date()` here would be memoized at mount).
  const [openedAt] = useState(() => Date.now());
  const tick = useNow();
  const now = new Date(Math.max(openedAt, tick));
  const at = fromLocalInput(when);
  const timeChanged = when !== toLocalInput(new Date(item.sendAt));
  const textChanged = markdown !== item.markdownSource;
  const replyChanged = replyTo !== item.replyToMessageId;

  const filesChanged =
    kept.length !== item.attachments.length ||
    uploads.files.length > 0 ||
    kept.some(
      (file, index) => file.attachment.spoiler !== item.attachments[index]?.attachment.spoiler,
    );

  const dirty =
    markdown !== start.text || when !== start.when || replyTo !== start.replyTo || filesChanged;

  useEffect(() => onDirty(dirty), [dirty, onDirty]);

  useEffect(() => () => onDirty(false), [onDirty]);

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();

    if (busy) return;

    if (text.trim() === "" && kept.length === 0 && uploads.files.length === 0) {
      setError("The message can't be empty.");

      return;
    }

    if (!uploads.ready) {
      setError("Wait for the files to upload, or retry failed uploads.");

      return;
    }

    const problem = timeChanged ? customTimeProblem(at, new Date()) : null;

    if (problem !== null || at === null) {
      setTimeError(problem ?? "Pick a date and time.");
      setAttempt((count) => count + 1);

      return;
    }

    if (!textChanged && !timeChanged && !replyChanged && !filesChanged) {
      onClose();

      return;
    }

    const sendAt = at.toISOString();

    const edit: ScheduledEdit = {};

    if (textChanged) {
      edit.markdownSource = markdown;
    }

    if (timeChanged) {
      edit.sendAt = sendAt;
    }

    if (replyChanged) {
      edit.replyToMessageId = replyTo;
    }

    if (filesChanged) {
      edit.attachmentSpoilers = [
        ...kept.map((file) => file.attachment.spoiler),
        ...uploads.files.map((file) => file.spoiler),
      ];
      edit.attachmentSignedIds = [
        ...kept.map((file) => file.signedId),
        ...uploads.files.flatMap((file) =>
          file.snapshot.signedId === null ? [] : [file.snapshot.signedId],
        ),
      ];
    }

    setBusy(true);
    onSave(item, edit).then(onClose, (failure: Error) => {
      setBusy(false);
      setError(failure.message);
    });
  };

  return (
    <form className="scheduled-edit" onSubmit={submit} noValidate>
      {/* What is being checked and saved is what was there when Save was pressed. */}
      <div className="scheduled-edit-held" inert={busy}>
        <div>
          <label htmlFor={textId} className="scheduled-edit-label">
            Message
          </label>
          <EditMentionTextarea
            roomId={item.roomId}
            threadId={item.threadId}
            sendMode={messageSendMode(false)}
            disabled={busy}
            onPick={(next) => {
              setDraft(next);
              setError(undefined);
            }}
            ref={textareaRef}
            id={textId}
            wrapperClassName="scheduled-edit-field"
            className="scheduled-edit-text"
            value={text}
            mentions={draft.mentions}
            data-autofocus
            onChange={(event) => {
              setDraft(editInputMentions(draft, event.target.value, event.target.selectionStart));
              setError(undefined);
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
                event.currentTarget.form?.requestSubmit();
              }
            }}
          />
          {error === undefined ? null : (
            <p className="scheduled-edit-error" role="alert">
              {error}
            </p>
          )}
        </div>
        <div>
          <ScheduledFiles
            files={kept}
            onToggleSpoiler={
              busy
                ? undefined
                : (signedId) =>
                    setKept((files) =>
                      files.map((file) =>
                        file.signedId === signedId
                          ? {
                              ...file,
                              attachment: { ...file.attachment, spoiler: !file.attachment.spoiler },
                            }
                          : file,
                      ),
                    )
            }
            onRemove={
              busy
                ? undefined
                : (signedId) =>
                    setKept((files) => files.filter((file) => file.signedId !== signedId))
            }
          />
          <AttachmentTray
            files={uploads.files}
            onRemove={uploads.remove}
            onRetry={uploads.retry}
            onToggleSpoiler={uploads.toggleSpoiler}
          />
          <label htmlFor={filesId} className="scheduled-edit-label">
            Add files
          </label>
          <input
            id={filesId}
            type="file"
            multiple
            disabled={busy || kept.length + uploads.files.length >= MAX_FILES}
            onChange={(event) => {
              const overflow = uploads.add(Array.from(event.target.files ?? []));

              if (overflow > 0)
                toast({
                  title: "Too many files",
                  description: `A message can carry up to ${MAX_FILES} files.`,
                  tone: "danger",
                });
              event.target.value = "";
            }}
          />
        </div>
        <div>
          {replyTo === null ? null : (
            <p className="scheduled-reply">
              Replying to{" "}
              {item.replyTarget?.messageId === replyTo
                ? `${item.replyTarget.authorName}: ${item.replyTarget.excerpt}`
                : "a message in this conversation"}
            </p>
          )}
          <Button variant="secondary" size="sm" onClick={() => setChoosingReply(true)}>
            {replyTo === null ? "Choose reply target" : "Change reply target"}
          </Button>
          {replyTo === null ? null : (
            <Button variant="secondary" size="sm" onClick={() => setReplyTo(null)}>
              Clear reply
            </Button>
          )}
          {choosingReply ? (
            <ReplyTargetPicker item={item} value={replyTo} onChange={setReplyTo} />
          ) : null}
        </div>
        <div>
          <TextField
            label="Send at"
            type="datetime-local"
            value={when}
            min={toLocalInput(now)}
            required
            error={timeError}
            attempt={attempt}
            hint={
              at === null
                ? "Pick a day and a time."
                : `Sends ${sendAtLabel(at, now).replace(/^T/, "t")}.`
            }
            onChange={(event) => {
              setWhen(event.target.value);
              setTimeError(undefined);
            }}
          />
          <fieldset className="scheduled-presets">
            <legend className="visually-hidden">Quick times</legend>
            {schedulePresets(now).map((preset) => (
              <Button
                key={preset.id}
                variant="pill"
                size="sm"
                aria-pressed={when === toLocalInput(preset.at)}
                onClick={() => {
                  setWhen(toLocalInput(preset.at));
                  setTimeError(undefined);
                }}
              >
                {preset.label}
              </Button>
            ))}
          </fieldset>
        </div>
      </div>
      <div className="scheduled-edit-actions" data-dialog-actions>
        <Button variant="secondary" onClick={onClose}>
          Cancel
        </Button>
        <Button
          type="submit"
          variant="primary"
          loading={busy}
          loadingLabel="Saving"
          disabled={!uploads.ready}
        >
          Save changes
        </Button>
      </div>
    </form>
  );
}
