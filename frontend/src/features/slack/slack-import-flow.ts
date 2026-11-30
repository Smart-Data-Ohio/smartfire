/**
 * Where each import modal stands, as one value per step, and the moves between steps. The modals
 * hold a flow in a reducer; the requests that feed it stay in the components.
 */
import type { SlackAdminCatalog } from "../../gen/SlackAdminCatalog.ts";
import type { SlackPersonal } from "../../gen/SlackPersonal.ts";
import type { SlackPersonalCatalog } from "../../gen/SlackPersonalCatalog.ts";
import type { SlackRunKind } from "../../gen/SlackRunKind.ts";
import type { SlackRunSummary } from "../../gen/SlackRunSummary.ts";
import type { SlackTimeWindow } from "../../gen/SlackTimeWindow.ts";
import {
  type ChannelChoices,
  DEFAULT_WINDOW,
  type DmChoices,
  freshScan,
  initialChannelChoices,
  initialDmChoices,
} from "./slack-import-choices.ts";

/** Where the modal goes once the catalog it is loading arrives. */
type Then = "scope" | "select";

export type AdminFlow =
  | { readonly step: "loading"; readonly next: Then }
  | { readonly step: "scope"; readonly catalog: SlackAdminCatalog }
  | { readonly step: "scanning"; readonly catalog: SlackAdminCatalog }
  | {
      readonly step: "select";
      readonly catalog: SlackAdminCatalog;
      readonly choices: ChannelChoices;
    }
  | { readonly step: "importing"; readonly runId: number };

export type AdminEvent =
  /** A catalog read, scan start or cancel answered. */
  | { readonly type: "catalog"; readonly catalog: SlackAdminCatalog }
  /** Use the completed scan already there. */
  | { readonly type: "continue" }
  | { readonly type: "back" }
  | { readonly type: "choices"; readonly choices: ChannelChoices }
  | { readonly type: "started"; readonly runId: number }
  /** After an import: load the catalog again and pick from what's left. */
  | { readonly type: "more" }
  /** The modal opened again: start from here. */
  | { readonly type: "reset"; readonly flow: AdminFlow };

const ACTIVE = new Set(["queued", "running", "undoing"]);

/**
 * The active run's id when it is an import of `kind` the modal should show: the workspace modal
 * never shows a person's own DM import, and the personal modal never shows a workspace import.
 */
export function activeImport(run: SlackRunSummary | null, kind: SlackRunKind): number | null {
  return run !== null && run.kind === kind && run.mode === "import" && ACTIVE.has(run.status)
    ? run.id
    : null;
}

/** Where the admin modal opens: the active workspace import, or loading the catalog for step 1. */
export function adminOpening(activeRun: SlackRunSummary | null): AdminFlow {
  const runId = activeImport(activeRun, "workspace");

  return runId === null ? { step: "loading", next: "scope" } : { step: "importing", runId };
}

/** A scan's identity and where it stood, as a flow last saw it. */
interface ScanSeen {
  readonly scanId: number | null;
  readonly status: string;
}

/**
 * Whether a catalog answer is older than what the flow already shows: from an earlier scan, or
 * a delayed "running" for a scan the flow already saw finish, fail or stop.
 */
export function staleScan(seen: ScanSeen | null, fresh: ScanSeen): boolean {
  if (seen === null || seen.scanId === null || fresh.scanId === null) return false;

  if (fresh.scanId < seen.scanId) return true;

  return fresh.scanId === seen.scanId && seen.status !== "running" && fresh.status === "running";
}

/** The catalog a flow step shows, if any. */
function seenCatalog(flow: AdminFlow | PersonalFlow): ScanSeen | null {
  return "catalog" in flow ? flow.catalog : null;
}

function selecting(catalog: SlackAdminCatalog): AdminFlow {
  return {
    step: "select",
    catalog,
    choices: initialChannelChoices(catalog.channels, catalog.rooms),
  };
}

export function adminFlow(flow: AdminFlow, event: AdminEvent): AdminFlow {
  switch (event.type) {
    case "catalog": {
      const { catalog } = event;

      if (flow.step === "importing" || staleScan(seenCatalog(flow), catalog)) return flow;

      if (catalog.status === "running") return { step: "scanning", catalog };

      if (catalog.status !== "completed") return { step: "scope", catalog };

      if (flow.step === "scanning" || (flow.step === "loading" && flow.next === "select")) {
        return selecting(catalog);
      }

      if (flow.step === "select" && flow.catalog.scanId === catalog.scanId) {
        return { ...flow, catalog };
      }

      return flow.step === "select" ? selecting(catalog) : { step: "scope", catalog };
    }

    case "continue":
      return flow.step === "scope" && flow.catalog.status === "completed"
        ? selecting(flow.catalog)
        : flow;
    case "back":
      return flow.step === "select" || flow.step === "scanning"
        ? { step: "scope", catalog: flow.catalog }
        : flow;
    case "choices":
      return flow.step === "select" ? { ...flow, choices: event.choices } : flow;
    case "started":
      return { step: "importing", runId: event.runId };
    case "more":
      return { step: "loading", next: "select" };
    case "reset":
      return event.flow;
  }
}

