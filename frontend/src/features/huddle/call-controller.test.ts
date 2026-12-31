import * as LiveKit from "livekit-client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { meFixture } from "../../api/testing.ts";
import type { HuddleCredentials } from "../../gen/HuddleCredentials.ts";
import { mutations, store } from "../../store/store.ts";
import { ActionError } from "../../sync/run.ts";
import { toastSnapshot } from "../../ui/toast-store.ts";
import {
  ACTIVITY_INTERVAL_MS,
  AUTH_CHECK_INTERVAL_MS,
  CallController,
  type CallEnvironment,
  endCallOnAccountChange,
  SERVER_MUTED_NOTICE,
  STATS_INTERVAL_MS,
} from "./call-controller.ts";
import { callStore, initialCallState } from "./call-store.ts";
import { EMPTY_DEVICE_LISTS } from "./engine/devices.ts";
import { FakeTransport } from "./engine/fake.ts";
import { liveKitTransport } from "./engine/livekit.ts";
import { loadCameraQuality, loadDevicePreferences } from "./engine/preferences.ts";
import { installVideoMedia, VideoMediaStub } from "./engine/sdk-testing.ts";
import type { DisconnectReason } from "./engine/transport.ts";
import { listenForNetworkChanges } from "./huddle-root.tsx";

const ROOM = 8;

const OTHER_ROOM = 9;

function credentials(roomId: number, canPublish = true): HuddleCredentials {
  return {
    url: "mock://livekit",
    token: JSON.stringify({ identity: `viewer-${roomId}`, userId: 7, canPublish, simulate: false }),
    identity: `viewer-${roomId}`,
    grantId: roomId * 10,
    roomId,
    roomName: `Room ${roomId}`,
    canPublish,
    audioBitrateTarget: 48_000,
  };
}

interface Harness {
  readonly env: CallEnvironment;
  readonly controller: CallController;
  readonly transports: FakeTransport[];
  readonly calls: string[];
  readonly grants: { canPublish: boolean };
}

function harness(overrides: Partial<CallEnvironment> = {}): Harness {
  const transports: FakeTransport[] = [];
  const calls: string[] = [];
  const grants = { canPublish: true };

  const env: CallEnvironment = {
    join: async (roomId) => {
      calls.push(`join ${roomId}`);

      return credentials(roomId, grants.canPublish);
    },
    leave: async (roomId) => {
      calls.push(`leave ${roomId}`);
    },
    leaveOnUnload: (roomId) => {
      calls.push(`leave-on-unload ${roomId}`);
    },
    check: async () => undefined,
    activity: async () => undefined,
    startStream: async () => {
      throw new Error("not used");
    },
    stopStream: async () => undefined,
    stopStreamOnUnload: () => undefined,
    preload: async () => undefined,
    transport: async (_url, roomId) => {
      const transport = new FakeTransport(roomId);

      transports.push(transport);

      return transport;
    },
    shouldCheckDevices: async () => false,
    getUserMedia: async () => {
      throw new Error("no devices in tests");
    },
    listDevices: async () => EMPTY_DEVICE_LISTS,
    holdRoom: (roomId) => {
      calls.push(`hold ${roomId}`);
    },
    releaseRoom: (roomId) => {
      calls.push(`release ${roomId}`);
    },
    opensCallView: () => true,
    ...overrides,
  };

  return { env, controller: new CallController(env), transports, calls, grants };
}

/** Lets pending promises run (only intervals are faked, so a timeout still fires). */
function settle(): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, 0);
  });
}

function key(type: "keydown" | "keyup", init: KeyboardEventInit): KeyboardEvent {
  return new KeyboardEvent(type, { cancelable: true, ...init });
}

function pushToTalk(enabled: boolean): void {
  store.setState({
    me: {
      ...meFixture,
      preferences: {
        ...meFixture.preferences,
        voiceMode: enabled ? "push_to_talk" : "voice_activity",
      },
    },
  });
}

beforeEach(() => {
  callStore.setState(initialCallState, true);
  mutations.reset();
  pushToTalk(false);
  localStorage.clear();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("connection details sampling", () => {
  it("stops sampling and discards pending results when Call settings closes", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    const { controller, transports } = harness();
    await controller.join(ROOM, "Lounge", null);
    const transport = transports[0];

    if (transport === undefined) throw new Error("no transport");
    const pending = Promise.withResolvers<Awaited<ReturnType<FakeTransport["sampleStats"]>>>();
    const sample = vi.spyOn(transport, "sampleStats");
    const fresh = await transport.sampleStats(true);
    sample.mockClear().mockImplementationOnce(() => pending.promise);

    try {
      controller.toggleDevices();
      controller.toggleStats();
      expect(sample).toHaveBeenCalledExactlyOnceWith(true);
      controller.toggleDevices();
      expect(callStore.getState().statsOpen).toBe(false);
      await vi.advanceTimersByTimeAsync(STATS_INTERVAL_MS * 2);
      expect(sample).toHaveBeenCalledTimes(1);
      controller.toggleDevices();
      expect(callStore.getState().statsOpen).toBe(false);
      controller.toggleStats();
      await settle();
      expect(sample).toHaveBeenCalledTimes(2);
      expect(sample).toHaveBeenLastCalledWith(true);
      expect(callStore.getState().stats).toEqual(fresh);

      if (fresh === null) throw new Error("fake stats missing");
      pending.resolve({ ...fresh, rttMs: 999 });
      await settle();
      expect(callStore.getState().stats).toEqual(fresh);
      controller.toggleDevices();
      await vi.advanceTimersByTimeAsync(STATS_INTERVAL_MS * 2);
      expect(sample).toHaveBeenCalledTimes(2);
      expect(callStore.getState().stats).toBeNull();
    } finally {
      pending.resolve(fresh);
      sample.mockRestore();
      await controller.leave();
    }
  });

  it("samples active video tracks only while the details panel is open and visible", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
    const { controller, transports } = harness();
    await controller.join(ROOM, "Lounge", null);
    const transport = transports[0];

    if (transport === undefined) throw new Error("no fake transport");
    const sample = vi.spyOn(transport, "sampleStats");

    try {
      await controller.toggleCamera();
      await vi.advanceTimersByTimeAsync(STATS_INTERVAL_MS);
      expect(sample).toHaveBeenCalledTimes(0);
      controller.toggleStats();
      await settle();
      expect(sample).toHaveBeenCalledTimes(1);
      expect(sample).toHaveBeenLastCalledWith(true);
      expect(
        callStore.getState().stats?.videoTracks.map((track) => ({
          direction: track.direction,
          source: track.source,
          dimensions: track.layers.map((layer) => [
            layer.frameWidth,
            layer.frameHeight,
            layer.framesPerSecond,
          ]),
        })),
      ).toEqual([{ direction: "sending", source: "camera", dimensions: [[640, 360, 15]] }]);

      await vi.advanceTimersByTimeAsync(STATS_INTERVAL_MS);
      expect(sample).toHaveBeenCalledTimes(2);
      expect(sample).toHaveBeenLastCalledWith(false);
      visibility.mockReturnValue("hidden");
      await vi.advanceTimersByTimeAsync(STATS_INTERVAL_MS);
      expect(sample).toHaveBeenCalledTimes(2);
      visibility.mockReturnValue("visible");
      controller.toggleStats();
      await vi.advanceTimersByTimeAsync(STATS_INTERVAL_MS);
      expect(sample).toHaveBeenCalledTimes(2);

      controller.toggleStats();
      await settle();
      expect(sample).toHaveBeenCalledTimes(3);
      expect(sample).toHaveBeenLastCalledWith(true);
      await controller.leave();
      await vi.advanceTimersByTimeAsync(STATS_INTERVAL_MS);
      expect(sample).toHaveBeenCalledTimes(3);
    } finally {
      await controller.leave();
      sample.mockRestore();
      visibility.mockRestore();
    }
  });
});

