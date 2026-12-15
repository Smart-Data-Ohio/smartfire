import { Effect } from "effect";
import type { TemplateImport } from "../gen/TemplateImport.ts";
import type { TemplatePreview } from "../gen/TemplatePreview.ts";
import type { WorkspaceTemplate } from "../gen/WorkspaceTemplate.ts";
import { call, wire } from "./call.ts";

export const previewTemplate = Effect.fn("api.previewTemplate")(function* (contents: string) {
  return yield* call(
    { method: "POST", path: "/admin/templates/preview", body: { contents } },
    wire<TemplatePreview>(),
  );
});

export const importTemplate = Effect.fn("api.importTemplate")(function* (body: TemplateImport) {
  return yield* call(
    { method: "POST", path: "/admin/templates/import", body },
    wire<TemplatePreview>(),
  );
});

export const exportTemplate = Effect.fn("api.exportTemplate")(function* () {
  return yield* call({ method: "GET", path: "/admin/templates/export" }, wire<WorkspaceTemplate>());
});
