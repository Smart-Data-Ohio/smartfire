import { Option } from "effect";
import { inlineBoot } from "../api/boot.ts";
import { type Guard, isInt, isString, parseWith, struct } from "../api/json.ts";
import type { AuthResponse } from "../gen/AuthResponse.ts";
import type { CreatePushSubscription } from "../gen/CreatePushSubscription.ts";
import type { DeviceClass } from "../gen/DeviceClass.ts";
import type { PushPublicKey } from "../gen/PushPublicKey.ts";
import type { PushSubscriptionList } from "../gen/PushSubscriptionList.ts";
import { browserDeviceClass } from "../lib/device-class.ts";
import { pushSubscriptionChange } from "../service-worker/messages.ts";
import { store } from "../store/store.ts";
import { ActionError } from "./run.ts";
import { settings } from "./settings.ts";

export type PushPermission = NotificationPermission | "unsupported";

export type PushEnrollmentOutcome =
  | { readonly kind: "enabled"; readonly list: PushSubscriptionList; readonly endpoint: string }
  | { readonly kind: "denied"; readonly permission: "denied" | "default" }
  | { readonly kind: "unsupported" }
  | {
      readonly kind: "failed";
      readonly message: string;
      /** The page didn't know whose account to enable: nothing was asked or changed. */
      readonly accountUnknown?: true;
    };

type Worker = Pick<
  ServiceWorker,
  "state" | "scriptURL" | "addEventListener" | "removeEventListener"
>;

type Subscription = Pick<PushSubscription, "endpoint" | "toJSON" | "unsubscribe"> & {
  readonly options?: Pick<PushSubscriptionOptions, "applicationServerKey"> | undefined;
};

/** Service worker install fetches the whole SPA precache, which takes a while on a phone. */
export const WORKER_ACTIVATION_TIMEOUT_MS = 30_000;

/** The browser boundary, narrowed so tests need fake only the APIs browsers implement. */
export interface PushRegistration {
  readonly scope: string;
  readonly active: Worker | null;
  readonly installing: Worker | null;
  readonly waiting: Worker | null;
  readonly pushManager: {
    getSubscription(): Promise<Subscription | null>;
    subscribe(options: PushSubscriptionOptionsInit): Promise<Subscription>;
  };
}

export interface PushBrowser {
  readonly origin: string;
  readonly workerUrl: string;
  readonly deviceClass: DeviceClass;
  permission(): NotificationPermission;
  requestPermission(): Promise<NotificationPermission>;
  register(): Promise<PushRegistration>;
  currentRegistration(): Promise<PushRegistration | undefined>;
}

export interface PushEnrollmentApi {
  pushPublicKey(): Promise<PushPublicKey>;
  /** With `expectedUserId`, rejects with a `Conflict` when someone else is signed in. */
  pushSubscriptions(expectedUserId?: number): Promise<PushSubscriptionList>;
  createPushSubscription(body: CreatePushSubscription): Promise<PushSubscriptionList>;
  removePushSubscription(subscriptionId: number): Promise<PushSubscriptionList>;
}

/** The Web Locks name every tab's push enrollment changes take turns under. */
export const PUSH_ENROLLMENT_LOCK = "campfire:push-enrollment";

/** The part of `navigator.locks` the enrollment lock uses. */
export interface PushLocks {
  request<T>(name: string, callback: () => Promise<T>): Promise<T>;
}

/** The in-tab queue for browsers without Web Locks: each change starts once the last settled. */
let lockQueue: Promise<unknown> = Promise.resolve();

/** Runs `task` once every change queued before it in this tab has settled. */
function withTabLock<T>(task: () => Promise<T>): Promise<T> {
  const run = lockQueue.then(task, task);

  lockQueue = run.catch(() => undefined);

  return run;
}

/**
 * Runs `task` holding the push enrollment lock, shared by every tab of this origin where the
 * browser has Web Locks (only within this tab otherwise). Refreshing, enabling, removing this
 * device and signing out each read the browser's subscription and then change it or the server's
 * rows, so one tab's key rotation can't swap the subscription while another tab signs out with
 * the old endpoint. A browser that refuses the Web Lock before running `task` (an opaque origin,
 * a document that isn't fully active) falls back to the in-tab queue; `null` always uses it.
 * A failure of `task` itself rejects as it is. The lock isn't reentrant: `task` must not take it
 * again.
 */
export function withPushLock<T>(
  task: () => Promise<T>,
  locks: PushLocks | null = globalThis.navigator?.locks ?? null,
): Promise<T> {
  if (locks === null) return withTabLock(task);

  let started = false;

  const held = () => {
    started = true;

    return task();
  };

  const request = async () => {
    try {
      return await locks.request(PUSH_ENROLLMENT_LOCK, held);
    } catch (error) {
      if (started) throw error;

      return withTabLock(task);
    }
  };

  return request();
}

/**
 * Counts this page's confirmed sign-outs. A refresh or enable that was waiting for the lock when
 * the browser signed out stops instead of saving a subscription for the account that left.
 */
let signOutEpoch = 0;

