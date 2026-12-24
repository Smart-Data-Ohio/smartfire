import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SlackCatalogDm } from "../../gen/SlackCatalogDm.ts";
import type { SlackPersonalCatalog } from "../../gen/SlackPersonalCatalog.ts";
import type { StartPersonalDmImport } from "../../gen/StartPersonalDmImport.ts";
import { slack } from "../../sync/admin.ts";
import { PersonalSlackImportModal } from "./personal-slack-import-modal.tsx";

const DAY_MS = 86_400_000;

const NOW = Date.now();

const ago = (ms: number) => new Date(NOW - ms).toISOString();

function dm(id: string, name: string, userId: number, lastMessageAt: string): SlackCatalogDm {
  return {
    id,
    name,
    kind: "im",
    selfDm: false,
    lastMessageAt,
    peers: [
      {
        slackUserId: `U${userId}`,
        name,
        email: null,
        suggestedUserId: userId,
        matchSource: "verified",
        verified: true,
      },
    ],
    coverage: null,
  };
}

/** A scan from a minute ago: Grace wrote 10 days ago, Alan about 4 months ago. */
function catalog(): SlackPersonalCatalog {
  return {
    scanId: 3,
    status: "completed",
    activeCount: 2,
    checkedCount: 2,
    totalCount: 2,
    skippedEmpty: 0,
    skippedStale: 0,
    error: null,
    startedAt: ago(120_000),
    finishedAt: ago(60_000),
    conversations: [
      dm("D1", "Grace Hopper", 7, ago(10 * DAY_MS)),
      dm("D2", "Alan Turing", 8, ago(120 * DAY_MS)),
    ],
    users: [
      { id: 7, name: "Grace Hopper", email: null, avatarUrl: "/u/7" },
      { id: 8, name: "Alan Turing", email: null, avatarUrl: "/u/8" },
    ],
  };
}

async function openModal(scan: SlackPersonalCatalog = catalog()) {
  vi.spyOn(slack, "personal").mockResolvedValue({
    teamKnown: true,
    connection: { state: "connected" },
    connectPath: "/slack/oauth/start",
    runs: [],
    activeRun: null,
  });
  vi.spyOn(slack, "personalCatalog").mockResolvedValue(scan);

  render(<PersonalSlackImportModal open onOpenChange={() => undefined} />);

  const modal = await screen.findByRole("dialog", { name: "Import your Slack DMs" });

  await within(modal).findByRole("radiogroup", { name: "How far back" });

  return modal;
}

const pickWindow = (modal: HTMLElement, label: string) =>
  fireEvent.click(within(modal).getByRole("radio", { name: label }));

beforeEach(() => {
  localStorage.clear();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("PersonalSlackImportModal's time window", () => {
  it("hides and leaves out DMs quiet for longer than the default 3 months", async () => {
    const start = vi
      .spyOn(slack, "startPersonalDmImport")
      .mockReturnValue(new Promise(() => undefined));

    const modal = await openModal();

    expect(await within(modal).findByRole("checkbox", { name: "Grace Hopper" })).toBeTruthy();
    expect(within(modal).queryByRole("checkbox", { name: "Alan Turing" })).toBeNull();
    expect(
      within(modal).getByText("1 older conversation outside the last 3 months is hidden."),
    ).toBeTruthy();
    expect(within(modal).getByText(/1 conversation selected · Last 3 months/)).toBeTruthy();

    fireEvent.click(within(modal).getByRole("button", { name: "Start import" }));

    expect(start).toHaveBeenCalledWith({
      window: "3m",
      conversations: [{ conversationId: "D1", userMappings: { U7: 7 } }],
    } satisfies StartPersonalDmImport);
  });

  it("brings an older DM back, still checked, when the window grows to 6 months", async () => {
    const modal = await openModal();

    await within(modal).findByRole("checkbox", { name: "Grace Hopper" });
    pickWindow(modal, "6 months");

    expect(within(modal).getByRole("checkbox", { name: "Alan Turing" })).toBeTruthy();
    expect(within(modal).queryByText(/outside the last/)).toBeNull();
    expect(within(modal).getByText(/2 conversations selected · Last 6 months/)).toBeTruthy();
  });

  it("says so when no DM is active in a short window, and offers the longest one", async () => {
    const modal = await openModal();

    await within(modal).findByRole("checkbox", { name: "Grace Hopper" });
    pickWindow(modal, "1 week");

    expect(within(modal).getByText("No DMs active in the last 1 week")).toBeTruthy();
    expect(
      within(modal).getByText(
        "2 older conversations had messages in the last 6 months. Choose a longer time range above to include them.",
      ),
    ).toBeTruthy();
    expect(within(modal).queryByRole("checkbox", { name: "Grace Hopper" })).toBeNull();
    expect(within(modal).getByText(/No conversations selected/)).toBeTruthy();
    expect(
      within(modal).getByRole("button", { name: "Start import" }).hasAttribute("disabled"),
    ).toBe(true);
    // The window stays changeable.
    expect(within(modal).getByRole("radiogroup", { name: "How far back" })).toBeTruthy();

    fireEvent.click(within(modal).getByRole("button", { name: "Show last 6 months" }));

    expect(within(modal).getByRole("checkbox", { name: "Grace Hopper" })).toBeTruthy();
    expect(within(modal).getByRole("checkbox", { name: "Alan Turing" })).toBeTruthy();
  });

  it("offers Refresh from Slack right away when a cached scan has aged past 6 months", async () => {
    vi.spyOn(slack, "personal").mockResolvedValue({
      teamKnown: true,
      connection: { state: "connected" },
      connectPath: "/slack/oauth/start",
      runs: [],
      activeRun: null,
    });
    vi.spyOn(slack, "personalCatalog").mockResolvedValue({
      ...catalog(),
      activeCount: 1,
      checkedCount: 1,
      totalCount: 1,
      conversations: [dm("DOLD", "Ada Lovelace", 9, ago(190 * DAY_MS))],
      users: [{ id: 9, name: "Ada Lovelace", email: null, avatarUrl: "/u/9" }],
    });

    render(<PersonalSlackImportModal open onOpenChange={() => undefined} />);

    const modal = await screen.findByRole("dialog", { name: "Import your Slack DMs" });

    await within(modal).findByRole("radiogroup", { name: "How far back" });

    expect(within(modal).getByText("No DMs active in the last 3 months")).toBeTruthy();
    expect(
      within(modal).getByText(
        "All conversations in the last scan are now outside the 6-month window. Refresh from Slack to check for newer activity.",
      ),
    ).toBeTruthy();
    expect(within(modal).getByRole("button", { name: "Refresh from Slack" })).toBeTruthy();
    expect(within(modal).queryByRole("button", { name: "Show last 6 months" })).toBeNull();
  });
});

describe("PersonalSlackImportModal's unconfirmed matches", () => {
  it("says whose messages will show a Slack name", async () => {
    const guessed = catalog();
    const [grace, alan] = guessed.conversations;

    const named = {
      ...grace!,
      peers: grace!.peers.map((peer) => ({ ...peer, matchSource: "name", verified: false })),
    };

    const modal = await openModal({ ...guessed, conversations: [named, alan!] });

    pickWindow(modal, "6 months");

    expect(within(modal).getAllByText(/can't confirm the match for/)).toHaveLength(1);
    expect(within(modal).getByText(/like "Grace Hopper \(Slack\)"/)).toBeTruthy();
  });
});
