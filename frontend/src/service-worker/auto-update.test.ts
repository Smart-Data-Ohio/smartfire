import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type CallPhase, callStore, initialCallState } from "../features/huddle/call-store.ts";
import { noteLastInput, takeStashedActivity } from "../lib/auto-reload-activity.ts";
import type { PendingMessage } from "../store/model.ts";
import { initialState } from "../store/state.ts";
import { mutations, store } from "../store/store.ts";
import { AUTO_RELOAD_IDLE_MS, autoUpdater, UPDATE_BANNER_DELAY_MS } from "./auto-update.ts";
import type { BuildProbeResult } from "./update-required.ts";

const NOW = Date.UTC(2026, 11, 30, 12);

const B = "https://smartfire.test/app/assets/index-bbbbbbbb.js";

const C = "https://smartfire.test/app/assets/index-cccccccc.js";

/** Longer than the wait between two looks at a pending update. */
const A_WHILE = 15_000;

const UNSENT: PendingMessage = {
  clientMessageId: "client-1",
  roomId: 12,
  threadId: null,
  attachmentSignedId: null,
  attachment: null,
  replyToMessageId: null,
  replyNotifyAuthor: null,
  creatorId: 7,
  markdownSource: "Still sending",
  createdAt: "2026-12-30T12:00:00Z",
  state: "sending",
  error: null,
};

/** Every tab a test opened: one left watching would answer the next test's events too. */
const opened: (() => void)[] = [];

beforeEach(() => {
  vi.useFakeTimers({ now: NOW });
});

afterEach(() => {
  for (const stop of opened.splice(0)) {
    stop();
  }

  vi.useRealTimers();
  vi.restoreAllMocks();
  sessionStorage.clear();
  noteLastInput(null);
  store.setState(initialState, true);
  callStore.setState(initialCallState, true);
  document.body.replaceChildren();
});

/** A tab running an older build, as its person left it. `confirm` asks the server its build. */
function tab(
  visibility: DocumentVisibilityState = "visible",
  confirm?: () => Promise<BuildProbeResult>,
) {
  const shown = vi.spyOn(document, "visibilityState", "get").mockReturnValue(visibility);
  const online = vi.spyOn(navigator, "onLine", "get").mockReturnValue(true);
  const reload = vi.fn<() => void>();
  const announce = vi.fn<() => void>();
  const withdraw = vi.fn<() => void>();
  const updater = autoUpdater(reload, announce, confirm, withdraw);
  const stop = updater.watch();

  opened.push(stop);

  return {
    updater,
    reload,
    announce,
    withdraw,
    stop,
    show(state: DocumentVisibilityState) {
      shown.mockReturnValue(state);
      document.dispatchEvent(new Event("visibilitychange"));
    },
    connect(connected: boolean) {
      online.mockReturnValue(connected);
      window.dispatchEvent(new Event(connected ? "online" : "offline"));
    },
  };
}

