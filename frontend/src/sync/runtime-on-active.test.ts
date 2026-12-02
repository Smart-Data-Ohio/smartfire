import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { meFixture } from "../api/testing.ts";
import type { Boot } from "../store/model.ts";

// The app's runtime as a cold load meets it: a room's effect subscribes before the shell starts
// the engine. The server is a fake that knows the signed-in person; the socket never opens.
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
  theme: "system",
  textSize: "default",
  customStyles: null,
  cableUrl: "/cable",
  version: "test",
  revision: null,
  appearancePreferences: null,
  serviceWorkerUrl: null,
};

/** The server: who is signed in, and nothing else. */
async function fakeServer(input: RequestInfo | URL): Promise<Response> {
  const url = new URL(input instanceof Request ? input.url : String(input), window.location.href);

  return url.pathname === "/api/v1/me"
    ? Response.json(meFixture)
    : new Response(null, { status: 404 });
}

/** A socket that never opens, so the engine waits without touching the network. */
class SilentWebSocket extends EventTarget {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  readonly readyState = 0;
  readonly protocol = "";
  binaryType = "blob";
  send(): void {}
  close(): void {}
}

let loaded: typeof import("./runtime.ts") | null = null;

let Presence: typeof import("./presence.ts").Presence;

/** A fresh copy of the runtime module: nothing built, nothing registered. */
async function freshRuntime(): Promise<typeof import("./runtime.ts")> {
  vi.resetModules();
  loaded = await import("./runtime.ts");
  ({ Presence } = await import("./presence.ts"));

  return loaded;
}

beforeEach(() => {
  const boot = document.createElement("script");

  boot.type = "application/json";
  boot.id = "boot";
  boot.textContent = JSON.stringify(BOOT);
  document.body.append(boot);
  vi.stubGlobal("WebSocket", SilentWebSocket);
  vi.stubGlobal("fetch", vi.fn(fakeServer));
});

afterEach(async () => {
  await loaded?.runtime.dispose();
  loaded = null;
  document.getElementById("boot")?.remove();
  vi.unstubAllGlobals();
});

it("tells a listener registered before the runtime exists once the tab is used after start", async () => {
  const { actions, runtime } = await freshRuntime();
  const listener = vi.fn();

  actions.onActive(listener);
  expect(runtime.cachedContext).toBeUndefined();

  await actions.start();
  expect(listener).not.toHaveBeenCalled();
  // Input as the browser's events deliver it, straight to `Presence`: `start` handed it over.
  await runtime.runPromise(Presence.use((presence) => presence.noteActivity));

  expect(listener).toHaveBeenCalledTimes(1);
});

it("never calls a listener unsubscribed before the runtime exists", async () => {
  const { actions, runtime } = await freshRuntime();
  const dropped = vi.fn();
  const kept = vi.fn();

  const stop = actions.onActive(dropped);

  stop();
  stop();
  expect(runtime.cachedContext).toBeUndefined();

  await actions.start();
  actions.onActive(kept);
  actions.noteActivity();

  await vi.waitFor(() => expect(kept).toHaveBeenCalledTimes(1));
  expect(dropped).not.toHaveBeenCalled();
});

it("stops a listener that was queued, after start handed it over", async () => {
  const { actions } = await freshRuntime();
  const listener = vi.fn();
  const witness = vi.fn();

  const stop = actions.onActive(listener);

  await actions.start();
  stop();
  actions.onActive(witness);
  actions.noteActivity();

  await vi.waitFor(() => expect(witness).toHaveBeenCalledTimes(1));
  expect(listener).not.toHaveBeenCalled();
});
