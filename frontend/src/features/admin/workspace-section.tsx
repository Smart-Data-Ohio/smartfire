import { Link } from "@tanstack/react-router";
import { type FormEvent, useId, useState } from "react";
import type { Workspace } from "../../gen/Workspace.ts";
import { admin } from "../../sync/admin.ts";
import { Button } from "../../ui/button.tsx";
import { TextField } from "../../ui/text-field.tsx";
import { toast } from "../../ui/toast-store.ts";
import { Toggle } from "../../ui/toggle.tsx";
import { SettingsGroup, SettingsPage, useBusy } from "../settings/settings-parts.tsx";
import { adminFailure, useAdmin } from "./admin-parts.tsx";
import { AfkPolicyForm } from "./afk-policy-form.tsx";
import { DefaultSummaryAgentForm } from "./default-summary-agent-form.tsx";
import { StorageLimitsForm } from "./storage-limits-form.tsx";
import { WelcomeEditor } from "./welcome-editor.tsx";
import { agentGuidelinesError, descriptionError, vanitySlugError } from "./workspace-identity.ts";
import { WorkspaceProfile } from "./workspace-profile.tsx";

/** The name, saved on submit as the classic form saves it. */
function NameForm({ workspace }: { readonly workspace: Workspace }) {
  const { replace } = useAdmin();
  const [name, setName] = useState(workspace.name);
  const { busy, track } = useBusy();

  const submit = (event: FormEvent) => {
    event.preventDefault();
    void track(
      "name",
      admin.updateWorkspace({ name }).then(
        (next) => {
          replace(next);
          setName(next.name);
          toast({ title: "Workspace saved", tone: "success" });
        },
        (error: Error) => adminFailure("Couldn't save the workspace", error),
      ),
    );
  };

  return (
    <form className="settings-form settings-inline" onSubmit={submit}>
      <TextField
        label="Name"
        value={name}
        maxLength={100}
        autoComplete="off"
        placeholder="Name this account"
        onChange={(event) => setName(event.target.value)}
      />
      <Button type="submit" variant="primary" loading={busy("name")} disabled={busy("name")}>
        Save
      </Button>
    </form>
  );
}

function UploadLimitForm({ workspace }: { readonly workspace: Workspace }) {
  const { replace } = useAdmin();
  const [limit, setLimit] = useState(String(workspace.uploadLimitBytes / (1024 * 1024)));
  const { busy, track } = useBusy();

  const submit = (event: FormEvent) => {
    event.preventDefault();
    void track(
      "uploads",
      admin.updateWorkspace({ uploadLimitBytes: Number(limit) * 1024 * 1024 }).then(
        (next) => {
          replace(next);
          toast({ title: "Upload limit saved", tone: "success" });
        },
        (error: Error) => adminFailure("Couldn't save the upload limit", error),
      ),
    );
  };

  return (
    <form className="settings-form settings-inline" onSubmit={submit}>
      <TextField
        label="Maximum file size (MB)"
        type="number"
        min="1"
        max="8589934591"
        step="1"
        required
        hint="Per file. 1 MB = 1,048,576 bytes."
        value={limit}
        onChange={(event) => setLimit(event.target.value)}
      />
      <Button type="submit" variant="primary" loading={busy("uploads")} disabled={busy("uploads")}>
        Save upload limit
      </Button>
    </form>
  );
}

function DescriptionForm({ workspace }: { readonly workspace: Workspace }) {
  const { replace } = useAdmin();
  const [description, setDescription] = useState(workspace.description);
  const { busy, track } = useBusy();
  const id = useId();
  const error = descriptionError(description);

  const submit = (event: FormEvent) => {
    event.preventDefault();

    if (error !== undefined) return;

    void track(
      "description",
      admin.updateWorkspace({ description: description.trim() }).then(
        (next) => {
          replace(next);
          toast({ title: "Description saved", tone: "success" });
        },
        (error: Error) => adminFailure("Couldn't save the description", error),
      ),
    );
  };

  return (
    <form className="settings-form" onSubmit={submit}>
      <div className="field">
        <label className="field-label" htmlFor={id}>
          Description
        </label>
        <textarea
          id={id}
          className="input settings-textarea"
          rows={3}
          value={description}
          aria-invalid={error !== undefined || undefined}
          aria-describedby={`${id}-hint`}
          onChange={(event) => setDescription(event.target.value)}
        />
        <p
          id={`${id}-hint`}
          className={error === undefined ? "field-hint" : "field-error"}
          aria-live="polite"
        >
          {error ?? "Plain text, up to 300 characters. Shown to members and on the join page."}
        </p>
      </div>
      <Button
        type="submit"
        variant="primary"
        loading={busy("description")}
        disabled={busy("description") || error !== undefined}
      >
        Save description
      </Button>
    </form>
  );
}

