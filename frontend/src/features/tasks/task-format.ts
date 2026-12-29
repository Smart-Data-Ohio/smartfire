import type { TaskClosureReason } from "../../gen/TaskClosureReason.ts";
import type { TaskItem } from "../../gen/TaskItem.ts";
import type { TaskSort } from "../../gen/TaskSort.ts";
import type { TaskSource } from "../../gen/TaskSource.ts";
import { trimUrlEnd } from "../../lib/trim-url-end.ts";

export const TASK_SORTS: readonly { readonly value: TaskSort; readonly label: string }[] = [
  { value: "manual", label: "Manual" },
  { value: "latest", label: "Latest" },
  { value: "channel", label: "Channel" },
  { value: "agent", label: "Agent" },
];

export function closureLabel(reason: TaskClosureReason): string {
  switch (reason) {
    case "answered":
      return "Answered";
    case "done":
      return "Done";
    case "dismissed":
      return "Dismissed";
  }
}

export interface TextPart {
  readonly text: string;
  readonly href: string | null;
}

/** Plain text with its web addresses set apart, less the punctuation that closes a sentence. */
export function linkedText(text: string): readonly TextPart[] {
  const parts: TextPart[] = [];
  let at = 0;

  for (const match of text.matchAll(/https?:\/\/[^\s<>"]+/g)) {
    const url = trimUrlEnd(match[0]);

    if (match.index > at) {
      parts.push({ text: text.slice(at, match.index), href: null });
    }

    parts.push({ text: url, href: url });
    at = match.index + url.length;
  }

  if (at < text.length) {
    parts.push({ text: text.slice(at), href: null });
  }

  return parts;
}

/** The cited messages no block quotes: they follow the blocks. */
export function unquotedSources(item: TaskItem): readonly TaskSource[] {
  const quoted = new Set(
    item.blocks.flatMap((block) => (block.type === "quote" ? [block.messageId] : [])),
  );

  return item.sources.filter((source) => !quoted.has(source.messageId));
}

/** The labels an answer chose. An edit since may have dropped an option. */
export function chosenLabels(item: TaskItem): readonly string[] {
  return (item.answer?.optionIds ?? []).flatMap(
    (id) => item.options.find((option) => option.id === id)?.label ?? [],
  );
}
