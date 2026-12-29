/**
 * Workspace administration (S7): the classic account pages' twin under `/admin/*`, kept per world
 * so `reset()` starts it over. The viewer is an administrator, as in the seed. People come from
 * the world's users (bots and deactivated people left out, banned people shown, as administrators
 * see them); the admin-only facts (email, two-step sign-in, Google) live here.
 */
import {
  agentGuidelinesError,
  descriptionError,
  vanitySlugError,
} from "../../src/features/admin/workspace-identity.ts";
import type { AfkPolicy } from "../../src/gen/AfkPolicy.ts";
import type { ApiError } from "../../src/gen/ApiError.ts";
import type { AuditLogEntry } from "../../src/gen/AuditLogEntry.ts";
import type { AuditLogPage } from "../../src/gen/AuditLogPage.ts";
import type { Icon } from "../../src/gen/Icon.ts";
import type { IntegrationsHealth } from "../../src/gen/IntegrationsHealth.ts";
import type { Person } from "../../src/gen/Person.ts";
import type { SignInWorkspace } from "../../src/gen/SignInWorkspace.ts";
import type { SudoMethod } from "../../src/gen/SudoMethod.ts";
import type { SudoResponse } from "../../src/gen/SudoResponse.ts";
import type { SudoRetry } from "../../src/gen/SudoRetry.ts";
import type { Workspace } from "../../src/gen/Workspace.ts";
import type { WorkspaceBranding } from "../../src/gen/WorkspaceBranding.ts";
import type { WorkspaceIcon } from "../../src/gen/WorkspaceIcon.ts";
import { HttpError, noContent, notFound, ok, validation } from "../http.ts";
import { booleanField, field, intField, isRecord, type Json, stringField } from "../json.ts";
import { rowTimestamp, timestamp, VIEWER_ID, type World } from "../seed.ts";
import { MOCK_TOTP, RATE_ALERT } from "./account.ts";
import { firstId, type Route, route, type S2Context } from "./context.ts";
import { customIcon } from "./emoji.ts";
import { checkProfileImage, type ProfileImage, readProfileImage } from "./profile-image.ts";
import { MOCK_PASSWORD } from "./settings.ts";
import type { UploadedIconFile, Uploads } from "./uploads.ts";

/** Facts about a person only administrators see. */
interface Private {
  readonly emailAddress: string;
  twoFactorEnabled: boolean;
  googleIdentityEmail: string | null;
  offerGoogleEmailLink: boolean;
}

type Image = ProfileImage;

const STORAGE_LIMITS = [
  ["storageMaxFileBytes", "storage_max_file_bytes", 1024, 50 * 1024 * 1024],
  ["storageQuotaBytes", "storage_quota_bytes", 0, 10 * 1024 * 1024 * 1024],
] as const;

interface State {
  afkPolicy: AfkPolicy;
  name: string;
  logo: Image | null;
  banner: Image | null;
  invite_splash: Image | null;
  joinCode: string;
  description: string;
  agentGuidelines: string;
  vanitySlug: string | null;
  defaultSummaryAgentId: number | null;
  storageMaxFileBytes: number;
  storageQuotaBytes: number;
  restrict: boolean;
  uploadLimitBytes: number;
  stageAudienceBudget: number;
  memberAgentsEnabled: boolean;
  memberAgentLimit: number;
  agentPingTrustDefault: Workspace["agentPingTrustDefault"];
  css: string | null;
  icons: WorkspaceIcon[];
  /** The signed id of each uploaded icon's file, by name (the seeded icon has none). */
  iconFiles: Map<string, string>;
  /** How many animated icons the workspace may hold (`animated_emoji_limit`). */
  animatedIconLimit: number;
  nextIconId: number;
  removed: Set<number>;
  people: Map<number, Private>;
  audit: AuditLogEntry[];
  nextAuditId: number;
}

const ACTIONS = [
  "account.settings.change",
  "account.join_code.reset",
  "account.custom_styles.change",
  "user.role.change",
  "user.deactivate",
  "two_factor.reset",
  "workspace_icon.create",
  "workspace_icon.destroy",
  "google.sign_in.link_allow",
  "google.sign_in.unlink",
];

const TARGET_TYPES = ["Account", "User", "WorkspaceIcon"];

const ICON_NAME = /^[a-z0-9_]{2,32}$/;

/** What a workspace icon may be: still SVG or PNG, or a GIF or WebP that may move. */
const ICON_TYPES = new Set(["image/svg+xml", "image/png", "image/gif", "image/webp"]);

const ICON_MAX_BYTES = 256 * 1024;

/** The server's default `animated_emoji_limit`. */
const ANIMATED_ICON_LIMIT = 250;

