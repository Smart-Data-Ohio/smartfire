import { type MouseEvent, useEffect, useId, useReducer, useState } from "react";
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
  checkDm,
  checkDms,
  coverageLabel,
  DEFAULT_DM_FILTER,
  type DmChoice,
  type DmChoices,
  type DmFilter,
  dmAudience,
  dmInWindow,
  dmProblem,
  dmShown,
  dmSummaryLine,
  dmTitle,
  importedDms,
  mapPeer,
  mappedPeers,
  nameMatch,
  personalImportBody,
  plural,
  SHARED_TARGET,
  scanFraction,
  selectedDms,
  shortAgo,
  TIME_WINDOWS,
  takenUserIds,
  unprovenPeers,
  verifiedMatch,
  windowLabel,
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
import { newestOnly } from "./slack-poll.ts";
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
  // Bumped by "Try again" to load the page and catalog once more.
  const [loadAttempt, setLoadAttempt] = useState(0);
  const [ask, setAsk] = useState<ModalAsk | null>(null);
  // Scans and cancels take a ticket; reads peek, so an answer from before them is dropped.
  const [tickets] = useState(newestOnly);
  const { busy, track } = useBusy();
  const { confirmLink } = useConfirmFirst();
  const changed = () => onChanged?.();
  // One clock per scan the list shows, so the rows and the footer's count agree on the window.
  const shownScan = flow.step === "select" ? flow.catalog.scanId : null;
  const [clock, setClock] = useState(() => ({ scanId: shownScan, now: Date.now() }));

  if (clock.scanId !== shownScan) setClock({ scanId: shownScan, now: Date.now() });

  if (open !== wasOpen) {
    setWasOpen(open);

    if (open) {
      setFilter(DEFAULT_DM_FILTER);
      dispatch({ type: "reset", flow: OPENING });
    }
  }

  // Closing (or leaving) drops every catalog answer still on its way.
  useEffect(() => (open ? () => void tickets.take() : undefined), [open, tickets]);

  // Only an open modal reads the run: one continued in the background stops polling.
  const runState = useImportRun(
    false,
    open && flow.step === "importing" ? flow.runId : null,
    changed,
  );

  const loadingNext = flow.step === "loading" ? flow.next : null;

  useEffect(() => {
    if (!open || loadingNext === null) return;

    let live = true;
    const latest = tickets.take();
    const current = () => live && latest();

    const show = (catalog: SlackPersonalCatalog) => {
      if (current()) dispatch({ type: "catalog", catalog });
    };

    const opened = ([page, catalog]: readonly [SlackPersonal, SlackPersonalCatalog]) => {
      if (!current()) return;

      if (loadingNext === "select") {
        show(catalog);

        return;
      }

      switch (personalOpening(page, catalog, Date.now())) {
        case "importing":
          dispatch({ type: "started", runId: activeImport(page.activeRun, "personal") ?? 0 });

          return;
        case "connect":
          dispatch({ type: "connect", page });

          return;
        case "catalog":
          show(catalog);

          return;
        case "scan":
          return slack.scanPersonalCatalog({ refresh: false }).then(show);
      }
    };

    setLoadError(null);
    // A catalog that won't load is an error to retry, never a reason to ask to connect again.
    Promise.all([slack.personal(), slack.personalCatalog()] as const)
      .then(opened)
      .catch((error: Error) => {
        if (current()) setLoadError(error.message);
      });

    return () => {
      live = false;
    };
  }, [open, loadingNext, loadAttempt, tickets]);

  const scanFailing = usePolling(open && flow.step === "scanning", SCAN_POLL_MS, (live) => {
    const latest = tickets.peek();

    return slack.personalCatalog().then((catalog) => {
      if (live() && latest()) dispatch({ type: "catalog", catalog });
    });
  });

  const scan = (refresh: boolean) => {
    const latest = tickets.take();

    void track(
      "scan",
      slack.scanPersonalCatalog({ refresh }).then(
        (catalog) => {
          if (!latest()) return;

          setFilter(DEFAULT_DM_FILTER);
          dispatch({ type: "catalog", catalog });
        },
        (error: Error) => adminFailure("Couldn't start the scan", error),
      ),
    );
  };

  const cancelScan = () => {
    const latest = tickets.take();

    void track(
      "cancel-scan",
      slack.cancelPersonalCatalog().then(
        (catalog) => {
          if (latest()) dispatch({ type: "catalog", catalog });
        },
        (error: Error) => adminFailure("Couldn't cancel the scan", error),
      ),
    );
  };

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
            actions={
              <Button onClick={() => setLoadAttempt((attempt) => attempt + 1)}>Try again</Button>
            }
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
              <Button
                variant="primary"
                loading={busy("scan")}
                disabled={busy()}
                onClick={() => scan(false)}
              >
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
            now={clock.now}
            filter={filter}
            onFilter={setFilter}
            onChoices={(choices) => dispatch({ type: "choices", choices })}
            onWindow={(window) => dispatch({ type: "window", window })}
            rescanning={busy("scan")}
            disabled={busy()}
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
          clock.now,
        );

        const count = selectedDms(
          flow.catalog.conversations,
          flow.choices,
          filter.showImported,
          flow.window,
          clock.now,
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
          <dd>{catalog.activeCount}</dd>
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
  now,
  filter,
  onFilter,
  onChoices,
  onWindow,
  rescanning,
  disabled,
  onRescan,
}: {
  readonly catalog: SlackPersonalCatalog;
  readonly choices: DmChoices;
  readonly window: (typeof TIME_WINDOWS)[number]["value"];
  /** When the window is counted back from. */
  readonly now: number;
  readonly filter: DmFilter;
  readonly onFilter: (filter: DmFilter) => void;
  readonly onChoices: (choices: DmChoices) => void;
  readonly onWindow: (window: (typeof TIME_WINDOWS)[number]["value"]) => void;
  /** A new scan is starting. */
  readonly rescanning: boolean;
  /** Something else is under way: the rescan buttons wait. */
  readonly disabled: boolean;
  readonly onRescan: () => void;
}) {
  const inWindow = catalog.conversations.filter((dm) => dmInWindow(dm, window, now));
  const inMaxWindow = catalog.conversations.filter((dm) => dmInWindow(dm, "6m", now)).length;
  const outsideWindow = catalog.conversations.length - inWindow.length;
  const imported = importedDms(inWindow);
  const shown = inWindow.filter((dm) => dmShown(dm, filter, window, now));
  const shownIds = shown.map((dm) => dm.id);
  const remaining = inWindow.length - imported;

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
        {inWindow.length === 0 ? null : (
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
              <Button
                size="sm"
                variant="ghost"
                icon="refresh-cw"
                loading={rescanning}
                disabled={disabled}
                onClick={onRescan}
              >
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
      {inWindow.length > 0 && outsideWindow > 0 ? (
        <p className="settings-hint text-faint">
          {plural(outsideWindow, "older conversation")} outside the last {windowLabel(window)}{" "}
          {outsideWindow === 1 ? "is" : "are"} hidden.
        </p>
      ) : null}
      {catalog.conversations.length === 0 ? (
        <StepNotice
          title="No active DMs found"
          actions={
            <Button loading={rescanning} disabled={disabled} onClick={onRescan}>
              Scan again
            </Button>
          }
        >
          <p>
            The scan skipped {plural(catalog.skippedEmpty, "empty conversation")} and{" "}
            {plural(catalog.skippedStale, "conversation")} quiet for over 6 months.
          </p>
        </StepNotice>
      ) : inWindow.length === 0 ? (
        <StepNotice
          title={`No DMs active in the last ${windowLabel(window)}`}
          actions={
            inMaxWindow === 0 ? (
              <Button loading={rescanning} disabled={disabled} onClick={onRescan}>
                Refresh from Slack
              </Button>
            ) : (
              <Button onClick={() => onWindow("6m")}>Show last 6 months</Button>
            )
          }
        >
          <p>
            {inMaxWindow === 0
              ? "All conversations in the last scan are now outside the 6-month window. Refresh from Slack to check for newer activity."
              : `${plural(inMaxWindow, "older conversation")} had messages in the last 6 months. Choose a longer time range above to include ${inMaxWindow === 1 ? "it" : "them"}.`}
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
  const unproven = unprovenPeers(dm, choice);

  const pick = (who: SlackCatalogPeer, userId: number | null) =>
    onChange(mapPeer(dm, choice, who.slackUserId, userId));

  return (
    <li className="slack-row" data-checked={choice.checked || undefined} data-audience={audience}>
      <div className="slack-row-main">
        <Checkbox
          checked={choice.checked}
          disabled={problem !== null}
          onCheckedChange={(checked) => onChange(checkDm(dm, choice, checked))}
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
            takenUserIds={NONE_TAKEN}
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
                  takenUserIds={takenUserIds(choice, each.slackUserId)}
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
      {unproven.length > 0 ? (
        <p className="slack-row-hint text-muted">
          {`Smartfire can't confirm the match for ${unproven.map((each) => each.name).join(", ")}, so their messages will show a Slack name, like "${unproven[0]?.name} (Slack)". To confirm it, ask them to connect Slack before you import.`}
        </p>
      ) : null}
      {problem === null ? null : (
        <p
          className={problem === SHARED_TARGET ? "slack-row-problem" : "slack-row-hint text-muted"}
        >
          {problem}
        </p>
      )}
    </li>
  );
}

const NONE_TAKEN: ReadonlySet<number> = new Set();

const VERIFIED_HINT = "Verified via their Slack sign-in";

/**
 * Who a Slack participant is in Smartfire. A match their Slack sign-in verified is fixed (the
 * server keeps it whatever is sent); members already picked for others in the DM can't be picked
 * again; a match made only from a display name says so.
 */
function PeerPicker({
  peer,
  users,
  takenUserIds: taken,
  value,
  label,
  onPick,
}: {
  readonly peer: SlackCatalogPeer;
  readonly users: readonly SlackSmartfireUser[];
  /** Members picked for the DM's other participants. */
  readonly takenUserIds: ReadonlySet<number>;
  readonly value: number | null;
  readonly label: string;
  readonly onPick: (userId: number | null) => void;
}) {
  const hintId = useId();
  const locked = verifiedMatch(peer);
  const byName = nameMatch(peer) && value === peer.suggestedUserId;

  return (
    <span className="slack-peer-picker">
      <select
        className="input slack-row-input"
        aria-label={label}
        aria-describedby={locked || byName ? hintId : undefined}
        title={locked ? VERIFIED_HINT : undefined}
        disabled={locked}
        value={value === null ? "" : `${value}`}
        onChange={(event) => onPick(event.target.value === "" ? null : Number(event.target.value))}
      >
        <option value="">Not in Smartfire (skip)</option>
        {users.map((user) => (
          <option
            key={user.id}
            value={`${user.id}`}
            disabled={user.id !== value && taken.has(user.id)}
          >
            {user.email === null ? user.name : `${user.name} (${user.email})`}
          </option>
        ))}
      </select>
      {locked ? (
        <span className="slack-verified" title={VERIFIED_HINT}>
          <Icon name="circle-check" size={14} />
          <span id={hintId} className="visually-hidden">
            {VERIFIED_HINT}
          </span>
        </span>
      ) : null}
      {byName ? (
        <span id={hintId} className="slack-name-match" title="Suggested from their Slack name">
          Name match
        </span>
      ) : null}
    </span>
  );
}
