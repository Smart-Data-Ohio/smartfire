import { type FormEvent, use, useEffect, useId, useState } from "react";
import type { SummaryAgent } from "../../gen/SummaryAgent.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { toast } from "../../ui/toast-store.ts";
import { SettingsContext, SettingsGroup, toastFailure } from "./settings-parts.tsx";

const MAX_PROMPT_CHARS = 2000;

/** Compact personal summary preferences: preferred eligible agent and optional prompt. */
export function SummaryPreferencesGroup() {
  const ctx = use(SettingsContext);

  const current = ctx?.settings.summary ?? {
    summaryAgentId: null,
    summaryPrompt: "",
    maxPromptChars: MAX_PROMPT_CHARS,
  };

  const [agents, setAgents] = useState<readonly SummaryAgent[] | null>(null);

  const [agentId, setAgentId] = useState<string>(
    current.summaryAgentId === null ? "" : String(current.summaryAgentId),
  );

  const [prompt, setPrompt] = useState(current.summaryPrompt);

  const [saving, setSaving] = useState(false);
  const selectId = useId();
  const promptId = useId();

  useEffect(() => {
    setAgentId(current.summaryAgentId === null ? "" : String(current.summaryAgentId));
    setPrompt(current.summaryPrompt);
  }, [current.summaryAgentId, current.summaryPrompt]);

  const hasSettings = ctx !== null;

  useEffect(() => {
    if (!hasSettings) {
      return;
    }

    let active = true;

    void actions.summaries.agents().then(
      (list) => {
        if (active) setAgents(list.agents);
      },
      () => {
        if (active) setAgents([]);
      },
    );

    return () => {
      active = false;
    };
  }, [hasSettings]);

  if (ctx === null) {
    return null;
  }

  const submit = (event: FormEvent) => {
    event.preventDefault();
    setSaving(true);
    void actions.summaries
      .updateSettings({
        summaryAgentId: agentId === "" ? null : Number(agentId),
        summaryPrompt: prompt,
      })
      .then(
        (next) => {
          ctx.replace(next);
          toast({ title: "Summary settings saved", tone: "success" });
        },
        (error: Error) => toastFailure("Couldn't save summary settings", error),
      )
      .finally(() => setSaving(false));
  };

  const listed = agentId === "" || agents?.some((agent) => String(agent.id) === agentId) === true;

  const dirty =
    agentId !== (current.summaryAgentId === null ? "" : String(current.summaryAgentId)) ||
    prompt !== current.summaryPrompt;

  return (
    <SettingsGroup title="Summaries">
      <form className="settings-form" onSubmit={submit}>
        <div className="field">
          <label className="field-label" htmlFor={selectId}>
            Summary agent
          </label>
          <select
            id={selectId}
            className="input"
            value={agentId}
            onChange={(event) => setAgentId(event.target.value)}
          >
            <option value="">Automatic</option>
            {listed ? null : (
              <option value={agentId}>{agents === null ? "Loading…" : "Unavailable agent"}</option>
            )}
            {agents?.map((agent) => (
              <option key={agent.id} value={String(agent.id)}>
                {agent.name}
                {agent.source === "workspace_default" ? " (workspace)" : ""}
              </option>
            ))}
          </select>
        </div>
        <div className="field">
          <label className="field-label" htmlFor={promptId}>
            Instructions
          </label>
          <textarea
            id={promptId}
            className="input settings-textarea"
            rows={3}
            maxLength={current.maxPromptChars}
            value={prompt}
            onChange={(event) => setPrompt(event.target.value)}
          />
        </div>
        <div className="settings-actions">
          <Button type="submit" variant="primary" loading={saving} disabled={saving || !dirty}>
            Save
          </Button>
        </div>
      </form>
    </SettingsGroup>
  );
}
