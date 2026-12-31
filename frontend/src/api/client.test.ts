import { afterEach, describe, expect, it } from "@effect/vitest";
import { Effect, Layer, Option } from "effect";
import * as HttpClient from "effect/http/HttpClient";
import * as HttpClientError from "effect/http/HttpClientError";
import * as HttpClientRequest from "effect/http/HttpClientRequest";
import * as HttpClientResponse from "effect/http/HttpClientResponse";
import { vi } from "vitest";
import type { TwoFactorRequirement } from "../gen/TwoFactorRequirement.ts";
import { onServerRevision } from "../lib/server-revision.ts";
import { applyEvents, applyPage } from "../store/reducers.ts";
import { initialState } from "../store/state.ts";
import { isTransient } from "../sync/outbox.ts";
import { decodeServerFrame } from "../sync/protocol.ts";
import { passwordSignIn, submitChallenge } from "./auth-endpoints.ts";
import { readBoot } from "./boot.ts";
import { guarded } from "./call.ts";
import { ApiClient, ApiConfig, Navigation } from "./client.ts";
import { createMessage, markRead, me, messages, room } from "./endpoints.ts";
import {
  type ApiError,
  InvalidAuthenticityToken,
  NetworkError,
  NotFound,
  PayloadTooLarge,
  RateLimited,
  ServerError,
  SudoRequired,
  TwoFactorRequired,
  Unauthorized,
} from "./errors.ts";
import { isNumber, isString } from "./json.ts";
import { uploadStorageFile } from "./storage-endpoints.ts";
import { resumeSudo, submitSudo } from "./sudo-endpoints.ts";
import { meFixture, messageFixture, pageFixture, roomDetailFixture } from "./testing.ts";
import { createThreadMessage } from "./thread-endpoints.ts";
import { completeTour } from "./tour-endpoints.ts";
import { onTwoFactorRequirement } from "./two-factor-gate.ts";
import { readTwoFactorSetup, submitTwoFactorSetup } from "./two-factor-setup-endpoints.ts";

/** What the fake server saw. */
interface Seen {
  readonly method: string;
  readonly url: URL;
  readonly csrf: string | null;
  readonly contentType: string | null;
  readonly body: string;
}

/** A canned reply: a status and body (and the build that sent it), or a dropped connection. */
type Reply = { readonly status: number; readonly body: string; readonly rev?: string } | "network";

const json = <Body>(status: number, body: Body): Reply => ({ status, body: JSON.stringify(body) });

/** A typed error reply, encoded the way the server sends it (its `_tag` and fields). */
const errorReply = (status: number, error: ApiError): Reply => json(status, { error });

const bootJson = {
  user: { id: 7, name: "Ada Lovelace", avatarUrl: "/users/7/avatar" },
  account: {
    name: "Smart Data",
    logoUrl: null,
    logoStillUrl: null,
    bannerUrl: null,
    bannerStillUrl: null,
    uploadLimitBytes: 100 * 1024 * 1024,
  },
  theme: "dark",
  textSize: "default",
  customStyles: null,
  cableUrl: "/cable",
  serviceWorkerUrl: null,
  version: "2.0.0",
  revision: null,
  appearancePreferences: null,
};

/**
 * An `ApiClient` over a fake `HttpClient` whose replies come from `answer` (by request, in
 * order). Returns the layer, what the server saw, and where Navigation was sent.
 */
