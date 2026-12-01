import type { Locator, Page } from "@playwright/test";
import { expect, matrix, openApp, ROOM_IDS, shot, type Theme, test } from "./support.ts";

const sidebar = (page: Page) => page.getByRole("complementary", { name: "Conversations" });

/** A section of the sidebar by its key ("favorites", "category-1", "channels", …). */
const section = (page: Page, key: string) => page.locator(`[data-drop-section="${key}"]`);

/** A conversation's row link, by the name it shows. */
function row(scope: Page | Locator, name: string): Locator {
  const page = "page" in scope ? scope.page() : scope;

  return scope
    .locator(".sidebar-row")
    .filter({ has: page.locator(".sidebar-row-name", { hasText: new RegExp(`^${name}$`) }) });
}

/** The names listed in a section's own list, top to bottom. */
const names = (page: Page, key: string) =>
  section(page, key).locator('[data-list="main"] .sidebar-row-name').allTextContents();

/** A category's heading toggle. */
const heading = (page: Page, key: string) => section(page, key).locator(".sidebar-section-trigger");

/** Takes the shot once every finite animation (a menu's entrance, a hover fade) has played out. */
async function settledShot(page: Page, name: string, theme: Theme) {
  await page.waitForFunction(() =>
    document
      .getAnimations()
      .every(
        (animation) =>
          animation.playState !== "running" ||
          animation.effect?.getTiming().iterations === Number.POSITIVE_INFINITY,
      ),
  );
  await shot(page, name, theme);
}

/** Drags `from` to the middle of `to` with a real pointer, in steps (so the drag starts). */
async function drag(page: Page, from: Locator, to: Locator, { drop = true } = {}) {
  const start = await from.boundingBox();
  const end = await to.boundingBox();

  if (start === null || end === null) {
    throw new Error("Nothing to drag");
  }

  await page.mouse.move(start.x + 24, start.y + start.height / 2);
  await page.mouse.down();
  await page.mouse.move(start.x + 30, start.y + start.height / 2 + 6, { steps: 3 });
  await page.mouse.move(end.x + 40, end.y + end.height / 2, { steps: 8 });

  if (drop) {
    await page.mouse.up();
  }
}

