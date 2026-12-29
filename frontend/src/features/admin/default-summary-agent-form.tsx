import { type FormEvent, useEffect, useId, useState } from "react";
import type { Workspace } from "../../gen/Workspace.ts";
import { useStore } from "../../store/store.ts";
import { admin } from "../../sync/admin.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { toast } from "../../ui/toast-store.ts";
import { useBusy } from "../settings/settings-parts.tsx";
import { adminFailure, useAdmin } from "./admin-parts.tsx";

/** Admin setting for the optional workspace fallback summary agent. */
export function DefaultSummaryAgentForm({ workspace }: { readonly workspace: Workspace }) {
  const { replace } = useAdmin();
  const rows = useStore((state) => state.agents.rows);
  const users = useStore((state) => state.users);

  const [value, setValue] = useState(
    workspace.defaultSummaryAgentId === null ? "" : String(workspace.defaultSummaryAgentId),
  );

  const { busy, track } = useBusy();
  const selectId = useId();

  useEffect(() => {
    void actions.agents.loadDirectory().catch(() => undefined);
  }, []);

  useEffect(() => {
    setValue(
      workspace.defaultSummaryAgentId === null ? "" : String(workspace.defaultSummaryAgentId),
    );
  }, [workspace.defaultSummaryAgentId]);

  // The saved agent stays listed once it's paused or suspended, so the form shows what's set.
  const workspaceAgents = Object.values(rows)
    .filter(
      (row) =>
        String(row.agentId) === value ||
        (row.kind === "workspace" && !row.paused && !row.suspended),
    )
    .map((row) => ({
      id: row.agentId,
      name: users[row.userId]?.name ?? `Agent ${row.agentId}`,
    }))
    .sort((a, b) => a.name.localeCompare(b.name));

  const listed = value === "" || workspaceAgents.some((agent) => String(agent.id) === value);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const defaultSummaryAgentId = value === "" ? null : Number(value);

    void track(
      "summary-agent",
      admin.updateWorkspace({ defaultSummaryAgentId }).then(
        (next) => {
          replace(next);
          toast({ title: "Default summary agent saved", tone: "success" });
        },
        (error: Error) => adminFailure("Couldn't save default summary agent", error),
      ),
    );
  };

  const dirty =
    value !==
    (workspace.defaultSummaryAgentId === null ? "" : String(workspace.defaultSummaryAgentId));

  return (
    <form className="settings-form settings-inline" onSubmit={submit}>
      <div className="field">
        <label className="field-label" htmlFor={selectId}>
          Default summary agent
        </label>
        <select
          id={selectId}
          className="input"
          value={value}
          onChange={(event) => setValue(event.target.value)}
        >
          <option value="">None</option>
          {listed ? null : <option value={value}>{`Agent ${value}`}</option>}
          {workspaceAgents.map((agent) => (
            <option key={agent.id} value={String(agent.id)}>
              {agent.name}
            </option>
          ))}
        </select>
      </div>
      <Button
        type="submit"
        variant="primary"
        loading={busy("summary-agent")}
        disabled={busy("summary-agent") || !dirty}
      >
        Save summary agent
      </Button>
    </form>
  );
}
