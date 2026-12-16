// @vitest-environment node
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { NotificationSettings } from "../../gen/NotificationSettings.ts";
import { initialState } from "../../store/state.ts";
import { store } from "../../store/store.ts";
import { notificationPreferencesFixture } from "../../test/notification-fixtures.ts";
import { clearSoundCache, playBuiltInChime, playMessageChime, playSoundFile } from "./sounds.ts";

const played: { url: string; volume: number }[] = [];

const elements: FakeAudio[] = [];

const fetchSound = vi.fn(async () => new Response("audio"));

const contextCreated = vi.fn();

let failPlay = false;

class FakeAudio {
  volume = 1;
  readonly src: string;
  onended: (() => void) | null = null;
  onerror: (() => void) | null = null;
  pause = vi.fn();

  constructor(src: string) {
    elements.push(this);
    this.src = src;
  }

  play(): Promise<void> {
    played.push({ url: this.src, volume: this.volume });

    return failPlay ? Promise.reject(new Error("blocked")) : Promise.resolve();
  }
}

let oscillatorsStarted = 0;

class FakeAudioContext {
  state = "running";
  currentTime = 0;
  destination = {};

  constructor() {
    contextCreated();
  }

  createOscillator() {
    return {
      type: "sine",
      frequency: { value: 0 },
      connect: () => undefined,
      start: () => {
        oscillatorsStarted += 1;
      },
      stop: () => undefined,
    };
  }

  createGain() {
    return {
      gain: {
        setValueAtTime: () => undefined,
        exponentialRampToValueAtTime: () => undefined,
        linearRampToValueAtTime: () => undefined,
      },
      connect: () => undefined,
      disconnect: () => undefined,
    };
  }
}

function prefer(change: Partial<NotificationSettings>): void {
  store.setState({
    ...initialState,
    sidebar: {
      ...initialState.sidebar,
      notificationPreferences: { ...notificationPreferencesFixture, ...change },
    },
  });
}

beforeEach(() => {
  played.length = 0;
  elements.length = 0;
  fetchSound.mockClear();
  contextCreated.mockClear();
  vi.stubGlobal("fetch", fetchSound);
  let next = 0;
  vi.spyOn(URL, "createObjectURL").mockImplementation(() => `blob:${++next}`);
  vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => undefined);
  failPlay = false;
  oscillatorsStarted = 0;
  vi.stubGlobal("Audio", FakeAudio);
  vi.stubGlobal("AudioContext", FakeAudioContext);
});

afterEach(() => {
  for (const audio of elements) audio.onended?.();
  clearSoundCache();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  store.setState(initialState);
});

describe("playMessageChime", () => {
  it("skips the audio context for a muted or aborted chime", () => {
    playBuiltInChime(0);
    playBuiltInChime(100, AbortSignal.abort());
    expect(contextCreated).not.toHaveBeenCalled();
  });

  it("uses the current volume after the download", async () => {
    prefer({ messageSoundUrl: "/sound.mp3", messageSoundVolume: 35 });
    playMessageChime();
    prefer({ messageSoundUrl: "/sound.mp3", messageSoundVolume: 80 });
    await vi.waitFor(() => expect(played).toEqual([{ url: "blob:1", volume: 0.8 }]));
    expect(oscillatorsStarted).toBe(0);
  });

  it("keeps a muted selection silent without downloading", () => {
    prefer({ messageSoundUrl: "/muted.mp3", messageSoundVolume: 0, messageChimeVolume: 100 });
    playMessageChime();
    expect(fetchSound).not.toHaveBeenCalled();
    expect(elements).toHaveLength(0);
    expect(oscillatorsStarted).toBe(0);
  });

  it.each([{ messageSoundVolume: 0 }, { messageSound: false }, { messageSoundUrl: "/horn.mp3" }])(
    "cancels a pending sound and its fallback on %j",
    async (change) => {
      for (const status of [200, 503]) {
        const url = `/bell-${status}.mp3`;
        const pending = Promise.withResolvers<Response>();
        fetchSound.mockReturnValueOnce(pending.promise);
        prefer({ messageSoundUrl: url });
        playMessageChime();
        prefer({ messageSoundUrl: url, ...change });
        pending.resolve(new Response("audio", { status }));
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(elements).toHaveLength(0);
        expect(oscillatorsStarted).toBe(0);
      }
    },
  );

  it("falls back to the chime when the chosen sound can't play", async () => {
    failPlay = true;
    prefer({ messageSoundUrl: "/gone.mp3", messageSoundVolume: 50 });
    playMessageChime();
    await vi.waitFor(() => expect(oscillatorsStarted).toBeGreaterThan(0));
    expect(played).toEqual([{ url: "blob:1", volume: 0.5 }]);
  });

  it("plays the chime without a chosen sound, and nothing at zero volume", () => {
    prefer({ messageSoundUrl: null, messageChimeVolume: 60 });
    playMessageChime();
    expect(oscillatorsStarted).toBeGreaterThan(0);
    expect(played).toEqual([]);

    oscillatorsStarted = 0;
    prefer({ messageSoundUrl: null, messageChimeVolume: 0 });
    playMessageChime();
    expect(oscillatorsStarted).toBe(0);
  });
});

