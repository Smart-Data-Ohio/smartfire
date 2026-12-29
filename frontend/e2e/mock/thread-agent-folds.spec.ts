import type { Locator, Page } from "@playwright/test";
import { THREAD_IDS } from "../../mock/s2/seed.ts";
import {
  expect,
  expectNoHorizontalOverflow,
  matrix,
  openApp,
  PHONE_SMALL,
  ROOM_IDS,
  scrollByWheel,
  shot,
  syncWelcomed,
  test,
  USER_IDS,
} from "./support.ts";

const THREAD = `r/${ROOM_IDS.general}/t/${THREAD_IDS.generalActive}`;

type Reply = (userId: number, markdown: string) => Promise<number>;

/** Has people and agents reply in the thread through the mock's `/__mock/thread-post` control. */
async function replier(page: Page): Promise<Reply> {
  const state = await (await page.request.get("/__mock/state")).json();

  return async (userId, markdown) => {
    const posted = await page.request.post("/__mock/thread-post", {
      headers: { "X-CSRF-Token": state.csrfToken },
      data: { threadId: THREAD_IDS.generalActive, userId, markdown },
    });

    expect(posted.status()).toBe(201);

    return (await posted.json()).id;
  };
}

/** Four agent replies in a row, answering with the first one's id. */
async function agentRun(reply: Reply): Promise<number> {
  const first = await reply(USER_IDS.ember, "Agent reply one");

  await reply(USER_IDS.ember, "Agent reply two");
  await reply(USER_IDS.ember, "Agent reply three");
  await reply(USER_IDS.ember, "Agent reply four");

  return first;
}

function replies(page: Page): Locator {
  return page.locator("aside.right-pane").getByRole("log", { name: "Replies" });
}

/** A reply taller than the pane. */
const LONG_REPLY = Array.from(
  { length: 40 },
  (_, line) => `Finding ${line + 1} of the long reply.`,
).join("\n\n");

const showEarlier = (count: number) => `Show ${count} earlier agent replies`;

function replyRow(page: Page, id: number): Locator {
  return replies(page).locator(`[data-message-row][data-message-id="${id}"]`);
}

/** How far down the page `target` starts, once the list under it has stopped moving. */
async function settledTop(target: Locator): Promise<number> {
  let top = Number.NaN;

  await expect(async () => {
    const before = top;

    top = (await target.boundingBox())?.y ?? Number.NaN;
    expect(top).toBe(before);
  }).toPass({ intervals: [100] });

  return top;
}

async function expectStill(target: Locator, top: number): Promise<void> {
  expect(Math.abs((await settledTop(target)) - top)).toBeLessThan(2);
}

/** Opens the thread, at `search`'s reply if it names one, ready for live replies. */
async function openLive(page: Page, search = ""): Promise<void> {
  const welcomed = syncWelcomed(page);

  await openApp(page, `${THREAD}${search}`);
  await welcomed;
}

matrix("a run of agent replies folds down to its latest", async ({ page, theme }) => {
  const reply = await replier(page);

  await reply(USER_IDS.maya, "Can someone dig into this?");
  await agentRun(reply);
  await openApp(page, THREAD, theme);

  const log = replies(page);
  const show = log.getByRole("button", { name: "Show 3 earlier agent replies" });

  await expect(log.getByText("Agent reply four")).toBeInViewport();
  await expect(show).toHaveAttribute("aria-expanded", "false");
  await expect(log.getByText("Agent reply three")).toHaveCount(0);
  await shot(page, "thread-fold", theme);

  const before = await show.boundingBox();

  await show.click();

  const hide = log.getByRole("button", { name: "Hide 3 earlier agent replies" });

  await expect(hide).toBeFocused();
  await expect(log.getByText(/^Agent reply (one|two|three|four)$/)).toHaveText([
    "Agent reply one",
    "Agent reply two",
    "Agent reply three",
    "Agent reply four",
  ]);
  await shot(page, "thread-fold-open", theme);
  // The replies open under the line, which stays where the reader pressed it.
  expect(Math.abs(((await hide.boundingBox())?.y ?? 0) - (before?.y ?? 0))).toBeLessThan(2);

  await page.setViewportSize(PHONE_SMALL);
  await expectNoHorizontalOverflow(page, { allowScroll: ".work-links" });

  await hide.press("Enter");
  await expect(show).toBeFocused();
  await expect(log.getByText("Agent reply one")).toHaveCount(0);
});

