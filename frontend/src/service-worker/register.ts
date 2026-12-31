import { activePhase, callStore } from "../features/huddle/call-store.ts";
import { onServerRevision } from "../lib/server-revision.ts";
import type { Boot } from "../store/model.ts";
import { store } from "../store/store.ts";
import { noteUpdateAvailable, watchAutoUpdate } from "./auto-update.ts";
import { announcesNewerBuild, CALL_ACTIVE, PAGE_BUILD, requestsPageBuild } from "./messages.ts";
import { type BuildProbeResult, probeBuildEntry, watchAppUpdateErrors } from "./update-required.ts";

/** The browser is asked for a newer worker at most this often, unless the server changed. */
const WORKER_CHECK_SPACING_MS = 60_000;

/** A tab left open and visible asks for a newer worker this often. */
const WORKER_CHECK_INTERVAL_MS = 15 * 60_000;

/** A revision the server answered about is asked about again once this long has passed. */
const REVISION_RECHECK_MS = 300_000;

/**
 * How asking the server about a revision it named went. No answer is final. Mid-deploy an older
 * instance can still answer with the build this page runs, and a newer build can be rolled back
 * before the page moved onto it, then deployed again.
 */
type RevisionProbe =
  | { readonly kind: "asked"; readonly at: number }
  | { readonly kind: "answered"; readonly at: number };

/** Whether `probe` is recent enough that its revision needn't be asked about again yet. */
function stillFresh(probe: RevisionProbe | undefined, now: number): boolean {
  if (probe === undefined) {
    return false;
  }

  // An ask the server never answered, such as a 503 mid-deploy, retries sooner.
  const wait = probe.kind === "answered" ? REVISION_RECHECK_MS : WORKER_CHECK_SPACING_MS;

  return now - probe.at < wait;
}

interface WorkerRegistration {
  update(): Promise<WorkerRegistration | undefined>;
}

interface WorkerRegistrar {
  register(url: string, options: RegistrationOptions): Promise<WorkerRegistration>;
}

/** What the page tells its worker: the build it runs, and whether it holds a call. */
type PageReport =
  | { readonly kind: typeof PAGE_BUILD; readonly page: string }
  | { readonly kind: typeof CALL_ACTIVE; readonly active: boolean };

/** The page's side of its worker: `navigator.serviceWorker`. */
interface WorkerLink extends Pick<EventTarget, "addEventListener" | "removeEventListener"> {
  readonly controller: { postMessage(message: PageReport): void } | null;
}

/** Hears of a newer build the server confirmed, by the entry it serves. */
type NoteUpdate = (target: string) => void;

let registration: WorkerRegistration | null = null;

let checkedAt = Number.NEGATIVE_INFINITY;

let confirming: Promise<BuildProbeResult> | null = null;

let noticedAt = Number.NEGATIVE_INFINITY;

/**
 * Asks the browser to fetch the worker script again, which installs a newer build's worker. The
 * browser does this by itself only on navigations, and a tab left open makes none. `force` skips
 * the spacing, for when the server itself said it changed.
 */
export function checkForWorkerUpdate(force = false): void {
  const now = Date.now();

  if (registration === null || (!force && now - checkedAt < WORKER_CHECK_SPACING_MS)) {
    return;
  }

  checkedAt = now;
  registration.update().catch(() => {
    // The check didn't reach the server, as when offline: the next one needn't wait.
    checkedAt = Number.NEGATIVE_INFINITY;
  });
}

async function noteNewerBuild(note: NoteUpdate): Promise<BuildProbeResult> {
  try {
    const result = await probeBuildEntry();

    if (result.status === "newer") {
      note(result.entry);
    }

    return result;
  } catch {
    // A page whose own entry can't be read has nothing to compare the server's with.
    return { status: "failed" };
  }
}

/**
 * Asks the server which build it serves now, and notes its entry when it isn't this page's. Every
 * sign of a deploy comes here first: a worker or a revision can say the server differs from the
 * page, and only the page it serves says which of the two is newer.
 */
function confirmNewerBuild(note: NoteUpdate): Promise<BuildProbeResult> {
  confirming ??= noteNewerBuild(note).finally(() => {
    confirming = null;
  });

  return confirming;
}

const revisionOf = (boot: Boot | null): string | null =>
  boot === null ? null : (boot.revision ?? boot.version);

/**
 * Keeps looking for a newer build while the tab stays open: when it is shown again, comes back
 * online or out of the page cache, every fifteen minutes while visible, and when sync reconnects.
 * A server that names another build than the page booted from, or ends sync for good, is asked at
 * once. Returns how to stop.
 */