function AgentGuidelinesForm({ workspace }: { readonly workspace: Workspace }) {
  const { replace } = useAdmin();
  const [guidelines, setGuidelines] = useState(workspace.agentGuidelines);
  const { busy, track } = useBusy();
  const id = useId();
  const error = agentGuidelinesError(guidelines);

  const submit = (event: FormEvent) => {
    event.preventDefault();

    if (error !== undefined) return;

    void track(
      "agent-guidelines",
      admin.updateWorkspace({ agentGuidelines: guidelines.trim() }).then(
        (next) => {
          replace(next);
          toast({ title: "Agent guidelines saved", tone: "success" });
        },
        (error: Error) => adminFailure("Couldn't save agent guidelines", error),
      ),
    );
  };

  return (
    <form className="settings-form" onSubmit={submit}>
      <div className="field">
        <label className="field-label" htmlFor={id}>
          Agent guidelines
        </label>
        <textarea
          id={id}
          className="input settings-textarea"
          rows={6}
          value={guidelines}
          aria-invalid={error !== undefined || undefined}
          aria-describedby={error === undefined ? undefined : `${id}-error`}
          onChange={(event) => setGuidelines(event.target.value)}
        />
        {error === undefined ? null : (
          <p id={`${id}-error`} className="field-error" aria-live="polite">
            {error}
          </p>
        )}
      </div>
      <Button
        type="submit"
        variant="primary"
        loading={busy("agent-guidelines")}
        disabled={busy("agent-guidelines") || error !== undefined}
      >
        Save guidelines
      </Button>
    </form>
  );
}

function VanityForm({ workspace }: { readonly workspace: Workspace }) {
  const { replace } = useAdmin();
  const [slug, setSlug] = useState(workspace.vanitySlug ?? "");
  const { busy, track } = useBusy();
  const error = vanitySlugError(slug);

  const inviteUrl =
    slug.trim() === "" || error !== undefined
      ? null
      : new URL(`/join/${slug.trim()}`, new URL(workspace.joinUrl, window.location.origin)).href;

  const saved = slug.trim() === workspace.vanitySlug;

  const submit = (event: FormEvent) => {
    event.preventDefault();

    if (error !== undefined) return;

    void track(
      "vanity",
      admin.updateWorkspace({ vanitySlug: slug.trim() }).then(
        (next) => {
          replace(next);
          toast({ title: "Vanity invite saved", tone: "success" });
        },
        (error: Error) => adminFailure("Couldn't save the vanity invite", error),
      ),
    );
  };

  const copy = () => {
    if (inviteUrl === null || !saved) return;
    void navigator.clipboard.writeText(inviteUrl).then(
      () => toast({ title: "Vanity invite copied", tone: "success" }),
      () => toast({ title: "Couldn't copy to the clipboard", tone: "danger" }),
    );
  };

  return (
    <form className="settings-form" onSubmit={submit}>
      <TextField
        label="Vanity slug"
        value={slug}
        error={error}
        hint="Optional. Clear it to remove the vanity invite. Resetting the join link keeps it working."
        onChange={(event) => setSlug(event.target.value)}
      />
      {inviteUrl === null ? null : (
        <TextField
          label="Vanity invite URL"
          value={inviteUrl}
          readOnly
          hint={saved ? "Ready to share." : "Save this slug before sharing."}
          onFocus={(event) => event.target.select()}
        />
      )}
      <div className="settings-actions">
        <Button
          type="submit"
          variant="primary"
          loading={busy("vanity")}
          disabled={busy("vanity") || error !== undefined}
        >
          Save vanity slug
        </Button>
        {inviteUrl === null ? null : (
          <Button variant="secondary" icon="copy" disabled={!saved} onClick={copy}>
            Copy vanity invite
          </Button>
        )}
      </div>
    </form>
  );
}

