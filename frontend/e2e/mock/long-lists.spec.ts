import type { APIRequestContext, Locator, Page } from "@playwright/test";
import { MESSAGE_IDS } from "../../mock/s2/seed.ts";
import { S4_WORK_IDS } from "../../mock/s4/seed.ts";
import { DESKTOP, expect, openHeaderTool, PHONE, ROOM_IDS, SHOTS, shot, test } from "./support.ts";

/** More than a page of every list: threads and work (200), events (100), the picker's (50). */
const COUNT = 230;

const GENERAL = ROOM_IDS.general;

async function addRows(request: APIRequestContext): Promise<void> {
  const state = await (await request.get("/__mock/state")).json();

  const response = await request.post("/__mock/many-rows", {
    headers: { "X-CSRF-Token": state.csrfToken },
    data: { roomId: GENERAL, count: COUNT },
  });

  expect(response.ok()).toBe(true);
}

async function open(page: Page, path: string): Promise<void> {
  await page.emulateMedia({ colorScheme: "light", reducedMotion: "reduce" });
  await page.goto(`/app/${path}`);
  await page.getByRole("main").waitFor();
}

/** Scrolls `scroller` to its end until `row` is there, as a reader looking for it would. */
async function scrollTo(scroller: Locator, row: Locator): Promise<void> {
  await expect(async () => {
    await scroller.evaluate((element) => element.scrollTo({ top: element.scrollHeight }));
    await expect(row).toBeAttached({ timeout: 500 });
  }).toPass();
  await row.scrollIntoViewIfNeeded();
  await expect(row).toBeInViewport();
}

for (const [layout, viewport] of [
  ["desktop", DESKTOP],
  ["phone", PHONE],
] as const) {
  test.describe(`lists longer than a page, ${layout}`, () => {
    test.beforeEach(async ({ page, request }) => {
      await page.setViewportSize(viewport);
      await addRows(request);
    });

    test("the work list loads more as it's scrolled", async ({ page }) => {
      await open(page, "work");
      await expect(page.getByText("Numbered thread 1", { exact: true })).toBeVisible();

      const last = page.getByText(`Numbered thread ${COUNT}`, { exact: true });

      await expect(last).toHaveCount(0);
      await scrollTo(page.locator(".page-list-scroll"), last);

      if (SHOTS) await shot(page, "long-work", "light");
    });

    test("the Threads pane loads more on Active and Following", async ({ page }) => {
      await open(page, `r/${GENERAL}`);
      await openHeaderTool(page, "Threads");

      const pane = page.locator("aside.right-pane");
      const last = pane.getByText(`Numbered thread ${COUNT}`, { exact: true });

      await expect(pane.getByText("Numbered thread 1", { exact: true })).toBeVisible();
      await scrollTo(pane.locator(".pane-body"), last);
      await pane.getByRole("tab", { name: "Following" }).click();
      await expect(pane.getByText("Numbered thread 1", { exact: true })).toBeAttached();
      await scrollTo(pane.locator(".pane-body"), last);

      if (SHOTS) await shot(page, "long-threads", "light");
    });

    test("a room's events count them all and load more as they're scrolled", async ({ page }) => {
      await open(page, `r/${GENERAL}/events`);

      for (const [tab, direction] of [
        ["Upcoming", "upcoming"],
        ["Past", "past"],
      ] as const) {
        await page.getByRole("tab", { name: `${tab} ${COUNT + 1}` }).click();

        const last = page.getByText(`Numbered ${direction} event ${COUNT}`, { exact: true });

        await expect(last).toHaveCount(0);
        await scrollTo(page.locator(".ev-scroll"), last);
      }

      if (SHOTS) await shot(page, "long-events", "light");
    });

    test("the forward picker finds a thread past the first ones, by search or by showing more", async ({
      page,
    }) => {
      await open(page, `r/${GENERAL}/m/${MESSAGE_IDS.generalReactions}`);

      const row = page.locator(`[data-message-id="${MESSAGE_IDS.generalReactions}"]`);

      await row.locator(".message-body").first().click({ button: "right" });
      await page.getByRole("menuitem", { name: /Forward/ }).click();

      const dialog = page.getByRole("dialog", { name: "Forward message" });
      const next = dialog.getByText("Numbered thread 51", { exact: true });

      await expect(dialog.getByText("Numbered thread 1", { exact: true })).toBeAttached();
      await expect(next).toHaveCount(0);
      await dialog.getByRole("button", { name: "Show more threads in general" }).click();
      await expect(next).toBeAttached();

      if (SHOTS) {
        await next.scrollIntoViewIfNeeded();
        await shot(page, "long-forward", "light");
      }

      await dialog
        .getByRole("searchbox", { name: "Search conversations" })
        .fill(`numbered thread ${COUNT}`);
      await dialog.getByRole("checkbox", { name: `Numbered thread ${COUNT}` }).check();
      await dialog.getByRole("button", { name: "Forward", exact: true }).click();
      await expect(dialog.getByText("Forwarded")).toBeVisible();
    });

    test("the work-link picker offers later events on request", async ({ page }) => {
      await open(page, `t/${S4_WORK_IDS.agentOwned}/links`);
      await page.getByRole("tab", { name: "Event" }).click();

      const later = page.getByRole("option", { name: /Numbered event 101 / });
      const more = page.getByRole("button", { name: "Offer later events too" });

      await expect(page.getByRole("option", { name: /Numbered event 1 / })).toBeAttached();
      await expect(later).toHaveCount(0);

      if (SHOTS) await shot(page, "long-link-events", "light");

      await more.click();
      await expect(later).toBeAttached();
      await more.click();
      await expect(
        page.getByRole("option", { name: new RegExp(`Numbered event ${COUNT} `) }),
      ).toBeAttached();
      await expect(more).toHaveCount(0);
    });
  });
}
