import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { type ReactNode, useState } from "react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { SudoMethod } from "../../gen/SudoMethod.ts";
import * as classicForm from "../../lib/classic-form.ts";
import { mutations } from "../../store/store.ts";
import { admin } from "../../sync/admin.ts";
import { ActionError } from "../../sync/run.ts";
import { actions, confirmationGate } from "../../sync/runtime.ts";
import { settings } from "../../sync/settings.ts";
import { installMockNetwork, type MockNetwork } from "../../test/mock-network.ts";
import { removeToast, toastSnapshot } from "../../ui/toast-store.ts";
import { AdminContext } from "../admin/admin-parts.tsx";
import { AuditLogSection } from "../admin/audit-log-section.tsx";
import { DrivePicker } from "../composer/drive-picker.tsx";
import { IntegrationsSection } from "../settings/integrations-section.tsx";
import { SettingsContext } from "../settings/settings-parts.tsx";
import { PersonalSlackSection } from "../slack/personal-slack-section.tsx";
import { SlackSetupSection } from "../slack/slack-setup-section.tsx";
import { pageExit } from "./auth-navigation.ts";
import { ReauthenticateDialog } from "./reauthenticate.tsx";

/** The mock's password (mock/s2/settings.ts). */
const PASSWORD = "secret123456";

let network: MockNetwork;

/** Where the browser navigated or saved a file. */
let left: string[] = [];

/** Lapses the confirmation on the mock: it isn't fresh, and asks with `methods`. */
async function lapse(methods: readonly SudoMethod[] = ["password"]) {
  await network.server.handle({
    method: "POST",
    path: "/__mock/lapse-sudo",
    body: { on: true, methods: [...methods] },
    headers: { "x-csrf-token": network.server.csrfToken() },
  });
}

