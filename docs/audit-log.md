# Audit log

Security-relevant actions across the workspace are recorded in an
append-only audit log (`crates/db/src/models/audit_log.rs`), which
administrators browse and export at `/account/audit_log`. Rows are kept for
one year, then pruned by the daily retention prune job.

## What is recorded

Each row stores the action name, the actor (with a name/email snapshot),
the target (with a label snapshot), a before/after `changes` payload, the
request IP and user agent, and the time. Actor and target labels are
snapshots: later renames, deactivations, and deletions never rewrite
history. There are no foreign keys from the log to users or targets.

| Area | Actions |
| --- | --- |
| Sign-in | `session.sign_in.success`, `session.sign_in.failure` (password, Google, transfer, password reset link). Failures collapse per IP and email label inside a 5-minute window, with a per-IP cap of 20 rows per window; past the cap the latest row's `suppressed_count` counts the rest. |
| Two-step | `sign_in.two_factor.failure` (wrong code at the challenge; with `rate_limited`, once per person in 15 minutes when they are out of attempts), `sign_in.two_factor.lockout` (challenge locked after 5 wrong codes), `two_factor.enable`, `two_factor.disable`, `two_factor.reset`, `two_factor.backup_codes.regenerate`, `two_factor.reauthenticate` (Google step-up for sensitive self-service), `two_factor.devices.revoke_all`. Codes and secrets never reach the log. |
| Sessions | `session.revoke` (one session, with its id), `session.revoke_others` (with the count) |
| Sudo | `sudo.confirm.success`, `sudo.confirm.failure` (with the verifier: password, google, totp) |
| Members | `user.create` (Google-provisioned), `user.email.change`, `user.password.change`, `user.password.reset` (a reset link, by the member themself), `user.role.change`, `user.ban`, `user.unban`, `user.deactivate`, `user.sign_in_link.create` (an administrator makes a sign-in link for a member) |
| Google | `google.sign_in.link` (profile links and first-sign-in auto-links), `google.sign_in.link_allow`, `google.sign_in.unlink`, `google.account.connect`, `google.account.disconnect` |
| GitHub | `github.account.connect` (personal token and GitHub App OAuth), `github.account.disconnect` (members), `agent.github.connect`, `agent.github.disconnect` (agents) |
| Fizzy | `fizzy.account.connect`, `fizzy.account.disconnect` (members) |
| Slack import | `slack.account.connect`, `slack.account.disconnect` (members), `slack.workspace.configure`, `slack.workspace.remove_credentials`, `slack.import.start`, `slack.import.cancel`, `slack.import.undo`. Tokens and secrets never reach the log. |
| Account | `account.join_code.reset`, `account.join_code.limit` (the workspace got 1,000 wrong join codes within 15 minutes; no actor, and the address of the last one), `account.settings.change`, `account.custom_styles.change` |
| Agents | `agent.create`, `agent.update`, `agent.suspend`, `agent.credential.create`, `agent.credential.revoke`, `agent.credential.reset`, `agent.grant.create`, `agent.grant.revoke`, `agent.webhook_url.change`, `agent.webhook_secret.reset`, `agent.approval.decide`, `agent.github_action.execute`, `agent.fizzy_action.execute`, `agent.kill_switch` |
| Rooms | `room.create`, `room.destroy`, `room.membership.change` |
| Boards | `board.automation.change` (tag rules and SLA timers; only actual changes) |
| Work | `work.handoff` (ownership transfers to another agent, with a summary excerpt) |
| Icons | `workspace_icon.create`, `workspace_icon.destroy` |

No action is recorded when nothing changed (re-saving an unchanged form,
re-granting an existing capability) or when the underlying operation
failed. The one deliberate exception is sign-in failures, which have no
successful operation behind them.

## Recording a new action

All writes funnel through one entry point. Call it from the controller,
service, or job that performs the action, after the operation succeeds:

```rust
AuditLog::record(
    tx,
    NewAuditLog {
        action: "agent.grant.create".into(),
        // optional: type, id, and label are snapshotted
        target: Some(Target::from(&room)),
        changes: Some(json!({ "capability": capability, "room": room.name })),
        ..Default::default()
    },
    &context, // the request's actor, IP, and user agent; jobs pass their own
)?;
```

Conventions for new actions:

- Name actions `resource.verb(.qualifier)`, e.g.
  `agent.github_action.execute` and `agent.fizzy_action.execute` for the
  integrations' external actions: the approving human is the actor, the
  approval is the target, `changes` carries the action name, status, and
  outcome URL or message.
- Add the name to `ACTIONS` in `audit_log.rs` so it appears in the admin
  filter dropdown. Rows store plain strings, so this needs no migration.
- `changes` values SHOULD be `pair(before, after)` pairs, which
  the admin UI renders as "before → after"; scalar context values
  (reasons, URLs, notes) are allowed. Plain two-element arrays render as
  lists, never as pairs.
- The request IP and user agent default to the current request's (the user
  agent is truncated to 512 chars); jobs pass the actor explicitly and
  leave them blank.

## Secrets never reach the log

Callers pass explicit change hashes — never raw params — and `record`
additionally filters every key matching passwords, tokens, secrets, keys,
credentials, and session values (see `filter_secrets` in `audit_log.rs`),
replacing them with `[FILTERED]`, including inside nested hashes and
arrays. Join codes, bot keys, credential secrets, signing secrets, OAuth
tokens, and passwords therefore cannot land in the log even if a caller
passes them by mistake. Actor and target emails stay readable: they are
the point of the log.

Three spots need more than the key filter, and summarize instead of
storing the raw value:

- Failed sign-ins store the typed email only when it matches an existing
  account or has an email shape (truncated to 254 chars); anything else
  — usually a password typed into the email field — is stored as
  `[unrecognized]`.
- Webhook URL changes store each side as its origin (scheme + host +
  non-default port) plus a short SHA-256 digest prefix of the full URL,
  so a change is visible without the secret-bearing path and query.
- Custom-styles changes store each revision as its byte size plus a
  short SHA-256 digest prefix, not the full stylesheet.

The CSV export additionally neutralizes spreadsheet formula injection:
cells starting with `=`, `+`, `-`, `@`, tab, or return are prefixed with
`'`, since actor names, room names, and change payloads are
member-controlled.

## Guarantees and limits

- **Append-only.** Persisted rows are readonly and `destroy` is refused;
  the only delete path is the one-year retention prune, which uses
  `delete_all`. Tests cover both.
- **Admins only.** The browser UI and the CSV export require a current
  administrator (`ensure_can_administer`); members get 403 and visitors
  are sent to sign in. Both responses are served `no-store`.
- **CSV export** honors the current filters and is capped at 5,000 of the
  newest matching rows. Past the cap the HTML page shows a notice and
  the downloaded filename says it is truncated.
- **Floods.** Besides the sign-in failure throttle above, recording adds
  one insert to the audited request; hot paths (message delivery, polling,
  webhooks) record nothing.
