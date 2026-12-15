import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { tinyWav } from "../../../mock/s5/soundboard.ts";
import type { Settings } from "../../gen/Settings.ts";
import { mutations } from "../../store/store.ts";
import { beginSettingsEpoch, settings } from "../../sync/settings.ts";
import { installMockNetwork, type MockNetwork } from "../../test/mock-network.ts";
import { removeToast, toastSnapshot } from "../../ui/toast-store.ts";
import { uploaded } from "../admin/admin-parts.tsx";
import { NotificationSounds } from "./notification-sounds.tsx";
import { SettingsContext } from "./settings-parts.tsx";

let network: MockNetwork;

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  network.restore();
  beginSettingsEpoch();
  mutations.reset();

  for (const entry of toastSnapshot()) removeToast(entry.id);
});

function section(initial: Settings) {
  return (
    <SettingsContext value={{ settings: initial, replace: vi.fn(), update: vi.fn() }}>
      <NotificationSounds />
    </SettingsContext>
  );
}

async function setup() {
  network = installMockNetwork();

  for (const name of ["Bell", "Horn"]) {
    const file = new File([new Uint8Array(tinyWav(330))], `${name}.wav`, { type: "audio/wav" });
    await settings.addNotificationSound(name, await uploaded(file));
  }

  const initial = await settings.load();
  const view = render(section(initial));
  const slider = await screen.findByRole("slider", { name: "Volume for Bell" });

  return { ...view, initial, slider };
}

function edit(slider: HTMLElement, volume: number) {
  fireEvent.change(slider, { target: { value: String(volume) } });
}

async function rest() {
  await act(() => vi.advanceTimersByTimeAsync(400));
}

function holdFirstSave() {
  const release = Promise.withResolvers<void>();
  const save = settings.setNotificationSoundVolume;
  const held = Promise.withResolvers<void>();

  const writes = vi
    .spyOn(settings, "setNotificationSoundVolume")
    .mockImplementationOnce(async (id, volume) => {
      const result = await save(id, volume);

      held.resolve();
      await release.promise;

      return result;
    });

  return { writes, held: held.promise, release: release.resolve };
}

it("does not retry a failed volume edit on an unrelated settings render", async () => {
  const { initial, rerender, slider } = await setup();

  const save = vi
    .spyOn(settings, "setNotificationSoundVolume")
    .mockRejectedValue(new Error("offline"));

  vi.useFakeTimers();
  edit(slider, 50);
  await rest();
  expect(toastSnapshot().at(-1)?.tone).toBe("danger");
  rerender(section({ ...initial, revision: initial.revision + 1 }));
  await rest();
  expect(save).toHaveBeenCalledTimes(1);
});

it("keeps the newer drag and saves it when an earlier response arrives during debounce", async () => {
  const { slider } = await setup();
  const first = holdFirstSave();

  vi.useFakeTimers();
  edit(slider, 50);
  await rest();
  await first.held;
  edit(slider, 20);
  await act(async () => first.release());
  expect(slider).toHaveProperty("value", "20");
  await rest();
  expect(first.writes.mock.calls).toEqual([
    [1, 50],
    [1, 20],
  ]);
  expect((await settings.notificationSounds()).sounds[0]?.volume).toBe(20);
});

it("ignores an older library that arrives after a newer save", async () => {
  const { slider } = await setup();
  const first = holdFirstSave();

  vi.useFakeTimers();
  edit(slider, 50);
  await rest();
  await first.held;
  edit(slider, 20);
  await rest();
  await act(async () => first.release());
  expect(slider).toHaveProperty("value", "20");
  expect(first.writes).toHaveBeenCalledTimes(2);
});

it("accepts a later library change after the drag settles and skips a refresh for an unselected sound", async () => {
  const { slider } = await setup();
  const refresh = vi.spyOn(settings, "load");

  vi.useFakeTimers();
  edit(slider, 35);
  await rest();
  expect(slider).toHaveProperty("value", "35");
  expect(refresh).not.toHaveBeenCalled();
  vi.useRealTimers();

  await settings.setNotificationSoundVolume(1, 75);
  fireEvent.click(screen.getByRole("radio", { name: "Horn" }));
  await waitFor(() => expect(slider).toHaveProperty("value", "75"));
  expect(refresh).toHaveBeenCalledTimes(1);
});

it("flushes an outstanding drag once on unmount", async () => {
  const { slider, unmount } = await setup();
  const save = vi.spyOn(settings, "setNotificationSoundVolume");

  vi.useFakeTimers();
  edit(slider, 50);
  edit(slider, 20);
  expect(save).not.toHaveBeenCalled();
  unmount();
  await rest();
  expect(save.mock.calls).toEqual([[1, 20]]);
});

it("stops the first preview when another sound is previewed", async () => {
  await setup();
  const actions: string[] = [];

  vi.stubGlobal(
    "Audio",
    class {
      play() {
        actions.push("play");

        return Promise.resolve();
      }

      pause() {
        actions.push("pause");
      }
    },
  );

  fireEvent.click(screen.getByRole("button", { name: "Preview Bell" }));
  await waitFor(() => expect(actions).toEqual(["play"]));
  fireEvent.click(screen.getByRole("button", { name: "Preview Horn" }));
  await waitFor(() => expect(actions).toEqual(["play", "pause", "play"]));
});

it("keeps successful selection and deletion when the settings refresh fails", async () => {
  await setup();
  const refresh = vi.spyOn(settings, "load").mockRejectedValue(new Error("offline"));
  const bell = screen.getByRole("radio", { name: "Bell" });

  fireEvent.click(bell);
  await waitFor(() => expect(bell).toHaveProperty("checked", true));
  expect(refresh).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByRole("button", { name: "Delete Bell" }));
  fireEvent.click(screen.getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(screen.queryByRole("slider", { name: "Volume for Bell" })).toBeNull());
  expect(toastSnapshot().map((entry) => entry.title)).toEqual(["Deleted Bell"]);
  expect(refresh).toHaveBeenCalledTimes(2);
});