test("a permalink into a fold opens it, and a live reply extends one", async ({ page }) => {
  const reply = await replier(page);
  const first = await agentRun(reply);
  const welcomed = syncWelcomed(page);

  await openApp(page, THREAD);
  await welcomed;

  const log = replies(page);

  await expect(log.getByRole("button", { name: "Show 3 earlier agent replies" })).toBeVisible();
  await reply(USER_IDS.ember, "Agent reply five");
  await expect(log.getByRole("button", { name: "Show 4 earlier agent replies" })).toBeVisible();
  await expect(log.getByText("Agent reply five")).toBeInViewport();
  await expect(log.getByText("Agent reply four")).toHaveCount(0);

  await openApp(page, `${THREAD}?m=${first}`);
  await expect(log.getByRole("button", { name: "Hide 4 earlier agent replies" })).toBeVisible();
  await expect(log.getByText("Agent reply one")).toBeInViewport();
  await expect(log.locator(`[data-message-id="${first}"]`)).toHaveAttribute("data-focused", "true");
});

test("a live reply leaves the one being read where it is", async ({ page }) => {
  const reply = await replier(page);

  await reply(USER_IDS.ember, "Agent reply one");
  await reply(USER_IDS.ember, "Agent reply two");
  await reply(USER_IDS.ember, "Agent reply three");
  const read = await reply(USER_IDS.ember, LONG_REPLY);

  await openLive(page);

  const log = replies(page);
  const row = replyRow(page, read);

  await expect(log.getByText("Finding 40 of")).toBeInViewport();
  await scrollByWheel(page, log, -400);
  const top = await settledTop(row);

  await reply(USER_IDS.ember, "Agent reply five");
  await expect(log.getByText("Agent reply five")).toBeAttached();
  await expectStill(row, top);
  await expect(log.getByRole("button", { name: showEarlier(3) })).toBeAttached();

  // Back at the end with nothing held, the next reply folds it away.
  await scrollByWheel(page, log, 4000);
  await expect(log.getByText("Agent reply five")).toBeInViewport();
  await expect(row).toBeAttached();
  await reply(USER_IDS.ember, "Agent reply six");
  await expect(log.getByRole("button", { name: showEarlier(5) })).toBeVisible();
  await expect(row).toHaveCount(0);
});

test("a run that grows long enough to fold waits for its reader", async ({ page }) => {
  const reply = await replier(page);

  await reply(USER_IDS.ember, "Agent reply one");
  await reply(USER_IDS.ember, "Agent reply two");
  const read = await reply(USER_IDS.ember, LONG_REPLY);

  await openLive(page);

  const log = replies(page);
  const row = replyRow(page, read);

  await expect(log.getByText("Finding 40 of")).toBeInViewport();
  await scrollByWheel(page, log, -400);
  const top = await settledTop(row);

  await reply(USER_IDS.ember, "Agent reply four");
  await expect(log.getByText("Agent reply four")).toBeAttached();
  await expectStill(row, top);
  await expect(log.locator(".agent-fold")).toHaveCount(0);
});

test("a live reply leaves an open picker and keyboard focus in the reply before it", async ({
  page,
}) => {
  const reply = await replier(page);

  await agentRun(reply);
  const latest = await reply(USER_IDS.ember, "Agent reply five");

  await openLive(page);

  const log = replies(page);
  const row = replyRow(page, latest);
  const search = page.getByRole("combobox", { name: "Search emoji" });

  await expect(row).toBeInViewport();
  await row.focus();
  await page.keyboard.press("r");
  await expect(search).toBeFocused();

  await reply(USER_IDS.ember, "Agent reply six");
  await expect(log.getByText("Agent reply six")).toBeAttached();
  await expect(search).toBeFocused();
  await expect(row).toBeAttached();

  await page.keyboard.press("Escape");
  await expect(row).toBeFocused();
  await reply(USER_IDS.ember, "Agent reply seven");
  await expect(log.getByText("Agent reply seven")).toBeAttached();
  await expect(row).toBeFocused();
  await expect(log.getByRole("button", { name: showEarlier(4) })).toBeAttached();
});

test("a live reply leaves a permalinked latest reply still, its fold closed", async ({ page }) => {
  const reply = await replier(page);

  await agentRun(reply);
  const latest = await reply(USER_IDS.ember, "Agent reply five");

  await openLive(page, `?m=${latest}`);

  const log = replies(page);
  const row = replyRow(page, latest);

  await expect(row).toBeInViewport();
  await expect(log).toHaveAttribute("data-placement-settled", "true");
  const top = await settledTop(row);

  await reply(USER_IDS.ember, "Agent reply six");
  await expect(log.getByText("Agent reply six")).toBeAttached();
  await expectStill(row, top);
  await expect(log.getByRole("button", { name: showEarlier(4) })).toBeAttached();
  await expect(log.getByText("Agent reply four")).toHaveCount(0);
});

test("folding a run up again goes back to following new replies", async ({ page }) => {
  const reply = await replier(page);

  await agentRun(reply);
  await openLive(page);

  const log = replies(page);

  await log.getByRole("button", { name: showEarlier(3) }).click();
  await expect(log.getByText("Agent reply one")).toBeInViewport();
  await log.getByRole("button", { name: "Hide 3 earlier agent replies" }).click();
  await expect(log.getByText("Agent reply one")).toHaveCount(0);

  await reply(USER_IDS.maya, LONG_REPLY);
  await expect(log.getByText("Finding 40 of")).toBeInViewport();
});