describe("camera quality", () => {
  it("persists and displays the camera profile actually delivered", async () => {
    const { controller, transports } = harness();
    await controller.join(ROOM, "Lounge", null);
    const transport = transports[0];

    if (transport === undefined) throw new Error("transport missing");
    const applied = vi.spyOn(transport, "cameraQuality").mockReturnValue("1080p30");

    try {
      await controller.setCameraQuality("1080p60");
      expect(localStorage.getItem("campfire.huddle.cameraQuality")).toBe("1080p30");
      expect(callStore.getState().cameraQuality).toBe("1080p30");
    } finally {
      applied.mockRestore();
      await controller.leave();
    }
  });

  it("applies and remembers a quality while keeping the connected room and microphone mute", async () => {
    const { controller, transports, calls } = harness();
    await controller.join(ROOM, "Lounge", null);
    const transport = transports[0];

    if (transport === undefined) throw new Error("no fake transport");
    const apply = vi.spyOn(transport, "setCameraQuality");

    try {
      await controller.toggleCamera();
      await controller.toggleMute();
      const before = callStore.getState();

      await controller.setCameraQuality("1080p60");

      const after = callStore.getState();
      expect(apply).toHaveBeenCalledExactlyOnceWith("1080p60");
      expect(loadCameraQuality()).toBe("1080p60");
      expect(after.phase).toBe("connected");
      expect(after.roomId).toBe(ROOM);
      expect(after.identity).toBe(before.identity);
      expect(after.startedAt).toBe(before.startedAt);
      expect(after.snapshot.cameraEnabled).toBe(true);
      expect(after.snapshot.microphoneEnabled).toBe(false);
      expect(after.snapshot.participants[0]?.cameraId).toBe(
        before.snapshot.participants[0]?.cameraId,
      );
      expect(after.busy.camera).toBe(false);
      expect(calls.filter((call) => call.startsWith("join "))).toEqual([`join ${ROOM}`]);
      expect(calls).not.toContain(`leave ${ROOM}`);
    } finally {
      apply.mockRestore();
      await controller.leave();
    }
  });

  it("blocks overlapping camera toggles, device choices, and quality changes until applying finishes", async () => {
    const { controller, transports } = harness();
    await controller.join(ROOM, "Lounge", null);
    const transport = transports[0];

    if (transport === undefined) throw new Error("no fake transport");
    const pending = Promise.withResolvers<void>();
    const apply = vi.spyOn(transport, "setCameraQuality").mockImplementation(() => pending.promise);
    const toggle = vi.spyOn(transport, "setCamera");
    const switchDevice = vi.spyOn(transport, "switchDevice");

    try {
      const changing = controller.setCameraQuality("1080p60");
      expect(callStore.getState().busy.camera).toBe(true);

      await controller.toggleCamera();
      await controller.selectDevice("videoinput", "another-camera");
      await controller.setCameraQuality("720p30");

      expect(apply).toHaveBeenCalledExactlyOnceWith("1080p60");
      expect(toggle).not.toHaveBeenCalled();
      expect(switchDevice).not.toHaveBeenCalled();
      expect(loadDevicePreferences().videoinput).toBe("");
      expect(loadCameraQuality()).toBe("1080p60");

      pending.resolve();
      await changing;
      expect(callStore.getState().busy.camera).toBe(false);
      expect(callStore.getState().phase).toBe("connected");
    } finally {
      pending.resolve();
      apply.mockRestore();
      toggle.mockRestore();
      switchDevice.mockRestore();
      await controller.leave();
    }
  });

  it("reads native preview capabilities again when a different camera is selected", async () => {
    installVideoMedia();
    const fullHd = new VideoMediaStub();
    const hd = new VideoMediaStub();
    const hdCapabilities = { width: { max: 1280 }, height: { max: 720 }, frameRate: { max: 30 } };
    const fullHdRead = vi.spyOn(fullHd, "getCapabilities");
    const hdRead = vi.spyOn(hd, "getCapabilities").mockReturnValue(hdCapabilities);

    const streamFor = (track: VideoMediaStub): MediaStream => {
      const stream: unknown = Reflect.construct(MediaStream, [[track]]);

      if (!(stream instanceof MediaStream)) throw new Error("native preview stream required");

      return stream;
    };

    let next = streamFor(fullHd);

    const capture = vi.fn(async (constraints: MediaStreamConstraints) => {
      if (constraints.audio !== false) throw new Error("no microphone in preview test");

      return next;
    });

    const { controller } = harness({ shouldCheckDevices: async () => true, getUserMedia: capture });

    try {
      await controller.join(ROOM, "Lounge", null);
      await controller.selectDevice("videoinput", "full-hd-camera");

      expect(fullHdRead).toHaveBeenCalledOnce();
      expect(callStore.getState().cameraCapabilities).toEqual({
        width: { max: 1920 },
        height: { max: 1080 },
        frameRate: { max: 60 },
      });

      next = streamFor(hd);
      await controller.selectDevice("videoinput", "hd-camera");

      expect(hdRead).toHaveBeenCalledOnce();
      expect(callStore.getState().cameraCapabilities).toEqual(hdCapabilities);
      expect(fullHd.readyState).toBe("ended");
      expect(capture.mock.lastCall?.[0].video).toMatchObject({
        deviceId: { exact: "hd-camera" },
        width: { ideal: 1280 },
        height: { ideal: 720 },
        frameRate: { ideal: 30 },
      });
    } finally {
      await controller.leave();
      fullHdRead.mockRestore();
      hdRead.mockRestore();
      vi.unstubAllGlobals();
    }
  });
});

describe("joining", () => {
  it("connects, opens the microphone and holds the room's topic", async () => {
    const { controller, calls } = harness();

    await controller.join(ROOM, "Lounge", null);

    const state = callStore.getState();

    expect(state.phase).toBe("connected");
    expect(state.status).toBe("Huddle active");
    expect(state.roomName).toBe(`Room ${ROOM}`);
    expect(state.identity).toBe(`viewer-${ROOM}`);
    expect(state.snapshot.microphoneEnabled).toBe(true);
    expect(state.viewOpen).toBe(true);
    expect(calls).toEqual([`hold ${ROOM}`, `join ${ROOM}`]);

    await controller.leave();
  });

  it("hands the transport the grant's audio bitrate target", async () => {
    const { controller } = harness({
      join: async (roomId) => ({ ...credentials(roomId), audioBitrateTarget: 384_000 }),
    });

    await controller.join(ROOM, "Lounge", null);

    expect(window.__smartfireHuddle?.audioBitrate()).toBe(384_000);

    await controller.leave();
  });

  it("keeps the call view closed where joining shouldn't cover the conversation (a phone)", async () => {
    const { controller } = harness({ opensCallView: () => false });

    await controller.join(ROOM, "Lounge", null);

    expect(callStore.getState().phase).toBe("connected");
    expect(callStore.getState().viewOpen).toBe(false);

    // Joining the call you're in shows it: the bar's way back to the call view.
    await controller.join(ROOM, "Lounge", null);

    expect(callStore.getState().viewOpen).toBe(true);

    await controller.leave();
  });

  it("stops at the device check on a first join and connects on Join", async () => {
    const { controller, calls } = harness({ shouldCheckDevices: async () => true });

    await controller.join(ROOM, "Lounge", null);

    expect(callStore.getState().phase).toBe("prejoin");
    expect(calls).not.toContain(`join ${ROOM}`);

    // Nothing could be previewed here; Join stays off until a microphone works.
    await controller.confirmPrejoin();
    expect(callStore.getState().phase).toBe("prejoin");

    const prejoin = callStore.getState().prejoin;

    expect(prejoin).not.toBeNull();

    if (prejoin !== null) {
      callStore.setState({ prejoin: { ...prejoin, canJoin: true } });
    }

    await controller.confirmPrejoin();

    expect(callStore.getState().phase).toBe("connected");
    await controller.leave();
  });

  it("skips the device check for a stage listener", async () => {
    const { controller, grants } = harness({ shouldCheckDevices: async () => true });

    grants.canPublish = false;
    await controller.join(ROOM, "Town Hall", false);

    const state = callStore.getState();

    expect(state.phase).toBe("connected");
    expect(state.canPublish).toBe(false);
    expect(state.snapshot.microphoneEnabled).toBe(false);
    await controller.leave();
  });

  it("drops a join that a newer one overtook", async () => {
    let release: () => void = () => undefined;

    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });

    const requested: number[] = [];

    const { controller, transports } = harness({
      join: async (roomId) => {
        requested.push(roomId);

        if (roomId === ROOM) {
          await gate;
        }

        return credentials(roomId);
      },
    });

    const first = controller.join(ROOM, "Lounge", null);

    await vi.waitFor(() => expect(requested).toEqual([ROOM]));
    await controller.join(OTHER_ROOM, "Other", null);
    release();
    await first;

    expect(callStore.getState().roomId).toBe(OTHER_ROOM);
    expect(callStore.getState().phase).toBe("connected");
    // The overtaken join never built a transport.
    expect(transports).toHaveLength(1);
    await controller.leave();
  });

  it("joining the call it's already in only opens the view", async () => {
    const { controller, calls } = harness();

    await controller.join(ROOM, "Lounge", null);
    controller.setViewOpen(false);
    await controller.join(ROOM, "Lounge", null);

    expect(callStore.getState().viewOpen).toBe(true);
    expect(calls.filter((call) => call.startsWith("join"))).toHaveLength(1);
    await controller.leave();
  });

  it("explains that a stage is full without starting a transport", async () => {
    const { controller, transports } = harness({
      join: async () => {
        throw new ActionError("StageAudienceFull", "This stage is full");
      },
    });

    await controller.join(ROOM, "Town Hall", false);
    expect(callStore.getState().phase).toBe("failed");
    expect(callStore.getState().notice).toBe("This stage is full. Try again when someone leaves.");
    expect(transports).toHaveLength(0);
  });

  it("explains that a voice room is full without starting a transport", async () => {
    const { controller, transports } = harness({
      join: async () => {
        throw new ActionError("HuddleRoomFull", "This voice room is full");
      },
    });

    await controller.join(ROOM, "Lounge", null);
    expect(callStore.getState().phase).toBe("failed");
    expect(callStore.getState().notice).toBe(
      "This voice room is full. Try again when someone leaves.",
    );
    expect(transports).toHaveLength(0);
  });

  it("says why a join failed", async () => {
    const { controller } = harness({
      join: async () => {
        throw new ActionError("NotFound", "Not found");
      },
    });

    await controller.join(ROOM, "Lounge", null);

    const state = callStore.getState();

    expect(state.phase).toBe("failed");
    expect(state.failureTitle).toBe("Couldn’t join huddle");
    expect(state.notice).not.toBeNull();
  });

  it("shows the same full-room message when the gateway refuses issued credentials", async () => {
    class RefusedRoom extends LiveKit.Room {
      override connect = async () => {
        throw LiveKit.ConnectionError.notAllowed("This voice room is full\n", 403);
      };

      override disconnect = async () => undefined;
    }

    const transport = liveKitTransport({ ...LiveKit, Room: RefusedRoom });
    const { controller, calls } = harness({ transport: async () => transport });
    await controller.join(ROOM, "Lounge", null);
    expect(calls).toContain(`join ${ROOM}`);
    expect(callStore.getState().phase).toBe("failed");
    expect(callStore.getState().notice).toBe(
      "This voice room is full. Try again when someone leaves.",
    );
  });
});

describe("leaving", () => {
  it("disconnects, reports the leave and releases the topic", async () => {
    const { controller, calls } = harness();

    await controller.join(ROOM, "Lounge", null);
    await controller.leave();

    expect(callStore.getState().phase).toBe("idle");
    expect(callStore.getState().roomId).toBeNull();
    expect(calls.slice(-2)).toEqual([`leave ${ROOM}`, `release ${ROOM}`]);
  });

  it("moves the topic hold when switching rooms", async () => {
    const { controller, calls } = harness();

    await controller.join(ROOM, "Lounge", null);
    await controller.join(OTHER_ROOM, "Other", null);

    expect(calls).toContain(`release ${ROOM}`);
    expect(calls.at(-2)).toBe(`hold ${OTHER_ROOM}`);
    await controller.leave();
  });

  it("ends without waiting when the page goes away", async () => {
    const { controller, calls } = harness();

    await controller.join(ROOM, "Lounge", null);
    controller.endForPageChange();

    expect(callStore.getState().phase).toBe("idle");
    expect(calls).toContain(`leave-on-unload ${ROOM}`);
    expect(calls.at(-1)).toBe(`release ${ROOM}`);
  });
});