/** The signed-in person: the app's store, else (outside the shell) the page's boot data. */
function signedInUserId(): number | null {
  const state = store.getState();

  return state.me?.user.id ?? state.boot?.user.id ?? inlineBoot()?.user.id ?? null;
}

/** A null boot URL selects the classic UI's worker; an explicit click can install it too. */
export function pushBrowser(): PushBrowser | null {
  if (
    !("Notification" in window) ||
    !("PushManager" in window) ||
    !("serviceWorker" in navigator)
  ) {
    return null;
  }

  const workerUrl = store.getState().boot?.serviceWorkerUrl ?? "/service-worker.js";

  return {
    origin: window.location.origin,
    workerUrl,
    deviceClass: browserDeviceClass(),
    permission: () => Notification.permission,
    requestPermission: () => Notification.requestPermission(),
    register: () =>
      navigator.serviceWorker.register(workerUrl, { scope: "/", updateViaCache: "none" }),
    currentRegistration: () => navigator.serviceWorker.getRegistration("/"),
  };
}

/** This browser's push state as the browser alone knows it (not whether the server saved it). */
export interface BrowserPush {
  readonly permission: PushPermission;
  readonly subscribed: boolean;
  /** The browser subscription's endpoint, to match against the server's saved devices. */
  readonly endpoint: string | null;
  /**
   * The subscription was made for a server key Smartfire no longer uses, so its pushes can't
   * arrive even while the server still lists the endpoint. Enabling again replaces it.
   */
  readonly staleKey: boolean;
}

/** Read the browser's state without registering anything or asking for permission. */
export async function inspectPush(
  browser = pushBrowser(),
  api: Pick<PushEnrollmentApi, "pushPublicKey"> = settings,
): Promise<BrowserPush> {
  if (browser === null)
    return { permission: "unsupported", subscribed: false, endpoint: null, staleKey: false };

  const permission = browser.permission();
  const registration = await browser.currentRegistration();
  const subscription = (await registration?.pushManager.getSubscription()) ?? null;

  return {
    permission,
    subscribed: subscription !== null,
    endpoint: subscription?.endpoint ?? null,
    staleKey: subscription !== null && (await madeForAnotherKey(subscription, api)),
  };
}

/**
 * This browser's push endpoint, for the server to keep when it signs the other browsers out; `null`
 * without one, or when the browser won't say.
 */
export async function currentPushEndpoint(browser = pushBrowser()): Promise<string | null> {
  try {
    const registration = await browser?.currentRegistration();
    const subscription = await registration?.pushManager.getSubscription();

    return subscription?.endpoint ?? null;
  } catch {
    return null;
  }
}

/** Whether `subscription` names a server key other than the current one; false when unknown. */
async function madeForAnotherKey(
  subscription: Subscription,
  api: Pick<PushEnrollmentApi, "pushPublicKey">,
): Promise<boolean> {
  if (subscription.options?.applicationServerKey == null) return false;

  try {
    const { publicKey } = await api.pushPublicKey();

    return publicKey !== null && !subscribedWithKey(subscription, applicationServerKey(publicKey));
  } catch {
    return false;
  }
}

/** Base64url VAPID public keys are passed as bytes, including on Safari. */
export function applicationServerKey(encoded: string): Uint8Array<ArrayBuffer> {
  const base64 = encoded.replaceAll("-", "+").replaceAll("_", "/");
  const binary = atob(base64.padEnd(Math.ceil(base64.length / 4) * 4, "="));
  const bytes = new Uint8Array(binary.length);

  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index);
  }

  // VAPID uses an uncompressed P-256 point: a 0x04 prefix and two 32-byte coordinates.
  if (bytes.length !== 65 || bytes[0] !== 4) throw new Error("The push public key is invalid.");

  return bytes;
}

async function selectedWorker(registration: PushRegistration, browser: PushBrowser): Promise<void> {
  const script = new URL(browser.workerUrl, browser.origin).href;

  const selected = () =>
    registration.active?.scriptURL === script && registration.active.state === "activated";

  if (registration.scope !== new URL("/", browser.origin).href) {
    throw new Error("The push worker does not have the root scope.");
  }

  if (selected()) return;

  /**
   * The live worker running the selected script that will activate first: an `activating`
   * active worker beats a newer one still installing behind it.
   */
  const candidate = () =>
    [registration.active, registration.waiting, registration.installing].find(
      (worker) => worker != null && worker.scriptURL === script && worker.state !== "redundant",
    ) ?? null;

  const first = candidate();

  if (first === null) {
    throw new Error("The selected push worker is unavailable.");
  }

  await new Promise<void>((resolve, reject) => {
    let worker: Worker = first;

    const finish = (error: Error | null) => {
      clearTimeout(timeout);
      worker.removeEventListener("statechange", changed);

      if (error === null) resolve();
      else reject(error);
    };

    const changed = () => {
      if (selected()) {
        finish(null);
      } else if (worker.state === "redundant") {
        // A newer install of the same script (a deploy mid-enrollment) supersedes this one.
        const next = candidate();

        if (next === null) {
          finish(new Error("The push worker failed to install."));
        } else {
          worker.removeEventListener("statechange", changed);
          worker = next;
          worker.addEventListener("statechange", changed);
          changed();
        }
      }
    };

    const timeout = setTimeout(
      () => finish(new Error("The push worker did not activate.")),
      WORKER_ACTIVATION_TIMEOUT_MS,
    );

    worker.addEventListener("statechange", changed);
    changed();
  });
}

