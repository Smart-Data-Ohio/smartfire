import { Schema } from "effect";
import type { AuthResponse as WireResponse } from "../../gen/AuthResponse.ts";
import type { ChallengeState as WireChallenge } from "../../gen/ChallengeState.ts";
import type { FirstRunState as WireFirstRun } from "../../gen/FirstRunState.ts";
import type { JoinPage as WireJoinPage } from "../../gen/JoinPage.ts";
import type { PasswordResetState as WirePasswordReset } from "../../gen/PasswordResetState.ts";
import type { SignedOutBoot as WireBoot } from "../../gen/SignedOutBoot.ts";
import { UserId } from "./ids.ts";
import type { Assert, Pinned } from "./pin.ts";

export const ChallengeState = Schema.Struct({
  methods: Schema.Array(Schema.Literals(["totp", "recoveryCode"])),
  rememberDevice: Schema.Boolean,
});

export const Navigate = Schema.Struct({
  kind: Schema.Literal("navigate"),
  location: Schema.String,
});

export const AuthResponse = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("signedIn"), location: Schema.String }),
  Schema.Struct({ kind: Schema.Literal("secondFactorRequired"), challenge: ChallengeState }),
  Schema.Struct({
    kind: Schema.Literal("navigate"),
    location: Schema.String,
    /** Signing out with a push endpoint: whether the server removed this person's row for it. */
    pushSubscriptionRemoved: Schema.optionalKey(Schema.Boolean),
    /** With `pushSubscriptionRemoved: true`: whose row it was (the session's owner). */
    pushSubscriptionOwnerId: Schema.optionalKey(UserId),
  }),
  Schema.Struct({
    kind: Schema.Literal("error"),
    fieldErrors: Schema.Record(Schema.String, Schema.Array(Schema.String)),
  }),
]);

export const SignInWorkspace = Schema.Struct({
  inviteSplashUrl: Schema.NullOr(Schema.String),
  name: Schema.NullOr(Schema.String),
  logoUrl: Schema.NullOr(Schema.String),
  description: Schema.String,
});

const SignInHelpContact = Schema.NullOr(
  Schema.Struct({ name: Schema.String, emailAddress: Schema.String }),
);

export const SignedOutBoot = Schema.Struct({
  kind: Schema.Literal("signedOut"),
  workspace: SignInWorkspace,
  signInMethods: Schema.Struct({
    password: Schema.Boolean,
    google: Schema.Boolean,
    googleDomains: Schema.Array(Schema.String),
    passwordReset: Schema.Boolean,
  }),
  firstRunPending: Schema.Boolean,
  helpContact: SignInHelpContact,
  version: Schema.String,
  signedIn: Schema.optionalKey(Schema.Boolean),
  csrfToken: Schema.String,
  /** A redirect's notice or alert (a refused Google sign-in), for this page load only. */
  flash: Schema.NullOr(
    Schema.Struct({ kind: Schema.Literals(["notice", "alert"]), message: Schema.String }),
  ),
});

/** What the join and invite pages show: the form, or why the invite can't be used. */
export const JoinPage = Schema.Union([
  Schema.Struct({
    kind: Schema.Literal("join"),
    workspace: SignInWorkspace,
    helpContact: SignInHelpContact,
  }),
  Schema.Struct({
    kind: Schema.Literal("inviteInvalid"),
    workspace: SignInWorkspace,
    helpContact: SignInHelpContact,
    refusal: Schema.Literals(["expired", "exhausted", "revoked", "unknown"]),
    reason: Schema.String,
  }),
]);

/** A join endpoint's answer: the page's state, or a next action (an access gate, a signup). */
export const JoinAnswer = Schema.Union([...JoinPage.members, ...AuthResponse.members]);

export type JoinPagePin = Assert<Pinned<typeof JoinPage, WireJoinPage>>;

/** `GET /first_run`: open while there is no workspace, else home. */
export const FirstRunState = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("pending"), csrfToken: Schema.String }),
  Schema.Struct({ kind: Schema.Literal("navigate"), location: Schema.String }),
]);

/** A password reset endpoint's own answer: the request was taken, or the link works. */
export const PasswordResetState = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("requested") }),
  Schema.Struct({ kind: Schema.Literal("ready") }),
]);

/** A password reset endpoint's answer: its state, or a next action (a refusal, sign in). */
export const PasswordResetAnswer = Schema.Union([
  ...PasswordResetState.members,
  ...AuthResponse.members,
]);

export type PasswordResetStatePin = Assert<Pinned<typeof PasswordResetState, WirePasswordReset>>;

export type AuthResponsePin = Assert<Pinned<typeof AuthResponse, WireResponse>>;

export type ChallengeStatePin = Assert<Pinned<typeof ChallengeState, WireChallenge>>;

export type FirstRunStatePin = Assert<Pinned<typeof FirstRunState, WireFirstRun>>;

export type SignedOutBootPin = Assert<Pinned<typeof SignedOutBoot, WireBoot>>;