/** An icon upload's file as checked: the server's refusal, if any, and whether it moves. */
interface IconImage {
  readonly error?: string;
  readonly animated: boolean;
}

/** The wire tag of a refused change (plain data here: Effect stays out of the mock). */
const VALIDATION: ApiError["_tag"] = "Validation";

const SUDO_REQUIRED = "SudoRequired" satisfies ApiError["_tag"];

/** The mock's one signed-in session, as the sudo replies name it. */
const SESSION = 1;

/** The classic page's refusal, a 422 naming no field. */
const refusal = (message: string): HttpError =>
  new HttpError(422, { _tag: VALIDATION, message, fields: {} });

/** A 422 with the classic form's messages by field. */
const invalid = (fields: Readonly<Record<string, readonly string[]>>): HttpError =>
  new HttpError(422, {
    _tag: VALIDATION,
    message: `Validation failed: ${Object.values(fields).flat().join(", ")}`,
    fields: Object.fromEntries(Object.entries(fields).map(([key, value]) => [key, [...value]])),
  });

function initialState(world: World, now: number): State {
  const people = new Map<number, Private>();

  for (const user of world.users.values()) {
    const first = user.name.split(" ")[0]?.toLowerCase() ?? `user${user.id}`;

    people.set(user.id, {
      emailAddress: `${first}@smartdata.example`,
      twoFactorEnabled: user.id % 2 === 0,
      googleIdentityEmail: user.id === 3 ? `${first}@gmail.example` : null,
      offerGoogleEmailLink: user.id === 4,
    });
  }

  const viewer = world.users.get(VIEWER_ID)?.name ?? "You";

  return {
    afkPolicy: { roomId: null, timeoutMinutes: 5 },
    name: "Smart Data",
    logo: null,
    banner: null,
    invite_splash: null,
    joinCode: "mock-join-code",
    description: "",
    agentGuidelines: "",
    vanitySlug: null,
    defaultSummaryAgentId: null,
    storageMaxFileBytes: 10 * 1024 * 1024,
    storageQuotaBytes: 100 * 1024 * 1024,
    restrict: false,
    uploadLimitBytes: 100 * 1024 * 1024,
    stageAudienceBudget: 300,
    memberAgentsEnabled: true,
    memberAgentLimit: 3,
    agentPingTrustDefault: "everyone",
    css: null,
    icons: [
      {
        id: 1,
        name: "smartdata",
        title: "Smart Data",
        creatorName: viewer,
        imageUrl: "/icons/smartdata",
        animated: false,
        stillUrl: "/icons/smartdata",
      },
    ],
    iconFiles: new Map(),
    animatedIconLimit: ANIMATED_ICON_LIMIT,
    nextIconId: 2,
    removed: new Set(),
    people,
    audit: [
      {
        id: 1,
        createdAt: timestamp(now - 2 * 86_400_000),
        action: "account.settings.change",
        actor: viewer,
        target: "Smart Data",
        targetType: "Account",
        changes: "name: Campfire → Smart Data",
        ipAddress: "203.0.113.9",
      },
    ],
    nextAuditId: 2,
  };
}

/** The admin module. */
export interface AdminModule {
  readonly routes: readonly Route[];
  /**
   * While on, the writes the classic pages guard with the password answer `SudoRequired`, until a
   * confirmation through `/sudo` (the mock password or `123456`; a value starting `limit` is rate
   * limited). `methods` are the ways the viewer may confirm (the password alone by default); a
   * Google confirmation succeeds at once unless `googleRefuses`.
   */
  /**
   * Lapses (or renews) the confirmation, offering `methods`; `retry` is a request the server's
   * classic gate held meanwhile (a full page sent to `/app/sudo/new`), for its answers to name.
   */
  lapseSudo(
    on: boolean,
    methods?: readonly SudoMethod[],
    googleRefuses?: boolean,
    retry?: SudoRetry | null,
  ): void;
  /** Throws `SudoRequired` while the confirmation has lapsed, for the bot pages' guarded writes. */
  readonly requireSudo: () => void;
  /**
   * Notes the API request being handled (`method`, `path` with its query) and the SPA page it came
   * from, so a write `requireSudo` holds becomes the pending request, as `require_sudo_mode` keeps.
   */
  noteRequest(method: string, path: string, origin: string): void;
  /** The workspace's name, logo and banner, for the boot JSON. */
  readonly branding: () => WorkspaceBranding;
  readonly publicBranding: () => SignInWorkspace;
  /** The workspace's description, for the signed-out boot. */
  readonly afkPolicy: () => AfkPolicy;
  readonly description: () => string;
  readonly customStyles: () => string | null;
  readonly roomCreationRestricted: () => boolean;
  readonly uploadLimitBytes: () => number;
  readonly storageLimits: () => { maxFileBytes: number; quotaBytes: number };
  readonly stageAudienceBudget: () => number;
  readonly memberAgentPolicy: () => {
    enabled: boolean;
    limit: number;
    pingTrustDefault: Workspace["agentPingTrustDefault"];
  };
  readonly hasIcon: (name: string) => boolean;
  /** The icons uploaded here, as `:name:` resolves them in reactions and the picker. */
  readonly uploadedIcons: () => readonly Icon[];
  /** An uploaded icon's file, for `/icons/:name`; `null` for any other name. */
  readonly iconFile: (name: string) => UploadedIconFile | null;
  /** Sets how many animated icons the workspace may hold, as `accounts.settings` does. */
  setAnimatedIconLimit(limit: number): void;
}

