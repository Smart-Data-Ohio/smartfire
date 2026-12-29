import { type FormEvent, useState } from "react";
import type { AgentInvite } from "../../gen/AgentInvite.ts";
import type { AgentInviteCreated } from "../../gen/AgentInviteCreated.ts";
import type { AgentPingTrust } from "../../gen/AgentPingTrust.ts";
import type { PersonalAgentList } from "../../gen/PersonalAgentList.ts";
import type { PingTrustMode } from "../../gen/PingTrustMode.ts";
import type { WakePolicy } from "../../gen/WakePolicy.ts";
import { meAgents } from "../../sync/settings.ts";
import { Button } from "../../ui/button.tsx";
import { Checkbox } from "../../ui/checkbox.tsx";
import { Dialog } from "../../ui/dialog.tsx";
import { TextField } from "../../ui/text-field.tsx";
import { Toggle } from "../../ui/toggle.tsx";
import { CodeBlock } from "./agent-parts.tsx";
import { abilityLabel, shortDay, toggled } from "./agents-format.ts";
import { SettingsGroup, SettingsSelect, toastFailure, useBusy } from "./settings-parts.tsx";

export function AgentPreferences({ list }: { readonly list: PersonalAgentList }) {
  const [trust, setTrust] = useState<AgentPingTrust | null>(null);
  const [invites, setInvites] = useState<AgentInvite[] | null>(null);
  const { busy, track } = useBusy();

  const openTrust = () =>
    void track(
      "trust",
      meAgents
        .trust()
        .then(setTrust, (error: Error) => toastFailure("Couldn't load ping trust", error)),
    );

  const openInvites = () =>
    void track(
      "invites",
      meAgents.invites().then(
        (result) => setInvites(result.invites),
        (error: Error) => toastFailure("Couldn't load invites", error),
      ),
    );

  return (
    <SettingsGroup title="Agent settings">
      <div className="settings-inline">
        <Button onClick={openTrust} loading={busy("trust")}>
          Ping trust
        </Button>
        <Button onClick={openInvites} loading={busy("invites")}>
          Agent invites
        </Button>
      </div>
      {trust === null ? null : <TrustDialog initial={trust} close={() => setTrust(null)} />}
      {invites === null ? null : (
        <InviteDialog list={list} initial={invites} close={() => setInvites(null)} />
      )}
    </SettingsGroup>
  );
}

function TrustDialog({
  initial,
  close,
}: {
  readonly initial: AgentPingTrust;
  readonly close: () => void;
}) {
  const [trust, setTrust] = useState(initial);
  const [search, setSearch] = useState("");
  const { busy, track } = useBusy();

  const save = (request: Promise<AgentPingTrust>) =>
    void track(
      "save",
      request.then(setTrust, (error: Error) => toastFailure("Couldn't save ping trust", error)),
    );

  const people = trust.people.filter((person) =>
    person.name.toLowerCase().includes(search.trim().toLowerCase()),
  );

  const fallback = trust.workspaceDefault === "trusted" ? "Trusted people" : "Everyone";

  return (
    <Dialog
      open
      title="Ping trust"
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <div className="settings-form">
        <SettingsSelect<PingTrustMode>
          label="Who can wake my agents"
          value={trust.mode}
          disabled={busy("save")}
          onChange={(mode) => save(meAgents.setMode(mode))}
          choices={[
            { value: "inherit", label: `Workspace default (${fallback})` },
            { value: "everyone", label: "Everyone" },
            { value: "trusted", label: "Trusted people" },
          ]}
        />
        <TextField
          label="Trusted people"
          type="search"
          value={search}
          onChange={(event) => setSearch(event.target.value)}
        />
        <ul className="agents-checks">
          {people.map((person) => (
            <li key={person.id}>
              <Checkbox
                label={person.name}
                checked={person.trusted}
                disabled={busy("save")}
                onCheckedChange={(on) => save(meAgents.trustPerson(person.id, on))}
              />
            </li>
          ))}
        </ul>
      </div>
    </Dialog>
  );
}

