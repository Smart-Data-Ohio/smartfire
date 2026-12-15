import { Link } from "@tanstack/react-router";
import { useCallback, useEffect, useState } from "react";
import type { SlackPersonal } from "../../gen/SlackPersonal.ts";
import { slack } from "../../sync/admin.ts";
import { Button } from "../../ui/button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { LiveStatus } from "../../ui/live-status.tsx";
import { toast } from "../../ui/toast-store.ts";
import { adminFailure, Confirm } from "../admin/admin-parts.tsx";
import { useConfirmFirst } from "../auth/confirm-first.ts";
import { PaneError, PaneListSkeleton } from "../panes/pane-states.tsx";
import { SettingsGroup, SettingsPage, useBusy } from "../settings/settings-parts.tsx";
import { PersonalSlackImportModal } from "./personal-slack-import-modal.tsx";
import { CONFIRM, personalConnectionSentence } from "./slack-format.ts";
import { SlackImportFacts } from "./slack-guide.tsx";
import { activeImport, rememberResume, takeResume } from "./slack-import-flow.ts";
import { RecentImports, recentImports } from "./slack-recent-imports.tsx";
import { SlackRunView, useRunId } from "./slack-run.tsx";
import "../admin/admin.css";
import "./slack.css";

/** How many imports the page lists. */
const RECENT_LIMIT = 10;

type Load =
  | { readonly status: "loading" }
  | { readonly status: "error"; readonly message: string }
  | { readonly status: "ready"; readonly page: SlackPersonal };

interface Ask {
  readonly title: string;
  readonly message: string;
  readonly label: string;
  readonly danger: boolean;
  readonly run: () => void;
}

/** Back to the integrations, where the Slack import card is. */
function IntegrationsBack() {
  return (
    <Link to="/settings/integrations" className="settings-classic-link slack-back">
      <Icon name="chevron-left" size={14} />
      Integrations
    </Link>
  );
}

/**
 * Import from Slack: the person's own Slack connection, the DM import modal, and their imports.
 * Connecting goes through Slack's OAuth on the classic routes and reopens the modal on the way back.
 */
export function PersonalSlackSection() {
  const { confirmLink } = useConfirmFirst();
  const [load, setLoad] = useState<Load>({ status: "loading" });
  const [modalOpen, setModalOpen] = useState(false);
  const [ask, setAsk] = useState<Ask | null>(null);
  const { busy, track } = useBusy();

  const fetchPage = useCallback(() => {
    slack.personal().then(
      (page) => setLoad({ status: "ready", page }),
      (error: Error) => setLoad({ status: "error", message: error.message }),
    );
  }, []);

  useEffect(fetchPage, [fetchPage]);

  const page = load.status === "ready" ? load.page : null;
  const connected = page?.connection.state === "connected";

  useEffect(() => {
    if (connected && takeResume("personal")) setModalOpen(true);
  }, [connected]);

  const reload = () => {
    setLoad({ status: "loading" });
    fetchPage();
  };

  const disconnect = () =>
    setAsk({
      title: "Disconnect Slack",
      message: CONFIRM.disconnectPersonal,
      label: "Disconnect Slack",
      danger: true,
      run: () =>
        void track(
          "disconnect",
          slack.disconnect().then(
            ({ notice }) => {
              toast({ title: notice, tone: "success" });
              fetchPage();
            },
            (error: Error) => adminFailure("Couldn't disconnect Slack", error),
          ),
        ),
    });

  const imports = page === null ? [] : recentImports(page.runs, "personal", RECENT_LIMIT);
  const active = page === null ? null : activeImport(page.activeRun, "personal");

  return (
    <SettingsPage
      title="Import from Slack"
      description={
        page === null || !page.teamKnown
          ? undefined
          : "Bring your Slack DMs, group DMs, and notes to self into Smartfire. Each DM stays visible only to its Smartfire members."
      }
    >
      <IntegrationsBack />
      {load.status === "loading" ? <PaneListSkeleton rows={3} /> : null}
      {load.status === "error" ? <PaneError message={load.message} onRetry={reload} /> : null}
      {page !== null && !page.teamKnown ? (
        <LiveStatus className="settings-callout text-muted">
          An administrator needs to set up Slack import first.
        </LiveStatus>
      ) : null}
      {page?.teamKnown === true ? (
        <>
          <SettingsGroup title="Your Slack connection">
            <p>{personalConnectionSentence(page.connection)}</p>
            <div className="settings-actions">
              {active !== null ? (
                <Button variant="primary" icon="loader-circle" onClick={() => setModalOpen(true)}>
                  View active import
                </Button>
              ) : connected ? (
                <Button variant="primary" icon="download" onClick={() => setModalOpen(true)}>
                  Import DMs from Slack
                </Button>
              ) : null}
              <a
                className="button"
                data-variant={connected || active !== null ? "secondary" : "primary"}
                href={page.connectPath}
                onClick={(event) => {
                  rememberResume("personal");
                  confirmLink(event);
                }}
              >
                {connected ? "Reconnect Slack" : "Connect Slack"}
              </a>
              {connected ? (
                <Button
                  variant="danger"
                  loading={busy("disconnect")}
                  disabled={busy()}
                  onClick={disconnect}
                >
                  Disconnect Slack
                </Button>
              ) : null}
            </div>
          </SettingsGroup>
          <SettingsGroup title="Your imports">
            {imports.length === 0 ? (
              <p className="text-muted">No imports yet.</p>
            ) : (
              <RecentImports
                admin={false}
                runs={imports}
                label="Your imports"
                onAsk={(next) => setAsk({ ...next, danger: true })}
                onChanged={fetchPage}
              />
            )}
          </SettingsGroup>
          <SettingsGroup title="Good to know">
            <SlackImportFacts />
          </SettingsGroup>
          <PersonalSlackImportModal
            open={modalOpen}
            onOpenChange={setModalOpen}
            onChanged={fetchPage}
          />
        </>
      ) : null}
      <Confirm ask={ask} onCancel={() => setAsk(null)} />
    </SettingsPage>
  );
}

/** One of the person's own runs. */
export function PersonalSlackRunSection() {
  const runId = useRunId();

  return <SlackRunView key={runId} admin={false} runId={runId} />;
}
