/**
 * What each trigger offers: people and icons from the server (debounced by the hook), commands
 * from a per-conversation cache, rooms from the sidebar the client already holds.
 */
import type { Icon } from "../../../gen/Icon.ts";
import type { SidebarRow } from "../../../gen/SidebarRow.ts";
import type { SlashCommand } from "../../../gen/SlashCommand.ts";
import type { Subcommand } from "../../../gen/Subcommand.ts";
import type { User } from "../../../gen/User.ts";
import type { SidebarState } from "../../../store/state.ts";
import { store } from "../../../store/store.ts";
import { composerActions } from "../../../sync/composer-actions.ts";
import { filterCommands, type PickedValue } from "../slash.ts";
import { roomLink, type TriggerKind } from "./trigger.ts";

export type Suggestion =
  | { readonly kind: "group"; readonly key: string; readonly insert: string; readonly hint: string }
  | {
      readonly kind: "mention";
      readonly key: string;
      readonly user: User;
      /** `<@123>`; older servers may return a name token or `null` (shown disabled). */
      readonly insert: string | null;
      /** An agent not in this 1:1 yet: tagging it brings it in. */
      readonly joins: boolean;
    }
  | { readonly kind: "emoji"; readonly key: string; readonly icon: Icon; readonly insert: string }
  | {
      readonly kind: "command";
      readonly key: string;
      readonly command: SlashCommand;
      readonly insert: string;
    }
  | {
      readonly kind: "room";
      readonly key: string;
      readonly row: SidebarRow;
      readonly insert: string;
    }
  | {
      readonly kind: "subcommand";
      readonly key: string;
      readonly subcommand: Subcommand;
      readonly insert: string;
    }
  | {
      readonly kind: "choice";
      readonly key: string;
      readonly choice: PickedValue;
      readonly insert: string;
    };

/** What a menu lists: a trigger's suggestions, or a typed command's subcommands and choices. */
export type MenuKind = TriggerKind | "subcommand" | "choice";

/** How many rows a menu shows. */
export const MAX_SUGGESTIONS = 8;

/** The menu's heading per kind. */
export const MENU_TITLES: Readonly<Record<MenuKind, string>> = {
  mention: "People",
  emoji: "Emoji",
  command: "Commands",
  room: "Channels",
  subcommand: "Subcommands",
  choice: "Choices",
};

const commandCache = new Map<string, Promise<readonly SlashCommand[]>>();

/** The conversation's commands, fetched once per room or thread (a failed fetch is retried). */
export function loadCommands(
  roomId: number,
  threadId: number | null,
): Promise<readonly SlashCommand[]> {
  const key = `${roomId}:${threadId ?? ""}`;
  const cached = commandCache.get(key);

  if (cached !== undefined) {
    return cached;
  }

  const loading = composerActions.slashCommands(roomId, threadId);

  commandCache.set(key, loading);
  loading.catch(() => commandCache.delete(key));

  return loading;
}

/** Forgets one conversation's command list, so the next lookup reads the server's current one. */
export function forgetCommands(roomId: number, threadId: number | null): void {
  commandCache.delete(`${roomId}:${threadId ?? ""}`);
}

/** Forgets cached command lists (tests, and a mock reset). */
export function clearCommandCache(): void {
  commandCache.clear();
}

type GroupWord = "channel" | "here" | "everyone" | "agents" | "humans" | "myagents";

const GROUP_WORDS: readonly GroupWord[] = [
  "channel",
  "here",
  "everyone",
  "agents",
  "humans",
  "myagents",
];

function groupHint(word: GroupWord, inThread: boolean): string {
  switch (word) {
    case "here":
      return inThread
        ? "Notify this thread's followers who are online"
        : "Notify people online in this room";
    case "channel":
    case "everyone":
      return inThread ? "Notify this thread's followers" : "Notify everyone in this room";
    case "humans":
      return inThread ? "Notify this thread's followers" : "Notify the people in this room";
    case "agents":
      return "Notify the agents in this room";
    case "myagents":
      return "Notify your agents in this room";
  }
}

/** `@myagents` is left out of a 1:1 between two people where none of yours take part. */
function groupWordsFor(roomId: number): readonly GroupWord[] {
  const state = store.getState();
  const agents = state.rooms[roomId]?.detail?.dmAgents;
  const viewerId = state.me?.user.id ?? state.boot?.user.id;

  if (agents === undefined || agents.participating.some((agent) => agent.ownerId === viewerId)) {
    return GROUP_WORDS;
  }

  return GROUP_WORDS.filter((word) => word !== "myagents");
}

