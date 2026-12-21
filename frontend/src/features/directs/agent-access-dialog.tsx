import { useState } from "react";
import type { DirectAgentRequest } from "../../gen/DirectAgentRequest.ts";
import { type DirectAgentChange, directs } from "../../sync/directs.ts";
import { Button } from "../../ui/button.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { useLoad } from "../events/use-load.ts";
import "./directs.css";

interface AgentAccessDialogProps {
  readonly roomId: number;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}

function statusOf(request: DirectAgentRequest): string {
  if (request.active) return "Access granted";

  if (request.approvalCount === request.participantCount) return "Access paused";

  if (!request.approvalsEnabled) return "Approvals paused";

  return request.approved ? "You approved" : "Awaiting your approval";
}

function stopLabel(request: DirectAgentRequest): string {
  if (request.approvalCount === request.participantCount) return "Revoke access";

  return request.approved ? "Cancel request" : "Decline";
}

function AccessPanel({
  roomId,
  busy,
  setBusy,
}: {
  readonly roomId: number;
  readonly busy: boolean;
  readonly setBusy: (busy: boolean) => void;
}) {
  const { state, reload, begin } = useLoad(String(roomId), () => directs.agentAccess(roomId));
  const [problem, setProblem] = useState<string | null>(null);

  if (state.status === "loading") return <p role="status">Loading agent access…</p>;

  if (state.status === "error") {
    return (
      <div className="direct-access">
        <p role="alert">{state.message}</p>
        <Button onClick={reload}>Try again</Button>
      </div>
    );
  }

  const change = (action: DirectAgentChange) => {
    if (busy) return;

    const update = begin();
    setBusy(true);
    setProblem(null);
    directs.agentAccess(roomId, action).then(
      (value) => {
        setBusy(false);
        update.land(value);
      },
      (error: Error) => {
        setBusy(false);
        setProblem(error.message);
        update.reread();
      },
    );
  };

  const { eligible, requests, agents } = state.value;

  const awaitingOthers = requests.some(
    (request) =>
      request.approved &&
      request.approvalsEnabled &&
      request.approvalCount < request.participantCount,
  );

  return (
    <div className="direct-access" aria-busy={busy}>
      <p>
        Access covers all of the agent’s connections and tokens. Anyone here can revoke it. If
        anyone joins or leaves, everyone must agree again. The agent may keep what it already read.
      </p>
      {agents.length > 0 || awaitingOthers ? (
        <p>
          Requests don’t send notifications, mark the DM unread or reopen it if someone closed it.
          Ask everyone else to open Agent access in this DM.
        </p>
      ) : null}
      {problem === null ? null : (
        <p className="picker-error" role="alert">
          {problem}
        </p>
      )}
      {requests.map((request) => (
        <section className="direct-access-row" key={request.id} aria-label={request.agentName}>
          <div>
            <strong>
              <bdi>{request.agentName}</bdi>
            </strong>{" "}
            <span className="text-muted">#{request.agentId}</span> · Owned by{" "}
            <bdi>{request.ownerName}</bdi>
            <p className="text-muted" role="status">
              {statusOf(request)} · {request.approvalCount} of {request.participantCount} approved
            </p>
          </div>
          <div className="direct-access-actions">
            {request.approvalsEnabled && !request.approved ? (
              <Button
                variant="primary"
                disabled={busy}
                onClick={() => change({ kind: "approve", requestId: request.id })}
              >
                Approve
              </Button>
            ) : null}
            <Button
              disabled={busy}
              onClick={() => change({ kind: "revoke", requestId: request.id })}
            >
              {stopLabel(request)}
            </Button>
          </div>
        </section>
      ))}
      {!eligible ? (
        <p className="text-muted">New requests are unavailable in this conversation.</p>
      ) : agents.length > 0 ? (
        <>
          <p>Requesting access for your agent counts as your approval.</p>
          {agents.map((agent) => (
            <section className="direct-access-row" key={agent.id} aria-label={agent.name}>
              <div>
                <strong>
                  <bdi>{agent.name}</bdi>
                </strong>{" "}
                <span className="text-muted">#{agent.id}</span>
              </div>
              <Button
                disabled={busy}
                onClick={() => change({ kind: "request", agentId: agent.id })}
              >
                Request access
              </Button>
            </section>
          ))}
        </>
      ) : requests.length === 0 ? (
        <p className="text-muted">
          No agents have access. Connect or manage personal agents in Settings → Agents.
        </p>
      ) : null}
      <Button variant="link" disabled={busy} onClick={reload}>
        Refresh access
      </Button>
    </div>
  );
}

export default function AgentAccessDialog({ roomId, open, onOpenChange }: AgentAccessDialogProps) {
  const [busy, setBusy] = useState(false);

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!busy) onOpenChange(next);
      }}
      dirty={busy}
      title="Agent access"
      description="Everyone must agree before an agent can read past and future text from current participants in this DM. It can’t post or see files, threads, forwards or system notes."
      footer={
        <Button loading={busy} loadingLabel="Updating access…" onClick={() => onOpenChange(false)}>
          Done
        </Button>
      }
    >
      {open ? <AccessPanel roomId={roomId} busy={busy} setBusy={setBusy} /> : null}
    </Dialog>
  );
}
