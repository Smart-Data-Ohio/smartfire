# Slack import

Move active channels and direct messages from a Slack Pro workspace into Smartfire. An administrator sets up an internal Slack app, scans active channels, and imports them in a four-step modal. Members connect their Slack accounts to import their own 1:1 DMs, group DMs, and notes to self.

For exact record mapping, deduplication, and undo rules, see [Slack import mapping](slack-import-mapping.md).

## Why an internal app

Slack Pro's built-in export covers public channels only, so Smartfire reads through the Slack Web API instead. The administrator creates an internal Slack app from a manifest generated on the **Slack import** page (`/app/admin/slack`). Internal apps keep Tier 3 rate limits (50+ requests per minute) on `conversations.history` and `conversations.replies`. The stricter 2025 limits (1 request per minute, 15 messages per page) apply only to commercially distributed non-Marketplace apps. See the [Slack rate-limits changelog](https://docs.slack.dev/changelog/2025/06/03/rate-limits-clarity/).

The importer uses user tokens (`xoxp-`) from OAuth v2 `user_scope`. A user token reads every public channel, plus the private channels, DMs, and group DMs that the connected person belongs to. The app uses no bot user, no bot scopes, and no event subscriptions. The requested user scopes are:

`channels:history channels:read groups:history groups:read im:history im:read mpim:history mpim:read users:read users:read.email team:read`

Files are not imported and file links are stripped from message text. File-only messages with no text are skipped.

## Set up the workspace (administrators)

Open **Admin > Slack import** (`/app/admin/slack`) and complete the one-time setup:

