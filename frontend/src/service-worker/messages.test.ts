import { describe, expect, it } from "vitest";
import {
  announcesNewerBuild,
  asksAboutPageLoad,
  CALL_ACTIVE,
  callActiveMessage,
  NAVIGATE_NOTIFICATION,
  notificationNavigateHref,
  PAGE_BUILD,
  pageBuildMessage,
  PUSH_SUBSCRIPTION_CHANGED,
  pushSubscriptionChange,
  REQUEST_PAGE_BUILD,
  requestsPageBuild,
  routeOutcome,
  UPDATE_AVAILABLE,
} from "./messages.ts";

const origin = "https://smartfire.test";

describe("page build messages", () => {
  it("uses the actual entry URL, preserving its complete identity", () => {
    const page = `${origin}/app/assets/index-abCD1234.js?build=b`;

    expect(pageBuildMessage({ data: { kind: PAGE_BUILD, page } }, origin)).toBe(page);
    expect(requestsPageBuild({ data: { kind: REQUEST_PAGE_BUILD } })).toBe(true);
  });

  it("rejects malformed messages, foreign origins and private or unhashed URLs", () => {
    for (const value of [
      null,
      "build",
      {},
      { kind: PAGE_BUILD, page: 12 },
      { kind: PAGE_BUILD, page: { toString: 12 } },
      { kind: PAGE_BUILD, page: "/app/assets/index-abCD1234.js" },
      { kind: PAGE_BUILD, page: "https://elsewhere.test/app/assets/index-abCD1234.js" },
      { kind: PAGE_BUILD, page: `${origin}/api/v1/boot` },
      { kind: PAGE_BUILD, page: `${origin}/app/assets/index.js` },
      { kind: "another-message", page: `${origin}/app/assets/index-abCD1234.js` },
    ]) {
      expect(pageBuildMessage({ data: value }, origin)).toBeNull();
      expect(requestsPageBuild({ data: value })).toBe(false);
    }
  });
});

describe("notification navigation messages", () => {
  it.each([
    ["/app/r/12/t/56?m=34#x", "/app/r/12/t/56?m=34#x"],
    [`${origin}/app/activity`, "/app/activity"],
    ["/app/", "/app/"],
  ])("opens %s at %s", (href, expected) => {
    expect(notificationNavigateHref({ data: { kind: NAVIGATE_NOTIFICATION, href } }, origin)).toBe(
      expected,
    );
  });

  it("rejects malformed messages, foreign origins and pages outside the app", () => {
    for (const value of [
      null,
      "/app/",
      {},
      { kind: NAVIGATE_NOTIFICATION },
      { kind: NAVIGATE_NOTIFICATION, href: 12 },
      { kind: NAVIGATE_NOTIFICATION, href: { toString: 12 } },
      { kind: NAVIGATE_NOTIFICATION, href: "https://" },
      { kind: NAVIGATE_NOTIFICATION, href: "https://elsewhere.test/app/r/12" },
      { kind: NAVIGATE_NOTIFICATION, href: "//elsewhere.test/app/r/12" },
      { kind: NAVIGATE_NOTIFICATION, href: "/app/../session/new" },
      { kind: NAVIGATE_NOTIFICATION, href: "/rooms/12" },
      { kind: "another-message", href: "/app/r/12" },
    ]) {
      expect(notificationNavigateHref({ data: value }, origin)).toBeNull();
    }
  });

  it.each([
    "/app/about",
    "/app/privacy",
    "/app/terms",
    "/app/session/new",
    "/app/two_factor/setup",
    "/app/oauth/error?reason=denied",
    "/app/join/abc123",
    "/app/offline.html",
    "/app/assets/index-abCD1234.js",
  ])("leaves %s to a page load: it mounts without the shell the app runs in", (href) => {
    expect(
      notificationNavigateHref({ data: { kind: NAVIGATE_NOTIFICATION, href } }, origin),
    ).toBeNull();
  });
});

describe("notification clicks for a page the app can't open in place", () => {
  it("asks the page only with a null href", () => {
    expect(asksAboutPageLoad({ data: { kind: NAVIGATE_NOTIFICATION, href: null } })).toBe(true);

    for (const value of [
      null,
      {},
      { kind: NAVIGATE_NOTIFICATION },
      { kind: NAVIGATE_NOTIFICATION, href: "/app/r/12" },
      { kind: NAVIGATE_NOTIFICATION, href: undefined },
      { kind: "another-message", href: null },
    ]) {
      expect(asksAboutPageLoad({ data: value })).toBe(false);
    }
  });

  it.each([
    [true, "routed"],
    ["routed", "routed"],
    ["in-call", "in-call"],
    ["unhandled", "unhandled"],
    [false, "unhandled"],
    [null, "unhandled"],
    [{ toString: 12 }, "unhandled"],
  ])("reads the answer %j as %s", (answer, outcome) => {
    expect(routeOutcome({ data: answer })).toBe(outcome);
  });
});

describe("call reports", () => {
  it("reads whether the page holds a call", () => {
    expect(callActiveMessage({ data: { kind: CALL_ACTIVE, active: true } })).toBe(true);
    expect(callActiveMessage({ data: { kind: CALL_ACTIVE, active: false } })).toBe(false);
  });

  it("ignores other messages and a report that doesn't say", () => {
    for (const value of [
      null,
      "smartfire:call-active",
      {},
      { kind: CALL_ACTIVE },
      { kind: CALL_ACTIVE, active: "true" },
      { kind: CALL_ACTIVE, active: 1 },
      { kind: PAGE_BUILD, active: true },
    ]) {
      expect(callActiveMessage({ data: value })).toBeNull();
    }
  });
});

describe("update notices", () => {
  it("recognizes the worker's notice of a newer build", () => {
    expect(
      announcesNewerBuild({
        data: { kind: UPDATE_AVAILABLE, version: "b", page: `${origin}/app/assets/index-b.js` },
      }),
    ).toBe(true);

    for (const value of [null, "smartfire:update-available", {}, { kind: PAGE_BUILD }]) {
      expect(announcesNewerBuild({ data: value })).toBe(false);
    }
  });
});

describe("push subscription changes", () => {
  it("carries the endpoint the browser replaced, when it knows one", () => {
    expect(
      pushSubscriptionChange({
        data: { type: PUSH_SUBSCRIPTION_CHANGED, oldEndpoint: "https://push.test/old" },
      }),
    ).toEqual({ replacedEndpoint: "https://push.test/old" });

    for (const oldEndpoint of [null, undefined, 12, { toString: 12 }]) {
      expect(
        pushSubscriptionChange({ data: { type: PUSH_SUBSCRIPTION_CHANGED, oldEndpoint } }),
      ).toEqual({ replacedEndpoint: null });
    }
  });

  it("ignores other messages", () => {
    for (const value of [null, "push-subscription-changed", {}, { type: "badge-pushed" }]) {
      expect(pushSubscriptionChange({ data: value })).toBeNull();
    }
  });
});
