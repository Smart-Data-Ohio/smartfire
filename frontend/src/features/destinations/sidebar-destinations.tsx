import { Link, useMatchRoute } from "@tanstack/react-router";
import { Badge } from "../../ui/badge.tsx";
import type { IconName } from "../../ui/icons/icon.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { useTaskBadge } from "../tasks/task-hooks.ts";
import { useWelcome } from "../welcome/welcome-store.ts";
import "./destinations.css";

interface DestinationLinkProps {
  readonly to: "/guide" | "/tasks" | "/saved" | "/scheduled" | "/agents";
  readonly icon: IconName;
  readonly label: string;
  readonly count?: number;
}

function DestinationLink({ to, icon, label, count = 0 }: DestinationLinkProps) {
  const matchRoute = useMatchRoute();
  // Fuzzy, so an agent's profile keeps Agents selected.
  const selected = matchRoute({ to, fuzzy: true }) !== false;

  return (
    <li className="sidebar-destination">
      <Link
        to={to}
        className="sidebar-row"
        data-state={selected ? "selected" : undefined}
        aria-current={selected ? "page" : undefined}
        preload={false}
      >
        <span className="sidebar-row-glyph">
          <Icon name={icon} size={16} className="sidebar-row-icon" />
        </span>
        <span className="sidebar-row-name">{label}</span>
        <Badge count={count} label={`${count} waiting`} />
      </Link>
    </li>
  );
}

export function SidebarDestinations() {
  const { welcome } = useWelcome();
  const guide = (welcome?.guide.length ?? 0) > 0;
  const tasks = useTaskBadge();

  return (
    <ul className="sidebar-destinations" aria-label="Destinations">
      {guide ? <DestinationLink to="/guide" icon="map-pin" label="Server guide" /> : null}
      <DestinationLink to="/tasks" icon="list-checks" label="Tasks" count={tasks} />
      <DestinationLink to="/saved" icon="bookmark" label="Saved" />
      <DestinationLink to="/scheduled" icon="clock" label="Scheduled" />
      <DestinationLink to="/agents" icon="bot" label="Agents" />
    </ul>
  );
}
