/**
 * The call's sounds, as the classic app makes them: the join blip (`incoming.mp3`, through the
 * same gates as every chat sound), the two-tone ring of an incoming huddle (440 + 480 Hz for a
 * second, every three seconds), and the hosts' raised-hand chime (660 then 880 Hz). The tones
 * are synthesized, so there is no asset to load. Autoplay policies suspend audio until the first
 * gesture: a ring waits for one instead of failing (the banner shows meanwhile).
 */
import type { Me } from "../../gen/Me.ts";
import { store } from "../../store/store.ts";
import { chime } from "./chime.ts";
import incomingUrl from "./sounds/incoming.mp3";

function minutesInZone(now: Date, zone: string): number | null {
  try {
    const parts = new Intl.DateTimeFormat("en-US", {
      timeZone: zone,
      hour: "numeric",
      minute: "numeric",
      hourCycle: "h23",
    }).formatToParts(now);

    const hour = Number(parts.find((part) => part.type === "hour")?.value);
    const minute = Number(parts.find((part) => part.type === "minute")?.value);

    return Number.isFinite(hour) && Number.isFinite(minute) ? hour * 60 + minute : null;
  } catch {
    return null;
  }
}

/**
 * Whether chat sounds are off right now: do-not-disturb, quiet hours (an empty window never
 * mutes; overnight windows wrap past midnight) or an out-of-office that silences notifications.
 */
export function soundsMuted(me: Me | null, now: Date): boolean {
  if (me === null) {
    return false;
  }

  const dnd = me.doNotDisturb;

  if (dnd.enabled && (dnd.until === null || Date.parse(dnd.until) > now.getTime())) {
    return true;
  }

  const away = me.outOfOffice;

  if (away !== null && !away.keepNotifications && Date.parse(away.until) > now.getTime()) {
    return true;
  }

  const quiet = me.quietHours;

  if (quiet === null || quiet.startMinute === quiet.endMinute) {
    return false;
  }

  const zone = me.preferences.timeZone ?? Intl.DateTimeFormat().resolvedOptions().timeZone;
  const minute = minutesInZone(now, zone);

  if (minute === null) {
    return false;
  }

  return quiet.startMinute < quiet.endMinute
    ? minute >= quiet.startMinute && minute < quiet.endMinute
    : minute >= quiet.startMinute || minute < quiet.endMinute;
}

/** The blip for someone joining the viewer's call. */
export function playJoinSound(): void {
  try {
    void new Audio(incomingUrl).play().catch(() => undefined);
  } catch {
    // No audio element support: the toast still says it.
  }
}

let context: AudioContext | null = null;

function audioContext(): AudioContext | null {
  if (globalThis.AudioContext === undefined) {
    return null;
  }

  try {
    context ??= new AudioContext();
  } catch {
    return null;
  }

  return context;
}

/** One envelope-shaped sine tone into `destination`. */
function tone(
  audio: AudioContext,
  destination: AudioNode,
  frequency: number,
  at: number,
  length: number,
  peak: number,
): void {
  const oscillator = audio.createOscillator();
  const envelope = audio.createGain();

  oscillator.type = "sine";
  oscillator.frequency.value = frequency;
  envelope.gain.setValueAtTime(0, at);
  envelope.gain.linearRampToValueAtTime(peak, at + Math.min(0.05, length / 6));
  envelope.gain.setValueAtTime(peak, at + length * 0.9);
  envelope.gain.linearRampToValueAtTime(0, at + length);
  oscillator.connect(envelope);
  envelope.connect(destination);
  oscillator.start(at);
  oscillator.stop(at + length + 0.05);
}

/** The raised-hand chime for hosts. */
export function playHandChime(): void {
  const audio = audioContext();

  if (audio === null) {
    return;
  }

  const play = () => {
    const at = audio.currentTime;

    tone(audio, audio.destination, 660, at, 0.12, 0.12);
    tone(audio, audio.destination, 880, at + 0.12, 0.12, 0.12);
  };

  if (audio.state === "suspended") {
    void audio
      .resume()
      .then(play)
      .catch(() => undefined);

    return;
  }

  play();
}

const CHIME_LATE_MS = 1000;

/** The person's chosen sound at its own volume, or the built-in chime at the chime's. */
export function playMessageChime(): void {
  const preferences = store.getState().sidebar.notificationPreferences;
  const url = preferences?.messageSoundUrl ?? null;

  if (preferences?.messageSound === false) return;

  if (url === null) {
    playBuiltInChime(preferences?.messageChimeVolume);

    return;
  }

  if ((preferences?.messageSoundVolume ?? 100) <= 0) return;

  // Both the download and play() can settle after a mute or a change of sound.
  const current = () => {
    const latest = store.getState().sidebar.notificationPreferences;

    return latest?.messageSound &&
      latest.messageSoundUrl === url &&
      (latest.messageSoundVolume ?? 100) > 0
      ? latest
      : null;
  };

  playCached(url, () => {
    const latest = current();

    return latest === null ? 0 : (latest.messageSoundVolume ?? 100);
  }).catch(() => {
    const latest = current();

    if (latest !== null) playBuiltInChime(latest.messageChimeVolume);
  });
}

interface CacheEntry {
  readonly objectUrl: Promise<string>;
  resolvedUrl: string | null;
  refs: number;
  evicted: boolean;
}

const MAX_CACHED_SOUNDS = 4;

const sounds = new Map<string, CacheEntry>();

function revokeIfUnused(entry: CacheEntry): void {
  if (entry.evicted && entry.refs === 0 && entry.resolvedUrl !== null) {
    URL.revokeObjectURL(entry.resolvedUrl);
    entry.resolvedUrl = null;
  }
}

