import type { APIRequestContext, Locator, Page } from "@playwright/test";
import { expect, matrix, openApp, PHONE_SMALL, shot, syncWelcomed, test } from "./support.ts";

/** Calls one of the mock's controls with `data`. */
async function control(
  request: APIRequestContext,
  action: string,
  data: Record<string, number | string | string[]> = {},
) {
  const state = await (await request.get("/__mock/state")).json();

  const response = await request.post(`/__mock/${action}`, {
    headers: { "X-CSRF-Token": state.csrfToken },
    data,
  });

  expect(response.ok()).toBe(true);
}

const LIMIT = "Which rate limit should the import API use?";

const UPGRADES = "Which upgrades go out this week?";

const PAGER = "Who takes the pager on Friday?";

function card(page: Page, title: string): Locator {
  return page.getByRole("article", { name: title });
}

/** Tasks in the sidebar; its badge says how much waits. */
function sidebarLink(page: Page): Locator {
  return page.getByRole("link", { name: /^Tasks/ });
}

async function waiting(page: Page): Promise<number> {
  const [label] = await sidebarLink(page).locator(".badge > .visually-hidden").allTextContents();

  return Number.parseInt(label ?? "0", 10);
}

/** The items' titles, top to bottom. */
function titles(page: Page): Promise<string[]> {
  return page
    .locator(".task-title")
    .evaluateAll((all) =>
      all.map((title) => (title.lastChild?.textContent ?? "").trim()).filter((text) => text !== ""),
    );
}

async function openTasks(page: Page, path = "tasks", theme: "light" | "dark" = "light") {
  await control(page.request, "pause");
  await openApp(page, path, theme);
  await expect(page.getByRole("heading", { level: 1, name: "Tasks" })).toBeVisible();
}

/** Denies every request waiting, so the questions start the list. */
async function clearApprovals(page: Page) {
  for (const id of [100, 99, 93, 201, 301]) {
    await control(page.request, "approval-settle", { id, status: "denied" });
  }

  await expect(page.locator(".approval-card")).toHaveCount(0);
}

matrix("the requests to decide, then the questions", async ({ page, theme }) => {
  await openTasks(page, "tasks", theme);

  const deploy = page.locator(".approval-card").filter({ hasText: "deploy production" });

  await expect(deploy.getByRole("button", { name: "Approve" })).toBeVisible();
  await expect(deploy.getByText("Ember")).toBeVisible();
  await shot(page, "tasks-approvals", theme);

  await clearApprovals(page);

  const limit = card(page, LIMIT);

  await expect(limit.getByText("Jonah's limiter allows any of these:")).toBeVisible();
  await expect(limit.locator("blockquote")).toContainText("Token bucket rate limiter");
  await expect(limit.getByRole("link", { name: "https://example.com/import-load" })).toBeVisible();
  await expect(limit.getByRole("radio")).toHaveCount(3);
  await page.mouse.move(0, 0);
  await shot(page, "tasks-open", theme);

  await page.getByRole("tab", { name: "Archived" }).click();
  await expect(page).toHaveURL(/tab=archived/);
  await expect(card(page, "Publish the release notes today?")).toContainText("Tomorrow");
  await expect(card(page, "Move the retro to Thursday?")).toContainText("Dismissed");
  await shot(page, "tasks-archived", theme);
});

test("deciding a request takes it off the list and the badge", async ({ page }) => {
  await openTasks(page);

  const deploy = page.locator(".approval-card").filter({ hasText: "deploy production" });

  await expect(deploy).toHaveCount(1);

  await expect.poll(() => waiting(page)).toBeGreaterThan(0);

  const before = await waiting(page);

  await deploy.getByRole("button", { name: "Approve" }).click();
  await expect(deploy).toHaveCount(0);
  await expect.poll(() => waiting(page)).toBeLessThan(before);
});

test("answering posts to the thread, archives the item and can be restored", async ({ page }) => {
  await openTasks(page);
  await clearApprovals(page);

  const limit = card(page, LIMIT);
  const answer = limit.getByRole("button", { name: "Answer" });

  await expect(answer).toBeDisabled();
  await limit.getByRole("radio", { name: "300 a minute" }).click();
  await expect(answer).toBeEnabled();
  // Chosen again, a radio lets go.
  await limit.getByRole("radio", { name: "300 a minute" }).click();
  await expect(answer).toBeDisabled();
  await limit.getByRole("radio", { name: "300 a minute" }).click();
  await limit.getByRole("textbox").fill("Raise it after the load test.");
  await limit.getByRole("textbox").press("ControlOrMeta+Enter");
  await expect(limit).toHaveCount(0);

  await page.getByRole("tab", { name: "Archived" }).click();
  await expect(limit).toContainText("Answered");
  await expect(limit).toContainText("300 a minute");
  await expect(limit).toContainText("Raise it after the load test.");

  await limit.getByRole("button", { name: "Restore" }).click();
  await expect(limit).toHaveCount(0);
  await page.getByRole("tab", { name: "Open" }).click();
  await expect(limit.getByRole("button", { name: "Answer" })).toBeVisible();

  await page.getByRole("tab", { name: "Archived" }).click();
  await expect(card(page, "Publish the release notes today?")).toBeVisible();
  await expect(limit).toHaveCount(0);
});

