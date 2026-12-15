import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { useCallback, useEffect, useRef, useState } from "react";
import type { PersonalAgentList } from "../../gen/PersonalAgentList.ts";
import type { WorkspaceAgentSetup } from "../../gen/WorkspaceAgentSetup.ts";
import { useStore } from "../../store/store.ts";
import { bots } from "../../sync/admin.ts";
import { meAgents } from "../../sync/settings.ts";
import { takeDraft } from "../admin/admin-parts.tsx";
import { PageFrame } from "../destinations/page-frame.tsx";
import { PaneError, PaneListSkeleton } from "../panes/pane-states.tsx";
import { AgentWizard, WIZARD_DRAFT_KEY } from "../settings/agent-wizard.tsx";
import { canConnect, canCreate, emptyDraft, parseDraft } from "../settings/agents-format.ts";
import { readWizardDraft } from "../settings/wizard-recovery.ts";
import { WorkspaceWizard } from "./workspace-wizard.tsx";
import "../settings/settings.css";
import "./agents.css";

function useSetup<T>(read: () => Promise<T>) {
  const [value, setValue] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const generation = useRef(0);

  const reload = useCallback(() => {
    const request = ++generation.current;
    setError(null);
    void read().then(
      (data) => {
        if (request === generation.current) setValue(data);
      },
      (reason: Error) => {
        if (request === generation.current) setError(reason.message);
      },
    );
  }, [read]);

  useEffect(() => {
    reload();

    return () => {
      // oxlint-disable-next-line react-hooks/exhaustive-deps -- invalidate the latest request, including any reload since mount
      generation.current++;
    };
  }, [reload]);

  return { value, error, reload };
}

function PersonalWizard({
  list,
  reload,
}: {
  readonly list: PersonalAgentList;
  readonly reload: () => void;
}) {
  const navigate = useNavigate();
  const created = useRef<number | null>(null);

  const [restored] = useState(() =>
    canCreate(list) ? parseDraft(readWizardDraft(WIZARD_DRAFT_KEY) ?? "") : null,
  );

  const [initial] = useState(() => restored ?? emptyDraft(list.capabilities, list.oauthAvailable));

  useEffect(() => {
    takeDraft(WIZARD_DRAFT_KEY);
  }, []);

  if (!list.enabled)
    return <p className="settings-callout">Personal agents are turned off for this workspace.</p>;

  if (!canConnect(list))
    return (
      <p className="settings-callout">
        You have as many agents as this workspace allows. Remove one to connect another.
      </p>
    );

  return (
    <AgentWizard
      list={list}
      initial={initial}
      initialStep={restored ? "connect" : "client"}
      onRefused={reload}
      onCreated={(answer) => {
        created.current = answer.agent.id;
      }}
      onClose={() =>
        void navigate(
          created.current === null
            ? { to: "/agents" }
            : { to: "/agents/$agentId", params: { agentId: created.current } },
        )
      }
    />
  );
}

function PersonalSetup() {
  const { value, error, reload } = useSetup(meAgents.list);

  if (error) return <PaneError message={error} onRetry={reload} />;

  return value === null ? (
    <PaneListSkeleton rows={3} />
  ) : (
    <PersonalWizard list={value} reload={reload} />
  );
}

function WorkspaceSetup() {
  const { value, error, reload } = useSetup<WorkspaceAgentSetup>(bots.workspaceSetup);

  if (error) return <PaneError message={error} onRetry={reload} />;

  return value === null ? <PaneListSkeleton rows={3} /> : <WorkspaceWizard setup={value} />;
}

export function AgentNewPage() {
  const { kind } = useSearch({ from: "/shell/agents/new" });
  const viewer = useStore((state) => state.me?.user);

  return (
    <PageFrame
      title="Add agent"
      icon="bot"
      back={{ label: "Back to Agents", link: (props) => <Link to="/agents" {...props} /> }}
    >
      <div className="agents-scroll">
        <div className="settings-page">
          {viewer === undefined ? (
            <PaneListSkeleton rows={3} />
          ) : viewer.role !== "administrator" || kind === "personal" ? (
            <PersonalSetup key={viewer.id} />
          ) : kind === "workspace" ? (
            <WorkspaceSetup key={viewer.id} />
          ) : (
            <div className="settings-actions">
              <Link className="button" to="/agents/new" search={{ kind: "personal" }}>
                Personal agent
              </Link>
              <Link className="button" to="/agents/new" search={{ kind: "workspace" }}>
                Workspace agent
              </Link>
            </div>
          )}
        </div>
      </div>
    </PageFrame>
  );
}
