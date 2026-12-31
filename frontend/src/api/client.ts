import { Context, Data, Effect, Layer, Option, Ref } from "effect";
import * as FetchHttpClient from "effect/http/FetchHttpClient";
import * as HttpBody from "effect/http/HttpBody";
import * as HttpClient from "effect/http/HttpClient";
import * as HttpClientRequest from "effect/http/HttpClientRequest";
import type * as HttpClientResponse from "effect/http/HttpClientResponse";
import { clearAppBadge } from "../lib/app-badge.ts";
import { gatedFetch } from "../lib/network-gate.ts";
import { noteServerRevision } from "../lib/server-revision.ts";
import {
  type ApiFailure,
  type DecodeError,
  InvalidAuthenticityToken,
  isApiErrorResponse,
  NetworkError,
  ServerError,
  TwoFactorRequired,
  toApiError,
  Unauthorized,
} from "./errors.ts";
import { isString, type Json, literal, parseJson, parseWith, struct } from "./json.ts";
import { Reauthentication } from "./reauthentication.ts";
import { reportTwoFactorRequirement } from "./two-factor-gate.ts";

/** Where the JSON API lives: `/api/v1` on the serving origin (Vite proxies it to Rust in dev). */
export class ApiConfig extends Context.Service<ApiConfig, { readonly baseUrl: string }>()(
  "smartfire/api/ApiConfig",
) {
  static readonly layer = (baseUrl: string) => Layer.succeed(ApiConfig, { baseUrl });
}

/** The URL of an API path such as `/me`. Endpoint functions build on this. */
export const endpointUrl = Effect.fn("endpointUrl")(function* (path: string) {
  const { baseUrl } = yield* ApiConfig;

  return `${baseUrl}${path}`;
});

/**
 * The browser's address bar, behind a service so tests never touch `window.location`. The client
 * uses it to send a signed-out person to sign in and back.
 */
export class Navigation extends Context.Service<
  Navigation,
  {
    /** The current path and query, e.g. `/app/rooms/12?message=4`. */
    readonly location: Effect.Effect<string>;
    /** Leaves the SPA for `url` (a full page load). */
    readonly assign: (url: string) => Effect.Effect<void>;
  }
>()("smartfire/api/Navigation") {
  static readonly layerBrowser = Layer.succeed(Navigation, {
    location: Effect.sync(() => `${window.location.pathname}${window.location.search}`),
    assign: (url: string) => Effect.sync(() => addressBar.assign(url)),
  });
}

/** The browser's real `location.assign`, as an object so a test can watch the app leave. */
export const addressBar = {
  assign(url: string): void {
    window.location.assign(url);
  },
};

/** One `/api/v1` request. Bodies and replies are JSON, except a `form` or `file` body. */
export interface ApiRequest {
  readonly method: "GET" | "POST" | "PATCH" | "PUT" | "DELETE";
  /** Below the API base, e.g. `/rooms/12/messages`; from the origin's root with `root`. */
  readonly path: string;
  /**
   * `path` is from the origin's root, not the API base: for the few classic endpoints the SPA
   * still calls (the product tour's stamp), with the same token, retry and sign-in handling.
   */
  readonly root?: true;
  readonly query?: Readonly<Record<string, string>>;
  readonly body?: Json;
  /**
   * A `multipart/form-data` body instead of `body`, for the signed-out forms that carry a file
   * (the join form's and first run's avatar). Signed-in uploads go through direct uploads.
   */
  readonly form?: FormData;
  /** The file itself as the body, under its own type. */
  readonly file?: Blob;
  /** Sent as `Idempotency-Key`: the server answers a repeat of this write with its first reply. */
  readonly idempotencyKey?: string;
  /** Credential refusals are decoded next actions; token refresh uses the public auth boot. */
  readonly auth?: true;
  /**
   * The body or the reply carries a credential (a pasted token, a key shown once). A write that
   * needs a fresh confirmation is then never kept in storage for after a Google confirmation.
   */
  readonly secret?: true;
  /**
   * The caller follows a 401's next action itself, so the client doesn't leave the page for it: a
   * screen that may be gone by the time the answer arrives, and must not navigate then.
   */
  readonly ownsNavigation?: true;
}

/** Takes a success body as `A`; a `DecodeError` becomes a `ServerError`. */
export type ResponseDecoder<A> = (json: Json) => Effect.Effect<A, DecodeError>;

