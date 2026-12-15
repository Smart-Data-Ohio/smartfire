/**
 * JSON as it comes off the wire or out of browser storage, and the few structural guards the
 * client still runs on it. `/api/v1` replies are trusted as their generated `src/gen` types; the
 * guards cover only the values whose shape decides what happens next (error bodies, auth answers,
 * sync frames) and what the browser kept between page loads, which an older build may have
 * written.
 *
 * A guard declared with a generated type (`const isX: Guard<X> = struct(...)`) is checked
 * against that type at compile time, so a field the server drops or retypes breaks the build.
 */
import { Option, Predicate } from "effect";

/** Any value `JSON.parse` returns, and any request body `JSON.stringify` takes. */
export type Json = null | number | boolean | string | JsonArray | JsonObject;

export interface JsonArray extends ReadonlyArray<Json> {}

export interface JsonObject {
  readonly [key: string]: Json;
}

export const isJsonObject = (json: Json): json is JsonObject => Predicate.isObject(json);

/** Parses JSON text; `None` when it isn't JSON. */
export function parseJson(text: string): Option.Option<Json> {
  try {
    // SAFETY: `JSON.parse` returns only JSON values.
    return Option.some(JSON.parse(text) as Json);
  } catch {
    return Option.none();
  }
}

/** Parses JSON text and checks it with `guard`; `None` when either fails. */
export function parseWith<T>(text: string | null, guard: Guard<T>): Option.Option<T> {
  if (text === null) return Option.none();

  return Option.filter(parseJson(text), guard);
}

/** A runtime check that a value has the shape `T`. */
export type Guard<T> = (value: unknown) => value is T;

/** The type a guard checks for. */
export type Guarded<G> = G extends Guard<infer T> ? T : never;

export const isString: Guard<string> = Predicate.isString;

export const isNumber: Guard<number> = Predicate.isNumber;

export const isBoolean: Guard<boolean> = Predicate.isBoolean;

/** An integer `number` holds exactly: one past `Number.MAX_SAFE_INTEGER` may stand for another. */
export const isInt: Guard<number> = (value): value is number => Number.isSafeInteger(value);

/** A JSON object: not `null`, and not an array. */
export const isRecord: Guard<object> = (value): value is object =>
  Predicate.isObject(value) && !Array.isArray(value);

/** Any value inside parsed JSON: only that it's there is checked. */
export const isJson: Guard<Json> = (value): value is Json => value !== undefined;

/** One of `values`, compared with `===`. */
export const literal =
  <const T extends readonly (string | number | boolean)[]>(values: T): Guard<T[number]> =>
  (value): value is T[number] =>
    values.some((candidate) => candidate === value);

export const nullOr =
  <T>(guard: Guard<T>): Guard<T | null> =>
  (value): value is T | null =>
    value === null || guard(value);

export const arrayOf =
  <T>(guard: Guard<T>): Guard<T[]> =>
  (value): value is T[] =>
    Array.isArray(value) && value.every(guard);

export const recordOf =
  <T>(guard: Guard<T>): Guard<{ [key: string]: T }> =>
  (value): value is { [key: string]: T } =>
    Predicate.isObject(value) && Object.values(value).every(guard);

/** Matches when any of `guards` does. */
export const union =
  <const G extends readonly Guard<unknown>[]>(...guards: G): Guard<Guarded<G[number]>> =>
  (value): value is Guarded<G[number]> =>
    guards.some((guard) => guard(value));

type Fields = Readonly<Record<string, Guard<unknown>>>;

type Struct<R extends Fields, O extends Fields> = {
  -readonly [K in keyof R]: Guarded<R[K]>;
} & { -readonly [K in keyof O]?: Guarded<O[K]> };

/**
 * An object with every `required` field and, when present, each `optional` one. Other fields are
 * allowed: a newer server may send more than this client reads.
 */
export const struct =
  <R extends Fields, O extends Fields = Record<never, never>>(
    required: R,
    optional?: O,
  ): Guard<Struct<R, O>> =>
  (value): value is Struct<R, O> =>
    Predicate.isObject(value) &&
    Object.entries(required).every(([key, guard]) => guard(value[key])) &&
    Object.entries(optional ?? {}).every(
      ([key, guard]) => value[key] === undefined || guard(value[key]),
    );

/** A field's JSON kind: string literals widen to `string`, nested objects and arrays to `object`. */
type Kind<T> = T extends string
  ? string
  : T extends number
    ? number
    : T extends boolean
      ? boolean
      : T extends null
        ? null
        : T extends readonly unknown[]
          ? readonly unknown[]
          : T extends object
            ? object
            : T;

/** The check for a field `T` may leave out. */
export interface Optional<T> {
  readonly optional: Guard<T>;
}

/** Checks a field with `guard` when it's there. */
export const optional = <T>(guard: Guard<T>): Optional<T> => ({ optional: guard });

type OptionalKeys<T> = {
  [K in keyof T]-?: Record<never, never> extends Pick<T, K> ? K : never;
}[keyof T];

/**
 * A check for every field of the generated type `T`: a guard of the field's JSON kind for a
 * required field, `optional(guard)` for one `T` may leave out. A field `T` adds, drops or retypes
 * fails to compile until its check follows.
 */
export type FieldChecks<T> = {
  readonly [K in keyof T]-?: K extends OptionalKeys<T>
    ? Optional<Kind<Exclude<T[K], undefined>>>
    : Guard<Kind<T[K]>>;
};

/**
 * An object with every field of the generated type `T`, each of its JSON kind. A nested object or
 * array is checked as deep as its field's guard goes; below that the value is taken as `T` says.
 * Other fields are allowed: a newer server may send more than this client reads.
 */
export const fieldsOf = <T extends object>(fields: FieldChecks<T>): Guard<T> => {
  const checks: ReadonlyArray<readonly [string, Guard<unknown> | Optional<unknown>]> =
    Object.entries(fields);

  return (value): value is T =>
    Predicate.isObject(value) &&
    !Array.isArray(value) &&
    checks.every(([key, check]) =>
      "optional" in check
        ? value[key] === undefined || check.optional(value[key])
        : check(value[key]),
    );
};

/** For each `kind` of a tagged union `A`, the guard for the rest of that kind's fields. */
export type KindGuards<A extends { readonly kind: string }> = {
  readonly [K in A["kind"]]: Guard<Omit<Extract<A, { readonly kind: K }>, "kind">>;
};

/** One of the kinds the tagged union `A` names, with that kind's fields. */
export const byKind = <A extends { readonly kind: string }>(kinds: KindGuards<A>): Guard<A> => {
  const guards = new Map<string, Guard<unknown>>(Object.entries(kinds));

  return (value): value is A => {
    if (!Predicate.isObject(value) || !isString(value.kind)) return false;

    return guards.get(value.kind)?.(value) === true;
  };
};
