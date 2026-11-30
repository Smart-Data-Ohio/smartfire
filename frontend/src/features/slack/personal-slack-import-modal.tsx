import { type MouseEvent, useEffect, useReducer, useState } from "react";
import type { SlackCatalogDm } from "../../gen/SlackCatalogDm.ts";
import type { SlackCatalogPeer } from "../../gen/SlackCatalogPeer.ts";
import type { SlackPersonal } from "../../gen/SlackPersonal.ts";
import type { SlackPersonalCatalog } from "../../gen/SlackPersonalCatalog.ts";
import type { SlackSmartfireUser } from "../../gen/SlackSmartfireUser.ts";
import { slack } from "../../sync/admin.ts";
import { Button } from "../../ui/button.tsx";
import { Checkbox } from "../../ui/checkbox.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { toast } from "../../ui/toast-store.ts";
import { adminFailure, Confirm } from "../admin/admin-parts.tsx";
import { useConfirmFirst } from "../auth/confirm-first.ts";
import { useBusy } from "../settings/settings-parts.tsx";
import { CONFIRM, personalConnectionSentence } from "./slack-format.ts";
import {
  checkDms,
  coverageLabel,
  DEFAULT_DM_FILTER,
  type DmChoice,
  type DmChoices,
  type DmFilter,
  dmAudience,
  dmProblem,
  dmShown,
  dmSummaryLine,
  dmTitle,
  importedDms,
  mapPeer,
  mappedPeers,
  personalImportBody,
  plural,
  scanFraction,
  selectedDms,
  shortAgo,
  TIME_WINDOWS,
  windowPhrase,
} from "./slack-import-choices.ts";
import {
  activeImport,
  type PersonalFlow,
  personalFlow,
  personalOpening,
  personalStepKey,
  rememberResume,
} from "./slack-import-flow.ts";
import {
  ImportRunBody,
  ImportRunFooter,
  type ModalAsk,
  Pill,
  ProgressBar,
  SCAN_POLL_MS,
  Segmented,
  StepBar,
  StepNotice,
  useImportRun,
  usePolling,
} from "./slack-import-parts.tsx";
import "./slack.css";

const STEPS = [
  { key: "connect", label: "Connect Slack" },
  { key: "scanning", label: "Scan" },
  { key: "select", label: "Choose DMs" },
  { key: "importing", label: "Import" },
] as const;

const OPENING: PersonalFlow = { step: "loading", next: "scope" };

/**
 * A person's own Slack import in four steps: connect Slack, scan for active DMs, pick a time
 * window, the DMs and who each person is in Smartfire, then follow the import.
 */
