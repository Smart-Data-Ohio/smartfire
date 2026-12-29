import type { AgentPresence } from "../../gen/AgentPresence.ts";
import { timeAgo } from "../threads/thread-format.ts";

const LABELS = { active: "Active", stuck: "Stuck", offline: "Offline" };

export function ListenerBadge({
  presence,
  now,
}: {
  readonly presence: AgentPresence | null;
  readonly now: number;
}) {
  if (presence === null) return null;
  const { health, lastPollAt, waitingSince } = presence;

  return (
    <span className="agent-listener">
      <span data-health={health}>{LABELS[health]}</span>
      {lastPollAt === null ? "Never polled" : `Last poll ${timeAgo(lastPollAt, now)}`}
      {waitingSince === null ? null : ` · Backlog since ${timeAgo(waitingSince, now)}`}
    </span>
  );
}
