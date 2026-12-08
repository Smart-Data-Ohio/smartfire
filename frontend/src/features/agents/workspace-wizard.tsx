import { Link } from "@tanstack/react-router";
import { type FormEvent, useEffect, useRef, useState } from "react";
import type { WorkspaceAgentCreated } from "../../gen/WorkspaceAgentCreated.ts";
import type { WorkspaceAgentSetup } from "../../gen/WorkspaceAgentSetup.ts";
import type { WorkspaceGrantScope } from "../../gen/WorkspaceGrantScope.ts";
import { bots } from "../../sync/admin.ts";
import { Button } from "../../ui/button.tsx";
import { TextField } from "../../ui/text-field.tsx";
import { takeDraft } from "../admin/admin-parts.tsx";
import { leftToConfirm, stoppedAtConfirmation } from "../auth/confirmation.ts";
import { avatarFields, keptUpload } from "../bot-avatar/avatar-choice.ts";
import { CodeBlock, ExpiryField, IdentityFields, SecretBlock } from "../settings/agent-parts.tsx";
import { StepList } from "../settings/agent-wizard.tsx";
import {
  clientChoices,
  emptyDraft,
  expiresAtOf,
  parseDraft,
  RESTORED_ROOMS_NOTICE,
  recoveredImageProblem,
  restoreRooms,
  STEP_LABELS,
  STEPS,
  type Step,
  serializeDraft,
  toggled,
  type WizardDraft,
} from "../settings/agents-format.ts";
import { FieldError, fieldsOf, SettingsRadios } from "../settings/settings-parts.tsx";
import { readWizardDraft, saveWizardDraft } from "../settings/wizard-recovery.ts";
import { capabilityLabel } from "./agent-format.ts";

const CLIENTS = [
  ...clientChoices(false),
  { value: "webhook", label: "Webhook bot", provider: null },
] as const;

const IDENTITY_FIELDS = ["name", "description", "webhookUrl", "avatar", "botAvatar", "iconName"];

const ACCESS_FIELDS = ["roomIds", "capabilities", "expiresAt"];

const STORAGE = "smartfire.draft.workspace-agent";

function roomCapabilities(capabilities: WizardDraft["capabilities"]) {
  return capabilities.filter((capability) => capability !== "fizzy");
}

function readDraft(rooms: WorkspaceAgentSetup["rooms"]) {
  const saved = new URLSearchParams(readWizardDraft(STORAGE) ?? "");
  const parsed = parseDraft(saved.get("wizard") ?? "");

  const wizard = parsed
    ? restoreRooms(parsed, rooms)
    : emptyDraft(["read_messages", "post_messages", "react"]);

  const scope: WorkspaceGrantScope = saved.get("scope") === "rooms" ? "rooms" : "workspace";
  const changedRooms = parsed !== null && wizard !== parsed && scope === "rooms";

  return {
    wizard:
      scope === "rooms"
        ? { ...wizard, capabilities: roomCapabilities(wizard.capabilities) }
        : wizard,
    changedRooms,
    hadWebhookUrl: saved.has("hadWebhookUrl"),
    webhook: saved.has("webhook"),
    description: saved.get("description") ?? "",
    scope,
    legacy: saved.has("legacy"),
    step:
      parsed === null
        ? ("client" as const)
        : saved.has("reenterIdentity")
          ? ("identity" as const)
          : changedRooms
            ? ("access" as const)
            : ("connect" as const),
  };
}