export function PersonalSlackImportModal({
  open,
  onOpenChange,
  onChanged,
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  /** An import started, settled or was undone, or Slack was disconnected. */
  readonly onChanged?: () => void;
}) {
  const [flow, dispatch] = useReducer(personalFlow, OPENING);
  const [wasOpen, setWasOpen] = useState(false);
  const [filter, setFilter] = useState<DmFilter>(DEFAULT_DM_FILTER);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [ask, setAsk] = useState<ModalAsk | null>(null);
  const { busy, track } = useBusy();
  const { confirmLink } = useConfirmFirst();
  const changed = () => onChanged?.();

  if (open !== wasOpen) {
    setWasOpen(open);

    if (open) {
      setFilter(DEFAULT_DM_FILTER);
      dispatch({ type: "reset", flow: OPENING });
    }
  }

  const runState = useImportRun(false, flow.step === "importing" ? flow.runId : null, changed);
  const loadingNext = flow.step === "loading" ? flow.next : null;

  useEffect(() => {
    if (!open || loadingNext === null) return;

    let live = true;

    const show = (catalog: SlackPersonalCatalog) => {
      if (live) dispatch({ type: "catalog", catalog });
    };

    const opened = ([page, catalog]: readonly [SlackPersonal, SlackPersonalCatalog | null]) => {
      if (!live) return;

      if (loadingNext === "select" && catalog !== null) {
        show(catalog);

        return;
      }

      switch (personalOpening(page, catalog, Date.now())) {
        case "importing":
          dispatch({ type: "started", runId: activeImport(page.activeRun) ?? 0 });

          return;
        case "connect":
          dispatch({ type: "connect", page });

          return;
        case "catalog":
          if (catalog !== null) show(catalog);

          return;
        case "scan":
          return slack.scanPersonalCatalog({ refresh: false }).then(show);
      }
    };

    setLoadError(null);
    Promise.all([slack.personal(), slack.personalCatalog().catch(() => null)] as const)
      .then(opened)
      .catch((error: Error) => {
        if (live) setLoadError(error.message);
      });

    return () => {
      live = false;
    };
  }, [open, loadingNext]);

  const scanFailing = usePolling(open && flow.step === "scanning", SCAN_POLL_MS, () =>
    slack.personalCatalog().then((catalog) => dispatch({ type: "catalog", catalog })),
  );

  const scan = (refresh: boolean) =>
    void track(
      "scan",
      slack.scanPersonalCatalog({ refresh }).then(
        (catalog) => {
          setFilter(DEFAULT_DM_FILTER);
          dispatch({ type: "catalog", catalog });
        },
        (error: Error) => adminFailure("Couldn't start the scan", error),
      ),
    );

  const cancelScan = () =>
    void track(
      "cancel-scan",
      slack.cancelPersonalCatalog().then(
        (catalog) => dispatch({ type: "catalog", catalog }),
        (error: Error) => adminFailure("Couldn't cancel the scan", error),
      ),
    );

  const close = () => onOpenChange(false);

  const connect = (event: MouseEvent<HTMLAnchorElement>) => {
    rememberResume("personal");
    confirmLink(event);
  };

  const more = () => {
    setFilter(DEFAULT_DM_FILTER);
    dispatch({ type: "more" });
  };

  const disconnect = () =>
    setAsk({
      title: "Disconnect Slack",
      message: CONFIRM.disconnectPersonal,
      label: "Disconnect Slack",
      run: () =>
        void track(
          "disconnect",
          slack.disconnect().then(
            ({ notice }) => {
              toast({ title: notice, tone: "success" });
              changed();
              close();
            },
            (error: Error) => adminFailure("Couldn't disconnect Slack", error),
          ),
        ),
    });

  const body = (() => {
    switch (flow.step) {
      case "loading":
        return loadError === null ? (
          <div className="slack-modal-loading" aria-busy="true">
            <ProgressBar value={null} label="Loading" />
          </div>
        ) : (
          <StepNotice
            title="Couldn't load your Slack import"
            tone="danger"
            actions={<Button onClick={more}>Try again</Button>}
          >
            <p>{loadError}</p>
          </StepNotice>
        );
      case "connect":
        return <ConnectStep page={flow.page} onConnect={connect} />;
      case "scanning":
        return <ScanningStep catalog={flow.catalog} failing={scanFailing} />;
      case "stopped":
        return (
          <StepNotice
            title={flow.catalog.status === "failed" ? "Scan failed" : "Scan cancelled"}
            tone={flow.catalog.status === "failed" ? "danger" : "neutral"}
            actions={
              <Button variant="primary" loading={busy("scan")} onClick={() => scan(false)}>
                Scan again
              </Button>
            }
          >
            {flow.catalog.error === null ? null : <p>{flow.catalog.error}</p>}
          </StepNotice>
        );
      case "select":
        return (
          <SelectStep
            catalog={flow.catalog}
            choices={flow.choices}
            window={flow.window}
            filter={filter}
            onFilter={setFilter}
            onChoices={(choices) => dispatch({ type: "choices", choices })}
            onWindow={(window) => dispatch({ type: "window", window })}
            onRescan={() => scan(true)}
          />
        );
      case "importing":
        return <ImportRunBody state={runState} noun="conversation" onOpenRoom={close} />;
    }
  })();

  const footer = (() => {
    switch (flow.step) {
      case "loading":
      case "connect":
      case "stopped":
        return (
          <Button variant="secondary" onClick={close}>
            Close
          </Button>
        );
      case "scanning":
        return (
          <>
            <Button variant="secondary" onClick={close}>
              Close
            </Button>
            <Button loading={busy("cancel-scan")} disabled={busy()} onClick={cancelScan}>
              Cancel scan
            </Button>
          </>
        );
      case "select": {
        const start = personalImportBody(
          flow.catalog,
          flow.choices,
          filter.showImported,
          flow.window,
        );

        const count = selectedDms(
          flow.catalog.conversations,
          flow.choices,
          filter.showImported,
        ).length;

        return (
          <>
            <p className="slack-footer-summary" aria-live="polite">
              {dmSummaryLine(count)} · {windowPhrase(flow.window)} · No files
            </p>
            <Button variant="secondary" onClick={close}>
              Close
            </Button>
            <Button
              variant="primary"
              loading={busy("start")}
              disabled={start === null || busy()}
              onClick={() => {
                if (start === null) return;

                void track(
                  "start",
                  slack.startPersonalDmImport(start).then(
                    (change) => {
                      toast({ title: change.notice, tone: "success" });
                      dispatch({ type: "started", runId: change.run.id });
                      changed();
                    },
                    (error: Error) => adminFailure("Couldn't start the import", error),
                  ),
                );
              }}
            >
              Start import
            </Button>
          </>
        );
      }

      case "importing":
        return (
          <ImportRunFooter
            state={runState}
            moreLabel="Import remaining DMs"
            onMore={more}
            onClose={close}
            onAsk={setAsk}
            extra={
              <Button
                variant="ghost"
                size="sm"
                loading={busy("disconnect")}
                disabled={busy()}
                onClick={disconnect}
              >
                Disconnect Slack
              </Button>
            }
          />
        );
    }
  })();

  return (
    <>
      <Dialog
        open={open}
        onOpenChange={onOpenChange}
        size="lg"
        title="Import your Slack DMs"
        dirty={flow.step === "select"}
        footer={footer}
      >
        <div className="slack-modal">
          <StepBar steps={STEPS} current={personalStepKey(flow)} />
          {body}
        </div>
      </Dialog>
      <Confirm ask={ask === null ? null : { ...ask, danger: true }} onCancel={() => setAsk(null)} />
    </>
  );
}

