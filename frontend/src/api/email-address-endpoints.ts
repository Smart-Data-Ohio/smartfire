/**
 * Linked email addresses: the account's list, adding one by emailed confirmation, removing one
 * and making one primary (each write may ask for a fresh confirmation), and the confirmation
 * link's own endpoints, which a signed-out browser can use.
 */
import { Effect } from "effect";
import type { AuthResponse } from "../gen/AuthResponse.ts";
import type { EmailAddressConfirmation } from "../gen/EmailAddressConfirmation.ts";
import type { EmailAddressList } from "../gen/EmailAddressList.ts";
import type { EmailAddressRequestResult } from "../gen/EmailAddressRequestResult.ts";
import { authAnswers } from "./auth-endpoints.ts";
import { call, get, guarded, isAnswer, noContent, wire } from "./call.ts";
import { ApiClient } from "./client.ts";
import { type Guard, isBoolean, isString, struct, union } from "./json.ts";

/** A confirmation endpoint's answer: the link's address, or a next action (a refusal, a page). */
export type EmailAddressConfirmationAnswer = EmailAddressConfirmation | AuthResponse;

const isConfirmation: Guard<EmailAddressConfirmation> = struct({
  emailAddress: isString,
  accountName: isString,
  requiresSignIn: isBoolean,
  accountMismatch: isBoolean,
});

const ROOT = "/email_addresses";

const listReply = wire<EmailAddressList>();

const requestReply = wire<EmailAddressRequestResult>();

const decodeConfirmation = guarded<EmailAddressConfirmationAnswer>(
  union(isConfirmation, isAnswer<AuthResponse>(authAnswers)),
  "confirmation answer",
);

const confirmationPath = (token: string): string =>
  `${ROOT}/confirmations/${encodeURIComponent(token)}`;

/** `GET /email_addresses`: the primary, the linked addresses, and whether adding works. */
export const emailAddresses = Effect.fn("api.emailAddresses")(function* () {
  return yield* call(get(ROOT), listReply);
});

/** `POST /email_addresses`: emails a confirmation link; the answer never says if it's taken. */
export const addEmailAddress = Effect.fn("api.addEmailAddress")(function* (emailAddress: string) {
  return yield* call({ method: "POST", path: ROOT, body: { emailAddress } }, requestReply);
});

/** `DELETE /email_addresses/:id` (204): unlinks the address. */
export const removeEmailAddress = Effect.fn("api.removeEmailAddress")(function* (id: number) {
  return yield* call({ method: "DELETE", path: `${ROOT}/${id}` }, noContent);
});

/** `POST /email_addresses/:id/primary` (204) releases the old primary and emails it a link to re-link it. */
export const setPrimaryEmailAddress = Effect.fn("api.setPrimaryEmailAddress")(function* (
  id: number,
) {
  return yield* call({ method: "POST", path: `${ROOT}/${id}/primary` }, noContent);
});

/** `GET /email_addresses/confirmations/:token`: the link's address, or why it can't be used. */
export const readEmailConfirmation = Effect.fn("api.readEmailConfirmation")(function* (
  token: string,
) {
  const client = yield* ApiClient;

  return yield* client.execute(
    { method: "GET", path: confirmationPath(token), auth: true },
    decodeConfirmation,
  );
});

/** `PUT /email_addresses/confirmations/:token`: links the address; success names the next page. */
export const confirmEmailAddress = Effect.fn("api.confirmEmailAddress")(function* (token: string) {
  const client = yield* ApiClient;

  return yield* client.execute(
    { method: "PUT", path: confirmationPath(token), auth: true },
    decodeConfirmation,
  );
});