/** Whether `subscription` was made for `key`; unknown (no options) counts as the same. */
function subscribedWithKey(subscription: Subscription, key: Uint8Array): boolean {
  const current = subscription.options?.applicationServerKey;

  if (current == null) return true;

  const bytes = new Uint8Array(current);

  return bytes.length === key.length && bytes.every((byte, index) => byte === key[index]);
}

/** What a save names besides the subscription (see `savePushSubscription`). */
interface SaveConditions {
  readonly replaceSubscriptionId?: number;
  readonly expectedUserId?: number;
}

/**
 * Saves `subscription`. With `replaceSubscriptionId` the server swaps it in for that saved row in
 * one write, or answers `NotFound` (creating nothing) once the row is gone. With `expectedUserId`
 * it answers `Conflict` (creating nothing) when someone else is signed in.
 */
async function savePushSubscription(
  subscription: Subscription,
  deviceClass: DeviceClass,
  api: PushEnrollmentApi,
  { replaceSubscriptionId, expectedUserId }: SaveConditions = {},
): Promise<PushSubscriptionList> {
  const json = subscription.toJSON();
  const p256dhKey = json.keys?.p256dh;
  const authKey = json.keys?.auth;

  if (p256dhKey === undefined || authKey === undefined) {
    throw new Error("The browser did not provide push encryption keys.");
  }

  const body: CreatePushSubscription = {
    endpoint: subscription.endpoint,
    p256dhKey,
    authKey,
    deviceClass,
  };

  if (replaceSubscriptionId !== undefined) body.replaceSubscriptionId = replaceSubscriptionId;

  if (expectedUserId !== undefined) body.expectedUserId = expectedUserId;

  return api.createPushSubscription(body);
}

/** `request`'s answer, or null when someone else is signed in now (a `Conflict`). */
async function unlessSignedInElsewhere<T>(request: Promise<T>): Promise<T | null> {
  try {
    return await request;
  } catch (error) {
    if (error instanceof ActionError && error.tag === "Conflict") return null;

    throw error;
  }
}

/**
 * Saves `subscription` in place of `userId`'s row `replaceSubscriptionId`, and remembers the row
 * it became. When that row is gone the device was removed elsewhere, and it stays removed: the
 * server created nothing, and nothing is remembered. When someone else is signed in now this
 * rejects with the server's `Conflict`, saving nothing.
 */
async function replaceSaved(
  subscription: Subscription,
  deviceClass: DeviceClass,
  api: PushEnrollmentApi,
  replaceSubscriptionId: number,
  userId: number,
): Promise<void> {
  try {
    const list = await savePushSubscription(subscription, deviceClass, api, {
      replaceSubscriptionId,
      expectedUserId: userId,
    });

    rememberEnrolled(userId, list, subscription.endpoint);
  } catch (error) {
    if (!(error instanceof ActionError && error.tag === "NotFound")) throw error;

    clearRecord(enrolledKey(userId));
  }
}

/**
 * Saves again the subscription of `userId`, who signed out on this browser and is back, and
 * resolves whether it was saved. The save names `userId`, so a tab still showing them after
 * someone else signed in (a `Conflict`) saves nothing and resolves false: never enroll this
 * browser for the person signed in now on another's behalf.
 */
async function restoreSignedOut(
  subscription: Subscription,
  deviceClass: DeviceClass,
  api: PushEnrollmentApi,
  userId: number,
): Promise<boolean> {
  try {
    const list = await savePushSubscription(subscription, deviceClass, api, {
      expectedUserId: userId,
    });

    rememberEnrolled(userId, list, subscription.endpoint);

    return true;
  } catch (error) {
    if (error instanceof ActionError && error.tag === "Conflict") return false;

    throw error;
  }
}

/**
 * The small records that let push enrollment pick up where it stopped across page loads. Every
 * access tolerates storage that is missing, full or blocked: losing one only skips a repair.
 */
const SIGNED_OUT_KEY = "smartfire.push.signedOut";

/**
 * Where the pending rotation of `ownerId`, the account whose saved row it replaces, is kept. Each
 * account has its own, so another account signed in here never reads, finishes, drops or
 * overwrites it: only that account's session can replace its row.
 */
function rotationKey(ownerId: number): string {
  return `smartfire.push.rotation.${ownerId}`;
}

/**
 * Where the subscription this browser last saved for `userId` is kept. It outlives the page, so
 * a subscription the browser changed or dropped with no window open (nothing heard it happen)
 * still takes the place of the row it had.
 */
const ENROLLED_PREFIX = "smartfire.push.enrolled.";

function enrolledKey(userId: number): string {
  return `${ENROLLED_PREFIX}${userId}`;
}

/** A key rotation that unsubscribed `oldEndpoint` and hasn't yet replaced its saved row. */
interface PendingRotation {
  readonly oldId: number;
  readonly oldEndpoint: string;
}

