import { describe, expect, it } from "vitest";
import {
  NAVIGATE_NOTIFICATION,
  notificationNavigateHref,
  PAGE_BUILD,
  pageBuildMessage,
  REQUEST_PAGE_BUILD,
  requestsPageBuild,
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
});