1. **Create the Slack app.** Open [api.slack.com/apps](https://api.slack.com/apps), select **Create New App**, and select **From a manifest**. Pick your Slack workspace, paste the manifest from the page, and create the app. Open **Basic Information** and copy the **Client ID** and **Client Secret**.
2. **Save credentials.** Paste the Client ID and Client Secret into the form (sudo-gated). The secret is write-only: Smartfire never displays it again and only accepts a replacement value. Saving records `slack.workspace.configure` in the audit log. Once saved, the manifest and credentials collapse under **App setup & credentials**.
3. **Connect your Slack account.** Click **Connect Slack** and approve the OAuth grant. The first admin connection binds the Slack workspace ID; later grants from any other Slack team are rejected. Any grant missing a required scope is rejected with the missing scopes listed.

## Import channels (administrators)

Click **Import channels** on `/app/admin/slack` to open the four-step channel import modal.

1. **Connect & scope.** Choose whether to enable **Include private channels I'm in** (enabled by default). If a matching scan finished within the last 24 hours, you can continue with that scan or click **Rescan from Slack**.
2. **Scan.** Smartfire runs a non-blocking catalog scan in the background. It skips archived channels, channels with 0 members, and channels with no importable messages in the last 6 months. You can close the modal while the scan runs or click **Cancel scan**.
3. **Choose channels.** Search by name, filter by **All**, **Public**, or **Private**, and check the channels to import.
   - Public channels whose name matches an existing Open room default to **Merge** into that room.
   - Private channels and unmatched public channels default to **Create new** with an editable room name.
   - Channels imported in earlier runs stay hidden until you check **Show N already imported**. Checking an already-imported channel catches up on new messages in its existing room.
   - Click **Refresh from Slack** to refresh the workspace directory and run a fresh scan.
   - Channel imports bring over up to the last 6 months of messages and skip files.
4. **Import.** Follow live conversation and message counts, open imported rooms directly, click **Undo import**, or click **Import more channels** to work through the remaining channels. Click **Continue in background** to close the modal while the import runs.

Only one write import or undo runs at a time across the workspace. Catalog scans run without blocking writes. View recent imports with **Undo** on `/app/admin/slack`, or open **All import runs** (`/app/admin/slack/runs`) for every workspace and personal run, including issues and cancel or undo controls.

## Import personal DMs (members and administrators)

Once an administrator connects the workspace, members see a dismissible in-app banner (**Import from Slack**) until they complete an import. Members and administrators can also open **Settings > Integrations > Import from Slack** (`/app/settings/slack`) at any time.

Personal imports cover 1:1 DMs, group DMs, and notes to self. Private channels are imported only through the administrator channel flow.

1. **Connect Slack.** Click **Connect Slack** and approve the grant in Slack. Returning from Slack reopens the modal automatically. Connected users skip straight to scanning.
2. **Scan.** Smartfire scans your 1:1 DMs, group DMs, and notes to self, skipping empty conversations, bot or Slackbot DMs, and conversations with no importable messages in the last 6 months.
3. **Choose DMs.** Pick a time window: **1 week**, **1 month**, **2 months**, **3 months** (default), or **6 months**.
   - **1:1 DMs.** Smartfire suggests a match using linked Slack accounts, confirmed email addresses, or names. You can override any match from the dropdown. If Smartfire can't confirm that the member you pick is the person in Slack, the DM still imports with both of you in it, but their messages show their Slack name, such as "Kevin (Slack)", instead of the member. A linked Slack account or a confirmed email address confirms a match. If one is missing, ask them to connect Slack before you import. Unmatched people default to **Not in Smartfire (skip)** and never create placeholder accounts.
   - **Group DMs.** Smartfire matches each participant you can override individually. The imported Direct room includes only you and the matched Smartfire members. Messages by unmatched people remain visible in history as deactivated authors labeled "(Slack)", and those people are not added to the room. Group DMs with no other matched Smartfire member cannot be selected.
   - **Notes to self.** Maps to your canonical Smartfire notes room.
   - **Already imported.** DMs already imported by you or a coworker stay hidden until you check **Show N already imported**. Select them again to catch up on newer messages or extend the imported time window without creating duplicates.
4. **Import.** Follow live progress, open imported rooms, click **Undo import**, click **Import remaining DMs**, or click **Disconnect Slack**.

If another member's import is running, your import queues automatically and starts when the active run finishes.

## Placeholders and claiming

A channel import gives a Slack person's history to an existing member only when Smartfire knows that the member owns the Slack email address, or the member has connected that Slack account. Smartfire knows a member owns an address when any of these is true:

- They sign in with Google using that address.
- They added it under **Profile > Email addresses** and confirmed it by email. This works only for an additional address, not for the one on their account.
- An administrator chose **Allow Google sign-in to link** for it, and the member hasn't changed it since.
- An earlier Slack import created their account with it.

An address typed at sign-up or on the profile page isn't enough. The import then creates a separate placeholder without an email address and adds a warning to the run. The member can connect Slack from their profile to claim the placeholder and its history. To match them during the import instead, ask them to connect Slack before you start it, or, if you know the address is theirs, choose **Allow Google sign-in to link** for it.

In workspace channel imports, active Slack humans without a Smartfire account become claimable placeholders with their Slack email address. They claim the account by signing in with Google using the same email address (when the domain is allowlisted for Google sign-in), or an administrator can choose **Create sign-in link** on their profile and send them the link. People whose Smartfire account was deactivated get a new placeholder too. Connecting Slack with a new account replaces the deactivated account's connection, once any import that account started has ended. Deleted Slack users, guests, and bots become deactivated authors whose names stay on the history but who cannot sign in.

Matches from earlier imports are kept, so nobody's imported history is split between two authors. Access to rooms is stricter: an import adds a matched member to a private channel's room only if Smartfire can confirm the match at that moment, by the rules above. If it can't, but someone else has connected that Slack account, the import adds them instead. Rooms open to everyone aren't affected, and nobody loses access they already have.

The run lists each person it left out in one warning, with the channels. An administrator can add them to the room by hand, or they can connect Slack and you can import the channel again into the same room. That import adds the people an earlier one left out if they are still in the Slack channel. The same goes for someone whose history belongs to a deactivated author: once they connect Slack, the next import into that room adds them in the author's place, and the history keeps its author. It doesn't bring back anyone who was removed from the room after joining it. The exception is someone who was removed before they connected Slack: Smartfire couldn't tell then that they are the person in Slack, so check the room's members after the import.

If your Slack account uses a different email address than your Smartfire account, connect Slack, or add your Slack email under **Profile > Email addresses** and confirm the link in your inbox. Future imports then match that Slack account to yours. If an earlier channel import created an unclaimed placeholder for you, confirming the address or connecting Slack transfers the placeholder's history and memberships to your account. If another import or undo is active, wait for it to finish, then confirm again or start your import.

## Undo and cleanup

**Undo import** removes only the records that run created: rooms, threads, messages, reactions, pins, and import coverage rows. Pre-existing rooms, matched accounts, your notes room, and rooms or threads that gained newer activity after the import stay intact. Undoing a run clears its coverage rows so those channels or DMs reappear in the modal.

A channel import stops when the administrator who started it is deactivated or loses the administrator role, and a direct message import stops when its owner is deactivated. The run is then marked as cancelled with the reason. An administrator can undo it or start a new import.

After migration, click **Remove Slack credentials** on `/app/admin/slack` to delete the app credentials and disconnect every member. Individual members can also click **Disconnect Slack** at any time. Imported history and run history stay intact.

## Troubleshooting

- **Rate limits.** Smartfire paces calls per workspace and Slack API method, and backs off automatically on HTTP 429 `Retry-After` responses. A throttled run finishes without manual retries.
- **Token revoked.** If Slack rejects a token, reconnect from `/app/admin/slack` (administrators) or `/app/settings/slack` (members), then start a new import.
- **Missing scopes.** Grants missing any required scope are rejected during connect with the missing scopes listed. Reconnect and approve all requested scopes.
- **Wrong workspace.** Grants from a different Slack team than the administrator's connected workspace are rejected. Sign in to the migrated workspace in Slack and reconnect.
- **Undo disabled.** Undo is last-in, first-out per conversation and waits while another import or undo is active. If a later import touched any of the same conversations, undo that later import first.