/** The saved row the server last confirmed for this browser, and the endpoint it was saved under. */
interface EnrolledPush {
  readonly id: number;
  readonly endpoint: string;
}

/** This browser signed `userId` out while it still held a subscription to `endpoint`. */
interface SignedOutPush {
  readonly userId: number;
  readonly endpoint: string;
}

const isRotation = struct({ oldId: isInt, oldEndpoint: isString });

const isSignedOutPush: Guard<SignedOutPush> = struct({ userId: isInt, endpoint: isString });

const isEnrolledPush: Guard<EnrolledPush> = struct({ id: isInt, endpoint: isString });

/** The stored record under `key`, or null when there's none or storage is out of reach. */
function readRecord(key: string): string | null {
  try {
    return globalThis.localStorage?.getItem(key) ?? null;
  } catch {
    return null;
  }
}

function writeRecord(key: string, value: PendingRotation | SignedOutPush | EnrolledPush): void {
  try {
    globalThis.localStorage?.setItem(key, JSON.stringify(value));
  } catch {
    // Without storage the next refresh can't resume; it starts over instead.
  }
}

function clearRecord(key: string): void {
  try {
    globalThis.localStorage?.removeItem(key);
  } catch {
    // Nothing to clear.
  }
}

/** `ownerId`'s pending rotation, if any. */
function pendingRotation(ownerId: number): PendingRotation | null {
  const record = readRecord(rotationKey(ownerId));

  return Option.getOrNull(parseWith(record, isRotation));
}

function signedOutPush(): SignedOutPush | null {
  const record = readRecord(SIGNED_OUT_KEY);

  return Option.getOrNull(parseWith(record, isSignedOutPush));
}

type SavedRow = PushSubscriptionList["pushSubscriptions"][number];

/** Remembers the row `list`, the server's answer to a save, has for `endpoint` as `userId`'s. */
function rememberEnrolled(userId: number, list: PushSubscriptionList, endpoint: string): void {
  const row = list.pushSubscriptions.find((saved) => saved.endpoint === endpoint);

  if (row === undefined) {
    clearRecord(enrolledKey(userId));
  } else {
    writeRecord(enrolledKey(userId), { id: row.id, endpoint });
  }
}

/**
 * The row of `list` this browser last saved for `userId`, if the server still has it. A record
 * of a row it no longer lists is dropped: the device was removed elsewhere, and stays removed.
 */
function enrolledRow(userId: number, list: PushSubscriptionList): SavedRow | undefined {
  const record = readRecord(enrolledKey(userId));
  const enrolled = Option.getOrNull(parseWith(record, isEnrolledPush));

  const row =
    enrolled === null
      ? undefined
      : list.pushSubscriptions.find(
          (saved) => saved.id === enrolled.id && saved.endpoint === enrolled.endpoint,
        );

  if (record !== null && row === undefined) clearRecord(enrolledKey(userId));

  return row;
}

/** Forgets the row every account was saved under here, except `keptFor`'s. */
function forgetEnrolled(keptFor: number | null = null): void {
  const kept = keptFor === null ? null : enrolledKey(keptFor);

  for (const key of enrolledKeys()) {
    if (key !== kept) clearRecord(key);
  }
}

/** Drops the record of a row saved under `endpoint`, which the server just removed. */
function forgetEnrolledEndpoint(endpoint: string): void {
  for (const key of enrolledKeys()) {
    const enrolled = Option.getOrNull(parseWith(readRecord(key), isEnrolledPush));

    if (enrolled?.endpoint === endpoint) clearRecord(key);
  }
}

function enrolledKeys(): string[] {
  try {
    const storage = globalThis.localStorage;
    const keys = Array.from({ length: storage?.length ?? 0 }, (_, index) => storage?.key(index));

    return keys.filter(isString).filter((key) => key.startsWith(ENROLLED_PREFIX));
  } catch {
    return [];
  }
}

/**
 * Replaces `ownerId`'s saved row `oldId` with a subscription for `key`: drops `current` when it
 * was made for another key (only once the worker is fully active), subscribes again when needed,
 * then saves in place of `oldId`. The pending-rotation record, written before any unsubscribe,
 * lets an interrupted run finish later; it stays when someone else signed in before the save.
 * Resolves false when it should be tried again.
 */
async function rotate(
  registration: PushRegistration,
  current: Subscription | null,
  key: Uint8Array<ArrayBuffer>,
  ownerId: number,
  oldId: number,
  deviceClass: DeviceClass,
  api: PushEnrollmentApi,
): Promise<boolean> {
  let subscription = current;

  if (subscription !== null && !subscribedWithKey(subscription, key)) {
    // Unsubscribing under a worker that isn't active yet could leave nothing to subscribe with.
    if (registration.active?.state !== "activated") return false;

    writeRecord(rotationKey(ownerId), { oldId, oldEndpoint: subscription.endpoint });
    await subscription.unsubscribe();
    subscription = null;
  }

  subscription ??= await registration.pushManager.subscribe({
    userVisibleOnly: true,
    applicationServerKey: key,
  });

  await replaceSaved(subscription, deviceClass, api, oldId, ownerId);
  clearRecord(rotationKey(ownerId));

  return true;
}

