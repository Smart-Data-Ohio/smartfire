import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Link,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SlackPersonal } from "../../gen/SlackPersonal.ts";
import type { SlackPersonalCatalog } from "../../gen/SlackPersonalCatalog.ts";
import type { SlackRunRow } from "../../gen/SlackRunRow.ts";
import { mutations } from "../../store/store.ts";
import { slack } from "../../sync/admin.ts";
import { PersonalSlackSection } from "./personal-slack-section.tsx";
import {
  LINKED_EMAIL_FACT_TITLE,
  personalGuideProgress,
  shouldOfferSlackPrompt,
} from "./slack-guide.tsx";
import { RESUME_KEY } from "./slack-import-flow.ts";
import { isSlackPromptDismissed, SlackImportPrompt } from "./slack-import-prompt.tsx";

const VIEWER_ID = 42;

function runRow(overrides: Partial<SlackRunRow>): SlackRunRow {
  return {
    id: 10,
    kind: "personal",
    mode: "dry_run",
    status: "completed",
    startedBy: "Ada",
    createdAt: "2026-10-10T12:00:00Z",
    ...overrides,
  };
}

function personalPage(overrides: Partial<SlackPersonal> = {}): SlackPersonal {
  return {
    teamKnown: true,
    connection: { state: "none" },
    connectPath: "/slack/oauth/start?return_to=%2Fslack%2Fimports",
    runs: [],
    activeRun: null,
    ...overrides,
  };
}

const NOW = Date.now();

/** A scan that finished a minute ago with one matched DM. */
function catalog(): SlackPersonalCatalog {
  return {
    scanId: 3,
    status: "completed",
    activeCount: 1,
    checkedCount: 2,
    totalCount: 2,
    skippedEmpty: 1,
    skippedStale: 0,
    error: null,
    startedAt: new Date(NOW - 120_000).toISOString(),
    finishedAt: new Date(NOW - 60_000).toISOString(),
    conversations: [
      {
        id: "D1",
        name: "Grace Hopper",
        kind: "im",
        selfDm: false,
        lastMessageAt: new Date(NOW - 3_600_000).toISOString(),
        peers: [
          {
            slackUserId: "U2",
            name: "Grace Hopper",
            email: "grace@example.com",
            suggestedUserId: 7,
            matchSource: "verified",
            verified: true,
          },
        ],
        coverage: null,
      },
    ],
    users: [{ id: 7, name: "Grace Hopper", email: "grace@example.com", avatarUrl: "/u/7" }],
  };
}