function harness(answer: (seen: Seen, index: number) => Reply) {
  const seen: Seen[] = [];
  const navigations: string[] = [];

  const http = HttpClient.make((request, url) =>
    Effect.gen(function* () {
      const web = yield* HttpClientRequest.toWeb(request).pipe(Effect.orDie);
      const body = yield* Effect.promise(() => web.text());

      const entry: Seen = {
        method: request.method,
        url,
        csrf: request.headers["x-csrf-token"] ?? null,
        contentType: web.headers.get("content-type"),
        body,
      };

      seen.push(entry);

      const reply = answer(entry, seen.length - 1);

      if (reply === "network") {
        return yield* new HttpClientError.HttpClientError({
          reason: new HttpClientError.TransportError({ request, description: "offline" }),
        });
      }

      return HttpClientResponse.fromWeb(
        request,
        // A 204 can't carry a body, not even an empty one.
        new Response(reply.status === 204 ? null : reply.body, {
          status: reply.status,
          headers: {
            "content-type": "application/json",
            ...(reply.rev === undefined ? null : { "x-rev": reply.rev }),
          },
        }),
      );
    }),
  );

  const layer = ApiClient.layer.pipe(
    Layer.provide(
      Layer.mergeAll(
        Layer.succeed(HttpClient.HttpClient, http),
        ApiConfig.layer("/api/v1"),
        Layer.succeed(Navigation, {
          location: Effect.succeed("/app/rooms/12?message=4"),
          assign: (url: string) => Effect.sync(() => navigations.push(url)),
        }),
      ),
    ),
  );

  return { layer, seen, navigations };
}

function setCsrfMeta(token: string) {
  const meta = document.createElement("meta");

  meta.name = "csrf-token";
  meta.content = token;
  document.head.append(meta);
}

afterEach(() => {
  vi.unstubAllGlobals();

  for (const node of document.querySelectorAll('meta[name="csrf-token"], #boot')) {
    node.remove();
  }
});

describe("two-factor setup HTTP statuses", () => {
  for (const status of [422, 429]) {
    it.effect(`returns the setup and error wording on ${status} without navigating`, () => {
      const body = {
        kind: "error",
        message:
          status === 422
            ? "That code didn't work. Check your authenticator app and try again."
            : "Too many attempts. Try again in a few minutes.",
        setup: {
          secret: "ABCD1234",
          manualKey: "ABCD 1234",
          otpauthUri: "otpauth://totp/Smartfire:ada?secret=ABCD1234",
          qrSvg: "<svg/>",
        },
      };

      const { layer, navigations, seen } = harness(() => json(status, body));

      return Effect.gen(function* () {
        const client = yield* ApiClient;

        yield* client.setCsrfToken("held-csrf");

        expect(yield* submitTwoFactorSetup({ code: "123 456" }, null)).toEqual(body);

        expect(seen).toMatchObject([
          { method: "POST", csrf: "held-csrf", body: '{"code":"123 456"}' },
        ]);
        expect(navigations).toEqual([]);
      }).pipe(Effect.provide(layer));
    });
  }

  it.effect("leaves a signed-out setup's 401 next action to its screen", () => {
    const body = { kind: "navigate", location: "http://campfire.test/app/session/new" };
    const { layer, navigations } = harness(() => json(401, body));

    return Effect.gen(function* () {
      // The screen follows it, if it is still on screen when the answer arrives.
      expect(yield* readTwoFactorSetup()).toEqual(body);
      expect(navigations).toEqual([]);
    }).pipe(Effect.provide(layer));
  });

  it.effect(
    "fails an undecodable 401 Unauthorized without leaving when the caller navigates",
    () => {
      const { layer, navigations } = harness(() =>
        errorReply(401, new Unauthorized({ message: "Signed out" })),
      );

      return Effect.gen(function* () {
        const client = yield* ApiClient;

        const error = yield* client
          .execute(
            { method: "GET", path: "/two_factor/setup", auth: true, ownsNavigation: true },
            guarded(isNumber, "number"),
          )
          .pipe(Effect.flip);

        expect(error).toEqual(new Unauthorized({ message: "Signed out" }));
        expect(navigations).toEqual([]);
      }).pipe(Effect.provide(layer));
    },
  );
});

describe("two-factor enrollment gate", () => {
  it.effect("decodes a required setup without redirecting or exposing provisioning secrets", () => {
    const expected = new TwoFactorRequired({
      message: "Set up two-step sign-in to continue",
      requirement: { kind: "setup", location: "http://campfire.test/two_factor_setup" },
    });

    const { layer, navigations, seen } = harness(() => errorReply(403, expected));
    const reported: TwoFactorRequirement[] = [];
    const stop = onTwoFactorRequirement((requirement) => reported.push(requirement));

    return Effect.gen(function* () {
      const client = yield* ApiClient;

      const error = yield* client
        .execute({ method: "GET", path: "/settings" }, guarded(isString, "string"))
        .pipe(Effect.flip);

      expect(error._tag).toBe("TwoFactorRequired");
      expect(error).toMatchObject({ requirement: expected.requirement });
      expect(navigations).toEqual([]);
      expect(seen).toHaveLength(1);
      // The shell hears the requirement and routes to the setup screen itself.
      expect(reported).toEqual([expected.requirement]);
    }).pipe(Effect.ensuring(Effect.sync(stop)), Effect.provide(layer));
  });
});

