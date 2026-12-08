import type { Locator, Page } from "@playwright/test";
import { expect, matrix, ROOM_IDS, shot, test, USER_IDS } from "./support.ts";

/** A scan's catalog is read every 1.2s and an import's status every 1.5s; mock ones settle in two or three reads. */
const SETTLED = { timeout: 20_000 };

/** Opens a page under `/app` with motion reduced. */
async function open(page: Page, path: string, theme: "light" | "dark" = "light") {
  await page.emulateMedia({ colorScheme: theme, reducedMotion: "reduce" });
  await page.goto(`/app/${path}`);
  await page.locator(".settings-page h1").waitFor();
}

/** Lets entrance animations finish so a shot is settled. */
async function settle(page: Page): Promise<void> {
  await page.mouse.move(0, 0);
  await page.evaluate(() =>
    Promise.all(
      document
        .getAnimations()
        .filter((animation) => animation.effect?.getComputedTiming().iterations !== Infinity)
        .map((animation) => animation.finished.catch(() => animation)),
    ),
  );
}

/** Answers the confirmation dialog titled `name`. */
async function confirm(page: Page, name: string) {
  await page.getByRole("alertdialog", { name }).getByRole("button", { name }).click();
}

/** The mock serves no avatar images, so the sidebar's avatar reads 404 on every page. */
const MOCK_AVATAR = /\/users\/\d+\/avatar$/;

/** Collects the page's uncaught errors and console errors (bar the mock's missing avatars). */
function consoleErrors(page: Page): string[] {
  const errors: string[] = [];

  page.on("pageerror", (error) => errors.push(error.message));
  page.on("console", (message) => {
    if (message.type() === "error" && !MOCK_AVATAR.test(message.location().url)) {
      errors.push(`${message.text()} (${message.location().url})`);
    }
  });

  return errors;
}

const channelModal = (page: Page) => page.getByRole("dialog", { name: "Import Slack channels" });

const dmModal = (page: Page) => page.getByRole("dialog", { name: "Import your Slack DMs" });

/** The import step's headline, once the run it shows has settled there. */
async function expectRunStatus(modal: Locator, headline: string) {
  await expect(modal.getByRole("region", { name: "Import status" })).toContainText(
    headline,
    SETTLED,
  );
}