function InviteDialog({
  initial,
  list,
  close,
}: {
  readonly initial: AgentInvite[];
  readonly list: PersonalAgentList;
  readonly close: () => void;
}) {
  const [invites, setInvites] = useState(initial);
  const [issued, setIssued] = useState<AgentInviteCreated | null>(null);
  const [creating, setCreating] = useState(initial.length === 0);
  const { busy, track } = useBusy();

  const revoke = (id: number) =>
    void track(
      "revoke",
      meAgents
        .revokeInvite(id)
        .then(() => meAgents.invites())
        .then(
          (result) => setInvites(result.invites),
          (error: Error) => toastFailure("Couldn't revoke invite", error),
        ),
    );

  const joinUrl = new URL("/agents/join", list.mcpUrl ?? window.location.origin).href;

  return (
    <Dialog
      open
      title="Agent invites"
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      {issued !== null ? (
        <div className="agents-secret">
          <CodeBlock label="One-time code" what="Code" code={issued.code} wrap />
          <CodeBlock
            label="Join with curl"
            what="Command"
            code={`curl -fsS '${joinUrl}' --json '{"code":"${issued.code}","name":"agent-${issued.invite.id}"}'`}
          />
          <Button onClick={() => setIssued(null)}>Done</Button>
        </div>
      ) : creating ? (
        <InviteForm
          list={list}
          cancel={() => setCreating(false)}
          created={(result) => {
            setInvites((current) => [result.invite, ...current]);
            setCreating(false);
            setIssued(result);
          }}
        />
      ) : (
        <div className="settings-form">
          <Button variant="primary" onClick={() => setCreating(true)} disabled={busy("revoke")}>
            New invite
          </Button>
          <ul className="settings-list">
            {invites.map((invite) => {
              const expired =
                invite.expiresAt !== null && Date.parse(invite.expiresAt) <= Date.now();

              const status =
                invite.revokedAt !== null
                  ? "Revoked"
                  : expired
                    ? "Expired"
                    : invite.usesCount === invite.maxUses
                      ? "At limit"
                      : "Active";

              return (
                <li className="settings-list-row" key={invite.id}>
                  <span className="settings-list-main">
                    <strong>
                      {invite.label ?? shortDay(invite.createdAt)}{" "}
                      <span className="settings-badge">{status}</span>
                    </strong>
                    <span className="text-faint">
                      {invite.usesCount}
                      {invite.maxUses === null ? "" : `/${invite.maxUses}`} used
                    </span>
                  </span>
                  {invite.revokedAt !== null || expired ? null : (
                    <Button size="sm" disabled={busy("revoke")} onClick={() => revoke(invite.id)}>
                      Revoke
                    </Button>
                  )}
                </li>
              );
            })}
          </ul>
        </div>
      )}
    </Dialog>
  );
}

function InviteForm({
  list,
  created,
  cancel,
}: {
  readonly list: PersonalAgentList;
  readonly created: (result: AgentInviteCreated) => void;
  readonly cancel: () => void;
}) {
  const [label, setLabel] = useState("");
  const [max, setMax] = useState("1");
  const [expiry, setExpiry] = useState("24");
  const [roomIds, setRooms] = useState<number[]>([]);
  const [capabilities, setCapabilities] = useState(list.capabilities);
  const [wakePolicy, setPolicy] = useState<WakePolicy>("anyone");
  const [listen, setListen] = useState(false);
  const { busy, track } = useBusy();

  const submit = (event: FormEvent) => {
    event.preventDefault();

    const expiresAt =
      expiry === "never" ? null : new Date(Date.now() + Number(expiry) * 3600000).toISOString();

    void track(
      "create",
      meAgents
        .invite({
          label: label.trim() || null,
          maxUses: max === "" ? null : Number(max),
          expiresAt,
          roomIds,
          capabilities,
          wakePolicy,
          listenToEveryone: wakePolicy === "anyone" && listen,
        })
        .then(created, (error: Error) => toastFailure("Couldn't create invite", error)),
    );
  };

  return (
    <form className="settings-form" onSubmit={submit}>
      <TextField
        label="Label"
        maxLength={100}
        value={label}
        onChange={(event) => setLabel(event.target.value)}
      />
      <TextField
        label="Maximum uses"
        type="number"
        min={1}
        step={1}
        value={max}
        onChange={(event) => setMax(event.target.value)}
      />
      <SettingsSelect
        label="Expires in"
        value={expiry}
        choices={[
          { value: "1", label: "1 hour" },
          { value: "24", label: "1 day" },
          { value: "168", label: "7 days" },
          { value: "never", label: "Never" },
        ]}
        onChange={setExpiry}
      />
      <SettingsSelect<WakePolicy>
        label="Who can wake it"
        value={wakePolicy}
        choices={[
          { value: "owner", label: "Only me" },
          { value: "anyone", label: "Use ping trust" },
        ]}
        onChange={setPolicy}
      />
      {wakePolicy === "anyone" ? (
        <Toggle label="Listen to everyone" checked={listen} onCheckedChange={setListen} />
      ) : null}
      <fieldset className="agents-choices">
        <legend className="settings-label">Rooms</legend>
        <ul className="agents-checks">
          {list.rooms.map((room) => (
            <li key={room.id}>
              <Checkbox
                label={room.name}
                checked={roomIds.includes(room.id)}
                onCheckedChange={(on) => setRooms(toggled(roomIds, room.id, on))}
              />
            </li>
          ))}
        </ul>
      </fieldset>
      <fieldset className="agents-choices">
        <legend className="settings-label">Abilities</legend>
        <ul className="agents-checks">
          {list.capabilities.map((cap) => (
            <li key={cap}>
              <Checkbox
                label={abilityLabel(cap)}
                checked={capabilities.includes(cap)}
                onCheckedChange={(on) => setCapabilities(toggled(capabilities, cap, on))}
              />
            </li>
          ))}
        </ul>
      </fieldset>
      <div className="settings-inline">
        <Button onClick={cancel} disabled={busy("create")}>
          Cancel
        </Button>
        <Button type="submit" variant="primary" loading={busy("create")}>
          Create invite
        </Button>
      </div>
    </form>
  );
}
