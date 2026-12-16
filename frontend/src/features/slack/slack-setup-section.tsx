import { Link } from "@tanstack/react-router";
import { type FormEvent, useCallback, useEffect, useRef, useState } from "react";
import type { SlackRunRow } from "../../gen/SlackRunRow.ts";
import type { SlackSetup } from "../../gen/SlackSetup.ts";
import { slack } from "../../sync/admin.ts";
import { Button } from "../../ui/button.tsx";
import { TextField } from "../../ui/text-field.tsx";
import { toast } from "../../ui/toast-store.ts";
import {
  AdministratorsOnly,
  adminFailure,
  Confirm,
  copy,
  keepDraft,
  takeDraft,
  useAdmin,
} from "../admin/admin-parts.tsx";
import { useConfirmFirst } from "../auth/confirm-first.ts";
import { leftToConfirm, stoppedAtConfirmation } from "../auth/confirmation.ts";
import { PaneError, PaneListSkeleton } from "../panes/pane-states.tsx";
import { FieldError, SettingsGroup, SettingsPage, useBusy } from "../settings/settings-parts.tsx";
import { AdminSlackImportModal } from "./admin-slack-import-modal.tsx";
import { activeRunSentence, adminConnectionSentence, CONFIRM, optional } from "./slack-format.ts";
import { activeImport, rememberResume, takeResume } from "./slack-import-flow.ts";
import { RecentImports, recentImports } from "./slack-recent-imports.tsx";
import "../admin/admin.css";
import "./slack.css";

/** How many imports the setup page lists before "All import runs". */
const RECENT_LIMIT = 5;

/** Where the Client ID waits while the classic page confirms the password (never the secret). */
const DRAFT_KEY = "smartfire.draft.admin-slack-client-id";

type Load =
  | { readonly status: "loading" }
  | { readonly status: "error"; readonly message: string }
  | { readonly status: "ready"; readonly setup: SlackSetup };

interface Ask {
  readonly title: string;
  readonly message: string;
  readonly label: string;
  readonly danger: boolean;
  readonly run: () => void;
}

/** Step 1: the manifest to create the Slack app from. */
function Manifest({ manifest }: { readonly manifest: string }) {
  const shown = useRef<HTMLElement>(null);

  return (
    <SettingsGroup
      title="1. Create the Slack app"
      description="Create an internal app from this manifest, then copy its Client ID and Client Secret below."
    >
      <ol className="slack-steps">
        <li>
          Open{" "}
          <a href="https://api.slack.com/apps" target="_blank" rel="noopener">
            api.slack.com/apps
          </a>{" "}
          and choose <strong>Create New App → From a manifest</strong>.
        </li>
        <li>Pick the Slack workspace, paste the manifest, and create the app.</li>
        <li>
          Open <strong>Basic Information</strong> and copy the <strong>Client ID</strong> and{" "}
          <strong>Client Secret</strong>.
        </li>
      </ol>
      <p className="settings-label">
        App manifest <span className="text-faint">(user scopes only, no bot user or events)</span>
      </p>
      <section aria-label="App manifest">
        <pre
          className="slack-manifest"
          // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- the manifest scrolls; focus lets a keyboard scroll it
          tabIndex={0}
        >
          <code ref={shown}>{manifest}</code>
        </pre>
      </section>
      <div className="settings-actions">
        <Button icon="copy" onClick={() => copy(manifest, "Manifest", shown.current)}>
          Copy manifest
        </Button>
      </div>
    </SettingsGroup>
  );
}