matrix("sidebar organisation", async ({ page, theme, phone }) => {
  await openApp(page, phone ? "" : `r/${ROOM_IDS.general}`, theme);

  const list = sidebar(page);

  await expect(heading(page, "category-1")).toHaveText("Launch");
  await expect(heading(page, "category-2")).toHaveText("Team");
  expect(await names(page, "category-1")).toEqual(["design", "launch-planning"]);
  expect(await names(page, "category-2")).toEqual(["announcements"]);
  await settledShot(page, "categories", theme);

  // Rename, in place of the heading.
  await section(page, "category-2").hover();
  await list.getByRole("button", { name: "Team options" }).click();
  await page.getByRole("menuitem", { name: "Rename" }).click();

  const field = list.getByRole("textbox", { name: "Rename Team" });

  await expect(field).toBeFocused();
  await field.fill("People & ops");
  await settledShot(page, "rename", theme);
  await field.press("Enter");
  await expect(heading(page, "category-2")).toHaveText("People & ops");
  // The field goes; focus lands on the heading it stood in for.
  await expect(heading(page, "category-2")).toBeFocused();

  // A row's menu, with Move to open.
  await row(list, "quiet").click({ button: "right" });

  const menu = page.getByRole("menu", { name: "quiet options" });

  await expect(menu).toBeVisible();
  await menu.getByRole("menuitem", { name: "Move to" }).click();
  await expect(page.getByRole("menu", { name: "Move to" })).toBeVisible();
  await settledShot(page, "context-menu", theme);
  await page.getByRole("menuitemradio", { name: "Launch" }).click();
  await expect
    .poll(() => names(page, "category-1"))
    .toEqual(["design", "launch-planning", "quiet"]);
  // Focus follows the row to its new section rather than dropping to the page.
  await expect(row(section(page, "category-1"), "quiet")).toBeFocused();

  // A key-opened menu hands focus back to its row when it closes.
  await page.keyboard.press("Shift+F10");
  await expect(page.getByRole("menu", { name: "quiet options" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(row(section(page, "category-1"), "quiet")).toBeFocused();

  // Muted: dimmed, with the bell.
  await row(list, "design").click({ button: "right" });
  await page
    .getByRole("menu", { name: "design options" })
    .getByRole("menuitem", { name: "Notifications" })
    .click();
  await page
    .getByRole("menu", { name: "Notifications", exact: true })
    .getByRole("menuitem", { name: "Mute for" })
    .click();
  await page
    .getByRole("menu", { name: "Mute for", exact: true })
    .getByRole("menuitem", { name: "Until I turn it back on" })
    .click();
  await expect(row(list, "design")).toHaveAttribute("data-state", "muted");
  await page.mouse.move(0, 0);
  await settledShot(page, "muted", theme);

  // A drag in progress (shot before the drop), then dropped.
  if (!phone) {
    await drag(page, row(list, "general"), section(page, "category-2"), { drop: false });
    await expect(section(page, "category-2")).toHaveAttribute("data-drop-active", "true");
    await settledShot(page, "drag", theme);
    await page.mouse.up();
    await expect.poll(() => names(page, "category-2")).toEqual(["announcements", "general"]);
  } else {
    await drag(page, row(list, "random"), section(page, "category-2"), { drop: false });
    await settledShot(page, "drag", theme);
    await page.keyboard.press("Escape");
    await page.mouse.up();
    expect(await names(page, "category-2")).toEqual(["announcements"]);
  }
});

test("categories are created, folded, reordered and deleted, and it all survives a reload", async ({
  page,
}) => {
  await openApp(page, `r/${ROOM_IDS.general}`);

  const list = sidebar(page);

  // New category from the Channels heading; Escape hands focus back to the button.
  const newCategory = list.getByRole("button", { name: "New category" });
  const field = list.getByRole("textbox", { name: "New category name" });

  await section(page, "channels").hover();
  await newCategory.click();
  await field.press("Escape");
  await expect(field).toHaveCount(0);
  await expect(newCategory).toBeFocused();

  await newCategory.click();
  await field.press("Enter");
  await expect(list.getByText("Give the category a name")).toBeVisible();
  await field.fill("Ops");
  await field.press("Enter");
  await expect(heading(page, "category-3")).toHaveText("Ops");
  await expect(section(page, "category-3")).toContainText("Drag conversations here");
  // Focus follows the new category from its draft to the one the server made.
  await expect(heading(page, "category-3")).toBeFocused();

  // Folding is remembered by the server.
  await heading(page, "category-1").click();
  await expect(section(page, "category-1")).toHaveAttribute("data-open", "false");

  // Drag Ops above Launch by its heading.
  await drag(page, heading(page, "category-3"), heading(page, "category-1"));
  await expect
    .poll(() =>
      list
        .locator('[data-drop-section^="category-"]')
        .evaluateAll((all) => all.map((el) => el.getAttribute("data-drop-section"))),
    )
    .toEqual(["category-3", "category-1", "category-2"]);

  await page.reload();
  await expect(heading(page, "category-3")).toHaveText("Ops");
  await expect(section(page, "category-1")).toHaveAttribute("data-open", "false");
  expect(
    await list
      .locator('[data-drop-section^="category-"]')
      .evaluateAll((all) => all.map((element) => element.getAttribute("data-drop-section"))),
  ).toEqual(["category-3", "category-1", "category-2"]);

  // Move up from the menu: the moved category's heading keeps focus.
  await section(page, "category-2").hover();
  await list.getByRole("button", { name: "Team options" }).click();
  await page.getByRole("menuitem", { name: "Move up" }).click();
  await expect
    .poll(() =>
      list
        .locator('[data-drop-section^="category-"]')
        .evaluateAll((all) => all.map((element) => element.getAttribute("data-drop-section"))),
    )
    .toEqual(["category-3", "category-2", "category-1"]);
  await expect(heading(page, "category-2")).toBeFocused();

  await section(page, "category-3").hover();
  await list.getByRole("button", { name: "Ops options" }).click();
  await page.getByRole("menuitem", { name: "Move down" }).click();
  await expect
    .poll(() =>
      list
        .locator('[data-drop-section^="category-"]')
        .evaluateAll((all) => all.map((element) => element.getAttribute("data-drop-section"))),
    )
    .toEqual(["category-2", "category-3", "category-1"]);
  await expect(heading(page, "category-3")).toBeFocused();

  // Delete asks first; its channels go back to Channels.
  await section(page, "category-1").hover();
  await list.getByRole("button", { name: "Launch options" }).click();
  await page.getByRole("menuitem", { name: "Delete category" }).click();

  const confirm = page.getByRole("alertdialog", { name: "Delete Launch?" });

  await expect(confirm).toContainText("Its 2 channels go back to Channels");
  await confirm.getByRole("button", { name: "Delete category" }).click();
  await expect(section(page, "category-1")).toHaveCount(0);
  await expect(heading(page, "channels")).toBeFocused();
  expect(await names(page, "channels")).toEqual(
    expect.arrayContaining(["design", "launch-planning"]),
  );
});

test("favourites: star from the menu, reorder by drag, drop a channel back", async ({ page }) => {
  await openApp(page, `r/${ROOM_IDS.general}`);

  const list = sidebar(page);

  expect(await names(page, "favorites")).toEqual(["engineering", "Maya Okafor"]);

  await row(list, "random").click({ button: "right" });
  await page.getByRole("menuitem", { name: "Add to Favourites" }).click();
  await expect
    .poll(() => names(page, "favorites"))
    .toEqual(["engineering", "Maya Okafor", "random"]);

  // To the top: drop on the first favourite's upper half.
  const first = row(section(page, "favorites"), "engineering");
  const box = await first.boundingBox();
  const start = await row(section(page, "favorites"), "random").boundingBox();

  if (box === null || start === null) {
    throw new Error("No favourites");
  }

  await page.mouse.move(start.x + 24, start.y + start.height / 2);
  await page.mouse.down();
  await page.mouse.move(start.x + 24, start.y + 4, { steps: 3 });
  await page.mouse.move(box.x + 40, box.y + 3, { steps: 8 });
  await expect(section(page, "favorites").locator('[data-drop-edge="before"]')).toHaveCount(1);
  await page.mouse.up();
  await expect
    .poll(() => names(page, "favorites"))
    .toEqual(["random", "engineering", "Maya Okafor"]);

  // A favourite channel dropped on Channels leaves the favourites.
  await drag(page, row(section(page, "favorites"), "engineering"), section(page, "channels"));
  await expect.poll(() => names(page, "favorites")).toEqual(["random", "Maya Okafor"]);
  expect(await names(page, "channels")).toContain("engineering");

  // A direct message can go into a personal category, while Channels still refuses it.
  await drag(page, row(section(page, "favorites"), "Maya Okafor"), section(page, "channels"), {
    drop: false,
  });
  await expect(section(page, "channels")).toHaveAttribute("data-drop-disabled");
  await expect(section(page, "category-2")).not.toHaveAttribute("data-drop-disabled");
  await page.keyboard.press("Escape");
  await page.mouse.up();
  expect(await names(page, "favorites")).toEqual(["random", "Maya Okafor"]);

  // Without a drag (touch has none): Move up from the row's menu.
  await row(section(page, "favorites"), "Maya Okafor").click({ button: "right" });

  const menu = page.getByRole("menu", { name: "Maya Okafor options" });

  await expect(menu.getByRole("menuitem", { name: "Move down" })).toHaveAttribute(
    "aria-disabled",
    "true",
  );
  await menu.getByRole("menuitem", { name: "Move up" }).click();
  await expect.poll(() => names(page, "favorites")).toEqual(["Maya Okafor", "random"]);

  // A drag's click doesn't navigate.
  await expect(page).toHaveURL(new RegExp(`/r/${ROOM_IDS.general}$`));
});

test("the drag's floating copy only fades in when motion is reduced", async ({ page }) => {
  await openApp(page, `r/${ROOM_IDS.general}`);
  await page.evaluate(() => {
    document.documentElement.dataset.motion = "reduce";
  });

  const list = sidebar(page);

  await drag(page, row(list, "random"), section(page, "category-2"), { drop: false });

  const ghost = page.locator(".sidebar-drag-ghost");

  await expect(ghost).toHaveCSS("rotate", "none");
  await expect(ghost).toHaveCSS("animation-name", "sidebar-ghost-fade");
  await page.keyboard.press("Escape");
  await page.mouse.up();
});

test("a keyboard drag: Space picks up, arrows move, Enter drops", async ({ page }) => {
  // A member's: an administrator's also stops between the rooms of the shared layout, for
  // everyone (sidebar-shared.spec.ts).
  const state = await (await page.request.get("/__mock/state")).json();

  await page.request.post("/__mock/viewer-role", {
    headers: { "X-CSRF-Token": state.csrfToken },
    data: { role: "member" },
  });
  await openApp(page, `r/${ROOM_IDS.general}`);

  const list = sidebar(page);
  const quiet = row(list, "quiet");

  await quiet.focus();
  await page.keyboard.press("Space");
  await expect(page.locator('[aria-live="assertive"]')).toContainText("Picked up quiet");

  // Up from Channels: Team, Launch, then the favourites' gaps.
  await page.keyboard.press("ArrowUp");
  await expect(page.locator('[aria-live="assertive"]')).toHaveText("Team");
  await expect(section(page, "category-2")).toHaveAttribute("data-drop-active", "true");
  await page.keyboard.press("Enter");

  await expect.poll(() => names(page, "category-2")).toEqual(["announcements", "quiet"]);
  await expect(row(section(page, "category-2"), "quiet")).toBeFocused();

  // Escape puts it back.
  await page.keyboard.press("Space");
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("Escape");
  await expect(page.locator('[aria-live="assertive"]')).toContainText("Cancelled");
  expect(await names(page, "category-2")).toEqual(["announcements", "quiet"]);
});

test("notifications from the room header: mute dims the row, hide takes it out with an Undo", async ({
  page,
}) => {
  await openApp(page, `r/${ROOM_IDS.quiet}`);

  const list = sidebar(page);
  const bell = page.getByRole("button", { name: /^Notifications: / });

  await expect(bell).toHaveAccessibleName("Notifications: Mentions");
  await bell.click();
  await page.getByRole("menuitemradio", { name: /Muted/ }).click();
  await expect(bell).toHaveAccessibleName("Notifications: Muted");
  await expect(page.getByRole("menu", { name: "Notifications", includeHidden: true })).toHaveCount(
    0,
  );

  await bell.click();
  await page.getByRole("menuitemradio", { name: /Hidden/ }).click();
  await expect(row(list, "quiet")).toHaveCount(0);
  await page.getByRole("button", { name: "Undo" }).click();
  await expect(row(list, "quiet")).toHaveCount(1);
  await expect(bell).toHaveAccessibleName("Notifications: Muted");
});

matrix("boards get their own section after Channels", async ({ page, theme, phone }) => {
  await openApp(page, phone ? "" : `r/${ROOM_IDS.general}`, theme);

  const list = sidebar(page);

  await expect(heading(page, "boards")).toHaveText("Boards");
  await expect.poll(() => names(page, "boards")).toEqual(["Product roadmap", "Roadmap"]);
  expect(await names(page, "channels")).not.toContain("Roadmap");

  const keys = await list
    .locator("[data-drop-section]")
    .evaluateAll((all) => all.map((element) => element.getAttribute("data-drop-section")));

  expect(keys.slice(keys.indexOf("channels"))).toEqual(["channels", "boards", "voice", "direct"]);
  await section(page, "boards").scrollIntoViewIfNeeded();
  await settledShot(page, "boards-section", theme);

  // Folding is remembered across a reload, like Channels.
  await heading(page, "boards").click();
  await expect(section(page, "boards")).toHaveAttribute("data-open", "false");
  // Folded, it still shows its unread board and says so on its heading.
  await expect(section(page, "boards")).toHaveAttribute("data-unread", "true");
  await settledShot(page, "boards-folded", theme);
  await page.reload();
  await expect(section(page, "boards")).toHaveAttribute("data-open", "false");
  await heading(page, "boards").click();
  await expect(section(page, "boards")).toHaveAttribute("data-open", "true");

  // Its "+" opens the create dialog on a board.
  await section(page, "boards").hover();
  await section(page, "boards").getByRole("button", { name: "Create a board" }).click();
  await expect(page.getByRole("dialog")).toHaveAccessibleName("Create a board");
});

test("direct messages can be grouped into personal categories, dragged back, and kept out of shared categories", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1280, height: 1200 });

  const state = await (await page.request.get("/__mock/state")).json();

  await page.request.post("/__mock/workspace-layout", {
    headers: { "X-CSRF-Token": state.csrfToken },
    data: {
      categories: ["Product"],
      rooms: [{ roomId: ROOM_IDS.general, category: 0 }],
    },
  });

  await openApp(page, `r/${ROOM_IDS.general}`);

  const list = sidebar(page);

  // Right-click a 1:1 DM → Move to → New category… creates a personal category with that DM inside.
  await row(section(page, "direct"), "Ember").click({ button: "right" });
  await page
    .getByRole("menu", { name: "Ember options" })
    .getByRole("menuitem", { name: "Move to" })
    .click();

  const moveTo = page.getByRole("menu", { name: "Move to" });

  await expect(moveTo.getByRole("menuitemradio", { name: "Direct messages" })).toHaveAttribute(
    "aria-checked",
    "true",
  );
  await moveTo.getByRole("menuitem", { name: "New category…" }).click();

  const field = list.getByRole("textbox", { name: "New category for Ember" });

  await expect(field).toBeFocused();
  await field.fill("Admin");
  await field.press("Enter");
  await expect(heading(page, "category-3")).toHaveText("Admin");
  await expect.poll(() => names(page, "category-3")).toEqual(["Ember"]);

  // Drag a group DM into Admin: both DMs stay sorted by name and keep their avatars and close button.
  const groupDmName = "Jonah Lindqvist, Priya Raman";
  const groupRow = row(section(page, "direct"), groupDmName);

  await groupRow.scrollIntoViewIfNeeded();
  await drag(page, groupRow, section(page, "category-3"));
  await expect.poll(() => names(page, "category-3")).toEqual(["Ember", groupDmName]);
  await expect(section(page, "category-3").locator(".group-avatars")).toHaveCount(1);
  await expect(section(page, "category-3").locator('[data-closable="true"]')).toHaveCount(2);

  // A DM still cannot be dropped into a shared workspace category.
  await drag(page, row(section(page, "category-3"), "Ember"), section(page, "shared-1"), {
    drop: false,
  });
  await expect(section(page, "shared-1")).toHaveAttribute("data-drop-disabled");
  await page.keyboard.press("Escape");
  await page.mouse.up();

  // Survives a reload.
  await page.reload();
  await expect(heading(page, "category-3")).toHaveText("Admin");
  expect(await names(page, "category-3")).toEqual(["Ember", groupDmName]);

  // Dragging a DM back onto Direct messages removes it from the personal category.
  await section(page, "direct").scrollIntoViewIfNeeded();
  await drag(page, row(section(page, "category-3"), "Ember"), section(page, "direct"));
  await expect.poll(() => names(page, "category-3")).toEqual([groupDmName]);
  expect(await names(page, "direct")).toContain("Ember");

  // Deleting a personal category holding a DM names Direct messages and returns the DM there.
  await section(page, "category-3").scrollIntoViewIfNeeded();
  await section(page, "category-3").hover();
  await list.getByRole("button", { name: "Admin options" }).click();
  await page.getByRole("menuitem", { name: "Delete category" }).click();

  const confirm = page.getByRole("alertdialog", { name: "Delete Admin?" });

  await expect(confirm).toContainText("Its conversation goes back to Direct messages");
  await confirm.getByRole("button", { name: "Delete category" }).click();
  await expect(section(page, "category-3")).toHaveCount(0);
  expect(await names(page, "direct")).toContain(groupDmName);
});