describe("reloading a tab onto a newer build", () => {
  it("reloads a hidden tab at once", () => {
    const f = tab("hidden");

    f.updater.note(B);

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("reloads once for a build it hears about twice", () => {
    const f = tab("hidden");

    f.updater.note(B);
    f.updater.note(B);
    vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS * 3);

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("leaves a tab in use alone until it has sat untouched for a minute", () => {
    const f = tab();

    f.updater.note(B);
    vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS - 1);

    expect(f.reload).not.toHaveBeenCalled();

    vi.advanceTimersByTime(A_WHILE);

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it.each(["pointerdown", "keydown", "input", "wheel"])("counts a %s as using the tab", (type) => {
    const f = tab();

    f.updater.note(B);
    vi.advanceTimersByTime(50_000);
    document.body.dispatchEvent(new Event(type, { bubbles: true }));
    vi.advanceTimersByTime(50_000);

    expect(f.reload).not.toHaveBeenCalled();

    vi.advanceTimersByTime(10_000 + A_WHILE);

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("counts focusing the window as using the tab", () => {
    const f = tab();

    f.updater.note(B);
    vi.advanceTimersByTime(50_000);
    window.dispatchEvent(new Event("focus"));
    vi.advanceTimersByTime(50_000);

    expect(f.reload).not.toHaveBeenCalled();
  });

  it("reloads when the person leaves the tab", () => {
    const f = tab();

    f.updater.note(B);
    f.show("hidden");

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("reloads a tab its person comes back to, before they do anything in it", () => {
    const f = tab("hidden");
    const dialog = document.createElement("dialog");

    dialog.setAttribute("open", "");
    document.body.append(dialog);
    f.updater.note(B);
    dialog.remove();
    f.show("visible");

    expect(f.reload).toHaveBeenCalledOnce();
  });
});

describe("what a reload would interrupt", () => {
  it.each<CallPhase>(["prejoin", "connecting", "connected", "reconnecting"])(
    "waits out a call that is %s",
    (phase) => {
      const f = tab("hidden");

      callStore.setState({ phase });
      f.updater.note(B);
      vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS * 2);

      expect(f.reload).not.toHaveBeenCalled();

      callStore.setState({ phase: "idle" });

      expect(f.reload).toHaveBeenCalledOnce();
    },
  );

  it("doesn't wait for a call that failed, whose notice nobody closed", () => {
    const f = tab("hidden");

    callStore.setState({ phase: "failed" });
    f.updater.note(B);

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("reloads once a call it waited out fails", () => {
    const f = tab("hidden");

    callStore.setState({ phase: "reconnecting" });
    f.updater.note(B);

    expect(f.reload).not.toHaveBeenCalled();

    callStore.setState({ phase: "failed" });

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("waits for unsent messages to send", () => {
    const f = tab("hidden");

    mutations.addPending(UNSENT);
    f.updater.note(B);
    vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS * 2);

    expect(f.reload).not.toHaveBeenCalled();

    mutations.discardPending(UNSENT.clientMessageId);

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("waits while an upload or an unsaved edit holds it off, however many do", () => {
    const f = tab("hidden");
    const upload = f.updater.block();
    const edit = f.updater.block();

    f.updater.note(B);

    expect(f.updater.blockers()).toBe(2);

    upload();
    upload();
    vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS * 2);

    expect(f.updater.blockers()).toBe(1);
    expect(f.reload).not.toHaveBeenCalled();

    edit();

    expect(f.updater.blockers()).toBe(0);
    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("waits while the tab is offline, where a reload would show the offline page", () => {
    const f = tab("hidden");

    f.connect(false);
    f.updater.note(B);
    vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS * 2);

    expect(f.reload).not.toHaveBeenCalled();

    f.connect(true);

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("waits while a dialog is open", () => {
    const f = tab("hidden");
    const dialog = document.createElement("dialog");

    dialog.setAttribute("open", "");
    document.body.append(dialog);
    f.updater.note(B);
    vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS * 2);

    expect(f.reload).not.toHaveBeenCalled();

    dialog.remove();
    vi.advanceTimersByTime(A_WHILE);

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("waits while a field someone typed in still holds their text", () => {
    const f = tab();
    const field = document.createElement("textarea");

    document.body.append(field);
    field.value = "Half an edit";
    field.dispatchEvent(new Event("input", { bubbles: true }));
    f.updater.note(B);
    f.show("hidden");
    vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS * 2);

    expect(f.reload).not.toHaveBeenCalled();

    field.remove();
    vi.advanceTimersByTime(A_WHILE);

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("doesn't wait for a draft the composer keeps across a reload", () => {
    const f = tab();
    const composer = document.createElement("textarea");

    composer.dataset.keepsDraft = "";
    document.body.append(composer);
    composer.value = "Half a message";
    composer.dispatchEvent(new Event("input", { bubbles: true }));
    f.updater.note(B);
    f.show("hidden");

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("waits while something is playing", () => {
    const f = tab("hidden");
    const audio = document.createElement("audio");

    vi.spyOn(audio, "paused", "get").mockReturnValue(false);
    document.body.append(audio);
    f.updater.note(B);
    vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS * 2);

    expect(f.reload).not.toHaveBeenCalled();
  });
});

describe("a reload that can't happen yet", () => {
  it("offers a reload by hand once an update has waited two minutes", () => {
    const f = tab("hidden");
    const release = f.updater.block();

    f.updater.note(B);
    vi.advanceTimersByTime(UPDATE_BANNER_DELAY_MS - A_WHILE);

    expect(f.announce).not.toHaveBeenCalled();

    vi.advanceTimersByTime(A_WHILE * 2);

    expect(f.announce).toHaveBeenCalledOnce();
    expect(f.reload).not.toHaveBeenCalled();

    release();

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("says nothing while no update is waiting", () => {
    const f = tab("hidden");

    f.updater.block();
    vi.advanceTimersByTime(UPDATE_BANNER_DELAY_MS * 2);

    expect(f.announce).not.toHaveBeenCalled();
    expect(f.reload).not.toHaveBeenCalled();
  });
});

describe("a reload that didn't bring the newer build", () => {
  /** The same tab after its reload: a new page, with what the last one left in session storage. */
  function reloaded(after: number) {
    vi.advanceTimersByTime(after);

    return tab("hidden");
  }

  it("doesn't reload again for the same build, and offers a reload by hand", () => {
    const first = tab("hidden");

    first.updater.note(B);
    first.stop();

    const second = reloaded(5_000);

    second.updater.note(B);
    vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS * 20);

    expect(second.reload).not.toHaveBeenCalled();
    expect(second.announce).toHaveBeenCalledOnce();
  });

  it("doesn't reload twice within a minute, whatever the build", () => {
    const first = tab("hidden");

    first.updater.note(B);
    first.stop();

    const second = reloaded(59_000);

    second.updater.note(C);

    expect(second.reload).not.toHaveBeenCalled();
    expect(second.announce).toHaveBeenCalledOnce();
  });

  it("reloads for the next build once a minute has passed", () => {
    const first = tab("hidden");

    first.updater.note(B);
    first.stop();

    const second = reloaded(60_000);

    second.updater.note(C);

    expect(second.reload).toHaveBeenCalledOnce();
    expect(second.announce).not.toHaveBeenCalled();
  });

  it("reloads for the same build again after ten minutes", () => {
    const first = tab("hidden");

    first.updater.note(B);
    first.stop();

    const second = reloaded(599_000);

    second.updater.note(B);

    expect(second.reload).not.toHaveBeenCalled();
    second.stop();

    const third = reloaded(1_000);

    third.updater.note(B);

    expect(third.reload).toHaveBeenCalledOnce();
  });

  it("never reloads when it can't remember that it did", () => {
    const f = tab("hidden");

    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("Storage is disabled", "SecurityError");
    });
    f.updater.note(B);

    expect(f.reload).not.toHaveBeenCalled();
    expect(f.announce).toHaveBeenCalledOnce();
  });
});

describe("asking the server right before a reload", () => {
  /** A server whose answers the test gives, one for each time the tab asked. */
  function server() {
    const waiting: ((result: BuildProbeResult) => void)[] = [];

    const confirm = vi.fn<() => Promise<BuildProbeResult>>(
      () =>
        new Promise((resolve) => {
          waiting.push(resolve);
        }),
    );

    return {
      confirm,
      async answer(result: BuildProbeResult) {
        waiting.shift()?.(result);
        await vi.advanceTimersByTimeAsync(0);
      },
    };
  }

  /** The reload this tab last recorded, as the loop guard keeps it. */
  const lastReload = (): string => sessionStorage.getItem("smartfire:auto-reload") ?? "";

  it("reloads only once the server says it still serves a newer build", async () => {
    const s = server();
    const f = tab("hidden", s.confirm);

    f.updater.note(B);

    expect(s.confirm).toHaveBeenCalledOnce();
    expect(f.reload).not.toHaveBeenCalled();

    await s.answer({ status: "newer", entry: B });

    expect(f.reload).toHaveBeenCalledOnce();
    expect(lastReload()).toContain(JSON.stringify(B));
  });

  it("reloads onto the build the server serves now, not the one it heard about", async () => {
    const s = server();
    const first = tab("hidden", s.confirm);

    first.updater.note(B);
    await s.answer({ status: "newer", entry: C });

    expect(first.reload).toHaveBeenCalledOnce();
    expect(lastReload()).toContain(JSON.stringify(C));
  });

  it("asks once however often it looks while the server is answering", async () => {
    const s = server();
    const f = tab("hidden", s.confirm);

    f.updater.note(B);
    f.updater.note(C);
    f.show("visible");
    f.show("hidden");
    vi.advanceTimersByTime(A_WHILE * 3);

    expect(s.confirm).toHaveBeenCalledOnce();

    await s.answer({ status: "newer", entry: C });

    expect(f.reload).toHaveBeenCalledOnce();
    expect(s.confirm).toHaveBeenCalledOnce();
  });

  it("stays put while the server doesn't answer, and asks again at its next look", async () => {
    const s = server();
    const f = tab("hidden", s.confirm);

    f.updater.note(B);
    await s.answer({ status: "failed" });

    expect(f.reload).not.toHaveBeenCalled();
    expect(sessionStorage.getItem("smartfire:auto-reload")).toBeNull();
    expect(takeStashedActivity(Date.now())).toBeNull();

    vi.advanceTimersByTime(A_WHILE);

    expect(s.confirm).toHaveBeenCalledTimes(2);

    await s.answer({ status: "newer", entry: B });

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("asks again as soon as the tab is back online", async () => {
    const s = server();
    const f = tab("hidden", s.confirm);

    f.updater.note(B);
    f.connect(false);
    await s.answer({ status: "failed" });
    f.connect(true);

    expect(s.confirm).toHaveBeenCalledTimes(2);

    await s.answer({ status: "newer", entry: B });

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("counts a question that threw as no answer", async () => {
    const confirm = vi
      .fn<() => Promise<BuildProbeResult>>()
      .mockImplementationOnce(() => {
        throw new Error("no document");
      })
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValue({ status: "newer", entry: B });

    const f = tab("hidden", confirm);

    f.updater.note(B);
    await vi.advanceTimersByTimeAsync(A_WHILE);

    expect(confirm).toHaveBeenCalledTimes(2);
    expect(f.reload).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(A_WHILE);

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("offers a reload by hand when the server hasn't answered for two minutes", async () => {
    const confirm = vi
      .fn<() => Promise<BuildProbeResult>>()
      .mockResolvedValue({ status: "failed" });

    const f = tab("hidden", confirm);

    f.updater.note(B);
    await vi.advanceTimersByTimeAsync(UPDATE_BANNER_DELAY_MS - A_WHILE);

    expect(f.announce).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(A_WHILE * 2);

    expect(f.announce).toHaveBeenCalledOnce();
    expect(f.reload).not.toHaveBeenCalled();
  });

  it("stays put, withdraws an overdue strip, and stops asking when the server rolled back", async () => {
    const s = server();
    const f = tab("visible", s.confirm);
    const release = f.updater.block();

    f.updater.note(B);
    vi.advanceTimersByTime(UPDATE_BANNER_DELAY_MS + A_WHILE);

    expect(f.announce).toHaveBeenCalledOnce();

    release();
    await s.answer({ status: "same" });
    vi.advanceTimersByTime(UPDATE_BANNER_DELAY_MS * 2);

    expect(f.reload).not.toHaveBeenCalled();
    expect(f.withdraw).toHaveBeenCalledOnce();
    expect(s.confirm).toHaveBeenCalledOnce();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("asks again when it hears of the build once more after the server went back", async () => {
    const s = server();
    const f = tab("hidden", s.confirm);

    f.updater.note(B);
    await s.answer({ status: "same" });
    f.updater.note(B);

    expect(s.confirm).toHaveBeenCalledTimes(2);

    await s.answer({ status: "newer", entry: B });

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("doesn't reload into something that began while the server answered", async () => {
    const s = server();
    const f = tab("hidden", s.confirm);

    f.updater.note(B);
    callStore.setState({ phase: "connecting" });
    await s.answer({ status: "newer", entry: B });

    expect(f.reload).not.toHaveBeenCalled();
    expect(sessionStorage.getItem("smartfire:auto-reload")).toBeNull();

    callStore.setState({ phase: "idle" });

    expect(s.confirm).toHaveBeenCalledTimes(2);

    await s.answer({ status: "newer", entry: B });

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("doesn't reload a tab its person picked up again while the server answered", async () => {
    const s = server();
    const f = tab("visible", s.confirm);

    f.updater.note(B);
    vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS + A_WHILE);

    expect(s.confirm).toHaveBeenCalledOnce();

    document.body.dispatchEvent(new Event("pointerdown", { bubbles: true }));
    await s.answer({ status: "newer", entry: B });

    expect(f.reload).not.toHaveBeenCalled();

    vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS + A_WHILE);

    expect(s.confirm).toHaveBeenCalledTimes(2);

    await s.answer({ status: "newer", entry: B });

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("reloads a tab its person came back to, even when focus fires while the server answers", async () => {
    const s = server();
    const f = tab("hidden", s.confirm);

    f.updater.note(B);
    f.show("visible");
    window.dispatchEvent(new Event("focus"));
    await s.answer({ status: "newer", entry: B });

    expect(f.reload).toHaveBeenCalledOnce();
  });

  it("doesn't reload a tab that stopped watching while the server answered", async () => {
    const s = server();
    const f = tab("hidden", s.confirm);

    f.updater.note(B);
    f.stop();
    await s.answer({ status: "newer", entry: B });

    expect(f.reload).not.toHaveBeenCalled();
  });

  it("refuses a reload that would loop onto the build the server confirmed", async () => {
    const s = server();
    const first = tab("hidden", s.confirm);

    first.updater.note(B);
    await s.answer({ status: "newer", entry: B });
    first.stop();
    vi.advanceTimersByTime(5_000);

    const second = tab("hidden", s.confirm);

    second.updater.note(B);
    await s.answer({ status: "newer", entry: B });

    expect(second.reload).not.toHaveBeenCalled();
    expect(second.announce).toHaveBeenCalledOnce();
  });
});

describe("around the reload", () => {
  it("leaves when the tab was last used for the next page, so an idle tab stays idle", () => {
    const f = tab("hidden");

    noteLastInput(NOW - 3_600_000);
    vi.advanceTimersByTime(1_000);
    f.updater.note(B);

    expect(f.reload).toHaveBeenCalledOnce();
    expect(takeStashedActivity(NOW + 2_000)).toEqual({ lastInputAt: NOW - 3_600_000 });
  });

  it("stops watching", () => {
    const f = tab();

    f.updater.note(B);
    f.stop();
    f.show("hidden");
    vi.advanceTimersByTime(AUTO_RELOAD_IDLE_MS * 3);

    expect(f.reload).not.toHaveBeenCalled();
    expect(f.announce).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
  });
});