describe("the connection", () => {
  it("counts down while reconnecting and recovers", async () => {
    const { controller } = harness();

    await controller.join(ROOM, "Lounge", null);
    window.__smartfireHuddle?.reconnecting();

    expect(callStore.getState().phase).toBe("reconnecting");
    expect(callStore.getState().reconnectSeconds).toBe(30);

    window.__smartfireHuddle?.reconnected();
    expect(callStore.getState().phase).toBe("connected");
    expect(callStore.getState().reconnectSeconds).toBeNull();
    await controller.leave();
  });

  it("can stop live media and use the mute shortcut while signaling reconnects", async () => {
    const { controller } = harness();
    await controller.join(ROOM, "Lounge", null);
    await controller.toggleCamera();
    await controller.toggleScreenShare();
    expect(callStore.getState().snapshot).toMatchObject({
      microphoneEnabled: true,
      cameraEnabled: true,
      screenSharing: true,
    });
    window.__smartfireHuddle?.reconnecting();
    await controller.toggleMute();
    await controller.toggleCamera();
    await controller.toggleScreenShare();
    expect(callStore.getState()).toMatchObject({
      phase: "reconnecting",
      recovering: false,
      snapshot: { microphoneEnabled: false, cameraEnabled: false, screenSharing: false },
    });
    const chord = key("keydown", { key: "M", ctrlKey: true, shiftKey: true });
    controller.keyDown(chord);
    expect(chord.defaultPrevented).toBe(true);
    await settle();
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(true);
    await controller.toggleDeafen();
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(false);
    await controller.leave();
  });

  it("can hold and release push-to-talk while signaling reconnects", async () => {
    pushToTalk(true);
    const { controller } = harness();
    await controller.join(ROOM, "Lounge", null);
    window.__smartfireHuddle?.reconnecting();
    controller.keyDown(key("keydown", { code: "Backquote" }));
    await settle();
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(true);
    controller.keyUp(key("keyup", { code: "Backquote" }));
    await settle();
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(false);
    await controller.leave();
  });

  it.each(["removed", "ended", "replaced"] satisfies DisconnectReason[])(
    "ends a %s call without automatically rejoining",
    async (reason) => {
      vi.useFakeTimers();
      const { controller, calls, env } = harness();
      await controller.join(ROOM, "Lounge", null);
      await controller.toggleDeafen();
      window.__smartfireHuddle?.disconnect(reason);
      expect(callStore.getState()).toMatchObject({ phase: "failed", failureTitle: "Huddle ended" });
      await vi.advanceTimersByTimeAsync(60_000);
      expect(calls).toEqual([`hold ${ROOM}`, `join ${ROOM}`]);
      const devices = vi.spyOn(env, "shouldCheckDevices");
      await controller.join(ROOM, "Lounge", null);
      expect(devices).toHaveBeenCalledOnce();
      expect(callStore.getState()).toMatchObject({
        deafened: false,
        snapshot: { microphoneEnabled: true },
      });
      await controller.leave();
    },
  );

  it.each([
    { lost: true, muted: false, deafened: false },
    { lost: true, muted: true, deafened: false },
    { lost: true, muted: true, deafened: true },
    { lost: false, muted: false, deafened: true },
    { lost: false, muted: true, deafened: false },
  ])("restores the caller's audio on a fresh connection %o", async ({ lost, muted, deafened }) => {
    vi.useFakeTimers();
    const { controller, calls, transports } = harness();
    await controller.join(ROOM, "Lounge", null);
    const { startedAt, roomName } = callStore.getState();

    if (muted) await controller.toggleMute();

    if (deafened) await controller.toggleDeafen();
    const microphone = vi.spyOn(FakeTransport.prototype, "setMicrophone");

    try {
      if (lost) {
        window.__smartfireHuddle?.disconnect("lost");
        expect(callStore.getState()).toMatchObject({
          phase: "reconnecting",
          roomId: ROOM,
          startedAt,
          roomName,
          deafened,
          reconnectSeconds: 30,
        });
        await vi.advanceTimersByTimeAsync(0);
      } else {
        await controller.reconnectNow();
      }

      expect(calls).toEqual([`hold ${ROOM}`, `join ${ROOM}`, `join ${ROOM}`]);
      expect(transports[0]?.snapshot().participants).toEqual([]);
      expect(transports[1]?.playbackVolume("other")).toBe(deafened ? 0 : 100);
      expect(microphone).toHaveBeenCalledExactlyOnceWith(!muted && !deafened);
      expect(callStore.getState()).toMatchObject({
        phase: "connected",
        roomId: ROOM,
        startedAt,
        roomName,
        deafened,
        reconnectSeconds: null,
      });

      if (deafened) await controller.toggleDeafen();
      expect(callStore.getState().snapshot.microphoneEnabled).toBe(!muted);
    } finally {
      microphone.mockRestore();
      await controller.leave();
    }
  });

  it("keeps a manual mute when a role change renews a publishing grant", async () => {
    const { controller } = harness();
    await controller.join(ROOM, "Lounge", null);
    await controller.toggleMute();
    await controller.roleChanged(ROOM, "speaker", false);
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(false);
    await controller.leave();
  });

  it("ends the call when the access check says the grant is gone", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });

    let allowed = true;

    const { controller, env } = harness({
      check: async () => {
        if (!allowed) {
          throw new ActionError("Forbidden", "Forbidden");
        }
      },
    });

    await controller.join(ROOM, "Lounge", null);
    await controller.toggleMute();
    allowed = false;
    await vi.advanceTimersByTimeAsync(AUTH_CHECK_INTERVAL_MS);
    await settle();

    expect(callStore.getState().phase).toBe("failed");
    expect(callStore.getState().notice).toBe("Your access to this room ended.");
    allowed = true;
    const devices = vi.spyOn(env, "shouldCheckDevices");
    await controller.join(ROOM, "Lounge", null);
    expect(devices).toHaveBeenCalledOnce();
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(true);
    await controller.leave();
  });

  it("keeps the call through a failed check that isn't a denial", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });

    const check = vi.fn(async () => {
      throw new ActionError("NetworkError", "offline");
    });

    const { controller } = harness({ check });

    await controller.join(ROOM, "Lounge", null);
    await vi.advanceTimersByTimeAsync(AUTH_CHECK_INTERVAL_MS);
    await settle();

    expect(check).toHaveBeenCalledTimes(2);
    expect(callStore.getState().phase).toBe("connected");
    await controller.leave();
  });
});