describe("sudo HTTP statuses", () => {
  it.effect("requires sign-in for a sudo 401 that cannot decode", () => {
    const { layer, navigations } = harness(() => json(401, { kind: "error", fieldErrors: {} }));

    return Effect.gen(function* () {
      expect((yield* resumeSudo(null).pipe(Effect.flip))._tag).toBe("Unauthorized");
      expect(navigations).toEqual(["/app/session/new?return_to=%2Fapp%2Frooms%2F12%3Fmessage%3D4"]);
    }).pipe(Effect.provide(layer));
  });

  it.effect("navigates to sign-in when a sudo before-action refuses the session", () => {
    const next = { kind: "navigate", location: "http://campfire.test/app/session/new" };
    const { layer, navigations } = harness(() => json(401, next));

    return Effect.gen(function* () {
      expect(yield* resumeSudo(null)).toEqual(next);
      expect(navigations).toEqual(["http://campfire.test/app/session/new"]);
    }).pipe(Effect.provide(layer));
  });

  it.effect("decodes credential failures and expiry without leaving the SPA", () => {
    setCsrfMeta("held-token");

    const refused = { kind: "error", message: "Confirmation failed. Try again." };
    const expired = { kind: "ready", reauthentication: { methods: ["password"], retry: null } };

    const { layer, navigations } = harness((_, index) =>
      json(index === 0 ? 401 : 403, index === 0 ? refused : expired),
    );

    return Effect.gen(function* () {
      expect(yield* submitSudo({ kind: "password", password: "wrong" })).toEqual(refused);
      expect(yield* resumeSudo(null)).toEqual(expired);
      expect(navigations).toEqual([]);
    }).pipe(Effect.provide(layer));
  });

  it.effect("retains available methods and retry metadata on protected writes", () => {
    const error = new SudoRequired({
      message: "Confirm your password to continue",
      reauthentication: {
        methods: ["password", "totp"],
        retry: { method: "PATCH", path: "/api/v1/admin/custom_styles", returnTo: "/app/admin" },
      },
    });

    const { layer, navigations } = harness(() => errorReply(403, error));

    return Effect.gen(function* () {
      expect(yield* me().pipe(Effect.flip)).toEqual(error);
      expect(navigations).toEqual([]);
    }).pipe(Effect.provide(layer));
  });
});