function evict(url: string, entry: CacheEntry): void {
  sounds.delete(url);
  entry.evicted = true;
  revokeIfUnused(entry);
}

export function clearSoundCache(): void {
  for (const [url, entry] of sounds) evict(url, entry);
}

async function download(url: string): Promise<string> {
  const response = await fetch(url);

  if (!response.ok) throw new Error("Couldn't load the sound.");

  return URL.createObjectURL(await response.blob());
}

// Private audio is served with no-store. Share in-flight downloads and keep the selected sound
// even when previewing more than a cache's worth of other sounds.
function acquire(url: string): CacheEntry {
  const held = sounds.get(url);
  const entry = held ?? { objectUrl: download(url), resolvedUrl: null, refs: 0, evicted: false };

  entry.refs += 1;

  if (held === undefined) {
    entry.objectUrl.then(
      (source) => {
        entry.resolvedUrl = source;
        revokeIfUnused(entry);
      },
      () => {
        if (sounds.get(url) === entry) sounds.delete(url);
      },
    );
  }

  sounds.delete(url);
  sounds.set(url, entry);

  if (sounds.size > MAX_CACHED_SOUNDS) {
    const selected = store.getState().sidebar.notificationPreferences?.messageSoundUrl;

    for (const [key, oldest] of sounds) {
      if (key === selected) continue;
      evict(key, oldest);
      break;
    }
  }

  return entry;
}

async function playCached(url: string, volume: () => number, signal?: AbortSignal): Promise<void> {
  const entry = acquire(url);
  let audio: HTMLAudioElement | undefined;
  let released = false;

  const finish = () => {
    if (released) return;
    released = true;
    signal?.removeEventListener("abort", stop);

    if (audio !== undefined) {
      audio.onended = null;
      audio.onerror = null;
    }

    entry.refs -= 1;
    revokeIfUnused(entry);
  };

  const stop = () => {
    audio?.pause();
    finish();
  };

  signal?.addEventListener("abort", stop, { once: true });

  try {
    const source = await entry.objectUrl;
    const level = volume();

    if (signal?.aborted || level <= 0) {
      finish();

      return;
    }

    audio = new Audio(source);
    audio.volume = Math.min(1, level / 100);
    audio.onended = finish;
    audio.onerror = finish;
    await audio.play();
  } catch (error) {
    finish();
    throw error;
  }
}

/** A preview can stop while the file loads or plays. */
export async function playSoundFile(
  url: string,
  volume: number,
  signal?: AbortSignal,
): Promise<void> {
  if (volume <= 0 || signal?.aborted) return;

  return playCached(url, () => volume, signal);
}

/** The synthesized two-note chime at `volume` percent, waiting briefly for a suspended context. */
export function playBuiltInChime(volume = 100, signal?: AbortSignal): void {
  const gain = Math.min(1, Math.max(0, volume / 100));

  if (gain <= 0 || signal?.aborted) return;

  const audio = audioContext();

  if (audio === null) {
    return;
  }

  if (audio.state !== "suspended") {
    chime(audio, audio.currentTime, gain, signal);

    return;
  }

  const asked = performance.now();

  void audio
    .resume()
    .then(() => {
      // A resume held until a later gesture would sound a stale chime then.
      if (performance.now() - asked < CHIME_LATE_MS) {
        chime(audio, audio.currentTime, gain, signal);
      }
    })
    .catch(() => undefined);
}

const RING_EVERY_MS = 3000;

/** An incoming call's ring: `start` until `stop`, waiting for a gesture if audio is locked. */
export class Ringer {
  #wanted = false;
  #timer: ReturnType<typeof setInterval> | null = null;
  #gain: GainNode | null = null;
  #unlock: (() => void) | null = null;

  start(): void {
    this.#wanted = true;

    if (this.#unlock === null) {
      this.#unlock = () => this.#ensure(false);
      window.addEventListener("pointerdown", this.#unlock);
      window.addEventListener("keydown", this.#unlock);
    }

    this.#ensure(false);
  }

  stop(): void {
    this.#wanted = false;

    if (this.#timer !== null) {
      clearInterval(this.#timer);
      this.#timer = null;
    }

    try {
      this.#gain?.disconnect();
    } catch {
      // Already gone; stopping the interval is what matters.
    }

    this.#gain = null;
    this.#dropUnlock();
  }

  #dropUnlock(): void {
    if (this.#unlock !== null) {
      window.removeEventListener("pointerdown", this.#unlock);
      window.removeEventListener("keydown", this.#unlock);
      this.#unlock = null;
    }
  }

  #ensure(retried: boolean): void {
    if (!this.#wanted || this.#timer !== null) {
      return;
    }

    const audio = audioContext();

    if (audio === null) {
      return;
    }

    if (audio.state === "suspended") {
      // One chained retry per gesture; the unlock listeners keep trying on later ones.
      if (!retried) {
        void audio
          .resume()
          .then(() => this.#ensure(true))
          .catch(() => undefined);
      }

      return;
    }

    const gain = audio.createGain();

    gain.gain.value = 0.12;
    gain.connect(audio.destination);

    const ring = () => {
      if (!this.#wanted) {
        return;
      }

      const at = audio.currentTime;

      tone(audio, gain, 440, at, 1, 1);
      tone(audio, gain, 480, at, 1, 1);
    };

    ring();
    this.#gain = gain;
    this.#timer = setInterval(ring, RING_EVERY_MS);
    this.#dropUnlock();
  }
}