describe("playSoundFile", () => {
  it("keeps the selected sound across previews and revokes an evicted URL only after its last play", async () => {
    prefer({ messageSoundUrl: "/bell" });
    playMessageChime();
    playMessageChime();
    await vi.waitFor(() => expect(played).toHaveLength(2));
    expect(fetchSound).toHaveBeenCalledTimes(1);
    const preview = new AbortController();
    await playSoundFile("/horn", 50, preview.signal);
    await playSoundFile("/horn", 25);

    for (const url of ["/a", "/b", "/c", "/d"]) await playSoundFile(url, 100);
    await playSoundFile("/bell", 30);
    expect(fetchSound).toHaveBeenCalledTimes(6);
    expect(played.at(-1)).toEqual({ url: "blob:1", volume: 0.3 });
    expect(URL.revokeObjectURL).not.toHaveBeenCalled();
    preview.abort();
    expect(elements[2]?.pause).toHaveBeenCalledOnce();
    expect(URL.revokeObjectURL).not.toHaveBeenCalled();
    elements[3]?.onended?.();
    expect(URL.revokeObjectURL).toHaveBeenCalledExactlyOnceWith("blob:2");
    elements[4]?.onerror?.();
    expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:3");
  });

  it("defers revocation while a consumer awaits an evicted download", async () => {
    const download = Promise.withResolvers<Response>();
    fetchSound.mockReturnValueOnce(download.promise);
    const pending = playSoundFile("/slow", 20);

    for (const url of ["/a", "/b", "/c", "/d"]) await playSoundFile(url, 100);
    download.resolve(new Response("audio"));
    await pending;
    expect(URL.revokeObjectURL).not.toHaveBeenCalled();
    elements.at(-1)?.onended?.();
    expect(URL.revokeObjectURL).toHaveBeenCalledExactlyOnceWith("blob:5");
  });

  it("retries after network and non-OK responses", async () => {
    fetchSound
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce(new Response(null, { status: 503 }));
    await expect(playSoundFile("/retry", 100)).rejects.toThrow("offline");
    await expect(playSoundFile("/retry", 100)).rejects.toThrow();
    await playSoundFile("/retry", 100);
    expect(fetchSound).toHaveBeenCalledTimes(3);
    expect(played).toHaveLength(1);
  });

  it("clamps the volume and skips aborted previews", async () => {
    await playSoundFile("/a.mp3", 140);
    await playSoundFile("/b.mp3", -5);
    await playSoundFile("/c.mp3", 0);
    const preview = new AbortController();
    const pending = playSoundFile("/d.mp3", 50, preview.signal);
    preview.abort();
    await pending;
    expect(elements).toHaveLength(1);
    expect(played.map((entry) => entry.volume)).toEqual([1]);
  });
});
