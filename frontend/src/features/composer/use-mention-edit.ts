import { type RefObject, useLayoutEffect, useRef } from "react";
import { editMentions, type MentionEdit, type MentionText } from "./mentions.ts";

const HISTORY_LIMIT = 1000;

const TYPED_EMOTICON_INPUT_TYPES = new Set(["insertText", "insertLineBreak", "insertParagraph"]);

export interface TextareaInputMeta {
  readonly inputType: string;
  readonly isComposing: boolean;
}

/** True only for a committed typed character or line break, never paste, IME, or undo/redo. */
export function isTypedEmoticonInput(meta: TextareaInputMeta): boolean {
  return !meta.isComposing && TYPED_EMOTICON_INPUT_TYPES.has(meta.inputType);
}

/** Captures the latest `beforeinput` and composition state for a textarea's `onChange`. */
export function useTextareaInputMeta(
  ref: RefObject<HTMLTextAreaElement | null>,
): (nativeEvent: Event) => TextareaInputMeta {
  const pending = useRef<TextareaInputMeta | null>(null);
  const composing = useRef(false);

  useLayoutEffect(() => {
    const textarea = ref.current;

    if (textarea === null) return;

    const onBeforeInput = (event: InputEvent) => {
      pending.current = {
        inputType: event.inputType,
        isComposing: event.isComposing || composing.current,
      };
    };

    const onCompositionStart = () => {
      composing.current = true;
    };

    const onCompositionEnd = () => {
      composing.current = false;
    };

    const onBlur = () => {
      pending.current = null;
      composing.current = false;
    };

    textarea.addEventListener("beforeinput", onBeforeInput);
    textarea.addEventListener("compositionstart", onCompositionStart);
    textarea.addEventListener("compositionend", onCompositionEnd);
    textarea.addEventListener("blur", onBlur);

    return () => {
      textarea.removeEventListener("beforeinput", onBeforeInput);
      textarea.removeEventListener("compositionstart", onCompositionStart);
      textarea.removeEventListener("compositionend", onCompositionEnd);
      textarea.removeEventListener("blur", onBlur);
    };
  });

  return (nativeEvent: Event): TextareaInputMeta => {
    const captured = pending.current;
    pending.current = null;

    const fromNative = nativeEvent instanceof InputEvent ? nativeEvent : null;

    const inputType =
      fromNative !== null && fromNative.inputType !== ""
        ? fromNative.inputType
        : (captured?.inputType ?? "");

    const isComposing =
      composing.current || (captured?.isComposing ?? false) || (fromNative?.isComposing ?? false);

    return { inputType, isComposing };
  };
}

interface PendingEdit extends MentionEdit {
  readonly inputType: string;
}

function sameSnapshot(left: MentionText, right: MentionText): boolean {
  return (
    left.text === right.text &&
    left.mentions.length === right.mentions.length &&
    left.mentions.every((mention, index) => {
      const other = right.mentions[index];

      return (
        other !== undefined &&
        mention.start === other.start &&
        mention.text === other.text &&
        mention.token === other.token
      );
    })
  );
}

/** Capture selections and identities before browser edits, including history and composition. */
export function useMentionEdit(
  ref: RefObject<HTMLTextAreaElement | null>,
  draft: MentionText | null,
) {
  const pending = useRef<PendingEdit | null>(null);
  const composition = useRef<MentionText | null>(null);
  const history = useRef<{ snapshots: MentionText[]; index: number }>({ snapshots: [], index: -1 });

  const rememberSnapshot = (snapshot: MentionText) => {
    const state = history.current;
    const current = state.snapshots[state.index];

    if (current !== undefined && sameSnapshot(current, snapshot)) return;

    state.snapshots.splice(state.index + 1);
    state.snapshots.push(snapshot);

    if (state.snapshots.length > HISTORY_LIMIT) {
      state.snapshots.shift();
    }

    state.index = state.snapshots.length - 1;
  };

  useLayoutEffect(() => {
    if (draft !== null) rememberSnapshot(draft);

    const textarea = ref.current;

    if (textarea === null) return;

    const remember = (event: InputEvent) => {
      pending.current = {
        inputType: event.inputType,
        start: textarea.selectionStart,
        end: textarea.selectionEnd,
      };
    };

    const startComposition = () => {
      composition.current = draft;
    };

    const endComposition = () => {
      composition.current = null;
    };

    textarea.addEventListener("beforeinput", remember);
    textarea.addEventListener("compositionstart", startComposition);
    textarea.addEventListener("compositionend", endComposition);

    return () => {
      textarea.removeEventListener("beforeinput", remember);
      textarea.removeEventListener("compositionstart", startComposition);
      textarea.removeEventListener("compositionend", endComposition);
    };
  });

  return (current: MentionText, text: string, caret: number): MentionText => {
    const selection = pending.current;
    pending.current = null;
    rememberSnapshot(current);

    const inputType = selection?.inputType ?? "";

    if (inputType.includes("Composition") && composition.current?.text === text) {
      rememberSnapshot(composition.current);

      return composition.current;
    }

    if (inputType.startsWith("history")) {
      const state = history.current;
      const direction = inputType === "historyRedo" ? 1 : -1;

      for (
        let index = state.index + direction;
        index >= 0 && index < state.snapshots.length;
        index += direction
      ) {
        const snapshot = state.snapshots[index];

        if (snapshot?.text === text) {
          state.index = index;

          return snapshot;
        }
      }
    }

    // History has no replaced selection. A collapsed deletion removes text beside the old caret.
    const replaced = inputType.startsWith("history")
      ? undefined
      : selection !== null && selection.start === selection.end && text.length < current.text.length
        ? { start: caret, end: caret + current.text.length - text.length }
        : (selection ?? undefined);

    const next = editMentions(current, text, replaced);
    rememberSnapshot(next);

    return next;
  };
}