interface ApiResponse<A> {
  readonly status: number;
  readonly body: A;
}

/**
 * The `/api/v1` client: JSON in and out, the CSRF token on every write (refreshed and retried once
 * when stale), a redirect to sign in on 401, a write held for a fresh confirmation replayed once
 * the person confirms (with a `Reauthentication` service), and typed errors for everything else.
 */
export class ApiClient extends Context.Service<
  ApiClient,
  {
    readonly execute: <A>(
      request: ApiRequest,
      decode: ResponseDecoder<A>,
    ) => Effect.Effect<A, ApiFailure>;
    readonly executeWithStatus: <A>(
      request: ApiRequest,
      decode: ResponseDecoder<A>,
    ) => Effect.Effect<ApiResponse<A>, ApiFailure>;
    /** Adopts a CSRF token learned elsewhere (the dev boot endpoint carries one). */
    readonly setCsrfToken: (token: string) => Effect.Effect<void>;
    /**
     * The CSRF token writes carry (fetched first when none is held), for the few requests that
     * must go out as a raw `keepalive` fetch; `null` when it can't be had.
     */
    readonly csrfToken: Effect.Effect<string | null>;
  }
>()("smartfire/api/ApiClient") {
  /** Needs an `HttpClient`, `ApiConfig` and `Navigation`; uses `Reauthentication` when given. */
  static readonly layer = Layer.effect(
    ApiClient,
    Effect.gen(function* () {
      const http = yield* HttpClient.HttpClient;
      const { baseUrl } = yield* ApiConfig;
      const navigation = yield* Navigation;
      const reauthentication = yield* Effect.serviceOption(Reauthentication);
      const token = yield* Ref.make(readCsrfMeta());

      const setCsrfToken = (fresh: string) =>
        Ref.set(token, fresh).pipe(Effect.andThen(Effect.sync(() => writeCsrfMeta(fresh))));

      const refreshToken = (auth?: true) =>
        refreshCsrfToken(http, baseUrl, auth).pipe(Effect.tap(setCsrfToken));

      const attempt = Effect.fnUntraced(function* <A>(
        request: ApiRequest,
        decode: ResponseDecoder<A>,
      ) {
        const isWrite = request.method !== "GET";
        const held = isWrite ? yield* Ref.get(token) : null;
        const csrf = isWrite && held === null ? yield* refreshToken(request.auth) : held;

        const response = yield* http.execute(toHttpRequest(baseUrl, request, csrf)).pipe(
          Effect.catchReason(
            "HttpClientError",
            "TransportError",
            (reason) => Effect.fail(new NetworkError({ message: reason.message })),
            (reason) => Effect.fail(new ServerError({ status: 0, message: reason.message })),
          ),
        );

        // Every answer names the build that gave it: a tab left open hears of a deploy this way.
        noteServerRevision(response.headers["x-rev"] ?? response.headers["x-version"]);

        if (response.status >= 200 && response.status < 300) {
          const body = yield* readSuccess(response, decode);

          return { status: response.status, body };
        }

        if (
          request.auth === true &&
          [400, 401, 403, 404, 410, 422, 429].includes(response.status)
        ) {
          return yield* readSuccess(response, decode).pipe(
            Effect.tap((body) => {
              if (response.status !== 401 || request.ownsNavigation === true) return Effect.void;

              const next = decodeNavigation(body);

              return Option.isSome(next) ? navigation.assign(next.value.location) : Effect.void;
            }),
            Effect.map((body) => ({ status: response.status, body })),
            Effect.catchTag("ServerError", (error) =>
              [401, 403, 422].includes(response.status)
                ? readFailure(response, navigation, request.ownsNavigation !== true)
                : Effect.fail(error),
            ),
          );
        }

        return yield* readFailure(response, navigation, request.ownsNavigation !== true);
      });

      const once = <A>(request: ApiRequest, decode: ResponseDecoder<A>) =>
        attempt(request, decode).pipe(
          Effect.catchTag("StaleCsrfToken", () =>
            refreshToken(request.auth).pipe(
              Effect.andThen(attempt(request, decode)),
              Effect.catchTag("StaleCsrfToken", (stale) => Effect.fail(stale.error)),
            ),
          ),
        );

      // A write the server holds for a fresh confirmation waits for it, then goes again once.
      const executeWithStatus = <A>(
        request: ApiRequest,
        decode: ResponseDecoder<A>,
      ): Effect.Effect<ApiResponse<A>, ApiFailure> => {
        if (Option.isNone(reauthentication) || request.method === "GET" || request.auth === true) {
          return once(request, decode);
        }

        const gate = reauthentication.value;

        return Effect.flatMap(gate.ticket, (ticket) =>
          once(request, decode).pipe(
            Effect.catchTag("SudoRequired", (required) =>
              gate.confirm(required, request, ticket).pipe(Effect.andThen(once(request, decode))),
            ),
          ),
        );
      };

      const csrfToken = Effect.flatMap(Ref.get(token), (held) =>
        held === null ? Effect.orElseSucceed(refreshToken(), () => null) : Effect.succeed(held),
      );

      return ApiClient.of({
        execute: (request, decode) =>
          Effect.map(executeWithStatus(request, decode), (response) => response.body),
        executeWithStatus,
        setCsrfToken,
        csrfToken,
      });
    }),
  );

  /** The app's client: `fetch` with same-origin credentials, the real address bar. */
  static readonly layerBrowser = (baseUrl: string) =>
    ApiClient.layer.pipe(
      Layer.provide(
        Layer.mergeAll(ApiConfig.layer(baseUrl), Navigation.layerBrowser, sameOriginFetch),
      ),
    );
}

