/**
 * The call, as the classic `huddle_controller.js` runs it, minus the DOM: join (with the
 * first-join device check), connect, the 30-second reconnect countdown, leave, the role-change
 * rejoin, mute and push-to-talk, camera, screen share and Go live, device switching, noise
 * suppression, per-person volume, the 45-second access check, and the ends (pagehide, another
 * account, a revoked grant). An operation counter drops the results of anything a newer
 * action overtook. The media itself sits behind a `CallTransport`.
 */

import type { HuddleAfkMoved } from "../../gen/HuddleAfkMoved.ts";
import type { HuddleCredentials } from "../../gen/HuddleCredentials.ts";
import type { StageRole } from "../../gen/StageRole.ts";
import type { StageStream } from "../../gen/StageStream.ts";
import type { StreamQuality } from "../../gen/StreamQuality.ts";
import { PHONE_QUERY } from "../../lib/breakpoints.ts";
import { loadForUpdate } from "../../service-worker/update-required.ts";
import { onAccountChange, store } from "../../store/store.ts";
import { huddles } from "../../sync/huddles.ts";
import { ActionError } from "../../sync/run.ts";
import { toast } from "../../ui/toast-store.ts";
import {
  activePhase,
  type CallBusy,
  type CallPhase,
  type CallState,
  callStore,
  controlsLive,
  initialCallState,
  livePhase,
  type PrejoinState,
  streamVideoIdOf,
  userIdForIdentity,
} from "./call-store.ts";
import {
  type CameraQuality,
  cameraCaptureOptions,
  verifiedCameraCapture,
} from "./engine/camera-quality.ts";
import {
  canShareScreen,
  type DeviceLists,
  listDevices,
  type MediaDeviceOption,
  permissionDenied,
  shouldCheckDevices,
} from "./engine/devices.ts";
import { createLevelMeter, type LevelMeter } from "./engine/meter.ts";
import {
  type DevicePreferences,
  loadCameraQuality,
  loadDevicePreferences,
  loadNoiseSuppression,
  loadParticipantMuted,
  loadParticipantVolume,
  loadShareQuality,
  loadStreamQuality,
  storeCameraQuality,
  storeDevicePreference,
  storeNoiseSuppression,
  storeParticipantMuted,
  storeParticipantVolume,
  storeShareQuality,
  storeStreamQuality,
} from "./engine/preferences.ts";
import {
  type CallTransport,
  type DeviceKind,
  type DisconnectReason,
  EMPTY_SNAPSHOT,
  type NoiseOutcome,
  type TransportEvent,
  type ViewerQuality,
} from "./engine/transport.ts";

export const AUTH_CHECK_INTERVAL_MS = 45_000;

export const ACTIVITY_INTERVAL_MS = 10_000;

export const STATS_INTERVAL_MS = 2_000;

export const RECONNECT_COUNTDOWN_SECONDS = 30;

const ONLINE_REJOIN_GRACE_MS = 3_000;

const RECOVERY_ATTEMPT_TIMEOUT_MS = 20_000;

const METER_INTERVAL_MS = 100;

const SNAPSHOT_INTERVAL_MS = 200;

const STATUS_RESET_MS = 4_000;

export const SERVER_MUTED_NOTICE = "A host muted you";

export const MICROPHONE_RESTART_ERROR =
  "The microphone couldn’t be restarted. Check that it is still connected and try again.";

const SIGN_IN_EXPIRED = "Your sign-in expired. Sign in again to join a huddle.";

interface CallAudio {
  /** The caller's setting, excluding a temporary push-to-talk hold. */
  microphoneEnabled: boolean;
  deafened: boolean;
  microphoneBeforeDeafen: boolean;
}

/** Everything the controller reaches outside itself, so tests can stand in for it. */
export interface CallEnvironment {
  readonly recoveryTimeoutMs?: number;
  readonly recoveryAttemptTimeoutMs?: number;
  readonly onlineRejoinGraceMs?: number;
  join(roomId: number): Promise<HuddleCredentials>;
  leave(roomId: number): Promise<void>;
  leaveOnUnload(roomId: number): void;
  /** `GET /rooms/:id/huddle`: rejects with an `ActionError` once access ended. */
  check(roomId: number): Promise<void>;
  activity(roomId: number, identity: string): Promise<void>;
  startStream(roomId: number, quality: StreamQuality): Promise<StageStream>;
  stopStream(roomId: number, streamId: number | null): Promise<void>;
  stopStreamOnUnload(roomId: number, streamId: number | null): void;
  /** Starts loading the media layer while the credentials are requested. */
  preload(): Promise<void>;
  /** The transport for a set of credentials (`mock:` URLs get the fake). */
  transport(url: string, roomId: number): Promise<CallTransport>;
  shouldCheckDevices(): Promise<boolean>;
  getUserMedia(constraints: MediaStreamConstraints): Promise<MediaStream>;
  listDevices(): Promise<DeviceLists>;
  /** Keeps the room's sync topic subscribed for the call (stage roster, stream, notices). */
  holdRoom(roomId: number): void;
  releaseRoom(roomId: number): void;
  /**
   * Whether joining shows the call view straight away. A phone keeps the conversation and its
   * call bar; the full-screen view opens from the bar.
   */
  opensCallView(): boolean;
}

function isMock(url: string): boolean {
  return url.startsWith("mock:");
}

export const browserEnvironment: CallEnvironment = {
  join: (roomId) => huddles.join(roomId),
  leave: (roomId) => huddles.leave(roomId),
  leaveOnUnload: (roomId) => {
    huddles.leaveOnUnload(roomId);
  },
  check: async (roomId) => {
    await huddles.room(roomId);
  },
  activity: (roomId, identity) => huddles.activity(roomId, identity),
  startStream: (roomId, quality) => huddles.startStream(roomId, quality),
  stopStream: (roomId, streamId) => huddles.stopStream(roomId, streamId),
  stopStreamOnUnload: (roomId, streamId) => {
    huddles.stopStreamOnUnload(roomId, streamId);
  },
  preload: async () => {
    // The SDK is large; it loads alongside the credentials request, as the classic join did.
    await loadForUpdate(() => import("./engine/livekit.ts"))
      .then((module) => module.loadLiveKit())
      .catch(() => undefined);
  },
  transport: async (url, roomId) => {
    if (isMock(url)) {
      const { FakeTransport } = await loadForUpdate(() => import("./engine/fake.ts"));

      return new FakeTransport(roomId);
    }

    const { createLiveKitTransport } = await loadForUpdate(() => import("./engine/livekit.ts"));

    return createLiveKitTransport();
  },
  shouldCheckDevices,
  getUserMedia: (constraints) => navigator.mediaDevices.getUserMedia(constraints),
  listDevices,
  holdRoom: (roomId) => {
    huddles.holdRoom(roomId);
  },
  releaseRoom: (roomId) => {
    huddles.releaseRoom(roomId);
  },
  opensCallView: () => !window.matchMedia(PHONE_QUERY).matches,
};

/** The tag an `ActionError` carries (`NotFound`, `Forbidden`…), or `null` for other errors. */
function errorTag(error: Error): string | null {
  return error instanceof ActionError ? error.tag : null;
}

const DEVICE_KINDS: readonly DeviceKind[] = ["audioinput", "audiooutput", "videoinput"];

function joinErrorMessage(error: Error): string {
  if (permissionDenied(error)) {
    return "Microphone access was denied or cancelled. Allow microphone access and try again. You are not connected.";
  }

  switch (errorTag(error)) {
    case "Unauthorized":
      return SIGN_IN_EXPIRED;
    case "Forbidden":
    case "NotFound":
      return "You no longer have access to this room.";
    case "StageAudienceFull":
      return "This stage is full. Try again when someone leaves.";
    case "HuddleRoomFull":
      return "This voice room is full. Try again when someone leaves.";
    case "Unavailable":
      return "Huddles aren’t available on this server right now.";
    default:
      return "The huddle could not connect. Check your connection and try again.";
  }
}

function terminalJoinError(error: Error): boolean {
  switch (errorTag(error)) {
    case "Unauthorized":
    case "Forbidden":
    case "NotFound":
    case "Conflict":
    case "Validation":
    case "UnprocessableEntity":
    case "StageAudienceFull":
    case "HuddleRoomFull":
      return true;
    default:
      // The SDK carries the gateway's refusal as an HTTP status.
      return (
        error.name === "NotAllowedError" ||
        ("status" in error &&
          (error.status === 401 || error.status === 403 || error.status === 404))
      );
  }
}

function disconnectMessage(reason: DisconnectReason): string {
  switch (reason) {
    case "removed":
      return "Your access to this huddle ended. Join again if you still have access to the room.";
    case "ended":
      return "This huddle has ended.";
    case "replaced":
      return "This huddle connection was replaced by another connection.";
    default:
      return "The connection dropped.";
  }
}

const DEVICE_NAMES: Readonly<Record<DeviceKind, string>> = {
  audioinput: "microphone",
  audiooutput: "speaker",
  videoinput: "camera",
};

