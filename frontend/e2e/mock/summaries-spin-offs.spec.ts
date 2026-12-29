import { THREAD_IDS } from "../../mock/s2/seed.ts";
import { expect, ROOM_IDS, test } from "./support.ts";

test("summarizes a thread live and spins off a message with rename", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "light", reducedMotion: "reduce" });
  await page.goto(`/app/r/${ROOM_IDS.general}/t/${THREAD_IDS.generalActive}`);
  await page.getByRole("main").waitFor();

  const pane = page.locator("aside.right-pane");

  await expect(pane).toBeVisible();
  await pane.getByRole("button", { name: "Summarize" }).click();
  await expect(pane.getByText("Summarizing…")).toBeVisible();

  const done = await page.request.post("/__mock/complete-summary", {
    data: {
      requestId: 1,
      body: "Key decision: ship Friday.",
      model: "helium",
    },
  });

  expect(done.ok()).toBe(true);
  await expect(pane.getByText("Key decision: ship Friday.")).toBeVisible();
  await expect(pane.getByText(/helium/)).toBeVisible();

  // Spin off the first visible root message in the room and rename it inline.
  const firstRow = page.getByRole("main").locator("[data-message-row]").first();

  await firstRow.click({ button: "right" });
  await page.getByRole("menuitem", { name: "Spin off thread" }).click();
  const origin = page.locator("[data-spin-off-origin]");

  await expect(origin).toBeVisible();
  await origin.getByRole("button", { name: "Rename spin-off" }).click();
  await origin.getByRole("textbox", { name: "Spin-off title" }).fill("Release follow-up");
  await origin.getByRole("button", { name: "Save", exact: true }).click();
  await expect(origin.getByText("Release follow-up")).toBeVisible();
});