test("a posted answer links to its message", async ({ page }) => {
  await openTasks(page);
  await clearApprovals(page);

  const upgrades = card(page, UPGRADES);

  await upgrades.getByRole("checkbox", { name: "Vite" }).check();
  await upgrades.getByRole("checkbox", { name: "Playwright" }).check();
  await upgrades.getByRole("button", { name: "Answer" }).click();
  await expect(upgrades).toHaveCount(0);

  await page.getByRole("tab", { name: "Archived" }).click();
  await upgrades.getByRole("link", { name: "View answer" }).click();
  await expect(page).toHaveURL(/\/app\/r\/10/);
  await expect(page.getByRole("listitem").filter({ hasText: "Playwright" }).last()).toBeVisible();
});

test("a lost conversation can't be answered, only closed", async ({ page }) => {
  await openTasks(page);
  await clearApprovals(page);

  const pager = card(page, PAGER);

  await pager.scrollIntoViewIfNeeded();
  await expect(pager).toContainText("Conversation unavailable");
  await expect(pager).toContainText("Message unavailable");
  await expect(pager.getByRole("textbox")).toBeDisabled();
  await expect(pager.getByRole("button", { name: "Answer" })).toBeDisabled();
  await pager.getByRole("button", { name: "Done" }).click();
  await expect(pager).toHaveCount(0);
});

test("the order can be changed, and sorts are kept in the URL", async ({ page }) => {
  await openTasks(page);
  await clearApprovals(page);
  await expect.poll(() => titles(page)).toEqual([LIMIT, UPGRADES, PAGER]);

  await expect(card(page, LIMIT).getByRole("button", { name: "Move up" })).toBeDisabled();
  await card(page, UPGRADES).getByRole("button", { name: "Move up" }).click();
  await expect.poll(() => titles(page)).toEqual([UPGRADES, LIMIT, PAGER]);
  // At the top the button that moved it is off, so focus is on the other.
  await expect(card(page, UPGRADES).getByRole("button", { name: "Move down" })).toBeFocused();

  await page.reload();
  await expect.poll(() => titles(page)).toEqual([UPGRADES, LIMIT, PAGER]);

  await page.getByRole("button", { name: /^Sort/ }).click();
  await page.getByRole("menuitemradio", { name: "Latest" }).click();
  await expect(page).toHaveURL(/sort=latest/);
  await expect.poll(() => titles(page)).toEqual([LIMIT, UPGRADES, PAGER]);
  await expect(page.getByRole("button", { name: "Move up" })).toHaveCount(0);

  await page.getByRole("button", { name: "Descending" }).click();
  await expect.poll(() => titles(page)).toEqual([PAGER, UPGRADES, LIMIT]);
});

test("a new question raises the badge, and seeing it lowers it", async ({ page }) => {
  await openApp(page, "saved");
  await syncWelcomed(page);

  await expect.poll(() => waiting(page)).toBeGreaterThan(0);

  const before = await waiting(page);

  await control(page.request, "task", { title: "Ship the beta?", options: ["Yes", "No"] });
  await expect.poll(() => waiting(page)).toBe(before + 1);

  await sidebarLink(page).click();
  await clearApprovals(page);
  // The two on screen are seen; the newest is last in the viewer's own order, below them.
  await expect.poll(() => waiting(page)).toBe(1);
  await page.locator(".page-list-scroll").evaluate((list) => list.scrollTo(0, list.scrollHeight));
  await card(page, "Ship the beta?").scrollIntoViewIfNeeded();
  await expect.poll(() => waiting(page)).toBe(0);
});

test("on a phone the page is a screen of its own", async ({ page }) => {
  await page.setViewportSize(PHONE_SMALL);
  await openTasks(page);
  await clearApprovals(page);
  await expect(card(page, LIMIT)).toBeVisible();
  await expect(page.getByRole("button", { name: "Answer" }).first()).toBeVisible();

  const overflow = await page.evaluate(
    () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
  );

  expect(overflow).toBe(0);
  await shot(page, "tasks-narrow", "light");
});
