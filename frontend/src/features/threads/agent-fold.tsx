import type { MessageDTO } from "../../store/model.ts";
import { Button } from "../../ui/button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { AvatarGroup } from "./avatar-group.tsx";

/** The line above a run's latest reply: who wrote the earlier ones, how many, and the toggle. */
export function AgentFold({
  messages,
  revealed,
  onToggle,
}: {
  readonly messages: readonly MessageDTO[];
  readonly revealed: boolean;
  readonly onToggle: () => void;
}) {
  const authors = [...new Set(messages.map((message) => message.creatorId))];

  return (
    <div className="agent-fold">
      <Button
        variant="ghost"
        size="sm"
        className="agent-fold-toggle"
        aria-expanded={revealed}
        onClick={onToggle}
      >
        <AvatarGroup userIds={authors} size={18} max={3} />
        <span className="tabular">
          {revealed ? "Hide" : "Show"} {messages.length} earlier agent replies
        </span>
        <Icon name="chevron-down" size={12} className="agent-fold-chevron" />
      </Button>
    </div>
  );
}