/** Step 2: the Client ID and the write-only Client Secret. */
function Credentials({
  setup,
  onSaved,
}: {
  readonly setup: SlackSetup;
  readonly onSaved: (setup: SlackSetup) => void;
}) {
  const [clientId, setClientId] = useState(setup.clientId ?? "");
  const [secret, setSecret] = useState("");
  const [error, setError] = useState<string | undefined>();
  const { busy, track } = useBusy();
  // Whether the kept draft was taken: once, even when Strict Mode runs the effect twice.
  const taken = useRef(false);

  useEffect(() => {
    if (taken.current) {
      return;
    }

    taken.current = true;

    const kept = takeDraft(DRAFT_KEY);

    if (kept !== null) {
      setClientId(kept);
      toast({
        title: "Your Client ID is back",
        description: "Paste the secret again and save.",
      });
    }
  }, []);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    setError(undefined);
    void track(
      "save",
      slack.saveCredentials({ clientId, clientSecret: optional(secret) }).then(
        (change) => {
          setSecret("");
          onSaved(change.setup);
          toast({ title: change.notice, tone: "success" });
        },
        (failure: Error) => {
          if (leftToConfirm(failure)) {
            keepDraft(DRAFT_KEY, clientId);
          }

          if (stoppedAtConfirmation(failure)) {
            return;
          }

          setError(failure.message);
        },
      ),
    );
  };

  return (
    <SettingsGroup
      title="2. Save credentials"
      description={
        setup.configured
          ? `Credentials saved${setup.configuredBy === null ? "" : ` by ${setup.configuredBy}`}. The secret is write-only: paste a new one to replace it.`
          : "Paste the Client ID and Client Secret from the app's Basic Information page."
      }
    >
      <form className="settings-form" onSubmit={submit}>
        <FieldError message={error} />
        <TextField
          label="Client ID"
          value={clientId}
          required
          autoComplete="off"
          onChange={(event) => setClientId(event.target.value)}
        />
        <TextField
          label="Client Secret (never shown again)"
          type="password"
          value={secret}
          autoComplete="new-password"
          placeholder={
            setup.configured
              ? "Saved. Paste a new secret to replace it"
              : "Client secret from Basic Information"
          }
          onChange={(event) => setSecret(event.target.value)}
        />
        <div className="settings-actions">
          <Button type="submit" variant="primary" loading={busy("save")} disabled={busy("save")}>
            {setup.configured ? "Save new credentials" : "Save credentials"}
          </Button>
        </div>
      </form>
    </SettingsGroup>
  );
}

/**
 * Slack import: the Slack app's setup (its manifest and credentials, folded away once saved), the
 * administrator's Slack connection, the channel import modal, and the recent imports. Connecting
 * goes through Slack's OAuth on the classic routes and reopens the modal on the way back.
 */
