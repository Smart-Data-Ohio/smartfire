import { type MouseEvent, useEffect, useReducer, useState } from "react";
import type { SlackAdminCatalog } from "../../gen/SlackAdminCatalog.ts";
import type { SlackCatalogChannel } from "../../gen/SlackCatalogChannel.ts";
import type { SlackRoomTarget } from "../../gen/SlackRoomTarget.ts";
import type { SlackSetup } from "../../gen/SlackSetup.ts";
import { slack } from "../../sync/admin.ts";
import { Button } from "../../ui/button.tsx";
import { Checkbox } from "../../ui/checkbox.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { toast } from "../../ui/toast-store.ts";
import { Toggle } from "../../ui/toggle.tsx";
import { adminFailure, Confirm } from "../admin/admin-parts.tsx";
import { useConfirmFirst } from "../auth/confirm-first.ts";
import { useBusy } from "../settings/settings-parts.tsx";
import { adminConnectionSentence } from "./slack-format.ts";
import {
  adminImportBody,
  type ChannelChoice,
  type ChannelChoices,
  type ChannelFilter,
  type ChannelType,
  channelProblem,
  channelShown,
  channelSummary,
  channelSummaryLine,
  checkChannels,
  DEFAULT_CHANNEL_FILTER,
  exposesPrivate,
  importedChannels,
  lockedRoom,
  plural,
  scanFraction,
  shortAgo,
} from "./slack-import-choices.ts";
import {
  type AdminFlow,
  adminFlow,
  adminOpening,
  cachedScan,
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
  { key: "scope", label: "Connect & scope" },
  { key: "scanning", label: "Scan" },
  { key: "select", label: "Choose channels" },
  { key: "importing", label: "Import" },
] as const;

const TYPE_FILTERS: readonly { readonly value: ChannelType; readonly label: string }[] = [
  { value: "all", label: "All" },
  { value: "public", label: "Public" },
  { value: "private", label: "Private" },
];

const TARGETS = [
  { value: "create", label: "Create new" },
  { value: "merge", label: "Merge" },
] as const;

function stepKey(flow: AdminFlow): string {
  return flow.step === "loading" ? flow.next : flow.step;
}

/** One line on what a workspace import brings over. */
function scopeLine(includePrivate: boolean): string {
  const scope = includePrivate
    ? "Scans active public channels and private channels you're in."
    : "Scans active public channels only.";

  return `${scope} Skips empty channels, channels quiet for 6+ months, and files. Imports up to 6 months of history.`;
}

/**
 * The administrator's channel import in four steps: connect and choose the channel types, scan
 * Slack for active channels, choose channels and their rooms, then follow the import.
 */