/**
 * `fetch` with the session cookie (same origin only), each send behind the network gate: the
 * first try, CSRF token reads and every retry all stop once another account answered the page.
 */
const sameOriginFetch = Layer.effect(
  HttpClient.HttpClient,
  Effect.map(HttpClient.HttpClient, (client) =>
    HttpClient.transform(client, (response) =>
      response.pipe(
        Effect.provideService(FetchHttpClient.RequestInit, { credentials: "same-origin" }),
        Effect.provideService(FetchHttpClient.Fetch, gatedFetch),
      ),
    ),
  ),
).pipe(Layer.provide(FetchHttpClient.layer));

/** A 422 that says the CSRF token was stale; `error` is what surfaces if the retry fails too. */
class StaleCsrfToken extends Data.TaggedError("StaleCsrfToken")<{
  readonly error: InvalidAuthenticityToken | ServerError;
}> {}

/** The masked token the Rust shell puts in `<meta name="csrf-token">`; `null` in dev. */
function readCsrfMeta(): string | null {
  if (!("document" in globalThis)) {
    return null;
  }

  return document.querySelector('meta[name="csrf-token"]')?.getAttribute("content") ?? null;
}

function writeCsrfMeta(token: string): void {
  if (!("document" in globalThis)) return;

  const existing = document.querySelector<HTMLMetaElement>('meta[name="csrf-token"]');
  const meta = existing ?? document.createElement("meta");

  meta.name = "csrf-token";
  meta.content = token;

  if (existing === null) document.head.append(meta);
}

function toHttpRequest(
  baseUrl: string,
  request: ApiRequest,
  csrf: string | null,
): HttpClientRequest.HttpClientRequest {
  const url = request.root === true ? request.path : `${baseUrl}${request.path}`;

  let built = HttpClientRequest.make(request.method)(url).pipe(HttpClientRequest.acceptJson);

  if (request.query !== undefined) {
    built = HttpClientRequest.setUrlParams(built, request.query);
  }

  if (csrf !== null && request.method !== "GET") {
    built = HttpClientRequest.setHeader(built, "X-CSRF-Token", csrf);
  }

  if (request.idempotencyKey !== undefined) {
    built = HttpClientRequest.setHeader(built, "Idempotency-Key", request.idempotencyKey);
  }

  if (request.body !== undefined) {
    built = HttpClientRequest.bodyJsonUnsafe(built, request.body);
  } else if (request.form !== undefined) {
    built = HttpClientRequest.bodyFormData(built, request.form);
  } else if (request.file !== undefined) {
    const contentType = request.file.type === "" ? "application/octet-stream" : request.file.type;

    built = HttpClientRequest.setBody(built, HttpBody.raw(request.file, { contentType }));
  }

  return built;
}

const isCsrfReply = struct({ csrfToken: isString });

/**
 * Fetches a fresh CSRF token from the boot endpoint. A body that isn't JSON (a proxy's or the
 * server's HTML error page while it restarts) fails as a `NetworkError`, so a queued write retries;
 * JSON without a token, or an empty body, is a `ServerError` with the reply's own status.
 */