/** `node` under a memory router (the Slack pages link within the SPA), beside the dialog. */
async function show(node: ReactNode) {
  const root = createRootRoute({
    component: () => (
      <>
        {node}
        <ReauthenticateDialog />
      </>
    ),
  });

  const router = createRouter({
    routeTree: root,
    basepath: "/app",
    history: createMemoryHistory({ initialEntries: ["/app/settings"] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());
}

/** Confirms with the password in the dialog the action opened. */
async function confirmInDialog() {
  const dialog = await screen.findByRole("dialog", { name: "Confirm it's you" });

  await userEvent.type(within(dialog).getByLabelText("Password"), PASSWORD);
  await userEvent.click(within(dialog).getByRole("button", { name: "Confirm password" }));
  await waitFor(() =>
    expect(screen.queryByRole("dialog", { name: "Confirm it's you" })).toBeNull(),
  );
}

/** Cancels the dialog the action opened. */
async function cancelDialog() {
  const dialog = await screen.findByRole("dialog", { name: "Confirm it's you" });

  await userEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
  await waitFor(() =>
    expect(screen.queryByRole("dialog", { name: "Confirm it's you" })).toBeNull(),
  );
}

/** Answers `POST /api/v1/sudo` (a password or code) with `reply` instead of the mock. */
function answerSudo(reply: { readonly status: number; readonly json: Record<string, string> }) {
  const real = network.server.handle.bind(network.server);

  vi.spyOn(network.server, "handle").mockImplementation((request) =>
    request.method === "POST" && request.path === "/api/v1/sudo"
      ? Promise.resolve(reply)
      : real(request),
  );
}

/** Waits `ms` of real time. */
const pause = (ms: number) => act(() => new Promise((resolve) => setTimeout(resolve, ms)));

/** Closes the Drive picker `PickerHost` shows. */
let closePicker: () => void = () => undefined;

/** The Drive picker, open until `closePicker`. */
function PickerHost() {
  const [open, setOpen] = useState(true);

  closePicker = () => setOpen(false);

  return (
    <DrivePicker
      roomId={1}
      attachedFileIds={[]}
      open={open}
      onOpenChange={setOpen}
      onAttach={() => undefined}
    />
  );
}

/** Each caller: how to show it, the control that leaves, and where it goes. */
const callers = [
  {
    name: "Settings › Integrations' Enable Drive previews",
    show: async () => {
      const initial = await settings.load();

      await show(
        <SettingsContext value={{ settings: initial, replace: () => {}, update: () => {} }}>
          <IntegrationsSection />
        </SettingsContext>,
      );
    },
    control: () => screen.findByRole("button", { name: "Enable Drive previews" }),
    target: "GET https://accounts.google.com/o/oauth2/v2/auth?client_id=mock",
  },
  {
    name: "the Drive picker's Enable Drive previews",
    show: async () => {
      // Picker config's empty 404: Drive isn't connected.
      vi.spyOn(actions.drive, "preparePicker").mockRejectedValue(
        new ActionError("NotFound", "404"),
      );
      vi.spyOn(actions.drive, "search").mockResolvedValue({ files: [] });
      await show(
        <DrivePicker
          roomId={1}
          attachedFileIds={[]}
          open
          onOpenChange={() => undefined}
          onAttach={() => undefined}
        />,
      );
    },
    control: () => screen.findByRole("button", { name: "Enable Drive previews" }),
    target: "GET https://accounts.google.com/o/oauth2/v2/auth?client_id=mock",
  },
  {
    name: "Slack import's Connect Slack",
    show: async () => {
      const workspace = await admin.workspace();

      await show(
        <AdminContext value={{ workspace, replace: () => {} }}>
          <SlackSetupSection />
        </AdminContext>,
      );
    },
    control: () => screen.findByRole("link", { name: /connect slack/i }),
    target: "GET /slack/oauth/start?return_to=%2Faccount%2Fslack_import",
  },
  {
    name: "a person's Connect Slack",
    show: () => show(<PersonalSlackSection />),
    control: () => screen.findByRole("link", { name: /connect slack/i }),
    target: "GET /slack/oauth/start?return_to=%2Fslack%2Fimports",
  },
  {
    name: "the audit log's Export CSV",
    show: async () => {
      const workspace = await admin.workspace();

      await show(
        <AdminContext value={{ workspace, replace: () => {} }}>
          <AuditLogSection />
        </AdminContext>,
      );
    },
    control: () => screen.findByRole("link", { name: "Export CSV" }),
    target: "SAVE /account/audit_log.csv",
  },
  {
    name: "Settings › Integrations' Link Google sign-in",
    show: async () => {
      const initial = await settings.load();

      vi.spyOn(classicForm, "postClassicForm").mockImplementation((path) => {
        left.push(`POST ${path}`);
      });
      await show(
        <SettingsContext value={{ settings: initial, replace: () => {}, update: () => {} }}>
          <IntegrationsSection />
        </SettingsContext>,
      );
    },
    control: () => screen.findByRole("button", { name: "Link Google sign-in" }),
    target: "POST /user/profile/google_sign_in_link",
  },
] as const;

beforeAll(() => {
  network = installMockNetwork();

  const meta = document.createElement("meta");

  meta.name = "csrf-token";
  meta.content = network.server.csrfToken();
  document.head.append(meta);
});

afterAll(() => network.restore());

beforeEach(async () => {
  await network.server.handle({ method: "POST", path: "/__mock/reset" });
  left = [];
  window.matchMedia = (query: string) =>
    Object.assign(new EventTarget(), {
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
    });
  vi.spyOn(pageExit, "assign").mockImplementation((url) => {
    left.push(`GET ${url.replace(window.location.origin, "")}`);
  });
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (
    this: HTMLAnchorElement,
  ) {
    if (this.hasAttribute("download")) {
      left.push(`SAVE ${new URL(this.href).pathname}`);
    }
  });
});

afterEach(() => {
  // As if back from the page it left for: the controls go again.
  window.dispatchEvent(new Event("pageshow"));
  confirmationGate.cancel();
  cleanup();
  mutations.reset();
  vi.restoreAllMocks();

  for (const record of [...toastSnapshot()]) {
    removeToast(record.id);
  }
});

describe.each(callers)("$name", (caller) => {
  it("goes at once while the confirmation is fresh", async () => {
    await caller.show();
    await userEvent.click(await caller.control());

    await waitFor(() => expect(left).toEqual([caller.target]));
    expect(screen.queryByRole("dialog", { name: "Confirm it's you" })).toBeNull();
  });

  it("asks in the dialog first when it isn't, then goes", async () => {
    await lapse();
    await caller.show();
    await userEvent.click(await caller.control());
    await confirmInDialog();

    await waitFor(() => expect(left).toEqual([caller.target]));
  });

  it("stays when the person cancels", async () => {
    await lapse();
    await caller.show();
    await userEvent.click(await caller.control());
    await cancelDialog();

    expect(left).toEqual([]);
  });
});

const slack = callers[3];

const auditLog = callers[4];

describe("confirming before a full-page action", () => {
  it("says to click again when Google takes the person away", async () => {
    await lapse(["password", "google"]);
    await slack.show();
    await userEvent.click(await slack.control());

    const dialog = await screen.findByRole("dialog", { name: "Confirm it's you" });

    expect(
      within(dialog).getByText(
        "Google opens in this tab. When you're back, click what you were doing again to finish.",
      ),
    ).toBeTruthy();
  });

  it("leaves a click meant for a new tab to the browser", async () => {
    await lapse();
    await auditLog.show();

    const link = await auditLog.control();

    // The browser opens it; the server's own confirmation page asks there.
    fireEvent.click(link, { ctrlKey: true });

    expect(screen.queryByRole("dialog", { name: "Confirm it's you" })).toBeNull();
    expect(left).toEqual([]);
  });

  it("goes only once for clicks after it left, while the confirmation is fresh", async () => {
    await slack.show();

    const link = await slack.control();

    await userEvent.click(link);
    await waitFor(() => expect(left).toEqual([slack.target]));

    // The page is on its way to Slack: a second click doesn't navigate again.
    await userEvent.click(link);
    await act(() => new Promise((resolve) => setTimeout(resolve, 50)));
    expect(left).toEqual([slack.target]);

    // Back from the back-forward cache, it goes again.
    window.dispatchEvent(new Event("pageshow"));
    await userEvent.click(link);
    await waitFor(() => expect(left).toEqual([slack.target, slack.target]));
  });

  it("a download lets the link go again after a moment, not at once", async () => {
    await auditLog.show();

    const link = await auditLog.control();

    await userEvent.click(link);
    await waitFor(() => expect(left).toEqual([auditLog.target]));
    await userEvent.click(link);
    await act(() => new Promise((resolve) => setTimeout(resolve, 50)));
    expect(left).toEqual([auditLog.target]);

    // The page stayed: after the moment, it saves again.
    await act(() => new Promise((resolve) => setTimeout(resolve, 1000)));
    await userEvent.click(link);
    await waitFor(() => expect(left).toEqual([auditLog.target, auditLog.target]));
  });

  it("signed out meanwhile, goes on to sign in instead", async () => {
    vi.spyOn(actions.confirmation, "confirmFirst").mockResolvedValue({
      kind: "signedOut",
      location: "http://campfire.test/session/new",
    });
    await slack.show();
    await userEvent.click(await slack.control());

    await waitFor(() => expect(left).toEqual(["GET http://campfire.test/session/new"]));
    expect(toastSnapshot()).toEqual([]);
    expect(screen.queryByRole("dialog", { name: "Confirm it's you" })).toBeNull();
  });

  it("a navigation that never happens lets the controls go again after a moment", async () => {
    await slack.show();

    const link = await slack.control();

    await userEvent.click(link);
    await waitFor(() => expect(left).toEqual([slack.target]));
    await userEvent.click(link);
    await pause(50);
    expect(left).toEqual([slack.target]);

    // Still here and showing (a "Leave site?" prompt kept it, or the answer was empty).
    await pause(3100);
    await userEvent.click(link);
    await waitFor(() => expect(left).toEqual([slack.target, slack.target]));
  });

  it("while the page unloads, the controls stay quiet", async () => {
    await slack.show();

    const link = await slack.control();

    await userEvent.click(link);
    await waitFor(() => expect(left).toEqual([slack.target]));
    window.dispatchEvent(new Event("pagehide"));
    await pause(3100);
    await userEvent.click(link);
    await pause(50);
    expect(left).toEqual([slack.target]);
  });

  it("leaving the screen lets the controls go again at once", async () => {
    await slack.show();
    await userEvent.click(await slack.control());
    await waitFor(() => expect(left).toEqual([slack.target]));

    // Another screen, then back: a new visit, nothing pending.
    cleanup();
    await slack.show();
    await userEvent.click(await slack.control());
    await waitFor(() => expect(left).toEqual([slack.target, slack.target]));
  });

  it("signed out while the dialog asks, the password goes on to sign in", async () => {
    await lapse();
    await slack.show();
    await userEvent.click(await slack.control());

    const dialog = await screen.findByRole("dialog", { name: "Confirm it's you" });

    // Another tab signed out: the server hands over to sign in, at 200.
    answerSudo({
      status: 200,
      json: { kind: "navigate", location: "http://campfire.test/session/new" },
    });
    await userEvent.type(within(dialog).getByLabelText("Password"), PASSWORD);
    await userEvent.click(within(dialog).getByRole("button", { name: "Confirm password" }));

    await waitFor(() => expect(left).toEqual(["GET http://campfire.test/session/new"]));
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Confirm it's you" })).toBeNull(),
    );
    expect(confirmationGate.snapshot()).toBeNull();
  });

  it("goes only once for a double click", async () => {
    await lapse();
    await slack.show();

    const link = await slack.control();

    await userEvent.dblClick(link);
    await confirmInDialog();

    await waitFor(() => expect(left).toEqual([slack.target]));
    expect(confirmationGate.snapshot()).toBeNull();
  });
});

describe("Google consent", () => {
  it("closing the Drive picker closes the dialog its consent request opened, and nothing goes", async () => {
    await lapse();
    vi.spyOn(actions.drive, "preparePicker").mockRejectedValue(new ActionError("NotFound", "404"));
    vi.spyOn(actions.drive, "search").mockResolvedValue({ files: [] });
    await show(<PickerHost />);
    await userEvent.click(await screen.findByRole("button", { name: "Enable Drive previews" }));
    await screen.findByRole("dialog", { name: "Confirm it's you" });

    act(() => closePicker());

    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Confirm it's you" })).toBeNull(),
    );
    expect(confirmationGate.snapshot()).toBeNull();
    expect(left).toEqual([]);
    expect(toastSnapshot()).toEqual([]);
  });

  it("keeps the click guard until navigation settles so a double click doesn't overwrite OAuth state", async () => {
    const google = callers[0];

    if (google === undefined) throw new Error("missing Google caller");

    await google.show();

    const button = await google.control();

    await userEvent.click(button);
    await waitFor(() => expect(left).toEqual([google.target]));
    await userEvent.click(button);
    await pause(50);
    expect(left).toEqual([google.target]);

    // Returning via bfcache (`pageshow`) releases the guard immediately.
    window.dispatchEvent(new Event("pageshow"));
    await userEvent.click(button);
    await waitFor(() => expect(left).toEqual([google.target, google.target]));
  });
});
