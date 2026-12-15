import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { NotificationSettings } from "../../gen/NotificationSettings.ts";
import { initialState } from "../../store/state.ts";
import { store } from "../../store/store.ts";
import { notificationPreferencesFixture } from "../../test/notification-fixtures.ts";
import { playMessageChime, playSoundFile } from "./sounds.ts";

/** Each Audio element made, with the volume it was given when it played. */
const played: { url: string; volume: number }[] = [];

const constructed = vi.fn();

let failPlay = false;

class FakeAudio {
  volume = 1;
  readonly src: string;

  constructor(src: string) {
    constructed(src);
    this.src = src;
  }

  play(): Promise<void> {
    played.push({ url: this.src, volume: this.volume });

    return failPlay ? Promise.reject(new Error("blocked")) : Promise.resolve();
  }
}

/** The oscillators started, for the chime's notes. */
let oscillatorsStarted = 0;

class FakeAudioContext {
  state = "running";
  currentTime = 0;
  destination = {};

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
  constructed.mockClear();
  vi.stubGlobal("fetch", undefined);
  failPlay = false;
  oscillatorsStarted = 0;
  vi.stubGlobal("Audio", FakeAudio);
  vi.stubGlobal("AudioContext", FakeAudioContext);
});

afterEach(() => {
  vi.unstubAllGlobals();
  store.setState(initialState);
});

describe("playMessageChime", () => {
  it("plays the chosen sound at its own volume", () => {
    prefer({ messageSoundUrl: "/sound.mp3", messageSoundVolume: 35, messageChimeVolume: 80 });

    playMessageChime();

    expect(played).toEqual([{ url: "/sound.mp3", volume: 0.35 }]);
    expect(oscillatorsStarted).toBe(0);
  });

  it("stays silent when the selected sound is muted even if playback would fail", async () => {
    const fetch = vi.fn();
    vi.stubGlobal("fetch", fetch);
    vi.stubGlobal("URL", { createObjectURL: vi.fn(), revokeObjectURL: vi.fn() });
    failPlay = true;
    prefer({ messageSoundUrl: "/muted.mp3", messageSoundVolume: 0, messageChimeVolume: 100 });

    playMessageChime();
    await Promise.resolve();

    expect(fetch).not.toHaveBeenCalled();
    expect(constructed).not.toHaveBeenCalled();
    expect(played).toEqual([]);
    expect(oscillatorsStarted).toBe(0);
  });

  it("shares a download across chimes and revokes the old URL on eviction", async () => {
    const fetch = vi.fn(async () => new Response("audio"));
    const revokeObjectURL = vi.fn();
    const createObjectURL = vi.fn().mockReturnValueOnce("blob:one").mockReturnValueOnce("blob:two");

    vi.stubGlobal("fetch", fetch);
    vi.stubGlobal("URL", { createObjectURL, revokeObjectURL });
    prefer({ messageSoundUrl: "/one.mp3" });
    playMessageChime();
    playMessageChime();
    await vi.waitFor(() => expect(played).toHaveLength(2));
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(played.map((sound) => sound.url)).toEqual(["blob:one", "blob:one"]);
    await playSoundFile("/one.mp3", 50);
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(revokeObjectURL).not.toHaveBeenCalled();

    const preview = new AbortController();
    const pending = playSoundFile("/two.mp3", 50, preview.signal);

    preview.abort();
    await pending;
    expect(played).toHaveLength(3);
    await playSoundFile("/two.mp3", 50);
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(played.at(-1)).toEqual({ url: "blob:two", volume: 0.5 });
    expect(revokeObjectURL).toHaveBeenCalledWith("blob:one");
  });

  it("falls back to the chime when the chosen sound can't play", async () => {
    failPlay = true;
    prefer({ messageSoundUrl: "/gone.mp3", messageSoundVolume: 50 });

    playMessageChime();
    await vi.waitFor(() => expect(oscillatorsStarted).toBeGreaterThan(0));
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
  it("clamps the volume to the audio element's range", async () => {
    await playSoundFile("/a.mp3", 140);
    await playSoundFile("/b.mp3", -5);
    await playSoundFile("/c.mp3", 0);
    expect(constructed).toHaveBeenCalledTimes(1);

    expect(played.map((entry) => entry.volume)).toEqual([1]);
  });
});