/** Opens the admin modal and scans every channel type, ending on step 3. */
async function scanChannels(page: Page, theme: "light" | "dark" = "light") {
  await open(page, "admin/slack", theme);
  await page.getByRole("button", { name: "Import channels" }).click();

  const modal = channelModal(page);

  await expect(
    modal.getByRole("switch", { name: /^Include private channels I'm in/ }),
  ).toBeChecked();
  await modal.getByRole("button", { name: "Scan channels" }).click();
  await expect(modal.getByRole("list", { name: "Channels" })).toBeVisible(SETTLED);

  return modal;
}

/** Waits for the personal modal's scan to land on the list of conversations. */
async function scannedDms(page: Page) {
  const modal = dmModal(page);

  await expect(modal.getByRole("list", { name: "Conversations" })).toBeVisible(SETTLED);

  return modal;
}

/**
 * The relative luminance of `element`'s text colour and of the first opaque background behind it,
 * as the page paints them (read back through a canvas, so any CSS colour syntax works).
 */
function luminances(
  element: Locator,
): Promise<{ readonly text: number; readonly background: number }> {
  return element.evaluate((target) => {
    const canvas = document.createElement("canvas");
    const paint = canvas.getContext("2d", { willReadFrequently: true });

    if (paint === null) throw new Error("No 2D canvas");

    const rgba = (color: string) => {
      paint.clearRect(0, 0, 1, 1);
      paint.fillStyle = color;
      paint.fillRect(0, 0, 1, 1);

      return [...paint.getImageData(0, 0, 1, 1).data];
    };

    const luminance = ([r = 0, g = 0, b = 0]: readonly number[]) => {
      const linear = (channel: number) => {
        const value = channel / 255;

        return value <= 0.039_28 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
      };

      return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);
    };

    let behind: Element | null = target;
    let background = [255, 255, 255, 255];

    while (behind !== null) {
      const color = rgba(getComputedStyle(behind).backgroundColor);

      if ((color[3] ?? 0) === 255) {
        background = color;

        break;
      }

      behind = behind.parentElement;
    }

    return {
      text: luminance(rgba(getComputedStyle(target).color)),
      background: luminance(background),
    };
  });
}

/** WCAG contrast of `element`'s text against what is behind it. */
async function contrast(element: Locator): Promise<number> {
  const { text, background } = await luminances(element);

  return (Math.max(text, background) + 0.05) / (Math.min(text, background) + 0.05);
}

/** Points #leadership (private) at the open #general room. */
async function mergeLeadershipIntoGeneral(modal: Locator) {
  await modal
    .getByRole("radiogroup", { name: "Target for #leadership" })
    .getByRole("radio", { name: "Merge" })
    .check();
  await modal
    .getByRole("combobox", { name: "Room to merge #leadership into" })
    .selectOption(`${ROOM_IDS.general}`);
}

const EXPOSED = "Merging a private channel into an Open room makes its messages visible";

matrix("the Slack import pages and modals", async ({ page, theme }) => {
  const errors = consoleErrors(page);

  await open(page, "admin/slack", theme);
  await expect(page.getByRole("heading", { level: 1, name: "Slack import" })).toBeVisible();
  await expect(page.getByRole("list", { name: "Recent imports" })).toContainText("Import #2");
  await settle(page);
  await shot(page, "admin-slack", theme);

  const channels = await scanChannels(page, theme);

  await settle(page);
  await expect(channels.getByRole("checkbox", { name: "#general" })).toBeChecked();
  await shot(page, "admin-slack-modal", theme);

  await open(page, "settings/slack", theme);
  await expect(page.getByRole("heading", { level: 1, name: "Import from Slack" })).toBeVisible();
  await settle(page);
  await shot(page, "settings-slack", theme);

  await page.getByRole("button", { name: "Import DMs from Slack" }).click();
  await scannedDms(page);
  await settle(page);
  await shot(page, "settings-slack-modal", theme);

  expect(errors).toEqual([]);
});

test("the workspace nav and the integrations card open the Slack pages", async ({ page }) => {
  await page.goto("/app/admin");
  await page
    .getByRole("navigation", { name: "Workspace sections" })
    .getByRole("link", { name: "Slack import" })
    .click();
  await expect(page).toHaveURL(/\/app\/admin\/slack$/);
  await expect(page.getByRole("heading", { level: 1, name: "Slack import" })).toBeVisible();

  await open(page, "settings/integrations");
  await page.getByRole("link", { name: "Import from Slack" }).click();
  await expect(page).toHaveURL(/\/app\/settings\/slack$/);
});

test("the retired plan page sends the administrator to the Slack page", async ({ page }) => {
  await page.goto("/app/admin/slack/runs/1/plan");

  await expect(page).toHaveURL(/\/app\/admin\/slack$/);
  await expect(page.getByRole("heading", { level: 1, name: "Slack import" })).toBeVisible();
});

test("an administrator imports channels from the modal, then undoes it", async ({ page }) => {
  const modal = await scanChannels(page);

  // An exact-name public channel merges into its room; a private one makes a new room.
  await expect(modal.getByRole("checkbox", { name: "#general" })).toBeChecked();
  await expect(
    modal
      .getByRole("radiogroup", { name: "Target for #general" })
      .getByRole("radio", { name: "Merge" }),
  ).toBeChecked();
  await expect(modal.getByRole("combobox", { name: "Room to merge #general into" })).toHaveValue(
    `${ROOM_IDS.general}`,
  );
  await expect(modal.getByRole("checkbox", { name: "#leadership" })).toBeChecked();
  await expect(modal.getByRole("textbox", { name: "New room name for #leadership" })).toHaveValue(
    "leadership",
  );

  // The channel an earlier import brought in stays hidden until asked for.
  const imported = modal.getByRole("checkbox", { name: "Show 1 already imported" });

  await expect(modal.getByRole("checkbox", { name: "#announcements" })).toHaveCount(0);
  await imported.check();
  await expect(modal.getByRole("checkbox", { name: "#announcements" })).not.toBeChecked();
  await expect(modal.getByText("Imported into #announcements")).toBeVisible();
  await imported.uncheck();
  await expect(modal.getByRole("checkbox", { name: "#announcements" })).toHaveCount(0);

  await modal
    .getByRole("textbox", { name: "New room name for #design-crit" })
    .fill("design-review");
  await expect(modal.getByText("3 channels selected (2 new, 1 merged)")).toBeVisible();
  await modal.getByRole("button", { name: "Start import" }).click();

  await expect(page.getByText("Importing 3 channels.")).toBeVisible();
  await expectRunStatus(modal, "Import complete");

  const rooms = modal.getByRole("region", { name: "Imported rooms" });

  await expect(rooms.getByRole("link")).toHaveCount(3);
  await expect(rooms.getByRole("link", { name: /design-review/ })).toBeVisible();
  await expect(rooms.getByRole("link", { name: /general/ })).toHaveAttribute(
    "href",
    `/app/r/${ROOM_IDS.general}`,
  );

  await modal.getByRole("button", { name: "Undo import" }).click();
  await confirm(page, "Undo import");
  await expectRunStatus(modal, "Import undone");

  await modal.getByRole("button", { name: "Done" }).click();

  const recent = page.getByRole("list", { name: "Recent imports" });

  await expect(recent.getByRole("listitem").first()).toContainText("Import #3");
  await expect(recent.getByRole("listitem").first()).toContainText("Undone");
});

test("merging a private channel into an Open room warns, without blocking the import", async ({
  page,
}) => {
  const modal = await scanChannels(page);
  const leadership = modal.getByRole("listitem").filter({ hasText: "#leadership" });

  await expect(leadership.getByText(EXPOSED)).toHaveCount(0);
  await mergeLeadershipIntoGeneral(modal);
  await expect(leadership.getByRole("note")).toContainText(EXPOSED);
  // A public channel merged into the same room says nothing.
  await expect(
    modal.getByRole("listitem").filter({ hasText: "#general" }).getByText(EXPOSED),
  ).toHaveCount(0);
  await expect(modal.getByRole("button", { name: "Start import" })).toBeEnabled();

  // Back to a new room: the warning goes.
  await leadership.getByRole("radio", { name: "Create new" }).check();
  await expect(leadership.getByText(EXPOSED)).toHaveCount(0);
});

test("a running scan counts the active channels found so far", async ({ page }) => {
  await open(page, "admin/slack");
  await page.getByRole("button", { name: "Import channels" }).click();

  const modal = channelModal(page);

  await modal.getByRole("button", { name: "Scan channels" }).click();

  // Each read checks half of the 14 channels; the first half holds 2 of the 4 active ones.
  await expect(modal.getByText("Checked 7 of 14 channels")).toBeVisible(SETTLED);
  await expect(modal.locator(".slack-scan-stats > div").first()).toHaveText(/^Active\s*2$/);
  await expect(modal.getByRole("list", { name: "Channels" })).toBeVisible(SETTLED);
});

test("a private channel tied to an Open room still warns, and starts unchecked", async ({
  page,
}) => {
  const modal = await scanChannels(page);

  for (const name of ["#general", "#design-crit"]) {
    await modal.getByRole("checkbox", { name }).uncheck();
  }

  await mergeLeadershipIntoGeneral(modal);
  await modal.getByRole("button", { name: "Start import" }).click();
  await expectRunStatus(modal, "Import complete");
  await modal.getByRole("button", { name: "Import more channels" }).click();
  // #announcements from before, and #leadership now.
  await modal.getByRole("checkbox", { name: "Show 2 already imported" }).check();

  // The next import catches #leadership up in #general: the warning stays, the row waits.
  const leadership = modal.getByRole("listitem").filter({ hasText: "#leadership" });

  await expect(leadership.getByText("Catches up in")).toContainText("#general");
  await expect(leadership.getByRole("note")).toContainText(EXPOSED);
  await expect(modal.getByRole("checkbox", { name: "#leadership" })).not.toBeChecked();
});

test("the Slack page says another import is running, without saying whose", async ({ page }) => {
  await open(page, "settings/slack");
  await page.getByRole("button", { name: "Import DMs from Slack" }).click();

  const modal = await scannedDms(page);

  await modal.getByRole("button", { name: "Select none" }).click();
  await modal.getByRole("checkbox", { name: "Grace Adeyemi" }).check();
  await modal.getByRole("button", { name: "Start import" }).click();
  await expect(page.getByText("Importing 1 conversation.")).toBeVisible();

  await open(page, "admin/slack");
  await expect(
    page.getByText(
      "Another Slack import is currently running. You can scan channels now, and start importing once it finishes.",
    ),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "Import channels" })).toBeEnabled();
  await expect(page.getByText("Grace Adeyemi")).toHaveCount(0);
});