describe("lost connection recovery", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  it.each([
    ["Forbidden", "You no longer have access to this room."],
    ["Unauthorized", "Your sign-in expired. Sign in again to join a huddle."],
    ["NotFound", "You no longer have access to this room."],
    ["HuddleRoomFull", "This voice room is full. Try again when someone leaves."],
    ["StageAudienceFull", "This stage is full. Try again when someone leaves."],
    ["Conflict", "The huddle could not connect. Check your connection and try again."],
    ["Validation", "The huddle could not connect. Check your connection and try again."],
  ])("stops on %s and shows the join error", async (tag, message) => {
    const { controller, env } = harness();
    await controller.join(ROOM, "Lounge", null);
    const join = vi.spyOn(env, "join").mockRejectedValue(new ActionError(tag, message));
    window.__smartfireHuddle?.disconnect("lost");
    await vi.advanceTimersByTimeAsync(0);
    expect(callStore.getState()).toMatchObject({ phase: "failed", notice: message });
    await vi.advanceTimersByTimeAsync(60_000);
    expect(join).toHaveBeenCalledExactlyOnceWith(ROOM);
    await controller.leave();
  });

  it("backs off across HTTP and transport failures without flashing another phase", async () => {
    const { controller, env, transports } = harness();
    await controller.join(ROOM, "Lounge", null);
    await controller.toggleMute();
    const join = vi.spyOn(env, "join").mockRejectedValueOnce(new ActionError("Unavailable", "503"));
    const broken = new FakeTransport(ROOM);
    const disconnect = vi.spyOn(broken, "disconnect");
    vi.spyOn(broken, "connect").mockRejectedValue(new Error("timeout"));
    vi.spyOn(env, "transport").mockResolvedValueOnce(broken);
    const phases: string[] = [];

    const stop = callStore.subscribe((state, previous) => {
      if (state.phase !== previous.phase) phases.push(state.phase);
    });

    try {
      window.__smartfireHuddle?.disconnect("lost");
      await vi.advanceTimersByTimeAsync(999);
      expect(join).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(1);
      expect(disconnect).toHaveBeenCalledOnce();
      await vi.advanceTimersByTimeAsync(1999);
      expect(join).toHaveBeenCalledTimes(2);
      await vi.advanceTimersByTimeAsync(1);
      expect(join).toHaveBeenCalledTimes(3);
      expect(phases).toEqual(["reconnecting", "connected"]);
      expect(transports[1]?.snapshot().microphoneEnabled).toBe(false);
    } finally {
      stop();
      await controller.leave();
    }
  });

  it("bounds hung token requests at 20 seconds and the whole recovery at one minute", async () => {
    const { controller, env, transports } = harness();
    await controller.join(ROOM, "Lounge", null);
    await controller.toggleMute();
    const pending = Promise.withResolvers<HuddleCredentials>();

    const join = vi
      .spyOn(env, "join")
      .mockRejectedValueOnce(new Error("offline"))
      .mockReturnValue(pending.promise);

    window.__smartfireHuddle?.disconnect("lost");
    await vi.advanceTimersByTimeAsync(59_999);
    expect(join).toHaveBeenCalledTimes(4);
    expect(callStore.getState().phase).toBe("reconnecting");
    await vi.advanceTimersByTimeAsync(1);
    expect(callStore.getState()).toMatchObject({
      phase: "failed",
      recovering: false,
      failureTitle: "Huddle ended",
      notice: "The connection dropped.",
    });
    pending.resolve(credentials(ROOM));
    await vi.advanceTimersByTimeAsync(0);
    expect(transports).toHaveLength(1);
    controller.retry();
    await vi.advanceTimersByTimeAsync(0);
    expect(callStore.getState().phase).toBe("connected");
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(false);
    await controller.leave();
  });

  it("disconnects an unfinished transport at the configured deadline", async () => {
    const { controller, env } = harness({ recoveryTimeoutMs: 1500 });
    await controller.join(ROOM, "Lounge", null);
    const pending = Promise.withResolvers<void>();
    const stalled = new FakeTransport(ROOM);
    const disconnect = vi.spyOn(stalled, "disconnect");
    vi.spyOn(stalled, "connect").mockReturnValue(pending.promise);
    vi.spyOn(env, "transport").mockResolvedValueOnce(stalled);
    window.__smartfireHuddle?.disconnect("lost");
    await vi.advanceTimersByTimeAsync(1500);
    expect(disconnect).toHaveBeenCalledOnce();
    pending.resolve();
    await vi.advanceTimersByTimeAsync(0);
    expect(callStore.getState().phase).toBe("failed");
    await controller.leave();
  });

  it("keeps one deadline when a failed LiveKit connect also emits disconnected", async () => {
    const { controller, env } = harness({ recoveryTimeoutMs: 1500 });
    await controller.join(ROOM, "Lounge", null);
    const join = vi.spyOn(env, "join");
    const broken = new FakeTransport(ROOM);
    const connect = broken.connect.bind(broken);
    vi.spyOn(broken, "connect").mockImplementation(async (...args) => {
      await connect(...args);
      window.__smartfireHuddle?.disconnect("lost");
      throw new Error("connection failed");
    });
    vi.spyOn(env, "transport").mockResolvedValueOnce(broken);
    join.mockResolvedValueOnce(credentials(ROOM)).mockRejectedValue(new Error("offline"));
    window.__smartfireHuddle?.disconnect("lost");
    await vi.advanceTimersByTimeAsync(999);
    expect(join).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(501);
    expect(join).toHaveBeenCalledTimes(2);
    expect(callStore.getState().phase).toBe("failed");
    await controller.leave();
  });

  it.each(["room", "role", "manual", "AFK"])(
    "supersedes pending recovery on a change of call or grant (%s)",
    async (change) => {
      const { controller, env } = harness();
      await controller.join(ROOM, "Lounge", null);
      await controller.toggleMute();
      const join = vi.spyOn(env, "join").mockRejectedValueOnce(new Error("offline"));
      window.__smartfireHuddle?.disconnect("lost");
      await vi.advanceTimersByTimeAsync(0);
      expect(join).toHaveBeenCalledOnce();

      if (change === "room") await controller.join(OTHER_ROOM, "Other", null);

      if (change === "role") await controller.roleChanged(ROOM, "speaker", false);

      if (change === "manual") await controller.reconnectNow();

      if (change === "AFK") {
        await controller.afkMoved({
          identity: `viewer-${ROOM}`,
          sourceRoomId: ROOM,
          roomId: OTHER_ROOM,
          roomName: "AFK",
          timeoutMinutes: 1,
        });
      }

      await vi.advanceTimersByTimeAsync(65_000);
      expect(join).toHaveBeenCalledTimes(2);
      expect(callStore.getState()).toMatchObject({
        phase: "connected",
        roomId: change === "room" || change === "AFK" ? OTHER_ROOM : ROOM,
        snapshot: { microphoneEnabled: change === "room" },
      });
      await controller.leave();
    },
  );

  it.each(["leave", "endForPageChange"] satisfies (keyof CallController)[])(
    "%s cancels a pending retry",
    async (end) => {
      const { controller, env } = harness();
      await controller.join(ROOM, "Lounge", null);
      const join = vi.spyOn(env, "join").mockRejectedValue(new Error("network"));
      window.__smartfireHuddle?.disconnect("lost");
      await vi.advanceTimersByTimeAsync(0);
      await controller[end]();
      expect(vi.getTimerCount()).toBe(0);
      controller.networkOnline();
      await vi.advanceTimersByTimeAsync(65_000);
      expect(join).toHaveBeenCalledOnce();
      expect(callStore.getState().phase).toBe("idle");
    },
  );

  it("waits offline without requesting credentials and wakes as soon as the network returns", async () => {
    const { controller, env } = harness();
    await controller.join(ROOM, "Lounge", null);
    const online = vi.spyOn(navigator, "onLine", "get").mockReturnValue(false);
    const join = vi.spyOn(env, "join");

    try {
      controller.networkOffline();
      window.__smartfireHuddle?.disconnect("lost");
      await vi.advanceTimersByTimeAsync(12_345);
      expect(join).not.toHaveBeenCalled();
      expect(callStore.getState().phase).toBe("reconnecting");
      online.mockReturnValue(true);
      controller.networkOnline();
      await vi.advanceTimersByTimeAsync(0);
      expect(join).toHaveBeenCalledExactlyOnceWith(ROOM);
      expect(callStore.getState().phase).toBe("connected");
    } finally {
      online.mockRestore();
      await controller.leave();
    }
  });

  it.each(["networkOnline", "networkChanged", "reconnectNow"] satisfies (keyof CallController)[])(
    "%s wakes backoff and supersedes a hung request without accepting its late denial",
    async (wake) => {
      const { controller, env } = harness();
      await controller.join(ROOM, "Lounge", null);
      const pending = Promise.withResolvers<HuddleCredentials>();

      const join = vi
        .spyOn(env, "join")
        .mockRejectedValueOnce(new Error("offline"))
        .mockReturnValueOnce(pending.promise);

      window.__smartfireHuddle?.disconnect("lost");
      await vi.advanceTimersByTimeAsync(0);
      void controller[wake]();
      await vi.advanceTimersByTimeAsync(0);
      expect(join).toHaveBeenCalledTimes(2);
      void controller[wake]();
      await vi.advanceTimersByTimeAsync(0);
      expect(join).toHaveBeenCalledTimes(3);
      expect(callStore.getState()).toMatchObject({ phase: "connected", recovering: false });
      pending.reject(new ActionError("Forbidden", "stale grant"));
      await vi.advanceTimersByTimeAsync(0);
      expect(callStore.getState().phase).toBe("connected");
      await controller.leave();
    },
  );

  it("visible wakes backoff without interrupting an in-flight recovery join", async () => {
    const { controller, env } = harness();
    await controller.join(ROOM, "Lounge", null);
    const pending = Promise.withResolvers<HuddleCredentials>();

    const join = vi
      .spyOn(env, "join")
      .mockRejectedValueOnce(new Error("offline"))
      .mockReturnValueOnce(pending.promise);

    window.__smartfireHuddle?.disconnect("lost");
    await vi.advanceTimersByTimeAsync(0);
    controller.visible();
    await vi.advanceTimersByTimeAsync(0);
    expect(join).toHaveBeenCalledTimes(2);

    controller.visible();
    await vi.advanceTimersByTimeAsync(0);
    expect(join).toHaveBeenCalledTimes(2);

    pending.resolve(credentials(ROOM));
    await vi.advanceTimersByTimeAsync(0);
    expect(callStore.getState()).toMatchObject({ phase: "connected", recovering: false });
    await controller.leave();
  });

  it("keeps mute and deafen across a failed retry when the next retry succeeds", async () => {
    const { controller, env } = harness({ recoveryTimeoutMs: 500 });
    await controller.join(ROOM, "Lounge", null);
    await controller.toggleMute();
    await controller.toggleDeafen();

    const join = vi
      .spyOn(env, "join")
      .mockRejectedValueOnce(new Error("offline"))
      .mockRejectedValueOnce(new Error("still offline"));

    window.__smartfireHuddle?.disconnect("lost");
    await vi.advanceTimersByTimeAsync(500);
    expect(callStore.getState().phase).toBe("failed");

    controller.retry();
    await vi.advanceTimersByTimeAsync(0);
    expect(callStore.getState().phase).toBe("failed");

    controller.retry();
    await vi.advanceTimersByTimeAsync(0);
    expect(join).toHaveBeenCalledTimes(3);
    expect(callStore.getState()).toMatchObject({
      phase: "connected",
      deafened: true,
      snapshot: { microphoneEnabled: false },
    });
    await controller.leave();
  });

  it.each(["manual", "role"])(
    "keeps the original deadline after a %s retry fails",
    async (change) => {
      const { controller, env } = harness({ recoveryTimeoutMs: 1500 });
      await controller.join(ROOM, "Lounge", null);
      const pending = Promise.withResolvers<HuddleCredentials>();

      const join = vi
        .spyOn(env, "join")
        .mockReturnValueOnce(pending.promise)
        .mockRejectedValue(new Error("offline"));

      window.__smartfireHuddle?.disconnect("lost");
      await vi.advanceTimersByTimeAsync(300);

      if (change === "manual") void controller.reconnectNow();
      else void controller.roleChanged(ROOM, "listener", false);
      await vi.advanceTimersByTimeAsync(0);
      expect(join).toHaveBeenCalledTimes(2);
      expect(callStore.getState()).toMatchObject({ phase: "reconnecting", recovering: true });
      await vi.advanceTimersByTimeAsync(1199);
      expect(join).toHaveBeenCalledTimes(3);
      expect(callStore.getState().phase).toBe("reconnecting");
      await vi.advanceTimersByTimeAsync(1);
      expect(callStore.getState()).toMatchObject({ phase: "failed", recovering: false });
      pending.resolve(credentials(ROOM));
      await vi.advanceTimersByTimeAsync(0);
      expect(callStore.getState().phase).toBe("failed");
      await controller.leave();
    },
  );

  it.each(["manual", "role"])("retries a transient %s rejoin during SDK resume", async (change) => {
    const { controller, env } = harness();
    await controller.join(ROOM, "Lounge", null);
    window.__smartfireHuddle?.reconnecting();
    const join = vi.spyOn(env, "join").mockRejectedValueOnce(new Error("offline"));

    if (change === "manual") void controller.reconnectNow();
    else void controller.roleChanged(ROOM, "speaker", false);
    await vi.advanceTimersByTimeAsync(999);
    expect(callStore.getState()).toMatchObject({ phase: "reconnecting", recovering: true });
    await vi.advanceTimersByTimeAsync(1);
    expect(join).toHaveBeenCalledTimes(2);
    expect(callStore.getState()).toMatchObject({ phase: "connected", recovering: false });
    await controller.leave();
  });

  it.each(["timeout", "network"])(
    "detaches an unfinished transport on %s and ignores its late result",
    async (event) => {
      const { controller, env } = harness({ recoveryAttemptTimeoutMs: 500 });
      await controller.join(ROOM, "Lounge", null);
      await controller.toggleMute();
      const join = vi.spyOn(env, "join");
      const pending = Promise.withResolvers<void>();
      const stalled = new FakeTransport(ROOM);
      const disconnect = vi.spyOn(stalled, "disconnect");
      const mic = vi.spyOn(stalled, "setMicrophone");
      const camera = vi.spyOn(stalled, "setCamera");
      const share = vi.spyOn(stalled, "setScreenShare");
      vi.spyOn(stalled, "connect").mockReturnValue(pending.promise);
      vi.spyOn(env, "transport").mockResolvedValueOnce(stalled);
      window.__smartfireHuddle?.disconnect("lost");
      await vi.advanceTimersByTimeAsync(499);
      expect(join).toHaveBeenCalledOnce();
      expect(callStore.getState().recovering).toBe(true);
      await controller.toggleMute();
      await controller.toggleCamera();
      await controller.toggleScreenShare();
      await controller.toggleDeafen();
      const chord = key("keydown", { key: "M", metaKey: true, shiftKey: true });
      controller.keyDown(chord);
      expect(chord.defaultPrevented).toBe(false);
      expect(callStore.getState().deafened).toBe(false);
      expect(camera).not.toHaveBeenCalled();
      expect(share).not.toHaveBeenCalled();

      if (event === "network") controller.networkChanged();
      await vi.advanceTimersByTimeAsync(event === "network" ? 0 : 1);
      expect(disconnect).toHaveBeenCalledOnce();
      expect(join).toHaveBeenCalledTimes(2);
      expect(callStore.getState().phase).toBe("connected");

      if (event === "network") pending.reject(new ActionError("Forbidden", "stale grant"));
      else pending.resolve();
      await vi.advanceTimersByTimeAsync(0);
      expect(disconnect).toHaveBeenCalledTimes(2);
      expect(mic).not.toHaveBeenCalled();
      expect(callStore.getState()).toMatchObject({
        phase: "connected",
        recovering: false,
        snapshot: { microphoneEnabled: false },
      });
      window.__smartfireHuddle?.reconnecting();
      expect(callStore.getState().phase).toBe("reconnecting");
      await controller.leave();
    },
  );

  it("disconnects a transport created after a new attempt has already joined", async () => {
    const { controller, env } = harness();
    await controller.join(ROOM, "Lounge", null);
    const pending = Promise.withResolvers<FakeTransport>();
    const stale = new FakeTransport(ROOM);
    const disconnect = vi.spyOn(stale, "disconnect");
    const connect = vi.spyOn(stale, "connect");
    vi.spyOn(env, "transport").mockReturnValueOnce(pending.promise);
    window.__smartfireHuddle?.disconnect("lost");
    await vi.advanceTimersByTimeAsync(0);
    controller.networkChanged();
    await vi.advanceTimersByTimeAsync(0);
    expect(callStore.getState().phase).toBe("connected");
    pending.resolve(stale);
    await vi.advanceTimersByTimeAsync(0);
    expect(disconnect).toHaveBeenCalledOnce();
    expect(connect).not.toHaveBeenCalled();
    window.__smartfireHuddle?.reconnecting();
    expect(callStore.getState().phase).toBe("reconnecting");
    await controller.leave();
  });

  it("cancels the in-flight attempt timeout as soon as the page closes", async () => {
    const { controller, env } = harness();
    await controller.join(ROOM, "Lounge", null);
    const pending = Promise.withResolvers<HuddleCredentials>();
    const join = vi.spyOn(env, "join").mockReturnValueOnce(pending.promise);
    window.__smartfireHuddle?.disconnect("lost");
    await vi.advanceTimersByTimeAsync(0);
    controller.endForPageChange();
    expect(vi.getTimerCount()).toBe(0);
    pending.resolve(credentials(ROOM));
    await vi.advanceTimersByTimeAsync(60_000);
    expect(join).toHaveBeenCalledOnce();
    expect(callStore.getState()).toMatchObject({ phase: "idle", recovering: false });
  });

  it("keeps camera and screen share when the SDK resumes within the online grace", async () => {
    const { controller, env } = harness({ onlineRejoinGraceMs: 500 });
    await controller.join(ROOM, "Lounge", null);
    await controller.toggleCamera();
    await controller.toggleScreenShare();
    const join = vi.spyOn(env, "join");
    controller.networkOffline();
    window.__smartfireHuddle?.reconnecting();
    controller.networkOnline();
    await vi.advanceTimersByTimeAsync(499);
    window.__smartfireHuddle?.reconnected();
    await vi.advanceTimersByTimeAsync(3_000);
    expect(join).not.toHaveBeenCalled();
    expect(callStore.getState()).toMatchObject({
      phase: "connected",
      snapshot: { cameraEnabled: true, screenSharing: true },
    });
    await controller.leave();
  });

  it.each(["reconnecting", "offline"])("rejoins a muted %s call on online", async (event) => {
    const { controller, env } = harness();
    await controller.join(ROOM, "Lounge", null);
    await controller.toggleMute();
    const join = vi.spyOn(env, "join");
    controller.networkOnline();
    await vi.advanceTimersByTimeAsync(0);
    expect(join).not.toHaveBeenCalled();

    if (event === "reconnecting") window.__smartfireHuddle?.reconnecting();
    else controller.networkOffline();
    controller.networkOnline();
    controller.networkOnline();
    await vi.advanceTimersByTimeAsync(2999);
    expect(join).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(join).toHaveBeenCalledExactlyOnceWith(ROOM);
    expect(callStore.getState().phase).toBe("connected");
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(false);
    await controller.leave();
  });

  it("ignores network quality changes on the same interface and unsubscribes on unmount", async () => {
    const { controller, env } = harness();
    await controller.join(ROOM, "Lounge", null);
    const join = vi.spyOn(env, "join");
    const connection = Object.assign(new EventTarget(), { type: "" });
    vi.stubGlobal("navigator", { connection, onLine: true });

    try {
      const stop = listenForNetworkChanges(controller);
      connection.type = "wifi";
      connection.dispatchEvent(new Event("change"));
      connection.dispatchEvent(new Event("change"));
      await vi.advanceTimersByTimeAsync(0);
      expect(join).not.toHaveBeenCalled();
      connection.type = "cellular";
      connection.dispatchEvent(new Event("change"));
      await vi.advanceTimersByTimeAsync(0);
      expect(join).toHaveBeenCalledTimes(1);
      window.__smartfireHuddle?.reconnecting();
      connection.dispatchEvent(new Event("change"));
      connection.type = "";
      connection.dispatchEvent(new Event("change"));
      await vi.advanceTimersByTimeAsync(0);
      expect(join).toHaveBeenCalledTimes(1);
      join.mockRejectedValueOnce(new Error("offline"));
      window.dispatchEvent(new Event("offline"));
      window.dispatchEvent(new Event("online"));
      await vi.advanceTimersByTimeAsync(3000);
      expect(join).toHaveBeenCalledTimes(2);
      expect(callStore.getState().recovering).toBe(true);

      // Same-interface jitter wakes backoff without cancelling a join already in flight.
      const pending = Promise.withResolvers<HuddleCredentials>();

      join.mockReturnValueOnce(pending.promise);
      connection.dispatchEvent(new Event("change"));
      await vi.advanceTimersByTimeAsync(0);
      expect(join).toHaveBeenCalledTimes(3);

      connection.dispatchEvent(new Event("change"));
      await vi.advanceTimersByTimeAsync(0);
      expect(join).toHaveBeenCalledTimes(3);

      pending.resolve(credentials(ROOM));
      await vi.advanceTimersByTimeAsync(0);
      expect(callStore.getState()).toMatchObject({ phase: "connected", recovering: false });
      stop();
      connection.type = "wifi";
      connection.dispatchEvent(new Event("change"));
      window.dispatchEvent(new Event("offline"));
      window.dispatchEvent(new Event("online"));
      await vi.advanceTimersByTimeAsync(3000);
      expect(join).toHaveBeenCalledTimes(3);
    } finally {
      vi.unstubAllGlobals();
      await controller.leave();
    }
  });
});