/**
 * After this browser signed out on the server, unsubscribes. When the server removed a saved
 * subscription with the session, `ownerId` is the account it named as that row's owner, and
 * this first remembers it; only a failed unsubscribe leaves the record, so that account (and no
 * other) signing back in here saves that subscription again. Nothing is remembered without the
 * server's word on whose row it was, nor for a device the server no longer listed (removed from
 * another one): it stays removed. The row the browser was saved under is forgotten either way.
 */
export async function releasePushAfterSignOut(
  subscription: Pick<PushSubscription, "endpoint" | "unsubscribe"> | null,
  ownerId: number | null,
): Promise<void> {
  clearRecord(SIGNED_OUT_KEY);
  forgetEnrolled();

  if (subscription === null) return;

  if (ownerId !== null)
    writeRecord(SIGNED_OUT_KEY, { userId: ownerId, endpoint: subscription.endpoint });

  if (await subscription.unsubscribe().catch(() => false)) clearRecord(SIGNED_OUT_KEY);
}

/** What the server answered signing this browser out (`DELETE /api/v1/session`). */
export type SignOutAnswer = AuthResponse;

/** A sign-out the server confirmed: where it sends the browser next, when it said. */
export interface SignedOutHere {
  readonly location: string | null;
}

/**
 * The account whose saved subscription signing out removed, as the server named it: the
 * session's owner, who isn't always the person this tab shows. Null when it removed none, or
 * when the server (an older release) didn't say whose it was.
 */
function removedFor(answer: SignOutAnswer | null): number | null {
  if (answer?.kind !== "navigate" || answer.pushSubscriptionRemoved !== true) return null;

  return answer.pushSubscriptionOwnerId ?? null;
}

/** Said when the server refused a sign-out without a reason. */
const SIGN_OUT_REFUSED = "Couldn't sign out. Try again.";

/** The server kept the session (a rate limit or a blocked address answers `kind: "error"`). */
function signOutRefusal(answer: SignOutAnswer): ActionError {
  if (answer.kind !== "error") return new ActionError("Refused", SIGN_OUT_REFUSED);

  const { fieldErrors } = answer;
  const message = fieldErrors.base?.[0] ?? Object.values(fieldErrors).flat()[0];

  return new ActionError("Refused", message ?? SIGN_OUT_REFUSED, fieldErrors);
}

/**
 * Signs this browser out with `runSignOut`, sending its push subscription's endpoint so the
 * server drops the saved row with the session, then unsubscribes. It holds the enrollment lock
 * from reading the subscription to unsubscribing, so a key rotation in flight (in any tab)
 * finishes first and the endpoint sent is the one the browser ends up holding.
 *
 * Only a `navigate` answer (or `Unauthorized`: already signed out) counts as signed out. Any
 * other answer means the server kept the session: this rejects with its message and leaves the
 * subscription alone. A subscription the browser fails to drop is remembered for the account the
 * server says it removed the row of, never for the one this tab happens to show.
 */
export async function signOutWithPushCleanup(
  runSignOut: (endpoint: string | null) => Promise<SignOutAnswer>,
  browser = pushBrowser(),
): Promise<SignedOutHere> {
  return withPushLock(async () => {
    const registration = await browser?.currentRegistration().catch(() => undefined);
    const current = () => registration?.pushManager.getSubscription().catch(() => null) ?? null;
    const subscription = await current();
    let answer: SignOutAnswer | null = null;

    try {
      answer = await runSignOut(subscription?.endpoint ?? null);
    } catch (error) {
      if (!(error instanceof ActionError && error.tag === "Unauthorized")) throw error;
    }

    if (answer !== null && answer.kind !== "navigate") throw signOutRefusal(answer);

    signOutEpoch += 1;

    await releasePushAfterSignOut(subscription, removedFor(answer)).catch(() => undefined);

    // Defensive: a subscription some other path made meanwhile belongs to nobody now.
    const after = await current();

    if (after !== null && after.endpoint !== subscription?.endpoint) {
      await after.unsubscribe().catch(() => false);
    }

    return { location: answer?.location ?? null };
  });
}

/** Removes the server's row for `endpoint` when it's still listed; returns the list after. */
async function forgetEndpoint(
  list: PushSubscriptionList,
  endpoint: string,
  api: PushEnrollmentApi,
): Promise<PushSubscriptionList> {
  const row = list.pushSubscriptions.find((subscription) => subscription.endpoint === endpoint);

  return row === undefined ? list : api.removePushSubscription(row.id);
}

/**
 * Re-saves this browser's push subscription, if the server still lists it, and replaces one made
 * for an old server key. Each save names the row it refreshes, so a device removed from another
 * one meanwhile stays removed; one the server no longer lists stays unsaved. Finishes a key
 * rotation an earlier page load left halfway, and saves again the subscription of the account
 * that signed out here when that same account signs back in. Every read and save names the
 * account this tab shows, so a tab left showing one after someone else signed in changes nothing.
 * Runs under the enrollment lock, and not at all once this page signed out while it waited.
 *
 * A subscription the server doesn't list takes the place of the row this browser had, and is
 * never saved as a new device. `replaced` names the subscriptions the browser just swapped for
 * the current one, oldest first; without them (it changed while no window was open) the row is
 * the one this browser last saved for the account. That row also gets a new subscription when the
 * browser dropped its own.
 * Resolves false when it couldn't finish.
 */
