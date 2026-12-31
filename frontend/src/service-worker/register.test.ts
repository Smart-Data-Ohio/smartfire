import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Boot } from "../store/model.ts";

const NOW = Date.UTC(2026, 11, 30, 12);

/** The entries a build's page names, as the document resolves them. */
const A = `${location.origin}/app/assets/index-aaaaaaaa.js`;

const B = `${location.origin}/app/assets/index-bbbbbbbb.js`;

const BOOT: Boot = {
  user: { id: 7, name: "Ada Lovelace", avatarUrl: "/users/7/avatar" },
  account: {
    name: "Smart Data",
    logoUrl: null,
    logoStillUrl: null,
    bannerUrl: null,
    bannerStillUrl: null,
    uploadLimitBytes: 100 * 1024 * 1024,
  },
  theme: "dark",
  textSize: "default",
  customStyles: null,
  cableUrl: "/cable",
  serviceWorkerUrl: "/service-worker.js",
  version: "2.0.0",
  revision: "abc123",
  appearancePreferences: null,
};

/** A message between the page and its worker. */
interface Note {
  readonly kind: string;
  readonly page?: string;
  readonly version?: string;
  readonly active?: boolean;
}

/** The page's side of `navigator.serviceWorker`, with what it posted to its controller. */
class Link extends EventTarget {
  readonly posted: Note[] = [];

  controller: { postMessage(message: Note): void } | null = {
    postMessage: (message) => this.posted.push(message),
  };

  /** Delivers what the worker sends; gives back what the page answered it. */
  tell(data: Note): Note[] {
    const answers: Note[] = [];
    const event = new MessageEvent("message", { data });

    Object.defineProperty(event, "source", {
      value: { postMessage: (answer: Note) => answers.push(answer) },
    });
    this.dispatchEvent(event);

    return answers;
  }
}

/** The app's page as the server sends it now, naming `entry`. */
const serves = (entry: string) =>
  vi.fn(
    async () =>
      new Response(`<script type="module" src="${entry}"></script>`, {
        headers: { "content-type": "text/html" },
      }),
  );

/** Puts the entry this page booted from in the document, where the probe reads it. */
function runs(entry: string): void {
  const script = document.createElement("script");

  script.type = "module";
  script.src = entry;
  document.head.append(script);
}

/** Lets a probe of the server finish: its request, its body and what follows. */
async function probed(): Promise<void> {
  for (let turn = 0; turn < 5; turn += 1) {
    await vi.advanceTimersByTimeAsync(1);
  }
}

/** A fresh page: the module keeps the registration and what it last checked. */
async function page() {
  vi.resetModules();

  const register = await import("./register.ts");
  const { mutations } = await import("../store/store.ts");
  const { callStore } = await import("../features/huddle/call-store.ts");
  const { noteServerRevision } = await import("../lib/server-revision.ts");
  const update = vi.fn(async () => undefined);
  const registrar = { register: vi.fn(async () => ({ update })) };

  // No test reaches the network: a probe a test doesn't answer finds the server unreachable.
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => {
      throw new TypeError("Failed to fetch");
    }),
  );

  return { ...register, mutations, callStore, noteServerRevision, update, registrar };
}

beforeEach(() => {
  vi.useFakeTimers({ now: NOW });
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();

  for (const script of document.head.querySelectorAll("script")) {
    script.remove();
  }
});

describe("SPA worker registration", () => {
  it("updates the installed root worker at /service-worker.js with scope /", async () => {
    const f = await page();

    await f.registerWorker("/service-worker.js", f.registrar);

    expect(f.registrar.register).toHaveBeenCalledExactlyOnceWith("/service-worker.js", {
      scope: "/",
      updateViaCache: "none",
    });
    expect(f.update).toHaveBeenCalledOnce();
  });

  it("does not register when boot disables enrollment or the browser lacks workers", async () => {
    const f = await page();

    await f.registerWorker(null, f.registrar);
    await f.registerWorker("/service-worker.js", null);
    f.checkForWorkerUpdate(true);

    expect(f.registrar.register).not.toHaveBeenCalled();
    expect(f.update).not.toHaveBeenCalled();
  });
});

