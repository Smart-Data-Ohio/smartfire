import { Effect } from "effect";
import { nextObservation, observeResponse } from "../lib/request-observation.ts";
import { ApiClient, type ApiRequest, type ResponseDecoder } from "./client.ts";
import { DecodeError } from "./errors.ts";
import { byKind, type Guard, isRecord, type KindGuards } from "./json.ts";

/** Runs one `/api/v1` request on the app's client. */
export const call = <A>(request: ApiRequest, decode: ResponseDecoder<A>) =>
  Effect.gen(function* () {
    const observation = nextObservation();
    const client = yield* ApiClient;
    const response = yield* client.execute(request, decode);

    observeResponse(response, observation);

    return response;
  });

/** A `GET` with an optional query. */
export const get = (path: string, query?: Readonly<Record<string, string>>): ApiRequest =>
  query === undefined ? { method: "GET", path } : { method: "GET", path, query };

/** For 204 replies: the empty body is accepted and nothing comes back. */
export const noContent: ResponseDecoder<void> = () => Effect.void;

/**
 * A reply taken as the generated wire type `Wire`: the server and `src/gen` are built from the
 * same Rust types, and the store keeps wire DTOs as they arrive. Every such reply is a JSON
 * object, so anything else (an empty 200, a proxy's stray body) fails as undecodable rather than
 * reaching the store.
 */
export const wire =
  <Wire extends object>(): ResponseDecoder<Wire> =>
  (json) =>
    isRecord(json)
      ? // SAFETY: `/api/v1` serializes the Rust type `Wire` is generated from.
        Effect.succeed(json as Wire)
      : Effect.fail(new DecodeError({ message: "The reply wasn't a JSON object" }));

/** A reply checked with `guard`, for one whose shape decides what the caller does next. */
export const guarded =
  <A>(guard: Guard<A>, what: string): ResponseDecoder<A> =>
  (json) =>
    guard(json)
      ? Effect.succeed(json)
      : Effect.fail(new DecodeError({ message: `Unexpected ${what}` }));

/** For each kind of a credential answer `A`, the guard for the rest of its fields. */
export type AnswerKinds<A extends { readonly kind: string }> = KindGuards<A>;

/**
 * A credential endpoint's answer: one of the kinds its type `A` names, with that kind's fields.
 * Those endpoints answer some 4xx statuses with a next action rather than an error body, so only
 * a whole answer is taken as one; anything else is an error the client still has to turn into a
 * typed failure.
 */
export const isAnswer: <A extends { readonly kind: string }>(kinds: AnswerKinds<A>) => Guard<A> =
  byKind;

/** Takes a credential endpoint's answer (see `isAnswer`). */
export const answer = <A extends { readonly kind: string }>(kinds: AnswerKinds<A>) =>
  guarded(isAnswer<A>(kinds), "answer");

/**
 * Names this browser's push subscription on a request that signs other devices out, whose
 * notifications stop with them; nothing to add when it has none.
 */
export const forPushEndpoint = (endpoint: string | null): Pick<ApiRequest, "query"> =>
  endpoint === null ? {} : { query: { push_subscription_endpoint: endpoint } };