describe("ApiClient", () => {
  it.effect("sends the meta CSRF token on writes, not on reads", () => {
    setCsrfMeta("meta-token");

    const { layer, seen } = harness((request) =>
      request.method === "GET"
        ? json(200, meFixture)
        : json(200, { roomId: 12, unread: false, firstUnreadMessageId: null, unreadCount: 0 }),
    );

    return Effect.gen(function* () {
      yield* me();
      yield* markRead(12);

      expect(seen.map((request) => [request.method, request.url.pathname, request.csrf])).toEqual([
        ["GET", "/api/v1/me", null],
        ["POST", "/api/v1/rooms/12/read", "meta-token"],
      ]);
    }).pipe(Effect.provide(layer));
  });

  it.effect("returns the wire JSON unchanged (strings, not DateTime or branded values)", () => {
    const { layer } = harness(() => json(200, meFixture));

    return Effect.gen(function* () {
      expect(yield* me()).toEqual(meFixture);
    }).pipe(Effect.provide(layer));
  });

  it.effect("reports the build that answered, whatever the answer was", () => {
    const builds: string[] = [];
    const stop = onServerRevision((revision) => builds.push(revision));

    const { layer } = harness((_seen, index) =>
      index === 0
        ? { status: 200, body: JSON.stringify(meFixture), rev: "abc123" }
        : {
            status: 404,
            body: JSON.stringify({ error: new NotFound({ message: "No such room" }) }),
            rev: "def456",
          },
    );

    return Effect.gen(function* () {
      yield* me();
      yield* Effect.flip(room(12));

      expect(builds).toEqual(["abc123", "def456"]);
    }).pipe(Effect.ensuring(Effect.sync(stop)), Effect.provide(layer));
  });

  it.effect("reports nothing for a server that doesn't name its build", () => {
    const builds: string[] = [];
    const stop = onServerRevision((revision) => builds.push(revision));
    const { layer } = harness(() => json(200, meFixture));

    return Effect.gen(function* () {
      yield* me();

      expect(builds).toEqual([]);
    }).pipe(Effect.ensuring(Effect.sync(stop)), Effect.provide(layer));
  });

  it.effect("puts the page cursor in the query", () => {
    const { layer, seen } = harness(() =>
      json(200, { messages: [], users: [], before: null, after: null, saved: [] }),
    );

    return Effect.gen(function* () {
      yield* messages(12, { around: 40 });
      yield* messages(12, null);

      expect(seen.map((request) => request.url.search)).toEqual(["?around=40", ""]);
    }).pipe(Effect.provide(layer));
  });

  it.effect("on a stale-token 422, refreshes from /boot and retries once", () => {
    setCsrfMeta("old-token");

    const { layer, seen } = harness((request, index) => {
      if (request.url.pathname === "/api/v1/boot") {
        return json(200, { ...bootJson, csrfToken: "new-token" });
      }

      return index === 0
        ? errorReply(422, new InvalidAuthenticityToken({ message: "stale" }))
        : json(200, { roomId: 12, unread: false, firstUnreadMessageId: null, unreadCount: 0 });
    });

    return Effect.gen(function* () {
      expect(yield* markRead(12)).toEqual({
        roomId: 12,
        unread: false,
        firstUnreadMessageId: null,
        unreadCount: 0,
      });
      expect(seen.map((request) => [request.url.pathname, request.csrf])).toEqual([
        ["/api/v1/rooms/12/read", "old-token"],
        ["/api/v1/boot", null],
        ["/api/v1/rooms/12/read", "new-token"],
      ]);
      expect(document.querySelector('meta[name="csrf-token"]')?.getAttribute("content")).toBe(
        "new-token",
      );
    }).pipe(Effect.provide(layer));
  });

  it.effect("keeps a write retryable when the token refresh gets an HTML 503", () => {
    setCsrfMeta("old-token");

    const { layer, seen } = harness((request) =>
      request.url.pathname === "/api/v1/boot"
        ? { status: 503, body: "<!DOCTYPE html><title>Restarting</title>" }
        : errorReply(422, new InvalidAuthenticityToken({ message: "stale" })),
    );

    return Effect.gen(function* () {
      const failure = yield* Effect.flip(markRead(12));

      expect(failure).toBeInstanceOf(NetworkError);
      expect(failure.message).toContain("503");
      expect(isTransient(failure)).toBe(true);
      expect(seen.map((request) => request.url.pathname)).toEqual([
        "/api/v1/rooms/12/read",
        "/api/v1/boot",
      ]);
    }).pipe(Effect.provide(layer));
  });

  it.effect("gives the token refresh's own status to a JSON reply without a token", () => {
    setCsrfMeta("old-token");

    const { layer } = harness((request) =>
      request.url.pathname === "/api/v1/boot"
        ? json(503, { error: "restarting" })
        : errorReply(422, new InvalidAuthenticityToken({ message: "stale" })),
    );

    return Effect.gen(function* () {
      const failure = yield* Effect.flip(markRead(12));

      expect(failure).toEqual(
        new ServerError({ status: 503, message: "The boot reply had no token" }),
      );
      expect(isTransient(failure)).toBe(true);
    }).pipe(Effect.provide(layer));
  });

  it.effect("fails an empty 200 as an unusable reply rather than a message", () => {
    setCsrfMeta("token");

    const { layer } = harness(() => ({ status: 200, body: "" }));

    return Effect.gen(function* () {
      const failure = yield* Effect.flip(
        createMessage(12, {
          clientMessageId: "c1",
          markdownSource: "hello",
          replyToMessageId: null,
          replyNotifyAuthor: null,
          attachmentSignedId: null,
        }),
      );

      expect(failure).toBeInstanceOf(ServerError);
      expect(failure).toMatchObject({ status: 200 });
      expect(isTransient(failure)).toBe(false);
    }).pipe(Effect.provide(layer));
  });

  for (const [what, body] of [
    ["{}", {}],
    ["an error object", { error: "unavailable" }],
  ] as const) {
    it.effect(`fails a room or thread send whose 200 reply is ${what}`, () => {
      setCsrfMeta("token");

      const { layer } = harness(() => json(200, body));

      const sent = {
        clientMessageId: "c1",
        markdownSource: "hello",
        replyToMessageId: null,
        replyNotifyAuthor: null,
        attachmentSignedId: null,
      };

      return Effect.gen(function* () {
        for (const failure of [
          yield* Effect.flip(createMessage(12, sent)),
          yield* Effect.flip(createThreadMessage(88, sent)),
        ]) {
          expect(failure).toEqual(
            new ServerError({ status: 200, message: "Unexpected message reply" }),
          );
          expect(isTransient(failure)).toBe(false);
        }
      }).pipe(Effect.provide(layer));
    });
  }

  for (const [name, heldCards] of [
    ["a card without data", [{ kind: "github" }]],
    ["a null card", [null]],
  ] as const) {
    it.effect(`applies a cards event over a sent or paged message with ${name}`, () => {
      setCsrfMeta("token");

      const github = {
        kind: "github",
        data: {
          pullRequestId: 9,
          owner: "acme",
          repo: "app",
          number: 9,
          url: "https://github.com/acme/app/pull/9",
        },
      };

      const held = { ...messageFixture(1, 12), cards: heldCards };

      const { layer } = harness((request) =>
        request.method === "GET"
          ? json(200, { ...pageFixture([]), messages: [held] })
          : json(200, held),
      );

      const sent = {
        clientMessageId: "c1",
        markdownSource: "hello",
        replyToMessageId: null,
        replyNotifyAuthor: null,
        attachmentSignedId: null,
      };

      const cardsThenTyping = JSON.stringify({
        t: "batch",
        events: [
          {
            seq: 1,
            topic: "room:12",
            type: "message.cards",
            data: {
              messageId: 1,
              roomId: 12,
              threadId: null,
              cards: [github],
              asOf: "2099-01-01T00:00:00Z",
            },
          },
          { seq: 2, topic: "room:12", type: "typing", data: { userId: 8, on: true } },
        ],
      });

      return Effect.gen(function* () {
        const replies = [yield* createMessage(12, sent), yield* createThreadMessage(88, sent)];

        for (const reply of replies) {
          expect(reply.cards).toEqual([]);
        }

        // A page read is taken unchecked, so the store may still hold the unreadable card.
        const pages = [...replies.map((reply) => pageFixture([reply])), yield* messages(12, null)];

        for (const page of pages) {
          const frame = Option.getOrThrow(yield* decodeServerFrame(cardsThenTyping));

          if (frame.t !== "batch") throw new Error(`Expected a batch, got ${frame.t}`);

          const seeded = applyPage(initialState, 12, page, "replace");
          const next = applyEvents(seeded, frame.events, 1_000);

          expect(next.messages[1]?.cards).toEqual([github]);
          expect(next.typing["room:12"]?.[8]).toBeDefined();
        }
      }).pipe(Effect.provide(layer));
    });
  }

  for (const status of [200, 403]) {
    it.effect(`fails a write for good when the token refresh's ${status} body is empty`, () => {
      setCsrfMeta("old-token");

      const { layer, seen } = harness((request) =>
        request.url.pathname === "/api/v1/boot"
          ? { status, body: "" }
          : errorReply(422, new InvalidAuthenticityToken({ message: "stale" })),
      );

      return Effect.gen(function* () {
        const failure = yield* Effect.flip(markRead(12));

        expect(failure).toEqual(
          new ServerError({ status, message: "The boot reply had no token" }),
        );
        expect(isTransient(failure)).toBe(false);
        expect(seen.map((request) => request.url.pathname)).toEqual([
          "/api/v1/rooms/12/read",
          "/api/v1/boot",
        ]);
      }).pipe(Effect.provide(layer));
    });
  }

  it.effect("retries a stale token only once", () => {
    setCsrfMeta("old-token");

    const { layer, seen } = harness((request) =>
      request.url.pathname === "/api/v1/boot"
        ? json(200, { ...bootJson, csrfToken: "new-token" })
        : errorReply(422, new InvalidAuthenticityToken({ message: "stale" })),
    );

    return Effect.gen(function* () {
      expect(yield* Effect.flip(markRead(12))).toEqual(
        new InvalidAuthenticityToken({ message: "stale" }),
      );
      expect(seen.map((request) => request.url.pathname)).toEqual([
        "/api/v1/rooms/12/read",
        "/api/v1/boot",
        "/api/v1/rooms/12/read",
      ]);
    }).pipe(Effect.provide(layer));
  });

  it.effect("sends a stored file as the body itself, whole again after a stale token", () => {
    setCsrfMeta("old-token");

    const { layer, seen } = harness((request, index) => {
      if (request.url.pathname === "/api/v1/boot") {
        return json(200, { ...bootJson, csrfToken: "new-token" });
      }

      return index === 0
        ? errorReply(422, new InvalidAuthenticityToken({ message: "stale" }))
        : errorReply(413, new PayloadTooLarge({ message: "Files can be up to 10 MiB" }));
    });

    return Effect.gen(function* () {
      const file = new Blob(["a,b\n1,2\n"], { type: "text/csv" });

      expect(yield* Effect.flip(uploadStorageFile(4, "reports/Q4 plan.csv", file))).toEqual(
        new PayloadTooLarge({ message: "Files can be up to 10 MiB" }),
      );
      expect(
        seen.map(({ method, url, contentType, body }) => [method, url.pathname, contentType, body]),
      ).toEqual([
        ["PUT", "/api/v1/storage/4/reports/Q4%20plan.csv", "text/csv", "a,b\n1,2\n"],
        ["GET", "/api/v1/boot", null, ""],
        ["PUT", "/api/v1/storage/4/reports/Q4%20plan.csv", "text/csv", "a,b\n1,2\n"],
      ]);
    }).pipe(Effect.provide(layer));
  });

  it.effect("treats a 422 without a JSON body as a stale token too", () => {
    setCsrfMeta("old-token");

    const { layer, seen } = harness((request, index) => {
      if (request.url.pathname === "/api/v1/boot") {
        return json(200, { ...bootJson, csrfToken: "new-token" });
      }

      return index === 0
        ? { status: 422, body: "Unprocessable" }
        : json(200, { roomId: 12, unread: false, firstUnreadMessageId: null, unreadCount: 0 });
    });

    return Effect.gen(function* () {
      yield* markRead(12);

      expect(seen.at(-1)?.csrf).toBe("new-token");
    }).pipe(Effect.provide(layer));
  });

  it.effect("sends a root request from the origin, retrying its bare stale-token 422", () => {
    setCsrfMeta("old-token");

    const { layer, seen } = harness((request, index) => {
      if (request.url.pathname === "/api/v1/boot") {
        return json(200, { ...bootJson, csrfToken: "new-token" });
      }

      return index === 0 ? { status: 422, body: "" } : { status: 204, body: "" };
    });

    return Effect.gen(function* () {
      yield* completeTour();

      expect(seen.map((request) => [request.method, request.url.pathname, request.csrf])).toEqual([
        ["PATCH", "/users/me/tour", "old-token"],
        ["GET", "/api/v1/boot", null],
        ["PATCH", "/users/me/tour", "new-token"],
      ]);
    }).pipe(Effect.provide(layer));
  });

  it.effect("without a meta token (dev), fetches one before the first write", () => {
    const { layer, seen } = harness((request) =>
      request.url.pathname === "/api/v1/boot"
        ? json(200, { ...bootJson, csrfToken: "dev-token" })
        : json(200, { roomId: 12, unread: false, firstUnreadMessageId: null, unreadCount: 0 }),
    );

    return Effect.gen(function* () {
      yield* markRead(12);
      yield* markRead(12);

      expect(seen.map((request) => [request.url.pathname, request.csrf])).toEqual([
        ["/api/v1/boot", null],
        ["/api/v1/rooms/12/read", "dev-token"],
        ["/api/v1/rooms/12/read", "dev-token"],
      ]);
    }).pipe(Effect.provide(layer));
  });

  it.effect("on 401, sends the person to sign in and back, and fails Unauthorized", () => {
    const { layer, navigations } = harness(() =>
      errorReply(401, new Unauthorized({ message: "Signed out" })),
    );

    return Effect.gen(function* () {
      expect(yield* Effect.flip(me())).toEqual(new Unauthorized({ message: "Signed out" }));
      expect(navigations).toEqual(["/app/session/new?return_to=%2Fapp%2Frooms%2F12%3Fmessage%3D4"]);
    }).pipe(Effect.provide(layer));
  });

  it.effect("clears the app badge before leaving an expired session", () => {
    const clearAppBadge = vi.fn(async () => undefined);
    vi.stubGlobal("navigator", { clearAppBadge });
    const { layer } = harness(() => errorReply(401, new Unauthorized({ message: "Signed out" })));

    return Effect.gen(function* () {
      yield* Effect.flip(me());
      expect(clearAppBadge).toHaveBeenCalledOnce();
    }).pipe(Effect.provide(layer));
  });

  it.effect("decodes typed error bodies", () => {
    const replies: Reply[] = [
      errorReply(404, new NotFound({ message: "No such room" })),
      errorReply(429, new RateLimited({ message: "Slow down", retryAfter: 30 })),
    ];

    const { layer } = harness((_request, index) => replies[index] ?? "network");

    return Effect.gen(function* () {
      const notFound = yield* Effect.flip(room(99));

      expect(notFound).toBeInstanceOf(NotFound);
      expect(notFound).toEqual(new NotFound({ message: "No such room" }));
      expect(yield* Effect.flip(room(99))).toEqual(
        new RateLimited({ message: "Slow down", retryAfter: 30 }),
      );
    }).pipe(Effect.provide(layer));
  });

  it.effect(
    "maps 5xx and undecodable errors to ServerError and dropped requests to NetworkError",
    () => {
      const replies: Reply[] = [
        { status: 502, body: "<html>Bad gateway</html>" },
        json(418, { error: { kind: "Teapot", message: "?" } }),
        "network",
      ];

      const { layer } = harness((_request, index) => replies[index] ?? "network");

      return Effect.gen(function* () {
        const first = yield* Effect.flip(room(12));
        const second = yield* Effect.flip(room(12));
        const third = yield* Effect.flip(room(12));

        expect(first).toBeInstanceOf(ServerError);
        expect(first).toMatchObject({ status: 502 });
        expect(second).toBeInstanceOf(ServerError);
        expect(second).toMatchObject({ status: 418 });
        expect(third).toBeInstanceOf(NetworkError);
      }).pipe(Effect.provide(layer));
    },
  );

  it.effect(
    "fails a success body that isn't JSON, or that its decoder refuses, with ServerError",
    () => {
      const replies: Reply[] = [
        json(200, roomDetailFixture(12)),
        { status: 200, body: "{" },
        json(200, "not a number"),
      ];

      const { layer } = harness((_request, index) => replies[index] ?? "network");

      return Effect.gen(function* () {
        const client = yield* ApiClient;

        expect(yield* room(12)).toEqual(roomDetailFixture(12));

        const truncated = yield* Effect.flip(room(12));

        expect(truncated).toBeInstanceOf(ServerError);
        expect(truncated).toMatchObject({ status: 200 });

        const refused = yield* Effect.flip(
          client.execute({ method: "GET", path: "/count" }, guarded(isNumber, "count")),
        );

        expect(refused).toBeInstanceOf(ServerError);
        expect(refused).toMatchObject({ status: 200, message: "Unexpected count" });
      }).pipe(Effect.provide(layer));
    },
  );
});