describe("another account answering the page", () => {
  it("drops a join whose credentials land after the account changed, before LiveKit", async () => {
    const connect = vi.spyOn(FakeTransport.prototype, "connect");
    const held = Promise.withResolvers<HuddleCredentials>();
    const { controller, transports } = harness({ join: () => held.promise });
    const stop = endCallOnAccountChange(controller);

    const joining = controller.join(ROOM, "Lounge", null);

    await settle();
    expect(callStore.getState().phase).toBe("connecting");

    mutations.markAccountChanged();
    held.resolve(credentials(ROOM));
    await joining;
    await settle();

    expect(connect).not.toHaveBeenCalled();
    expect(transports).toHaveLength(0);
    expect(callStore.getState().phase).toBe("idle");
    expect(callStore.getState().identity).toBeNull();
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(false);
    stop();
    connect.mockRestore();
  });

  it("never reaches LiveKit when the change lands while the transport loads", async () => {
    const connect = vi.spyOn(FakeTransport.prototype, "connect");

    const { controller, transports } = harness({
      transport: async (_url, roomId) => {
        // No hook ends this controller, so only the check right before `connect` stands.
        mutations.markAccountChanged();

        const transport = new FakeTransport(roomId);

        transports.push(transport);

        return transport;
      },
    });

    await controller.join(ROOM, "Lounge", null);

    expect(transports).toHaveLength(1);
    expect(connect).not.toHaveBeenCalled();
    connect.mockRestore();
  });

  it("starts no call once the account changed", async () => {
    const { controller, calls } = harness();

    mutations.markAccountChanged();
    await controller.join(ROOM, "Lounge", null);

    expect(calls).toEqual([]);
  });

  it("ends a connected call: leaves LiveKit, closes the microphone, stops the checks", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });

    const check = vi.fn(async () => undefined);
    const { controller, transports, calls } = harness({ check });
    const stop = endCallOnAccountChange(controller);

    await controller.join(ROOM, "Lounge", null);
    await controller.toggleCamera();

    const [transport] = transports;

    if (transport === undefined) {
      throw new Error("no transport");
    }

    expect(callStore.getState().phase).toBe("connected");
    expect(transport.snapshot().microphoneEnabled).toBe(true);
    expect(transport.snapshot().cameraEnabled).toBe(true);

    const disconnect = vi.spyOn(transport, "disconnect");
    const checks = check.mock.calls.length;

    mutations.markAccountChanged();
    await settle();

    expect(disconnect).toHaveBeenCalledOnce();
    expect(transport.snapshot().participants).toEqual([]);
    expect(transport.snapshot().microphoneEnabled).toBe(false);
    expect(transport.snapshot().cameraEnabled).toBe(false);
    expect(callStore.getState().phase).toBe("idle");
    // The room's sync topic goes too. (The leave report itself meets the closed network gate.)
    expect(calls).toContain(`release ${ROOM}`);

    await vi.advanceTimersByTimeAsync(AUTH_CHECK_INTERVAL_MS * 2);
    await settle();

    expect(check).toHaveBeenCalledTimes(checks);
    stop();
  });
});

