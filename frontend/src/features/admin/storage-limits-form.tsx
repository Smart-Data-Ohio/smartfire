import { type FormEvent, useState } from "react";
import type { Workspace } from "../../gen/Workspace.ts";
import { admin } from "../../sync/admin.ts";
import { Button } from "../../ui/button.tsx";
import { TextField } from "../../ui/text-field.tsx";
import { toast } from "../../ui/toast-store.ts";
import { useBusy } from "../settings/settings-parts.tsx";
import { adminFailure, useAdmin } from "./admin-parts.tsx";

const MIB = 1024 * 1024;

const toMebibytes = (bytes: number) => String(bytes / MIB);

const toBytes = (mebibytes: string) => Math.round(Number(mebibytes) * MIB);

/** The largest file an agent can store, and how much each agent's folder holds. */
export function StorageLimitsForm({ workspace }: { readonly workspace: Workspace }) {
  const { replace } = useAdmin();
  const [maxFile, setMaxFile] = useState(toMebibytes(workspace.storageMaxFileBytes));
  const [quota, setQuota] = useState(toMebibytes(workspace.storageQuotaBytes));
  const { busy, track } = useBusy();

  const submit = (event: FormEvent) => {
    event.preventDefault();
    void track(
      "storage",
      admin
        .updateWorkspace({
          storageMaxFileBytes: toBytes(maxFile),
          storageQuotaBytes: toBytes(quota),
        })
        .then(
          (next) => {
            replace(next);
            toast({ title: "Storage limits saved", tone: "success" });
          },
          (error: Error) => adminFailure("Couldn't save the storage limits", error),
        ),
    );
  };

  return (
    <form className="settings-form" onSubmit={submit}>
      <TextField
        label="Maximum file size (MiB)"
        type="number"
        inputMode="decimal"
        min={1 / 1024}
        max={50}
        step="any"
        required
        value={maxFile}
        onChange={(event) => setMaxFile(event.target.value)}
      />
      <TextField
        label="Storage per agent (MiB)"
        type="number"
        inputMode="decimal"
        min={0}
        max={10_240}
        step="any"
        required
        value={quota}
        onChange={(event) => setQuota(event.target.value)}
      />
      <Button type="submit" variant="primary" loading={busy("storage")} disabled={busy("storage")}>
        Save storage limits
      </Button>
    </form>
  );
}