test("folding a run up over a long latest reply leaves the line in place", async ({ page }) => {
  const reply = await replier(page);

  await reply(USER_IDS.ember, "Agent reply one");
  await reply(USER_IDS.ember, "Agent reply two");
  await reply(USER_IDS.ember, "Agent reply three");
  const latest = await reply(USER_IDS.ember, LONG_REPLY);

  await openLive(page);

  const log = replies(page);
  const fold = log.locator(".agent-fold-toggle");

  await expect(log.getByText("Finding 40 of")).toBeInViewport();
  // Up to the long reply's start, the line above it well inside the pane.
  const start = await settledTop(replyRow(page, latest));

  await scrollByWheel(page, log, start - (await settledTop(log)) - 150);
  await fold.focus();
  await expect(fold).toBeInViewport();
  const top = await settledTop(fold);

  await fold.press("Enter");
  await expect(log.getByText("Agent reply three")).toBeAttached();
  await expectStill(fold, top);
  await fold.press("Enter");
  await expect(log.getByText("Agent reply three")).toHaveCount(0);
  await expectStill(fold, top);
});

test("the arrow keys stop at a fold, between the replies around it", async ({ page }) => {
  const reply = await replier(page);
  const asked = await reply(USER_IDS.maya, "Can someone dig into this?");

  await agentRun(reply);
  await openApp(page, THREAD);

  const fold = replies(page).getByRole("button", {
    name: `${showEarlier(3)} from Ember`,
    exact: true,
  });

  const latest = replies(page).getByRole("article").filter({ hasText: "Agent reply four" });

  await latest.focus();
  await page.keyboard.press("ArrowUp");
  await expect(fold).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(replyRow(page, asked)).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await expect(latest).toBeFocused();
});

test("a folded window shorter than the pane loads the replies before it", async ({ page }) => {
  const reply = await replier(page);

  await reply(USER_IDS.maya, "Kick off the backfill");

  for (let index = 1; index <= 60; index += 1) {
    await reply(USER_IDS.ember, `Backfill batch ${index}`);
  }

  await openApp(page, THREAD);

  const log = replies(page);

  await expect(log.getByRole("button", { name: "Show 59 earlier agent replies" })).toBeVisible();
  await expect(log.getByText("Kick off the backfill")).toBeVisible();
  await expect(log.getByText("Backfill batch 60")).toBeInViewport();
});

for (const [latest, markdown] of [
  ["a short latest reply", "Backfill done"],
  ["a latest reply just taller than the pane", LONG_REPLY.split("\n\n").slice(0, 16).join("\n\n")],
] as const) {
  test(`a long folded thread under ${latest} loads two pages by itself`, async ({ page }) => {
    const reply = await replier(page);

    await Promise.all(
      Array.from({ length: 200 }, (_, index) => reply(USER_IDS.ember, `Backfill batch ${index}`)),
    );

    await reply(USER_IDS.ember, markdown);

    const older: string[] = [];

    page.on("request", (request) => {
      if (request.url().includes("before=")) older.push(request.url());
    });

    await openApp(page, THREAD);

    const log = replies(page);

    await expect(log.getByRole("button", { name: /^Show \d+ earlier agent/ })).toBeAttached();
    await expect(log.getByRole("button", { name: showEarlier(119) })).toBeAttached();
    await expect(log.getByRole("button", { name: /^Show \d+ earlier replies$/ })).toBeAttached();
    // Nothing the reader did: a third page would have been asked for as the second landed.
    await page.waitForTimeout(500);
    expect(older).toHaveLength(2);

    // Clicking the button asks for one more page, not two.
    await log.getByRole("button", { name: /^Show \d+ earlier replies$/ }).click();
    await expect(log.getByRole("button", { name: showEarlier(159) })).toBeAttached();
    await page.waitForTimeout(400);
    expect(older).toHaveLength(3);
  });
}

test("a permalink above a long agent run does not chain newer pages", async ({ page }) => {
  const reply = await replier(page);
  const target = await reply(USER_IDS.maya, "Permalink anchor");

  for (let index = 1; index <= 10; index += 1) {
    await reply(USER_IDS.maya, `Context line ${index}`);
  }

  await Promise.all(
    Array.from({ length: 200 }, (_, index) => reply(USER_IDS.ember, `Trailing agent ${index}`)),
  );

  const newer: string[] = [];

  page.on("request", (request) => {
    if (request.url().includes("after=")) newer.push(request.url());
  });

  await openApp(page, `${THREAD}?m=${target}`);

  await expect(replyRow(page, target)).toBeInViewport();
  await page.waitForTimeout(600);
  expect(newer.length).toBeLessThanOrEqual(1);
});