/** The picker's choice: the preferred device when listed, else the current one, else the first. */
function pick(devices: readonly MediaDeviceOption[], preferred: string, current: string): string {
  const ids = new Set(devices.map((device) => device.deviceId));

  if (preferred !== "" && ids.has(preferred)) {
    return preferred;
  }

  if (current !== "" && ids.has(current)) {
    return current;
  }

  return devices[0]?.deviceId ?? "";
}

function stopStream(stream: MediaStream | null): void {
  for (const track of stream?.getTracks() ?? []) {
    try {
      track.stop();
    } catch {
      // A track that is already gone needs no stopping.
    }
  }
}

/** Typing anywhere (an input, a textarea, an editable element) keeps the push-to-talk key. */
function typingTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) {
    return false;
  }

  return (
    target.isContentEditable ||
    target.closest("input, textarea, select, [contenteditable='true'], [contenteditable='']") !==
      null
  );
}

/** A cheap fingerprint of what the call view draws, so polling only commits real changes. */
function snapshotKey(state: CallState["snapshot"]): string {
  return state.participants
    .map(
      (participant) =>
        `${participant.identity}:${participant.speaking ? 1 : 0}:${Math.round(participant.audioLevel * 20)}:` +
        `${participant.microphoneMuted ? 1 : 0}:${participant.quality}:${participant.cameraId}:${participant.screenId}:${participant.name}`,
    )
    .join("|")
    .concat(
      `#${state.microphoneEnabled}${state.cameraEnabled}${state.screenSharing}${state.canPlaybackAudio}${state.boostCapped}`,
    );
}

export class CallController {
  readonly #env: CallEnvironment;
  #operation = 0;
  /** The device check's microphone preview; the camera's has its own, so neither drops the other. */
  #previewOperation = 0;
  #previewVideoOperation = 0;

  /** A Go live is between its click and its outcome. */
  #goingLive = false;
  #transport: CallTransport | null = null;
  #unsubscribeTransport: (() => void) | null = null;
  #canPublishHint: boolean | null = null;
  #pushToTalkActive = false;
  #pushToTalkOpenedMic = false;
  // LiveKit unpublishes before reporting a disconnect. Its final snapshot
  // cannot tell us whether the caller wanted the microphone open.
  #audio: CallAudio | null = null;
  #hadOffline = false;
  #onlineGrace: ReturnType<typeof setTimeout> | null = null;
  #recoveryDeadline: ReturnType<typeof setTimeout> | null = null;
  #recoveryAttempt = 0;
  #wakeRecovery: (() => void) | null = null;
  #wakeBackoff: (() => void) | null = null;
  #reconnectTimer: ReturnType<typeof setInterval> | null = null;
  #authTimer: ReturnType<typeof setInterval> | null = null;
  #authCheck: Promise<void> | null = null;
  #lastActivity = -Infinity;
  #afkSource: { identity: string; roomId: number; audio: CallAudio } | null = null;
  #meterTimer: ReturnType<typeof setInterval> | null = null;
  #snapshotTimer: ReturnType<typeof setInterval> | null = null;
  #statsTimer: ReturnType<typeof setInterval> | null = null;
  #statsSampling = false;
  #statsGeneration = 0;
  #statusRevision = 0;
  #previewAudio: MediaStream | null = null;
  #previewMeter: LevelMeter | null = null;
  #lastSnapshotKey = "";
  #autoExpanded: string | null = null;
  #heldRoom: number | null = null;
  /** The ordinary screen share quality, kept here so a failed storage write can't lose the pick. */
  #shareQuality: StreamQuality = loadShareQuality();

  constructor(env: CallEnvironment) {
    this.#env = env;
  }

  // ── State helpers ─────────────────────────────────────────────────────────────────────────

