import { describe, expect, it } from "vitest";
import { inPlaceTarget } from "./classic-links.ts";

function link(href: string, attributes: Record<string, string> = {}): HTMLAnchorElement {
  const anchor = document.createElement("a");

  anchor.href = href;

  for (const [name, value] of Object.entries(attributes)) {
    anchor.setAttribute(name, value);
  }

  return anchor;
}

const origin = window.location.origin;

describe("links to classic pages", () => {
  it("open ported pages in place", () => {
    expect(inPlaceTarget(link("/rooms/12/@34"), origin)).toBe("/app/r/12/m/34");
    expect(inPlaceTarget(link(`${origin}/rooms/12/threads/5?m=8#x`), origin)).toBe(
      "/app/r/12/t/5?m=8#x",
    );
    expect(inPlaceTarget(link("/users/me/profile"), origin)).toBe("/app/settings");
    expect(inPlaceTarget(link("/activity"), origin)).toBe("/app/activity");
    expect(inPlaceTarget(link("/rooms/12/events/34/attendance"), origin)).toBe(
      "/app/r/12/events/34/attendance",
    );
    expect(inPlaceTarget(link("/rooms/12/messages/34/fizzy_cards/new"), origin)).toBe(
      "/app/r/12/m/34/fizzy/new",
    );
    expect(inPlaceTarget(link("/rooms/12/threads/5/messages/34/fizzy_cards/new"), origin)).toBe(
      "/app/r/12/t/5/m/34/fizzy/new",
    );
    expect(inPlaceTarget(link("/rooms/closeds/12/edit"), origin)).toBe("/app/r/12/settings");
  });

  it("leave everything else to the browser", () => {
    for (const anchor of [
      link("https://example.com/rooms/12"),
      link("/rooms/12", { target: "_blank" }),
      link("/rooms/12", { download: "" }),
    ]) {
      expect(inPlaceTarget(anchor, origin), anchor.outerHTML).toBeNull();
    }
  });

  it("opens an old `?classic=1` link in place too, as the server no longer keeps anyone on classic", () => {
    expect(inPlaceTarget(link("/rooms/closeds/12/edit?classic=1"), origin)).toBe(
      "/app/r/12/settings",
    );
    expect(inPlaceTarget(link("/users/me/profile?classic=1#fizzy-connection-title"), origin)).toBe(
      "/app/settings#fizzy-connection-title",
    );
    expect(inPlaceTarget(link("/rooms/12?classic=1"), origin)).toBe("/app/r/12");
  });

  it("opens numeric profile aliases in place and sends the viewer to settings", () => {
    for (const path of ["/users/7", "/users/7/profile", "/users/7/profile/edit"]) {
      expect(inPlaceTarget(link(`${path}?source=mention#profile`), origin, 7)).toBe(
        "/app/settings?source=mention#profile",
      );
      expect(inPlaceTarget(link(path), origin, 8)).toBe("/app/people/7");
    }

    expect(inPlaceTarget(link("/users/me/profile/edit"), origin, 7)).toBe("/app/settings");
  });

  it("open the app's own screens in place, where a page load would end a call", () => {
    expect(inPlaceTarget(link("/app/r/12/m/34"), origin)).toBe("/app/r/12/m/34");
    expect(inPlaceTarget(link("/app/agents/7"), origin)).toBe("/app/agents/7");
    expect(inPlaceTarget(link(`${origin}/app/search?q=a%20b#top`), origin)).toBe(
      "/app/search?q=a%20b#top",
    );
    expect(inPlaceTarget(link("/app/"), origin)).toBe("/app/");
    expect(inPlaceTarget(link("/app/people/7"), origin, 7)).toBe("/app/people/7");
  });

  it("leave the app's signed-out pages and files to the browser", () => {
    for (const path of [
      "/app/session/new",
      "/app/session/transfers/abc",
      "/app/two_factor/setup",
      "/app/first_run",
      "/app/passwords/new",
      "/app/email_addresses/confirm/abc",
      "/app/join/abc",
      "/app/invite/abc",
      "/app/about",
      "/app/privacy",
      "/app/terms",
      "/app/oauth/error?error=denied",
      "/app/_kitchen-sink",
      "/app/assets/x.js",
      "/app/service-worker.js",
      "/app/offline.html",
      "/app/manifest.webmanifest",
    ]) {
      expect(inPlaceTarget(link(path), origin), path).toBeNull();
    }
  });

  it("leave an app link to its own window, a download or another origin to the browser", () => {
    for (const anchor of [
      link("https://example.com/app/r/12"),
      link("/app/r/12", { target: "_blank" }),
      link("/app/r/12", { download: "" }),
    ]) {
      expect(inPlaceTarget(anchor, origin), anchor.outerHTML).toBeNull();
    }
  });

  it("leave a jump within the page to the browser, which never reloads for one", () => {
    expect(inPlaceTarget(link("#fizzy-connection-title"), origin)).toBeNull();
  });
});