export function WorkspaceWizard({ setup: initialSetup }: { readonly setup: WorkspaceAgentSetup }) {
  const [setup, setSetup] = useState(initialSetup);
  const [initial] = useState(() => readDraft(setup.rooms));
  useEffect(() => {
    takeDraft(STORAGE);
  }, []);
  const [step, setStep] = useState<Step>(initial.step);
  const [draft, setDraft] = useState(initial.wizard);
  const [scope, setScope] = useState<WorkspaceGrantScope>(initial.scope);
  const [webhook, setWebhook] = useState(initial.webhook);
  const [legacy, setLegacy] = useState(initial.legacy);
  const [description, setDescription] = useState(initial.description);
  const [url, setUrl] = useState("");
  const [omitWebhook, setOmitWebhook] = useState(false);
  const [changedRooms, setChangedRooms] = useState(initial.changedRooms);

  const [problem, setProblem] = useState<string>();
  const [fields, setFields] = useState<ReturnType<typeof fieldsOf>>({});
  const fieldError = (field: string) => fields[field]?.join(" and ");

  const [created, setCreated] = useState<WorkspaceAgentCreated | null>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const view = created ? "created" : step;
  const previousView = useRef(view);
  useEffect(() => {
    if (previousView.current !== view) heading.current?.focus();
    previousView.current = view;
  }, [view]);
  const [saving, setSaving] = useState(false);
  const [upload] = useState(keptUpload);
  const edit = (patch: Partial<WizardDraft>) => setDraft((current) => ({ ...current, ...patch }));
  const client = webhook ? "webhook" : draft.client;
  const choice = CLIENTS.find((c) => c.value === client);
  const roomIds = scope === "rooms" ? [...draft.roomIds] : [];

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setProblem(undefined);
    setFields({});

    if (saving) return;

    if (step === "client" && !choice) {
      setProblem("Choose a client.");

      return;
    }

    if (
      (step === "access" || step === "connect") &&
      scope === "rooms" &&
      !draft.capabilities.length
    ) {
      setStep("access");
      setProblem("Select at least one capability for the selected rooms.");

      return;
    }

    if (
      (step === "identity" || step === "connect") &&
      initial.hadWebhookUrl &&
      !url.trim() &&
      !omitWebhook
    ) {
      setStep("identity");
      setProblem("Re-enter the webhook URL or choose to continue without it.");

      return;
    }

    if (
      (step === "access" || step === "connect") &&
      scope === "rooms" &&
      roomIds.length === 0 &&
      draft.capabilities.some((c) => c !== "dm_anyone")
    ) {
      setStep("access");
      setProblem("Select at least one room.");

      return;
    }

    if (step === "identity") {
      const invalid = draft.name.trim()
        ? recoveredImageProblem(initial.wizard, draft)
        : "Give the agent a name.";

      if (invalid) {
        setProblem(invalid);

        return;
      }
    }

    if (step !== "connect") {
      setStep(STEPS[STEPS.indexOf(step) + 1] ?? "connect");

      return;
    }

    setSaving(true);

    try {
      const picture = await avatarFields(draft.avatar, null, upload);

      const answer = await bots.createWorkspace({
        name: draft.name.trim(),
        ...picture,
        iconName: null,
        webhookUrl: url.trim() || null,
        description: description.trim() || null,
        provider: choice?.provider ?? null,
        runtime: client,
        roomIds,
        capabilities: [...draft.capabilities],
        grantScope: scope,
        issueToken: !webhook,
        expiresAt: webhook ? null : expiresAtOf(draft.expiry),
        tokenName: null,
        includeBotKey: webhook || legacy,
      });

      upload.settle(null);
      setCreated(answer);
    } catch (reason) {
      const error = reason instanceof Error ? reason : new Error(String(reason));
      upload.settle(error);

      const named = fieldsOf(error);

      const refused = IDENTITY_FIELDS.some((key) => named[key])
        ? "identity"
        : ACCESS_FIELDS.some((key) => named[key])
          ? "access"
          : null;

      if (refused) {
        setFields(named);
        setStep(refused);

        if (named.roomIds) {
          try {
            const fresh = await bots.workspaceSetup();
            setSetup(fresh);
            setDraft((current) => restoreRooms(current, fresh.rooms));
            setChangedRooms(restoreRooms(draft, fresh.rooms) !== draft);
          } catch (refreshError) {
            setProblem(
              refreshError instanceof Error
                ? refreshError.message
                : "Could not refresh available rooms.",
            );
          }
        }

        return;
      }

      if (leftToConfirm(error)) {
        const saved = new URLSearchParams({ wizard: serializeDraft(draft), scope, description });

        if (webhook) saved.set("webhook", "1");

        if (legacy) saved.set("legacy", "1");

        // Uploads and webhook URLs can carry credentials. Ask for them again after confirmation.
        if (url.trim() || draft.avatar.kind === "upload") saved.set("reenterIdentity", "1");

        if (url.trim()) saved.set("hadWebhookUrl", "1");
        saveWizardDraft(STORAGE, saved.toString());
      }

      if (!stoppedAtConfirmation(error)) setProblem(error.message);
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="agents-wizard" aria-labelledby="workspace-wizard-title">
      <StepList steps={STEPS} current={step} />
      <h2 id="workspace-wizard-title" ref={heading} tabIndex={-1} className="text-title">
        {created ? `Connect ${created.name}` : STEP_LABELS[step]}
      </h2>
      {created ? (
        <>
          {created.botKey && !created.secret && (
            <p className="agents-secret-warning" role="note">
              Copy the bot key now. It won't be shown again.
            </p>
          )}
          {created.secret && (
            <SecretBlock
              secret={created.secret}
              client={draft.client}
              mcpUrl={created.mcpUrl}
              agentName={created.name}
            />
          )}
          {created.botKey && (
            <details open={webhook}>
              <summary>Legacy bot key</summary>
              <CodeBlock label="Bot key" code={created.botKey.key} what="Key" />
              <CodeBlock
                label="Example command"
                code={created.botKey.exampleCommand}
                what="Command"
              />
            </details>
          )}
          <Link
            to="/agents/$agentId"
            params={{ agentId: created.agentId }}
            className="button"
            data-variant="primary"
          >
            Done
          </Link>
        </>
      ) : (
        <form className="settings-form" noValidate onSubmit={(event) => void submit(event)}>
          {step === "client" && (
            <SettingsRadios
              label="Where will you use it?"
              choices={CLIENTS}
              value={client ?? ""}
              onChange={(value) => {
                const selected = CLIENTS.find((c) => c.value === value);

                if (!selected) return;
                setWebhook(selected.value === "webhook");
                edit({ client: selected.value === "webhook" ? "other" : selected.value });
              }}
            />
          )}
          {step === "identity" && (
            <>
              {initial.step === "identity" && (
                <p className="settings-hint">
                  Confirmation restored your draft.
                  {initial.hadWebhookUrl &&
                    " Re-enter your webhook URL or choose to continue without it."}
                  {initial.wizard.avatar.kind === "upload" &&
                    " Select your uploaded picture again or choose a bot avatar."}
                </p>
              )}
              <IdentityFields
                name={draft.name}
                avatar={draft.avatar}
                error={fieldError("name")}
                onName={(name) => edit({ name })}
                onAvatar={(avatar) => edit({ avatar })}
              />
              <FieldError
                message={fieldError("avatar") ?? fieldError("botAvatar") ?? fieldError("iconName")}
              />
              <TextField
                error={fieldError("description")}
                label="Description"
                value={description}
                maxLength={500}
                onChange={(event) => setDescription(event.target.value)}
              />
              <TextField
                label="Webhook URL"
                error={fieldError("webhookUrl")}
                type="url"
                value={url}
                onChange={(event) => {
                  setUrl(event.target.value);
                  setOmitWebhook(false);
                }}
              />
              {initial.hadWebhookUrl && !url.trim() && (
                <label>
                  <input
                    type="checkbox"
                    checked={omitWebhook}
                    onChange={(event) => setOmitWebhook(event.target.checked)}
                  />{" "}
                  Continue without a webhook URL
                </label>
              )}
            </>
          )}
          {step === "access" && (
            <>
              {changedRooms && <p className="settings-callout">{RESTORED_ROOMS_NOTICE}</p>}
              <SettingsRadios
                label="Room scope"
                value={scope}
                choices={[
                  { value: "workspace", label: "All open rooms (workspace-wide)" },
                  { value: "rooms", label: "Selected rooms" },
                ]}
                onChange={(next) => {
                  setScope(next);

                  if (next === "rooms")
                    edit({ capabilities: roomCapabilities(draft.capabilities) });
                }}
              />
              {scope === "rooms" && (
                <fieldset>
                  <legend>Rooms</legend>
                  {setup.rooms.length === 0 && <p>No rooms are available to select.</p>}
                  {setup.rooms.map((room) => (
                    <label className="settings-radio" key={room.id}>
                      <input
                        type="checkbox"
                        checked={draft.roomIds.includes(room.id)}
                        onChange={(e) =>
                          edit({ roomIds: toggled(draft.roomIds, room.id, e.target.checked) })
                        }
                      />
                      {room.name}
                      {room.private ? " (private)" : ""}
                    </label>
                  ))}
                </fieldset>
              )}
              <FieldError message={fieldError("roomIds")} />
              <fieldset>
                <legend>Capabilities</legend>
                {setup.capabilities
                  .filter((cap) => scope !== "rooms" || cap !== "fizzy")
                  .map((cap) => (
                    <label className="settings-radio" key={cap}>
                      <input
                        type="checkbox"
                        checked={draft.capabilities.includes(cap)}
                        onChange={(e) =>
                          edit({ capabilities: toggled(draft.capabilities, cap, e.target.checked) })
                        }
                      />
                      {capabilityLabel(cap)}
                    </label>
                  ))}
              </fieldset>
              <FieldError message={fieldError("capabilities")} />
              <p className="settings-hint">
                Direct messaging applies workspace-wide. Fizzy requires workspace-wide access.
                {scope === "workspace" &&
                  " With all capabilities unchecked, legacy access lets the agent read, post, and react in every open room and any other room it joins."}
              </p>
              {!webhook && (
                <>
                  <ExpiryField value={draft.expiry} onChange={(expiry) => edit({ expiry })} />
                  <FieldError message={fieldError("expiresAt")} />
                  <label>
                    <input
                      type="checkbox"
                      checked={legacy}
                      onChange={(event) => setLegacy(event.target.checked)}
                    />{" "}
                    Also generate legacy bot key
                  </label>
                </>
              )}
            </>
          )}
          {step === "connect" && (
            <p>
              Create {draft.name} and show its{" "}
              {webhook ? "bot key" : legacy ? "token and bot key" : "token"}.
            </p>
          )}
          <FieldError message={problem} />
          <div className="settings-actions">
            {step !== "client" && (
              <Button
                variant="secondary"
                disabled={saving}
                onClick={() => {
                  setProblem(undefined);
                  setStep(STEPS[STEPS.indexOf(step) - 1] ?? "client");
                }}
              >
                Back
              </Button>
            )}
            <Button type="submit" variant="primary" disabled={saving} loading={saving}>
              {step === "connect" ? "Create agent" : "Next"}
            </Button>
          </div>
        </form>
      )}
    </section>
  );
}