export async function mentionSuggestions(
  roomId: number,
  query: string,
  inThread = false,
): Promise<readonly Suggestion[]> {
  const found = await composerActions.suggestUsers(roomId, query.trim());

  const groups: Suggestion[] = [];

  const typed = query.trim().toLowerCase();

  for (const name of groupWordsFor(roomId)) {
    if (!name.startsWith(typed)) continue;
    groups.push({
      kind: "group",
      key: `group-${name}`,
      insert: `@${name}`,
      hint: groupHint(name, inThread),
    });
  }

  // Its whole name typed out means the group, not a Theresa.
  const [exact] = groups;
  const first = exact?.key === `group-${typed}` ? groups.splice(0, 1) : [];

  return [
    ...first,
    ...found.slice(0, MAX_SUGGESTIONS).map((entry): Suggestion => ({
      kind: "mention",
      key: `user-${entry.user.id}`,
      user: entry.user,
      insert: entry.mentionToken,
      joins: entry.joinsOnMention === true,
    })),
    ...groups,
  ];
}

export async function emojiSuggestions(query: string): Promise<readonly Suggestion[]> {
  const found = await composerActions.suggestIcons(query.toLowerCase());

  return found.map((icon) => ({
    kind: "emoji",
    key: `icon-${icon.kind}-${icon.name}`,
    icon,
    insert: `:${icon.name}:`,
  }));
}

export function commandSuggestions(
  commands: readonly SlashCommand[],
  query: string,
): readonly Suggestion[] {
  return filterCommands(commands, query).map((command) => ({
    kind: "command",
    key: `command-${command.name}`,
    command,
    insert: `/${command.name}`,
  }));
}

/**
 * Rooms to link with `#`: the sidebar's channels (not DMs), names starting with the query first,
 * then names containing it, each alphabetically as the sidebar orders them.
 */
export function roomSuggestions(sidebar: SidebarState, query: string): readonly Suggestion[] {
  const needle = query.toLowerCase();
  const prefix: Suggestion[] = [];
  const inside: Suggestion[] = [];

  for (const roomId of sidebar.order) {
    const row = sidebar.rows[roomId];

    if (row === undefined || row.room.kind === "direct") {
      continue;
    }

    const name = row.displayName.toLowerCase();
    const bucket = name.startsWith(needle) ? prefix : name.includes(needle) ? inside : null;

    bucket?.push({
      kind: "room",
      key: `room-${roomId}`,
      row,
      insert: roomLink(row.displayName, roomId),
    });
  }

  return [...prefix, ...inside].slice(0, MAX_SUGGESTIONS);
}

/** A typed command's subcommands whose names contain `query`, those starting with it first. */
export function subcommandSuggestions(
  subcommands: readonly Subcommand[],
  query: string,
): readonly Suggestion[] {
  const needle = query.trim().toLowerCase();
  const prefix: Suggestion[] = [];
  const inside: Suggestion[] = [];

  for (const subcommand of subcommands) {
    const bucket = subcommand.name.startsWith(needle)
      ? prefix
      : subcommand.name.includes(needle)
        ? inside
        : null;

    bucket?.push({
      kind: "subcommand",
      key: `subcommand-${subcommand.name}`,
      subcommand,
      insert: subcommand.name,
    });
  }

  return [...prefix, ...inside];
}

/** An option's choices whose labels or values contain `query`, in the schema's order. */
export function choiceSuggestions(
  choices: readonly PickedValue[],
  query: string,
): readonly Suggestion[] {
  const needle = query.trim().toLowerCase();

  return choices.flatMap((choice) =>
    choice.label.toLowerCase().includes(needle) ||
    String(choice.value).toLowerCase().includes(needle)
      ? [
          {
            kind: "choice" as const,
            key: `choice-${String(choice.value)}`,
            choice,
            insert: String(choice.value),
          },
        ]
      : [],
  );
}

/** People for a typed command's person option: every match can be picked, by id. */
export async function personSuggestions(
  roomId: number,
  query: string,
): Promise<readonly Suggestion[]> {
  const found = await composerActions.suggestUsers(roomId, query.trim());

  return found.slice(0, MAX_SUGGESTIONS).map((entry) => ({
    kind: "mention",
    key: `user-${entry.user.id}`,
    user: entry.user,
    insert: String(entry.user.id),
    joins: false,
  }));
}

/** Whether a row can be chosen. */
export function selectable(suggestion: Suggestion): boolean {
  return suggestion.kind !== "mention" || suggestion.insert !== null;
}
