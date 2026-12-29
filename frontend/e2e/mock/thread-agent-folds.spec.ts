import type { Locator, Page } from "@playwright/test";
import { THREAD_IDS } from "../../mock/s2/seed.ts";
import {
  expect,
  expectNoHorizontalOverflow,
  matrix,
  openApp,
  PHONE_SMALL,
  ROOM_IDS,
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