function ConnectStep({
  page,
  onConnect,
}: {
  readonly page: SlackPersonal;
  readonly onConnect: (event: MouseEvent<HTMLAnchorElement>) => void;
}) {
  if (!page.teamKnown) {
    return (
      <StepNotice title="Slack import isn't set up yet">
        <p>An administrator needs to set up Slack import first.</p>
      </StepNotice>
    );
  }

  return (
    <div className="slack-step">
      <ul className="slack-checklist">
        <li>
          <Icon name="check" size={14} />
          Brings over your 1:1 DMs, group DMs, and notes to self
        </li>
        <li>
          <Icon name="check" size={14} />
          Merges into the DMs you already have in Smartfire
        </li>
        <li>
          <Icon name="check" size={14} />
          Choose how far back to go, up to 6 months. Files stay in Slack.
        </li>
      </ul>
      {page.connection.state === "rejected" ? (
        <p className="slack-error">{personalConnectionSentence(page.connection)}</p>
      ) : null}
      <div className="slack-step-actions">
        <a
          className="button"
          data-variant="primary"
          data-autofocus
          href={page.connectPath}
          onClick={onConnect}
        >
          {page.connection.state === "rejected" ? "Reconnect Slack" : "Connect Slack"}
        </a>
      </div>
      <p className="text-muted">
        You'll sign in to Slack, then come straight back here to scan your DMs.
      </p>
    </div>
  );
}

function ScanningStep({
  catalog,
  failing,
}: {
  readonly catalog: SlackPersonalCatalog;
  readonly failing: boolean;
}) {
  const total = catalog.totalCount;

  return (
    <div className="slack-step" aria-live="polite">
      <h3 className="slack-subheading">Scanning Slack for active DMs</h3>
      <ProgressBar value={total === 0 ? null : scanFraction(catalog)} label="Scan progress" />
      <p className="slack-scan-count">
        {total === 0
          ? "Listing conversations…"
          : `Checked ${catalog.checkedCount} of ${plural(total, "conversation")}`}
      </p>
      <dl className="slack-scan-stats">
        <div>
          <dt>Active</dt>
          <dd>{catalog.conversations.length}</dd>
        </div>
        <div>
          <dt>Empty, skipped</dt>
          <dd>{catalog.skippedEmpty}</dd>
        </div>
        <div>
          <dt>Quiet 6+ months, skipped</dt>
          <dd>{catalog.skippedStale}</dd>
        </div>
      </dl>
      <p className="text-muted">You can close this while the scan runs in the background.</p>
      {failing ? (
        <p className="slack-error">
          Connection lost while checking scan progress. Close and reopen to check on it.
        </p>
      ) : null}
    </div>
  );
}