export function AdminSlackImportModal({
  open,
  onOpenChange,
  setup,
  onChanged,
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly setup: SlackSetup;
  /** An import started, settled or was undone: the page reads its runs again. */
  readonly onChanged: () => void;
}) {
  const [flow, dispatch] = useReducer(adminFlow, setup.activeRun, adminOpening);
  const [wasOpen, setWasOpen] = useState(false);
  const [includePrivate, setIncludePrivate] = useState(true);
  const [filter, setFilter] = useState<ChannelFilter>(DEFAULT_CHANNEL_FILTER);
  const [loadError, setLoadError] = useState<string | null>(null);
  // Bumped by "Try again" to load the catalog once more.
  const [loadAttempt, setLoadAttempt] = useState(0);
  const [ask, setAsk] = useState<ModalAsk | null>(null);
  // Scans and cancels take a ticket; reads peek, so an answer from before them is dropped.
  const [tickets] = useState(newestOnly);
  const { busy, track } = useBusy();
  const { confirmLink } = useConfirmFirst();

  if (open !== wasOpen) {
    setWasOpen(open);

    // Each opening starts over from the page as it is now.
    if (open) {
      setFilter(DEFAULT_CHANNEL_FILTER);
      dispatch({ type: "reset", flow: adminOpening(setup.activeRun) });
    }
  }

  // Closing (or leaving) drops every catalog answer still on its way.
  useEffect(() => (open ? () => void tickets.take() : undefined), [open, tickets]);

  const connected = setup.connection.state === "connected";
  const loading = flow.step === "loading";

  // Only an open modal reads the run: one continued in the background stops polling.
  const runState = useImportRun(
    true,
    open && flow.step === "importing" ? flow.runId : null,
    onChanged,
  );

  // biome-ignore lint/correctness/useExhaustiveDependencies: "Try again" bumps loadAttempt to load again
  useEffect(() => {
    if (!open || !loading) return;

    let live = true;
    const latest = tickets.take();

    setLoadError(null);
    slack.adminCatalog().then(
      (catalog) => {
        if (!live || !latest()) return;

        if (catalog.scanId !== null) setIncludePrivate(catalog.includePrivate);

        dispatch({ type: "catalog", catalog });
      },
      (error: Error) => {
        if (live && latest()) setLoadError(error.message);
      },
    );

    return () => {
      live = false;
    };
  }, [open, loading, loadAttempt, tickets]);

  const scanFailing = usePolling(open && flow.step === "scanning", SCAN_POLL_MS, (live) => {
    const latest = tickets.peek();

    return slack.adminCatalog().then((catalog) => {
      if (live() && latest()) dispatch({ type: "catalog", catalog });
    });
  });

  const scan = (refresh: boolean) => {
    const latest = tickets.take();

    void track(
      "scan",
      slack.scanAdminCatalog({ includePrivate, refresh }).then(
        (catalog) => {
          if (!latest()) return;

          setFilter(DEFAULT_CHANNEL_FILTER);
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
      slack.cancelAdminCatalog().then(
        (catalog) => {
          if (latest()) dispatch({ type: "catalog", catalog });
        },
        (error: Error) => adminFailure("Couldn't cancel the scan", error),
      ),
    );
  };

  const close = () => onOpenChange(false);

  const connect = (event: MouseEvent<HTMLAnchorElement>) => {
    rememberResume("admin");
    confirmLink(event);
  };

  const body = (() => {
    switch (flow.step) {
      case "loading":
        return loadError === null ? (
          <div className="slack-modal-loading" aria-busy="true">
            <ProgressBar value={null} label="Loading" />
          </div>
        ) : (
          <StepNotice
            title="Couldn't load your channels"
            tone="danger"
            actions={
              <Button onClick={() => setLoadAttempt((attempt) => attempt + 1)}>Try again</Button>
            }
          >
            <p>{loadError}</p>
          </StepNotice>
        );
      case "scope":
        return (
          <ScopeStep
            setup={setup}
            catalog={flow.catalog}
            includePrivate={includePrivate}
            onIncludePrivate={setIncludePrivate}
            onConnect={connect}
          />
        );
      case "scanning":
        return <ScanningStep catalog={flow.catalog} failing={scanFailing} />;
      case "select":
        return (
          <SelectStep
            catalog={flow.catalog}
            choices={flow.choices}
            filter={filter}
            onFilter={setFilter}
            onChoices={(choices) => dispatch({ type: "choices", choices })}
            rescanning={busy("scan")}
            disabled={busy()}
            onRescan={() => scan(true)}
          />
        );
      case "importing":
        return null;
    }
  })();

  const footer = (() => {
    switch (flow.step) {
      case "loading":
        return (
          <Button variant="secondary" onClick={close}>
            Close
          </Button>
        );
      case "scope": {
        if (!connected) {
          return (
            <Button variant="secondary" onClick={close}>
              Close
            </Button>
          );
        }

        const cached = cachedScan(flow.catalog, includePrivate, Date.now());

        return cached ? (
          <>
            <Button loading={busy("scan")} disabled={busy()} onClick={() => scan(true)}>
              Rescan from Slack
            </Button>
            <Button
              variant="primary"
              data-autofocus
              disabled={busy()}
              onClick={() => dispatch({ type: "continue" })}
            >
              Continue with last scan ({plural(flow.catalog.channels.length, "active channel")})
            </Button>
          </>
        ) : (
          <Button
            variant="primary"
            data-autofocus
            loading={busy("scan")}
            disabled={busy()}
            onClick={() => scan(false)}
          >
            {flow.catalog.status === "failed" ? "Retry scan" : "Scan channels"}
          </Button>
        );
      }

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
      case "select":
        return (
          <SelectFooter
            catalog={flow.catalog}
            choices={flow.choices}
            showImported={filter.showImported}
            loading={busy("start")}
            disabled={busy()}
            onBack={() => dispatch({ type: "back" })}
            onStart={(start) =>
              void track(
                "start",
                slack.startAdminImport(start).then(
                  (change) => {
                    toast({ title: change.notice, tone: "success" });
                    dispatch({ type: "started", runId: change.run.id });
                    onChanged();
                  },
                  (error: Error) => adminFailure("Couldn't start the import", error),
                ),
              )
            }
          />
        );
      case "importing":
        return null;
    }
  })();

  const onMore = () => {
    setFilter(DEFAULT_CHANNEL_FILTER);
    dispatch({ type: "more" });
  };

  return (
    <>
      <Dialog
        open={open}
        onOpenChange={onOpenChange}
        size="lg"
        title="Import Slack channels"
        dirty={flow.step === "select"}
        footer={
          flow.step === "importing" ? (
            <ImportRunFooter
              state={runState}
              moreLabel="Import more channels"
              onMore={onMore}
              onClose={close}
              onAsk={setAsk}
            />
          ) : (
            footer
          )
        }
      >
        <div className="slack-modal">
          <StepBar steps={STEPS} current={stepKey(flow)} />
          {flow.step === "importing" ? (
            <ImportRunBody state={runState} noun="channel" onOpenRoom={close} />
          ) : (
            body
          )}
        </div>
      </Dialog>
      <Confirm ask={ask === null ? null : { ...ask, danger: true }} onCancel={() => setAsk(null)} />
    </>
  );
}

function ScopeStep({
  setup,
  catalog,
  includePrivate,
  onIncludePrivate,
  onConnect,
}: {
  readonly setup: SlackSetup;
  readonly catalog: SlackAdminCatalog;
  readonly includePrivate: boolean;
  readonly onIncludePrivate: (on: boolean) => void;
  readonly onConnect: (event: MouseEvent<HTMLAnchorElement>) => void;
}) {
  if (setup.connection.state !== "connected") {
    return (
      <div className="slack-step">
        <p>{adminConnectionSentence(setup.connection, setup.teamName)}</p>
        <p className="text-muted">
          You'll sign in to Slack, then come straight back here to scan your channels.
        </p>
        <div className="slack-step-actions">
          <a className="button" data-variant="primary" href={setup.connectPath} onClick={onConnect}>
            {setup.connection.state === "rejected" ? "Reconnect Slack" : "Connect Slack"}
          </a>
        </div>
      </div>
    );
  }

  const cached = cachedScan(catalog, includePrivate, Date.now());

  return (
    <div className="slack-step">
      <p className="slack-workspace-line">
        Connected to{" "}
        <strong>{setup.teamName === null ? "your Slack workspace" : setup.teamName}</strong>
      </p>
      <div className="slack-scope-card">
        <Toggle
          checked={includePrivate}
          onCheckedChange={onIncludePrivate}
          label="Include private channels I'm in"
          description="Slack only shows private channels to their members, so the scan finds the ones you belong to."
        />
      </div>
      <p className="slack-scope-line text-muted">{scopeLine(includePrivate)}</p>
      {catalog.status === "failed" ? (
        <p className="slack-error" role="alert">
          The last scan failed{catalog.error === null ? "." : `: ${catalog.error}`}
        </p>
      ) : null}
      {catalog.status === "cancelled" ? (
        <p className="text-muted">The last scan was cancelled.</p>
      ) : null}
      {cached && catalog.finishedAt !== null ? (
        <p className="text-muted">
          Last scanned {shortAgo(catalog.finishedAt, Date.now())}:{" "}
          {plural(catalog.channels.length, "active channel")}.
        </p>
      ) : null}
    </div>
  );
}

function ScanningStep({
  catalog,
  failing,
}: {
  readonly catalog: SlackAdminCatalog;
  readonly failing: boolean;
}) {
  const total = catalog.totalCount;

  return (
    <div className="slack-step" aria-live="polite">
      <h3 className="slack-subheading">Scanning Slack for active channels</h3>
      <ProgressBar value={total === 0 ? null : scanFraction(catalog)} label="Scan progress" />
      <p className="slack-scan-count">
        {total === 0
          ? "Listing channels…"
          : `Checked ${catalog.checkedCount} of ${plural(total, "channel")}`}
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
  filter,
  onFilter,
  onChoices,
  rescanning,
  disabled,
  onRescan,
}: {
  readonly catalog: SlackAdminCatalog;
  readonly choices: ChannelChoices;
  readonly filter: ChannelFilter;
  readonly onFilter: (filter: ChannelFilter) => void;
  readonly onChoices: (choices: ChannelChoices) => void;
  /** A new scan is starting. */
  readonly rescanning: boolean;
  /** Something else is under way: the rescan buttons wait. */
  readonly disabled: boolean;
  readonly onRescan: () => void;
}) {
  const now = Date.now();
  const imported = importedChannels(catalog.channels);
  const shown = catalog.channels.filter((channel) => channelShown(channel, filter));
  const shownIds = shown.map((channel) => channel.id);
  const remaining = catalog.channels.length - imported;

  const update = (id: string, change: Partial<ChannelChoice>) => {
    const choice = choices[id];

    if (choice !== undefined) onChoices({ ...choices, [id]: { ...choice, ...change } });
  };

  if (catalog.channels.length === 0) {
    return (
      <StepNotice
        title="No active channels found"
        actions={
          <Button loading={rescanning} disabled={disabled} onClick={onRescan}>
            Scan again
          </Button>
        }
      >
        <p>
          The scan skipped {plural(catalog.skippedEmpty, "empty channel")} and{" "}
          {plural(catalog.skippedStale, "channel")} quiet for over 6 months.
        </p>
      </StepNotice>
    );
  }

  return (
    <div className="slack-select">
      <div className="slack-toolbar">
        <input
          type="search"
          className="input slack-search"
          placeholder="Search channels"
          aria-label="Search channels"
          value={filter.query}
          onChange={(event) => onFilter({ ...filter, query: event.target.value })}
        />
        {catalog.includePrivate ? (
          <Segmented
            label="Channel type"
            size="sm"
            options={TYPE_FILTERS}
            value={filter.type}
            onChange={(type) => onFilter({ ...filter, type })}
          />
        ) : null}
        <div className="slack-toolbar-actions">
          <Button
            size="sm"
            variant="ghost"
            onClick={() =>
              onChoices(checkChannels(catalog.channels, catalog.rooms, choices, shownIds, true))
            }
          >
            Select all
          </Button>
          <Button
            size="sm"
            variant="ghost"
            onClick={() =>
              onChoices(checkChannels(catalog.channels, catalog.rooms, choices, shownIds, false))
            }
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
      </div>
      {remaining === 0 && !filter.showImported ? (
        <StepNotice
          title="All active channels imported"
          tone="success"
          actions={
            <Button onClick={() => onFilter({ ...filter, showImported: true })}>
              Show already imported
            </Button>
          }
        >
          <p>Show them to catch up on messages posted since their import.</p>
        </StepNotice>
      ) : shown.length === 0 ? (
        <p className="slack-empty text-muted">No channels match.</p>
      ) : (
        <ul className="slack-rows" aria-label="Channels">
          {shown.map((channel) => {
            const choice = choices[channel.id];

            return choice === undefined ? null : (
              <ChannelRow
                key={channel.id}
                channel={channel}
                choice={choice}
                rooms={catalog.rooms}
                now={now}
                onChange={(change) => update(channel.id, change)}
              />
            );
          })}
        </ul>
      )}
    </div>
  );
}

function ChannelRow({
  channel,
  choice,
  rooms,
  now,
  onChange,
}: {
  readonly channel: SlackCatalogChannel;
  readonly choice: ChannelChoice;
  readonly rooms: readonly SlackRoomTarget[];
  readonly now: number;
  readonly onChange: (change: Partial<ChannelChoice>) => void;
}) {
  const title = `#${channel.name}`;
  const problem = choice.checked ? channelProblem(choice) : null;

  // Shown for a locked destination too. The administrator may mean it, so the import isn't
  // blocked, but such a row starts unchecked and its request confirms the Open room.
  const exposes = exposesPrivate(channel, choice, rooms);

  return (
    <li className="slack-row" data-checked={choice.checked || undefined}>
      <div className="slack-row-main">
        <Checkbox
          checked={choice.checked}
          onCheckedChange={(checked) => onChange({ checked })}
          label={<span className="slack-row-title">{title}</span>}
        />
        <div className="slack-row-meta">
          <Pill icon={channel.isPrivate ? "lock" : "hash"}>
            {channel.isPrivate ? "Private" : "Public"}
          </Pill>
          <span className="text-muted">
            {[
              channel.numMembers === null ? null : plural(channel.numMembers, "member"),
              `active ${shortAgo(channel.lastMessageAt, now)}`,
            ]
              .filter((part) => part !== null)
              .join(" · ")}
          </span>
          {channel.coverage === null ? null : (
            <Pill tone="success" icon="check">
              Imported into #{channel.coverage.roomName}
            </Pill>
          )}
        </div>
      </div>
      <div className="slack-row-target">
        {choice.locked ? (
          <p className="slack-row-locked text-muted">
            Catches up in <strong>#{lockedRoom(channel)?.name ?? ""}</strong>
          </p>
        ) : (
          <>
            <Segmented
              label={`Target for ${title}`}
              size="sm"
              options={TARGETS}
              value={choice.action}
              onChange={(action) => onChange({ action })}
            />
            {choice.action === "create" ? (
              <input
                className="input slack-row-input"
                aria-label={`New room name for ${title}`}
                value={choice.name}
                aria-invalid={problem !== null || undefined}
                onChange={(event) => onChange({ name: event.target.value })}
              />
            ) : (
              <select
                className="input slack-row-input"
                aria-label={`Room to merge ${title} into`}
                value={choice.roomId === null ? "" : `${choice.roomId}`}
                aria-invalid={problem !== null || undefined}
                onChange={(event) =>
                  onChange({
                    roomId: event.target.value === "" ? null : Number(event.target.value),
                  })
                }
              >
                <option value="">Pick a room…</option>
                {rooms.map((room) => (
                  <option key={room.id} value={`${room.id}`}>
                    {room.name} ({room.kind === "open" ? "Open" : "Closed"})
                  </option>
                ))}
              </select>
            )}
          </>
        )}
      </div>
      {problem === null ? null : <p className="slack-row-problem">{problem}</p>}
      {exposes ? (
        <p className="slack-row-warning" role="note">
          <Icon name="circle-alert" size={14} />
          Merging a private channel into an Open room makes its messages visible to everyone in the
          workspace.
        </p>
      ) : null}
    </li>
  );
}

function SelectFooter({
  catalog,
  choices,
  showImported,
  loading,
  disabled,
  onBack,
  onStart,
}: {
  readonly catalog: SlackAdminCatalog;
  readonly choices: ChannelChoices;
  readonly showImported: boolean;
  /** The import is starting. */
  readonly loading: boolean;
  /** Something is under way (starting, or a rescan): Back and Start import wait. */
  readonly disabled: boolean;
  readonly onBack: () => void;
  readonly onStart: (body: NonNullable<ReturnType<typeof adminImportBody>>) => void;
}) {
  const summary = channelSummary(catalog.channels, choices, showImported);
  const start = adminImportBody(catalog, choices, showImported);

  return (
    <>
      <p className="slack-footer-summary" aria-live="polite">
        {channelSummaryLine(summary)} · Last 6 months · No files
      </p>
      <Button variant="secondary" disabled={disabled} onClick={onBack}>
        Back
      </Button>
      <Button
        variant="primary"
        loading={loading}
        disabled={start === null || disabled}
        onClick={() => {
          if (start !== null) onStart(start);
        }}
      >
        Start import
      </Button>
    </>
  );
}