/** A completed scan step 1 can offer to continue with: fresh, and of the same channel types. */
export function cachedScan(
  catalog: SlackAdminCatalog,
  includePrivate: boolean,
  now: number,
): boolean {
  return (
    catalog.scanId !== null && catalog.includePrivate === includePrivate && freshScan(catalog, now)
  );
}

// ── Personal ────────────────────────────────────────────────────────────────────────────────

export type PersonalFlow =
  | { readonly step: "loading"; readonly next: Then }
  | { readonly step: "connect"; readonly page: SlackPersonal }
  | { readonly step: "scanning"; readonly catalog: SlackPersonalCatalog }
  /** A scan that failed or was cancelled: step 2 says so and offers another. */
  | { readonly step: "stopped"; readonly catalog: SlackPersonalCatalog }
  | {
      readonly step: "select";
      readonly catalog: SlackPersonalCatalog;
      readonly choices: DmChoices;
      readonly window: SlackTimeWindow;
    }
  | { readonly step: "importing"; readonly runId: number };

export type PersonalEvent =
  | { readonly type: "catalog"; readonly catalog: SlackPersonalCatalog }
  | { readonly type: "connect"; readonly page: SlackPersonal }
  | { readonly type: "choices"; readonly choices: DmChoices }
  | { readonly type: "window"; readonly window: SlackTimeWindow }
  | { readonly type: "started"; readonly runId: number }
  | { readonly type: "more" }
  | { readonly type: "reset"; readonly flow: PersonalFlow };

/**
 * What opening the personal modal does once the page and the catalog are read: show the active
 * import, ask to connect, show the scan (running, or completed recently), or start a scan.
 */
export function personalOpening(
  page: SlackPersonal,
  catalog: SlackPersonalCatalog | null,
  now: number,
): "importing" | "connect" | "catalog" | "scan" {
  if (activeImport(page.activeRun, "personal") !== null) return "importing";

  if (page.connection.state !== "connected" || catalog === null) return "connect";

  return catalog.status === "running" || freshScan(catalog, now) ? "catalog" : "scan";
}

function selectingDms(catalog: SlackPersonalCatalog, window: SlackTimeWindow): PersonalFlow {
  return { step: "select", catalog, choices: initialDmChoices(catalog.conversations), window };
}

export function personalFlow(flow: PersonalFlow, event: PersonalEvent): PersonalFlow {
  switch (event.type) {
    case "catalog": {
      const { catalog } = event;

      if (flow.step === "importing" || staleScan(seenCatalog(flow), catalog)) return flow;

      if (catalog.status === "running") return { step: "scanning", catalog };

      if (catalog.status !== "completed") return { step: "stopped", catalog };

      if (flow.step === "select") {
        return flow.catalog.scanId === catalog.scanId
          ? { ...flow, catalog }
          : selectingDms(catalog, flow.window);
      }

      return selectingDms(catalog, DEFAULT_WINDOW);
    }

    case "connect":
      return { step: "connect", page: event.page };
    case "choices":
      return flow.step === "select" ? { ...flow, choices: event.choices } : flow;
    case "window":
      return flow.step === "select" ? { ...flow, window: event.window } : flow;
    case "started":
      return { step: "importing", runId: event.runId };
    case "more":
      return { step: "loading", next: "select" };
    case "reset":
      return event.flow;
  }
}

/** The step bar's key for a flow (loading counts as the step it leads to). */
export function personalStepKey(flow: PersonalFlow): string {
  switch (flow.step) {
    case "loading":
      return flow.next === "select" ? "select" : "connect";
    case "stopped":
      return "scanning";
    default:
      return flow.step;
  }
}

/** Where a resumed modal (back from Slack's sign-in) goes: the scan, if connected. */
export const RESUME_KEY = "smartfire.slack.resume-modal";

export type ResumeTarget = "admin" | "personal";

/** Remembers to reopen a modal after the Slack sign-in round trip. */
export function rememberResume(target: ResumeTarget): void {
  try {
    sessionStorage.setItem(RESUME_KEY, target);
  } catch {
    // Without storage the person opens the modal again themselves.
  }
}

/** Whether to reopen `target`'s modal, forgetting it either way when it matches. */
export function takeResume(target: ResumeTarget): boolean {
  try {
    if (sessionStorage.getItem(RESUME_KEY) !== target) return false;

    sessionStorage.removeItem(RESUME_KEY);

    return true;
  } catch {
    return false;
  }
}
