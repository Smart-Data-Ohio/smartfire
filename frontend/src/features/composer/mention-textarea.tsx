import {
  type ComponentPropsWithRef,
  Fragment,
  type Ref,
  type UIEvent,
  useLayoutEffect,
  useRef,
} from "react";
import type { Mention } from "./mentions.ts";
import "./mention-textarea.css";

export type MentionSegment =
  | { readonly kind: "text"; readonly start: number; readonly text: string }
  | { readonly kind: "mention"; readonly start: number; readonly text: string };

/** Splits `text` into plain runs and valid tracked mention spans matching `mentionMarkdown`. */
export function mentionSegments(
  text: string,
  mentions: readonly Mention[],
): readonly MentionSegment[] {
  const segments: MentionSegment[] = [];
  let cursor = 0;

  for (const mention of mentions) {
    if (
      mention.start < cursor ||
      mention.text.length === 0 ||
      text.slice(mention.start, mention.start + mention.text.length) !== mention.text
    ) {
      continue;
    }

    if (mention.start > cursor) {
      segments.push({ kind: "text", start: cursor, text: text.slice(cursor, mention.start) });
    }

    segments.push({ kind: "mention", start: mention.start, text: mention.text });
    cursor = mention.start + mention.text.length;
  }

  if (cursor < text.length) {
    segments.push({ kind: "text", start: cursor, text: text.slice(cursor) });
  }

  return segments;
}

export interface MentionTextareaProps extends Omit<ComponentPropsWithRef<"textarea">, "value"> {
  readonly value: string;
  readonly mentions: readonly Mention[];
  readonly wrapperClassName?: string;
}

function assignRef(
  target: Ref<HTMLTextAreaElement> | undefined,
  node: HTMLTextAreaElement | null,
): (() => void) | undefined {
  if (target === undefined || target === null) {
    return undefined;
  }

  if (target instanceof Function) {
    const cleanup = target(node);

    return cleanup instanceof Function ? cleanup : undefined;
  }

  target.current = node;

  return undefined;
}

/**
 * A textarea layered over an identical mirror backdrop that paints tracked `@Name` mentions in
 * accent blue. Plain typed `@Name` strings stay unhighlighted until picked from autocomplete or
 * hydrated from `<@id>` tokens.
 */
export function MentionTextarea({
  ref,
  value,
  mentions,
  wrapperClassName,
  className,
  onScroll,
  ...rest
}: MentionTextareaProps) {
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const backdropRef = useRef<HTMLDivElement | null>(null);
  const segments = mentionSegments(value, mentions);

  const syncScroll = (textarea: HTMLTextAreaElement | null) => {
    const backdrop = backdropRef.current;

    if (textarea === null || backdrop === null) {
      return;
    }

    backdrop.scrollTop = textarea.scrollTop;
    backdrop.scrollLeft = textarea.scrollLeft;
  };

  useLayoutEffect(() => {
    syncScroll(textareaRef.current);
  });

  const handleScroll = (event: UIEvent<HTMLTextAreaElement>) => {
    syncScroll(event.currentTarget);
    onScroll?.(event);
  };

  const setTextarea = (node: HTMLTextAreaElement | null) => {
    textareaRef.current = node;

    return assignRef(ref, node);
  };

  return (
    <div
      className={
        wrapperClassName === undefined ? "mention-textarea" : `mention-textarea ${wrapperClassName}`
      }
    >
      <div ref={backdropRef} className="mention-textarea-backdrop" aria-hidden="true">
        {segments.map((segment) =>
          segment.kind === "mention" ? (
            <mark key={`m-${segment.start}`} className="composer-mention-highlight">
              {segment.text}
            </mark>
          ) : (
            <Fragment key={`t-${segment.start}`}>{segment.text}</Fragment>
          ),
        )}
        {value.endsWith("\n") ? "\u200b" : null}
      </div>
      <textarea
        {...rest}
        ref={setTextarea}
        className={
          className === undefined ? "mention-textarea-input" : `mention-textarea-input ${className}`
        }
        value={value}
        onScroll={handleScroll}
      />
    </div>
  );
}