/** Personal agents: whether members may connect their own, and how many each may have. */
function MemberAgentsForm({ workspace }: { readonly workspace: Workspace }) {
  const { replace } = useAdmin();
  const [limit, setLimit] = useState(String(workspace.memberAgentLimit));
  const { busy, track } = useBusy();

  const toggle = (memberAgentsEnabled: boolean) => {
    void track(
      "agents-enabled",
      admin.updateWorkspace({ memberAgentsEnabled }).then(
        (next) => {
          replace(next);
          toast({
            title: next.memberAgentsEnabled ? "Personal agents on" : "Personal agents off",
            tone: "success",
          });
        },
        (error: Error) => adminFailure("Couldn't save personal agents", error),
      ),
    );
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();
    void track(
      "agents-limit",
      admin.updateWorkspace({ memberAgentLimit: Number(limit) }).then(
        (next) => {
          replace(next);
          setLimit(String(next.memberAgentLimit));
          toast({ title: "Agent limit saved", tone: "success" });
        },
        (error: Error) => adminFailure("Couldn't save the agent limit", error),
      ),
    );
  };

  return (
    <div className="settings-form">
      <Toggle
        checked={workspace.memberAgentsEnabled}
        disabled={busy("agents-enabled")}
        label="Members can connect their own agents"
        description="From Settings → Agents, for everyday chat in rooms they're in. Members' agents stop working while this is off, and work again when it's turned back on."
        onCheckedChange={toggle}
      />
      <Toggle
        label="Only trusted people can wake personal agents by default"
        disabled={busy("agent-trust")}
        checked={workspace.agentPingTrustDefault === "trusted"}
        onCheckedChange={(trusted) =>
          void track(
            "agent-trust",
            admin
              .updateWorkspace({ agentPingTrustDefault: trusted ? "trusted" : "everyone" })
              .then(replace, (error: Error) => adminFailure("Couldn't save agent trust", error)),
          )
        }
      />
      <form className="settings-form settings-inline" onSubmit={submit}>
        <TextField
          label="Agents per member"
          type="number"
          min="0"
          max="100"
          step="1"
          required
          hint="Administrators have no limit."
          value={limit}
          onChange={(event) => setLimit(event.target.value)}
        />
        <Button
          type="submit"
          variant="primary"
          loading={busy("agents-limit")}
          disabled={busy("agents-limit")}
        >
          Save limit
        </Button>
      </form>
    </div>
  );
}

/** The join link, to copy or share; administrators can swap it for a new one. */
function JoinLink() {
  const { workspace, replace } = useAdmin();
  const { busy, track } = useBusy();

  const copy = () => {
    void navigator.clipboard.writeText(workspace.joinUrl).then(
      () => toast({ title: "Join link copied", tone: "success" }),
      () => toast({ title: "Couldn't copy to the clipboard", tone: "danger" }),
    );
  };

  const reset = () => {
    void track(
      "join",
      admin.resetJoinCode().then(
        (next) => {
          replace(next);
          toast({ title: "New join link ready", tone: "success" });
        },
        (error: Error) => adminFailure("Couldn't make a new join link", error),
      ),
    );
  };

  return (
    <div className="settings-form">
      <TextField
        label="Share to invite more people"
        value={workspace.joinUrl}
        readOnly
        onFocus={(event) => event.target.select()}
      />
      <div className="settings-actions">
        <Button variant="secondary" icon="copy" onClick={copy}>
          Copy join link
        </Button>
        {workspace.canAdminister ? (
          <Button
            variant="ghost"
            icon="rotate-ccw"
            loading={busy("join")}
            disabled={busy("join")}
            onClick={reset}
          >
            New join link
          </Button>
        ) : null}
      </div>
    </div>
  );
}

