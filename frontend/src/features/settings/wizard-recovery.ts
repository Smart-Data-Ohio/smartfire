import { confirmationGate } from "../../sync/runtime.ts";
import { keepDraft, peekDraft, takeDraft } from "../admin/admin-parts.tsx";

/** Only the server-confirmed Google handoff for the current viewer can restore this form. */
export function saveWizardDraft(key: string, draft: string): void {
  const token = confirmationGate.draftToken("leaving");

  if (token !== null) keepDraft(key, new URLSearchParams({ token, draft }).toString());
  else takeDraft(key);
}

export function readWizardDraft(key: string): string | null {
  const saved = new URLSearchParams(peekDraft(key) ?? "");
  const token = confirmationGate.draftToken("returned");

  if (token !== null && saved.get("token") === token) return saved.get("draft");

  takeDraft(key);

  return null;
}
