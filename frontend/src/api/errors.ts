import { Data, Match } from "effect";
import type { ApiError as WireApiError } from "../gen/ApiError.ts";
import type { ApiErrorResponse as WireApiErrorResponse } from "../gen/ApiErrorResponse.ts";
import type { RoomDoc } from "../gen/RoomDoc.ts";
import type { RoomDocAuthor } from "../gen/RoomDocAuthor.ts";
import type { SudoRetry } from "../gen/SudoRetry.ts";
import type { SudoState } from "../gen/SudoState.ts";
import type { ThreadAccessRefusal } from "../gen/ThreadAccessRefusal.ts";
import type { TwoFactorRequirement } from "../gen/TwoFactorRequirement.ts";
import {
  arrayOf,
  type Guard,
  isBoolean,
  isInt,
  isString,
  literal,
  nullOr,
  recordOf,
  struct,
  union,
} from "./json.ts";

/** 401: not signed in, or the session ended. The app sends the person to sign in. */
export class Unauthorized extends Data.TaggedError("Unauthorized")<{ readonly message: string }> {}

/** 403: signed in, but not allowed. */
export class Forbidden extends Data.TaggedError("Forbidden")<{ readonly message: string }> {}

export class ThreadAccess extends Data.TaggedError("ThreadAccess")<{
  readonly message: string;
  readonly reason: ThreadAccessRefusal;
}> {}

/** 403: confirm one of the available credentials, then retry the pending write. */
export class SudoRequired extends Data.TaggedError("SudoRequired")<{
  readonly message: string;
  readonly reauthentication: SudoState;
}> {}

/** 403: two-factor setup or verification comes first. */
export class TwoFactorRequired extends Data.TaggedError("TwoFactorRequired")<{
  readonly message: string;
  readonly requirement: TwoFactorRequirement;
}> {}

export class NotFound extends Data.TaggedError("NotFound")<{ readonly message: string }> {}

/** 409: the record changed underneath the request. */
export class Conflict extends Data.TaggedError("Conflict")<{ readonly message: string }> {}

/** 409: the channel doc changed underneath the request; carries the latest doc. */
export class DocConflict extends Data.TaggedError("DocConflict")<{
  readonly message: string;
  readonly doc: RoomDoc;
}> {}

export class HuddleRoomFull extends Data.TaggedError("HuddleRoomFull")<{
  readonly message: string;
}> {}

export class StageAudienceFull extends Data.TaggedError("StageAudienceFull")<{
  readonly message: string;
}> {}

export class StickerLimitReached extends Data.TaggedError("StickerLimitReached")<{
  readonly message: string;
  readonly capacity: number;
}> {}

/** 413: the file is over the workspace's limit. */
export class PayloadTooLarge extends Data.TaggedError("PayloadTooLarge")<{
  readonly message: string;
}> {}

/** 422: the CSRF token was missing or stale. The client refreshes it and retries once. */
export class InvalidAuthenticityToken extends Data.TaggedError("InvalidAuthenticityToken")<{
  readonly message: string;
}> {}

/** 422: `fields` maps each attribute to its messages. */
export class Validation extends Data.TaggedError("Validation")<{
  readonly message: string;
  readonly fields: { readonly [field: string]: readonly string[] };
}> {}

/** 429: try again after `retryAfter` seconds. */
export class RateLimited extends Data.TaggedError("RateLimited")<{
  readonly message: string;
  readonly retryAfter: number;
}> {}

/** 503: the feature isn't set up on this server ("Huddles are not configured"); hide it. */
export class Unavailable extends Data.TaggedError("Unavailable")<{ readonly message: string }> {}

export class FizzyNotConnected extends Data.TaggedError("FizzyNotConnected")<{
  readonly message: string;
}> {}

export class FizzyUnreachable extends Data.TaggedError("FizzyUnreachable")<{
  readonly message: string;
}> {}

export class FizzyTokenRejected extends Data.TaggedError("FizzyTokenRejected")<{
  readonly message: string;
}> {}

export class FizzyReadOnly extends Data.TaggedError("FizzyReadOnly")<{
  readonly message: string;
}> {}

export class FizzyRefused extends Data.TaggedError("FizzyRefused")<{ readonly message: string }> {}

export class FizzyThreadLocked extends Data.TaggedError("FizzyThreadLocked")<{
  readonly message: string;
}> {}

/** The card already exists. Show this message without retrying card creation. */
export class FizzyReplyFailed extends Data.TaggedError("FizzyReplyFailed")<{
  readonly message: string;
  readonly number: string;
  readonly url: string;
}> {}

/** Every typed `/api/v1` error, told apart by `_tag`. */
export type ApiError =
  | Unauthorized
  | Forbidden
  | ThreadAccess
  | SudoRequired
  | TwoFactorRequired
  | NotFound
  | Conflict
  | DocConflict
  | HuddleRoomFull
  | StageAudienceFull
  | PayloadTooLarge
  | StickerLimitReached
  | InvalidAuthenticityToken
  | Validation
  | RateLimited
  | Unavailable
  | FizzyNotConnected
  | FizzyUnreachable
  | FizzyTokenRejected
  | FizzyReadOnly
  | FizzyRefused
  | FizzyThreadLocked
  | FizzyReplyFailed;

export const isSudoRetry: Guard<SudoRetry> = struct({
  method: isString,
  path: isString,
  returnTo: isString,
});

export const isSudoState: Guard<SudoState> = struct({
  methods: arrayOf(literal(["password", "totp", "google"])),
  retry: nullOr(isSudoRetry),
});