/**
 * Workspace: the classic account page's top half. Everyone sees the profile (icon and banner),
 * the name and the join link; administrators also rename the workspace, change its icon and
 * banner, write the welcome card and server guide, decide who may create rooms and swap the
 * join link for a new one.
 */
export function WorkspaceSection() {
  const { workspace, replace } = useAdmin();
  const { busy, track } = useBusy();

  const restrict = (restrictRoomCreationToAdministrators: boolean) => {
    void track(
      "restrict",
      admin
        .updateWorkspace({ restrictRoomCreationToAdministrators })
        .then(replace, (error: Error) => adminFailure("Couldn't save the workspace", error)),
    );
  };

  return (
    <SettingsPage
      title={workspace.canAdminister ? "Workspace" : workspace.name}
      description={`Smartfire™ version ${workspace.version}`}
    >
      <SettingsGroup
        title="Workspace profile"
        description="The icon and banner in the app, and the invite splash behind join and About pages."
      >
        <WorkspaceProfile />
        <section aria-label={`About ${workspace.name}`} className="workspace-about">
          <h3 className="text-title">About</h3>
          <p>{workspace.description === "" ? "No description yet." : workspace.description}</p>
        </section>
      </SettingsGroup>
      {workspace.canAdminister ? (
        <SettingsGroup title="Description">
          <DescriptionForm key={workspace.description} workspace={workspace} />
        </SettingsGroup>
      ) : null}
      {workspace.canAdminister ? <WelcomeEditor /> : null}
      {workspace.canAdminister ? (
        <SettingsGroup title="Name">
          <NameForm key={workspace.name} workspace={workspace} />
        </SettingsGroup>
      ) : null}
      {workspace.canAdminister ? (
        <SettingsGroup title="Rooms">
          <Toggle
            checked={workspace.restrictRoomCreationToAdministrators}
            disabled={busy("restrict")}
            label="Must be admin to create new rooms"
            onCheckedChange={restrict}
          />
        </SettingsGroup>
      ) : null}
      {workspace.canAdminister ? (
        <SettingsGroup title="Personal agents">
          <MemberAgentsForm key={workspace.memberAgentLimit} workspace={workspace} />
        </SettingsGroup>
      ) : null}
      {workspace.canAdminister ? (
        <SettingsGroup title="Agent guidelines">
          <AgentGuidelinesForm key={workspace.agentGuidelines} workspace={workspace} />
        </SettingsGroup>
      ) : null}
      {workspace.canAdminister ? (
        <SettingsGroup title="Summaries">
          <DefaultSummaryAgentForm workspace={workspace} />
        </SettingsGroup>
      ) : null}
      {workspace.canAdminister ? (
        <SettingsGroup title="Agent storage">
          <StorageLimitsForm
            key={`${workspace.storageMaxFileBytes}:${workspace.storageQuotaBytes}`}
            workspace={workspace}
          />
        </SettingsGroup>
      ) : null}
      {workspace.canAdminister ? (
        <SettingsGroup title="Voice and huddles">
          <AfkPolicyForm
            key={`${workspace.afkPolicy.roomId}:${workspace.afkPolicy.timeoutMinutes}`}
            workspace={workspace}
          />
        </SettingsGroup>
      ) : null}
      <SettingsGroup title="Invite">
        <JoinLink />
        {workspace.canAdminister ? (
          <VanityForm key={workspace.vanitySlug} workspace={workspace} />
        ) : null}
        {workspace.canAdminister ? (
          <p className="settings-hint text-faint">
            For a link that expires or stops after a set number of people,{" "}
            <Link to="/admin/invites" className="settings-link">
              create a private invite
            </Link>
            .
          </p>
        ) : null}
      </SettingsGroup>
      <SettingsGroup
        title="Uploads"
        description={`Up to ${workspace.uploadLimitBytes / (1024 * 1024)} MB per file.`}
      >
        {workspace.canAdminister ? (
          <UploadLimitForm key={workspace.uploadLimitBytes} workspace={workspace} />
        ) : null}
      </SettingsGroup>
    </SettingsPage>
  );
}
