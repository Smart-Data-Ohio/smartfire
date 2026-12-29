import type { MessageDTO } from "../../store/model.ts";

/** Group highlighting follows actual rendered chips, including readers outside the saved audience. */
export function mentionsViewer(
  message: Pick<MessageDTO, "bodyHtml" | "creatorId">,
  viewerId: number | null,
): boolean {
  return (
    viewerId !== null &&
    (message.bodyHtml.includes(`data-user-id="${viewerId}"`) ||
      (viewerId !== message.creatorId &&
        /<span\b[^>]*\sdata-group-mention="(?:channel|here|everyone|humans)"/.test(
          message.bodyHtml,
        )))
  );
}
