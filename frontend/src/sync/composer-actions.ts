/**
 * The composer's request/response calls (autocomplete, slash commands, preview) as plain async
 * functions, so React code never touches Effect. None of these land in the store: their answers
 * belong to the composer that asked. Failures reject with an `ActionError` whose message is fit
 * to show. Scheduled messages live in the store: `actions.scheduled` in runtime.ts.
 */
import { Option } from "effect";
import {
  checkGroupMentions,
  previewMessage,
  runSlashCommand,
  slashCommands,
  suggestIcons,
  suggestUsers,
} from "../api/composer-endpoints.ts";
import { arrayOf, type Guarded, isInt, isString, parseWith, struct } from "../api/json.ts";
import { stickerCatalog } from "../api/sticker-endpoints.ts";
import type { CommandValues } from "../gen/CommandValues.ts";
import type { GroupMentionNewThread } from "../gen/GroupMentionNewThread.ts";
import type { Icon } from "../gen/Icon.ts";
import type { SlashCommand } from "../gen/SlashCommand.ts";
import type { SlashCommandResult } from "../gen/SlashCommandResult.ts";
import type { StickerCatalog } from "../gen/StickerCatalog.ts";
import type { UserSuggestion } from "../gen/UserSuggestion.ts";
import { runAction } from "./runtime.ts";

const isDraftMention = struct({ start: isInt, text: isString, token: isString });

export type DraftMention = Guarded<typeof isDraftMention>;

/** The mention ranges a draft kept in storage; none when they aren't readable. */
export const decodeDraftMentions = (text: string): readonly DraftMention[] =>
  Option.getOrElse(parseWith(text, arrayOf(isDraftMention)), () => []);

const isDraftSuppressedEmoticon = struct({ start: isInt, raw: isString });

export type DraftSuppressedEmoticon = Guarded<typeof isDraftSuppressedEmoticon>;

/** The reverted emoticon ranges a draft kept in storage; none when they aren't readable. */
export const decodeDraftSuppressedEmoticons = (text: string): readonly DraftSuppressedEmoticon[] =>
  Option.getOrElse(parseWith(text, arrayOf(isDraftSuppressedEmoticon)), () => []);

export const composerActions = {
  checkGroupMentions: (
    roomId: number,
    threadId: number | null,
    markdown: string,
    newThread: GroupMentionNewThread | null = null,
    previousMarkdown: string | null = null,
    reminder = false,
  ) =>
    runAction(
      checkGroupMentions(roomId, threadId, markdown, newThread, previousMarkdown, reminder),
    ),
  /** People to `@`-mention in the room, matching `query` anywhere in the name. */
  suggestUsers: async (roomId: number, query: string): Promise<readonly UserSuggestion[]> =>
    (await runAction(suggestUsers(roomId, query))).suggestions,

  /** Up to 8 emoji and workspace icons for `:query`. */
  suggestIcons: async (query: string): Promise<readonly Icon[]> =>
    (await runAction(suggestIcons(query))).icons,

  /** The commands this composer offers (built-ins, then the room's agent commands). */
  slashCommands: async (
    roomId: number,
    threadId: number | null,
  ): Promise<readonly SlashCommand[]> =>
    (await runAction(slashCommands(roomId, threadId))).commands,

  /** Runs `/name args` in the room (or a thread in it). */
  runSlashCommand: (
    roomId: number,
    text: string,
    threadId: number | null,
    options: CommandValues | null = null,
  ): Promise<SlashCommandResult> => runAction(runSlashCommand(roomId, text, threadId, options)),

  /** The workspace's stickers, by name, and how many it may hold. */
  stickerCatalog: (): Promise<StickerCatalog> => runAction(stickerCatalog()),

  /** The server's sanitized rendering of a draft. */
  preview: async (roomId: number, markdown: string): Promise<string> =>
    (await runAction(previewMessage(roomId, markdown))).bodyHtml,
};