describe("the account-change hook", () => {
  it("stays single when its module is evaluated again", () => {
    const first = harness().controller;
    const second = harness().controller;
    const endFirst = vi.spyOn(first, "endForPageChange");
    const endSecond = vi.spyOn(second, "endForPageChange");
    const removeFirst = endCallOnAccountChange(first);
    const removeSecond = endCallOnAccountChange(second);

    // The replaced registration's removal leaves the live one alone.
    removeFirst();
    mutations.markAccountChanged();
    mutations.markAccountChanged();

    expect(endFirst).not.toHaveBeenCalled();
    expect(endSecond).toHaveBeenCalledOnce();
    removeSecond();
  });
});

describe("a role change", () => {
  it("rejoins for a fresh token and says a host muted them", async () => {
    const { controller, grants, calls } = harness();

    await controller.join(ROOM, "Lounge", null);
    grants.canPublish = false;
    await controller.roleChanged(ROOM, null, true);

    let state = callStore.getState();

    expect(calls.filter((call) => call.startsWith("join"))).toHaveLength(2);
    expect(state.phase).toBe("connected");
    expect(state.canPublish).toBe(false);
    expect(state.notice).toBe(SERVER_MUTED_NOTICE);

    grants.canPublish = true;
    await controller.roleChanged(ROOM, null, false);
    state = callStore.getState();

    expect(state.canPublish).toBe(true);
    expect(state.notice).toBeNull();
    await controller.leave();
  });

  it("ignores a change for a room it isn't in", async () => {
    const { controller, calls } = harness();

    await controller.join(ROOM, "Lounge", null);
    await controller.roleChanged(OTHER_ROOM, "listener", false);

    expect(calls.filter((call) => call.startsWith("join"))).toHaveLength(1);
    await controller.leave();
  });
});

describe("the microphone", () => {
  it("deafening closes the microphone and undeafening reopens it", async () => {
    const { controller } = harness();

    await controller.join(ROOM, "Lounge", null);
    await controller.toggleDeafen();

    expect(callStore.getState().deafened).toBe(true);
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(false);

    await controller.toggleDeafen();
    expect(callStore.getState().deafened).toBe(false);
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(true);
    await controller.leave();
  });

  it("unmuting while deafened undeafens", async () => {
    const { controller } = harness();

    await controller.join(ROOM, "Lounge", null);
    await controller.toggleMute();
    await controller.toggleDeafen();
    await controller.toggleMute();

    expect(callStore.getState().deafened).toBe(false);
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(true);
    await controller.leave();
  });

  it("Ctrl+Shift+M toggles the microphone", async () => {
    const { controller } = harness();

    await controller.join(ROOM, "Lounge", null);

    const event = key("keydown", { key: "M", ctrlKey: true, shiftKey: true });

    controller.keyDown(event);
    expect(event.defaultPrevented).toBe(true);
    await vi.waitFor(() => expect(callStore.getState().snapshot.microphoneEnabled).toBe(false));
    await controller.leave();
  });

  it("push-to-talk joins closed, opens while held and closes on release", async () => {
    pushToTalk(true);

    const { controller } = harness();

    await controller.join(ROOM, "Lounge", null);
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(false);

    controller.keyDown(key("keydown", { key: "`", code: "Backquote" }));
    await vi.waitFor(() => expect(callStore.getState().snapshot.microphoneEnabled).toBe(true));

    controller.keyUp(key("keyup", { key: "`", code: "Backquote" }));
    await vi.waitFor(() => expect(callStore.getState().snapshot.microphoneEnabled).toBe(false));
    await controller.leave();
  });

  it("push-to-talk matches the dead backtick by position and releases on blur", async () => {
    pushToTalk(true);

    const { controller } = harness();

    await controller.join(ROOM, "Lounge", null);
    controller.keyDown(key("keydown", { key: "Dead", code: "Backquote" }));
    await vi.waitFor(() => expect(callStore.getState().snapshot.microphoneEnabled).toBe(true));

    controller.blurred();
    await vi.waitFor(() => expect(callStore.getState().snapshot.microphoneEnabled).toBe(false));
    await controller.leave();
  });

  it("push-to-talk does nothing while deafened, typing or with a modifier", async () => {
    pushToTalk(true);

    const { controller } = harness();

    await controller.join(ROOM, "Lounge", null);

    const input = document.createElement("textarea");

    document.body.append(input);
    controller.keyDown(key("keydown", { key: "`", code: "Backquote", altKey: true }));

    const typed = key("keydown", { key: "`", code: "Backquote" });

    input.dispatchEvent(typed);
    controller.keyDown(typed);
    await controller.toggleDeafen();
    controller.keyDown(key("keydown", { key: "`", code: "Backquote" }));
    await Promise.resolve();

    expect(callStore.getState().snapshot.microphoneEnabled).toBe(false);
    input.remove();
    await controller.leave();
  });

  it("a microphone opened by hand stays open after a push-to-talk hold", async () => {
    pushToTalk(true);

    const { controller } = harness();

    await controller.join(ROOM, "Lounge", null);
    await controller.toggleMute();
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(true);

    controller.keyDown(key("keydown", { key: "`", code: "Backquote" }));
    controller.keyUp(key("keyup", { key: "`", code: "Backquote" }));
    await Promise.resolve();

    expect(callStore.getState().snapshot.microphoneEnabled).toBe(true);
    await controller.leave();
  });
});

