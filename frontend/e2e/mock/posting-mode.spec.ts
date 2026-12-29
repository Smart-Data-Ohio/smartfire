import { DESKTOP, expect, openApp, test } from "./support.ts";

test("a channel's posting mode replaces the composer until everyone may post", async ({ page }) => {
  await page.setViewportSize(DESKTOP);
  await openApp(page, "rooms/new/open");

  const create = page.getByRole("dialog", { name: "Create a channel" });

  await create.getByLabel("Name", { exact: true }).fill("bulletins");
  await create.getByRole("combobox", { name: "Posting" }).selectOption({ label: "Agents only" });
  await create.getByRole("button", { name: "Create channel" }).click();
  await expect(page.getByRole("heading", { level: 1, name: "bulletins" })).toBeVisible();

  const closed = page.getByText("Only agents can post in this channel.");
  const textbox = page.locator(".composer").getByRole("textbox");

  await expect(closed).toBeVisible();
  await expect(textbox).toHaveCount(0);

  await page.getByRole("link", { name: "bulletins, room settings" }).click();

  const settings = page.getByRole("dialog", { name: "Channel settings" });
  const posting = settings.getByRole("combobox", { name: "Posting" });

  await expect(posting).toHaveValue("agent_only");
  await posting.selectOption({ label: "Everyone" });
  await settings.getByRole("button", { name: "Save changes" }).click();
  await expect(settings).toBeHidden();
  await expect(closed).toHaveCount(0);
  await expect(textbox).toBeVisible();
});