/** Creates the admin module. */
export function createAdmin(
  ctx: S2Context,
  uploads: Uploads,
  audienceBudgetChanged: () => void,
): AdminModule {
  let state: State | null = null;
  let stateWorld: World | null = null;
  let sudoLapsed = false;
  let sudoMethods: readonly SudoMethod[] = ["password"];
  let googleRefuses = false;
  let handling: SudoRetry | null = null;
  /** The last write held for a confirmation; a confirmation's answer names it once. */
  let pendingRetry: SudoRetry | null = null;
  /**
   * The Google attempt confirmed last, with the pending request it took over: the continuation
   * names it, and answers for it again until the page acknowledges it.
   */
  let googleAttempt: { readonly id: string; readonly retry: SudoRetry | null } | null = null;

  /** `require_sudo_mode`: role changes, removal, custom styles and a new join link. */
  const requireSudo = () => {
    if (sudoLapsed) {
      pendingRetry = handling;

      throw new HttpError(403, {
        _tag: SUDO_REQUIRED,
        message: "Confirm your password to continue",
        reauthentication: { methods: [...sudoMethods], retry: pendingRetry },
      });
    }
  };

  /** The pending request, consumed: `continue_after_sudo` removes it as it answers. */
  const consumeRetry = () => {
    const retry = pendingRetry;

    pendingRetry = null;

    return retry;
  };

  /** A `/sudo` answer, at `status`. */
  const sudoReply = (reply: SudoResponse, status = 200) => ok(reply, status);

  const sudoReady = (status = 200) =>
    sudoReply(
      {
        kind: "ready",
        reauthentication: { methods: [...sudoMethods], retry: pendingRetry },
        session: SESSION,
      },
      status,
    );

  /** `POST /sudo`: the password or an authenticator code, as `sudos#create` checks them. */
  const confirmSudo = (body: Json | undefined) => {
    const kind = stringField(body, "kind");
    const value = stringField(body, kind === "password" ? "password" : "code");

    if ((kind !== "password" && kind !== "totp") || value === null) {
      return sudoReply({ kind: "error", message: "The request body isn't valid." }, 422);
    }

    if (!sudoMethods.includes(kind)) {
      return sudoReply({ kind: "error", message: "This confirmation is not available." }, 422);
    }

    if (value.startsWith("limit")) {
      return sudoReply({ kind: "error", message: RATE_ALERT }, 429);
    }

    if (value !== (kind === "password" ? MOCK_PASSWORD : MOCK_TOTP)) {
      return sudoReply({ kind: "error", message: "Confirmation failed. Try again." }, 401);
    }

    sudoLapsed = false;

    return sudoReply({ kind: "confirmed", retry: consumeRetry(), session: SESSION });
  };

  /**
   * `POST /sudo/google`: the mock skips Google itself. It confirms the body's attempt at once
   * (unless it's set to refuse) and sends the page straight to where Google would return it.
   */
  const startGoogleSudo = (body: Json | undefined) => {
    if (!sudoMethods.includes("google")) {
      return sudoReply(
        { kind: "error", message: "Google confirmation is not available for your account." },
        422,
      );
    }

    const attempt = stringField(body, "attempt");

    if (!googleRefuses) {
      sudoLapsed = false;
      googleAttempt = attempt === null ? null : { id: attempt, retry: consumeRetry() };
    }

    return sudoReply({ kind: "navigate", location: "/app/sudo/continue", session: SESSION });
  };

  /**
   * `GET /sudo`: `confirmed` while the confirmation is fresh, else `ready`; either names the
   * pending request without consuming it.
   */
  const sudoStatus = () =>
    sudoLapsed
      ? sudoReady()
      : sudoReply({ kind: "confirmed", retry: pendingRetry, session: SESSION });

  /** `GET /sudo/continue`: names the attempt asked about while it's the one confirmed. */
  const continueSudo = (attempt: string | null) => {
    if (sudoLapsed) return sudoReady(403);

    if (attempt !== null && googleAttempt?.id === attempt) {
      return sudoReply({
        kind: "confirmed",
        retry: googleAttempt.retry,
        attempt,
        session: SESSION,
      });
    }

    return sudoReply({ kind: "confirmed", retry: consumeRetry(), session: SESSION });
  };

  const current = (): State => {
    const world = ctx.world();

    if (state === null || stateWorld !== world) {
      state = initialState(world, ctx.now());
      stateWorld = world;
    }

    return state;
  };

  const viewerName = () => ctx.world().users.get(VIEWER_ID)?.name ?? "You";

  const audit = (action: string, target: string | null, targetType: string, changes: string) => {
    const held = current();

    held.audit.unshift({
      id: held.nextAuditId,
      createdAt: timestamp(ctx.now()),
      action,
      actor: viewerName(),
      target,
      targetType,
      changes,
      ipAddress: "203.0.113.9",
    });
    held.nextAuditId += 1;
  };

  const workspace = (): Workspace => {
    const held = current();

    return {
      afkPolicy: held.afkPolicy,
      name: held.name,
      logoUrl: held.logo?.url ?? "/account/logo",
      logoAttached: held.logo !== null,
      logoStillUrl: held.logo?.stillUrl ?? null,
      bannerUrl: held.banner?.url ?? null,
      bannerStillUrl: held.banner?.stillUrl ?? null,
      inviteSplashUrl: held.invite_splash?.stillUrl ?? held.invite_splash?.url ?? null,
      joinUrl: `http://127.0.0.1/join/${held.joinCode}`,
      canAdminister: true,
      restrictRoomCreationToAdministrators: held.restrict,
      uploadLimitBytes: held.uploadLimitBytes,
      stageAudienceBudget: held.stageAudienceBudget,
      memberAgentsEnabled: held.memberAgentsEnabled,
      memberAgentLimit: held.memberAgentLimit,
      agentPingTrustDefault: held.agentPingTrustDefault,
      version: "2.0.0-mock",
      description: held.description,
      agentGuidelines: held.agentGuidelines,
      vanitySlug: held.vanitySlug,
      vanityUrl: held.vanitySlug === null ? null : `http://127.0.0.1/join/${held.vanitySlug}`,
      defaultSummaryAgentId: held.defaultSummaryAgentId,
      storageMaxFileBytes: held.storageMaxFileBytes,
      storageQuotaBytes: held.storageQuotaBytes,
    };
  };

  const person = (id: number): Person | null => {
    const held = current();
    const user = ctx.world().users.get(id);
    const facts = held.people.get(id);

    if (
      user === undefined ||
      facts === undefined ||
      held.removed.has(id) ||
      user.role === "bot" ||
      user.status === "deactivated"
    ) {
      return null;
    }

    return {
      id,
      name: user.accountName,
      avatarUrl: user.avatarUrl,
      role: user.role === "administrator" ? "administrator" : "member",
      banned: user.status === "banned",
      you: id === VIEWER_ID,
      twoFactorEnabled: facts.twoFactorEnabled,
      emailAddress: facts.emailAddress,
      googleIdentityEmail: facts.googleIdentityEmail,
      offerGoogleEmailLink: facts.googleIdentityEmail === null && facts.offerGoogleEmailLink,
    };
  };

  const personOr404 = (id: number): Person => {
    const found = person(id);

    if (found === null) throw notFound();

    return found;
  };

  const people = (): Person[] =>
    [...ctx.world().users.keys()]
      .flatMap((id) => {
        const found = person(id);

        return found === null ? [] : [found];
      })
      .sort((a, b) =>
        a.role === b.role ? a.name.localeCompare(b.name) : a.role === "administrator" ? -1 : 1,
      );

  /** The workspace's name, logo and banner, as boot and `workspace.updated` carry them. */
  const branding = (): WorkspaceBranding => {
    const held = current();

    return {
      name: held.name,
      logoUrl: held.logo?.url ?? null,
      logoStillUrl: held.logo?.stillUrl ?? null,
      bannerUrl: held.banner?.url ?? null,
      bannerStillUrl: held.banner?.stillUrl ?? null,
    };
  };

  /** Tells every tab the branding changed, as the server does after the write. */
  const publishBranding = () => {
    ctx.publish([{ topic: "user", type: "workspace.updated", data: branding() }]);
  };

  /**
   * The uploaded image a logo or banner write names, checked as the server checks it: the bytes
   * must really be a PNG, JPEG, GIF or WebP within the size caps, whatever type was declared.
   */
  const profileImage = (
    kind: "logo" | "banner" | "invite_splash",
    body: Json | undefined,
  ): Image => {
    const signedId = stringField(body, "signedId");

    if (signedId === null) throw invalid({ signedId: ["isn't an uploaded file"] });

    const attachment = uploads.attachment(signedId);
    const bytes = ctx.world().blobs.get(signedId)?.bytes ?? new Uint8Array();
    const image = checkProfileImage(attachment, bytes, kind);

    if ("error" in image) throw invalid({ signedId: [image.error] });

    return image;
  };

  /** A logo or banner change: audited as the classic settings change, then published. */
  const changed = (kind: "logo" | "banner" | "invite_splash", attached: boolean) => {
    audit(
      "account.settings.change",
      current().name,
      "Account",
      `${kind}: ${!attached} → ${attached}`,
    );
    publishBranding();
  };

  const updateWorkspace = (body: Json | undefined) => {
    const held = current();
    const name = stringField(body, "name");
    const policy = field(body, "afkPolicy");

    let afkPolicy = held.afkPolicy;

    if (policy !== undefined && policy !== null) {
      if (!isRecord(policy)) throw validation("afkPolicy", "must be an object");

      const roomId = intField(policy, "roomId");

      const timeoutMinutes =
        field(policy, "timeoutMinutes") === undefined ? 5 : intField(policy, "timeoutMinutes");

      if (
        (field(policy, "roomId") !== undefined &&
          field(policy, "roomId") !== null &&
          roomId === null) ||
        timeoutMinutes === null
      )
        throw validation("afkPolicy", "must name a room and timeout using integers");

      if (![1, 5, 15, 30, 60].includes(timeoutMinutes))
        throw validation("afkPolicy", "timeout must be 1, 5, 15, 30 or 60 minutes");
      const room = roomId === null ? null : ctx.world().rooms.get(roomId);

      if (roomId !== null && room?.room.kind !== "voice")
        throw validation("afkPolicy", "room must be an existing voice room");
      afkPolicy = { roomId, timeoutMinutes };
    }

    const description = stringField(body, "description");
    const agentGuidelines = stringField(body, "agentGuidelines");
    const vanitySlug = stringField(body, "vanitySlug");

    if (description !== null) {
      const error = descriptionError(description);

      if (error !== undefined) throw validation("description", error);
    }

    if (agentGuidelines !== null) {
      const error = agentGuidelinesError(agentGuidelines);

      if (error !== undefined) throw validation("agentGuidelines", error);
    }

    if (vanitySlug !== null) {
      const error = vanitySlugError(vanitySlug);

      if (error !== undefined) throw validation("vanitySlug", error);
    }

    const restrict = booleanField(body, "restrictRoomCreationToAdministrators");
    const uploadLimit = intField(body, "uploadLimitBytes");
    const audienceBudget = intField(body, "stageAudienceBudget");

    if (audienceBudget !== null && (audienceBudget <= 0 || !Number.isSafeInteger(audienceBudget))) {
      throw validation("stageAudienceBudget", "must be a positive safe integer");
    }

    if (uploadLimit !== null && (uploadLimit <= 0 || !Number.isSafeInteger(uploadLimit))) {
      throw validation("uploadLimitBytes", "must be a positive safe integer");
    }

    const enabled = booleanField(body, "memberAgentsEnabled");
    const limit = intField(body, "memberAgentLimit");

    if (
      field(body, "memberAgentLimit") != null &&
      (limit === null || limit < 0 || !Number.isSafeInteger(limit))
    )
      throw validation("memberAgentLimit", "must be a non-negative safe integer");

    const trust = stringField(body, "agentPingTrustDefault");

    if (trust !== null) {
      if (trust !== "everyone" && trust !== "trusted")
        throw validation("agentPingTrustDefault", "must be everyone or trusted");
      held.agentPingTrustDefault = trust;
    }

    if (enabled !== null) held.memberAgentsEnabled = enabled;

    if (limit !== null) held.memberAgentLimit = limit;
    held.afkPolicy = afkPolicy;

    if (name !== null && name.trim() !== "" && name !== held.name) {
      audit("account.settings.change", name, "Account", `name: ${held.name} → ${name}`);
      held.name = name;
      publishBranding();
    }

    if (restrict !== null && restrict !== held.restrict) {
      audit(
        "account.settings.change",
        held.name,
        "Account",
        `restrict_room_creation_to_administrators: ${held.restrict} → ${restrict}`,
      );
      held.restrict = restrict;
    }

    if (uploadLimit !== null) held.uploadLimitBytes = uploadLimit;

    if (audienceBudget !== null && audienceBudget !== held.stageAudienceBudget) {
      held.stageAudienceBudget = audienceBudget;
      audienceBudgetChanged();
    }

    if (description !== null) held.description = description.trim();

    if (agentGuidelines !== null) {
      const next = agentGuidelines.trim();

      if (next !== held.agentGuidelines) {
        audit(
          "account.settings.change",
          held.name,
          "Account",
          `agent_guidelines: ${held.agentGuidelines.length} → ${next.length} chars`,
        );
        held.agentGuidelines = next;
      }
    }

    if (vanitySlug !== null) held.vanitySlug = vanitySlug.trim() === "" ? null : vanitySlug.trim();

    if (isRecord(body) && "defaultSummaryAgentId" in body) {
      if (body.defaultSummaryAgentId === null) {
        held.defaultSummaryAgentId = null;
      } else {
        const parsed = intField(body, "defaultSummaryAgentId");

        if (parsed === null || parsed <= 0) {
          throw validation("defaultSummaryAgentId", "must be a positive integer or null");
        }

        held.defaultSummaryAgentId = parsed;
      }
    }

    for (const [key, setting, min, max] of STORAGE_LIMITS) {
      const next = intField(body, key);

      if (next === null || next === held[key]) continue;

      if (next < min || next > max) {
        throw validation(key, `must be between ${min} and ${max}`);
      }

      audit("account.settings.change", held.name, "Account", `${setting}: ${held[key]} → ${next}`);
      held[key] = next;
    }

    return ok(workspace());
  };

  const setRole = (id: number, body: Json | undefined) => {
    const target = personOr404(id);

    requireSudo();
    const role = stringField(body, "role");
    const users = ctx.world().users;
    const user = users.get(id);

    if (user !== undefined && !target.you && (role === "administrator" || role === "member")) {
      if (role !== target.role) {
        audit("user.role.change", user.name, "User", `role: ${target.role} → ${role}`);
      }

      users.set(id, { ...user, role, updatedAt: rowTimestamp(ctx.now()) });
    }

    return ok({ person: personOr404(id), notice: null });
  };

  const remove = (id: number) => {
    const target = personOr404(id);

    requireSudo();
    current().removed.add(id);
    audit("user.deactivate", target.name, "User", "");

    return ok({ id });
  };

  const resetTwoFactor = (id: number) => {
    const target = personOr404(id);
    const facts = current().people.get(id);

    if (target.you) {
      throw refusal(
        "Reset someone else's two-step sign-in from here. To change your own, use Disable on your profile.",
      );
    }

    if (facts === undefined || !facts.twoFactorEnabled) {
      throw refusal(`${target.name} doesn't have two-step sign-in enabled.`);
    }

    facts.twoFactorEnabled = false;
    audit("two_factor.reset", target.name, "User", "");

    return ok({
      person: personOr404(id),
      notice: `Two-step sign-in reset for ${target.name}. They will set it up again at next sign-in.`,
    });
  };

  const googleLink = (id: number, allow: boolean) => {
    const target = personOr404(id);
    const facts = current().people.get(id);

    if (facts !== undefined) {
      if (allow) {
        facts.offerGoogleEmailLink = false;
        audit("google.sign_in.link_allow", target.name, "User", "");
      } else if (facts.googleIdentityEmail !== null) {
        facts.googleIdentityEmail = null;
        audit("google.sign_in.unlink", target.name, "User", "");
      }
    }

    return ok({
      person: personOr404(id),
      notice: allow
        ? `${target.name} can now link Google sign-in for ${target.emailAddress ?? ""}.`
        : `Google sign-in unlinked from ${target.name}.`,
    });
  };

  const updateStyles = (body: Json | undefined) => {
    requireSudo();

    const held = current();
    const css = stringField(body, "css");
    const next = css === null || css.trim() === "" ? null : css;

    if (next !== held.css) {
      audit("account.custom_styles.change", held.name, "Account", "custom_styles changed");
      held.css = next;
      ctx.publish([{ topic: "user", type: "workspace.styles.updated", data: { css: next } }]);
    }

    return ok({ css: held.css });
  };

  const icons = () => {
    const held = current();

    return ok({
      icons: held.icons,
      animatedLimit: held.animatedIconLimit,
      animatedUsage: held.icons.filter((icon) => icon.animated).length,
    });
  };

  /**
   * The uploaded file's refusal as the server words it (type, size, then the animated limit), and
   * whether it moves: a GIF or WebP with more than one frame.
   */
  const iconImage = (signedId: string): IconImage => {
    const held = current();
    const attachment = uploads.attachment(signedId);

    if (!ICON_TYPES.has(attachment.contentType)) {
      return { error: "must be an SVG, PNG, GIF or WebP image", animated: false };
    }

    if (attachment.byteSize > ICON_MAX_BYTES) {
      return { error: "must be smaller than 256 KB", animated: false };
    }

    const bytes = ctx.world().blobs.get(signedId)?.bytes ?? new Uint8Array();

    const animated =
      attachment.contentType !== "image/svg+xml" && readProfileImage(bytes)?.animated === true;

    const usage = held.icons.filter((icon) => icon.animated).length;

    if (animated && usage >= held.animatedIconLimit) {
      return {
        error: `animated emoji capacity reached (limit: ${held.animatedIconLimit})`,
        animated,
      };
    }

    return { animated };
  };

  const createIcon = (body: Json | undefined) => {
    const held = current();
    const name = (stringField(body, "name") ?? "").trim().toLowerCase();
    const title = (stringField(body, "title") ?? "").trim();
    const signedId = stringField(body, "signedId");
    const fields: Record<string, string[]> = {};

    if (!ICON_NAME.test(name)) {
      fields.name = ["Name must be 2–32 lowercase letters, numbers or underscores"];
    } else if (held.icons.some((icon) => icon.name === name) || customIcon(name) !== undefined) {
      fields.name = ["Name has already been taken"];
    }

    if (title === "") fields.title = ["Title can't be blank"];

    const image = signedId === null ? null : iconImage(signedId);

    if (image === null) {
      fields.image = ["Image must be attached"];
    } else if (image.error !== undefined) {
      fields.image = [image.error];
    }

    if (Object.keys(fields).length > 0 || signedId === null) throw invalid(fields);

    const animated = image?.animated ?? false;

    held.iconFiles.set(name, signedId);
    held.icons = [
      ...held.icons,
      {
        id: held.nextIconId,
        name,
        title,
        creatorName: viewerName(),
        imageUrl: `/icons/${name}`,
        animated,
        stillUrl: animated ? `/icons/${name}?still=1` : `/icons/${name}`,
      },
    ].sort((a, b) => a.name.localeCompare(b.name));
    held.nextIconId += 1;
    audit("workspace_icon.create", `:${name}:`, "WorkspaceIcon", `name: ${name}, title: ${title}`);

    return icons();
  };

  const destroyIcon = (id: number) => {
    const held = current();
    const icon = held.icons.find((each) => each.id === id);

    if (icon === undefined) throw notFound();

    held.icons = held.icons.filter((each) => each.id !== id);
    held.iconFiles.delete(icon.name);
    audit("workspace_icon.destroy", `:${icon.name}:`, "WorkspaceIcon", `name: ${icon.name}`);

    return icons();
  };

  const auditLog = (query: URLSearchParams): AuditLogPage => {
    const value = (key: string) => {
      const raw = query.get(key);

      return raw === null || raw.trim() === "" ? null : raw.trim();
    };

    const filters = {
      actor: value("actor"),
      action: value("action"),
      targetType: value("targetType"),
      from: value("from"),
      to: value("to"),
    };

    const entries = current().audit.filter(
      (entry) =>
        (filters.actor === null ||
          (entry.actor ?? "").toLowerCase().includes(filters.actor.toLowerCase())) &&
        (filters.action === null || entry.action === filters.action) &&
        (filters.targetType === null || entry.targetType === filters.targetType) &&
        (filters.from === null || entry.createdAt.slice(0, 10) >= filters.from) &&
        (filters.to === null || entry.createdAt.slice(0, 10) <= filters.to),
    );

    const exportQuery = new URLSearchParams(
      Object.entries(filters).flatMap(([key, each]) => (each === null ? [] : [[key, each]])),
    ).toString();

    return {
      filters,
      entries,
      nextPage: null,
      actions: ACTIONS,
      targetTypes: TARGET_TYPES,
      exportUrl: `/account/audit_log.csv${exportQuery === "" ? "" : `?${exportQuery}`}`,
      exportTruncated: false,
      exportLimit: 5000,
      timeZone: "America/New_York",
    };
  };

  const health = (): IntegrationsHealth => ({
    github: {
      workspaceToken: true,
      appConfigured: true,
      webhookSecret: false,
      connected: 3,
      appTokens: 1,
      deliveries24h: 12,
      disconnected: [{ subject: "@jonah", detail: "Bad credentials" }],
      lastErrors: [],
      fetchErrors: [],
    },
    google: {
      configured: true,
      connected: 2,
      pushEnabled: false,
      pushChannels: 0,
      disconnected: [],
      entryErrors: [],
      expiring: [],
    },
    fizzy: { configured: false, note: "No Fizzy integration is configured in this workspace." },
    agentDelivery: { pending: 0, failed24h: 0, recentErrors: [] },
    email: { enabled: true, roomsWithAddresses: 1 },
  });

  return {
    lapseSudo: (on, methods = ["password"], refuses = false, retry = null) => {
      sudoLapsed = on;
      pendingRetry = retry;
      googleAttempt = null;
      sudoMethods = methods;
      googleRefuses = refuses;
    },
    requireSudo,
    noteRequest: (method, path, origin) => {
      handling = { method: method.toUpperCase(), path, returnTo: origin };
    },
    branding,
    publicBranding: () => ({
      name: current().name,
      logoUrl: current().logo?.url ?? null,
      description: current().description,
      inviteSplashUrl: current().invite_splash?.stillUrl ?? current().invite_splash?.url ?? null,
    }),
    afkPolicy: () => current().afkPolicy,
    description: () => current().description,
    customStyles: () => current().css,
    roomCreationRestricted: () => current().restrict,
    uploadLimitBytes: () => current().uploadLimitBytes,
    storageLimits: () => ({
      maxFileBytes: current().storageMaxFileBytes,
      quotaBytes: current().storageQuotaBytes,
    }),
    stageAudienceBudget: () => current().stageAudienceBudget,
    memberAgentPolicy: () => ({
      enabled: current().memberAgentsEnabled,
      limit: current().memberAgentLimit,
      pingTrustDefault: current().agentPingTrustDefault,
    }),
    hasIcon: (name) => current().icons.some((icon) => icon.name === name),
    uploadedIcons: () => {
      const held = current();

      return held.icons
        .filter((icon) => held.iconFiles.has(icon.name))
        .map((icon) => ({
          name: icon.name,
          title: icon.title,
          kind: "custom",
          character: null,
          imageUrl: icon.imageUrl,
          animated: icon.animated,
          stillUrl: icon.stillUrl,
        }));
    },
    iconFile: (name) => {
      const held = current();
      const signedId = held.iconFiles.get(name);
      const blob = signedId === undefined ? undefined : ctx.world().blobs.get(signedId);

      if (blob === undefined || blob.bytes === null) return null;

      const animated = held.icons.some((icon) => icon.name === name && icon.animated);

      return { bytes: blob.bytes, contentType: blob.contentType, animated };
    },
    setAnimatedIconLimit: (limit) => {
      current().animatedIconLimit = limit;
    },
    routes: [
      route("GET", /^\/sudo$/, () => sudoStatus()),
      route("POST", /^\/sudo$/, ({ body }) => confirmSudo(body)),
      route("POST", /^\/sudo\/google$/, ({ body }) => startGoogleSudo(body)),
      route("GET", /^\/sudo\/continue$/, ({ query }) => continueSudo(query.get("attempt"))),
      route("DELETE", /^\/sudo\/continue$/, ({ query }) => {
        if (googleAttempt?.id === query.get("attempt")) googleAttempt = null;

        return noContent();
      }),
      route("GET", /^\/admin\/workspace$/, () => ok(workspace())),
      route("PATCH", /^\/admin\/workspace$/, ({ body }) => updateWorkspace(body)),
      ...(["logo", "banner", "invite_splash"] as const).flatMap((kind) => [
        route("PUT", new RegExp(`^/admin/workspace/${kind}$`), ({ body }) => {
          current()[kind] = profileImage(kind, body);
          changed(kind, true);

          return ok(workspace());
        }),
        route("DELETE", new RegExp(`^/admin/workspace/${kind}$`), () => {
          current()[kind] = null;
          changed(kind, false);

          return ok(workspace());
        }),
      ]),
      route("POST", /^\/admin\/workspace\/join_code$/, () => {
        requireSudo();
        current().joinCode = ctx.hex(12);
        audit("account.join_code.reset", current().name, "Account", "");

        return ok(workspace());
      }),
      route("GET", /^\/admin\/people$/, () => ok({ people: people(), nextPage: null })),
      route("PATCH", /^\/admin\/people\/(\d+)$/, (request) =>
        setRole(firstId(request), request.body),
      ),
      route("DELETE", /^\/admin\/people\/(\d+)$/, (request) => remove(firstId(request))),
      route("POST", /^\/admin\/people\/(\d+)\/two_factor_reset$/, (request) =>
        resetTwoFactor(firstId(request)),
      ),
      route("POST", /^\/admin\/people\/(\d+)\/google_link$/, (request) =>
        googleLink(firstId(request), true),
      ),
      route("DELETE", /^\/admin\/people\/(\d+)\/google_link$/, (request) =>
        googleLink(firstId(request), false),
      ),
      route("GET", /^\/admin\/custom_styles$/, () => ok({ css: current().css })),
      route("PATCH", /^\/admin\/custom_styles$/, ({ body }) => updateStyles(body)),
      route("GET", /^\/admin\/icons$/, () => icons()),
      route("POST", /^\/admin\/icons$/, ({ body }) => createIcon(body)),
      route("DELETE", /^\/admin\/icons\/(\d+)$/, (request) => destroyIcon(firstId(request))),
      route("GET", /^\/admin\/audit_log$/, ({ query }) => ok(auditLog(query))),
      route("GET", /^\/admin\/integrations_health$/, () => ok(health())),
    ],
  };
}
