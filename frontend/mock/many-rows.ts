import type { S2Context } from "./s2/context.ts";
import { iso, type ThreadRecord } from "./s2/model.ts";
import { emptyWork } from "./s4/work-model.ts";
import { timestamp, VIEWER_ID } from "./seed.ts";

/** The first id the control gives; the seeds' are all lower. */
export const MANY_ROWS_FROM = 500_000;

const MINUTE = 60_000;

/**
 * The `/__mock/many-rows` control: `count` tracked threads the viewer follows in a room, each a
 * minute older than the last, and as many upcoming events to link, for lists longer than a page.
 */
export function addManyRows(
  ctx: Pick<S2Context, "world" | "now">,
  roomId: number,
  count: number,
): void {
  for (let index = 0; index < count; index += 1) {
    const id = MANY_ROWS_FROM + index;
    const at = iso(ctx.now() - (index + 1) * MINUTE);

    const thread: ThreadRecord = {
      id,
      roomId,
      parentMessageId: null,
      creatorId: VIEWER_ID,
      visibility: "public",
      accessMembers: new Map(),
      name: `Numbered thread ${index + 1}`,
      closed: false,
      locked: false,
      lastActivityAt: at,
      updatedAt: at,
      autoArchiveAfterMinutes: 10_080,
      createdAt: at,
      messages: [],
      memberIds: new Set([VIEWER_ID]),
      viewerMembership: { threadId: id, involvement: "everything", unreadAt: null, joinedAt: at },
      work: { ...emptyWork(at), status: "planned" },
    };

    ctx.world().threads.set(id, thread);
    ctx.world().workLinkEvents.set(id, {
      id,
      roomId,
      title: `Numbered event ${index + 1}`,
      startsAt: timestamp(ctx.now() + (index + 1) * 60 * MINUTE),
      endsAt: null,
      timeZone: "UTC",
      cancelled: false,
    });
  }
}
