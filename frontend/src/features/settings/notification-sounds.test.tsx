import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { intField } from "../../../mock/json.ts";
import { collect, get, send } from "../../../mock/s2/testing.ts";
import { tinyWav } from "../../../mock/s5/soundboard.ts";
import type { NotificationSoundLibrary } from "../../gen/NotificationSoundLibrary.ts";
import type { Settings } from "../../gen/Settings.ts";
import { mutations, store } from "../../store/store.ts";
import { beginSettingsEpoch, settings } from "../../sync/settings.ts";
import { installMockNetwork, type MockNetwork } from "../../test/mock-network.ts";
import { removeToast, toastSnapshot } from "../../ui/toast-store.ts";
import { uploaded } from "../admin/admin-parts.tsx";
import { clearSoundCache } from "../huddle/sounds.ts";
import { NotificationSounds } from "./notification-sounds.tsx";
import { SettingsContext } from "./settings-parts.tsx";

let network: MockNetwork;

afterEach(() => {
  vi.useRealTimers();
  clearSoundCache();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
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

async function setup(names = ["Bell", "Horn"]) {
  network = installMockNetwork();

  for (const name of names) {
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

it("stops the first preview when another sound is previewed", async ({ onTestFinished }) => {
  await setup();
  const actions: string[] = [];

  // jsdom has no object URL methods.
  if (!Object.hasOwn(URL, "createObjectURL")) {
    Object.defineProperties(URL, {
      createObjectURL: { value: () => "blob:sound", configurable: true },
      revokeObjectURL: { value: vi.fn(), configurable: true },
    });
    onTestFinished(() => {
      Reflect.deleteProperty(URL, "createObjectURL");
      Reflect.deleteProperty(URL, "revokeObjectURL");
    });
  }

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

const SETTINGS = "/api/v1/settings";

const LIBRARY = `${SETTINGS}/notification_sounds`;

function delayFirstPatch(failDelete = false) {
  const gate = Promise.withResolvers<void>();
  const started = Promise.withResolvers<void>();
  const patches: (number | null)[] = [];
  const handle = network.server.handle;

  vi.spyOn(network.server, "handle").mockImplementation(async (request) => {
    if (failDelete && request.method === "DELETE") return { status: 503, json: null };

    if (request.method === "PATCH") {
      patches.push(
        intField(request.body, "volume") ?? intField(request.body, "messageChimeVolume"),
      );

      if (patches.length === 1) {
        started.resolve();
        await gate.promise;
      }
    }

    return handle(request);
  });

  return { patches, started: started.promise, release: gate.resolve };
}

it.each([
  ["Bell", 65],
  ["Built-in chime", 70],
] as const)("serializes %s saves and sends only the last queued drag", async (label, first) => {
  await setup();
  const reads = vi.spyOn(settings, "notificationSounds");
  const slider = screen.getByRole("slider", { name: `Volume for ${label}` });
  const held = delayFirstPatch();
  vi.useFakeTimers();
  edit(slider, first);
  await rest();
  await held.started;
  edit(slider, 35);
  await rest();
  edit(slider, 0);
  await rest();
  const dispatched = [...held.patches];
  await act(async () => held.release());
  await rest();

  expect(dispatched).toEqual([first]);
  expect(held.patches).toEqual([first, 0]);
  expect(slider).toHaveProperty("value", "0");
  expect(slider.getAttribute("aria-valuetext")).toBe("0%");

  if (label === "Bell") {
    expect((await settings.notificationSounds()).sounds[0]?.volume).toBe(0);
  } else {
    expect(reads).not.toHaveBeenCalled();
    expect((await get<Settings>(network.server, SETTINGS)).notifications.messageChimeVolume).toBe(
      0,
    );
    expect(store.getState().sidebar.notificationPreferences?.messageChimeVolume).toBe(0);
  }
});

function deleteBell() {
  fireEvent.click(screen.getByRole("button", { name: "Delete Bell" }));
  fireEvent.click(screen.getByRole("button", { name: "Delete" }));
}

it("cancels a pending drag when deletion is confirmed before debounce", async () => {
  const { slider } = await setup();
  const remove = settings.removeNotificationSound;
  const gate = Promise.withResolvers<void>();
  const patch = vi.spyOn(settings, "setNotificationSoundVolume");

  vi.spyOn(settings, "removeNotificationSound").mockImplementationOnce(async (id) => {
    await gate.promise;

    return remove(id);
  });
  vi.useFakeTimers();
  edit(slider, 30);
  deleteBell();
  await rest();
  await act(async () => gate.resolve());
  await rest();
  expect(patch).not.toHaveBeenCalled();
  expect(screen.queryByRole("slider", { name: "Volume for Bell" })).toBeNull();
  expect(toastSnapshot().map((entry) => entry.title)).toEqual(["Deleted Bell"]);
});

it("drops a queued volume when deletion follows an in-flight save", async () => {
  const { slider } = await setup();
  const held = delayFirstPatch();
  vi.useFakeTimers();
  edit(slider, 65);
  await rest();
  await held.started;
  edit(slider, 0);
  await rest();
  deleteBell();
  await act(async () => held.release());
  await rest();
  expect(held.patches).toEqual([65]);
  expect(screen.queryByRole("slider", { name: "Volume for Bell" })).toBeNull();
  expect(toastSnapshot().map((entry) => entry.title)).toEqual(["Deleted Bell"]);
});

it("waits for the unmount save before reopening the library", async () => {
  const { initial, slider, unmount } = await setup();
  const held = delayFirstPatch();
  edit(slider, 25);
  unmount();
  await held.started;
  render(section(initial));
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
  const premature = screen.queryByRole("slider", { name: "Volume for Bell" });
  await act(async () => held.release());
  const saved = await screen.findByRole("slider", { name: "Volume for Bell" });
  expect(premature).toBeNull();
  expect(saved).toHaveProperty("value", "25");
});

it("follows settings.updated from another tab for selection and both volumes", async () => {
  await setup();
  const events = collect(network.server);
  await send(network.server, "PUT", `${SETTINGS}/notification_sound`, { soundId: 2 });
  await send(network.server, "PATCH", `${LIBRARY}/2`, { volume: 45 });
  await send(network.server, "PATCH", `${SETTINGS}/notifications`, { messageChimeVolume: 15 });

  await act(async () => {
    for (const event of events) {
      if (event.type === "settings.updated") {
        mutations.setNotificationPreferences(event.data.notifications, event.data.evaluatedAt);
      }
    }
  });
  await waitFor(() =>
    expect(screen.getByRole("radio", { name: /Horn/ })).toHaveProperty("checked", true),
  );
  expect(screen.getByRole("slider", { name: "Volume for Horn" })).toHaveProperty("value", "45");
  expect(screen.getByRole("slider", { name: "Volume for Built-in chime" })).toHaveProperty(
    "value",
    "15",
  );
});

it("discards a delayed Horn read when another tab switches back to Bell", async () => {
  await setup();
  const events = collect(network.server);

  async function selectElsewhere(soundId: number) {
    await send(network.server, "PUT", `${SETTINGS}/notification_sound`, { soundId });
    const event = events.pop();

    if (event?.type !== "settings.updated") throw new Error("Missing settings update");

    await act(async () => {
      mutations.setNotificationPreferences(event.data.notifications, event.data.evaluatedAt);
    });
  }

  await selectElsewhere(1);
  const bell = screen.getByRole("radio", { name: /Bell/ });
  await waitFor(() => expect(bell).toHaveProperty("checked", true));
  const held = Promise.withResolvers<NotificationSoundLibrary>();
  const reads = vi.spyOn(settings, "notificationSounds").mockReturnValueOnce(held.promise);
  await selectElsewhere(2);
  expect(reads).toHaveBeenCalledTimes(1);
  const horn = await get<NotificationSoundLibrary>(network.server, LIBRARY);
  expect(horn.selectedId).toBe(2);
  await selectElsewhere(1);
  await act(async () => held.resolve(horn));
  expect(screen.getByRole("radio", { name: /Bell/ })).toHaveProperty("checked", true);
  expect(screen.getByRole("radio", { name: /Horn/ })).toHaveProperty("checked", false);
});

it("uses successful library responses for playback when settings GET returns 503", async () => {
  const { slider } = await setup();
  const handle = network.server.handle;
  let refreshes = 0;

  vi.spyOn(network.server, "handle").mockImplementation(async (request) => {
    if (request.method === "GET" && request.path === SETTINGS) {
      refreshes += 1;

      return { status: 503, json: null };
    }

    return handle(request);
  });
  const bell = (await settings.notificationSounds()).sounds[0];
  fireEvent.click(screen.getByRole("radio", { name: "Bell" }));
  await waitFor(() =>
    expect(store.getState().sidebar.notificationPreferences?.messageSoundUrl).toBe(bell?.audioUrl),
  );
  edit(slider, 20);
  await waitFor(() =>
    expect(store.getState().sidebar.notificationPreferences?.messageSoundVolume).toBe(20),
  );
  deleteBell();
  await waitFor(() =>
    expect(store.getState().sidebar.notificationPreferences).toMatchObject({
      messageSoundUrl: null,
      messageSoundVolume: 100,
    }),
  );
  expect(refreshes).toBeGreaterThanOrEqual(3);
});

it("ignores a stale settings response when the next selection's refresh fails", async () => {
  await setup();
  const handle = network.server.handle;
  const held = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  const load = vi.spyOn(settings, "load");
  let reads = 0;

  vi.spyOn(network.server, "handle").mockImplementation(async (request) => {
    if (request.method !== "GET" || request.path !== SETTINGS) return handle(request);

    reads += 1;

    if (reads > 1) return { status: 503, json: null };

    const response = await handle(request);
    held.resolve();
    await release.promise;

    return response;
  });
  const horn = (await settings.notificationSounds()).sounds[1];
  fireEvent.click(screen.getByRole("radio", { name: "Bell" }));
  await act(async () => held.promise);
  fireEvent.click(screen.getByRole("radio", { name: "Horn" }));
  await waitFor(() => expect(reads).toBe(2));
  await act(async () => {
    release.resolve();
    await Promise.allSettled(load.mock.results.map((result) => result.value));
  });
  expect(store.getState().sidebar.notificationPreferences?.messageSoundUrl).toBe(horn?.audioUrl);
  expect(screen.getByRole("radio", { name: /Horn/ })).toHaveProperty("checked", true);
});

it("maps an unreadable upload to the file error", async () => {
  const { container } = await setup();
  const picker = container.querySelector('input[type="file"]');

  if (picker === null) throw new Error("Missing file picker");
  fireEvent.change(picker, {
    target: { files: [new File(["bad"], "bad.wav", { type: "audio/wav" })] },
  });
  fireEvent.click(screen.getByRole("button", { name: "Save sound" }));
  expect(
    await screen.findByText("The file must be a readable MP3, Ogg, WAV or audio-only WebM file."),
  ).toBeTruthy();
});

it("disables upload at capacity", async () => {
  await setup(["Bell", ...Array.from({ length: 19 }, (_, index) => `Tone ${index}`)]);
  expect(screen.getByRole("button", { name: /Upload a sound/ })).toHaveProperty("disabled", true);
});

it("keeps radio focus and choice available during selection", async () => {
  await setup();
  const select = settings.selectNotificationSound;
  const gate = Promise.withResolvers<void>();

  vi.spyOn(settings, "selectNotificationSound").mockImplementationOnce(async (id) => {
    await gate.promise;

    return select(id);
  });
  const bell = screen.getByRole("radio", { name: "Bell" });
  bell.focus();
  fireEvent.click(bell);
  expect(document.activeElement).toBe(bell);
  expect(bell).toHaveProperty("disabled", false);
  expect(screen.getByRole("radio", { name: "Horn" })).toHaveProperty("disabled", false);
  await act(async () => gate.resolve());
  await waitFor(() => expect(bell).toHaveProperty("checked", true));
});

it("offers retry when the library fails to load", async () => {
  network = installMockNetwork();
  const initial = await settings.load();
  vi.spyOn(settings, "notificationSounds").mockRejectedValueOnce(new Error("offline"));
  render(section(initial));
  expect(await screen.findByRole("alert")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByRole("radio", { name: /Built-in chime/ })).toHaveProperty(
    "checked",
    true,
  );
});

it("reports a failed preview", async () => {
  await setup();
  vi.spyOn(network.server, "handleBinary").mockResolvedValueOnce({
    status: 404,
    headers: {},
    bytes: new Uint8Array(),
    contentType: null,
  });
  fireEvent.click(screen.getByRole("button", { name: "Preview Bell" }));
  await waitFor(() => expect(toastSnapshot().at(-1)?.title).toBe("Couldn't play Bell"));
});

it("shows a new sound after reopening during its direct upload", async () => {
  const { initial, container, unmount } = await setup();
  const started = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  const handle = network.server.handleBinary;

  vi.spyOn(network.server, "handleBinary").mockImplementationOnce(async (request) => {
    started.resolve();
    await release.promise;

    return handle(request);
  });
  const picker = container.querySelector('input[type="file"]');

  if (picker === null) throw new Error("Missing file picker");
  const file = new File([new Uint8Array(tinyWav(440))], "Chirp.wav", { type: "audio/wav" });
  fireEvent.change(picker, { target: { files: [file] } });
  fireEvent.click(screen.getByRole("button", { name: "Save sound" }));
  await started.promise;
  unmount();
  render(section(initial));

  try {
    await screen.findByRole("radio", { name: "Horn" });
    expect(screen.getAllByRole("radio")).toHaveLength(3);
  } finally {
    release.resolve();
  }

  expect(await screen.findByRole("radio", { name: "Chirp" })).toBeTruthy();
  expect(screen.getAllByRole("radio")).toHaveLength(4);
});

it("only reports deletion when it supersedes queued edits and fails", async () => {
  const { slider } = await setup();
  const held = delayFirstPatch(true);
  vi.useFakeTimers();
  edit(slider, 65);
  await rest();
  await held.started;

  for (const volume of [35, 0]) {
    edit(slider, volume);
    await rest();
  }

  deleteBell();
  await act(async () => held.release());
  await rest();
  expect(held.patches).toEqual([65]);
  expect(toastSnapshot().map((entry) => entry.title)).toEqual(["Couldn't delete Bell"]);
});
