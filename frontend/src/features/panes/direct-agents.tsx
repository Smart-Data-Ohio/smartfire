import type { DirectAgent } from "../../gen/DirectAgent.ts";
import type { DirectAgents } from "../../gen/DirectAgents.ts";
import { directs } from "../../sync/directs.ts";
import { IconButton } from "../../ui/icon-button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { Menu, MenuItem } from "../../ui/menu.tsx";
import { toast } from "../../ui/toast-store.ts";
import { UNKNOWN_NAME, useUser } from "../people/people.ts";
import { UserAvatar } from "../people/user-avatar.tsx";

function useAgentName(agent: DirectAgent): string {
  return useUser(agent.userId)?.name ?? UNKNOWN_NAME;
}

function failed(title: string) {
  return (error: Error) => toast({ title, description: error.message, tone: "danger" });
}

function Participant({ roomId, agent }: { readonly roomId: number; readonly agent: DirectAgent }) {
  const name = useAgentName(agent);

  return (
    <li className="details-agent">
      <UserAvatar userId={agent.userId} size={24} decorative />
      <span className="details-row-label">{name}</span>
      <IconButton
        icon="x"
        size="sm"
        label={`Remove ${name}`}
        onClick={() => {
          directs.removeAgent(roomId, agent.agentId).catch(failed(`Couldn't remove ${name}`));
        }}
      />
    </li>
  );
}

function Addable({ roomId, agent }: { readonly roomId: number; readonly agent: DirectAgent }) {
  const name = useAgentName(agent);

  return (
    <MenuItem
      icon="bot"
      onSelect={() => {
        directs.addAgent(roomId, agent.agentId).catch(failed(`Couldn't add ${name}`));
      }}
    >
      {name}
    </MenuItem>
  );
}

/** A 1:1's agents: who takes part (either person can remove them) and adding one of your own. */
export function DirectAgentsList({
  roomId,
  agents,
}: {
  readonly roomId: number;
  readonly agents: DirectAgents;
}) {
  if (agents.participating.length === 0 && agents.addable.length === 0) {
    return null;
  }

  return (
    <ul className="details-rows" aria-label="Agents">
      {agents.participating.map((agent) => (
        <Participant key={agent.agentId} roomId={roomId} agent={agent} />
      ))}
      {agents.addable.length === 0 ? null : (
        <li>
          <Menu
            label="Add agent"
            placement="bottom-end"
            trigger={(props) => (
              <button {...props} type="button" className="details-row">
                <Icon name="plus" size={20} className="details-row-icon" />
                <span className="details-row-label">Add agent</span>
              </button>
            )}
          >
            {agents.addable.map((agent) => (
              <Addable key={agent.agentId} roomId={roomId} agent={agent} />
            ))}
          </Menu>
        </li>
      )}
    </ul>
  );
}