export async function tryRefreshPushSubscription(
  browser = pushBrowser(),
  api: PushEnrollmentApi = settings,
  replaced: string | readonly string[] | null = null,
): Promise<boolean> {
  const epoch = signOutEpoch;
  const replacedEndpoints = isString(replaced) ? [replaced] : (replaced ?? []);

  return withPushLock(() =>
    // Signed out here while this waited: the account it would save for has left.
    signOutEpoch === epoch
      ? refreshPushSubscription(browser, api, replacedEndpoints)
      : Promise.resolve(true),
  );
}

async function refreshPushSubscription(
  browser: PushBrowser | null,
  api: PushEnrollmentApi,
  replacedEndpoints: readonly string[],
): Promise<boolean> {
  const me = store.getState().me;

  if (me === null || browser === null || browser.permission() !== "granted") return true;

  const userId = me.user.id;

  try {
    const registration = await browser.currentRegistration();

    if (registration === undefined) return true;

    const subscription = await registration.pushManager.getSubscription();
    // Asks for this tab's account. When someone else is signed in now, that account has nothing
    // to refresh here, and their records and subscription stay as they are.
    const list = await unlessSignedInElsewhere(api.pushSubscriptions(userId));

    if (list === null) return true;

    // This account is the one signed in: what an earlier one saved here is no longer this
    // browser's to replace.
    forgetEnrolled(userId);

    const signedOut = signedOutPush();

    if (signedOut !== null && (signedOut.userId !== userId || subscription === null)) {
      // Someone else signed in, or nothing is left to save: never enroll on their behalf.
      clearRecord(SIGNED_OUT_KEY);
    }

    const rotation = pendingRotation(userId);

    if (rotation !== null) {
      if (!list.pushSubscriptions.some((saved) => saved.id === rotation.oldId)) {
        // Replaced already, or the device was removed elsewhere: nothing left to finish.
        clearRecord(rotationKey(userId));
      } else {
        const { publicKey } = await api.pushPublicKey();

        if (publicKey === null) return true;

        return await rotate(
          registration,
          subscription,
          applicationServerKey(publicKey),
          userId,
          rotation.oldId,
          browser.deviceClass,
          api,
        );
      }
    }

    const enrolled = enrolledRow(userId, list);

    if (subscription === null) {
      if (enrolled === undefined) return true;

      // The browser dropped the subscription the server still pushes to: its row gets a new one.
      const { publicKey } = await api.pushPublicKey();

      if (publicKey === null) return true;

      return await rotate(
        registration,
        null,
        applicationServerKey(publicKey),
        userId,
        enrolled.id,
        browser.deviceClass,
        api,
      );
    }

    const saved = list.pushSubscriptions.find((row) => row.endpoint === subscription.endpoint);

    if (saved === undefined) {
      const replaced = replacedRow(list, replacedEndpoints) ?? enrolled;

      if (replaced !== undefined) {
        // The browser swapped this account's subscription for a new one, which takes its row.
        await replaceSaved(subscription, browser.deviceClass, api, replaced.id, userId);
        clearRecord(SIGNED_OUT_KEY);

        return true;
      }

      if (signedOut?.userId === userId && signedOut.endpoint === subscription.endpoint) {
        // The same person signed back in on this browser: its subscription is theirs again.
        const restored = await restoreSignedOut(subscription, browser.deviceClass, api, userId);

        // Someone else signed in since this tab read the list: keep the record, so the person
        // who signed out here is still restored when they sign back in.
        if (!restored) return true;
      }

      clearRecord(SIGNED_OUT_KEY);

      return true;
    }

    clearRecord(SIGNED_OUT_KEY);

    const publicKey =
      subscription.options?.applicationServerKey == null
        ? null
        : (await api.pushPublicKey()).publicKey;

    const key = publicKey === null ? null : applicationServerKey(publicKey);

    if (key === null || subscribedWithKey(subscription, key)) {
      await replaceSaved(subscription, browser.deviceClass, api, saved.id, userId);

      return true;
    }

    return await rotate(
      registration,
      subscription,
      key,
      userId,
      saved.id,
      browser.deviceClass,
      api,
    );
  } catch {
    return false;
  }
}

/** The row of `list` saved under the first of `endpoints` it still has. */
function replacedRow(
  list: PushSubscriptionList,
  endpoints: readonly string[],
): SavedRow | undefined {
  for (const endpoint of endpoints) {
    const row = list.pushSubscriptions.find((saved) => saved.endpoint === endpoint);

    if (row !== undefined) return row;
  }

  return undefined;
}

/** How often showing the tab again may re-save its push subscription. */
export const PUSH_REFRESH_INTERVAL_MS = 10 * 60_000;

/** The page events `keepPushSubscriptionFresh` listens to. */
export type VisibilitySource = Pick<
  Document,
  "visibilityState" | "addEventListener" | "removeEventListener"
>;

type Listening = Pick<EventTarget, "addEventListener" | "removeEventListener">;