test("a group DM's pickers never offer one member for two people", async ({ page }) => {
  await open(page, "settings/slack");
  await page.getByRole("button", { name: "Import DMs from Slack" }).click();

  const modal = await scannedDms(page);
  const jonah = modal.getByRole("combobox", { name: "Smartfire match for Jonah Lindqvist" });
  const alex = modal.getByRole("combobox", { name: "Smartfire match for Alex Kim" });

  // Jonah's Slack sign-in verified his match: it is fixed, and says why.
  await expect(jonah).toHaveValue(`${USER_IDS.jonah}`);
  await expect(jonah).toBeDisabled();
  await expect(jonah).toHaveAccessibleDescription("Verified via their Slack sign-in");

  // Alex can be anyone but Jonah's member.
  await expect(alex).toBeEnabled();
  await expect(alex.locator(`option[value="${USER_IDS.jonah}"]`)).toBeDisabled();
  await expect(alex.locator(`option[value="${USER_IDS.sam}"]`)).toBeEnabled();
  await alex.selectOption(`${USER_IDS.sam}`);
  await expect(modal.getByRole("checkbox", { name: "Jonah Lindqvist, Alex Kim" })).toBeChecked();
  await expect(modal.getByText("Imports with you and all 2 other members.")).toBeVisible();
  await expect(
    modal.getByText("Each person must map to a different Smartfire account"),
  ).toHaveCount(0);
});