describe("call state", () => {
  it("discards a pending stats result after closing and reopening connection details", async () => {
    const { controller, transports } = harness();
    await controller.join(ROOM, "Lounge", null);
    const transport = transports[0];

    if (transport === undefined) throw new Error("no transport");
    const old = Promise.withResolvers<Awaited<ReturnType<FakeTransport["sampleStats"]>>>();
    const fresh = Promise.withResolvers<Awaited<ReturnType<FakeTransport["sampleStats"]>>>();

    const read = vi
      .spyOn(transport, "sampleStats")
      .mockImplementationOnce(() => old.promise)
      .mockImplementationOnce(() => fresh.promise);

    const stats = {
      rttMs: 42,
      lossRatio: 0,
      jitterMs: 0,
      rxBps: null,
      txBps: null,
      relayed: false,
      videoTracks: [],
    };

    try {
      controller.toggleStats();
      controller.toggleStats();
      controller.toggleStats();
      old.resolve({ ...stats, rttMs: 999 });
      await settle();
      expect(callStore.getState().stats).toBeNull();
      fresh.resolve(stats);
      await settle();
      expect(callStore.getState().stats?.rttMs).toBe(42);
      expect(read).toHaveBeenCalledTimes(2);
    } finally {
      read.mockRestore();
      await controller.leave();
    }
  });

  it("keeps an already expanded share focused when delayed stage metadata arrives", async () => {
    const { controller, transports } = harness();
    await controller.join(ROOM, "Lounge", null);
    const transport = transports[0];

    if (transport === undefined) throw new Error("no transport");
    const original = transport.snapshot();
    let speaking = false;

    const snapshot = vi.spyOn(transport, "snapshot").mockImplementation(() => ({
      ...original,
      participants: [
        ...original.participants,
        {
          identity: "presenter",
          name: "Presenter",
          local: false,
          speaking,
          audioLevel: 0,
          microphoneMuted: false,
          quality: "good",
          cameraId: null,
          screenId: "screen",
        },
      ],
    }));

    const shown = vi.spyOn(transport, "showScreen");
    const preference = vi.spyOn(transport, "setViewerQuality");

    try {
      await transport.setMicrophone(false);
      controller.expand("screen");
      controller.screenShown("screen", true);
      shown.mockClear();
      store.setState({
        stages: {
          [ROOM]: {
            roomId: ROOM,
            audienceCount: 1,
            audienceBudget: 300,
            audienceAvailability: "open",
            members: [],
            live: {
              id: 41,
              membershipId: 42,
              userId: 42,
              identity: "presenter",
              quality: "1080p15",
              startedAt: "2026-10-12T12:00:00Z",
            },
          },
        },
      });
      speaking = true;
      await transport.setMicrophone(true);
      expect(callStore.getState().expandedVideoId).toBe("screen");
      expect(shown).toHaveBeenLastCalledWith("screen", true);
      expect(preference).not.toHaveBeenCalledWith("screen", "auto");

      controller.setViewerQuality("low");
      shown.mockClear();
      controller.screenShown("screen", true);
      expect(preference).toHaveBeenLastCalledWith("screen", "low");
      expect(shown).not.toHaveBeenCalled();
    } finally {
      snapshot.mockRestore();
      shown.mockRestore();
      preference.mockRestore();
      await controller.leave();
    }
  });

  it("a double click on Go live posts one stream", async () => {
    const started: number[] = [];

    const { controller, transports } = harness({
      startStream: async (roomId, quality) => {
        started.push(roomId);

        return {
          id: 41,
          membershipId: 70,
          userId: 7,
          identity: null,
          quality,
          startedAt: "2026-10-06T12:00:00.000Z",
        };
      },
    });

    await controller.join(ROOM, "Lounge", null);

    const [transport] = transports;

    if (transport === undefined) {
      throw new Error("no transport");
    }

    transport.captureScreen = async () => ({ id: 1 });
    transport.publishScreen = async () => undefined;

    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      // Only its presence matters: the fake transport captures the screen itself.
      value: { getDisplayMedia: () => undefined },
    });

    try {
      await Promise.all([controller.goLive(ROOM, "720p15"), controller.goLive(ROOM, "720p15")]);
    } finally {
      Reflect.deleteProperty(navigator, "mediaDevices");
    }

    expect(started).toEqual([ROOM]);
    expect(callStore.getState().streaming?.streamId).toBe(41);
    await controller.leave();
  });

  it("an ordinary share starts at the picked quality, 1080p15 until one is picked", async () => {
    localStorage.clear();

    const { controller, transports } = harness();

    await controller.join(ROOM, "Lounge", null);

    const [transport] = transports;

    if (transport === undefined) {
      throw new Error("no transport");
    }

    await controller.toggleScreenShare();
    expect(transport.screenQuality).toBe("1080p15");
    await controller.toggleScreenShare();

    controller.setShareQuality("1080p60");
    await controller.toggleScreenShare();
    expect(callStore.getState().snapshot.screenSharing).toBe(true);
    expect(transport.screenQuality).toBe("1080p60");
    await controller.leave();
    localStorage.clear();
  });

  it("an ordinary share uses the picked quality when storage writes fail", async () => {
    localStorage.clear();

    const { controller, transports } = harness();

    await controller.join(ROOM, "Lounge", null);

    const [transport] = transports;

    if (transport === undefined) {
      throw new Error("no transport");
    }

    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("quota exceeded", "QuotaExceededError");
    });

    try {
      controller.setShareQuality("1080p60");
    } finally {
      setItem.mockRestore();
    }

    await controller.toggleScreenShare();
    expect(callStore.getState().snapshot.screenSharing).toBe(true);
    expect(transport.screenQuality).toBe("1080p60");
    await controller.leave();
    localStorage.clear();
  });

  it("going live captures and publishes at the stream's quality", async () => {
    const { controller, transports } = harness({
      startStream: async (_roomId, quality) => ({
        id: 42,
        membershipId: 70,
        userId: 7,
        identity: null,
        quality,
        startedAt: "2026-10-06T12:00:00.000Z",
      }),
    });

    await controller.join(ROOM, "Lounge", null);

    const [transport] = transports;

    if (transport === undefined) {
      throw new Error("no transport");
    }

    const steps: string[] = [];
    const capture = transport.captureScreen.bind(transport);
    const publish = transport.publishScreen.bind(transport);

    transport.captureScreen = (quality) => {
      steps.push(`capture ${quality}`);

      return capture(quality);
    };

    transport.publishScreen = (captured, quality) => {
      steps.push(`publish ${quality}`);

      return publish(captured, quality);
    };

    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getDisplayMedia: () => undefined },
    });

    try {
      await controller.goLive(ROOM, "1080p60");
    } finally {
      Reflect.deleteProperty(navigator, "mediaDevices");
    }

    expect(steps).toEqual(["capture 1080p60", "publish 1080p60"]);
    expect(callStore.getState().streaming?.quality).toBe("1080p60");
    await controller.leave();
  });

  it("a toggle cut off by a reconnect doesn't leave its control busy", async () => {
    const { controller, transports } = harness();

    await controller.join(ROOM, "Lounge", null);

    const [first] = transports;

    if (first === undefined) {
      throw new Error("no transport");
    }

    let release: () => void = () => undefined;

    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });

    first.setCamera = async () => {
      await gate;
    };

    const toggling = controller.toggleCamera();

    expect(callStore.getState().busy.camera).toBe(true);

    await controller.reconnectNow();

    expect(callStore.getState().phase).toBe("connected");
    expect(callStore.getState().busy.camera).toBe(false);

    release();
    await toggling;

    expect(callStore.getState().busy.camera).toBe(false);
    await controller.leave();
  });

  it("switching calls reports leaving the old one", async () => {
    const { controller, calls } = harness();

    await controller.join(ROOM, "Lounge", null);
    await controller.join(OTHER_ROOM, "Other", null);

    expect(calls.indexOf(`leave ${ROOM}`)).toBeGreaterThan(-1);
    expect(calls.indexOf(`leave ${ROOM}`)).toBeLessThan(calls.indexOf(`join ${OTHER_ROOM}`));
    await controller.leave();
  });

  it("a page closed mid-connect still reports the leave", async () => {
    let release: () => void = () => undefined;

    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });

    const { controller, calls } = harness({
      join: async (roomId) => {
        await gate;

        return credentials(roomId);
      },
    });

    const joining = controller.join(ROOM, "Lounge", null);

    await vi.waitFor(() => expect(callStore.getState().phase).toBe("connecting"));
    controller.endForPageChange();
    release();
    await joining;

    expect(calls).toContain(`leave-on-unload ${ROOM}`);
    expect(callStore.getState().phase).toBe("idle");
  });

  it("keeps the people muted for me in the store", async () => {
    mutations.setHuddlePresence({
      roomId: ROOM,
      participants: [{ userId: 3, membershipId: 30, identities: ["maya-1"], serverMuted: false }],
      live: false,
    });

    const { controller } = harness();

    await controller.join(ROOM, "Lounge", null);
    controller.toggleParticipantMute(3);
    expect(callStore.getState().localMutes).toEqual([3]);

    await controller.leave();
    await controller.join(ROOM, "Lounge", null);
    controller.presenceChanged();
    // Remembered for the next call.
    expect(callStore.getState().localMutes).toEqual([3]);

    controller.toggleParticipantMute(3);
    expect(callStore.getState().localMutes).toEqual([]);
    await controller.leave();
  });

  it("starts the call timer on connect and keeps it through a rejoin", async () => {
    const { controller } = harness();

    await controller.join(ROOM, "Lounge", null);

    const startedAt = callStore.getState().startedAt;

    expect(startedAt).not.toBeNull();

    await controller.roleChanged(ROOM, "speaker", false);
    expect(callStore.getState().startedAt).toBe(startedAt);

    await controller.leave();
    expect(callStore.getState().startedAt).toBeNull();
  });

  it("a camera picked while the microphone prompt is open keeps the microphone's outcome", async () => {
    let refuse: () => void = () => undefined;

    const { controller } = harness({
      shouldCheckDevices: async () => true,
      getUserMedia: async (constraints) => {
        if (constraints.audio !== false) {
          await new Promise<void>((resolve) => {
            refuse = resolve;
          });
        }

        throw new Error("no device");
      },
    });

    void controller.join(ROOM, "Lounge", null);
    await vi.waitFor(() => expect(callStore.getState().phase).toBe("prejoin"));
    await settle();
    await controller.selectDevice("videoinput", "camera-1");
    refuse();

    await vi.waitFor(() =>
      expect(callStore.getState().prejoin?.error).toBe(
        "The microphone could not be started. Check your device and try again.",
      ),
    );
    expect(callStore.getState().prejoin?.retry).toBe(true);
    await controller.leave();
  });
});