  get #state(): CallState {
    return callStore.getState();
  }

  #set(partial: Partial<CallState>): void {
    callStore.setState(partial);
  }

  #setBusy(key: keyof CallBusy, value: boolean): void {
    this.#set({ busy: { ...this.#state.busy, [key]: value } });
  }

  #setPrejoin(partial: Partial<PrejoinState>): void {
    const prejoin = this.#state.prejoin;

    if (prejoin !== null) {
      this.#set({ prejoin: { ...prejoin, ...partial } });
    }
  }

  /** Moves the call's topic hold to `roomId` (or drops it). */
  #holdRoom(roomId: number | null): void {
    if (roomId === this.#heldRoom) {
      return;
    }

    if (this.#heldRoom !== null) {
      this.#env.releaseRoom(this.#heldRoom);
    }

    this.#heldRoom = roomId;

    if (roomId !== null) {
      this.#env.holdRoom(roomId);
    }
  }

  #pushToTalk(): boolean {
    return store.getState().me?.preferences.voiceMode === "push_to_talk";
  }

  #pushToTalkKey(): string {
    const key = store.getState().me?.preferences.pushToTalkKey ?? "";

    return key === "" ? "`" : key;
  }

  /**
   * Moves to a phase. A "host muted you" notice survives the rejoin it triggers (otherwise the
   * connecting step would clear it before it's read); failures replace it, and leaving or
   * unmuting clears it.
   */
  #setPhase(phase: CallPhase, message: string, failureTitle: string | null = null): void {
    const failed = failureTitle !== null;
    const keepMuted = !failed && this.#state.notice === SERVER_MUTED_NOTICE;
    let notice: string | null = null;

    if (failed) {
      notice = message;
    } else if (keepMuted) {
      notice = SERVER_MUTED_NOTICE;
    }

    this.#statusRevision += 1;

    const live = livePhase(phase);

    this.#set({
      phase,
      recovering: phase === "reconnecting" && this.#recoveryDeadline !== null,
      status: failed ? failureTitle : message,
      failureTitle,
      notice,
      devicesOpen: live ? this.#state.devicesOpen : false,
      statsOpen: live ? this.#state.statsOpen : false,
      prejoin: phase === "prejoin" ? this.#state.prejoin : null,
      startedAt: live && this.#state.startedAt === null ? Date.now() : this.#state.startedAt,
    });

    if (phase !== "reconnecting") {
      this.#stopReconnectCountdown();
    }

    if (!live) {
      this.#stopStats();
    }
  }

  /** A four-second status line that falls back to "Huddle active" while connected. */
  #flash(message: string): void {
    const phase = this.#state.phase;

    this.#statusRevision += 1;

    const revision = this.#statusRevision;

    this.#set({ status: message });
    setTimeout(() => {
      if (
        revision === this.#statusRevision &&
        this.#state.phase === phase &&
        phase === "connected"
      ) {
        this.#set({ status: "Huddle active" });
      }
    }, STATUS_RESET_MS);
  }

  #showNotice(message: string): void {
    this.#set({ notice: message });
  }

  #clearNotice(message: string | null = null): void {
    if (message === null || this.#state.notice === message) {
      this.#set({ notice: null });
    }
  }

  #refreshSnapshot(): void {
    const snapshot = this.#transport?.snapshot() ?? EMPTY_SNAPSHOT;
    const cameraCapabilities = this.#transport?.cameraCapabilities() ?? null;
    const cameraQuality = this.#transport?.cameraQuality() ?? loadCameraQuality();

    if (cameraQuality !== this.#state.cameraQuality) this.#set({ cameraQuality });

    if (JSON.stringify(cameraCapabilities) !== JSON.stringify(this.#state.cameraCapabilities)) {
      this.#set({ cameraCapabilities });
    }

    this.#speechActivity(snapshot);
    const key = snapshotKey(snapshot);

    if (key === this.#lastSnapshotKey) {
      return;
    }

    this.#lastSnapshotKey = key;
    this.#set({ snapshot });
    this.#autoExpandStream();
  }

  #rememberAudio(microphoneEnabled: boolean, microphoneBeforeDeafen = false): void {
    const { identity, roomId, deafened } = this.#state;
    this.#audio = { microphoneEnabled, deafened, microphoneBeforeDeafen };

    // Only a matching AFK move can carry audio preferences past a removal.
    if (identity !== null && roomId !== null) {
      this.#afkSource = { identity, roomId, audio: this.#audio };
    }
  }

  #nextOperation(): number {
    this.#operation += 1;
    this.#stopRecovery();
    this.#clearOnlineGrace();
    this.#hadOffline = false;

    return this.#operation;
  }

  // ── Joining ───────────────────────────────────────────────────────────────────────────────

  /**
   * Joins a room's call. A browser that has never granted microphone access stops at the device
   * check first; returning people skip it, and so does a denied permission (the denial surfaces
   * through the usual failure). A stage listener needs no device, so a false hint connects
   * straight away; the token stays the authority on publishing.
   */
  async join(roomId: number, roomName: string, canPublishHint: boolean | null): Promise<void> {
    const audio = this.#state.roomId === roomId ? this.#audio : null;
    await this.#join(roomId, roomName, canPublishHint, audio);
  }

  async #join(
    roomId: number,
    roomName: string,
    canPublishHint: boolean | null,
    audio: CallAudio | null,
  ): Promise<void> {
    // Another account answered the page: no call starts until it reloads.
    if (!Number.isInteger(roomId) || roomId <= 0 || store.getState().accountChanged) {
      return;
    }

    const state = this.#state;

    if (state.roomId === roomId && activePhase(state.phase)) {
      this.#set({ viewOpen: true });

      return;
    }

    this.#afkSource = null;
    this.#audio = audio;

    const operation = this.#nextOperation();
    // Switching calls leaves the old one, reported as `leave()` reports it.
    const previous = state.roomId !== null && state.phase !== "idle" ? state.roomId : null;

    await this.#disconnectCurrent();

    if (previous !== null) {
      void this.#env.leave(previous);
    }

    if (operation !== this.#operation) {
      return;
    }

    this.#canPublishHint = canPublishHint;
    this.#lastActivity = -Infinity;
    this.#pushToTalkActive = false;
    this.#pushToTalkOpenedMic = false;

    // Storage is the preference: a transient processor failure only turned it off in memory,
    // so a fresh join gets a fresh attempt.
    const available = state.noise.available || (await this.#noiseSupported());

    if (operation !== this.#operation) return;

    this.#set({
      roomId,
      roomName,
      identity: null,
      canPublish: true,
      deafened: audio?.deafened ?? false,
      expandedVideoId: null,
      viewOpen: this.#env.opensCallView(),
      // A retry in the same room keeps its timer, as a rejoin does.
      startedAt: state.roomId === roomId ? state.startedAt : null,
      localMutes: [],
      noise: { available, enabled: available && loadNoiseSuppression(), busy: false },
    });
    this.#holdRoom(roomId);

    if (audio === null && canPublishHint !== false && (await this.#env.shouldCheckDevices())) {
      if (operation !== this.#operation) {
        return;
      }

      await this.#enterPrejoin(operation);

      return;
    }

    if (operation !== this.#operation) {
      return;
    }

    await this.#connect(roomId, operation, audio);
  }

  async #noiseSupported(): Promise<boolean> {
    const { noiseSuppressionSupported } = await loadForUpdate(() => import("./engine/noise.ts"));

    return noiseSuppressionSupported();
  }

  async #connect(roomId: number, operation: number, audio: CallAudio | null): Promise<void> {
    const attempt = this.#recoveryAttempt;
    const current = () => operation === this.#operation && attempt === this.#recoveryAttempt;

    if (this.#recoveryDeadline === null) {
      this.#setPhase("connecting", `Connecting to ${this.#state.roomName}…`);
    }

    let transport: CallTransport | null = null;

    try {
      const [credentials] = await Promise.all([this.#env.join(roomId), this.#env.preload()]);

      if (!current()) {
        return;
      }

      transport = await this.#env.transport(credentials.url, roomId);

      if (!current()) {
        await transport.disconnect();

        return;
      }

      this.#set({
        roomName: credentials.roomName === "" ? this.#state.roomName : credentials.roomName,
        identity: credentials.identity,
        canPublish: credentials.canPublish,
      });
      this.#adopt(transport);

      const noise = this.#state.noise;

      // Credentials that land after another account answered the page never reach LiveKit. The
      // account-change hook bumps the operation, so they stop above; this is the last check.
      if (store.getState().accountChanged) {
        await this.#drop(transport);

        return;
      }

      // Tracks can arrive during connect, before startAudio resolves.
      transport.setDeafened(this.#state.deafened);
      await transport.connect(
        credentials.url,
        credentials.token,
        noise.available && noise.enabled,
        credentials.audioBitrateTarget,
      );

      if (!current() || transport !== this.#transport) {
        await this.#drop(transport);

        return;
      }

      await transport.startAudio().catch(() => undefined);

      if (!current() || transport !== this.#transport) return;

      // A listener's token can't publish, so LiveKit would reject the microphone outright:
      // they join subscribe-only. Push-to-talk joins with the microphone closed.
      const microphoneEnabled =
        credentials.canPublish &&
        !this.#state.deafened &&
        (audio?.microphoneEnabled ?? !this.#pushToTalk());

      if (credentials.canPublish) {
        await transport.setMicrophone(microphoneEnabled);
      }

      if (!current() || transport !== this.#transport) {
        await this.#drop(transport);

        return;
      }

      this.#stopRecovery();
      this.#hadOffline = false;
      this.#rememberAudio(microphoneEnabled, audio?.microphoneBeforeDeafen);
      this.#setPhase("connected", "Huddle active");
      this.#set({ quality: "unknown" });
      this.#refreshSnapshot();
      this.#startAuthChecks();
      this.#startMeters();
      void this.#applyStoredOutput(transport);
      void this.#refreshDevices();
      void this.#refreshIdentities();

      // Noise suppression applies once the call is usable: a processor that can't start must
      // never keep somebody out of the conversation.
      if (credentials.canPublish) {
        void transport.setNoiseSuppression(noise.available && noise.enabled);
      }
    } catch (caught) {
      if (!current()) {
        if (transport !== null) {
          await this.#drop(transport);
        }

        return;
      }

      const error = caught instanceof Error ? caught : new Error(String(caught));

      if (this.#recoveryDeadline !== null && !terminalJoinError(error)) {
        if (transport !== null && transport === this.#transport) await this.#drop(transport);

        return;
      }

      this.#stopRecovery();
      this.#afkSource = null;

      if (terminalJoinError(error)) {
        this.#audio = null;
      }

      await this.#disconnectCurrent();

      if (current()) {
        this.#setPhase("failed", joinErrorMessage(error), "Couldn’t join huddle");
      }
    }
  }

  /** Retry after a failure, with the same hint. */
  retry(): void {
    const { roomId, roomName } = this.#state;

    if (roomId !== null) {
      void this.join(roomId, roomName, this.#canPublishHint);
    }
  }

  /** Drops a struggling connection and joins fresh: the same path a role change takes. */
  async reconnectNow(): Promise<void> {
    const roomId = this.#state.roomId;

    if (roomId === null) {
      return;
    }

    await this.#rejoin(roomId, "recover");
  }

  /**
   * A role change or a mute revokes the old grant, so the call rejoins the same room for a fresh
   * token instead of updating LiveKit permissions in place, skipping the device check. A failed
   * dock rejoins too, so a demotion the gateway enforced first still lands the member back in
   * the call as a listener. The hint follows the new role (hosts and speakers publish, listeners
   * don't, the server-muted don't), and a mute says why.
   */
  async roleChanged(
    roomId: number,
    stageRole: StageRole | null,
    serverMuted: boolean,
  ): Promise<void> {
    if (roomId === this.#state.roomId) {
      this.#canPublishHint = stageRole !== "listener" && !serverMuted;

      if (serverMuted) {
        this.#showNotice(SERVER_MUTED_NOTICE);
      } else {
        this.#clearNotice(SERVER_MUTED_NOTICE);
      }
    }

    await this.#rejoin(roomId, livePhase(this.#state.phase) ? "recover" : "once");
  }

  async afkMoved(moved: HuddleAfkMoved): Promise<void> {
    const source = this.#afkSource;

    if (source?.identity !== moved.identity || source.roomId !== moved.sourceRoomId) return;
    await this.#join(moved.roomId, moved.roomName, null, source.audio);

    if (this.#state.phase === "connected" && this.#state.roomId === moved.roomId) {
      toast({
        title: `You were moved to ${moved.roomName} after ${moved.timeoutMinutes} ${moved.timeoutMinutes === 1 ? "minute" : "minutes"} of inactivity`,
      });
    }
  }

  /** Pointer, keyboard and focus events count even with a muted microphone. */
  activity(): void {
    if (document.visibilityState !== "hidden") this.#recordActivity();
  }

  #speechActivity(snapshot: CallState["snapshot"]): void {
    if (
      snapshot.microphoneEnabled &&
      snapshot.participants.some(
        (person) => person.local && person.speaking && !person.microphoneMuted,
      )
    ) {
      this.#recordActivity();
    }
  }

  #recordActivity(): void {
    const { roomId, identity, phase } = this.#state;
    const now = performance.now();

    if (
      phase !== "connected" ||
      roomId === null ||
      identity === null ||
      now - this.#lastActivity < ACTIVITY_INTERVAL_MS
    )
      return;
    this.#lastActivity = now;
    void this.#env.activity(roomId, identity).catch(() => undefined);
  }

  async #rejoin(roomId: number, mode: "once" | "recover"): Promise<void> {
    const state = this.#state;

    if (state.roomId !== roomId || !(activePhase(state.phase) || state.phase === "failed")) {
      return;
    }

    if (this.#recoveryDeadline !== null) {
      this.#wakeRecovery?.();

      return;
    }

    const operation = this.#nextOperation();

    if (mode === "recover") {
      await this.#recoverLostConnection(roomId, operation, this.#audio);

      return;
    }

    this.#afkSource = null;
    await this.#disconnectCurrent();

    if (operation !== this.#operation) {
      return;
    }

    await this.#connect(roomId, operation, this.#audio);
  }

  // ── The device check ──────────────────────────────────────────────────────────────────────

  /** Runs on local getUserMedia streams only: nothing is requested or published until Join. */
  async #enterPrejoin(operation: number): Promise<void> {
    this.#set({
      prejoin: {
        selected: loadDevicePreferences(),
        error: null,
        canJoin: false,
        retry: false,
        preview: null,
      },
    });
    this.#setPhase("prejoin", "Check your devices");
    await this.#refreshDevices();

    if (operation !== this.#operation || this.#state.phase !== "prejoin") {
      return;
    }

    this.#startMeters();
    await this.#startPreview();
  }

  async confirmPrejoin(): Promise<void> {
    const state = this.#state;

    if (state.phase !== "prejoin" || state.roomId === null || state.prejoin?.canJoin !== true) {
      return;
    }

    const operation = this.#operation;
    const selected = state.prejoin.selected;

    for (const kind of DEVICE_KINDS) {
      storeDevicePreference(kind, selected[kind]);
    }

    this.#stopPreview();
    await this.#connect(state.roomId, operation, null);
  }

  async retryPrejoin(): Promise<void> {
    if (this.#state.phase === "prejoin") {
      await this.#startPreview();
    }
  }

  async #startPreview(): Promise<void> {
    this.#previewOperation += 1;
    // The camera preview restarts after the microphone's: one still opening is stale.
    this.#previewVideoOperation += 1;

    const preview = this.#previewOperation;

    this.#stopPreviewStreams();
    this.#setPrejoin({ error: null, canJoin: false, retry: false });

    const track = await this.#acquirePreviewAudio(preview);

    if (preview !== this.#previewOperation || this.#state.phase !== "prejoin") {
      track?.stop();

      return;
    }

    if (track === null) {
      return;
    }

    this.#previewMeter = createLevelMeter(track);
    this.#setPrejoin({ canJoin: true });
    await this.#startPreviewVideo();
  }

  async #acquirePreviewAudio(preview: number): Promise<MediaStreamTrack | null> {
    // The pickers are authoritative here, not storage. The preview keeps the browser's own
    // suppression: no processor runs before the call.
    const selected = this.#state.prejoin?.selected.audioinput ?? "";

    const audio: MediaTrackConstraints = {
      autoGainControl: true,
      echoCancellation: true,
      noiseSuppression: true,
    };

    if (selected !== "") {
      audio.deviceId = { exact: selected };
    }

    try {
      const stream = await this.#env.getUserMedia({ audio, video: false });
      const track = stream.getAudioTracks()[0];

      if (
        preview !== this.#previewOperation ||
        this.#state.phase !== "prejoin" ||
        track === undefined
      ) {
        stopStream(stream);

        return null;
      }

      this.#previewAudio = stream;

      return track;
    } catch (caught) {
      if (preview !== this.#previewOperation || this.#state.phase !== "prejoin") {
        return null;
      }

      // A refresh covers a device that vanished between listing and capture.
      await this.#refreshDevices();
      this.#setPrejoin({
        error:
          caught instanceof Error && permissionDenied(caught)
            ? "Microphone access was denied. Allow microphone access and try again. You are not connected."
            : "The microphone could not be started. Check your device and try again.",
        retry: true,
      });

      return null;
    }
  }

  async #startPreviewVideo(): Promise<void> {
    this.#previewVideoOperation += 1;

    const preview = this.#previewVideoOperation;

    this.#stopPreviewVideo();
    this.#set({ cameraCapabilities: null, cameraQuality: loadCameraQuality() });

    const deviceId = this.#state.prejoin?.selected.videoinput ?? "";

    if (deviceId === "") {
      return;
    }

    try {
      const captured = await verifiedCameraCapture(loadCameraQuality(), async (quality) => {
        if (preview !== this.#previewVideoOperation || this.#state.phase !== "prejoin")
          throw new Error("preview-ended");
        const capture = cameraCaptureOptions(quality);

        const stream = await this.#env.getUserMedia({
          video: {
            deviceId: { exact: deviceId },
            width: { ideal: capture.resolution?.width ?? 1280 },
            height: { ideal: capture.resolution?.height ?? 720 },
            frameRate: capture.frameRate ?? { ideal: 30 },
          },
          audio: false,
        });

        if (preview !== this.#previewVideoOperation || this.#state.phase !== "prejoin") {
          stopStream(stream);
          throw new Error("preview-ended");
        }

        return {
          track: stream,
          getSettings: () => stream.getVideoTracks()[0]?.getSettings?.() ?? {},
          stop: () => stopStream(stream),
        };
      });

      const stream = captured.track;

      if (preview !== this.#previewVideoOperation || this.#state.phase !== "prejoin") {
        stopStream(stream);

        return;
      }

      this.#setPrejoin({ preview: stream });
      storeCameraQuality(captured.quality);
      this.#set({
        cameraCapabilities: stream.getVideoTracks()[0]?.getCapabilities?.() ?? null,
        cameraQuality: captured.quality,
      });
    } catch {
      if (preview !== this.#previewVideoOperation || this.#state.phase !== "prejoin") {
        return;
      }

      // A camera that won't preview must not block joining audio-only.
      await this.#refreshDevices();
      this.#setPrejoin({
        error: "The camera preview could not be started. You can still join with your microphone.",
      });
    }
  }

  #stopPreview(): void {
    this.#previewOperation += 1;
    this.#previewVideoOperation += 1;
    this.#stopPreviewStreams();
    this.#set({ meter: 0 });
  }

  #stopPreviewStreams(): void {
    this.#previewMeter?.stop();
    this.#previewMeter = null;
    stopStream(this.#previewAudio);
    this.#previewAudio = null;
    this.#stopPreviewVideo();
  }

  #stopPreviewVideo(): void {
    const preview = this.#state.prejoin?.preview ?? null;

    if (preview !== null) {
      stopStream(preview);
      this.#setPrejoin({ preview: null });
    }
  }

  // ── Devices ───────────────────────────────────────────────────────────────────────────────

  async #refreshDevices(): Promise<void> {
    let devices: DeviceLists;

    try {
      devices = await this.#env.listDevices();
    } catch {
      return;
    }

    const preferences = loadDevicePreferences();
    const prejoin = this.#state.prejoin;
    const current: DevicePreferences = prejoin?.selected ?? this.#state.selectedDevices;

    const choose = (kind: DeviceKind): string =>
      pick(devices[kind], this.#transport?.activeDevice(kind) ?? preferences[kind], current[kind]);

    const selected: DevicePreferences = {
      audioinput: choose("audioinput"),
      audiooutput: choose("audiooutput"),
      videoinput: choose("videoinput"),
    };

    this.#set({ devices, selectedDevices: selected });

    if (prejoin !== null && this.#state.prejoin !== null) {
      this.#setPrejoin({ selected });
    }
  }

  /** The OS device list changed: keep the pickers truthful, and re-preview a vanished choice. */
  devicesChanged(): void {
    const state = this.#state;

    if (state.phase !== "prejoin" && !state.devicesOpen) {
      return;
    }

    const before = state.prejoin?.selected ?? null;

    void this.#refreshDevices().then(() => {
      const after = this.#state.prejoin?.selected ?? null;

      if (
        this.#state.phase === "prejoin" &&
        before !== null &&
        after !== null &&
        (before.audioinput !== after.audioinput || before.videoinput !== after.videoinput)
      ) {
        void this.#startPreview();
      }
    });
  }

  toggleDevices(): void {
    if (!livePhase(this.#state.phase)) {
      return;
    }

    const open = !this.#state.devicesOpen;

    if (!open) {
      this.#stopStats();
      this.#set({ devicesOpen: false, statsOpen: false, stats: null });
    } else {
      this.#set({ devicesOpen: true });
    }

    if (open) {
      void this.#refreshDevices();
    }
  }

  /** A picker changed. The choice is remembered (only ever from the person's own choice). */
  async selectDevice(kind: DeviceKind, deviceId: string): Promise<void> {
    if (kind === "videoinput" && this.#state.busy.camera) return;
    storeDevicePreference(kind, deviceId);

    const state = this.#state;

    if (state.phase === "prejoin" && state.prejoin !== null) {
      this.#setPrejoin({ selected: { ...state.prejoin.selected, [kind]: deviceId } });

      if (kind === "audioinput") {
        await this.#startPreview();
      } else if (kind === "videoinput") {
        await this.#startPreviewVideo();
      }

      return;
    }

    const transport = this.#transport;

    if (transport === null || state.phase !== "connected") {
      return;
    }

    if (deviceId === "") {
      await this.#refreshDevices();

      return;
    }

    this.#set({ selectedDevices: { ...state.selectedDevices, [kind]: deviceId } });

    if (kind === "videoinput") this.#setBusy("camera", true);
    let switched = false;

    try {
      switched = await transport.switchDevice(kind, deviceId);
    } finally {
      if (kind === "videoinput" && transport === this.#transport) this.#setBusy("camera", false);
    }

    if (transport !== this.#transport) {
      return;
    }

    if (!switched) {
      this.#flash(`The ${DEVICE_NAMES[kind]} could not be switched. Try again.`);
      await this.#refreshDevices();

      return;
    }

    this.#refreshSnapshot();
  }

  async #applyStoredOutput(transport: CallTransport): Promise<void> {
    if (!("setSinkId" in HTMLMediaElement.prototype)) {
      return;
    }

    const deviceId = loadDevicePreferences().audiooutput;

    if (deviceId === "") {
      return;
    }

    try {
      const { audiooutput } = await this.#env.listDevices();

      if (audiooutput.some((device) => device.deviceId === deviceId)) {
        await transport.switchDevice("audiooutput", deviceId);
      }
    } catch {
      // Output selection is a preference, never a reason to fail a join.
    }
  }

  // ── Leaving and ending ────────────────────────────────────────────────────────────────────

  /**
   * Leaves, then reports it: the gateway checks connected participants about once a second, and
   * a check landing between an early report and the disconnect would mark the grant seen again.
   * The report is fire-and-forget, so leaving works offline.
   */
  async leave(): Promise<void> {
    const roomId = this.#state.roomId;

    this.#afkSource = null;
    this.#audio = null;
    this.#nextOperation();
    await this.#disconnectCurrent();

    if (roomId !== null) {
      void this.#env.leave(roomId);
    }

    this.#pushToTalkActive = false;
    this.#pushToTalkOpenedMic = false;
    this.#holdRoom(null);
    callStore.setState({
      ...initialCallState,
      noise: this.#state.noise,
      devices: this.#state.devices,
      selectedDevices: this.#state.selectedDevices,
    });
  }

  /** The page is going away, or another account signed in: end without waiting. */
  endForPageChange(): void {
    const roomId = this.#state.roomId;

    // Mid-connect the grant may already exist: report the leave then too.
    const live =
      this.#transport !== null ||
      this.#state.phase === "connecting" ||
      this.#recoveryDeadline !== null;

    this.#afkSource = null;
    this.#audio = null;
    this.#nextOperation();
    this.#endStreamOnDisconnect(true);
    this.#stopTimers();
    this.#stopPreview();

    const transport = this.#transport;

    this.#transport = null;
    this.#unsubscribeTransport?.();
    this.#unsubscribeTransport = null;
    void transport?.disconnect();

    if (roomId !== null && live) {
      this.#env.leaveOnUnload(roomId);
    }

    this.#pushToTalkActive = false;
    this.#pushToTalkOpenedMic = false;
    this.#holdRoom(null);
    callStore.setState({ ...initialCallState, noise: this.#state.noise });
  }

  async #endForAccess(tag: string | null): Promise<void> {
    this.#afkSource = null;
    this.#audio = null;
    const operation = this.#nextOperation();
    await this.#disconnectCurrent();

    if (operation !== this.#operation) return;
    this.#setPhase(
      "failed",
      tag === "Forbidden" || tag === "NotFound"
        ? "Your access to this room ended."
        : SIGN_IN_EXPIRED,
      "Huddle ended",
    );
  }

  #adopt(transport: CallTransport): void {
    this.#transport = transport;
    this.#lastSnapshotKey = "";
    this.#unsubscribeTransport = transport.subscribe((event) => {
      this.#transportEvent(transport, event);
    });
  }

  async #drop(transport: CallTransport): Promise<void> {
    if (transport === this.#transport) {
      this.#transport = null;
      this.#unsubscribeTransport?.();
      this.#unsubscribeTransport = null;
    }

    await transport.disconnect();
  }

  async #disconnectCurrent(): Promise<void> {
    const transport = this.#transport;

    this.#transport = null;
    this.#unsubscribeTransport?.();
    this.#unsubscribeTransport = null;
    this.#pushToTalkActive = false;
    this.#pushToTalkOpenedMic = false;
    this.#endStreamOnDisconnect(false);
    this.#stopTimers();
    this.#stopPreview();

    this.#lastSnapshotKey = "";
    this.#autoExpanded = null;
    // A toggle still running on the old transport skips its own cleanup (it checks the
    // transport), so its busy flag ends here, or the control would stay dead on the new one.
    this.#set({
      snapshot: EMPTY_SNAPSHOT,
      expandedVideoId: null,
      meter: 0,
      stats: null,
      busy: initialCallState.busy,
    });

    if (transport !== null) {
      await transport.disconnect();
    }
  }

  #stopTimers(): void {
    this.#clearOnlineGrace();
    this.#stopAuthChecks();
    this.#stopMeters();
    this.#stopStats();
    this.#stopReconnectCountdown();
  }

  // ── Transport events ──────────────────────────────────────────────────────────────────────

  #transportEvent(transport: CallTransport, event: TransportEvent): void {
    if (transport !== this.#transport) {
      return;
    }

    // A replacement is still connecting. Only its completed join can end recovery.
    if (this.#recoveryDeadline !== null && event.type !== "disconnected") return;

    switch (event.type) {
      case "changed":
        this.#refreshSnapshot();

        return;
      case "reconnecting":
        this.#setPhase("reconnecting", "Connection interrupted. Reconnecting…");
        this.#startReconnectCountdown();
        void this.#checkAccess();

        return;
      case "reconnected":
        this.#clearOnlineGrace();
        this.#hadOffline = false;
        this.#setPhase("connected", "Huddle active");
        this.#refreshSnapshot();

        return;
      case "disconnected":
        void this.#unexpectedDisconnect(transport, event.reason);

        return;
      case "quality":
        this.#set({ quality: event.quality });

        return;
      case "device":
        // The SDK retargeted a track (the chosen device vanished): the pickers follow it.
        void this.#refreshDevices();

        return;
      case "screen-ended":
        this.#streamShareEnded();
        this.#refreshSnapshot();

        return;
      case "noise":
        this.#noiseOutcome(event.outcome);

        return;
    }
  }

  async #unexpectedDisconnect(transport: CallTransport, reason: DisconnectReason): Promise<void> {
    const roomId = this.#state.roomId;

    if (
      reason === "lost" &&
      roomId !== null &&
      (this.#recoveryDeadline !== null || livePhase(this.#state.phase))
    ) {
      // A failed Room.connect can emit Disconnected before rejecting. The
      // attempt already belongs to the loop, so don't restart its deadline.
      if (this.#recoveryDeadline !== null) {
        await this.#drop(transport);
      } else {
        await this.#rejoin(roomId, "recover");
      }

      return;
    }

    // AFK enforcement can remove the transport before its move notification arrives.
    if (reason !== "removed") this.#afkSource = null;
    this.#audio = null;
    this.#nextOperation();
    void this.#disconnectCurrent();
    this.#setPhase("failed", disconnectMessage(reason), "Huddle ended");
  }

  async #recoverLostConnection(
    roomId: number,
    operation: number,
    audio: CallAudio | null,
  ): Promise<void> {
    const disconnecting = this.#disconnectCurrent();
    // One deadline also covers a request or a transport that never settles.
    this.#recoveryDeadline = setTimeout(() => {
      if (operation !== this.#operation) return;
      this.#nextOperation();
      this.#afkSource = null;
      void this.#disconnectCurrent();
      this.#setPhase("failed", disconnectMessage("lost"), "Huddle ended");
    }, this.#env.recoveryTimeoutMs ?? 60_000);

    this.#setPhase("reconnecting", "Connection interrupted. Reconnecting…");
    this.#startReconnectCountdown();
    await disconnecting;
    let delay = 1000;

    while (operation === this.#operation && this.#recoveryDeadline !== null) {
      if (navigator.onLine === false) {
        await this.#waitForRecovery(1000);
        continue;
      }

      this.#recoveryAttempt += 1;
      const attempt = this.#recoveryAttempt;
      const timeout = this.#env.recoveryAttemptTimeoutMs ?? RECOVERY_ATTEMPT_TIMEOUT_MS;
      await this.#waitForRecovery(timeout, () => this.#connect(roomId, operation, audio));

      if (operation !== this.#operation || this.#recoveryDeadline === null) return;

      if (attempt !== this.#recoveryAttempt) continue;
      await this.#waitForRecovery(delay);
      delay = Math.min(delay * 2, 10_000);
    }
  }

  /**
   * A real network switch or manual retry interrupts both backoff and a join stuck on the old
   * connection; `wakeRecovery()` wakes only backoff sleeps so a healthy in-flight join keeps going.
   */
  #waitForRecovery(delay: number, connect?: () => Promise<void>): Promise<void> {
    return new Promise((resolve, reject) => {
      const clear = () => {
        if (this.#wakeRecovery !== wake) return;
        clearTimeout(timer);
        this.#wakeRecovery = null;
        this.#wakeBackoff = null;
      };

      const wake = () => {
        clear();

        // Invalidate the attempt before a late connect or denial can touch the new call.
        if (connect !== undefined && this.#recoveryDeadline !== null) {
          this.#recoveryAttempt += 1;

          if (this.#transport !== null) void this.#drop(this.#transport);
        }

        resolve();
      };

      const timer = setTimeout(wake, delay);
      this.#wakeRecovery = wake;
      this.#wakeBackoff = connect === undefined ? wake : null;
      void connect?.().finally(clear).then(resolve, reject);
    });
  }

  #stopRecovery(): void {
    if (this.#recoveryDeadline !== null) clearTimeout(this.#recoveryDeadline);
    this.#recoveryDeadline = null;
    this.#wakeRecovery?.();
  }

  /** Wakes a waiting recovery backoff without interrupting a join attempt already in flight. */
  wakeRecovery(): void {
    this.#wakeBackoff?.();
  }

  #clearOnlineGrace(): void {
    if (this.#onlineGrace !== null) clearTimeout(this.#onlineGrace);
    this.#onlineGrace = null;
  }

  networkOffline(): void {
    this.#clearOnlineGrace();

    if (livePhase(this.#state.phase)) this.#hadOffline = true;
  }

  networkOnline(): void {
    if (this.#recoveryDeadline !== null) {
      this.#wakeRecovery?.();

      return;
    }

    if (
      this.#onlineGrace !== null ||
      this.#transport === null ||
      (!this.#hadOffline && this.#state.phase !== "reconnecting")
    )
      return;

    // Give the SDK a chance to resume with its camera and screen tracks intact.
    this.#onlineGrace = setTimeout(() => {
      this.#onlineGrace = null;

      if (this.#hadOffline || this.#state.phase === "reconnecting") this.networkChanged();
    }, this.#env.onlineRejoinGraceMs ?? ONLINE_REJOIN_GRACE_MS);
  }

  networkChanged(): void {
    if (this.#recoveryDeadline !== null) {
      this.#wakeRecovery?.();

      return;
    }

    const { roomId, phase } = this.#state;

    if (roomId !== null && livePhase(phase) && this.#transport !== null) {
      void this.#rejoin(roomId, "recover");
    }
  }

  // ── The reconnect countdown ───────────────────────────────────────────────────────────────

  /** The countdown is only a hint. Both the SDK and a fresh join may still recover. */
  #startReconnectCountdown(): void {
    this.#stopReconnectCountdown();

    let remaining = RECONNECT_COUNTDOWN_SECONDS;

    this.#set({ reconnectSeconds: remaining });
    this.#reconnectTimer = setInterval(() => {
      remaining -= 1;

      if (remaining <= 0 || this.#state.phase !== "reconnecting") {
        this.#clearReconnectTimer();
        this.#set({ reconnectSeconds: this.#state.phase === "reconnecting" ? 0 : null });

        return;
      }

      this.#set({ reconnectSeconds: remaining });
    }, 1000);
  }

  #clearReconnectTimer(): void {
    if (this.#reconnectTimer !== null) {
      clearInterval(this.#reconnectTimer);
      this.#reconnectTimer = null;
    }
  }

  #stopReconnectCountdown(): void {
    this.#clearReconnectTimer();

    if (this.#state.reconnectSeconds !== null) {
      this.#set({ reconnectSeconds: null });
    }
  }

  // ── The access check ──────────────────────────────────────────────────────────────────────

  #startAuthChecks(): void {
    if (this.#transport === null || this.#authTimer !== null) {
      return;
    }

    this.#authTimer = setInterval(() => {
      void this.#checkAccess();
    }, AUTH_CHECK_INTERVAL_MS);
  }

  #stopAuthChecks(): void {
    if (this.#authTimer !== null) {
      clearInterval(this.#authTimer);
      this.#authTimer = null;
    }

    this.#authCheck = null;
  }

  /**
   * `GET /rooms/:id/huddle`: a 401, 403 or 404 ends the call at once. Inside a call the check
   * runs hidden too, so a revoked background tab ends instead of lingering. A failed request
   * alone isn't proof of anything (LiveKit owns reconnection).
   */
  #checkAccess(): Promise<void> | null {
    const transport = this.#transport;
    const roomId = this.#state.roomId;

    if (transport === null || roomId === null || this.#authCheck !== null) {
      return this.#authCheck;
    }

    if (document.visibilityState === "hidden" && !livePhase(this.#state.phase)) {
      return null;
    }

    const check = this.#env
      .check(roomId)
      .then(() => {
        this.#applyStoredAudio();
      })
      .catch((caught: Error) => {
        const tag = errorTag(caught);

        if (
          transport === this.#transport &&
          (tag === "Unauthorized" || tag === "Forbidden" || tag === "NotFound")
        ) {
          void this.#endForAccess(tag);
        }
      })
      .finally(() => {
        if (this.#authCheck === check) {
          this.#authCheck = null;
        }
      });

    this.#authCheck = check;

    return check;
  }

  /** The tab became visible again: wake backoff and check access straight away. */
  visible(): void {
    this.#wakeBackoff?.();
    void this.#checkAccess();
  }

  /** The tab was hidden: a hidden page drops keyups, so a held push-to-talk key is released. */
  hidden(): void {
    this.#releasePushToTalk();
  }

  // ── Who's who: LiveKit identities to people ───────────────────────────────────────────────

  /** The presence stacks map identities to user ids; per-person audio follows the person. */
  async #refreshIdentities(): Promise<void> {
    await this.#checkAccess();
    this.#applyStoredAudio();
  }

  /** The user id behind a LiveKit identity, from the room's presence. */
  userIdFor(identity: string): number | null {
    const roomId = this.#state.roomId;

    return roomId === null ? null : userIdForIdentity(store.getState().huddles[roomId], identity);
  }

  #identitiesOf(userId: number): string[] {
    const roomId = this.#state.roomId;
    const own = this.#state.identity;
    const presence = roomId === null ? undefined : store.getState().huddles[roomId];
    const participant = presence?.participants.find((entry) => entry.userId === userId);

    return (participant?.identities ?? []).filter((identity) => identity !== own);
  }

  /** Remembered volumes and local mutes; untouched people keep the SDK's own audio path. */
  #applyStoredAudio(): void {
    const transport = this.#transport;
    const roomId = this.#state.roomId;

    if (transport === null || roomId === null) {
      return;
    }

    const participants = store.getState().huddles[roomId]?.participants ?? [];

    this.#setLocalMutes(
      participants
        .filter((participant) => loadParticipantMuted(participant.userId))
        .map((participant) => participant.userId),
    );

    for (const participant of participants) {
      const volume = loadParticipantVolume(participant.userId);
      const muted = loadParticipantMuted(participant.userId);

      if (volume !== 100 || muted) {
        for (const identity of this.#identitiesOf(participant.userId)) {
          transport.setParticipantVolume(identity, volume);
          transport.setParticipantMuted(identity, muted);
        }
      }
    }
  }

  /** The room's presence changed (someone joined, or a tab of theirs did). */
  presenceChanged(): void {
    this.#applyStoredAudio();
    this.#refreshSnapshot();
  }

  /**
   * Plays a soundboard clip on this tab's call speaker while it is in `roomId`'s call; `null`
   * (nothing played) otherwise. The clip is local: nothing is published.
   */
  playClip(roomId: number, url: string, volume: number): Promise<void> | null {
    const transport = this.#transport;

    if (transport === null || this.#state.roomId !== roomId || !livePhase(this.#state.phase)) {
      return null;
    }

    return transport.playClip(url, volume);
  }

  /** Someone's volume for this browser only, 0–200, remembered per person. */
  setParticipantVolume(userId: number, volume: number): void {
    const value = Math.max(0, Math.min(200, Math.round(volume)));
    const transport = this.#transport;

    storeParticipantVolume(userId, value);

    if (transport === null) {
      return;
    }

    for (const identity of this.#identitiesOf(userId)) {
      transport.setParticipantVolume(identity, value);
    }

    this.#refreshSnapshot();
  }

  /** Stops (or resumes) hearing someone, for this browser only. */
  toggleParticipantMute(userId: number): void {
    const muted = !loadParticipantMuted(userId);
    const transport = this.#transport;

    storeParticipantMuted(userId, muted);

    for (const identity of this.#identitiesOf(userId)) {
      transport?.setParticipantMuted(identity, muted);
    }

    const others = this.#state.localMutes.filter((id) => id !== userId);

    this.#setLocalMutes(muted ? [...others, userId] : others);
  }

  /** The "muted for me" marks, kept in the store so tiles and menus follow them. */
  #setLocalMutes(userIds: readonly number[]): void {
    const next = userIds.toSorted((a, b) => a - b);
    const current = this.#state.localMutes;

    if (next.length !== current.length || next.some((id, index) => id !== current[index])) {
      this.#set({ localMutes: next });
    }
  }

  // ── Microphone, push-to-talk and deafen ───────────────────────────────────────────────────

  async toggleMute(): Promise<void> {
    const transport = this.#transport;
    const state = this.#state;

    if (transport === null || !controlsLive(state) || !state.canPublish || state.busy.microphone) {
      return;
    }

    const enabling = !state.snapshot.microphoneEnabled;
    const previousMicrophoneEnabled = this.#audio?.microphoneEnabled ?? false;

    this.#setBusy("microphone", true);

    try {
      // Speaking again while deafened undeafens, as in Slack and Discord.
      if (enabling && state.deafened) {
        this.#set({ deafened: false });
        transport.setDeafened(false);
      }

      this.#rememberAudio(enabling);
      await transport.setMicrophone(enabling);

      if (transport === this.#transport) {
        this.#refreshSnapshot();

        const noise = this.#state.noise;

        void transport.setNoiseSuppression(noise.available && noise.enabled);
      }
    } catch {
      if (transport === this.#transport) {
        this.#rememberAudio(previousMicrophoneEnabled);
        this.#flash("The microphone could not be changed.");
      }
    } finally {
      if (transport === this.#transport) {
        this.#setBusy("microphone", false);
      }
    }
  }

  /** Silences everyone for this browser and closes the microphone; undeafening reopens it. */
  async toggleDeafen(): Promise<void> {
    const transport = this.#transport;
    const state = this.#state;

    if (transport === null || !controlsLive(state)) {
      return;
    }

    const deafened = !state.deafened;
    const reopenMicrophone = this.#audio?.microphoneBeforeDeafen ?? false;
    const microphoneBeforeDeafen = deafened && (this.#audio?.microphoneEnabled ?? false);

    this.#set({ deafened });
    this.#rememberAudio(!deafened && reopenMicrophone, microphoneBeforeDeafen);
    transport.setDeafened(deafened);

    if (!state.canPublish) {
      return;
    }

    try {
      if (deafened) {
        if (state.snapshot.microphoneEnabled) {
          await transport.setMicrophone(false);
        }
      } else if (reopenMicrophone) {
        await transport.setMicrophone(true);
      }
    } catch {
      this.#flash("The microphone could not be changed.");
    }

    this.#refreshSnapshot();
  }

  /**
   * Call shortcuts, active anywhere while in a call: Ctrl/Cmd+Shift+M toggles the microphone,
   * and in push-to-talk mode holding the key opens it. The push-to-talk key never fires while
   * typing or composing, or with Ctrl, Meta or Alt held; the mute chord is global because it
   * can't be typed by accident. The default backtick is a dead key on international layouts, so
   * it matches by physical position (`Backquote`); custom keys match the typed character.
   */
  keyDown(event: KeyboardEvent): void {
    if (event.repeat || event.defaultPrevented) {
      return;
    }

    const state = this.#state;
    const ready = controlsLive(state) && this.#transport !== null && state.canPublish;

    if (
      (event.ctrlKey || event.metaKey) &&
      event.shiftKey &&
      !event.altKey &&
      event.key.toLowerCase() === "m"
    ) {
      if (ready) {
        event.preventDefault();
        void this.toggleMute();
      }

      return;
    }

    if (
      !this.#pushToTalkMatches(event) ||
      event.isComposing ||
      event.ctrlKey ||
      event.metaKey ||
      event.altKey
    ) {
      return;
    }

    if (
      !this.#pushToTalk() ||
      this.#pushToTalkActive ||
      !ready ||
      state.deafened ||
      typingTarget(event.target)
    ) {
      return;
    }

    event.preventDefault();
    this.#pushToTalkActive = true;
    this.#pushToTalkOpenedMic = !state.snapshot.microphoneEnabled;

    const transport = this.#transport;

    transport
      ?.setMicrophone(true)
      .then(() => {
        if (transport === this.#transport) {
          this.#refreshSnapshot();
        }
      })
      .catch(() => {
        this.#pushToTalkActive = false;
        this.#pushToTalkOpenedMic = false;
      });
  }

  keyUp(event: KeyboardEvent): void {
    if (this.#pushToTalkMatches(event)) {
      this.#releasePushToTalk();
    }
  }

  /** Losing the window releases a held key without its keyup (no mic wedged open). */
  blurred(): void {
    this.#releasePushToTalk();
  }

  #pushToTalkMatches(event: KeyboardEvent): boolean {
    const key = this.#pushToTalkKey();

    return event.key === key || (key === "`" && event.code === "Backquote");
  }

  /** A microphone opened by hand stays open; only a hold that opened it closes it again. */
  #releasePushToTalk(): void {
    if (!this.#pushToTalkActive) {
      return;
    }

    this.#pushToTalkActive = false;

    const opened = this.#pushToTalkOpenedMic;
    const transport = this.#transport;

    this.#pushToTalkOpenedMic = false;

    if (transport === null || !opened) {
      return;
    }

    transport
      .setMicrophone(false)
      .then(() => {
        if (transport === this.#transport) {
          this.#refreshSnapshot();
        }
      })
      .catch(() => undefined);
  }

  // ── Noise suppression ─────────────────────────────────────────────────────────────────────

  async toggleNoise(): Promise<void> {
    const state = this.#state;

    if (!state.noise.available || state.noise.busy) {
      return;
    }

    const requested = !state.noise.enabled;

    storeNoiseSuppression(requested);
    this.#set({ noise: { ...state.noise, enabled: requested } });

    const transport = this.#transport;

    if (transport === null || state.phase !== "connected") {
      return;
    }

    this.#set({ noise: { ...this.#state.noise, busy: true } });
    await transport.setNoiseSuppression(requested);
    this.#set({ noise: { ...this.#state.noise, busy: false } });

    // A failure has already explained itself; don't talk over it.
    const noise = this.#state.noise;

    if (transport === this.#transport && noise.available && noise.enabled === requested) {
      this.#flash(
        requested
          ? "Noise suppression on"
          : "Noise suppression off. Your browser’s basic filtering stays on.",
      );
    }
  }

  #noiseOutcome(outcome: NoiseOutcome): void {
    const noise = this.#state.noise;

    if (outcome.failure === "unsupported") {
      this.#set({ noise: { ...noise, available: false } });
      this.#flash(
        "Extra noise suppression isn’t available in this browser. Basic filtering is still on.",
      );
    } else if (outcome.failure === "failed") {
      // A worklet or model that failed to load may well load next time: nothing is stored.
      this.#set({ noise: { ...noise, enabled: false } });
      this.#flash("Noise suppression couldn’t start. Basic filtering is still on — try again.");
    }

    if (outcome.microphoneLost) {
      this.#showNotice(MICROPHONE_RESTART_ERROR);
    } else if (outcome.settled) {
      this.#clearNotice(MICROPHONE_RESTART_ERROR);
    }
  }

  // ── Camera and screen share ───────────────────────────────────────────────────────────────

  async setCameraQuality(quality: CameraQuality): Promise<void> {
    if (this.#state.busy.camera) return;
    storeCameraQuality(quality);

    if (this.#state.phase === "prejoin") {
      await this.#startPreviewVideo();

      return;
    }

    const transport = this.#transport;

    if (transport === null || this.#state.phase !== "connected") return;
    this.#setBusy("camera", true);

    try {
      await transport.setCameraQuality(quality);

      if (transport === this.#transport) {
        storeCameraQuality(transport.cameraQuality());
        this.#refreshSnapshot();
      }
    } catch {
      if (transport === this.#transport) {
        storeCameraQuality(transport.cameraQuality());
        this.#refreshSnapshot();
        this.#showNotice("Camera quality could not be changed. Try again.");
      }
    } finally {
      if (transport === this.#transport) this.#setBusy("camera", false);
    }
  }

  async toggleCamera(): Promise<void> {
    const transport = this.#transport;
    const state = this.#state;

    if (transport === null || !controlsLive(state) || !state.canPublish || state.busy.camera) {
      return;
    }

    const enabling = !state.snapshot.cameraEnabled;

    this.#setBusy("camera", true);

    try {
      await transport.setCamera(enabling);

      if (transport !== this.#transport) {
        await transport.setCamera(false).catch(() => undefined);

        return;
      }

      this.#refreshSnapshot();

      if (enabling) {
        this.#clearNotice();
      }

      this.#flash(enabling ? "Your camera is on" : "Camera off");
    } catch (caught) {
      if (transport === this.#transport) {
        const message =
          caught instanceof Error && permissionDenied(caught)
            ? "Camera wasn’t started. Allow camera access to try again."
            : "Camera could not be changed. Try again.";

        // A camera that fails to start leaves the call connected, so the failure stays up
        // instead of fading with the status line.
        if (enabling) {
          this.#showNotice(message);
        } else {
          this.#flash(message);
        }

        this.#refreshSnapshot();
      }
    } finally {
      if (transport === this.#transport) {
        this.#setBusy("camera", false);
      }
    }
  }

  async toggleScreenShare(): Promise<void> {
    const transport = this.#transport;
    const state = this.#state;

    if (transport === null || !controlsLive(state) || !state.canPublish || state.busy.screen) {
      return;
    }

    const enabling = !state.snapshot.screenSharing;

    this.#setBusy("screen", true);

    try {
      await transport.setScreenShare(enabling, this.#shareQuality);

      if (transport !== this.#transport) {
        await transport.setScreenShare(false).catch(() => undefined);

        return;
      }

      this.#refreshSnapshot();
      this.#flash(enabling ? "You’re sharing your screen" : "Screen sharing stopped");
    } catch (caught) {
      if (transport === this.#transport) {
        this.#flash(
          caught instanceof Error && permissionDenied(caught)
            ? "Screen sharing wasn’t started. Choose a screen and allow sharing to try again."
            : "Screen sharing could not be changed. Try again.",
        );
        this.#refreshSnapshot();
      }
    } finally {
      if (transport === this.#transport) {
        this.#setBusy("screen", false);
      }
    }
  }

  /**
   * Go live. Call this synchronously from the click: everything before the capture runs inside
   * the gesture (Safari denies a getDisplayMedia that starts after the POST round-trip). Then
   * the stream is posted and the captured tracks publish at its quality. Any failure stops the
   * tracks, and one after the POST also ends the posted stream. A second call while one is
   * still going (a double click) does nothing.
   */
  async goLive(roomId: number, quality: StreamQuality): Promise<void> {
    if (this.#goingLive) {
      return;
    }

    this.#goingLive = true;

    try {
      await this.#goLive(roomId, quality);
    } finally {
      this.#goingLive = false;
    }
  }

  async #goLive(roomId: number, quality: StreamQuality): Promise<void> {
    const transport = this.#transport;
    const state = this.#state;

    // Presenting needs the call: nothing posts and no picker opens without it.
    if (
      roomId !== state.roomId ||
      transport === null ||
      state.phase !== "connected" ||
      !state.canPublish
    ) {
      this.#flash("Join the stage before going live.");

      return;
    }

    if (!canShareScreen()) {
      this.#flash("Screen sharing isn’t available in this browser.");

      return;
    }

    const operation = this.#operation;
    const capture = transport.captureScreen(quality);
    let captured: Awaited<typeof capture>;

    try {
      captured = await capture;
    } catch (caught) {
      // Cancelled or denied before anything posted: nothing to unwind.
      if (transport === this.#transport) {
        this.#flash(
          caught instanceof Error && permissionDenied(caught)
            ? "Screen sharing wasn’t started. Choose a screen and allow sharing to try again."
            : "Screen sharing could not be started. Try again.",
        );
      }

      return;
    }

    if (operation !== this.#operation || transport !== this.#transport) {
      transport.discardScreen(captured);

      return;
    }

    let stream: StageStream;

    try {
      stream = await this.#env.startStream(roomId, quality);
    } catch (caught) {
      transport.discardScreen(captured);

      if (transport === this.#transport) {
        this.#flash(
          caught instanceof Error && caught.message !== ""
            ? caught.message
            : "Going live failed. Try again.",
        );
      }

      return;
    }

    if (operation !== this.#operation || transport !== this.#transport) {
      transport.discardScreen(captured);
      void this.#env.stopStream(roomId, stream.id).catch(() => undefined);

      return;
    }

    try {
      await transport.publishScreen(captured, quality);
    } catch {
      transport.discardScreen(captured);
      void this.#env.stopStream(roomId, stream.id).catch(() => undefined);

      if (transport === this.#transport) {
        this.#flash("Screen sharing could not be started. Try again.");
      }

      return;
    }

    this.#set({ streaming: { roomId, quality, streamId: stream.id } });
    this.#refreshSnapshot();
    this.#flash("You’re live");
  }

  /**
   * A host ended this tab's stream: the server state is already over, so this only stops the
   * share. The flag clears first, so the unpublish doesn't end a stream that's already gone.
   */
  async streamStopped(roomId: number): Promise<void> {
    const transport = this.#transport;

    if (this.#state.streaming?.roomId !== roomId || transport === null) {
      return;
    }

    this.#set({ streaming: null });
    await transport.setScreenShare(false).catch(() => undefined);
    this.#refreshSnapshot();
  }

  /**
   * The browser's own Stop control (or leaving) unpublished the share without touching the
   * stream: end it too, with its id, so a late end never kills someone's newer stream.
   */
  #streamShareEnded(): void {
    const streaming = this.#state.streaming;

    if (streaming === null || streaming.roomId !== this.#state.roomId) {
      return;
    }

    this.#set({ streaming: null });
    void this.#env.stopStream(streaming.roomId, streaming.streamId).catch(() => undefined);
  }

  /** Leaving, switching rooms and rejoining end the stream with the old connection. */
  #endStreamOnDisconnect(unloading: boolean): void {
    const streaming = this.#state.streaming;

    if (streaming === null) {
      return;
    }

    this.#set({ streaming: null });

    if (unloading) {
      this.#env.stopStreamOnUnload(streaming.roomId, streaming.streamId);
    } else {
      void this.#env.stopStream(streaming.roomId, streaming.streamId).catch(() => undefined);
    }
  }

  // ── Watching shares ───────────────────────────────────────────────────────────────────────

  /** The stage presenter's screen share, if they're in this call and sharing. */
  streamVideoId(): string | null {
    const state = this.#state;
    const roomId = state.roomId;

    if (roomId === null) {
      return null;
    }

    return streamVideoIdOf(
      state.snapshot.participants,
      state.streaming?.roomId === roomId,
      store.getState().stages[roomId]?.live?.identity ?? null,
    );
  }

  /**
   * A live stream expands itself for viewers when it arrives, unless something else is already
   * expanded (joining late takes the same path).
   */
  #autoExpandStream(): void {
    const videoId = this.streamVideoId();
    const state = this.#state;

    if (videoId === null || state.streaming !== null || videoId === this.#autoExpanded) {
      return;
    }

    this.#autoExpanded = videoId;

    if (state.expandedVideoId === null) {
      this.#set({ expandedVideoId: videoId, viewOpen: true });
    }

    this.screenShown(videoId, this.#state.expandedVideoId === videoId);
  }

  /** Expands a share (theater mode), or collapses with `null`. */
  expand(videoId: string | null): void {
    this.#set({ expandedVideoId: videoId });
  }

  /** Focused shares request the top layer, unless a stream viewer chose Low. */
  screenShown(videoId: string, expanded: boolean): void {
    const transport = this.#transport;

    if (transport === null) {
      return;
    }

    if (videoId === this.streamVideoId()) {
      const preference = loadStreamQuality();

      if (preference !== "auto") {
        transport.setViewerQuality(videoId, preference);

        return;
      }
    }

    transport.showScreen(videoId, expanded);
  }

  /**
   * The quality the viewer's next ordinary screen share captures and encodes at, remembered like
   * the other call preferences. A share already running keeps the quality it started with.
   */
  setShareQuality(quality: StreamQuality): void {
    this.#shareQuality = quality;
    storeShareQuality(quality);
  }

  /** The viewer's stream quality, remembered like the other call preferences. */
  setViewerQuality(quality: ViewerQuality): void {
    storeStreamQuality(quality);

    const videoId = this.streamVideoId();

    if (videoId !== null) {
      if (quality === "auto") {
        this.#transport?.showScreen(videoId, this.#state.expandedVideoId === videoId);
      } else {
        this.#transport?.setViewerQuality(videoId, quality);
      }
    }
  }

  attachVideo(videoId: string, element: HTMLVideoElement): void {
    this.#transport?.attachVideo(videoId, element);
  }

  detachVideo(videoId: string, element: HTMLVideoElement): void {
    this.#transport?.detachVideo(videoId, element);
  }

  setViewOpen(open: boolean): void {
    this.#set({ viewOpen: open });
  }

  /** Lets audio play after an autoplay block (from a gesture). */
  async resumeAudio(): Promise<void> {
    await this.#transport?.startAudio().catch(() => undefined);
    this.#refreshSnapshot();
  }

  // ── Meters and statistics ─────────────────────────────────────────────────────────────────

  /** The meter (10 Hz) and the speaking levels (5 Hz), skipped while the tab is hidden. */
  #startMeters(): void {
    this.#stopMeters();
    this.#meterTimer = setInterval(() => {
      if (document.visibilityState === "hidden") {
        return;
      }

      const level =
        this.#state.phase === "prejoin"
          ? (this.#previewMeter?.level() ?? 0)
          : (this.#transport?.microphoneLevel() ?? 0);

      if (level !== this.#state.meter) {
        this.#set({ meter: level });
      }
    }, METER_INTERVAL_MS);
    this.#snapshotTimer = setInterval(() => {
      if (this.#transport !== null) {
        if (document.visibilityState === "hidden") {
          this.#speechActivity(this.#transport.snapshot());
        } else {
          this.#refreshSnapshot();
        }
      }
    }, SNAPSHOT_INTERVAL_MS);
  }

  #stopMeters(): void {
    for (const timer of [this.#meterTimer, this.#snapshotTimer]) {
      if (timer !== null) {
        clearInterval(timer);
      }
    }

    this.#meterTimer = null;
    this.#snapshotTimer = null;
  }

  /** Statistics are sampled only while the panel is open, never in the background. */
  toggleStats(): void {
    if (!livePhase(this.#state.phase)) {
      return;
    }

    const open = !this.#state.statsOpen;

    this.#set({ statsOpen: open });

    if (!open) {
      this.#stopStats();

      return;
    }

    void this.#sampleStats(true);
    this.#statsTimer = setInterval(() => {
      void this.#sampleStats(false);
    }, STATS_INTERVAL_MS);
  }

  #stopStats(): void {
    if (this.#statsTimer !== null) {
      clearInterval(this.#statsTimer);
      this.#statsTimer = null;
    }

    this.#statsSampling = false;
    this.#statsGeneration += 1;
  }

  async #sampleStats(fresh: boolean): Promise<void> {
    const transport = this.#transport;

    if (transport === null || this.#statsSampling || !this.#state.statsOpen) {
      return;
    }

    if (document.visibilityState === "hidden" || !livePhase(this.#state.phase)) {
      return;
    }

    this.#statsSampling = true;
    const generation = ++this.#statsGeneration;

    try {
      const stats = await transport.sampleStats(fresh);

      if (
        generation === this.#statsGeneration &&
        transport === this.#transport &&
        this.#state.statsOpen &&
        stats !== null
      ) {
        this.#set({ stats });
      }
    } finally {
      if (generation === this.#statsGeneration) this.#statsSampling = false;
    }
  }
}

export const callController = new CallController(browserEnvironment);

/**
 * Ends `controller`'s call the moment another account answers the page (`accountChanged`): it
 * leaves the room, releases the microphone, camera and screen share, stops the checks and timers,
 * and drops a join still waiting on its credentials. Registered with the store, not as a React
 * effect: the shell gives way to a notice then, and its effects go with it. Returns the removal.
 */
export function endCallOnAccountChange(controller: CallController): () => void {
  return onAccountChange("huddle-call", () => {
    controller.endForPageChange();
  });
}

endCallOnAccountChange(callController);