export function SlackSetupSection() {
  const { workspace } = useAdmin();
  const { confirmLink } = useConfirmFirst();
  const [load, setLoad] = useState<Load>({ status: "loading" });
  const [runs, setRuns] = useState<readonly SlackRunRow[]>([]);
  const [modalOpen, setModalOpen] = useState(false);
  const [ask, setAsk] = useState<Ask | null>(null);
  const { busy, track } = useBusy();

  const fetchSetup = useCallback(() => {
    slack.setup().then(
      (setup) => setLoad({ status: "ready", setup }),
      (error: Error) => setLoad({ status: "error", message: error.message }),
    );
  }, []);

  const fetchRuns = useCallback(() => {
    slack.runs().then(
      (list) => setRuns(list.runs),
      // The list is a convenience here: "All import runs" shows the failure.
      () => undefined,
    );
  }, []);

  useEffect(() => {
    if (!workspace.canAdminister) return;

    fetchSetup();
    fetchRuns();
  }, [fetchRuns, fetchSetup, workspace.canAdminister]);

  const ready = load.status === "ready";
  const connected = ready && load.setup.connection.state === "connected";

  useEffect(() => {
    if (connected && takeResume("admin")) setModalOpen(true);
  }, [connected]);

  if (!workspace.canAdminister) {
    return <AdministratorsOnly />;
  }

  const reload = () => {
    setLoad({ status: "loading" });
    fetchSetup();
  };

  const changed = () => {
    fetchSetup();
    fetchRuns();
  };

  const replace = (setup: SlackSetup) => setLoad({ status: "ready", setup });

  const disconnect = () =>
    setAsk({
      title: "Disconnect Slack",
      message: CONFIRM.disconnectAdmin,
      label: "Disconnect Slack",
      danger: true,
      run: () =>
        void track(
          "disconnect",
          slack.disconnect().then(
            ({ notice }) => {
              toast({ title: notice, tone: "success" });
              fetchSetup();
            },
            (error: Error) => adminFailure("Couldn't disconnect Slack", error),
          ),
        ),
    });

  const remove = () =>
    setAsk({
      title: "Remove Slack credentials",
      message: CONFIRM.removeCredentials,
      label: "Remove Slack credentials",
      danger: true,
      run: () =>
        void track(
          "remove",
          slack.removeCredentials().then(
            (change) => {
              replace(change.setup);
              toast({ title: change.notice, tone: "success" });
            },
            (error: Error) => adminFailure("Couldn't remove the credentials", error),
          ),
        ),
    });

  const setup = ready ? load.setup : null;
  const imports = recentImports(runs, "workspace", RECENT_LIMIT);

  const appSetup =
    setup === null ? null : (
      <>
        <Manifest manifest={setup.manifest} />
        <Credentials setup={setup} onSaved={replace} />
      </>
    );

  return (
    <SettingsPage
      title="Slack import"
      description="Bring active channels from your Slack workspace into Smartfire. Choose which channels to merge or create as new rooms, and undo any import."
    >
      {load.status === "loading" ? <PaneListSkeleton rows={4} /> : null}
      {load.status === "error" ? <PaneError message={load.message} onRetry={reload} /> : null}
      {setup === null ? null : (
        <>
          {setup.configured ? (
            <details className="slack-setup-details">
              <summary>App setup &amp; credentials</summary>
              {appSetup}
            </details>
          ) : (
            appSetup
          )}
          <SettingsGroup
            title={setup.configured ? "Your Slack connection" : "3. Connect your Slack account"}
          >
            <p>{adminConnectionSentence(setup.connection, setup.teamName)}</p>
            <div className="settings-actions">
              <a
                className="button"
                data-variant={connected ? "secondary" : "primary"}
                href={setup.connectPath}
                onClick={(event) => {
                  rememberResume("admin");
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
          <SettingsGroup
            title="Import channels"
            description="Public channels, and the private channels you're in, active in the last 6 months. Files stay in Slack."
          >
            <ImportEntry setup={setup} connected={connected} onOpen={() => setModalOpen(true)} />
          </SettingsGroup>
          <SettingsGroup title="Recent imports">
            {imports.length === 0 ? (
              <p className="text-muted">No channel imports yet.</p>
            ) : (
              <RecentImports
                admin
                runs={imports}
                label="Recent imports"
                onAsk={(next) => setAsk({ ...next, danger: true })}
                onChanged={changed}
              />
            )}
            <div className="settings-actions">
              <Link to="/admin/slack/runs" className="button" data-variant="secondary">
                All import runs
              </Link>
            </div>
          </SettingsGroup>
          {setup.configured ? (
            <SettingsGroup
              title="Remove Slack credentials"
              description="Deletes the app credentials and disconnects every member. Run history stays. Unavailable while an import is running."
            >
              <div className="settings-actions">
                <Button
                  variant="danger"
                  loading={busy("remove")}
                  disabled={busy()}
                  onClick={remove}
                >
                  Remove Slack credentials
                </Button>
              </div>
            </SettingsGroup>
          ) : null}
          <AdminSlackImportModal
            open={modalOpen}
            onOpenChange={setModalOpen}
            setup={setup}
            onChanged={changed}
          />
        </>
      )}
      <Confirm ask={ask} onCancel={() => setAsk(null)} />
    </SettingsPage>
  );
}

/** The import group's action: open the modal, follow the active import, or what's missing. */
function ImportEntry({
  setup,
  connected,
  onOpen,
}: {
  readonly setup: SlackSetup;
  readonly connected: boolean;
  readonly onOpen: () => void;
}) {
  if (activeImport(setup.activeRun, "workspace") !== null) {
    return (
      <div className="settings-actions">
        <Button variant="primary" icon="loader-circle" onClick={onOpen}>
          View active import
        </Button>
      </div>
    );
  }

  if (setup.activeRun !== null) {
    return (
      <p>
        {activeRunSentence(setup.activeRun)}{" "}
        <Link to="/admin/slack/runs/$runId" params={{ runId: `${setup.activeRun.id}` }}>
          View the run
        </Link>
        .
      </p>
    );
  }

  if (!setup.teamKnown || !connected) {
    return (
      <p className="text-muted">
        {setup.configured
          ? "Connect your Slack account first."
          : "Save the app's credentials and connect your Slack account first."}
      </p>
    );
  }

  return (
    <>
      <div className="settings-actions">
        <Button variant="primary" icon="download" onClick={onOpen}>
          Import channels
        </Button>
      </div>
      {setup.otherImportActive ? (
        // Says nothing about whose import it is or what it brings over.
        <p className="settings-hint text-muted">
          Another Slack import is currently running. You can scan channels now, and start importing
          once it finishes.
        </p>
      ) : null}
    </>
  );
}
