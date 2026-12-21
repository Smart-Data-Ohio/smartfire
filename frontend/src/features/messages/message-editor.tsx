import { type KeyboardEvent, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useAppearance } from "../../lib/appearance.ts";
import { messageSendMode, type SendMode, sendShortcutKeys } from "../../lib/shortcuts.ts";
import type { MessageDTO } from "../../store/model.ts";
import { useStore } from "../../store/store.ts";
import type { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { Button, Spinner } from "../../ui/button.tsx";
import { IconButton } from "../../ui/icon-button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { Kbd } from "../../ui/kbd.tsx";
import { toast } from "../../ui/toast-store.ts";
import { DriveChip } from "../cards/link-cards.tsx";
import { AttachmentTray } from "../composer/attachments/attachment-tray.tsx";
import { MAX_FILES, pastedName, useAttachments } from "../composer/attachments/use-attachments.ts";
import { DRIVE_FILES_PER_MESSAGE, type DrivePick } from "../composer/drive-picker.ts";
import { DrivePendingChips, DrivePicker } from "../composer/drive-picker.tsx";
import { EditMentionTextarea } from "../composer/edit-mention-textarea.tsx";
import {
  convertEmoticonOnInput,
  convertTrailingEmoticon,
  type EmoticonUndo,
  type SuppressedEmoticon,
  shiftSuppressedEmoticons,
  undoEmoticonConversion,
  undoEmoticonFromDeletedInput,
} from "../composer/emoticons.ts";
import {
  insertLink,
  markerForChord,
  type TextEdit,
  toggleWrap,
} from "../composer/markdown-keys.ts";
import {
  formatMentions,
  hydrateMentions,
  type MentionText,
  mentionMarkdown,
} from "../composer/mentions.ts";
import {
  isTypedEmoticonInput,
  useMentionEdit,
  useTextareaInputMeta,
} from "../composer/use-mention-edit.ts";
import { FileSpoiler } from "./file-spoiler.tsx";
import { messageFiles } from "./message-files.ts";

interface MessageEditorProps {
  readonly message: MessageDTO;
  /** The edit ended (saved, cancelled or failed to load); the row restores focus. */
  readonly onClose: () => void;
  readonly onRequestDelete: () => void;
}

type UpdateMessage = Parameters<typeof actions.messages.edit>[1];

type AttachmentChanges = Omit<UpdateMessage, "markdownSource">;

export type EditPlan =
  | { readonly kind: "close" }
  | { readonly kind: "delete" }
  | { readonly kind: "save"; readonly body: UpdateMessage };

export function planEdit(input: {
  readonly markdown: string;
  readonly original: string;
  readonly changes: AttachmentChanges;
  readonly remainingDrive: number;
  readonly remainingFiles: number;
  readonly hasSticker: boolean;
}): EditPlan {
  const markdown = input.markdown.trimEnd();

  if (markdown === input.original.trimEnd() && Object.keys(input.changes).length === 0) {
    return { kind: "close" };
  }

  if (
    markdown.trim() === "" &&
    input.remainingFiles === 0 &&
    !input.hasSticker &&
    input.remainingDrive === 0
  ) {
    return { kind: "delete" };
  }

  return {
    kind: "save",
    body: { markdownSource: markdown, ...input.changes },
  };
}

/** What Enter does in the editor, matching the composer on this device. */
export function editorKeyAction(
  event: Pick<KeyboardEvent, "key" | "shiftKey" | "altKey" | "metaKey" | "ctrlKey">,
  sendMode: SendMode = "enter",
): "save" | "cancel" | null {
  if (event.key === "Escape") {
    return "cancel";
  }

  if (event.key !== "Enter" || sendMode === "button") {
    return null;
  }

  if (event.metaKey || event.ctrlKey) {
    return "save";
  }

  if (sendMode === "modified") {
    return null;
  }

  return event.shiftKey || event.altKey ? null : "save";
}

/**
 * The in-place editor: the row's body becomes a Markdown box (loaded from the server when the
 * message carries no source). It shares the composer's mention picker, keyboard shortcuts and
 * mobile Return behavior. Esc cancels. Saving unchanged text just closes.
 */
export function MessageEditor({ message, onClose, onRequestDelete }: MessageEditorProps) {
  const { enterToSend, autoConvertEmoticons } = useAppearance();
  const sendMode = messageSendMode(enterToSend);
  const users = useStore((state) => state.users);
  const [original, setOriginal] = useState<string | null>(message.markdownSource);
  const [editedDraft, setDraft] = useState<MentionText | null>(null);

  const draft =
    editedDraft ?? (original === null ? null : hydrateMentions(original, (id) => users[id]?.name));

  const text = draft?.text ?? null;
  const [saving, setSaving] = useState(false);
  const [removedAttachmentIds, setRemovedAttachmentIds] = useState<readonly number[]>([]);
  const [spoilerToggles, setSpoilerToggles] = useState<ReadonlySet<number | string>>(new Set());

  const keptFiles = messageFiles(message).filter(
    (file) => file.id === undefined || !removedAttachmentIds.includes(file.id),
  );

  const uploads = useAttachments(MAX_FILES - keptFiles.length);
  const filesInputRef = useRef<HTMLInputElement>(null);
  const canAttach = !saving && keptFiles.length + uploads.files.length < MAX_FILES;
  const [removedDrive, setRemovedDrive] = useState<readonly string[]>([]);
  const [addedDrive, setAddedDrive] = useState<readonly DrivePick[]>([]);
  const [driveOpen, setDriveOpen] = useState(false);

  const keptDrive = message.cards.flatMap((card) =>
    card.kind === "drive" && !removedDrive.includes(card.data.fileId) ? [card.data] : [],
  );

  const attachedDriveIds = [
    ...keptDrive.map((card) => card.fileId),
    ...addedDrive.map((file) => file.id),
  ];

  const [selection, setSelection] = useState<{ start: number; end: number } | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const emoticonUndoRef = useRef<EmoticonUndo | null>(null);
  const suppressedEmoticonsRef = useRef<readonly SuppressedEmoticon[]>([]);
  const editInputMentions = useMentionEdit(textareaRef, draft);
  const consumeInputMeta = useTextareaInputMeta(textareaRef);
  const placedCaret = useRef(false);
  const onCloseRef = useRef(onClose);

  useLayoutEffect(() => {
    onCloseRef.current = onClose;
  });

  // Rich-text-only bodies: fetch the Markdown the server would edit.
  useEffect(() => {
    if (message.markdownSource !== null) {
      return;
    }

    let live = true;

    actions.messages.source(message.id).then(
      (source) => {
        if (live) {
          setOriginal(source);
        }
      },
      (error: ActionError) => {
        if (live) {
          toast({
            title: "Couldn't open the message for editing",
            description: error.message,
            tone: "danger",
          });
          onCloseRef.current();
        }
      },
    );

    return () => {
      live = false;
    };
  }, [message.id, message.markdownSource]);

  // Grow with the text, and put the caret at the end once the text is in.
  // oxlint-disable-next-line react/exhaustive-deps -- measure after each render and clear the selection once applied
  useLayoutEffect(() => {
    const textarea = textareaRef.current;

    if (textarea === null) {
      return;
    }

    textarea.style.height = "auto";
    textarea.style.height = `${textarea.scrollHeight}px`;

    if (!placedCaret.current) {
      placedCaret.current = true;
      textarea.focus({ preventScroll: true });
      textarea.setSelectionRange(textarea.value.length, textarea.value.length);
      // The whole editor, buttons included, into view: the row grew past the list's edge.
      textarea.closest(".message-editor")?.scrollIntoView({ block: "nearest" });
    }

    if (selection !== null) {
      textarea.setSelectionRange(selection.start, selection.end);
      setSelection(null);
    }
  });

  const save = () => {
    if (draft === null || saving || !uploads.ready) {
      return;
    }

    const rawMarkdown = mentionMarkdown(draft);
    const textChanged = rawMarkdown.trimEnd() !== (original ?? "").trimEnd();

    const finalDraft =
      editedDraft !== null && textChanged && autoConvertEmoticons
        ? convertTrailingEmoticon(draft, suppressedEmoticonsRef.current)
        : draft;

    const addAttachmentSignedIds = uploads.files.flatMap(({ snapshot }) =>
      snapshot.signedId === null ? [] : [snapshot.signedId],
    );

    const attachmentSpoilers = [
      ...keptFiles.map((file) => file.spoiler !== spoilerToggles.has(file.id ?? file.url)),
      ...uploads.files.map((file) => file.spoiler),
    ];

    const spoilersChanged =
      keptFiles.some((file) => spoilerToggles.has(file.id ?? file.url)) ||
      uploads.files.some((file) => file.spoiler);

    const changes: { -readonly [K in keyof AttachmentChanges]: AttachmentChanges[K] } = {};

    if (removedAttachmentIds.length > 0) changes.removeAttachmentIds = [...removedAttachmentIds];

    if (addAttachmentSignedIds.length > 0) changes.addAttachmentSignedIds = addAttachmentSignedIds;

    if (spoilersChanged) changes.attachmentSpoilers = attachmentSpoilers;

    if (removedDrive.length > 0) changes.removeDriveFileIds = [...removedDrive];

    if (addedDrive.length > 0) changes.addDriveFileIds = addedDrive.map((file) => file.id);

    const plan = planEdit({
      markdown: mentionMarkdown(finalDraft),
      original: original ?? "",
      changes,
      remainingDrive: attachedDriveIds.length,
      remainingFiles: keptFiles.length + addAttachmentSignedIds.length,
      hasSticker: message.sticker !== undefined,
    });

    if (plan.kind === "close") {
      onClose();

      return;
    }

    if (plan.kind === "delete") {
      onRequestDelete();

      return;
    }

    setSaving(true);

    actions.messages.edit(message.id, plan.body).then(onClose, (error: ActionError) => {
      setSaving(false);
      toast({ title: "Couldn't save your edit", description: error.message, tone: "danger" });
    });
  };

  const addFiles = (files: readonly File[]) => {
    if (!saving && uploads.add(files) > 0) {
      toast({ title: `A message holds up to ${MAX_FILES} files`, tone: "danger" });
    }
  };

  const apply = (edit: TextEdit) => {
    if (draft !== null) {
      const next = formatMentions(draft, edit);

      suppressedEmoticonsRef.current = shiftSuppressedEmoticons(
        draft.text,
        next.text,
        suppressedEmoticonsRef.current,
      );
      emoticonUndoRef.current = null;
      setDraft(next);
    }

    setSelection({ start: edit.start, end: edit.end });
  };

  const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.nativeEvent.isComposing) {
      return;
    }

    if (
      draft !== null &&
      event.key === "Backspace" &&
      !event.metaKey &&
      !event.ctrlKey &&
      !event.altKey &&
      !event.shiftKey
    ) {
      const undone = undoEmoticonConversion(
        draft,
        event.currentTarget.selectionStart,
        event.currentTarget.selectionEnd,
        emoticonUndoRef.current,
      );

      if (undone !== null) {
        event.preventDefault();

        const shifted = shiftSuppressedEmoticons(
          draft.text,
          undone.draft.text,
          suppressedEmoticonsRef.current,
        );

        suppressedEmoticonsRef.current = [...shifted, undone.suppressed].sort(
          (left, right) => left.start - right.start,
        );
        emoticonUndoRef.current = null;
        setDraft(undone.draft);
        setSelection({ start: undone.caret, end: undone.caret });

        return;
      }
    }

    const action = editorKeyAction(event, sendMode);

    if (action !== null) {
      event.preventDefault();
      event.stopPropagation();

      if (action === "save") {
        save();
      } else {
        onClose();
      }

      return;
    }

    if ((event.metaKey || event.ctrlKey) && text !== null) {
      const marker = markerForChord(event.key, event.shiftKey);

      if (marker !== null) {
        event.preventDefault();

        const current = {
          value: text,
          start: event.currentTarget.selectionStart,
          end: event.currentTarget.selectionEnd,
        };

        apply(marker === "link" ? insertLink(current) : toggleWrap(current, marker));
      }
    }
  };

  if (text === null) {
    return (
      <div className="message-editor message-editor-loading" role="status">
        <Spinner label="Loading the message" />
      </div>
    );
  }

  return (
    <div
      className="message-editor enter-fade"
      onDragOverCapture={(event) => {
        if (event.dataTransfer.types.includes("Files")) event.preventDefault();
      }}
      onDropCapture={(event) => {
        const files = [...event.dataTransfer.files];

        if (files.length === 0) return;
        event.preventDefault();
        addFiles(files);
      }}
    >
      <div className="message-editor-card">
        <fieldset className="message-editor-files" disabled={saving}>
          {keptFiles.length === 0 ? null : (
            <ul className="message-editor-kept-files" aria-label="Current attachments">
              {keptFiles.map((file) => {
                const id = file.id;
                const key = id ?? file.url;
                const spoiler = file.spoiler !== spoilerToggles.has(key);

                return (
                  <li key={key}>
                    <span className="message-editor-file-preview">
                      <FileSpoiler spoiler={spoiler} tile>
                        {file.preview === "image" || file.thumbnailUrl !== null ? (
                          <img
                            className="message-editor-file-image"
                            src={file.thumbnailUrl ?? file.url}
                            alt=""
                          />
                        ) : (
                          <Icon name="file" size={18} />
                        )}
                      </FileSpoiler>
                    </span>
                    <span className="message-editor-filename">{file.filename}</span>
                    <Button
                      size="sm"
                      variant="ghost"
                      aria-label={`Mark ${file.filename} as spoiler`}
                      aria-pressed={spoiler}
                      onClick={() =>
                        setSpoilerToggles((current) => {
                          const next = new Set(current);

                          if (!next.delete(key)) next.add(key);

                          return next;
                        })
                      }
                    >
                      {spoiler ? "Spoiler" : "Mark as spoiler"}
                    </Button>
                    {id === undefined ? null : (
                      <IconButton
                        icon="x"
                        label={`Remove ${file.filename}`}
                        size="sm"
                        onClick={() => setRemovedAttachmentIds((current) => [...current, id])}
                      />
                    )}
                  </li>
                );
              })}
            </ul>
          )}
          <AttachmentTray
            files={uploads.files}
            onRemove={uploads.remove}
            onRetry={uploads.retry}
            onToggleSpoiler={uploads.toggleSpoiler}
          />
          <DrivePendingChips
            files={addedDrive}
            onRemove={(id) => setAddedDrive((current) => current.filter((file) => file.id !== id))}
          />
          {keptDrive.map((card) => (
            <DriveChip
              key={card.fileId}
              card={card}
              onRemove={() => setRemovedDrive((current) => [...current, card.fileId])}
            />
          ))}
        </fieldset>
        <EditMentionTextarea
          roomId={message.roomId}
          threadId={message.threadId}
          sendMode={sendMode}
          onPick={(next) => {
            suppressedEmoticonsRef.current = shiftSuppressedEmoticons(
              text,
              next.text,
              suppressedEmoticonsRef.current,
            );
            emoticonUndoRef.current = null;
            setDraft(next);
          }}
          ref={textareaRef}
          wrapperClassName="message-editor-field"
          className="message-editor-input"
          value={text}
          mentions={draft?.mentions ?? []}
          rows={1}
          aria-label="Edit message"
          disabled={saving}
          onPaste={(event) => {
            const files = [...event.clipboardData.files];

            if (files.length === 0) return;
            event.preventDefault();
            addFiles(files.map((file) => pastedName(file)));
          }}
          onChange={(event) => {
            if (draft === null) {
              return;
            }

            const inputMeta = consumeInputMeta(event.nativeEvent);

            const edited = editInputMentions(
              draft,
              event.target.value,
              event.target.selectionStart,
            );

            const shiftedSuppressed = shiftSuppressedEmoticons(
              draft.text,
              edited.text,
              suppressedEmoticonsRef.current,
            );

            const undone =
              inputMeta.inputType === "deleteContentBackward" && !inputMeta.isComposing
                ? undoEmoticonFromDeletedInput(
                    draft.text,
                    edited,
                    event.target.selectionStart,
                    emoticonUndoRef.current,
                  )
                : null;

            if (undone !== null) {
              suppressedEmoticonsRef.current = [
                ...shiftSuppressedEmoticons(edited.text, undone.draft.text, shiftedSuppressed),
                undone.suppressed,
              ].sort((left, right) => left.start - right.start);
              emoticonUndoRef.current = null;
              setDraft(undone.draft);
              setSelection({ start: undone.caret, end: undone.caret });

              return;
            }

            const converted =
              autoConvertEmoticons && isTypedEmoticonInput(inputMeta)
                ? convertEmoticonOnInput(
                    draft.text,
                    edited,
                    event.target.selectionStart,
                    shiftedSuppressed,
                  )
                : null;

            if (converted !== null) {
              suppressedEmoticonsRef.current = shiftSuppressedEmoticons(
                edited.text,
                converted.draft.text,
                shiftedSuppressed,
              );
              emoticonUndoRef.current = converted.undo;
              setDraft(converted.draft);
              setSelection({ start: converted.caret, end: converted.caret });
            } else {
              suppressedEmoticonsRef.current = shiftedSuppressed;
              emoticonUndoRef.current = null;
              setDraft(edited);
            }
          }}
          onSelect={(event) => {
            const undo = emoticonUndoRef.current;

            if (
              undo !== null &&
              (event.currentTarget.selectionStart !== undo.end ||
                event.currentTarget.selectionEnd !== undo.end)
            ) {
              emoticonUndoRef.current = null;
            }
          }}
          onKeyDown={onKeyDown}
        />
      </div>
      <div className="message-editor-footer">
        <span className="message-editor-actions">
          <input
            type="file"
            ref={filesInputRef}
            aria-label="Add files to message"
            multiple
            hidden
            disabled={!canAttach}
            onChange={(event) => {
              addFiles(Array.from(event.currentTarget.files ?? []));
              event.currentTarget.value = "";
            }}
          />
          <Button
            variant="ghost"
            size="sm"
            disabled={!canAttach}
            onClick={() => filesInputRef.current?.click()}
          >
            Attach
          </Button>
          <Button
            variant="ghost"
            size="sm"
            disabled={saving || attachedDriveIds.length >= DRIVE_FILES_PER_MESSAGE}
            onClick={() => setDriveOpen(true)}
          >
            Google Drive
          </Button>
          <DrivePicker
            roomId={message.roomId}
            attachedFileIds={attachedDriveIds}
            open={driveOpen}
            onOpenChange={setDriveOpen}
            onAttach={(file) => {
              if (
                attachedDriveIds.includes(file.id) ||
                attachedDriveIds.length >= DRIVE_FILES_PER_MESSAGE
              )
                return;

              if (removedDrive.includes(file.id)) {
                setRemovedDrive((current) => current.filter((id) => id !== file.id));
              } else {
                setAddedDrive((current) => [...current, file]);
              }
            }}
          />
        </span>
        {sendMode === "button" ? null : (
          <span className="message-editor-hint">
            <Kbd keys={["Esc"]} /> to cancel <span aria-hidden="true">·</span>{" "}
            <Kbd keys={sendShortcutKeys(enterToSend)} /> to save
          </span>
        )}
        <span className="message-editor-actions">
          <Button variant="ghost" size="sm" onClick={onClose} disabled={saving}>
            Cancel
          </Button>
          <Button
            variant="primary"
            size="sm"
            onClick={save}
            disabled={!uploads.ready}
            loading={saving}
            loadingLabel="Saving"
          >
            Save
          </Button>
        </span>
      </div>
    </div>
  );
}