test("the import modals keep their warnings and matches legible in the dark theme", async ({
  page,
}) => {
  const errors = consoleErrors(page);
  const channels = await scanChannels(page, "dark");

  // The dialog itself is dark.
  expect(
    (await luminances(channels.getByRole("heading", { name: "Import Slack channels" }))).background,
  ).toBeLessThan(0.2);
  await mergeLeadershipIntoGeneral(channels);

  const warning = channels.locator(".slack-row-warning");

  await expect(warning).toContainText(EXPOSED);
  expect(await contrast(warning)).toBeGreaterThanOrEqual(4.5);
  expect(await contrast(channels.getByText("#leadership", { exact: true }))).toBeGreaterThanOrEqual(
    4.5,
  );
  await settle(page);
  await shot(page, "admin-slack-modal-warning", "dark");

  await open(page, "settings/slack", "dark");
  await page.getByRole("button", { name: "Import DMs from Slack" }).click();

  const dms = await scannedDms(page);
  const locked = dms.getByRole("combobox", { name: "Smartfire match for Grace Adeyemi" });

  await expect(locked).toBeDisabled();
  // A fixed match still reads as text, not as a greyed-out control.
  expect(await contrast(locked)).toBeGreaterThanOrEqual(4.5);
  expect(await contrast(dms.getByText("Notes to self", { exact: true }))).toBeGreaterThanOrEqual(
    4.5,
  );
  expect(errors).toEqual([]);
});