const isTwoFactorRequirement: Guard<TwoFactorRequirement> = struct({
  kind: literal(["setup", "challenge"]),
  location: isString,
});

export const isRoomDocAuthor: Guard<RoomDocAuthor> = struct({
  id: isInt,
  name: isString,
  avatarUrl: isString,
  role: literal(["member", "administrator", "bot"]),
  bot: isBoolean,
});

const isRoomDoc: Guard<RoomDoc> = struct({
  roomId: isInt,
  body: isString,
  bodyHtml: isString,
  version: isInt,
  updatedBy: nullOr(isRoomDocAuthor),
  updatedAt: nullOr(isString),
  canEdit: isBoolean,
  maxBytes: isInt,
});

const messageOnly = struct({
  _tag: literal([
    "Unauthorized",
    "Forbidden",
    "NotFound",
    "Conflict",
    "HuddleRoomFull",
    "StageAudienceFull",
    "PayloadTooLarge",
    "InvalidAuthenticityToken",
    "Unavailable",
    "FizzyNotConnected",
    "FizzyUnreachable",
    "FizzyTokenRejected",
    "FizzyReadOnly",
    "FizzyRefused",
    "FizzyThreadLocked",
  ]),
  message: isString,
});

const isWireApiError: Guard<WireApiError> = union(
  messageOnly,
  struct({
    _tag: literal(["ThreadAccess"]),
    message: isString,
    reason: literal([
      "notPrivate",
      "inviteForbidden",
      "removeForbidden",
      "parentRoomRequired",
      "visibilityImmutable",
    ]),
  }),
  struct({ _tag: literal(["SudoRequired"]), message: isString, reauthentication: isSudoState }),
  struct({
    _tag: literal(["TwoFactorRequired"]),
    message: isString,
    requirement: isTwoFactorRequirement,
  }),
  struct({ _tag: literal(["StickerLimitReached"]), message: isString, capacity: isInt }),
  struct({ _tag: literal(["DocConflict"]), message: isString, doc: isRoomDoc }),
  struct({ _tag: literal(["Validation"]), message: isString, fields: recordOf(arrayOf(isString)) }),
  struct({ _tag: literal(["RateLimited"]), message: isString, retryAfter: isInt }),
  struct({
    _tag: literal(["FizzyReplyFailed"]),
    message: isString,
    number: isString,
    url: isString,
  }),
);

/** The body of a failed `/api/v1` response. */
export const isApiErrorResponse: Guard<WireApiErrorResponse> = struct({ error: isWireApiError });

/** The typed error a failed response's `error` names. */
export const toApiError = (error: WireApiError): ApiError =>
  Match.value(error).pipe(
    Match.tagsExhaustive({
      Unauthorized: (wire) => new Unauthorized(wire),
      Forbidden: (wire) => new Forbidden(wire),
      ThreadAccess: (wire) => new ThreadAccess(wire),
      SudoRequired: (wire) => new SudoRequired(wire),
      TwoFactorRequired: (wire) => new TwoFactorRequired(wire),
      NotFound: (wire) => new NotFound(wire),
      Conflict: (wire) => new Conflict(wire),
      DocConflict: (wire) => new DocConflict(wire),
      HuddleRoomFull: (wire) => new HuddleRoomFull(wire),
      StageAudienceFull: (wire) => new StageAudienceFull(wire),
      PayloadTooLarge: (wire) => new PayloadTooLarge(wire),
      StickerLimitReached: (wire) => new StickerLimitReached(wire),
      InvalidAuthenticityToken: (wire) => new InvalidAuthenticityToken(wire),
      Validation: (wire) => new Validation(wire),
      RateLimited: (wire) => new RateLimited(wire),
      Unavailable: (wire) => new Unavailable(wire),
      FizzyNotConnected: (wire) => new FizzyNotConnected(wire),
      FizzyUnreachable: (wire) => new FizzyUnreachable(wire),
      FizzyTokenRejected: (wire) => new FizzyTokenRejected(wire),
      FizzyReadOnly: (wire) => new FizzyReadOnly(wire),
      FizzyRefused: (wire) => new FizzyRefused(wire),
      FizzyThreadLocked: (wire) => new FizzyThreadLocked(wire),
      FizzyReplyFailed: (wire) => new FizzyReplyFailed(wire),
    }),
  );

/** The request got no response at all: offline, a dropped connection, DNS. Worth retrying. */
export class NetworkError extends Data.TaggedError("NetworkError")<{ readonly message: string }> {}

/**
 * A response the client can't use: a 5xx, an error body outside the contract, or a success body
 * that isn't the shape its caller checks for. `status` is the HTTP status (0 when there was none
 * to speak of).
 */
export class ServerError extends Data.TaggedError("ServerError")<{
  readonly status: number;
  readonly message: string;
}> {}

/** A success body that isn't the shape its caller checks for; the client reports a `ServerError`. */
export class DecodeError extends Data.TaggedError("DecodeError")<{ readonly message: string }> {}

/**
 * A write that needed a fresh confirmation, and the person closed the confirmation instead. The
 * write never reached the server; nothing changed. Client-side only: no response carries it.
 */
export class ConfirmationCancelled extends Data.TaggedError("ConfirmationCancelled")<{
  readonly message: string;
}> {}

/** Everything an `/api/v1` call can fail with. */
export type ApiFailure = ApiError | NetworkError | ServerError | ConfirmationCancelled;