/** The moments, besides the page being shown, at which a push subscription may need repair. */
export interface PushRefreshSources {
  /** The window: `online` when the browser regains its network. */
  readonly view: Listening;
  /** `navigator.serviceWorker`: `controllerchange`, and what the worker says. */
  readonly worker: Listening | null;
  /** Calls `listener` each time sync comes back from a dropped connection. */
  readonly onReconnect: (listener: () => void) => () => void;
}

/** Calls `listener` when sync comes back from a dropped connection, not when it first connects. */
export function onSyncReconnect(listener: () => void): () => void {
  return store.subscribe((state, previous) => {
    if (
      state.connection === "online" &&
      (previous.connection === "reconnecting" || previous.connection === "offline")
    ) {
      listener();
    }
  });
}

function browserPushSources(): PushRefreshSources {
  return {
    view: window,
    worker: navigator.serviceWorker ?? null,
    onReconnect: onSyncReconnect,
  };
}

/**
 * Re-saves the push subscription now, and again at most once per `PUSH_REFRESH_INTERVAL_MS` after
 * one that finished: when the page is shown again, the browser comes back online, a new worker
 * takes over or sync reconnects, and once that long has passed while the page stays visible. An
 * installed phone app that stays in memory for days still repairs its subscription this way. When
 * the worker says the browser changed the subscription, the new one is saved at once in place of
 * the ones it replaced. A refresh that failed (offline) is tried again at the next of these
 * moments. Returns a function that stops listening.
 */
export function keepPushSubscriptionFresh(
  page: VisibilitySource = document,
  now: () => number = Date.now,
  refresh: (replacedEndpoints: readonly string[]) => Promise<boolean> = (replacedEndpoints) =>
    tryRefreshPushSubscription(pushBrowser(), settings, replacedEndpoints),
  sources: PushRefreshSources = browserPushSources(),
): () => void {
  let refreshedAt: number | null = null;
  let inFlight = false;
  // A subscription the browser changed and no refresh has saved yet.
  let changed = false;
  let changedInFlight = false;
  // The endpoints it replaced since, oldest first. The server's row is under one of them, and
  // which depends on how far a refresh under way had got.
  let replaced: readonly string[] = [];
  let timer: ReturnType<typeof setTimeout> | undefined;

  const run = () => {
    const sent = replaced;

    inFlight = true;
    changedInFlight = false;
    void Promise.resolve(sent)
      .then(refresh)
      .catch(() => false)
      .then((finished) => {
        inFlight = false;

        if (finished) refreshedAt = now();

        if (changedInFlight) {
          // The refresh may have read the subscription before the browser changed it.
          run();
        } else if (finished) {
          changed = false;
          replaced = replaced.filter((endpoint) => !sent.includes(endpoint));
        }
      });
  };

  run();

  /** Refreshes unless one is under way or finished too recently; a change never waits. */
  const due = () => {
    if (
      inFlight ||
      (!changed && refreshedAt !== null && now() - refreshedAt < PUSH_REFRESH_INTERVAL_MS)
    )
      return;

    run();
  };

  const shown = () => {
    if (page.visibilityState === "visible") due();
  };

  /**
   * Refreshes a page left visible once a refresh is due, then looks again when the next one is:
   * an interval after the last one finished, or a whole interval on while one is already due
   * (the page is hidden, or the refresh is under way or failing).
   */
  const tick = () => {
    shown();

    const left = refreshedAt === null ? 0 : refreshedAt + PUSH_REFRESH_INTERVAL_MS - now();
    const soon = left > 0 && left < PUSH_REFRESH_INTERVAL_MS;

    timer = setTimeout(tick, soon ? left : PUSH_REFRESH_INTERVAL_MS);
  };

  const heard = (event: Event) => {
    const change = event instanceof MessageEvent ? pushSubscriptionChange(event) : null;

    if (change === null) return;

    const { replacedEndpoint } = change;

    changed = true;

    if (replacedEndpoint !== null && !replaced.includes(replacedEndpoint))
      replaced = [...replaced, replacedEndpoint];

    if (inFlight) {
      changedInFlight = true;
    } else {
      run();
    }
  };

  timer = setTimeout(tick, PUSH_REFRESH_INTERVAL_MS);

  const stopReconnect = sources.onReconnect(due);

  page.addEventListener("visibilitychange", shown);
  sources.view.addEventListener("online", due);
  sources.worker?.addEventListener("controllerchange", due);
  sources.worker?.addEventListener("message", heard);

  return () => {
    clearTimeout(timer);
    stopReconnect();
    page.removeEventListener("visibilitychange", shown);
    sources.view.removeEventListener("online", due);
    sources.worker?.removeEventListener("controllerchange", due);
    sources.worker?.removeEventListener("message", heard);
  };
}

/** Said when the browser's session changed hands while enabling waited. */
const SIGNED_IN_ELSEWHERE = "Someone else signed in on this browser. Reload the page to continue.";

/** Said when the page doesn't know yet whose account it would enable push for. */
const ACCOUNT_UNKNOWN = "Couldn't tell who is signed in. Reload the page and try again.";