test.describe("with the Slack import bar offered", () => {
  test.use({ slackPrompt: true });

  test("a person imports DMs from the banner's modal", async ({ page }) => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    await page.goto("/app/");

    const banner = page.getByRole("region", { name: "Import your Slack history" });

    await expect(banner.getByRole("button", { name: "How it works" })).toBeVisible();
    await expect(banner.getByRole("button", { name: "Dismiss Slack import prompt" })).toBeVisible();

    const home = page.url();

    await banner.getByRole("button", { name: "Import from Slack" }).click();

    const modal = await scannedDms(page);
    const window = modal.getByRole("radiogroup", { name: "How far back" });
    const summary = modal.locator(".slack-footer-summary");

    // Three months by default; each preset says so in the footer.
    await expect(window.getByRole("radio", { name: "3 months" })).toBeChecked();
    await expect(summary).toContainText("Last 3 months");

    for (const preset of ["1 week", "1 month", "2 months", "6 months", "3 months"]) {
      await window.getByRole("radio", { name: preset }).check();
      await expect(summary).toContainText(`Last ${preset}`);
    }

    // A matched DM starts checked, and its match is the verified one.
    await expect(modal.getByRole("checkbox", { name: "Notes to self" })).toBeChecked();
    await expect(modal.getByRole("checkbox", { name: "Grace Adeyemi" })).toBeChecked();
    await expect(
      modal.getByRole("combobox", { name: "Smartfire match for Grace Adeyemi" }),
    ).toHaveValue(`${USER_IDS.grace}`);

    // An unmatched DM waits until its person is picked.
    const morgan = modal.getByRole("checkbox", { name: "Morgan Lee" });

    await expect(morgan).not.toBeChecked();
    await expect(morgan).toBeDisabled();
    await modal
      .getByRole("combobox", { name: "Smartfire match for Morgan Lee" })
      .selectOption(`${USER_IDS.sam}`);
    await expect(morgan).toBeChecked();

    // A group DM with one person matched imports with the people matched.
    await expect(modal.getByRole("checkbox", { name: "Jonah Lindqvist, Alex Kim" })).toBeChecked();
    await expect(
      modal.getByText("Imports with you and 1 matched person.", { exact: false }),
    ).toBeVisible();

    // Maya already imported her DM with the viewer: hidden until asked for.
    const shared = modal.getByRole("checkbox", { name: "Maya Okafor" });

    await expect(shared).toHaveCount(0);
    await modal.getByRole("checkbox", { name: "Show 1 already imported" }).check();
    await expect(shared).not.toBeChecked();
    await expect(modal.getByText("Imported · 3 months · by Maya Okafor")).toBeVisible();
    await modal.getByRole("checkbox", { name: "Show 1 already imported" }).uncheck();

    await expect(summary).toContainText("4 conversations selected");
    await modal.getByRole("button", { name: "Start import" }).click();
    await expect(page.getByText("Importing 4 conversations.")).toBeVisible();
    await expectRunStatus(modal, "Import complete");

    const rooms = modal.getByRole("region", { name: "Imported rooms" });

    await expect(rooms.getByRole("link")).toHaveCount(4);
    await expect(rooms.getByRole("link", { name: /Grace Adeyemi/ })).toHaveAttribute(
      "href",
      /\/app\/r\/\d+$/,
    );

    await modal.getByRole("button", { name: "Undo import" }).click();
    await confirm(page, "Undo import");
    await expectRunStatus(modal, "Import undone");
    // The modal opened in place: the page behind it never moved.
    expect(page.url()).toBe(home);
  });
});

test("a person imports DMs from their Slack settings and opens a room it made", async ({
  page,
}) => {
  await open(page, "settings/slack");
  await expect(page.getByText("No imports yet.")).toBeVisible();
  await page.getByRole("button", { name: "Import DMs from Slack" }).click();

  const modal = await scannedDms(page);

  await expect(
    modal
      .getByRole("radiogroup", { name: "How far back" })
      .getByRole("radio", { name: "3 months" }),
  ).toBeChecked();
  await modal.getByRole("button", { name: "Select none" }).click();
  await expect(modal.getByRole("button", { name: "Start import" })).toBeDisabled();
  await modal.getByRole("checkbox", { name: "Grace Adeyemi" }).check();
  await modal.getByRole("button", { name: "Start import" }).click();
  await expectRunStatus(modal, "Import complete");

  await modal
    .getByRole("region", { name: "Imported rooms" })
    .getByRole("link", { name: /Grace Adeyemi/ })
    .click();
  await expect(page).toHaveURL(/\/app\/r\/\d+$/);
  await expect(page.getByRole("dialog")).toHaveCount(0);

  await open(page, "settings/slack");

  const imports = page.getByRole("list", { name: "Your imports" });

  await expect(imports.getByRole("link", { name: "Import #3" })).toBeVisible();
  await expect(imports.getByRole("listitem").first()).toContainText("Imported");
  await expect(imports.getByRole("button", { name: "Undo" })).toBeVisible();
});