describe("readBoot", () => {
  it.effect("parses the boot JSON the shell inlined", () => {
    const script = document.createElement("script");

    script.type = "application/json";
    script.id = "boot";
    script.textContent = JSON.stringify(bootJson);
    document.body.append(script);

    const { layer, seen } = harness(() => "network");

    return Effect.gen(function* () {
      expect(yield* readBoot()).toEqual(bootJson);
      expect(seen).toEqual([]);
    }).pipe(Effect.provide(layer));
  });

  it.effect("falls back to GET /boot and adopts its CSRF token", () => {
    const { layer, seen } = harness((request) =>
      request.url.pathname === "/api/v1/boot"
        ? json(200, { ...bootJson, csrfToken: "boot-token" })
        : json(200, { roomId: 12, unread: false, firstUnreadMessageId: null, unreadCount: 0 }),
    );

    return Effect.gen(function* () {
      expect(yield* readBoot()).toEqual(bootJson);

      yield* markRead(12);

      expect(seen.map((request) => [request.url.pathname, request.csrf])).toEqual([
        ["/api/v1/boot", null],
        ["/api/v1/rooms/12/read", "boot-token"],
      ]);
    }).pipe(Effect.provide(layer));
  });
});

describe("auth response statuses", () => {
  it.effect("keeps credential failures on the sign-in flow instead of navigating on 401", () => {
    const error = { kind: "error", fieldErrors: { base: ["Too many requests or unauthorized."] } };
    const { layer, seen, navigations } = harness(() => json(401, error));

    return Effect.gen(function* () {
      const client = yield* ApiClient;
      yield* client.setCsrfToken("signed-out-token");
      expect(
        yield* passwordSignIn({ emailAddress: "unknown@example.com", password: "wrong" }),
      ).toEqual(error);
      expect(seen[0]?.csrf).toBe("signed-out-token");
      expect(navigations).toEqual([]);
    }).pipe(Effect.provide(layer));
  });

  it.effect(
    "refreshes signed-out CSRF and retries once without treating a bad code as stale",
    () => {
      const error = { kind: "error", fieldErrors: { code: ["That code didn't work."] } };

      const { layer, seen, navigations } = harness((request, index) => {
        if (request.url.pathname === "/api/v1/session/boot") {
          return json(200, { csrfToken: "fresh-signed-out-token" });
        }

        return index === 0 ? { status: 422, body: "" } : json(422, error);
      });

      return Effect.gen(function* () {
        const client = yield* ApiClient;
        yield* client.setCsrfToken("stale-token");
        expect(yield* submitChallenge({ code: "invalid", rememberDevice: false })).toEqual(error);
        expect(seen.map((request) => request.url.pathname)).toEqual([
          "/api/v1/two_factor/challenge",
          "/api/v1/session/boot",
          "/api/v1/two_factor/challenge",
        ]);
        expect(seen[2]?.csrf).toBe("fresh-signed-out-token");
        expect(navigations).toEqual([]);
      }).pipe(Effect.provide(layer));
    },
  );
});

describe("auth token bootstrap", () => {
  it.effect("gets a public CSRF token before the first signed-out write", () => {
    const { layer, seen } = harness((request) =>
      request.method === "GET"
        ? json(200, { csrfToken: "public-token" })
        : json(200, {
            kind: "secondFactorRequired",
            challenge: { methods: ["totp", "recoveryCode"], rememberDevice: true },
          }),
    );

    return Effect.gen(function* () {
      expect(
        (yield* passwordSignIn({ emailAddress: "ada@example.com", password: "secret" })).kind,
      ).toBe("secondFactorRequired");
      expect(seen.map((request) => request.url.pathname)).toEqual([
        "/api/v1/session/boot",
        "/api/v1/session",
      ]);
      expect(seen[1]?.csrf).toBe("public-token");
    }).pipe(Effect.provide(layer));
  });
});
