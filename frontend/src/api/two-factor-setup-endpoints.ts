import { Effect } from "effect";
import type { TwoFactorSetupResponse } from "../gen/TwoFactorSetupResponse.ts";
import type { TwoFactorSetupState } from "../gen/TwoFactorSetupState.ts";
import type { TwoFactorSetupSubmission } from "../gen/TwoFactorSetupSubmission.ts";
import { answer, forPushEndpoint } from "./call.ts";
import { ApiClient } from "./client.ts";
import { arrayOf, type Guard, isInt, isString, struct } from "./json.ts";

const isSetup: Guard<TwoFactorSetupState> = struct({
  secret: isString,
  manualKey: isString,
  otpauthUri: isString,
  qrSvg: isString,
});

const decodeSetup = answer<TwoFactorSetupResponse>({
  ready: struct({ setup: isSetup }),
  recoveryCodes: struct({ codes: arrayOf(isString), signedOut: isInt, continueUrl: isString }),
  navigate: struct({ location: isString }),
  error: struct({ message: isString, setup: isSetup }),
});

// The setup screen follows a `navigate` answer itself, once it has checked it's still on screen.

export const readTwoFactorSetup = Effect.fn("readTwoFactorSetup")(function* () {
  const client = yield* ApiClient;

  return yield* client.execute(
    { method: "GET", path: "/two_factor/setup", auth: true, ownsNavigation: true },
    decodeSetup,
  );
});

/** Confirming signs the other browsers out; `endpoint` is this one's push subscription. */
export const submitTwoFactorSetup = Effect.fn("submitTwoFactorSetup")(function* (
  body: TwoFactorSetupSubmission,
  endpoint: string | null,
) {
  const client = yield* ApiClient;

  return yield* client.execute(
    {
      method: "POST",
      path: "/two_factor/setup",
      body,
      ...forPushEndpoint(endpoint),
      auth: true,
      ownsNavigation: true,
    },
    decodeSetup,
  );
});
