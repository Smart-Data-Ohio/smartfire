import { Effect, Predicate } from "effect";
import { nextObservation, observeResponse } from "../lib/request-observation.ts";
import { ApiClient, type ApiRequest, type ResponseDecoder } from "./client.ts";
import { DecodeError } from "./errors.ts";
import { type Guard, isString } from "./json.ts";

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
 * A reply taken as the generated wire type `Wire`, unchecked: the server and `src/gen` are built
 * from the same Rust types, and the store keeps wire DTOs as they arrive.
 */
export const wire =
  <Wire>(): ResponseDecoder<Wire> =>
  (json) =>
    // SAFETY: `/api/v1` serializes the Rust type `Wire` is generated from.
    Effect.succeed(json as Wire);

/** A reply checked with `guard`, for one whose shape decides what the caller does next. */
export const guarded =
  <A>(guard: Guard<A>, what: string): ResponseDecoder<A> =>
  (json) =>
    guard(json)
      ? Effect.succeed(json)
      : Effect.fail(new DecodeError({ message: `Unexpected ${what}` }));

/** For each kind of a credential answer `A`, the guard for the rest of its fields. */
export type AnswerKinds<A extends { readonly kind: string }> = {
  readonly [K in A["kind"]]: Guard<Omit<Extract<A, { readonly kind: K }>, "kind">>;
};

/**
 * A credential endpoint's answer: one of the kinds its type `A` names, with that kind's fields.
 * Those endpoints answer some 4xx statuses with a next action rather than an error body, so only
 * a whole answer is taken as one; anything else is an error the client still has to turn into a
 * typed failure.
 */
export const isAnswer = <A extends { readonly kind: string }>(kinds: AnswerKinds<A>): Guard<A> => {
  const byKind = new Map<string, Guard<unknown>>(Object.entries(kinds));

  return (value): value is A => {
    if (!Predicate.isObject(value) || !isString(value.kind)) return false;

    return byKind.get(value.kind)?.(value) === true;
  };
};

/** Takes a credential endpoint's answer (see `isAnswer`). */
export const answer = <A extends { readonly kind: string }>(kinds: AnswerKinds<A>) =>
  guarded(isAnswer<A>(kinds), "answer");
