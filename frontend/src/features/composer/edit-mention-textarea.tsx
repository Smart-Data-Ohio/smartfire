import { type RefObject, useLayoutEffect, useRef, useState } from "react";
import type { SendMode } from "../../lib/shortcuts.ts";
import { AutocompleteList } from "./autocomplete/autocomplete-list.tsx";
import { applyCompletion, findTrigger } from "./autocomplete/trigger.ts";
import { handleAutocompleteKey, useAutocomplete } from "./autocomplete/use-autocomplete.ts";
import { MentionTextarea, type MentionTextareaProps } from "./mention-textarea.tsx";
import { completeMention, editMentions, type MentionText } from "./mentions.ts";

interface EditMentionTextareaProps extends MentionTextareaProps {
  readonly ref: RefObject<HTMLTextAreaElement | null>;
  readonly roomId: number;
  readonly threadId: number | null;
  readonly sendMode: SendMode;
  readonly onPick: (draft: MentionText) => void;
}

/** Message edits can tag people, but never run slash commands. */
export function EditMentionTextarea({
  ref,
  roomId,
  threadId,
  sendMode,
  value,
  mentions,
  onPick,
  onChange,
  onKeyDown,
  onSelect,
  onBlur,
  ...props
}: EditMentionTextareaProps) {
  const [caret, setCaret] = useState<number | null>(null);
  const restore = useRef<number | null>(null);
  const mobile = sendMode === "button";
  const candidate = caret === null || props.disabled ? null : findTrigger(value, caret);

  const trigger =
    candidate?.kind === "mention" && !mentions.some((mention) => mention.start === candidate.start)
      ? candidate
      : null;

  const menu = useAutocomplete(roomId, threadId, trigger, false);

  useLayoutEffect(() => {
    const position = restore.current;

    if (position === null) return;

    restore.current = null;
    ref.current?.focus({ preventScroll: true });
    ref.current?.setSelectionRange(position, position);
  });

  const pick = (index: number) => {
    const item = menu.items[index];

    if (trigger === null) return;

    if (item?.kind === "group") {
      const completion = applyCompletion(value, trigger, item.insert);

      restore.current = completion.caret;
      setCaret(null);
      onPick(editMentions({ text: value, mentions }, completion.value, trigger));

      return;
    }

    if (item?.kind !== "mention" || item.insert === null) return;

    const next = completeMention({ text: value, mentions }, trigger, item.user);

    restore.current = next.caret;
    setCaret(null);
    onPick(next.draft);
  };

  const track = (field: HTMLTextAreaElement) => {
    setCaret(field.selectionStart === field.selectionEnd ? field.selectionStart : null);
  };

  return (
    <>
      <MentionTextarea
        {...props}
        ref={ref}
        value={value}
        mentions={mentions}
        enterKeyHint={mobile ? "enter" : undefined}
        aria-autocomplete="list"
        aria-controls={menu.open ? menu.listboxId : undefined}
        aria-activedescendant={menu.open ? menu.optionId(menu.activeIndex) : undefined}
        onChange={(event) => {
          track(event.currentTarget);
          onChange?.(event);
        }}
        onSelect={(event) => {
          track(event.currentTarget);
          onSelect?.(event);
        }}
        onBlur={(event) => {
          setCaret(null);
          onBlur?.(event);
        }}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing || (mobile && event.key === "Enter")) return;

          if (!handleAutocompleteKey(event, menu, pick, sendMode)) onKeyDown?.(event);
        }}
      />
      <AutocompleteList autocomplete={menu} onPick={pick} />
    </>
  );
}
