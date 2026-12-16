import type { NotificationSoundLibrary } from "../gen/NotificationSoundLibrary.ts";
import type { Settings } from "../gen/Settings.ts";
import { applyAccountAppearance } from "../lib/appearance.ts";
import { compareSnapshots, type SnapshotVersion } from "../store/snapshot-order.ts";
import { mutations, store } from "../store/store.ts";

interface PlaybackWatermark {
  readonly viewer: number;
  readonly version: SnapshotVersion;
  readonly messageSoundUrl: string | null;
  readonly messageSoundVolume: number;
}

let latestSettings: Settings | null = null;

let latestPlayback: PlaybackWatermark | null = null;

let epoch = 0;

export function settingsEpoch(): number {
  return epoch;
}

/** A server restart can restore older revisions; responses already in flight belong to its predecessor. */
export function beginSettingsEpoch(): void {
  epoch += 1;
  latestSettings = null;
  latestPlayback = null;
  store.setState((state) => ({
    me:
      state.me === null
        ? null
        : {
            ...state.me,
            preferences: { ...state.me.preferences, settingsRevision: 0 },
          },
  }));
}

// A library response covers only these two fields. Keep the full snapshot's own version.
function withPlayback(settings: Settings, playback: PlaybackWatermark): Settings {
  const { messageSoundUrl, messageSoundVolume } = playback;

  return {
    ...settings,
    notifications: { ...settings.notifications, messageSoundUrl, messageSoundVolume },
  };
}

/** Settings pages and membership writes share the same server revision ordering. */
export function applySettingsSnapshot(next: Settings): Settings {
  const viewer = next.profile.userId;

  if (latestSettings?.profile.userId !== viewer || compareSnapshots(next, latestSettings) >= 0) {
    if (latestPlayback?.viewer !== viewer) latestPlayback = null;

    if (latestPlayback !== null && compareSnapshots(next, latestPlayback.version) < 0) {
      latestSettings = withPlayback(next, latestPlayback);
    } else {
      latestPlayback = {
        viewer,
        version: { revision: next.revision, evaluatedAt: next.evaluatedAt },
        messageSoundUrl: next.notifications.messageSoundUrl,
        messageSoundVolume: next.notifications.messageSoundVolume,
      };
      latestSettings = next;
    }

    const held = store.getState().me;

    if (held?.user.id === viewer && next.revision >= held.preferences.settingsRevision) {
      mutations.setMe({
        ...held,
        presenceSetting: next.status.presenceSetting,
        preferences: {
          ...held.preferences,
          settingsRevision: next.revision,
          theme: next.appearance.theme,
          textSize: next.appearance.textSize,
          appearancePreferences: next.appearance.appearancePreferences,
        },
      });
      applyAccountAppearance(next.appearance);
    }

    mutations.setNotificationPreferences(latestSettings.notifications, latestSettings.evaluatedAt);
  }

  return latestSettings;
}

export function settingsViewer(): number | undefined {
  return store.getState().me?.user.id ?? latestSettings?.profile.userId;
}

export function applyNotificationSoundLibraryPlayback(
  library: NotificationSoundLibrary,
  expectedViewer?: number,
): boolean {
  const viewer = expectedViewer ?? store.getState().me?.user.id;

  if (viewer === undefined) return false;

  if (latestPlayback?.viewer === viewer && compareSnapshots(library, latestPlayback.version) < 0)
    return false;

  const selected =
    library.selectedId === null
      ? undefined
      : library.sounds.find((sound) => sound.id === library.selectedId);

  const messageSoundUrl = selected?.audioUrl ?? null;
  const messageSoundVolume = selected?.volume ?? 100;
  latestPlayback = {
    viewer,
    version: { revision: library.revision, evaluatedAt: library.evaluatedAt },
    messageSoundUrl,
    messageSoundVolume,
  };
  mutations.setMessageSoundPlayback(messageSoundUrl, messageSoundVolume);

  if (latestSettings?.profile.userId === viewer) {
    latestSettings = withPlayback(latestSettings, latestPlayback);
  }

  return true;
}