function SelectStep({
  catalog,
  choices,
  window,
  filter,
  onFilter,
  onChoices,
  onWindow,
  onRescan,
}: {
  readonly catalog: SlackPersonalCatalog;
  readonly choices: DmChoices;
  readonly window: (typeof TIME_WINDOWS)[number]["value"];
  readonly filter: DmFilter;
  readonly onFilter: (filter: DmFilter) => void;
  readonly onChoices: (choices: DmChoices) => void;
  readonly onWindow: (window: (typeof TIME_WINDOWS)[number]["value"]) => void;
  readonly onRescan: () => void;
}) {
  const now = Date.now();
  const imported = importedDms(catalog.conversations);
  const shown = catalog.conversations.filter((dm) => dmShown(dm, filter));
  const shownIds = shown.map((dm) => dm.id);
  const remaining = catalog.conversations.length - imported;

  const update = (id: string, choice: DmChoice) => onChoices({ ...choices, [id]: choice });

  return (
    <div className="slack-select">
      <div className="slack-toolbar">
        <div className="slack-window">
          <span className="slack-window-label" aria-hidden="true">
            How far back
          </span>
          <Segmented
            label="How far back"
            options={TIME_WINDOWS}
            value={window}
            onChange={onWindow}
          />
        </div>
        {catalog.conversations.length === 0 ? null : (
          <>
            <input
              type="search"
              className="input slack-search"
              placeholder="Search people"
              aria-label="Search people"
              value={filter.query}
              onChange={(event) => onFilter({ ...filter, query: event.target.value })}
            />
            <div className="slack-toolbar-actions">
              <Button
                size="sm"
                variant="ghost"
                onClick={() => onChoices(checkDms(catalog.conversations, choices, shownIds, true))}
              >
                Select all matched
              </Button>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => onChoices(checkDms(catalog.conversations, choices, shownIds, false))}
              >
                Select none
              </Button>
              <Button size="sm" variant="ghost" icon="refresh-cw" onClick={onRescan}>
                Refresh from Slack
              </Button>
            </div>
            {imported > 0 ? (
              <Checkbox
                checked={filter.showImported}
                onCheckedChange={(showImported) => onFilter({ ...filter, showImported })}
                label={`Show ${imported} already imported`}
              />
            ) : null}
          </>
        )}
      </div>
      {catalog.conversations.length === 0 ? (
        <StepNotice
          title="No active DMs found"
          actions={<Button onClick={onRescan}>Scan again</Button>}
        >
          <p>
            The scan skipped {plural(catalog.skippedEmpty, "empty conversation")} and{" "}
            {plural(catalog.skippedStale, "conversation")} quiet for over 6 months.
          </p>
        </StepNotice>
      ) : remaining === 0 && !filter.showImported ? (
        <StepNotice
          title="All your active DMs are imported"
          tone="success"
          actions={
            <Button onClick={() => onFilter({ ...filter, showImported: true })}>
              Show already imported
            </Button>
          }
        >
          <p>Show them to catch up on new messages or import a longer time range.</p>
        </StepNotice>
      ) : shown.length === 0 ? (
        <p className="slack-empty text-muted">No conversations match.</p>
      ) : (
        <ul className="slack-rows" aria-label="Conversations">
          {shown.map((dm) => {
            const choice = choices[dm.id];

            return choice === undefined ? null : (
              <DmRow
                key={dm.id}
                dm={dm}
                choice={choice}
                users={catalog.users}
                now={now}
                onChange={(next) => update(dm.id, next)}
              />
            );
          })}
        </ul>
      )}
    </div>
  );
}

