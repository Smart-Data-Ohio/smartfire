import { type KeyboardEvent, useEffect, useId, useRef, useState } from "react";
import type { SendMode } from "../../../lib/shortcuts.ts";
import { useStore } from "../../../store/store.ts";
import {
  commandSuggestions,
  emojiSuggestions,
  loadCommands,
  type MenuKind,
  mentionSuggestions,
  roomSuggestions,
  type Suggestion,
  selectable,
} from "./suggestions.ts";
import type { Trigger, TriggerKind } from "./trigger.ts";

/** Network lookups wait this long after the last keystroke. */
const DEBOUNCE_MS = 120;

interface Results {
  readonly roomId: number;
  readonly kind: TriggerKind;
  readonly query: string;
  readonly items: readonly Suggestion[];
}

export interface Autocomplete {
  readonly open: boolean;
  readonly pendingMention?: boolean;
  readonly kind: MenuKind | null;
  readonly items: readonly Suggestion[];
  readonly activeIndex: number;
  readonly listboxId: string;
  readonly optionId: (index: number) => string;
  readonly setActiveIndex: (index: number) => void;
  /** Moves the highlight by `delta`, skipping rows that can't be chosen, wrapping around. */
  readonly move: (delta: number) => void;
  /** Esc: closes until the caret leaves this trigger. */
  readonly dismiss: () => void;
}

export function handleAutocompleteKey(
  event: KeyboardEvent<HTMLTextAreaElement>,
  menu: Autocomplete,
  pick: (index: number) => void,
  sendMode: SendMode,
): boolean {
  if (event.metaKey || event.ctrlKey || event.altKey) return false;

  // A search without a matching row yet must not submit or cancel the surrounding edit.
  if (!menu.open) {
    if (!menu.pendingMention) return false;

    if (sendMode === "enter" && event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();

      return true;
    }

    if (event.key !== "Escape") return false;
  }

  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    menu.move(event.key === "ArrowDown" ? 1 : -1);
  } else if ((event.key === "Enter" || event.key === "Tab") && !event.shiftKey) {
    pick(menu.activeIndex);
  } else if (event.key === "Escape") {
    event.stopPropagation();
    menu.dismiss();
  } else {
    return false;
  }

  event.preventDefault();

  return true;
}

/** The next selectable index from `from` in direction `delta`, wrapping; `from` if none. */
function step(items: readonly Suggestion[], from: number, delta: number): number {
  const count = items.length;

  for (let offset = 1; offset <= count; offset += 1) {
    const index = (((from + delta * offset) % count) + count) % count;
    const item = items[index];

    if (item !== undefined && selectable(item)) {
      return index;
    }
  }

  return from;
}

function firstSelectableKey(items: readonly Suggestion[]): string | null {
  return items.find(selectable)?.key ?? null;
}

/**
 * The autocomplete for the composer's current trigger: fetches (debounced) or filters the
 * suggestions, tracks the highlighted row, and closes on Esc until the caret moves to another
 * trigger. Mention results stay scoped to the current room and query.
 */
export function useAutocomplete(
  roomId: number,
  threadId: number | null,
  trigger: Trigger | null,
  commandsEnabled: boolean,
  inThread = threadId !== null,
): Autocomplete {
  const listboxId = useId();
  const kind = trigger?.kind ?? null;
  const query = trigger?.query ?? "";
  // Only `#` reads the sidebar; other triggers mustn't refire on every unread change.
  const sidebar = useStore((state) => (kind === "room" ? state.sidebar : null));
  const [results, setResults] = useState<Results | null>(null);
  // The highlight follows a row, not a position, so refreshed rows keep it in place.
  const [activeKey, setActiveKey] = useState<string | null>(null);
  const [dismissedAt, setDismissedAt] = useState<number | null>(null);
  const landedFor = useRef<string | null>(null);

  useEffect(() => {
    if (kind === null || (kind === "command" && !commandsEnabled)) {
      setResults(null);

      return;
    }

    let live = true;

    const land = (items: readonly Suggestion[]) => {
      if (!live) {
        return;
      }

      const same = landedFor.current === `${kind}:${query}`;

      landedFor.current = `${kind}:${query}`;
      setResults({ roomId, kind, query, items });
      // The same query refreshed keeps the highlighted row when it's still there.
      setActiveKey((current) =>
        same && items.some((item) => item.key === current && selectable(item))
          ? current
          : firstSelectableKey(items),
      );
    };

    if (kind === "room") {
      if (sidebar !== null) {
        land(roomSuggestions(sidebar, query));
      }

      return;
    }

    if (kind === "command") {
      loadCommands(roomId, threadId).then(
        (commands) => land(commandSuggestions(commands, query)),
        () => land([]),
      );

      return () => {
        live = false;
      };
    }

    const timer = window.setTimeout(() => {
      const lookup =
        kind === "mention" ? mentionSuggestions(roomId, query, inThread) : emojiSuggestions(query);

      lookup.then(land, () => land([]));
    }, DEBOUNCE_MS);

    return () => {
      live = false;
      window.clearTimeout(timer);
    };
  }, [kind, query, roomId, threadId, sidebar, commandsEnabled, inThread]);

  // A different trigger (or none) clears an Esc.
  const triggerStart = trigger?.start ?? null;

  useEffect(() => {
    setDismissedAt((current) => (current === triggerStart ? current : null));
  }, [triggerStart]);

  const active = trigger !== null && dismissedAt !== trigger.start;
  const current = results?.roomId === roomId && results.kind === kind ? results : null;
  const pendingMention = active && kind === "mention" && current?.query !== query;
  let items = current?.items ?? [];
  let exactGroup = false;

  // Keep matches available through the debounce and request, even for a quick Enter.
  if (pendingMention) {
    const needle = query.trim().toLowerCase();

    items = items.filter(
      (item) =>
        (item.kind === "group" && item.insert.startsWith(`@${needle}`)) ||
        (item.kind === "mention" &&
          (item.user.name.toLowerCase().includes(needle) ||
            item.user.accountName.toLowerCase().includes(needle))),
    );

    // A whole group name means the group at once, whoever was highlighted before its last letter.
    const group = items.find((item) => item.kind === "group" && item.insert === `@${needle}`);

    if (group !== undefined) {
      exactGroup = true;
      items = [group, ...items.filter((item) => item !== group)];
    }
  }

  const open = active && items.length > 0;
  const found = exactGroup ? 0 : items.findIndex((item) => item.key === activeKey);
  const index = found < 0 ? Math.max(0, items.findIndex(selectable)) : found;

  return {
    open,
    pendingMention,
    kind: open ? kind : null,
    items: open ? items : [],
    activeIndex: index,
    listboxId,
    optionId: (option) => `${listboxId}-option-${option}`,
    setActiveIndex: (next) => {
      const item = items[next];

      if (item !== undefined && selectable(item)) {
        setActiveKey(item.key);
      }
    },
    move: (delta) => setActiveKey(items[step(items, index, delta)]?.key ?? null),
    dismiss: () => setDismissedAt(trigger?.start ?? null),
  };
}