describe("asking for a newer worker", () => {
  it("asks at most once a minute, unless something says the server changed", async () => {
    const f = await page();

    await f.registerWorker("/service-worker.js", f.registrar);
    f.checkForWorkerUpdate();
    vi.advanceTimersByTime(59_999);
    f.checkForWorkerUpdate();

    expect(f.update).toHaveBeenCalledTimes(1);

    vi.advanceTimersByTime(1);
    f.checkForWorkerUpdate();

    expect(f.update).toHaveBeenCalledTimes(2);

    f.checkForWorkerUpdate(true);

    expect(f.update).toHaveBeenCalledTimes(3);
  });

  it("asks again straight away after a check that failed, such as one made offline", async () => {
    const f = await page();

    await f.registerWorker("/service-worker.js", f.registrar);
    vi.advanceTimersByTime(60_000);
    f.update.mockRejectedValueOnce(new TypeError("Failed to update a ServiceWorker"));
    f.checkForWorkerUpdate();
    await vi.advanceTimersByTimeAsync(1);
    f.checkForWorkerUpdate();

    expect(f.update).toHaveBeenCalledTimes(3);
  });

  it("asks when the tab is shown, comes back online or returns from the page cache", async () => {
    const f = await page();
    const shown = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");

    await f.registerWorker("/service-worker.js", f.registrar);
    const stop = f.watchWorkerUpdates();

    vi.advanceTimersByTime(60_000);
    document.dispatchEvent(new Event("visibilitychange"));

    expect(f.update).toHaveBeenCalledTimes(1);

    shown.mockReturnValue("visible");
    document.dispatchEvent(new Event("visibilitychange"));

    expect(f.update).toHaveBeenCalledTimes(2);

    vi.advanceTimersByTime(60_000);
    window.dispatchEvent(new Event("online"));

    expect(f.update).toHaveBeenCalledTimes(3);

    vi.advanceTimersByTime(60_000);
    window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: false }));

    expect(f.update).toHaveBeenCalledTimes(3);

    window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true }));

    expect(f.update).toHaveBeenCalledTimes(4);

    stop();
  });

  it("asks every fifteen minutes while the tab stays open and visible", async () => {
    const f = await page();
    const shown = vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");

    await f.registerWorker("/service-worker.js", f.registrar);
    const stop = f.watchWorkerUpdates();

    vi.advanceTimersByTime(15 * 60_000);

    expect(f.update).toHaveBeenCalledTimes(2);

    shown.mockReturnValue("hidden");
    vi.advanceTimersByTime(15 * 60_000);

    expect(f.update).toHaveBeenCalledTimes(2);

    stop();
  });

  it("asks when sync reconnects, and at once when the server ends it for good", async () => {
    const f = await page();

    await f.registerWorker("/service-worker.js", f.registrar);
    const stop = f.watchWorkerUpdates();

    f.mutations.setConnection("online");

    expect(f.update).toHaveBeenCalledTimes(1);

    vi.advanceTimersByTime(60_000);
    f.mutations.setConnection("reconnecting");
    f.mutations.setConnection("online");

    expect(f.update).toHaveBeenCalledTimes(2);

    f.mutations.setConnection("offline");

    expect(f.update).toHaveBeenCalledTimes(3);

    stop();
  });

  it("stops asking", async () => {
    const f = await page();

    vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
    await f.registerWorker("/service-worker.js", f.registrar);
    f.watchWorkerUpdates()();
    vi.advanceTimersByTime(60 * 60_000);
    document.dispatchEvent(new Event("visibilitychange"));
    window.dispatchEvent(new Event("online"));
    f.mutations.setConnection("offline");
    f.noteServerRevision("def456");

    expect(f.update).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe("a server that names another build than the page booted from", () => {
  it("asks for the newer worker at once, and reloads onto the entry the server now names", async () => {
    const f = await page();
    const note = vi.fn<(target: string) => void>();

    runs(A);
    vi.stubGlobal("fetch", serves(B));
    f.mutations.setBoot(BOOT);
    await f.registerWorker("/service-worker.js", f.registrar);
    const stop = f.watchWorkerUpdates(note);

    f.noteServerRevision("abc123");
    await probed();

    expect(f.update).toHaveBeenCalledTimes(1);
    expect(note).not.toHaveBeenCalled();

    f.noteServerRevision("def456");
    f.noteServerRevision("def456");
    await probed();

    expect(f.update).toHaveBeenCalledTimes(2);
    expect(note).toHaveBeenCalledExactlyOnceWith(B);

    stop();
  });

  it("leaves the page alone when the deploy changed nothing the page runs", async () => {
    const f = await page();
    const note = vi.fn<(target: string) => void>();

    runs(A);
    vi.stubGlobal("fetch", serves(A));
    f.mutations.setBoot(BOOT);
    const stop = f.watchWorkerUpdates(note);

    f.noteServerRevision("def456");
    await probed();

    expect(note).not.toHaveBeenCalled();

    stop();
  });

  it("goes by the version when the page booted from a server that named no revision", async () => {
    const f = await page();
    const note = vi.fn<(target: string) => void>();

    runs(A);
    vi.stubGlobal("fetch", serves(B));
    f.mutations.setBoot({ ...BOOT, revision: null });
    const stop = f.watchWorkerUpdates(note);

    f.noteServerRevision("2.0.0");
    await probed();

    expect(note).not.toHaveBeenCalled();

    f.noteServerRevision("2.1.0");
    await probed();

    expect(note).toHaveBeenCalledExactlyOnceWith(B);

    stop();
  });

  it("looks for a newer build when the server ends sync for good", async () => {
    const f = await page();
    const note = vi.fn<(target: string) => void>();

    runs(A);
    vi.stubGlobal("fetch", serves(B));
    const stop = f.watchWorkerUpdates(note);

    f.mutations.setConnection("offline");
    await probed();

    expect(note).toHaveBeenCalledExactlyOnceWith(B);

    stop();
  });

  it("retries a revision probe after a transient failure once the spacing window passes", async () => {
    const f = await page();
    const note = vi.fn<(target: string) => void>();

    const probe = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(new Response("", { status: 503 }))
      .mockImplementationOnce(serves(B));

    runs(A);
    vi.stubGlobal("fetch", probe);
    const stop = f.watchWorkerUpdates(note);

    f.noteServerRevision("rev-1");
    f.noteServerRevision("rev-2");
    await probed();

    expect(note).not.toHaveBeenCalled();

    // Still inside the 60s retry spacing window: coalesced, no spam.
    vi.advanceTimersByTime(30_000);
    f.noteServerRevision("rev-2");
    await probed();

    expect(probe).toHaveBeenCalledTimes(1);

    // Past the spacing window: retries and confirms the newer build.
    vi.advanceTimersByTime(30_000);
    f.noteServerRevision("rev-2");
    await probed();

    expect(probe).toHaveBeenCalledTimes(2);
    expect(note).toHaveBeenCalledExactlyOnceWith(B);

    stop();
  });
});

describe("a server asked about a revision before", () => {
  it("is asked again five minutes on, when a deploy still rolling out served the old page", async () => {
    const f = await page();
    const note = vi.fn<(target: string) => void>();

    const probe = vi
      .fn<typeof fetch>()
      .mockImplementationOnce(serves(A))
      .mockImplementation(serves(B));

    runs(A);
    vi.stubGlobal("fetch", probe);
    f.mutations.setBoot(BOOT);
    const stop = f.watchWorkerUpdates(note);

    f.noteServerRevision("def456");
    await probed();

    expect(probe).toHaveBeenCalledTimes(1);
    expect(note).not.toHaveBeenCalled();

    vi.advanceTimersByTime(240_000);
    f.noteServerRevision("def456");
    await probed();

    expect(probe).toHaveBeenCalledTimes(1);

    vi.advanceTimersByTime(60_000);
    f.noteServerRevision("def456");
    await probed();

    expect(probe).toHaveBeenCalledTimes(2);
    expect(note).toHaveBeenCalledExactlyOnceWith(B);

    stop();
  });

  it("is asked again five minutes on about a newer build too, which a rollback can take away", async () => {
    const f = await page();
    const note = vi.fn<(target: string) => void>();
    const probe = serves(B);

    runs(A);
    vi.stubGlobal("fetch", probe);
    f.mutations.setBoot(BOOT);
    const stop = f.watchWorkerUpdates(note);

    f.noteServerRevision("def456");
    await probed();
    vi.advanceTimersByTime(240_000);
    f.noteServerRevision("def456");
    await probed();

    expect(probe).toHaveBeenCalledTimes(1);

    vi.advanceTimersByTime(60_000);
    f.noteServerRevision("def456");
    await probed();

    expect(probe).toHaveBeenCalledTimes(2);
    expect(note).toHaveBeenCalledTimes(2);
    expect(note).toHaveBeenLastCalledWith(B);

    stop();
  });

  it("asks without credentials for the public page, which leaves the session untouched", async () => {
    const f = await page();
    const probe = serves(A);

    runs(A);
    vi.stubGlobal("fetch", probe);
    f.mutations.setBoot(BOOT);
    const stop = f.watchWorkerUpdates(vi.fn<(target: string) => void>());

    f.noteServerRevision("def456");
    await probed();

    expect(probe).toHaveBeenCalledExactlyOnceWith(
      `${location.origin}/app/about`,
      expect.objectContaining({ cache: "no-store", credentials: "omit" }),
    );

    stop();
  });
});

describe("what the page tells its worker", () => {
  const build = { kind: "smartfire:page-build", page: expect.any(String) };
  const inCall = { kind: "smartfire:call-active", active: true };

  it("reports its build and its call to each worker that takes over or asks", async () => {
    const f = await page();
    const link = new Link();
    const stop = f.watchPageReports(link);

    expect(link.posted).toEqual([build]);

    f.callStore.setState({ phase: "connected" });

    expect(link.posted).toEqual([build, inCall]);

    link.posted.length = 0;
    link.dispatchEvent(new Event("controllerchange"));

    expect(link.posted).toEqual([build, inCall]);
    expect(link.tell({ kind: "smartfire:request-page-build" })).toEqual([build, inCall]);

    stop();
  });

  it("reports a call only when it starts and when it ends", async () => {
    const f = await page();
    const link = new Link();
    const stop = f.watchPageReports(link);

    link.posted.length = 0;
    f.callStore.setState({ phase: "prejoin" });
    f.callStore.setState({ phase: "connecting" });
    f.callStore.setState({ phase: "connected" });
    f.callStore.setState({ phase: "reconnecting" });
    f.callStore.setState({ phase: "failed" });

    expect(link.posted).toEqual([inCall, { kind: "smartfire:call-active", active: false }]);

    stop();
  });

  it("stops reporting", async () => {
    const f = await page();
    const link = new Link();

    f.watchPageReports(link)();
    link.posted.length = 0;
    f.callStore.setState({ phase: "connected" });
    link.dispatchEvent(new Event("controllerchange"));

    expect(link.posted).toEqual([]);
    expect(link.tell({ kind: "smartfire:request-page-build" })).toEqual([]);
  });
});

describe("a worker that says a newer build is live", () => {
  const notice = { kind: "smartfire:update-available", version: "b", page: B };

  it("is believed once the server names that build too", async () => {
    const f = await page();
    const link = new Link();
    const note = vi.fn<(target: string) => void>();

    runs(A);
    vi.stubGlobal("fetch", serves(B));
    const stop = f.watchPageReports(link, note);

    link.tell(notice);
    await probed();

    expect(note).toHaveBeenCalledExactlyOnceWith(B);

    stop();
  });

  it("is ignored when it is the older one: the server names the build this page runs", async () => {
    const f = await page();
    const link = new Link();
    const note = vi.fn<(target: string) => void>();

    runs(B);
    vi.stubGlobal("fetch", serves(B));
    const stop = f.watchPageReports(link, note);

    link.tell({ ...notice, page: A });
    await probed();

    expect(note).not.toHaveBeenCalled();

    stop();
  });

  it("has the server asked about it at most once a minute, however often it says so", async () => {
    const f = await page();
    const link = new Link();
    const server = serves(A);

    runs(A);
    vi.stubGlobal("fetch", server);
    const stop = f.watchPageReports(link, vi.fn<(target: string) => void>());

    link.tell(notice);
    await probed();
    link.tell(notice);
    await probed();

    expect(server).toHaveBeenCalledTimes(1);

    vi.advanceTimersByTime(60_000);
    link.tell(notice);
    await probed();

    expect(server).toHaveBeenCalledTimes(2);

    stop();
  });

  it("is ignored while the server can't be asked", async () => {
    const f = await page();
    const link = new Link();
    const note = vi.fn<(target: string) => void>();

    runs(A);
    const stop = f.watchPageReports(link, note);

    link.tell(notice);
    await probed();

    expect(note).not.toHaveBeenCalled();

    stop();
  });
});
