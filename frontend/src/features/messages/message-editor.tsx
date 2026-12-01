import { type KeyboardEvent, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useAppearance } from "../../lib/appearance.ts";
import { sendShortcutKeys } from "../../lib/shortcuts.ts";
import type { MessageDTO } from "../../store/model.ts";
import { useStore } from "../../store/store.ts";
import type { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { Button, Spinner } from "../../ui/button.tsx";
import { Kbd } from "../../ui/kbd.tsx";
import { toast } from "../../ui/toast-store.ts";
import { DriveChip } from "../cards/link-cards.tsx";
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
import { MentionTextarea } from "../composer/mention-textarea.tsx";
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
import { messageFiles } from "./message-files.ts";

interface MessageEditorProps {
  readonly message: MessageDTO;
  /** The edit ended (saved, cancelled or failed to load); the row restores focus. */
  readonly onClose: () => void;
  readonly onRequestDelete: () => void;
}

export type EditPlan =
  | { readonly kind: "close" }
  | { readonly kind: "delete" }
  | {
      readonly kind: "save";
      readonly body: {
        readonly markdownSource: string;
        readonly removeDriveFileIds?: readonly string[];
      };
    };

export function planEdit(input: {
  readonly markdown: string;
  readonly original: string;
  readonly removedIds: readonly string[];
  readonly remainingDrive: number;
  readonly hasAttachment: boolean;
  readonly hasSticker: boolean;
}): EditPlan {
  const markdown = input.markdown.trimEnd();

  if (markdown === input.original.trimEnd() && input.removedIds.length === 0) {
    return { kind: "close" };
  }

  if (
    markdown.trim() === "" &&
    !input.hasAttachment &&
    !input.hasSticker &&
    input.remainingDrive === 0
  ) {
    return { kind: "delete" };
  }

  return {
    kind: "save",
    body:
      input.removedIds.length === 0
        ? { markdownSource: markdown }
        : { markdownSource: markdown, removeDriveFileIds: input.removedIds },
  };
}

/** What Enter does in the editor, matching the composer's `enterToSend` preference. */
export function editorKeyAction(
  event: Pick<KeyboardEvent, "key" | "shiftKey" | "altKey" | "metaKey" | "ctrlKey">,
  enterToSend = true,
): "save" | "cancel" | null {
  if (event.key === "Escape") {
    return "cancel";
  }

  if (event.key !== "Enter") {
    return null;
  }

  if (event.metaKey || event.ctrlKey) {
    return "save";
  }

  if (!enterToSend) {
    return null;
  }

  return event.shiftKey || event.altKey ? null : "save";
}

/**
 * The in-place editor: the row's body becomes a Markdown box (loaded from the server when the
 * message carries no source), Enter saves, Esc cancels, Shift+Enter makes a new line, and the
 * composer's formatting chords work. Saving unchanged text just closes.
 */
export function MessageEditor({ message, onClose, onRequestDelete }: MessageEditorProps) {
  const { enterToSend, autoConvertEmoticons } = useAppearance();
  const users = useStore((state) => state.users);
  const [original, setOriginal] = useState<string | null>(message.markdownSource);
  const [editedDraft, setDraft] = useState<MentionText | null>(null);

  const draft =
    editedDraft ?? (original === null ? null : hydrateMentions(original, (id) => users[id]?.name));

  const text = draft?.text ?? null;
  const [saving, setSaving] = useState(false);
  const [removedDrive, setRemovedDrive] = useState<readonly string[]>([]);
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
    if (draft === null || saving) {
      return;
    }

    const attached = message.cards.flatMap((card) => (card.kind === "drive" ? [card.data] : []));
    const remaining = attached.filter((card) => !removedDrive.includes(card.fileId));

    const rawMarkdown = mentionMarkdown(draft);
    const textChanged = rawMarkdown.trimEnd() !== (original ?? "").trimEnd();

    const finalDraft =
      editedDraft !== null && textChanged && autoConvertEmoticons
        ? convertTrailingEmoticon(draft, suppressedEmoticonsRef.current)
        : draft;

    const plan = planEdit({
      markdown: mentionMarkdown(finalDraft),
      original: original ?? "",
      removedIds: removedDrive,
      remainingDrive: remaining.length,
      hasAttachment: messageFiles(message).length > 0,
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

    actions.messages
      .edit(message.id, plan.body.markdownSource, plan.body.removeDriveFileIds)
      .then(onClose, (error: ActionError) => {
        setSaving(false);
        toast({ title: "Couldn't save your edit", description: error.message, tone: "danger" });
      });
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

    const action = editorKeyAction(event, enterToSend);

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
    <div className="message-editor enter-fade">
      <div className="message-editor-card">
        {message.cards.map((card) =>
          card.kind === "drive" && !removedDrive.includes(card.data.fileId) ? (
            <DriveChip
              key={card.data.fileId}
              card={card.data}
              onRemove={() => setRemovedDrive((current) => [...current, card.data.fileId])}
            />
          ) : null,
        )}
        <MentionTextarea
          ref={textareaRef}
          wrapperClassName="message-editor-field"
          className="message-editor-input"
          value={text}
          mentions={draft?.mentions ?? []}
          rows={1}
          aria-label="Edit message"
          disabled={saving}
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
        <span className="message-editor-hint">
          <Kbd keys={["Esc"]} /> to cancel <span aria-hidden="true">·</span>{" "}
          <Kbd keys={sendShortcutKeys(enterToSend)} /> to save
        </span>
        <span className="message-editor-actions">
          <Button variant="ghost" size="sm" onClick={onClose} disabled={saving}>
            Cancel
          </Button>
          <Button variant="primary" size="sm" onClick={save} loading={saving} loadingLabel="Saving">
            Save
          </Button>
        </span>
      </div>
    </div>
  );
}