function refreshCsrfToken(
  http: HttpClient.HttpClient,
  baseUrl: string,
  auth?: true,
): Effect.Effect<string, NetworkError | ServerError> {
  return http
    .get(`${baseUrl}${auth === true ? "/session/boot" : "/boot"}`, { acceptJson: true })
    .pipe(
      Effect.flatMap((response) =>
        Effect.map(response.text, (text) => ({ status: response.status, text })),
      ),
      Effect.catchTag("HttpClientError", (error) =>
        Effect.fail(new NetworkError({ message: error.message })),
      ),
      Effect.flatMap(({ status, text }): Effect.Effect<string, NetworkError | ServerError> => {
        const json = text.trim() === "" ? Option.some(null) : parseJson(text);

        if (Option.isNone(json)) {
          return Effect.fail(
            new NetworkError({ message: `The boot reply (HTTP ${status}) wasn't JSON` }),
          );
        }

        return isCsrfReply(json.value)
          ? Effect.succeed(json.value.csrfToken)
          : Effect.fail(new ServerError({ status, message: "The boot reply had no token" }));
      }),
    );
}

function readSuccess<A>(
  response: HttpClientResponse.HttpClientResponse,
  decode: ResponseDecoder<A>,
): Effect.Effect<A, ServerError> {
  const fail = (message: string) =>
    Effect.fail(new ServerError({ status: response.status, message }));

  return response.text.pipe(
    Effect.catchTag("HttpClientError", (error) => fail(error.message)),
    Effect.flatMap((text) =>
      text === ""
        ? Effect.succeed(null)
        : Option.match(parseJson(text), {
            onNone: () => fail("The reply wasn't JSON"),
            onSome: Effect.succeed,
          }),
    ),
    Effect.flatMap((json) =>
      decode(json).pipe(Effect.catchTag("DecodeError", (error) => fail(error.message))),
    ),
  );
}

const isNavigation = struct({ kind: literal(["navigate"]), location: isString });

/** A credential answer's next page, when it names one. */
const decodeNavigation = <A>(body: A) => (isNavigation(body) ? Option.some(body) : Option.none());

/** A failed response's typed error, when its body is one. */
const decodeErrorBody = (text: string) =>
  Option.map(parseWith(text, isApiErrorResponse), (body) => toApiError(body.error));

/**
 * Turns a non-2xx response into its typed error; 401 also leaves for the sign-in page (unless the
 * caller owns navigation), and the two-step enrollment gate is reported to its listeners.
 */
function readFailure(
  response: HttpClientResponse.HttpClientResponse,
  navigation: Navigation["Service"],
  leaveOnSignOut: boolean,
): Effect.Effect<never, ApiFailure | StaleCsrfToken> {
  return Effect.gen(function* () {
    const text = yield* response.text.pipe(Effect.orElseSucceed(() => ""));

    const decoded = decodeErrorBody(text);

    const fallback = new ServerError({
      status: response.status,
      message:
        response.status === 413
          ? "That file is too large. Choose a smaller one."
          : `The server answered ${response.status}`,
    });

    if (response.status === 401) {
      if (leaveOnSignOut) {
        const location = yield* navigation.location;

        yield* Effect.promise(clearAppBadge);
        yield* navigation.assign(`/app/session/new?return_to=${encodeURIComponent(location)}`);
      }

      const error = Option.getOrUndefined(decoded);

      return yield* error instanceof Unauthorized
        ? error
        : new Unauthorized({ message: "Sign in to continue" });
    }

    if (response.status === 422) {
      // A 422 without a JSON error body is the CSRF check's bare rejection.
      if (Option.isNone(decoded)) {
        return yield* new StaleCsrfToken({ error: fallback });
      }

      if (decoded.value instanceof InvalidAuthenticityToken) {
        return yield* new StaleCsrfToken({ error: decoded.value });
      }
    }

    // The enrollment gate: the caller still fails, and the shell routes to the setup screen.
    const refusal = Option.getOrUndefined(decoded);

    if (refusal instanceof TwoFactorRequired) {
      yield* Effect.sync(() => reportTwoFactorRequirement(refusal.requirement));
    }

    return yield* Option.getOrElse(decoded, () => fallback);
  });
}