function DmRow({
  dm,
  choice,
  users,
  now,
  onChange,
}: {
  readonly dm: SlackCatalogDm;
  readonly choice: DmChoice;
  readonly users: readonly SlackSmartfireUser[];
  readonly now: number;
  readonly onChange: (choice: DmChoice) => void;
}) {
  const audience = dmAudience(dm);
  const title = dmTitle(dm);
  const problem = dmProblem(dm, choice);
  const peer = dm.peers[0];
  const mapped = mappedPeers(choice);

  const pick = (who: SlackCatalogPeer, userId: number | null) =>
    onChange(mapPeer(dm, choice, who.slackUserId, userId));

  return (
    <li className="slack-row" data-checked={choice.checked || undefined} data-audience={audience}>
      <div className="slack-row-main">
        <Checkbox
          checked={choice.checked}
          disabled={problem !== null}
          onCheckedChange={(checked) => onChange({ ...choice, checked })}
          label={<span className="slack-row-title">{title}</span>}
        />
        <div className="slack-row-meta">
          {audience === "self" ? <Pill icon="user">Your notes</Pill> : null}
          {audience === "group" ? <Pill icon="users">Group DM</Pill> : null}
          {audience === "direct" && peer?.email != null ? (
            <span className="text-muted">{peer.email}</span>
          ) : null}
          <span className="text-muted">active {shortAgo(dm.lastMessageAt, now)}</span>
          {dm.coverage === null ? null : (
            <Pill tone="success" icon="check">
              {coverageLabel(dm.coverage)}
            </Pill>
          )}
        </div>
      </div>
      {audience === "direct" && peer !== undefined ? (
        <div className="slack-row-target">
          <PeerPicker
            peer={peer}
            users={users}
            value={choice.mappings[peer.slackUserId] ?? null}
            label={`Smartfire match for ${peer.name}`}
            onPick={(userId) => pick(peer, userId)}
          />
        </div>
      ) : null}
      {audience === "group" ? (
        <div className="slack-row-group">
          <ul className="slack-peers" aria-label={`People in ${title}`}>
            {dm.peers.map((each) => (
              <li key={each.slackUserId} className="slack-peer">
                <span className="slack-peer-name">{each.name}</span>
                <PeerPicker
                  peer={each}
                  users={users}
                  value={choice.mappings[each.slackUserId] ?? null}
                  label={`Smartfire match for ${each.name}`}
                  onPick={(userId) => pick(each, userId)}
                />
              </li>
            ))}
          </ul>
          {mapped > 0 ? (
            <p className="slack-row-hint text-muted">
              {mapped < dm.peers.length
                ? `Imports with you and ${plural(mapped, "matched person", "matched people")}. Unmatched people aren't added to the room; their messages stay visible as historical authors.`
                : `Imports with you and all ${plural(mapped, "other member")}.`}
            </p>
          ) : null}
        </div>
      ) : null}
      {problem === null ? null : <p className="slack-row-hint text-muted">{problem}</p>}
    </li>
  );
}

function PeerPicker({
  peer,
  users,
  value,
  label,
  onPick,
}: {
  readonly peer: SlackCatalogPeer;
  readonly users: readonly SlackSmartfireUser[];
  readonly value: number | null;
  readonly label: string;
  readonly onPick: (userId: number | null) => void;
}) {
  const verified = peer.verified && value !== null && value === peer.suggestedUserId;

  return (
    <span className="slack-peer-picker">
      <select
        className="input slack-row-input"
        aria-label={label}
        value={value === null ? "" : `${value}`}
        onChange={(event) => onPick(event.target.value === "" ? null : Number(event.target.value))}
      >
        <option value="">Not in Smartfire (skip)</option>
        {users.map((user) => (
          <option key={user.id} value={`${user.id}`}>
            {user.email === null ? user.name : `${user.name} (${user.email})`}
          </option>
        ))}
      </select>
      {verified ? (
        <span className="slack-verified" title="Matched by their Slack sign-in">
          <Icon name="circle-check" size={14} />
          <span className="visually-hidden">Verified match</span>
        </span>
      ) : null}
    </span>
  );
}