export function watchWorkerUpdates(note: NoteUpdate = noteUpdateAvailable): () => void {
  let booted = revisionOf(store.getState().boot);
  const probed = new Map<string, RevisionProbe>();

  const shown = (): void => {
    if (document.visibilityState === "visible") {
      checkForWorkerUpdate();
    }
  };

  const online = (): void => checkForWorkerUpdate();

  const restored = (event: PageTransitionEvent): void => {
    if (event.persisted) {
      checkForWorkerUpdate();
    }
  };

  const serverChanged = (): Promise<BuildProbeResult> => {
    checkForWorkerUpdate(true);

    return confirmNewerBuild(note);
  };

  const stopRevision = onServerRevision((revision) => {
    booted ??= revision;

    if (revision === booted) {
      return;
    }

    const now = Date.now();

    if (stillFresh(probed.get(revision), now)) {
      return;
    }

    probed.set(revision, { kind: "asked", at: now });
    void serverChanged().then((result) => {
      if (result.status !== "failed") {
        probed.set(revision, { kind: "answered", at: now });
      }
    });
  });

  const stopStore = store.subscribe((state, previous) => {
    booted ??= revisionOf(state.boot);

    if (state.connection === previous.connection) {
      return;
    }

    if (state.connection === "offline") {
      void serverChanged();
    } else if (state.connection === "online" && previous.connection !== "connecting") {
      checkForWorkerUpdate();
    }
  });

  const timer = setInterval(shown, WORKER_CHECK_INTERVAL_MS);

  document.addEventListener("visibilitychange", shown);
  window.addEventListener("online", online);
  window.addEventListener("pageshow", restored);

  return () => {
    clearInterval(timer);
    stopRevision();
    stopStore();
    document.removeEventListener("visibilitychange", shown);
    window.removeEventListener("online", online);
    window.removeEventListener("pageshow", restored);
  };
}

/**
 * Tells each worker that takes over or asks which build this page runs and whether it holds a
 * call, and tells the controlling worker when a call starts or ends. A worker that answers that a
 * newer build is live is checked against the server. Returns how to stop.
 */
export function watchPageReports(
  link: WorkerLink,
  note: NoteUpdate = noteUpdateAvailable,
): () => void {
  // import.meta.url is the actual content-hashed entry this page loaded, even after a new
  // worker claims it. Reading the controller's build would incorrectly relabel an old page.
  const build: PageReport = { kind: PAGE_BUILD, page: import.meta.url };
  let inCall = activePhase(callStore.getState().phase);

  const reports = (): readonly PageReport[] =>
    inCall ? [build, { kind: CALL_ACTIVE, active: true }] : [build];

  const report = (): void => {
    for (const message of reports()) {
      link.controller?.postMessage(message);
    }
  };

  const heard = (event: Event): void => {
    if (!(event instanceof MessageEvent)) {
      return;
    }

    if (requestsPageBuild(event)) {
      for (const message of reports()) {
        event.source?.postMessage(message);
      }
    } else if (announcesNewerBuild(event) && Date.now() - noticedAt >= WORKER_CHECK_SPACING_MS) {
      // A worker forgets its pages each time the browser restarts it, and says this again.
      noticedAt = Date.now();
      void confirmNewerBuild(note);
    }
  };

  const stopCall = callStore.subscribe((state) => {
    const active = activePhase(state.phase);

    if (active !== inCall) {
      inCall = active;
      link.controller?.postMessage({ kind: CALL_ACTIVE, active });
    }
  });

  link.addEventListener("controllerchange", report);
  link.addEventListener("message", heard);
  report();

  return () => {
    stopCall();
    link.removeEventListener("controllerchange", report);
    link.removeEventListener("message", heard);
  };
}

/** Startup quietly swaps the script in the root registration and asks for the latest build. */
export async function registerWorker(
  url: string | null,
  serviceWorker: WorkerRegistrar | null = navigator.serviceWorker ?? null,
): Promise<void> {
  if (url === null || serviceWorker === null) {
    return;
  }

  try {
    const registered = await serviceWorker.register(url, { scope: "/", updateViaCache: "none" });

    registration = registered;
    checkedAt = Date.now();
    await registered.update();
  } catch {
    // Installation can fail while offline; ordinary network navigation still works.
    checkedAt = Number.NEGATIVE_INFINITY;
  }
}

/** Boot may arrive inline or over the dev API. Registration follows the decoded boot in both. */
export function watchWorkerRegistration(): void {
  watchAppUpdateErrors();

  if (import.meta.env.DEV) {
    return;
  }

  watchAutoUpdate();
  watchWorkerUpdates();

  if (navigator.serviceWorker !== undefined) {
    watchPageReports(navigator.serviceWorker);
  }

  store.subscribe((state, previous) => {
    if (state.boot !== null && state.boot !== previous.boot) {
      void registerWorker(state.boot.serviceWorkerUrl);
    }
  });

  void registerWorker(store.getState().boot?.serviceWorkerUrl ?? null);
}
