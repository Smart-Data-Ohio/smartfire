import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SessionList } from "../../gen/SessionList.ts";
import { settings } from "../../sync/settings.ts";
import { installFakePushBrowser } from "../../test/fake-push-browser.ts";
import { installMockNetwork, type MockNetwork } from "../../test/mock-network.ts";
import { toastSnapshot } from "../../ui/toast-store.ts";
import { SessionsSection } from "./sessions-section.tsx";

const THIS_BROWSER: SessionList = {
  notice: null,
  sessions: [
    {
      id: 1,
      current: true,
      description: "This browser",
      ipAddress: null,
      createdAt: "2026-11-16T12:00:00Z",
      lastActiveAt: "2026-11-16T12:00:00Z",
    },
  ],
};

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function signOutThisBrowser(): Promise<void> {
  fireEvent.click(await screen.findByRole("button", { name: "Sign out" }));
  fireEvent.click(
    within(screen.getByRole("alertdialog")).getByRole("button", { name: "Sign out" }),
  );
}

it("clears the badge before leaving after signing out this device", async () => {
  const clearAppBadge = vi.fn(async () => undefined);
  const assign = vi.fn();
  vi.stubGlobal("navigator", { clearAppBadge });
  vi.stubGlobal("window", { ...window, document, location: { assign } });
  vi.spyOn(settings, "sessions").mockResolvedValue(THIS_BROWSER);
  const signOutHere = vi.spyOn(settings, "signOutHere").mockResolvedValue({ location: "/" });
  render(<SessionsSection />);
  await signOutThisBrowser();
  await waitFor(() => expect(assign).toHaveBeenCalledWith("/app/session/new"));
  expect(signOutHere).toHaveBeenCalledOnce();
  expect(clearAppBadge).toHaveBeenCalledOnce();
});

describe("a sign-out the server refuses", () => {
  let network: MockNetwork;

  beforeEach(() => {
    network = installMockNetwork();
  });

  afterEach(() => network.restore());

  it("stays on the screen, keeps push subscribed and says why", async () => {
    const push = installFakePushBrowser();
    const clearAppBadge = vi.fn(async () => undefined);
    const handle = network.server.handle.bind(network.server);
    const deletes: unknown[] = [];

    Object.defineProperty(navigator, "clearAppBadge", { value: clearAppBadge, configurable: true });

    // A rate limit answers before the session ends: decoded, not thrown.
    vi.spyOn(network.server, "handle").mockImplementation(async (request) => {
      if (request.method === "DELETE" && request.path === "/api/v1/session") {
        deletes.push(request.body);

        return {
          status: 429,
          json: { kind: "error", fieldErrors: { base: ["Too many requests. Try again later."] } },
        };
      }

      return handle(request);
    });
    vi.spyOn(settings, "sessions").mockResolvedValue(THIS_BROWSER);

    try {
      render(<SessionsSection />);
      await signOutThisBrowser();
      await waitFor(() =>
        expect(toastSnapshot()).toContainEqual(
          expect.objectContaining({
            title: "Couldn't sign that session out",
            description: "Too many requests. Try again later.",
          }),
        ),
      );
      expect(deletes).toEqual([{ pushSubscriptionEndpoint: push.endpoint }]);
      expect(push.unsubscribe).not.toHaveBeenCalled();
      expect(push.subscribed()).toBe(true);
      expect(clearAppBadge).not.toHaveBeenCalled();
      const row = within(screen.getByRole("list")).getByRole("button", { name: "Sign out" });

      expect(row.hasAttribute("disabled")).toBe(false);
    } finally {
      push.restore();
      Reflect.deleteProperty(navigator, "clearAppBadge");
    }
  });
});