describe("AFK activity and moves", () => {
  it.each([
    { manuallyUnmuted: false, removed: false },
    { manuallyUnmuted: true, removed: false },
    { manuallyUnmuted: false, removed: true },
    { manuallyUnmuted: true, removed: true },
  ])(
    "keeps push-to-talk release working across an AFK move: %o",
    async ({ manuallyUnmuted, removed }) => {
      pushToTalk(true);
      const { controller } = harness();

      try {
        await controller.join(ROOM, "Lounge", null);

        if (manuallyUnmuted) await controller.toggleMute();
        controller.keyDown(key("keydown", { key: "`", code: "Backquote" }));
        await vi.waitFor(() => expect(callStore.getState().snapshot.microphoneEnabled).toBe(true));
        const identity = callStore.getState().identity;

        if (identity === null) throw new Error("no identity");

        if (removed) {
          window.__smartfireHuddle?.disconnect("removed");
          await settle();
        }

        await controller.afkMoved({
          identity,
          sourceRoomId: ROOM,
          roomId: OTHER_ROOM,
          roomName: "AFK",
          timeoutMinutes: 1,
        });
        expect(callStore.getState().roomId).toBe(OTHER_ROOM);
        expect(callStore.getState().phase).toBe("connected");
        controller.keyUp(key("keyup", { key: "`", code: "Backquote" }));
        await vi.waitFor(() =>
          expect(callStore.getState().snapshot.microphoneEnabled).toBe(manuallyUnmuted),
        );

        for (const release of [
          () => controller.keyUp(key("keyup", { key: "`", code: "Backquote" })),
          () => controller.blurred(),
          () => controller.hidden(),
        ]) {
          controller.keyDown(key("keydown", { key: "`", code: "Backquote" }));
          await vi.waitFor(() =>
            expect(callStore.getState().snapshot.microphoneEnabled).toBe(true),
          );
          release();
          await vi.waitFor(() =>
            expect(callStore.getState().snapshot.microphoneEnabled).toBe(manuallyUnmuted),
          );
        }
      } finally {
        await controller.leave();
      }
    },
  );

  it("preserves manual unmute after removal unpublishes the microphone", async () => {
    const { controller, transports } = harness();

    try {
      await controller.join(ROOM, "Lounge", null);
      await controller.toggleMute();
      await controller.toggleMute();
      expect(callStore.getState().snapshot.microphoneEnabled).toBe(true);
      const identity = callStore.getState().identity;
      const source = transports[0];

      if (identity === null || source === undefined) throw new Error("no call");
      window.__smartfireHuddle?.disconnect("removed");
      await settle();
      expect(source.snapshot().microphoneEnabled).toBe(false);
      expect(callStore.getState().phase).toBe("failed");
      await controller.afkMoved({
        identity,
        sourceRoomId: ROOM,
        roomId: OTHER_ROOM,
        roomName: "AFK",
        timeoutMinutes: 1,
      });
      expect(callStore.getState().roomId).toBe(OTHER_ROOM);
      expect(callStore.getState().phase).toBe("connected");
      expect(callStore.getState().snapshot.microphoneEnabled).toBe(true);
    } finally {
      await controller.leave();
    }
  });

  it.each([false, true])(
    "keeps reporting activity after clock rollback (hidden=%s)",
    async (hidden) => {
      vi.useFakeTimers({ toFake: ["Date", "performance", "setInterval", "clearInterval"] });
      const activity = vi.fn(async () => undefined);
      const { controller, transports } = harness({ activity });
      await controller.join(ROOM, "Lounge", null);
      const transport = transports[0];

      if (transport === undefined) throw new Error("no transport");
      const original = transport.snapshot();

      const visibility = vi
        .spyOn(document, "visibilityState", "get")
        .mockReturnValue(hidden ? "hidden" : "visible");

      const snapshot = vi.spyOn(transport, "snapshot").mockReturnValue({
        ...original,
        participants: original.participants.map((person) => ({
          ...person,
          speaking: hidden && person.local,
        })),
      });

      try {
        if (hidden) await vi.advanceTimersByTimeAsync(200);
        else controller.activity();
        expect(activity).toHaveBeenCalledTimes(1);
        vi.setSystemTime(Date.now() - 3_600_000);
        await vi.advanceTimersByTimeAsync(60_000);
        controller.activity();
        expect(activity).toHaveBeenCalledTimes(hidden ? 7 : 2);
      } finally {
        visibility.mockRestore();
        snapshot.mockRestore();
        await controller.leave();
      }
    },
  );

  it.each([
    { muted: false, deafened: false, removed: false },
    { muted: true, deafened: false, removed: false },
    { muted: false, deafened: true, removed: false },
    { muted: true, deafened: true, removed: false },
    { muted: false, deafened: false, removed: true },
    { muted: true, deafened: false, removed: true },
    { muted: false, deafened: true, removed: true },
    { muted: true, deafened: true, removed: true },
  ])("preserves the caller's audio across a move: %o", async ({ muted, deafened, removed }) => {
    const { controller, transports, env } = harness();
    await controller.join(ROOM, "Lounge", null);

    if (muted) await controller.toggleMute();

    if (deafened) await controller.toggleDeafen();
    const microphones: boolean[] = [];
    const transportFor = env.transport;
    env.transport = async (url, roomId) => {
      const transport = await transportFor(url, roomId);
      const setMicrophone = transport.setMicrophone.bind(transport);
      vi.spyOn(transport, "setMicrophone").mockImplementation(async (enabled) => {
        microphones.push(enabled);
        await setMicrophone(enabled);
      });

      return transport;
    };

    const identity = callStore.getState().identity;

    if (identity === null) throw new Error("no identity");

    if (removed) {
      window.__smartfireHuddle?.disconnect("removed");
      await settle();
    }

    await controller.afkMoved({
      identity,
      sourceRoomId: ROOM,
      roomId: OTHER_ROOM,
      roomName: "AFK",
      timeoutMinutes: 1,
    });
    expect(callStore.getState().snapshot.microphoneEnabled).toBe(!muted && !deafened);
    expect(callStore.getState().deafened).toBe(deafened);
    expect(microphones).toEqual([!muted && !deafened]);
    const destination = transports[1];

    if (destination === undefined) throw new Error("no destination transport");
    expect(destination.playbackVolume("remote")).toBe(deafened ? 0 : 100);

    if (deafened) {
      await controller.toggleDeafen();
      expect(callStore.getState().snapshot.microphoneEnabled).toBe(!muted);
    }

    await controller.leave();
  });

  it("ignores a move as soon as Leave starts, before disconnection finishes", async () => {
    const { controller, calls, transports } = harness();
    await controller.join(ROOM, "Lounge", null);
    const identity = callStore.getState().identity;
    const source = transports[0];

    if (identity === null || source === undefined) throw new Error("no call");
    const disconnect = source.disconnect.bind(source);
    let finish = () => {};

    const pending = new Promise<void>((resolve) => {
      finish = resolve;
    });

    vi.spyOn(source, "disconnect").mockImplementation(async () => {
      await pending;
      await disconnect();
    });
    const leaving = controller.leave();
    await controller.afkMoved({
      identity,
      sourceRoomId: ROOM,
      roomId: OTHER_ROOM,
      roomName: "AFK",
      timeoutMinutes: 1,
    });
    finish();
    await leaving;
    expect(calls.filter((call) => call.startsWith("join"))).toEqual([`join ${ROOM}`]);
    expect(transports.every((transport) => transport.snapshot().participants.length === 0)).toBe(
      true,
    );
    expect(callStore.getState().phase).toBe("idle");
  });

  it("moves a muted caller without another device check", async () => {
    const { controller, env } = harness();
    await controller.join(ROOM, "Lounge", null);
    await controller.toggleMute();
    const identity = callStore.getState().identity;

    if (identity === null) throw new Error("no identity");
    env.shouldCheckDevices = async () => true;
    await controller.afkMoved({
      identity,
      sourceRoomId: ROOM,
      roomId: OTHER_ROOM,
      roomName: "AFK",
      timeoutMinutes: 1,
    });

    try {
      expect(callStore.getState().phase).toBe("connected");
      expect(callStore.getState().snapshot.microphoneEnabled).toBe(false);
    } finally {
      await controller.leave();
    }
  });

  it("ignores another tab's move after its own connection was replaced", async () => {
    const { controller, calls } = harness();
    await controller.join(ROOM, "Lounge", null);
    const identity = callStore.getState().identity;

    if (identity === null) throw new Error("no identity");
    window.__smartfireHuddle?.disconnect("replaced");
    await settle();
    expect(callStore.getState().phase).toBe("failed");
    await controller.afkMoved({
      identity,
      sourceRoomId: ROOM,
      roomId: OTHER_ROOM,
      roomName: "AFK",
      timeoutMinutes: 1,
    });
    expect(calls.filter((call) => call.startsWith("join"))).toEqual([`join ${ROOM}`]);
    expect(callStore.getState().phase).toBe("failed");
    await controller.leave();
  });

  it("throttles app interaction and records it while muted", async () => {
    vi.useFakeTimers({ toFake: ["Date", "performance", "setInterval", "clearInterval"] });
    const activity = vi.fn(async () => undefined);
    const { controller } = harness({ activity });
    controller.activity();
    expect(activity).not.toHaveBeenCalled();
    await controller.join(ROOM, "Lounge", null);
    await controller.toggleMute();
    controller.activity();
    controller.activity();
    expect(activity).toHaveBeenCalledExactlyOnceWith(ROOM, callStore.getState().identity);
    await vi.advanceTimersByTimeAsync(ACTIVITY_INTERVAL_MS - 1);
    controller.activity();
    expect(activity).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1);
    controller.activity();
    expect(activity).toHaveBeenCalledTimes(2);
    await controller.leave();
    controller.activity();
    expect(activity).toHaveBeenCalledTimes(2);
  });

  it("reports continuous unmuted local speech in a hidden tab, but no hidden interaction or silence", async () => {
    vi.useFakeTimers({ toFake: ["Date", "performance", "setInterval", "clearInterval"] });
    const activity = vi.fn(async () => undefined);
    const { controller, transports } = harness({ activity });
    await controller.join(ROOM, "Lounge", null);
    const transport = transports[0];

    if (transport === undefined) throw new Error("no transport");
    const original = transport.snapshot();

    const snapshot = vi.spyOn(transport, "snapshot").mockReturnValue({
      ...original,
      participants: original.participants.map((person) => ({ ...person, speaking: person.local })),
    });

    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");

    try {
      controller.activity();
      expect(activity).not.toHaveBeenCalled();
      await vi.advanceTimersByTimeAsync(200);
      expect(activity).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(ACTIVITY_INTERVAL_MS);
      expect(activity).toHaveBeenCalledTimes(2);
      snapshot.mockReturnValue({ ...original, microphoneEnabled: false });
      await vi.advanceTimersByTimeAsync(ACTIVITY_INTERVAL_MS * 2);
      controller.activity();
      expect(activity).toHaveBeenCalledTimes(2);
      snapshot.mockReturnValue(original);
      await vi.advanceTimersByTimeAsync(ACTIVITY_INTERVAL_MS);
      expect(activity).toHaveBeenCalledTimes(2);
    } finally {
      visibility.mockRestore();
      snapshot.mockRestore();
      await controller.leave();
    }
  });

  it("leaves the source, joins the AFK room and explains the move once", async () => {
    const { controller, calls } = harness();
    await controller.join(ROOM, "Lounge", null);
    const identity = callStore.getState().identity;

    if (identity === null) throw new Error("no identity");

    const moved = {
      identity,
      sourceRoomId: ROOM,
      roomId: OTHER_ROOM,
      roomName: "AFK",
      timeoutMinutes: 5,
    };

    const before = toastSnapshot().length;
    await controller.afkMoved(moved);
    expect(calls.indexOf(`leave ${ROOM}`)).toBeLessThan(calls.indexOf(`join ${OTHER_ROOM}`));
    expect(callStore.getState().roomId).toBe(OTHER_ROOM);
    expect(callStore.getState().phase).toBe("connected");
    expect(
      toastSnapshot()
        .slice(before)
        .map((toast) => toast.title),
    ).toEqual(["You were moved to AFK after 5 minutes of inactivity"]);
    await controller.afkMoved(moved);
    expect(calls.filter((call) => call === `join ${OTHER_ROOM}`)).toHaveLength(1);
    await controller.leave();
  });

  it("ignores another grant's move and a move replayed after leaving", async () => {
    const { controller, calls } = harness();
    await controller.join(ROOM, "Lounge", null);
    const identity = callStore.getState().identity;

    if (identity === null) throw new Error("no identity");

    const moved = {
      identity,
      sourceRoomId: ROOM,
      roomId: OTHER_ROOM,
      roomName: "AFK",
      timeoutMinutes: 1,
    };

    await controller.afkMoved({ ...moved, identity: "another-tab" });
    await controller.leave();
    await controller.afkMoved(moved);
    expect(calls.filter((call) => call.startsWith("join"))).toEqual([`join ${ROOM}`]);
  });

  it("follows a move even when the gateway disconnected the source first", async () => {
    const { controller, transports } = harness();
    await controller.join(ROOM, "Lounge", null);
    const identity = callStore.getState().identity;
    const transport = transports[0];

    if (identity === null || transport === undefined) throw new Error("no call");
    window.__smartfireHuddle?.disconnect("removed");
    await settle();
    expect(callStore.getState().phase).toBe("failed");
    await controller.afkMoved({
      identity,
      sourceRoomId: ROOM,
      roomId: OTHER_ROOM,
      roomName: "AFK",
      timeoutMinutes: 1,
    });
    expect(callStore.getState().phase).toBe("connected");
    expect(callStore.getState().roomId).toBe(OTHER_ROOM);
    await controller.leave();
  });
});
