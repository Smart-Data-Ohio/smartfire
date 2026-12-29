/**
 * The S2 composer's endpoints: autocomplete, slash commands, preview and scheduled messages.
 * `#` room links complete from the sidebar, so they have no endpoint.
 */
import { Effect } from "effect";
import type { CommandValues } from "../gen/CommandValues.ts";
import type { CreateScheduledMessage } from "../gen/CreateScheduledMessage.ts";
import type { GroupMentionCheck } from "../gen/GroupMentionCheck.ts";
import type { GroupMentionNewThread } from "../gen/GroupMentionNewThread.ts";
import type { IconList } from "../gen/IconList.ts";
import type { MessagePreview } from "../gen/MessagePreview.ts";
import type { ScheduledMessage } from "../gen/ScheduledMessage.ts";
import type { ScheduledMessageFilter } from "../gen/ScheduledMessageFilter.ts";
import type { ScheduledMessageList } from "../gen/ScheduledMessageList.ts";
import type { SlashCommandList } from "../gen/SlashCommandList.ts";
import type { SlashCommandResult } from "../gen/SlashCommandResult.ts";
import type { UpdateScheduledMessage } from "../gen/UpdateScheduledMessage.ts";
import type { UserSuggestionList } from "../gen/UserSuggestionList.ts";
import { call, get, guarded, noContent, wire } from "./call.ts";
import { arrayOf, type Guard, isBoolean, isInt, literal, nullOr, struct } from "./json.ts";

/** `GET /autocomplete/users?roomId=&query=`: people to `@`-mention, members of the room first. */
export const suggestUsers = Effect.fn("api.suggestUsers")(function* (
  roomId: number,
  query: string,
) {
  return yield* call(
    get("/autocomplete/users", { roomId: String(roomId), query }),
    wire<UserSuggestionList>(),
  );
});

/** `GET /autocomplete/icons?query=`: at most 8 emoji and workspace icons for `:`. */
export const suggestIcons = Effect.fn("api.suggestIcons")(function* (query: string) {
  return yield* call(get("/autocomplete/icons", { query }), wire<IconList>());
});

/** `GET /icons`: every brand and workspace icon (no emoji), for the picker's custom tab. */
export const icons = Effect.fn("api.icons")(function* () {
  return yield* call(get("/icons"), wire<IconList>());
});

/** `GET /rooms/:id/slash_commands?threadId=`: the commands this composer offers. */
export const slashCommands = Effect.fn("api.slashCommands")(function* (
  roomId: number,
  threadId: number | null,
) {
  return yield* call(
    get(
      `/rooms/${roomId}/slash_commands`,
      threadId === null ? undefined : { threadId: String(threadId) },
    ),
    wire<SlashCommandList>(),
  );
});

/**
 * `POST /rooms/:id/slash_commands`: runs `/name args`; the result says what happened. A typed
 * command sends its values as `options` (a 422 `Validation` names the fields it refused).
 */
export const runSlashCommand = Effect.fn("api.runSlashCommand")(function* (
  roomId: number,
  text: string,
  threadId: number | null,
  options: CommandValues | null = null,
) {
  const body = options === null ? { text, threadId } : { text, threadId, options };

  return yield* call(
    { method: "POST", path: `/rooms/${roomId}/slash_commands`, body },
    wire<SlashCommandResult>(),
  );
});

/** `POST /rooms/:id/messages/preview`: the server's rendering of a draft. */
export const previewMessage = Effect.fn("api.previewMessage")(function* (
  roomId: number,
  markdownSource: string,
) {
  return yield* call(
    { method: "POST", path: `/rooms/${roomId}/messages/preview`, body: { markdownSource } },
    wire<MessagePreview>(),
  );
});

/** `GET /scheduled_messages?roomId=`: the viewer's pending ones, soonest first (one page). */
export const scheduledMessages = Effect.fn("api.scheduledMessages")(function* (
  roomId: number | null,
) {
  return yield* scheduledMessagePage("pending", roomId, null);
});

/**
 * `GET /scheduled_messages?status=&roomId=&before=`: 50 of the viewer's scheduled messages,
 * pending (soonest first) or past (most recent first), across rooms or in one. `before` is the
 * previous page's `nextCursor`.
 */
export const scheduledMessagePage = Effect.fn("api.scheduledMessagePage")(function* (
  status: ScheduledMessageFilter,
  roomId: number | null,
  before: string | null,
) {
  const query = new URLSearchParams({ status });

  if (roomId !== null) {
    query.set("roomId", String(roomId));
  }

  if (before !== null) {
    query.set("before", before);
  }

  return yield* call(
    get("/scheduled_messages", Object.fromEntries(query)),
    wire<ScheduledMessageList>(),
  );
});

/** `POST /rooms/:id/scheduled_messages`. */
export const scheduleMessage = Effect.fn("api.scheduleMessage")(function* (
  roomId: number,
  body: CreateScheduledMessage,
) {
  return yield* call(
    { method: "POST", path: `/rooms/${roomId}/scheduled_messages`, body },
    wire<ScheduledMessage>(),
  );
});

/** `PATCH /scheduled_messages/:id`: new text or time. */
export const updateScheduledMessage = Effect.fn("api.updateScheduledMessage")(function* (
  scheduledMessageId: number,
  body: UpdateScheduledMessage,
) {
  return yield* call(
    { method: "PATCH", path: `/scheduled_messages/${scheduledMessageId}`, body },
    wire<ScheduledMessage>(),
  );
});

/** `DELETE /scheduled_messages/:id` (204): cancels it. */
export const cancelScheduledMessage = Effect.fn("api.cancelScheduledMessage")(function* (
  scheduledMessageId: number,
) {
  return yield* call(
    { method: "DELETE", path: `/scheduled_messages/${scheduledMessageId}` },
    noContent,
  );
});

/** `POST /scheduled_messages/:id/send_now`: posts it at once. */
export const sendScheduledNow = Effect.fn("api.sendScheduledNow")(function* (
  scheduledMessageId: number,
) {
  return yield* call(
    { method: "POST", path: `/scheduled_messages/${scheduledMessageId}/send_now` },
    wire<ScheduledMessage>(),
  );
});

const isRecipientCount: Guard<number> = (value): value is number => isInt(value) && value >= 0;

const isGroupMentionCheck: Guard<GroupMentionCheck> = struct({
  kinds: arrayOf(literal(["channel", "here", "everyone", "agents", "humans", "myagents"])),
  count: nullOr(isRecipientCount),
  confirm: isBoolean,
});

export const checkGroupMentions = Effect.fn("api.checkGroupMentions")(function* (
  roomId: number,
  threadId: number | null,
  markdownSource: string,
  newThread: GroupMentionNewThread | null = null,
  previousMarkdownSource: string | null = null,
  command: string | null = null,
) {
  return yield* call(
    {
      method: "POST",
      path: `/rooms/${roomId}/messages/group_mentions`,
      body: { markdownSource, previousMarkdownSource, command, threadId, newThread },
    },
    guarded(isGroupMentionCheck, "group mention check"),
  );
});