/** Renders the prompt beside routes so navigation and route-hiding can be observed. */
async function renderWithPrompt(initialPath: string): Promise<() => string> {
  const root = createRootRoute({
    component: () => (
      <>
        <SlackImportPrompt />
        <Outlet />
      </>
    ),
  });

  const home = createRoute({
    getParentRoute: () => root,
    path: "/",
    component: () => <Link to="/settings/slack">Slack settings</Link>,
  });

  const settings = createRoute({
    getParentRoute: () => root,
    path: "settings",
    component: () => (
      <>
        <Link to="/">Back to home</Link>
        <Outlet />
      </>
    ),
  });

  const slackSettings = createRoute({
    getParentRoute: () => settings,
    path: "slack",
    component: PersonalSlackSection,
  });

  const slackRun = createRoute({
    getParentRoute: () => settings,
    path: "slack/$runId",
    component: () => <p>Run view</p>,
  });

  const integrations = createRoute({
    getParentRoute: () => settings,
    path: "integrations",
    component: () => <p>Integrations</p>,
  });

  const router = createRouter({
    routeTree: root.addChildren([
      home,
      settings.addChildren([slackSettings, slackRun, integrations]),
    ]),
    basepath: "/app",
    history: createMemoryHistory({ initialEntries: [`/app${initialPath}`] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  return () => router.state.location.pathname;
}

beforeEach(() => {
  localStorage.clear();
  mutations.reset();
  mutations.setBoot({
    user: { id: VIEWER_ID, name: "Ada", avatarUrl: "/users/42/avatar" },
    customStyles: null,
    account: {
      name: "Smart Data",
      logoUrl: null,
      logoStillUrl: null,
      bannerUrl: null,
      bannerStillUrl: null,
      uploadLimitBytes: 10_000_000,
    },
    theme: "system",
    textSize: "default",
    cableUrl: "/cable",
    serviceWorkerUrl: null,
    version: "test",
    revision: null,
    flash: null,
    appearancePreferences: null,
  });
});

afterEach(() => {
  cleanup();
  localStorage.clear();
  sessionStorage.clear();
  mutations.reset();
  vi.restoreAllMocks();
});

describe("personal Slack guide progress", () => {
  it("tracks connect -> scan -> importing -> done as a person progresses", () => {
    expect(personalGuideProgress(personalPage()).activeStep).toBe(1);

    expect(
      personalGuideProgress(personalPage({ connection: { state: "connected" } })).activeStep,
    ).toBe(2);

    expect(
      personalGuideProgress(
        personalPage({
          connection: { state: "connected" },
          runs: [runRow({ id: 8, mode: "import", status: "running" })],
        }),
      ).activeStep,
    ).toBe(4);

    expect(
      personalGuideProgress(
        personalPage({
          connection: { state: "connected" },
          runs: [runRow({ id: 9, mode: "import", status: "completed" })],
        }),
      ).activeStep,
    ).toBe("done");
  });

  it("gives active runs precedence over completed ones, and old previews no step of their own", () => {
    const undoing = personalGuideProgress(
      personalPage({
        connection: { state: "connected" },
        runs: [
          runRow({ id: 15, mode: "import", status: "undoing" }),
          runRow({ id: 9, mode: "import", status: "completed" }),
        ],
      }),
    );

    expect(undoing.activeStep).toBe(4);
    expect(undoing.activeRun).toEqual({ id: 15, mode: "import", status: "undoing" });

    expect(
      personalGuideProgress(
        personalPage({
          connection: { state: "connected" },
          runs: [runRow({ id: 7, mode: "dry_run", status: "completed" })],
        }),
      ).activeStep,
    ).toBe(2);
  });

  it("offers the prompt only when workspace import is ready and no run is active or completed", () => {
    expect(shouldOfferSlackPrompt(personalPage({ teamKnown: false }))).toBe(false);
    expect(shouldOfferSlackPrompt(personalPage())).toBe(true);
    expect(
      shouldOfferSlackPrompt(
        personalPage({ runs: [runRow({ mode: "dry_run", status: "completed" })] }),
      ),
    ).toBe(true);
    expect(
      shouldOfferSlackPrompt(
        personalPage({ runs: [runRow({ mode: "import", status: "running" })] }),
      ),
    ).toBe(false);
    expect(
      shouldOfferSlackPrompt(
        personalPage({ runs: [runRow({ mode: "import", status: "undoing" })] }),
      ),
    ).toBe(false);
    expect(
      shouldOfferSlackPrompt(
        personalPage({ runs: [runRow({ mode: "import", status: "completed" })] }),
      ),
    ).toBe(false);
    expect(
      shouldOfferSlackPrompt(
        personalPage({ runs: [runRow({ mode: "import", status: "undone" })] }),
      ),
    ).toBe(true);
  });
});

describe("SlackImportPrompt", () => {
  it("shows the walkthrough, then opens the DM import modal in place", async () => {
    vi.spyOn(slack, "personal").mockResolvedValue(personalPage());
    vi.spyOn(slack, "personalCatalog").mockResolvedValue(catalog());

    const pathname = await renderWithPrompt("/");
    const prompt = await screen.findByRole("region", { name: "Import your Slack history" });

    fireEvent.click(within(prompt).getByRole("button", { name: "How it works" }));

    const guide = await screen.findByRole("dialog", {
      name: "Import your personal Slack history",
    });

    expect(within(guide).getByText("Connect your Slack account")).toBeTruthy();
    expect(within(guide).getByText("Your privacy:")).toBeTruthy();
    expect(within(guide).queryByText(/private channels/)).toBeNull();
    expect(within(guide).getByRole("link", { name: "Profile settings" }).getAttribute("href")).toBe(
      "/app/settings",
    );

    fireEvent.click(within(guide).getByRole("button", { name: "Import from Slack" }));

    const modal = await screen.findByRole("dialog", { name: "Import your Slack DMs" });

    expect(await within(modal).findByRole("link", { name: "Connect Slack" })).toBeTruthy();
    expect(pathname()).toBe("/");
  });

  it("clears cached eligibility on settings entry so a failed refresh does not re-show stale prompt", async () => {
    const personal = vi
      .spyOn(slack, "personal")
      .mockResolvedValueOnce(personalPage())
      .mockResolvedValueOnce(personalPage())
      .mockRejectedValueOnce(new Error("offline"));

    const pathname = await renderWithPrompt("/");

    await screen.findByRole("region", { name: "Import your Slack history" });
    fireEvent.click(screen.getByRole("link", { name: "Slack settings" }));
    await waitFor(() => expect(pathname()).toBe("/settings/slack"));
    await screen.findByRole("heading", { name: "Your Slack connection" });

    fireEvent.click(screen.getByRole("link", { name: "Back to home" }));
    await waitFor(() => expect(pathname()).toBe("/"));
    await waitFor(() => expect(personal).toHaveBeenCalledTimes(3));
    expect(screen.queryByRole("region", { name: "Import your Slack history" })).toBeNull();
  });

  it("remembers dismissal for the current user", async () => {
    vi.spyOn(slack, "personal").mockResolvedValue(personalPage());

    await renderWithPrompt("/");

    const prompt = await screen.findByRole("region", { name: "Import your Slack history" });

    fireEvent.click(within(prompt).getByRole("button", { name: "Dismiss Slack import prompt" }));

    expect(screen.queryByRole("region", { name: "Import your Slack history" })).toBeNull();
    expect(isSlackPromptDismissed(VIEWER_ID)).toBe(true);
  });

  it("stays hidden when workspace Slack import is not configured or already imported", async () => {
    const personal = vi
      .spyOn(slack, "personal")
      .mockResolvedValue(personalPage({ teamKnown: false }));

    await renderWithPrompt("/");
    await waitFor(() => expect(personal).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("region", { name: "Import your Slack history" })).toBeNull();

    cleanup();
    personal.mockResolvedValue(
      personalPage({ runs: [runRow({ mode: "import", status: "completed" })] }),
    );
    await renderWithPrompt("/");
    await waitFor(() => expect(personal).toHaveBeenCalledTimes(2));
    expect(screen.queryByRole("region", { name: "Import your Slack history" })).toBeNull();
  });

  it("does not appear on settings pages", async () => {
    const personal = vi.spyOn(slack, "personal").mockResolvedValue(personalPage());

    await renderWithPrompt("/settings/integrations");
    expect(screen.queryByRole("region", { name: "Import your Slack history" })).toBeNull();
    expect(personal).not.toHaveBeenCalled();
  });
});

describe("PersonalSlackSection", () => {
  it("offers the DM import and lists imports with an Undo for a completed one", async () => {
    vi.spyOn(slack, "personal").mockResolvedValue(
      personalPage({
        connection: { state: "connected" },
        runs: [
          runRow({ id: 31, mode: "import", status: "completed" }),
          runRow({ id: 12, mode: "dry_run", status: "completed" }),
        ],
      }),
    );
    vi.spyOn(slack, "personalCatalog").mockResolvedValue(catalog());

    await renderWithPrompt("/settings/slack");

    const start = await screen.findByRole("button", { name: "Import DMs from Slack" });
    const imports = screen.getByRole("list", { name: "Your imports" });

    expect(within(imports).getByRole("link", { name: "Import #31" }).getAttribute("href")).toBe(
      "/app/settings/slack/31",
    );
    expect(within(imports).getByRole("button", { name: "Undo" })).toBeTruthy();
    expect(within(imports).queryByText(/#12/)).toBeNull();
    expect(screen.getByRole("heading", { name: "Good to know" })).toBeTruthy();

    fireEvent.click(start);

    const modal = await screen.findByRole("dialog", { name: "Import your Slack DMs" });

    expect(await within(modal).findByRole("checkbox", { name: "Grace Hopper" })).toBeTruthy();
  });

  it("follows an active import instead of starting another", async () => {
    vi.spyOn(slack, "personal").mockResolvedValue(
      personalPage({
        connection: { state: "connected" },
        activeRun: { id: 40, kind: "personal", mode: "import", status: "running" },
        runs: [runRow({ id: 40, mode: "import", status: "running" })],
      }),
    );

    await renderWithPrompt("/settings/slack");

    expect(await screen.findByRole("button", { name: "View active import" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Import DMs from Slack" })).toBeNull();
  });

  it("reopens the modal once after the Slack sign-in round trip", async () => {
    sessionStorage.setItem(RESUME_KEY, "personal");
    vi.spyOn(slack, "personal").mockResolvedValue(
      personalPage({ connection: { state: "connected" } }),
    );
    vi.spyOn(slack, "personalCatalog").mockResolvedValue(catalog());

    await renderWithPrompt("/settings/slack");

    expect(await screen.findByRole("dialog", { name: "Import your Slack DMs" })).toBeTruthy();
    expect(sessionStorage.getItem(RESUME_KEY)).toBeNull();
  });

  it("tells someone whose Slack email differs to link it in their profile, and links there", async () => {
    vi.spyOn(slack, "personal").mockResolvedValue(personalPage());

    const pathname = await renderWithPrompt("/settings/slack");
    const fact = (await screen.findByText(`${LINKED_EMAIL_FACT_TITLE}:`)).closest("li");

    expect(fact?.textContent).toContain(
      "If your Slack account uses another email address, add it under Email addresses in Profile settings.",
    );
    expect(fact?.textContent).toContain("moves over any unclaimed placeholder");
    expect(fact?.textContent).toContain("Connecting Slack also moves your unclaimed placeholder");

    const profile = within(fact ?? document.body).getByRole("link", { name: "Profile settings" });

    expect(profile.getAttribute("href")).toBe("/app/settings");
    fireEvent.click(profile);
    await waitFor(() => expect(pathname()).toBe("/settings"));
  });
});