/**
 * Call directly in the click handler. The permission request runs before the first await,
 * preserving browser user activation; mounting or inspecting state never prompts. `userId` is the
 * person this tab shows, captured at the click: every server read and save names it, so a switch
 * of account in another tab while the prompt is open changes and enrolls nothing. Without it this
 * fails before prompting rather than enroll whoever is signed in by the time it saves.
 */
export async function enablePushNotifications(
  browser = pushBrowser(),
  api: PushEnrollmentApi = settings,
  userId: number | null = signedInUserId(),
): Promise<PushEnrollmentOutcome> {
  if (browser === null) return { kind: "unsupported" };

  if (userId === null) return { kind: "failed", message: ACCOUNT_UNKNOWN, accountUnknown: true };

  // A sign-out while the permission prompt is open stops this too.
  const epoch = signOutEpoch;

  try {
    const permission = browser.permission();
    const granted = permission === "default" ? await browser.requestPermission() : permission;

    if (granted !== "granted") return { kind: "denied", permission: granted };

    return await withPushLock(() =>
      signOutEpoch === epoch
        ? subscribeAndSave(browser, api, userId)
        : Promise.resolve<PushEnrollmentOutcome>({
            kind: "failed",
            message: "This browser signed out.",
          }),
    );
  } catch (error) {
    return {
      kind: "failed",
      message: error instanceof Error ? error.message : "Couldn't enable push notifications.",
    };
  }
}

/** Saves `subscription` for `userId`. Null when someone else is signed in now: nothing was saved. */
function saveFor(
  subscription: Subscription,
  deviceClass: DeviceClass,
  api: PushEnrollmentApi,
  userId: number,
): Promise<PushSubscriptionList | null> {
  return unlessSignedInElsewhere(
    savePushSubscription(subscription, deviceClass, api, { expectedUserId: userId }),
  );
}

/** The rest of enabling, once permission is granted: runs under the enrollment lock. */
async function subscribeAndSave(
  browser: PushBrowser,
  api: PushEnrollmentApi,
  userId: number,
): Promise<PushEnrollmentOutcome> {
  const { publicKey } = await api.pushPublicKey();

  if (publicKey === null)
    return { kind: "failed", message: "Push notifications are not configured." };

  const key = applicationServerKey(publicKey);
  const registration = await browser.register();

  await selectedWorker(registration, browser);

  let existing = await registration.pushManager.getSubscription();
  let replaced: string | null = null;

  // A subscription made for an earlier VAPID key never receives this server's pushes.
  if (existing !== null && !subscribedWithKey(existing, key)) {
    const oldEndpoint = existing.endpoint;
    // Without this account's saved rows the old one couldn't be replaced later: fail before
    // unsubscribing, as when someone else is signed in now (their rows would lack it).
    const list = await unlessSignedInElsewhere(api.pushSubscriptions(userId));

    if (list === null) return { kind: "failed", message: SIGNED_IN_ELSEWHERE };

    const saved = list.pushSubscriptions.find((row) => row.endpoint === oldEndpoint);

    // As in a background rotation: a page closed after the unsubscribe can still finish it.
    if (saved !== undefined) writeRecord(rotationKey(userId), { oldId: saved.id, oldEndpoint });

    await existing.unsubscribe();
    replaced = existing.endpoint;
    existing = null;
  }

  const created = existing === null;

  const subscription =
    existing ??
    (await registration.pushManager.subscribe({
      userVisibleOnly: true,
      applicationServerKey: key,
    }));

  const listed = await saveFor(subscription, browser.deviceClass, api, userId);

  if (listed === null) {
    // No saved row names a subscription made just now, so it goes; one the browser already held
    // stays for its owner. A pending rotation's record stays too, for that account's refresh.
    if (created) await subscription.unsubscribe().catch(() => false);

    return { kind: "failed", message: SIGNED_IN_ELSEWHERE };
  }

  let list = listed;

  forgetEnrolled(userId);
  rememberEnrolled(userId, list, subscription.endpoint);

  // A rotation of this account's that an earlier page load left halfway already unsubscribed
  // its endpoint. Another account's rotation stays for that account to finish.
  replaced ??= pendingRotation(userId)?.oldEndpoint ?? null;
  clearRecord(rotationKey(userId));
  clearRecord(SIGNED_OUT_KEY);

  // The replaced endpoint's row would only fail; a failure to drop it leaves it listed.
  if (replaced !== null && replaced !== subscription.endpoint)
    list = await forgetEndpoint(list, replaced, api).catch(() => list);

  return { kind: "enabled", list, endpoint: subscription.endpoint };
}

/**
 * Called after the server removes a device; other browsers' subscriptions stay untouched. Runs
 * under the enrollment lock, so it reads the subscription a rotation or refresh left behind.
 */
export async function unsubscribePushEndpoint(
  endpoint: string,
  browser = pushBrowser(),
): Promise<void> {
  if (browser === null) return;

  await withPushLock(async () => {
    forgetEnrolledEndpoint(endpoint);

    const registration = await browser.currentRegistration();
    const subscription = (await registration?.pushManager.getSubscription()) ?? null;

    if (subscription?.endpoint === endpoint) await subscription.unsubscribe();
  });
}
