import type { KeyboardEvent } from "react";
import { useShallow } from "zustand/react/shallow";
import type { MessageDTO } from "../../store/model.ts";
import { useStore } from "../../store/store.ts";
import { Button } from "../../ui/button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { focusAdjacentRow, focusComposerNear, rowCommand } from "../messages/keyboard.ts";
import { requestListEdge } from "../messages/list-edges.ts";
import { joinNames } from "../messages/reaction-summary.ts";
import { displayedAuthor } from "../messages/webhook-attribution.ts";
import { UNKNOWN_NAME } from "../people/people.ts";
import { AvatarGroup } from "./avatar-group.tsx";

/**
 * The line above a run's latest reply: who wrote the earlier ones, how many, and the toggle. The
 * message rows' ↑/↓ stop at it, and their ↑/↓ and Home/End work from it.
 */
export function AgentFold({
  messages,
  revealed,
  onToggle,
  onNavigate,
  onSummarize,
}: {
  readonly messages: readonly MessageDTO[];
  readonly revealed: boolean;
  readonly onToggle: () => void;
  readonly onNavigate: (allowEnd: boolean) => void;
  readonly onSummarize?: (() => void) | undefined;
}) {
  const authors = [...new Set(messages.map((message) => message.creatorId))];

  const names = useStore(
    useShallow((state) => [
      ...new Set(
        messages.map((message) => {
          const author = displayedAuthor(message);

          return author.kind === "webhook"
            ? author.name
            : (state.users[author.userId]?.name ?? UNKNOWN_NAME);
        }),
      ),
    ]),
  );

  const label = `${revealed ? "Hide" : "Show"} ${messages.length} earlier agent replies`;

  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    const command = rowCommand(event);
    const element = event.currentTarget;

    if (command !== "up" && command !== "down" && command !== "first" && command !== "last") {
      return;
    }

    event.preventDefault();
    onNavigate(command === "down" || command === "last");

    if ((command === "first" || command === "last") && requestListEdge(element, command)) {
      return;
    }

    if (!focusAdjacentRow(element, command) && command === "down") {
      focusComposerNear(element);
    }
  };

  return (
    <div className="agent-fold">
      <Button
        variant="ghost"
        size="sm"
        className="agent-fold-toggle"
        data-row-stop
        aria-label={`${label} from ${joinNames(names)}`}
        aria-expanded={revealed}
        onClick={onToggle}
        onKeyDown={onKeyDown}
      >
        <AvatarGroup userIds={authors} size={18} max={3} />
        <span className="tabular">{label}</span>
        <Icon name="chevron-down" size={12} className="agent-fold-chevron" />
      </Button>
      {onSummarize === undefined ? null : (
        <Button
          variant="ghost"
          size="sm"
          icon="file-text"
          className="agent-fold-summarize"
          onClick={onSummarize}
        >
          Summarize
        </Button>
      )}
    </div>
  );
}
