import { Link } from "@tanstack/react-router";
import type { SpinOffItem } from "../../gen/SpinOffItem.ts";
import { Icon } from "../../ui/icons/icon.tsx";

/** Compact list of readable child spin-offs inside a parent thread. */
export function ThreadSpinOffsStrip({ spinOffs }: { readonly spinOffs: readonly SpinOffItem[] }) {
  if (spinOffs.length === 0) {
    return null;
  }

  return (
    <section className="thread-spin-offs" aria-label="Spin-offs">
      {spinOffs.map((item) => (
        <div key={item.id} className="thread-spin-off-item">
          <Icon name="arrow-up-right" size={12} />
          {item.childThreadId !== null ? (
            <Link
              to="/r/$roomId/t/$threadId"
              params={{ roomId: item.childRoomId, threadId: item.childThreadId }}
              className="thread-spin-off-link"
              preload={false}
            >
              {item.title}
            </Link>
          ) : (
            <Link
              to="/r/$roomId/m/$messageId"
              params={{ roomId: item.childRoomId, messageId: item.childMessageId }}
              className="thread-spin-off-link"
              preload={false}
            >
              {item.title}
            </Link>
          )}
          {item.replyCount > 0 ? (
            <span className="thread-spin-off-count tabular">
              {item.replyCount} {item.replyCount === 1 ? "reply" : "replies"}
            </span>
          ) : null}
        </div>
      ))}
    </section>
  );
}
